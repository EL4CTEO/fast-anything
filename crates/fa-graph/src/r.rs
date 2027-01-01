//! R: symbols, calls, loops, effects and smells from a tree-sitter parse.
//!
//! A function is whatever is assigned from `function(...)`: `name <- function(x) ...` at the top
//! level, inside another function, or as a named member of a call such as
//! `R6Class("Shop", public = list(audit = function() ...))`. R copies a value before changing it,
//! so writing to a parameter never reaches the caller: only `<<-` leaves the function.

use crate::facts::Facts;
use crate::model::{Arg, CallFact, ConcatFact, Container, FnSpan, IoKind, LoopFact, LoopKind, Scan, SearchFact};
use crate::smells::{SymCtx, evaluate};
use crate::text::{body_hash, end_line_of, line_of, one_line, push_unique, squeeze, txt};
use fa_core::graph::{CallSite, Effects, Import, LoopInfo, Param, Symbol, SymbolKind};
use std::collections::{HashMap, HashSet};
use tree_sitter::Node;

/// Functions that call their function argument once per item of the first argument.
const PER_ITEM: &[&str] = &[
    "lapply", "sapply", "vapply", "mapply", "Map", "Filter", "Reduce", "apply", "tapply", "map", "map_dbl", "map_int",
    "map_chr", "map_lgl", "map_df", "map_dfr", "walk", "map2", "pmap", "keep", "discard", "foreach",
];

/// Calls that give the numbers to count through: `seq_len(n)`, `seq_along(x)`.
const COUNTS: &[&str] = &["seq_len", "seq_along", "seq", "seq.int", "rev"];

/// Through the brackets that only group: `(x)`.
fn core(mut n: Node<'_>) -> Node<'_> {
    while n.kind() == "parenthesized_expression" {
        match n.named_child(0) {
            Some(inner) => n = inner,
            None => break,
        }
    }
    n
}

/// The operator of `a <- b`, `a %in% b`, `a < b`.
fn operator<'a>(n: Node<'_>, src: &'a str) -> &'a str {
    match (n.child_by_field_name("operator"), n.child_by_field_name("lhs"), n.child_by_field_name("rhs")) {
        (Some(op), _, _) => txt(op, src).trim(),
        (None, Some(l), Some(r)) => src.get(l.end_byte()..r.start_byte()).unwrap_or("").trim(),
        _ => "",
    }
}

fn is_assignment(op: &str) -> bool {
    matches!(op, "<-" | "=" | "<<-" | ":=")
}

fn identifiers(n: Node<'_>, src: &str, out: &mut Vec<String>) {
    if n.kind() == "identifier" {
        push_unique(out, txt(n, src).to_string());
        return;
    }
    // In `orders$id` only `orders` is a name of the function.
    if n.kind() == "extract_operator" {
        if let Some(lhs) = n.child_by_field_name("lhs") {
            identifiers(lhs, src, out);
        }
        return;
    }
    let mut c = n.walk();
    for child in n.named_children(&mut c) {
        if child.kind() != "function_definition" {
            identifiers(child, src, out);
        }
    }
}

fn int_literal(n: Node<'_>, src: &str) -> Option<i64> {
    let n = core(n);
    matches!(n.kind(), "integer" | "float")
        .then(|| txt(n, src).trim_end_matches('L').parse::<f64>().ok())
        .flatten()
        .filter(|v| v.fract() == 0.0 && v.abs() < 1e15)
        .and_then(|v| format!("{v:.0}").parse().ok())
}

fn is_string(n: Node<'_>) -> bool {
    core(n).kind() == "string"
}

fn is_literal(n: Node<'_>) -> bool {
    matches!(core(n).kind(), "integer" | "float" | "string" | "true" | "false" | "null" | "na" | "complex")
}

/// `orders`, `orders$id`, `self$orders` as a path: `orders`, `orders.id`, `self.orders`.
fn path_of(n: Node<'_>, src: &str) -> Option<String> {
    let n = core(n);
    match n.kind() {
        "identifier" => Some(txt(n, src).to_string()),
        "extract_operator" | "namespace_operator" => {
            let left = path_of(n.child_by_field_name("lhs")?, src)?;
            let right = n.child_by_field_name("rhs")?;
            (right.kind() == "identifier").then(|| format!("{left}.{}", txt(right, src)))
        }
        _ => None,
    }
}

/// The values of a call, in order, with the name each was given.
fn arguments<'t>(call: Node<'t>, src: &str) -> Vec<(Option<String>, Node<'t>)> {
    let mut out = Vec::new();
    let Some(list) = call.child_by_field_name("arguments") else { return out };
    let mut c = list.walk();
    for a in list.named_children(&mut c) {
        if a.kind() != "argument" {
            continue;
        }
        if let Some(value) = a.child_by_field_name("value") {
            let name = a.child_by_field_name("name").map(|n| txt(n, src).trim_matches(['"', '\'', '`']).to_string());
            out.push((name, value));
        }
    }
    out
}

fn callee(call: Node<'_>, src: &str) -> Option<String> {
    let f = call.child_by_field_name("function")?;
    match f.kind() {
        "identifier" => Some(txt(f, src).to_string()),
        "namespace_operator" | "extract_operator" => Some(squeeze(txt(f, src))),
        "string" => Some(txt(f, src).trim_matches(['"', '\'']).to_string()),
        _ => None,
    }
}

/// What a loop walks.
#[derive(Default)]
struct Iterated {
    over: Option<String>,
    roots: Vec<String>,
    is_range: bool,
    small: bool,
}

fn iterated(n: Node<'_>, src: &str) -> Iterated {
    let mut out = Iterated::default();
    identifiers(n, src, &mut out.roots);
    let n = core(n);
    match n.kind() {
        // `1:10`, `1:n`.
        "binary_operator" if operator(n, src) == ":" => {
            out.is_range = true;
            let end = |field| n.child_by_field_name(field).and_then(|b| int_literal(b, src));
            out.small = end("lhs").is_some() && end("rhs").is_some_and(|v| v <= 16);
        }
        "call" => {
            let name = callee(n, src).unwrap_or_default();
            if COUNTS.contains(&name.as_str()) {
                out.is_range = true;
                let args = arguments(n, src);
                out.small = !args.is_empty() && args.iter().all(|(_, a)| int_literal(*a, src).is_some_and(|v| v <= 16));
            }
            out.roots.retain(|r| *r != name);
        }
        "identifier" | "extract_operator" => out.over = path_of(n, src),
        _ => {}
    }
    out
}

fn io_of(name: &str) -> Option<IoKind> {
    const QUIET: &[&str] =
        &["cat", "print", "message", "writeLines", "warning", "format", "sprintf", "str", "flush.console"];
    const READ: &[&str] = &[
        "readLines",
        "readline",
        "readRDS",
        "read.csv",
        "read.csv2",
        "read.table",
        "read.delim",
        "scan",
        "file.exists",
        "dir.exists",
        "list.files",
        "file.info",
        "file.size",
        "fread",
        "read_csv",
        "read_tsv",
        "readr::read_csv",
        "data.table::fread",
        "jsonlite::fromJSON",
        "fromJSON",
        "load",
    ];
    const HEAVY: &[&str] = &[
        "write.csv",
        "write.csv2",
        "write.table",
        "saveRDS",
        "save",
        "write",
        "fwrite",
        "write_csv",
        "file.remove",
        "file.copy",
        "file.rename",
        "unlink",
        "dir.create",
        "download.file",
        "system",
        "system2",
        "shell",
        "url",
        "dbGetQuery",
        "dbExecute",
        "dbSendQuery",
        "DBI::dbGetQuery",
        "DBI::dbExecute",
        "httr::GET",
        "httr::POST",
        "GET",
        "POST",
        "source",
    ];
    if matches!(name, "format" | "sprintf" | "str") {
        return None;
    }
    if QUIET.contains(&name) {
        Some(IoKind::Quiet)
    } else if READ.contains(&name) {
        Some(IoKind::Read)
    } else if HEAVY.contains(&name) {
        Some(IoKind::Heavy)
    } else {
        None
    }
}

fn nondeterministic(name: &str) -> bool {
    matches!(
        name.rsplit("::").next().unwrap_or(name),
        "Sys.time"
            | "Sys.Date"
            | "Sys.getenv"
            | "proc.time"
            | "date"
            | "runif"
            | "rnorm"
            | "rbinom"
            | "rpois"
            | "rexp"
            | "sample"
            | "sample.int"
            | "tempfile"
            | "UUIDgenerate"
    )
}

/// What the value of an assignment says the name holds.
fn container_of(value: Node<'_>, src: &str) -> Option<Container> {
    let n = core(value);
    match n.kind() {
        "string" => Some(Container::Str),
        "call" => {
            let name = callee(n, src)?;
            let args = arguments(n, src);
            match name.as_str() {
                "c" | "list" | "vector" | "character" | "numeric" | "integer" | "logical" | "double" => {
                    let tiny =
                        name == "c" && !args.is_empty() && args.len() <= 8 && args.iter().all(|(_, a)| is_literal(*a));
                    Some(if tiny { Container::Tiny } else { Container::List })
                }
                "new.env" | "hash" | "fastmap" | "collections::dict" | "dict" => Some(Container::Dict),
                "paste" | "paste0" | "sprintf" | "format" | "toString" | "as.character" if args.len() <= 8 => {
                    Some(Container::Str)
                }
                _ => None,
            }
        }
        _ => None,
    }
}

struct State<'t> {
    scan: Scan,
    stack: Vec<usize>,
    /// The counter of each counting loop, by loop index.
    counters: HashMap<usize, String>,
    effects: Effects,
    nested: Vec<(String, Node<'t>)>,
    /// The callee of each call as written, in the order of `scan.calls`.
    written: Vec<String>,
}

struct Walker<'a> {
    src: &'a str,
    symbols: Vec<Symbol>,
    spans: Vec<FnSpan>,
}

/// `name <- function(...)`: the name and the function.
fn definition<'t>(n: Node<'t>, src: &str) -> Option<(String, Node<'t>)> {
    if n.kind() != "binary_operator" || !is_assignment(operator(n, src)) {
        return None;
    }
    let lhs = n.child_by_field_name("lhs")?;
    let rhs = core(n.child_by_field_name("rhs")?);
    if rhs.kind() != "function_definition" {
        return None;
    }
    match lhs.kind() {
        "identifier" => Some((txt(lhs, src).trim_matches('`').to_string(), rhs)),
        "string" => Some((txt(lhs, src).trim_matches(['"', '\'']).to_string(), rhs)),
        _ => None,
    }
}

impl<'a> Walker<'a> {
    fn collect(&mut self, root: Node<'_>) {
        let src = self.src;
        let mut cursor = root.walk();
        let children: Vec<Node<'_>> = root.named_children(&mut cursor).collect();
        for child in children {
            if let Some((name, function)) = definition(child, src) {
                self.function(child, function, name, &[], SymbolKind::Function);
                continue;
            }
            // `Shop <- R6Class("Shop", public = list(audit = function() ...))`
            if child.kind() == "binary_operator"
                && is_assignment(operator(child, src))
                && let (Some(lhs), Some(rhs)) = (child.child_by_field_name("lhs"), child.child_by_field_name("rhs"))
                && lhs.kind() == "identifier"
                && rhs.kind() == "call"
            {
                let owner = txt(lhs, src).to_string();
                self.members(rhs, &[owner], 0);
            }
        }
    }

    fn members(&mut self, call: Node<'_>, scope: &[String], depth: u8) {
        let src = self.src;
        for (name, value) in arguments(call, src) {
            let value = core(value);
            match (value.kind(), name) {
                ("function_definition", Some(name)) => self.function(value, value, name, scope, SymbolKind::Method),
                ("call", _) if depth < 3 => self.members(value, scope, depth + 1),
                _ => {}
            }
        }
    }

    fn params(&self, function: Node<'_>) -> Vec<Param> {
        let mut out = Vec::new();
        let Some(list) = function.child_by_field_name("parameters") else { return out };
        let mut c = list.walk();
        for p in list.named_children(&mut c) {
            if p.kind() != "parameter" {
                continue;
            }
            let Some(name) = p.child_by_field_name("name") else { continue };
            let default = p.child_by_field_name("default").map(|d| one_line(txt(d, self.src), 80));
            out.push(Param { name: txt(name, self.src).to_string(), default, ..Param::default() });
        }
        out
    }

    fn function(&mut self, outer: Node<'_>, node: Node<'_>, simple: String, scope: &[String], kind: SymbolKind) {
        let src = self.src;
        let mut path = scope.to_vec();
        path.push(simple.clone());
        let qualified = path.join(".");
        let params = self.params(node);
        let mut st = State {
            scan: Scan::default(),
            stack: Vec::new(),
            counters: HashMap::new(),
            effects: Effects::default(),
            nested: Vec::new(),
            written: Vec::new(),
        };
        if let Some(body) = node.child_by_field_name("body") {
            self.scan(body, &mut st);
        }
        // The last value of a function is its answer.
        st.scan.has_return_value = true;

        let mut sym = Symbol {
            name: qualified.clone(),
            kind,
            line: line_of(outer),
            end_line: end_line_of(outer),
            exported: !simple.starts_with('.'),
            body_hash: body_hash(txt(outer, src)),
            ..Symbol::default()
        };
        sym.calls = st
            .scan
            .calls
            .iter()
            .zip(&st.written)
            .map(|(c, written)| CallSite {
                callee: written.clone(),
                line: c.line,
                loop_depth: u8::try_from(c.loops.len()).unwrap_or(u8::MAX),
                awaited: false,
                resolved: None,
            })
            .collect();
        sym.loops = st
            .scan
            .loops
            .iter()
            .map(|l| LoopInfo {
                line: l.line,
                end_line: l.end_line,
                depth: l.depth,
                over: l.over.clone(),
                polls: l.kind == LoopKind::While || l.exits_early,
            })
            .collect();
        let no_containers = HashMap::new();
        let ctx = SymCtx {
            js: false,
            simple_name: &simple,
            decorators: &[],
            params: &params,
            self_name: None,
            line: sym.line,
            module_containers: &no_containers,
            // The repeated-work rule needs to know every call is pure: not known here.
            stateless: false,
        };
        sym.smells = evaluate(&st.scan, &ctx);
        sym.params = params;
        sym.effects = st.effects;
        self.symbols.push(sym);
        self.spans.push(FnSpan {
            name: qualified,
            line: line_of(outer),
            node: outer.byte_range(),
            outer: outer.byte_range(),
        });
        for (name, inner) in st.nested {
            let function = definition(inner, src).map_or(inner, |(_, f)| f);
            self.function(inner, function, name, &path, SymbolKind::Function);
        }
    }

    fn push_loop(&self, st: &mut State<'_>, node: Node<'_>, kind: LoopKind, it: Iterated, bound: &[String]) -> usize {
        let parent = st.stack.last().copied();
        let depth = u8::try_from(st.stack.len() + 1).unwrap_or(u8::MAX);
        st.scan.loops.push(LoopFact {
            kind,
            line: line_of(node),
            end_line: end_line_of(node),
            depth,
            parent,
            over: it.over,
            over_roots: it.roots,
            small_range: it.small,
            is_range: it.is_range,
            bound: bound.iter().cloned().collect::<HashSet<String>>(),
            exits_early: false,
            header: one_line(txt(node, self.src).lines().next().unwrap_or(""), 120),
        });
        st.scan.loops.len() - 1
    }

    fn bind(st: &mut State<'_>, names: &[String]) {
        for name in names {
            *st.scan.bound.entry(name.clone()).or_insert(0) += 1;
            for &i in &st.stack {
                if let Some(l) = st.scan.loops.get_mut(i) {
                    l.bound.insert(name.clone());
                }
            }
        }
    }

    /// The name a write to `place` binds: `x`, `x[i]`, `x$a`, `names(x)` all give `x` a new value.
    fn target(&self, place: Node<'_>) -> Option<String> {
        let mut n = core(place);
        loop {
            match n.kind() {
                "identifier" => return Some(txt(n, self.src).to_string()),
                "subset" | "subset2" | "call" => n = core(n.child_by_field_name("function")?),
                "extract_operator" => n = core(n.child_by_field_name("lhs")?),
                _ => return None,
            }
        }
    }

    /// `while (j < n) { ...; j <- j + 1 }` counts like a `for`: the counter and its limit.
    fn counting<'t>(&self, node: Node<'t>) -> Option<(String, Node<'t>)> {
        let src = self.src;
        fn comparisons<'t>(n: Node<'t>, src: &str, out: &mut Vec<Node<'t>>) {
            let n = core(n);
            if n.kind() == "unary_operator" {
                return;
            }
            if n.kind() == "binary_operator" {
                match operator(n, src) {
                    "<" | "<=" | "!=" => out.push(n),
                    "&&" | "&" => {
                        let mut c = n.walk();
                        for child in n.named_children(&mut c) {
                            comparisons(child, src, out);
                        }
                    }
                    _ => {}
                }
            }
        }
        fn steps(n: Node<'_>, src: &str, name: &str) -> bool {
            if n.kind() == "function_definition" {
                return false;
            }
            if n.kind() == "binary_operator"
                && is_assignment(operator(n, src))
                && n.child_by_field_name("lhs").is_some_and(|l| l.kind() == "identifier" && txt(l, src) == name)
                && n.child_by_field_name("rhs").map(core).is_some_and(|r| {
                    r.kind() == "binary_operator"
                        && matches!(operator(r, src), "+" | "-")
                        && r.child_by_field_name("lhs").is_some_and(|l| txt(l, src) == name)
                })
            {
                return true;
            }
            let mut c = n.walk();
            n.named_children(&mut c).any(|child| steps(child, src, name))
        }
        let mut found = Vec::new();
        comparisons(node.child_by_field_name("condition")?, src, &mut found);
        let body = node.child_by_field_name("body")?;
        found.into_iter().find_map(|cmp| {
            let left = core(cmp.child_by_field_name("lhs")?);
            let name = (left.kind() == "identifier").then(|| txt(left, src).to_string())?;
            steps(body, src, &name).then_some((name, cmp.child_by_field_name("rhs")?))
        })
    }

    fn scan<'t>(&self, node: Node<'t>, st: &mut State<'t>) {
        let src = self.src;
        match node.kind() {
            "comment" => return,
            "for_statement" => {
                let it = match node.child_by_field_name("sequence") {
                    Some(sequence) => {
                        self.scan(sequence, st);
                        let mut it = iterated(sequence, src);
                        // `1:(i - 1)` under a loop that counts `i`: `i` is a size here, not an item.
                        if it.is_range {
                            it.roots.retain(|root| !st.stack.iter().any(|l| st.counters.get(l) == Some(root)));
                        }
                        it
                    }
                    None => Iterated::default(),
                };
                let counts = it.is_range;
                let bound: Vec<String> =
                    node.child_by_field_name("variable").map(|v| txt(v, src).to_string()).into_iter().collect();
                let i = self.push_loop(st, node, LoopKind::For, it, &bound);
                if counts && let Some(counter) = bound.first() {
                    st.counters.insert(i, counter.clone());
                }
                st.stack.push(i);
                Self::bind(st, &bound);
                if let Some(body) = node.child_by_field_name("body") {
                    self.scan(body, st);
                }
                st.stack.pop();
                return;
            }
            "while_statement" | "repeat_statement" => {
                let counting = if node.kind() == "while_statement" { self.counting(node) } else { None };
                let i = match counting {
                    Some((counter, limit)) => {
                        let mut it = Iterated { is_range: true, ..Iterated::default() };
                        identifiers(limit, src, &mut it.roots);
                        it.small = int_literal(limit, src).is_some_and(|v| v <= 16);
                        it.roots.retain(|root| !st.stack.iter().any(|l| st.counters.get(l) == Some(root)));
                        let i = self.push_loop(st, node, LoopKind::For, it, std::slice::from_ref(&counter));
                        st.counters.insert(i, counter);
                        i
                    }
                    None => self.push_loop(st, node, LoopKind::While, Iterated::default(), &[]),
                };
                st.stack.push(i);
                let mut c = node.walk();
                for part in node.named_children(&mut c) {
                    self.scan(part, st);
                }
                st.stack.pop();
                return;
            }
            "break" => {
                if let Some(l) = st.stack.last().and_then(|&i| st.scan.loops.get_mut(i)) {
                    l.exits_early = true;
                }
            }
            "binary_operator" => {
                let op = operator(node, src);
                let (lhs, rhs) = (node.child_by_field_name("lhs"), node.child_by_field_name("rhs"));
                if let (true, Some(lhs), Some(rhs)) = (is_assignment(op), lhs, rhs) {
                    if let Some((name, _)) = definition(node, src) {
                        Self::bind(st, std::slice::from_ref(&name));
                        st.nested.push((name, node));
                        return;
                    }
                    self.assignment(node, lhs, rhs, op == "<<-", st);
                    return;
                }
                if let (true, Some(lhs), Some(rhs)) = (matches!(op, "->" | "->>"), lhs, rhs) {
                    self.assignment(node, rhs, lhs, op == "->>", st);
                    return;
                }
                // `x %in% seen` walks `seen` every time.
                if op == "%in%"
                    && !st.stack.is_empty()
                    && let (Some(needle), Some(collection)) = (lhs, rhs)
                {
                    self.search(st, node, collection, is_string(needle));
                }
            }
            "identifier" => {
                st.scan.idents.insert(txt(node, src).to_string());
            }
            "extract_operator" | "namespace_operator" => {
                // Only the left side is a name of the function.
                if let Some(lhs) = node.child_by_field_name("lhs") {
                    self.scan(lhs, st);
                }
                return;
            }
            "function_definition" => {
                // A function written in place runs where it is used.
                if let Some(body) = node.child_by_field_name("body") {
                    let names: Vec<String> = self.params(node).into_iter().map(|p| p.name).collect();
                    Self::bind(st, &names);
                    self.scan(body, st);
                }
                return;
            }
            "call" => {
                self.call(node, st);
                return;
            }
            _ => {}
        }
        let mut c = node.walk();
        for child in node.named_children(&mut c) {
            self.scan(child, st);
        }
    }

    fn assignment<'t>(&self, node: Node<'t>, place: Node<'t>, value: Node<'t>, outer: bool, st: &mut State<'t>) {
        let src = self.src;
        let direct = core(place).kind() == "identifier";
        if let Some(name) = self.target(place) {
            if outer {
                push_unique(&mut st.effects.writes_global, name.clone());
            } else if direct {
                // `text <- paste0(text, piece)`: every step copies what is already there.
                let v = core(value);
                let pastes = v.kind() == "call"
                    && matches!(callee(v, src).as_deref(), Some("paste" | "paste0"))
                    && arguments(v, src)
                        .iter()
                        .any(|(_, a)| core(*a).kind() == "identifier" && txt(core(*a), src) == name);
                if pastes && st.scan.string_vars.contains_key(&name) && !st.stack.is_empty() {
                    st.scan.concats.push(ConcatFact {
                        line: line_of(node),
                        loops: st.stack.clone(),
                        name: name.clone(),
                        source: one_line(txt(node, src), 120),
                    });
                } else {
                    let kind = container_of(value, src);
                    st.scan.note_container(&name, kind);
                    if kind == Some(Container::Str) {
                        st.scan.string_vars.insert(name.clone(), line_of(node));
                    }
                }
                Self::bind(st, std::slice::from_ref(&name));
            } else {
                Self::bind(st, std::slice::from_ref(&name));
            }
        }
        if !direct {
            // The indexes of `x[i] <- v` are read.
            let mut c = place.walk();
            for part in place.named_children(&mut c) {
                self.scan(part, st);
            }
        }
        self.scan(value, st);
    }

    fn search(&self, st: &mut State<'_>, at: Node<'_>, collection: Node<'_>, needle_is_str: bool) {
        let collection = core(collection);
        let Some(path) = path_of(collection, self.src) else { return };
        let root = path.split('.').next().unwrap_or_default().to_string();
        if st.scan.containers.get(&path) == Some(&Container::Tiny) {
            return;
        }
        st.scan.searches.push(SearchFact {
            line: line_of(at),
            loops: st.stack.clone(),
            collection: path,
            collection_root: root,
            needle_is_str,
            source: one_line(txt(at, self.src), 120),
        });
    }

    fn call<'t>(&self, node: Node<'t>, st: &mut State<'t>) {
        let src = self.src;
        let args = arguments(node, src);
        let Some(written) = callee(node, src) else {
            let mut c = node.walk();
            for child in node.named_children(&mut c) {
                self.scan(child, st);
            }
            return;
        };
        let short = written.rsplit("::").next().unwrap_or(&written).to_string();
        if matches!(short.as_str(), "return" | "stop" | "quit" | "q") {
            for &i in &st.stack {
                if let Some(l) = st.scan.loops.get_mut(i) {
                    l.exits_early = true;
                }
            }
        }
        if short == "assign"
            && let Some((_, first)) = args.first()
        {
            push_unique(&mut st.effects.writes_global, one_line(txt(*first, src).trim_matches(['"', '\'']), 80));
        }
        // `match(x, table)` walks the table like `%in%` does.
        if short == "match"
            && !st.stack.is_empty()
            && let [(_, needle), (_, table), ..] = args.as_slice()
        {
            self.search(st, node, *table, is_string(*needle));
        }
        let io = io_of(&written).or_else(|| io_of(&short));
        if io.is_some() {
            push_unique(&mut st.effects.io, written.clone());
        }
        if nondeterministic(&written) {
            push_unique(&mut st.effects.nondeterministic, written.clone());
        }
        let function = node.child_by_field_name("function");
        let root = function.and_then(|f| match f.kind() {
            "extract_operator" => f.child_by_field_name("lhs").and_then(|l| path_of(l, src)),
            _ => None,
        });
        // The rules spell a sort `x.sort`.
        let sorts = matches!(short.as_str(), "sort" | "order" | "sort.int" | "arrange" | "setorder");
        let for_rules = if sorts { "it.sort".to_string() } else { written.replace("::", ".").replace('$', ".") };
        let facts: Vec<Arg> = args
            .iter()
            .map(|(_, a)| {
                let mut roots = Vec::new();
                identifiers(*a, src, &mut roots);
                Arg {
                    text: one_line(txt(*a, src), 80),
                    literal: is_literal(*a),
                    is_str: is_string(*a),
                    int: int_literal(*a, src),
                    roots,
                    func: core(*a).kind() == "function_definition",
                }
            })
            .collect();
        st.scan.calls.push(CallFact {
            canon: for_rules.clone(),
            callee: for_rules,
            line: line_of(node),
            loops: st.stack.clone(),
            awaited: false,
            args: facts,
            root: if sorts { Some("it".to_string()) } else { root },
            recv_literal: false,
            io,
            is_new: short == "new" || short.ends_with("$new"),
            source: one_line(txt(node, src), 120),
            once: false,
        });
        st.written.push(written.clone());
        if let Some(f) = function
            && f.kind() != "identifier"
        {
            self.scan(f, st);
        }
        // `sapply(rows, function(row) ...)` runs the function once per item of `rows`.
        let per_item = PER_ITEM.contains(&short.as_str());
        let data = args.iter().find(|(_, a)| core(*a).kind() != "function_definition").map(|(_, a)| *a);
        for (_, a) in &args {
            let inner = core(*a);
            if !(per_item && inner.kind() == "function_definition") {
                self.scan(*a, st);
                continue;
            }
            let it = data.map(|d| iterated(d, src)).unwrap_or_default();
            let bound: Vec<String> = self.params(inner).into_iter().map(|p| p.name).collect();
            let i = self.push_loop(st, node, LoopKind::Callback, it, &bound);
            st.stack.push(i);
            Self::bind(st, &bound);
            if let Some(body) = inner.child_by_field_name("body") {
                self.scan(body, st);
            }
            st.stack.pop();
        }
    }
}

/// `library(dplyr)`, `require(stats)`, `source("util.R")`.
fn imports(root: Node<'_>, src: &str, out: &mut Vec<Import>) {
    let mut c = root.walk();
    for n in root.named_children(&mut c) {
        if n.kind() != "call" {
            continue;
        }
        let name = callee(n, src).unwrap_or_default();
        if !matches!(name.as_str(), "library" | "require" | "requireNamespace" | "loadNamespace" | "source") {
            continue;
        }
        if let Some((_, first)) = arguments(n, src).first() {
            let module = txt(*first, src).trim().trim_matches(['"', '\'']).to_string();
            out.push(Import { module, names: Vec::new(), line: line_of(n), top_level: true, ..Import::default() });
        }
    }
}

/// The symbols and imports of one parsed file, and where each function sits in the text.
pub(crate) fn extract(root: Node<'_>, src: &str) -> (Vec<Symbol>, Vec<Import>, Vec<FnSpan>) {
    let mut w = Walker { src, symbols: Vec::new(), spans: Vec::new() };
    w.collect(root);
    let mut found = Vec::new();
    imports(root, src, &mut found);
    found.push(Facts::default().into_import());
    // Ids must stay unique: the first of two definitions with one name wins.
    let mut seen = HashSet::new();
    let keep: Vec<bool> = w.symbols.iter().map(|s| seen.insert(s.name.clone())).collect();
    let mut k = keep.iter();
    w.symbols.retain(|_| k.next().copied().unwrap_or(true));
    let mut k = keep.iter();
    w.spans.retain(|_| k.next().copied().unwrap_or(true));
    (w.symbols, found, w.spans)
}

#[cfg(test)]
mod tests {
    use fa_core::graph::{SmellKind, SymbolKind};
    use fa_core::lang::Language;

    const SOURCE: &str = r#"library(stats)
source("util.R")

duplicates <- function(orders, minimum) {
  count <- 0L
  for (i in seq_len(nrow(orders))) {
    for (j in 1:(i - 1)) {
      if (orders$id[j] == orders$id[i]) count <- count + 1L
    }
  }
  count
}

slow_scan <- function(orders) {
  count <- 0L
  for (i in seq_len(nrow(orders))) {
    found <- FALSE
    j <- 1L
    while (!found && j < i) {
      if (orders$id[j] == orders$id[i]) found <- TRUE
      j <- j + 1L
    }
  }
  count
}

known <- function(ids, wanted) {
  sapply(wanted, function(w) w %in% ids)
}

fine <- function(wanted, log) {
  text <- ""
  seen <- new.env()
  for (w in wanted) {
    if (w %in% c("a", "b")) next
    text <- paste0(text, w)
    log[[w]] <- TRUE
    calls <<- calls + 1L
  }
  for (n in 1:3) cat(n, "\n")
  helper <- function(x) x + 1
  lines <- readLines("a.txt")
  sort(lines)
}

Shop <- R6Class("Shop", public = list(
  count = 0,
  total = function(extra) {
    self$count <- self$count + 1
    self$count + extra
  }
))
"#;

    fn symbols() -> Vec<fa_core::graph::Symbol> {
        crate::index_file("R/shop.R", SOURCE, Language::R).symbols
    }

    fn smells(name: &str) -> Vec<(SmellKind, u32)> {
        let all = symbols();
        let s = all.iter().find(|s| s.name == name).unwrap_or_else(|| panic!("{name} in {all:#?}"));
        s.smells.iter().map(|s| (s.kind, s.line)).collect()
    }

    #[test]
    fn r_functions_loops_and_patterns() {
        let index = crate::index_file("R/shop.R", SOURCE, Language::R);
        assert_eq!(index.parse_errors, 0);
        let all = symbols();
        let names: Vec<(&str, SymbolKind)> = all.iter().map(|s| (s.name.as_str(), s.kind)).collect();
        assert_eq!(
            names,
            [
                ("duplicates", SymbolKind::Function),
                ("slow_scan", SymbolKind::Function),
                ("known", SymbolKind::Function),
                ("fine", SymbolKind::Function),
                ("fine.helper", SymbolKind::Function),
                ("Shop.total", SymbolKind::Method),
            ]
        );
        // A counting loop inside another: every pair is visited.
        assert_eq!(smells("duplicates"), [(SmellKind::NestedLoop, 7)]);
        // A `while` that counts up to the outer counter is the same loop.
        assert_eq!(smells("slow_scan"), [(SmellKind::NestedLoop, 19)]);
        // `%in%` once per item.
        assert!(smells("known").iter().any(|(k, l)| *k == SmellKind::LinearSearchInLoop && *l == 28));
        // A short literal list is no search to worry about, a short range no loop.
        let fine = smells("fine");
        assert!(
            !fine.iter().any(|(k, _)| matches!(k, SmellKind::NestedLoop | SmellKind::LinearSearchInLoop)),
            "{fine:?}"
        );
        assert!(fine.iter().any(|(k, l)| *k == SmellKind::StringConcatInLoop && *l == 36), "{fine:?}");

        let by = |name: &str| all.iter().find(|s| s.name == name).unwrap();
        assert_eq!(by("duplicates").params.len(), 2);
        assert_eq!(by("duplicates").loops.len(), 2);
        // R copies before it changes: a write to a parameter stays inside.
        assert!(by("fine").effects.mutates_params.is_empty());
        assert_eq!(by("fine").effects.writes_global, ["calls"]);
        assert!(by("fine").effects.io.contains(&"cat".to_string()));
        assert!(by("fine").effects.io.contains(&"readLines".to_string()));
        assert!(by("fine").calls.iter().any(|c| c.callee == "sort"));
        assert_eq!(by("Shop.total").params.len(), 1);

        let modules: Vec<&str> = index.imports.iter().map(|i| i.module.as_str()).filter(|m| !m.is_empty()).collect();
        assert!(modules.contains(&"stats") && modules.contains(&"util.R"), "{modules:?}");
    }
}
