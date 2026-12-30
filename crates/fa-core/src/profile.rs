//! A measurement: where one run of a workload spent its time, what it asked the outside world,
//! and how much memory it took. Language-neutral; the probes of every language feed the same shape.

use crate::graph::SymbolRef;
use crate::lang::Language;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// The plain facts of one process run (also what the timing comparisons sample).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct RunSample {
    pub wall_s: f64,
    /// User plus system CPU time of the whole process tree, where the OS reports it.
    pub cpu_s: Option<f64>,
    /// Peak resident memory of the biggest process in the tree.
    pub peak_rss_bytes: Option<u64>,
    pub exit_code: Option<i32>,
    pub timed_out: bool,
}

/// Where a function comes from: only project code can be changed.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase", tag = "kind", content = "name")]
pub enum Origin {
    #[default]
    Project,
    /// An installed dependency, by package name (`sqlalchemy`, `lodash`).
    Library(String),
    /// The language runtime and its standard library.
    Runtime,
}

/// Argument fingerprints from the beginning of a single census. This is
/// descriptive only and never estimates distinct inputs for the full run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct InputPrefix {
    pub calls: u64,
    pub distinct: u64,
}

impl InputPrefix {
    pub fn valid_for(self, calls: Option<u64>, distinct_args: Option<u64>) -> bool {
        distinct_args.is_none()
            && self.calls >= 64
            && calls.is_some_and(|total| self.calls < total)
            && (1..=self.calls).contains(&self.distinct)
    }
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct FunctionStat {
    /// For project code the file is relative to the project root; otherwise as the runtime names it.
    pub symbol: SymbolRef,
    pub origin: Origin,
    /// Time in the function's own body.
    pub self_s: f64,
    /// Time in the function and everything it called.
    pub total_s: f64,
    /// How often it was called, when a census counted it (sampling alone can't say).
    pub calls: Option<u64>,
    /// How many of those calls had arguments never seen before (approximate): `calls` far above
    /// this means repeated work.
    pub distinct_args: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_prefix: Option<InputPrefix>,
    /// Seconds at each line, for project code (see [`crate::protocol::ProbeFunction::lines`]).
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub lines: BTreeMap<u32, f64>,
}

/// Caller to callee, as indices into [`Profile::functions`].
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Edge {
    pub caller: u32,
    pub callee: u32,
    pub total_s: f64,
    pub calls: Option<u64>,
}

/// One sampled call stack, outermost frame first, as indices into [`Profile::functions`].
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Stack {
    pub frames: Vec<u32>,
    pub self_s: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum IoKind {
    Sql,
    Http,
    FileRead,
    FileWrite,
    Subprocess,
    Sleep,
    Lock,
    #[default]
    Other,
}

/// Every occurrence of one kind of outside call from one place in the project's code.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct IoGroup {
    pub kind: IoKind,
    /// What makes two calls "the same": the SQL statement with its literals replaced by `?`, the
    /// HTTP method and URL without its query, the file path.
    pub key: String,
    pub count: u64,
    pub total_s: f64,
    /// The innermost project function on the stack when the call was made.
    pub site: Option<SymbolRef>,
    /// The line inside `site` that made the call.
    pub site_line: Option<u32>,
    /// One raw example, for the report.
    pub sample: Option<String>,
    /// How many different argument sets were seen (bound parameters, full URLs).
    pub distinct: Option<u64>,
    /// Direct child identities from this sampled run, used to correlate OS observations.
    #[serde(skip)]
    pub child_pids: Vec<u32>,
}

/// A process observed inside the workload's own process tree.
#[derive(Debug, Clone)]
pub struct ChildProfile {
    pub pid: u32,
    /// A project-relative image or just its basename.
    pub image: String,
    pub cpu_s: Option<f64>,
    pub wall_s: Option<f64>,
    /// Busy instruction samples, including those outside the executable's own module.
    pub samples: u64,
    pub functions: Vec<ChildFunction>,
}

#[derive(Debug, Clone)]
pub struct ChildFunction {
    pub name: String,
    pub file: Option<String>,
    pub line: Option<u32>,
    pub samples: u64,
}

/// What importing or requiring one module cost at start-up.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ImportStat {
    pub module: String,
    pub origin: Origin,
    pub self_s: f64,
    pub total_s: f64,
    /// The project module that pulled it in first.
    pub imported_by: Option<String>,
    /// The file it was loaded from, for a project module.
    pub file: Option<String>,
    /// The top-level line of a project file that loaded it, when the line itself did and not a
    /// library behind it.
    pub site_file: Option<String>,
    pub site_line: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AllocStat {
    pub symbol: SymbolRef,
    pub bytes: u64,
    pub count: u64,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct TestStat {
    pub id: String,
    /// The test's file, relative to the project root, when the runner says it.
    pub file: Option<String>,
    pub duration_s: f64,
    /// `passed`, `failed`, `skipped`, `error`.
    pub outcome: String,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Profile {
    /// Run id: `m` followed by the start time in base 36, unique in one project.
    pub id: String,
    pub workload: String,
    pub commit: Option<String>,
    /// The working tree had uncommitted changes.
    pub dirty: bool,
    pub started_ms: u64,
    pub languages: Vec<Language>,
    /// The whole run, probe included.
    pub sample: RunSample,
    /// The same workload without the probe (median of a few runs), when it was calibrated.
    pub clean_wall_s: Option<f64>,
    /// Whether stdout in each measured phase matched a clean run. Omitted
    /// for unobserved phases or workloads that explicitly ignore stdout.
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub stdout_checks: std::collections::BTreeMap<String, bool>,
    /// Seconds between stack samples.
    pub interval_s: f64,
    /// Processes that reported.
    pub processes: u32,
    pub functions: Vec<FunctionStat>,
    pub edges: Vec<Edge>,
    pub stacks: Vec<Stack>,
    pub io: Vec<IoGroup>,
    pub imports: Vec<ImportStat>,
    pub allocs: Vec<AllocStat>,
    pub tests: Vec<TestStat>,
    /// Things the user should know about this measurement, in plain words.
    pub notes: Vec<String>,
}

impl Profile {
    /// The wall time shares are computed against: the sampled time of the busiest process, falling
    /// back to the run's wall clock.
    pub fn wall(&self) -> f64 {
        self.sample.wall_s
    }

    /// `seconds` as a share of the run, between 0 and 1.
    pub fn share(&self, seconds: f64) -> f64 {
        let wall = self.wall();
        if wall > 0.0 { (seconds / wall).clamp(0.0, 1.0) } else { 0.0 }
    }

    pub fn function(&self, symbol_id: &str) -> Option<&FunctionStat> {
        self.functions.iter().find(|f| f.symbol.id() == symbol_id)
    }

    /// Project functions, the one with the most total time first.
    pub fn project_functions(&self) -> Vec<&FunctionStat> {
        let mut list: Vec<&FunctionStat> = self.functions.iter().filter(|f| f.origin == Origin::Project).collect();
        list.sort_by(|a, b| b.total_s.total_cmp(&a.total_s));
        list
    }

    /// Seconds spent waiting on the outside world, by kind.
    pub fn io_seconds(&self, kind: IoKind) -> f64 {
        self.io.iter().filter(|g| g.kind == kind).map(|g| g.total_s).sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shares_and_lookups() {
        let f = |file: &str, name: &str, origin, total_s| FunctionStat {
            symbol: SymbolRef::new(file, name, 1),
            origin,
            total_s,
            ..FunctionStat::default()
        };
        let p = Profile {
            sample: RunSample { wall_s: 2.0, ..RunSample::default() },
            functions: vec![
                f("a.py", "slow", Origin::Project, 1.5),
                f("json/decoder.py", "decode", Origin::Runtime, 1.0),
                f("a.py", "main", Origin::Project, 2.0),
            ],
            io: vec![IoGroup { kind: IoKind::Sql, total_s: 0.5, count: 300, ..IoGroup::default() }],
            ..Profile::default()
        };
        assert_eq!(p.share(1.5), 0.75);
        assert_eq!(p.share(9.0), 1.0);
        assert_eq!(p.project_functions().iter().map(|f| f.symbol.name.as_str()).collect::<Vec<_>>(), ["main", "slow"]);
        assert!(p.function("a.py::slow").is_some() && p.function("a.py::nope").is_none());
        assert_eq!(p.io_seconds(IoKind::Sql), 0.5);
        let json = serde_json::to_string(&p.functions[1].origin).unwrap();
        assert_eq!(json, r#"{"kind":"runtime"}"#);
        assert_eq!(
            serde_json::to_string(&Origin::Library("lodash".into())).unwrap(),
            r#"{"kind":"library","name":"lodash"}"#
        );
    }
}
