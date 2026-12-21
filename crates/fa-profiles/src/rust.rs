//! Rust: function timing for a Cargo or `rustc` program.
//!
//! A timer guard goes at the top of every function in a private copy of the sources, the program is
//! built into its own target folder and run once. The same code runs on Windows, Linux and macOS:
//! nothing depends on a system sampler or on debug symbols. The sources are put back as soon as
//! the build ends, and the project's own `target/` is never touched.

use crate::native::Patches;
use crate::sha256;
use crate::state::Ctx;
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use tree_sitter::{Node, Parser};

const RUNTIME: &str = include_str!("rust/runtime.rs");
/// The build command of the project (`checks.build`), as a JSON array, when the workload is the built program.
pub const BUILD_ENV: &str = "FAST_ANYTHING_BUILD";
/// A function this short without a loop is counted inside its callers: the timer would cost more than it does.
const SMALL_LINES: usize = 3;
const MAX_FUNCTIONS: usize = 200;

fn tool(program: &str) -> String {
    Path::new(program).file_stem().unwrap_or_default().to_string_lossy().to_ascii_lowercase()
}

fn slashes(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

/// The parts of a path after its `target` folder: `["release", "examples", "bench.exe"]`.
fn under_target(program: &str) -> Option<Vec<String>> {
    let parts: Vec<String> =
        program.replace('\\', "/").split('/').filter(|p| !p.is_empty() && *p != ".").map(str::to_owned).collect();
    let at = parts.iter().position(|p| p == "target")?;
    (parts.len() - at > 2).then(|| parts[at + 1..].to_vec())
}

/// Whether this command is a Rust program this profiler can build and time.
pub fn handles(argv: &[String]) -> bool {
    let Some(program) = argv.first() else { return false };
    match tool(program).as_str() {
        "cargo" => subcommand(argv).is_some_and(|(_, sub)| sub == "run"),
        "rustc" => true,
        _ => under_target(program).is_some(),
    }
}

/// The index and name of the cargo subcommand (after `+toolchain` and global flags).
fn subcommand(argv: &[String]) -> Option<(usize, &str)> {
    argv.iter()
        .enumerate()
        .skip(1)
        .find(|(_, a)| !a.starts_with('-') && !a.starts_with('+'))
        .map(|(i, a)| (i, a.as_str()))
}

// ------------------------------------------------------------------ functions in a source file

#[derive(Debug, Clone, PartialEq)]
struct Found {
    /// 1-based line of the `fn`.
    line: u32,
    name: String,
    qualname: String,
    /// Byte offset right after the body's `{` (and its inner attributes).
    insert: usize,
    /// A top-level `fn main`: where the profile is written from.
    main: bool,
}

fn text_at<'a>(node: Node<'_>, source: &'a str) -> &'a str {
    &source[node.byte_range()]
}

fn parse(source: &str) -> Result<tree_sitter::Tree> {
    let mut parser = Parser::new();
    parser.set_language(&tree_sitter_rust::LANGUAGE.into()).context("initializing the Rust parser")?;
    parser.parse(source, None).context("parsing Rust source")
}

/// A type as it reads in a path: `Vec<T>` is `Vec`, `&mut Mesh` is `Mesh`.
fn type_name(text: &str) -> String {
    let text = text.trim().trim_start_matches('&').trim_start_matches("mut ").trim_start_matches("dyn ").trim();
    let end = text.find(['<', ' ', '\n']).unwrap_or(text.len());
    text[..end].rsplit("::").next().unwrap_or_default().to_string()
}

fn small(body: &str) -> bool {
    body.lines().filter(|l| !l.trim().is_empty()).count() <= SMALL_LINES + 2
        && !["for ", "while ", "loop", "iter", "fold", "collect", "extend"].iter().any(|w| body.contains(w))
}

fn collect(node: Node<'_>, source: &str, scope: &[String], top: bool, out: &mut Vec<Found>) {
    let mut cursor = node.walk();
    let children: Vec<Node<'_>> = node.named_children(&mut cursor).collect();
    let mut attributes = String::new();
    for child in children {
        match child.kind() {
            "attribute_item" => {
                attributes.push_str(text_at(child, source));
                continue;
            }
            "function_item" => {
                let (Some(name), Some(body)) = (child.child_by_field_name("name"), child.child_by_field_name("body"))
                else {
                    attributes.clear();
                    continue;
                };
                let name = text_at(name, source).to_string();
                let mut c = child.walk();
                let modifiers: String = child
                    .children(&mut c)
                    .filter(|n| n.kind() == "function_modifiers")
                    .map(|n| text_at(n, source))
                    .collect();
                let skipped = modifiers.split_whitespace().any(|m| m == "const" || m == "async")
                    || attributes.contains("inline(always)")
                    || attributes.contains("naked")
                    || attributes.contains("proc_macro")
                    || attributes.contains("panic_handler")
                    || attributes.contains("global_allocator");
                let main = top && scope.is_empty() && name == "main";
                let mut inner = scope.to_vec();
                inner.push(name.clone());
                if !skipped && (main || !small(text_at(body, source))) {
                    let mut insert = body.start_byte() + 1;
                    let mut b = body.walk();
                    for n in body.named_children(&mut b) {
                        if n.kind() == "inner_attribute_item" {
                            insert = n.end_byte();
                        } else if n.kind() != "line_comment" && n.kind() != "block_comment" {
                            break;
                        }
                    }
                    out.push(Found {
                        line: child.start_position().row as u32 + 1,
                        qualname: inner.join("::"),
                        name,
                        insert,
                        main,
                    });
                }
                if !skipped {
                    collect(body, source, &inner, false, out);
                }
            }
            "impl_item" | "trait_item" | "mod_item" => {
                let label = match child.kind() {
                    "impl_item" => child.child_by_field_name("type").map(|n| type_name(text_at(n, source))),
                    _ => child.child_by_field_name("name").map(|n| text_at(n, source).to_string()),
                };
                if let Some(body) = child.child_by_field_name("body") {
                    let mut inner = scope.to_vec();
                    inner.extend(label.filter(|l| !l.is_empty()));
                    collect(body, source, &inner, false, out);
                }
            }
            // Statements and expressions can hold nested functions.
            "macro_invocation" | "macro_definition" | "line_comment" | "block_comment" => {}
            _ if !top || child.kind() == "expression_statement" => collect(child, source, scope, false, out),
            _ => {}
        }
        attributes.clear();
    }
}

fn functions(source: &str) -> Result<Vec<Found>> {
    let tree = parse(source)?;
    let mut out = Vec::new();
    collect(tree.root_node(), source, &[], true, &mut out);
    Ok(out)
}

/// `source` with a timer at the top of each function; ids count up from `first`.
fn instrument(source: &str, found: &[Found], first: usize, entry: bool) -> String {
    let mut at: Vec<(usize, String)> = found
        .iter()
        .enumerate()
        .map(|(i, f)| {
            let main = if f.main && entry { " let _fa_prof_main = ::fa_prof_rt::main();" } else { "" };
            (f.insert, format!("{main} let _fa_prof = ::fa_prof_rt::enter({});", first + i))
        })
        .collect();
    at.sort_by_key(|(offset, _)| *offset);
    let mut out = String::with_capacity(source.len() + at.len() * 48);
    let mut last = 0;
    for (offset, text) in at {
        out.push_str(&source[last..offset]);
        out.push_str(&text);
        last = offset;
    }
    out.push_str(&source[last..]);
    out
}

// ------------------------------------------------------------------ what to build

#[derive(Debug, PartialEq)]
enum Plan {
    /// `cargo run ...`: one command builds and runs.
    CargoRun { args: Vec<String> },
    /// A program under `target/`: built by `build`, then run from the profile target folder.
    Built { build: Vec<String>, program: Vec<String>, args: Vec<String> },
    /// `rustc main.rs`: compiled directly.
    Rustc { args: Vec<String> },
}

/// Flags that would refuse the temporary dependency on the timer runtime.
fn unlocked(args: &[String]) -> Vec<String> {
    args.iter().filter(|a| !matches!(a.as_str(), "--locked" | "--frozen")).cloned().collect()
}

fn executable(name: &str) -> &str {
    name.strip_suffix(".exe").unwrap_or(name)
}

/// The cargo build that produces a program under `target/`, from where it sits.
fn build_for(parts: &[String]) -> Result<Vec<String>> {
    let mut build = vec!["cargo".to_string(), "build".to_string()];
    let mut rest = parts;
    // target/<triple>/<profile>/...
    if rest.len() > 2 && rest[0].matches('-').count() >= 2 {
        build.extend(["--target".to_string(), rest[0].clone()]);
        rest = &rest[1..];
    }
    match rest[0].as_str() {
        "debug" => {}
        "release" => build.push("--release".into()),
        other => build.extend(["--profile".to_string(), other.to_string()]),
    }
    match &rest[1..] {
        [name] => build.extend(["--bin".to_string(), executable(name).to_string()]),
        [kind, name] if kind == "examples" => build.extend(["--example".to_string(), executable(name).to_string()]),
        _ => bail!("no cargo target is known for target/{}", parts.join("/")),
    }
    Ok(build)
}

fn plan(argv: &[String], build: Option<Vec<String>>) -> Result<Plan> {
    let program = argv.first().context("no command")?;
    match tool(program).as_str() {
        "cargo" => {
            ensure!(subcommand(argv).is_some_and(|(_, sub)| sub == "run"), "only `cargo run` can be profiled");
            Ok(Plan::CargoRun { args: unlocked(argv) })
        }
        "rustc" => Ok(Plan::Rustc { args: argv.to_vec() }),
        _ => {
            let parts = under_target(program).context("not a program under target/")?;
            let build = match build {
                Some(b) if b.first().is_some_and(|p| tool(p) == "cargo") => unlocked(&b),
                Some(_) => bail!("checks.build is not a cargo command"),
                None => build_for(&parts)?,
            };
            Ok(Plan::Built { build, program: parts, args: argv[1..].to_vec() })
        }
    }
}

// ------------------------------------------------------------------ the sources of the project

struct Package {
    manifest: PathBuf,
    /// Source files, with whether each is the root of a program (`fn main` writes the profile).
    files: Vec<(PathBuf, bool)>,
}

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else { return };
    for e in entries.flatten() {
        let path = e.path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|x| x == "rs") {
            out.push(path);
        }
    }
}

fn failure(what: &str, out: &Output) -> String {
    let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
    format!("{what} ({}):\n{}", out.status, lines[lines.len().saturating_sub(25)..].join("\n"))
}

/// The packages of the workspace at `root` that can take timers.
fn packages(root: &Path, args: &[String]) -> Result<(Vec<Package>, Vec<String>)> {
    let mut cmd = Command::new("cargo");
    cmd.current_dir(root).args(["metadata", "--no-deps", "--format-version", "1"]);
    if let Some(i) = args.iter().position(|a| a == "--manifest-path") {
        cmd.args(args.iter().skip(i).take(2));
    }
    let out = cmd.output().context("running cargo metadata: is cargo installed?")?;
    ensure!(out.status.success(), "{}", failure("cargo metadata failed", &out));
    let meta: Value = serde_json::from_slice(&out.stdout).context("reading cargo metadata")?;
    let root = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let (mut found, mut notes) = (Vec::new(), Vec::new());
    for p in meta["packages"].as_array().into_iter().flatten() {
        let name = p["name"].as_str().unwrap_or_default();
        let manifest = PathBuf::from(p["manifest_path"].as_str().unwrap_or_default());
        let manifest = fs::canonicalize(&manifest).unwrap_or(manifest);
        let Some(dir) = manifest.parent().filter(|d| d.starts_with(&root)) else { continue };
        let targets: Vec<&Value> = p["targets"].as_array().into_iter().flatten().collect();
        let kind = |t: &Value, k: &str| t["kind"].as_array().is_some_and(|a| a.iter().any(|x| x == k));
        if targets.iter().any(|t| kind(t, "proc-macro")) {
            notes.push(format!(
                "{name} is a procedural macro crate: its functions run at build time and are not timed."
            ));
            continue;
        }
        let mut files = Vec::new();
        rust_files(&dir.join("src"), &mut files);
        let mut entries = Vec::new();
        for t in &targets {
            let path = PathBuf::from(t["src_path"].as_str().unwrap_or_default());
            let path = fs::canonicalize(&path).unwrap_or(path);
            if kind(t, "bin") || kind(t, "example") {
                entries.push(path.clone());
                files.push(path);
            } else if kind(t, "lib") || kind(t, "rlib") || kind(t, "cdylib") || kind(t, "dylib") {
                files.push(path);
            }
        }
        let mut files: Vec<PathBuf> = files.into_iter().map(|f| fs::canonicalize(&f).unwrap_or(f)).collect();
        files.sort();
        files.dedup();
        let roots: Vec<&PathBuf> = targets
            .iter()
            .filter(|t| !kind(t, "custom-build") && !kind(t, "test") && !kind(t, "bench"))
            .filter_map(|t| t["src_path"].as_str())
            .map(PathBuf::from)
            .map(|f| fs::canonicalize(&f).unwrap_or(f))
            .filter_map(|f| files.iter().find(|x| **x == f))
            .collect();
        if roots
            .iter()
            .any(|f| fs::read_to_string(f).is_ok_and(|t| t.contains("#![no_std]") || t.contains("#![no_main]")))
        {
            notes.push(format!("{name} is no_std or no_main: its functions are not timed."));
            continue;
        }
        let files = files.into_iter().map(|f| (entries.contains(&f), f)).map(|(e, f)| (f, e)).collect();
        found.push(Package { manifest, files });
    }
    Ok((found, notes))
}

// ------------------------------------------------------------------ the profile build

/// A scratch folder outside the checkout, removed when the profile ends.
struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// The target folder of profile builds of this project: kept between scans, so dependencies build once.
fn target_dir(root: &Path) -> PathBuf {
    let key = fs::read(root.join("Cargo.lock")).or_else(|_| fs::read(root.join("Cargo.toml"))).unwrap_or_default();
    let name = sha256::hex(&[slashes(&std::env::temp_dir()).as_bytes(), &key].concat());
    std::env::temp_dir().join("fast-anything-rust-profile").join(&name[..16])
}

struct Timed {
    path: PathBuf,
    found: Found,
}

fn stats(profile: &Value, timed: &[Timed], root: &Path) -> (f64, Vec<Value>) {
    let wall = profile["wall"].as_f64().unwrap_or(0.0);
    let inside = profile["inside_ns"].as_f64().unwrap_or(0.0);
    let outside = profile["outside_ns"].as_f64().unwrap_or(0.0);
    let mut out = Vec::new();
    for (id, t) in timed.iter().enumerate() {
        let Some(s) = profile["stats"][id.to_string()].as_array() else { continue };
        let n = |i: usize| s.get(i).and_then(Value::as_f64).unwrap_or(0.0);
        let (calls, own, total, children, nested) = (n(0), n(1), n(2), n(3), n(4));
        // Take the cost of the timers themselves back out.
        let own = (own - calls * inside - children * outside).max(0.0) / 1e9;
        let total = ((total - calls * inside - nested * (inside + outside)).max(0.0) / 1e9).max(own);
        let rel = t.path.strip_prefix(root).unwrap_or(&t.path);
        out.push(json!({
            "name": t.found.qualname, "file": slashes(rel), "line": t.found.line, "calls": calls as u64,
            // No share: the caller sets it against the clean, untimed run.
            "self": own, "total": total,
            "portable": false, "blockers": [],
        }));
    }
    out.sort_by(|a, b| b["self"].as_f64().partial_cmp(&a["self"].as_f64()).unwrap_or(std::cmp::Ordering::Equal));
    out.truncate(MAX_FUNCTIONS);
    (wall, out)
}

fn run(mut cmd: Command, what: &str) -> Result<Output> {
    let out = cmd.output().with_context(|| format!("{what}: could not start"))?;
    ensure!(out.status.success(), "{}", failure(what, &out));
    Ok(out)
}

/// Times the functions of the Rust program `argv` builds or is. `{"functions", "notes", "wall"}`.
pub fn measure(root: &Path, argv: &[String]) -> Result<Value> {
    let build: Option<Vec<String>> = std::env::var(BUILD_ENV).ok().and_then(|text| serde_json::from_str(&text).ok());
    let plan = plan(argv, build)?;
    let ctx = Ctx::open_or_reset(root)?;
    let root = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    let scratch = Scratch(std::env::temp_dir().join(format!("fast-anything-rust-{}-{stamp}", std::process::id())));
    fs::create_dir_all(scratch.0.join("rt/src"))?;
    let report = scratch.0.join("profile.json");

    // Which files take timers.
    let (sources, manifests, mut notes): (Vec<(PathBuf, bool)>, Vec<PathBuf>, Vec<String>) = match &plan {
        Plan::Rustc { args } => {
            let main = args.iter().skip(1).find(|a| a.ends_with(".rs")).context("no .rs file in the rustc command")?;
            let main = fs::canonicalize(root.join(main)).with_context(|| format!("{main} is missing"))?;
            let mut files = Vec::new();
            rust_files(main.parent().unwrap_or(&root), &mut files);
            let files = files
                .into_iter()
                .map(|f| fs::canonicalize(&f).unwrap_or(f))
                .filter(|f| !f.components().any(|c| c.as_os_str() == "target" || c.as_os_str() == ".fast"))
                .map(|f| (f == main, f))
                .map(|(e, f)| (f, e))
                .collect();
            (files, Vec::new(), Vec::new())
        }
        Plan::CargoRun { args } | Plan::Built { build: args, .. } => {
            let (packages, notes) = packages(&root, args)?;
            let manifests = packages.iter().map(|p| p.manifest.clone()).collect();
            (packages.into_iter().flat_map(|p| p.files).collect(), manifests, notes)
        }
    };

    let mut timed: Vec<Timed> = Vec::new();
    let mut edits: Vec<(PathBuf, String)> = Vec::new();
    for (path, entry) in &sources {
        let Ok(source) = fs::read_to_string(path) else { continue };
        let found = functions(&source)?;
        if found.is_empty() {
            continue;
        }
        edits.push((path.clone(), instrument(&source, &found, timed.len(), *entry)));
        timed.extend(found.into_iter().map(|found| Timed { path: path.clone(), found }));
    }
    ensure!(!timed.is_empty(), "no Rust function to time was found");

    fs::write(scratch.0.join("rt/src/lib.rs"), format!("{RUNTIME}\nconst COUNT: usize = {};\n", timed.len()))?;
    fs::write(
        scratch.0.join("rt/Cargo.toml"),
        "[package]\nname = \"fa_prof_rt\"\nversion = \"0.0.0\"\nedition = \"2021\"\n\n[lib]\npath = \"src/lib.rs\"\n\n[workspace]\n",
    )?;

    let target = target_dir(&root);
    fs::create_dir_all(&target)?;
    let lock =
        fs::OpenOptions::new().create(true).truncate(false).write(true).open(target.join("fast-anything.lock"))?;
    fs2::FileExt::lock_exclusive(&lock).context("waiting for another Rust profile build")?;

    let mut patches = Patches::new(&ctx)?;
    for (path, text) in &edits {
        patches.write(path, text)?;
    }
    let dependency = format!("\n[dependencies.fa_prof_rt]\npath = \"{}\"\n", slashes(&scratch.0.join("rt")));
    for manifest in &manifests {
        let text = fs::read_to_string(manifest)?;
        patches.write(manifest, &format!("{text}{dependency}"))?;
    }
    // The temporary dependency changes the lock file (or makes one): it goes back with the rest.
    let lock_file = root.join("Cargo.lock");
    let had_lock = lock_file.exists();
    if !manifests.is_empty() && had_lock {
        patches.write_bytes(&lock_file, &fs::read(&lock_file)?)?;
    }
    if let Plan::Rustc { .. } = plan
        && let Some((path, text)) = edits.iter().find(|(p, _)| sources.iter().any(|(s, entry)| *entry && s == p))
    {
        // Without --edition a program is Rust 2015, where a crate has to be declared.
        patches.write(path, &format!("{text}\nextern crate fa_prof_rt;\n"))?;
    }

    let cargo = |args: &[String]| {
        let mut cmd = Command::new(&args[0]);
        cmd.current_dir(&root).args(&args[1..]).env("CARGO_TARGET_DIR", &target).env("FAST_ANYTHING_PROF_OUT", &report);
        cmd
    };
    let ran = match &plan {
        Plan::CargoRun { args } => run(cargo(args), "the profile build or the program failed"),
        Plan::Built { build, program, args } => run(cargo(build), "the profile build failed").and_then(|_| {
            let exe = program.iter().fold(target.clone(), |p, part| p.join(part));
            let mut cmd = Command::new(&exe);
            cmd.current_dir(&root).args(args).env("FAST_ANYTHING_PROF_OUT", &report);
            run(cmd, "the program failed")
        }),
        Plan::Rustc { args } => {
            let lib = scratch.0.join("libfa_prof_rt.rlib");
            let mut rt = Command::new(&args[0]);
            rt.current_dir(&root)
                .args(["--edition", "2021", "-O", "--crate-type", "rlib", "--crate-name", "fa_prof_rt", "-o"])
                .arg(&lib)
                .arg(scratch.0.join("rt/src/lib.rs"));
            let exe = scratch.0.join(if cfg!(windows) { "program.exe" } else { "program" });
            run(rt, "building the timer runtime failed").and_then(|_| {
                let mut cmd = Command::new(&args[0]);
                let mut it = args[1..].iter();
                while let Some(a) = it.next() {
                    if a == "-o" {
                        it.next();
                    } else if !(a.starts_with("-o") && a.len() > 2) {
                        cmd.arg(a);
                    }
                }
                cmd.current_dir(&root).arg("--extern").arg(format!("fa_prof_rt={}", lib.display())).arg("-o").arg(&exe);
                run(cmd, "the profile build failed")?;
                let mut program = Command::new(&exe);
                program.current_dir(&root).env("FAST_ANYTHING_PROF_OUT", &report);
                run(program, "the program failed")
            })
        }
    };
    patches.restore()?;
    if !manifests.is_empty() && !had_lock {
        let _ = fs::remove_file(&lock_file);
    }
    let _ = fs2::FileExt::unlock(&lock);
    ran?;

    let text = fs::read_to_string(&report)
        .context("the program wrote no profile: does `main` return normally (not through process::exit)?")?;
    let profile: Value = serde_json::from_str(&text).context("the profile is not valid JSON")?;
    let (wall, functions) = stats(&profile, &timed, &root);
    let by_file: BTreeMap<&Path, usize> = timed.iter().fold(BTreeMap::new(), |mut m, t| {
        *m.entry(t.path.as_path()).or_default() += 1;
        m
    });
    notes.insert(
        0,
        format!(
            "Timed {} Rust functions in {} files with timers in a private build; times exclude the cost of the timers. A function of up to {SMALL_LINES} lines without a loop counts inside its callers.",
            timed.len(),
            by_file.len()
        ),
    );
    Ok(json!({"functions": functions, "notes": notes, "wall": wall}))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(items: &[&str]) -> Vec<String> {
        items.iter().map(|x| x.to_string()).collect()
    }

    const SOURCE: &str = r#"#![allow(dead_code)]
use std::collections::HashMap;

pub struct Mesh { co: Vec<f32> }

fn tiny(a: i32) -> i32 { a + 1 }

pub const fn fixed() -> u32 { 4 }

async fn later() { for _ in 0..3 {} }

#[inline(always)]
fn forced(v: &[u32]) -> u32 { let mut t = 0; for x in v { t += x; } t }

pub fn total(values: &[u32]) -> u32 {
    #![allow(unused)]
    let mut sum = 0;
    for v in values {
        sum += v;
    }
    sum
}

impl Mesh {
    pub fn verts(&self) -> usize { self.co.len() / 3 }

    pub fn area<T: Into<f64>>(&self, scale: T) -> f64 {
        fn helper(x: &[f32]) -> f64 {
            x.iter().map(|v| *v as f64).sum()
        }
        helper(&self.co) * scale.into()
    }
}

mod inner {
    pub trait Shape {
        fn sides(&self) -> usize;
        fn corners(&self) -> usize {
            let mut n = 0;
            while n < self.sides() { n += 1; }
            n
        }
    }
}

fn main() {
    println!("{}", total(&[1, 2, 3]));
}
"#;

    #[test]
    fn functions_worth_timing_are_found_with_their_paths() {
        let found = functions(SOURCE).unwrap();
        let names: Vec<&str> = found.iter().map(|f| f.qualname.as_str()).collect();
        assert_eq!(names, ["total", "Mesh::area", "Mesh::area::helper", "inner::Shape::corners", "main"]);
        assert_eq!(found[0].line, 15);
        assert!(found.iter().all(|f| f.main == (f.name == "main")));
    }

    #[test]
    fn timers_keep_every_line_where_it_was_and_follow_inner_attributes() {
        let found = functions(SOURCE).unwrap();
        let out = instrument(SOURCE, &found, 7, true);
        assert_eq!(out.lines().count(), SOURCE.lines().count());
        assert!(out.contains("#![allow(unused)] let _fa_prof = ::fa_prof_rt::enter(7);"));
        assert!(
            out.contains(
                "fn main() { let _fa_prof_main = ::fa_prof_rt::main(); let _fa_prof = ::fa_prof_rt::enter(11);"
            )
        );
        assert!(!instrument(SOURCE, &found, 0, false).contains("fa_prof_rt::main"));
        assert!(out.contains("fn tiny(a: i32) -> i32 { a + 1 }"));
    }

    #[test]
    fn commands_map_to_a_build_and_a_program() {
        assert!(handles(&s(&["cargo", "run", "--release"])));
        assert!(handles(&s(&["cargo", "+nightly", "-q", "run"])));
        assert!(!handles(&s(&["cargo", "test"])));
        assert!(handles(&s(&["rustc", "-O", "main.rs"])));
        assert!(handles(&s(&["target/release/app"])));
        assert!(!handles(&s(&["./run.sh"])) && !handles(&s(&["ruby", "target.rb"])));
        assert_eq!(
            plan(&s(&["cargo", "run", "--locked", "--release", "--", "9"]), None).unwrap(),
            Plan::CargoRun { args: s(&["cargo", "run", "--release", "--", "9"]) }
        );
        assert_eq!(
            plan(&s(&["target\\release\\examples\\bench.exe", "1500"]), None).unwrap(),
            Plan::Built {
                build: s(&["cargo", "build", "--release", "--example", "bench"]),
                program: s(&["release", "examples", "bench.exe"]),
                args: s(&["1500"]),
            }
        );
        assert_eq!(
            plan(&s(&["./target/x86_64-unknown-linux-gnu/debug/app"]), None).unwrap(),
            Plan::Built {
                build: s(&["cargo", "build", "--target", "x86_64-unknown-linux-gnu", "--bin", "app"]),
                program: s(&["x86_64-unknown-linux-gnu", "debug", "app"]),
                args: vec![],
            }
        );
        let given = s(&["cargo", "build", "--release", "--locked", "-p", "geom", "--example", "bench"]);
        assert_eq!(
            plan(&s(&["target/release/examples/bench"]), Some(given)).unwrap(),
            Plan::Built {
                build: s(&["cargo", "build", "--release", "-p", "geom", "--example", "bench"]),
                program: s(&["release", "examples", "bench"]),
                args: vec![],
            }
        );
        assert!(plan(&s(&["target/release/app"]), Some(s(&["make"]))).is_err());
    }

    #[test]
    fn timer_cost_is_taken_out_of_own_and_total_time() {
        let found = Found { line: 3, name: "hot".into(), qualname: "Mesh::hot".into(), insert: 0, main: false };
        let root = Path::new("/p");
        let timed = [
            Timed { path: PathBuf::from("/p/src/lib.rs"), found: found.clone() },
            Timed { path: PathBuf::from("/p/src/lib.rs"), found: Found { qualname: "cold".into(), ..found } },
        ];
        // 1000 calls of 1 ms each; every call makes 10 child calls. Timer: 100 ns inside, 50 ns outside.
        let profile = json!({"wall": 2.0, "inside_ns": 100.0, "outside_ns": 50.0,
            "stats": {"0": [1000, 1_000_600_000u64, 1_501_600_000u64, 10_000, 10_000]}});
        let (wall, list) = stats(&profile, &timed, root);
        assert_eq!((wall, list.len()), (2.0, 1));
        assert_eq!((list[0]["name"].as_str(), list[0]["file"].as_str()), (Some("Mesh::hot"), Some("src/lib.rs")));
        assert!((list[0]["self"].as_f64().unwrap() - 1.0).abs() < 1e-9, "{}", list[0]);
        assert!((list[0]["total"].as_f64().unwrap() - 1.5).abs() < 1e-9, "{}", list[0]);
        assert!(list[0].get("share").is_none());
    }

    fn cargo() -> bool {
        Command::new("cargo").arg("--version").output().is_ok_and(|o| o.status.success())
    }

    /// A fresh folder for one test, removed when the test ends.
    fn test_dir(name: &str) -> Scratch {
        let dir = std::env::temp_dir().join(format!("fa-rust-test-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Scratch(dir)
    }

    fn git(dir: &Path) {
        for args in
            [&["init", "-q"][..], &["add", "-A"], &["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-qm", "x"]]
        {
            assert!(Command::new("git").current_dir(dir).args(args).status().unwrap().success());
        }
    }

    const LIB: &str = "pub fn slow_kernel(n: u64) -> u64 {\n    let mut t = 0u64;\n    for i in 0..n {\n        t = t.wrapping_add(std::hint::black_box(i) * 3);\n    }\n    t\n}\n\npub fn quick(n: u64) -> u64 {\n    let mut t = 0;\n    for i in 0..n.min(10) {\n        t += i;\n    }\n    t\n}\n";
    const MAIN: &str = "fn main() {\n    let mut sum = 0u64;\n    for round in 0..40 {\n        sum = sum.wrapping_add(demo::slow_kernel(2_000_000 + round));\n        sum = sum.wrapping_add(demo::quick(round));\n    }\n    println!(\"{sum}\");\n}\n";

    #[test]
    fn a_stripped_release_crate_is_timed_and_left_as_it_was() {
        if !cargo() {
            return;
        }
        let dir = test_dir("cargo");
        let root = dir.0.as_path();
        fs::create_dir_all(root.join("src")).unwrap();
        let manifest =
            "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[profile.release]\nstrip = true\n";
        fs::write(root.join("Cargo.toml"), manifest).unwrap();
        fs::write(root.join("src/lib.rs"), LIB).unwrap();
        fs::write(root.join("src/main.rs"), MAIN).unwrap();
        fs::write(root.join(".gitignore"), "target/\n.fast/\n").unwrap();
        assert!(Command::new("cargo").current_dir(root).args(["generate-lockfile", "-q"]).status().unwrap().success());
        let lock = fs::read(root.join("Cargo.lock")).unwrap();
        git(root);
        let out = measure(root, &s(&["cargo", "run", "--release", "--locked", "-q"])).unwrap();
        let list = out["functions"].as_array().unwrap();
        assert_eq!(list[0]["name"], "slow_kernel", "{out}");
        assert_eq!(
            (list[0]["file"].as_str(), list[0]["line"].as_u64(), list[0]["calls"].as_u64()),
            (Some("src/lib.rs"), Some(1), Some(40))
        );
        assert!(list[0]["self"].as_f64().unwrap() > 0.0 && out["wall"].as_f64().unwrap() > 0.0);
        let quick = list.iter().find(|f| f["name"] == "quick").unwrap();
        assert!(quick["self"].as_f64().unwrap() < list[0]["self"].as_f64().unwrap());
        // The checkout is byte for byte what it was, and its own target folder was never made.
        assert_eq!(fs::read_to_string(root.join("src/lib.rs")).unwrap(), LIB);
        assert_eq!(fs::read_to_string(root.join("src/main.rs")).unwrap(), MAIN);
        assert_eq!(fs::read_to_string(root.join("Cargo.toml")).unwrap(), manifest);
        assert_eq!(fs::read(root.join("Cargo.lock")).unwrap(), lock);
        assert!(!root.join("target").exists());

        // The built program as the workload: the same result from its path alone.
        let exe = if cfg!(windows) { "target/release/demo.exe" } else { "target/release/demo" };
        let again = measure(root, &s(&[exe])).unwrap();
        assert_eq!(again["functions"][0]["name"], "slow_kernel", "{again}");
    }

    #[test]
    fn a_single_file_compiled_with_rustc_is_timed() {
        if !cargo() {
            return;
        }
        let dir = test_dir("rustc");
        let root = dir.0.as_path();
        let source = format!("{}\n{}", LIB.replace("pub fn", "fn"), MAIN.replace("demo::", ""));
        fs::write(root.join("main.rs"), &source).unwrap();
        git(root);
        let out = measure(root, &s(&["rustc", "-O", "main.rs", "-o", "catalog"])).unwrap();
        assert_eq!(out["functions"][0]["name"], "slow_kernel", "{out}");
        assert_eq!(out["functions"][0]["file"], "main.rs");
        assert_eq!(fs::read_to_string(root.join("main.rs")).unwrap(), source);
        assert!(!root.join("catalog").exists() && !root.join("catalog.exe").exists());
    }
}
