//! Connecting the map across files: which project file an import means, and which project symbol a
//! call means. A wrong edge is worse than a missing one, so every rule that is not certain
//! leaves the field empty.
//!
//! The contract has no field for a class's bases, for the names a function binds, for the type a
//! local variable was built from or for a file's default export. The walkers record those facts from
//! the syntax tree (see `facts.rs`) inside the file index, and the resolver reads them back. It never
//! reads source files, so it sees exactly the code the index was built from.

use crate::facts::is_fact_import;
use crate::tables::split_alias;
use fa_core::graph::{FileIndex, Graph, Import, Symbol, SymbolKind};
use fa_core::lang::Language;
use rayon::prelude::*;
use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

/// Bump whenever resolution can produce different edges for the same file
/// indexes. The full disk cache can reuse those edges on unchanged scans.
pub(crate) const RESOLVER_VERSION: u32 = 3;

/// Re-export hops followed before giving up.
const MAX_REEXPORT_DEPTH: u8 = 8;
/// Separator embedded in `Facts` pseudo-import entries (`crate::facts::SEP`).
const FACT_SEP: char = '\u{1f}';

const JS_EXTS_TS_FIRST: [&str; 8] = [".ts", ".tsx", ".mts", ".cts", ".js", ".jsx", ".mjs", ".cjs"];
const JS_EXTS_JS_FIRST: [&str; 8] = [".js", ".jsx", ".mjs", ".cjs", ".ts", ".tsx", ".mts", ".cts"];

// ----------------------------------------------------------------------------------------------
// the facts the walkers left in the index

/// Small-key string set: linear scan without SipHash for `<= 16` entries (typical function scope),
/// promoting to `HashSet` above 16 so huge functions stay O(1).
#[derive(Debug)]
enum SmallStrSet<'g> {
    Linear(Vec<&'g str>),
    Hash(HashSet<&'g str>),
}

impl Default for SmallStrSet<'_> {
    fn default() -> Self {
        SmallStrSet::Linear(Vec::new())
    }
}

impl<'g> SmallStrSet<'g> {
    fn insert(&mut self, value: &'g str) {
        match self {
            SmallStrSet::Linear(v) => {
                if v.contains(&value) {
                    return;
                }
                if v.len() < 16 {
                    v.push(value);
                } else {
                    let mut set = HashSet::with_capacity(v.len() * 2);
                    set.extend(v.drain(..));
                    set.insert(value);
                    *self = SmallStrSet::Hash(set);
                }
            }
            SmallStrSet::Hash(set) => {
                set.insert(value);
            }
        }
    }

    #[inline]
    fn contains(&self, value: &str) -> bool {
        match self {
            SmallStrSet::Linear(v) => v.contains(&value),
            SmallStrSet::Hash(set) => set.contains(value),
        }
    }
}

/// Small-key string map: linear scan without SipHash for `<= 16` entries (typical function scope),
/// promoting to `HashMap` above 16 so huge functions stay O(1).
#[derive(Debug)]
enum SmallStrMap<'g, V: Copy> {
    Linear(Vec<(&'g str, V)>),
    Hash(HashMap<&'g str, V>),
}

impl<V: Copy> Default for SmallStrMap<'_, V> {
    fn default() -> Self {
        SmallStrMap::Linear(Vec::new())
    }
}

impl<'g, V: Copy> SmallStrMap<'g, V> {
    fn insert(&mut self, key: &'g str, value: V) {
        match self {
            SmallStrMap::Linear(v) => {
                if v.iter().any(|&(k, _)| k == key) {
                    return;
                }
                if v.len() < 16 {
                    v.push((key, value));
                } else {
                    let mut map = HashMap::with_capacity(v.len() * 2);
                    map.extend(v.drain(..));
                    map.insert(key, value);
                    *self = SmallStrMap::Hash(map);
                }
            }
            SmallStrMap::Hash(map) => {
                map.entry(key).or_insert(value);
            }
        }
    }

    #[inline]
    fn get(&self, key: &str) -> Option<V> {
        match self {
            SmallStrMap::Linear(v) => v.iter().find(|&&(k, _)| k == key).map(|&(_, val)| val),
            SmallStrMap::Hash(map) => map.get(key).copied(),
        }
    }
}

/// What one function binds itself, ready for zero-allocation lookups.
#[derive(Debug, Default)]
struct ScopeInfo<'g> {
    /// Names bound in the body that some call starts with.
    bound: SmallStrSet<'g>,
    /// Variable -> class expression, for variables assigned exactly once from `Class(...)`.
    instances: SmallStrMap<'g, &'g str>,
}

#[derive(Debug, Default)]
struct FileFacts<'g> {
    /// Class symbol name -> base classes as written.
    bases: HashMap<&'g str, Vec<&'g str>>,
    /// Function symbol name -> what it binds.
    scopes: HashMap<&'g str, ScopeInfo<'g>>,
    /// The symbol (or imported name) the file exports as its default.
    default_export: Option<&'g str>,
    /// Local and public spellings of aliased JS exports.
    local_exports: Vec<(&'g str, &'g str)>,
}

fn read_facts(file: &FileIndex) -> FileFacts<'_> {
    let mut out = FileFacts::default();
    for imp in file.imports.iter().filter(|i| is_fact_import(i)) {
        for entry in &imp.names {
            let mut parts = entry.split(FACT_SEP);
            let kind = parts.next().unwrap_or("");
            match kind {
                "bases" => {
                    if let Some(class) = parts.next() {
                        let bases: Vec<&str> = parts.collect();
                        if !bases.is_empty() {
                            out.bases.insert(class, bases);
                        }
                    }
                }
                "bound" => {
                    if let Some(name) = parts.next() {
                        let info = out.scopes.entry(name).or_default();
                        for b in parts {
                            info.bound.insert(b);
                        }
                    }
                }
                "inst" => {
                    if let (Some(name), Some(var), Some(class)) = (parts.next(), parts.next(), parts.next()) {
                        out.scopes.entry(name).or_default().instances.insert(var, class);
                    }
                }
                "default" => {
                    if let Some(name) = parts.next() {
                        out.default_export = Some(name);
                    }
                }
                "export" => {
                    if let (Some(local), Some(public)) = (parts.next(), parts.next()) {
                        out.local_exports.push((local, public));
                    }
                }
                _ => {}
            }
        }
    }
    // Group by source spelling, with its direct export (if any) first.
    // Repeated calls into a large module can then use a binary search.
    out.local_exports.sort_unstable_by(|(a, x), (b, y)| a.cmp(b).then_with(|| (a != x).cmp(&(b != y))));
    out
}

/// What a name means inside a function, looking outwards through the enclosing functions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Local<'g> {
    /// Not bound by any enclosing function: it is a module-level or imported name.
    Free,
    /// Bound by a parameter or a statement: it is not the module-level name of the same spelling.
    Shadowed,
    /// A function or class defined inside an enclosing function (index into the file's symbols).
    Nested(usize),
    /// A variable assigned once from `Class(...)`: the class as written.
    Instance(&'g str),
}

// ----------------------------------------------------------------------------------------------
// paths and stack-backed small collections

fn dir_of(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(d, _)| d)
}

/// Normalises `dir` + `spec` (removing `.` and `..` parts) directly into `out` with zero heap
/// allocations when the path has `<= 32` segments. Returns `None` if it climbs above project root.
fn normalise_into<'a>(dir: &'a str, spec: &'a str, parts: &mut Vec<&'a str>, out: &mut String) -> Option<()> {
    parts.clear();
    if !dir.is_empty() {
        parts.extend(dir.split('/'));
    }
    for p in spec.split('/') {
        match p {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            other => parts.push(other),
        }
    }
    out.clear();
    for (i, p) in parts.iter().enumerate() {
        if i > 0 {
            out.push('/');
        }
        out.push_str(p);
    }
    Some(())
}

/// Stack-backed dot-split for callees and class expressions (`<= 8` segments stay off the heap).
enum Segs<'a> {
    Stack([&'a str; 8], usize),
    Heap(Vec<&'a str>),
}

impl<'a> Segs<'a> {
    #[inline]
    fn split(s: &'a str) -> Self {
        let mut arr = [""; 8];
        let mut len = 0usize;
        let mut iter = s.split('.');
        for part in iter.by_ref() {
            if len < 8 {
                arr[len] = part;
                len += 1;
            } else {
                let mut v = Vec::with_capacity(16);
                v.extend_from_slice(&arr);
                v.push(part);
                v.extend(iter);
                return Segs::Heap(v);
            }
        }
        Segs::Stack(arr, len)
    }

    #[inline]
    fn as_slice(&self) -> &[&'a str] {
        match self {
            Segs::Stack(arr, len) => &arr[..*len],
            Segs::Heap(v) => v,
        }
    }
}

// ----------------------------------------------------------------------------------------------
// the resolver

#[derive(Debug, Clone, Copy)]
enum Bound<'g> {
    Module(usize),
    Symbol(usize, &'g str),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Target {
    Symbol(usize, usize),
    Module(usize),
}

#[derive(Debug)]
enum JsExport<'g> {
    Local(usize),
    Forward(Bound<'g>),
    /// The public name is explicit but ambiguous or unavailable. A star
    /// export must not silently supply a different value for it.
    Unknown,
}

/// The same terminal binding can be reached through several barrels.
/// Keep its spelling too: a distinct public binding on the same symbol
/// need not refer to the same live value (e.g. `export default f`).
#[derive(Clone, Copy, PartialEq, Eq)]
struct Hit<'g> {
    target: Target,
    name: &'g str,
}

#[derive(Clone, Copy)]
struct SeenEntry<'g> {
    hit: Option<Hit<'g>>,
    done: bool,
}

/// One re-export query. Most imports resolve in the first file, so keep
/// the first pair inline and allocate only when a second file is visited.
struct Lookup<'g> {
    root: (usize, &'g str),
    seen: HashMap<(usize, &'g str), SeenEntry<'g>>,
    /// A deep branch may also be reached by a shorter path in a cyclic
    /// barrel. An unvisited branch could hide a conflicting definition.
    deferred: HashSet<(usize, &'g str)>,
    /// An ambiguous or missing explicit export behind a star cannot be
    /// treated as absent just because a different star has a matching name.
    uncertain: bool,
    /// Counters used to detect whether a sub-traversal stayed pure (cycle-free,
    /// root-independent, depth-complete, and uncertainty-free) for inter-node memoisation.
    hit_root: bool,
    hit_cycle: bool,
    uncertain_count: u32,
    deferred_count: u32,
}

/// Cycle-free, root-independent intermediate lookup result safe to reuse from any root whenever
/// `depth + height <= MAX_REEXPORT_DEPTH`.
#[derive(Clone, Copy)]
struct InterMemo<'g> {
    hit: Option<Hit<'g>>,
    height: u8,
}

/// Lazily built read-only index of a pure JS/TS acyclic `export *` DAG barrel, shared lock-free
/// across worker threads via `OnceLock`.
enum StarIndex<'g> {
    /// Every reachable star node is JS/TS, acyclic, within `MAX_REEXPORT_DEPTH` (`max_depth`), and
    /// has neither `missing_star` nor explicit `exports`.
    /// `map`: `Some(target)` = unique definition, `None` = ambiguous (2+ distinct definitions),
    /// absent = not exported by any star target.
    Ready { map: HashMap<&'g str, Option<Target>>, max_depth: u8 },
    /// Cyclic, deep, partial, Python, or mixed with explicit re-exports: use exact DFS.
    Fallback,
}

/// Per-rayon-worker memo tables and reusable scratch buffers (zero locking across threads).
struct WorkerCache<'g> {
    /// Top-level `lookup(file, name)` cache: unconditionally exact for every `(file, name)`.
    top: HashMap<usize, HashMap<String, Option<Target>>>,
    /// Intermediate positive pure barrel/re-export results keyed by `(file, name)` without allocation.
    inter: HashMap<(usize, &'g str), InterMemo<'g>>,
    /// Reusable DFS state for non-indexed lookups (cleared per query, zero allocs after warmup).
    seen: HashMap<(usize, &'g str), SeenEntry<'g>>,
    deferred: HashSet<(usize, &'g str)>,
    /// Counts star-barrel misses per file in this worker to trigger one-time `StarIndex` init.
    star_queries: HashMap<usize, u16>,
    buf: String,
    path_parts: Vec<&'g str>,
}

impl Default for WorkerCache<'_> {
    fn default() -> Self {
        Self {
            top: HashMap::new(),
            inter: HashMap::new(),
            seen: HashMap::new(),
            deferred: HashSet::new(),
            star_queries: HashMap::new(),
            buf: String::with_capacity(64),
            path_parts: Vec::with_capacity(16),
        }
    }
}

#[derive(Clone, Copy)]
struct ImportResolved {
    target: Option<usize>,
    /// For Python `from ... import ...`, caches `py_find(path, module, None)` so `bindings_of`
    /// does not repeat module path resolution.
    py_module: Option<usize>,
}

#[derive(Debug, Default)]
struct FileBindings<'g> {
    names: HashMap<&'g str, Bound<'g>>,
    /// Python `import a.b.c` (no alias): the dotted name and the file it is.
    dotted: Vec<(&'g str, usize)>,
    /// Python `from m import *` or JS `export * from ...`.
    stars: Vec<usize>,
    /// JS aliases and named re-exports, indexed once per file.
    exports: HashMap<&'g str, JsExport<'g>>,
    /// A partial map lacks a source of Python wildcard imports or JS re-exports.
    missing_star: bool,
}

impl<'g> FileBindings<'g> {
    fn export(&mut self, public: &'g str, target: JsExport<'g>) {
        self.exports.entry(public).and_modify(|e| *e = JsExport::Unknown).or_insert(target);
    }
}

struct Resolver<'g> {
    files: &'g [FileIndex],
    partial: bool,
    by_path: HashMap<&'g str, usize>,
    sym_by_name: Vec<HashMap<&'g str, usize>>,
    /// Pre-indexed `(enclosing_scope, local_name) -> symbol_idx` for `.<locals>.` symbols.
    nested_locals: Vec<HashMap<(&'g str, &'g str), usize>>,
    py_roots: Vec<&'g str>,
    facts: Vec<FileFacts<'g>>,
    bindings: Vec<FileBindings<'g>>,
    /// Per file, per import: the resolved project file and cached Python module file.
    import_targets: Vec<Vec<ImportResolved>>,
    /// Lazily populated pure-star barrel indices (`OnceLock` shared lock-free across workers).
    star_indices: Vec<OnceLock<StarIndex<'g>>>,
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
        type SymbolMaps<'g> = (Vec<HashMap<&'g str, usize>>, Vec<HashMap<(&'g str, &'g str), usize>>);
        let (sym_by_name, nested_locals): SymbolMaps<'g> = files
            .par_iter()
            .map(|f| {
                let mut m = HashMap::with_capacity(f.symbols.len());
                let mut nested: HashMap<(&str, &str), usize> = HashMap::new();
                for (i, s) in f.symbols.iter().enumerate() {
                    let name = s.name.as_str();
                    if let Some((scope, local)) = name.rsplit_once(".<locals>.") {
                        nested.entry((scope, local)).or_insert(i);
                    }
                    m.entry(name).or_insert(i);
                }
                (m, nested)
            })
            .unzip();
        let mut roots: Vec<&str> = vec!["", "src"];
        let mut extra: HashSet<&str> = HashSet::new();
        for f in files.iter().filter(|f| is_python(f)) {
            if let Some((first, rest)) = f.path.split_once('/')
                && rest.contains('/')
                && f.path.ends_with("/__init__.py")
            {
                extra.insert(first);
            }
        }
        let mut extra: Vec<&str> = extra.into_iter().filter(|&d| d != "src").collect();
        extra.sort_unstable();
        roots.extend(extra);
        let facts: Vec<FileFacts<'g>> = files.par_iter().map(read_facts).collect();
        let star_indices: Vec<OnceLock<StarIndex<'g>>> = (0..files.len()).map(|_| OnceLock::new()).collect();
        let mut r = Resolver {
            files,
            partial,
            by_path,
            sym_by_name,
            nested_locals,
            py_roots: roots,
            facts,
            bindings: Vec::new(),
            import_targets: Vec::new(),
            star_indices,
        };
        r.import_targets =
            files.par_iter().map_init(WorkerCache::default, |cache, f| r.file_import_targets(f, cache)).collect();
        r.bindings = files
            .par_iter()
            .enumerate()
            .map_init(WorkerCache::default, |cache, (i, f)| r.bindings_of(i, f, cache))
            .collect();
        r
    }

    // -- imports -------------------------------------------------------------------------------

    fn try_py_module(&self, base: &str, parts: &[&str], buf: &mut String) -> Option<usize> {
        buf.clear();
        if parts.is_empty() {
            if !base.is_empty() {
                buf.push_str(base);
                buf.push('/');
            }
            buf.push_str("__init__.py");
            return self.by_path.get(buf.as_str()).copied();
        }
        if !base.is_empty() {
            buf.push_str(base);
            buf.push('/');
        }
        for (i, p) in parts.iter().enumerate() {
            if i > 0 {
                buf.push('/');
            }
            buf.push_str(p);
        }
        let stem_len = buf.len();
        buf.push_str(".py");
        if let Some(&i) = self.by_path.get(buf.as_str()) {
            return Some(i);
        }
        buf.truncate(stem_len);
        buf.push_str("/__init__.py");
        self.by_path.get(buf.as_str()).copied()
    }

    fn py_find<'a>(
        &self,
        importer: &str,
        module: &'a str,
        extra: Option<&'a str>,
        parts: &mut Vec<&'a str>,
        buf: &mut String,
    ) -> Option<usize> {
        let dots = module.bytes().take_while(|&b| b == b'.').count();
        parts.clear();
        parts.extend(module[dots..].split('.').filter(|s| !s.is_empty()));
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
            self.try_py_module(base, parts, buf)
        } else {
            if parts.is_empty() {
                return None;
            }
            self.py_roots.iter().find_map(|&r| self.try_py_module(r, parts, buf))
        }
    }

    fn js_find(
        &self,
        importer: &'g FileIndex,
        spec: &'g str,
        parts: &mut Vec<&'g str>,
        buf: &mut String,
    ) -> Option<usize> {
        if !spec.starts_with('.') {
            return None;
        }
        normalise_into(dir_of(&importer.path), spec, parts, buf)?;
        let exts = if importer.language == Language::TypeScript { &JS_EXTS_TS_FIRST } else { &JS_EXTS_JS_FIRST };
        if let Some(&i) = self.by_path.get(buf.as_str()) {
            return Some(i);
        }
        for (from, tos) in
            [(".js", &[".ts", ".tsx"][..]), (".jsx", &[".tsx"]), (".mjs", &[".mts"]), (".cjs", &[".cts"])]
        {
            if buf.ends_with(from) {
                let orig_len = buf.len();
                buf.truncate(orig_len - from.len());
                let stem_len = buf.len();
                for to in tos {
                    buf.push_str(to);
                    if let Some(&i) = self.by_path.get(buf.as_str()) {
                        return Some(i);
                    }
                    buf.truncate(stem_len);
                }
                buf.push_str(from);
                break;
            }
        }
        let target_len = buf.len();
        for e in exts {
            buf.push_str(e);
            if let Some(&i) = self.by_path.get(buf.as_str()) {
                return Some(i);
            }
            buf.truncate(target_len);
        }
        buf.push_str("/index");
        let idx_len = buf.len();
        for e in exts {
            buf.push_str(e);
            if let Some(&i) = self.by_path.get(buf.as_str()) {
                return Some(i);
            }
            buf.truncate(idx_len);
        }
        None
    }

    fn file_binds_name(&self, file: usize, name: &str) -> bool {
        self.files[file].imports.iter().any(|i| !is_fact_import(i) && bound_pairs(i).any(|(local, _)| local == name))
    }

    fn file_import_targets(&self, f: &'g FileIndex, cache: &mut WorkerCache<'g>) -> Vec<ImportResolved> {
        f.imports
            .iter()
            .map(|imp| {
                // The metadata entry can contain thousands of bindings. None of
                // them are imported names or candidates for module resolution.
                if is_fact_import(imp) {
                    return ImportResolved { target: None, py_module: None };
                }
                if !is_python(f) {
                    let target = self.js_find(f, &imp.module, &mut cache.path_parts, &mut cache.buf);
                    return ImportResolved { target, py_module: None };
                }
                let from_import = imp.names.iter().any(|n| !n.starts_with("* as "));
                let module_file = self.py_find(&f.path, &imp.module, None, &mut cache.path_parts, &mut cache.buf);
                if !from_import {
                    return ImportResolved { target: module_file, py_module: module_file };
                }
                // Only a single-name import can target a submodule in this view.
                let mut pairs = bound_pairs(imp);
                if let (Some((_, orig)), None) = (pairs.next(), pairs.next())
                    && module_file.is_none_or(|m| {
                        self.files[m].path.ends_with("__init__.py")
                            && !self.sym_by_name[m].contains_key(orig)
                            && !self.file_binds_name(m, orig)
                    })
                    && let Some(sub) =
                        self.py_find(&f.path, &imp.module, Some(orig), &mut cache.path_parts, &mut cache.buf)
                {
                    return ImportResolved { target: Some(sub), py_module: module_file };
                }
                ImportResolved { target: module_file, py_module: module_file }
            })
            .collect()
    }

    fn bindings_of(&self, fi: usize, f: &'g FileIndex, cache: &mut WorkerCache<'g>) -> FileBindings<'g> {
        let mut b = FileBindings::default();
        let py = is_python(f);
        for &(local, public) in &self.facts[fi].local_exports {
            if local != public {
                let target = self.sym_by_name[fi].get(local).copied().map(JsExport::Local);
                b.export(public, target.unwrap_or(JsExport::Unknown));
            }
        }
        for (ii, imp) in f.imports.iter().enumerate() {
            if is_fact_import(imp) {
                continue;
            }
            let ImportResolved { target, py_module } = self.import_targets[fi][ii];
            // A second wildcard source may define the same name. Avoid
            // choosing the one observed source just because others are absent.
            if self.partial && target.is_none() && imp.names.iter().any(|n| n == if py { "*" } else { "export *" }) {
                b.missing_star = true;
            }
            if py {
                if imp.names.is_empty() {
                    if let Some(t) = target {
                        b.dotted.push((imp.module.as_str(), t));
                    }
                    let first = imp.module.split('.').next().unwrap_or("");
                    if !first.is_empty()
                        && !imp.module.starts_with('.')
                        && let Some(pkg) = self.py_find(&f.path, first, None, &mut cache.path_parts, &mut cache.buf)
                    {
                        b.names.entry(first).or_insert(Bound::Module(pkg));
                    }
                    continue;
                }
                let module_file = py_module
                    .or_else(|| self.py_find(&f.path, &imp.module, None, &mut cache.path_parts, &mut cache.buf));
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
                            b.names.insert(a, Bound::Module(t));
                        }
                        continue;
                    }
                    let local = alias.unwrap_or(orig);
                    if let Some(m) = module_file
                        && (self.sym_by_name[m].contains_key(orig) || self.file_binds_name(m, orig))
                    {
                        b.names.insert(local, Bound::Symbol(m, orig));
                        continue;
                    }
                    if let Some(s) =
                        self.py_find(&f.path, &imp.module, Some(orig), &mut cache.path_parts, &mut cache.buf)
                    {
                        b.names.insert(local, Bound::Module(s));
                    } else if let Some(m) = module_file {
                        b.names.insert(local, Bound::Symbol(m, orig));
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
                                Some(t) => JsExport::Forward(Bound::Symbol(t, orig)),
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
                            b.names.insert(a, Bound::Module(t));
                        }
                        (o, a) if o != "*" => {
                            b.names.insert(a.unwrap_or(o), Bound::Symbol(t, o));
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
        let start = names.partition_point(|&(local, _)| local < name);
        names.get(start).is_some_and(|&(local, public)| local == name && public != name)
    }

    /// Builds an exact inverted symbol index for a pure JS/TS acyclic `export *` DAG rooted at
    /// `file` when every reachable star node is JS/TS, non-partial, has no explicit `exports`, and
    /// every path from `file` fits within `MAX_REEXPORT_DEPTH`. Any cycle, depth overflow, or
    /// complex node returns [`StarIndex::Fallback`] so exact DFS handles it without approximation.
    fn build_star_index(&self, file: usize) -> StarIndex<'g> {
        let b = &self.bindings[file];
        if is_python(&self.files[file]) || b.missing_star || b.stars.is_empty() {
            return StarIndex::Fallback;
        }
        let mut colors: HashMap<usize, u8> = HashMap::new();
        let mut heights: HashMap<usize, u8> = HashMap::new();
        colors.insert(file, 1);

        fn visit_dag<'g>(
            resolver: &Resolver<'g>,
            root: usize,
            node: usize,
            depth: u8,
            colors: &mut HashMap<usize, u8>,
            heights: &mut HashMap<usize, u8>,
        ) -> Option<u8> {
            if depth > MAX_REEXPORT_DEPTH {
                return None;
            }
            let nb = &resolver.bindings[node];
            if node != root && (is_python(&resolver.files[node]) || nb.missing_star || !nb.exports.is_empty()) {
                return None;
            }
            let mut max_h = 0u8;
            for &child in &nb.stars {
                if child == root {
                    return None;
                }
                let child_depth = depth.saturating_add(1);
                match colors.get(&child).copied() {
                    Some(1) => return None,
                    Some(2) => {
                        let ch = heights.get(&child).copied().unwrap_or(0);
                        if child_depth.saturating_add(ch) > MAX_REEXPORT_DEPTH {
                            return None;
                        }
                        max_h = max_h.max(ch.saturating_add(1));
                    }
                    _ => {
                        colors.insert(child, 1);
                        let ch = visit_dag(resolver, root, child, child_depth, colors, heights)?;
                        colors.insert(child, 2);
                        heights.insert(child, ch);
                        max_h = max_h.max(ch.saturating_add(1));
                    }
                }
            }
            Some(max_h)
        }

        let Some(max_depth) = visit_dag(self, file, file, 0, &mut colors, &mut heights) else {
            return StarIndex::Fallback;
        };
        colors.remove(&file);
        let total_syms: usize = colors.keys().map(|&v| self.sym_by_name[v].len()).sum();
        let mut map: HashMap<&'g str, Option<Target>> = HashMap::with_capacity(total_syms);
        for &v in colors.keys() {
            for (&sym_name, &sym_idx) in &self.sym_by_name[v] {
                let s = &self.files[v].symbols[sym_idx];
                if s.exported && !self.alias_only(v, sym_name) {
                    map.entry(sym_name).and_modify(|slot| *slot = None).or_insert(Some(Target::Symbol(v, sym_idx)));
                }
            }
        }
        StarIndex::Ready { map, max_depth }
    }

    #[inline]
    fn direct_export(&self, file: usize, name: &str) -> Option<usize> {
        let &i = self.sym_by_name[file].get(name)?;
        let js = !is_python(&self.files[file]);
        if !js || (self.files[file].symbols[i].exported && !self.alias_only(file, name)) { Some(i) } else { None }
    }

    #[inline]
    fn star_index_for(&self, file: usize, cache: &mut WorkerCache<'g>) -> Option<&StarIndex<'g>> {
        if let Some(idx) = self.star_indices[file].get() {
            return Some(idx);
        }
        let count = cache.star_queries.entry(file).or_insert(0);
        *count = count.saturating_add(1);
        if *count >= 2 { Some(self.star_indices[file].get_or_init(|| self.build_star_index(file))) } else { None }
    }

    /// What `name` means when taken from `file`: a symbol it defines, or one it re-exports.
    fn lookup(&self, file: usize, name: &'g str, cache: &mut WorkerCache<'g>) -> Option<Target> {
        let b = &self.bindings[file];
        // Fast path for direct definitions with no export override: 1 hash lookup, zero allocation,
        // no cache pollution.
        if b.exports.is_empty()
            && let Some(i) = self.direct_export(file, name)
        {
            return Some(Target::Symbol(file, i));
        }
        if let Some(&cached) = cache.top.get(&file).and_then(|m| m.get(name)) {
            return cached;
        }
        cache.seen.clear();
        cache.deferred.clear();
        let mut query = Lookup {
            root: (file, name),
            seen: std::mem::take(&mut cache.seen),
            deferred: std::mem::take(&mut cache.deferred),
            uncertain: false,
            hit_root: false,
            hit_cycle: false,
            uncertain_count: 0,
            deferred_count: 0,
        };
        let (hit, _) = self.lookup_one(file, name, 0, &mut query, cache);
        let result = hit
            .filter(|_| !query.uncertain && query.deferred.iter().all(|k| query.seen.contains_key(k)))
            .map(|h| h.target);
        cache.seen = query.seen;
        cache.deferred = query.deferred;
        cache.top.entry(file).or_default().insert(name.to_owned(), result);
        result
    }

    /// [`Resolver::lookup`] with the `(file, name)` pairs already visited by this query, so a cycle of
    /// re-exports ends at once and a barrel reached by two paths is explored once.
    /// Returns `(hit, max_rel_depth)` where `max_rel_depth` is the deepest hop below `(file, name)`.
    fn lookup_in(
        &self,
        file: usize,
        name: &'g str,
        depth: u8,
        query: &mut Lookup<'g>,
        cache: &mut WorkerCache<'g>,
    ) -> (Option<Hit<'g>>, u8) {
        let key = (file, name);
        if key == query.root {
            query.hit_root = true;
            return (None, 0);
        }
        if let Some(&entry) = query.seen.get(&key) {
            if entry.done {
                return (entry.hit, 0);
            }
            query.hit_cycle = true;
            return (None, 0);
        }
        if let Some(&memo) = cache.inter.get(&key)
            && depth.saturating_add(memo.height) <= MAX_REEXPORT_DEPTH
        {
            return (memo.hit, memo.height);
        }
        if depth > MAX_REEXPORT_DEPTH {
            query.deferred.insert(key);
            query.deferred_count = query.deferred_count.saturating_add(1);
            return (None, 0);
        }
        // Fast path for leaf JS/TS files (no explicit exports and no star re-exports): avoids
        // populating `query.seen` for the 90%+ of star-barrel probes that land on leaf modules.
        let b = &self.bindings[file];
        if !is_python(&self.files[file]) && b.stars.is_empty() && b.exports.is_empty() {
            if let Some(&i) = self.sym_by_name[file].get(name)
                && self.files[file].symbols[i].exported
                && !self.alias_only(file, name)
            {
                return (Some(Hit { target: Target::Symbol(file, i), name }), 0);
            }
            return (None, 0);
        }
        // Fast path for already-indexed pure star barrels when remaining depth suffices.
        if name != "default"
            && !b.missing_star
            && !b.exports.contains_key(name)
            && self.direct_export(file, name).is_none()
            && let Some(StarIndex::Ready { map, max_depth }) = self.star_indices[file].get()
            && depth.saturating_add(*max_depth) <= MAX_REEXPORT_DEPTH
        {
            return match map.get(name) {
                Some(Some(target)) => (Some(Hit { target: *target, name }), *max_depth),
                Some(None) => {
                    query.uncertain = true;
                    query.uncertain_count = query.uncertain_count.saturating_add(1);
                    (None, *max_depth)
                }
                None => (None, *max_depth),
            };
        }
        // A cycle sees no binding until this visit finishes. Later paths
        // need the true result to distinguish a diamond from a missing name.
        let u0 = query.uncertain_count;
        let d0 = query.deferred_count;
        let cyc0 = query.hit_cycle;
        let root0 = query.hit_root;
        query.seen.insert(key, SeenEntry { hit: None, done: false });
        let (hit, max_child_depth) = self.lookup_one(file, name, depth, query, cache);
        let rel_height = max_child_depth.saturating_add(1);
        let impure = (query.hit_cycle && !cyc0)
            || (query.hit_root && !root0)
            || query.uncertain_count != u0
            || query.deferred_count != d0;
        query.seen.insert(key, SeenEntry { hit, done: true });
        if hit.is_some() && !impure && !query.hit_root && !query.hit_cycle && rel_height <= MAX_REEXPORT_DEPTH {
            cache.inter.insert(key, InterMemo { hit, height: rel_height });
        }
        (hit, rel_height)
    }

    fn lookup_one(
        &self,
        file: usize,
        name: &'g str,
        depth: u8,
        query: &mut Lookup<'g>,
        cache: &mut WorkerCache<'g>,
    ) -> (Option<Hit<'g>>, u8) {
        let local = |target| Some(Hit { target, name });
        let f = &self.files[file];
        let js = !is_python(f);
        let direct = self.sym_by_name[file]
            .get(name)
            .copied()
            .filter(|&i| !js || (f.symbols[i].exported && !self.alias_only(file, name)));
        let b = &self.bindings[file];
        if !b.exports.is_empty()
            && let Some(export) = b.exports.get(name)
        {
            if direct.is_some() {
                query.uncertain = true;
                query.uncertain_count = query.uncertain_count.saturating_add(1);
                return (None, 0);
            }
            return match export {
                JsExport::Local(i) => (local(Target::Symbol(file, *i)), 0),
                JsExport::Forward(Bound::Module(m)) => (local(Target::Module(*m)), 0),
                JsExport::Forward(Bound::Symbol(m, n)) => {
                    let (hit, child_h) = self.lookup_in(*m, n, depth + 1, query, cache);
                    // This is an explicit export even if its runtime value
                    // has no indexed symbol. A sibling star cannot replace it.
                    if hit.is_none() && !query.uncertain {
                        query.uncertain = true;
                        query.uncertain_count = query.uncertain_count.saturating_add(1);
                    }
                    (hit, child_h)
                }
                JsExport::Unknown => {
                    query.uncertain = true;
                    query.uncertain_count = query.uncertain_count.saturating_add(1);
                    (None, 0)
                }
            };
        }
        if let Some(i) = direct {
            return (local(Target::Symbol(file, i)), 0);
        }
        if !js {
            return match self.bindings[file].names.get(name) {
                Some(&Bound::Symbol(f2, n2)) => self.lookup_in(f2, n2, depth + 1, query, cache),
                Some(&Bound::Module(m)) => (local(Target::Module(m)), 0),
                None => (None, 0),
            };
        }
        if name == "default" {
            // ECMAScript star exports never forward the default binding.
            let Some(source) = self.facts[file].default_export else {
                return (None, 0);
            };
            if let Some(&i) = self.sym_by_name[file].get(source) {
                return (local(Target::Symbol(file, i)), 0);
            }
            return match b.names.get(source) {
                Some(&Bound::Symbol(f2, n2)) => self.lookup_in(f2, n2, depth + 1, query, cache),
                Some(&Bound::Module(m)) => (local(Target::Module(m)), 0),
                None => (None, 0),
            };
        }
        if b.missing_star {
            query.uncertain = true;
            query.uncertain_count = query.uncertain_count.saturating_add(1);
            return (None, 0);
        }
        if let Some(StarIndex::Ready { map, max_depth }) = self.star_index_for(file, cache)
            && depth.saturating_add(*max_depth) <= MAX_REEXPORT_DEPTH
        {
            return match map.get(name) {
                Some(Some(target)) => (local(*target), *max_depth),
                Some(None) => {
                    query.uncertain = true;
                    query.uncertain_count = query.uncertain_count.saturating_add(1);
                    (None, *max_depth)
                }
                None => (None, *max_depth),
            };
        }
        let mut found: Option<Hit<'g>> = None;
        let mut max_h = 0u8;
        for &m in &b.stars {
            let (cand, ch) = self.lookup_in(m, name, depth + 1, query, cache);
            max_h = max_h.max(ch);
            if let Some(target) = cand
                && found.replace(target).is_some_and(|earlier| earlier != target)
            {
                query.uncertain = true;
                query.uncertain_count = query.uncertain_count.saturating_add(1);
            }
            if query.uncertain {
                return (None, max_h);
            }
        }
        (found, max_h)
    }

    /// `helpers.double` where `helpers` is an object literal: the member symbol, when it is exported.
    fn object_member(&self, file: usize, object: &str, rest: &[&str], buf: &mut String) -> Option<Target> {
        if rest.is_empty() || !is_js_file(&self.files[file]) {
            return None;
        }
        buf.clear();
        buf.push_str(object);
        for part in rest {
            buf.push('.');
            buf.push_str(part);
        }
        let &i = self.sym_by_name[file].get(buf.as_str())?;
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
        let path = self.files[file].path.as_str();
        let name = self.files[file].symbols[sym].name.as_str();
        let mut out = String::with_capacity(path.len() + 2 + name.len());
        out.push_str(path);
        out.push_str("::");
        out.push_str(name);
        out
    }

    fn find_method(
        &self,
        file: usize,
        class: &str,
        method: &str,
        depth: u8,
        cache: &mut WorkerCache<'g>,
    ) -> Option<(usize, usize)> {
        if depth > 8 {
            return None;
        }
        cache.buf.clear();
        cache.buf.push_str(class);
        cache.buf.push('.');
        cache.buf.push_str(method);
        if let Some(&i) = self.sym_by_name[file].get(cache.buf.as_str()) {
            return Some((file, i));
        }
        let bases = self.facts[file].bases.get(class)?;
        bases.iter().find_map(|&b| {
            let (bf, bn) = self.resolve_class_expr(file, b, cache)?;
            self.find_method(bf, bn, method, depth + 1, cache)
        })
    }

    /// The constructor of a class (own or inherited), or the class itself when it has none.
    fn construct(&self, file: usize, class_idx: usize, cache: &mut WorkerCache<'g>) -> (usize, usize) {
        let class = self.files[file].symbols[class_idx].name.as_str();
        let ctor = if is_python(&self.files[file]) { "__init__" } else { "constructor" };
        self.find_method(file, class, ctor, 0, cache).unwrap_or((file, class_idx))
    }

    fn resolve_class_expr(&self, file: usize, expr: &'g str, cache: &mut WorkerCache<'g>) -> Option<(usize, &'g str)> {
        let segs = Segs::split(expr);
        let segs = segs.as_slice();
        let (tf, ti) = if segs.len() == 1 {
            if let Some(&i) = self.sym_by_name[file].get(expr) {
                (file, i)
            } else {
                match self.bindings[file].names.get(expr)? {
                    &Bound::Symbol(f2, n2) => self.symbol_of(self.lookup(f2, n2, cache)?)?,
                    Bound::Module(_) => return None,
                }
            }
        } else {
            let (module, rest) = self.module_prefix(file, segs, cache)?;
            let t = self.lookup(module, rest[0], cache)?;
            self.symbol_of(t)?
        };
        let sym = &self.files[tf].symbols[ti];
        (sym.kind == SymbolKind::Class).then_some((tf, sym.name.as_str()))
    }

    /// For `a.b.f` where `a` (or `a.b`) is an imported module: the module file and what is left.
    fn module_prefix<'s>(
        &self,
        file: usize,
        segs: &'s [&'g str],
        cache: &mut WorkerCache<'g>,
    ) -> Option<(usize, &'s [&'g str])> {
        let b = &self.bindings[file];
        if is_python(&self.files[file]) {
            let mut best: Option<(usize, usize)> = None;
            for &(dotted, target) in &b.dotted {
                let mut seg_iter = segs.iter().copied();
                let mut count = 0usize;
                let mut matched = true;
                for part in dotted.split('.') {
                    count += 1;
                    if seg_iter.next() != Some(part) {
                        matched = false;
                        break;
                    }
                }
                if matched && count < segs.len() && best.is_none_or(|(n, _)| count > n) {
                    best = Some((count, target));
                }
            }
            if let Some((n, t)) = best {
                return Some((t, &segs[n..]));
            }
        }
        match *b.names.get(segs[0])? {
            Bound::Module(m) => Some((m, &segs[1..])),
            Bound::Symbol(f2, n2) => match self.lookup(f2, n2, cache)? {
                Target::Module(m) => Some((m, &segs[1..])),
                Target::Symbol(..) => None,
            },
        }
    }

    // -- calls ---------------------------------------------------------------------------------

    fn finish_target(&self, t: Target, cache: &mut WorkerCache<'g>) -> Option<String> {
        let (f, i) = self.symbol_of(t)?;
        let (f, i) =
            if self.files[f].symbols[i].kind == SymbolKind::Class { self.construct(f, i, cache) } else { (f, i) };
        Some(self.id(f, i))
    }

    /// `Class.method` / `mod.f` / `mod.Class.method` taken from a module file.
    fn in_module(&self, module: usize, rest: &[&'g str], cache: &mut WorkerCache<'g>) -> Option<String> {
        match rest {
            [] => None,
            [name] => self.finish_target(self.lookup(module, name, cache)?, cache),
            _ => {
                let t = self.lookup(module, rest[0], cache)?;
                let (cf, ci) = self.symbol_of(t)?;
                let class = &self.files[cf].symbols[ci];
                if class.kind != SymbolKind::Class {
                    return None;
                }
                cache.buf.clear();
                cache.buf.push_str(class.name.as_str());
                for part in &rest[1..rest.len() - 1] {
                    cache.buf.push('.');
                    cache.buf.push_str(part);
                }
                let class_idx = self.sym_by_name[cf]
                    .get(cache.buf.as_str())
                    .copied()
                    .filter(|&i| self.files[cf].symbols[i].kind == SymbolKind::Class)?;
                let class_name = self.files[cf].symbols[class_idx].name.as_str();
                let (mf, mi) = self.find_method(cf, class_name, rest[rest.len() - 1], 0, cache)?;
                Some(self.id(mf, mi))
            }
        }
    }

    fn enclosing_class(&self, file: usize, caller: &'g str, python: bool) -> Option<&'g str> {
        let (head, nested) = match caller.split_once(".<locals>.") {
            Some((h, _)) => (h, true),
            None => (caller, false),
        };
        if nested && !python {
            return None;
        }
        let class = head.rsplit_once('.')?.0;
        let &ci = self.sym_by_name[file].get(class)?;
        (self.files[file].symbols[ci].kind == SymbolKind::Class).then(|| self.files[file].symbols[ci].name.as_str())
    }

    /// What `name` means inside the function `caller`: a nested definition, a variable of a known
    /// class, something the function binds itself (a parameter or a statement), or free. Enclosing
    /// functions count too, innermost first, so a closure sees the variables of its parent.
    fn local_binding(
        &self,
        file: usize,
        caller: &'g str,
        caller_scope: Option<&ScopeInfo<'g>>,
        caller_has_params: bool,
        name: &'g str,
    ) -> Local<'g> {
        let mut scope = caller;
        let mut is_caller = true;
        let nested = &self.nested_locals[file];
        let scopes = &self.facts[file].scopes;
        loop {
            if !nested.is_empty()
                && let Some(&i) = nested.get(&(scope, name))
            {
                return Local::Nested(i);
            }
            if (!is_caller || caller_has_params)
                && let Some(&i) = self.sym_by_name[file].get(scope)
                && !self.files[file].symbols[i].params.is_empty()
                && self.files[file].symbols[i].params.iter().any(|p| p.name == name)
            {
                return Local::Shadowed;
            }
            let info = if is_caller {
                caller_scope
            } else if !scopes.is_empty() {
                scopes.get(scope)
            } else {
                None
            };
            if let Some(info) = info {
                if let Some(class) = info.instances.get(name) {
                    return Local::Instance(class);
                }
                if info.bound.contains(name) {
                    return Local::Shadowed;
                }
            }
            match scope.rsplit_once(".<locals>.") {
                Some((parent, _)) => {
                    scope = parent;
                    is_caller = false;
                }
                None => return Local::Free,
            }
        }
    }

    /// `method` of the class named by `class_expr` (as written in `file`), walking its bases.
    fn method_of_class_expr(
        &self,
        file: usize,
        class_expr: &'g str,
        method: &str,
        cache: &mut WorkerCache<'g>,
    ) -> Option<String> {
        let (cf, cn) = self.resolve_class_expr(file, class_expr, cache)?;
        let (mf, mi) = self.find_method(cf, cn, method, 0, cache)?;
        Some(self.id(mf, mi))
    }

    fn resolve_super(
        &self,
        file: usize,
        caller_class: Option<&'g str>,
        method: Option<&str>,
        cache: &mut WorkerCache<'g>,
    ) -> Option<String> {
        let class = caller_class?;
        let bases = self.facts[file].bases.get(class)?;
        bases.iter().find_map(|&b| {
            let (bf, bn) = self.resolve_class_expr(file, b, cache)?;
            if let Some(method) = method {
                let (mf, mi) = self.find_method(bf, bn, method, 0, cache)?;
                Some(self.id(mf, mi))
            } else {
                let &ci = self.sym_by_name[bf].get(bn)?;
                let (mf, mi) = self.construct(bf, ci, cache);
                Some(self.id(mf, mi))
            }
        })
    }

    fn resolve_symbol_calls(
        &self,
        file: usize,
        caller: &'g Symbol,
        cache: &mut WorkerCache<'g>,
    ) -> Vec<Option<String>> {
        if caller.calls.is_empty() {
            return Vec::new();
        }
        let python = is_python(&self.files[file]);
        let caller_name = caller.name.as_str();
        let caller_class = self.enclosing_class(file, caller_name, python);
        let caller_scope =
            if self.facts[file].scopes.is_empty() { None } else { self.facts[file].scopes.get(caller_name) };
        let caller_has_params = !caller.params.is_empty();
        caller
            .calls
            .iter()
            .map(|c| {
                self.resolve_call(
                    file,
                    python,
                    caller_name,
                    caller_class,
                    caller_scope,
                    caller_has_params,
                    c.callee.as_str(),
                    cache,
                )
            })
            .collect()
    }

    #[allow(clippy::too_many_arguments, reason = "hoisted per-caller invariants avoid repeating hash lookups per call")]
    fn resolve_call(
        &self,
        file: usize,
        python: bool,
        caller_name: &'g str,
        caller_class: Option<&'g str>,
        caller_scope: Option<&ScopeInfo<'g>>,
        caller_has_params: bool,
        callee: &'g str,
        cache: &mut WorkerCache<'g>,
    ) -> Option<String> {
        if callee.contains('(') || callee.contains('[') || callee.contains('<') {
            let method = callee.strip_prefix("super().").or_else(|| callee.strip_prefix("super."))?;
            if method.contains(['.', '(']) {
                return None;
            }
            return self.resolve_super(file, caller_class, Some(method), cache);
        }
        let segs = Segs::split(callee);
        let segs = segs.as_slice();
        if segs.iter().any(|s| s.is_empty()) {
            return None;
        }
        if !python && segs[0] == "super" && segs.len() <= 2 {
            return self.resolve_super(file, caller_class, segs.get(1).copied(), cache);
        }
        let first = segs[0];
        // self.m / this.m / cls.m
        if segs.len() > 1 && matches!(first, "self" | "cls" | "this") {
            if segs.len() != 2 {
                return None;
            }
            let class = caller_class?;
            let (mf, mi) = self.find_method(file, class, segs[1], 0, cache)?;
            return Some(self.id(mf, mi));
        }
        let local = self.local_binding(file, caller_name, caller_scope, caller_has_params, first);
        if segs.len() == 1 {
            return match local {
                Local::Nested(i) => self.finish_target(Target::Symbol(file, i), cache),
                Local::Shadowed | Local::Instance(_) => None,
                Local::Free => self.resolve_free_name(file, first, python, cache),
            };
        }
        match local {
            Local::Free => {}
            // `x.m()` where `x = Class(...)` in this function or one around it.
            Local::Instance(class_expr) => {
                return if segs.len() == 2 {
                    self.method_of_class_expr(file, class_expr, segs[1], cache)
                } else {
                    None
                };
            }
            // `K.m()` for a class defined inside this function.
            Local::Nested(i) if self.files[file].symbols[i].kind == SymbolKind::Class && segs.len() == 2 => {
                let (mf, mi) = self.find_method(file, &self.files[file].symbols[i].name, segs[1], 0, cache)?;
                return Some(self.id(mf, mi));
            }
            Local::Nested(_) | Local::Shadowed => return None,
        }
        // Through an imported module (or a re-exported one).
        if let Some((module, rest)) = self.module_prefix(file, segs, cache) {
            return self.in_module(module, rest, cache);
        }
        // Class.m / Outer.Inner.m for a class defined here or imported by name, or `obj.m` where `obj`
        // is an object literal of this or an imported file.
        let (target, is_member) = match self.bindings[file].names.get(first) {
            Some(&Bound::Symbol(f2, n2)) => match self.lookup(f2, n2, cache) {
                Some(t) => (t, false),
                None if self.alias_only(f2, n2) || self.bindings[f2].exports.contains_key(n2) => return None,
                None => (self.object_member(f2, n2, &segs[1..], &mut cache.buf)?, true),
            },
            _ => match self.sym_by_name[file].get(first) {
                Some(&i) => (Target::Symbol(file, i), false),
                None => (self.object_member(file, first, &segs[1..], &mut cache.buf)?, true),
            },
        };
        if is_member {
            return self.finish_target(target, cache);
        }
        // An attribute of a function (`parse.cache_clear()`) is not a call of that function.
        let (cf, ci) = self.symbol_of(target)?;
        if self.files[cf].symbols[ci].kind != SymbolKind::Class {
            return None;
        }
        cache.buf.clear();
        cache.buf.push_str(self.files[cf].symbols[ci].name.as_str());
        for &part in &segs[1..segs.len() - 1] {
            cache.buf.push('.');
            cache.buf.push_str(part);
        }
        let class_idx = self.sym_by_name[cf]
            .get(cache.buf.as_str())
            .copied()
            .filter(|&i| self.files[cf].symbols[i].kind == SymbolKind::Class)?;
        let class_name = self.files[cf].symbols[class_idx].name.as_str();
        let (mf, mi) = self.find_method(cf, class_name, segs[segs.len() - 1], 0, cache)?;
        Some(self.id(mf, mi))
    }

    /// A plain `name(...)` that no function around binds: a symbol of this file, an imported name, or
    /// the one name a `from m import *` brings.
    fn resolve_free_name(
        &self,
        file: usize,
        name: &'g str,
        python: bool,
        cache: &mut WorkerCache<'g>,
    ) -> Option<String> {
        if let Some(&i) = self.sym_by_name[file].get(name) {
            return self.finish_target(Target::Symbol(file, i), cache);
        }
        match self.bindings[file].names.get(name) {
            Some(&Bound::Symbol(f2, n2)) => self.finish_target(self.lookup(f2, n2, cache)?, cache),
            Some(&Bound::Module(m)) if !python => self.finish_target(self.lookup(m, "default", cache)?, cache),
            Some(&Bound::Module(_)) => None,
            None if !python || self.bindings[file].missing_star => None,
            None => {
                let mut found = None;
                for &s in &self.bindings[file].stars {
                    if let Some(t) = self.lookup(s, name, cache) {
                        if found.is_some() {
                            return None;
                        }
                        found = Some(t);
                    }
                }
                found.and_then(|t| self.finish_target(t, cache))
            }
        }
    }
}

#[cfg(test)]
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
pub fn resolve(graph: &mut Graph, _root: &std::path::Path) {
    link(graph, false);
}

pub(crate) fn link(graph: &mut Graph, partial: bool) {
    let (import_results, call_results) = {
        let r = Resolver::new(graph, partial);
        let imports: Vec<Vec<Option<String>>> = r
            .import_targets
            .par_iter()
            .map(|targets| targets.iter().map(|t| t.target.map(|i| r.files[i].path.clone())).collect())
            .collect();
        let calls: Vec<Vec<Vec<Option<String>>>> = r
            .files
            .par_iter()
            .enumerate()
            .map_init(WorkerCache::default, |cache, (fi, f)| {
                f.symbols.iter().map(|s| r.resolve_symbol_calls(fi, s, cache)).collect()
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

#[cfg(test)]
mod tests {
    use super::*;
    use fa_core::graph::CallSite;

    fn call(callee: &str, line: u32) -> CallSite {
        CallSite { callee: callee.into(), line, awaited: false, loop_depth: 0, resolved: None }
    }

    fn ts_file(path: &str, imports: Vec<Import>, symbols: Vec<Symbol>) -> FileIndex {
        FileIndex {
            path: path.into(),
            language: Language::TypeScript,
            hash: String::new(),
            lines: 100,
            symbols,
            imports,
            parse_errors: 0,
        }
    }

    fn py_file(path: &str, imports: Vec<Import>, symbols: Vec<Symbol>) -> FileIndex {
        FileIndex {
            path: path.into(),
            language: Language::Python,
            hash: String::new(),
            lines: 100,
            symbols,
            imports,
            parse_errors: 0,
        }
    }

    #[test]
    fn star_index_distinguishes_unique_diamond_conflict_alias_and_default() {
        let mut graph = Graph {
            files: vec![
                ts_file(
                    "src/leaf_a.ts",
                    vec![],
                    vec![
                        Symbol {
                            name: "uniq".into(),
                            kind: SymbolKind::Function,
                            exported: true,
                            line: 1,
                            ..Symbol::default()
                        },
                        Symbol {
                            name: "shared".into(),
                            kind: SymbolKind::Function,
                            exported: true,
                            line: 2,
                            ..Symbol::default()
                        },
                        Symbol {
                            name: "dup".into(),
                            kind: SymbolKind::Function,
                            exported: true,
                            line: 3,
                            ..Symbol::default()
                        },
                        Symbol {
                            name: "secret".into(),
                            kind: SymbolKind::Function,
                            exported: true,
                            line: 4,
                            ..Symbol::default()
                        },
                    ],
                ),
                ts_file(
                    "src/leaf_b.ts",
                    vec![],
                    vec![Symbol {
                        name: "dup".into(),
                        kind: SymbolKind::Function,
                        exported: true,
                        line: 1,
                        ..Symbol::default()
                    }],
                ),
                // mid_a exports leaf_a via star and aliases `secret` -> `pub_only`, plus defines its own `own_sym`.
                ts_file(
                    "src/mid_a.ts",
                    vec![Import {
                        module: "./leaf_a.ts".into(),
                        names: vec!["export *".into()],
                        line: 1,
                        ..Import::default()
                    }],
                    vec![
                        Symbol {
                            name: "own_sym".into(),
                            kind: SymbolKind::Function,
                            exported: true,
                            line: 2,
                            ..Symbol::default()
                        },
                        Symbol {
                            name: "def_fn".into(),
                            kind: SymbolKind::Function,
                            exported: true,
                            line: 3,
                            ..Symbol::default()
                        },
                    ],
                ),
                // mid_b also re-exports leaf_a (forming a diamond) and leaf_b (forming a conflict on `dup`).
                ts_file(
                    "src/mid_b.ts",
                    vec![
                        Import {
                            module: "./leaf_a.ts".into(),
                            names: vec!["export *".into()],
                            line: 1,
                            ..Import::default()
                        },
                        Import {
                            module: "./leaf_b.ts".into(),
                            names: vec!["export *".into()],
                            line: 2,
                            ..Import::default()
                        },
                    ],
                    vec![],
                ),
                // root barrel re-exports mid_a + mid_b via stars, and aliases secret -> pub_only on mid_a.
                ts_file(
                    "src/index.ts",
                    vec![
                        Import {
                            module: "./mid_a.ts".into(),
                            names: vec!["export *".into()],
                            line: 1,
                            ..Import::default()
                        },
                        Import {
                            module: "./mid_b.ts".into(),
                            names: vec!["export *".into()],
                            line: 2,
                            ..Import::default()
                        },
                    ],
                    vec![],
                ),
                // Several callers trigger StarIndex construction (`star_queries >= 2`) and repeat lookups.
                ts_file(
                    "src/use.ts",
                    vec![
                        Import {
                            module: "./index.ts".into(),
                            names: vec!["* as root".into()],
                            line: 1,
                            ..Import::default()
                        },
                        Import {
                            module: "./index.ts".into(),
                            names: vec!["default".into()],
                            line: 2,
                            ..Import::default()
                        },
                    ],
                    vec![Symbol {
                        name: "main".into(),
                        kind: SymbolKind::Function,
                        exported: true,
                        line: 1,
                        calls: vec![
                            call("root.uniq", 2),
                            call("root.shared", 3),
                            call("root.dup", 4),
                            call("root.secret", 5),
                            call("root.pub_only", 6),
                            call("root.own_sym", 7),
                            call("default", 8),
                            // Repeat to verify memoised and indexed hits stay identical.
                            call("root.uniq", 9),
                            call("root.dup", 10),
                            call("root.own_sym", 11),
                        ],
                        ..Symbol::default()
                    }],
                ),
            ],
        };
        // Mark `secret` as alias-only on `leaf_a` and `def_fn` as default export on `mid_a`.
        graph.files[0].imports.push(Import {
            module: "\u{1}fa-graph:facts".into(),
            names: vec!["version\u{1f}26".into(), "export\u{1f}secret\u{1f}pub_only".into()],
            line: 0,
            ..Import::default()
        });
        graph.files[2].imports.push(Import {
            module: "\u{1}fa-graph:facts".into(),
            names: vec!["version\u{1f}26".into(), "default\u{1f}def_fn".into()],
            line: 0,
            ..Import::default()
        });
        link(&mut graph, false);
        let calls = &graph.files[5].symbols[0].calls;
        assert_eq!(calls[0].resolved.as_deref(), Some("src/leaf_a.ts::uniq"));
        assert_eq!(calls[1].resolved.as_deref(), Some("src/leaf_a.ts::shared"));
        assert_eq!(calls[2].resolved, None, "conflicting star exports must stay unresolved");
        assert_eq!(calls[3].resolved, None, "alias-only source name must not leak through star barrel");
        assert_eq!(calls[4].resolved.as_deref(), Some("src/leaf_a.ts::secret"));
        assert_eq!(calls[5].resolved.as_deref(), Some("src/mid_a.ts::own_sym"));
        assert_eq!(calls[6].resolved, None, "default export must not forward through star barrel");
        assert_eq!(calls[7].resolved.as_deref(), Some("src/leaf_a.ts::uniq"));
        assert_eq!(calls[8].resolved, None);
        assert_eq!(calls[9].resolved.as_deref(), Some("src/mid_a.ts::own_sym"));
    }

    #[test]
    fn memo_and_star_index_preserve_cycles_depth_boundary_and_partial_uncertainty() {
        let mut files = Vec::new();
        // Exact depth-8 chain (resolves): c0 -> c1 -> ... -> c8 (defines ok8)
        // Depth-9 chain (exceeds MAX_REEXPORT_DEPTH=8): d0 -> d1 -> ... -> d9 (defines too_deep)
        for i in 0..8 {
            files.push(ts_file(
                &format!("src/c{i}.ts"),
                vec![Import {
                    module: format!("./c{}.ts", i + 1),
                    names: vec!["export ok8".to_string()],
                    line: 1,
                    ..Import::default()
                }],
                vec![],
            ));
        }
        files.push(ts_file(
            "src/c8.ts",
            vec![],
            vec![Symbol {
                name: "ok8".into(),
                kind: SymbolKind::Function,
                exported: true,
                line: 1,
                ..Symbol::default()
            }],
        ));
        for i in 0..9 {
            files.push(ts_file(
                &format!("src/d{i}.ts"),
                vec![Import {
                    module: format!("./d{}.ts", i + 1),
                    names: vec!["export too_deep".to_string()],
                    line: 1,
                    ..Import::default()
                }],
                vec![],
            ));
        }
        files.push(ts_file(
            "src/d9.ts",
            vec![],
            vec![Symbol {
                name: "too_deep".into(),
                kind: SymbolKind::Function,
                exported: true,
                line: 1,
                ..Symbol::default()
            }],
        ));
        // Cyclic barrel: a -> b -> c -> a, plus sibling leaf_d defining `from_d`.
        let cyc_start = files.len();
        files.push(ts_file(
            "src/cyc_a.ts",
            vec![
                Import { module: "./cyc_b.ts".into(), names: vec!["export *".into()], line: 1, ..Import::default() },
                Import { module: "./cyc_d.ts".into(), names: vec!["export *".into()], line: 2, ..Import::default() },
            ],
            vec![],
        ));
        files.push(ts_file(
            "src/cyc_b.ts",
            vec![Import { module: "./cyc_c.ts".into(), names: vec!["export *".into()], line: 1, ..Import::default() }],
            vec![],
        ));
        files.push(ts_file(
            "src/cyc_c.ts",
            vec![Import { module: "./cyc_a.ts".into(), names: vec!["export *".into()], line: 1, ..Import::default() }],
            vec![],
        ));
        files.push(ts_file(
            "src/cyc_d.ts",
            vec![],
            vec![Symbol {
                name: "from_d".into(),
                kind: SymbolKind::Function,
                exported: true,
                line: 1,
                ..Symbol::default()
            }],
        ));
        // Partial barrel with a missing star target.
        files.push(ts_file(
            "src/part.ts",
            vec![
                Import { module: "./missing.ts".into(), names: vec!["export *".into()], line: 1, ..Import::default() },
                Import { module: "./cyc_d.ts".into(), names: vec!["export *".into()], line: 2, ..Import::default() },
            ],
            vec![],
        ));
        files.push(ts_file(
            "src/caller.ts",
            vec![
                Import { module: "./c0.ts".into(), names: vec!["ok8".into()], line: 1, ..Import::default() },
                Import { module: "./d0.ts".into(), names: vec!["too_deep".into()], line: 2, ..Import::default() },
                Import { module: "./cyc_a.ts".into(), names: vec!["* as ca".into()], line: 3, ..Import::default() },
                Import { module: "./cyc_b.ts".into(), names: vec!["* as cb".into()], line: 4, ..Import::default() },
                Import { module: "./part.ts".into(), names: vec!["* as p".into()], line: 5, ..Import::default() },
            ],
            vec![Symbol {
                name: "run".into(),
                kind: SymbolKind::Function,
                exported: true,
                line: 1,
                calls: vec![
                    call("ok8", 2),
                    call("ok8", 3),
                    call("too_deep", 4),
                    call("ca.from_d", 5),
                    call("cb.from_d", 6),
                    call("ca.from_d", 7),
                    call("p.from_d", 8),
                    call("p.from_d", 9),
                ],
                ..Symbol::default()
            }],
        ));
        let mut graph = Graph { files };
        link(&mut graph, true);
        let calls = &graph.files.last().expect("caller").symbols[0].calls;
        assert_eq!(calls[0].resolved.as_deref(), Some("src/c8.ts::ok8"));
        assert_eq!(calls[1].resolved.as_deref(), Some("src/c8.ts::ok8"));
        assert_eq!(calls[2].resolved, None, "chain deeper than MAX_REEXPORT_DEPTH must stay unresolved");
        assert_eq!(calls[3].resolved.as_deref(), Some("src/cyc_d.ts::from_d"));
        assert_eq!(calls[4].resolved.as_deref(), Some("src/cyc_d.ts::from_d"));
        assert_eq!(calls[5].resolved.as_deref(), Some("src/cyc_d.ts::from_d"));
        assert_eq!(calls[6].resolved, None, "partial graph with missing star must stay uncertain");
        assert_eq!(calls[7].resolved, None);
        let _ = cyc_start;
    }

    #[test]
    fn small_scope_tables_promote_past_sixteen_and_preserve_shadowing() {
        let mut bound_facts = vec!["version\u{1f}26".to_string()];
        let mut bound_row = String::from("bound\u{1f}work");
        for i in 0..20 {
            bound_row.push(FACT_SEP);
            bound_row.push_str(&format!("b{i}"));
        }
        bound_facts.push(bound_row);
        for i in 0..20 {
            bound_facts.push(format!("inst\u{1f}work\u{1f}v{i}\u{1f}Box"));
        }
        let mut graph = Graph {
            files: vec![
                py_file(
                    "pkg/box.py",
                    vec![],
                    vec![
                        Symbol {
                            name: "b0".into(),
                            kind: SymbolKind::Function,
                            exported: true,
                            line: 1,
                            ..Symbol::default()
                        },
                        Symbol {
                            name: "b19".into(),
                            kind: SymbolKind::Function,
                            exported: true,
                            line: 2,
                            ..Symbol::default()
                        },
                        Symbol {
                            name: "Box".into(),
                            kind: SymbolKind::Class,
                            exported: true,
                            line: 3,
                            ..Symbol::default()
                        },
                        Symbol {
                            name: "Box.run".into(),
                            kind: SymbolKind::Method,
                            exported: true,
                            line: 4,
                            ..Symbol::default()
                        },
                    ],
                ),
                py_file(
                    "pkg/use.py",
                    vec![
                        Import {
                            module: "pkg.box".into(),
                            names: vec!["b0".into(), "b19".into(), "Box".into()],
                            line: 1,
                            ..Import::default()
                        },
                        Import {
                            module: "\u{1}fa-graph:facts".into(),
                            names: bound_facts,
                            line: 0,
                            ..Import::default()
                        },
                    ],
                    vec![Symbol {
                        name: "work".into(),
                        kind: SymbolKind::Function,
                        exported: true,
                        line: 1,
                        calls: vec![
                            call("b0", 2),
                            call("b19", 3),
                            call("v0.run", 4),
                            call("v19.run", 5),
                            call("Box.run", 6),
                        ],
                        ..Symbol::default()
                    }],
                ),
            ],
        };
        link(&mut graph, false);
        let calls = &graph.files[1].symbols[0].calls;
        assert_eq!(calls[0].resolved, None, "promoted bound local b0 shadows import");
        assert_eq!(calls[1].resolved, None, "promoted bound local b19 shadows import");
        assert_eq!(calls[2].resolved.as_deref(), Some("pkg/box.py::Box.run"));
        assert_eq!(calls[3].resolved.as_deref(), Some("pkg/box.py::Box.run"));
        assert_eq!(calls[4].resolved.as_deref(), Some("pkg/box.py::Box.run"));
    }
}
