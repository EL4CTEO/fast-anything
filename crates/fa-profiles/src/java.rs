//! Java backend: apps run as  java App.java  (source-file mode, multi-file since Java 22) or through
//! their build. Profiled with Java Flight Recorder and read with javac's own parser: nothing to
//! install beyond a JDK 22+.

mod waits;

use crate::backend::{Profile, Wait, WaitKind};
use crate::called::{COLLECTOR, Called, IDLE};
use crate::hotspot::{Hotspot, hottest};
use crate::measurement::Ctx;
use crate::python::DISABLE_ENV;
use crate::ticks::{Seen, Tally};
use crate::util::{self, combined, output, tail};
use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use waits::{Asked, NATIVE, Recorded, Run, START, classify};

const DESCRIBE: &str = include_str!("java/Describe.java");
const RECORDING: &str = include_str!("java/Recording.java");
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
        version >= 17,
        "Java 17 or newer is needed (found {version}): older ones record too little of what a program waits for"
    );
    let exe = Path::new(&home).join("bin").join(if cfg!(windows) { "java.exe" } else { "java" });
    Ok(exe.to_string_lossy().into_owned())
}

/// The source file in  java [options] App.java [args]. None for a jar or a class that is already compiled.
fn entry(args: &[String]) -> Option<&str> {
    let mut i = 0;
    while i < args.len() && args[i].starts_with('-') {
        i += if VALUE_OPTS.contains(&args[i].as_str()) { 2 } else { 1 };
    }
    args.get(i).filter(|f| f.ends_with(".java")).map(String::as_str)
}

/// Whether the command runs classes that were compiled, and no source file.
pub(crate) fn compiled(command: &[String]) -> bool {
    runner(&command[0]) != Some(Runner::Source) || entry(&command[1..]).is_none()
}

/// The app's sources: the folder of the source file, every src/main/java of a build, or all of the project.
pub(crate) fn sources(root: &Path, program: &str, args: &[String]) -> Result<Vec<PathBuf>> {
    if runner(program) == Some(Runner::Source) {
        let folder = entry(args).and_then(|file| Some(root.join(file).parent()?.to_path_buf()));
        return Ok(source_files(&folder.unwrap_or_else(|| root.to_path_buf())));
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
    pub blockers: Vec<String>,
    pub calls: Vec<String>,
}

pub(crate) fn describe(ctx: &Ctx, java: &str, files: &[PathBuf]) -> Result<Vec<Method>> {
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
    profile_with(ctx, program, args, duration, |java| {
        let files = sources(&ctx.root, program, args)?;
        ensure!(!files.is_empty(), "no Java sources in this project, so its methods can't be named");
        describe(ctx, java, &files)
    })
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
const QUIET_STARTUP: &str = "-Xlog:jfr+startup=error,jfr+start=error";

/// What is recorded besides the defaults of `profile`: every read and write, and waits from a millisecond on. Its
/// own limits leave out what takes under 10 ms, and from Java 25 on most reads of a file.
const EVENTS: &str = "jdk.ExecutionSample#period=5ms,jdk.NativeMethodSample#period=5ms,jdk.ThreadSleep#threshold=1ms,\
    jdk.JavaMonitorEnter#threshold=1ms,jdk.JavaMonitorWait#threshold=1ms,jdk.ThreadPark#threshold=1ms,\
    jdk.FileRead#threshold=0ms,jdk.FileWrite#threshold=0ms,jdk.SocketRead#threshold=1ms,\
    jdk.SocketWrite#threshold=1ms,jdk.FileRead#throttle=off,jdk.FileWrite#throttle=off";

/// The option that starts Flight Recorder. In a folder every JVM names a file of its own.
fn recording_option(to: &Path, window: &str) -> String {
    format!("-XX:StartFlightRecording:filename={},settings=profile{window},{EVENTS}", util::forward_slashes(to))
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
    // a console app on Windows can't be asked to close: with --duration its recording ends, and is written, on
    // its own. Java 17 then writes it only to a file that is named
    let window = duration.filter(|_| cfg!(windows)).map(|d| format!(",duration={}s", d.ceil() as u64));
    let to = if window.is_some() && !build { jfr_dir.join("app.jfr") } else { jfr_dir.clone() };
    let record = recording_option(&to, &window.unwrap_or_default());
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
    let recorded = read_recordings(ctx, &java, &jfr_dir)?;
    let methods = describe(&java)?;
    rows(ctx, &recorded, &methods, wall)
}

fn read_recordings(ctx: &Ctx, java: &str, dir: &Path) -> Result<Recorded> {
    let (script, out) = (ctx.fast.join("Recording.java"), ctx.fast.join("java-recording.json"));
    fs::write(&script, RECORDING)?;
    let run =
        output(Command::new(java).arg(&script).arg(dir).arg(&out).current_dir(&ctx.root).stdin(Stdio::null()), "java")?;
    ensure!(run.status.success(), "reading the flight recording failed:\n{}", tail(&combined(&run), 20));
    let recorded: Recorded = serde_json::from_slice(&fs::read(&out)?).context("parsing the flight recording")?;
    if let (true, Some(said)) = (recorded.runs.is_empty(), recorded.unreadable.first()) {
        bail!("reading the flight recording failed:\n{said}");
    }
    ensure!(!recorded.runs.is_empty(), "no flight recording was written: did a JVM run the app?");
    Ok(recorded)
}

/// Finds the method of the app a frame stands for. A lambda, an anonymous class or a coroutine is compiled under a
/// name of its own: its line says which method it is written in.
fn resolver(methods: &[Method]) -> impl Fn(&str) -> Option<(usize, u32)> {
    let outer = |class: &str| class.split('$').next().unwrap_or(class).to_owned();
    let mut by_name: HashMap<(&str, &str), Vec<usize>> = HashMap::new();
    let mut by_file: HashMap<String, Vec<usize>> = HashMap::new();
    for (i, m) in methods.iter().enumerate() {
        by_name.entry((&m.class, &m.name)).or_default().push(i);
        by_file.entry(outer(&m.class)).or_default().push(i);
    }
    move |frame| {
        let (class, method, line) = waits::parts(frame);
        let within = |i: &usize| methods[*i].line <= line && line <= methods[*i].end_line;
        let named = by_name.get(&(class, method)).map(Vec::as_slice).unwrap_or_default();
        if let Some(i) = named.iter().copied().find(within) {
            return Some((i, line));
        }
        let length = |i: &usize| methods[*i].end_line - methods[*i].line;
        let inside = by_file.get(&outer(class))?.iter().copied().filter(within).min_by_key(length);
        inside.map(|i| (i, line)).or_else(|| named.first().map(|i| (*i, 0)))
    }
}

/// The library a frame is of. What everything is made of, texts and lists of the language, says nothing by its name.
fn library(frame: &str) -> Option<String> {
    let (class, ..) = waits::parts(frame);
    let package = class.rsplit_once('.')?.0;
    let own = ["java.lang", "java.util", "java.io", "jdk.", "sun.", "kotlin", "kotlin.collections", "kotlin.jvm"];
    let plain = own.iter().any(|p| package == *p || p.ends_with('.') && package.starts_with(p))
        || ["java.lang.", "kotlin.jvm."].iter().any(|p| package.starts_with(p));
    (!plain).then(|| package.split('.').take(3).collect::<Vec<_>>().join("."))
}

fn rows(ctx: &Ctx, recorded: &Recorded, methods: &[Method], wall: f64) -> Result<Profile> {
    let resolve = resolver(methods);
    let own: Vec<Option<(usize, u32)>> = recorded.frames.iter().map(|f| resolve(f)).collect();
    let of_app = |run: &&Run| run.spans.iter().any(|s| recorded.stacks[s.4].iter().any(|f| own[*f].is_some()));
    // A build starts JVMs of its own. The app is the one most of its methods were seen in.
    let run = recorded.runs.iter().filter(of_app).max_by(|a, b| a.seconds.total_cmp(&b.seconds)).context(
        "no sample landed in the app's own methods: does it run long enough (a second or more), and are its sources in this project?",
    )?;
    let mut asked: BTreeMap<(WaitKind, usize, u32), Asked> = BTreeMap::new();
    let mut sources: HashMap<&Path, String> = HashMap::new();
    let seen: Vec<Seen> = run
        .spans
        .iter()
        .map(|span| {
            let stack = &recorded.stacks[span.4];
            let mut app: Vec<(usize, u32)> = Vec::new();
            for &(method, mut line) in stack.iter().filter_map(|f| own[*f].as_ref()) {
                if span.0 == waits::ENTER && app.is_empty() {
                    let path = methods[method].path.as_path();
                    let text = sources.entry(path).or_insert_with(|| fs::read_to_string(path).unwrap_or_default());
                    line = waits::entered(text, line, methods[method].line);
                }
                if !app.iter().any(|(known, _)| *known == method) {
                    app.push((method, line));
                }
            }
            let Some(below) = stack.iter().position(|f| own[*f].is_some()) else {
                return Seen { app, ..Seen::default() };
            };
            let calls: Vec<&str> = stack[..below].iter().map(|f| recorded.frames[*f].as_str()).collect();
            let at = app.first().map(|&(method, line)| (method, if line > 0 { line } else { methods[method].line }));
            let wait = if span.0 == START { Some(WaitKind::Process) } else { classify(span.0, &calls, span.5 >= 0) };
            if let (Some(kind), Some((method, line))) = (wait, at)
                && (span.0 == START || span.0 == waits::READ && span.5 >= 0 && span.6 == 1)
            {
                let site = asked.entry((kind, method, line)).or_default();
                site.count += 1;
                *site.things.entry(span.5).or_default() += 1;
            }
            // a wait that says nothing must not count as computing
            let idle = span.0 > NATIVE && wait.is_none();
            Seen { app, at, wait, idle }
        })
        .collect();
    let mut ticks = waits::ticks(run);
    // Until its own code runs, a JVM starts, and with `java App.java` also compiles.
    let started = ticks.iter().position(|t| t.samples.iter().any(|(_, s)| !seen[*s].app.is_empty())).unwrap_or(0);
    let starting: f64 = ticks.drain(..started).map(|t| t.weight).sum();
    let Tally { own: mine, total, lines, waits: waited, ran } = crate::ticks::tally(&ticks, &seen, wall);
    ensure!(
        !total.is_empty(),
        "no sample landed in the app's own methods: does it run long enough (a second or more)?"
    );
    let mut keep: Vec<usize> = total.keys().copied().collect();
    for i in keep.clone() {
        let m = &methods[i];
        let helper = |(_, h): &(usize, &Method)| h.class == m.class && m.calls.contains(&h.name);
        keep.extend(methods.iter().enumerate().filter(helper).map(|(j, _)| j));
    }
    keep.sort_unstable();
    keep.dedup();
    let functions: Vec<Hotspot> = keep
        .iter()
        .map(|&i| {
            let m = &methods[i];
            let spent = |of: &BTreeMap<usize, f64>| of.get(&i).copied().unwrap_or(0.0).min(wall);
            let cumtime = spent(&total);
            let at = lines.range((i, 1)..=(i, u32::MAX)).map(|(&(_, line), &s)| (line, s));
            Hotspot {
                file: rel(ctx, &m.path),
                line: m.line,
                end_line: m.end_line,
                name: m.name.clone(),
                qualname: m.name.clone(),
                kind: "function".into(),
                tottime: spent(&mine),
                cumtime,
                lines: hottest(at, cumtime, wall),
                blockers: m.blockers.clone(),
                calls: m.calls.clone(),
                owner: Some(m.owner.clone()),
                ..Hotspot::default()
            }
        })
        .collect();
    let bare = |f: &str| f.rsplit_once(':').map_or(0, |(name, _)| name.len());
    let stack = |s: usize| recorded.stacks[run.spans[s].4].iter().map(|f| recorded.frames[*f].as_str());
    // A frame is told once, whatever its line: its first line says which method it is.
    let place: HashMap<&str, usize> = (recorded.frames.iter().zip(&own).rev())
        .filter_map(|(f, own)| Some((&f[..bare(f)], keep.binary_search(&own.as_ref()?.0).ok()?)))
        .collect();
    let mut called = Called::new(
        ran.iter().map(|(&s, &seconds)| (seconds, stack(s).map(|f| &f[..bare(f)]).collect())),
        &functions,
        |frame| place.get(frame).copied(),
        library,
    );
    let busy = ran.values().sum::<f64>();
    let up: f64 = ticks.iter().map(|t| t.weight).sum();
    let collecting = run.collecting.min((up - busy).max(0.0));
    called.add(COLLECTOR, collecting);
    called.add(IDLE, up - busy - collecting);
    called.add("(start of the runtime)", (wall - up).max(starting));
    let waits = waited
        .into_iter()
        .map(|((kind, i, line), seconds)| {
            let site = asked.get(&(kind, i, line));
            let program = site.filter(|s| kind == WaitKind::Process && s.things.len() == 1);
            let command = program.and_then(|s| recorded.paths.get(usize::try_from(*s.things.keys().next()?).ok()?));
            Wait {
                kind,
                file: rel(ctx, &methods[i].path),
                name: methods[i].name.clone(),
                line,
                seconds: seconds.min(wall),
                count: site.map(|s| s.count),
                distinct: site.map(|s| s.things.len() as u64),
                what: command.and_then(|c| util::program_stem(c.split_whitespace().next()?).into()),
            }
        })
        .collect();
    Ok(Profile { wall, functions, notes: Vec::new(), called: Some(called), waits })
}

// ------------------------------------------------------------------ editing the source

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
    fn only_increments_and_decrements_write_a_static_field() {
        if !Command::new("java").arg("-version").output().is_ok_and(|o| o.status.success()) {
            eprintln!("no java on PATH, skipping");
            return;
        }
        let dir = std::env::temp_dir().join(format!("fa-java-unary-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let app = "public class App {\n    static final int MASK = 0xFF;\n    static final boolean DEBUG = false;\n    static final double EPS = 1e-9;\n    static int counter;\n\n    static int mix(int x) {\n        int s = 0;\n        for (int i = 0; i < x; i++) {\n            if (!DEBUG) s += (x ^ i) & ~MASK;\n            s += (int) -EPS + (+MASK);\n        }\n        return s;\n    }\n\n    static int bump(int x) {\n        counter++;\n        return x + counter;\n    }\n\n    static int drop(int x) {\n        return x - --counter;\n    }\n\n    public static void main(String[] args) {\n        System.out.println(mix(3) + bump(1) + drop(1));\n    }\n}\n";
        fs::write(dir.join("App.java"), app).unwrap();
        let ctx = Ctx::new(&dir).unwrap();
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
            format!(
                "-XX:StartFlightRecording:filename=C:/Users/First Last/app/.fast/jfr,settings=profile,duration=5s,{EVENTS}"
            )
        );
        assert_eq!(tool_options("", &record), format!("\"{record}\" -Xlog:jfr+startup=error,jfr+start=error"));
        assert_eq!(
            tool_options("-Xmx1g", &record),
            format!("-Xmx1g \"{record}\" -Xlog:jfr+startup=error,jfr+start=error")
        );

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
        let ctx = Ctx::new(&dir).unwrap();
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
        let ctx = Ctx::new(&dir).unwrap();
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
}
