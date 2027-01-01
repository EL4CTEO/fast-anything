//! PowerShell backend: apps run as  pwsh app.ps1  (PowerShell 7+) or  powershell -File app.ps1
//! (Windows PowerShell 5.1). Read with PowerShell's own parser; profiled through a line put after
//! each function for one run, which swaps in a wrapper with the same parameters (see
//! powershell/Bridge.cs). For that run each statement also gets a mark in front of it, on its own
//! line, which gives the time of every line and what lines waited for.

use crate::backend::{Profile, Wait, WaitKind};
use crate::hotspot::{Hotspot, hottest};
use crate::measurement::Ctx;
use crate::native::Patches;
use crate::python::DISABLE_ENV;
use crate::util::{self, combined, output, tail};
use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

/// Code outside any function, named as other languages name it.
const TOP: &str = "<module>";
const DESCRIBE: &str = include_str!("powershell/describe.ps1");
const BRIDGE: &str = include_str!("powershell/Bridge.cs");
const TYPES: &str = include_str!("powershell/types.ps1");
const RUN: &str = include_str!("powershell/run.ps1");
const LOADER: &str = include_str!("powershell/fast_anything.ps1");
/// Options of pwsh and powershell that take the next argument as their value.
const VALUE_OPTS: &[&str] = &[
    "-executionpolicy",
    "-ex",
    "-ep",
    "-workingdirectory",
    "-wd",
    "-wo",
    "-configurationname",
    "-config",
    "-custompipename",
    "-settingsfile",
    "-settings",
    "-windowstyle",
    "-w",
    "-inputformat",
    "-if",
    "-outputformat",
    "-of",
    "-o",
    "-version",
    "-psconsolefile",
];

pub fn is_powershell(program: &str) -> bool {
    matches!(util::program_stem(program).as_str(), "pwsh" | "pwsh-preview" | "powershell")
}

pub fn resolve(program: &str, root: &Path) -> Result<String> {
    let prog = if program.contains(['/', '\\']) { root.join(program) } else { PathBuf::from(program) };
    let script = "(Get-Process -Id $PID).Path; $PSVersionTable.PSVersion.ToString()";
    let out = output(
        Command::new(&prog).args(["-NoProfile", "-NonInteractive", "-Command", script]).current_dir(root),
        "PowerShell",
    )?;
    ensure!(out.status.success(), "{program} failed:\n{}", tail(&combined(&out), 5));
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    let mut lines = text.lines();
    let exe = lines.next().unwrap_or_default().trim().to_string();
    let version: Vec<u32> = lines.next().unwrap_or_default().split('.').filter_map(|s| s.parse().ok()).collect();
    ensure!(version.as_slice() >= &[5, 1][..], "PowerShell 5.1 or newer is needed (found {version:?})");
    Ok(exe)
}

/// "pwsh [options] [-File] app.ps1 [args]" split into the options, the script and its arguments.
fn entry(args: &[String]) -> Result<(&[String], &str, &[String])> {
    let mut i = 0;
    while i < args.len() && args[i].starts_with('-') {
        let opt = args[i].to_ascii_lowercase();
        ensure!(
            !["-command", "-c", "-encodedcommand", "-e", "-ec", "-enc", "-commandwithargs", "-cwa"]
                .contains(&opt.as_str()),
            "{} isn't supported; point PowerShell at a script, e.g.  fast scan -- pwsh app.ps1",
            args[i]
        );
        ensure!(opt != "-noexit" && opt != "-noe", "{} keeps PowerShell open: leave it out", args[i]);
        if opt == "-file" || opt == "-f" {
            let script = args.get(i + 1).context("-File needs a script")?;
            return Ok((&args[..i], script, &args[i + 2..]));
        }
        i += if VALUE_OPTS.contains(&opt.as_str()) { 2 } else { 1 };
    }
    match args.get(i) {
        Some(script) if script.to_ascii_lowercase().ends_with(".ps1") => Ok((&args[..i], script, &args[i + 1..])),
        _ => bail!("name the script to run, e.g.  fast scan -- pwsh app.ps1"),
    }
}

fn source_files(root: &Path, entry: &str) -> Vec<PathBuf> {
    let start = root.join(entry).parent().map(Path::to_path_buf).unwrap_or_else(|| root.to_path_buf());
    util::files_under(&start, &["node_modules", "bin", "obj", "target"], |name, _| {
        let name = name.to_ascii_lowercase();
        (name.ends_with(".ps1") || name.ends_with(".psm1")) && !name.ends_with(".tests.ps1")
    })
}

#[derive(Deserialize, Clone)]
struct Func {
    path: PathBuf,
    name: String,
    line: u32,
    end_line: u32,
    blockers: Vec<String>,
    calls: Vec<String>,
    /// A line after it can swap in a wrapper (a plain function with a name of its own).
    wrappable: bool,
}

impl Func {
    fn wrappable(&self) -> bool {
        self.wrappable && self.name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
    }
}

/// FNV-1a of the bridge's source: names its compiled copy, so a new fast-anything compiles its own.
fn bridge_hash() -> String {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in BRIDGE.bytes() {
        h = (h ^ u64::from(b)).wrapping_mul(0x100000001b3);
    }
    format!("{:08x}", h as u32)
}

/// The scripts and the bridge, in .fast/lib: next to the ports, where the enabled app finds them.
fn write_support(ctx: &Ctx) -> Result<PathBuf> {
    let dir = ctx.lib_dir();
    fs::create_dir_all(&dir)?;
    for (name, text) in [
        ("Bridge.cs", BRIDGE.to_string()),
        ("types.ps1", TYPES.replace("/*HASH*/", &bridge_hash())),
        ("run.ps1", RUN.to_string()),
        ("fast_anything.ps1", LOADER.to_string()),
    ] {
        let path = dir.join(name);
        if fs::read_to_string(&path).ok().as_deref() != Some(text.as_str()) {
            fs::write(&path, text).with_context(|| format!("writing {}", path.display()))?;
        }
    }
    Ok(dir)
}

/// A statement whose time the profile measures.
#[derive(Deserialize)]
struct Mark {
    path: PathBuf,
    /// The function it is in, "" outside functions.
    function: String,
    line: u32,
    /// Where it starts and ends, in bytes.
    start: usize,
    end: usize,
    calls: Vec<Call>,
}

/// A command or .NET method a statement calls.
#[derive(Deserialize)]
struct Call {
    name: String,
    /// A program, not a command of PowerShell.
    app: bool,
    /// It has -Wait.
    wait: bool,
    /// What Start-Process starts.
    program: Option<String>,
    /// Its arguments as an expression, one character a byte, where reading them again does no harm.
    args: Option<String>,
}

/// What a call waits for, and the program it starts.
fn waits_for(call: &Call) -> Option<(WaitKind, Option<String>)> {
    let name = call.name.to_ascii_lowercase().replace("[system.", "[");
    let stem = |program: &str| util::program_stem(program);
    let kind = match name.as_str() {
        "start-sleep" | "[threading.thread]::sleep" => WaitKind::Sleep,
        "get-content" | "import-csv" | "import-clixml" => WaitKind::Read,
        "set-content" | "add-content" | "out-file" | "export-csv" | "export-clixml" => WaitKind::Write,
        "invoke-webrequest" | "invoke-restmethod" => WaitKind::Net,
        "invoke-sqlcmd" => WaitKind::Query,
        "[threading.monitor]::enter" | "[threading.monitor]::tryenter" | ".waitone" => WaitKind::Lock,
        "wait-job" | "wait-process" | "foreach-object -parallel" => WaitKind::Join,
        "receive-job" if call.wait => WaitKind::Join,
        "start-process" if call.wait => {
            return Some((
                WaitKind::Process,
                Some(call.program.as_deref().map_or_else(|| "Start-Process".into(), stem)),
            ));
        }
        _ if name.starts_with("[io.file]::read") => WaitKind::Read,
        _ if name.starts_with("[io.file]::write") || name.starts_with("[io.file]::append") => WaitKind::Write,
        _ if call.app => {
            return Some(match stem(&call.name).as_str() {
                "curl" | "wget" | "ssh" | "nc" => (WaitKind::Net, None),
                "psql" | "mysql" | "sqlite3" => (WaitKind::Query, None),
                program => (WaitKind::Process, Some(program.to_string())),
            });
        }
        _ => return None,
    };
    Some((kind, None))
}

/// The scripts with the marks of `At` around their statements, numbered from 1. The marks go on the
/// statements' own lines, so every line keeps its number.
fn mark(mut text: Vec<u8>, marks: &[(usize, &Mark)]) -> Vec<u8> {
    let mut pieces = Vec::new();
    for (id, m) in marks {
        match m.calls.iter().find(|c| waits_for(c).is_some()) {
            Some(call) => {
                let args = call.args.as_deref().unwrap_or("$null");
                pieces.push((m.end, ";[FastAnything.At]::E()".to_string()));
                pieces.push((m.start, format!("[FastAnything.At]::W({id},{args});")));
            }
            None => pieces.push((m.start, format!("[FastAnything.At]::L={id};"))),
        }
    }
    // from the end, so that the offsets before stay where they are
    pieces.sort_by_key(|p| std::cmp::Reverse(p.0));
    for (at, piece) in pieces {
        if at <= text.len() {
            // one character a byte, as the script was read
            text.splice(at..at, piece.chars().map(|c| c as u8));
        }
    }
    text
}

/// Whether the app may send a function's text to another process, where the marks would not work.
fn sends_code_away(text: &[u8]) -> bool {
    let text = String::from_utf8_lossy(text).to_ascii_lowercase();
    ["start-job", "invoke-command", "new-pssession"].iter().any(|c| text.contains(c))
        && ["function:", ".scriptblock", ".definition"].iter().any(|c| text.contains(c))
}

/// The top-level functions of `files`, and the statements to measure in them and in `script`.
fn describe(ctx: &Ctx, exe: &str, files: &[PathBuf], script_run: &str) -> Result<(Vec<Func>, Vec<Mark>)> {
    let script = ctx.fast.join("describe.ps1");
    fs::write(&script, DESCRIBE)?;
    let list = ctx.fast.join("ps-files.txt");
    fs::write(&list, files.iter().map(|f| f.to_string_lossy().into_owned()).collect::<Vec<_>>().join("\n"))?;
    let out = ctx.fast.join("ps-funcs.json");
    let _ = fs::remove_file(&out);
    let marks = ctx.fast.join("ps-marks.json");
    let _ = fs::remove_file(&marks);
    let run = output(
        Command::new(exe)
            .args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-File"])
            .arg(&script)
            .arg(&list)
            .arg(&out)
            .arg(ctx.root.join(script_run))
            .arg(&marks)
            .current_dir(&ctx.root)
            .stdin(Stdio::null()),
        "PowerShell",
    )?;
    ensure!(
        run.status.success() && out.exists() && marks.exists(),
        "reading the PowerShell sources failed:\n{}",
        tail(&combined(&run), 20)
    );
    let text = fs::read_to_string(&out)?;
    let funcs = serde_json::from_str(text.trim_start_matches('\u{feff}')).context("reading the function list")?;
    let text = fs::read_to_string(&marks)?;
    let marks = serde_json::from_str(text.trim_start_matches('\u{feff}')).context("reading the statement list")?;
    Ok((funcs, marks))
}

fn hotspot(ctx: &Ctx, f: &Func, calls: u64, own: f64, cum: f64) -> Hotspot {
    let file = util::relative(&ctx.root, &f.path);
    Hotspot {
        file,
        line: f.line,
        end_line: f.end_line,
        name: f.name.clone(),
        qualname: f.name.clone(),
        kind: "function".into(),
        ncalls: calls,
        tottime: own,
        cumtime: cum,
        blockers: f.blockers.clone(),
        calls: f.calls.clone(),
        ..Hotspot::default()
    }
}

/// The line that swaps in the wrapper for one run (see FastAnything.Session.Wrap).
fn wrap_line(name: &str, n: usize) -> String {
    format!(
        "if ($env:FAST_ANYTHING_MODE) {{ Set-Item -LiteralPath 'function:{name}' -Value ([scriptblock]::Create([FastAnything.Session]::Wrap(${{function:{name}}}, {n}))) }}"
    )
}

/// Byte offset right after line (1-based), if the file has a line after it.
fn after_line(text: &[u8], line: u32) -> Option<usize> {
    let mut seen = 0;
    for (i, b) in text.iter().enumerate() {
        if *b == b'\n' {
            seen += 1;
            if seen == line {
                return (i + 1 < text.len()).then_some(i + 1);
            }
        }
    }
    None
}

/// Put each text on a line of its own after the given line. Bytes: a script may not be UTF-8.
fn insert_after(text: &[u8], mut at: Vec<(u32, String)>) -> Vec<u8> {
    let nl: &[u8] = if text.windows(2).any(|w| w == b"\r\n") { b"\r\n" } else { b"\n" };
    let mut out = text.to_vec();
    at.sort_by_key(|a| std::cmp::Reverse(a.0));
    for (line, piece) in at {
        let mut bytes = piece.into_bytes();
        match after_line(&out, line) {
            Some(offset) => {
                bytes.extend_from_slice(nl);
                out.splice(offset..offset, bytes);
            }
            None => {
                if !out.ends_with(b"\n") {
                    out.extend_from_slice(nl);
                }
                out.extend_from_slice(&bytes);
                out.extend_from_slice(nl);
            }
        }
    }
    out
}

/// UTF-16 scripts (a BOM says so) can't be patched as bytes.
fn utf16(bytes: &[u8]) -> bool {
    bytes.starts_with(&[0xFF, 0xFE]) || bytes.starts_with(&[0xFE, 0xFF])
}

/// Run the app through fast-anything's launcher, with the app's own options and arguments.
fn run_app(
    ctx: &Ctx,
    exe: &str,
    args: &[String],
    mode: &str,
    env: &[(&str, &Path)],
    duration: Option<f64>,
) -> Result<(std::process::Output, bool)> {
    let (opts, script, rest) = entry(args)?;
    let lib = write_support(ctx)?;
    let mut cmd = Command::new(exe);
    if let Some(d) = duration {
        cmd.env("FAST_ANYTHING_STOP_AFTER", d.to_string());
    }
    cmd.args(opts)
        .arg("-File")
        .arg(lib.join("run.ps1"))
        .args(rest)
        .current_dir(&ctx.root)
        .env("FAST_ANYTHING_APP", ctx.root.join(script))
        .env("FAST_ANYTHING_MODE", mode)
        .env(DISABLE_ENV, "1")
        .stdin(Stdio::null());
    for (k, v) in env {
        cmd.env(k, v);
    }
    util::output_for(
        &mut cmd,
        "PowerShell",
        // the shell starts and compiles the bridge before the app runs: on a busy machine that alone takes seconds
        duration.map(|d| Duration::from_secs_f64(d.ceil() + 60.0)),
        Duration::from_secs(10),
    )
}

/// The measured times of the statements of one function, or of the code outside functions.
fn hot_lines(marks: &[(usize, &Mark)], times: &Value, total: f64, wall: f64) -> Vec<(u32, f64)> {
    let mut lines: BTreeMap<u32, f64> = BTreeMap::new();
    for (id, m) in marks {
        *lines.entry(m.line).or_default() += times[id.to_string()].as_f64().unwrap_or(0.0);
    }
    hottest(lines, total, wall)
}

/// What the statements waited for, from the times `At` took around them.
fn waits(ctx: &Ctx, marks: &[(usize, &Mark)], measured: &Value) -> Vec<Wait> {
    let mut found: Vec<Wait> = Vec::new();
    for (id, m) in marks {
        let Some(took) = measured[id.to_string()].as_array() else { continue };
        let Some((kind, what)) = m.calls.iter().find_map(waits_for) else { continue };
        let name = if m.function.is_empty() { TOP } else { &m.function };
        let wait = Wait {
            kind,
            file: util::relative(&ctx.root, &m.path),
            name: name.to_string(),
            line: m.line,
            seconds: took[0].as_f64().unwrap_or(0.0),
            count: took[1].as_u64(),
            distinct: took[2].as_u64(),
            what,
        };
        // statements that share a line wait as one
        match found.iter_mut().find(|w| {
            (w.kind, w.line, &w.file, &w.name, &w.what) == (kind, wait.line, &wait.file, &wait.name, &wait.what)
        }) {
            Some(same) => {
                same.seconds += wait.seconds;
                same.count = same.count.zip(wait.count).map(|(a, b)| a + b);
                same.distinct = same.distinct.max(wait.distinct);
            }
            None => found.push(wait),
        }
    }
    found.sort_by(|a, b| b.seconds.total_cmp(&a.seconds));
    found
}

/// `duration`: end the app after that many seconds (servers that run until closed).
pub fn profile(ctx: &Ctx, exe: &str, args: &[String], duration: Option<f64>) -> Result<Profile> {
    let (_, script, _) = entry(args)?;
    let (funcs, marks) = describe(ctx, exe, &source_files(&ctx.root, script), script)?;
    let mut by_file: BTreeMap<&Path, Vec<(u32, String)>> = BTreeMap::new();
    for (i, f) in funcs.iter().enumerate() {
        if f.wrappable() {
            by_file.entry(&f.path).or_default().push((f.end_line, wrap_line(&f.name, i)));
        }
    }
    let out = ctx.fast.join("profile.json");
    let _ = fs::remove_file(&out);
    let mut notes = Vec::new();
    let mut patches = Patches::new(ctx)?;
    let mut texts: BTreeMap<&Path, Vec<u8>> = BTreeMap::new();
    for path in by_file.keys().copied().chain(marks.iter().map(|m| m.path.as_path())) {
        if !texts.contains_key(path) {
            texts.insert(path, fs::read(path).with_context(|| format!("reading {}", path.display()))?);
        }
    }
    let away = texts.values().any(|text| sends_code_away(text));
    if away {
        notes.push("lines and waits are not measured: the app can send its functions to another process".to_string());
    }
    // A statement is measured where its function is timed.
    let marks: Vec<(usize, &Mark)> = marks
        .iter()
        .filter(|m| !away && !utf16(&texts[m.path.as_path()]))
        .filter(|m| {
            m.function.is_empty() || funcs.iter().any(|f| f.wrappable() && f.path == m.path && f.name == m.function)
        })
        .enumerate()
        .map(|(i, m)| (i + 1, m))
        .collect();
    for (path, text) in texts {
        if utf16(&text) {
            notes.push(format!(
                "{} is UTF-16: save it as UTF-8 to have its functions ranked",
                util::relative(&ctx.root, path)
            ));
            continue;
        }
        let here: Vec<(usize, &Mark)> = marks.iter().copied().filter(|(_, m)| m.path == path).collect();
        let wraps = by_file.remove(path).unwrap_or_default();
        patches.write_bytes(path, &insert_after(&mark(text, &here), wraps))?;
    }
    let run = run_app(ctx, exe, args, "profile", &[("FAST_ANYTHING_OUT", &out)], duration);
    patches.restore()?;
    let (run, killed) = run?;
    ensure!(!killed, "the app was still running 60s after --duration");
    ensure!(run.status.success(), "the app failed ({}):\n{}", run.status, tail(&combined(&run), 30));
    let result: Value = serde_json::from_str(&fs::read_to_string(&out).context("the profiler wrote nothing")?)?;
    let wall = result["wall"].as_f64().unwrap_or(0.0);
    let stats = result["stats"].as_object().cloned().unwrap_or_default();
    let stat = |i: usize| stats.get(&i.to_string()).and_then(Value::as_array).cloned();
    let marks_of = |path: &Path, function: &str| -> Vec<(usize, &Mark)> {
        marks.iter().copied().filter(|(_, m)| m.path == path && m.function == function).collect()
    };
    let mut functions = Vec::new();
    for (i, f) in funcs.iter().enumerate() {
        let helper =
            funcs.iter().enumerate().any(|(j, g)| stat(j).is_some() && g.path == f.path && g.calls.contains(&f.name));
        match stat(i) {
            Some(s) => {
                let total = s[2].as_f64().unwrap_or(0.0);
                let mut row = hotspot(ctx, f, s[0].as_u64().unwrap_or(0), s[1].as_f64().unwrap_or(0.0), total);
                row.lines = hot_lines(&marks_of(&f.path, &f.name), &result["lines"], total, wall);
                functions.push(row);
            }
            None if helper => functions.push(hotspot(ctx, f, 0, 0.0, 0.0)),
            None => {}
        }
    }
    // The script's code outside functions, as a row of its own.
    let path = ctx.root.join(script);
    let top: Vec<(usize, &Mark)> = marks
        .iter()
        .copied()
        .filter(|(_, m)| {
            m.function.is_empty() && util::relative(&ctx.root, &m.path) == util::relative(&ctx.root, &path)
        })
        .collect();
    if let Some((_, first)) = top.first() {
        let code = Func {
            path: first.path.clone(),
            name: TOP.into(),
            line: first.line,
            end_line: top.iter().map(|(_, m)| m.line).max().unwrap_or(first.line),
            blockers: vec!["is the script's code outside functions".into()],
            calls: Vec::new(),
            wrappable: false,
        };
        let mut row = hotspot(ctx, &code, 1, result["top"].as_f64().unwrap_or(0.0), wall);
        row.lines = hot_lines(&top, &result["lines"], wall, wall);
        functions.push(row);
    }
    let waits = waits(ctx, &marks, &result["waits"]);
    Ok(Profile { wall, functions, notes, called: None, waits })
}

#[cfg(test)]
mod tests {

    use super::*;

    fn args(s: &str) -> Vec<String> {
        s.split_whitespace().map(String::from).collect()
    }

    /// pwsh, or Windows PowerShell where that's all there is.
    fn shell() -> Option<&'static str> {
        ["pwsh", "powershell"].into_iter().find(|p| {
            Command::new(p).args(["-NoProfile", "-Command", "exit 0"]).output().is_ok_and(|o| o.status.success())
        })
    }

    fn temp(name: &str) -> PathBuf {
        let tmp = std::env::temp_dir();
        // macOS's temp folder is behind a symlink; PowerShell reports the real paths
        let tmp = if cfg!(windows) { tmp } else { tmp.canonicalize().unwrap() };
        let dir = tmp.join(format!("fa-ps-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// (name, calls, own, total) of each ranked function, for a failure message.
    fn times(p: &Profile) -> Vec<(&str, u64, f64, f64)> {
        p.functions.iter().map(|f| (f.name.as_str(), f.ncalls, f.tottime, f.cumtime)).collect()
    }

    #[test]
    fn spots_powershell_and_its_script() {
        assert!(is_powershell("pwsh") && is_powershell("powershell.exe") && is_powershell("/usr/bin/pwsh"));
        assert!(is_powershell("C:\\Program Files\\PowerShell\\7\\pwsh.exe") && !is_powershell("sh"));
        let a = args("app.ps1 -Count 5");
        let (opts, script, rest) = entry(&a).unwrap();
        assert_eq!((opts.len(), script, rest), (0, "app.ps1", &a[1..]));
        let a = args("-NoProfile -ExecutionPolicy Bypass -File tools/app.ps1 x");
        let (opts, script, rest) = entry(&a).unwrap();
        assert_eq!((opts, script, rest), (&a[..3], "tools/app.ps1", &a[5..]));
        let a = args("-nop -ep Bypass App.PS1");
        assert_eq!(entry(&a).unwrap().1, "App.PS1");
        assert!(entry(&args("-Command Get-Date")).unwrap_err().to_string().contains("isn't supported"));
        assert!(entry(&args("-NoExit app.ps1")).unwrap_err().to_string().contains("keeps PowerShell open"));
        assert!(entry(&args("-NoProfile")).unwrap_err().to_string().contains("name the script"));
        assert!(entry(&args("app.py")).is_err());
    }

    #[test]
    fn lines_go_in_after_a_function_and_keep_the_files_line_endings() {
        let text = b"function f {\r\n}\r\nf\r\n";
        assert_eq!(insert_after(text, vec![(2, "X".into())]), b"function f {\r\n}\r\nX\r\nf\r\n");
        // two functions: the later insertion doesn't move the earlier one
        let text = b"function f {\n}\nfunction g {\n}\ng\n";
        assert_eq!(
            insert_after(text, vec![(2, "F".into()), (4, "G".into())]),
            b"function f {\n}\nF\nfunction g {\n}\nG\ng\n"
        );
        // the last line of the file, with and without a newline after it
        assert_eq!(insert_after(b"function f {\n}", vec![(2, "X".into())]), b"function f {\n}\nX\n");
        assert_eq!(insert_after(b"function f {\n}\n", vec![(2, "X".into())]), b"function f {\n}\nX\n");
        assert_eq!(after_line(b"a\nb\n", 1), Some(2));
        assert_eq!(after_line(b"a\nb\n", 2), None);
        assert!(utf16(&[0xFF, 0xFE, b'a', 0]) && !utf16(b"\xEF\xBB\xBFa"));
    }

    #[test]
    fn commands_are_told_apart() {
        let call = |name: &str, app: bool, wait: bool| {
            waits_for(&Call { name: name.into(), app, wait, program: None, args: None })
        };
        for (name, kind) in [
            ("Start-Sleep", WaitKind::Sleep),
            ("[System.Threading.Thread]::Sleep", WaitKind::Sleep),
            ("Get-Content", WaitKind::Read),
            ("[IO.File]::ReadAllText", WaitKind::Read),
            ("Out-File", WaitKind::Write),
            ("[System.IO.File]::AppendAllText", WaitKind::Write),
            ("Invoke-RestMethod", WaitKind::Net),
            ("Invoke-Sqlcmd", WaitKind::Query),
            ("[System.Threading.Monitor]::Enter", WaitKind::Lock),
            (".WaitOne", WaitKind::Lock),
            ("Wait-Process", WaitKind::Join),
        ] {
            assert_eq!(call(name, false, false), Some((kind, None)), "{name}");
        }
        assert_eq!(call("git.exe", true, false), Some((WaitKind::Process, Some("git".into()))));
        assert_eq!(call("curl", true, false), Some((WaitKind::Net, None)));
        assert_eq!(call("Start-Process", false, true), Some((WaitKind::Process, Some("Start-Process".into()))));
        assert_eq!(call("Start-Process", false, false), None);
        assert_eq!(call("Receive-Job", false, false), None);
        assert_eq!(call("Write-Host", false, false), None);
        assert!(sends_code_away(b"Start-Job ${function:Do-It}") && !sends_code_away(b"Start-Job { 1 }"));
    }

    #[test]
    fn marks_go_around_the_statements_of_their_own_lines() {
        let call = |name: &str, args: Option<&str>| Call {
            name: name.into(),
            app: false,
            wait: false,
            program: None,
            args: args.map(Into::into),
        };
        let mark_at =
            |start, end, calls| Mark { path: PathBuf::new(), function: String::new(), line: 1, start, end, calls };
        let plain = mark_at(0, 4, Vec::new());
        let sleep = mark_at(6, 19, vec![call("Start-Sleep", Some("@(1)"))]);
        assert_eq!(
            mark(b"$a=1\r\nStart-Sleep 1\r\n".to_vec(), &[(1, &plain), (2, &sleep)]),
            b"[FastAnything.At]::L=1;$a=1\r\n[FastAnything.At]::W(2,@(1));Start-Sleep 1;[FastAnything.At]::E()\r\n"
        );
    }

    #[test]
    fn reads_functions_with_powershells_own_parser() {
        let Some(exe) = shell() else {
            eprintln!("no PowerShell on PATH, skipping");
            return;
        };
        let dir = temp("describe");
        let app = "$factor = 3\n\
function Add-Pure([int]$a, $b = 2) {\n    $t = $a + $b\n    $t * 2\n}\n\
function Use-Outer($x) { $x * $factor }\n\
function Write-It($x) { Write-Host $x; Get-Content x.txt }\n\
function Get-Now { Get-Date }\n\
function Set-It($x) { $script:last = $x }\n\
function Each { process { $_ } }\n\
function Call-Them($x) { (Add-Pure $x) + (Add-Pure 1) }\n\
function Run-Git { git status }\n\
function Share-Line { 1 }; Share-Line\n";
        fs::write(dir.join("app.ps1"), app).unwrap();
        let ctx = Ctx::new(&dir).unwrap();
        let funcs = describe(&ctx, exe, &[dir.join("app.ps1")], "app.ps1");
        let _ = fs::remove_dir_all(&dir);
        let (funcs, _) = funcs.unwrap();
        let get = |name: &str| funcs.iter().find(|f| f.name == name).unwrap_or_else(|| panic!("{name} missing"));
        let pure = get("Add-Pure");
        assert!(pure.blockers.is_empty(), "{:?}", pure.blockers);
        assert_eq!((pure.line, pure.end_line), (2, 5));
        assert!(pure.wrappable());
        let blocker = |name: &str| get(name).blockers.join("; ");
        assert!(blocker("Use-Outer").contains("uses global variables: $factor"), "{}", blocker("Use-Outer"));
        assert!(blocker("Write-It").contains("does I/O: Write-Host, Get-Content"), "{}", blocker("Write-It"));
        assert!(blocker("Get-Now").contains("not deterministic: Get-Date"), "{}", blocker("Get-Now"));
        assert!(blocker("Set-It").contains("writes global state: $script:last"), "{}", blocker("Set-It"));
        assert!(blocker("Each").contains("pipeline input") && !get("Each").wrappable());
        assert!(blocker("Run-Git").contains("runs git"), "{}", blocker("Run-Git"));
        assert!(blocker("Share-Line").contains("shares its last line") && !get("Share-Line").wrappable());
        let caller = get("Call-Them");
        assert!(caller.blockers.is_empty() && caller.calls == ["Add-Pure"], "{:?}", caller.calls);
    }

    /// A whole run through the launcher.
    #[test]
    fn profiles_an_app() {
        let Some(exe) = shell() else {
            eprintln!("no PowerShell on PATH, skipping");
            return;
        };
        let dir = temp("run");
        let app = "param([int]$Rounds = 2)\n\
function Get-Primes([int]$limit) {\n    for ($n = 2; $n -le $limit; $n++) {\n        $prime = $true\n        \
for ($k = 2; $k * $k -le $n; $k++) { if ($n % $k -eq 0) { $prime = $false; break } }\n        if ($prime) { $n }\n    }\n}\n\
function Join-Words([string[]]$words, [switch]$upper, $sep = '-') {\n    if ($words.Count -eq 0) { throw 'nothing to join' }\n    \
$s = $words -join $sep\n    if ($upper) { $s.ToUpper() } else { $s }\n}\n\
$n = 0\nfor ($r = 0; $r -lt $Rounds * 6; $r++) { $n += @(Get-Primes ($r * 3)).Count }\n\
$w = Join-Words -words 'a', 'b' -upper\n$w += Join-Words 'c'\n\
try { Join-Words @() } catch { $w += '!' }\n\"$n $w\"\n";
        fs::write(dir.join("app.ps1"), app).unwrap();
        let ctx = Ctx::new(&dir).unwrap();
        let command = args("-NoProfile app.ps1 -Rounds 2");
        let result = profile(&ctx, exe, &command, None);
        let after = fs::read_to_string(dir.join("app.ps1")).unwrap();
        let _ = fs::remove_dir_all(&dir);
        let p = result.unwrap();
        assert_eq!(after, app, "the script is as it was");
        let primes_fn = p.functions.iter().find(|f| f.name == "Get-Primes").expect("Get-Primes is ranked");
        assert_eq!(primes_fn.ncalls, 12);
        assert!(primes_fn.cumtime > 0.0 && p.wall >= primes_fn.cumtime, "{} {}", p.wall, primes_fn.cumtime);
    }

    /// A whole run with lines that wait: where, how often and for what, without what was asked for.
    #[test]
    fn profiles_the_lines_and_waits_of_an_app() {
        let Some(exe) = shell() else {
            eprintln!("no PowerShell on PATH, skipping");
            return;
        };
        let dir = temp("waits");
        let app = "function Get-Slow($i) {\n    Start-Sleep -Milliseconds 60\n    $s = Get-Content data.txt\n    $i\n}\n\
$t = 0\nfor ($i = 0; $i -lt 5; $i++) { $t += Get-Slow $i }\nStart-Sleep -Milliseconds 100\n\
function Test-Tool {\n    git --version | Out-Null\n    if (-not $?) { 'failed' }\n}\nTest-Tool\n\"é $t\"\n";
        fs::write(dir.join("app.ps1"), app).unwrap();
        fs::write(dir.join("data.txt"), "secret").unwrap();
        let ctx = Ctx::new(&dir).unwrap();
        let p = profile(&ctx, exe, &args("-NoProfile app.ps1"), None);
        let after = fs::read_to_string(dir.join("app.ps1")).unwrap();
        let _ = fs::remove_dir_all(&dir);
        let p = p.unwrap();
        assert_eq!(after, app);
        let find = |kind: WaitKind, name: &str| {
            p.waits.iter().find(|w| w.kind == kind && w.name == name).unwrap_or_else(|| panic!("{:?}", p.waits))
        };
        let sleep = find(WaitKind::Sleep, "Get-Slow");
        assert_eq!((sleep.file.as_str(), sleep.line, sleep.count, sleep.distinct), ("app.ps1", 2, Some(5), Some(1)));
        assert!(sleep.seconds >= 0.25, "{}", sleep.seconds);
        let read = find(WaitKind::Read, "Get-Slow");
        assert_eq!((read.line, read.count, read.distinct), (3, Some(5), Some(1)));
        assert!(find(WaitKind::Sleep, TOP).seconds >= 0.08);
        // Test-Tool reads $?, so nothing of its body is marked
        assert!(!p.waits.iter().any(|w| w.kind == WaitKind::Process), "{:?}", p.waits);
        let slow = p.functions.iter().find(|f| f.name == "Get-Slow").unwrap();
        assert_eq!(slow.lines[0].0, 2, "{:?}", slow.lines);
        assert!(!serde_json::to_string(&p.waits).unwrap().contains("data.txt"));
    }

    #[test]
    fn duration_ends_an_app_that_runs_until_closed() {
        let Some(exe) = shell() else {
            eprintln!("no PowerShell on PATH, skipping");
            return;
        };
        let dir = temp("duration");
        // a server's shape: some work, then a long blocking wait
        let app = "function Step-Work([int]$n) {\n    $s = 0\n    for ($i = 0; $i -lt $n; $i++) { $s += $i * $i % 7 }\n    $s\n}\n\
for ($k = 0; $k -lt 3; $k++) { Step-Work 20000 | Out-Null }\nStart-Sleep -Seconds 3600\n";
        fs::write(dir.join("app.ps1"), app).unwrap();
        let ctx = Ctx::new(&dir).unwrap();
        let p = profile(&ctx, exe, &args("-NoProfile app.ps1"), Some(3.0));
        let after = fs::read_to_string(dir.join("app.ps1")).unwrap();
        let _ = fs::remove_dir_all(&dir);
        let p = p.unwrap();
        assert_eq!(after, app);
        let work = p.functions.iter().find(|f| f.name == "Step-Work").expect("Step-Work wasn't ranked");
        assert_eq!(work.ncalls, 3);
        assert!((2.5..14.0).contains(&p.wall), "{}", p.wall);
    }

    /// The calls still running when --duration ends the app (a server's loop) count up to then: the
    /// timer thread that saves the profile reads the stacks of the thread running the app.
    #[test]
    fn duration_counts_the_calls_still_running_when_it_ends_the_app() {
        let Some(exe) = shell() else {
            eprintln!("no PowerShell on PATH, skipping");
            return;
        };
        let dir = temp("duration-running");
        // Serve-Forever -> Crunch -> Spin, again and again: all three are on the stack at the end
        let app = "function Spin([int]$n) {\n    $s = 0\n    for ($i = 0; $i -lt $n; $i++) { $s += $i * 3 % 7 }\n    $s\n}\n\
function Crunch([int]$n) {\n    while ($true) { Spin $n | Out-Null }\n}\n\
function Serve-Forever {\n    Crunch 20000\n}\nServe-Forever\n";
        fs::write(dir.join("app.ps1"), app).unwrap();
        let ctx = Ctx::new(&dir).unwrap();
        let p = profile(&ctx, exe, &args("-NoProfile app.ps1"), Some(2.0));
        let _ = fs::remove_dir_all(&dir);
        let p = p.unwrap();
        let get =
            |name: &str| p.functions.iter().find(|f| f.name == name).unwrap_or_else(|| panic!("{name} wasn't ranked"));
        let (serve, crunch, spin) = (get("Serve-Forever"), get("Crunch"), get("Spin"));
        assert_eq!((serve.ncalls, crunch.ncalls), (1, 1));
        assert!(spin.ncalls > 1, "{}", spin.ncalls);
        assert!(serve.cumtime > 1.0 && crunch.cumtime > 1.0 && spin.cumtime > 0.5, "{:?}", times(&p));
        // each call's own time leaves out what it called, the running ones too: they add up to the run
        let own = serve.tottime + crunch.tottime + spin.tottime;
        assert!(own <= p.wall + 0.1, "{own}s of own time in a {}s run", p.wall);
        assert!(spin.tottime > crunch.tottime && spin.tottime > serve.tottime, "{:?}", times(&p));
    }

    /// An app that finishes fine is a good run, whatever a native command in it returned on the way;
    /// its own `exit N` is its exit code. (`pwsh -File app.ps1` does the same.)
    #[test]
    fn a_failed_native_command_on_the_way_is_not_a_failed_app() {
        let Some(exe) = shell() else {
            eprintln!("no PowerShell on PATH, skipping");
            return;
        };
        let dir = temp("exit-code");
        let fail = "& (Get-Process -Id $PID).Path -NoProfile -Command 'exit 1'\n";
        let head =
            "function Add-One([int]$n) {\n    $n + 1\n}\n$n = 0\nfor ($i = 0; $i -lt 20; $i++) { $n = Add-One $n }\n";
        let apps = [
            ("on-the-way", format!("{head}{fail}\"done $n\"\n")),
            ("last-statement", format!("{head}\"done $n\"\n{fail}")),
            ("exit-zero", format!("{head}{fail}exit 0\n")),
            ("exit-three", format!("{head}{fail}exit 3\n")),
        ];
        let ctx = Ctx::new(&dir).unwrap();
        let runs: Vec<_> = apps
            .iter()
            .map(|(name, text)| {
                fs::write(dir.join("app.ps1"), text).unwrap();
                (*name, profile(&ctx, exe, &args("-NoProfile app.ps1"), None))
            })
            .collect();
        let _ = fs::remove_dir_all(&dir);
        for (name, run) in &runs[..3] {
            let p = run.as_ref().unwrap_or_else(|e| panic!("{name}: {e:#}"));
            assert!(p.functions.iter().any(|f| f.name == "Add-One" && f.ncalls == 20), "{name}: {:?}", times(p));
        }
        let (name, run) = &runs[3];
        let error = format!("{:#}", run.as_ref().err().unwrap_or_else(|| panic!("{name} should have failed")));
        assert!(error.contains("exit code: 3") || error.contains("exit status: 3"), "{name}: {error}");
    }

    #[test]
    fn wrappers_forward_bound_parameters_and_only_local_extra_arguments() {
        let check = r#"
$ErrorActionPreference = 'Stop'
. (Join-Path $args[0] 'types.ps1')
function Assert-Equal($got, $want) { if ($got -cne $want) { throw "got [$got], expected [$want]" } }
function Read-Status {
    param([Parameter(Mandatory)][string]$Name,
          [ValidateSet('ok','fail')][string]$Status,
          [string]$Label = "$Name-label",
          [switch]$Recurse,
          $Payload)
    if ($Recurse) { Invoke-Wrapped -Name 'nested'; return }
    "$Name/$Status/$Label/$($PSBoundParameters.ContainsKey('Status'))/$($PSBoundParameters.ContainsKey('Label'))"
}
function Read-Optional {
    [CmdletBinding()]param([ValidateNotNullOrEmpty()][string]$Optional)
    $PSBoundParameters.ContainsKey('Optional')
}
function Read-Extra($First) { "$First/$($args -join ',')" }
function Read-Remaining {
    param([Parameter(ValueFromRemainingArguments)][string[]]$Tail)
    $Tail -join ','
}

$source = ${function:Read-Status}
[void][FastAnything.Prof]::Add($source, 0)
[FastAnything.Rec]::Set($source, 10)
[FastAnything.Port]::F.Add($source)
foreach ($mode in 'profile','record','port') {
    ${function:Invoke-Wrapped} = [scriptblock]::Create([FastAnything.Shim]::Build($source, $mode, 0))
    # A script block cannot be passed to a native port. This forces the original fallback.
    Assert-Equal (Invoke-Wrapped -Name 'x' -Payload { 1 }) 'x//x-label/False/False'
    Assert-Equal (Invoke-Wrapped -Name 'y' -Status ok -Payload { 1 }) 'y/ok/y-label/True/False'
    if ($mode -eq 'record') {
        Assert-Equal (Invoke-Wrapped -Name 'x' -Recurse) 'nested//nested-label/False/False'
    }
}
foreach ($name in 'Read-Optional','Read-Extra','Read-Remaining') {
    $source = (Get-Command $name).ScriptBlock
    [void][FastAnything.Prof]::Add($source, 1)
    $wrapped = [scriptblock]::Create([FastAnything.Shim]::Build($source, 'profile', 1))
    if ($name -eq 'Read-Optional') { Assert-Equal (& $wrapped) $false }
    if ($name -eq 'Read-Extra') { Assert-Equal (& $wrapped 'one' 'two' 'three') 'one/two,three' }
    if ($name -eq 'Read-Remaining') { Assert-Equal (& $wrapped 'four' 'five') 'four,five' }
}
'ok'
"#;
        if shell().is_none() {
            eprintln!("no PowerShell on PATH, skipping");
            return;
        }
        let dir = temp("binding");
        let ctx = Ctx::new(&dir).unwrap();
        let lib = write_support(&ctx).unwrap();
        let script = dir.join("check.ps1");
        fs::write(&script, check).unwrap();
        for exe in ["pwsh", "powershell"] {
            let result = Command::new(exe)
                .args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-File"])
                .arg(&script)
                // Script-level arguments must never leak into advanced functions.
                .arg(&lib)
                .output();
            if matches!(&result, Err(e) if e.kind() == std::io::ErrorKind::NotFound) {
                continue;
            }
            let out = result.unwrap();
            assert!(
                out.status.success() && String::from_utf8_lossy(&out.stdout).contains("ok"),
                "{exe}: {}",
                combined(&out)
            );
        }
        let _ = fs::remove_dir_all(&dir);
    }

    /// The bridge's JSON, and the port wrapper giving its caller what the original's pipeline would.
    #[test]
    fn the_bridge_speaks_json_and_wrappers_keep_the_callers_view() {
        let Some(exe) = shell() else {
            eprintln!("no PowerShell on PATH, skipping");
            return;
        };
        let dir = temp("bridge");
        let ctx = Ctx::new(&dir).unwrap();
        let lib = write_support(&ctx).unwrap();
        let check = r#"
$ErrorActionPreference = 'Stop'
. (Join-Path $args[0] 'types.ps1')
function Check($got, $want) { if ($got -cne $want) { throw "got $got, want $want" } }
$J = [FastAnything.Json]
Check $J::Enc(@(1, 2.5, 2.0, 'a"b', $true, $null, [long]5000000000), $false) '[1,2.5,2.0,"a\"b",true,null,5000000000]'
Check $J::Enc(@([double]::NaN, [double]::PositiveInfinity, -0.0, 1e300, 0.1), $false) '[{"$float":"NaN"},{"$float":"Infinity"},-0.0,1E+300,0.1]'
Check $J::Enc(@{ k = @(1, 2) }, $true) '{"k":[1,2]}'
Check $J::Enc([pscustomobject]@{ x = 1 }, $false) '{"x":1}'
Check $J::Enc((New-Object System.Collections.Generic.List[int]), $false) '[]'
foreach ($bad in @({ $J::Enc((Get-Date), $false) }, { $J::Enc([pscustomobject]@{ x = 1 }, $true) }, { $J::Enc([ordered]@{ a = 1 }, $true) },
        { $J::Enc(@{ 1 = 2 }, $false) }, { $J::Enc([decimal]1.5, $false) }, { $J::Enc({ 1 }, $false) })) {
    $failed = $false
    try { & $bad | Out-Null } catch { $failed = $_.Exception.InnerException -is [FastAnything.Unsupported] }
    if (-not $failed) { throw "should be unsupported: $bad" }
}
$d = $J::Dec('{"ok":[1,5000000000,1.5,"x",null,{"a":[]},{"$float":"-Infinity"},true]}').ok
Check (($d | ForEach-Object { if ($null -eq $_) { 'null' } else { $_.GetType().Name } }) -join ' ') 'Int32 Int64 Double String null Hashtable Double Boolean'
Check $d[6] ([double]::NegativeInfinity)

# a wrapper has the original's parameters: attributes, types, defaults, switches
function Get-It { [CmdletBinding()] param([Parameter(Mandatory)][string[]]$names, [switch]$up, $sep = '+') 1 }
$text = [FastAnything.Shim]::Build(${function:Get-It}, 'port', 0)
if ($text -notmatch '^\[CmdletBinding\(\)\]\s*param\(\[Parameter\(Mandatory\)\]\[string\[\]\]\$names, \[switch\]\$up, \$sep = ''\+''\)') { throw $text }
if ($text -notmatch [regex]::Escape('::Call(0, ($names, $up, $sep))')) { throw $text }
function One($a) { $a }
if ([FastAnything.Shim]::Build(${function:One}, 'profile', 7) -notmatch [regex]::Escape('::F[7]) @PSBoundParameters @args')) { throw 'profile wrapper' }

# what the caller sees: nothing, one value, several values, an array written whole
Check ($J::Enc([FastAnything.Rec]::Shape(@()), $true)) 'null'
Check ($J::Enc([FastAnything.Rec]::Shape(@(5)), $true)) '5'
Check ($J::Enc([FastAnything.Rec]::Shape(@(5, 6)), $true)) '[5,6]'
Check ($J::Enc([FastAnything.Rec]::Shape(@(, @(5))), $true)) '[5]'
'ok'
"#;
        let script = dir.join("check.ps1");
        fs::write(&script, check).unwrap();
        let out = Command::new(exe)
            .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"])
            .arg(&script)
            .arg(&lib)
            .output()
            .unwrap();
        let compiled = fs::read_dir(&lib).unwrap().flatten().any(|e| e.file_name().to_string_lossy().ends_with(".dll"));
        let _ = fs::remove_dir_all(&dir);
        assert!(out.status.success() && String::from_utf8_lossy(&out.stdout).contains("ok"), "{}", combined(&out));
        assert!(compiled, "the compiled bridge is kept next to its source");
    }
}
