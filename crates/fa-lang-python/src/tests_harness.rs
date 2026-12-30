//! The harness: the JSON-lines conversation the referee has with `fast_harness.py`.

use crate::testkit::{Harness, Probed, Project};
use fa_core::capture::{Case, CaseOrigin, Effect};
use fa_core::protocol::{CaseInput, HarnessReply, HarnessRequest, ProbeMode, ReplayMode};
use fa_core::{Language, SymbolRef};
use serde_json::{Map, Value, json};

const MOD: &str = r#"
import asyncio, os, random, sqlite3, time

class Acc:
    def __init__(self, n=0):
        self.n = n
        self.items = []

    def add(self, x):
        self.items.append(x)
        self.n += x
        print("adding", x)
        return self.n

    @staticmethod
    def st(a, b):
        return a + b

    @classmethod
    def cm(cls, a):
        return cls.__name__ + str(a)

def double(xs):
    return [x * 2 for x in xs]

KEPT = [1]
SEEN = {}

def shared():
    return KEPT

def echo(xs):
    return xs

async def later():
    return 1

def fail_with(code):
    e = ValueError("no", code)
    e.code = code
    raise e

def by_ref(xs):
    return SEEN.setdefault(id(xs), len(xs))

def kw(a, b=10, *, scale=1):
    return (a + b) * scale

def mutate(xs):
    xs.append(99)
    return len(xs)

def boom(x):
    raise ValueError("bad " + str(x))

async def aw(x):
    await asyncio.sleep(0)
    return x * 2

def slow():
    while True:
        pass

def stuck_in_c():
    return sum(range(3 * 10**9))

def endless_c():
    return sum(range(3 * 10**9))

def leave():
    os._exit(7)

def noisy():
    print("a user line on stdout")
    os.write(1, b"raw bytes on fd 1\n")
    return 1

def stamp():
    return time.time() + random.random()

def env_value():
    return os.environ.get("FAST_ANYTHING_TEST_VAR", "none")

def db(n):
    c = sqlite3.connect("nonexistent_dir/x.db")
    return c.execute("select ?, ?", (n, "a")).fetchall()

def outer():
    def inner():
        pass
    return inner

def big(n):
    return list(range(n))
"#;

fn project() -> Project {
    Project::new(&[("pkg/__init__.py", ""), ("pkg/mod.py", MOD)])
}

fn call_request(handle: u32, args: Vec<Value>) -> HarnessRequest {
    HarnessRequest::Call {
        handle,
        case: CaseInput { args, ..CaseInput::default() },
        mode: ReplayMode::Pure,
        timeout_s: 10.0,
    }
}

fn start(project: &Project) -> Harness {
    Harness::start(project, &project.root, &["."])
}

fn load(h: &mut Harness, name: &str) -> u32 {
    h.load("pkg/mod.py", name)
}

fn call(h: &mut Harness, name: &str, args: Vec<Value>) -> HarnessReply {
    let handle = load(h, name);
    h.ask(&call_request(handle, args))
}

#[test]
fn hello_says_python_and_which_interpreter() {
    let p = project();
    let mut h = start(&p);
    let reply = h.hello();
    assert!(reply.ok, "{reply:?}");
    assert_eq!(reply.language, Some(Language::Python));
    let runtime = reply.runtime.expect("runtime");
    assert!(runtime.to_lowercase().contains("python") || runtime.contains('3'), "{runtime}");
}

#[test]
fn a_function_call_returns_its_result_and_how_long_it_took() {
    let p = project();
    let mut h = start(&p);
    h.hello();
    let reply = call(&mut h, "double", vec![json!([1, 2, 3])]);
    assert!(reply.ok, "{reply:?}");
    assert_eq!(reply.result, Some(json!([2, 4, 6])));
    assert!(reply.raised.is_none() && reply.args_after.is_none() && reply.this_after.is_none());
    assert!(reply.dur_s.is_some_and(|d| (0.0..1.0).contains(&d)), "{:?}", reply.dur_s);
}

#[test]
fn mutation_of_a_keyword_argument_is_reported() {
    let p = project();
    let mut h = start(&p);
    let handle = load(&mut h, "mutate");
    let mut kwargs = Map::new();
    kwargs.insert("xs".into(), json!([8]));
    let case = CaseInput { kwargs, ..CaseInput::default() };
    let reply = h.ask(&HarnessRequest::Call { handle, case, mode: ReplayMode::Pure, timeout_s: 5.0 });
    assert_eq!(reply.kwargs_after, Some(json!({"xs":[8,99]})));
    assert_eq!(reply.args_after, None);
}

#[test]
fn keyword_arguments_are_passed_by_name() {
    let p = project();
    let mut h = start(&p);
    let handle = load(&mut h, "kw");
    let mut kwargs = Map::new();
    kwargs.insert("scale".into(), json!(3));
    let case = CaseInput { args: vec![json!(1)], kwargs, ..CaseInput::default() };
    let reply = h.ask(&HarnessRequest::Call { handle, case, mode: ReplayMode::Pure, timeout_s: 5.0 });
    assert_eq!(reply.result, Some(json!(33)), "(1 + 10) * 3");
}

#[test]
fn a_method_is_called_on_a_rebuilt_receiver_and_the_receiver_after_is_reported() {
    let p = project();
    let mut h = start(&p);
    let handle = load(&mut h, "Acc.add");
    let this = json!({"$t": "object", "class": "pkg.mod.Acc", "fields": {"n": 1, "items": [1]}});
    let case = CaseInput { args: vec![json!(5)], this: Some(this), ..CaseInput::default() };
    let reply = h.ask(&HarnessRequest::Call { handle, case, mode: ReplayMode::Pure, timeout_s: 5.0 });
    assert!(reply.ok, "{reply:?}");
    assert_eq!(reply.result, Some(json!(6)));
    let after = reply.this_after.expect("the receiver changed");
    assert_eq!(after["fields"]["n"], json!(6));
    assert_eq!(after["fields"]["items"], json!([1, 5]));
    assert!(reply.args_after.is_none(), "the argument did not change");
}

#[test]
fn static_and_class_methods_need_no_receiver() {
    let p = project();
    let mut h = start(&p);
    assert_eq!(call(&mut h, "Acc.st", vec![json!(1), json!(2)]).result, Some(json!(3)));
    assert_eq!(call(&mut h, "Acc.cm", vec![json!(7)]).result, Some(json!("Acc7")));
}

#[test]
fn an_argument_changed_in_place_comes_back_as_args_after() {
    let p = project();
    let mut h = start(&p);
    let reply = call(&mut h, "mutate", vec![json!([1])]);
    assert_eq!(reply.result, Some(json!(2)));
    assert_eq!(reply.args_after, Some(vec![json!([1, 99])]));
}

#[test]
fn a_function_that_raises_is_still_an_ok_answer() {
    let p = project();
    let mut h = start(&p);
    let reply = call(&mut h, "boom", vec![json!(4)]);
    assert!(reply.ok, "raising is an answer: {reply:?}");
    let raised = reply.raised.expect("raised");
    assert_eq!(raised.type_name, "ValueError");
    assert_eq!(raised.message, "bad 4");
    assert!(reply.result.is_none());
}

#[test]
fn an_async_function_is_run_to_the_end_and_timed_without_the_event_loop_setup() {
    let p = project();
    let mut h = start(&p);
    let handle = load(&mut h, "aw");
    let reply = h.ask(&call_request(handle, vec![json!(21)]));
    assert_eq!(reply.result, Some(json!(42)));
    assert!(reply.dur_s.is_some_and(|d| d < 0.2), "importing asyncio is not part of the call: {:?}", reply.dur_s);
    let bench = h.ask(&HarnessRequest::Bench {
        handle,
        case: CaseInput { args: vec![json!(21)], ..CaseInput::default() },
        mode: ReplayMode::Pure,
        min_time_s: 0.05,
        max_iters: 200,
    });
    assert!(bench.ok, "{bench:?}");
    assert!(bench.iters.is_some_and(|i| i >= 1));
}

#[test]
fn bench_repeats_until_the_time_or_the_iteration_cap() {
    let p = project();
    let mut h = start(&p);
    let handle = load(&mut h, "double");
    let case = CaseInput { args: vec![json!([1, 2, 3])], ..CaseInput::default() };
    let timed = h.ask(&HarnessRequest::Bench {
        handle,
        case: case.clone(),
        mode: ReplayMode::Pure,
        min_time_s: 0.1,
        max_iters: 10_000_000,
    });
    assert!(timed.ok, "{timed:?}");
    assert!(timed.iters.unwrap() > 100, "{:?}", timed.iters);
    assert!(timed.total_s.unwrap() >= 0.1, "{:?}", timed.total_s);
    let capped = h.ask(&HarnessRequest::Bench { handle, case, mode: ReplayMode::Pure, min_time_s: 60.0, max_iters: 7 });
    assert_eq!(capped.iters, Some(7), "the iteration cap stops it long before 60 seconds");
    assert!(capped.total_s.unwrap() < 5.0);
}

#[test]
fn a_bench_of_a_function_that_changes_its_input_gets_fresh_input_every_time() {
    let p = project();
    let mut h = start(&p);
    let handle = load(&mut h, "mutate");
    let case = CaseInput { args: vec![json!([1])], ..CaseInput::default() };
    let bench = h.ask(&HarnessRequest::Bench {
        handle,
        case: case.clone(),
        mode: ReplayMode::Pure,
        min_time_s: 0.02,
        max_iters: 50,
    });
    assert!(bench.ok && bench.iters.is_some_and(|i| i >= 1), "{bench:?}");
    let again = h.ask(&HarnessRequest::Call { handle, case, mode: ReplayMode::Pure, timeout_s: 5.0 });
    assert_eq!(again.result, Some(json!(2)), "the recorded input was never touched");
}

#[test]
fn a_call_that_never_ends_is_stopped_at_the_timeout_and_the_harness_stays_usable() {
    let p = project();
    let mut h = start(&p);
    let handle = load(&mut h, "slow");
    let reply =
        h.ask(&HarnessRequest::Call { handle, case: CaseInput::default(), mode: ReplayMode::Pure, timeout_s: 0.3 });
    assert!(!reply.ok);
    assert_eq!(reply.error.as_deref(), Some("timeout"));
    let next = call(&mut h, "double", vec![json!([4])]);
    assert_eq!(next.result, Some(json!([8])), "the next request is served");
}

#[test]
fn a_call_stuck_inside_c_code_is_stopped_at_the_timeout_too() {
    // sum(range(3 * 10**9)) never gives the interpreter lock back, so no thread of that process can
    // answer. The watcher process answers, kills the worker and starts another one.
    let p = project();
    let mut h = start(&p);
    let stuck = load(&mut h, "stuck_in_c");
    let double = load(&mut h, "double");
    let started = std::time::Instant::now();
    let reply = h.ask(&HarnessRequest::Call {
        handle: stuck,
        case: CaseInput::default(),
        mode: ReplayMode::Pure,
        timeout_s: 0.5,
    });
    let took = started.elapsed().as_secs_f64();
    assert!(!reply.ok);
    assert_eq!(reply.error.as_deref(), Some("timeout"), "{reply:?}");
    assert!(took < 6.0, "the reply came when the clock said, not when the C call ended: {took}s");
    let next = h.ask(&call_request(double, vec![json!([4])]));
    assert_eq!(next.result, Some(json!([8])), "the same handles still work after the restart: {next:?}");
}

#[test]
fn a_function_that_kills_its_own_process_is_an_error_reply_and_the_harness_goes_on() {
    let p = project();
    let mut h = start(&p);
    let leave = load(&mut h, "leave");
    let double = load(&mut h, "double");
    let reply = h.ask(&call_request(leave, vec![]));
    assert!(!reply.ok, "{reply:?}");
    assert!(reply.error.as_deref().is_some_and(|e| e.contains("exit code 7")), "{reply:?}");
    let next = h.ask(&call_request(double, vec![json!([1, 2])]));
    assert_eq!(next.result, Some(json!([2, 4])), "{next:?}");
}

#[test]
fn a_bench_of_a_call_that_never_returns_is_stopped_too() {
    let p = project();
    let mut h = start(&p);
    let stuck = load(&mut h, "slow");
    let started = std::time::Instant::now();
    let reply = h.ask(&HarnessRequest::Bench {
        handle: stuck,
        case: CaseInput::default(),
        mode: ReplayMode::Pure,
        min_time_s: 0.01,
        max_iters: 10,
    });
    assert!(!reply.ok, "{reply:?}");
    assert_eq!(reply.error.as_deref(), Some("timeout"), "{reply:?}");
    assert!(started.elapsed().as_secs_f64() < 40.0);
    assert!(h.hello().ok);
}

#[test]
fn loading_something_that_is_not_there_says_why() {
    let p = project();
    let mut h = start(&p);
    for (target, needle) in [
        (SymbolRef::new("pkg/mod.py", "nothere", 0), "nothere"),
        (SymbolRef::new("pkg/mod.py", "outer.<locals>.inner", 0), "locals"),
        (SymbolRef::new("pkg/absent.py", "f", 0), "absent"),
    ] {
        let reply = h.ask(&HarnessRequest::Load { target });
        assert!(!reply.ok);
        assert!(reply.error.as_deref().is_some_and(|e| e.contains(needle)), "{reply:?}");
        assert!(reply.handle.is_none());
    }
    assert!(h.hello().ok, "still alive after errors");
}

#[test]
fn an_unknown_handle_and_a_broken_line_get_an_error_reply_not_a_crash() {
    let p = project();
    let mut h = start(&p);
    let reply = h.ask(&call_request(999, vec![]));
    assert!(!reply.ok && reply.error.is_some(), "{reply:?}");
    let broken = h.ask_raw("this is not json");
    assert!(!broken.ok && broken.error.is_some(), "{broken:?}");
    let unknown = h.ask_raw(r#"{"op":"dance"}"#);
    assert!(!unknown.ok, "{unknown:?}");
    assert!(h.hello().ok);
}

#[test]
fn a_value_that_cannot_be_rebuilt_is_an_error_naming_the_problem() {
    let p = project();
    let mut h = start(&p);
    let reply = call(&mut h, "double", vec![json!({"$t": "object", "class": "no_such_pkg.Thing", "fields": {}})]);
    assert!(!reply.ok);
    assert!(reply.error.as_deref().is_some_and(|e| e.contains("no_such_pkg.Thing")), "{reply:?}");
}

#[test]
fn what_the_function_prints_never_reaches_the_protocol_channel() {
    let p = project();
    let mut h = start(&p);
    h.hello();
    let reply = call(&mut h, "noisy", vec![]);
    assert_eq!(reply.result, Some(json!(1)));
    assert!(h.ask(&HarnessRequest::Hello { version: 1, pin: None }).ok);
    for line in &h.lines {
        let parsed: Result<HarnessReply, _> = serde_json::from_str(line);
        assert!(parsed.is_ok(), "every line on the channel is a reply: {line:?}");
        assert!(!line.contains("user line") && !line.contains("raw bytes"), "{line}");
    }
}

#[test]
fn a_big_result_is_sent_on_one_line() {
    let p = project();
    let mut h = start(&p);
    let reply = call(&mut h, "big", vec![json!(200_000)]);
    assert_eq!(reply.result.as_ref().and_then(Value::as_array).map(Vec::len), Some(200_000));
    assert_eq!(h.lines.last().unwrap().matches('\n').count(), 1);
}

// ------------------------------------------------------------------------------------- replay

fn stubbed(h: &mut Harness, name: &str, args: Vec<Value>, effects: Vec<Effect>) -> HarnessReply {
    let handle = load(h, name);
    let case = CaseInput { args, effects, ..CaseInput::default() };
    h.ask(&HarnessRequest::Call { handle, case, mode: ReplayMode::Stubbed, timeout_s: 5.0 })
}

fn effect(kind: &str, key: &str, request: Value, response: Value) -> Effect {
    Effect { kind: kind.into(), key: key.into(), request, response }
}

#[test]
fn stubbed_calls_run_in_the_pinned_world_not_on_a_recorded_clock() {
    let p = project();
    let mut h = start(&p);
    h.hello();
    let reply = stubbed(&mut h, "stamp", vec![], vec![]);
    assert!(reply.ok, "{reply:?}");
    let result = reply.result.unwrap().as_f64().unwrap();
    assert!(
        (1_700_000_000.0..1_700_000_001.0).contains(&result),
        "{result}: the default pin's clock, and random added less than 1"
    );
    assert_eq!(reply.effects_ok, Some(true), "the clock and random are not questions to the outside world");
    let again = stubbed(&mut h, "stamp", vec![], vec![]);
    assert_eq!(again.result, Some(json!(result)), "the same every time");
}

#[test]
fn a_stubbed_call_that_asks_for_more_than_was_recorded_is_refused() {
    let p = project();
    let mut h = Harness::start_closed(&p, &p.root, &["."]);
    h.hello();
    let reply = stubbed(&mut h, "db", vec![json!(7)], vec![]);
    assert!(reply.ok, "{reply:?}");
    assert_eq!(reply.effects_ok, Some(false), "it asked a database and nothing was recorded: {reply:?}");
    assert_eq!(reply.raised.as_ref().map(|r| r.type_name.as_str()), Some("sqlite3.OperationalError"));
    assert_eq!(reply.refused, vec!["sql select ?, ?".to_string()]);
}

#[test]
fn a_stubbed_call_that_asks_something_else_is_refused_and_the_recording_is_unused() {
    let p = project();
    let mut h = Harness::start_closed(&p, &p.root, &["."]);
    h.hello();
    let reply =
        stubbed(&mut h, "db", vec![json!(7)], vec![effect("env", "FAST_ANYTHING_TEST_VAR", Value::Null, json!("x"))]);
    assert_eq!(reply.effects_ok, Some(false), "{reply:?}");
    assert_eq!(reply.effects_unused, vec![0], "the recorded variable was never asked for");
}

#[test]
fn a_matching_sql_key_with_other_parameters_is_not_an_answer() {
    let p = project();
    let mut h = Harness::start_closed(&p, &p.root, &["."]);
    h.hello();
    let sql = effect(
        "sql",
        "select ?, ?",
        json!({"sql":"select ?, ?","params":[7,"a"],"many":false}),
        json!({"rows":[[7,"a"]],"description":["?","?"],"rowcount":-1,"lastrowid":null}),
    );
    let reply = stubbed(&mut h, "db", vec![json!(8)], vec![sql]);
    assert_eq!(reply.effects_ok, Some(false), "{reply:?}");
    assert_eq!(reply.effects_unused, vec![0]);
}

#[test]
fn stubbed_environment_and_database_answers_replace_the_real_ones() {
    let p = project();
    let mut h = Harness::start_closed(&p, &p.root, &["."]);
    h.hello();
    let env = stubbed(
        &mut h,
        "env_value",
        vec![],
        vec![effect("env", "FAST_ANYTHING_TEST_VAR", Value::Null, json!("hello"))],
    );
    assert_eq!(env.result, Some(json!("hello")));
    assert_eq!(env.effects_ok, Some(true));
    let sql = effect(
        "sql",
        "select ?, ?",
        json!({"sql": "select ?, ?", "params": [7, "a"], "many": false}),
        json!({"rows": [[7, "a"]], "description": ["?", "?"], "rowcount": -1, "lastrowid": null}),
    );
    let db = stubbed(&mut h, "db", vec![json!(7)], vec![sql]);
    assert!(db.ok, "no database exists and none is needed: {db:?}");
    assert_eq!(db.result, Some(json!([{"$t": "tuple", "v": [7, "a"]}])));
    assert_eq!(db.effects_ok, Some(true));
    assert!(db.refused.is_empty() && db.effects_unused.is_empty());
}

const EFFECTS_APP: &str = r#"
import os, sqlite3

def report(n):
    c = sqlite3.connect("shop.db")
    c.execute("create table if not exists t(a int)")
    c.execute("insert into t values (?)", (n,))
    rows = c.execute("select a from t where a = ?", (n,)).fetchall()
    c.commit()
    return {"rows": rows, "home": os.environ.get("FAST_ANYTHING_TEST_REPLAY", "-")}

def main():
    for n in (1, 2, 3):
        report(n)

if __name__ == "__main__":
    main()
"#;

fn capture_cases(p: &Project, file: &str, targets: &[&str], script: &str) -> Probed {
    let mut spec = p.spec(ProbeMode::Capture);
    spec.targets = targets.iter().map(|t| SymbolRef::new(file, *t, 0)).collect();
    spec.edge_cases = false;
    let run =
        crate::testkit::run_probed_outside(p, &spec, &[script], &[("FAST_ANYTHING_TEST_REPLAY", "from-the-recording")]);
    assert!(run.success, "{}", run.stderr);
    run
}

fn replay(h: &mut Harness, file: &str, case: &Case, mode: ReplayMode) -> HarnessReply {
    let target = case.target.split("::").nth(1).unwrap();
    let handle = h.load(file, target);
    let input = CaseInput {
        args: case.args.clone(),
        kwargs: case.kwargs.clone(),
        this: case.this.clone(),
        effects: case.effects.clone(),
        pin: None,
    };
    h.ask(&HarnessRequest::Call { handle, case: input, mode, timeout_s: 10.0 })
}

#[test]
fn a_recorded_case_replays_to_the_same_answer_with_the_outside_world_stubbed() {
    let p = Project::new(&[("app.py", EFFECTS_APP)]);
    let run = capture_cases(&p, "app.py", &["report"], "app.py");
    let cases: Vec<&Case> =
        run.cases.iter().filter(|c| c.target == "app.py::report" && c.origin == CaseOrigin::Recorded).collect();
    assert_eq!(cases.len(), 3);
    assert!(cases[0].has_effects());
    let kinds: Vec<&str> = cases[0].effects.iter().map(|e| e.kind.as_str()).collect();
    assert!(kinds.contains(&"sql") && kinds.contains(&"env"), "{kinds:?}");
    let mut h = Harness::start_closed(&p, &p.root, &["."]);
    h.hello();
    std::fs::remove_file(p.root.join("shop.db")).unwrap();
    for case in cases {
        let reply = replay(&mut h, "app.py", case, ReplayMode::Stubbed);
        assert!(reply.ok, "{reply:?}");
        assert_eq!(reply.effects_ok, Some(true), "{reply:?}");
        assert_eq!(reply.result, case.result, "the same rows and the same variable, with no database file at all");
    }
    assert!(!p.root.join("shop.db").exists(), "the replay made no database");
}

#[test]
fn replaying_a_changed_function_that_asks_different_questions_is_flagged() {
    let p = Project::new(&[("app.py", EFFECTS_APP)]);
    let run = capture_cases(&p, "app.py", &["report"], "app.py");
    let case =
        run.cases.iter().find(|c| c.target == "app.py::report" && c.origin == CaseOrigin::Recorded).unwrap().clone();
    let changed = EFFECTS_APP.replace("select a from t where a = ?", "select a from t where a = ? order by a");
    let other = Project::new(&[("app.py", &changed)]);
    let mut h = Harness::start_closed(&other, &other.root, &["."]);
    h.hello();
    let reply = replay(&mut h, "app.py", &case, ReplayMode::Stubbed);
    assert!(reply.ok, "{reply:?}");
    assert_eq!(reply.effects_ok, Some(false), "a different statement is a different question");
    assert_eq!(reply.refused, vec!["sql select a from t where a = ? order by a".to_string()]);
    assert!(!reply.effects_unused.is_empty(), "and the answer recorded for the old question is unused: {reply:?}");
}

// ----------------------------------------------------------------------------- layouts and paths

#[test]
fn a_src_layout_is_imported_under_its_package_name() {
    let p = Project::new(&[
        ("src/shop/__init__.py", ""),
        ("src/shop/pricing.py", "from . import util\n\ndef price(n):\n    return util.cents(n) + 1\n"),
        ("src/shop/util.py", "def cents(n):\n    return n * 100\n"),
    ]);
    let mut h = Harness::start(&p, &p.root, &["src"]);
    let handle = h.load("src/shop/pricing.py", "price");
    let reply = h.ask(&call_request(handle, vec![json!(3)]));
    assert_eq!(reply.result, Some(json!(301)));
}

#[test]
fn two_trees_with_the_same_files_give_each_their_own_answer() {
    let a = Project::new(&[("pkg/__init__.py", ""), ("pkg/m.py", "def f(x):\n    return x + 1\n")]);
    let b = Project::new(&[("pkg/__init__.py", ""), ("pkg/m.py", "def f(x):\n    return x + 2\n")]);
    let answer = |p: &Project| {
        let mut h = Harness::start(p, &p.root, &["."]);
        let handle = h.load("pkg/m.py", "f");
        h.ask(&call_request(handle, vec![json!(1)])).result
    };
    assert_eq!(answer(&a), Some(json!(2)));
    assert_eq!(answer(&b), Some(json!(3)));
}

#[test]
fn files_in_folders_with_spaces_and_non_ascii_letters_and_crlf_lines_load_fine() {
    let p = Project::new(&[("módulos ñ/cálculo.py", "def suma(a, b):\r\n    return a + b\r\n")]);
    let mut h = Harness::start(&p, &p.root, &["."]);
    let handle = h.load("módulos ñ/cálculo.py", "suma");
    let reply = h.ask(&call_request(handle, vec![json!(2), json!(3)]));
    assert!(reply.ok, "{reply:?}");
    assert_eq!(reply.result, Some(json!(5)));
}

#[test]
fn a_script_with_a_main_guard_loads_without_running_its_main() {
    let p = Project::new(&[(
        "tool.py",
        "def f(x):\n    return x * 3\n\nif __name__ == '__main__':\n    raise SystemExit('should not run')\n",
    )]);
    let mut h = Harness::start(&p, &p.root, &["."]);
    let handle = h.load("tool.py", "f");
    assert_eq!(h.ask(&call_request(handle, vec![json!(2)])).result, Some(json!(6)));
}

#[test]
fn the_harness_does_not_leave_bytecode_files_in_the_tree() {
    let p = project();
    let mut h = start(&p);
    call(&mut h, "double", vec![json!([1])]);
    drop(h);
    assert!(
        !p.root.join("pkg/__pycache__").exists(),
        "the base and the candidate tree stay byte for byte as they were"
    );
}

#[test]
fn sql_replay_checks_literals_bound_batches_and_omitted_parameters() {
    let source = r#"
import sqlite3

def query(n):
    c = sqlite3.connect("orders.db")
    c.execute("create table if not exists orders(id integer, value blob)")
    c.executemany("insert into orders values (?, ?)", ([v, b"offer"] for v in (n, n+1)))
    return c.execute("select id from orders where id = 7").fetchall()

if __name__ == "__main__":
    print(query(7))
"#;
    let p = Project::new(&[("app.py", source)]);
    let run = capture_cases(&p, "app.py", &["query"], "app.py");
    let case = run.cases.iter().find(|c| c.target == "app.py::query" && c.origin == CaseOrigin::Recorded).unwrap();
    assert_eq!(case.effects.iter().filter(|e| e.kind == "sql").count(), 3);
    for (script, arg, valid) in [
        (source.to_string(), 7, true),
        (source.to_string(), 8, false),
        (source.replace("where id = 7", "where id = 8"), 7, false),
        (source.replace("where id = 7\")", "where id = 7\", ())"), 7, true),
        (source.replace("b\"offer\"", "b\"other\""), 7, false),
    ] {
        p.write("app.py", &script);
        let mut h = Harness::start_closed(&p, &p.root, &["."]);
        h.hello();
        let mut copy = case.clone();
        copy.args[0] = json!(arg);
        let got = replay(&mut h, "app.py", &copy, ReplayMode::Stubbed);
        assert_eq!(got.effects_ok, Some(valid), "{script} {got:?}");
        if valid {
            assert_eq!(got.result, case.result);
        }
    }
}

#[test]
fn http_replay_checks_the_actual_post_body_and_query_without_contacting_the_server() {
    let script = r#"
import http.server, threading, http.client

def send(port, query, body, read):
    c = http.client.HTTPConnection('127.0.0.1', port)
    c.request('POST', '/orders/7?token=' + query, body)
    if read:
        c.getresponse().read()
    c.close()
    return 'processed'

class H(http.server.BaseHTTPRequestHandler):
    def do_POST(self):
        self.rfile.read(int(self.headers['content-length']))
        self.send_response(204)
        self.end_headers()
    def log_message(self, *a):
        pass

if __name__ == "__main__":
    srv = http.server.HTTPServer(("127.0.0.1", 0), H)
    threading.Thread(target=srv.serve_forever, daemon=True).start()
    send(srv.server_address[1], 'A', 'value=7', True)
"#;
    let p = Project::new(&[("app.py", script)]);
    let run = capture_cases(&p, "app.py", &["send"], "app.py");
    let case = run.cases.iter().find(|c| c.target == "app.py::send" && c.origin == CaseOrigin::Recorded).unwrap();
    let mut h = Harness::start_closed(&p, &p.root, &["."]);
    h.hello();
    for (query, body, read, valid) in [
        ("A", "value=7", true, true),
        ("B", "value=7", true, false),
        ("A", "value=9", true, false),
        ("A", "value=7", false, false),
        ("A", "", true, false),
    ] {
        let mut copy = case.clone();
        copy.args[1] = json!(query);
        copy.args[2] = json!(body);
        copy.args[3] = json!(read);
        let got = replay(&mut h, "app.py", &copy, ReplayMode::Stubbed);
        assert_eq!(got.effects_ok, Some(valid), "{got:?}");
        if valid {
            assert_eq!(got.result, case.result);
        }
    }
}

const HTTP_APP: &str = r#"
import http.server, threading, urllib.request

def fetch(port, n):
    with urllib.request.urlopen("http://127.0.0.1:%d/item/%d?x=1" % (port, n)) as r:
        return [r.status, r.read().decode()]

class H(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        body = ("item " + self.path).encode()
        self.send_response(200)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)
    def log_message(self, *a):
        pass

def main():
    srv = http.server.HTTPServer(("127.0.0.1", 0), H)
    threading.Thread(target=srv.serve_forever, daemon=True).start()
    fetch(srv.server_address[1], 7)

if __name__ == "__main__":
    main()
"#;

#[test]
fn a_recorded_http_call_replays_without_any_server() {
    let p = Project::new(&[("app.py", HTTP_APP)]);
    let run = capture_cases(&p, "app.py", &["fetch"], "app.py");
    let case =
        run.cases.iter().find(|c| c.target == "app.py::fetch" && c.origin == CaseOrigin::Recorded).expect("a case");
    assert_eq!(case.result.as_ref().unwrap()[0], json!(200));
    let http: Vec<&Effect> = case.effects.iter().filter(|e| e.kind == "http").collect();
    assert_eq!(http.len(), 1, "{:?}", case.effects);
    assert_eq!(http[0].key, "GET http://127.0.0.1/item/:id", "no port, no query");
    assert!(http[0].request["body_sha256"].is_string());
    // The server is gone in the replay: the port in the recorded arguments answers nothing.
    let mut h = Harness::start(&p, &p.root, &["."]);
    let reply = replay(&mut h, "app.py", case, ReplayMode::Stubbed);
    assert!(reply.ok, "{reply:?}");
    assert_eq!(reply.raised, None, "{reply:?}");
    assert_eq!(reply.effects_ok, Some(true));
    assert_eq!(reply.result, case.result);
    // An unreadable stream is marked null, distinct from an older recording without a digest.
    let mut unknown = case.clone();
    let get = unknown.effects.iter_mut().find(|e| e.kind == "http").unwrap();
    get.request["body_sha256"] = serde_json::Value::Null;
    let reply = replay(&mut h, "app.py", &unknown, ReplayMode::Stubbed);
    assert_eq!(reply.effects_ok, Some(false), "{reply:?}");
}

#[test]
fn the_harness_shows_what_a_caller_sees_beyond_the_data() {
    let p = project();
    let mut h = start(&p);
    h.hello();
    assert!(call(&mut h, "shared", vec![]).reused.is_empty());
    assert_eq!(call(&mut h, "shared", vec![]).reused, ["$"], "the same list was returned twice");
    call(&mut h, "echo", vec![json!([1])]);
    assert!(call(&mut h, "echo", vec![json!([1])]).reused.is_empty(), "giving an argument back is not a cache");
    assert_eq!(call(&mut h, "echo", vec![json!([1])]).traits, ["argument 1 at $"], "the caller's own list came back");
    assert_eq!(call(&mut h, "later", vec![]).traits, ["coroutine"]);
    let detail = call(&mut h, "fail_with", vec![json!(7)]).raised.and_then(|r| r.detail).expect("the fields");
    assert_eq!(detail["fields"]["code"], json!(7));
    let handle = load(&mut h, "by_ref");
    let mut ask = |xs: Value| h.ask(&call_request(handle, vec![xs])).result;
    assert_eq!(ask(json!([1, 2])), Some(json!(2)));
    assert_eq!(ask(json!([1, 2, 3])), Some(json!(2)), "an answer kept by the identity of a list is stale");
}
