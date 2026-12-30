//! What happens to the probe when the program does awkward things: writes files, exits, is killed, is
//! decorated with objects, runs in several processes.

use crate::testkit::{Probed, Project, python, run_probed};
use fa_core::SymbolRef;
use fa_core::capture::{Case, CaseOrigin};
use fa_core::protocol::{ProbeFunction, ProbeMode, ProbeReport};
use serde_json::json;

fn capture_run(files: &[(&str, &str)], targets: &[&str], edge_cases: bool, args: &[&str]) -> (Project, Probed) {
    let project = Project::new(files);
    let mut spec = project.spec(ProbeMode::Capture);
    spec.targets = targets.iter().map(|t| SymbolRef::new("app.py", *t, 0)).collect();
    spec.edge_cases = edge_cases;
    let run = run_probed(&project, &spec, args);
    (project, run)
}

fn cases_of<'a>(run: &'a Probed, name: &str) -> Vec<&'a Case> {
    let id = format!("app.py::{name}");
    run.cases.iter().filter(|c| c.target == id).collect()
}

fn edges_of<'a>(run: &'a Probed, name: &str) -> Vec<&'a Case> {
    cases_of(run, name).into_iter().filter(|c| c.origin == CaseOrigin::Edge).collect()
}

fn function<'a>(report: &'a ProbeReport, name: &str) -> &'a ProbeFunction {
    report.functions.iter().find(|f| f.project && f.name == name).unwrap_or_else(|| panic!("no function {name}"))
}

fn report_of<'a>(run: &'a Probed, script: &str) -> &'a ProbeReport {
    run.reports.iter().find(|r| r.argv.iter().any(|a| a.ends_with(script))).unwrap_or_else(|| {
        panic!("no report for {script}: {:?}", run.reports.iter().map(|r| &r.argv).collect::<Vec<_>>())
    })
}

// ------------------------------------------------------------------ boundary inputs must not touch the world

const TOUCHY: &str = r#"
import os, socket, subprocess, sys, threading

def save(name, data):
    with open(name, "w", encoding="utf-8") as f:
        f.write(data)
    return len(data)

def append_log(line):
    with open("log.txt", "a") as f:
        f.write(line + "\n")
    return line.upper()

def remove(name):
    try:
        os.remove(name)
    except OSError:
        pass
    return name

def tool(arg):
    return subprocess.run([sys.executable, "-c", "pass"]).returncode + len(arg)

def ping(port):
    with socket.create_connection(("127.0.0.1", port)):
        pass
    return port

def noisy(text):
    print("noisy saw", text)
    return text[::-1]

def pure(text):
    return text + "!"

def main():
    save("out.txt", "hello")
    append_log("first")
    remove("nothing.txt")
    tool("abc")
    server = socket.socket()
    server.bind(("127.0.0.1", 0))
    server.listen(1)
    ping(server.getsockname()[1])
    server.close()
    noisy("abc")
    pure("abc")

if __name__ == "__main__":
    main()
"#;

#[test]
fn boundary_inputs_never_write_files_start_processes_or_open_sockets() {
    let (project, run) = capture_run(
        &[("app.py", TOUCHY)],
        &["save", "append_log", "remove", "tool", "ping", "noisy", "pure"],
        true,
        &["app.py"],
    );
    assert!(run.success, "{}", run.stderr);
    for name in ["save", "append_log", "remove", "tool", "ping"] {
        assert!(edges_of(&run, name).is_empty(), "{name} touches the outside world: no boundary inputs");
        assert_eq!(cases_of(&run, name).len(), 1, "{name}: only the recorded call");
    }
    assert!(!edges_of(&run, "noisy").is_empty(), "printing is not touching the world");
    assert!(!edges_of(&run, "pure").is_empty());
    let mut files: Vec<String> = std::fs::read_dir(&project.root)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n != "__pycache__")
        .collect();
    files.sort();
    assert_eq!(files, ["app.py", "log.txt", "out.txt"], "no file with an invented name was written");
    assert_eq!(
        std::fs::read_to_string(project.root.join("log.txt")).unwrap().replace("\r\n", "\n"),
        "first\n",
        "the side effect ran once"
    );
    assert_eq!(
        run.stdout.matches("noisy saw").count(),
        1,
        "what a boundary input prints is not the program's output: {}",
        run.stdout
    );
}

#[test]
fn a_boundary_input_that_reaches_for_the_world_is_dropped_not_recorded() {
    // The recorded call never writes (it takes the `if` branch only for text). A boundary input (the empty
    // string) does: the write is refused, the case is dropped and nothing lands on disk.
    let app = r#"
def maybe_write(text):
    if not text:
        with open("surprise.txt", "w") as f:
            f.write("boom")
    return len(text)

maybe_write("abc")
"#;
    let (project, run) = capture_run(&[("app.py", app)], &["maybe_write"], true, &["app.py"]);
    assert!(run.success, "{}", run.stderr);
    assert!(!project.root.join("surprise.txt").exists(), "the refused write never happened");
    for case in edges_of(&run, "maybe_write") {
        assert_ne!(case.args, [json!("")], "the case that tried to write is not kept: {case:?}");
    }
    assert!(
        run.main().notes.iter().any(|n| n.contains("maybe_write") && n.contains("outside")),
        "{:?}",
        run.main().notes
    );
}

#[test]
fn a_boundary_input_is_not_asked_when_it_equals_a_recorded_call() {
    let app = "def echo(x):\n    return x\n\necho([1])\necho([])\necho([1, 1])\n";
    let (_p, run) = capture_run(&[("app.py", app)], &["echo"], true, &["app.py"]);
    let mut seen = std::collections::BTreeSet::new();
    for case in cases_of(&run, "echo") {
        assert!(seen.insert(serde_json::to_string(&case.args).unwrap()), "a repeated input: {case:?}");
    }
    assert_eq!(edges_of(&run, "echo").iter().filter(|c| c.args == [json!([])]).count(), 0, "[] was recorded already");
}

// -------------------------------------------------------------- the report survives what a target does

#[test]
fn a_target_that_exits_on_a_boundary_input_leaves_every_case_and_the_report() {
    let app = r#"
import os, sys

def check(x):
    if x < 0:
        sys.exit("negative")
    return x + 1

def hard(x):
    if x == 0:
        os._exit(3)
    return x * 2

def other(s):
    return s.upper()

print(check(5), hard(4), other("a"))
"#;
    let (_p, run) = capture_run(&[("app.py", app)], &["check", "hard", "other"], true, &["app.py"]);
    assert!(run.success, "the program's own exit code is untouched: {}", run.stderr);
    assert!(run.stdout.contains("6 8 A"), "{}", run.stdout);
    assert!(!run.stderr.contains("SystemExit"), "nothing is printed to the user's stderr: {}", run.stderr);
    assert_eq!(run.reports.len(), 1, "the report is written");
    assert_eq!(cases_of(&run, "check").iter().filter(|c| c.origin == CaseOrigin::Recorded).count(), 1);
    let exits: Vec<&Case> = edges_of(&run, "check")
        .into_iter()
        .filter(|c| c.raised.as_ref().is_some_and(|r| r.type_name == "SystemExit" && r.message == "negative"))
        .collect();
    assert!(
        !exits.is_empty(),
        "a boundary input that makes the original raise is a valid case: {:?}",
        edges_of(&run, "check")
    );
    assert!(edges_of(&run, "hard").iter().all(|c| c.args != [json!(0)]), "os._exit is refused during boundary inputs");
    assert!(!edges_of(&run, "other").is_empty(), "the targets after it are still asked");
}

#[test]
fn a_program_that_calls_os_exit_keeps_its_recorded_cases() {
    let app = "import os\n\ndef sq(x):\n    return x * x\n\nsq(3)\nsq(4)\nos._exit(0)\n";
    let (_p, run) = capture_run(&[("app.py", app)], &["sq"], false, &["app.py"]);
    assert_eq!(cases_of(&run, "sq").len(), 2);
}

// ----------------------------------------------------------------------- targets that are objects

#[test]
fn a_cached_function_keeps_its_cache_methods_when_it_is_recorded() {
    let app = r#"
import functools

@functools.lru_cache(maxsize=None)
def cached(n):
    return n * 2

class K:
    @functools.lru_cache(maxsize=None)
    def m(self, x):
        return x + 1

    @staticmethod
    @functools.lru_cache(maxsize=None)
    def s(x):
        return x - 1

print(cached(3), cached(3), cached(4))
info = cached.cache_info()
print("hits", info.hits, "misses", info.misses)
cached.cache_clear()
print("after clear", cached.cache_info().currsize)
k = K()
print(k.m(1), k.m(1), K.m.cache_info().hits)
print(K.s(5), K.s.cache_info().misses)
"#;
    let (_p, run) = capture_run(&[("app.py", app)], &["cached", "K.m", "K.s"], false, &["app.py"]);
    assert!(run.success, "the program still works: {}", run.stderr);
    assert!(run.stdout.contains("6 6 8"), "{}", run.stdout);
    assert!(run.stdout.contains("hits 1 misses 2"), "{}", run.stdout);
    assert!(run.stdout.contains("after clear 0"), "{}", run.stdout);
    assert!(run.stdout.contains("2 2 1"), "{}", run.stdout);
    assert!(run.stdout.contains("4 1"), "{}", run.stdout);
    let calls = cases_of(&run, "cached");
    assert_eq!(calls.len(), 3, "{calls:?}");
    assert_eq!(calls[0].args, [json!(3)]);
    assert_eq!(calls[0].result, Some(json!(6)));
    assert_eq!(cases_of(&run, "K.m").len(), 2);
    assert_eq!(cases_of(&run, "K.s").len(), 1);
}

// ------------------------------------------------------------------------------------------ census

#[test]
fn census_does_not_invoke_custom_iteration_and_drops_incomplete_input_estimates() {
    let app = r#"
reads = []
class Rows(list):
    def __iter__(self):
        reads.append("iter")
        return super().__iter__()
    def __len__(self):
        reads.append("length")
        return super().__len__()
class Hidden:
    __slots__ = ()
    def __len__(self):
        reads.append("length")
        return 2
    def __hash__(self):
        reads.append("hash")
        return 0
    def __repr__(self):
        reads.append("repr")
        return "example"

def sample(x):
    pass
def cap(x):
    pass
def unknown(x):
    pass
def numbers(x):
    pass

sample(Rows([1, 2]))
sample(Rows([1, 3]))
unknown(Hidden())
for i in range(410002):
    cap(i)
for value in [-1, -2, 0.0, -0.0]:
    numbers(value)
print(reads)
"#;
    let project = Project::new(&[("app.py", app)]);
    let mut spec = project.spec(ProbeMode::Census);
    spec.targets = ["sample", "unknown", "cap", "numbers"].iter().map(|n| SymbolRef::new("app.py", *n, 0)).collect();
    let run = run_probed(&project, &spec, &["app.py"]);
    assert!(run.success, "{}", run.stderr);
    assert_eq!(run.stdout.trim(), "[]");
    let report = run.main();
    let seen = |name: &str| (function(report, name).calls, function(report, name).distinct_args);
    assert_eq!(seen("sample"), (Some(2), Some(2)));
    assert_eq!(seen("numbers"), (Some(4), Some(4)));
    assert_eq!(seen("unknown"), (Some(1), None));
    assert_eq!(seen("cap"), (Some(410_002), None));
    assert!(report.notes.iter().any(|n| n.contains("cap") && n.contains("distinct")));
}

#[test]
fn census_gives_up_on_inputs_too_large_to_compare_and_still_counts_the_calls() {
    // Each call hands over a graph of some 60,000 values: comparing them all would take minutes.
    let app = r#"
class Node:
    def __init__(self, n):
        self.rows = [[[n, i, j] for j in range(20)] for i in range(50)]

nodes = {i: Node(i) for i in range(60)}

def visit(tree, i):
    return i

def small(i):
    return i

for i in range(3000):
    visit(nodes, i)
    small(i)
"#;
    let project = Project::new(&[("app.py", app)]);
    let mut spec = project.spec(ProbeMode::Census);
    spec.targets = ["visit", "small"].iter().map(|n| SymbolRef::new("app.py", *n, 0)).collect();
    let started = std::time::Instant::now();
    let run = run_probed(&project, &spec, &["app.py"]);
    assert!(run.success, "{}", run.stderr);
    assert!(started.elapsed().as_secs() < 30, "{:?}", started.elapsed());
    let report = run.main();
    let seen = |name: &str| (function(report, name).calls, function(report, name).distinct_args);
    assert_eq!(seen("visit"), (Some(3000), None));
    assert_eq!(seen("small"), (Some(3000), Some(3000)));
    assert!(
        report.notes.iter().any(|n| n.contains("visit") && n.contains("too large to compare")),
        "{:?}",
        report.notes
    );
}

#[test]
fn census_stops_reading_objects_that_never_come_back() {
    let app = r#"
class Row:
    def __init__(self, n):
        self.cells = [n + j for j in range(30)]

def visit(row):
    return row

for i in range(3000):
    visit(Row(i))
"#;
    let project = Project::new(&[("app.py", app)]);
    let mut spec = project.spec(ProbeMode::Census);
    spec.targets = vec![SymbolRef::new("app.py", "visit", 0)];
    let run = run_probed(&project, &spec, &["app.py"]);
    assert!(run.success, "{}", run.stderr);
    let report = run.main();
    let visit = function(report, "visit");
    assert_eq!((visit.calls, visit.distinct_args), (Some(3000), None));
    assert!(report.notes.iter().any(|n| n.contains("nearly every one of the first was new")), "{:?}", report.notes);
}

#[test]
fn census_tells_instances_apart_by_their_fields_not_by_their_class_name() {
    let app = r#"
from dataclasses import dataclass

@dataclass
class Order:
    id: int
    lines: list

class Plain:
    def __init__(self, n):
        self.n = n

def price(o):
    return sum(o.lines)

def same_again(o):
    return o.id

def plain(p):
    return p.n

def deep(x):
    return x

for i in range(100):
    price(Order(i, [i, i + 1]))
for _ in range(50):
    same_again(Order(7, [1, 2]))
for i in range(30):
    plain(Plain(i % 5))
for i in range(100):
    deep((((((i,),),),),))
"#;
    let project = Project::new(&[("app.py", app)]);
    let mut spec = project.spec(ProbeMode::Census);
    spec.targets = ["price", "same_again", "plain", "deep"].iter().map(|n| SymbolRef::new("app.py", *n, 0)).collect();
    let run = run_probed(&project, &spec, &["app.py"]);
    assert!(run.success, "{}", run.stderr);
    let report = run.main();
    let seen = |name: &str| (function(report, name).calls, function(report, name).distinct_args);
    assert_eq!(seen("price"), (Some(100), Some(100)), "different orders are different argument sets");
    assert_eq!(seen("same_again"), (Some(50), Some(1)), "equal orders in new instances are one argument set");
    assert_eq!(seen("plain"), (Some(30), Some(5)));
    assert_eq!(seen("deep"), (Some(100), Some(100)), "nested tuples deeper than three levels still tell apart");
}

// ----------------------------------------------------------------- several processes, one set of ids

#[test]
fn case_ids_are_unique_for_a_target_even_when_several_processes_record_it() {
    let app = r#"
import subprocess, sys

def sq(x):
    return x * x

if len(sys.argv) > 1:
    sq(int(sys.argv[1]))
else:
    sq(3)
    subprocess.run([sys.executable, "app.py", "7"], check=True)
    subprocess.run([sys.executable, "app.py", "8"], check=True)
"#;
    let (_p, run) = capture_run(&[("app.py", app)], &["sq"], true, &["app.py"]);
    assert!(run.success, "{}", run.stderr);
    assert_eq!(run.reports.len(), 3, "one report per process");
    let cases = cases_of(&run, "sq");
    assert!(cases.len() >= 3);
    let ids: std::collections::BTreeSet<&str> = cases.iter().map(|c| c.id.as_str()).collect();
    assert_eq!(
        ids.len(),
        cases.len(),
        "no two cases of one target share an id: {:?}",
        cases.iter().map(|c| &c.id).collect::<Vec<_>>()
    );
    assert!(cases.iter().any(|c| c.id == "r1"), "the first process keeps the plain ids");
    assert!(cases.iter().any(|c| c.id.starts_with("r1p")), "a later process adds its pid");
}

// --------------------------------------------------------------------------------- the clock, indirectly

#[test]
fn a_function_that_reads_the_clock_through_a_helper_still_gets_boundary_inputs() {
    let app = r#"
import datetime

def stamp():
    return datetime.datetime.now()

def middle():
    return stamp()

def outer(x):
    return middle().year + x

def plain(x):
    return x + 1

outer(1)
plain(1)
"#;
    let (_p, run) = capture_run(&[("app.py", app)], &["outer", "plain"], true, &["app.py"]);
    let outer = cases_of(&run, "outer");
    assert!(outer[0].effects.is_empty(), "the clock is pinned in replay, never recorded: {:?}", outer[0].effects);
    assert!(
        !edges_of(&run, "outer").is_empty(),
        "reading the clock is not touching the outside world: the original is asked about boundary inputs"
    );
    assert!(cases_of(&run, "plain")[0].effects.is_empty());
}

// -------------------------------------------------------------------------------------- memory budget

#[test]
fn recorded_calls_stop_being_kept_when_they_add_up_to_too_much() {
    let app = "def big(s):\n    return len(s)\n\nfor i in range(100):\n    big('x' * (1024 * 1024) + str(i))\n";
    let project = Project::new(&[("app.py", app)]);
    let mut spec = project.spec(ProbeMode::Capture);
    spec.targets = vec![SymbolRef::new("app.py", "big", 0)];
    spec.edge_cases = false;
    spec.limit = 300;
    let run = run_probed(&project, &spec, &["app.py"]);
    assert!(run.success, "{}", run.stderr);
    let cases = cases_of(&run, "big");
    assert_eq!(cases.len(), 100, "every call has a line");
    let kept = cases.iter().filter(|c| c.usable()).count();
    assert!((40..=65).contains(&kept), "about 64 MiB of 1 MiB calls: {kept}");
    assert_eq!(run.main().calls_seen["app.py::big"], json!(100), "calls are all counted");
    assert!(run.main().notes.iter().any(|n| n.contains("limited")), "{:?}", run.main().notes);
}

// -------------------------------------------------------------------------------- imports from elsewhere

#[test]
fn modules_imported_from_a_zip_archive_are_timed_too() {
    let version = std::process::Command::new(python())
        .args(["-c", "import sys; print(sys.version_info >= (3, 10))"])
        .output()
        .unwrap();
    if String::from_utf8_lossy(&version.stdout).trim() != "True" {
        eprintln!("skipping: zipimporter has no exec_module before Python 3.10");
        return;
    }
    let app = r#"
import sys, zipfile
with zipfile.ZipFile("libs.zip", "w") as z:
    z.writestr("zipped_mod.py", "import json\nVALUE = sum(range(200000))\n")
sys.path.insert(0, "libs.zip")
import zipped_mod
print(zipped_mod.VALUE)
"#;
    let project = Project::new(&[("app.py", app)]);
    let run = run_probed(&project, &project.spec(ProbeMode::Profile), &["app.py"]);
    assert!(run.success, "{}", run.stderr);
    let found = run.main().imports.iter().find(|i| i.module == "zipped_mod");
    assert!(found.is_some(), "{:?}", run.main().imports.iter().map(|i| &i.module).collect::<Vec<_>>());
    assert!(found.unwrap().total_s > 0.0);
}

// ------------------------------------------------------------------------- a process that is stopped

const CHILD: &str = r#"
import time

def spin():
    t = 0
    for i in range(200000):
        t += i
    return t

def main():
    start = time.time()
    ready = False
    while time.time() - start < 40:
        spin()
        # Long enough for several one-second saves on a slow, busy machine before the kill.
        if not ready and time.time() - start > 4.5:
            ready = True
            with open("ready.txt", "w") as f:
                f.write("1")

main()
"#;

const DRIVER: &str = r#"
import os, signal, subprocess, sys, time

how = sys.argv[1]
flags = subprocess.CREATE_NEW_PROCESS_GROUP if os.name == "nt" else 0
if os.path.exists("ready.txt"):
    os.remove("ready.txt")
child = subprocess.Popen([sys.executable, "child.py"], creationflags=flags)
for _ in range(400):
    if os.path.exists("ready.txt"):
        break
    time.sleep(0.05)
if how == "kill":
    child.kill()
elif how == "terminate":
    child.terminate()
else:
    child.send_signal(signal.CTRL_BREAK_EVENT)
child.wait(30)
print("stopped", how)
"#;

fn stopped(how: &str) -> Probed {
    let project = Project::new(&[("child.py", CHILD), ("driver.py", DRIVER)]);
    let run = run_probed(&project, &project.spec(ProbeMode::Profile), &["driver.py", how]);
    assert!(run.success, "{}", run.stderr);
    assert!(run.stdout.contains("stopped"), "{}", run.stdout);
    run
}

#[test]
fn a_process_that_is_killed_hard_still_leaves_what_it_had_a_second_ago() {
    let run = stopped("kill");
    let report = report_of(&run, "child.py");
    assert!(function(report, "spin").self_s > 0.3, "{:?}", function(report, "spin"));
    assert!(report.wall_s > 0.5);
}

#[test]
fn a_process_that_is_asked_to_stop_writes_its_report_first() {
    let how = if cfg!(windows) { "break" } else { "terminate" };
    let run = stopped(how);
    let report = report_of(&run, "child.py");
    assert!(function(report, "spin").self_s > 0.3, "{:?}", function(report, "spin"));
    assert!(report.wall_s > 2.0, "the report was written when the signal came, not a second before: {}", report.wall_s);
}

#[test]
fn workers_that_a_pool_terminates_still_leave_their_recorded_calls() {
    let app = r#"
import multiprocessing

def sq(x):
    return x * x

if __name__ == "__main__":
    with multiprocessing.Pool(2) as pool:
        print(pool.map(sq, range(6)))
"#;
    let (_p, run) = capture_run(&[("app.py", app)], &["sq"], false, &["app.py"]);
    assert!(run.success, "{}", run.stderr);
    assert!(run.stdout.contains("[0, 1, 4, 9, 16, 25]"), "{}", run.stdout);
    let mut args: Vec<i64> =
        cases_of(&run, "sq").iter().filter_map(|c| c.args.first().and_then(serde_json::Value::as_i64)).collect();
    args.sort_unstable();
    assert_eq!(args, [0, 1, 2, 3, 4, 5], "all six calls, made in worker processes that were terminated");
}
