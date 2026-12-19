//! Native Rust profiler: builds an unstripped debuginfo binary (keeping release optimization
//! flags intact) and samples stacks with macOS `sample` (zero elevated privileges) or Linux
//! `perf`, demangling Rust v0/legacy symbols and attributing self/total time to project sources.

use crate::backend::{Profile, Recording};
use crate::hotspot::Hotspot;
use crate::state::{Ctx, Port, Verify};
use crate::util::{self, combined, output, tail};
use anyhow::{Context, Result, bail, ensure};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs::{self, File, OpenOptions};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

pub const PROFILE_TARGET_ENV: &str = "FA_RUST_PROFILE_TARGET_DIR";
pub const WORKLOAD_BIN_ENV: &str = "FA_RUST_WORKLOAD_BIN";
pub const DIRECT_BIN_ENV: &str = "FA_RUST_DIRECT_BIN";

pub fn is_rust(program: &str) -> bool {
    matches!(util::program_stem(program).as_str(), "cargo" | "rustc")
        || std::env::var(DIRECT_BIN_ENV).ok().as_deref() == Some("1")
}

pub fn resolve(program: &str, root: &Path) -> Result<String> {
    if std::env::var(DIRECT_BIN_ENV).ok().as_deref() == Some("1")
        && !matches!(util::program_stem(program).as_str(), "cargo" | "rustc")
    {
        let path = if Path::new(program).is_absolute() {
            PathBuf::from(program)
        } else {
            root.join(program)
        };
        ensure!(path.is_file(), "Rust binary not found: {}", path.display());
        return Ok(path.to_string_lossy().into_owned());
    }
    let prog = if program.contains(['/', '\\']) { root.join(program) } else { PathBuf::from(program) };
    let out = output(Command::new(&prog).arg("--version").current_dir(root), program)?;
    ensure!(out.status.success(), "{program} failed:\n{}", tail(&combined(&out), 5));
    Ok(prog.to_string_lossy().into_owned())
}

// ------------------------------------------------------------------ build with debuginfo

#[derive(Debug)]
enum RustTarget {
    Cargo {
        pre: Vec<String>,
        build_args: Vec<String>,
        profile: String,
        bin: Option<String>,
        example: Option<String>,
        app_args: Vec<String>,
    },
    Rustc {
        compile_args: Vec<String>,
        app_args: Vec<String>,
    },
    Direct {
        bin: PathBuf,
        app_args: Vec<String>,
    },
}

fn parse_target(exe: &str, args: &[String], root: &Path) -> Result<RustTarget> {
    let stem = util::program_stem(exe);
    if stem == "cargo" {
        let mut i = 0;
        let mut pre = Vec::new();
        if args.get(i).is_some_and(|a| a.starts_with('+')) {
            pre.push(args[i].clone());
            i += 1;
        }
        while let Some(flag) = args.get(i) {
            if !flag.starts_with('-') {
                break;
            }
            pre.push(flag.clone());
            if matches!(flag.as_str(), "--config" | "--color" | "-C" | "-Z")
                && let Some(val) = args.get(i + 1)
            {
                pre.push(val.clone());
                i += 2;
            } else {
                i += 1;
            }
        }
        let sub = args.get(i).map(String::as_str).unwrap_or("");
        ensure!(
            matches!(sub, "run" | "r" | "build" | "b"),
            "use cargo run (or cargo build) to profile a Rust crate"
        );
        let rest = &args[i + 1..];
        let sep = rest.iter().position(|a| a == "--");
        let cargo_part = sep.map_or(rest, |k| &rest[..k]);
        let mut app_args = sep.map_or_else(Vec::new, |k| rest[k + 1..].to_vec());
        let mut profile = String::from("dev");
        let mut bin = None;
        let mut example = None;
        let mut build_args = Vec::new();
        let mut j = 0;
        while j < cargo_part.len() {
            let a = &cargo_part[j];
            if a == "--release" || a == "-r" {
                profile = String::from("release");
                build_args.push(a.clone());
            } else if a == "--profile" && j + 1 < cargo_part.len() {
                profile = cargo_part[j + 1].clone();
                build_args.push(a.clone());
                build_args.push(cargo_part[j + 1].clone());
                j += 1;
            } else if let Some(p) = a.strip_prefix("--profile=") {
                profile = p.to_owned();
                build_args.push(a.clone());
            } else if a == "--bin" && j + 1 < cargo_part.len() {
                bin = Some(cargo_part[j + 1].clone());
                build_args.push(a.clone());
                build_args.push(cargo_part[j + 1].clone());
                j += 1;
            } else if let Some(b) = a.strip_prefix("--bin=") {
                bin = Some(b.to_owned());
                build_args.push(a.clone());
            } else if a == "--example" && j + 1 < cargo_part.len() {
                example = Some(cargo_part[j + 1].clone());
                build_args.push(a.clone());
                build_args.push(cargo_part[j + 1].clone());
                j += 1;
            } else if let Some(e) = a.strip_prefix("--example=") {
                example = Some(e.to_owned());
                build_args.push(a.clone());
            } else if a == "--message-format" && j + 1 < cargo_part.len() {
                j += 1;
            } else if a.starts_with("--message-format=") {
                // Replaced by json-render-diagnostics so we can resolve the exact artifact path.
            } else if matches!(
                a.as_str(),
                "-p" | "--package"
                    | "--target"
                    | "--target-dir"
                    | "--features"
                    | "-F"
                    | "--manifest-path"
                    | "--config"
                    | "-j"
                    | "--jobs"
                    | "--color"
                    | "-Z"
                    | "-C"
            ) && j + 1 < cargo_part.len()
            {
                build_args.push(a.clone());
                build_args.push(cargo_part[j + 1].clone());
                j += 1;
            } else if a.starts_with('-') {
                build_args.push(a.clone());
            } else {
                let mut extra = cargo_part[j..].to_vec();
                extra.extend(app_args);
                app_args = extra;
                break;
            }
            j += 1;
        }
        return Ok(RustTarget::Cargo { pre, build_args, profile, bin, example, app_args });
    }
    if stem == "rustc" {
        let sep = args.iter().position(|a| a == "--");
        let compile = sep.map_or(args, |k| &args[..k]);
        let app_args = sep.map_or_else(Vec::new, |k| args[k + 1..].to_vec());
        let mut compile_args = Vec::new();
        let mut j = 0;
        while j < compile.len() {
            let a = &compile[j];
            if a == "-o" {
                j += 2;
                continue;
            }
            if a.starts_with("-o") && a.len() > 2 {
                j += 1;
                continue;
            }
            if a == "-C"
                && compile.get(j + 1).is_some_and(|v| v.starts_with("strip="))
            {
                j += 2;
                continue;
            }
            if a.starts_with("-Cstrip=") {
                j += 1;
                continue;
            }
            compile_args.push(a.clone());
            j += 1;
        }
        return Ok(RustTarget::Rustc { compile_args, app_args });
    }
    let bin = if Path::new(exe).is_absolute() { PathBuf::from(exe) } else { root.join(exe) };
    Ok(RustTarget::Direct { bin, app_args: args.to_vec() })
}

fn build_profile_binary(ctx: &Ctx, exe: &str, target: &RustTarget) -> Result<(PathBuf, Vec<String>)> {
    match target {
        RustTarget::Direct { bin, app_args } => Ok((bin.clone(), app_args.clone())),
        RustTarget::Rustc { compile_args, app_args } => {
            let dir = ctx.fast.join("rust-profile");
            fs::create_dir_all(&dir)?;
            let bin = dir.join(if cfg!(windows) { "app.exe" } else { "app" });
            let canonical_root = ctx.root.canonicalize().unwrap_or_else(|_| ctx.root.clone());
            let mut cmd = Command::new(exe);
            cmd.current_dir(&ctx.root)
                .args(compile_args)
                .args(["-C", "debuginfo=1", "-C", "strip=none"])
                .arg(format!("--remap-path-prefix={}=.", ctx.root.display()))
                .arg(format!("--remap-path-prefix={}=.", canonical_root.display()));
            if cfg!(target_os = "macos") {
                cmd.args(["-C", "split-debuginfo=packed"]);
            }
            cmd.arg("-o").arg(&bin);
            let out = output(&mut cmd, exe)?;
            ensure!(out.status.success(), "building Rust profile binary failed:\n{}", tail(&combined(&out), 30));
            ensure_macos_dsym(&bin);
            Ok((bin, app_args.clone()))
        }
        RustTarget::Cargo { pre, build_args, profile, bin, example, app_args } => {
            let target_dir = std::env::var_os(PROFILE_TARGET_ENV)
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| ctx.fast.join("rust-profile-target"));
            fs::create_dir_all(&target_dir)?;
            let _lock = lock_profile_cache(&target_dir)?;
            let profile_dir = match profile.as_str() {
                "dev" | "test" => "debug",
                "bench" => "release",
                other => other,
            };
            let local_names = local_profile_target_names(&ctx.root);
            clean_local_profile_cache(&target_dir.join(profile_dir), &local_names);
            let prof_key = profile.to_ascii_uppercase().replace('-', "_");
            let mut cmd = Command::new(exe);
            cmd.current_dir(&ctx.root)
                .args(pre)
                .arg("build")
                .args(build_args)
                .arg("--message-format=json-render-diagnostics")
                .env("CARGO_TARGET_DIR", &target_dir)
                .env(format!("CARGO_PROFILE_{prof_key}_DEBUG"), "line-tables-only")
                .env(format!("CARGO_PROFILE_{prof_key}_STRIP"), "none");
            if cfg!(target_os = "macos") {
                cmd.env(format!("CARGO_PROFILE_{prof_key}_SPLIT_DEBUGINFO"), "packed");
            }
            let out = output(&mut cmd, exe)?;
            ensure!(
                out.status.success(),
                "building Cargo profile binary failed:\n{}",
                tail(&String::from_utf8_lossy(&out.stderr), 30)
            );
            let wanted = bin
                .clone()
                .or_else(|| example.clone())
                .or_else(|| std::env::var(WORKLOAD_BIN_ENV).ok().filter(|s| !s.is_empty()));
            let stdout = String::from_utf8_lossy(&out.stdout);
            let mut executables: Vec<(String, PathBuf)> = Vec::new();
            for line in stdout.lines() {
                let Ok(msg) = serde_json::from_str::<Value>(line) else { continue };
                if msg.get("reason").and_then(Value::as_str) != Some("compiler-artifact") {
                    continue;
                }
                let Some(path) = msg.get("executable").and_then(Value::as_str) else { continue };
                let name = msg
                    .get("target")
                    .and_then(|t| t.get("name"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                executables.push((name, PathBuf::from(path)));
            }
            let picked = if let Some(want) = &wanted {
                let want_stem = Path::new(want).file_stem().and_then(|s| s.to_str()).unwrap_or(want);
                executables
                    .iter()
                    .rev()
                    .find(|(name, path)| {
                        name == want_stem
                            || path.file_stem().and_then(|s| s.to_str()).is_some_and(|s| s == want_stem)
                    })
                    .map(|(_, p)| p.clone())
            } else {
                (executables.len() == 1).then(|| executables[0].1.clone())
            };
            let bin_path = picked.with_context(|| {
                format!(
                    "could not locate built Cargo executable (found: {})",
                    executables.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>().join(", ")
                )
            })?;
            ensure!(bin_path.is_file(), "built Cargo binary missing: {}", bin_path.display());
            ensure_macos_dsym(&bin_path);
            Ok((bin_path, app_args.clone()))
        }
    }
}

fn ensure_macos_dsym(bin: &Path) {
    if !cfg!(target_os = "macos") {
        return;
    }
    let mut dsym = bin.as_os_str().to_os_string();
    dsym.push(".dSYM");
    if Path::new(&dsym).exists() {
        return;
    }
    let _ = Command::new("dsymutil").arg(bin).stdout(Stdio::null()).stderr(Stdio::null()).status();
}

fn lock_profile_cache(target_dir: &Path) -> Result<File> {
    let lock_path = target_dir.join(".fa-cargo-cache.lock");
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lock_path)
        .with_context(|| format!("opening {}", lock_path.display()))?;
    file.lock().with_context(|| format!("locking {}", lock_path.display()))?;
    Ok(file)
}

fn glob_match_rel(pattern: &str, text: &str) -> bool {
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
        if !t.is_empty() && ((p[0] == b'?' && t[0] != b'/') || p[0] == t[0]) {
            return rec(&p[1..], &t[1..]);
        }
        false
    }
    rec(pattern.as_bytes(), text.as_bytes())
}

fn expand_cargo_glob(root: &Path, pattern: &str) -> Vec<PathBuf> {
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
            let s = name.to_string_lossy();
            if s.starts_with('.') || matches!(s.as_ref(), "target" | "node_modules") {
                continue;
            }
            let child = if rel.as_os_str().is_empty() { PathBuf::from(&name) } else { rel.join(&name) };
            let slash = util::forward_slashes(&child);
            if glob_match_rel(norm, &slash) && root.join(&child).join("Cargo.toml").is_file() {
                found.push(root.join(&child));
            }
            if norm.contains("**") || norm.matches('/').count() >= slash.matches('/').count() {
                queue.push(child);
            }
        }
    }
    found
}

fn extract_quoted_strings(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut chars = raw.chars();
    while let Some(c) = chars.next() {
        if c == '"' || c == '\'' {
            let mut val = String::new();
            for next in chars.by_ref() {
                if next == c {
                    break;
                }
                val.push(next);
            }
            if !val.is_empty() {
                out.push(val);
            }
        }
    }
    out
}

fn scan_manifest_targets(
    dir: &Path,
    canonical_root: &Path,
    visited: &mut BTreeSet<PathBuf>,
    names: &mut BTreeSet<String>,
) {
    let Ok(canon) = dir.canonicalize() else { return };
    if !canon.starts_with(canonical_root) || !visited.insert(canon.clone()) {
        return;
    }
    let Ok(text) = fs::read_to_string(canon.join("Cargo.toml")) else { return };
    let mut section = String::new();
    let mut in_members_array = false;
    let mut member_patterns = Vec::new();
    let mut path_deps = Vec::new();
    for raw_line in text.lines() {
        let line = raw_line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            section = line.to_owned();
            in_members_array = false;
            continue;
        }
        if in_members_array {
            member_patterns.extend(extract_quoted_strings(line));
            if line.contains(']') {
                in_members_array = false;
            }
            continue;
        }
        if section == "[workspace]"
            && let Some(rest) = line.strip_prefix("members")
            && let Some(val) = rest.trim_start().strip_prefix('=')
        {
            member_patterns.extend(extract_quoted_strings(val));
            if val.contains('[') && !val.contains(']') {
                in_members_array = true;
            }
            continue;
        }
        if matches!(
            section.as_str(),
            "[package]" | "[lib]" | "[[bin]]" | "[[example]]" | "[[test]]" | "[[bench]]"
        ) && let Some(rest) = line.strip_prefix("name")
            && let Some(val) = rest.trim_start().strip_prefix('=')
        {
            let clean = val.trim().trim_matches('"').trim_matches('\'');
            if !clean.is_empty() {
                names.insert(clean.to_owned());
                names.insert(clean.replace('-', "_"));
            }
        }
        if let Some(pos) = line.find("path") {
            let after = &line[pos + 4..];
            if let Some(val) = after.trim_start().strip_prefix('=') {
                if let Some(rel) = extract_quoted_strings(val).into_iter().next() {
                    if !rel.ends_with(".rs") {
                        path_deps.push(canon.join(rel));
                    }
                }
            }
        }
    }
    for sub in ["src/bin", "examples", "tests", "benches"] {
        if let Ok(entries) = fs::read_dir(canon.join(sub)) {
            for entry in entries.flatten() {
                let p = entry.path();
                if p.is_file()
                    && p.extension().is_some_and(|e| e == "rs")
                    && let Some(stem) = p.file_stem().and_then(|s| s.to_str())
                {
                    names.insert(stem.to_owned());
                    names.insert(stem.replace('-', "_"));
                } else if p.is_dir()
                    && p.join("main.rs").is_file()
                    && let Some(stem) = p.file_name().and_then(|s| s.to_str())
                {
                    names.insert(stem.to_owned());
                    names.insert(stem.replace('-', "_"));
                }
            }
        }
    }
    for pat in member_patterns {
        for member_dir in expand_cargo_glob(&canon, &pat) {
            scan_manifest_targets(&member_dir, canonical_root, visited, names);
        }
    }
    for dep_dir in path_deps {
        if dep_dir.join("Cargo.toml").is_file() {
            scan_manifest_targets(&dep_dir, canonical_root, visited, names);
        }
    }
}

fn local_profile_target_names(root: &Path) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    let canonical = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    let mut visited = BTreeSet::new();
    scan_manifest_targets(root, &canonical, &mut visited, &mut names);
    names
}

fn clean_local_profile_cache(cache_out: &Path, local_names: &BTreeSet<String>) {
    if !cache_out.is_dir() || local_names.is_empty() {
        return;
    }
    let matches_local = |entry_name: &str| {
        let base = entry_name.split('.').next().unwrap_or(entry_name);
        let prefix = match base.rsplit_once('-') {
            Some((head, hash))
                if hash.len() >= 8 && hash.chars().all(|c| c.is_ascii_alphanumeric()) =>
            {
                head
            }
            _ => base,
        };
        let stripped = prefix.strip_prefix("lib").unwrap_or(prefix);
        [prefix, stripped].iter().any(|c| local_names.contains(*c) || local_names.contains(&c.replace('-', "_")))
    };
    for subdir in [".fingerprint", "deps", "build", "incremental"] {
        let dir = cache_out.join(subdir);
        let Ok(entries) = fs::read_dir(&dir) else { continue };
        for entry in entries.flatten() {
            let name = entry.file_name();
            if matches_local(&name.to_string_lossy()) {
                let p = entry.path();
                if p.is_dir() {
                    let _ = fs::remove_dir_all(&p);
                } else {
                    let _ = fs::remove_file(&p);
                }
            }
        }
    }
    if let Ok(entries) = fs::read_dir(cache_out) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            let s = name.to_string_lossy();
            if matches_local(&s) {
                let p = entry.path();
                if p.is_dir() && s.ends_with(".dSYM") {
                    let _ = fs::remove_dir_all(&p);
                } else if p.is_file() {
                    let _ = fs::remove_file(&p);
                }
            }
        }
    }
}

// ------------------------------------------------------------------ Rust symbol demangler (v0 + legacy)

/// Demangles Rust v0 (`_R...`) and Rust legacy (`_ZN...E`) symbols into readable Rust paths,
/// preserving module/type/method hierarchy while omitting noisy trailing hashes.
pub(crate) fn demangle_rust(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix("__R").or_else(|| trimmed.strip_prefix("_R")) {
        if let Some(demangled) = demangle_v0(rest) {
            return demangled;
        }
    }
    if let Some(rest) = trimmed.strip_prefix("__ZN").or_else(|| trimmed.strip_prefix("_ZN")) {
        if let Some(demangled) = demangle_legacy(rest) {
            return demangled;
        }
    }
    trimmed.to_owned()
}

const MAX_DEMANGLE_STEPS: usize = 4096;
const MAX_DEMANGLE_OUT: usize = 4096;
const MAX_LEGACY_PARTS: usize = 256;

fn demangle_legacy(mut rest: &str) -> Option<String> {
    let mut parts: Vec<String> = Vec::new();
    let mut total_len: usize = 0;
    while !rest.is_empty() && !rest.starts_with('E') {
        if parts.len() >= MAX_LEGACY_PARTS {
            return None;
        }
        let digit_end = rest.find(|c: char| !c.is_ascii_digit())?;
        if digit_end == 0 {
            return None;
        }
        let len: usize = rest[..digit_end].parse().ok()?;
        rest = rest.get(digit_end..)?;
        if len > rest.len() || !rest.is_char_boundary(len) {
            return None;
        }
        let seg = rest.get(..len)?;
        rest = rest.get(len..)?;
        let decoded = unescape_legacy(seg);
        total_len = total_len.checked_add(decoded.len())?.checked_add(2)?;
        if total_len > MAX_DEMANGLE_OUT {
            return None;
        }
        parts.push(decoded);
    }
    if rest != "E" || parts.is_empty() {
        return None;
    }
    // Strip trailing rustc hash component `h<16 hex digits>`.
    if parts.last().is_some_and(|p| p.len() == 17 && p.starts_with('h') && p[1..].chars().all(|c| c.is_ascii_hexdigit()))
    {
        parts.pop();
    }
    Some(parts.join("::"))
}

fn unescape_legacy(seg: &str) -> String {
    let s = seg.strip_prefix('_').filter(|rest| rest.starts_with('$')).unwrap_or(seg);
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < s.len() {
        let rest = &s[i..];
        if rest.starts_with("..") {
            out.push_str("::");
            i += 2;
            continue;
        }
        if let Some(after_dollar) = rest.strip_prefix('$')
            && let Some(end) = after_dollar.find('$')
        {
            let token = &after_dollar[..end];
            let decoded = match token {
                "SP" => Some("@"),
                "BP" => Some("*"),
                "RF" => Some("&"),
                "LT" => Some("<"),
                "GT" => Some(">"),
                "LP" => Some("("),
                "RP" => Some(")"),
                "C" => Some(","),
                _ => None,
            };
            if let Some(ch) = decoded {
                out.push_str(ch);
                i += end + 2;
                continue;
            }
            if let Some(hex) = token.strip_prefix('u')
                && let Ok(code) = u32::from_str_radix(hex, 16)
                && let Some(ch) = char::from_u32(code)
            {
                out.push(ch);
                i += end + 2;
                continue;
            }
        }
        let Some(ch) = rest.chars().next() else { break };
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

struct V0Parser<'a> {
    src: &'a [u8],
    pos: usize,
    depth: usize,
    steps: usize,
    out_bytes: usize,
}

impl<'a> V0Parser<'a> {
    fn new(src: &'a str) -> Self {
        Self { src: src.as_bytes(), pos: 0, depth: 0, steps: 0, out_bytes: 0 }
    }

    fn tick(&mut self) -> Option<()> {
        self.steps = self.steps.checked_add(1)?;
        (self.steps <= MAX_DEMANGLE_STEPS).then_some(())
    }

    fn charge_out(&mut self, bytes: usize) -> Option<()> {
        self.out_bytes = self.out_bytes.checked_add(bytes)?;
        (self.out_bytes <= MAX_DEMANGLE_OUT).then_some(())
    }

    fn peek(&self) -> Option<u8> {
        self.src.get(self.pos).copied()
    }

    fn next(&mut self) -> Option<u8> {
        self.tick()?;
        let b = self.peek()?;
        self.pos += 1;
        Some(b)
    }

    fn eat(&mut self, expected: u8) -> bool {
        if self.peek() == Some(expected) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn base62(&mut self) -> Option<usize> {
        self.tick()?;
        if self.eat(b'_') {
            return Some(0);
        }
        let mut val: usize = 0;
        let mut saw = false;
        while let Some(b) = self.next() {
            if b == b'_' {
                return if saw { val.checked_add(1) } else { None };
            }
            saw = true;
            let digit = match b {
                b'0'..=b'9' => (b - b'0') as usize,
                b'a'..=b'z' => (b - b'a' + 10) as usize,
                b'A'..=b'Z' => (b - b'A' + 36) as usize,
                _ => return None,
            };
            val = val.checked_mul(62)?.checked_add(digit)?;
        }
        None
    }

    fn opt_disambiguator(&mut self) -> Option<usize> {
        if self.eat(b's') { self.base62() } else { Some(0) }
    }

    fn ident(&mut self) -> Option<String> {
        self.tick()?;
        let _punycode = self.eat(b'u');
        let start = self.pos;
        while self.peek().is_some_and(|b| b.is_ascii_digit()) {
            self.tick()?;
            self.pos += 1;
        }
        if self.pos == start {
            return None;
        }
        let len: usize = std::str::from_utf8(self.src.get(start..self.pos)?).ok()?.parse().ok()?;
        if len > 0 {
            let _ = self.eat(b'_');
        }
        let end = self.pos.checked_add(len)?;
        if end > self.src.len() {
            return None;
        }
        self.charge_out(len)?;
        let raw = std::str::from_utf8(self.src.get(self.pos..end)?).ok()?;
        self.pos = end;
        Some(raw.to_owned())
    }

    fn backref<T>(&mut self, f: impl FnOnce(&mut Self) -> Option<T>) -> Option<T> {
        self.tick()?;
        if self.depth >= 64 {
            return None;
        }
        let target = self.base62()?;
        if target >= self.pos {
            return None;
        }
        let saved = self.pos;
        self.pos = target;
        self.depth += 1;
        let res = f(self);
        self.depth -= 1;
        self.pos = saved;
        res
    }

    fn parse_path(&mut self) -> Option<String> {
        self.tick()?;
        if self.depth >= 64 {
            return None;
        }
        self.depth += 1;
        let res = match self.next()? {
            b'C' => {
                let _ = self.opt_disambiguator()?;
                self.ident()
            }
            b'M' => {
                let _ = self.opt_disambiguator()?;
                let _impl_path = self.parse_path()?;
                self.parse_type()
            }
            b'X' => {
                let _ = self.opt_disambiguator()?;
                let _impl_path = self.parse_path()?;
                let ty = self.parse_type()?;
                let tr = self.parse_path()?;
                self.charge_out(6)?;
                Some(format!("<{ty} as {tr}>"))
            }
            b'Y' => {
                let ty = self.parse_type()?;
                let tr = self.parse_path()?;
                self.charge_out(6)?;
                Some(format!("<{ty} as {tr}>"))
            }
            b'N' => {
                let ns = self.next()?;
                let parent = self.parse_path()?;
                let dis = self.opt_disambiguator()?;
                let name = self.ident()?;
                let seg = match ns {
                    b'C' => {
                        if dis == 0 {
                            "{{closure}}".to_owned()
                        } else {
                            format!("{{{{closure#{dis}}}}}")
                        }
                    }
                    b'S' => format!("{{{{shim:{name}}}}}"),
                    _ if name.is_empty() => format!("{{{{item#{dis}}}}}"),
                    _ => name,
                };
                self.charge_out(seg.len() + 2)?;
                if parent.is_empty() { Some(seg) } else { Some(format!("{parent}::{seg}")) }
            }
            b'I' => {
                let path = self.parse_path()?;
                while !self.eat(b'E') {
                    self.skip_generic_arg()?;
                }
                Some(path)
            }
            b'B' => self.backref(Self::parse_path),
            _ => None,
        };
        self.depth -= 1;
        res
    }

    fn skip_generic_arg(&mut self) -> Option<()> {
        self.tick()?;
        match self.peek()? {
            b'L' => {
                self.pos += 1;
                let _ = self.base62()?;
                Some(())
            }
            b'K' => {
                self.pos += 1;
                self.skip_const()
            }
            _ => self.parse_type().map(|_| ()),
        }
    }

    fn skip_const(&mut self) -> Option<()> {
        self.tick()?;
        match self.peek()? {
            b'B' => {
                self.pos += 1;
                self.backref(Self::skip_const)
            }
            b'p' => {
                self.pos += 1;
                Some(())
            }
            _ => {
                let _ = self.parse_type()?;
                if self.eat(b'n') {
                    // negative const
                }
                while let Some(b) = self.next() {
                    if b == b'_' {
                        return Some(());
                    }
                }
                None
            }
        }
    }

    fn parse_type(&mut self) -> Option<String> {
        self.tick()?;
        if self.depth >= 64 {
            return None;
        }
        self.depth += 1;
        let res = match self.peek()? {
            b'a' => { self.pos += 1; self.charge_out(2)?; Some("i8".into()) }
            b'b' => { self.pos += 1; self.charge_out(4)?; Some("bool".into()) }
            b'c' => { self.pos += 1; self.charge_out(4)?; Some("char".into()) }
            b'd' => { self.pos += 1; self.charge_out(3)?; Some("f64".into()) }
            b'e' => { self.pos += 1; self.charge_out(3)?; Some("str".into()) }
            b'f' => { self.pos += 1; self.charge_out(3)?; Some("f32".into()) }
            b'h' => { self.pos += 1; self.charge_out(2)?; Some("u8".into()) }
            b'i' => { self.pos += 1; self.charge_out(5)?; Some("isize".into()) }
            b'j' => { self.pos += 1; self.charge_out(5)?; Some("usize".into()) }
            b'l' => { self.pos += 1; self.charge_out(3)?; Some("i32".into()) }
            b'm' => { self.pos += 1; self.charge_out(3)?; Some("u32".into()) }
            b'n' => { self.pos += 1; self.charge_out(4)?; Some("i128".into()) }
            b'o' => { self.pos += 1; self.charge_out(4)?; Some("u128".into()) }
            b'p' => { self.pos += 1; self.charge_out(1)?; Some("_".into()) }
            b's' => { self.pos += 1; self.charge_out(3)?; Some("i16".into()) }
            b't' => { self.pos += 1; self.charge_out(3)?; Some("u16".into()) }
            b'u' => { self.pos += 1; self.charge_out(2)?; Some("()".into()) }
            b'v' => { self.pos += 1; self.charge_out(3)?; Some("...".into()) }
            b'x' => { self.pos += 1; self.charge_out(3)?; Some("i64".into()) }
            b'y' => { self.pos += 1; self.charge_out(3)?; Some("u64".into()) }
            b'z' => { self.pos += 1; self.charge_out(1)?; Some("!".into()) }
            b'A' => {
                self.pos += 1;
                let inner = self.parse_type()?;
                self.skip_const()?;
                self.charge_out(2)?;
                Some(format!("[{inner}]"))
            }
            b'S' => {
                self.pos += 1;
                let inner = self.parse_type()?;
                self.charge_out(2)?;
                Some(format!("[{inner}]"))
            }
            b'T' => {
                self.pos += 1;
                let mut items = Vec::new();
                while !self.eat(b'E') {
                    items.push(self.parse_type()?);
                    self.charge_out(2)?;
                }
                Some(format!("({})", items.join(", ")))
            }
            b'R' | b'Q' => {
                let mutable = self.next()? == b'Q';
                if self.eat(b'L') {
                    let _ = self.base62()?;
                }
                let inner = self.parse_type()?;
                self.charge_out(5)?;
                Some(if mutable { format!("&mut {inner}") } else { format!("&{inner}") })
            }
            b'P' | b'O' => {
                let mutable = self.next()? == b'O';
                let inner = self.parse_type()?;
                self.charge_out(7)?;
                Some(if mutable { format!("*mut {inner}") } else { format!("*const {inner}") })
            }
            b'F' => {
                self.pos += 1;
                if self.eat(b'G') {
                    let _ = self.base62()?;
                }
                let _ = self.eat(b'U');
                if self.eat(b'K') {
                    if !self.eat(b'C') {
                        let _ = self.ident()?;
                    }
                }
                while !self.eat(b'E') {
                    let _ = self.parse_type()?;
                }
                let _ret = self.parse_type()?;
                self.charge_out(7)?;
                Some("fn(...)".into())
            }
            b'D' => {
                self.pos += 1;
                if self.eat(b'G') {
                    let _ = self.base62()?;
                }
                let mut first_trait = None;
                while !self.eat(b'E') {
                    let tr = self.parse_path()?;
                    if first_trait.is_none() {
                        first_trait = Some(tr);
                    }
                    while self.eat(b'p') {
                        let _ = self.ident()?;
                        let _ = self.parse_type()?;
                    }
                }
                if self.eat(b'L') {
                    let _ = self.base62()?;
                }
                self.charge_out(4)?;
                Some(format!("dyn {}", first_trait.unwrap_or_else(|| "Trait".into())))
            }
            b'B' => {
                self.pos += 1;
                self.backref(Self::parse_type)
            }
            b'C' | b'M' | b'X' | b'Y' | b'N' | b'I' => self.parse_path(),
            _ => None,
        };
        self.depth -= 1;
        res
    }
}

fn demangle_v0(rest: &str) -> Option<String> {
    let mut p = V0Parser::new(rest);
    // Optional decimal encoding version digits before path tag.
    while p.peek().is_some_and(|b| b.is_ascii_digit()) {
        p.pos += 1;
    }
    p.parse_path()
}

/// Cleans a demangled Rust path into a stable function display name, rolling closures
/// up to their enclosing function and dropping redundant crate prefixes.
pub(crate) fn clean_symbol_name(demangled: &str, crate_names: &[String]) -> String {
    let mut s = demangled.trim();
    // Strip trailing closure/shim frames so parallel closures roll up to their owning fn.
    loop {
        if let Some(idx) = s.rfind("::{{closure") {
            s = &s[..idx];
        } else if let Some(idx) = s.rfind("::{{shim") {
            s = &s[..idx];
        } else {
            break;
        }
    }
    // Strip leading crate name (e.g. `miao_find::index::CompactIndex::foo` -> `index::CompactIndex::foo`
    // or for `main::hot_work` -> `hot_work`).
    for crate_name in crate_names {
        let prefix = format!("{crate_name}::");
        if let Some(stripped) = s.strip_prefix(&prefix)
            && !stripped.is_empty()
        {
            s = stripped;
            break;
        }
    }
    // Strip `<crate_name::... as Trait>::method` crate prefix inside trait impls.
    let mut out = s.to_owned();
    for crate_name in crate_names {
        let needle = format!("<{crate_name}::");
        if out.starts_with(&needle) {
            out = format!("<{}", &out[needle.len()..]);
            break;
        }
    }
    out
}

fn leaf_fn_ident(clean_name: &str) -> &str {
    clean_name.rsplit("::").next().unwrap_or(clean_name).trim()
}

// ------------------------------------------------------------------ project source matching

fn read_crate_names(root: &Path) -> Vec<String> {
    let mut names = local_profile_target_names(root);
    names.insert("main".into());
    names.into_iter().filter(|n| !n.contains('-')).collect()
}

fn is_external_source_path(raw: &str) -> bool {
    let norm = raw.replace('\\', "/");
    norm.contains("/.cargo/registry/")
        || norm.contains("/.cargo/git/")
        || norm.contains("/.rustup/")
        || norm.starts_with("/rustc/")
        || norm.contains("/rustc/")
}

fn resolve_project_file(
    raw_path: &str,
    root: &Path,
    canonical_root: &Path,
    cache: &mut HashMap<String, Option<String>>,
) -> Option<String> {
    if let Some(cached) = cache.get(raw_path) {
        return cached.clone();
    }
    let resolved = (|| {
        if is_external_source_path(raw_path) {
            return None;
        }
        let p = Path::new(raw_path);
        let rel = if p.is_absolute() {
            p.strip_prefix(root)
                .or_else(|_| p.strip_prefix(canonical_root))
                .ok()
                .map(Path::to_path_buf)
                .or_else(|| p.canonicalize().ok()?.strip_prefix(canonical_root).ok().map(Path::to_path_buf))
                .or_else(|| {
                    // Fallback when a cached dSYM (matched by Mach-O UUID across identical
                    // checkouts) reports the path of a sibling `/base/<rel>` snapshot.
                    let norm_raw = raw_path.replace('\\', "/");
                    let (_, tail) = norm_raw.rsplit_once("/base/")?;
                    if !tail.is_empty()
                        && !tail.split('/').any(|s| s == "..")
                        && root.join(tail).is_file()
                    {
                        Some(PathBuf::from(tail))
                    } else {
                        None
                    }
                })?
        } else {
            let cleaned = raw_path.strip_prefix("./").unwrap_or(raw_path);
            if cleaned.split('/').any(|s| s == "..") {
                return None;
            }
            let candidate = root.join(cleaned);
            if candidate.is_file() {
                PathBuf::from(cleaned)
            } else {
                return None;
            }
        };
        let norm = util::forward_slashes(&rel);
        let norm = norm.strip_prefix("./").unwrap_or(&norm);
        if norm.is_empty() || !norm.ends_with(".rs") {
            return None;
        }
        // Exclude generated/vendored/build paths.
        let excluded = norm.split('/').any(|seg| {
            matches!(seg, "target" | "vendor" | ".fast" | ".cargo" | "node_modules" | ".git")
        });
        if excluded {
            return None;
        }
        Some(norm.to_owned())
    })();
    cache.insert(raw_path.to_owned(), resolved.clone());
    resolved
}

fn find_fn_line(root: &Path, rel_file: &str, fn_ident: &str, sampled_line: u32, file_cache: &mut HashMap<String, Vec<String>>) -> u32 {
    if fn_ident.is_empty() || !fn_ident.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return sampled_line.max(1);
    }
    let lines = file_cache.entry(rel_file.to_owned()).or_insert_with(|| {
        fs::read_to_string(root.join(rel_file))
            .map(|s| s.lines().map(str::to_owned).collect())
            .unwrap_or_default()
    });
    let needle = format!("fn {fn_ident}");
    let mut best: Option<(u32, u32)> = None;
    for (idx, line) in lines.iter().enumerate() {
        let lineno = (idx as u32) + 1;
        if let Some(pos) = line.find(&needle) {
            let before_ok = pos == 0 || !line.as_bytes()[pos - 1].is_ascii_alphanumeric();
            let after = line.as_bytes().get(pos + needle.len()).copied();
            let after_ok = after.is_none_or(|b| matches!(b, b'(' | b'<' | b' ' | b'\t'));
            if before_ok && after_ok {
                let dist = if sampled_line > 0 && lineno <= sampled_line {
                    sampled_line - lineno
                } else {
                    lineno.abs_diff(sampled_line) + 10_000
                };
                if best.is_none_or(|(_, best_dist)| dist < best_dist) {
                    best = Some((lineno, dist));
                }
            }
        }
    }
    best.map(|(line, _)| line).unwrap_or_else(|| sampled_line.max(1))
}

// ------------------------------------------------------------------ macOS `sample` call-graph parser

const IDLE_LEAF_SYMBOLS: &[&str] = &[
    "_dyld_start",
    "__psynch_cvwait",
    "__psynch_mutexwait",
    "mach_msg2_trap",
    "mach_msg_trap",
    "kevent",
    "kevent64",
    "kevent_qos",
    "__semwait_signal",
    "swtch_pri",
    "__ulock_wait",
    "ulock_wait",
    "syscall_thread_switch",
    "__workq_kernreturn",
    "__select",
    "select",
    "poll",
    "nanosleep",
    "sched_yield",
];

#[derive(Debug, Clone)]
struct SampleFrame {
    symbol: String,
    source_file: Option<String>,
    source_line: u32,
}

#[derive(Debug, Clone)]
struct SampleNode {
    col: usize,
    count: u64,
    children_sum: u64,
    frame: SampleFrame,
}

#[derive(Debug, Default)]
struct FnAcc {
    self_samples: u64,
    total_samples: u64,
    min_line: u32,
}

fn parse_sample_frame_line(line: &str) -> Option<(usize, u64, SampleFrame)> {
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() && matches!(bytes[i], b' ' | b'+' | b'!' | b':' | b'|') {
        i += 1;
    }
    let col = i;
    if i >= bytes.len() || !bytes[i].is_ascii_digit() {
        return None;
    }
    let num_start = i;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    let count: u64 = line[num_start..i].parse().ok()?;
    let rest = line[i..].trim_start();
    if rest.starts_with("Thread_") || rest.is_empty() {
        return None;
    }
    // Format: `<symbol>  (in <image>) [+ <offset>]  [0x...]  [<path>:<line>]`
    let (symbol_raw, after_in) = match rest.find("  (in ") {
        Some(pos) => (&rest[..pos], &rest[pos + 6..]),
        None => (rest, ""),
    };
    let mut source_file = None;
    let mut source_line = 0u32;
    if !after_in.is_empty()
        && let Some(bracket_end) = after_in.rfind(']')
    {
        let trailing = after_in[bracket_end + 1..].trim();
        if let Some((path_part, line_part)) = trailing.rsplit_once(':')
            && let Ok(ln) = line_part.trim().parse::<u32>()
            && !path_part.is_empty()
        {
            source_file = Some(path_part.trim().to_owned());
            source_line = ln;
        }
    }
    Some((
        col,
        count,
        SampleFrame { symbol: symbol_raw.trim().to_owned(), source_file, source_line },
    ))
}

fn is_idle_stack(stack: &[SampleFrame], crate_names: &[String]) -> bool {
    let Some(leaf) = stack.last() else { return true };
    if IDLE_LEAF_SYMBOLS.contains(&leaf.symbol.as_str()) {
        return true;
    }
    // Ignore parked worker-pool threads (e.g. Rayon sleep/park).
    if stack.iter().any(|f| {
        let d = demangle_rust(&f.symbol);
        d.contains("rayon_core::sleep::")
            || d.contains("rayon_core::latch::")
            || d.contains("std::thread::park")
            || (d.contains("dyld4::") && !crate_names.iter().any(|c| d.starts_with(c)))
    }) {
        return true;
    }
    false
}

/// Parses macOS `sample -fullPaths` output and aggregates project-owned Rust functions.
pub(crate) fn parse_macos_sample(
    text: &str,
    root: &Path,
    wall: f64,
    crate_names: &[String],
) -> (Vec<Hotspot>, u64) {
    let canonical_root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    let mut path_cache: HashMap<String, Option<String>> = HashMap::new();
    let mut acc: BTreeMap<(String, String), FnAcc> = BTreeMap::new();
    let mut total_active_samples: u64 = 0;

    let mut in_graph = false;
    let mut stack: Vec<SampleNode> = Vec::new();

    let flush_node = |node: SampleNode,
                      ancestors: &[SampleNode],
                      acc: &mut BTreeMap<(String, String), FnAcc>,
                      total_active: &mut u64,
                      path_cache: &mut HashMap<String, Option<String>>| {
        let self_samples = node.count.saturating_sub(node.children_sum);
        if self_samples == 0 {
            return;
        }
        let mut frames: Vec<SampleFrame> = ancestors.iter().map(|n| n.frame.clone()).collect();
        frames.push(node.frame);
        if is_idle_stack(&frames, crate_names) {
            return;
        }
        // Resolve every project frame on this stack.
        let mut project_frames: Vec<(String, String, u32)> = Vec::new();
        for f in &frames {
            let Some(raw_file) = f.source_file.as_deref() else { continue };
            let Some(rel_file) = resolve_project_file(raw_file, root, &canonical_root, path_cache) else {
                continue;
            };
            let demangled = demangle_rust(&f.symbol);
            let clean = clean_symbol_name(&demangled, crate_names);
            if clean.is_empty() {
                continue;
            }
            project_frames.push((rel_file, clean, f.source_line));
        }
        if project_frames.is_empty() {
            return;
        }
        *total_active += self_samples;
        // Innermost project frame owns attributed self time (including time spent in std/crate callees).
        if let Some((file, name, line)) = project_frames.last() {
            let entry = acc.entry((file.clone(), name.clone())).or_default();
            entry.self_samples += self_samples;
            if *line > 0 && (entry.min_line == 0 || *line < entry.min_line) {
                entry.min_line = *line;
            }
        }
        // Every distinct project function on the stack owns cumulative/total time.
        let mut seen = BTreeSet::new();
        for (file, name, line) in project_frames {
            if seen.insert((file.clone(), name.clone())) {
                let entry = acc.entry((file, name)).or_default();
                entry.total_samples += self_samples;
                if line > 0 && (entry.min_line == 0 || line < entry.min_line) {
                    entry.min_line = line;
                }
            }
        }
    };

    for line in text.lines() {
        if !in_graph {
            if line.trim() == "Call graph:" {
                in_graph = true;
            }
            continue;
        }
        if line.starts_with("Total number in stack")
            || line.starts_with("Sort by top of stack")
            || line.starts_with("Binary images")
        {
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        // New thread header flushes the previous thread's stack.
        if trimmed.split_once(' ').is_some_and(|(n, rest)| {
            n.chars().all(|c| c.is_ascii_digit()) && rest.trim_start().starts_with("Thread_")
        }) {
            while let Some(node) = stack.pop() {
                flush_node(node, &stack, &mut acc, &mut total_active_samples, &mut path_cache);
            }
            continue;
        }
        let Some((col, count, frame)) = parse_sample_frame_line(line) else { continue };
        while stack.last().is_some_and(|top| top.col >= col) {
            if let Some(node) = stack.pop() {
                flush_node(node, &stack, &mut acc, &mut total_active_samples, &mut path_cache);
            }
        }
        if let Some(parent) = stack.last_mut() {
            parent.children_sum = parent.children_sum.saturating_add(count);
        }
        stack.push(SampleNode { col, count, children_sum: 0, frame });
    }
    while let Some(node) = stack.pop() {
        flush_node(node, &stack, &mut acc, &mut total_active_samples, &mut path_cache);
    }

    build_hotspots(acc, total_active_samples, root, wall)
}

/// Parses Linux `perf script -F sym,srcline,dso` output into the same Hotspot format.
#[allow(dead_code)]
pub(crate) fn parse_linux_perf(
    text: &str,
    root: &Path,
    wall: f64,
    crate_names: &[String],
) -> (Vec<Hotspot>, u64) {
    let canonical_root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    let mut path_cache: HashMap<String, Option<String>> = HashMap::new();
    let mut acc: BTreeMap<(String, String), FnAcc> = BTreeMap::new();
    let mut total_active_samples: u64 = 0;

    let mut current: Vec<SampleFrame> = Vec::new();
    let flush = |frames: &mut Vec<SampleFrame>,
                 acc: &mut BTreeMap<(String, String), FnAcc>,
                 total_active: &mut u64,
                 path_cache: &mut HashMap<String, Option<String>>| {
        if frames.is_empty() {
            return;
        }
        // perf script prints leaf-first; reverse to root-first.
        frames.reverse();
        if !is_idle_stack(frames, crate_names) {
            let mut project_frames: Vec<(String, String, u32)> = Vec::new();
            for f in frames.iter() {
                let Some(raw_file) = f.source_file.as_deref() else { continue };
                let Some(rel_file) = resolve_project_file(raw_file, root, &canonical_root, path_cache) else {
                    continue;
                };
                let demangled = demangle_rust(&f.symbol);
                let clean = clean_symbol_name(&demangled, crate_names);
                if !clean.is_empty() {
                    project_frames.push((rel_file, clean, f.source_line));
                }
            }
            if !project_frames.is_empty() {
                *total_active += 1;
                if let Some((file, name, line)) = project_frames.last() {
                    let entry = acc.entry((file.clone(), name.clone())).or_default();
                    entry.self_samples += 1;
                    if *line > 0 && (entry.min_line == 0 || *line < entry.min_line) {
                        entry.min_line = *line;
                    }
                }
                let mut seen = BTreeSet::new();
                for (file, name, line) in project_frames {
                    if seen.insert((file.clone(), name.clone())) {
                        let entry = acc.entry((file, name)).or_default();
                        entry.total_samples += 1;
                        if line > 0 && (entry.min_line == 0 || line < entry.min_line) {
                            entry.min_line = line;
                        }
                    }
                }
            }
        }
        frames.clear();
    };

    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            flush(&mut current, &mut acc, &mut total_active_samples, &mut path_cache);
            continue;
        }
        if !line.starts_with(['\t', ' ']) {
            continue;
        }
        // Example: `    _RNv... (+0x...) /path/src/index.rs:42 (/path/bin)`
        let without_dso = trimmed.rsplit_once(" (").map_or(trimmed, |(head, _)| head).trim();
        let mut parts = without_dso.split_whitespace();
        let Some(sym) = parts.next() else { continue };
        let sym = sym.split('+').next().unwrap_or(sym);
        let mut source_file = None;
        let mut source_line = 0u32;
        if let Some(loc) = without_dso.split_whitespace().last()
            && let Some((p, ln)) = loc.rsplit_once(':')
            && let Ok(n) = ln.parse::<u32>()
            && p.ends_with(".rs")
        {
            source_file = Some(p.to_owned());
            source_line = n;
        }
        current.push(SampleFrame { symbol: sym.to_owned(), source_file, source_line });
    }
    flush(&mut current, &mut acc, &mut total_active_samples, &mut path_cache);
    build_hotspots(acc, total_active_samples, root, wall)
}

fn build_hotspots(
    acc: BTreeMap<(String, String), FnAcc>,
    total_active_samples: u64,
    root: &Path,
    wall: f64,
) -> (Vec<Hotspot>, u64) {
    if total_active_samples == 0 {
        return (Vec::new(), 0);
    }
    let mut file_cache: HashMap<String, Vec<String>> = HashMap::new();
    let denom = total_active_samples as f64;
    let mut functions = Vec::with_capacity(acc.len());
    for ((file, qualname), stats) in acc {
        let leaf = leaf_fn_ident(&qualname);
        let line = find_fn_line(root, &file, leaf, stats.min_line, &mut file_cache);
        let self_share = (stats.self_samples as f64 / denom).clamp(0.0, 1.0);
        let total_share = (stats.total_samples as f64 / denom).clamp(0.0, 1.0);
        let tottime = wall * self_share;
        let cumtime = (wall * total_share).max(tottime);
        let module = file.strip_suffix(".rs").unwrap_or(&file).replace('/', "::");
        functions.push(Hotspot {
            file,
            module: Some(module),
            line,
            name: leaf.to_owned(),
            qualname,
            kind: "function".into(),
            ncalls: 0,
            tottime,
            cumtime,
            share: total_share,
            self_share,
            portability: 0.0,
            blockers: vec!["already written in Rust".into()],
            ..Hotspot::default()
        });
    }
    functions.sort_by(|a, b| {
        b.tottime
            .total_cmp(&a.tottime)
            .then_with(|| b.cumtime.total_cmp(&a.cumtime))
            .then_with(|| a.qualname.cmp(&b.qualname))
    });
    (functions, total_active_samples)
}

// ------------------------------------------------------------------ live capture

#[cfg(target_os = "macos")]
struct ChildGuard(Option<Child>);

#[cfg(target_os = "macos")]
impl ChildGuard {
    fn new(child: Child) -> Self {
        Self(Some(child))
    }

    fn as_mut(&mut self) -> Option<&mut Child> {
        self.0.as_mut()
    }

    fn wait_bounded(&mut self, limit: Duration) -> std::io::Result<Option<std::process::ExitStatus>> {
        let Some(child) = self.0.as_mut() else {
            return Ok(None);
        };
        let deadline = Instant::now() + limit;
        loop {
            if let Some(status) = child.try_wait()? {
                self.0 = None;
                return Ok(Some(status));
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let status = child.wait()?;
                self.0 = None;
                return Ok(Some(status));
            }
            thread::sleep(Duration::from_millis(25));
        }
    }
}

#[cfg(target_os = "macos")]
impl Drop for ChildGuard {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

#[cfg(target_os = "macos")]
fn drain_pipe_bounded(pipe: Option<impl Read + Send + 'static>) -> mpsc::Receiver<String> {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut r) = pipe {
            let _ = r.read_to_end(&mut buf);
        }
        let _ = tx.send(String::from_utf8_lossy(&buf).into_owned());
    });
    rx
}

#[cfg(target_os = "macos")]
fn sample_binary(
    ctx: &Ctx,
    bin: &Path,
    app_args: &[String],
    duration: Option<f64>,
    crate_names: &[String],
) -> Result<(Vec<Hotspot>, f64, String, u64)> {
    let sample_file = ctx.fast.join("rust-sample.txt");
    let _ = fs::remove_file(&sample_file);
    let max_secs = duration.map(|d| d.ceil().max(1.0) as u64).unwrap_or(60);

    let started = Instant::now();
    let mut raw_child = Command::new(bin)
        .args(app_args)
        .current_dir(&ctx.root)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("starting {}", bin.display()))?;
    let pid = raw_child.id();
    let out_rx = drain_pipe_bounded(raw_child.stdout.take());
    let err_rx = drain_pipe_bounded(raw_child.stderr.take());
    // RAII guard ensures `child` is killed and reaped even if spawning `/usr/bin/sample` fails.
    let mut child = ChildGuard::new(raw_child);

    let mut sampler = ChildGuard::new(
        Command::new("/usr/bin/sample")
            .args([
                pid.to_string(),
                max_secs.to_string(),
                "1".to_owned(),
                "-mayDie".to_owned(),
                "-fullPaths".to_owned(),
                "-file".to_owned(),
                sample_file.to_string_lossy().into_owned(),
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .context("starting macOS /usr/bin/sample profiler")?,
    );

    let mut stopped = false;
    let status = if let Some(limit) = duration {
        let deadline = started + Duration::from_secs_f64(limit.max(0.1));
        loop {
            if let Some(st) = child.as_mut().context("missing child")?.try_wait()? {
                child.0 = None;
                break st;
            }
            if Instant::now() >= deadline {
                let c = child.as_mut().context("missing child")?;
                let _ = c.kill();
                stopped = true;
                let st = c.wait()?;
                child.0 = None;
                break st;
            }
            thread::sleep(Duration::from_millis(20));
        }
    } else {
        let st = child.as_mut().context("missing child")?.wait()?;
        child.0 = None;
        st
    };
    let wall = started.elapsed().as_secs_f64();
    let _ = sampler.wait_bounded(Duration::from_secs(15));
    let stdout = out_rx.recv_timeout(Duration::from_secs(2)).unwrap_or_default();
    let stderr = err_rx.recv_timeout(Duration::from_secs(2)).unwrap_or_default();
    let printed = if stderr.is_empty() { stdout } else { format!("{stdout}\n{stderr}") };
    ensure!(
        status.success() || stopped,
        "Rust workload failed during profiling ({status}):\n{}",
        tail(&printed, 20)
    );
    let raw = fs::read_to_string(&sample_file).context("macOS sample produced no profile output")?;
    let (hotspots, total_samples) = parse_macos_sample(&raw, &ctx.root, wall, crate_names);
    Ok((hotspots, wall, printed, total_samples))
}

#[cfg(target_os = "linux")]
fn sample_binary(
    ctx: &Ctx,
    bin: &Path,
    app_args: &[String],
    duration: Option<f64>,
    crate_names: &[String],
) -> Result<(Vec<Hotspot>, f64, String, u64)> {
    let perf_data = ctx.fast.join("rust-perf.data");
    let _ = fs::remove_file(&perf_data);
    let started = Instant::now();
    let mut cmd = Command::new("perf");
    cmd.current_dir(&ctx.root)
        .args(["record", "-F", "999", "-g", "--call-graph", "dwarf", "-o"])
        .arg(&perf_data)
        .arg("--")
        .arg(bin)
        .args(app_args);
    let timeout = duration.map(Duration::try_from_secs_f64).transpose().context("invalid Rust scan duration")?;
    let (ran, stopped) = util::output_for(&mut cmd, "perf (install linux-tools / perf for Rust profiling)", timeout, Duration::from_secs(2))?;
    let wall = started.elapsed().as_secs_f64();
    ensure!(
        ran.status.success() || stopped,
        "Linux perf profiling failed ({}):\n{}",
        ran.status,
        tail(&combined(&ran), 20)
    );
    let script = output(
        Command::new("perf")
            .current_dir(&ctx.root)
            .args(["script", "-i"])
            .arg(&perf_data)
            .args(["-F", "sym,srcline,dso"]),
        "perf script",
    )?;
    ensure!(script.status.success(), "perf script failed:\n{}", tail(&combined(&script), 20));
    let raw = String::from_utf8_lossy(&script.stdout);
    let (hotspots, total_samples) = parse_linux_perf(&raw, &ctx.root, wall, crate_names);
    Ok((hotspots, wall, combined(&ran), total_samples))
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn sample_binary(
    _ctx: &Ctx,
    _bin: &Path,
    _app_args: &[String],
    _duration: Option<f64>,
    _crate_names: &[String],
) -> Result<(Vec<Hotspot>, f64, String, u64)> {
    bail!("native Rust function profiling requires macOS (sample) or Linux (perf)")
}

pub fn profile(ctx: &Ctx, exe: &str, args: &[String], duration: Option<f64>) -> Result<Profile> {
    let target = parse_target(exe, args, &ctx.root)?;
    let (bin, app_args) = build_profile_binary(ctx, exe, &target)?;
    let crate_names = read_crate_names(&ctx.root);
    let (functions, wall, printed, total_samples) = sample_binary(ctx, &bin, &app_args, duration, &crate_names)?;
    ensure!(
        !functions.is_empty(),
        "no project Rust symbols sampled ({total_samples} active samples); ensure the workload runs long enough and has debug symbols"
    );
    let notes = vec![format!(
        "Rust native profile collected {total_samples} active project stack samples (closures rolled up to owning functions)."
    )];
    Ok(Profile { wall, base: ".".into(), functions, notes, output: printed })
}

// Rust is already native; cross-language porting from Rust is not used in 1.x classic bridge.
pub fn record(_ctx: &Ctx, _exe: &str, _args: &[String], _hs: &Hotspot, _out: &Path, _limit: usize) -> Result<Recording> {
    bail!("Rust functions are optimized in Rust directly; use fast-anything plan --native")
}
pub fn scaffold(_ctx: &Ctx, _hs: &Hotspot, _helpers: &[Hotspot], _port: &Port) -> Result<String> {
    bail!("Rust functions are optimized in Rust directly; use fast-anything plan --native")
}
pub fn verify(_ctx: &Ctx, _port: &Port) -> Result<Verify> {
    bail!("Rust functions are optimized in Rust directly; use fast-anything verify")
}
pub fn enable(_ctx: &Ctx, _port: &Port) -> Result<()> {
    bail!("Rust functions are optimized in Rust directly; use fast-anything apply")
}
pub fn disable(_ctx: &Ctx, _port: &Port) -> Result<()> {
    bail!("Rust functions are optimized in Rust directly; use fast-anything undo")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn demangles_rust_v0_and_legacy_symbols() {
        assert_eq!(demangle_rust("_RNvCsl8imeE7Hi1r_4main8hot_work"), "main::hot_work");
        assert_eq!(
            demangle_rust("_RNvNtCslElat0oqjV8_3std2rt19lang_start_internal"),
            "std::rt::lang_start_internal"
        );
        assert_eq!(
            demangle_rust("_RNCINvNtCslElat0oqjV8_3std2rt10lang_startuE0Csl8imeE7Hi1r_4main"),
            "std::rt::lang_start::{{closure}}"
        );
        assert_eq!(
            demangle_rust("_ZN9miao_find5index12CompactIndex26search_filtered_with_scope17h1234567890abcdefE"),
            "miao_find::index::CompactIndex::search_filtered_with_scope"
        );
        assert_eq!(
            clean_symbol_name(
                "miao_find::index::CompactIndex::search_filtered_with_scope::{{closure#0}}",
                &["miao_find".into()]
            ),
            "index::CompactIndex::search_filtered_with_scope"
        );
    }

    #[test]
    fn parses_macos_sample_call_graph_filtering_system_and_std_frames() {
        let dir = std::env::temp_dir().join(format!("fa-rust-parse-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("src")).unwrap();
        fs::write(
            dir.join("src/index.rs"),
            "pub struct CompactIndex;\nimpl CompactIndex {\n    pub fn search_work(&self) {\n        classify(\"a.rs\");\n    }\n}\npub fn classify(name: &str) -> u8 { name.len() as u8 }\n",
        )
        .unwrap();
        let idx = dir.join("src/index.rs");
        let idx = idx.display();
        let sample = [
            "Call graph:".to_string(),
            "    100 Thread_1: Main Thread".to_string(),
            "    + 100 _dyld_start  (in dyld) + 0  [0x100]".to_string(),
            "    100 Thread_2   DispatchQueue_1: com.apple.main-thread  (serial)".to_string(),
            "      100 start  (in dyld) + 100  [0x200]".to_string(),
            "        100 _RNvNtCslElat0oqjV8_3std2rt19lang_start_internal  (in app) + 10  [0x300]  /rustc/abc/library/std/src/rt.rs:171".to_string(),
            format!("          100 _ZN9miao_find5index12CompactIndex11search_work17h0123456789abcdefE  (in app) + 40  [0x400]  {idx}:4"),
            "            60 _ZN12aho_corasick4find17h0123456789abcdefE  (in app) + 20  [0x500]  /Users/x/.cargo/registry/src/aho.rs:10".to_string(),
            format!("            40 _ZN9miao_find5index8classify17h0123456789abcdefE  (in app) + 12  [0x600]  {idx}:7"),
            "    50 Thread_3: rayon-worker".to_string(),
            "      50 __psynch_cvwait  (in libsystem_kernel.dylib) + 8  [0x700]".to_string(),
            String::new(),
            "Total number in stack (recursive counted multiple, when >=5):".to_string(),
        ]
        .join("\n");
        let (hotspots, total) = parse_macos_sample(&sample, &dir, 1.0, &["miao_find".into()]);
        assert_eq!(total, 100, "idle & dyld threads must be excluded");
        assert_eq!(hotspots.len(), 2, "{hotspots:?}");
        // search_work owns the 60 samples spent in third-party aho_corasick, plus 100 total samples.
        assert_eq!(hotspots[0].qualname, "index::CompactIndex::search_work");
        assert_eq!(hotspots[0].file, "src/index.rs");
        assert_eq!(hotspots[0].line, 3);
        assert!((hotspots[0].self_share - 0.6).abs() < 1e-6);
        assert!((hotspots[0].share - 1.0).abs() < 1e-6);
        // classify owns 40 self samples and 40 total samples.
        assert_eq!(hotspots[1].qualname, "index::classify");
        assert_eq!(hotspots[1].line, 7);
        assert!((hotspots[1].self_share - 0.4).abs() < 1e-6);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn parses_linux_perf_script_stacks() {
        let dir = std::env::temp_dir().join(format!("fa-rust-perf-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("src")).unwrap();
        fs::write(dir.join("src/lib.rs"), "pub fn crunch() {}\n").unwrap();
        let src_lib = dir.join("src/lib.rs");
        let perf = format!(
            "app 1234 1.000: 1 cycles:\n\
\t_RNvCsabc_4demo6crunch+0x10 {lib}:1 (/tmp/app)\n\
\tmain+0x20 /rustc/x/rt.rs:10 (/tmp/app)\n\
\n",
            lib = src_lib.display()
        );
        let (hotspots, total) = parse_linux_perf(&perf, &dir, 0.5, &["demo".into()]);
        assert_eq!(total, 1);
        assert_eq!(hotspots.len(), 1);
        assert_eq!(hotspots[0].qualname, "crunch");
        assert_eq!(hotspots[0].file, "src/lib.rs");
        assert_eq!(hotspots[0].line, 1);
        assert!((hotspots[0].self_share - 1.0).abs() < 1e-6);

        // Verify relative `./src/lib.rs` and cross-session cached dSYM `/base/src/lib.rs` resolve cleanly.
        let mut cache = HashMap::new();
        let canon = dir.canonicalize().unwrap();
        assert_eq!(
            resolve_project_file("./src/lib.rs", &dir, &canon, &mut cache).as_deref(),
            Some("src/lib.rs")
        );
        assert_eq!(
            resolve_project_file("/tmp/other-session/base/src/lib.rs", &dir, &canon, &mut cache).as_deref(),
            Some("src/lib.rs")
        );
        assert_eq!(
            resolve_project_file("/rustc/abc/library/std/src/rt.rs", &dir, &canon, &mut cache),
            None
        );
        // P2-3: external crate paths containing `/base/` must never be attributed to project files.
        assert_eq!(
            resolve_project_file(
                "/Users/dev/.cargo/registry/src/index.crates.io-abc/foo-1.0/base/src/lib.rs",
                &dir,
                &canon,
                &mut cache
            ),
            None
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn demangler_handles_malformed_utf8_overflow_and_backref_bombs_without_panic_or_hang() {
        fn encode_base62(n: usize) -> String {
            if n == 0 {
                return "_".to_owned();
            }
            const DIGITS: &[u8] = b"0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ";
            let mut v = n - 1;
            let mut out = Vec::new();
            loop {
                out.push(DIGITS[v % 62] as char);
                v /= 62;
                if v == 0 {
                    break;
                }
            }
            out.reverse();
            out.push('_');
            out.into_iter().collect()
        }

        // 1. Legacy non-ASCII UTF-8 boundary panic case (`_ZN1中E`).
        let s1 = demangle_rust("_ZN1中E");
        assert!(!s1.is_empty());

        // 2. v0 ident length overflow panic case (`usize::MAX`).
        let s2 = demangle_rust("_RC18446744073709551615_a");
        assert_eq!(s2, "_RC18446744073709551615_a");

        // 3. v0 base62 overflow panic case (`u64/usize::MAX` + 1).
        let s3 = demangle_rust("_RCslYGhA16ahyf_1a");
        assert_eq!(s3, "_RCslYGhA16ahyf_1a");

        // 4. 225-byte 17-level 3-way tuple backref bomb with recursion depth < 64 (3^17 leaves).
        let mut rest = String::from("MC1aT");
        let mut prev_off = rest.len();
        rest.push_str("TuuuE");
        for _ in 0..17 {
            let cur_off = rest.len();
            let bref = format!("B{}", encode_base62(prev_off));
            rest.push('T');
            rest.push_str(&bref);
            rest.push_str(&bref);
            rest.push_str(&bref);
            rest.push('E');
            prev_off = cur_off;
        }
        rest.push('E');
        let bomb = format!("_R{rest}");
        assert!(bomb.len() <= 240 && bomb.len() >= 200, "unexpected bomb length: {}", bomb.len());
        let started = Instant::now();
        let s4 = demangle_rust(&bomb);
        let elapsed = started.elapsed();
        assert!(
            elapsed < Duration::from_millis(200),
            "backref bomb took too long: {elapsed:?}"
        );
        assert_eq!(s4, bomb, "budget-exceeded v0 bomb must safely fall back to raw symbol");

        // 5. UTF-8 preservation in unescape_legacy.
        assert_eq!(unescape_legacy("foo$u20$中$C$bar"), "foo 中,bar");
    }

    #[test]
    fn parse_target_treats_bare_timings_as_boolean_flag() {
        let dir = std::env::temp_dir().join(format!("fa-rust-timings-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let args: Vec<String> = ["run", "--release", "--timings", "--bin", "foo"]
            .iter()
            .map(|s| (*s).to_owned())
            .collect();
        let target = parse_target("cargo", &args, &dir).unwrap();
        match target {
            RustTarget::Cargo { bin, profile, .. } => {
                assert_eq!(profile, "release");
                assert_eq!(bin.as_deref(), Some("foo"));
            }
            other => panic!("expected Cargo target, got {other:?}"),
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn read_crate_names_discovers_workspace_members() {
        let dir = std::env::temp_dir().join(format!("fa-rust-ws-crates-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("crates/my-core")).unwrap();
        fs::write(
            dir.join("Cargo.toml"),
            "[workspace]\nmembers = [\"crates/*\"]\n",
        )
        .unwrap();
        fs::write(
            dir.join("crates/my-core/Cargo.toml"),
            "[package]\nname = \"my-core\"\nversion = \"0.1.0\"\n",
        )
        .unwrap();
        let names = read_crate_names(&dir);
        assert!(names.contains(&"my_core".to_owned()), "names={names:?}");
        let _ = fs::remove_dir_all(&dir);
    }
}
