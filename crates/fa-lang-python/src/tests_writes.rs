//! What a program changes outside itself (`spec.writes`), seeded runs, the stop file, the cost of the
//! outside-call hooks and the small things around report files and variable names.

use crate::testkit::{MailServer, Probed, Project, Server, python, run_probed_in, run_probed_outside};
use fa_core::SymbolRef;
use fa_core::profile::IoKind;
use fa_core::protocol::{OutsideWrite, ProbeMode, ProbeReport, ProbeSpec};
use fa_core::traits::LanguageAdapter;
use serde_json::Value;
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Python that computes the same digest as the runtime does for plain JSON data.
const DIGEST: &str = r#"
import hashlib, json

def digest(value):
    text = json.dumps(value, sort_keys=True, separators=(",", ":"), ensure_ascii=True)
    return hashlib.sha256(text.encode("ascii")).hexdigest()[:16]

def say(**what):
    print("EXPECTED " + json.dumps(what))
"#;

fn spec_writes(project: &Project, mode: ProbeMode) -> ProbeSpec {
    let mut spec = project.spec(mode);
    spec.writes = true;
    spec
}

fn run_writes(project: &Project, script: &str, args: &[&str]) -> Probed {
    let mut all = vec![script];
    all.extend_from_slice(args);
    let run = run_probed_outside(project, &spec_writes(project, ProbeMode::Profile), &all, &[]);
    assert!(run.success, "{}\n{}", run.stdout, run.stderr);
    run
}

/// What the script said it expects (`say(...)`).
fn expected(run: &Probed) -> Value {
    let line = run.stdout.lines().find_map(|l| l.strip_prefix("EXPECTED ")).unwrap_or_else(|| panic!("{}", run.stdout));
    serde_json::from_str(line).unwrap()
}

fn listed(report: &ProbeReport) -> Vec<(IoKind, String)> {
    report.writes.iter().map(|w| (w.kind, w.key.clone())).collect()
}

fn of_kind(report: &ProbeReport, kind: IoKind) -> Vec<&OutsideWrite> {
    report.writes.iter().filter(|w| w.kind == kind).collect()
}

fn digest16(w: &OutsideWrite) -> bool {
    w.digest.len() == 16 && w.digest.bytes().all(|b| b.is_ascii_hexdigit())
}

// ------------------------------------------------------------------------------------------ sql

#[test]
fn every_statement_that_changes_data_is_listed_in_call_order_and_reads_are_not() {
    let script = format!(
        r#"{DIGEST}
import sqlite3
c = sqlite3.connect("data.db")
c.execute("create table t (a, b)")
c.execute("insert into t values (?, ?)", (1, "x"))
c.executemany("insert into t values (?, ?)", [(2, "y"), (3, "z")])
c.executescript("create table u (a); insert into u values (1);")
c.execute("update t set b = 'q' where a = 1")
c.execute("pragma user_version = 3")
c.execute("select * from t").fetchall()
c.execute("with x as (select 1) select * from x").fetchall()
c.execute("explain select 1").fetchall()
c.execute("values (1)").fetchall()
c.execute("pragma user_version").fetchall()
c.execute("delete from t where a = 3")
c.commit()
c.execute("begin")
c.execute("rollback")
c.close()
def row(*cells):
    return {{"$t": "tuple", "v": list(cells)}}

say(one=digest(row(1, "x")), two=digest(row(2, "y")), three=digest(row(3, "z")), none=digest([]))
"#
    );
    let p = Project::new(&[("w.py", &script)]);
    let run = run_writes(&p, "w.py", &[]);
    let report = run.main();
    let want = expected(&run);
    let got: Vec<(String, String)> = report.writes.iter().map(|w| (w.key.clone(), w.digest.clone())).collect();
    let d = |name: &str| want[name].as_str().unwrap().to_string();
    assert_eq!(
        got,
        vec![
            ("create table t (a, b)".to_string(), d("none")),
            ("insert into t values (?, ?)".to_string(), d("one")),
            ("insert into t values (?, ?)".to_string(), d("two")),
            ("insert into t values (?, ?)".to_string(), d("three")),
            ("create table u (a)".to_string(), d("none")),
            ("insert into u values (?)".to_string(), d("none")),
            ("update t set b = ? where a = ?".to_string(), d("none")),
            ("pragma user_version = ?".to_string(), d("none")),
            ("delete from t where a = ?".to_string(), d("none")),
        ],
        "executemany is one write per row, executescript one per statement; selects, explain, values, a pragma without = and begin/commit/rollback are not listed"
    );
    assert!(report.writes.iter().all(|w| w.kind == IoKind::Sql));
    assert_eq!(report.writes_dropped, 0);
}

#[test]
fn the_same_statement_with_other_parameters_is_another_write() {
    let script = r#"
import sqlite3
c = sqlite3.connect("data.db")
c.execute("create table t (a)")
for v in (1, 1, 2):
    c.execute("insert into t values (?)", (v,))
"#;
    let p = Project::new(&[("w.py", script)]);
    let run = run_writes(&p, "w.py", &[]);
    let inserts = of_kind(run.main(), IoKind::Sql).into_iter().skip(1).map(|w| w.digest.clone()).collect::<Vec<_>>();
    assert_eq!(inserts.len(), 3);
    assert_eq!(inserts[0], inserts[1], "the same parameters, the same digest");
    assert_ne!(inserts[0], inserts[2]);
    assert!(inserts.iter().all(|d| d.len() == 16));
}

#[test]
fn a_statement_that_fails_is_not_a_write_and_scratch_databases_are_not_listed() {
    let script = r#"
import os, sqlite3, tempfile
c = sqlite3.connect("data.db")
c.execute("create table t (a)")
try:
    c.execute("insert into missing values (1)")
except sqlite3.OperationalError:
    pass
m = sqlite3.connect(":memory:")
m.execute("create table t (a)")
m.execute("insert into t values (1)")
with tempfile.TemporaryDirectory() as d:
    f = sqlite3.connect(os.path.join(d, "x.db"))
    f.execute("create table t (a)")
    f.close()
"#;
    let p = Project::new(&[("w.py", script)]);
    let run = run_writes(&p, "w.py", &[]);
    assert_eq!(listed(run.main()), vec![(IoKind::Sql, "create table t (a)".to_string())]);
}

#[test]
fn pathlib_tracks_writes_regardless_of_import_order() {
    let script = r#"
import copy, io, os, sys, weakref
import fast_hooks, fast_outside, fast_probe

if sys.argv[1] == "early":
    import pathlib
    if sys.version_info < (3, 11):
        def custom_rename(src, dst):
            raise AssertionError("unrelated override")
        pathlib._NormalAccessor.rename = staticmethod(custom_rename)
fast_hooks.set_root(os.getcwd())
log = fast_outside.WriteLog(10)
fast_probe._install_touch_hooks(fast_outside.hooks_after_import)
fast_outside.install(write_list=log)
fast_outside.install(write_list=log)
from pathlib import Path
if sys.argv[1] == "early" and sys.version_info < (3, 11):
    assert pathlib._normal_accessor.rename is custom_rename
assert open is io.open
assert copy.deepcopy(open) is open
assert weakref.ref(open)() is open

def recorded(fn, *args, **kwargs):
    rec, token = fast_hooks.enter_recording(True)
    try:
        result = fn(*args, **kwargs)
        return result, rec.touched
    finally:
        fast_hooks.leave(token)

path = Path("check.txt")
assert recorded(path.write_text, "hello", encoding="utf-8") == (5, True)
assert recorded(path.read_text, encoding="utf-8") == ("hello", False)
assert recorded(path.unlink) == (None, True)
log.settle(final=True)
assert [(w["kind"], w["key"]) for w in log.items] == [("file-write", "check.txt")] * 2, log.items
assert log.items[0]["digest"] != log.items[1]["digest"]

class Closed:
    def __init__(self):
        self.denied = []

    def refuse(self, kind, key):
        self.denied.append((kind, key))

fast_hooks.world = Closed()
protected = Path("protected.txt")
for operation in (lambda: path.write_bytes(b"blocked"), protected.unlink):
    try:
        operation()
    except PermissionError:
        pass
    else:
        raise AssertionError("pathlib missed the write guard")
assert fast_hooks.world.denied == [("file-write", "check.txt"), ("file-write", "protected.txt")]
assert not path.exists() and protected.exists()
"#;
    let p = Project::new(&[("protected.txt", "keep")]);
    for order in ["early", "late"] {
        let out = Command::new(python())
            .args(["-S", "-c", script, order])
            .env("PYTHONPATH", &p.rt)
            .current_dir(&p.root)
            .output()
            .unwrap();
        assert!(out.status.success(), "{order}: {}", String::from_utf8_lossy(&out.stderr));
    }
}

#[test]
fn writes_are_only_collected_when_asked_for() {
    let script = "open('out.txt', 'w').write('x')\n";
    let p = Project::new(&[("w.py", script)]);
    let spec = p.spec(ProbeMode::Profile);
    let run = run_probed_outside(&p, &spec, &["w.py"], &[]);
    assert!(run.success, "{}", run.stderr);
    assert!(run.main().writes.is_empty());
    assert_eq!(run.main().writes_dropped, 0);
    for mode in [ProbeMode::Census, ProbeMode::Capture] {
        let p = Project::new(&[("w.py", script)]);
        let mut spec = spec_writes(&p, mode);
        spec.targets = vec![SymbolRef::new("w.py", "nothing", 0)];
        let run = run_probed_outside(&p, &spec, &["w.py"], &[]);
        assert!(run.success, "{}", run.stderr);
        assert_eq!(
            listed(run.main()),
            vec![(IoKind::FileWrite, "out.txt".to_string())],
            "{mode:?}: any mode lists writes"
        );
    }
}

// --------------------------------------------------------------------------------------- files

#[test]
fn files_are_listed_when_they_are_closed_with_what_they_held_then() {
    let script = format!(
        r#"{DIGEST}
import os, pathlib, shutil, tempfile
with open("out.txt", "w") as f:
    f.write("v1")
with open("out.txt", "w") as f:
    f.write("v2")
pathlib.Path("p.txt").write_text("v1")
pathlib.Path("p.bin").write_bytes(b"\x00\x01")
shutil.copy("out.txt", "copy.txt")
shutil.copyfile("out.txt", "copy2.txt")
os.rename("copy.txt", "moved.txt")
os.replace("copy2.txt", "replaced.txt")
os.remove("moved.txt")
os.makedirs("sub dir é", exist_ok=True)
with open(os.path.join("sub dir é", "n.txt"), "a") as f:
    f.write("n")
print(open("out.txt").read(), os.listdir("."), os.stat("out.txt").st_size)
with tempfile.TemporaryDirectory() as d:
    with open(os.path.join(d, "scratch.txt"), "w") as f:
        f.write("scratch")
    shutil.copy("out.txt", os.path.join(d, "c.txt"))
os.makedirs(".fast/x", exist_ok=True)
with open(".fast/x/state.json", "w") as f:
    f.write("{{}}")
say(removed=digest("removed"))
"#
    );
    let p = Project::new(&[("w.py", &script)]);
    let run = run_writes(&p, "w.py", &[]);
    let report = run.main();
    let keys: Vec<(IoKind, &str)> = report.writes.iter().map(|w| (w.kind, w.key.as_str())).collect();
    let fw = IoKind::FileWrite;
    assert_eq!(
        keys,
        vec![
            (fw, "out.txt"),
            (fw, "out.txt"),
            (fw, "p.txt"),
            (fw, "p.bin"),
            (fw, "copy.txt"),
            (fw, "copy2.txt"),
            (fw, "copy.txt"),
            (fw, "moved.txt"),
            (fw, "copy2.txt"),
            (fw, "replaced.txt"),
            (fw, "moved.txt"),
            (fw, "sub dir é/n.txt"),
        ],
        "paths relative to the project root with forward slashes; a rename is the old name going and the new one coming; reads, the temp folder and .fast/ are not listed"
    );
    let w = &report.writes;
    let removed = expected(&run)["removed"].as_str().unwrap().to_string();
    assert_ne!(w[0].digest, w[1].digest, "v1 then v2: the digest is of the content at the moment it was closed");
    for same in [4, 5, 7, 9] {
        assert_eq!(w[1].digest, w[same].digest, "the same bytes, the same digest: entry {same}");
    }
    for gone in [6, 8, 10] {
        assert_eq!(w[gone].digest, removed, "a removal says `removed`: entry {gone}");
    }
    assert!(w.iter().all(digest16));
}

#[test]
fn a_file_outside_the_project_is_listed_by_its_absolute_path() {
    let script = r#"
import os, sys
sys.stdout.reconfigure(encoding="utf-8")  # the folder name is not ASCII, and the console's code page may not be UTF-8
outside = sys.argv[1]
with open(os.path.join(outside, "abs.txt"), "w") as f:
    f.write("x")
print("ABS " + os.path.abspath(os.path.join(outside, "abs.txt")).replace("\\", "/"))
print("REAL " + os.path.realpath(os.path.join(outside, "abs.txt")).replace("\\", "/"))
"#;
    let p = Project::new(&[("w.py", script)]);
    let outside = p.dir.path().join("elsewhere");
    std::fs::create_dir_all(&outside).unwrap();
    let run = run_writes(&p, "w.py", &[outside.to_str().unwrap()]);
    let abs = run.stdout.lines().find_map(|l| l.strip_prefix("ABS ")).unwrap().trim().to_string();
    let real = run.stdout.lines().find_map(|l| l.strip_prefix("REAL ")).unwrap().trim().to_string();
    let w = of_kind(run.main(), IoKind::FileWrite);
    assert_eq!(w.len(), 1);
    assert!(w[0].key == abs || w[0].key == real, "{} is neither {abs} nor {real}", w[0].key);
    assert!(!w[0].key.contains('\\'), "forward slashes: {}", w[0].key);
}

#[test]
fn a_file_removed_by_the_program_is_listed_as_removed_and_a_big_file_by_its_size_alone() {
    let script = format!(
        r#"{DIGEST}
import os
with open("gone.txt", "w") as f:
    f.write("bye")
os.remove("gone.txt")
with open("big.bin", "wb") as f:
    f.truncate(17 * 1024 * 1024)
say(removed=digest("removed"), big=digest({{"size": 17 * 1024 * 1024}}))
"#
    );
    let p = Project::new(&[("w.py", &script)]);
    let run = run_writes(&p, "w.py", &[]);
    let want = expected(&run);
    let w: Vec<(&str, &str)> = run.main().writes.iter().map(|w| (w.key.as_str(), w.digest.as_str())).collect();
    assert_eq!(w.len(), 3, "{w:?}");
    assert_eq!(w[1], ("gone.txt", want["removed"].as_str().unwrap()));
    assert_eq!(w[2], ("big.bin", want["big"].as_str().unwrap()), "above 16 MiB only the size is hashed");
}

// ---------------------------------------------------------------------------------------- http

#[test]
fn http_requests_that_are_not_reads_are_listed_with_a_digest_of_their_body() {
    let script = format!(
        r#"{DIGEST}
import http.client, sys, urllib.request
port = int(sys.argv[1])
base = "http://127.0.0.1:%d" % port

def go(method, path, data=None):
    req = urllib.request.Request(base + path, data=data, method=method)
    with urllib.request.urlopen(req, timeout=5) as r:
        return r.read()

go("GET", "/page?x=1")
go("HEAD", "/page")
go("OPTIONS", "/page")
go("POST", "/orders/17?x=1", b"abc")
go("POST", "/orders/18", b"abc")
go("PUT", "/orders/18", b"abd")
go("DELETE", "/orders/18")
c = http.client.HTTPConnection("127.0.0.1", port, timeout=5)
c.request("PATCH", "/p", body=b"abc")
c.getresponse().read()
c.close()
"#
    );
    let p = Project::new(&[("w.py", &script)]);
    let server = Server::start();
    let run = run_writes(&p, "w.py", &[&server.port.to_string()]);
    let got: Vec<(String, String)> = run.main().writes.iter().map(|w| (w.key.clone(), w.digest.clone())).collect();
    let keys: Vec<&str> = got.iter().map(|(k, _)| k.as_str()).collect();
    assert_eq!(
        keys,
        vec![
            "POST http://127.0.0.1/orders/:id",
            "POST http://127.0.0.1/orders/:id",
            "PUT http://127.0.0.1/orders/:id",
            "DELETE http://127.0.0.1/orders/:id",
            "PATCH http://127.0.0.1/p",
        ],
        "GET, HEAD and OPTIONS are reads"
    );
    assert!(run.main().writes.iter().all(|w| w.kind == IoKind::Http));
    assert_eq!(got[0].1, got[1].1, "the same body");
    assert_ne!(got[1].1, got[2].1, "another body");
    assert_eq!(got[0].1, got[4].1, "a body is a body, whoever sent it");
    assert_eq!(server.hits(), 8, "the requests really happened");
    assert!(
        server.requests().iter().any(|r| r.starts_with("POST /orders/17?x=1") && r.ends_with("abc")),
        "{:?}",
        server.requests()
    );
}

// ----------------------------------------------------------------------------------- processes

#[test]
fn starting_a_program_is_listed_by_its_file_name_and_a_digest_of_its_arguments() {
    let script = format!(
        r#"{DIGEST}
import os, subprocess, sys
subprocess.run([sys.executable, "-c", "pass"], check=True)
subprocess.run([sys.executable, "-c", "import sys; sys.exit(0)"], check=True)
out = subprocess.check_output([sys.executable, "-c", "print(1)"])
say(name=os.path.basename(sys.executable), first=digest([sys.executable, "-c", "pass"]), second=digest([sys.executable, "-c", "import sys; sys.exit(0)"]))
"#
    );
    let p = Project::new(&[("w.py", &script)]);
    let run = run_writes(&p, "w.py", &[]);
    let want = expected(&run);
    let w = of_kind(run.main(), IoKind::Subprocess);
    assert_eq!(w.len(), 3, "{:?}", run.main().writes);
    assert!(w.iter().all(|x| x.key == want["name"].as_str().unwrap()), "the program's file name: {w:?}");
    assert_eq!(w[0].digest, want["first"].as_str().unwrap());
    assert_eq!(w[1].digest, want["second"].as_str().unwrap());
    assert_ne!(w[2].digest, w[0].digest);
    assert_eq!(run.main().writes.len(), 3, "nothing else is a write here");
}

#[test]
fn os_system_and_spawn_are_listed_too() {
    let script = r#"
import os, sys
os.system('"%s" -c "pass"' % sys.executable)
os.spawnl(os.P_WAIT, sys.executable, sys.executable, "-c", "pass")
"#;
    let p = Project::new(&[("w.py", script)]);
    let run = run_writes(&p, "w.py", &[]);
    let w = of_kind(run.main(), IoKind::Subprocess);
    assert_eq!(w.len(), 2, "{:?}", run.main().writes);
    assert!(w.iter().all(|x| digest16(x)));
}

// ------------------------------------------------------------------------------------------ mail

#[test]
fn mail_is_listed_by_server_and_its_digest_ignores_the_date_and_message_id() {
    let script = r#"
import smtplib, sys
from email.message import EmailMessage
port = int(sys.argv[1])

def message(body, stamp):
    m = EmailMessage()
    m["From"] = "a@example.com"
    m["To"] = "b@example.com"
    m["Subject"] = "hello"
    m["Date"] = "Mon, 01 Jan 2024 00:00:0%d +0000" % stamp
    m["Message-ID"] = "<%d@example.com>" % stamp
    m.set_content(body)
    return m

with smtplib.SMTP("127.0.0.1", port, timeout=5) as s:
    s.send_message(message("same body", 1))
    s.send_message(message("same body", 2))
    s.send_message(message("other body", 3))
    s.sendmail("a@example.com", ["b@example.com"], "Subject: raw\r\n\r\nraw body")
"#;
    let p = Project::new(&[("w.py", script)]);
    let mail = MailServer::start();
    let run = run_writes(&p, "w.py", &[&mail.port.to_string()]);
    let w = &run.main().writes;
    let others: Vec<&OutsideWrite> = w.iter().filter(|x| x.kind == IoKind::Other).collect();
    assert_eq!(others.len(), 4, "{w:?}");
    assert!(others.iter().all(|x| x.key == "MAIL 127.0.0.1"), "{others:?}");
    assert_eq!(others[0].digest, others[1].digest, "Date and Message-ID do not count");
    assert_ne!(others[0].digest, others[2].digest);
    assert_ne!(others[2].digest, others[3].digest);
    assert_eq!(mail.messages.lock().unwrap().len(), 4, "the mail really went out");
}

// ------------------------------------------------------------------------------------- the cap

#[test]
fn writes_past_the_limit_are_counted_and_not_listed() {
    let script = r#"
import sqlite3
c = sqlite3.connect("big.db")
c.execute("create table t (a)")
for i in range(20_100):
    c.execute("insert into t values (?)", (i,))
"#;
    let p = Project::new(&[("w.py", script)]);
    let run = run_writes(&p, "w.py", &[]);
    let report = run.main();
    assert_eq!(report.writes.len(), fa_core::protocol::MAX_WRITES);
    assert_eq!(report.writes_dropped, 101, "20,101 statements, the first 20,000 listed");
    assert_eq!(report.writes[0].key, "create table t (a)");
}

// -------------------------------------------------------------------------------------- seeds

const SEEDED: &str = r#"
import random, secrets, subprocess, sys, time, uuid
print("LINE", random.random(), uuid.uuid4(), secrets.token_hex(4), sys.argv[1:], flush=True)
print("CLOCK", time.time(), flush=True)
if len(sys.argv) > 1:
    subprocess.run([sys.executable, __file__], check=True)
"#;

fn seeded_run(p: &Project, seed: Option<u64>) -> Probed {
    let mut spec = p.spec(ProbeMode::Profile);
    spec.seed = seed;
    let run = run_probed_outside(p, &spec, &["s.py", "go"], &[]);
    assert!(run.success, "{}\n{}", run.stdout, run.stderr);
    run
}

fn lines(run: &Probed) -> Vec<String> {
    run.stdout.lines().filter(|l| l.starts_with("LINE")).map(|l| l[..l.rfind(" [").unwrap()].to_string()).collect()
}

#[test]
fn a_seeded_run_repeats_its_random_numbers_uuids_and_tokens_in_the_process_and_its_child() {
    let p = Project::new(&[("s.py", SEEDED)]);
    let (a, b) = (seeded_run(&p, Some(7)), seeded_run(&p, Some(7)));
    assert_eq!(lines(&a), lines(&b), "seed 7 twice: the same, child included");
    assert_eq!(lines(&a).len(), 2, "the parent and the child both printed: {}", a.stdout);
    let c = seeded_run(&p, Some(8));
    assert_ne!(lines(&a), lines(&c), "another seed");
    assert_ne!(lines(&a)[0], lines(&c)[0]);
    assert_ne!(lines(&a)[1], lines(&c)[1]);
    assert_ne!(lines(&a)[0], lines(&a)[1], "the child has a stream of its own");
    let (x, y) = (seeded_run(&p, None), seeded_run(&p, None));
    assert_ne!(lines(&x), lines(&y), "no seed: nothing is touched");
}

#[test]
fn a_seeded_run_leaves_the_clock_alone() {
    let p = Project::new(&[("s.py", SEEDED)]);
    let run = seeded_run(&p, Some(7));
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs_f64();
    let seen: f64 = run.stdout.lines().find_map(|l| l.strip_prefix("CLOCK ")).unwrap().trim().parse().unwrap();
    assert!((now - seen).abs() < 600.0, "the program saw the real time: {seen} against {now}");
}

#[test]
fn a_seed_applies_in_every_mode() {
    let p = Project::new(&[("s.py", SEEDED)]);
    for mode in [ProbeMode::Census, ProbeMode::Capture] {
        let mut spec = p.spec(mode);
        spec.seed = Some(3);
        spec.targets = vec![SymbolRef::new("s.py", "nothing", 0)];
        let a = run_probed_outside(&p, &spec, &["s.py", "go"], &[]);
        let b = run_probed_outside(&p, &spec, &["s.py", "go"], &[]);
        assert!(a.success && b.success);
        assert_eq!(lines(&a), lines(&b), "{mode:?}");
    }
}

// --------------------------------------------------------------------------------- stop file

const SERVER: &str = r#"
import http.server, socket, subprocess, sys, threading, time

socket.getfqdn = lambda name="": name  # HTTPServer looks its own name up: half a minute on some machines

def work(n):
    return n + 1

if len(sys.argv) > 1 and sys.argv[1] == "child":
    work(1)
    print("child ready", flush=True)
    while True:
        time.sleep(0.05)

work(2)
child = subprocess.Popen([sys.executable, __file__, "child"])

class Handler(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        self.send_response(200)
        self.end_headers()

server = http.server.HTTPServer(("127.0.0.1", 0), Handler)
print("parent ready", server.server_address[1], flush=True)
server.serve_forever()
"#;

fn serve_and_stop(mode: ProbeMode, targets: bool) -> (Probed, f64, Option<i32>) {
    let p = Project::new(&[("serve.py", SERVER)]);
    let mut spec = p.spec(mode);
    if targets {
        spec.targets = vec![SymbolRef::new("serve.py", "work", 0)];
    }
    let stop = p.dir.path().join("stop me");
    spec.stop_file = Some(stop.to_string_lossy().into_owned());
    let spec_file = p.dir.path().join("spec.json");
    std::fs::write(&spec_file, serde_json::to_string(&spec).unwrap()).unwrap();
    let temp = p.private_temp();
    let mut cmd = Command::new(python());
    cmd.arg("serve.py").current_dir(&p.root).stdout(Stdio::piped()).stderr(Stdio::null());
    cmd.env("TMP", &temp).env("TEMP", &temp).env("TMPDIR", &temp);
    for (k, v) in crate::adapter().probe_env(&p.rt, &spec_file).unwrap() {
        cmd.env(k, v);
    }
    let mut child = cmd.spawn().unwrap();
    let out = child.stdout.take().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(out).lines().map_while(Result::ok) {
            if tx.send(line).is_err() {
                break;
            }
        }
    });
    let (mut parent_ready, mut child_ready) = (false, false);
    let deadline = Instant::now() + Duration::from_secs(30);
    while !(parent_ready && child_ready) {
        let left = deadline.saturating_duration_since(Instant::now());
        let line = rx.recv_timeout(left).unwrap_or_else(|_| {
            let _ = child.kill();
            panic!("the server did not start")
        });
        parent_ready |= line.starts_with("parent ready");
        child_ready |= line.starts_with("child ready");
    }
    std::fs::write(&stop, "").unwrap();
    let began = Instant::now();
    let code = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status.code();
        }
        if began.elapsed() > Duration::from_secs(10) {
            let _ = child.kill();
            panic!("the program did not stop after the stop file appeared");
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let took = began.elapsed().as_secs_f64();
    // the grandchild ends with its own stop-file check: wait until its report is written too
    let wait_until = Instant::now() + Duration::from_secs(3);
    let (reports, cases) = loop {
        let (reports, cases) = crate::testkit::read_outputs(Path::new(&spec.out_dir));
        if reports.len() >= 2 || Instant::now() > wait_until {
            break (reports, cases);
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    let run = Probed { stdout: String::new(), stderr: String::new(), success: code == Some(0), reports, cases };
    (run, took, code)
}

#[test]
fn a_stop_file_ends_a_server_and_its_child_with_both_reports_written_in_profile_mode() {
    let (run, took, code) = serve_and_stop(ProbeMode::Profile, false);
    assert_eq!(code, Some(0), "a clean exit");
    assert!(took < 3.0, "stopped within 3 seconds: {took}");
    assert_eq!(run.reports.len(), 2, "one report for the program and one for its child");
    assert!(run.reports.iter().all(|r| r.wall_s > 0.0));
}

#[test]
fn a_stop_file_ends_a_server_and_its_child_with_reports_and_cases_in_capture_mode() {
    let (run, took, code) = serve_and_stop(ProbeMode::Capture, true);
    assert_eq!(code, Some(0));
    assert!(took < 3.0, "{took}");
    assert_eq!(run.reports.len(), 2);
    let args: Vec<i64> = run.cases.iter().filter_map(|c| c.args.first().and_then(Value::as_i64)).collect();
    assert!(args.contains(&1) && args.contains(&2), "the call of each process was written: {args:?}");
}

// --------------------------------------------------------------------------------- the cost

// The sampler can only look when the main thread hands over the interpreter lock. With the default
// switch interval that is nearly always inside the real sqlite call, so on a fast machine the
// probe's own bookkeeping may never be sampled. A short interval lets the sampler in anywhere,
// which is what the last part of the test below needs to be about the name and not about luck.
const HOOKED: &str = r#"
import sqlite3, sys, time

sys.setswitchinterval(1e-6)

def hot():
    c = sqlite3.connect(":memory:")
    c.execute("create table t (a)")
    t0 = time.perf_counter()
    for i in range(20_000):
        c.execute("select a from t")
    return time.perf_counter() - t0

print("SECONDS", hot())
"#;

fn seconds_of(out: &str) -> f64 {
    out.lines().find_map(|l| l.strip_prefix("SECONDS ")).unwrap().trim().parse().unwrap()
}

#[test]
fn outside_call_hooks_cost_a_few_microseconds_per_call_and_the_probes_own_time_is_named() {
    let p = Project::new(&[("h.py", HOOKED)]);
    let plain = (0..3)
        .map(|_| {
            let out = Command::new(python()).arg("h.py").current_dir(&p.root).output().unwrap();
            seconds_of(&String::from_utf8_lossy(&out.stdout))
        })
        .fold(f64::MAX, f64::min);
    let mut spec = p.spec(ProbeMode::Profile);
    spec.io = true;
    spec.interval_s = 0.0005;
    let mut probed = f64::MAX;
    let mut last = None;
    // Whether a sample lands in the probe's own code is still a matter of timing, so the name is
    // looked for in every run and has to turn up in one of them.
    let mut named = None;
    for _ in 0..3 {
        let run = run_probed_in(&python(), &p, &spec, &["h.py"], &[]);
        assert!(run.success, "{}", run.stderr);
        probed = probed.min(seconds_of(&run.stdout));
        if let Some(probe) = run.main().functions.iter().find(|f| f.name == "(probe)") {
            named = Some(probe.clone());
        }
        last = Some(run);
    }
    let per_call_us = (probed - plain) / 20_000.0 * 1e6;
    assert!(
        per_call_us < 40.0,
        "{per_call_us:.1} µs of overhead per hooked call (plain {plain:.3} s, probed {probed:.3} s)"
    );
    eprintln!("hook overhead: {per_call_us:.1} us per call");
    let run = last.unwrap();
    let report = run.main();
    let group = report
        .io
        .iter()
        .find(|g| g.kind == IoKind::Sql && g.key == "select a from t")
        .unwrap_or_else(|| panic!("{:?}", report.io));
    assert_eq!(group.count, 20_000, "the counts are exact");
    assert_eq!(group.site_name.as_deref(), Some("hot"), "and the site is the project function");
    assert_eq!(group.site_file.as_deref(), Some("h.py"));
    assert!(group.site_line.is_some());
    let probe = named.unwrap_or_else(|| {
        panic!(
            "no (probe) in three runs; the last had {:?}",
            report.functions.iter().map(|f| &f.name).collect::<Vec<_>>()
        )
    });
    assert_eq!(probe.file, "<fast-anything>");
    assert!(!probe.project);
    assert!(probe.self_s > 0.0, "the probe's own time is a share of the run: {probe:?}");
}

// -------------------------------------------------------------------------- the small things

#[test]
fn a_program_that_replaces_itself_leaves_both_reports_and_both_case_files() {
    let first = r#"
import os, sys, time

def before_exec(n):
    time.sleep(0.02)
    return n + 1

before_exec(1)
sys.stdout.flush()
os.execv(sys.executable, [sys.executable, "second.py"])  # (a relative name: Windows does not quote spaces for exec)
"#;
    let second = "import time\n\ndef after_exec(n):\n    time.sleep(0.02)\n    return n * 2\n\nafter_exec(4)\n";
    let p = Project::new(&[("first.py", first), ("second.py", second)]);
    let mut spec = spec_writes(&p, ProbeMode::Capture);
    spec.targets = vec![SymbolRef::new("first.py", "before_exec", 0), SymbolRef::new("second.py", "after_exec", 0)];
    let run = run_probed_outside(&p, &spec, &["first.py"], &[]);
    assert!(run.success, "{}\n{}", run.stdout, run.stderr);
    let names: Vec<String> = std::fs::read_dir(&spec.out_dir)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| !n.ends_with(".tmp"))
        .collect();
    let probes: Vec<&String> = names.iter().filter(|n| n.starts_with("probe-")).collect();
    let cases: Vec<&String> = names.iter().filter(|n| n.starts_with("cases-")).collect();
    assert_eq!(probes.len(), 2, "{names:?}");
    assert_eq!(cases.len(), 2, "{names:?}");
    if cfg!(unix) {
        let stem = |n: &str| n.trim_start_matches("probe-").trim_end_matches(".json").to_string();
        let mut ids: Vec<String> = probes.iter().map(|n| stem(n)).collect();
        ids.sort();
        let pid = ids[0].clone();
        assert_eq!(
            ids,
            vec![pid.clone(), format!("{pid}-1")],
            "one process, two reports: probe-<pid>.json and probe-<pid>-1.json"
        );
    }
    let ran = |script: &str| run.reports.iter().find(|r| r.argv.last().is_some_and(|a| a.ends_with(script)));
    let before = ran("first.py").expect("the report of the program before it replaced itself was kept");
    assert!(ran("second.py").is_some(), "and the report of what it became");
    assert!(
        before.writes.iter().any(|w| w.kind == IoKind::Subprocess),
        "the exec itself is listed in the first report: {:?}",
        before.writes
    );
    let args: Vec<i64> = run.cases.iter().filter_map(|c| c.args.first().and_then(Value::as_i64)).collect();
    assert!(args.contains(&1) && args.contains(&4), "cases of both images: {args:?}");
}

#[test]
fn every_environment_variable_the_adapter_reads_or_sets_starts_with_fast_or_is_the_interpreters_own() {
    // the runtime files: every constant name given to environ / getenv
    let p = Project::new(&[]);
    let script = r#"
import ast, os, sys
found = set()
for name in sorted(os.listdir(sys.argv[1])):
    if not name.endswith(".py"):
        continue
    with open(os.path.join(sys.argv[1], name), encoding="utf-8") as fh:
        tree = ast.parse(fh.read())
    for node in ast.walk(tree):
        if isinstance(node, ast.Call) and isinstance(node.func, ast.Attribute) and node.args:
            owner = ast.unparse(node.func.value)
            if node.func.attr in ("get", "pop", "setdefault", "getenv", "putenv", "unsetenv", "__getitem__") and owner in ("os.environ", "environ", "os", "env"):
                arg = node.args[0]
                if isinstance(arg, ast.Constant) and isinstance(arg.value, str):
                    found.add(arg.value)
        if isinstance(node, ast.Subscript) and ast.unparse(node.value) in ("os.environ", "environ"):
            if isinstance(node.slice, ast.Constant) and isinstance(node.slice.value, str):
                found.add(node.slice.value)
print("\n".join(sorted(found)))
"#;
    let out = Command::new(python()).args(["-I", "-c", script]).arg(&p.rt).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let names: Vec<String> = String::from_utf8_lossy(&out.stdout).lines().map(str::to_string).collect();
    assert!(names.len() >= 3, "the scan found the variables: {names:?}");
    let ok = |n: &str| ["FAST_PROBE_", "FAST_HARNESS_", "FAST_ANYTHING_"].iter().any(|p| n.starts_with(p));
    // the three places every operating system keeps the name of its temp folder, read the way `tempfile` reads them
    let standard = ["TMPDIR", "TEMP", "TMP"];
    let bad: Vec<&String> = names.iter().filter(|n| !ok(n) && !standard.contains(&n.as_str())).collect();
    assert!(bad.is_empty(), "variables that do not start with FAST_PROBE_, FAST_HARNESS_ or FAST_ANYTHING_: {bad:?}");
    // what the Rust side sets for the interpreter
    let spec_file = p.dir.path().join("spec.json");
    let mut set: Vec<String> =
        crate::adapter().probe_env(&p.rt, &spec_file).unwrap().into_iter().map(|(k, _)| k).collect();
    let launch = crate::adapter().harness(&p.rt, &p.root, &p.detection(&["."])).unwrap();
    set.extend(launch.env.into_iter().map(|(k, _)| k));
    // the interpreter's own settings and pytest's way of loading a plugin: names those tools define
    let interpreter = ["PYTHONPATH", "PYTHONUNBUFFERED", "PYTHONDONTWRITEBYTECODE", "PYTHONHASHSEED", "PYTEST_ADDOPTS"];
    for name in &set {
        assert!(ok(name) || interpreter.contains(&name.as_str()), "{name}");
    }
}
