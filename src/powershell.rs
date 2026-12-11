//! PowerShell backend: apps run as  pwsh app.ps1  (PowerShell 7+) or  powershell -File app.ps1
//! (Windows PowerShell 5.1). Read with PowerShell's own parser; profiled and recorded through a line
//! put after each function for one run, which swaps in a wrapper with the same parameters; bridged
//! with a small C# class that Add-Type compiles once (see powershell/Bridge.cs).

use crate::backend::{self, Profile, Recording};
use crate::hotspot::{Hotspot, Param};
use crate::native::{self, Flavor, Patches};
use crate::python::DISABLE_ENV;
use crate::state::{Ctx, Port, Verify};
use crate::util::{self, combined, output, tail};
use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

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
            "{} isn't supported; point PowerShell at a script, e.g.  fast-anything scan -- pwsh app.ps1",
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
        _ => bail!("name the script to run, e.g.  fast-anything scan -- pwsh app.ps1"),
    }
}

fn source_files(root: &Path, entry: &str) -> Vec<PathBuf> {
    let start = root.join(entry).parent().map(Path::to_path_buf).unwrap_or_else(|| root.to_path_buf());
    let mut out = Vec::new();
    let mut stack = vec![start];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else { continue };
        for e in entries.flatten() {
            let p = e.path();
            let name = e.file_name().to_string_lossy().to_ascii_lowercase();
            if p.is_dir() {
                if !name.starts_with('.') && !["node_modules", "bin", "obj", "target"].contains(&name.as_str()) {
                    stack.push(p);
                }
            } else if (name.ends_with(".ps1") || name.ends_with(".psm1")) && !name.ends_with(".tests.ps1") {
                out.push(p);
            }
        }
    }
    out.sort();
    out
}

#[derive(Deserialize, Clone)]
struct Func {
    path: PathBuf,
    name: String,
    line: u32,
    end_line: u32,
    params: Vec<Param>,
    blockers: Vec<String>,
    warnings: Vec<String>,
    calls: Vec<String>,
    /// A line after it can swap in a wrapper (a plain function with a name of its own).
    wrappable: bool,
    source: String,
}

impl Func {
    fn wrappable(&self) -> bool {
        self.wrappable && self.name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
    }

    fn why_not(&self) -> &str {
        self.blockers.first().map_or("its name has characters a wrapper can't carry", |b| b.as_str())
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

fn describe(ctx: &Ctx, exe: &str, files: &[PathBuf]) -> Result<Vec<Func>> {
    let script = ctx.fast.join("describe.ps1");
    fs::write(&script, DESCRIBE)?;
    let list = ctx.fast.join("ps-files.txt");
    fs::write(&list, files.iter().map(|f| f.to_string_lossy().into_owned()).collect::<Vec<_>>().join("\n"))?;
    let out = ctx.fast.join("ps-funcs.json");
    let _ = fs::remove_file(&out);
    let run = output(
        Command::new(exe)
            .args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-File"])
            .arg(&script)
            .arg(&list)
            .arg(&out)
            .current_dir(&ctx.root)
            .stdin(Stdio::null()),
        "PowerShell",
    )?;
    ensure!(
        run.status.success() && out.exists(),
        "reading the PowerShell sources failed:\n{}",
        tail(&combined(&run), 20)
    );
    let text = fs::read_to_string(&out)?;
    serde_json::from_str(text.trim_start_matches('\u{feff}')).context("reading the function list")
}

fn rel(ctx: &Ctx, p: &Path) -> String {
    util::forward_slashes(p.strip_prefix(&ctx.root).unwrap_or(p))
}

fn module_of(file: &str) -> String {
    let stem = file.rsplit_once('.').map_or(file, |(stem, _)| stem);
    stem.replace('/', ".")
}

fn hotspot(ctx: &Ctx, f: &Func, calls: u64, own: f64, cum: f64) -> Hotspot {
    let file = rel(ctx, &f.path);
    Hotspot {
        module: Some(module_of(&file)),
        file,
        line: f.line,
        end_line: f.end_line,
        name: f.name.clone(),
        qualname: f.name.clone(),
        kind: "function".into(),
        ncalls: calls,
        tottime: own,
        cumtime: cum,
        portability: if f.blockers.is_empty() { 0.9 } else { 0.0 },
        blockers: f.blockers.clone(),
        warnings: f.warnings.clone(),
        params: f.params.clone(),
        returns: None,
        source: f.source.clone(),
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
        duration.map(|d| Duration::from_secs_f64(d.ceil() + 15.0)),
        Duration::from_secs(10),
    )
}

/// `duration`: end the app after that many seconds (servers that run until closed).
pub fn profile(ctx: &Ctx, exe: &str, args: &[String], duration: Option<f64>) -> Result<Profile> {
    let (_, script, _) = entry(args)?;
    let funcs = describe(ctx, exe, &source_files(&ctx.root, script))?;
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
    for (path, at) in by_file {
        let text = fs::read(path).with_context(|| format!("reading {}", path.display()))?;
        if utf16(&text) {
            notes.push(format!("{} is UTF-16: save it as UTF-8 to have its functions ranked", rel(ctx, path)));
            continue;
        }
        patches.write_bytes(path, &insert_after(&text, at))?;
    }
    let run = run_app(ctx, exe, args, "profile", &[("FAST_ANYTHING_OUT", &out)], duration);
    patches.restore()?;
    let (run, killed) = run?;
    ensure!(!killed, "the app was still running 15s after --duration");
    ensure!(run.status.success(), "the app failed ({}):\n{}", run.status, tail(&combined(&run), 30));
    let result: Value = serde_json::from_str(&fs::read_to_string(&out).context("the profiler wrote nothing")?)?;
    let wall = result["wall"].as_f64().unwrap_or(0.0);
    let stats = result["stats"].as_object().cloned().unwrap_or_default();
    let stat = |i: usize| stats.get(&i.to_string()).and_then(Value::as_array).cloned();
    let mut functions = Vec::new();
    for (i, f) in funcs.iter().enumerate() {
        let helper =
            funcs.iter().enumerate().any(|(j, g)| stat(j).is_some() && g.path == f.path && g.calls.contains(&f.name));
        match stat(i) {
            Some(s) => functions.push(hotspot(
                ctx,
                f,
                s[0].as_u64().unwrap_or(0),
                s[1].as_f64().unwrap_or(0.0),
                s[2].as_f64().unwrap_or(0.0),
            )),
            None if helper => functions.push(hotspot(ctx, f, 0, 0.0, 0.0)),
            None => {}
        }
    }
    Ok(Profile { wall, base: ".".into(), functions, notes, output: combined(&run) })
}

/// The function as the file has it now (lines move when another port is switched on).
fn find(ctx: &Ctx, exe: &str, file: &Path, name: &str, line: u32) -> Result<Func> {
    describe(ctx, exe, &[file.to_path_buf()])?
        .into_iter()
        .filter(|f| f.name.eq_ignore_ascii_case(name))
        .min_by_key(|f| (i64::from(f.line) - i64::from(line)).abs())
        .with_context(|| format!("{name} isn't in {} any more: scan again", file.display()))
}

pub fn record(ctx: &Ctx, exe: &str, args: &[String], hs: &Hotspot, out: &Path, limit: usize) -> Result<Recording> {
    let file = ctx.root.join(&hs.file);
    let f = find(ctx, exe, &file, &hs.name, hs.line)?;
    ensure!(f.wrappable(), "{} can't be recorded: {}", hs.name, f.why_not());
    let text = fs::read(&file).with_context(|| format!("reading {}", file.display()))?;
    ensure!(!utf16(&text), "{} is UTF-16: save it as UTF-8", hs.file);
    let meta = out.with_extension("meta.json");
    let _ = fs::remove_file(&meta);
    let limit_text = PathBuf::from(limit.to_string());
    let mut patches = Patches::new(ctx)?;
    patches.write_bytes(&file, &insert_after(&text, vec![(f.end_line, wrap_line(&f.name, 0))]))?;
    let run = run_app(
        ctx,
        exe,
        args,
        "record",
        &[
            ("FAST_ANYTHING_RECORD_OUT", out),
            ("FAST_ANYTHING_RECORD_META", &meta),
            ("FAST_ANYTHING_RECORD_LIMIT", &limit_text),
        ],
        None,
    );
    patches.restore()?;
    let (run, _) = run?;
    ensure!(run.status.success(), "the app failed while recording ({}):\n{}", run.status, tail(&combined(&run), 30));
    serde_json::from_str(&fs::read_to_string(&meta).context("the recorder wrote nothing")?)
        .context("reading the recording summary")
}

// ------------------------------------------------------------------ the crate

/// Rust type for a PowerShell type constraint.
pub fn rust_type(t: &str) -> Option<String> {
    let t = t.trim().to_ascii_lowercase();
    let t = t.strip_prefix("system.").unwrap_or(&t);
    if let Some(item) = t.strip_suffix("[]") {
        return Some(format!("Vec<{}>", rust_type(item)?));
    }
    Some(match t {
        "int" | "int32" | "long" | "int64" | "int16" | "short" | "byte" | "sbyte" | "uint16" | "ushort" | "uint32"
        | "uint" => "i64".into(),
        "double" | "float" | "single" => "f64".into(),
        "string" | "char" => "String".into(),
        "bool" | "boolean" | "switch" | "switchparameter" => "bool".into(),
        _ => return None,
    })
}

/// A PowerShell default value as JSON, if it's a simple literal.
pub fn default_json(value: &str) -> Option<String> {
    let v = value.trim();
    let lower = v.to_ascii_lowercase();
    Some(match lower.as_str() {
        "$null" => "null".into(),
        "$true" => "true".into(),
        "$false" => "false".into(),
        "@()" => "[]".into(),
        "@{}" => "{}".into(),
        _ if v.parse::<i64>().is_ok() || v.parse::<f64>().is_ok_and(f64::is_finite) => v.into(),
        _ if v.len() >= 2 && v.starts_with('\'') && v.ends_with('\'') && !v[1..v.len() - 1].contains('\'') => {
            serde_json::to_string(&v[1..v.len() - 1]).ok()?
        }
        _ if v.len() >= 2 && v.starts_with('"') && v.ends_with('"') && !v[1..v.len() - 1].contains(['"', '$', '`']) => {
            serde_json::to_string(&v[1..v.len() - 1]).ok()?
        }
        _ => return None,
    })
}

pub const FLAVOR: Flavor = Flavor {
    lang: backend::Lang::PowerShell,
    fence: "powershell",
    rust_type,
    default_json,
    rules: &[
        "What a PowerShell function gives its caller is everything it wrote to the pipeline: nothing is `null`, one value is that value, several are an array. Return `crate::ps::Output(vec)` to get exactly that from a `Vec`; an array written whole (`, $array`) is one value.",
        "PowerShell strings are UTF-16: `.Length`, `$s[$i]` and `.Substring` count code units (`encode_utf16()`), not bytes or characters. `-eq`, `-lt`, `-like`, `-match` and `-replace` ignore case, `-ceq` and the other `-c` forms don't.",
        "Whole numbers are 32-bit `int` and turn into `long`, then `double`, when they overflow; `/` gives a double unless the division is exact, `[int]` rounds half to even. Arrays index from 0, `$a[-1]` is the last item, and an index out of range gives `null` instead of failing.",
        "Hashtables arrive as JSON objects (keys in no particular order) and a returned object becomes a hashtable. `[switch]` parameters arrive as booleans.",
        "Untyped parameters arrive as `serde_json::Value`: pick concrete types from the recorded calls.",
    ],
    floats: Some(native::FLOATS),
};

/// The ps module ports use: generated next to the shared glue.
const PS_GLUE: &str = r#"
// ------------------------------------------------------------------ PowerShell

/// Types for PowerShell values.
#[allow(dead_code)]
pub mod ps {
    use serde::ser::{Serialize, Serializer};

    /// What a function wrote to the pipeline, as its caller sees it: nothing is null, one value is
    /// that value, several are an array.
    #[derive(Debug, Clone, PartialEq, Default)]
    pub struct Output<T>(pub Vec<T>);

    impl<T: Serialize> Serialize for Output<T> {
        fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
            match self.0.as_slice() {
                [] => s.serialize_unit(),
                [one] => one.serialize(s),
                many => s.collect_seq(many),
            }
        }
    }
}
"#;

pub fn scaffold(ctx: &Ctx, hs: &Hotspot, helpers: &[Hotspot], port: &Port) -> Result<String> {
    let task = native::scaffold(ctx, hs, helpers, port, &FLAVOR)?;
    let lib = ctx.crate_dir(port).join("src/lib.rs");
    let glue = fs::read_to_string(&lib).with_context(|| format!("reading {}", lib.display()))?;
    fs::write(&lib, glue + PS_GLUE)?;
    Ok(task)
}

pub fn verify(ctx: &Ctx, port: &Port) -> Result<Verify> {
    native::verify(ctx, port, false)
}

// ------------------------------------------------------------------ the shim

/// The block that goes right after the function: from then on its name means the port. The loader
/// hands the function back unchanged when the port isn't there (another machine, no .fast/lib).
pub fn shim(port: &Port, loader_rel: &str, lib: &str) -> String {
    let f = &port.func;
    [
        "# Uses the verified Rust port. $env:FAST_ANYTHING_DISABLE = 1 runs the PowerShell above instead.".to_string(),
        format!("# Undo with:  fast-anything disable {}", port.id),
        format!(
            "if (-not $env:FAST_ANYTHING_DISABLE) {{ try {{ ${{function:{f}}} = & (Join-Path $PSScriptRoot '{loader_rel}') ${{function:{f}}} '{lib}' }} catch {{ }} }}"
        ),
    ]
    .join("\n")
}

pub fn enable(ctx: &Ctx, port: &Port) -> Result<()> {
    let exe = ctx.runtime()?;
    let file = ctx.root.join(&port.file);
    let text = fs::read_to_string(&file)
        .with_context(|| format!("reading {} (it has to be UTF-8 to switch a port on)", port.file))?;
    let f = find(ctx, exe, &file, &port.func, port.line)?;
    ensure!(f.wrappable(), "{} can't be switched on: {}", port.func, f.why_not());
    let lib_dir = write_support(ctx)?;
    let from = file.parent().context("file has no folder")?;
    let (_, lib) = port.lang.artifact(&port.ext);
    let loader = util::forward_slashes(&util::relative(from, &lib_dir.join("fast_anything.ps1")));
    ensure!(!loader.contains('\''), "the path to .fast/lib has a ' in it");
    let block = shim(port, &loader, &lib);
    let end_line = f.end_line;
    let patched = backend::insert_marked(&text, "#", &port.id, &block, |t| after_line(t.as_bytes(), end_line));
    fs::write(&file, patched).with_context(|| format!("writing {}", port.file))
}

pub fn disable(ctx: &Ctx, port: &Port) -> Result<()> {
    let file = ctx.root.join(&port.file);
    let text = fs::read_to_string(&file).with_context(|| format!("reading {}", port.file))?;
    fs::write(&file, backend::strip_marked(&text, "#", &port.id)).with_context(|| format!("writing {}", port.file))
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
    fn types_and_defaults() {
        assert_eq!(rust_type("int").as_deref(), Some("i64"));
        assert_eq!(rust_type("String[]").as_deref(), Some("Vec<String>"));
        assert_eq!(rust_type("System.Double").as_deref(), Some("f64"));
        assert_eq!(rust_type("switch").as_deref(), Some("bool"));
        assert_eq!(rust_type("hashtable"), None);
        assert_eq!(default_json("$null").as_deref(), Some("null"));
        assert_eq!(default_json("$True").as_deref(), Some("true"));
        assert_eq!(default_json("2").as_deref(), Some("2"));
        assert_eq!(default_json("'a b'").as_deref(), Some("\"a b\""));
        assert_eq!(default_json("\"plain\"").as_deref(), Some("\"plain\""));
        assert_eq!(default_json("\"$x\""), None, "an expandable string isn't a literal");
        assert_eq!(default_json("@()").as_deref(), Some("[]"));
        assert_eq!(default_json("(Get-Date)"), None);
        assert_eq!(module_of("lib/text.utils.ps1"), "lib.text.utils");
    }

    fn port() -> Port {
        Port {
            id: "fuzzy.Find-Duplicates".into(),
            file: "fuzzy.ps1".into(),
            module: "fuzzy".into(),
            func: "Find-Duplicates".into(),
            ext: "fa_fuzzy_find_duplicates".into(),
            crate_dir: ".fast/ports/fuzzy.Find-Duplicates".into(),
            recorded: 1,
            calls_seen: 1,
            verify: None,
            enabled: false,
            lang: backend::Lang::PowerShell,
            owner: None,
            line: 1,
            sources: vec![],
        }
    }

    #[test]
    fn the_block_goes_right_after_the_function_and_comes_out_byte_for_byte() {
        let block = shim(&port(), ".fast/lib/fast_anything.ps1", "libfa.so");
        assert!(
            block.contains("${function:Find-Duplicates} = & (Join-Path $PSScriptRoot '.fast/lib/fast_anything.ps1')")
        );
        assert!(block.contains("FAST_ANYTHING_DISABLE") && block.contains("'libfa.so'"), "{block}");
        for original in ["function Find-Duplicates {\r\n}\r\nFind-Duplicates\r\n", "function Find-Duplicates {\n}\n"] {
            let on =
                backend::insert_marked(original, "#", "fuzzy.Find-Duplicates", &block, |t| after_line(t.as_bytes(), 2));
            if original.contains("\r\n") {
                assert!(on.find("# >>>").unwrap() < on.rfind("Find-Duplicates\r\n").unwrap(), "before the call: {on}");
                assert!(!on.replace("\r\n", "").contains('\n'), "CRLF throughout");
            }
            assert_eq!(backend::strip_marked(&on, "#", "fuzzy.Find-Duplicates"), original);
        }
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
        let ctx = Ctx::open(&dir).unwrap();
        let funcs = describe(&ctx, exe, &[dir.join("app.ps1")]);
        let _ = fs::remove_dir_all(&dir);
        let funcs = funcs.unwrap();
        let get = |name: &str| funcs.iter().find(|f| f.name == name).unwrap_or_else(|| panic!("{name} missing"));
        let pure = get("Add-Pure");
        assert!(pure.blockers.is_empty(), "{:?}", pure.blockers);
        assert_eq!((pure.line, pure.end_line), (2, 5));
        assert_eq!(pure.params[0].annotation.as_deref(), Some("int"));
        assert_eq!(pure.params[1].default.as_deref(), Some("2"));
        assert!(pure.source.starts_with("function Add-Pure") && pure.wrappable());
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

    /// A whole run through the launcher: the profile, then recorded calls with their edge cases.
    #[test]
    fn profiles_and_records_an_app() {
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
        let ctx = Ctx::open(&dir).unwrap();
        let command = args("-NoProfile app.ps1 -Rounds 2");
        let run = || -> Result<(Profile, Recording, String, Recording, String)> {
            let p = profile(&ctx, exe, &command, None)?;
            let primes = p.functions.iter().find(|f| f.name == "Get-Primes").context("Get-Primes wasn't ranked")?;
            let out = dir.join("primes.jsonl");
            let rec = record(&ctx, exe, &command, primes, &out, 500)?;
            let primes_text = fs::read_to_string(&out)?;
            let join = p.functions.iter().find(|f| f.name == "Join-Words").context("Join-Words wasn't ranked")?;
            let out = dir.join("join.jsonl");
            let rec2 = record(&ctx, exe, &command, join, &out, 500)?;
            Ok((p, rec, primes_text, rec2, fs::read_to_string(&out)?))
        };
        let result = run();
        let after = fs::read_to_string(dir.join("app.ps1")).unwrap();
        let _ = fs::remove_dir_all(&dir);
        let (p, rec, primes, rec2, join) = result.unwrap();
        assert_eq!(after, app, "the script is back as it was");
        assert!(p.output.contains("74 A-Bc!"), "the app ran with its own arguments: {}", p.output);
        let primes_fn = p.functions.iter().find(|f| f.name == "Get-Primes").unwrap();
        assert_eq!(primes_fn.ncalls, 12);
        assert!(primes_fn.cumtime > 0.0 && p.wall >= primes_fn.cumtime, "{} {}", p.wall, primes_fn.cumtime);
        assert_eq!(primes_fn.module.as_deref(), Some("app"));

        // nothing written is null, one value is that value, several are an array
        assert_eq!((rec.calls, rec.kept, rec.skipped), (12, 12, 0));
        let cases: Vec<Value> = primes.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
        let result_of =
            |n: i64| cases.iter().find(|c| c["args"] == serde_json::json!([n])).map(|c| c["result"].clone());
        assert_eq!(result_of(0), Some(Value::Null));
        assert_eq!(result_of(3), Some(serde_json::json!([2, 3])));
        assert_eq!(result_of(1), Some(Value::Null), "an edge case the original answered");
        assert!(cases.iter().any(|c| c["derived"] == "edge"), "{primes}");

        // every parameter is passed, defaults and switches included; a failing call is kept as one
        assert_eq!(rec2.calls, 3);
        let cases: Vec<Value> = join.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
        assert_eq!(cases[0], serde_json::json!({"args": [["a", "b"], true, "-"], "result": "A-B"}));
        assert_eq!(cases[1], serde_json::json!({"args": [["c"], false, "-"], "result": "c"}));
        assert_eq!(cases[2]["args"], serde_json::json!([[], false, "-"]));
        assert!(cases[2]["raises"].is_string(), "{}", cases[2]);
        assert!(
            cases.iter().any(|c| c["derived"] == "edge" && c["args"][0][0].as_str().is_some_and(|s| !s.is_ascii()))
        );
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
        let ctx = Ctx::open(&dir).unwrap();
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
        let ctx = Ctx::open(&dir).unwrap();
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
        let ctx = Ctx::open(&dir).unwrap();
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
        assert!(runs[0].1.as_ref().unwrap().output.contains("done 20"), "{}", runs[0].1.as_ref().unwrap().output);
        let (name, run) = &runs[3];
        let error = format!("{:#}", run.as_ref().err().unwrap_or_else(|| panic!("{name} should have failed")));
        assert!(error.contains("exit code: 3") || error.contains("exit status: 3"), "{name}: {error}");
    }

    /// The bridge's JSON, and the port wrapper giving its caller what the original's pipeline would.
    #[test]
    fn the_bridge_speaks_json_and_wrappers_keep_the_callers_view() {
        let Some(exe) = shell() else {
            eprintln!("no PowerShell on PATH, skipping");
            return;
        };
        let dir = temp("bridge");
        let ctx = Ctx::open(&dir).unwrap();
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
if ($text -notmatch [regex]::Escape('::F[0]) @PSBoundParameters }')) { throw $text }
function One($a) { $a }
if ([FastAnything.Shim]::Build(${function:One}, 'profile', 7) -notmatch [regex]::Escape('::F[7]) @PSBoundParameters @args')) { throw 'profile wrapper' }
if ([FastAnything.Shim]::Build(${function:One}, 'record', 7) -notmatch [regex]::Escape('::F) @PSBoundParameters @args')) { throw 'record wrapper' }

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

    #[test]
    fn optional_validated_parameters_stay_unbound_when_omitted() {
        let Some(exe) = shell() else {
            eprintln!("no PowerShell on PATH, skipping");
            return;
        };
        let dir = temp("validate-unbound");
        let app = r#"
$ErrorActionPreference = 'Stop'
function New-CheckResult {
    param(
        [Parameter(Mandatory)][string]$Name,
        [Parameter(Mandatory)][bool]$Ok,
        [string]$Detail = '',
        [double]$Seconds = 0,
        [ValidateSet('ok', 'fail', 'n/a')][string]$Status,
        [ValidateNotNullOrEmpty()][string]$Tag,
        [ValidateRange(1, 10)][int]$Retries,
        [string]$Summary = ($Name + ':' + $Ok)
    )
    if (-not $Status) { $Status = if ($Ok) { 'ok' } else { 'fail' } }
    "$Name|$Status|$Summary"
}
function Invoke-Nested([int]$Depth, [ValidateSet('a', 'b')][string]$Kind) {
    if ($Depth -gt 0) {
        $inner = Invoke-Nested ($Depth - 1)
        return "$Depth-$inner-$Kind"
    }
    "0-$Kind"
}
$r1 = New-CheckResult -Name 'alpha' -Ok $true
$r2 = New-CheckResult -Name 'beta' -Ok $false -Status 'n/a' -Tag 't1' -Retries 3
$n = Invoke-Nested 1
"results:$r1;$r2;$n"
"#;
        fs::write(dir.join("app.ps1"), app).unwrap();
        let ctx = Ctx::open(&dir).unwrap();
        let command = args("-NoProfile app.ps1 leaked-script-arg");
        let p = profile(&ctx, exe, &command, None).unwrap();
        assert!(
            p.output.contains("results:alpha|ok|alpha:True;beta|n/a|beta:False;1-0--"),
            "profile output mismatch:\n{}",
            p.output
        );

        let check_fn = p.functions.iter().find(|f| f.name == "New-CheckResult").unwrap();
        let rec_out = dir.join("check.jsonl");
        let rec = record(&ctx, exe, &command, check_fn, &rec_out, 500).unwrap();
        assert_eq!(rec.calls, 2);

        let nested_fn = p.functions.iter().find(|f| f.name == "Invoke-Nested").unwrap();
        let nested_out = dir.join("nested.jsonl");
        let rec_nested = record(&ctx, exe, &command, nested_fn, &nested_out, 500).unwrap();
        assert_eq!(rec_nested.calls, 1);

        // Direct Shim::Build checks for port fallback, $PSBoundParameters preservation, and @args forwarding.
        let lib = write_support(&ctx).unwrap();
        let port_check = r#"
$ErrorActionPreference = 'Stop'
. (Join-Path $args[0] 'types.ps1')
function Format-When {
    param(
        [Parameter(Mandatory)]$When,
        [ValidateSet('short', 'long')][string]$Style
    )
    "$($When.Year)|$($PSBoundParameters.ContainsKey('Style'))"
}
function Pass-Extra($First) { "$First|$($args -join ',')" }
[FastAnything.Port]::F.Add(${function:Format-When}) | Out-Null
$slot = [FastAnything.Port]::F.Count - 1
$wrapped = [scriptblock]::Create([FastAnything.Shim]::Build(${function:Format-When}, 'port', $slot))
$out = & $wrapped -When ([datetime]::new(2026, 1, 2))
if ($out -cne '2026|False') { throw "got $out" }

[FastAnything.Prof]::Add(${function:Pass-Extra}, 99) | Out-Null
$extraWrap = [scriptblock]::Create([FastAnything.Shim]::Build(${function:Pass-Extra}, 'profile', 99))
$extraOut = & $extraWrap 'a' 'b' 'c'
if ($extraOut -cne 'a|b,c') { throw "extra got $extraOut" }
'port-fallback-ok'
"#;
        let port_script = dir.join("port_check.ps1");
        fs::write(&port_script, port_check).unwrap();
        let port_out = Command::new(exe)
            .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"])
            .arg(&port_script)
            .arg(&lib)
            .output()
            .unwrap();
        let _ = fs::remove_dir_all(&dir);
        assert!(
            port_out.status.success() && String::from_utf8_lossy(&port_out.stdout).contains("port-fallback-ok"),
            "{}",
            combined(&port_out)
        );
    }
}
