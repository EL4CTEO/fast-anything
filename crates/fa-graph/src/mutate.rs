//! Planted bugs: small wrong versions of one function, for the referee's control.
//!
//! The referee runs its recorded and generated cases against these versions. When the cases cannot
//! tell a wrong version from the right one, a pass on them means little, so a planted bug has to be
//! a plausible small mistake that changes what the code does, not noise.
//!
//! How it works:
//!
//! 1. The file is parsed and the function found by its dotted name (the same names the map uses).
//! 2. Every site in the body where one of the catalogue's changes can be made is listed, in source
//!    order, as exact byte edits. Signatures, default values, decorators, docstrings, comments,
//!    string literals and type annotations are never entered.
//! 3. `max` of them are chosen: round-robin over the kinds present (boundary, constant and
//!    off-by-one first, because those are the bugs weak cases miss), and within a kind the site
//!    farthest from the lines already chosen, so the bugs spread over the body. Ties are broken
//!    from the seed, so the same inputs always give the same list.
//! 4. Each chosen version is parsed again. One that no longer parses, or that reads the same
//!    without its spaces, is dropped and the next candidate of that kind takes its place.
//!
//! Choices worth knowing:
//!
//! - A removed statement that stood alone on its line takes the whole line with it. In Python a
//!   statement that is alone in its block, or shares its line with other code, becomes `pass`. In
//!   JavaScript a statement that is not in a block becomes `{}`.
//! - Calls that only print or log are never dropped: removing them changes no result, so it would
//!   plant nothing. That means `print`, `console.*`, and a log-level method (`info`, `warning`,
//!   `error`, ...) on a receiver called `logger`, `logging` or `log`. A list that is merely named
//!   `warnings` or `log` (`log.append(x)`) or `form.error(...)` is dropped like any other call.
//! - A string, a list or a set used with `+`, `-`, `*`, `%`, `+=` is left alone: `"a" - "b"` is an
//!   error that any case catches, not a plausible bug. What counts as one is a light guess: a
//!   literal, a name assigned from one (or from `str(..)`, `list(..)`, `.join(..)`, `.split(..)`,
//!   `.map(..)` and the like) or declared as `str`, `string`, `list[..]`, `T[]`; an operand whose
//!   type the code does not show (a parameter without a type, the result of a project function) is
//!   not known, so a few mutants may still be crashes. The referee should not count a crash that
//!   happens before any result as proof that the cases are sharp.
//! - An index or a bound is moved by one only when it reads like a number (a literal, a name such
//!   as `i` or `count`, a loop variable, `len(x)`, arithmetic), not for `table[key]`.
//! - A change that could make a loop run forever is not offered when the code shows it: dropping or
//!   reversing a statement that steps a name tested by an enclosing `while` condition, dropping
//!   `q.pop()` under `while q`, dropping the `break` of `while True`, or stepping a name that an
//!   `if` inside a `while True` / `for (;;)` tests (the usual way out of it). A loop whose way out
//!   the code does not show can still hang, so the referee must run every planted bug under a
//!   time limit.
//! - Index moves are offered for any bare name that holds a position: the loop variable of `range`
//!   or `enumerate`, a name set from a number or a count (`x = 0`, `n = len(a)`, `x += 1`, `i++`),
//!   or a name on a list of usual ones (`i`, `idx`, `count`, ...). `grid[y][x]` works when `y` and
//!   `x` are such names.
//! - JavaScript `i++` / `i--` are dropped and reversed like `+=` / `-=`, except in the step of a
//!   `for (;;)` header, where it could hang.
//! - The choice costs about the number of sites times `max`. A file too deeply nested to be read
//!   (about 4000 levels, generated code) gives an empty list, the same as a function with nothing
//!   to change.
//! - When a file defines the same name twice (a property and its setter), the bugs are planted in
//!   all the definitions.

use crate::model::FnSpan;
use crate::text::u32_of;
use fa_core::lang::Language;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use tree_sitter::Node;

/// One wrong version of a function: the file with exactly one small bug planted in it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Mutant {
    /// `m1`, `m2`, ... in output order.
    pub id: String,
    /// What was done, in plain words: `flipped comparison`, `dropped statement`.
    pub kind: String,
    /// 1-based line of the change.
    pub line: u32,
    /// The changed line as it was, trimmed, at most 160 characters.
    pub before: String,
    /// The same line with the bug in it, trimmed, at most 160 characters. Empty when the bug
    /// removed the line.
    pub after: String,
    /// The whole file with this one bug planted.
    pub text: String,
}

/// The families of change. The order is the order of the round-robin.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Cat {
    Boundary,
    Constant,
    OffByOne,
    Comparison,
    Arithmetic,
    Logic,
    Dropped,
    Return,
    Order,
}

const ROUND: [Cat; 9] = [
    Cat::Boundary,
    Cat::Constant,
    Cat::OffByOne,
    Cat::Comparison,
    Cat::Arithmetic,
    Cat::Logic,
    Cat::Dropped,
    Cat::Return,
    Cat::Order,
];

impl Cat {
    fn label(self) -> &'static str {
        match self {
            Cat::Boundary => "moved boundary",
            Cat::Constant => "changed constant",
            Cat::OffByOne => "off by one",
            Cat::Comparison => "flipped comparison",
            Cat::Arithmetic => "changed arithmetic",
            Cat::Logic => "changed logic",
            Cat::Dropped => "dropped statement",
            Cat::Return => "changed return",
            Cat::Order => "changed order",
        }
    }
}

/// Replace the bytes `start..end` with `with`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct Edit {
    start: usize,
    end: usize,
    with: String,
}

/// One possible bug: its family and the edits that make it (sorted, not overlapping).
#[derive(Debug, Clone)]
struct Site {
    cat: Cat,
    edits: Vec<Edit>,
    /// The change deletes its line, so there is no "after" line to show.
    removes_line: bool,
}

/// Up to `max` wrong versions of `symbol` (its dotted name inside the file, as `SymbolRef::name`
/// has it), each the original file with exactly one small bug planted in the function's body.
///
/// An unknown symbol, or a body with nothing to change, gives an empty list. The same inputs give
/// the same list: `seed` only decides between equally good choices. Every version parses without a
/// new syntax error and differs from the original once spaces are ignored. See the module notes for
/// what is never touched and what is left out on purpose.
pub fn plant_bugs(text: &str, language: Language, symbol: &str, max: u32, seed: u64) -> Vec<Mutant> {
    if max == 0 {
        return Vec::new();
    }
    let paths: &[&str] = match language {
        Language::Python => &["m.py"],
        Language::JavaScript => &["m.js"],
        Language::TypeScript => &["m.ts", "m.tsx"],
        // The rules below know Python and JavaScript operators only.
        Language::Rust
        | Language::C
        | Language::Cpp
        | Language::CSharp
        | Language::Go
        | Language::Ruby
        | Language::Php
        | Language::PowerShell
        | Language::Java
        | Language::R
        | Language::Swift
        | Language::Kotlin
        | Language::Vue
        | Language::Svelte
        | Language::Dart
        | Language::Scala
        | Language::Lua
        | Language::GDScript
        | Language::Shell
        | Language::Blood => {
            return Vec::new();
        }
    };
    // A `.tsx` file only parses cleanly with the TSX grammar: take the one with fewer errors.
    let mut best: Option<(&str, crate::Parsed<'_>)> = None;
    for path in paths {
        let Some(parsed) = crate::parse_with_spans(path, text, language) else { continue };
        let clean = parsed.errors == 0;
        if best.as_ref().is_none_or(|(_, b)| parsed.errors < b.errors) {
            best = Some((path, parsed));
        }
        if clean {
            break;
        }
    }
    let Some((path, parsed)) = best else { return Vec::new() };
    let bom = &text[..text.len() - parsed.src.len()];
    let run = || plant(&parsed, path, language, bom, symbol, max, seed);
    if parsed.depth <= crate::DEEP_TREE {
        return run();
    }
    std::thread::scope(|s| {
        std::thread::Builder::new()
            .stack_size(256 * 1024 * 1024)
            .spawn_scoped(s, run)
            .ok()
            .and_then(|h| h.join().ok())
            .unwrap_or_default()
    })
}

fn plant(
    parsed: &crate::Parsed<'_>,
    path: &str,
    language: Language,
    bom: &str,
    symbol: &str,
    max: u32,
    seed: u64,
) -> Vec<Mutant> {
    let src = parsed.src;
    let spans: Vec<&FnSpan> = parsed.spans.iter().filter(|s| s.name == symbol).collect();
    if spans.is_empty() {
        return Vec::new();
    }
    let mut scanner = Scanner {
        src,
        py: language == Language::Python,
        numeric: HashSet::new(),
        stringy: HashSet::new(),
        sites: Vec::new(),
    };
    let root = parsed.tree.root_node();
    for span in spans {
        if let Some(f) = function_node(root, &span.node) {
            scanner.function(f);
        }
    }
    let mut sites = scanner.sites;
    sites.sort_by_key(|s| s.edits.first().map_or(0, |e| e.start));
    let mut seen: HashSet<Vec<Edit>> = HashSet::new();
    sites.retain(|s| {
        let same = s.edits.iter().all(|e| src.get(e.start..e.end).is_some_and(|old| old == e.with));
        !same && seen.insert(s.edits.clone())
    });

    let lines = LineIndex::new(src);
    let site_lines: Vec<u32> = sites.iter().map(|s| lines.line_of(s.edits.first().map_or(0, |e| e.start))).collect();
    let mut pools: Vec<(Cat, Vec<usize>)> = ROUND
        .iter()
        .map(|c| (*c, (0..sites.len()).filter(|&i| sites.get(i).is_some_and(|s| s.cat == *c)).collect()))
        .collect();
    pools.retain(|(_, p)| !p.is_empty());

    let want = usize::try_from(max).unwrap_or(usize::MAX);
    let mut chosen: Vec<usize> = Vec::new();
    // For each site, how far (in lines) it is from the nearest chosen one: kept up to date after
    // every pick, so choosing costs sites times `max` and not more.
    let mut near: Vec<u32> = vec![u32::MAX; sites.len()];
    let mut texts: Vec<String> = Vec::new();
    'rounds: while chosen.len() < want && pools.iter().any(|(_, p)| !p.is_empty()) {
        for (_, pool) in &mut pools {
            if chosen.len() >= want {
                break 'rounds;
            }
            while !pool.is_empty() {
                let pick = best_of(pool, &near, seed);
                let Some(at) = pool.iter().position(|&i| i == pick) else { break };
                pool.remove(at);
                let Some(site) = sites.get(pick) else { continue };
                let text = apply(src, &site.edits);
                if !still_good(&text, path, language, parsed, src) {
                    continue;
                }
                chosen.push(pick);
                let line = site_lines.get(pick).copied().unwrap_or(0);
                for (n, l) in near.iter_mut().zip(&site_lines) {
                    *n = (*n).min(l.abs_diff(line));
                }
                texts.push(text);
                break;
            }
        }
    }

    let mut order: Vec<usize> = (0..chosen.len()).collect();
    order.sort_by_key(|&k| {
        chosen.get(k).and_then(|&i| sites.get(i)).and_then(|s| s.edits.first()).map_or(0, |e| e.start)
    });
    let mut out = Vec::new();
    for (n, k) in order.into_iter().enumerate() {
        let (Some(&i), Some(mutated)) = (chosen.get(k), texts.get_mut(k)) else { continue };
        let Some(site) = sites.get(i) else { continue };
        let start = site.edits.first().map_or(0, |e| e.start);
        let before = line_text(src, start);
        let after = if site.removes_line { String::new() } else { line_text(mutated, start) };
        let text = if bom.is_empty() { std::mem::take(mutated) } else { format!("{bom}{mutated}") };
        out.push(Mutant {
            id: format!("m{}", n + 1),
            kind: site.cat.label().to_string(),
            line: lines.line_of(start),
            before,
            after,
            text,
        });
    }
    out
}

/// The function node whose parameters-and-body range is `range`.
fn function_node<'t>(root: Node<'t>, range: &std::ops::Range<usize>) -> Option<Node<'t>> {
    let mut n = root.descendant_for_byte_range(range.start, range.end)?;
    loop {
        if n.byte_range() == *range && n.child_by_field_name("body").is_some() {
            return Some(n);
        }
        n = n.parent()?;
        if n.start_byte() > range.start || n.end_byte() < range.end {
            return None;
        }
    }
}

/// True when the new text is a version worth keeping: no new syntax error, and not the same code.
fn still_good(text: &str, path: &str, language: Language, parsed: &crate::Parsed<'_>, original: &str) -> bool {
    let squeeze = |s: &str| -> String { s.chars().filter(|c| !c.is_whitespace()).collect() };
    if squeeze(text) == squeeze(original) {
        return false;
    }
    crate::parse_tree(path, text, language).is_some_and(|t| crate::tree_stats(t.root_node()).0 <= parsed.errors)
}

fn apply(src: &str, edits: &[Edit]) -> String {
    let mut out = String::with_capacity(src.len() + 16);
    let mut at = 0usize;
    for e in edits {
        out.push_str(src.get(at..e.start).unwrap_or(""));
        out.push_str(&e.with);
        at = e.end;
    }
    out.push_str(src.get(at..).unwrap_or(""));
    out
}

// ----------------------------------------------------------------------------------------------
// choosing

fn splitmix(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9e37_79b9_7f4a_7c15);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

/// The site of `pool` farthest (in lines) from the lines already chosen (`near` holds each site's
/// distance to the nearest one); the seed decides ties.
fn best_of(pool: &[usize], near: &[u32], seed: u64) -> usize {
    let far = |i: usize| near.get(i).copied().unwrap_or(0);
    let tie = |i: usize| splitmix(seed ^ splitmix(i as u64));
    pool.iter().copied().max_by(|&a, &b| far(a).cmp(&far(b)).then(tie(b).cmp(&tie(a)))).unwrap_or(0)
}

// ----------------------------------------------------------------------------------------------
// text and lines

struct LineIndex {
    starts: Vec<usize>,
}

impl LineIndex {
    fn new(src: &str) -> Self {
        let mut starts = vec![0];
        starts.extend(src.match_indices('\n').map(|(i, _)| i + 1));
        LineIndex { starts }
    }

    /// 1-based line of a byte offset.
    fn line_of(&self, offset: usize) -> u32 {
        u32_of(self.starts.partition_point(|&s| s <= offset))
    }
}

/// The line holding `offset`, trimmed and cut to 160 characters.
fn line_text(text: &str, offset: usize) -> String {
    let head = text.get(..offset).unwrap_or("");
    let start = head.rfind('\n').map_or(0, |i| i + 1);
    let rest = text.get(start..).unwrap_or("");
    let line = rest.split('\n').next().unwrap_or("").trim();
    if line.chars().count() <= 160 {
        return line.to_string();
    }
    let mut cut: String = line.chars().take(159).collect();
    cut.push('…');
    cut
}

// ----------------------------------------------------------------------------------------------
// finding the sites

/// Index-like names: what a person calls a position, a size or a count.
fn index_name(name: &str) -> bool {
    let low = name.to_ascii_lowercase();
    let base = low.trim_end_matches(|c: char| c.is_ascii_digit()).trim_end_matches('_');
    const EXACT: &[&str] = &[
        "i", "j", "k", "l", "n", "m", "p", "q", "idx", "ix", "ind", "index", "pos", "position", "offset", "start",
        "end", "stop", "lo", "hi", "left", "right", "mid", "low", "high", "row", "col", "column", "r", "c", "count",
        "size", "length", "len", "step", "cut", "head", "tail", "first", "last", "num", "total", "line", "cursor",
        "at", "pointer", "ptr", "depth", "level", "limit", "width", "height", "begin",
    ];
    const ENDS: &[&str] =
        &["_idx", "_index", "_pos", "_i", "_n", "_len", "_count", "_offset", "_start", "_end", "_size", "_length"];
    const STARTS: &[&str] = &["idx_", "index_", "num_", "n_", "pos_", "start_", "end_", "count_"];
    EXACT.contains(&base) || ENDS.iter().any(|e| base.ends_with(e)) || STARTS.iter().any(|s| base.starts_with(s))
}

/// A type annotation that names a string or a collection (`str`, `list[int]`, `string`, `T[]`).
fn is_collection_type(annotation: &str) -> bool {
    let t = annotation.trim().trim_start_matches(':').trim().to_ascii_lowercase();
    let head = t.split(['[', '<']).next().unwrap_or("").trim().rsplit('.').next().unwrap_or("").to_string();
    t.ends_with("[]")
        || matches!(
            head.as_str(),
            "str"
                | "string"
                | "bytes"
                | "list"
                | "tuple"
                | "set"
                | "frozenset"
                | "dict"
                | "sequence"
                | "mapping"
                | "iterable"
                | "array"
                | "readonlyarray"
                | "map"
                | "record"
                | "deque"
                | "mutablesequence"
        )
}

/// Calls that only talk (print, log): dropping one plants no bug. Only real output counts: `print`,
/// `console.*`, a log-level method on a receiver that is a logger (`logger.info`, `self.log.error`,
/// `logging.warning`), `warnings.warn` and writes to stdout or stderr. A list that happens to be
/// called `log` or `warnings` is not output: `log.append(x)` is a call that changes the result.
fn is_noise_call(callee: &str) -> bool {
    let parts: Vec<&str> = callee.split('.').collect();
    let Some((last, before)) = parts.split_last() else { return false };
    if matches!(callee, "print" | "pprint" | "pprint.pprint") || parts.first() == Some(&"console") {
        return true;
    }
    let recv = before.last().map_or(String::new(), |r| r.trim_matches('_').to_ascii_lowercase());
    const LEVELS: &[&str] =
        &["debug", "info", "warn", "warning", "error", "exception", "critical", "fatal", "trace", "log"];
    let logger = matches!(recv.as_str(), "log" | "logger" | "logging") || recv.ends_with("logger");
    (logger && LEVELS.contains(last))
        || (recv == "warnings" && *last == "warn")
        || (matches!(recv.as_str(), "stdout" | "stderr") && matches!(*last, "write" | "writelines"))
}

fn is_type_node(kind: &str) -> bool {
    kind == "type"
        || kind.ends_with("_type")
        || kind.starts_with("type_")
        || kind.ends_with("_annotation")
        || matches!(kind, "interface_declaration" | "enum_declaration" | "ambient_declaration" | "internal_module")
}

struct Scanner<'a> {
    src: &'a str,
    py: bool,
    /// Names that hold positions or counts: loop variables of `range`, `enumerate` and `for (let i = 0;`.
    numeric: HashSet<String>,
    /// Names (and attribute paths) that hold a string, a list, a set or a dictionary, as far as the
    /// code shows: arithmetic on them is a crash, not a plausible bug.
    stringy: HashSet<String>,
    sites: Vec<Site>,
}

impl<'a> Scanner<'a> {
    fn text(&self, n: Node<'_>) -> &'a str {
        self.src.get(n.byte_range()).unwrap_or("")
    }

    fn add(&mut self, cat: Cat, edits: Vec<Edit>) {
        if !edits.is_empty() {
            self.sites.push(Site { cat, edits, removes_line: false });
        }
    }

    fn replace(&mut self, cat: Cat, n: Node<'_>, with: impl Into<String>) {
        self.add(cat, vec![Edit { start: n.start_byte(), end: n.end_byte(), with: with.into() }]);
    }

    fn is_function_like(&self, kind: &str) -> bool {
        if self.py {
            matches!(kind, "function_definition" | "lambda")
        } else {
            matches!(
                kind,
                "function_declaration"
                    | "generator_function_declaration"
                    | "function_expression"
                    | "function"
                    | "generator_function"
                    | "arrow_function"
                    | "method_definition"
            )
        }
    }

    fn skip(&self, kind: &str) -> bool {
        if matches!(kind, "comment" | "string" | "decorator" | "import_statement") {
            return true;
        }
        if self.py {
            matches!(
                kind,
                "concatenated_string"
                    | "import_from_statement"
                    | "future_import_statement"
                    | "global_statement"
                    | "nonlocal_statement"
                    | "type_alias_statement"
            ) || is_type_node(kind)
        } else {
            matches!(kind, "template_string" | "regex" | "jsx_text") || is_type_node(kind)
        }
    }

    /// Enters a function: only its body is looked at, never its name, parameters or return type.
    fn function(&mut self, f: Node<'_>) {
        let Some(body) = f.child_by_field_name("body") else { return };
        self.collect_numeric(body);
        self.collect_stringy(f, body);
        let ret_ok = self.count_returns(body) >= 2;
        self.body(body, ret_ok);
    }

    /// The statements (or the expression) of a body, without a leading docstring.
    fn body(&mut self, body: Node<'_>, ret_ok: bool) {
        if !matches!(body.kind(), "block" | "statement_block" | "class_body") {
            self.visit(body, ret_ok);
            return;
        }
        let mut c = body.walk();
        let mut first = true;
        for ch in body.named_children(&mut c) {
            if ch.kind() == "comment" {
                continue;
            }
            if first && self.py && self.is_docstring(ch) {
                first = false;
                continue;
            }
            first = false;
            self.visit(ch, ret_ok);
        }
    }

    fn is_docstring(&self, stmt: Node<'_>) -> bool {
        if stmt.kind() != "expression_statement" || stmt.named_child_count() != 1 {
            return false;
        }
        stmt.named_child(0).is_some_and(|e| matches!(e.kind(), "string" | "concatenated_string"))
    }

    fn count_returns(&self, n: Node<'_>) -> usize {
        if self.is_function_like(n.kind()) {
            return 0;
        }
        let own = usize::from(n.kind() == "return_statement");
        let mut c = n.walk();
        own + n.named_children(&mut c).map(|ch| self.count_returns(ch)).sum::<usize>()
    }

    /// Notes the names a loop makes into positions: `for i in range(..)`, `for (let i = 0; ..)`.
    fn collect_numeric(&mut self, n: Node<'_>) {
        if self.py && n.kind() == "for_statement" {
            let call = n.child_by_field_name("right").filter(|r| r.kind() == "call");
            let callee = call.and_then(|c| c.child_by_field_name("function")).map(|f| self.text(f));
            if let (Some(left), Some(callee)) = (n.child_by_field_name("left"), callee) {
                let target = if left.kind() == "identifier" && callee == "range" {
                    Some(left)
                } else if callee == "enumerate" {
                    left.named_child(0).filter(|x| x.kind() == "identifier")
                } else {
                    None
                };
                if let Some(t) = target {
                    self.numeric.insert(self.text(t).to_string());
                }
            }
        }
        if !self.py && n.kind() == "for_statement" {
            let init = n.child_by_field_name("initializer");
            if let Some(init) = init {
                let mut c = init.walk();
                for d in init.named_children(&mut c) {
                    let is_num = d.child_by_field_name("value").is_some_and(|v| v.kind() == "number");
                    if let (true, Some(name)) = (is_num, d.child_by_field_name("name")) {
                        self.numeric.insert(self.text(name).to_string());
                    }
                }
            }
        }
        self.note_counter(n);
        let mut c = n.walk();
        for ch in n.named_children(&mut c) {
            self.collect_numeric(ch);
        }
    }

    /// Notes a name that is set from a number or stepped by one (`x = 0`, `n = len(a)`, `x += 1`,
    /// `i++`): it holds a position or a count, so `a[x]` can be moved by one.
    fn note_counter(&mut self, n: Node<'_>) {
        let (name, number) = match n.kind() {
            "assignment" | "assignment_expression" | "augmented_assignment" | "augmented_assignment_expression" => {
                let (l, r) = (n.child_by_field_name("left"), n.child_by_field_name("right"));
                (l, r.is_some_and(|r| self.looks_numeric(r)))
            }
            "variable_declarator" => {
                let v = n.child_by_field_name("value");
                (n.child_by_field_name("name"), v.is_some_and(|v| self.looks_numeric(v)))
            }
            "update_expression" => (n.child_by_field_name("argument"), true),
            _ => return,
        };
        if let (Some(name), true) = (name.filter(|x| x.kind() == "identifier"), number) {
            self.numeric.insert(self.text(name).to_string());
        }
    }

    /// True when the expression reads like a number (a position, a size, a count).
    fn looks_numeric(&self, e: Node<'_>) -> bool {
        match e.kind() {
            "identifier" => {
                let t = self.text(e);
                index_name(t) || self.numeric.contains(t)
            }
            "integer" | "number" | "float" => true,
            "call" => e.child_by_field_name("function").is_some_and(|f| self.text(f) == "len"),
            "member_expression" => e.child_by_field_name("property").is_some_and(|p| self.text(p) == "length"),
            "binary_operator" | "binary_expression" => {
                let op = e.child_by_field_name("operator").map_or("", |o| o.kind());
                matches!(op, "+" | "-" | "*" | "//" | "/" | "%")
                    && [e.child_by_field_name("left"), e.child_by_field_name("right")]
                        .into_iter()
                        .flatten()
                        .any(|x| self.looks_numeric(x))
            }
            "parenthesized_expression" => e.named_child(0).is_some_and(|x| self.looks_numeric(x)),
            "unary_operator" | "unary_expression" => {
                e.child_by_field_name("argument").is_some_and(|x| self.looks_numeric(x))
            }
            _ => false,
        }
    }

    fn visit(&mut self, n: Node<'_>, ret_ok: bool) {
        let kind = n.kind();
        if self.skip(kind) {
            return;
        }
        if self.is_function_like(kind) {
            self.function(n);
            return;
        }
        if kind == "expression_statement" && self.steps_a_while(n) {
            return;
        }
        match kind {
            "decorated_definition" => {
                if let Some(d) = n.child_by_field_name("definition") {
                    self.visit(d, ret_ok);
                }
                return;
            }
            "class_definition" | "class_declaration" | "class" | "abstract_class_declaration" => {
                if let Some(b) = n.child_by_field_name("body") {
                    self.body(b, false);
                }
                return;
            }
            "public_field_definition" | "field_definition" => {
                if let Some(v) = n.child_by_field_name("value") {
                    self.visit(v, false);
                }
                return;
            }
            "as_expression" | "satisfies_expression" | "type_assertion" => {
                // Only the value: the rest is a type.
                if let Some(v) = n.named_child(0).filter(|v| !is_type_node(v.kind())).or_else(|| n.named_child(1)) {
                    self.visit(v, ret_ok);
                }
                return;
            }
            _ => {}
        }
        if self.py {
            self.py_sites(n, ret_ok);
        } else {
            self.js_sites(n, ret_ok);
        }
        let mut c = n.walk();
        for ch in n.named_children(&mut c) {
            self.visit(ch, ret_ok);
        }
    }

    // ------------------------------------------------------------------------------------------
    // shared helpers

    /// True when the expression holds a string, a list, a set or a dictionary, as far as the code
    /// shows (see the module notes): `-`, `/` and `+` on one is a crash, not a plausible bug.
    fn is_stringish(&self, n: Node<'_>) -> bool {
        const KINDS: &[&str] = &[
            "string",
            "concatenated_string",
            "template_string",
            "list",
            "tuple",
            "array",
            "list_comprehension",
            "set",
            "set_comprehension",
            "dictionary",
            "dictionary_comprehension",
            "generator_expression",
            "object",
        ];
        const FUNCTIONS: &[&str] = &[
            "str",
            "repr",
            "list",
            "tuple",
            "set",
            "dict",
            "sorted",
            "bytes",
            "bytearray",
            "frozenset",
            "format",
            "ascii",
            "bin",
            "hex",
            "oct",
            "chr",
            "String",
            "Array",
            "Object",
            "Set",
            "Map",
        ];
        const METHODS: &[&str] = &[
            "join",
            "format",
            "strip",
            "lstrip",
            "rstrip",
            "upper",
            "lower",
            "replace",
            "replaceAll",
            "split",
            "splitlines",
            "title",
            "capitalize",
            "encode",
            "decode",
            "keys",
            "values",
            "items",
            "entries",
            "copy",
            "ljust",
            "rjust",
            "center",
            "zfill",
            "casefold",
            "swapcase",
            "toString",
            "toUpperCase",
            "toLowerCase",
            "trim",
            "trimStart",
            "trimEnd",
            "padStart",
            "padEnd",
            "repeat",
            "concat",
            "map",
            "filter",
            "flat",
            "flatMap",
            "slice",
            "substring",
            "substr",
            "charAt",
            "normalize",
            "toFixed",
            "toLocaleString",
            "toSorted",
            "toReversed",
        ];
        let kind = n.kind();
        if KINDS.contains(&kind) {
            return true;
        }
        match kind {
            "identifier" | "attribute" | "member_expression" => self.stringy.contains(self.text(n)),
            "parenthesized_expression" | "await" | "await_expression" | "as_expression" | "non_null_expression" => {
                n.named_child(0).is_some_and(|x| self.is_stringish(x))
            }
            "call" | "call_expression" => {
                let Some(f) = n.child_by_field_name("function") else { return false };
                match f.kind() {
                    "identifier" => FUNCTIONS.contains(&self.text(f)),
                    "attribute" | "member_expression" => {
                        let name = f.child_by_field_name("attribute").or_else(|| f.child_by_field_name("property"));
                        name.is_some_and(|m| METHODS.contains(&self.text(m)))
                            || FUNCTIONS.contains(&self.text(f))
                            || self.text(f).starts_with("Object.")
                            || self.text(f).starts_with("Array.")
                    }
                    _ => false,
                }
            }
            "binary_operator" | "binary_expression" => {
                let op = n.child_by_field_name("operator").map_or("", |o| o.kind());
                let (l, r) = (n.child_by_field_name("left"), n.child_by_field_name("right"));
                match op {
                    "+" | "*" => [l, r].into_iter().flatten().any(|x| self.is_stringish(x)),
                    "%" => l.is_some_and(|x| self.is_stringish(x)),
                    _ => false,
                }
            }
            "conditional_expression" => {
                let mut c = n.walk();
                let parts: Vec<Node<'_>> = n.named_children(&mut c).filter(|x| x.kind() != "comment").collect();
                matches!(parts.as_slice(), [a, _, b] if self.is_stringish(*a) || self.is_stringish(*b))
            }
            "ternary_expression" => [n.child_by_field_name("consequence"), n.child_by_field_name("alternative")]
                .into_iter()
                .flatten()
                .any(|x| self.is_stringish(x)),
            "subscript" => {
                let mut c = n.walk();
                let sliced = n.children_by_field_name("subscript", &mut c).any(|s| s.kind() == "slice");
                sliced && n.child_by_field_name("value").is_some_and(|v| self.is_stringish(v))
            }
            _ => false,
        }
    }

    /// Notes the names the function itself fills with a string or a collection, and the parameters
    /// declared as one, so that arithmetic on them is left alone.
    fn collect_stringy(&mut self, f: Node<'_>, body: Node<'_>) {
        if let Some(params) = f.child_by_field_name("parameters") {
            let mut c = params.walk();
            for p in params.named_children(&mut c) {
                let name = p
                    .child_by_field_name("name")
                    .or_else(|| p.child_by_field_name("pattern"))
                    .or_else(|| p.named_child(0).filter(|x| x.kind() == "identifier"));
                let ty = p.child_by_field_name("type");
                if let (Some(name), Some(ty)) = (name, ty)
                    && name.kind() == "identifier"
                    && is_collection_type(self.text(ty))
                {
                    self.stringy.insert(self.text(name).to_string());
                }
            }
        }
        self.collect_stringy_in(body);
    }

    fn collect_stringy_in(&mut self, n: Node<'_>) {
        let (target, value, ty) = match n.kind() {
            "assignment" | "assignment_expression" | "augmented_assignment" | "augmented_assignment_expression" => {
                (n.child_by_field_name("left"), n.child_by_field_name("right"), n.child_by_field_name("type"))
            }
            "variable_declarator" => {
                (n.child_by_field_name("name"), n.child_by_field_name("value"), n.child_by_field_name("type"))
            }
            _ => (None, None, None),
        };
        if let Some(t) = target.filter(|t| matches!(t.kind(), "identifier" | "attribute" | "member_expression")) {
            let declared = ty.is_some_and(|ty| is_collection_type(self.text(ty)));
            if declared || value.is_some_and(|v| self.is_stringish(v)) {
                self.stringy.insert(self.text(t).to_string());
            }
        }
        let mut c = n.walk();
        for ch in n.named_children(&mut c) {
            self.collect_stringy_in(ch);
        }
    }

    /// `e` as an operand of `+` / `-`: in parentheses unless it is a plain operand already.
    fn operand(&self, e: Node<'_>) -> String {
        let t = self.text(e).to_string();
        let plain = matches!(
            e.kind(),
            "identifier"
                | "attribute"
                | "call"
                | "subscript"
                | "integer"
                | "float"
                | "number"
                | "parenthesized_expression"
                | "unary_operator"
                | "unary_expression"
                | "binary_operator"
                | "member_expression"
                | "call_expression"
                | "subscript_expression"
        );
        if plain { t } else { format!("({t})") }
    }

    /// `e + 1` and `e - 1` as two possible bugs, or `n - 1` for a literal `n >= 1`.
    fn bump(&mut self, e: Node<'_>) {
        let literal = if matches!(e.kind(), "integer" | "number") { self.text(e).parse::<u64>().ok() } else { None };
        match literal {
            Some(n) if n >= 1 => self.replace(Cat::OffByOne, e, (n - 1).to_string()),
            Some(_) => {}
            None if matches!(e.kind(), "integer" | "number") => {}
            None => {
                let o = self.operand(e);
                self.replace(Cat::OffByOne, e, format!("{o} + 1"));
                self.replace(Cat::OffByOne, e, format!("{o} - 1"));
            }
        }
    }

    /// An index `a[e]`: `[0]` and `[-1]` swap places, a number-like `e` moves by one.
    fn index(&mut self, e: Node<'_>) {
        let t = self.text(e);
        if t == "0" {
            self.replace(Cat::OffByOne, e, "-1");
        } else if t == "-1" {
            self.replace(Cat::OffByOne, e, "0");
        } else if matches!(e.kind(), "integer" | "number") {
            if t.parse::<u64>().is_ok_and(|n| n >= 2) {
                self.bump(e);
            }
        } else if self.looks_numeric(e) {
            self.bump(e);
        }
    }

    /// The condition wrapped in a negation (`not c` / `!c`).
    fn negate(&mut self, cond: Node<'_>) {
        let kind = cond.kind();
        let constant = matches!(kind, "true" | "false" | "none" | "null" | "integer" | "number" | "not_operator");
        let negated = kind == "unary_expression" && self.text(cond).starts_with('!');
        if constant || negated {
            return;
        }
        let atom = matches!(
            kind,
            "identifier"
                | "attribute"
                | "call"
                | "subscript"
                | "parenthesized_expression"
                | "member_expression"
                | "call_expression"
                | "subscript_expression"
                | "this"
        );
        let (open, close) = match (self.py, atom) {
            (true, true) => ("not ", ""),
            (true, false) => ("not (", ")"),
            (false, true) => ("!", ""),
            (false, false) => ("!(", ")"),
        };
        let mut edits = vec![Edit { start: cond.start_byte(), end: cond.start_byte(), with: open.to_string() }];
        if !close.is_empty() {
            edits.push(Edit { start: cond.end_byte(), end: cond.end_byte(), with: close.to_string() });
        }
        self.add(Cat::Logic, edits);
    }

    /// The value of a decimal number literal one higher (`0` becomes `1`, `1` becomes `0`).
    fn constant(&mut self, n: Node<'_>) {
        let t = self.text(n);
        if let Ok(v) = t.parse::<u64>() {
            let new = match v {
                0 => 1,
                1 => 0,
                v => v.saturating_add(1),
            };
            self.replace(Cat::Constant, n, new.to_string());
            return;
        }
        let floaty = t.contains(['.', 'e', 'E']) && !t.contains(['_', 'x', 'X', 'n', 'j', 'J']);
        if floaty && let Ok(x) = t.parse::<f64>() {
            let y = x + 1.0;
            if y.is_finite() && y != x {
                self.replace(Cat::Constant, n, format!("{y:?}"));
            }
        }
    }

    /// Removing a statement: its whole line when it is alone there, else `pass` (Python) or nothing.
    fn drop_statement(&mut self, stmt: Node<'_>) {
        let (start, end) = (stmt.start_byte(), stmt.end_byte());
        let head = self.src.get(..start).unwrap_or("");
        let line_start = head.rfind('\n').map_or(0, |i| i + 1);
        let before_blank = head.get(line_start..).is_some_and(|b| b.chars().all(|c| c == ' ' || c == '\t'));
        let tail = self.src.get(end..).unwrap_or("");
        let line_len = tail.find('\n').unwrap_or(tail.len());
        let after_blank = tail.get(..line_len).is_some_and(|a| a.chars().all(char::is_whitespace));
        let alone = before_blank && after_blank;
        let parent = stmt.parent();
        if self.py {
            let in_block = parent.is_some_and(|p| p.kind() == "block");
            let siblings = parent.map_or(0, |p| {
                let mut c = p.walk();
                p.named_children(&mut c).filter(|x| x.kind() != "comment").count()
            });
            if !in_block || siblings <= 1 || !alone {
                self.replace(Cat::Dropped, stmt, "pass");
                return;
            }
        } else {
            let in_block = parent
                .is_some_and(|p| matches!(p.kind(), "statement_block" | "program" | "switch_case" | "switch_default"));
            if !in_block {
                self.replace(Cat::Dropped, stmt, "{}");
                return;
            }
            if !alone {
                self.replace(Cat::Dropped, stmt, "");
                return;
            }
        }
        let cut_to = tail.find('\n').map_or(self.src.len(), |i| end + i + 1);
        self.sites.push(Site {
            cat: Cat::Dropped,
            edits: vec![Edit { start: line_start, end: cut_to, with: String::new() }],
            removes_line: true,
        });
    }

    /// The name a statement changes: the target of an assignment, the operand of `i++`, or the
    /// receiver of a call (`q` in `q.pop()`).
    fn stepped_name(&self, stmt: Node<'_>) -> Option<String> {
        let mut v = self.statement_value(stmt)?;
        if matches!(v.kind(), "await" | "await_expression") {
            v = v.named_child(0)?;
        }
        let target = match v.kind() {
            "assignment" | "augmented_assignment" | "assignment_expression" | "augmented_assignment_expression" => {
                v.child_by_field_name("left")?
            }
            "update_expression" => v.child_by_field_name("argument")?,
            "call" | "call_expression" => {
                let f = v.child_by_field_name("function")?;
                f.child_by_field_name("object").filter(|_| matches!(f.kind(), "attribute" | "member_expression"))?
            }
            _ => return None,
        };
        Some(self.text(target).to_string())
    }

    /// True when `name` is one of the words of the condition.
    fn mentions(&self, cond: Node<'_>, name: &str) -> bool {
        let t = self.text(cond);
        let mut word = String::new();
        for ch in t.chars().chain(std::iter::once(' ')) {
            if ch.is_alphanumeric() || matches!(ch, '_' | '.' | '$') {
                word.push(ch);
            } else {
                if word == name {
                    return true;
                }
                word.clear();
            }
        }
        false
    }

    /// True when some `if` / `while` condition below `n` (not inside another function) tests `name`.
    fn tests_name(&self, n: Node<'_>, name: &str) -> bool {
        if self.is_function_like(n.kind()) {
            return false;
        }
        if matches!(n.kind(), "if_statement" | "elif_clause" | "while_statement" | "do_statement")
            && n.child_by_field_name("condition").is_some_and(|c| self.mentions(c, name))
        {
            return true;
        }
        let mut c = n.walk();
        n.named_children(&mut c).any(|ch| self.tests_name(ch, name))
    }

    /// The loop never ends by its own condition: `while True`, `while (true)`, `while 1`, `for (;;)`.
    fn is_endless(&self, p: Node<'_>) -> bool {
        match p.kind() {
            "while_statement" | "do_statement" => p.child_by_field_name("condition").is_some_and(|c| {
                let t = self.text(c).trim_matches(|ch: char| ch == '(' || ch == ')' || ch.is_whitespace());
                matches!(t, "True" | "true" | "1")
            }),
            "for_statement" if !self.py => p.child_by_field_name("condition").is_none_or(|c| c.kind() == ";"),
            _ => false,
        }
    }

    /// The statement steps a name that decides when a loop around it ends: a name a `while`
    /// condition tests (`count += 1` under `while count < n`, `q.pop()` under `while q`), or a name
    /// an `if` inside a `while True` tests (the way out). Changing it could make the loop run
    /// forever, so it is left alone.
    fn steps_a_while(&self, stmt: Node<'_>) -> bool {
        let Some(name) = self.stepped_name(stmt) else { return false };
        let mut at = stmt.parent();
        while let Some(p) = at {
            if self.is_function_like(p.kind()) {
                return false;
            }
            if matches!(p.kind(), "while_statement" | "do_statement")
                && p.child_by_field_name("condition").is_some_and(|c| self.mentions(c, &name))
            {
                return true;
            }
            if self.is_endless(p) && self.tests_name(p, &name) {
                return true;
            }
            at = p.parent();
        }
        false
    }

    /// The nearest loop around the statement is `while True` / `while (true)` / `for (;;)`.
    fn in_endless_loop(&self, stmt: Node<'_>) -> bool {
        let mut at = stmt.parent();
        while let Some(p) = at {
            match p.kind() {
                k if self.is_function_like(k) => return false,
                "while_statement" | "do_statement" => return self.is_endless(p),
                "for_statement" if !self.py => return self.is_endless(p),
                "for_statement" | "for_in_statement" => return false,
                _ => {}
            }
            at = p.parent();
        }
        false
    }

    fn arithmetic(&mut self, op: Node<'_>, left: Option<Node<'_>>, right: Option<Node<'_>>) {
        let t = self.text(op);
        let stringy = [left, right].into_iter().flatten().any(|x| self.is_stringish(x));
        let with = match t {
            "+" if !stringy => "-",
            "-" if !stringy => "+",
            "*" if !stringy => "/",
            "/" if !stringy => "*",
            "//" => "/",
            "%" if !left.is_some_and(|l| self.is_stringish(l)) => "*",
            _ => return,
        };
        self.replace(Cat::Arithmetic, op, with);
    }

    fn statement_value<'t>(&self, stmt: Node<'t>) -> Option<Node<'t>> {
        let mut c = stmt.walk();
        stmt.named_children(&mut c).find(|x| x.kind() != "comment")
    }

    // ------------------------------------------------------------------------------------------
    // Python

    fn py_sites(&mut self, n: Node<'_>, ret_ok: bool) {
        match n.kind() {
            "comparison_operator" => {
                let mut c = n.walk();
                let ops: Vec<Node<'_>> = n.children(&mut c).filter(|x| !x.is_named()).collect();
                for op in ops {
                    let (cat, with) = match op.kind() {
                        "<" => (Cat::Boundary, "<="),
                        "<=" => (Cat::Boundary, "<"),
                        ">" => (Cat::Boundary, ">="),
                        ">=" => (Cat::Boundary, ">"),
                        "==" => (Cat::Comparison, "!="),
                        "!=" => (Cat::Comparison, "=="),
                        "in" => (Cat::Comparison, "not in"),
                        "not in" => (Cat::Comparison, "in"),
                        "is" => (Cat::Comparison, "is not"),
                        "is not" => (Cat::Comparison, "is"),
                        _ => continue,
                    };
                    self.replace(cat, op, with);
                }
            }
            "boolean_operator" => {
                if let Some(op) = n.child_by_field_name("operator") {
                    match op.kind() {
                        "and" => self.replace(Cat::Logic, op, "or"),
                        "or" => self.replace(Cat::Logic, op, "and"),
                        _ => {}
                    }
                }
            }
            "not_operator" => {
                if let Some(arg) = n.child_by_field_name("argument") {
                    self.add(
                        Cat::Logic,
                        vec![Edit { start: n.start_byte(), end: arg.start_byte(), with: String::new() }],
                    );
                }
            }
            "if_statement" | "elif_clause" | "while_statement" => {
                if let Some(cond) = n.child_by_field_name("condition") {
                    self.negate(cond);
                }
            }
            "if_clause" => {
                if let Some(cond) = n.named_child(0) {
                    self.negate(cond);
                }
            }
            "conditional_expression" => {
                let mut c = n.walk();
                let parts: Vec<Node<'_>> = n.named_children(&mut c).filter(|x| x.kind() != "comment").collect();
                if let [a, cond, b] = parts.as_slice() {
                    self.negate(*cond);
                    self.swap_branches(*a, *b);
                }
            }
            "binary_operator" => {
                if let Some(op) = n.child_by_field_name("operator") {
                    self.arithmetic(op, n.child_by_field_name("left"), n.child_by_field_name("right"));
                }
            }
            "augmented_assignment" => self.augmented(n),
            "integer" | "float" => self.constant(n),
            "true" | "false" => self.boolean(n),
            "subscript" => self.py_subscript(n),
            "call" => self.py_call(n),
            "return_statement" => {
                if let (true, Some(v)) = (ret_ok, self.statement_value(n))
                    && self.text(v) != "None"
                {
                    self.replace(Cat::Return, v, "None");
                }
            }
            "expression_statement" => {
                if let Some(v) = self.statement_value(n) {
                    let inner = if v.kind() == "await" { v.named_child(0) } else { Some(v) };
                    let droppable = match inner {
                        Some(i) if i.kind() == "call" => {
                            !i.child_by_field_name("function").is_some_and(|f| is_noise_call(self.text(f)))
                        }
                        Some(i) => i.kind() == "augmented_assignment" && v.kind() != "await",
                        None => false,
                    };
                    if droppable {
                        self.drop_statement(n);
                    }
                }
            }
            "break_statement" | "continue_statement" if !(n.kind() == "break_statement" && self.in_endless_loop(n)) => {
                self.drop_statement(n);
            }
            _ => {}
        }
    }

    fn swap_branches(&mut self, a: Node<'_>, b: Node<'_>) {
        let (ta, tb) = (self.text(a).to_string(), self.text(b).to_string());
        if ta == tb {
            return;
        }
        let (first, second, text_first, text_second) =
            if a.start_byte() <= b.start_byte() { (a, b, tb, ta) } else { (b, a, ta, tb) };
        self.add(
            Cat::Return,
            vec![
                Edit { start: first.start_byte(), end: first.end_byte(), with: text_first },
                Edit { start: second.start_byte(), end: second.end_byte(), with: text_second },
            ],
        );
    }

    fn augmented(&mut self, n: Node<'_>) {
        let Some(op) = n.child_by_field_name("operator") else { return };
        let right = n.child_by_field_name("right");
        let left = n.child_by_field_name("left");
        if [left, right].into_iter().flatten().any(|x| self.is_stringish(x)) {
            return;
        }
        let with = match self.text(op) {
            "+=" => "-=",
            "-=" => "+=",
            "*=" => "/=",
            "/=" => "*=",
            "//=" => "/=",
            "%=" => "*=",
            _ => return,
        };
        self.replace(Cat::Arithmetic, op, with);
    }

    fn boolean(&mut self, n: Node<'_>) {
        let t = self.text(n);
        let with = match t {
            "True" => "False",
            "False" => "True",
            "true" => "false",
            "false" => "true",
            _ => return,
        };
        let is_reverse_flag = n.parent().is_some_and(|p| {
            p.kind() == "keyword_argument" && p.child_by_field_name("name").is_some_and(|k| self.text(k) == "reverse")
        });
        self.replace(if is_reverse_flag { Cat::Order } else { Cat::Constant }, n, with);
    }

    fn py_subscript(&mut self, n: Node<'_>) {
        let mut c = n.walk();
        let subs: Vec<Node<'_>> = n.children_by_field_name("subscript", &mut c).collect();
        let [only] = subs.as_slice() else { return };
        match only.kind() {
            "slice" => {
                let mut colons = 0;
                let mut c = only.walk();
                let bounds: Vec<Node<'_>> = only
                    .children(&mut c)
                    .filter(|ch| {
                        if !ch.is_named() {
                            if ch.kind() == ":" {
                                colons += 1;
                            }
                            return false;
                        }
                        ch.kind() != "comment" && colons < 2
                    })
                    .collect();
                for b in bounds {
                    self.bump(b);
                }
            }
            "string" | "concatenated_string" | "tuple" | "expression_list" | "list_splat" => {}
            _ => self.index(*only),
        }
    }

    fn py_call(&mut self, n: Node<'_>) {
        let Some(f) = n.child_by_field_name("function").filter(|f| f.kind() == "identifier") else { return };
        let Some(args) = n.child_by_field_name("arguments").filter(|a| a.kind() == "argument_list") else { return };
        let mut c = args.walk();
        let all: Vec<Node<'_>> = args.named_children(&mut c).filter(|x| x.kind() != "comment").collect();
        let plain = all.iter().all(|a| !matches!(a.kind(), "keyword_argument" | "list_splat" | "dictionary_splat"));
        match self.text(f) {
            "range" if plain => {
                for a in all.iter().take(2) {
                    self.bump(*a);
                }
            }
            "min" => self.replace(Cat::Order, f, "max"),
            "max" => self.replace(Cat::Order, f, "min"),
            "sorted" if plain && all.len() == 1 => self.replace(Cat::Order, f, "list"),
            _ => {}
        }
    }

    // ------------------------------------------------------------------------------------------
    // JavaScript and TypeScript

    fn js_sites(&mut self, n: Node<'_>, ret_ok: bool) {
        match n.kind() {
            "binary_expression" => {
                let Some(op) = n.child_by_field_name("operator") else { return };
                let (left, right) = (n.child_by_field_name("left"), n.child_by_field_name("right"));
                let (cat, with) = match op.kind() {
                    "<" => (Cat::Boundary, "<="),
                    "<=" => (Cat::Boundary, "<"),
                    ">" => (Cat::Boundary, ">="),
                    ">=" => (Cat::Boundary, ">"),
                    "==" => (Cat::Comparison, "!="),
                    "!=" => (Cat::Comparison, "=="),
                    "===" => (Cat::Comparison, "!=="),
                    "!==" => (Cat::Comparison, "==="),
                    "&&" => (Cat::Logic, "||"),
                    "||" => (Cat::Logic, "&&"),
                    "+" | "-" | "*" | "/" | "%" => {
                        self.arithmetic(op, left, right);
                        return;
                    }
                    _ => return,
                };
                self.replace(cat, op, with);
            }
            "augmented_assignment_expression" => self.augmented(n),
            "update_expression" => {
                // The step of a `for (;;)` header is left alone: reversing it could hang.
                let in_header = n.parent().is_some_and(|p| {
                    p.kind() == "for_statement" && p.child_by_field_name("increment").is_some_and(|i| i.id() == n.id())
                });
                if let (false, Some(op)) = (in_header, n.child_by_field_name("operator")) {
                    match op.kind() {
                        "++" => self.replace(Cat::Arithmetic, op, "--"),
                        "--" => self.replace(Cat::Arithmetic, op, "++"),
                        _ => {}
                    }
                }
            }
            "unary_expression" => {
                if let Some(op) = n.child_by_field_name("operator").filter(|o| o.kind() == "!") {
                    self.add(
                        Cat::Logic,
                        vec![Edit { start: op.start_byte(), end: op.end_byte(), with: String::new() }],
                    );
                }
            }
            "if_statement" | "while_statement" => {
                if let Some(cond) = n.child_by_field_name("condition").and_then(|c| c.named_child(0)) {
                    self.negate(cond);
                }
            }
            "ternary_expression" => {
                if let Some(cond) = n.child_by_field_name("condition") {
                    self.negate(cond);
                }
                if let (Some(a), Some(b)) = (n.child_by_field_name("consequence"), n.child_by_field_name("alternative"))
                {
                    self.swap_branches(a, b);
                }
            }
            "number" => {
                let is_key = n.parent().is_some_and(|p| {
                    p.kind() == "pair" && p.child_by_field_name("key").is_some_and(|k| k.id() == n.id())
                });
                if !is_key {
                    self.constant(n);
                }
            }
            "true" | "false" => self.boolean(n),
            "subscript_expression" => {
                if let Some(i) = n.child_by_field_name("index").filter(|i| !self.is_stringish(*i)) {
                    self.index(i);
                }
            }
            "call_expression" => self.js_call(n),
            "return_statement" => {
                if let (true, Some(v)) = (ret_ok, self.statement_value(n))
                    && self.text(v) != "undefined"
                    && let Some(kw) = n.child(0).filter(|k| k.kind() == "return")
                {
                    self.add(Cat::Return, vec![Edit { start: kw.end_byte(), end: v.end_byte(), with: String::new() }]);
                }
            }
            "expression_statement" => {
                if let Some(v) = self.statement_value(n) {
                    let inner = if v.kind() == "await_expression" { v.named_child(0) } else { Some(v) };
                    let droppable = match inner {
                        Some(i) if i.kind() == "call_expression" => {
                            !i.child_by_field_name("function").is_some_and(|f| is_noise_call(self.text(f)))
                        }
                        Some(i) => {
                            matches!(i.kind(), "augmented_assignment_expression" | "update_expression")
                                && v.kind() != "await_expression"
                        }
                        None => false,
                    };
                    if droppable {
                        self.drop_statement(n);
                    }
                }
            }
            "break_statement" | "continue_statement" if !(n.kind() == "break_statement" && self.in_endless_loop(n)) => {
                self.drop_statement(n);
            }
            _ => {}
        }
    }

    fn js_call(&mut self, n: Node<'_>) {
        let Some(f) = n.child_by_field_name("function").filter(|f| f.kind() == "member_expression") else { return };
        let (Some(obj), Some(prop)) = (f.child_by_field_name("object"), f.child_by_field_name("property")) else {
            return;
        };
        let name = self.text(prop);
        if self.text(obj) == "Math" {
            match name {
                "min" => self.replace(Cat::Order, prop, "max"),
                "max" => self.replace(Cat::Order, prop, "min"),
                _ => {}
            }
        }
        if matches!(name, "slice" | "substring") {
            let Some(args) = n.child_by_field_name("arguments") else { return };
            let mut c = args.walk();
            let all: Vec<Node<'_>> = args.named_children(&mut c).filter(|x| x.kind() != "comment").collect();
            if all.iter().all(|a| a.kind() != "spread_element") {
                for a in all.iter().take(2) {
                    self.bump(*a);
                }
            }
        }
    }
}
