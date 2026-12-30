use super::*;
use crate::testkit::{Sandbox, graph, need_python, py, read_in, report_with, write_in};
use fa_core::config::Config;
use fa_core::graph::{CallSite, Symbol, SymbolKind};
use fa_core::progress::Recorded;
use fa_core::protocol::{ProbeAlloc, ProbeFunction, ProbeImport, ProbeIo};
use fa_core::{Fault, NoProgress};
use serde_json::json;

// ------------------------------------------------------------------ hand-made reports

fn pf(file: &str, name: &str, line: u32, self_s: f64, total_s: f64) -> ProbeFunction {
    ProbeFunction {
        file: file.into(),
        name: name.into(),
        line,
        project: true,
        self_s,
        total_s,
        ..ProbeFunction::default()
    }
}

fn lib(file: &str, name: &str, line: u32, package: Option<&str>, self_s: f64) -> ProbeFunction {
    ProbeFunction {
        file: file.into(),
        name: name.into(),
        line,
        project: false,
        package: package.map(str::to_string),
        self_s,
        total_s: self_s,
        ..ProbeFunction::default()
    }
}

fn probe_pf(self_s: f64) -> ProbeFunction {
    ProbeFunction {
        file: PROBE_FILE.into(),
        name: PROBE_NAME.into(),
        line: 0,
        project: false,
        self_s,
        total_s: self_s,
        ..ProbeFunction::default()
    }
}

fn report(functions: Vec<ProbeFunction>) -> ProbeReport {
    ProbeReport { functions, interval_s: 0.002, ..ProbeReport::default() }
}

fn meta(wall_s: f64, clean: Option<f64>) -> ProfileMeta {
    ProfileMeta {
        id: "mabc".into(),
        workload: "main".into(),
        commit: Some("deadbeef".into()),
        dirty: true,
        started_ms: 42,
        sample: RunSample { wall_s, ..RunSample::default() },
        clean_wall_s: clean,
    }
}

fn stack(frames: &[u32], self_s: f64) -> Stack {
    Stack { frames: frames.to_vec(), self_s }
}

fn names(profile: &Profile) -> Vec<String> {
    profile.functions.iter().map(|f| f.symbol.id()).collect()
}

#[test]
fn functions_are_merged_across_processes_by_file_and_name_for_project_code() {
    let g = graph("app.py", &[("main", 2, 20)]);
    let a = report(vec![
        pf("app.py", "main", 3, 1.0, 3.0),
        lib("yaml/loader.py", "parse", 10, Some("yaml"), 0.5),
        lib("<built-in>", "len", 0, None, 0.1),
    ]);
    let b = report(vec![
        pf("app.py", "main", 5, 2.0, 4.0),
        lib("yaml/loader.py", "parse", 11, Some("yaml"), 0.25),
        lib("yaml/loader.py", "parse", 10, Some("yaml"), 0.5),
        lib("<built-in>", "len", 0, None, 0.2),
    ]);
    let p = assemble(&[a, b], &[], Some(&g), meta(5.0, None));

    assert_eq!(names(&p), ["app.py::main", "yaml/loader.py::parse", "<built-in>::len", "yaml/loader.py::parse"]);
    let main = &p.functions[0];
    assert_eq!((main.self_s, main.total_s, main.symbol.line), (3.0, 7.0, 2), "summed; the line is the map's");
    assert_eq!(main.origin, Origin::Project);
    assert_eq!((p.functions[1].self_s, p.functions[1].symbol.line), (1.0, 10), "same file, line and name: one");
    assert_eq!(p.functions[1].origin, Origin::Library("yaml".into()));
    assert_eq!((p.functions[3].symbol.line, p.functions[3].self_s), (11, 0.25), "another line: another function");
    assert_eq!(p.functions[2].origin, Origin::Runtime);
    assert!((p.functions[2].self_s - 0.3).abs() < 1e-12);
}

#[test]
fn project_names_follow_the_code_map() {
    let g = graph("app.py", &[("main", 2, 20), ("helper", 30, 40)]);
    let mut io = ProbeIo {
        kind: IoKind::Sql,
        key: "SELECT ?".into(),
        count: 3,
        total_s: 0.3,
        site_file: Some("app.py".into()),
        site_name: Some("main.<locals>.inner".into()),
        site_def_line: Some(7),
        site_line: Some(8),
        ..ProbeIo::default()
    };
    let r = ProbeReport {
        io: vec![io.clone()],
        allocs: vec![ProbeAlloc {
            file: "app.py".into(),
            line: 7,
            name: "main.<locals>.inner".into(),
            bytes: 10,
            count: 1,
        }],
        functions: vec![
            pf("app.py", "main", 9, 1.0, 1.0),
            pf("app.py", "main.<locals>.inner", 7, 0.5, 0.5),
            pf("app.py", "helper", 31, 0.25, 0.25),
            pf("other.py", "unknown", 5, 0.1, 0.1),
            pf("app.py", "stray", 99, 0.1, 0.1),
        ],
        ..ProbeReport::default()
    };
    io.site_name = Some("helper".into());
    io.site_def_line = Some(31);
    let r2 = ProbeReport { io: vec![io], ..ProbeReport::default() };
    let p = assemble(&[r, r2], &[], Some(&g), meta(1.0, None));

    assert_eq!(names(&p), ["app.py::main", "app.py::helper", "other.py::unknown", "app.py::stray"]);
    assert_eq!(p.functions[0].self_s, 1.5, "the inner function became its enclosing symbol");
    assert_eq!(p.functions[1].symbol.line, 30);
    assert_eq!(p.functions[2].symbol.line, 5, "a file the map does not know keeps what the probe said");
    assert_eq!(p.functions[3].symbol.line, 99, "outside every symbol: unchanged");
    let sites: Vec<(String, u32)> =
        p.io.iter().map(|g| (g.site.as_ref().unwrap().id(), g.site.as_ref().unwrap().line)).collect();
    assert!(sites.contains(&("app.py::main".into(), 2)) && sites.contains(&("app.py::helper".into(), 30)), "{sites:?}");
    assert_eq!(p.io.len(), 2);
    assert_eq!(p.allocs[0].symbol.id(), "app.py::main");
}

#[test]
fn without_a_map_names_stay_as_the_probe_says() {
    let p = assemble(&[report(vec![pf("app.py", "main.<locals>.inner", 7, 1.0, 1.0)])], &[], None, meta(1.0, None));
    assert_eq!((p.functions[0].symbol.name.as_str(), p.functions[0].symbol.line), ("main.<locals>.inner", 7));
}

#[test]
fn the_probes_own_cost_is_taken_out_of_everything() {
    let mut r = report(vec![pf("app.py", "main", 1, 1.0, 1.5), probe_pf(0.4), pf("app.py", "work", 5, 0.5, 0.5)]);
    r.edges = vec![
        Edge { caller: 0, callee: 1, total_s: 0.4, calls: None },
        Edge { caller: 0, callee: 2, total_s: 0.5, calls: Some(3) },
        Edge { caller: 1, callee: 0, total_s: 0.1, calls: None },
    ];
    r.stacks =
        vec![stack(&[0], 0.6), stack(&[0, 1], 0.3), stack(&[1], 0.1), stack(&[0, 1, 2], 0.2), stack(&[0, 2], 0.5)];
    let p = assemble(&[r], &[], None, meta(2.0, None));

    assert_eq!(names(&p), ["app.py::main", "app.py::work"]);
    assert_eq!(p.edges, [Edge { caller: 0, callee: 1, total_s: 0.5, calls: Some(3) }]);
    assert_eq!(p.stacks.len(), 2, "the stacks that end in the probe are gone: {:?}", p.stacks);
    assert_eq!(p.stacks[0].frames, [0, 1]);
    assert!((p.stacks[0].self_s - 0.7).abs() < 1e-12, "the two that end in work are one: {}", p.stacks[0].self_s);
    assert_eq!(p.stacks[1], stack(&[0], 0.6));
}

#[test]
fn time_in_the_probe_is_subtracted_from_the_wall_time_but_never_below_the_clean_time() {
    let probed = |wall: f64, clean: Option<f64>, cost: f64| {
        let r = report(vec![pf("a.py", "f", 1, 0.1, 0.1), probe_pf(cost)]);
        assemble(&[r], &[], None, meta(wall, clean))
    };
    assert!((probed(2.0, None, 0.4).sample.wall_s - 1.6).abs() < 1e-12);
    assert!((probed(2.0, Some(1.9), 0.4).sample.wall_s - 1.9).abs() < 1e-12, "not below the clean run");
    assert!((probed(2.0, Some(1.0), 0.4).sample.wall_s - 1.6).abs() < 1e-12);
    assert_eq!(probed(1.0, Some(1.2), 0.1).sample.wall_s, 1.0, "never raised above what was measured");
    assert_eq!(probed(0.3, None, 0.4).sample.wall_s, 0.0, "never negative");
    // The probe also takes time before it starts to watch and after it stops.
    let wall = |watched_s: f64, clean| {
        let r = ProbeReport { watched_s, ..report(vec![pf("a.py", "f", 1, 0.1, 0.1)]) };
        assemble(&[r], &[], None, meta(2.0, clean)).sample.wall_s
    };
    assert_eq!(wall(1.2, Some(1.0)), 1.2, "slower under the probe");
    assert_eq!(wall(0.9, Some(1.0)), 1.0, "the rest is the start of the runtime");
    assert_eq!(wall(1.2, Some(3.0)), 2.0, "a slow clean run adds nothing");
    assert_eq!(wall(1.2, None), 2.0);
    // The process that was started knows how long it ran, whatever another run took.
    let r = ProbeReport { watched_s: 1.0, ran_s: Some(1.1), ..report(vec![pf("a.py", "f", 1, 1.0, 1.0)]) };
    assert_eq!(assemble(&[r], &[], None, meta(2.0, Some(1.8))).sample.wall_s, 1.1);
    assert!(probed(2.0, None, 0.4).notes.iter().any(|n| n.contains("20%")), "{:?}", probed(2.0, None, 0.4).notes);
    assert!(probed(2.0, None, 0.05).notes.is_empty(), "a small cost is not worth a note");
}

#[test]
fn edges_and_stacks_follow_the_merged_function_list() {
    let a = ProbeReport {
        functions: vec![pf("m.py", "a", 1, 0.1, 0.5), pf("m.py", "b", 5, 0.2, 0.3)],
        edges: vec![Edge { caller: 0, callee: 1, total_s: 0.3, calls: Some(1) }],
        stacks: vec![stack(&[0, 1], 0.2), stack(&[0], 0.1)],
        ..ProbeReport::default()
    };
    // The same functions in the other order, and one more.
    let b = ProbeReport {
        functions: vec![pf("m.py", "b", 5, 0.2, 0.3), pf("m.py", "a", 1, 0.1, 0.5), pf("m.py", "c", 9, 0.4, 0.4)],
        edges: vec![
            Edge { caller: 1, callee: 0, total_s: 0.3, calls: Some(2) },
            Edge { caller: 1, callee: 2, total_s: 0.4, calls: None },
            Edge { caller: 7, callee: 0, total_s: 9.0, calls: None },
        ],
        stacks: vec![stack(&[1, 0], 0.2), stack(&[1, 2], 0.5), stack(&[], 3.0), stack(&[9], 3.0)],
        ..ProbeReport::default()
    };
    let p = assemble(&[a, b], &[], None, meta(1.0, None));

    assert_eq!(names(&p), ["m.py::a", "m.py::b", "m.py::c"]);
    assert_eq!(
        p.edges,
        [
            Edge { caller: 0, callee: 1, total_s: 0.6, calls: Some(3) },
            Edge { caller: 0, callee: 2, total_s: 0.4, calls: None },
        ]
    );
    assert_eq!(
        p.stacks,
        [stack(&[0, 2], 0.5), stack(&[0, 1], 0.4), stack(&[0], 0.1)],
        "re-indexed, merged, heaviest first"
    );
}

#[test]
fn identical_stacks_are_merged_heaviest_first_and_at_most_two_thousand_are_kept() {
    let functions: Vec<ProbeFunction> = (0..60).map(|i| pf("m.py", &format!("f{i}"), i + 1, 0.0, 0.0)).collect();
    let mut stacks = Vec::new();
    for i in 0..60_u32 {
        for j in 0..40_u32 {
            stacks.push(stack(&[i, j], 0.001 + f64::from(i * 40 + j) * 1e-6));
        }
    }
    let r = ProbeReport { functions, stacks, ..ProbeReport::default() };
    let twice = assemble(&[r.clone(), r], &[], None, meta(1.0, None));
    assert_eq!(twice.stacks.len(), 2000);
    assert!(twice.stacks.windows(2).all(|w| w[0].self_s >= w[1].self_s), "heaviest first");
    assert!((twice.stacks[0].self_s - 2.0 * (0.001 + 2399.0 * 1e-6)).abs() < 1e-12, "{}", twice.stacks[0].self_s);
}

#[test]
fn outside_calls_are_grouped_by_kind_key_and_the_line_that_made_them() {
    let io =
        |kind, key: &str, site: Option<(&str, &str)>, line: u32, count: u64, total_s: f64, distinct: u64| ProbeIo {
            kind,
            key: key.into(),
            count,
            total_s,
            site_file: site.map(|s| s.0.into()),
            site_name: site.map(|s| s.1.into()),
            site_def_line: site.map(|_| 10),
            site_line: Some(line),
            sample: Some(format!("{key} /* {count} */")),
            distinct: Some(distinct),
            ..ProbeIo::default()
        };
    let a = ProbeReport {
        io: vec![
            io(IoKind::Sql, "SELECT ?", Some(("app.py", "load")), 12, 100, 0.5, 90),
            io(IoKind::Sql, "SELECT ?", Some(("app.py", "load")), 14, 1, 0.01, 1),
            io(IoKind::Http, "GET http://x/y", None, 0, 2, 0.9, 2),
        ],
        ..ProbeReport::default()
    };
    let b = ProbeReport {
        io: vec![io(IoKind::Sql, "SELECT ?", Some(("app.py", "load")), 12, 50, 0.25, 40)],
        ..ProbeReport::default()
    };
    let p = assemble(&[a, b], &[], None, meta(1.0, None));

    assert_eq!(p.io.len(), 3);
    assert_eq!(p.io[0].kind, IoKind::Http, "the slowest group first");
    assert_eq!(p.io[0].site, None);
    let merged = p.io.iter().find(|g| g.site_line == Some(12)).unwrap();
    assert_eq!((merged.count, merged.total_s, merged.distinct), (150, 0.75, Some(130)));
    assert_eq!(merged.site, Some(SymbolRef::new("app.py", "load", 10)));
    assert_eq!(merged.sample.as_deref(), Some("SELECT ? /* 100 */"), "the first example");
    assert_eq!(p.io.iter().find(|g| g.site_line == Some(14)).unwrap().count, 1);
}

#[test]
fn child_pids_correlate_the_live_profile_without_entering_the_saved_profile() {
    let launch = |child_pids| ProbeIo {
        kind: IoKind::Subprocess,
        key: "work.exe".into(),
        count: 2,
        total_s: 0.2,
        child_pids,
        ..Default::default()
    };
    let reports = [
        ProbeReport { io: vec![launch(vec![0, 7, 7])], ..Default::default() },
        ProbeReport { io: vec![launch(vec![7, 8])], ..Default::default() },
    ];
    let profile = assemble(&reports, &[], None, meta(1.0, None));
    assert_eq!(profile.io.len(), 1);
    assert_eq!(profile.io[0].child_pids, vec![7, 8]);
    let archived = serde_json::to_value(&profile).unwrap();
    assert!(archived["io"][0].get("child_pids").is_none());
}

#[test]
fn imports_allocations_and_tests_are_merged_the_way_each_is_counted() {
    let import = |module: &str, project: bool, package: Option<&str>, total_s: f64, by: Option<&str>| ProbeImport {
        module: module.into(),
        project,
        package: package.map(str::to_string),
        self_s: total_s / 2.0,
        total_s,
        imported_by: by.map(str::to_string),
        ..ProbeImport::default()
    };
    let test = |id: &str, duration_s: f64, outcome: &str| TestStat {
        id: id.into(),
        file: Some("tests/t.py".into()),
        duration_s,
        outcome: outcome.into(),
    };
    let a = ProbeReport {
        imports: vec![import("numpy", false, Some("numpy"), 0.4, Some("app")), import("app", true, None, 0.1, None)],
        allocs: vec![ProbeAlloc { file: "app.py".into(), line: 3, name: "build".into(), bytes: 100, count: 2 }],
        tests: vec![test("t::a", 0.1, "passed"), test("t::b", 0.5, "failed")],
        ..ProbeReport::default()
    };
    let b = ProbeReport {
        imports: vec![
            import("numpy", false, Some("numpy"), 0.3, Some("other")),
            import("json", false, None, 0.01, None),
        ],
        allocs: vec![
            ProbeAlloc { file: "app.py".into(), line: 3, name: "build".into(), bytes: 50, count: 1 },
            ProbeAlloc { file: "app.py".into(), line: 9, name: "other".into(), bytes: 500, count: 1 },
        ],
        tests: vec![test("t::a", 0.3, "failed"), test("t::b", 0.2, "passed"), test("t::c", 0.0, "skipped")],
        ..ProbeReport::default()
    };
    let p = assemble(&[a, b], &[], None, meta(1.0, None));

    let modules: Vec<&str> = p.imports.iter().map(|i| i.module.as_str()).collect();
    assert_eq!(modules, ["numpy", "app", "json"], "slowest first");
    assert!(
        (p.imports[0].total_s - 0.7).abs() < 1e-12 && (p.imports[0].self_s - 0.35).abs() < 1e-12,
        "each process paid"
    );
    assert_eq!(
        (p.imports[0].origin.clone(), p.imports[0].imported_by.as_deref()),
        (Origin::Library("numpy".into()), Some("app"))
    );
    assert_eq!((p.imports[1].origin.clone(), p.imports[2].origin.clone()), (Origin::Project, Origin::Runtime));
    assert_eq!(
        p.allocs.iter().map(|a| (a.symbol.name.as_str(), a.bytes, a.count)).collect::<Vec<_>>(),
        [("other", 500, 1), ("build", 150, 3)]
    );
    let tests: Vec<(&str, f64, &str)> =
        p.tests.iter().map(|t| (t.id.as_str(), t.duration_s, t.outcome.as_str())).collect();
    assert_eq!(
        tests,
        [("t::a", 0.3, "failed"), ("t::b", 0.5, "failed"), ("t::c", 0.0, "skipped")],
        "the same id twice: the slower one"
    );
}

#[test]
fn a_counting_run_only_adds_calls_and_distinct_arguments() {
    let g = graph("app.py", &[("main", 1, 9), ("helper", 10, 19)]);
    let mut main = pf("app.py", "main", 1, 1.0, 2.0);
    main.calls = Some(5);
    let profile = ProbeReport {
        functions: vec![main, pf("app.py", "helper", 10, 0.5, 0.5)],
        edges: vec![Edge { caller: 0, callee: 1, total_s: 0.5, calls: None }],
        ..ProbeReport::default()
    };
    let counted = |name: &str, line: u32, calls: u64, distinct: u64| ProbeFunction {
        calls: Some(calls),
        distinct_args: Some(distinct),
        ..pf("app.py", name, line, 0.0, 0.0)
    };
    let census = ProbeReport {
        functions: vec![counted("helper", 11, 100, 7), counted("main", 1, 10, 4), counted("ghost", 30, 1, 1)],
        edges: vec![
            Edge { caller: 1, callee: 0, total_s: 0.0, calls: Some(100) },
            Edge { caller: 0, callee: 1, total_s: 0.0, calls: Some(5) },
            Edge { caller: 1, callee: 2, total_s: 0.0, calls: Some(5) },
        ],
        notes: vec!["census note".into()],
        ..ProbeReport::default()
    };
    let census2 = ProbeReport { functions: vec![counted("main", 1, 2, 1)], ..ProbeReport::default() };
    let p = assemble(&[profile], &[census, census2], Some(&g), meta(1.0, None));

    assert_eq!(names(&p), ["app.py::main", "app.py::helper"], "a function only the census saw is not added");
    assert_eq!(
        (p.functions[0].calls, p.functions[0].distinct_args),
        (Some(12), Some(5)),
        "the census wins over the profile and its runs add up"
    );
    assert_eq!((p.functions[1].calls, p.functions[1].distinct_args), (Some(100), Some(7)));
    assert_eq!((p.functions[0].self_s, p.functions[0].total_s), (1.0, 2.0), "times are the profile's");
    assert_eq!(p.edges[0].calls, Some(100));
    assert_eq!(p.processes, 1, "only profile reports are processes");
    assert!(p.notes.contains(&"census note".to_string()));
}

#[test]
fn incomplete_process_counts_are_not_recovered_by_merging_known_values() {
    let report = |count: u64, distinct: Option<u64>| ProbeReport {
        functions: vec![ProbeFunction {
            calls: Some(count),
            distinct_args: distinct,
            ..pf("app.py", "load", 1, 0.1, 0.1)
        }],
        io: vec![ProbeIo { kind: IoKind::Sql, key: "SELECT ?".into(), count, distinct, ..ProbeIo::default() }],
        ..ProbeReport::default()
    };
    for (count, distinct, expected) in [(0, None, Some(2)), (4, Some(3), Some(5)), (10_001, None, None)] {
        for reports in [[report(3, Some(2)), report(count, distinct)], [report(count, distinct), report(3, Some(2))]] {
            let p = assemble(&reports, &[], None, meta(1.0, None));
            let f = &p.functions[0];
            assert_eq!(p.io[0].count, 3 + count);
            assert_eq!(p.io[0].distinct, expected);
            assert_eq!((f.calls, f.distinct_args), (Some(3 + count), expected));
        }
    }
}

#[test]
fn an_incomplete_census_must_not_suggest_cache_hits_from_other_processes() {
    let profile = ProbeReport { functions: vec![pf("app.ts", "read", 1, 0.8, 1.0)], ..ProbeReport::default() };
    let census = |calls: u64, distinct_args: Option<u64>| ProbeReport {
        functions: vec![ProbeFunction { calls: Some(calls), distinct_args, ..pf("app.ts", "read", 1, 0.0, 0.0) }],
        ..ProbeReport::default()
    };
    for runs in [[census(3, Some(2)), census(100, None)], [census(100, None), census(3, Some(2))]] {
        let p = assemble(std::slice::from_ref(&profile), &runs, None, meta(1.0, None));
        assert_eq!((p.functions[0].calls, p.functions[0].distinct_args), (Some(103), None));
    }
}

#[test]
fn input_prefix_requires_one_exact_census_and_preserves_real_calls() {
    use fa_core::profile::InputPrefix;

    let profile = [report(vec![pf("app.py", "read", 1, 0.8, 1.0)])];
    let g = graph("app.py", &[("read", 1, 10)]);
    let prefix = InputPrefix { calls: 64, distinct: 2 };
    let hit = ProbeFunction { calls: Some(200), input_prefix: Some(prefix), ..pf("app.py", "read", 1, 0.0, 0.0) };
    let run = |hits: Vec<ProbeFunction>| {
        let census: Vec<_> = hits.into_iter().map(|f| report(vec![f])).collect();
        assemble(&profile, &census, Some(&g), meta(1.0, None)).functions.remove(0)
    };
    let f = run(vec![hit.clone()]);
    assert_eq!((f.calls, f.distinct_args, f.input_prefix), (Some(200), None, Some(prefix)));
    assert_eq!((f.self_s, f.total_s), (0.8, 1.0));
    for (calls, distinct) in [(63, 1), (64, 0), (64, 65), (200, 1), (201, 1)] {
        let bad = ProbeFunction { input_prefix: Some(InputPrefix { calls, distinct }), ..hit.clone() };
        let f = run(vec![bad]);
        assert_eq!((f.calls, f.distinct_args, f.input_prefix), (Some(200), None, None));
    }
    let full = ProbeFunction { distinct_args: Some(4), input_prefix: None, ..hit.clone() };
    for hits in [vec![hit.clone(), hit.clone()], vec![full.clone(), hit.clone()], vec![hit.clone(), full]] {
        let f = run(hits);
        assert_eq!((f.calls, f.distinct_args, f.input_prefix), (Some(400), None, None));
    }
    let inner = ProbeFunction { name: "read.inner".into(), line: 5, ..hit.clone() };
    let f = run(vec![inner]);
    assert_eq!((f.calls, f.input_prefix), (None, None));
    assert!(run(vec![ProbeFunction { line: 2, ..hit.clone() }]).input_prefix.is_none());
    let duplicate = graph("app.py", &[("read", 1, 10), ("read", 11, 20)]);
    let p = assemble(&profile, &[report(vec![hit])], Some(&duplicate), meta(1.0, None));
    assert!(p.functions[0].input_prefix.is_none());
}

#[test]
fn the_summary_fields_come_from_the_reports_and_the_run() {
    let r = |language, interval_s: f64, notes: &[&str]| ProbeReport {
        language,
        interval_s,
        notes: notes.iter().map(|n| (*n).to_string()).collect(),
        ..ProbeReport::default()
    };
    let p = assemble(
        &[
            r(Language::TypeScript, 0.0, &["slow clock", "a"]),
            r(Language::Python, 0.005, &["a"]),
            r(Language::Python, 0.01, &["b"]),
        ],
        &[],
        None,
        meta(1.0, Some(0.9)),
    );
    assert_eq!(p.processes, 3);
    assert_eq!(p.languages, [Language::Python, Language::TypeScript]);
    assert_eq!(p.interval_s, 0.005);
    assert_eq!(p.notes, ["slow clock", "a", "b"], "every note once");
    assert_eq!(
        (p.id.as_str(), p.workload.as_str(), p.commit.as_deref(), p.dirty, p.started_ms),
        ("mabc", "main", Some("deadbeef"), true, 42)
    );
    assert_eq!(p.clean_wall_s, Some(0.9));

    let empty = assemble(&[], &[], None, meta(1.0, None));
    assert_eq!((empty.processes, empty.functions.len()), (0, 0));
    assert!(empty.notes.iter().any(|n| n.contains("no process of a supported language reported")), "{:?}", empty.notes);
}

// ------------------------------------------------------------------ small pieces

#[test]
fn run_ids_are_base_36_and_medians_ignore_outliers() {
    assert_eq!((base36(0).as_str(), base36(35).as_str(), base36(36).as_str()), ("0", "z", "10"));
    for n in [1_700_000_000_000_u64, u64::MAX, 12_345] {
        assert_eq!(u64::from_str_radix(&base36(n), 36).unwrap(), n);
    }
    assert_eq!(median(&[]), None);
    assert_eq!(median(&[3.0]), Some(3.0));
    assert_eq!(median(&[9.0, 1.0, 2.0]), Some(2.0));
    assert_eq!(median(&[4.0, 1.0, 2.0, 100.0]), Some(3.0));
}

#[test]
fn the_census_watches_the_busiest_callable_project_functions_of_the_map() {
    let mut g = graph("app.py", &[("a", 1, 5), ("b", 6, 9), ("c", 10, 14), ("d", 15, 19)]);
    g.files[0].symbols.push(Symbol {
        name: "Klass".into(),
        kind: SymbolKind::Class,
        line: 20,
        end_line: 30,
        ..Symbol::default()
    });
    let function = |file: &str, name: &str, project: bool, total_s: f64| FunctionStat {
        symbol: SymbolRef::new(file, name, 1),
        origin: if project { Origin::Project } else { Origin::Runtime },
        total_s,
        ..FunctionStat::default()
    };
    let profile = Profile {
        functions: vec![
            function("app.py", "a", true, 1.0),
            function("app.py", "Klass", true, 5.0),
            function("other.py", "stray", true, 4.0),
            function("<built-in>", "len", false, 3.0),
            function("app.py", "b", true, 2.0),
            function("app.py", "c", true, 0.5),
        ],
        ..Profile::default()
    };
    let ids = |graph: Option<&Graph>, top: usize| {
        census_targets(&profile, graph, top).iter().map(SymbolRef::id).collect::<Vec<_>>()
    };
    assert_eq!(ids(Some(&g), 2), ["app.py::b", "app.py::a"]);
    assert_eq!(ids(Some(&g), 10), ["app.py::b", "app.py::a", "app.py::c"]);
    assert_eq!(ids(None, 3), ["app.py::Klass", "other.py::stray", "app.py::b"], "no map: every project function");
}

#[test]
fn memory_census_checks_only_unambiguous_sites_in_observed_modules_and_respects_the_cap() {
    let mut g = graph("data.py", &[("slow", 1, 2), ("fast", 3, 5), ("dup", 6, 8), ("dup", 10, 11), ("known", 12, 13)]);
    for symbol in &mut g.files[0].symbols {
        symbol.calls.push(CallSite {
            callee: if symbol.name == "slow" { "sorted" } else { "text.split" }.into(),
            ..Default::default()
        });
    }
    let mut hidden = g.files[0].clone();
    hidden.path = "not_loaded.py".into();
    g.files.push(hidden);
    let mut p = report(vec![pf("main.py", "<module>", 1, 1.0, 1.0)]);
    p.imports.push(ProbeImport { file: Some("data.py".into()), project: true, ..Default::default() });
    let profile = Profile {
        functions: vec![FunctionStat {
            symbol: SymbolRef::new("data.py", "known", 12),
            origin: Origin::Project,
            ..Default::default()
        }],
        ..Default::default()
    };
    let reports = [p];
    let targets = |n| memory_targets(&profile, &reports, Some(&g), n);
    assert!(memory_targets(&profile, &reports, None, 10).is_empty());
    assert!(targets(0).is_empty());
    assert_eq!(targets(1), [SymbolRef::new("data.py", "fast", 3)]);
    assert_eq!(targets(10), [SymbolRef::new("data.py", "fast", 3), SymbolRef::new("data.py", "slow", 1)]);
    g.files[0].parse_errors = 1;
    assert!(memory_targets(&profile, &reports, Some(&g), 10).is_empty());
}

#[test]
fn memory_census_needs_positive_exact_hits_and_does_not_invent_samples_or_input_diversity() {
    let mut profile = Profile::default();
    let targets = ["fast", "cold", "wrong", "other"].map(|name| SymbolRef::new("a.py", name, 2));
    let hit = |name, line, calls| ProbeFunction {
        calls: Some(calls),
        distinct_args: Some(1),
        ..pf("a.py", name, line, 5.0, 8.0)
    };
    let reports = [
        report(vec![
            hit("fast", 2, 4),
            hit("cold", 2, 0),
            hit("wrong", 3, 10),
            ProbeFunction { project: false, ..hit("other", 2, 9) },
            hit("outside", 2, 7),
        ]),
        report(vec![hit("fast", 2, 2)]),
    ];
    include_confirmed_calls(&mut profile, &reports, targets.to_vec());
    assert_eq!(profile.functions.len(), 1);
    let f = &profile.functions[0];
    assert_eq!(f.symbol, targets[0]);
    assert_eq!((f.calls, f.distinct_args, f.self_s, f.total_s), (Some(6), None, 0.0, 0.0));
    assert!(profile.edges.is_empty() && profile.stacks.is_empty());
    include_confirmed_calls(&mut profile, &reports, targets.to_vec());
    assert_eq!(profile.functions.len(), 1);
    assert_eq!(profile.functions[0].calls, Some(6));
}

#[test]
fn a_tree_is_dirty_when_something_besides_our_own_folder_changed() {
    let sandbox = Sandbox::new(&[("a.txt", "1")]);
    let (commit, dirty) = git_state(&sandbox.root);
    assert_eq!((commit, dirty), (Some(sandbox.git(&["rev-parse", "HEAD"])), false));
    write_in(&sandbox.root, ".fast/runs/x/stdout.txt", "ours");
    assert!(!git_state(&sandbox.root).1, "what fast-anything keeps under .fast does not count");
    write_in(&sandbox.root, "a.txt", "2");
    assert!(git_state(&sandbox.root).1);
    let outside = tempfile::tempdir().unwrap();
    assert_eq!(git_state(outside.path()), (None, false));
}

// ------------------------------------------------------------------ measuring for real

const APP_PY: &str = "import sys\nopen('runs.txt', 'a').write('x')\nprint('working')\nsys.exit(int(sys.argv[1]) if len(sys.argv) > 1 else 0)\n";

fn canned() -> serde_json::Value {
    let mut census = report_with(&[("app.py", "main", 1, 0.0, 0.0), ("app.py", "helper", 12, 0.0, 0.0)]);
    census["functions"][0]["calls"] = json!(10);
    census["functions"][0]["distinct_args"] = json!(4);
    census["functions"][1]["calls"] = json!(100);
    census["functions"][1]["distinct_args"] = json!(2);
    json!({
        "profile": {"report": report_with(&[
            ("app.py", "main", 1, 0.2, 1.0),
            ("app.py", "helper", 12, 0.5, 0.8),
            ("app.py", "third", 25, 0.1, 0.3),
            ("app.py", "Klass", 30, 0.1, 0.9),
            ("other.py", "stray", 4, 0.1, 0.7),
        ])},
        "census": {"report": census},
    })
}

fn app_graph() -> Graph {
    let mut g = graph("app.py", &[("main", 1, 10), ("helper", 12, 20), ("third", 25, 28)]);
    g.files[0].symbols.push(Symbol {
        name: "Klass".into(),
        kind: SymbolKind::Class,
        line: 30,
        end_line: 40,
        ..Symbol::default()
    });
    g
}

#[test]
fn measuring_runs_clean_runs_a_profile_run_and_a_census() {
    let python = need_python!();
    let sandbox = Sandbox::new(&[("app.py", APP_PY)]);
    let project = sandbox.project(Config::default(), canned());
    let mut workload = Workload::new("main", py(&python, "app.py", &[]));
    workload.warmup = 2;
    let opts = MeasureOptions { census_top: 2, ..MeasureOptions::default() };
    let progress = Recorded::default();
    let g = app_graph();

    let profile = measure(&project, &workload, &sandbox.root, Some(&g), &opts, &progress).unwrap();

    assert!(profile.id.starts_with('m') && profile.workload == "main");
    let dir = project.layout.run_dir(&profile.id);
    for sub in ["clean-1", "clean-2", "clean-3", "profile", "census"] {
        assert!(dir.join(sub).join("stdout.txt").is_file(), "{sub}");
    }
    assert!(!dir.join("clean-4").exists());
    assert_eq!(read_in(&sandbox.root, "runs.txt").len(), 2 + 3 + 1 + 1, "warm-ups, clean runs, profile, census");
    assert_eq!(profile.commit.as_deref(), Some(sandbox.git(&["rev-parse", "HEAD"]).as_str()));
    assert!(!profile.dirty);
    assert!(profile.clean_wall_s.is_some_and(|w| w > 0.0));
    assert!(profile.sample.wall_s > 0.0 && profile.sample.exit_code == Some(0));
    assert_eq!(profile.processes, 1);
    assert_eq!(profile.languages, [Language::Python]);

    // The census watched the two busiest callable project functions of the map...
    let spec: ProbeSpec = serde_json::from_str(&read_in(&dir.join("census"), "spec.json")).unwrap();
    assert_eq!(spec.mode, ProbeMode::Census);
    assert_eq!(spec.targets.iter().map(SymbolRef::id).collect::<Vec<_>>(), ["app.py::main", "app.py::helper"]);
    // (the class and the function the map does not know are left out) and its counts are in.
    let helper = profile.function("app.py::helper").unwrap();
    assert_eq!((helper.calls, helper.distinct_args, helper.total_s), (Some(100), Some(2), 0.8));
    assert_eq!(profile.function("app.py::main").unwrap().calls, Some(10));
    assert_eq!(profile.function("app.py::third").unwrap().calls, None);
    let profile_spec: ProbeSpec = serde_json::from_str(&read_in(&dir.join("profile"), "spec.json")).unwrap();
    assert!(profile_spec.io && !profile_spec.alloc && profile_spec.mode == ProbeMode::Profile);
    assert_eq!(profile_spec.root, sandbox.root.display().to_string());

    // The files the runs left make the tree dirty for the next measurement.
    let again = measure(
        &project,
        &workload,
        &sandbox.root,
        Some(&g),
        &MeasureOptions { clean_runs: 1, census: false, ..opts },
        &NoProgress,
    )
    .unwrap();
    assert!(again.dirty && again.id != profile.id);
    assert!(!project.layout.run_dir(&again.id).join("census").exists(), "no census when it is off");
    assert!(again.function("app.py::main").unwrap().calls.is_none());
}

#[test]
fn memory_census_can_recover_a_short_call_but_drops_it_when_the_counted_output_changes() {
    let python = need_python!();
    let sandbox = Sandbox::new(&[("app.py", APP_PY)]);
    let mut census = report_with(&[("app.py", "fast", 3, 0.0, 0.0)]);
    census["functions"][0]["calls"] = json!(2);
    let reports = json!({
        "profile": {"report":report_with(&[("app.py", "<module>", 1, 0.01, 0.01)])},
        "census": {"report":census},
    });
    let project = sandbox.project(Config::default(), reports);
    let work = Workload::new("main", py(&python, "app.py", &[]));
    let mut g = graph("app.py", &[("fast", 3, 5)]);
    g.files[0].symbols[0].calls.push(CallSite { callee: "rows.split".into(), ..Default::default() });
    let measure_one = |memory_census| {
        let opts = MeasureOptions { clean_runs: 1, memory_census, ..Default::default() };
        measure(&project, &work, &sandbox.root, Some(&g), &opts, &NoProgress).unwrap()
    };
    let plain = measure_one(false);
    assert!(plain.function("app.py::fast").is_none());
    assert!(!project.layout.run_dir(&plain.id).join("census").exists());
    let matched = measure_one(true);
    assert_eq!(matched.function("app.py::fast").unwrap().calls, Some(2));
    assert_eq!(matched.stdout_checks.get("census"), Some(&true));
    write_in(
        &sandbox.root,
        "app.py",
        r#"import os, json
spec = os.environ.get("FAST_PROBE_SPEC")
print("different" if spec and json.load(open(spec))["mode"] == "census" else "working")
"#,
    );
    let changed = measure_one(true);
    assert_eq!(changed.stdout_checks.get("census"), Some(&false));
    assert!(changed.function("app.py::fast").is_none());
}

#[test]
fn without_a_map_the_census_watches_every_project_function() {
    let python = need_python!();
    let sandbox = Sandbox::new(&[("app.py", APP_PY)]);
    let project = sandbox.project(Config::default(), canned());
    let workload = Workload::new("main", py(&python, "app.py", &[]));
    let opts = MeasureOptions { clean_runs: 0, interval_s: Some(0.01), alloc: true, ..MeasureOptions::default() };
    let profile = measure(&project, &workload, &sandbox.root, None, &opts, &NoProgress).unwrap();
    let dir = project.layout.run_dir(&profile.id);
    assert!(!dir.join("clean-1").exists() && profile.clean_wall_s.is_none());
    let spec: ProbeSpec = serde_json::from_str(&read_in(&dir.join("census"), "spec.json")).unwrap();
    assert_eq!(spec.targets.len(), 5);
    assert_eq!(spec.targets[0].id(), "app.py::main", "the most total time first");
    let profile_spec: ProbeSpec = serde_json::from_str(&read_in(&dir.join("profile"), "spec.json")).unwrap();
    assert_eq!((profile_spec.interval_s, profile_spec.alloc), (0.01, true));
}

#[test]
fn a_workload_that_fails_is_a_fault_that_says_how() {
    let python = need_python!();
    let sandbox =
        Sandbox::new(&[("app.py", "import sys\nsys.stderr.write('Traceback\\nKeyError: x\\n')\nsys.exit(2)\n")]);
    let project = sandbox.project(Config::default(), canned());
    let workload = Workload::new("main", py(&python, "app.py", &[]));
    let err = measure(&project, &workload, &sandbox.root, None, &MeasureOptions::default(), &NoProgress).unwrap_err();
    let fault = Fault::of(&err).unwrap();
    assert_eq!(fault.code, "workload-failed");
    assert!(fault.message.contains("exit code 2") && fault.message.contains("KeyError: x"), "{}", fault.message);
    assert!(fault.hint.as_deref().unwrap().contains("by hand"));
    let runs = project.layout.fast_dir().join("runs");
    let made: Vec<_> = std::fs::read_dir(runs).unwrap().flatten().collect();
    assert_eq!(made.len(), 1);
    assert!(!made[0].path().join("clean-2").exists(), "it stopped at the first failure");
}

#[test]
fn a_workload_nobody_reported_on_still_gives_a_profile_with_a_note() {
    let python = need_python!();
    let sandbox = Sandbox::new(&[("app.py", APP_PY)]);
    let project = sandbox.bare_project(Config::default());
    let workload = Workload::new("main", py(&python, "app.py", &[]));
    let profile = measure(&project, &workload, &sandbox.root, None, &MeasureOptions::default(), &NoProgress).unwrap();
    assert_eq!((profile.processes, profile.functions.len()), (0, 0));
    assert!(profile.notes.iter().any(|n| n.contains("no process of a supported language reported")));
    assert!(profile.sample.wall_s > 0.0 && profile.clean_wall_s.is_some());
    assert!(!project.layout.run_dir(&profile.id).join("census").exists(), "nothing to count");
}

// ------------------------------------------------------------------ what the review found

#[test]
fn a_function_inside_another_adds_its_own_time_but_not_its_total_or_its_calls() {
    let g = graph("app.py", &[("f", 1, 30)]);
    let mut inner = pf("app.py", "f.<locals>.g", 5, 0.4, 0.4);
    inner.calls = Some(100);
    let mut listcomp = pf("app.py", "<listcomp>", 7, 0.3, 0.3);
    listcomp.calls = Some(50);
    let mut outer = pf("app.py", "f", 1, 1.0, 1.5);
    outer.calls = Some(2);
    let module = pf("app.py", "<module>", 1, 0.5, 2.0);
    let r = report(vec![outer, inner, listcomp, module]);

    let p = assemble(&[r.clone(), r], &[], Some(&g), meta(2.0, None));

    assert_eq!(names(&p), ["app.py::f", "app.py::<module>"]);
    let f = &p.functions[0];
    assert!((f.self_s - 3.4).abs() < 1e-9, "all the time spent in f's own code: {}", f.self_s);
    assert!((f.total_s - 3.0).abs() < 1e-9, "1.5 per process, never more than the function took: {}", f.total_s);
    assert_eq!(f.calls, Some(4), "calls of f only: the nested ones are not calls of f");
    let module = &p.functions[1];
    assert_eq!((module.self_s, module.total_s, module.symbol.line), (1.0, 4.0, 1), "module code stays module code");
}

#[test]
fn node_module_time_does_not_belong_to_a_function_declared_on_the_first_line() {
    let g = graph("shop.ts", &[("noop.exec", 1, 1)]);
    let row = pf("shop.ts", "(module)", 1, 0.4, 0.8);
    let p = assemble(&[report(vec![row])], &[], Some(&g), meta(1.0, None));
    assert_eq!(names(&p), ["shop.ts::(module)"]);
}

#[test]
fn a_nested_function_alone_still_gives_the_enclosing_one_its_total_time() {
    let g = graph("app.py", &[("f", 1, 30)]);
    let p = assemble(
        &[report(vec![pf("app.py", "f.<locals>.g", 5, 0.4, 0.6), pf("app.py", "<lambda>", 8, 0.1, 0.9)])],
        &[],
        Some(&g),
        meta(2.0, None),
    );
    assert_eq!(names(&p), ["app.py::f"]);
    assert_eq!((p.functions[0].self_s, p.functions[0].total_s), (0.5, 0.9), "the longest of them, not their sum");
}

#[test]
fn a_call_into_a_nested_function_is_not_a_recursion_but_a_real_recursion_is_kept() {
    let g = graph("app.py", &[("f", 1, 30), ("walk", 40, 60)]);
    let mut r = report(vec![
        pf("app.py", "f", 1, 1.0, 1.5),
        pf("app.py", "f.<locals>.g", 5, 0.5, 0.5),
        pf("app.py", "walk", 40, 0.5, 0.5),
        pf("app.py", "helper", 99, 0.1, 0.1),
    ]);
    r.edges = vec![
        Edge { caller: 0, callee: 1, total_s: 0.5, calls: Some(1) },
        Edge { caller: 2, callee: 2, total_s: 0.3, calls: Some(9) },
        Edge { caller: 0, callee: 3, total_s: 0.1, calls: None },
    ];
    r.stacks = vec![stack(&[0, 1], 0.5), stack(&[2, 2, 2], 0.4), stack(&[0, 3, 1], 0.2)];

    let p = assemble(&[r], &[], Some(&g), meta(2.0, None));

    assert_eq!(names(&p), ["app.py::f", "app.py::walk", "app.py::helper"]);
    assert_eq!(p.edges.len(), 2, "the edge from f to its own inner function is gone: {:?}", p.edges);
    assert!(p.edges.iter().all(|e| e.caller != e.callee || e.caller == 1), "{:?}", p.edges);
    assert!(p.edges.contains(&Edge { caller: 1, callee: 1, total_s: 0.3, calls: Some(9) }), "real recursion stays");
    let frames: Vec<&[u32]> = p.stacks.iter().map(|s| s.frames.as_slice()).collect();
    assert!(frames.contains(&[0].as_slice()), "[f, inner] is [f]: {frames:?}");
    assert!(frames.contains(&[1, 1, 1].as_slice()), "a function that really calls itself keeps its frames: {frames:?}");
    assert!(frames.contains(&[0, 2, 0].as_slice()), "f, helper, then a nested f: not next to each other: {frames:?}");
}

#[test]
fn a_counting_run_does_not_give_a_function_the_calls_of_the_ones_inside_it() {
    let g = graph("app.py", &[("f", 1, 30)]);
    let mut outer = pf("app.py", "f", 1, 1.0, 1.0);
    outer.calls = Some(3);
    let mut counted_outer = pf("app.py", "f", 1, 0.0, 0.0);
    counted_outer.calls = Some(3);
    counted_outer.distinct_args = Some(2);
    let mut counted_inner = pf("app.py", "f.<locals>.g", 5, 0.0, 0.0);
    counted_inner.calls = Some(300);
    counted_inner.distinct_args = Some(250);

    let p = assemble(&[report(vec![outer])], &[report(vec![counted_outer, counted_inner])], Some(&g), meta(1.0, None));

    assert_eq!((p.functions[0].calls, p.functions[0].distinct_args), (Some(3), Some(2)));
}

#[test]
fn run_folders_are_claimed_by_making_them_so_two_measurements_never_share_one() {
    let sandbox = Sandbox::new(&[]);
    let project = sandbox.bare_project(Config::default());
    let (a, dir_a) = fresh_run_dir(&project, 1_000_000).unwrap();
    let (b, dir_b) = fresh_run_dir(&project, 1_000_000).unwrap();
    assert_ne!(a, b);
    assert!(dir_a.is_dir() && dir_b.is_dir(), "both were made by the call that chose them");

    let ids: Vec<String> = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..8).map(|_| scope.spawn(|| fresh_run_dir(&project, 2_000_000).unwrap().0)).collect();
        handles.into_iter().map(|h| h.join().unwrap()).collect()
    });
    let mut unique = ids.clone();
    unique.sort();
    unique.dedup();
    assert_eq!(unique.len(), 8, "eight measurements at the same millisecond, eight folders: {ids:?}");
}

#[test]
fn a_function_another_process_watched_is_left_out_of_the_note() {
    let watched = ["a.mjs::one", "b.mjs::two"].map(String::from).into();
    let start = "not watched in this process (its module was not loaded, or it cannot be reached): ";
    let read = |list: &str| without_watched(&format!("{start}{list}"), &watched);
    assert_eq!(read("a.mjs::one, b.mjs::two"), None);
    assert_eq!(read("a.mjs::one, c.mjs::three"), Some(format!("{start}c.mjs::three")));
    // The names behind "and 2 more" are unknown.
    let cut = "a.mjs::one, b.mjs::two, a.mjs::one and 2 more";
    assert_eq!(read(cut), Some(format!("{start}{cut}")));
    assert_eq!(without_watched("another note", &watched), Some("another note".to_string()));
}
