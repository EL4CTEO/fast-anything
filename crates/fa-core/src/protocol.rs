//! The two protocols between fast-anything and the code it injects into a language runtime.
//!
//! **Probe.** Any process of the language started while `FAST_PROBE_SPEC` is set loads the probe at
//! start-up (through `PYTHONPATH`/`sitecustomize`, `NODE_OPTIONS=--require`, ...). The probe reads
//! the [`ProbeSpec`] file, watches the process, and at exit writes into `out_dir`:
//!
//! - `probe-<pid>.json`: one [`ProbeReport`] (every mode)
//! - `cases-<pid>.jsonl`: one [`crate::capture::Case`] per line (mode `capture`)
//!
//! A process that replaces itself (`exec`) or reports more than once adds a counter:
//! `probe-<pid>-<n>.json`, `cases-<pid>-<n>.jsonl`. Readers take every `probe-*.json` and
//! `cases-*.jsonl` in the folder.
//!
//! Every environment variable fast-anything sets starts with `FAST_PROBE_`, `FAST_HARNESS_` or
//! `FAST_ANYTHING_`. Project code never reads them (the one exception is [`ENV_DISABLE`], which a
//! native port's loader honours); the referee rejects a candidate that does.
//!
//! A probe must never change what the program does or prints, must survive `os._exit`-style exits
//! as well as it can, and must write atomically (temp file, then rename).
//!
//! **Harness.** A long-lived process started inside a source tree. It reads one JSON
//! [`HarnessRequest`] per line on stdin and answers each with one JSON [`HarnessReply`] line on
//! stdout. Anything the user's code prints goes to stderr, so the channel stays clean. The referee
//! starts one harness in the base tree and one in the candidate tree and sends both the same calls.
//!
//! Two rules make the two sides comparable. The harness lives in a **pinned world** ([`Pin`]): the
//! clock and randomness are the same on both sides, so neither is ever recorded. And the **outside
//! world is closed**: a call only gets the answers its case recorded; reaching for anything else
//! (a database, the network, a subprocess) is refused and reported, never performed.

use crate::capture::{Effect, Raised};
use crate::graph::SymbolRef;
use crate::lang::Language;
use crate::profile::{Edge, InputPrefix, IoKind, Stack, TestStat};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// Path of the [`ProbeSpec`] JSON file. Its presence switches the probe on.
pub const ENV_PROBE_SPEC: &str = "FAST_PROBE_SPEC";
/// Set to `1` to run the project with every fast-anything fallback forced on: native ports and
/// other switchable fixes step aside and the original code runs.
pub const ENV_DISABLE: &str = "FAST_ANYTHING_DISABLE";
/// Version of both protocols. A probe or harness refuses a spec with a higher number.
pub const PROTOCOL_VERSION: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProbeMode {
    /// Sample the stacks of every thread, time outside calls, time imports.
    #[default]
    Profile,
    /// Count calls to the target functions and how many distinct argument sets they see.
    Census,
    /// Record calls to the target functions as cases.
    Capture,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProbeSpec {
    pub version: u32,
    pub mode: ProbeMode,
    /// Absolute project root: files under it are project code, their paths reported relative to it.
    pub root: String,
    /// Absolute folder the probe writes into (it exists).
    pub out_dir: String,
    /// Globs under `root` that are not project code (see `project.exclude`).
    pub exclude: Vec<String>,
    /// `profile`: seconds between stack samples.
    pub interval_s: f64,
    /// `profile`: time database, network, file and subprocess calls and attribute them to the
    /// project line that made them.
    pub io: bool,
    /// `profile`: attribute allocations to project functions (slower; off unless asked).
    pub alloc: bool,
    /// `profile`: collapsed stacks kept for the flame graph, the heaviest first.
    pub max_stacks: u32,
    /// `census` and `capture`: the functions to watch.
    pub targets: Vec<SymbolRef>,
    /// `capture`: cases kept per target (the first ones, then a uniform sample of the rest).
    pub limit: u32,
    /// `capture`: also record the environment, SQL and HTTP answers each call got. The clock and
    /// randomness are never recorded: replay pins them (see [`Pin`]).
    pub effects: bool,
    /// `capture`: after the workload, ask each target about boundary inputs derived from the
    /// recorded ones (only for targets that touched nothing outside).
    pub edge_cases: bool,
    /// `capture`: largest serialized size of one case, in bytes; bigger calls are counted, not kept.
    pub max_case_bytes: u64,
    /// Any mode: also list every call that changes something outside the process (see
    /// [`OutsideWrite`]). The referee runs the workload once per tree with this on and compares.
    pub writes: bool,
    /// Any mode: make every random source of the process (the default generator, generators made
    /// without a seed, operating-system entropy, random UUIDs) one deterministic stream from this
    /// seed, so two runs can be compared. The clock is left alone: a whole program must see time
    /// pass. Only for comparison runs, never when timing.
    pub seed: Option<u64>,
    /// Any mode: when this file appears, write the report and the cases now and end the process
    /// (exit code 0). It is how a server is stopped so that every one of its processes reports, on
    /// every platform. The probe looks for it about ten times a second.
    pub stop_file: Option<String>,
    /// When the command was started, in microseconds since 1970, and the process that started it.
    pub started_us: Option<u64>,
    pub starter: Option<u32>,
}

impl Default for ProbeSpec {
    fn default() -> Self {
        ProbeSpec {
            version: PROTOCOL_VERSION,
            mode: ProbeMode::Profile,
            root: String::new(),
            out_dir: String::new(),
            exclude: Vec::new(),
            interval_s: 0.002,
            io: true,
            alloc: false,
            max_stacks: 2000,
            targets: Vec::new(),
            limit: 300,
            effects: true,
            edge_cases: true,
            max_case_bytes: 4 * 1024 * 1024,
            writes: false,
            seed: None,
            stop_file: None,
            started_us: None,
            starter: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ProbeFunction {
    /// Relative to `root` with forward slashes for project code, otherwise the absolute path (or
    /// the runtime's own name for a builtin, like `<built-in>` or `node:fs`).
    pub file: String,
    pub line: u32,
    /// The dotted name inside the file, as [`SymbolRef::name`] defines it.
    pub name: String,
    /// True when the file is under `root` and not excluded.
    pub project: bool,
    /// For non-project code: the installed package it belongs to, when the probe can tell.
    pub package: Option<String>,
    pub self_s: f64,
    pub total_s: f64,
    pub calls: Option<u64>,
    pub distinct_args: Option<u64>,
    /// Only the initial calls fingerprinted before the census budget ran out.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_prefix: Option<InputPrefix>,
    /// Seconds at each line of project code. Python counts the calls a line waits for, Node only what
    /// has no frame of its own.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub lines: Vec<(u32, f64)>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ProbeIo {
    pub kind: IoKind,
    pub key: String,
    pub count: u64,
    pub total_s: f64,
    /// The innermost project frame at the call: file (relative to `root`), dotted name, the line
    /// of the function's definition and the line that made the call.
    pub site_file: Option<String>,
    pub site_name: Option<String>,
    pub site_def_line: Option<u32>,
    pub site_line: Option<u32>,
    pub sample: Option<String>,
    pub distinct: Option<u64>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub child_pids: Vec<u32>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ProbeImport {
    pub module: String,
    /// The file it was loaded from, in the same form as [`ProbeFunction::file`].
    pub file: Option<String>,
    pub project: bool,
    pub package: Option<String>,
    pub self_s: f64,
    pub total_s: f64,
    pub imported_by: Option<String>,
    /// The top-level line of a project file that loaded it, when the line itself did and not a
    /// library behind it.
    pub site_file: Option<String>,
    pub site_line: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ProbeAlloc {
    pub file: String,
    pub line: u32,
    pub name: String,
    pub bytes: u64,
    pub count: u64,
}

/// One call that changed something outside the process: a SQL statement that isn't a read, an HTTP
/// request with a method other than GET, HEAD or OPTIONS, a mail sent, a subprocess started, a file
/// written. Reads are never listed: a faster program may well ask fewer questions.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct OutsideWrite {
    pub kind: IoKind,
    /// Normalised the way [`crate::profile::IoGroup::key`] is: the statement with its values
    /// replaced, `METHOD scheme://host/path`, the program name, the file path relative to `root`.
    pub key: String,
    /// A short hash of what was sent (the SQL parameters, the request body, the argument list, the
    /// bytes written), so the same call with different content is a different write.
    pub digest: String,
}

/// The most writes one process lists; the rest are only counted.
pub const MAX_WRITES: usize = 20_000;

/// Application build constants keyed by the target id. These are boolean
/// values observed during module loading, never environment strings or code.
pub type BuildFlags = std::collections::BTreeMap<String, std::collections::BTreeMap<String, bool>>;

/// What one process reports when it exits.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProbeReport {
    pub version: u32,
    pub language: Language,
    /// The runtime's version: `3.13.1`, `22.11.0`.
    pub runtime: String,
    pub pid: u32,
    pub argv: Vec<String>,
    /// From probe start to exit.
    pub wall_s: f64,
    /// Profile: seconds the program ran under the sampler. Setting the probe up and writing this
    /// report are not in it. 0 when the probe did not say.
    pub watched_s: f64,
    /// Profile: for the process the worker started itself, the seconds from its start to the end of
    /// the program, without the probe's own beginning and end.
    pub ran_s: Option<f64>,
    pub cpu_s: Option<f64>,
    pub peak_rss_bytes: Option<u64>,
    pub interval_s: f64,
    pub functions: Vec<ProbeFunction>,
    /// Indices into `functions`.
    pub edges: Vec<Edge>,
    pub stacks: Vec<Stack>,
    pub io: Vec<ProbeIo>,
    pub imports: Vec<ProbeImport>,
    pub allocs: Vec<ProbeAlloc>,
    pub tests: Vec<TestStat>,
    /// `capture`: per target id, calls seen in this process (kept or not).
    pub calls_seen: Map<String, Value>,
    #[serde(skip_serializing_if = "BuildFlags::is_empty")]
    pub build_flags: BuildFlags,
    /// With `writes` on: the calls that changed something outside, in the order they were made.
    pub writes: Vec<OutsideWrite>,
    /// Writes beyond the first [`MAX_WRITES`], counted and not listed.
    pub writes_dropped: u64,
    pub notes: Vec<String>,
}

impl Default for ProbeReport {
    fn default() -> Self {
        ProbeReport {
            version: PROTOCOL_VERSION,
            language: Language::Python,
            runtime: String::new(),
            pid: 0,
            argv: Vec::new(),
            wall_s: 0.0,
            watched_s: 0.0,
            ran_s: None,
            cpu_s: None,
            peak_rss_bytes: None,
            interval_s: 0.0,
            functions: Vec::new(),
            edges: Vec::new(),
            stacks: Vec::new(),
            io: Vec::new(),
            imports: Vec::new(),
            allocs: Vec::new(),
            tests: Vec::new(),
            calls_seen: Map::new(),
            build_flags: BuildFlags::new(),
            writes: Vec::new(),
            writes_dropped: 0,
            notes: Vec::new(),
        }
    }
}

/// The world a call is made in, the same on both sides. The clock and randomness are not recorded
/// and played back: they are pinned, so the original and the candidate may ask for the time or a
/// random number as often and in whatever order they like and still be compared.
///
/// - **Clock.** Every way of asking what time it is (wall clock, monotonic clock, the language's
///   date types) answers `clock_ms`, moved forward only by the waiting the code itself asks for
///   (a sleep, a timer): a call that sleeps two seconds sees the clock exactly two seconds later.
/// - **Randomness.** Every source the runtime offers (the default generator, generators made
///   without a seed, operating-system entropy, random UUIDs) is one deterministic stream derived
///   from `seed`, started again at each call.
///
/// The harness's own timing never goes through the pinned clock.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Pin {
    /// Milliseconds since the epoch.
    pub clock_ms: u64,
    pub seed: u64,
}

/// How a recorded call is run again. In both modes the world is pinned (see [`Pin`]) and the
/// outside world is closed: a call that reaches for a database, the network or a subprocess it has
/// no recorded answer for, or writes a file outside the temporary folder, is refused, and the reply
/// says `effects_ok: false`. Reading the environment and reading files is always allowed: a
/// recorded answer is used when the case has one, the real one otherwise.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ReplayMode {
    /// No recorded answers: the function is expected to touch nothing outside.
    #[default]
    Pure,
    /// Environment, SQL and HTTP questions are answered from the case's recorded effects: each
    /// question by an unused effect with a matching key and request data.
    Stubbed,
}

/// The input side of a case: everything needed to make the call.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct CaseInput {
    pub args: Vec<Value>,
    #[serde(skip_serializing_if = "Map::is_empty")]
    pub kwargs: Map<String, Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub this: Option<Value>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub effects: Vec<Effect>,
    /// The world to make this call in. Absent: the one the harness was started with.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pin: Option<Pin>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum HarnessRequest {
    /// First message. `pin` is the world the harness lives in from here on, so code that runs when
    /// a module is imported sees it too. The reply carries `language` and `runtime`.
    Hello {
        version: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pin: Option<Pin>,
    },
    /// Import the file and find the function. The reply carries a `handle`.
    Load { target: SymbolRef },
    /// Call it once on fresh copies of the inputs. The reply carries `result` or `raised`, plus
    /// `args_after` / `kwargs_after` / `this_after` when the call changed them, and `dur_s`.
    Call { handle: u32, case: CaseInput, mode: ReplayMode, timeout_s: f64 },
    /// Call it repeatedly for at least `min_time_s` (at most `max_iters` times) and report `iters`
    /// and `total_s`, with input copying outside the timed region.
    Bench { handle: u32, case: CaseInput, mode: ReplayMode, min_time_s: f64, max_iters: u32 },
    /// Exit cleanly.
    Bye,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct HarnessReply {
    /// False when the request itself couldn't be served (`error` says why). A call that raises is
    /// still `ok: true` with `raised` set: raising is an answer.
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub language: Option<Language>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub runtime: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub handle: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub raised: Option<Raised>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub args_after: Option<Vec<Value>>,
    /// Encoded keyword arguments after a caller-visible mutation.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kwargs_after: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub this_after: Option<Value>,
    /// What the answer shows its caller beyond its data: that it came as a promise or a coroutine,
    /// that it cannot be changed, that it is an argument itself and not a copy, named properties on an array.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub traits: Vec<String>,
    /// Places in the result that hold a container an earlier call already returned.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub reused: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dur_s: Option<f64>,
    /// False when the call reached outside for something it had no recorded answer for; the
    /// harness refused it (the code saw the error a closed port gives).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effects_ok: Option<bool>,
    /// What was refused, one `kind key` line each (`sql SELECT name FROM users WHERE id = ?`), the
    /// first five.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub refused: Vec<String>,
    /// `stubbed` mode: positions in the case's `effects` of the recorded answers nobody asked for.
    /// An unused read is fine (the candidate found a shorter way); an unused write is a write the
    /// candidate no longer makes.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub effects_unused: Vec<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub iters: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total_s: Option<f64>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn requests_are_tagged_lines() {
        let load = HarnessRequest::Load { target: SymbolRef::new("a.py", "f", 3) };
        assert_eq!(
            serde_json::to_value(&load).unwrap(),
            json!({"op": "load", "target": {"file": "a.py", "name": "f", "line": 3}})
        );
        let call: HarnessRequest = serde_json::from_value(
            json!({"op": "call", "handle": 1, "case": {"args": [1, 2]}, "mode": "pure", "timeout_s": 5.0}),
        )
        .unwrap();
        assert!(matches!(call, HarnessRequest::Call { handle: 1, .. }));
        assert_eq!(serde_json::to_string(&HarnessRequest::Bye).unwrap(), r#"{"op":"bye"}"#);
    }

    #[test]
    fn input_prefix_is_optional_and_separate_from_complete_counts() {
        let old: ProbeFunction = serde_json::from_value(json!({"calls": 200, "distinct_args": 7})).unwrap();
        assert!(old.input_prefix.is_none());
        assert!(serde_json::to_value(old).unwrap().get("input_prefix").is_none());
        let value = json!({"calls": 200, "input_prefix": {"calls": 64, "distinct": 7}});
        let f: ProbeFunction = serde_json::from_value(value.clone()).unwrap();
        assert_eq!(f.distinct_args, None);
        assert_eq!(f.input_prefix, Some(InputPrefix { calls: 64, distinct: 7 }));
        assert_eq!(serde_json::to_value(f).unwrap()["input_prefix"], value["input_prefix"]);
    }

    #[test]
    fn replies_and_reports_tolerate_missing_fields() {
        let reply: HarnessReply = serde_json::from_str(r#"{"ok":true,"result":[1,2],"dur_s":0.001}"#).unwrap();
        assert!(reply.ok && reply.result == Some(json!([1, 2])) && reply.raised.is_none());
        let report: ProbeReport = serde_json::from_str(r#"{"language":"typescript","pid":7,"wall_s":1.5}"#).unwrap();
        assert_eq!((report.version, report.language, report.pid), (PROTOCOL_VERSION, Language::TypeScript, 7));
        let spec: ProbeSpec = serde_json::from_str(r#"{"mode":"capture","root":"/p","out_dir":"/p/.fast/x"}"#).unwrap();
        assert_eq!((spec.mode, spec.limit, spec.interval_s), (ProbeMode::Capture, 300, 0.002));
    }

    #[test]
    fn the_pinned_world_travels_with_the_session_and_with_a_case() {
        let pin = Pin { clock_ms: 1_700_000_000_000, seed: 7 };
        let hello = HarnessRequest::Hello { version: PROTOCOL_VERSION, pin: Some(pin) };
        assert_eq!(
            serde_json::to_value(&hello).unwrap(),
            json!({"op": "hello", "version": 1, "pin": {"clock_ms": 1_700_000_000_000_u64, "seed": 7}})
        );
        let bare: HarnessRequest = serde_json::from_value(json!({"op": "hello", "version": 1})).unwrap();
        assert_eq!(bare, HarnessRequest::Hello { version: 1, pin: None });
        let case: CaseInput = serde_json::from_value(json!({"args": [1], "pin": {"clock_ms": 5, "seed": 9}})).unwrap();
        assert_eq!(case.pin, Some(Pin { clock_ms: 5, seed: 9 }));
        assert_eq!(serde_json::to_string(&CaseInput::default()).unwrap(), r#"{"args":[]}"#);
    }

    #[test]
    fn refused_and_unused_answers_and_outside_writes_are_reported() {
        let reply: HarnessReply =
            serde_json::from_str(r#"{"ok":true,"result":1,"effects_ok":false,"effects_unused":[2]}"#).unwrap();
        assert_eq!((reply.effects_ok, reply.effects_unused), (Some(false), vec![2]));
        assert_eq!(
            serde_json::to_string(&HarnessReply { ok: true, ..HarnessReply::default() }).unwrap(),
            r#"{"ok":true}"#
        );
        let report: ProbeReport = serde_json::from_str(
            r#"{"writes":[{"kind":"sql","key":"INSERT INTO orders VALUES (?)","digest":"9f2c"}],"writes_dropped":1}"#,
        )
        .unwrap();
        assert_eq!((report.writes[0].kind, report.writes.len(), report.writes_dropped), (IoKind::Sql, 1, 1));
        assert!(!ProbeSpec::default().writes);
        let spec: ProbeSpec = serde_json::from_str(r#"{"seed":7,"stop_file":"/p/.fast/runs/m1/stop"}"#).unwrap();
        assert_eq!((spec.seed, spec.stop_file.as_deref()), (Some(7), Some("/p/.fast/runs/m1/stop")));
        assert_eq!((ProbeSpec::default().seed, ProbeSpec::default().stop_file), (None, None));
        let reply: HarnessReply =
            serde_json::from_str(r#"{"ok":true,"effects_ok":false,"refused":["http GET https://api.test/x"]}"#)
                .unwrap();
        assert_eq!(reply.refused, vec!["http GET https://api.test/x"]);
    }
}
