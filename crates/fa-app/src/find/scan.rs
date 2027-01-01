//! What the worker measured: one run of a command and the functions in it.

use std::collections::{BTreeMap, HashMap};

use serde::{Deserialize, Serialize};

/// A function of the project.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Symbol {
    pub file: String,
    pub name: String,
    #[serde(default)]
    pub line: u32,
}

impl Symbol {
    /// `path::name`, as people and agents write it.
    pub fn id(&self) -> String {
        format!("{}::{}", self.file, self.name)
    }

    /// The same function, whatever line it is on.
    pub fn same(&self, other: &Symbol) -> bool {
        self.file == other.file && self.name == other.name
    }

    /// A name a reader can find: code outside any function is known by its file.
    pub fn subject(&self) -> &str {
        match self.name.as_str() {
            "<module>" | "(module)" | "[workload]" | "[stdin]" => &self.file,
            name => name,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Hot {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sampled: Option<bool>,
    /// The built function that ran, when `symbol` is its TypeScript source.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub runtime: Option<Symbol>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mapping: Option<String>,
    pub symbol: Symbol,
    #[serde(rename = "self")]
    pub own: f64,
    pub total: f64,
    /// Seconds in the function and in what it called outside the project.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub charged: Option<f64>,
    pub share: f64,
    /// The lines most of the time goes to, the heaviest first, with their part of the run.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lines: Option<Vec<(u32, f64)>>,
    pub calls: Option<u64>,
    pub distinct: Option<u64>,
    /// Inputs that were compared before a limit was reached.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_prefix: Option<Prefix>,
    pub pure: bool,
    pub known: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub waits: Option<Vec<Wait>>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct Prefix {
    pub calls: u64,
    pub distinct: u64,
}

/// A program the function waited for.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Wait {
    pub command: String,
    pub seconds: f64,
    pub count: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub profiled: Option<bool>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Link {
    pub symbol: Symbol,
    pub seconds: f64,
}

/// A slow pattern in the code.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Pattern {
    pub kind: String,
    pub line: u32,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub detail: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Import {
    pub module: String,
    pub file: Option<String>,
}

/// A call in the code. `target` is set when it calls a function of the project.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Site {
    pub name: String,
    pub target: Option<String>,
    pub line: u32,
    pub loop_depth: u32,
    pub awaited: bool,
}

/// Input or output seen during the run.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Io {
    pub kind: String,
    pub line: Option<u32>,
    pub count: u64,
    pub seconds: f64,
    pub distinct: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct Allocation {
    pub bytes: u64,
    pub count: u64,
}

/// What the code map and the run know about one function.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Facts {
    pub end_line: u32,
    pub parameters: Vec<String>,
    #[serde(rename = "async")]
    pub is_async: bool,
    pub generator: bool,
    pub effects: Vec<String>,
    pub patterns: Vec<Pattern>,
    pub imports: Vec<Import>,
    pub sites: Vec<Site>,
    pub callers: Vec<Link>,
    pub callees: Vec<Link>,
    pub io: Vec<Io>,
    pub allocation: Option<Allocation>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Location {
    pub file: String,
    pub line: u32,
    pub end_line: u32,
    pub note: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Evidence {
    pub label: String,
    pub value: String,
}

/// A cause the worker recognised.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Issue {
    pub id: String,
    pub kind: String,
    pub title: String,
    pub targets: Vec<Symbol>,
    pub share: f64,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub locations: Vec<Location>,
    pub evidence: Vec<Evidence>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub blockers: Vec<String>,
    /// `measured` when the cause was counted in the run, `inferred` when it was read from the code.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub certainty: Option<String>,
}

/// A program the measured command started.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Child {
    pub command: String,
    pub seconds: f64,
    pub count: u64,
    pub profiled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub site: Option<Symbol>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cpu_seconds: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub image: Option<String>,
}

/// What the clean run used, next to its time.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Usage {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub peak_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cpu_seconds: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub read_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub write_bytes: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Part {
    pub kind: String,
    pub share: f64,
    /// For code outside any function: the files it is in, with their part of the run.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<(String, f64)>,
}

/// Installed code the run spends time in, and the functions of the project that ask for it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Library {
    pub name: String,
    pub share: f64,
    pub callers: Vec<Caller>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Caller {
    pub symbol: Symbol,
    pub share: f64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Phases {
    pub snapshot_ms: u64,
    pub worker_ms: u64,
    pub analysis_ms: u64,
}

/// A row of a function profile from a native profiler, or from the person's own.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Row {
    pub name: String,
    pub file: String,
    pub line: Option<u32>,
    pub calls: Option<u64>,
    #[serde(rename = "self")]
    pub own: f64,
    pub total: Option<f64>,
    pub share: Option<f64>,
    pub portable: bool,
    /// Little time of its own and much spread below it.
    pub spans: bool,
    pub lines: Option<Vec<(u32, f64)>>,
    pub smells: Vec<Pattern>,
}

/// How much was seen: `replay` the functions and their calls, `profile` the functions, `workload` only
/// the whole command.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    Replay,
    Profile,
    #[default]
    Workload,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Scan {
    pub level: Level,
    pub command: String,
    pub workload: String,
    pub seconds: f64,
    /// Wall time behind the shares. The clean run has its own time in `seconds`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub profile_seconds: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub build_seconds: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub interval: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub warmup: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usage: Option<Usage>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub phases: Option<Phases>,
    pub files: u64,
    pub symbols: u64,
    pub languages: Vec<String>,
    pub probes: u64,
    pub quick: bool,
    /// The command rebuilds the program it measures.
    pub built: bool,
    /// The command starts a program that no build command of the project makes.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub prebuilt: bool,
    pub tests: bool,
    pub runs: u32,
    pub gain: f64,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub checks: Vec<String>,
    /// Whether the output of the `baseline`, `profile` and `census` runs was the same.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub stdout_checks: BTreeMap<String, bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stdout_policy: Option<Policy>,
    pub notes: Vec<String>,
    pub issues: Vec<Issue>,
    pub hot: Vec<Hot>,
    #[serde(skip_serializing_if = "HashMap::is_empty")]
    pub links: HashMap<String, Facts>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub child_processes: Vec<Child>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub account: Vec<Part>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub libraries: Vec<Library>,
    pub flame: Vec<(Vec<String>, f64)>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub profile_argv: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cargo_target: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub functions: Vec<Row>,
}

/// What `fast.toml` says about the output of the command.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Policy {
    pub mode: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub patterns: Option<u64>,
}

impl Scan {
    pub fn facts(&self, h: &Hot) -> Option<&Facts> {
        self.links.get(&h.runtime.as_ref().unwrap_or(&h.symbol).id())
    }

    /// Whether some run printed something else. Counts taken then are no evidence.
    pub fn output_changed(&self) -> bool {
        self.stdout_checks.values().any(|same| !same)
    }
}
