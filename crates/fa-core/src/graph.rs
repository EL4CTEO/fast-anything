//! The code map: every function of the project, what it calls, what it imports and what it does to
//! the world. Built by `fa-graph` from tree-sitter parses; read by the detectors and the plays.

use crate::lang::Language;
use serde::{Deserialize, Serialize};

/// A function, method or class, named the same way everywhere: by file and by its dotted name
/// inside that file. The line is a convenience and never part of the identity.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct SymbolRef {
    /// Relative to the project root, forward slashes.
    pub file: String,
    /// `parse`, `Cart.total`, `make_app.<locals>.handler`.
    pub name: String,
    /// 1-based line of the definition, 0 when unknown.
    pub line: u32,
}

impl SymbolRef {
    pub fn new(file: impl Into<String>, name: impl Into<String>, line: u32) -> Self {
        SymbolRef { file: crate::norm_path(&file.into()), name: name.into(), line }
    }

    /// `shop/orders.py::Cart.total`: stable when lines move, unique in a project.
    pub fn id(&self) -> String {
        format!("{}::{}", self.file, self.name)
    }

    /// The reverse of [`SymbolRef::id`] (the line comes back as 0).
    pub fn parse_id(id: &str) -> Option<SymbolRef> {
        let (file, name) = id.split_once("::")?;
        (!file.is_empty() && !name.is_empty()).then(|| SymbolRef {
            file: file.to_string(),
            name: name.to_string(),
            line: 0,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SymbolKind {
    #[default]
    Function,
    Method,
    StaticMethod,
    ClassMethod,
    /// A getter, setter or `@property`.
    Accessor,
    Class,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Param {
    pub name: String,
    /// The annotation as written, if any.
    pub type_hint: Option<String>,
    /// The default value as written, if any.
    pub default: Option<String>,
    /// `*args`, `...rest`.
    pub variadic: bool,
    /// `**kwargs`.
    pub keyword_variadic: bool,
    pub keyword_only: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct CallSite {
    /// The callee as written: `helper`, `self.total`, `utils.parse`, `json.loads`.
    pub callee: String,
    pub line: u32,
    /// How many loops (or comprehensions, or `.map`-style callbacks) surround the call.
    pub loop_depth: u8,
    pub awaited: bool,
    /// The project symbol it means, when that can be told from the source ([`SymbolRef::id`]).
    pub resolved: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct LoopInfo {
    pub line: u32,
    pub end_line: u32,
    /// 1 for an outermost loop.
    pub depth: u8,
    /// What it iterates over, when that is a plain name or attribute: the name itself, also when
    /// the loop goes over a slice or a view of it (`items[:n]`, `enumerate(items)`, `items.slice(1)`,
    /// `Object.entries(items)`).
    pub over: Option<String>,
}

/// What a function does besides computing its result. Each list holds the evidence as written in
/// the source (`open`, `requests.get`, `time.time`, `self.cache`), so a report can show why.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Effects {
    /// Files, network, databases, subprocesses, stdin/stdout.
    pub io: Vec<String>,
    /// Clock, randomness, environment, ids of objects.
    pub nondeterministic: Vec<String>,
    /// Module-level or static state it assigns.
    pub writes_global: Vec<String>,
    /// Module-level mutable state it reads.
    pub reads_global: Vec<String>,
    /// Parameters it changes in place.
    pub mutates_params: Vec<String>,
    /// Attributes of `self` / `this` it reads or writes.
    pub reads_self: Vec<String>,
    pub writes_self: Vec<String>,
}

impl Effects {
    /// Nothing but arguments in and a value out, as far as the source shows.
    pub fn is_pure(&self) -> bool {
        self.io.is_empty()
            && self.nondeterministic.is_empty()
            && self.writes_global.is_empty()
            && self.mutates_params.is_empty()
            && self.writes_self.is_empty()
    }
}

/// A pattern in the source that is slow when the code around it is hot. On its own a smell proves
/// nothing: detectors only report one when the measurement says the place matters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SmellKind {
    /// A loop over a collection inside a loop over the same or a related collection.
    NestedLoop,
    /// `x in some_list`, `array.includes`, `indexOf` inside a loop.
    LinearSearchInLoop,
    /// Building a string with `+=` in a loop.
    StringConcatInLoop,
    /// Compiling a regular expression inside a loop or a hot function.
    RegexCompileInLoop,
    /// Sorting inside a loop.
    SortInLoop,
    /// A database or network call inside a loop.
    IoInLoop,
    /// `await` inside a loop where the iterations don't depend on each other.
    AwaitInLoop,
    /// `copy.deepcopy`, `structuredClone`, `JSON.parse(JSON.stringify(..))` inside a loop.
    DeepCopyInLoop,
    /// Encoding or decoding JSON (or pickle, YAML) inside a loop.
    SerializeInLoop,
    /// `list.insert(0, ..)`, `list.pop(0)`, `array.shift()`, `array.unshift()` inside a loop.
    QueueOnArrayInLoop,
    /// A recursive function with overlapping subproblems and no memo.
    RecursionWithoutMemo,
    /// Reading the same file or computing the same value on every call.
    RepeatedWork,
    /// A heavy module imported at the top of a file that only one rarely-used function needs.
    HeavyTopLevelImport,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Smell {
    pub kind: SmellKind,
    pub line: u32,
    /// The piece of source that shows it, one line.
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Symbol {
    /// Dotted name inside the file (see [`SymbolRef::name`]).
    pub name: String,
    pub kind: SymbolKind,
    pub line: u32,
    pub end_line: u32,
    pub params: Vec<Param>,
    /// The return annotation as written, if any.
    pub returns: Option<String>,
    pub is_async: bool,
    pub is_generator: bool,
    /// Reachable from outside the file: exported, or public by the language's convention.
    pub exported: bool,
    pub decorators: Vec<String>,
    pub calls: Vec<CallSite>,
    pub loops: Vec<LoopInfo>,
    pub effects: Effects,
    pub smells: Vec<Smell>,
    /// Hash of the definition's text: changes when, and only when, the body or signature does.
    pub body_hash: String,
}

impl Symbol {
    pub fn is_callable(&self) -> bool {
        self.kind != SymbolKind::Class
    }

    /// Lines of the definition.
    pub fn lines(&self) -> u32 {
        self.end_line.saturating_sub(self.line) + 1
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Import {
    /// The module as written: `os.path`, `./utils`, `lodash`.
    pub module: String,
    /// The names taken from it (`*` for everything, empty for the module itself).
    pub names: Vec<String>,
    pub line: u32,
    /// At the top of the file, so it runs at start-up.
    pub top_level: bool,
    /// Only the insides of functions use what it brings, so the first of them could load it (Python).
    pub deferrable: bool,
    /// The project file it means, when it is one.
    pub resolved: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileIndex {
    /// Relative to the project root, forward slashes.
    pub path: String,
    pub language: Language,
    /// Hash of the file's bytes: an unchanged file is never parsed again.
    pub hash: String,
    pub lines: u32,
    /// Syntax errors tree-sitter recovered from; the index of such a file is best-effort.
    pub parse_errors: u32,
    pub symbols: Vec<Symbol>,
    pub imports: Vec<Import>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Graph {
    pub files: Vec<FileIndex>,
}

impl Graph {
    pub fn file(&self, path: &str) -> Option<&FileIndex> {
        self.files.iter().find(|f| f.path == path)
    }

    /// Every symbol with the file it lives in.
    pub fn symbols(&self) -> impl Iterator<Item = (&FileIndex, &Symbol)> {
        self.files.iter().flat_map(|f| f.symbols.iter().map(move |s| (f, s)))
    }

    /// The symbol with this [`SymbolRef::id`].
    pub fn find(&self, id: &str) -> Option<(&FileIndex, &Symbol)> {
        let (file, name) = id.split_once("::")?;
        let f = self.file(file)?;
        f.symbols.iter().find(|s| s.name == name).map(|s| (f, s))
    }

    /// The innermost symbol of `file` whose definition spans `line`.
    pub fn enclosing(&self, file: &str, line: u32) -> Option<&Symbol> {
        self.file(file)?
            .symbols
            .iter()
            .filter(|s| s.is_callable() && s.line <= line && line <= s.end_line)
            .min_by_key(|s| s.lines())
    }

    /// Ids of the project symbols `id` calls directly (resolved calls only), without duplicates.
    pub fn callees(&self, id: &str) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        if let Some((_, s)) = self.find(id) {
            for c in s.calls.iter().filter_map(|c| c.resolved.as_ref()) {
                if !out.contains(c) {
                    out.push(c.clone());
                }
            }
        }
        out
    }

    /// Ids of the symbols that call `id` directly, each with the call site.
    pub fn callers(&self, id: &str) -> Vec<(String, &CallSite)> {
        let mut out = Vec::new();
        for (f, s) in self.symbols() {
            for c in s.calls.iter().filter(|c| c.resolved.as_deref() == Some(id)) {
                out.push((format!("{}::{}", f.path, s.name), c));
            }
        }
        out
    }

    /// `id` and every project symbol reachable from it through resolved calls, `id` first.
    pub fn reachable(&self, id: &str) -> Vec<String> {
        let mut seen = vec![id.to_string()];
        let mut at = 0;
        while at < seen.len() {
            for next in self.callees(&seen[at]) {
                if !seen.contains(&next) {
                    seen.push(next);
                }
            }
            at += 1;
        }
        seen
    }

    /// The effects of `id` together with those of everything it reaches.
    pub fn deep_effects(&self, id: &str) -> Effects {
        let mut all = Effects::default();
        for sid in self.reachable(id) {
            if let Some((_, s)) = self.find(&sid) {
                let e = &s.effects;
                all.io.extend(e.io.iter().cloned());
                all.nondeterministic.extend(e.nondeterministic.iter().cloned());
                all.writes_global.extend(e.writes_global.iter().cloned());
                all.reads_global.extend(e.reads_global.iter().cloned());
                if sid == id {
                    all.mutates_params.extend(e.mutates_params.iter().cloned());
                    all.reads_self.extend(e.reads_self.iter().cloned());
                    all.writes_self.extend(e.writes_self.iter().cloned());
                }
            }
        }
        for list in [&mut all.io, &mut all.nondeterministic, &mut all.writes_global, &mut all.reads_global] {
            list.sort();
            list.dedup();
        }
        all
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sym(name: &str, line: u32, end: u32, calls: &[&str]) -> Symbol {
        Symbol {
            name: name.into(),
            line,
            end_line: end,
            calls: calls
                .iter()
                .map(|c| CallSite { callee: (*c).into(), resolved: Some(format!("a.py::{c}")), ..CallSite::default() })
                .collect(),
            ..Symbol::default()
        }
    }

    #[test]
    fn ids_round_trip() {
        let r = SymbolRef::new("shop\\orders.py", "Cart.total", 12);
        assert_eq!(r.id(), "shop/orders.py::Cart.total");
        assert_eq!(SymbolRef::parse_id(&r.id()).unwrap().name, "Cart.total");
        assert!(SymbolRef::parse_id("nothing").is_none());
    }

    #[test]
    fn walking_the_map() {
        let mut leaf = sym("leaf", 20, 25, &[]);
        leaf.effects.io.push("open".into());
        let g = Graph {
            files: vec![FileIndex {
                path: "a.py".into(),
                language: Language::Python,
                hash: String::new(),
                lines: 30,
                parse_errors: 0,
                symbols: vec![sym("main", 1, 8, &["mid", "mid"]), sym("mid", 10, 18, &["leaf", "main"]), leaf],
                imports: vec![],
            }],
        };
        assert_eq!(g.callees("a.py::main"), ["a.py::mid"]);
        assert_eq!(g.callers("a.py::leaf").len(), 1);
        assert_eq!(g.reachable("a.py::main"), ["a.py::main", "a.py::mid", "a.py::leaf"]);
        assert_eq!(g.enclosing("a.py", 12).unwrap().name, "mid");
        assert!(g.find("a.py::mid").unwrap().1.effects.is_pure());
        assert_eq!(g.deep_effects("a.py::main").io, ["open"]);
        assert!(!g.deep_effects("a.py::main").is_pure());
    }
}
