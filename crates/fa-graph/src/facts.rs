//! Facts the contract has no field for, carried inside the file index.
//!
//! The resolver needs details that `fa_core::graph` cannot hold: the base classes of a class,
//! the names a function binds itself (which hide an imported or module-level name of the same
//! spelling), the class a local variable was built from (`c = Cart(...)`), and the names a file
//! exports as aliases or as its default. The walkers read them from the syntax tree while they
//! index the file, and write them as ONE extra [`Import`] at the end of `FileIndex::imports`:
//!
//! - its `module` is [`FACT_MODULE`], which no real import can have, and `top_level` is false;
//! - each entry of `names` is one fact, fields separated by a unit separator character.
//!
//! The entry is always there (even for a file with nothing to say) because it also holds the
//! extractor version that produced the index: an unchanged file is only reused when its index came
//! from the current version (see `build`), so a better extractor is never held back by a stored map.
//!
//! The facts travel with the file index, so they survive being stored and reused by hash, and the
//! resolver never has to read the source again. Use [`is_fact_import`] to leave the entry out when
//! listing a file's imports.

use fa_core::graph::Import;

/// Version of the extractors. Raise it whenever an extractor changes what it reports, so stored
/// indexes of unchanged files are made again.
pub(crate) const EXTRACTOR_VERSION: u32 = 26;

/// The `module` of the pseudo import that carries the facts.
pub(crate) const FACT_MODULE: &str = "\u{1}fa-graph:facts";
const SEP: char = '\u{1f}';

/// True for the pseudo import that carries fa-graph's own facts (not a real import of the file).
pub fn is_fact_import(import: &Import) -> bool {
    import.module == FACT_MODULE
}

/// What one function binds itself.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ScopeFacts {
    /// Symbol name of the function.
    pub name: String,
    /// Names bound in its body (assignments, loop and `with`/`catch` targets, destructuring,
    /// imports, nested definitions) that some call in the file starts with.
    pub bound: Vec<String>,
    /// Variables assigned exactly once from `Class(...)` / `new Class(...)`: (variable, class as written).
    pub instances: Vec<(String, String)>,
}

/// Everything collected for one file.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Facts {
    /// Class symbol name and its base classes as written.
    pub bases: Vec<(String, Vec<String>)>,
    /// One entry per function that binds something a call starts with.
    pub scopes: Vec<ScopeFacts>,
    /// Name of the symbol the file exports as its default (JavaScript and TypeScript), or the
    /// local name when that is an import.
    pub default_export: Option<String>,
    /// Local JS/TS export spellings (source name, public name). A pair of
    /// identical names means the alias also has a direct named export.
    pub local_exports: Vec<(String, String)>,
}

fn entry(kind: &str, fields: &[&str]) -> String {
    let mut s = String::from(kind);
    for f in fields {
        s.push(SEP);
        s.push_str(f);
    }
    s
}

impl Facts {
    /// The pseudo import that holds the facts and the extractor version.
    pub(crate) fn into_import(self) -> Import {
        let mut names: Vec<String> = vec![entry("version", &[&EXTRACTOR_VERSION.to_string()])];
        for (class, bases) in &self.bases {
            let mut fields: Vec<&str> = vec![class.as_str()];
            fields.extend(bases.iter().map(String::as_str));
            names.push(entry("bases", &fields));
        }
        for s in &self.scopes {
            if !s.bound.is_empty() {
                let mut fields: Vec<&str> = vec![s.name.as_str()];
                fields.extend(s.bound.iter().map(String::as_str));
                names.push(entry("bound", &fields));
            }
            for (var, class) in &s.instances {
                names.push(entry("inst", &[s.name.as_str(), var.as_str(), class.as_str()]));
            }
        }
        if let Some(d) = &self.default_export {
            names.push(entry("default", &[d.as_str()]));
        }
        for (local, public) in &self.local_exports {
            names.push(entry("export", &[local, public]));
        }
        Import { module: FACT_MODULE.to_string(), names, line: 0, ..Import::default() }
    }

    /// Reads the facts back from a file's imports (empty when the file has none).
    #[cfg(test)]
    pub(crate) fn from_imports(imports: &[Import]) -> Facts {
        let mut facts = Facts::default();
        for imp in imports.iter().filter(|i| is_fact_import(i)) {
            for e in &imp.names {
                let mut parts = e.split(SEP);
                let kind = parts.next().unwrap_or("");
                let rest: Vec<&str> = parts.collect();
                match (kind, rest.as_slice()) {
                    ("bases", [class, bases @ ..]) => {
                        facts.bases.push(((*class).to_string(), bases.iter().map(|b| (*b).to_string()).collect()));
                    }
                    ("bound", [name, bound @ ..]) => {
                        facts.scope(name).bound.extend(bound.iter().map(|b| (*b).to_string()));
                    }
                    ("inst", [name, var, class]) => {
                        facts.scope(name).instances.push(((*var).to_string(), (*class).to_string()));
                    }
                    ("default", [name]) => facts.default_export = Some((*name).to_string()),
                    ("export", [local, public]) => facts.local_exports.push(((*local).into(), (*public).into())),
                    _ => {}
                }
            }
        }
        facts
    }

    /// The extractor version recorded in a file's imports, `None` for an index made before versions.
    pub(crate) fn version_of(imports: &[Import]) -> Option<u32> {
        imports.iter().filter(|i| is_fact_import(i)).flat_map(|i| i.names.iter()).find_map(|e| {
            let mut parts = e.split(SEP);
            (parts.next() == Some("version")).then(|| parts.next()).flatten().and_then(|v| v.parse().ok())
        })
    }

    #[cfg(test)]
    fn scope(&mut self, name: &str) -> &mut ScopeFacts {
        if let Some(i) = self.scopes.iter().position(|s| s.name == name) {
            return &mut self.scopes[i];
        }
        self.scopes.push(ScopeFacts { name: name.to_string(), ..ScopeFacts::default() });
        let last = self.scopes.len() - 1;
        &mut self.scopes[last]
    }
}

/// Keeps, for every scope, only the bound names that some call in the file starts with, and drops
/// scopes left empty. `callee_roots` are the first names of every callee of the file.
pub(crate) fn keep_called(facts: &mut Facts, callee_roots: &std::collections::HashSet<String>) {
    for s in &mut facts.scopes {
        s.bound.retain(|b| callee_roots.contains(b));
        s.bound.sort();
        s.bound.dedup();
        s.instances.retain(|(v, _)| callee_roots.contains(v));
    }
    facts.scopes.retain(|s| !s.bound.is_empty() || !s.instances.is_empty());
}

/// The first name of a callee as written: `a` in `a.b.c`, `a()` and `a[...]`.
pub(crate) fn callee_root(callee: &str) -> &str {
    callee.split(['.', '(', '[']).next().unwrap_or("")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn facts_survive_the_round_trip_through_an_import() {
        let facts = Facts {
            bases: vec![("Cart".into(), vec!["Base".into(), "mixins.Audit".into()])],
            scopes: vec![ScopeFacts {
                name: "run".into(),
                bound: vec!["helper".into()],
                instances: vec![("c".into(), "Cart".into())],
            }],
            default_export: Some("main".into()),
            local_exports: vec![("_enum".into(), "enum".into())],
        };
        let imp = facts.clone().into_import();
        assert!(is_fact_import(&imp));
        assert!(!imp.top_level);
        assert_eq!(Facts::version_of(std::slice::from_ref(&imp)), Some(EXTRACTOR_VERSION));
        assert_eq!(Facts::from_imports(&[imp]), facts);
    }

    #[test]
    fn a_file_without_facts_still_records_the_version() {
        let imp = Facts::default().into_import();
        assert_eq!(imp.names.len(), 1);
        assert_eq!(Facts::from_imports(std::slice::from_ref(&imp)), Facts::default());
        assert_eq!(Facts::from_imports(&[]), Facts::default());
        assert_eq!(Facts::version_of(&[]), None, "an index from before versions has none");
    }

    #[test]
    fn only_called_names_are_kept() {
        let mut facts = Facts {
            scopes: vec![
                ScopeFacts { name: "a".into(), bound: vec!["x".into(), "helper".into()], instances: vec![] },
                ScopeFacts { name: "b".into(), bound: vec!["unused".into()], instances: vec![] },
            ],
            ..Facts::default()
        };
        let roots: std::collections::HashSet<String> = ["helper".to_string()].into();
        keep_called(&mut facts, &roots);
        assert_eq!(facts.scopes.len(), 1);
        assert_eq!(facts.scopes[0].bound, ["helper"]);
    }

    #[test]
    fn callee_roots_are_the_first_names() {
        assert_eq!(callee_root("a.b.c"), "a");
        assert_eq!(callee_root("a().b"), "a");
        assert_eq!(callee_root("plain"), "plain");
    }
}
