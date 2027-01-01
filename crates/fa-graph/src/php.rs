//! PHP: symbols, calls, loops, effects and smells from a tree-sitter parse.
//!
//! Names join the class and the method with a dot (`Shop.audit`); the namespace is left out, as
//! the profiler's rows are matched by the last part and the line.

use crate::facts::Facts;
use crate::model::{Arg, CallFact, Container, FnSpan, IoKind, LoopFact, LoopKind, Scan, SearchFact};
use crate::smells::{SymCtx, evaluate};
use crate::text::{body_hash, end_line_of, line_of, one_line, push_unique, squeeze, txt};
use fa_core::graph::{CallSite, Effects, Import, LoopInfo, Param, Symbol, SymbolKind};
use std::collections::{HashMap, HashSet};
use tree_sitter::Node;

/// Functions that run the function they are given once per item of an array.
const PER_ITEM: &[&str] =
    &["array_map", "array_filter", "array_walk", "array_reduce", "array_find", "array_any", "array_all"];

const SORTS: &[&str] =
    &["sort", "rsort", "usort", "uasort", "uksort", "asort", "arsort", "ksort", "krsort", "array_multisort", "natsort"];

/// Functions that answer with a new list.
const LISTS: &[&str] = &[
    "array_map",
    "array_filter",
    "array_values",
    "array_keys",
    "array_merge",
    "array_slice",
    "array_unique",
    "array_reverse",
    "array_column",
    "explode",
    "range",
    "str_split",
    "preg_split",
    "file",
    "array_fill",
];

/// Functions that change the array they are given.
const MUTATING: &[&str] = &[
    "array_push",
    "array_pop",
    "array_shift",
    "array_unshift",
    "array_splice",
    "shuffle",
    "sort",
    "rsort",
    "usort",
    "uasort",
    "uksort",
    "asort",
    "arsort",
    "ksort",
    "krsort",
];

/// `$orders`, `$this->orders`, `self::$all` as a path of names: `orders`, `this.orders`, `self.all`.
fn path_of(n: Node<'_>, src: &str) -> String {
    squeeze(txt(n, src)).replace("?->", ".").replace("->", ".").replace("::", ".").replace(['$', '\\'], "")
}

fn plain_path(text: &str) -> bool {
    !text.is_empty()
        && text.split('.').all(|part| {
            !part.is_empty()
                && part.chars().all(|c| c.is_alphanumeric() || c == '_')
                && !part.starts_with(|c: char| c.is_ascii_digit())
        })
}

fn variables(n: Node<'_>, src: &str, out: &mut Vec<String>) {
    if n.kind() == "variable_name" {
        push_unique(out, txt(n, src).trim_start_matches('$').to_string());
        return;
    }
    let mut c = n.walk();
    for child in n.named_children(&mut c) {
        variables(child, src, out);
    }
}

fn int_literal(n: Node<'_>, src: &str) -> Option<i64> {
    (n.kind() == "integer").then(|| txt(n, src).replace('_', "").parse().ok()).flatten()
}

fn is_literal(n: Node<'_>) -> bool {
    matches!(n.kind(), "integer" | "float" | "string" | "boolean" | "null")
}

fn is_closure(kind: &str) -> bool {
    matches!(kind, "anonymous_function" | "anonymous_function_creation_expression" | "arrow_function")
}

fn is_function(kind: &str) -> bool {
    matches!(kind, "function_definition" | "method_declaration")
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
    variables(n, src, &mut out.roots);
    let mut n = n;
    while n.kind() == "parenthesized_expression" {
        match n.named_child(0) {
            Some(inner) => n = inner,
            None => return out,
        }
    }
    if n.kind() == "function_call_expression" {
        let name = n.child_by_field_name("function").map(|f| path_of(f, src)).unwrap_or_default();
        let args = n.child_by_field_name("arguments");
        let arg = |i: u32| args.and_then(|a| a.named_child(i)).map(|a| a.named_child(0).unwrap_or(a));
        match name.as_str() {
            "range" => {
                out.is_range = true;
                out.small = arg(0).is_some_and(|a| a.kind() == "integer")
                    && arg(1).and_then(|a| int_literal(a, src)).is_some_and(|v| v <= 16);
            }
            "array_keys" | "array_values" | "array_reverse" => {
                if let Some(inner) = arg(0) {
                    let text = path_of(inner, src);
                    if plain_path(&text) {
                        out.over = Some(text);
                    }
                }
            }
            "array_slice" => {
                out.small = arg(2).and_then(|a| int_literal(a, src)).is_some_and(|v| v <= 16);
                out.is_range = out.small;
            }
            _ => {}
        }
        return out;
    }
    let text = path_of(n, src);
    if plain_path(&text) {
        out.over = Some(text);
    }
    out
}

fn io_of(name: &str) -> Option<IoKind> {
    const QUIET: &[&str] =
        &["echo", "print", "printf", "print_r", "var_dump", "var_export", "error_log", "fprintf", "fflush", "flush"];
    const READ: &[&str] = &[
        "file_get_contents",
        "fopen",
        "fread",
        "fgets",
        "fgetcsv",
        "file",
        "file_exists",
        "is_file",
        "is_dir",
        "scandir",
        "glob",
        "readfile",
        "filesize",
        "filemtime",
        "parse_ini_file",
    ];
    const HEAVY: &[&str] = &[
        "file_put_contents",
        "fwrite",
        "fputcsv",
        "unlink",
        "rename",
        "mkdir",
        "rmdir",
        "copy",
        "exec",
        "shell_exec",
        "system",
        "passthru",
        "proc_open",
        "curl_exec",
        "mail",
        "mysqli_query",
        "pg_query",
        ".query",
        ".execute",
        ".exec",
        ".prepare",
        ".fetch",
        ".fetchAll",
        ".save",
        ".send",
    ];
    let hit = |list: &[&str]| list.iter().any(|p| if p.starts_with('.') { name.ends_with(p) } else { name == *p });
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
        "rand"
            | "mt_rand"
            | "random_int"
            | "random_bytes"
            | "time"
            | "microtime"
            | "hrtime"
            | "date"
            | "uniqid"
            | "getenv"
            | "shuffle"
            | "array_rand"
            | "str_shuffle"
            | "lcg_value"
    )
}

/// What the value of an assignment says the name holds.
fn container_of(value: Node<'_>, src: &str) -> Option<Container> {
    match value.kind() {
        "array_creation_expression" => {
            let mut c = value.walk();
            let items: Vec<Node<'_>> = value.named_children(&mut c).collect();
            let literal =
                |item: &Node<'_>| item.named_child_count() == 1 && item.named_child(0).is_some_and(is_literal);
            let tiny = !items.is_empty() && items.len() <= 8 && items.iter().all(literal);
            // `['a' => 1]` is looked up by key.
            let keyed = items.iter().any(|item| item.named_child_count() == 2);
            Some(if keyed {
                Container::Dict
            } else if tiny {
                Container::Tiny
            } else {
                Container::List
            })
        }
        "string" | "encapsed_string" => Some(Container::Str),
        "function_call_expression" => {
            let name = value.child_by_field_name("function").map(|f| path_of(f, src)).unwrap_or_default();
            match name.as_str() {
                "array_flip" | "array_fill_keys" | "array_combine" | "array_count_values" => Some(Container::Dict),
                "implode" | "join" | "sprintf" | "str_repeat" | "trim" => Some(Container::Str),
                n if LISTS.contains(&n) => Some(Container::List),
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
    nested: Vec<Node<'t>>,
    params: Vec<String>,
    /// Parameters taken by reference: writing to them changes the caller's value.
    by_ref: Vec<String>,
    has_self: bool,
    /// The callee of each call as written, in the order of `scan.calls`.
    written: Vec<String>,
}

struct Walker<'a> {
    src: &'a str,
    symbols: Vec<Symbol>,
    spans: Vec<FnSpan>,
}

impl<'a> Walker<'a> {
    fn collect(&mut self, node: Node<'_>, scope: &[String], member: bool) {
        let mut cursor = node.walk();
        let children: Vec<Node<'_>> = node.named_children(&mut cursor).collect();
        for child in children {
            match child.kind() {
                kind if is_function(kind) => self.function(child, scope, member),
                "class_declaration" | "trait_declaration" | "interface_declaration" | "enum_declaration" => {
                    let mut inner = scope.to_vec();
                    if let Some(name) = child.child_by_field_name("name") {
                        inner.push(txt(name, self.src).to_string());
                    }
                    if let Some(body) = child.child_by_field_name("body") {
                        self.collect(body, &inner, true);
                    }
                }
                "comment" | "text" | "text_interpolation" => {}
                _ => self.collect(child, scope, member),
            }
        }
    }

    fn params(&self, list: Option<Node<'_>>) -> (Vec<Param>, Vec<String>) {
        let mut out = Vec::new();
        let mut by_ref = Vec::new();
        let Some(list) = list else { return (out, by_ref) };
        let mut c = list.walk();
        for p in list.named_children(&mut c) {
            let Some(name) = p.child_by_field_name("name") else { continue };
            let name = txt(name, self.src).trim_start_matches('$').to_string();
            let type_hint = p.child_by_field_name("type").map(|t| one_line(txt(t, self.src), 120));
            let mut parts = p.walk();
            if p.children(&mut parts).any(|part| part.kind() == "reference_modifier" || part.kind() == "&") {
                by_ref.push(name.clone());
            }
            out.push(Param { name, type_hint, ..Param::default() });
        }
        (out, by_ref)
    }

    fn function(&mut self, node: Node<'_>, scope: &[String], member: bool) {
        let src = self.src;
        let Some(name) = node.child_by_field_name("name") else { return };
        let simple = txt(name, src).to_string();
        let mut path = scope.to_vec();
        path.push(simple.clone());
        let qualified = path.join(".");
        let (params, by_ref) = self.params(node.child_by_field_name("parameters"));
        let mut parts = node.walk();
        let modifiers: Vec<String> = node
            .children(&mut parts)
            .filter(|m| m.kind().ends_with("_modifier"))
            .map(|m| txt(m, src).to_ascii_lowercase())
            .collect();
        let is_static = modifiers.iter().any(|m| m == "static");
        let has_self = member && !is_static;
        let returns = node
            .child_by_field_name("return_type")
            .map(|t| one_line(txt(t, src), 120))
            .filter(|t| !t.eq_ignore_ascii_case("void"));
        let mut st = State {
            scan: Scan::default(),
            stack: Vec::new(),
            counters: HashMap::new(),
            effects: Effects::default(),
            nested: Vec::new(),
            params: params.iter().map(|p| p.name.clone()).collect(),
            by_ref,
            has_self,
            written: Vec::new(),
        };
        for p in &params {
            let kind = match p.type_hint.as_deref().map(|t| t.trim_start_matches('?').to_ascii_lowercase()).as_deref() {
                Some("array") => Some(Container::List),
                Some("string") => Some(Container::Str),
                _ => None,
            };
            if kind.is_some() {
                st.scan.note_container(&p.name, kind);
            }
        }
        if let Some(body) = node.child_by_field_name("body") {
            self.scan(body, &mut st);
        }
        st.scan.has_return_value = returns.is_some() || txt(node, src).contains("return ");

        let mut sym = Symbol {
            name: qualified.clone(),
            kind: match (member, has_self) {
                (true, true) => SymbolKind::Method,
                (true, false) => SymbolKind::StaticMethod,
                _ => SymbolKind::Function,
            },
            line: line_of(node),
            end_line: end_line_of(node),
            returns,
            exported: !modifiers.iter().any(|m| m == "private" || m == "protected"),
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

    /// Records a write to `place`: `$this->total`, `$rows[$i]`, `$order->price`, `self::$count`.
    fn written(&self, st: &mut State<'_>, place: Node<'_>) {
        let whole = one_line(txt(place, self.src), 80);
        let mut n = place;
        let mut through_object = false;
        loop {
            match n.kind() {
                "variable_name" => {
                    let root = txt(n, self.src).trim_start_matches('$');
                    if root == "this" {
                        if st.has_self {
                            push_unique(&mut st.effects.writes_self, whole);
                        }
                    } else if st.params.iter().any(|p| p == root)
                        && !st.scan.bound.contains_key(root)
                        // An array comes in as a copy; an object or a reference does not.
                        && (st.by_ref.iter().any(|p| p == root) || through_object)
                    {
                        push_unique(&mut st.effects.mutates_params, whole);
                    }
                    return;
                }
                "scoped_property_access_expression" => {
                    push_unique(&mut st.effects.writes_global, whole);
                    return;
                }
                "member_access_expression" | "nullsafe_member_access_expression" => {
                    through_object = true;
                    match n.child_by_field_name("object") {
                        Some(object) => n = object,
                        None => return,
                    }
                }
                "subscript_expression" | "parenthesized_expression" => match n.named_child(0) {
                    Some(inner) => n = inner,
                    None => return,
                },
                _ => return,
            }
        }
    }

    /// The names an assignment binds: `$x`, and each name of `[$a, $b]`.
    fn targets(&self, left: Node<'_>, st: &mut State<'_>, names: &mut Vec<String>) {
        match left.kind() {
            "variable_name" => names.push(txt(left, self.src).trim_start_matches('$').to_string()),
            "list_literal" | "array_creation_expression" => variables(left, self.src, names),
            _ => self.written(st, left),
        }
    }

    fn scan<'t>(&self, node: Node<'t>, st: &mut State<'t>) {
        let src = self.src;
        let kind = node.kind();
        if is_function(kind) {
            st.nested.push(node);
            return;
        }
        match kind {
            "comment" | "class_declaration" => return,
            "for_statement" => {
                // `for ($i = 0; $i < $n; $i++)`: the counter and what it counts up to.
                let mut c = node.walk();
                let condition = node
                    .children_by_field_name("condition", &mut c)
                    .next()
                    .or_else(|| {
                        let mut c = node.walk();
                        node.named_children(&mut c).find(|n| n.kind() == "binary_expression")
                    })
                    .filter(|n| n.kind() == "binary_expression");
                let mut it = Iterated { is_range: true, ..Iterated::default() };
                let mut counter = None;
                if let Some(condition) = condition {
                    let left = condition.child_by_field_name("left");
                    let right = condition.child_by_field_name("right");
                    if let Some(right) = right {
                        variables(right, src, &mut it.roots);
                        it.small = int_literal(right, src).is_some_and(|v| v <= 16);
                    }
                    // `$j < $i` under a loop that counts `$i`: `$i` is a size here, not an item.
                    it.roots.retain(|root| !st.stack.iter().any(|l| st.counters.get(l) == Some(root)));
                    counter = left
                        .filter(|l| l.kind() == "variable_name")
                        .map(|l| txt(l, src).trim_start_matches('$').to_string());
                }
                let bound: Vec<String> = counter.iter().cloned().collect();
                let i = self.push_loop(st, node, LoopKind::For, it, &bound);
                if let Some(counter) = counter {
                    st.counters.insert(i, counter);
                }
                st.stack.push(i);
                Self::bind(st, &bound);
                let mut c = node.walk();
                for part in node.named_children(&mut c) {
                    self.scan(part, st);
                }
                st.stack.pop();
                return;
            }
            "foreach_statement" => {
                let body = node.child_by_field_name("body");
                let mut c = node.walk();
                let parts: Vec<Node<'t>> =
                    node.named_children(&mut c).filter(|p| body.is_none_or(|b| b.id() != p.id())).collect();
                let it = match parts.first() {
                    Some(value) => {
                        self.scan(*value, st);
                        iterated(*value, src)
                    }
                    None => Iterated::default(),
                };
                let mut bound = Vec::new();
                for target in parts.iter().skip(1) {
                    variables(*target, src, &mut bound);
                }
                let i = self.push_loop(st, node, LoopKind::For, it, &bound);
                st.stack.push(i);
                Self::bind(st, &bound);
                if let Some(body) = body {
                    self.scan(body, st);
                }
                st.stack.pop();
                return;
            }
            "while_statement" | "do_statement" => {
                if let Some(condition) = node.child_by_field_name("condition") {
                    self.scan(condition, st);
                }
                let i = self.push_loop(st, node, LoopKind::While, Iterated::default(), &[]);
                st.stack.push(i);
                if let Some(body) = node.child_by_field_name("body") {
                    self.scan(body, st);
                }
                st.stack.pop();
                return;
            }
            "break_statement" => {
                if let Some(l) = st.stack.last().and_then(|&i| st.scan.loops.get_mut(i)) {
                    l.exits_early = true;
                }
            }
            "return_statement" => {
                for &i in &st.stack {
                    if let Some(l) = st.scan.loops.get_mut(i) {
                        l.exits_early = true;
                    }
                }
            }
            "echo_statement" => push_unique(&mut st.effects.io, "echo".to_string()),
            "assignment_expression" | "reference_assignment_expression" => {
                if let (Some(left), Some(right)) = (node.child_by_field_name("left"), node.child_by_field_name("right"))
                {
                    if left.kind() == "variable_name" {
                        let name = txt(left, src).trim_start_matches('$').to_string();
                        let kind = container_of(right, src);
                        st.scan.note_container(&name, kind);
                        if kind == Some(Container::Str) {
                            st.scan.string_vars.insert(name.clone(), line_of(node));
                        }
                        if right.kind() == "object_creation_expression"
                            && let Some(class) = right.named_child(0)
                        {
                            st.scan.instances.push((name, path_of(class, src)));
                        }
                    }
                    let mut names = Vec::new();
                    self.targets(left, st, &mut names);
                    Self::bind(st, &names);
                }
            }
            "augmented_assignment_expression" => {
                if let Some(left) = node.child_by_field_name("left") {
                    let mut names = Vec::new();
                    self.targets(left, st, &mut names);
                    Self::bind(st, &names);
                }
            }
            "update_expression" => {
                if let Some(place) = node.child_by_field_name("argument").or_else(|| node.named_child(0)) {
                    let mut names = Vec::new();
                    self.targets(place, st, &mut names);
                    Self::bind(st, &names);
                }
            }
            "member_access_expression" => {
                let on_this = node.child_by_field_name("object").is_some_and(|o| txt(o, src) == "$this");
                if on_this && st.has_self {
                    push_unique(&mut st.effects.reads_self, one_line(txt(node, src), 80));
                }
            }
            "global_declaration" => {
                let mut names = Vec::new();
                variables(node, src, &mut names);
                for name in names {
                    push_unique(&mut st.effects.writes_global, name);
                }
            }
            "variable_name" | "name" => {
                st.scan.idents.insert(txt(node, src).trim_start_matches('$').to_string());
            }
            "function_call_expression"
            | "member_call_expression"
            | "nullsafe_member_call_expression"
            | "scoped_call_expression"
            | "object_creation_expression" => {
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

    fn call<'t>(&self, node: Node<'t>, st: &mut State<'t>) {
        let src = self.src;
        let kind = node.kind();
        let list = node.child_by_field_name("arguments").or_else(|| {
            let mut c = node.walk();
            node.named_children(&mut c).find(|n| n.kind() == "arguments")
        });
        // The callee as written, the name at its root and the method name of a method call.
        let (written, root, method, receiver) = match kind {
            "function_call_expression" => {
                let Some(function) = node.child_by_field_name("function") else { return };
                let name = path_of(function, src);
                if !plain_path(&name) || function.kind() == "variable_name" {
                    // `$handler($x)`: nothing to name.
                    let mut c = node.walk();
                    for child in node.named_children(&mut c) {
                        self.scan(child, st);
                    }
                    return;
                }
                let last = name.rsplit('.').next().unwrap_or(&name).to_string();
                (last.clone(), Some(last), None, None)
            }
            "object_creation_expression" => {
                let Some(class) = node.named_child(0).filter(|c| c.kind() != "arguments") else { return };
                let name = path_of(class, src);
                let last = name.rsplit('.').next().unwrap_or(&name).to_string();
                (last.clone(), Some(last), None, None)
            }
            _ => {
                let receiver = node.child_by_field_name("object").or_else(|| node.child_by_field_name("scope"));
                let Some(name) = node.child_by_field_name("name") else { return };
                let method = txt(name, src).to_string();
                let target = receiver.map(|r| path_of(r, src)).unwrap_or_default();
                let plain = plain_path(&target);
                let written = if plain { format!("{target}.{method}") } else { format!(".{method}") };
                let root = plain.then(|| target.split('.').next().unwrap_or_default().to_string());
                (written, root, Some(method), receiver)
            }
        };
        let mut args: Vec<Arg> = Vec::new();
        let mut values: Vec<Node<'t>> = Vec::new();
        if let Some(list) = list {
            let mut c = list.walk();
            for outer in list.named_children(&mut c) {
                let a = if outer.kind() == "argument" { outer.named_child(0).unwrap_or(outer) } else { outer };
                let mut roots = Vec::new();
                variables(a, src, &mut roots);
                args.push(Arg {
                    text: one_line(txt(a, src), 80),
                    literal: is_literal(a),
                    is_str: matches!(a.kind(), "string" | "encapsed_string"),
                    int: int_literal(a, src),
                    roots,
                    func: is_closure(a.kind()),
                });
                values.push(a);
            }
        }
        let io = io_of(&written);
        if io.is_some() {
            push_unique(&mut st.effects.io, written.clone());
        }
        if nondeterministic(&written) {
            push_unique(&mut st.effects.nondeterministic, written.clone());
        }
        if method.is_none()
            && MUTATING.contains(&written.as_str())
            && let Some(first) = values.first()
        {
            let mut names = Vec::new();
            self.targets(*first, st, &mut names);
            // The array itself changes: a by-reference parameter shows it to the caller.
            for name in names {
                if st.by_ref.contains(&name) && !st.scan.bound.contains_key(&name) {
                    push_unique(&mut st.effects.mutates_params, format!("${name}"));
                }
            }
        }
        // `in_array($x, $list)` in a loop walks the list every time.
        if method.is_none()
            && matches!(written.as_str(), "in_array" | "array_search")
            && !st.stack.is_empty()
            && let Some(collection) = values.get(1).map(|a| path_of(*a, src)).filter(|c| plain_path(c))
        {
            let first = collection.split('.').next().unwrap_or_default().to_string();
            let known = st.scan.containers.get(&first).copied();
            let walked = collection != first || !matches!(known, Some(Container::Tiny));
            if walked && !st.scan.mixed.contains(&first) {
                // Whatever the name held before, `in_array` reads it as a list.
                if collection == first && known != Some(Container::List) {
                    st.scan.containers.insert(first.clone(), Container::List);
                }
                st.scan.searches.push(SearchFact {
                    line: line_of(node),
                    loops: st.stack.clone(),
                    collection,
                    collection_root: first,
                    needle_is_str: args.first().is_some_and(|a| a.is_str),
                    source: one_line(txt(node, src), 120),
                });
            }
        }
        // The rules spell a sort `x.sort`.
        let sorts = method.is_none() && SORTS.contains(&written.as_str());
        let sorted = values.first().map(|a| path_of(*a, src)).filter(|p| plain_path(p));
        let for_rules = if sorts { format!("{}.sort", sorted.as_deref().unwrap_or("it")) } else { written.clone() };
        st.scan.calls.push(CallFact {
            canon: for_rules.clone(),
            callee: for_rules,
            line: line_of(node),
            loops: st.stack.clone(),
            awaited: false,
            args,
            root: if sorts { sorted.or(Some("it".to_string())) } else { root },
            recv_literal: false,
            io,
            is_new: kind == "object_creation_expression",
            source: one_line(txt(node, src), 120),
            once: false,
        });
        st.written.push(written.clone());

        if let Some(receiver) = receiver {
            self.scan(receiver, st);
        }
        // A function handed to `array_map` and its kind runs once per item of the array beside it.
        let per_item = method.is_none() && PER_ITEM.contains(&written.as_str());
        let array = values.iter().find(|a| !is_closure(a.kind())).copied();
        for a in values {
            if !(per_item && is_closure(a.kind())) {
                self.scan(a, st);
                continue;
            }
            let it = array.map(|v| iterated(v, src)).unwrap_or_default();
            let mut bound = Vec::new();
            if let Some(parameters) = a.child_by_field_name("parameters") {
                variables(parameters, src, &mut bound);
            }
            let i = self.push_loop(st, node, LoopKind::Callback, it, &bound);
            st.stack.push(i);
            Self::bind(st, &bound);
            if let Some(body) = a.child_by_field_name("body") {
                self.scan(body, st);
            }
            st.stack.pop();
        }
    }
}

fn imports(root: Node<'_>, src: &str) -> Vec<Import> {
    let mut out = Vec::new();
    let mut c = root.walk();
    for n in root.named_children(&mut c) {
        match n.kind() {
            "namespace_use_declaration" => {
                let text = squeeze(txt(n, src).trim_start_matches("use").trim_end_matches(';'));
                for module in text.split(',').filter(|m| !m.is_empty()) {
                    let module = module.split("as").next().unwrap_or(module).replace('\\', ".");
                    out.push(Import {
                        module,
                        names: Vec::new(),
                        line: line_of(n),
                        top_level: true,
                        ..Import::default()
                    });
                }
            }
            "expression_statement" => {
                let Some(inner) = n.named_child(0) else { continue };
                if matches!(
                    inner.kind(),
                    "require_expression" | "require_once_expression" | "include_expression" | "include_once_expression"
                ) && let Some(path) = inner.named_child(0)
                {
                    let text = txt(path, src);
                    let module = text.rsplit(['\'', '"']).nth(1).unwrap_or(text).trim_start_matches('/').to_string();
                    out.push(Import {
                        module,
                        names: Vec::new(),
                        line: line_of(n),
                        top_level: true,
                        ..Import::default()
                    });
                }
            }
            _ => {}
        }
    }
    out
}

/// The symbols and imports of one parsed file, and where each function sits in the text.
pub(crate) fn extract(root: Node<'_>, src: &str) -> (Vec<Symbol>, Vec<Import>, Vec<FnSpan>) {
    let mut w = Walker { src, symbols: Vec::new(), spans: Vec::new() };
    w.collect(root, &[], false);
    let mut imports = imports(root, src);
    imports.push(Facts::default().into_import());
    // Ids must stay unique: the first of two definitions with one name wins.
    let mut seen = HashSet::new();
    let keep: Vec<bool> = w.symbols.iter().map(|s| seen.insert(s.name.clone())).collect();
    let mut k = keep.iter();
    w.symbols.retain(|_| k.next().copied().unwrap_or(true));
    let mut k = keep.iter();
    w.spans.retain(|_| k.next().copied().unwrap_or(true));
    (w.symbols, imports, w.spans)
}

#[cfg(test)]
mod tests {
    use fa_core::graph::{SmellKind, SymbolKind};
    use fa_core::lang::Language;

    const SOURCE: &str = r#"<?php
declare(strict_types=1);
namespace Store\Demo;

use Store\Util\Text;
require_once __DIR__ . '/orders.php';

final class Shop {
    private array $orders = [];
    private int $calls = 0;

    public function duplicates(float $minimum): array {
        $report = ['count' => 0];
        for ($i = 0; $i < count($this->orders); $i++) {
            for ($j = 0; $j < $i; $j++) {
                if ($this->orders[$j]['id'] === $this->orders[$i]['id']) $report['count']++;
            }
        }
        return $report;
    }

    public function pairs(array $others): array {
        $found = [];
        foreach ($this->orders as $order) {
            foreach ($others as $other) {
                if ($order['id'] === $other['id']) $found[] = [$order, $other];
            }
        }
        return $found;
    }

    public function known(array $ids, array $wanted): array {
        return array_filter($wanted, fn($w) => in_array($w, $ids, true));
    }

    public function fine(array $wanted, array &$seen): string {
        $index = array_flip(array_column($this->orders, 'id'));
        $text = '';
        foreach ($wanted as $w) {
            if (!isset($index[$w])) continue;
            $text .= $w;
            $seen[] = $w;
            $this->calls++;
        }
        foreach (range(1, 3) as $n) echo $n;
        return $text;
    }

    public static function load(string $path): self {
        $shop = new self();
        $shop->orders = json_decode(file_get_contents($path), true);
        return $shop;
    }
}

function helper(array $rows): array {
    usort($rows, fn($a, $b) => $a <=> $b);
    return $rows;
}
"#;

    fn symbols() -> Vec<fa_core::graph::Symbol> {
        crate::index_file("src/shop.php", SOURCE, Language::Php).symbols
    }

    fn smells(name: &str) -> Vec<(SmellKind, u32)> {
        let all = symbols();
        let s = all.iter().find(|s| s.name == name).unwrap_or_else(|| panic!("{name} in {all:#?}"));
        s.smells.iter().map(|s| (s.kind, s.line)).collect()
    }

    #[test]
    fn php_methods_loops_and_patterns() {
        let index = crate::index_file("src/shop.php", SOURCE, Language::Php);
        assert_eq!(index.parse_errors, 0);
        let all = symbols();
        let names: Vec<(&str, SymbolKind)> = all.iter().map(|s| (s.name.as_str(), s.kind)).collect();
        assert_eq!(
            names,
            [
                ("Shop.duplicates", SymbolKind::Method),
                ("Shop.pairs", SymbolKind::Method),
                ("Shop.known", SymbolKind::Method),
                ("Shop.fine", SymbolKind::Method),
                ("Shop.load", SymbolKind::StaticMethod),
                ("helper", SymbolKind::Function),
            ]
        );
        // A counting loop inside another: every pair is visited.
        assert_eq!(smells("Shop.duplicates"), [(SmellKind::NestedLoop, 15)]);
        assert_eq!(smells("Shop.pairs"), [(SmellKind::NestedLoop, 25)]);
        // `in_array` once per item.
        assert!(smells("Shop.known").iter().any(|(k, l)| *k == SmellKind::LinearSearchInLoop && *l == 33));
        // A keyed lookup answers at once, a short range is no loop to worry about.
        assert_eq!(smells("Shop.fine"), []);

        let by = |name: &str| all.iter().find(|s| s.name == name).unwrap();
        assert_eq!(by("Shop.fine").effects.writes_self, ["$this->calls"]);
        assert_eq!(by("Shop.fine").effects.mutates_params, ["$seen[]"]);
        assert!(by("Shop.fine").effects.io.contains(&"echo".to_string()));
        assert!(by("Shop.load").effects.io.contains(&"file_get_contents".to_string()));
        assert_eq!(by("Shop.pairs").effects.mutates_params, Vec::<String>::new());
        assert_eq!(by("Shop.duplicates").loops.len(), 2);
        assert_eq!(by("Shop.duplicates").returns.as_deref(), Some("array"));
        assert!(by("helper").calls.iter().any(|c| c.callee == "usort"));

        let modules: Vec<&str> = index.imports.iter().map(|i| i.module.as_str()).filter(|m| !m.is_empty()).collect();
        assert!(modules.contains(&"Store.Util.Text") && modules.contains(&"orders.php"), "{modules:?}");
    }
}
