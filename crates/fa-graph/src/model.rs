//! The neutral facts a language walker collects from one function body. The smell rules read only
//! these, so Python and JavaScript share them.

use std::collections::{HashMap, HashSet};

/// One argument of a call, reduced to what the rules need.
#[derive(Debug, Clone, Default)]
pub(crate) struct Arg {
    /// The source text, on one line.
    pub text: String,
    /// A literal value (string without interpolation, number, `None`, `true`...).
    pub literal: bool,
    /// A string literal.
    pub is_str: bool,
    /// The value of an integer literal.
    pub int: Option<i64>,
    /// Names read in it (not attribute names).
    pub roots: Vec<String>,
    /// A function expression (`x => ..`, `function () {..}`, `lambda`).
    pub func: bool,
}

/// How much a call touches the outside world.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum IoKind {
    /// Changes or waits on the outside (writes, network, database, subprocess).
    Heavy,
    /// Reads from the outside (files, network): the same read twice is repeated work.
    Read,
    /// Output and handle operations (print, logging, `f.write`): io, but never worth a smell alone.
    Quiet,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct CallFact {
    pub callee: String,
    /// The callee with its first name replaced through the file's imports (`np.sum` -> `numpy.sum`).
    pub canon: String,
    pub line: u32,
    /// Indexes into `Scan::loops`, outermost first.
    pub loops: Vec<usize>,
    pub awaited: bool,
    pub args: Vec<Arg>,
    /// The name at the root of the callee (`a` in `a.b.c`), when it is a plain name.
    pub root: Option<String>,
    /// The callee is `x.method(...)` and the call chain under `x` has only literal arguments.
    pub recv_literal: bool,
    pub io: Option<IoKind>,
    /// The call is `new X(...)`.
    pub is_new: bool,
    /// The one-line source of the call.
    pub source: String,
    /// It sits where the code leaves for good right after it (`return`, `throw`, or the one loop's `break`),
    /// so it runs at most once however long the loop is: an error path, not work on every pass.
    pub once: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LoopKind {
    For,
    While,
    Comprehension,
    Callback,
}

#[derive(Debug, Clone)]
pub(crate) struct LoopFact {
    pub kind: LoopKind,
    pub line: u32,
    pub end_line: u32,
    /// 1 for an outermost loop.
    pub depth: u8,
    /// The loop this one sits in.
    pub parent: Option<usize>,
    /// A plain name or attribute being iterated (after unwrapping `enumerate`, `.items()`...).
    pub over: Option<String>,
    /// Names read in the iterable.
    pub over_roots: Vec<String>,
    /// The iterable is `range(...)` (or similar) with a literal bound no bigger than 16, or a slice
    /// that takes a few items (`rows[:2]`, `rows.slice(0, 2)`): too short for a nested loop to matter.
    pub small_range: bool,
    /// The iterable is a `range(...)` call.
    pub is_range: bool,
    /// Names bound anywhere inside the loop (targets and assignments).
    pub bound: HashSet<String>,
    /// The body can leave early (`break`, `return`) or is an `await for`.
    pub exits_early: bool,
    /// One-line header of the loop, for details.
    pub header: String,
}

/// `x in name`, `name.index(x)`, `name.includes(x)` and friends inside a loop.
#[derive(Debug, Clone, Default)]
pub(crate) struct SearchFact {
    pub line: u32,
    pub loops: Vec<usize>,
    /// The collection searched, as a plain name or attribute path.
    pub collection: String,
    pub collection_root: String,
    /// The searched value is a string literal.
    pub needle_is_str: bool,
    pub source: String,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct ConcatFact {
    pub line: u32,
    pub loops: Vec<usize>,
    pub name: String,
    pub source: String,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct AwaitFact {
    pub line: u32,
    /// Enclosing loops that make the awaits run one after the other.
    pub loops: Vec<usize>,
    pub source: String,
}

/// Where one function's code sits in the source text (bytes of the text that was parsed).
#[derive(Debug, Clone)]
pub(crate) struct FnSpan {
    /// Dotted name inside the file, as in `Symbol::name`.
    pub name: String,
    /// 1-based line of the definition, as in `Symbol::line`.
    pub line: u32,
    /// The node that has the parameters and the body.
    pub node: std::ops::Range<usize>,
    /// The whole definition: decorators, signature and body.
    pub outer: std::ops::Range<usize>,
}

/// What a name is known to hold.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Container {
    Set,
    Dict,
    Deque,
    List,
    /// A list or array written out as a few literals (`["a", "b"]`): searching it costs nothing.
    Tiny,
    Str,
}

/// Everything collected from one function body.
#[derive(Debug, Default)]
pub(crate) struct Scan {
    pub calls: Vec<CallFact>,
    pub loops: Vec<LoopFact>,
    pub searches: Vec<SearchFact>,
    pub concats: Vec<ConcatFact>,
    pub awaits: Vec<AwaitFact>,
    /// Names initialised from a string, and the line of the initialisation.
    pub string_vars: HashMap<String, u32>,
    pub containers: HashMap<String, Container>,
    /// Names that were a set, dictionary or string at one point and a list or deque at another:
    /// which one a later search sees is not known.
    pub mixed: HashSet<String>,
    /// For each name that held a container: whether it ever held one with a fast lookup, and whether
    /// it ever held one that is walked.
    pub kinds_seen: HashMap<String, (bool, bool)>,
    /// Every name mentioned (for the memo check).
    pub idents: HashSet<String>,
    pub has_return_value: bool,
    pub is_generator: bool,
    /// How many times each name is bound in the body (assignments, loop and `with`/`catch` targets,
    /// destructuring, imports, nested definitions).
    pub bound: HashMap<String, u32>,
    /// Variables assigned from `Class(...)` / `new Class(...)`: (variable, class as written).
    pub instances: Vec<(String, String)>,
}

impl Container {
    /// True for the kinds that answer "is it in there" without walking (set, dictionary, string and
    /// a few literals).
    pub(crate) fn has_fast_lookup(self) -> bool {
        matches!(self, Container::Set | Container::Dict | Container::Str | Container::Tiny)
    }
}

impl Scan {
    /// Records what `name` holds after an assignment (`None` when it is not a known container).
    pub(crate) fn note_container(&mut self, name: &str, kind: Option<Container>) {
        let Some(k) = kind else {
            self.containers.remove(name);
            return;
        };
        self.containers.insert(name.to_string(), k);
        let seen = self.kinds_seen.entry(name.to_string()).or_insert((false, false));
        if k.has_fast_lookup() {
            seen.0 = true;
        } else {
            seen.1 = true;
        }
        if seen.0 && seen.1 {
            self.mixed.insert(name.to_string());
        }
    }
}
