//! Real, stateful replay through the Python adapter. The second call is held out.
use super::*;

fn exercise(
    original: &str,
    candidate: &str,
    fuzz: u32,
    inspect: impl FnOnce(Result<replay::Counts>) -> Result<()>,
) -> Result<()> {
    let mut cfg = Config::default();
    cfg.proof.planted_bugs = 0;
    cfg.proof.fuzz = fuzz;
    run_fixture(original, candidate, cfg, inspect)
}

fn sensitivity(
    original: &str,
    candidate: &str,
    tolerance: f64,
    inspect: impl FnOnce(Result<replay::Counts>) -> Result<()>,
) -> Result<()> {
    let mut cfg = Config::default();
    cfg.proof.planted_bugs = 3;
    cfg.proof.fuzz = 0;
    cfg.compare.float_tolerance = tolerance;
    run_fixture(original, candidate, cfg, inspect)
}

fn run_fixture(
    original: &str,
    candidate: &str,
    cfg: Config,
    inspect: impl FnOnce(Result<replay::Counts>) -> Result<()>,
) -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let r = Request { base: root.join("base"), candidate: root.join("candidate"), ..Request::default() };
    let target = SymbolRef::new("recovery_case.py", "visit", 1);
    for (tree, source) in [(&r.base, original), (&r.candidate, candidate)] {
        fs::create_dir(tree)?;
        fs::write(tree.join(&target.file), source)?;
    }
    let adapter = fa_lang_python::adapter();
    let detection = adapter.detect(&r.base)?.context("missing Python fixture")?;
    if detection.runtime.is_empty() {
        eprintln!("skipped: replay recovery needs Python");
        return Ok(());
    }
    let project = Project::new(root, cfg, vec![LangSetup { adapter: Arc::new(adapter), detection }]);
    for (file, value) in [("visible.jsonl", 7), ("held-out.jsonl", 9)] {
        let case = Case { target: target.id(), args: vec![json!(value)], ..Case::default() };
        fa_core::capture::write_cases(&root.join(file), &[case])?;
    }
    let result = replay::replay(&project, &r, &target, &target.id(), root, 51);
    assert_eq!(fs::read_to_string(r.base.join(&target.file))?, original);
    inspect(result)
}

#[test]
fn planted_bugs_cannot_take_credit_for_a_different_call_order() -> Result<()> {
    // Both calls succeed, so no change to next's fallback can matter. The second answer
    // is smaller and comes first in the sensitivity check, even on an unmodified process.
    let original = r#"answers = iter([10000, 0])
def visit(x):
    return next(answers, 7 + 1)
"#;
    sensitivity(original, original, 0.0, |result| {
        let error = result.unwrap_err().to_string();
        assert!(error.contains("inconclusive replay") && error.contains("planted bug order"), "{error}");
        assert!(error.contains("recovery_case.py::visit"), "{error}");
        Ok(())
    })
}

#[test]
fn missing_every_bug_names_the_runtime_target() -> Result<()> {
    let original = "def visit(x): return next(iter([x]), 7 + 1)\n";
    sensitivity(original, original, 0.0, |result| {
        let error = result.unwrap_err().to_string();
        assert!(error.contains("Cases missed every planted bug for recovery_case.py::visit"), "{error}");
        Ok(())
    })
}

#[test]
fn a_shift_inside_the_float_tolerance_can_falsely_expose_a_mutant() -> Result<()> {
    // The cheaper witness expects 1.0. In a fresh process the original returns 1.09375
    // and changing subtraction to addition gives 1.1875. Both are within 10% of the fresh
    // original, but the mutant is outside 10% of the saved answer.
    let original = r#"answers = iter([1.140625, 1.046875])
delta = 0.046875
def visit(x):
    return next(answers) - delta
"#;
    sensitivity(original, original, 0.1, |result| {
        let error = result.unwrap_err().to_string();
        assert!(error.contains("planted bug order"), "{error}");
        Ok(())
    })
}

#[test]
fn a_repeatable_original_still_certifies_a_bug_with_configured_tolerance() -> Result<()> {
    let original = "def visit(x): return x + 1.0\n";
    let candidate = "def visit(x): return x + 1.01\n";
    sensitivity(original, candidate, 0.01, |result| {
        let counts = serde_json::to_value(result?)?;
        assert!(counts["caught"].as_u64().unwrap() > 0);
        assert_eq!(counts["mutations"][0]["origin"], "recorded");
        Ok(())
    })
}

#[test]
fn retry_starts_all_three_sides_again_at_the_first_call() -> Result<()> {
    // When the second call loses its Python process, retrying just that call
    // sees invocation 3 on the original and invocation 1 on the restarted side.
    let original = "calls = 0\ndef visit(x):\n    global calls\n    calls += 1\n    return calls\n";
    let candidate = r#"import os
first = not os.path.exists("started")
with open("started", "a"):
    pass
calls = 0
def visit(x):
    global calls
    calls += 1
    if first and x == 9:
        os._exit(5)
    return calls if x == 7 or calls == 2 else -1
"#;
    exercise(original, candidate, 0, |result| {
        let counts = result?;
        assert_eq!((counts.recorded, counts.held_out, counts.skipped), (2, 1, 0));
        Ok(())
    })
}

#[test]
fn an_input_that_kills_the_original_is_skipped_and_the_next_ones_are_still_compared() -> Result<()> {
    // The first generated input takes every process down. The function counts its calls, so the
    // later inputs only agree when all three processes started again together.
    let original = r#"import os
calls = 0
def visit(x):
    global calls
    calls += 1
    if type(x) is not int or x < 0:
        os._exit(5)
    return [calls, x]
"#;
    let candidate = original.replace("return [calls, x]", "return [calls, x + 0]");
    exercise(original, &candidate, 24, |result| {
        let counts = result?;
        assert_eq!(counts.recorded, 2);
        assert!(counts.skipped > 0, "no generated input reached the crash");
        assert!(counts.generated > 0, "everything after the crash was skipped");
        Ok(())
    })
}

#[test]
fn a_candidate_that_dies_on_a_generated_input_is_a_mismatch() -> Result<()> {
    let candidate = "import os\ndef visit(x):\n    if x not in (7, 9):\n        os._exit(5)\n    return x\n";
    exercise("def visit(x): return x\n", candidate, 8, |result| {
        let error = result.unwrap_err().to_string();
        assert!(error.contains("replay mismatch"), "{error}");
        Ok(())
    })
}

#[test]
fn a_candidate_that_loses_its_process_once_on_a_generated_input_is_not_rejected() -> Result<()> {
    let candidate = r#"import os
first = not os.path.exists("started")
with open("started", "a"):
    pass
def visit(x):
    if first and x not in (7, 9):
        os._exit(5)
    return x
"#;
    exercise("def visit(x): return x\n", candidate, 8, |result| {
        let counts = result?;
        assert!(counts.generated > 0 && counts.skipped == 0, "{counts:?}");
        Ok(())
    })
}

#[test]
fn a_real_mismatch_is_final_even_when_another_run_would_pass() -> Result<()> {
    let candidate = r#"import os
first = not os.path.exists("started")
with open("started", "a"):
    pass
def visit(x):
    return -1 if first and x == 9 else x
"#;
    exercise("def visit(x): return x\n", candidate, 0, |result| {
        let error = result.unwrap_err().to_string();
        assert!(error.contains("replay mismatch") && error.contains("case 2"), "{error}");
        Ok(())
    })
}
