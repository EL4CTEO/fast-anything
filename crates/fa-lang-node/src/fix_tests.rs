//! Tests that came with the review of the pinned world and the closed outside: worker threads, real work that races
//! a virtual timer, timers a call leaves behind, recorded answers matched by their values, whole 64-bit seeds,
//! multi-statement SQL, request bodies of every kind, writes of programs that failed, folders, and the places
//! environment variables are read. Real `node`, real harness and probe processes.

use crate::closed_tests::{Server, harness_in, other_temp_folder};
use crate::node_tests::{Harness, Project, capture_spec, field, input, recorded, run_node_script};
use fa_core::capture::Effect;
use fa_core::profile::IoKind;
use fa_core::protocol::{CaseInput, Pin, ProbeMode, ReplayMode};
use serde_json::{Value, json};

const DEFAULT_CLOCK: u64 = 1_700_000_000_000;

fn call(
    h: &mut Harness,
    file: &str,
    name: &str,
    args: Vec<Value>,
    mode: ReplayMode,
) -> fa_core::protocol::HarnessReply {
    let handle = h.load(file, name);
    h.call_with(handle, CaseInput { args, ..CaseInput::default() }, mode, 30.0)
}

// ------------------------------------------------------------------ worker threads the project starts

const WORKER_LIB: &str = r#"
const { Worker } = require('node:worker_threads');
const os = require('node:os');
const path = require('node:path');
const run = (code, data) => new Promise((resolve) => {
  const w = new Worker(code, { eval: true, workerData: data });
  w.on('message', resolve);
  w.on('error', (e) => resolve({ error: e.code || e.message }));
});
const WRITE = `const fs = require('node:fs'); const { parentPort, workerData } = require('node:worker_threads');
  try { fs.writeFileSync(workerData, 'x'); parentPort.postMessage('wrote'); } catch (e) { parentPort.postMessage(e.code); }`;
const FETCH = `const { parentPort, workerData } = require('node:worker_threads');
  fetch(workerData).then(() => parentPort.postMessage('fetched'), (e) => parentPort.postMessage(e.cause && e.cause.code));`;
const writes = (file) => run(WRITE, file);
const fetches = (url) => run(FETCH, url);
const nested = (file) => run(`const { Worker, parentPort, workerData } = require('node:worker_threads');
  const w = new Worker(${JSON.stringify(WRITE)}, { eval: true, workerData });
  w.on('message', (m) => parentPort.postMessage('inner ' + m));`, file);
const writesTemp = () => writes(path.join(os.tmpdir(), 'fa-worker-temp.txt'));
const world = () => run(`const { parentPort } = require('node:worker_threads');
  parentPort.postMessage([Date.now(), Math.random(), require('node:crypto').randomUUID(), new Date().toISOString()]);`);
module.exports = { writes, fetches, nested, writesTemp, world };
"#;

#[test]
fn a_worker_thread_the_project_starts_is_closed_and_pinned_like_the_thread_that_started_it() {
    let server = Server::start();
    let p = Project::new(&[("lib.js", WORKER_LIB)]);
    let (_temp, env) = other_temp_folder();
    for mode in [ReplayMode::Pure, ReplayMode::Stubbed] {
        let mut h = harness_in(&p, &env);
        let target = p.root.join("worker.txt");
        let reply = call(&mut h, "lib.js", "writes", vec![json!(target.to_string_lossy())], mode);
        assert_eq!(reply.result, Some(json!("EACCES")), "{mode:?}: the worker saw a closed door: {reply:?}");
        assert_eq!(reply.effects_ok, Some(false), "{mode:?}: {reply:?}");
        assert!(reply.refused.iter().any(|r| r.starts_with("file-write ")), "{mode:?}: {:?}", reply.refused);
        assert!(!target.exists(), "{mode:?}: the worker wrote nothing");

        let reply = call(&mut h, "lib.js", "fetches", vec![json!(server.url("/fromworker"))], mode);
        assert_eq!(reply.result, Some(json!("ECONNREFUSED")), "{mode:?}: {reply:?}");
        assert_eq!(reply.effects_ok, Some(false));
        assert!(reply.refused.iter().any(|r| r.starts_with("http GET ")), "{:?}", reply.refused);

        // a worker of a worker is closed as well
        let deep = p.root.join("deep.txt");
        let reply = call(&mut h, "lib.js", "nested", vec![json!(deep.to_string_lossy())], mode);
        assert_eq!(reply.result, Some(json!("inner EACCES")), "{mode:?}: {reply:?}");
        assert_eq!(reply.effects_ok, Some(false));
        assert!(!deep.exists());

        // the temporary folder is free to use in a worker, as it is outside one
        let reply = call(&mut h, "lib.js", "writesTemp", vec![], mode);
        assert_eq!((reply.result, reply.effects_ok), (Some(json!("wrote")), Some(true)), "{mode:?}");

        // and the clock and the dice of a worker are the pinned ones, the same in every call
        let first = call(&mut h, "lib.js", "world", vec![], mode);
        let second = call(&mut h, "lib.js", "world", vec![], mode);
        assert_eq!(first.result, second.result, "{mode:?}");
        let got = first.result.unwrap();
        assert_eq!(got[0], json!(DEFAULT_CLOCK), "{mode:?}: {got}");
        assert_eq!(got[3], json!("2023-11-14T22:13:20.000Z"));
        h.bye();
    }
    assert_eq!(server.hits(), 0, "no request ever reached the server, from a worker either");
}

#[test]
fn a_project_that_sits_under_the_temporary_folder_is_not_a_temporary_place() {
    // (the project of a test is made in the real temporary folder, and the harness is not told otherwise)
    let lib = "const fs = require('node:fs'); const os = require('node:os'); const path = require('node:path');\nconst tryWrite = (f) => { try { fs.writeFileSync(f, 'x'); return 'wrote'; } catch (e) { return e.code; } };\nmodule.exports = { inProject: () => tryWrite(path.join(__dirname, 'made.txt')), inTemp: () => tryWrite(path.join(os.tmpdir(), 'fa-sibling-of-project.txt')) };\n";
    let p = Project::new(&[("lib.js", lib)]);
    let mut h = p.harness();
    h.hello();
    let reply = call(&mut h, "lib.js", "inProject", vec![], ReplayMode::Pure);
    assert_eq!(reply.result, Some(json!("EACCES")), "{reply:?}");
    assert_eq!(reply.effects_ok, Some(false));
    assert!(!p.root.join("made.txt").exists());
    let reply = call(&mut h, "lib.js", "inTemp", vec![], ReplayMode::Pure);
    assert_eq!(reply.result, Some(json!("wrote")), "{reply:?}");
    assert_eq!(reply.effects_ok, Some(true));
    h.bye();
    let _ = std::fs::remove_file(std::env::temp_dir().join("fa-sibling-of-project.txt"));
}

#[test]
fn an_http2_session_that_is_refused_never_says_it_connected() {
    let lib = "exports.h2 = () => new Promise((resolve) => {\n  const c = require('node:http2').connect('http://127.0.0.1:9');\n  const seen = [];\n  c.on('connect', () => seen.push('connect'));\n  c.on('error', (e) => { seen.push(e.code); setTimeout(() => resolve(seen), 30); });\n});\n";
    let p = Project::new(&[("lib.js", lib)]);
    let mut h = p.harness();
    h.hello();
    let reply = call(&mut h, "lib.js", "h2", vec![], ReplayMode::Pure);
    assert_eq!(reply.result, Some(json!(["ECONNREFUSED"])), "{reply:?}");
    assert_eq!(reply.effects_ok, Some(false));
    h.bye();
}

// ------------------------------------------------------------------ recorded answers are matched by their values

const VALUES_LIB: &str = r#"
const path = require('node:path');
const Database = require('better-sqlite3');
const db = new Database(path.join(__dirname, 'app.db'));
const name = (id) => db.prepare('SELECT name FROM users WHERE id = ?').get(id);
const two = (a, b) => [name(a), name(b)];
module.exports = { two };
"#;

fn values_case() -> (Project, fa_core::capture::Case) {
    let mut files = crate::node_tests::fake_packages();
    files.push(("lib.js", VALUES_LIB));
    files.push(("run.js", "console.log(JSON.stringify(require('./lib.js').two(1, 2)));"));
    let p = Project::new(&files);
    let mut spec = capture_spec(&p, &[("lib.js", "two")], 10);
    spec.edge_cases = false;
    let out = p.run(&spec, &["run.js"]);
    assert_eq!(out.code, Some(0), "{}", out.stderr);
    let mut case = recorded(&p.cases(&spec), "lib.js::two")[0].clone();
    assert_eq!(case.effects.len(), 2, "{:?}", case.effects);
    case.effects[0].response = json!({"name": "ada"});
    case.effects[1].response = json!({"name": "bob"});
    (p, case)
}

fn ask_two(h: &mut Harness, case: &fa_core::capture::Case, a: u32, b: u32) -> fa_core::protocol::HarnessReply {
    let handle = h.load("lib.js", "two");
    h.call_with(
        handle,
        CaseInput { args: vec![json!(a), json!(b)], effects: case.effects.clone(), ..CaseInput::default() },
        ReplayMode::Stubbed,
        20.0,
    )
}

#[test]
fn a_recorded_answer_is_given_for_the_values_it_was_recorded_for_and_a_call_that_asks_for_others_is_marked() {
    let (p, case) = values_case();
    let mut h = p.harness();
    h.hello();
    let reply = ask_two(&mut h, &case, 1, 2);
    assert_eq!(reply.result, Some(json!([{"name": "ada"}, {"name": "bob"}])), "{reply:?}");
    assert_eq!((reply.effects_ok, reply.effects_unused.len()), (Some(true), 0));
    // the other order: each question gets the answer recorded for its own values
    let reply = ask_two(&mut h, &case, 2, 1);
    assert_eq!(reply.result, Some(json!([{"name": "bob"}, {"name": "ada"}])), "{reply:?}");
    assert_eq!((reply.effects_ok, reply.refused.len()), (Some(true), 0));
    // a candidate that asks for id 1 twice gets no second answer for id 1: the call is marked, not judged by it
    let reply = ask_two(&mut h, &case, 1, 1);
    assert_eq!(reply.effects_ok, Some(false), "{reply:?}");
    assert!(
        reply
            .refused
            .iter()
            .any(|r| r.starts_with("sql SELECT name FROM users WHERE id = ?") && r.contains("other values")),
        "{:?}",
        reply.refused
    );
    // and so does one that asks for values nobody recorded
    let reply = ask_two(&mut h, &case, 7, 8);
    assert_eq!(reply.effects_ok, Some(false), "{reply:?}");
    h.bye();
}

#[test]
fn a_database_in_memory_answers_for_itself_and_the_recording_of_its_statement_is_only_marked_as_asked() {
    let lib = "const { DatabaseSync } = require('node:sqlite');\nexports.mem = () => {\n  const db = new DatabaseSync(':memory:');\n  db.exec('CREATE TABLE t (a)');\n  db.prepare('INSERT INTO t VALUES (?)').run(8);\n  return db.prepare('SELECT a FROM t').get();\n};\n";
    let p = Project::new(&[("lib.js", lib), ("run.js", "console.log(JSON.stringify(require('./lib.js').mem()));")]);
    let mut spec = capture_spec(&p, &[("lib.js", "mem")], 10);
    spec.edge_cases = false;
    let out = p.run(&spec, &["run.js"]);
    assert_eq!(out.code, Some(0), "{}", out.stderr);
    let case = recorded(&p.cases(&spec), "lib.js::mem")[0].clone();
    assert_eq!(case.effects.len(), 3, "{:?}", case.effects);
    let mut effects: Vec<Effect> = case.effects.clone();
    effects.last_mut().unwrap().response = json!({"a": 999});
    let mut h = p.harness();
    h.hello();
    let handle = h.load("lib.js", "mem");
    let reply = h.call_with(handle, CaseInput { effects, ..CaseInput::default() }, ReplayMode::Stubbed, 20.0);
    assert_eq!(reply.result, Some(json!({"a": 8})), "the database answers, not the recording: {reply:?}");
    assert_eq!(reply.effects_ok, Some(true));
    assert!(reply.effects_unused.is_empty(), "the statements that ran for real used up their recordings: {reply:?}");
    h.bye();
}

#[test]
fn the_port_of_a_server_on_this_machine_does_not_count_when_a_recorded_answer_is_looked_for() {
    let lib = "async function getText(url) { const r = await fetch(url); return r.text(); }\nexports.ask = async (base) => [await getText(base + '/a/1'), await getText(base + '/b/2')];\n";
    let run = "const http = require('node:http');\nconst server = http.createServer((req, res) => res.end('answer ' + req.url)).listen(0, async () => {\n  console.log(JSON.stringify(await require('./lib.js').ask('http://127.0.0.1:' + server.address().port)));\n  server.close();\n});\n";
    let p = Project::new(&[("lib.js", lib), ("run.js", run)]);
    let mut spec = capture_spec(&p, &[("lib.js", "ask")], 10);
    spec.edge_cases = false;
    assert_eq!(p.run(&spec, &["run.js"]).code, Some(0));
    let case = recorded(&p.cases(&spec), "lib.js::ask")[0].clone();
    let base = case.args[0].as_str().unwrap().to_string();
    let port = base.rsplit(':').next().unwrap().to_string();
    // the next run of the program has its server on another port
    let at = |text: &str| text.replace(&format!(":{port}"), ":4");
    let effects: Vec<Effect> = case
        .effects
        .iter()
        .map(|e| Effect {
            key: at(&e.key),
            request: serde_json::from_str(&at(&e.request.to_string())).unwrap(),
            ..e.clone()
        })
        .collect();
    assert!(effects[0].key.contains("127.0.0.1:4/a/:id"), "{:?}", effects[0].key);
    let mut h = p.harness();
    h.hello();
    let handle = h.load("lib.js", "ask");
    let reply = h.call_with(
        handle,
        CaseInput { args: vec![json!(base)], effects, ..CaseInput::default() },
        ReplayMode::Stubbed,
        20.0,
    );
    assert_eq!(reply.result, case.result, "{reply:?}");
    assert_eq!((reply.effects_ok, reply.effects_unused.len()), (Some(true), 0), "{reply:?}");
    h.bye();
}

// ------------------------------------------------------------------ real work against virtual time

const RACE_LIB: &str = r#"
const fs = require('node:fs');
const zlib = require('node:zlib');
const crypto = require('node:crypto');
const { Worker } = require('node:worker_threads');
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const race = (work, label) => Promise.race([work.then(() => label), sleep(1000).then(() => 'timeout')]);
exports.read = () => race(fs.promises.readFile(__filename), 'read');
exports.readCallback = () => race(new Promise((r) => fs.readFile(__filename, r)), 'read');
exports.gzip = () => race(new Promise((r) => zlib.gzip(Buffer.alloc(12e6, 1), r)), 'gzip');
exports.pbkdf2 = () => race(new Promise((r) => crypto.pbkdf2('a', 'b', 300000, 64, 'sha512', r)), 'pbkdf2');
exports.digest = () => race(crypto.subtle.digest('SHA-256', Buffer.alloc(1e6, 1)), 'digest');
exports.worker = () => race(new Promise((r) => {
  const w = new Worker('let x = 0; for (let i = 0; i < 2e8; i++) x += i; require("node:worker_threads").parentPort.postMessage(x);', { eval: true });
  w.on('message', r);
}), 'worker');
exports.timeoutWins = () => Promise.race([sleep(5).then(() => 'timer'), new Promise((r) => setImmediate(() => setImmediate(() => r('immediate')))) ]);
"#;

#[test]
fn real_work_always_beats_a_virtual_timeout_however_slow_the_machine_is() {
    let p = Project::new(&[("lib.js", RACE_LIB)]);
    for run in 0..2 {
        let mut h = p.harness();
        h.hello();
        for (name, want, times) in [
            ("read", "read", 12),
            ("readCallback", "read", 6),
            ("gzip", "gzip", 3),
            ("pbkdf2", "pbkdf2", 3),
            ("digest", "digest", 3),
            ("worker", "worker", 2),
        ] {
            let handle = h.load("lib.js", name);
            for n in 0..times {
                let reply = h.call(handle, input(vec![]));
                assert_eq!(
                    reply.result,
                    Some(json!(want)),
                    "harness {run}, {name}, call {n}: the real work finishes before the virtual timeout"
                );
            }
        }
        // a nested immediate also wins a race against a virtual timer
        let reply = call(&mut h, "lib.js", "timeoutWins", vec![], ReplayMode::Pure);
        assert_eq!(reply.result, Some(json!("immediate")), "immediates are real and come first: {reply:?}");
        h.bye();
    }
}

const LEFTOVER_LIB: &str = r#"
const fs = require('node:fs');
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
let ticks = 0;
setInterval(() => ticks++, 1000);
let fired = 0;
exports.leak = () => { setTimeout(() => { fired++; }, 50); return 1; };
exports.firedByNow = async () => { await sleep(100); return fired; };
exports.afterLeak = async () => { const t0 = Date.now(); await sleep(0); return Date.now() - t0; };
exports.readClock = async () => { const t0 = Date.now(); for (let i = 0; i < 20; i++) await fs.promises.readFile(__filename); return [Date.now() - t0, ticks]; };
exports.bump = async () => { await sleep(2500); return ticks; };
exports.churn = () => {
  for (let i = 0; i < 300000; i++) { const t = setTimeout(() => {}, 30000); clearTimeout(t); }
  return require(PIN).stats();
};
exports.later = () => require(PIN).stats();
"#;

fn leftover_project() -> Project {
    let p = Project::new(&[("lib.js", "")]);
    let pin = crate::runtime::node_path(&p.rt.join("pin.cjs"));
    let lib = LEFTOVER_LIB.replace("PIN", &format!("{pin:?}"));
    std::fs::write(p.root.join("lib.js"), lib).unwrap();
    p
}

fn sequence(p: &Project, calls: &[&str]) -> Vec<Value> {
    let mut h = p.harness();
    h.hello();
    let out = calls
        .iter()
        .map(|name| {
            let reply = call(&mut h, "lib.js", name, vec![], ReplayMode::Pure);
            assert!(reply.ok && reply.raised.is_none(), "{name}: {reply:?}");
            reply.result.unwrap_or(Value::Null)
        })
        .collect();
    h.bye();
    out
}

#[test]
fn timers_a_call_leaves_behind_do_not_fire_later_and_a_timer_of_the_module_does_not_depend_on_how_long_anything_really_took()
 {
    let p = leftover_project();
    let calls = ["leak", "firedByNow", "afterLeak", "readClock", "readClock", "bump", "bump", "bump", "readClock"];
    let a = sequence(&p, &calls);
    let b = sequence(&p, &calls);
    assert_eq!(a, b, "two harness processes give the same answers to the same calls");
    assert_eq!(a[1], json!(0), "the timer of an earlier call never fires in a later one");
    assert_eq!(a[2], json!(1), "a call that sleeps for nothing sees the clock one millisecond later and no more");
    for i in [3, 4] {
        assert_eq!(
            a[i],
            json!([0, 0]),
            "twenty real reads take no virtual time and no timer of the module ticks: {}",
            a[i]
        );
    }
    assert_eq!(a[8], json!([0, 6]), "I/O preserves the six ticks from the preceding calls");
    // the module's interval ticks twice in 2500 ms, in each call, starting from the pin each time
    assert_eq!([&a[5], &a[6], &a[7]], [&json!(2), &json!(4), &json!(6)]);
}

#[test]
fn cancelled_timers_are_freed_and_a_call_with_hundreds_of_thousands_of_them_does_not_use_up_the_memory() {
    let p = leftover_project();
    let mut h = p.harness();
    h.hello();
    for round in 0..3 {
        let reply = call(&mut h, "lib.js", "churn", vec![], ReplayMode::Pure);
        assert!(reply.ok && reply.raised.is_none(), "round {round}: {reply:?}");
        let stats = reply.result.unwrap();
        let heap = field(&stats, "heap").as_u64().unwrap();
        assert!(
            heap < 5000,
            "round {round}: the queue holds only what is still wanted, not {heap} dead entries: {stats}"
        );
        assert_eq!(field(&stats, "ids"), json!(0));
    }
    let reply = call(&mut h, "lib.js", "later", vec![], ReplayMode::Pure);
    assert!(field(&reply.result.unwrap(), "heap").as_u64().unwrap() < 5000);
    h.bye();
}

// ------------------------------------------------------------------ whole 64-bit seeds, and the last real clocks

const DICE_LIB: &str = "exports.dice = () => [Math.random(), require('node:crypto').randomUUID()];\nexports.stamps = () => {\n  const crypto = require('node:crypto');\n  const out = { mark: performance.mark('m').startTime, event: new Event('x').timeStamp, pseudo: crypto.pseudoRandomBytes(4).toString('hex') };\n  out.measure = performance.measure('d', 'm').duration;\n  out.measureNow = performance.measure('n').duration;\n  if (typeof crypto.rng === 'function') out.rng = crypto.rng(4).toString('hex');\n  return out;\n};\n";

fn dice_with_seed(p: &Project, seed: u64) -> Value {
    let mut h = p.harness();
    h.hello_with(Some(Pin { clock_ms: DEFAULT_CLOCK, seed }));
    let reply = call(&mut h, "lib.js", "dice", vec![], ReplayMode::Pure);
    h.bye();
    reply.result.expect("a result")
}

#[test]
fn seeds_past_two_to_the_fifty_third_power_are_read_exactly_and_make_streams_of_their_own() {
    let p = Project::new(&[("lib.js", DICE_LIB)]);
    let big = 1u64 << 53;
    let seeds = [0, 1, big, big + 1, big + 2, u64::MAX - 1, u64::MAX];
    let results: Vec<Value> = seeds.iter().map(|s| dice_with_seed(&p, *s)).collect();
    for i in 0..seeds.len() {
        for j in i + 1..seeds.len() {
            assert_ne!(results[i], results[j], "seeds {} and {} are two streams", seeds[i], seeds[j]);
        }
    }
    assert_eq!(dice_with_seed(&p, u64::MAX), results[6], "and the same seed is the same stream");
    // a case may carry a big seed of its own
    let mut h = p.harness();
    h.hello();
    let handle = h.load("lib.js", "dice");
    let with = |h: &mut Harness, seed: u64| {
        h.call(handle, CaseInput { pin: Some(Pin { clock_ms: DEFAULT_CLOCK, seed }), ..CaseInput::default() }).result
    };
    assert_eq!(with(&mut h, big + 1), Some(results[3].clone()));
    assert_ne!(with(&mut h, big), with(&mut h, big + 1));
    h.bye();
}

#[test]
fn a_probe_seed_past_two_to_the_fifty_third_power_is_read_exactly_too() {
    let p = Project::new(&[("dice.js", "console.log(Math.random());\n")]);
    let run = |seed: u64| {
        let mut spec = p.spec(ProbeMode::Profile);
        spec.seed = Some(seed);
        p.run(&spec, &["dice.js"]).stdout
    };
    let big = 1u64 << 53;
    assert_ne!(run(big), run(big + 1));
    assert_ne!(run(u64::MAX), run(u64::MAX - 1));
    assert_ne!(run(u64::MAX), run(0));
    assert_eq!(run(u64::MAX), run(u64::MAX));
}

#[test]
fn performance_marks_event_times_and_the_old_names_of_random_bytes_are_pinned_too() {
    let p = Project::new(&[("lib.js", DICE_LIB)]);
    let one = |p: &Project| {
        let mut h = p.harness();
        h.hello();
        let first = call(&mut h, "lib.js", "stamps", vec![], ReplayMode::Pure);
        let second = call(&mut h, "lib.js", "stamps", vec![], ReplayMode::Pure);
        h.bye();
        assert!(first.ok && first.raised.is_none(), "{first:?}");
        assert_eq!(first.result, second.result, "one harness, two calls");
        first.result.unwrap()
    };
    let a = one(&p);
    let b = one(&p);
    assert_eq!(a, b, "two harness processes");
    assert_eq!(
        field(&a, "mark").as_f64(),
        Some(100.0),
        "a mark made at the start of a call is stamped with the virtual clock"
    );
    assert_eq!(field(&a, "event").as_f64(), Some(100.0));
    assert_eq!(field(&a, "measure").as_f64(), Some(0.0));
}

// ------------------------------------------------------------------ what a probe lists as writes

fn writes_of_script(p: &Project, script: &str, env: &[(&str, &str)]) -> Vec<(IoKind, String, String)> {
    let mut spec = p.spec(ProbeMode::Profile);
    spec.writes = true;
    let out = p.run_with(&spec, &[script], env);
    assert_eq!(out.code, Some(0), "{}", out.stderr);
    let all = p.reports(&spec);
    let report = all.iter().find(|r| r.argv.iter().any(|a| a.ends_with(script))).expect("a report");
    report.writes.iter().map(|w| (w.kind, w.key.clone(), w.digest.clone())).collect()
}

#[test]
fn a_string_of_several_statements_is_a_write_when_any_statement_in_it_is_one() {
    let script = r#"
const { DatabaseSync } = require('node:sqlite');
const db = new DatabaseSync(':memory:');
db.exec('CREATE TABLE t (a)');
db.exec('BEGIN; INSERT INTO t VALUES (1); COMMIT;');
db.exec('SELECT 1; DELETE FROM t');
db.exec('select 1;\ninsert into t values (2)');
db.exec('BEGIN; COMMIT;');
db.exec('SELECT 1; SELECT 2');
db.exec('PRAGMA user_version; SELECT 3');
db.exec("SELECT 'a;b'; SELECT 'c'");
db.exec('SELECT "x;y" FROM (SELECT 1 AS "x;y")');
"#;
    let p = Project::new(&[("multi.cjs", script)]);
    let keys: Vec<String> = writes_of_script(&p, "multi.cjs", &[]).into_iter().map(|(_, key, _)| key).collect();
    assert_eq!(
        keys,
        vec![
            "CREATE TABLE t (a)",
            "BEGIN; INSERT INTO t VALUES (?); COMMIT",
            "SELECT ?; DELETE FROM t",
            "select ?; insert into t values (?)",
        ],
        "writes hidden inside a longer string are listed under the key of the whole string; strings of reads and of transaction control are not"
    );
}

#[test]
fn what_a_request_sends_is_in_its_digest_whatever_kind_of_body_it_is() {
    let script = r#"
const http = require('node:http');
const server = http.createServer((req, res) => { req.resume(); req.on('end', () => res.end('ok')); });
const stream = (text) => new ReadableStream({ start(c) { c.enqueue(Buffer.from(text)); c.close(); } });
const form = (v) => { const f = new FormData(); f.append('a', v); f.append('file', new File([v], 'x.txt', { type: 'text/plain' })); return f; };
server.listen(0, async () => {
  const u = 'http://127.0.0.1:' + server.address().port + '/p';
  const post = (body) => fetch(u, { method: 'POST', body, duplex: 'half' });
  await post('AAA');
  await fetch(new Request(u, { method: 'POST', body: 'AAA' }));
  await fetch(new Request(u, { method: 'POST', body: 'BBB' }));
  await post(new Blob(['AAA']));
  await post(new Blob(['BBB']));
  await post(new Uint8Array([65, 65, 65]));
  await post(form('1'));
  await post(form('2'));
  await post(stream('AAA'));
  await post(stream('BBB'));
  await post(new URLSearchParams({ q: 'AAA' }));
  await fetch(u, { method: 'POST' });
  server.close();
});
"#;
    let p = Project::new(&[("bodies.cjs", script)]);
    let digests: Vec<String> = writes_of_script(&p, "bodies.cjs", &[]).into_iter().map(|(_, _, d)| d).collect();
    assert_eq!(digests.len(), 12, "{digests:?}");
    let same =
        |a: usize, b: usize| assert_eq!(digests[a], digests[b], "bodies {a} and {b} hold the same bytes: {digests:?}");
    let other = |a: usize, b: usize| assert_ne!(digests[a], digests[b], "bodies {a} and {b} differ: {digests:?}");
    for a in [1, 3, 5, 8] {
        same(0, a); // 'AAA' as text, as a Request, a Blob, bytes and a stream
    }
    for a in [4, 9] {
        same(2, a); // 'BBB' as a Request, a Blob and a stream
    }
    other(0, 2);
    other(6, 7); // two forms that differ in a field and a file
    other(0, 10);
    other(0, 11);
    assert!(digests.iter().all(|d| d.len() == 16 && d.chars().all(|c| c.is_ascii_hexdigit())), "{digests:?}");
}

#[test]
fn a_program_that_ran_and_failed_is_listed_and_one_that_never_started_is_not() {
    let script = r#"
const cp = require('node:child_process');
const http = require('node:http');
try { cp.execFileSync(process.execPath, ['-e', "require('node:fs').writeFileSync('side.txt', 'x'); process.exit(3)"], { stdio: 'ignore' }); } catch {}
try { cp.execSync('exit 4', { stdio: 'ignore' }); } catch {}
try { cp.execFileSync('fa-no-such-program-here'); } catch {}
cp.spawnSync('fa-no-such-program-here');
const lost = cp.spawn('fa-no-such-program-here', []);
lost.on('error', async () => {
  const server = http.createServer((req, res) => { req.on('data', () => {}); req.on('end', () => req.socket.destroy()); });
  server.listen(0, async () => {
    await fetch('http://127.0.0.1:' + server.address().port + '/x', { method: 'POST', body: 'z' }).catch(() => {});
    server.close();
  });
});
"#;
    let p = Project::new(&[("failing.cjs", script)]);
    let list = writes_of_script(&p, "failing.cjs", &[]);
    let kinds: Vec<(IoKind, String)> =
        list.iter().map(|(k, key, _)| (*k, key.split(" http://").next().unwrap().to_string())).collect();
    assert_eq!(
        kinds,
        vec![
            (IoKind::Subprocess, "node".to_string()),
            (IoKind::Subprocess, "exit".to_string()),
            (IoKind::Http, "POST".to_string()),
        ],
        "{list:?}"
    );
    assert!(p.root.join("side.txt").exists(), "the program really ran and changed something");
}

#[test]
fn a_folder_that_is_copied_has_a_digest_of_what_it_holds_and_a_big_file_is_told_by_its_size() {
    let script = r#"
const fs = require('node:fs');
fs.mkdirSync('src');
fs.writeFileSync('src/a.txt', 'one');
fs.mkdirSync('src/sub');
fs.writeFileSync('src/sub/b.txt', 'deep');
fs.cpSync('src', 'dst1', { recursive: true });
fs.cpSync('src', 'dst2', { recursive: true });
fs.writeFileSync('src/a.txt', 'two');
fs.cpSync('src', 'dst3', { recursive: true });
fs.cpSync('src', 'dst4', { recursive: true });
fs.rmSync('dst4', { recursive: true });
"#;
    let p = Project::new(&[("tree.cjs", script)]);
    let list = writes_of_script(&p, "tree.cjs", &[]);
    let digest = |key: &str| {
        list.iter().find(|(_, k, _)| k == key).map(|(_, _, d)| d.clone()).unwrap_or_else(|| panic!("{key} in {list:?}"))
    };
    assert_eq!(digest("dst1"), digest("dst2"), "two copies of one folder");
    assert_ne!(digest("dst1"), digest("dst3"), "a copy of the folder after one file changed");
    assert_ne!(digest("dst1"), "gone");
    let history: Vec<_> = list.iter().filter(|(_, key, _)| key == "dst4").map(|(_, _, d)| d.as_str()).collect();
    assert_eq!(history, [digest("dst3").as_str(), "removed"], "copy followed by removal");
}

#[test]
fn a_project_that_sits_under_the_temporary_folder_still_lists_its_own_file_writes() {
    // this project is in the real temporary folder: its files are not scratch files, files beside it are
    let script = "const fs = require('node:fs'); const os = require('node:os'); const path = require('node:path');\nfs.writeFileSync('mine.txt', 'x');\nfs.writeFileSync(path.join(os.tmpdir(), 'fa-not-listed-beside.txt'), 'y');\n";
    let p = Project::new(&[("under.cjs", script)]);
    let list = writes_of_script(&p, "under.cjs", &[]);
    let keys: Vec<&str> = list.iter().map(|(_, k, _)| k.as_str()).collect();
    assert_eq!(keys, vec!["mine.txt"], "{list:?}");
    let _ = std::fs::remove_file(std::env::temp_dir().join("fa-not-listed-beside.txt"));
}

#[test]
fn a_seeded_run_inside_another_seeded_run_is_a_root_again_and_only_its_own_children_are_children() {
    let p = Project::new(&[("dice.js", "console.log(Math.random());\n")]);
    let mut spec = p.spec(ProbeMode::Profile);
    spec.seed = Some(7);
    let plain = p.run(&spec, &["dice.js"]).stdout;
    // the mark of some other run (what a run that started this one would have left in the environment)
    let inside = p.run_with(&spec, &["dice.js"], &[("FAST_PROBE_CHILD", "1")]).stdout;
    assert_eq!(plain, inside, "a mark of another run is not this run's: it is still a root");
    let mine = std::fs::read_to_string(p.root.join(".fast").join(format!("spec-{:?}.json", spec.mode))).unwrap();
    assert!(mine.contains("\"seed\":7"));
}

// ------------------------------------------------------------------ the shape of a Set, and the names of environment variables

#[test]
fn a_set_keeps_the_order_it_was_built_in_because_javascript_code_can_see_it() {
    let p = Project::new(&[]);
    let script = "const wire = require(process.argv[2]);\nconst encoded = wire.encode(new Set([3, 1, 2]));\nconst back = [...wire.decode(encoded)];\nconsole.log(JSON.stringify([encoded, back]));\n";
    let out = run_node_script(&p, script, &[&crate::node_tests::rt_wire(&p)], None);
    let got: Value = serde_json::from_str(out.trim()).unwrap();
    assert_eq!(got[0], json!({"$t": "set", "v": [3, 1, 2]}));
    assert_eq!(got[1], json!([3, 1, 2]));
}

#[test]
fn no_runtime_file_reads_or_sets_an_environment_variable_outside_the_three_prefixes() {
    let mut bad = Vec::new();
    for (file, text) in crate::runtime::FILES {
        let mut rest = *text;
        while let Some(at) = rest.find("process.env.") {
            let after = &rest[at + "process.env.".len()..];
            let name: String = after.chars().take_while(|c| c.is_alphanumeric() || *c == '_').collect();
            rest = after;
            let allowed = ["FAST_PROBE_", "FAST_HARNESS_", "FAST_ANYTHING_"].iter().any(|p| name.starts_with(p));
            // `NAME` is the example in a comment; the program's own variables are looked up by a computed name
            if !name.is_empty() && !allowed && name != "NAME" {
                bad.push(format!("{file}: process.env.{name}"));
            }
        }
    }
    assert!(bad.is_empty(), "{bad:?}");
}
