//! Kotlin: symbols, calls, loops, effects and smells from a tree-sitter parse.
//!
//! The grammar gives few field names, so most parts are found by their place: the value of a
//! navigation is its first child and the name its last. `break` and `continue` come as plain
//! identifiers. A method may name a property of its class without `this`, so the properties of
//! each class are collected first, the ones its constructor declares included.

use crate::facts::Facts;
use crate::model::{Arg, CallFact, ConcatFact, Container, FnSpan, IoKind, LoopFact, LoopKind, Scan, SearchFact};
use crate::smells::{SymCtx, evaluate};
use crate::text::{body_hash, end_line_of, line_of, one_line, push_unique, txt};
use fa_core::graph::{CallSite, Effects, Import, LoopInfo, Param, Symbol, SymbolKind};
use std::collections::{HashMap, HashSet};
use tree_sitter::Node;

/// Methods that run their lambda once per item of the value they are called on.
const PER_ITEM: &[&str] = &[
    "forEach",
    "forEachIndexed",
    "onEach",
    "map",
    "mapIndexed",
    "mapNotNull",
    "flatMap",
    "filter",
    "filterNot",
    "filterIndexed",
    "any",
    "all",
    "none",
    "count",
    "first",
    "firstOrNull",
    "last",
    "lastOrNull",
    "find",
    "findLast",
    "indexOfFirst",
    "indexOfLast",
    "sumOf",
    "maxOf",
    "minOf",
    "maxByOrNull",
    "minByOrNull",
    "fold",
    "reduce",
    "associate",
    "associateBy",
    "associateWith",
    "groupBy",
    "partition",
    "takeWhile",
    "dropWhile",
    "removeAll",
    "removeIf",
];

/// Methods that change the value they are called on.
const MUTATING: &[&str] = &[
    "add",
    "addAll",
    "addFirst",
    "addLast",
    "remove",
    "removeAll",
    "removeAt",
    "removeIf",
    "removeFirst",
    "removeLast",
    "retainAll",
    "clear",
    "put",
    "putAll",
    "set",
    "getOrPut",
    "merge",
    "compute",
    "sort",
    "sortBy",
    "sortByDescending",
    "sortWith",
    "reverse",
    "shuffle",
    "fill",
    "append",
    "insert",
    "push",
    "pop",
];

/// Views that walk the same data as the value they are taken from.
const VIEWS: &[&str] = &[
    "indices",
    "withIndex",
    "reversed",
    "asReversed",
    "asSequence",
    "asIterable",
    "keys",
    "values",
    "entries",
    "iterator",
];

fn squeeze(text: &str) -> String {
    text.chars().filter(|c| !c.is_whitespace()).collect()
}

fn named(n: Node<'_>) -> Vec<Node<'_>> {
    let mut c = n.walk();
    n.named_children(&mut c).filter(|child| !matches!(child.kind(), "line_comment" | "block_comment")).collect()
}

/// Through the brackets and wrappers that only group.
fn core(mut n: Node<'_>) -> Node<'_> {
    while matches!(n.kind(), "parenthesized_expression" | "annotated_lambda" | "value_argument") {
        match named(n).last() {
            Some(inner) => n = *inner,
            None => break,
        }
    }
    n
}

fn plain_path(text: &str) -> bool {
    !text.is_empty()
        && text.split('.').all(|part| {
            !part.is_empty()
                && part.chars().all(|c| c.is_alphanumeric() || c == '_')
                && !part.starts_with(|c: char| c.is_ascii_digit())
        })
}

/// `orders`, `this.orders`, `shop.orders.size` as written, when it is only names and dots.
fn path_of(n: Node<'_>, src: &str) -> Option<String> {
    let n = core(n);
    if !matches!(n.kind(), "identifier" | "navigation_expression" | "this_expression") {
        return None;
    }
    let text = squeeze(txt(n, src)).replace("?.", ".").replace("!!.", ".");
    plain_path(&text).then_some(text)
}

fn is_jump(text: &str) -> bool {
    matches!(text.split('@').next(), Some("break" | "continue"))
}

fn identifiers(n: Node<'_>, src: &str, out: &mut Vec<String>) {
    match n.kind() {
        "identifier" => {
            if !is_jump(txt(n, src)) {
                push_unique(out, txt(n, src).to_string());
            }
            return;
        }
        "this_expression" => {
            push_unique(out, "this".to_string());
            return;
        }
        // In `orders.size` only `orders` is a name of the function.
        "navigation_expression" => {
            if let Some(target) = n.named_child(0) {
                identifiers(target, src, out);
            }
            return;
        }
        // `0 until n`: `until` is a word of the language here.
        "infix_expression" => {
            let parts = named(n);
            for (i, part) in parts.iter().enumerate() {
                if i != 1 || parts.len() != 3 {
                    identifiers(*part, src, out);
                }
            }
            return;
        }
        // `f(name = value)`: the label is no name of the function.
        "value_argument" => {
            if let Some(value) = named(n).last() {
                identifiers(*value, src, out);
            }
            return;
        }
        "lambda_literal" | "anonymous_function" | "user_type" | "nullable_type" | "type_arguments"
        | "function_type" => {
            return;
        }
        _ => {}
    }
    for child in named(n) {
        identifiers(child, src, out);
    }
}

fn int_literal(n: Node<'_>, src: &str) -> Option<i64> {
    let n = core(n);
    (n.kind() == "number_literal")
        .then(|| txt(n, src).replace('_', "").trim_end_matches(['L', 'u', 'U']).parse().ok())
        .flatten()
}

fn is_string(n: Node<'_>) -> bool {
    matches!(core(n).kind(), "string_literal" | "multiline_string_literal")
}

fn is_literal(n: Node<'_>, src: &str) -> bool {
    let n = core(n);
    is_string(n)
        || matches!(n.kind(), "number_literal" | "float_literal" | "character_literal" | "boolean_literal")
        || matches!(txt(n, src), "true" | "false" | "null")
}

/// What a type says a name holds: `List<Order>`, `Map<String, Int>`, `IntArray`, `String`.
fn container_of_type(text: &str) -> Option<Container> {
    let text = squeeze(text);
    let text = text.trim_end_matches('?');
    let head = text.split('<').next().unwrap_or(text);
    match head.rsplit('.').next().unwrap_or(head) {
        "Set" | "MutableSet" | "HashSet" | "LinkedHashSet" | "TreeSet" | "SortedSet" => Some(Container::Set),
        "Map" | "MutableMap" | "HashMap" | "LinkedHashMap" | "TreeMap" | "SortedMap" => Some(Container::Dict),
        "List" | "MutableList" | "ArrayList" | "LinkedList" | "Array" | "Collection" | "MutableCollection"
        | "Iterable" | "Sequence" | "IntArray" | "LongArray" | "DoubleArray" | "FloatArray" | "ByteArray"
        | "ShortArray" | "CharArray" | "BooleanArray" => Some(Container::List),
        "ArrayDeque" => Some(Container::Deque),
        "String" | "CharSequence" => Some(Container::Str),
        _ => None,
    }
}

/// What the function a value comes from says it is: `mutableListOf()`, `x.toSet()`.
fn container_of_maker(name: &str) -> Option<Container> {
    match name {
        "setOf" | "mutableSetOf" | "hashSetOf" | "linkedSetOf" | "sortedSetOf" | "emptySet" | "toSet"
        | "toMutableSet" | "toHashSet" | "toSortedSet" => Some(Container::Set),
        "mapOf" | "mutableMapOf" | "hashMapOf" | "linkedMapOf" | "sortedMapOf" | "emptyMap" | "toMap"
        | "toMutableMap" | "associate" | "associateBy" | "associateWith" | "groupBy" => Some(Container::Dict),
        "listOf" | "mutableListOf" | "arrayListOf" | "emptyList" | "arrayOf" | "intArrayOf" | "longArrayOf"
        | "doubleArrayOf" | "listOfNotNull" | "toList" | "toMutableList" | "sorted" | "sortedBy" | "map" | "filter"
        | "split" => Some(Container::List),
        _ => None,
    }
}

/// What the value of a declaration says the name holds.
fn container_of(value: Node<'_>, src: &str) -> Option<Container> {
    let n = core(value);
    match n.kind() {
        "string_literal" | "multiline_string_literal" => Some(Container::Str),
        "call_expression" => {
            let call = call_parts(n)?;
            match member(call.callee, src) {
                Some((_, name)) => container_of_maker(name),
                None => {
                    let name = txt(call.callee, src);
                    let tiny = matches!(name, "listOf" | "arrayOf" | "intArrayOf")
                        && !call.args.is_empty()
                        && call.args.len() <= 8
                        && call.args.iter().all(|a| is_literal(*a, src));
                    if tiny {
                        Some(Container::Tiny)
                    } else {
                        container_of_maker(name).or_else(|| container_of_type(name))
                    }
                }
            }
        }
        _ => None,
    }
}

/// The parts of a call: what is called, the values passed, and the lambdas among them.
struct Call<'t> {
    callee: Node<'t>,
    args: Vec<Node<'t>>,
    lambdas: Vec<Node<'t>>,
}

fn call_parts(node: Node<'_>) -> Option<Call<'_>> {
    let parts = named(node);
    let callee = *parts.first()?;
    let mut out = Call { callee, args: Vec::new(), lambdas: Vec::new() };
    let mut parenthesized = false;
    for part in parts.iter().skip(1) {
        match part.kind() {
            "value_arguments" => {
                parenthesized = true;
                for a in named(*part) {
                    let value = core(a);
                    if value.kind() == "lambda_literal" {
                        out.lambdas.push(value);
                    }
                    out.args.push(value);
                }
            }
            "annotated_lambda" | "lambda_literal" => out.lambdas.push(core(*part)),
            _ => {}
        }
    }
    // `fold(0) { ... }` is one call written as two: the lambda follows the brackets.
    if !parenthesized && callee.kind() == "call_expression" && !out.lambdas.is_empty() {
        let mut inner = call_parts(callee)?;
        inner.lambdas.append(&mut out.lambdas);
        return Some(inner);
    }
    Some(out)
}

/// `rows.map`: the value and the method.
fn member<'t, 's>(n: Node<'t>, src: &'s str) -> Option<(Node<'t>, &'s str)> {
    if n.kind() != "navigation_expression" {
        return None;
    }
    let parts = named(n);
    let (mut target, name) = (*parts.first()?, *parts.last()?);
    // The grammar reads `!seen.contains(x)` as `(!seen).contains(x)`.
    if target.kind() == "unary_expression" && txt(target, src).starts_with(['!', '-']) {
        target = named(target).first().copied().unwrap_or(target);
    }
    (parts.len() >= 2 && name.kind() == "identifier").then(|| (target, txt(name, src)))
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
            // `0..10`, `0..<n`.
            "range_expression" => {
                out.is_range = true;
                let ends = named(n);
                let end = |i: usize| ends.get(i).and_then(|b| int_literal(*b, src));
                out.small = end(0).is_some() && end(1).is_some_and(|v| v <= 16);
                return out;
            }
            // `0 until n`, `n downTo 0`, `0..n step 2`.
            "infix_expression" => {
                let parts = named(n);
                let [left, word, right] = parts.as_slice() else { return out };
                match txt(*word, src) {
                    "until" | "downTo" => {
                        out.is_range = true;
                        let ends = [int_literal(*left, src), int_literal(*right, src)];
                        out.small = ends.iter().all(|e| e.is_some_and(|v| v <= 16));
                        return out;
                    }
                    "step" => n = core(*left),
                    _ => return out,
                }
            }
            // `rows.withIndex()`, `rows.reversed()`.
            "call_expression" => {
                let Some(call) = call_parts(n) else { return out };
                match member(call.callee, src) {
                    Some((target, name)) if VIEWS.contains(&name) => n = core(target),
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
            "identifier" => {
                out.over = Some(txt(n, src).to_string());
                return out;
            }
            _ => return out,
        }
    }
}

fn io_of(name: &str) -> Option<IoKind> {
    const QUIET: &[&str] = &["println", "print", "System.out.println", "System.out.print", "System.err.println"];
    const READ: &[&str] = &[
        "readLine",
        "readln",
        "readlnOrNull",
        ".readText",
        ".readLines",
        ".readBytes",
        ".forEachLine",
        ".useLines",
        ".bufferedReader",
        ".exists",
        ".listFiles",
        ".walk",
        "Files.readAllLines",
        "Files.readString",
        "Files.readAllBytes",
        "Files.exists",
    ];
    const HEAVY: &[&str] = &[
        ".writeText",
        ".appendText",
        ".writeBytes",
        ".bufferedWriter",
        ".printWriter",
        ".delete",
        ".deleteRecursively",
        ".mkdirs",
        ".copyTo",
        ".openConnection",
        ".openStream",
        ".waitFor",
        "ProcessBuilder",
        "Files.write",
        "Files.writeString",
        "Files.delete",
        "Files.copy",
        "Files.move",
        "Runtime.getRuntime",
    ];
    let hit = |list: &[&str]| {
        list.iter().any(|p| match p.strip_prefix('.') {
            Some(method) => name.rsplit('.').next() == Some(method) && name.contains('.'),
            None => name == *p,
        })
    };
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
    matches!(name, "Random" | "System.currentTimeMillis" | "System.nanoTime" | "UUID.randomUUID")
        || name.starts_with("Random.")
        || [".random", ".randomOrNull", ".shuffled", ".shuffle", "Instant.now", "LocalDate.now", "LocalDateTime.now"]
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

/// The properties of one class and what each is known to hold.
type Fields = HashMap<String, Option<Container>>;

struct Walker<'a> {
    src: &'a str,
    symbols: Vec<Symbol>,
    spans: Vec<FnSpan>,
    fields: HashMap<String, Fields>,
}

fn modifiers(node: Node<'_>, src: &str) -> String {
    named(node).iter().filter(|n| n.kind() == "modifiers").map(|n| txt(*n, src)).collect::<Vec<_>>().join(" ")
}

fn bound_names(n: Node<'_>, src: &str, out: &mut Vec<String>) {
    if n.kind() == "identifier" {
        push_unique(out, txt(n, src).to_string());
        return;
    }
    if matches!(n.kind(), "user_type" | "nullable_type" | "function_type" | "type_arguments" | "modifiers") {
        return;
    }
    for child in named(n) {
        bound_names(child, src, out);
    }
}

/// The type written in `name: Type`.
fn hint_of<'s>(declaration: Node<'_>, src: &'s str) -> Option<&'s str> {
    txt(declaration, src).split_once(':').map(|(_, t)| t.trim())
}

impl<'a> Walker<'a> {
    fn type_name(&self, node: Node<'_>) -> Option<String> {
        node.child_by_field_name("name").map(|n| squeeze(txt(n, self.src)))
    }

    /// The properties of every class: the ones in its body and the ones its constructor declares.
    fn learn(&mut self, node: Node<'_>) {
        let src = self.src;
        for child in named(node) {
            if !matches!(child.kind(), "class_declaration" | "object_declaration") {
                if child.kind() == "class_body" || child.kind() == "companion_object" {
                    self.learn(child);
                }
                continue;
            }
            let Some(name) = self.type_name(child) else { continue };
            let mut found = Fields::new();
            for part in named(child) {
                match part.kind() {
                    "primary_constructor" => {
                        let mut stack = vec![part];
                        while let Some(n) = stack.pop() {
                            if n.kind() != "class_parameter" {
                                stack.extend(named(n));
                                continue;
                            }
                            let text = txt(n, src);
                            let stored = text
                                .split(':')
                                .next()
                                .is_some_and(|head| head.split_whitespace().any(|w| w == "val" || w == "var"));
                            let label = named(n).into_iter().find(|p| p.kind() == "identifier");
                            if let (true, Some(label)) = (stored, label) {
                                let hint = hint_of(n, src).map(|t| t.split('=').next().unwrap_or(t));
                                found.insert(txt(label, src).to_string(), hint.and_then(container_of_type));
                            }
                        }
                    }
                    "class_body" => {
                        for member in named(part) {
                            if member.kind() != "property_declaration" {
                                continue;
                            }
                            let parts = named(member);
                            let Some(declared) = parts.iter().find(|p| p.kind() == "variable_declaration") else {
                                continue;
                            };
                            let mut names = Vec::new();
                            bound_names(*declared, src, &mut names);
                            let value = parts.last().filter(|v| {
                                !matches!(v.kind(), "variable_declaration" | "modifiers" | "getter" | "setter")
                            });
                            let kind = hint_of(*declared, src)
                                .and_then(container_of_type)
                                .or_else(|| value.and_then(|v| container_of(*v, src)));
                            for name in names {
                                found.insert(name, kind);
                            }
                        }
                        self.learn(part);
                    }
                    _ => {}
                }
            }
            self.fields.entry(name).or_default().extend(found);
        }
    }

    /// `owner` is the class whose object a method runs on; a companion or an `object` has none.
    fn collect(&mut self, node: Node<'_>, scope: &[String], owner: Option<&str>) {
        for child in named(node) {
            match child.kind() {
                "function_declaration" => self.function(child, scope, !scope.is_empty(), owner),
                "class_declaration" | "object_declaration" => {
                    let mut inner = scope.to_vec();
                    let name = self.type_name(child);
                    if let Some(name) = &name {
                        inner.push(name.clone());
                    }
                    let owner = name.filter(|_| child.kind() == "class_declaration");
                    for part in named(child) {
                        if part.kind() == "class_body" {
                            self.collect(part, &inner, owner.as_deref());
                        }
                    }
                }
                "companion_object" => {
                    for part in named(child) {
                        if part.kind() == "class_body" {
                            self.collect(part, scope, None);
                        }
                    }
                }
                _ => {}
            }
        }
    }

    fn params(&self, node: Node<'_>) -> Vec<Param> {
        let src = self.src;
        let mut out: Vec<Param> = Vec::new();
        let Some(list) = named(node).into_iter().find(|n| n.kind() == "function_value_parameters") else {
            return out;
        };
        for part in named(list) {
            if part.kind() == "parameter" {
                let Some(name) = named(part).into_iter().find(|p| p.kind() == "identifier") else { continue };
                let type_hint = hint_of(part, src).map(|t| one_line(t, 120));
                out.push(Param { name: txt(name, src).to_string(), type_hint, ..Param::default() });
            } else if part.kind() != "modifiers"
                && let Some(last) = out.last_mut()
            {
                // `fun f(a: Int = 1)`: the default follows its parameter.
                last.default = Some(one_line(txt(part, src), 80));
            }
        }
        out
    }

    /// Whether the function gives a value back: a result type other than `Unit`, or `= value`.
    fn returns(&self, node: Node<'_>) -> bool {
        let mut after = false;
        let mut result = None;
        let mut expression = false;
        for part in named(node) {
            match part.kind() {
                "function_value_parameters" => after = true,
                "function_body" => expression = txt(part, self.src).trim_start().starts_with('='),
                "type_constraints" | "modifiers" => {}
                _ if after => result = Some(txt(part, self.src).trim()),
                _ => {}
            }
        }
        match result {
            Some(text) => text != "Unit",
            None => expression,
        }
    }

    fn function(&mut self, node: Node<'_>, scope: &[String], member: bool, owner: Option<&str>) {
        let src = self.src;
        let Some(name) = node.child_by_field_name("name") else { return };
        let simple = txt(name, src).to_string();
        let mut path = scope.to_vec();
        path.push(simple.clone());
        let qualified = path.join(".");
        let params = self.params(node);
        let words = modifiers(node, src);
        let has_self = member && owner.is_some();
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
        let no_fields = Fields::new();
        let fields = owner.and_then(|o| self.fields.get(o)).filter(|_| has_self).unwrap_or(&no_fields);
        for (field, kind) in fields {
            if kind.is_some() && !st.params.contains(field) {
                st.scan.note_container(field, *kind);
            }
        }
        for p in &params {
            if let Some(kind) = p.type_hint.as_deref().and_then(container_of_type) {
                st.scan.note_container(&p.name, Some(kind));
                if kind == Container::Str {
                    st.scan.string_vars.insert(p.name.clone(), line_of(node));
                }
            }
        }
        if let Some(body) = named(node).into_iter().find(|n| n.kind() == "function_body") {
            self.scan(body, &mut st, fields);
        }
        st.scan.has_return_value = self.returns(node);

        let mut sym = Symbol {
            name: qualified.clone(),
            kind: match (member, has_self) {
                (true, true) => SymbolKind::Method,
                (true, false) => SymbolKind::StaticMethod,
                _ => SymbolKind::Function,
            },
            line: line_of(node),
            end_line: end_line_of(node),
            exported: !words.split_whitespace().any(|w| w == "private"),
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
            self_name: has_self.then_some("this"),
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
            self.function(inner, &path, false, None);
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

    /// Records a write to `place` (`this.total`, `rows[i]`, `total`) and returns the name it
    /// binds when it is a plain local.
    fn written(&self, st: &mut State<'_>, place: Node<'_>, fields: &Fields) -> Option<String> {
        let place = core(place);
        let whole = one_line(txt(place, self.src), 80);
        let mut n = place;
        loop {
            match n.kind() {
                "this_expression" => {
                    if st.has_self && n.id() != place.id() {
                        push_unique(&mut st.effects.writes_self, whole);
                    }
                    return None;
                }
                "identifier" => {
                    let root = txt(n, self.src).to_string();
                    let direct = n.id() == place.id();
                    let local = st.scan.bound.contains_key(&root);
                    if st.params.contains(&root) && !local {
                        push_unique(&mut st.effects.mutates_params, whole);
                        return None;
                    }
                    // A property named without `this`.
                    if !local && fields.contains_key(&root) {
                        push_unique(&mut st.effects.writes_self, whole);
                        return None;
                    }
                    return direct.then_some(root);
                }
                "navigation_expression" | "index_expression" | "call_expression" => n = core(n.named_child(0)?),
                _ => return None,
            }
        }
    }

    fn operator(&self, node: Node<'_>) -> &'a str {
        match (node.child_by_field_name("left"), node.child_by_field_name("right")) {
            (Some(l), Some(r)) => self.src.get(l.end_byte()..r.start_byte()).unwrap_or("").trim(),
            _ => "",
        }
    }

    /// `while (k < n) { ...; k++ }` counts like a `for`: the counter and its limit.
    fn counting<'t>(&self, node: Node<'t>) -> Option<(String, Node<'t>)> {
        let src = self.src;
        fn steps(n: Node<'_>, src: &str, name: &str) -> bool {
            if matches!(n.kind(), "lambda_literal" | "anonymous_function" | "function_declaration") {
                return false;
            }
            let text = squeeze(txt(n, src));
            let hit = match n.kind() {
                "unary_expression" => text == format!("{name}++") || text == format!("++{name}"),
                "assignment" => text.starts_with(&format!("{name}+=")) || text.starts_with(&format!("{name}={name}+")),
                _ => false,
            };
            hit || named(n).into_iter().any(|child| steps(child, src, name))
        }
        let mut pending = vec![core(node.child_by_field_name("condition")?)];
        let mut found = Vec::new();
        while let Some(n) = pending.pop() {
            if n.kind() != "binary_expression" {
                continue;
            }
            match self.operator(n) {
                "&&" => pending.extend(named(n).into_iter().map(core)),
                "<" | "<=" | "!=" => found.push(n),
                _ => {}
            }
        }
        found.into_iter().find_map(|cmp| {
            let left = core(cmp.child_by_field_name("left")?);
            let name = (left.kind() == "identifier").then(|| txt(left, src).to_string())?;
            steps(node, src, &name).then_some((name, cmp.child_by_field_name("right")?))
        })
    }

    fn exit(st: &mut State<'_>, every: bool) {
        let loops: Vec<usize> = if every { st.stack.clone() } else { st.stack.last().copied().into_iter().collect() };
        for i in loops {
            if let Some(l) = st.scan.loops.get_mut(i) {
                l.exits_early = true;
            }
        }
    }

    fn scan<'t>(&self, node: Node<'t>, st: &mut State<'t>, fields: &Fields) {
        let src = self.src;
        match node.kind() {
            "line_comment" | "block_comment" | "class_declaration" | "object_declaration" | "user_type"
            | "nullable_type" | "function_type" | "type_arguments" | "modifiers" | "anonymous_function" => return,
            "function_declaration" => {
                if let Some(name) = node.child_by_field_name("name") {
                    Self::bind(st, &[txt(name, src).to_string()]);
                }
                st.nested.push(node);
                return;
            }
            "for_statement" => {
                let parts: Vec<Node<'t>> = named(node).into_iter().filter(|p| p.kind() != "modifiers").collect();
                let mut bound = Vec::new();
                let mut rest = parts.as_slice();
                if let Some((first, tail)) = rest.split_first()
                    && matches!(first.kind(), "variable_declaration" | "multi_variable_declaration")
                {
                    bound_names(*first, src, &mut bound);
                    rest = tail;
                }
                let it = match rest.split_first() {
                    Some((collection, tail)) => {
                        rest = tail;
                        self.scan(*collection, st, fields);
                        let mut it = iterated(*collection, src);
                        // `0 until i` under a loop that counts `i`: `i` is a size here, not an item.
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
                for part in rest {
                    self.scan(*part, st, fields);
                }
                st.stack.pop();
                return;
            }
            "while_statement" | "do_while_statement" => {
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
                for part in named(node) {
                    self.scan(part, st, fields);
                }
                st.stack.pop();
                return;
            }
            "return_expression" | "throw_expression" => Self::exit(st, true),
            "property_declaration" => {
                // `val found = HashSet<Int>()`, `var text = ""`.
                let parts = named(node);
                let mut names = Vec::new();
                let mut hint = None;
                for part in &parts {
                    if matches!(part.kind(), "variable_declaration" | "multi_variable_declaration") {
                        bound_names(*part, src, &mut names);
                        hint = hint_of(*part, src).filter(|_| part.kind() == "variable_declaration");
                    }
                }
                let value = parts.last().copied().filter(|v| {
                    !matches!(v.kind(), "variable_declaration" | "multi_variable_declaration" | "modifiers")
                });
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
                return;
            }
            "assignment" => {
                let (Some(target), value) = (node.child_by_field_name("left"), node.child_by_field_name("right"))
                else {
                    return;
                };
                let between = self.operator(node);
                if let Some(name) = self.written(st, target, fields) {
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
                if core(target).kind() != "identifier" {
                    self.scan(target, st, fields);
                }
                if let Some(value) = value {
                    self.scan(value, st, fields);
                }
                return;
            }
            // `calls++` writes what it names.
            "unary_expression" => {
                let text = squeeze(txt(node, src));
                let steps = ["++", "--"].iter().any(|op| text.starts_with(op) || text.ends_with(op));
                if let (true, Some(place)) = (steps, named(node).first()) {
                    self.written(st, *place, fields);
                }
            }
            // `x in ids` walks a list every time.
            "in_expression" => {
                if let (Some(needle), Some(collection)) =
                    (node.child_by_field_name("left"), node.child_by_field_name("right"))
                    && !st.stack.is_empty()
                {
                    self.search(st, node, collection, is_string(needle));
                }
            }
            "identifier" => {
                let name = txt(node, src);
                if is_jump(name) {
                    if name.starts_with("break") {
                        Self::exit(st, false);
                    }
                    return;
                }
                st.scan.idents.insert(name.to_string());
                if st.has_self
                    && fields.contains_key(name)
                    && !st.scan.bound.contains_key(name)
                    && !st.params.iter().any(|p| p == name)
                {
                    push_unique(&mut st.effects.reads_self, format!("this.{name}"));
                }
            }
            "navigation_expression" => {
                if let Some(target) = node.named_child(0) {
                    if target.kind() == "this_expression" && st.has_self {
                        push_unique(&mut st.effects.reads_self, one_line(&squeeze(txt(node, src)), 80));
                    }
                    self.scan(target, st, fields);
                }
                return;
            }
            "value_argument" => {
                if let Some(value) = named(node).last() {
                    self.scan(*value, st, fields);
                }
                return;
            }
            "lambda_literal" => {
                self.lambda(node, st, fields, &[]);
                return;
            }
            "call_expression" => {
                self.call(node, st, fields);
                return;
            }
            _ => {}
        }
        for child in named(node) {
            self.scan(child, st, fields);
        }
    }

    /// A lambda written in place runs where it is used.
    fn lambda<'t>(&self, node: Node<'t>, st: &mut State<'t>, fields: &Fields, extra: &[String]) {
        let mut names = extra.to_vec();
        let parts = named(node);
        for part in &parts {
            if part.kind() == "lambda_parameters" {
                bound_names(*part, self.src, &mut names);
            }
        }
        Self::bind(st, &names);
        for part in parts {
            if part.kind() != "lambda_parameters" {
                self.scan(part, st, fields);
            }
        }
    }

    fn search(&self, st: &mut State<'_>, at: Node<'_>, collection: Node<'_>, needle_is_str: bool) {
        let Some(path) = path_of(collection, self.src) else { return };
        let path = path.trim_start_matches("this.").to_string();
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

    fn call<'t>(&self, node: Node<'t>, st: &mut State<'t>, fields: &Fields) {
        let src = self.src;
        let Some(call) = call_parts(node) else { return };
        let receiver = member(call.callee, src);
        let method = receiver.map(|(_, name)| name.to_string());
        let target = receiver.and_then(|(value, _)| path_of(value, src));
        let written = match (&method, &target) {
            (Some(method), Some(target)) => format!("{target}.{method}"),
            (Some(method), None) => format!(".{method}"),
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
                    literal: is_literal(*a, src),
                    is_str: is_string(*a),
                    int: int_literal(*a, src),
                    roots,
                    func: a.kind() == "lambda_literal",
                }
            })
            .collect();
        let name = method.as_deref().unwrap_or("");
        if let Some((value, _)) = receiver {
            if MUTATING.contains(&name) {
                self.written(st, value, fields);
            }
            // `ids.contains(x)` and `ids.indexOf(x)` walk the list every time.
            let searches = matches!(name, "contains" | "indexOf" | "lastIndexOf") && call.lambdas.is_empty();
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
        let sorts = matches!(name, "sort" | "sorted" | "sortBy" | "sortedBy" | "sortWith" | "sortedWith");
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
            is_new: written.chars().next().is_some_and(char::is_uppercase) && !written.contains('.'),
            source: one_line(txt(node, src), 120),
            once: false,
        });
        st.written.push(written);
        match receiver {
            Some((value, _)) => self.scan(value, st, fields),
            None if call.callee.kind() != "identifier" => self.scan(call.callee, st, fields),
            None => {
                st.scan.idents.insert(txt(call.callee, src).to_string());
            }
        }
        // `rows.forEach { ... }` and `rows.map { ... }` run the lambda once per item.
        let per_item = receiver.is_some() && PER_ITEM.contains(&name);
        for a in &call.args {
            if a.kind() != "lambda_literal" {
                self.scan(*a, st, fields);
            }
        }
        for lambda in call.lambdas {
            if !per_item {
                self.scan(lambda, st, fields);
                continue;
            }
            let it = receiver.map(|(value, _)| iterated(value, src)).unwrap_or_default();
            let mut bound = vec!["it".to_string()];
            for part in named(lambda) {
                if part.kind() == "lambda_parameters" {
                    bound_names(part, src, &mut bound);
                }
            }
            let i = self.push_loop(st, node, LoopKind::Callback, it, &bound);
            st.stack.push(i);
            self.lambda(lambda, st, fields, &bound);
            st.stack.pop();
        }
    }
}

fn imports(root: Node<'_>, src: &str, out: &mut Vec<Import>) {
    for n in named(root) {
        if n.kind() == "import" {
            let text = txt(n, src).trim().trim_start_matches("import").trim();
            let module = text.split_whitespace().next().unwrap_or(text).trim_end_matches(".*").to_string();
            out.push(Import { module, names: Vec::new(), line: line_of(n), top_level: true, ..Import::default() });
        }
    }
}

/// The symbols and imports of one parsed file, and where each function sits in the text.
pub(crate) fn extract(root: Node<'_>, src: &str) -> (Vec<Symbol>, Vec<Import>, Vec<FnSpan>) {
    let mut w = Walker { src, symbols: Vec::new(), spans: Vec::new(), fields: HashMap::new() };
    w.learn(root);
    w.collect(root, &[], None);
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

    const SOURCE: &str = r#"package demo

import java.io.File

class Shop(private val orders: List<Order>, limit: Int) {
    private var calls = 0

    fun duplicates(minimum: Double): Int {
        calls++
        var count = 0
        for (i in orders.indices) {
            for (j in 0 until i) {
                if (orders[j].id == orders[i].id) count++
            }
        }
        return count
    }

    fun slowScan(): Int {
        var count = 0
        for (i in 0..<orders.size) {
            var j = 0
            while (j < i) {
                if (orders[j].id == orders[i].id) count++
                j++
            }
        }
        return count
    }

    fun total(): Int = orders.size + this.calls

    companion object {
        fun known(ids: List<Int>, wanted: List<Int>): List<Int> {
            return wanted.filter { ids.contains(it) }
        }
    }
}

fun fine(wanted: List<Int>, seen: Set<Int>, log: MutableList<String>): String {
    var text = ""
    for (w in wanted) {
        if (w in seen) continue
        text += w
        log.add(text)
    }
    for (n in 0 until 3) { println(n) }
    val lines = File("a.txt").readText()
    return text + lines
}

fun missing(wanted: List<Int>, ids: List<Int>): Int {
    var count = 0
    for (w in wanted) {
        if (w !in ids) count++
    }
    return count
}

object Stats {
    fun mean(xs: List<Double>, scale: Double = 1.0): Double = xs.sum() / xs.size * scale
}
"#;

    fn symbols() -> Vec<fa_core::graph::Symbol> {
        crate::index_file("src/main/kotlin/Main.kt", SOURCE, Language::Kotlin).symbols
    }

    fn smells(name: &str) -> Vec<(SmellKind, u32)> {
        let all = symbols();
        let s = all.iter().find(|s| s.name == name).unwrap_or_else(|| panic!("{name} in {all:#?}"));
        s.smells.iter().map(|s| (s.kind, s.line)).collect()
    }

    #[test]
    fn a_search_in_a_list_made_by_its_class() {
        for (make, test) in [
            ("ArrayList<String>()", "!seen.contains(k)"),
            ("mutableListOf<String>()", "!seen.contains(k)"),
            ("ArrayList<String>()", "k !in seen"),
            ("ArrayList()", "seen.contains(k)"),
        ] {
            let text = format!(
                "fun unique(n: Int): Int {{\n    val seen = {make}\n    for (i in 0 until n) {{\n        val k = \"k$i\"\n        if ({test}) seen.add(k)\n    }}\n    return seen.size\n}}\n"
            );
            let found = crate::index_file("a.kt", &text, Language::Kotlin);
            let kinds: Vec<SmellKind> = found.symbols[0].smells.iter().map(|s| s.kind).collect();
            assert!(kinds.contains(&SmellKind::LinearSearchInLoop), "{make} {test}: {kinds:?} {}", found.parse_errors);
        }
    }

    #[test]
    fn kotlin_methods_loops_and_patterns() {
        let index = crate::index_file("src/main/kotlin/Main.kt", SOURCE, Language::Kotlin);
        assert_eq!(index.parse_errors, 0);
        let all = symbols();
        let names: Vec<(&str, SymbolKind)> = all.iter().map(|s| (s.name.as_str(), s.kind)).collect();
        assert_eq!(
            names,
            [
                ("Shop.duplicates", SymbolKind::Method),
                ("Shop.slowScan", SymbolKind::Method),
                ("Shop.total", SymbolKind::Method),
                ("Shop.known", SymbolKind::StaticMethod),
                ("fine", SymbolKind::Function),
                ("missing", SymbolKind::Function),
                ("Stats.mean", SymbolKind::StaticMethod),
            ]
        );
        // A counting loop inside another: every pair is visited.
        assert_eq!(smells("Shop.duplicates"), [(SmellKind::NestedLoop, 12)]);
        // A `while` that counts up to the outer counter is the same loop.
        assert_eq!(smells("Shop.slowScan"), [(SmellKind::NestedLoop, 23)]);
        // `contains` on a list once per item, and `!in` the same.
        assert!(smells("Shop.known").iter().any(|(k, l)| *k == SmellKind::LinearSearchInLoop && *l == 35));
        assert!(smells("missing").iter().any(|(k, l)| *k == SmellKind::LinearSearchInLoop && *l == 55));
        // A set answers at once, a short range is no loop to worry about.
        let fine = smells("fine");
        assert!(
            !fine.iter().any(|(k, _)| matches!(k, SmellKind::NestedLoop | SmellKind::LinearSearchInLoop)),
            "{fine:?}"
        );
        assert!(fine.iter().any(|(k, l)| *k == SmellKind::StringConcatInLoop && *l == 44), "{fine:?}");

        let by = |name: &str| all.iter().find(|s| s.name == name).unwrap();
        assert_eq!(by("Shop.duplicates").params.len(), 1);
        assert_eq!(by("Shop.duplicates").loops.len(), 2);
        assert_eq!(by("Shop.duplicates").effects.writes_self, ["calls"]);
        assert!(by("Shop.duplicates").effects.reads_self.contains(&"this.orders".to_string()));
        assert_eq!(by("fine").effects.mutates_params, ["log"]);
        assert!(by("fine").effects.io.contains(&"println".to_string()));
        assert!(by("Shop.total").effects.reads_self.contains(&"this.calls".to_string()));
        assert_eq!(by("Stats.mean").params[1].default.as_deref(), Some("1.0"));

        let modules: Vec<&str> = index.imports.iter().map(|i| i.module.as_str()).filter(|m| !m.is_empty()).collect();
        assert!(modules.contains(&"java.io.File"), "{modules:?}");
    }
}
