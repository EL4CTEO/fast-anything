//! Bound the per-symbol evidence kept in a session. Probe arguments, SQL,
//! request keys, source text and command arguments stay out of this summary.
use crate::children::{self, Children, Waits};
use fa_core::{
    Config, Graph, Profile, SymbolRef,
    graph::{Effects, FileIndex, Symbol},
    profile::{FunctionStat, Origin},
};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::hash::{BuildHasherDefault, Hasher};
use std::path::Path;

#[derive(Default)]
struct FxHasher {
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

type FastMap<K, V> = HashMap<K, V, BuildHasherDefault<FxHasher>>;

const BIT_IO: u8 = 1 << 0;
const BIT_NONDET: u8 = 1 << 1;
const BIT_WRITES_GLOBAL: u8 = 1 << 2;
const BIT_READS_GLOBAL: u8 = 1 << 3;
const GLOBAL_ALL: u8 = BIT_IO | BIT_NONDET | BIT_WRITES_GLOBAL | BIT_READS_GLOBAL;
const REACH_UNKNOWN: u8 = 0xFF;

#[inline]
fn global_mask(e: &Effects) -> u8 {
    let mut mask = 0u8;
    if !e.io.is_empty() {
        mask |= BIT_IO;
    }
    if !e.nondeterministic.is_empty() {
        mask |= BIT_NONDET;
    }
    if !e.writes_global.is_empty() {
        mask |= BIT_WRITES_GLOBAL;
    }
    if !e.reads_global.is_empty() {
        mask |= BIT_READS_GLOBAL;
    }
    mask
}

#[inline]
fn labels_from_mask(e: &Effects, reach: u8) -> Vec<&'static str> {
    let mut out = Vec::new();
    if reach & BIT_IO != 0 {
        out.push("io");
    }
    if reach & BIT_NONDET != 0 {
        out.push("nondeterministic");
    }
    if reach & BIT_WRITES_GLOBAL != 0 {
        out.push("writes-global");
    }
    if reach & BIT_READS_GLOBAL != 0 {
        out.push("reads-global");
    }
    if !e.mutates_params.is_empty() {
        out.push("mutates-input");
    }
    if !e.reads_self.is_empty() {
        out.push("reads-instance");
    }
    if !e.writes_self.is_empty() {
        out.push("writes-instance");
    }
    out
}

pub fn checks(config: &Config) -> Vec<String> {
    let c = &config.checks;
    let mut names: Vec<_> = [("build", &c.build), ("typecheck", &c.typecheck), ("lint", &c.lint), ("test", &c.test)]
        .into_iter()
        .filter(|(_, cmd)| cmd.is_some())
        .map(|(name, _)| name.to_owned())
        .collect();
    names.extend(c.extra.iter().take(12).map(|check| check.name.chars().take(80).collect()));
    names
}

#[cfg(test)]
fn effects(e: &Effects, direct: bool) -> [(&'static str, bool); 7] {
    [
        ("io", !e.io.is_empty()),
        ("nondeterministic", !e.nondeterministic.is_empty()),
        ("writes-global", !e.writes_global.is_empty()),
        ("reads-global", !e.reads_global.is_empty()),
        ("mutates-input", direct && !e.mutates_params.is_empty()),
        ("reads-instance", direct && !e.reads_self.is_empty()),
        ("writes-instance", direct && !e.writes_self.is_empty()),
    ]
}

/// Build one path table per scan. Index a file's symbols only when a hot
/// function reaches it, assign dense integer node ids, and memoize transitive
/// global effect bitmasks via lazy iterative Tarjan SCCs. First match wins, as
/// in Graph::find.
struct Lookup<'g> {
    files: FastMap<&'g str, usize>,
    file_list: Vec<&'g FileIndex>,
    file_loaded: Vec<bool>,
    symbols: FastMap<(usize, &'g str), usize>,
    nodes: Vec<&'g Symbol>,
    self_mask: Vec<u8>,
    reach_mask: Vec<u8>,
    t_gen: u32,
    t_seen_gen: Vec<u32>,
    t_index: Vec<usize>,
    t_low: Vec<usize>,
    t_on_stack: Vec<bool>,
    t_stack: Vec<usize>,
    dfs_stack: Vec<(usize, usize)>,
    scc_buf: Vec<usize>,
}

impl<'g> Lookup<'g> {
    fn new(graph: &'g Graph) -> Self {
        let mut files = FastMap::with_capacity_and_hasher(graph.files.len(), BuildHasherDefault::default());
        let mut file_list = Vec::with_capacity(graph.files.len());
        for (idx, file) in graph.files.iter().enumerate() {
            files.entry(file.path.as_str()).or_insert(idx);
            file_list.push(file);
        }
        let file_loaded = vec![false; file_list.len()];
        Self {
            files,
            file_list,
            file_loaded,
            symbols: FastMap::default(),
            nodes: Vec::new(),
            self_mask: Vec::new(),
            reach_mask: Vec::new(),
            t_gen: 0,
            t_seen_gen: Vec::new(),
            t_index: Vec::new(),
            t_low: Vec::new(),
            t_on_stack: Vec::new(),
            t_stack: Vec::new(),
            dfs_stack: Vec::new(),
            scc_buf: Vec::new(),
        }
    }

    fn push_node(&mut self, sym: &'g Symbol) -> usize {
        let id = self.nodes.len();
        self.nodes.push(sym);
        self.self_mask.push(global_mask(&sym.effects));
        self.reach_mask.push(REACH_UNKNOWN);
        self.t_seen_gen.push(0);
        self.t_index.push(0);
        self.t_low.push(0);
        self.t_on_stack.push(false);
        id
    }

    fn load_file(&mut self, file_idx: usize) {
        if self.file_loaded[file_idx] {
            return;
        }
        self.file_loaded[file_idx] = true;
        let file = self.file_list[file_idx];
        self.symbols.reserve(file.symbols.len());
        for s in &file.symbols {
            let key = (file_idx, s.name.as_str());
            if !self.symbols.contains_key(&key) {
                let id = self.push_node(s);
                self.symbols.insert(key, id);
            }
        }
    }

    fn find_with_id(&mut self, id: &str) -> Option<(usize, &'g FileIndex, &'g Symbol)> {
        let (path, name) = id.split_once("::")?;
        let file_idx = *self.files.get(path)?;
        self.load_file(file_idx);
        let sym_id = *self.symbols.get(&(file_idx, name))?;
        Some((sym_id, self.file_list[file_idx], self.nodes[sym_id]))
    }

    fn find(&mut self, id: &str) -> Option<(&'g FileIndex, &'g Symbol)> {
        self.find_with_id(id).map(|(_, file, sym)| (file, sym))
    }

    fn find_dense(&mut self, id: &str) -> Option<usize> {
        let (path, name) = id.split_once("::")?;
        let file_idx = *self.files.get(path)?;
        self.load_file(file_idx);
        self.symbols.get(&(file_idx, name)).copied()
    }

    fn ensure_reach(&mut self, root_id: usize) {
        if self.reach_mask[root_id] != REACH_UNKNOWN {
            return;
        }
        let own = self.self_mask[root_id];
        if own == GLOBAL_ALL || !self.nodes[root_id].calls.iter().any(|c| c.resolved.is_some()) {
            self.reach_mask[root_id] = own;
            return;
        }

        self.t_gen = self.t_gen.wrapping_add(1);
        if self.t_gen == 0 {
            self.t_seen_gen.fill(0);
            self.t_gen = 1;
        }
        let stamp = self.t_gen;
        self.t_stack.clear();
        self.dfs_stack.clear();

        self.t_seen_gen[root_id] = stamp;
        self.t_index[root_id] = 0;
        self.t_low[root_id] = 0;
        self.t_on_stack[root_id] = true;
        self.t_stack.push(root_id);
        self.dfs_stack.push((root_id, 0));
        let mut next_index: usize = 1;

        while let Some(&(u, _)) = self.dfs_stack.last() {
            let sym: &'g Symbol = self.nodes[u];
            let edge_idx = self.dfs_stack.last_mut().map_or(0, |&mut (_, idx)| idx);
            let mut found_next = None;
            let mut next_edge = edge_idx;
            while next_edge < sym.calls.len() {
                next_edge += 1;
                if let Some(target) = sym.calls[next_edge - 1].resolved.as_deref()
                    && let Some(v) = self.find_dense(target)
                {
                    found_next = Some(v);
                    break;
                }
            }
            if let Some((_, slot)) = self.dfs_stack.last_mut() {
                *slot = next_edge;
            }

            if let Some(v) = found_next {
                if self.t_seen_gen[v] != stamp {
                    if self.reach_mask[v] == REACH_UNKNOWN {
                        self.t_seen_gen[v] = stamp;
                        self.t_index[v] = next_index;
                        self.t_low[v] = next_index;
                        self.t_on_stack[v] = true;
                        next_index += 1;
                        self.t_stack.push(v);
                        self.dfs_stack.push((v, 0));
                    }
                } else if self.t_on_stack[v] {
                    self.t_low[u] = self.t_low[u].min(self.t_index[v]);
                }
                continue;
            }

            self.dfs_stack.pop();
            if let Some(&(parent, _)) = self.dfs_stack.last() {
                self.t_low[parent] = self.t_low[parent].min(self.t_low[u]);
            }
            if self.t_low[u] == self.t_index[u] {
                self.scc_buf.clear();
                let mut combined: u8 = 0;
                while let Some(w) = self.t_stack.pop() {
                    self.t_on_stack[w] = false;
                    combined |= self.self_mask[w];
                    self.scc_buf.push(w);
                    if w == u {
                        break;
                    }
                }
                for idx in 0..self.scc_buf.len() {
                    let wsym: &'g Symbol = self.nodes[self.scc_buf[idx]];
                    for call in &wsym.calls {
                        if let Some(target) = call.resolved.as_deref()
                            && let Some(v) = self.find_dense(target)
                        {
                            let vm = self.reach_mask[v];
                            if vm != REACH_UNKNOWN {
                                combined |= vm;
                            }
                        }
                    }
                }
                for idx in 0..self.scc_buf.len() {
                    self.reach_mask[self.scc_buf[idx]] = combined;
                }
            }
        }
    }

    /// Graph::deep_effects projected to labels. Only the root's parameter
    /// and receiver effects apply. Never copy or sort the evidence strings.
    fn labels(&mut self, root_id: usize, root: &'g Symbol) -> Vec<&'static str> {
        self.ensure_reach(root_id);
        labels_from_mask(&root.effects, self.reach_mask[root_id])
    }
}

fn label(name: &str) -> bool {
    !name.is_empty() && name.len() <= 120 && name.chars().all(|c| c.is_alphanumeric() || "_$.".contains(c))
}

/// Equivalent to `label(&callee.replace("::", "."))` without allocating.
fn valid_callee_label(callee: &str) -> bool {
    let mut bytes = 0usize;
    let mut chars = callee.chars();
    while let Some(ch) = chars.next() {
        if ch == ':' {
            if chars.next() != Some(':') {
                return false;
            }
            bytes += 1;
        } else {
            if !(ch.is_alphanumeric() || "_$.".contains(ch)) {
                return false;
            }
            bytes += ch.len_utf8();
        }
        if bytes > 120 {
            return false;
        }
    }
    bytes > 0
}

/// The calls of a function a report reads: the first eight for what they say about its shape, and those
/// on the lines its time goes to, which the advice about such a line names.
fn sites(s: &Symbol, lines: &[Value]) -> Vec<Value> {
    let hot = |line: u32| lines.iter().any(|row| row[0] == line);
    let mut calls: Vec<_> = s.calls.iter().filter(|c| valid_callee_label(&c.callee)).collect();
    calls.sort_by_key(|c| (c.resolved.is_none(), c.loop_depth == 0, !c.awaited));
    let mut more = 0;
    calls
        .into_iter()
        .enumerate()
        .filter(|(i, c)| {
            *i < 8
                || (more < 8 && hot(c.line) && {
                    more += 1;
                    true
                })
        })
        .map(|(_, c)| {
            json!({
                "name":c.callee,"line":c.line,"target":c.resolved,"loopDepth":c.loop_depth,"awaited":c.awaited
            })
        })
        .collect()
}

#[derive(Default)]
struct Neighbors {
    callers: Vec<(f64, usize)>,
    callees: Vec<(f64, usize)>,
}

/// The lines most of a function's time goes to, heaviest first, as `[line, share of the run]`. Node
/// only knows the lines of a function's own work: the calls it waits for are added where the code
/// map has a single place for them.
fn lines(
    p: &Profile,
    f: &FunctionStat,
    symbol: Option<&Symbol>,
    callees: &[(f64, usize)],
    func_ids: &mut [Option<String>],
) -> Vec<Value> {
    let mut spent = f.lines.clone();
    let unplaced = spent.is_empty();
    let script = matches!(
        fa_core::Language::from_path(&f.symbol.file),
        Some(fa_core::Language::JavaScript | fa_core::Language::TypeScript)
    );
    if script && !callees.is_empty() {
        let mut unique_lines: FastMap<&str, Option<u32>> = FastMap::default();
        if let Some(s) = symbol {
            unique_lines.reserve(s.calls.len());
            for c in &s.calls {
                if let Some(res) = c.resolved.as_deref() {
                    unique_lines.entry(res).and_modify(|slot| *slot = None).or_insert(Some(c.line));
                }
            }
        }
        if !unique_lines.is_empty() {
            for (seconds, callee) in callees {
                let idx = *callee;
                let id = func_ids[idx].get_or_insert_with(|| p.functions[idx].symbol.id());
                if let Some(Some(line)) = unique_lines.get(id.as_str()) {
                    *spent.entry(*line).or_default() += seconds;
                }
            }
        }
    }
    let total = f.total_s.max(f.self_s);
    // A function with few samples of its own may have no line: its calls then say where its time
    // goes, when they are most of it.
    if unplaced && spent.values().sum::<f64>() < total * 0.5 {
        return Vec::new();
    }
    let mut rows: Vec<(u32, f64)> = spent
        .into_iter()
        .filter(|(line, _)| symbol.is_none_or(|s| (s.line..=s.end_line).contains(line)))
        .map(|(line, seconds)| (line, seconds.min(total)))
        .filter(|(_, seconds)| *seconds >= total * 0.05)
        .collect();
    rows.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
    rows.into_iter().take(5).map(|(line, seconds)| json!([line, p.share(seconds)])).collect()
}

/// Seconds charged to each project function: its own time plus the time of everything it called
/// outside the project (the runtime, built-ins, libraries), up to the next project function. Every
/// sampled stack goes to the innermost project function on it, so no time is counted twice.
///
/// The same holds for waiting. A function that waits for another thread, or for a program whose own
/// functions are in this profile, does nothing meanwhile: that time is told where it is spent.
fn charged(p: &Profile, started: &Children, func_ids: &mut [Option<String>]) -> FastMap<String, f64> {
    let mut by_idx = vec![0.0f64; p.functions.len()];
    let mut waited_by_idx = vec![0.0f64; p.functions.len()];
    let mut wait_cache: Vec<Option<Option<Waits>>> = vec![None; p.functions.len()];
    let mut waited_seen = vec![false; p.functions.len()];
    let mut waited_indices = Vec::new();
    for stack in &p.stacks {
        let mut wait = None;
        let mut owner = None;
        for &idx in stack.frames.iter().rev() {
            let i = idx as usize;
            let Some(f) = p.functions.get(i) else { continue };
            if f.origin == Origin::Project {
                owner = Some(i);
                break;
            }
            if wait.is_none() {
                wait = *wait_cache[i].get_or_insert_with(|| children::waits(f));
                if wait == Some(Waits::Thread) {
                    break;
                }
            }
        }
        let Some(i) = owner else { continue };
        if wait == Some(Waits::Thread) {
            continue;
        }
        by_idx[i] += stack.self_s;
        if wait == Some(Waits::Program) {
            waited_by_idx[i] += stack.self_s;
            if !waited_seen[i] {
                waited_seen[i] = true;
                waited_indices.push(i);
            }
        }
    }
    let mut seconds: FastMap<String, f64> =
        FastMap::with_capacity_and_hasher(waited_indices.len().max(16), BuildHasherDefault::default());
    for (i, &s) in by_idx.iter().enumerate() {
        if s != 0.0 {
            let id = func_ids[i].get_or_insert_with(|| p.functions[i].symbol.id()).clone();
            *seconds.entry(id).or_default() += s;
        }
    }
    for i in waited_indices {
        let f = &p.functions[i];
        let id = func_ids[i].get_or_insert_with(|| f.symbol.id()).clone();
        *seconds.entry(id).or_default() -= started.accounted(f, waited_by_idx[i]);
    }
    seconds
}

pub fn describe(
    p: &Profile,
    graph: &Graph,
    quick: bool,
    wait_sites: &[SymbolRef],
    started: &Children,
    root: &Path,
) -> (Vec<Value>, BTreeMap<String, Value>) {
    let mut lookup = Lookup::new(graph);
    let n_funcs = p.functions.len();
    let mut func_ids: Vec<Option<String>> = vec![None; n_funcs];
    let mut neighbor_slot: Vec<Option<usize>> = vec![None; n_funcs];
    let mut id_to_slot: FastMap<String, usize> = FastMap::default();
    let mut neighbor_data: Vec<Neighbors> = Vec::new();
    for edge in &p.edges {
        let i = edge.caller as usize;
        let j = edge.callee as usize;
        let (Some(a), Some(b)) = (p.functions.get(i), p.functions.get(j)) else { continue };
        if a.origin != Origin::Project || b.origin != Origin::Project || edge.total_s <= 0.0 {
            continue;
        }
        let slot_a = *neighbor_slot[i].get_or_insert_with(|| {
            let id = func_ids[i].get_or_insert_with(|| a.symbol.id()).clone();
            *id_to_slot.entry(id).or_insert_with(|| {
                let slot = neighbor_data.len();
                neighbor_data.push(Neighbors::default());
                slot
            })
        });
        let slot_b = *neighbor_slot[j].get_or_insert_with(|| {
            let id = func_ids[j].get_or_insert_with(|| b.symbol.id()).clone();
            *id_to_slot.entry(id).or_insert_with(|| {
                let slot = neighbor_data.len();
                neighbor_data.push(Neighbors::default());
                slot
            })
        });
        neighbor_data[slot_a].callees.push((edge.total_s, j));
        neighbor_data[slot_b].callers.push((edge.total_s, i));
    }
    let top = |mut edges: Vec<(f64, usize)>| {
        edges.sort_by(|a, b| b.0.total_cmp(&a.0));
        edges
            .into_iter()
            .take(5)
            .map(|(seconds, i)| json!({"symbol":p.functions[i].symbol,"seconds":seconds}))
            .collect::<Vec<_>>()
    };
    let charged = charged(p, started, &mut func_ids);
    let mut io_by_sym: FastMap<(&str, &str), Vec<usize>> = FastMap::default();
    if !p.io.is_empty() {
        io_by_sym.reserve(p.io.len());
        for (idx, op) in p.io.iter().enumerate() {
            if let Some(site) = &op.site {
                io_by_sym.entry((site.file.as_str(), site.name.as_str())).or_default().push(idx);
            }
        }
    }
    let mut allocs_by_sym: FastMap<(&str, &str), (u64, u64)> = FastMap::default();
    if !p.allocs.is_empty() {
        allocs_by_sym.reserve(p.allocs.len());
        for a in &p.allocs {
            let entry = allocs_by_sym.entry((a.symbol.file.as_str(), a.symbol.name.as_str())).or_default();
            entry.0 = entry.0.saturating_add(a.bytes);
            entry.1 = entry.1.saturating_add(a.count);
        }
    }

    let mut hot: Vec<(&FunctionStat, Option<usize>)> = p
        .functions
        .iter()
        .enumerate()
        .filter_map(|(idx, f)| (f.origin == Origin::Project).then_some((f, Some(idx))))
        .collect();
    hot.sort_by(|a, b| b.0.self_s.total_cmp(&a.0.self_s));
    hot.truncate(160);
    // Waiting functions can have no CPU samples at all. Preserve a diagnosed
    // site even when it falls below the CPU list or was never on a sampled stack.
    let mut waiting = Vec::new();
    let starts: Vec<SymbolRef> = if wait_sites.is_empty() {
        Vec::new()
    } else {
        started.sites(p.wall()).map(|(file, name)| SymbolRef::new(file, name, 0)).collect()
    };
    if !wait_sites.is_empty() || !starts.is_empty() {
        let mut seen: HashSet<String> = HashSet::with_capacity(hot.len() + wait_sites.len() + starts.len());
        let mut project_by_id: FastMap<String, usize> =
            FastMap::with_capacity_and_hasher(p.functions.len(), BuildHasherDefault::default());
        for (idx, f) in p.functions.iter().enumerate() {
            if f.origin == Origin::Project {
                let id = func_ids[idx].get_or_insert_with(|| f.symbol.id()).clone();
                project_by_id.entry(id).or_insert(idx);
            }
        }
        for (f, idx) in &hot {
            if let Some(i) = *idx {
                seen.insert(func_ids[i].get_or_insert_with(|| f.symbol.id()).clone());
            }
        }
        for site in wait_sites.iter().chain(&starts) {
            let id = site.id();
            if !seen.insert(id.clone()) {
                continue;
            }
            if let Some(&idx) = project_by_id.get(&id) {
                hot.push((&p.functions[idx], Some(idx)));
            } else if let Some((_, method)) = lookup.find(&id).filter(|(_, s)| s.is_callable()) {
                waiting.push(FunctionStat {
                    symbol: SymbolRef::new(&site.file, &site.name, method.line),
                    ..Default::default()
                });
            }
            if hot.len() + waiting.len() >= 184 {
                break;
            }
        }
    }
    let mut links = BTreeMap::new();
    let mut rows = Vec::new();
    for (f, func_idx, sampled) in
        hot.into_iter().map(|(f, idx)| (f, idx, true)).chain(waiting.iter().map(|f| (f, None, false)))
    {
        // A census confirms execution, not CPU time or purity.
        let sampled = sampled && (f.self_s > 0.0 || f.total_s > 0.0 || f.calls.unwrap_or(0) == 0);
        let fallback_id;
        if let Some(idx) = func_idx {
            func_ids[idx].get_or_insert_with(|| f.symbol.id());
        }
        let id_str: &str = match func_idx {
            Some(idx) => func_ids[idx].as_deref().unwrap_or(""),
            None => {
                fallback_id = f.symbol.id();
                &fallback_id
            }
        };
        // Never less than its own time: the stacks are a capped list and can miss a light one.
        let own = charged.get(id_str).copied().unwrap_or(0.0).max(f.self_s).min(f.total_s.max(f.self_s));
        let symbol = lookup.find_with_id(id_str).filter(|(_, _, s)| s.is_callable());
        let mut pure = false;
        let slot = func_idx.and_then(|idx| neighbor_slot[idx]);
        let callees = slot.map_or(&[][..], |s| &neighbor_data[s].callees);
        let lines = lines(p, f, symbol.map(|(_, _, s)| s), callees, &mut func_ids);
        if let Some((sym_id, file, s)) = symbol {
            let labels = lookup.labels(sym_id, s);
            pure = sampled && !quick && labels.is_empty();
            let nearby = slot.map_or_else(Neighbors::default, |s| std::mem::take(&mut neighbor_data[s]));
            let patterns: Vec<_> =
                s.smells.iter().take(10).map(|smell| json!({"kind":smell.kind,"line":smell.line})).collect();
            let params: Vec<_> = s.params.iter().map(|param| &param.name).filter(|name| label(name)).take(16).collect();
            let imports: Vec<_> = file
                .imports
                .iter()
                .filter(|import| {
                    !fa_graph::is_fact_import(import)
                        && import.module.len() <= 160
                        && !import.module.is_empty()
                        && import
                            .module
                            .strip_prefix("node:")
                            .unwrap_or(&import.module)
                            .chars()
                            .all(|c| c.is_alphanumeric() || "_/.@-#".contains(c))
                })
                .take(10)
                .map(|import| json!({"module":import.module,"file":import.resolved}))
                .collect();
            let mut io: Vec<_> = io_by_sym
                .get(&(f.symbol.file.as_str(), f.symbol.name.as_str()))
                .map(|indices| indices.iter().map(|&idx| &p.io[idx]).collect())
                .unwrap_or_default();
            io.sort_by(|a, b| b.total_s.total_cmp(&a.total_s));
            let io: Vec<_> = io
                .into_iter()
                .take(6)
                .map(|op| {
                    let mut row = json!({"kind": op.kind, "line": op.site_line, "count": op.count,
                       "seconds": op.total_s, "distinct": op.distinct});
                    if let Some(command) = children::command(op, root) {
                        row["command"] = json!(command);
                    }
                    row
                })
                .collect();
            let (bytes, count) =
                allocs_by_sym.get(&(f.symbol.file.as_str(), f.symbol.name.as_str())).copied().unwrap_or((0, 0));
            let key = match func_idx {
                Some(idx) => func_ids[idx].get_or_insert_with(|| f.symbol.id()).clone(),
                None => f.symbol.id(),
            };
            links.insert(
                key,
                json!({
                    "endLine":s.end_line,"parameters":params,"async":s.is_async,"generator":s.is_generator,
                    "effects":labels,"patterns":patterns,"imports":imports,"sites":sites(s, &lines),
                    "callers":top(nearby.callers),"callees":top(nearby.callees),"io":io,
                    "allocation":(count>0 || bytes>0).then(||json!({"bytes":bytes,"count":count}))
                }),
            );
        }
        let mut row = json!({"symbol":f.symbol,"self":f.self_s,"total":f.total_s,"share":p.share(f.self_s),
           "charged":own,"calls":f.calls,"distinct":f.distinct_args,"pure":pure,"known":symbol.is_some(),
           "sampled":sampled,"lines":lines});
        if let Some(prefix) = f.input_prefix.filter(|prefix| prefix.valid_for(f.calls, f.distinct_args)) {
            row["inputPrefix"] = json!(prefix);
        }
        let waits = started.row(f);
        if !waits.is_empty() {
            row["waits"] = json!(waits);
        }
        rows.push(row);
    }
    (rows, links)
}

#[cfg(test)]
mod tests {
    use super::*;
    use fa_core::{
        graph::CallSite,
        profile::{AllocStat, Edge, IoGroup, IoKind, Stack},
    };

    fn cycle(files: usize) -> Graph {
        let files = (0..files)
            .map(|i| {
                let name = "step".to_string();
                let calls = [1, 2, 1]
                    .map(|delta| CallSite {
                        resolved: Some(format!("m{}.py::step", (i + delta) % files)),
                        ..Default::default()
                    })
                    .to_vec();
                let mut effects = Effects::default();
                if i == 0 {
                    effects.writes_self.push("self.cache".into());
                    effects.mutates_params.push("items".into());
                }
                if i == 1 {
                    effects.reads_self.push("self.value".into());
                    effects.io.push("open".into());
                }
                if i == 2 {
                    effects.reads_global.push("table".into());
                    effects.writes_global.push("state".into());
                    effects.nondeterministic.push("clock".into());
                }
                FileIndex {
                    path: format!("m{i}.py"),
                    language: fa_core::Language::Python,
                    hash: String::new(),
                    lines: 5,
                    parse_errors: 0,
                    imports: vec![],
                    symbols: vec![Symbol { name, calls, effects, ..Default::default() }],
                }
            })
            .collect();
        Graph { files }
    }

    /// What `id` reaches, and the effects of it all, gathered the slow and plain way.
    fn plain(graph: &Graph, id: &str) -> (Vec<String>, Effects) {
        let (mut seen, mut all, mut at) = (vec![id.to_string()], Effects::default(), 0);
        while at < seen.len() {
            if let Some((_, symbol)) = graph.find(&seen[at]) {
                let found = symbol.effects.clone();
                all.io.extend(found.io);
                all.nondeterministic.extend(found.nondeterministic);
                all.writes_global.extend(found.writes_global);
                all.reads_global.extend(found.reads_global);
                if at == 0 {
                    all.mutates_params = found.mutates_params;
                    all.reads_self = found.reads_self;
                    all.writes_self = found.writes_self;
                }
                for to in symbol.calls.iter().filter_map(|call| call.resolved.clone()) {
                    if !seen.contains(&to) {
                        seen.push(to);
                    }
                }
            }
            at += 1;
        }
        for list in [&mut all.io, &mut all.nondeterministic, &mut all.writes_global, &mut all.reads_global] {
            list.sort();
            list.dedup();
        }
        (seen, all)
    }

    fn reference_labels(graph: &Graph, id: &str) -> Vec<&'static str> {
        effects(&plain(graph, id).1, true).into_iter().filter_map(|(name, present)| present.then_some(name)).collect()
    }

    #[test]
    fn effect_labels_match_graph_with_cycles_duplicates_and_missing_targets() {
        let mut graph = cycle(6);
        graph.files[0].symbols[0].calls.push(CallSite { resolved: Some("absent.py::x".into()), ..Default::default() });
        graph.files[3].symbols.push(Symbol { name: "step".into(), ..Default::default() });
        let mut lookup = Lookup::new(&graph);
        for file in &graph.files {
            let id = format!("{}::step", file.path);
            let (root_id, _, root) = lookup.find_with_id(&id).expect("step");
            let labels = lookup.labels(root_id, root);
            assert_eq!(labels, reference_labels(&graph, &id));
            if file.path == "m3.py" {
                assert_eq!(labels, ["io", "nondeterministic", "writes-global", "reads-global"]);
            }
        }
    }

    #[test]
    #[ignore = "local benchmark, run with --release --ignored --nocapture"]
    fn hot_dependency_benchmark() {
        let graph = cycle(1000);
        let ids = (0..32).map(|i| format!("m{i}.py::step")).collect::<Vec<_>>();
        let start = std::time::Instant::now();
        let reference: Vec<_> = ids.iter().map(|id| reference_labels(&graph, id)).collect();
        let before = start.elapsed();
        let start = std::time::Instant::now();
        let mut lookup = Lookup::new(&graph);
        let indexed: Vec<_> = ids
            .iter()
            .map(|id| {
                let (root_id, _, root) = lookup.find_with_id(id).expect("step");
                lookup.labels(root_id, root)
            })
            .collect();
        let after = start.elapsed();
        assert_eq!(reference, indexed);
        eprintln!("1000 mutually reachable modules, 32 hot roots. Original {before:?}, indexed {after:?}");
    }

    #[test]
    fn time_outside_the_project_is_charged_to_the_innermost_project_function_on_the_stack() {
        let project = |name: &str, self_s: f64, total_s: f64| FunctionStat {
            symbol: SymbolRef::new("app.js", name, 1),
            self_s,
            total_s,
            ..Default::default()
        };
        let outside = |origin: Origin, name: &str| FunctionStat {
            origin,
            symbol: SymbolRef::new("<built-in>", name, 0),
            ..Default::default()
        };
        // main -> load -> JSON.parse, main -> sort (a library) -> compare (project again), and
        // start-up with no project frame at all.
        let profile = Profile {
            functions: vec![
                project("main", 0.01, 1.0),
                project("load", 0.02, 0.32),
                outside(Origin::Runtime, "parse"),
                outside(Origin::Library("lodash".into()), "sortBy"),
                project("compare", 0.2, 0.2),
                outside(Origin::Runtime, "(program)"),
            ],
            stacks: vec![
                Stack { frames: vec![0], self_s: 0.01 },
                Stack { frames: vec![0, 1], self_s: 0.02 },
                Stack { frames: vec![0, 1, 2], self_s: 0.3 },
                Stack { frames: vec![0, 3], self_s: 0.4 },
                Stack { frames: vec![0, 3, 4], self_s: 0.2 },
                Stack { frames: vec![5], self_s: 0.07 },
                Stack { frames: vec![0, 9], self_s: 0.0 },
            ],
            ..Default::default()
        };
        let (rows, _) = describe(&profile, &Graph { files: vec![] }, true, &[], &Children::default(), Path::new("."));
        let charged =
            |name: &str| rows.iter().find(|row| row["symbol"]["name"] == name).unwrap()["charged"].as_f64().unwrap();
        let near = |a: f64, b: f64| (a - b).abs() < 1e-9;
        // The library's own time is main's, the callback's is the callback's.
        assert!(near(charged("main"), 0.41), "{}", charged("main"));
        assert!(near(charged("load"), 0.32), "{}", charged("load"));
        assert!(near(charged("compare"), 0.2), "{}", charged("compare"));
        // No time is counted twice: together they are every stack that has a project frame.
        assert!(near(charged("main") + charged("load") + charged("compare"), 0.93));
        // A profile whose stacks were cut never charges less than the function's own time.
        let cut = Profile { stacks: vec![], ..profile };
        let (rows, _) = describe(&cut, &Graph { files: vec![] }, true, &[], &Children::default(), Path::new("."));
        assert_eq!(rows.iter().find(|row| row["symbol"]["name"] == "compare").unwrap()["charged"], 0.2);
    }

    #[test]
    fn the_calls_on_the_lines_the_time_goes_to_are_kept() {
        let call = |callee: &str, line: u32| CallSite { callee: callee.into(), line, ..Default::default() };
        let mut calls: Vec<_> =
            (1..=8).map(|i| CallSite { resolved: Some("a.go::x".into()), ..call("x", i) }).collect();
        calls.extend([call("os.ReadFile", 20), call("fs::read", 20), call("log.Print", 21)]);
        let symbol = Symbol { calls, ..Default::default() };
        let names = |lines: &[Value]| {
            sites(&symbol, lines).iter().map(|row| row["name"].as_str().unwrap().to_string()).collect::<Vec<_>>()
        };
        assert_eq!(names(&[]), ["x"; 8]);
        assert_eq!(names(&[json!([20, 0.4])])[8..], ["os.ReadFile", "fs::read"]);
    }

    #[test]
    fn a_caller_with_no_line_of_its_own_names_the_line_of_the_call_its_time_goes_to() {
        let symbol = |name: &str, line: u32, calls: Vec<CallSite>| Symbol {
            name: name.into(),
            line,
            end_line: line + 4,
            calls,
            ..Default::default()
        };
        let call = CallSite { line: 3, resolved: Some("app.js::find".into()), ..Default::default() };
        let graph = Graph {
            files: vec![FileIndex {
                path: "app.js".into(),
                language: fa_core::Language::JavaScript,
                hash: String::new(),
                lines: 12,
                parse_errors: 0,
                symbols: vec![symbol("work", 1, vec![call]), symbol("find", 7, vec![])],
                imports: vec![],
            }],
        };
        let lines = |own: f64| {
            let function = |name: &str, line: u32, self_s: f64, total_s: f64| FunctionStat {
                symbol: SymbolRef::new("app.js", name, line),
                self_s,
                total_s,
                ..Default::default()
            };
            let profile = Profile {
                sample: fa_core::profile::RunSample { wall_s: 1.0, ..Default::default() },
                functions: vec![function("work", 1, own, own + 0.25), function("find", 7, 0.25, 0.25)],
                edges: vec![Edge { caller: 0, callee: 1, total_s: 0.25, calls: None }],
                ..Default::default()
            };
            let (rows, _) = describe(&profile, &graph, true, &[], &Children::default(), Path::new("."));
            rows.into_iter().find(|row| row["symbol"]["name"] == "work").unwrap()["lines"].clone()
        };
        assert_eq!(lines(0.01), json!([[3, 0.25]]));
        // Most of the time is its own and on no known line: the call is not where to look.
        assert_eq!(lines(0.5), json!([]));
    }

    #[test]
    fn input_prefix_reaches_only_its_hot_row_and_never_changes_full_counts() {
        use fa_core::protocol::ProbeReport;
        use fa_measure::profile::{ProfileMeta, assemble};

        let sampled: ProbeReport = serde_json::from_value(json!({"functions": [
            {"project":true,"file":"app.js","name":"other","line":2,"self_s":0.1,"total_s":0.1},
            {"project":true,"file":"app.js","name":"parse","line":1,"self_s":0.9,"total_s":0.9}
        ]}))
        .unwrap();
        let census: ProbeReport = serde_json::from_value(json!({"functions": [
            {"project":true,"file":"app.js","name":"parse","line":1,"calls":240,"input_prefix":{"calls":64,"distinct":3}},
            {"project":true,"file":"app.js","name":"other","line":2,"calls":80,"distinct_args":7}
        ]})).unwrap();
        let profile = assemble(&[sampled], &[census], None, ProfileMeta::default());
        let saved = serde_json::to_string(&profile).unwrap();
        let restored: Profile = serde_json::from_str(&saved).unwrap();
        let (rows, _) = describe(&restored, &Graph::default(), false, &[], &Children::default(), Path::new("."));
        assert_eq!(rows[0]["symbol"]["name"], "parse");
        assert_eq!(rows[0]["inputPrefix"], json!({"calls":64,"distinct":3}));
        assert_eq!(rows[0]["calls"], 240);
        assert!(rows[0]["distinct"].is_null());
        assert_eq!(rows[1]["distinct"], 7);
        assert!(rows[1].get("inputPrefix").is_none());
    }

    #[test]
    fn only_observed_project_edges_and_aggregates_are_kept() {
        let a = SymbolRef::new("x.ts", "outer", 1);
        let b = SymbolRef::new("x.ts", "inner", 2);
        let graph = Graph {
            files: vec![FileIndex {
                path: "x.ts".into(),
                language: fa_core::Language::TypeScript,
                hash: String::new(),
                lines: 3,
                parse_errors: 0,
                symbols: vec![
                    Symbol { name: "outer".into(), ..Default::default() },
                    Symbol { name: "inner".into(), ..Default::default() },
                ],
                imports: vec![],
            }],
        };
        let profile = Profile {
            functions: vec![
                FunctionStat { symbol: a, ..Default::default() },
                FunctionStat { symbol: b.clone(), ..Default::default() },
                FunctionStat {
                    origin: Origin::Runtime,
                    symbol: SymbolRef::new("internal", "ignored", 1),
                    ..Default::default()
                },
            ],
            edges: vec![
                Edge { caller: 0, callee: 1, total_s: 0.1, calls: None },
                Edge { caller: 2, callee: 1, total_s: 0.5, calls: None },
                Edge { caller: 8, callee: 1, ..Default::default() },
            ],
            io: vec![IoGroup {
                kind: IoKind::Sql,
                key: "hidden-key".into(),
                sample: Some("hidden-sample".into()),
                site: Some(b.clone()),
                count: 7,
                ..Default::default()
            }],
            allocs: vec![AllocStat { symbol: b.clone(), bytes: 123, count: 3 }],
            ..Default::default()
        };
        let (quick, links) = describe(&profile, &graph, true, &[], &Children::default(), Path::new("."));
        assert!(quick.iter().all(|row| row["pure"] == false));
        let inside = &links[&b.id()];
        assert_eq!(inside["callers"].as_array().unwrap().len(), 1);
        assert_eq!(inside["callers"][0]["symbol"]["name"], "outer");
        assert_eq!(inside["io"][0]["count"], 7);
        assert_eq!(inside["allocation"]["bytes"], 123);
        assert!(!inside.to_string().contains("hidden"));
        let counted = Profile {
            functions: vec![FunctionStat {
                symbol: b.clone(),
                origin: Origin::Project,
                calls: Some(2),
                ..Default::default()
            }],
            ..Default::default()
        };
        let (rows, _) = describe(&counted, &graph, false, &[], &Children::default(), Path::new("."));
        assert_eq!(rows[0]["calls"], 2);
        assert_eq!(rows[0]["sampled"], false);
        assert_eq!(rows[0]["pure"], false);
        let only_waits = Profile { io: profile.io.clone(), ..Default::default() };
        let (rows, links) =
            describe(&only_waits, &graph, false, &[b.clone(), b.clone()], &Children::default(), Path::new("."));
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["sampled"], false);
        assert_eq!(rows[0]["pure"], false);
        assert_eq!(links[&b.id()]["io"][0]["count"], 7);
    }

    #[test]
    fn lookup_labels_match_reference_across_random_sccs_cross_edges_and_direct_effects() {
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut next_u64 = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for case in 0..80usize {
            let n_files = 12 + (case % 18);
            let mut files = Vec::with_capacity(n_files);
            for i in 0..n_files {
                let mut calls = Vec::new();
                let edges = 1 + usize::try_from(next_u64() % 4).unwrap_or(0);
                for _ in 0..edges {
                    let pick = next_u64() % 10;
                    let resolved = if pick == 0 {
                        Some("missing.py::ghost".to_string())
                    } else if pick == 1 {
                        Some(format!("m{i}.py::step"))
                    } else {
                        let target = usize::try_from(next_u64()).unwrap_or(0) % (n_files + 2);
                        Some(format!("m{target}.py::step"))
                    };
                    calls.push(CallSite { resolved, ..Default::default() });
                }
                let mut e = Effects::default();
                if next_u64().is_multiple_of(5) {
                    e.io.push("read".into());
                }
                if next_u64().is_multiple_of(5) {
                    e.nondeterministic.push("clock".into());
                }
                if next_u64().is_multiple_of(5) {
                    e.writes_global.push("g".into());
                }
                if next_u64().is_multiple_of(5) {
                    e.reads_global.push("r".into());
                }
                if next_u64().is_multiple_of(3) {
                    e.mutates_params.push("p".into());
                }
                if next_u64().is_multiple_of(3) {
                    e.reads_self.push("self.a".into());
                }
                if next_u64().is_multiple_of(3) {
                    e.writes_self.push("self.b".into());
                }
                let mut symbols = vec![Symbol { name: "step".into(), calls, effects: e, ..Default::default() }];
                if i % 4 == 0 {
                    // Duplicate symbol name in the same file: first match must win.
                    symbols.push(Symbol {
                        name: "step".into(),
                        effects: Effects {
                            io: vec!["shadowed".into()],
                            writes_global: vec!["shadowed".into()],
                            ..Default::default()
                        },
                        ..Default::default()
                    });
                }
                files.push(FileIndex {
                    path: format!("m{i}.py"),
                    language: fa_core::Language::Python,
                    hash: String::new(),
                    lines: 10,
                    parse_errors: 0,
                    imports: vec![],
                    symbols,
                });
            }
            let graph = Graph { files };
            let mut lookup = Lookup::new(&graph);
            for i in 0..n_files {
                let id = format!("m{i}.py::step");
                let (root_id, _, root) = lookup.find_with_id(&id).expect("step");
                let got = lookup.labels(root_id, root);
                let expected = reference_labels(&graph, &id);
                assert_eq!(got, expected, "case {case} node m{i}.py::step");
            }
        }
    }

    #[test]
    fn valid_callee_label_matches_replace_for_edge_cases() {
        let long119 = "a".repeat(119);
        let long120 = "a".repeat(120);
        let unicode60 = "é".repeat(60); // 60 chars, 120 bytes
        let unicode61 = "é".repeat(61); // 61 chars, 122 bytes
        for s in [
            "",
            ":",
            "::",
            ":::",
            "a::",
            "a:::",
            "a::b::c",
            "a b",
            "foo.bar",
            &long119,
            &long120,
            &format!("{long119}::"),
            &format!("{long120}::"),
            &format!("{long119}:"),
            &unicode60,
            &unicode61,
        ] {
            assert_eq!(valid_callee_label(s), label(&s.replace("::", ".")), "callee={s:?}");
        }
    }

    #[test]
    fn charged_skips_thread_waits_and_tracks_program_waits_across_many_stacks() {
        let profile = Profile {
            functions: vec![
                FunctionStat {
                    symbol: SymbolRef::new("a.py", "caller", 1),
                    origin: Origin::Project,
                    self_s: 0.0,
                    total_s: 1.0,
                    ..Default::default()
                },
                FunctionStat {
                    origin: Origin::Runtime,
                    symbol: SymbolRef::new("/usr/lib/python3/threading.py", "wait", 1),
                    ..Default::default()
                },
                FunctionStat {
                    origin: Origin::Runtime,
                    symbol: SymbolRef::new("node:child_process", "spawn", 1),
                    ..Default::default()
                },
            ],
            stacks: vec![
                Stack { frames: vec![0, 1], self_s: 0.4 },
                Stack { frames: vec![0, 2], self_s: 0.3 },
                Stack { frames: vec![0, 2], self_s: 0.2 },
                Stack { frames: vec![99], self_s: 0.1 },
            ],
            ..Default::default()
        };
        let mut ids = vec![None; profile.functions.len()];
        let totals = charged(&profile, &Children::default(), &mut ids);
        assert!((totals["a.py::caller"] - 0.5).abs() < 1e-9, "{totals:?}");
    }
}
