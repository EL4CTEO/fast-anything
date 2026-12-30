//! The bootstrap: how sure are we of a ratio of two medians, and how much do two runs of the same
//! code differ on their own.

use crate::describe::{median_of_sorted, quantile};

/// The seed of a verification when the project pins no `proof.seed`. It is one fixed number, so the
/// same runs always give the same verdict, whatever order they were taken in. The intervals are
/// drawn from it, and the replay behind `noise` (see [`power`](crate::power)) draws its intervals
/// from it too: a replay with a seed of its own would answer for a verification that does not
/// exist.
pub const DEFAULT_SEED: u64 = 831_557;

/// How many resamples a verdict uses. Enough that the interval ends do not wobble with the seed.
pub const RESAMPLES: u32 = 2000;

/// The least noise ever reported: a share (0.005 is 0.5%). Two sets of runs can agree by luck;
/// this keeps luck from setting the bar at zero.
pub const NOISE_FLOOR: f64 = 0.005;

/// Lower and upper end of a 95% interval: the 2.5th and 97.5th percentile.
const LOW_Q: f64 = 0.025;
const HIGH_Q: f64 = 0.975;

/// A ratio with the 95% interval around it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Interval {
    /// The lower end.
    pub low: f64,
    /// The estimate itself (the ratio of the medians of the data as it is).
    pub mid: f64,
    /// The upper end.
    pub high: f64,
}

impl Interval {
    /// "Cannot tell": all three ends are NaN. Returned for empty or unusable input.
    pub const UNKNOWN: Interval = Interval { low: f64::NAN, mid: f64::NAN, high: f64::NAN };

    /// True when this is a real interval and not [`Interval::UNKNOWN`].
    pub fn is_known(&self) -> bool {
        self.low.is_finite() && self.mid.is_finite() && self.high.is_finite()
    }
}

/// Timings must be finite and above zero to make a ratio.
fn usable(xs: &[f64]) -> bool {
    !xs.is_empty() && xs.iter().all(|x| x.is_finite() && *x > 0.0)
}

/// Median of a resample of `xs` drawn with replacement; `buf` is scratch space of the same length.
///
/// The index is drawn as a `u32`, not a `usize`: fastrand builds a `usize` range from a different
/// generator width on 32-bit and 64-bit targets, which would make one seed give two answers.
fn resampled_median(xs: &[f64], buf: &mut [f64], rng: &mut fastrand::Rng) -> f64 {
    // a list of more than u32::MAX timings does not exist; the cap only keeps the draw in range
    let len = u32::try_from(xs.len()).unwrap_or(u32::MAX);
    for slot in buf.iter_mut() {
        *slot = xs[rng.u32(..len) as usize];
    }
    buf.sort_unstable_by(f64::total_cmp);
    median_of_sorted(buf)
}

/// Turn one seed into another, so the several bootstraps inside one verdict do not share a stream.
pub(crate) fn mix(seed: u64, salt: u64) -> u64 {
    let mut z = seed.wrapping_add(salt.wrapping_add(1).wrapping_mul(0x9E37_79B9_7F4A_7C15));
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// The ratio of medians `median(base) / median(candidate)` (2.0 means the candidate is twice as
/// fast) with a 95% percentile-bootstrap interval. Each side is resampled on its own, `resamples`
/// times, with a generator started from `seed`: the same input and seed always give the same answer,
/// on every platform (32-bit included).
///
/// The numbers are times, so they must be finite and above zero. An empty list, a bad number or
/// `resamples == 0` gives [`Interval::UNKNOWN`]. The interval always contains `mid`.
pub fn bootstrap_ratio(base: &[f64], candidate: &[f64], resamples: u32, seed: u64) -> Interval {
    if resamples == 0 || !usable(base) || !usable(candidate) {
        return Interval::UNKNOWN;
    }
    let mut sorted_base = base.to_vec();
    sorted_base.sort_unstable_by(f64::total_cmp);
    let mut sorted_candidate = candidate.to_vec();
    sorted_candidate.sort_unstable_by(f64::total_cmp);
    let mid = median_of_sorted(&sorted_base) / median_of_sorted(&sorted_candidate);

    let mut rng = fastrand::Rng::with_seed(seed);
    let mut base_buf = vec![0.0; base.len()];
    let mut candidate_buf = vec![0.0; candidate.len()];
    let mut ratios = Vec::with_capacity(resamples as usize);
    for _ in 0..resamples {
        let b = resampled_median(base, &mut base_buf, &mut rng);
        let c = resampled_median(candidate, &mut candidate_buf, &mut rng);
        ratios.push(b / c);
    }
    ratios.sort_unstable_by(f64::total_cmp);

    let low = quantile(&ratios, LOW_Q).min(mid);
    let high = quantile(&ratios, HIGH_Q).max(mid);
    let interval = Interval { low, mid, high };
    if interval.is_known() { interval } else { Interval::UNKNOWN }
}

/// How far two sets of runs of the SAME code differ, as a share: the larger distance from 1.0 of
/// the two ends of `bootstrap_ratio(a, b)`, never less than [`NOISE_FLOOR`]. 0.04 means two honest
/// measurements of unchanged code can look 4% apart. NaN when the ratio cannot be made (empty or
/// unusable input), so nobody mistakes "unknown" for "quiet".
pub fn noise(a: &[f64], b: &[f64], seed: u64) -> f64 {
    let ends = bootstrap_ratio(a, b, RESAMPLES, seed);
    if !ends.is_known() {
        return f64::NAN;
    }
    (ends.low - 1.0).abs().max((ends.high - 1.0).abs()).max(NOISE_FLOOR)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `(low, mid, high)` of `bootstrap_ratio(BASE, BASE * 0.9, 300, 12345)`.
    const PINNED: (f64, f64, f64) = (1.078_107_810_781_078, 1.0 / 0.9, 1.145_124_716_553_288);
    const BASE: [f64; 7] = [1.00, 1.02, 0.98, 1.01, 0.99, 1.03, 0.97];

    fn scaled(xs: &[f64], by: f64) -> Vec<f64> {
        xs.iter().map(|x| x * by).collect()
    }

    #[test]
    fn identical_samples_give_a_ratio_of_exactly_one() {
        let i = bootstrap_ratio(&[2.0; 5], &[2.0; 5], 500, 1);
        assert_eq!((i.low, i.mid, i.high), (1.0, 1.0, 1.0));
    }

    #[test]
    fn a_clear_two_times_speedup_has_an_interval_around_two() {
        let candidate = scaled(&BASE, 0.5);
        let i = bootstrap_ratio(&BASE, &candidate, RESAMPLES, 7);
        assert!((i.mid - 2.0).abs() < 1e-9, "{i:?}");
        assert!(i.low > 1.85 && i.low <= 2.0, "{i:?}");
        assert!(i.high >= 2.0 && i.high < 2.15, "{i:?}");
    }

    #[test]
    fn a_slowdown_gives_a_ratio_below_one() {
        let i = bootstrap_ratio(&BASE, &scaled(&BASE, 2.0), RESAMPLES, 3);
        assert!(i.high < 0.55 && (i.mid - 0.5).abs() < 1e-9, "{i:?}");
    }

    #[test]
    fn the_same_seed_gives_the_same_interval_and_another_seed_a_nearby_one() {
        let candidate = scaled(&BASE, 0.9);
        let a = bootstrap_ratio(&BASE, &candidate, RESAMPLES, 42);
        let b = bootstrap_ratio(&BASE, &candidate, RESAMPLES, 42);
        let c = bootstrap_ratio(&BASE, &candidate, RESAMPLES, 43);
        assert_eq!(a, b);
        assert_eq!(a.mid, c.mid);
        assert!((a.low - c.low).abs() < 0.03 && (a.high - c.high).abs() < 0.03, "{a:?} {c:?}");
    }

    #[test]
    fn the_interval_always_contains_the_estimate() {
        for seed in 0..50 {
            let mut rng = fastrand::Rng::with_seed(seed);
            let a: Vec<f64> = (0..5).map(|_| 1.0 + rng.f64()).collect();
            let b: Vec<f64> = (0..4).map(|_| 1.0 + rng.f64()).collect();
            let i = bootstrap_ratio(&a, &b, 200, seed);
            assert!(i.low <= i.mid && i.mid <= i.high, "{i:?}");
        }
    }

    #[test]
    fn a_wider_spread_gives_a_wider_interval() {
        let calm = [1.00, 1.01, 0.99, 1.00, 1.01, 0.99, 1.00];
        let jumpy = [1.00, 1.30, 0.80, 1.00, 1.25, 0.75, 1.00];
        let narrow = bootstrap_ratio(&calm, &calm, RESAMPLES, 5);
        let wide = bootstrap_ratio(&jumpy, &jumpy, RESAMPLES, 5);
        assert!(wide.high - wide.low > 5.0 * (narrow.high - narrow.low));
    }

    #[test]
    fn a_single_sample_per_side_still_gives_a_point() {
        let i = bootstrap_ratio(&[2.0], &[1.0], 100, 1);
        assert_eq!((i.low, i.mid, i.high), (2.0, 2.0, 2.0));
    }

    #[test]
    fn empty_or_unusable_input_cannot_be_told() {
        assert!(!bootstrap_ratio(&[], &[1.0], 100, 1).is_known());
        assert!(!bootstrap_ratio(&[1.0], &[], 100, 1).is_known());
        assert!(!bootstrap_ratio(&[1.0, f64::NAN], &[1.0], 100, 1).is_known());
        assert!(!bootstrap_ratio(&[1.0], &[f64::INFINITY], 100, 1).is_known());
        assert!(!bootstrap_ratio(&[1.0, 0.0], &[1.0], 100, 1).is_known());
        assert!(!bootstrap_ratio(&[1.0, -1.0], &[1.0], 100, 1).is_known());
        assert!(!bootstrap_ratio(&[1.0], &[1.0], 0, 1).is_known());
        let unknown = bootstrap_ratio(&[], &[], 100, 1);
        assert!(unknown.low.is_nan() && unknown.mid.is_nan() && unknown.high.is_nan());
    }

    #[test]
    fn noise_never_drops_below_the_floor() {
        assert_eq!(noise(&[1.0; 6], &[1.0; 6], 1), NOISE_FLOOR);
        let tiny = scaled(&BASE, 1.0001);
        assert!(noise(&[1.0; 6], &tiny[..6], 1) >= NOISE_FLOOR);
    }

    #[test]
    fn noise_grows_with_how_much_the_runs_differ() {
        let quiet = [1.000, 1.002, 0.999, 1.001, 1.000, 0.998, 1.001];
        let loud = [1.0, 1.2, 0.85, 1.1, 0.9, 1.25, 0.8];
        let q = noise(&quiet, &scaled(&quiet, 1.001), 9);
        let l = noise(&loud, &scaled(&loud, 1.001), 9);
        assert!(l > 10.0 * q, "{q} {l}");
        assert!(l > 0.1, "{l}");
    }

    #[test]
    fn noise_sees_a_real_shift_between_the_two_sets() {
        // "the same code" that measured 10% apart is at least 10% noise
        let n = noise(&BASE, &scaled(&BASE, 1.1), 2);
        assert!(n > 0.07, "{n}");
    }

    #[test]
    fn noise_of_unusable_input_is_nan_not_quiet() {
        assert!(noise(&[], &[1.0], 1).is_nan());
        assert!(noise(&[1.0], &[f64::NAN], 1).is_nan());
    }

    #[test]
    fn noise_is_repeatable_for_one_seed() {
        let b = scaled(&BASE, 1.01);
        assert_eq!(noise(&BASE, &b, 11), noise(&BASE, &b, 11));
    }

    #[test]
    fn a_seed_gives_these_exact_figures_on_every_platform() {
        // Pinned on purpose: the index draws must not depend on the pointer width, so the figures
        // for a seed are the same on a 32-bit build and a 64-bit one.
        let candidate = scaled(&BASE, 0.9);
        let i = bootstrap_ratio(&BASE, &candidate, 300, 12345);
        let again = bootstrap_ratio(&BASE, &candidate, 300, 12345);
        assert_eq!(i, again);
        let want = PINNED;
        assert!(
            (i.low - want.0).abs() < 1e-12 && (i.mid - want.1).abs() < 1e-12 && (i.high - want.2).abs() < 1e-12,
            "{i:?}"
        );
    }

    #[test]
    fn mixing_a_seed_changes_it_and_keeps_it_reproducible() {
        assert_eq!(mix(5, 1), mix(5, 1));
        assert_ne!(mix(5, 1), mix(5, 2));
        assert_ne!(mix(5, 1), mix(6, 1));
        assert_ne!(mix(0, 0), 0);
    }
}
