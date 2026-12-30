use super::*;
use crate::testkit::{Sandbox, need_python, py, py_code, read_in};
use fa_core::capture::Effect;
use fa_core::config::Cmd;
use fa_core::progress::Recorded;
use fa_core::{Config, Fault, NoProgress, ProgressEvent};
use serde_json::{Value, json};

fn case(target: &str, arg: i64, origin: CaseOrigin) -> Case {
    Case { target: target.into(), args: vec![json!(arg)], result: Some(json!(arg)), origin, ..Case::default() }
}

fn raised(target: &str, arg: i64, origin: CaseOrigin) -> Case {
    Case {
        result: None,
        raised: Some(fa_core::capture::Raised { type_name: "ValueError".into(), message: "no".into(), detail: None }),
        ..case(target, arg, origin)
    }
}

fn args(cases: &[Case]) -> Vec<i64> {
    cases.iter().map(|c| c.args[0].as_i64().unwrap()).collect()
}

fn ids(cases: &[Case]) -> Vec<&str> {
    cases.iter().map(|c| c.id.as_str()).collect()
}

// ------------------------------------------------------------------ choosing

#[test]
fn a_third_of_what_is_kept_comes_from_tests_when_there_are_any() {
    assert_eq!(quota(500, 0, 300), (300, 0));
    assert_eq!(quota(500, 400, 300), (200, 100));
    assert_eq!(quota(10, 400, 300), (10, 290), "when little was recorded, tests fill the space");
    assert_eq!(quota(500, 5, 300), (295, 5));
    assert_eq!(quota(2, 3, 300), (2, 3));
    assert_eq!(quota(0, 0, 300), (0, 0));
    assert_eq!(quota(9, 9, 0), (0, 0));
    for (r, t, limit) in [(500, 400, 300), (50, 40, 7), (3, 9, 5)] {
        let (kr, kt) = quota(r, t, limit);
        assert!(kr + kt <= limit && kt >= (limit.div_ceil(3)).min(t), "{r} {t} {limit}: {kr} {kt}");
    }
}

#[test]
fn what_is_kept_is_spread_over_the_whole_recording() {
    let cases: Vec<Case> = (0..10).map(|i| case("a.py::f", i, CaseOrigin::Recorded)).collect();
    assert_eq!(args(&spread(cases.clone(), 4)), [0, 2, 5, 7]);
    assert_eq!(spread(cases.clone(), 10).len(), 10);
    assert_eq!(spread(cases.clone(), 99).len(), 10);
    assert!(spread(cases, 0).is_empty());
}

#[test]
fn duplicates_are_dropped_unusable_calls_are_counted_and_ids_follow_the_origin() {
    let t = "a.py::f";
    let mut socket = case(t, 50, CaseOrigin::Recorded);
    socket.unusable = Some("an argument is a socket".into());
    let workload = vec![
        case(t, 1, CaseOrigin::Recorded),
        case(t, 2, CaseOrigin::Recorded),
        case(t, 1, CaseOrigin::Recorded),
        socket.clone(),
        case(t, 9, CaseOrigin::Edge),
        case(t, 2, CaseOrigin::Edge),
    ];
    let mut tested = vec![case(t, 2, CaseOrigin::Test), case(t, 3, CaseOrigin::Test), case(t, 8, CaseOrigin::Edge)];
    tested.push(Case { unusable: Some("a generator".into()), ..case(t, 51, CaseOrigin::Test) });

    let kept = select(&workload, &tested, 10);

    assert_eq!(kept.unusable, 2);
    assert_eq!(ids(&kept.cases), ["r1", "r2", "t1", "e1", "e2"]);
    assert_eq!(args(&kept.cases), [1, 2, 3, 9, 8], "the first of two equal calls stays, wherever it was seen");
    assert_eq!(
        kept.cases.iter().map(|c| c.origin).collect::<Vec<_>>(),
        [CaseOrigin::Recorded, CaseOrigin::Recorded, CaseOrigin::Test, CaseOrigin::Edge, CaseOrigin::Edge]
    );
    assert!(kept.cases.iter().all(Case::usable));

    // Edge cases come on top of the limit, up to the limit again.
    let many: Vec<Case> = (0..20).map(|i| case(t, 100 + i, CaseOrigin::Edge)).collect();
    let kept = select(&many, &[], 5);
    assert_eq!(kept.cases.len(), 5);
    let kept = select(&[workload[0].clone(), many[0].clone()], &[], 1);
    assert_eq!(ids(&kept.cases), ["r1", "e1"]);
}

// ------------------------------------------------------------------ splitting

#[test]
fn the_held_out_share_is_rounded_with_a_floor_of_one_and_one_left_to_read() {
    assert_eq!(holdout_count(0, 0.2), 0);
    assert_eq!(holdout_count(1, 0.2), 0);
    assert_eq!(holdout_count(2, 0.2), 0, "under three cases the share decides");
    assert_eq!(holdout_count(3, 0.2), 1, "three or more: at least one");
    assert_eq!(holdout_count(10, 0.2), 2);
    assert_eq!(holdout_count(299, 0.2), 60);
    assert_eq!(holdout_count(3, 0.85), 2, "one is always left to read");
    assert_eq!(holdout_count(2, 0.8), 1);
    assert_eq!(holdout_count(10, 0.0), 0, "a share of nothing is nothing");
}

fn mixed() -> Vec<Case> {
    let t = "a.py::f";
    let mut cases = Vec::new();
    for i in 0..10 {
        cases.push(case(t, i, CaseOrigin::Recorded));
    }
    for i in 10..14 {
        cases.push(raised(t, i, CaseOrigin::Recorded));
    }
    for i in 14..18 {
        cases.push(case(t, i, CaseOrigin::Test));
    }
    for i in 18..20 {
        cases.push(case(t, i, CaseOrigin::Edge));
    }
    cases.push(raised(t, 20, CaseOrigin::Test));
    cases
}

#[test]
fn every_kind_of_case_with_two_or_more_is_on_both_sides() {
    let cases = mixed();
    for seed in 0..20 {
        let (visible, held) = split(cases.clone(), 0.25, seed, "a.py::f");
        assert_eq!(visible.len() + held.len(), 21);
        assert_eq!(held.len(), 5);
        let kinds = |side: &[Case]| {
            let mut kinds: Vec<(CaseOrigin, bool)> = side.iter().map(|c| (c.origin, c.raised.is_some())).collect();
            kinds.sort_by_key(|(origin, raised)| (*origin as u8, *raised));
            kinds.dedup();
            kinds
        };
        for kind in [
            (CaseOrigin::Recorded, false),
            (CaseOrigin::Recorded, true),
            (CaseOrigin::Test, false),
            (CaseOrigin::Edge, false),
        ] {
            assert!(kinds(&visible).contains(&kind) && kinds(&held).contains(&kind), "seed {seed}: {kind:?}");
        }
        assert!(kinds(&visible).contains(&(CaseOrigin::Test, true)), "a kind with one case stays on one side");
        let mut all = args(&visible);
        all.extend(args(&held));
        all.sort_unstable();
        assert_eq!(all, (0..21).collect::<Vec<_>>(), "nothing lost, nothing twice");
    }
}

#[test]
fn the_split_is_the_same_for_the_same_seed_and_target_and_changes_with_either() {
    let cases: Vec<Case> = (0..40).map(|i| case("a.py::f", i, CaseOrigin::Recorded)).collect();
    let held_of = |seed: u64, target: &str| args(&split(cases.clone(), 0.25, seed, target).1);
    assert_eq!(held_of(7, "a.py::f"), held_of(7, "a.py::f"));
    assert_ne!(held_of(7, "a.py::f"), held_of(8, "a.py::f"));
    assert_ne!(held_of(7, "a.py::f"), held_of(7, "a.py::g"));
    let (visible, held) = split(cases.clone(), 0.25, 7, "a.py::f");
    assert_eq!((visible.len(), held.len()), (30, 10));
    assert!(args(&visible).windows(2).all(|w| w[0] < w[1]), "each side keeps the recorded order");
    let (visible, held) = split(cases, 0.0, 7, "a.py::f");
    assert_eq!((visible.len(), held.len()), (40, 0));
}

// ------------------------------------------------------------------ recording for real

const APP_PY: &str = "print('working')\n";
const TESTS_PY: &str =
    "import sys\nopen('tests-ran.txt', 'a').write('x')\nsys.exit(int(sys.argv[1]) if len(sys.argv) > 1 else 0)\n";
const F: &str = "app.py::f";
const G: &str = "app.py::g";
const NEVER: &str = "app.py::never";

fn recorded(target: &str, arg: i64) -> Value {
    json!({"id": "x", "target": target, "args": [arg], "result": arg, "dur_s": 0.001, "at_ms": 1_700_000_000_000_u64})
}

fn canned() -> Value {
    let mut workload: Vec<Value> = (1..=8).map(|i| recorded(F, i)).collect();
    workload.push(recorded(F, 1));
    workload.push(json!({"id": "x", "target": F, "args": [99], "unusable": "an argument is a socket"}));
    workload.push(json!({"id": "x", "target": F, "args": [100], "raised": {"type": "ValueError", "message": "no"}}));
    workload.push(json!({"id": "x", "target": F, "args": [-1], "result": -1, "origin": "edge"}));
    workload.push(json!({"id": "x", "target": F, "args": [2], "result": 2, "origin": "edge"}));
    workload.push(json!({"id": "x", "target": G, "args": [[1, 2]], "args_after": [[2, 1]], "result": null,
        "effects": [{"kind": "sql", "key": "SELECT ?", "request": [1], "response": [[1]]}]}));
    workload.push(json!({"id": "x", "target": G, "args": [[3]], "result": 3}));
    workload.push(json!({"id": "x", "target": "app.py::unwanted", "args": [1]}));
    let mut tests: Vec<Value> = (101..=105).map(|i| recorded(F, i)).collect();
    tests.push(recorded(F, 3));
    tests.push(recorded(G, 7));
    json!({
        "capture": {"report": {"calls_seen": {F: 12, G: 3}}, "cases": workload},
        "capture_tests": {"cases": tests},
    })
}

struct Setup {
    sandbox: Sandbox,
    project: fa_core::Project,
    workload: Workload,
    python: String,
}

fn setup(configure: impl FnOnce(&mut Config, &str)) -> Setup {
    let python = need_python_or_skip();
    let sandbox = Sandbox::new(&[("app.py", APP_PY), ("tests.py", TESTS_PY)]);
    let mut config = Config::default();
    config.capture.limit = 6;
    config.proof.holdout = fa_core::Fraction(0.25);
    config.checks.test = Some(py(&python, "tests.py", &[]));
    configure(&mut config, &python);
    let project = sandbox.project(config, canned());
    let workload = Workload::new("main", py(&python, "app.py", &[]));
    Setup { sandbox, project, workload, python }
}

fn need_python_or_skip() -> String {
    crate::testkit::python().unwrap_or_default()
}

fn targets(names: &[&str]) -> Vec<SymbolRef> {
    names.iter().map(|n| SymbolRef::parse_id(n).unwrap()).collect()
}

fn run_capture(
    s: &Setup,
    task: &str,
    names: &[&str],
    seed: u64,
    progress: &dyn Progress,
) -> anyhow::Result<CaptureInfo> {
    let targets = targets(names);
    let opts = CaptureOptions {
        task_id: task,
        targets: &targets,
        workload: &s.workload,
        tree: &s.sandbox.root,
        hygiene: Hygiene::checkout(),
        seed,
    };
    capture(&s.project, &opts, progress)
}

#[test]
fn capturing_keeps_the_calls_of_the_workload_and_the_tests_and_splits_them() {
    let _python = need_python!();
    let s = setup(|_, _| {});
    let progress = Recorded::default();

    let info = run_capture(&s, "t1", &[F, G, NEVER, F], 7, &progress).unwrap();

    let dir = s.project.layout.capture_dir("t1");
    assert_eq!(info.dir, "captures/t1", "a folder under .fast/, as the contract says");
    assert_eq!(s.project.layout.fast_dir().join(&info.dir), dir);
    assert_eq!(
        info.targets.iter().map(|t| t.target.as_str()).collect::<Vec<_>>(),
        [F, G, NEVER],
        "in order, once each"
    );
    let f = &info.targets[0];
    // 9 usable recorded (8 + the raised one), 5 from tests: 4 and 2 are kept; one edge case on top
    // (the other equals a recorded call).
    assert_eq!((f.calls_seen, f.from_tests, f.unusable), (12, 2, 1));
    assert_eq!(f.visible + f.held_out, 7);
    assert_eq!(f.held_out, 2, "a quarter of 7, rounded");
    assert!(!f.mutates && !f.has_effects && !f.nondeterministic);
    let g = &info.targets[1];
    assert_eq!((g.calls_seen, g.visible + g.held_out, g.held_out, g.from_tests), (3, 3, 1, 1));
    assert!(g.mutates && g.has_effects);
    assert_eq!(info.targets[2], TargetCapture { target: NEVER.into(), ..TargetCapture::default() });
    assert_eq!(info.total_cases(), 10);

    let visible = read_cases(&dir.join("visible.jsonl")).unwrap();
    let held = read_cases(&dir.join("held-out.jsonl")).unwrap();
    assert_eq!((visible.len(), held.len()), (10 - 3, 3));
    assert!(visible.iter().chain(&held).all(Case::usable));
    for target in [F, G] {
        let mut seen: Vec<&str> =
            visible.iter().chain(&held).filter(|c| c.target == target).map(|c| c.id.as_str()).collect();
        let before = seen.len();
        seen.sort_unstable();
        seen.dedup();
        assert_eq!(seen.len(), before, "ids are unique within {target}");
    }
    for c in visible.iter().chain(&held) {
        let prefix = match c.origin {
            CaseOrigin::Recorded => 'r',
            CaseOrigin::Test => 't',
            CaseOrigin::Edge => 'e',
            CaseOrigin::Fuzz => 'f',
        };
        assert!(c.id.starts_with(prefix), "{} is {:?}", c.id, c.origin);
        assert_ne!(c.target, "app.py::unwanted");
    }
    let held_ids: Vec<(&str, &str)> = held.iter().map(|c| (c.target.as_str(), c.id.as_str())).collect();
    assert!(visible.iter().all(|c| !held_ids.contains(&(c.target.as_str(), c.id.as_str()))), "no case on both sides");
    let t_cases = visible.iter().chain(&held).filter(|c| c.target == F && c.origin == CaseOrigin::Test).count();
    assert_eq!(t_cases, 2);
    assert!(visible.iter().chain(&held).any(|c| c.effects.first().is_some_and(|e: &Effect| e.kind == "sql")));
    assert!(!dir.join("raw").exists(), "the raw recordings are in the two files now");
    assert_eq!(read_in(&s.sandbox.root, "tests-ran.txt"), "x");
    assert!(progress.events().iter().all(|e| !matches!(e, ProgressEvent::Warn(_))));

    // The same recording splits the same way; another seed holds other cases out.
    let again = run_capture(&s, "t1", &[F, G], 7, &NoProgress).unwrap();
    assert_eq!(read_cases(&dir.join("held-out.jsonl")).unwrap(), held);
    assert_eq!(again.tests_ok, Some(true));
    assert_eq!(again.targets[0], *f);
    let held_for = |seed: u64| {
        run_capture(&s, "t2", &[F, G], seed, &NoProgress).unwrap();
        read_cases(&s.project.layout.capture_dir("t2").join("held-out.jsonl")).unwrap()
    };
    let distinct: std::collections::HashSet<String> = (0..8)
        .map(|seed| held_for(seed).iter().map(|c| format!("{}{}", c.target, c.id)).collect::<Vec<_>>().join(","))
        .collect();
    assert!(distinct.len() > 1, "the seed changes the split");
}

#[test]
fn a_failing_test_run_still_gives_its_cases_and_a_warning() {
    let _python = need_python!();
    let s = setup(|config, python| config.checks.test = Some(py(python, "tests.py", &["1"])));
    let progress = Recorded::default();
    let info = run_capture(&s, "t1", &[F], 1, &progress).unwrap();
    assert_eq!(info.tests_ok, Some(false));
    assert_eq!(info.targets[0].from_tests, 2, "what the tests recorded before they failed is used");
    let warnings: Vec<String> = progress
        .events()
        .into_iter()
        .filter_map(|e| if let ProgressEvent::Warn(w) = e { Some(w) } else { None })
        .collect();
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(warnings[0].contains("tests failed"));
}

#[test]
fn tests_that_cannot_run_or_are_switched_off_only_mean_fewer_cases() {
    let _python = need_python!();
    let s = setup(|config, _| config.checks.test = Some(Cmd::Argv(vec!["definitely-not-a-program-xyz".into()])));
    let progress = Recorded::default();
    let info = run_capture(&s, "t1", &[F], 1, &progress).unwrap();
    assert_eq!(info.targets[0].from_tests, 0);
    assert_eq!(info.tests_ok, Some(false));
    assert!(progress.events().iter().any(|e| matches!(e, ProgressEvent::Warn(w) if w.contains("could not run"))));

    let s = setup(|config, _| config.capture.tests = false);
    let info = run_capture(&s, "t1", &[F], 1, &NoProgress).unwrap();
    assert_eq!(info.targets[0].from_tests, 0);
    assert_eq!(info.tests_ok, None);
    assert!(!s.sandbox.root.join("tests-ran.txt").exists(), "the tests were not run");
    // With no tests, all the room goes to what the workload saw: 9 usable, limit 6, one edge case.
    assert_eq!(info.targets[0].visible + info.targets[0].held_out, 7);

    let s = setup(|config, _| config.checks.test = None);
    let info = run_capture(&s, "t1", &[F], 1, &NoProgress).unwrap();
    assert_eq!(info.targets[0].from_tests, 0);
}

#[test]
fn a_workload_that_fails_cannot_be_recorded() {
    let _python = need_python!();
    let mut s = setup(|_, _| {});
    s.workload.run = py_code(&s.python, "import sys; sys.stderr.write('boom\\n'); sys.exit(4)");
    let err = run_capture(&s, "t1", &[F], 1, &NoProgress).unwrap_err();
    let fault = Fault::of(&err).unwrap();
    assert_eq!(fault.code, "workload-failed");
    assert!(fault.message.contains("boom") && fault.message.contains("exit code 4"));
}

#[test]
fn the_recorder_is_asked_for_what_the_project_settings_say() {
    let _python = need_python!();
    let mut s = setup(|config, _| {
        config.capture.limit = 11;
        config.capture.effects = false;
    });
    let log = s.sandbox.work.join("specs.jsonl");
    s.workload.env.insert("FAST_ANYTHING_TEST_SPEC_LOG".into(), log.display().to_string());
    run_capture(&s, "t1", &[F, G], 1, &NoProgress).unwrap();
    let specs: Vec<ProbeSpec> =
        read_in(&s.sandbox.work, "specs.jsonl").lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    assert_eq!(specs.len(), 1);
    let spec = &specs[0];
    assert_eq!((spec.mode, spec.limit, spec.effects, spec.edge_cases), (ProbeMode::Capture, 11, false, true));
    assert_eq!(spec.targets.iter().map(SymbolRef::id).collect::<Vec<_>>(), [F, G]);
    assert_eq!(spec.root, s.sandbox.root.display().to_string());
}

#[test]
fn the_tests_start_from_the_same_tree_the_workload_did() {
    let python = need_python!();
    let mut s = setup(|_, _| {});
    s.sandbox.write("data.txt", "orig");
    s.sandbox.write("app.py", "open('data.txt', 'a').write('workload')\nopen('workload-ran.txt', 'w').write('yes')\n");
    s.sandbox.write("tests.py", "import shutil\nshutil.copy('data.txt', 'seen-by-tests.txt')\n");
    s.sandbox.commit("files");
    let copy = s.sandbox.work.join("copy");
    crate::copies::make(&s.project, &copy, "HEAD", "fa/capture-hygiene", &NoProgress).unwrap();
    s.workload = Workload::new("main", py(&python, "app.py", &[]));
    let targets = targets(&[F]);
    let opts = CaptureOptions {
        task_id: "t1",
        targets: &targets,
        workload: &s.workload,
        tree: &copy,
        hygiene: Hygiene::copy(),
        seed: 1,
    };

    capture(&s.project, &opts, &NoProgress).unwrap();

    assert_eq!(read_in(&copy, "workload-ran.txt"), "yes", "the workload ran");
    assert_eq!(read_in(&copy, "seen-by-tests.txt"), "orig", "the tests did not see what the workload wrote");
}
