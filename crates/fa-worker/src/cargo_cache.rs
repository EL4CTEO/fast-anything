//! Isolated Cargo dependency build cache for private checkouts.
//!
//! Each project keeps its shared Cargo target cache under the per-project vault home
//! (`~/.fast-anything/v3/<project_hash>/cargo-cache`), completely outside the user's
//! repository. Before every Cargo invocation, an exclusive file lock serializes cache
//! access and all local workspace / path-dependency crate artifacts (`.fingerprint`,
//! `deps`, `build`, `incremental`, and linked binaries) are purged for the active
//! profile so Cargo always compiles the current checkout's sources fresh—even when a
//! candidate checkout has an older mtime than baseline—while preserving cached
//! third-party crates.io dependencies.

use anyhow::{Context, Result, ensure};
use fa_core::{Cmd, Project};
use fa_measure::run::{self, CheckRun};
use std::collections::BTreeSet;
use std::fs::{self, File, OpenOptions};
use std::path::{Path, PathBuf};
use std::time::Duration;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CargoInvocation {
    pub(crate) subcommand: String,
    pub(crate) profile_dir: String,
    pub(crate) target_triple: Option<String>,
    pub(crate) bins: Vec<String>,
    pub(crate) examples: Vec<String>,
    pub(crate) all_bins: bool,
    pub(crate) all_examples: bool,
    pub(crate) all_targets: bool,
    pub(crate) has_target_dir: bool,
    pub(crate) has_manifest_path: bool,
}

impl CargoInvocation {
    pub(crate) fn is_build(&self) -> bool {
        matches!(self.subcommand.as_str(), "build" | "b")
    }

    pub(crate) fn output_subdir(&self) -> PathBuf {
        match &self.target_triple {
            Some(triple) => PathBuf::from(triple).join(&self.profile_dir),
            None => PathBuf::from(&self.profile_dir),
        }
    }

    fn wants_all_outputs(&self) -> bool {
        self.all_targets || (self.bins.is_empty() && self.examples.is_empty())
    }
}

/// Returns the per-project cache folder under the vault home, unless disabled via `FA_CARGO_CACHE=0`.
pub(crate) fn cache_dir(state: &Path, name: &str) -> Option<PathBuf> {
    if std::env::var("FA_CARGO_CACHE").ok().as_deref() == Some("0") {
        return None;
    }
    state.parent().map(|home| home.join(name))
}

fn cmd_tokens(cmd: &Cmd) -> Option<Vec<String>> {
    match cmd {
        Cmd::Argv(args) => Some(args.clone()),
        Cmd::Shell(line) if !line.contains(['\\', '\'', '"', '&', '|', '>', '<', ';', '$', '`']) => {
            Some(line.split_whitespace().map(str::to_owned).collect())
        }
        Cmd::Shell(_) => None,
    }
}

fn is_cargo_program(program: &str) -> bool {
    Path::new(program)
        .file_stem()
        .is_some_and(|stem| stem.to_string_lossy().eq_ignore_ascii_case("cargo"))
}

pub(crate) fn parse_cargo(cmd: &Cmd) -> Option<CargoInvocation> {
    let args = cmd_tokens(cmd)?;
    let first = args.first()?;
    if !is_cargo_program(first) {
        return None;
    }
    let mut i = 1;
    if args.get(i).is_some_and(|a| a.starts_with('+')) {
        i += 1;
    }
    while let Some(flag) = args.get(i) {
        if !flag.starts_with('-') {
            break;
        }
        if matches!(flag.as_str(), "--config" | "--color" | "-C" | "-Z") {
            i += 2;
        } else {
            i += 1;
        }
    }
    let subcommand = args.get(i)?.clone();
    if !matches!(subcommand.as_str(), "build" | "b" | "test" | "t" | "check" | "c" | "clippy" | "bench") {
        return None;
    }
    let mut profile_dir = String::from("debug");
    let mut target_triple = std::env::var("CARGO_BUILD_TARGET").ok().filter(|v| !v.is_empty());
    let mut bins = Vec::new();
    let mut examples = Vec::new();
    let mut all_bins = false;
    let mut all_examples = false;
    let mut all_targets = false;
    let mut has_target_dir = false;
    let mut has_manifest_path = false;
    let mut j = i + 1;
    while let Some(arg) = args.get(j) {
        if arg == "--" {
            break;
        }
        if arg == "--release" || arg == "-r" {
            profile_dir = String::from("release");
        } else if arg == "--profile" {
            if let Some(p) = args.get(j + 1) {
                profile_dir = profile_dir_name(p);
                j += 1;
            }
        } else if let Some(p) = arg.strip_prefix("--profile=") {
            profile_dir = profile_dir_name(p);
        } else if arg == "--target" {
            if let Some(t) = args.get(j + 1) {
                target_triple = Some(t.clone());
                j += 1;
            }
        } else if let Some(t) = arg.strip_prefix("--target=") {
            target_triple = Some(t.to_owned());
        } else if arg == "--bin" {
            if let Some(b) = args.get(j + 1) {
                bins.push(b.clone());
                j += 1;
            }
        } else if let Some(b) = arg.strip_prefix("--bin=") {
            bins.push(b.to_owned());
        } else if arg == "--bins" {
            all_bins = true;
        } else if arg == "--example" {
            if let Some(e) = args.get(j + 1) {
                examples.push(e.clone());
                j += 1;
            }
        } else if let Some(e) = arg.strip_prefix("--example=") {
            examples.push(e.to_owned());
        } else if arg == "--examples" {
            all_examples = true;
        } else if arg == "--all-targets" {
            all_targets = true;
        } else if arg == "--target-dir" || arg.starts_with("--target-dir=") {
            has_target_dir = true;
            if arg == "--target-dir" {
                j += 1;
            }
        } else if arg == "--manifest-path" || arg.starts_with("--manifest-path=") {
            has_manifest_path = true;
            if arg == "--manifest-path" {
                j += 1;
            }
        }
        j += 1;
    }
    Some(CargoInvocation {
        subcommand,
        profile_dir,
        target_triple,
        bins,
        examples,
        all_bins,
        all_examples,
        all_targets,
        has_target_dir,
        has_manifest_path,
    })
}

fn profile_dir_name(profile: &str) -> String {
    match profile {
        "dev" | "test" => String::from("debug"),
        "bench" => String::from("release"),
        other => other.to_owned(),
    }
}

fn exe_name(stem: &str) -> String {
    if cfg!(windows) && !stem.to_ascii_lowercase().ends_with(".exe") {
        format!("{stem}.exe")
    } else {
        stem.to_owned()
    }
}

/// Returns true if the project's `.cargo/config.toml` (or `.cargo/config`) overrides
/// `build.target`, `build.target-dir`, or `env.CARGO_TARGET_DIR`, in which case we
/// conservatively bypass the shared cache to avoid misplacing build artifacts.
pub(crate) fn has_custom_cargo_config(tree: &Path) -> bool {
    for rel in [".cargo/config.toml", ".cargo/config"] {
        let path = tree.join(rel);
        let Ok(text) = fs::read_to_string(&path) else { continue };
        let Ok(table) = toml::from_str::<toml::Table>(&text) else {
            return true;
        };
        if let Some(build) = table.get("build").and_then(toml::Value::as_table)
            && (build.contains_key("target") || build.contains_key("target-dir"))
        {
            return true;
        }
        if let Some(env) = table.get("env").and_then(toml::Value::as_table)
            && env.contains_key("CARGO_TARGET_DIR")
        {
            return true;
        }
    }
    false
}

/// Acquires an exclusive cross-process lock on `<cache>/.fa-cargo-cache.lock`.
/// Dropping the returned `File` releases the lock.
pub(crate) fn lock_cache(cache: &Path) -> Result<File> {
    fs::create_dir_all(cache).with_context(|| format!("could not create {}", cache.display()))?;
    let lock_path = cache.join(".fa-cargo-cache.lock");
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lock_path)
        .with_context(|| format!("could not open {}", lock_path.display()))?;
    file.lock().with_context(|| format!("could not lock {}", lock_path.display()))?;
    Ok(file)
}

// ------------------------------------------------------------------ local package discovery & cleanup

fn add_target_name(names: &mut BTreeSet<String>, raw: &str) {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return;
    }
    names.insert(trimmed.to_owned());
    names.insert(trimmed.replace('-', "_"));
}

fn collect_rs_stems(dir: &Path, names: &mut BTreeSet<String>) {
    let Ok(entries) = fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_file()
            && path.extension().is_some_and(|e| e == "rs")
            && let Some(stem) = path.file_stem().and_then(|s| s.to_str())
        {
            add_target_name(names, stem);
        } else if path.is_dir()
            && path.join("main.rs").is_file()
            && let Some(stem) = path.file_name().and_then(|s| s.to_str())
        {
            add_target_name(names, stem);
        }
    }
}

fn glob_match(pattern: &str, text: &str) -> bool {
    fn rec(p: &[u8], t: &[u8]) -> bool {
        if p.is_empty() {
            return t.is_empty();
        }
        if p.starts_with(b"**") {
            let rest = &p[2..];
            let rest = rest.strip_prefix(b"/").unwrap_or(rest);
            if rec(rest, t) {
                return true;
            }
            return !t.is_empty() && rec(p, &t[1..]);
        }
        if p[0] == b'*' {
            if rec(&p[1..], t) {
                return true;
            }
            return !t.is_empty() && t[0] != b'/' && rec(p, &t[1..]);
        }
        if !t.is_empty() && (p[0] == b'?' && t[0] != b'/' || p[0] == t[0]) {
            return rec(&p[1..], &t[1..]);
        }
        false
    }
    rec(pattern.as_bytes(), text.as_bytes())
}

fn expand_member_glob(root: &Path, pattern: &str) -> Vec<PathBuf> {
    let norm = pattern.trim().trim_start_matches("./").trim_end_matches('/');
    if norm.is_empty() {
        return Vec::new();
    }
    if !norm.contains(['*', '?']) {
        let p = root.join(norm);
        return if p.join("Cargo.toml").is_file() { vec![p] } else { Vec::new() };
    }
    let mut found = Vec::new();
    let mut queue = vec![PathBuf::new()];
    let mut visited = 0usize;
    while let Some(rel) = queue.pop() {
        visited += 1;
        if visited > 4000 {
            break;
        }
        let abs = if rel.as_os_str().is_empty() { root.to_path_buf() } else { root.join(&rel) };
        let Ok(entries) = fs::read_dir(&abs) else { continue };
        for entry in entries.flatten() {
            let Ok(ft) = entry.file_type() else { continue };
            if !ft.is_dir() || ft.is_symlink() {
                continue;
            }
            let name = entry.file_name();
            let name_str = name.to_string_lossy();
            if name_str.starts_with('.') || matches!(name_str.as_ref(), "target" | "node_modules") {
                continue;
            }
            let child_rel = if rel.as_os_str().is_empty() { PathBuf::from(&name) } else { rel.join(&name) };
            let child_slash = child_rel.to_string_lossy().replace('\\', "/");
            if glob_match(norm, &child_slash) && root.join(&child_rel).join("Cargo.toml").is_file() {
                found.push(root.join(&child_rel));
            }
            if norm.contains("**") || norm.matches('/').count() >= child_slash.matches('/').count() {
                queue.push(child_rel);
            }
        }
    }
    found
}

fn collect_path_deps_from_table(table: &toml::Table, base_dir: &Path, out: &mut Vec<PathBuf>) {
    for val in table.values() {
        if let Some(dep) = val.as_table()
            && let Some(path) = dep.get("path").and_then(toml::Value::as_str)
        {
            out.push(base_dir.join(path));
        }
    }
}

fn collect_manifest_local_names(
    manifest_dir: &Path,
    canonical_tree: &Path,
    visited: &mut BTreeSet<PathBuf>,
    names: &mut BTreeSet<String>,
) {
    let Ok(canon) = manifest_dir.canonicalize() else { return };
    if !canon.starts_with(canonical_tree) || !visited.insert(canon.clone()) {
        return;
    }
    let manifest_path = canon.join("Cargo.toml");
    let Ok(text) = fs::read_to_string(&manifest_path) else { return };
    let Ok(table) = toml::from_str::<toml::Table>(&text) else { return };

    if let Some(pkg) = table.get("package").and_then(toml::Value::as_table)
        && let Some(name) = pkg.get("name").and_then(toml::Value::as_str)
    {
        add_target_name(names, name);
    }
    if let Some(lib) = table.get("lib").and_then(toml::Value::as_table)
        && let Some(name) = lib.get("name").and_then(toml::Value::as_str)
    {
        add_target_name(names, name);
    }
    for section in ["bin", "example", "test", "bench"] {
        if let Some(items) = table.get(section).and_then(toml::Value::as_array) {
            for item in items {
                if let Some(name) = item.as_table().and_then(|t| t.get("name")).and_then(toml::Value::as_str) {
                    add_target_name(names, name);
                }
            }
        }
    }
    collect_rs_stems(&canon.join("src").join("bin"), names);
    collect_rs_stems(&canon.join("examples"), names);
    collect_rs_stems(&canon.join("tests"), names);
    collect_rs_stems(&canon.join("benches"), names);

    let mut next_dirs = Vec::new();
    if let Some(ws) = table.get("workspace").and_then(toml::Value::as_table) {
        if let Some(members) = ws.get("members").and_then(toml::Value::as_array) {
            for m in members.iter().filter_map(toml::Value::as_str) {
                next_dirs.extend(expand_member_glob(&canon, m));
            }
        }
        if let Some(ws_deps) = ws.get("dependencies").and_then(toml::Value::as_table) {
            collect_path_deps_from_table(ws_deps, &canon, &mut next_dirs);
        }
    }
    for key in ["dependencies", "dev-dependencies", "build-dependencies"] {
        if let Some(deps) = table.get(key).and_then(toml::Value::as_table) {
            collect_path_deps_from_table(deps, &canon, &mut next_dirs);
        }
    }
    if let Some(targets) = table.get("target").and_then(toml::Value::as_table) {
        for cfg_table in targets.values().filter_map(toml::Value::as_table) {
            for key in ["dependencies", "dev-dependencies", "build-dependencies"] {
                if let Some(deps) = cfg_table.get(key).and_then(toml::Value::as_table) {
                    collect_path_deps_from_table(deps, &canon, &mut next_dirs);
                }
            }
        }
    }
    if let Some(patches) = table.get("patch").and_then(toml::Value::as_table) {
        for registry_table in patches.values().filter_map(toml::Value::as_table) {
            collect_path_deps_from_table(registry_table, &canon, &mut next_dirs);
        }
    }

    for dir in next_dirs {
        collect_manifest_local_names(&dir, canonical_tree, visited, names);
    }
}

/// Discovers every local workspace crate, target, and local path dependency name in `tree`.
pub(crate) fn local_target_names(tree: &Path) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    let canonical_tree = tree.canonicalize().unwrap_or_else(|_| tree.to_path_buf());
    let mut visited = BTreeSet::new();
    collect_manifest_local_names(tree, &canonical_tree, &mut visited, &mut names);
    names
}

fn artifact_stem_matches(entry_name: &str, local_names: &BTreeSet<String>) -> bool {
    // Strip file extensions (including compound `.dSYM`, `.rmeta`, `.rlib`, `.d`, `.exe`, `.dylib`, `.so`).
    let base = entry_name.split('.').next().unwrap_or(entry_name);
    // Cargo appends `-<16 hex chars>` (or `-<hash>` in incremental) to fingerprint/deps/build/incremental entries.
    let prefix = match base.rsplit_once('-') {
        Some((head, hash))
            if hash.len() >= 8 && hash.chars().all(|c| c.is_ascii_alphanumeric()) =>
        {
            head
        }
        _ => base,
    };
    let candidates = [prefix, prefix.strip_prefix("lib").unwrap_or(prefix)];
    candidates.iter().any(|cand| {
        local_names.contains(*cand) || local_names.contains(&cand.replace('-', "_"))
    })
}

/// Purges all cached artifacts belonging to local workspace crates and local path dependencies
/// from `<cache>/<subdir>` (`.fingerprint`, `deps`, `build`, `incremental`) while preserving
/// third-party crates.io dependencies. This guarantees Cargo never reuses a stale baseline
/// binary or test artifact when compiling a candidate checkout with an older mtime.
pub(crate) fn clean_local_packages(cache_out: &Path, local_names: &BTreeSet<String>) {
    if !cache_out.is_dir() || local_names.is_empty() {
        return;
    }
    for subdir in [".fingerprint", "deps", "build", "incremental"] {
        let dir = cache_out.join(subdir);
        let Ok(entries) = fs::read_dir(&dir) else { continue };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name_str = name.to_string_lossy();
            if artifact_stem_matches(&name_str, local_names) {
                let path = entry.path();
                if path.is_dir() {
                    let _ = fs::remove_dir_all(&path);
                } else {
                    let _ = fs::remove_file(&path);
                }
            }
        }
    }
}

fn is_materialized_artifact(path: &Path) -> bool {
    if !path.is_file() {
        return false;
    }
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    if name.starts_with('.') {
        return false;
    }
    if let Some(ext) = path.extension().and_then(|e| e.to_str())
        && matches!(ext.to_ascii_lowercase().as_str(), "d" | "rlib" | "rmeta" | "pdb" | "exp" | "lib" | "a" | "o")
    {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let is_dylib = path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| matches!(e, "dylib" | "so"));
        let is_exec = path.metadata().is_ok_and(|m| m.permissions().mode() & 0o111 != 0);
        is_exec || is_dylib
    }
    #[cfg(not(unix))]
    {
        path.extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| matches!(e.to_ascii_lowercase().as_str(), "exe" | "dll"))
    }
}

fn clear_dir_artifacts(dir: &Path) {
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if is_materialized_artifact(&path) {
                let _ = fs::remove_file(path);
            }
        }
    }
}

/// Remove final linked top-level binary file(s) from the shared cache output directory
/// before a build, keeping third-party `deps/`, `build/`, `incremental/` and `.fingerprint/`
/// intact.
fn clear_cached_outputs(cache_out: &Path, inv: &CargoInvocation) {
    if !cache_out.is_dir() {
        return;
    }
    if inv.wants_all_outputs() {
        clear_dir_artifacts(cache_out);
        clear_dir_artifacts(&cache_out.join("examples"));
        return;
    }
    if inv.all_bins {
        clear_dir_artifacts(cache_out);
    } else {
        for bin in &inv.bins {
            let _ = fs::remove_file(cache_out.join(exe_name(bin)));
        }
    }
    if inv.all_examples {
        clear_dir_artifacts(&cache_out.join("examples"));
    } else {
        for example in &inv.examples {
            let _ = fs::remove_file(cache_out.join("examples").join(exe_name(example)));
        }
    }
}

fn copy_atomic(src: &Path, dst: &Path) -> Result<()> {
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent).with_context(|| format!("could not create {}", parent.display()))?;
    }
    let tmp = dst.with_extension(format!("fa-tmp-{}", std::process::id()));
    fs::copy(src, &tmp).with_context(|| format!("could not copy {} to {}", src.display(), tmp.display()))?;
    if let Err(err) = fs::rename(&tmp, dst) {
        let _ = fs::remove_file(&tmp);
        return Err(err).with_context(|| format!("could not place {}", dst.display()));
    }
    Ok(())
}

fn materialize_dir_artifacts(src_dir: &Path, dst_dir: &Path) -> Result<()> {
    if !src_dir.is_dir() {
        return Ok(());
    }
    for entry in fs::read_dir(src_dir).with_context(|| format!("reading {}", src_dir.display()))? {
        let path = entry?.path();
        if is_materialized_artifact(&path)
            && let Some(name) = path.file_name()
        {
            copy_atomic(&path, &dst_dir.join(name))?;
        }
    }
    Ok(())
}

fn materialize_outputs(cache_out: &Path, tree_out: &Path, inv: &CargoInvocation) -> Result<()> {
    if !cache_out.is_dir() {
        ensure!(
            inv.bins.is_empty() && inv.examples.is_empty(),
            "cached cargo build did not produce output directory {}",
            cache_out.display()
        );
        return Ok(());
    }
    if inv.wants_all_outputs() {
        materialize_dir_artifacts(cache_out, tree_out)?;
        materialize_dir_artifacts(&cache_out.join("examples"), &tree_out.join("examples"))?;
        return Ok(());
    }
    if inv.all_bins {
        materialize_dir_artifacts(cache_out, tree_out)?;
    } else {
        for bin in &inv.bins {
            let file = exe_name(bin);
            let src = cache_out.join(&file);
            ensure!(
                src.is_file(),
                "cached cargo build succeeded but expected binary `{file}` was not found in {}",
                cache_out.display()
            );
            copy_atomic(&src, &tree_out.join(&file))?;
        }
    }
    if inv.all_examples {
        materialize_dir_artifacts(&cache_out.join("examples"), &tree_out.join("examples"))?;
    } else {
        for example in &inv.examples {
            let file = exe_name(example);
            let src = cache_out.join("examples").join(&file);
            ensure!(
                src.is_file(),
                "cached cargo build succeeded but expected example `{file}` was not found in {}",
                cache_out.join("examples").display()
            );
            copy_atomic(&src, &tree_out.join("examples").join(&file))?;
        }
    }
    Ok(())
}

/// Runs a check command, using the per-project Cargo target cache when `cmd` is a Cargo
/// build/test/check command inside a Cargo checkout.
pub(crate) fn run_check(
    project: &Project,
    state: &Path,
    tree: &Path,
    cmd: &Cmd,
    timeout: Duration,
) -> Result<CheckRun> {
    let Some(inv) = parse_cargo(cmd) else {
        return run::run_check(project, tree, cmd, timeout, None);
    };
    if inv.has_target_dir
        || inv.has_manifest_path
        || !tree.join("Cargo.toml").is_file()
        || has_custom_cargo_config(tree)
    {
        return run::run_check(project, tree, cmd, timeout, None);
    }
    let Some(cache) = cache_dir(state, "cargo-cache") else {
        return run::run_check(project, tree, cmd, timeout, None);
    };
    let _lock = lock_cache(&cache)?;
    let subdir = inv.output_subdir();
    let cache_out = cache.join(&subdir);
    let local_names = local_target_names(tree);
    // Always purge local workspace/path-dependency artifacts before running cargo so
    // an older-mtime candidate checkout can never inherit stale baseline artifacts.
    clean_local_packages(&cache_out, &local_names);
    if inv.is_build() {
        clear_cached_outputs(&cache_out, &inv);
    }
    let extra = vec![("CARGO_TARGET_DIR".to_owned(), cache.to_string_lossy().into_owned())];
    let done = run::run_check_with_env(project, tree, cmd, timeout, &extra, None)?;
    if done.ok && inv.is_build() {
        let tree_out = tree.join("target").join(&subdir);
        materialize_outputs(&cache_out, &tree_out, &inv)?;
    }
    Ok(done)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    use std::thread;

    fn make_exec(path: &Path, body: &[u8]) {
        if let Some(p) = path.parent() {
            fs::create_dir_all(p).expect("mkdir");
        }
        fs::write(path, body).expect("write");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(path, fs::Permissions::from_mode(0o755)).expect("chmod");
        }
    }

    #[test]
    fn parses_cargo_build_and_test_invocations() {
        let build = parse_cargo(&Cmd::Argv(vec![
            "cargo".into(),
            "build".into(),
            "--release".into(),
            "--bin".into(),
            "alpha".into(),
            "--bin=beta".into(),
        ]))
        .expect("parse multi-bin release build");
        assert!(build.is_build());
        assert_eq!(build.profile_dir, "release");
        assert_eq!(build.bins, vec!["alpha", "beta"]);
        assert!(!build.has_target_dir);
        assert_eq!(build.output_subdir(), PathBuf::from("release"));

        let custom = parse_cargo(&Cmd::Shell(
            "cargo +nightly build --profile profiling --target aarch64-apple-darwin --example demo --example extra"
                .into(),
        ))
        .expect("parse shell build");
        assert_eq!(custom.profile_dir, "profiling");
        assert_eq!(custom.target_triple.as_deref(), Some("aarch64-apple-darwin"));
        assert_eq!(custom.examples, vec!["demo", "extra"]);
        assert_eq!(custom.output_subdir(), PathBuf::from("aarch64-apple-darwin/profiling"));

        let explicit = parse_cargo(&Cmd::Argv(vec![
            "cargo".into(),
            "build".into(),
            "--target-dir".into(),
            "/tmp/custom".into(),
        ]))
        .expect("parse explicit target dir");
        assert!(explicit.has_target_dir);

        let manifest = parse_cargo(&Cmd::Argv(vec![
            "cargo".into(),
            "build".into(),
            "--manifest-path".into(),
            "sub/Cargo.toml".into(),
        ]))
        .expect("parse manifest path");
        assert!(manifest.has_manifest_path);

        let test_cmd = parse_cargo(&Cmd::Argv(vec!["cargo".into(), "test".into()])).expect("parse cargo test");
        assert!(!test_cmd.is_build());
        assert_eq!(test_cmd.subcommand, "test");

        assert!(parse_cargo(&Cmd::Argv(vec!["rustc".into(), "-O".into(), "main.rs".into()])).is_none());
    }

    #[test]
    fn materialize_outputs_supports_multi_bin_errors_on_missing_and_clears_examples() {
        let dir = std::env::temp_dir().join(format!("fa-cargo-cache-multi-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let cache_out = dir.join("cache/release");
        let tree_out = dir.join("tree/target/release");
        make_exec(&cache_out.join(exe_name("alpha")), b"bin-alpha");
        make_exec(&cache_out.join(exe_name("beta")), b"bin-beta");
        make_exec(&cache_out.join("examples").join(exe_name("old-ex")), b"ex-old");

        let inv = CargoInvocation {
            subcommand: "build".into(),
            profile_dir: "release".into(),
            target_triple: None,
            bins: vec!["alpha".into(), "beta".into()],
            examples: vec![],
            all_bins: false,
            all_examples: false,
            all_targets: false,
            has_target_dir: false,
            has_manifest_path: false,
        };
        materialize_outputs(&cache_out, &tree_out, &inv).expect("materialize both bins");
        assert_eq!(fs::read(tree_out.join(exe_name("alpha"))).expect("alpha"), b"bin-alpha");
        assert_eq!(fs::read(tree_out.join(exe_name("beta"))).expect("beta"), b"bin-beta");

        // Clearing requested bins leaves materialized copies intact.
        clear_cached_outputs(&cache_out, &inv);
        assert!(!cache_out.join(exe_name("alpha")).exists());
        assert!(!cache_out.join(exe_name("beta")).exists());
        assert_eq!(fs::read(tree_out.join(exe_name("alpha"))).expect("alpha kept"), b"bin-alpha");

        // Missing expected binary must error instead of silently returning Ok.
        let err = materialize_outputs(&cache_out, &tree_out, &inv).expect_err("missing bin must fail");
        assert!(err.to_string().contains("alpha"), "{err}");

        // Without --bin/--example, clearing must also remove stale cached examples.
        let all_inv = CargoInvocation { bins: vec![], ..inv };
        clear_cached_outputs(&cache_out, &all_inv);
        assert!(!cache_out.join("examples").join(exe_name("old-ex")).exists());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn clean_local_packages_purges_workspace_and_path_deps_while_keeping_third_party() {
        let dir = std::env::temp_dir().join(format!("fa-cargo-cache-clean-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let tree = dir.join("repo");
        fs::create_dir_all(tree.join("src/bin")).expect("src/bin");
        fs::create_dir_all(tree.join("vendor/epaint/src")).expect("vendor");
        fs::write(
            tree.join("Cargo.toml"),
            "[package]\nname = \"miao-find\"\nversion = \"0.1.0\"\n[patch.crates-io]\nepaint = { path = \"vendor/epaint\" }\n",
        )
        .expect("root toml");
        fs::write(tree.join("src/bin/bench-synthetic.rs"), "fn main() {}\n").expect("bin rs");
        fs::write(
            tree.join("vendor/epaint/Cargo.toml"),
            "[package]\nname = \"epaint\"\nversion = \"0.1.0\"\n",
        )
        .expect("vendor toml");

        let local = local_target_names(&tree);
        assert!(local.contains("miao-find") && local.contains("miao_find"));
        assert!(local.contains("bench-synthetic") && local.contains("bench_synthetic"));
        assert!(local.contains("epaint"));
        assert!(!local.contains("rayon"));

        let cache_out = dir.join("cache/release");
        fs::create_dir_all(cache_out.join(".fingerprint/miao-find-0123456789abcdef")).expect("fp local");
        fs::create_dir_all(cache_out.join(".fingerprint/epaint-fedcba9876543210")).expect("fp patch");
        fs::create_dir_all(cache_out.join(".fingerprint/rayon-aaaaaaaaaaaaaaaa")).expect("fp third");
        fs::create_dir_all(cache_out.join("deps")).expect("deps");
        fs::write(cache_out.join("deps/libmiao_find-0123456789abcdef.rlib"), b"local").expect("rlib local");
        fs::write(cache_out.join("deps/bench_synthetic-0123456789abcdef"), b"bin local").expect("bin local");
        fs::write(cache_out.join("deps/libepaint-fedcba9876543210.rlib"), b"patch").expect("rlib patch");
        fs::write(cache_out.join("deps/librayon-aaaaaaaaaaaaaaaa.rlib"), b"third").expect("rlib third");

        clean_local_packages(&cache_out, &local);
        assert!(!cache_out.join(".fingerprint/miao-find-0123456789abcdef").exists());
        assert!(!cache_out.join(".fingerprint/epaint-fedcba9876543210").exists());
        assert!(!cache_out.join("deps/libmiao_find-0123456789abcdef.rlib").exists());
        assert!(!cache_out.join("deps/bench_synthetic-0123456789abcdef").exists());
        assert!(!cache_out.join("deps/libepaint-fedcba9876543210.rlib").exists());
        // Third-party crate stays cached.
        assert!(cache_out.join(".fingerprint/rayon-aaaaaaaaaaaaaaaa").exists());
        assert!(cache_out.join("deps/librayon-aaaaaaaaaaaaaaaa.rlib").exists());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn detects_custom_cargo_config_overrides() {
        let dir = std::env::temp_dir().join(format!("fa-cargo-config-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join(".cargo")).expect("mkdir");
        assert!(!has_custom_cargo_config(&dir));
        fs::write(dir.join(".cargo/config.toml"), "[build]\ntarget-dir = \"custom-target\"\n").expect("write");
        assert!(has_custom_cargo_config(&dir));
        fs::write(dir.join(".cargo/config.toml"), "[build]\nrustflags = [\"-C\", \"opt-level=3\"]\n").expect("write");
        assert!(!has_custom_cargo_config(&dir));
        fs::write(dir.join(".cargo/config.toml"), "[build]\ntarget = \"wasm32-unknown-unknown\"\n").expect("write");
        assert!(has_custom_cargo_config(&dir));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn lock_cache_serializes_concurrent_access() {
        let dir = std::env::temp_dir().join(format!("fa-cargo-lock-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let active = Arc::new(AtomicUsize::new(0));
        let max_active = Arc::new(AtomicUsize::new(0));
        let mut handles = Vec::new();
        for _ in 0..4 {
            let d = dir.clone();
            let active = Arc::clone(&active);
            let max_active = Arc::clone(&max_active);
            handles.push(thread::spawn(move || {
                for _ in 0..5 {
                    let _guard = lock_cache(&d).expect("lock");
                    let now = active.fetch_add(1, Ordering::SeqCst) + 1;
                    max_active.fetch_max(now, Ordering::SeqCst);
                    thread::sleep(Duration::from_millis(5));
                    active.fetch_sub(1, Ordering::SeqCst);
                }
            }));
        }
        for h in handles {
            h.join().expect("join");
        }
        assert_eq!(max_active.load(Ordering::SeqCst), 1, "cache lock must be mutually exclusive");
        let _ = fs::remove_dir_all(&dir);
    }
}
