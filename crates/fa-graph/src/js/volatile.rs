//! Track references to built-in sources of time and randomness across ordinary JS
//! bindings. Reading a method is harmless. Only invoking the bound value is an effect.
use super::{ModuleInfo, call_args, txt, unwrap_expr};
use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;
use tree_sitter::Node;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Source {
    Global,
    Math,
    Date,
    FixedDate,
    Process,
    Performance,
    Crypto,
    Hrtime,
    Read,
}

impl Source {
    pub(super) fn root(name: &str) -> Option<Self> {
        match name {
            "globalThis" => Some(Self::Global),
            "Math" => Some(Self::Math),
            "Date" => Some(Self::Date),
            "process" => Some(Self::Process),
            "performance" => Some(Self::Performance),
            "crypto" => Some(Self::Crypto),
            _ => None,
        }
    }

    fn member(self, property: &str) -> Option<Self> {
        match (self, property) {
            (Self::Global, key) => Self::root(key),
            (Self::Math, "random")
            | (Self::Date | Self::Performance, "now")
            | (Self::Process, "uptime" | "cpuUsage" | "memoryUsage")
            | (Self::Hrtime, "bigint") => Some(Self::Read),
            (Self::Process, "hrtime") => Some(Self::Hrtime),
            (Self::Crypto, "webcrypto") => Some(Self::Crypto),
            (Self::Crypto, key) if key.starts_with("random") || key == "getRandomValues" => Some(Self::Read),
            (Self::Read | Self::Date | Self::FixedDate | Self::Hrtime, "call" | "apply") => Some(Self::Read),
            _ => None,
        }
    }

    pub(super) fn reads(self, is_new: bool, no_args: bool) -> bool {
        matches!(self, Self::Read | Self::Hrtime)
            || (self == Self::Date && (!is_new || no_args))
            || (self == Self::FixedDate && !is_new)
    }
}

#[derive(Debug)]
struct Binding {
    scope: Range<usize>,
    since: usize,
    source: Option<Source>,
}

/// Store only built-ins, aliases and names that shadow them. Look up a single
/// name even in files containing hundreds of unrelated method aliases.
#[derive(Debug, Default)]
pub(super) struct Bindings {
    entries: HashMap<String, Vec<Binding>>,
    pub outer: Option<Rc<Self>>,
}

impl Bindings {
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty() && self.outer.is_none()
    }

    pub fn contains(&self, name: &str) -> bool {
        self.entries.contains_key(name) || self.outer.as_ref().is_some_and(|parent| parent.contains(name))
    }

    fn local(&self, name: &str, position: usize) -> Option<&Binding> {
        self.entries
            .get(name)?
            .iter()
            .rev()
            .filter(|b| b.since <= position && b.scope.contains(&position))
            .min_by_key(|b| b.scope.len())
    }

    fn find(&self, name: &str, position: usize) -> Option<&Binding> {
        self.local(name, position).or_else(|| self.outer.as_ref()?.find(name, position))
    }

    pub fn declare(&mut self, name: &str, scope: Range<usize>, source: Option<Source>) {
        self.entries.entry(name.to_string()).or_default().push(Binding { since: scope.start, scope, source });
    }

    pub fn assign(&mut self, node: Node<'_>, body: Node<'_>, src: &str, module: &ModuleInfo) {
        let Some(left) = node.child_by_field_name("left").filter(|n| n.kind() == "identifier") else { return };
        let name = txt(left, src);
        let source = node.child_by_field_name("right").and_then(|v| resolve(v, src, module, self));
        let current = self.local(name, node.start_byte());
        if source.is_none() && current.is_none() {
            return;
        }
        let scope = current.map_or_else(|| body.byte_range(), |b| b.scope.clone());
        // Conditional assignment can introduce a possible reader but cannot
        // rule one out. Only an unconditional replacement clears the binding.
        if source.is_none()
            && !node
                .parent()
                .filter(|n| n.kind() == "expression_statement")
                .and_then(|stmt| stmt.parent())
                .is_some_and(|block| block.byte_range() == scope)
        {
            return;
        }
        self.entries.entry(name.to_string()).or_default().push(Binding { scope, since: node.end_byte(), source });
    }
}

pub(super) fn lookup(module: &ModuleInfo, bindings: &Bindings, name: &str, pos: usize) -> Option<Source> {
    if let Some(binding) = bindings.find(name, pos).or_else(|| module.sources.find(name, pos)) {
        return binding.source;
    }
    let root = Source::root(name)?;
    (module.sources.contains(name) || (!module.defs.contains(name) && !module.vars.contains(name))).then_some(root)
}

pub(super) fn module_scope(mut node: Node<'_>, src: &str) -> Range<usize> {
    if node.kind() != "variable_declaration" {
        while let Some(parent) = node.parent() {
            if matches!(
                parent.kind(),
                "statement_block" | "for_statement" | "for_in_statement" | "switch_body" | "catch_clause"
            ) {
                return parent.byte_range();
            }
            node = parent;
        }
    }
    0..src.len()
}

fn key<'a>(node: Node<'_>, src: &'a str) -> Option<&'a str> {
    let name = txt(node, src);
    match node.kind() {
        "property_identifier" | "shorthand_property_identifier_pattern" => Some(name),
        "string" => name.get(1..name.len().checked_sub(1)?),
        _ => None,
    }
}

pub(super) fn resolve(node: Node<'_>, src: &str, module: &ModuleInfo, bindings: &Bindings) -> Option<Source> {
    let node = unwrap_expr(node);
    let resolve = |value| resolve(value, src, module, bindings);
    match node.kind() {
        "identifier" => lookup(module, bindings, txt(node, src), node.start_byte()),
        "member_expression" | "subscript_expression" => {
            let field = if node.kind() == "member_expression" { "property" } else { "index" };
            let property = key(node.child_by_field_name(field)?, src)?;
            resolve(node.child_by_field_name("object")?)?.member(property)
        }
        "call_expression" => {
            let member = unwrap_expr(node.child_by_field_name("function")?);
            if key(member.child_by_field_name("property")?, src)? != "bind" {
                return None;
            }
            let source = resolve(member.child_by_field_name("object")?)?;
            if source == Source::Date && call_args(node).get(1).is_some_and(|arg| arg.kind() != "spread_element") {
                Some(Source::FixedDate)
            } else {
                Some(source)
            }
        }
        _ => None,
    }
}

/// Visit each destructuring pattern once regardless of how many names it declares.
pub(super) fn declarations<'a>(
    node: Node<'_>,
    src: &'a str,
    module: &ModuleInfo,
    bindings: &Bindings,
) -> HashMap<&'a str, Source> {
    let mut names = HashMap::new();
    if node.kind() != "variable_declarator" {
        return names;
    }
    let Some(value) = node.child_by_field_name("value").and_then(|v| resolve(v, src, module, bindings)) else {
        return names;
    };
    let Some(pattern) = node.child_by_field_name("name") else { return names };
    match pattern.kind() {
        "identifier" => {
            names.insert(txt(pattern, src), value);
        }
        "object_pattern" => {
            let mut cursor = pattern.walk();
            for part in pattern.named_children(&mut cursor) {
                let (local, property) = match part.kind() {
                    "shorthand_property_identifier_pattern" => (part, part),
                    "pair_pattern" => {
                        let (Some(local), Some(key)) =
                            (part.child_by_field_name("value"), part.child_by_field_name("key"))
                        else {
                            continue;
                        };
                        (local, key)
                    }
                    _ => continue,
                };
                if let Some(source) = key(property, src).and_then(|p| value.member(p)) {
                    names.insert(txt(local, src), source);
                }
            }
        }
        _ => {}
    }
    names
}
