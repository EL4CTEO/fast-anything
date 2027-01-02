//! JavaScript and TypeScript (including JSX and TSX): symbols, imports, calls, loops, effects and
//! smells from a tree-sitter parse.

use crate::facts::{Facts, ScopeFacts, callee_root, keep_called};
use crate::heavy::{FastMap, FastSet, field_child, for_each_child, for_each_named_child};
use crate::model::{Arg, AwaitFact, CallFact, ConcatFact, Container, FnSpan, IoKind, LoopFact, LoopKind, Scan};
use crate::smells::{SymCtx, evaluate};
use crate::tables::{Aliases, classify_js, js_state_name, split_alias};
use crate::text::{body_hash, end_line_of, is_upper_case, line_of, one_line, push_unique, txt, u32_of};
use fa_core::graph::{CallSite, Effects, Import, LoopInfo, Param, Symbol, SymbolKind};
use std::collections::{HashMap, HashSet};
use std::num::NonZeroU16;
use tree_sitter::{LanguageRef, Node, TreeCursor};

mod volatile;
use volatile::{Bindings, Source};

#[derive(Clone, Copy)]
struct JsFields {
    name: Option<NonZeroU16>,
    value: Option<NonZeroU16>,
    object: Option<NonZeroU16>,
    property: Option<NonZeroU16>,
    function: Option<NonZeroU16>,
    arguments: Option<NonZeroU16>,
    constructor: Option<NonZeroU16>,
    left: Option<NonZeroU16>,
    right: Option<NonZeroU16>,
    operator: Option<NonZeroU16>,
    argument: Option<NonZeroU16>,
    body: Option<NonZeroU16>,
    parameters: Option<NonZeroU16>,
    parameter: Option<NonZeroU16>,
    pattern: Option<NonZeroU16>,
    kind_type: Option<NonZeroU16>,
    return_type: Option<NonZeroU16>,
    source: Option<NonZeroU16>,
    declaration: Option<NonZeroU16>,
    alias: Option<NonZeroU16>,
    key: Option<NonZeroU16>,
    index: Option<NonZeroU16>,
    initializer: Option<NonZeroU16>,
    condition: Option<NonZeroU16>,
    increment: Option<NonZeroU16>,
    consequence: Option<NonZeroU16>,
    alternative: Option<NonZeroU16>,
    handler: Option<NonZeroU16>,
    label: Option<NonZeroU16>,
}

impl JsFields {
    fn new(lang: LanguageRef<'_>) -> Self {
        let f = |s: &str| lang.field_id_for_name(s);
        Self {
            name: f("name"),
            value: f("value"),
            object: f("object"),
            property: f("property"),
            function: f("function"),
            arguments: f("arguments"),
            constructor: f("constructor"),
            left: f("left"),
            right: f("right"),
            operator: f("operator"),
            argument: f("argument"),
            body: f("body"),
            parameters: f("parameters"),
            parameter: f("parameter"),
            pattern: f("pattern"),
            kind_type: f("type"),
            return_type: f("return_type"),
            source: f("source"),
            declaration: f("declaration"),
            alias: f("alias"),
            key: f("key"),
            index: f("index"),
            initializer: f("initializer"),
            condition: f("condition"),
            increment: f("increment"),
            consequence: f("consequence"),
            alternative: f("alternative"),
            handler: f("handler"),
            label: f("label"),
        }
    }
}

fn is_mutating(name: &str) -> bool {
    matches!(
        name,
        "push"
            | "pop"
            | "shift"
            | "unshift"
            | "splice"
            | "sort"
            | "reverse"
            | "fill"
            | "set"
            | "delete"
            | "add"
            | "clear"
            | "copyWithin"
    )
}

/// Array methods whose callback runs once per element.
fn is_iterator(name: &str) -> bool {
    matches!(
        name,
        "forEach"
            | "map"
            | "filter"
            | "reduce"
            | "reduceRight"
            | "flatMap"
            | "some"
            | "every"
            | "find"
            | "findIndex"
            | "findLast"
            | "findLastIndex"
    )
}

/// Utility libraries whose iterator functions take the collection first and the callback after it.
fn is_collection_lib(name: &str) -> bool {
    matches!(name, "_" | "R" | "$" | "lodash" | "Ramda")
}

/// Extra names such libraries use for "run this once per item".
fn is_lib_iterator(name: &str) -> bool {
    matches!(name, "each" | "eachRight" | "mapValues" | "mapKeys" | "groupBy" | "sortBy" | "times")
}

/// Iterator names that other APIs share (`repo.find(id)`, `Model.some(...)`): they only count as a
/// loop when the argument is a function.
fn is_ambiguous_iterator(name: &str) -> bool {
    matches!(name, "find" | "findIndex" | "findLast" | "findLastIndex" | "some" | "every")
}

/// Global functions that are often passed straight to an iterator (`ids.map(Number)`).
fn is_function_global(name: &str) -> bool {
    matches!(
        name,
        "Boolean" | "Number" | "String" | "parseInt" | "parseFloat" | "BigInt" | "Symbol" | "structuredClone"
    )
}

/// Built-ins the loop rules care about: passed to an iterator (`lines.map(JSON.parse)`) they run once
/// per item, and a local name may stand for one (`const parse = JSON.parse`).
fn costly_builtin(name: &str) -> Option<&'static str> {
    match name {
        "JSON.parse" => Some("JSON.parse"),
        "JSON.stringify" => Some("JSON.stringify"),
        "structuredClone" => Some("structuredClone"),
        "RegExp" => Some("RegExp"),
        _ => None,
    }
}

fn is_costly_builtin(name: &str) -> bool {
    costly_builtin(name).is_some()
}

/// Methods that give a string back. Arrays have none of these but `toString` and `toLocaleString`,
/// which give a string as well.
fn is_string_method(name: &str) -> bool {
    matches!(
        name,
        "join"
            | "toString"
            | "toLocaleString"
            | "trim"
            | "trimStart"
            | "trimEnd"
            | "toUpperCase"
            | "toLowerCase"
            | "toLocaleUpperCase"
            | "toLocaleLowerCase"
            | "padStart"
            | "padEnd"
            | "repeat"
            | "toFixed"
            | "toPrecision"
            | "toISOString"
            | "stringify"
            | "charAt"
            | "substring"
            | "replace"
            | "replaceAll"
            | "normalize"
    )
}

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
    (0..n.child_count()).any(|i| n.child(i).is_some_and(|x| x.kind() == kind))
}

fn strip_type_colon(t: &str) -> String {
    one_line(t.trim_start().trim_start_matches(':').trim(), 120)
}

fn decorator_texts(n: Node<'_>, src: &str) -> Vec<String> {
    let mut out = Vec::new();
    for i in 0..n.child_count() {
        if let Some(ch) = n.child(i)
            && ch.kind() == "decorator"
        {
            out.push(one_line(txt(ch, src).trim_start_matches('@'), 120));
        }
    }
    out
}

// ----------------------------------------------------------------------------------------------
// patterns and parameters

fn pattern_names(n: Node<'_>, src: &str, f: &JsFields, out: &mut Vec<String>) {
    match n.kind() {
        "identifier" | "shorthand_property_identifier_pattern" => out.push(txt(n, src).to_string()),
        "object_pattern"
        | "array_pattern"
        | "rest_pattern"
        | "pair_pattern"
        | "assignment_pattern"
        | "object_assignment_pattern"
        | "parenthesized_expression" => {
            let count = n.named_child_count();
            if count <= 16 {
                for i in 0..count {
                    let Some(ch) = n.named_child(u32_of(i)) else { continue };
                    match n.kind() {
                        "pair_pattern" if field_child(n, f.value).is_none_or(|v| v.id() != ch.id()) => {}
                        "assignment_pattern" | "object_assignment_pattern"
                            if field_child(n, f.left).is_none_or(|v| v.id() != ch.id()) => {}
                        _ => pattern_names(ch, src, f, out),
                    }
                }
            } else {
                let mut c = n.walk();
                for ch in n.named_children(&mut c) {
                    match n.kind() {
                        "pair_pattern" if field_child(n, f.value).is_none_or(|v| v.id() != ch.id()) => {}
                        "assignment_pattern" | "object_assignment_pattern"
                            if field_child(n, f.left).is_none_or(|v| v.id() != ch.id()) => {}
                        _ => pattern_names(ch, src, f, out),
                    }
                }
            }
        }
        _ => {}
    }
}

fn parse_params(fnode: Node<'_>, src: &str, f: &JsFields) -> Vec<Param> {
    let mut out = Vec::new();
    if let Some(single) = field_child(fnode, f.parameter) {
        out.push(Param { name: txt(single, src).to_string(), ..Param::default() });
        return out;
    }
    let Some(p) = field_child(fnode, f.parameters) else { return out };
    let count = p.named_child_count();
    if count <= 16 {
        for i in 0..count {
            let Some(ch) = p.named_child(u32_of(i)) else { continue };
            parse_one_param(ch, src, f, &mut out);
        }
    } else {
        let mut c = p.walk();
        for ch in p.named_children(&mut c) {
            parse_one_param(ch, src, f, &mut out);
        }
    }
    out
}

fn parse_one_param(ch: Node<'_>, src: &str, f: &JsFields, out: &mut Vec<Param>) {
    let mut param = Param::default();
    let pattern = match ch.kind() {
        "required_parameter" | "optional_parameter" => {
            param.type_hint = field_child(ch, f.kind_type).map(|t| strip_type_colon(txt(t, src)));
            param.default = field_child(ch, f.value).map(|v| one_line(txt(v, src), 120));
            field_child(ch, f.pattern)
        }
        "assignment_pattern" => {
            param.default = field_child(ch, f.right).map(|v| one_line(txt(v, src), 120));
            field_child(ch, f.left)
        }
        "comment" => return,
        _ => Some(ch),
    };
    let Some(pat) = pattern else { return };
    match pat.kind() {
        "rest_pattern" => {
            param.variadic = true;
            param.name = pat.named_child(0).map(|x| txt(x, src).to_string()).unwrap_or_default();
        }
        "this" => return,
        "identifier" => param.name = txt(pat, src).to_string(),
        _ => param.name = one_line(txt(pat, src), 60),
    }
    if !param.name.is_empty() && param.name != "this" {
        out.push(param);
    }
}

fn param_local_names(fnode: Node<'_>, src: &str, f: &JsFields, out: &mut Vec<String>) {
    if let Some(single) = field_child(fnode, f.parameter) {
        pattern_names(single, src, f, out);
    }
    let Some(p) = field_child(fnode, f.parameters) else { return };
    let count = p.named_child_count();
    if count <= 16 {
        for i in 0..count {
            let Some(ch) = p.named_child(u32_of(i)) else { continue };
            match ch.kind() {
                "required_parameter" | "optional_parameter" => {
                    if let Some(pat) = field_child(ch, f.pattern) {
                        pattern_names(pat, src, f, out);
                    }
                }
                _ => pattern_names(ch, src, f, out),
            }
        }
    } else {
        let mut c = p.walk();
        for ch in p.named_children(&mut c) {
            match ch.kind() {
                "required_parameter" | "optional_parameter" => {
                    if let Some(pat) = field_child(ch, f.pattern) {
                        pattern_names(pat, src, f, out);
                    }
                }
                _ => pattern_names(ch, src, f, out),
            }
        }
    }
}

// ----------------------------------------------------------------------------------------------
// expressions

fn write_callee_text(n: Node<'_>, src: &str, f: &JsFields, out: &mut String) {
    match n.kind() {
        "identifier" | "this" | "super" | "property_identifier" => out.push_str(txt(n, src)),
        "member_expression" => {
            if let Some(obj) = field_child(n, f.object) {
                write_callee_text(obj, src, f, out);
            }
            out.push('.');
            if let Some(prop) = field_child(n, f.property) {
                out.push_str(txt(prop, src));
            }
        }
        "call_expression" => {
            if let Some(fn_node) = field_child(n, f.function) {
                write_callee_text(fn_node, src, f, out);
            }
            out.push_str("()");
        }
        "new_expression" => {
            out.push_str("new ");
            if let Some(ctor) = field_child(n, f.constructor) {
                write_callee_text(ctor, src, f, out);
            }
        }
        "subscript_expression" => {
            if let Some(obj) = field_child(n, f.object) {
                write_callee_text(obj, src, f, out);
            }
            out.push_str("[...]");
        }
        "parenthesized_expression"
        | "await_expression"
        | "non_null_expression"
        | "as_expression"
        | "satisfies_expression" => {
            if let Some(x) = n.named_child(0) {
                write_callee_text(x, src, f, out);
            }
        }
        "string" | "template_string" => out.push_str("<str>"),
        "array" => out.push_str("<array>"),
        "object" => out.push_str("<object>"),
        "number" => out.push_str("<num>"),
        "regex" => out.push_str("<regex>"),
        _ => out.push_str("<expr>"),
    }
}

fn callee_text(n: Node<'_>, src: &str, f: &JsFields) -> String {
    let mut out = String::new();
    write_callee_text(n, src, f, &mut out);
    out
}

fn is_plain_path(n: Node<'_>, f: &JsFields) -> bool {
    match n.kind() {
        "identifier" | "this" => true,
        "member_expression" => field_child(n, f.object).is_some_and(|o| is_plain_path(o, f)),
        "non_null_expression" => n.named_child(0).is_some_and(|c| is_plain_path(c, f)),
        _ => false,
    }
}

fn chain_root<'t>(mut n: Node<'t>, f: &JsFields) -> Option<Node<'t>> {
    loop {
        match n.kind() {
            "identifier" | "this" => return Some(n),
            "member_expression" | "subscript_expression" => n = field_child(n, f.object)?,
            "call_expression" => n = field_child(n, f.function)?,
            "parenthesized_expression" | "non_null_expression" | "as_expression" | "await_expression" => {
                n = n.named_child(0)?
            }
            _ => return None,
        }
    }
}

fn is_literal(n: Node<'_>, src: &str, f: &JsFields) -> bool {
    match n.kind() {
        "number" | "true" | "false" | "null" | "regex" | "undefined" | "string" => true,
        "template_string" => {
            (0..n.child_count()).all(|i| n.child(i).is_none_or(|x| x.kind() != "template_substitution"))
        }
        "identifier" => txt(n, src) == "undefined",
        "unary_expression" => field_child(n, f.argument).is_some_and(|a| is_literal(a, src, f)),
        "parenthesized_expression" | "as_expression" | "non_null_expression" => {
            n.named_child(0).is_some_and(|a| is_literal(a, src, f))
        }
        "array" => (0..n.named_child_count()).all(|i| n.named_child(u32_of(i)).is_none_or(|x| is_literal(x, src, f))),
        _ => false,
    }
}

fn int_value(n: Node<'_>, src: &str, f: &JsFields) -> Option<i64> {
    match n.kind() {
        "number" => txt(n, src).replace('_', "").parse().ok(),
        "unary_expression" => {
            let v = int_value(field_child(n, f.argument)?, src, f)?;
            txt(n, src).trim_start().starts_with('-').then_some(-v)
        }
        _ => None,
    }
}

fn collect_idents<'t>(n: Node<'t>, src: &str, f: &JsFields, out: &mut Vec<String>, walk: &mut TreeCursor<'t>) {
    match n.kind() {
        "identifier" | "shorthand_property_identifier" => {
            let t = txt(n, src);
            if !out.iter().any(|s| s == t) {
                out.push(t.to_string());
            }
        }
        "this" | "type_annotation" | "type_arguments" => {}
        "member_expression" => {
            if let Some(o) = field_child(n, f.object) {
                collect_idents(o, src, f, out, walk);
            }
        }
        "pair" => {
            if let Some(v) = field_child(n, f.value) {
                collect_idents(v, src, f, out, walk);
            }
        }
        k if is_function_node(k) => {}
        _ => {
            let count = n.named_child_count();
            if count > 0 {
                if count <= 16 {
                    for i in 0..count {
                        if let Some(ch) = n.named_child(u32_of(i)) {
                            collect_idents(ch, src, f, out, walk);
                        }
                    }
                } else {
                    for_each_child(walk, true, |ch, walk| {
                        collect_idents(ch, src, f, out, walk);
                    });
                }
            }
        }
    }
}

fn collect_idents_root(n: Node<'_>, src: &str, f: &JsFields, out: &mut Vec<String>) {
    match n.kind() {
        "identifier" | "shorthand_property_identifier" => {
            let t = txt(n, src);
            if !out.iter().any(|s| s == t) {
                out.push(t.to_string());
            }
            return;
        }
        "this"
        | "type_annotation"
        | "type_arguments"
        | "string"
        | "number"
        | "true"
        | "false"
        | "null"
        | "undefined"
        | "property_identifier" => return,
        k if is_function_node(k) => return,
        _ => {}
    }
    if n.named_child_count() > 0 {
        let mut walk = n.walk();
        collect_idents(n, src, f, out, &mut walk);
    }
}

fn arg_info(n: Node<'_>, src: &str, f: &JsFields) -> Arg {
    let mut roots = Vec::new();
    collect_idents_root(n, src, f, &mut roots);
    let literal = is_literal(n, src, f);
    let is_str = n.kind() == "string" || (n.kind() == "template_string" && literal);
    Arg {
        text: one_line(txt(n, src), 80),
        literal,
        is_str,
        int: int_value(n, src, f),
        roots,
        func: is_function_node(unwrap_expr(n).kind()),
    }
}

fn container_from(n: Node<'_>, src: &str, f: &JsFields) -> Option<Container> {
    let n = unwrap_expr(n);
    match n.kind() {
        "new_expression" => match field_child(n, f.constructor).map(|c| txt(c, src))? {
            "Set" | "WeakSet" => Some(Container::Set),
            "Map" | "WeakMap" => Some(Container::Dict),
            "Array" => Some(Container::List),
            _ => None,
        },
        "object" => Some(Container::Dict),
        "array" => Some(if is_tiny_literal_array(n, f) { Container::Tiny } else { Container::List }),
        "string" | "template_string" => Some(Container::Str),
        "call_expression" => {
            let callee = txt(field_child(n, f.function)?, src);
            match callee {
                "String" => Some(Container::Str),
                "Array.from" | "Array.of" | "Object.keys" | "Object.values" | "Object.entries" => Some(Container::List),
                "Object.create" | "Object.fromEntries" => Some(Container::Dict),
                _ => {
                    let member = callee.rsplit_once('.').map(|(_, m)| m);
                    if member.is_some_and(is_string_method) {
                        return Some(Container::Str);
                    }
                    matches!(member, Some("map" | "filter" | "flatMap" | "split")).then_some(Container::List)
                }
            }
        }
        "binary_expression" => is_derived_string(n, src, f).then_some(Container::Str),
        _ => None,
    }
}

/// An array written out as one to seven literals (`["a", "b"]`): too small for a search to matter.
fn is_tiny_literal_array(n: Node<'_>, f: &JsFields) -> bool {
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
        let ok = matches!(x.kind(), "string" | "number" | "true" | "false" | "null")
            || (x.kind() == "unary_expression" && field_child(x, f.argument).is_some_and(|y| y.kind() == "number"));
        if !ok {
            return false;
        }
    }
    (1..8).contains(&count)
}

/// The arguments of `x.slice(..)` take a few items whatever `x` holds: a small whole number as the
/// end (`slice(0, 2)`) or one small negative start (`slice(-3)`). `slice(1)` still walks the rest.
fn small_slice_args(args: &[Node<'_>], src: &str, f: &JsFields) -> bool {
    let small = |n: Node<'_>| int_value(n, src, f).filter(|v| (-16..=16).contains(v));
    match args {
        [only] => small(*only).is_some_and(|v| v < 0),
        [start, stop] => small(*start).is_some() && small(*stop).is_some(),
        _ => false,
    }
}

fn is_string_expr(n: Node<'_>, src: &str, f: &JsFields) -> bool {
    let n = unwrap_expr(n);
    match n.kind() {
        "string" | "template_string" => true,
        "call_expression" => field_child(n, f.function).is_some_and(|fn_node| txt(fn_node, src) == "String"),
        _ => false,
    }
}

/// A string made from other values: a `+` chain with a string in it, or a method that gives one.
fn is_derived_string(n: Node<'_>, src: &str, f: &JsFields) -> bool {
    let n = unwrap_expr(n);
    match n.kind() {
        "binary_expression" => {
            let mut parts = Vec::new();
            plus_operands(n, f, &mut parts);
            parts.len() > 1 && parts.iter().any(|p| is_string_expr(*p, src, f))
        }
        "call_expression" => field_child(n, f.function)
            .map(unwrap_expr)
            .filter(|fn_node| fn_node.kind() == "member_expression")
            .and_then(|fn_node| field_child(fn_node, f.property))
            .is_some_and(|p| is_string_method(txt(p, src))),
        _ => false,
    }
}

/// The values a chain of `+` adds up: `a + b + c` gives `a`, `b` and `c`.
fn plus_operands<'t>(n: Node<'t>, f: &JsFields, out: &mut Vec<Node<'t>>) {
    let n = unwrap_expr(n);
    if n.kind() == "binary_expression"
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
/// `` `${name}x` ``, `name.concat(x)`, or a choice between such values.
fn grows(n: Node<'_>, src: &str, f: &JsFields, name: &str) -> bool {
    let n = unwrap_expr(n);
    let is_name = |x: Node<'_>| {
        let x = unwrap_expr(x);
        x.kind() == "identifier" && txt(x, src) == name
    };
    match n.kind() {
        "binary_expression" => {
            let mut parts = Vec::new();
            plus_operands(n, f, &mut parts);
            parts.len() > 1 && parts.into_iter().any(is_name)
        }
        "template_string" => {
            let count = n.named_child_count();
            let has_sub = (0..count).any(|i| {
                n.named_child(u32_of(i))
                    .is_some_and(|k| k.kind() == "template_substitution" && k.named_child(0).is_some_and(is_name))
            });
            has_sub && !(count == 1 && txt(n, src).len() == name.len() + 5)
        }
        "call_expression" => field_child(n, f.function).map(unwrap_expr).is_some_and(|fn_node| {
            fn_node.kind() == "member_expression"
                && field_child(fn_node, f.object).is_some_and(is_name)
                && field_child(fn_node, f.property).is_some_and(|p| txt(p, src) == "concat")
        }),
        "ternary_expression" => [f.consequence, f.alternative]
            .into_iter()
            .any(|id| field_child(n, id).is_some_and(|x| grows(x, src, f, name))),
        _ => false,
    }
}

fn mentions(n: Node<'_>, src: &str, name: &str) -> bool {
    if n.kind() == "identifier" {
        return txt(n, src) == name;
    }
    (0..n.named_child_count()).any(|i| n.named_child(u32_of(i)).is_some_and(|x| mentions(x, src, name)))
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
    for i in 0..n.named_child_count() {
        if let Some(x) = n.named_child(u32_of(i)) {
            returned_values(x, out);
        }
    }
}

#[derive(Default)]
struct IterInfo {
    over: Option<String>,
    roots: Vec<String>,
    is_range: bool,
    small: bool,
}

fn plain_iter(n: Node<'_>, src: &str, f: &JsFields) -> IterInfo {
    let mut info = IterInfo { over: Some(callee_text(n, src, f)), ..IterInfo::default() };
    if let Some(r) = chain_root(n, f) {
        info.roots = vec![txt(r, src).to_string()];
    }
    info
}

fn iter_info(n: Node<'_>, src: &str, f: &JsFields) -> IterInfo {
    let n = unwrap_expr(n);
    if is_plain_path(n, f) {
        return plain_iter(n, src, f);
    }
    if n.kind() == "call_expression"
        && let Some(fn_node) = field_child(n, f.function)
    {
        let callee = callee_text(fn_node, src, f);
        let mut args: Vec<Node<'_>> = Vec::new();
        if let Some(a) = field_child(n, f.arguments) {
            for i in 0..a.named_child_count() {
                if let Some(x) = a.named_child(u32_of(i)) {
                    args.push(x);
                }
            }
        }
        if matches!(callee.as_str(), "Object.keys" | "Object.values" | "Object.entries" | "Array.from")
            && args.len() == 1
        {
            let inner = iter_info(args[0], src, f);
            if inner.over.is_some() {
                return inner;
            }
        }
        if fn_node.kind() == "member_expression" {
            let m = field_child(fn_node, f.property).map_or("", |p| txt(p, src));
            // `x.entries()`, `x.slice(n)`: a view of `x`. The bounds of a slice only say how much of
            // it, so they are not part of where the collection comes from. A slice of a few items
            // (`x.slice(0, 2)`) is still named, but it is not a pass over `x`.
            if (args.is_empty() && matches!(m, "entries" | "keys" | "values")) || m == "slice" {
                let inner = field_child(fn_node, f.object).map(|o| iter_info(o, src, f));
                if let Some(mut inner) = inner.filter(|i| i.over.is_some()) {
                    inner.small = inner.small || (m == "slice" && small_slice_args(&args, src, f));
                    return inner;
                }
            }
        }
    }
    if n.kind() == "array" {
        // `[...x]`: a copy of `x`.
        let mut only: Option<Node<'_>> = None;
        let mut count = 0usize;
        for i in 0..n.named_child_count() {
            let Some(x) = n.named_child(u32_of(i)) else { continue };
            if x.kind() == "comment" {
                continue;
            }
            count += 1;
            if count > 1 {
                break;
            }
            only = Some(x);
        }
        if count == 1
            && let Some(only) = only
            && only.kind() == "spread_element"
            && let Some(inner) = only.named_child(0).map(|v| iter_info(v, src, f)).filter(|i| i.over.is_some())
        {
            return inner;
        }
    }
    let mut info = IterInfo::default();
    collect_idents_root(n, src, f, &mut info.roots);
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
    (0..n.child_count())
        .any(|i| n.child(i).is_some_and(|x| x.kind() == "type" || (x.is_error() && txt(x, src).trim() == "type")))
}

fn require_call<'t>(n: Node<'t>, src: &str, f: &JsFields) -> Option<(String, Node<'t>)> {
    let n = unwrap_expr(n);
    if n.kind() != "call_expression" {
        return None;
    }
    let fn_node = field_child(n, f.function)?;
    if fn_node.kind() != "identifier" || txt(fn_node, src) != "require" {
        return None;
    }
    let first = field_child(n, f.arguments)?.named_child(0)?;
    Some((string_value(first, src)?, n))
}

#[derive(Default)]
struct ImportScan {
    out: Vec<Import>,
    type_lines: Vec<u32>,
    /// local name -> (module, original name), for `import {a} from 'x'; export {a}`.
    bound: FastMap<String, (String, String)>,
    local_exports: Vec<(String, String, u32)>,
    local_default: Option<String>,
}

impl ImportScan {
    fn bind(&mut self, local: &str, module: &str, orig: &str) {
        self.bound.insert(local.to_string(), (module.to_string(), orig.to_string()));
    }

    fn import_statement(&mut self, n: Node<'_>, src: &str, f: &JsFields, in_fn: bool) {
        let Some(module) = field_child(n, f.source).and_then(|s| string_value(s, src)) else {
            // `import x = require("m")`
            for i in 0..n.child_count() {
                if let Some(ch) = n.child(i)
                    && ch.kind() == "import_require_clause"
                {
                    let id = ch.named_child(0).map(|x| txt(x, src).to_string()).unwrap_or_default();
                    let m = (0..ch.named_child_count())
                        .find_map(|j| ch.named_child(u32_of(j)).and_then(|x| string_value(x, src)))
                        .unwrap_or_default();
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
        if let Some(clause) = (0..n.child_count()).find_map(|i| n.child(i).filter(|x| x.kind() == "import_clause")) {
            for i in 0..clause.named_child_count() {
                let Some(part) = clause.named_child(u32_of(i)) else { continue };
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
                        let cnt = part.named_child_count();
                        if cnt <= 16 {
                            for j in 0..cnt {
                                if let Some(spec) = part.named_child(u32_of(j)) {
                                    self.import_specifier(spec, src, f, &module, &mut names);
                                }
                            }
                        } else {
                            let mut ccc = part.walk();
                            for spec in part.named_children(&mut ccc) {
                                self.import_specifier(spec, src, f, &module, &mut names);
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

    fn import_specifier(&mut self, spec: Node<'_>, src: &str, f: &JsFields, module: &str, names: &mut Vec<String>) {
        if spec.kind() != "import_specifier" || is_type_only(spec, src) {
            return;
        }
        let orig = field_child(spec, f.name).map(|x| txt(x, src).to_string()).unwrap_or_default();
        match field_child(spec, f.alias) {
            Some(a) => {
                let local = txt(a, src).to_string();
                self.bind(&local, module, &orig);
                names.push(format!("{orig} as {local}"));
            }
            None => {
                self.bind(&orig, module, &orig);
                names.push(orig);
            }
        }
    }

    fn export_statement(&mut self, n: Node<'_>, src: &str, f: &JsFields, in_fn: bool) -> bool {
        if let Some(module) = field_child(n, f.source).and_then(|s| string_value(s, src)) {
            if is_type_only(n, src) {
                return true;
            }
            let mut names: Vec<String> = Vec::new();
            let mut types = false;
            for i in 0..n.child_count() {
                let Some(ch) = n.child(i) else { continue };
                match ch.kind() {
                    "export_clause" => {
                        for j in 0..ch.named_child_count() {
                            let Some(spec) = ch.named_child(u32_of(j)) else { continue };
                            if spec.kind() != "export_specifier" {
                                continue;
                            }
                            if has_token(spec, "type") {
                                types = true;
                                continue;
                            }
                            let orig = field_child(spec, f.name).map(|x| txt(x, src).to_string()).unwrap_or_default();
                            match field_child(spec, f.alias) {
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
            let local = field_child(n, f.declaration)
                .and_then(|decl| field_child(decl, f.name))
                .or_else(|| field_child(n, f.value).map(unwrap_expr).filter(|v| v.kind() == "identifier"));
            self.local_default = local.map(|v| txt(v, src).to_owned());
        }
        if n.parent().is_some_and(|p| p.kind() == "program") && !is_type_only(n, src) {
            for i in 0..n.child_count() {
                let Some(ch) = n.child(i) else { continue };
                if ch.kind() == "export_clause" {
                    for j in 0..ch.named_child_count() {
                        let Some(spec) = ch.named_child(u32_of(j)) else { continue };
                        if spec.kind() != "export_specifier" || has_token(spec, "type") {
                            continue;
                        }
                        let orig = field_child(spec, f.name).map(|x| txt(x, src).to_string()).unwrap_or_default();
                        let exported =
                            field_child(spec, f.alias).map_or_else(|| orig.clone(), |a| txt(a, src).to_string());
                        self.local_exports.push((orig, exported, line_of(n)));
                    }
                }
            }
        }
        false
    }

    fn declarator(&mut self, n: Node<'_>, src: &str, f: &JsFields, in_fn: bool) -> bool {
        let (Some(name), Some(value)) = (field_child(n, f.name), field_child(n, f.value)) else {
            return false;
        };
        // const x = require('m').prop  /  const x = require('m')
        let v = unwrap_expr(value);
        let (call, prop) = if v.kind() == "member_expression" {
            (field_child(v, f.object), field_child(v, f.property).map(|p| txt(p, src).to_string()))
        } else {
            (Some(v), None)
        };
        let Some((module, _)) = call.and_then(|c| require_call(c, src, f)) else { return false };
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
                for i in 0..name.named_child_count() {
                    let Some(part) = name.named_child(u32_of(i)) else { continue };
                    match part.kind() {
                        "shorthand_property_identifier_pattern" => {
                            let t = txt(part, src).to_string();
                            self.bind(&t, &module, &t);
                            names.push(t);
                        }
                        "pair_pattern" => {
                            let key = field_child(part, f.key).map(|k| txt(k, src).to_string()).unwrap_or_default();
                            let local = field_child(part, f.value).map(|v| txt(v, src).to_string()).unwrap_or_default();
                            self.bind(&local, &module, &key);
                            names.push(format!("{key} as {local}"));
                        }
                        "object_assignment_pattern" => {
                            if let Some(l) = field_child(part, f.left) {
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

    fn go<'t>(&mut self, n: Node<'t>, src: &str, f: &JsFields, in_fn: bool, walk: &mut TreeCursor<'t>) {
        match n.kind() {
            "import_statement" => return self.import_statement(n, src, f, in_fn),
            "export_statement" => {
                if self.export_statement(n, src, f, in_fn) {
                    return;
                }
            }
            "variable_declarator" => {
                if self.declarator(n, src, f, in_fn) {
                    return;
                }
            }
            "call_expression" => {
                // A bare `require("./side-effect")` statement.
                if let Some((module, call)) = require_call(n, src, f) {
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
                let is_module_exports = field_child(n, f.left).map(|l| txt(l, src)) == Some("module.exports");
                if let (true, Some((module, _))) =
                    (is_module_exports, field_child(n, f.right).and_then(|r| require_call(r, src, f)))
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
            "type_annotation"
            | "type_arguments"
            | "type_parameters"
            | "interface_declaration"
            | "type_alias_declaration"
            | "enum_declaration"
            | "string"
            | "comment"
            | "regex"
            | "number"
            | "true"
            | "false"
            | "null" => return,
            "template_string"
                if (0..n.named_child_count())
                    .all(|i| n.named_child(u32_of(i)).is_none_or(|c| c.kind() != "template_substitution")) =>
            {
                return;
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
        for_each_child(walk, true, |ch, walk| {
            self.go(ch, src, f, inner, walk);
        });
    }
}

fn collect_imports(root: Node<'_>, src: &str, f: &JsFields, facts: &mut Facts) -> (Vec<Import>, Vec<u32>) {
    if !src.contains("import") && !src.contains("export") && !src.contains("require") {
        return (Vec::new(), Vec::new());
    }
    let mut scan = ImportScan::default();
    let mut walk = root.walk();
    scan.go(root, src, f, false, &mut walk);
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
    let renamed: FastSet<_> = facts.local_exports.iter().filter(|(a, b)| a != b).map(|(a, _)| a.clone()).collect();
    facts.local_exports.retain(|(local, _)| renamed.contains(local));
    if !renamed.is_empty() {
        let mut direct = |node: Node<'_>| {
            if let Some(name) = field_child(node, f.name).map(|n| txt(n, src))
                && renamed.contains(name)
            {
                facts.local_exports.push((name.into(), name.into()));
            }
        };
        for i in 0..root.named_child_count() {
            let Some(stmt) = root.named_child(u32_of(i)) else { continue };
            if stmt.kind() != "export_statement" || has_token(stmt, "default") {
                continue;
            }
            let Some(decl) = field_child(stmt, f.declaration) else { continue };
            match decl.kind() {
                "function_declaration"
                | "generator_function_declaration"
                | "class_declaration"
                | "abstract_class_declaration" => direct(decl),
                "lexical_declaration" | "variable_declaration" => {
                    for j in 0..decl.named_child_count() {
                        if let Some(d) = decl.named_child(u32_of(j))
                            && d.kind() == "variable_declarator"
                        {
                            direct(d);
                        }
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
    vars: FastSet<String>,
    /// Names bound to functions, classes or imports at module level.
    defs: FastSet<String>,
    /// Methods and objects bound to a known source of time or randomness.
    sources: Bindings,
    containers: HashMap<String, Container>,
    mutated: FastSet<String>,
    /// Local names the file exports (`export { a }`, `module.exports = { a }`, `exports.a = a`).
    exported: FastSet<String>,
    /// The local name exported as the default: `export default a`, `export { a as default }`,
    /// `module.exports = a`.
    default_name: Option<String>,
}

fn scan_module(root: Node<'_>, src: &str, f: &JsFields, imports: &[Import]) -> ModuleInfo {
    let mut m = ModuleInfo::default();
    for imp in imports {
        for entry in imp.names.iter().filter(|e| !e.starts_with("export")) {
            let (orig, alias) = split_alias(entry);
            m.defs.insert(alias.unwrap_or(orig).to_string());
        }
    }
    for i in 0..root.named_child_count() {
        if let Some(stmt) = root.named_child(u32_of(i)) {
            module_stmt(stmt, src, f, &mut m);
        }
    }
    m
}

fn module_value_decl(n: Node<'_>, src: &str, f: &JsFields, m: &mut ModuleInfo) {
    for i in 0..n.named_child_count() {
        let Some(d) = n.named_child(u32_of(i)) else { continue };
        if d.kind() != "variable_declarator" {
            continue;
        }
        let Some(name) = field_child(d, f.name) else { continue };
        let mut names = Vec::new();
        pattern_names(name, src, f, &mut names);
        let value = field_child(d, f.value).map(unwrap_expr);
        let is_def = value.is_some_and(|v| {
            is_function_node(v.kind())
                || matches!(v.kind(), "class" | "class_declaration")
                || require_call(v, src, f).is_some()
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
                if let Some(k) = value.and_then(|v| container_from(v, src, f)) {
                    m.containers.insert(nm.clone(), k);
                }
                m.vars.insert(nm);
            }
        }
    }
}

fn mark_exported_value(v: Node<'_>, src: &str, f: &JsFields, m: &mut ModuleInfo) {
    let v = unwrap_expr(v);
    match v.kind() {
        "identifier" => {
            m.exported.insert(txt(v, src).to_string());
        }
        "object" => {
            for i in 0..v.named_child_count() {
                let Some(p) = v.named_child(u32_of(i)) else { continue };
                match p.kind() {
                    "shorthand_property_identifier" => {
                        m.exported.insert(txt(p, src).to_string());
                    }
                    "pair" => {
                        if let Some(val) = field_child(p, f.value).map(unwrap_expr).filter(|x| x.kind() == "identifier")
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

fn module_stmt(n: Node<'_>, src: &str, f: &JsFields, m: &mut ModuleInfo) {
    match n.kind() {
        "lexical_declaration" | "variable_declaration" => module_value_decl(n, src, f, m),
        "function_declaration"
        | "generator_function_declaration"
        | "class_declaration"
        | "abstract_class_declaration" => {
            if let Some(nm) = field_child(n, f.name) {
                let name = txt(nm, src);
                if Source::root(name).is_some() || m.sources.contains(name) {
                    m.sources.declare(name, volatile::module_scope(n, src), None);
                }
                m.defs.insert(name.to_string());
            }
        }
        "export_statement" => {
            let is_default = has_token(n, "default");
            for i in 0..n.child_count() {
                let Some(ch) = n.child(i) else { continue };
                match ch.kind() {
                    "export_clause" if field_child(n, f.source).is_none() && !is_type_only(n, src) => {
                        for j in 0..ch.named_child_count() {
                            let Some(spec) = ch.named_child(u32_of(j)) else { continue };
                            if spec.kind() != "export_specifier" || has_token(spec, "type") {
                                continue;
                            }
                            if let Some(nm) = field_child(spec, f.name) {
                                m.exported.insert(txt(nm, src).to_string());
                                if field_child(spec, f.alias).is_some_and(|a| txt(a, src) == "default") {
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
                    | "abstract_class_declaration" => module_stmt(ch, src, f, m),
                    _ => {}
                }
            }
            if let (Some(v), true) = (field_child(n, f.value), is_default) {
                mark_exported_value(v, src, f, m);
            }
        }
        "expression_statement" => {
            let Some(e) = n.named_child(0) else { return };
            match e.kind() {
                "assignment_expression" => {
                    let (Some(l), Some(r)) = (field_child(e, f.left), field_child(e, f.right)) else {
                        return;
                    };
                    let lt = txt(l, src);
                    if lt == "module.exports" || lt.starts_with("module.exports.") || lt.starts_with("exports.") {
                        mark_exported_value(r, src, f, m);
                        let plain = unwrap_expr(r);
                        if lt == "module.exports" && plain.kind() == "identifier" {
                            m.default_name = Some(txt(plain, src).to_string());
                        }
                    } else if matches!(l.kind(), "subscript_expression" | "member_expression") {
                        if let Some(root) = chain_root(l, f) {
                            m.mutated.insert(txt(root, src).to_string());
                        }
                    } else if l.kind() == "identifier" {
                        if let Some(source) = volatile::resolve(r, src, m, &m.sources) {
                            m.sources.declare(lt, 0..src.len(), Some(source));
                        }
                        m.mutated.insert(lt.to_string());
                    }
                }
                "call_expression" | "augmented_assignment_expression" | "update_expression" => {
                    let mut call_walk = e.walk();
                    module_calls(e, src, f, m, &mut call_walk);
                }
                _ => {}
            }
        }
        "if_statement" | "try_statement" | "for_statement" | "for_in_statement" | "while_statement"
        | "statement_block" | "else_clause" | "catch_clause" => {
            for i in 0..n.named_child_count() {
                if let Some(ch) = n.named_child(u32_of(i)) {
                    module_stmt(ch, src, f, m);
                }
            }
        }
        _ => {}
    }
}

fn module_calls<'t>(n: Node<'t>, src: &str, f: &JsFields, m: &mut ModuleInfo, walk: &mut TreeCursor<'t>) {
    if is_function_node(n.kind()) {
        return;
    }
    match n.kind() {
        "call_expression" => {
            if let Some(fn_node) = field_child(n, f.function).filter(|fn_node| fn_node.kind() == "member_expression") {
                let prop = field_child(fn_node, f.property).map_or("", |p| txt(p, src));
                if is_mutating(prop)
                    && let Some(r) = field_child(fn_node, f.object).and_then(|o| chain_root(o, f))
                {
                    m.mutated.insert(txt(r, src).to_string());
                }
            }
        }
        "augmented_assignment_expression" | "update_expression" => {
            if let Some(r) =
                field_child(n, f.left).or_else(|| field_child(n, f.argument)).and_then(|a| chain_root(a, f))
            {
                m.mutated.insert(txt(r, src).to_string());
            }
        }
        _ => {}
    }
    for_each_child(walk, true, |ch, walk| {
        module_calls(ch, src, f, m, walk);
    });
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
    f: JsFields,
    enclosing: Option<std::rc::Rc<Bindings>>,
    aliases: &'a Aliases,
    module: &'a ModuleInfo,
    symbols: Vec<Symbol>,
    written_globals: FastSet<String>,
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
    let f = JsFields::new(root.language());
    let mut facts = Facts::default();
    let (mut imports, type_lines) = collect_imports(root, src, &f, &mut facts);
    let aliases = Aliases::from_imports(&imports, true);
    let module = scan_module(root, src, &f, &imports);
    let mut w = Walker {
        src,
        f,
        enclosing: None,
        aliases: &aliases,
        module: &module,
        symbols: Vec::new(),
        written_globals: FastSet::default(),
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
    let mut walk = root.walk();
    w.visit(root, &top, &mut walk);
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
    crate::heavy::mark_heavy_imports_skipping(root, src, &imports, &mut symbols, true, &type_lines);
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

/// True when the import binds `name` locally.
fn import_binds(imp: &Import, name: &str) -> bool {
    imp.names.iter().filter(|e| !e.starts_with("export") && e.as_str() != "*").any(|e| {
        let (orig, alias) = split_alias(e);
        alias.unwrap_or(orig) == name
    })
}

/// The base class written in `class A extends B` (a plain dotted name), if any.
fn class_bases(node: Node<'_>, src: &str, f: &JsFields) -> Vec<String> {
    let Some(heritage) = (0..node.child_count()).find_map(|i| node.child(i).filter(|x| x.kind() == "class_heritage"))
    else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for i in 0..heritage.named_child_count() {
        let Some(part) = heritage.named_child(u32_of(i)) else { continue };
        let expr = match part.kind() {
            "extends_clause" => field_child(part, f.value).or_else(|| part.named_child(0)),
            "implements_clause" => None,
            _ => Some(part),
        };
        if let Some(e) = expr.map(unwrap_expr).filter(|e| is_plain_path(*e, f) && e.kind() != "this") {
            out.push(callee_text(e, src, f));
        }
    }
    out
}

fn member_name(n: Node<'_>, src: &str, f: &JsFields) -> Option<String> {
    let name = field_child(n, f.name)?;
    Some(one_line(txt(name, src), 60))
}

fn has_private_modifier(n: Node<'_>, src: &str) -> bool {
    (0..n.child_count()).any(|i| {
        n.child(i)
            .is_some_and(|x| x.kind() == "accessibility_modifier" && matches!(txt(x, src), "private" | "protected"))
    })
}

impl Walker<'_> {
    /// Looks for definitions below `n`.
    fn visit<'t>(&mut self, _n: Node<'t>, scope: &Scope, walk: &mut TreeCursor<'t>) {
        for_each_child(walk, true, |ch, walk| {
            self.visit_node(ch, scope, &[], walk);
        });
    }

    fn visit_node<'t>(&mut self, ch: Node<'t>, scope: &Scope, decorators: &[String], walk: &mut TreeCursor<'t>) {
        let f = self.f;
        match ch.kind() {
            "export_statement" => {
                let decos = decorator_texts(ch, self.src);
                let is_default = has_token(ch, "default");
                let inner = Scope { exported: !scope.sealed, default_export: is_default, ..scope.clone() };
                for i in 0..ch.child_count() {
                    let Some(part) = ch.child(i) else { continue };
                    if !part.is_named() || matches!(part.kind(), "decorator" | "export_clause") {
                        continue;
                    }
                    let wrapped = part.kind() == "call_expression" && wrapped_function(part, self.src, &f).is_some();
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
                            && let Some(nm) = field_child(part, f.name)
                        {
                            self.default_name = Some(txt(nm, self.src).to_string());
                        }
                        let mut pw = part.walk();
                        self.visit_node(part, &inner, &decos, &mut pw);
                    }
                }
            }
            "function_declaration" | "generator_function_declaration" => {
                let Some(name) = field_child(ch, f.name).map(|x| txt(x, self.src).to_string()) else { return };
                let exported = scope.exported || (scope.top && self.module.exported.contains(&name));
                let mut info = fn_info(ch, format!("{}{}", scope.prefix, name), SymbolKind::Function, exported);
                info.is_generator = ch.kind() == "generator_function_declaration" || has_token(ch, "*");
                self.function(&info, scope, ch);
            }
            "class_declaration" | "abstract_class_declaration" | "class" => {
                let own = field_child(ch, f.name).map(|x| txt(x, self.src).to_string());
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
                for i in 0..ch.named_child_count() {
                    if let Some(d) = ch.named_child(u32_of(i))
                        && d.kind() == "variable_declarator"
                    {
                        self.declarator(ch, d, scope);
                    }
                }
            }
            "expression_statement" => {
                if let Some(e) = ch.named_child(0).filter(|e| e.kind() == "assignment_expression") {
                    self.assignment_definition(ch, e, scope, walk);
                } else {
                    self.visit(ch, scope, walk);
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
                let Some(body) = field_child(ch, f.body) else { return };
                let name = field_child(ch, f.name).filter(|n| n.kind() != "string");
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
                        let mut inner_walk = body.walk();
                        self.visit(body, &inner, &mut inner_walk);
                    }
                    None => self.visit(body, scope, walk),
                }
            }
            _ => {
                if ch.named_child_count() > 0 {
                    // Callbacks and blocks may hold named definitions too.
                    self.visit(ch, scope, walk);
                }
            }
        }
    }

    fn default_value(&mut self, part: Node<'_>, scope: &Scope, decorators: &[String]) {
        let f = self.f;
        let node = if part.kind() == "call_expression" {
            let Some(fn_node) = wrapped_function(part, self.src, &f) else { return };
            fn_node
        } else {
            part
        };
        let own = field_child(node, f.name).map(|x| txt(x, self.src).to_string());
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
        let f = self.f;
        let (Some(name_node), Some(value)) = (field_child(d, f.name), field_child(d, f.value)) else {
            return;
        };
        if name_node.kind() != "identifier" {
            let mut dw = d.walk();
            self.visit(d, scope, &mut dw);
            return;
        }
        let name = txt(name_node, self.src).to_string();
        let full = format!("{}{}", scope.prefix, name);
        let v = unwrap_expr(value);
        let exported = scope.exported || (scope.top && self.module.exported.contains(&name));
        let function = if is_function_node(v.kind()) { Some(v) } else { wrapped_function(v, self.src, &f) };
        if let Some(fn_node) = function {
            let mut info = fn_info(fn_node, full, SymbolKind::Function, exported);
            info.outer = d;
            self.function(&info, scope, decl);
        } else if v.kind() == "class" {
            let decos = decorator_texts(v, self.src);
            self.class(v, decl, &full, &name, decos, &Scope { exported, ..scope.clone() });
        } else if v.kind() == "object" {
            self.object_members(v, &full, &Scope { exported, ..scope.clone() }, false);
            let mut vw = v.walk();
            self.visit(v, scope, &mut vw);
        } else {
            let mut dw = d.walk();
            self.visit(d, scope, &mut dw);
        }
    }

    /// `module.exports = ...`, `exports.x = function`, `X.prototype.m = function`, `X.m = function`.
    fn assignment_definition<'t>(&mut self, stmt: Node<'t>, e: Node<'t>, scope: &Scope, walk: &mut TreeCursor<'t>) {
        let f = self.f;
        let (Some(left), Some(right)) = (field_child(e, f.left), field_child(e, f.right)) else {
            self.visit(stmt, scope, walk);
            return;
        };
        let r = unwrap_expr(right);
        let lt = txt(left, self.src);
        let is_fn = is_function_node(r.kind());
        if lt == "module.exports" || lt == "exports" {
            if is_fn {
                let own = field_child(r, f.name).map(|x| txt(x, self.src).to_string());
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
                let name =
                    field_child(r, f.name).map_or_else(|| "default".to_string(), |x| txt(x, self.src).to_string());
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
            let mut rw = right.walk();
            self.visit(right, scope, &mut rw);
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
            let obj = field_child(left, f.object).map(|o| txt(o, self.src));
            let prop = field_child(left, f.property).map(|p| txt(p, self.src));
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
        self.visit(stmt, scope, walk);
    }

    /// Methods and function-valued properties of an object literal, and those of objects nested in it
    /// (`o.nested.deep`).
    fn object_members<'t>(&mut self, obj: Node<'t>, prefix_name: &str, scope: &Scope, bare_names: bool) {
        let f = self.f;
        for i in 0..obj.named_child_count() {
            let Some(m) = obj.named_child(u32_of(i)) else { continue };
            let mut nested = None;
            let (name, fnode, accessor) = match m.kind() {
                "method_definition" => {
                    (member_name(m, self.src, &f), Some(m), has_token(m, "get") || has_token(m, "set"))
                }
                "pair" => {
                    let key = field_child(m, f.key).map(|k| one_line(txt(k, self.src).trim_matches(['"', '\'']), 60));
                    let val = field_child(m, f.value).map(unwrap_expr);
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

    fn class<'t>(
        &mut self,
        node: Node<'t>,
        outer: Node<'t>,
        full: &str,
        simple: &str,
        decorators: Vec<String>,
        scope: &Scope,
    ) {
        let f = self.f;
        let exported = scope.exported || (scope.top && self.module.exported.contains(simple));
        let bases = class_bases(node, self.src, &f);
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
        let Some(body) = field_child(node, f.body) else { return };
        let member_scope = Scope {
            prefix: format!("{full}."),
            in_class: true,
            exported,
            top: false,
            default_export: false,
            sealed: false,
        };
        let mut pending: Vec<String> = Vec::new();
        let mut pending_start: Option<usize> = None;
        for i in 0..body.named_child_count() {
            let Some(m) = body.named_child(u32_of(i)) else { continue };
            match m.kind() {
                "decorator" => {
                    pending_start.get_or_insert(m.start_byte());
                    pending.push(one_line(txt(m, self.src).trim_start_matches('@'), 120));
                }
                "method_definition" => {
                    let Some(name) = member_name(m, self.src, &f) else { continue };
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
                    let name = member_name(m, self.src, &f)
                        .or_else(|| field_child(m, f.property).map(|p| txt(p, self.src).to_string()));
                    let value = field_child(m, f.value).map(unwrap_expr).filter(|v| is_function_node(v.kind()));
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
    fn function<'t>(&mut self, info: &FnInfo<'t>, scope: &Scope, line_node: Node<'t>) {
        let src = self.src;
        let f = self.f;
        let simple = info.name.rsplit('.').next().unwrap_or(&info.name).to_string();
        let params = parse_params(info.node, src, &f);
        let exported =
            info.exported && (scope.top || scope.in_class || scope.exported) && !info.name.contains(".<locals>.");
        let mut sym = Symbol {
            name: info.name.clone(),
            kind: info.kind,
            line: line_of(line_node),
            end_line: end_line_of(info.node),
            returns: field_child(info.node, f.return_type).map(|t| strip_type_colon(txt(t, src))),
            is_async: info.is_async,
            is_generator: info.is_generator,
            exported,
            decorators: info.decorators.clone(),
            body_hash: body_hash(txt(info.outer, src)),
            ..Symbol::default()
        };
        let whole = if matches!(line_node.kind(), "lexical_declaration" | "variable_declaration") {
            let mut decls = 0usize;
            for i in 0..line_node.named_child_count() {
                if line_node.named_child(u32_of(i)).is_some_and(|d| d.kind() == "variable_declarator") {
                    decls += 1;
                    if decls > 1 {
                        break;
                    }
                }
            }
            if decls > 1 { info.outer } else { line_node }
        } else {
            line_node
        };
        self.spans.push(FnSpan {
            name: info.name.clone(),
            line: sym.line,
            node: info.node.byte_range(),
            outer: info.deco_start.unwrap_or(whole.start_byte())..whole.end_byte().max(info.node.end_byte()),
        });
        let Some(body) = field_child(info.node, f.body) else {
            self.symbols.push(sym);
            return;
        };
        if body.kind() == "statement_block"
            && body.named_child_count() == 0
            && !params.iter().any(|p| p.default.is_some())
        {
            let mut bound = Vec::new();
            param_local_names(info.node, src, &f, &mut bound);
            bound.sort();
            bound.dedup();
            self.facts.scopes.push(ScopeFacts { name: sym.name.clone(), bound, instances: Vec::new() });
            sym.params = params;
            self.symbols.push(sym);
            return;
        }
        let mut fn_walk = body.walk();
        let mut fs = FnScan::new(self, info.node, &params, body, &mut fn_walk);
        if body.kind() != "statement_block" {
            fs.scan.has_return_value = true;
        }
        fs.parameter_defaults(info.node, &mut fn_walk);
        fs.walk(body, &mut fn_walk);
        let has_nested = fs.has_nested;
        let bindings = std::mem::take(&mut fs.builtin_bindings);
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
        self.facts.scopes.push(ScopeFacts { name: sym.name.clone(), bound, instances });
        sym.is_generator = sym.is_generator || scan.is_generator;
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
        sym.params = params;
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
        let qualified = sym.name.clone();
        self.symbols.push(sym);
        if has_nested {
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
            let mut inner_walk = body.walk();
            self.visit(body, &inner, &mut inner_walk);
            self.enclosing = previous;
        }
    }
}

// ----------------------------------------------------------------------------------------------
// one function body

struct FnScan<'w, 'a, 't> {
    w: &'w Walker<'a>,
    this_ok: bool,
    params: FastSet<String>,
    locals: FastSet<String>,
    builtin_bindings: Bindings,
    /// Names bound to a function defined in this body (`const f = () => ..`, `function f() {}`).
    local_fns: FastSet<String>,
    /// Local names that stand for one of `COSTLY_BUILTINS`.
    builtins: FastMap<String, &'static str>,
    scan: Scan,
    effects: Effects,
    stack: Vec<usize>,
    /// Loops below this index of `stack` do not make an `await` wait (they belong to an outer function).
    seq_base: usize,
    fn_depth: u32,
    param_assigned: FastSet<String>,
    param_mutations: Vec<(String, String)>,
    written: FastSet<String>,
    seen_idents: FastSet<String>,
    has_nested: bool,
    arg_pool: Vec<Vec<Node<'t>>>,
}

/// Calls that hand their first argument back as the function: `memo(fn)`, `React.forwardRef(fn)`,
/// `useCallback(fn, deps)`. Returns the wrapped function node.
fn wrapped_function<'t>(v: Node<'t>, src: &str, f: &JsFields) -> Option<Node<'t>> {
    let v = unwrap_expr(v);
    if v.kind() != "call_expression" {
        return None;
    }
    let callee = callee_text(field_child(v, f.function)?, src, f);
    if !matches!(callee.rsplit('.').next().unwrap_or(""), "memo" | "forwardRef" | "useCallback" | "observer") {
        return None;
    }
    let first = unwrap_expr(*call_args(v).first()?);
    if is_function_node(first.kind()) { Some(first) } else { wrapped_function(first, src, f) }
}

fn is_nested_symbol(n: Node<'_>, src: &str, f: &JsFields) -> bool {
    match n.kind() {
        "function_declaration"
        | "generator_function_declaration"
        | "class_declaration"
        | "abstract_class_declaration" => true,
        "variable_declarator" => {
            let v = field_child(n, f.value).map(unwrap_expr);
            let named = field_child(n, f.name).is_some_and(|x| x.kind() == "identifier");
            named
                && v.is_some_and(|v| {
                    is_function_node(v.kind()) || v.kind() == "class" || wrapped_function(v, src, f).is_some()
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
    declared: FastSet<String>,
    local_fns: FastSet<String>,
    builtin_bindings: Bindings,
}

struct LocalScope<'tree> {
    scope: Node<'tree>,
    body: Node<'tree>,
}

#[cfg_attr(not(test), allow(dead_code))]
fn collect_locals<'tree>(
    n: Node<'tree>,
    src: &str,
    b: &mut Bound,
    scope: Node<'tree>,
    body: Node<'tree>,
    module: &ModuleInfo,
) {
    let mut walk = n.walk();
    let mut names_buf = Vec::new();
    let mut sc = LocalScope { scope, body };
    let f = JsFields::new(n.language());
    collect_locals_inner(n, src, &f, b, &mut sc, module, &mut walk, &mut names_buf, &mut false);
}

#[allow(clippy::too_many_arguments)]
fn collect_locals_inner<'tree>(
    n: Node<'tree>,
    src: &str,
    f: &JsFields,
    b: &mut Bound,
    sc: &mut LocalScope<'tree>,
    module: &ModuleInfo,
    walk: &mut TreeCursor<'tree>,
    names_buf: &mut Vec<String>,
    has_nested: &mut bool,
) {
    match n.kind() {
        "type_annotation"
        | "type_arguments"
        | "type_parameters"
        | "interface_declaration"
        | "type_alias_declaration"
        | "enum_declaration"
        | "string"
        | "template_string"
        | "comment"
        | "regex" => return,
        "export_statement"
        | "class"
        | "object"
        | "method_definition"
        | "internal_module"
        | "module"
        | "function_declaration"
        | "generator_function_declaration"
        | "class_declaration"
        | "abstract_class_declaration" => {
            *has_nested = true;
        }
        "statement_block" | "switch_body" | "for_statement" | "for_in_statement" | "catch_clause" => sc.scope = n,
        kind if is_function_node(kind) => {
            sc.scope = n;
            sc.body = field_child(n, f.body).unwrap_or(n);
        }
        // Unlike let and const, var belongs to the enclosing function.
        "variable_declaration" => sc.scope = sc.body,
        _ => {}
    }
    if n.kind() == "assignment_expression" {
        b.builtin_bindings.assign(n, sc.body, src, module);
        if let Some(r) = field_child(n, f.right).map(unwrap_expr)
            && (is_function_node(r.kind()) || matches!(r.kind(), "object" | "class"))
        {
            *has_nested = true;
        }
    }
    let mut bind = |names: &mut Vec<String>, declares: bool| {
        if names.is_empty() {
            return;
        }
        let is_req = declares && field_child(n, f.value).is_some_and(|v| require_call(v, src, f).is_some());
        let aliases =
            if declares { volatile::declarations(n, src, module, &b.builtin_bindings) } else { Default::default() };
        for name in names.drain(..) {
            if declares {
                // Keep a shadow only if it can hide a source. Ordinary bindings
                // need no extra names or per-call lookups.
                let source = aliases.get(name.as_str()).copied();
                if !is_req
                    && (source.is_some()
                        || Source::root(&name).is_some()
                        || module.sources.contains(&name)
                        || b.builtin_bindings.contains(&name))
                {
                    b.builtin_bindings.declare(&name, sc.scope.byte_range(), source);
                }
                b.declared.insert(name.clone());
            }
            *b.counts.entry(name).or_insert(0) += 1;
        }
    };
    match n.kind() {
        "function_declaration"
        | "generator_function_declaration"
        | "class_declaration"
        | "abstract_class_declaration" => {
            if let Some(nm) = field_child(n, f.name) {
                names_buf.push(txt(nm, src).to_string());
                bind(names_buf, true);
            }
            // Only skipped subtrees can contribute function names. Include
            // their descendants, as the full function-name walk did.
            collect_local_fns_with_walk(n, src, f, &mut b.local_fns, walk);
            return;
        }
        "variable_declarator" => {
            if let Some(x) = field_child(n, f.name) {
                pattern_names(x, src, f, names_buf);
            }
            bind(names_buf, true);
            if is_nested_symbol(n, src, f) {
                *has_nested = true;
                collect_local_fns_with_walk(n, src, f, &mut b.local_fns, walk);
                return;
            }
        }
        "assignment_expression" | "augmented_assignment_expression" => {
            if let Some(x) = field_child(n, f.left) {
                pattern_names(x, src, f, names_buf);
            }
            bind(names_buf, false);
        }
        "for_in_statement" => {
            if let Some(x) = field_child(n, f.left) {
                pattern_names(x, src, f, names_buf);
            }
            bind(names_buf, true);
        }
        "catch_clause" => {
            if let Some(x) = field_child(n, f.parameter) {
                pattern_names(x, src, f, names_buf);
            }
            bind(names_buf, true);
        }
        k if is_function_node(k) => {
            param_local_names(n, src, f, names_buf);
            bind(names_buf, true);
        }
        _ => {}
    }
    if n.named_child_count() == 0 {
        return;
    }
    for_each_child(walk, true, |ch, walk| {
        collect_locals_inner(ch, src, f, b, sc, module, walk, names_buf, has_nested);
    });
}

/// Names the body binds to functions it defines.
#[cfg_attr(not(test), allow(dead_code))]
fn collect_local_fns(n: Node<'_>, src: &str, out: &mut FastSet<String>) {
    let mut walk = n.walk();
    let f = JsFields::new(n.language());
    collect_local_fns_with_walk(n, src, &f, out, &mut walk);
}

fn collect_local_fns_with_walk<'t>(
    n: Node<'t>,
    src: &str,
    f: &JsFields,
    out: &mut FastSet<String>,
    walk: &mut TreeCursor<'t>,
) {
    match n.kind() {
        "function_declaration" | "generator_function_declaration" => {
            if let Some(nm) = field_child(n, f.name) {
                out.insert(txt(nm, src).to_string());
            }
        }
        "variable_declarator" => {
            let function = field_child(n, f.value)
                .map(unwrap_expr)
                .is_some_and(|v| is_function_node(v.kind()) || wrapped_function(v, src, f).is_some());
            if let (true, Some(nm)) = (function, field_child(n, f.name).filter(|x| x.kind() == "identifier")) {
                out.insert(txt(nm, src).to_string());
            }
        }
        _ => {}
    }
    for_each_child(walk, true, |ch, walk| {
        collect_local_fns_with_walk(ch, src, f, out, walk);
    });
}

fn contains_exit(n: Node<'_>) -> bool {
    match n.kind() {
        "break_statement" | "return_statement" => true,
        "function_declaration" | "class_declaration" => false,
        k if is_function_node(k) => false,
        _ => (0..n.named_child_count()).any(|i| n.named_child(u32_of(i)).is_some_and(contains_exit)),
    }
}

/// True when the code leaves for good right after this node: the statements that follow it in its own
/// block end with `return` or `throw`, or with a `break` that ends the one loop around it. A call there
/// runs once however long the loop is (an error path that logs and stops). A `break` inside a `switch`
/// or an inner loop only ends that one, a `continue` keeps going, and a `throw` inside a `try` that has
/// a `catch` may be caught: none of those count.
fn leaves_for_good(n: Node<'_>, loops: usize, f: &JsFields) -> bool {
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
                caught |= field_child(p, f.body) == Some(cur) && field_child(p, f.handler).is_some();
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
                            return loops == 1 && !switched && field_child(s, f.label).is_none();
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

fn call_args_into<'t>(n: Node<'t>, f: &JsFields, out: &mut Vec<Node<'t>>) {
    let Some(a) = field_child(n, f.arguments) else { return };
    if a.kind() == "template_string" {
        out.push(a);
        return;
    }
    for i in 0..a.named_child_count() {
        if let Some(x) = a.named_child(u32_of(i))
            && x.kind() != "comment"
        {
            out.push(x);
        }
    }
}

fn call_args<'t>(n: Node<'t>) -> Vec<Node<'t>> {
    let Some(a) = n.child_by_field_name("arguments") else { return Vec::new() };
    if a.kind() == "template_string" {
        return vec![a];
    }
    let count = a.named_child_count();
    if count <= 16 {
        let mut out = Vec::with_capacity(count);
        for i in 0..count {
            if let Some(x) = a.named_child(u32_of(i))
                && x.kind() != "comment"
            {
                out.push(x);
            }
        }
        out
    } else {
        let mut c = a.walk();
        a.named_children(&mut c).filter(|x| x.kind() != "comment").collect()
    }
}

fn call_all_literal_args(n: Node<'_>, src: &str, f: &JsFields) -> bool {
    let Some(a) = field_child(n, f.arguments) else { return false };
    let mut count = 0usize;
    for i in 0..a.named_child_count() {
        let Some(x) = a.named_child(u32_of(i)) else { continue };
        if x.kind() == "comment" {
            continue;
        }
        if !is_literal(x, src, f) {
            return false;
        }
        count += 1;
    }
    count > 0
}

/// `this.a` out of `this.a.b.c`.
fn first_this_attr(mut n: Node<'_>, src: &str, f: &JsFields) -> Option<String> {
    loop {
        match n.kind() {
            "member_expression" => {
                let obj = field_child(n, f.object)?;
                if obj.kind() == "this" {
                    let prop = field_child(n, f.property).map(|a| txt(a, src))?;
                    return Some(format!("this.{prop}"));
                }
                n = obj;
            }
            "subscript_expression" => n = field_child(n, f.object)?,
            "call_expression" => n = field_child(n, f.function)?,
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

impl<'w, 'a, 't> FnScan<'w, 'a, 't> {
    fn new(w: &'w Walker<'a>, fnode: Node<'t>, params: &[Param], body: Node<'t>, walk: &mut TreeCursor<'t>) -> Self {
        let src = w.src;
        let f = w.f;
        let mut bound = Bound::default();
        let mut pnames = Vec::new();
        param_local_names(fnode, src, &f, &mut pnames);
        bound.builtin_bindings.outer = w.enclosing.clone();
        for name in &pnames {
            if Source::root(name).is_some() || w.module.sources.contains(name) || bound.builtin_bindings.contains(name)
            {
                bound.builtin_bindings.declare(name, fnode.byte_range(), None);
            }
        }
        let mut names_buf = Vec::new();
        let mut sc = LocalScope { scope: body, body };
        let mut has_nested = false;
        collect_locals_inner(body, src, &f, &mut bound, &mut sc, w.module, walk, &mut names_buf, &mut has_nested);
        bound.declared.extend(pnames);
        let simple_params: FastSet<String> = params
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
            builtins: FastMap::default(),
            scan,
            effects: Effects::default(),
            stack: Vec::new(),
            seq_base: 0,
            fn_depth: 0,
            param_assigned: FastSet::default(),
            param_mutations: Vec::new(),
            written: FastSet::default(),
            seen_idents: FastSet::default(),
            has_nested,
            arg_pool: Vec::new(),
        }
    }

    fn src(&self) -> &'a str {
        self.w.src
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
        if !self.seen_idents.contains(name) {
            self.seen_idents.insert(name.to_string());
            if !self.scan.idents.contains(name) {
                self.scan.idents.insert(name.to_string());
            }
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

    fn walk_children(&mut self, n: Node<'t>, walk: &mut TreeCursor<'t>) {
        for_each_named_child(n, walk, |ch, walk| {
            self.walk(ch, walk);
        });
    }

    fn walk(&mut self, n: Node<'t>, walk: &mut TreeCursor<'t>) {
        let src = self.src();
        let f = self.w.f;
        match n.kind() {
            "function_declaration"
            | "generator_function_declaration"
            | "class_declaration"
            | "abstract_class_declaration"
            | "class" => {}
            k if is_function_node(k) => self.inline_function(n, walk),
            "variable_declarator" => self.declarator(n, walk),
            "for_statement" => self.c_style_for(n, walk),
            "for_in_statement" => self.for_in(n, walk),
            "while_statement" | "do_statement" => {
                let exits = contains_exit(n);
                self.begin_loop(LoopKind::While, n, IterInfo::default(), Vec::new(), exits);
                self.walk_children(n, walk);
                self.stack.pop();
            }
            "call_expression" => self.call(n, walk),
            "new_expression" => self.new_expr(n, walk),
            "await_expression" => {
                let loops = self.stack.get(self.seq_base..).map(<[usize]>::to_vec).unwrap_or_default();
                self.scan.awaits.push(AwaitFact { line: line_of(n), loops, source: one_line(txt(n, src), 100) });
                self.walk_children(n, walk);
            }
            "yield_expression" => {
                if self.fn_depth == 0 {
                    self.scan.is_generator = true;
                }
                self.walk_children(n, walk);
            }
            "return_statement" => {
                if self.fn_depth == 0 && n.named_child_count() > 0 {
                    self.scan.has_return_value = true;
                }
                self.walk_children(n, walk);
            }
            "assignment_expression" => self.assignment(n, walk),
            "augmented_assignment_expression" => self.augmented(n, walk),
            "update_expression" => {
                if let Some(a) = field_child(n, f.argument) {
                    self.walk_target(a, true, walk);
                }
            }
            "unary_expression" => {
                let op = field_child(n, f.operator).map_or("", |o| o.kind());
                match (op, field_child(n, f.argument)) {
                    ("delete", Some(a)) if matches!(a.kind(), "member_expression" | "subscript_expression") => {
                        self.walk_target(a, false, walk)
                    }
                    _ => self.walk_children(n, walk),
                }
            }
            "member_expression" => self.member(n, false, walk),
            "identifier" | "shorthand_property_identifier" => {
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
            "as_expression" | "satisfies_expression" | "non_null_expression" => {
                if let Some(c) = n.named_child(0) {
                    self.walk(c, walk);
                }
            }
            "type_assertion" => {
                if let Some(c) = last_named(n) {
                    self.walk(c, walk);
                }
            }
            "type_annotation"
            | "type_arguments"
            | "type_parameters"
            | "interface_declaration"
            | "type_alias_declaration"
            | "enum_declaration"
            | "string"
            | "string_fragment"
            | "number"
            | "true"
            | "false"
            | "null"
            | "undefined"
            | "this"
            | "super"
            | "predefined_type"
            | "type_identifier"
            | "comment"
            | "regex"
            | "regex_pattern"
            | "import_statement"
            | "property_identifier"
            | "break_statement"
            | "continue_statement"
            | "decorator" => {}
            _ if n.named_child_count() > 0 => self.walk_children(n, walk),
            _ => {}
        }
    }

    fn parameter_defaults(&mut self, fn_node: Node<'t>, walk: &mut TreeCursor<'t>) {
        let f = self.w.f;
        if let Some(p) = field_child(fn_node, f.parameters) {
            let count = p.named_child_count();
            if count <= 16 {
                for i in 0..count {
                    let Some(ch) = p.named_child(u32_of(i)) else { continue };
                    let default = match ch.kind() {
                        "required_parameter" | "optional_parameter" => field_child(ch, f.value),
                        "assignment_pattern" => field_child(ch, f.right),
                        _ => None,
                    };
                    if let Some(d) = default {
                        self.walk(d, walk);
                    }
                }
            } else {
                let mut c = p.walk();
                for ch in p.named_children(&mut c) {
                    let default = match ch.kind() {
                        "required_parameter" | "optional_parameter" => field_child(ch, f.value),
                        "assignment_pattern" => field_child(ch, f.right),
                        _ => None,
                    };
                    if let Some(d) = default {
                        self.walk(d, walk);
                    }
                }
            }
        }
    }

    fn inline_function(&mut self, fn_node: Node<'t>, walk: &mut TreeCursor<'t>) {
        let saved_this = self.this_ok;
        let saved_seq = self.seq_base;
        self.fn_depth += 1;
        self.seq_base = self.stack.len();
        if fn_node.kind() != "arrow_function" {
            self.this_ok = false;
        }
        self.parameter_defaults(fn_node, walk);
        if let Some(b) = field_child(fn_node, self.w.f.body) {
            self.walk(b, walk);
        }
        self.fn_depth -= 1;
        self.this_ok = saved_this;
        self.seq_base = saved_seq;
    }

    fn declarator(&mut self, d: Node<'t>, walk: &mut TreeCursor<'t>) {
        let src = self.src();
        let f = self.w.f;
        let name = field_child(d, f.name);
        let value = field_child(d, f.value);
        if is_nested_symbol(d, src, &f) {
            if let Some(nm) = name {
                self.bind_name(txt(nm, src));
            }
            return;
        }
        if let Some(v) = value {
            self.walk(v, walk);
        }
        let Some(nm) = name else { return };
        let mut names = Vec::new();
        pattern_names(nm, src, &f, &mut names);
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
    fn note_value(&mut self, name: &str, value: Node<'t>, line: u32) {
        let src = self.src();
        let f = self.w.f;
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
        let kind = aliased.or_else(|| container_from(v, src, &f));
        self.scan.note_container(name, kind);
        if let Some(b) = costly_builtin(txt(v, src)) {
            self.builtins.insert(name.to_string(), b);
        } else {
            self.builtins.remove(name);
        }
        // A value made from the old one (`s = s.trim()`) does not start the string anew.
        if mentions(v, src, name) {
            return;
        }
        if is_string_expr(v, src, &f) {
            self.scan.string_vars.insert(name.to_string(), line);
        } else if is_derived_string(v, src, &f)
            || kind == Some(Container::Str)
            || alias.is_some_and(|a| self.scan.string_vars.contains_key(a))
        {
            self.scan.string_vars.entry(name.to_string()).or_insert(line);
        }
    }

    /// `x = new Class(...)`: remembers the class, for resolving `x.method()` later.
    fn note_instance(&mut self, var: &str, value: Node<'_>) {
        let f = self.w.f;
        let v = unwrap_expr(value);
        if v.kind() == "new_expression"
            && let Some(ctor) = field_child(v, f.constructor).filter(|c| is_plain_path(*c, &f))
        {
            self.scan.instances.push((var.to_string(), callee_text(ctor, self.src(), &f)));
        }
    }

    fn c_style_for(&mut self, n: Node<'t>, walk: &mut TreeCursor<'t>) {
        let src = self.src();
        let f = self.w.f;
        let init = field_child(n, f.initializer);
        let cond = field_child(n, f.condition);
        let body = field_child(n, f.body);
        if let Some(i) = init {
            self.walk(i, walk);
        }
        let mut bound = Vec::new();
        if let Some(i) = init {
            for j in 0..i.named_child_count() {
                let Some(d) = i.named_child(u32_of(j)) else { continue };
                let target = match d.kind() {
                    "variable_declarator" => field_child(d, f.name),
                    "assignment_expression" => field_child(d, f.left),
                    _ => None,
                };
                if let Some(t) = target {
                    pattern_names(t, src, &f, &mut bound);
                }
            }
        }
        let mut info = IterInfo { is_range: true, ..IterInfo::default() };
        let cond_expr = cond
            .and_then(|c| if c.kind() == "expression_statement" { c.named_child(0) } else { Some(c) })
            .map(unwrap_expr)
            .filter(|c| c.kind() == "binary_expression");
        if let Some(cn) = cond_expr {
            let op = field_child(cn, f.operator).map_or("", |o| o.kind());
            if let (Some(right), true) = (field_child(cn, f.right).map(unwrap_expr), matches!(op, "<" | "<=")) {
                let is_length = right.kind() == "member_expression"
                    && field_child(right, f.property).is_some_and(|p| txt(p, src) == "length");
                if is_length {
                    if let Some(o) = field_child(right, f.object).filter(|o| is_plain_path(*o, &f)) {
                        info = plain_iter(o, src, &f);
                        info.is_range = true;
                    }
                } else if let Some(v) = int_value(right, src, &f) {
                    info.small = (-16..=16).contains(&v);
                } else {
                    collect_idents_root(right, src, &f, &mut info.roots);
                }
            }
        }
        let exits = body.is_some_and(contains_exit);
        self.begin_loop(LoopKind::For, n, info, bound, exits);
        if let Some(c) = cond {
            self.walk(c, walk);
        }
        if let Some(inc) = field_child(n, f.increment) {
            self.walk(inc, walk);
        }
        if let Some(b) = body {
            self.walk(b, walk);
        }
        self.stack.pop();
    }

    fn for_in(&mut self, n: Node<'t>, walk: &mut TreeCursor<'t>) {
        let src = self.src();
        let f = self.w.f;
        let right = field_child(n, f.right);
        let left = field_child(n, f.left);
        let body = field_child(n, f.body);
        let is_await = has_token(n, "await");
        if let Some(r) = right {
            self.walk(r, walk);
        }
        let info = right.map(|r| iter_info(r, src, &f)).unwrap_or_default();
        let mut bound = Vec::new();
        if let Some(l) = left {
            pattern_names(l, src, &f, &mut bound);
        }
        let exits = is_await || body.is_some_and(contains_exit);
        self.begin_loop(LoopKind::For, n, info, bound.clone(), exits);
        for b in &bound {
            self.bind_name(b);
        }
        if let Some(b) = body {
            self.walk(b, walk);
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

    fn assignment(&mut self, n: Node<'t>, walk: &mut TreeCursor<'t>) {
        let src = self.src();
        let f = self.w.f;
        let right = field_child(n, f.right);
        if let Some(r) = right {
            self.walk(r, walk);
        }
        let Some(l) = field_child(n, f.left) else { return };
        if let (true, Some(r)) = (l.kind() == "identifier", right) {
            let name = txt(l, src).to_string();
            self.note_instance(&name, r);
            self.note_value(&name, r, line_of(n));
            if !self.stack.is_empty() && grows(r, src, &f, &name) {
                self.concat_fact(n, &name);
            }
        }
        self.walk_target(l, false, walk);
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

    fn walk_target(&mut self, t: Node<'t>, aug: bool, walk: &mut TreeCursor<'t>) {
        let src = self.src();
        let f = self.w.f;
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
                if let Some(obj) = field_child(t, f.object) {
                    self.record_write_through(obj, &evidence, aug);
                    self.walk(obj, walk);
                }
            }
            "subscript_expression" => {
                let evidence = one_line(txt(t, src), 60);
                if let Some(obj) = field_child(t, f.object) {
                    self.record_write_through(obj, &evidence, aug);
                    self.walk(obj, walk);
                }
                if let Some(idx) = field_child(t, f.index) {
                    self.walk(idx, walk);
                }
            }
            "object_pattern"
            | "array_pattern"
            | "assignment_pattern"
            | "object_assignment_pattern"
            | "rest_pattern"
            | "pair_pattern" => {
                let mut names = Vec::new();
                pattern_names(t, src, &f, &mut names);
                for n in names {
                    if self.is_module_var(&n) {
                        push_unique(&mut self.effects.writes_global, n.clone());
                        self.written.insert(n.clone());
                    }
                    self.bind_in_loops(&n);
                }
            }
            _ => self.walk(t, walk),
        }
    }

    fn record_write_through(&mut self, obj: Node<'_>, evidence: &str, aug: bool) {
        let src = self.src();
        let f = self.w.f;
        let Some(root) = chain_root(obj, &f) else { return };
        if root.kind() == "this" {
            if self.this_ok {
                let first = first_this_attr(obj, src, &f).unwrap_or_else(|| evidence.to_string());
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

    fn member(&mut self, n: Node<'t>, is_callee: bool, walk: &mut TreeCursor<'t>) {
        let src = self.src();
        let f = self.w.f;
        let obj = field_child(n, f.object);
        if let Some(o) = obj.filter(|o| o.kind() == "this") {
            if self.this_ok && !is_callee {
                let prop = field_child(n, f.property).map_or("", |p| txt(p, src));
                push_unique(&mut self.effects.reads_self, format!("{}.{prop}", txt(o, src)));
            }
            return;
        }
        if is_plain_path(n, &f) && !is_callee {
            let written = callee_text(n, src, &f);
            let v = js_state_name(&written);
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
            once: !self.stack.is_empty() && leaves_for_good(n, self.stack.len(), &self.w.f),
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

    fn note_effects(&mut self, node: Node<'_>, display: &str, v: crate::tables::Verdict) {
        if v.io.is_some() {
            push_unique(&mut self.effects.io, display.to_string());
        }
        if v.nondeterministic {
            let stripped = display.strip_prefix("new ").unwrap_or(display);
            let root = callee_root(stripped);
            if !self.shadows_builtin(root, node.start_byte()) {
                push_unique(&mut self.effects.nondeterministic, display.to_string());
            }
        }
    }

    fn canonical(&self, written: &str) -> String {
        match self.builtins.get(written) {
            Some(b) => (*b).to_string(),
            None => self.w.aliases.canonical(written),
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
        let raw_canon = self.canonical(&written);
        let canon = if raw_canon.contains(".promises.") { raw_canon.replace(".promises.", ".") } else { raw_canon };
        let mut arg_nodes = self.arg_pool.pop().unwrap_or_default();
        arg_nodes.clear();
        call_args_into(n, &f, &mut arg_nodes);
        let args: Vec<Arg> = arg_nodes.iter().map(|a| arg_info(*a, src, &f)).collect();
        let verdict = self.classify_call(func, &written, false, args.is_empty());
        self.note_effects(n, &written, verdict);
        let fu = unwrap_expr(func);
        let mut prop = "";
        if fu.kind() == "member_expression" {
            prop = field_child(fu, f.property).map_or("", |p| txt(p, src));
            if is_mutating(prop)
                && let Some(obj) = field_child(fu, f.object)
            {
                self.record_write_through(obj, &written, false);
            }
        }
        let recv_literal = fu.kind() == "member_expression"
            && field_child(fu, f.object)
                .map(unwrap_expr)
                .is_some_and(|o| o.kind() == "call_expression" && call_all_literal_args(o, src, &f));
        self.fact(n, FactInput { callee: written, canon, args, is_new: false, io: verdict.io, recv_literal });
        if fu.kind() == "member_expression" {
            self.member(fu, true, walk);
        } else {
            self.walk(fu, walk);
        }
        let lib = fu.kind() == "member_expression"
            && field_child(fu, f.object)
                .map(unwrap_expr)
                .is_some_and(|o| o.kind() == "identifier" && is_collection_lib(txt(o, src)));
        let iterates = fu.kind() == "member_expression" && (is_iterator(prop) || (lib && is_lib_iterator(prop)));
        if !iterates {
            for a in arg_nodes.iter().copied() {
                self.walk(a, walk);
            }
            arg_nodes.clear();
            self.arg_pool.push(arg_nodes);
            return;
        }
        self.iterator_args(n, fu, &arg_nodes, lib, prop, walk);
        arg_nodes.clear();
        self.arg_pool.push(arg_nodes);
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
                        && (self.w.module.defs.contains(name) || is_function_global(name)))
            }
            "member_expression" if !ambiguous => {
                is_costly_builtin(txt(a, src))
                    || chain_root(a, &self.w.f)
                        .is_some_and(|r| r.kind() == "identifier" && self.w.module.defs.contains(txt(r, src)))
            }
            _ => false,
        }
    }

    /// The callback of `items.map(cb)` and friends runs once per item: one loop level. For the
    /// collection libraries (`_.map(items, cb)`) the collection is the first argument and the
    /// callback the first function after it. Arguments that are not callbacks are plain expressions.
    fn iterator_args(
        &mut self,
        call: Node<'t>,
        callee: Node<'t>,
        arg_nodes: &[Node<'t>],
        lib: bool,
        prop: &str,
        walk: &mut TreeCursor<'t>,
    ) {
        let src = self.src();
        let f = self.w.f;
        let ambiguous = is_ambiguous_iterator(prop);
        let info = if lib {
            arg_nodes.first().map(|a| iter_info(*a, src, &f)).unwrap_or_default()
        } else {
            field_child(callee, f.object).map(unwrap_expr).map(|r| iter_info(r, src, &f)).unwrap_or_default()
        };
        let cb_index = if lib {
            arg_nodes.iter().skip(1).position(|a| self.is_callback(unwrap_expr(*a), ambiguous)).map(|i| i + 1)
        } else {
            Some(0)
        };
        let total = matches!(prop, "reduce" | "reduceRight").then(|| self.string_total(arg_nodes, cb_index)).flatten();
        for (i, &raw) in arg_nodes.iter().enumerate() {
            let a = unwrap_expr(raw);
            if Some(i) != cb_index || !self.is_callback(a, ambiguous) {
                self.walk(a, walk);
                continue;
            }
            let mut bound = Vec::new();
            if is_function_node(a.kind()) {
                param_local_names(a, src, &f, &mut bound);
            }
            let it = IterInfo { over: info.over.clone(), roots: info.roots.clone(), is_range: false, small: false };
            self.begin_loop(LoopKind::Callback, call, it, bound, false);
            if matches!(a.kind(), "identifier" | "member_expression") || self.volatile_call(a, false, false) {
                // `items.map(parse)`: `parse` runs once per item.
                let cb = callee_text(a, src, &f);
                let canon = self.canonical(&cb);
                let v = self.classify_call(a, &cb, false, false);
                self.note_effects(a, &cb, v);
                self.fact(
                    a,
                    FactInput { callee: cb, canon, args: Vec::new(), is_new: false, io: v.io, recv_literal: false },
                );
            }
            let before = self.scan.concats.len();
            self.walk(a, walk);
            if let Some(total) = &total {
                self.reducer_concats(a, total, before);
            }
            self.stack.pop();
        }
    }

    /// The name a reducer gives the string it builds, when `reduce` starts it from a string.
    fn string_total(&self, arg_nodes: &[Node<'t>], cb_index: Option<usize>) -> Option<String> {
        let src = self.src();
        let f = self.w.f;
        let index = cb_index?;
        let start = unwrap_expr(*arg_nodes.get(index + 1)?);
        let is_string = is_string_expr(start, src, &f)
            || is_derived_string(start, src, &f)
            || (start.kind() == "identifier" && {
                let name = txt(start, src);
                self.scan.string_vars.contains_key(name)
                    || (!self.locals.contains(name) && self.w.module.containers.get(name) == Some(&Container::Str))
            });
        let callback = unwrap_expr(*arg_nodes.get(index)?);
        if !is_string || !is_function_node(callback.kind()) {
            return None;
        }
        let first = parse_params(callback, src, &f).into_iter().next()?;
        Some(first.name)
    }

    /// Inside a reducer that builds a string, `total += x` and `return total + x` both add to it.
    /// The total is a name of its own: another `total` outside the callback says nothing about it.
    fn reducer_concats(&mut self, callback: Node<'t>, total: &str, before: usize) {
        let src = self.src();
        let f = self.w.f;
        let own = format!("{total} #{}", self.scan.loops.len());
        for c in self.scan.concats.iter_mut().skip(before) {
            if c.name == total {
                c.name.clone_from(&own);
            }
        }
        let mut values = Vec::new();
        match field_child(callback, f.body) {
            Some(body) if body.kind() == "statement_block" => returned_values(body, &mut values),
            body => values.extend(body),
        }
        for value in values {
            if grows(value, src, &f, total) {
                self.concat_fact(value, &own);
            }
        }
        self.scan.string_vars.insert(own, 0);
    }

    fn new_expr(&mut self, n: Node<'t>, walk: &mut TreeCursor<'t>) {
        let src = self.src();
        let f = self.w.f;
        let Some(ctor) = field_child(n, f.constructor) else {
            self.walk_children(n, walk);
            return;
        };
        let written = callee_text(ctor, src, &f);
        let canon = self.canonical(&written);
        let mut arg_nodes = self.arg_pool.pop().unwrap_or_default();
        arg_nodes.clear();
        call_args_into(n, &f, &mut arg_nodes);
        let args: Vec<Arg> = arg_nodes.iter().map(|a| arg_info(*a, src, &f)).collect();
        let verdict = self.classify_call(ctor, &written, true, args.is_empty());
        if verdict.io.is_some() || verdict.nondeterministic {
            let display = format!("new {written}");
            self.note_effects(n, &display, verdict);
        }
        self.fact(n, FactInput { callee: written, canon, args, is_new: true, io: verdict.io, recv_literal: false });
        if ctor.kind() == "member_expression" {
            self.member(ctor, true, walk);
        } else {
            self.walk(ctor, walk);
        }
        for a in arg_nodes.iter().copied() {
            self.walk(a, walk);
        }
        arg_nodes.clear();
        self.arg_pool.push(arg_nodes);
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
        let mut expected = FastSet::default();
        collect_local_fns(root, src, &mut expected);
        let mut bound = Bound::default();
        collect_locals(root, src, &mut bound, root, root, &ModuleInfo::default());
        assert_eq!(bound.local_fns, expected);
        assert_eq!(expected.len(), 6);
        for name in ["outer", "nested", "wrapped", "inner", "callback", "helper"] {
            assert!(expected.contains(name));
        }
    }

    #[test]
    fn nested_symbols_and_empty_body_fast_path_preserve_symbols_and_scopes() {
        let src = "\
export class Box {
  constructor(public name: string) {}
  empty(x = 1) {}
  leaf(a: number): number {
    const out = a + 1;
    return out;
  }
  nestedFn(a: number): number {
    function inner(v: number) { return v * 2; }
    class InnerC { m() { return 1; } }
    const wrapped = memo((x: number) => x + 1);
    return inner(a) + wrapped(a) + new InnerC().m();
  }
}
";
        let Some(tree) = crate::parse(src, crate::Grammar::TypeScript) else { return };
        let (symbols, _, _) = extract(tree.root_node(), src);
        let names: Vec<&str> = symbols.iter().map(|s| s.name.as_str()).collect();
        assert!(names.contains(&"Box.constructor"), "{names:?}");
        assert!(names.contains(&"Box.empty"), "{names:?}");
        assert!(names.contains(&"Box.leaf"), "{names:?}");
        assert!(names.contains(&"Box.nestedFn"), "{names:?}");
        assert!(names.contains(&"Box.nestedFn.<locals>.inner"), "{names:?}");
        assert!(names.contains(&"Box.nestedFn.<locals>.InnerC"), "{names:?}");
        assert!(names.contains(&"Box.nestedFn.<locals>.InnerC.m"), "{names:?}");
        assert!(names.contains(&"Box.nestedFn.<locals>.wrapped"), "{names:?}");
    }

    #[test]
    fn write_callee_text_formats_deep_member_and_call_chains() {
        let src = "const r = a.b(1).c[0].d(x, y);\nconst s = new Foo.Bar(1);";
        let Some(tree) = crate::parse(src, crate::Grammar::TypeScript) else { return };
        let f = JsFields::new(tree.root_node().language());
        let Some(decl) = tree.root_node().named_child(0) else { return };
        let Some(vdecl) = decl.named_child(0) else { return };
        let Some(expr) = field_child(vdecl, f.value) else { return };
        assert_eq!(callee_text(expr, src, &f), "a.b().c[...].d()", "sexp={}", expr.to_sexp());
        let Some(fn_expr) = field_child(expr, f.function) else { return };
        assert_eq!(callee_text(fn_expr, src, &f), "a.b().c[...].d");
        let Some(decl2) = tree.root_node().named_child(1) else { return };
        let Some(vdecl2) = decl2.named_child(0) else { return };
        let Some(expr2) = field_child(vdecl2, f.value) else { return };
        assert_eq!(callee_text(expr2, src, &f), "new Foo.Bar");
    }

    #[test]
    fn template_string_substitutions_and_empty_body_bound_dedup() {
        use fa_core::graph::SmellKind;
        let src = "\
import heavyLib from 'heavy-lib';
const dyn = `${require('dyn-lib')}`;

export function useHeavy(x: number): string {
  return `val=${heavyLib(x)}`;
}

export function dupEmpty({ a, a }: { a: number }) {}

export function bindInTemplate(): number {
  let x = 0;
  const s = `${(x = 1)}`;
  return x + s.length;
}
";
        let Some(tree) = crate::parse(src, crate::Grammar::TypeScript) else { return };
        let (symbols, imports, _) = extract(tree.root_node(), src);
        let use_heavy = symbols.iter().find(|s| s.name == "useHeavy");
        assert_eq!(
            use_heavy.map(|s| s.smells.iter().filter(|sm| sm.kind == SmellKind::HeavyTopLevelImport).count()),
            Some(1),
            "template substitution must attribute HeavyTopLevelImport"
        );
        assert!(
            imports.iter().any(|i| i.module == "dyn-lib"),
            "require() inside template substitution must be collected"
        );
        let bind_fn = symbols.iter().find(|s| s.name == "bindInTemplate");
        assert!(
            bind_fn.is_some_and(|s| s.effects.writes_global.is_empty()),
            "local binding inside template substitution must be tracked"
        );
        // Empty-body fast path must deduplicate bound names identically to full FnScan.
        let mut w = Walker {
            src,
            f: JsFields::new(tree.root_node().language()),
            enclosing: None,
            aliases: &Aliases::default(),
            module: &ModuleInfo::default(),
            symbols: Vec::new(),
            written_globals: FastSet::default(),
            facts: Facts::default(),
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
        let mut walk = tree.root_node().walk();
        w.visit(tree.root_node(), &top, &mut walk);
        let dup_scope = w.facts.scopes.iter().find(|sc| sc.name == "dupEmpty").expect("dupEmpty scope");
        assert_eq!(dup_scope.bound, vec!["a".to_string()], "duplicate pattern names must be deduped");
    }
}
