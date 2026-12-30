//! JavaScript and TypeScript (including JSX and TSX): symbols, imports, calls, loops, effects and
//! smells from a tree-sitter parse.

use crate::facts::{Facts, ScopeFacts, callee_root, keep_called};
use crate::model::{Arg, AwaitFact, CallFact, ConcatFact, Container, FnSpan, IoKind, LoopFact, LoopKind, Scan};
use crate::smells::{SymCtx, evaluate};
use crate::tables::{Aliases, classify_js, js_state_name, split_alias};
use crate::text::{body_hash, end_line_of, is_upper_case, line_of, one_line, push_unique, txt, u32_of};
use fa_core::graph::{CallSite, Effects, Import, LoopInfo, Param, Symbol, SymbolKind};
use std::collections::{HashMap, HashSet};
use tree_sitter::Node;

mod volatile;
use volatile::{Bindings, Source};

const MUTATING: &[&str] = &[
    "push",
    "pop",
    "shift",
    "unshift",
    "splice",
    "sort",
    "reverse",
    "fill",
    "set",
    "delete",
    "add",
    "clear",
    "copyWithin",
];

/// Array methods whose callback runs once per element.
const ITERATORS: &[&str] = &[
    "forEach",
    "map",
    "filter",
    "reduce",
    "reduceRight",
    "flatMap",
    "some",
    "every",
    "find",
    "findIndex",
    "findLast",
    "findLastIndex",
];

/// Utility libraries whose iterator functions take the collection first and the callback after it.
const COLLECTION_LIBS: &[&str] = &["_", "R", "$", "lodash", "Ramda"];

/// Extra names such libraries use for "run this once per item".
const LIB_ITERATORS: &[&str] = &["each", "eachRight", "mapValues", "mapKeys", "groupBy", "sortBy", "times"];

/// Iterator names that other APIs share (`repo.find(id)`, `Model.some(...)`): they only count as a
/// loop when the argument is a function.
const AMBIGUOUS_ITERATORS: &[&str] = &["find", "findIndex", "findLast", "findLastIndex", "some", "every"];

/// Global functions that are often passed straight to an iterator (`ids.map(Number)`).
const FUNCTION_GLOBALS: &[&str] =
    &["Boolean", "Number", "String", "parseInt", "parseFloat", "BigInt", "Symbol", "structuredClone"];

/// Built-ins the loop rules care about: passed to an iterator (`lines.map(JSON.parse)`) they run once
/// per item, and a local name may stand for one (`const parse = JSON.parse`).
const COSTLY_BUILTINS: &[&str] = &["JSON.parse", "JSON.stringify", "structuredClone", "RegExp"];

/// Methods that give a string back. Arrays have none of these but `toString` and `toLocaleString`,
/// which give a string as well.
const STRING_METHODS: &[&str] = &[
    "join",
    "toString",
    "toLocaleString",
    "trim",
    "trimStart",
    "trimEnd",
    "toUpperCase",
    "toLowerCase",
    "toLocaleUpperCase",
    "toLocaleLowerCase",
    "padStart",
    "padEnd",
    "repeat",
    "toFixed",
    "toPrecision",
    "toISOString",
    "stringify",
    "charAt",
    "substring",
    "replace",
    "replaceAll",
    "normalize",
];

fn is_function_node(kind: &str) -> bool {
    matches!(kind, "arrow_function" | "function_expression" | "function" | "generator_function")
}

fn last_named(n: Node<'_>) -> Option<Node<'_>> {
    n.named_child(u32_of(n.named_child_count().saturating_sub(1)))
}

/// Looks through TypeScript wrappers and parentheses (`(x as T)`, `x!`, `(x)`).
fn unwrap_expr(mut n: Node<'_>) -> Node<'_> {
    loop {
        let inner = match n.kind() {
            "parenthesized_expression" | "as_expression" | "satisfies_expression" | "non_null_expression" => {
                n.named_child(0)
            }
            "type_assertion" => last_named(n),
            _ => return n,
        };
        match inner {
            Some(c) => n = c,
            None => return n,
        }
    }
}

fn has_token(n: Node<'_>, kind: &str) -> bool {
    let mut c = n.walk();
    n.children(&mut c).any(|x| x.kind() == kind)
}

fn strip_type_colon(t: &str) -> String {
    one_line(t.trim_start().trim_start_matches(':').trim(), 120)
}

fn decorator_texts(n: Node<'_>, src: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut c = n.walk();
    for ch in n.children(&mut c) {
        if ch.kind() == "decorator" {
            out.push(one_line(txt(ch, src).trim_start_matches('@'), 120));
        }
    }
    out
}

// ----------------------------------------------------------------------------------------------
// patterns and parameters

fn pattern_names(n: Node<'_>, src: &str, out: &mut Vec<String>) {
    match n.kind() {
        "identifier" | "shorthand_property_identifier_pattern" => out.push(txt(n, src).to_string()),
        "object_pattern"
        | "array_pattern"
        | "rest_pattern"
        | "pair_pattern"
        | "assignment_pattern"
        | "object_assignment_pattern"
        | "parenthesized_expression" => {
            let mut c = n.walk();
            for ch in n.named_children(&mut c) {
                let is_field = |f: &str| n.child_by_field_name(f).is_some_and(|v| v.id() == ch.id());
                match n.kind() {
                    "pair_pattern" if !is_field("value") => {}
                    "assignment_pattern" | "object_assignment_pattern" if !is_field("left") => {}
                    _ => pattern_names(ch, src, out),
                }
            }
        }
        _ => {}
    }
}

fn parse_params(fnode: Node<'_>, src: &str) -> Vec<Param> {
    let mut out = Vec::new();
    if let Some(single) = fnode.child_by_field_name("parameter") {
        out.push(Param { name: txt(single, src).to_string(), ..Param::default() });
        return out;
    }
    let Some(p) = fnode.child_by_field_name("parameters") else { return out };
    let mut c = p.walk();
    for ch in p.named_children(&mut c) {
        let mut param = Param::default();
        let pattern = match ch.kind() {
            "required_parameter" | "optional_parameter" => {
                param.type_hint = ch.child_by_field_name("type").map(|t| strip_type_colon(txt(t, src)));
                param.default = ch.child_by_field_name("value").map(|v| one_line(txt(v, src), 120));
                ch.child_by_field_name("pattern")
            }
            "assignment_pattern" => {
                param.default = ch.child_by_field_name("right").map(|v| one_line(txt(v, src), 120));
                ch.child_by_field_name("left")
            }
            "comment" => continue,
            _ => Some(ch),
        };
        let Some(pat) = pattern else { continue };
        match pat.kind() {
            "rest_pattern" => {
                param.variadic = true;
                param.name = pat.named_child(0).map(|x| txt(x, src).to_string()).unwrap_or_default();
            }
            "this" => continue,
            "identifier" => param.name = txt(pat, src).to_string(),
            _ => param.name = one_line(txt(pat, src), 60),
        }
        if !param.name.is_empty() && param.name != "this" {
            out.push(param);
        }
    }
    out
}

fn param_local_names(fnode: Node<'_>, src: &str, out: &mut Vec<String>) {
    if let Some(single) = fnode.child_by_field_name("parameter") {
        pattern_names(single, src, out);
    }
    let Some(p) = fnode.child_by_field_name("parameters") else { return };
    let mut c = p.walk();
    for ch in p.named_children(&mut c) {
        match ch.kind() {
            "required_parameter" | "optional_parameter" => {
                if let Some(pat) = ch.child_by_field_name("pattern") {
                    pattern_names(pat, src, out);
                }
            }
            _ => pattern_names(ch, src, out),
        }
    }
}

// ----------------------------------------------------------------------------------------------
// expressions

fn callee_text(n: Node<'_>, src: &str) -> String {
    match n.kind() {
        "identifier" | "this" | "super" | "property_identifier" => txt(n, src).to_string(),
        "member_expression" => {
            let obj = n.child_by_field_name("object").map(|o| callee_text(o, src)).unwrap_or_default();
            let prop = n.child_by_field_name("property").map_or("", |p| txt(p, src));
            format!("{obj}.{prop}")
        }
        "call_expression" => {
            format!("{}()", n.child_by_field_name("function").map(|f| callee_text(f, src)).unwrap_or_default())
        }
        "new_expression" => {
            format!("new {}", n.child_by_field_name("constructor").map(|f| callee_text(f, src)).unwrap_or_default())
        }
        "subscript_expression" => {
            format!("{}[...]", n.child_by_field_name("object").map(|f| callee_text(f, src)).unwrap_or_default())
        }
        "parenthesized_expression"
        | "await_expression"
        | "non_null_expression"
        | "as_expression"
        | "satisfies_expression" => n.named_child(0).map(|x| callee_text(x, src)).unwrap_or_default(),
        "string" | "template_string" => "<str>".to_string(),
        "array" => "<array>".to_string(),
        "object" => "<object>".to_string(),
        "number" => "<num>".to_string(),
        "regex" => "<regex>".to_string(),
        _ => "<expr>".to_string(),
    }
}

fn is_plain_path(n: Node<'_>) -> bool {
    match n.kind() {
        "identifier" | "this" => true,
        "member_expression" => n.child_by_field_name("object").is_some_and(is_plain_path),
        "non_null_expression" => n.named_child(0).is_some_and(is_plain_path),
        _ => false,
    }
}

fn chain_root<'t>(mut n: Node<'t>) -> Option<Node<'t>> {
    loop {
        match n.kind() {
            "identifier" | "this" => return Some(n),
            "member_expression" | "subscript_expression" => n = n.child_by_field_name("object")?,
            "call_expression" => n = n.child_by_field_name("function")?,
            "parenthesized_expression" | "non_null_expression" | "as_expression" | "await_expression" => {
                n = n.named_child(0)?
            }
            _ => return None,
        }
    }
}

fn is_literal(n: Node<'_>, src: &str) -> bool {
    match n.kind() {
        "number" | "true" | "false" | "null" | "regex" | "undefined" | "string" => true,
        "template_string" => {
            let mut c = n.walk();
            !n.children(&mut c).any(|x| x.kind() == "template_substitution")
        }
        "identifier" => txt(n, src) == "undefined",
        "unary_expression" => n.child_by_field_name("argument").is_some_and(|a| is_literal(a, src)),
        "parenthesized_expression" | "as_expression" | "non_null_expression" => {
            n.named_child(0).is_some_and(|a| is_literal(a, src))
        }
        "array" => {
            let mut c = n.walk();
            n.named_children(&mut c).all(|x| is_literal(x, src))
        }
        _ => false,
    }
}

fn int_value(n: Node<'_>, src: &str) -> Option<i64> {
    match n.kind() {
        "number" => txt(n, src).replace('_', "").parse().ok(),
        "unary_expression" => {
            let v = int_value(n.child_by_field_name("argument")?, src)?;
            txt(n, src).trim_start().starts_with('-').then_some(-v)
        }
        _ => None,
    }
}

fn collect_idents(n: Node<'_>, src: &str, out: &mut Vec<String>) {
    match n.kind() {
        "identifier" | "shorthand_property_identifier" => {
            let t = txt(n, src).to_string();
            if !out.contains(&t) {
                out.push(t);
            }
        }
        "this" | "type_annotation" | "type_arguments" => {}
        "member_expression" => {
            if let Some(o) = n.child_by_field_name("object") {
                collect_idents(o, src, out);
            }
        }
        "pair" => {
            if let Some(v) = n.child_by_field_name("value") {
                collect_idents(v, src, out);
            }
        }
        k if is_function_node(k) => {}
        _ => {
            let mut c = n.walk();
            for ch in n.named_children(&mut c) {
                collect_idents(ch, src, out);
            }
        }
    }
}

fn arg_info(n: Node<'_>, src: &str) -> Arg {
    let mut roots = Vec::new();
    collect_idents(n, src, &mut roots);
    Arg {
        text: one_line(txt(n, src), 80),
        literal: is_literal(n, src),
        is_str: n.kind() == "string" || (n.kind() == "template_string" && is_literal(n, src)),
        int: int_value(n, src),
        roots,
        func: is_function_node(unwrap_expr(n).kind()),
    }
}

fn container_from(n: Node<'_>, src: &str) -> Option<Container> {
    let n = unwrap_expr(n);
    match n.kind() {
        "new_expression" => match n.child_by_field_name("constructor").map(|c| txt(c, src))? {
            "Set" | "WeakSet" => Some(Container::Set),
            "Map" | "WeakMap" => Some(Container::Dict),
            "Array" => Some(Container::List),
            _ => None,
        },
        "object" => Some(Container::Dict),
        "array" => Some(if is_tiny_literal_array(n) { Container::Tiny } else { Container::List }),
        "string" | "template_string" => Some(Container::Str),
        "call_expression" => {
            let callee = txt(n.child_by_field_name("function")?, src);
            match callee {
                "String" => Some(Container::Str),
                "Array.from" | "Array.of" | "Object.keys" | "Object.values" | "Object.entries" => Some(Container::List),
                "Object.create" | "Object.fromEntries" => Some(Container::Dict),
                _ => {
                    let member = callee.rsplit_once('.').map(|(_, m)| m);
                    if member.is_some_and(|m| STRING_METHODS.contains(&m)) {
                        return Some(Container::Str);
                    }
                    matches!(member, Some("map" | "filter" | "flatMap" | "split")).then_some(Container::List)
                }
            }
        }
        "binary_expression" => is_derived_string(n, src).then_some(Container::Str),
        _ => None,
    }
}

/// An array written out as one to seven literals (`["a", "b"]`): too small for a search to matter.
fn is_tiny_literal_array(n: Node<'_>) -> bool {
    let mut c = n.walk();
    let items: Vec<Node<'_>> = n.named_children(&mut c).filter(|x| x.kind() != "comment").collect();
    (1..8).contains(&items.len())
        && items.iter().all(|x| {
            matches!(x.kind(), "string" | "number" | "true" | "false" | "null")
                || (x.kind() == "unary_expression"
                    && x.child_by_field_name("argument").is_some_and(|y| y.kind() == "number"))
        })
}

/// The arguments of `x.slice(..)` take a few items whatever `x` holds: a small whole number as the
/// end (`slice(0, 2)`) or one small negative start (`slice(-3)`). `slice(1)` still walks the rest.
fn small_slice_args(args: &[Node<'_>], src: &str) -> bool {
    let small = |n: Node<'_>| int_value(n, src).filter(|v| (-16..=16).contains(v));
    match args {
        [only] => small(*only).is_some_and(|v| v < 0),
        [start, stop] => small(*start).is_some() && small(*stop).is_some(),
        _ => false,
    }
}

fn is_string_expr(n: Node<'_>, src: &str) -> bool {
    let n = unwrap_expr(n);
    match n.kind() {
        "string" | "template_string" => true,
        "call_expression" => n.child_by_field_name("function").is_some_and(|f| txt(f, src) == "String"),
        _ => false,
    }
}

/// A string made from other values: a `+` chain with a string in it, or a method that gives one.
fn is_derived_string(n: Node<'_>, src: &str) -> bool {
    let n = unwrap_expr(n);
    match n.kind() {
        "binary_expression" => {
            let mut parts = Vec::new();
            plus_operands(n, &mut parts);
            parts.len() > 1 && parts.iter().any(|p| is_string_expr(*p, src))
        }
        "call_expression" => n
            .child_by_field_name("function")
            .map(unwrap_expr)
            .filter(|f| f.kind() == "member_expression")
            .and_then(|f| f.child_by_field_name("property"))
            .is_some_and(|p| STRING_METHODS.contains(&txt(p, src))),
        _ => false,
    }
}

/// The values a chain of `+` adds up: `a + b + c` gives `a`, `b` and `c`.
fn plus_operands<'t>(n: Node<'t>, out: &mut Vec<Node<'t>>) {
    let n = unwrap_expr(n);
    if n.kind() == "binary_expression"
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
/// `` `${name}x` ``, `name.concat(x)`, or a choice between such values.
fn grows(n: Node<'_>, src: &str, name: &str) -> bool {
    let n = unwrap_expr(n);
    let is_name = |x: Node<'_>| {
        let x = unwrap_expr(x);
        x.kind() == "identifier" && txt(x, src) == name
    };
    match n.kind() {
        "binary_expression" => {
            let mut parts = Vec::new();
            plus_operands(n, &mut parts);
            parts.len() > 1 && parts.into_iter().any(is_name)
        }
        "template_string" => {
            let mut c = n.walk();
            let kids: Vec<Node<'_>> = n.named_children(&mut c).collect();
            kids.iter().any(|k| k.kind() == "template_substitution" && k.named_child(0).is_some_and(is_name))
                && !(kids.len() == 1 && txt(n, src).len() == name.len() + 5)
        }
        "call_expression" => n.child_by_field_name("function").map(unwrap_expr).is_some_and(|f| {
            f.kind() == "member_expression"
                && f.child_by_field_name("object").is_some_and(is_name)
                && f.child_by_field_name("property").is_some_and(|p| txt(p, src) == "concat")
        }),
        "ternary_expression" => {
            ["consequence", "alternative"].iter().any(|f| n.child_by_field_name(f).is_some_and(|x| grows(x, src, name)))
        }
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

/// The values the function returns, without those of the functions inside it.
fn returned_values<'t>(n: Node<'t>, out: &mut Vec<Node<'t>>) {
    if is_function_node(n.kind()) || n.kind() == "function_declaration" {
        return;
    }
    if n.kind() == "return_statement" {
        out.extend(n.named_child(0));
        return;
    }
    let mut c = n.walk();
    for x in n.named_children(&mut c) {
        returned_values(x, out);
    }
}

#[derive(Default)]
struct IterInfo {
    over: Option<String>,
    roots: Vec<String>,
    is_range: bool,
    small: bool,
}

fn plain_iter(n: Node<'_>, src: &str) -> IterInfo {
    let mut info = IterInfo { over: Some(callee_text(n, src)), ..IterInfo::default() };
    if let Some(r) = chain_root(n) {
        info.roots = vec![txt(r, src).to_string()];
    }
    info
}

fn iter_info(n: Node<'_>, src: &str) -> IterInfo {
    let n = unwrap_expr(n);
    if is_plain_path(n) {
        return plain_iter(n, src);
    }
    if n.kind() == "call_expression"
        && let Some(f) = n.child_by_field_name("function")
    {
        let callee = callee_text(f, src);
        let args: Vec<Node<'_>> = n
            .child_by_field_name("arguments")
            .map(|a| {
                let mut c = a.walk();
                a.named_children(&mut c).collect()
            })
            .unwrap_or_default();
        if matches!(callee.as_str(), "Object.keys" | "Object.values" | "Object.entries" | "Array.from")
            && args.len() == 1
        {
            let inner = iter_info(args[0], src);
            if inner.over.is_some() {
                return inner;
            }
        }
        if f.kind() == "member_expression" {
            let m = f.child_by_field_name("property").map_or("", |p| txt(p, src));
            // `x.entries()`, `x.slice(n)`: a view of `x`. The bounds of a slice only say how much of
            // it, so they are not part of where the collection comes from. A slice of a few items
            // (`x.slice(0, 2)`) is still named, but it is not a pass over `x`.
            if (args.is_empty() && matches!(m, "entries" | "keys" | "values")) || m == "slice" {
                let inner = f.child_by_field_name("object").map(|o| iter_info(o, src));
                if let Some(mut inner) = inner.filter(|i| i.over.is_some()) {
                    inner.small = inner.small || (m == "slice" && small_slice_args(&args, src));
                    return inner;
                }
            }
        }
    }
    if n.kind() == "array" {
        // `[...x]`: a copy of `x`.
        let mut c = n.walk();
        let parts: Vec<Node<'_>> = n.named_children(&mut c).filter(|x| x.kind() != "comment").collect();
        if let [only] = parts.as_slice()
            && only.kind() == "spread_element"
            && let Some(inner) = only.named_child(0).map(|v| iter_info(v, src)).filter(|i| i.over.is_some())
        {
            return inner;
        }
    }
    let mut info = IterInfo::default();
    collect_idents(n, src, &mut info.roots);
    info
}

// ----------------------------------------------------------------------------------------------
// imports and exports

/// The text of a string literal node, without its quotes.
fn string_value(n: Node<'_>, src: &str) -> Option<String> {
    if n.kind() != "string" {
        return None;
    }
    Some(txt(n, src).trim_matches(|c| c == '"' || c == '\'' || c == '`').to_string())
}

fn is_type_only(n: Node<'_>, src: &str) -> bool {
    // The grammar distinguishes a type modifier from an identifier named
    // `type`, even with comments between the keywords. In `export type *`
    // this parser version reports the modifier as an error node.
    let mut c = n.walk();
    n.children(&mut c).any(|x| x.kind() == "type" || (x.is_error() && txt(x, src).trim() == "type"))
}

fn require_call<'t>(n: Node<'t>, src: &str) -> Option<(String, Node<'t>)> {
    let n = unwrap_expr(n);
    if n.kind() != "call_expression" {
        return None;
    }
    let f = n.child_by_field_name("function")?;
    if f.kind() != "identifier" || txt(f, src) != "require" {
        return None;
    }
    let first = n.child_by_field_name("arguments")?.named_child(0)?;
    Some((string_value(first, src)?, n))
}

#[derive(Default)]
struct ImportScan {
    out: Vec<Import>,
    type_lines: Vec<u32>,
    /// local name -> (module, original name), for `import {a} from 'x'; export {a}`.
    bound: HashMap<String, (String, String)>,
    local_exports: Vec<(String, String, u32)>,
    local_default: Option<String>,
}

impl ImportScan {
    fn bind(&mut self, local: &str, module: &str, orig: &str) {
        self.bound.insert(local.to_string(), (module.to_string(), orig.to_string()));
    }

    fn import_statement(&mut self, n: Node<'_>, src: &str, in_fn: bool) {
        let Some(module) = n.child_by_field_name("source").and_then(|s| string_value(s, src)) else {
            // `import x = require("m")`
            let mut c = n.walk();
            for ch in n.children(&mut c) {
                if ch.kind() == "import_require_clause" {
                    let id = ch.named_child(0).map(|x| txt(x, src).to_string()).unwrap_or_default();
                    let mut cc = ch.walk();
                    let m = ch.named_children(&mut cc).find_map(|x| string_value(x, src)).unwrap_or_default();
                    self.out.push(Import {
                        module: m,
                        names: vec![format!("* as {id}")],
                        line: line_of(n),
                        top_level: !in_fn,
                        ..Import::default()
                    });
                }
            }
            return;
        };
        if is_type_only(n, src) {
            self.type_lines.push(line_of(n));
            return;
        }
        let mut names: Vec<String> = Vec::new();
        let mut c = n.walk();
        if let Some(clause) = n.children(&mut c).find(|x| x.kind() == "import_clause") {
            let mut cc = clause.walk();
            for part in clause.named_children(&mut cc) {
                match part.kind() {
                    "identifier" => {
                        let local = txt(part, src).to_string();
                        self.bind(&local, &module, "default");
                        names.push(format!("default as {local}"));
                    }
                    "namespace_import" => {
                        let local = part.named_child(0).map(|x| txt(x, src).to_string()).unwrap_or_default();
                        self.bind(&local, &module, "*");
                        names.push(format!("* as {local}"));
                    }
                    "named_imports" => {
                        let mut ccc = part.walk();
                        for spec in part.named_children(&mut ccc) {
                            if spec.kind() != "import_specifier" || is_type_only(spec, src) {
                                continue;
                            }
                            let orig =
                                spec.child_by_field_name("name").map(|x| txt(x, src).to_string()).unwrap_or_default();
                            match spec.child_by_field_name("alias") {
                                Some(a) => {
                                    let local = txt(a, src).to_string();
                                    self.bind(&local, &module, &orig);
                                    names.push(format!("{orig} as {local}"));
                                }
                                None => {
                                    self.bind(&orig, &module, &orig);
                                    names.push(orig);
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
            if names.is_empty() {
                self.type_lines.push(line_of(n));
                return;
            }
        }
        self.out.push(Import { module, names, line: line_of(n), top_level: !in_fn, ..Import::default() });
    }

    fn export_statement(&mut self, n: Node<'_>, src: &str, in_fn: bool) -> bool {
        if let Some(module) = n.child_by_field_name("source").and_then(|s| string_value(s, src)) {
            if is_type_only(n, src) {
                return true;
            }
            let mut names: Vec<String> = Vec::new();
            let mut types = false;
            let mut c = n.walk();
            for ch in n.children(&mut c) {
                match ch.kind() {
                    "export_clause" => {
                        let mut cc = ch.walk();
                        for spec in ch.named_children(&mut cc) {
                            if spec.kind() != "export_specifier" {
                                continue;
                            }
                            if has_token(spec, "type") {
                                types = true;
                                continue;
                            }
                            let orig =
                                spec.child_by_field_name("name").map(|x| txt(x, src).to_string()).unwrap_or_default();
                            match spec.child_by_field_name("alias") {
                                Some(a) => names.push(format!("export {orig} as {}", txt(a, src))),
                                None => names.push(format!("export {orig}")),
                            }
                        }
                    }
                    "namespace_export" => {
                        let a = ch.named_child(0).map(|x| txt(x, src).to_string()).unwrap_or_default();
                        names.push(format!("export * as {a}"));
                    }
                    _ => {}
                }
            }
            if names.is_empty() && types {
                return true;
            }
            if names.is_empty() && has_token(n, "*") {
                names.push("export *".into());
            }
            self.out.push(Import { module, names, line: line_of(n), top_level: !in_fn, ..Import::default() });
            return true;
        }
        // A named default declaration or `export default f` exposes the
        // spelling "default" only, unless f also has a named export.
        if has_token(n, "default") && n.parent().is_some_and(|p| p.kind() == "program") {
            let local = n
                .child_by_field_name("declaration")
                .and_then(|decl| decl.child_by_field_name("name"))
                .or_else(|| n.child_by_field_name("value").map(unwrap_expr).filter(|v| v.kind() == "identifier"));
            self.local_default = local.map(|v| txt(v, src).to_owned());
        }
        let mut c = n.walk();
        for ch in n.children(&mut c) {
            if ch.kind() == "export_clause"
                && !is_type_only(n, src)
                && n.parent().is_some_and(|p| p.kind() == "program")
            {
                let mut cc = ch.walk();
                for spec in ch.named_children(&mut cc) {
                    if spec.kind() != "export_specifier" || has_token(spec, "type") {
                        continue;
                    }
                    let orig = spec.child_by_field_name("name").map(|x| txt(x, src).to_string()).unwrap_or_default();
                    let exported =
                        spec.child_by_field_name("alias").map_or_else(|| orig.clone(), |a| txt(a, src).to_string());
                    self.local_exports.push((orig, exported, line_of(n)));
                }
            }
        }
        false
    }

    fn declarator(&mut self, n: Node<'_>, src: &str, in_fn: bool) -> bool {
        let (Some(name), Some(value)) = (n.child_by_field_name("name"), n.child_by_field_name("value")) else {
            return false;
        };
        // const x = require('m').prop  /  const x = require('m')
        let v = unwrap_expr(value);
        let (call, prop) = if v.kind() == "member_expression" {
            (v.child_by_field_name("object"), v.child_by_field_name("property").map(|p| txt(p, src).to_string()))
        } else {
            (Some(v), None)
        };
        let Some((module, _)) = call.and_then(|c| require_call(c, src)) else { return false };
        let mut names = Vec::new();
        match name.kind() {
            "identifier" => {
                let local = txt(name, src).to_string();
                match &prop {
                    Some(p) => {
                        self.bind(&local, &module, p);
                        names.push(if *p == local { p.clone() } else { format!("{p} as {local}") });
                    }
                    None => {
                        self.bind(&local, &module, "*");
                        names.push(format!("* as {local}"));
                    }
                }
            }
            "object_pattern" => {
                let mut c = name.walk();
                for part in name.named_children(&mut c) {
                    match part.kind() {
                        "shorthand_property_identifier_pattern" => {
                            let t = txt(part, src).to_string();
                            self.bind(&t, &module, &t);
                            names.push(t);
                        }
                        "pair_pattern" => {
                            let key =
                                part.child_by_field_name("key").map(|k| txt(k, src).to_string()).unwrap_or_default();
                            let local =
                                part.child_by_field_name("value").map(|v| txt(v, src).to_string()).unwrap_or_default();
                            self.bind(&local, &module, &key);
                            names.push(format!("{key} as {local}"));
                        }
                        "object_assignment_pattern" => {
                            if let Some(l) = part.child_by_field_name("left") {
                                let t = txt(l, src).to_string();
                                self.bind(&t, &module, &t);
                                names.push(t);
                            }
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
        self.out.push(Import { module, names, line: line_of(n), top_level: !in_fn, ..Import::default() });
        true
    }

    fn go(&mut self, n: Node<'_>, src: &str, in_fn: bool) {
        match n.kind() {
            "import_statement" => return self.import_statement(n, src, in_fn),
            "export_statement" => {
                if self.export_statement(n, src, in_fn) {
                    return;
                }
            }
            "variable_declarator" => {
                if self.declarator(n, src, in_fn) {
                    return;
                }
            }
            "call_expression" => {
                // A bare `require("./side-effect")` statement.
                if let Some((module, call)) = require_call(n, src) {
                    let parent = n.parent().map_or("", |p| p.kind());
                    if !matches!(parent, "variable_declarator" | "member_expression" | "parenthesized_expression") {
                        self.out.push(Import {
                            module,
                            names: Vec::new(),
                            line: line_of(call),
                            top_level: !in_fn && parent == "expression_statement",
                            ..Import::default()
                        });
                    }
                    return;
                }
            }
            "assignment_expression" => {
                // module.exports = require('./x')
                let is_module_exports = n.child_by_field_name("left").map(|l| txt(l, src)) == Some("module.exports");
                if let (true, Some((module, _))) =
                    (is_module_exports, n.child_by_field_name("right").and_then(|r| require_call(r, src)))
                {
                    self.out.push(Import {
                        module,
                        names: vec!["export *".into()],
                        line: line_of(n),
                        top_level: !in_fn,
                        ..Import::default()
                    });
                    return;
                }
            }
            _ => {}
        }
        let inner = in_fn
            || matches!(
                n.kind(),
                "function_declaration"
                    | "arrow_function"
                    | "function_expression"
                    | "generator_function_declaration"
                    | "method_definition"
                    | "generator_function"
            );
        let mut c = n.walk();
        for ch in n.children(&mut c) {
            if ch.is_named() {
                self.go(ch, src, inner);
            }
        }
    }
}

fn collect_imports(root: Node<'_>, src: &str, facts: &mut Facts) -> (Vec<Import>, Vec<u32>) {
    let mut scan = ImportScan::default();
    scan.go(root, src, false);
    let ImportScan { mut out, type_lines, bound, local_exports, local_default } = scan;
    if let Some(local) = local_default
        && !bound.contains_key(&local)
    {
        facts.local_exports.push((local, "default".into()));
    }
    for (orig, exported, line) in local_exports {
        if let Some((module, original)) = bound.get(&orig) {
            let entry = match (original.as_str(), exported == *original) {
                ("*", _) => format!("export * as {exported}"),
                (_, true) => format!("export {original}"),
                (_, false) => format!("export {original} as {exported}"),
            };
            out.push(Import { module: module.clone(), names: vec![entry], line, top_level: true, ..Import::default() });
        } else {
            facts.local_exports.push((orig, exported));
        }
    }
    // Keep source names on symbols, including those reachable only by an
    // alias. The resolver also needs to know when both spellings are public.
    let renamed: HashSet<_> = facts.local_exports.iter().filter(|(a, b)| a != b).map(|(a, _)| a.clone()).collect();
    facts.local_exports.retain(|(local, _)| renamed.contains(local));
    if !renamed.is_empty() {
        let mut direct = |node: Node<'_>| {
            if let Some(name) = node.child_by_field_name("name").map(|n| txt(n, src))
                && renamed.contains(name)
            {
                facts.local_exports.push((name.into(), name.into()));
            }
        };
        let mut cursor = root.walk();
        for stmt in root.named_children(&mut cursor) {
            if stmt.kind() != "export_statement" || has_token(stmt, "default") {
                continue;
            }
            let Some(decl) = stmt.child_by_field_name("declaration") else { continue };
            match decl.kind() {
                "function_declaration"
                | "generator_function_declaration"
                | "class_declaration"
                | "abstract_class_declaration" => direct(decl),
                "lexical_declaration" | "variable_declaration" => {
                    let mut children = decl.walk();
                    for d in decl.named_children(&mut children).filter(|n| n.kind() == "variable_declarator") {
                        direct(d);
                    }
                }
                _ => {}
            }
        }
    }
    (out, type_lines)
}

// ----------------------------------------------------------------------------------------------
// module scope

#[derive(Debug, Default)]
struct ModuleInfo {
    /// Module-level values (not functions, classes or imports).
    vars: HashSet<String>,
    /// Names bound to functions, classes or imports at module level.
    defs: HashSet<String>,
    /// Methods and objects bound to a known source of time or randomness.
    sources: Bindings,
    containers: HashMap<String, Container>,
    mutated: HashSet<String>,
    /// Local names the file exports (`export { a }`, `module.exports = { a }`, `exports.a = a`).
    exported: HashSet<String>,
    /// The local name exported as the default: `export default a`, `export { a as default }`,
    /// `module.exports = a`.
    default_name: Option<String>,
}

fn scan_module(root: Node<'_>, src: &str, imports: &[Import]) -> ModuleInfo {
    let mut m = ModuleInfo::default();
    for imp in imports {
        for entry in imp.names.iter().filter(|e| !e.starts_with("export")) {
            let (orig, alias) = split_alias(entry);
            m.defs.insert(alias.unwrap_or(orig).to_string());
        }
    }
    let mut c = root.walk();
    for stmt in root.named_children(&mut c) {
        module_stmt(stmt, src, &mut m);
    }
    m
}

fn module_value_decl(n: Node<'_>, src: &str, m: &mut ModuleInfo) {
    let mut c = n.walk();
    for d in n.named_children(&mut c) {
        if d.kind() != "variable_declarator" {
            continue;
        }
        let Some(name) = d.child_by_field_name("name") else { continue };
        let mut names = Vec::new();
        pattern_names(name, src, &mut names);
        let value = d.child_by_field_name("value").map(unwrap_expr);
        let is_def = value.is_some_and(|v| {
            is_function_node(v.kind())
                || matches!(v.kind(), "class" | "class_declaration")
                || require_call(v, src).is_some()
        });
        let aliases = volatile::declarations(d, src, m, &m.sources);
        for nm in names {
            let source = aliases.get(nm.as_str()).copied();
            if source.is_some() || Source::root(&nm).is_some() || m.sources.contains(&nm) {
                m.sources.declare(&nm, volatile::module_scope(n, src), source);
            }
            if is_def {
                m.defs.insert(nm);
            } else {
                if let Some(k) = value.and_then(|v| container_from(v, src)) {
                    m.containers.insert(nm.clone(), k);
                }
                m.vars.insert(nm);
            }
        }
    }
}

fn mark_exported_value(v: Node<'_>, src: &str, m: &mut ModuleInfo) {
    let v = unwrap_expr(v);
    match v.kind() {
        "identifier" => {
            m.exported.insert(txt(v, src).to_string());
        }
        "object" => {
            let mut c = v.walk();
            for p in v.named_children(&mut c) {
                match p.kind() {
                    "shorthand_property_identifier" => {
                        m.exported.insert(txt(p, src).to_string());
                    }
                    "pair" => {
                        if let Some(val) =
                            p.child_by_field_name("value").map(unwrap_expr).filter(|x| x.kind() == "identifier")
                        {
                            m.exported.insert(txt(val, src).to_string());
                        }
                    }
                    _ => {}
                }
            }
        }
        _ => {}
    }
}

fn module_stmt(n: Node<'_>, src: &str, m: &mut ModuleInfo) {
    match n.kind() {
        "lexical_declaration" | "variable_declaration" => module_value_decl(n, src, m),
        "function_declaration"
        | "generator_function_declaration"
        | "class_declaration"
        | "abstract_class_declaration" => {
            if let Some(nm) = n.child_by_field_name("name") {
                let name = txt(nm, src);
                if Source::root(name).is_some() || m.sources.contains(name) {
                    m.sources.declare(name, volatile::module_scope(n, src), None);
                }
                m.defs.insert(name.to_string());
            }
        }
        "export_statement" => {
            let is_default = has_token(n, "default");
            let mut c = n.walk();
            for ch in n.children(&mut c) {
                match ch.kind() {
                    "export_clause" if n.child_by_field_name("source").is_none() && !is_type_only(n, src) => {
                        let mut cc = ch.walk();
                        for spec in ch.named_children(&mut cc) {
                            if spec.kind() != "export_specifier" || has_token(spec, "type") {
                                continue;
                            }
                            if let Some(nm) = spec.child_by_field_name("name") {
                                m.exported.insert(txt(nm, src).to_string());
                                if spec.child_by_field_name("alias").is_some_and(|a| txt(a, src) == "default") {
                                    m.default_name = Some(txt(nm, src).to_string());
                                }
                            }
                        }
                    }
                    "identifier" if is_default => {
                        m.exported.insert(txt(ch, src).to_string());
                        m.default_name = Some(txt(ch, src).to_string());
                    }
                    "lexical_declaration"
                    | "variable_declaration"
                    | "function_declaration"
                    | "generator_function_declaration"
                    | "class_declaration"
                    | "abstract_class_declaration" => module_stmt(ch, src, m),
                    _ => {}
                }
            }
            if let (Some(v), true) = (n.child_by_field_name("value"), is_default) {
                mark_exported_value(v, src, m);
            }
        }
        "expression_statement" => {
            let Some(e) = n.named_child(0) else { return };
            match e.kind() {
                "assignment_expression" => {
                    let (Some(l), Some(r)) = (e.child_by_field_name("left"), e.child_by_field_name("right")) else {
                        return;
                    };
                    let lt = txt(l, src);
                    if lt == "module.exports" || lt.starts_with("module.exports.") || lt.starts_with("exports.") {
                        mark_exported_value(r, src, m);
                        let plain = unwrap_expr(r);
                        if lt == "module.exports" && plain.kind() == "identifier" {
                            m.default_name = Some(txt(plain, src).to_string());
                        }
                    } else if matches!(l.kind(), "subscript_expression" | "member_expression") {
                        if let Some(root) = chain_root(l) {
                            m.mutated.insert(txt(root, src).to_string());
                        }
                    } else if l.kind() == "identifier" {
                        if let Some(source) = volatile::resolve(r, src, m, &m.sources) {
                            m.sources.declare(lt, 0..src.len(), Some(source));
                        }
                        m.mutated.insert(lt.to_string());
                    }
                }
                "call_expression" | "augmented_assignment_expression" | "update_expression" => module_calls(e, src, m),
                _ => {}
            }
        }
        "if_statement" | "try_statement" | "for_statement" | "for_in_statement" | "while_statement"
        | "statement_block" | "else_clause" | "catch_clause" => {
            let mut c = n.walk();
            for ch in n.named_children(&mut c) {
                module_stmt(ch, src, m);
            }
        }
        _ => {}
    }
}

fn module_calls(n: Node<'_>, src: &str, m: &mut ModuleInfo) {
    if is_function_node(n.kind()) {
        return;
    }
    match n.kind() {
        "call_expression" => {
            if let Some(f) = n.child_by_field_name("function").filter(|f| f.kind() == "member_expression") {
                let prop = f.child_by_field_name("property").map_or("", |p| txt(p, src));
                if MUTATING.contains(&prop)
                    && let Some(r) = f.child_by_field_name("object").and_then(chain_root)
                {
                    m.mutated.insert(txt(r, src).to_string());
                }
            }
        }
        "augmented_assignment_expression" | "update_expression" => {
            if let Some(r) =
                n.child_by_field_name("left").or_else(|| n.child_by_field_name("argument")).and_then(chain_root)
            {
                m.mutated.insert(txt(r, src).to_string());
            }
        }
        _ => {}
    }
    let mut c = n.walk();
    for ch in n.named_children(&mut c) {
        module_calls(ch, src, m);
    }
}

// ----------------------------------------------------------------------------------------------
// symbols

#[derive(Clone)]
struct Scope {
    prefix: String,
    in_class: bool,
    /// The enclosing declaration is exported (a class member is exported with its class).
    exported: bool,
    top: bool,
    /// Inside `export default`.
    default_export: bool,
    /// Inside a namespace that is not exported: nothing declared in it can be reached from outside.
    sealed: bool,
}

struct Walker<'a> {
    src: &'a str,
    enclosing: Option<std::rc::Rc<Bindings>>,
    aliases: &'a Aliases,
    module: &'a ModuleInfo,
    symbols: Vec<Symbol>,
    written_globals: HashSet<String>,
    facts: Facts,
    /// The symbol a `export default ...` or `module.exports = ...` names.
    default_name: Option<String>,
    spans: Vec<FnSpan>,
}

/// Everything about one function-like piece of code, ready to be analysed.
struct FnInfo<'t> {
    /// The node holding parameters and body.
    node: Node<'t>,
    /// The node whose text is hashed.
    outer: Node<'t>,
    name: String,
    kind: SymbolKind,
    exported: bool,
    decorators: Vec<String>,
    is_async: bool,
    is_generator: bool,
    /// Where the decorators written before the member start, when they are separate nodes.
    deco_start: Option<usize>,
}

fn fn_info<'t>(this: Node<'t>, name: String, kind: SymbolKind, exported: bool) -> FnInfo<'t> {
    FnInfo {
        node: this,
        outer: this,
        name,
        kind,
        exported,
        decorators: Vec::new(),
        is_async: has_token(this, "async"),
        is_generator: this.kind() == "generator_function" || has_token(this, "*"),
        deco_start: None,
    }
}

/// The symbols and imports of one parsed JavaScript or TypeScript file, and where each function sits
/// in the text.
pub(crate) fn extract(root: Node<'_>, src: &str) -> (Vec<Symbol>, Vec<Import>, Vec<FnSpan>) {
    let mut facts = Facts::default();
    let (imports, type_lines) = collect_imports(root, src, &mut facts);
    let aliases = Aliases::from_imports(&imports, true);
    let module = scan_module(root, src, &imports);
    let mut w = Walker {
        src,
        enclosing: None,
        aliases: &aliases,
        module: &module,
        symbols: Vec::new(),
        written_globals: HashSet::new(),
        facts,
        default_name: None,
        spans: Vec::new(),
    };
    let top = Scope {
        prefix: String::new(),
        in_class: false,
        exported: false,
        top: true,
        default_export: false,
        sealed: false,
    };
    w.visit(root, &top);
    let spans = w.spans;
    let mut symbols = w.symbols;
    let written = w.written_globals;
    let mut facts = w.facts;
    let default_name = w.default_name.or_else(|| module.default_name.clone());
    facts.default_export =
        default_name.filter(|d| symbols.iter().any(|s| s.name == *d) || imports.iter().any(|i| import_binds(i, d)));
    for s in &mut symbols {
        s.effects.reads_global.retain(|g| !(is_upper_case(g) && !module.mutated.contains(g) && !written.contains(g)));
    }
    let mut imports = imports;
    crate::heavy::mark_heavy_imports_skipping(root, src, &imports, &mut symbols, true, &type_lines);
    let roots: HashSet<String> =
        symbols.iter().flat_map(|s| s.calls.iter().map(|c| callee_root(&c.callee).to_string())).collect();
    keep_called(&mut facts, &roots);
    imports.push(facts.into_import());
    (symbols, imports, spans)
}

/// True when the import binds `name` locally.
fn import_binds(imp: &Import, name: &str) -> bool {
    imp.names.iter().filter(|e| !e.starts_with("export") && e.as_str() != "*").any(|e| {
        let (orig, alias) = split_alias(e);
        alias.unwrap_or(orig) == name
    })
}

/// The base class written in `class A extends B` (a plain dotted name), if any.
fn class_bases(node: Node<'_>, src: &str) -> Vec<String> {
    let mut c = node.walk();
    let Some(heritage) = node.children(&mut c).find(|x| x.kind() == "class_heritage") else { return Vec::new() };
    let mut out = Vec::new();
    let mut cc = heritage.walk();
    for part in heritage.named_children(&mut cc) {
        let expr = match part.kind() {
            "extends_clause" => part.child_by_field_name("value").or_else(|| part.named_child(0)),
            "implements_clause" => None,
            _ => Some(part),
        };
        if let Some(e) = expr.map(unwrap_expr).filter(|e| is_plain_path(*e) && e.kind() != "this") {
            out.push(callee_text(e, src));
        }
    }
    out
}

fn member_name(n: Node<'_>, src: &str) -> Option<String> {
    let name = n.child_by_field_name("name")?;
    Some(one_line(txt(name, src), 60))
}

fn has_private_modifier(n: Node<'_>, src: &str) -> bool {
    let mut c = n.walk();
    n.children(&mut c).any(|x| x.kind() == "accessibility_modifier" && matches!(txt(x, src), "private" | "protected"))
}

impl Walker<'_> {
    /// Looks for definitions below `n`.
    fn visit(&mut self, n: Node<'_>, scope: &Scope) {
        let mut c = n.walk();
        for ch in n.children(&mut c) {
            if ch.is_named() {
                self.visit_node(ch, scope, &[]);
            }
        }
    }

    fn visit_node(&mut self, ch: Node<'_>, scope: &Scope, decorators: &[String]) {
        match ch.kind() {
            "export_statement" => {
                let decos = decorator_texts(ch, self.src);
                let is_default = has_token(ch, "default");
                let inner = Scope { exported: !scope.sealed, default_export: is_default, ..scope.clone() };
                let mut c = ch.walk();
                for part in ch.children(&mut c) {
                    if !part.is_named() || matches!(part.kind(), "decorator" | "export_clause") {
                        continue;
                    }
                    let wrapped = part.kind() == "call_expression" && wrapped_function(part, self.src).is_some();
                    if is_default
                        && (wrapped || is_function_node(part.kind()) || matches!(part.kind(), "class" | "object"))
                    {
                        self.default_value(part, &inner, &decos);
                    } else {
                        if is_default
                            && scope.top
                            && matches!(
                                part.kind(),
                                "function_declaration"
                                    | "generator_function_declaration"
                                    | "class_declaration"
                                    | "abstract_class_declaration"
                            )
                            && let Some(nm) = part.child_by_field_name("name")
                        {
                            self.default_name = Some(txt(nm, self.src).to_string());
                        }
                        self.visit_node(part, &inner, &decos);
                    }
                }
            }
            "function_declaration" | "generator_function_declaration" => {
                let Some(name) = ch.child_by_field_name("name").map(|x| txt(x, self.src).to_string()) else { return };
                let exported = scope.exported || (scope.top && self.module.exported.contains(&name));
                let mut info = fn_info(ch, format!("{}{}", scope.prefix, name), SymbolKind::Function, exported);
                info.is_generator = ch.kind() == "generator_function_declaration" || has_token(ch, "*");
                self.function(&info, scope, ch);
            }
            "class_declaration" | "abstract_class_declaration" | "class" => {
                let own = ch.child_by_field_name("name").map(|x| txt(x, self.src).to_string());
                let name =
                    own.unwrap_or_else(|| if scope.default_export { "default".to_string() } else { String::new() });
                if name.is_empty() {
                    return;
                }
                let mut decos = decorators.to_vec();
                decos.extend(decorator_texts(ch, self.src));
                self.class(ch, ch, &format!("{}{}", scope.prefix, name), &name, decos, scope);
            }
            "lexical_declaration" | "variable_declaration" => {
                let mut c = ch.walk();
                for d in ch.named_children(&mut c) {
                    if d.kind() == "variable_declarator" {
                        self.declarator(ch, d, scope);
                    }
                }
            }
            "expression_statement" => {
                if let Some(e) = ch.named_child(0).filter(|e| e.kind() == "assignment_expression") {
                    self.assignment_definition(ch, e, scope);
                } else {
                    self.visit(ch, scope);
                }
            }
            "interface_declaration"
            | "type_alias_declaration"
            | "type_annotation"
            | "comment"
            | "string"
            | "import_statement"
            | "template_string" => {}
            "internal_module" | "module" => {
                let Some(body) = ch.child_by_field_name("body") else { return };
                let name = ch.child_by_field_name("name").filter(|n| n.kind() != "string");
                match name {
                    Some(n) => {
                        let inner = Scope {
                            prefix: format!("{}{}.", scope.prefix, txt(n, self.src)),
                            in_class: false,
                            top: false,
                            default_export: false,
                            exported: false,
                            sealed: scope.sealed || !scope.exported,
                        };
                        self.visit(body, &inner);
                    }
                    None => self.visit(body, scope),
                }
            }
            _ => {
                if ch.named_child_count() > 0 {
                    // Callbacks and blocks may hold named definitions too.
                    self.visit(ch, scope);
                }
            }
        }
    }

    fn default_value(&mut self, part: Node<'_>, scope: &Scope, decorators: &[String]) {
        let node = if part.kind() == "call_expression" {
            let Some(f) = wrapped_function(part, self.src) else { return };
            f
        } else {
            part
        };
        let own = node.child_by_field_name("name").map(|x| txt(x, self.src).to_string());
        let name = own.unwrap_or_else(|| "default".to_string());
        let full = format!("{}{}", scope.prefix, name);
        if part.kind() != "object" && scope.top {
            self.default_name = Some(name.clone());
        }
        match part.kind() {
            "class" => {
                let mut decos = decorators.to_vec();
                decos.extend(decorator_texts(part, self.src));
                self.class(part, part, &full, &name, decos, scope);
            }
            "object" => self.object_members(part, &full, scope, true),
            _ => {
                let info = fn_info(node, full, SymbolKind::Function, true);
                self.function(&info, scope, part);
            }
        }
    }

    fn declarator(&mut self, decl: Node<'_>, d: Node<'_>, scope: &Scope) {
        let (Some(name_node), Some(value)) = (d.child_by_field_name("name"), d.child_by_field_name("value")) else {
            return;
        };
        if name_node.kind() != "identifier" {
            self.visit(d, scope);
            return;
        }
        let name = txt(name_node, self.src).to_string();
        let full = format!("{}{}", scope.prefix, name);
        let v = unwrap_expr(value);
        let exported = scope.exported || (scope.top && self.module.exported.contains(&name));
        let function = if is_function_node(v.kind()) { Some(v) } else { wrapped_function(v, self.src) };
        if let Some(f) = function {
            let mut info = fn_info(f, full, SymbolKind::Function, exported);
            info.outer = d;
            self.function(&info, scope, decl);
        } else if v.kind() == "class" {
            let decos = decorator_texts(v, self.src);
            self.class(v, decl, &full, &name, decos, &Scope { exported, ..scope.clone() });
        } else if v.kind() == "object" {
            self.object_members(v, &full, &Scope { exported, ..scope.clone() }, false);
            self.visit(v, scope);
        } else {
            self.visit(d, scope);
        }
    }

    /// `module.exports = ...`, `exports.x = function`, `X.prototype.m = function`, `X.m = function`.
    fn assignment_definition(&mut self, stmt: Node<'_>, e: Node<'_>, scope: &Scope) {
        let (Some(left), Some(right)) = (e.child_by_field_name("left"), e.child_by_field_name("right")) else {
            self.visit(stmt, scope);
            return;
        };
        let r = unwrap_expr(right);
        let lt = txt(left, self.src);
        let is_fn = is_function_node(r.kind());
        if lt == "module.exports" || lt == "exports" {
            if is_fn {
                let own = r.child_by_field_name("name").map(|x| txt(x, self.src).to_string());
                let name = format!("{}{}", scope.prefix, own.unwrap_or_else(|| "default".into()));
                if lt == "module.exports" && scope.top {
                    self.default_name = Some(name.clone());
                }
                self.function(&fn_info(r, name, SymbolKind::Function, true), scope, stmt);
                return;
            }
            if r.kind() == "object" {
                self.object_members(r, "", &Scope { exported: true, ..scope.clone() }, true);
            } else if r.kind() == "class" {
                let name = r
                    .child_by_field_name("name")
                    .map_or_else(|| "default".to_string(), |x| txt(x, self.src).to_string());
                if lt == "module.exports" && scope.top {
                    self.default_name = Some(name.clone());
                }
                let decos = decorator_texts(r, self.src);
                self.class(
                    r,
                    stmt,
                    &format!("{}{}", scope.prefix, name),
                    &name,
                    decos,
                    &Scope { exported: true, ..scope.clone() },
                );
            }
            self.visit(right, scope);
            return;
        }
        if let Some(prop) = lt.strip_prefix("module.exports.").or_else(|| lt.strip_prefix("exports."))
            && is_fn
            && !prop.contains('.')
        {
            self.function(&fn_info(r, format!("{}{}", scope.prefix, prop), SymbolKind::Function, true), scope, stmt);
            return;
        }
        if left.kind() == "member_expression" && is_fn {
            // X.prototype.m = function  /  X.m = function (X declared in this file)
            let obj = left.child_by_field_name("object").map(|o| txt(o, self.src));
            let prop = left.child_by_field_name("property").map(|p| txt(p, self.src));
            if let (Some(ot), Some(prop)) = (obj, prop) {
                if let Some(class) = ot.strip_suffix(".prototype") {
                    if self.module.defs.contains(class) && !class.contains('.') {
                        let exported = scope.exported || self.module.exported.contains(class);
                        let name = format!("{}{}.{}", scope.prefix, class, prop);
                        self.function(&fn_info(r, name, SymbolKind::Method, exported), scope, stmt);
                        return;
                    }
                } else if self.module.defs.contains(ot) && !ot.contains('.') {
                    let name = format!("{}{}.{}", scope.prefix, ot, prop);
                    self.function(
                        &fn_info(r, name, SymbolKind::StaticMethod, self.module.exported.contains(ot)),
                        scope,
                        stmt,
                    );
                    return;
                }
            }
        }
        self.visit(stmt, scope);
    }

    /// Methods and function-valued properties of an object literal, and those of objects nested in it
    /// (`o.nested.deep`).
    fn object_members(&mut self, obj: Node<'_>, prefix_name: &str, scope: &Scope, bare_names: bool) {
        let mut c = obj.walk();
        for m in obj.named_children(&mut c) {
            let mut nested = None;
            let (name, fnode, accessor) = match m.kind() {
                "method_definition" => (member_name(m, self.src), Some(m), has_token(m, "get") || has_token(m, "set")),
                "pair" => {
                    let key =
                        m.child_by_field_name("key").map(|k| one_line(txt(k, self.src).trim_matches(['"', '\'']), 60));
                    let val = m.child_by_field_name("value").map(unwrap_expr);
                    nested = val.filter(|v| v.kind() == "object");
                    (key, val.filter(|v| is_function_node(v.kind())), false)
                }
                _ => continue,
            };
            let Some(name) = name else { continue };
            let full = if bare_names || prefix_name.is_empty() {
                format!("{}{}", scope.prefix, name)
            } else {
                format!("{prefix_name}.{name}")
            };
            if let Some(inner) = nested {
                self.object_members(inner, &full, scope, false);
                continue;
            }
            let Some(fnode) = fnode else { continue };
            let mut info =
                fn_info(fnode, full, if accessor { SymbolKind::Accessor } else { SymbolKind::Method }, scope.exported);
            info.outer = m;
            info.is_generator = info.is_generator || has_token(m, "*");
            self.function(&info, scope, m);
        }
    }

    fn class(
        &mut self,
        node: Node<'_>,
        outer: Node<'_>,
        full: &str,
        simple: &str,
        decorators: Vec<String>,
        scope: &Scope,
    ) {
        let exported = scope.exported || (scope.top && self.module.exported.contains(simple));
        let bases = class_bases(node, self.src);
        if !bases.is_empty() {
            self.facts.bases.push((full.to_string(), bases));
        }
        self.symbols.push(Symbol {
            name: full.to_string(),
            kind: SymbolKind::Class,
            line: line_of(outer),
            end_line: end_line_of(node),
            exported,
            decorators,
            body_hash: body_hash(txt(node, self.src)),
            ..Symbol::default()
        });
        let Some(body) = node.child_by_field_name("body") else { return };
        let member_scope = Scope {
            prefix: format!("{full}."),
            in_class: true,
            exported,
            top: false,
            default_export: false,
            sealed: false,
        };
        let mut c = body.walk();
        let members: Vec<Node<'_>> = body.named_children(&mut c).collect();
        let mut pending: Vec<String> = Vec::new();
        let mut pending_start: Option<usize> = None;
        for m in members {
            match m.kind() {
                "decorator" => {
                    pending_start.get_or_insert(m.start_byte());
                    pending.push(one_line(txt(m, self.src).trim_start_matches('@'), 120));
                }
                "method_definition" => {
                    let Some(name) = member_name(m, self.src) else { continue };
                    let kind = if has_token(m, "get") || has_token(m, "set") {
                        SymbolKind::Accessor
                    } else if has_token(m, "static") {
                        SymbolKind::StaticMethod
                    } else {
                        SymbolKind::Method
                    };
                    let public = exported && !name.starts_with('#') && !has_private_modifier(m, self.src);
                    let mut info = fn_info(m, format!("{full}.{name}"), kind, public);
                    let mut decos = std::mem::take(&mut pending);
                    decos.extend(decorator_texts(m, self.src));
                    info.decorators = decos;
                    info.deco_start = pending_start.take();
                    self.function(&info, &member_scope, m);
                }
                "field_definition" | "public_field_definition" => {
                    pending.clear();
                    pending_start = None;
                    let name = member_name(m, self.src)
                        .or_else(|| m.child_by_field_name("property").map(|p| txt(p, self.src).to_string()));
                    let value = m.child_by_field_name("value").map(unwrap_expr).filter(|v| is_function_node(v.kind()));
                    if let (Some(name), Some(v)) = (name, value) {
                        let kind = if has_token(m, "static") { SymbolKind::StaticMethod } else { SymbolKind::Method };
                        let public = exported && !name.starts_with('#') && !has_private_modifier(m, self.src);
                        let mut info = fn_info(v, format!("{full}.{name}"), kind, public);
                        info.outer = m;
                        info.decorators = decorator_texts(m, self.src);
                        self.function(&info, &member_scope, m);
                    }
                }
                _ => {
                    pending.clear();
                    pending_start = None;
                }
            }
        }
    }

    /// Records one function-like symbol and analyses its body. `line_node` gives the reported line.
    fn function(&mut self, info: &FnInfo<'_>, scope: &Scope, line_node: Node<'_>) {
        let src = self.src;
        let simple = info.name.rsplit('.').next().unwrap_or(&info.name).to_string();
        let params = parse_params(info.node, src);
        let exported =
            info.exported && (scope.top || scope.in_class || scope.exported) && !info.name.contains(".<locals>.");
        let mut sym = Symbol {
            name: info.name.clone(),
            kind: info.kind,
            line: line_of(line_node),
            end_line: end_line_of(info.node),
            params: params.clone(),
            returns: info.node.child_by_field_name("return_type").map(|t| strip_type_colon(txt(t, src))),
            is_async: info.is_async,
            is_generator: info.is_generator,
            exported,
            decorators: info.decorators.clone(),
            body_hash: body_hash(txt(info.outer, src)),
            ..Symbol::default()
        };
        let whole = if matches!(line_node.kind(), "lexical_declaration" | "variable_declaration")
            && line_node.named_children(&mut line_node.walk()).filter(|d| d.kind() == "variable_declarator").count() > 1
        {
            info.outer
        } else {
            line_node
        };
        self.spans.push(FnSpan {
            name: info.name.clone(),
            line: sym.line,
            node: info.node.byte_range(),
            outer: info.deco_start.unwrap_or(whole.start_byte())..whole.end_byte().max(info.node.end_byte()),
        });
        let Some(body) = info.node.child_by_field_name("body") else {
            self.symbols.push(sym);
            return;
        };
        let mut fs = FnScan::new(self, info.node, &params, body);
        if body.kind() != "statement_block" {
            fs.scan.has_return_value = true;
        }
        fs.parameter_defaults(info.node);
        fs.walk(body);
        let bindings = std::mem::take(&mut fs.builtin_bindings);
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
        self.facts.scopes.push(ScopeFacts { name: sym.name.clone(), bound, instances });
        sym.is_generator = sym.is_generator || scan.is_generator;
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
            js: true,
            simple_name: &simple,
            decorators: &info.decorators,
            params: &params,
            self_name: Some("this"),
            line: sym.line,
            module_containers: &self.module.containers,
            stateless: effects.is_pure() && effects.reads_global.is_empty() && effects.reads_self.is_empty(),
        };
        sym.smells = evaluate(&scan, &ctx);
        sym.effects = effects;
        let qualified = sym.name.clone();
        self.symbols.push(sym);
        let inner = Scope {
            prefix: format!("{qualified}.<locals>."),
            in_class: false,
            exported: false,
            top: false,
            default_export: false,
            sealed: false,
        };
        // A named inner function gets a separate scan, but it can still
        // close over aliases (and shadows) in this scope.
        let previous = self.enclosing.take();
        if !bindings.is_empty() {
            self.enclosing = Some(std::rc::Rc::new(bindings));
        }
        self.visit(body, &inner);
        self.enclosing = previous;
    }
}

// ----------------------------------------------------------------------------------------------
// one function body

struct FnScan<'w, 'a> {
    w: &'w Walker<'a>,
    this_ok: bool,
    params: HashSet<String>,
    locals: HashSet<String>,
    builtin_bindings: Bindings,
    /// Names bound to a function defined in this body (`const f = () => ..`, `function f() {}`).
    local_fns: HashSet<String>,
    /// Local names that stand for one of `COSTLY_BUILTINS`.
    builtins: HashMap<String, &'static str>,
    scan: Scan,
    effects: Effects,
    stack: Vec<usize>,
    /// Loops below this index of `stack` do not make an `await` wait (they belong to an outer function).
    seq_base: usize,
    fn_depth: u32,
    param_assigned: HashSet<String>,
    param_mutations: Vec<(String, String)>,
    written: HashSet<String>,
}

/// Calls that hand their first argument back as the function: `memo(fn)`, `React.forwardRef(fn)`,
/// `useCallback(fn, deps)`. Returns the wrapped function node.
fn wrapped_function<'t>(v: Node<'t>, src: &str) -> Option<Node<'t>> {
    let v = unwrap_expr(v);
    if v.kind() != "call_expression" {
        return None;
    }
    let callee = callee_text(v.child_by_field_name("function")?, src);
    if !matches!(callee.rsplit('.').next().unwrap_or(""), "memo" | "forwardRef" | "useCallback" | "observer") {
        return None;
    }
    let first = unwrap_expr(*call_args(v).first()?);
    if is_function_node(first.kind()) { Some(first) } else { wrapped_function(first, src) }
}

fn is_nested_symbol(n: Node<'_>, src: &str) -> bool {
    match n.kind() {
        "function_declaration"
        | "generator_function_declaration"
        | "class_declaration"
        | "abstract_class_declaration" => true,
        "variable_declarator" => {
            let v = n.child_by_field_name("value").map(unwrap_expr);
            let named = n.child_by_field_name("name").is_some_and(|x| x.kind() == "identifier");
            named
                && v.is_some_and(|v| {
                    is_function_node(v.kind()) || v.kind() == "class" || wrapped_function(v, src).is_some()
                })
        }
        _ => false,
    }
}

/// What a body binds: `counts` has every name with how many times it is bound (declarations, loop and
/// `catch` targets, destructuring, assignments to a plain name, nested definitions and the parameters
/// of inline callbacks); `declared` has the names that are really local, which leaves out a bare
/// assignment (`x = 1` without a declaration changes an outer `x`).
#[derive(Default)]
struct Bound {
    counts: HashMap<String, u32>,
    declared: HashSet<String>,
    local_fns: HashSet<String>,
    builtin_bindings: Bindings,
}

fn collect_locals<'tree>(
    n: Node<'tree>,
    src: &str,
    b: &mut Bound,
    mut scope: Node<'tree>,
    mut body: Node<'tree>,
    module: &ModuleInfo,
) {
    match n.kind() {
        "statement_block" | "switch_body" | "for_statement" | "for_in_statement" | "catch_clause" => scope = n,
        kind if is_function_node(kind) => {
            scope = n;
            body = n.child_by_field_name("body").unwrap_or(n);
        }
        // Unlike let and const, var belongs to the enclosing function.
        "variable_declaration" => scope = body,
        _ => {}
    }
    if n.kind() == "assignment_expression" {
        b.builtin_bindings.assign(n, body, src, module);
    }
    let mut bind = |names: Vec<String>, declares: bool| {
        let aliases = volatile::declarations(n, src, module, &b.builtin_bindings);
        for name in names {
            if declares {
                // Keep a shadow only if it can hide a source. Ordinary bindings
                // need no extra names or per-call lookups.
                let source = aliases.get(name.as_str()).copied();
                if (source.is_some()
                    || Source::root(&name).is_some()
                    || module.sources.contains(&name)
                    || b.builtin_bindings.contains(&name))
                    && !n.child_by_field_name("value").is_some_and(|v| require_call(v, src).is_some())
                {
                    b.builtin_bindings.declare(&name, scope.byte_range(), source);
                }
                b.declared.insert(name.clone());
            }
            *b.counts.entry(name).or_insert(0) += 1;
        }
    };
    let names_of = |node: Option<Node<'_>>| {
        let mut names = Vec::new();
        if let Some(x) = node {
            pattern_names(x, src, &mut names);
        }
        names
    };
    match n.kind() {
        "function_declaration"
        | "generator_function_declaration"
        | "class_declaration"
        | "abstract_class_declaration" => {
            if let Some(nm) = n.child_by_field_name("name") {
                bind(vec![txt(nm, src).to_string()], true);
            }
            // Only skipped subtrees can contribute function names. Include
            // their descendants, as the full function-name walk did.
            collect_local_fns(n, src, &mut b.local_fns);
            return;
        }
        "variable_declarator" => {
            bind(names_of(n.child_by_field_name("name")), true);
            if is_nested_symbol(n, src) {
                collect_local_fns(n, src, &mut b.local_fns);
                return;
            }
        }
        "assignment_expression" | "augmented_assignment_expression" => {
            bind(names_of(n.child_by_field_name("left")), false);
        }
        "for_in_statement" => bind(names_of(n.child_by_field_name("left")), true),
        "catch_clause" => bind(names_of(n.child_by_field_name("parameter")), true),
        k if is_function_node(k) => {
            let mut names = Vec::new();
            param_local_names(n, src, &mut names);
            bind(names, true);
        }
        _ => {}
    }
    let mut c = n.walk();
    for ch in n.named_children(&mut c) {
        collect_locals(ch, src, b, scope, body, module);
    }
}

/// Names the body binds to functions it defines.
fn collect_local_fns(n: Node<'_>, src: &str, out: &mut HashSet<String>) {
    match n.kind() {
        "function_declaration" | "generator_function_declaration" => {
            if let Some(nm) = n.child_by_field_name("name") {
                out.insert(txt(nm, src).to_string());
            }
        }
        "variable_declarator" => {
            let function = n
                .child_by_field_name("value")
                .map(unwrap_expr)
                .is_some_and(|v| is_function_node(v.kind()) || wrapped_function(v, src).is_some());
            if let (true, Some(nm)) = (function, n.child_by_field_name("name").filter(|x| x.kind() == "identifier")) {
                out.insert(txt(nm, src).to_string());
            }
        }
        _ => {}
    }
    let mut c = n.walk();
    for ch in n.named_children(&mut c) {
        collect_local_fns(ch, src, out);
    }
}

fn contains_exit(n: Node<'_>) -> bool {
    match n.kind() {
        "break_statement" | "return_statement" => true,
        "function_declaration" | "class_declaration" => false,
        k if is_function_node(k) => false,
        _ => {
            let mut c = n.walk();
            n.named_children(&mut c).any(contains_exit)
        }
    }
}

/// True when the code leaves for good right after this node: the statements that follow it in its own
/// block end with `return` or `throw`, or with a `break` that ends the one loop around it. A call there
/// runs once however long the loop is (an error path that logs and stops). A `break` inside a `switch`
/// or an inner loop only ends that one, a `continue` keeps going, and a `throw` inside a `try` that has
/// a `catch` may be caught: none of those count.
fn leaves_for_good(n: Node<'_>, loops: usize) -> bool {
    // The loop's own body, or a callback: what follows outside it says nothing about the pass.
    let boundary = |kind: &str| {
        is_function_node(kind)
            || matches!(
                kind,
                "function_declaration"
                    | "generator_function_declaration"
                    | "method_definition"
                    | "for_statement"
                    | "for_in_statement"
                    | "while_statement"
                    | "do_statement"
            )
    };
    // What stands between the call and its loop decides what a `throw` or a `break` ends.
    let (mut caught, mut switched) = (false, false);
    let mut cur = n;
    while let Some(p) = cur.parent() {
        if boundary(p.kind()) {
            // A callback is the loop's body: a `return` in it ends one pass, not the loop.
            if !matches!(p.kind(), "for_statement" | "for_in_statement" | "while_statement" | "do_statement") {
                return false;
            }
            break;
        }
        match p.kind() {
            "try_statement" => {
                caught |= p.child_by_field_name("body") == Some(cur) && p.child_by_field_name("handler").is_some();
            }
            "switch_case" | "switch_default" => switched = true,
            _ => {}
        }
        cur = p;
    }
    let mut cur = n;
    while let Some(p) = cur.parent() {
        match p.kind() {
            k if boundary(k) => return false,
            "return_statement" => return true,
            "throw_statement" => return !caught,
            "statement_block" | "switch_case" | "switch_default" => {
                let mut next = cur.next_named_sibling();
                while let Some(s) = next {
                    match s.kind() {
                        "return_statement" => return true,
                        "throw_statement" => return !caught,
                        "break_statement" => {
                            return loops == 1 && !switched && s.child_by_field_name("label").is_none();
                        }
                        "continue_statement" => return false,
                        _ => {}
                    }
                    next = s.next_named_sibling();
                }
            }
            _ => {}
        }
        cur = p;
    }
    false
}

fn call_args<'t>(n: Node<'t>) -> Vec<Node<'t>> {
    let Some(a) = n.child_by_field_name("arguments") else { return Vec::new() };
    if a.kind() == "template_string" {
        return vec![a];
    }
    let mut c = a.walk();
    a.named_children(&mut c).filter(|x| x.kind() != "comment").collect()
}

/// `this.a` out of `this.a.b.c`.
fn first_this_attr(mut n: Node<'_>, src: &str) -> Option<String> {
    loop {
        match n.kind() {
            "member_expression" => {
                let obj = n.child_by_field_name("object")?;
                if obj.kind() == "this" {
                    let prop = n.child_by_field_name("property").map(|a| txt(a, src))?;
                    return Some(format!("this.{prop}"));
                }
                n = obj;
            }
            "subscript_expression" => n = n.child_by_field_name("object")?,
            "call_expression" => n = n.child_by_field_name("function")?,
            "non_null_expression" | "parenthesized_expression" => n = n.named_child(0)?,
            _ => return None,
        }
    }
}

/// What one call fact is made from.
struct FactInput {
    callee: String,
    canon: String,
    args: Vec<Arg>,
    is_new: bool,
    io: Option<IoKind>,
    recv_literal: bool,
}

impl<'w, 'a> FnScan<'w, 'a> {
    fn new(w: &'w Walker<'a>, fnode: Node<'_>, params: &[Param], body: Node<'_>) -> Self {
        let src = w.src;
        let mut bound = Bound::default();
        let mut pnames = Vec::new();
        param_local_names(fnode, src, &mut pnames);
        bound.builtin_bindings.outer = w.enclosing.clone();
        for name in &pnames {
            if Source::root(name).is_some() || w.module.sources.contains(name) || bound.builtin_bindings.contains(name)
            {
                bound.builtin_bindings.declare(name, fnode.byte_range(), None);
            }
        }
        collect_locals(body, src, &mut bound, body, body, w.module);
        bound.declared.extend(pnames);
        let simple_params: HashSet<String> = params
            .iter()
            .filter(|p| !p.variadic && !p.name.contains(['{', '[', ' ']))
            .map(|p| p.name.clone())
            .collect();
        let mut scan = Scan { bound: bound.counts, ..Scan::default() };
        for p in params {
            if p.type_hint.as_deref() == Some("string") {
                scan.string_vars.insert(p.name.clone(), 0);
            }
        }
        FnScan {
            w,
            this_ok: true,
            params: simple_params,
            locals: bound.declared,
            builtin_bindings: bound.builtin_bindings,
            local_fns: bound.local_fns,
            builtins: HashMap::new(),
            scan,
            effects: Effects::default(),
            stack: Vec::new(),
            seq_base: 0,
            fn_depth: 0,
            param_assigned: HashSet::new(),
            param_mutations: Vec::new(),
            written: HashSet::new(),
        }
    }

    fn src(&self) -> &'a str {
        self.w.src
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
        self.w.module.vars.contains(name) && !self.locals.contains(name)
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

    fn bind_name(&mut self, name: &str) {
        self.bind_in_loops(name);
        if !self.scan.idents.contains(name) {
            self.scan.idents.insert(name.to_string());
        }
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
            "function_declaration"
            | "generator_function_declaration"
            | "class_declaration"
            | "abstract_class_declaration"
            | "class" => {}
            k if is_function_node(k) => self.inline_function(n),
            "variable_declarator" => self.declarator(n),
            "for_statement" => self.c_style_for(n),
            "for_in_statement" => self.for_in(n),
            "while_statement" | "do_statement" => {
                let exits = contains_exit(n);
                self.begin_loop(LoopKind::While, n, IterInfo::default(), Vec::new(), exits);
                self.walk_children(n);
                self.stack.pop();
            }
            "call_expression" => self.call(n),
            "new_expression" => self.new_expr(n),
            "await_expression" => {
                let loops = self.stack.get(self.seq_base..).map(<[usize]>::to_vec).unwrap_or_default();
                self.scan.awaits.push(AwaitFact { line: line_of(n), loops, source: one_line(txt(n, src), 100) });
                self.walk_children(n);
            }
            "yield_expression" => {
                if self.fn_depth == 0 {
                    self.scan.is_generator = true;
                }
                self.walk_children(n);
            }
            "return_statement" => {
                if self.fn_depth == 0 && n.named_child_count() > 0 {
                    self.scan.has_return_value = true;
                }
                self.walk_children(n);
            }
            "assignment_expression" => self.assignment(n),
            "augmented_assignment_expression" => self.augmented(n),
            "update_expression" => {
                if let Some(a) = n.child_by_field_name("argument") {
                    self.walk_target(a, true);
                }
            }
            "unary_expression" => {
                let op = n.child_by_field_name("operator").map_or("", |o| o.kind());
                match (op, n.child_by_field_name("argument")) {
                    ("delete", Some(a)) if matches!(a.kind(), "member_expression" | "subscript_expression") => {
                        self.walk_target(a, false)
                    }
                    _ => self.walk_children(n),
                }
            }
            "member_expression" => self.member(n, false),
            "identifier" | "shorthand_property_identifier" => {
                let name = txt(n, src);
                if !self.scan.idents.contains(name) {
                    self.scan.idents.insert(name.to_string());
                }
                if self.is_module_var(name) {
                    push_unique(&mut self.effects.reads_global, name.to_string());
                }
            }
            "as_expression" | "satisfies_expression" | "non_null_expression" => {
                if let Some(c) = n.named_child(0) {
                    self.walk(c);
                }
            }
            "type_assertion" => {
                if let Some(c) = last_named(n) {
                    self.walk(c);
                }
            }
            "type_annotation"
            | "type_arguments"
            | "type_parameters"
            | "interface_declaration"
            | "type_alias_declaration"
            | "enum_declaration"
            | "string_fragment"
            | "comment"
            | "regex"
            | "regex_pattern"
            | "import_statement"
            | "property_identifier"
            | "break_statement"
            | "continue_statement"
            | "decorator" => {}
            _ => self.walk_children(n),
        }
    }

    fn parameter_defaults(&mut self, f: Node<'_>) {
        if let Some(p) = f.child_by_field_name("parameters") {
            let mut c = p.walk();
            for ch in p.named_children(&mut c) {
                let default = match ch.kind() {
                    "required_parameter" | "optional_parameter" => ch.child_by_field_name("value"),
                    "assignment_pattern" => ch.child_by_field_name("right"),
                    _ => None,
                };
                if let Some(d) = default {
                    self.walk(d);
                }
            }
        }
    }

    fn inline_function(&mut self, f: Node<'_>) {
        let saved_this = self.this_ok;
        let saved_seq = self.seq_base;
        self.fn_depth += 1;
        self.seq_base = self.stack.len();
        if f.kind() != "arrow_function" {
            self.this_ok = false;
        }
        self.parameter_defaults(f);
        if let Some(b) = f.child_by_field_name("body") {
            self.walk(b);
        }
        self.fn_depth -= 1;
        self.this_ok = saved_this;
        self.seq_base = saved_seq;
    }

    fn declarator(&mut self, d: Node<'_>) {
        let src = self.src();
        let name = d.child_by_field_name("name");
        let value = d.child_by_field_name("value");
        if is_nested_symbol(d, src) {
            if let Some(nm) = name {
                self.bind_name(txt(nm, src));
            }
            return;
        }
        if let Some(v) = value {
            self.walk(v);
        }
        let Some(nm) = name else { return };
        let mut names = Vec::new();
        pattern_names(nm, src, &mut names);
        for n in &names {
            self.bind_name(n);
        }
        if nm.kind() == "identifier" {
            let id = txt(nm, src).to_string();
            if let Some(v) = value {
                self.note_instance(&id, v);
                self.note_value(&id, v, line_of(d));
            }
        }
    }

    /// Remembers what `name` holds after `name = value`: a container, a string, a costly built-in.
    fn note_value(&mut self, name: &str, value: Node<'_>, line: u32) {
        let src = self.src();
        let v = unwrap_expr(value);
        // One level of aliasing: `const s = seen` holds what `seen` holds.
        let alias = (v.kind() == "identifier").then(|| txt(v, src));
        let aliased = alias.and_then(|a| {
            let module = || self.w.module.containers.get(a).filter(|_| !self.locals.contains(a));
            self.scan.containers.get(a).or_else(module).copied()
        });
        if alias.is_some_and(|a| self.scan.mixed.contains(a)) {
            self.scan.mixed.insert(name.to_string());
        }
        let kind = aliased.or_else(|| container_from(v, src));
        self.scan.note_container(name, kind);
        let text = txt(v, src);
        match COSTLY_BUILTINS.iter().find(|b| **b == text) {
            Some(b) => self.builtins.insert(name.to_string(), b),
            None => self.builtins.remove(name),
        };
        // A value made from the old one (`s = s.trim()`) does not start the string anew.
        if mentions(v, src, name) {
            return;
        }
        if is_string_expr(v, src) {
            self.scan.string_vars.insert(name.to_string(), line);
        } else if is_derived_string(v, src)
            || kind == Some(Container::Str)
            || alias.is_some_and(|a| self.scan.string_vars.contains_key(a))
        {
            self.scan.string_vars.entry(name.to_string()).or_insert(line);
        }
    }

    /// `x = new Class(...)`: remembers the class, for resolving `x.method()` later.
    fn note_instance(&mut self, var: &str, value: Node<'_>) {
        let v = unwrap_expr(value);
        if v.kind() == "new_expression"
            && let Some(ctor) = v.child_by_field_name("constructor").filter(|c| is_plain_path(*c))
        {
            self.scan.instances.push((var.to_string(), callee_text(ctor, self.src())));
        }
    }

    fn c_style_for(&mut self, n: Node<'_>) {
        let src = self.src();
        let init = n.child_by_field_name("initializer");
        let cond = n.child_by_field_name("condition");
        let body = n.child_by_field_name("body");
        if let Some(i) = init {
            self.walk(i);
        }
        let mut bound = Vec::new();
        if let Some(i) = init {
            let mut c = i.walk();
            for d in i.named_children(&mut c) {
                let target = match d.kind() {
                    "variable_declarator" => d.child_by_field_name("name"),
                    "assignment_expression" => d.child_by_field_name("left"),
                    _ => None,
                };
                if let Some(t) = target {
                    pattern_names(t, src, &mut bound);
                }
            }
        }
        let mut info = IterInfo { is_range: true, ..IterInfo::default() };
        let cond_expr = cond
            .and_then(|c| if c.kind() == "expression_statement" { c.named_child(0) } else { Some(c) })
            .map(unwrap_expr)
            .filter(|c| c.kind() == "binary_expression");
        if let Some(cn) = cond_expr {
            let op = cn.child_by_field_name("operator").map_or("", |o| o.kind());
            if let (Some(right), true) = (cn.child_by_field_name("right").map(unwrap_expr), matches!(op, "<" | "<=")) {
                let is_length = right.kind() == "member_expression"
                    && right.child_by_field_name("property").is_some_and(|p| txt(p, src) == "length");
                if is_length {
                    if let Some(o) = right.child_by_field_name("object").filter(|o| is_plain_path(*o)) {
                        info = plain_iter(o, src);
                        info.is_range = true;
                    }
                } else if let Some(v) = int_value(right, src) {
                    info.small = (-16..=16).contains(&v);
                } else {
                    collect_idents(right, src, &mut info.roots);
                }
            }
        }
        let exits = body.is_some_and(contains_exit);
        self.begin_loop(LoopKind::For, n, info, bound, exits);
        if let Some(c) = cond {
            self.walk(c);
        }
        if let Some(inc) = n.child_by_field_name("increment") {
            self.walk(inc);
        }
        if let Some(b) = body {
            self.walk(b);
        }
        self.stack.pop();
    }

    fn for_in(&mut self, n: Node<'_>) {
        let src = self.src();
        let right = n.child_by_field_name("right");
        let left = n.child_by_field_name("left");
        let body = n.child_by_field_name("body");
        let is_await = has_token(n, "await");
        if let Some(r) = right {
            self.walk(r);
        }
        let info = right.map(|r| iter_info(r, src)).unwrap_or_default();
        let mut bound = Vec::new();
        if let Some(l) = left {
            pattern_names(l, src, &mut bound);
        }
        let exits = is_await || body.is_some_and(contains_exit);
        self.begin_loop(LoopKind::For, n, info, bound.clone(), exits);
        for b in &bound {
            self.bind_name(b);
        }
        if let Some(b) = body {
            self.walk(b);
        }
        self.stack.pop();
    }

    fn concat_fact(&mut self, n: Node<'_>, name: &str) {
        // A string of the module that the function adds to was made outside every loop.
        if !self.locals.contains(name) && self.w.module.containers.get(name) == Some(&Container::Str) {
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

    fn assignment(&mut self, n: Node<'_>) {
        let src = self.src();
        let right = n.child_by_field_name("right");
        if let Some(r) = right {
            self.walk(r);
        }
        let Some(l) = n.child_by_field_name("left") else { return };
        if let (true, Some(r)) = (l.kind() == "identifier", right) {
            let name = txt(l, src).to_string();
            self.note_instance(&name, r);
            self.note_value(&name, r, line_of(n));
            if !self.stack.is_empty() && grows(r, src, &name) {
                self.concat_fact(n, &name);
            }
        }
        self.walk_target(l, false);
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

    fn walk_target(&mut self, t: Node<'_>, aug: bool) {
        let src = self.src();
        let t = unwrap_expr(t);
        match t.kind() {
            "identifier" => {
                let name = txt(t, src).to_string();
                self.bind_name(&name);
                if self.params.contains(&name) {
                    self.param_assigned.insert(name.clone());
                }
                if self.is_module_var(&name) {
                    push_unique(&mut self.effects.writes_global, name.clone());
                    self.written.insert(name.clone());
                    if aug {
                        push_unique(&mut self.effects.reads_global, name);
                    }
                }
            }
            "member_expression" => {
                let evidence = one_line(txt(t, src), 60);
                if let Some(obj) = t.child_by_field_name("object") {
                    self.record_write_through(obj, &evidence, aug);
                    self.walk(obj);
                }
            }
            "subscript_expression" => {
                let evidence = one_line(txt(t, src), 60);
                if let Some(obj) = t.child_by_field_name("object") {
                    self.record_write_through(obj, &evidence, aug);
                    self.walk(obj);
                }
                if let Some(idx) = t.child_by_field_name("index") {
                    self.walk(idx);
                }
            }
            "object_pattern"
            | "array_pattern"
            | "assignment_pattern"
            | "object_assignment_pattern"
            | "rest_pattern"
            | "pair_pattern" => {
                let mut names = Vec::new();
                pattern_names(t, src, &mut names);
                for n in names {
                    if self.is_module_var(&n) {
                        push_unique(&mut self.effects.writes_global, n.clone());
                        self.written.insert(n.clone());
                    }
                    self.bind_in_loops(&n);
                }
            }
            _ => self.walk(t),
        }
    }

    fn record_write_through(&mut self, obj: Node<'_>, evidence: &str, aug: bool) {
        let src = self.src();
        let Some(root) = chain_root(obj) else { return };
        if root.kind() == "this" {
            if self.this_ok {
                let first = first_this_attr(obj, src).unwrap_or_else(|| evidence.to_string());
                push_unique(&mut self.effects.writes_self, first.clone());
                if aug {
                    push_unique(&mut self.effects.reads_self, first);
                }
            }
            return;
        }
        let root_name = txt(root, src);
        if self.params.contains(root_name) {
            self.param_mutations.push((root_name.to_string(), evidence.to_string()));
        } else if self.is_module_var(root_name) {
            push_unique(&mut self.effects.writes_global, evidence.to_string());
            self.written.insert(root_name.to_string());
        }
    }

    fn member(&mut self, n: Node<'_>, is_callee: bool) {
        let src = self.src();
        let obj = n.child_by_field_name("object");
        if let Some(o) = obj.filter(|o| o.kind() == "this") {
            if self.this_ok && !is_callee {
                let prop = n.child_by_field_name("property").map_or("", |p| txt(p, src));
                push_unique(&mut self.effects.reads_self, format!("{}.{prop}", txt(o, src)));
            }
            return;
        }
        if is_plain_path(n) && !is_callee {
            let written = callee_text(n, src);
            let v = js_state_name(&written);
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

    fn fact(&mut self, n: Node<'_>, input: FactInput) {
        let src = self.src();
        let root = input
            .callee
            .split(['.', '(', '['])
            .next()
            .filter(|r| !r.is_empty() && !r.starts_with('<') && !r.contains(' '))
            .map(str::to_string);
        let mut awaited = false;
        let mut p = n.parent();
        while let Some(par) = p {
            match par.kind() {
                "parenthesized_expression" | "non_null_expression" | "as_expression" => p = par.parent(),
                "await_expression" => {
                    awaited = true;
                    break;
                }
                _ => break,
            }
        }
        self.scan.calls.push(CallFact {
            callee: input.callee,
            canon: input.canon,
            line: line_of(n),
            loops: self.stack.clone(),
            awaited,
            args: input.args,
            root,
            recv_literal: input.recv_literal,
            io: input.io,
            is_new: input.is_new,
            source: one_line(txt(n, src), 100),
            once: !self.stack.is_empty() && leaves_for_good(n, self.stack.len()),
        });
    }

    fn shadows_builtin(&self, root: &str, position: usize) -> bool {
        Source::root(root).is_some()
            && !self.w.aliases.has(root)
            && volatile::lookup(self.w.module, &self.builtin_bindings, root, position).is_none()
    }

    fn volatile_call(&self, func: Node<'_>, is_new: bool, no_args: bool) -> bool {
        volatile::resolve(func, self.src(), self.w.module, &self.builtin_bindings)
            .is_some_and(|source| source.reads(is_new, no_args))
    }

    fn classify_call(&self, func: Node<'_>, written: &str, is_new: bool, no_args: bool) -> crate::tables::Verdict {
        let mut v = classify_js(written, self.w.aliases, is_new, no_args);
        if !v.nondeterministic
            && (!self.builtin_bindings.is_empty()
                || !self.w.module.sources.is_empty()
                || written.ends_with(".bind()")
                || written.contains('[')
                || written.ends_with(".call")
                || written.ends_with(".apply"))
        {
            v.nondeterministic = self.volatile_call(func, is_new, no_args);
        }
        v
    }

    fn note_effects(&mut self, node: Node<'_>, display: String, v: crate::tables::Verdict) {
        if v.io.is_some() {
            push_unique(&mut self.effects.io, display.clone());
        }
        if v.nondeterministic {
            let root = callee_root(display.strip_prefix("new ").unwrap_or(&display));
            if !self.shadows_builtin(root, node.start_byte()) {
                push_unique(&mut self.effects.nondeterministic, display);
            }
        }
    }

    fn canonical(&self, written: &str) -> String {
        match self.builtins.get(written) {
            Some(b) => (*b).to_string(),
            None => self.w.aliases.canonical(written),
        }
    }

    fn call(&mut self, n: Node<'_>) {
        let src = self.src();
        let Some(func) = n.child_by_field_name("function") else {
            self.walk_children(n);
            return;
        };
        let written = callee_text(func, src);
        let canon = self.canonical(&written).replace(".promises.", ".");
        let arg_nodes = call_args(n);
        let args: Vec<Arg> = arg_nodes.iter().map(|a| arg_info(*a, src)).collect();
        let verdict = self.classify_call(func, &written, false, args.is_empty());
        self.note_effects(n, written.clone(), verdict);
        let fu = unwrap_expr(func);
        let mut prop = "";
        if fu.kind() == "member_expression" {
            prop = fu.child_by_field_name("property").map_or("", |p| txt(p, src));
            if MUTATING.contains(&prop)
                && let Some(obj) = fu.child_by_field_name("object")
            {
                self.record_write_through(obj, &written, false);
            }
        }
        let recv_literal = fu.kind() == "member_expression"
            && fu.child_by_field_name("object").map(unwrap_expr).is_some_and(|o| {
                o.kind() == "call_expression" && {
                    let a = call_args(o);
                    !a.is_empty() && a.iter().all(|x| is_literal(*x, src))
                }
            });
        self.fact(n, FactInput { callee: written, canon, args, is_new: false, io: verdict.io, recv_literal });
        if fu.kind() == "member_expression" {
            self.member(fu, true);
        } else {
            self.walk(fu);
        }
        let lib = fu.kind() == "member_expression"
            && fu
                .child_by_field_name("object")
                .map(unwrap_expr)
                .is_some_and(|o| o.kind() == "identifier" && COLLECTION_LIBS.contains(&txt(o, src)));
        let iterates =
            fu.kind() == "member_expression" && (ITERATORS.contains(&prop) || (lib && LIB_ITERATORS.contains(&prop)));
        if !iterates {
            for a in arg_nodes {
                self.walk(a);
            }
            return;
        }
        self.iterator_args(n, fu, arg_nodes, lib, prop);
    }

    /// Can this argument be taken as the callback of an iterator method? A function expression always;
    /// a plain name only when it is known to be a function; ambiguous method names (`find`, `some`)
    /// never take a member expression.
    fn is_callback(&self, a: Node<'_>, ambiguous: bool) -> bool {
        let src = self.src();
        if self.volatile_call(a, false, false) {
            return true;
        }
        match a.kind() {
            k if is_function_node(k) => true,
            "identifier" => {
                let name = txt(a, src);
                self.local_fns.contains(name)
                    || self.builtins.contains_key(name)
                    || (!self.params.contains(name)
                        && !self.locals.contains(name)
                        && (self.w.module.defs.contains(name) || FUNCTION_GLOBALS.contains(&name)))
            }
            "member_expression" if !ambiguous => {
                COSTLY_BUILTINS.contains(&txt(a, src))
                    || chain_root(a)
                        .is_some_and(|r| r.kind() == "identifier" && self.w.module.defs.contains(txt(r, src)))
            }
            _ => false,
        }
    }

    /// The callback of `items.map(cb)` and friends runs once per item: one loop level. For the
    /// collection libraries (`_.map(items, cb)`) the collection is the first argument and the
    /// callback the first function after it. Arguments that are not callbacks are plain expressions.
    fn iterator_args(&mut self, call: Node<'_>, callee: Node<'_>, arg_nodes: Vec<Node<'_>>, lib: bool, prop: &str) {
        let src = self.src();
        let ambiguous = AMBIGUOUS_ITERATORS.contains(&prop);
        let info = if lib {
            arg_nodes.first().map(|a| iter_info(*a, src)).unwrap_or_default()
        } else {
            callee.child_by_field_name("object").map(unwrap_expr).map(|r| iter_info(r, src)).unwrap_or_default()
        };
        let cb_index = if lib {
            arg_nodes.iter().skip(1).position(|a| self.is_callback(unwrap_expr(*a), ambiguous)).map(|i| i + 1)
        } else {
            Some(0)
        };
        let total = matches!(prop, "reduce" | "reduceRight").then(|| self.string_total(&arg_nodes, cb_index)).flatten();
        for (i, a) in arg_nodes.into_iter().enumerate() {
            let a = unwrap_expr(a);
            if Some(i) != cb_index || !self.is_callback(a, ambiguous) {
                self.walk(a);
                continue;
            }
            let mut bound = Vec::new();
            if is_function_node(a.kind()) {
                param_local_names(a, src, &mut bound);
            }
            let it = IterInfo { over: info.over.clone(), roots: info.roots.clone(), is_range: false, small: false };
            self.begin_loop(LoopKind::Callback, call, it, bound, false);
            if matches!(a.kind(), "identifier" | "member_expression") || self.volatile_call(a, false, false) {
                // `items.map(parse)`: `parse` runs once per item.
                let cb = callee_text(a, src);
                let canon = self.canonical(&cb);
                let v = self.classify_call(a, &cb, false, false);
                self.note_effects(a, cb.clone(), v);
                self.fact(
                    a,
                    FactInput { callee: cb, canon, args: Vec::new(), is_new: false, io: v.io, recv_literal: false },
                );
            }
            let before = self.scan.concats.len();
            self.walk(a);
            if let Some(total) = &total {
                self.reducer_concats(a, total, before);
            }
            self.stack.pop();
        }
    }

    /// The name a reducer gives the string it builds, when `reduce` starts it from a string.
    fn string_total(&self, arg_nodes: &[Node<'_>], cb_index: Option<usize>) -> Option<String> {
        let src = self.src();
        let index = cb_index?;
        let start = unwrap_expr(*arg_nodes.get(index + 1)?);
        let is_string = is_string_expr(start, src)
            || is_derived_string(start, src)
            || (start.kind() == "identifier" && {
                let name = txt(start, src);
                self.scan.string_vars.contains_key(name)
                    || (!self.locals.contains(name) && self.w.module.containers.get(name) == Some(&Container::Str))
            });
        let callback = unwrap_expr(*arg_nodes.get(index)?);
        if !is_string || !is_function_node(callback.kind()) {
            return None;
        }
        let first = parse_params(callback, src).into_iter().next()?;
        Some(first.name)
    }

    /// Inside a reducer that builds a string, `total += x` and `return total + x` both add to it.
    /// The total is a name of its own: another `total` outside the callback says nothing about it.
    fn reducer_concats(&mut self, callback: Node<'_>, total: &str, before: usize) {
        let src = self.src();
        let own = format!("{total} #{}", self.scan.loops.len());
        for c in self.scan.concats.iter_mut().skip(before) {
            if c.name == total {
                c.name.clone_from(&own);
            }
        }
        let mut values = Vec::new();
        match callback.child_by_field_name("body") {
            Some(body) if body.kind() == "statement_block" => returned_values(body, &mut values),
            body => values.extend(body),
        }
        for value in values {
            if grows(value, src, total) {
                self.concat_fact(value, &own);
            }
        }
        self.scan.string_vars.insert(own, 0);
    }

    fn new_expr(&mut self, n: Node<'_>) {
        let src = self.src();
        let Some(ctor) = n.child_by_field_name("constructor") else {
            self.walk_children(n);
            return;
        };
        let written = callee_text(ctor, src);
        let canon = self.canonical(&written);
        let arg_nodes = call_args(n);
        let args: Vec<Arg> = arg_nodes.iter().map(|a| arg_info(*a, src)).collect();
        let verdict = self.classify_call(ctor, &written, true, args.is_empty());
        self.note_effects(n, format!("new {written}"), verdict);
        self.fact(n, FactInput { callee: written, canon, args, is_new: true, io: verdict.io, recv_literal: false });
        if ctor.kind() == "member_expression" {
            self.member(ctor, true);
        } else {
            self.walk(ctor);
        }
        for a in arg_nodes {
            self.walk(a);
        }
    }
}

#[cfg(test)]
mod local_function_tests {
    use super::*;

    #[test]
    fn collecting_bindings_preserves_nested_and_wrapped_function_names() {
        let src = "
            const outer = () => { function nested() {} return nested; };
            const wrapped = memo(forwardRef(() => 0));
            const C = class { m() { const inner = x => x; } };
            xs.map(x => { const callback = () => x; return callback(); });
            class D { m() { function helper() {} } }
            const clock = Date.now;
        ";
        let mut parser = tree_sitter::Parser::new();
        parser.set_language(&tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into()).unwrap();
        let tree = parser.parse(src, None).unwrap();
        let root = tree.root_node();
        assert!(!root.has_error());
        let mut expected = HashSet::new();
        collect_local_fns(root, src, &mut expected);
        let mut bound = Bound::default();
        collect_locals(root, src, &mut bound, root, root, &ModuleInfo::default());
        assert_eq!(bound.local_fns, expected);
        assert_eq!(expected.len(), 6);
        for name in ["outer", "nested", "wrapped", "inner", "callback", "helper"] {
            assert!(expected.contains(name));
        }
    }
}
