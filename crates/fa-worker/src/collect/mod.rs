//! Function profilers built into the worker, for runtimes no other profiler covers. Each runs the
//! workload once under the runtime's own means of watching it and answers like a custom collector.

pub mod blood;
mod jvm;
#[cfg(any(windows, test))]
pub mod native;

use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::time::Duration;

const DART: &str = include_str!("dart.dart");
const LUA: &str = include_str!("lua.lua");
const SHELL: &str = include_str!("shell.sh");

/// Call stacks, outermost function first, and what each counts for: samples, or microseconds.
type Stacks = BTreeMap<Vec<String>, u64>;

/// Where each frame was in its source, and what it counts for there.
type Places = HashMap<String, BTreeMap<(String, u32), u64>>;

/// What a profiler saw of one or more runs.
#[derive(Debug, Default)]
pub struct Seen {
    stacks: Stacks,
    /// Where the program stood while none of its threads worked.
    waits: Stacks,
    lines: Places,
    samples: u64,
}

impl Seen {
    fn all(&self) -> impl Iterator<Item = (&Vec<String>, u64)> {
        self.stacks.iter().chain(&self.waits).map(|(stack, count)| (stack, *count))
    }

    fn total(&self) -> u64 {
        self.all().map(|(_, count)| count).sum::<u64>().max(1)
    }

    /// How precise the times of the rows are: what the profiled run took, and what one sample stands for.
    fn precision(&self, seconds: f64) -> (f64, f64) {
        (seconds, seconds / self.samples.max(1) as f64)
    }
}

/// The most functions told of one program. A large one is seen in thousands.
const FUNCTIONS: usize = 1500;
/// The most stacks and frames of one stack kept for the flame graph.
const STACKS: usize = 4000;
const FRAMES: usize = 60;
/// The most functions told because of the work below them.
const SPANS: usize = 20;

/// The answer of a profiler that reads whole stacks. `rows` are the functions of the project by the id
/// that `resolve` gives a frame. The calls between them, and the stacks in short, are told by the
/// number of the row. In a stack only the innermost function outside the project is kept.
fn answer<'a>(
    seen: &Seen,
    mut rows: Vec<(&'a str, Value)>,
    resolve: impl Fn(&str) -> Option<&'a str>,
    library: impl Fn(&str) -> Option<String>,
    seconds: f64,
) -> Value {
    let heavy = |row: &(&str, Value)| row.1["total"].as_f64().unwrap_or(0.0);
    rows.sort_by(|a, b| heavy(b).total_cmp(&heavy(a)).then(a.0.cmp(b.0)));
    rows.truncate(FUNCTIONS);
    let number: HashMap<&str, usize> = rows.iter().enumerate().map(|(at, (id, _))| (*id, at)).collect();
    let each = seconds / seen.total() as f64;
    let mut names: Vec<String> = Vec::new();
    let mut known: HashMap<String, usize> = HashMap::new();
    let mut other = |name: &str| {
        *known.entry(name.to_owned()).or_insert_with(|| {
            names.push(name.to_owned());
            rows.len() + names.len() - 1
        })
    };
    let mut edges: BTreeMap<(usize, usize), u64> = BTreeMap::new();
    let mut flame: BTreeMap<Vec<usize>, u64> = BTreeMap::new();
    // For each library what the calls into it took, by the function of the project that made them.
    let mut used: BTreeMap<String, (u64, BTreeMap<usize, u64>)> = BTreeMap::new();
    let mut add = |stack: &[String], count: u64, waits: bool| {
        let (mut path, mut outside): (Vec<usize>, Option<&str>) = (Vec::new(), None);
        let mut asked: Option<String> = None;
        for frame in stack {
            if let Some(at) = resolve(frame).and_then(|id| number.get(id)) {
                outside = None;
                asked = None;
                if path.last() != Some(at) {
                    path.push(*at);
                }
            } else {
                outside = Some(frame);
                // The library that was called, and not the ones it uses itself.
                asked = asked.or_else(|| library(frame));
            }
        }
        if let Some(name) = asked.filter(|_| !waits) {
            let row = used.entry(name).or_default();
            row.0 += count;
            if let Some(caller) = path.last() {
                *row.1.entry(*caller).or_default() += count;
            }
        }
        let pairs: HashSet<(usize, usize)> = path.windows(2).map(|pair| (pair[0], pair[1])).collect();
        for pair in pairs {
            *edges.entry(pair).or_default() += count;
        }
        if let Some(frame) = outside {
            let name = blood::written(frame);
            path.push(other(if name.is_empty() { "code without a name" } else { name }));
        }
        if waits {
            path.push(other("(idle)"));
        }
        if path.len() > FRAMES {
            let gap = other("…");
            path.splice(FRAMES / 4..path.len() - (FRAMES - FRAMES / 4 - 1), [gap]);
        }
        *flame.entry(path).or_default() += count;
    };
    for (stack, count) in &seen.stacks {
        add(stack, *count, false);
    }
    for (stack, count) in &seen.waits {
        add(stack, *count, true);
    }
    // A function whose work is spread over many that it calls is the place to see what they have in
    // common. One that only hands the work on to another says nothing.
    let mut heaviest: HashMap<usize, u64> = HashMap::new();
    for ((from, _), count) in &edges {
        let most = heaviest.entry(*from).or_default();
        *most = (*most).max(*count);
    }
    let own = |at: usize| rows[at].1["self"].as_f64().unwrap_or(0.0);
    let mut spread: Vec<(f64, usize)> = (0..rows.len())
        .map(|at| (heavy(&rows[at]) - own(at) - heaviest.get(&at).copied().unwrap_or(0) as f64 * each, at))
        .filter(|(left, at)| {
            let total = heavy(&rows[*at]);
            total >= seconds * 0.05 && *left >= seconds * 0.02 && *left >= total * 0.2
        })
        .collect();
    spread.sort_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)));
    for (_, at) in spread.into_iter().take(SPANS) {
        rows[at].1["spans"] = json!(true);
    }
    let mut flame: Vec<(Vec<usize>, u64)> = flame.into_iter().collect();
    flame.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    let flame: Vec<Value> =
        flame.into_iter().take(STACKS).map(|(path, count)| json!([path, count as f64 * each])).collect();
    let edges: Vec<Value> =
        edges.into_iter().map(|((from, to), count)| json!([from, to, count as f64 * each])).collect();
    let rows: Vec<Value> = rows.into_iter().map(|(_, row)| row).collect();
    let mut used: Vec<_> = used.into_iter().filter(|(_, (count, _))| *count as f64 * each >= seconds * 0.02).collect();
    used.sort_by(|a, b| b.1.0.cmp(&a.1.0).then(a.0.cmp(&b.0)));
    let part = |count: u64| count as f64 * each / seconds;
    let libraries: Vec<Value> = used
        .into_iter()
        .take(5)
        .map(|(name, (count, callers))| {
            let mut callers: Vec<(usize, u64)> = callers.into_iter().collect();
            callers.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
            let symbol =
                |at: usize| json!({"file": rows[at]["file"], "name": rows[at]["name"], "line": rows[at]["line"]});
            let callers: Vec<Value> =
                callers.into_iter().take(3).map(|(at, n)| json!({"symbol": symbol(at), "share": part(n)})).collect();
            json!({"name": name, "share": part(count), "callers": callers})
        })
        .collect();
    let (seconds, interval) = seen.precision(seconds);
    json!({ "functions": rows, "outside": names, "edges": edges, "stacks": flame, "libraries": libraries, "profileSeconds": seconds,
        "interval": interval })
}

/// The answer of a profiler process, with the calls between its functions worked out from the stacks it
/// adds. One that adds none stays as it is.
pub fn with_calls(mut payload: Value) -> Value {
    let called = payload["called"].take();
    let (Some(frames), Some(stacks)) = (called["frames"].as_array(), called["stacks"].as_array()) else {
        return payload;
    };
    let text = |row: &Value, key: &str| row[key].as_str().unwrap_or_default().to_owned();
    let place = |row: &Value| format!("{}::{}:{}", text(row, "file"), text(row, "name"), row["line"]);
    // A frame is known by its number, because names are not unique.
    let own: HashMap<String, String> = frames
        .iter()
        .enumerate()
        .filter(|(_, frame)| frame["file"].is_string())
        .map(|(at, frame)| (at.to_string(), place(frame)))
        .collect();
    let mut seen = Seen::default();
    for stack in stacks {
        let path = stack[0].as_array().into_iter().flatten().map(ToString::to_string).collect();
        *seen.stacks.entry(path).or_default() += stack[1].as_u64().unwrap_or(0);
    }
    let seconds = seen.total() as f64 / 1e6;
    let mut listed: HashMap<String, Value> =
        payload["functions"].as_array().into_iter().flatten().map(|row| (place(row), row.clone())).collect();
    let resolve = |frame: &str| own.get(frame).map(String::as_str);
    let mut rows: Vec<(&str, Value)> = Vec::new();
    for (id, (mine, total)) in spent(&seen, resolve) {
        // The profiler tells its heaviest functions. The others are only known from the stacks.
        let row = listed.remove(id).or_else(|| {
            let frame = frames.iter().find(|frame| frame["file"].is_string() && place(frame) == id)?;
            let (mine, total) = (mine as f64 / 1e6, total as f64 / 1e6);
            Some(json!({"file": frame["file"], "name": frame["name"], "line": frame["line"], "self": mine,
                "total": total, "share": mine / seconds}))
        });
        rows.extend(row.map(|row| (id, row)));
    }
    let name = |at: &str| at.parse::<usize>().ok().and_then(|at| frames.get(at));
    let library = |frame: &str| name(frame).and_then(|row| row["library"].as_str()).map(str::to_owned);
    let mut found = answer(&seen, rows, resolve, library, seconds);
    for outside in found["outside"].as_array_mut().into_iter().flatten() {
        if let Some(row) = outside.as_str().and_then(name) {
            *outside = row["name"].clone();
        }
    }
    // Functions no sample was in: what the others call.
    if let Some(rows) = found["functions"].as_array_mut() {
        let first = payload["functions"].as_array().into_iter().flatten();
        let rest: Vec<Value> = first.filter(|row| listed.contains_key(&place(row))).cloned().collect();
        let shift = rest.len() as u64;
        let before = rows.len() as u64;
        rows.extend(rest);
        // What is outside the project is numbered after the rows.
        let moved = |at: &mut Value| {
            if let Some(n) = at.as_u64().filter(|n| *n >= before) {
                *at = json!(n + shift);
            }
        };
        for stack in found["stacks"].as_array_mut().into_iter().flatten() {
            stack[0].as_array_mut().into_iter().flatten().for_each(moved);
        }
    }
    for key in ["functions", "outside", "edges", "stacks", "libraries"] {
        payload[key] = found[key].take();
    }
    payload["profileSeconds"] = json!(seconds);
    payload
}

/// The most lines told of one function.
const LINES: usize = 5;

/// The lines most of a function's time goes to, the calls it waits for included, as `[line, share of
/// the run]`. `total` is the time of the function and `all` that of the run. Lines with little of it
/// are left out.
fn hottest(lines: &BTreeMap<u32, f64>, total: f64, all: f64) -> Vec<Value> {
    let mut rows: Vec<(u32, f64)> =
        lines.iter().map(|(line, spent)| (*line, spent.min(total))).filter(|row| row.1 >= total * 0.05).collect();
    rows.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
    rows.into_iter().take(LINES).map(|(line, spent)| json!([line, spent / all])).collect()
}

/// The samples of every line of the project's functions. `owner` says which function a frame is, as
/// its id, its file and its first and last line: what the compiler placed there from elsewhere is no
/// line of it.
fn by_line<'a>(
    places: &Places,
    root: &Path,
    owner: impl Fn(&str) -> Option<(&'a str, &'a str, u32, u32)>,
) -> HashMap<&'a str, BTreeMap<u32, f64>> {
    let mut files: HashMap<&str, Option<String>> = HashMap::new();
    let mut found: HashMap<&str, BTreeMap<u32, f64>> = HashMap::new();
    for (frame, lines) in places {
        let Some((id, file, first, last)) = owner(frame) else { continue };
        for ((path, line), count) in lines {
            let own = files.entry(path).or_insert_with(|| inside(path, root));
            if own.as_deref() == Some(file) && (first..=last).contains(line) {
                *found.entry(id).or_default().entry(*line).or_default() += *count as f64;
            }
        }
    }
    found
}

/// Folders that hold the code of packages and of the language itself.
const FOREIGN: [&str; 4] = ["/.cargo/registry/", "/.cargo/git/", "/rustlib/", "/rustc/"];

/// The project's own file a symbol file means by `file`: the program may have been built from
/// another copy of the project, so the longest end of the path that exists here is taken.
pub(crate) fn inside(file: &str, root: &Path) -> Option<String> {
    let file = file.replace('\\', "/");
    // Their `src/lib.rs` is not the one of the project.
    if FOREIGN.iter().any(|folder| file.contains(folder)) {
        return None;
    }
    let parts: Vec<&str> = file.split('/').filter(|part| !part.is_empty() && !part.ends_with(':')).collect();
    (0..parts.len())
        .map(|from| &parts[from..])
        .filter(|rest| !rest.iter().any(|part| matches!(*part, "." | "..")))
        .map(|rest| rest.join("/"))
        .find(|end| root.join(end).is_file())
}

/// The samples of every function `resolve` knows: those it owns and those it was on the stack for.
/// The innermost known function owns a sample, with the library code it called.
fn spent<'a>(seen: &Seen, resolve: impl Fn(&str) -> Option<&'a str>) -> BTreeMap<&'a str, (u64, u64)> {
    let mut spent: BTreeMap<&str, (u64, u64)> = BTreeMap::new();
    for (stack, count) in seen.all() {
        let mut seen = HashSet::new();
        for name in stack.iter().rev().filter_map(|frame| resolve(frame)) {
            if !seen.insert(name) {
                continue;
            }
            let row = spent.entry(name).or_default();
            row.1 += count;
            if seen.len() == 1 {
                row.0 += count;
            }
        }
    }
    spent
}

/// Whether this module profiles `tool`, the program name of a workload without path or extension.
pub fn covers(tool: &str, root: &Path) -> bool {
    matches!(tool, "dart" | "bash" | "sh" | "scala" | "scala-cli" | "sbt")
        || lua(tool)
        // A compiled Scala program runs on `java`.
        || (tool == "java" && !jvm::sources(root).is_empty())
}

fn lua(tool: &str) -> bool {
    tool.strip_prefix("lua").is_some_and(|v| v.chars().all(|c| c.is_ascii_digit() || c == '.'))
}

pub fn profile(
    tool: &str,
    argv: &[String],
    root: &Path,
    envs: Vec<(String, String)>,
    limit: Duration,
) -> Result<Value> {
    if matches!(tool, "java" | "scala" | "scala-cli" | "sbt") {
        return jvm::profile(argv, root, envs, limit);
    }
    let dir = tempfile::tempdir().context("a folder for the profile")?;
    let out = dir.path().join("profile.json");
    let (program, rest) = argv.split_first().context("the workload is empty")?;
    let out_arg = out.to_string_lossy().into_owned();
    let mut envs = envs;
    let args: Vec<String> = if tool == "dart" {
        let script = dir.path().join("fa_profile.dart");
        std::fs::write(&script, DART)?;
        [script.to_string_lossy().into_owned(), out_arg].into_iter().chain(rest.iter().cloned()).collect()
    } else if lua(tool) {
        ensure!(rest.first().is_some_and(|a| !a.starts_with('-')), "profile Lua with: lua script.lua [args]");
        let script = dir.path().join("fa_profile.lua");
        std::fs::write(&script, LUA)?;
        [script.to_string_lossy().into_owned(), out_arg].into_iter().chain(rest.iter().cloned()).collect()
    } else {
        let start = dir.path().join("fa_trace.sh");
        std::fs::write(&start, SHELL)?;
        envs.push(("BASH_ENV".into(), slashes(&start)));
        envs.push(("FA_TRACE".into(), slashes(&dir.path().join("trace"))));
        rest.to_vec()
    };
    let run =
        fa_sys::proc::Command::new(program, root).args(args).envs(envs).timeout(limit).keep_tail(64 * 1024).run()?;
    ensure!(run.success(), "the {tool} profiling run failed. {}", run.failure_summary(6));
    if matches!(tool, "bash" | "sh") {
        let trace = std::fs::read(dir.path().join("trace"))
            .context("bash wrote no trace. Start the script with `bash script.sh`, using Bash 5 or newer")?;
        return Ok(shell_rows(&String::from_utf8_lossy(&trace), root));
    }
    let text = std::fs::read_to_string(&out).context("the profiler wrote no result")?;
    serde_json::from_str(&text).context("the profiler wrote an incomplete result")
}

/// The files with one of these extensions under `root`, as paths from it with forward slashes.
fn sources(root: &Path, extensions: &[&str]) -> Vec<String> {
    let mut found = Vec::new();
    let mut folders = vec![root.to_path_buf()];
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            if path.is_dir() {
                if !name.starts_with('.') && !matches!(name.as_str(), "target" | "node_modules") {
                    folders.push(path);
                }
            } else if name.rsplit_once('.').is_some_and(|(_, ext)| extensions.contains(&ext))
                && let Ok(relative) = path.strip_prefix(root)
            {
                found.push(relative.to_string_lossy().replace('\\', "/"));
            }
        }
    }
    found
}

fn slashes(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

#[derive(Default)]
struct Function {
    file: String,
    line: u64,
    own: f64,
    total: f64,
}

/// The file Bash named, as a path from `root`. Bash keeps a path as the script wrote it, and Git
/// Bash writes `C:\work` as `/c/work` or `/tmp/work`, so an absolute one is matched from the
/// project's own folder name on.
fn within(file: &str, root: &Path) -> String {
    let file = file.replace('\\', "/");
    let mut parts: Vec<&str> = Vec::new();
    for part in file.split('/') {
        match part {
            "." => {}
            ".." if parts.last().is_some_and(|p| *p != "..") => {
                parts.pop();
            }
            part => parts.push(part),
        }
    }
    let plain = parts.join("/");
    if !plain.starts_with('/') && plain.as_bytes().get(1) != Some(&b':') {
        return plain;
    }
    let name = root.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    (0..parts.len())
        .rev()
        .filter(|&at| parts[at].eq_ignore_ascii_case(&name))
        .map(|at| parts[at + 1..].join("/"))
        .find(|rest| !rest.is_empty() && root.join(rest).is_file())
        .unwrap_or(plain)
}

/// The trace is one line a command: the time it started and the functions it runs in. The time to
/// the next line is the command's, its own for the innermost function and part of all the others.
fn shell_rows(trace: &str, root: &Path) -> Value {
    let events: Vec<(f64, &str, u64, Vec<&str>)> = trace
        .lines()
        .filter_map(|line| {
            // Bash repeats the first mark for each level of subshell.
            let mut parts = line.trim_start_matches('+').split('\t').skip(1);
            (parts.next()? == "fa").then_some(())?;
            let at = parts.next()?.replace(',', ".").parse().ok()?;
            let file = parts.next()?;
            let number = parts.next()?.parse().ok()?;
            let mut stack: Vec<&str> = parts.next()?.split(' ').filter(|s| !s.is_empty()).collect();
            // The outermost frame is the script itself.
            if stack.last() == Some(&"main") {
                stack.pop();
            }
            Some((at, file, number, stack))
        })
        .collect();
    let mut functions: BTreeMap<String, Function> = BTreeMap::new();
    let wall = match (events.first(), events.last()) {
        (Some(a), Some(b)) => (b.0 - a.0).max(1e-9),
        _ => 1.0,
    };
    for pair in events.windows(2) {
        let (at, file, line, stack) = &pair[0];
        let spent = (pair[1].0 - at).max(0.0);
        let mut seen = HashSet::new();
        for (depth, name) in stack.iter().enumerate() {
            if !seen.insert(*name) {
                continue;
            }
            let row = functions.entry((*name).to_string()).or_default();
            row.total += spent;
            if depth == 0 {
                row.own += spent;
                row.file = within(file, root);
                if row.line == 0 || *line < row.line {
                    row.line = *line;
                }
            }
        }
    }
    let rows: Vec<Value> = functions
        .into_iter()
        .filter(|(_, f)| !f.file.is_empty() && f.line > 0)
        .map(|(name, f)| {
            json!({"file":f.file,"name":name,"line":f.line,"self":f.own,"total":f.total,
                "share":(f.own / wall).min(1.0)})
        })
        .collect();
    json!({ "functions": rows })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_calls_of_a_profiler_process_are_worked_out() {
        let payload = json!({
            "functions": [
                {"file": "a.go", "name": "main", "line": 3, "self": 0.5, "total": 3.0, "share": 0.125, "portable": true},
                {"file": "a.go", "name": "never", "line": 90, "self": 0.0, "total": 0.0, "share": 0.0},
            ],
            "notes": ["said"],
            "called": {
                "frames": [
                    {"name": "main", "file": "a.go", "line": 3},
                    {"name": "find", "file": "b.go", "line": 7},
                    {"name": "regexp.(*Regexp).Match", "library": "regexp"},
                    {"name": "(idle)"},
                ],
                "stacks": [[[0, 1, 2], 2_500_000], [[0], 500_000], [[3], 1_000_000]],
            },
        });
        let got = with_calls(payload);
        let row = |name: &str| {
            got["functions"]
                .as_array()
                .unwrap()
                .iter()
                .position(|r| r["name"] == name)
                .unwrap_or_else(|| panic!("{got}"))
        };
        assert_eq!(got["functions"][row("main")]["portable"], true);
        assert_eq!(got["functions"][row("find")]["self"], 2.5);
        assert_eq!(got["edges"], json!([[row("main"), row("find"), 2.5]]));
        assert_eq!((&got["notes"][0], &got["profileSeconds"]), (&json!("said"), &json!(4.0)));
        assert_eq!((&got["libraries"][0]["name"], &got["libraries"][0]["share"]), (&json!("regexp"), &json!(0.625)));
        assert_eq!(got["libraries"][0]["callers"][0]["symbol"], json!({"file": "b.go", "name": "find", "line": 7}));
        // Every number of a stack names a row or something outside, after the function no sample was in.
        let names: Vec<&str> = got["functions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["name"].as_str().unwrap())
            .chain(got["outside"].as_array().unwrap().iter().map(|n| n.as_str().unwrap()))
            .collect();
        assert_eq!(names[row("never")], "never");
        let path = |at: usize| -> Vec<&str> {
            got["stacks"][at][0]
                .as_array()
                .unwrap()
                .iter()
                .map(|i| names[usize::try_from(i.as_u64().unwrap()).unwrap()])
                .collect()
        };
        assert_eq!(path(0), ["main", "find", "regexp.(*Regexp).Match"]);
        assert_eq!(path(1), ["(idle)"]);
        // A profiler that tells no stacks keeps its answer.
        assert_eq!(with_calls(json!({"functions": [], "wall": 1.0}))["wall"], 1.0);
    }

    #[test]
    fn a_shell_trace_becomes_time_per_function() {
        let trace = "+\tfa\t10.0\trun.sh\t9\t\t\n+\tfa\t10.1\trun.sh\t3\tcommon main\t\n++\tfa\t10.9\trun.sh\t4\tcommon main\t\n+\tfa\t11.0\trun.sh\t10\tmain\t\n";
        let out = shell_rows(trace, Path::new("/w"));
        let rows = out["functions"].as_array().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!((rows[0]["name"].as_str(), rows[0]["line"].as_u64()), (Some("common"), Some(3)));
        assert!((rows[0]["self"].as_f64().unwrap() - 0.9).abs() < 1e-6);
        assert!(rows[0]["calls"].is_null(), "a shell trace times commands without counting calls");
    }

    #[test]
    fn a_file_is_found_however_bash_wrote_its_path() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("project");
        std::fs::create_dir_all(root.join("lib")).unwrap();
        std::fs::write(root.join("lib/a.sh"), "").unwrap();
        for written in [
            "lib/a.sh",
            "./lib/a.sh",
            "lib/x/../a.sh",
            "/c/Users/me/project/lib/a.sh",
            "/tmp/abc/project/./lib/a.sh",
            "C:\\w\\project\\lib\\a.sh",
        ] {
            assert_eq!(within(written, &root), "lib/a.sh", "{written}");
        }
        assert_eq!(within("/usr/share/a.sh", &root), "/usr/share/a.sh");
    }

    #[test]
    fn which_programs_it_covers() {
        let none = Path::new("/nowhere");
        assert!(covers("lua", none) && covers("lua5.4", none) && covers("dart", none) && covers("bash", none));
        assert!(!covers("luau", none) && !covers("node", none) && !covers("java", none));
    }
}
