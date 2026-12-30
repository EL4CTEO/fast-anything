use fa_stats::{DEFAULT_SEED, decide};
use serde_json::Value;

// Recount the stored observations with the worker's own estimator. No clocks or commands.
#[test]
fn archived_intervals_match_the_recorded_samples() {
    let study: Value =
        serde_json::from_str(include_str!("../../../docs/benchmarks/v5-trials.json")).expect("recorded trials");
    let comparisons = study["comparisons"].as_array().expect("comparisons");
    assert_eq!(comparisons.len(), 3);
    for project in comparisons {
        for phase in ["initial", "repeat"] {
            let record = &project[phase];
            let samples = |side: &str| {
                serde_json::from_value::<Vec<f64>>(record["samples"][side].clone()).expect("sample series")
            };
            let decision = decide(&samples("base"), &samples("trial"), &samples("control"), 0.03, DEFAULT_SEED);
            assert!(decision.judged && decision.ignored_runs == 0);
            for (field, actual) in [
                ("speedup", decision.speedup),
                ("low", decision.ci_low),
                ("high", decision.ci_high),
                ("noise", decision.noise),
            ] {
                let expected = record[field].as_f64().expect("recorded statistic");
                assert!((actual - expected).abs() < 1e-10, "{} {phase} {field}", project["id"]);
            }
        }
    }
}
