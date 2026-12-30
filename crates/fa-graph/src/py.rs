//! Python: symbols, imports, calls, loops, effects and smells from a tree-sitter parse.

use crate::facts::{Facts, ScopeFacts, callee_root, keep_called};
use crate::model::{Arg, AwaitFact, CallFact, ConcatFact, Container, FnSpan, LoopFact, LoopKind, Scan, SearchFact};
use crate::smells::{SymCtx, evaluate};
use crate::tables::{Aliases, classify_py, py_has_db_module, py_state_name};
use crate::text::{body_hash, end_line_of, is_upper_case, line_of, one_line, push_unique, txt};
use fa_core::graph::{CallSite, Effects, Import, LoopInfo, Param, Symbol, SymbolKind};
use std::collections::{HashMap, HashSet};
use tree_sitter::Node;

const MUTATING: &[&str] = &[
    "append",
    "extend",
    "insert",
    "pop",
    "remove",
    "clear",
    "sort",
    "reverse",
    "update",
    "add",
    "discard",
    "setdefault",
    "popitem",
    "difference_update",
    "intersection_update",
    "symmetric_difference_update",
    "appendleft",
    "extendleft",
    "popleft",
    "rotate",
];

const FILE_OPENERS: &[&str] =
    &["open", "io.open", "codecs.open", "gzip.open", "bz2.open", "lzma.open", "tarfile.open", "socket.socket"];

fn is_public(name: &str) -> bool {
    !name.starts_with('_') || (name.starts_with("__") && name.ends_with("__") && name.len() > 4)
}

/// Names in the module scope that are values (not imports, functions or classes).
#[derive(Debug, Default)]
struct ModuleInfo {
    vars: HashSet<String>,
    containers: HashMap<String, Container>,
    all: Option<Vec<String>>,
    mutated: HashSet<String>,
    /// Module names that stand for a dotted function: `_loads = json.loads`.
    paths: HashMap<String, String>,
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
    let imports = collect_imports(root, src);
    let aliases = Aliases::from_imports(&imports, false);
    let module = scan_module(root, src);
    let mut w = Walker {
        src,
        aliases: &aliases,
        module: &module,
        db_module: py_has_db_module(&aliases),
        symbols: Vec::new(),
        written_globals: HashSet::new(),
        facts: Facts::default(),
        spans: Vec::new(),
    };
    let top = Scope { prefix: String::new(), in_class: false, public: true, top: true, self_name: None };
    w.collect(root, &top);
    let spans = w.spans;
    let mut symbols = w.symbols;
    let written = w.written_globals;
    let mut facts = w.facts;
    for s in &mut symbols {
        s.effects.reads_global.retain(|g| !(is_upper_case(g) && !module.mutated.contains(g) && !written.contains(g)));
    }
    let mut imports = imports;
    crate::heavy::mark_heavy_imports(root, src, &imports, &mut symbols, false);
    crate::heavy::mark_deferrable(root, src, &mut imports, &symbols, module.all.as_deref().unwrap_or_default());
    let roots: HashSet<String> =
        symbols.iter().flat_map(|s| s.calls.iter().map(|c| callee_root(&c.callee).to_string())).collect();
    keep_called(&mut facts, &roots);
    imports.push(facts.into_import());
    (symbols, imports, spans)
}

// ----------------------------------------------------------------------------------------------
// imports

fn dotted(n: Node<'_>, src: &str) -> String {
    txt(n, src).chars().filter(|c| !c.is_whitespace()).collect()
}

fn collect_imports(root: Node<'_>, src: &str) -> Vec<Import> {
    let mut out = Vec::new();
    fn go(n: Node<'_>, src: &str, in_fn: bool, out: &mut Vec<Import>) {
        match n.kind() {
            "import_statement" => {
                let mut c = n.walk();
                for child in n.children_by_field_name("name", &mut c) {
                    let (module, names) = match child.kind() {
                        "aliased_import" => {
                            let m = child.child_by_field_name("name").map(|x| dotted(x, src)).unwrap_or_default();
                            let a =
                                child.child_by_field_name("alias").map(|x| txt(x, src).to_string()).unwrap_or_default();
                            (m, vec![format!("* as {a}")])
                        }
                        _ => (dotted(child, src), Vec::new()),
                    };
                    out.push(Import { module, names, line: line_of(n), top_level: !in_fn, ..Import::default() });
                }
            }
            "import_from_statement" => {
                let module_node = n.child_by_field_name("module_name");
                let module = module_node.map(|m| dotted(m, src)).unwrap_or_default();
                let mut names = Vec::new();
                let mut c = n.walk();
                for child in n.children(&mut c) {
                    let is_module = module_node.is_some_and(|m| m.id() == child.id());
                    match child.kind() {
                        "wildcard_import" => names.push("*".to_string()),
                        "aliased_import" if !is_module => {
                            let o = child.child_by_field_name("name").map(|x| dotted(x, src)).unwrap_or_default();
                            let a =
                                child.child_by_field_name("alias").map(|x| txt(x, src).to_string()).unwrap_or_default();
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
            _ => {
                let inner = in_fn || n.kind() == "function_definition";
                let mut c = n.walk();
                for child in n.children(&mut c) {
                    if child.named_child_count() > 0 || child.kind().ends_with("statement") {
                        go(child, src, inner, out);
                    }
                }
            }
        }
    }
    go(root, src, false, &mut out);
    out
}

// ----------------------------------------------------------------------------------------------
// module scope

fn container_from(n: Node<'_>, src: &str) -> Option<Container> {
    match n.kind() {
        "set" | "set_comprehension" => Some(Container::Set),
        "dictionary" | "dictionary_comprehension" => Some(Container::Dict),
        "list" => Some(if is_tiny_literal_list(n) { Container::Tiny } else { Container::List }),
        "list_comprehension" => Some(Container::List),
        "string" | "concatenated_string" => Some(Container::Str),
        "binary_operator" => is_derived_string(n, src).then_some(Container::Str),
        "call" => {
            let f = n.child_by_field_name("function")?;
            let name = txt(f, src).rsplit('.').next().unwrap_or("");
            match name {
                "set" | "frozenset" => Some(Container::Set),
                "dict" | "defaultdict" | "Counter" | "OrderedDict" | "ChainMap" => Some(Container::Dict),
                "deque" => Some(Container::Deque),
                "list" | "sorted" | "split" | "splitlines" | "rsplit" => Some(Container::List),
                "str" => Some(Container::Str),
                _ => (is_string_expr(n, src) || is_derived_string(n, src)).then_some(Container::Str),
            }
        }
        _ => None,
    }
}

/// A list written out as one to seven literals (`["a", "b"]`): too small for a search to matter.
fn is_tiny_literal_list(n: Node<'_>) -> bool {
    let mut c = n.walk();
    let items: Vec<Node<'_>> = n.named_children(&mut c).filter(|x| x.kind() != "comment").collect();
    (1..8).contains(&items.len())
        && items.iter().all(|x| {
            matches!(x.kind(), "string" | "concatenated_string" | "integer" | "float" | "true" | "false" | "none")
                || (x.kind() == "unary_operator"
                    && x.named_child(0).is_some_and(|y| matches!(y.kind(), "integer" | "float")))
        })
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
            let mut c = n.walk();
            for ch in n.named_children(&mut c) {
                target_names(ch, src, out);
            }
        }
        _ => {}
    }
}

fn string_items(n: Node<'_>, src: &str, out: &mut Vec<String>) {
    let mut c = n.walk();
    for ch in n.named_children(&mut c) {
        if ch.kind() == "string" {
            let mut cc = ch.walk();
            let text: String =
                ch.children(&mut cc).filter(|x| x.kind() == "string_content").map(|x| txt(x, src)).collect();
            out.push(text);
        }
    }
}

/// Root identifier of `a.b[c].d` style chains.
fn chain_root<'t>(mut n: Node<'t>) -> Option<Node<'t>> {
    loop {
        match n.kind() {
            "identifier" => return Some(n),
            "attribute" => n = n.child_by_field_name("object")?,
            "subscript" => n = n.child_by_field_name("value")?,
            "call" => n = n.child_by_field_name("function")?,
            "parenthesized_expression" => n = n.named_child(0)?,
            _ => return None,
        }
    }
}

fn find_with_aliases(n: Node<'_>, src: &str, out: &mut Vec<String>) {
    let mut c = n.walk();
    for ch in n.named_children(&mut c) {
        match ch.kind() {
            "with_clause" | "with_item" => find_with_aliases(ch, src, out),
            "as_pattern" => {
                if let Some(a) = ch.child_by_field_name("alias") {
                    target_names(a, src, out);
                }
            }
            _ => {}
        }
    }
}

/// Mutating method calls on a module-level name, found anywhere in an expression.
fn module_calls(n: Node<'_>, src: &str, m: &mut ModuleInfo) {
    if matches!(n.kind(), "lambda" | "function_definition" | "class_definition") {
        return;
    }
    if n.kind() == "call"
        && let Some(f) = n.child_by_field_name("function").filter(|f| f.kind() == "attribute")
    {
        let attr = f.child_by_field_name("attribute").map(|a| txt(a, src)).unwrap_or("");
        if MUTATING.contains(&attr)
            && let Some(r) = f.child_by_field_name("object").and_then(chain_root)
        {
            m.mutated.insert(txt(r, src).to_string());
        }
    }
    let mut c = n.walk();
    for ch in n.named_children(&mut c) {
        module_calls(ch, src, m);
    }
}

fn module_stmt(n: Node<'_>, src: &str, m: &mut ModuleInfo) {
    match n.kind() {
        "function_definition"
        | "class_definition"
        | "decorated_definition"
        | "import_statement"
        | "import_from_statement"
        | "future_import_statement" => {}
        "assignment" => {
            let left = n.child_by_field_name("left");
            let right = n.child_by_field_name("right");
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
                    if let Some(c) = right.and_then(|r| container_from(r, src)) {
                        m.containers.insert(name.clone(), c);
                    }
                    if let Some(c) = n.child_by_field_name("type").and_then(|t| container_from_annotation(txt(t, src)))
                    {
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
                    && let Some(r) = chain_root(l)
                {
                    m.mutated.insert(txt(r, src).to_string());
                }
            }
            if let Some(r) = right {
                if r.kind() == "assignment" {
                    module_stmt(r, src, m);
                }
                module_calls(r, src, m);
            }
        }
        "augmented_assignment" => {
            if let Some(l) = n.child_by_field_name("left") {
                if l.kind() == "identifier" {
                    let name = txt(l, src).to_string();
                    if name == "__all__"
                        && let Some(r) = n.child_by_field_name("right")
                    {
                        let mut list = Vec::new();
                        string_items(r, src, &mut list);
                        m.all.get_or_insert_with(Vec::new).extend(list);
                    }
                    m.mutated.insert(name.clone());
                    m.vars.insert(name);
                } else if let Some(r) = chain_root(l) {
                    m.mutated.insert(txt(r, src).to_string());
                }
            }
        }
        "expression_statement" => {
            let mut c = n.walk();
            for ch in n.named_children(&mut c) {
                if matches!(ch.kind(), "assignment" | "augmented_assignment") {
                    module_stmt(ch, src, m);
                } else {
                    module_calls(ch, src, m);
                }
            }
        }
        "for_statement" => {
            if let Some(l) = n.child_by_field_name("left") {
                let mut names = Vec::new();
                target_names(l, src, &mut names);
                m.vars.extend(names);
            }
            let mut c = n.walk();
            for ch in n.named_children(&mut c) {
                module_stmt(ch, src, m);
            }
        }
        "with_statement" => {
            let mut names = Vec::new();
            find_with_aliases(n, src, &mut names);
            m.vars.extend(names);
            let mut c = n.walk();
            for ch in n.named_children(&mut c) {
                module_stmt(ch, src, m);
            }
        }
        _ => {
            let mut c = n.walk();
            for ch in n.named_children(&mut c) {
                module_stmt(ch, src, m);
            }
        }
    }
}

fn scan_module(root: Node<'_>, src: &str) -> ModuleInfo {
    let mut m = ModuleInfo::default();
    let mut c = root.walk();
    for ch in root.named_children(&mut c) {
        module_stmt(ch, src, &mut m);
    }
    m
}

// ----------------------------------------------------------------------------------------------
// symbols

struct Walker<'a> {
    src: &'a str,
    aliases: &'a Aliases,
    module: &'a ModuleInfo,
    db_module: bool,
    symbols: Vec<Symbol>,
    written_globals: HashSet<String>,
    facts: Facts,
    spans: Vec<FnSpan>,
}

fn decorator_texts(decorated: Option<Node<'_>>, src: &str) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(d) = decorated {
        let mut c = d.walk();
        for ch in d.children(&mut c) {
            if ch.kind() == "decorator" {
                out.push(one_line(txt(ch, src).trim_start_matches('@'), 120));
            }
        }
    }
    out
}

/// The base classes written in `class X(A, pkg.B, Generic[T], metaclass=M)`: plain dotted names only.
fn class_bases(def: Node<'_>, src: &str) -> Vec<String> {
    let Some(list) = def.child_by_field_name("superclasses") else { return Vec::new() };
    let mut out = Vec::new();
    let mut c = list.walk();
    for ch in list.named_children(&mut c) {
        let node = if ch.kind() == "subscript" { ch.child_by_field_name("value").unwrap_or(ch) } else { ch };
        if is_plain_path(node) {
            out.push(callee_text(node, src));
        }
    }
    out
}

/// Every name the parameter list binds, whatever its shape (annotations and defaults are not names).
fn all_param_names(params: Option<Node<'_>>, src: &str) -> Vec<String> {
    let Some(p) = params else { return Vec::new() };
    let mut out = Vec::new();
    let mut c = p.walk();
    for ch in p.named_children(&mut c) {
        let name = match ch.kind() {
            "identifier" => Some(ch),
            "typed_parameter" => {
                let mut cc = ch.walk();
                let inner = ch.named_children(&mut cc).find(|x| x.kind() != "type");
                inner.map(|i| if i.kind() == "identifier" { i } else { i.named_child(0).unwrap_or(i) })
            }
            "default_parameter" | "typed_default_parameter" => ch.child_by_field_name("name"),
            "list_splat_pattern" | "dictionary_splat_pattern" => ch.named_child(0),
            _ => None,
        };
        if let Some(n) = name.filter(|n| n.kind() == "identifier") {
            out.push(txt(n, src).to_string());
        }
    }
    out
}

fn parse_params(params: Option<Node<'_>>, src: &str, skip_first: bool) -> Vec<Param> {
    let Some(p) = params else { return Vec::new() };
    let mut out = Vec::new();
    let mut keyword_only = false;
    let mut first = true;
    let mut c = p.walk();
    for ch in p.named_children(&mut c) {
        let mut param = Param::default();
        match ch.kind() {
            "identifier" => param.name = txt(ch, src).to_string(),
            "typed_parameter" => {
                let mut cc = ch.walk();
                let inner = ch.named_children(&mut cc).find(|x| x.kind() != "type");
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
                param.type_hint = ch.child_by_field_name("type").map(|t| one_line(txt(t, src), 120));
            }
            "default_parameter" | "typed_default_parameter" => {
                param.name = ch.child_by_field_name("name").map(|x| txt(x, src).to_string()).unwrap_or_default();
                param.type_hint = ch.child_by_field_name("type").map(|t| one_line(txt(t, src), 120));
                param.default = ch.child_by_field_name("value").map(|v| one_line(txt(v, src), 120));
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
fn first_param_name(params: Option<Node<'_>>, src: &str) -> Option<String> {
    let f = params?.named_child(0)?;
    match f.kind() {
        "identifier" => Some(txt(f, src).to_string()),
        "typed_parameter" | "default_parameter" | "typed_default_parameter" => {
            let n = f.child_by_field_name("name").or_else(|| f.named_child(0))?;
            (n.kind() == "identifier").then(|| txt(n, src).to_string())
        }
        _ => None,
    }
}

impl Walker<'_> {
    fn collect(&mut self, n: Node<'_>, scope: &Scope) {
        let mut c = n.walk();
        for child in n.children(&mut c) {
            match child.kind() {
                "decorated_definition" => {
                    if let Some(def) = child.child_by_field_name("definition") {
                        self.definition(def, Some(child), scope);
                    }
                }
                "function_definition" | "class_definition" => self.definition(child, None, scope),
                _ if child.named_child_count() > 0 => self.collect(child, scope),
                _ => {}
            }
        }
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
        let bases = class_bases(def, self.src);
        if !bases.is_empty() {
            self.facts.bases.push((qualified.to_string(), bases));
        }
        if let Some(body) = def.child_by_field_name("body") {
            let inner = Scope {
                prefix: format!("{qualified}."),
                in_class: true,
                public: exported,
                top: false,
                self_name: None,
            };
            self.collect(body, &inner);
        }
    }

    fn definition(&mut self, def: Node<'_>, decorated: Option<Node<'_>>, scope: &Scope) {
        let Some(name_node) = def.child_by_field_name("name") else { return };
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
        let params_node = def.child_by_field_name("parameters");
        let params = parse_params(params_node, self.src, skip_first);
        let own_first = first_param_name(params_node, self.src);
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
        let is_async = {
            let mut c = def.walk();
            def.children(&mut c).any(|x| x.kind() == "async")
        };
        let mut sym = Symbol {
            name: qualified.clone(),
            kind,
            line: line_of(def),
            end_line: end_line_of(def),
            params: params.clone(),
            returns: def.child_by_field_name("return_type").map(|t| one_line(txt(t, self.src), 120)),
            is_async,
            exported,
            decorators: decorators.clone(),
            body_hash: body_hash(txt(def, self.src)),
            ..Symbol::default()
        };
        self.spans.push(FnSpan {
            name: qualified.clone(),
            line: sym.line,
            node: def.byte_range(),
            outer: decorated.unwrap_or(def).byte_range(),
        });
        let Some(body) = def.child_by_field_name("body") else {
            self.symbols.push(sym);
            return;
        };
        let mut fs = FnScan::new(self, &params, params_node, self_name.clone(), body);
        fs.walk(body);
        let (scan, effects, written) = fs.finish();
        self.written_globals.extend(written);
        let own: HashSet<&str> = params.iter().map(|p| p.name.as_str()).collect();
        let mut bound: Vec<String> = scan.bound.keys().cloned().collect();
        bound.sort();
        let instances: Vec<(String, String)> = scan
            .instances
            .iter()
            .filter(|(v, _)| scan.bound.get(v) == Some(&1) && !own.contains(v.as_str()))
            .cloned()
            .collect();
        self.facts.scopes.push(ScopeFacts { name: qualified.clone(), bound, instances });
        sym.is_generator = scan.is_generator;
        sym.calls = scan
            .calls
            .iter()
            .map(|c| CallSite {
                callee: c.callee.clone(),
                line: c.line,
                loop_depth: u8::try_from(c.loops.len()).unwrap_or(u8::MAX),
                awaited: c.awaited,
                resolved: None,
            })
            .collect();
        sym.loops = scan
            .loops
            .iter()
            .map(|l| LoopInfo { line: l.line, end_line: l.end_line, depth: l.depth, over: l.over.clone() })
            .collect();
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
        sym.effects = effects;
        self.symbols.push(sym);
        let inner =
            Scope { prefix: format!("{qualified}.<locals>."), in_class: false, public: false, top: false, self_name };
        self.collect(body, &inner);
    }
}

// ----------------------------------------------------------------------------------------------
// one function body

struct FnScan<'w, 'a> {
    w: &'w Walker<'a>,
    self_name: Option<String>,
    params: HashSet<String>,
    locals: HashSet<String>,
    /// The file's import table without the names a parameter or local hides.
    own_aliases: Option<Aliases>,
    declared_global: HashSet<String>,
    file_vars: HashSet<String>,
    /// Local names that stand for a dotted function: `loads = json.loads`.
    paths: HashMap<String, String>,
    scan: Scan,
    effects: Effects,
    stack: Vec<usize>,
    param_assigned: HashSet<String>,
    param_mutations: Vec<(String, String)>,
    written: HashSet<String>,
}

fn collect_idents(n: Node<'_>, src: &str, out: &mut Vec<String>) {
    match n.kind() {
        "identifier" => {
            let t = txt(n, src).to_string();
            if !out.contains(&t) {
                out.push(t);
            }
        }
        "attribute" => {
            if let Some(o) = n.child_by_field_name("object") {
                collect_idents(o, src, out);
            }
        }
        "keyword_argument" => {
            if let Some(v) = n.child_by_field_name("value") {
                collect_idents(v, src, out);
            }
        }
        _ => {
            let mut c = n.walk();
            for ch in n.named_children(&mut c) {
                collect_idents(ch, src, out);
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

fn callee_text(n: Node<'_>, src: &str) -> String {
    match n.kind() {
        "identifier" => txt(n, src).to_string(),
        "attribute" => {
            let obj = n.child_by_field_name("object").map(|o| callee_text(o, src)).unwrap_or_default();
            let attr = n.child_by_field_name("attribute").map(|a| txt(a, src)).unwrap_or("");
            format!("{obj}.{attr}")
        }
        "call" => format!("{}()", n.child_by_field_name("function").map(|f| callee_text(f, src)).unwrap_or_default()),
        "subscript" => {
            format!("{}[...]", n.child_by_field_name("value").map(|f| callee_text(f, src)).unwrap_or_default())
        }
        "parenthesized_expression" | "await" => n.named_child(0).map(|x| callee_text(x, src)).unwrap_or_default(),
        "string" | "concatenated_string" => "<str>".to_string(),
        _ => "<expr>".to_string(),
    }
}

fn is_literal(n: Node<'_>) -> bool {
    match n.kind() {
        "integer" | "float" | "true" | "false" | "none" | "ellipsis" => true,
        "string" => {
            let mut c = n.walk();
            !n.children(&mut c).any(|x| x.kind() == "interpolation")
        }
        "concatenated_string" | "tuple" | "list" => {
            let mut c = n.walk();
            n.named_children(&mut c).all(is_literal)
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
    let mut c = slice.walk();
    for ch in slice.children(&mut c) {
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

fn arg_info(n: Node<'_>, src: &str) -> Arg {
    let (value, prefix) = if n.kind() == "keyword_argument" {
        let name = n.child_by_field_name("name").map(|x| txt(x, src)).unwrap_or("");
        (n.child_by_field_name("value").unwrap_or(n), format!("{name}="))
    } else {
        (n, String::new())
    };
    let mut roots = Vec::new();
    collect_idents(value, src, &mut roots);
    Arg {
        text: format!("{prefix}{}", one_line(txt(value, src), 80)),
        literal: is_literal(value),
        is_str: matches!(value.kind(), "string" | "concatenated_string") && is_literal(value),
        int: int_value(value, src),
        roots,
        func: value.kind() == "lambda",
    }
}

fn is_string_expr(n: Node<'_>, src: &str) -> bool {
    match n.kind() {
        "string" | "concatenated_string" => true,
        "call" => n.child_by_field_name("function").is_some_and(|f| {
            txt(f, src) == "str"
                || (f.kind() == "attribute" && f.child_by_field_name("object").is_some_and(|o| o.kind() == "string"))
        }),
        _ => false,
    }
}

/// Methods that give a string (or bytes) back and that lists, sets and dictionaries do not have.
const STRING_METHODS: &[&str] = &[
    "lower",
    "upper",
    "strip",
    "lstrip",
    "rstrip",
    "title",
    "casefold",
    "capitalize",
    "decode",
    "read_text",
    "ljust",
    "rjust",
    "zfill",
    "isoformat",
];

/// A string made from other values: a `+` or `%` with a string in it, or a method that gives one.
fn is_derived_string(n: Node<'_>, src: &str) -> bool {
    match n.kind() {
        "parenthesized_expression" => n.named_child(0).is_some_and(|x| is_derived_string(x, src)),
        "binary_operator" => match n.child_by_field_name("operator").map_or("", |o| o.kind()) {
            "+" => {
                let mut parts = Vec::new();
                plus_operands(n, &mut parts);
                parts.len() > 1 && parts.iter().any(|p| is_string_expr(*p, src))
            }
            "%" => n.child_by_field_name("left").is_some_and(|l| is_string_expr(l, src)),
            _ => false,
        },
        "call" => n.child_by_field_name("function").filter(|f| f.kind() == "attribute").is_some_and(|f| {
            let method = f.child_by_field_name("attribute").map_or("", |a| txt(a, src));
            // `date.replace(day=1)` is not a string; `text.replace("a", "b")` is.
            let text_first = || {
                n.child_by_field_name("arguments")
                    .and_then(|a| a.named_child(0))
                    .is_some_and(|a| matches!(a.kind(), "string" | "concatenated_string"))
            };
            STRING_METHODS.contains(&method) || (method == "replace" && text_first()) || txt(f, src) == "os.path.join"
        }),
        _ => false,
    }
}

/// The values a chain of `+` adds up: `a + b + c` gives `a`, `b` and `c`.
fn plus_operands<'t>(n: Node<'t>, out: &mut Vec<Node<'t>>) {
    if n.kind() == "parenthesized_expression"
        && let Some(x) = n.named_child(0)
    {
        plus_operands(x, out);
    } else if n.kind() == "binary_operator"
        && n.child_by_field_name("operator").is_some_and(|o| o.kind() == "+")
        && let (Some(left), Some(right)) = (n.child_by_field_name("left"), n.child_by_field_name("right"))
    {
        plus_operands(left, out);
        plus_operands(right, out);
    } else {
        out.push(n);
    }
}

/// True when the value is `name` with something added to it: `name + x`, `x + name + y`,
/// `f"{name}x"`, or a choice between such values.
fn grows(n: Node<'_>, src: &str, name: &str) -> bool {
    let is_name = |x: Node<'_>| x.kind() == "identifier" && txt(x, src) == name;
    match n.kind() {
        "parenthesized_expression" => n.named_child(0).is_some_and(|x| grows(x, src, name)),
        "binary_operator" => {
            let mut parts = Vec::new();
            plus_operands(n, &mut parts);
            parts.len() > 1 && parts.into_iter().any(is_name)
        }
        "string" => {
            let mut c = n.walk();
            let placed = n
                .named_children(&mut c)
                .any(|k| k.kind() == "interpolation" && k.child_by_field_name("expression").is_some_and(is_name));
            // `f"{name}"` alone adds nothing.
            placed && txt(n, src).len() > name.len() + 5
        }
        "conditional_expression" => [0, 2].iter().any(|&i| n.named_child(i).is_some_and(|x| grows(x, src, name))),
        _ => false,
    }
}

fn mentions(n: Node<'_>, src: &str, name: &str) -> bool {
    if n.kind() == "identifier" {
        return txt(n, src) == name;
    }
    let mut c = n.walk();
    n.named_children(&mut c).any(|x| mentions(x, src, name))
}

#[derive(Default)]
struct IterInfo {
    over: Option<String>,
    roots: Vec<String>,
    is_range: bool,
    small: bool,
}

fn plain_iter(n: Node<'_>, src: &str) -> IterInfo {
    let mut info = IterInfo { over: Some(txt(n, src).to_string()), ..IterInfo::default() };
    if let Some(r) = chain_root(n) {
        info.roots = vec![txt(r, src).to_string()];
    }
    info
}

fn iter_info(n: Node<'_>, src: &str) -> IterInfo {
    match n.kind() {
        "identifier" => plain_iter(n, src),
        "attribute" if is_plain_path(n) => plain_iter(n, src),
        "call" => {
            let f = n.child_by_field_name("function");
            let arg_nodes: Vec<Node<'_>> = n
                .child_by_field_name("arguments")
                .map(|a| {
                    let mut c = a.walk();
                    a.named_children(&mut c).collect()
                })
                .unwrap_or_default();
            let fname = f.map(|f| txt(f, src)).unwrap_or("");
            let mut info = IterInfo::default();
            match fname {
                "range" => {
                    info.is_range = true;
                    let ints: Vec<Option<i64>> = arg_nodes.iter().map(|a| int_value(*a, src)).collect();
                    info.small = !ints.is_empty() && ints.iter().all(|v| v.is_some_and(|x| (-16..=16).contains(&x)));
                    for a in &arg_nodes {
                        collect_idents(*a, src, &mut info.roots);
                    }
                }
                "enumerate" | "reversed" | "sorted" | "list" | "tuple" | "iter" | "set" | "frozenset" | "zip"
                    if !arg_nodes.is_empty() =>
                {
                    info = iter_info(arg_nodes[0], src);
                    for a in arg_nodes.iter().skip(1) {
                        collect_idents(*a, src, &mut info.roots);
                    }
                }
                _ => {
                    if let Some(f) = f.filter(|f| f.kind() == "attribute" && arg_nodes.is_empty()) {
                        let m = f.child_by_field_name("attribute").map(|a| txt(a, src)).unwrap_or("");
                        if let Some(o) =
                            f.child_by_field_name("object").filter(|_| matches!(m, "items" | "values" | "keys"))
                        {
                            let inner = iter_info(o, src);
                            if inner.over.is_some() {
                                return inner;
                            }
                        }
                    }
                    collect_idents(n, src, &mut info.roots);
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
                    n.child_by_field_name("value").map(|v| iter_info(v, src)).filter(|i| i.over.is_some())
            {
                inner.small = inner.small || small_slice(slice, src);
                return inner;
            }
            let mut info = IterInfo::default();
            collect_idents(n, src, &mut info.roots);
            info
        }
        _ => {
            let mut info = IterInfo::default();
            collect_idents(n, src, &mut info.roots);
            info
        }
    }
}

fn contains_exit(n: Node<'_>) -> bool {
    match n.kind() {
        "break_statement" | "return_statement" => true,
        "function_definition" | "class_definition" | "lambda" => false,
        _ => {
            let mut c = n.walk();
            n.named_children(&mut c).any(contains_exit)
        }
    }
}

fn collect_idents_all(n: Node<'_>, src: &str, out: &mut Vec<String>) {
    if n.kind() == "identifier" {
        out.push(txt(n, src).to_string());
        return;
    }
    let mut c = n.walk();
    for ch in n.named_children(&mut c) {
        if n.kind() == "default_parameter" && n.child_by_field_name("value").is_some_and(|v| v.id() == ch.id()) {
            continue;
        }
        collect_idents_all(ch, src, out);
    }
}

/// The names a function body binds, with how many times, and which of them are imports.
#[derive(Default)]
struct Bindings {
    counts: HashMap<String, u32>,
    imported: HashSet<String>,
    globals: HashSet<String>,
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

fn collect_locals(n: Node<'_>, src: &str, b: &mut Bindings) {
    match n.kind() {
        "function_definition" | "class_definition" => {
            if let Some(nm) = n.child_by_field_name("name") {
                b.bind(txt(nm, src).to_string());
            }
            return;
        }
        "lambda" => {
            if let Some(p) = n.child_by_field_name("parameters") {
                let mut names = Vec::new();
                collect_idents_all(p, src, &mut names);
                b.bind_all(names);
            }
            return;
        }
        "assignment" | "augmented_assignment" | "for_statement" | "for_in_clause" => {
            if let Some(l) = n.child_by_field_name("left") {
                let mut names = Vec::new();
                target_names(l, src, &mut names);
                b.bind_all(names);
            }
        }
        "as_pattern" => {
            if let Some(a) = n.child_by_field_name("alias") {
                let mut names = Vec::new();
                target_names(a, src, &mut names);
                b.bind_all(names);
            }
        }
        "named_expression" => {
            if let Some(nm) = n.child_by_field_name("name") {
                b.bind(txt(nm, src).to_string());
            }
        }
        "import_statement" | "import_from_statement" => {
            let mut c = n.walk();
            for ch in n.children_by_field_name("name", &mut c) {
                let name = if ch.kind() == "aliased_import" {
                    ch.child_by_field_name("alias").map(|a| txt(a, src).to_string())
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
            collect_idents_all(n, src, &mut names);
            b.globals.extend(names);
            return;
        }
        _ => {}
    }
    let mut c = n.walk();
    for ch in n.named_children(&mut c) {
        collect_locals(ch, src, b);
    }
}

/// `self.a` out of `self.a.b.c`.
fn first_self_attr(mut n: Node<'_>, src: &str, self_name: &str) -> Option<String> {
    loop {
        match n.kind() {
            "attribute" => {
                let obj = n.child_by_field_name("object")?;
                if obj.kind() == "identifier" && txt(obj, src) == self_name {
                    let attr = n.child_by_field_name("attribute").map(|a| txt(a, src))?;
                    return Some(format!("{self_name}.{attr}"));
                }
                n = obj;
            }
            "subscript" => n = n.child_by_field_name("value")?,
            "call" => n = n.child_by_field_name("function")?,
            _ => return None,
        }
    }
}

impl<'w, 'a> FnScan<'w, 'a> {
    fn new(
        w: &'w Walker<'a>,
        params: &[Param],
        params_node: Option<Node<'_>>,
        self_name: Option<String>,
        body: Node<'_>,
    ) -> Self {
        let src = w.src;
        let mut bindings = Bindings::default();
        collect_locals(body, src, &mut bindings);
        let own_params = all_param_names(params_node, src);
        let mut hidden: HashSet<String> =
            bindings.counts.keys().filter(|k| !bindings.imported.contains(*k)).cloned().collect();
        hidden.extend(own_params.iter().cloned());
        hidden.extend(self_name.iter().cloned());
        let own_aliases = w.aliases.without(&hidden);
        let mut locals: HashSet<String> = bindings.counts.keys().cloned().collect();
        locals.extend(own_params);
        let declared_global = std::mem::take(&mut bindings.globals);
        for g in &declared_global {
            locals.remove(g);
        }
        let param_names: HashSet<String> =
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
            paths: HashMap::new(),
            scan,
            effects: Effects::default(),
            stack: Vec::new(),
            param_assigned: HashSet::new(),
            param_mutations: Vec::new(),
            written: HashSet::new(),
        }
    }

    fn src(&self) -> &'a str {
        self.w.src
    }

    /// The import table as this function sees it.
    fn aliases(&self) -> &Aliases {
        self.own_aliases.as_ref().unwrap_or(self.w.aliases)
    }

    fn finish(mut self) -> (Scan, Effects, HashSet<String>) {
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

    fn walk_children(&mut self, n: Node<'_>) {
        let mut c = n.walk();
        for ch in n.children(&mut c) {
            if ch.is_named() {
                self.walk(ch);
            }
        }
    }

    fn walk(&mut self, n: Node<'_>) {
        let src = self.src();
        match n.kind() {
            "function_definition" => {
                if let Some(p) = n.child_by_field_name("parameters") {
                    self.walk_defaults_of(p);
                }
            }
            "class_definition" => {
                if let Some(s) = n.child_by_field_name("superclasses") {
                    self.walk(s);
                }
            }
            "decorated_definition" => {
                let mut c = n.walk();
                for ch in n.children(&mut c) {
                    match ch.kind() {
                        "decorator" => self.walk_children(ch),
                        "function_definition" | "class_definition" => self.walk(ch),
                        _ => {}
                    }
                }
            }
            "lambda" => {
                if let Some(p) = n.child_by_field_name("parameters") {
                    self.walk_defaults_of(p);
                }
                if let Some(b) = n.child_by_field_name("body") {
                    self.walk(b);
                }
            }
            "for_statement" => self.for_statement(n),
            "while_statement" => {
                let body = n.child_by_field_name("body");
                let exits = body.is_some_and(contains_exit);
                self.begin_loop(LoopKind::While, n, IterInfo::default(), Vec::new(), exits);
                if let Some(c) = n.child_by_field_name("condition") {
                    self.walk(c);
                }
                if let Some(b) = body {
                    self.walk(b);
                }
                self.stack.pop();
                if let Some(alt) = n.child_by_field_name("alternative") {
                    self.walk(alt);
                }
            }
            "list_comprehension" | "set_comprehension" | "dictionary_comprehension" | "generator_expression" => {
                self.comprehension(n)
            }
            "call" => self.call(n),
            "await" => {
                let source = one_line(txt(n, src), 100);
                self.scan.awaits.push(AwaitFact { line: line_of(n), loops: self.stack.clone(), source });
                self.walk_children(n);
            }
            "yield" => {
                self.scan.is_generator = true;
                self.walk_children(n);
            }
            "return_statement" => {
                if n.named_child_count() > 0 {
                    self.scan.has_return_value = true;
                }
                self.walk_children(n);
            }
            "assignment" => self.assignment(n),
            "augmented_assignment" => self.augmented(n),
            "named_expression" => {
                if let Some(v) = n.child_by_field_name("value") {
                    self.walk(v);
                }
                if let Some(name) = n.child_by_field_name("name") {
                    self.walk_target(name, false);
                }
            }
            "delete_statement" => {
                let mut c = n.walk();
                for ch in n.named_children(&mut c) {
                    if ch.kind() == "expression_list" {
                        let mut cc = ch.walk();
                        for t in ch.named_children(&mut cc) {
                            self.delete_target(t);
                        }
                    } else {
                        self.delete_target(ch);
                    }
                }
            }
            "comparison_operator" => self.comparison(n),
            "with_statement" => self.with_statement(n),
            "keyword_argument" => {
                if let Some(v) = n.child_by_field_name("value") {
                    self.walk(v);
                }
            }
            "attribute" => self.attribute(n, false),
            "identifier" => {
                let name = txt(n, src);
                if !self.scan.idents.contains(name) {
                    self.scan.idents.insert(name.to_string());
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
            _ => self.walk_children(n),
        }
    }

    fn walk_defaults_of(&mut self, params: Node<'_>) {
        let mut c = params.walk();
        for p in params.named_children(&mut c) {
            if matches!(p.kind(), "default_parameter" | "typed_default_parameter")
                && let Some(v) = p.child_by_field_name("value")
            {
                self.walk(v);
            }
        }
    }

    fn for_statement(&mut self, n: Node<'_>) {
        let src = self.src();
        let right = n.child_by_field_name("right");
        let left = n.child_by_field_name("left");
        let body = n.child_by_field_name("body");
        let is_async = {
            let mut c = n.walk();
            n.children(&mut c).any(|x| x.kind() == "async")
        };
        if let Some(r) = right {
            self.walk(r);
        }
        let info = right.map(|r| iter_info(r, src)).unwrap_or_default();
        let mut bound = Vec::new();
        if let Some(l) = left {
            target_names(l, src, &mut bound);
        }
        let exits = is_async || body.is_some_and(contains_exit);
        self.begin_loop(LoopKind::For, n, info, bound, exits);
        if let Some(l) = left {
            self.walk_target(l, false);
        }
        if let Some(b) = body {
            self.walk(b);
        }
        self.stack.pop();
        if let Some(alt) = n.child_by_field_name("alternative") {
            self.walk(alt);
        }
    }

    fn comprehension(&mut self, n: Node<'_>) {
        let src = self.src();
        let base = self.stack.len();
        let mut c = n.walk();
        let clauses: Vec<Node<'_>> =
            n.children(&mut c).filter(|x| matches!(x.kind(), "for_in_clause" | "if_clause")).collect();
        for clause in clauses {
            if clause.kind() == "for_in_clause" {
                let right = clause.child_by_field_name("right");
                let left = clause.child_by_field_name("left");
                if let Some(r) = right {
                    self.walk(r);
                }
                let info = right.map(|r| iter_info(r, src)).unwrap_or_default();
                let mut bound = Vec::new();
                if let Some(l) = left {
                    target_names(l, src, &mut bound);
                }
                self.begin_loop(LoopKind::Comprehension, n, info, bound, false);
                if let Some(l) = left {
                    self.walk_target(l, false);
                }
            } else {
                self.walk_children(clause);
            }
        }
        if let Some(body) = n.child_by_field_name("body") {
            self.walk(body);
        }
        self.stack.truncate(base);
    }

    fn comparison(&mut self, n: Node<'_>) {
        let src = self.src();
        let mut c = n.walk();
        let kids: Vec<Node<'_>> = n.children(&mut c).collect();
        let operands: Vec<Node<'_>> = kids.iter().copied().filter(|k| k.is_named()).collect();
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
                    collection_root: chain_root(*hay).map(|r| txt(r, src).to_string()).unwrap_or_default(),
                    needle_is_str: matches!(needle.kind(), "string" | "concatenated_string"),
                    source: one_line(txt(n, src), 100),
                });
            }
        }
        for o in operands {
            self.walk(o);
        }
    }

    fn is_opener(&self, call: Node<'_>) -> bool {
        let Some(f) = call.child_by_field_name("function") else { return false };
        let written = callee_text(f, self.src());
        let canon = self.aliases().canonical(&written);
        FILE_OPENERS.contains(&canon.as_str()) || written.ends_with(".open")
    }

    fn with_statement(&mut self, n: Node<'_>) {
        let src = self.src();
        let clause = {
            let mut c = n.walk();
            n.children(&mut c).find(|x| x.kind() == "with_clause")
        };
        if let Some(clause) = clause {
            let mut c = clause.walk();
            for item in clause.named_children(&mut c) {
                let Some(value) = item.child_by_field_name("value") else { continue };
                if value.kind() != "as_pattern" {
                    self.walk(value);
                    continue;
                }
                let mut cc = value.walk();
                let expr = value.named_children(&mut cc).find(|x| x.kind() != "as_pattern_target");
                let Some(e) = expr else { continue };
                self.walk(e);
                if let Some(alias) = value.child_by_field_name("alias") {
                    if e.kind() == "call" && self.is_opener(e) {
                        let mut names = Vec::new();
                        target_names(alias, src, &mut names);
                        self.file_vars.extend(names);
                    }
                    self.walk_target(alias, false);
                }
            }
        }
        if let Some(b) = n.child_by_field_name("body") {
            self.walk(b);
        }
    }

    fn assignment(&mut self, n: Node<'_>) {
        let src = self.src();
        let left = n.child_by_field_name("left");
        let right = n.child_by_field_name("right");
        if let Some(r) = right {
            self.walk(r);
        }
        let Some(l) = left else { return };
        if l.kind() == "identifier" {
            let name = txt(l, src).to_string();
            let annotated = n.child_by_field_name("type").and_then(|t| container_from_annotation(txt(t, src)));
            match right {
                Some(r) => self.note_value(&name, r, annotated, line_of(n)),
                None => self.scan.note_container(&name, annotated),
            }
            if let Some(r) = right {
                if r.kind() == "call"
                    && let Some(f) = r.child_by_field_name("function").filter(|f| is_plain_path(*f))
                {
                    self.scan.instances.push((name.clone(), callee_text(f, src)));
                }
                if r.kind() == "call" && self.is_opener(r) {
                    self.file_vars.insert(name.clone());
                }
                if !self.stack.is_empty() && grows(r, src, &name) {
                    self.concat_fact(n, &name);
                }
            }
        }
        self.walk_target(l, false);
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
        // One level of aliasing: `s = seen` holds what `seen` holds.
        let alias = (value.kind() == "identifier").then(|| txt(value, src));
        let aliased = alias.and_then(|a| {
            let module = || self.w.module.containers.get(a).filter(|_| !self.locals.contains(a));
            self.scan.containers.get(a).or_else(module).copied()
        });
        if alias.is_some_and(|a| self.scan.mixed.contains(a)) {
            self.scan.mixed.insert(name.to_string());
        }
        let kind = annotated.or(aliased).or_else(|| container_from(value, src));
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
        if is_string_expr(value, src) {
            self.scan.string_vars.insert(name.to_string(), line);
        } else if is_derived_string(value, src)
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
        ["re.", "os.", "copy.", "json.", "pickle.", "yaml.", "marshal.", "msgpack.", "orjson.", "ujson."]
            .iter()
            .any(|p| full.starts_with(p))
            .then(|| path.clone())
    }

    /// The argument a built-in runs once for each item (`map(f, items)`, `sorted(items, key=f)`),
    /// and the items.
    fn per_item(&self, func: Node<'_>, canon: &str, args: &[Node<'_>]) -> Option<(usize, IterInfo)> {
        let src = self.src();
        let positional = args.iter().filter(|a| a.kind() != "keyword_argument").count();
        let function = |a: Node<'_>| a.kind() == "lambda" || is_plain_path(a);
        if matches!(canon, "map" | "filter" | "functools.reduce") && !self.locals.contains(canon) {
            return (positional >= 2 && function(args[0])).then(|| {
                let mut info = iter_info(args[1], src);
                if canon == "map" {
                    for more in args.iter().skip(2).take(positional - 2) {
                        collect_idents(*more, src, &mut info.roots);
                    }
                }
                (0, info)
            });
        }
        let over = if matches!(canon, "sorted" | "min" | "max") && positional == 1 {
            args.first().copied()
        } else if func.kind() == "attribute"
            && func.child_by_field_name("attribute").is_some_and(|a| txt(a, src) == "sort")
        {
            func.child_by_field_name("object")
        } else {
            None
        }?;
        let key = args.iter().position(|a| {
            a.kind() == "keyword_argument"
                && a.child_by_field_name("name").is_some_and(|k| txt(k, src) == "key")
                && a.child_by_field_name("value").is_some_and(function)
        })?;
        Some((key, iter_info(over, src)))
    }

    /// Walks the function a built-in runs for each item as the body of a loop.
    fn walk_per_item(&mut self, call: Node<'_>, args: &[Node<'_>], index: usize, info: IterInfo, canon: &str) {
        let src = self.src();
        let value = args[index].child_by_field_name("value").unwrap_or(args[index]);
        let params = value.child_by_field_name("parameters");
        let bound = all_param_names(params, src);
        let first = bound.first().cloned();
        self.begin_loop(LoopKind::Comprehension, call, info, bound, false);
        if let Some(l) = self.scan.loops.last_mut() {
            l.kind = LoopKind::Callback;
        }
        if value.kind() != "lambda" {
            self.reference_call(value);
        }
        self.walk(value);
        // `reduce(lambda total, x: total + x, items, "")` builds a string one piece at a time.
        if canon == "functools.reduce"
            && let (Some(total), Some(start), Some(body)) = (first, args.get(2), value.child_by_field_name("body"))
            && (is_string_expr(*start, src)
                || is_derived_string(*start, src)
                || (start.kind() == "identifier" && self.scan.string_vars.contains_key(txt(*start, src))))
            && grows(body, src, &total)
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
        let named = callee_text(n, src);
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

    fn augmented(&mut self, n: Node<'_>) {
        let src = self.src();
        if let Some(r) = n.child_by_field_name("right") {
            self.walk(r);
        }
        let Some(l) = n.child_by_field_name("left") else { return };
        let op = n.child_by_field_name("operator").map_or("", |o| o.kind());
        if op == "+=" && l.kind() == "identifier" && !self.stack.is_empty() {
            self.concat_fact(n, txt(l, src));
        }
        self.walk_target(l, true);
    }

    fn delete_target(&mut self, t: Node<'_>) {
        if matches!(t.kind(), "subscript" | "attribute") {
            self.walk_target(t, false);
        } else {
            self.walk(t);
        }
    }

    /// An assignment target: binds names, and notes what it writes through.
    fn walk_target(&mut self, t: Node<'_>, aug: bool) {
        let src = self.src();
        match t.kind() {
            "identifier" => {
                let name = txt(t, src).to_string();
                self.bind_in_loops(&name);
                if !self.scan.idents.contains(&name) {
                    self.scan.idents.insert(name.clone());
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
                if let Some(obj) = t.child_by_field_name("object") {
                    self.record_write_through(obj, &evidence, aug);
                    self.walk(obj);
                }
            }
            "subscript" => {
                let evidence = one_line(txt(t, src), 60);
                if let Some(base) = t.child_by_field_name("value") {
                    self.record_write_through(base, &evidence, aug);
                    self.walk(base);
                }
                let mut c = t.walk();
                for idx in t.children_by_field_name("subscript", &mut c) {
                    self.walk(idx);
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
                let mut c = t.walk();
                for ch in t.named_children(&mut c) {
                    self.walk_target(ch, aug);
                }
            }
            _ => self.walk(t),
        }
    }

    /// `obj` is what is written through (`self.x = ..`, `p[i] = ..`, `p.append(..)`).
    fn record_write_through(&mut self, obj: Node<'_>, evidence: &str, aug: bool) {
        let src = self.src();
        let Some(root) = chain_root(obj) else { return };
        let root_name = txt(root, src);
        if self.self_name.as_deref() == Some(root_name) {
            let first = first_self_attr(obj, src, root_name).unwrap_or_else(|| evidence.to_string());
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

    fn attribute(&mut self, n: Node<'_>, is_callee: bool) {
        let src = self.src();
        let obj = n.child_by_field_name("object");
        if let Some(o) = obj
            && o.kind() == "identifier"
            && self.self_name.as_deref() == Some(txt(o, src))
        {
            if !is_callee {
                let attr = n.child_by_field_name("attribute").map_or("", |a| txt(a, src));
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
            self.walk(o);
        }
    }

    fn call(&mut self, n: Node<'_>) {
        let src = self.src();
        let Some(func) = n.child_by_field_name("function") else {
            self.walk_children(n);
            return;
        };
        let written = callee_text(func, src);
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
        let mut arg_nodes: Vec<Node<'_>> = Vec::new();
        if let Some(a) = n.child_by_field_name("arguments") {
            if a.kind() == "argument_list" {
                let mut c = a.walk();
                arg_nodes = a.named_children(&mut c).filter(|x| x.kind() != "comment").collect();
            } else {
                arg_nodes.push(a);
            }
        }
        let args: Vec<Arg> = arg_nodes.iter().map(|a| arg_info(*a, src)).collect();
        if func.kind() == "attribute" {
            let attr = func.child_by_field_name("attribute").map_or("", |a| txt(a, src));
            if MUTATING.contains(&attr)
                && let Some(obj) = func.child_by_field_name("object")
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
            && func.child_by_field_name("object").is_some_and(|o| {
                o.kind() == "call"
                    && o.child_by_field_name("arguments").is_some_and(|a| {
                        let mut c = a.walk();
                        a.named_child_count() > 0
                            && a.named_children(&mut c).all(|x| {
                                is_literal(x)
                                    || (x.kind() == "keyword_argument"
                                        && x.child_by_field_name("value").is_some_and(is_literal))
                            })
                    })
            });
        let root =
            written.split(['.', '(', '[']).next().filter(|r| !r.is_empty() && !r.starts_with('<')).map(str::to_string);
        let per_item = self.per_item(func, &canon, &arg_nodes);
        let builtin = canon.clone();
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
            self.attribute(func, true);
        } else {
            self.walk(func);
        }
        let mut per_item = per_item;
        for (i, an) in arg_nodes.iter().enumerate() {
            match per_item.take_if(|(index, _)| *index == i) {
                Some((_, info)) => self.walk_per_item(n, &arg_nodes, i, info, &builtin),
                None => self.walk(*an),
            }
        }
    }
}
