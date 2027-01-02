//! PHP backend: apps run as  php app.php. Profiled by a one-line timer put into every function
//! for one run, and read with PHP's own tokenizer.

use crate::backend::Profile;
use crate::hotspot::Hotspot;
use crate::measurement::Ctx;
use crate::native::Patches;
use crate::python::DISABLE_ENV;
use crate::util::{self, combined, output, tail};
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde_json::Value;
use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

const DESCRIBE: &str = include_str!("php/describe.php");
const PROF: &str = include_str!("php/prof.php");
/// php options that take the next argument as their value.
const VALUE_OPTS: &[&str] = &["-d", "-c", "-z"];

pub fn is_php(program: &str) -> bool {
    let stem = util::program_stem(program);
    stem == "php" || (stem.starts_with("php") && stem[3..].chars().all(|c| c.is_ascii_digit() || c == '.'))
}

pub fn resolve(program: &str, root: &Path) -> Result<String> {
    let prog = if program.contains(['/', '\\']) { root.join(program) } else { PathBuf::from(program) };
    let out =
        output(Command::new(&prog).args(["-r", "echo PHP_BINARY, PHP_EOL, PHP_VERSION;"]).current_dir(root), "php")?;
    ensure!(out.status.success(), "{program} failed:\n{}", tail(&combined(&out), 5));
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    let mut lines = text.lines();
    let exe = lines.next().unwrap_or_default().trim().to_string();
    let version: Vec<u32> = lines.next().unwrap_or_default().split('.').filter_map(|s| s.parse().ok()).collect();
    ensure!(version.as_slice() >= &[8, 1][..], "PHP 8.1 or newer is needed (found {version:?})");
    Ok(exe)
}

/// The script in  php [options] app.php [args].
fn entry(args: &[String]) -> Result<&str> {
    let mut i = 0;
    while i < args.len() && args[i].starts_with('-') {
        if args[i] == "-f" {
            return args.get(i + 1).map(String::as_str).context("-f needs a file");
        }
        i += if VALUE_OPTS.contains(&args[i].as_str()) { 2 } else { 1 };
    }
    args.get(i).map(String::as_str).filter(|f| f.ends_with(".php")).context("run the app as  php app.php")
}

/// Folders that never hold the app's own code (or only generated and test code).
const SKIP_DIRS: &[&str] = &["vendor", "node_modules", "cache", "var", "storage", "tests"];

fn php_files_under(start: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![start.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else { continue };
        for e in entries.flatten() {
            let p = e.path();
            let name = e.file_name().to_string_lossy().into_owned();
            if p.is_dir() {
                if !name.starts_with('.') && !SKIP_DIRS.contains(&name.as_str()) {
                    stack.push(p);
                }
            } else if name.ends_with(".php") {
                out.push(p);
            }
        }
    }
    out
}

/// The project's PHP files. An app started from bin/ or public/ requires code from src/ and lib/,
/// so the whole project is read, not just the entry script's own folder. An entry outside the
/// project, or inside a skipped folder, still has its own folder read.
fn source_files(root: &Path, entry: &str) -> Vec<PathBuf> {
    let folder = root.join(entry).parent().map_or_else(|| root.to_path_buf(), Path::to_path_buf);
    let inside = folder.starts_with(root) && !folder.components().any(|c| c == Component::ParentDir);
    let mut out = php_files_under(if inside { root } else { &folder });
    if !out.iter().any(|f| f.parent() == Some(folder.as_path())) {
        out.extend(php_files_under(&folder));
    }
    out
}

#[derive(Deserialize, Clone)]
struct Func {
    path: PathBuf,
    name: String,
    class: Option<String>,
    qualname: String,
    line: u32,
    end_line: u32,
    body_offset: usize,
    blockers: Vec<String>,
    calls: Vec<String>,
}

fn describe(ctx: &Ctx, php: &str, files: &[PathBuf]) -> Result<Vec<Func>> {
    let script = ctx.fast.join("describe.php");
    fs::write(&script, DESCRIBE)?;
    let list = ctx.fast.join("php-files.txt");
    fs::write(&list, files.iter().map(|f| f.to_string_lossy().into_owned()).collect::<Vec<_>>().join("\n"))?;
    let out = ctx.fast.join("php-funcs.json");
    let run =
        output(Command::new(php).arg(&script).arg(&list).arg(&out).current_dir(&ctx.root).stdin(Stdio::null()), "php")?;
    ensure!(run.status.success(), "reading the PHP sources failed:\n{}", tail(&combined(&run), 20));
    serde_json::from_str(&fs::read_to_string(&out)?).context("reading the function list")
}

fn rel(ctx: &Ctx, p: &Path) -> String {
    util::forward_slashes(p.strip_prefix(&ctx.root).unwrap_or(p))
}

fn hotspot(ctx: &Ctx, f: &Func, calls: u64, own: f64, cum: f64) -> Hotspot {
    let file = rel(ctx, &f.path);
    Hotspot {
        file,
        line: f.line,
        end_line: f.end_line,
        name: f.name.clone(),
        qualname: f.qualname.clone(),
        kind: "function".into(),
        ncalls: calls,
        tottime: own,
        cumtime: cum,
        blockers: f.blockers.clone(),
        calls: f.calls.clone(),
        owner: f.class.clone(),
        ..Hotspot::default()
    }
}

/// Insert text right after the { of each function (same line: no line numbers move).
/// Offsets are byte indexes into the original file (PHP's tokenizer is byte-based).
fn insert_at(text: &[u8], mut at: Vec<(usize, String)>) -> Vec<u8> {
    at.sort_by_key(|a| std::cmp::Reverse(a.0));
    let extra: usize = at.iter().map(|(_, piece)| piece.len()).sum();
    let mut out = Vec::with_capacity(text.len() + extra);
    let mut last = 0usize;
    for (offset, piece) in at.into_iter().rev() {
        out.extend_from_slice(&text[last..offset]);
        out.extend_from_slice(piece.as_bytes());
        last = offset;
    }
    out.extend_from_slice(&text[last..]);
    out
}

/// run_php, ending the app after `duration` seconds (and stopping it from outside 15s later).
fn run_php_for(
    ctx: &Ctx,
    php: &str,
    prepend: &Path,
    args: &[String],
    env: &[(&str, &Path)],
    duration: Option<f64>,
) -> Result<(std::process::Output, bool)> {
    let mut cmd = Command::new(php);
    if let Some(d) = duration {
        cmd.env("FAST_ANYTHING_STOP_AFTER_MS", ((d * 1000.0) as u64).to_string());
    }
    cmd.arg("-d")
        // quoted, as an ini value: a path can hold characters ini syntax reads as operators (~ in
        // Windows short names, like C:\Users\RUNNER~1)
        .arg(format!("auto_prepend_file=\"{}\"", prepend.display()))
        .args(args)
        .current_dir(&ctx.root)
        .env(DISABLE_ENV, "1")
        .stdin(Stdio::null());
    for (k, v) in env {
        cmd.env(k, v);
    }
    util::output_for(
        &mut cmd,
        "php",
        duration.map(|d| Duration::from_secs_f64(d.ceil() + 15.0)),
        Duration::from_secs(10),
    )
}

/// `duration`: end the app after that many seconds (servers that run until closed).
pub fn profile(ctx: &Ctx, php: &str, args: &[String], duration: Option<f64>) -> Result<Profile> {
    let funcs = describe(ctx, php, &source_files(&ctx.root, entry(args)?))?;
    let mut by_file: BTreeMap<&Path, Vec<(usize, String)>> = BTreeMap::new();
    for (i, f) in funcs.iter().enumerate() {
        if !f.blockers.iter().any(|b| b.contains("generator")) {
            by_file
                .entry(&f.path)
                .or_default()
                .push((f.body_offset, format!(" $__faP = new \\FastAnythingProf({i});")));
        }
    }
    let prof = ctx.fast.join("prof.php");
    fs::write(&prof, PROF)?;
    let out = ctx.fast.join("profile.json");
    let _ = fs::remove_file(&out);
    let mut patches = Patches::new(ctx)?;
    for (path, at) in by_file {
        let text = fs::read(path).with_context(|| format!("reading {}", path.display()))?;
        patches.write_bytes(path, &insert_at(&text, at))?;
    }
    let run = run_php_for(ctx, php, &prof, args, &[("FAST_ANYTHING_PROF_OUT", &out)], duration);
    patches.restore()?;
    let (run, killed) = run?;
    ensure!(!killed, "the app was still running 15s after --duration: PHP needs the pcntl extension for it");
    ensure!(run.status.success(), "the app failed ({}):\n{}", run.status, tail(&combined(&run), 30));
    let result: Value = serde_json::from_str(&fs::read_to_string(&out).context("the profiler wrote nothing")?)?;
    let wall = result["wall"].as_f64().unwrap_or(0.0);
    let stats = result["stats"].as_object().cloned().unwrap_or_default();
    let measured: Vec<Option<&Vec<Value>>> =
        (0..funcs.len()).map(|i| stats.get(&i.to_string()).and_then(Value::as_array)).collect();
    // functions that never ran but are called by one in their file that did: ported together with it
    let helpers: HashSet<(&Path, &str)> = funcs
        .iter()
        .zip(&measured)
        .filter(|(_, s)| s.is_some())
        .flat_map(|(g, _)| g.calls.iter().map(move |c| (g.path.as_path(), c.as_str())))
        .collect();
    let mut functions = Vec::new();
    for (f, stat) in funcs.iter().zip(&measured) {
        match stat {
            Some(s) => functions.push(hotspot(
                ctx,
                f,
                s[0].as_u64().unwrap_or(0),
                s[1].as_f64().unwrap_or(0.0),
                s[2].as_f64().unwrap_or(0.0),
            )),
            None if helpers.contains(&(f.path.as_path(), f.name.as_str())) => {
                functions.push(hotspot(ctx, f, 0, 0.0, 0.0));
            }
            None => {}
        }
    }
    Ok(Profile { wall, functions, notes: Vec::new(), called: None, waits: Vec::new() })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profiles_functions_in_braced_namespaces() {
        if !Command::new("php").arg("-v").output().is_ok_and(|o| o.status.success()) {
            eprintln!("no php on PATH, skipping");
            return;
        }
        let dir = std::env::temp_dir().join(format!("fa-php-braced-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let app = "<?php\nnamespace Text {\n    function width(string $s): int\n    {\n        return strlen($s);\n    }\n}\n\nnamespace {\n    echo \\Text\\width('h\u{e9}llo'), \"\\n\";\n}\n";
        fs::write(dir.join("app.php"), app).unwrap();
        let ctx = Ctx::new(&dir).unwrap();
        let found = profile(&ctx, "php", &["app.php".into()], None).unwrap();
        assert!(found.functions.iter().any(|f| f.name == "width" && f.blockers.is_empty()), "{:?}", found.functions);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn duration_ends_an_app_that_runs_until_closed() {
        let pcntl = Command::new("php").args(["-r", "echo function_exists('pcntl_alarm') ? 1 : 0;"]).output();
        if !pcntl.is_ok_and(|o| o.status.success() && o.stdout == b"1") {
            eprintln!("no php with pcntl on PATH, skipping");
            return;
        }
        let tmp = std::env::temp_dir();
        // macOS's temp folder is behind a symlink; the profile has the real paths
        let tmp = if cfg!(windows) { tmp } else { tmp.canonicalize().unwrap() };
        let dir = tmp.join(format!("fa-php-duration-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        // a server's shape: some work, then a long blocking wait
        let app = "<?php\nfunction work(int $n): int\n{\n    $s = 0;\n    for ($i = 0; $i < $n; $i++) $s += $i * $i % 7;\n    return $s;\n}\n\nfor ($k = 0; $k < 3; $k++) work(300000);\nsleep(3600);\n";
        fs::write(dir.join("app.php"), app).unwrap();
        let ctx = Ctx::new(&dir).unwrap();
        let p = profile(&ctx, "php", &["app.php".into()], Some(1.0));
        let after = fs::read_to_string(dir.join("app.php")).unwrap();
        let _ = fs::remove_dir_all(&dir);
        let p = p.unwrap();
        assert!(p.functions.iter().any(|f| f.name == "work" && f.ncalls == 3), "{:?}", p.functions);
        assert!((0.9..10.0).contains(&p.wall), "{}", p.wall);
        assert_eq!(after, app);
    }

    #[test]
    fn profiles_latin1_source_comments() {
        if !Command::new("php").arg("-v").output().is_ok_and(|o| o.status.success()) {
            eprintln!("no php on PATH, skipping");
            return;
        }
        let dir = std::env::temp_dir().join(format!("fa-php-latin1-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("app.php"),
            b"<?php\nrequire __DIR__.'/lib.php';\n$t = 0; for ($i = 0; $i < 100000; $i++) $t += twice($i);\necho $t, \"\\n\";\n",
        )
        .unwrap();
        // Latin-1 0xe9 in a comment — PHP runs fine; scan must not abort
        fs::write(
            dir.join("lib.php"),
            b"<?php\n// caf\xe9 (Latin-1 byte in a comment)\nfunction twice(int $x): int\n{\n    return $x * 2;\n}\n",
        )
        .unwrap();
        let ctx = Ctx::new(&dir).unwrap();
        let p = profile(&ctx, "php", &["app.php".into()], None);
        let after_app = fs::read(dir.join("app.php")).unwrap();
        let after_lib = fs::read(dir.join("lib.php")).unwrap();
        let _ = fs::remove_dir_all(&dir);
        let p = p.expect("scan should tolerate Latin-1 comments");
        assert!(p.functions.iter().any(|f| f.name == "twice" && f.ncalls == 100000), "{:?}", p.functions);
        assert_eq!(after_lib.last(), Some(&b'\n'));
        assert!(after_lib.contains(&0xe9), "Latin-1 byte restored");
        assert!(after_app.starts_with(b"<?php"));
    }

    #[test]
    fn source_files_cover_the_project_not_just_the_entry_folder() {
        let dir = std::env::temp_dir().join(format!("fa-php-files-test-{}", std::process::id()));
        for sub in ["bin", "src/deep", "vendor/pkg", "tests", ".git", "var/cache", "other"] {
            fs::create_dir_all(dir.join(sub)).unwrap();
        }
        for f in ["bin/app.php", "src/lib.php", "src/deep/more.php", "vendor/pkg/dep.php", "tests/LibTest.php"] {
            fs::write(dir.join(f), "<?php\n").unwrap();
        }
        for f in [".git/hook.php", "var/cache/c.php", "other/run.php", "src/notes.txt"] {
            fs::write(dir.join(f), "<?php\n").unwrap();
        }
        let names = |files: Vec<PathBuf>| {
            let mut v: Vec<String> =
                files.iter().map(|f| util::forward_slashes(f.strip_prefix(&dir).unwrap())).collect();
            v.sort();
            v
        };
        let from_bin = names(source_files(&dir, "bin/app.php"));
        // an entry in a skipped folder still reads its own folder
        let from_tests = names(source_files(&dir, "tests/LibTest.php"));
        // an entry outside the project reads its own folder only
        let outside = source_files(&dir.join("other"), "../bin/app.php");
        let outside_names = names(outside.clone());
        let _ = fs::remove_dir_all(&dir);
        assert_eq!(from_bin, ["bin/app.php", "other/run.php", "src/deep/more.php", "src/lib.php"]);
        assert!(from_tests.contains(&"tests/LibTest.php".to_string()), "{from_tests:?}");
        assert!(from_tests.contains(&"src/lib.php".to_string()), "{from_tests:?}");
        assert_eq!(outside_names, ["other/../bin/app.php"], "{outside:?}");
    }

    #[test]
    fn scan_sees_code_the_entry_requires_from_another_folder() {
        if !Command::new("php").arg("-v").output().is_ok_and(|o| o.status.success()) {
            eprintln!("no php on PATH, skipping");
            return;
        }
        let dir = std::env::temp_dir().join(format!("fa-php-bin-test-{}", std::process::id()));
        fs::create_dir_all(dir.join("bin")).unwrap();
        fs::create_dir_all(dir.join("src")).unwrap();
        let app = "<?php\nrequire __DIR__ . '/../src/lib.php';\n$t = 0;\nfor ($i = 0; $i < 20000; $i++) $t += twice($i);\necho $t, \"\\n\";\n";
        let lib = "<?php\nfunction twice(int $x): int\n{\n    return scale($x) * 2;\n}\nfunction scale(int $x): int\n{\n    return $x + 1;\n}\nfunction never(int $x): int\n{\n    return $x;\n}\n";
        fs::write(dir.join("bin/app.php"), app).unwrap();
        fs::write(dir.join("src/lib.php"), lib).unwrap();
        let ctx = Ctx::new(&dir).unwrap();
        let p = profile(&ctx, "php", &["bin/app.php".into()], None);
        let after = fs::read_to_string(dir.join("src/lib.php")).unwrap();
        let _ = fs::remove_dir_all(&dir);
        let p = p.unwrap();
        let twice = p.functions.iter().find(|f| f.name == "twice").expect("twice is in src/, not bin/");
        assert_eq!((twice.file.as_str(), twice.ncalls), ("src/lib.php", 20000));
        assert!(p.functions.iter().any(|f| f.name == "scale" && f.ncalls == 20000), "{:?}", p.functions);
        assert!(!p.functions.iter().any(|f| f.name == "never"), "never ran, and nothing that ran calls it");
        assert_eq!(after, lib);
    }

    #[test]
    fn insert_at_preserves_reverse_order_for_equal_offsets() {
        let src = b"<?php function a() { return 1; }";
        let pos = src.iter().position(|&b| b == b'{').unwrap() + 1;
        let out = insert_at(src, vec![(pos, "A".into()), (pos, "B".into())]);
        assert_eq!(out, b"<?php function a() {BA return 1; }");
    }
}
