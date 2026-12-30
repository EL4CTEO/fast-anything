//! Scala on the JVM: the workload runs as it is, with Flight Recorder switched on through
//! `JAVA_TOOL_OPTIONS`, and the samples are matched to the objects and classes of the sources.

use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// The Scala files under `root`.
pub fn sources(root: &Path) -> Vec<String> {
    super::sources(root, &["scala", "sc"])
}

/// Which file defines each object, class or trait, and the top-level methods of a file
/// (compiled into `file$package`).
fn owners(root: &Path) -> HashMap<String, String> {
    let mut owners = HashMap::new();
    for file in sources(root) {
        let text = std::fs::read_to_string(root.join(&file)).unwrap_or_default();
        // A sentence in a comment may say "class" too.
        let mut words = text
            .lines()
            .filter(|line| !["//", "/*", "*"].iter().any(|mark| line.trim_start().starts_with(mark)))
            .flat_map(|line| line.split(|c: char| !(c.is_alphanumeric() || c == '_')))
            .filter(|w| !w.is_empty());
        while let Some(word) = words.next() {
            if matches!(word, "object" | "class" | "trait" | "enum")
                && let Some(name) = words.next()
            {
                owners.insert(name.to_string(), file.clone());
            }
        }
        let stem = Path::new(&file).file_stem().unwrap_or_default().to_string_lossy().into_owned();
        owners.insert(format!("{stem}$package"), file);
    }
    owners
}

/// The method as written: lambdas and loop bodies compile to `name$$anonfun$1` (Scala 3) or
/// `$anonfun$name$1` (Scala 2).
fn written(method: &str) -> &str {
    let name = method.strip_prefix("$anonfun$").unwrap_or(method);
    name.split('$').next().unwrap_or(name)
}

/// The line that declares `def name`, when the file has one such line: samples only say where
/// inside the body the time went.
fn declared(text: &str, name: &str) -> Option<u64> {
    let mut lines = text.lines().enumerate().filter(|(_, line)| {
        line.split("def ").skip(1).any(|after| {
            after.strip_prefix(name).is_some_and(|rest| !rest.starts_with(|c: char| c.is_alphanumeric() || c == '_'))
        })
    });
    let first = lines.next()?.0 as u64 + 1;
    lines.next().is_none().then_some(first)
}

/// A tool of the JDK: beside the `java` the workload names, in `JAVA_HOME`, or on the `PATH`.
fn java_tool(name: &str, program: &str, root: &Path) -> PathBuf {
    let file = if cfg!(windows) { format!("{name}.exe") } else { name.to_string() };
    let named = Path::new(program).parent().map(|bin| root.join(bin).join(&file)).filter(|p| p.is_file());
    let beside = std::env::var_os("JAVA_HOME").map(|home| PathBuf::from(home).join("bin").join(&file));
    let on_path = std::env::var_os("PATH")
        .and_then(|path| std::env::split_paths(&path).map(|p| p.join(&file)).find(|p| p.is_file()));
    let named = named.filter(|_| Path::new(program).components().count() > 1);
    named.or(beside.filter(|p| p.is_file())).or(on_path).unwrap_or_else(|| PathBuf::from(file))
}

// What is read of `jfr print --json`, which says far more about every frame.
#[derive(Deserialize)]
struct Printed {
    recording: Recording,
}
#[derive(Deserialize)]
struct Recording {
    events: Vec<Event>,
}
#[derive(Deserialize)]
struct Event {
    values: Sample,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Sample {
    stack_trace: Option<Stack>,
}
#[derive(Deserialize)]
struct Stack {
    frames: Vec<Frame>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Frame {
    method: Method,
    line_number: Option<i64>,
}
#[derive(Deserialize)]
struct Method {
    name: String,
    #[serde(rename = "type")]
    class: Class,
}
#[derive(Deserialize)]
struct Class {
    name: String,
}

pub fn profile(argv: &[String], root: &Path, envs: Vec<(String, String)>, limit: Duration) -> Result<Value> {
    let dir = tempfile::tempdir().context("a folder for the recordings")?;
    let (program, rest) = argv.split_first().context("the workload is empty")?;
    let mut envs = envs;
    // One recording a JVM: a launcher may start more than one.
    let folder = dir.path().to_string_lossy().replace('\\', "/");
    let record =
        format!("\"-XX:StartFlightRecording=settings=profile,filename={folder},jdk.ExecutionSample#period=1ms\"");
    // Options the user or the project already set stay in force.
    let set = envs.iter().rev().find(|(key, _)| key == "JAVA_TOOL_OPTIONS").map(|(_, value)| value.clone());
    let options = match set.or_else(|| std::env::var("JAVA_TOOL_OPTIONS").ok()) {
        Some(before) if !before.is_empty() => format!("{before} {record}"),
        _ => record,
    };
    envs.push(("JAVA_TOOL_OPTIONS".into(), options));
    let run =
        fa_sys::proc::Command::new(program, root).args(rest).envs(envs).timeout(limit).keep_tail(64 * 1024).run()?;
    ensure!(run.success(), "the profiling run failed. {}", run.failure_summary(6));
    let owners = owners(root);
    let jfr = java_tool("jfr", program, root);
    let mut rows: BTreeMap<(String, String), (u64, u64, u64)> = BTreeMap::new();
    let mut lines: HashMap<(String, String), BTreeMap<u32, f64>> = HashMap::new();
    let mut all = 0u64;
    // Listed before the loop writes its own files beside them.
    let recordings: Vec<PathBuf> = std::fs::read_dir(dir.path())?.flatten().map(|entry| entry.path()).collect();
    for recording in recordings {
        // Every sample takes some 15 KB of JSON, so a run of a few seconds is far too much to hold.
        let printed = recording.with_extension("json");
        let run = fa_sys::proc::Command::new(jfr.to_string_lossy().into_owned(), root)
            .args(["print", "--json", "--events", "jdk.ExecutionSample"])
            .arg(&recording)
            .stdout_file(&printed)
            .timeout(limit)
            .run()
            .context("reading a recording with the JDK's jfr tool")?;
        ensure!(run.success(), "jfr print failed. {}", run.failure_summary(6));
        let file = std::io::BufReader::new(std::fs::File::open(&printed)?);
        let data: Printed = serde_json::from_reader(file).context("jfr printed unreadable JSON")?;
        std::fs::remove_file(&printed).ok();
        for event in data.recording.events {
            all += 1;
            let mut seen = HashSet::new();
            for frame in event.values.stack_trace.into_iter().flat_map(|stack| stack.frames) {
                let class = frame.method.class.name.as_str();
                let class = class.rsplit(['/', '.']).next().unwrap_or(class);
                let method = written(&frame.method.name);
                // `Outer$Inner$`, a lambda class `Outer$$Lambda` or a top-level `app$package$`.
                let path: Vec<&str> =
                    class.trim_end_matches('$').split("$$").next().unwrap_or_default().split('$').collect();
                let file_level = path.last() == Some(&"package") && path.len() > 1;
                let key = if file_level {
                    format!("{}$package", path[path.len() - 2])
                } else {
                    path[path.len() - 1].to_string()
                };
                let Some(file) = owners.get(&key) else { continue };
                if method.is_empty() || method.starts_with('<') {
                    continue;
                }
                let name = if file_level { method.to_string() } else { format!("{key}.{method}") };
                if !seen.insert((file.clone(), name.clone())) {
                    continue;
                }
                let line = frame.line_number.and_then(|line| u64::try_from(line).ok()).unwrap_or(0);
                let name_at = name.clone();
                let row = rows.entry((file.clone(), name)).or_insert((0, 0, line));
                row.1 += 1;
                // The innermost project frame owns the sample, with the library code it called.
                if seen.len() == 1 {
                    row.0 += 1;
                }
                row.2 = row.2.min(line);
                *lines
                    .entry((file.clone(), name_at))
                    .or_default()
                    .entry(u32::try_from(line).unwrap_or(0))
                    .or_default() += 1.0;
            }
        }
    }
    ensure!(all > 0, "Flight Recorder took no samples: does the workload run on a JDK, long enough?");
    let functions: Vec<Value> = rows
        .into_iter()
        .map(|((file, name), (own, total, line))| {
            let text = std::fs::read_to_string(root.join(&file)).unwrap_or_default();
            let at = lines.get(&(file.clone(), name.clone()));
            let at = at.map(|lines| super::hottest(lines, total as f64, all as f64));
            let line = declared(&text, name.rsplit('.').next().unwrap_or(&name)).unwrap_or(line);
            json!({"file":file,"name":name,"line":line,"self":own as f64 / 1000.0,
                "total":total as f64 / 1000.0,"share":own as f64 / all as f64,"lines":at})
        })
        .collect();
    Ok(json!({ "functions": functions }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compiled_names_read_as_written() {
        assert_eq!(written("common$$anonfun$1"), "common");
        assert_eq!(written("$anonfun$common$2"), "common");
        assert_eq!(written("common"), "common");
    }
}
