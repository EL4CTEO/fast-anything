//! The HeavyTopLevelImport smell: a module imported at the top of a file that exactly one function
//! uses (and nothing else in the file, including decorators, default values and class bodies).

use crate::tables::split_alias;
use crate::text::{line_of, one_line, txt};
use fa_core::graph::{Import, Smell, SmellKind, Symbol, SymbolKind};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::hash::{BuildHasherDefault, Hasher};
use std::num::NonZeroU16;
use tree_sitter::{Node, TreeCursor};

/// Direct O(1) child lookup by a precomputed grammar field id.
#[inline]
pub(crate) fn field_child<'t>(n: Node<'t>, id: Option<NonZeroU16>) -> Option<Node<'t>> {
    id.and_then(|id| n.child_by_field_id(id.get()))
}

#[derive(Default)]
pub(crate) struct FxHasher {
    hash: u64,
}

const FX_K: u64 = 0x517c_c1b7_2722_0a95;

impl FxHasher {
    #[inline]
    fn add(&mut self, word: u64) {
        self.hash = (self.hash.rotate_left(5) ^ word).wrapping_mul(FX_K);
    }
}

impl Hasher for FxHasher {
    #[inline]
    fn write(&mut self, mut bytes: &[u8]) {
        while bytes.len() >= 8 {
            let word =
                u64::from_ne_bytes([bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7]]);
            self.add(word);
            bytes = &bytes[8..];
        }
        if bytes.len() >= 4 {
            let word = u32::from_ne_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
            self.add(u64::from(word));
            bytes = &bytes[4..];
        }
        if bytes.len() >= 2 {
            let word = u16::from_ne_bytes([bytes[0], bytes[1]]);
            self.add(u64::from(word));
            bytes = &bytes[2..];
        }
        if let Some(&b) = bytes.first() {
            self.add(u64::from(b));
        }
    }

    #[inline]
    fn write_u8(&mut self, i: u8) {
        self.add(u64::from(i));
    }

    #[inline]
    fn write_u16(&mut self, i: u16) {
        self.add(u64::from(i));
    }

    #[inline]
    fn write_u32(&mut self, i: u32) {
        self.add(u64::from(i));
    }

    #[inline]
    fn write_u64(&mut self, i: u64) {
        self.add(i);
    }

    #[inline]
    fn write_usize(&mut self, i: usize) {
        self.add(i as u64);
    }

    #[inline]
    fn finish(&self) -> u64 {
        self.hash
    }
}

pub(crate) type FastMap<K, V> = HashMap<K, V, BuildHasherDefault<FxHasher>>;
pub(crate) type FastSet<K> = HashSet<K, BuildHasherDefault<FxHasher>>;

/// Traverse every direct child of the node at `walk` using a single reusable `TreeCursor`,
/// preserving `walk` at the original node on return.
#[inline]
pub(crate) fn for_each_child<'t>(
    walk: &mut TreeCursor<'t>,
    named_only: bool,
    mut f: impl FnMut(Node<'t>, &mut TreeCursor<'t>),
) {
    let origin = walk.node().id();
    if walk.goto_first_child() {
        loop {
            let ch = walk.node();
            if !named_only || ch.is_named() {
                f(ch, walk);
            }
            debug_assert_eq!(walk.node().id(), ch.id(), "for_each_child callback moved walk off child");
            if !walk.goto_next_sibling() {
                break;
            }
        }
        let _ = walk.goto_parent();
    }
    debug_assert_eq!(walk.node().id(), origin, "for_each_child failed to restore origin");
}

/// Traverse every direct named child of `n`. Small nodes (<= 16 named children, the vast majority
/// of AST expressions/statements) index directly with zero `TreeCursor` heap allocations; larger
/// blocks use a `TreeCursor` to stay strictly linear.
#[inline]
pub(crate) fn for_each_named_child<'t>(
    n: Node<'t>,
    walk: &mut TreeCursor<'t>,
    mut f: impl FnMut(Node<'t>, &mut TreeCursor<'t>),
) {
    let count = n.named_child_count();
    if count <= 16 {
        for i in 0..count {
            if let Some(ch) = n.named_child(crate::text::u32_of(i)) {
                f(ch, walk);
            }
        }
    } else if walk.node().id() == n.id() {
        for_each_child(walk, true, f);
    } else {
        let mut sub_walk = n.walk();
        for_each_child(&mut sub_walk, true, f);
    }
}

/// Modules that cost nothing to import or only describe types: never worth a lazy import.
const NEVER_LAZY: &[&str] = &["__future__", "typing", "typing_extensions", "types"];

/// Can this import be moved into the one function that needs it? Relative imports and `__future__`
/// cannot; neither can type-only modules. Everything else can, and the detectors decide, from the
/// measured import time, whether it matters.
fn is_lazy_candidate(module: &str) -> bool {
    !(module.starts_with('.') || module.is_empty() || NEVER_LAZY.contains(&module))
}

/// The local names an import binds (Python and JavaScript share the `orig as alias` convention).
fn bound_names(imp: &Import, js: bool) -> Vec<&str> {
    if imp.names.is_empty() {
        if js {
            return Vec::new();
        }
        return vec![imp.module.split('.').next().unwrap_or("")];
    }
    let mut out = Vec::with_capacity(imp.names.len());
    for entry in &imp.names {
        if entry.starts_with("export") || entry == "*" {
            continue;
        }
        let (orig, alias) = split_alias(entry);
        out.push(alias.unwrap_or(orig));
    }
    out
}

/// Maps each queried source line to the index of the outermost callable symbol enclosing it,
/// matching `callable.iter().copied().filter(...).max_by_key(|&i| end_line - line)` in O((S + L) log S).
fn outermost_owners(symbols: &[Symbol], queries: &mut Vec<u32>) -> FastMap<u32, Option<usize>> {
    let mut owners: FastMap<u32, Option<usize>> =
        FastMap::with_capacity_and_hasher(queries.len(), BuildHasherDefault::default());
    if queries.is_empty() {
        return owners;
    }
    queries.sort_unstable();
    queries.dedup();

    // Events: (line, is_end, span, sym_idx). Start events (false) sort before end events (true).
    let mut events: Vec<(u32, bool, usize, usize)> = Vec::new();
    for (i, s) in symbols.iter().enumerate() {
        if s.kind != SymbolKind::Class && s.line <= s.end_line {
            let span = (s.end_line - s.line) as usize;
            events.push((s.line, false, span, i));
            if let Some(after) = s.end_line.checked_add(1) {
                events.push((after, true, span, i));
            }
        }
    }
    events.sort_unstable_by_key(|&(line, is_end, _, _)| (line, is_end));

    let mut active: BTreeSet<(usize, usize)> = BTreeSet::new();
    let mut ev = 0usize;
    for &line in queries.iter() {
        while ev < events.len() && events[ev].0 <= line {
            let (_, is_end, span, idx) = events[ev];
            if is_end {
                active.remove(&(span, idx));
            } else {
                active.insert((span, idx));
            }
            ev += 1;
        }
        let owner = active.last().map(|&(_, idx)| idx);
        if owner.is_some() {
            owners.insert(line, owner);
        }
    }
    owners
}

/// True when `line` falls inside any callable symbol's `[line, end_line]` span, in O(log S).
struct CallableIntervals(Vec<(u32, u32)>);

impl CallableIntervals {
    fn new(symbols: &[Symbol]) -> Self {
        let mut spans: Vec<(u32, u32)> =
            symbols.iter().filter(|s| s.is_callable() && s.line <= s.end_line).map(|s| (s.line, s.end_line)).collect();
        if spans.is_empty() {
            return Self(spans);
        }
        spans.sort_unstable();
        let mut merged: Vec<(u32, u32)> = Vec::with_capacity(spans.len());
        for (start, end) in spans {
            if let Some(last) = merged.last_mut()
                && start <= last.1.saturating_add(1)
            {
                if end > last.1 {
                    last.1 = end;
                }
            } else {
                merged.push((start, end));
            }
        }
        Self(merged)
    }

    #[inline]
    fn contains(&self, line: u32) -> bool {
        let idx = self.0.partition_point(|&(start, _)| start <= line);
        idx > 0 && line <= self.0[idx - 1].1
    }
}

/// Adds a HeavyTopLevelImport smell to the one function that uses a heavy top-level import.
/// `skip_lines` are import lines that never run (TypeScript type-only imports).
pub(crate) fn mark_heavy_imports_skipping(
    root: Node<'_>,
    src: &str,
    imports: &[Import],
    symbols: &mut [Symbol],
    js: bool,
    skip_lines: &[u32],
) {
    let mut candidates: Vec<(&Import, Vec<&str>)> = Vec::new();
    let mut wanted: FastSet<&str> = FastSet::default();
    for imp in imports {
        if !imp.top_level || !is_lazy_candidate(&imp.module) || skip_lines.contains(&imp.line) {
            continue;
        }
        let names = bound_names(imp, js);
        if !names.is_empty() {
            for &name in &names {
                wanted.insert(name);
            }
            candidates.push((imp, names));
        }
    }
    if candidates.is_empty() {
        return;
    }

    let mut uses: FastMap<&str, Vec<u32>> = FastMap::default();
    let mut walk = root.walk();
    collect_uses(root, &mut walk, src, &wanted, &mut uses, false);

    let mut query_lines: Vec<u32> = Vec::new();
    for (_, names) in &candidates {
        for name in names {
            if let Some(lines) = uses.get(name) {
                query_lines.extend_from_slice(lines);
            }
        }
    }
    let owners = outermost_owners(symbols, &mut query_lines);

    let mut src_lines: Option<Vec<&str>> = None;
    let mut additions: Vec<(usize, Smell)> = Vec::new();
    for (imp, names) in candidates {
        let mut users: FastSet<Option<usize>> = FastSet::default();
        for name in &names {
            if let Some(lines) = uses.get(name) {
                for &line in lines {
                    users.insert(owners.get(&line).copied().flatten());
                    if users.len() > 1 {
                        break;
                    }
                }
            }
            if users.len() > 1 {
                break;
            }
        }
        if users.len() == 1
            && let Some(Some(idx)) = users.into_iter().next()
        {
            let lines = src_lines.get_or_insert_with(|| src.lines().collect());
            let detail = lines.get(imp.line.saturating_sub(1) as usize).map(|l| one_line(l, 120)).unwrap_or_default();
            additions.push((idx, Smell { kind: SmellKind::HeavyTopLevelImport, line: imp.line, detail }));
        }
    }
    for (idx, smell) in additions {
        symbols[idx].smells.push(smell);
    }
}

/// Single-pass Python import analysis: marks both HeavyTopLevelImport smells and deferrable
/// top-level imports using one AST `collect_uses` walk instead of two.
pub(crate) fn mark_python_imports(
    root: Node<'_>,
    src: &str,
    imports: &mut [Import],
    symbols: &mut [Symbol],
    public: &[String],
) {
    let mut heavy_candidates: Vec<(usize, Vec<&str>)> = Vec::new();
    let mut defer_candidates: Vec<(usize, Vec<&str>)> = Vec::new();
    let mut wanted: FastSet<&str> = FastSet::default();

    for (at, imp) in imports.iter().enumerate() {
        if !imp.top_level || NEVER_LAZY.contains(&imp.module.as_str()) {
            continue;
        }
        let names = bound_names(imp, false);
        if names.is_empty() {
            continue;
        }
        let has_star = imp.names.iter().any(|n| n == "*");
        if !has_star {
            for &name in &names {
                wanted.insert(name);
            }
            defer_candidates.push((at, names.clone()));
        }
        if is_lazy_candidate(&imp.module) {
            for &name in &names {
                wanted.insert(name);
            }
            heavy_candidates.push((at, names));
        }
    }
    if wanted.is_empty() {
        return;
    }

    let mut uses: FastMap<&str, Vec<u32>> = FastMap::default();
    let mut walk = root.walk();
    collect_uses(root, &mut walk, src, &wanted, &mut uses, false);

    if !heavy_candidates.is_empty() {
        let mut query_lines: Vec<u32> = Vec::new();
        for (_, names) in &heavy_candidates {
            for name in names {
                if let Some(lines) = uses.get(name) {
                    query_lines.extend_from_slice(lines);
                }
            }
        }
        let owners = outermost_owners(symbols, &mut query_lines);
        let mut src_lines: Option<Vec<&str>> = None;
        let mut additions: Vec<(usize, Smell)> = Vec::new();
        for (at, names) in heavy_candidates {
            let imp = &imports[at];
            let mut users: FastSet<Option<usize>> = FastSet::default();
            for name in &names {
                if let Some(lines) = uses.get(name) {
                    for &line in lines {
                        users.insert(owners.get(&line).copied().flatten());
                        if users.len() > 1 {
                            break;
                        }
                    }
                }
                if users.len() > 1 {
                    break;
                }
            }
            if users.len() == 1
                && let Some(Some(idx)) = users.into_iter().next()
            {
                let lines = src_lines.get_or_insert_with(|| src.lines().collect());
                let detail =
                    lines.get(imp.line.saturating_sub(1) as usize).map(|l| one_line(l, 120)).unwrap_or_default();
                additions.push((idx, Smell { kind: SmellKind::HeavyTopLevelImport, line: imp.line, detail }));
            }
        }
        for (idx, smell) in additions {
            symbols[idx].smells.push(smell);
        }
    }

    if !defer_candidates.is_empty() {
        let mut typed: FastSet<&str> = FastSet::default();
        let mut type_walk = root.walk();
        collect_annotated(root, &mut type_walk, src, false, &mut typed);
        let intervals = CallableIntervals::new(symbols);
        let mut updates: Vec<(usize, bool)> = Vec::with_capacity(defer_candidates.len());
        for (at, names) in defer_candidates {
            let used: Vec<u32> = names.iter().filter_map(|n| uses.get(n)).flatten().copied().collect();
            let deferrable = !used.is_empty()
                && used.iter().all(|&l| intervals.contains(l))
                && !names.iter().any(|n| typed.contains(n) || public.iter().any(|p| p == n));
            updates.push((at, deferrable));
        }
        for (at, deferrable) in updates {
            imports[at].deferrable = deferrable;
        }
    }
}

fn collect_annotated<'s>(
    n: Node<'s>,
    walk: &mut TreeCursor<'s>,
    src: &'s str,
    typed: bool,
    out: &mut FastSet<&'s str>,
) {
    let typed = typed || n.kind() == "type";
    if typed && n.kind() == "identifier" {
        out.insert(txt(n, src));
        return;
    }
    if matches!(
        n.kind(),
        "import_statement" | "import_from_statement" | "future_import_statement" | "string" | "comment"
    ) || n.child_count() == 0
    {
        return;
    }
    for_each_child(walk, true, |ch, walk| {
        collect_annotated(ch, walk, src, typed, out);
    });
}

/// Where each wanted name is used: the line of the use, or 0 when the use runs when the module loads
/// (a default value of a parameter). Type annotations are not uses: they never run.
fn collect_uses<'s>(
    n: Node<'s>,
    walk: &mut TreeCursor<'s>,
    src: &'s str,
    wanted: &FastSet<&str>,
    out: &mut FastMap<&'s str, Vec<u32>>,
    at_load: bool,
) {
    match n.kind() {
        "import_statement" | "import_from_statement" | "future_import_statement" => return,
        "export_statement" if n.child_by_field_name("source").is_some() => return,
        "type"
        | "type_annotation"
        | "type_arguments"
        | "type_parameters"
        | "type_alias_declaration"
        | "interface_declaration"
        | "string_content"
        | "comment"
        | "regex"
        | "number"
        | "property_identifier" => return,
        "string" | "template_string"
            if (0..n.named_child_count()).all(|i| {
                n.named_child(crate::text::u32_of(i))
                    .is_none_or(|c| !matches!(c.kind(), "interpolation" | "template_substitution"))
            }) =>
        {
            return;
        }
        "identifier" | "type_identifier" | "shorthand_property_identifier" => {
            let t = txt(n, src);
            if wanted.contains(t) {
                let is_member = n.parent().is_some_and(|p| {
                    let by = |f: &str| p.child_by_field_name(f).is_some_and(|c| c.id() == n.id());
                    (p.kind() == "attribute" && by("attribute"))
                        || (p.kind() == "member_expression" && by("property"))
                        || (p.kind() == "keyword_argument" && by("name"))
                });
                if !is_member {
                    out.entry(t).or_default().push(if at_load { 0 } else { line_of(n) });
                }
            }
            return;
        }
        _ => {}
    }
    if n.child_count() == 0 {
        return;
    }
    for_each_child(walk, true, |ch, walk| {
        if ch.child_count() > 0
            || matches!(ch.kind(), "identifier" | "type_identifier" | "shorthand_property_identifier")
        {
            collect_uses(ch, walk, src, wanted, out, at_load || is_default_value(n, ch));
        }
    });
}

fn is_default_value(parent: Node<'_>, child: Node<'_>) -> bool {
    let by = |f: &str| parent.child_by_field_name(f).is_some_and(|c| c.id() == child.id());
    match parent.kind() {
        "default_parameter" | "typed_default_parameter" | "required_parameter" | "optional_parameter" => by("value"),
        "assignment_pattern" => by("right") && parent.parent().is_some_and(|p| matches!(p.kind(), "formal_parameters")),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sym(name: &str, kind: SymbolKind, line: u32, end_line: u32) -> Symbol {
        Symbol { name: name.to_string(), kind, line, end_line, ..Symbol::default() }
    }

    #[test]
    fn outermost_owners_matches_linear_scan_on_nested_and_class_spans() {
        let symbols = vec![
            sym("OuterClass", SymbolKind::Class, 1, 50),
            sym("outer_fn", SymbolKind::Function, 2, 40),
            sym("inner_fn", SymbolKind::Function, 10, 20),
            sym("sibling_fn", SymbolKind::Function, 10, 20),
            sym("other_fn", SymbolKind::Function, 45, 49),
        ];
        let mut queries = vec![1, 2, 5, 10, 15, 20, 21, 40, 42, 45, 50, 51];
        let fast = outermost_owners(&symbols, &mut queries);
        for line in [1u32, 2, 5, 10, 15, 20, 21, 40, 42, 45, 50, 51] {
            let expected = symbols
                .iter()
                .enumerate()
                .filter(|(_, s)| s.kind != SymbolKind::Class && s.line <= line && line <= s.end_line)
                .max_by_key(|&(_, s)| s.end_line - s.line)
                .map(|(i, _)| i);
            assert_eq!(fast.get(&line).copied().flatten(), expected, "line {line}");
        }
    }

    #[test]
    fn callable_intervals_merges_adjacent_and_nested_spans() {
        let symbols = vec![
            sym("C", SymbolKind::Class, 1, 30),
            sym("a", SymbolKind::Function, 2, 5),
            sym("b", SymbolKind::Method, 6, 8),
            sym("nested", SymbolKind::Function, 3, 4),
            sym("c", SymbolKind::Function, 15, 20),
        ];
        let intervals = CallableIntervals::new(&symbols);
        assert!(intervals.contains(2));
        assert!(intervals.contains(3));
        assert!(intervals.contains(5));
        assert!(intervals.contains(6));
        assert!(intervals.contains(8));
        assert!(!intervals.contains(1));
        assert!(!intervals.contains(9));
        assert!(!intervals.contains(14));
        assert!(intervals.contains(15));
        assert!(intervals.contains(20));
        assert!(!intervals.contains(21));
    }

    #[test]
    fn mark_python_imports_single_pass_heavy_and_deferrable() {
        let src = "\
import numpy as np
import json
import os
import yaml
from typing import List

__all__ = [\"public_api\"]

def only_yaml(xs):
    return yaml.safe_dump(xs)

def uses_json(xs):
    return json.dumps(xs)

def uses_json_and_public(xs: List[int]):
    public_api(xs)
    return json.dumps(xs)

def uses_np_at_load(
    x=np.array([1]),
):
    return x
";
        let Some(tree) = crate::parse(src, crate::Grammar::Python) else { return };
        let (symbols, imports, _) = crate::py::extract(tree.root_node(), src);

        let np = imports.iter().find(|i| i.module == "numpy").map(|i| i.deferrable);
        let json = imports.iter().find(|i| i.module == "json").map(|i| i.deferrable);
        let os = imports.iter().find(|i| i.module == "os").map(|i| i.deferrable);
        let yaml = imports.iter().find(|i| i.module == "yaml").map(|i| i.deferrable);
        assert_eq!(np, Some(false));
        assert_eq!(json, Some(true));
        assert_eq!(os, Some(false));
        assert_eq!(yaml, Some(true));

        let only_yaml = symbols.iter().find(|s| s.name == "only_yaml");
        let uses_json = symbols.iter().find(|s| s.name == "uses_json");
        let uses_json_public = symbols.iter().find(|s| s.name == "uses_json_and_public");
        let at_load = symbols.iter().find(|s| s.name == "uses_np_at_load");
        assert_eq!(
            only_yaml.map(|s| s.smells.iter().filter(|sm| sm.kind == SmellKind::HeavyTopLevelImport).count()),
            Some(1)
        );
        assert!(uses_json.is_some_and(|s| !s.smells.iter().any(|sm| sm.kind == SmellKind::HeavyTopLevelImport)));
        assert!(uses_json_public.is_some_and(|s| !s.smells.iter().any(|sm| sm.kind == SmellKind::HeavyTopLevelImport)));
        assert!(at_load.is_some_and(|s| !s.smells.iter().any(|sm| sm.kind == SmellKind::HeavyTopLevelImport)));
    }

    #[test]
    fn for_each_child_restores_origin_on_nested_walk() {
        let src = "def f(a, b):\n    if a:\n        return b\n    return a\n\ndef g():\n    return 1\n";
        let Some(tree) = crate::parse(src, crate::Grammar::Python) else { return };
        let root = tree.root_node();
        let root_id = root.id();
        let mut walk = root.walk();
        let mut visited = 0usize;
        for_each_child(&mut walk, true, |ch, walk| {
            visited += 1;
            for_each_named_child(ch, walk, |_, _| {});
        });
        assert_eq!(visited, 2);
        assert_eq!(walk.node().id(), root_id);
    }

    #[test]
    fn mark_python_imports_tracks_uses_inside_fstring_interpolations() {
        let src = "\
import json

def render(x):
    return f\"payload={json.dumps(x)}\"
";
        let Some(tree) = crate::parse(src, crate::Grammar::Python) else { return };
        let (symbols, imports, _) = crate::py::extract(tree.root_node(), src);
        let json = imports.iter().find(|i| i.module == "json").map(|i| i.deferrable);
        assert_eq!(json, Some(true), "import used inside f-string interpolation must be deferrable");
        let render = symbols.iter().find(|s| s.name == "render");
        assert_eq!(
            render.map(|s| s.smells.iter().filter(|sm| sm.kind == SmellKind::HeavyTopLevelImport).count()),
            Some(1),
            "import used inside f-string interpolation must attribute HeavyTopLevelImport"
        );
    }
}
