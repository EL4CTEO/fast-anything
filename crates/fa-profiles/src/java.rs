//! Java backend: apps run as  java App.java  (source-file mode, multi-file since Java 22) or through
//! their build. Profiled with Java Flight Recorder and read with javac's own parser: nothing to
//! install beyond a JDK 22+.

use crate::backend::Profile;
use crate::hotspot::{Hotspot, credit, hottest};
use crate::measurement::Ctx;
use crate::python::DISABLE_ENV;
use crate::util::{self, FastMap, combined, output, tail};
use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const DESCRIBE: &str = include_str!("java/Describe.java");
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
    pub blockers: Vec<String>,
    pub calls: Vec<String>,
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
        kind: "function".into(),
        tottime: own as f64 / total * wall,
        cumtime: incl as f64 / total * wall,
        blockers: m.blockers.clone(),
        calls: m.calls.clone(),
        owner: Some(m.owner.clone()),
        ..Hotspot::default()
    }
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
    let mut by_name: FastMap<(&str, &str), Vec<usize>> = FastMap::default();
    let mut by_class: FastMap<&str, Vec<usize>> = FastMap::default();
    for (i, m) in methods.iter().enumerate() {
        by_name.entry((m.class.as_str(), m.name.as_str())).or_default().push(i);
        by_class.entry(m.class.as_str()).or_default().push(i);
    }
    let (mut total, mut own, mut incl) = (0u64, FastMap::<usize, u64>::default(), FastMap::<usize, u64>::default());
    let mut lines = FastMap::<(usize, u32), u64>::default();
    let mut class_buf = String::new();
    let mut at: Vec<(usize, u32)> = Vec::new();
    let mut app: Vec<Option<usize>> = Vec::new();
    for ev in &events {
        let Some(frames) = ev["values"]["stackTrace"]["frames"].as_array() else { continue };
        if frames.is_empty() {
            continue;
        }
        total += 1;
        // A sample that stopped inside the JDK (ArrayList.contains, a stream stage) is the cost of the app's
        // method that called it.
        at.clear();
        app.clear();
        for f in frames {
            let raw_class = f["method"]["type"]["name"].as_str().unwrap_or_default();
            let class: &str = if raw_class.contains('/') {
                class_buf.clear();
                class_buf.extend(raw_class.chars().map(|c| if c == '/' { '.' } else { c }));
                class_buf.as_str()
            } else {
                raw_class
            };
            let name = f["method"]["name"].as_str().unwrap_or_default();
            let Some(cands) = by_name.get(&(class, name)) else {
                app.push(None);
                continue;
            };
            let line = f["lineNumber"].as_i64().unwrap_or(0) as u32;
            let within = |i: usize| methods[i].line <= line && line <= methods[i].end_line;
            let method = *cands.iter().find(|&&i| within(i)).unwrap_or(&cands[0]);
            if within(method) && !at.iter().any(|(seen, _)| *seen == method) {
                at.push((method, line));
            }
            app.push(Some(method));
        }
        for &place in &at {
            *lines.entry(place).or_default() += 1;
        }
        credit(app.iter().copied(), 1, &mut own, &mut incl);
    }
    ensure!(total > 0, "the flight recording has no samples: does the app run long enough (a second or more)?");
    let mut keep: Vec<usize> = incl.keys().copied().collect();
    let helpers: Vec<usize> = keep
        .iter()
        .flat_map(|&i| {
            let m = &methods[i];
            by_class
                .get(m.class.as_str())
                .into_iter()
                .flatten()
                .filter(|&&j| m.calls.contains(&methods[j].name))
                .copied()
        })
        .collect();
    keep.extend(helpers);
    keep.sort_unstable();
    keep.dedup();
    let mut lines_by_method: Vec<Vec<(u32, f64)>> = vec![Vec::new(); methods.len()];
    for ((method, line), n) in lines {
        lines_by_method[method].push((line, n as f64));
    }
    let total_f = total as f64;
    let functions = keep
        .into_iter()
        .map(|i| {
            let whole = incl.get(&i).copied().unwrap_or(0);
            let mut row = hotspot(ctx, &methods[i], total_f, wall, own.get(&i).copied().unwrap_or(0), whole);
            let own_lines = std::mem::take(&mut lines_by_method[i]);
            row.lines = hottest(own_lines, whole as f64, total_f);
            row
        })
        .collect();
    Ok(Profile { wall, functions, notes: Vec::new(), called: None, waits: Vec::new() })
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
