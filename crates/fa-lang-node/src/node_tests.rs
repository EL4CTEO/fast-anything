//! Tests that run the real `node` on real temporary projects: the probe in its three modes, the wire
//! format, and the harness. Each test writes its own project, installs the runtime the way the
//! engine does, and reads back what the probe wrote or what the harness answered.

use crate::{adapter, runtime};
use fa_core::capture::{Case, CaseOrigin};
use fa_core::graph::SymbolRef;
use fa_core::protocol::{CaseInput, HarnessReply, HarnessRequest, ProbeMode, ProbeReport, ProbeSpec, ReplayMode};
use fa_core::traits::{Detection, LanguageAdapter};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::time::Duration;

// ------------------------------------------------------------------ helpers

pub(crate) fn node() -> PathBuf {
    runtime::find_node().expect("these tests need node on PATH")
}

/// A project on disk with the runtime installed, like the engine sets one up.
pub(crate) struct Project {
    pub(crate) _dir: tempfile::TempDir,
    pub(crate) root: PathBuf,
    pub(crate) rt: PathBuf,
}

impl Project {
    pub(crate) fn new(files: &[(&str, &str)]) -> Project {
        Project::in_folder("proj", "rt", files)
    }

    /// `folder` is the project's folder name and `rt_name` the runtime's: both may hold spaces and non-ASCII text.
    pub(crate) fn in_folder(folder: &str, rt_name: &str, files: &[(&str, &str)]) -> Project {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join(folder);
        std::fs::create_dir_all(&root).unwrap();
        for (path, text) in files {
            let full = root.join(path);
            std::fs::create_dir_all(full.parent().unwrap()).unwrap();
            std::fs::write(full, text).unwrap();
        }
        let rt = root.join(".fast").join(rt_name);
        adapter().install_runtime(&rt).unwrap();
        Project { _dir: dir, root, rt }
    }

    pub(crate) fn spec(&self, mode: ProbeMode) -> ProbeSpec {
        let out =
            self.root.join(".fast").join("runs").join(format!("run-{}", std::process::id())).join(format!("{mode:?}"));
        std::fs::create_dir_all(&out).unwrap();
        ProbeSpec {
            mode,
            root: runtime::node_path(&self.root),
            out_dir: runtime::node_path(&out),
            exclude: vec!["dist/**".into(), "**/*.d.ts".into()],
            ..ProbeSpec::default()
        }
    }

    pub(crate) fn target(&self, file: &str, name: &str) -> SymbolRef {
        SymbolRef::new(file, name, 0)
    }

    /// Runs `node args...` in the project with the probe loaded; returns what it printed.
    pub(crate) fn run(&self, spec: &ProbeSpec, args: &[&str]) -> Output {
        self.run_with(spec, args, &[])
    }

    pub(crate) fn run_with(&self, spec: &ProbeSpec, args: &[&str], extra_env: &[(&str, &str)]) -> Output {
        let out = self.command(spec, args, extra_env).output().expect("node runs");
        Output {
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
            code: out.status.code(),
        }
    }

    /// The command that runs `node args...` in the project with the probe loaded, not started yet.
    pub(crate) fn command(&self, spec: &ProbeSpec, args: &[&str], extra_env: &[(&str, &str)]) -> Command {
        let spec_file = self.root.join(".fast").join(format!("spec-{:?}.json", spec.mode));
        std::fs::write(&spec_file, serde_json::to_string(spec).unwrap()).unwrap();
        let env = adapter().probe_env(&self.rt, &spec_file).unwrap();
        let mut cmd = Command::new(node());
        cmd.args(args).current_dir(&self.root).stdin(Stdio::null());
        for (k, v) in env {
            let v = match (k.as_str(), extra_env.iter().find(|(n, _)| *n == "NODE_OPTIONS")) {
                ("NODE_OPTIONS", Some((_, user))) => runtime::merge_node_options(Some(user), &self.rt),
                _ => v,
            };
            cmd.env(k, v);
        }
        for (k, v) in extra_env.iter().filter(|(n, _)| *n != "NODE_OPTIONS") {
            cmd.env(k, v);
        }
        cmd
    }

    pub(crate) fn reports(&self, spec: &ProbeSpec) -> Vec<ProbeReport> {
        let mut out = Vec::new();
        for entry in std::fs::read_dir(&spec.out_dir).unwrap().flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with("probe-") && name.ends_with(".json") {
                let text = std::fs::read_to_string(entry.path()).unwrap();
                out.push(serde_json::from_str(&text).unwrap_or_else(|e| panic!("{name}: {e}\n{text}")));
            }
        }
        out
    }

    /// The report of the first process (the one that ran `args[0]`).
    pub(crate) fn report(&self, spec: &ProbeSpec) -> ProbeReport {
        let mut all = self.reports(spec);
        assert!(!all.is_empty(), "the probe wrote no report in {}", spec.out_dir);
        all.sort_by_key(|r| r.pid);
        all.remove(0)
    }

    pub(crate) fn cases(&self, spec: &ProbeSpec) -> Vec<Case> {
        let mut out = Vec::new();
        for entry in std::fs::read_dir(&spec.out_dir).unwrap().flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with("cases-") && name.ends_with(".jsonl") {
                for line in std::fs::read_to_string(entry.path()).unwrap().lines().filter(|l| !l.trim().is_empty()) {
                    out.push(serde_json::from_str(line).unwrap_or_else(|e| panic!("{name}: {e}\n{line}")));
                }
            }
        }
        out
    }

    pub(crate) fn harness(&self) -> Harness {
        self.harness_with_env(&[])
    }

    pub(crate) fn harness_with_env(&self, env: &[(&str, &str)]) -> Harness {
        let detection = Detection { runtime: runtime::node_path(&node()), ..Detection::default() };
        let launch = adapter().harness(&self.rt, &self.root, &detection).unwrap();
        let mut child = Command::new(&launch.program)
            .args(&launch.args)
            .envs(env.iter().copied())
            .current_dir(&launch.cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("the harness starts");
        let stdout = child.stdout.take().unwrap();
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        let stderr = child.stderr.take().unwrap();
        let (etx, erx) = channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                let _ = etx.send(line);
            }
        });
        Harness { child, lines: rx, stderr: erx }
    }
}

pub(crate) struct Output {
    pub(crate) stdout: String,
    pub(crate) stderr: String,
    pub(crate) code: Option<i32>,
}

pub(crate) struct Harness {
    pub(crate) child: Child,
    pub(crate) lines: Receiver<String>,
    pub(crate) stderr: Receiver<String>,
}

impl Harness {
    pub(crate) fn ask(&mut self, request: &HarnessRequest) -> HarnessReply {
        let line = serde_json::to_string(request).unwrap();
        let stdin = self.child.stdin.as_mut().unwrap();
        writeln!(stdin, "{line}").unwrap();
        stdin.flush().unwrap();
        let reply = self.lines.recv_timeout(Duration::from_secs(60)).expect("the harness answers");
        serde_json::from_str(&reply).unwrap_or_else(|e| panic!("not a protocol line ({e}): {reply}"))
    }

    pub(crate) fn hello(&mut self) -> HarnessReply {
        self.hello_with(None)
    }

    pub(crate) fn hello_with(&mut self, pin: Option<fa_core::protocol::Pin>) -> HarnessReply {
        self.ask(&HarnessRequest::Hello { version: fa_core::protocol::PROTOCOL_VERSION, pin })
    }

    pub(crate) fn load(&mut self, file: &str, name: &str) -> u32 {
        let reply = self.ask(&HarnessRequest::Load { target: SymbolRef::new(file, name, 0) });
        assert!(reply.ok, "load {file}::{name}: {:?}", reply.error);
        reply.handle.expect("a handle")
    }

    pub(crate) fn call(&mut self, handle: u32, case: CaseInput) -> HarnessReply {
        self.call_with(handle, case, ReplayMode::Pure, 20.0)
    }

    pub(crate) fn call_with(&mut self, handle: u32, case: CaseInput, mode: ReplayMode, timeout_s: f64) -> HarnessReply {
        self.ask(&HarnessRequest::Call { handle, case, mode, timeout_s })
    }

    pub(crate) fn stderr_text(&self) -> String {
        let mut text = String::new();
        while let Ok(line) = self.stderr.recv_timeout(Duration::from_millis(300)) {
            text.push_str(&line);
            text.push('\n');
        }
        text
    }

    pub(crate) fn bye(mut self) {
        let reply = self.ask(&HarnessRequest::Bye);
        assert!(reply.ok);
        let _ = self.child.wait();
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        let _ = self.child.kill();
    }
}

/// The field `key` of a recorded result: a plain JSON object, or a `dict` (an object whose keys are not in sorted order).
pub(crate) fn field(value: &Value, key: &str) -> Value {
    if fa_core::wire::tag(value) == Some("dict") {
        let pairs = value["v"].as_array().expect("pairs");
        return pairs.iter().find(|p| p[0] == key).map(|p| p[1].clone()).unwrap_or(Value::Null);
    }
    value[key].clone()
}

pub(crate) fn now_ms() -> u64 {
    u64::try_from(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis()).unwrap()
}

pub(crate) fn input(args: Vec<Value>) -> CaseInput {
    CaseInput { args, ..CaseInput::default() }
}

pub(crate) fn function<'a>(report: &'a ProbeReport, file: &str, name: &str) -> &'a fa_core::protocol::ProbeFunction {
    report.functions.iter().find(|f| f.file == file && f.name == name).unwrap_or_else(|| {
        panic!(
            "no function {file}::{name} among {:?}",
            report.functions.iter().map(|f| format!("{}::{}", f.file, f.name)).collect::<Vec<_>>()
        )
    })
}

// ------------------------------------------------------------------ the wire format

const WIRE_VALUES: &str = r#"
"use strict";
class Cart { constructor() { this.items = [1, 2]; this.total = 3; } sum() { return this.items.length; } }
const shared = { a: 1 };
const cyclic = { name: "c" }; cyclic.self = cyclic;
const values = {
  nan: () => NaN,
  infinity: () => Infinity,
  neg_infinity: () => -Infinity,
  neg_zero: () => -0,
  zero: () => 0,
  float: () => 1.5,
  safe_int: () => 9007199254740991,
  bigint: () => 2n ** 70n,
  small_bigint: () => 5n,
  string: () => "héllo 日本",
  surrogate_pair: () => "👍",
  null: () => null,
  bool: () => true,
  undefined: () => undefined,
  array_with_undefined: () => [undefined, 1, null],
  buffer: () => Buffer.from("héllo"),
  uint8array: () => new Uint8Array([1, 2, 3]),
  float64array: () => new Float64Array([1.5, NaN, -0]),
  int32array: () => new Int32Array([1, -2, 3]),
  bigint64array: () => new BigInt64Array([1n, -1n]),
  uint8clamped: () => new Uint8ClampedArray([1, 255]),
  set: () => new Set([1, "a", [2]]),
  map: () => new Map([[1, { x: 2 }], ["k", new Set()]]),
  date: () => new Date(Date.UTC(2020, 0, 2, 3, 4, 5, 678)),
  invalid_date: () => new Date(NaN),
  dollar_t_key: () => ({ "$$t": 6, "$t": 5, ok: 1 }),
  sorted_keys: () => ({ a: 1, b: 2, "\u00e9": 3 }),
  dict_unsorted: () => ({ b: 1, a: [2, { z: 1, y: 2 }] }),
  dict_numeric_keys: () => ({ 10: "ten", 2: "two" }),
  dict_dollar_keys: () => ({ "$t": 1, "$$t": 2, a: 3 }),
  dict_wide_keys: () => ({ a: 1, "\u{1f600}": 2 }),
  dict_empty: () => ({}),
  dict_shared: () => { const inner = { y: 1, x: 2 }; return [inner, inner]; },
  instance: () => new Cart(),
  shared: () => [shared, shared, { inner: shared }],
  cyclic: () => cyclic,
  error: () => new RangeError("boom"),
  regexp: () => /a+b/gi,
  nested: () => ({ list: [1, { deep: [new Set([1])] }], when: new Date(0) }),
};
module.exports = { values, Cart };
"#;

const WIRE_ENCODE: &str = r#"
const wire = require(process.argv[2]);
const { values } = require("./values.cjs");
const out = {};
for (const [name, make] of Object.entries(values)) out[name] = wire.encode(make());
// a few values that are not data
out.function = wire.encode(() => 1);
out.promise = wire.encode(Promise.resolve(1));
out.lone_surrogate = wire.encode("a\ud800b");
process.stdout.write(JSON.stringify(out));
"#;

const WIRE_DECODE: &str = r#"
const wire = require(process.argv[2]);
const { values, Cart } = require("./values.cjs");
const util = require("node:util");
const wires = JSON.parse(require("node:fs").readFileSync(0, "utf8"));
const results = {};
for (const [name, make] of Object.entries(values)) {
  const back = wire.decode(wires[name], (n) => (n === "Cart" ? Cart : undefined));
  const want = make();
  let ok = util.isDeepStrictEqual(back, want);
  if (name.startsWith("dict_") || name === "sorted_keys") ok = ok && Object.keys(back).join("|") === Object.keys(want).join("|");
  if (name === "dict_unsorted") ok = ok && Object.keys(back.a[1]).join("") === "zy";
  if (name === "dict_shared") ok = ok && back[0] === back[1] && Object.keys(back[0]).join("") === "yx";
  if (name === "cyclic") ok = back.self === back && back.name === "c";
  if (name === "shared") ok = back[0] === back[1] && back[2].inner === back[0] && back[0].a === 1;
  if (name === "instance") ok = back instanceof Cart && back.sum() === 2;
  if (name === "invalid_date") ok = Number.isNaN(back.getTime());
  if (name === "neg_zero") ok = Object.is(back, -0);
  if (name === "nan") ok = Number.isNaN(back);
  if (name === "error") ok = back instanceof RangeError && back.message === "boom";
  if (name === "buffer") ok = Buffer.isBuffer(back) && back.equals(want);
  if (name === "uint8array") ok = !Buffer.isBuffer(back) && back instanceof Uint8Array && back.length === 3;
  if (name === "float64array") ok = back instanceof Float64Array && Number.isNaN(back[1]) && Object.is(back[2], -0);
  results[name] = ok;
}
for (const name of ["function", "promise", "lone_surrogate"]) {
  let threw = false;
  try { wire.decode(wires[name]); } catch { threw = true; }
  results[name] = threw;
}
process.stdout.write(JSON.stringify(results));
"#;

pub(crate) fn rt_wire(project: &Project) -> String {
    runtime::node_path(&project.rt.join("wire.cjs"))
}

pub(crate) fn run_node_script(project: &Project, script: &str, args: &[&str], stdin: Option<&str>) -> String {
    let path = project.root.join(format!("script-{}.cjs", fa_core::short_hash(script)));
    std::fs::write(&path, script).unwrap();
    let mut cmd = Command::new(node());
    cmd.arg(&path).args(args).current_dir(&project.root).stdin(if stdin.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    });
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn().unwrap();
    if let Some(text) = stdin {
        child.stdin.take().unwrap().write_all(text.as_bytes()).unwrap();
    }
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "script failed: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[test]
fn every_row_of_the_wire_table_is_written_as_the_table_says() {
    let p = Project::new(&[("values.cjs", WIRE_VALUES)]);
    let text = run_node_script(&p, WIRE_ENCODE, &[&rt_wire(&p)], None);
    let w: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(w["nan"], json!({"$t": "float", "v": "NaN"}));
    assert_eq!(w["infinity"], json!({"$t": "float", "v": "Infinity"}));
    assert_eq!(w["neg_infinity"], json!({"$t": "float", "v": "-Infinity"}));
    assert_eq!(w["neg_zero"], json!({"$t": "float", "v": "-0.0"}));
    assert_eq!((&w["zero"], &w["float"], &w["safe_int"]), (&json!(0), &json!(1.5), &json!(9007199254740991u64)));
    assert_eq!(w["bigint"], json!({"$t": "int", "v": "1180591620717411303424"}));
    assert_eq!(w["small_bigint"], json!({"$t": "int", "v": "5"}), "a BigInt stays an int, however small");
    assert_eq!(
        (&w["null"], &w["bool"], &w["string"]),
        (&Value::Null, &json!(true), &json!("h\u{e9}llo \u{65e5}\u{672c}"))
    );
    assert_eq!(w["surrogate_pair"], json!("\u{1f44d}"));
    assert_eq!(w["undefined"], json!({"$t": "undefined"}));
    assert_eq!(w["array_with_undefined"], json!([{"$t": "undefined"}, 1, null]));
    assert_eq!(w["buffer"]["$t"], "bytes");
    assert_eq!(w["buffer"]["b64"], "aMOpbGxv");
    assert_eq!(w["uint8array"], json!({"$t": "bytes", "b64": "AQID"}));
    assert_eq!(w["float64array"]["$t"], "ndarray");
    assert_eq!((&w["float64array"]["dtype"], &w["float64array"]["shape"]), (&json!("float64"), &json!([3])));
    assert_eq!(w["int32array"]["dtype"], "int32");
    assert_eq!(w["bigint64array"]["dtype"], "int64");
    assert_eq!(w["uint8clamped"]["dtype"], "uint8c");
    assert_eq!(w["set"], json!({"$t": "set", "v": [1, "a", [2]]}), "a Set keeps insertion order");
    assert_eq!(w["map"], json!({"$t": "map", "v": [[1, {"x": 2}], ["k", {"$t": "set", "v": []}]]}));
    assert_eq!(w["date"], json!({"$t": "datetime", "v": "2020-01-02T03:04:05.678Z"}));
    assert_eq!(w["dollar_t_key"], json!({"$$t": 5, "$$$t": 6, "ok": 1}), "a $t key is escaped");
    // an object whose keys are in sorted order stays a plain JSON object; any other order is a dict
    assert_eq!(w["sorted_keys"], json!({"a": 1, "b": 2, "\u{e9}": 3}));
    assert_eq!(w["dict_empty"], json!({}));
    assert_eq!(
        w["dict_unsorted"],
        json!({"$t": "dict", "v": [["b", 1], ["a", [2, {"$t": "dict", "v": [["z", 1], ["y", 2]]}]]]})
    );
    assert_eq!(
        w["dict_numeric_keys"],
        json!({"$t": "dict", "v": [["2", "two"], ["10", "ten"]]}),
        "in the order JS iterates"
    );
    assert_eq!(
        w["dict_dollar_keys"],
        json!({"$t": "dict", "v": [["$t", 1], ["$$t", 2], ["a", 3]]}),
        "inside the pairs the key is written as it is"
    );
    assert_eq!(
        w["dict_wide_keys"],
        json!({"$t": "dict", "v": [["a", 1], ["\u{1f600}", 2]]}),
        "a character from U+D800 up is never trusted to sort the same way: it is a dict"
    );
    assert_eq!(
        w["dict_shared"],
        json!([{"$t": "shared", "id": 1, "v": {"$t": "dict", "v": [["y", 1], ["x", 2]]}}, {"$t": "ref", "id": 1}])
    );
    assert_eq!(w["instance"], json!({"$t": "object", "class": "Cart", "fields": {"items": [1, 2], "total": 3}}));
    // the same dialect as the Python adapter: the first mention is "shared" (it carries the value), later ones are "ref"
    assert_eq!(w["shared"][0], json!({"$t": "shared", "id": 1, "v": {"a": 1}}), "ids count from 1");
    assert_eq!(w["shared"][1], json!({"$t": "ref", "id": 1}));
    assert_eq!(w["cyclic"], json!({"$t": "shared", "id": 1, "v": {"name": "c", "self": {"$t": "ref", "id": 1}}}));
    assert_eq!(w["error"]["class"], "RangeError");
    assert_eq!(w["regexp"]["fields"]["source"], "a+b");
    for opaque in ["function", "promise", "lone_surrogate"] {
        assert_eq!(fa_core::wire::tag(&w[opaque]), Some("opaque"), "{opaque}: {}", w[opaque]);
        assert!(fa_core::wire::contains_opaque(&w[opaque]));
    }
    // the crate's own reader agrees on the tags it knows
    assert_eq!(fa_core::wire::type_name(&w["instance"]), "Cart");
    assert_eq!(fa_core::wire::preview(&w["nan"], 20), "NaN");
}

#[test]
fn every_row_of_the_wire_table_comes_back_after_a_trip_through_rust() {
    let p = Project::new(&[("values.cjs", WIRE_VALUES)]);
    let text = run_node_script(&p, WIRE_ENCODE, &[&rt_wire(&p)], None);
    // Rust's JSON value may reorder keys (it keeps them sorted): references must not depend on order
    let through_rust: Value = serde_json::from_str(&text).unwrap();
    let again = serde_json::to_string(&through_rust).unwrap();
    let out = run_node_script(&p, WIRE_DECODE, &[&rt_wire(&p)], Some(&again));
    let results: serde_json::Map<String, Value> = serde_json::from_str(&out).unwrap();
    let failed: Vec<&String> = results.iter().filter(|(_, v)| v != &&json!(true)).map(|(k, _)| k).collect();
    assert!(failed.is_empty(), "these did not survive: {failed:?}");
    assert!(results.len() > 30);
}

#[test]
fn a_dict_is_rebuilt_in_the_order_of_its_pairs_and_the_dollar_rule_holds_for_keys_and_fields() {
    let p = Project::new(&[]);
    let script = r#"
const wire = require(process.argv[2]);
class Box { constructor() { this["$t"] = 1; this.b = 2; } }
const d = wire.decode({ "$t": "dict", v: [["b", 1], ["a", 2], ["$t", 3], ["__proto__", 4]] });
const again = wire.decode(JSON.parse(JSON.stringify(wire.encode(d))));
const box = wire.encode(new Box());
const backBox = wire.decode(box, (n) => (n === "Box" ? Box : undefined));
const shared = { z: 1, y: 2 };
const twice = wire.encode({ first: shared, second: shared });
const text = JSON.stringify(wire.encode({ b: 1, a: 2 }));
process.stdout.write(JSON.stringify({
  order: Object.keys(d), plainProto: Object.getPrototypeOf(d) === Object.prototype, protoValue: Object.getOwnPropertyDescriptor(d, "__proto__").value,
  againOrder: Object.keys(again), boxFields: Object.keys(box.fields), boxBack: [backBox instanceof Box, backBox["$t"], backBox.b],
  escaped: Object.keys(wire.decode({ "$$t": 5, "$$$t": 6 })), twiceFirst: twice.first["$t"], twiceSecondRef: twice.second, text,
  mapKeysStay: wire.encode(new Map([["b", 1], ["a", 2]]))["$t"], sortedStaysPlain: wire.encode({ a: 1, b: 2 })["$t"] === undefined,
  emptyIsPlain: JSON.stringify(wire.encode({})), arrayOfDicts: JSON.stringify(wire.encode([{ b: 1, a: 1 }, { a: 1 }])),
}));
"#;
    let out: Value = serde_json::from_str(&run_node_script(&p, script, &[&rt_wire(&p)], None)).unwrap();
    assert_eq!(out["order"], json!(["b", "a", "$t", "__proto__"]), "the order of the pairs, whatever the keys are");
    assert_eq!(
        (&out["plainProto"], &out["protoValue"]),
        (&json!(true), &json!(4)),
        "a key named __proto__ is data, not a prototype"
    );
    assert_eq!(out["againOrder"], out["order"], "written and read again, the order stays");
    assert_eq!(out["boxFields"], json!(["$$t", "b"]), "a field named $t is written $$t");
    assert_eq!(out["boxBack"], json!([true, 1, 2]), "and read back as $t");
    assert_eq!(out["escaped"], json!(["$t", "$$t"]), "one $ is taken off a key that is $ ... $t");
    assert_eq!(out["twiceFirst"], "shared");
    assert_eq!(out["twiceSecondRef"], json!({"$t": "ref", "id": 1}), "ids count from 1");
    assert_eq!(out["text"], r#"{"$t":"dict","v":[["b",1],["a",2]]}"#);
    assert_eq!(out["mapKeysStay"], "map");
    assert_eq!(out["sortedStaysPlain"], true);
    assert_eq!(out["emptyIsPlain"], "{}");
    assert_eq!(out["arrayOfDicts"], r#"[{"$t":"dict","v":[["b",1],["a",1]]},{"a":1}]"#);
}

#[test]
fn values_too_big_or_too_deep_are_refused_not_written() {
    let p = Project::new(&[]);
    let script = r#"
const wire = require(process.argv[2]);
const r = {};
const attempt = (name, fn) => { try { fn(); r[name] = "written"; } catch (e) { r[name] = e.wireLimit ? "limit" : "other:" + e.message; } };
attempt("deep", () => { let v = []; for (let i = 0; i < 500; i++) v = [v]; wire.encode(v); });
attempt("many", () => wire.encode(new Array(1000).fill(0).map((_, i) => ({ i })), { maxItems: 100 }));
attempt("bytes", () => wire.encode("x".repeat(5000), { maxBytes: 1000 }));
attempt("fine", () => wire.encode({ a: [1, 2, 3] }, { maxItems: 100 }));
process.stdout.write(JSON.stringify(r));
"#;
    let out: Value = serde_json::from_str(&run_node_script(&p, script, &[&rt_wire(&p)], None)).unwrap();
    assert_eq!(out, json!({"deep": "limit", "many": "limit", "bytes": "limit", "fine": "written"}));
}

// ------------------------------------------------------------------ profile mode

const CJS_APP: &str = r#"
class Cart {
  constructor() { this.items = []; }
  add(x) { this.items.push(x); }
  total() { let t = 0; for (const i of this.items) t += Math.sqrt(i) * 3; return t; }
}
function hot(n) { let s = 0; for (let i = 0; i < n; i++) s += Math.sin(i) * Math.cos(i); return s; }
const c = new Cart();
for (let i = 0; i < 200000; i++) c.add(i);
let r = 0;
for (let k = 0; k < 30; k++) r += c.total() + hot(200000);
console.log(r > 0);
"#;

/// Each function with its own time and its lines, for the message of a failed test.
pub fn where_time_went(report: &fa_core::protocol::ProbeReport) -> String {
    let busy = report.functions.iter().filter(|f| f.self_s > 0.0);
    busy.map(|f| format!("\n{}::{}:{} {:.4} s {:?}", f.file, f.name, f.line, f.self_s, f.lines)).collect()
}

#[test]
fn profile_names_the_hot_function_and_the_class_method_with_their_shares() {
    let p = Project::new(&[("app.js", CJS_APP)]);
    let spec = p.spec(ProbeMode::Profile);
    let out = p.run(&spec, &["app.js"]);
    assert_eq!(out.code, Some(0), "{}", out.stderr);
    assert_eq!(out.stdout.trim(), "true", "the program's own output is untouched");
    let report = p.report(&spec);
    assert_eq!(report.language, fa_core::Language::JavaScript);
    assert!(report.runtime.starts_with(&runtime::node_version(&node()).unwrap()), "{}", report.runtime);
    assert!(report.wall_s > 0.1 && report.cpu_s.unwrap_or(0.0) > 0.1, "wall {} cpu {:?}", report.wall_s, report.cpu_s);
    assert!(report.peak_rss_bytes.unwrap_or(0) > 10_000_000);
    let hot = function(&report, "app.js", "hot");
    let total = function(&report, "app.js", "Cart.total");
    assert!(hot.project && total.project);
    assert_eq!((hot.line, total.line), (7, 5), "the line of the definition");
    // together the two do nearly all the work, and neither is negligible
    let all: f64 = report.functions.iter().map(|f| f.self_s).sum();
    assert!(hot.self_s / all > 0.3, "hot is {:.0}% of {all}: {}", 100.0 * hot.self_s / all, where_time_went(&report));
    assert!(total.self_s / all > 0.05, "Cart.total is {:.0}%", 100.0 * total.self_s / all);
    assert!((hot.self_s + total.self_s) / all > 0.7);
    assert!(hot.total_s >= hot.self_s);
    // the module's own code (building the cart) is named too
    assert!(
        report.functions.iter().any(|f| f.name == "(module)" && f.file == "app.js"),
        "{:?}",
        report.functions.iter().map(|f| &f.name).collect::<Vec<_>>()
    );
    // a stack that ends in hot exists, and the edges point inside the function list
    assert!(report.stacks.iter().any(|s| s.frames.iter().any(|&i| report.functions[i as usize].name == "hot")));
    assert!(
        report
            .edges
            .iter()
            .all(|e| (e.caller as usize) < report.functions.len() && (e.callee as usize) < report.functions.len())
    );
    // the report was written whole, not as a half file
    assert!(
        std::fs::read_dir(&spec.out_dir).unwrap().flatten().all(|e| !e.file_name().to_string_lossy().ends_with(".tmp"))
    );
}

const ESM_MAIN: &str = r#"
import { DatabaseSync } from 'node:sqlite';
import http from 'node:http';
import { Repo, slow } from './util.ts';
const db = new DatabaseSync(':memory:');
db.exec("CREATE TABLE users (id INTEGER PRIMARY KEY, name TEXT)");
for (let i = 1; i <= 50; i++) db.prepare("INSERT INTO users (id, name) VALUES (?, ?)").run(i, 'u' + i);
const repo = new Repo(db);
function loadAll() { const out = []; for (let i = 1; i <= 50; i++) out.push(repo.findUser(i)); return out; }
loadAll();
slow(3e6);
const srv = http.createServer((q, s) => { s.end('hi'); }).listen(0, async () => {
  const port = srv.address().port;
  for (let i = 1; i <= 3; i++) { const r = await fetch(`http://127.0.0.1:${port}/items/${i}?x=${i}`); await r.text(); }
  srv.close();
});
"#;

const ESM_UTIL: &str = r#"
export class Repo {
  db: any;
  constructor(db: any) { this.db = db; }
  findUser(id: number): any { return this.db.prepare("SELECT * FROM users WHERE id = " + id).get(); }
}
export function slow(n: number): number { let s = 0; for (let i = 0; i < n; i++) s += i % 3; return s; }
// Loading it must take long enough to be listed on a fast machine too.
let warm = 0;
for (let i = 0; i < 1e6; i++) warm += i % 5;
"#;

pub(crate) fn esm_project() -> Project {
    Project::new(&[("package.json", r#"{"type":"module"}"#), ("main.mjs", ESM_MAIN), ("util.ts", ESM_UTIL)])
}

#[test]
fn profile_groups_sql_by_shape_and_http_by_route_with_the_calling_site() {
    let p = esm_project();
    let spec = p.spec(ProbeMode::Profile);
    let out = p.run(&spec, &["main.mjs"]);
    assert_eq!(out.code, Some(0), "{}", out.stderr);
    let report = p.report(&spec);
    assert_eq!(
        report.language,
        fa_core::Language::TypeScript,
        "the entry file is .mjs, but the program loaded a .ts file: that is a TypeScript project"
    );

    let select = report
        .io
        .iter()
        .find(|g| g.kind == fa_core::profile::IoKind::Sql && g.key == "SELECT * FROM users WHERE id = ?")
        .unwrap_or_else(|| panic!("{:?}", report.io));
    assert_eq!(select.count, 50, "the N+1 loop: one query per user");
    assert_eq!(select.distinct, Some(50), "fifty different ids");
    assert_eq!(select.site_file.as_deref(), Some("util.ts"));
    assert_eq!(select.site_name.as_deref(), Some("Repo.findUser"));
    assert_eq!(select.site_def_line, Some(5));
    assert!(select.sample.as_deref().is_some_and(|s| s.starts_with("SELECT * FROM users WHERE id = ")));
    let insert = report
        .io
        .iter()
        .find(|g| g.key == "INSERT INTO users (id, name) VALUES (?, ?)")
        .expect("the inserts form one group");
    assert_eq!(insert.count, 50);
    assert_eq!((insert.site_file.as_deref(), insert.site_name.as_deref()), (Some("main.mjs"), Some("(module)")));
    assert!(report.io.iter().any(|g| g.key.starts_with("CREATE TABLE")));

    let get = report
        .io
        .iter()
        .find(|g| g.kind == fa_core::profile::IoKind::Http)
        .unwrap_or_else(|| panic!("{:?}", report.io));
    assert!(get.key.starts_with("GET http://127.0.0.1:") && get.key.ends_with("/items/:id"), "{}", get.key);
    assert_eq!(get.count, 3);
    assert_eq!(get.distinct, Some(3));
    assert_eq!(get.site_file.as_deref(), Some("main.mjs"));
    assert!(get.total_s > 0.0);

    // TypeScript is named by the .ts file, with the line of its definition
    let slow = function(&report, "util.ts", "slow");
    assert_eq!(slow.line, 7);
    assert!(slow.self_s > 0.0);

    // imports: the ES module graph, timed, with who asked for what
    let util = report
        .imports
        .iter()
        .find(|i| i.file.as_deref() == Some("util.ts"))
        .unwrap_or_else(|| panic!("{:?}", report.imports));
    assert!(util.project);
    assert_eq!(util.imported_by.as_deref(), Some("main.mjs"));
    assert!(report.imports.iter().all(|i| i.total_s >= i.self_s && i.self_s >= 0.0));
    assert!(report.imports.iter().all(|i| i.module != "main.mjs"), "the entry file is not an import");
}

#[test]
fn profile_counts_files_and_subprocesses_and_reads_a_child_node_too() {
    let child =
        "function work(n) { let s = 0; for (let i = 0; i < n; i++) s += Math.sqrt(i); return s; }\nwork(5e6);\n";
    let parent = r#"
const { execFileSync } = require('node:child_process');
const fs = require('node:fs');
fs.writeFileSync('note.txt', 'hello');
for (let i = 0; i < 4; i++) fs.readFileSync('note.txt', 'utf8');
execFileSync(process.execPath, ['child.js'], { stdio: 'inherit' });
"#;
    let p = Project::new(&[("parent.js", parent), ("child.js", child)]);
    let spec = p.spec(ProbeMode::Profile);
    let out = p.run(&spec, &["parent.js"]);
    assert_eq!(out.code, Some(0), "{}", out.stderr);
    let mut reports = p.reports(&spec);
    reports.sort_by_key(|r| r.pid);
    assert_eq!(reports.len(), 2, "the parent and the child each write a report");
    let parent_report = reports.iter().find(|r| r.argv.iter().any(|a| a.ends_with("parent.js"))).unwrap();
    let child_report = reports.iter().find(|r| r.argv.iter().any(|a| a.ends_with("child.js"))).unwrap();
    assert_ne!(parent_report.pid, child_report.pid);
    assert!(function(child_report, "child.js", "work").self_s > 0.0);
    use fa_core::profile::IoKind;
    assert!(parent_report.io.iter().any(|g| g.kind == IoKind::Subprocess && g.count == 1), "{:?}", parent_report.io);
    let reads = parent_report.io.iter().find(|g| g.kind == IoKind::FileRead).expect("file reads");
    assert_eq!(reads.count, 4);
    assert!(reads.key.contains("note.txt"), "{}", reads.key);
    assert!(parent_report.io.iter().any(|g| g.kind == IoKind::FileWrite && g.key.contains("note.txt")));
    assert_eq!(reads.site_file.as_deref(), Some("parent.js"));
}

#[test]
fn profile_keeps_the_first_stacks_of_each_kind_then_samples_one_in_fifty() {
    let script = r#"
const { DatabaseSync } = require('node:sqlite');
const db = new DatabaseSync(':memory:');
db.exec('CREATE TABLE t (a)');
function insertMany() { for (let i = 0; i < 300; i++) db.prepare('INSERT INTO t VALUES (' + i + ')').run(); }
insertMany();
"#;
    let p = Project::new(&[("many.js", script)]);
    let spec = p.spec(ProbeMode::Profile);
    assert_eq!(p.run(&spec, &["many.js"]).code, Some(0));
    let report = p.report(&spec);
    let group = report.io.iter().find(|g| g.key == "INSERT INTO t VALUES (?)").unwrap();
    assert_eq!(group.count, 300, "every call is counted, whatever the sampling");
    assert_eq!(group.site_name.as_deref(), Some("insertMany"));
}

#[test]
fn a_reused_pid_preserves_earlier_reports_and_case_files() {
    let preload = r#"
const fs = require('node:fs');
const {join} = require('node:path');
const {out_dir} = JSON.parse(fs.readFileSync(process.env.FAST_PROBE_SPEC, 'utf8'));
const pid = process.pid;
for (const name of [`probe-${pid}.json`, `probe-${pid}-r1.json`, `cases-${pid}-r2.jsonl`]) {
  fs.writeFileSync(join(out_dir, name), 'earlier');
}
"#;
    let p = Project::new(&[("earlier.cjs", preload), ("main.js", "console.log(process.pid);")]);
    let spec = p.spec(ProbeMode::Profile);
    let out = p.run_with(&spec, &["main.js"], &[("NODE_OPTIONS", "--require ./earlier.cjs")]);
    assert_eq!(out.code, Some(0), "{}", out.stderr);
    let pid = out.stdout.trim().parse::<u32>().unwrap();
    let dir = PathBuf::from(&spec.out_dir);
    for name in [format!("probe-{pid}.json"), format!("probe-{pid}-r1.json"), format!("cases-{pid}-r2.jsonl")] {
        assert_eq!(std::fs::read_to_string(dir.join(name)).unwrap(), "earlier");
    }
    let bytes = std::fs::read(dir.join(format!("probe-{pid}-r3.json"))).unwrap();
    assert_eq!(serde_json::from_slice::<Value>(&bytes).unwrap()["pid"], pid);
}

// Each block runs plain/profile/profile/plain, cancelling a steady multiplicative
// drift. A single scheduling stall cannot set the result for all five blocks.
fn paired_overhead(blocks: [[f64; 8]; 5]) -> f64 {
    let mut ratios = blocks.map(|block| {
        assert!(block.iter().all(|v| v.is_finite() && *v > 0.0));
        let [a, b, c, d, e, f, g, h] = block;
        ((b / a) * (c / d) * (e / f) * (h / g)).sqrt().sqrt()
    });
    ratios.sort_by(f64::total_cmp);
    ratios[2] - 1.0
}

#[test]
fn paired_overhead_rejects_a_real_slowdown_despite_drift_and_outliers() {
    let mut blocks = [[100.0, 110.0, 121.0, 133.1, 100.0, 110.0, 121.0, 133.1]; 5];
    blocks[0][1] *= 3.0;
    assert!(paired_overhead(blocks).abs() < 1e-10);
    for block in &mut blocks {
        block[1] *= 1.12;
        block[2] *= 1.12;
        block[4] *= 1.12;
        block[7] *= 1.12;
    }
    blocks[1][0] *= 3.0;
    assert!((paired_overhead(blocks) - 0.12).abs() < 1e-10);
    assert!(paired_overhead(blocks) > 0.10);
}

#[test]
fn profile_measures_a_probe_overhead_under_ten_percent_on_cpu_bound_code() {
    let work = r#"
function fib(n) { return n < 2 ? n : fib(n - 1) + fib(n - 2); }
class Grid { constructor() { this.v = new Float64Array(2000); } step() { for (let k = 0; k < this.v.length; k++) this.v[k] = Math.sin(k + this.v[k]); } }
const g = new Grid();
const cpu = process.cpuUsage();
const t0 = process.hrtime.bigint();
let r = 0;
for (let i = 0; i < 12; i++) r += fib(32);
for (let i = 0; i < 20000; i++) g.step();
const ms = Number(process.hrtime.bigint() - t0) / 1e6;
const cost = process.cpuUsage(cpu);
console.log(JSON.stringify({ ms, r, cpu: (cost.user + cost.system) / 1000 }));
"#;
    let p = Project::new(&[("work.js", work)]);
    let spec = p.spec(ProbeMode::Profile);
    let measure = |with_probe: bool| {
        let out = if with_probe {
            p.run(&spec, &["work.js"])
        } else {
            let o = Command::new(node()).arg("work.js").current_dir(&p.root).output().unwrap();
            Output {
                stdout: String::from_utf8_lossy(&o.stdout).into_owned(),
                stderr: String::new(),
                code: o.status.code(),
            }
        };
        assert_eq!(out.code, Some(0), "{}", out.stderr);
        let v: Value = serde_json::from_str(out.stdout.trim()).unwrap();
        assert_eq!(v["r"], 26_139_708);
        (v["ms"].as_f64().unwrap(), v["cpu"].as_f64().unwrap())
    };
    measure(false);
    measure(true);
    // Mirror ABBA with BAAB so either mode occupies each launch position equally.
    let blocks = std::array::from_fn(|_| [false, true, true, false, true, false, false, true].map(measure));
    for block in blocks {
        eprintln!("ABBABAAB (wall ms, CPU ms): {block:?}");
    }
    let overhead = paired_overhead(blocks.map(|block| block.map(|x| x.0)));
    let cpu = paired_overhead(blocks.map(|block| block.map(|x| x.1)));
    eprintln!("probe overhead: wall {:.2}%, CPU {:.2}%", overhead * 100.0, cpu * 100.0);
    let reports = p.reports(&spec);
    assert_eq!(reports.len(), 21, "every profiled run must produce evidence");
    assert!(reports.iter().all(|report| !report.functions.is_empty()));
    // A shared CI machine runs other tests on the same few cores: the bound there is only against a gross cost.
    let limit = if std::env::var_os("CI").is_some() { 0.25 } else { 0.10 };
    assert!(overhead < limit, "the probe slowed the program by {:.1}%", overhead * 100.0);
}

#[test]
fn profile_writes_its_report_when_the_program_exits_early_or_is_stopped() {
    let early = "function f() { let s = 0; for (let i = 0; i < 3e6; i++) s += i; return s; }\nf();\nprocess.exit(3);\n";
    let p = Project::new(&[("early.js", early)]);
    let spec = p.spec(ProbeMode::Profile);
    assert_eq!(p.run(&spec, &["early.js"]).code, Some(3), "the program's exit code is kept");
    assert!(function(&p.report(&spec), "early.js", "f").self_s > 0.0);

    let thrower =
        "function f() { let s = 0; for (let i = 0; i < 3e6; i++) s += i; return s; }\nf();\nthrow new Error('bad');\n";
    let p = Project::new(&[("thrower.js", thrower)]);
    let spec = p.spec(ProbeMode::Profile);
    let out = p.run(&spec, &["thrower.js"]);
    assert_ne!(out.code, Some(0));
    assert!(out.stderr.contains("bad"), "the program's own error is still shown: {}", out.stderr);
    assert!(!p.reports(&spec).is_empty(), "a crash still leaves a report");
}

#[test]
fn profile_writes_its_report_on_sigint_and_sigterm_when_the_program_has_no_handler() {
    // On Windows `process.kill(pid, "SIGINT")` ends the process without running handlers, so the
    // signal is raised in-process: the probe's listener runs the same way it does for Ctrl+C.
    let script = "function f() { let s = 0; for (let i = 0; i < 2e6; i++) s += i; return s; }\nf();\nprocess.emit(process.argv[2], process.argv[2]);\nsetTimeout(() => {}, 5000);\n";
    for signal in ["SIGINT", "SIGTERM"] {
        let p = Project::new(&[("sig.js", script)]);
        let spec = p.spec(ProbeMode::Profile);
        p.run(&spec, &["sig.js", signal]);
        let reports = p.reports(&spec);
        assert_eq!(reports.len(), 1, "{signal}: no report was written");
        assert!(function(&reports[0], "sig.js", "f").self_s > 0.0, "{signal}");
    }
}

#[test]
fn profile_leaves_a_program_that_handles_sigint_alone() {
    let script = "let got = false;\nprocess.on('SIGINT', () => { got = true; console.log('handled'); });\nprocess.emit('SIGINT', 'SIGINT');\nsetTimeout(() => console.log('still running', got), 200);\n";
    let p = Project::new(&[("handler.js", script)]);
    let spec = p.spec(ProbeMode::Profile);
    let out = p.run(&spec, &["handler.js"]);
    assert!(
        out.stdout.contains("handled") && out.stdout.contains("still running true"),
        "{}{}",
        out.stdout,
        out.stderr
    );
    assert_eq!(out.code, Some(0));
}

#[test]
fn profile_works_without_the_spec_and_ignores_a_newer_protocol() {
    let p = Project::new(&[("app.js", "console.log('hi')")]);
    let mut spec = p.spec(ProbeMode::Profile);
    // no FAST_PROBE_SPEC at all: the probe is inert and the program runs as if it were not there
    let o = Command::new(node())
        .arg("app.js")
        .current_dir(&p.root)
        .env("NODE_OPTIONS", runtime::merge_node_options(None, &p.rt))
        .env_remove("FAST_PROBE_SPEC")
        .output()
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&o.stdout).trim(), "hi");
    assert!(p.reports(&spec).is_empty());
    // a spec from the future is not guessed at
    spec.version = 99;
    let out = p.run(&spec, &["app.js"]);
    assert_eq!(out.stdout.trim(), "hi");
    assert!(p.reports(&spec).is_empty());
}

#[test]
fn profile_keeps_the_users_node_options_and_works_from_a_folder_with_spaces_and_accents() {
    let p = Project::in_folder("mon projet \u{e9}t\u{e9} \u{65e5}\u{672c}", "rt dir \u{e9}", &[("app.js", CJS_APP)]);
    assert!(p.rt.to_string_lossy().contains("rt dir \u{e9}"));
    let spec = p.spec(ProbeMode::Profile);
    // the user's own option must still be in force: with this heap limit a 200 MB allocation fails
    let big = "try { new Array(30e6).fill(1.5); console.log('allocated'); } catch (e) { console.log('failed'); }\n";
    std::fs::write(p.root.join("big.js"), big).unwrap();
    let out = p.run_with(&spec, &["app.js"], &[("NODE_OPTIONS", "--max-old-space-size=64")]);
    assert_eq!(out.code, Some(0), "{}", out.stderr);
    let report = p.report(&spec);
    assert!(function(&report, "app.js", "hot").self_s > 0.0);
    let o = Command::new(node())
        .arg("-p")
        .arg("process.env.NODE_OPTIONS")
        .env("NODE_OPTIONS", runtime::merge_node_options(Some("--max-old-space-size=64"), &p.rt))
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&o.stdout).into_owned();
    assert!(text.starts_with("--max-old-space-size=64 --require \""), "{text}");
    assert!(text.contains("rt dir \u{e9}/probe.cjs"), "{text}");
}

// ------------------------------------------------------------------ census and capture

const LIB_CJS: &str = r#"
class Cart {
  constructor() { this.items = []; this.count = 0; }
  add(x) { this.items.push(x); this.count++; return this.count; }
  static make(n) { const c = new Cart(); for (let i = 0; i < n; i++) c.add(i); return c; }
}
function sum(xs) { return xs.reduce((a, b) => a + b, 0); }
function sortInPlace(xs) { xs.sort((a, b) => a - b); return xs.length; }
function boom(x) { if (x > 2) throw new RangeError('too big: ' + x); return x; }
async function later(x) { await new Promise((r) => setTimeout(r, 5)); return x * 2; }
function stamp(x) { return { t: Date.now(), r: Math.random(), x }; }
const twice = (x) => x * 2;
function* gen() { yield 1; }
function takesFn(f) { return typeof f; }
function outer() { function inner(x) { return x; } return inner(1); }
module.exports = { Cart, sum, sortInPlace, boom, later, stamp, twice, gen, takesFn, outer };
"#;

const RUN_CJS: &str = r#"
const { Cart, sum, sortInPlace, boom, later, stamp, twice, gen, takesFn, outer } = require('./lib.cjs');
const c = Cart.make(3); c.add(9);
console.log(sum([1, 2, 3]), sum([4, 5]), sum([1, 2, 3]));
console.log(sortInPlace([3, 1, 2]));
for (const x of [1, 2, 3]) { try { boom(x); } catch (e) { console.log(e.message); } }
later(21).then((v) => console.log('later', v));
console.log(typeof stamp(1).t, twice(4));
for (const v of gen()) console.log(v);
console.log(takesFn(() => 1), outer());
for (let i = 0; i < 20; i++) twice(i);
"#;

pub(crate) fn lib_project() -> Project {
    Project::new(&[("lib.cjs", LIB_CJS), ("run.cjs", RUN_CJS)])
}

pub(crate) fn capture_spec(p: &Project, targets: &[(&str, &str)], limit: u32) -> ProbeSpec {
    let mut spec = p.spec(ProbeMode::Capture);
    spec.targets = targets.iter().map(|(f, n)| p.target(f, n)).collect();
    spec.limit = limit;
    spec
}

pub(crate) fn cases_of<'a>(cases: &'a [Case], id: &str) -> Vec<&'a Case> {
    cases.iter().filter(|c| c.target == id).collect()
}

pub(crate) fn recorded<'a>(cases: &'a [Case], id: &str) -> Vec<&'a Case> {
    cases_of(cases, id).into_iter().filter(|c| c.origin == CaseOrigin::Recorded).collect()
}

#[test]
fn census_counts_calls_and_distinct_arguments_without_recording_cases() {
    let p = lib_project();
    let mut spec = p.spec(ProbeMode::Census);
    spec.targets = vec![
        p.target("lib.cjs", "sum"),
        p.target("lib.cjs", "Cart.add"),
        p.target("lib.cjs", "twice"),
        p.target("lib.cjs", "nothing"),
    ];
    let out = p.run(&spec, &["run.cjs"]);
    assert_eq!(out.code, Some(0), "{}", out.stderr);
    let report = p.report(&spec);
    let sum = function(&report, "lib.cjs", "sum");
    assert_eq!((sum.calls, sum.distinct_args), (Some(3), Some(2)), "sum([1,2,3]) was called twice with the same list");
    let add = function(&report, "lib.cjs", "Cart.add");
    assert_eq!(add.calls, Some(4), "three from make and one more");
    let twice = function(&report, "lib.cjs", "twice");
    assert_eq!((twice.calls, twice.distinct_args), (Some(21), Some(20)));
    assert_eq!(report.calls_seen.get("lib.cjs::sum").and_then(Value::as_u64), Some(3));
    let nothing = function(&report, "lib.cjs", "nothing");
    assert_eq!(
        (nothing.calls, nothing.distinct_args),
        (None, None),
        "a target that was never found was not seen to run 0 times"
    );
    assert!(report.notes.iter().any(|n| n.contains("nothing")), "and the report says why: {:?}", report.notes);
    assert!(p.cases(&spec).is_empty(), "census writes no cases");
    assert!(out.stdout.contains("6 9 6"), "the program behaves as before: {}", out.stdout);
}

#[test]
fn optional_inputs_are_counted_and_probes_do_not_evaluate_getters_or_proxy_traps() {
    let source = r#"
function optional(value) { return typeof value; }
function inspectData(value) { return 1; }
function makeResult() { return {get then() { throw new Error('observed then'); }}; }
module.exports = { optional, inspectData, makeResult };
"#;
    let driver = r#"
const {optional, inspectData, makeResult} = require('./lib.cjs');
for (const value of [undefined, undefined, true, 1, 1n, '1', null, false]) optional(value);
let hits = 0;
const getter = { get constructor() { hits++; }, get field() { hits++; } };
const arr = Object.defineProperty([], 0, {get() { hits++; return 1; }});
const proxy = new Proxy({}, {get() { hits++; }, ownKeys() { hits++; return []; }});
const map = new Map([[1, 2]]);
map[Symbol.iterator] = function* () { hits++; };
for (const x of [getter, arr, proxy, map, 1]) inspectData(x);
makeResult();
console.log('reads', hits);
"#;
    let p = Project::new(&[("lib.cjs", source), ("run.cjs", driver)]);
    for mode in [ProbeMode::Census, ProbeMode::Capture] {
        let mut spec = p.spec(mode);
        spec.targets = ["optional", "inspectData", "makeResult"].iter().map(|n| p.target("lib.cjs", n)).collect();
        spec.limit = 20;
        let out = p.run(&spec, &["run.cjs"]);
        assert_eq!(out.code, Some(0), "{}", out.stderr);
        assert_eq!(out.stdout.trim(), "reads 0", "the probe must not read application getters");
        let report = p.report(&spec);
        if matches!(mode, ProbeMode::Census) {
            let optional = function(&report, "lib.cjs", "optional");
            assert_eq!((optional.calls, optional.distinct_args), (Some(8), Some(7)));
            let observed = function(&report, "lib.cjs", "inspectData");
            assert_eq!((observed.calls, observed.distinct_args), (Some(5), None));
            assert!(report.notes.iter().any(|n| n.contains("inspectData") && n.contains("distinct")));
        } else {
            assert_eq!(recorded(&p.cases(&spec), "lib.cjs::optional").len(), 8);
            assert!(report.notes.iter().any(|n| n.contains("inspectData") && n.contains("could not be recorded")));
        }
    }
}

#[test]
fn capture_records_functions_methods_mutations_errors_and_async_calls() {
    let p = lib_project();
    let mut spec = capture_spec(
        &p,
        &[
            ("lib.cjs", "sum"),
            ("lib.cjs", "Cart.add"),
            ("lib.cjs", "Cart.make"),
            ("lib.cjs", "sortInPlace"),
            ("lib.cjs", "boom"),
            ("lib.cjs", "later"),
            ("lib.cjs", "twice"),
        ],
        300,
    );
    spec.edge_cases = false;
    let out = p.run(&spec, &["run.cjs"]);
    assert_eq!(out.code, Some(0), "{}", out.stderr);
    assert!(out.stdout.contains("later 42"), "the original still answers: {}", out.stdout);
    let cases = p.cases(&spec);

    let sums = recorded(&cases, "lib.cjs::sum");
    assert_eq!(sums.len(), 3);
    assert_eq!(sums[0].args, vec![json!([1, 2, 3])]);
    assert_eq!(sums[0].result, Some(json!(6)));
    assert!(
        sums[0].raised.is_none()
            && sums[0].args_after.is_none()
            && sums[0].this.is_none()
            && sums[0].unusable.is_none()
    );
    assert!(sums.iter().all(|c| c.dur_s >= 0.0 && !c.id.is_empty()));
    let ids: std::collections::HashSet<_> = cases.iter().map(|c| (&c.target, &c.id)).collect();
    assert_eq!(ids.len(), cases.len(), "ids are unique within a target");

    // a method: the receiver before and after, and the changed receiver is the only thing flagged
    let adds = recorded(&cases, "lib.cjs::Cart.add");
    assert_eq!(adds.len(), 4);
    let last = adds.last().unwrap();
    assert_eq!(last.args, vec![json!(9)]);
    assert_eq!(last.result, Some(json!(4)));
    let before = last.this.as_ref().expect("this before");
    assert_eq!(before["class"], "Cart");
    assert_eq!(before["fields"]["count"], 3);
    let after = last.this_after.as_ref().expect("this changed by the call");
    assert_eq!(after["fields"]["count"], 4);
    assert_eq!(after["fields"]["items"], json!([0, 1, 2, 9]));
    assert!(last.args_after.is_none(), "the argument was not touched");

    // a static method returning an instance
    let make = recorded(&cases, "lib.cjs::Cart.make");
    assert_eq!(make.len(), 1);
    assert_eq!(make[0].result.as_ref().unwrap()["class"], "Cart");
    assert!(make[0].this_after.is_none(), "a static method has no changed instance");

    // in-place argument mutation
    let sorts = recorded(&cases, "lib.cjs::sortInPlace");
    assert_eq!(sorts[0].args, vec![json!([3, 1, 2])]);
    assert_eq!(sorts[0].args_after, Some(vec![json!([1, 2, 3])]));
    assert_eq!(sorts[0].result, Some(json!(3)));

    // thrown errors are answers
    let booms = recorded(&cases, "lib.cjs::boom");
    assert_eq!(booms.len(), 3);
    assert!(booms[0].raised.is_none() && booms[0].result == Some(json!(1)));
    let raised = booms[2].raised.as_ref().expect("boom(3) throws");
    assert_eq!((raised.type_name.as_str(), raised.message.as_str()), ("RangeError", "too big: 3"));
    assert!(booms[2].result.is_none());

    // an async function: the settled value is the result, the time includes the waiting
    let laters = recorded(&cases, "lib.cjs::later");
    assert_eq!(laters.len(), 1);
    assert_eq!(laters[0].result, Some(json!(42)));
    assert!(laters[0].dur_s >= 0.004, "{}", laters[0].dur_s);

    // an arrow function held in a const
    assert_eq!(recorded(&cases, "lib.cjs::twice").len(), 21);
}

#[test]
fn capture_marks_what_it_cannot_replay_and_says_what_it_cannot_watch() {
    let p = lib_project();
    let mut spec = capture_spec(
        &p,
        &[("lib.cjs", "gen"), ("lib.cjs", "takesFn"), ("lib.cjs", "outer.inner"), ("lib.cjs", "missing")],
        50,
    );
    spec.edge_cases = false;
    let out = p.run(&spec, &["run.cjs"]);
    assert_eq!(out.code, Some(0), "{}", out.stderr);
    let cases = p.cases(&spec);
    let generator = cases_of(&cases, "lib.cjs::gen");
    assert_eq!(generator.len(), 1);
    assert!(
        generator[0].unusable.as_deref().is_some_and(|w| w.to_lowercase().contains("generator")),
        "{:?}",
        generator[0].unusable
    );
    let takes = cases_of(&cases, "lib.cjs::takesFn");
    assert_eq!(takes.len(), 1);
    assert!(!takes[0].usable(), "a function argument is not data");
    assert!(fa_core::wire::contains_opaque(&takes[0].args[0]));
    let report = p.report(&spec);
    let notes = report.notes.join("\n");
    assert!(notes.contains("outer.inner"), "a function inside another cannot be wrapped from outside: {notes}");
    assert!(notes.contains("missing"), "{notes}");
}

#[test]
fn capture_keeps_all_calls_up_to_the_limit_then_a_fair_sample_of_the_rest() {
    let p = lib_project();
    let mut spec = capture_spec(&p, &[("lib.cjs", "twice")], 10);
    spec.edge_cases = false;
    assert_eq!(p.run(&spec, &["run.cjs"]).code, Some(0));
    let all = p.cases(&spec);
    let cases = recorded(&all, "lib.cjs::twice");
    assert_eq!(cases.len(), 10, "never more than the limit");
    let xs: Vec<i64> = cases.iter().map(|c| c.args[0].as_i64().unwrap()).collect();
    assert_eq!(&xs[..5], &[4, 0, 1, 2, 3][..], "the first half is kept whole, in order: {xs:?}");
    assert!(xs[5..].iter().all(|x| (5..20).contains(x) || *x == 4), "the rest come from later calls: {xs:?}");
    let report = p.report(&spec);
    assert_eq!(
        report.calls_seen.get("lib.cjs::twice").and_then(Value::as_u64),
        Some(21),
        "calls seen counts every call"
    );
    let distinct: std::collections::HashSet<_> = xs.iter().collect();
    assert_eq!(distinct.len(), 10, "no repeats");
}

#[test]
fn capture_records_sql_and_file_reads_but_not_the_clock_or_randomness() {
    let lib = r#"
const { DatabaseSync } = require('node:sqlite');
const db = new DatabaseSync(':memory:');
db.exec('CREATE TABLE users (id INTEGER PRIMARY KEY, name TEXT)');
db.exec("INSERT INTO users VALUES (1, 'ann'), (2, 'bob')");
function stamp(x) { return { t: Date.now(), r: Math.random(), d: new Date().getTime() === 0, x }; }
function nameOf(id) { return db.prepare('SELECT name FROM users WHERE id = ?').get(id); }
function pure(a, b) { return a + b; }
function readsFile(p) { return require('node:fs').readFileSync(p, 'utf8').length; }
module.exports = { stamp, nameOf, pure, readsFile };
"#;
    let run = "const l = require('./lib.cjs'); l.stamp(1); console.log(l.nameOf(2).name); console.log(l.nameOf(1).name); l.pure(1, 2); console.log(l.readsFile('data.txt'));";
    let p = Project::new(&[("lib.cjs", lib), ("run.cjs", run), ("data.txt", "hello")]);
    let mut spec = capture_spec(
        &p,
        &[("lib.cjs", "stamp"), ("lib.cjs", "nameOf"), ("lib.cjs", "pure"), ("lib.cjs", "readsFile")],
        50,
    );
    spec.edge_cases = false;
    let before = now_ms();
    let out = p.run(&spec, &["run.cjs"]);
    let after = now_ms();
    assert_eq!(out.code, Some(0), "{}{}", out.stdout, out.stderr);
    let cases = p.cases(&spec);

    let stamp = &recorded(&cases, "lib.cjs::stamp")[0];
    assert!(stamp.effects.is_empty(), "the clock and the dice are not recorded: {:?}", stamp.effects);
    assert!(!stamp.has_effects());
    assert!(
        (before..=after).contains(&stamp.at_ms),
        "at_ms is the real clock at the start of the call: {}",
        stamp.at_ms
    );
    let t = field(stamp.result.as_ref().unwrap(), "t").as_u64().unwrap();
    assert!(t >= stamp.at_ms && t <= after, "the answer was made on the real clock: {t}");

    let names = recorded(&cases, "lib.cjs::nameOf");
    assert_eq!(names.len(), 2);
    let sql = &names[0].effects[0];
    assert_eq!((sql.kind.as_str(), sql.key.as_str()), ("sql", "SELECT name FROM users WHERE id = ?"));
    assert_eq!(names[0].result.as_ref().unwrap()["name"], "bob");
    assert_ne!(names[0].effects[0].response, names[1].effects[0].response, "each call has its own answer");

    assert!(recorded(&cases, "lib.cjs::pure")[0].effects.is_empty(), "a pure function records no effects");
    let reads = &recorded(&cases, "lib.cjs::readsFile")[0];
    assert!(reads.effects.iter().any(|e| e.kind == "file-read" && e.key.contains("data.txt")), "{:?}", reads.effects);
}

#[test]
fn capture_derives_edge_cases_from_the_original_and_skips_inputs_it_rejects() {
    let lib = r#"
function lenOf(s) { if (typeof s !== 'string') throw new TypeError('not a string'); return s.length; }
function total(xs) { let t = 0; for (const x of xs) t += x; return t; }
function stampy() { return Date.now(); }
module.exports = { lenOf, total, stampy };
"#;
    let run = "const l = require('./lib.cjs'); l.lenOf('abc'); l.total([1, 2, 3]); l.stampy();";
    let p = Project::new(&[("lib.cjs", lib), ("run.cjs", run)]);
    let spec = capture_spec(&p, &[("lib.cjs", "lenOf"), ("lib.cjs", "total"), ("lib.cjs", "stampy")], 50);
    let out = p.run(&spec, &["run.cjs"]);
    assert_eq!(out.code, Some(0), "{}", out.stderr);
    let cases = p.cases(&spec);
    let edges: Vec<&Case> = cases.iter().filter(|c| c.origin == CaseOrigin::Edge).collect();
    assert!(!edges.is_empty(), "edge cases were derived");
    assert!(edges.iter().all(|c| c.id.starts_with('e')), "{:?}", edges.iter().map(|c| &c.id).collect::<Vec<_>>());
    let len_edges: Vec<&&Case> = edges.iter().filter(|c| c.target == "lib.cjs::lenOf").collect();
    assert!(len_edges.iter().any(|c| c.args == vec![json!("")]), "the empty string");
    assert!(len_edges.iter().any(|c| c.args[0].as_str().is_some_and(|s| !s.is_ascii())), "a non-ASCII string");
    assert!(len_edges.iter().all(|c| c.raised.is_none()), "inputs the original rejects are not offered as cases");
    assert!(len_edges.iter().all(|c| c.result.is_some()));
    let total_edges: Vec<&&Case> = edges.iter().filter(|c| c.target == "lib.cjs::total").collect();
    assert!(total_edges.iter().any(|c| c.args == vec![json!([])]), "the empty list");
    assert!(
        edges.iter().all(|c| c.target != "lib.cjs::stampy"),
        "a function that reads the clock gets no derived cases"
    );
    assert!(cases.iter().filter(|c| c.origin == CaseOrigin::Recorded).count() >= 3);
    // the program's own output was not changed by the derivation work
    assert_eq!(out.stdout.trim(), "");
}

#[test]
fn capture_works_on_typescript_and_es_modules_with_classes_and_non_exported_functions() {
    let util = r#"
export class Stack<T> {
  items: T[] = [];
  push(x: T): number { this.items.push(x); return this.items.length; }
}
function helper(n: number): number { return n * 3; }
export function useHelper(n: number): number { return helper(n) + 1; }
export const triple = (n: number): number => n * 3;
"#;
    let main = "import { Stack, useHelper, triple } from './util.ts';\nconst s = new Stack<number>();\ns.push(4); s.push(5);\nconsole.log(useHelper(2), triple(3));\n";
    let p = Project::new(&[("package.json", r#"{"type":"module"}"#), ("util.ts", util), ("main.ts", main)]);
    let mut spec = capture_spec(&p, &[("util.ts", "Stack.push"), ("util.ts", "helper"), ("util.ts", "triple")], 50);
    spec.edge_cases = false;
    let out = p.run(&spec, &["main.ts"]);
    assert_eq!(out.code, Some(0), "{}{}", out.stdout, out.stderr);
    assert_eq!(out.stdout.trim(), "7 9");
    let cases = p.cases(&spec);
    let pushes = recorded(&cases, "util.ts::Stack.push");
    assert_eq!(pushes.len(), 2);
    assert_eq!(pushes[1].this_after.as_ref().unwrap()["fields"]["items"], json!([4, 5]));
    assert_eq!(pushes[1].result, Some(json!(2)));
    let helper = recorded(&cases, "util.ts::helper");
    assert_eq!(
        (helper.len(), helper[0].result.clone()),
        (1, Some(json!(6))),
        "a function that is not exported is still watched"
    );
    assert_eq!(recorded(&cases, "util.ts::triple").len(), 1);
    assert_eq!(p.report(&spec).language, fa_core::Language::TypeScript);
}

#[test]
fn capture_leaves_a_file_without_targets_untouched_and_survives_a_syntax_slip_elsewhere() {
    let p = Project::new(&[
        ("lib.cjs", "function f(x) { return x + 1; }\nmodule.exports = { f };\n"),
        ("other.cjs", "// CRLF file\r\nfunction g(x) {\r\n  return x * 2;\r\n}\r\nmodule.exports = { g };\r\n"),
        ("run.cjs", "console.log(require('./lib.cjs').f(1), require('./other.cjs').g(4));"),
    ]);
    let mut spec = capture_spec(&p, &[("lib.cjs", "f"), ("other.cjs", "g")], 10);
    spec.edge_cases = false;
    let out = p.run(&spec, &["run.cjs"]);
    assert_eq!(out.stdout.trim(), "2 8", "{}", out.stderr);
    let cases = p.cases(&spec);
    assert_eq!(recorded(&cases, "lib.cjs::f").len(), 1);
    assert_eq!(recorded(&cases, "other.cjs::g").len(), 1, "CRLF line endings are fine");
}

#[test]
fn capture_runs_in_worker_threads_and_writes_one_report_per_thread() {
    let lib = "function f(x) { return x * 2; }\nmodule.exports = { f };\n";
    let worker = "const { parentPort, workerData } = require('node:worker_threads');\nparentPort.postMessage(require('./lib.cjs').f(workerData));\n";
    let run = "const { Worker } = require('node:worker_threads');\nrequire('./lib.cjs').f(1);\nconst w = new Worker('./worker.cjs', { workerData: 21 });\nw.on('message', (m) => console.log('worker said', m));\n";
    let p = Project::new(&[("lib.cjs", lib), ("worker.cjs", worker), ("run.cjs", run)]);
    let mut spec = capture_spec(&p, &[("lib.cjs", "f")], 10);
    spec.edge_cases = false;
    let out = p.run(&spec, &["run.cjs"]);
    assert!(out.stdout.contains("worker said 42"), "{}{}", out.stdout, out.stderr);
    let cases = p.cases(&spec);
    let args: Vec<_> = recorded(&cases, "lib.cjs::f").iter().map(|c| c.args[0].clone()).collect();
    assert!(
        args.contains(&json!(1)) && args.contains(&json!(21)),
        "calls from the main thread and the worker: {args:?}"
    );
    assert!(p.reports(&spec).len() >= 2, "one report for the process and one for the worker");
}

// ------------------------------------------------------------------ the harness

const HARNESS_LIB: &str = r#"
function hidden(x) { console.log('user output from hidden'); process.stdout.write('raw stdout write\n'); return x + 1; }
function spin() { for (;;) {} }
async function neverSettles() { await new Promise(() => {}); return 1; }
async function quickAsync(x) { await new Promise((r) => setTimeout(r, 5)); return x * 2; }
function whenNow() { return { t: Date.now(), r: Math.random() }; }
function boom() { throw new TypeError('nope'); }
function mutate(list) { list.push(99); return list.length; }
class Acc {
  constructor() { this.n = 0; }
  inc(by) { this.n += by; return this.n; }
  static twice(x) { return x * 2; }
}
function describeValue(v) { return [typeof v, Object.is(v, NaN), Object.is(v, -0), v === undefined]; }
module.exports = { Acc, boom, mutate };
"#;

#[test]
fn the_harness_says_hello_and_loads_exported_and_hidden_functions() {
    let p = Project::new(&[("lib.js", HARNESS_LIB)]);
    let mut h = p.harness();
    let hello = h.hello();
    assert!(hello.ok, "{:?}", hello.error);
    assert_eq!(hello.language, Some(fa_core::Language::JavaScript));
    assert!(hello.runtime.as_deref().unwrap_or("").starts_with(&runtime::node_version(&node()).unwrap()));

    let hidden = h.load("lib.js", "hidden");
    let reply = h.call(hidden, input(vec![json!(41)]));
    assert!(reply.ok && reply.error.is_none(), "{:?}", reply.error);
    assert_eq!(reply.result, Some(json!(42)), "a function that is not exported can be called");
    assert!(reply.raised.is_none() && reply.args_after.is_none() && reply.this_after.is_none());
    assert!(reply.dur_s.is_some_and(|d| d >= 0.0));

    let boom = h.load("lib.js", "boom");
    let reply = h.call(boom, input(vec![]));
    assert!(reply.ok, "a call that throws is still an answer");
    let raised = reply.raised.expect("raised");
    assert_eq!((raised.type_name.as_str(), raised.message.as_str()), ("TypeError", "nope"));
    assert!(reply.result.is_none());

    let mutate = h.load("lib.js", "mutate");
    let reply = h.call(mutate, input(vec![json!([1, 2])]));
    assert_eq!(reply.result, Some(json!(3)));
    assert_eq!(reply.args_after, Some(vec![json!([1, 2, 99])]), "an argument changed in place is reported");

    let again = h.load("lib.js", "hidden");
    assert_eq!(h.call(again, input(vec![json!(1)])).result, Some(json!(2)), "a function can be loaded twice");
    h.bye();
}

#[test]
fn the_harness_keeps_the_users_output_off_the_protocol_channel() {
    let p = Project::new(&[("lib.js", HARNESS_LIB)]);
    let mut h = p.harness();
    h.hello();
    let hidden = h.load("lib.js", "hidden");
    for i in 0..3 {
        let reply = h.call(hidden, input(vec![json!(i)]));
        assert_eq!(reply.result, Some(json!(i + 1)), "every reply is still a clean protocol line");
    }
    let err = h.stderr_text();
    assert!(
        err.contains("user output from hidden") && err.contains("raw stdout write"),
        "the user's text goes to stderr: {err}"
    );
    h.bye();
}

#[test]
fn the_harness_calls_methods_with_this_and_static_methods_and_async_functions() {
    let p = Project::new(&[("lib.js", HARNESS_LIB)]);
    let mut h = p.harness();
    h.hello();
    let inc = h.load("lib.js", "Acc.inc");
    let this = json!({"$t": "object", "class": "Acc", "fields": {"n": 10}});
    let reply = h.call(inc, CaseInput { args: vec![json!(5)], this: Some(this), ..CaseInput::default() });
    assert_eq!(reply.result, Some(json!(15)));
    let after = reply.this_after.expect("this changed");
    assert_eq!(after["fields"]["n"], 15);
    // a second call starts from fresh copies: the input is not carried over
    let again = h.call(
        inc,
        CaseInput {
            args: vec![json!(1)],
            this: Some(json!({"$t": "object", "class": "Acc", "fields": {"n": 0}})),
            ..CaseInput::default()
        },
    );
    assert_eq!(again.result, Some(json!(1)));

    let twice = h.load("lib.js", "Acc.twice");
    let reply = h.call(twice, input(vec![json!({"$t": "float", "v": "NaN"})]));
    assert_eq!(reply.result, Some(json!({"$t": "float", "v": "NaN"})), "NaN comes back as NaN, not null");

    let quick = h.load("lib.js", "quickAsync");
    let reply = h.call(quick, input(vec![json!(21)]));
    assert_eq!(reply.result, Some(json!(42)), "the settled value of an async function");
    assert!(reply.dur_s.unwrap() < 1.0, "a wait of 5 ms runs on the virtual clock: it takes no real time");
    h.bye();
}

#[test]
fn the_harness_passes_special_values_through_in_both_directions() {
    let p = Project::new(&[
        ("lib.js", HARNESS_LIB),
        (
            "echo.js",
            "function echo(v) { return v; }\nfunction shape(v) { return [typeof v, Object.is(v, -0), v instanceof Map, Buffer.isBuffer(v)]; }\n",
        ),
    ]);
    let mut h = p.harness();
    h.hello();
    let echo = h.load("echo.js", "echo");
    let shape = h.load("echo.js", "shape");
    for value in [
        json!({"$t": "float", "v": "-0.0"}),
        json!({"$t": "int", "v": "1180591620717411303424"}),
        json!({"$t": "undefined"}),
        json!({"$t": "set", "v": [3, 1, 2]}),
        json!({"$t": "map", "v": [[1, "a"], ["b", {"$t": "set", "v": []}]]}),
        json!({"$t": "datetime", "v": "2020-01-02T03:04:05.678Z"}),
        json!({"$t": "bytes", "b64": "AQID"}),
        json!("h\u{e9}llo \u{1f44d}"),
        json!("text\rupdate\u{2028}another\u{2029}end"),
        json!(format!("{}\u{2028}end", "界".repeat(22000))),
        json!({"a": [1, {"$t": "float", "v": "Infinity"}]}),
    ] {
        let reply = h.call(echo, input(vec![value.clone()]));
        assert_eq!(reply.result, Some(value.clone()), "{value}");
    }
    let reply = h.call(shape, input(vec![json!({"$t": "map", "v": []})]));
    assert_eq!(reply.result, Some(json!(["object", false, true, false])), "a map arrives as a real Map");
    let reply = h.call(shape, input(vec![json!({"$t": "float", "v": "-0.0"})]));
    assert_eq!(reply.result.unwrap()[1], true, "-0 arrives as -0");
    h.bye();
}

#[test]
fn the_harness_loads_typescript_and_es_modules_and_finds_class_methods() {
    let util = "export class Repo {\n  rows: number[] = [];\n  add(x: number): number { this.rows.push(x); return this.rows.length; }\n}\nfunction secret(n: number): number { return n * 7; }\nexport const answer = (): number => 42;\n";
    let p = Project::new(&[("package.json", r#"{"type":"module"}"#), ("util.ts", util)]);
    let mut h = p.harness();
    h.hello();
    let add = h.load("util.ts", "Repo.add");
    let reply = h.call(
        add,
        CaseInput {
            args: vec![json!(5)],
            this: Some(json!({"$t": "object", "class": "Repo", "fields": {"rows": [1]}})),
            ..CaseInput::default()
        },
    );
    assert_eq!(reply.result, Some(json!(2)));
    assert_eq!(reply.this_after.unwrap()["fields"]["rows"], json!([1, 5]));
    let secret = h.load("util.ts", "secret");
    assert_eq!(h.call(secret, input(vec![json!(6)])).result, Some(json!(42)));
    let answer = h.load("util.ts", "answer");
    assert_eq!(h.call(answer, input(vec![])).result, Some(json!(42)));
    h.bye();
}

#[test]
fn the_harness_refuses_what_it_cannot_load_with_a_plain_message_and_keeps_going() {
    let p = Project::new(&[("lib.js", HARNESS_LIB), ("broken.js", "function f( {\n")]);
    let mut h = p.harness();
    h.hello();
    for (file, name, expect) in [
        ("nope.js", "x", "nope.js"),
        ("lib.js", "doesNotExist", "doesNotExist"),
        ("broken.js", "f", "broken.js"),
        ("lib.js", "Acc.missing", "Acc.missing"),
    ] {
        let reply = h.ask(&HarnessRequest::Load { target: SymbolRef::new(file, name, 0) });
        assert!(!reply.ok, "{file}::{name} cannot load");
        let message = reply.error.expect("an error message");
        assert!(message.contains(expect), "{message}");
        assert!(!message.contains("    at "), "no stack traces in the message: {message}");
    }
    let escape = h.ask(&HarnessRequest::Load { target: SymbolRef::new("../outside.js", "x", 0) });
    assert!(!escape.ok, "a file outside the tree is refused");
    let bad_handle = h.call(77, input(vec![]));
    assert!(!bad_handle.ok && bad_handle.error.is_some());
    let hidden = h.load("lib.js", "hidden");
    assert_eq!(h.call(hidden, input(vec![json!(1)])).result, Some(json!(2)), "the harness is still working");
    h.bye();
}

#[test]
fn the_harness_times_out_a_function_that_never_returns_and_keeps_working() {
    let p = Project::new(&[("lib.js", HARNESS_LIB)]);
    let mut h = p.harness();
    h.hello();
    let spin = h.load("lib.js", "spin");
    let hidden = h.load("lib.js", "hidden");
    let started = std::time::Instant::now();
    let reply = h.call_with(spin, input(vec![]), ReplayMode::Pure, 0.5);
    assert!(!reply.ok, "{reply:?}");
    assert_eq!(reply.error.as_deref(), Some("timeout"));
    assert!(started.elapsed() < Duration::from_secs(10), "a loop in plain code is stopped: {:?}", started.elapsed());
    // handles survive the restart of the worker
    let reply = h.call(hidden, input(vec![json!(1)]));
    assert_eq!(reply.result, Some(json!(2)));
    let reply = h.call_with(spin, input(vec![]), ReplayMode::Pure, 0.3);
    assert_eq!(reply.error.as_deref(), Some("timeout"), "and the same function can time out again");
    h.bye();
}

#[test]
fn the_harness_times_out_async_code_that_never_settles() {
    let p = Project::new(&[("lib.js", HARNESS_LIB)]);
    let mut h = p.harness();
    h.hello();
    let slow = h.load("lib.js", "neverSettles");
    let started = std::time::Instant::now();
    let reply = h.call_with(slow, input(vec![]), ReplayMode::Pure, 0.3);
    assert_eq!(reply.error.as_deref(), Some("timeout"));
    assert!(started.elapsed() < Duration::from_secs(4), "it was stopped after the time given: {:?}", started.elapsed());
    let quick = h.load("lib.js", "quickAsync");
    assert_eq!(h.call(quick, input(vec![json!(2)])).result, Some(json!(4)));
    h.bye();
}

#[test]
fn the_harness_benchmarks_a_call_and_reports_iterations_and_time() {
    let p = Project::new(&[(
        "lib.js",
        "function work(n) { let s = 0; for (let i = 0; i < n; i++) s += i; return s; }\nfunction fill(list) { list.push(1); return list.length; }\n",
    )]);
    let mut h = p.harness();
    h.hello();
    let work = h.load("lib.js", "work");
    let reply = h.ask(&HarnessRequest::Bench {
        handle: work,
        case: input(vec![json!(10000)]),
        mode: ReplayMode::Pure,
        min_time_s: 0.2,
        max_iters: 1_000_000,
    });
    assert!(reply.ok, "{:?}", reply.error);
    let (iters, total) = (reply.iters.unwrap(), reply.total_s.unwrap());
    assert!(iters > 10 && (0.15..5.0).contains(&total), "iters {iters} total {total}");
    let capped = h.ask(&HarnessRequest::Bench {
        handle: work,
        case: input(vec![json!(10)]),
        mode: ReplayMode::Pure,
        min_time_s: 5.0,
        max_iters: 50,
    });
    assert_eq!(capped.iters, Some(50), "max_iters stops it");
    // each iteration starts from a fresh copy: a function that grows its argument always sees the same input
    let fill = h.load("lib.js", "fill");
    let reply = h.ask(&HarnessRequest::Bench {
        handle: fill,
        case: input(vec![json!([])]),
        mode: ReplayMode::Pure,
        min_time_s: 0.05,
        max_iters: 200,
    });
    assert!(reply.ok);
    assert_eq!(h.call(fill, input(vec![json!([])])).result, Some(json!(1)));
    h.bye();
}

#[test]
fn the_harness_replays_recorded_answers_by_kind_and_key_and_says_what_it_refused() {
    let lib = r#"
const { DatabaseSync } = require('node:sqlite');
const db = new DatabaseSync(':memory:');
db.exec('CREATE TABLE users (id INTEGER PRIMARY KEY, name TEXT)');
db.exec("INSERT INTO users VALUES (1, 'ann'), (2, 'bob')");
function stamp(x) { return { t: Date.now(), x }; }
function nameOf(id) { return db.prepare('SELECT name FROM users WHERE id = ?').get(id); }
function both(id) { return { who: nameOf(id), t: Date.now() }; }
module.exports = { stamp, nameOf, both };
"#;
    let run = "const l = require('./lib.cjs'); l.stamp(1); l.nameOf(2); l.both(1);";
    let p = Project::new(&[("lib.cjs", lib), ("run.cjs", run)]);
    let mut spec = capture_spec(&p, &[("lib.cjs", "stamp"), ("lib.cjs", "nameOf"), ("lib.cjs", "both")], 20);
    spec.edge_cases = false;
    assert_eq!(p.run(&spec, &["run.cjs"]).code, Some(0));
    let cases = p.cases(&spec);
    let stamp = recorded(&cases, "lib.cjs::stamp")[0].clone();
    let name_of = recorded(&cases, "lib.cjs::nameOf")[0].clone();
    let both = recorded(&cases, "lib.cjs::both")[0].clone();
    assert!(stamp.effects.is_empty(), "the clock is not an effect any more: {:?}", stamp.effects);
    assert_eq!(both.effects.len(), 1, "{:?}", both.effects);

    let mut h = p.harness();
    h.hello();
    let replay = |h: &mut Harness, case: &Case, effects: Vec<fa_core::capture::Effect>| {
        let handle = h.load("lib.cjs", case.target.rsplit("::").next().unwrap());
        let ci = CaseInput { effects, ..case.input(0) };
        h.call_with(handle, ci, ReplayMode::Stubbed, 20.0)
    };
    // the clock stands where the call started, so the answer does not depend on when it is replayed
    let ok = replay(&mut h, &stamp, vec![]);
    assert_eq!((ok.effects_ok, ok.refused.len()), (Some(true), 0), "{ok:?}");
    assert_eq!(ok.result.unwrap()["t"], json!(stamp.at_ms), "the clock was pinned at the start of the recorded call");
    // the database answer comes from the recording
    let ok = replay(&mut h, &name_of, name_of.effects.clone());
    assert_eq!((ok.effects_ok, ok.result.clone()), (Some(true), name_of.result.clone()), "{ok:?}");
    let ok = replay(&mut h, &both, both.effects.clone());
    assert_eq!((ok.effects_ok, ok.effects_unused.len()), (Some(true), 0), "{ok:?}");

    // a database in memory is the program's own: with no recording the real one answers, and nothing is refused
    let none = replay(&mut h, &both, vec![]);
    assert_eq!((none.effects_ok, none.refused.len()), (Some(true), 0), "{none:?}");
    assert_eq!(field(none.result.as_ref().unwrap(), "who")["name"], "ann");
    // more recordings than the call asked for: the call is fine, and the extra one is listed by position
    let mut extra = name_of.effects.clone();
    extra.push(name_of.effects[0].clone());
    let reply = replay(&mut h, &name_of, extra);
    assert_eq!((reply.effects_ok, reply.effects_unused.clone()), (Some(true), vec![1]), "{reply:?}");
    // a different query than the one recorded
    let mut other = name_of.effects.clone();
    other[0].key = "SELECT * FROM something_else".into();
    let reply = replay(&mut h, &name_of, other);
    assert_eq!((reply.effects_ok, reply.effects_unused.clone()), (Some(true), vec![0]), "{reply:?}");
    assert_eq!(
        reply.result.unwrap()["name"],
        "bob",
        "the recording was for another question: the real database answered"
    );
    // A literal and a bound parameter can have the same normalized SQL key.
    let mut changed = name_of.effects.clone();
    changed[0].request["sql"] = json!("SELECT name FROM users WHERE id = 1");
    let reply = replay(&mut h, &name_of, changed);
    assert_eq!(reply.effects_unused, vec![0], "{reply:?}");
    assert_eq!(reply.result.unwrap()["name"], "bob");
    // pure mode asks the real database and says whether anything was refused
    let handle = h.load("lib.cjs", "nameOf");
    let pure = h.call(handle, input(vec![json!(1)]));
    assert_eq!(pure.effects_ok, Some(true));
    assert_eq!(pure.result.unwrap()["name"], "ann", "pure mode really asks the database");
    h.bye();
}

// ------------------------------------------------------------------ other database packages, http, imports, the loader fallback

/// Small stand-ins for the database packages, laid out like the real ones so the probe finds them by path.
pub(crate) fn fake_packages() -> Vec<(&'static str, &'static str)> {
    vec![
        ("node_modules/better-sqlite3/package.json", r#"{"name":"better-sqlite3","main":"lib/index.js"}"#),
        (
            "node_modules/better-sqlite3/lib/index.js",
            "class Statement { constructor(sql) { this.source = sql; } run(...p) { return { changes: 1 }; } get(...p) { return { id: p[0] }; } all(...p) { return [{ id: p[0] }]; } *iterate(...p) { yield { id: p[0] }; } }\nclass Database { exec(sql) { return this; } prepare(sql) { return new Statement(sql); } }\nmodule.exports = Database;\n",
        ),
        ("node_modules/pg/package.json", r#"{"name":"pg","main":"lib/index.js"}"#),
        (
            "node_modules/pg/lib/index.js",
            "class Client { async query(text, values) { await new Promise((r) => setTimeout(r, 2)); return { rows: [{ n: 1 }] }; } }\nmodule.exports = { Client };\n",
        ),
        ("node_modules/mysql2/package.json", r#"{"name":"mysql2","main":"index.js"}"#),
        (
            "node_modules/mysql2/index.js",
            "class Connection { query(sql, values, cb) { if (typeof values === 'function') cb = values; setTimeout(() => cb(null, [{ n: 1 }]), 2); } execute(sql, values, cb) { setTimeout(() => cb(null, [{ n: 2 }]), 2); } }\nmodule.exports = { Connection };\n",
        ),
    ]
}

#[test]
fn profile_times_better_sqlite3_pg_and_mysql2_queries_by_shape() {
    let app = r#"
const Database = require('better-sqlite3');
const { Client } = require('pg');
const { Connection } = require('mysql2');
async function main() {
  const db = new Database(':memory:');
  for (let i = 0; i < 7; i++) db.prepare('SELECT * FROM t WHERE id = ' + i).get();
  db.prepare('INSERT INTO t VALUES (?)').run(1);
  const client = new Client();
  for (let i = 0; i < 5; i++) await client.query('SELECT name FROM users WHERE id = $1', [i]);
  const conn = new Connection();
  for (let i = 0; i < 3; i++) await new Promise((res) => conn.query('SELECT * FROM orders WHERE user_id = ' + i, (e, rows) => res(rows)));
  await new Promise((res) => conn.execute('DELETE FROM orders WHERE id = ?', [4], res));
}
main();
"#;
    let mut files = fake_packages();
    files.push(("app.js", app));
    let p = Project::new(&files);
    let spec = p.spec(ProbeMode::Profile);
    let out = p.run(&spec, &["app.js"]);
    assert_eq!(out.code, Some(0), "{}", out.stderr);
    let report = p.report(&spec);
    let find = |key: &str| {
        report
            .io
            .iter()
            .find(|g| g.key == key)
            .unwrap_or_else(|| panic!("no group {key}: {:?}", report.io.iter().map(|g| &g.key).collect::<Vec<_>>()))
            .clone()
    };
    let sqlite = find("SELECT * FROM t WHERE id = ?");
    assert_eq!(
        (sqlite.count, sqlite.site_name.as_deref(), sqlite.site_file.as_deref()),
        (7, Some("main"), Some("app.js"))
    );
    assert_eq!(find("INSERT INTO t VALUES (?)").count, 1);
    let pg = find("SELECT name FROM users WHERE id = $1");
    assert_eq!(pg.count, 5);
    assert!(pg.total_s >= 0.005, "an awaited query is timed to its end: {}", pg.total_s);
    assert_eq!(find("SELECT * FROM orders WHERE user_id = ?").count, 3);
    assert_eq!(find("DELETE FROM orders WHERE id = ?").count, 1);
    assert!(report.io.iter().all(|g| g.kind == fa_core::profile::IoKind::Sql));
    // the packages are named, not counted as project code
    assert!(
        report.imports.iter().any(|i| i.module == "pg" && !i.project && i.package.as_deref() == Some("pg")),
        "{:?}",
        report.imports
    );
}

#[test]
fn profile_reports_node_http_clients_by_route() {
    let app = r#"
const http = require('node:http');
const server = http.createServer((req, res) => res.end('ok')).listen(0, () => {
  const port = server.address().port;
  let left = 3;
  const next = () => {
    if (left-- === 0) { server.close(); return; }
    http.get({ host: '127.0.0.1', port, path: '/users/' + (10 + left) + '/profile' }, (res) => { res.resume(); res.on('end', next); });
  };
  next();
});
"#;
    let p = Project::new(&[("app.js", app)]);
    let spec = p.spec(ProbeMode::Profile);
    let out = p.run(&spec, &["app.js"]);
    assert_eq!(out.code, Some(0), "{}", out.stderr);
    let report = p.report(&spec);
    let get = report
        .io
        .iter()
        .find(|g| g.kind == fa_core::profile::IoKind::Http)
        .unwrap_or_else(|| panic!("{:?}", report.io));
    assert!(get.key.starts_with("GET http://127.0.0.1:") && get.key.ends_with("/users/:id/profile"), "{}", get.key);
    assert_eq!(get.count, 3);
}

#[test]
fn profile_times_imports_of_commonjs_files_and_packages() {
    let p = Project::new(&[
        (
            "app.js",
            "const a = require('./a');\nconst fs = require('node:fs');\nconst dep = require('slowdep');\nconsole.log(a.n, typeof dep);\n",
        ),
        (
            "a.js",
            "const b = require('./b');\nlet s = 0; for (let i = 0; i < 2e6; i++) s += i;\nmodule.exports = { n: s > 0 ? b.n : 0 };\n",
        ),
        ("b.js", "module.exports = { n: 5 };\n"),
        ("node_modules/slowdep/package.json", r#"{"name":"slowdep","main":"index.js"}"#),
        (
            "node_modules/slowdep/index.js",
            "let s = 0; for (let i = 0; i < 3e6; i++) s += i;\nmodule.exports = { s };\n",
        ),
    ]);
    let spec = p.spec(ProbeMode::Profile);
    let out = p.run(&spec, &["app.js"]);
    assert_eq!(out.stdout.trim(), "5 object", "{}", out.stderr);
    let report = p.report(&spec);
    let imp = |module: &str| {
        report
            .imports
            .iter()
            .find(|i| i.module == module)
            .unwrap_or_else(|| {
                panic!("no import {module}: {:?}", report.imports.iter().map(|i| &i.module).collect::<Vec<_>>())
            })
            .clone()
    };
    let a = imp("a.js");
    assert!(a.project && a.file.as_deref() == Some("a.js") && a.imported_by.as_deref() == Some("app.js"));
    assert!(a.total_s > a.self_s && a.self_s > 0.0, "a's time includes b but its own part is separate: {a:?}");
    let b = imp("b.js");
    assert_eq!(b.imported_by.as_deref(), Some("a.js"), "who pulled it in");
    let dep = imp("slowdep");
    assert!(!dep.project && dep.package.as_deref() == Some("slowdep") && dep.total_s > 0.0);
    assert!(report.imports.iter().any(|i| i.module == "node:fs" || i.module == "fs"), "a builtin is listed once");
    assert_eq!(
        report.imports.iter().filter(|i| i.module == "b.js").count(),
        1,
        "a cached require is not an import again"
    );
}

#[test]
fn the_loader_fallback_works_when_module_hooks_are_not_used() {
    let util = "export function twice(n: number): number { return n * 2; }\nexport class Box { v = 1; grow(): number { this.v += 1; return this.v; } }\n";
    let main = "import { twice, Box } from './util.ts';\nconst b = new Box();\nb.grow();\nconsole.log(twice(4));\n";
    let p = Project::new(&[("package.json", r#"{"type":"module"}"#), ("util.ts", util), ("main.ts", main)]);
    let mut spec = capture_spec(&p, &[("util.ts", "twice"), ("util.ts", "Box.grow")], 10);
    spec.edge_cases = false;
    let out = p.run_with(&spec, &["main.ts"], &[("FAST_ANYTHING_NODE_LOADER", "register")]);
    assert_eq!(out.stdout.trim(), "8", "{}", out.stderr);
    let cases = p.cases(&spec);
    assert_eq!(recorded(&cases, "util.ts::twice").len(), 1, "{cases:?}");
    assert_eq!(recorded(&cases, "util.ts::Box.grow").len(), 1);
}

#[test]
fn capture_records_node_http_answers_and_replays_them_without_a_server() {
    let lib = r#"
const http = require('node:http');
function getJson(url) {
  return new Promise((resolve, reject) => {
    http.get(url, (res) => { let body = ''; res.on('data', (c) => (body += c)); res.on('end', () => resolve({ status: res.statusCode, body })); }).on('error', reject);
  });
}
async function viaFetch(url) { const r = await fetch(url); return { status: r.status, text: await r.text() }; }
module.exports = { getJson, viaFetch };
"#;
    let run = r#"
const http = require('node:http');
const { getJson, viaFetch } = require('./lib.cjs');
const server = http.createServer((req, res) => { res.statusCode = 201; res.end('answer for ' + req.url); }).listen(0, async () => {
  const base = 'http://127.0.0.1:' + server.address().port;
  console.log(JSON.stringify(await getJson(base + '/a/1')));
  console.log(JSON.stringify(await viaFetch(base + '/b/2')));
  server.close();
});
"#;
    let p = Project::new(&[("lib.cjs", lib), ("run.cjs", run)]);
    let mut spec = capture_spec(&p, &[("lib.cjs", "getJson"), ("lib.cjs", "viaFetch")], 10);
    spec.edge_cases = false;
    let out = p.run(&spec, &["run.cjs"]);
    assert_eq!(out.code, Some(0), "{}", out.stderr);
    let cases = p.cases(&spec);
    let get = recorded(&cases, "lib.cjs::getJson")[0].clone();
    let fetched = recorded(&cases, "lib.cjs::viaFetch")[0].clone();
    assert_eq!(get.effects.len(), 1);
    assert_eq!(get.effects[0].kind, "http");
    assert!(get.effects[0].key.ends_with("/a/:id") || get.effects[0].key.contains("/a/"), "{}", get.effects[0].key);
    let body = field(get.result.as_ref().unwrap(), "body");
    assert!(body.as_str().unwrap().starts_with("answer for /a/1"), "{body}");
    assert_eq!(fetched.effects[0].kind, "http");

    // nothing listens any more: the recorded answers are enough
    let mut h = p.harness();
    h.hello();
    for case in [&get, &fetched] {
        let handle = h.load("lib.cjs", case.target.rsplit("::").next().unwrap());
        let ci = CaseInput { args: case.args.clone(), effects: case.effects.clone(), ..CaseInput::default() };
        let reply = h.call_with(handle, ci, ReplayMode::Stubbed, 20.0);
        assert_eq!(reply.effects_ok, Some(true), "{reply:?}");
        assert_eq!(reply.result, case.result, "{}", case.target);
    }
    h.bye();
}

#[test]
fn http_replay_checks_every_buffer_and_chunk_without_storing_the_request_body() {
    let lib = r#"
const http = require('node:http');
async function binary(url, body) {
  const r = await fetch(url, { method: 'POST', body: Buffer.from(body) });
  return r.text();
}
function chunks(url, body) {
  return new Promise((resolve, reject) => {
    const req = http.request(url, { method: 'POST' }, res => {
      let text = '';
      res.on('data', data => { text += data; });
      res.on('end', () => resolve(text));
    });
    req.on('error', reject);
    req.write(Buffer.from(body.slice(0, 3)));
    req.write(body.slice(3, 5));
    req.end(body.slice(5));
  });
}
module.exports = { binary, chunks };
"#;
    let run = r#"
const { binary, chunks } = require('./lib.cjs');
const server = require('node:http').createServer((req, res) => {
  let body = '';
  req.on('data', data => { body += data; });
  req.on('end', () => res.end(String(body.length)));
}).listen(0, '127.0.0.1', async () => {
  const url = 'http://127.0.0.1:' + server.address().port + '/orders/8?active=1';
  await binary(url, 'alpha123');
  await chunks(url, 'alpha123');
  server.close();
});
"#;
    let p = Project::new(&[("lib.cjs", lib), ("run.cjs", run)]);
    let mut spec = capture_spec(&p, &[("lib.cjs", "binary"), ("lib.cjs", "chunks")], 10);
    spec.edge_cases = false;
    let out = p.run(&spec, &["run.cjs"]);
    assert_eq!(out.code, Some(0), "{}", out.stderr);
    let cases = p.cases(&spec);
    let mut h = p.harness();
    h.hello();
    for target in ["binary", "chunks"] {
        let case = recorded(&cases, &format!("lib.cjs::{target}"))[0].clone();
        assert_eq!(case.effects.len(), 1, "{case:?}");
        let req = &case.effects[0].request;
        assert!(!req.to_string().contains("alpha123"));
        assert_eq!(req["bodySha256"].as_str().map(str::len), Some(64), "{req}");
        let handle = h.load("lib.cjs", target);
        let reply = h.call_with(handle, case.input(0), ReplayMode::Stubbed, 20.0);
        assert_eq!((reply.effects_ok, reply.result.clone()), (Some(true), Some(json!("8"))), "{target}: {reply:?}");
        for replacement in ["omega123", "alpha124"] {
            let mut changed = case.input(0);
            changed.args[1] = json!(replacement);
            let reply = h.call_with(handle, changed, ReplayMode::Stubbed, 20.0);
            assert_eq!(reply.effects_ok, Some(false), "{target}: {reply:?}");
            assert_eq!(reply.effects_unused, vec![0]);
        }
    }
    h.bye();
}

#[test]
fn capture_and_replay_handle_file_reads_and_promises_and_callbacks() {
    let lib = r#"
const fs = require('node:fs');
async function readAsync(p) { return (await fs.promises.readFile(p, 'utf8')).toUpperCase(); }
function readCb(p) { return new Promise((res, rej) => fs.readFile(p, 'utf8', (e, d) => (e ? rej(e) : res(d.length)))); }
function readBin(p) { return fs.readFileSync(p).length; }
module.exports = { readAsync, readCb, readBin };
"#;
    let run = "const l = require('./lib.cjs');\n(async () => { await l.readAsync('data.txt'); await l.readCb('data.txt'); l.readBin('data.txt'); })();\n";
    let p = Project::new(&[("lib.cjs", lib), ("run.cjs", run), ("data.txt", "hello world")]);
    let mut spec = capture_spec(&p, &[("lib.cjs", "readAsync"), ("lib.cjs", "readCb"), ("lib.cjs", "readBin")], 10);
    spec.edge_cases = false;
    assert_eq!(p.run(&spec, &["run.cjs"]).code, Some(0));
    let cases = p.cases(&spec);
    // remove the file: replay must not need it
    std::fs::remove_file(p.root.join("data.txt")).unwrap();
    let mut h = p.harness();
    h.hello();
    for name in ["readAsync", "readCb", "readBin"] {
        let case = recorded(&cases, &format!("lib.cjs::{name}"))[0].clone();
        assert_eq!(case.effects.len(), 1, "{name}: {:?}", case.effects);
        assert_eq!(case.effects[0].kind, "file-read");
        let handle = h.load("lib.cjs", name);
        let ci = CaseInput { args: case.args.clone(), effects: case.effects.clone(), ..CaseInput::default() };
        let reply = h.call_with(handle, ci, ReplayMode::Stubbed, 20.0);
        assert_eq!((reply.effects_ok, &reply.result), (Some(true), &case.result), "{name}: {reply:?}");
    }
    h.bye();
}

#[test]
fn typescript_that_node_cannot_strip_fails_with_a_message_not_a_hang() {
    // an enum needs a build step: the probe must neither hide nor swallow node's own message
    let p = Project::new(&[
        ("package.json", r#"{"type":"module"}"#),
        ("bad.ts", "export enum Color { Red }\nconsole.log(Color.Red);\n"),
    ]);
    let spec = p.spec(ProbeMode::Profile);
    let out = p.run(&spec, &["bad.ts"]);
    let alone = Command::new(node()).arg("bad.ts").current_dir(&p.root).output().unwrap();
    assert_eq!(out.code, alone.status.code(), "the same exit code as without the probe");
    assert_eq!(out.stdout.trim(), String::from_utf8_lossy(&alone.stdout).trim());
}

#[test]
fn the_probe_never_breaks_a_program_that_uses_unusual_syntax() {
    let src = "#!/usr/bin/env node\n'use strict';\nconst { a, b } = { a: 1, b: 2 };\nasync function* agen() { yield 1; }\nclass K { static #p = 3; #q = 4; get q() { return this.#q; } static p() { return K.#p; } }\nconst re = /\\/\\*|\\/\\//;\nconst t = `x ${a} // not a comment ${`nested ${b}`}`;\nlabel: for (const i of [1]) { break label; }\nconsole.log(t, new K().q, K.p(), re.test('//'));\n";
    let p = Project::new(&[("odd.js", src)]);
    let mut spec = capture_spec(&p, &[("odd.js", "K.p"), ("odd.js", "agen")], 5);
    spec.edge_cases = false;
    let out = p.run(&spec, &["odd.js"]);
    assert_eq!(out.code, Some(0), "{}", out.stderr);
    assert_eq!(out.stdout.trim(), "x 1 // not a comment nested 2 4 3 true");
}

// ------------------------------------------------------------------ fixes after review

/// The same small program in three flavours: calls made at the top of the module that defines the targets.
fn script_with_top_level_calls(flavour: &str) -> (String, String) {
    let (decl, strict, shebang) = match flavour {
        "cjs" => ("", "\"use strict\";\n", ""),
        "esm" => ("", "", "#!/usr/bin/env node\n"),
        _ => (": number", "", ""),
    };
    let arg = if flavour == "ts" { ": number" } else { "" };
    let name = match flavour {
        "cjs" => "main.js",
        "esm" => "main.mjs",
        _ => "main.ts",
    };
    let text = format!(
        r#"{shebang}{strict}function hot(n{arg}){decl} {{ let s = 0; for (let i = 0; i < n; i++) s += i; return s; }}
const twice = (x{arg}){decl} => x * 2;
class Box {{
  n{decl_field} = 0;
  add(k{arg}){decl} {{ this.n += k; return this.n; }}
}}
const b = new Box();
console.log(early(1));
function early(x{arg}){decl} {{ return hot(x + 1); }}
hot(10);
hot(20);
for (let i = 0; i < 5; i++) hot(i);
twice(3);
twice(4);
b.add(2);
b.add(3);
function later(){decl} {{ return hot(99); }}
later();
"#,
        decl_field = if flavour == "ts" { ": number" } else { "" },
    );
    (name.to_string(), text)
}

#[test]
fn census_gives_up_on_inputs_too_large_to_compare_and_still_counts_the_calls() {
    let run = "const { visit } = require('./tree.cjs');\n\
               const tree = Array.from({ length: 64 }, (_, i) => Array.from({ length: 64 }, (_, j) => [i, j, i + j]));\n\
               for (let i = 0; i < 4000; i++) visit(tree, i);\n";
    let p = Project::new(&[
        ("big.cjs", run),
        ("tree.cjs", "function visit(tree, i) { return i; }\nmodule.exports = { visit };\n"),
    ]);
    let mut spec = p.spec(ProbeMode::Census);
    spec.targets = vec![p.target("tree.cjs", "visit")];
    let out = p.run(&spec, &["big.cjs"]);
    assert_eq!(out.code, Some(0), "{}", out.stderr);
    let report = p.report(&spec);
    let visit = function(&report, "tree.cjs", "visit");
    assert_eq!((visit.calls, visit.distinct_args), (Some(4000), None));
    assert!(report.notes.iter().any(|n| n.contains("too large to compare")), "{:?}", report.notes);
}

#[test]
fn census_tells_the_objects_of_a_method_apart_and_leaves_the_functions_as_they_were() {
    let lib = r#"
class Point {
  constructor(x) { this.x = x; }
  scale(by) { this.x *= by; return this; }
  length() { return Math.abs(this.x); }
  get twice() { return this.x * 2; }
}
function Old(x) { if (!(this instanceof Old)) return new Old(x); this.x = x; this.made = new.target === Old; }
Old.prototype.read = function (a, b = 1) { return this.x + a + b; };
function keeps(x) { keeps.seen = (keeps.seen || 0) + 1; return keeps.seen + x; }
function count(...all) { return arguments.length + all.length; }
function outer(x) { const inner = (y) => y + 1; return inner(x); }
module.exports = { Point, Old, keeps, count, outer };
"#;
    let run = r#"
const { Point, Old, keeps, count, outer } = require('./lib.cjs');
let sum = 0;
for (let i = 0; i < 40; i++) sum += new Point(i % 10).scale(2).length() + new Point(1).twice;
for (let i = 0; i < 6; i++) { const o = i % 2 ? Old(3) : new Old(3); sum += o.read(1) + (o instanceof Old) + o.made; }
class Child extends Old {}
console.log(sum, keeps(1) + keeps(1), count(1, 2, 3), outer(1), new Child(4) instanceof Child, new Child(4).read(0));
console.log(Old.name, Old.length, Old.prototype.read.length, Point.prototype.scale.name, 'prototype' in Point.prototype.scale);
"#;
    let p = Project::new(&[("lib.cjs", lib), ("run.cjs", run)]);
    let mut spec = p.spec(ProbeMode::Census);
    let names =
        ["Point.scale", "Point.length", "Point.twice", "Old", "Old.read", "keeps", "count", "outer.<locals>.inner"];
    spec.targets = names.iter().map(|n| p.target("lib.cjs", n)).collect();
    let plain = p.run(&p.spec(ProbeMode::Profile), &["run.cjs"]);
    let out = p.run(&spec, &["run.cjs"]);
    assert_eq!((out.code, &out.stdout), (Some(0), &plain.stdout), "{}", out.stderr);
    let report = p.report(&spec);
    let seen = |name: &str| {
        let f = function(&report, "lib.cjs", name);
        (f.calls, f.distinct_args)
    };
    assert_eq!(seen("Point.scale"), (Some(40), Some(10)), "one argument, ten different points");
    assert_eq!(seen("Point.length"), (Some(40), Some(10)), "a method may be called like a field of functions");
    assert_eq!(seen("Point.twice"), (Some(40), Some(1)));
    assert_eq!(seen("Old.read").0, Some(7));
    assert_eq!((seen("keeps"), seen("count")), ((Some(2), Some(1)), (Some(1), Some(1))));
    assert_eq!(seen("outer.<locals>.inner"), (None, None), "a function that cannot be watched has no count");
    let about = report.notes.iter().filter(|n| n.contains("inner")).count();
    assert_eq!(about, 1, "said once: {:?}", report.notes);
}

#[test]
fn census_and_capture_see_calls_made_while_the_targets_own_module_is_still_running() {
    for flavour in ["cjs", "esm", "ts"] {
        let (name, text) = script_with_top_level_calls(flavour);
        let mut files = vec![(name.as_str(), text.as_str())];
        if flavour != "cjs" {
            files.push(("package.json", r#"{"type":"module"}"#));
        }
        let p = Project::new(&files);
        let targets = [
            (name.as_str(), "hot"),
            (name.as_str(), "twice"),
            (name.as_str(), "Box.add"),
            (name.as_str(), "early"),
            (name.as_str(), "later"),
        ];
        let want = [9u64, 2, 2, 1, 1];

        let mut census = p.spec(ProbeMode::Census);
        census.targets = targets.iter().map(|(f, n)| p.target(f, n)).collect();
        let out = p.run(&census, &[&name]);
        assert_eq!(out.code, Some(0), "{flavour}: {}", out.stderr);
        assert_eq!(out.stdout.trim(), "1", "{flavour}: the program still prints what it printed");
        let report = p.report(&census);
        for ((_, n), calls) in targets.iter().zip(want) {
            assert_eq!(function(&report, &name, n).calls, Some(calls), "{flavour}: census of {n}: {:?}", report.notes);
        }
        assert!(report.notes.iter().all(|n| !n.contains("finished loading")), "{flavour}: {:?}", report.notes);

        let mut capture = capture_spec(&p, &targets, 100);
        capture.edge_cases = false;
        let out = p.run(&capture, &[&name]);
        assert_eq!(out.code, Some(0), "{flavour}: {}", out.stderr);
        let cases = p.cases(&capture);
        for ((_, n), calls) in targets.iter().zip(want) {
            assert_eq!(recorded(&cases, &format!("{name}::{n}")).len() as u64, calls, "{flavour}: cases of {n}");
        }
        let first_hot = &recorded(&cases, &format!("{name}::hot"))[0];
        assert_eq!(
            (first_hot.args.clone(), first_hot.result.clone()),
            (vec![json!(2)], Some(json!(1))),
            "{flavour}: the first call made by early()"
        );
        let adds = recorded(&cases, &format!("{name}::Box.add"));
        assert_eq!(adds[1].result, Some(json!(5)), "{flavour}");
    }
}

#[test]
fn targets_that_are_not_top_level_names_are_watched_through_module_exports() {
    let p = Project::new(&[
        (
            "lib.js",
            "exports.sq = function sq(x) { return x * x; };\nmodule.exports.cube = function (x) { return x * x * x; };\n",
        ),
        ("lib2.js", "module.exports = { half: function (x) { return x / 2; }, inc(x) { return x + 1; } };\n"),
        ("lib3.js", "module.exports = function named(x) { return x + 100; };\n"),
        (
            "main.js",
            "const a = require('./lib.js'), b = require('./lib2.js'), c = require('./lib3.js');\nconsole.log(a.sq(3), a.cube(2), b.half(5), b.inc(1), c(1), a.sq(4));\n",
        ),
    ]);
    let targets = [("lib.js", "sq"), ("lib.js", "cube"), ("lib2.js", "half"), ("lib2.js", "inc"), ("lib3.js", "named")];
    let mut spec = capture_spec(&p, &targets, 10);
    spec.edge_cases = false;
    let out = p.run(&spec, &["main.js"]);
    assert_eq!(out.stdout.trim(), "9 8 2.5 2 101 16", "{}", out.stderr);
    let report = p.report(&spec);
    assert!(report.notes.iter().all(|n| !n.contains("could not be watched")), "{:?}", report.notes);
    let cases = p.cases(&spec);
    assert_eq!(recorded(&cases, "lib.js::sq").len(), 2);
    assert_eq!(recorded(&cases, "lib.js::cube")[0].result, Some(json!(8)));
    assert_eq!(recorded(&cases, "lib2.js::half")[0].result, Some(json!(2.5)));
    assert_eq!(recorded(&cases, "lib2.js::inc")[0].args, vec![json!(1)]);
    assert_eq!(recorded(&cases, "lib3.js::named")[0].result, Some(json!(101)), "module.exports = function name()");
    // what really is nowhere is still reported
    let q = Project::new(&[
        ("lib.js", "exports.sq = function sq(x) { return x * x; };\n"),
        ("main.js", "require('./lib.js').sq(2);"),
    ]);
    let mut missing = capture_spec(&q, &[("lib.js", "nothere")], 10);
    missing.edge_cases = false;
    q.run(&missing, &["main.js"]);
    assert!(
        q.report(&missing).notes.iter().any(|n| n.contains("nothere") && n.contains("could not be watched")),
        "{:?}",
        q.report(&missing).notes
    );
}

const EDGE_LIB: &str = r#"
const fs = require('fs');
const path = require('path');
let counter = 0;
function save(name, text) { fs.writeFileSync(path.join(__dirname, 'written-' + name.length + '.txt'), text); return name.length; }
function bump(n) { counter += n; return counter; }
function logIt(s) { console.log('log:' + s); return s.length; }
function pure(s) { return s.length; }
function count() { return counter; }
module.exports = { save, bump, logIt, pure, count };
"#;

#[test]
fn edge_cases_never_run_in_the_users_process_and_skip_functions_that_write_files() {
    let run = "const l = require('./lib.js');\nl.save('ab', 'x'); l.save('cde', 'y'); l.bump(1); l.bump(2); l.logIt('hi'); l.pure('abc');\nprocess.on('exit', () => console.log('counter at exit', l.count()));\n";
    let p = Project::new(&[("lib.js", EDGE_LIB), ("run.js", run)]);
    let spec = capture_spec(&p, &[("lib.js", "save"), ("lib.js", "bump"), ("lib.js", "logIt"), ("lib.js", "pure")], 20);
    let out = p.run(&spec, &["run.js"]);
    assert_eq!(out.code, Some(0), "{}", out.stderr);
    assert!(
        out.stdout.contains("counter at exit 3"),
        "invented inputs did not reach the program's own state: {}",
        out.stdout
    );
    assert!(
        !out.stdout.contains("log:\u{e9}") && !out.stdout.contains("log: "),
        "and printed nothing of their own: {}",
        out.stdout
    );
    let mut written: Vec<String> = std::fs::read_dir(&p.root)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with("written-"))
        .collect();
    written.sort();
    assert_eq!(written, vec!["written-2.txt", "written-3.txt"], "only the two files the workload itself wrote");
    let cases = p.cases(&spec);
    assert!(
        cases.iter().all(|c| !(c.target == "lib.js::save" && c.origin == CaseOrigin::Edge)),
        "a function that writes files gets no edge cases"
    );
    assert!(
        cases.iter().any(|c| c.target == "lib.js::pure" && c.origin == CaseOrigin::Edge && c.args == vec![json!("")]),
        "a function that touches nothing does"
    );
    let notes = p.report(&spec).notes.join("\n");
    assert!(notes.contains("lib.js::save") && notes.contains("file-write"), "{notes}");
}

#[test]
fn the_edge_cases_helper_cannot_write_files_start_programs_or_open_sockets() {
    let lib = r#"
const fs = require('fs');
function save(x) { fs.writeFileSync('blocked.txt', 'x'); return x; }
function mk() { fs.mkdirSync('blocked-dir'); return 1; }
function run() { return require('child_process').execSync('echo hi').toString(); }
function readOnly() { return fs.readFileSync(__filename, 'utf8').length > 0; }
module.exports = { save, mk, run, readOnly };
"#;
    let p = Project::new(&[("lib.js", lib)]);
    let mut h = p.harness_with_env(&[("FAST_PROBE_EDGE_SANDBOX", "1")]);
    h.hello();
    for name in ["save", "mk", "run"] {
        let handle = h.load("lib.js", name);
        let reply = h.call(handle, input(vec![json!(1)]));
        let raised = reply.raised.clone().unwrap_or_else(|| panic!("{name} was allowed: {reply:?}"));
        assert!(raised.message.contains("not allowed"), "{name}: {}", raised.message);
    }
    let read = h.load("lib.js", "readOnly");
    assert_eq!(h.call(read, input(vec![])).result, Some(json!(true)), "reading stays possible");
    assert!(!p.root.join("blocked.txt").exists() && !p.root.join("blocked-dir").exists());
    h.bye();
}

#[test]
fn a_harness_whose_code_crashed_after_its_reply_starts_a_fresh_worker_instead_of_blaming_the_next_call() {
    let lib = r#"
function add(a, b) { return a + b; }
function lateThrow() { setImmediate(() => { throw new Error('late crash'); }); return 1; }
function floating() { Promise.reject(new Error('floating rejection')); return 2; }
function exitsLater() { setImmediate(() => process.exit(3)); return 3; }
module.exports = { add, lateThrow, floating, exitsLater };
"#;
    let p = Project::new(&[("lib.js", lib), ("other.js", "module.exports = { id: (x) => x };")]);
    let mut h = p.harness();
    h.hello();
    let add = h.load("lib.js", "add");
    for (name, want) in [("lateThrow", 1), ("floating", 2), ("exitsLater", 3)] {
        let bad = h.load("lib.js", name);
        assert_eq!(h.call(bad, input(vec![])).result, Some(json!(want)), "{name} itself answers");
        std::thread::sleep(Duration::from_millis(400));
        let started = std::time::Instant::now();
        let reply = h.call_with(add, input(vec![json!(1), json!(2)]), ReplayMode::Pure, 5.0);
        assert_eq!(reply.result, Some(json!(3)), "after {name} crashed the worker: {reply:?}");
        assert!(started.elapsed() < Duration::from_secs(4), "{name}: the call waited for a worker that was gone");
        // and a load after a crash is served too (it used to hang)
        let bad = h.load("lib.js", name);
        let again = h.call(bad, input(vec![]));
        assert_eq!(again.result, Some(json!(want)), "{name} answers in the fresh worker too: {again:?}");
        std::thread::sleep(Duration::from_millis(400));
        let other = h.load("other.js", "id");
        assert_eq!(h.call(other, input(vec![json!(7)])).result, Some(json!(7)), "{name}");
    }
    let err = h.stderr_text();
    assert!(
        err.contains("late crash") && err.contains("stopped after its last answer"),
        "the stray crash is reported on stderr: {err}"
    );
    h.bye();
}

#[test]
fn a_file_that_never_finishes_loading_times_out_and_the_harness_goes_on() {
    let p = Project::new(&[("spin.js", "for (;;) {}"), ("ok.js", "exports.one = () => 1;")]);
    let mut h = p.harness_with_env(&[("FAST_HARNESS_LOAD_TIMEOUT_S", "1")]);
    h.hello();
    let reply = h.ask(&HarnessRequest::Load { target: SymbolRef::new("spin.js", "x", 0) });
    assert!(!reply.ok && reply.error.as_deref().is_some_and(|e| e.contains("timeout")), "{reply:?}");
    let one = h.load("ok.js", "one");
    assert_eq!(h.call(one, input(vec![])).result, Some(json!(1)));
    h.bye();
}

#[test]
fn case_ids_are_unique_across_processes_and_threads() {
    let lib = "exports.sq = function sq(x) { return x * x; };\n";
    let main = r#"
const { execFileSync } = require('node:child_process');
const { Worker } = require('node:worker_threads');
const lib = require('./lib.js');
lib.sq(1); lib.sq(2);
if (process.argv[2] === 'child') { lib.sq(3); } else {
  execFileSync(process.execPath, [__filename, 'child'], { stdio: 'inherit' });
  new Worker("require('./lib.js').sq(5); require('./lib.js').sq(6);", { eval: true });
}
"#;
    let p = Project::new(&[("lib.js", lib), ("main.js", main)]);
    let mut spec = capture_spec(&p, &[("lib.js", "sq")], 10);
    spec.edge_cases = false;
    let out = p.run(&spec, &["main.js"]);
    assert_eq!(out.code, Some(0), "{}", out.stderr);
    let cases = p.cases(&spec);
    assert_eq!(cases.len(), 7, "two in the parent, three in the child, two in the worker: {}", cases.len());
    let ids: std::collections::HashSet<_> = cases.iter().map(|c| (&c.target, &c.id)).collect();
    assert_eq!(
        ids.len(),
        cases.len(),
        "no two cases of one target share an id: {:?}",
        cases.iter().map(|c| &c.id).collect::<Vec<_>>()
    );
    assert!(cases.iter().all(|c| c.id.starts_with('r')));
}

#[test]
fn the_wire_writes_lone_surrogates_so_they_stay_different_and_does_not_pretend_to_hold_private_state() {
    let p = Project::new(&[]);
    let script = r#"
const wire = require(process.argv[2]);
class Acc { #secret = 5; constructor() { this.n = 1; } bump() { this.n += this.#secret; } }
class Svc { arrow = (z) => z + 1; constructor() { this.k = 2; } twice() { return this.arrow(this.k) * 2; } }
class Plain { constructor() { this.a = 1; } }
const lo = wire.encode("\ud83d"), hi = wire.encode("\ude00");
const acc = wire.encode(new Acc());
const svc = wire.encode(new Svc());
const back = wire.decode(svc, (n) => (n === "Svc" ? Svc : undefined));
const shared = { a: 1 }; const both = wire.encode([shared, shared]);
let old = "decoded";
try { wire.decode([{ "$t": "ref", id: 1, v: { x: 1 } }, { "$t": "ref", id: 1 }]); } catch (e) { old = e.message; }
process.stdout.write(JSON.stringify({
  differ: JSON.stringify(lo) !== JSON.stringify(hi), tag: lo["$t"], repr: lo.repr, hiRepr: hi.repr,
  accTag: acc["$t"], accClass: acc.class, svcFields: Object.keys(svc.fields), twice: back.twice(), plain: Object.keys(wire.encode(new Plain()).fields),
  firstMention: both[0]["$t"], laterMention: both[1]["$t"], firstId: both[0].id, laterId: both[1].id, oldDialect: old,
}));
"#;
    let out: Value = serde_json::from_str(&run_node_script(&p, script, &[&rt_wire(&p)], None)).unwrap();
    assert_eq!(out["differ"], true, "two different lone surrogates must not compare equal: {out}");
    assert_eq!(out["tag"], "opaque");
    assert!(
        out["repr"].as_str().unwrap().contains("ud83d") && out["hiRepr"].as_str().unwrap().contains("ude00"),
        "{out}"
    );
    assert_eq!(
        (&out["accTag"], &out["accClass"]),
        (&json!("opaque"), &json!("Acc")),
        "a class with #private fields cannot be written down"
    );
    assert_eq!(
        out["svcFields"],
        json!(["k"]),
        "an arrow function held in a field comes from the constructor, not from data"
    );
    assert_eq!(out["twice"], 6, "and is back after decoding");
    assert_eq!(out["plain"], json!(["a"]));
    assert_eq!(
        (&out["firstMention"], &out["laterMention"], &out["firstId"], &out["laterId"]),
        (&json!("shared"), &json!("ref"), &json!(1), &json!(1))
    );
    assert!(
        out["oldDialect"].as_str().unwrap().contains("shared"),
        "a ref that carries a value is refused, with a message that says what to write: {out}"
    );
}

#[test]
fn methods_of_classes_with_arrow_fields_replay_and_classes_with_private_fields_are_marked_unusable() {
    let util = r#"
export class Svc {
  arrowProp = (z: number) => z + 1;
  k = 2;
  twice(x: number): number { return this.arrowProp(x) * this.k; }
}
export class Vault {
  #secret = 5;
  n = 1;
  bump(by: number): number { this.n += this.#secret + by; return this.n; }
}
"#;
    let main = "import { Svc, Vault } from './util.ts';\nconst s = new Svc();\nconsole.log(s.twice(3), s.twice(4));\nconsole.log(new Vault().bump(1));\n";
    let p = Project::new(&[("package.json", r#"{"type":"module"}"#), ("util.ts", util), ("main.ts", main)]);
    let mut spec = capture_spec(&p, &[("util.ts", "Svc.twice"), ("util.ts", "Vault.bump")], 20);
    spec.edge_cases = false;
    let out = p.run(&spec, &["main.ts"]);
    assert_eq!(out.stdout.trim(), "8 10\n7", "{}", out.stderr);
    let cases = p.cases(&spec);
    let twice = recorded(&cases, "util.ts::Svc.twice");
    assert_eq!(twice.len(), 2);
    assert!(twice.iter().all(|c| c.usable()), "{:?}", twice.iter().map(|c| &c.unusable).collect::<Vec<_>>());
    let vault = recorded(&cases, "util.ts::Vault.bump");
    assert!(
        vault[0].unusable.as_deref().is_some_and(|w| w.contains("Vault") && w.contains("private")),
        "{:?}",
        vault[0].unusable
    );
    // the recorded Svc case replays in the harness
    let mut h = p.harness();
    h.hello();
    let handle = h.load("util.ts", "Svc.twice");
    let c = twice[1];
    let reply = h.call(handle, CaseInput { args: c.args.clone(), this: c.this.clone(), ..CaseInput::default() });
    assert_eq!(reply.result, c.result, "{reply:?}");
    h.bye();
}

#[test]
fn sql_and_http_keys_are_written_exactly_as_the_python_adapter_writes_them() {
    let p = Project::new(&[]);
    let script = r#"
const o = require(process.argv[2]);
const sql = [
  "select * from t where name = 'a--b' and id = 5",
  "INSERT INTO t VALUES (1,2),(3,4),(5,6)",
  "SELECT .5, 1. FROM t",
  "SELECT * FROM t WHERE id IN (1, 2, 3) AND x = %s AND y = %(name)s;",
  "/* c */ SELECT 'it''s', 0x1F, 1e5 -- trailing\n FROM   t  ;;",
  "SELECT a1, t.col2, :p1, $1 FROM t2 WHERE b = 12.50",
];
const http = [["get", "http://h/x/3fa85f6457174562b3fc2c963f66afa6"], ["POST", "https://h:8/o/12/items/3fa85f64-5717-4562-b3fc-2c963f66afa6?q=1"], ["get", "http://h/"]];
process.stdout.write(JSON.stringify({ sql: sql.map(o.normalizeSql), http: http.map((a) => o.httpKey(...a)) }));
"#;
    let outside = runtime::node_path(&p.rt.join("outside.cjs"));
    let out: Value = serde_json::from_str(&run_node_script(&p, script, &[&outside], None)).unwrap();
    // the expected text is what fast_hooks.normalize_sql / normalize_url print for the same inputs
    assert_eq!(
        out["sql"],
        json!([
            "select * from t where name = ? and id = ?",
            "INSERT INTO t VALUES (?,?)",
            "SELECT ?, ? FROM t",
            "SELECT * FROM t WHERE id IN (?) AND x = ? AND y = ?",
            "SELECT ?, ?, ? FROM t",
            "SELECT a1, t.col2, :p1, $1 FROM t2 WHERE b = ?"
        ])
    );
    assert_eq!(out["http"], json!(["GET http://h/x/:id", "POST https://h:8/o/:id/items/:id", "GET http://h/"]));
}

#[test]
fn capture_records_the_environment_variables_a_target_names_and_the_harness_replays_them() {
    let lib = "function cfg() { return process.env.FA_TEST_VAR || 'none'; }\nfunction dyn(k) { return process.env[k]; }\nmodule.exports = { cfg, dyn };\n";
    let run = "const l = require('./lib.js'); console.log(l.cfg(), l.dyn('FA_TEST_VAR'));";
    let p = Project::new(&[("lib.js", lib), ("run.js", run)]);
    let spec = capture_spec(&p, &[("lib.js", "cfg"), ("lib.js", "dyn")], 10);
    let out = p.run_with(&spec, &["run.js"], &[("FA_TEST_VAR", "abc")]);
    assert_eq!(out.stdout.trim(), "abc abc", "{}", out.stderr);
    let cases = p.cases(&spec);
    let cfg = &recorded(&cases, "lib.js::cfg")[0];
    assert_eq!(cfg.result, Some(json!("abc")));
    assert_eq!(cfg.effects.len(), 1, "{:?}", cfg.effects);
    assert_eq!(
        (cfg.effects[0].kind.as_str(), cfg.effects[0].key.as_str(), &cfg.effects[0].response),
        ("env", "FA_TEST_VAR", &json!("abc"))
    );
    assert!(
        cases.iter().all(|c| !(c.origin == CaseOrigin::Edge && c.target == "lib.js::cfg")),
        "no edge cases for a function that reads the environment"
    );
    let notes = p.report(&spec).notes.join("\n");
    assert!(notes.contains("lib.js::cfg") && notes.contains("env effects"), "{notes}");
    assert!(
        notes.contains("lib.js::dyn") && notes.contains("cannot be recorded"),
        "a computed name is said not to be recorded: {notes}"
    );
    // replayed in a harness that has another value: the recorded one is what the function sees
    let mut h = p.harness_with_env(&[("FA_TEST_VAR", "different")]);
    h.hello();
    let handle = h.load("lib.js", "cfg");
    let pure = h.call(handle, CaseInput { args: cfg.args.clone(), ..CaseInput::default() });
    assert_eq!(pure.result, Some(json!("different")));
    let stubbed = h.call_with(
        handle,
        CaseInput { args: cfg.args.clone(), effects: cfg.effects.clone(), ..CaseInput::default() },
        ReplayMode::Stubbed,
        10.0,
    );
    assert_eq!((stubbed.result, stubbed.effects_ok), (Some(json!("abc")), Some(true)));
    let after = h.call(handle, CaseInput { args: cfg.args.clone(), ..CaseInput::default() });
    assert_eq!(after.result, Some(json!("different")), "the real environment is put back");
    h.bye();
}

#[test]
fn a_recursive_target_is_counted_whole_but_only_its_outermost_call_is_recorded() {
    let lib = "function fib(n) { return n < 2 ? n : fib(n - 1) + fib(n - 2); }\nmodule.exports = { fib };\n";
    let p = Project::new(&[
        ("lib.js", lib),
        ("run.js", "console.log(require('./lib.js').fib(8), require('./lib.js').fib(5));"),
    ]);
    let mut spec = capture_spec(&p, &[("lib.js", "fib")], 50);
    spec.edge_cases = false;
    let out = p.run(&spec, &["run.js"]);
    assert_eq!(out.stdout.trim(), "21 5", "{}", out.stderr);
    let cases = p.cases(&spec);
    let fibs = recorded(&cases, "lib.js::fib");
    assert_eq!(fibs.iter().map(|c| c.args[0].clone()).collect::<Vec<_>>(), vec![json!(8), json!(5)]);
    let report = p.report(&spec);
    assert_eq!(report.calls_seen.get("lib.js::fib").and_then(Value::as_u64), Some(67 + 15), "every call is counted");
    assert!(report.notes.iter().any(|n| n.contains("calls itself") && n.contains("outermost")), "{:?}", report.notes);
}

#[test]
fn the_size_limit_of_a_case_counts_bytes_not_characters() {
    let lib = "function wide() { return '\u{65e5}'.repeat(600); }\nfunction narrow() { return 'a'.repeat(600); }\nmodule.exports = { wide, narrow };\n";
    let p = Project::new(&[("lib.js", lib), ("run.js", "const l = require('./lib.js'); l.wide(); l.narrow();")]);
    let mut spec = capture_spec(&p, &[("lib.js", "wide"), ("lib.js", "narrow")], 10);
    spec.edge_cases = false;
    spec.max_case_bytes = 1024;
    assert_eq!(p.run(&spec, &["run.js"]).code, Some(0));
    let cases = p.cases(&spec);
    assert_eq!(recorded(&cases, "lib.js::narrow").len(), 1, "600 bytes fit");
    assert!(recorded(&cases, "lib.js::wide").is_empty(), "600 characters of 3 bytes each do not");
    assert!(p.report(&spec).notes.iter().any(|n| n.contains("lib.js::wide") && n.contains("too big")));
}

#[test]
fn the_harness_says_typescript_for_a_typescript_project_and_names_the_language_of_each_file() {
    let p = Project::new(&[
        ("tsconfig.json", "{}"),
        ("a.ts", "export function f(x: number): number { return x; }"),
        ("b.js", "exports.g = () => 1;"),
    ]);
    let mut h = p.harness();
    assert_eq!(h.hello().language, Some(fa_core::Language::TypeScript));
    let ts = h.ask(&HarnessRequest::Load { target: SymbolRef::new("a.ts", "f", 0) });
    let js = h.ask(&HarnessRequest::Load { target: SymbolRef::new("b.js", "g", 0) });
    assert_eq!((ts.language, js.language), (Some(fa_core::Language::TypeScript), Some(fa_core::Language::JavaScript)));
    h.bye();
    let plain = Project::new(&[("b.js", "exports.g = () => 1;")]);
    let mut h = plain.harness();
    assert_eq!(h.hello().language, Some(fa_core::Language::JavaScript));
    h.bye();
}

#[test]
fn writes_to_file_descriptor_one_from_the_code_under_test_stay_out_of_the_protocol_channel() {
    let lib = r#"
const fs = require('fs');
function direct(x) { fs.writeSync(1, 'FD1 DIRECT\n'); return x; }
function child(x) { fs.writeSync(1, 'FROM SECOND WRITE\n'); process.stdout.write('FROM STDOUT\n'); return x; }
module.exports = { direct, child };
"#;
    let p = Project::new(&[("lib.js", lib)]);
    let mut h = p.harness();
    h.hello();
    let direct = h.load("lib.js", "direct");
    let child = h.load("lib.js", "child");
    for i in 0..2 {
        assert_eq!(h.call(direct, input(vec![json!(i)])).result, Some(json!(i)));
        assert_eq!(h.call(child, input(vec![json!(i + 10)])).result, Some(json!(i + 10)));
    }
    let err = h.stderr_text();
    assert!(err.contains("FD1 DIRECT") && err.contains("FROM SECOND WRITE"), "the text goes to stderr: {err}");
    h.bye();
}

#[test]
fn one_question_asked_from_two_places_is_counted_for_each_place() {
    let script = r#"
const { DatabaseSync } = require('node:sqlite');
const db = new DatabaseSync(':memory:');
db.exec('CREATE TABLE t (a)');
function siteA(i) { return db.prepare('SELECT * FROM t WHERE a = ' + i).all(); }
function siteB(i) { return db.prepare('SELECT * FROM t WHERE a = ' + i).all(); }
for (let i = 0; i < 60; i++) { siteA(i); siteB(i); }
"#;
    let p = Project::new(&[("two.js", script)]);
    let spec = p.spec(ProbeMode::Profile);
    assert_eq!(p.run(&spec, &["two.js"]).code, Some(0));
    let report = p.report(&spec);
    let groups: Vec<_> = report.io.iter().filter(|g| g.key == "SELECT * FROM t WHERE a = ?").collect();
    let count_of = |name: &str| groups.iter().find(|g| g.site_name.as_deref() == Some(name)).map(|g| g.count);
    assert_eq!((count_of("siteA"), count_of("siteB")), (Some(60), Some(60)), "{groups:?}");
}

#[test]
fn a_sqlite_iterator_is_timed_while_it_is_read_and_a_required_package_names_the_es_module_that_asked() {
    let main = r#"
import { createRequire } from 'node:module';
import { DatabaseSync } from 'node:sqlite';
const require = createRequire(import.meta.url);
const pad = require('leftpad');
const db = new DatabaseSync(':memory:');
db.exec('CREATE TABLE t (a)');
db.exec('WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c WHERE x < 300000) INSERT INTO t SELECT x FROM c');
let n = 0;
for (const row of db.prepare('SELECT * FROM t').iterate()) n += row.a > 0 ? 1 : 0;
console.log(n, pad('x', 3));
"#;
    let p = Project::new(&[
        ("package.json", r#"{"type":"module"}"#),
        ("main.mjs", main),
        ("node_modules/leftpad/package.json", r#"{"name":"leftpad","main":"index.js"}"#),
        ("node_modules/leftpad/index.js", "module.exports = (s, n) => String(s).padStart(n);"),
    ]);
    let spec = p.spec(ProbeMode::Profile);
    let out = p.run(&spec, &["main.mjs"]);
    assert_eq!(out.stdout.trim(), "300000   x", "{}", out.stderr);
    let report = p.report(&spec);
    let iterate = report.io.iter().find(|g| g.key == "SELECT * FROM t").expect("the iterated query");
    assert_eq!(iterate.count, 1);
    assert!(iterate.total_s > 0.02, "the rows were read for a while: {}", iterate.total_s);
    let pad = report.imports.iter().find(|i| i.module == "leftpad").unwrap_or_else(|| panic!("{:?}", report.imports));
    assert_eq!(pad.imported_by.as_deref(), Some("main.mjs"));
}

#[test]
fn profile_hides_the_probes_own_frames_and_reports_typescript_when_a_ts_file_ran() {
    let p = Project::new(&[("app.js", CJS_APP)]);
    let spec = p.spec(ProbeMode::Profile);
    assert_eq!(p.run(&spec, &["app.js"]).code, Some(0));
    let report = p.report(&spec);
    let rt = runtime::node_path(&p.rt);
    assert!(
        report.functions.iter().all(|f| !f.file.contains(&rt) && !f.file.contains("/.fast/")),
        "{:?}",
        report.functions.iter().filter(|f| f.file.contains("/.fast/")).map(|f| (&f.file, &f.name)).collect::<Vec<_>>()
    );
    assert_eq!(report.language, fa_core::Language::JavaScript);
    let ts = Project::new(&[("tsconfig.json", "{}"), ("run.js", "console.log(1)")]);
    let spec = ts.spec(ProbeMode::Profile);
    ts.run(&spec, &["run.js"]);
    assert_eq!(
        ts.report(&spec).language,
        fa_core::Language::TypeScript,
        "a tsconfig.json makes it a TypeScript project"
    );
}

#[test]
fn a_replay_of_better_sqlite3_answers_from_the_recording_with_no_database_behind_it() {
    // a database file of the project: the harness never opens it, and the answer comes from the recording
    let lib = "const path = require('node:path');\nconst Database = require('better-sqlite3');\nconst db = new Database(path.join(__dirname, 'app.db'));\nfunction lookup(id) { return db.prepare('SELECT * FROM t WHERE id = ?').get(id); }\nmodule.exports = { lookup };\n";
    let mut files = fake_packages();
    files.push(("lib.js", lib));
    files.push(("run.js", "console.log(JSON.stringify(require('./lib.js').lookup(4)));"));
    let p = Project::new(&files);
    let mut spec = capture_spec(&p, &[("lib.js", "lookup")], 10);
    spec.edge_cases = false;
    let out = p.run(&spec, &["run.js"]);
    assert_eq!(out.stdout.trim(), r#"{"id":4}"#, "{}", out.stderr);
    let case = recorded(&p.cases(&spec), "lib.js::lookup")[0].clone();
    assert_eq!(case.effects.len(), 1, "{:?}", case.effects);
    let mut effects = case.effects.clone();
    effects[0].response = json!({"id": 999});
    let mut h = p.harness();
    h.hello();
    let handle = h.load("lib.js", "lookup");
    let reply = h.call_with(
        handle,
        CaseInput { args: case.args.clone(), effects, ..CaseInput::default() },
        ReplayMode::Stubbed,
        10.0,
    );
    assert_eq!(
        (reply.result, reply.effects_ok),
        (Some(json!({"id": 999})), Some(true)),
        "the answer is the recorded one, not the package's"
    );
    h.bye();
}

#[test]
fn binders_do_not_break_modules_with_comments_missing_semicolons_or_odd_layouts() {
    let lib = r#"#!/usr/bin/env node
'use strict'
// a leading comment
const sq = (x) => x * x // trailing comment, no semicolon
const plus = (a, b) =>
  a + b
const weird = function (x)
{
  return x + 1000
}
class Tank { fill(n) { return n * 2 } } // comment after the class
const Odd = class
{
  m(x) { return x + 5 }
}
const api = { run(x) { return x + 1 } }
api.later = function (x) { return x * 10 }
const calls = [sq(3), plus(1, 2), weird(1), new Tank().fill(4), api.run(1), api.later(2), new Odd().m(1)]
module.exports = { calls }
"#;
    let p = Project::new(&[("lib.js", lib), ("run.js", "console.log(JSON.stringify(require('./lib.js').calls));")]);
    let names = ["sq", "plus", "weird", "Tank.fill", "api.run"];
    let late = [("lib.js", "Odd.m"), ("lib.js", "api.later")];
    let mut targets: Vec<(&str, &str)> = names.iter().map(|n| ("lib.js", *n)).collect();
    targets.extend(late);
    let mut spec = capture_spec(&p, &targets, 10);
    spec.edge_cases = false;
    let out = p.run(&spec, &["run.js"]);
    assert_eq!(out.stdout.trim(), "[9,3,1001,8,2,20,6]", "the program still runs and prints the same: {}", out.stderr);
    let cases = p.cases(&spec);
    for n in names {
        assert_eq!(recorded(&cases, &format!("lib.js::{n}")).len(), 1, "{n} was seen while the module ran");
    }
    let notes = p.report(&spec).notes.join("\n");
    // `Odd` is a class expression with its body on the next line: the end of the statement is not guessed, the
    // binder goes last, the call made while loading is missed, and the report says so
    // and `api.later` is assigned after its object exists, so it can only be found at the end
    for n in ["Odd.m", "api.later"] {
        assert!(
            recorded(&cases, &format!("lib.js::{n}")).is_empty(),
            "{n}: bound too late to see the call at load time"
        );
        assert!(
            notes.lines().any(|l| l.contains(&format!("lib.js::{n}")) && l.contains("finished loading")),
            "{n}: {notes}"
        );
    }
}

#[test]
fn capture_derives_edge_cases_for_a_clock_reader_from_folders_with_spaces_and_accents() {
    let lib = "function tick(x) { return { x, later: process.hrtime.bigint() > 0n }; }\nfunction lenOf(s) { return s.length; }\nmodule.exports = { tick, lenOf };\n";
    let p = Project::in_folder(
        "mon projet \u{e9}t\u{e9}",
        "rt \u{e9}t\u{e9} dir",
        &[("lib.js", lib), ("run.js", "const l = require('./lib.js'); l.tick(1); l.lenOf('abc');")],
    );
    let spec = capture_spec(&p, &[("lib.js", "tick"), ("lib.js", "lenOf")], 10);
    let out = p.run(&spec, &["run.js"]);
    assert_eq!(out.code, Some(0), "{}", out.stderr);
    let cases = p.cases(&spec);
    let tick = &recorded(&cases, "lib.js::tick")[0];
    assert!(tick.effects.is_empty(), "the monotonic clock is not recorded: {:?}", tick.effects);
    assert!(
        cases.iter().any(|c| c.target == "lib.js::tick" && c.origin == CaseOrigin::Edge),
        "a target that only read the clock touched nothing outside: it gets edge cases"
    );
    assert!(
        cases.iter().any(|c| c.target == "lib.js::lenOf" && c.origin == CaseOrigin::Edge && c.args == vec![json!("")]),
        "edge cases are derived even when the project and the runtime folders have spaces and accents"
    );
}

#[test]
fn the_harness_shows_what_a_caller_sees_beyond_the_data() {
    let p = Project::new(&[(
        "lib.js",
        "const kept = [1];\nconst seen = new Map();\nmodule.exports = {\n  shared: () => kept,\n  later: async () => 1,\n  frozen: () => Object.freeze({ a: 1 }),\n  holes: () => [1, , 2],\n  named: () => Object.assign([1], { total: 1 }),\n  fail: () => { throw Object.assign(new Error('no'), { code: 'E1' }); },\n  byRef: (xs) => { if (!seen.has(xs)) seen.set(xs, xs.length); return seen.get(xs); },\n  echo: (xs) => xs,\n};\n",
    )]);
    let mut h = p.harness();
    h.hello();
    let mut ask = |name: &str, args: Vec<Value>| {
        let handle = h.load("lib.js", name);
        (h.call(handle, input(args.clone())), h.call(handle, input(args)))
    };
    let (first, second) = ask("shared", vec![]);
    assert!(first.reused.is_empty());
    assert_eq!(second.reused, ["$"], "the same array was returned twice");
    assert!(ask("echo", vec![json!([1])]).1.reused.is_empty(), "giving an argument back is not a cache");
    assert_eq!(ask("echo", vec![json!([1])]).0.traits, ["argument 1 at $"], "the caller's own array came back");
    assert_eq!(ask("later", vec![]).0.traits, ["promise"]);
    assert_eq!(ask("frozen", vec![]).0.traits, ["frozen $"]);
    assert_eq!(ask("named", vec![]).0.traits, ["named $.total=1"]);
    assert_eq!(ask("holes", vec![]).0.traits, ["empty slots in $"]);
    let detail = ask("fail", vec![]).0.raised.and_then(|r| r.detail).expect("the fields of the error");
    assert_eq!(detail["code"], json!("E1"));
    let handle = h.load("lib.js", "byRef");
    assert_eq!(h.call(handle, input(vec![json!([1, 2])])).result, Some(json!(2)));
    let stale = h.call(handle, input(vec![json!([1, 2, 3])]));
    assert_eq!(stale.result, Some(json!(2)), "the same array is filled again, so an answer kept by reference is stale");
}
