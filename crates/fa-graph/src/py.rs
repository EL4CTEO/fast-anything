//! Python: symbols, imports, calls, loops, effects and smells from a tree-sitter parse.

use crate::facts::{Facts, ScopeFacts, callee_root, keep_called};
use crate::heavy::{FastMap, FastSet, field_child, for_each_child, for_each_named_child};
use crate::model::{Arg, AwaitFact, CallFact, ConcatFact, Container, FnSpan, LoopFact, LoopKind, Scan, SearchFact};
use crate::smells::{SymCtx, evaluate};
use crate::tables::{Aliases, classify_py, py_has_db_module, py_state_name};
use crate::text::{body_hash, end_line_of, is_upper_case, line_of, one_line, push_unique, txt, u32_of};
use fa_core::graph::{CallSite, Effects, Import, LoopInfo, Param, Smell, SmellKind, Symbol, SymbolKind};
use std::collections::{HashMap, HashSet};
use std::num::NonZeroU16;
use tree_sitter::{LanguageRef, Node, TreeCursor};

#[derive(Clone, Copy)]
struct PyFields {
    name: Option<NonZeroU16>,
    value: Option<NonZeroU16>,
    object: Option<NonZeroU16>,
    attribute: Option<NonZeroU16>,
    function: Option<NonZeroU16>,
    arguments: Option<NonZeroU16>,
    left: Option<NonZeroU16>,
    right: Option<NonZeroU16>,
    operator: Option<NonZeroU16>,
    body: Option<NonZeroU16>,
    parameters: Option<NonZeroU16>,
    return_type: Option<NonZeroU16>,
    kind_type: Option<NonZeroU16>,
    alias: Option<NonZeroU16>,
    condition: Option<NonZeroU16>,
    alternative: Option<NonZeroU16>,
    definition: Option<NonZeroU16>,
    superclasses: Option<NonZeroU16>,
    module_name: Option<NonZeroU16>,
    expression: Option<NonZeroU16>,
}

impl PyFields {
    fn new(lang: LanguageRef<'_>) -> Self {
        let f = |s: &str| lang.field_id_for_name(s);
        Self {
            name: f("name"),
            value: f("value"),
            object: f("object"),
            attribute: f("attribute"),
            function: f("function"),
            arguments: f("arguments"),
            left: f("left"),
            right: f("right"),
            operator: f("operator"),
            body: f("body"),
            parameters: f("parameters"),
            return_type: f("return_type"),
            kind_type: f("type"),
            alias: f("alias"),
            condition: f("condition"),
            alternative: f("alternative"),
            definition: f("definition"),
            superclasses: f("superclasses"),
            module_name: f("module_name"),
            expression: f("expression"),
        }
    }
}

fn is_mutating(name: &str) -> bool {
    matches!(
        name,
        "append"
            | "extend"
            | "insert"
            | "pop"
            | "remove"
            | "clear"
            | "sort"
            | "reverse"
            | "update"
            | "add"
            | "discard"
            | "setdefault"
            | "popitem"
            | "difference_update"
            | "intersection_update"
            | "symmetric_difference_update"
            | "appendleft"
            | "extendleft"
            | "popleft"
            | "rotate"
    )
}

fn is_file_opener(canon: &str) -> bool {
    matches!(
        canon,
        "open" | "io.open" | "codecs.open" | "gzip.open" | "bz2.open" | "lzma.open" | "tarfile.open" | "socket.socket"
    )
}

fn is_public(name: &str) -> bool {
    !name.starts_with('_') || (name.starts_with("__") && name.ends_with("__") && name.len() > 4)
}

/// Names in the module scope that are values (not imports, functions or classes).
#[derive(Debug, Default)]
struct ModuleInfo {
    vars: FastSet<String>,
    containers: HashMap<String, Container>,
    all: Option<Vec<String>>,
    mutated: FastSet<String>,
    /// Module names that stand for a dotted function: `_loads = json.loads`.
    paths: FastMap<String, String>,
    /// Names that hold a lock anywhere in the file: `lock`, `self.guard`.
    locks: FastSet<String>,
}

#[derive(Clone)]
struct Scope {
    prefix: String,
    in_class: bool,
    public: bool,
    top: bool,
    self_name: Option<String>,
}

/// The symbols and imports of one parsed Python file, and where each function sits in the text.
pub(crate) fn extract(root: Node<'_>, src: &str) -> (Vec<Symbol>, Vec<Import>, Vec<FnSpan>) {
    let f = PyFields::new(root.language());
    let mut imports = if src.contains("import") { collect_imports(root, src, &f) } else { Vec::new() };
    let aliases = Aliases::from_imports(&imports, false);
    let mut import_locals = FastSet::default();
    for imp in &imports {
        if imp.names.is_empty() {
            if let Some(first) = imp.module.split('.').next()
                && !first.is_empty()
            {
                import_locals.insert(first.to_string());
            }
        } else {
            for entry in &imp.names {
                if entry == "*" {
                    continue;
                }
                let (orig, alias) = crate::tables::split_alias(entry);
                import_locals.insert(alias.unwrap_or(orig).to_string());
            }
        }
    }
    let module = scan_module(root, src, &f);
    let mut w = Walker {
        src,
        f,
        aliases: &aliases,
        import_locals: &import_locals,
        module: &module,
        db_module: py_has_db_module(&aliases),
        symbols: Vec::new(),
        written_globals: FastSet::default(),
        facts: Facts::default(),
        spans: Vec::new(),
    };
    let top = Scope { prefix: String::new(), in_class: false, public: true, top: true, self_name: None };
    let mut walk = root.walk();
    w.collect(root, &top, &mut walk);
    let spans = w.spans;
    let mut symbols = w.symbols;
    let written = w.written_globals;
    let mut facts = w.facts;
    for s in &mut symbols {
        s.effects.reads_global.retain(|g| !(is_upper_case(g) && !module.mutated.contains(g) && !written.contains(g)));
    }
    crate::heavy::mark_python_imports(root, src, &mut imports, &mut symbols, module.all.as_deref().unwrap_or_default());
    let mut roots: HashSet<String> = HashSet::new();
    for s in &symbols {
        for c in &s.calls {
            let r = callee_root(&c.callee);
            if !roots.contains(r) {
                roots.insert(r.to_string());
            }
        }
    }
    keep_called(&mut facts, &roots);
    imports.push(facts.into_import());
    (symbols, imports, spans)
}

// ----------------------------------------------------------------------------------------------
// imports

fn dotted(n: Node<'_>, src: &str) -> String {
    txt(n, src).chars().filter(|c| !c.is_whitespace()).collect()
}

fn collect_imports(root: Node<'_>, src: &str, f: &PyFields) -> Vec<Import> {
    let mut out = Vec::new();
    fn go<'t>(n: Node<'t>, src: &str, f: &PyFields, in_fn: bool, out: &mut Vec<Import>, walk: &mut TreeCursor<'t>) {
        match n.kind() {
            "import_statement" => {
                let mut c = n.walk();
                for child in n.children_by_field_name("name", &mut c) {
                    let (module, names) = match child.kind() {
                        "aliased_import" => {
                            let m = field_child(child, f.name).map(|x| dotted(x, src)).unwrap_or_default();
                            let a = field_child(child, f.alias).map(|x| txt(x, src).to_string()).unwrap_or_default();
                            (m, vec![format!("* as {a}")])
                        }
                        _ => (dotted(child, src), Vec::new()),
                    };
                    out.push(Import { module, names, line: line_of(n), top_level: !in_fn, ..Import::default() });
                }
            }
            "import_from_statement" => {
                let module_node = field_child(n, f.module_name);
                let module = module_node.map(|m| dotted(m, src)).unwrap_or_default();
                let mut names = Vec::new();
                for i in 0..n.child_count() {
                    let Some(child) = n.child(i) else { continue };
                    let is_module = module_node.is_some_and(|m| m.id() == child.id());
                    match child.kind() {
                        "wildcard_import" => names.push("*".to_string()),
                        "aliased_import" if !is_module => {
                            let o = field_child(child, f.name).map(|x| dotted(x, src)).unwrap_or_default();
                            let a = field_child(child, f.alias).map(|x| txt(x, src).to_string()).unwrap_or_default();
                            names.push(format!("{o} as {a}"));
                        }
                        "dotted_name" if !is_module => names.push(dotted(child, src)),
                        _ => {}
                    }
                }
                out.push(Import { module, names, line: line_of(n), top_level: !in_fn, ..Import::default() });
            }
            "future_import_statement" => {
                out.push(Import {
                    module: "__future__".into(),
                    names: Vec::new(),
                    line: line_of(n),
                    top_level: !in_fn,
                    ..Import::default()
                });
            }
            "string" | "comment" => {}
            _ => {
                let inner = in_fn || n.kind() == "function_definition";
                for_each_child(walk, true, |child, walk| {
                    if child.named_child_count() > 0 || child.kind().ends_with("statement") {
                        go(child, src, f, inner, out, walk);
                    }
                });
            }
        }
    }
    let mut walk = root.walk();
    go(root, src, f, false, &mut out, &mut walk);
    out
}

// ----------------------------------------------------------------------------------------------
// module scope

fn container_from(n: Node<'_>, src: &str, f: &PyFields) -> Option<Container> {
    match n.kind() {
        "set" | "set_comprehension" => Some(Container::Set),
        "dictionary" | "dictionary_comprehension" => Some(Container::Dict),
        "list" => Some(if is_tiny_literal_list(n) { Container::Tiny } else { Container::List }),
        "list_comprehension" => Some(Container::List),
        "string" | "concatenated_string" => Some(Container::Str),
        "binary_operator" => is_derived_string(n, src, f).then_some(Container::Str),
        "call" => {
            let fn_node = field_child(n, f.function)?;
            let name = txt(fn_node, src).rsplit('.').next().unwrap_or("");
            match name {
                "set" | "frozenset" => Some(Container::Set),
                "dict" | "defaultdict" | "Counter" | "OrderedDict" | "ChainMap" => Some(Container::Dict),
                "deque" => Some(Container::Deque),
                "list" | "sorted" | "split" | "splitlines" | "rsplit" => Some(Container::List),
                "str" => Some(Container::Str),
                _ => (is_string_expr(n, src, f) || is_derived_string(n, src, f)).then_some(Container::Str),
            }
        }
        _ => None,
    }
}

/// A list written out as one to seven literals (`["a", "b"]`): too small for a search to matter.
/// `[]` is not one: an empty list is there to grow.
fn is_tiny_literal_list(n: Node<'_>) -> bool {
    let mut count = 0usize;
    for i in 0..n.named_child_count() {
        let Some(x) = n.named_child(u32_of(i)) else { continue };
        if x.kind() == "comment" {
            continue;
        }
        count += 1;
        if count >= 8 {
            return false;
        }
        let ok = matches!(x.kind(), "string" | "concatenated_string" | "integer" | "float" | "true" | "false" | "none")
            || (x.kind() == "unary_operator"
                && x.named_child(0).is_some_and(|y| matches!(y.kind(), "integer" | "float")));
        if !ok {
            return false;
        }
    }
    (1..8).contains(&count)
}

fn container_from_annotation(t: &str) -> Option<Container> {
    let low = t.to_ascii_lowercase();
    let head = low.split('[').next().unwrap_or("").rsplit('.').next().unwrap_or("");
    match head {
        "set" | "frozenset" | "abstractset" | "mutableset" => Some(Container::Set),
        "dict" | "mapping" | "mutablemapping" | "defaultdict" | "counter" | "ordereddict" => Some(Container::Dict),
        "deque" => Some(Container::Deque),
        "str" => Some(Container::Str),
        _ => None,
    }
}

fn target_names(n: Node<'_>, src: &str, out: &mut Vec<String>) {
    match n.kind() {
        "identifier" => out.push(txt(n, src).to_string()),
        "tuple"
        | "list"
        | "pattern_list"
        | "tuple_pattern"
        | "list_pattern"
        | "parenthesized_expression"
        | "list_splat_pattern"
        | "as_pattern_target"
        | "expression_list" => {
            for i in 0..n.named_child_count() {
                if let Some(ch) = n.named_child(u32_of(i)) {
                    target_names(ch, src, out);
                }
            }
        }
        _ => {}
    }
}

fn string_items(n: Node<'_>, src: &str, out: &mut Vec<String>) {
    for i in 0..n.named_child_count() {
        let Some(ch) = n.named_child(u32_of(i)) else { continue };
        if ch.kind() == "string" {
            let mut text = String::new();
            for j in 0..ch.child_count() {
                if let Some(x) = ch.child(j)
                    && x.kind() == "string_content"
                {
                    text.push_str(txt(x, src));
                }
            }
            out.push(text);
        }
    }
}

/// Root identifier of `a.b[c].d` style chains.
fn chain_root<'t>(mut n: Node<'t>, f: &PyFields) -> Option<Node<'t>> {
    loop {
        match n.kind() {
            "identifier" => return Some(n),
            "attribute" => n = field_child(n, f.object)?,
            "subscript" => n = field_child(n, f.value)?,
            "call" => n = field_child(n, f.function)?,
            "parenthesized_expression" => n = n.named_child(0)?,
            _ => return None,
        }
    }
}

fn find_with_aliases(n: Node<'_>, src: &str, f: &PyFields, out: &mut Vec<String>) {
    for i in 0..n.named_child_count() {
        let Some(ch) = n.named_child(u32_of(i)) else { continue };
        match ch.kind() {
            "with_clause" | "with_item" => find_with_aliases(ch, src, f, out),
            "as_pattern" => {
                if let Some(a) = field_child(ch, f.alias) {
                    target_names(a, src, out);
                }
            }
            _ => {}
        }
    }
}

/// Mutating method calls on a module-level name, found anywhere in an expression.
fn module_calls<'t>(n: Node<'t>, src: &str, f: &PyFields, m: &mut ModuleInfo, walk: &mut TreeCursor<'t>) {
    if matches!(n.kind(), "lambda" | "function_definition" | "class_definition") {
        return;
    }
    if n.kind() == "call"
        && let Some(fn_node) = field_child(n, f.function).filter(|fn_node| fn_node.kind() == "attribute")
    {
        let attr = field_child(fn_node, f.attribute).map(|a| txt(a, src)).unwrap_or("");
        if is_mutating(attr)
            && let Some(r) = field_child(fn_node, f.object).and_then(|o| chain_root(o, f))
        {
            m.mutated.insert(txt(r, src).to_string());
        }
    }
    for_each_child(walk, true, |ch, walk| {
        module_calls(ch, src, f, m, walk);
    });
}

fn module_stmt<'t>(n: Node<'t>, src: &str, f: &PyFields, m: &mut ModuleInfo, walk: &mut TreeCursor<'t>) {
    match n.kind() {
        "function_definition"
        | "class_definition"
        | "decorated_definition"
        | "import_statement"
        | "import_from_statement"
        | "future_import_statement" => {}
        "assignment" => {
            let left = field_child(n, f.left);
            let right = field_child(n, f.right);
            if let Some(l) = left {
                let mut names = Vec::new();
                target_names(l, src, &mut names);
                if l.kind() == "identifier"
                    && let Some(r) = right.filter(|r| r.kind() == "attribute" && is_plain_path(*r))
                {
                    m.paths.insert(txt(l, src).to_string(), txt(r, src).to_string());
                }
                for name in &names {
                    m.vars.insert(name.clone());
                    if let Some(c) = right.and_then(|r| container_from(r, src, f)) {
                        m.containers.insert(name.clone(), c);
                    }
                    if let Some(c) = field_child(n, f.kind_type).and_then(|t| container_from_annotation(txt(t, src))) {
                        m.containers.insert(name.clone(), c);
                    }
                }
                if names.len() == 1
                    && names[0] == "__all__"
                    && let Some(r) = right
                {
                    let mut list = Vec::new();
                    string_items(r, src, &mut list);
                    m.all = Some(list);
                }
                if matches!(l.kind(), "subscript" | "attribute")
                    && let Some(r) = chain_root(l, f)
                {
                    m.mutated.insert(txt(r, src).to_string());
                }
            }
            if let Some(r) = right {
                if r.kind() == "assignment" {
                    let mut rw = r.walk();
                    module_stmt(r, src, f, m, &mut rw);
                }
                module_calls(r, src, f, m, walk);
            }
        }
        "augmented_assignment" => {
            if let Some(l) = field_child(n, f.left) {
                if l.kind() == "identifier" {
                    let name = txt(l, src).to_string();
                    if name == "__all__"
                        && let Some(r) = field_child(n, f.right)
                    {
                        let mut list = Vec::new();
                        string_items(r, src, &mut list);
                        m.all.get_or_insert_with(Vec::new).extend(list);
                    }
                    m.mutated.insert(name.clone());
                    m.vars.insert(name);
                } else if let Some(r) = chain_root(l, f) {
                    m.mutated.insert(txt(r, src).to_string());
                }
            }
        }
        "expression_statement" => {
            for_each_child(walk, true, |ch, walk| {
                if matches!(ch.kind(), "assignment" | "augmented_assignment") {
                    module_stmt(ch, src, f, m, walk);
                } else {
                    module_calls(ch, src, f, m, walk);
                }
            });
        }
        "for_statement" => {
            if let Some(l) = field_child(n, f.left) {
                let mut names = Vec::new();
                target_names(l, src, &mut names);
                m.vars.extend(names);
            }
            for_each_child(walk, true, |ch, walk| {
                module_stmt(ch, src, f, m, walk);
            });
        }
        "with_statement" => {
            let mut names = Vec::new();
            find_with_aliases(n, src, f, &mut names);
            m.vars.extend(names);
            for_each_child(walk, true, |ch, walk| {
                module_stmt(ch, src, f, m, walk);
            });
        }
        _ => {
            for_each_child(walk, true, |ch, walk| {
                module_stmt(ch, src, f, m, walk);
            });
        }
    }
}

fn scan_module(root: Node<'_>, src: &str, f: &PyFields) -> ModuleInfo {
    let mut m = ModuleInfo::default();
    let mut walk = root.walk();
    for_each_child(&mut walk, true, |ch, walk| {
        module_stmt(ch, src, f, &mut m, walk);
    });
    if src.contains("Lock") || src.contains("Semaphore") || src.contains("Condition") {
        lock_names(root, src, f, &mut m.locks, &mut walk);
    }
    m
}

/// Every name the file fills with a lock from `threading` or `multiprocessing`.
fn lock_names<'t>(n: Node<'t>, src: &str, f: &PyFields, out: &mut FastSet<String>, walk: &mut TreeCursor<'t>) {
    if matches!(n.kind(), "string_content" | "comment" | "integer" | "float" | "identifier") {
        return;
    }
    if n.kind() == "assignment"
        && let (Some(left), Some(right)) = (field_child(n, f.left), field_child(n, f.right))
        && right.kind() == "call"
        && is_plain_path(left)
        && let Some(fn_node) = field_child(right, f.function)
        && matches!(
            txt(fn_node, src).rsplit('.').next(),
            Some("Lock" | "RLock" | "Semaphore" | "BoundedSemaphore" | "Condition")
        )
    {
        out.insert(txt(left, src).to_string());
    }
    for_each_child(walk, true, |ch, walk| {
        lock_names(ch, src, f, out, walk);
    });
}

/// A name that says it is a lock, for one handed in from elsewhere. Only measured time on its line makes a finding.
fn says_lock(name: &str) -> bool {
    let last = name.rsplit('.').next().unwrap_or(name);
    let lower = last.to_ascii_lowercase();
    lower == "lock" || lower.ends_with("_lock") || last.ends_with("Lock") || lower.contains("mutex")
}

// ----------------------------------------------------------------------------------------------
// symbols

struct Walker<'a> {
    src: &'a str,
    f: PyFields,
    aliases: &'a Aliases,
    import_locals: &'a FastSet<String>,
    module: &'a ModuleInfo,
    db_module: bool,
    symbols: Vec<Symbol>,
    written_globals: FastSet<String>,
    facts: Facts,
    spans: Vec<FnSpan>,
}

fn decorator_texts(decorated: Option<Node<'_>>, src: &str) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(d) = decorated {
        for i in 0..d.child_count() {
            if let Some(ch) = d.child(i)
                && ch.kind() == "decorator"
            {
                out.push(one_line(txt(ch, src).trim_start_matches('@'), 120));
            }
        }
    }
    out
}

/// The base classes written in `class X(A, pkg.B, Generic[T], metaclass=M)`: plain dotted names only.
fn class_bases(def: Node<'_>, src: &str, f: &PyFields) -> Vec<String> {
    let Some(list) = field_child(def, f.superclasses) else { return Vec::new() };
    let mut out = Vec::new();
    for i in 0..list.named_child_count() {
        let Some(ch) = list.named_child(u32_of(i)) else { continue };
        let node = if ch.kind() == "subscript" { field_child(ch, f.value).unwrap_or(ch) } else { ch };
        if is_plain_path(node) {
            out.push(callee_text(node, src, f));
        }
    }
    out
}

/// Every name the parameter list binds, whatever its shape (annotations and defaults are not names).
fn all_param_names(params: Option<Node<'_>>, src: &str, f: &PyFields) -> Vec<String> {
    let Some(p) = params else { return Vec::new() };
    let mut out = Vec::new();
    for i in 0..p.named_child_count() {
        let Some(ch) = p.named_child(u32_of(i)) else { continue };
        let name = match ch.kind() {
            "identifier" => Some(ch),
            "typed_parameter" => {
                let inner =
                    (0..ch.named_child_count()).find_map(|j| ch.named_child(u32_of(j)).filter(|x| x.kind() != "type"));
                inner.map(|n| if n.kind() == "identifier" { n } else { n.named_child(0).unwrap_or(n) })
            }
            "default_parameter" | "typed_default_parameter" => field_child(ch, f.name),
            "list_splat_pattern" | "dictionary_splat_pattern" => ch.named_child(0),
            _ => None,
        };
        if let Some(n) = name.filter(|n| n.kind() == "identifier") {
            out.push(txt(n, src).to_string());
        }
    }
    out
}

fn parse_params(params: Option<Node<'_>>, src: &str, f: &PyFields, skip_first: bool) -> Vec<Param> {
    let Some(p) = params else { return Vec::new() };
    let mut out = Vec::new();
    let mut keyword_only = false;
    let mut first = true;
    for idx in 0..p.named_child_count() {
        let Some(ch) = p.named_child(u32_of(idx)) else { continue };
        let mut param = Param::default();
        match ch.kind() {
            "identifier" => param.name = txt(ch, src).to_string(),
            "typed_parameter" => {
                let inner =
                    (0..ch.named_child_count()).find_map(|j| ch.named_child(u32_of(j)).filter(|x| x.kind() != "type"));
                match inner {
                    Some(i) if i.kind() == "list_splat_pattern" => {
                        param.name = i.named_child(0).map(|x| txt(x, src).to_string()).unwrap_or_default();
                        param.variadic = true;
                    }
                    Some(i) if i.kind() == "dictionary_splat_pattern" => {
                        param.name = i.named_child(0).map(|x| txt(x, src).to_string()).unwrap_or_default();
                        param.keyword_variadic = true;
                    }
                    Some(i) => param.name = txt(i, src).to_string(),
                    None => {}
                }
                param.type_hint = field_child(ch, f.kind_type).map(|t| one_line(txt(t, src), 120));
            }
            "default_parameter" | "typed_default_parameter" => {
                param.name = field_child(ch, f.name).map(|x| txt(x, src).to_string()).unwrap_or_default();
                param.type_hint = field_child(ch, f.kind_type).map(|t| one_line(txt(t, src), 120));
                param.default = field_child(ch, f.value).map(|v| one_line(txt(v, src), 120));
            }
            "list_splat_pattern" => {
                param.name = ch.named_child(0).map(|x| txt(x, src).to_string()).unwrap_or_default();
                param.variadic = true;
            }
            "dictionary_splat_pattern" => {
                param.name = ch.named_child(0).map(|x| txt(x, src).to_string()).unwrap_or_default();
                param.keyword_variadic = true;
            }
            "keyword_separator" => {
                keyword_only = true;
                continue;
            }
            _ => continue,
        }
        if param.variadic {
            keyword_only = true;
        } else if !param.keyword_variadic {
            param.keyword_only = keyword_only;
        }
        if first && skip_first {
            first = false;
            continue;
        }
        first = false;
        if !param.name.is_empty() {
            out.push(param);
        }
    }
    out
}

/// The name of the first parameter, whatever its shape.
fn first_param_name(params: Option<Node<'_>>, src: &str, f: &PyFields) -> Option<String> {
    let first = params?.named_child(0)?;
    match first.kind() {
        "identifier" => Some(txt(first, src).to_string()),
        "typed_parameter" | "default_parameter" | "typed_default_parameter" => {
            let n = field_child(first, f.name).or_else(|| first.named_child(0))?;
            (n.kind() == "identifier").then(|| txt(n, src).to_string())
        }
        _ => None,
    }
}

impl Walker<'_> {
    fn collect<'t>(&mut self, _n: Node<'t>, scope: &Scope, walk: &mut TreeCursor<'t>) {
        let f = self.f;
        for_each_child(walk, false, |child, walk| match child.kind() {
            "decorated_definition" => {
                if let Some(def) = field_child(child, f.definition) {
                    self.definition(def, Some(child), scope);
                }
            }
            "function_definition" | "class_definition" => self.definition(child, None, scope),
            _ if child.named_child_count() > 0 && !matches!(child.kind(), "string" | "comment") => {
                self.collect(child, scope, walk);
            }
            _ => {}
        });
    }

    fn class(&mut self, def: Node<'_>, decorators: Vec<String>, simple: &str, qualified: &str, scope: &Scope) {
        let public = scope.public && is_public(simple);
        let exported = if scope.top {
            public && self.module.all.as_ref().is_none_or(|a| a.iter().any(|x| x == simple))
        } else {
            public && scope.in_class
        };
        self.symbols.push(Symbol {
            name: qualified.to_string(),
            kind: SymbolKind::Class,
            line: line_of(def),
            end_line: end_line_of(def),
            exported,
            decorators,
            body_hash: body_hash(txt(def, self.src)),
            ..Symbol::default()
        });
        let bases = class_bases(def, self.src, &self.f);
        if !bases.is_empty() {
            self.facts.bases.push((qualified.to_string(), bases));
        }
        if let Some(body) = field_child(def, self.f.body) {
            let inner = Scope {
                prefix: format!("{qualified}."),
                in_class: true,
                public: exported,
                top: false,
                self_name: None,
            };
            let mut body_walk = body.walk();
            self.collect(body, &inner, &mut body_walk);
        }
    }

    fn definition(&mut self, def: Node<'_>, decorated: Option<Node<'_>>, scope: &Scope) {
        let f = self.f;
        let Some(name_node) = field_child(def, f.name) else { return };
        let simple = txt(name_node, self.src).to_string();
        let qualified = format!("{}{}", scope.prefix, simple);
        let decorators = decorator_texts(decorated, self.src);
        if def.kind() == "class_definition" {
            self.class(def, decorators, &simple, &qualified, scope);
            return;
        }
        let has = |needle: &str| decorators.iter().any(|d| d == needle || d.starts_with(&format!("{needle}(")));
        let accessor = decorators.iter().any(|d| {
            d == "property"
                || d.ends_with(".setter")
                || d.ends_with(".getter")
                || d.ends_with(".deleter")
                || d.ends_with("cached_property")
                || d.ends_with(".property")
        });
        let kind = if !scope.in_class {
            SymbolKind::Function
        } else if has("staticmethod") {
            SymbolKind::StaticMethod
        } else if has("classmethod") {
            SymbolKind::ClassMethod
        } else if accessor {
            SymbolKind::Accessor
        } else {
            SymbolKind::Method
        };
        let skip_first = scope.in_class && kind != SymbolKind::StaticMethod;
        let params_node = field_child(def, f.parameters);
        let params = parse_params(params_node, self.src, &f, skip_first);
        let own_first = first_param_name(params_node, self.src, &f);
        let self_name = if skip_first {
            own_first
        } else if scope.in_class {
            None
        } else {
            scope.self_name.clone().filter(|s| !params.iter().any(|p| &p.name == s))
        };
        let public_name = is_public(&simple);
        let exported = if scope.in_class {
            scope.public && public_name
        } else if scope.top {
            public_name && self.module.all.as_ref().is_none_or(|a| a.iter().any(|x| x == &simple))
        } else {
            false
        };
        let is_async = (0..def.child_count()).any(|i| def.child(i).is_some_and(|x| x.kind() == "async"));
        let mut sym = Symbol {
            name: qualified.clone(),
            kind,
            line: line_of(def),
            end_line: end_line_of(def),
            returns: field_child(def, f.return_type).map(|t| one_line(txt(t, self.src), 120)),
            is_async,
            exported,
            body_hash: body_hash(txt(def, self.src)),
            ..Symbol::default()
        };
        self.spans.push(FnSpan {
            name: qualified.clone(),
            line: sym.line,
            node: def.byte_range(),
            outer: decorated.unwrap_or(def).byte_range(),
        });
        let Some(body) = field_child(def, f.body) else {
            sym.params = params;
            sym.decorators = decorators;
            self.symbols.push(sym);
            return;
        };
        let mut fn_walk = body.walk();
        let mut fs = FnScan::new(self, &params, params_node, self_name.clone(), body, &mut fn_walk);
        fs.walk(body, &mut fn_walk);
        let (scan, effects, written) = fs.finish();
        self.written_globals.extend(written);
        let mut bound: Vec<String> = scan.bound.keys().cloned().collect();
        bound.sort();
        let instances: Vec<(String, String)> = if scan.instances.is_empty() {
            Vec::new()
        } else {
            let own: HashSet<&str> = params.iter().map(|p| p.name.as_str()).collect();
            scan.instances
                .iter()
                .filter(|(v, _)| scan.bound.get(v) == Some(&1) && !own.contains(v.as_str()))
                .cloned()
                .collect()
        };
        self.facts.scopes.push(ScopeFacts { name: qualified.clone(), bound, instances });
        sym.is_generator = scan.is_generator;
        let ctx = SymCtx {
            js: false,
            simple_name: &simple,
            decorators: &decorators,
            params: &params,
            self_name: self_name.as_deref(),
            line: sym.line,
            module_containers: &self.module.containers,
            stateless: effects.is_pure() && effects.reads_global.is_empty() && effects.reads_self.is_empty(),
        };
        sym.smells = evaluate(&scan, &ctx);
        for (line, detail) in &scan.locks {
            sym.smells.push(Smell { kind: SmellKind::LockAcquire, line: *line, detail: detail.clone() });
        }
        sym.effects = effects;
        sym.params = params;
        sym.decorators = decorators;
        let mut scan = scan;
        sym.calls = std::mem::take(&mut scan.calls)
            .into_iter()
            .map(|c| CallSite {
                callee: c.callee,
                line: c.line,
                loop_depth: u8::try_from(c.loops.len()).unwrap_or(u8::MAX),
                awaited: c.awaited,
                resolved: None,
            })
            .collect();
        sym.loops = std::mem::take(&mut scan.loops)
            .into_iter()
            .map(|l| LoopInfo {
                line: l.line,
                end_line: l.end_line,
                depth: l.depth,
                over: l.over,
                polls: l.kind == LoopKind::While || l.exits_early,
            })
            .collect();
        self.symbols.push(sym);
        let body_text = txt(body, self.src);
        if body_text.contains("def") || body_text.contains("class") {
            let inner = Scope {
                prefix: format!("{qualified}.<locals>."),
                in_class: false,
                public: false,
                top: false,
                self_name,
            };
            let mut body_walk = body.walk();
            self.collect(body, &inner, &mut body_walk);
        }
    }
}

// ----------------------------------------------------------------------------------------------
// one function body

struct FnScan<'w, 'a, 't> {
    w: &'w Walker<'a>,
    self_name: Option<String>,
    params: FastSet<String>,
    locals: FastSet<String>,
    /// The file's import table without the names a parameter or local hides.
    own_aliases: Option<Aliases>,
    declared_global: FastSet<String>,
    file_vars: HashSet<String>,
    /// Local names that stand for a dotted function: `loads = json.loads`.
    paths: FastMap<String, String>,
    scan: Scan,
    effects: Effects,
    stack: Vec<usize>,
    param_assigned: FastSet<String>,
    param_mutations: Vec<(String, String)>,
    written: FastSet<String>,
    seen_idents: FastSet<String>,
    arg_pool: Vec<Vec<Node<'t>>>,
}

fn collect_idents(n: Node<'_>, src: &str, f: &PyFields, out: &mut Vec<String>) {
    match n.kind() {
        "identifier" => {
            let t = txt(n, src);
            if !out.iter().any(|s| s == t) {
                out.push(t.to_string());
            }
        }
        "attribute" => {
            if let Some(o) = field_child(n, f.object) {
                collect_idents(o, src, f, out);
            }
        }
        "keyword_argument" => {
            if let Some(v) = field_child(n, f.value) {
                collect_idents(v, src, f, out);
            }
        }
        _ => {
            for i in 0..n.named_child_count() {
                if let Some(ch) = n.named_child(u32_of(i)) {
                    collect_idents(ch, src, f, out);
                }
            }
        }
    }
}

fn is_plain_path(n: Node<'_>) -> bool {
    match n.kind() {
        "identifier" => true,
        "attribute" => n.child_by_field_name("object").is_some_and(is_plain_path),
        _ => false,
    }
}

fn write_callee_text(n: Node<'_>, src: &str, f: &PyFields, out: &mut String) {
    match n.kind() {
        "identifier" => out.push_str(txt(n, src)),
        "attribute" => {
            if let Some(obj) = field_child(n, f.object) {
                write_callee_text(obj, src, f, out);
            }
            out.push('.');
            if let Some(attr) = field_child(n, f.attribute) {
                out.push_str(txt(attr, src));
            }
        }
        "call" => {
            if let Some(fn_node) = field_child(n, f.function) {
                write_callee_text(fn_node, src, f, out);
            }
            out.push_str("()");
        }
        "subscript" => {
            if let Some(v) = field_child(n, f.value) {
                write_callee_text(v, src, f, out);
            }
            out.push_str("[...]");
        }
        "parenthesized_expression" | "await" => {
            if let Some(x) = n.named_child(0) {
                write_callee_text(x, src, f, out);
            }
        }
        "string" | "concatenated_string" => out.push_str("<str>"),
        _ => out.push_str("<expr>"),
    }
}

fn callee_text(n: Node<'_>, src: &str, f: &PyFields) -> String {
    let mut out = String::new();
    write_callee_text(n, src, f, &mut out);
    out
}

fn is_literal(n: Node<'_>) -> bool {
    match n.kind() {
        "integer" | "float" | "true" | "false" | "none" | "ellipsis" => true,
        "string" => (0..n.child_count()).all(|i| n.child(i).is_none_or(|x| x.kind() != "interpolation")),
        "concatenated_string" | "tuple" | "list" => {
            (0..n.named_child_count()).all(|i| n.named_child(u32_of(i)).is_none_or(is_literal))
        }
        "unary_operator" | "parenthesized_expression" => n.named_child(0).is_some_and(is_literal),
        _ => false,
    }
}

fn int_value(n: Node<'_>, src: &str) -> Option<i64> {
    match n.kind() {
        "integer" => txt(n, src).replace('_', "").parse().ok(),
        "unary_operator" => {
            let v = int_value(n.named_child(0)?, src)?;
            txt(n, src).trim_start().starts_with('-').then_some(-v)
        }
        _ => None,
    }
}

/// A slice that takes a few items whatever the collection holds: a small whole number as its end
/// (`rows[:2]`, `rows[1:4]`) or a small negative start with no end (`rows[-3:]`). `rows[1:]` and
/// `rows[::2]` still walk the whole collection.
fn small_slice(slice: Node<'_>, src: &str) -> bool {
    let mut parts: [Option<Node<'_>>; 3] = [None; 3];
    let mut at = 0;
    for i in 0..slice.child_count() {
        let Some(ch) = slice.child(i) else { continue };
        if ch.kind() == ":" {
            at += 1;
        } else if ch.is_named()
            && ch.kind() != "comment"
            && let Some(slot) = parts.get_mut(at)
        {
            *slot = Some(ch);
        }
    }
    let small = |n: Option<Node<'_>>| n.map(|n| int_value(n, src).is_some_and(|v| (-16..=16).contains(&v)));
    let [start, stop, step] = parts;
    if step.is_some() {
        return false;
    }
    match (small(start), small(stop)) {
        (_, Some(true)) => small(start).is_none_or(|s| s),
        (Some(true), None) => start.and_then(|n| int_value(n, src)).is_some_and(|v| v < 0),
        _ => false,
    }
}

fn arg_info(n: Node<'_>, src: &str, f: &PyFields) -> Arg {
    let (value, prefix) = if n.kind() == "keyword_argument" {
        let name = field_child(n, f.name).map(|x| txt(x, src)).unwrap_or("");
        (field_child(n, f.value).unwrap_or(n), format!("{name}="))
    } else {
        (n, String::new())
    };
    let mut roots = Vec::new();
    collect_idents(value, src, f, &mut roots);
    let literal = is_literal(value);
    let is_str = matches!(value.kind(), "string" | "concatenated_string") && literal;
    Arg {
        text: format!("{prefix}{}", one_line(txt(value, src), 80)),
        literal,
        is_str,
        int: int_value(value, src),
        roots,
        func: value.kind() == "lambda",
    }
}

fn is_string_expr(n: Node<'_>, src: &str, f: &PyFields) -> bool {
    match n.kind() {
        "string" | "concatenated_string" => true,
        "call" => field_child(n, f.function).is_some_and(|fn_node| {
            txt(fn_node, src) == "str"
                || (fn_node.kind() == "attribute"
                    && field_child(fn_node, f.object).is_some_and(|o| o.kind() == "string"))
        }),
        _ => false,
    }
}

/// Methods that give a string (or bytes) back and that lists, sets and dictionaries do not have.
fn is_string_method(method: &str) -> bool {
    matches!(
        method,
        "lower"
            | "upper"
            | "strip"
            | "lstrip"
            | "rstrip"
            | "title"
            | "casefold"
            | "capitalize"
            | "decode"
            | "read_text"
            | "ljust"
            | "rjust"
            | "zfill"
            | "isoformat"
    )
}

fn is_serializer_prefix(full: &str) -> bool {
    ["re.", "os.", "copy.", "json.", "pickle.", "yaml.", "marshal.", "msgpack.", "orjson.", "ujson."]
        .iter()
        .any(|p| full.starts_with(p))
}

/// A string made from other values: a `+` or `%` with a string in it, or a method that gives one.
fn is_derived_string(n: Node<'_>, src: &str, f: &PyFields) -> bool {
    match n.kind() {
        "parenthesized_expression" => n.named_child(0).is_some_and(|x| is_derived_string(x, src, f)),
        "binary_operator" => match field_child(n, f.operator).map_or("", |o| o.kind()) {
            "+" => {
                let mut parts = Vec::new();
                plus_operands(n, f, &mut parts);
                parts.len() > 1 && parts.iter().any(|p| is_string_expr(*p, src, f))
            }
            "%" => field_child(n, f.left).is_some_and(|l| is_string_expr(l, src, f)),
            _ => false,
        },
        "call" => field_child(n, f.function).filter(|fn_node| fn_node.kind() == "attribute").is_some_and(|fn_node| {
            let method = field_child(fn_node, f.attribute).map_or("", |a| txt(a, src));
            // `date.replace(day=1)` is not a string; `text.replace("a", "b")` is.
            let text_first = || {
                field_child(n, f.arguments)
                    .and_then(|a| a.named_child(0))
                    .is_some_and(|a| matches!(a.kind(), "string" | "concatenated_string"))
            };
            is_string_method(method) || (method == "replace" && text_first()) || txt(fn_node, src) == "os.path.join"
        }),
        _ => false,
    }
}

/// The values a chain of `+` adds up: `a + b + c` gives `a`, `b` and `c`.
fn plus_operands<'t>(n: Node<'t>, f: &PyFields, out: &mut Vec<Node<'t>>) {
    if n.kind() == "parenthesized_expression"
        && let Some(x) = n.named_child(0)
    {
        plus_operands(x, f, out);
    } else if n.kind() == "binary_operator"
        && field_child(n, f.operator).is_some_and(|o| o.kind() == "+")
        && let (Some(left), Some(right)) = (field_child(n, f.left), field_child(n, f.right))
    {
        plus_operands(left, f, out);
        plus_operands(right, f, out);
    } else {
        out.push(n);
    }
}

/// True when the value is `name` with something added to it: `name + x`, `x + name + y`,
/// `f"{name}x"`, or a choice between such values.
fn grows(n: Node<'_>, src: &str, f: &PyFields, name: &str) -> bool {
    let is_name = |x: Node<'_>| x.kind() == "identifier" && txt(x, src) == name;
    match n.kind() {
        "parenthesized_expression" => n.named_child(0).is_some_and(|x| grows(x, src, f, name)),
        "binary_operator" => {
            let mut parts = Vec::new();
            plus_operands(n, f, &mut parts);
            parts.len() > 1 && parts.into_iter().any(is_name)
        }
        "string" => {
            let placed = (0..n.named_child_count()).any(|i| {
                n.named_child(u32_of(i)).is_some_and(|k| {
                    k.kind() == "interpolation" && field_child(k, f.parent_expr_field()).is_some_and(is_name)
                })
            });
            // `f"{name}"` alone adds nothing.
            placed && txt(n, src).len() > name.len() + 5
        }
        "conditional_expression" => {
            [0, 2].iter().any(|&i| n.named_child(u32_of(i)).is_some_and(|x| grows(x, src, f, name)))
        }
        _ => false,
    }
}

impl PyFields {
    #[inline]
    fn parent_expr_field(&self) -> Option<NonZeroU16> {
        // Python interpolation uses field name "expression"
        self.expression
    }
}

fn mentions(n: Node<'_>, src: &str, name: &str) -> bool {
    if n.kind() == "identifier" {
        return txt(n, src) == name;
    }
    (0..n.named_child_count()).any(|i| n.named_child(u32_of(i)).is_some_and(|x| mentions(x, src, name)))
}

#[derive(Default)]
struct IterInfo {
    over: Option<String>,
    roots: Vec<String>,
    is_range: bool,
    small: bool,
}

fn plain_iter(n: Node<'_>, src: &str, f: &PyFields) -> IterInfo {
    let mut info = IterInfo { over: Some(txt(n, src).to_string()), ..IterInfo::default() };
    if let Some(r) = chain_root(n, f) {
        info.roots = vec![txt(r, src).to_string()];
    }
    info
}

fn iter_info(n: Node<'_>, src: &str, f: &PyFields) -> IterInfo {
    match n.kind() {
        "identifier" => plain_iter(n, src, f),
        "attribute" if is_plain_path(n) => plain_iter(n, src, f),
        "call" => {
            let fn_node = field_child(n, f.function);
            let mut arg_nodes: Vec<Node<'_>> = Vec::new();
            if let Some(a) = field_child(n, f.arguments) {
                for i in 0..a.named_child_count() {
                    if let Some(x) = a.named_child(u32_of(i)) {
                        arg_nodes.push(x);
                    }
                }
            }
            let fname = fn_node.map(|fn_node| txt(fn_node, src)).unwrap_or("");
            let mut info = IterInfo::default();
            match fname {
                "range" => {
                    info.is_range = true;
                    let ints: Vec<Option<i64>> = arg_nodes.iter().map(|a| int_value(*a, src)).collect();
                    info.small = !ints.is_empty() && ints.iter().all(|v| v.is_some_and(|x| (-16..=16).contains(&x)));
                    for a in &arg_nodes {
                        collect_idents(*a, src, f, &mut info.roots);
                    }
                }
                "enumerate" | "reversed" | "sorted" | "list" | "tuple" | "iter" | "set" | "frozenset" | "zip"
                    if !arg_nodes.is_empty() =>
                {
                    info = iter_info(arg_nodes[0], src, f);
                    for a in arg_nodes.iter().skip(1) {
                        collect_idents(*a, src, f, &mut info.roots);
                    }
                }
                _ => {
                    if let Some(fn_node) =
                        fn_node.filter(|fn_node| fn_node.kind() == "attribute" && arg_nodes.is_empty())
                    {
                        let m = field_child(fn_node, f.attribute).map(|a| txt(a, src)).unwrap_or("");
                        if let Some(o) =
                            field_child(fn_node, f.object).filter(|_| matches!(m, "items" | "values" | "keys"))
                        {
                            let inner = iter_info(o, src, f);
                            if inner.over.is_some() {
                                return inner;
                            }
                        }
                    }
                    collect_idents(n, src, f, &mut info.roots);
                }
            }
            info
        }
        "subscript" => {
            // `items[:n]`, `items[a:b]`: a view of `items`. The bounds only say how much of it, so
            // they are not part of where the collection comes from.
            // A slice of a few items (`items[:2]`) is still named, but it is not a pass over `items`.
            let mut c = n.walk();
            let slice = n.children_by_field_name("subscript", &mut c).find(|s| s.kind() == "slice");
            if let Some(slice) = slice
                && let Some(mut inner) =
                    field_child(n, f.value).map(|v| iter_info(v, src, f)).filter(|i| i.over.is_some())
            {
                inner.small = inner.small || small_slice(slice, src);
                return inner;
            }
            let mut info = IterInfo::default();
            collect_idents(n, src, f, &mut info.roots);
            info
        }
        _ => {
            let mut info = IterInfo::default();
            collect_idents(n, src, f, &mut info.roots);
            info
        }
    }
}

fn contains_exit(n: Node<'_>) -> bool {
    match n.kind() {
        "break_statement" | "return_statement" => true,
        "function_definition" | "class_definition" | "lambda" => false,
        _ => (0..n.named_child_count()).any(|i| n.named_child(u32_of(i)).is_some_and(contains_exit)),
    }
}

fn collect_idents_all(n: Node<'_>, src: &str, f: &PyFields, out: &mut Vec<String>) {
    if n.kind() == "identifier" {
        out.push(txt(n, src).to_string());
        return;
    }
    for i in 0..n.named_child_count() {
        if let Some(ch) = n.named_child(u32_of(i)) {
            if n.kind() == "default_parameter" && field_child(n, f.value).is_some_and(|v| v.id() == ch.id()) {
                continue;
            }
            collect_idents_all(ch, src, f, out);
        }
    }
}

/// The names a function body binds, with how many times, and which of them are imports.
#[derive(Default)]
struct Bindings {
    counts: HashMap<String, u32>,
    imported: FastSet<String>,
    globals: FastSet<String>,
}

impl Bindings {
    fn bind(&mut self, name: String) {
        *self.counts.entry(name).or_insert(0) += 1;
    }

    fn bind_all(&mut self, names: Vec<String>) {
        for n in names {
            self.bind(n);
        }
    }
}

fn collect_locals<'t>(n: Node<'t>, src: &str, f: &PyFields, b: &mut Bindings, walk: &mut TreeCursor<'t>) {
    match n.kind() {
        "comment" => return,
        "string"
            if (0..n.named_child_count())
                .all(|i| n.named_child(u32_of(i)).is_none_or(|c| c.kind() != "interpolation")) =>
        {
            return;
        }
        "function_definition" | "class_definition" => {
            if let Some(nm) = field_child(n, f.name) {
                b.bind(txt(nm, src).to_string());
            }
            return;
        }
        "lambda" => {
            if let Some(p) = field_child(n, f.parameters) {
                let mut names = Vec::new();
                collect_idents_all(p, src, f, &mut names);
                b.bind_all(names);
            }
            return;
        }
        "assignment" | "augmented_assignment" | "for_statement" | "for_in_clause" => {
            if let Some(l) = field_child(n, f.left) {
                let mut names = Vec::new();
                target_names(l, src, &mut names);
                b.bind_all(names);
            }
        }
        "as_pattern" => {
            if let Some(a) = field_child(n, f.alias) {
                let mut names = Vec::new();
                target_names(a, src, &mut names);
                b.bind_all(names);
            }
        }
        "named_expression" => {
            if let Some(nm) = field_child(n, f.name) {
                b.bind(txt(nm, src).to_string());
            }
        }
        "import_statement" | "import_from_statement" => {
            let mut c = n.walk();
            for ch in n.children_by_field_name("name", &mut c) {
                let name = if ch.kind() == "aliased_import" {
                    field_child(ch, f.alias).map(|a| txt(a, src).to_string())
                } else {
                    let t = dotted(ch, src);
                    Some(if n.kind() == "import_statement" { t.split('.').next().unwrap_or("").to_string() } else { t })
                };
                if let Some(name) = name {
                    b.imported.insert(name.clone());
                    b.bind(name);
                }
            }
            return;
        }
        "global_statement" | "nonlocal_statement" => {
            let mut names = Vec::new();
            collect_idents_all(n, src, f, &mut names);
            b.globals.extend(names);
            return;
        }
        _ => {}
    }
    for_each_child(walk, true, |ch, walk| {
        collect_locals(ch, src, f, b, walk);
    });
}

/// `self.a` out of `self.a.b.c`.
fn first_self_attr(mut n: Node<'_>, src: &str, f: &PyFields, self_name: &str) -> Option<String> {
    loop {
        match n.kind() {
            "attribute" => {
                let obj = field_child(n, f.object)?;
                if obj.kind() == "identifier" && txt(obj, src) == self_name {
                    let attr = field_child(n, f.attribute).map(|a| txt(a, src))?;
                    return Some(format!("{self_name}.{attr}"));
                }
                n = obj;
            }
            "subscript" => n = field_child(n, f.value)?,
            "call" => n = field_child(n, f.function)?,
            _ => return None,
        }
    }
}

impl<'w, 'a, 't> FnScan<'w, 'a, 't> {
    fn new(
        w: &'w Walker<'a>,
        params: &[Param],
        params_node: Option<Node<'t>>,
        self_name: Option<String>,
        body: Node<'t>,
        walk: &mut TreeCursor<'t>,
    ) -> Self {
        let src = w.src;
        let f = w.f;
        let mut bindings = Bindings::default();
        collect_locals(body, src, &f, &mut bindings, walk);
        let own_params = all_param_names(params_node, src, &f);
        let own_aliases = if !w.import_locals.is_empty()
            && (bindings.counts.keys().any(|k| !bindings.imported.contains(k) && w.import_locals.contains(k))
                || own_params.iter().any(|p| w.import_locals.contains(p))
                || self_name.as_ref().is_some_and(|s| w.import_locals.contains(s)))
        {
            let mut hidden: HashSet<String> = HashSet::with_capacity(bindings.counts.len() + own_params.len() + 1);
            for k in bindings.counts.keys() {
                if !bindings.imported.contains(k) {
                    hidden.insert(k.clone());
                }
            }
            hidden.extend(own_params.iter().cloned());
            hidden.extend(self_name.iter().cloned());
            w.aliases.without(&hidden)
        } else {
            None
        };
        let mut locals: FastSet<String> = bindings.counts.keys().cloned().collect();
        locals.extend(own_params);
        let declared_global = std::mem::take(&mut bindings.globals);
        for g in &declared_global {
            locals.remove(g);
        }
        let param_names: FastSet<String> =
            params.iter().filter(|p| !p.variadic && !p.keyword_variadic).map(|p| p.name.clone()).collect();
        let mut scan = Scan { bound: bindings.counts, ..Scan::default() };
        for p in params {
            if p.type_hint.as_deref() == Some("str") {
                scan.string_vars.insert(p.name.clone(), 0);
            }
        }
        FnScan {
            w,
            self_name,
            params: param_names,
            locals,
            own_aliases,
            declared_global,
            file_vars: HashSet::new(),
            paths: FastMap::default(),
            scan,
            effects: Effects::default(),
            stack: Vec::new(),
            param_assigned: FastSet::default(),
            param_mutations: Vec::new(),
            written: FastSet::default(),
            seen_idents: FastSet::default(),
            arg_pool: Vec::new(),
        }
    }

    fn src(&self) -> &'a str {
        self.w.src
    }

    /// The import table as this function sees it.
    fn aliases(&self) -> &Aliases {
        self.own_aliases.as_ref().unwrap_or(self.w.aliases)
    }

    fn finish(mut self) -> (Scan, Effects, FastSet<String>) {
        self.scan.calls.sort_by_key(|c| c.line);
        for (root, evidence) in std::mem::take(&mut self.param_mutations) {
            if !self.param_assigned.contains(&root) {
                push_unique(&mut self.effects.mutates_params, evidence);
            }
        }
        (self.scan, self.effects, self.written)
    }

    fn is_module_var(&self, name: &str) -> bool {
        self.declared_global.contains(name) || (self.w.module.vars.contains(name) && !self.locals.contains(name))
    }

    fn begin_loop(&mut self, kind: LoopKind, n: Node<'_>, info: IterInfo, bound: Vec<String>, exits: bool) {
        let idx = self.scan.loops.len();
        let header = one_line(txt(n, self.src()).lines().next().unwrap_or(""), 120);
        for name in &bound {
            self.bind_in_loops(name);
        }
        let parent = self.stack.last().copied();
        let depth = u8::try_from(self.stack.len() + 1).unwrap_or(u8::MAX);
        self.scan.loops.push(LoopFact {
            kind,
            line: line_of(n),
            end_line: end_line_of(n),
            depth,
            parent,
            over: info.over,
            over_roots: info.roots,
            small_range: info.small,
            is_range: info.is_range,
            bound: bound.into_iter().collect(),
            exits_early: exits,
            header,
        });
        self.stack.push(idx);
    }

    fn bind_in_loops(&mut self, name: &str) {
        for &i in &self.stack {
            if let Some(l) = self.scan.loops.get_mut(i)
                && !l.bound.contains(name)
            {
                l.bound.insert(name.to_string());
            }
        }
    }

    fn walk_children(&mut self, n: Node<'t>, walk: &mut TreeCursor<'t>) {
        for_each_named_child(n, walk, |ch, walk| {
            self.walk(ch, walk);
        });
    }

    fn walk(&mut self, n: Node<'t>, walk: &mut TreeCursor<'t>) {
        let src = self.src();
        let f = self.w.f;
        match n.kind() {
            "function_definition" => {
                if let Some(p) = field_child(n, f.parameters) {
                    self.walk_defaults_of(p, walk);
                }
            }
            "class_definition" => {
                if let Some(s) = field_child(n, f.superclasses) {
                    self.walk(s, walk);
                }
            }
            "decorated_definition" => {
                if walk.node().id() == n.id() {
                    for_each_child(walk, false, |ch, walk| match ch.kind() {
                        "decorator" => self.walk_children(ch, walk),
                        "function_definition" | "class_definition" => self.walk(ch, walk),
                        _ => {}
                    });
                } else {
                    let mut sub_walk = n.walk();
                    for_each_child(&mut sub_walk, false, |ch, sub_walk| match ch.kind() {
                        "decorator" => self.walk_children(ch, sub_walk),
                        "function_definition" | "class_definition" => self.walk(ch, sub_walk),
                        _ => {}
                    });
                }
            }
            "lambda" => {
                if let Some(p) = field_child(n, f.parameters) {
                    self.walk_defaults_of(p, walk);
                }
                if let Some(b) = field_child(n, f.body) {
                    self.walk(b, walk);
                }
            }
            "for_statement" => self.for_statement(n, walk),
            "while_statement" => {
                let body = field_child(n, f.body);
                let exits = body.is_some_and(contains_exit);
                self.begin_loop(LoopKind::While, n, IterInfo::default(), Vec::new(), exits);
                if let Some(c) = field_child(n, f.condition) {
                    self.walk(c, walk);
                }
                if let Some(b) = body {
                    self.walk(b, walk);
                }
                self.stack.pop();
                if let Some(alt) = field_child(n, f.alternative) {
                    self.walk(alt, walk);
                }
            }
            "list_comprehension" | "set_comprehension" | "dictionary_comprehension" | "generator_expression" => {
                self.comprehension(n, walk)
            }
            "call" => self.call(n, walk),
            "await" => {
                let source = one_line(txt(n, src), 100);
                self.scan.awaits.push(AwaitFact { line: line_of(n), loops: self.stack.clone(), source });
                self.walk_children(n, walk);
            }
            "yield" => {
                self.scan.is_generator = true;
                self.walk_children(n, walk);
            }
            "return_statement" => {
                if n.named_child_count() > 0 {
                    self.scan.has_return_value = true;
                }
                self.walk_children(n, walk);
            }
            "assignment" => self.assignment(n, walk),
            "augmented_assignment" => self.augmented(n, walk),
            "named_expression" => {
                if let Some(v) = field_child(n, f.value) {
                    self.walk(v, walk);
                }
                if let Some(name) = field_child(n, f.name) {
                    self.walk_target(name, false, walk);
                }
            }
            "delete_statement" => {
                for i in 0..n.named_child_count() {
                    let Some(ch) = n.named_child(u32_of(i)) else { continue };
                    if ch.kind() == "expression_list" {
                        for j in 0..ch.named_child_count() {
                            if let Some(t) = ch.named_child(u32_of(j)) {
                                self.delete_target(t, walk);
                            }
                        }
                    } else {
                        self.delete_target(ch, walk);
                    }
                }
            }
            "comparison_operator" => self.comparison(n, walk),
            "with_statement" => self.with_statement(n, walk),
            "keyword_argument" => {
                if let Some(v) = field_child(n, f.value) {
                    self.walk(v, walk);
                }
            }
            "attribute" => self.attribute(n, false, walk),
            "identifier" => {
                let name = txt(n, src);
                if !self.seen_idents.contains(name) {
                    self.seen_idents.insert(name.to_string());
                    if !self.scan.idents.contains(name) {
                        self.scan.idents.insert(name.to_string());
                    }
                }
                if self.is_module_var(name) {
                    push_unique(&mut self.effects.reads_global, name.to_string());
                }
            }
            "import_statement"
            | "import_from_statement"
            | "future_import_statement"
            | "global_statement"
            | "nonlocal_statement"
            | "string_content"
            | "string_start"
            | "string_end"
            | "comment"
            | "pass_statement"
            | "break_statement"
            | "continue_statement"
            | "type" => {}
            _ if n.named_child_count() > 0 => self.walk_children(n, walk),
            _ => {}
        }
    }

    fn walk_defaults_of(&mut self, params: Node<'t>, walk: &mut TreeCursor<'t>) {
        let f = self.w.f;
        for i in 0..params.named_child_count() {
            if let Some(p) = params.named_child(u32_of(i))
                && matches!(p.kind(), "default_parameter" | "typed_default_parameter")
                && let Some(v) = field_child(p, f.value)
            {
                self.walk(v, walk);
            }
        }
    }

    fn for_statement(&mut self, n: Node<'t>, walk: &mut TreeCursor<'t>) {
        let src = self.src();
        let f = self.w.f;
        let right = field_child(n, f.right);
        let left = field_child(n, f.left);
        let body = field_child(n, f.body);
        let is_async = (0..n.child_count()).any(|i| n.child(i).is_some_and(|x| x.kind() == "async"));
        if let Some(r) = right {
            self.walk(r, walk);
        }
        let info = right.map(|r| iter_info(r, src, &f)).unwrap_or_default();
        let mut bound = Vec::new();
        if let Some(l) = left {
            target_names(l, src, &mut bound);
        }
        let exits = is_async || body.is_some_and(contains_exit);
        self.begin_loop(LoopKind::For, n, info, bound, exits);
        if let Some(l) = left {
            self.walk_target(l, false, walk);
        }
        if let Some(b) = body {
            self.walk(b, walk);
        }
        self.stack.pop();
        if let Some(alt) = field_child(n, f.alternative) {
            self.walk(alt, walk);
        }
    }

    fn comprehension(&mut self, n: Node<'t>, walk: &mut TreeCursor<'t>) {
        let src = self.src();
        let f = self.w.f;
        let base = self.stack.len();
        let mut clauses: Vec<Node<'t>> = Vec::new();
        for i in 0..n.child_count() {
            if let Some(x) = n.child(i)
                && matches!(x.kind(), "for_in_clause" | "if_clause")
            {
                clauses.push(x);
            }
        }
        for clause in clauses {
            if clause.kind() == "for_in_clause" {
                let right = field_child(clause, f.right);
                let left = field_child(clause, f.left);
                if let Some(r) = right {
                    self.walk(r, walk);
                }
                let info = right.map(|r| iter_info(r, src, &f)).unwrap_or_default();
                let mut bound = Vec::new();
                if let Some(l) = left {
                    target_names(l, src, &mut bound);
                }
                self.begin_loop(LoopKind::Comprehension, n, info, bound, false);
                if let Some(l) = left {
                    self.walk_target(l, false, walk);
                }
            } else {
                self.walk_children(clause, walk);
            }
        }
        if let Some(body) = field_child(n, f.body) {
            self.walk(body, walk);
        }
        self.stack.truncate(base);
    }

    fn comparison(&mut self, n: Node<'t>, walk: &mut TreeCursor<'t>) {
        if self.stack.is_empty() {
            self.walk_children(n, walk);
            return;
        }
        let src = self.src();
        let f = self.w.f;
        let count = n.child_count();
        let mut kids: Vec<Node<'t>> = Vec::with_capacity(count as usize);
        let mut operands: Vec<Node<'t>> = Vec::new();
        for i in 0..count {
            if let Some(k) = n.child(i) {
                kids.push(k);
                if k.is_named() {
                    operands.push(k);
                }
            }
        }
        let mut seen = 0usize;
        for k in &kids {
            if k.is_named() {
                seen += 1;
                continue;
            }
            if !matches!(k.kind(), "in" | "not in") || seen == 0 {
                continue;
            }
            if let (Some(needle), Some(hay)) = (operands.get(seen - 1), operands.get(seen))
                && !self.stack.is_empty()
                && is_plain_path(*hay)
            {
                self.scan.searches.push(SearchFact {
                    line: line_of(n),
                    loops: self.stack.clone(),
                    collection: txt(*hay, src).to_string(),
                    collection_root: chain_root(*hay, &f).map(|r| txt(r, src).to_string()).unwrap_or_default(),
                    needle_is_str: matches!(needle.kind(), "string" | "concatenated_string"),
                    source: one_line(txt(n, src), 100),
                });
            }
        }
        for o in operands {
            self.walk(o, walk);
        }
    }

    fn is_opener(&self, call: Node<'_>) -> bool {
        let Some(fn_node) = field_child(call, self.w.f.function) else { return false };
        let written = callee_text(fn_node, self.src(), &self.w.f);
        let canon = self.aliases().canonical(&written);
        is_file_opener(&canon) || written.ends_with(".open")
    }

    fn with_statement(&mut self, n: Node<'t>, walk: &mut TreeCursor<'t>) {
        let src = self.src();
        let f = self.w.f;
        let clause = (0..n.child_count()).find_map(|i| n.child(i).filter(|x| x.kind() == "with_clause"));
        if let Some(clause) = clause {
            for i in 0..clause.named_child_count() {
                let Some(item) = clause.named_child(u32_of(i)) else { continue };
                let Some(value) = field_child(item, f.value) else { continue };
                self.note_lock(value, value);
                if value.kind() != "as_pattern" {
                    self.walk(value, walk);
                    continue;
                }
                let expr = (0..value.named_child_count())
                    .find_map(|j| value.named_child(u32_of(j)).filter(|x| x.kind() != "as_pattern_target"));
                let Some(e) = expr else { continue };
                self.walk(e, walk);
                if let Some(alias) = field_child(value, f.alias) {
                    if e.kind() == "call" && self.is_opener(e) {
                        let mut names = Vec::new();
                        target_names(alias, src, &mut names);
                        self.file_vars.extend(names);
                    }
                    self.walk_target(alias, false, walk);
                }
            }
        }
        if let Some(b) = field_child(n, f.body) {
            self.walk(b, walk);
        }
    }

    /// Marks the line of `at` when `what` is a lock being taken.
    fn note_lock(&mut self, what: Node<'_>, at: Node<'_>) {
        let src = self.src();
        if !is_plain_path(what) {
            return;
        }
        let name = txt(what, src);
        if self.w.module.locks.contains(name) || says_lock(name) {
            self.scan.locks.push((line_of(at), one_line(txt(at, src), 100)));
        }
    }

    fn assignment(&mut self, n: Node<'t>, walk: &mut TreeCursor<'t>) {
        let src = self.src();
        let f = self.w.f;
        let left = field_child(n, f.left);
        let right = field_child(n, f.right);
        if let Some(r) = right {
            self.walk(r, walk);
        }
        let Some(l) = left else { return };
        if l.kind() == "identifier" {
            let name = txt(l, src).to_string();
            let annotated = field_child(n, f.kind_type).and_then(|t| container_from_annotation(txt(t, src)));
            match right {
                Some(r) => self.note_value(&name, r, annotated, line_of(n)),
                None => self.scan.note_container(&name, annotated),
            }
            if let Some(r) = right {
                if r.kind() == "call"
                    && let Some(fn_node) = field_child(r, f.function).filter(|fn_node| is_plain_path(*fn_node))
                {
                    self.scan.instances.push((name.clone(), callee_text(fn_node, src, &f)));
                }
                if r.kind() == "call" && self.is_opener(r) {
                    self.file_vars.insert(name.clone());
                }
                if !self.stack.is_empty() && grows(r, src, &f, &name) {
                    self.concat_fact(n, &name);
                }
            }
        } else if let Some(r) = right
            && matches!(l.kind(), "pattern_list" | "tuple_pattern")
            && matches!(r.kind(), "expression_list" | "tuple")
            && l.named_child_count() == r.named_child_count()
        {
            // `seen, known = [], set()` gives each name its own value.
            for i in 0..l.named_child_count() {
                let (Some(name), Some(value)) = (l.named_child(u32_of(i)), r.named_child(u32_of(i))) else { break };
                if name.kind() != "identifier" {
                    break;
                }
                self.note_value(txt(name, src), value, None, line_of(n));
            }
        }
        self.walk_target(l, false, walk);
    }

    fn concat_fact(&mut self, n: Node<'_>, name: &str) {
        // A string of the module that the function adds to was made outside every loop.
        if self.is_module_var(name) && self.w.module.containers.get(name) == Some(&Container::Str) {
            self.scan.string_vars.entry(name.to_string()).or_insert(0);
        }
        let source = one_line(txt(n, self.src()), 100);
        self.scan.concats.push(ConcatFact {
            line: line_of(n),
            loops: self.stack.clone(),
            name: name.to_string(),
            source,
        });
    }

    /// Remembers what `name` holds after `name = value`: a container, a string, a dotted function.
    fn note_value(&mut self, name: &str, value: Node<'_>, annotated: Option<Container>, line: u32) {
        let src = self.src();
        let f = self.w.f;
        // One level of aliasing: `s = seen` holds what `seen` holds.
        let alias = (value.kind() == "identifier").then(|| txt(value, src));
        let aliased = alias.and_then(|a| {
            let module = || self.w.module.containers.get(a).filter(|_| !self.locals.contains(a));
            self.scan.containers.get(a).or_else(module).copied()
        });
        if alias.is_some_and(|a| self.scan.mixed.contains(a)) {
            self.scan.mixed.insert(name.to_string());
        }
        let kind = annotated.or(aliased).or_else(|| container_from(value, src, &f));
        self.scan.note_container(name, kind);
        if value.kind() == "attribute" && is_plain_path(value) {
            self.paths.insert(name.to_string(), txt(value, src).to_string());
        } else {
            self.paths.remove(name);
        }
        // A value made from the old one (`s = s.strip()`) does not start the string anew.
        if mentions(value, src, name) {
            return;
        }
        if is_string_expr(value, src, &f) {
            self.scan.string_vars.insert(name.to_string(), line);
        } else if is_derived_string(value, src, &f)
            || kind == Some(Container::Str)
            || alias.is_some_and(|a| self.scan.string_vars.contains_key(a))
        {
            self.scan.string_vars.entry(name.to_string()).or_insert(line);
        }
    }

    /// The dotted function a name stands for, when it is one the rules look for.
    fn stands_for(&self, written: &str) -> Option<String> {
        let path = self
            .paths
            .get(written)
            .or_else(|| self.w.module.paths.get(written).filter(|_| !self.locals.contains(written)))?;
        let full = self.aliases().canonical(path);
        is_serializer_prefix(&full).then(|| path.clone())
    }

    /// The argument a built-in runs once for each item (`map(f, items)`, `sorted(items, key=f)`),
    /// and the items.
    fn per_item(&self, func: Node<'_>, canon: &str, args: &[Node<'_>]) -> Option<(usize, IterInfo)> {
        let src = self.src();
        let f = self.w.f;
        let positional = args.iter().filter(|a| a.kind() != "keyword_argument").count();
        let function = |a: Node<'_>| a.kind() == "lambda" || is_plain_path(a);
        if matches!(canon, "map" | "filter" | "functools.reduce") && !self.locals.contains(canon) {
            return (positional >= 2 && function(args[0])).then(|| {
                let mut info = iter_info(args[1], src, &f);
                if canon == "map" {
                    for more in args.iter().skip(2).take(positional - 2) {
                        collect_idents(*more, src, &f, &mut info.roots);
                    }
                }
                (0, info)
            });
        }
        let over = if matches!(canon, "sorted" | "min" | "max") && positional == 1 {
            args.first().copied()
        } else if func.kind() == "attribute" && field_child(func, f.attribute).is_some_and(|a| txt(a, src) == "sort") {
            field_child(func, f.object)
        } else {
            None
        }?;
        let key = args.iter().position(|a| {
            a.kind() == "keyword_argument"
                && field_child(*a, f.name).is_some_and(|k| txt(k, src) == "key")
                && field_child(*a, f.value).is_some_and(function)
        })?;
        Some((key, iter_info(over, src, &f)))
    }

    /// Walks the function a built-in runs for each item as the body of a loop.
    fn walk_per_item(
        &mut self,
        call: Node<'t>,
        args: &[Node<'t>],
        index: usize,
        info: IterInfo,
        canon: &str,
        walk: &mut TreeCursor<'t>,
    ) {
        let src = self.src();
        let f = self.w.f;
        let value = field_child(args[index], f.value).unwrap_or(args[index]);
        let params = field_child(value, f.parameters);
        let bound = all_param_names(params, src, &f);
        let first = bound.first().cloned();
        self.begin_loop(LoopKind::Comprehension, call, info, bound, false);
        if let Some(l) = self.scan.loops.last_mut() {
            l.kind = LoopKind::Callback;
        }
        if value.kind() != "lambda" {
            self.reference_call(value);
        }
        self.walk(value, walk);
        // `reduce(lambda total, x: total + x, items, "")` builds a string one piece at a time.
        if canon == "functools.reduce"
            && let (Some(total), Some(start), Some(body)) = (first, args.get(2), field_child(value, f.body))
            && (is_string_expr(*start, src, &f)
                || is_derived_string(*start, src, &f)
                || (start.kind() == "identifier" && self.scan.string_vars.contains_key(txt(*start, src))))
            && grows(body, src, &f, &total)
        {
            let own = format!("{total} #{}", self.scan.loops.len());
            self.concat_fact(body, &own);
            self.scan.string_vars.insert(own, 0);
        }
        self.stack.pop();
    }

    /// `map(json.loads, lines)`: the function named runs once for each item.
    fn reference_call(&mut self, n: Node<'_>) {
        let src = self.src();
        let f = self.w.f;
        let named = callee_text(n, src, &f);
        let written = self.stands_for(&named).unwrap_or_else(|| named.clone());
        let canon = self.aliases().canonical(&written);
        let verdict = classify_py(&written, self.aliases(), &self.file_vars, self.w.db_module);
        let costly = verdict.io.is_some()
            || canon == "copy.deepcopy"
            || ["json.", "pickle.", "yaml.", "marshal.", "msgpack.", "orjson.", "ujson."]
                .iter()
                .any(|p| canon.starts_with(p));
        if !costly {
            return;
        }
        if verdict.io.is_some() {
            push_unique(&mut self.effects.io, named.clone());
        }
        self.scan.calls.push(CallFact {
            root: named.split('.').next().map(str::to_string),
            callee: named,
            canon,
            line: line_of(n),
            loops: self.stack.clone(),
            awaited: false,
            args: Vec::new(),
            recv_literal: false,
            io: verdict.io,
            is_new: false,
            source: one_line(txt(n, src), 100),
            once: false,
        });
    }

    fn augmented(&mut self, n: Node<'t>, walk: &mut TreeCursor<'t>) {
        let src = self.src();
        let f = self.w.f;
        if let Some(r) = field_child(n, f.right) {
            self.walk(r, walk);
        }
        let Some(l) = field_child(n, f.left) else { return };
        let op = field_child(n, f.operator).map_or("", |o| o.kind());
        if op == "+=" && l.kind() == "identifier" && !self.stack.is_empty() {
            self.concat_fact(n, txt(l, src));
        }
        self.walk_target(l, true, walk);
    }

    fn delete_target(&mut self, t: Node<'t>, walk: &mut TreeCursor<'t>) {
        if matches!(t.kind(), "subscript" | "attribute") {
            self.walk_target(t, false, walk);
        } else {
            self.walk(t, walk);
        }
    }

    /// An assignment target: binds names, and notes what it writes through.
    fn walk_target(&mut self, t: Node<'t>, aug: bool, walk: &mut TreeCursor<'t>) {
        let src = self.src();
        let f = self.w.f;
        match t.kind() {
            "identifier" => {
                let name = txt(t, src).to_string();
                self.bind_in_loops(&name);
                if !self.seen_idents.contains(&name) {
                    self.seen_idents.insert(name.clone());
                    if !self.scan.idents.contains(&name) {
                        self.scan.idents.insert(name.clone());
                    }
                }
                if self.declared_global.contains(&name) {
                    push_unique(&mut self.effects.writes_global, name.clone());
                    self.written.insert(name.clone());
                }
                if self.params.contains(&name) {
                    self.param_assigned.insert(name.clone());
                }
                if aug && self.is_module_var(&name) {
                    push_unique(&mut self.effects.reads_global, name);
                }
            }
            "attribute" => {
                let evidence = one_line(txt(t, src), 60);
                if let Some(obj) = field_child(t, f.object) {
                    self.record_write_through(obj, &evidence, aug);
                    self.walk(obj, walk);
                }
            }
            "subscript" => {
                let evidence = one_line(txt(t, src), 60);
                if let Some(base) = field_child(t, f.value) {
                    self.record_write_through(base, &evidence, aug);
                    self.walk(base, walk);
                }
                let mut c = t.walk();
                for idx in t.children_by_field_name("subscript", &mut c) {
                    self.walk(idx, walk);
                }
            }
            "tuple"
            | "list"
            | "pattern_list"
            | "tuple_pattern"
            | "list_pattern"
            | "parenthesized_expression"
            | "list_splat_pattern"
            | "expression_list"
            | "as_pattern_target" => {
                for_each_named_child(t, walk, |ch, walk| {
                    self.walk_target(ch, aug, walk);
                });
            }
            _ => self.walk(t, walk),
        }
    }

    /// `obj` is what is written through (`self.x = ..`, `p[i] = ..`, `p.append(..)`).
    fn record_write_through(&mut self, obj: Node<'_>, evidence: &str, aug: bool) {
        let src = self.src();
        let f = self.w.f;
        let Some(root) = chain_root(obj, &f) else { return };
        let root_name = txt(root, src);
        if self.self_name.as_deref() == Some(root_name) {
            let first = first_self_attr(obj, src, &f, root_name).unwrap_or_else(|| evidence.to_string());
            push_unique(&mut self.effects.writes_self, first.clone());
            if aug {
                push_unique(&mut self.effects.reads_self, first);
            }
            return;
        }
        if self.params.contains(root_name) && !self.declared_global.contains(root_name) {
            self.param_mutations.push((root_name.to_string(), evidence.to_string()));
            return;
        }
        if self.is_module_var(root_name) {
            push_unique(&mut self.effects.writes_global, evidence.to_string());
            self.written.insert(root_name.to_string());
        }
    }

    fn attribute(&mut self, n: Node<'t>, is_callee: bool, walk: &mut TreeCursor<'t>) {
        let src = self.src();
        let f = self.w.f;
        let obj = field_child(n, f.object);
        if let Some(o) = obj
            && o.kind() == "identifier"
            && self.self_name.as_deref() == Some(txt(o, src))
        {
            if !is_callee {
                let attr = field_child(n, f.attribute).map_or("", |a| txt(a, src));
                push_unique(&mut self.effects.reads_self, format!("{}.{attr}", txt(o, src)));
            }
            return;
        }
        if is_plain_path(n) && !is_callee {
            let written = txt(n, src).to_string();
            let v = py_state_name(&self.aliases().canonical(&written));
            if v.nondeterministic {
                push_unique(&mut self.effects.nondeterministic, written);
            } else if v.io.is_some() {
                push_unique(&mut self.effects.io, written);
            }
        }
        if let Some(o) = obj {
            self.walk(o, walk);
        }
    }

    fn call(&mut self, n: Node<'t>, walk: &mut TreeCursor<'t>) {
        let src = self.src();
        let f = self.w.f;
        let Some(func) = field_child(n, f.function) else {
            self.walk_children(n, walk);
            return;
        };
        let written = callee_text(func, src, &f);
        let meant = self.stands_for(&written);
        let meant = meant.as_deref().unwrap_or(&written);
        let canon = self.aliases().canonical(meant);
        let verdict = classify_py(meant, self.aliases(), &self.file_vars, self.w.db_module);
        if verdict.io.is_some() {
            push_unique(&mut self.effects.io, written.clone());
        }
        if verdict.nondeterministic {
            push_unique(&mut self.effects.nondeterministic, written.clone());
        }
        let mut arg_nodes = self.arg_pool.pop().unwrap_or_default();
        arg_nodes.clear();
        if let Some(a) = field_child(n, f.arguments) {
            if a.kind() == "argument_list" {
                for i in 0..a.named_child_count() {
                    if let Some(x) = a.named_child(u32_of(i))
                        && x.kind() != "comment"
                    {
                        arg_nodes.push(x);
                    }
                }
            } else {
                arg_nodes.push(a);
            }
        }
        let args: Vec<Arg> = arg_nodes.iter().map(|a| arg_info(*a, src, &f)).collect();
        if func.kind() == "attribute" {
            let attr = field_child(func, f.attribute).map_or("", |a| txt(a, src));
            if attr == "acquire"
                && let Some(obj) = field_child(func, f.object)
            {
                self.note_lock(obj, n);
            }
            if is_mutating(attr)
                && let Some(obj) = field_child(func, f.object)
            {
                self.record_write_through(obj, &written, false);
            }
        }
        let mut awaited = false;
        let mut p = n.parent();
        while let Some(par) = p {
            match par.kind() {
                "parenthesized_expression" => p = par.parent(),
                "await" => {
                    awaited = true;
                    break;
                }
                _ => break,
            }
        }
        let recv_literal = func.kind() == "attribute"
            && field_child(func, f.object).is_some_and(|o| {
                o.kind() == "call"
                    && field_child(o, f.arguments).is_some_and(|a| {
                        a.named_child_count() > 0
                            && (0..a.named_child_count()).all(|i| {
                                a.named_child(u32_of(i)).is_none_or(|x| {
                                    is_literal(x)
                                        || (x.kind() == "keyword_argument"
                                            && field_child(x, f.value).is_some_and(is_literal))
                                })
                            })
                    })
            });
        let root =
            written.split(['.', '(', '[']).next().filter(|r| !r.is_empty() && !r.starts_with('<')).map(str::to_string);
        let mut per_item = self.per_item(func, &canon, &arg_nodes);
        let builtin = per_item.as_ref().map(|_| canon.clone());
        self.scan.calls.push(CallFact {
            callee: written,
            canon,
            line: line_of(n),
            loops: self.stack.clone(),
            awaited,
            args,
            root,
            recv_literal,
            io: verdict.io,
            is_new: false,
            source: one_line(txt(n, src), 100),
            once: false,
        });
        if func.kind() == "attribute" {
            self.attribute(func, true, walk);
        } else {
            self.walk(func, walk);
        }
        for (i, an) in arg_nodes.iter().enumerate() {
            match per_item.take_if(|(index, _)| *index == i) {
                Some((_, info)) => {
                    if let Some(b) = builtin.as_deref() {
                        self.walk_per_item(n, &arg_nodes, i, info, b, walk);
                    }
                }
                None => self.walk(*an, walk),
            }
        }
        arg_nodes.clear();
        self.arg_pool.push(arg_nodes);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shadowed_import_and_lock_gating_preserve_effects_and_smells() {
        let src = "\
import os
import threading

lock = threading.Lock()

def shadowed_io(os):
    os.system(\"echo hi\")

def locked_work(items):
    with lock:
        for x in items:
            if x in items:
                pass
";
        let Some(tree) = crate::parse(src, crate::Grammar::Python) else { return };
        let (symbols, _, _) = extract(tree.root_node(), src);
        let shadowed = symbols.iter().find(|s| s.name == "shadowed_io");
        let locked = symbols.iter().find(|s| s.name == "locked_work");
        assert!(shadowed.is_some_and(|s| s.effects.io.is_empty()), "shadowed param hides os");
        assert!(
            locked.is_some_and(|s| s.smells.iter().any(|sm| sm.kind == SmellKind::LockAcquire)),
            "threading.Lock with-block emits LockAcquire"
        );
    }

    #[test]
    fn comparison_outside_and_inside_loop_preserves_search_smell() {
        let src = "\
def scan(items, target):
    found = target in items
    for x in items:
        if target in items:
            return x + found
    return 0
";
        let Some(tree) = crate::parse(src, crate::Grammar::Python) else { return };
        let (symbols, _, _) = extract(tree.root_node(), src);
        let scan = symbols.iter().find(|s| s.name == "scan");
        assert!(
            scan.is_some_and(|s| s.smells.iter().any(|sm| sm.kind == SmellKind::LinearSearchInLoop)),
            "in-loop membership test emits LinearSearchInLoop"
        );
    }

    #[test]
    fn collect_locals_tracks_walrus_binding_inside_fstring() {
        let src = "\
import os

def run():
    _ = f\"{ (os := 1) }\"
    os.system(\"echo hi\")
";
        let Some(tree) = crate::parse(src, crate::Grammar::Python) else { return };
        let (symbols, _, _) = extract(tree.root_node(), src);
        let run = symbols.iter().find(|s| s.name == "run");
        assert!(run.is_some_and(|s| s.effects.io.is_empty()), "walrus binding inside f-string shadows imported os");
    }
}
