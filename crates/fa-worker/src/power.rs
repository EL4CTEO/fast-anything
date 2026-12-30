//! The `power` op: which gains can be proven on this machine, from a series of wall times.
//!
//! It is arithmetic on the numbers it is given. No checkout, no project and no program is
//! touched, so it needs none of the fields the other ops require. The replay itself is
//! `fa_stats::power`; this file only reads the request and writes the answer.
use anyhow::{Context, Result, ensure};
use fa_stats::power::{self, MAX_SESSIONS, MIN_SESSIONS, Policy};
use serde::Deserialize;
use serde_json::{Value, json};

/// Seed used when the request has none, so the same series always gives the same answer.
const SEED: u64 = 4_172_093;

/// Just enough of any request to tell whether it is ours.
#[derive(Deserialize)]
struct Head {
    op: String,
}

/// True when `data` is a `power` request.
pub(super) fn wanted(data: &str) -> bool {
    serde_json::from_str::<Head>(data).is_ok_and(|head| head.op == "power")
}

/// The request. Every setting but the times falls back to what a verification uses.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Request {
    #[allow(dead_code, reason = "read by `wanted`; kept so a request with `op` is not refused")]
    op: String,
    times: Vec<f64>,
    /// The share of the machine other programs used during each run, where it is known.
    load: Option<Vec<f64>>,
    runs: Option<u32>,
    max_runs: Option<u32>,
    min_gain: Option<f64>,
    early_stop: Option<bool>,
    seed: Option<u64>,
    /// Sessions per gain. At least 400 unless a caller asks for more precision.
    sessions: Option<usize>,
}

pub(super) fn run(data: &str) -> Result<Value> {
    let r: Request = serde_json::from_str(data).context("invalid power request")?;
    let fallback = Policy::default();
    let policy = Policy {
        runs: r.runs.unwrap_or(fallback.runs),
        max_runs: r.max_runs.unwrap_or(fallback.max_runs),
        min_gain: r.min_gain.unwrap_or(fallback.min_gain),
        early_stop: r.early_stop.unwrap_or(fallback.early_stop),
    };
    let sessions = r.sessions.unwrap_or(MIN_SESSIONS);
    ensure!(
        (MIN_SESSIONS..=MAX_SESSIONS).contains(&sessions),
        "sessions must be from {MIN_SESSIONS} to {MAX_SESSIONS} per gain"
    );
    let found = power::replay(&r.times, r.load.as_deref(), &policy, sessions, r.seed.unwrap_or(SEED))?;
    Ok(json!({
        "sessions": found.sessions,
        "wrapped": found.wrapped,
        "settings": {
            "runs": policy.runs, "maxRuns": policy.max_runs, "minGain": policy.min_gain, "earlyStop": policy.early_stop
        },
        "curve": found.rows.iter().map(|row| json!({"gain": row.gain, "kept": row.kept, "byRounds": row.by_rounds, "rounds": row.rounds})).collect::<Vec<_>>(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(extra: Value) -> String {
        let mut base = json!({"op": "power", "times": vec![1.0; 63]});
        for (key, value) in extra.as_object().cloned().unwrap_or_default() {
            base[key] = value;
        }
        base.to_string()
    }

    #[test]
    fn only_a_power_request_is_ours() {
        assert!(wanted(&request(json!({}))));
        assert!(!wanted(r#"{"op":"scan"}"#));
        assert!(!wanted(r#"{"op":"version"}"#));
        assert!(!wanted("not json"));
        assert!(!wanted("{}"));
    }

    #[test]
    fn a_steady_series_is_answered_with_a_curve_and_the_settings_used() {
        let answer = run(&request(json!({"seed": 3}))).expect("answer");
        assert_eq!(answer["sessions"], 400);
        assert_eq!(answer["settings"]["runs"], 7);
        assert_eq!(answer["settings"]["maxRuns"], 21);
        assert_eq!(answer["settings"]["earlyStop"], true);
        let curve = answer["curve"].as_array().expect("curve");
        assert_eq!(curve.len(), 10);
        assert_eq!(curve[0]["gain"], 0.0);
        assert_eq!(curve[0]["kept"], 0.0);
        assert_eq!(curve[9]["gain"], 0.5);
        assert_eq!(curve[9]["kept"], 1.0);
        // identical times settle a session at the fourth round, the first an early stop may look at,
        // unless a rhythm explains the places the candidate drew (1 in 3): then at the fifth or later
        let rounds = curve[9]["rounds"].as_f64().expect("rounds");
        assert!((4.0..4.9).contains(&rounds), "{rounds}");
        // a steady series is settled by the separation of the runs, never by the count of rounds won
        assert_eq!(curve[9]["byRounds"], 0.0);
        assert!(curve.iter().all(|point| point["byRounds"].is_number()));
        assert_eq!(answer["wrapped"], true);
    }

    #[test]
    fn the_same_request_gives_the_same_answer() {
        let one = run(&request(json!({"seed": 9}))).expect("answer");
        assert_eq!(one, run(&request(json!({"seed": 9}))).expect("answer"));
    }

    #[test]
    fn bad_requests_are_refused_with_a_clear_reason() {
        let refused = |extra: Value| format!("{:#}", run(&request(extra)).expect_err("refused"));
        assert!(refused(json!({"times": vec![1.0; 5]})).contains("at least 12"));
        assert!(
            refused(json!({"times": vec![1.0, 0.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0]}))
                .contains("wall time 2")
        );
        assert!(refused(json!({"runs": 2})).contains("runs"));
        assert!(refused(json!({"minGain": 1.5})).contains("minGain"));
        assert!(refused(json!({"sessions": 10})).contains("sessions must be"));
        assert!(refused(json!({"sessions": 100_000})).contains("sessions must be"));
        assert!(refused(json!({"bogus": 1})).contains("invalid power request"));
        // a time written as text is not a number
        assert!(refused(json!({"times": vec!["fast"; 20]})).contains("invalid power request"));
    }
}
