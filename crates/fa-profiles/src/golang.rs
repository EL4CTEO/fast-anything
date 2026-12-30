//! Go backend: apps run as  go run .  (or a package path, or a list of files). fast-anything builds
//! the binary itself, so timing never includes the compiler. Profiled with runtime/pprof, read with
//! go/parser, and bridged with the Windows loader or dlopen through cgo elsewhere.

use crate::backend::{self, Profile, Recording};
use crate::called::{COLLECTOR, Called, IDLE};
use crate::hotspot::{Hotspot, Param, hottest};
use crate::native::{self, Flavor, Patches};
use crate::python::DISABLE_ENV;
use crate::state::{Ctx, Port, Verify};
use crate::util::{self, combined, output, tail};
use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const DESCRIBE: &str = include_str!("golang/describe.go");
const REC: &str = include_str!("golang/rec.go");
const HOOKS: &str = include_str!("golang/hooks.go");
const BRIDGE: &str = include_str!("golang/bridge.go");
const BRIDGE_WINDOWS: &str = include_str!("golang/bridge_windows.go");
const BRIDGE_UNIX: &str = include_str!("golang/bridge_unix.go");
const BRIDGE_NOCGO: &str = include_str!("golang/bridge_nocgo.go");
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

/// The command bench times: the binary, built once.
pub fn bench_command(ctx: &Ctx, go: &str) -> Result<(String, Vec<String>)> {
    let run = GoRun::parse(&ctx.state.command[1..])?;
    let bin = build(ctx, go, &run, &[])?;
    Ok((bin.to_string_lossy().into_owned(), run.args))
}

#[derive(Deserialize, Clone)]
struct Func {
    symbol: String,
    package: String,
    pkg_name: String,
    path: PathBuf,
    name: String,
    line: u32,
    end_line: u32,
    params: Vec<Param>,
    returns: Option<String>,
    blockers: Vec<String>,
    warnings: Vec<String>,
    calls: Vec<String>,
    source: String,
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

fn module_of(ctx: &Ctx, f: &Func) -> String {
    if f.package == "main" {
        return "main".into();
    }
    let dir = f.path.parent().unwrap_or(&ctx.root);
    let rel = util::forward_slashes(dir.strip_prefix(&ctx.root).unwrap_or(dir));
    if rel.is_empty() { f.pkg_name.clone() } else { rel.replace('/', ".") }
}

fn hotspot(ctx: &Ctx, f: &Func, flat: f64, cum: f64) -> Hotspot {
    Hotspot {
        file: util::forward_slashes(f.path.strip_prefix(&ctx.root).unwrap_or(&f.path)),
        line: f.line,
        end_line: f.end_line,
        name: f.name.clone(),
        qualname: f.name.clone(),
        module: Some(module_of(ctx, f)),
        kind: "function".into(),
        tottime: flat,
        cumtime: cum,
        portability: if f.blockers.is_empty() { 0.9 } else { 0.0 },
        blockers: f.blockers.clone(),
        warnings: f.warnings.clone(),
        params: f.params.clone(),
        returns: f.returns.clone(),
        source: f.source.clone(),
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
    // os.Exit ends the program without the deferred call: say it through the hook, which saves first.
    for file in fs::read_dir(&main_dir)?.filter_map(|e| Some(e.ok()?.path())) {
        let name = file.file_name().map_or_else(Default::default, |n| n.to_string_lossy().into_owned());
        if !name.ends_with(".go") || name.ends_with("_test.go") || name == "fast_anything_hooks.go" {
            continue;
        }
        if let Some(text) = fs::read_to_string(&file).ok().and_then(|text| saved_exits(&text)) {
            patches.write(&file, &text)?;
        }
    }
    Ok((patches, created))
}

/// The text with `os.Exit` going through the hook, or None when it has none. Lines stay where they are.
fn saved_exits(text: &str) -> Option<String> {
    let code = code_only(text);
    code.lines().any(|line| line.split("//").next().unwrap_or("").trim_end() == "package main").then_some(())?;
    // The name of an import is a text, so it is read from the source. Under another name it is not `os`.
    text.lines().any(|line| matches!(line.trim(), "\"os\"" | "import \"os\"")).then_some(())?;
    let part = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b >= 0x80;
    let mut out = String::with_capacity(text.len() + 32);
    let mut done = 0;
    for (at, found) in code.match_indices("os.Exit") {
        let before = code.as_bytes()[..at].last();
        let after = code.as_bytes().get(at + found.len());
        if before.is_some_and(|b| part(*b) || *b == b'.') || after.is_some_and(|b| part(*b)) {
            continue;
        }
        out.push_str(&text[done..at]);
        out.push_str("fastAnythingExit");
        done = at + found.len();
    }
    if done == 0 {
        return None;
    }
    out.push_str(&text[done..]);
    // Go refuses an import that nothing uses.
    out.push_str("\nvar _ = os.Exit\n");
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
fn spent(stacks: &[(f64, Vec<Frame>)], known: &HashSet<&str>) -> HashMap<String, Spent> {
    let mut out: HashMap<String, Spent> = HashMap::new();
    for (seconds, frames) in stacks {
        let mut seen: Vec<String> = Vec::new();
        let mut below: Option<&str> = None;
        for (frame, line) in frames {
            let name = declared(frame);
            if !known.contains(name.as_str()) {
                below = Some(frame);
                continue;
            }
            if seen.contains(&name) {
                continue;
            }
            let row = out.entry(name.clone()).or_default();
            row.total += seconds;
            if *line > 0 {
                *row.lines.entry(*line).or_default() += seconds;
            }
            if seen.is_empty() {
                row.own += seconds;
                if let Some(call) = below {
                    *row.outside.entry(call.to_owned()).or_default() += seconds;
                }
            }
            seen.push(name);
        }
    }
    out
}

/// The frames of a stack. Work for the garbage collector is told under one name, whichever function had to
/// help it.
fn read_stack(frames: &[Frame]) -> Vec<&str> {
    let collects = |name: &str| matches!(name, "runtime.gcBgMarkWorker" | "runtime.gcAssistAlloc" | "runtime.bgsweep");
    if frames.iter().any(|(name, _)| collects(name)) {
        return vec![COLLECTOR];
    }
    frames.iter().map(|(name, _)| name.as_str()).collect()
}

/// The module or the package of the standard library a function comes from. None for the runtime, which
/// nobody calls by choice, and for what the compiler added to a package of the project.
fn library(frame: &str, packages: &HashSet<&str>) -> Option<String> {
    let folder = frame.rfind('/').map_or(0, |at| at + 1);
    let package = &frame[..folder + frame[folder..].find('.')?];
    let own = package.is_empty() || packages.contains(package) || package.starts_with("main");
    let runtime = ["runtime", "internal", "syscall", "type:", "sync", "reflect", "unsafe"];
    if own || runtime.iter().any(|name| package.split('/').next() == Some(name)) {
        return None;
    }
    let parts: Vec<&str> = package.split('/').collect();
    // A version in the path of a module, as in gopkg.in/yaml.v3, was cut at its dot.
    let host = parts[0].contains('.');
    Some(if host { parts[..parts.len().min(3)].join("/") } else { package.to_owned() })
}

/// Functions that mostly wait for one call outside the module: the call is what to avoid or batch.
fn outside_notes(times: &HashMap<String, Spent>, wall: f64) -> Vec<String> {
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
fn called_by_sampled<'a>(funcs: &'a [Func], times: &HashMap<String, Spent>) -> HashSet<(Option<&'a Path>, &'a str)> {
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
    let started = Instant::now();
    let mut cmd = Command::new(&bin);
    if let Some(d) = duration {
        cmd.env("FAST_ANYTHING_STOP_AFTER_MS", ((d * 1000.0) as u64).to_string());
    }
    let (out, killed) = util::output_for(
        cmd.args(&run.args)
            .current_dir(&ctx.root)
            .env("FAST_ANYTHING_PPROF", &pprof)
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
    let known: HashSet<&str> = funcs.iter().map(|f| f.symbol.as_str()).collect();
    let traces = String::from_utf8_lossy(&traces.stdout);
    let stacks = parse_traces(&traces);
    let times = spent(&stacks, &known);
    let called = called_by_sampled(&funcs, &times);
    let mut functions: Vec<Hotspot> = Vec::new();
    let mut rows: HashMap<&str, usize> = HashMap::new();
    for f in &funcs {
        let sampled = times.get(&f.symbol);
        let helper = called.contains(&(f.path.parent(), f.name.as_str()));
        if sampled.is_some() || helper {
            let (own, total) = sampled.map(|s| (s.own, s.total)).unwrap_or_default();
            let mut row = hotspot(ctx, f, own, total);
            // A method the compiler wrote for the function sits at no line of it.
            let lines = sampled.into_iter().flat_map(|s| &s.lines).map(|(line, spent)| (*line, *spent));
            row.lines = hottest(lines.filter(|(line, _)| (f.line..=f.end_line).contains(line)), total, wall);
            rows.insert(&f.symbol, functions.len());
            functions.push(row);
        }
    }
    let packages: HashSet<&str> = funcs.iter().map(|f| f.package.as_str()).collect();
    let mut called = Called::new(
        stacks.iter().map(|(seconds, frames)| (*seconds, read_stack(frames))),
        &functions,
        |frame| rows.get(declared(frame).as_str()).copied(),
        |frame| library(frame, &packages),
    );
    called.interval = cpu_interval(&traces, &stacks);
    // The samples are of processor time. What the threads together did not use, the program waited.
    called.add(IDLE, wall - stacks.iter().map(|(seconds, _)| seconds).sum::<f64>());
    let called = Some(called);
    let notes = outside_notes(&times, wall);
    Ok(Profile { wall, base: ".".into(), functions, notes, output: combined(&out), called })
}

fn pkg_name(ctx: &Ctx, hs: &Hotspot) -> Result<String> {
    let text = fs::read_to_string(ctx.root.join(&hs.file))?;
    text.lines()
        .find_map(|l| l.trim().strip_prefix("package ").map(|p| p.trim().to_string()))
        .context("no package clause")
}

fn arg_list(hs: &Hotspot) -> String {
    hs.params.iter().map(|p| p.name.as_str()).collect::<Vec<_>>().join(", ")
}

/// The parameters passed on to another call: a variadic one is spread again with `...`.
fn call_args(hs: &Hotspot) -> String {
    hs.params
        .iter()
        .map(|p| if is_variadic(p) { format!("{}...", p.name) } else { p.name.clone() })
        .collect::<Vec<_>>()
        .join(", ")
}

fn is_variadic(p: &Param) -> bool {
    p.annotation.as_deref().is_some_and(|t| t.starts_with("..."))
}

/// The function's value type, and whether it also returns an error: "(T, error)" (see describe.go).
fn ret_parts(hs: &Hotspot) -> (String, bool) {
    let r = hs.returns.clone().unwrap_or_default();
    match r.strip_prefix('(').and_then(|t| t.strip_suffix(", error)")) {
        Some(t) => (t.to_string(), true),
        None => (r, false),
    }
}

fn ret(hs: &Hotspot) -> String {
    ret_parts(hs).0
}

pub fn record(ctx: &Ctx, go: &str, args: &[String], hs: &Hotspot, out: &Path, limit: usize) -> Result<Recording> {
    let run = GoRun::parse(args)?;
    let funcs = describe(ctx, go)?;
    let file = ctx.root.join(&hs.file);
    let text = fs::read_to_string(&file)?;
    let casts: Vec<String> = hs
        .params
        .iter()
        .enumerate()
        .map(|(i, p)| match p.annotation.as_deref().and_then(|t| t.strip_prefix("...")) {
            Some(item) => format!("a[{i}].([]{item})..."),
            None => format!("a[{i}].({})", p.annotation.as_deref().unwrap_or("any")),
        })
        .collect();
    let (value, errors) = ret_parts(hs);
    let prologue = if errors {
        format!(
            "if !fastAnythingRecInside {{\n\tfaP := fastAnythingRec([]any{{{args}}}, func(a []any) any {{\n\t\tfaV, faErr := {name}({casts})\n\t\treturn fastAnythingRecPair{{faV, faErr}}\n\t}}).(fastAnythingRecPair)\n\tfaV, _ := faP.V.({value})\n\treturn faV, faP.Err\n}}",
            args = arg_list(hs),
            name = hs.name,
            casts = casts.join(", "),
        )
    } else {
        format!(
            "if !fastAnythingRecInside {{\n\treturn fastAnythingRec([]any{{{args}}}, func(a []any) any {{ return {name}({casts}) }}).({value})\n}}",
            args = arg_list(hs),
            name = hs.name,
            casts = casts.join(", "),
        )
    };
    let patched =
        native::insert_in_body(&text, "//", &format!("recording {}", hs.id), &prologue, find_body(&hs.name, hs.line))?;
    let rec = REC.replace("/*PKG*/", &pkg_name(ctx, hs)?).replace("/*ID*/", &hs.id);
    let rec_path = native::sibling(&file, "fast_anything_rec.go")?;
    let (mut patches, extra) = instrument(ctx, &funcs, &run, vec![(rec_path, rec), (file.clone(), patched)])?;
    let bin = build(ctx, go, &run, &extra);
    patches.restore()?;
    let bin = bin?;
    let meta = out.with_extension("meta.json");
    let _ = fs::remove_file(&meta);
    let app = output(
        Command::new(&bin)
            .args(&run.args)
            .current_dir(&ctx.root)
            .env("FAST_ANYTHING_RECORD_OUT", out)
            .env("FAST_ANYTHING_RECORD_META", &meta)
            .env("FAST_ANYTHING_RECORD_LIMIT", limit.to_string())
            .env(DISABLE_ENV, "1")
            .stdin(Stdio::null()),
        "the app",
    )?;
    ensure!(app.status.success(), "the app failed while recording ({}):\n{}", app.status, tail(&combined(&app), 30));
    serde_json::from_str(
        &fs::read_to_string(&meta).context(
            "nothing was recorded: does the program end by itself, and not through os.Exit in another package?",
        )?,
    )
    .context("reading the recording summary")
}

// ------------------------------------------------------------------ the crate

/// Rust type for a Go type.
pub fn rust_type(t: &str) -> Option<String> {
    let t = t.trim();
    if let Some(item) = t.strip_prefix("...") {
        return Some(format!("Vec<{}>", rust_type(item)?));
    }
    // (T, error): the port returns Result<T, String>, Err for the error
    if let Some(value) = t.strip_prefix('(').and_then(|t| t.strip_suffix(", error)")) {
        return rust_type(value);
    }
    Some(match t {
        "int" | "int64" => "i64".into(),
        "int32" | "rune" => "i32".into(),
        "int16" => "i16".into(),
        "int8" => "i8".into(),
        "uint" | "uint64" => "u64".into(),
        "uint32" => "u32".into(),
        "uint16" => "u16".into(),
        "uint8" | "byte" => "u8".into(),
        "float64" => "f64".into(),
        "float32" => "f32".into(),
        "string" => "String".into(),
        "bool" => "bool".into(),
        _ if t.starts_with("[]") => format!("Vec<{}>", rust_type(&t[2..])?),
        _ if t.starts_with("map[string]") => format!("std::collections::HashMap<String, {}>", rust_type(&t[11..])?),
        _ if t.starts_with('[') => {
            let (n, inner) = t[1..].split_once(']')?;
            format!("[{}; {}]", rust_type(inner)?, n.parse::<usize>().ok()?)
        }
        _ => return None,
    })
}

pub const FLAVOR: Flavor = Flavor {
    lang: backend::Lang::Go,
    fence: "go",
    rust_type,
    default_json: |_| None,
    rules: &[
        "Go `int` is `i64` and wraps on overflow: use `wrapping_*` where the original can overflow.",
        "Go strings are UTF-8 bytes: `len(s)` and `s[i]` are bytes, `for _, r := range s` and `[]rune(s)` are characters. Do the same in Rust.",
        "A nil slice or map arrives (and may be returned) as an empty Vec or HashMap: fast-anything treats them as equal.",
        "Map iteration order is random in Go: return results in the order the original does when it's deterministic.",
        "A function returning (T, error): return `Err(message)` where it returns a non-nil error (its message is `err.Error()`); enabled, Go gets `errors.New(message)` back, so callers comparing against sentinel errors (`err == io.EOF`, `errors.Is`) won't match.",
    ],
    floats: Some(native::FLOATS),
};

pub fn scaffold(ctx: &Ctx, hs: &Hotspot, helpers: &[Hotspot], port: &Port) -> Result<String> {
    // helpers come from the function's own file, and a package spans files: add the ones next to it
    let mut helpers = helpers.to_vec();
    let dir = Path::new(&hs.file).parent();
    for name in &hs.calls {
        if helpers.iter().any(|h| &h.name == name) {
            continue;
        }
        let beside = |h: &&Hotspot| {
            h.name == *name && h.kind == "function" && h.file != hs.file && Path::new(&h.file).parent() == dir
        };
        helpers.extend(ctx.state.hotspots.iter().find(beside).cloned());
    }
    native::scaffold(ctx, hs, &helpers, port, &FLAVOR)
}

pub fn verify(ctx: &Ctx, port: &Port) -> Result<Verify> {
    native::verify(ctx, port, true)
}

// ------------------------------------------------------------------ the bridge

fn suffix(port: &Port) -> String {
    util::slug(&port.id)
}

fn bridge_files(file: &Path, port: &Port) -> Result<[PathBuf; 4]> {
    let s = suffix(port);
    Ok([
        native::sibling(file, &format!("fast_anything_{s}.go"))?,
        native::sibling(file, &format!("fast_anything_{s}_windows.go"))?,
        native::sibling(file, &format!("fast_anything_{s}_unix.go"))?,
        native::sibling(file, &format!("fast_anything_{s}_nocgo.go"))?,
    ])
}

fn hotspot_of<'a>(ctx: &'a Ctx, port: &Port) -> Result<&'a Hotspot> {
    ctx.state
        .hotspots
        .iter()
        .find(|h| h.id == port.id)
        .with_context(|| format!("{} isn't in the last scan: scan again", port.id))
}

/// The bridge's parameter list and the arguments it hands to the encoder. The bridge's body has locals (`in`,
/// `out`, `err`, `reply`, `zero`) and uses packages (`json`, `errors`, `bytes`, `os`, `reflect`) that a
/// parameter of the original with one of those names would hide or clash with, so its parameters are
/// named by position instead.
fn bridge_signature(hs: &Hotspot) -> (String, String) {
    let params: Vec<String> = hs
        .params
        .iter()
        .enumerate()
        .map(|(i, p)| format!("faA{i} {}", p.annotation.as_deref().unwrap_or("any")))
        .collect();
    let args: Vec<String> = (0..hs.params.len()).map(|i| format!("faA{i}")).collect();
    (params.join(", "), args.join(", "))
}

pub fn enable(ctx: &Ctx, port: &Port) -> Result<()> {
    let hs = hotspot_of(ctx, port)?;
    let file = ctx.root.join(&port.file);
    let text = fs::read_to_string(&file).with_context(|| format!("reading {}", port.file))?;
    if GoRun::parse(&ctx.state.command[1..]).is_ok_and(|r| r.files_mode()) {
        bail!("the app runs as  go run <files>: run it as  go run .  so Go picks up the bridge files, then scan again");
    }
    let s = suffix(port);
    let (_, lib) = port.lang.artifact(&port.ext);
    let lib = serde_json::to_string(&util::forward_slashes(&ctx.lib_dir().join(lib)))?;
    let (params, args) = bridge_signature(hs);
    let fill = |t: &str| {
        t.replace("/*PKG*/", &pkg_name(ctx, hs).unwrap_or_else(|_| "main".into()))
            .replace("/*ID*/", &port.id)
            .replace("/*S*/", &s)
            .replace("/*PARAMS*/", &params)
            .replace("/*ARGS*/", &args)
            .replace("/*RET*/", &ret(hs))
            .replace("/*ERRORS*/", if ret_parts(hs).1 { "true" } else { "false" })
            .replace("/*LIB*/", &lib)
    };
    let prologue = if ret_parts(hs).1 {
        format!("if faR, faErr, faOK := faFast_{s}({}); faOK {{\n\treturn faR, faErr\n}}", call_args(hs))
    } else {
        format!("if faR, _, faOK := faFast_{s}({}); faOK {{\n\treturn faR\n}}", call_args(hs))
    };
    let patched = native::insert_in_body(&text, "//", &port.id, &prologue, find_body(&port.func, hs.line))?;
    for (path, template) in bridge_files(&file, port)?.iter().zip([BRIDGE, BRIDGE_WINDOWS, BRIDGE_UNIX, BRIDGE_NOCGO]) {
        fs::write(path, fill(template))?;
    }
    fs::write(&file, patched).with_context(|| format!("writing {}", port.file))
}

pub fn disable(ctx: &Ctx, port: &Port) -> Result<()> {
    let file = ctx.root.join(&port.file);
    let text = fs::read_to_string(&file).with_context(|| format!("reading {}", port.file))?;
    fs::write(&file, native::strip_in_body(&text, "//", &port.id)).with_context(|| format!("writing {}", port.file))?;
    for path in bridge_files(&file, port)? {
        if path.exists() {
            fs::remove_file(path)?;
        }
    }
    Ok(())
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
    fn an_exit_of_the_program_saves_first() {
        let text = "package main\n\nimport (\n\t\"os\"\n)\n\n// os.Exit(9)\nfunc main() {\n\ts := `os.Exit(1)` + \"é \\\" os.Exit(2)\"\n\t_ = s\n\tend := os.Exit\n\t/* os.Exit(3) */ os.Exit(4)\n\tend(my.os.Exit, os.Exiting)\n}\n";
        let got = saved_exits(text).unwrap();
        assert_eq!(got.matches("fastAnythingExit").count(), 2, "{got}");
        assert!(got.contains("end := fastAnythingExit\n") && got.contains("/* os.Exit(3) */ fastAnythingExit(4)"));
        assert!(
            got.contains("// os.Exit(9)") && got.contains("`os.Exit(1)`") && got.contains("my.os.Exit, os.Exiting")
        );
        assert!(got.ends_with("\nvar _ = os.Exit\n"));
        assert_eq!(got.lines().count(), text.lines().count() + 2);
        assert!(saved_exits(&text.replace("\"os\"", "os \"example.com/os\"")).is_none());
        assert!(saved_exits(&text.replace("package main", "package other")).is_none());
        assert!(saved_exits("package main\n\nimport \"os\"\n\nfunc main() { os.Getenv(\"A\") }\n").is_none());
    }

    #[test]
    fn the_bridge_returns_the_ports_error() {
        if !Command::new("go").arg("version").output().is_ok_and(|o| o.status.success()) {
            eprintln!("no go on PATH, skipping");
            return;
        }
        let dir = std::env::temp_dir().join(format!("fa-go-bridge-error-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let bridge = BRIDGE
            .replace("/*S*/", "t")
            .replace("/*PKG*/", "main")
            .replace("/*ID*/", "m.parse")
            .replace("/*PARAMS*/", "s string")
            .replace("/*ARGS*/", "s")
            .replace("/*RET*/", "int")
            .replace("/*ERRORS*/", "true")
            .replace("/*LIB*/", "\"lib\"");
        // a stand-in for the port: an error for "x", a number otherwise
        let main = r#"package main

import "fmt"

func faLoad_t(path string) bool { return true }

func faInvoke_t(in []byte) []byte {
	if string(in) == `["x"]` {
		return []byte(`{"error":"bad input"}`)
	}
	return []byte(`{"ok":7}`)
}

func main() {
	n, err, ok := faFast_t("x")
	fmt.Println(n, err, ok)
	n, err, ok = faFast_t("7")
	fmt.Println(n, err, ok)
}
"#;
        fs::write(dir.join("go.mod"), "module t\n\ngo 1.22\n").unwrap();
        fs::write(dir.join("bridge.go"), bridge).unwrap();
        fs::write(dir.join("main.go"), main).unwrap();
        let run = Command::new("go").args(["run", "."]).current_dir(&dir).env("CGO_ENABLED", "0").output().unwrap();
        let _ = fs::remove_dir_all(&dir);
        assert!(run.status.success(), "{}", String::from_utf8_lossy(&run.stderr));
        assert_eq!(String::from_utf8_lossy(&run.stdout), "0 bad input true\n7 <nil> true\n");
    }

    #[test]
    fn a_value_and_an_error_are_portable_and_recorded() {
        if !Command::new("go").arg("version").output().is_ok_and(|o| o.status.success()) {
            eprintln!("no go on PATH, skipping");
            return;
        }
        let dir = std::env::temp_dir().join(format!("fa-go-value-error-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("go.mod"), "module demo\n\ngo 1.22\n").unwrap();
        let lib = "package main\n\nimport \"strconv\"\n\nfunc parse(s string) (int, error) {\n\treturn strconv.Atoi(s)\n}\n\nfunc half(n int) (h int, err error) {\n\th = n / 2\n\treturn\n}\n\nfunc split(s string) (int, int) {\n\treturn len(s), 0\n}\n";
        let main = "package main\n\nimport \"fmt\"\n\nfunc main() {\n\tt := 0\n\tfor _, s := range []string{\"1\", \"22\", \"x\", \"333\"} {\n\t\tn, err := parse(s)\n\t\tif err == nil {\n\t\t\tt += n\n\t\t}\n\t}\n\th, _ := half(t)\n\ta, _ := split(\"ab\")\n\tfmt.Println(t, h, a)\n}\n";
        fs::write(dir.join("lib.go"), lib).unwrap();
        fs::write(dir.join("main.go"), main).unwrap();
        let ctx = Ctx::open(&dir).unwrap();
        let funcs = describe(&ctx, "go").unwrap();
        let find = |n: &str| funcs.iter().find(|f| f.name == n).unwrap();
        assert_eq!(find("parse").returns.as_deref(), Some("(int, error)"));
        assert!(find("parse").blockers.is_empty(), "{:?}", find("parse").blockers);
        assert_eq!(find("half").returns.as_deref(), Some("(int, error)"));
        assert!(find("half").blockers.is_empty(), "named results: {:?}", find("half").blockers);
        assert!(find("split").blockers.iter().any(|b| b.starts_with("returns more than one value")));
        assert_eq!(rust_type("(int, error)").as_deref(), Some("i64"));
        let hs = Hotspot {
            id: "main.parse".into(),
            file: "lib.go".into(),
            line: 5,
            name: "parse".into(),
            qualname: "parse".into(),
            params: vec![Param { name: "s".into(), annotation: Some("string".into()), ..Param::default() }],
            returns: Some("(int, error)".into()),
            ..Hotspot::default()
        };
        let out = dir.join("rec.jsonl");
        let rec = record(&ctx, "go", &["run".into(), ".".into()], &hs, &out, 50);
        let lines = fs::read_to_string(&out).unwrap_or_default();
        let after = fs::read_to_string(dir.join("lib.go")).unwrap();
        let _ = fs::remove_dir_all(&dir);
        assert_eq!(rec.unwrap().calls, 4);
        assert!(lines.contains(r#"{"args":["22"],"result":22}"#), "{lines}");
        assert!(lines.contains(r#"{"args":["x"],"raises":"strconv.Atoi: parsing \"x\": invalid syntax"}"#), "{lines}");
        assert!(
            lines.contains(r#""raises":"strconv.Atoi: parsing \"\": invalid syntax","derived":"edge"}"#),
            "{lines}"
        );
        assert_eq!(after, lib);
    }

    #[test]
    fn variadic_functions_are_portable() {
        if !Command::new("go").arg("version").output().is_ok_and(|o| o.status.success()) {
            eprintln!("no go on PATH, skipping");
            return;
        }
        let dir = std::env::temp_dir().join(format!("fa-go-variadic-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("go.mod"), "module demo\n\ngo 1.22\n").unwrap();
        let lib = "package main\n\nfunc total(scale int, xs ...int) int {\n\ts := 0\n\tfor _, x := range xs {\n\t\ts += x * scale\n\t}\n\treturn s\n}\n";
        let main = "package main\n\nimport \"fmt\"\n\nfunc main() {\n\tfmt.Println(total(2, 1, 2, 3), total(3), total(1, []int{4, 5}...))\n}\n";
        fs::write(dir.join("lib.go"), lib).unwrap();
        fs::write(dir.join("main.go"), main).unwrap();
        let ctx = Ctx::open(&dir).unwrap();
        let f = describe(&ctx, "go").unwrap().into_iter().find(|f| f.name == "total").unwrap();
        assert!(f.blockers.is_empty(), "{:?}", f.blockers);
        assert_eq!(rust_type(f.params[1].annotation.as_deref().unwrap()).as_deref(), Some("Vec<i64>"));
        let hs = Hotspot {
            id: "main.total".into(),
            file: "lib.go".into(),
            line: 3,
            name: "total".into(),
            qualname: "total".into(),
            params: f.params.clone(),
            returns: f.returns.clone(),
            ..Hotspot::default()
        };
        let out = dir.join("rec.jsonl");
        let rec = record(&ctx, "go", &["run".into(), ".".into()], &hs, &out, 50);
        let lines = fs::read_to_string(&out).unwrap_or_default();
        let after = fs::read_to_string(dir.join("lib.go")).unwrap();
        let _ = fs::remove_dir_all(&dir);
        assert_eq!(rec.unwrap().calls, 3);
        assert!(lines.contains(r#"{"args":[2,[1,2,3]],"result":12}"#), "{lines}");
        assert!(
            lines.contains(r#"{"args":[3,null],"result":0}"#) || lines.contains(r#"{"args":[3,[]],"result":0}"#),
            "{lines}"
        );
        assert_eq!(after, lib);
    }

    #[test]
    fn records_a_function_that_lives_next_to_main() {
        if !Command::new("go").arg("version").output().is_ok_and(|o| o.status.success()) {
            eprintln!("no go on PATH, skipping");
            return;
        }
        let dir = std::env::temp_dir().join(format!("fa-go-main-file-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("go.mod"), "module demo\n\ngo 1.22\n").unwrap();
        let main = "package main\n\nimport \"fmt\"\n\nfunc double(x int) int {\n\treturn 2 * x\n}\n\nfunc main() {\n\tt := 0\n\tfor i := 0; i < 7; i++ {\n\t\tt += double(i)\n\t}\n\tfmt.Println(t)\n}\n";
        fs::write(dir.join("main.go"), main).unwrap();
        let ctx = Ctx::open(&dir).unwrap();
        let hs = Hotspot {
            id: "main.double".into(),
            file: "main.go".into(),
            line: 5,
            name: "double".into(),
            qualname: "double".into(),
            params: vec![Param { name: "x".into(), annotation: Some("int".into()), ..Param::default() }],
            returns: Some("int".into()),
            ..Hotspot::default()
        };
        let out = dir.join("rec.jsonl");
        let rec = record(&ctx, "go", &["run".into(), ".".into()], &hs, &out, 50);
        let after = fs::read_to_string(dir.join("main.go")).unwrap();
        let lines = fs::read_to_string(&out).unwrap_or_default();
        let _ = fs::remove_dir_all(&dir);
        assert_eq!(rec.unwrap().calls, 7);
        assert!(lines.contains("{\"args\":[3],\"result\":6}"), "{lines}");
        assert_eq!(after, main, "the app is left as it was");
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
        let ctx = Ctx::open(&dir).unwrap();
        let p = profile(&ctx, "go", &["run".into(), ".".into()], Some(1.5));
        let after = fs::read_to_string(dir.join("main.go")).unwrap();
        let _ = fs::remove_dir_all(&dir);
        let p = p.unwrap();
        assert!(p.functions.iter().any(|f| f.name == "work" && f.cumtime > 0.0), "{:?}", p.functions);
        assert!((1.0..12.0).contains(&p.wall), "{}", p.wall);
        assert_eq!(after, main);
    }

    #[test]
    fn the_bridge_carries_nan_and_infinity() {
        if !Command::new("go").arg("version").output().is_ok_and(|o| o.status.success()) {
            eprintln!("no go on PATH, skipping");
            return;
        }
        let dir = std::env::temp_dir().join(format!("fa-go-bridge-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let bridge = BRIDGE
            .replace("/*S*/", "t")
            .replace("/*PKG*/", "main")
            .replace("/*ID*/", "m.f")
            .replace("/*PARAMS*/", "xs []float64, m map[string]float64")
            .replace("/*ARGS*/", "xs, m")
            .replace("/*RET*/", "map[string][]float64")
            .replace("/*LIB*/", "\"lib\"")
            .replace("/*ERRORS*/", "false");
        // a stand-in for the port: it shows what it was sent, and answers with tagged floats
        let main = r#"package main

import (
	"fmt"
	"math"
)

var sent string

func faLoad_t(path string) bool { return true }

func faInvoke_t(in []byte) []byte {
	sent = string(in)
	return []byte(`{"ok":{"a":[1.5,{"$float":"NaN"},{"$float":"Infinity"},{"$float":"-Infinity"}],"b":[]}}`)
}

func main() {
	out, _, ok := faFast_t([]float64{math.NaN(), -0.5, math.Inf(-1)}, map[string]float64{"k": math.Inf(1)})
	fmt.Println(sent)
	fmt.Println(ok, out["a"][0], math.IsNaN(out["a"][1]), out["a"][2], out["a"][3], len(out["b"]))
}
"#;
        fs::write(dir.join("go.mod"), "module t\n\ngo 1.22\n").unwrap();
        fs::write(dir.join("bridge.go"), bridge).unwrap();
        fs::write(dir.join("main.go"), main).unwrap();
        let run = Command::new("go").args(["run", "."]).current_dir(&dir).env("CGO_ENABLED", "0").output().unwrap();
        let _ = fs::remove_dir_all(&dir);
        assert!(run.status.success(), "{}", String::from_utf8_lossy(&run.stderr));
        assert_eq!(
            String::from_utf8_lossy(&run.stdout),
            "[[{\"$float\":\"NaN\"},-0.5,{\"$float\":\"-Infinity\"}],{\"k\":{\"$float\":\"Infinity\"}}]\n\
             true 1.5 true +Inf -Inf 0\n"
        );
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
        let ctx = Ctx::open(&dir).unwrap();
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
    fn a_helper_in_another_file_goes_in_the_task() {
        let dir = std::env::temp_dir().join(format!("fa-go-helper-task-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let mut ctx = Ctx::open(&dir).unwrap();
        let hotspot = |name: &str, file: &str, calls: &[&str]| Hotspot {
            id: format!("main.{name}"),
            file: file.into(),
            name: name.into(),
            qualname: name.into(),
            kind: "function".into(),
            calls: calls.iter().map(|c| c.to_string()).collect(),
            source: format!("func {name}(x int) int {{\n\treturn x\n}}"),
            ..Hotspot::default()
        };
        let total = hotspot("total", "main.go", &["helper", "elsewhere"]);
        ctx.state.hotspots =
            vec![total.clone(), hotspot("helper", "util.go", &[]), hotspot("elsewhere", "sub/x.go", &[])];
        let port = Port {
            id: total.id.clone(),
            file: "main.go".into(),
            module: "main".into(),
            func: "total".into(),
            ext: "fa_main_total".into(),
            crate_dir: ".fast/ports/main.total".into(),
            recorded: 0,
            calls_seen: 0,
            verify: None,
            enabled: false,
            lang: backend::Lang::Go,
            owner: None,
            line: 1,
            sources: vec![],
        };
        let task = scaffold(&ctx, &total, &[], &port);
        let _ = fs::remove_dir_all(&dir);
        let task = task.unwrap();
        assert!(task.contains("func helper(x int) int {"), "{task}");
        // only the package's own files count
        assert!(
            !task.contains("func elsewhere(x int) int {") && task.contains("`elsewhere`: read it in main.go"),
            "{task}"
        );
    }

    #[test]
    fn go_run_files_builds_with_the_generated_files() {
        if !have_go() {
            return;
        }
        let dir = std::env::temp_dir().join(format!("fa-go-files-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("go.mod"), "module demo\n\ngo 1.22\n").unwrap();
        let lib = "package main\n\nfunc double(x int) int {\n\treturn 2 * x\n}\n";
        let main = "package main\n\nimport \"fmt\"\n\nfunc triple(x int) int {\n\treturn 3 * x\n}\n\nfunc main() {\n\tt := 0\n\tfor i := 0; i < 7; i++ {\n\t\tt += double(i) + triple(i)\n\t}\n\tfmt.Println(t)\n}\n";
        fs::write(dir.join("lib.go"), lib).unwrap();
        fs::write(dir.join("main.go"), main).unwrap();
        let ctx = Ctx::open(&dir).unwrap();
        let hs = |name: &str, line: u32, file: &str| Hotspot {
            id: format!("main.{name}"),
            file: file.into(),
            line,
            name: name.into(),
            qualname: name.into(),
            params: vec![Param { name: "x".into(), annotation: Some("int".into()), ..Param::default() }],
            returns: Some("int".into()),
            ..Hotspot::default()
        };
        // the recorded function is in one of the files the app was started with, and main.go is spelled ./main.go
        let out = dir.join("rec.jsonl");
        let both = ["run".into(), "./main.go".into(), "lib.go".into()];
        let rec = record(&ctx, "go", &both, &hs("double", 3, "lib.go"), &out, 50);
        let lines = fs::read_to_string(&out).unwrap_or_default();
        // or in main.go itself, which the build gets patched in place
        let out_main = dir.join("rec-main.jsonl");
        let rec_main = record(&ctx, "go", &both, &hs("triple", 5, "main.go"), &out_main, 50);
        let lines_main = fs::read_to_string(&out_main).unwrap_or_default();
        let after = (fs::read_to_string(dir.join("lib.go")).unwrap(), fs::read_to_string(dir.join("main.go")).unwrap());
        let _ = fs::remove_dir_all(&dir);
        assert_eq!(rec.unwrap().calls, 7);
        assert!(lines.contains("{\"args\":[3],\"result\":6}"), "{lines}");
        assert_eq!(rec_main.unwrap().calls, 7);
        assert!(lines_main.contains("{\"args\":[3],\"result\":9}"), "{lines_main}");
        assert_eq!(after, (lib.to_string(), main.to_string()), "the app is left as it was");
    }

    #[test]
    fn the_bridge_builds_whatever_the_parameters_are_called() {
        if !have_go() {
            return;
        }
        let dir = std::env::temp_dir().join(format!("fa-go-bridge-names-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("go.mod"), "module demo\n\ngo 1.22\n").unwrap();
        // parameters named like the bridge's locals (in, out, err, reply, zero) and the packages it imports
        let names = ["in", "out", "bytes", "json", "errors", "os", "reflect", "reply", "zero", "err"];
        let types = ["[]int", "int", "[]byte", "string", "int", "int", "int", "int", "int", "int"];
        let sig: Vec<String> = names.iter().zip(types).map(|(n, t)| format!("{n} {t}")).collect();
        let lib = format!(
            "package main\n\nfunc sumSq({}) int {{\n\ts := out + errors + os + reflect + reply + zero + err + len(bytes) + len(json)\n\tfor _, x := range in {{\n\t\ts += x * x\n\t}}\n\treturn s\n}}\n",
            sig.join(", ")
        );
        let main = "package main\n\nimport \"fmt\"\n\nfunc main() {\n\tfmt.Println(sumSq([]int{1, 2, 3}, 1, []byte(\"ab\"), \"c\", 4, 5, 6, 7, 8, 9))\n}\n";
        fs::write(dir.join("lib.go"), &lib).unwrap();
        fs::write(dir.join("main.go"), main).unwrap();
        let mut ctx = Ctx::open(&dir).unwrap();
        ctx.state.command = vec!["go".into(), "run".into(), ".".into()];
        let hs = Hotspot {
            id: "main.sumSq".into(),
            file: "lib.go".into(),
            line: 3,
            name: "sumSq".into(),
            qualname: "sumSq".into(),
            params: names
                .iter()
                .zip(types)
                .map(|(n, t)| Param { name: n.to_string(), annotation: Some(t.into()), ..Param::default() })
                .collect(),
            returns: Some("int".into()),
            ..Hotspot::default()
        };
        let port = Port {
            id: hs.id.clone(),
            file: hs.file.clone(),
            module: "main".into(),
            func: "sumSq".into(),
            ext: "fa_main_sumsq".into(),
            crate_dir: ".fast/ports/main.sumSq".into(),
            recorded: 0,
            calls_seen: 0,
            verify: None,
            enabled: false,
            lang: backend::Lang::Go,
            owner: None,
            line: 3,
            sources: vec![],
        };
        ctx.state.hotspots = vec![hs];
        let enabled = enable(&ctx, &port);
        // no library to load, so the Go version answers: what matters is that the app builds and still runs
        let run = Command::new("go").args(["run", "."]).current_dir(&dir).env("CGO_ENABLED", "0").output().unwrap();
        let disabled = disable(&ctx, &port);
        let after = fs::read_to_string(dir.join("lib.go")).unwrap();
        let left = bridge_files(&dir.join("lib.go"), &port).unwrap().iter().filter(|p| p.exists()).count();
        let _ = fs::remove_dir_all(&dir);
        enabled.unwrap();
        assert!(run.status.success(), "{}", String::from_utf8_lossy(&run.stderr));
        assert_eq!(String::from_utf8_lossy(&run.stdout).trim(), "57");
        disabled.unwrap();
        assert_eq!((after, left), (lib, 0));
    }

    #[test]
    fn float32_results_are_recorded_as_the_float64_they_widen_to() {
        if !have_go() {
            return;
        }
        let dir = std::env::temp_dir().join(format!("fa-go-float32-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("go.mod"), "module demo\n\ngo 1.22\n").unwrap();
        let lib = "package main\n\nfunc tenth(x float32) float32 {\n\treturn x / 10\n}\n";
        let main = "package main\n\nimport \"fmt\"\n\nfunc main() {\n\tvar t float32\n\tfor i := 1; i < 4; i++ {\n\t\tt += tenth(float32(i))\n\t}\n\tfmt.Println(t)\n}\n";
        fs::write(dir.join("lib.go"), lib).unwrap();
        fs::write(dir.join("main.go"), main).unwrap();
        let ctx = Ctx::open(&dir).unwrap();
        let hs = Hotspot {
            id: "main.tenth".into(),
            file: "lib.go".into(),
            line: 3,
            name: "tenth".into(),
            qualname: "tenth".into(),
            params: vec![Param { name: "x".into(), annotation: Some("float32".into()), ..Param::default() }],
            returns: Some("float32".into()),
            ..Hotspot::default()
        };
        let out = dir.join("rec.jsonl");
        let rec = record(&ctx, "go", &["run".into(), ".".into()], &hs, &out, 50);
        let lines = fs::read_to_string(&out).unwrap_or_default();
        let _ = fs::remove_dir_all(&dir);
        rec.unwrap();
        // what a Rust port's f32 comes back as in the reply: exactly this number, not 0.1
        assert!(lines.contains("{\"args\":[1.0],\"result\":0.10000000149011612}"), "{lines}");
        assert!(lines.contains("{\"args\":[3.0],\"result\":0.30000001192092896}"), "{lines}");
    }

    #[test]
    fn go_commands_and_profiles() {
        let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        let r = GoRun::parse(&s(&["run", "-tags", "x", ".", "--n", "3"])).unwrap();
        assert_eq!((r.flags.len(), r.targets[0].as_str(), r.args.len()), (2, ".", 2));
        let r = GoRun::parse(&s(&["run", "main.go", "fuzzy.go", "a"])).unwrap();
        assert!(r.files_mode() && r.targets.len() == 2 && r.args == ["a"]);
        assert!(GoRun::parse(&s(&["build", "."])).is_err());
        assert_eq!(rust_type("[][2]int").as_deref(), Some("Vec<[i64; 2]>"));
        assert_eq!(rust_type("map[string][]float64").as_deref(), Some("std::collections::HashMap<String, Vec<f64>>"));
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
}
