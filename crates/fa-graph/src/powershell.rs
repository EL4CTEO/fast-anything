//! PowerShell: symbols, calls, loops, effects and smells from a tree-sitter parse.
//!
//! The grammar wraps every value in a long chain of one-child nodes (`pipeline`, `logical_expression`,
//! ... down to `variable`), so [`core`] steps through them to the node that says something.
//! PowerShell does not tell upper case from lower case in names: variables are compared in lower case.

use crate::facts::Facts;
use crate::model::{Arg, CallFact, ConcatFact, Container, FnSpan, IoKind, LoopFact, LoopKind, Scan, SearchFact};
use crate::smells::{SymCtx, evaluate};
use crate::text::{body_hash, end_line_of, line_of, one_line, push_unique, squeeze, txt};
use fa_core::graph::{CallSite, Effects, Import, LoopInfo, Param, Smell, SmellKind, Symbol, SymbolKind};
use std::collections::{HashMap, HashSet};
use tree_sitter::Node;

/// Commands that run their script block once per item of the pipeline.
const PER_ITEM: &[&str] = &["foreach-object", "where-object", "%", "?", "foreach", "where"];

/// Methods that change the value they are called on.
const MUTATING: &[&str] = &[
    "add",
    "addrange",
    "remove",
    "removeat",
    "removeall",
    "clear",
    "insert",
    "sort",
    "reverse",
    "enqueue",
    "dequeue",
    "push",
    "pop",
    "set_item",
    "append",
    "appendline",
];

/// The node a chain of one-child wrappers leads to.
fn core(mut n: Node<'_>) -> Node<'_> {
    while n.named_child_count() == 1 {
        match n.named_child(0) {
            Some(inner) if inner.byte_range() == n.byte_range() => n = inner,
            _ => break,
        }
    }
    n
}

/// `$Orders`, `$this.Orders`, `$script:Total` as a path of names: `Orders`, `this.Orders`, `Total`.
fn path_of(n: Node<'_>, src: &str) -> String {
    let text = squeeze(txt(n, src)).replace("::", ".").replace(['$', '[', ']'], "");
    match text.split_once(':') {
        Some((scope, rest)) if matches!(scope.to_ascii_lowercase().as_str(), "script" | "global" | "local") => {
            rest.to_string()
        }
        _ => text,
    }
}

fn plain_path(text: &str) -> bool {
    !text.is_empty()
        && text.split('.').all(|part| {
            !part.is_empty()
                && part.chars().all(|c| c.is_alphanumeric() || c == '_')
                && !part.starts_with(|c: char| c.is_ascii_digit())
        })
}

fn variable_name(n: Node<'_>, src: &str) -> String {
    path_of(n, src).to_ascii_lowercase()
}

fn variables(n: Node<'_>, src: &str, out: &mut Vec<String>) {
    if n.kind() == "variable" {
        push_unique(out, variable_name(n, src));
        return;
    }
    let mut c = n.walk();
    for child in n.named_children(&mut c) {
        variables(child, src, out);
    }
}

fn int_literal(n: Node<'_>, src: &str) -> Option<i64> {
    let n = core(n);
    matches!(n.kind(), "decimal_integer_literal" | "integer_literal").then(|| txt(n, src).parse().ok()).flatten()
}

fn is_string(n: Node<'_>) -> bool {
    matches!(core(n).kind(), "string_literal" | "verbatim_string_characters" | "expandable_string_literal")
}

fn is_literal(n: Node<'_>) -> bool {
    let n = core(n);
    matches!(
        n.kind(),
        "decimal_integer_literal"
            | "integer_literal"
            | "real_literal"
            | "verbatim_string_characters"
            | "string_literal"
    )
}

/// The first descendant of this kind, the node itself included.
fn find<'t>(n: Node<'t>, kind: &str) -> Option<Node<'t>> {
    if n.kind() == kind {
        return Some(n);
    }
    let mut c = n.walk();
    n.named_children(&mut c).find_map(|child| find(child, kind))
}

/// A comparison with its operator: `(left, "-lt", right)`.
fn comparison<'t>(n: Node<'t>, src: &str) -> Option<(Node<'t>, String, Node<'t>)> {
    if n.kind() != "comparison_expression" || n.named_child_count() != 3 {
        return None;
    }
    let operator = n.named_child(1).filter(|o| o.kind() == "comparison_operator")?;
    Some((n.named_child(0)?, txt(operator, src).to_ascii_lowercase(), n.named_child(2)?))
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
    let n = core(n);
    match n.kind() {
        // `0..9`, `1..$n`.
        "range_expression" if n.named_child_count() == 2 => {
            out.is_range = true;
            out.small = n.named_child(0).and_then(|b| int_literal(b, src)).is_some()
                && n.named_child(1).and_then(|b| int_literal(b, src)).is_some_and(|v| v <= 16);
        }
        "variable" | "member_access" => {
            let text = path_of(n, src);
            if plain_path(&text) {
                out.over = Some(text);
            }
        }
        _ => {}
    }
    out
}

fn io_of(name: &str) -> Option<IoKind> {
    const QUIET: &[&str] = &[
        "write-host",
        "write-output",
        "write-verbose",
        "write-debug",
        "write-warning",
        "write-error",
        "write-information",
        "write-progress",
        "out-host",
        "out-null",
        "echo",
        "console.writeline",
        "console.write",
    ];
    const READ: &[&str] = &[
        "get-content",
        "test-path",
        "get-childitem",
        "get-item",
        "import-csv",
        "import-clixml",
        "get-filehash",
        "resolve-path",
        "gc",
        "ls",
        "dir",
        "cat",
        "file.readalltext",
        "file.readalllines",
        "file.readlines",
        "file.readallbytes",
        "file.exists",
        "directory.getfiles",
    ];
    const HEAVY: &[&str] = &[
        "set-content",
        "add-content",
        "out-file",
        "remove-item",
        "copy-item",
        "move-item",
        "new-item",
        "rename-item",
        "export-csv",
        "export-clixml",
        "invoke-webrequest",
        "invoke-restmethod",
        "invoke-sqlcmd",
        "invoke-command",
        "invoke-expression",
        "start-process",
        "start-job",
        "file.writealltext",
        "file.writealllines",
        "file.appendalltext",
        "file.delete",
        "file.copy",
    ];
    let name = name.to_ascii_lowercase();
    let hit = |list: &[&str]| list.iter().any(|p| name == *p || name.ends_with(&format!(".{p}")));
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
    let name = name.to_ascii_lowercase();
    matches!(name.as_str(), "get-date" | "get-random" | "new-guid")
        || name.ends_with("datetime.now")
        || name.ends_with("datetime.utcnow")
        || name.ends_with("guid.newguid")
        || name.ends_with("stopwatch.startnew")
}

/// What a type says a name holds: `[object[]]`, `[hashtable]`, `[System.Collections.Generic.List[int]]`.
fn container_of_type(text: &str) -> Option<Container> {
    let text = squeeze(text).to_ascii_lowercase();
    let text = text.trim_start_matches('[').trim_end_matches(']');
    if text.ends_with("[") || text.ends_with("[]") || text == "array" {
        return Some(Container::List);
    }
    let head = text.split('[').next().unwrap_or(text);
    match head.rsplit('.').next().unwrap_or(head) {
        "hashset" | "sortedset" => Some(Container::Set),
        "hashtable" | "dictionary" | "ordered" | "sorteddictionary" | "ordereddictionary" | "concurrentdictionary" => {
            Some(Container::Dict)
        }
        "list" | "arraylist" | "collection" => Some(Container::List),
        "queue" | "stack" | "linkedlist" => Some(Container::Deque),
        "string" | "stringbuilder" => Some(Container::Str),
        _ => None,
    }
}

/// What the value of an assignment says the name holds.
fn container_of(value: Node<'_>, src: &str) -> Option<Container> {
    let n = core(value);
    match n.kind() {
        "array_expression" => Some(Container::List),
        "hash_literal_expression" => Some(Container::Dict),
        "string_literal" | "verbatim_string_characters" | "expandable_string_literal" => Some(Container::Str),
        // `1, 2, 3`
        "array_literal_expression" => {
            let mut c = n.walk();
            let items: Vec<Node<'_>> = n.named_children(&mut c).collect();
            let tiny = items.len() <= 8 && items.iter().all(|i| is_literal(*i));
            Some(if tiny { Container::Tiny } else { Container::List })
        }
        // `[List[int]]::new()`, `[ordered]@{}`
        "invokation_expression" | "cast_expression" => {
            n.named_child(0).filter(|t| t.kind() == "type_literal").and_then(|t| container_of_type(txt(t, src)))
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
    has_self: bool,
    /// The callee of each call as written, in the order of `scan.calls`.
    written: Vec<String>,
    /// `$list += $item` in a loop: the line and the source.
    appends: Vec<(u32, String)>,
}

struct Walker<'a> {
    src: &'a str,
    symbols: Vec<Symbol>,
    spans: Vec<FnSpan>,
}

impl<'a> Walker<'a> {
    fn collect(&mut self, node: Node<'_>, scope: &[String]) {
        let mut cursor = node.walk();
        let children: Vec<Node<'_>> = node.named_children(&mut cursor).collect();
        for child in children {
            match child.kind() {
                "function_statement" => self.function(child, scope, false),
                "class_statement" => {
                    let mut inner = scope.to_vec();
                    let mut c = child.walk();
                    if let Some(name) = child.named_children(&mut c).find(|n| n.kind() == "simple_name") {
                        inner.push(txt(name, self.src).to_string());
                    }
                    let mut c = child.walk();
                    let methods: Vec<Node<'_>> =
                        child.named_children(&mut c).filter(|n| n.kind() == "class_method_definition").collect();
                    for method in methods {
                        self.function(method, &inner, true);
                    }
                }
                "comment" => {}
                _ => self.collect(child, scope),
            }
        }
    }

    /// The parameters written in `param(...)`, in `function F($a)` or in a method's list.
    fn params(&self, node: Node<'_>) -> Vec<Param> {
        let src = self.src;
        let mut out = Vec::new();
        let mut c = node.walk();
        let mut lists: Vec<Node<'_>> = Vec::new();
        for part in node.named_children(&mut c) {
            match part.kind() {
                "function_parameter_declaration" | "class_method_parameter_list" => lists.push(part),
                "script_block" => {
                    let mut inner = part.walk();
                    lists.extend(part.named_children(&mut inner).filter(|n| n.kind() == "param_block"));
                }
                _ => {}
            }
        }
        fn each<'t>(n: Node<'t>, out: &mut Vec<Node<'t>>) {
            if matches!(n.kind(), "script_parameter" | "class_method_parameter") {
                out.push(n);
                return;
            }
            let mut c = n.walk();
            for child in n.named_children(&mut c) {
                each(child, out);
            }
        }
        let mut found = Vec::new();
        for list in lists {
            each(list, &mut found);
        }
        for p in found {
            let mut c = p.walk();
            let Some(name) = p.named_children(&mut c).filter(|n| n.kind() == "variable").last() else { continue };
            let type_hint = find(p, "type_literal").map(|t| one_line(txt(t, src), 120));
            out.push(Param { name: path_of(name, src), type_hint, ..Param::default() });
        }
        out
    }

    fn function(&mut self, node: Node<'_>, scope: &[String], member: bool) {
        let src = self.src;
        let mut c = node.walk();
        let Some(name) = node.named_children(&mut c).find(|n| matches!(n.kind(), "function_name" | "simple_name"))
        else {
            return;
        };
        let simple = txt(name, src).to_string();
        let mut path = scope.to_vec();
        path.push(simple.clone());
        let qualified = path.join(".");
        let params = self.params(node);
        let is_static = member && txt(node, src).trim_start().to_ascii_lowercase().starts_with("static");
        let has_self = member && !is_static;
        let mut st = State {
            scan: Scan::default(),
            stack: Vec::new(),
            counters: HashMap::new(),
            effects: Effects::default(),
            nested: Vec::new(),
            params: params.iter().map(|p| p.name.to_ascii_lowercase()).collect(),
            has_self,
            written: Vec::new(),
            appends: Vec::new(),
        };
        for p in &params {
            if let Some(kind) = p.type_hint.as_deref().and_then(container_of_type) {
                st.scan.note_container(&p.name.to_ascii_lowercase(), Some(kind));
                if kind == Container::Str {
                    st.scan.string_vars.insert(p.name.to_ascii_lowercase(), line_of(node));
                }
            }
        }
        let mut c = node.walk();
        let body = node.named_children(&mut c).find(|n| n.kind() == "script_block");
        if let Some(body) = body {
            let mut c = body.walk();
            for part in body.named_children(&mut c) {
                if part.kind() != "param_block" {
                    self.scan(part, &mut st);
                }
            }
        }
        // Whatever a function leaves on the pipeline is its answer.
        st.scan.has_return_value = true;

        let mut sym = Symbol {
            name: qualified.clone(),
            kind: match (member, has_self) {
                (true, true) => SymbolKind::Method,
                (true, false) => SymbolKind::StaticMethod,
                _ => SymbolKind::Function,
            },
            line: line_of(node),
            end_line: end_line_of(node),
            exported: true,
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
        for (line, detail) in st.appends {
            sym.smells.push(Smell { kind: SmellKind::ArrayAppendInLoop, line, detail });
        }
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

    /// Records a write to `place` (`$this.Total`, `$rows[$i]`, `$script:count`) and returns the
    /// name it binds when it is a plain variable.
    fn written(&self, st: &mut State<'_>, place: Node<'_>, changed: bool) -> Option<String> {
        let place = core(place);
        let whole = one_line(txt(place, self.src), 80);
        let mut n = place;
        loop {
            match n.kind() {
                "variable" => {
                    let text = squeeze(txt(n, self.src)).to_ascii_lowercase();
                    let root = variable_name(n, self.src);
                    let direct = n.id() == place.id() && !changed;
                    if text.starts_with("$script:") || text.starts_with("$global:") {
                        push_unique(&mut st.effects.writes_global, root);
                        return None;
                    }
                    if root == "this" {
                        if st.has_self && !direct {
                            push_unique(&mut st.effects.writes_self, whole);
                        }
                        return None;
                    }
                    // Assigning the parameter itself changes a local name; writing through it does not.
                    if !direct && st.params.contains(&root) && !st.scan.bound.contains_key(&root) {
                        push_unique(&mut st.effects.mutates_params, whole);
                    }
                    return direct.then_some(root);
                }
                "member_access" | "element_access" => {
                    let inner = n.named_child(0)?;
                    n = core(inner)
                }
                _ => return None,
            }
        }
    }

    fn scan<'t>(&self, node: Node<'t>, st: &mut State<'t>) {
        let src = self.src;
        match node.kind() {
            "function_statement" => {
                st.nested.push(node);
                return;
            }
            "comment" | "class_statement" => return,
            "for_statement" => {
                // `for ($i = 0; $i -lt $n; $i++)`: the counter and what it counts up to.
                let condition = node
                    .child_by_field_name("for_condition")
                    .and_then(|c| find(c, "comparison_expression"))
                    .map(core)
                    .and_then(|c| comparison(c, src));
                let mut it = Iterated { is_range: true, ..Iterated::default() };
                let mut counter = None;
                if let Some((left, operator, right)) = condition
                    && matches!(operator.as_str(), "-lt" | "-le" | "-ne")
                {
                    variables(right, src, &mut it.roots);
                    it.small = int_literal(right, src).is_some_and(|v| v <= 16);
                    counter = Some(core(left)).filter(|l| l.kind() == "variable").map(|l| variable_name(l, src));
                }
                // `$j -lt $i` under a loop that counts `$i`: `$i` is a size here, not an item.
                it.roots.retain(|root| !st.stack.iter().any(|l| st.counters.get(l) == Some(root)));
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
                let mut c = node.walk();
                let parts: Vec<Node<'t>> = node.named_children(&mut c).collect();
                let item = parts.iter().find(|p| p.kind() == "variable").copied();
                let body = parts.iter().rfind(|p| p.kind() == "statement_block").copied();
                let value = parts
                    .iter()
                    .find(|p| {
                        item.is_none_or(|i| i.id() != p.id())
                            && body.is_none_or(|b| b.id() != p.id())
                            && p.kind() != "foreach_parameter"
                    })
                    .copied();
                let it = match value {
                    Some(value) => {
                        self.scan(value, st);
                        iterated(value, src)
                    }
                    None => Iterated::default(),
                };
                let bound: Vec<String> = item.map(|i| variable_name(i, src)).into_iter().collect();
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
                let i = self.push_loop(st, node, LoopKind::While, Iterated::default(), &[]);
                st.stack.push(i);
                let mut c = node.walk();
                for part in node.named_children(&mut c) {
                    self.scan(part, st);
                }
                st.stack.pop();
                return;
            }
            "flow_control_statement" => {
                let word = txt(node, src).trim_start().to_ascii_lowercase();
                if word.starts_with("break") {
                    if let Some(l) = st.stack.last().and_then(|&i| st.scan.loops.get_mut(i)) {
                        l.exits_early = true;
                    }
                } else if word.starts_with("return") || word.starts_with("throw") || word.starts_with("exit") {
                    for &i in &st.stack {
                        if let Some(l) = st.scan.loops.get_mut(i) {
                            l.exits_early = true;
                        }
                    }
                }
            }
            "assignment_expression" => {
                let mut c = node.walk();
                let parts: Vec<Node<'t>> = node.named_children(&mut c).collect();
                let left = parts.iter().find(|p| p.kind() == "left_assignment_expression").copied();
                let operator = parts.iter().find(|p| p.kind() == "assignement_operator").map(|o| txt(*o, src).trim());
                let value = node.child_by_field_name("value").or_else(|| parts.last().copied());
                if let Some(left) = left {
                    let adds = operator == Some("+=");
                    let name = self.written(st, left, adds && core(left).kind() != "variable");
                    if let Some(name) = name {
                        if adds {
                            // A PowerShell array cannot grow: `+=` makes a new one and copies every item.
                            if st.scan.containers.get(&name) == Some(&Container::List) && !st.stack.is_empty() {
                                st.appends.push((line_of(node), one_line(txt(node, src), 120)));
                            }
                            // Text built piece by piece: every `+=` copies what is already there.
                            if st.scan.string_vars.contains_key(&name) && !st.stack.is_empty() {
                                st.scan.concats.push(ConcatFact {
                                    line: line_of(node),
                                    loops: st.stack.clone(),
                                    name: name.clone(),
                                    source: one_line(txt(node, src), 120),
                                });
                            }
                        } else if operator == Some("=") {
                            let kind = value.and_then(|v| container_of(v, src));
                            st.scan.note_container(&name, kind);
                            if kind == Some(Container::Str) {
                                st.scan.string_vars.insert(name.clone(), line_of(node));
                            }
                        }
                        // An array that grows is still the array searched: `+=` does not make it a new name.
                        if !(adds && st.scan.containers.get(&name) == Some(&Container::List)) {
                            Self::bind(st, &[name]);
                        }
                    }
                }
                if let Some(value) = value {
                    self.scan(value, st);
                }
                return;
            }
            "post_increment_expression"
            | "post_decrement_expression"
            | "pre_increment_expression"
            | "pre_decrement_expression" => {
                if let Some(place) = node.named_child(0)
                    && let Some(name) = self.written(st, place, false)
                {
                    Self::bind(st, &[name]);
                }
            }
            "comparison_expression" => {
                // `$list -contains $x` and `$x -in $list` walk the list every time.
                if let Some((left, operator, right)) = comparison(node, src) {
                    let collection = match operator.as_str() {
                        "-contains" | "-notcontains" | "-ccontains" | "-icontains" => Some((left, right)),
                        "-in" | "-notin" | "-cin" | "-iin" => Some((right, left)),
                        _ => None,
                    };
                    if let Some((collection, needle)) = collection
                        && !st.stack.is_empty()
                    {
                        self.search(st, node, core(collection), is_string(needle));
                    }
                }
            }
            "member_access" => {
                let on_this = node.named_child(0).is_some_and(|o| txt(o, src).eq_ignore_ascii_case("$this"));
                if on_this && st.has_self {
                    push_unique(&mut st.effects.reads_self, one_line(txt(node, src), 80));
                }
            }
            "variable" => {
                st.scan.idents.insert(variable_name(node, src));
            }
            "command" => {
                self.command(node, st);
                return;
            }
            "invokation_expression" => {
                self.invocation(node, st);
                return;
            }
            _ => {}
        }
        let mut c = node.walk();
        for child in node.named_children(&mut c) {
            self.scan(child, st);
        }
    }

    fn search(&self, st: &mut State<'_>, at: Node<'_>, collection: Node<'_>, needle_is_str: bool) {
        if collection.kind() != "variable" {
            return;
        }
        let name = variable_name(collection, self.src);
        if st.scan.containers.get(&name) == Some(&Container::List) && !st.scan.mixed.contains(&name) {
            st.scan.searches.push(SearchFact {
                line: line_of(at),
                loops: st.stack.clone(),
                collection: name.clone(),
                collection_root: name,
                needle_is_str,
                source: one_line(txt(at, self.src), 120),
            });
        }
    }

    fn push_call(&self, st: &mut State<'_>, node: Node<'_>, written: String, root: Option<String>, args: Vec<Arg>) {
        let io = io_of(&written);
        if io.is_some() {
            push_unique(&mut st.effects.io, written.clone());
        }
        if nondeterministic(&written) {
            push_unique(&mut st.effects.nondeterministic, written.clone());
        }
        let lower = written.to_ascii_lowercase();
        // The rules spell a sort `x.sort`.
        let sorts = lower == "sort-object" || lower == "sort" || lower.ends_with(".sort");
        let for_rules = if sorts { "it.sort".to_string() } else { written.clone() };
        st.scan.calls.push(CallFact {
            canon: for_rules.clone(),
            callee: for_rules,
            line: line_of(node),
            loops: st.stack.clone(),
            awaited: false,
            args,
            root: if sorts { Some("it".to_string()) } else { root },
            recv_literal: false,
            io,
            is_new: lower == "new-object" || lower.ends_with(".new"),
            source: one_line(txt(node, self.src), 120),
            once: false,
        });
        st.written.push(written);
    }

    fn args(&self, list: Option<Node<'_>>) -> Vec<Arg> {
        let mut out = Vec::new();
        let Some(list) = list else { return out };
        let mut c = list.walk();
        for a in list.named_children(&mut c) {
            if a.kind() == "command_argument_sep" {
                continue;
            }
            let mut roots = Vec::new();
            variables(a, self.src, &mut roots);
            out.push(Arg {
                text: one_line(txt(a, self.src), 80),
                literal: is_literal(a),
                is_str: is_string(a),
                int: int_literal(a, self.src),
                roots,
                func: core(a).kind() == "script_block_expression",
            });
        }
        out
    }

    /// `Get-Content -Path $file`, `$rows | ForEach-Object { ... }`.
    fn command<'t>(&self, node: Node<'t>, st: &mut State<'t>) {
        let src = self.src;
        let Some(name) = node.child_by_field_name("command_name") else {
            let mut c = node.walk();
            for child in node.named_children(&mut c) {
                self.scan(child, st);
            }
            return;
        };
        let written = txt(name, src).trim().to_string();
        let elements = node.child_by_field_name("command_elements");
        let args = self.args(elements);
        self.push_call(st, node, written.clone(), Some(written.clone()), args);
        let per_item = PER_ITEM.contains(&written.to_ascii_lowercase().as_str());
        let Some(elements) = elements else { return };
        let mut c = elements.walk();
        for a in elements.named_children(&mut c) {
            let block = core(a);
            if !(per_item && block.kind() == "script_block_expression") {
                self.scan(a, st);
                continue;
            }
            // What comes down the pipeline: the first step of the chain this command is in.
            let source = node
                .parent()
                .filter(|p| p.kind() == "pipeline_chain" || p.kind() == "pipeline")
                .and_then(|p| p.named_child(0))
                .filter(|first| first.id() != node.id());
            let it = source.map(|s| iterated(s, src)).unwrap_or_default();
            let bound = vec!["_".to_string(), "psitem".to_string()];
            let i = self.push_loop(st, node, LoopKind::Callback, it, &bound);
            st.stack.push(i);
            Self::bind(st, &bound);
            self.scan(block, st);
            st.stack.pop();
        }
    }

    /// `$list.Add($x)`, `[System.IO.File]::ReadAllText($path)`.
    fn invocation<'t>(&self, node: Node<'t>, st: &mut State<'t>) {
        let src = self.src;
        let mut c = node.walk();
        let parts: Vec<Node<'t>> = node.named_children(&mut c).collect();
        let receiver = parts.first().copied();
        let list = parts.iter().find(|p| p.kind() == "argument_list").copied();
        let method = parts
            .iter()
            .find(|p| matches!(p.kind(), "member_name" | "simple_name"))
            .map(|m| txt(*m, src).trim().to_string());
        let (Some(receiver), Some(method)) = (receiver, method) else {
            for part in parts {
                self.scan(part, st);
            }
            return;
        };
        let target = path_of(receiver, src);
        let plain = plain_path(&target);
        let written = if plain { format!("{target}.{method}") } else { format!(".{method}") };
        let root = plain.then(|| target.split('.').next().unwrap_or_default().to_string());
        let args = self.args(list);
        let lower = method.to_ascii_lowercase();
        if MUTATING.contains(&lower.as_str()) {
            self.written(st, receiver, true);
        }
        if matches!(lower.as_str(), "contains" | "indexof") && !st.stack.is_empty() {
            let needle_is_str = args.first().is_some_and(|a| a.is_str);
            self.search(st, node, core(receiver), needle_is_str);
        }
        self.push_call(st, node, written, root, args);
        self.scan(receiver, st);
        let Some(list) = list else { return };
        // `$rows.ForEach({ ... })` and `$rows.Where({ ... })` run the block once per item.
        let per_item = matches!(lower.as_str(), "foreach" | "where");
        let mut c = list.walk();
        for a in list.named_children(&mut c) {
            let block = core(a);
            if !(per_item && block.kind() == "script_block_expression") {
                self.scan(a, st);
                continue;
            }
            let bound = vec!["_".to_string(), "psitem".to_string()];
            let i = self.push_loop(st, node, LoopKind::Callback, iterated(receiver, src), &bound);
            st.stack.push(i);
            Self::bind(st, &bound);
            self.scan(block, st);
            st.stack.pop();
        }
    }
}

/// Dot-sourced scripts and imported modules: `. ./lib.ps1`, `Import-Module ./Tools.psm1`.
fn imports(root: Node<'_>, src: &str, out: &mut Vec<Import>) {
    let mut c = root.walk();
    for n in root.named_children(&mut c) {
        match n.kind() {
            "function_statement" | "class_statement" => {}
            "command" => {
                let name = n.child_by_field_name("command_name").map(|c| txt(c, src).trim().to_ascii_lowercase());
                let dotted = txt(n, src).trim_start().starts_with(". ");
                let first = n.child_by_field_name("command_elements").and_then(|list| {
                    let mut c = list.walk();
                    list.named_children(&mut c)
                        .find(|a| !matches!(a.kind(), "command_argument_sep" | "command_parameter"))
                });
                let module = match (name.as_deref(), dotted) {
                    (Some("import-module" | "using"), _) => first.map(|a| txt(a, src)),
                    (Some(_), true) => n.child_by_field_name("command_name").map(|c| txt(c, src)),
                    _ => None,
                };
                if let Some(module) = module {
                    let module = module.trim().trim_matches(['"', '\'']).to_string();
                    out.push(Import {
                        module,
                        names: Vec::new(),
                        line: line_of(n),
                        top_level: true,
                        ..Import::default()
                    });
                }
            }
            _ => imports(n, src, out),
        }
    }
}

/// The symbols and imports of one parsed file, and where each function sits in the text.
pub(crate) fn extract(root: Node<'_>, src: &str) -> (Vec<Symbol>, Vec<Import>, Vec<FnSpan>) {
    let mut w = Walker { src, symbols: Vec::new(), spans: Vec::new() };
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

    const SOURCE: &str = r#"Set-StrictMode -Version Latest
Import-Module ./Tools.psm1

function Get-Duplicates {
    param([object[]]$Orders, [double]$Minimum)
    $count = 0
    for ($i = 0; $i -lt $Orders.Count; $i++) {
        for ($j = 0; $j -lt $i; $j++) {
            if ($Orders[$j].id -eq $Orders[$i].id) { $count++ }
        }
    }
    return $count
}

function Get-Pairs($Orders, $Others) {
    $found = [System.Collections.Generic.List[object]]::new()
    foreach ($order in $Orders) {
        foreach ($other in $Others) {
            if ($order.id -eq $other.id) { $found.Add($order) }
        }
    }
    $found
}

function Get-Known {
    param([int[]]$Ids, [int[]]$Wanted)
    $Wanted | Where-Object { $Ids -contains $_ }
}

function Get-Fine {
    param([int[]]$Wanted, [hashtable]$Seen, $Log)
    $index = @{}
    $text = ''
    foreach ($w in $Wanted) {
        if (-not $index.ContainsKey($w)) { continue }
        $text += "$w"
        $Seen[$w] = $true
        $script:calls++
    }
    foreach ($n in 1..3) { Write-Host $n }
    $Log.Add($text)
    Get-Content -Path 'a.txt' | Sort-Object
}

class Shop {
    [int]$Count
    [int] Total([int]$Extra) {
        $this.Count += 1
        return $this.Count + $Extra
    }
}
"#;

    fn symbols() -> Vec<fa_core::graph::Symbol> {
        crate::index_file("tools/shop.ps1", SOURCE, Language::PowerShell).symbols
    }

    fn smells(name: &str) -> Vec<(SmellKind, u32)> {
        let all = symbols();
        let s = all.iter().find(|s| s.name == name).unwrap_or_else(|| panic!("{name} in {all:#?}"));
        s.smells.iter().map(|s| (s.kind, s.line)).collect()
    }

    #[test]
    fn an_array_searched_and_grown_in_a_loop_is_marked() {
        let text = "function Get-Unique2([int]$n) {\n  $seen = @()\n  for ($i = 0; $i -lt $n; $i++) { $v = ($i * 7919) % $n; if ($seen -notcontains $v) { $seen += $v } }\n  return $seen.Count\n}\nfunction Get-Table($n) {\n  $seen = @{}\n  $sum = 0\n  for ($i = 0; $i -lt $n; $i++) { if (-not $seen.ContainsKey($i)) { $seen[$i] = 1; $sum += $i } }\n}\n";
        let all = crate::index_file("u.ps1", text, Language::PowerShell).symbols;
        let kinds = |name: &str| -> Vec<SmellKind> {
            all.iter().find(|s| s.name == name).unwrap().smells.iter().map(|s| s.kind).collect()
        };
        assert_eq!(kinds("Get-Unique2"), [SmellKind::LinearSearchInLoop, SmellKind::ArrayAppendInLoop]);
        assert_eq!(kinds("Get-Table"), []);
    }

    #[test]
    fn powershell_functions_loops_and_patterns() {
        let index = crate::index_file("tools/shop.ps1", SOURCE, Language::PowerShell);
        assert_eq!(index.parse_errors, 0);
        let all = symbols();
        let names: Vec<(&str, SymbolKind)> = all.iter().map(|s| (s.name.as_str(), s.kind)).collect();
        assert_eq!(
            names,
            [
                ("Get-Duplicates", SymbolKind::Function),
                ("Get-Pairs", SymbolKind::Function),
                ("Get-Known", SymbolKind::Function),
                ("Get-Fine", SymbolKind::Function),
                ("Shop.Total", SymbolKind::Method),
            ]
        );
        // A counting loop inside another: every pair is visited.
        assert_eq!(smells("Get-Duplicates"), [(SmellKind::NestedLoop, 8)]);
        assert_eq!(smells("Get-Pairs"), [(SmellKind::NestedLoop, 18)]);
        // `-contains` once per item of the pipeline.
        assert!(smells("Get-Known").iter().any(|(k, l)| *k == SmellKind::LinearSearchInLoop && *l == 27));
        // A keyed lookup answers at once, a short range is no loop to worry about.
        let fine = smells("Get-Fine");
        assert!(
            !fine.iter().any(|(k, _)| matches!(k, SmellKind::NestedLoop | SmellKind::LinearSearchInLoop)),
            "{fine:?}"
        );
        assert!(fine.iter().any(|(k, l)| *k == SmellKind::StringConcatInLoop && *l == 36), "{fine:?}");

        let by = |name: &str| all.iter().find(|s| s.name == name).unwrap();
        assert_eq!(by("Get-Duplicates").params.len(), 2);
        assert_eq!(by("Get-Pairs").params.len(), 2);
        assert_eq!(by("Get-Duplicates").loops.len(), 2);
        assert_eq!(by("Get-Fine").effects.mutates_params, ["$Seen[$w]", "$Log"]);
        assert_eq!(by("Get-Fine").effects.writes_global, ["calls"]);
        assert!(by("Get-Fine").effects.io.contains(&"Write-Host".to_string()));
        assert!(by("Get-Fine").effects.io.contains(&"Get-Content".to_string()));
        assert!(by("Get-Fine").calls.iter().any(|c| c.callee == "Sort-Object"));
        assert_eq!(by("Shop.Total").effects.writes_self, ["$this.Count"]);
        assert_eq!(by("Shop.Total").params.len(), 1);

        let modules: Vec<&str> = index.imports.iter().map(|i| i.module.as_str()).filter(|m| !m.is_empty()).collect();
        assert!(modules.contains(&"./Tools.psm1"), "{modules:?}");
    }
}
