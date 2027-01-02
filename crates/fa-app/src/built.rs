//! Programs that are built before they run: the Cargo command that builds one, and those the private
//! copy cannot rebuild.

use std::io::Read as _;
use std::path::{Path, PathBuf};

use anyhow::Result;

use crate::paths;
use crate::project::{self, Execution, local, normalize, tsconfig};

fn parts(program: &str) -> Vec<&str> {
    program.split(['/', '\\']).filter(|part| !matches!(*part, "" | ".")).collect()
}

/// A fresh copy has neither imported resources nor Godot's class index.
pub(crate) fn godot_import(root: &Path, argv: &[String]) -> Option<Vec<String>> {
    let (program, args) = argv.split_first()?;
    if !fa_core::lang::is_godot(program) {
        return None;
    }
    let mut dir = ".";
    let mut flags = args.iter().take_while(|s| !matches!(s.as_str(), "--" | "++"));
    while let Some(flag) = flags.next() {
        match flag.as_str() {
            "--path" => dir = flags.next()?,
            "--editor" | "-e" | "--import" | "--version" | "--help" | "--check-only" => return None,
            _ => {}
        }
    }
    let root = root.canonicalize().ok()?;
    if Path::new(dir)
        .components()
        .any(|part| !matches!(part, std::path::Component::CurDir | std::path::Component::Normal(_)))
    {
        return None;
    }
    let file = root.join(dir).join("project.godot");
    if !file.is_file() || !file.canonicalize().ok()?.starts_with(&root) {
        return None;
    }
    Some(vec![program.clone(), "--headless".into(), "--path".into(), dir.into(), "--import".into()])
}

/// The command that writes `target/release/app`. `target/` never enters a private copy, so the copy
/// has to build the program, and a trial needs the build in any case.
pub fn cargo_build(root: &Path, argv: &[String]) -> Option<Vec<String>> {
    let program = argv.first()?;
    if Path::new(program).has_root() || Path::new(program).is_absolute() || !root.join("Cargo.toml").exists() {
        return None;
    }
    let all = parts(program);
    let [folder, rest @ ..] = all.as_slice() else { return None };
    if *folder != "target" || rest.contains(&"..") {
        return None;
    }
    let mut rest = rest.to_vec();
    // The folder is named even with a shared target-dir in Cargo's settings: each trial runs its own.
    let mut build = vec!["cargo", "build", "--target-dir=target"];
    // target/<triple>/<profile>/...
    if rest.len() > 2 && !(rest.len() == 3 && rest[1] == "examples") && rest[0].split('-').count() > 2 {
        build.extend(["--target", rest.remove(0)]);
    }
    if rest.len() < 2 {
        return None;
    }
    match rest.remove(0) {
        "release" => build.push("--release"),
        "debug" => {}
        profile => build.extend(["--profile", profile]),
    }
    let (kind, name) = match rest.as_slice() {
        ["examples", name] => ("--example", *name),
        [name] => ("--bin", *name),
        _ => return None,
    };
    let name = if name.to_ascii_lowercase().ends_with(".exe") { &name[..name.len() - 4] } else { name };
    build.extend([kind, name]);
    Some(build.into_iter().map(str::to_owned).collect())
}

/// The file a program name starts: itself, or on Windows the `.exe` of a name without extension.
fn program_file(path: &Path) -> Option<PathBuf> {
    if path.is_file() {
        return Some(path.to_path_buf());
    }
    let exe = path.with_extension("exe");
    (cfg!(windows) && path.extension().is_none() && exe.is_file()).then_some(exe)
}

fn native_binary(path: &Path) -> bool {
    let mut start = [0; 4];
    let read = std::fs::File::open(path).and_then(|mut file| file.read_exact(&mut start));
    read.is_ok()
        && (start.starts_with(b"MZ")
            || start == *b"\x7fELF"
            || matches!(
                u32::from_be_bytes(start),
                0xfeed_face | 0xfeed_facf | 0xcefa_edfe | 0xcffa_edfe | 0xcafe_babe | 0xcafe_babf
            ))
}

/// Whether a JavaScript file lies under the output folder of its TypeScript config.
fn emitted_entry(base: &Path, file: &str, config: Option<&str>) -> bool {
    let entry = base.join(file);
    let found = config.map(|c| base.join(c)).or_else(|| tsconfig::nearest(entry.parent()?));
    found.and_then(|config| tsconfig::read(&config).ok()?.out_dir).is_some_and(|out| local(&out, &entry).is_some())
}

/// `path` below `dir` once both are spelled as the file system does.
fn really_below(dir: &Path, path: &Path) -> Option<String> {
    local(&paths::real(dir).ok()?, &paths::real(path).ok()?)
}

/// Marks a program that cannot pick up edits in a private copy, and runs it from the project when the
/// copy does not hold it.
pub fn use_built(root: &Path, base: &Path, selected: &mut Execution, workload: Option<&str>) -> Result<()> {
    let Some((argv, cwd)) = project::direct_command(base, selected, workload) else { return Ok(()) };
    let Some(runner) = argv.first() else { return Ok(()) };
    let name = Path::new(runner).file_name().map(|n| n.to_string_lossy().to_ascii_lowercase());
    let node = matches!(name.as_deref(), Some("node" | "node.exe" | "nodejs" | "nodejs.exe"));
    let script = argv.get(1).filter(|entry| {
        let lower = entry.to_ascii_lowercase();
        node && [".js", ".jsx", ".mjs", ".cjs", ".mjsx", ".cjsx"].iter().any(|end| lower.ends_with(end))
    });
    let js = script.is_some();
    let program = script.unwrap_or(runner);
    // Node's script is a file. A bare program name is looked up on PATH.
    if !js && !program.contains(['/', '\\']) {
        return Ok(());
    }
    let absolute = Path::new(program).is_absolute();
    let resolved = normalize(&root.join(&cwd).join(program));
    let inside = local(root, &resolved).or_else(|| really_below(root, &program_file(&resolved).filter(|_| absolute)?));
    let Some(path) = inside else { return Ok(()) };
    let own = program_file(&root.join(&path));
    if absolute {
        // It runs the original, even when the copy holds a build.
        if own.is_some() || cargo_build(root, std::slice::from_ref(&path)).is_some() {
            selected.prebuilt = Some(path);
        }
        return Ok(());
    }
    let copied = program_file(&base.join(&path));
    if let Some(copied) = &copied {
        // Files of the copy are restored between runs, so a build's new file is lost. A generated
        // output is better kept outside it.
        let stale = really_below(base, copied).is_none()
            || if js { emitted_entry(base, &path, selected.config.as_deref()) } else { native_binary(copied) };
        if stale {
            selected.prebuilt = Some(path);
        }
        return Ok(());
    }
    if selected.build.is_some() || project::configured_build(base) {
        return Ok(());
    }
    let Some(own) = own else { return Ok(()) };
    if !js || emitted_entry(base, &path, selected.config.as_deref()) {
        selected.prebuilt = Some(path);
    }
    // With no build known, the project's own program still allows a scan. A saved workload stays
    // with the worker, which knows its folder and output checks.
    if !js
        && selected.script.is_none()
        && let Some(first) = selected.argv.as_mut().and_then(|argv| argv.first_mut())
    {
        *first = own.to_string_lossy().into_owned();
    }
    Ok(())
}
