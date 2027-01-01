//! Ruby: symbols, calls, loops, effects and smells from a tree-sitter parse.
//!
//! Ruby loops are mostly method calls with a block (`orders.each do |o| ... end`), so a call that
//! hands a block to a per-item method counts as a loop over its receiver. A `while` that counts
//! (`while i < n` with `i += 1` in the body) is a counting loop, not a loop on a condition.
//!
//! Names join the classes with dots: `Store.Shop.duplicates`.

use crate::facts::Facts;
use crate::model::{Arg, CallFact, ConcatFact, Container, FnSpan, IoKind, LoopFact, LoopKind, Scan, SearchFact};
use crate::smells::{SymCtx, evaluate};
use crate::text::{body_hash, end_line_of, line_of, one_line, push_unique, squeeze, txt};
use fa_core::graph::{CallSite, Effects, Import, LoopInfo, Param, Symbol, SymbolKind};
use std::collections::{HashMap, HashSet};
use tree_sitter::Node;

/// Methods that run their block once per item of the receiver.
const PER_ITEM: &[&str] = &[
    "each",
    "each_with_index",
    "each_with_object",
    "each_index",
    "each_key",
    "each_value",
    "each_pair",
    "each_char",
    "each_line",
    "each_slice",
    "each_cons",
    "each_entry",
    "reverse_each",
    "map",
    "map!",
    "collect",
    "collect!",
    "flat_map",
    "filter_map",
    "select",
    "select!",
    "filter",
    "filter!",
    "reject",
    "reject!",
    "delete_if",
    "keep_if",
    "find",
    "detect",
    "find_all",
    "find_index",
    "index",
    "rindex",
    "any?",
    "all?",
    "none?",
    "one?",
    "count",
    "sum",
    "inject",
    "reduce",
    "partition",
    "group_by",
    "min_by",
    "max_by",
    "sort_by",
    "sort_by!",
    "uniq",
    "take_while",
    "drop_while",
    "to_h",
    "transform_values",
    "transform_keys",
    "tally_by",
    "cycle",
];

/// Methods that count: `n.times`, `1.upto(n)`.
const COUNTS: &[&str] = &["times", "upto", "downto", "step"];

/// Steps between a collection and the loop over it: `rows.each_with_index.map` walks `rows`.
const VIEWS: &[&str] = &[
    "each",
    "each_with_index",
    "with_index",
    "each_char",
    "chars",
    "lines",
    "bytes",
    "keys",
    "values",
    "to_a",
    "reverse",
    "lazy",
    "entries",
    "each_slice",
    "each_cons",
    "dup",
];

/// Methods that change the value they are called on.
const MUTATING: &[&str] = &[
    "push",
    "append",
    "prepend",
    "unshift",
    "pop",
    "shift",
    "insert",
    "concat",
    "delete",
    "delete_at",
    "delete_if",
    "keep_if",
    "clear",
    "replace",
    "store",
    "merge!",
    "update",
    "fill",
    "add",
    "subtract",
];

const SORTS: &[&str] = &["sort", "sort!", "sort_by", "sort_by!"];

/// Calls that answer with a new array.
const LISTS: &[&str] = &[
    "to_a",
    "map",
    "collect",
    "select",
    "filter",
    "reject",
    "sort",
    "sort_by",
    "split",
    "keys",
    "values",
    "flat_map",
    "filter_map",
    "uniq",
    "compact",
    "flatten",
    "reverse",
    "chars",
    "lines",
    "zip",
    "take",
    "drop",
    "first",
];

/// `orders`, `@orders`, `self.orders`, `Shop.all`: a name or a path of names, nothing computed.
fn plain_path(text: &str) -> bool {
    !text.is_empty()
        && text.split('.').all(|part| {
            let part = part.trim_start_matches(['@', '$']);
            !part.is_empty()
                && part.chars().all(|c| c.is_alphanumeric() || c == '_')
                && !part.starts_with(|c: char| c.is_ascii_digit())
        })
}

fn path_of(n: Node<'_>, src: &str) -> String {
    squeeze(txt(n, src)).replace("::", ".").replace("&.", ".")
}

fn identifiers(n: Node<'_>, src: &str, out: &mut Vec<String>) {
    if matches!(n.kind(), "identifier" | "instance_variable" | "global_variable") {
        push_unique(out, txt(n, src).to_string());
    }
    let mut c = n.walk();
    for child in n.named_children(&mut c) {
        identifiers(child, src, out);
    }
}

fn int_literal(n: Node<'_>, src: &str) -> Option<i64> {
    (n.kind() == "integer").then(|| txt(n, src).replace('_', "").parse().ok()).flatten()
}

fn is_literal(n: Node<'_>) -> bool {
    match n.kind() {
        "integer" | "float" | "nil" | "true" | "false" | "simple_symbol" => true,
        "string" => {
            let mut c = n.walk();
            n.named_children(&mut c).all(|part| part.kind() != "interpolation")
        }
        _ => false,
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

fn iterated(mut n: Node<'_>, src: &str) -> Iterated {
    let mut out = Iterated::default();
    identifiers(n, src, &mut out.roots);
    loop {
        match n.kind() {
            "parenthesized_statements" => match n.named_child(0) {
                Some(inner) if n.named_child_count() == 1 => n = inner,
                _ => return out,
            },
            "range" => {
                out.is_range = true;
                let end = n.child_by_field_name("end");
                let begin = n.child_by_field_name("begin");
                out.small = begin.is_none_or(|b| b.kind() == "integer")
                    && end.and_then(|e| int_literal(e, src)).is_some_and(|v| v <= 16);
                return out;
            }
            "call" => {
                let name = n.child_by_field_name("method").map(|m| txt(m, src)).unwrap_or_default();
                let receiver = n.child_by_field_name("receiver");
                let bare = n.child_by_field_name("arguments").is_none() && n.child_by_field_name("block").is_none();
                match receiver {
                    Some(receiver) if VIEWS.contains(&name) => n = receiver,
                    // `rows.first(3)`, `rows.take(2)`: a few items.
                    Some(_) if matches!(name, "first" | "take" | "last") => {
                        out.small = n
                            .child_by_field_name("arguments")
                            .and_then(|a| a.named_child(0))
                            .and_then(|a| int_literal(a, src))
                            .is_some_and(|v| v <= 16);
                        out.is_range = out.small;
                        return out;
                    }
                    // `self.orders` and `shop.orders` read like a field.
                    Some(_) if bare => {
                        let text = path_of(n, src);
                        if plain_path(&text) {
                            out.over = Some(text);
                        }
                        return out;
                    }
                    _ => return out,
                }
            }
            _ => {
                let text = path_of(n, src);
                if plain_path(&text) {
                    out.over = Some(text);
                }
                return out;
            }
        }
    }
}

fn io_of(name: &str) -> Option<IoKind> {
    const QUIET: &[&str] = &["puts", "print", "p", "pp", "printf", "warn", "putc", ".flush", ".puts", ".print"];
    const READ: &[&str] = &[
        "File.read",
        "File.readlines",
        "File.open",
        "File.foreach",
        "File.exist?",
        "File.binread",
        "IO.read",
        "IO.readlines",
        "Dir.glob",
        "Dir.entries",
        "Dir.children",
        "gets",
        ".readlines",
        ".readline",
        ".read",
    ];
    const HEAVY: &[&str] = &[
        "File.write",
        "File.delete",
        "File.rename",
        "FileUtils.mkdir_p",
        "FileUtils.rm_rf",
        "FileUtils.cp",
        "FileUtils.mv",
        "system",
        "exec",
        "spawn",
        "Open3.capture2",
        "Open3.capture3",
        "Net.HTTP.get",
        "Net.HTTP.post",
        "Net.HTTP.get_response",
        "URI.open",
        ".execute",
        ".query",
        ".exec",
        ".exec_params",
        ".save",
        ".save!",
        ".update!",
        ".create!",
        ".destroy",
    ];
    let hit = |list: &[&str]| {
        list.iter().any(|p| if p.starts_with('.') { name.ends_with(p) && name != &p[1..] } else { name == *p })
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
    matches!(
        name,
        "rand" | "srand" | "Time.now" | "Date.today" | "DateTime.now" | "Random.rand" | "Random.new" | "ENV.fetch"
    ) || name.starts_with("SecureRandom.")
        || name.starts_with("Process.clock_gettime")
        || name.ends_with(".shuffle")
        || name.ends_with(".sample")
}

/// What the value of an assignment says the name holds.
fn container_of(value: Node<'_>, src: &str) -> Option<Container> {
    match value.kind() {
        "array" => {
            let mut c = value.walk();
            let items: Vec<Node<'_>> = value.named_children(&mut c).collect();
            let tiny = !items.is_empty() && items.len() <= 8 && items.iter().all(|i| is_literal(*i));
            Some(if tiny { Container::Tiny } else { Container::List })
        }
        "string_array" | "symbol_array" => Some(Container::Tiny),
        "hash" => Some(Container::Dict),
        "string" => Some(Container::Str),
        "call" => {
            let method = value.child_by_field_name("method").map(|m| txt(m, src)).unwrap_or_default();
            let receiver = value.child_by_field_name("receiver").map(|r| path_of(r, src)).unwrap_or_default();
            match (receiver.as_str(), method) {
                ("Array", "new") => Some(Container::List),
                ("Hash", "new") => Some(Container::Dict),
                ("Set", "new") | (_, "to_set") => Some(Container::Set),
                ("String", "new") | (_, "to_s" | "join") => Some(Container::Str),
                (_, "to_h" | "group_by" | "tally" | "each_with_object") if method != "each_with_object" => {
                    Some(Container::Dict)
                }
                (r, m) if !r.is_empty() && LISTS.contains(&m) => Some(Container::List),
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
    fn collect<'t>(&mut self, node: Node<'t>, scope: &[String], member: bool, singleton: bool) {
        let mut cursor = node.walk();
        let children: Vec<Node<'t>> = node.named_children(&mut cursor).collect();
        for child in children {
            match child.kind() {
                "method" => self.function(child, scope, member, singleton),
                "singleton_method" => self.function(child, scope, member, true),
                "class" | "module" => {
                    let mut inner = scope.to_vec();
                    if let Some(name) = child.child_by_field_name("name") {
                        inner.extend(path_of(name, self.src).split('.').map(str::to_string));
                    }
                    self.collect(child, &inner, true, false);
                }
                "singleton_class" => self.collect(child, scope, member, true),
                "comment" | "heredoc_body" => {}
                _ => self.collect(child, scope, member, singleton),
            }
        }
    }

    fn params(&self, list: Option<Node<'_>>) -> Vec<Param> {
        let mut out = Vec::new();
        let Some(list) = list else { return out };
        let mut c = list.walk();
        for p in list.named_children(&mut c) {
            let name = match p.kind() {
                "identifier" => Some(p),
                _ => p.child_by_field_name("name"),
            };
            if let Some(name) = name.map(|n| txt(n, self.src).to_string()).filter(|n| !n.is_empty()) {
                out.push(Param { name, ..Param::default() });
            }
        }
        out
    }

    fn function<'t>(&mut self, node: Node<'t>, scope: &[String], member: bool, singleton: bool) {
        let src = self.src;
        let Some(name) = node.child_by_field_name("name") else { return };
        let simple = txt(name, src).to_string();
        let mut path = scope.to_vec();
        path.push(simple.clone());
        let qualified = path.join(".");
        let list = node.child_by_field_name("parameters");
        let params = self.params(list);
        let has_self = member && !singleton;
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
        let mut c = node.walk();
        for part in node.named_children(&mut c) {
            let skip = part.id() == name.id()
                || list.is_some_and(|l| l.id() == part.id())
                || node.child_by_field_name("object").is_some_and(|o| o.id() == part.id());
            if !skip {
                self.scan(part, &mut st);
            }
        }
        // The last expression is the answer of every Ruby method.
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
            self.function(inner, &path, false, false);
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

    /// Records a write to `place`: `@total`, `rows[i]`, `order.price`.
    fn written(&self, st: &mut State<'_>, place: Node<'_>) {
        let whole = one_line(txt(place, self.src), 80);
        let mut n = place;
        loop {
            match n.kind() {
                "instance_variable" | "class_variable" => {
                    if st.has_self || n.kind() == "class_variable" {
                        push_unique(&mut st.effects.writes_self, whole);
                    }
                    return;
                }
                "global_variable" => {
                    push_unique(&mut st.effects.writes_global, txt(n, self.src).to_string());
                    return;
                }
                "self" => {
                    if st.has_self {
                        push_unique(&mut st.effects.writes_self, whole);
                    }
                    return;
                }
                "identifier" => {
                    let root = txt(n, self.src);
                    // Assigning the parameter itself changes a local name; writing through it does not.
                    if st.params.iter().any(|p| p == root) && !st.scan.bound.contains_key(root) && whole != root {
                        push_unique(&mut st.effects.mutates_params, whole);
                    }
                    return;
                }
                "element_reference" => match n.child_by_field_name("object") {
                    Some(object) => n = object,
                    None => return,
                },
                "call" => match n.child_by_field_name("receiver") {
                    Some(receiver) => n = receiver,
                    None => return,
                },
                _ => return,
            }
        }
    }

    /// `while i < n` whose body adds to `i`: the counter and what it counts up to.
    fn counting<'t>(&self, node: Node<'t>) -> Option<(String, Node<'t>)> {
        let src = self.src;
        let condition = node.child_by_field_name("condition")?;
        if condition.kind() != "binary" {
            return None;
        }
        let operator = txt(condition.child_by_field_name("operator")?, src);
        let left = condition.child_by_field_name("left")?;
        let right = condition.child_by_field_name("right")?;
        let (counter, limit) = match operator {
            "<" | "<=" | "!=" if left.kind() == "identifier" => (left, right),
            ">" | ">=" if right.kind() == "identifier" => (right, left),
            _ => return None,
        };
        let name = txt(counter, src).to_string();
        fn steps(n: Node<'_>, src: &str, name: &str) -> bool {
            if n.kind() == "operator_assignment"
                && n.child_by_field_name("left").is_some_and(|l| txt(l, src) == name)
                && n.child_by_field_name("operator").is_some_and(|o| matches!(txt(o, src), "+=" | "-="))
            {
                return true;
            }
            let mut c = n.walk();
            n.named_children(&mut c).any(|child| steps(child, src, name))
        }
        steps(node.child_by_field_name("body")?, src, &name).then_some((name, limit))
    }

    fn scan<'t>(&self, node: Node<'t>, st: &mut State<'t>) {
        let src = self.src;
        match node.kind() {
            "method" | "singleton_method" => {
                st.nested.push(node);
                return;
            }
            "comment" | "heredoc_body" => return,
            "while" | "until" => {
                let counted = (node.kind() == "while").then(|| self.counting(node)).flatten();
                let (kind, it) = match &counted {
                    Some((_, limit)) => {
                        let mut it = Iterated { is_range: true, ..Iterated::default() };
                        identifiers(*limit, src, &mut it.roots);
                        // `j < i` under a loop that counts `i`: `i` is a size here, not an item, so
                        // the pair of loops still visits every pair.
                        it.roots.retain(|root| !st.stack.iter().any(|l| st.counters.get(l) == Some(root)));
                        it.small = int_literal(*limit, src).is_some_and(|v| v <= 16);
                        (LoopKind::For, it)
                    }
                    None => (LoopKind::While, Iterated::default()),
                };
                if let Some(condition) = node.child_by_field_name("condition") {
                    self.scan(condition, st);
                }
                let i = self.push_loop(st, node, kind, it, &[]);
                if let Some((counter, _)) = counted {
                    st.counters.insert(i, counter);
                }
                st.stack.push(i);
                if let Some(body) = node.child_by_field_name("body") {
                    self.scan(body, st);
                }
                st.stack.pop();
                return;
            }
            "for" => {
                let value = node.child_by_field_name("value").map(|v| v.named_child(0).unwrap_or(v));
                let it = match value {
                    Some(value) => {
                        self.scan(value, st);
                        iterated(value, src)
                    }
                    None => Iterated::default(),
                };
                let mut bound = Vec::new();
                if let Some(pattern) = node.child_by_field_name("pattern") {
                    identifiers(pattern, src, &mut bound);
                }
                let i = self.push_loop(st, node, LoopKind::For, it, &bound);
                st.stack.push(i);
                Self::bind(st, &bound);
                if let Some(body) = node.child_by_field_name("body") {
                    self.scan(body, st);
                }
                st.stack.pop();
                return;
            }
            "break" => {
                if let Some(l) = st.stack.last().and_then(|&i| st.scan.loops.get_mut(i)) {
                    l.exits_early = true;
                }
            }
            "return" => {
                for &i in &st.stack {
                    if let Some(l) = st.scan.loops.get_mut(i) {
                        l.exits_early = true;
                    }
                }
            }
            "assignment" => {
                if let (Some(left), Some(right)) = (node.child_by_field_name("left"), node.child_by_field_name("right"))
                {
                    if matches!(left.kind(), "identifier" | "instance_variable") {
                        let name = txt(left, src).to_string();
                        let kind = container_of(right, src);
                        st.scan.note_container(&name, kind);
                        if kind == Some(Container::Str) {
                            st.scan.string_vars.insert(name.clone(), line_of(node));
                        }
                        if right.kind() == "call"
                            && right.child_by_field_name("method").is_some_and(|m| txt(m, src) == "new")
                            && let Some(class) = right.child_by_field_name("receiver")
                        {
                            st.scan.instances.push((name.clone(), path_of(class, src)));
                        }
                    }
                    self.written(st, left);
                    let mut names = Vec::new();
                    if left.kind() == "identifier" {
                        names.push(txt(left, src).to_string());
                    } else if left.kind() == "left_assignment_list" {
                        let mut c = left.walk();
                        for target in left.named_children(&mut c) {
                            if target.kind() == "identifier" {
                                names.push(txt(target, src).to_string());
                            } else {
                                self.written(st, target);
                            }
                        }
                    }
                    Self::bind(st, &names);
                }
            }
            "operator_assignment" => {
                if let Some(left) = node.child_by_field_name("left") {
                    self.written(st, left);
                    let name = txt(left, src);
                    let adds = node.child_by_field_name("operator").is_some_and(|o| txt(o, src) == "+=");
                    // Text built piece by piece: every `+=` copies what is already there.
                    if adds && st.scan.string_vars.contains_key(name) && !st.stack.is_empty() {
                        st.scan.concats.push(ConcatFact {
                            line: line_of(node),
                            loops: st.stack.clone(),
                            name: name.to_string(),
                            source: one_line(txt(node, src), 120),
                        });
                    }
                    if left.kind() == "identifier" {
                        Self::bind(st, &[name.to_string()]);
                    }
                }
            }
            "instance_variable" if st.has_self => {
                push_unique(&mut st.effects.reads_self, txt(node, src).to_string());
            }
            // `rows << row` changes `rows`.
            "binary" => {
                if node.child_by_field_name("operator").is_some_and(|o| txt(o, src) == "<<")
                    && let Some(left) = node.child_by_field_name("left")
                {
                    self.mutated(st, left);
                }
            }
            "identifier" | "constant" => {
                st.scan.idents.insert(txt(node, src).to_string());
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

    /// A method that changes its receiver was called on `place`.
    fn mutated(&self, st: &mut State<'_>, place: Node<'_>) {
        let whole = one_line(txt(place, self.src), 80);
        let mut n = place;
        loop {
            match n.kind() {
                "instance_variable" => {
                    if st.has_self {
                        push_unique(&mut st.effects.writes_self, whole);
                    }
                    return;
                }
                "global_variable" => {
                    push_unique(&mut st.effects.writes_global, txt(n, self.src).to_string());
                    return;
                }
                "identifier" => {
                    let root = txt(n, self.src);
                    if st.params.iter().any(|p| p == root) && !st.scan.bound.contains_key(root) {
                        push_unique(&mut st.effects.mutates_params, whole);
                    }
                    return;
                }
                "element_reference" => match n.child_by_field_name("object") {
                    Some(object) => n = object,
                    None => return,
                },
                "call" => match n.child_by_field_name("receiver") {
                    Some(receiver) => n = receiver,
                    None => return,
                },
                _ => return,
            }
        }
    }

    fn call<'t>(&self, node: Node<'t>, st: &mut State<'t>) {
        let src = self.src;
        let receiver = node.child_by_field_name("receiver");
        let list = node.child_by_field_name("arguments");
        let block = node.child_by_field_name("block");
        let Some(method) = node.child_by_field_name("method").map(|m| txt(m, src).to_string()) else {
            // `handler.(x)`: nothing to name.
            let mut c = node.walk();
            for child in node.named_children(&mut c) {
                self.scan(child, st);
            }
            return;
        };
        let target = receiver.map(|r| path_of(r, src));
        let plain = target.as_deref().is_some_and(plain_path);
        let written = match &target {
            Some(t) if plain => format!("{t}.{method}"),
            Some(_) => format!(".{method}"),
            None => method.clone(),
        };
        let root = match &target {
            Some(t) if plain => t.split('.').next().map(str::to_string),
            Some(_) => None,
            None => Some(method.clone()),
        };
        let mut args: Vec<Arg> = Vec::new();
        if let Some(list) = list {
            let mut c = list.walk();
            for a in list.named_children(&mut c) {
                let mut roots = Vec::new();
                identifiers(a, src, &mut roots);
                args.push(Arg {
                    text: one_line(txt(a, src), 80),
                    literal: is_literal(a),
                    is_str: a.kind() == "string",
                    int: int_literal(a, src),
                    roots,
                    func: matches!(a.kind(), "lambda" | "block_argument"),
                });
            }
        }
        let io = io_of(&written);
        if io.is_some() {
            push_unique(&mut st.effects.io, written.clone());
        }
        if nondeterministic(&written) {
            push_unique(&mut st.effects.nondeterministic, written.clone());
        }
        if let Some(receiver) = receiver
            && (MUTATING.contains(&method.as_str()) || method.ends_with('!') || method == "[]=")
        {
            self.mutated(st, receiver);
        }
        // `list.include?(x)` in a loop walks the list every time.
        if matches!(method.as_str(), "include?" | "member?" | "index" | "find_index" | "rindex")
            && block.is_none()
            && !args.is_empty()
            && !st.stack.is_empty()
            && let Some(collection) = target.clone().filter(|_| plain)
        {
            let first = collection.split('.').next().unwrap_or_default().to_string();
            let known = st.scan.containers.get(&first).copied();
            if known == Some(Container::List) && !st.scan.mixed.contains(&first) && collection == first {
                st.scan.searches.push(SearchFact {
                    line: line_of(node),
                    loops: st.stack.clone(),
                    collection,
                    collection_root: first,
                    needle_is_str: args.last().is_some_and(|a| a.is_str),
                    source: one_line(txt(node, src), 120),
                });
            }
        }
        // The rules spell a sort `x.sort`.
        let sorts = SORTS.contains(&method.as_str()) && receiver.is_some();
        let for_rules =
            if sorts { format!("{}.sort", root.as_deref().filter(|_| plain).unwrap_or("it")) } else { written.clone() };
        st.scan.calls.push(CallFact {
            canon: for_rules.clone(),
            callee: for_rules,
            line: line_of(node),
            loops: st.stack.clone(),
            awaited: false,
            args,
            root: if sorts { root.clone().filter(|_| plain).or(Some("it".to_string())) } else { root },
            recv_literal: false,
            io,
            is_new: method == "new",
            source: one_line(txt(node, src), 120),
            once: false,
        });
        st.written.push(written);
        st.scan.idents.insert(method.clone());

        if let Some(receiver) = receiver {
            self.scan(receiver, st);
        }
        if let Some(list) = list {
            self.scan(list, st);
        }
        let Some(block) = block else { return };
        let mut bound = Vec::new();
        if let Some(parameters) = block.child_by_field_name("parameters") {
            identifiers(parameters, src, &mut bound);
        }
        let body = block.child_by_field_name("body");
        let name = method.as_str();
        let looped = if receiver.is_none() && name == "loop" {
            Some((LoopKind::While, Iterated::default()))
        } else if let Some(receiver) = receiver.filter(|_| COUNTS.contains(&name)) {
            // `n.times`, `1.upto(n)`: what is counted to is the receiver or the first argument.
            let limit = if name == "times" { Some(receiver) } else { list.and_then(|l| l.named_child(0)) };
            let mut it = Iterated { is_range: true, ..Iterated::default() };
            if let Some(limit) = limit {
                identifiers(limit, src, &mut it.roots);
                it.roots.retain(|root| !st.stack.iter().any(|l| st.counters.get(l) == Some(root)));
                it.small = int_literal(limit, src).is_some_and(|v| v <= 16);
            }
            Some((LoopKind::For, it))
        } else if let Some(receiver) = receiver.filter(|_| PER_ITEM.contains(&name)) {
            let kind =
                if name.starts_with("each") || name == "reverse_each" { LoopKind::For } else { LoopKind::Callback };
            Some((kind, iterated(receiver, src)))
        } else {
            None
        };
        match looped {
            Some((kind, it)) => {
                let counts = kind == LoopKind::For && it.is_range && it.over.is_none();
                let i = self.push_loop(st, node, kind, it, &bound);
                // The block's first name counts in `n.times { |i| ... }`.
                if counts && let Some(counter) = bound.first() {
                    st.counters.insert(i, counter.clone());
                }
                st.stack.push(i);
                Self::bind(st, &bound);
                if let Some(body) = body {
                    self.scan(body, st);
                }
                st.stack.pop();
            }
            None => {
                Self::bind(st, &bound);
                if let Some(body) = body {
                    self.scan(body, st);
                }
            }
        }
    }
}

fn imports(root: Node<'_>, src: &str) -> Vec<Import> {
    let mut out = Vec::new();
    let mut c = root.walk();
    for n in root.named_children(&mut c) {
        if n.kind() != "call" || n.child_by_field_name("receiver").is_some() {
            continue;
        }
        let method = n.child_by_field_name("method").map(|m| txt(m, src)).unwrap_or_default();
        if !matches!(method, "require" | "require_relative" | "load") {
            continue;
        }
        let Some(arg) = n.child_by_field_name("arguments").and_then(|a| a.named_child(0)) else { continue };
        if arg.kind() == "string" {
            let module = txt(arg, src).trim_matches(['"', '\'']).to_string();
            out.push(Import { module, names: Vec::new(), line: line_of(n), top_level: true, ..Import::default() });
        }
    }
    out
}

/// The symbols and imports of one parsed file, and where each method sits in the text.
pub(crate) fn extract(root: Node<'_>, src: &str) -> (Vec<Symbol>, Vec<Import>, Vec<FnSpan>) {
    let mut w = Walker { src, symbols: Vec::new(), spans: Vec::new() };
    w.collect(root, &[], false, false);
    let mut imports = imports(root, src);
    imports.push(Facts::default().into_import());
    // A method can be defined twice (reopened classes): ids must stay unique, so the first one wins.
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

    const SOURCE: &str = r#"require 'set'
require_relative 'orders'

module Store
  class Shop
    def initialize(orders)
      @orders = orders
      @calls = 0
    end

    def duplicates(minimum)
      report = { count: 0 }
      i = 0
      while i < @orders.length
        j = 0
        while j < i
          report[:count] += 1 if @orders[j].id == @orders[i].id
          j += 1
        end
        i += 1
      end
      report
    end

    def pairs(others)
      found = []
      @orders.each do |order|
        others.each { |other| found << [order, other] if order.id == other.id }
      end
      found
    end

    def known(ids, wanted)
      seen = ids.map { |id| id * 2 }
      wanted.select { |w| seen.include?(w) }
    end

    def fine(wanted)
      seen = Set.new(@orders.map(&:id))
      text = ''
      wanted.each do |w|
        next unless seen.include?(w)
        text += w.to_s
        @calls += 1
      end
      3.times { |n| puts n }
      text
    end

    def self.load(path)
      new(File.read(path).lines)
    end

    def until_done(queue)
      until queue.empty?
        queue.shift.each { |x| queue << x }
      end
    end
  end
end

def helper(rows)
  rows.sort_by { |r| r.size }
end
"#;

    fn symbols() -> Vec<fa_core::graph::Symbol> {
        crate::index_file("lib/shop.rb", SOURCE, Language::Ruby).symbols
    }

    fn smells(name: &str) -> Vec<(SmellKind, u32)> {
        let all = symbols();
        let s = all.iter().find(|s| s.name == name).unwrap_or_else(|| panic!("{name} in {all:#?}"));
        s.smells.iter().map(|s| (s.kind, s.line)).collect()
    }

    #[test]
    fn ruby_methods_loops_and_patterns() {
        let all = symbols();
        let names: Vec<(&str, SymbolKind)> = all.iter().map(|s| (s.name.as_str(), s.kind)).collect();
        assert_eq!(
            names,
            [
                ("Store.Shop.initialize", SymbolKind::Method),
                ("Store.Shop.duplicates", SymbolKind::Method),
                ("Store.Shop.pairs", SymbolKind::Method),
                ("Store.Shop.known", SymbolKind::Method),
                ("Store.Shop.fine", SymbolKind::Method),
                ("Store.Shop.load", SymbolKind::StaticMethod),
                ("Store.Shop.until_done", SymbolKind::Method),
                ("helper", SymbolKind::Function),
            ]
        );
        // A counting `while` inside another: every pair is visited.
        assert_eq!(smells("Store.Shop.duplicates"), [(SmellKind::NestedLoop, 16)]);
        // Blocks are loops too.
        assert_eq!(smells("Store.Shop.pairs"), [(SmellKind::NestedLoop, 28)]);
        // A list searched once per item.
        assert!(smells("Store.Shop.known").iter().any(|(k, l)| *k == SmellKind::LinearSearchInLoop && *l == 35));
        // A set answers at once, a short count is no loop to worry about.
        let fine = smells("Store.Shop.fine");
        assert!(
            !fine.iter().any(|(k, _)| matches!(k, SmellKind::NestedLoop | SmellKind::LinearSearchInLoop)),
            "{fine:?}"
        );
        assert!(fine.iter().any(|(k, l)| *k == SmellKind::StringConcatInLoop && *l == 43), "{fine:?}");
        // A loop on a condition says nothing about sizes.
        assert_eq!(smells("Store.Shop.until_done"), []);

        let by = |name: &str| all.iter().find(|s| s.name == name).unwrap();
        assert_eq!(by("Store.Shop.fine").effects.writes_self, ["@calls"]);
        assert!(by("Store.Shop.fine").effects.io.contains(&"puts".to_string()));
        assert!(by("Store.Shop.load").effects.io.contains(&"File.read".to_string()));
        assert_eq!(by("Store.Shop.until_done").effects.mutates_params, ["queue"]);
        assert_eq!(by("Store.Shop.duplicates").params.len(), 1);
        assert_eq!(by("Store.Shop.duplicates").loops.len(), 2);
        assert!(by("helper").calls.iter().any(|c| c.callee == "rows.sort_by"));

        let index = crate::index_file("lib/shop.rb", SOURCE, Language::Ruby);
        let modules: Vec<&str> = index.imports.iter().map(|i| i.module.as_str()).filter(|m| !m.is_empty()).collect();
        assert!(modules.contains(&"set") && modules.contains(&"orders"), "{modules:?}");
    }
}
