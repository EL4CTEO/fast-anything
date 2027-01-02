//! Stopping a timing session before all its rounds are taken, when the answer can no longer
//! reasonably change.
//!
//! A session takes rounds of three runs: the original, the candidate, and the original again (the
//! control). After `k` rounds there are `2k` runs of the original code and `k` of the candidate.
//! If the candidate made no difference, every way of handing those `3k` times to the two groups is
//! as likely as any other, so the chance that all `k` candidate runs are the `k` fastest is exactly
//! `1 / C(3k, k)`: 1 in 495 after four rounds, 1 in 3003 after five. That is an exact permutation
//! test. It assumes nothing about the shape of the timings, only that the runs of a session can be
//! swapped for one another.
//!
//! The first look waits for [`EARLY_ROUNDS`] rounds. Three rounds were tried first and dropped: on
//! a machine that flips between two speeds from run to run, three candidate runs land in the fast
//! mode and all six others in the slow one in 1 session of 512, more than the whole budget of the
//! other rules; with four rounds it is 1 in 4096.
//!
//! A machine whose runs cannot be swapped is another matter, for example one that is always fast
//! in the same place of every round. The order inside each round is drawn at random, so whatever
//! the machine does the candidate must have drawn the fastest place in every round: at worst 1
//! session in 81 at the first look. That is more than an early stop may cost, so the caller waits
//! while a rhythm of the machine explains the places the candidate drew ([`crate::varied_slots`]).
//!
//! [`decisive`] asks for more than that separation: the slowest candidate run, made slower by the
//! whole bar a verdict has to clear (the noise and the minimum gain), must still beat the fastest
//! run of the original, and the ordinary rules of [`decide`] must already say the same. Looking
//! after every round from the fourth on adds at most `1/495 + 1/3003 + ...`, under 0.25%, to the
//! chance of calling an unchanged program faster when its runs can be swapped.

use crate::bootstrap::{NOISE_FLOOR, RESAMPLES, bootstrap_ratio, mix, noise};
use crate::verdict::{Decision, NOISE_SALT, RATIO_SALT, gain_ratio};

/// The first round after which a session may be settled early.
pub const EARLY_ROUNDS: usize = 4;
use fa_core::proof::Standing;

/// The chance that `candidate` runs of unchanged code are all faster (or all slower) than
/// `original` runs of it, by luck alone: `1 / C(original + candidate, candidate)`.
pub fn separation_chance(original: usize, candidate: usize) -> f64 {
    let (n, k) = (original + candidate, candidate.min(original));
    let mut ways = 1.0_f64;
    for i in 0..k {
        #[allow(clippy::cast_precision_loss, reason = "counts of runs, far below 2^52")]
        {
            ways = ways * (n - i) as f64 / (i + 1) as f64;
        }
    }
    1.0 / ways
}

/// A verdict that further rounds are very unlikely to change.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Early {
    /// The ordinary verdict on the runs so far: `Faster` or `Slower`, never `Same`.
    pub decision: Decision,
    /// The chance of this complete separation if the candidate changed nothing.
    pub chance: f64,
}

/// `Some` when the runs so far already settle the question: [`decide`] says faster (or slower) and
/// every candidate run is on that side of every run of the original, base and control together, by
/// the whole bar a verdict needs. `None` when anything is missing: fewer than [`EARLY_ROUNDS`] rounds,
/// sides of different lengths, an unusable run, or runs that overlap. Unequal or broken input never
/// stops a session early.
pub fn decisive(base: &[f64], candidate: &[f64], control: &[f64], min_gain: f64, seed: u64) -> Option<Early> {
    let rounds = base.len();
    if rounds < EARLY_ROUNDS || candidate.len() != rounds || control.len() != rounds {
        return None;
    }
    let ends = |xs: &[f64]| -> Option<(f64, f64)> {
        let (mut lo, mut hi) = (f64::INFINITY, 0.0_f64);
        for &x in xs {
            if !x.is_finite() || x <= 0.0 {
                return None;
            }
            if x < lo {
                lo = x;
            }
            if x > hi {
                hi = x;
            }
        }
        Some((lo, hi))
    };
    let (base_lo, base_hi) = ends(base)?;
    let (control_lo, control_hi) = ends(control)?;
    let (candidate_lo, candidate_hi) = ends(candidate)?;
    let (original_lo, original_hi) = (base_lo.min(control_lo), base_hi.max(control_hi));

    // Exact necessary bound before running any bootstrap: `noise` is always at least `NOISE_FLOOR`,
    // and `decisive` requires every candidate run to clear every original run by the full bar.
    let min_gain_ratio = gain_ratio(min_gain);
    let min_bar = (1.0 + NOISE_FLOOR).max(min_gain_ratio);
    let could_be_faster = candidate_hi * min_bar < original_lo;
    let could_be_slower = candidate_lo > original_hi * (1.0 + NOISE_FLOOR);
    if !could_be_faster && !could_be_slower {
        return None;
    }

    // Compute the main ratio bootstrap first: when `ci` already rules out both Faster and Slower
    // under `NOISE_FLOOR`, we skip the second (`noise`) bootstrap entirely.
    let ci = bootstrap_ratio(base, candidate, RESAMPLES, mix(seed, RATIO_SALT));
    if !ci.is_known() {
        return None;
    }
    let max_slower = 1.0 / (1.0 + NOISE_FLOOR);
    if (!could_be_faster || ci.low <= min_bar) && (!could_be_slower || ci.high >= max_slower) {
        return None;
    }

    let measured_noise = noise(base, control, mix(seed, NOISE_SALT));
    if measured_noise.is_nan() {
        return None;
    }
    let faster_above = (1.0 + measured_noise).max(min_gain_ratio);
    let slower_below = 1.0 / (1.0 + measured_noise);
    let standing = if ci.low > faster_above && candidate_hi * faster_above < original_lo {
        Standing::Faster
    } else if ci.high < slower_below && candidate_lo > original_hi * (1.0 + measured_noise) {
        Standing::Slower
    } else {
        return None;
    };
    let decision = Decision {
        speedup: ci.mid,
        ci_low: ci.low,
        ci_high: ci.high,
        noise: measured_noise,
        standing,
        more_runs_may_decide: false,
        judged: true,
        ignored_runs: 0,
    };
    Some(Early { decision, chance: separation_chance(2 * rounds, rounds) })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wobble(amount: f64, shift: usize, n: usize) -> Vec<f64> {
        const PATTERN: [f64; 7] = [-1.0, 0.6, 0.0, 0.9, -0.5, 0.3, -0.8];
        (0..n).map(|i| 1.0 + amount * PATTERN[(i + shift) % PATTERN.len()]).collect()
    }

    fn scaled(xs: &[f64], by: f64) -> Vec<f64> {
        xs.iter().map(|x| x * by).collect()
    }

    fn gauss(rng: &mut fastrand::Rng) -> f64 {
        let (u1, u2) = (1.0 - rng.f64(), rng.f64());
        (-2.0 * u1.ln()).sqrt() * (std::f64::consts::TAU * u2).cos()
    }

    /// Timings of one piece of code with log-normal wobble and an occasional slow run.
    fn runs(rng: &mut fastrand::Rng, n: usize, sd: f64, scale: f64) -> Vec<f64> {
        (0..n)
            .map(|_| {
                let t = scale * (sd * gauss(rng)).exp();
                if rng.f64() < 0.08 { t * (1.5 + 2.0 * rng.f64()) } else { t }
            })
            .collect()
    }

    #[test]
    fn the_chance_of_a_lucky_separation_is_one_over_the_number_of_splits() {
        assert_eq!(separation_chance(6, 3), 1.0 / 84.0);
        assert_eq!(separation_chance(8, 4), 1.0 / 495.0);
        assert_eq!(separation_chance(10, 5), 1.0 / 3003.0);
        assert_eq!(separation_chance(3, 3), 1.0 / 20.0);
        // every look from the first allowed round on, added up, stays under 0.25%
        let total: f64 = (EARLY_ROUNDS..=100).map(|k| separation_chance(2 * k, k)).sum();
        assert!(total < 0.0025, "{total}");
    }

    #[test]
    fn a_clear_win_is_settled_after_four_rounds_and_not_before() {
        let (b, c, k) = (wobble(0.01, 0, 4), scaled(&wobble(0.01, 3, 4), 0.5), wobble(0.01, 5, 4));
        assert!(decisive(&b[..3], &c[..3], &k[..3], 0.03, 1).is_none());
        let early = decisive(&b, &c, &k, 0.03, 1).expect("settled");
        assert_eq!(early.decision.standing, Standing::Faster);
        assert_eq!(early.chance, 1.0 / 495.0);
    }

    #[test]
    fn a_clear_loss_is_settled_too() {
        let early = decisive(&wobble(0.01, 0, 4), &scaled(&wobble(0.01, 3, 4), 1.6), &wobble(0.01, 5, 4), 0.03, 1)
            .expect("settled");
        assert_eq!(early.decision.standing, Standing::Slower);
        assert_eq!(early.chance, 1.0 / 495.0);
    }

    #[test]
    fn too_few_rounds_uneven_sides_or_a_broken_run_never_settle() {
        let (b, c, k) = (wobble(0.01, 0, 5), scaled(&wobble(0.01, 3, 5), 0.5), wobble(0.01, 5, 5));
        assert!(decisive(&b[..3], &c[..3], &k[..3], 0.03, 1).is_none());
        assert!(decisive(&b, &c[..4], &k, 0.03, 1).is_none());
        assert!(decisive(&b, &c, &k[..4], 0.03, 1).is_none());
        let mut broken = c.clone();
        broken[1] = 0.0;
        assert!(decisive(&b, &broken, &k, 0.03, 1).is_none());
        assert!(decisive(&b, &c, &k, 0.03, 1).is_some());
    }

    #[test]
    fn one_overlapping_run_keeps_the_session_going() {
        let (b, k) = (wobble(0.01, 0, 5), wobble(0.01, 5, 5));
        let mut c = scaled(&wobble(0.01, 3, 5), 0.5);
        c[3] = 1.0; // one candidate run as slow as the original
        assert!(decisive(&b, &c, &k, 0.03, 1).is_none());
        // a gain that only just reaches the bar is not settled either: every run has to clear it
        let modest = scaled(&wobble(0.01, 3, 5), 0.97);
        assert!(decisive(&b, &modest, &k, 0.03, 1).is_none());
        // while a clean 6% gain with 1% wobble is
        assert!(decisive(&b, &scaled(&wobble(0.01, 3, 5), 0.94), &k, 0.03, 1).is_some());
    }

    #[test]
    fn a_gain_under_the_minimum_is_never_settled_as_faster() {
        let (b, k) = (wobble(0.001, 0, 6), wobble(0.001, 5, 6));
        // a real, perfectly separated 2% gain is not worth a change under a 3% minimum
        assert!(decisive(&b, &scaled(&wobble(0.001, 3, 6), 0.98), &k, 0.03, 1).is_none());
        assert!(decisive(&b, &scaled(&wobble(0.001, 3, 6), 0.98), &k, 0.0, 1).is_some());
    }

    #[test]
    fn unchanged_code_is_almost_never_settled_and_never_more_often_than_the_bound() {
        let mut rng = fastrand::Rng::with_seed(20_261_220);
        let trials = 600;
        let mut wrong = 0;
        for t in 0..trials {
            // one session: look after every round from the first allowed one to the seventh
            let (b, c, k) = (runs(&mut rng, 7, 0.03, 1.0), runs(&mut rng, 7, 0.03, 1.0), runs(&mut rng, 7, 0.03, 1.0));
            if (EARLY_ROUNDS..=7).any(|n| decisive(&b[..n], &c[..n], &k[..n], 0.03, t).is_some()) {
                wrong += 1;
            }
        }
        // the bound is 0.25% of sessions for either direction, 0.5% together; noisy runs with a bar
        // to clear land far below it
        assert!(wrong * 100 <= trials, "{wrong} of {trials}");
    }

    #[test]
    fn a_big_win_is_settled_early_in_nearly_every_session() {
        let mut rng = fastrand::Rng::with_seed(7);
        let trials = 500;
        let mut early = 0;
        for t in 0..trials {
            let (b, c, k) = (runs(&mut rng, 4, 0.02, 1.0), runs(&mut rng, 4, 0.02, 0.2), runs(&mut rng, 4, 0.02, 1.0));
            if decisive(&b, &c, &k, 0.03, t).is_some_and(|e| e.decision.standing == Standing::Faster) {
                early += 1;
            }
        }
        assert!(early * 10 >= trials * 9, "{early} of {trials}");
    }
}
