//! Rust: function timing for a Cargo or `rustc` program.
//!
//! A timer guard goes at the top of every function in a private copy of the sources, the program is
//! built into its own target folder and run once. The same code runs on Windows, Linux and macOS:
//! nothing depends on a system sampler or on debug symbols. The sources are put back as soon as
//! the build ends, and the project's own `target/` is never touched.

use crate::native::Patches;
use crate::state::Ctx;
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use tree_sitter::{Node, Parser};

mod command;
use command::{built_by_rustc, under_target};

const RUNTIME: &str = include_str!("rust/runtime.rs");
/// The build command of the project (`checks.build`), as a JSON array, when the workload is the built program.
pub const BUILD_ENV: &str = "FAST_ANYTHING_BUILD";
/// A function this short without a loop is counted inside its callers: the timer would cost more than it does.
const SMALL_LINES: usize = 3;
const MAX_FUNCTIONS: usize = 200;
/// Builds with fewer timers that one profile may add. Each one compiles only the crates that changed.
const MORE_BUILDS: usize = 2;

fn tool(program: &str) -> String {
    Path::new(program).file_stem().unwrap_or_default().to_string_lossy().to_ascii_lowercase()
}

fn slashes(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

/// The project's build command, when the coordinator passed one.
fn given_build() -> Option<Vec<String>> {
    std::env::var(BUILD_ENV).ok().and_then(|text| serde_json::from_str(&text).ok())
}

/// Whether this command is a Rust program this profiler can build and time.
pub fn handles(argv: &[String]) -> bool {
    let Some(program) = argv.first() else { return false };
    match tool(program).as_str() {
        "cargo" => subcommand(argv).is_some_and(|(_, sub)| sub == "run"),
        "rustc" => true,
        _ => command::built_program(argv, given_build().as_deref()),
    }
}

/// The index and name of the cargo subcommand (after `+toolchain` and global flags).
fn subcommand(argv: &[String]) -> Option<(usize, &str)> {
    let mut args = argv.iter().enumerate().skip(1);
    while let Some((i, arg)) = args.next() {
        match arg.as_str() {
            "--config" | "--color" | "-Z" => {
                args.next()?;
            }
            "--" => return None,
            "r" => return Some((i, "run")),
            _ if arg.starts_with(['-', '+']) => {}
            name => return Some((i, name)),
        }
    }
    None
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
    /// `rustc main.rs`: compiled directly, then run with `run`. The command is the workload itself,
    /// or the project's build command when the workload is the program it writes.
    Rustc { args: Vec<String>, run: Vec<String> },
}

fn cargo_value_option(arg: &str) -> bool {
    matches!(
        arg,
        "--config"
            | "--color"
            | "-Z"
            | "--manifest-path"
            | "-m"
            | "--bin"
            | "--example"
            | "--target"
            | "--target-dir"
            | "--package"
            | "-p"
            | "--profile"
            | "--features"
            | "-F"
            | "--jobs"
            | "-j"
            | "--message-format"
    )
}

/// Cargo treats everything after the first positional argument of run as
/// application input, including a later '--' or '--manifest-path'.
fn cargo_input(args: &[String]) -> Option<usize> {
    let (at, "run") = subcommand(args)? else { return None };
    let mut it = args.iter().enumerate().skip(at + 1);
    while let Some((i, arg)) = it.next() {
        match arg.as_str() {
            "--" => break,
            _ if cargo_value_option(arg) => {
                it.next()?;
            }
            "-" => return Some(i),
            _ if !arg.starts_with('-') => return Some(i),
            _ => {}
        }
    }
    None
}

/// The instrumented build has its own target directory and a temporary dependency.
/// Never change arguments of the user's program or allow a frozen build to go online.
fn unlocked(args: &[String]) -> Vec<String> {
    let mut profile = Vec::with_capacity(args.len());
    let (options, input) = args.split_at(cargo_input(args).unwrap_or(args.len()));
    let mut rest = options.iter();
    while let Some(arg) = rest.next() {
        match arg.as_str() {
            "--" => {
                profile.push(arg.clone());
                profile.extend(rest.cloned());
                break;
            }
            "--locked" => {}
            "--frozen" => profile.push("--offline".into()),
            "--target-dir" => {
                rest.next();
            }
            _ if arg.starts_with("--target-dir=") => {}
            _ => profile.push(arg.clone()),
        }
    }
    if !input.is_empty() {
        profile.push("--".into());
        profile.extend_from_slice(input);
    }
    profile
}

fn executable(name: &str) -> &str {
    name.strip_suffix(".exe").unwrap_or(name)
}

/// The cargo build that produces a program under `target/`, from where it sits.
fn build_for(parts: &[String]) -> Result<Vec<String>> {
    let mut build = vec!["cargo".to_string(), "build".to_string()];
    let mut rest = parts;
    // target/<triple>/<profile>/...
    if rest.len() > 2 && !(rest.len() == 3 && rest[1] == "examples") && rest[0].matches('-').count() >= 2 {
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
        "rustc" => Ok(Plan::Rustc { args: argv.to_vec(), run: Vec::new() }),
        _ => {
            if let Some(build) = build.as_ref().filter(|build| built_by_rustc(argv, build)) {
                return Ok(Plan::Rustc { args: build.clone(), run: argv[1..].to_vec() });
            }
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
    if !dir.symlink_metadata().is_ok_and(|m| m.is_dir()) {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else { return };
    for e in entries.flatten() {
        let path = e.path();
        let Ok(kind) = e.file_type() else { continue };
        if kind.is_dir() && !matches!(e.file_name().to_str(), Some("target" | ".git" | ".fast")) {
            rust_files(&path, out);
        } else if kind.is_file() && path.extension().is_some_and(|x| x == "rs") {
            out.push(path);
        }
    }
}

fn failure(what: &str, out: &Output) -> String {
    let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
    format!("{what} ({}):\n{}", out.status, lines[lines.len().saturating_sub(25)..].join("\n"))
}

/// Quote a path as a Cargo config value, including spaces and Windows backslashes.
fn cargo_path(key: &str, path: &Path) -> String {
    format!("{key}={}", serde_json::Value::String(path.to_string_lossy().into_owned()))
}

/// First discover the workspace without dependencies, then resolve with the tracked lockfile.
fn metadata_command(root: &Path, args: &[String], lock: Option<&Path>) -> Result<Command> {
    let mut cmd = Command::new(args.first().context("missing Cargo command")?);
    if let Some(channel) = args.get(1).filter(|s| s.starts_with('+')) {
        cmd.arg(channel);
    }
    cmd.current_dir(root).args(["metadata", "--format-version", "1"]);
    // The program was built just before: all it depends on is on this machine.
    if let Some(lock) = lock {
        cmd.args(["--offline", "--config", &cargo_path("resolver.lockfile-path", lock.strip_prefix(root)?)]);
    } else {
        cmd.arg("--no-deps");
    }
    // unlocked() put a separator before positional program input. Only the
    // dependency query needs the feature set that enables optional path crates.
    let mut options = args.iter().skip(1).take_while(|a| *a != "--");
    while let Some(arg) = options.next() {
        if matches!(arg.as_str(), "--manifest-path" | "-m") {
            cmd.arg("--manifest-path").arg(options.next().context("missing manifest path")?);
        } else if arg.starts_with("--manifest-path=") {
            cmd.arg(arg);
        } else if let Some(path) = arg.strip_prefix("-m") {
            cmd.arg("--manifest-path").arg(path.trim_start_matches('='));
        } else if matches!(arg.as_str(), "--features" | "-F") {
            let value = options.next().context("missing Cargo features")?;
            if lock.is_some() {
                cmd.arg(arg).arg(value);
            }
        } else if lock.is_some()
            && (matches!(arg.as_str(), "--all-features" | "--no-default-features")
                || arg.starts_with("--features=")
                || arg.starts_with("-F"))
        {
            cmd.arg(arg);
        } else if cargo_value_option(arg) {
            options.next();
        }
    }
    Ok(cmd)
}

fn metadata(root: &Path, args: &[String], lock: Option<&Path>) -> Result<Value> {
    let mut cmd = metadata_command(root, args, lock)?;
    let out = cmd.output().context("running cargo metadata: is cargo installed?")?;
    ensure!(out.status.success(), "{}", failure("cargo metadata failed", &out));
    serde_json::from_slice(&out.stdout).context("reading cargo metadata")
}

/// The packages under `root` that can take timers. A crate the program takes from a folder of the
/// project, without a workspace around the two, is the project's code as much as a member is.
/// `beyond` tells whether there was one; with `members` they are left out.
fn packages(
    root: &Path,
    args: &[String],
    members: bool,
    beyond: &mut bool,
    patches: &mut Patches,
) -> Result<(PathBuf, Vec<Package>, Vec<String>)> {
    let own = metadata(root, args, None)?;
    let workspace = fs::canonicalize(own["workspace_root"].as_str().context("missing Cargo workspace root")?)?;
    ensure!(workspace.starts_with(root), "Cargo workspace is outside the private copy");
    // The full metadata query and build can rewrite or create this lock.
    // The manifest may live below the command's working directory.
    let lock = if let Some(value) = std::env::var_os("FAST_ANYTHING_CARGO_LOCK").filter(|p| !p.is_empty()) {
        let relative = Path::new(&value);
        ensure!(
            relative.components().all(|c| matches!(c, std::path::Component::Normal(_))),
            "invalid Cargo lockfile path"
        );
        let path = root.join(relative);
        ensure!(
            path.is_file() && path.canonicalize()?.starts_with(root),
            "the selected Cargo lockfile is not in this copy"
        );
        path
    } else {
        workspace.join("Cargo.lock")
    };
    ensure!(!lock.is_symlink(), "linked Cargo.lock cannot be instrumented");
    patches.track(&lock)?;
    let mut meta = own.clone();
    if !members && let Ok(all) = metadata(root, args, Some(&lock)) {
        let known = |p: &Value| own["packages"].as_array().is_some_and(|list| list.iter().any(|o| o["id"] == p["id"]));
        meta = all;
        if let Some(list) = meta["packages"].as_array_mut() {
            list.retain(|p| p["source"].is_null());
            *beyond = list.iter().any(|p| !known(p));
        }
    }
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
        let mut files: Vec<PathBuf> =
            files.into_iter().filter_map(|f| fs::canonicalize(f).ok()).filter(|f| f.starts_with(&root)).collect();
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
    Ok((lock, found, notes))
}

// ------------------------------------------------------------------ the profile build

struct Timed {
    path: PathBuf,
    found: Found,
}

/// The functions a timer cannot measure: it costs more than they do, often enough to matter. The clock's
/// own cost can be taken out, but not what the timer does to the code around it: a function called for
/// every pixel is no longer inlined, and the loop that calls it no longer runs on whole vectors.
fn too_quick(profile: &Value, timed: &[Timed]) -> Vec<usize> {
    let cost = |key: &str| profile[key].as_f64().unwrap_or(0.0);
    let (inside, outside) = (cost("inside_ns"), cost("outside_ns"));
    let wall = profile["wall"].as_f64().unwrap_or(0.0) * 1e9;
    let stat = |id: usize, i: usize| profile["stats"][id.to_string()][i].as_f64().unwrap_or(0.0);
    (0..timed.len())
        .filter(|&id| !timed[id].found.main)
        .filter(|&id| {
            let (calls, own, children) = (stat(id, 0), stat(id, 1), stat(id, 3));
            let timers = calls * (inside + outside);
            timers >= 0.01 * wall && own - calls * inside - children * outside < timers
        })
        .collect()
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

/// Keep Cargo's dependency fingerprints and the path of the timer crate stable
/// across calibration passes. A different measurement always starts clean.
struct ProfileBuild {
    plan: Plan,
    target: tempfile::TempDir,
    local_build: Option<tempfile::TempDir>,
}

impl ProfileBuild {
    fn new(root: &Path, argv: &[String], target: tempfile::TempDir) -> Result<Self> {
        let plan = plan(argv, given_build())?;
        // Cargo expands braces in build.build-dir, even inside a quoted absolute path.
        // In that case pass a path relative to the private copy on every build.
        let local_build = if target.path().to_string_lossy().contains(['{', '}']) && !matches!(plan, Plan::Rustc { .. })
        {
            Some(tempfile::Builder::new().prefix("fa-build-").tempdir_in(root.canonicalize()?)?)
        } else {
            None
        };
        fs::create_dir_all(target.path().join("rt/src"))?;
        fs::write(
            target.path().join("rt/Cargo.toml"),
            "[package]\nname = \"fa_prof_rt\"\nversion = \"0.0.0\"\nedition = \"2021\"\n\n[lib]\npath = \"src/lib.rs\"\n\n[workspace]\n",
        )?;
        Ok(Self { plan, target, local_build })
    }
}

/// Times the functions of the Rust program `argv` builds or is. `{"functions", "notes", "wall"}`.
pub fn measure(root: &Path, argv: &[String]) -> Result<Value> {
    let build = ProfileBuild::new(root, argv, tempfile::Builder::new().prefix("fa-rp-").tempdir()?)?;
    let mut beyond = false;
    let mut members = false;
    let mut untimed = BTreeSet::new();
    let mut result = timed_run(root, &build, members, &mut beyond, &untimed);
    // A crate that came with the project may refuse a changed manifest or source. The program's own
    // packages are still worth timing.
    if result.is_err() && beyond {
        members = true;
        result = timed_run(root, &build, members, &mut beyond, &untimed);
    }
    let (mut value, mut quick) = result?;
    for _ in 0..MORE_BUILDS {
        if quick.is_empty() {
            break;
        }
        untimed.append(&mut quick);
        // The first reading still says something when a later build fails.
        let Ok(next) = timed_run(root, &build, members, &mut beyond, &untimed) else { break };
        (value, quick) = next;
    }
    Ok(value)
}

/// A function by its file and line.
type Place = (PathBuf, u32);

/// One build with timers in all functions but `untimed`, and its run: the profile, and the functions
/// that turned out too quick to time.
fn timed_run(
    root: &Path,
    build: &ProfileBuild,
    members: bool,
    beyond: &mut bool,
    untimed: &BTreeSet<Place>,
) -> Result<(Value, BTreeSet<Place>)> {
    let plan = &build.plan;
    let target = build.target.path();
    let ctx = Ctx::measurement(root)?;
    let root = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    let scratch = tempfile::Builder::new().prefix("fa-rt-").tempdir()?;
    let scratch = scratch.path();
    // A failed pass must never pick up another pass's report.
    let report = scratch.join("profile.json");

    let mut patches = Patches::new(&ctx)?;
    let mut cargo_lock = root.join("Cargo.lock");

    // Which files take timers.
    let (sources, manifests, mut notes): (Vec<(PathBuf, bool)>, Vec<PathBuf>, Vec<String>) = match plan {
        Plan::Rustc { args, .. } => {
            let main = args.iter().skip(1).find(|a| a.ends_with(".rs")).context("no .rs file in the rustc command")?;
            let main = fs::canonicalize(root.join(main)).with_context(|| format!("{main} is missing"))?;
            ensure!(main.starts_with(&root), "Rust source is outside the private copy");
            let mut files = Vec::new();
            rust_files(main.parent().unwrap_or(&root), &mut files);
            let files = files
                .into_iter()
                .map(|f| fs::canonicalize(&f).unwrap_or(f))
                .filter(|f| f.starts_with(&root))
                .filter(|f| !f.components().any(|c| c.as_os_str() == "target" || c.as_os_str() == ".fast"))
                .map(|f| (f == main, f))
                .map(|(e, f)| (f, e))
                .collect();
            (files, Vec::new(), Vec::new())
        }
        Plan::CargoRun { args } | Plan::Built { build: args, .. } => {
            let (lock, packages, notes) = packages(&root, args, members, beyond, &mut patches)?;
            cargo_lock = lock;
            let manifests = packages.iter().map(|p| p.manifest.clone()).collect();
            (packages.into_iter().flat_map(|p| p.files).collect(), manifests, notes)
        }
    };

    let mut timed: Vec<Timed> = Vec::new();
    let mut edits: Vec<(PathBuf, String)> = Vec::new();
    for (path, entry) in &sources {
        let Ok(source) = fs::read_to_string(path) else { continue };
        let mut found = functions(&source)?;
        found.retain(|f| f.main || !untimed.contains(&(path.clone(), f.line)));
        if found.is_empty() {
            continue;
        }
        edits.push((path.clone(), instrument(&source, &found, timed.len(), *entry)));
        timed.extend(found.into_iter().map(|found| Timed { path: path.clone(), found }));
    }
    ensure!(!timed.is_empty(), "no Rust function to time was found");

    fs::write(target.join("rt/src/lib.rs"), format!("{RUNTIME}\nconst COUNT: usize = {};\n", timed.len()))?;

    for (path, text) in &edits {
        patches.write(path, text)?;
    }
    let dependency = format!("\n[dependencies.fa_prof_rt]\npath = {}\n", Value::String(slashes(&target.join("rt"))));
    for manifest in &manifests {
        let text = fs::read_to_string(manifest)?;
        patches.write(manifest, &format!("{text}{dependency}"))?;
    }
    if let Plan::Rustc { .. } = plan
        && let Some((path, text)) = edits.iter().find(|(p, _)| sources.iter().any(|(s, entry)| *entry && s == p))
    {
        // Without --edition a program is Rust 2015, where a crate has to be declared.
        patches.write(path, &format!("{text}\nextern crate fa_prof_rt;\n"))?;
    }

    let build_dir = match &build.local_build {
        Some(dir) => dir.path().strip_prefix(&root)?,
        None => target,
    };
    let relative_lock = cargo_lock.strip_prefix(&root)?;
    let cargo = |args: &[String]| {
        let mut cmd = Command::new(&args[0]);
        // Explicit --config also overrides the environment. The timer crate
        // must never appear in a different, untracked lockfile or build tree.
        let end = args.iter().position(|a| a == "--").unwrap_or(args.len());
        cmd.current_dir(&root)
            .args(&args[1..end])
            .arg("--config")
            .arg(cargo_path("build.build-dir", build_dir))
            .arg("--config")
            .arg(cargo_path("resolver.lockfile-path", relative_lock))
            .args(&args[end..])
            .env("CARGO_TARGET_DIR", target)
            .env("CARGO_BUILD_BUILD_DIR", build_dir)
            .env("FAST_ANYTHING_PROF_OUT", &report);
        cmd
    };
    let ran = match plan {
        Plan::CargoRun { args } => run(cargo(args), "the profile build or the program failed"),
        Plan::Built { build, program, args } => run(cargo(build), "the profile build failed").and_then(|_| {
            let exe = program.iter().fold(target.to_owned(), |p, part| p.join(part));
            let mut cmd = Command::new(&exe);
            cmd.current_dir(&root).args(args).env("FAST_ANYTHING_PROF_OUT", &report);
            run(cmd, "the program failed")
        }),
        Plan::Rustc { args, run: program_args } => {
            let lib = scratch.join("libfa_prof_rt.rlib");
            let mut rt = Command::new(&args[0]);
            rt.current_dir(&root)
                .args(["--edition", "2021", "-O", "--crate-type", "rlib", "--crate-name", "fa_prof_rt", "-o"])
                .arg(&lib)
                .arg(target.join("rt/src/lib.rs"));
            let exe = scratch.join(if cfg!(windows) { "program.exe" } else { "program" });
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
                program.current_dir(&root).args(program_args).env("FAST_ANYTHING_PROF_OUT", &report);
                run(program, "the program failed")
            })
        }
    };
    patches.restore()?;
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
            "Timed {} Rust functions in {} files with timers in a private build; times exclude the cost of the timers. A function of up to {SMALL_LINES} lines without a loop, and the code of crates outside the project, count inside their callers.",
            timed.len(),
            by_file.len()
        ),
    );
    if !untimed.is_empty() {
        notes.push(format!(
            "{} functions are so short and run so often that a timer would cost more than they do. They count inside their callers.",
            untimed.len()
        ));
    }
    let quick =
        too_quick(&profile, &timed).into_iter().map(|id| (timed[id].path.clone(), timed[id].found.line)).collect();
    Ok((json!({"functions": functions, "notes": notes, "wall": wall}), quick))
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
    fn profile_uses_its_own_target_without_changing_program_arguments() {
        let args = s(&["cargo", "run", "--target-dir", "out", "--frozen", "--", "--target-dir=kept", "--locked"]);
        assert_eq!(unlocked(&args), s(&["cargo", "run", "--offline", "--", "--target-dir=kept", "--locked"]));
        let build = s(&["cargo", "build", "--target-dir=target", "--release", "--bin", "app"]);
        assert_eq!(unlocked(&build), s(&["cargo", "build", "--release", "--bin", "app"]));
        let positional = s(&["cargo", "r", "-m", "sub/Cargo.toml", "input", "--locked", "--", "--target-dir=x"]);
        assert_eq!(
            unlocked(&positional),
            s(&["cargo", "r", "-m", "sub/Cargo.toml", "--", "input", "--locked", "--", "--target-dir=x"])
        );
        assert!(handles(&s(&["cargo", "--config", "net.offline=true", "--color", "never", "r"])));
        assert_eq!(
            build_for(&s(&["release-with-debug", "examples", "sample.exe"])).unwrap(),
            s(&["cargo", "build", "--profile", "release-with-debug", "--example", "sample"])
        );
    }

    #[test]
    fn metadata_keeps_cargo_features_but_never_program_options() {
        let root = Path::new("copy");
        let lock = root.join("Cargo.lock");
        let query = |args: &[String], lock: Option<&Path>| {
            metadata_command(root, &unlocked(args), lock)
                .unwrap()
                .get_args()
                .map(|a| a.to_str().unwrap().to_owned())
                .collect::<Vec<_>>()
        };
        let mut run = s(&["cargo", "+stable", "run", "--bin=job", "-m", "tools/Cargo.toml"]);
        let features = s(&["--no-default-features", "-F", "demo", "--features", "a,b", "--features=c", "-Fd", "-F=e"]);
        run.extend(features.clone());
        run.extend(s(&["input", "--all-features", "--features", "not-cargo", "--", "-m", "other.toml"]));
        assert!(query(&run, Some(&lock)).ends_with(&features));
        assert!(query(&run, None).ends_with(&s(&["--manifest-path", "tools/Cargo.toml"])));
        let build = s(&["cargo", "build", "--all-features", "--", "--no-default-features"]);
        assert!(query(&build, Some(&lock)).ends_with(&s(&["--all-features"])));
    }

    #[test]
    fn a_foreign_target_is_not_a_local_cargo_program() {
        for program in [
            r"C:\other\target\release\job.exe",
            r"\\server\project\target\release\job.exe",
            "/other/target/release/job",
            "../other/target/release/job",
            "target/../target/release/job",
        ] {
            let args = s(&[program]);
            assert!(plan(&args, None).is_err(), "{program}");
            assert!(plan(&args, Some(s(&["cargo", "build", "--release", "--bin", "job"]))).is_err(), "{program}");
        }
        let build = s(&["cargo", "build", "--target-dir=target", "--release", "--features", "fast", "--bin", "job"]);
        assert_eq!(
            plan(&s(&[r".\target\release\job.exe", "data"]), Some(build)).unwrap(),
            Plan::Built {
                build: s(&["cargo", "build", "--release", "--features", "fast", "--bin", "job"]),
                program: s(&["release", "job.exe"]),
                args: s(&["data"]),
            }
        );
    }

    #[test]
    fn rustc_timers_require_the_same_local_executable() {
        let build = s(&["rustc", "src/main.rs", "-o", "bin/job"]);
        for program in [
            "job",
            "other/job",
            "target/release/job",
            "bin/job.sh",
            "/bin/job",
            r"C:\bin\job.exe",
            r"\\server\bin\job.exe",
            "other/../bin/job",
        ] {
            let args = s(&[program]);
            assert!(!built_by_rustc(&args, &build), "{program}");
            assert!(plan(&args, Some(build.clone())).is_err(), "{program}");
        }
        let run = s(&["./bin/./job.exe", "data"]);
        assert_eq!(plan(&run, Some(build.clone())).unwrap(), Plan::Rustc { args: build, run: s(&["data"]) });
        for output in ["../bin/job", "/bin/job", r"C:\bin\job.exe", "bin/job/", ""] {
            let build = s(&["rustc", "main.rs", "-o", output]);
            assert!(!built_by_rustc(&run, &build), "{output}");
            assert!(!built_by_rustc(&s(&[output]), &build), "{output}");
        }
        let implicit = s(&["rustc", "src/main.rs"]);
        assert!(built_by_rustc(&s(&["./main"]), &implicit));
        assert!(!built_by_rustc(&s(&["src/main"]), &implicit));
        let renamed = s(&["rustc", "src/main.rs", "--out-dir", "bin", "--crate-name=job"]);
        assert!(built_by_rustc(&run, &renamed));
        assert!(!built_by_rustc(&s(&["./main"]), &renamed));
        let run = s(&["./main"]);
        for flags in [&["-o"][..], &["-omain", "-oother"], &["--emit=link=other"], &["-Cextra-filename=-alt"]] {
            let mut build = implicit.clone();
            build.extend(s(flags));
            assert!(!built_by_rustc(&run, &build), "{flags:?}");
        }
    }

    #[test]
    fn commands_map_to_a_build_and_a_program() {
        assert!(handles(&s(&["cargo", "run", "--release"])));
        assert!(handles(&s(&["cargo", "+nightly", "-q", "run"])));
        assert!(!handles(&s(&["cargo", "test"])));
        assert!(handles(&s(&["rustc", "-O", "main.rs"])));
        assert!(handles(&s(&["target/release/app"])));
        assert!(!handles(&s(&["./run.sh"])) && !handles(&s(&["ruby", "target.rb"])));
        // The program a rustc build command writes, by the name after -o or by the source file.
        let build = s(&["rustc", "-O", "main.rs", "-o", "catalog"]);
        assert!(built_by_rustc(&s(&["./catalog"]), &build));
        assert!(built_by_rustc(&s(&["catalog.exe", "9"]), &build));
        assert!(built_by_rustc(&s(&[".\\bin\\Catalog.exe"]), &s(&["rustc", "main.rs", "-obin/catalog"])));
        assert!(built_by_rustc(&s(&["./main"]), &s(&["rustc", "--edition", "2021", "-O", "main.rs"])));
        assert!(!built_by_rustc(&s(&["./other"]), &build));
        assert!(!built_by_rustc(&s(&["./catalog"]), &s(&["cargo", "build", "--release"])));
        assert!(!built_by_rustc(&s(&["./out-dir"]), &s(&["rustc", "main.rs", "--out-dir", "x"])));
        assert_eq!(
            plan(&s(&["./catalog", "40"]), Some(build.clone())).unwrap(),
            Plan::Rustc { args: build, run: s(&["40"]) }
        );
        assert_eq!(
            plan(&s(&["rustc", "-O", "main.rs"]), None).unwrap(),
            Plan::Rustc { args: s(&["rustc", "-O", "main.rs"]), run: vec![] }
        );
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

    #[test]
    fn functions_that_cost_less_than_their_timer_are_not_timed() {
        let found = |name: &str, main| Found { line: 3, name: name.into(), qualname: name.into(), insert: 0, main };
        let timed: Vec<Timed> = [("pixel", false), ("rare", false), ("row", false), ("main", true)]
            .map(|(name, main)| Timed { path: PathBuf::from("/p/src/lib.rs"), found: found(name, main) })
            .into();
        // A timer costs 30 ns. A pixel takes 8 ns a million times; `rare` is as short but runs ten times;
        // a row takes 2 us.
        let profile = json!({"wall": 0.1, "inside_ns": 20.0, "outside_ns": 10.0, "stats": {
            "0": [1_000_000, 28_000_000u64, 28_000_000u64, 0, 0],
            "1": [10, 280, 280, 0, 0],
            "2": [10_000, 30_200_000u64, 58_200_000u64, 1_000_000, 1_000_000],
            "3": [1_000_000, 20_000_000u64, 90_000_000u64, 0, 0]}});
        assert_eq!(too_quick(&profile, &timed), [0]);
    }

    #[test]
    fn a_function_called_for_every_value_counts_in_the_loop_that_calls_it() {
        if !cargo() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let source = "fn value(v: &[u32], i: usize) -> u32 {\n    let at = i % v.len();\n    if at > 7 {\n        return v[at] ^ 5;\n    }\n    let x = v[at];\n    x.rotate_left(3)\n}\n\nfn sum(v: &[u32]) -> u32 {\n    let mut t = 0u32;\n    for i in 0..3_000_000 {\n        t = t.wrapping_add(value(v, i));\n    }\n    t\n}\n\nfn main() {\n    let v: Vec<u32> = (0..1000).collect();\n    println!(\"{}\", sum(&v));\n}\n";
        fs::write(root.join("main.rs"), source).unwrap();
        git(root);
        let out = measure(root, &s(&["rustc", "-O", "main.rs"])).unwrap();
        assert_eq!(out["functions"][0]["name"], "sum", "{out}");
        assert!(out["functions"].as_array().unwrap().iter().all(|f| f["name"] != "value"), "{out}");
        assert!(out["notes"].to_string().contains("count inside their callers"), "{out}");
        assert_eq!(fs::read_to_string(root.join("main.rs")).unwrap(), source);
    }

    fn cargo() -> bool {
        Command::new("cargo").arg("--version").output().is_ok_and(|o| o.status.success())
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
    fn braced_temp_paths_reuse_unchanged_dependencies_only_within_one_profile() {
        if !cargo() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("app");
        // A path dependency outside the copy is never instrumented. Its build
        // script records actual builds without relying on timings or Cargo logs.
        let dep = dir.path().join("dep");
        for (path, name) in [(&root, "app"), (&dep, "dep")] {
            fs::create_dir_all(path.join("src")).unwrap();
            let deps = if name == "app" { "[dependencies]\ndep={path='../dep'}\n" } else { "" };
            fs::write(
                path.join("Cargo.toml"),
                format!("[package]\nname='{name}'\nversion='0.1.0'\nedition='2021'\n{deps}"),
            )
            .unwrap();
        }
        fs::write(
            dep.join("build.rs"),
            r#"fn main() {
            println!("cargo:rerun-if-changed=src/lib.rs");
            let mut builds = std::fs::read("builds").unwrap_or_default();
            builds.push(1);
            std::fs::write("builds", builds).unwrap();
        }"#,
        )
        .unwrap();
        let lib = dep.join("src/lib.rs");
        fs::write(&lib, "pub const VALUE: u32 = 1;").unwrap();
        let source = root.join("src/main.rs");
        fs::write(&source, "fn main() { for _ in 0..dep::VALUE { hit(); } }\nfn hit() { for _ in 0..1 {} }\n").unwrap();
        let source = source.canonicalize().unwrap();
        let args = s(&["cargo", "run", "--offline", "-q"]);
        let target = tempfile::Builder::new().prefix("fa-{test}-").tempdir().unwrap();
        let build = ProfileBuild::new(&root, &args, target).unwrap();
        let local = build.local_build.as_ref().unwrap().path().to_owned();
        let target = build.target.path().to_owned();
        let pass = |skip| {
            let (out, _) = timed_run(&root, &build, false, &mut false, &skip).unwrap();
            out["functions"].as_array().unwrap().iter().find(|f| f["name"] == "hit").and_then(|f| f["calls"].as_u64())
        };
        assert_eq!(pass(BTreeSet::new()), Some(1));
        assert_eq!(pass(BTreeSet::from([(source, 2)])), None);
        assert_eq!(fs::read(dep.join("builds")).unwrap().len(), 1);
        fs::write(&lib, "pub const VALUE: u32 = 2;").unwrap();
        assert_eq!(pass(BTreeSet::new()), Some(2));
        assert_eq!(fs::read(dep.join("builds")).unwrap().len(), 2);
        drop(build);
        assert!(!local.exists() && !target.exists());
        measure(&root, &args).unwrap();
        assert_eq!(fs::read(dep.join("builds")).unwrap().len(), 3);
        assert!(!root.join("target").exists());
    }

    #[test]
    fn nested_profiles_use_their_own_build_scripts_and_restore_the_workspace_lock() {
        if !cargo() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let mut locks = Vec::new();
        let manifest = "[package]\nname=\"twin\"\nversion=\"0.1.0\"\nedition=\"2021\"\n";
        for label in ["first", "second"] {
            let root = dir.path().join(label);
            let app = root.join("sub");
            fs::create_dir_all(app.join("src")).unwrap();
            fs::write(app.join("Cargo.toml"), manifest).unwrap();
            let script = format!(
                "fn main() {{ println!(\"cargo:rerun-if-changed=build.rs\"); println!(\"cargo:rustc-env=SCRIPT_LABEL={label}\"); }}\n"
            );
            fs::write(app.join("build.rs"), &script).unwrap();
            let source = format!(
                "fn main() {{ assert_eq!(env!(\"SCRIPT_LABEL\"), \"{label}\"); assert_eq!(std::env::args().nth(1).as_deref(), Some(\"--locked\")); }}\n"
            );
            fs::write(app.join("src/main.rs"), &source).unwrap();
            assert!(
                Command::new("cargo").current_dir(&app).args(["generate-lockfile", "-q"]).status().unwrap().success()
            );
            let lock = fs::read(app.join("Cargo.lock")).unwrap();
            git(&root);
            let args = s(&[
                "cargo",
                "run",
                "--manifest-path=sub/Cargo.toml",
                "--locked",
                "--quiet",
                "--config",
                "build.build-dir='outside-build'",
                "--config",
                "resolver.lockfile-path='outside-lock/Cargo.lock'",
                "--",
                "--locked",
            ]);
            let out = measure(&root, &args).unwrap();
            assert_eq!(out["functions"][0]["file"], "sub/src/main.rs");
            assert_eq!(fs::read(app.join("Cargo.lock")).unwrap(), lock);
            assert_eq!(fs::read_to_string(app.join("Cargo.toml")).unwrap(), manifest);
            assert_eq!(fs::read_to_string(app.join("src/main.rs")).unwrap(), source);
            assert_eq!(fs::read_to_string(app.join("build.rs")).unwrap(), script);
            for path in ["Cargo.lock", "outside-lock", "outside-build", "target", "sub/target"] {
                assert!(!root.join(path).exists(), "{path} should be untouched");
            }
            locks.push(lock);
        }
        assert_eq!(locks[0], locks[1]);
    }

    #[test]
    fn a_failed_nested_profile_restores_sources_and_removes_only_its_own_lock() {
        if !cargo() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let app = root.join("sub");
        fs::create_dir_all(app.join("src")).unwrap();
        let source = "fn main() { panic!(\"expected failure\"); }\n";
        let manifest = "[package]\nname=\"failed\"\nversion=\"0.1.0\"\nedition=\"2021\"\n";
        fs::write(app.join("Cargo.toml"), manifest).unwrap();
        fs::write(app.join("src/main.rs"), source).unwrap();
        fs::write(root.join("Cargo.lock"), "unchanged").unwrap();
        git(root);
        let err = measure(root, &s(&["cargo", "run", "--manifest-path", "sub/Cargo.toml", "-q"])).unwrap_err();
        assert!(err.to_string().contains("expected failure"), "{err}");
        assert!(!app.join("Cargo.lock").exists());
        assert_eq!(fs::read_to_string(root.join("Cargo.lock")).unwrap(), "unchanged");
        assert_eq!(fs::read_to_string(app.join("src/main.rs")).unwrap(), source);
        assert_eq!(fs::read_to_string(app.join("Cargo.toml")).unwrap(), manifest);
    }

    #[test]
    fn a_stripped_release_crate_is_timed_and_left_as_it_was() {
        if !cargo() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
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
    fn a_crate_in_a_folder_of_the_project_is_timed_without_a_workspace() {
        if !cargo() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join("src")).unwrap();
        fs::create_dir_all(root.join("crates/demo/src")).unwrap();
        let package = |name: &str| format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n");
        let top = format!("{}\n[dependencies]\ndemo = {{ path = \"crates/demo\" }}\n", package("app"));
        fs::write(root.join("Cargo.toml"), &top).unwrap();
        fs::write(root.join("crates/demo/Cargo.toml"), package("demo")).unwrap();
        fs::write(root.join("crates/demo/src/lib.rs"), LIB).unwrap();
        fs::write(root.join("src/main.rs"), MAIN).unwrap();
        fs::write(root.join(".gitignore"), "target/\n.fast/\n").unwrap();
        git(root);
        let run = s(&["cargo", "run", "--release", "-q"]);
        let out = measure(root, &run).unwrap();
        assert_eq!(out["functions"][0]["name"], "slow_kernel", "{out}");
        assert_eq!(out["functions"][0]["file"], "crates/demo/src/lib.rs");
        assert_eq!(fs::read_to_string(root.join("crates/demo/Cargo.toml")).unwrap(), package("demo"));
        assert!(!root.join("Cargo.lock").exists());

        // In a crate of the 2015 edition the timers do not compile. The program's own functions remain.
        fs::write(root.join("crates/demo/Cargo.toml"), package("demo").replace("2021", "2015")).unwrap();
        let out = measure(root, &run).unwrap();
        assert_eq!(out["functions"][0]["name"], "main", "{out}");
    }

    #[test]
    fn an_optional_path_dependency_selected_by_features_is_timed() {
        if !cargo() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join("src")).unwrap();
        fs::create_dir_all(root.join("demo/src")).unwrap();
        let app = "[package]\nname='app'\nversion='0.1.0'\nedition='2021'\n\
                   [dependencies]\ndemo={path='demo',optional=true}\n";
        let lib = "[package]\nname='demo'\nversion='0.1.0'\nedition='2021'\n";
        fs::write(root.join("Cargo.toml"), app).unwrap();
        fs::write(root.join("demo/Cargo.toml"), lib).unwrap();
        fs::write(root.join("demo/src/lib.rs"), LIB).unwrap();
        fs::write(
            root.join("src/main.rs"),
            r#"fn main() {
    assert_eq!(std::env::args().skip(1).collect::<Vec<_>>(), ["data", "--features=app-input"]);
    println!("{}", demo::slow_kernel(100_000));
}"#,
        )
        .unwrap();
        let args = s(&["cargo", "run", "--offline", "-q", "--features", "demo", "data", "--features=app-input"]);
        let out = measure(root, &args).unwrap();
        assert!(
            out["functions"]
                .as_array()
                .unwrap()
                .iter()
                .any(|f| f["file"] == "demo/src/lib.rs" && f["name"] == "slow_kernel" && f["calls"] == 1),
            "{out}"
        );
        assert_eq!(fs::read_to_string(root.join("demo/Cargo.toml")).unwrap(), lib);
        assert_eq!(fs::read_to_string(root.join("demo/src/lib.rs")).unwrap(), LIB);
        assert!(!root.join("Cargo.lock").exists());
    }

    #[test]
    fn a_single_file_compiled_with_rustc_is_timed() {
        if !cargo() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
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
