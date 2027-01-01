//! Swift: symbols, calls, loops, effects and smells from a tree-sitter parse.
//!
//! The grammar calls every type a `class_declaration` (classes, structs, enums, actors and
//! extensions alike) and writes a subscript as a call whose arguments sit in `[...]`. A method may
//! name a property of its type without `self`, so the properties of each type are collected first.

use crate::facts::Facts;
use crate::model::{Arg, CallFact, ConcatFact, Container, FnSpan, IoKind, LoopFact, LoopKind, Scan, SearchFact};
use crate::smells::{SymCtx, evaluate};
use crate::text::{body_hash, end_line_of, line_of, one_line, push_unique, squeeze, txt};
use fa_core::graph::{CallSite, Effects, Import, LoopInfo, Param, Symbol, SymbolKind};
use std::collections::{HashMap, HashSet};
use tree_sitter::Node;

/// Methods that run their closure once per item of the value they are called on.
const PER_ITEM: &[&str] = &[
    "forEach",
    "map",
    "compactMap",
    "flatMap",
    "filter",
    "reduce",
    "allSatisfy",
    "contains",
    "first",
    "firstIndex",
    "last",
    "lastIndex",
    "removeAll",
    "min",
    "max",
    "drop",
    "prefix",
    "partition",
];

/// Methods that change the value they are called on.
const MUTATING: &[&str] = &[
    "append",
    "insert",
    "remove",
    "removeAll",
    "removeLast",
    "removeFirst",
    "removeValue",
    "updateValue",
    "popLast",
    "sort",
    "reverse",
    "shuffle",
    "swapAt",
    "formUnion",
    "formIntersection",
    "subtract",
    "merge",
    "add",
    "addObject",
    "setValue",
];

/// Views that walk the same data as the value they are taken from.
const VIEWS: &[&str] = &["indices", "enumerated", "reversed", "keys", "values", "lazy"];

/// Through the brackets and wrappers that only group.
fn core(mut n: Node<'_>) -> Node<'_> {
    while matches!(
        n.kind(),
        "tuple_expression" | "directly_assignable_expression" | "try_expression" | "await_expression"
    ) && n.named_child_count() == 1
    {
        match n.named_child(0) {
            Some(inner) => n = inner,
            None => break,
        }
    }
    n
}

fn plain_path(text: &str) -> bool {
    !text.is_empty()
        && text.split('.').all(|part| {
            !part.is_empty()
                && part.chars().all(|c| c.is_alphanumeric() || c == '_' || c == '$')
                && !part.starts_with(|c: char| c.is_ascii_digit())
        })
}

/// `orders`, `self.orders`, `shop.orders.count` as written, when it is only names and dots.
fn path_of(n: Node<'_>, src: &str) -> Option<String> {
    let n = core(n);
    if !matches!(n.kind(), "simple_identifier" | "navigation_expression" | "self_expression") {
        return None;
    }
    let text = squeeze(txt(n, src)).replace("?.", ".").replace("!.", ".");
    plain_path(&text).then_some(text)
}

fn identifiers(n: Node<'_>, src: &str, out: &mut Vec<String>) {
    match n.kind() {
        "simple_identifier" => {
            push_unique(out, txt(n, src).to_string());
            return;
        }
        "self_expression" => {
            push_unique(out, "self".to_string());
            return;
        }
        // In `orders.count` only `orders` is a name of the function.
        "navigation_expression" => {
            if let Some(target) = n.child_by_field_name("target") {
                identifiers(target, src, out);
            }
            return;
        }
        "lambda_literal" | "type_annotation" | "user_type" | "value_argument_label" => return,
        _ => {}
    }
    let mut c = n.walk();
    for child in n.named_children(&mut c) {
        identifiers(child, src, out);
    }
}

fn int_literal(n: Node<'_>, src: &str) -> Option<i64> {
    let n = core(n);
    (n.kind() == "integer_literal").then(|| txt(n, src).replace('_', "").parse().ok()).flatten()
}

fn is_string(n: Node<'_>) -> bool {
    matches!(core(n).kind(), "line_string_literal" | "multi_line_string_literal" | "raw_string_literal")
}

fn is_literal(n: Node<'_>) -> bool {
    is_string(n) || matches!(core(n).kind(), "integer_literal" | "real_literal" | "boolean_literal" | "nil")
}

/// What a type says a name holds: `[Order]`, `[String: Int]`, `Set<Int>`, `String`.
fn container_of_type(text: &str) -> Option<Container> {
    let text = squeeze(text);
    let text = text.trim_start_matches("inout").trim_end_matches(['?', '!']);
    if let Some(inner) = text.strip_prefix('[') {
        let mut level = 0;
        for c in inner.chars() {
            match c {
                '[' | '(' | '<' => level += 1,
                ']' | ')' | '>' => level -= 1,
                ':' if level == 0 => return Some(Container::Dict),
                _ => {}
            }
        }
        return Some(Container::List);
    }
    match text.split('<').next().unwrap_or(text) {
        "Set" | "OrderedSet" | "IndexSet" | "NSSet" | "NSMutableSet" => Some(Container::Set),
        "Dictionary" | "OrderedDictionary" | "NSDictionary" | "NSMutableDictionary" => Some(Container::Dict),
        "Array" | "ContiguousArray" | "ArraySlice" | "NSArray" | "NSMutableArray" => Some(Container::List),
        "Deque" => Some(Container::Deque),
        "String" | "Substring" | "NSString" => Some(Container::Str),
        _ => None,
    }
}

/// What the value of a declaration says the name holds.
fn container_of(value: Node<'_>, src: &str) -> Option<Container> {
    let n = core(value);
    match n.kind() {
        "array_literal" => {
            let mut c = n.walk();
            let items: Vec<Node<'_>> = n.named_children(&mut c).collect();
            let tiny = !items.is_empty() && items.len() <= 8 && items.iter().all(|i| is_literal(*i));
            Some(if tiny { Container::Tiny } else { Container::List })
        }
        "dictionary_literal" => Some(Container::Dict),
        "line_string_literal" | "multi_line_string_literal" | "raw_string_literal" => Some(Container::Str),
        // `Set<Int>()`, `[Order]()`, `Array(rows)`.
        "constructor_expression" | "call_expression" => {
            let head = n.named_child(0)?;
            let text = txt(head, src);
            let known = container_of_type(text);
            (head.kind() != "navigation_expression").then_some(known).flatten()
        }
        _ => None,
    }
}

/// The parts of a call: what is called, the values passed, and a closure written after it.
struct Call<'t> {
    callee: Node<'t>,
    args: Vec<Node<'t>>,
    lambdas: Vec<Node<'t>>,
    subscript: bool,
}

fn call_parts<'t>(node: Node<'t>, src: &str) -> Option<Call<'t>> {
    let callee = node.named_child(0)?;
    let mut out = Call { callee, args: Vec::new(), lambdas: Vec::new(), subscript: false };
    fn gather<'t>(n: Node<'t>, src: &str, out: &mut Call<'t>, top: bool) {
        let mut c = n.walk();
        for child in n.named_children(&mut c) {
            match child.kind() {
                "call_suffix" => gather(child, src, out, false),
                "value_arguments" => {
                    out.subscript = txt(child, src).trim_start().starts_with('[');
                    let mut inner = child.walk();
                    for a in child.named_children(&mut inner) {
                        if a.kind() == "value_argument" {
                            let value = a.child_by_field_name("value").or_else(|| {
                                let mut c = a.walk();
                                a.named_children(&mut c).last()
                            });
                            if let Some(value) = value {
                                if core(value).kind() == "lambda_literal" {
                                    out.lambdas.push(core(value));
                                }
                                out.args.push(value);
                            }
                        }
                    }
                }
                "lambda_literal" if !top || child.id() != out.callee.id() => out.lambdas.push(child),
                _ => {}
            }
        }
    }
    gather(node, src, &mut out, true);
    Some(out)
}

/// `rows.map`: the value and the method.
fn member<'t, 's>(n: Node<'t>, src: &'s str) -> Option<(Node<'t>, &'s str)> {
    if n.kind() != "navigation_expression" {
        return None;
    }
    let target = n.child_by_field_name("target")?;
    let suffix = n.child_by_field_name("suffix")?;
    let name =
        suffix.child_by_field_name("suffix").map_or_else(|| txt(suffix, src).trim_start_matches('.'), |s| txt(s, src));
    Some((target, name))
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
    let mut n = core(n);
    loop {
        match n.kind() {
            // `0..<10`, `1...n`.
            "range_expression" => {
                out.is_range = true;
                let end = |field| n.child_by_field_name(field).and_then(|b| int_literal(b, src));
                out.small = end("start").is_some() && end("end").is_some_and(|v| v <= 16);
                return out;
            }
            // `rows.indices`, `rows.enumerated()`, `stride(from:to:by:)`.
            "call_expression" => {
                let Some(call) = call_parts(n, src) else { return out };
                if call.subscript {
                    return out;
                }
                match member(call.callee, src) {
                    Some((target, name)) if VIEWS.contains(&name) => n = core(target),
                    None if txt(call.callee, src) == "stride" => {
                        out.is_range = true;
                        out.roots.retain(|r| r != "stride");
                        return out;
                    }
                    _ => return out,
                }
            }
            "navigation_expression" => match member(n, src) {
                // `rows.indices` counts: what it gives is a position, not an item.
                Some((_, "indices")) => {
                    out.is_range = true;
                    return out;
                }
                Some((target, name)) if VIEWS.contains(&name) => n = core(target),
                _ => {
                    out.over = path_of(n, src);
                    return out;
                }
            },
            "simple_identifier" => {
                out.over = Some(txt(n, src).to_string());
                return out;
            }
            _ => return out,
        }
    }
}

fn io_of(name: &str) -> Option<IoKind> {
    const QUIET: &[&str] = &["print", "debugPrint", "dump", "NSLog", "os_log", "fputs", ".write"];
    const READ: &[&str] = &[
        "readLine",
        "String(contentsOf",
        "String(contentsOfFile",
        "Data(contentsOf",
        "FileManager.default.contents",
        "FileManager.default.fileExists",
        "FileManager.default.contentsOfDirectory",
        "FileManager.default.attributesOfItem",
        ".contentsOfDirectory",
        ".fileExists",
        ".readDataToEndOfFile",
        ".readToEnd",
    ];
    const HEAVY: &[&str] = &[
        "FileManager.default.removeItem",
        "FileManager.default.copyItem",
        "FileManager.default.moveItem",
        "FileManager.default.createFile",
        "FileManager.default.createDirectory",
        ".removeItem",
        ".createFile",
        ".createDirectory",
        "URLSession.shared.data",
        "URLSession.shared.dataTask",
        ".dataTask",
        "Process",
        ".run",
        ".waitUntilExit",
    ];
    let hit = |list: &[&str]| {
        list.iter().any(|p| match p.strip_prefix('.') {
            Some(method) => name.rsplit('.').next() == Some(method) && name.contains('.'),
            None => name == *p,
        })
    };
    if hit(&[".write"]) {
        return Some(IoKind::Heavy);
    }
    if hit(QUIET) {
        Some(IoKind::Quiet)
    } else if hit(READ) {
        Some(IoKind::Read)
    } else if hit(HEAVY) {
        Some(IoKind::Heavy)
    } else {
        None
    }
}

fn nondeterministic(name: &str) -> bool {
    matches!(
        name,
        "Date"
            | "UUID"
            | "arc4random"
            | "arc4random_uniform"
            | "CFAbsoluteTimeGetCurrent"
            | "SystemRandomNumberGenerator"
    ) || [".random", ".randomElement", ".shuffled", ".shuffle", "DispatchTime.now", "Date.now", "ContinuousClock.now"]
        .iter()
        .any(|p| name.ends_with(p))
}

struct State<'t> {
    scan: Scan,
    stack: Vec<usize>,
    /// The counter of each counting loop, by loop index.
    counters: HashMap<usize, String>,
    effects: Effects,
    nested: Vec<Node<'t>>,
    params: Vec<String>,
    has_self: bool,
    /// The callee of each call as written, in the order of `scan.calls`.
    written: Vec<String>,
}

struct Walker<'a> {
    src: &'a str,
    symbols: Vec<Symbol>,
    spans: Vec<FnSpan>,
    /// The stored and computed properties of each type, by type name.
    fields: HashMap<String, HashSet<String>>,
}

fn modifiers(node: Node<'_>, src: &str) -> String {
    let mut c = node.walk();
    node.named_children(&mut c).filter(|n| n.kind() == "modifiers").map(|n| txt(n, src)).collect::<Vec<_>>().join(" ")
}

fn bound_names(n: Node<'_>, src: &str, out: &mut Vec<String>) {
    if n.kind() == "simple_identifier" {
        push_unique(out, txt(n, src).to_string());
        return;
    }
    if matches!(n.kind(), "type_annotation" | "user_type") {
        return;
    }
    let mut c = n.walk();
    for child in n.named_children(&mut c) {
        bound_names(child, src, out);
    }
}

impl<'a> Walker<'a> {
    fn type_name(&self, node: Node<'_>) -> Option<String> {
        node.child_by_field_name("name").map(|n| squeeze(txt(n, self.src)))
    }

    /// The properties of every type, extensions included.
    fn learn(&mut self, node: Node<'_>) {
        let mut cursor = node.walk();
        let children: Vec<Node<'_>> = node.named_children(&mut cursor).collect();
        for child in children {
            if child.kind() != "class_declaration" {
                continue;
            }
            let (Some(name), Some(body)) = (self.type_name(child), child.child_by_field_name("body")) else { continue };
            let mut c = body.walk();
            for member in body.named_children(&mut c) {
                if member.kind() == "property_declaration" && !modifiers(member, self.src).contains("static") {
                    let mut names = Vec::new();
                    let mut inner = member.walk();
                    for part in member.named_children(&mut inner) {
                        if matches!(part.kind(), "pattern" | "value_binding_pattern") {
                            bound_names(part, self.src, &mut names);
                        }
                    }
                    self.fields.entry(name.clone()).or_default().extend(names);
                }
            }
            self.learn(body);
        }
    }

    fn collect(&mut self, node: Node<'_>, scope: &[String]) {
        let mut cursor = node.walk();
        let children: Vec<Node<'_>> = node.named_children(&mut cursor).collect();
        for child in children {
            match child.kind() {
                "function_declaration" => self.function(child, scope, !scope.is_empty()),
                "class_declaration" => {
                    let mut inner = scope.to_vec();
                    if let Some(name) = self.type_name(child) {
                        inner.push(name);
                    }
                    if let Some(body) = child.child_by_field_name("body") {
                        self.collect(body, &inner);
                    }
                }
                _ => {}
            }
        }
    }

    fn params(&self, node: Node<'_>) -> Vec<Param> {
        let src = self.src;
        let mut out = Vec::new();
        let mut c = node.walk();
        for p in node.named_children(&mut c) {
            if p.kind() != "parameter" {
                continue;
            }
            let Some(name) = p.child_by_field_name("name") else { continue };
            let type_hint = txt(p, src).split_once(':').map(|(_, t)| one_line(t.trim(), 120));
            out.push(Param { name: txt(name, src).to_string(), type_hint, ..Param::default() });
        }
        // `func f(a: Int = 1)`: the default follows its parameter.
        let mut c = node.walk();
        let parts: Vec<Node<'_>> = node.children(&mut c).collect();
        let mut index = 0usize;
        for (i, part) in parts.iter().enumerate() {
            if part.kind() == "parameter" {
                index += 1;
            } else if node.field_name_for_child(u32::try_from(i).unwrap_or(u32::MAX)) == Some("default_value")
                && let Some(p) = index.checked_sub(1).and_then(|k| out.get_mut(k))
            {
                p.default = Some(one_line(txt(*part, src), 80));
            }
        }
        out
    }

    fn function(&mut self, node: Node<'_>, scope: &[String], member: bool) {
        let src = self.src;
        let Some(name) = node.child_by_field_name("name") else { return };
        let simple = txt(name, src).to_string();
        let mut path = scope.to_vec();
        path.push(simple.clone());
        let qualified = path.join(".");
        let params = self.params(node);
        let words = modifiers(node, src);
        let is_static = member && words.split_whitespace().any(|w| w == "static" || w == "class");
        let has_self = member && !is_static;
        let mut st = State {
            scan: Scan::default(),
            stack: Vec::new(),
            counters: HashMap::new(),
            effects: Effects::default(),
            nested: Vec::new(),
            params: params.iter().map(|p| p.name.clone()).collect(),
            has_self,
            written: Vec::new(),
        };
        for p in &params {
            if let Some(kind) = p.type_hint.as_deref().and_then(container_of_type) {
                st.scan.note_container(&p.name, Some(kind));
                if kind == Container::Str {
                    st.scan.string_vars.insert(p.name.clone(), line_of(node));
                }
            }
        }
        let no_fields = HashSet::new();
        let fields = scope.last().and_then(|owner| self.fields.get(owner)).filter(|_| has_self).unwrap_or(&no_fields);
        if let Some(body) = node.child_by_field_name("body") {
            self.scan(body, &mut st, fields);
        }
        // The result of a function is whatever its type says, even when the body is one expression.
        st.scan.has_return_value = txt(node, src).split('{').next().is_some_and(|head| head.contains("->"));

        let mut sym = Symbol {
            name: qualified.clone(),
            kind: match (member, has_self) {
                (true, true) => SymbolKind::Method,
                (true, false) => SymbolKind::StaticMethod,
                _ => SymbolKind::Function,
            },
            line: line_of(node),
            end_line: end_line_of(node),
            exported: !words.split_whitespace().any(|w| w == "private" || w == "fileprivate"),
            body_hash: body_hash(txt(node, src)),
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
            self_name: has_self.then_some("self"),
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
            line: line_of(node),
            node: node.byte_range(),
            outer: node.byte_range(),
        });
        for inner in st.nested {
            self.function(inner, &path, false);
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

    /// Records a write to `place` (`self.total`, `rows[i]`, `total`) and returns the name it
    /// binds when it is a plain local.
    fn written(&self, st: &mut State<'_>, place: Node<'_>, fields: &HashSet<String>) -> Option<String> {
        let place = core(place);
        let whole = one_line(txt(place, self.src), 80);
        let mut n = place;
        loop {
            match n.kind() {
                "self_expression" => {
                    if st.has_self && n.id() != place.id() {
                        push_unique(&mut st.effects.writes_self, whole);
                    }
                    return None;
                }
                "simple_identifier" => {
                    let root = txt(n, self.src).to_string();
                    let direct = n.id() == place.id();
                    let local = st.scan.bound.contains_key(&root);
                    if st.params.contains(&root) && !local {
                        push_unique(&mut st.effects.mutates_params, whole);
                        return None;
                    }
                    // A property named without `self`.
                    if !local && fields.contains(&root) {
                        push_unique(&mut st.effects.writes_self, whole);
                        return None;
                    }
                    return direct.then_some(root);
                }
                "navigation_expression" => n = core(n.child_by_field_name("target")?),
                "call_expression" | "postfix_expression" => n = core(n.named_child(0)?),
                _ => return None,
            }
        }
    }

    /// `while k < n { ...; k += 1 }` counts like a `for`: the counter and its limit.
    fn counting<'t>(&self, node: Node<'t>) -> Option<(String, Node<'t>)> {
        let src = self.src;
        fn comparisons<'t>(n: Node<'t>, src: &str, out: &mut Vec<Node<'t>>) {
            let n = core(n);
            match n.kind() {
                "comparison_expression" | "equality_expression" => {
                    let op = match (n.child_by_field_name("lhs"), n.child_by_field_name("rhs")) {
                        (Some(l), Some(r)) => src.get(l.end_byte()..r.start_byte()).unwrap_or("").trim(),
                        _ => "",
                    };
                    if matches!(op, "<" | "<=" | "!=") {
                        out.push(n);
                    }
                }
                "conjunction_expression" => {
                    let mut c = n.walk();
                    for child in n.named_children(&mut c) {
                        comparisons(child, src, out);
                    }
                }
                _ => {}
            }
        }
        fn steps(n: Node<'_>, src: &str, name: &str) -> bool {
            if matches!(n.kind(), "lambda_literal" | "function_declaration") {
                return false;
            }
            if n.kind() == "assignment" {
                let target = n.child_by_field_name("target").or_else(|| n.named_child(0));
                let text = squeeze(txt(n, src));
                if target.is_some_and(|t| txt(t, src).trim() == name)
                    && (text.starts_with(&format!("{name}+=")) || text.starts_with(&format!("{name}={name}+")))
                {
                    return true;
                }
            }
            let mut c = n.walk();
            n.named_children(&mut c).any(|child| steps(child, src, name))
        }
        let mut found = Vec::new();
        let mut c = node.walk();
        for (i, part) in node.children(&mut c).enumerate() {
            if node.field_name_for_child(u32::try_from(i).unwrap_or(u32::MAX)) == Some("condition") {
                comparisons(part, src, &mut found);
            }
        }
        found.into_iter().find_map(|cmp| {
            let left = core(cmp.child_by_field_name("lhs")?);
            let name = (left.kind() == "simple_identifier").then(|| txt(left, src).to_string())?;
            steps(node, src, &name).then_some((name, cmp.child_by_field_name("rhs")?))
        })
    }

    fn scan<'t>(&self, node: Node<'t>, st: &mut State<'t>, fields: &HashSet<String>) {
        let src = self.src;
        match node.kind() {
            "comment" | "multiline_comment" | "class_declaration" | "protocol_declaration" | "type_annotation" => {
                return;
            }
            "function_declaration" => {
                if let Some(name) = node.child_by_field_name("name") {
                    Self::bind(st, &[txt(name, src).to_string()]);
                }
                st.nested.push(node);
                return;
            }
            "for_statement" => {
                let mut bound = Vec::new();
                let mut c = node.walk();
                let parts: Vec<Node<'t>> = node.named_children(&mut c).collect();
                for part in &parts {
                    if part.kind() == "pattern" {
                        bound_names(*part, src, &mut bound);
                    }
                }
                let it = match node.child_by_field_name("collection") {
                    Some(collection) => {
                        self.scan(collection, st, fields);
                        let mut it = iterated(collection, src);
                        // `0..<i` under a loop that counts `i`: `i` is a size here, not an item.
                        if it.is_range {
                            it.roots.retain(|root| !st.stack.iter().any(|l| st.counters.get(l) == Some(root)));
                        }
                        it
                    }
                    None => Iterated::default(),
                };
                let counts = it.is_range;
                let i = self.push_loop(st, node, LoopKind::For, it, &bound);
                if counts && let [counter] = bound.as_slice() {
                    st.counters.insert(i, counter.clone());
                }
                st.stack.push(i);
                Self::bind(st, &bound);
                for part in parts {
                    if matches!(part.kind(), "statements" | "where_clause") {
                        self.scan(part, st, fields);
                    }
                }
                st.stack.pop();
                return;
            }
            "while_statement" | "repeat_while_statement" => {
                let i = match self.counting(node) {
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
                    self.scan(part, st, fields);
                }
                st.stack.pop();
                return;
            }
            "control_transfer_statement" => {
                let word = txt(node, src).trim_start();
                if word.starts_with("break") {
                    if let Some(l) = st.stack.last().and_then(|&i| st.scan.loops.get_mut(i)) {
                        l.exits_early = true;
                    }
                } else if word.starts_with("return") || word.starts_with("throw") {
                    for &i in &st.stack {
                        if let Some(l) = st.scan.loops.get_mut(i) {
                            l.exits_early = true;
                        }
                    }
                }
            }
            "property_declaration" => {
                // `let found = Set<Int>()`, `var text = ""`.
                let mut names = Vec::new();
                let mut c = node.walk();
                let parts: Vec<Node<'t>> = node.named_children(&mut c).collect();
                for part in &parts {
                    if matches!(part.kind(), "pattern" | "value_binding_pattern") {
                        bound_names(*part, src, &mut names);
                    }
                }
                let hint =
                    parts.iter().find(|p| p.kind() == "type_annotation").map(|t| txt(*t, src).trim_start_matches(':'));
                let value = node.child_by_field_name("value");
                if let [name] = names.as_slice() {
                    let kind = hint.and_then(container_of_type).or_else(|| value.and_then(|v| container_of(v, src)));
                    st.scan.note_container(name, kind);
                    if kind == Some(Container::Str) {
                        st.scan.string_vars.insert(name.clone(), line_of(node));
                    }
                }
                Self::bind(st, &names);
                if let Some(value) = value {
                    self.scan(value, st, fields);
                }
                // A computed property or an observer has a body of its own.
                for part in parts {
                    if matches!(part.kind(), "computed_property" | "willset_didset_block") {
                        self.scan(part, st, fields);
                    }
                }
                return;
            }
            "assignment" => {
                let target = node.child_by_field_name("target").or_else(|| node.named_child(0));
                let value = node.child_by_field_name("result");
                if let Some(target) = target {
                    let between = value.map_or("", |v| src.get(target.end_byte()..v.start_byte()).unwrap_or("").trim());
                    let name = self.written(st, target, fields);
                    if let Some(name) = name {
                        // Text built piece by piece: every `+=` copies what is already there.
                        if between == "+=" && st.scan.string_vars.contains_key(&name) && !st.stack.is_empty() {
                            st.scan.concats.push(ConcatFact {
                                line: line_of(node),
                                loops: st.stack.clone(),
                                name: name.clone(),
                                source: one_line(txt(node, src), 120),
                            });
                        } else if between == "=" {
                            let kind = value.and_then(|v| container_of(v, src));
                            if kind.is_some() {
                                st.scan.note_container(&name, kind);
                            }
                        }
                        Self::bind(st, &[name]);
                    }
                    // The indexes of `rows[i] = v` are read.
                    if core(target).kind() != "simple_identifier" {
                        self.scan(target, st, fields);
                    }
                }
                if let Some(value) = value {
                    self.scan(value, st, fields);
                }
                return;
            }
            "simple_identifier" => {
                let name = txt(node, src);
                st.scan.idents.insert(name.to_string());
                if st.has_self
                    && fields.contains(name)
                    && !st.scan.bound.contains_key(name)
                    && !st.params.iter().any(|p| p == name)
                {
                    push_unique(&mut st.effects.reads_self, format!("self.{name}"));
                }
            }
            "navigation_expression" => {
                if let Some(target) = node.child_by_field_name("target") {
                    if target.kind() == "self_expression" && st.has_self {
                        push_unique(&mut st.effects.reads_self, one_line(&squeeze(txt(node, src)), 80));
                    }
                    self.scan(target, st, fields);
                }
                return;
            }
            "lambda_literal" => {
                // A closure written in place runs where it is used.
                let mut names = Vec::new();
                let mut c = node.walk();
                for part in node.named_children(&mut c) {
                    if matches!(part.kind(), "lambda_function_type" | "capture_list") {
                        bound_names(part, src, &mut names);
                    }
                }
                Self::bind(st, &names);
                let mut c = node.walk();
                for part in node.named_children(&mut c) {
                    if part.kind() == "statements" {
                        self.scan(part, st, fields);
                    }
                }
                return;
            }
            "call_expression" | "constructor_expression" => {
                self.call(node, st, fields);
                return;
            }
            _ => {}
        }
        let mut c = node.walk();
        for child in node.named_children(&mut c) {
            self.scan(child, st, fields);
        }
    }

    fn search(&self, st: &mut State<'_>, at: Node<'_>, collection: Node<'_>, needle_is_str: bool) {
        let Some(path) = path_of(collection, self.src) else { return };
        let path = path.trim_start_matches("self.").to_string();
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

    fn call<'t>(&self, node: Node<'t>, st: &mut State<'t>, fields: &HashSet<String>) {
        let src = self.src;
        let Some(call) = call_parts(node, src) else { return };
        // `rows[i]` reads `rows` and `i`: it is no call.
        if call.subscript {
            self.scan(call.callee, st, fields);
            for a in call.args {
                self.scan(a, st, fields);
            }
            return;
        }
        let receiver = member(call.callee, src);
        let method = receiver.map(|(_, name)| name.to_string());
        let target = receiver.and_then(|(value, _)| path_of(value, src));
        let written = match (&method, &target, receiver) {
            (Some(method), Some(target), _) => format!("{target}.{method}"),
            (Some(method), None, _) => format!(".{method}"),
            _ => one_line(&squeeze(txt(call.callee, src)), 80),
        };
        let root = target.as_ref().map(|t| t.split('.').next().unwrap_or_default().to_string());
        let facts: Vec<Arg> = call
            .args
            .iter()
            .map(|a| {
                let mut roots = Vec::new();
                identifiers(*a, src, &mut roots);
                Arg {
                    text: one_line(txt(*a, src), 80),
                    literal: is_literal(*a),
                    is_str: is_string(*a),
                    int: int_literal(*a, src),
                    roots,
                    func: core(*a).kind() == "lambda_literal",
                }
            })
            .collect();
        let name = method.as_deref().unwrap_or("");
        if let Some((value, _)) = receiver {
            if MUTATING.contains(&name) {
                self.written(st, value, fields);
            }
            // `ids.contains(x)` and `ids.firstIndex(of: x)` walk the list every time.
            let searches = matches!(name, "contains" | "firstIndex" | "lastIndex" | "index") && call.lambdas.is_empty();
            if searches && !st.stack.is_empty() && facts.len() == 1 {
                self.search(st, node, value, facts.first().is_some_and(|a| a.is_str));
            }
        }
        let io = io_of(&written);
        if io.is_some() {
            push_unique(&mut st.effects.io, written.clone());
        }
        if nondeterministic(&written) {
            push_unique(&mut st.effects.nondeterministic, written.clone());
        }
        // The rules spell a sort `x.sort`.
        let sorts = matches!(name, "sort" | "sorted");
        let for_rules = if sorts { "it.sort".to_string() } else { written.clone() };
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
            is_new: node.kind() == "constructor_expression"
                || written.chars().next().is_some_and(char::is_uppercase) && !written.contains('.'),
            source: one_line(txt(node, src), 120),
            once: false,
        });
        st.written.push(written);
        match receiver {
            Some((value, _)) => self.scan(value, st, fields),
            None if call.callee.kind() != "simple_identifier" => self.scan(call.callee, st, fields),
            None => {
                st.scan.idents.insert(txt(call.callee, src).to_string());
            }
        }
        // `rows.forEach { ... }` and `rows.map { ... }` run the closure once per item.
        let per_item = receiver.is_some() && PER_ITEM.contains(&name);
        for a in &call.args {
            if core(*a).kind() != "lambda_literal" {
                self.scan(*a, st, fields);
            }
        }
        for lambda in call.lambdas {
            if !per_item {
                self.scan(lambda, st, fields);
                continue;
            }
            let it = receiver.map(|(value, _)| iterated(value, src)).unwrap_or_default();
            let mut bound = vec!["$0".to_string(), "$1".to_string()];
            let mut c = lambda.walk();
            for part in lambda.named_children(&mut c) {
                if part.kind() == "lambda_function_type" {
                    bound_names(part, src, &mut bound);
                }
            }
            let i = self.push_loop(st, node, LoopKind::Callback, it, &bound);
            st.stack.push(i);
            Self::bind(st, &bound);
            let mut c = lambda.walk();
            for part in lambda.named_children(&mut c) {
                if part.kind() == "statements" {
                    self.scan(part, st, fields);
                }
            }
            st.stack.pop();
        }
    }
}

fn imports(root: Node<'_>, src: &str, out: &mut Vec<Import>) {
    let mut c = root.walk();
    for n in root.named_children(&mut c) {
        if n.kind() == "import_declaration" {
            let module = txt(n, src).trim().trim_start_matches("@testable").trim().trim_start_matches("import").trim();
            let module = module.split_whitespace().last().unwrap_or(module).to_string();
            out.push(Import { module, names: Vec::new(), line: line_of(n), top_level: true, ..Import::default() });
        }
    }
}

/// The symbols and imports of one parsed file, and where each function sits in the text.
pub(crate) fn extract(root: Node<'_>, src: &str) -> (Vec<Symbol>, Vec<Import>, Vec<FnSpan>) {
    let mut w = Walker { src, symbols: Vec::new(), spans: Vec::new(), fields: HashMap::new() };
    w.learn(root);
    w.collect(root, &[]);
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

    const SOURCE: &str = r#"import Foundation

final class Shop {
    private let orders: [Order]
    private var calls = 0

    func duplicates(minimum: Double) -> Int {
        calls += 1
        var count = 0
        for i in 0..<orders.count {
            for j in 0..<i where orders[j].id == orders[i].id {
                count += 1
            }
        }
        return count
    }

    func slowScan() -> Int {
        var count = 0
        for i in orders.indices {
            var j = 0
            while j < i {
                if orders[j].id == orders[i].id { count += 1 }
                j += 1
            }
        }
        return count
    }

    static func known(ids: [Int], wanted: [Int]) -> [Int] {
        wanted.filter { ids.contains($0) }
    }
}

func fine(wanted: [Int], seen: Set<Int>, log: inout [String]) -> String {
    var text = ""
    for w in wanted {
        if seen.contains(w) { continue }
        text += "\(w)"
        log.append(text)
    }
    for n in 0..<3 { print(n) }
    let lines = try? String(contentsOfFile: "a.txt")
    return text + (lines ?? "")
}

struct Point {
    var x: Int
    mutating func bump(by step: Int = 1) { x += step }
}

extension Shop {
    func total() -> Int { orders.count + self.calls }
}
"#;

    fn symbols() -> Vec<fa_core::graph::Symbol> {
        crate::index_file("Sources/Shop/main.swift", SOURCE, Language::Swift).symbols
    }

    fn smells(name: &str) -> Vec<(SmellKind, u32)> {
        let all = symbols();
        let s = all.iter().find(|s| s.name == name).unwrap_or_else(|| panic!("{name} in {all:#?}"));
        s.smells.iter().map(|s| (s.kind, s.line)).collect()
    }

    #[test]
    fn swift_methods_loops_and_patterns() {
        let index = crate::index_file("Sources/Shop/main.swift", SOURCE, Language::Swift);
        assert_eq!(index.parse_errors, 0);
        let all = symbols();
        let names: Vec<(&str, SymbolKind)> = all.iter().map(|s| (s.name.as_str(), s.kind)).collect();
        assert_eq!(
            names,
            [
                ("Shop.duplicates", SymbolKind::Method),
                ("Shop.slowScan", SymbolKind::Method),
                ("Shop.known", SymbolKind::StaticMethod),
                ("fine", SymbolKind::Function),
                ("Point.bump", SymbolKind::Method),
                ("Shop.total", SymbolKind::Method),
            ]
        );
        // A counting loop inside another: every pair is visited.
        assert_eq!(smells("Shop.duplicates"), [(SmellKind::NestedLoop, 11)]);
        // A `while` that counts up to the outer counter is the same loop.
        assert_eq!(smells("Shop.slowScan"), [(SmellKind::NestedLoop, 22)]);
        // `contains` on an array once per item.
        assert!(smells("Shop.known").iter().any(|(k, l)| *k == SmellKind::LinearSearchInLoop && *l == 31));
        // A set answers at once, a short range is no loop to worry about.
        let fine = smells("fine");
        assert!(
            !fine.iter().any(|(k, _)| matches!(k, SmellKind::NestedLoop | SmellKind::LinearSearchInLoop)),
            "{fine:?}"
        );
        assert!(fine.iter().any(|(k, l)| *k == SmellKind::StringConcatInLoop && *l == 39), "{fine:?}");

        let by = |name: &str| all.iter().find(|s| s.name == name).unwrap();
        assert_eq!(by("Shop.duplicates").params.len(), 1);
        assert_eq!(by("Shop.duplicates").loops.len(), 2);
        assert_eq!(by("Shop.duplicates").effects.writes_self, ["calls"]);
        assert!(by("Shop.duplicates").effects.reads_self.contains(&"self.orders".to_string()));
        assert_eq!(by("fine").effects.mutates_params, ["log"]);
        assert!(by("fine").effects.io.contains(&"print".to_string()));
        assert_eq!(by("Point.bump").effects.writes_self, ["x"]);
        assert_eq!(by("Point.bump").params[0].default.as_deref(), Some("1"));
        assert!(by("Shop.total").effects.reads_self.contains(&"self.calls".to_string()));

        let modules: Vec<&str> = index.imports.iter().map(|i| i.module.as_str()).filter(|m| !m.is_empty()).collect();
        assert!(modules.contains(&"Foundation"), "{modules:?}");
    }
}
