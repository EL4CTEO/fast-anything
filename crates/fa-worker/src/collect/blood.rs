//! Blood: the program is built with its symbols and sampled, on Windows from outside and elsewhere by the watcher
//! that C and C++ run with.

use anyhow::{Context, Result, ensure};
use rayon::prelude::*;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::time::Duration;

use super::{Seen, by_line, hottest};

/// `build` is the `blood build` command of the program, `args` what the program is started with.
pub fn profile(
    build: &[String],
    args: &[String],
    root: &Path,
    envs: Vec<(String, String)>,
    limit: Duration,
) -> Result<Value> {
    let dir = tempfile::tempdir().context("a folder for the profile")?;
    let (seen, seconds) = sample(build, args, root, envs, limit, dir.path())?;
    ensure!(seen.samples > 0, "no samples taken: does the workload run long enough?");
    let declared = declared(root, &seen);
    let rows = rows(&seen, &declared, root, seconds);
    let waits = super::asked::waits(&seen, seconds, |frame| {
        let row = declared.get(known(frame, &declared)?)?;
        Some((row.file.clone(), row.name.clone(), row.line))
    });
    let mut answer = super::answer(&seen, rows, |frame| known(frame, &declared), |_| None, seconds);
    answer["waits"] = serde_json::json!(waits);
    Ok(answer)
}

/// The `blood build` of the program, with its symbols and written to `program`.
fn with_symbols(build: &[String], program: &Path) -> Vec<String> {
    let mut command: Vec<String> = Vec::new();
    let mut it = build.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "-o" => {
                it.next();
            }
            "--symbols" => {}
            _ => command.push(a.clone()),
        }
    }
    command.extend(["--symbols".into(), "-o".into(), program.to_string_lossy().into_owned()]);
    command
}

#[cfg(windows)]
fn sample(
    build: &[String],
    args: &[String],
    root: &Path,
    envs: Vec<(String, String)>,
    limit: Duration,
    dir: &Path,
) -> Result<(Seen, f64)> {
    use fa_sys::proc::Command;
    let program = dir.join("fa-profile.exe");
    let command = with_symbols(build, &program);
    let (compiler, rest) = command.split_first().context("the build is empty")?;
    // The linker reads more options from LINK. Its map also names the functions no other file calls.
    let map = dir.join("fa-profile.map");
    let link = format!("{} /MAP:\"{}\"", std::env::var("LINK").unwrap_or_default(), map.display());
    let compile = |at: &Path| {
        Command::new(compiler, at).args(rest).envs(envs.clone()).env("LINK", link.trim()).timeout(limit).run()
    };
    let copy = dir.join("source");
    let mut built = match keep_functions_apart(root, &copy) {
        Ok(()) => compile(&copy)?,
        Err(_) => compile(root)?,
    };
    // Something beside the sources may be part of the build.
    if !built.success() {
        built = compile(root)?;
    }
    ensure!(built.success(), "the profiling build failed. {}", built.failure_summary(6));
    let start = Command::new(&program, root).args(args).envs(envs).timeout(limit).keep_tail(64 * 1024);
    let (run, stacks) = fa_sys::sample::run(&start, &program, map.is_file().then_some(map.as_path()))?;
    ensure!(run.success(), "the profiling run failed. {}", run.failure_summary(6));
    let seen = Seen {
        stacks: stacks.counts,
        waits: stacks.waits,
        lines: stacks.lines,
        samples: stacks.samples,
        asked: stacks.asked,
    };
    Ok((seen, run.sample.wall_s))
}

/// What a function calls that waits.
#[cfg(any(windows, test))]
const WAITS: [&str; 6] = ["tasks.sleep(", ".with {", "with_mutex(", "Fs.", "Process.run", ".recv("];

/// Copies the sources to `to`, with every function that loops or waits marked to stay a function: once it is
/// merged into its caller, a Windows symbol file no longer says which of the two took the time.
#[cfg(any(windows, test))]
fn keep_functions_apart(root: &Path, to: &Path) -> Result<()> {
    for file in super::sources(root, &["blood"]) {
        let text = std::fs::read_to_string(root.join(&file))?;
        let mut marked: HashSet<u32> = HashSet::new();
        for symbol in fa_graph::index_file(&file, &text, fa_core::Language::Blood).symbols {
            let lines = text.lines().skip(symbol.line as usize - 1).take(symbol.lines() as usize);
            if !symbol.loops.is_empty() || lines.into_iter().any(|line| WAITS.iter().any(|call| line.contains(call))) {
                marked.insert(symbol.line);
            }
        }
        let mut out = String::with_capacity(text.len() + marked.len() * 16);
        let mut before = "";
        for (at, line) in (1u32..).zip(text.split_inclusive('\n')) {
            let head = line.strip_prefix("pub ").or_else(|| line.strip_prefix("priv ")).unwrap_or(line);
            if marked.contains(&at) && head.starts_with("fn ") && !before.contains("@inline") {
                out.push_str("@inline(never) ");
            }
            out.push_str(line);
            before = line;
        }
        let path = to.join(&file);
        std::fs::create_dir_all(path.parent().context("a folder for the copy")?)?;
        std::fs::write(path, out)?;
    }
    Ok(())
}

#[cfg(not(windows))]
fn sample(
    build: &[String],
    args: &[String],
    root: &Path,
    envs: Vec<(String, String)>,
    limit: Duration,
    dir: &Path,
) -> Result<(Seen, f64)> {
    use fa_sys::proc::Command;
    let program = dir.join("fa-profile");
    let watched = || {
        let command = with_symbols(build, &program);
        let (compiler, rest) = command.split_first().context("the build is empty")?;
        let built = Command::new(compiler, root).args(rest).envs(envs.clone()).timeout(limit).run()?;
        ensure!(built.success(), "the profiling build failed. {}", built.failure_summary(6));
        let start = Command::new(&program, root).args(args).envs(envs.clone()).timeout(limit).keep_tail(64 * 1024);
        let (seen, _, seconds) = super::watched::watch(start, &program, "clang", root, || Ok(()))?;
        anyhow::Ok((seen, seconds))
    };
    // Blood's own sampler tells functions, without lines and waits.
    watched().or_else(|_| own_sampler(build, args, root, envs.clone(), limit, dir))
}

#[cfg(not(windows))]
fn own_sampler(
    build: &[String],
    args: &[String],
    root: &Path,
    envs: Vec<(String, String)>,
    limit: Duration,
    dir: &Path,
) -> Result<(Seen, f64)> {
    let folded = dir.join("folded.txt");
    let compiler = build.first().context("the build is empty")?;
    let mut command = vec!["profile".to_owned()];
    command.extend(crate::portable::blood_named_entry(build));
    if !build.iter().any(|a| a == "--dev") {
        command.push("--release".into());
    }
    command.extend([
        "--sample".into(),
        "--lines".into(),
        "--folded".into(),
        folded.to_string_lossy().into_owned(),
        "--".into(),
    ]);
    command.extend(args.iter().cloned());
    let run = fa_sys::proc::Command::new(compiler, root).args(command).envs(envs).timeout(limit).run()?;
    ensure!(run.success(), "blood profile failed. {}", run.failure_summary(6));
    let text = std::fs::read_to_string(&folded).context("blood profile wrote no stacks")?;
    let seen = unfold(&text);
    // One sample a millisecond, as its samplers are set.
    let seconds = seen.samples as f64 / 1000.0;
    Ok((seen, seconds))
}

/// Lines of `outer;inner;innermost 12`.
#[cfg(any(not(windows), test))]
fn unfold(text: &str) -> Seen {
    let mut seen = Seen::default();
    for line in text.lines() {
        let Some((frames, count)) = line.rsplit_once(' ') else { continue };
        let Ok(count) = count.parse::<u64>() else { continue };
        *seen.stacks.entry(frames.split(';').map(str::to_owned).collect()).or_default() += count;
        seen.samples += count;
    }
    seen
}

pub(super) struct Declared {
    file: String,
    name: String,
    line: u32,
    end_line: u32,
}

/// The functions of the project's sources the stacks may name, by their name with the namespace in
/// front. A file is only read into the code map when its text holds one of those names: a project
/// can have thousands.
pub(super) fn declared(root: &Path, seen: &Seen) -> HashMap<String, Declared> {
    let mut found = HashMap::new();
    // Every name a frame may stand for, without each part a package may have put in front.
    let mut wanted: HashSet<&str> = HashSet::new();
    for frame in seen.all().flat_map(|(stack, _)| stack) {
        let mut name = Some(written(frame));
        while let Some(rest) = name
            && wanted.insert(rest)
        {
            name = rest.split_once('_').map(|(_, rest)| rest);
        }
    }
    // Windows checks a fresh copy of a file for viruses when it is first read, which for thousands of
    // them takes longer than the run. Git has the text in one place and says which are worth it.
    let saved = committed(root);
    let kept = |file: &String| saved.get(file).is_none_or(|heads| declares(heads, &wanted));
    // Reading a file's functions is the slow part, so the files share the cores. Their order stays.
    let rows: Vec<Vec<(String, Declared)>> = super::sources(root, &["blood"])
        .par_iter()
        .filter(|file| kept(file))
        .map(|file| functions(root, file, &wanted))
        .collect();
    for (full, row) in rows.into_iter().flatten() {
        found.entry(full).or_insert(row);
    }
    found
}

/// The lines with a namespace or a function of every Blood file in the last commit, by its path from
/// `root`. Empty where Git cannot say.
fn committed(root: &Path) -> HashMap<String, String> {
    let mut ask = std::process::Command::new("git");
    ask.current_dir(root).args(["-c", "core.quotepath=off", "grep", "--no-color", "-I", "-z"]);
    ask.args(["-e", "^namespace ", "-e", "fn ", "HEAD", "--", "*.blood"]);
    let mut found: HashMap<String, String> = HashMap::new();
    let Some(out) = ask.output().ok().filter(|out| out.status.success()) else { return found };
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        // `HEAD:src/main.blood`, a zero and the line.
        let Some((file, text)) = line.strip_prefix("HEAD:").and_then(|line| line.split_once('\0')) else { continue };
        if !found.contains_key(file) {
            found.insert(file.to_owned(), String::new());
        }
        if let Some(heads) = found.get_mut(file) {
            heads.push_str(text);
            heads.push('\n');
        }
    }
    found
}

/// The functions of a file by their full name, or none when no frame can stand for one of them.
fn functions(root: &Path, file: &str, wanted: &HashSet<&str>) -> Vec<(String, Declared)> {
    let Ok(text) = std::fs::read_to_string(root.join(file)) else { return Vec::new() };
    if !declares(&text, wanted) {
        return Vec::new();
    }
    let spaces: Vec<(u32, &str)> = (1u32..)
        .zip(text.lines())
        .filter_map(|(at, line)| {
            let name = line.strip_prefix("namespace ")?;
            Some((at, name.split(';').next()?.split("//").next()?.trim()))
        })
        .collect();
    fa_graph::index_file(file, &text, fa_core::Language::Blood)
        .symbols
        .into_iter()
        .map(|symbol| {
            let space = spaces.iter().rev().find(|(at, _)| *at < symbol.line).map_or("", |(_, name)| name);
            let full = if space.is_empty() { symbol.name.clone() } else { format!("{space}.{}", symbol.name) };
            let (line, end_line) = (symbol.line, symbol.end_line);
            (full, Declared { file: file.to_string(), name: symbol.name, line, end_line })
        })
        .collect()
}

/// Whether the text has a function of one of these names, read in one pass.
fn declares(text: &str, wanted: &HashSet<&str>) -> bool {
    let mut space = "";
    let mut full = String::new();
    for line in text.lines() {
        if let Some(name) = line.strip_prefix("namespace ") {
            space = name.split(';').next().and_then(|name| name.split("//").next()).unwrap_or("").trim();
        }
        for (at, word) in line.match_indices("fn ") {
            let rest = line[at + word.len()..].trim_start();
            let end = rest.find(|c: char| !(c.is_alphanumeric() || c == '_' || c == '.')).unwrap_or(rest.len());
            full.clear();
            if !space.is_empty() {
                full.push_str(space);
                full.push('.');
            }
            full.push_str(&rest[..end]);
            if wanted.contains(full.as_str()) {
                return true;
            }
        }
    }
    false
}

/// How long Blood lets the readable part of a symbol be.
const CUT: usize = 64;

/// The function a frame stands for: `blood$pkg_shop.total<u64>$1f3a` in a Windows symbol file,
/// `shop.total<u64>` from Blood's own profiler. A name that would be longer, as the full name of a form
/// of a generic function often is, was cut to 64 characters that end in `_` and part of a hash.
pub(super) fn written(frame: &str) -> &str {
    let frame = frame.trim_start_matches('_');
    let name = match frame.strip_prefix("blood$") {
        Some(rest) => rest.trim_start_matches('$').rsplit_once('$').map_or(rest, |(name, _)| name),
        None => frame,
    };
    let hash = |tail: &str| tail.len() > 3 && tail.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'));
    let name = match name.rsplit_once('_') {
        Some((full, tail)) if name.len() == CUT && hash(tail) => full,
        _ => name,
    };
    name.split('<').next().unwrap_or(name).trim_end_matches('$')
}

/// The declared function a frame stands for, by its full name.
pub(super) fn known<'a>(frame: &str, declared: &'a HashMap<String, Declared>) -> Option<&'a str> {
    let mut name = written(frame);
    loop {
        if let Some((full, _)) = declared.get_key_value(name) {
            return Some(full);
        }
        // The package may stand in front: `pkg_shop.total`.
        name = name.split_once('_')?.1;
    }
}

/// The functions of the project by their full name.
pub(super) fn rows<'a>(
    seen: &Seen,
    declared: &'a HashMap<String, Declared>,
    root: &Path,
    seconds: f64,
) -> Vec<(&'a str, Value)> {
    let at = by_line(&seen.lines, root, |frame| {
        let (id, row) = declared.get_key_value(known(frame, declared)?)?;
        Some((id.as_str(), row.file.as_str(), row.line, row.end_line))
    });
    let all = seen.total() as f64;
    super::spent(seen, |frame| known(frame, declared))
        .into_iter()
        .filter_map(|(id, (own, total))| {
            let lines = at.get(id).map(|lines| hottest(lines, total as f64, all));
            let Declared { file, name, line, .. } = declared.get(id)?;
            let (own, total) = (own as f64 / all, total as f64 / all);
            let row = json!({"file":file,"name":name,"line":line,"self":own * seconds,"total":total * seconds,
                "share":own,"lines":lines});
            Some((id, row))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn samples_are_given_to_the_functions_of_the_project() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("src")).unwrap();
        let text = "namespace shop\n\nfn same(a: u64, b: u64) -> bool { a == b }\n\npub fn duplicates(xs: Vec<u64>) -> u64 { 0 }\nnamespace shop.cart // the basket\npub fn Line.total(l: Line) -> u64 { 1 }\n";
        std::fs::write(dir.path().join("src/main.blood"), text).unwrap();
        let mine = unfold(
            "start;shop.main;shop.duplicates;shop.same 30\nstart;shop.duplicates;std.Vec.push<u64> 50\n\
             start;_blood$my_shop_shop.cart.Line.total$9f;__blood_drop_t 20\nnot a line\n",
        );
        let declared = declared(dir.path(), &mine);
        let rows = rows(&mine, &declared, dir.path(), 2.0);
        let row = |name: &str| {
            rows.iter().map(|(_, r)| r).find(|r| r["name"] == name).unwrap_or_else(|| panic!("{name}: {rows:?}"))
        };
        let near = |value: &Value, wanted: f64| (value.as_f64().unwrap() - wanted).abs() < 1e-9;
        assert_eq!((&row("duplicates")["file"], &row("duplicates")["line"]), (&json!("src/main.blood"), &json!(5)));
        assert!(near(&row("duplicates")["self"], 1.0) && near(&row("duplicates")["total"], 1.6));
        assert!(near(&row("same")["share"], 0.3) && near(&row("Line.total")["share"], 0.2));
        assert_eq!(rows.len(), 3, "library functions are not the project's");
    }

    #[test]
    fn only_files_that_declare_a_seen_function_are_read() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("a.blood"),
            "namespace shop\n\npub fn Line.total(l: u64) -> u64 { l }\nfn get() { }\n",
        )
        .unwrap();
        // It only calls the function, and it has another of the same name in a namespace of its own.
        std::fs::write(dir.path().join("b.blood"), "namespace shop\n\nfn use_it() { let _ = Line.total(1) }\n")
            .unwrap();
        std::fs::write(dir.path().join("c.blood"), "namespace workshop\n\nfn Line.total() { }\n").unwrap();
        let stacks = unfold("blood$pkg_shop.Line.total<u64>$1f 1");
        let found = declared(dir.path(), &stacks);
        assert_eq!(found["shop.Line.total"].file, "a.blood");
        assert!(found.contains_key("shop.get"));
        assert_eq!(found.len(), 2);
        // The same with a commit to ask, and with a file that came after it.
        let git = |args: &[&str]| {
            let who = ["-c", "user.name=t", "-c", "user.email=t@localhost"];
            let out = std::process::Command::new("git").current_dir(dir.path()).args(who).args(args).output().unwrap();
            assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        };
        git(&["init", "-q"]);
        git(&["add", "."]);
        git(&["commit", "-q", "-m", "one"]);
        assert_eq!(committed(dir.path())["a.blood"].lines().count(), 3);
        std::fs::write(dir.path().join("d.blood"), "namespace shop\n\nfn Line.late() { }\n").unwrap();
        let stacks = unfold("blood$pkg_shop.Line.total<u64>$1f 1\nblood$pkg_shop.Line.late$1f 1");
        let found = declared(dir.path(), &stacks);
        assert_eq!(
            (found["shop.Line.total"].file.as_str(), found["shop.Line.late"].file.as_str()),
            ("a.blood", "d.blood")
        );
        assert_eq!(found.len(), 3);
    }

    #[test]
    fn only_functions_that_loop_are_kept_apart() {
        let dir = tempfile::tempdir().unwrap();
        let text = "namespace a\n\npub fn sum(xs: Vec<u64>) -> u64 {\n    let n: u64 = 0\n    for x in xs { n += x }\n    n\n}\nfn one() -> u64 { 1 }\n@inline(always)\nfn all(xs: Vec<u64>) { for x in xs { } }\n";
        std::fs::write(dir.path().join("a.blood"), text).unwrap();
        keep_functions_apart(dir.path(), &dir.path().join("copy")).unwrap();
        let copy = std::fs::read_to_string(dir.path().join("copy/a.blood")).unwrap();
        assert_eq!(copy, text.replace("pub fn sum", "@inline(never) pub fn sum"));
    }

    #[test]
    fn names_are_read_from_both_kinds_of_symbol() {
        assert_eq!(written("blood$demo.duplicates$1f3a"), "demo.duplicates");
        assert_eq!(written("_blood$app.inner<i64>$01"), "app.inner");
        assert_eq!(written("app.inner<Vec<i64>>"), "app.inner");
        assert_eq!(written("main"), "main");
        assert_eq!(
            written(
                "blood$std.seek_slow_ae47eabcd295a82cc898cb1427f3a0f41efdc01d09d5744f09$5ebfaeccf5e39e7f7ffe7996d12975c2"
            ),
            "std.seek_slow"
        );
        assert_eq!(written("blood$app.read_face$1f"), "app.read_face");
    }
}
