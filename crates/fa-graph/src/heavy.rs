//! The HeavyTopLevelImport smell: a module imported at the top of a file that exactly one function
//! uses (and nothing else in the file, including decorators, default values and class bodies).

use crate::tables::split_alias;
use crate::text::{line_of, one_line, txt};
use fa_core::graph::{Import, Smell, SmellKind, Symbol, SymbolKind};
use std::collections::{HashMap, HashSet};
use tree_sitter::Node;

/// Modules that cost nothing to import or only describe types: never worth a lazy import.
const NEVER_LAZY: &[&str] = &["__future__", "typing", "typing_extensions", "types"];

/// Can this import be moved into the one function that needs it? Relative imports and `__future__`
/// cannot; neither can type-only modules. Everything else can, and the detectors decide, from the
/// measured import time, whether it matters.
fn is_lazy_candidate(module: &str) -> bool {
    !(module.starts_with('.') || module.is_empty() || NEVER_LAZY.contains(&module))
}

/// The local names an import binds (Python and JavaScript share the `orig as alias` convention).
fn bound_names(imp: &Import, js: bool) -> Vec<String> {
    if imp.names.is_empty() {
        if js {
            return Vec::new();
        }
        return vec![imp.module.split('.').next().unwrap_or("").to_string()];
    }
    let mut out = Vec::new();
    for entry in &imp.names {
        if entry.starts_with("export") || entry == "*" {
            continue;
        }
        let (orig, alias) = split_alias(entry);
        out.push(alias.unwrap_or(orig).to_string());
    }
    out
}

/// Adds a HeavyTopLevelImport smell to the one function that uses a heavy top-level import.
/// `skip_lines` are import lines that never run (TypeScript type-only imports).
pub(crate) fn mark_heavy_imports(root: Node<'_>, src: &str, imports: &[Import], symbols: &mut [Symbol], js: bool) {
    mark_heavy_imports_skipping(root, src, imports, symbols, js, &[]);
}

pub(crate) fn mark_heavy_imports_skipping(
    root: Node<'_>,
    src: &str,
    imports: &[Import],
    symbols: &mut [Symbol],
    js: bool,
    skip_lines: &[u32],
) {
    let candidates: Vec<(&Import, Vec<String>)> = imports
        .iter()
        .filter(|i| i.top_level && is_lazy_candidate(&i.module) && !skip_lines.contains(&i.line))
        .map(|i| (i, bound_names(i, js)))
        .filter(|(_, names)| !names.is_empty())
        .collect();
    if candidates.is_empty() {
        return;
    }
    let wanted: HashSet<&str> = candidates.iter().flat_map(|(_, n)| n.iter().map(String::as_str)).collect();
    let mut uses: HashMap<String, Vec<u32>> = HashMap::new();
    collect_uses(root, src, &wanted, &mut uses);

    let callable: Vec<usize> =
        symbols.iter().enumerate().filter(|(_, s)| s.kind != SymbolKind::Class).map(|(i, _)| i).collect();
    let outermost = |line: u32| -> Option<usize> {
        callable
            .iter()
            .copied()
            .filter(|&i| symbols[i].line <= line && line <= symbols[i].end_line)
            .max_by_key(|&i| symbols[i].end_line - symbols[i].line)
    };
    let lines: Vec<&str> = src.lines().collect();
    let mut additions: Vec<(usize, Smell)> = Vec::new();
    for (imp, names) in candidates {
        let mut users: HashSet<Option<usize>> = HashSet::new();
        for name in &names {
            for &line in uses.get(name).map(Vec::as_slice).unwrap_or(&[]) {
                users.insert(outermost(line));
            }
        }
        if users.len() == 1
            && let Some(Some(idx)) = users.into_iter().next()
        {
            let detail = lines.get(imp.line.saturating_sub(1) as usize).map(|l| one_line(l, 120)).unwrap_or_default();
            additions.push((idx, Smell { kind: SmellKind::HeavyTopLevelImport, line: imp.line, detail }));
        }
    }
    for (idx, smell) in additions {
        symbols[idx].smells.push(smell);
    }
}

/// Tells the top-level imports of a Python file that nothing needs while the module loads. A name in
/// an annotation counts as needed: most versions of Python look it up when they define the function.
/// An import that nothing in the file uses, or that `__all__` lists, is there for other files.
pub(crate) fn mark_deferrable(
    root: Node<'_>,
    src: &str,
    imports: &mut [Import],
    symbols: &[Symbol],
    public: &[String],
) {
    let named: Vec<(usize, Vec<String>)> = imports
        .iter()
        .enumerate()
        .filter(|(_, i)| i.top_level && !NEVER_LAZY.contains(&i.module.as_str()))
        .filter(|(_, i)| !i.names.iter().any(|n| n == "*"))
        .map(|(at, i)| (at, bound_names(i, false)))
        .collect();
    let wanted: HashSet<&str> = named.iter().flat_map(|(_, names)| names.iter().map(String::as_str)).collect();
    if wanted.is_empty() {
        return;
    }
    let mut uses: HashMap<String, Vec<u32>> = HashMap::new();
    collect_uses(root, src, &wanted, &mut uses);
    let mut typed = HashSet::new();
    collect_annotated(root, src, false, &mut typed);
    // The insides of a function start after its first line, unless it is a one-liner: its decorators are
    // above it and its default values were told apart already.
    let inside = |line: u32| symbols.iter().any(|s| s.is_callable() && s.line <= line && line <= s.end_line);
    for (at, names) in named {
        let used: Vec<u32> = names.iter().filter_map(|n| uses.get(n)).flatten().copied().collect();
        imports[at].deferrable = !used.is_empty()
            && used.iter().all(|&l| inside(l))
            && !names.iter().any(|n| typed.contains(n.as_str()) || public.contains(n));
    }
}

fn collect_annotated<'s>(n: Node<'_>, src: &'s str, typed: bool, out: &mut HashSet<&'s str>) {
    let typed = typed || n.kind() == "type";
    if typed && n.kind() == "identifier" {
        out.insert(txt(n, src));
    }
    let mut c = n.walk();
    for ch in n.named_children(&mut c) {
        collect_annotated(ch, src, typed, out);
    }
}

/// Where each wanted name is used: the line of the use, or 0 when the use runs when the module loads
/// (a default value of a parameter). Type annotations are not uses: they never run.
fn collect_uses(n: Node<'_>, src: &str, wanted: &HashSet<&str>, out: &mut HashMap<String, Vec<u32>>) {
    collect_uses_in(n, src, wanted, out, false);
}

fn is_default_value(parent: Node<'_>, child: Node<'_>) -> bool {
    let by = |f: &str| parent.child_by_field_name(f).is_some_and(|c| c.id() == child.id());
    match parent.kind() {
        "default_parameter" | "typed_default_parameter" | "required_parameter" | "optional_parameter" => by("value"),
        "assignment_pattern" => by("right") && parent.parent().is_some_and(|p| matches!(p.kind(), "formal_parameters")),
        _ => false,
    }
}

fn collect_uses_in(n: Node<'_>, src: &str, wanted: &HashSet<&str>, out: &mut HashMap<String, Vec<u32>>, at_load: bool) {
    match n.kind() {
        "import_statement" | "import_from_statement" | "future_import_statement" => return,
        "export_statement" if n.child_by_field_name("source").is_some() => return,
        "type"
        | "type_annotation"
        | "type_arguments"
        | "type_parameters"
        | "type_alias_declaration"
        | "interface_declaration" => return,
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
                    out.entry(t.to_string()).or_default().push(if at_load { 0 } else { line_of(n) });
                }
            }
            return;
        }
        _ => {}
    }
    let mut c = n.walk();
    for ch in n.children(&mut c) {
        if ch.named_child_count() > 0
            || matches!(ch.kind(), "identifier" | "type_identifier" | "shorthand_property_identifier")
        {
            collect_uses_in(ch, src, wanted, out, at_load || is_default_value(n, ch));
        }
    }
}
