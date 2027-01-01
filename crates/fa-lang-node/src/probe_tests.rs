//! What the probe records and reports: the effects a capture keeps, the writes outside the process, seeded runs, the stop
//! file, the names and times in the profile, and the names of the environment variables the runtime uses.

use crate::node_tests::{Project, capture_spec, field, function, now_ms, recorded, run_node_script};
use fa_core::capture::CaseOrigin;
use fa_core::profile::IoKind;
use fa_core::protocol::{OutsideWrite, ProbeMode, ProbeReport};
use serde_json::json;
use std::io::{BufRead, BufReader};
use std::process::Stdio;
use std::time::{Duration, Instant};

fn base64(text: &str) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in text.as_bytes().chunks(3) {
        let n = chunk.iter().enumerate().fold(0u32, |acc, (i, b)| acc | (u32::from(*b) << (16 - 8 * i)));
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(TABLE[((n >> (18 - 6 * i)) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// The first 16 hex digits of sha256 over `text`, computed by node itself.
fn sha16(p: &Project, text: &str) -> String {
    let script = "const t = require('node:fs').readFileSync(0, 'utf8'); process.stdout.write(require('node:crypto').createHash('sha256').update(t).digest('hex').slice(0, 16));";
    run_node_script(p, script, &[], Some(text))
}

// ------------------------------------------------------------------ what a capture records

#[test]
fn a_capture_keeps_file_reads_with_their_key_request_and_response_and_the_time_the_call_started() {
    let lib = r#"
const fs = require('node:fs');
function text() { return fs.readFileSync('note.txt', 'utf8'); }
function binary() { return fs.readFileSync('bin.dat').length; }
function big() { return fs.readFileSync('big.txt', { encoding: 'utf8', flag: 'r' }).length; }
function outside(p) { return fs.readFileSync(p, 'latin1').length; }
module.exports = { text, binary, big, outside };
"#;
    let elsewhere = tempfile::tempdir().unwrap();
    let far = elsewhere.path().join("far.txt");
    std::fs::write(&far, "far away").unwrap();
    let far_text = far.to_string_lossy().into_owned();
    let run = format!(
        "const l = require('./lib.cjs'); l.text(); l.binary(); l.big(); l.outside({});",
        serde_json::to_string(&far_text).unwrap()
    );
    let big = "y".repeat(65 * 1024);
    let p = Project::new(&[("lib.cjs", lib), ("run.cjs", &run), ("note.txt", "hello"), ("big.txt", &big)]);
    std::fs::write(p.root.join("bin.dat"), [0u8, 159, 146, 150, 1, 2]).unwrap();
    let mut spec =
        capture_spec(&p, &[("lib.cjs", "text"), ("lib.cjs", "binary"), ("lib.cjs", "big"), ("lib.cjs", "outside")], 10);
    spec.edge_cases = false;
    let before = now_ms();
    let out = p.run(&spec, &["run.cjs"]);
    let after = now_ms();
    assert_eq!(out.code, Some(0), "{}", out.stderr);
    let cases = p.cases(&spec);

    let text = &recorded(&cases, "lib.cjs::text")[0];
    assert!((before..=after).contains(&text.at_ms), "at_ms is Date.now() when the call started: {}", text.at_ms);
    assert_eq!(text.effects.len(), 1, "{:?}", text.effects);
    let e = &text.effects[0];
    assert_eq!(
        (e.kind.as_str(), e.key.as_str()),
        ("file-read", "note.txt"),
        "the key is the path relative to the root"
    );
    assert_eq!(e.request, json!({"encoding": "utf8", "flag": "r"}));
    assert_eq!(
        e.response,
        json!({"digest": "2cf24dba5fb0a30e", "size": 5, "text": "hello"}),
        "size, 16 hex digits of sha256, and the content when it is small"
    );

    let binary = &recorded(&cases, "lib.cjs::binary")[0];
    let e = &binary.effects[0];
    assert_eq!(e.key, "bin.dat");
    assert_eq!(e.response["size"], 6);
    assert_eq!(e.response["b64"], "AJ+SlgEC", "bytes that are not text come back as base64 and not as text");
    assert!(e.response.get("text").is_none());

    let big = &recorded(&cases, "lib.cjs::big")[0];
    let e = &big.effects[0];
    assert_eq!(e.response["size"], 65 * 1024);
    assert_eq!(e.response["digest"].as_str().unwrap().len(), 16);
    assert!(
        e.response.get("text").is_none() && e.response.get("b64").is_none(),
        "above 64 KiB there is no content: {e:?}"
    );

    let outside = &recorded(&cases, "lib.cjs::outside")[0];
    let e = &outside.effects[0];
    assert_eq!(e.key.replace('\\', "/"), far_text.replace('\\', "/"), "outside the root the key is the absolute path");
    assert_eq!(e.request, json!({"encoding": "latin1", "flag": "r"}));
}

#[test]
fn a_capture_records_no_time_or_random_effects_and_a_clock_reader_still_gets_edge_cases() {
    let lib = r#"
const crypto = require('node:crypto');
function stamp(x) { return [x, Date.now() > 0, Math.random() < 1, performance.now() >= 0, process.hrtime.bigint() > 0n, crypto.randomUUID().length]; }
function when(x) { return { x, t: Date.now() }; }
function lenOf(s) { return s.length; }
module.exports = { stamp, lenOf, when };
"#;
    let p = Project::new(&[
        ("lib.cjs", lib),
        ("run.cjs", "const l = require('./lib.cjs'); l.stamp(1); l.lenOf('abc'); l.when('a');"),
    ]);
    let spec = capture_spec(&p, &[("lib.cjs", "stamp"), ("lib.cjs", "lenOf"), ("lib.cjs", "when")], 10);
    let out = p.run(&spec, &["run.cjs"]);
    assert_eq!(out.code, Some(0), "{}", out.stderr);
    let cases = p.cases(&spec);
    let stamp = &recorded(&cases, "lib.cjs::stamp")[0];
    assert!(stamp.effects.is_empty(), "{:?}", stamp.effects);
    assert!(cases.iter().all(|c| c.effects.iter().all(|e| e.kind != "time" && e.kind != "random")));
    assert!(
        cases.iter().any(|c| c.target == "lib.cjs::stamp" && c.origin == CaseOrigin::Edge),
        "a target that only read the clock and the dice touched nothing outside: it gets edge cases"
    );
    // while the original is asked about invented inputs, the pinned world of the default pin is installed:
    // the answers do not depend on the real clock, and the case says at which clock it was asked
    let edges: Vec<_> = cases.iter().filter(|c| c.target == "lib.cjs::when" && c.origin == CaseOrigin::Edge).collect();
    assert!(!edges.is_empty());
    for c in edges {
        assert_eq!(c.at_ms, 1_700_000_000_000, "{c:?}");
        assert_eq!(field(c.result.as_ref().unwrap(), "t"), json!(1_700_000_000_000u64), "{c:?}");
    }
}

#[test]
fn the_environment_variable_that_names_the_edge_sandbox_starts_with_the_probe_prefix() {
    let (all, bad) = env_names();
    assert!(all.iter().any(|n| n == "FAST_PROBE_EDGE_SANDBOX"), "{all:?}");
    assert!(!all.iter().any(|n| n == "FAST_EDGE_SANDBOX"));
    assert!(
        bad.is_empty(),
        "every variable the runtime reads or sets starts with FAST_PROBE_, FAST_HARNESS_ or FAST_ANYTHING_: {bad:?}"
    );
}

/// Every `FAST_...` name in the runtime files, and the ones that do not start with an allowed prefix.
fn env_names() -> (Vec<String>, Vec<String>) {
    let mut all = Vec::new();
    for (_, text) in crate::runtime::FILES {
        let bytes = text.as_bytes();
        let mut i = 0;
        while let Some(found) = text[i..].find("FAST_") {
            let start = i + found;
            let mut end = start;
            while end < bytes.len()
                && (bytes[end].is_ascii_uppercase() || bytes[end].is_ascii_digit() || bytes[end] == b'_')
            {
                end += 1;
            }
            let before_ok = start == 0 || !(bytes[start - 1].is_ascii_alphanumeric() || bytes[start - 1] == b'_');
            if before_ok {
                all.push(text[start..end].to_string());
            }
            i = end.max(start + 1);
        }
    }
    all.sort();
    all.dedup();
    let bad = all
        .iter()
        .filter(|n| !["FAST_PROBE_", "FAST_HARNESS_", "FAST_ANYTHING_"].iter().any(|p| n.starts_with(p)))
        .cloned()
        .collect();
    (all, bad)
}

// ------------------------------------------------------------------ what a run changes outside the process

const WRITES_SCRIPT: &str = r#"
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const http = require('node:http');
const cp = require('node:child_process');
const { DatabaseSync } = require('node:sqlite');

const db = new DatabaseSync(':memory:');
db.exec('CREATE TABLE users (id INTEGER PRIMARY KEY, name TEXT)');
db.prepare('INSERT INTO users VALUES (?, ?)').run(1, 'ann');
db.prepare('SELECT * FROM users WHERE id = ?').get(1);
db.exec('BEGIN');
db.prepare("UPDATE users SET name = 'bob' WHERE id = 1").run();
db.exec('COMMIT');
db.prepare('WITH x AS (SELECT 1 AS a) SELECT a FROM x').all();
db.prepare('PRAGMA user_version').get();
db.exec('PRAGMA user_version = 3');
db.prepare('EXPLAIN SELECT 1').all();
db.prepare('VALUES (1)').all();
db.exec('SAVEPOINT s1');
db.exec('RELEASE s1');

fs.writeFileSync('out.txt', 'hello');
fs.appendFileSync('out.txt', ' there');
fs.readFileSync('out.txt', 'utf8');
fs.writeFileSync(path.join(os.tmpdir(), 'fa-writes-temp.txt'), 'not listed');
fs.mkdirSync('.fast/scratch', { recursive: true });
fs.writeFileSync('.fast/scratch/x.txt', 'not listed either');
fs.copyFileSync('out.txt', 'copy.txt');
fs.renameSync('copy.txt', 'moved.txt');
fs.rmSync('moved.txt');
fs.unlinkSync('out.txt');

const server = http.createServer((req, res) => {
  let body = '';
  req.on('data', (c) => (body += c));
  req.on('end', () => res.end('ok ' + req.method));
});
const call = (method, url, body) => new Promise((resolve) => {
  const req = http.request(url, { method }, (res) => { res.resume(); res.on('end', resolve); });
  req.on('error', resolve);
  req.end(body);
});
server.listen(0, async () => {
  const base = 'http://127.0.0.1:' + server.address().port;
  await call('GET', base + '/items/5');
  await call('POST', base + '/items/5', '{"a":1}');
  await call('HEAD', base + '/items/5');
  await call('OPTIONS', base + '/items/5');
  await call('PUT', base + '/items/6', 'second');
  await call('DELETE', base + '/items/7');
  server.close();

  cp.execFileSync(process.execPath, ['-e', '0']);
  const stream = fs.createWriteStream('stream.txt');
  stream.write('abc');
  stream.on('close', () => {
    fs.rmSync('stream.txt');
    fs.readFileSync(__filename);
  });
  stream.end('def');
});
"#;

fn writes_of(report: &ProbeReport) -> Vec<(IoKind, String)> {
    report.writes.iter().map(|w: &OutsideWrite| (w.kind, w.key.clone())).collect()
}

/// The report of the process that ran `script` (a program that starts others has one report for each of them).
fn report_of(p: &Project, spec: &fa_core::protocol::ProbeSpec, script: &str) -> ProbeReport {
    let all = p.reports(spec);
    let found = all.iter().find(|r| r.argv.iter().any(|a| a.ends_with(script)));
    found
        .cloned()
        .unwrap_or_else(|| panic!("no report for {script} among {:?}", all.iter().map(|r| &r.argv).collect::<Vec<_>>()))
}

/// The same list with the port of the local server taken out of the keys (it changes with every run).
fn without_port(list: &[(IoKind, String)]) -> Vec<(IoKind, String)> {
    list.iter()
        .map(|(k, key)| match key.find("127.0.0.1:") {
            Some(at) => {
                let tail = &key[at + 10..];
                let digits = tail.chars().take_while(|c| c.is_ascii_digit()).count();
                (*k, format!("{}PORT{}", &key[..at + 10], &tail[digits..]))
            }
            None => (*k, key.clone()),
        })
        .collect()
}

/// Environment that moves the temporary folder away from the project (which sits in the real one).
fn temp_env(dir: &tempfile::TempDir) -> Vec<(&'static str, String)> {
    let text = dir.path().to_string_lossy().into_owned();
    vec![("TEMP", text.clone()), ("TMP", text.clone()), ("TMPDIR", text)]
}

fn run_with_temp(
    p: &Project,
    spec: &fa_core::protocol::ProbeSpec,
    args: &[&str],
    dir: &tempfile::TempDir,
) -> crate::node_tests::Output {
    let env = temp_env(dir);
    let pairs: Vec<(&str, &str)> = env.iter().map(|(k, v)| (*k, v.as_str())).collect();
    p.run_with(spec, args, &pairs)
}

#[test]
fn the_writes_list_names_every_change_made_outside_the_process_in_call_order_and_never_a_read() {
    let p = Project::new(&[("writes.cjs", WRITES_SCRIPT)]);
    for mode in [ProbeMode::Profile, ProbeMode::Capture] {
        let temp = tempfile::tempdir().unwrap();
        let mut spec = p.spec(mode);
        spec.writes = true;
        if mode == ProbeMode::Capture {
            spec.edge_cases = false;
        }
        let out = run_with_temp(&p, &spec, &["writes.cjs"], &temp);
        assert_eq!(out.code, Some(0), "{mode:?}: {}", out.stderr);
        let report = report_of(&p, &spec, "writes.cjs");
        let sql = |k: &str| (IoKind::Sql, k.to_string());
        let file = |k: &str| (IoKind::FileWrite, k.to_string());
        let http = |m: &str| (IoKind::Http, format!("{m} http://127.0.0.1:PORT/items/:id"));
        let want = vec![
            sql("CREATE TABLE users (id INTEGER PRIMARY KEY, name TEXT)"),
            sql("INSERT INTO users VALUES (?, ?)"),
            sql("UPDATE users SET name = ? WHERE id = ?"),
            sql("PRAGMA user_version = ?"),
            file("out.txt"),
            file("out.txt"),
            file("copy.txt"),
            file("copy.txt"),
            file("moved.txt"),
            file("moved.txt"),
            file("out.txt"),
            http("POST"),
            http("PUT"),
            http("DELETE"),
            (IoKind::Subprocess, "node".to_string()),
            file("stream.txt"),
            file("stream.txt"),
        ];
        assert_eq!(without_port(&writes_of(&report)), want, "{mode:?}: {:#?}", report.writes);
        assert_eq!(report.writes_dropped, 0);
        // the digests: sha256 over the canonical JSON of the wire encoding, computed here by node on its own
        let bytes = |text: &str| sha16(&p, &format!(r#"{{"$t":"bytes","b64":"{}","class":"Buffer"}}"#, base64(text)));
        let digests: Vec<&str> = report.writes.iter().map(|w| w.digest.as_str()).collect();
        assert_eq!(digests[0], sha16(&p, "[]"), "a statement with no values: the digest of an empty list");
        assert_eq!(digests[1], sha16(&p, r#"[1,"ann"]"#), "the values bound to the statement");
        assert_eq!(digests[4], bytes("hello"), "a file: the bytes it holds when the write is done");
        assert_eq!(digests[5], bytes("hello there"));
        assert_eq!(digests[6], bytes("hello there"), "a copy holds the content of the original");
        assert_eq!(digests[7], "removed", "a name that goes away says so");
        assert_eq!(digests[8], bytes("hello there"), "a renamed file holds what it held");
        assert_eq!(digests[9], "removed");
        assert_eq!(digests[10], "removed");
        assert_eq!(digests[11], bytes(r#"{"a":1}"#), "a request: the body");
        assert_eq!(digests[12], bytes("second"));
        assert_eq!(digests[13], bytes(""), "a request with no body: the digest of no bytes");
        assert_eq!(digests[14], sha16(&p, r#"["-e","0"]"#), "a program: its list of arguments");
        assert_eq!(digests[15], bytes("abcdef"), "a stream counts when it closes, with all it wrote");
        assert_eq!(digests[16], "removed");
        assert!(
            report
                .writes
                .iter()
                .all(|w| w.digest == "removed"
                    || (w.digest.len() == 16 && w.digest.chars().all(|c| c.is_ascii_hexdigit()))),
            "{:?}",
            report.writes
        );
        assert!(
            !report.writes.iter().any(|w| w.key.contains("fa-writes-temp") || w.key.contains(".fast")),
            "temporary and .fast files are not listed"
        );
    }
}

#[test]
fn only_twenty_thousand_writes_are_listed_and_the_rest_are_counted() {
    let script = "const { DatabaseSync } = require('node:sqlite');\nconst db = new DatabaseSync(':memory:');\ndb.exec('CREATE TABLE t (a)');\nconst insert = db.prepare('INSERT INTO t VALUES (?)');\nfor (let i = 0; i < 20004; i++) insert.run(i);\ndb.prepare('SELECT count(*) AS n FROM t').get();\n";
    let p = Project::new(&[("many.cjs", script)]);
    let mut spec = p.spec(ProbeMode::Profile);
    spec.writes = true;
    let out = p.run(&spec, &["many.cjs"]);
    assert_eq!(out.code, Some(0), "{}", out.stderr);
    let report = p.report(&spec);
    assert_eq!(report.writes.len(), 20_000);
    assert_eq!(report.writes_dropped, 5, "20005 writes: the first 20000 are listed, the other 5 counted");
    assert_eq!(report.writes[0].key, "CREATE TABLE t (a)");
    assert_eq!(report.writes[1].digest, sha16(&p, "[0]"));
    assert!(report.writes.iter().all(|w| w.kind == IoKind::Sql));
}

// ------------------------------------------------------------------ seeded runs

const DICE_SCRIPT: &str = "const crypto = require('node:crypto');\nconsole.log(Math.random(), crypto.randomUUID(), crypto.randomBytes(4).toString('hex'));\n";

fn seeded(p: &Project, script: &str, seed: Option<u64>, mode: ProbeMode) -> crate::node_tests::Output {
    let mut spec = p.spec(mode);
    spec.seed = seed;
    p.run(&spec, &[script])
}

#[test]
fn a_seeded_run_prints_the_same_dice_twice_other_dice_with_another_seed_and_changes_nothing_without_one() {
    let p = Project::new(&[("dice.js", DICE_SCRIPT)]);
    for mode in [ProbeMode::Profile, ProbeMode::Capture] {
        let seven = seeded(&p, "dice.js", Some(7), mode);
        let seven_again = seeded(&p, "dice.js", Some(7), mode);
        let eight = seeded(&p, "dice.js", Some(8), mode);
        assert_eq!(seven.code, Some(0), "{}", seven.stderr);
        assert_eq!(seven.stdout.split_whitespace().count(), 3, "{}", seven.stdout);
        assert_eq!(seven.stdout, seven_again.stdout, "{mode:?}: seed 7 twice");
        assert_ne!(seven.stdout, eight.stdout, "{mode:?}: seed 8 is another stream");
        let free = seeded(&p, "dice.js", None, mode);
        let free_again = seeded(&p, "dice.js", None, mode);
        assert_ne!(free.stdout, free_again.stdout, "{mode:?}: with no seed the dice are the program's own");
    }
}

#[test]
fn a_seeded_run_leaves_the_clock_alone_and_reaches_threads_and_child_processes_each_with_a_stream_of_its_own() {
    let main = r#"
const { Worker } = require('node:worker_threads');
const cp = require('node:child_process');
const t0 = Date.now();
const mine = Math.random();
const child = cp.execFileSync(process.execPath, [require('node:path').join(__dirname, 'child.js')]).toString().trim();
const other = cp.execFileSync(process.execPath, [require('node:path').join(__dirname, 'child.js'), 'second']).toString().trim();
const worker = new Worker("require('node:worker_threads').parentPort.postMessage(Math.random())", { eval: true });
worker.on('message', (fromWorker) => {
  setTimeout(() => console.log(JSON.stringify({ mine, child, other, fromWorker, waited: Date.now() - t0 >= 60, real: Date.now() })), 60);
});
"#;
    let child = "console.log(Math.random());\n";
    let p = Project::new(&[("main.js", main), ("child.js", child)]);
    let run = |seed: u64| {
        let before = now_ms();
        let out = seeded(&p, "main.js", Some(seed), ProbeMode::Profile);
        let after = now_ms();
        assert_eq!(out.code, Some(0), "{}", out.stderr);
        let got: serde_json::Value =
            serde_json::from_str(out.stdout.trim()).unwrap_or_else(|e| panic!("{e}: {}", out.stdout));
        let real = got["real"].as_u64().unwrap();
        assert!((before..=after).contains(&real), "the clock is the real one: {real}");
        assert_eq!(got["waited"], true, "and a timer really waits");
        got
    };
    let a = run(7);
    let b = run(7);
    let c = run(8);
    assert_eq!(a["mine"], b["mine"]);
    assert_eq!(a["child"], b["child"], "a child process takes its stream from the seed and its command line");
    assert_eq!(a["other"], b["other"]);
    assert_eq!(a["fromWorker"], b["fromWorker"], "a worker thread is seeded too");
    assert_ne!(a["child"], a["other"], "the same program with other arguments is another stream");
    assert_ne!(a["mine"], a["child"], "the child does not repeat its parent");
    assert_ne!(a["mine"], a["fromWorker"]);
    assert_ne!(a["mine"], c["mine"]);
    assert_ne!(a["child"], c["child"]);
}

// ------------------------------------------------------------------ the stop file

#[test]
fn a_stop_file_ends_a_server_and_its_child_process_and_both_leave_a_report() {
    let server = r#"
const http = require('node:http');
const cp = require('node:child_process');
const path = require('node:path');
cp.spawn(process.execPath, [path.join(__dirname, 'forever.js')], { stdio: ['ignore', 'inherit', 'inherit'] });
http.createServer((req, res) => res.end('hi')).listen(0, () => console.log('server up'));
"#;
    let forever = "setInterval(() => {}, 1000);\nconsole.log('child up');\n";
    let p = Project::new(&[("server.js", server), ("forever.js", forever)]);
    let mut spec = p.spec(ProbeMode::Profile);
    let stop = p.root.join(".fast").join("stop-now");
    spec.stop_file = Some(crate::runtime::node_path(&stop));
    let mut cmd = p.command(&spec, &["server.js"], &[]);
    let mut child = cmd.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().expect("node starts");
    let stdout = child.stdout.take().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            let _ = tx.send(Some(line));
        }
        let _ = tx.send(None);
    });
    let mut ready = std::collections::BTreeSet::new();
    let started = Instant::now();
    while ready.len() < 2 && started.elapsed() < Duration::from_secs(30) {
        if let Ok(Some(line)) = rx.recv_timeout(Duration::from_millis(100)) {
            ready.insert(line);
        }
    }
    assert_eq!(ready.len(), 2, "both programs came up: {ready:?}");
    std::fs::write(&stop, "").unwrap();
    let asked = Instant::now();
    let mut ended = false;
    let mut closed = false;
    while asked.elapsed() < Duration::from_secs(3) && !(ended && closed) {
        if !ended && matches!(child.try_wait(), Ok(Some(_))) {
            ended = true;
        }
        // the output pipe closes only when every process that held it has ended
        match rx.recv_timeout(Duration::from_millis(20)) {
            Ok(None) | Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => closed = true,
            _ => {}
        }
    }
    if !ended {
        let _ = child.kill();
    }
    assert!(ended, "the server ended within 3 s of the stop file");
    assert!(closed, "and so did the program it started");
    assert_eq!(child.wait().unwrap().code(), Some(0), "with exit code 0");
    let reports = p.reports(&spec);
    assert_eq!(
        reports.len(),
        2,
        "one report for each process: {:?}",
        reports.iter().map(|r| &r.argv).collect::<Vec<_>>()
    );
    assert!(reports.iter().any(|r| r.argv.iter().any(|a| a.ends_with("forever.js"))));
}

// ------------------------------------------------------------------ names and times in the profile

#[test]
fn an_outside_call_in_an_anonymous_function_says_anonymous_and_only_top_level_code_says_module() {
    let main = r#"
import { DatabaseSync } from 'node:sqlite';
const db = new DatabaseSync(':memory:');
db.exec('CREATE TABLE t (a)');
db.prepare('SELECT 1 AS top FROM t').all();
[1].forEach(() => { db.prepare('SELECT 2 AS inside_arrow FROM t').all(); });
const named = (): number => db.prepare('SELECT 3 AS named_arrow FROM t').all().length;
named();
function declared(): number { return db.prepare('SELECT 4 AS declared FROM t').all().length; }
declared();
const run = async () => { await Promise.resolve(); db.prepare('SELECT 5 AS later FROM t').all(); };
await run();
setTimeout(() => { db.prepare('SELECT 6 AS timer FROM t').all(); }, 1);
await new Promise((resolve) => setTimeout(resolve, 20));
"#;
    let p = Project::new(&[("package.json", r#"{"type":"module"}"#), ("src/main.ts", main)]);
    let spec = p.spec(ProbeMode::Profile);
    let out = p.run(&spec, &["src/main.ts"]);
    assert_eq!(out.code, Some(0), "{}", out.stderr);
    let report = p.report(&spec);
    let site = |key: &str| {
        let g = report
            .io
            .iter()
            .find(|g| g.key.contains(key))
            .unwrap_or_else(|| panic!("{key} in {:?}", report.io.iter().map(|g| &g.key).collect::<Vec<_>>()));
        (g.site_file.clone().unwrap_or_default(), g.site_name.clone().unwrap_or_default())
    };
    assert_eq!(site("top"), ("src/main.ts".to_string(), "(module)".to_string()), "top-level code of a module");
    assert_eq!(site("inside_arrow").1, "(anonymous)", "an arrow function with no name");
    assert_eq!(site("named_arrow").1, "named", "an arrow function that a constant names");
    assert_eq!(site("declared").1, "declared");
    assert_eq!(site("later").1, "run", "after an await it is still the function that made the call");
    assert_eq!(site("timer").1, "(anonymous)", "a callback given to a timer");
    // the call graph says the same: the anonymous callback is a function with that name, and "(module)" is only the top level
    let names: Vec<(&str, &str)> = report
        .functions
        .iter()
        .filter(|f| f.file == "src/main.ts")
        .map(|f| (f.name.as_str(), f.file.as_str()))
        .collect();
    assert!(names.iter().filter(|(n, _)| *n == "(module)").count() <= 1, "{names:?}");
    for (index, f) in report.functions.iter().enumerate() {
        if f.name == "(module)" {
            assert!(f.file == "src/main.ts", "{f:?}");
        }
        let _ = index;
    }
}

#[test]
fn twenty_requests_that_each_wait_twenty_milliseconds_take_between_a_third_and_nine_tenths_of_a_second() {
    let script = r#"
const http = require('node:http');
const server = http.createServer((req, res) => { setTimeout(() => res.end('late'), 20); });
const get = (url) => new Promise((resolve, reject) => {
  http.get(url, { agent: false }, (res) => { res.resume(); res.on('end', resolve); }).on('error', reject);
});
server.listen(0, async () => {
  const url = 'http://127.0.0.1:' + server.address().port + '/slow/1';
  for (let i = 0; i < 20; i++) await get(url);
  server.close();
});
"#;
    let p = Project::new(&[("slow.js", script)]);
    let spec = p.spec(ProbeMode::Profile);
    let out = p.run(&spec, &["slow.js"]);
    assert_eq!(out.code, Some(0), "{}", out.stderr);
    let report = p.report(&spec);
    let group = report.io.iter().find(|g| g.kind == IoKind::Http).unwrap_or_else(|| panic!("{:?}", report.io));
    assert_eq!(group.count, 20);
    assert!(
        (0.3..0.9).contains(&group.total_s),
        "a request ends when its answer has been read, not when the socket closes: {} s for 20 requests of 20 ms",
        group.total_s
    );
}

#[test]
fn the_probes_own_time_is_one_pseudo_function_that_is_not_the_projects() {
    let script = r#"
const { DatabaseSync } = require('node:sqlite');
const db = new DatabaseSync(':memory:');
db.exec('CREATE TABLE t (a)');
const insert = db.prepare('INSERT INTO t VALUES (?)');
function work(n) { for (let i = 0; i < n; i++) insert.run(i); }
work(150000);
"#;
    let p = Project::new(&[("busy.cjs", script)]);
    let mut spec = p.spec(ProbeMode::Profile);
    spec.io = true;
    spec.writes = true;
    let out = p.run(&spec, &["busy.cjs"]);
    assert_eq!(out.code, Some(0), "{}", out.stderr);
    let report = p.report(&spec);
    let probe: Vec<_> = report.functions.iter().filter(|f| f.file == "<fast-anything>").collect();
    assert_eq!(probe.len(), 1, "all of it is one function: {probe:?}");
    assert!(
        report.functions.iter().all(|f| f.name != "hrtimeBigInt"),
        "the clock the probe times itself with is the probe's too"
    );
    for f in &probe {
        assert_eq!((f.name.as_str(), f.project), ("(probe)", false), "{f:?}");
    }
    assert!(
        report
            .functions
            .iter()
            .all(|f| !f.file.contains("/rt/") && !f.file.contains("probe.cjs") && !f.file.contains("outside.cjs")),
        "no function of the runtime shows by its own name: {:?}",
        report.functions.iter().map(|f| &f.file).collect::<Vec<_>>()
    );
    let work = function(&report, "busy.cjs", "work");
    assert!(work.self_s > 0.0);
    let probe = probe[0];
    assert!(probe.self_s > 0.0 && probe.self_s < report.wall_s, "{probe:?}");
    let index = u32::try_from(report.functions.iter().position(|f| f.file == "<fast-anything>").unwrap()).unwrap();
    assert!(
        report.stacks.iter().any(|s| s.frames.last() == Some(&index)),
        "the samples that ended in the probe end at the pseudo function"
    );
    assert!(report.edges.iter().any(|e| e.callee == index), "and the graph has an edge to it");
}

#[test]
fn the_time_a_database_works_on_a_statement_is_the_calling_functions_own_and_not_the_probes() {
    let script = r#"
const { DatabaseSync } = require('node:sqlite');
const db = new DatabaseSync(':memory:');
db.exec('CREATE TABLE t (x)');
db.exec('WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c WHERE x < 4000) INSERT INTO t SELECT x FROM c');
function slowQuery() { return db.prepare('SELECT count(*) AS n FROM t a JOIN t b ON a.x < b.x').get(); }
console.log(JSON.stringify(slowQuery()));
"#;
    let p = Project::new(&[("slow-sql.cjs", script)]);
    let mut spec = p.spec(ProbeMode::Profile);
    spec.io = true;
    let out = p.run(&spec, &["slow-sql.cjs"]);
    assert_eq!(out.stdout.trim(), r#"{"n":7998000}"#, "{}", out.stderr);
    let report = p.report(&spec);
    let query = function(&report, "slow-sql.cjs", "slowQuery");
    let io = report.io.iter().find(|g| g.key.starts_with("SELECT count(*)")).expect("the query");
    assert!(io.total_s > 0.05, "the statement took a while: {}", io.total_s);
    assert!(query.self_s > io.total_s * 0.7, "its time is the function's own: {} of {}", query.self_s, io.total_s);
    let probe: f64 = report.functions.iter().filter(|f| f.file == "<fast-anything>").map(|f| f.self_s).sum();
    assert!(probe < query.self_s * 0.2, "the probe's own time is small beside it: {probe} against {}", query.self_s);
}

// ------------------------------------------------------------------ whose time a built-in is

/// V8 charges a sample taken in frameless engine code (the loop behind `includes` called from optimized code) to the
/// caller of the function that made the call. The probe gives those samples back, so the function that owns the
/// cost is the one that shows it, and the module that only called it is not.
#[test]
fn time_in_a_built_in_goes_to_the_function_that_called_it_not_to_its_caller() {
    let script = r#"
function unique(n) {
  const seen = [];
  for (let i = 0; i < n * 2; i++) {
    const v = (i * 2654435761) % (n * 16);
    if (!seen.includes(v)) seen.push(v);
  }
  return seen.length;
}
let found = 0;
for (let run = 0; run < 6; run++) found += unique(12000);
console.log(found);
"#;
    let p = Project::new(&[("dedupe.cjs", script)]);
    let spec = p.spec(ProbeMode::Profile);
    let out = p.run(&spec, &["dedupe.cjs"]);
    assert_eq!(out.code, Some(0), "{}", out.stderr);
    let report = p.report(&spec);
    let unique = function(&report, "dedupe.cjs", "unique");
    let module = report.functions.iter().find(|f| f.file == "dedupe.cjs" && f.name == "(module)");
    let outside = module.map_or(0.0, |f| f.self_s);
    assert!(
        unique.self_s > 0.05 && unique.self_s > 4.0 * outside,
        "unique took {:.3} s of its own and the module {:.3} s",
        unique.self_s,
        outside
    );
    // The spacing of the samples is the one that was measured, not the one that was asked for.
    assert!(report.interval_s > 0.0 && report.interval_s < 0.05, "{}", report.interval_s);
}

/// A profile as Node 24 writes it: the function that calls `Math.sin` was compiled into the code of the file, and
/// most of its samples were charged to the loader.
#[test]
fn time_lost_with_its_caller_goes_to_the_function_that_called_the_engine() {
    let script = r#"
const { recoverLostFrames } = require(process.argv[1]);
const frame = (functionName, url, lineNumber, columnNumber) => ({ functionName, url, lineNumber, columnNumber });
const lost = (source, samples = [3, 5, 2, 2, 2, 5, 2, 4, 4, 2, 2, 5], positionTicks = []) => {
  const nodes = [
    { id: 1, callFrame: frame("(root)", "", -1, -1), children: [2] },
    { id: 2, callFrame: frame("load", "node:internal/modules/cjs/loader", 9, 0), children: [3] },
    { id: 3, callFrame: frame("", "file:///a.js", 0, 0), children: [4, 5], positionTicks },
    { id: 4, callFrame: frame("hot", "file:///a.js", 1, 12) },
    { id: 5, callFrame: frame("total", "file:///a.js", 2, 14) },
  ];
  const self = new Map();
  for (const id of samples) self.set(id, (self.get(id) || 0) + 1);
  recoverLostFrames({ nodes, samples }, self, () => 1, () => source.split("\n"));
  return [2, 3, 4, 5].map((id) => self.get(id) || 0).join();
};
const end = "\nfor (const k of ks) { total(k); hot(k); }";
console.log(lost("\nfunction hot(n) { return Math.sin(n); }\nfunction total(n) { return n; }" + end));
console.log(lost("\nfunction hot(n) { return Math.sin(n); }\nfunction total(n) { return n ** 2; }" + end));
console.log(lost("\nfunction hot(n) { return n; }\nfunction total(n) { return n; }" + end));
// The file itself was named, without a line: what falls between two samples of the function is the function's.
const named = [3, 3, 4, 5, 3, 3, 5, 3, 4, 3];
console.log(lost("\nconst hot = (n) => Math.sin(n);\nfunction total(n) { return n; }" + end, named, [{ line: 1, ticks: 6 }]));
console.log(lost("for (;;) go();\nconst hot = (n) => Math.sin(n);\nfunction total(n) { return n; }" + end, named, [{ line: 1, ticks: 6 }]));
"#;
    let frames = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("rt/frames.cjs");
    let out = std::process::Command::new(crate::node_tests::node()).arg("-e").arg(script).arg(frames).output().unwrap();
    let said = String::from_utf8_lossy(&out.stdout).replace('\r', "");
    // With two functions that can have made the call, or none, it stays with the file.
    assert_eq!(said, "0,1,8,3\n0,7,2,3\n0,7,2,3\n0,3,5,2\n0,6,2,2\n", "{}", String::from_utf8_lossy(&out.stderr));
}

/// The same for code outside any function: its caller is the loader of Node, and it has no name to be called by.
#[test]
fn time_in_a_built_in_goes_to_the_file_that_called_it_not_to_the_loader() {
    let script = "const seen = [];\nfor (let i = 0; i < 60000; i++) if (!seen.includes(i)) seen.push(i);\n";
    for file in ["top.cjs", "top.mjs"] {
        let p = Project::new(&[(file, script)]);
        let spec = p.spec(ProbeMode::Profile);
        let out = p.run(&spec, &[file]);
        assert_eq!(out.code, Some(0), "{}", out.stderr);
        let report = p.report(&spec);
        let top = function(&report, file, "(module)");
        let sampled: f64 = report.functions.iter().map(|f| f.self_s).sum();
        assert!(top.self_s > 0.05 && top.self_s > 0.5 * sampled, "{file}: {:.3} s of {sampled:.3} s", top.self_s);
        let line = top.lines.iter().max_by(|a, b| a.1.total_cmp(&b.1)).map(|(line, _)| *line);
        // On a busy machine no sample may carry a line. A wrong one is never given.
        assert!(matches!(line, None | Some(2)), "{file}: {}", crate::node_tests::where_time_went(&report));
    }
}
