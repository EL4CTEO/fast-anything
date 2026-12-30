//! Java backend: apps run as  java App.java  (source-file mode, multi-file since Java 22).
//! Profiled with Java Flight Recorder, read with javac's own parser, and bridged to the port with
//! the Foreign Function & Memory API: nothing to install beyond a JDK 22+.

use crate::backend::{self, Profile, Recording};
use crate::hotspot::{Hotspot, Param, credit, hottest};
use crate::native::{self, Flavor, Patches};
use crate::python::DISABLE_ENV;
use crate::state::{Ctx, Port, Verify};
use crate::util::{self, combined, output, tail};
use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use serde_json::Value;
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const DESCRIBE: &str = include_str!("java/Describe.java");
pub(crate) const JSON: &str = include_str!("java/Json.java");
pub(crate) const REC: &str = include_str!("java/Rec.java");
pub(crate) const BRIDGE: &str = include_str!("java/Bridge.java");
/// java options that take the next argument as their value.
const VALUE_OPTS: &[&str] =
    &["-cp", "-classpath", "--class-path", "-p", "--module-path", "--add-modules", "--source", "--limit-modules"];

/// How the app is started: a source file, or a Maven or Gradle build.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Runner {
    Source,
    Maven,
    Gradle,
}

pub(crate) fn runner(program: &str) -> Option<Runner> {
    match util::program_stem(program).trim_end_matches(".cmd").trim_end_matches(".bat") {
        "java" => Some(Runner::Source),
        "mvn" | "mvnw" | "mvnd" => Some(Runner::Maven),
        "gradle" | "gradlew" => Some(Runner::Gradle),
        _ => None,
    }
}

pub fn is_java(program: &str) -> bool {
    runner(program).is_some()
}

/// A module of an Android app or library under `root`, relative to it: one with
/// src/main/AndroidManifest.xml, or whose build applies the Android Gradle plugin. Those run on
/// ART, which can't be profiled here (#136).
pub(crate) fn android_module(root: &Path) -> Option<PathBuf> {
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let plugin = ["build.gradle.kts", "build.gradle"].iter().any(|f| {
            fs::read_to_string(dir.join(f))
                .is_ok_and(|t| t.contains("com.android.application") || t.contains("com.android.library"))
        });
        if plugin || dir.join("src").join("main").join("AndroidManifest.xml").is_file() {
            return Some(dir.strip_prefix(root).unwrap_or(&dir).to_path_buf());
        }
        let Ok(entries) = fs::read_dir(&dir) else { continue };
        for e in entries.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if e.path().is_dir()
                && !name.starts_with('.')
                && !["target", "build", "out", "node_modules", "src"].contains(&name.as_str())
            {
                stack.push(e.path());
            }
        }
    }
    None
}

/// The program as given, or its .cmd / .bat twin on Windows (mvn, gradlew).
fn build_tool(program: &str, root: &Path) -> Result<String> {
    let base = if program.contains(['/', '\\']) { root.join(program) } else { PathBuf::from(program) };
    let mut candidates = vec![base.clone()];
    if cfg!(windows) && base.extension().is_none() {
        candidates.insert(0, base.with_extension("cmd"));
        candidates.insert(1, base.with_extension("bat"));
    }
    for c in candidates {
        if let Ok(out) = Command::new(&c).arg("--version").current_dir(root).stdin(Stdio::null()).output()
            && out.status.success()
        {
            return Ok(c.to_string_lossy().into_owned());
        }
    }
    bail!("{program} didn't run: is it installed (or is the wrapper script in the project)?")
}

/// The JDK that runs the build: JAVA_HOME, else java on the PATH.
pub(crate) fn build_java(root: &Path) -> Result<String> {
    match std::env::var_os("JAVA_HOME").filter(|h| !h.is_empty()) {
        Some(home) => {
            let java = Path::new(&home).join("bin").join(if cfg!(windows) { "java.exe" } else { "java" });
            resolve_java(&java.to_string_lossy(), root)
        }
        None => resolve_java("java", root),
    }
}

pub fn resolve(program: &str, root: &Path) -> Result<String> {
    match runner(program) {
        Some(Runner::Maven | Runner::Gradle) => {
            build_java(root)?;
            build_tool(program, root)
        }
        _ => resolve_java(program, root),
    }
}

fn resolve_java(program: &str, root: &Path) -> Result<String> {
    let prog = if program.contains(['/', '\\']) { root.join(program) } else { PathBuf::from(program) };
    let out = output(Command::new(&prog).args(["-XshowSettings:properties", "-version"]).current_dir(root), "java")?;
    let text = combined(&out);
    let prop = |key: &str| {
        text.lines().find_map(|l| {
            l.trim().strip_prefix(key).and_then(|r| r.trim().strip_prefix('=')).map(|v| v.trim().to_string())
        })
    };
    let home = prop("java.home").context("couldn't read java.home from java -XshowSettings")?;
    let version: u32 = prop("java.specification.version").and_then(|v| v.parse().ok()).unwrap_or(0);
    ensure!(
        version >= 22,
        "Java 22 or newer is needed (found {version}): it runs multi-file source programs and has the FFM API"
    );
    let exe = Path::new(&home).join("bin").join(if cfg!(windows) { "java.exe" } else { "java" });
    Ok(exe.to_string_lossy().into_owned())
}

fn tool(java: &str, name: &str) -> PathBuf {
    Path::new(java).with_file_name(if cfg!(windows) { format!("{name}.exe") } else { name.to_string() })
}

/// The source file in  java [options] App.java [args].
fn entry(args: &[String]) -> Result<&str> {
    let mut i = 0;
    while i < args.len() && args[i].starts_with('-') {
        i += if VALUE_OPTS.contains(&args[i].as_str()) { 2 } else { 1 };
    }
    match args.get(i) {
        Some(f) if f.ends_with(".java") => Ok(f),
        _ => bail!(
            "run the app as a source file:  fast scan -- java App.java  (jar and classpath apps aren't supported yet)"
        ),
    }
}

/// The app's sources: the folder of the source file, or every src/main/java of a build.
fn sources(root: &Path, program: &str, args: &[String]) -> Result<Vec<PathBuf>> {
    if runner(program) == Some(Runner::Source) {
        let entry = entry(args)?;
        return Ok(source_files(root.join(entry).parent().unwrap_or(root)));
    }
    let mut dirs = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let main = dir.join("src").join("main").join("java");
        if main.is_dir() {
            dirs.push(main);
        }
        let Ok(entries) = fs::read_dir(&dir) else { continue };
        for e in entries.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if e.path().is_dir()
                && !name.starts_with('.')
                && !["target", "build", "out", "node_modules", "src"].contains(&name.as_str())
            {
                stack.push(e.path());
            }
        }
    }
    ensure!(!dirs.is_empty(), "no src/main/java folder in this project");
    Ok(dirs.iter().flat_map(|d| source_files(d)).collect())
}

fn source_files(start: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![start.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else { continue };
        for e in entries.flatten() {
            let p = e.path();
            let name = e.file_name().to_string_lossy().into_owned();
            if p.is_dir() {
                if !name.starts_with('.') && !["target", "build", "out", "node_modules"].contains(&name.as_str()) {
                    stack.push(p);
                }
            } else if name.ends_with(".java") && !name.starts_with("FastAnything") {
                out.push(p);
            }
        }
    }
    out
}

/// A method the profile can name: its JVM class (as the flight recording has it) and its source.
#[derive(Deserialize, Clone)]
pub(crate) struct Method {
    pub class: String,
    pub owner: String,
    pub name: String,
    pub path: PathBuf,
    pub line: u32,
    pub end_line: u32,
    pub params: Vec<Param>,
    pub returns: String,
    pub blockers: Vec<String>,
    pub warnings: Vec<String>,
    pub calls: Vec<String>,
    pub source: String,
    /// The id's module when it isn't the JVM class (Kotlin: demo, not demo.FuzzyKt).
    #[serde(default)]
    pub module: Option<String>,
}

fn describe(ctx: &Ctx, java: &str, files: &[PathBuf]) -> Result<Vec<Method>> {
    let script = ctx.fast.join("Describe.java");
    fs::write(&script, DESCRIBE)?;
    let list = ctx.fast.join("java-files.txt");
    fs::write(&list, files.iter().map(|f| f.to_string_lossy().into_owned()).collect::<Vec<_>>().join("\n"))?;
    let out = ctx.fast.join("java-methods.json");
    let run = output(
        Command::new(java).arg(&script).arg(&list).arg(&out).current_dir(&ctx.root).stdin(Stdio::null()),
        "java",
    )?;
    ensure!(run.status.success(), "reading the Java sources failed:\n{}", tail(&combined(&run), 20));
    serde_json::from_str(&fs::read_to_string(&out)?).context("reading the method list")
}

fn rel(ctx: &Ctx, p: &Path) -> String {
    util::forward_slashes(p.strip_prefix(&ctx.root).unwrap_or(p))
}

fn hotspot(ctx: &Ctx, m: &Method, total: f64, wall: f64, own: u64, incl: u64) -> Hotspot {
    Hotspot {
        file: rel(ctx, &m.path),
        line: m.line,
        end_line: m.end_line,
        name: m.name.clone(),
        qualname: m.name.clone(),
        module: Some(m.module.clone().unwrap_or_else(|| m.class.replace('$', "."))),
        kind: "function".into(),
        tottime: own as f64 / total * wall,
        cumtime: incl as f64 / total * wall,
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
}

/// What bench times: Gradle runs without its daemon, which would otherwise outlive the run and
/// hold its output pipe open.
pub fn bench_command(ctx: &Ctx, program: &str) -> Result<(String, Vec<String>)> {
    let mut args = ctx.state.command[1..].to_vec();
    if runner(program) == Some(Runner::Gradle) && !args.iter().any(|a| a == "--no-daemon") {
        args.insert(0, "--no-daemon".into());
    }
    Ok((program.to_string(), args))
}

/// The app's command, ready to run: for Gradle without a lingering daemon.
pub(crate) fn app_command(program: &str, args: &[String]) -> Command {
    let mut cmd = Command::new(program);
    if runner(program) == Some(Runner::Gradle) {
        cmd.arg("--no-daemon");
    }
    cmd.args(args);
    cmd
}

pub fn profile(ctx: &Ctx, program: &str, args: &[String], duration: Option<f64>) -> Result<Profile> {
    profile_with(ctx, program, args, duration, |java| describe(ctx, java, &sources(&ctx.root, program, args)?))
}

/// Every flight recording in `dir` is written out: there is one, none is empty, and none is still open for
/// writing (Windows only lets a file be opened exclusively once its writer has closed it).
fn recordings_written(dir: &Path) -> bool {
    let files: Vec<PathBuf> = match fs::read_dir(dir) {
        Ok(entries) => {
            entries.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "jfr")).collect()
        }
        Err(_) => return false,
    };
    !files.is_empty() && files.iter().all(|f| fs::metadata(f).is_ok_and(|m| m.len() > 0) && closed(f))
}

#[cfg(windows)]
fn closed(f: &Path) -> bool {
    use std::os::windows::fs::OpenOptionsExt;
    fs::OpenOptions::new().read(true).share_mode(0).open(f).is_ok()
}

#[cfg(not(windows))]
fn closed(_: &Path) -> bool {
    true
}

/// Silences Flight Recorder's startup messages, except when it fails to start.
const QUIET_STARTUP: &str = "-Xlog:jfr+startup=error";

/// How many frames of each stack `jfr print` keeps. Its default is 5, which loses every caller that
/// sits further up than that (streams, comparators, recursion); Flight Recorder records up to 64.
const STACK_DEPTH: &str = "64";

/// The option that starts Flight Recorder, writing one recording per JVM into `dir`.
fn recording_option(dir: &Path, window: &str) -> String {
    format!("-XX:StartFlightRecording:filename={}/%p.jfr,settings=profile{window}", util::forward_slashes(dir))
}

/// `JAVA_TOOL_OPTIONS` for a build: what was there, then the recording. The JVM splits the variable
/// on spaces unless the option is quoted, and the recording's path may hold some.
fn tool_options(existing: &str, record: &str) -> String {
    format!("{existing} \"{record}\" {QUIET_STARTUP}").trim().to_string()
}

/// Profile the app with Flight Recorder and rank the methods `describe` finds in its sources
/// (given the JDK that runs the build). `duration`: stop the app after that many seconds.
pub(crate) fn profile_with(
    ctx: &Ctx,
    program: &str,
    args: &[String],
    duration: Option<f64>,
    describe: impl FnOnce(&str) -> Result<Vec<Method>>,
) -> Result<Profile> {
    let build = runner(program) != Some(Runner::Source);
    let java = if build { build_java(&ctx.root)? } else { program.to_string() };
    let jfr_dir = ctx.fast.join("jfr");
    let _ = fs::remove_dir_all(&jfr_dir);
    fs::create_dir_all(&jfr_dir)?;
    // with --duration, the recording also ends (and is written) on its own after that long: where
    // the app can't be asked to close (a console app on Windows), it's then stopped without losing it
    let window = duration.map(|d| format!(",duration={}s", d.ceil() as u64)).unwrap_or_default();
    let record = recording_option(&jfr_dir, &window);
    let mut cmd = if build { app_command(program, args) } else { Command::new(program) };
    if build {
        // every JVM the build starts (Maven's own, Gradle's forked app) records itself
        let existing = std::env::var("JAVA_TOOL_OPTIONS").unwrap_or_default();
        cmd.env("JAVA_TOOL_OPTIONS", tool_options(&existing, &record));
    } else {
        // one argument each: the project's path may hold spaces
        cmd.arg(&record).arg(QUIET_STARTUP).args(args);
    }
    let started = Instant::now();
    // asked to close (SIGTERM) at the end, the JVM runs its shutdown hooks and writes the recording
    let (run, stopped) = util::output_stopping(
        cmd.current_dir(&ctx.root).env(DISABLE_ENV, "1").stdin(Stdio::null()),
        program,
        duration.map(|d| Duration::from_secs_f64(d.ceil() + 2.0)),
        Duration::from_secs(15),
        "TERM",
        || recordings_written(&jfr_dir),
    )?;
    let wall = started.elapsed().as_secs_f64();
    ensure!(stopped || run.status.success(), "the app failed ({}):\n{}", run.status, tail(&combined(&run), 30));
    let mut events = Vec::new();
    let mut unreadable = None;
    for f in fs::read_dir(&jfr_dir)?.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "jfr")) {
        let printed = output(
            Command::new(tool(&java, "jfr"))
                .args(["print", "--events", "jdk.ExecutionSample", "--stack-depth", STACK_DEPTH, "--json"])
                .arg(&f),
            "jfr",
        )?;
        if !printed.status.success() {
            // a helper JVM the build stopped before it wrote its recording (Kotlin's compiler daemon)
            unreadable.get_or_insert_with(|| tail(&combined(&printed), 10));
            continue;
        }
        let mut recording: Value = serde_json::from_slice(&printed.stdout).context("parsing the flight recording")?;
        // the events are moved out, not cloned: a long recording is a lot of JSON
        let list = recording.get_mut("recording").and_then(|r| r.get_mut("events")).map(Value::take);
        if let Some(Value::Array(list)) = list {
            events.extend(list);
        }
    }
    if let (true, Some(log)) = (events.is_empty(), unreadable) {
        bail!("reading the flight recording failed:\n{log}");
    }
    ensure!(!events.is_empty(), "no flight recording was written: did a JVM run the app?");

    let methods = describe(&java)?;
    let mut by_name: HashMap<(String, String), Vec<usize>> = HashMap::new();
    for (i, m) in methods.iter().enumerate() {
        by_name.entry((m.class.clone(), m.name.clone())).or_default().push(i);
    }
    let (mut total, mut own, mut incl) = (0u64, HashMap::<usize, u64>::new(), HashMap::<usize, u64>::new());
    let mut lines = HashMap::<(usize, u32), u64>::new();
    for ev in &events {
        let Some(frames) = ev["values"]["stackTrace"]["frames"].as_array() else { continue };
        if frames.is_empty() {
            continue;
        }
        total += 1;
        // A sample that stopped inside the JDK (ArrayList.contains, a stream stage) is the cost of the app's
        // method that called it.
        let mut at = Vec::new();
        let app: Vec<Option<usize>> = frames
            .iter()
            .map(|f| {
                let class = f["method"]["type"]["name"].as_str().unwrap_or_default().replace('/', ".");
                let name = f["method"]["name"].as_str().unwrap_or_default().to_string();
                let cands = by_name.get(&(class, name))?;
                let line = f["lineNumber"].as_i64().unwrap_or(0) as u32;
                let within = |i: usize| methods[i].line <= line && line <= methods[i].end_line;
                let method = *cands.iter().find(|&&i| within(i)).unwrap_or(&cands[0]);
                if within(method) && !at.iter().any(|(seen, _)| *seen == method) {
                    at.push((method, line));
                }
                Some(method)
            })
            .collect();
        for place in at {
            *lines.entry(place).or_default() += 1;
        }
        credit(app, 1, &mut own, &mut incl);
    }
    ensure!(total > 0, "the flight recording has no samples: does the app run long enough (a second or more)?");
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
    let functions = keep
        .into_iter()
        .map(|i| {
            let whole = incl.get(&i).copied().unwrap_or(0);
            let mut row = hotspot(ctx, &methods[i], total as f64, wall, own.get(&i).copied().unwrap_or(0), whole);
            let own_lines = lines.iter().filter(|((method, _), _)| *method == i);
            row.lines = hottest(own_lines.map(|((_, line), n)| (*line, *n as f64)), whole as f64, total as f64);
            row
        })
        .collect();
    Ok(Profile { wall, base: ".".into(), functions, notes: Vec::new(), output: combined(&run), called: None })
}

// ------------------------------------------------------------------ editing the source

fn find_body(name: &str, hint: u32) -> impl Fn(&str) -> Option<usize> {
    let call = format!("{name}(");
    let spaced = format!("{name} (");
    move |text: &str| {
        native::body_line(text, hint, |l| {
            l.contains("static") && (l.contains(&call) || l.contains(&spaced)) && !l.trim_start().starts_with("//")
        })
    }
}

fn package_line(text: &str) -> String {
    text.lines().find(|l| l.trim_start().starts_with("package ")).map(|l| l.trim().to_string()).unwrap_or_default()
}

fn args_array(hs: &Hotspot) -> String {
    format!("new Object[]{{{}}}", hs.params.iter().map(|p| p.name.as_str()).collect::<Vec<_>>().join(", "))
}

fn ret(hs: &Hotspot) -> String {
    hs.returns.clone().unwrap_or_else(|| "Object".into())
}

fn record_prologue(hs: &Hotspot) -> String {
    let casts: Vec<String> = hs
        .params
        .iter()
        .enumerate()
        .map(|(i, p)| format!("({}) __faA[{i}]", p.annotation.as_deref().unwrap_or("Object")))
        .collect();
    format!(
        "if (!FastAnythingRec.inside) {{\n    @SuppressWarnings(\"unchecked\") {ret} __faR = ({ret}) FastAnythingRec.record({args}, __faA -> {name}({casts}));\n    return __faR;\n}}",
        ret = ret(hs),
        args = args_array(hs),
        name = hs.name,
        casts = casts.join(", "),
    )
}

pub fn record(ctx: &Ctx, program: &str, args: &[String], hs: &Hotspot, out: &Path, limit: usize) -> Result<Recording> {
    let file = ctx.root.join(&hs.file);
    let text = fs::read_to_string(&file).with_context(|| format!("reading {}", hs.file))?;
    let rec = REC.replace("/*PACKAGE*/", &package_line(&text)).replace("/*ID*/", &hs.id).replace("/*JSON*/", JSON);
    let patched = native::insert_in_body(
        &text,
        "//",
        &format!("recording {}", hs.id),
        &record_prologue(hs),
        find_body(&hs.name, hs.line),
    )?;
    let meta = out.with_extension("meta.json");
    let mut patches = Patches::new(ctx)?;
    patches.write(&native::sibling(&file, "FastAnythingRec.java")?, &rec)?;
    patches.write(&file, &patched)?;
    let run = output(
        app_command(program, args)
            .current_dir(&ctx.root)
            .env("FAST_ANYTHING_RECORD_OUT", out)
            .env("FAST_ANYTHING_RECORD_META", &meta)
            .env("FAST_ANYTHING_RECORD_LIMIT", limit.to_string())
            .env(DISABLE_ENV, "1")
            .stdin(Stdio::null()),
        program,
    );
    patches.restore()?;
    let run = run?;
    ensure!(run.status.success(), "the app failed while recording ({}):\n{}", run.status, tail(&combined(&run), 30));
    serde_json::from_str(&fs::read_to_string(&meta).context("the recorder wrote nothing")?)
        .context("reading the recording summary")
}

// ------------------------------------------------------------------ the crate

/// Rust type for a Java type.
pub fn rust_type(t: &str) -> Option<String> {
    let t = t.replace(' ', "").replace("java.util.", "").replace("java.lang.", "");
    Some(match t.as_str() {
        "int" | "Integer" => "i32".into(),
        "long" | "Long" => "i64".into(),
        "double" | "Double" => "f64".into(),
        "float" | "Float" => "f32".into(),
        "short" | "Short" => "i16".into(),
        "byte" | "Byte" => "i8".into(),
        "boolean" | "Boolean" => "bool".into(),
        "String" => "String".into(),
        _ if t.ends_with("[]") => format!("Vec<{}>", rust_type(&t[..t.len() - 2])?),
        _ => {
            let (raw, inner) = t.strip_suffix('>')?.split_once('<')?;
            match raw {
                "List" | "ArrayList" | "Collection" | "LinkedList" => format!("Vec<{}>", rust_type(inner)?),
                "Map" | "HashMap" | "LinkedHashMap" | "TreeMap" => {
                    format!("std::collections::HashMap<String, {}>", rust_type(inner.strip_prefix("String,")?)?)
                }
                _ => return None,
            }
        }
    })
}

pub const FLAVOR: Flavor = Flavor {
    lang: backend::Lang::Java,
    fence: "java",
    rust_type,
    default_json: |_| None,
    rules: &[
        "Java `int` is `i32` and wraps on overflow: use `wrapping_*` where the original can overflow. `long` is `i64`.",
        "Java Strings are UTF-16: `length()` and `charAt()` count UTF-16 units. If the code indexes strings, work on `encode_utf16()` (or take a fast path when `is_ascii()`).",
        "`/` and `%` on integers truncate toward zero, as in Rust. `Math.round` rounds half up: `(x + 0.5).floor()`.",
        "Arrays and Lists arrive as JSON arrays, Maps as objects with String keys.",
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

/// The Java release a Maven or Gradle build compiles for, when it says.
pub(crate) fn declared_release(root: &Path) -> Option<u32> {
    let num = |s: &str| -> Option<u32> {
        let digits: String =
            s.trim_start_matches(|c: char| !c.is_ascii_digit()).chars().take_while(char::is_ascii_digit).collect();
        digits.parse().ok().map(|n: u32| if n == 1 { 8 } else { n })
    };
    let mut found = Vec::new();
    for name in ["pom.xml", "build.gradle", "build.gradle.kts"] {
        let Ok(text) = fs::read_to_string(root.join(name)) else { continue };
        for key in [
            "<maven.compiler.release>",
            "<release>",
            "<maven.compiler.source>",
            "<source>",
            "JavaLanguageVersion.of(",
            "VERSION_",
            "release =",
            "release.set(",
            "jvmToolchain(",
        ] {
            for (i, _) in text.match_indices(key) {
                // a window of 12 characters, not bytes: the text after it may be non-ASCII
                let rest = &text[i + key.len()..];
                let end = rest.char_indices().nth(12).map_or(rest.len(), |(k, _)| k);
                if let Some(n) = num(&rest[..end]) {
                    found.push(n);
                }
            }
        }
    }
    found.into_iter().min()
}

pub fn enable(ctx: &Ctx, port: &Port) -> Result<()> {
    if let Some(release) = declared_release(&ctx.root).filter(|r| *r < 22) {
        bail!(
            "the build compiles for Java {release}; the Rust bridge uses the FFM API from Java 22. Raise the release to 22+ (or run the app as  java App.java)"
        );
    }
    let hs = hotspot_of(ctx, port)?;
    let file = ctx.root.join(&port.file);
    let text = fs::read_to_string(&file).with_context(|| format!("reading {}", port.file))?;
    let class = bridge_class(port);
    let (_, lib) = port.lang.artifact(&port.ext);
    let lib = util::forward_slashes(&ctx.lib_dir().join(lib));
    let imports: Vec<&str> =
        text.lines().map(str::trim).filter(|l| l.starts_with("import ") && !l.starts_with("import static ")).collect();
    let bridge = BRIDGE
        .replace("/*PACKAGE*/", &package_line(&text))
        .replace("/*IMPORTS*/", &imports.join("\n"))
        .replace("/*CLASS*/", &class)
        .replace("/*RET*/", &ret(hs))
        .replace("/*LIB*/", &serde_json::to_string(&lib)?)
        .replace("/*ID*/", &port.id)
        .replace("/*JSON*/", JSON);
    let prologue = format!(
        "if ({class}.ON) {{\n    @SuppressWarnings(\"unchecked\") {ret} __faR = ({ret}) {class}.call({args});\n    return __faR;\n}}",
        ret = ret(hs),
        args = args_array(hs),
    );
    let patched = native::insert_in_body(&text, "//", &port.id, &prologue, find_body(&port.func, hs.line))?;
    fs::write(native::sibling(&file, &format!("{class}.java"))?, bridge)?;
    fs::write(&file, patched).with_context(|| format!("writing {}", port.file))
}

pub fn disable(ctx: &Ctx, port: &Port) -> Result<()> {
    let file = ctx.root.join(&port.file);
    let text = fs::read_to_string(&file).with_context(|| format!("reading {}", port.file))?;
    fs::write(&file, native::strip_in_body(&text, "//", &port.id)).with_context(|| format!("writing {}", port.file))?;
    let bridge = native::sibling(&file, &format!("{}.java", bridge_class(port)))?;
    if bridge.exists() {
        fs::remove_file(bridge)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_an_android_module() {
        let root = std::env::temp_dir().join(format!("fa-java-android-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("desktop/src/main/kotlin")).unwrap();
        fs::write(root.join("desktop/build.gradle.kts"), "plugins { kotlin(\"jvm\") }\n").unwrap();
        assert_eq!(android_module(&root), None);

        fs::create_dir_all(root.join("app/src/main")).unwrap();
        fs::write(root.join("app/src/main/AndroidManifest.xml"), "<manifest/>\n").unwrap();
        assert_eq!(android_module(&root), Some(PathBuf::from("app")));
        fs::remove_file(root.join("app/src/main/AndroidManifest.xml")).unwrap();
        assert_eq!(android_module(&root), None);

        fs::write(root.join("app/build.gradle"), "plugins { id 'com.android.application' }\n").unwrap();
        assert_eq!(android_module(&root), Some(PathBuf::from("app")));
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn the_recorder_adds_edge_cases() {
        use serde_json::json;
        let has = |cmd: &str| Command::new(cmd).arg("-version").output().is_ok_and(|o| o.status.success());
        if !has("java") {
            eprintln!("no java on PATH, skipping");
            return;
        }
        let dir = std::env::temp_dir().join(format!("fa-java-edges-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let rec = REC.replace("/*PACKAGE*/", "").replace("/*ID*/", "Check.width").replace("/*JSON*/", JSON);
        fs::write(dir.join("FastAnythingRec.java"), rec).unwrap();
        // width throws on an emoji: inputs it throws on aren't fair tests and must be left out
        let check = r#"
            public class Check {
                static int width(String s, int[] xs) {
                    if (s.indexOf(0x1F44D) >= 0) throw new IllegalArgumentException("emoji");
                    return s.codePointCount(0, s.length()) + xs.length;
                }
                public static void main(String[] a) {
                    String s = "word ".repeat(40);
                    for (int k = 0; k < 3; k++) {
                        int[] xs = new int[20 + k];
                        FastAnythingRec.record(new Object[] {s, xs}, args -> width((String) args[0], (int[]) args[1]));
                    }
                }
            }
        "#;
        fs::write(dir.join("Check.java"), check).unwrap();
        let out = dir.join("rec.jsonl");
        let run = Command::new("java")
            .arg("Check.java")
            .current_dir(&dir)
            .env("FAST_ANYTHING_RECORD_OUT", &out)
            .env("FAST_ANYTHING_RECORD_META", dir.join("meta.json"))
            .output()
            .unwrap();
        let text = fs::read_to_string(&out).unwrap_or_default();
        let _ = fs::remove_dir_all(&dir);
        assert!(run.status.success(), "{}", String::from_utf8_lossy(&run.stderr));
        let edges: Vec<Value> = text
            .lines()
            .map(|l| serde_json::from_str::<Value>(l).unwrap())
            .filter(|c| c["derived"] == "edge")
            .collect();
        let has_arg = |want: &Value, i: usize| edges.iter().any(|c| &c["args"][i] == want);
        assert!(has_arg(&json!(""), 0) && has_arg(&json!([]), 1), "empty inputs: {text}");
        // non-ASCII text, added to the short version of the recorded input (64 characters, 8 items)
        let short: String = "word ".repeat(40).chars().take(64).collect();
        assert!(has_arg(&json!(format!("{short}\u{65e5}\u{672c}")), 0), "{text}");
        assert!(!text.contains('\u{1f44d}'), "an input the original throws on");
        assert!(edges.iter().any(|c| c["args"][1].as_array().is_some_and(|a| a.len() == 8 * 16)), "bigger arrays");
        assert!(edges.iter().any(|c| c["args"][1][0] == json!(-1)), "special numbers in arrays");
        assert!(edges.iter().all(|c| c["result"].is_i64()), "every edge has the original's answer");
        assert!(edges.len() <= 100);
    }

    #[test]
    fn nan_and_infinity_travel_tagged() {
        use serde_json::json;
        if !Command::new("java").arg("-version").output().is_ok_and(|o| o.status.success()) {
            eprintln!("no java on PATH, skipping");
            return;
        }
        let dir = std::env::temp_dir().join(format!("fa-java-floats-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let rec = REC.replace("/*PACKAGE*/", "").replace("/*ID*/", "Check.scale").replace("/*JSON*/", JSON);
        fs::write(dir.join("FastAnythingRec.java"), rec).unwrap();
        // the recorder, then the JSON the bridge uses, both ways (the port isn't built here)
        let check = r#"
            public class Check {
                static double[] scale(double[] xs, double k) {
                    double[] out = new double[xs.length];
                    for (int i = 0; i < xs.length; i++) out[i] = xs[i] * k;
                    return out;
                }
                public static void main(String[] a) {
                    FastAnythingRec.record(new Object[] {new double[] {1.5, Double.POSITIVE_INFINITY}, Double.NEGATIVE_INFINITY},
                        args -> scale((double[]) args[0], (double) args[1]));
                    FastAnythingRec.record(new Object[] {new double[] {0.0}, 2.0}, args -> scale((double[]) args[0], (double) args[1]));
                    Object back = FastAnythingRec.Json.parse(
                        "{\"a\":[1.5,{\"$float\":\"NaN\"},{\"$float\":\"Infinity\"},{\"$float\":\"-Infinity\"}],\"b\":{\"$float\":\"x\"},\"c\":{}}");
                    System.out.println(FastAnythingRec.Json.enc(back));
                    Object xs = FastAnythingRec.Json.convert(((java.util.Map<?, ?>) back).get("a"), double[].class);
                    System.out.println(java.util.Arrays.toString((double[]) xs));
                    System.out.println(FastAnythingRec.Json.enc(new Object[] {Float.NaN, -0.0, Float.NEGATIVE_INFINITY}));
                }
            }
        "#;
        fs::write(dir.join("Check.java"), check).unwrap();
        let out = dir.join("rec.jsonl");
        let run = Command::new("java")
            .arg("Check.java")
            .current_dir(&dir)
            .env("FAST_ANYTHING_RECORD_OUT", &out)
            .env("FAST_ANYTHING_RECORD_META", dir.join("meta.json"))
            .output()
            .unwrap();
        let text = fs::read_to_string(&out).unwrap_or_default();
        let _ = fs::remove_dir_all(&dir);
        let stdout = String::from_utf8_lossy(&run.stdout);
        assert!(run.status.success(), "{stdout}{}", String::from_utf8_lossy(&run.stderr));
        let calls: Vec<Value> = text.lines().map(|l| serde_json::from_str::<Value>(l).unwrap()).collect();
        assert_eq!(
            calls.iter().find(|c| c.get("derived").is_none()),
            Some(&json!({"args": [[1.5, {"$float": "Infinity"}], {"$float": "-Infinity"}],
                         "result": [{"$float": "-Infinity"}, {"$float": "-Infinity"}]})),
            "{text}"
        );
        // and NaN and infinity are edge cases now that they can be passed
        let edge = |want: &str| calls.iter().any(|c| c["derived"] == "edge" && c["args"][1] == json!({"$float": want}));
        assert!(edge("NaN") && edge("Infinity") && edge("-Infinity"), "{text}");
        let lines: Vec<&str> = stdout.lines().collect();
        assert_eq!(
            lines,
            [
                r#"{"a":[1.5,{"$float":"NaN"},{"$float":"Infinity"},{"$float":"-Infinity"}],"b":{"$float":"x"},"c":{}}"#,
                "[1.5, NaN, Infinity, -Infinity]",
                r#"[{"$float":"NaN"},-0.0,{"$float":"-Infinity"}]"#,
            ]
        );
    }

    #[test]
    fn varargs_are_portable_as_arrays() {
        if !Command::new("java").arg("-version").output().is_ok_and(|o| o.status.success()) {
            eprintln!("no java on PATH, skipping");
            return;
        }
        let dir = std::env::temp_dir().join(format!("fa-java-varargs-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let app = "public class App {\n    static int total(int scale, int... xs) {\n        int s = 0;\n        for (int x : xs) s += x * scale;\n        return s;\n    }\n\n    static int count(String... words) {\n        return words.length;\n    }\n\n    public static void main(String[] args) {\n        System.out.println(total(2, 1, 2, 3) + count(\"a\", \"b\"));\n    }\n}\n";
        fs::write(dir.join("App.java"), app).unwrap();
        let ctx = Ctx::open(&dir).unwrap();
        let found = describe(&ctx, "java", &[dir.join("App.java")]);
        let _ = fs::remove_dir_all(&dir);
        let found = found.unwrap();
        for (name, types) in [("total", vec!["int", "int[]"]), ("count", vec!["String[]"])] {
            let m = found.iter().find(|m| m.name == name).unwrap();
            assert!(m.blockers.is_empty(), "{name}: {:?}", m.blockers);
            assert_eq!(m.params.iter().map(|p| p.annotation.as_deref().unwrap()).collect::<Vec<_>>(), types);
        }
    }

    #[test]
    fn only_increments_and_decrements_write_a_static_field() {
        if !Command::new("java").arg("-version").output().is_ok_and(|o| o.status.success()) {
            eprintln!("no java on PATH, skipping");
            return;
        }
        let dir = std::env::temp_dir().join(format!("fa-java-unary-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let app = "public class App {\n    static final int MASK = 0xFF;\n    static final boolean DEBUG = false;\n    static final double EPS = 1e-9;\n    static int counter;\n\n    static int mix(int x) {\n        int s = 0;\n        for (int i = 0; i < x; i++) {\n            if (!DEBUG) s += (x ^ i) & ~MASK;\n            s += (int) -EPS + (+MASK);\n        }\n        return s;\n    }\n\n    static int bump(int x) {\n        counter++;\n        return x + counter;\n    }\n\n    static int drop(int x) {\n        return x - --counter;\n    }\n\n    public static void main(String[] args) {\n        System.out.println(mix(3) + bump(1) + drop(1));\n    }\n}\n";
        fs::write(dir.join("App.java"), app).unwrap();
        let ctx = Ctx::open(&dir).unwrap();
        let found = describe(&ctx, "java", &[dir.join("App.java")]);
        let _ = fs::remove_dir_all(&dir);
        let found = found.unwrap();
        let by = |n: &str| found.iter().find(|m| m.name == n).unwrap();
        // reading a field (!DEBUG, ~MASK, -EPS, +MASK) isn't writing it
        assert!(by("mix").blockers.is_empty(), "{:?}", by("mix").blockers);
        for name in ["bump", "drop"] {
            assert!(by(name).blockers.contains(&"writes static fields".to_string()), "{name}: {:?}", by(name).blockers);
        }
    }

    #[test]
    fn a_recording_path_with_spaces_reaches_the_jvm_whole() {
        let record = recording_option(Path::new("C:\\Users\\First Last\\app\\.fast\\jfr"), ",duration=5s");
        assert_eq!(
            record,
            "-XX:StartFlightRecording:filename=C:/Users/First Last/app/.fast/jfr/%p.jfr,settings=profile,duration=5s"
        );
        assert_eq!(tool_options("", &record), format!("\"{record}\" -Xlog:jfr+startup=error"));
        assert_eq!(tool_options("-Xmx1g", &record), format!("-Xmx1g \"{record}\" -Xlog:jfr+startup=error"));

        if !Command::new("java").arg("-version").output().is_ok_and(|o| o.status.success()) {
            eprintln!("no java on PATH, skipping");
            return;
        }
        // a build hands the options to its JVMs in JAVA_TOOL_OPTIONS, where a space splits an option
        let dir = std::env::temp_dir().join(format!("fa-java sp ace-test-{}", std::process::id())).join("jfr");
        fs::create_dir_all(&dir).unwrap();
        let run = Command::new("java")
            .arg("-version")
            .env("JAVA_TOOL_OPTIONS", tool_options("", &recording_option(&dir, "")))
            .output()
            .unwrap();
        let written = recordings_written(&dir);
        let _ = fs::remove_dir_all(dir.parent().unwrap());
        let said = format!("{}{}", String::from_utf8_lossy(&run.stdout), String::from_utf8_lossy(&run.stderr));
        assert!(run.status.success(), "{said}");
        assert!(written, "no recording in the folder with spaces: {said}");
    }

    #[test]
    fn callers_far_above_the_hot_leaf_are_credited_in_a_path_with_spaces() {
        if !Command::new("java").arg("-version").output().is_ok_and(|o| o.status.success()) {
            eprintln!("no java on PATH, skipping");
            return;
        }
        let tmp = std::env::temp_dir();
        // macOS's temp folder is behind a symlink; the profile has the real paths
        let tmp = if cfg!(windows) { tmp } else { tmp.canonicalize().unwrap() };
        let dir = tmp.join(format!("fa-java deep test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        // total sits 13 frames above the loop that burns the time: jfr print's own default keeps 5
        let app = "public class App {\n    static long leaf(int n) {\n        long s = 0;\n        for (int i = 0; i < n; i++) s += (long) i * i % 7;\n        return s;\n    }\n\n    static long down(int d, int n) {\n        return d == 0 ? leaf(n) : down(d - 1, n);\n    }\n\n    static long total(int n) {\n        return down(12, n);\n    }\n\n    public static void main(String[] args) {\n        long end = System.nanoTime() + 2_000_000_000L, sink = 0;\n        while (System.nanoTime() < end) sink += total(1_000_000);\n        System.out.println(sink);\n    }\n}\n";
        fs::write(dir.join("App.java"), app).unwrap();
        let ctx = Ctx::open(&dir).unwrap();
        let p = profile(&ctx, "java", &["App.java".into()], None);
        let _ = fs::remove_dir_all(&dir);
        let p = p.unwrap();
        let cum = |n: &str| p.functions.iter().find(|f| f.name == n).map_or(0.0, |f| f.cumtime);
        assert!(cum("total") > 0.0, "{:?}", p.functions.iter().map(|f| (&f.name, f.cumtime)).collect::<Vec<_>>());
        assert!(cum("total") >= cum("leaf") * 0.5, "total {} leaf {}", cum("total"), cum("leaf"));
    }

    #[test]
    fn duration_stops_an_app_that_runs_until_closed() {
        if !Command::new("java").arg("-version").output().is_ok_and(|o| o.status.success()) {
            eprintln!("no java on PATH, skipping");
            return;
        }
        let tmp = std::env::temp_dir();
        // macOS's temp folder is behind a symlink; the profile has the real paths
        let tmp = if cfg!(windows) { tmp } else { tmp.canonicalize().unwrap() };
        let dir = tmp.join(format!("fa-java-duration-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        // a server's shape: work, forever
        let app = "public class App {\n    static long work(int n) {\n        long s = 0;\n        for (int i = 0; i < n; i++) s += (long) i * i % 7;\n        return s;\n    }\n\n    public static void main(String[] args) throws Exception {\n        long sink = 0;\n        while (true) {\n            sink += work(20_000_000);\n            Thread.sleep(1);\n        }\n    }\n}\n";
        fs::write(dir.join("App.java"), app).unwrap();
        let ctx = Ctx::open(&dir).unwrap();
        let started = Instant::now();
        // the window starts with the JVM, and `java App.java` compiles the source inside it: that
        // takes longer on Windows and on macOS runners, and on a busy Linux runner a 3 s window ended before
        // the JVM had sampled anything
        let window = if cfg!(target_os = "linux") { 6.0 } else { 8.0 };
        let p = profile(&ctx, "java", &["App.java".into()], Some(window));
        let took = started.elapsed().as_secs_f64();
        let _ = fs::remove_dir_all(&dir);
        let p = p.unwrap();
        assert!(p.functions.iter().any(|f| f.name == "work" && f.cumtime > 0.0), "{:?}", p.functions);
        assert!(took < window + 20.0, "{took}");
    }

    #[test]
    fn java_types_map_to_rust() {
        assert_eq!(rust_type("int[][]").as_deref(), Some("Vec<Vec<i32>>"));
        assert_eq!(rust_type("List<String>").as_deref(), Some("Vec<String>"));
        assert_eq!(
            rust_type("Map<String, List<Double>>").as_deref(),
            Some("std::collections::HashMap<String, Vec<f64>>")
        );
        assert_eq!(rust_type("Point"), None);
        assert_eq!(
            entry(&["-Xmx1g".into(), "-cp".into(), "x".into(), "App.java".into(), "a".into()]).unwrap(),
            "App.java"
        );
        assert!(entry(&["-jar".into(), "app.jar".into()]).is_err());
        assert!(is_java("C:\\jdk\\bin\\java.exe") && !is_java("javac"));
        assert_eq!(runner("mvn"), Some(Runner::Maven));
        assert_eq!(runner("./gradlew"), Some(Runner::Gradle));
        assert_eq!(runner("gradlew.bat"), Some(Runner::Gradle));
        let dir = std::env::temp_dir().join("fa-release-test");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("pom.xml"),
            "<properties><maven.compiler.release>17</maven.compiler.release></properties>",
        )
        .unwrap();
        assert_eq!(declared_release(&dir), Some(17));
        std::fs::write(dir.join("pom.xml"), "<project/>").unwrap();
        std::fs::write(dir.join("build.gradle.kts"), "tasks.withType<JavaCompile> { options.release = 25 }").unwrap();
        assert_eq!(declared_release(&dir), Some(25));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_build_file_with_non_ascii_text_still_declares_its_release() {
        let dir = std::env::temp_dir().join(format!("fa-release-utf8-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        // the 12 bytes after the key end inside the second character of the comment
        fs::write(dir.join("build.gradle.kts"), "kotlin { jvmToolchain(17) // \u{4f7f}\u{7528}JDK17 }").unwrap();
        let release = declared_release(&dir);
        fs::write(
            dir.join("build.gradle.kts"),
            "kotlin { jvmToolchain(\u{4f7f}\u{7528}\u{4f7f}\u{7528}\u{4f7f}\u{7528}) }",
        )
        .unwrap();
        let none = declared_release(&dir);
        let _ = fs::remove_dir_all(&dir);
        assert_eq!(release, Some(17));
        assert_eq!(none, None);
    }
}
