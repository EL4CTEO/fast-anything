//! C# / .NET backend: apps run as  dotnet run  (an SDK-style project). fast-anything builds the
//! project once and runs the built app itself, profiled with the runtime's own EventPipe sampler
//! (no tools to install), reads the sources with Roslyn, and calls the port through the C bridge
//! with NativeLibrary. A small helper (src/csharp/Program.cs) is built once per machine.

use crate::backend::{self, Profile, Recording};
use crate::called::Called;
use crate::hotspot::{Hotspot, Param, credit};
use crate::native::{self, Flavor, Patches};
use crate::python::DISABLE_ENV;
use crate::state::{Ctx, Port, Verify};
use crate::util::{self, combined, output, tail};
use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const TOOLS_PROJECT: &str = include_str!("csharp/Tools.csproj");
const TOOLS_PROGRAM: &str = include_str!("csharp/Program.cs");
const REC: &str = include_str!("csharp/Rec.cs");
const BRIDGE: &str = include_str!("csharp/Bridge.cs");
const JSON: &str = include_str!("csharp/Json.cs");

pub fn is_csharp(program: &str) -> bool {
    util::program_stem(program) == "dotnet"
}

pub fn resolve(program: &str, root: &Path) -> Result<String> {
    let out = output(Command::new(program).arg("--version").current_dir(root).stdin(Stdio::null()), "dotnet")?;
    ensure!(out.status.success(), "dotnet didn't run: install the .NET SDK (8 or newer) from https://dot.net");
    let text = String::from_utf8_lossy(&out.stdout);
    let major: u32 = text.trim().split('.').next().and_then(|v| v.parse().ok()).unwrap_or(0);
    ensure!(major >= 8, "the .NET SDK 8 or newer is needed (found {})", text.trim());
    Ok(program.to_string())
}

/// dotnet run [build options] [-- app args]
#[derive(Debug, Default, PartialEq)]
struct DotnetRun {
    project: Option<String>,
    build: Vec<String>,
    args: Vec<String>,
}

impl DotnetRun {
    fn parse(args: &[String]) -> Result<DotnetRun> {
        let usage = "run the app as a project:  fast scan -- dotnet run -c Release  (or --project path/App.csproj)";
        ensure!(
            args.first().map(String::as_str) != Some("test"),
            "dotnet test runs your code in a separate testhost process, which isn't profiled. Scan the app itself, or a \
             small console project that calls the code under test with real input:\n  fast scan -- dotnet run -c Release --project path/App.csproj"
        );
        ensure!(args.first().map(String::as_str) == Some("run"), "{usage}");
        let mut run = DotnetRun::default();
        let mut i = 1;
        while i < args.len() {
            let a = args[i].as_str();
            match a {
                "--" => {
                    run.args.extend(args[i + 1..].iter().cloned());
                    break;
                }
                "--project" => {
                    run.project = Some(args.get(i + 1).context("--project needs a path")?.clone());
                    i += 1;
                }
                "-c" | "--configuration" | "-f" | "--framework" | "-r" | "--runtime" | "-a" | "--arch" => {
                    run.build.push(a.to_string());
                    run.build.push(args.get(i + 1).with_context(|| format!("{a} needs a value"))?.clone());
                    i += 1;
                }
                "-v" | "--verbosity" | "--launch-profile" => i += 1,
                "--no-build" | "--no-restore" | "--no-launch-profile" => {}
                _ if a.starts_with("-p:") || a.starts_with("--property:") || a.starts_with("/p:") => {
                    run.build.push(a.to_string())
                }
                _ if a.ends_with(".cs") && run.project.is_none() && run.args.is_empty() => {
                    bail!("file-based apps (dotnet run {a}) aren't supported yet: give the code a .csproj.\n{usage}")
                }
                _ => run.args.push(a.to_string()),
            }
            i += 1;
        }
        Ok(run)
    }

    /// The project file.
    fn csproj(&self, root: &Path) -> Result<PathBuf> {
        let base = self.project.as_deref().map(|p| root.join(p)).unwrap_or_else(|| root.to_path_buf());
        if base.is_file() {
            return Ok(base);
        }
        let found: Vec<PathBuf> = fs::read_dir(&base)
            .with_context(|| format!("reading {}", base.display()))?
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|x| x == "csproj"))
            .collect();
        match found.as_slice() {
            [one] => Ok(one.clone()),
            [] => bail!("no .csproj in {} (pass --project path/App.csproj)", base.display()),
            _ => bail!("several .csproj files in {}: pass --project path/App.csproj", base.display()),
        }
    }
}

/// Build the app and return the assembly  dotnet  runs.
fn build(ctx: &Ctx, dotnet: &str, run: &DotnetRun) -> Result<PathBuf> {
    let proj = run.csproj(&ctx.root)?;
    let dotnet_cmd = |verb: &str, extra: &[&str]| {
        let mut cmd = Command::new(dotnet);
        cmd.arg(verb)
            .arg(&proj)
            .args(&run.build)
            .args(["-nologo", "-v", "q"])
            .args(extra)
            .current_dir(&ctx.root)
            .env("DOTNET_CLI_UI_LANGUAGE", "en")
            .stdin(Stdio::null());
        output(&mut cmd, "dotnet")
    };
    let built = dotnet_cmd("build", &[])?;
    ensure!(built.status.success(), "dotnet build failed:\n{}", tail(&combined(&built), 30));
    // -getProperty only evaluates the project; it doesn't build
    let out = dotnet_cmd("build", &["-getProperty:TargetPath"])?;
    ensure!(out.status.success(), "dotnet build failed:\n{}", tail(&combined(&out), 30));
    let text = String::from_utf8_lossy(&out.stdout);
    let target = text.lines().map(str::trim).rfind(|l| !l.is_empty()).context("dotnet build printed no TargetPath")?;
    let target = PathBuf::from(target);
    ensure!(target.exists(), "dotnet build said it built {}, but it isn't there", target.display());
    Ok(target)
}

/// The app's own launcher next to its assembly (App.exe, or App on Linux and macOS), as  dotnet run  starts it.
/// It carries the app's manifest: WinUI 3 and other Windows App SDK apps crash with 0xc000027b without it.
fn apphost(dll: &Path) -> Option<PathBuf> {
    let host = dll.with_extension(std::env::consts::EXE_EXTENSION);
    (host != dll && host.is_file()).then_some(host)
}

/// How to start the built app: its launcher if it has one, else  dotnet App.dll.
fn app_argv(dotnet: &str, dll: &Path, args: &[String]) -> (String, Vec<String>) {
    let (program, mut argv) = match apphost(dll) {
        Some(host) => (host.to_string_lossy().into_owned(), vec![]),
        None => (dotnet.to_string(), vec![dll.to_string_lossy().into_owned()]),
    };
    argv.extend(args.iter().cloned());
    (program, argv)
}

fn app_command(dotnet: &str, dll: &Path, args: &[String]) -> Command {
    let (program, argv) = app_argv(dotnet, dll, args);
    let mut cmd = Command::new(program);
    cmd.args(argv);
    // the launcher looks for the runtime here first, so it runs on the same .NET as  dotnet
    let dir = Path::new(dotnet).parent().filter(|d| Path::new(dotnet).is_absolute() && d.is_dir());
    if let (Some(dir), None) = (dir, std::env::var_os("DOTNET_ROOT")) {
        cmd.env("DOTNET_ROOT", dir);
    }
    cmd
}

pub fn bench_command(ctx: &Ctx, dotnet: &str) -> Result<(String, Vec<String>)> {
    let run = DotnetRun::parse(&ctx.state.command[1..])?;
    let dll = build(ctx, dotnet, &run)?;
    Ok(app_argv(dotnet, &dll, &run.args))
}

// ------------------------------------------------------------------ the helper (Roslyn + TraceEvent)

fn cache_dir() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA")
        .or_else(|| std::env::var_os("XDG_CACHE_HOME"))
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")))
        .unwrap_or_else(std::env::temp_dir);
    base.join("fast-anything")
}

/// The helper, built on first use (it needs NuGet once, for Roslyn and TraceEvent).
fn tools(dotnet: &str) -> Result<PathBuf> {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (TOOLS_PROJECT, TOOLS_PROGRAM).hash(&mut h);
    let dir = cache_dir().join(format!("cs-tools-{:016x}", h.finish()));
    let dll = dir.join("out").join("FastAnythingTools.dll");
    if dll.exists() {
        return Ok(dll);
    }
    fs::create_dir_all(&dir)?;
    fs::write(dir.join("Tools.csproj"), TOOLS_PROJECT)?;
    fs::write(dir.join("Program.cs"), TOOLS_PROGRAM)?;
    crate::ui::line("  building the C# helper (once per machine)…");
    let out = output(
        Command::new(dotnet)
            .args(["build", "-c", "Release", "-nologo", "-v", "q", "-o", "out"])
            .current_dir(&dir)
            .stdin(Stdio::null()),
        "dotnet",
    )?;
    ensure!(out.status.success(), "building the C# helper failed:\n{}", tail(&combined(&out), 30));
    Ok(dll)
}

fn helper(ctx: &Ctx, dotnet: &str, mode: &str, input: &Path, out: &Path) -> Result<()> {
    let run = output(
        Command::new(dotnet)
            .arg(tools(dotnet)?)
            .arg(mode)
            .arg(input)
            .arg(out)
            .current_dir(&ctx.root)
            .stdin(Stdio::null()),
        "dotnet",
    )?;
    ensure!(run.status.success(), "the C# helper failed ({mode}):\n{}", tail(&combined(&run), 20));
    Ok(())
}

// ------------------------------------------------------------------ scan

fn source_files(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(entries) = fs::read_dir(&d) else { continue };
        for e in entries.flatten() {
            let p = e.path();
            let name = e.file_name().to_string_lossy().into_owned();
            if p.is_dir() {
                if !name.starts_with('.') && !["bin", "obj", "node_modules", "target"].contains(&name.as_str()) {
                    stack.push(p);
                }
            } else if name.ends_with(".cs") && !name.starts_with("FastAnything") {
                out.push(p);
            }
        }
    }
    out.sort();
    out
}

#[derive(Deserialize, Clone)]
struct Method {
    class: String,
    owner: String,
    name: String,
    path: PathBuf,
    line: u32,
    end_line: u32,
    params: Vec<Param>,
    returns: String,
    blockers: Vec<String>,
    warnings: Vec<String>,
    calls: Vec<String>,
    source: String,
}

#[derive(Deserialize)]
struct Stack {
    thread: i64,
    frames: Vec<String>,
    count: u64,
}

/// The project file and those of the projects it is built with, also through each other. In a real program
/// most of the code is in them. One outside `root` is left out, like a path only MSBuild can work out.
fn with_references(csproj: &Path, root: &Path) -> Vec<PathBuf> {
    let real = |p: &Path| p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
    let root = real(root);
    let mut found = vec![csproj.to_path_buf()];
    let mut seen = HashSet::from([real(csproj)]);
    let mut next = 0;
    while let Some(file) = found.get(next).cloned() {
        next += 1;
        let text = fs::read_to_string(&file).unwrap_or_default();
        for item in text.split("<ProjectReference").skip(1) {
            let tag = item.split('>').next().unwrap_or_default();
            let Some(value) = tag.split_once("Include").and_then(|(_, rest)| rest.trim_start().strip_prefix('='))
            else {
                continue;
            };
            let value = value.trim_start();
            let Some(quote) = value.chars().next().filter(|q| matches!(q, '"' | '\'')) else { continue };
            for path in value[1..].split(quote).next().unwrap_or_default().split(';') {
                let path = file.parent().unwrap_or(&root).join(path.trim().replace('\\', "/"));
                let known = real(&path);
                if path.is_file() && known.starts_with(&root) && seen.insert(known) {
                    found.push(path);
                }
            }
        }
    }
    found
}

fn describe(ctx: &Ctx, dotnet: &str, projects: &[PathBuf]) -> Result<Vec<Method>> {
    let list = ctx.fast.join("cs-files.txt");
    // A project in a folder above another one sees the same files.
    let files: std::collections::BTreeSet<PathBuf> =
        projects.iter().flat_map(|p| source_files(p.parent().unwrap_or(&ctx.root))).map(|p| tidy(&p)).collect();
    ensure!(!files.is_empty(), "no .cs files in {}", ctx.root.display());
    fs::write(&list, files.iter().map(|f| f.to_string_lossy().into_owned()).collect::<Vec<_>>().join("\n"))?;
    let out = ctx.fast.join("cs-methods.json");
    helper(ctx, dotnet, "describe", &list, &out)?;
    serde_json::from_str(&fs::read_to_string(&out)?).context("reading the method list")
}

/// The path without `.` and `..` parts, which references between projects are full of.
fn tidy(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir if matches!(out.components().next_back(), Some(Component::Normal(_))) => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}

/// A frame without what the runtime adds for generics: "Ns.Map`2[System.__Canon,int32].Add(!0)" is
/// "Ns.Map.Add(!0)" in the source.
fn without_generics(frame: &str) -> String {
    let (head, rest) = frame.split_at(frame.find('(').unwrap_or(frame.len()));
    let mut out = String::with_capacity(frame.len());
    let mut depth = 0usize;
    let mut chars = head.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '[' => depth += 1,
            ']' => depth = depth.saturating_sub(1),
            '`' => while chars.next_if(char::is_ascii_digit).is_some() {},
            _ if depth == 0 => out.push(c),
            _ => {}
        }
    }
    out + rest
}

/// "Ns.Outer+Inner.Method(int32,class System.String)" -> ("Ns.Outer+Inner", "Method"). Code the compiler writes
/// for a method counts as that method: its async or iterator state machine ("Ns.App+<RunAsync>d__3.MoveNext()"),
/// its lambdas ("Ns.App+<>c.<Main>b__0_0()") and its local functions ("Ns.App.<Main>g__Step|0_0()").
fn split_frame(frame: &str) -> Option<(&str, &str)> {
    let head = frame.split('(').next()?;
    // "Ns.C..ctor" and "Ns.C..cctor" are the constructor and the static one of "Ns.C".
    let (class, name) = match head.rfind("..") {
        Some(at) => (&head[..at], &head[at + 1..]),
        None => head.rsplit_once('.')?,
    };
    // "<Method>..." -> "Method"
    fn generated(s: &str) -> Option<&str> {
        s.strip_prefix('<')?.split_once('>').map(|(m, _)| m)
    }
    // a class the compiler nested in the method's class: "Ns.App+<>c" -> "Ns.App"
    let owner = match class.rsplit_once('+') {
        Some((o, nested)) if nested.starts_with('<') => Some((o, nested)),
        _ => None,
    };
    if let Some(m) = generated(name).filter(|m| !m.is_empty()) {
        return Some((owner.map_or(class, |(o, _)| o), m));
    }
    if let Some((o, nested)) = owner
        && let Some(m) = generated(nested).filter(|m| !m.is_empty())
    {
        return Some((o, m));
    }
    Some((class, name))
}

/// The parameter types a frame lists: "Ns.C.M(int32,class System.Collections.Generic.List`1<int32>)" ->
/// ["int32", "class System.Collections.Generic.List`1<int32>"].
fn frame_params(frame: &str) -> Vec<&str> {
    let list = frame.find('(').and_then(|open| frame.get(open + 1..frame.rfind(')')?)).unwrap_or_default();
    if list.trim().is_empty() {
        return Vec::new();
    }
    let (mut depth, mut start, mut out) = (0i32, 0, Vec::new());
    for (i, c) in list.char_indices() {
        match c {
            '<' | '[' | '(' => depth += 1,
            '>' | ']' | ')' => depth -= 1,
            ',' if depth == 0 => {
                out.push(list[start..i].trim());
                start = i + 1;
            }
            _ => {}
        }
    }
    out.push(list[start..].trim());
    out
}

/// A parameter type as C# source writes it, or as a frame lists it, in one spelling to compare the two:
/// no namespaces, no "class" or "value class", `int` for `Int32` and `int32`, `List<int>` for
/// "System.Collections.Generic.List`1<int32>", `string?` the same as `string`.
fn canonical_type(t: &str) -> String {
    let t = t
        .replace("unsigned int8", "byte")
        .replace("unsigned int16", "ushort")
        .replace("unsigned int32", "uint")
        .replace("unsigned int64", "ulong");
    fn simple(word: &str) -> &str {
        match word {
            "Int32" | "int32" => "int",
            "UInt32" => "uint",
            "Int64" | "int64" => "long",
            "UInt64" => "ulong",
            "Int16" | "int16" => "short",
            "UInt16" => "ushort",
            "Byte" => "byte",
            "SByte" | "int8" => "sbyte",
            "Single" | "float32" => "float",
            "Double" | "float64" => "double",
            "Boolean" => "bool",
            "Char" | "wchar" => "char",
            "Decimal" => "decimal",
            "String" => "string",
            "Object" => "object",
            _ => word,
        }
    }
    let mut out = String::new();
    let mut word = String::new();
    let mut in_arity = false;
    for c in t.chars() {
        if in_arity && c.is_ascii_digit() {
            continue;
        }
        in_arity = false;
        match c {
            c if c.is_alphanumeric() || c == '_' => word.push(c),
            // a namespace or an outer class in front of the name
            '.' | '+' | '/' => word.clear(),
            '?' => {
                // int? is a Nullable<int>; on a reference type it only says it may be null
                let name = simple(&word);
                const VALUES: [&str; 13] = [
                    "int", "uint", "long", "ulong", "short", "ushort", "byte", "sbyte", "float", "double", "bool",
                    "char", "decimal",
                ];
                if VALUES.contains(&name) {
                    out.push_str(&format!("Nullable<{name}>"));
                } else {
                    out.push_str(name);
                }
                word.clear();
            }
            c if c.is_whitespace() => {
                // "class X" and "value class X" say what kind of type X is
                if word == "class" || word == "value" {
                    word.clear();
                }
            }
            '&' => {}
            c => {
                out.push_str(simple(&word));
                word.clear();
                in_arity = c == '`';
                if !in_arity {
                    out.push(c);
                }
            }
        }
    }
    out.push_str(simple(&word));
    out
}

/// The method a frame is, among the overloads of its class and name. Its frame lists the parameter types, so
/// the overload is the one with the same count and types; code the compiler wrote for a method (a lambda, an
/// async state machine) has a parameter list of its own, so it can't tell the overloads apart. Left with
/// several, the one with the fewest blockers: a ranking should show a method that can be ported if there is one.
fn overload(methods: &[Method], same_name: &[usize], frame: &str) -> Option<usize> {
    let head = frame.split('(').next().and_then(|h| h.rsplit_once('.'));
    let plain = head.is_some() && head == split_frame(frame);
    let mut found = same_name.to_vec();
    if found.len() > 1 && plain {
        let listed = frame_params(frame);
        found = narrowed(found, |i| methods[i].params.len() == listed.len());
        let listed: Vec<String> = listed.into_iter().map(canonical_type).collect();
        found = narrowed(found, |i| {
            methods[i]
                .params
                .iter()
                .zip(&listed)
                .all(|(p, l)| p.annotation.as_deref().map(canonical_type).as_ref() == Some(l))
        });
    }
    found.into_iter().min_by_key(|&i| (methods[i].blockers.len(), i))
}

/// The candidates that pass the test, or all of them when none does: the frame is of one of them.
fn narrowed(candidates: Vec<usize>, test: impl Fn(usize) -> bool) -> Vec<usize> {
    let passed: Vec<usize> = candidates.iter().copied().filter(|&i| test(i)).collect();
    if passed.is_empty() { candidates } else { passed }
}

/// A sample of a thread that was waiting (a blocked Main, an idle thread-pool worker), not working. The wait can
/// sit a frame or two under the leaf, in the call into the OS that does it.
fn idle(frames: &[String]) -> bool {
    const WAITS: [&str; 13] = [
        "Interop+Kernel32.GetQueuedCompletionStatus",
        "System.Threading.Monitor.Wait",
        "System.Threading.WaitHandle.Wait",
        "System.Threading.Thread.Sleep",
        "System.Threading.Thread.Join",
        "System.Threading.LowLevelLifoSemaphore.",
        "System.Threading.LowLevelMonitor.Wait",
        "System.Threading.ManualResetEventSlim.Wait",
        "System.Threading.SemaphoreSlim.Wait",
        "System.Threading.Tasks.Task.SpinThenBlockingWait",
        "System.Threading.Tasks.Task.InternalWaitCore",
        "System.Threading.PortableThreadPool+GateThread.",
        "System.Threading.WaitSubsystem.",
    ];
    frames.iter().take(3).any(|f| WAITS.iter().any(|w| f.starts_with(w)))
}

/// "SixLabors.ImageSharp.Formats.Webp.Encoder.Encode(...)" -> "SixLabors.ImageSharp"
fn library(frame: &str) -> String {
    let head = frame.split('(').next().unwrap_or(frame);
    let parts: Vec<&str> = head.split('.').collect();
    parts[..parts.len().saturating_sub(2).clamp(1, 2)].join(".")
}

fn rel(ctx: &Ctx, p: &Path) -> String {
    util::forward_slashes(p.strip_prefix(&ctx.root).unwrap_or(p))
}

/// `duration`: stop the app after that many seconds, for GUIs and servers that run until closed.
pub fn profile(ctx: &Ctx, dotnet: &str, args: &[String], duration: Option<f64>) -> Result<Profile> {
    let run = DotnetRun::parse(args)?;
    let dll = build(ctx, dotnet, &run)?;
    let trace_dir = ctx.fast.join("nettrace");
    let _ = fs::remove_dir_all(&trace_dir);
    fs::create_dir_all(&trace_dir)?;
    let mut cmd = app_command(dotnet, &dll, &run.args);
    if let Some(d) = duration {
        crate::ui::line(format!("  stopping it after {d}s"));
        // the helper's startup hook ends the app from inside, so its trace is complete
        let hook = tools(dotnet)?;
        // theirs is already a list, so it's split first: joined whole it would hold the separator (#212)
        let mut entries = vec![hook];
        if let Some(theirs) = std::env::var_os("DOTNET_STARTUP_HOOKS") {
            entries.extend(std::env::split_paths(&theirs));
        }
        let hooks = util::join_search_path(entries).context("the C# helper can't be started with --duration")?;
        cmd.env("DOTNET_STARTUP_HOOKS", hooks).env("FAST_ANYTHING_STOP_AFTER_MS", ((d * 1000.0) as u64).to_string());
    }
    let started = Instant::now();
    let (out, stopped) = util::output_for(
        cmd.current_dir(&ctx.root)
            .env("DOTNET_EnableEventPipe", "1")
            .env("DOTNET_EventPipeOutputPath", trace_dir.join("app-{pid}.nettrace"))
            // write the trace as it goes, so a run that's stopped (or crashes) still leaves its samples
            .env("DOTNET_EventPipeOutputStreaming", "1")
            .env(
                "DOTNET_EventPipeConfig",
                "Microsoft-DotNETCore-SampleProfiler:0:5,Microsoft-Windows-DotNETRuntime:0x4c14fccbd:5",
            )
            .env(DISABLE_ENV, "1")
            .stdin(Stdio::null()),
        dotnet,
        // in case the hook can't run (a trimmed app): close it from outside
        duration.map(|d| Duration::from_secs_f64(d + 15.0)),
        Duration::from_secs(10),
    )?;
    let wall = started.elapsed().as_secs_f64();
    ensure!(
        stopped || out.status.success(),
        "the app failed ({}):\n{}{}",
        out.status,
        tail(&combined(&out), 30),
        if out.status.code() == Some(0xc000027bu32 as i32) {
            "\n(0xc000027b is a stowed WinRT exception, usually XAML failing at startup: does the app start with  dotnet run  on its own?)"
        } else if duration.is_none() {
            "\n(a GUI or server that runs until it's closed: add  --duration 30  to stop it after 30 seconds)"
        } else {
            ""
        }
    );
    let stacks_path = ctx.fast.join("cs-stacks.json");
    helper(ctx, dotnet, "trace", &trace_dir, &stacks_path)?;
    let stacks: Vec<Stack> = serde_json::from_str(&fs::read_to_string(&stacks_path)?).context("reading the samples")?;
    let _ = fs::remove_dir_all(&trace_dir);

    let proj = run.csproj(&ctx.root)?;
    let methods = describe(ctx, dotnet, &with_references(&proj, &ctx.root))?;
    let mut by_name: HashMap<(&str, &str), Vec<usize>> = HashMap::new();
    for (i, m) in methods.iter().enumerate() {
        by_name.entry((m.class.as_str(), m.name.as_str())).or_default().push(i);
    }
    // each distinct frame once: an overload is picked by comparing parameter lists
    let mut frames = HashMap::<&str, Option<usize>>::new();
    for f in stacks.iter().flat_map(|s| &s.frames) {
        frames.entry(f.as_str()).or_insert_with(|| {
            let plain = without_generics(f);
            let same_name = split_frame(&plain).and_then(|k| by_name.get(&k))?;
            overload(&methods, same_name, &plain)
        });
    }
    let resolve = |f: &str| frames.get(f).copied().flatten();
    // threads that ran the app's own code; the runtime's idle threads don't count, nor do samples of a thread
    // that was waiting (a Main blocked on a task, a thread-pool worker with nothing to do)
    let app_threads: HashSet<i64> =
        stacks.iter().filter(|s| s.frames.iter().any(|f| resolve(f).is_some())).map(|s| s.thread).collect();
    let (mut total, mut own, mut incl) = (0u64, HashMap::<usize, u64>::new(), HashMap::<usize, u64>::new());
    let mut libraries = HashMap::<String, u64>::new();
    for s in stacks.iter().filter(|s| app_threads.contains(&s.thread) && !idle(&s.frames)) {
        total += s.count;
        // library work that only code which can't be ported leads to (Main, async methods, I/O): porting won't
        // touch it, so the ranking alone can't say where the time went
        let ported_from = |f: &String| resolve(f).is_some_and(|i| methods[i].blockers.is_empty());
        if resolve(&s.frames[0]).is_none() && !s.frames.iter().any(ported_from) {
            *libraries.entry(library(&s.frames[0])).or_default() += s.count;
        }
        // A sample that stopped inside a library (List.Contains, a LINQ operator) is the cost of the app's
        // method that called it. Counting only samples that stopped in the method's own instructions ranked
        // a loop over a list at under 1% of a run it filled.
        credit(s.frames.iter().map(|f| resolve(f)), s.count, &mut own, &mut incl);
    }
    if total == 0 {
        // say where the time went instead
        let mut seen = HashMap::<String, u64>::new();
        let busy: Vec<&Stack> = stacks.iter().filter(|s| !idle(&s.frames)).collect();
        for s in &busy {
            *seen.entry(library(&s.frames[0])).or_default() += s.count;
        }
        let all: u64 = busy.iter().map(|s| s.count).sum();
        let mut seen: Vec<(String, u64)> = seen.into_iter().collect();
        seen.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        let top: Vec<String> =
            seen.iter().take(3).map(|(l, n)| format!("{l} {:.0}%", *n as f64 / all.max(1) as f64 * 100.0)).collect();
        bail!(
            "no samples landed in the app's own methods (top-level statements don't count: move the work into a method){}{}",
            if duration.is_some() {
                "; does its work start before it's stopped?"
            } else {
                "; does it run long enough (a second or more)?"
            },
            if top.is_empty() { String::new() } else { format!("\nThe time went to: {}", top.join(", ")) }
        );
    }
    let mut notes = Vec::new();
    let mut libs: Vec<(String, u64)> = libraries.into_iter().filter(|(l, _)| !l.is_empty()).collect();
    libs.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let in_libs: u64 = libs.iter().map(|l| l.1).sum();
    if in_libs * 2 >= total {
        let top: Vec<String> =
            libs.iter().take(3).map(|(l, n)| format!("{l} {:.0}%", *n as f64 / total as f64 * 100.0)).collect();
        notes.push(format!(
            "{:.0}% of the app's time is spent inside libraries ({}), called from code that can't move to Rust",
            in_libs as f64 / total as f64 * 100.0,
            top.join(", ")
        ));
    }
    let mut keep: Vec<usize> = incl.keys().copied().collect();
    let helpers: Vec<usize> = keep
        .iter()
        .flat_map(|&i| {
            let m = &methods[i];
            methods
                .iter()
                .enumerate()
                .filter(move |(_, h)| h.class == m.class && m.calls.contains(&h.name))
                .map(|(j, _)| j)
        })
        .collect();
    keep.extend(helpers);
    keep.sort_unstable();
    keep.dedup();
    let functions: Vec<Hotspot> = keep
        .iter()
        .map(|&i| {
            let m = &methods[i];
            let (o, n) = (own.get(&i).copied().unwrap_or(0), incl.get(&i).copied().unwrap_or(0));
            Hotspot {
                file: rel(ctx, &m.path),
                line: m.line,
                end_line: m.end_line,
                name: m.name.clone(),
                qualname: m.name.clone(),
                module: Some(m.class.replace('+', ".")),
                kind: "function".into(),
                tottime: o as f64 / total as f64 * wall,
                cumtime: n as f64 / total as f64 * wall,
                portability: if m.blockers.is_empty() { 0.9 } else { 0.0 },
                blockers: m.blockers.clone(),
                warnings: m.warnings.clone(),
                params: m.params.clone(),
                returns: Some(m.returns.clone()),
                source: m.source.clone(),
                calls: m.calls.clone(),
                owner: Some(m.owner.clone()),
                ..Hotspot::default()
            }
        })
        .collect();
    let each = wall / total as f64;
    let called = Some(Called::new(
        stacks
            .iter()
            .filter(|s| app_threads.contains(&s.thread) && !idle(&s.frames))
            .map(|s| (s.count as f64 * each, s.frames.iter().map(String::as_str).collect())),
        &functions,
        |frame| keep.binary_search(&resolve(frame)?).ok(),
        // What everything is made of, texts and lists of the language itself, says nothing by its name.
        |frame| Some(library(frame)).filter(|name| !matches!(name.as_str(), "" | "System" | "Interop")),
    ));
    Ok(Profile { wall, base: ".".into(), functions, notes, output: combined(&out), called })
}

// ------------------------------------------------------------------ editing the source

/// A type as typeof() and casts accept it: no ? on reference types (string?, int[]?, List<T>?).
fn plain_type(t: &str) -> String {
    const VALUES: &[&str] = &[
        "int", "long", "double", "float", "bool", "short", "byte", "sbyte", "uint", "ulong", "ushort", "char",
        "decimal", "Int32", "Int64", "Double", "Single", "Boolean", "Int16", "Byte", "SByte", "UInt32", "UInt64",
        "UInt16", "Char",
    ];
    let mut out = String::new();
    for c in t.chars() {
        if c == '?' {
            let word: String = out
                .chars()
                .rev()
                .take_while(|c| c.is_alphanumeric() || *c == '_' || *c == '.')
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect();
            let last = word.rsplit('.').next().unwrap_or("");
            if VALUES.contains(&last) {
                out.push(c);
            }
            continue;
        }
        out.push(c);
    }
    out
}

fn ret(hs: &Hotspot) -> String {
    plain_type(hs.returns.as_deref().unwrap_or("object"))
}

fn args_array(hs: &Hotspot) -> String {
    format!("new object[] {{ {} }}", hs.params.iter().map(|p| p.name.as_str()).collect::<Vec<_>>().join(", "))
}

fn find_body(name: &str, hint: u32) -> impl Fn(&str) -> Option<usize> {
    let call = format!("{name}(");
    let spaced = format!("{name} (");
    move |text: &str| {
        native::body_line(text, hint, |l| {
            l.contains("static") && (l.contains(&call) || l.contains(&spaced)) && !l.trim_start().starts_with("//")
        })
    }
}

fn record_prologue(hs: &Hotspot) -> String {
    let ty = |p: &Param| plain_type(p.annotation.as_deref().unwrap_or("object"));
    let types: Vec<String> = hs.params.iter().map(|p| format!("typeof({})", ty(p))).collect();
    let casts: Vec<String> = hs.params.iter().enumerate().map(|(i, p)| format!("({}) __faA[{i}]", ty(p))).collect();
    format!(
        "#nullable disable\nif (!global::FastAnythingRec.Inside)\n{{\n    return ({ret}) global::FastAnythingRec.Record({args}, new global::System.Type[] {{ {types} }}, __faA => {name}({casts}));\n}}\n#nullable restore",
        ret = ret(hs),
        args = args_array(hs),
        types = types.join(", "),
        name = hs.name,
        casts = casts.join(", "),
    )
}

pub fn record(ctx: &Ctx, dotnet: &str, args: &[String], hs: &Hotspot, out: &Path, limit: usize) -> Result<Recording> {
    let run = DotnetRun::parse(args)?;
    let file = ctx.root.join(&hs.file);
    let text = fs::read_to_string(&file).with_context(|| format!("reading {}", hs.file))?;
    let rec = REC.replace("/*ID*/", &hs.id).replace("/*JSON*/", JSON);
    let patched = native::insert_in_body(
        &text,
        "//",
        &format!("recording {}", hs.id),
        &record_prologue(hs),
        find_body(&hs.name, hs.line),
    )?;
    let meta = out.with_extension("meta.json");
    let mut patches = Patches::new(ctx)?;
    patches.write(&native::sibling(&file, "FastAnythingRec.cs")?, &rec)?;
    patches.write(&file, &patched)?;
    let result = build(ctx, dotnet, &run).and_then(|dll| {
        output(
            app_command(dotnet, &dll, &run.args)
                .current_dir(&ctx.root)
                .env("FAST_ANYTHING_RECORD_OUT", out)
                .env("FAST_ANYTHING_RECORD_META", &meta)
                .env("FAST_ANYTHING_RECORD_LIMIT", limit.to_string())
                .env(DISABLE_ENV, "1")
                .stdin(Stdio::null()),
            dotnet,
        )
    });
    patches.restore()?;
    let ran = result?;
    ensure!(ran.status.success(), "the app failed while recording ({}):\n{}", ran.status, tail(&combined(&ran), 30));
    serde_json::from_str(&fs::read_to_string(&meta).context("the recorder wrote nothing")?)
        .context("reading the recording summary")
}

// ------------------------------------------------------------------ the crate

/// Rust type for a C# type.
pub fn rust_type(t: &str) -> Option<String> {
    let t = t.replace(' ', "").replace("System.Collections.Generic.", "").replace("System.", "");
    if let Some(inner) = t.strip_suffix('?') {
        return rust_type(inner).map(|r| format!("Option<{r}>"));
    }
    Some(match t.as_str() {
        "int" | "Int32" => "i32".into(),
        "long" | "Int64" => "i64".into(),
        "short" | "Int16" => "i16".into(),
        "sbyte" | "SByte" => "i8".into(),
        "uint" | "UInt32" => "u32".into(),
        "ulong" | "UInt64" => "u64".into(),
        "ushort" | "UInt16" => "u16".into(),
        "byte" | "Byte" => "u8".into(),
        "double" | "Double" => "f64".into(),
        "float" | "Single" => "f32".into(),
        "bool" | "Boolean" => "bool".into(),
        "char" | "Char" => "char".into(),
        "string" | "String" => "String".into(),
        _ if t.ends_with("[]") => format!("Vec<{}>", rust_type(&t[..t.len() - 2])?),
        _ => {
            let (raw, inner) = t.strip_suffix('>')?.split_once('<')?;
            match raw {
                "List" | "IList" | "IReadOnlyList" | "ICollection" | "IReadOnlyCollection" | "IEnumerable" => {
                    format!("Vec<{}>", rust_type(inner)?)
                }
                "Dictionary" | "IDictionary" | "IReadOnlyDictionary" | "SortedDictionary" => {
                    let value = inner.strip_prefix("string,").or_else(|| inner.strip_prefix("String,"))?;
                    format!("std::collections::HashMap<String, {}>", rust_type(value)?)
                }
                _ => return None,
            }
        }
    })
}

pub const FLAVOR: Flavor = Flavor {
    lang: backend::Lang::CSharp,
    fence: "csharp",
    rust_type,
    default_json: |_| None,
    rules: &[
        "C# `int` is `i32` and wraps on overflow (unchecked by default): use `wrapping_*` where the original can overflow. `long` is `i64`, `byte` is `u8`.",
        "C# strings are UTF-16: `Length` and `s[i]` count UTF-16 units. If the code indexes strings, work on `encode_utf16()` (or take a fast path when `is_ascii()`). A `char` arrives as a one-character string.",
        "`Math.Round` rounds half to even by default: use `round_ties_even()`. `/` and `%` on integers truncate toward zero, as in Rust.",
        "`ToLowerInvariant` maps one UTF-16 unit at a time; Rust's `to_lowercase` can differ on a few characters (İ, final sigma). `Split((char[]?)null)` splits on Unicode whitespace, like `split_whitespace`.",
        "Arrays and lists arrive as JSON arrays, dictionaries as objects with string keys.",
    ],
    floats: Some(native::FLOATS),
};

pub fn scaffold(ctx: &Ctx, hs: &Hotspot, helpers: &[Hotspot], port: &Port) -> Result<String> {
    native::scaffold(ctx, hs, helpers, port, &FLAVOR)
}

pub fn verify(ctx: &Ctx, port: &Port) -> Result<Verify> {
    native::verify(ctx, port, false)
}

// ------------------------------------------------------------------ the bridge

fn bridge_class(port: &Port) -> String {
    format!("FastAnything_{}", util::slug(&port.id))
}

fn hotspot_of<'a>(ctx: &'a Ctx, port: &Port) -> Result<&'a Hotspot> {
    ctx.state
        .hotspots
        .iter()
        .find(|h| h.id == port.id)
        .with_context(|| format!("{} isn't in the last scan: scan again", port.id))
}

pub fn enable(ctx: &Ctx, port: &Port) -> Result<()> {
    let hs = hotspot_of(ctx, port)?;
    let file = ctx.root.join(&port.file);
    let text = fs::read_to_string(&file).with_context(|| format!("reading {}", port.file))?;
    let class = bridge_class(port);
    let (_, lib) = port.lang.artifact(&port.ext);
    let lib = util::forward_slashes(&ctx.lib_dir().join(lib));
    let bridge = BRIDGE
        .replace("/*CLASS*/", &class)
        .replace("/*LIB*/", &serde_json::to_string(&lib)?)
        .replace("/*ID*/", &port.id)
        .replace("/*JSON*/", JSON);
    let prologue = format!(
        "#nullable disable\nif (global::{class}.On)\n{{\n    return ({ret}) global::{class}.Call({args}, typeof({ret}));\n}}\n#nullable restore",
        ret = ret(hs),
        args = args_array(hs),
    );
    let patched = native::insert_in_body(&text, "//", &port.id, &prologue, find_body(&port.func, hs.line))?;
    fs::write(native::sibling(&file, &format!("{class}.cs"))?, bridge)?;
    fs::write(&file, patched).with_context(|| format!("writing {}", port.file))
}

pub fn disable(ctx: &Ctx, port: &Port) -> Result<()> {
    let file = ctx.root.join(&port.file);
    let text = fs::read_to_string(&file).with_context(|| format!("reading {}", port.file))?;
    fs::write(&file, native::strip_in_body(&text, "//", &port.id)).with_context(|| format!("writing {}", port.file))?;
    let bridge = native::sibling(&file, &format!("{}.cs", bridge_class(port)))?;
    if bridge.exists() {
        fs::remove_file(bridge)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_carries_nan_and_infinity() {
        let Some(version) = Command::new("dotnet").arg("--version").output().ok().filter(|o| o.status.success()) else {
            eprintln!("no dotnet on PATH, skipping");
            return;
        };
        let major = String::from_utf8_lossy(&version.stdout).split('.').next().unwrap_or("8").trim().to_string();
        let dir = std::env::temp_dir().join(format!("fa-cs-json-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("Check.csproj"),
            format!("<Project Sdk=\"Microsoft.NET.Sdk\"><PropertyGroup><OutputType>Exe</OutputType><TargetFramework>net{major}.0</TargetFramework><Nullable>enable</Nullable></PropertyGroup></Project>"),
        )
        .unwrap();
        let usings = "using System;\nusing System.Collections;\nusing System.Collections.Generic;\nusing System.Globalization;\nusing System.Text;\nusing System.Text.Json;\nusing System.Text.Json.Nodes;\nusing System.Text.Json.Serialization;\n";
        fs::write(dir.join("Json.cs"), format!("{usings}static class Holder\n{{\n{JSON}\n}}\n")).unwrap();
        let check = r#"using System;
using System.Collections.Generic;
using System.Globalization;
using System.Text.Json;
using System.Text.Json.Nodes;
var inv = CultureInfo.InvariantCulture;
Console.WriteLine(Holder.Json.Enc(new object?[] { double.NaN, -0.5, float.PositiveInfinity, new[] { 1.0, double.NegativeInfinity } }));
var d = (double[])Holder.Json.Dec(JsonNode.Parse("""[1.5,{"$float":"NaN"},{"$float":"-Infinity"}]"""), typeof(double[]))!;
Console.WriteLine($"{d[0].ToString(inv)} {double.IsNaN(d[1])} {double.IsNegativeInfinity(d[2])}");
Console.WriteLine(float.IsPositiveInfinity((float)Holder.Json.Dec(JsonNode.Parse("""{"$float":"Infinity"}"""), typeof(float))!));
var m = JsonSerializer.Deserialize<Dictionary<string, double?>>("""{"a":{"$float":"NaN"},"b":null}""", Holder.Json.Options)!;
Console.WriteLine($"{double.IsNaN(m["a"]!.Value)} {m["b"] is null}");
Console.WriteLine(JsonSerializer.Serialize(new[] { double.PositiveInfinity, 2.5 }, Holder.Json.Options));
try { Holder.Json.Dec(JsonNode.Parse("""{"$float":"nan"}"""), typeof(double)); Console.WriteLine("no error"); }
catch (JsonException) { Console.WriteLine("error"); }
"#;
        fs::write(dir.join("Program.cs"), check).unwrap();
        let run = Command::new("dotnet").args(["run", "--nologo"]).current_dir(&dir).output().unwrap();
        let _ = fs::remove_dir_all(&dir);
        assert!(
            run.status.success(),
            "{}{}",
            String::from_utf8_lossy(&run.stdout),
            String::from_utf8_lossy(&run.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&run.stdout).replace("\r\n", "\n"),
            "[{\"$float\":\"NaN\"},-0.5,{\"$float\":\"Infinity\"},[1.0,{\"$float\":\"-Infinity\"}]]\n\
             1.5 True True\nTrue\nTrue True\n[{\"$float\":\"Infinity\"},2.5]\nerror\n"
        );
    }

    #[test]
    fn csharp_bits() {
        assert_eq!(rust_type("int[][]").as_deref(), Some("Vec<Vec<i32>>"));
        assert_eq!(rust_type("List<string>").as_deref(), Some("Vec<String>"));
        assert_eq!(rust_type("string?").as_deref(), Some("Option<String>"));
        assert_eq!(
            rust_type("Dictionary<string, List<double>>").as_deref(),
            Some("std::collections::HashMap<String, Vec<f64>>")
        );
        assert_eq!(rust_type("Point"), None);
        assert_eq!(plain_type("string?"), "string");
        assert_eq!(plain_type("int?"), "int?");
        assert_eq!(plain_type("List<string?>?"), "List<string>");
        assert_eq!(plain_type("System.Int32?[]?"), "System.Int32?[]");
        assert_eq!(split_frame("Ns.Outer+Inner.Run(int32,class System.String)"), Some(("Ns.Outer+Inner", "Run")));
        assert_eq!(split_frame("Ns.App+<RunAsync>d__3.MoveNext()"), Some(("Ns.App", "RunAsync")));
        assert_eq!(split_frame("Ns.App+<>c.<Main>b__0_0(int32)"), Some(("Ns.App", "Main")));
        assert_eq!(split_frame("Ns.App+<>c__DisplayClass2_0.<Load>b__1()"), Some(("Ns.App", "Load")));
        assert_eq!(split_frame("Ns.App.<Main>g__Step|0_0()"), Some(("Ns.App", "Main")));
        assert_eq!(split_frame("Ns.App+<>c.<<Main>$>b__0_0()").map(|f| f.0), Some("Ns.App"));
        let frames = |v: &[&str]| v.iter().map(|f| f.to_string()).collect::<Vec<_>>();
        assert!(idle(&frames(&["Interop+Kernel32.Foo()", "System.Threading.Monitor.Wait(class System.Object,int32)"])));
        assert!(!idle(&frames(&["Ns.App.Run()", "Ns.App.Main()"])));
        assert_eq!(library("SixLabors.ImageSharp.Formats.Webp.WebpEncoder.Encode(class X)"), "SixLabors.ImageSharp");
        assert_eq!(library("System.String.Concat(string,string)"), "System");
        let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        let r = DotnetRun::parse(&s(&["run", "-c", "Release", "--project", "app", "--", "x", "-y"])).unwrap();
        assert_eq!(r.project.as_deref(), Some("app"));
        assert_eq!(r.build, s(&["-c", "Release"]));
        assert_eq!(r.args, s(&["x", "-y"]));
        assert!(DotnetRun::parse(&s(&["run", "app.cs"])).is_err());
        assert!(DotnetRun::parse(&s(&["app.dll"])).is_err());
        assert!(DotnetRun::parse(&s(&["test"])).unwrap_err().to_string().contains("testhost"));
        assert!(is_csharp("C:\\Program Files\\dotnet\\dotnet.exe") && !is_csharp("dotnet-trace"));
    }

    fn method(name: &str, params: &[&str], blockers: usize) -> Method {
        serde_json::from_value(serde_json::json!({
            "class": "Work", "owner": "Work", "name": name, "path": "Work.cs", "line": 1, "end_line": 1,
            "params": params.iter().map(|t| serde_json::json!({"name": "p", "annotation": t})).collect::<Vec<_>>(),
            "returns": "int", "blockers": vec!["b"; blockers], "warnings": [], "calls": [], "source": "",
        }))
        .unwrap()
    }

    #[test]
    fn frames_list_parameter_types_that_sources_spell_differently() {
        assert_eq!(frame_params("Work.Score()"), Vec::<&str>::new());
        assert_eq!(frame_params("Work.Score(int32[])"), ["int32[]"]);
        assert_eq!(
            frame_params("Work.Score(class System.Collections.Generic.Dictionary`2<class System.String,int32>,int32)"),
            ["class System.Collections.Generic.Dictionary`2<class System.String,int32>", "int32"]
        );
        let same = |source: &str, frame: &str| assert_eq!(canonical_type(source), canonical_type(frame), "{source}");
        same("int", "int32");
        same("System.Int32", "int32");
        same("string", "class System.String");
        same("string?", "class System.String");
        same("string?[]", "class System.String[]");
        same("int[][]", "int32[][]");
        same("ulong", "unsigned int64");
        same("byte", "unsigned int8");
        same("char", "wchar");
        same("double", "float64");
        same("decimal", "value class System.Decimal");
        same("int?", "value class System.Nullable`1<int32>");
        same("Pt", "class Pt");
        same("Color", "value class Color");
        same("Geo.Shapes.Pt", "class Geo.Shapes.Pt");
        same("List<int>", "class System.Collections.Generic.List`1<int32>");
        same(
            "Dictionary<string, List<double>>",
            "class System.Collections.Generic.Dictionary`2<class System.String,class System.Collections.Generic.List`1<float64>>",
        );
        same("IEnumerable<string>", "class System.Collections.Generic.IEnumerable`1<class System.String>");
        same("int", "int32&"); // a ref or out parameter: the annotation has no modifier
        assert_ne!(canonical_type("int"), canonical_type("int?"));
        assert_ne!(canonical_type("int[]"), canonical_type("string"));
        assert_ne!(canonical_type("List<int>"), canonical_type("class System.Collections.Generic.List`1<float64>"));
    }

    #[test]
    fn referenced_projects_are_part_of_the_program() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("root");
        let put = |path: &str, text: &str| {
            let p = dir.path().join(path);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(&p, text).unwrap();
        };
        put(
            "root/app/App.csproj",
            r#"<Project><ItemGroup><ProjectReference Include="..\lib\Lib.csproj" />
            <ProjectReference Include='../../out/Out.csproj' /><ProjectReference Include="$(X)/Y.csproj" /></ItemGroup></Project>"#,
        );
        put(
            "root/lib/Lib.csproj",
            r#"<Project><ProjectReference
            PrivateAssets="all" Include="../app/App.csproj;../core/Core.csproj" /></Project>"#,
        );
        put("root/core/Core.csproj", "<Project/>");
        put("out/Out.csproj", "<Project/>");
        let found = with_references(&root.join("app/App.csproj"), &root);
        let names: Vec<_> = found.iter().map(|p| p.file_name().unwrap().to_string_lossy().into_owned()).collect();
        assert_eq!(names, ["App.csproj", "Lib.csproj", "Core.csproj"]);
        assert_eq!(tidy(&root.join("app/../lib/./A.cs")), root.join("lib/A.cs"));
    }

    #[test]
    fn frames_of_generic_types_and_constructors_are_found_in_the_source() {
        let of = |frame: &str| {
            let plain = without_generics(frame);
            split_frame(&plain).map(|(c, n)| (c.to_owned(), n.to_owned()))
        };
        let is = |class: &str, name: &str| Some((class.to_owned(), name.to_owned()));
        assert_eq!(of("Ns.Map`2[System.__Canon,int32].Add(!0,int32[])"), is("Ns.Map", "Add"));
        assert_eq!(of("Ns.Map`2+Entry[System.__Canon].get_Key()"), is("Ns.Map+Entry", "get_Key"));
        assert_eq!(of("Ns.C..ctor(int32)"), is("Ns.C", ".ctor"));
        assert_eq!(of("Ns.C..cctor()"), is("Ns.C", ".cctor"));
        assert_eq!(without_generics("Ns.C.M(int32[],class L`1<int32>)"), "Ns.C.M(int32[],class L`1<int32>)");
    }

    /// Overloads share a class and a name: the frame's own parameter list says which one ran.
    #[test]
    fn a_frame_picks_its_overload() {
        let methods = [
            method("Score", &["string"], 0),
            method("Score", &["int[]"], 0),
            method("Score", &["Dictionary<string, int>", "int"], 0),
            method("Score", &["List<int>"], 2),
            method("Score", &["List<double>"], 1),
        ];
        let all: Vec<usize> = (0..methods.len()).collect();
        let pick = |frame: &str| overload(&methods, &all, frame);
        assert_eq!(pick("Work.Score(class System.String)"), Some(0));
        assert_eq!(pick("Work.Score(int32[])"), Some(1));
        assert_eq!(
            pick("Work.Score(class System.Collections.Generic.Dictionary`2<class System.String,int32>,int32)"),
            Some(2)
        );
        assert_eq!(pick("Work.Score(class System.Collections.Generic.List`1<float64>)"), Some(4));
        // a lambda or state machine of one overload can't say which: the one that can be ported wins
        assert_eq!(pick("Work+<>c.<Score>b__0_0(int32)"), Some(0));
        assert_eq!(pick("Work+<Score>d__3.MoveNext()"), Some(0));
        // a type the source spells another way: only the count is known, the rest is a guess among them
        assert_eq!(pick("Work.Score(class Unknown)"), Some(0));
        assert_eq!(overload(&methods, &[3], "Work.Score(int32)"), Some(3));
        assert_eq!(overload(&methods, &[], "Work.Score(int32)"), None);
    }
}
