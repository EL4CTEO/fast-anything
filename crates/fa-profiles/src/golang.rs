//! Go backend: apps run as  go run .  (or a package path, or a list of files). fast-anything builds
//! the binary itself, so timing never includes the compiler. Profiled with runtime/pprof and read
//! with go/parser.

mod waits;

use crate::backend::{self, Profile, Wait, WaitKind};
use crate::called::{COLLECTOR, Called, IDLE};
use crate::hotspot::{Hotspot, hottest};
use crate::measurement::Ctx;
use crate::native::{self, Patches};
use crate::python::DISABLE_ENV;
use crate::util::{self, FastMap, FastSet, SmallSeen, combined, output, tail};
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::hash::BuildHasher;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const DESCRIBE: &str = include_str!("golang/describe.go");
const HOOKS: &str = include_str!("golang/hooks.go");
/// Hooks that need an import of their own, written when the program makes the call they stand in for.
const MORE_HOOKS: [(&str, &str, &str); 2] = [
    ("fastAnythingGet", "fast_anything_hooks_net.go", include_str!("golang/hooks_net.go")),
    ("fastAnythingCommand", "fast_anything_hooks_exec.go", include_str!("golang/hooks_exec.go")),
];
/// go build flags that take the next argument as their value.
const VALUE_FLAGS: &[&str] = &[
    "-C",
    "-p",
    "-tags",
    "-ldflags",
    "-gcflags",
    "-asmflags",
    "-mod",
    "-modfile",
    "-pgo",
    "-exec",
    "-overlay",
    "-toolexec",
];

pub fn is_go(program: &str) -> bool {
    util::program_stem(program) == "go"
}

pub fn resolve(program: &str, root: &Path) -> Result<String> {
    let prog = if program.contains(['/', '\\']) { root.join(program) } else { PathBuf::from(program) };
    let out = output(Command::new(&prog).args(["env", "GOROOT", "GOVERSION"]).current_dir(root), "go")?;
    ensure!(out.status.success(), "{program} failed:\n{}", tail(&combined(&out), 5));
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    let mut lines = text.lines();
    let goroot = lines.next().unwrap_or_default().trim().to_string();
    let version: Vec<u32> = lines
        .next()
        .unwrap_or_default()
        .trim()
        .trim_start_matches("go")
        .split('.')
        .filter_map(|s| s.parse().ok())
        .collect();
    ensure!(version.as_slice() >= &[1, 22][..], "Go 1.22 or newer is needed (found {version:?})");
    let exe = Path::new(&goroot).join("bin").join(if cfg!(windows) { "go.exe" } else { "go" });
    Ok(exe.to_string_lossy().into_owned())
}

/// go run [build flags] <package | files...> [app args]
struct GoRun {
    flags: Vec<String>,
    targets: Vec<String>,
    args: Vec<String>,
}

impl GoRun {
    fn parse(args: &[String]) -> Result<GoRun> {
        ensure!(
            args.first().map(String::as_str) == Some("run"),
            "start the command with  go run  (e.g.  fast scan -- go run .)"
        );
        let mut i = 1;
        let mut flags = Vec::new();
        while i < args.len() && args[i].starts_with('-') {
            flags.push(args[i].clone());
            if VALUE_FLAGS.contains(&args[i].as_str()) && i + 1 < args.len() {
                flags.push(args[i + 1].clone());
                i += 1;
            }
            i += 1;
        }
        let mut targets = Vec::new();
        while i < args.len() && args[i].ends_with(".go") {
            targets.push(args[i].clone());
            i += 1;
        }
        if targets.is_empty() {
            let pkg = args.get(i).context("go run needs a package:  go run .")?;
            ensure!(
                pkg.starts_with('.') || Path::new(pkg).is_absolute(),
                "use a local package path like  go run .  or  go run ./cmd/app"
            );
            targets.push(pkg.clone());
            i += 1;
        }
        Ok(GoRun { flags, targets, args: args[i..].to_vec() })
    }

    fn files_mode(&self) -> bool {
        self.targets[0].ends_with(".go")
    }

    /// Folder of the main package.
    fn main_dir(&self, root: &Path) -> PathBuf {
        let t = Path::new(&self.targets[0]);
        let dir = if self.files_mode() { t.parent().unwrap_or(Path::new(".")) } else { t };
        util::absolute(&root.join(dir))
    }
}

fn binary(ctx: &Ctx) -> PathBuf {
    ctx.fast.join("bin").join(if cfg!(windows) { "app.exe" } else { "app" })
}

/// go build the app into .fast/bin, with extra generated files in the main package.
fn build(ctx: &Ctx, go: &str, run: &GoRun, extra: &[PathBuf]) -> Result<PathBuf> {
    let bin = binary(ctx);
    fs::create_dir_all(bin.parent().context("bin")?)?;
    let targets: Vec<String> = if run.files_mode() {
        // go build takes files from one folder and wants them spelled alike: every file absolute, and each once
        // (the file a recording patches is one of the app's own)
        let mut files: Vec<PathBuf> = run.targets.iter().map(|t| util::absolute(&ctx.root.join(t))).collect();
        for p in extra {
            let p = util::absolute(p);
            if !files.contains(&p) {
                files.push(p);
            }
        }
        files.iter().map(|p| p.to_string_lossy().into_owned()).collect()
    } else {
        run.targets.clone()
    };
    let out = output(
        Command::new(go).arg("build").args(&run.flags).arg("-o").arg(&bin).args(&targets).current_dir(&ctx.root),
        "go",
    )?;
    ensure!(out.status.success(), "go build failed:\n{}", tail(&combined(&out), 30));
    Ok(bin)
}

#[derive(Deserialize, Clone)]
struct Func {
    symbol: String,
    package: String,
    path: PathBuf,
    name: String,
    line: u32,
    end_line: u32,
    blockers: Vec<String>,
    calls: Vec<String>,
}

fn describe(ctx: &Ctx, go: &str) -> Result<Vec<Func>> {
    let dir = ctx.fast.join("describe");
    fs::create_dir_all(&dir)?;
    fs::write(dir.join("describe.go"), DESCRIBE)?;
    let out = ctx.fast.join("go-funcs.json");
    let run = output(
        Command::new(go)
            .args(["run", "describe.go"])
            .arg(&ctx.root)
            .arg(&out)
            .current_dir(&dir)
            .env("GO111MODULE", "off")
            .stdin(Stdio::null()),
        "go",
    )?;
    ensure!(run.status.success(), "reading the Go sources failed:\n{}", tail(&combined(&run), 20));
    serde_json::from_str(&fs::read_to_string(&out)?).context("reading the function list")
}

fn hotspot(ctx: &Ctx, f: &Func, flat: f64, cum: f64) -> Hotspot {
    Hotspot {
        file: util::forward_slashes(f.path.strip_prefix(&ctx.root).unwrap_or(&f.path)),
        line: f.line,
        end_line: f.end_line,
        name: f.name.clone(),
        qualname: f.name.clone(),
        kind: "function".into(),
        tottime: flat,
        cumtime: cum,
        blockers: f.blockers.clone(),
        calls: f.calls.clone(),
        owner: Some(f.symbol.clone()),
        ..Hotspot::default()
    }
}

fn find_body(name: &str, hint: u32) -> impl Fn(&str) -> Option<usize> {
    let header = format!("func {name}(");
    let generic = format!("func {name}[");
    move |text: &str| native::body_line(text, hint, |l| l.starts_with(&header) || l.starts_with(&generic))
}

/// Ends the line after the `{` of a function written on one line, so that code can go into its body.
/// What followed keeps its line number.
fn opened(text: &str, name: &str, hint: u32, file: &Path) -> String {
    let header = [format!("func {name}("), format!("func {name}[")];
    let mut at = 0;
    let starts = text.split_inclusive('\n').enumerate().filter_map(|(i, line)| {
        at += line.len();
        header.iter().any(|h| line.starts_with(h.as_str())).then_some((i + 1, at - line.len(), line))
    });
    let Some((number, start, line)) = starts.min_by_key(|(i, ..)| (*i as i64 - i64::from(hint)).abs()) else {
        return text.to_owned();
    };
    let mut depth = 0;
    for (i, c) in line.char_indices() {
        match c {
            '(' | '[' => depth += 1,
            ')' | ']' => depth -= 1,
            '{' if depth == 0 && !["interface", "struct"].iter().any(|w| line[..i].trim_end().ends_with(w)) => {
                let (head, rest) = text.split_at(start + i + 1);
                let inside = line[i + 1..].trim();
                if inside.is_empty() || inside.starts_with("//") {
                    break;
                }
                let file = file.file_name().map_or_else(Default::default, |n| n.to_string_lossy());
                return format!("{head}\n//line {file}:{number}\n{rest}");
            }
            // The result type `interface{}` closes what it opens.
            '{' => depth += 1,
            '}' => depth -= 1,
            _ => {}
        }
    }
    text.to_owned()
}

/// Generated files and a deferred hook in main, for one build. Undone by the returned Patches.
fn instrument(
    ctx: &Ctx,
    funcs: &[Func],
    run: &GoRun,
    extra: Vec<(PathBuf, String)>,
) -> Result<(Patches, Vec<PathBuf>)> {
    let main_dir = run.main_dir(&ctx.root);
    let main = funcs
        .iter()
        .find(|f| {
            f.package == "main" && f.name == "main" && f.path.parent().map(util::absolute) == Some(main_dir.clone())
        })
        .context("no func main() in the main package")?;
    let mut patches = Patches::new(ctx)?;
    // the function being recorded can live next to main(): hook the text it was patched into
    let mut extra = extra;
    let text = match extra.iter().position(|(p, _)| *p == main.path) {
        Some(i) => extra.remove(i).1,
        None => fs::read_to_string(&main.path)?,
    };
    let text = opened(&text, "main", main.line, &main.path);
    let hooked =
        native::insert_in_body(&text, "//", "hooks", "defer fastAnythingDone()", find_body("main", main.line))?;
    let hooked =
        keep_lines(&hooked, main.path.file_name().map_or_else(Default::default, |n| n.to_string_lossy()).as_ref());
    let hooks = main_dir.join("fast_anything_hooks.go");
    patches.write(&hooks, HOOKS)?;
    patches.write(&main.path, &hooked)?;
    let mut created = vec![hooks];
    for (path, text) in extra {
        if path.extension().is_some_and(|e| e == "go")
            && !fs::read_to_string(&path).is_ok_and(|t| t.contains(">>> fast-anything"))
        {
            created.push(path.clone());
        }
        patches.write(&path, &text)?;
    }
    created.retain(|p| p.parent() == Some(main_dir.as_path()));
    // os.Exit ends the program without the deferred call, and some calls are counted: both go through the hooks.
    for file in fs::read_dir(&main_dir)?.filter_map(|e| Some(e.ok()?.path())) {
        let name = file.file_name().map_or_else(Default::default, |n| n.to_string_lossy().into_owned());
        if !name.ends_with(".go") || name.ends_with("_test.go") || name.starts_with("fast_anything_hooks") {
            continue;
        }
        if let Some(text) = fs::read_to_string(&file).ok().and_then(|text| hooked_calls(&text)) {
            patches.write(&file, &text)?;
            for (hook, name, source) in MORE_HOOKS {
                let path = main_dir.join(name);
                if text.contains(hook) && !created.contains(&path) {
                    patches.write(&path, source)?;
                    created.push(path);
                }
            }
        }
    }
    Ok((patches, created))
}

/// The text with `os.Exit` going through the hook, and the calls that are counted, or None when it has none.
/// Lines stay where they are.
fn hooked_calls(text: &str) -> Option<String> {
    const CALLS: [(&str, &str, &str); 5] = [
        ("os", "os.Exit", "fastAnythingExit"),
        ("os", "os.ReadFile", "fastAnythingReadFile"),
        ("os", "os.Open", "fastAnythingOpen"),
        ("net/http", "http.Get", "fastAnythingGet"),
        ("os/exec", "exec.Command", "fastAnythingCommand"),
    ];
    let code = code_only(text);
    code.lines().any(|line| line.split("//").next().unwrap_or("").trim_end() == "package main").then_some(())?;
    let part = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b >= 0x80;
    let mut found: Vec<(usize, &str, &str)> = Vec::new();
    for (package, call, hook) in CALLS {
        // The name of an import is a text, so it is read from the source. Under another name it is not this one.
        let quoted = format!("\"{package}\"");
        if !text.lines().any(|line| line.trim().strip_prefix("import ").unwrap_or(line.trim()) == quoted) {
            continue;
        }
        for (at, _) in code.match_indices(call) {
            let before = code.as_bytes()[..at].last();
            let after = code.as_bytes().get(at + call.len());
            let apart = !before.is_some_and(|b| part(*b) || *b == b'.') && !after.is_some_and(|b| part(*b));
            // Only a call is counted: as a value the function stays what it is.
            if apart && (call == "os.Exit" || after == Some(&b'(')) {
                found.push((at, call, hook));
            }
        }
    }
    if found.is_empty() {
        return None;
    }
    found.sort_unstable();
    let mut out = String::with_capacity(text.len() + 32);
    let mut done = 0;
    for &(at, call, hook) in &found {
        out.push_str(&text[done..at]);
        out.push_str(hook);
        done = at + call.len();
    }
    out.push_str(&text[done..]);
    // Go refuses an import that nothing uses.
    for (_, call, _) in CALLS {
        if found.iter().any(|f| f.1 == call) {
            out.push_str(&format!("\nvar _ = {call}\n"));
        }
    }
    Some(out)
}

/// The source with comments and texts blanked out: same length, same lines.
fn code_only(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = bytes.to_vec();
    let mut i = 0;
    while i < bytes.len() {
        let start = i;
        match bytes[i] {
            b'/' if bytes.get(i + 1) == Some(&b'/') => {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
            }
            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                i = text[i + 2..].find("*/").map_or(bytes.len(), |end| i + 2 + end + 2);
            }
            quote @ (b'"' | b'\'' | b'`') => {
                i += 1;
                while i < bytes.len() && bytes[i] != quote && (quote == b'`' || bytes[i] != b'\n') {
                    i += if bytes[i] == b'\\' && quote != b'`' { 2 } else { 1 };
                }
                i = (i + 1).min(bytes.len());
            }
            _ => {
                i += 1;
                continue;
            }
        }
        for b in &mut out[start..i] {
            if *b != b'\n' {
                *b = b' ';
            }
        }
    }
    String::from_utf8(out).unwrap_or_else(|_| text.to_owned())
}

/// Tells the compiler that what follows our block is where it was before, so the profile and the
/// app's own stack traces give the lines of the source.
fn keep_lines(text: &str, file: &str) -> String {
    let (begin, end) = backend::markers("//", "hooks");
    let (Some(from), Some(to)) = (text.find(&begin), text.find(&end)) else { return text.to_owned() };
    let Some(rest) = text[to..].find('\n').map(|at| to + at + 1) else { return text.to_owned() };
    let next = text[..from].matches('\n').count() + 1;
    format!("{}//line {file}:{next}\n{}", &text[..rest], &text[rest..])
}

fn parse_duration(s: &str) -> Option<f64> {
    let s = s.trim();
    if s == "0" {
        return Some(0.0);
    }
    let split = s.find(|c: char| c.is_ascii_alphabetic() || c == 'µ')?;
    let (num, unit) = s.split_at(split);
    let n: f64 = num.parse().ok()?;
    Some(match unit {
        "ns" => n * 1e-9,
        "us" | "µs" => n * 1e-6,
        "ms" => n * 1e-3,
        "s" => n,
        "mins" | "min" => n * 60.0,
        "hrs" | "h" => n * 3600.0,
        _ => return None,
    })
}

/// A sampled function and the line it was at, 0 when that is not known.
type Frame = (String, u32);

/// `main.count C:\\app\\main.go:9`, or the name alone.
fn frame(text: &str) -> Frame {
    let (name, place) = text.split_once(' ').unwrap_or((text, ""));
    let line = place.rsplit_once(':').and_then(|(_, line)| line.trim().parse().ok()).unwrap_or(0);
    (name.to_owned(), line)
}

/// The stacks of  go tool pprof -traces -lines: seconds, and the functions with the innermost first.
fn parse_traces(text: &str) -> Vec<(f64, Vec<Frame>)> {
    let mut out: Vec<(f64, Vec<Frame>)> = Vec::new();
    for block in text.split("-----------+").skip(1) {
        let mut seconds = None;
        let mut frames = Vec::new();
        // The first line is the rest of the ruler. Labels, `key:value`, come before the sampled time.
        for line in block.lines().skip(1) {
            let line = line.trim();
            let name = match seconds {
                Some(_) => line,
                None => {
                    let (first, rest) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
                    seconds = parse_duration(first);
                    if seconds.is_none() {
                        continue;
                    }
                    rest.trim()
                }
            };
            if !name.is_empty() {
                frames.push(frame(name.trim_end_matches(" (inline)")));
            }
        }
        out.extend(seconds.filter(|_| !frames.is_empty()).map(|s| (s, frames)));
    }
    out
}

/// How long the profile ran, from its header: `Duration: 1.20s, Total samples = 1.10s (91.6%)`.
fn profiled(text: &str) -> Option<f64> {
    let (header, _) = text.split_once("-----------+")?;
    let line = header.lines().find_map(|line| line.trim().strip_prefix("Duration: "))?;
    parse_duration(line.split(',').next()?.trim()).filter(|seconds| *seconds > 0.0)
}

/// runtime/pprof.StartCPUProfile samples at 100 Hz. Confirm that period in
/// the CPU traces themselves, before collapsing stacks or adding idle time.
/// A different sampler, a few long stacks or a trace with no CPU work
/// cannot establish a single sample's weight.
fn cpu_interval(text: &str, stacks: &[(f64, Vec<Frame>)]) -> Option<f64> {
    const PERIOD: f64 = 0.010;
    let (header, _) = text.split_once("-----------+")?;
    if !header.lines().any(|line| line.trim() == "Type: cpu") {
        return None;
    }
    let mut singles = 0;
    for (seconds, _) in stacks {
        let count = seconds / PERIOD;
        if !(count >= 1.0 && (count - count.round()).abs() < 1e-6) {
            return None;
        }
        if count.round() == 1.0 {
            singles += 1;
        }
    }
    (singles >= 2).then_some(PERIOD)
}

/// The samples without those of the hooks: the goroutine that watches the waits, and the calls that are counted.
fn without_hooks(stacks: Vec<(f64, Vec<Frame>)>) -> Vec<(f64, Vec<Frame>)> {
    stacks
        .into_iter()
        .filter(|(_, frames)| !frames.iter().any(|f| f.0.starts_with("main.fastAnythingSample")))
        .map(|(seconds, mut frames)| {
            frames.retain(|f| !f.0.starts_with("main.fastAnything"));
            (seconds, frames)
        })
        .collect()
}

/// What a sample says the system held the thread for, in a call that waits. Windows profiles those too.
fn blocked<S: BuildHasher>(frames: &[Frame], known: &HashSet<&str, S>) -> Option<WaitKind> {
    let system = |name: &str| name == "runtime.cgocall" || name.starts_with("internal/runtime/syscall");
    frames.first().filter(|f| system(&f.0))?;
    let below = frames.iter().take_while(|f| !known.contains(declared(&f.0).as_str()));
    let call = below.clone().find(|f| f.0.starts_with("os/exec.")).or(below.last())?;
    waits::classify("syscall", &call.0)
}

/// The declared function a sampled name belongs to: a closure (`Load.func1`, `Load.gowrap2`) is part of
/// the function it is written in, and an instance (`Max[...]`) of the generic one.
fn declared(name: &str) -> String {
    let mut name = name.replace("[...]", "");
    while let Some((head, last)) = name.rsplit_once('.') {
        let digits = last.strip_prefix("func").or_else(|| last.strip_prefix("gowrap")).unwrap_or(last);
        if head.is_empty() || digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit() || b == b'-') {
            break;
        }
        name.truncate(head.len());
    }
    name
}

/// What a sampled function of the module took.
#[derive(Debug, Default, Clone, PartialEq)]
struct Spent {
    /// Its own code and the library, runtime and system calls it makes.
    own: f64,
    total: f64,
    /// The part of `own` below each function outside the module that it calls directly.
    outside: BTreeMap<String, f64>,
    /// The part of `total` at each line: its own code, or a call it waits for.
    lines: BTreeMap<u32, f64>,
}

/// Seconds per function of the module. Go programs spend much of their time in the runtime and in the
/// system, which nobody can edit: the innermost function of the module answers for the calls it makes.
fn spent<'k, S: BuildHasher>(stacks: &[(f64, Vec<Frame>)], known: &'k HashSet<&str, S>) -> FastMap<String, Spent> {
    let mut out: FastMap<String, Spent> = FastMap::default();
    let mut seen = SmallSeen::<&'k str>::new();
    for (seconds, frames) in stacks {
        seen.clear();
        let mut below: Option<&str> = None;
        for (frame, line) in frames {
            let name = declared(frame);
            let Some(&known_name) = known.get(name.as_str()) else {
                below = Some(frame);
                continue;
            };
            let is_own = seen.is_empty();
            if !seen.insert(known_name) {
                continue;
            }
            let row = out.entry(name).or_default();
            row.total += seconds;
            if *line > 0 {
                *row.lines.entry(*line).or_default() += seconds;
            }
            if is_own {
                row.own += seconds;
                if let Some(call) = below {
                    *row.outside.entry(call.to_owned()).or_default() += seconds;
                }
            }
        }
    }
    out
}

#[cfg(test)]
fn read_stack(frames: &[Frame]) -> Vec<&str> {
    let collects = |name: &str| matches!(name, "runtime.gcBgMarkWorker" | "runtime.gcAssistAlloc" | "runtime.bgsweep");
    if frames.iter().any(|(name, _)| collects(name)) {
        return vec![COLLECTOR];
    }
    frames.iter().map(|(name, _)| name.as_str()).collect()
}

/// Zero-allocation stack frame view matching Go's GC collector collapsing.
enum GoFrames<'a> {
    Collector(std::iter::Once<&'a str>),
    Frames(std::slice::Iter<'a, (String, u32)>),
}

impl<'a> Iterator for GoFrames<'a> {
    type Item = &'a str;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        match self {
            GoFrames::Collector(it) => it.next(),
            GoFrames::Frames(it) => it.next().map(|(name, _)| name.as_str()),
        }
    }
}

impl DoubleEndedIterator for GoFrames<'_> {
    #[inline]
    fn next_back(&mut self) -> Option<Self::Item> {
        match self {
            GoFrames::Collector(it) => it.next_back(),
            GoFrames::Frames(it) => it.next_back().map(|(name, _)| name.as_str()),
        }
    }
}

fn read_stack_iter(frames: &[(String, u32)]) -> GoFrames<'_> {
    let collects = |name: &str| matches!(name, "runtime.gcBgMarkWorker" | "runtime.gcAssistAlloc" | "runtime.bgsweep");
    if frames.iter().any(|(name, _)| collects(name)) {
        GoFrames::Collector(std::iter::once(COLLECTOR))
    } else {
        GoFrames::Frames(frames.iter())
    }
}

/// The module or the package of the standard library a function comes from. None for the runtime, which
/// nobody calls by choice, and for what the compiler added to a package of the project.
fn library<S: BuildHasher>(frame: &str, packages: &HashSet<&str, S>) -> Option<String> {
    let folder = frame.rfind('/').map_or(0, |at| at + 1);
    let package = &frame[..folder + frame[folder..].find('.')?];
    let own = package.is_empty() || packages.contains(package) || package.starts_with("main");
    let runtime = ["runtime", "internal", "syscall", "type:", "sync", "reflect", "unsafe"];
    if own || runtime.iter().any(|name| package.split('/').next() == Some(name)) {
        return None;
    }
    // A version in the path of a module, as in gopkg.in/yaml.v3, was cut at its dot.
    let mut parts = package.split('/');
    let first = parts.next()?;
    if !first.contains('.') {
        return Some(package.to_owned());
    }
    let p1 = parts.next();
    let p2 = parts.next();
    Some(match (p1, p2) {
        (Some(a), Some(b)) => format!("{first}/{a}/{b}"),
        (Some(a), None) => format!("{first}/{a}"),
        (None, _) => first.to_owned(),
    })
}

/// Functions that mostly wait for one call outside the module: the call is what to avoid or batch.
fn outside_notes<S: BuildHasher>(times: &HashMap<String, Spent, S>, wall: f64) -> Vec<String> {
    let mut rows: Vec<(&String, &Spent)> = times.iter().filter(|(_, s)| s.own >= 0.05 * wall).collect();
    rows.sort_by(|a, b| b.1.own.total_cmp(&a.1.own).then(a.0.cmp(b.0)));
    rows.into_iter()
        .take(3)
        .filter_map(|(name, s)| {
            let (call, time) = s.outside.iter().max_by(|a, b| a.1.total_cmp(b.1))?;
            let short = |full: &str| full.rsplit('/').next().unwrap_or(full).to_owned();
            (time / s.own >= 0.5)
                .then(|| format!("{} spends {:.0}% of its time in {}", short(name), time / s.own * 100.0, short(call)))
        })
        .collect()
}

/// (folder, name) of every function a sampled function calls: those are listed too, as helpers that get
/// ported with their caller. At most a thousand functions are sampled, so this is one pass over the module.
fn called_by_sampled<'a, S: BuildHasher>(
    funcs: &'a [Func],
    times: &HashMap<String, Spent, S>,
) -> FastSet<(Option<&'a Path>, &'a str)> {
    funcs
        .iter()
        .filter(|g| times.contains_key(&g.symbol))
        .flat_map(|g| g.calls.iter().map(move |c| (g.path.parent(), c.as_str())))
        .collect()
}

/// `duration`: end the app after that many seconds (servers and GUIs that run until closed).
pub fn profile(ctx: &Ctx, go: &str, args: &[String], duration: Option<f64>) -> Result<Profile> {
    let run = GoRun::parse(args)?;
    let funcs = describe(ctx, go)?;
    let (mut patches, extra) = instrument(ctx, &funcs, &run, vec![])?;
    let bin = build(ctx, go, &run, &extra);
    patches.restore()?;
    let bin = bin?;
    let pprof = ctx.fast.join("cpu.pprof");
    let _ = fs::remove_file(&pprof);
    let waits_file = ctx.fast.join("go-waits.txt");
    let _ = fs::remove_file(&waits_file);
    let started = Instant::now();
    let mut cmd = Command::new(&bin);
    if let Some(d) = duration {
        cmd.env("FAST_ANYTHING_STOP_AFTER_MS", ((d * 1000.0) as u64).to_string());
    }
    let (out, killed) = util::output_for(
        cmd.args(&run.args)
            .current_dir(&ctx.root)
            .env("FAST_ANYTHING_PPROF", &pprof)
            .env("FAST_ANYTHING_WAITS", &waits_file)
            .env("FAST_ANYTHING_ROOT", &ctx.root)
            .env(DISABLE_ENV, "1")
            .stdin(Stdio::null()),
        "the app",
        duration.map(|d| Duration::from_secs_f64(d + 15.0)),
        Duration::from_secs(10),
    )?;
    let wall = started.elapsed().as_secs_f64();
    ensure!(!killed, "the app was still running 15s after --duration");
    ensure!(out.status.success(), "the app failed ({}):\n{}", out.status, tail(&combined(&out), 30));
    ensure!(
        pprof.exists(),
        "no profile was written: does the program end by itself, and not through os.Exit in another package?"
    );
    let traces = output(
        Command::new(go).args(["tool", "pprof", "-traces", "-lines", "-nodecount=0"]).arg(&bin).arg(&pprof),
        "go tool pprof",
    )?;
    ensure!(traces.status.success(), "reading the profile failed:\n{}", tail(&combined(&traces), 10));
    // Every program of the module has a package `main`: only the one that ran was sampled.
    let main_dir = run.main_dir(&ctx.root);
    let ran = |f: &&Func| f.package != "main" || f.path.parent().map(util::absolute).as_ref() == Some(&main_dir);
    let funcs: Vec<Func> = funcs.iter().filter(ran).cloned().collect();
    let known: FastSet<&str> = funcs.iter().map(|f| f.symbol.as_str()).collect();
    let traces = String::from_utf8_lossy(&traces.stdout);
    // The profile begins with the program. Before that the system starts it, and an antivirus reads it.
    let wall = profiled(&traces).map_or(wall, |seconds| seconds.min(wall));
    let stacks = without_hooks(parse_traces(&traces));
    let times = spent(&stacks, &known);
    let watched = fs::read_to_string(&waits_file).ok().map(|text| waits::parse(&text, declared)).unwrap_or_default();
    // Without the samples of threads that only waited, so that they don't add to what the watching saw.
    let ran: Vec<(f64, Vec<Frame>)> = stacks.iter().filter(|s| blocked(&s.1, &known).is_none()).cloned().collect();
    let ran = spent(&ran, &known);
    let called = called_by_sampled(&funcs, &times);
    let mut functions: Vec<Hotspot> = Vec::new();
    let mut rows: FastMap<&str, usize> = FastMap::default();
    for f in &funcs {
        // Two measures of the same run: all that was profiled, and the computing with the waiting that was
        // watched. A short call that waits is easy to miss by watching, and a sleep is not profiled.
        let sampled = times.get(&f.symbol);
        let computed = ran.get(&f.symbol);
        let waited = watched.total.get(&f.symbol);
        let helper = called.contains(&(f.path.parent(), f.name.as_str()));
        if sampled.is_some() || waited.is_some() || helper {
            let total = computed.map_or(0.0, |s| s.total) + waited.copied().unwrap_or(0.0);
            let total = total.max(sampled.map_or(0.0, |s| s.total)).min(wall);
            // What another goroutine does meanwhile is that one's own work, not this function's.
            let own_waits = watched.waits.iter().filter(|w| w.function == f.symbol && w.kind != WaitKind::Join);
            let own = computed.map_or(0.0, |s| s.own) + own_waits.map(|w| w.seconds).sum::<f64>();
            let own = own.max(sampled.map_or(0.0, |s| s.own)).min(total);
            let mut row = hotspot(ctx, f, own, total);
            let mut lines = watched.lines.get(&f.symbol).cloned().unwrap_or_default();
            for (line, seconds) in computed.into_iter().flat_map(|s| &s.lines) {
                *lines.entry(*line).or_default() += seconds;
            }
            for (line, seconds) in sampled.into_iter().flat_map(|s| &s.lines) {
                let at = lines.entry(*line).or_default();
                *at = at.max(*seconds);
            }
            // A method the compiler wrote for the function sits at no line of it.
            row.lines = hottest(lines.into_iter().filter(|(l, _)| (f.line..=f.end_line).contains(l)), total, wall);
            rows.insert(&f.symbol, functions.len());
            functions.push(row);
        }
    }
    let waits = told(ctx, &funcs, &watched, profiled_waits(&stacks, &known), wall);
    let packages: FastSet<&str> = funcs.iter().map(|f| f.package.as_str()).collect();
    let mut called = Called::from_iter(
        stacks.iter().map(|(seconds, frames)| (*seconds, read_stack_iter(frames))),
        &functions,
        |frame| rows.get(declared(frame).as_str()).copied(),
        |frame| library(frame, &packages),
    );
    called.interval = cpu_interval(&traces, &stacks);
    // The samples are of processor time. What the threads together did not use, the program waited.
    called.add(IDLE, wall - stacks.iter().map(|(seconds, _)| seconds).sum::<f64>());
    let called = Some(called);
    let notes = outside_notes(&times, wall);
    Ok(Profile { wall, functions, notes, called, waits })
}

/// A kind of wait at a line of a function of the project.
type At = (WaitKind, String, u32);

/// The waits in system calls that the profile of the processor holds, by the line of the project. Threads add
/// up there, so together they are cut down to the run.
fn profiled_waits<S: BuildHasher>(stacks: &[(f64, Vec<Frame>)], known: &HashSet<&str, S>) -> BTreeMap<At, f64> {
    let mut out: BTreeMap<At, f64> = BTreeMap::new();
    for (seconds, frames) in stacks {
        let Some(kind) = blocked(frames, known) else { continue };
        let own = frames.iter().map(|f| (declared(&f.0), f.1)).find(|f| known.contains(f.0.as_str()));
        if let Some((function, line)) = own.filter(|f| f.1 > 0) {
            *out.entry((kind, function, line)).or_default() += seconds;
        }
    }
    out
}

/// The waits at the lines of the project, named as the rows are, with what was counted there. Of the two
/// measures of a call that waits, the watching and the profile, the larger one is told.
fn told(ctx: &Ctx, funcs: &[Func], seen: &waits::Seen, profiled: BTreeMap<At, f64>, wall: f64) -> Vec<Wait> {
    let mut at: BTreeMap<At, f64> = BTreeMap::new();
    for w in &seen.waits {
        *at.entry((w.kind, w.function.clone(), w.line)).or_default() += w.seconds;
    }
    let all: f64 = profiled.values().sum();
    let scale = if all > wall { wall / all } else { 1.0 };
    for (key, seconds) in profiled {
        let known = at.entry(key).or_default();
        *known = known.max(seconds * scale);
    }
    at.into_iter()
        .filter_map(|((kind, symbol, line), seconds)| {
            let f = funcs.iter().find(|f| f.symbol == symbol)?;
            let path = util::forward_slashes(&f.path);
            let here = |s: &&waits::Site| s.kind == kind && s.file.eq_ignore_ascii_case(&path);
            // A command can be made on one line and waited for on another: then the only one of the function.
            let mut inside = seen.sites.iter().filter(here).filter(|s| (f.line..=f.end_line).contains(&s.line));
            let only = inside.next().filter(|_| inside.next().is_none());
            let site = seen.sites.iter().filter(here).find(|s| s.line == line).or(only);
            Some(Wait {
                kind,
                file: util::forward_slashes(f.path.strip_prefix(&ctx.root).unwrap_or(&f.path)),
                name: f.name.clone(),
                line,
                seconds: seconds.min(wall),
                count: site.map(|s| s.count),
                distinct: site.map(|s| s.distinct),
                what: site.and_then(|s| s.what.clone()),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {

    use super::*;

    #[test]
    fn a_library_has_the_name_of_its_module() {
        let packages = HashSet::from(["example.com/shop/cart"]);
        let name = |frame: &str| library(frame, &packages);
        assert_eq!(name("regexp.(*Regexp).doExecute").as_deref(), Some("regexp"));
        assert_eq!(name("encoding/json.(*decodeState).object").as_deref(), Some("encoding/json"));
        assert_eq!(
            name("github.com/yuin/goldmark/v2/parser.(*parser).Parse").as_deref(),
            Some("github.com/yuin/goldmark")
        );
        assert_eq!(name("runtime.mallocgc"), None);
        assert_eq!(name("internal/bytealg.IndexByte"), None);
        assert_eq!(name("example.com/shop/cart.init"), None);
        assert_eq!(name("main.main.func1"), None);
        let at = |names: &[&str]| -> Vec<Frame> { names.iter().map(|n| ((*n).to_owned(), 0)).collect() };
        assert_eq!(read_stack(&at(&["runtime.scanobject", "runtime.gcBgMarkWorker"])), [COLLECTOR]);
        assert_eq!(read_stack(&at(&["main.a", "main.main"])), ["main.a", "main.main"]);
    }

    #[test]
    fn calls_of_the_program_go_through_the_hooks() {
        let text = "package main\n\nimport (\n\t\"os\"\n)\n\n// os.Exit(9)\nfunc main() {\n\ts := `os.Exit(1)` + \"é \\\" os.Exit(2)\"\n\t_ = s\n\tend := os.Exit\n\t/* os.Exit(3) */ os.Exit(4)\n\tend(my.os.Exit, os.Exiting)\n}\n";
        let got = hooked_calls(text).unwrap();
        assert_eq!(got.matches("fastAnythingExit").count(), 2, "{got}");
        assert!(got.contains("end := fastAnythingExit\n") && got.contains("/* os.Exit(3) */ fastAnythingExit(4)"));
        assert!(
            got.contains("// os.Exit(9)") && got.contains("`os.Exit(1)`") && got.contains("my.os.Exit, os.Exiting")
        );
        assert!(got.ends_with("\nvar _ = os.Exit\n"));
        assert_eq!(got.lines().count(), text.lines().count() + 2);
        let read = "package main\n\nimport \"os\"\n\nfunc main() { os.ReadFile(\"a\"); _ = os.Open }\n";
        let got = hooked_calls(read).unwrap();
        assert!(got.contains("fastAnythingReadFile(\"a\"); _ = os.Open }") && got.ends_with("\nvar _ = os.ReadFile\n"));
        assert!(hooked_calls(&text.replace("\"os\"", "os \"example.com/os\"")).is_none());
        assert!(hooked_calls(&text.replace("package main", "package other")).is_none());
        assert!(hooked_calls("package main\n\nimport \"os\"\n\nfunc main() { os.Getenv(\"A\") }\n").is_none());
    }

    #[test]
    fn a_real_run_tells_what_it_waited_for() {
        if !have_go() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        // macOS's temp folder is behind a symlink; the profile has the real paths
        let root = if cfg!(windows) { dir.path().to_path_buf() } else { dir.path().canonicalize().unwrap() };
        let main = "package main\n\nimport (\n\t\"os\"\n\t\"time\"\n)\n\nfunc fetch() {\n\ttime.Sleep(40 * time.Millisecond)\n}\n\nfunc load() {\n\tfor i := 0; i < 20000; i++ {\n\t\tos.ReadFile(\"go.mod\")\n\t}\n}\n\nfunc main() {\n\tfor i := 0; i < 10; i++ {\n\t\tfetch()\n\t}\n\tload()\n}\n";
        fs::write(root.join("go.mod"), "module demo\n\ngo 1.22\n").unwrap();
        fs::write(root.join("main.go"), main).unwrap();
        let ctx = Ctx::new(&root).unwrap();
        let p = profile(&ctx, "go", &["run".into(), ".".into()], None).unwrap();
        let sleep = p.waits.iter().find(|w| w.kind == WaitKind::Sleep).expect("sleep");
        assert!(sleep.name == "fetch" && sleep.line == 9 && sleep.seconds > 0.25, "{sleep:?}");
        let row = p.functions.iter().find(|f| f.name == "fetch").expect("fetch");
        assert!(row.cumtime > 0.25 && row.lines.first().is_some_and(|l| l.0 == 9), "{row:?}");
        let read = p.waits.iter().find(|w| w.kind == WaitKind::Read).expect("read");
        assert_eq!((read.line, read.count, read.distinct), (14, Some(20000), Some(1)), "{read:?}");
        assert_eq!(fs::read_to_string(root.join("main.go")).unwrap(), main);
    }

    /// The hooks must compile with the language version of the module: `go 1.16` has no generics.
    #[test]
    fn a_module_of_an_old_go_can_be_profiled() {
        if !have_go() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let root = if cfg!(windows) { dir.path().to_path_buf() } else { dir.path().canonicalize().unwrap() };
        let main = "package main\n\nimport (\n\t\"net/http\"\n\t\"os\"\n\t\"os/exec\"\n)\n\nfunc load() {\n\tfor i := 0; i < 300; i++ {\n\t\tos.ReadFile(\"go.mod\")\n\t\tif f, err := os.Open(\"go.mod\"); err == nil {\n\t\t\tf.Close()\n\t\t}\n\t}\n\tfor i := 0; i < 20; i++ { exec.Command(\"go\", \"version\").Output() }\n\thttp.Get(\"http://127.0.0.1:1/\")\n}\n\nfunc main() {\n\tload()\n}\n";
        fs::write(root.join("go.mod"), "module demo\n\ngo 1.16\n").unwrap();
        fs::write(root.join("main.go"), main).unwrap();
        let ctx = Ctx::new(&root).unwrap();
        let p = profile(&ctx, "go", &["run".into(), ".".into()], None).unwrap();
        let run = p.waits.iter().find(|w| w.kind == WaitKind::Process).expect("process");
        assert_eq!((run.line, run.count, run.what.as_deref()), (16, Some(20), Some("go")), "{run:?}");
        assert!(!root.join("fast_anything_hooks_exec.go").exists());
        assert_eq!(fs::read_to_string(root.join("main.go")).unwrap(), main);
    }

    #[test]
    fn duration_ends_an_app_that_runs_until_closed() {
        if !Command::new("go").arg("version").output().is_ok_and(|o| o.status.success()) {
            eprintln!("no go on PATH, skipping");
            return;
        }
        let tmp = std::env::temp_dir();
        // macOS's temp folder is behind a symlink; the profile has the real paths
        let tmp = if cfg!(windows) { tmp } else { tmp.canonicalize().unwrap() };
        let dir = tmp.join(format!("fa-go-duration-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("go.mod"), "module demo\n\ngo 1.22\n").unwrap();
        // a server's shape: work, forever
        let work = "package main\n\nfunc work(n int) int {\n\ts := 0\n\tfor i := 0; i < n; i++ {\n\t\ts += i * i % 7\n\t}\n\treturn s\n}\n";
        let main = "package main\n\nimport \"time\"\n\nvar sink int\n\nfunc main() {\n\tfor {\n\t\tsink += work(5000000)\n\t\ttime.Sleep(time.Millisecond)\n\t}\n}\n";
        fs::write(dir.join("work.go"), work).unwrap();
        fs::write(dir.join("main.go"), main).unwrap();
        let ctx = Ctx::new(&dir).unwrap();
        let p = profile(&ctx, "go", &["run".into(), ".".into()], Some(1.5));
        let after = fs::read_to_string(dir.join("main.go")).unwrap();
        let _ = fs::remove_dir_all(&dir);
        let p = p.unwrap();
        assert!(p.functions.iter().any(|f| f.name == "work" && f.cumtime > 0.0), "{:?}", p.functions);
        assert!((1.0..12.0).contains(&p.wall), "{}", p.wall);
        assert_eq!(after, main);
    }

    fn have_go() -> bool {
        let found = Command::new("go").arg("version").output().is_ok_and(|o| o.status.success());
        if !found {
            eprintln!("no go on PATH, skipping");
        }
        found
    }

    fn function(path: &str, name: &str, calls: &[&str]) -> Func {
        serde_json::from_value(serde_json::json!({
            "symbol": format!("main.{name}"), "package": "main", "pkg_name": "main", "path": path, "name": name,
            "line": 1, "end_line": 2, "params": [], "returns": null, "blockers": [], "warnings": [],
            "calls": calls, "source": "",
        }))
        .unwrap()
    }

    #[test]
    fn helpers_of_sampled_functions_are_found_in_one_pass() {
        let mut funcs = vec![
            function("a/main.go", "hot", &["help", "other"]),
            function("a/util.go", "help", &[]),
            function("b/util.go", "help", &[]),
            function("a/util.go", "cold", &["hot"]),
        ];
        // a big module: none of these is sampled, so none adds to what is listed
        funcs.extend((0..20_000).map(|i| function(&format!("c/f{}.go", i % 50), &format!("f{i}"), &["help"])));
        let times = HashMap::from([("main.hot".to_string(), Spent::default())]);
        let called = called_by_sampled(&funcs, &times);
        let dir = |p: &'static str| Path::new(p).parent();
        assert!(called.contains(&(dir("a/x.go"), "help")) && called.contains(&(dir("a/x.go"), "other")));
        // not in another folder, and nothing calls a function that is only called by an unsampled one
        assert!(!called.contains(&(dir("b/x.go"), "help")) && !called.contains(&(dir("a/x.go"), "hot")));
        assert_eq!(called.len(), 2);
    }

    #[test]
    fn describe_reads_a_whole_package_at_once() {
        if !have_go() {
            return;
        }
        let dir = std::env::temp_dir().join(format!("fa-go-package-test-{}", std::process::id()));
        fs::create_dir_all(dir.join("sub")).unwrap();
        // the variables are declared in main.go and state.go, the functions that use them live elsewhere
        let files = [
            ("go.mod", "module demo\n\ngo 1.22\n"),
            (
                "main.go",
                "package main\n\nimport \"fmt\"\n\nvar seen = map[string]int{}\n\nfunc main() {\n\tfmt.Println(tally(\"a\"), next(2), total(3))\n}\n",
            ),
            (
                "state.go",
                "package main\n\nvar counter int\n\nvar _ = 0\n\ntype cfg struct{ n int }\n\nvar g cfg\nvar gp *int\nvar buf [8]byte\nvar list = []int{1, 2}\n",
            ),
            (
                "tally.go",
                "package main\n\nfunc tally(s string) int {\n\tn := len(s)\n\tseen[s]++\n\treturn n\n}\n\nfunc total(x int) int {\n\treturn helper(x) + 1\n}\n\nfunc helper(x int) int {\n\treturn x * 2\n}\n",
            ),
            (
                "writes.go",
                "package main\n\nfunc next(i int) int {\n\tcounter += i\n\treturn counter\n}\n\nfunc setf(x int) int {\n\tg.n = x\n\treturn x\n}\n\nfunc star(x int) int {\n\t*gp = x\n\treturn x\n}\n\nfunc del(s string) int {\n\tdelete(seen, s)\n\treturn 1\n}\n\nfunc cp(b []byte) int {\n\tcopy(buf[:], b)\n\treturn 1\n}\n\nfunc clr(x int) int {\n\tclear(list)\n\treturn x\n}\n\nfunc rng(xs []int) int {\n\tfor counter = range xs {\n\t}\n\treturn 0\n}\n\nfunc paren(x int) int {\n\t(counter) = x\n\treturn x\n}\n\nfunc slot(x int) int {\n\tlist[0] = x\n\treturn x\n}\n",
            ),
            (
                "clean.go",
                "package main\n\nfunc shadow(x int) int {\n\tcounter := x\n\tcounter++\n\treturn counter\n}\n\nfunc param(counter int, seen map[string]int, p *cfg) int {\n\tcounter++\n\tseen[\"a\"]++\n\tp.n = 3\n\treturn counter\n}\n\nfunc rangeLocal(xs []int) int {\n\tt := 0\n\tfor counter := range xs {\n\t\tcounter++\n\t\tt += counter\n\t}\n\treturn t\n}\n\nfunc closure(xs []int) int {\n\tf := func(counter int) int {\n\t\tcounter++\n\t\treturn counter\n\t}\n\treturn f(1)\n}\n\nfunc blank(x int) int {\n\t_ = x\n\treturn x\n}\n\nfunc read(s string) int {\n\treturn seen[s] + counter + g.n + list[0]\n}\n\nfunc skip(_ int, s string) int {\n\treturn len(s)\n}\n",
            ),
            // another package keeps its variables to itself (Leak doesn't compile: describe only parses)
            (
                "sub/sub.go",
                "package sub\n\nvar hits int\n\nfunc Bump() int {\n\thits++\n\treturn hits\n}\n\nfunc Leak(x int) int {\n\tcounter++\n\treturn x\n}\n",
            ),
        ];
        for (name, text) in files {
            fs::write(dir.join(name), text).unwrap();
        }
        let ctx = Ctx::new(&dir).unwrap();
        let funcs = describe(&ctx, "go");
        let _ = fs::remove_dir_all(&dir);
        let funcs = funcs.unwrap();
        let find = |n: &str| funcs.iter().find(|f| f.name == n).unwrap();
        let writes = |n: &str| find(n).blockers.iter().any(|b| b == "writes package-level variables");
        for name in ["tally", "next", "setf", "star", "del", "cp", "clr", "rng", "paren", "slot", "Bump"] {
            assert!(writes(name), "{name}: {:?}", find(name).blockers);
        }
        for name in ["total", "helper", "shadow", "param", "rangeLocal", "closure", "blank", "read", "skip", "Leak"] {
            assert!(!writes(name), "{name}: {:?}", find(name).blockers);
        }
        // a helper in another file is still a helper
        assert_eq!(find("total").calls, ["helper"]);
        assert!(find("total").blockers.is_empty(), "{:?}", find("total").blockers);
        // a blank parameter can't be passed on by name
        assert!(find("skip").blockers.iter().any(|b| b == "has unnamed parameters"), "{:?}", find("skip").blockers);
    }

    #[test]
    fn go_commands_and_profiles() {
        let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        let r = GoRun::parse(&s(&["run", "-tags", "x", ".", "--n", "3"])).unwrap();
        assert_eq!((r.flags.len(), r.targets[0].as_str(), r.args.len()), (2, ".", 2));
        let r = GoRun::parse(&s(&["run", "main.go", "fuzzy.go", "a"])).unwrap();
        assert!(r.files_mode() && r.targets.len() == 2 && r.args == ["a"]);
        assert!(GoRun::parse(&s(&["build", "."])).is_err());
        assert!(is_go("go") && is_go("C:\\Go\\bin\\go.exe") && !is_go("gofmt"));
    }

    #[test]
    fn our_own_code_does_not_move_the_lines_of_the_source() {
        let source = "package main\n\nfunc main() {\n\twork()\n}\n";
        let hooked = native::insert_in_body(source, "//", "hooks", "defer done()", find_body("main", 3)).unwrap();
        let text = keep_lines(&hooked, "app.go");
        assert!(text.contains("\n//line app.go:4\n\twork()\n"), "{text}");
        assert_eq!(keep_lines(source, "app.go"), source);
    }

    #[test]
    fn a_function_on_one_line_can_take_our_code() {
        let file = Path::new("app.go");
        let source = "package main\n\nfunc main() { work(map[string]int{}) }\n";
        let text = opened(source, "main", 3, file);
        assert_eq!(text, "package main\n\nfunc main() {\n//line app.go:3\n work(map[string]int{}) }\n");
        let hooked = native::insert_in_body(&text, "//", "hooks", "defer done()", find_body("main", 3)).unwrap();
        assert!(keep_lines(&hooked, "app.go").contains("//line app.go:4\n//line app.go:3\n work("), "{hooked}");
        let any = "func pick(f func(int) int, x struct{}) interface{} { return x }\n";
        assert!(opened(any, "pick", 1, file).contains("interface{} {\n//line app.go:1\n return x }"));
        for same in ["func main() {\n\twork()\n}\n", "func main() { // go\n\twork()\n}\n", "func other() { x() }\n"] {
            assert_eq!(opened(same, "main", 1, file), same);
        }
    }

    #[test]
    fn go_cpu_interval_requires_consistent_cpu_traces() {
        let period = |text: &str| cpu_interval(text, &parse_traces(text));
        let cpu = "Type: cpu\nDuration: 2s\n-----------+---\n10ms main.a\n-----------+---\n10ms main.b\n-----------+---\n30ms main.c\n";
        assert_eq!(period(cpu), Some(0.01));
        assert_eq!(period(&cpu.replace("Type: cpu", "Type: delay")), None);
        assert_eq!(period(&cpu.replace("Type: cpu", "")), None);
        assert_eq!(period(&cpu.replace("30ms", "25ms")), None);
        assert_eq!(period(&cpu.replace("10ms", "20ms")), None);
        assert_eq!(period("Type: cpu\n-----------+---\n10ms main.a\n"), None);
        assert_eq!(period("Type: cpu\nDuration: 10ms\n"), None);
        assert_eq!(profiled(cpu), Some(2.0));
        assert_eq!(profiled("Type: cpu\nDuration: 1.5s, Total samples = 1s (66%)\n-----------+---\n"), Some(1.5));
    }

    #[test]
    fn time_in_the_system_belongs_to_the_function_that_asked_for_it() {
        let text = "Type: cpu\nDuration: 1s\n-----------+-----\n      30ms   runtime.cgocall\n             os.Stat (inline)\n             \
                    a.org/lint.findProject\n             a.org/lint.(*Linter).Lint.func2\n             main.main\n\
                    -----------+-----\n     key:value\n      10ms   a.org/lint.max[...]\n             a.org/lint.max[...]\n             \
                    a.org/lint.(*Linter).Lint\n             main.main\n-----------+-----\n      20ms   runtime.gcBgMarkWorker\n";
        let stacks = parse_traces(text);
        assert_eq!(stacks.len(), 3);
        assert_eq!(stacks[0].1[1], ("os.Stat".to_owned(), 0));
        assert_eq!(
            frame("a.org/lint.(*Linter).Lint D:\\my app\\lint.go:42"),
            ("a.org/lint.(*Linter).Lint".to_owned(), 42)
        );
        let known =
            HashSet::from(["a.org/lint.findProject", "a.org/lint.(*Linter).Lint", "a.org/lint.max", "main.main"]);
        let times = spent(&stacks, &known);
        let near = |a: f64, b: f64| (a - b).abs() < 1e-9;
        let find = &times["a.org/lint.findProject"];
        assert!(near(find.own, 0.03) && near(find.total, 0.03));
        let lint = &times["a.org/lint.(*Linter).Lint"];
        assert!(near(lint.own, 0.0) && near(lint.total, 0.04), "{lint:?}");
        assert!(near(times["a.org/lint.max"].total, 0.01), "a recursive call counts once");
        assert!(near(times["main.main"].total, 0.04));
        assert_eq!(outside_notes(&times, 0.1), ["lint.findProject spends 100% of its time in os.Stat"]);
    }

    #[test]
    fn spent_deduplicates_recursive_first_frame_after_deep_stack_spill() {
        let deep_names: Vec<String> = (0..20).map(|i| format!("main.deep{i}")).collect();
        let mut known_set: HashSet<&str> = deep_names.iter().map(String::as_str).collect();
        known_set.insert("main.rec");
        let deep_stack: Vec<Frame> = deep_names.iter().enumerate().map(|(i, n)| (n.clone(), (i + 1) as u32)).collect();
        let recursive_stack: Vec<Frame> = vec![("main.rec".to_owned(), 10), ("main.rec".to_owned(), 20)];
        let stacks = vec![(1.0, deep_stack), (1.0, recursive_stack)];
        let times = spent(&stacks, &known_set);
        assert!((times["main.rec"].total - 1.0).abs() < 1e-9, "got {:?}", times["main.rec"]);
        assert!((times["main.rec"].own - 1.0).abs() < 1e-9, "got {:?}", times["main.rec"]);
    }
}
