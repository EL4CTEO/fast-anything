//! The timing verdict: faster, slower or the same, with the numbers behind it.

use crate::bootstrap::{RESAMPLES, bootstrap_ratio, mix, noise};
use crate::describe::median;
use fa_core::proof::Standing;
use std::borrow::Cow;

/// Fewest runs on a side before a verdict is attempted. Below this the answer is always "same, run
/// more": three numbers cannot show their own spread.
pub const MIN_RUNS: usize = 3;

/// Added to the seed before the noise bootstrap, so it does not replay the main bootstrap's draws.
pub(crate) const NOISE_SALT: u64 = 1;
/// Added to the seed before the main bootstrap, for the same reason.
pub(crate) const RATIO_SALT: u64 = 2;

/// A timing verdict and the figures it rests on.
///
/// Fields that could not be worked out are 0.0 (never NaN), so a `Decision` can always be stored
/// and sent as JSON: `ci_low` and `ci_high` are 0.0 when there is no interval, `noise` is 0.0 when
/// it was not measured (a real noise is never below 0.5%), `speedup` is 0.0 when the two medians
/// cannot be divided.
///
/// Read `judged` before reading `standing`: a `Same` with `judged == false` means "could not tell",
/// not "no difference". An [`AbResult`] has no such flag; there `noise == 0.0` is the same signal
/// (see [`was_judged`]).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Decision {
    /// Median base time over median candidate time: 2.0 means twice as fast.
    pub speedup: f64,
    /// Lower end of the 95% interval of `speedup`.
    pub ci_low: f64,
    /// Upper end of the 95% interval of `speedup`.
    pub ci_high: f64,
    /// How far two sets of runs of the same code differ on this machine, as a share (0.02 is 2%).
    pub noise: f64,
    /// The verdict.
    pub standing: Standing,
    /// True when the answer is "same" only because there is not enough evidence yet: too few runs,
    /// or an estimate past a threshold whose interval is not. More runs may turn it into a verdict.
    pub more_runs_may_decide: bool,
    /// True when there were enough good runs on every side for the rules to be applied, so that
    /// `standing` is a real finding (a `Same` here really is "inside the noise"). False when there
    /// were too few runs, or a side had no usable run at all: `standing` is then only a placeholder.
    pub judged: bool,
    /// How many runs, over all three sides, were left out because they were not usable timings
    /// (NaN, infinite, zero or negative). A timer that rounded one run down to 0.0 costs that run,
    /// not the whole workload.
    pub ignored_runs: usize,
}

/// `x`, or 0.0 when it is not a number.
fn finite_or_zero(x: f64) -> f64 {
    if x.is_finite() { x } else { 0.0 }
}

/// The ratio a speedup has to beat for `min_gain` (a share of time saved) to be met:
/// `1 / (1 - min_gain)`. A negative gain asks for nothing; a gain of 100% or more, or a NaN, can
/// never be met, so nothing is "faster" then.
pub(crate) fn gain_ratio(min_gain: f64) -> f64 {
    if min_gain.is_nan() || min_gain >= 1.0 {
        f64::INFINITY
    } else if min_gain <= 0.0 {
        1.0
    } else {
        1.0 / (1.0 - min_gain)
    }
}

/// The usable timings of `xs`: finite and above zero. Anything else is a broken reading.
/// Borrows `xs` directly without allocating when every reading is usable.
fn usable_runs(xs: &[f64]) -> Cow<'_, [f64]> {
    if xs.iter().all(|x| x.is_finite() && *x > 0.0) {
        Cow::Borrowed(xs)
    } else {
        Cow::Owned(xs.iter().copied().filter(|x| x.is_finite() && *x > 0.0).collect())
    }
}

/// Decide whether `candidate` is faster, slower or the same as `base`, from wall times in seconds.
///
/// `control` is more runs of the base code taken in the same session; the noise is how far it
/// lands from `base` (see [`noise`]). `min_gain` is a share of time saved (0.03 is 3%); as a ratio
/// that is `1 / (1 - min_gain)`. The rules, with `[ci_low, ci_high]` the 95% bootstrap interval of
/// the speedup (see [`bootstrap_ratio`]):
///
/// - Faster only if `ci_low > max(1 + noise, 1 / (1 - min_gain))`: the whole interval is past both
///   the noise and the gain worth having.
/// - Slower only if `ci_high < 1 / (1 + noise)`: the whole interval is below what noise explains.
/// - Same otherwise. `more_runs_may_decide` is true when the point estimate is beyond one of those
///   lines but the interval is not.
///
/// Runs that are not usable timings (NaN, infinite, zero, negative) are left out and counted in
/// `ignored_runs`; the rest are judged. With fewer than [`MIN_RUNS`] usable runs on any side
/// (control included) the answer is Same, `judged` is false and `more_runs_may_decide` is true.
/// When a side had runs but none of them usable (a broken measurement) the answer is Same,
/// `judged` is false and `more_runs_may_decide` is false, because more runs will not repair it.
pub fn decide(base: &[f64], candidate: &[f64], control: &[f64], min_gain: f64, seed: u64) -> Decision {
    let (b, c, k) = (usable_runs(base), usable_runs(candidate), usable_runs(control));
    let ignored_runs = base.len() + candidate.len() + control.len() - b.len() - c.len() - k.len();
    let placeholder = |speedup: f64, more: bool| Decision {
        speedup: finite_or_zero(speedup),
        ci_low: 0.0,
        ci_high: 0.0,
        noise: 0.0,
        standing: Standing::Same,
        more_runs_may_decide: more,
        judged: false,
        ignored_runs,
    };

    let broken = |all: &[f64], good: &[f64]| !all.is_empty() && good.is_empty();
    if broken(base, &b) || broken(candidate, &c) || broken(control, &k) {
        return placeholder(0.0, false);
    }
    if b.len() < MIN_RUNS || c.len() < MIN_RUNS || k.len() < MIN_RUNS {
        // no interval from so few runs, but the plain ratio of medians is still worth showing
        return placeholder(bootstrap_ratio(&b, &c, 1, 0).mid, true);
    }

    let ci = bootstrap_ratio(&b, &c, RESAMPLES, mix(seed, RATIO_SALT));
    let noise = noise(&b, &k, mix(seed, NOISE_SALT));
    if !ci.is_known() || noise.is_nan() {
        // cannot happen with usable runs, but a verdict is never guessed
        return placeholder(ci.mid, false);
    }

    let faster_above = (1.0 + noise).max(gain_ratio(min_gain));
    let slower_below = 1.0 / (1.0 + noise);
    let standing = if ci.low > faster_above {
        Standing::Faster
    } else if ci.high < slower_below {
        Standing::Slower
    } else {
        Standing::Same
    };
    Decision {
        speedup: ci.mid,
        ci_low: ci.low,
        ci_high: ci.high,
        noise,
        standing,
        more_runs_may_decide: standing == Standing::Same && (ci.mid > faster_above || ci.mid < slower_below),
        judged: true,
        ignored_runs,
    }
}

/// Median candidate peak memory over median base peak memory, when both sides have real readings
/// (a median of zero means the platform did not measure it).
fn memory_ratio(base: &[u64], candidate: &[u64]) -> Option<f64> {
    let median_u64 = |xs: &[u64]| {
        if xs.len() <= 32 {
            let mut buf = [0.0_f64; 32];
            for (slot, &v) in buf[..xs.len()].iter_mut().zip(xs) {
                *slot = v as f64;
            }
            median(&buf[..xs.len()])
        } else {
            let floats: Vec<f64> = xs.iter().map(|x| *x as f64).collect();
            median(&floats)
        }
    };
    let (b, c) = (median_u64(base), median_u64(candidate));
    (b.is_finite() && c.is_finite() && b > 0.0 && c > 0.0).then_some(c / b)
}

/// Did peak memory stay within the allowed growth? Returns the ratio of the median candidate peak
/// to the median base peak and whether it is at most `1 + max_growth` (0.15 allows 15% more).
///
/// Without readings on both sides (an empty list, or a median of zero) there is nothing to judge:
/// the ratio is NaN and `within` is false, so unmeasured memory is never waved through. A caller
/// that wants to skip the check should test for the readings first.
pub fn memory_decide(base: &[u64], candidate: &[u64], max_growth: f64) -> (f64, bool) {
    match memory_ratio(base, candidate) {
        // a hair of slack, so 1.15 written two ways is the same limit
        Some(ratio) => (ratio, ratio <= 1.0 + max_growth + 1e-9),
        None => (f64::NAN, false),
    }
}

/// For a median peak that [`memory_decide`] found over the budget: may that be the scatter of the
/// readings? True when the 95% interval of the growth reaches below the limit, so that another
/// session could end the other way. It never makes a growth acceptable: it tells "too much memory" from "could not tell".
/// `original` are the peaks of every run of the original code, control included.
pub fn memory_unsettled(original: &[u64], candidate: &[u64], max_growth: f64, seed: u64) -> bool {
    let ends = if original.len() <= 32 && candidate.len() <= 32 {
        let mut a = [0.0_f64; 32];
        let mut b = [0.0_f64; 32];
        for (slot, &v) in a[..original.len()].iter_mut().zip(original) {
            *slot = v as f64;
        }
        for (slot, &v) in b[..candidate.len()].iter_mut().zip(candidate) {
            *slot = v as f64;
        }
        bootstrap_ratio(&a[..original.len()], &b[..candidate.len()], RESAMPLES, seed)
    } else {
        let a: Vec<f64> = original.iter().map(|x| *x as f64).collect();
        let b: Vec<f64> = candidate.iter().map(|x| *x as f64).collect();
        bootstrap_ratio(&a, &b, RESAMPLES, seed)
    };
    // the interval is of original over candidate, so its high end is the smallest growth
    ends.is_known() && ends.high * (1.0 + max_growth) >= 1.0
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A little deterministic wobble around 1.0, up to ±`amount`.
    fn wobble(amount: f64, shift: usize, n: usize) -> Vec<f64> {
        const PATTERN: [f64; 7] = [-1.0, 0.6, 0.0, 0.9, -0.5, 0.3, -0.8];
        (0..n).map(|i| 1.0 + amount * PATTERN[(i + shift) % PATTERN.len()]).collect()
    }

    fn scaled(xs: &[f64], by: f64) -> Vec<f64> {
        xs.iter().map(|x| x * by).collect()
    }

    /// A standard normal draw (Box-Muller).
    fn gauss(rng: &mut fastrand::Rng) -> f64 {
        let (u1, u2) = (1.0 - rng.f64(), rng.f64());
        (-2.0 * u1.ln()).sqrt() * (std::f64::consts::TAU * u2).cos()
    }

    /// `n` timings of one piece of code: log-normal wobble of about `sd`, and now and then a run
    /// that was slowed down by something else on the machine.
    fn runs(rng: &mut fastrand::Rng, n: usize, sd: f64, scale: f64) -> Vec<f64> {
        (0..n)
            .map(|_| {
                let t = scale * (sd * gauss(rng)).exp();
                if rng.f64() < 0.08 { t * (1.5 + 2.0 * rng.f64()) } else { t }
            })
            .collect()
    }

    #[test]
    fn identical_samples_are_the_same_with_a_speedup_of_one() {
        let xs = wobble(0.02, 0, 7);
        let d = decide(&xs, &xs, &xs, 0.03, 1);
        assert_eq!(d.speedup, 1.0);
        assert_eq!(d.standing, Standing::Same);
        assert!(d.ci_low <= 1.0 && d.ci_high >= 1.0);
        assert!(!d.more_runs_may_decide);
        assert!(d.judged && d.ignored_runs == 0);
    }

    #[test]
    fn a_clear_two_times_speedup_with_tight_samples_is_faster() {
        let base = wobble(0.01, 0, 7);
        let d = decide(&base, &scaled(&wobble(0.01, 3, 7), 0.5), &wobble(0.01, 5, 7), 0.03, 1);
        assert_eq!(d.standing, Standing::Faster, "{d:?}");
        assert!(d.ci_low > 1.9 && d.ci_high < 2.1, "{d:?}");
        assert!((d.speedup - 2.0).abs() < 0.05, "{d:?}");
        assert!(d.noise < 0.05, "{d:?}");
        assert!(!d.more_runs_may_decide);
    }

    #[test]
    fn a_two_percent_difference_under_five_percent_noise_is_the_same() {
        let base = wobble(0.05, 0, 7);
        let candidate = scaled(&wobble(0.05, 2, 7), 0.98);
        let control = wobble(0.05, 4, 7);
        let d = decide(&base, &candidate, &control, 0.0, 1);
        assert_eq!(d.standing, Standing::Same, "{d:?}");
        assert!(d.noise > 0.02, "{d:?}");
    }

    #[test]
    fn a_clear_slowdown_is_slower() {
        let base = wobble(0.01, 0, 7);
        let d = decide(&base, &scaled(&wobble(0.01, 3, 7), 1.5), &wobble(0.01, 5, 7), 0.03, 1);
        assert_eq!(d.standing, Standing::Slower, "{d:?}");
        assert!(d.ci_high < 0.7 && d.speedup < 0.7, "{d:?}");
    }

    #[test]
    fn min_gain_is_respected() {
        let base = wobble(0.001, 0, 7);
        let candidate = scaled(&wobble(0.001, 3, 7), 0.98);
        let control = wobble(0.001, 5, 7);
        // a real 2% gain (a speedup of 1.0204) is more than the noise floor of 0.5%...
        let any = decide(&base, &candidate, &control, 0.0, 1);
        assert_eq!(any.standing, Standing::Faster, "{any:?}");
        assert!(any.speedup > 1.02 && any.speedup < 1.021, "{any:?}");
        // ...but under a 3% minimum it is not enough, and more runs will not change that
        let strict = decide(&base, &candidate, &control, 0.03, 1);
        assert_eq!(strict.standing, Standing::Same, "{strict:?}");
        assert!(!strict.more_runs_may_decide, "{strict:?}");
        // and a 1% minimum is met
        assert_eq!(decide(&base, &candidate, &control, 0.01, 1).standing, Standing::Faster);
    }

    #[test]
    fn the_gain_must_be_cleared_by_the_whole_interval_not_just_the_estimate() {
        let base = wobble(0.001, 0, 7);
        let control = wobble(0.001, 5, 7);
        // 3% faster is right on the 3% line: the lower end of the interval cannot be above it
        let d = decide(&base, &scaled(&wobble(0.001, 3, 7), 0.97), &control, 0.03, 1);
        assert_eq!(d.standing, Standing::Same, "{d:?}");
        // 5% faster clears it
        let d = decide(&base, &scaled(&wobble(0.001, 3, 7), 0.95), &control, 0.03, 1);
        assert_eq!(d.standing, Standing::Faster, "{d:?}");
    }

    #[test]
    fn a_minimum_gain_that_can_never_be_met_means_never_faster() {
        let base = wobble(0.01, 0, 7);
        let fast = scaled(&wobble(0.01, 3, 7), 0.01);
        let control = wobble(0.01, 5, 7);
        assert_eq!(decide(&base, &fast, &control, 1.0, 1).standing, Standing::Same);
        assert_eq!(decide(&base, &fast, &control, 2.0, 1).standing, Standing::Same);
        assert_eq!(decide(&base, &fast, &control, f64::NAN, 1).standing, Standing::Same);
        assert_eq!(decide(&base, &fast, &control, 0.5, 1).standing, Standing::Faster);
        // a negative gain asks for nothing
        assert_eq!(decide(&base, &fast, &control, -1.0, 1).standing, Standing::Faster);
    }

    #[test]
    fn min_gain_does_not_hold_back_a_slowdown() {
        let base = wobble(0.01, 0, 7);
        let slow = scaled(&wobble(0.01, 3, 7), 1.04);
        let control = wobble(0.01, 5, 7);
        for g in [0.0, 0.03, 0.5] {
            assert_eq!(decide(&base, &slow, &control, g, 1).standing, Standing::Slower, "g {g}");
        }
    }

    #[test]
    fn one_run_ten_times_slower_does_not_flip_the_verdict() {
        let base = wobble(0.02, 0, 7);
        let control = wobble(0.02, 5, 7);
        // same code, with one wild run on either side
        let mut wild_candidate = wobble(0.02, 3, 7);
        wild_candidate[2] *= 10.0;
        assert_eq!(decide(&base, &wild_candidate, &control, 0.03, 1).standing, Standing::Same);
        let mut wild_base = base.clone();
        wild_base[4] *= 10.0;
        assert_eq!(decide(&wild_base, &wobble(0.02, 3, 7), &control, 0.03, 1).standing, Standing::Same);
        // a real 2x speedup survives a wild run too
        let mut halved = scaled(&wobble(0.02, 3, 7), 0.5);
        halved[2] *= 10.0;
        let d = decide(&base, &halved, &control, 0.03, 1);
        assert_eq!(d.standing, Standing::Faster, "{d:?}");
        // and so does a real slowdown
        let mut doubled = scaled(&wobble(0.02, 3, 7), 2.0);
        doubled[6] *= 10.0;
        assert_eq!(decide(&base, &doubled, &control, 0.03, 1).standing, Standing::Slower);
    }

    #[test]
    fn a_growth_the_readings_cannot_place_is_told_from_a_real_one() {
        const MIB: u64 = 1 << 20;
        // a small Go program, 14.4 MiB, and an edit that builds a map in it: small, steady and real
        let tight = |mid: u64| [mid - MIB / 4, mid, mid, mid + MIB / 8, mid, mid - MIB / 8, mid + MIB / 4];
        let original: Vec<u64> = [tight(14 * MIB + MIB / 2), tight(14 * MIB + MIB / 2)].concat();
        assert!(!memory_decide(&original, &tight(17 * MIB), 0.15).1);
        assert!(!memory_unsettled(&original, &tight(17 * MIB), 0.15, 1));
        // the same medians from a program that takes 14 or 20 MiB from run to run
        let loose: [u64; 7] = [14, 20, 17, 14, 20, 14, 20].map(|x| x * MIB);
        let around: Vec<u64> = [14, 20, 14, 14, 20, 14, 20, 14, 14, 20, 14, 14, 20, 14].map(|x| x * MIB).to_vec();
        assert!(!memory_decide(&around, &loose, 0.15).1 && memory_unsettled(&around, &loose, 0.15, 1));
        // no readings say nothing
        assert!(!memory_unsettled(&[], &tight(14 * MIB), 0.15, 1));
    }

    #[test]
    fn the_same_seed_gives_the_same_decision() {
        let base = wobble(0.04, 0, 9);
        let candidate = scaled(&wobble(0.04, 3, 9), 0.93);
        let control = wobble(0.04, 5, 9);
        let a = decide(&base, &candidate, &control, 0.03, 99);
        assert_eq!(a, decide(&base, &candidate, &control, 0.03, 99));
    }

    #[test]
    fn fewer_than_three_runs_on_a_side_is_same_and_asks_for_more() {
        let good = wobble(0.01, 0, 7);
        let fast = scaled(&good, 0.5);
        for (b, c, k) in
            [(&good[..2], &fast[..], &good[..]), (&good[..], &fast[..2], &good[..]), (&good[..], &fast[..], &good[..2])]
        {
            let d = decide(b, c, k, 0.03, 1);
            assert_eq!(d.standing, Standing::Same);
            assert!(d.more_runs_may_decide && !d.judged);
        }
        let none = decide(&[], &[], &[], 0.03, 1);
        assert_eq!((none.standing, none.more_runs_may_decide), (Standing::Same, true));
        assert_eq!((none.speedup, none.ci_low, none.ci_high, none.noise), (0.0, 0.0, 0.0, 0.0));
        // two runs a side still show the plain ratio, and never an interval
        let two = decide(&[2.0, 2.0], &[1.0, 1.0], &[2.0, 2.0], 0.03, 1);
        assert_eq!((two.speedup, two.ci_low, two.ci_high), (2.0, 0.0, 0.0));
    }

    #[test]
    fn exactly_three_runs_a_side_can_already_decide() {
        let base = [1.0, 1.0, 1.0];
        let d = decide(&base, &[0.5, 0.5, 0.5], &base, 0.03, 1);
        assert_eq!(d.standing, Standing::Faster);
    }

    #[test]
    fn a_broken_side_is_same_not_judged_and_does_not_ask_for_more() {
        let good = wobble(0.01, 0, 7);
        for bad in [[f64::NAN; 7], [0.0; 7], [-1.0; 7], [f64::INFINITY; 7]] {
            for d in [
                decide(&bad, &good, &good, 0.03, 1),
                decide(&good, &bad, &good, 0.03, 1),
                decide(&good, &good, &bad, 0.03, 1),
            ] {
                assert_eq!(d.standing, Standing::Same);
                assert!(!d.more_runs_may_decide && !d.judged, "{d:?}");
                assert_eq!(d.ignored_runs, 7);
                for x in [d.speedup, d.ci_low, d.ci_high, d.noise] {
                    assert!(x.is_finite(), "{d:?}");
                }
                assert_eq!(d.noise, 0.0);
            }
        }
    }

    #[test]
    fn one_bad_run_is_left_out_and_does_not_throw_the_workload_away() {
        let base = wobble(0.01, 0, 9);
        let control = wobble(0.01, 5, 9);
        let fast = scaled(&wobble(0.01, 3, 9), 0.5);
        let clean = decide(&base, &fast, &control, 0.03, 1);
        assert!(clean.judged && clean.ignored_runs == 0);
        assert_eq!(clean.standing, Standing::Faster);
        // a timer that rounded one run down to zero, a NaN and a negative time, on different sides
        let (mut b, mut c, mut k) = (base.clone(), fast.clone(), control.clone());
        b[2] = 0.0;
        c[4] = f64::NAN;
        k[0] = -0.5;
        let d = decide(&b, &c, &k, 0.03, 1);
        assert_eq!(d.ignored_runs, 3);
        assert!(d.judged && d.standing == Standing::Faster, "{d:?}");
        assert!((d.speedup - 2.0).abs() < 0.1, "{d:?}");
        // the other way round, a bad run must not fake a verdict either
        let mut same_b = wobble(0.02, 0, 9);
        same_b[1] = 0.0;
        let d = decide(&same_b, &wobble(0.02, 3, 9), &wobble(0.02, 5, 9), 0.03, 1);
        assert!(d.judged && d.standing == Standing::Same && d.ignored_runs == 1, "{d:?}");
    }

    #[test]
    fn leaving_bad_runs_out_can_leave_too_few_and_then_more_runs_help() {
        let good = wobble(0.01, 0, 7);
        let mut thin = vec![0.0, f64::NAN, 1.0, 1.01];
        let d = decide(&thin, &good, &good, 0.03, 1);
        assert_eq!((d.standing, d.judged, d.more_runs_may_decide, d.ignored_runs), (Standing::Same, false, true, 2));
        // a plain ratio of medians is still shown
        assert!(d.speedup > 0.0 && d.ci_low == 0.0 && d.ci_high == 0.0);
        thin.push(1.02);
        assert!(decide(&thin, &good, &good, 0.03, 1).judged);
    }

    #[test]
    fn only_a_judged_decision_says_same_with_confidence() {
        let xs = wobble(0.02, 0, 7);
        assert!(decide(&xs, &xs, &xs, 0.03, 1).judged);
        assert!(!decide(&xs[..2], &xs, &xs, 0.03, 1).judged);
        assert!(!decide(&[], &[], &[], 0.03, 1).judged);
    }

    #[test]
    fn a_decision_is_always_made_of_finite_numbers() {
        let xs = wobble(0.03, 0, 7);
        for d in [
            decide(&xs, &xs, &xs, 0.03, 4),
            decide(&[], &xs, &xs, 0.03, 4),
            decide(&xs, &scaled(&xs, 0.1), &xs, 0.03, 4),
        ] {
            for x in [d.speedup, d.ci_low, d.ci_high, d.noise] {
                assert!(x.is_finite(), "{d:?}");
            }
        }
    }

    #[test]
    fn an_estimate_past_the_line_with_an_interval_that_is_not_asks_for_more_runs() {
        // the original is steady; the candidate is jumpy, so its median is uncertain
        let base = wobble(0.001, 0, 7);
        let control = wobble(0.001, 5, 7);
        let jumpy_fast = [1.2, 0.7, 0.8, 1.1, 0.85, 1.0, 0.8];
        let d = decide(&base, &jumpy_fast, &control, 0.03, 1);
        assert!(d.speedup > 1.1, "{d:?}");
        assert_eq!(d.standing, Standing::Same, "{d:?}");
        assert!(d.more_runs_may_decide, "{d:?}");

        let jumpy_slow = [0.8, 1.3, 1.2, 0.9, 1.15, 1.0, 1.2];
        let d = decide(&base, &jumpy_slow, &control, 0.03, 1);
        assert!(d.speedup < 0.9, "{d:?}");
        assert_eq!(d.standing, Standing::Same, "{d:?}");
        assert!(d.more_runs_may_decide, "{d:?}");
    }

    #[test]
    fn a_verdict_never_asks_for_more_runs() {
        let base = wobble(0.01, 0, 7);
        let control = wobble(0.01, 5, 7);
        for by in [0.5, 2.0] {
            let d = decide(&base, &scaled(&wobble(0.01, 3, 7), by), &control, 0.03, 1);
            assert_ne!(d.standing, Standing::Same);
            assert!(!d.more_runs_may_decide);
        }
    }

    #[test]
    fn a_noisy_control_makes_a_modest_gain_hard_to_believe() {
        let base = wobble(0.01, 0, 7);
        let candidate = scaled(&wobble(0.01, 3, 7), 0.9);
        let quiet = wobble(0.01, 5, 7);
        // the original against itself swings by 25% in this session
        let loud = [1.0, 1.3, 0.8, 1.25, 0.85, 1.2, 0.9];
        assert_eq!(decide(&base, &candidate, &quiet, 0.03, 1).standing, Standing::Faster);
        let d = decide(&base, &candidate, &loud, 0.03, 1);
        assert_eq!(d.standing, Standing::Same, "{d:?}");
        assert!(d.noise > 0.1, "{d:?}");
    }

    #[test]
    fn memory_within_the_limit() {
        let (ratio, within) = memory_decide(&[100, 100, 100], &[110, 112, 108], 0.15);
        assert!((ratio - 1.1).abs() < 1e-12 && within);
        // right on the limit counts as within, however the 1.15 is rounded
        assert!(memory_decide(&[100], &[115], 0.15).1);
        assert!(memory_decide(&[1_000_000_000], &[1_150_000_000], 0.15).1);
        assert!(!memory_decide(&[100], &[116], 0.15).1);
        assert!(memory_decide(&[100], &[60], 0.15).1);
    }

    #[test]
    fn memory_uses_the_median_so_one_spike_does_not_count() {
        let base = [100, 100, 100, 100, 100];
        let (ratio, within) = memory_decide(&base, &[100, 100, 100, 100, 900], 0.15);
        assert_eq!(ratio, 1.0);
        assert!(within);
        let (ratio, within) = memory_decide(&base, &[100, 300, 300, 300, 100], 0.15);
        assert_eq!(ratio, 3.0);
        assert!(!within);
        // an even count takes the mean of the two middle readings
        assert_eq!(memory_decide(&[100, 100], &[100, 140], 0.5).0, 1.2);
    }

    #[test]
    fn memory_with_no_readings_is_unknown_and_not_within() {
        for (base, candidate) in [(vec![], vec![1]), (vec![1], vec![]), (vec![0], vec![5]), (vec![5], vec![0])] {
            let (ratio, within) = memory_decide(&base, &candidate, 0.15);
            assert!(ratio.is_nan() && !within, "{base:?} {candidate:?}");
        }
    }

    #[test]
    fn memory_growth_of_zero_means_no_growth_at_all() {
        assert!(memory_decide(&[100], &[100], 0.0).1);
        assert!(!memory_decide(&[100], &[101], 0.0).1);
        assert!(!memory_decide(&[100], &[100], f64::NAN).1);
    }

    /// How the runs of one piece of code scatter, for the false-alarm tests.
    #[derive(Clone, Copy, Debug)]
    enum Noise {
        /// Log-normal wobble of about this much, with the odd slowed-down run.
        Lognormal(f64),
        /// Two speeds, like a CPU that steps between two frequencies: 1.0 or 1.3 at even odds.
        Bimodal,
        /// A heavy tail: most runs close to 1.0, now and then a very slow one (Pareto, alpha 1.5).
        HeavyTail,
    }

    fn noisy_runs(rng: &mut fastrand::Rng, n: usize, noise: Noise) -> Vec<f64> {
        match noise {
            Noise::Lognormal(sd) => runs(rng, n, sd, 1.0),
            Noise::Bimodal => (0..n).map(|_| if rng.bool() { 1.0 } else { 1.3 }).collect(),
            Noise::HeavyTail => (0..n).map(|_| 1.0 + 0.02 * ((1.0 - rng.f64()).powf(-1.0 / 1.5) - 1.0)).collect(),
        }
    }

    /// Runs the same-code comparison on 500 seeds and counts how often a verdict is wrong.
    fn false_alarms_with(n: usize, noise: Noise, min_gain: f64) -> (usize, usize) {
        let (mut faster, mut slower) = (0, 0);
        for seed in 0..500u64 {
            let mut rng = fastrand::Rng::with_seed(seed);
            let base = noisy_runs(&mut rng, n, noise);
            let candidate = noisy_runs(&mut rng, n, noise);
            let control = noisy_runs(&mut rng, n, noise);
            match decide(&base, &candidate, &control, min_gain, seed).standing {
                Standing::Faster => faster += 1,
                Standing::Slower => slower += 1,
                Standing::Same => {}
            }
        }
        (faster, slower)
    }

    fn false_alarms(n: usize, sd: f64, min_gain: f64) -> (usize, usize) {
        false_alarms_with(n, Noise::Lognormal(sd), min_gain)
    }

    #[test]
    fn an_a_a_comparison_of_noisy_runs_almost_never_comes_out_faster_or_slower() {
        // the default seven runs, a very jumpy machine with few runs, a long session on a quiet one
        for (n, sd) in [(7, 0.05), (5, 0.15), (11, 0.02)] {
            // even with no minimum gain at all, the noise alone has to hold the line
            let (faster, slower) = false_alarms(n, sd, 0.0);
            let rate = (faster + slower) as f64 / 500.0;
            assert!(rate < 0.05, "n {n} sd {sd}: faster {faster} slower {slower} of 500 ({rate:.3})");
        }
    }

    #[test]
    fn an_a_a_comparison_holds_with_the_smallest_samples_and_skewed_noise() {
        // three and four runs a side, and noise that is not bell shaped: two-speed timings and a
        // heavy tail. No minimum gain, so only the noise rule stands between us and a false alarm.
        for noise in [Noise::Lognormal(0.05), Noise::Bimodal, Noise::HeavyTail] {
            for n in [3, 4, 5, 7] {
                let (faster, slower) = false_alarms_with(n, noise, 0.0);
                let rate = (faster + slower) as f64 / 500.0;
                assert!(rate < 0.05, "{noise:?} n {n}: faster {faster} slower {slower} of 500 ({rate:.3})");
            }
        }
    }

    #[test]
    fn with_the_usual_minimum_gain_false_alarms_are_rarer_still() {
        let (faster, slower) = false_alarms(7, 0.05, 0.03);
        assert!(faster + slower <= 10, "faster {faster} slower {slower} of 500");
    }

    #[test]
    fn a_real_fifteen_percent_gain_is_usually_found() {
        // eleven runs a side, 3% wobble and the odd slowed-down run
        let mut found = 0;
        for seed in 0..200u64 {
            let mut rng = fastrand::Rng::with_seed(seed);
            let base = runs(&mut rng, 11, 0.03, 1.0);
            let candidate = runs(&mut rng, 11, 0.03, 0.85);
            let control = runs(&mut rng, 11, 0.03, 1.0);
            if decide(&base, &candidate, &control, 0.03, seed).standing == Standing::Faster {
                found += 1;
            }
        }
        assert!(found >= 150, "found only {found} of 200");
    }
}
