//! Connecting the map across files: which project file an import means, and which project symbol a
//! call means. A wrong edge is worse than a missing one, so every rule that is not certain
//! leaves the field empty.
//!
//! The contract has no field for a class's bases, for the names a function binds, for the type a
//! local variable was built from or for a file's default export. The walkers record those facts from
//! the syntax tree (see `facts.rs`) inside the file index, and the resolver reads them back. It never
//! reads source files, so it sees exactly the code the index was built from.

use crate::facts::{Facts, is_fact_import};
use crate::tables::split_alias;
use fa_core::graph::{FileIndex, Graph, Import, Symbol, SymbolKind};
use fa_core::lang::Language;
use rayon::prelude::*;
use std::collections::{HashMap, HashSet};
use std::path::Path;

/// Bump whenever resolution can produce different edges for the same file
/// indexes. The full disk cache can reuse those edges on unchanged scans.
pub(crate) const RESOLVER_VERSION: u32 = 3;

/// Re-export hops followed before giving up.
const MAX_REEXPORT_DEPTH: u8 = 8;

const JS_EXTS_TS_FIRST: [&str; 8] = [".ts", ".tsx", ".mts", ".cts", ".js", ".jsx", ".mjs", ".cjs"];
const JS_EXTS_JS_FIRST: [&str; 8] = [".js", ".jsx", ".mjs", ".cjs", ".ts", ".tsx", ".mts", ".cts"];

// ----------------------------------------------------------------------------------------------
// the facts the walkers left in the index

/// What one function binds itself, ready for lookups.
#[derive(Debug, Default)]
struct ScopeInfo {
    /// Names bound in the body that some call starts with.
    bound: HashSet<String>,
    /// Variable -> class expression, for variables assigned exactly once from `Class(...)`.
    instances: HashMap<String, String>,
}

#[derive(Debug, Default)]
struct FileFacts {
    /// Class symbol name -> base classes as written.
    bases: HashMap<String, Vec<String>>,
    /// Function symbol name -> what it binds.
    scopes: HashMap<String, ScopeInfo>,
    /// The symbol (or imported name) the file exports as its default.
    default_export: Option<String>,
    /// Local and public spellings of aliased JS exports.
    local_exports: Vec<(String, String)>,
}

fn read_facts(file: &FileIndex) -> FileFacts {
    let facts = Facts::from_imports(&file.imports);
    let mut out =
        FileFacts { default_export: facts.default_export, local_exports: facts.local_exports, ..FileFacts::default() };
    // Group by source spelling, with its direct export (if any) first.
    // Repeated calls into a large module can then use a binary search.
    out.local_exports.sort_unstable_by(|(a, x), (b, y)| a.cmp(b).then_with(|| (a != x).cmp(&(b != y))));
    for (class, bases) in facts.bases {
        out.bases.insert(class, bases);
    }
    for s in facts.scopes {
        out.scopes.insert(
            s.name,
            ScopeInfo { bound: s.bound.into_iter().collect(), instances: s.instances.into_iter().collect() },
        );
    }
    out
}

/// What a name means inside a function, looking outwards through the enclosing functions.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Local {
    /// Not bound by any enclosing function: it is a module-level or imported name.
    Free,
    /// Bound by a parameter or a statement: it is not the module-level name of the same spelling.
    Shadowed,
    /// A function or class defined inside an enclosing function (index into the file's symbols).
    Nested(usize),
    /// A variable assigned once from `Class(...)`: the class as written.
    Instance(String),
}

// ----------------------------------------------------------------------------------------------
// paths

fn dir_of(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(d, _)| d)
}

fn join(base: &str, rest: &str) -> String {
    if base.is_empty() {
        rest.to_string()
    } else if rest.is_empty() {
        base.to_string()
    } else {
        format!("{base}/{rest}")
    }
}

/// Joins `spec` to `dir` and removes `.` and `..` parts. `None` when it climbs out of the project.
fn normalise(dir: &str, spec: &str) -> Option<String> {
    let mut parts: Vec<&str> = if dir.is_empty() { Vec::new() } else { dir.split('/').collect() };
    for p in spec.split('/') {
        match p {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            other => parts.push(other),
        }
    }
    Some(parts.join("/"))
}

// ----------------------------------------------------------------------------------------------
// the resolver

#[derive(Debug, Clone)]
enum Bound {
    Module(usize),
    Symbol(usize, String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Target {
    Symbol(usize, usize),
    Module(usize),
}

#[derive(Debug)]
enum JsExport {
    Local(usize),
    Forward(Bound),
    /// The public name is explicit but ambiguous or unavailable. A star
    /// export must not silently supply a different value for it.
    Unknown,
}

/// The same terminal binding can be reached through several barrels.
/// Keep its spelling too: a distinct public binding on the same symbol
/// need not refer to the same live value (e.g. `export default f`).
#[derive(Clone, Copy, PartialEq, Eq)]
struct Hit<'a> {
    target: Target,
    name: &'a str,
}

/// One re-export query. Most imports resolve in the first file, so keep
/// the first pair inline and allocate only when a second file is visited.
struct Lookup<'a> {
    root: (usize, &'a str),
    seen: HashMap<(usize, &'a str), Option<Hit<'a>>>,
    /// A deep branch may also be reached by a shorter path in a cyclic
    /// barrel. An unvisited branch could hide a conflicting definition.
    deferred: HashSet<(usize, &'a str)>,
    /// An ambiguous or missing explicit export behind a star cannot be
    /// treated as absent just because a different star has a matching name.
    uncertain: bool,
}

#[derive(Debug, Default)]
struct FileBindings {
    names: HashMap<String, Bound>,
    /// Python `import a.b.c` (no alias): the dotted name and the file it is.
    dotted: Vec<(String, usize)>,
    /// Python `from m import *` or JS `export * from ...`.
    stars: Vec<usize>,
    /// JS aliases and named re-exports, indexed once per file.
    exports: HashMap<String, JsExport>,
    /// A partial map lacks a source of Python wildcard imports or JS re-exports.
    missing_star: bool,
}

impl FileBindings {
    fn export(&mut self, public: &str, target: JsExport) {
        self.exports.entry(public.into()).and_modify(|e| *e = JsExport::Unknown).or_insert(target);
    }
}

struct Resolver<'g> {
    files: &'g [FileIndex],
    partial: bool,
    by_path: HashMap<&'g str, usize>,
    sym_by_name: Vec<HashMap<&'g str, usize>>,
    py_roots: Vec<String>,
    facts: Vec<FileFacts>,
    bindings: Vec<FileBindings>,
    /// Per file, per import: the project file it means.
    import_targets: Vec<Vec<Option<usize>>>,
}

fn is_js_file(f: &FileIndex) -> bool {
    !is_python(f)
}

fn is_python(f: &FileIndex) -> bool {
    f.language == Language::Python
}

/// The names an import binds, as (local name, original name) pairs.
fn bound_pairs(imp: &Import) -> impl Iterator<Item = (&str, &str)> {
    imp.names.iter().filter(|e| !e.starts_with("export") && e.as_str() != "*").map(|e| {
        let (orig, alias) = split_alias(e);
        (alias.unwrap_or(orig), orig)
    })
}

impl<'g> Resolver<'g> {
    fn new(graph: &'g Graph, partial: bool) -> Self {
        let files = &graph.files[..];
        let by_path: HashMap<&str, usize> = files.iter().enumerate().map(|(i, f)| (f.path.as_str(), i)).collect();
        let sym_by_name: Vec<HashMap<&str, usize>> = files
            .par_iter()
            .map(|f| {
                let mut m = HashMap::with_capacity(f.symbols.len());
                for (i, s) in f.symbols.iter().enumerate() {
                    m.entry(s.name.as_str()).or_insert(i);
                }
                m
            })
            .collect();
        let mut roots: Vec<String> = vec![String::new(), "src".to_string()];
        let mut extra: HashSet<String> = HashSet::new();
        for f in files.iter().filter(|f| is_python(f)) {
            let parts: Vec<&str> = f.path.split('/').collect();
            if parts.len() >= 3 && parts.last() == Some(&"__init__.py") {
                extra.insert(parts[0].to_string());
            }
        }
        let mut extra: Vec<String> = extra.into_iter().filter(|d| d != "src").collect();
        extra.sort();
        roots.extend(extra);
        let facts: Vec<FileFacts> = files.par_iter().map(read_facts).collect();
        let mut r = Resolver {
            files,
            partial,
            by_path,
            sym_by_name,
            py_roots: roots,
            facts,
            bindings: Vec::new(),
            import_targets: Vec::new(),
        };
        r.import_targets =
            files.par_iter().map(|f| f.imports.iter().map(|i| r.import_target(f, i)).collect()).collect();
        r.bindings = files.par_iter().enumerate().map(|(i, f)| r.bindings_of(i, f)).collect();
        r
    }

    // -- imports -------------------------------------------------------------------------------

    fn try_py_module(&self, base: &str, parts: &[&str]) -> Option<usize> {
        if parts.is_empty() {
            return self.by_path.get(join(base, "__init__.py").as_str()).copied();
        }
        let joined = join(base, &parts.join("/"));
        self.by_path
            .get(format!("{joined}.py").as_str())
            .or_else(|| self.by_path.get(format!("{joined}/__init__.py").as_str()))
            .copied()
    }

    fn py_find(&self, importer: &str, module: &str, extra: Option<&str>) -> Option<usize> {
        let dots = module.chars().take_while(|c| *c == '.').count();
        let mut parts: Vec<&str> = module[dots..].split('.').filter(|s| !s.is_empty()).collect();
        if let Some(e) = extra {
            parts.push(e);
        }
        if dots > 0 {
            let mut base = dir_of(importer);
            for _ in 1..dots {
                if base.is_empty() {
                    return None;
                }
                base = dir_of(base);
            }
            self.try_py_module(base, &parts)
        } else {
            if parts.is_empty() {
                return None;
            }
            self.py_roots.iter().find_map(|r| self.try_py_module(r, &parts))
        }
    }

    fn js_find(&self, importer: &FileIndex, spec: &str) -> Option<usize> {
        if !spec.starts_with('.') {
            return None;
        }
        let target = normalise(dir_of(&importer.path), spec)?;
        let exts = if importer.language == Language::TypeScript { &JS_EXTS_TS_FIRST } else { &JS_EXTS_JS_FIRST };
        if let Some(&i) = self.by_path.get(target.as_str()) {
            return Some(i);
        }
        for (from, tos) in
            [(".js", &[".ts", ".tsx"][..]), (".jsx", &[".tsx"]), (".mjs", &[".mts"]), (".cjs", &[".cts"])]
        {
            if let Some(stem) = target.strip_suffix(from) {
                for to in tos {
                    if let Some(&i) = self.by_path.get(format!("{stem}{to}").as_str()) {
                        return Some(i);
                    }
                }
            }
        }
        for e in exts {
            if let Some(&i) = self.by_path.get(format!("{target}{e}").as_str()) {
                return Some(i);
            }
        }
        for e in exts {
            if let Some(&i) = self.by_path.get(format!("{target}/index{e}").as_str()) {
                return Some(i);
            }
        }
        None
    }

    fn file_binds_name(&self, file: usize, name: &str) -> bool {
        self.files[file].imports.iter().any(|i| !is_fact_import(i) && bound_pairs(i).any(|(local, _)| local == name))
    }

    fn import_target(&self, f: &FileIndex, imp: &Import) -> Option<usize> {
        // The metadata entry can contain thousands of bindings. None of
        // them are imported names or candidates for module resolution.
        if is_fact_import(imp) {
            return None;
        }
        if !is_python(f) {
            return self.js_find(f, &imp.module);
        }
        let from_import = imp.names.iter().any(|n| !n.starts_with("* as "));
        let module_file = self.py_find(&f.path, &imp.module, None);
        if !from_import {
            return module_file;
        }
        // Only a single-name import can target a submodule in this view.
        let mut pairs = bound_pairs(imp);
        if let (Some((_, orig)), None) = (pairs.next(), pairs.next())
            && module_file.is_none_or(|m| {
                self.files[m].path.ends_with("__init__.py")
                    && !self.sym_by_name[m].contains_key(orig)
                    && !self.file_binds_name(m, orig)
            })
            && let Some(sub) = self.py_find(&f.path, &imp.module, Some(orig))
        {
            return Some(sub);
        }
        module_file
    }

    fn bindings_of(&self, fi: usize, f: &FileIndex) -> FileBindings {
        let mut b = FileBindings::default();
        let py = is_python(f);
        for (local, public) in &self.facts[fi].local_exports {
            if local != public {
                let target = self.sym_by_name[fi].get(local.as_str()).copied().map(JsExport::Local);
                b.export(public, target.unwrap_or(JsExport::Unknown));
            }
        }
        for (ii, imp) in f.imports.iter().enumerate() {
            if is_fact_import(imp) {
                continue;
            }
            let target = self.import_targets[fi][ii];
            // A second wildcard source may define the same name. Avoid
            // choosing the one observed source just because others are absent.
            if self.partial && target.is_none() && imp.names.iter().any(|n| n == if py { "*" } else { "export *" }) {
                b.missing_star = true;
            }
            if py {
                if imp.names.is_empty() {
                    if let Some(t) = target {
                        b.dotted.push((imp.module.clone(), t));
                    }
                    let first = imp.module.split('.').next().unwrap_or("");
                    if !first.is_empty()
                        && !imp.module.starts_with('.')
                        && let Some(pkg) = self.py_find(&f.path, first, None)
                    {
                        b.names.entry(first.to_string()).or_insert(Bound::Module(pkg));
                    }
                    continue;
                }
                let module_file = self.py_find(&f.path, &imp.module, None);
                for entry in &imp.names {
                    if entry == "*" {
                        if let Some(m) = module_file {
                            b.stars.push(m);
                        }
                        continue;
                    }
                    let (orig, alias) = split_alias(entry);
                    if orig == "*" {
                        if let (Some(t), Some(a)) = (target, alias) {
                            b.names.insert(a.to_string(), Bound::Module(t));
                        }
                        continue;
                    }
                    let local = alias.unwrap_or(orig).to_string();
                    let sub = self.py_find(&f.path, &imp.module, Some(orig));
                    let defined = module_file
                        .is_some_and(|m| self.sym_by_name[m].contains_key(orig) || self.file_binds_name(m, orig));
                    match (module_file, sub) {
                        (Some(m), _) if defined => {
                            b.names.insert(local, Bound::Symbol(m, orig.to_string()));
                        }
                        (_, Some(s)) => {
                            b.names.insert(local, Bound::Module(s));
                        }
                        (Some(m), None) => {
                            b.names.insert(local, Bound::Symbol(m, orig.to_string()));
                        }
                        (None, None) => {}
                    }
                }
            } else {
                for entry in &imp.names {
                    if let Some(export) = entry.strip_prefix("export ") {
                        if export == "*" {
                            b.stars.extend(target);
                        } else {
                            let (orig, alias) = split_alias(export);
                            let value = match target {
                                Some(t) if orig == "*" => JsExport::Forward(Bound::Module(t)),
                                Some(t) => JsExport::Forward(Bound::Symbol(t, orig.into())),
                                None => JsExport::Unknown,
                            };
                            b.export(alias.unwrap_or(orig), value);
                        }
                        continue;
                    }
                    let Some(t) = target else { continue };
                    let (orig, alias) = split_alias(entry);
                    match (orig, alias) {
                        ("*", Some(a)) => {
                            b.names.insert(a.to_string(), Bound::Module(t));
                        }
                        (o, a) if o != "*" => {
                            b.names.insert(a.unwrap_or(o).to_string(), Bound::Symbol(t, o.to_string()));
                        }
                        _ => {}
                    }
                }
            }
        }
        b
    }

    // -- exports and classes -------------------------------------------------------------------

    fn alias_only(&self, file: usize, name: &str) -> bool {
        let names = &self.facts[file].local_exports;
        let start = names.partition_point(|(local, _)| local.as_str() < name);
        names.get(start).is_some_and(|(local, public)| local == name && public != name)
    }

    /// What `name` means when taken from `file`: a symbol it defines, or one it re-exports.
    fn lookup(&self, file: usize, name: &str) -> Option<Target> {
        let mut query = Lookup { root: (file, name), seen: HashMap::new(), deferred: HashSet::new(), uncertain: false };
        let hit = self.lookup_one(file, name, 0, &mut query)?;
        (!query.uncertain && query.deferred.iter().all(|k| query.seen.contains_key(k))).then_some(hit.target)
    }

    /// [`Resolver::lookup`] with the (file, name) pairs already visited by this query, so a cycle of
    /// re-exports ends at once and a barrel reached by two paths is explored once.
    fn lookup_in<'q>(&'q self, file: usize, name: &'q str, depth: u8, query: &mut Lookup<'q>) -> Option<Hit<'q>> {
        let key = (file, name);
        if key == query.root {
            return None;
        }
        if let Some(hit) = query.seen.get(&key) {
            return *hit;
        }
        if depth > MAX_REEXPORT_DEPTH {
            query.deferred.insert(key);
            return None;
        }
        // A cycle sees no binding until this visit finishes. Later paths
        // need the true result to distinguish a diamond from a missing name.
        query.seen.insert(key, None);
        let hit = self.lookup_one(file, name, depth, query);
        query.seen.insert(key, hit);
        hit
    }

    fn lookup_one<'q>(&'q self, file: usize, name: &'q str, depth: u8, query: &mut Lookup<'q>) -> Option<Hit<'q>> {
        let local = |target| Some(Hit { target, name });
        let f = &self.files[file];
        let js = !is_python(f);
        let direct = self.sym_by_name[file]
            .get(name)
            .copied()
            .filter(|&i| !js || (f.symbols[i].exported && !self.alias_only(file, name)));
        let b = &self.bindings[file];
        if let Some(export) = b.exports.get(name) {
            if direct.is_some() {
                query.uncertain = true;
                return None;
            }
            return match export {
                JsExport::Local(i) => local(Target::Symbol(file, *i)),
                JsExport::Forward(Bound::Module(m)) => local(Target::Module(*m)),
                JsExport::Forward(Bound::Symbol(m, n)) => {
                    let hit = self.lookup_in(*m, n, depth + 1, query);
                    // This is an explicit export even if its runtime value
                    // has no indexed symbol. A sibling star cannot replace it.
                    query.uncertain |= hit.is_none();
                    hit
                }
                JsExport::Unknown => {
                    query.uncertain = true;
                    None
                }
            };
        }
        if let Some(i) = direct {
            return local(Target::Symbol(file, i));
        }
        if !js {
            return match self.bindings[file].names.get(name)? {
                Bound::Symbol(f2, n2) => self.lookup_in(*f2, n2, depth + 1, query),
                Bound::Module(m) => local(Target::Module(*m)),
            };
        }
        if name == "default" {
            // ECMAScript star exports never forward the default binding.
            let source = self.facts[file].default_export.as_deref()?;
            if let Some(&i) = self.sym_by_name[file].get(source) {
                return local(Target::Symbol(file, i));
            }
            return match b.names.get(source)? {
                Bound::Symbol(f2, n2) => self.lookup_in(*f2, n2, depth + 1, query),
                Bound::Module(m) => local(Target::Module(*m)),
            };
        }
        if b.missing_star {
            query.uncertain = true;
            return None;
        }
        let mut found = None;
        for &m in &b.stars {
            if let Some(target) = self.lookup_in(m, name, depth + 1, query)
                && found.replace(target).is_some_and(|earlier| earlier != target)
            {
                query.uncertain = true;
            }
            if query.uncertain {
                return None;
            }
        }
        found
    }

    /// `helpers.double` where `helpers` is an object literal: the member symbol, when it is exported.
    fn object_member(&self, file: usize, object: &str, rest: &[&str]) -> Option<Target> {
        if rest.is_empty() || !is_js_file(&self.files[file]) {
            return None;
        }
        let name = format!("{object}.{}", rest.join("."));
        let &i = self.sym_by_name[file].get(name.as_str())?;
        let s = &self.files[file].symbols[i];
        (s.exported && s.kind == SymbolKind::Method).then_some(Target::Symbol(file, i))
    }

    fn symbol_of(&self, t: Target) -> Option<(usize, usize)> {
        match t {
            Target::Symbol(f, i) => Some((f, i)),
            Target::Module(_) => None,
        }
    }

    fn id(&self, file: usize, sym: usize) -> String {
        format!("{}::{}", self.files[file].path, self.files[file].symbols[sym].name)
    }

    fn find_method(&self, file: usize, class: &str, method: &str, depth: u8) -> Option<(usize, usize)> {
        if depth > 8 {
            return None;
        }
        if let Some(&i) = self.sym_by_name[file].get(format!("{class}.{method}").as_str()) {
            return Some((file, i));
        }
        let bases = self.facts[file].bases.get(class)?;
        bases.iter().find_map(|b| {
            let (bf, bn) = self.resolve_class_expr(file, b)?;
            self.find_method(bf, &bn, method, depth + 1)
        })
    }

    /// The constructor of a class (own or inherited), or the class itself when it has none.
    fn construct(&self, file: usize, class_idx: usize) -> (usize, usize) {
        let class = &self.files[file].symbols[class_idx].name;
        let ctor = if is_python(&self.files[file]) { "__init__" } else { "constructor" };
        self.find_method(file, class, ctor, 0).unwrap_or((file, class_idx))
    }

    fn resolve_class_expr(&self, file: usize, expr: &str) -> Option<(usize, String)> {
        let segs: Vec<&str> = expr.split('.').collect();
        let (tf, ti) = if segs.len() == 1 {
            if let Some(&i) = self.sym_by_name[file].get(expr) {
                (file, i)
            } else {
                match self.bindings[file].names.get(expr)? {
                    Bound::Symbol(f2, n2) => self.symbol_of(self.lookup(*f2, n2)?)?,
                    Bound::Module(_) => return None,
                }
            }
        } else {
            let (module, rest) = self.module_prefix(file, &segs)?;
            let t = self.lookup(module, rest[0])?;
            self.symbol_of(t)?
        };
        let sym = &self.files[tf].symbols[ti];
        (sym.kind == SymbolKind::Class).then(|| (tf, sym.name.clone()))
    }

    /// For `a.b.f` where `a` (or `a.b`) is an imported module: the module file and what is left.
    fn module_prefix<'s>(&self, file: usize, segs: &'s [&'s str]) -> Option<(usize, &'s [&'s str])> {
        let b = &self.bindings[file];
        if is_python(&self.files[file]) {
            let mut best: Option<(usize, usize)> = None;
            for (dotted, target) in &b.dotted {
                let parts: Vec<&str> = dotted.split('.').collect();
                if parts.len() < segs.len()
                    && segs[..parts.len()] == parts[..]
                    && best.is_none_or(|(n, _)| parts.len() > n)
                {
                    best = Some((parts.len(), *target));
                }
            }
            if let Some((n, t)) = best {
                return Some((t, &segs[n..]));
            }
        }
        match b.names.get(segs[0])? {
            Bound::Module(m) => Some((*m, &segs[1..])),
            Bound::Symbol(f2, n2) => match self.lookup(*f2, n2)? {
                Target::Module(m) => Some((m, &segs[1..])),
                Target::Symbol(..) => None,
            },
        }
    }

    // -- calls ---------------------------------------------------------------------------------

    fn finish_target(&self, t: Target) -> Option<String> {
        let (f, i) = self.symbol_of(t)?;
        let (f, i) = if self.files[f].symbols[i].kind == SymbolKind::Class { self.construct(f, i) } else { (f, i) };
        Some(self.id(f, i))
    }

    /// `Class.method` / `mod.f` / `mod.Class.method` taken from a module file.
    fn in_module(&self, module: usize, rest: &[&str]) -> Option<String> {
        match rest {
            [] => None,
            [name] => self.finish_target(self.lookup(module, name)?),
            _ => {
                let t = self.lookup(module, rest[0])?;
                let (cf, ci) = self.symbol_of(t)?;
                let class = &self.files[cf].symbols[ci];
                if class.kind != SymbolKind::Class {
                    return None;
                }
                let mut class_name = class.name.clone();
                for part in &rest[1..rest.len() - 1] {
                    class_name.push('.');
                    class_name.push_str(part);
                }
                self.sym_by_name[cf]
                    .get(class_name.as_str())
                    .filter(|&&i| self.files[cf].symbols[i].kind == SymbolKind::Class)?;
                let (mf, mi) = self.find_method(cf, &class_name, rest[rest.len() - 1], 0)?;
                Some(self.id(mf, mi))
            }
        }
    }

    fn enclosing_class(&self, file: usize, caller: &str, python: bool) -> Option<String> {
        let (head, nested) = match caller.split_once(".<locals>.") {
            Some((h, _)) => (h, true),
            None => (caller, false),
        };
        if nested && !python {
            return None;
        }
        let class = head.rsplit_once('.')?.0;
        let &ci = self.sym_by_name[file].get(class)?;
        (self.files[file].symbols[ci].kind == SymbolKind::Class).then(|| class.to_string())
    }

    /// What `name` means inside the function `caller`: a nested definition, a variable of a known
    /// class, something the function binds itself (a parameter or a statement), or free. Enclosing
    /// functions count too, innermost first, so a closure sees the variables of its parent.
    fn local_binding(&self, file: usize, caller: &str, name: &str) -> Local {
        let mut scope = caller;
        loop {
            if let Some(&i) = self.sym_by_name[file].get(format!("{scope}.<locals>.{name}").as_str()) {
                return Local::Nested(i);
            }
            if let Some(&i) = self.sym_by_name[file].get(scope)
                && self.files[file].symbols[i].params.iter().any(|p| p.name == name)
            {
                return Local::Shadowed;
            }
            if let Some(info) = self.facts[file].scopes.get(scope) {
                if let Some(class) = info.instances.get(name) {
                    return Local::Instance(class.clone());
                }
                if info.bound.contains(name) {
                    return Local::Shadowed;
                }
            }
            match scope.rsplit_once(".<locals>.") {
                Some((parent, _)) => scope = parent,
                None => return Local::Free,
            }
        }
    }

    /// `method` of the class named by `class_expr` (as written in `file`), walking its bases.
    fn method_of_class_expr(&self, file: usize, class_expr: &str, method: &str) -> Option<String> {
        let (cf, cn) = self.resolve_class_expr(file, class_expr)?;
        let (mf, mi) = self.find_method(cf, &cn, method, 0)?;
        Some(self.id(mf, mi))
    }

    fn resolve_super(&self, file: usize, caller: &Symbol, method: Option<&str>) -> Option<String> {
        let python = is_python(&self.files[file]);
        let class = self.enclosing_class(file, &caller.name, python)?;
        let bases = self.facts[file].bases.get(&class)?;
        bases.iter().find_map(|b| {
            let (bf, bn) = self.resolve_class_expr(file, b)?;
            if let Some(method) = method {
                let (mf, mi) = self.find_method(bf, &bn, method, 0)?;
                Some(self.id(mf, mi))
            } else {
                let &ci = self.sym_by_name[bf].get(bn.as_str())?;
                let (mf, mi) = self.construct(bf, ci);
                Some(self.id(mf, mi))
            }
        })
    }

    fn resolve_call(&self, file: usize, caller: &Symbol, callee: &str) -> Option<String> {
        let python = is_python(&self.files[file]);
        if callee.contains('(') || callee.contains('[') || callee.contains('<') {
            let method = callee.strip_prefix("super().").or_else(|| callee.strip_prefix("super."))?;
            if method.contains(['.', '(']) {
                return None;
            }
            return self.resolve_super(file, caller, Some(method));
        }
        let segs: Vec<&str> = callee.split('.').collect();
        if segs.iter().any(|s| s.is_empty()) {
            return None;
        }
        if !python && segs[0] == "super" && segs.len() <= 2 {
            return self.resolve_super(file, caller, segs.get(1).copied());
        }
        let first = segs[0];
        // self.m / this.m / cls.m
        if segs.len() > 1 && matches!(first, "self" | "cls" | "this") {
            if segs.len() != 2 {
                return None;
            }
            let class = self.enclosing_class(file, &caller.name, python)?;
            let (mf, mi) = self.find_method(file, &class, segs[1], 0)?;
            return Some(self.id(mf, mi));
        }
        let local = self.local_binding(file, &caller.name, first);
        if segs.len() == 1 {
            return match local {
                Local::Nested(i) => self.finish_target(Target::Symbol(file, i)),
                Local::Shadowed | Local::Instance(_) => None,
                Local::Free => self.resolve_free_name(file, first, python),
            };
        }
        match local {
            Local::Free => {}
            // `x.m()` where `x = Class(...)` in this function or one around it.
            Local::Instance(class_expr) => {
                return if segs.len() == 2 { self.method_of_class_expr(file, &class_expr, segs[1]) } else { None };
            }
            // `K.m()` for a class defined inside this function.
            Local::Nested(i) if self.files[file].symbols[i].kind == SymbolKind::Class && segs.len() == 2 => {
                let (mf, mi) = self.find_method(file, &self.files[file].symbols[i].name, segs[1], 0)?;
                return Some(self.id(mf, mi));
            }
            Local::Nested(_) | Local::Shadowed => return None,
        }
        // Through an imported module (or a re-exported one).
        if let Some((module, rest)) = self.module_prefix(file, &segs) {
            return self.in_module(module, rest);
        }
        // Class.m / Outer.Inner.m for a class defined here or imported by name, or `obj.m` where `obj`
        // is an object literal of this or an imported file.
        let (target, is_member) = match self.bindings[file].names.get(first) {
            Some(Bound::Symbol(f2, n2)) => match self.lookup(*f2, n2) {
                Some(t) => (t, false),
                None if self.alias_only(*f2, n2) || self.bindings[*f2].exports.contains_key(n2) => return None,
                None => (self.object_member(*f2, n2, &segs[1..])?, true),
            },
            _ => match self.sym_by_name[file].get(first) {
                Some(&i) => (Target::Symbol(file, i), false),
                None => (self.object_member(file, first, &segs[1..])?, true),
            },
        };
        if is_member {
            return self.finish_target(target);
        }
        // An attribute of a function (`parse.cache_clear()`) is not a call of that function.
        let (cf, ci) = self.symbol_of(target)?;
        if self.files[cf].symbols[ci].kind != SymbolKind::Class {
            return None;
        }
        let base_name = self.files[cf].symbols[ci].name.clone();
        let class_name = segs[..segs.len() - 1].iter().skip(1).fold(base_name, |acc, s| format!("{acc}.{s}"));
        let class_ok = self.sym_by_name[cf]
            .get(class_name.as_str())
            .is_some_and(|&i| self.files[cf].symbols[i].kind == SymbolKind::Class);
        if !class_ok {
            return None;
        }
        let (mf, mi) = self.find_method(cf, &class_name, segs[segs.len() - 1], 0)?;
        Some(self.id(mf, mi))
    }

    /// A plain `name(...)` that no function around binds: a symbol of this file, an imported name, or
    /// the one name a `from m import *` brings.
    fn resolve_free_name(&self, file: usize, name: &str, python: bool) -> Option<String> {
        if let Some(&i) = self.sym_by_name[file].get(name) {
            return self.finish_target(Target::Symbol(file, i));
        }
        match self.bindings[file].names.get(name) {
            Some(Bound::Symbol(f2, n2)) => self.finish_target(self.lookup(*f2, n2)?),
            Some(Bound::Module(m)) if !python => self.finish_target(self.lookup(*m, "default")?),
            Some(Bound::Module(_)) => None,
            None if !python || self.bindings[file].missing_star => None,
            None => {
                let found: Vec<Target> =
                    self.bindings[file].stars.iter().filter_map(|s| self.lookup(*s, name)).collect();
                if found.len() == 1 { self.finish_target(found[0]) } else { None }
            }
        }
    }
}

/// Connects the map across files: fills [`Import::resolved`] with the project file an import
/// means, and `CallSite::resolved` with the project symbol a call means.
///
/// Python: absolute imports against the root, `src/` and any top-level folder that holds packages;
/// relative imports; packages through `__init__.py`; `from pkg import submodule`. JavaScript and
/// TypeScript: relative specifiers with extension and `index` lookup (a `.js` specifier may mean a
/// `.ts` file), named, default and namespace imports, re-exports (`export { a } from`, `export *`)
/// and CommonJS `require`. Bare specifiers are libraries and stay unresolved.
///
/// Calls resolve for plain names (same file, nested helper, or imported), `mod.f`, `self.m` /
/// `this.m` / `cls.m` (walking base classes defined in the project), `super().m`, `Class.m`,
/// `Class(...)` (to `__init__` / `constructor` when defined, else the class) and `obj.m` where `obj`
/// was assigned once from `Class(...)` in the same function or one around it. A name that a function
/// binds itself (a parameter, an assignment, a loop, `with` or `catch` target, a destructuring) is never
/// taken for the imported or module-level name of the same spelling. Anything unsure stays `None`; every
/// field is rewritten, so values from an older map never survive.
///
/// Reads nothing but the graph: the base classes, local bindings, instance types and default exports it
/// needs were recorded by [`crate::index_file`] (see `facts.rs`). A graph from an older version of
/// fa-graph has none of them, so it resolves fewer calls, never wrong ones. `root` is part of the
/// interface and is not read.
pub fn resolve(graph: &mut Graph, _root: &Path) {
    link(graph, false);
}

pub(crate) fn link(graph: &mut Graph, partial: bool) {
    let (import_results, call_results) = {
        let r = Resolver::new(graph, partial);
        let imports: Vec<Vec<Option<String>>> = r
            .import_targets
            .iter()
            .map(|targets| targets.iter().map(|t| t.map(|i| r.files[i].path.clone())).collect())
            .collect();
        let calls: Vec<Vec<Vec<Option<String>>>> = r
            .files
            .par_iter()
            .enumerate()
            .map(|(fi, f)| {
                f.symbols.iter().map(|s| s.calls.iter().map(|c| r.resolve_call(fi, s, &c.callee)).collect()).collect()
            })
            .collect();
        (imports, calls)
    };
    for ((file, imports), calls) in graph.files.iter_mut().zip(import_results).zip(call_results) {
        for (imp, target) in file.imports.iter_mut().zip(imports) {
            imp.resolved = target;
        }
        for (sym, targets) in file.symbols.iter_mut().zip(calls) {
            for (call, target) in sym.calls.iter_mut().zip(targets) {
                call.resolved = target;
            }
        }
    }
}
