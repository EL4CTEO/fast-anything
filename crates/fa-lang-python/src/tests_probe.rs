//! The probe: profile, census and capture modes, run by the real Python on temporary projects.

use crate::testkit::{
    Probed, Project, project_names, python, run_probed, run_probed_in, run_probed_outside, tools_venv, venv_python,
};
use fa_core::capture::{Case, CaseOrigin};
use fa_core::profile::IoKind;
use fa_core::protocol::{ProbeFunction, ProbeMode, ProbeReport};
use fa_core::{SymbolRef, wire};
use serde_json::json;

const HOT: &str = r#"
import time

def inner(n):
    s = 0
    for i in range(n):
        s += i * i
    return s

def hot(n):
    t = 0
    for _ in range(20):
        t += inner(n)
    return t

def cold():
    return sum(range(10))

if __name__ == "__main__":
    hot(150000)
    cold()
    print("done")
"#;

fn function<'a>(report: &'a ProbeReport, name: &str) -> &'a ProbeFunction {
    report
        .functions
        .iter()
        .find(|f| f.project && f.name == name)
        .unwrap_or_else(|| panic!("no project function {name}: {:?}", project_names(report)))
}

fn profile(project: &Project, script: &str) -> Probed {
    let mut spec = project.spec(ProbeMode::Profile);
    spec.interval_s = 0.002;
    let run = run_probed(project, &spec, &[script]);
    assert!(run.success, "the script failed: {}", run.stderr);
    run
}

// ------------------------------------------------------------------------------------------ profile

#[test]
fn a_hot_function_and_its_helper_get_the_time_in_the_right_places() {
    let project = Project::new(&[("app.py", HOT)]);
    let run = profile(&project, "app.py");
    assert!(run.stdout.contains("done"), "the program's own output is untouched");
    let report = run.main();
    assert_eq!(report.language, fa_core::Language::Python);
    assert!(report.pid > 0);
    assert!(report.argv.iter().any(|a| a == "app.py"), "{:?}", report.argv);
    assert!(
        (0.0019..0.05).contains(&report.interval_s),
        "the report states the interval that was really measured, not the one asked for: {}",
        report.interval_s
    );
    assert!(report.wall_s > 0.05, "{}", report.wall_s);
    assert!(report.cpu_s.is_some_and(|c| c > 0.0));
    assert!(report.peak_rss_bytes.is_some_and(|b| b > 1_000_000));
    let inner = function(report, "inner");
    let hot = function(report, "hot");
    assert_eq!(inner.file, "app.py", "project files are relative with forward slashes");
    assert_eq!(inner.line, 4, "the def line, not the line being run");
    assert_eq!(hot.line, 10);
    let total: f64 = report.functions.iter().map(|f| f.self_s).sum();
    assert!(
        total > 0.5 * report.wall_s,
        "the samples cover most of the run, not a tenth of it: {total} of {}",
        report.wall_s
    );
    assert!(inner.self_s > 0.6 * total, "the loop is where the time is: {} of {}", inner.self_s, total);
    assert!(hot.self_s < inner.self_s / 5.0, "the caller only loops 20 times");
    assert!(hot.total_s >= inner.total_s * 0.95, "hot's total includes inner's: {} vs {}", hot.total_s, inner.total_s);
    assert!(hot.total_s <= report.wall_s * 1.05);
    assert!(
        !report.functions.iter().any(|f| f.name.contains("<listcomp>")),
        "comprehension frames are folded into their parent"
    );
}

const SHARES: &str = r#"
import sys

def a(n):
    t = 0
    for i in range(n):
        t += i * i
    return t

def b(n):
    t = 0
    for i in range(n):
        t += i * i
    return t

def c(n):
    t = 0
    for i in range(n):
        t += i * i
    return t

def main(rounds):
    for _ in range(rounds):
        a(60000)
        b(30000)
        c(10000)

main(int(sys.argv[1]))
"#;

#[test]
fn the_lines_that_take_the_time_are_known_and_reading_them_loads_nothing() {
    let project = Project::new(&[("app.py", HOT)]);
    let run = profile(&project, "app.py");
    let report = run.main();
    let heaviest = |name: &str| function(report, name).lines.first().copied().unwrap_or_default();
    let (inner, hot) = (heaviest("inner"), heaviest("hot"));
    assert!([6, 7].contains(&inner.0), "{inner:?}");
    assert_eq!(hot.0, 13, "a caller waits at the line with the call");
    assert!(hot.1 > function(report, "hot").total_s * 0.8, "{hot:?}");
    for module in ["dis", "bisect", "opcode"] {
        assert!(!report.imports.iter().any(|i| i.module == module), "the probe loaded {module}: {:?}", report.imports);
    }
}

#[test]
fn shares_follow_the_real_cost_on_short_runs_and_long_ones() {
    // True shares are 60 / 30 / 10 of the loop work. A sampler that is late for its first look, or that
    // only runs at the GIL's pace, reports a tenth of the run or puts everything on one function.
    let shares = |rounds: &str| {
        let project = Project::new(&[("shares.py", SHARES)]);
        let mut spec = project.spec(ProbeMode::Profile);
        spec.interval_s = 0.002;
        let run = run_probed(&project, &spec, &["shares.py", rounds]);
        assert!(run.success, "{}", run.stderr);
        let report = run.main();
        // The probe's own work is an entry of its own and not the program's time.
        let total: f64 = report.functions.iter().filter(|f| f.name != "(probe)").map(|f| f.self_s).sum();
        let share = |name: &str| {
            report.functions.iter().find(|f| f.project && f.name == name).map_or(0.0, |f| f.self_s) / total
        };
        (total, report.wall_s, share("a"), share("b"), share("c"))
    };

    // The sampler's thread gets its turns from the system: on a busy or throttled machine (a macOS CI
    // runner) they come every few tens of milliseconds, not every two. So the runs are sized by time,
    // not by rounds, and each has three tries: a handful of samples can land badly once.
    let (_, wall6, ..) = shares("6");
    let per_round = wall6.max(0.0005) / 6.0;
    let rounds = |secs: f64, least: u32, most: u32| {
        (secs / per_round).ceil().clamp(f64::from(least), f64::from(most)).to_string()
    };
    let tries = |rounds: &str, holds: &dyn Fn(f64, f64, f64) -> bool| {
        let mut seen = Vec::new();
        let held = (0..3).any(|_| {
            let (total, wall, a, b, c) = shares(rounds);
            seen.push(format!("{a:.2} {b:.2} {c:.2} ({total:.3} of {wall:.3} s)"));
            total > 0.5 * wall && holds(a, b, c)
        });
        assert!(held, "rounds {rounds}, three tries: {seen:?}");
    };

    // About a second: the order is a, b, c, with a near 60% and b near 30%.
    tries(&rounds(1.0, 60, 600), &|a, b, c| a > b && b > c && (0.40..0.85).contains(&a) && b > 0.10);
    // Under a tenth of a second there are only a few samples: the biggest is still biggest, and c (10%
    // of the run) can fall between two samples.
    tries(&rounds(0.08, 6, 60), &|a, b, c| a > c && a + b > 0.6);
}

#[test]
fn legacy_timer_falls_back_and_closes_after_sampler_failure() {
    let project = Project::new(&[(
        "app.py",
        r#"import fast_probe as fp, types
live = fp.PROBE
live.stop = True
live.thread.join(1)
assert not live.thread.is_alive()
saved = fp.sys, fp._legacy_sample_timer
seen = []
def unavailable():
    raise OSError("no high resolution timer")
def fail(pause):
    seen.append(pause)
    raise RuntimeError("interrupted")
try:
    fp.sys = types.SimpleNamespace(platform="win32", version_info=(3, 10))
    fp._legacy_sample_timer = unavailable
    live._sample_until_stopped = seen.append
    live._sample_loop()
    assert seen == [fp._sleep]
    fp._legacy_sample_timer = lambda: (42, lambda: seen.append("closed"))
    live._sample_until_stopped = fail
    try:
        live._sample_loop()
    except RuntimeError:
        pass
    assert seen == [fp._sleep, 42, "closed"]
finally:
    fp.sys, fp._legacy_sample_timer = saved
"#,
    )]);
    profile(&project, "app.py");
}

#[test]
fn sampler_budgets_only_default_windows_scans_and_accounts_for_every_gap() {
    let project = Project::new(&[(
        "app.py",
        r#"import fast_probe as fp
live = fp.PROBE
live.stop = True
live.thread.join(1)
assert not live.thread.is_alive()
saved = fp._sleep, fp.perf, fp._thread_time

def simulate(period, cpu):
    p = fp.Probe(live.spec)
    p.interval = period
    p.stop_path = None
    delays, gaps = [], []
    def sample(dt):
        gaps.append(dt)
        p.stop = len(gaps) == 129
    p._sample = sample
    fp._sleep = delays.append
    fp.perf = lambda: sum(delays)
    fp._thread_time = iter(cpu).__next__
    p._sample_until_stopped(fp._sleep)
    assert len(gaps) == 129 and abs(sum(gaps) - sum(delays)) < 1e-10
    return delays

try:
    default = [0.002] * 129
    assert simulate(0.002, [0, 0, 0]) == default
    assert simulate(0.0005, [0, 1, 2]) == [0.0005] * 129
    assert simulate(0.004, [0, 1, 2]) == [0.004] * 129
    assert simulate(0.002, []) == default
    if fp.sys.platform == 'win32':
        assert simulate(0.002, [0, 1]) == default[:64] + [0.006] * 64 + [0.002]
        assert simulate(0.002, [0, 1, 2]) == default[:64] + [0.006] * 65
    else:
        assert simulate(0.002, [0, 1, 2]) == default
finally:
    fp._sleep, fp.perf, fp._thread_time = saved
"#,
    )]);
    profile(&project, "app.py");
}

#[test]
fn cached_stacks_preserve_lines_recursion_and_callers_beyond_the_cutoff() {
    let project = Project::new(&[(
        "app.py",
        r#"import fast_probe
from types import SimpleNamespace

live = fast_probe.PROBE
live.stop = True
live.thread.join(1)
assert not live.thread.is_alive()
p = fast_probe.Probe(live.spec)
codes = [object() for _ in range(48)]
p.funcs.by_code = {id(code): i for i, code in enumerate(codes)}
p.funcs.self_t = [0.] * len(codes)
p.funcs.total_t = [0.] * len(codes)
p.main_id = -1
def take(chain, line):
    frame = None
    for i in reversed(chain):
        frame = SimpleNamespace(f_code=codes[i], f_back=frame, f_lasti=0)
    frame.f_lasti = line
    fast_probe._current_frames = lambda: {-1: frame}
    p._sample(1.)
    assert len(p._stack_plans) <= 32

original = fast_probe._current_frames
try:
    take([1, 1, 1, 2], 7)
    take([1, 1, 1, 2], 9)
    assert p.funcs.at[1, 7] == p.funcs.at[1, 9] == 1
    assert p.edges == {(1, 1): 2, (2, 1): 2}
    assert p.funcs.total_t[1] == p.funcs.self_t[1] == 2
    take([1] * 500, 7)
    take([1] * 500 + [3], 7)
    take([1] * 500 + [4], 7)
    assert p.edges[3, 1] == p.edges[4, 1] == 1
    assert p.funcs.total_t[3] == p.funcs.total_t[4] == 1
    for i in range(5, len(codes)):
        take([i], 1)
    take([1, 1, 1, 2], 9)
    assert p.edges[2, 1] == 3 and p.funcs.at[1, 9] == 2
finally:
    fast_probe._current_frames = original
"#,
    )]);
    profile(&project, "app.py");
}

#[test]
fn stack_snapshots_do_not_pin_locals_until_cyclic_gc() {
    let project = Project::new(&[(
        "app.py",
        r#"import fast_probe, gc, sys, time, weakref

# Reference-counted CPython should release each payload as its request ends.
if sys.implementation.name == "cpython" and getattr(sys, "_is_gil_enabled", lambda: True)():
    class Payload:
        pass

    refs = []
    def request():
        payload = Payload()
        refs.append(weakref.ref(payload))
        time.sleep(0.025)

    gc.collect()
    gc.disable()
    for _ in range(8):
        request()
    # Even the last in-flight snapshot has finished, without a cyclic collection.
    probe = fast_probe.PROBE
    probe.stop = True
    probe.thread.join(1)
    assert probe.samples > 0
    assert not any(ref() is not None for ref in refs), "the sampler kept request data alive"
"#,
    )]);
    profile(&project, "app.py");
}

#[test]
fn a_project_file_called_queue_is_not_mistaken_for_an_idle_wait() {
    // The sampler skips a worker thread that sits in the runtime's own wait (queue.get, Condition.wait).
    // A project file with the same name and function must be counted.
    let project = Project::new(&[
        (
            "queue.py",
            "def get():
    t = 0
    for i in range(3000000):
        t += i
    return t
",
        ),
        (
            "app.py",
            "import threading
import queue as q

worker = threading.Thread(target=q.get)
worker.start()
worker.join()
",
        ),
    ]);
    let run = profile(&project, "app.py");
    let get = function(run.main(), "get");
    assert!(get.self_s > 0.03, "a worker thread running the project's own get() is counted: {}", get.self_s);
}

#[test]
fn edges_and_stacks_use_indices_into_the_function_list() {
    let project = Project::new(&[("app.py", HOT)]);
    let report = profile(&project, "app.py").reports.remove(0);
    let index =
        |name: &str| u32::try_from(report.functions.iter().position(|f| f.project && f.name == name).unwrap()).unwrap();
    let (hot, inner) = (index("hot"), index("inner"));
    assert!(report.edges.iter().any(|e| e.caller == hot && e.callee == inner && e.total_s > 0.0), "{:?}", report.edges);
    let heaviest = &report.stacks[0];
    let names: Vec<&str> = heaviest.frames.iter().map(|&i| report.functions[i as usize].name.as_str()).collect();
    assert_eq!(names, ["<module>", "hot", "inner"], "outermost frame first");
    assert!(report.stacks.windows(2).all(|w| w[0].self_s >= w[1].self_s), "heaviest first");
}

#[test]
fn library_code_is_marked_as_not_project_and_gets_absolute_paths() {
    let project = Project::new(&[(
        "app.py",
        "import json\n\ndef work():\n    for _ in range(2000):\n        json.loads(json.dumps({'a': list(range(300))}))\n\nwork()\n",
    )]);
    let run = profile(&project, "app.py");
    let report = run.main();
    let lib: Vec<&ProbeFunction> =
        report.functions.iter().filter(|f| !f.project && f.file.to_lowercase().contains("json")).collect();
    assert!(
        !lib.is_empty(),
        "json's own functions are listed: {:?}",
        report.functions.iter().map(|f| &f.file).collect::<Vec<_>>()
    );
    assert!(
        lib.iter().all(|f| std::path::Path::new(&f.file).is_absolute()),
        "{:?}",
        lib.iter().map(|f| &f.file).collect::<Vec<_>>()
    );
    assert!(function(report, "work").self_s >= 0.0);
}

#[test]
fn excluded_folders_are_not_project_code() {
    let project = Project::new(&[
        ("app.py", "import gen.things\n\ndef main():\n    return gen.things.busy()\n\nmain()\n"),
        ("gen/__init__.py", ""),
        ("gen/things.py", "def busy():\n    t = 0\n    for i in range(4000000):\n        t += i\n    return t\n"),
    ]);
    let mut spec = project.spec(ProbeMode::Profile);
    spec.exclude = vec!["gen/**".into()];
    let run = run_probed(&project, &spec, &["app.py"]);
    let report = run.main();
    let busy = report.functions.iter().find(|f| f.name == "busy").expect("busy is listed");
    assert!(!busy.project, "excluded code is not project code");
    assert!(busy.file.replace('\\', "/").ends_with("gen/things.py"));
    assert!(std::path::Path::new(&busy.file).is_absolute());
}

#[test]
fn a_thread_that_computes_is_counted_and_a_thread_that_waits_is_not() {
    let project = Project::new(&[(
        "app.py",
        r#"
import threading, time, queue

def spin():
    t = 0
    for i in range(12000000):
        t += i
    return t

def waiter(q):
    q.get()

def main():
    q = queue.Queue()
    w = threading.Thread(target=waiter, args=(q,))
    w.start()
    t = threading.Thread(target=spin)
    t.start()
    t.join()
    q.put(1)
    w.join()

main()
"#,
    )]);
    let run = profile(&project, "app.py");
    let report = run.main();
    let spin = function(report, "spin");
    assert!(spin.self_s > 0.05, "work in a second thread is seen: {}", spin.self_s);
    let waiter = report.functions.iter().find(|f| f.project && f.name == "waiter");
    assert!(waiter.is_none_or(|w| w.self_s < spin.self_s / 20.0), "a blocked thread is not busy: {waiter:?}");
    let main_fn = function(report, "main");
    assert!(main_fn.self_s < spin.self_s / 5.0, "main only waits in join: {} vs {}", main_fn.self_s, spin.self_s);
}

#[test]
fn a_database_loop_is_one_sql_group_with_the_line_that_makes_it() {
    let project = Project::new(&[(
        "app.py",
        r#"
import sqlite3

def load_all(conn, n):
    out = []
    for i in range(n):
        out.append(conn.execute("select * from t where a = %d" % i).fetchall())
    return out

def setup():
    conn = sqlite3.connect(":memory:")
    conn.execute("create table t(a int, b text)")
    conn.executemany("insert into t values (?, ?)", [(i, "x") for i in range(60)])
    return conn

conn = setup()
load_all(conn, 60)
"#,
    )]);
    let run = profile(&project, "app.py");
    let report = run.main();
    let group = report
        .io
        .iter()
        .find(|g| g.kind == IoKind::Sql && g.key.starts_with("select"))
        .unwrap_or_else(|| panic!("no select group: {:?}", report.io));
    assert_eq!(group.count, 60);
    assert_eq!(group.key, "select * from t where a = ?", "literals are normalised away");
    assert_eq!(group.distinct, Some(60), "60 different statements");
    assert_eq!(group.site_file.as_deref(), Some("app.py"));
    assert_eq!(group.site_name.as_deref(), Some("load_all"));
    assert_eq!(group.site_def_line, Some(4));
    assert_eq!(group.site_line, Some(7));
    assert!(group.sample.as_deref().is_some_and(|s| s.contains("select * from t")));
    assert!(group.total_s > 0.0);
    let insert =
        report.io.iter().find(|g| g.kind == IoKind::Sql && g.key.starts_with("insert")).expect("the insert group");
    assert_eq!(insert.site_name.as_deref(), Some("setup"));
}

#[test]
fn a_parameterised_query_run_many_times_counts_one_distinct_statement_per_parameter_set() {
    let project = Project::new(&[(
        "app.py",
        r#"
import sqlite3
conn = sqlite3.connect(":memory:")
conn.execute("create table t(a int)")

def get(i):
    return conn.execute("select a from t where a = ?", (i,)).fetchone()

for i in range(10):
    get(i % 5)
"#,
    )]);
    let run = profile(&project, "app.py");
    let group = run.main().io.iter().find(|g| g.key.starts_with("select")).expect("select group");
    assert_eq!(group.count, 10);
    assert_eq!(group.distinct, Some(5), "same text, five different parameter sets");
}

#[test]
fn http_calls_to_a_local_server_are_grouped_by_method_and_path_shape() {
    let project = Project::new(&[(
        "app.py",
        r#"
import threading, urllib.request, http.server

class H(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        self.send_response(200)
        self.send_header("Content-Length", "2")
        self.end_headers()
        self.wfile.write(b"ok")
    def log_message(self, *a):
        pass

def fetch_all(port):
    for i in range(6):
        urllib.request.urlopen("http://127.0.0.1:%d/item/%d?x=1" % (port, i)).read()

srv = http.server.HTTPServer(("127.0.0.1", 0), H)
threading.Thread(target=srv.serve_forever, daemon=True).start()
fetch_all(srv.server_address[1])
"#,
    )]);
    let run = profile(&project, "app.py");
    let report = run.main();
    let group =
        report.io.iter().find(|g| g.kind == IoKind::Http).unwrap_or_else(|| panic!("no http group: {:?}", report.io));
    assert_eq!(group.count, 6);
    assert_eq!(group.key, "GET http://127.0.0.1/item/:id", "no port, no query, numbers become :id");
    assert_eq!(group.distinct, Some(6));
    assert_eq!(group.site_name.as_deref(), Some("fetch_all"));
    assert_eq!(group.site_file.as_deref(), Some("app.py"));
    assert!(group.total_s > 0.0);
    let server_work = report.functions.iter().find(|f| f.name == "serve_forever" && f.self_s > 0.02);
    assert!(server_work.is_none(), "the idle server thread is not CPU time: {server_work:?}");
}

#[test]
fn sleeping_files_and_subprocesses_are_io_groups_too() {
    let project = Project::new(&[(
        "app.py",
        r#"
import time, subprocess, sys, pathlib

def nap():
    time.sleep(0.05)

def child():
    subprocess.run([sys.executable, "-c", "pass"], check=True)

def files(path):
    p = pathlib.Path(path)
    p.write_text("hello")
    return p.read_text()

nap()
child()
files("data é.txt")
"#,
    )]);
    let run = profile(&project, "app.py");
    let report = run.main();
    let by = |kind: IoKind| report.io.iter().filter(move |g| g.kind == kind).collect::<Vec<_>>();
    let sleep = by(IoKind::Sleep);
    assert_eq!(sleep.len(), 1, "{:?}", report.io);
    assert!(sleep[0].total_s >= 0.045 && sleep[0].site_name.as_deref() == Some("nap"));
    let sub = by(IoKind::Subprocess);
    assert!(sub.iter().any(|g| g.site_name.as_deref() == Some("child") && g.total_s > 0.0), "{sub:?}");
    assert!(by(IoKind::FileRead).iter().any(|g| g.site_name.as_deref() == Some("files")), "{:?}", report.io);
    assert!(by(IoKind::FileWrite).iter().any(|g| g.site_name.as_deref() == Some("files")), "{:?}", report.io);
}

#[test]
fn resolving_an_io_site_does_not_inflate_the_callers_lines_or_total() {
    let project = Project::new(&[(
        "app.py",
        r#"import fast_probe, time

# Simulate a slow filesystem, only when the probe resolves the first I/O site.
original = fast_probe._realpath
def classifier_work(path):
    if path.endswith("app.py"):
        fast_probe._sleep(0.12)
    return original(path)

def query():
    time.sleep(0.10)

fast_probe._realpath = classifier_work
query()
fast_probe._realpath = original
"#,
    )]);
    let run = profile(&project, "app.py");
    let report = run.main();
    assert!(!report.functions.iter().any(|f| f.name == "classifier_work"), "only the probe called it");
    let probe = report.functions.iter().position(|f| f.name == "(probe)").expect("the slow path was sampled");
    let overhead = &report.functions[probe];
    assert_eq!(overhead.file, "<fast-anything>");
    assert!(!overhead.project);
    assert!(overhead.self_s > 0.0, "{overhead:?}");
    let query = function(report, "query");
    assert!(query.self_s > 0.0, "sleep itself belongs to the program");
    assert_eq!(query.total_s, query.self_s, "the only child was the probe");
    assert!(query.lines.iter().map(|(_, t)| t).sum::<f64>() <= query.self_s + 1e-9);
    assert!(report.edges.iter().all(|e| e.callee as usize != probe));
    assert!(report.io.iter().any(|g| g.key == "time.sleep" && g.site_name.as_deref() == Some("query")));
}

#[test]
fn imports_are_timed_with_who_imported_them() {
    let project = Project::new(&[
        ("app.py", "import slow\n\nprint(slow.X)\n"),
        ("slow.py", "import time\ntime.sleep(0.08)\nimport fast\nX = fast.Y\n"),
        ("fast.py", "Y = 1\n"),
    ]);
    let run = profile(&project, "app.py");
    let report = run.main();
    let slow = report.imports.iter().find(|i| i.module == "slow").expect("slow is listed");
    assert!(slow.project);
    assert!(slow.total_s >= 0.075, "{}", slow.total_s);
    assert!(slow.self_s >= 0.075 && slow.self_s <= slow.total_s + 1e-9);
    assert_eq!(slow.file.as_deref(), Some("slow.py"));
    assert_eq!(slow.imported_by.as_deref(), Some("__main__"));
    let fast = report.imports.iter().find(|i| i.module == "fast").expect("fast is listed");
    assert_eq!(fast.imported_by.as_deref(), Some("slow"));
    let site = |i: &fa_core::protocol::ProbeImport| (i.site_file.clone(), i.site_line);
    assert_eq!(site(slow), (Some("app.py".into()), Some(1)), "the line that loaded it");
    assert_eq!(site(fast), (Some("slow.py".into()), Some(3)));
}

#[test]
fn import_path_resolution_does_not_run_on_the_importing_thread() {
    // Counting path resolutions is deterministic even on a machine with a fast filesystem. In a
    // nested import the parent's timer and the sampler would both charge these to the program.
    let project = Project::new(&[
        (
            "app.py",
            r#"import os, sys, threading
import fast_probe

owner = threading.get_ident()
realpath = fast_probe._realpath
paths = []
def tracked(path):
    if threading.get_ident() == owner and path.endswith(("parent.py", "leaf.py")):
        paths.append(path)
    return realpath(path)

fast_probe._realpath = tracked
import parent
fast_probe._realpath = realpath
print(paths)
del sys.modules["parent"]
os.chdir("..")
"#,
        ),
        ("parent.py", "__spec__.origin = 'parent.py'\nimport leaf\n"),
        ("leaf.py", "class Origin(str):\n    __hash__ = None\n__spec__.origin = Origin(__file__)\n"),
    ]);
    let run = profile(&project, "app.py");
    assert_eq!(run.stdout.trim(), "[]", "the probe resolved module paths inside the workload");
    let parent = run.main().imports.iter().find(|i| i.module == "parent").unwrap();
    assert_eq!(parent.file.as_deref(), Some("parent.py"));
    let leaf = run.main().imports.iter().find(|i| i.module == "leaf").unwrap();
    assert!(leaf.project);
    assert_eq!(leaf.file.as_deref(), Some("leaf.py"));
    assert_eq!(leaf.imported_by.as_deref(), Some("parent"));
    assert_eq!(leaf.site_file.as_deref(), Some("parent.py"));
    assert_eq!(leaf.site_line, Some(2));
}

#[test]
fn an_import_through_excluded_code_keeps_its_nearest_project_importer() {
    let project = Project::new(&[
        ("app.py", "import parent\n"),
        ("parent.py", "import helper\n"),
        ("helper.py", "import leaf\n"),
        ("leaf.py", "value = 1\n"),
    ]);
    let mut spec = project.spec(ProbeMode::Profile);
    spec.exclude = vec!["helper.py".into()];
    let run = run_probed(&project, &spec, &["app.py"]);
    assert!(run.success, "{}", run.stderr);
    let leaf = run.main().imports.iter().find(|i| i.module == "leaf").unwrap();
    assert_eq!(leaf.imported_by.as_deref(), Some("parent"));
    assert_eq!(leaf.site_file, None, "the line in an excluded file is not a project import site");
    assert_eq!(leaf.site_line, None);
}

#[test]
fn what_the_probe_needs_for_itself_is_not_an_import_of_the_program() {
    let project = Project::new(&[("app.py", HOT)]);
    let run = profile(&project, "app.py");
    for import in &run.main().imports {
        assert!(
            !["ast", "json", "tokenize", "dis", "opcode", "signal", "warnings"].contains(&import.module.as_str()),
            "{import:?}"
        );
    }
    // The program's own use of the same module still counts.
    let project = Project::new(&[("app.py", &format!("import ast\n{HOT}"))]);
    let run = profile(&project, "app.py");
    let import = run.main().imports.iter().find(|i| i.module == "ast");
    assert_eq!(import.and_then(|i| i.site_line), Some(1), "{:?}", run.main().imports);
}

#[test]
fn a_child_process_writes_its_own_report() {
    let project = Project::new(&[
        ("app.py", "import subprocess, sys\nsubprocess.run([sys.executable, 'child.py'], check=True)\n"),
        (
            "child.py",
            "def grind():\n    t = 0\n    for i in range(4000000):\n        t += i\n    return t\n\ngrind()\n",
        ),
    ]);
    let run = profile(&project, "app.py");
    assert!(run.reports.len() >= 2, "one report per process: {}", run.reports.len());
    let pids: std::collections::BTreeSet<u32> = run.reports.iter().map(|r| r.pid).collect();
    assert_eq!(pids.len(), run.reports.len(), "each has its own pid");
    let child = run
        .reports
        .iter()
        .find(|r| r.functions.iter().any(|f| f.project && f.name == "grind"))
        .expect("the child's report has grind");
    assert!(child.argv.iter().any(|a| a == "child.py"));
}

#[test]
fn a_spawned_process_reports_too() {
    let project = Project::new(&[(
        "app.py",
        r#"
import multiprocessing

def grind(n):
    t = 0
    for i in range(n):
        t += i
    return t

if __name__ == "__main__":
    ctx = multiprocessing.get_context("spawn")
    p = ctx.Process(target=grind, args=(5000000,))
    p.start()
    p.join()
"#,
    )]);
    let run = profile(&project, "app.py");
    assert!(
        run.reports.iter().any(|r| r.functions.iter().any(|f| f.project && f.name == "grind" && f.self_s > 0.02)),
        "the spawned process's work is in a report: {} reports",
        run.reports.len()
    );
}

#[test]
fn a_program_that_exits_with_os_exit_still_leaves_a_report() {
    let project = Project::new(&[(
        "app.py",
        "import os\n\ndef work():\n    t = 0\n    for i in range(4000000):\n        t += i\n    return t\n\nwork()\nos._exit(3)\n",
    )]);
    let spec = project.spec(ProbeMode::Profile);
    let run = run_probed(&project, &spec, &["app.py"]);
    assert!(!run.success, "the exit code is kept");
    assert_eq!(run.reports.len(), 1, "stderr: {}", run.stderr);
    assert!(function(run.main(), "work").self_s > 0.0);
}

#[test]
fn a_program_that_raises_still_leaves_a_report_and_keeps_its_traceback() {
    let project = Project::new(&[("app.py", "def boom():\n    raise ValueError('bad input')\n\nboom()\n")]);
    let spec = project.spec(ProbeMode::Profile);
    let run = run_probed(&project, &spec, &["app.py"]);
    assert!(!run.success);
    assert!(run.stderr.contains("ValueError: bad input"), "{}", run.stderr);
    assert_eq!(run.reports.len(), 1);
}

#[test]
fn a_program_that_calls_sys_exit_keeps_its_exit_code_and_its_report() {
    let project = Project::new(&[("app.py", "import sys\nsys.exit(7)\n")]);
    let spec = project.spec(ProbeMode::Profile);
    let run = run_probed(&project, &spec, &["app.py"]);
    assert_eq!(run.reports.len(), 1);
    assert!(!run.success);
}

#[test]
fn the_probe_is_off_without_a_spec_and_never_breaks_the_program() {
    let project = Project::new(&[("app.py", "print('plain')\n")]);
    let out = std::process::Command::new(python())
        .arg("app.py")
        .current_dir(&project.root)
        .env("PYTHONPATH", &project.rt)
        .env_remove("FAST_PROBE_SPEC")
        .output()
        .unwrap();
    assert!(out.status.success());
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "plain");
    let bad = std::process::Command::new(python())
        .arg("app.py")
        .current_dir(&project.root)
        .env("PYTHONPATH", &project.rt)
        .env("FAST_PROBE_SPEC", project.dir.path().join("missing.json"))
        .output()
        .unwrap();
    assert!(
        bad.status.success(),
        "a spec that cannot be read must not stop the program: {}",
        String::from_utf8_lossy(&bad.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&bad.stdout).trim(), "plain");
}

#[test]
fn another_sitecustomize_on_the_path_still_runs() {
    let project = Project::new(&[
        ("app.py", "import os\nprint(os.environ.get('OTHER_SITE'))\n"),
        ("other/sitecustomize.py", "import os\nos.environ['OTHER_SITE'] = 'yes'\n"),
    ]);
    let spec = project.spec(ProbeMode::Profile);
    let other = project.root.join("other").to_string_lossy().into_owned();
    let alone = run_probed(&project, &spec, &["app.py"]);
    assert!(alone.success, "{}", alone.stderr);
    assert_eq!(alone.stdout.trim(), "None", "without the extra folder nothing else runs");
    // `probe_env` keeps the caller's PYTHONPATH after its own folder, so the other folder is found next.
    let chained = {
        let spec_file = project.dir.path().join("spec.json");
        std::fs::write(&spec_file, serde_json::to_string(&spec).unwrap()).unwrap();
        let sep = if cfg!(windows) { ";" } else { ":" };
        let out = std::process::Command::new(python())
            .arg("app.py")
            .current_dir(&project.root)
            .env("PYTHONPATH", format!("{}{}{}", project.rt.display(), sep, other))
            .env("FAST_PROBE_SPEC", &spec_file)
            .output()
            .unwrap();
        (String::from_utf8_lossy(&out.stdout).trim().to_string(), String::from_utf8_lossy(&out.stderr).into_owned())
    };
    assert_eq!(chained.0, "yes", "the chained sitecustomize ran: {}", chained.1);
    assert!(std::fs::read_dir(&spec.out_dir).unwrap().flatten().count() >= 1, "and the probe still wrote its report");
}

#[test]
fn an_allocation_profile_names_the_function_that_allocates() {
    let project = Project::new(&[(
        "app.py",
        "def fill():\n    return [bytearray(1000) for _ in range(4000)]\n\nkeep = fill()\n",
    )]);
    let mut spec = project.spec(ProbeMode::Profile);
    spec.alloc = true;
    let run = run_probed(&project, &spec, &["app.py"]);
    assert!(run.success, "{}", run.stderr);
    let allocs = &run.main().allocs;
    let top = allocs.iter().find(|a| a.name == "fill").unwrap_or_else(|| panic!("{allocs:?}"));
    assert_eq!(top.file, "app.py");
    assert!(top.bytes >= 3_000_000, "{}", top.bytes);
    assert!(top.count >= 4000);
}

#[test]
fn work_in_a_directory_with_spaces_and_non_ascii_letters_is_reported_with_a_clean_path() {
    let project = Project::new(&[(
        "paquete ñ/módulo é.py",
        "def trabajo():\n    t = 0\n    for i in range(4000000):\n        t += i\n    return t\n\ntrabajo()\n",
    )]);
    let run = profile(&project, "paquete ñ/módulo é.py");
    let f = function(run.main(), "trabajo");
    assert_eq!(f.file, "paquete ñ/módulo é.py");
}

#[test]
fn crlf_source_files_get_the_right_def_lines() {
    let project = Project::new(&[(
        "app.py",
        "import os\r\n\r\ndef a():\r\n    t = 0\r\n    for i in range(4000000):\r\n        t += i\r\n    return t\r\n\r\na()\r\n",
    )]);
    let run = profile(&project, "app.py");
    assert_eq!(function(run.main(), "a").line, 3);
}

#[test]
fn methods_and_decorated_functions_get_their_dotted_name_and_def_line() {
    let project = Project::new(&[(
        "app.py",
        r#"
import functools

def deco(fn):
    @functools.wraps(fn)
    def wrapper(*a, **k):
        return fn(*a, **k)
    return wrapper

class Shop:
    @deco
    def total(self, n):
        t = 0
        for i in range(n):
            t += i
        return t

    class Inner:
        def deep(self, n):
            return sum(i * i for i in range(n))

Shop().total(4000000)
Shop.Inner().deep(2000000)
"#,
    )]);
    let run = profile(&project, "app.py");
    let report = run.main();
    let total = function(report, "Shop.total");
    assert_eq!(total.line, 12, "the def line of the original, not the decorator");
    assert!(report.functions.iter().any(|f| f.project && f.name == "Shop.Inner.deep"), "{:?}", project_names(report));
}

#[test]
fn the_overhead_of_the_sampler_on_cpu_bound_code_stays_under_ten_percent() {
    let source = r#"
import time

def work(n):
    t = 0
    for i in range(n):
        t += (i * i) % 7
    return t

def main():
    cpu = time.process_time()
    start = time.perf_counter()
    result = sum(work(4000000) for _ in range(3))
    elapsed = time.perf_counter() - start
    assert result == 23999997
    print(elapsed, time.process_time() - cpu)

main()
"#;
    let project = Project::new(&[("bench.py", source)]);
    let mut spec = project.spec(ProbeMode::Profile);
    spec.interval_s = 0.002;
    let measure = |profiled: bool| {
        let stdout = if profiled {
            let run = run_probed(&project, &spec, &["bench.py"]);
            assert!(run.success, "{}", run.stderr);
            run.stdout
        } else {
            let out = std::process::Command::new(python())
                .arg("bench.py")
                .current_dir(&project.root)
                .env_remove("FAST_PROBE_SPEC")
                .output()
                .unwrap();
            assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
            String::from_utf8(out.stdout).unwrap()
        };
        let (wall, cpu) = stdout.trim().split_once(' ').unwrap();
        (wall.parse::<f64>().unwrap() * 1000.0, cpu.parse::<f64>().unwrap() * 1000.0)
    };
    // Balance launch order within each block. Keep every block, including slow ones.
    measure(false);
    measure(true);
    // Mirror ABBA with BAAB so either mode occupies each launch position equally.
    let blocks = std::array::from_fn(|_| [false, true, true, false, true, false, false, true].map(measure));
    for block in blocks {
        eprintln!("Python ABBABAAB (wall ms, CPU ms): {block:?}");
    }
    let overhead = |samples: [[f64; 8]; 5]| {
        let mut ratios = samples.map(|block| {
            assert!(block.iter().all(|v| v.is_finite() && *v > 0.0));
            let [a, b, c, d, e, f, g, h] = block;
            ((b / a) * (c / d) * (e / f) * (h / g)).sqrt().sqrt()
        });
        ratios.sort_by(f64::total_cmp);
        100.0 * (ratios[2] - 1.0)
    };
    let wall = overhead(blocks.map(|block| block.map(|x| x.0)));
    let cpu = overhead(blocks.map(|block| block.map(|x| x.1)));
    eprintln!("Python probe overhead: wall {wall:.2}%, CPU {cpu:.2}%");
    let (reports, _) = crate::testkit::read_outputs(&project.out_dir());
    assert_eq!(reports.len(), 21);
    assert!(reports.iter().all(|report| report.functions.iter().any(|f| f.name == "work")));
    // As for Node: a shared CI machine can only tell a gross cost.
    let limit = if std::env::var_os("CI").is_some() { 25.0 } else { 10.0 };
    assert!(wall < limit, "overhead {wall:.2}%");
}

// -------------------------------------------------------------------------------------------- pytest

#[test]
fn pytest_test_durations_and_outcomes_are_recorded_with_the_plugin() {
    let Some(venv) = tools_venv() else {
        eprintln!("skipping: pytest could not be installed (uv or the network is missing)");
        return;
    };
    let project = Project::new(&[(
        "tests/test_things.py",
        "import time, pytest\n\ndef test_slow():\n    time.sleep(0.15)\n\ndef test_fast():\n    assert 1 + 1 == 2\n\ndef test_fails():\n    assert 1 == 2\n\n@pytest.mark.skip(reason='later')\ndef test_skipped():\n    pass\n\n@pytest.mark.parametrize('n', [1, 2])\ndef test_param(n):\n    assert n\n",
    )]);
    let mut spec = project.spec(ProbeMode::Profile);
    spec.interval_s = 0.002;
    let py = venv_python(&venv);
    let run =
        run_probed_in(py.to_str().unwrap(), &project, &spec, &["-m", "pytest", "-q", "-p", "no:cacheprovider"], &[]);
    assert!(!run.success, "one test fails on purpose: {}", run.stdout);
    let report = run.main();
    let find = |suffix: &str| {
        report
            .tests
            .iter()
            .find(|t| t.id.ends_with(suffix))
            .unwrap_or_else(|| panic!("no test {suffix}: {:?}", report.tests))
    };
    let slow = find("test_slow");
    assert_eq!(slow.outcome, "passed");
    assert!(slow.duration_s >= 0.14, "{}", slow.duration_s);
    assert!(
        slow.id.starts_with("tests/test_things.py::") || slow.id.starts_with("tests\\test_things.py::"),
        "{}",
        slow.id
    );
    assert_eq!(find("test_fast").outcome, "passed");
    assert_eq!(find("test_fails").outcome, "failed");
    assert_eq!(find("test_skipped").outcome, "skipped");
    assert_eq!(report.tests.iter().filter(|t| t.id.contains("test_param")).count(), 2, "{:?}", report.tests);
    assert!(report.tests.iter().all(|t| t.duration_s >= 0.0));
    assert!(
        report.tests.iter().all(|t| t.file.as_deref() == Some("tests/test_things.py")),
        "the test file, relative to the root with forward slashes: {:?}",
        report.tests
    );
}

#[test]
fn pytest_adds_the_plugin_without_losing_the_users_options() {
    let Some(venv) = tools_venv() else {
        eprintln!("skipping: pytest could not be installed");
        return;
    };
    let project = Project::new(&[
        ("tests/test_a.py", "def test_a():\n    assert True\n"),
        ("pytest.ini", "[pytest]\naddopts = -v\n"),
    ]);
    let spec = project.spec(ProbeMode::Profile);
    let py = venv_python(&venv);
    let run = run_probed_in(py.to_str().unwrap(), &project, &spec, &["-m", "pytest"], &[]);
    assert!(run.success, "{}{}", run.stdout, run.stderr);
    assert!(run.stdout.contains("test_a PASSED"), "the user's -v is still there:\n{}", run.stdout);
    assert_eq!(run.main().tests.len(), 1);
}

// --------------------------------------------------------------------------------------------- census

const CENSUS_APP: &str = r#"
class Calc:
    def twice(self, x):
        return x * 2

def square(x, scale=1):
    return x * x * scale

def unused():
    return 0

def run():
    for i in range(50):
        square(i % 7)
    for i in range(10):
        square(3, scale=2)
    c = Calc()
    for i in range(5):
        c.twice(i)

run()
"#;

#[test]
fn census_counts_calls_and_distinct_argument_sets_of_the_targets_only() {
    let project = Project::new(&[("app.py", CENSUS_APP)]);
    let mut spec = project.spec(ProbeMode::Census);
    spec.targets = vec![
        SymbolRef::new("app.py", "square", 6),
        SymbolRef::new("app.py", "Calc.twice", 3),
        SymbolRef::new("app.py", "unused", 9),
    ];
    let run = run_probed(&project, &spec, &["app.py"]);
    assert!(run.success, "{}", run.stderr);
    let report = run.main();
    let square = function(report, "square");
    assert_eq!(square.calls, Some(60));
    assert_eq!(square.distinct_args, Some(8), "seven values of i % 7, plus (3, scale=2)");
    assert_eq!(function(report, "Calc.twice").calls, Some(5));
    assert_eq!(function(report, "Calc.twice").distinct_args, Some(5));
    assert!(report.functions.iter().all(|f| f.name != "run"), "only targets are listed in census mode");
    assert!(report.functions.iter().find(|f| f.name == "unused").is_none_or(|f| f.calls.unwrap_or(0) == 0));
}

#[test]
fn census_uses_each_code_objects_own_signature_including_variadic_arguments() {
    let app = r#"
def collect(value):
    pass

first = collect

def collect(prefix, *values, limit=1, **options):
    pass

def empty():
    pass

first(1)
collect("x")
first(2)
collect("x", 7)
first(1)
collect("x", 7, limit=2)
collect("x", 7, limit=2, role="a")
collect("x", 7, limit=2, role="b")
collect("x")
empty()
empty()
"#;
    let project = Project::new(&[("app.py", app)]);
    let mut spec = project.spec(ProbeMode::Census);
    spec.targets = vec![SymbolRef::new("app.py", "collect", 2), SymbolRef::new("app.py", "empty", 10)];
    let run = run_probed(&project, &spec, &["app.py"]);
    assert!(run.success, "{}", run.stderr);
    let collect = function(run.main(), "collect");
    assert_eq!((collect.calls, collect.distinct_args), (Some(9), Some(7)));
    let empty = function(run.main(), "empty");
    assert_eq!((empty.calls, empty.distinct_args), (Some(2), Some(1)));
}

#[test]
fn census_does_not_run_metaclass_equality_or_container_overrides_to_identify_input_types() {
    let app = r#"
effects = []

def unexpected(*args):
    effects.append("called")
    raise AssertionError("application code ran during inspection")

class Meta(type):
    __eq__ = __hash__ = unexpected
    __name__ = __mro__ = __dict__ = property(unexpected)

class Record(metaclass=Meta):
    __slots__ = ("value",)
    def __init__(self, value):
        self.value = value

class Items(list, metaclass=Meta):
    __iter__ = __len__ = __hash__ = __repr__ = unexpected

def visit(value):
    pass

for i in [1, 2, 1]:
    visit(Record(i))
    visit(Items([i]))

class Label(str):
    __hash__ = __str__ = unexpected

Dynamic = type(Label("Dynamic"), (), {})
visit(Dynamic())
print(len(effects))
"#;
    let project = Project::new(&[("app.py", app)]);
    let mut spec = project.spec(ProbeMode::Census);
    spec.targets = vec![SymbolRef::new("app.py", "visit", 20)];
    let run = run_probed(&project, &spec, &["app.py"]);
    assert!(run.success, "{}", run.stderr);
    assert_eq!(run.stdout.trim(), "0", "the census must not invoke application methods");
    let visit = function(run.main(), "visit");
    assert_eq!((visit.calls, visit.distinct_args), (Some(7), Some(5)));
}

#[test]
fn distinct_arguments_of_a_function_called_very_often_are_still_counted() {
    let app = "def tiny(s, n):\n    return n\n\ndef wide(n):\n    return n\n\nfor i in range(210000):\n    tiny('text', i % 9)\n    wide(i % 30000)\n";
    let project = Project::new(&[("app.py", app)]);
    let mut spec = project.spec(ProbeMode::Census);
    spec.targets = vec![SymbolRef::new("app.py", "tiny", 1), SymbolRef::new("app.py", "wide", 4)];
    let run = run_probed(&project, &spec, &["app.py"]);
    assert!(run.success, "{}", run.stderr);
    let tiny = function(run.main(), "tiny");
    assert_eq!((tiny.calls, tiny.distinct_args), (Some(210_000), Some(9)));
    let wide = function(run.main(), "wide");
    assert_eq!((wide.calls, wide.distinct_args), (Some(210_000), Some(30_000)));
}

// ------------------------------------------------------------------------------------------- capture

const CAPTURE_APP: &str = r#"
import asyncio, os, random, sqlite3, time

class Acc:
    def __init__(self):
        self.n = 0
    def add(self, x):
        self.n += x
        return self.n
    @staticmethod
    def st(a):
        return a + 1
    @classmethod
    def cm(cls, a):
        return a * 2

def pure(xs, k=1):
    return [x * k for x in xs]

def mut(xs):
    xs.append(1)
    return len(xs)

def err(x):
    raise KeyError("nope %s" % x)

async def aw(x):
    await asyncio.sleep(0)
    return x + 1

def gen(n):
    for i in range(n):
        yield i

def clock():
    return time.time() > 0

def rnd():
    return random.randint(1, 1000)

def real_time():
    return time.time()

def stamped(x):
    return [x, time.time(), random.random()]

def db(n):
    c = sqlite3.connect("shop.db")
    c.execute("create table if not exists t(a)")
    c.execute("insert into t values (?)", (n,))
    return c.execute("select a from t where a = ?", (n,)).fetchall()

def lots(i):
    return i

def main():
    a = Acc()
    for i in range(3):
        a.add(i)
    Acc.st(1)
    Acc.cm(2)
    pure([1, 2], k=3)
    pure([], 2)
    pure(["é"])
    mut([5])
    try:
        err(1)
    except KeyError:
        pass
    asyncio.run(aw(1))
    list(gen(3))
    clock()
    rnd()
    real_time()
    stamped(2)
    db(5)
    for i in range(100):
        lots(i)

if __name__ == "__main__":
    main()
"#;

fn capture(targets: &[&str], limit: u32, edge_cases: bool) -> (Project, Probed) {
    let project = Project::new(&[("app.py", CAPTURE_APP)]);
    let mut spec = project.spec(ProbeMode::Capture);
    spec.targets = targets.iter().map(|t| SymbolRef::new("app.py", *t, 0)).collect();
    spec.limit = limit;
    spec.edge_cases = edge_cases;
    // the project's own files are outside the temp folder, as in real life: a file database is the world
    let run = run_probed_outside(&project, &spec, &["app.py"], &[]);
    assert!(run.success, "{}", run.stderr);
    (project, run)
}

fn cases_of<'a>(run: &'a Probed, name: &str) -> Vec<&'a Case> {
    let id = format!("app.py::{name}");
    run.cases.iter().filter(|c| c.target == id).collect()
}

#[test]
fn a_plain_function_call_is_recorded_with_args_kwargs_and_result() {
    let (_p, run) = capture(&["pure"], 50, false);
    let cases = cases_of(&run, "pure");
    assert_eq!(cases.len(), 3);
    let first = cases[0];
    assert_eq!(first.id, "r1");
    assert_eq!(first.origin, CaseOrigin::Recorded);
    assert_eq!(first.args, [json!([1, 2])]);
    assert_eq!(first.kwargs.get("k"), Some(&json!(3)));
    assert_eq!(first.result, Some(json!([3, 6])));
    assert!(first.raised.is_none() && first.args_after.is_none() && first.this.is_none() && first.effects.is_empty());
    assert!(first.dur_s >= 0.0 && first.usable());
    assert_eq!(cases[2].args, [json!(["\u{e9}"])], "non-ASCII text survives");
    assert_eq!(cases[1].args, [json!([]), json!(2)]);
}

#[test]
fn methods_record_the_receiver_before_and_after() {
    let (_p, run) = capture(&["Acc.add"], 50, false);
    let cases = cases_of(&run, "Acc.add");
    assert_eq!(cases.len(), 3);
    assert_eq!(cases[2].args, [json!(2)]);
    let this = cases[2].this.as_ref().expect("the receiver");
    assert_eq!(this["$t"], json!("object"));
    assert_eq!(this["class"], json!("app.Acc"), "a class in the entry script gets an importable name");
    assert_eq!(this["fields"]["n"], json!(1), "n before the call");
    assert_eq!(cases[2].this_after.as_ref().unwrap()["fields"]["n"], json!(3), "n after the call");
    assert_eq!(cases[2].result, Some(json!(3)));
}

#[test]
fn static_and_class_methods_are_recorded_without_the_class_argument() {
    let (_p, run) = capture(&["Acc.st", "Acc.cm"], 50, false);
    let st = cases_of(&run, "Acc.st");
    assert_eq!(
        (st.len(), st[0].args.clone(), st[0].result.clone(), st[0].this.clone()),
        (1, vec![json!(1)], Some(json!(2)), None)
    );
    let cm = cases_of(&run, "Acc.cm");
    assert_eq!(
        (cm.len(), cm[0].args.clone(), cm[0].result.clone(), cm[0].this.clone()),
        (1, vec![json!(2)], Some(json!(4)), None)
    );
}

#[test]
fn an_argument_changed_in_place_is_recorded_after_the_call() {
    let (_p, run) = capture(&["mut"], 50, false);
    let cases = cases_of(&run, "mut");
    assert_eq!(cases.len(), 1);
    assert_eq!(cases[0].args, [json!([5])], "the argument as it was given");
    assert_eq!(cases[0].args_after, Some(vec![json!([5, 1])]));
    assert_eq!(cases[0].result, Some(json!(2)));
}

#[test]
fn a_call_that_raises_records_the_exception_type_and_message() {
    let (_p, run) = capture(&["err"], 50, false);
    let cases = cases_of(&run, "err");
    assert_eq!(cases.len(), 1);
    let raised = cases[0].raised.as_ref().expect("raised");
    assert_eq!(raised.type_name, "KeyError");
    assert!(raised.message.contains("nope 1"), "{}", raised.message);
    assert!(cases[0].result.is_none());
}

#[test]
fn an_async_function_is_recorded_when_it_finishes_not_when_it_is_created() {
    let (_p, run) = capture(&["aw"], 50, false);
    let cases = cases_of(&run, "aw");
    assert_eq!(cases.len(), 1);
    assert_eq!(cases[0].args, [json!(1)]);
    assert_eq!(cases[0].result, Some(json!(2)));
}

#[test]
fn a_generator_call_is_kept_but_marked_unusable() {
    let (_p, run) = capture(&["gen"], 50, false);
    let cases = cases_of(&run, "gen");
    assert_eq!(cases.len(), 1);
    assert!(!cases[0].usable());
    assert!(cases[0].unusable.as_deref().is_some_and(|u| u.contains("generator")), "{:?}", cases[0].unusable);
}

#[test]
fn the_limit_keeps_the_first_calls_then_a_uniform_sample_of_the_rest() {
    let (_p, run) = capture(&["lots"], 10, false);
    let cases = cases_of(&run, "lots");
    assert_eq!(cases.len(), 10, "limit 10 of 100 calls");
    let ids: Vec<&str> = cases.iter().map(|c| c.id.as_str()).collect();
    for first in ["r1", "r2", "r3", "r4", "r5"] {
        assert!(ids.contains(&first), "the first half is always kept: {ids:?}");
    }
    assert!(ids.iter().any(|id| id[1..].parse::<u32>().unwrap() > 10), "later calls are sampled in: {ids:?}");
    let report =
        run.reports.iter().find(|r| r.calls_seen.contains_key("app.py::lots")).expect("calls_seen in the report");
    assert_eq!(report.calls_seen["app.py::lots"], json!(100));
}

#[test]
fn the_sample_is_the_same_every_time() {
    let ids = |run: &Probed| cases_of(run, "lots").iter().map(|c| c.id.clone()).collect::<Vec<_>>();
    let (_a, one) = capture(&["lots"], 10, false);
    let (_b, two) = capture(&["lots"], 10, false);
    assert_eq!(ids(&one), ids(&two));
}

fn now_ms() -> u64 {
    u64::try_from(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis()).unwrap()
}

#[test]
fn clock_and_random_answers_are_not_recorded_but_the_start_time_of_the_call_is() {
    let before = now_ms();
    let (_p, run) = capture(&["clock", "rnd", "stamped"], 50, false);
    let after = now_ms();
    for name in ["clock", "rnd", "stamped"] {
        let cases = cases_of(&run, name);
        assert_eq!(cases.len(), 1, "{name}");
        assert!(cases[0].effects.is_empty(), "{name}: replay pins the clock and randomness: {:?}", cases[0].effects);
        assert!(!cases[0].has_effects());
        assert!(
            (before..=after).contains(&cases[0].at_ms),
            "{name}: the call started at {} (between {before} and {after})",
            cases[0].at_ms
        );
    }
}

#[test]
fn capture_never_pins_the_program_it_watches() {
    let (_p, run) = capture(&["real_time"], 50, true);
    let recorded: Vec<&Case> =
        cases_of(&run, "real_time").into_iter().filter(|c| c.origin == CaseOrigin::Recorded).collect();
    let seen = recorded[0].result.as_ref().and_then(serde_json::Value::as_f64).expect("a number");
    assert!((seen * 1000.0 - now_ms() as f64).abs() < 600_000.0, "the program saw the real clock: {seen}");
}

#[test]
fn boundary_inputs_are_asked_in_the_pinned_world_for_a_function_that_only_reads_the_clock() {
    let (_p, run) = capture(&["stamped"], 50, true);
    let edges: Vec<&Case> = cases_of(&run, "stamped").into_iter().filter(|c| c.origin == CaseOrigin::Edge).collect();
    assert!(!edges.is_empty(), "reading the clock and random numbers is touching nothing outside");
    let first: Vec<serde_json::Value> = edges.iter().map(|c| c.result.clone().unwrap()).collect();
    for result in &first {
        assert_eq!(result[1], json!(1_700_000_000.0), "the default pin's clock: {result}");
    }
    assert!(first.iter().all(|r| r[2] == first[0][2]), "and the same random number before every call: {first:?}");
    assert!(
        edges.iter().all(|c| c.at_ms == 0 && c.effects.is_empty()),
        "a boundary input has no start time of its own"
    );
}

#[test]
fn a_database_call_records_the_statements_and_their_rows() {
    let (_p, run) = capture(&["db"], 50, false);
    let cases = cases_of(&run, "db");
    assert_eq!(cases.len(), 1);
    let sql: Vec<&fa_core::capture::Effect> = cases[0].effects.iter().filter(|e| e.kind == "sql").collect();
    assert!(sql.len() >= 3, "create, insert, select: {:?}", cases[0].effects);
    let select = sql.iter().find(|e| e.key.starts_with("select")).expect("the select");
    assert_eq!(select.key, "select a from t where a = ?");
    assert_eq!(select.response["rows"], json!([{"$t": "tuple", "v": [5]}]), "the rows that came back");
    assert_eq!(select.response["description"], json!(["a"]), "and the column names");
    assert_eq!(cases[0].result, Some(json!([{"$t": "tuple", "v": [5]}])));
}

#[test]
fn project_databases_remain_observable_in_a_temporary_checkout() {
    let source = r#"
import sqlite3

def store(n):
    c = sqlite3.connect("orders.db")
    c.execute("create table if not exists orders(id integer)")
    c.execute("insert into orders values (?)", (n,))
    c.commit()
    c.close()
    return n

store(4)
"#;
    let project = Project::new(&[("app.py", source)]);
    let mut spec = project.spec(ProbeMode::Capture);
    spec.targets = vec![SymbolRef::new("app.py", "store", 0)];
    let run = run_probed(&project, &spec, &["app.py"]);
    assert!(run.success, "{}", run.stderr);
    let case = run.cases.iter().find(|c| c.target == "app.py::store").unwrap();
    assert!(case.effects.iter().any(|e| e.kind == "sql" && e.key.starts_with("insert")), "{:?}", case.effects);
}

#[test]
fn a_database_in_memory_or_in_the_temp_folder_is_private_scratch_and_not_recorded() {
    let app = "import os, sqlite3, tempfile\n\nSCRATCH = os.path.join(tempfile.gettempdir(), 'fa_scratch.db')\n\ndef scratch(n):\n    c = sqlite3.connect(':memory:')\n    c.execute('create table if not exists t(a)')\n    c.execute('insert into t values (?)', (n,))\n    f = sqlite3.connect(SCRATCH)\n    f.execute('create table if not exists t(a)')\n    f.close()\n    return c.execute('select a from t').fetchall()\n\nscratch(4)\n";
    let project = Project::new(&[("app.py", app)]);
    let mut spec = project.spec(ProbeMode::Capture);
    spec.targets = vec![SymbolRef::new("app.py", "scratch", 0)];
    spec.edge_cases = true;
    let run = run_probed_outside(&project, &spec, &["app.py"], &[]);
    assert!(run.success, "{}", run.stderr);
    let cases: Vec<&Case> = run.cases.iter().filter(|c| c.target == "app.py::scratch").collect();
    assert!(cases[0].effects.is_empty(), "replay has these databases too: {:?}", cases[0].effects);
    assert!(cases.iter().any(|c| c.origin == CaseOrigin::Edge), "and the function touches nothing outside");
}

#[test]
fn edge_cases_are_added_for_pure_functions_only() {
    let (_p, run) = capture(&["pure", "mut", "err", "db", "Acc.add"], 50, true);
    let edge_ids = |name: &str| {
        cases_of(&run, name)
            .into_iter()
            .filter(|c| c.origin == CaseOrigin::Edge)
            .map(|c| c.id.clone())
            .collect::<Vec<_>>()
    };
    let pure_edges = edge_ids("pure");
    assert!(pure_edges.len() >= 3, "{pure_edges:?}");
    assert!(pure_edges.iter().all(|id| id.starts_with('e')));
    for name in ["mut", "err", "db", "Acc.add"] {
        assert!(edge_ids(name).is_empty(), "{name} touches something, mutates or raises: no edge cases");
    }
    let edge_args: Vec<String> = cases_of(&run, "pure")
        .into_iter()
        .filter(|c| c.origin == CaseOrigin::Edge)
        .map(|c| serde_json::to_string(&(&c.args, &c.kwargs)).unwrap())
        .collect();
    assert!(edge_args.iter().any(|a| a.starts_with("[[[]]")), "an empty list is tried: {edge_args:?}");
    assert_eq!(edge_args.len(), edge_args.iter().collect::<std::collections::BTreeSet<_>>().len(), "no duplicates");
}

#[test]
fn usable_cases_carry_real_data_and_nothing_opaque() {
    let (_p, run) = capture(&["pure", "Acc.add", "db", "err", "aw"], 50, true);
    assert!(!run.cases.is_empty());
    for case in &run.cases {
        for v in case.args.iter().chain(case.result.iter()).chain(case.this.iter()) {
            assert!(!wire::contains_opaque(v) || !case.usable(), "{}: usable cases carry real data: {v}", case.id);
        }
    }
}

#[test]
fn a_target_in_an_imported_module_is_recorded_even_when_imported_with_from() {
    let project = Project::new(&[
        ("lib/__init__.py", ""),
        ("lib/maths.py", "def triple(x):\n    return x * 3\n"),
        ("app.py", "from lib.maths import triple\n\nfor i in range(4):\n    triple(i)\n"),
    ]);
    let mut spec = project.spec(ProbeMode::Capture);
    spec.targets = vec![SymbolRef::new("lib/maths.py", "triple", 1)];
    let run = run_probed(&project, &spec, &["app.py"]);
    assert!(run.success, "{}", run.stderr);
    let cases: Vec<&Case> =
        run.cases.iter().filter(|c| c.target == "lib/maths.py::triple" && c.origin == CaseOrigin::Recorded).collect();
    assert_eq!(cases.len(), 4, "the name bound by `from ... import` is rebound too");
    assert_eq!(cases[3].result, Some(json!(9)));
}

#[test]
fn a_case_bigger_than_the_limit_is_kept_small_and_unusable() {
    let project = Project::new(&[("app.py", "def blob(n):\n    return 'x' * n\n\nblob(10)\nblob(200000)\n")]);
    let mut spec = project.spec(ProbeMode::Capture);
    spec.targets = vec![SymbolRef::new("app.py", "blob", 1)];
    spec.max_case_bytes = 10_000;
    spec.edge_cases = false;
    let run = run_probed(&project, &spec, &["app.py"]);
    let cases: Vec<&Case> = run.cases.iter().filter(|c| c.target == "app.py::blob").collect();
    assert_eq!(cases.len(), 2);
    assert!(cases[0].usable());
    assert!(!cases[1].usable(), "too big to keep");
    assert!(serde_json::to_string(cases[1]).unwrap().len() < 5_000, "and its text is not kept");
}

#[test]
fn capture_follows_the_workload_into_a_child_process() {
    let project = Project::new(&[
        ("lib.py", "def double(x):\n    return x * 2\n"),
        ("app.py", "import subprocess, sys\nsubprocess.run([sys.executable, 'child.py'], check=True)\n"),
        ("child.py", "import lib\nlib.double(21)\n"),
    ]);
    let mut spec = project.spec(ProbeMode::Capture);
    spec.targets = vec![SymbolRef::new("lib.py", "double", 1)];
    let run = run_probed(&project, &spec, &["app.py"]);
    assert!(run.success, "{}", run.stderr);
    let cases: Vec<&Case> = run.cases.iter().filter(|c| c.target == "lib.py::double").collect();
    assert!(cases.iter().any(|c| c.args == [json!(21)] && c.result == Some(json!(42))), "{cases:?}");
}

#[test]
fn walking_every_environment_variable_is_not_recorded_but_asking_for_one_is() {
    let project = Project::new(&[(
        "app.py",
        "import os\n\ndef settings():\n    count = len([k for k, v in os.environ.items()])\n    return [count > 0, os.environ.get('FAST_ANYTHING_TEST_ONE', 'none')]\n\nsettings()\n",
    )]);
    let mut spec = project.spec(ProbeMode::Capture);
    spec.targets = vec![SymbolRef::new("app.py", "settings", 3)];
    spec.edge_cases = false;
    let run = run_probed_in(&python(), &project, &spec, &["app.py"], &[("FAST_ANYTHING_TEST_ONE", "yes")]);
    assert!(run.success, "{}", run.stderr);
    let case = run.cases.iter().find(|c| c.target == "app.py::settings").expect("a case");
    assert_eq!(case.result, Some(json!([true, "yes"])));
    let keys: Vec<&str> = case.effects.iter().map(|e| e.key.as_str()).collect();
    assert_eq!(keys, ["FAST_ANYTHING_TEST_ONE"], "the whole environment is not copied into the case");
}

#[test]
fn the_time_of_the_probe_itself_is_not_the_programs() {
    let project = Project::new(&[("app.py", HOT)]);
    let mut spec = project.spec(ProbeMode::Profile);
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap();
    spec.started_us = Some(u64::try_from(now.as_micros()).unwrap());
    spec.starter = Some(std::process::id());
    let started = std::time::Instant::now();
    let run = run_probed(&project, &spec, &["app.py"]);
    let whole = started.elapsed().as_secs_f64();
    let report = run.main();
    let sampled: f64 = report.stacks.iter().map(|s| s.self_s).sum();
    assert!(sampled <= report.watched_s * 1.05 && sampled > report.watched_s * 0.8, "{sampled} {}", report.watched_s);
    // Loading the probe and writing its report are left out of those times already. No entry may hold them
    // too, or they would be taken out of the run twice.
    let entries: f64 = report.functions.iter().map(|f| f.self_s).sum();
    assert!(entries <= report.watched_s * 1.05, "{entries} {}", report.watched_s);
    if let Some(ran) = report.ran_s {
        assert!(ran > report.watched_s && ran < whole, "{ran} of {whole}");
    }
}

/// Four threads beside each other: their times are parts of one run, not four runs.
#[test]
fn threads_that_run_side_by_side_share_the_time() {
    let project = Project::new(&[(
        "app.py",
        r#"
import threading, time

def nap():
    for _ in range(10):
        time.sleep(0.03)

def main():
    ts = [threading.Thread(target=nap) for _ in range(4)]
    for t in ts:
        t.start()
    for t in ts:
        t.join()

main()
"#,
    )]);
    let run = profile(&project, "app.py");
    let report = run.main();
    let nap = function(report, "nap");
    // 0.3 s pass; without sharing the four of them add up to 1.2 s.
    assert!(nap.total_s > 0.15 && nap.total_s < 0.6, "{}", nap.total_s);
}
