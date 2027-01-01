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
use std::path::Path;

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
/// function reaches it. First match wins, as in Graph::find.
struct Lookup<'g> {
    files: HashMap<&'g str, &'g FileIndex>,
    symbols: HashMap<&'g str, HashMap<&'g str, &'g Symbol>>,
}

impl<'g> Lookup<'g> {
    fn new(graph: &'g Graph) -> Self {
        let mut files = HashMap::with_capacity(graph.files.len());
        for file in &graph.files {
            files.entry(file.path.as_str()).or_insert(file);
        }
        Self { files, symbols: HashMap::new() }
    }

    fn find(&mut self, id: &str) -> Option<(&'g FileIndex, &'g Symbol)> {
        let (path, name) = id.split_once("::")?;
        let file = *self.files.get(path)?;
        let symbols = self.symbols.entry(&file.path).or_insert_with(|| {
            let mut names = HashMap::with_capacity(file.symbols.len());
            for s in &file.symbols {
                names.entry(s.name.as_str()).or_insert(s);
            }
            names
        });
        Some((file, *symbols.get(name)?))
    }

    /// Graph::deep_effects projected to labels. Only the root's parameter
    /// and receiver effects apply. Never copy or sort the evidence strings.
    fn labels(&mut self, id: &str, root: &'g Symbol) -> Vec<&'static str> {
        let mut flags = effects(&root.effects, true);
        let mut seen = HashSet::from([id]);
        let mut pending = vec![root];
        while let Some(node) = pending.pop() {
            for target in node.calls.iter().filter_map(|c| c.resolved.as_deref()) {
                if seen.insert(target)
                    && let Some((_, child)) = self.find(target)
                {
                    for ((_, present), (_, inherited)) in flags.iter_mut().zip(effects(&child.effects, false)) {
                        *present |= inherited;
                    }
                    pending.push(child);
                }
            }
        }
        flags.into_iter().filter_map(|(name, present)| present.then_some(name)).collect()
    }
}

fn label(name: &str) -> bool {
    !name.is_empty() && name.len() <= 120 && name.chars().all(|c| c.is_alphanumeric() || "_$.".contains(c))
}

/// The calls of a function a report reads: the first eight for what they say about its shape, and those
/// on the lines its time goes to, which the advice about such a line names.
fn sites(s: &Symbol, lines: &[Value]) -> Vec<Value> {
    let hot = |line: u32| lines.iter().any(|row| row[0] == line);
    let mut calls: Vec<_> = s.calls.iter().filter(|c| label(&c.callee.replace("::", "."))).collect();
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
fn lines(p: &Profile, f: &FunctionStat, symbol: Option<&Symbol>, callees: &[(f64, usize)]) -> Vec<Value> {
    let mut spent = f.lines.clone();
    let unplaced = spent.is_empty();
    let script = matches!(
        fa_core::Language::from_path(&f.symbol.file),
        Some(fa_core::Language::JavaScript | fa_core::Language::TypeScript)
    );
    for (seconds, callee) in callees.iter().filter(|_| script) {
        let id = p.functions[*callee].symbol.id();
        let mut at = symbol.into_iter().flat_map(|s| &s.calls).filter(|c| c.resolved.as_deref() == Some(id.as_str()));
        if let (Some(call), None) = (at.next(), at.next()) {
            *spent.entry(call.line).or_default() += seconds;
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
fn charged(p: &Profile, started: &Children) -> HashMap<String, f64> {
    let mut seconds = HashMap::<String, f64>::new();
    let mut waited = HashMap::<usize, f64>::new();
    for stack in &p.stacks {
        let mut wait = None;
        let owner = stack.frames.iter().rev().filter_map(|&i| Some((i as usize, p.functions.get(i as usize)?))).find(
            |(_, f)| {
                wait = wait.or(children::waits(f));
                f.origin == Origin::Project
            },
        );
        let Some((i, f)) = owner else { continue };
        if matches!(wait, Some(Waits::Thread | Waits::Loop)) {
            continue;
        }
        *seconds.entry(f.symbol.id()).or_default() += stack.self_s;
        if wait == Some(Waits::Program) {
            *waited.entry(i).or_default() += stack.self_s;
        }
    }
    for (i, wait) in waited {
        let f = &p.functions[i];
        *seconds.entry(f.symbol.id()).or_default() -= started.accounted(f, wait);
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
    let mut neighbors = HashMap::<String, Neighbors>::new();
    for edge in &p.edges {
        let i = edge.caller as usize;
        let j = edge.callee as usize;
        let (Some(a), Some(b)) = (p.functions.get(i), p.functions.get(j)) else { continue };
        if a.origin != Origin::Project || b.origin != Origin::Project || edge.total_s <= 0.0 {
            continue;
        }
        neighbors.entry(a.symbol.id()).or_default().callees.push((edge.total_s, j));
        neighbors.entry(b.symbol.id()).or_default().callers.push((edge.total_s, i));
    }
    let top = |mut edges: Vec<(f64, usize)>| {
        edges.sort_by(|a, b| b.0.total_cmp(&a.0));
        edges
            .into_iter()
            .take(5)
            .map(|(seconds, i)| json!({"symbol":p.functions[i].symbol,"seconds":seconds}))
            .collect::<Vec<_>>()
    };
    let charged = charged(p, started);
    let mut hot = p.project_functions();
    hot.sort_by(|a, b| b.self_s.total_cmp(&a.self_s));
    hot.truncate(160);
    // Waiting functions can have no CPU samples at all. Preserve a diagnosed
    // site even when it falls below the CPU list or was never on a sampled stack.
    let mut seen: HashSet<_> = hot.iter().map(|f| f.symbol.id()).collect();
    let mut waiting = Vec::new();
    let starts: Vec<SymbolRef> = started.sites(p.wall()).map(|(file, name)| SymbolRef::new(file, name, 0)).collect();
    for site in wait_sites.iter().chain(&starts) {
        let id = site.id();
        if !seen.insert(id.clone()) {
            continue;
        }
        if let Some(f) = p.function(&id).filter(|f| f.origin == Origin::Project) {
            hot.push(f);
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
    let mut links = BTreeMap::new();
    let mut rows = Vec::new();
    for (f, sampled) in hot.into_iter().map(|f| (f, true)).chain(waiting.iter().map(|f| (f, false))) {
        // A census confirms execution, not CPU time or purity.
        let sampled = sampled && (f.self_s > 0.0 || f.total_s > 0.0 || f.calls.unwrap_or(0) == 0);
        let id = f.symbol.id();
        // Never less than its own time: the stacks are a capped list and can miss a light one.
        let own = charged.get(&id).copied().unwrap_or(0.0).max(f.self_s).min(f.total_s.max(f.self_s));
        let symbol = lookup.find(&id).filter(|(_, s)| s.is_callable());
        let mut pure = false;
        let callees = neighbors.get(&id).map_or(&[][..], |n| &n.callees);
        let lines = lines(p, f, symbol.map(|(_, s)| s), callees);
        if let Some((file, s)) = symbol {
            let labels = lookup.labels(&id, s);
            pure = sampled && !quick && labels.is_empty();
            let nearby = neighbors.remove(&id).unwrap_or_default();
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
            let mut io: Vec<_> =
                p.io.iter()
                    .filter(|op| {
                        op.site.as_ref().is_some_and(|site| site.file == f.symbol.file && site.name == f.symbol.name)
                    })
                    .collect();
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
            let mut bytes = 0u64;
            let mut count = 0u64;
            for a in &p.allocs {
                if a.symbol.file == f.symbol.file && a.symbol.name == f.symbol.name {
                    bytes = bytes.saturating_add(a.bytes);
                    count = count.saturating_add(a.count);
                }
            }
            links.insert(
                id,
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
            let (_, root) = lookup.find(&id).expect("step");
            let labels = lookup.labels(&id, root);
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
                let (_, root) = lookup.find(id).expect("step");
                lookup.labels(id, root)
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
}
