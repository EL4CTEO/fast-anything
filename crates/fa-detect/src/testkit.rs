//! Fixtures for the tests: a small profile, a small code map and the helpers that build them.

use fa_core::Config;
use fa_core::Graph;
use fa_core::Language;
use fa_core::SymbolRef;
use fa_core::graph::{CallSite, FileIndex, Import, LoopInfo, Smell, SmellKind, Symbol};
use fa_core::profile::{FunctionStat, IoGroup, IoKind, Origin, Profile, RunSample, Stack};
use fa_core::traits::DetectInput;

/// A profile, a code map and a configuration that tests build up and then read.
pub(crate) struct World {
    pub profile: Profile,
    pub graph: Graph,
    pub config: Config,
}

impl World {
    /// A run of `wall` seconds that exited cleanly, sampled every 10 ms.
    pub fn new(wall: f64) -> World {
        World {
            profile: Profile {
                workload: "main".into(),
                languages: vec![Language::Python],
                interval_s: 0.01,
                processes: 1,
                sample: RunSample { wall_s: wall, exit_code: Some(0), ..RunSample::default() },
                ..Profile::default()
            },
            graph: Graph::default(),
            config: Config::default(),
        }
    }

    pub fn input(&self) -> DetectInput<'_> {
        DetectInput { profile: &self.profile, graph: &self.graph, config: &self.config }
    }

    /// Adds a function stat and returns its index.
    pub fn func(&mut self, file: &str, name: &str, origin: Origin, self_s: f64, total_s: f64) -> u32 {
        self.profile.functions.push(FunctionStat {
            symbol: SymbolRef::new(file, name, 1),
            origin,
            self_s,
            total_s,
            ..FunctionStat::default()
        });
        u32::try_from(self.profile.functions.len() - 1).unwrap_or(0)
    }

    pub fn project(&mut self, file: &str, name: &str, self_s: f64, total_s: f64) -> u32 {
        self.func(file, name, Origin::Project, self_s, total_s)
    }

    pub fn library(&mut self, package: &str, name: &str, self_s: f64, total_s: f64) -> u32 {
        self.func(&format!("site-packages/{package}/core.py"), name, Origin::Library(package.into()), self_s, total_s)
    }

    pub fn edge(&mut self, caller: u32, callee: u32, total_s: f64) {
        self.profile.edges.push(fa_core::profile::Edge { caller, callee, total_s, calls: None });
    }

    pub fn stack(&mut self, frames: &[u32], self_s: f64) {
        self.profile.stacks.push(Stack { frames: frames.to_vec(), self_s });
    }

    /// Adds an outside-call group made at `line` of `file::name`.
    pub fn io(&mut self, kind: IoKind, count: u64, total_s: f64, site: (&str, &str, u32), distinct: Option<u64>) {
        self.profile.io.push(IoGroup {
            kind,
            key: format!("{kind:?} {}", self.profile.io.len()),
            count,
            total_s,
            site: Some(SymbolRef::new(site.0, site.1, 1)),
            site_line: Some(site.2),
            sample: Some("select * from orders where id = ?".into()),
            distinct,
            ..IoGroup::default()
        });
    }

    /// Adds symbols to `file` in the code map, creating the file when needed.
    pub fn code(&mut self, file: &str, symbols: Vec<Symbol>) {
        match self.graph.files.iter_mut().find(|f| f.path == file) {
            Some(f) => f.symbols.extend(symbols),
            None => self.graph.files.push(FileIndex {
                path: file.into(),
                language: Language::from_path(file).unwrap_or(Language::Python),
                hash: String::new(),
                lines: 200,
                parse_errors: 0,
                symbols,
                imports: Vec::new(),
            }),
        }
    }

    pub fn import(&mut self, file: &str, module: &str, line: u32) {
        if let Some(f) = self.graph.files.iter_mut().find(|f| f.path == file) {
            f.imports.push(Import { module: module.into(), line, top_level: true, ..Import::default() });
        }
    }
}

/// A function definition spanning `line..=end`.
pub(crate) fn sym(name: &str, line: u32, end: u32) -> Symbol {
    Symbol { name: name.into(), line, end_line: end, ..Symbol::default() }
}

/// Builder methods on [`Symbol`] so a fixture reads as one expression.
pub(crate) trait SymExt: Sized {
    fn calls(self, callee: &str, line: u32, loop_depth: u8, resolved: Option<&str>) -> Self;
    fn awaits(self, callee: &str, line: u32) -> Self;
    fn looping(self, line: u32, end: u32) -> Self;
    fn smell(self, kind: SmellKind, line: u32) -> Self;
    fn asynchronous(self) -> Self;
    fn io_effect(self, what: &str) -> Self;
}

impl SymExt for Symbol {
    fn calls(mut self, callee: &str, line: u32, loop_depth: u8, resolved: Option<&str>) -> Self {
        self.calls.push(CallSite {
            callee: callee.into(),
            line,
            loop_depth,
            awaited: false,
            resolved: resolved.map(str::to_string),
        });
        self
    }

    fn awaits(mut self, callee: &str, line: u32) -> Self {
        self.calls.push(CallSite { callee: callee.into(), line, awaited: true, ..CallSite::default() });
        self
    }

    fn looping(mut self, line: u32, end: u32) -> Self {
        self.loops.push(LoopInfo { line, end_line: end, depth: 1, over: None });
        self
    }

    fn smell(mut self, kind: SmellKind, line: u32) -> Self {
        self.smells.push(Smell { kind, line, detail: format!("{kind:?} at line {line}") });
        self
    }

    fn asynchronous(mut self) -> Self {
        self.is_async = true;
        self
    }

    fn io_effect(mut self, what: &str) -> Self {
        self.effects.io.push(what.into());
        self
    }
}

/// Every text field of every finding is filled in, plain, and every evidence value is readable.
pub(crate) fn assert_readable(findings: &[fa_core::Finding]) {
    for f in findings {
        for (what, text) in
            [("title", &f.title), ("summary", &f.summary), ("workload", &f.workload), ("basis", &f.estimate.basis)]
        {
            assert!(!text.trim().is_empty(), "{} has an empty {what}", f.id);
            assert!(!text.contains("TODO"), "{} has TODO in {what}", f.id);
            assert!(!text.contains("NaN") && !text.contains("inf"), "{} has a bad number in {what}: {text}", f.id);
        }
        assert!(f.id.starts_with(&format!("{}:", f.detector)), "{}", f.id);
        assert!(!f.evidence.is_empty() && !f.plays.is_empty(), "{}", f.id);
        assert_eq!(f.status, fa_core::finding::FindingStatus::Open);
        assert!(f.estimate.low <= f.estimate.high && f.estimate.high <= f.share + 1e-12, "{}", f.id);
        for e in &f.evidence {
            assert!(!e.label.trim().is_empty() && !e.value.trim().is_empty(), "{}: {e:?}", f.id);
            for bad in ["NaN", "inf", "Some(", "None", "{", "TODO"] {
                assert!(!e.value.contains(bad), "{}: evidence value `{}` has `{bad}`", f.id, e.value);
            }
            assert!(!e.value.starts_with('?'), "{}: {e:?}", f.id);
        }
    }
}

/// Two numbers are the same, up to rounding.
pub(crate) fn close(a: f64, b: f64) {
    assert!((a - b).abs() < 1e-9, "{a} is not {b}");
}

/// The ids of the targets of a finding.
pub(crate) fn target_ids(f: &fa_core::Finding) -> Vec<String> {
    f.targets.iter().map(fa_core::SymbolRef::id).collect()
}

/// A code map of one file where each function calls the next one.
pub(crate) fn chain_graph(names: &[&str]) -> Graph {
    let symbols = names
        .iter()
        .enumerate()
        .map(|(i, n)| Symbol {
            name: (*n).into(),
            calls: names
                .get(i + 1)
                .map(|next| CallSite {
                    callee: (*next).into(),
                    resolved: Some(format!("a.py::{next}")),
                    ..CallSite::default()
                })
                .into_iter()
                .collect(),
            ..Symbol::default()
        })
        .collect();
    Graph {
        files: vec![FileIndex {
            path: "a.py".into(),
            language: fa_core::Language::Python,
            hash: String::new(),
            lines: 10,
            parse_errors: 0,
            symbols,
            imports: vec![],
        }],
    }
}
