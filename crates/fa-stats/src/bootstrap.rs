//! The bootstrap: how sure are we of a ratio of two medians, and how much do two runs of the same
//! code differ on their own.

use crate::describe::median_of_sorted;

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

/// Branchless compare-exchange for strictly positive finite `f64` values (compiles to `minsd`/`maxsd`).
#[inline(always)]
fn ce(buf: &mut [f64], i: usize, j: usize) {
    let a = buf[i];
    let b = buf[j];
    let (lo, hi) = if a > b { (b, a) } else { (a, b) };
    buf[i] = lo;
    buf[j] = hi;
}

/// Sorts a small fixed-size array of positive finite `f64` values in registers using optimal
/// sorting networks (verified exhaustively by the 0-1 principle in tests).
#[inline(always)]
fn sort_small<const N: usize>(buf: &mut [f64; N]) {
    match N {
        2 => {
            ce(buf, 0, 1);
        }
        3 => {
            ce(buf, 0, 2);
            ce(buf, 0, 1);
            ce(buf, 1, 2);
        }
        4 => {
            ce(buf, 0, 2);
            ce(buf, 1, 3);
            ce(buf, 0, 1);
            ce(buf, 2, 3);
            ce(buf, 1, 2);
        }
        5 => {
            ce(buf, 0, 3);
            ce(buf, 1, 4);
            ce(buf, 0, 2);
            ce(buf, 1, 3);
            ce(buf, 0, 1);
            ce(buf, 2, 4);
            ce(buf, 1, 2);
            ce(buf, 3, 4);
            ce(buf, 2, 3);
        }
        6 => {
            ce(buf, 0, 5);
            ce(buf, 1, 3);
            ce(buf, 2, 4);
            ce(buf, 1, 2);
            ce(buf, 3, 4);
            ce(buf, 0, 3);
            ce(buf, 2, 5);
            ce(buf, 0, 1);
            ce(buf, 2, 3);
            ce(buf, 4, 5);
            ce(buf, 1, 2);
            ce(buf, 3, 4);
        }
        7 => {
            ce(buf, 0, 6);
            ce(buf, 2, 3);
            ce(buf, 4, 5);
            ce(buf, 0, 2);
            ce(buf, 1, 4);
            ce(buf, 3, 6);
            ce(buf, 0, 1);
            ce(buf, 2, 5);
            ce(buf, 3, 4);
            ce(buf, 1, 2);
            ce(buf, 4, 6);
            ce(buf, 2, 3);
            ce(buf, 4, 5);
            ce(buf, 1, 2);
            ce(buf, 3, 4);
            ce(buf, 5, 6);
        }
        8 => {
            ce(buf, 0, 2);
            ce(buf, 1, 3);
            ce(buf, 4, 6);
            ce(buf, 5, 7);
            ce(buf, 0, 4);
            ce(buf, 1, 5);
            ce(buf, 2, 6);
            ce(buf, 3, 7);
            ce(buf, 0, 1);
            ce(buf, 2, 3);
            ce(buf, 4, 5);
            ce(buf, 6, 7);
            ce(buf, 2, 4);
            ce(buf, 3, 5);
            ce(buf, 1, 4);
            ce(buf, 3, 6);
            ce(buf, 1, 2);
            ce(buf, 3, 4);
            ce(buf, 5, 6);
        }
        9 => {
            ce(buf, 0, 3);
            ce(buf, 1, 7);
            ce(buf, 2, 5);
            ce(buf, 4, 8);
            ce(buf, 0, 7);
            ce(buf, 2, 4);
            ce(buf, 3, 8);
            ce(buf, 5, 6);
            ce(buf, 0, 2);
            ce(buf, 1, 3);
            ce(buf, 4, 5);
            ce(buf, 7, 8);
            ce(buf, 1, 4);
            ce(buf, 3, 6);
            ce(buf, 5, 7);
            ce(buf, 0, 1);
            ce(buf, 2, 4);
            ce(buf, 3, 5);
            ce(buf, 6, 8);
            ce(buf, 2, 3);
            ce(buf, 4, 5);
            ce(buf, 6, 7);
            ce(buf, 1, 2);
            ce(buf, 3, 4);
            ce(buf, 5, 6);
        }
        _ => buf.sort_unstable_by(f64::total_cmp),
    }
}

/// Optimal 6-comparison branchless median-of-5 selection network for positive finite `f64`s:
/// eliminates the global minimum (rank 0), replaces it with `buf[4]` while preserving pair order
/// `(c <= d)`, eliminates the minimum of the remaining four (rank 1), leaving `(b, c, d)` with
/// `c <= d`, whose exact minimum is `b.min(c)`. Verified by the 0-1 principle in tests.
#[inline(always)]
fn median5_select(buf: &mut [f64; 5]) -> f64 {
    let (a, b) = if buf[0] > buf[1] { (buf[1], buf[0]) } else { (buf[0], buf[1]) };
    let (c, d) = if buf[2] > buf[3] { (buf[3], buf[2]) } else { (buf[2], buf[3]) };
    let (b, c, d) = if a > c { (d, a, b) } else { (b, c, d) };
    let (a, b) = if b > buf[4] { (buf[4], b) } else { (b, buf[4]) };
    let (b, c) = if a > c { (d, a) } else { (b, c) };
    b.min(c)
}

/// Draws `N` elements with replacement from `xs`, finds the exact median in registers (using a
/// 6-compare-exchange branchless selection network for `N = 5` and [`sort_small`] otherwise).
#[inline(always)]
fn resampled_median_small<const N: usize>(xs: &[f64], rng: &mut fastrand::Rng) -> f64 {
    let len = u32::try_from(N).unwrap_or(u32::MAX);
    let mut buf = [0.0_f64; N];
    for slot in &mut buf {
        *slot = xs[rng.u32(..len) as usize];
    }
    if N == 5 {
        let mut b5 = [buf[0], buf[1], buf[2], buf[3], buf[4]];
        return median5_select(&mut b5);
    }
    sort_small(&mut buf);
    if N & 1 == 1 { buf[N / 2] } else { (buf[N / 2 - 1] + buf[N / 2]) / 2.0 }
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

/// Exact median of a fixed-size slice of positive finite `f64`s using stack/register network.
#[inline(always)]
fn median_const<const N: usize>(xs: &[f64]) -> f64 {
    let mut buf = [0.0_f64; N];
    buf.copy_from_slice(&xs[..N]);
    sort_small(&mut buf);
    if N & 1 == 1 { buf[N / 2] } else { (buf[N / 2 - 1] + buf[N / 2]) / 2.0 }
}

/// Runs `resamples` bootstrap iterations when both sides have small lengths (`<= 9`), keeping
/// every resample buffer in registers with zero heap allocations per resample.
macro_rules! bootstrap_small_arm {
    ($nb:expr, $nc:expr, $base:expr, $candidate:expr, $resamples:expr, $rng:expr, $ratios:expr, [ $($n:literal),+ ]) => {
        match ($nb, $nc) {
            $(
                ($n, $n) => {
                    for _ in 0..$resamples {
                        let b = resampled_median_small::<$n>($base, &mut $rng);
                        let c = resampled_median_small::<$n>($candidate, &mut $rng);
                        $ratios.push(b / c);
                    }
                }
            )+
            _ => {
                let mut base_buf = [0.0_f64; 9];
                let mut candidate_buf = [0.0_f64; 9];
                for _ in 0..$resamples {
                    let b = resampled_median($base, &mut base_buf[..$nb], &mut $rng);
                    let c = resampled_median($candidate, &mut candidate_buf[..$nc], &mut $rng);
                    $ratios.push(b / c);
                }
            }
        }
    };
}

/// O(n) counting selection per resample using a single cache-line stack histogram (`[u8; 64]`)
/// for medium sizes (`10..=64`).
fn bootstrap_ratio_ranked_stack(
    base: &[f64],
    candidate: &[f64],
    resamples: u32,
    rng: &mut fastrand::Rng,
    ratios: &mut Vec<f64>,
) {
    let build_rank = |xs: &[f64]| -> ([f64; 64], [u8; 64]) {
        let n = xs.len();
        let mut order = [0usize; 64];
        for (i, slot) in order[..n].iter_mut().enumerate() {
            *slot = i;
        }
        order[..n].sort_unstable_by(|&i, &j| xs[i].total_cmp(&xs[j]));
        let mut sorted = [0.0_f64; 64];
        let mut rank = [0u8; 64];
        for (r, &orig) in order[..n].iter().enumerate() {
            sorted[r] = xs[orig];
            rank[orig] = u8::try_from(r).unwrap_or(u8::MAX);
        }
        (sorted, rank)
    };
    let (sb, rb) = build_rank(base);
    let (sc, rc) = build_rank(candidate);
    let nb = base.len();
    let nc = candidate.len();
    let lb = u32::try_from(nb).unwrap_or(u32::MAX);
    let lc = u32::try_from(nc).unwrap_or(u32::MAX);
    let mut cb = [0u8; 64];
    let mut cc = [0u8; 64];
    let odd_b = nb & 1 == 1;
    let odd_c = nc & 1 == 1;
    let half_b = nb / 2;
    let half_c = nc / 2;

    let pick = |sorted: &[f64],
                rank: &[u8],
                counts: &mut [u8],
                len: u32,
                odd: bool,
                half: usize,
                rng: &mut fastrand::Rng|
     -> f64 {
        counts.fill(0);
        for _ in 0..sorted.len() {
            let idx = rng.u32(..len) as usize;
            counts[rank[idx] as usize] += 1;
        }
        if odd {
            let target = half + 1;
            let mut cum = 0usize;
            for (idx, &cnt) in counts.iter().enumerate() {
                cum += cnt as usize;
                if cum >= target {
                    return sorted[idx];
                }
            }
        } else {
            let lo_target = half;
            let mut cum = 0usize;
            let mut idx = 0usize;
            while idx < sorted.len() {
                cum += counts[idx] as usize;
                if cum >= lo_target {
                    break;
                }
                idx += 1;
            }
            // Branchless handling of `cum == lo_target` vs `cum > lo_target`:
            // if `cum > lo_target` (need_next == 0), force `c = 1` so the loop exits immediately
            // with `j == idx`, giving `(sorted[idx] + sorted[idx]) / 2.0 == sorted[idx]`.
            let need_next = usize::from(cum == lo_target);
            let mut j = idx + need_next;
            let mut c = if need_next == 0 { 1u8 } else { counts[j] };
            while c == 0 {
                j += 1;
                c = counts[j];
            }
            return (sorted[idx] + sorted[j]) / 2.0;
        }
        f64::NAN
    };

    for _ in 0..resamples {
        let b = pick(&sb[..nb], &rb[..nb], &mut cb[..nb], lb, odd_b, half_b, rng);
        let c = pick(&sc[..nc], &rc[..nc], &mut cc[..nc], lc, odd_c, half_c, rng);
        ratios.push(b / c);
    }
}

/// O(n) counting selection per resample for larger sample sizes (`n > 64`). Each side is sorted
/// once into `(sorted, rank)` so each resample counts occurrences per sorted rank in O(n) instead
/// of sorting `n` floats in O(n log n).
fn bootstrap_ratio_ranked(
    base: &[f64],
    candidate: &[f64],
    resamples: u32,
    rng: &mut fastrand::Rng,
    ratios: &mut Vec<f64>,
) {
    let build_rank = |xs: &[f64]| -> (Vec<f64>, Vec<usize>) {
        let n = xs.len();
        let mut order: Vec<usize> = (0..n).collect();
        order.sort_unstable_by(|&i, &j| xs[i].total_cmp(&xs[j]));
        let sorted: Vec<f64> = order.iter().map(|&i| xs[i]).collect();
        let mut rank = vec![0usize; n];
        for (r, &orig) in order.iter().enumerate() {
            rank[orig] = r;
        }
        (sorted, rank)
    };
    let (sb, rb) = build_rank(base);
    let (sc, rc) = build_rank(candidate);
    let nb = base.len();
    let nc = candidate.len();
    let lb = u32::try_from(nb).unwrap_or(u32::MAX);
    let lc = u32::try_from(nc).unwrap_or(u32::MAX);
    let mut cb = vec![0u32; nb];
    let mut cc = vec![0u32; nc];
    let odd_b = nb & 1 == 1;
    let odd_c = nc & 1 == 1;
    let half_b = nb / 2;
    let half_c = nc / 2;

    let pick = |sorted: &[f64],
                rank: &[usize],
                counts: &mut [u32],
                len: u32,
                odd: bool,
                half: usize,
                rng: &mut fastrand::Rng|
     -> f64 {
        counts.fill(0);
        for _ in 0..sorted.len() {
            let idx = rng.u32(..len) as usize;
            counts[rank[idx]] += 1;
        }
        if odd {
            let target = half + 1;
            let mut cum = 0usize;
            for (idx, &cnt) in counts.iter().enumerate() {
                cum += cnt as usize;
                if cum >= target {
                    return sorted[idx];
                }
            }
        } else {
            let lo_target = half;
            let mut cum = 0usize;
            let mut idx = 0usize;
            while idx < sorted.len() {
                cum += counts[idx] as usize;
                if cum >= lo_target {
                    break;
                }
                idx += 1;
            }
            let need_next = usize::from(cum == lo_target);
            let mut j = idx + need_next;
            let mut c = if need_next == 0 { 1u32 } else { counts[j] };
            while c == 0 {
                j += 1;
                c = counts[j];
            }
            return (sorted[idx] + sorted[j]) / 2.0;
        }
        f64::NAN
    };

    for _ in 0..resamples {
        let b = pick(&sb, &rb, &mut cb, lb, odd_b, half_b, rng);
        let c = pick(&sc, &rc, &mut cc, lc, odd_c, half_c, rng);
        ratios.push(b / c);
    }
}

/// Computes `(low_q, high_q)` endpoints of `ratios` (which contains no `NaN`s) in O(n) time via
/// `select_nth_unstable_by` when the two percentile windows do not overlap, matching `quantile` on
/// a fully sorted slice bit-for-bit.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "positions are finite and strictly within 0..ratios.len()"
)]
fn ratio_ends(ratios: &mut [f64], mid: f64) -> (f64, f64) {
    let n = ratios.len();
    if n <= 2 {
        ratios.sort_unstable_by(f64::total_cmp);
        let last = n - 1;
        let interp = |q: f64| {
            let pos = q * last as f64;
            let lo = pos.floor() as usize;
            let frac = pos - lo as f64;
            if frac == 0.0 || lo >= last { ratios[lo] } else { ratios[lo] + (ratios[lo + 1] - ratios[lo]) * frac }
        };
        return (interp(LOW_Q).min(mid), interp(HIGH_Q).max(mid));
    }
    let last = (n - 1) as f64;
    let lo_pos = LOW_Q * last;
    let hi_pos = HIGH_Q * last;
    let lo_i = lo_pos.floor() as usize;
    let hi_i = hi_pos.floor() as usize;
    let lo_end = (lo_i + 1).min(n - 1);
    let hi_end = (hi_i + 1).min(n - 1);
    if lo_end < hi_i {
        let (head, _, tail) = ratios.select_nth_unstable_by(lo_end, f64::total_cmp);
        let (head_left, _, _) = head.select_nth_unstable_by(lo_i, f64::total_cmp);
        head_left[lo_i.saturating_sub(16)..].sort_unstable_by(f64::total_cmp);
        // Select at `rel_end` first so `tail_left` contains both `rel_hi` and `rel_end` (including
        // any tied values equal to the pivot), then select `rel_hi` inside `tail_left`.
        let rel_hi = hi_i - (lo_end + 1);
        let rel_end = hi_end - (lo_end + 1);
        let (tail_left, _, _) = tail.select_nth_unstable_by(rel_end, f64::total_cmp);
        let (tail_left2, _, _) = tail_left.select_nth_unstable_by(rel_hi, f64::total_cmp);
        tail_left2[rel_hi.saturating_sub(16)..].sort_unstable_by(f64::total_cmp);
        let lo_frac = lo_pos - lo_i as f64;
        let hi_frac = hi_pos - hi_i as f64;
        let low = if lo_frac == 0.0 || lo_i == lo_end {
            ratios[lo_i]
        } else {
            ratios[lo_i] + (ratios[lo_end] - ratios[lo_i]) * lo_frac
        };
        let high = if hi_frac == 0.0 || hi_i == hi_end {
            ratios[hi_i]
        } else {
            ratios[hi_i] + (ratios[hi_end] - ratios[hi_i]) * hi_frac
        };
        return (low.min(mid), high.max(mid));
    }
    ratios.sort_unstable_by(f64::total_cmp);
    let lo_frac = lo_pos - lo_i as f64;
    let hi_frac = hi_pos - hi_i as f64;
    let low = if lo_frac == 0.0 || lo_i == lo_end {
        ratios[lo_i]
    } else {
        ratios[lo_i] + (ratios[lo_end] - ratios[lo_i]) * lo_frac
    };
    let high = if hi_frac == 0.0 || hi_i == hi_end {
        ratios[hi_i]
    } else {
        ratios[hi_i] + (ratios[hi_end] - ratios[hi_i]) * hi_frac
    };
    (low.min(mid), high.max(mid))
}

/// Median of a small slice (`<= 32` elements) without heap allocation.
fn median_small(xs: &[f64]) -> f64 {
    match xs.len() {
        1 => xs[0],
        2 => median_const::<2>(xs),
        3 => median_const::<3>(xs),
        4 => median_const::<4>(xs),
        5 => median_const::<5>(xs),
        6 => median_const::<6>(xs),
        7 => median_const::<7>(xs),
        8 => median_const::<8>(xs),
        9 => median_const::<9>(xs),
        _ => {
            let n = xs.len();
            let mut buf = [0.0_f64; 32];
            buf[..n].copy_from_slice(xs);
            buf[..n].sort_unstable_by(f64::total_cmp);
            median_of_sorted(&buf[..n])
        }
    }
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
    let mid = if base.len() <= 32 && candidate.len() <= 32 {
        median_small(base) / median_small(candidate)
    } else {
        let mut sorted_base = base.to_vec();
        sorted_base.sort_unstable_by(f64::total_cmp);
        let mut sorted_candidate = candidate.to_vec();
        sorted_candidate.sort_unstable_by(f64::total_cmp);
        median_of_sorted(&sorted_base) / median_of_sorted(&sorted_candidate)
    };

    let mut rng = fastrand::Rng::with_seed(seed);
    let mut ratios = Vec::with_capacity(resamples as usize);
    let (nb, nc) = (base.len(), candidate.len());
    if nb <= 9 && nc <= 9 {
        bootstrap_small_arm!(nb, nc, base, candidate, resamples, rng, ratios, [2, 3, 4, 5, 6, 7, 8, 9]);
    } else if nb <= 64 && nc <= 64 {
        bootstrap_ratio_ranked_stack(base, candidate, resamples, &mut rng, &mut ratios);
    } else {
        bootstrap_ratio_ranked(base, candidate, resamples, &mut rng, &mut ratios);
    }

    let (low, high) = ratio_ends(&mut ratios, mid);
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

    fn check_network_0_1<const N: usize>() {
        let mut sorted = [0.0_f64; N];
        for mask in 0usize..(1usize << N) {
            let mut buf = [0.0_f64; N];
            for i in 0..N {
                let bit = (mask >> i) & 1;
                buf[i] = bit as f64;
                sorted[i] = bit as f64;
            }
            sort_small(&mut buf);
            sorted.sort_unstable_by(f64::total_cmp);
            assert_eq!(buf, sorted, "network failed for N={N}, mask={mask:#b}");
            let m = if N & 1 == 1 { buf[N / 2] } else { (buf[N / 2 - 1] + buf[N / 2]) / 2.0 };
            assert_eq!(m, median_of_sorted(&sorted));
        }
    }

    #[test]
    fn small_sorting_networks_are_exact_by_zero_one_principle() {
        check_network_0_1::<2>();
        check_network_0_1::<3>();
        check_network_0_1::<4>();
        check_network_0_1::<5>();
        check_network_0_1::<6>();
        check_network_0_1::<7>();
        check_network_0_1::<8>();
        check_network_0_1::<9>();
        for mask in 0usize..(1usize << 5) {
            let mut buf = [0.0_f64; 5];
            let mut sorted = [0.0_f64; 5];
            for i in 0..5 {
                let bit = ((mask >> i) & 1) as f64;
                buf[i] = bit;
                sorted[i] = bit;
            }
            sorted.sort_unstable_by(f64::total_cmp);
            assert_eq!(median5_select(&mut buf), median_of_sorted(&sorted), "median5 failed mask={mask:#b}");
        }
    }

    #[test]
    fn ranked_counting_and_selection_match_full_sort_bit_for_bit() {
        let mut rng = fastrand::Rng::with_seed(99);
        for &n in &[4usize, 7, 13, 14, 20, 21, 32, 65, 80] {
            let a: Vec<f64> = (0..n).map(|_| 0.5 + 5.0 * rng.f64()).collect();
            let b: Vec<f64> = (0..n).map(|_| 0.4 + 4.0 * rng.f64()).collect();
            let mut ref_rng = fastrand::Rng::with_seed(777);
            let mut sa = a.clone();
            sa.sort_unstable_by(f64::total_cmp);
            let mut sb = b.clone();
            sb.sort_unstable_by(f64::total_cmp);
            let mid = median_of_sorted(&sa) / median_of_sorted(&sb);
            let mut ba = vec![0.0; n];
            let mut bb = vec![0.0; n];
            let mut ratios = Vec::with_capacity(300);
            for _ in 0..300 {
                let ma = resampled_median(&a, &mut ba, &mut ref_rng);
                let mb = resampled_median(&b, &mut bb, &mut ref_rng);
                ratios.push(ma / mb);
            }
            ratios.sort_unstable_by(f64::total_cmp);
            let want_low = crate::quantile(&ratios, LOW_Q).min(mid);
            let want_high = crate::quantile(&ratios, HIGH_Q).max(mid);

            let got = bootstrap_ratio(&a, &b, 300, 777);
            assert_eq!(got.mid.to_bits(), mid.to_bits(), "mid mismatch for n={n}");
            assert_eq!(got.low.to_bits(), want_low.to_bits(), "low mismatch for n={n}");
            assert_eq!(got.high.to_bits(), want_high.to_bits(), "high mismatch for n={n}");
        }
    }
}
