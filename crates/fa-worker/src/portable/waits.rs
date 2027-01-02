//! Waiting in the runs of other languages. Where the profiler measured it, its word counts: what for, at
//! which line, how often. Else its line times say where the time is and the source which lines only wait.
//! What no line time shows is marked as inferred.

use fa_core::graph::Graph;
use fa_profiles::{Wait, WaitKind};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::Path;

/// A function below this share of the run is not named.
const MIN_SHARE: f64 = 0.05;
/// Waiting that no function explains is reported only when it is this much of the run, and this long.
const MIN_RUN_SHARE: f64 = 0.2;
const MIN_RUN_SECONDS: f64 = 0.2;
/// The most functions named as candidates.
const MAX_CANDIDATES: usize = 5;
/// This many of the same are a habit, and no single request.
const MANY: u64 = 5;

/// How a language writes what it waits for, and where its comments begin.
struct Words {
    sleeps: &'static [&'static str],
    locks: &'static [&'static str],
    /// Calls that read a whole file.
    reads: &'static [&'static str],
    /// Calls that start another program and wait for it.
    programs: &'static [&'static str],
    comment: &'static str,
}

fn words(file: &str) -> Option<Words> {
    let ext = Path::new(file).extension()?.to_str()?.to_ascii_lowercase();
    let w = |sleeps, locks, reads, programs, comment| Some(Words { sleeps, locks, reads, programs, comment });
    match ext.as_str() {
        "go" => w(&["time.Sleep("], &[".Lock()", ".RLock()"], &["os.ReadFile("], &["exec.Command("], "//"),
        "rs" => w(&["sleep("], &[".lock()"], &["fs::read(", "fs::read_to_string("], &["Command::new("], "//"),
        "cs" => w(
            &["Thread.Sleep(", "Task.Delay("],
            &["lock (", "lock("],
            &["File.ReadAllText(", "File.ReadAllLines(", "File.ReadAllBytes("],
            &["Process.Start("],
            "//",
        ),
        "java" | "kt" | "scala" => w(
            &["Thread.sleep(", "delay("],
            &["synchronized", ".lock()"],
            &["Files.readString(", "Files.readAllLines(", "Files.readAllBytes(", "Files.lines(", ".readText("],
            &["ProcessBuilder(", ".exec("],
            "//",
        ),
        "ps1" | "psm1" => w(&["Start-Sleep", "Thread]::Sleep("], &["Monitor]::Enter("], &["Get-Content"], &[], "#"),
        "sh" | "bash" => w(&["sleep "], &["flock "], &[], &[], "#"),
        "rb" => w(
            &["sleep ", "sleep("],
            &[".synchronize"],
            &["File.read(", "File.readlines(", "IO.read("],
            &["system(", "Open3.capture"],
            "#",
        ),
        "php" => w(
            &["sleep(", "usleep("],
            &["flock("],
            &["file_get_contents(", "file("],
            &["shell_exec(", "exec(", "proc_open("],
            "//",
        ),
        "c" | "cpp" | "cc" | "cxx" | "h" | "hpp" | "hh" | "hxx" | "cu" => w(
            &["sleep(", "usleep(", "nanosleep(", "Sleep(", "SleepEx(", "sleep_for(", "sleep_until("],
            &[
                ".lock()",
                "_lock(",
                "lock_guard",
                "unique_lock",
                "scoped_lock",
                "EnterCriticalSection(",
                "AcquireSRWLockExclusive(",
            ],
            &["fopen(", "ifstream"],
            &["system(", "popen(", "_popen(", "CreateProcess"],
            "//",
        ),
        "swift" => w(&["Thread.sleep(", "Task.sleep(", "sleep("], &[".lock()"], &["(contentsOf"], &["Process()"], "//"),
        "r" => w(&["Sys.sleep("], &[], &["readLines(", "read.csv(", "readRDS("], &["system(", "system2("], "#"),
        "gd" => w(
            &["OS.delay_msec(", "OS.delay_usec("],
            &[".lock(", ".wait(", ".wait_to_finish("],
            &["FileAccess.get_file_as_string(", "FileAccess.get_file_as_bytes("],
            &["OS.execute("],
            "#",
        ),
        "lua" => w(&["sleep("], &[], &["io.open("], &["os.execute(", "io.popen("], "--"),
        "dart" => w(&["sleep(", "Future.delayed("], &[], &["readAsString"], &["Process.run"], "//"),
        _ => None,
    }
}

/// The code of a line: without its strings and without its comment.
fn code(line: &str, comment: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut quote = None;
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        match quote {
            Some(q) if c == '\\' && q != '\'' => {
                chars.next();
            }
            // What a text says is left out, and that there is one stays.
            Some(q) if c == q => {
                quote = None;
                out.push(c);
            }
            Some(_) => {}
            None if c == '"' || c == '\'' => {
                quote = Some(c);
                out.push(c);
            }
            None => out.push(c),
        }
        // `$#` and `${#x}` are not comments in a shell.
        if quote.is_none() && out.ends_with(comment) && !out.ends_with("$#") && !out.ends_with("{#") {
            out.truncate(out.len() - comment.len());
            break;
        }
    }
    out
}

/// Whether `line` calls one of `names`, not merely a longer name that ends in one.
fn calls(line: &str, names: &[&str]) -> bool {
    names.iter().any(|name| {
        line.match_indices(name).any(|(at, _)| {
            !line[..at].chars().next_back().is_some_and(|c| c.is_alphanumeric() || c == '_' || c == '-')
                || !name.starts_with(|c: char| c.is_alphanumeric())
        })
    })
}

/// A function of the project with the lines of its body as code.
struct Body {
    file: String,
    name: String,
    line: u32,
    /// (line number, code)
    lines: Vec<(u32, String)>,
}

impl Body {
    fn holds(&self, line: u32) -> bool {
        self.lines.iter().any(|(at, _)| *at == line)
    }

    /// Whether the line names what it asks for in a text that never changes.
    fn fixed(&self, line: u32) -> bool {
        let text = |code: &str| ["\"\"", "''"].iter().any(|fixed| code.contains(fixed));
        self.lines.iter().any(|(at, code)| *at == line && text(code))
    }
}

fn loop_word(statement: &str) -> Option<&'static str> {
    let first =
        statement.trim_start().trim_start_matches(['(', '{', ' ']).split(|c: char| !c.is_alphanumeric()).next()?;
    ["for", "foreach", "while", "until", "loop", "do"].into_iter().find(|w| w.eq_ignore_ascii_case(first))
}

/// Whether nothing is done in the body but waiting and counting the loop that waits.
fn only_waits(body: &Body, words: &Words) -> bool {
    let text: Vec<&str> = body.lines.iter().map(|(_, l)| l.as_str()).collect();
    let text = text.join("\n");
    // The signature ends at the first brace.
    let Some((_, inside)) = text.split_once('{') else { return false };
    let mut waited = false;
    for statement in inside.split([';', '\n', '{', '}']) {
        let s = statement.trim().trim_start_matches("do ").trim_matches(['(', ')', ' ']);
        if calls(&format!("{s} "), words.sleeps) {
            waited = true;
            // Only the sleep itself: a call around it or beside it is work.
            if s.matches('(').count() > 1 || s.contains(['=', '|', '&']) {
                return false;
            }
            continue;
        }
        let counter =
            s.ends_with("++") || s.ends_with("--") || s.contains("+=") || s.contains(" -lt ") || s.contains('<');
        let scaffold = s.is_empty()
            || loop_word(s).is_some()
            || ["done", "then", "fi", "return", "break", "continue", "else", "end"].contains(&s)
            || s.starts_with("local ")
            || s.starts_with("param")
            || s.starts_with('[')
            || ((counter || s.contains('=')) && !s.contains('(') && !s.contains("$("));
        if !scaffold {
            return false;
        }
    }
    waited
}

/// Whether the sleep on `at` sits in a loop that waits for a condition.
fn polls(body: &Body, at: u32) -> bool {
    let Some((_, header)) =
        body.lines.iter().rev().filter(|(n, _)| *n <= at).find_map(|(n, l)| loop_word(l).map(|_| (n, l)))
    else {
        return false;
    };
    let header = header.trim_start().trim_start_matches(['{', ' ']);
    let go_condition = body.file.ends_with(".go")
        && header.starts_with("for ")
        && !header.contains(';')
        && !header.contains("range")
        && header.trim_end_matches(['{', ' ']) != "for";
    let leaves =
        body.lines.iter().any(|(_, l)| l.split(|c: char| !c.is_alphanumeric()).any(|w| w == "break" || w == "return"));
    matches!(loop_word(header), Some("while" | "until" | "loop")) || go_condition || leaves
}

/// What is known of one wait.
struct Told<'a> {
    kind: &'static str,
    body: &'a Body,
    line: u32,
    share: f64,
    seconds: f64,
    /// Said by the profiler, or read from the source.
    measured: bool,
    evidence: Vec<(&'static str, String)>,
}

/// The name of the problem that much waiting of one kind makes. `again`: it happens many times.
fn problem(kind: WaitKind, again: bool, same: bool, polls: bool) -> Option<&'static str> {
    Some(match kind {
        WaitKind::Sleep if polls => "polling",
        WaitKind::Sleep => "idle-wait",
        WaitKind::Lock => "lock-wait",
        WaitKind::Process => "process",
        WaitKind::Read if again && same => "repeated-io",
        WaitKind::Read | WaitKind::Write if again => "io-in-loop",
        WaitKind::Read | WaitKind::Write => "disk",
        WaitKind::Query | WaitKind::Net if again => "n-plus-one",
        WaitKind::Query => "query",
        WaitKind::Net => "network",
        // The other thread is told where it works.
        WaitKind::Join => return None,
    })
}

fn note(kind: &str) -> &'static str {
    match kind {
        "lock-wait" => "waits here for the lock",
        "process" => "waits here for another program",
        "repeated-io" => "reads the same file again",
        "disk" | "io-in-loop" => "waits here for the disk",
        "n-plus-one" | "query" | "network" => "waits here for the answer",
        _ => "the time of this line is spent asleep",
    }
}

/// `row` is what the profiler says of the same function. Both are told by its name, as one problem.
fn issue(told: &Told, row: Option<&Value>) -> Value {
    let Told { kind, body, line, share, seconds, measured, evidence } = told;
    let name = row.and_then(|row| row["name"].as_str()).unwrap_or(&body.name);
    let start = row.and_then(|row| row["line"].as_u64()).filter(|&line| line > 0).unwrap_or(body.line.into());
    let mut rows = vec![json!({"label": "time waiting", "value": format!("{seconds:.3}s")})];
    rows.extend(evidence.iter().map(|(label, value)| json!({"label": label, "value": value})));
    json!({"id": format!("{kind}:{}::{name}", body.file), "kind": kind,
        "title": format!("{name} · {:.1}% of the run", share.min(1.0) * 100.0),
        "targets": [{"file": body.file, "name": name, "line": start}], "share": share.clamp(0.0, 1.0),
        "strategies": ["concurrency"], "portable": false,
        "locations": [{"file": body.file, "line": line, "end_line": line, "note": note(kind)}],
        "evidence": rows, "risk": "medium", "blockers": [],
        "certainty": if *measured { "measured" } else { "inferred" }})
}

/// The last part of a name that a profiler may write with its class or package.
fn last(name: &str) -> &str {
    name.rsplit(['.', ':']).next().unwrap_or(name)
}

/// Whether `line` of `body` runs many times in one run: in a loop of its own, or its function is called in one.
fn repeats(graph: &Graph, body: &Body, line: u32) -> bool {
    let own = last(&body.name);
    graph.files.iter().flat_map(|file| file.symbols.iter().map(move |s| (file, s))).any(|(file, s)| {
        let here = file.path == body.file && s.line == body.line;
        here && s.loops.iter().any(|l| (l.line..=l.end_line).contains(&line))
            || s.calls.iter().any(|call| call.loop_depth > 0 && last(&call.callee) == own)
    })
}

/// The share of the run at a line.
fn on_line(rows: &[Value], body: &Body, line: u32) -> f64 {
    let lines = row(rows, body).and_then(|row| row["lines"].as_array());
    let here = |at: &&Value| at[0].as_u64() == Some(line.into());
    lines.into_iter().flatten().filter(here).filter_map(|at| at[1].as_f64()).sum()
}

/// Takes the time a function only waited for other threads out of its row: it is told where they work.
pub(super) fn without_joins(rows: &mut [Value], waits: &[Wait], profiled: f64) {
    for wait in waits.iter().filter(|wait| wait.kind == WaitKind::Join) {
        let same = |row: &&mut Value| {
            row["file"].as_str() == Some(&wait.file)
                && row["name"].as_str().is_some_and(|name| last(name) == last(&wait.name))
        };
        let Some(row) = rows.iter_mut().find(same) else { continue };
        for (key, spent) in [("self", wait.seconds), ("share", wait.seconds / profiled)] {
            if let Some(all) = row[key].as_f64() {
                row[key] = json!((all - spent).max(0.0));
            }
        }
        if let Some(lines) = row["lines"].as_array_mut() {
            lines.retain(|at| at[0].as_u64() != Some(wait.line.into()));
        }
    }
}

/// What a function reads from a program it started, or waits for it to end, is waiting for that program. The
/// system calls alone do not say so.
fn of_programs(waits: &[Wait], bodies: &[Body]) -> Vec<Wait> {
    const STARTS: [&str; 4] = ["popen(", "_popen(", "CreateProcess", "posix_spawn"];
    let starts = |wait: &Wait| {
        let here = |body: &&Body| body.file == wait.file && body.holds(wait.line);
        bodies.iter().filter(here).any(|body| body.lines.iter().any(|(_, line)| calls(line, &STARTS)))
    };
    let mut waits = waits.to_vec();
    for wait in &mut waits {
        if matches!(wait.kind, WaitKind::Read | WaitKind::Join) && starts(wait) {
            wait.kind = WaitKind::Process;
        }
    }
    waits
}

/// The waits the profiler measured, one problem for each function: the heaviest, but a lock before what is
/// done while others wait for it.
fn measured<'a>(bodies: &'a [Body], graph: &Graph, rows: &[Value], waits: &[Wait], profiled: f64) -> Vec<Told<'a>> {
    let mut by_function: BTreeMap<(&str, &str), Vec<&Wait>> = BTreeMap::new();
    for wait in waits.iter().filter(|wait| wait.kind != WaitKind::Join) {
        by_function.entry((&wait.file, last(&wait.name))).or_default().push(wait);
    }
    let mut out = Vec::new();
    for ((file, name), waits) in by_function {
        let of = |kind: WaitKind| waits.iter().filter(move |wait| wait.kind == kind);
        let spent = |kind: WaitKind| of(kind).map(|wait| wait.seconds).sum::<f64>().min(profiled);
        let Some(heaviest) = waits.iter().map(|wait| wait.kind).max_by(|a, b| spent(*a).total_cmp(&spent(*b))) else {
            continue;
        };
        let kind = if spent(WaitKind::Lock) >= 0.3 * spent(heaviest) { WaitKind::Lock } else { heaviest };
        let (seconds, share) = (spent(kind), spent(kind) / profiled);
        let Some(top) = of(kind).max_by(|a, b| a.seconds.total_cmp(&b.seconds)).filter(|_| share >= MIN_SHARE) else {
            continue;
        };
        let holds = |body: &&Body| body.file == file && last(&body.name) == name && body.holds(top.line);
        let Some(body) = bodies.iter().find(holds) else { continue };
        // What the line does with what it got is part of asking for it.
        let share = share.max(on_line(rows, body, top.line)).min(1.0);
        let again = top.count.map_or_else(|| repeats(graph, body, top.line), |count| count >= MANY);
        let same = match (top.count, top.distinct) {
            (Some(count), Some(distinct)) => distinct * 2 <= count,
            _ => body.fixed(top.line),
        };
        let Some(kind) = problem(kind, again, same, polls(body, top.line)) else { continue };
        let mut evidence = Vec::new();
        if let Some(count) = top.count.filter(|count| *count > 1) {
            evidence.push(("times", count.to_string()));
            let of = if matches!(kind, "repeated-io" | "io-in-loop" | "disk") {
                "different files"
            } else {
                "different requests"
            };
            evidence.extend(top.distinct.map(|distinct| (of, distinct.to_string())));
        }
        evidence.extend(top.what.as_ref().map(|what| ("program", what.clone())));
        out.push(Told { kind, body, line: top.line, share, seconds, measured: true, evidence });
    }
    out
}

/// The names a line calls.
fn called(code: &str) -> Vec<&str> {
    let part = |c: char| c.is_alphanumeric() || c == '_';
    let before = code.match_indices('(').map(|(at, _)| code[..at].trim_end());
    before.map(|text| &text[text.trim_end_matches(part).len()..]).filter(|name| !name.is_empty()).collect()
}

/// A compiler turns the last call of a function into a jump, and the function is on no stack while it waits.
/// Its caller seems to wait, on a line that only calls it. The source tells the two apart.
pub(super) fn jumped(
    base: &Path,
    rows: &mut Vec<Value>,
    waits: &mut [Wait],
    profiled: f64,
    graph: impl Fn() -> Option<Graph>,
) {
    const COMPILED: [&str; 7] = ["rs", "c", "cc", "cpp", "h", "hpp", "swift"];
    let compiled = |file: &str| file.rsplit_once('.').is_some_and(|(_, ext)| COMPILED.contains(&ext));
    let read = |file: &str| std::fs::read_to_string(base.join(file)).ok();
    let mut map: Option<Option<Graph>> = None;
    for wait in waits.iter_mut().filter(|wait| compiled(&wait.file) && wait.line > 0) {
        let Some(words) = words(&wait.file) else { continue };
        let names = match wait.kind {
            WaitKind::Sleep => words.sleeps,
            WaitKind::Lock => words.locks,
            WaitKind::Read => words.reads,
            WaitKind::Process => words.programs,
            _ => continue,
        };
        let Some(text) = read(&wait.file) else { continue };
        let line = code(text.lines().nth(wait.line as usize - 1).unwrap_or_default(), words.comment);
        let asked = called(&line);
        if asked.is_empty() || calls(&line, names) {
            continue;
        }
        let Some(graph) = map.get_or_insert_with(&graph) else { return };
        let mut found = graph.files.iter().filter(|file| compiled(&file.path)).flat_map(|file| {
            let named = file.symbols.iter().filter(|s| s.is_callable() && asked.contains(&last(&s.name)));
            named.filter_map(move |s| {
                let text = read(&file.path)?;
                let inside = text.lines().enumerate().skip(s.line as usize - 1).take(s.lines() as usize);
                let mut at = inside.filter(|(_, line)| calls(&code(line, words.comment), names));
                let first = at.next()?.0;
                at.next().is_none().then(|| (file.path.clone(), s, u32::try_from(first + 1).unwrap_or(0)))
            })
        });
        let (Some((file, symbol, line)), None) = (found.next(), found.next()) else { continue };
        let share = wait.seconds / profiled;
        let caller = rows.iter_mut().find(|row| {
            row["file"] == wait.file.as_str() && row["name"].as_str().is_some_and(|name| last(name) == last(&wait.name))
        });
        if let Some(row) = caller {
            for (key, part) in [("self", wait.seconds), ("share", share)] {
                if let Some(all) = row[key].as_f64() {
                    row[key] = json!((all - part).max(0.0));
                }
            }
        }
        let same = |row: &Value| row["file"] == file.as_str() && row["name"].as_str() == Some(&symbol.name);
        if !rows.iter().any(same) {
            rows.push(json!({"file": file, "name": symbol.name, "line": symbol.line, "self": wait.seconds,
                "total": wait.seconds, "share": share, "lines": [[line, share]]}));
        }
        (wait.file, wait.name, wait.line) = (file, symbol.name.clone(), line);
    }
}

/// The functions of the project in the files the profile names.
fn bodies(base: &Path, graph: &Graph, rows: &[Value], waits: &[Wait]) -> Vec<Body> {
    let mut out = Vec::new();
    for file in &graph.files {
        let Some(words) = words(&file.path) else { continue };
        let seen = rows.iter().any(|r| r["file"].as_str() == Some(&file.path));
        if !seen && !waits.iter().any(|wait| wait.file == file.path) {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(base.join(&file.path)) else { continue };
        let source: Vec<&str> = text.lines().collect();
        for s in file.symbols.iter().filter(|s| s.is_callable()) {
            let lines = (s.line..=s.end_line)
                .filter_map(|n| source.get(n.checked_sub(1)? as usize).map(|l| (n, code(l, words.comment))))
                .collect();
            out.push(Body { file: file.path.clone(), name: s.name.clone(), line: s.line, lines });
        }
    }
    out
}

/// The row of the profile that stands for `body`.
fn row<'a>(rows: &'a [Value], body: &Body) -> Option<&'a Value> {
    let last = |name: &str| name.rsplit(['.', ':']).next().unwrap_or(name).to_owned();
    rows.iter().find(|r| {
        r["file"].as_str() == Some(&body.file)
            && r["name"].as_str().is_some_and(|n| last(n) == last(&body.name))
            && r["line"].as_u64().is_none_or(|n| n == 0 || body.lines.iter().any(|(l, _)| u64::from(*l) == n))
    })
}

/// Godot reports function times. Infer a line only for a single blocking operation,
/// optionally repeated in a loop. A mixed body needs actual line timings.
fn gdscript_wait(body: &Body, words: &Words) -> Option<(WaitKind, u32)> {
    let mut wait = None;
    for (line, source) in &body.lines {
        let s = source.trim();
        if s.is_empty() || (*line == body.line && s.ends_with(':')) {
            continue;
        }
        if s.starts_with("for ")
            && s.ends_with(':')
            && (!s.contains('(') || (s.contains(" in range(") && s.matches('(').count() == 1))
        {
            continue;
        }
        if s.ends_with(".unlock()") && s.matches('(').count() == 1 {
            continue;
        }
        if wait.is_some() || s.matches('(').count() != 1 || !s.ends_with(')') || s.contains(';') {
            return None;
        }
        let kind = if calls(s, words.sleeps) {
            WaitKind::Sleep
        } else if calls(s, words.locks) {
            WaitKind::Lock
        } else if calls(s, words.programs) {
            WaitKind::Process
        } else if calls(s, words.reads) || (calls(s, &["FileAccess.open("]) && s.ends_with("FileAccess.READ)")) {
            WaitKind::Read
        } else {
            return None;
        };
        wait = Some((kind, *line));
    }
    wait
}

/// What the source says a function waits for, when the profiler only timed it.
fn read_from_source<'a>(
    graph: &Graph,
    body: &'a Body,
    words: &Words,
    rows: &[Value],
    run: (f64, f64),
) -> Option<Told<'a>> {
    let (wall, profiled) = run;
    let lines = |names: &[&str]| -> Vec<u32> {
        body.lines.iter().filter(|(_, l)| calls(&format!("{l} "), names)).map(|(n, _)| *n).collect()
    };
    let row = row(rows, body)?;
    let share = row["share"]
        .as_f64()
        .unwrap_or_else(|| if wall > 0.0 { row["self"].as_f64().unwrap_or(0.0) / wall } else { 0.0 });
    let timed: Vec<(u64, f64)> =
        row["lines"].as_array().into_iter().flatten().filter_map(|l| Some((l[0].as_u64()?, l[1].as_f64()?))).collect();
    let said = [
        (WaitKind::Lock, words.locks),
        (WaitKind::Sleep, words.sleeps),
        (WaitKind::Process, words.programs),
        (WaitKind::Read, words.reads),
    ];
    let told = said.iter().find_map(|(kind, names)| {
        let at = lines(names);
        let spent = |line: &u32| timed.iter().filter(|(l, _)| *l == u64::from(*line)).map(|(_, s)| s).sum::<f64>();
        let part = at.iter().map(spent).sum::<f64>();
        let line = at.iter().copied().max_by(|a, b| spent(a).total_cmp(&spent(b)))?;
        // That a line sleeps or takes a lock leaves no doubt about its time.
        let sure = matches!(kind, WaitKind::Lock | WaitKind::Sleep);
        (part >= MIN_SHARE && part >= 0.5 * share).then_some((*kind, line, part, sure))
    });
    let sleeps = lines(words.sleeps).first().copied();
    let only = || sleeps.filter(|_| share >= MIN_SHARE && only_waits(body, words));
    let (kind, line, share, measured) = told.or_else(|| {
        if body.file.ends_with(".gd") && share >= MIN_SHARE {
            let (kind, line) = gdscript_wait(body, words)?;
            Some((kind, line, share, false))
        } else {
            Some((WaitKind::Sleep, only()?, share, false))
        }
    })?;
    let kind = problem(kind, repeats(graph, body, line), body.fixed(line), polls(body, line))?;
    Some(Told { kind, body, line, share, seconds: share * profiled, measured, evidence: Vec::new() })
}

/// The waiting findings of a profiled run. `wall` and `cpu` are of the plain run; `profiled` is the
/// time the shares of the rows are parts of.
pub(super) fn find(
    base: &Path,
    graph: &Graph,
    rows: &[Value],
    waits: &[Wait],
    (wall, cpu): (f64, Option<f64>),
    profiled: f64,
) -> Vec<Value> {
    let bodies = bodies(base, graph, rows, waits);
    let mut told = measured(&bodies, graph, rows, &of_programs(waits, &bodies), profiled);
    let mut candidates: Vec<(&Body, u32)> = Vec::new();
    for body in &bodies {
        let Some(words) = words(&body.file).filter(|_| !told.iter().any(|known| std::ptr::eq(known.body, body))) else {
            continue;
        };
        if let Some(found) = read_from_source(graph, body, &words, rows, (wall, profiled)) {
            told.push(found);
        } else if let Some((line, _)) = body.lines.iter().find(|(_, l)| calls(&format!("{l} "), words.sleeps)) {
            candidates.push((body, *line));
        }
    }
    let mut out: Vec<Value> = told.iter().map(|told| issue(told, row(rows, told.body))).collect();
    // A sampler of the processor sees nothing while the program sleeps: what the plain run spent off the
    // processor is waiting, and the functions with a wait in them are where it can come from.
    let waiting = cpu.map_or(0.0, |cpu| (wall - cpu).max(0.0));
    if out.is_empty() && !candidates.is_empty() && waiting >= MIN_RUN_SECONDS && waiting >= MIN_RUN_SHARE * wall {
        candidates.truncate(MAX_CANDIDATES);
        let share = waiting / wall;
        let names: Vec<String> = candidates.iter().map(|(b, _)| format!("`{}`", b.name)).collect();
        let locations: Vec<Value> = candidates
            .iter()
            .map(|(b, at)| {
                json!({"file": b.file, "line": at, "end_line": at,
                    "note": "contains a wait call (inferred from source, not timed)"})
            })
            .collect();
        let targets: Vec<Value> =
            candidates.iter().map(|(b, _)| json!({"file": b.file, "name": b.name, "line": b.line})).collect();
        let title = format!(
            "{:.0}% of the run is waiting, not timed per function. May come from (inferred from source): {}",
            share * 100.0,
            names.join(", ")
        );
        out.push(json!({"id": "idle-wait:run", "kind": "idle-wait", "title": title, "targets": targets,
            "share": share.clamp(0.0, 1.0), "strategies": ["concurrency"], "portable": false, "locations": locations,
            "evidence": [{"label": "time waiting", "value": format!("{waiting:.3}s")}],
            "risk": "medium", "blockers": [], "certainty": "inferred"}));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use fa_core::Language;

    fn scan(file: &str, language: Language, source: &str, rows: Value, cpu: f64) -> Vec<(String, String, String)> {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(file), source).unwrap();
        let graph = Graph { files: vec![fa_graph::index_file(file, source, language)] };
        find(dir.path(), &graph, rows.as_array().unwrap(), &[], (1.0, Some(cpu)), 1.0)
            .iter()
            .map(|i| {
                let text = |v: &Value| v.as_str().unwrap().to_owned();
                (text(&i["kind"]), text(&i["targets"][0]["name"]), text(&i["certainty"]))
            })
            .collect()
    }

    fn found(kind: &str, name: &str, certainty: &str) -> Vec<(String, String, String)> {
        vec![(kind.into(), name.into(), certainty.into())]
    }

    #[test]
    fn godot_waits_are_inferred_only_for_dedicated_functions() {
        let rows = json!([{"file":"a.gd","name":"work","line":2,"share":0.8}]);
        for (body, kind) in [
            ("OS.delay_msec(10)", "idle-wait"),
            ("mutex.lock()\n    mutex.unlock()", "lock-wait"),
            ("OS.execute(\"tool\", [])", "process"),
            ("for i in range(100):\n        FileAccess.get_file_as_string(\"res://data\")", "repeated-io"),
            ("for i in paths:\n        FileAccess.get_file_as_bytes(i)", "io-in-loop"),
        ] {
            let source = format!("func work():\n    {body}\n");
            assert_eq!(scan("a.gd", Language::GDScript, &source, rows.clone(), 1.0), found(kind, "work", "inferred"));
        }
        for body in ["OS.execute(\"tool\", [])\n    compute()", "FileAccess.open(path, FileAccess.WRITE)"] {
            let source = format!("func work():\n    {body}\n");
            assert!(scan("a.gd", Language::GDScript, &source, rows.clone(), 1.0).is_empty());
        }
    }

    #[test]
    fn a_line_timed_asleep_is_measured() {
        let source = "fn pause() {\n    for _ in 0..10 {\n        sleep(Duration::from_millis(50));\n    }\n}\n";
        let rows = json!([{"file": "a.rs", "name": "pause", "line": 1, "share": 0.35, "lines": [[3, 0.35]]}]);
        assert_eq!(scan("a.rs", Language::Rust, source, rows, 0.5), found("idle-wait", "pause", "measured"));
    }

    #[test]
    fn functions_that_only_sleep_are_inferred_without_line_times() {
        for (file, language, source, name) in [
            ("a.sh", Language::Shell, "pause() { local i; for ((i=0;i<10;i++)); do sleep 0.05; done; }\n", "pause"),
            (
                "a.ps1",
                Language::PowerShell,
                "function Wait-Work { for ($i = 0; $i -lt 10; $i++) { Start-Sleep -Milliseconds 50 } }\n",
                "Wait-Work",
            ),
        ] {
            let rows = json!([{"file": file, "name": name, "line": 1, "share": 0.6}]);
            assert_eq!(scan(file, language, source, rows, 0.9), found("idle-wait", name, "inferred"), "{file}");
        }
    }

    #[test]
    fn a_function_that_also_works_stays_what_the_profile_says() {
        let source = "work() { local i; for ((i=0;i<10;i++)); do grep x file.txt; sleep 0.05; done; }\n";
        let rows = json!([{"file": "a.sh", "name": "work", "line": 1, "share": 0.6}]);
        assert!(scan("a.sh", Language::Shell, source, rows, 0.9).is_empty());
    }

    #[test]
    fn a_wait_goes_to_the_function_whose_last_call_became_a_jump() {
        let dir = tempfile::tempdir().unwrap();
        let main = "fn main() {\n    for i in 0..3 {\n        notify::send(i);\n    }\n}\n";
        let notify = "pub fn send(i: u32) {\n    sleep(Duration::from_millis(50));\n}\n";
        for (name, text) in [("main.rs", main), ("notify.rs", notify)] {
            std::fs::write(dir.path().join(name), text).unwrap();
        }
        let files = [("main.rs", main), ("notify.rs", notify)]
            .map(|(name, text)| fa_graph::index_file(name, text, fa_core::Language::Rust));
        let graph = Graph { files: files.to_vec() };
        let wait = |line| Wait {
            kind: WaitKind::Sleep,
            file: "main.rs".into(),
            name: "main".into(),
            line,
            seconds: 0.6,
            count: None,
            distinct: None,
            what: None,
        };
        let mut rows = vec![json!({"file":"main.rs","name":"main","line":1,"self":0.7,"total":1.0,"share":0.7})];
        let mut waits = [wait(3)];
        jumped(dir.path(), &mut rows, &mut waits, 1.0, || Some(graph.clone()));
        assert_eq!((waits[0].file.as_str(), waits[0].name.as_str(), waits[0].line), ("notify.rs", "send", 2));
        assert!((rows[0]["share"].as_f64().unwrap() - 0.1).abs() < 1e-9 && rows[1]["name"] == "send", "{rows:?}");
        // A line that calls nothing of the project that waits keeps its time.
        let mut waits = [wait(2)];
        jumped(dir.path(), &mut rows, &mut waits, 1.0, || Some(graph.clone()));
        assert_eq!(waits[0].name, "main");
        assert_eq!(called("total += notify::send(i, f (x));"), ["send", "f"]);
    }

    #[test]
    fn reading_what_a_program_says_is_waiting_for_that_program() {
        let source = "#include <stdio.h>\n\nint version(void) {\n    char line[99];\n    FILE *p = _popen(\"git\", \"r\");\n    fgets(line, 99, p);\n    return _pclose(p);\n}\n\nint rate(FILE *f) {\n    char line[99];\n    return fgets(line, 99, f) != 0;\n}\n";
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.c"), source).unwrap();
        let graph = Graph { files: vec![fa_graph::index_file("a.c", source, Language::C)] };
        let read = |name: &str, line| Wait {
            kind: WaitKind::Read,
            file: "a.c".into(),
            name: name.into(),
            line,
            seconds: 0.4,
            count: None,
            distinct: None,
            what: None,
        };
        let waits = [read("version", 6), read("rate", 12)];
        let bodies = bodies(dir.path(), &graph, &[], &waits);
        let kinds: Vec<WaitKind> = of_programs(&waits, &bodies).iter().map(|wait| wait.kind).collect();
        assert_eq!(kinds, [WaitKind::Process, WaitKind::Read]);
    }

    #[test]
    fn a_sleep_that_waits_for_something_is_polling() {
        let source = "package main\nfunc wait() {\n\tfor !ready() {\n\t\ttime.Sleep(time.Second)\n\t}\n}\n";
        let rows = json!([{"file": "a.go", "name": "wait", "line": 2, "share": 0.5, "lines": [[4, 0.5]]}]);
        assert_eq!(scan("a.go", Language::Go, source, rows, 0.1), found("polling", "wait", "measured"));
    }

    #[test]
    fn time_off_the_processor_is_put_to_the_run() {
        let source = "package main\nfunc busy() {}\nfunc pause() {\n\ttime.Sleep(time.Second)\n}\n";
        let rows = json!([{"file": "a.go", "name": "busy", "line": 2, "self": 0.4}]);
        assert_eq!(scan("a.go", Language::Go, source, rows.clone(), 0.4), found("idle-wait", "pause", "inferred"));
        // The processor was busy all along.
        assert!(scan("a.go", Language::Go, source, rows, 0.95).is_empty());
    }

    #[test]
    fn words_in_strings_and_comments_are_not_calls() {
        let source = "pause() { echo \"sleep 5\"; } # sleep 1\n";
        let rows = json!([{"file": "a.sh", "name": "pause", "line": 1, "share": 0.9}]);
        assert!(scan("a.sh", Language::Shell, source, rows, 0.0).is_empty());
    }
}
