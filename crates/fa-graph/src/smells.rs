//! The smell rules. They read the facts a walker collected from one function and report only
//! patterns with a precise shape: a near miss (a set instead of a list, a loop over the current
//! item's own parts) is not a smell.
//!
//! Choices worth knowing:
//!
//! - `IoInLoop` follows the spec to the letter: every call classified as io (including `print`,
//!   logging and file writes) at loop depth 1 or more. The detectors weigh it against measured time.
//!   One exception: a call the walker marked `once`, because the code leaves for good right after it
//!   (`if (bad) { console.error(m); break; }`), is a way out and not work done on every pass.
//! - `DeepCopyInLoop` and `SortInLoop` report the call whatever its argument is.
//! - `RecursionWithoutMemo` wants at least two calls to the function itself whose arguments step a
//!   parameter (`n - 1`, `n - 2`): that is what overlapping subproblems look like, and two calls on
//!   different parts of a tree (`node.left`, `node.right`) do not overlap.
//! - `RepeatedWork` on a function without parameters needs a loop, a returned value, no io and no
//!   call to anything but known pure builtins, math or methods of its own local values: a call to
//!   `self.price(i)` or to another project function may read state, so it proves nothing.

use crate::model::{Arg, CallFact, Container, IoKind, LoopKind, Scan};
use crate::text::one_line;
use fa_core::graph::{Param, Smell, SmellKind};
use std::collections::HashMap;

/// What the rules need to know about the function around the facts.
#[derive(Debug)]
pub(crate) struct SymCtx<'a> {
    /// True for JavaScript and TypeScript.
    pub js: bool,
    /// The last part of the name (`total` for `Cart.total`).
    pub simple_name: &'a str,
    pub decorators: &'a [String],
    pub params: &'a [Param],
    /// `self` or `this` when the function has one.
    pub self_name: Option<&'a str>,
    pub line: u32,
    /// Module-level names known to be sets, dicts or strings.
    pub module_containers: &'a HashMap<String, Container>,
    /// No io, no clock, no state of any kind (used by the repeated-work rule).
    pub stateless: bool,
}

fn push(out: &mut Vec<Smell>, kind: SmellKind, line: u32, detail: &str) {
    if !out.iter().any(|s| s.kind == kind && s.line == line) {
        out.push(Smell { kind, line, detail: one_line(detail, 160) });
    }
}

fn bound_in(scan: &Scan, loops: &[usize], name: &str) -> bool {
    loops.iter().any(|&i| scan.loops.get(i).is_some_and(|l| l.bound.contains(name)))
}

fn any_arg_bound(scan: &Scan, loops: &[usize], args: &[Arg]) -> bool {
    args.iter().any(|a| a.roots.iter().any(|r| bound_in(scan, loops, r)))
}

fn container_of<'a>(scan: &'a Scan, ctx: &'a SymCtx<'_>, name: &str) -> Option<Container> {
    if let Some(c) = scan.containers.get(name) {
        return Some(*c);
    }
    if let Some(p) = ctx.params.iter().find(|p| p.name == name) {
        if let Some(hint) = &p.type_hint {
            let h = hint.to_ascii_lowercase();
            if ["set", "dict", "mapping", "map", "record"].iter().any(|k| h.contains(k)) {
                return Some(Container::Set);
            }
            if h == "str" || h == "string" {
                return Some(Container::Str);
            }
        }
        return None;
    }
    ctx.module_containers.get(name).copied()
}

/// What the function knows about the collection a search runs on. A set, a dictionary (or map, or
/// object used as a map), a string and a few literals answer "is it in there" without walking: they hide the
/// search. A list or a deque does walk, so it never hides it, whatever the variable is called.
enum Searched {
    /// A kind with a fast lookup.
    Fast,
    /// A list or a deque the function itself made: the search is linear.
    Walks,
    /// Nothing is known: the name is the only hint.
    Unknown,
}

fn searched(scan: &Scan, ctx: &SymCtx<'_>, full: &str, root: &str) -> Searched {
    // A name that was a set at one point and a list at another: the search may see either, so it
    // proves nothing.
    if scan.mixed.contains(full) || scan.mixed.contains(root) {
        return Searched::Fast;
    }
    let fast = Container::has_fast_lookup;
    match container_of(scan, ctx, full) {
        Some(c) if fast(c) => return Searched::Fast,
        Some(_) => return Searched::Walks,
        None => {}
    }
    // The root of a longer path only says what the path starts from (`cfg` in `cfg.tags`): a list
    // there tells nothing about the attribute, a dictionary does (`table.rows` is looked up in it).
    match container_of(scan, ctx, root) {
        Some(c) if fast(c) => Searched::Fast,
        Some(_) if full == root => Searched::Walks,
        _ => Searched::Unknown,
    }
}

fn looks_like_lookup(name: &str) -> bool {
    let last = name.rsplit('.').next().unwrap_or(name).to_ascii_lowercase();
    [
        "set", "map", "dict", "seen", "visited", "cache", "lookup", "registry", "mapping", "table", "index_by", "by_",
        "keys",
    ]
    .iter()
    .any(|k| last.contains(k))
}

fn is_step_arg(text: &str, params: &[Param]) -> Option<bool> {
    // Some(true): `n - 1`; Some(false): a plain parameter; None: anything else.
    let t: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    if params.iter().any(|p| p.name == t) {
        return Some(false);
    }
    let split = t.find(['+', '-'])?;
    let (name, rest) = t.split_at(split);
    let digits = &rest[1..];
    (params.iter().any(|p| p.name == name) && !digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit()))
        .then_some(true)
}

fn is_self_call(call: &CallFact, ctx: &SymCtx<'_>) -> bool {
    if call.callee == ctx.simple_name {
        return true;
    }
    match (ctx.self_name, call.callee.split_once('.')) {
        (Some(me), Some((recv, m))) => recv == me && m == ctx.simple_name,
        _ => false,
    }
}

const MEMO_DECORATORS: &[&str] = &["cache", "memo", "cached", "lru"];

fn memoised(scan: &Scan, ctx: &SymCtx<'_>) -> bool {
    let deco = ctx.decorators.iter().any(|d| {
        let low = d.to_ascii_lowercase();
        MEMO_DECORATORS.iter().any(|k| low.contains(k))
    });
    if deco {
        return true;
    }
    let hint = |s: &str| {
        let low = s.to_ascii_lowercase();
        low.contains("memo") || low.contains("cache") || matches!(low.as_str(), "dp" | "seen" | "visited" | "table")
    };
    scan.idents.iter().any(|i| hint(i)) || ctx.params.iter().any(|p| hint(&p.name))
}

const PURE_FUNCTIONS: &[&str] = &[
    "range",
    "len",
    "sum",
    "min",
    "max",
    "abs",
    "sorted",
    "list",
    "tuple",
    "set",
    "frozenset",
    "dict",
    "enumerate",
    "zip",
    "map",
    "filter",
    "reversed",
    "any",
    "all",
    "round",
    "int",
    "float",
    "str",
    "bool",
    "divmod",
    "pow",
    "bytes",
    "chr",
    "ord",
    "hex",
    "bin",
    "repr",
    "isinstance",
    "iter",
    "next",
    "slice",
    "format",
    "Number",
    "String",
    "Boolean",
    "parseInt",
    "parseFloat",
    "isNaN",
    "isFinite",
    "BigInt",
    "Set",
    "Map",
    "Array",
    "Object",
];
const PURE_MODULES: &[&str] = &[
    "math.",
    "itertools.",
    "functools.",
    "operator.",
    "string.",
    "decimal.",
    "fractions.",
    "statistics.",
    "bisect.",
    "heapq.",
    "Math.",
    "Number.",
    "Array.",
    "String.",
    "Object.keys",
    "Object.values",
    "Object.entries",
    "Object.assign",
    "Object.freeze",
];
/// Methods of a value the function made itself: they change that value at most.
const PURE_METHODS: &[&str] = &[
    "append",
    "extend",
    "add",
    "join",
    "get",
    "items",
    "keys",
    "values",
    "split",
    "strip",
    "lower",
    "upper",
    "format",
    "replace",
    "startswith",
    "endswith",
    "insert",
    "pop",
    "update",
    "count",
    "index",
    "sort",
    "reverse",
    "copy",
    "encode",
    "decode",
    "push",
    "slice",
    "map",
    "filter",
    "reduce",
    "forEach",
    "includes",
    "indexOf",
    "concat",
    "splice",
    "shift",
    "unshift",
    "fill",
    "has",
    "set",
    "delete",
    "toString",
    "toFixed",
    "trim",
    "toUpperCase",
    "toLowerCase",
    "charAt",
    "substring",
];

/// True when the call can only compute from what the function already has: a known pure builtin or
/// math function, or a method on a value the function bound itself (never `self.x()`, never an
/// imported project function).
fn is_pure_call(c: &CallFact, scan: &Scan, ctx: &SymCtx<'_>) -> bool {
    if c.callee.starts_with("<") {
        // A method on a literal: `", ".join(..)`.
        return c.callee.rsplit('.').next().is_some_and(|m| PURE_METHODS.contains(&m));
    }
    let first = c.callee.split('.').next().unwrap_or("");
    if ctx.self_name.is_some_and(|s| s == first) || matches!(first, "self" | "cls" | "this" | "super") {
        return false;
    }
    if !c.callee.contains('.') {
        return PURE_FUNCTIONS.contains(&c.callee.as_str());
    }
    if PURE_MODULES.iter().any(|m| c.canon.starts_with(m)) {
        return true;
    }
    let member = c.callee.rsplit('.').next().unwrap_or("");
    let local = scan.bound.contains_key(first) && !ctx.params.iter().any(|p| p.name == first);
    local && !c.callee.contains(['(', '[']) && PURE_METHODS.contains(&member)
}

/// A literal path-ish call: every argument is a literal (or the receiver chain is, when the call
/// has no arguments of its own).
fn all_literal(c: &CallFact) -> bool {
    if c.args.is_empty() { c.recv_literal } else { c.args.iter().all(|a| a.literal) }
}

fn writes_mode(c: &CallFact) -> bool {
    let writey = |s: &str| s.chars().any(|ch| matches!(ch, 'w' | 'a' | 'x' | '+'));
    if let Some(mode) = c.args.get(1)
        && mode.is_str
        && writey(&mode.text)
    {
        return true;
    }
    c.args.iter().any(|a| a.text.starts_with("mode=") && writey(&a.text))
}

const PY_REGEX: &[&str] = &["compile", "match", "search", "sub", "subn", "findall", "finditer", "split", "fullmatch"];
const PY_SERIAL: &[&str] =
    &["json.", "pickle.", "yaml.", "marshal.", "msgpack.", "ujson.", "orjson.", "simplejson.", "cPickle."];
const SERIAL_MEMBERS: &[&str] = &[
    "dumps",
    "loads",
    "dump",
    "load",
    "safe_load",
    "safe_dump",
    "full_load",
    "unsafe_load",
    "packb",
    "unpackb",
    "encode",
    "decode",
];

/// Runs every smell rule over one function.
pub(crate) fn evaluate(scan: &Scan, ctx: &SymCtx<'_>) -> Vec<Smell> {
    let mut out: Vec<Smell> = Vec::new();

    // NestedLoop: a loop over a plain collection inside another loop, where the inner collection
    // does not come from the outer item.
    for l in &scan.loops {
        let Some(parent) = l.parent else { continue };
        if l.kind == LoopKind::While {
            continue;
        }
        let mut ancestors = Vec::new();
        let mut at = Some(parent);
        while let Some(i) = at {
            ancestors.push(i);
            at = scan.loops.get(i).and_then(|a| a.parent);
        }
        let outer_is_data_loop = scan.loops.get(parent).is_some_and(|p| p.kind != LoopKind::While);
        let inner_ok = (l.over.is_some() || l.is_range) && !l.small_range;
        let roots_free = l.over_roots.iter().all(|r| !bound_in(scan, &ancestors, r));
        if outer_is_data_loop && inner_ok && roots_free {
            push(&mut out, SmellKind::NestedLoop, l.line, &l.header);
        }
    }

    for s in &scan.searches {
        if s.loops.is_empty() || s.needle_is_str || bound_in(scan, &s.loops, &s.collection_root) {
            continue;
        }
        match searched(scan, ctx, &s.collection, &s.collection_root) {
            Searched::Fast => continue,
            Searched::Walks => {}
            Searched::Unknown if looks_like_lookup(&s.collection) => continue,
            Searched::Unknown => {}
        }
        push(&mut out, SmellKind::LinearSearchInLoop, s.line, &s.source);
    }

    for c in &scan.concats {
        let Some(&init) = scan.string_vars.get(&c.name) else { continue };
        let Some(&inner) = c.loops.last() else { continue };
        let Some(l) = scan.loops.get(inner) else { continue };
        let init_inside = init >= l.line && init <= l.end_line;
        if !init_inside {
            push(&mut out, SmellKind::StringConcatInLoop, c.line, &c.source);
        }
    }

    for a in &scan.awaits {
        let sequential = a.loops.iter().any(|&i| {
            scan.loops
                .get(i)
                .is_some_and(|l| matches!(l.kind, LoopKind::For | LoopKind::Comprehension) && !l.exits_early)
        });
        if sequential && !a.source.to_ascii_lowercase().contains("sleep") {
            push(&mut out, SmellKind::AwaitInLoop, a.line, &a.source);
        }
    }

    let mut deep_clone_lines: Vec<(u32, String)> = Vec::new();
    for c in &scan.calls {
        if c.loops.is_empty() {
            continue;
        }
        let member = c.canon.rsplit('.').next().unwrap_or(&c.canon);
        let free_of_loop = !any_arg_bound(scan, &c.loops, &c.args);

        // Regular expressions.
        if ctx.js {
            if c.canon == "RegExp" && free_of_loop && c.args.iter().all(|a| a.literal || !a.roots.is_empty()) {
                push(&mut out, SmellKind::RegexCompileInLoop, c.line, &c.source);
            }
        } else if c.canon.starts_with("re.")
            && PY_REGEX.contains(&member)
            && c.args.first().is_some_and(|a| a.literal && a.is_str)
        {
            push(&mut out, SmellKind::RegexCompileInLoop, c.line, &c.source);
        }

        // Sorting.
        let sorts = if ctx.js {
            matches!(member, "sort" | "toSorted") && c.callee.contains('.')
        } else {
            c.callee == "sorted" || (c.callee.ends_with(".sort") && c.callee.contains('.'))
        };
        let receiver_free = c.root.as_ref().is_none_or(|r| !bound_in(scan, &c.loops, r));
        if sorts && !(c.callee.contains('.') && c.root.is_none()) {
            push(&mut out, SmellKind::SortInLoop, c.line, &c.source);
        }

        // Io.
        if c.io.is_some() && !c.once {
            push(&mut out, SmellKind::IoInLoop, c.line, &c.source);
        }

        // Deep copies and serialisation.
        let is_deep = matches!(c.canon.as_str(), "copy.deepcopy" | "structuredClone" | "cloneDeep")
            || c.canon.ends_with(".cloneDeep")
            || c.canon == "deepcopy"
            || c.canon == "copy.deepcopy"
            || (c.canon == "JSON.parse" && c.args.first().is_some_and(|a| a.text.contains("JSON.stringify")));
        if is_deep {
            deep_clone_lines.push((c.line, c.source.clone()));
            push(&mut out, SmellKind::DeepCopyInLoop, c.line, &c.source);
        }

        // Queue operations on arrays.
        let queue_op = if ctx.js {
            (member == "shift" && c.args.is_empty() && c.callee.contains('.'))
                || (member == "unshift" && c.callee.contains('.'))
        } else {
            c.callee.contains('.')
                && ((member == "pop" && c.args.len() == 1 && c.args[0].int == Some(0))
                    || (member == "insert" && c.args.first().is_some_and(|a| a.int == Some(0))))
        };
        let deque = c.root.as_ref().is_some_and(|r| scan.containers.get(r) == Some(&Container::Deque));
        if queue_op && receiver_free && !deque {
            push(&mut out, SmellKind::QueueOnArrayInLoop, c.line, &c.source);
        }

        // Linear search through a method.
        let search_method = if ctx.js {
            matches!(member, "includes" | "indexOf" | "lastIndexOf")
                || (matches!(member, "find" | "findIndex" | "findLast" | "findLastIndex")
                    && c.args.first().is_some_and(|a| a.func))
        } else {
            matches!(member, "index" | "count") && c.args.len() == 1
        };
        if search_method && c.callee.contains('.') && c.callee.matches('.').count() <= 2 && !c.callee.contains("()") {
            let recv = c.callee.rsplit_once('.').map_or("", |(r, _)| r);
            let recv_root = recv.split('.').next().unwrap_or("");
            let needle_str = c.args.first().is_some_and(|a| a.is_str);
            let known = searched(scan, ctx, recv, recv_root);
            let free = !bound_in(scan, &c.loops, recv_root);
            let is_self_attr = ctx.self_name.is_some_and(|s| s == recv_root);
            let ident_like = recv_root.starts_with(|c: char| c.is_alphabetic() || c == '_' || c == '$');
            if free
                && ident_like
                && !needle_str
                && match known {
                    Searched::Fast => false,
                    Searched::Walks => true,
                    Searched::Unknown => !looks_like_lookup(recv),
                }
                && (!is_self_attr || recv.contains('.'))
                && !(ctx.js && c.is_new)
            {
                push(&mut out, SmellKind::LinearSearchInLoop, c.line, &c.source);
            }
        }
    }
    // Serialisation (after deep copies, so JSON.parse(JSON.stringify(x)) is one smell).
    for c in &scan.calls {
        if c.loops.is_empty() {
            continue;
        }
        let member = c.canon.rsplit('.').next().unwrap_or(&c.canon);
        let ser = if ctx.js {
            matches!(c.canon.as_str(), "JSON.parse" | "JSON.stringify")
        } else {
            PY_SERIAL.iter().any(|p| c.canon.starts_with(p))
                && SERIAL_MEMBERS.contains(&member)
                && !c.canon.starts_with("base64")
        };
        if ser
            && !deep_clone_lines
                .iter()
                .any(|(line, src)| *line == c.line && (src.contains(&c.source) || c.source.contains(src.as_str())))
        {
            push(&mut out, SmellKind::SerializeInLoop, c.line, &c.source);
        }
    }

    // Recursion with overlapping subproblems and no memo.
    let self_calls: Vec<&CallFact> = scan.calls.iter().filter(|c| is_self_call(c, ctx)).collect();
    if self_calls.len() >= 2 && !memoised(scan, ctx) {
        let steps = |c: &&CallFact| -> bool {
            !c.args.is_empty()
                && c.args.iter().all(|a| is_step_arg(&a.text, ctx.params).is_some())
                && c.args.iter().any(|a| is_step_arg(&a.text, ctx.params) == Some(true))
        };
        let stepping: Vec<&&CallFact> = self_calls.iter().filter(|c| steps(c)).collect();
        if stepping.len() >= 2 {
            let detail = stepping.iter().take(2).map(|c| c.source.as_str()).collect::<Vec<_>>().join(" ... ");
            push(&mut out, SmellKind::RecursionWithoutMemo, ctx.line, &detail);
        }
    }

    // Repeated work: the same literal read on every call, or a constant result recomputed.
    for c in &scan.calls {
        if c.io == Some(IoKind::Read)
            && !c.is_new
            && all_literal(c)
            && !(c.callee.ends_with("open") && writes_mode(c))
            && !c.callee.contains("getenv")
        {
            push(&mut out, SmellKind::RepeatedWork, c.line, &c.source);
        }
    }
    let memo_deco = ctx.decorators.iter().any(|d| MEMO_DECORATORS.iter().any(|k| d.to_ascii_lowercase().contains(k)));
    if ctx.params.is_empty()
        && ctx.stateless
        && !scan.loops.is_empty()
        && scan.has_return_value
        && !scan.is_generator
        && !memo_deco
        && scan.calls.iter().all(|c| c.io.is_none() && is_pure_call(c, scan, ctx))
    {
        push(&mut out, SmellKind::RepeatedWork, ctx.line, "no parameters: computes the same value on every call");
    }

    out.sort_by_key(|s| s.line);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn step_arguments_are_recognised() {
        let params = vec![Param { name: "n".into(), ..Param::default() }];
        assert_eq!(is_step_arg("n - 1", &params), Some(true));
        assert_eq!(is_step_arg("n-2", &params), Some(true));
        assert_eq!(is_step_arg("n", &params), Some(false));
        assert_eq!(is_step_arg("n * 2", &params), None);
        assert_eq!(is_step_arg("node.left", &params), None);
    }

    #[test]
    fn lookup_names_are_skipped() {
        assert!(looks_like_lookup("self.seen"));
        assert!(looks_like_lookup("user_map"));
        assert!(!looks_like_lookup("items"));
    }
}
