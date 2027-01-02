//! Proof by paired rounds: a second way to show a candidate is faster, for machines too noisy for
//! the interval of [`decide`] to clear its bar.
//!
//! A session takes rounds of three runs: the original, the candidate, and the original again. When
//! the order inside every round is drawn at random, afresh for every session
//! ([`crate::interleave_shuffled`] with a seed nobody knew beforehand), a candidate that changed
//! nothing is the fastest of its round with chance 1/3, whatever the machine did: drift, bursts, a
//! slow minute, a pattern that repeats. Those decide how fast each place in each round is, and the
//! draw decides which side sits in which place.
//!
//! So count the rounds the candidate *wins*: slowed by the whole minimum gain, it is still faster
//! than both other runs of its round. With no gain worth having, a round is won with chance at
//! most 1/3 and rounds are independent, so [`win_chance`] is an upper bound on the luck needed.
//! It rests on three things and nothing else, in particular not on the shape of the timings:
//! the order really is drawn per session; how long a run takes does not depend on which side ran
//! just before it; and, for a gain that exists but is under the minimum, the candidate is faster
//! by about the same share whether the machine is fast or slow at that moment.
//!
//! Other programs make a run take longer, and that is most of what differs inside a round on a busy
//! machine. Where the share of the machine they used is known for every run, each time is first read
//! as it would be at the same load (see [`load_slope`]). The correction looks at all runs of the
//! session without asking which side they belong to, so the draw is still all that decides who wins
//! a round of unchanged code. A change could move its work to a program outside the timed one and be
//! excused for the load it makes: a corrected count only proves a gain when the times as they were
//! measured say so too (see [`AGREE`]).
//!
//! [`decide`] compares medians across the whole session, so one slow stretch widens its interval;
//! a round only compares runs taken seconds apart, so the same stretch costs at most the rounds it
//! touches.
//!
//! A session looks at the count at most twice (after the first pass and after the one extension),
//! each time against [`PAIRED_LEVEL`], so an unchanged program is called faster by this rule in at
//! most 1 session in 1000. The bound is per session: verifying the same change again is a new
//! session with a new chance.

use crate::verdict::{Decision, MIN_RUNS, decide, gain_ratio};
use fa_core::proof::Standing;

/// The luck allowed at one look: 1 in 2000. Two looks per session keep the total under 1 in 1000.
pub const PAIRED_LEVEL: f64 = 0.0005;

/// A first look this unlikely by luck (1 in 5: 4 rounds of 7) is worth the extra rounds, though it
/// proves nothing yet. A gain of 5 to 10% on a busy machine rarely looks better than that at first.
pub const PAIRED_PROMISING: f64 = 0.2;

/// The luck allowed in the times as they were measured, without a correction for load, before a
/// corrected count may prove a gain: the candidate must be the fastest of its round, by any margin,
/// more often than luck gives 1 time in 20.
pub const AGREE: f64 = 0.05;

/// Two runs whose loads differ by less than this say nothing about what load costs.
const LOAD_STEP: f64 = 0.01;
/// Fewest pairs of runs the cost of load is read from.
const LOAD_PAIRS: usize = 9;
/// The most the time may grow, in natural logarithm, from an idle machine to a full one.
const LOAD_MOST: f64 = 3.0;

/// The chance that unchanged code wins at least `wins` of `rounds` rounds: the upper tail of a
/// binomial with success chance 1/3. 1.0 when `wins` is 0, 0.0 when `wins` exceeds `rounds`.
pub fn win_chance(rounds: usize, wins: usize) -> f64 {
    if wins == 0 {
        return 1.0;
    }
    if wins > rounds {
        return 0.0;
    }
    let mut total = 0.0_f64;
    for k in wins..=rounds {
        // C(rounds, k) / 3^k * (2/3)^(rounds - k), built up factor by factor so nothing overflows
        let mut term = 1.0_f64;
        for i in 0..k {
            #[allow(clippy::cast_precision_loss, reason = "counts of rounds, far below 2^52")]
            {
                term *= (rounds - i) as f64 / (i + 1) as f64 / 3.0;
            }
        }
        for _ in k..rounds {
            term *= 2.0 / 3.0;
        }
        total += term;
    }
    total.min(1.0)
}

/// How the candidate did round by round.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Paired {
    /// Rounds taken: one run of each side per round.
    pub rounds: usize,
    /// Rounds the candidate won by more than the minimum gain against both runs of the original.
    pub wins: usize,
    /// The chance of at least that many wins when there is no gain worth having.
    pub chance: f64,
    /// What the load of other programs cost in this session, as [`load_slope`] gives it. 0.0 when the
    /// times were compared as they are.
    pub slope: f64,
    /// Whether the times as measured lean the same way, as [`AGREE`] asks. Always true without a
    /// correction.
    pub agrees: bool,
    /// The 95% interval of the speedup inside a round (see [`round_interval`]), from the times as
    /// measured.
    pub low: f64,
    pub high: f64,
}

impl Paired {
    /// True when luck this good is rarer than [`PAIRED_LEVEL`] and the speedup inside a round, by
    /// its own 95% interval, is a speedup. The second hardly ever decides: enough rounds won put the
    /// low end above 1.0. It makes sure that nobody is shown a kept change whose interval says that
    /// it may be no gain.
    pub fn proves(&self) -> bool {
        self.chance <= PAIRED_LEVEL && self.agrees && self.low > 1.0
    }
}

/// The 95% interval of the speedup inside a round: the original, taken as the middle of its two runs,
/// over the candidate. It is the interval that belongs to a median by the sign test, so it asks
/// nothing of the shape of the timings, and a slow minute between two rounds does not widen it, as it
/// does the interval of [`decide`]. With fewer than 6 rounds the ends are the extremes, which hold
/// less than 95%.
pub fn round_interval(base: &[f64], candidate: &[f64], control: &[f64]) -> (f64, f64) {
    let mut ratios: Vec<f64> = base.iter().zip(control).zip(candidate).map(|((b, k), c)| (b * k).sqrt() / c).collect();
    ratios.sort_by(f64::total_cmp);
    // How many readings to leave out at each end: as many as a fair coin allows 1 time in 40.
    let (mut left_out, mut term, mut tail) = (0, 0.5_f64.powi(i32::try_from(ratios.len()).unwrap_or(i32::MAX)), 0.0);
    while left_out < ratios.len() / 2 {
        tail += term;
        if tail > 0.025 {
            break;
        }
        #[allow(clippy::cast_precision_loss, reason = "counts of rounds, far below 2^52")]
        {
            term *= (ratios.len() - left_out) as f64 / (left_out + 1) as f64;
        }
        left_out += 1;
    }
    let skip = left_out.saturating_sub(1);
    match ratios.len() {
        0 => (0.0, 0.0),
        n => (ratios[skip], ratios[n - 1 - skip]),
    }
}

/// The luck allowed at one look before rounds may say that a slowdown is inside its limit. Two looks
/// keep it under 1 in 40, what the 95% interval allows at that end.
pub const WITHIN_LEVEL: f64 = 0.0125;

/// What the rounds say about a slowdown of at most `limit` (0.05 is 5% more time): `Slower` when it
/// is past the limit, `Same` when it is inside, `None` when they do not tell.
///
/// The same count as for a gain, asked from both sides. A candidate slowed by exactly the limit has
/// the time of the original once the limit is taken off, so it is then the slowest of its round 1
/// time in 3, and the fastest 1 time in 3. More rounds than luck gives as the slowest prove a
/// slowdown past the limit, at [`PAIRED_LEVEL`]; as the fastest, one below it, at [`WITHIN_LEVEL`].
///
/// `load` is what other programs used, as in [`paired`]. When the times alone do not tell, they are
/// read again at the same load, and that counts only if the times as measured lean the same way
/// ([`AGREE`]). Only for an order that was drawn for the session.
pub fn slowdown_by_rounds(times: [&[f64]; 3], load: Option<&[Vec<f64>; 3]>, limit: f64) -> Option<Standing> {
    let rounds = times[0].len();
    let usable = |xs: &[f64]| xs.len() == rounds && xs.iter().all(|x| x.is_finite() && *x > 0.0);
    if rounds < MIN_RUNS || !times.iter().all(|xs| usable(xs)) {
        return None;
    }
    // The chance of as many rounds past the limit, and of as many inside it.
    let chances = |[base, candidate, control]: [&[f64]; 3]| {
        let bar = 1.0 + limit;
        let count = |won: &dyn Fn(usize) -> bool| win_chance(rounds, (0..rounds).filter(|&i| won(i)).count());
        (
            count(&|i| candidate[i] > base[i].max(control[i]) * bar),
            count(&|i| candidate[i] < base[i].min(control[i]) * bar),
        )
    };
    let (past, within) = chances(times);
    if past <= PAIRED_LEVEL {
        return Some(Standing::Slower);
    }
    if within <= WITHIN_LEVEL {
        return Some(Standing::Same);
    }
    let load = usable_load(load, rounds)?;
    let slope = load_slope(times, [&load[0], &load[1], &load[2]]);
    if slope <= 0.0 {
        return None;
    }
    let rest: [Vec<f64>; 3] =
        std::array::from_fn(|s| times[s].iter().zip(&load[s]).map(|(t, busy)| t * (-slope * busy).exp()).collect());
    let (rest_past, rest_within) = chances([&rest[0], &rest[1], &rest[2]]);
    if rest_past <= PAIRED_LEVEL && past <= AGREE {
        return Some(Standing::Slower);
    }
    (rest_within <= WITHIN_LEVEL && within <= AGREE).then_some(Standing::Same)
}

/// The loads, when there is a share between 0 and 1 for every run.
fn usable_load(load: Option<&[Vec<f64>; 3]>, rounds: usize) -> Option<&[Vec<f64>; 3]> {
    load.filter(|l| l.iter().all(|s| s.len() == rounds && s.iter().all(|x| (0.0..=1.0).contains(x))))
}

/// True when a session that asks for a slowdown of at most `limit` has its answer, by the interval or,
/// in a `drawn` order, by the rounds. The app reads the same runs by the same rules and gives
/// the verdict; this only says whether more runs can change it.
pub fn slowdown_settled(times: [&[f64]; 3], load: Option<&[Vec<f64>; 3]>, limit: f64, drawn: bool, seed: u64) -> bool {
    let d = decide(times[0], times[1], times[2], 0.0, seed);
    if !d.judged || d.ci_low <= 0.0 {
        return false;
    }
    let past = 1.0 / d.ci_high > 1.0 + limit.max(d.noise);
    let within = 1.0 / d.ci_low <= 1.0 + limit && (d.noise <= limit || d.ci_low > 1.0 + d.noise);
    let change = 1.0 / d.speedup - 1.0;
    past || within
        || (drawn
            && match slowdown_by_rounds(times, load, limit) {
                Some(Standing::Slower) => change > limit,
                Some(_) => change <= limit,
                None => false,
            })
}

/// How much longer a run takes on a full machine than on an idle one, as a natural logarithm: the
/// median of what every two runs of a round say about it, weighted by how far their loads are apart.
/// `load` is the share of the machine other programs used during each run, 0.0 to 1.0.
///
/// The sides are not told apart, on purpose. 0.0 when there is too little to go on, or when load does
/// not make runs slower.
pub fn load_slope(times: [&[f64]; 3], load: [&[f64]; 3]) -> f64 {
    let rounds = times[0].len();
    let finish = |slopes: &mut [(f64, f64)]| {
        if slopes.len() < LOAD_PAIRS {
            return 0.0;
        }
        slopes.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.total_cmp(&b.1)));
        let half = slopes.iter().map(|s| s.1).sum::<f64>() / 2.0;
        let mut seen = 0.0;
        let middle = slopes.iter().find(|s| {
            seen += s.1;
            seen >= half
        });
        middle.map_or(0.0, |s| s.0.clamp(0.0, LOAD_MOST))
    };
    if rounds <= 32 {
        let mut buf = [(0.0_f64, 0.0_f64); 96];
        let mut count = 0usize;
        for round in 0..rounds {
            for (a, b) in [(0, 1), (0, 2), (1, 2)] {
                let step = load[a][round] - load[b][round];
                if step.abs() > LOAD_STEP {
                    buf[count] = ((times[a][round].ln() - times[b][round].ln()) / step, step.abs());
                    count += 1;
                }
            }
        }
        finish(&mut buf[..count])
    } else {
        let mut slopes: Vec<(f64, f64)> = Vec::new();
        for round in 0..rounds {
            for (a, b) in [(0, 1), (0, 2), (1, 2)] {
                let step = load[a][round] - load[b][round];
                if step.abs() > LOAD_STEP {
                    slopes.push(((times[a][round].ln() - times[b][round].ln()) / step, step.abs()));
                }
            }
        }
        finish(&mut slopes)
    }
}

/// Count the rounds the candidate won. Run `i` of every side must come from round `i`. `load` holds,
/// for base, candidate and control, the share of the machine other programs used during each run.
/// Without it, or with a share missing, the times are compared as they are.
///
/// `None` when the count would mean nothing: sides of different lengths, fewer than [`MIN_RUNS`]
/// rounds, or any run that is not a usable timing. A broken reading never proves anything.
pub fn paired(
    base: &[f64],
    candidate: &[f64],
    control: &[f64],
    load: Option<&[Vec<f64>; 3]>,
    min_gain: f64,
) -> Option<Paired> {
    let rounds = base.len();
    let usable = |xs: &[f64]| xs.iter().all(|x| x.is_finite() && *x > 0.0);
    if rounds < MIN_RUNS || candidate.len() != rounds || control.len() != rounds {
        return None;
    }
    if !(usable(base) && usable(candidate) && usable(control)) {
        return None;
    }
    let bar = gain_ratio(min_gain);
    let load = usable_load(load, rounds);
    let slope = load.map_or(0.0, |[b, c, k]| load_slope([base, candidate, control], [b, c, k]));
    let count = |win: &dyn Fn(usize) -> bool| (0..rounds).filter(|&i| win(i)).count();
    let (wins, agrees) = match load {
        Some([b, c, k]) if slope > 0.0 => {
            // the time as it would be on an idle machine, as a logarithm
            let at_rest = |t: f64, busy: f64| t.ln() - slope * busy;
            let wins = count(&|i| {
                at_rest(candidate[i], c[i]) + bar.ln() < at_rest(base[i], b[i]).min(at_rest(control[i], k[i]))
            });
            let fastest = count(&|i| candidate[i] < base[i].min(control[i]));
            (wins, win_chance(rounds, fastest) <= AGREE)
        }
        _ => (count(&|i| candidate[i] * bar < base[i].min(control[i])), true),
    };
    let (low, high) = round_interval(base, candidate, control);
    Some(Paired { rounds, wins, chance: win_chance(rounds, wins), slope, agrees, low, high })
}

/// One look at a session: the interval rule and the paired rule read together.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Look {
    /// What [`decide`] says, with every figure it rests on.
    pub decision: Decision,
    /// The round count, when the rounds can be paired.
    pub paired: Option<Paired>,
    /// The verdict of the look: `decision.standing`, or `Faster` when only the rounds prove it.
    pub standing: Standing,
    /// True when `standing` is `Faster` on the strength of the rounds alone.
    pub by_rounds: bool,
}

/// Read a session as it stands. The rounds can only add a `Faster`: they never overturn a `Slower`,
/// and they are not counted when [`decide`] could not judge, left runs out, or measured a speedup
/// short of the minimum gain.
///
/// `load` is used for the rounds only (see [`paired`]).
pub fn look(
    base: &[f64],
    candidate: &[f64],
    control: &[f64],
    load: Option<&[Vec<f64>; 3]>,
    min_gain: f64,
    seed: u64,
) -> Look {
    let decision = decide(base, candidate, control, min_gain, seed);
    let paired = paired(base, candidate, control, load, min_gain);
    let by_rounds = decision.judged
        && decision.standing == Standing::Same
        && decision.ignored_runs == 0
        && decision.speedup > gain_ratio(min_gain)
        && paired.is_some_and(|p| p.proves());
    let standing = if by_rounds { Standing::Faster } else { decision.standing };
    Look { decision, paired, standing, by_rounds }
}

impl Look {
    /// The same look with the rounds left out of the verdict, for a session whose order was not
    /// drawn afresh: the count is still reported, but it proves nothing there.
    #[must_use]
    pub fn interval_only(self) -> Self {
        Self { standing: self.decision.standing, by_rounds: false, ..self }
    }

    /// True when more rounds can turn "could not tell" into a win: the median speedup is past the
    /// bar but its interval is not, or the candidate won enough rounds to be worth a longer look.
    /// A reading that leans slower is never extended, because no extra run would let it be kept.
    pub fn worth_extending(&self, min_gain: f64) -> bool {
        let d = &self.decision;
        if !d.judged || self.standing != Standing::Same {
            return false;
        }
        // a count that would be proof but was not allowed to count is at least promising
        d.speedup > (1.0 + d.noise).max(gain_ratio(min_gain))
            || self.paired.is_some_and(|p| p.chance <= PAIRED_PROMISING)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Side, interleave_shuffled};

    #[test]
    fn the_chance_is_the_binomial_tail_at_one_third() {
        assert_eq!(win_chance(7, 0), 1.0);
        assert!((win_chance(7, 7) - 1.0 / 2187.0).abs() < 1e-15);
        assert!((win_chance(3, 3) - 1.0 / 27.0).abs() < 1e-15);
        // 7 choose 6 = 7 ways to lose exactly one round, each 2/3 * (1/3)^6, plus the clean sweep
        assert!((win_chance(7, 6) - 15.0 / 2187.0).abs() < 1e-15);
        assert_eq!(win_chance(5, 6), 0.0);
        for n in 1..=100 {
            let mut last = 1.0;
            for wins in 0..=n {
                let p = win_chance(n, wins);
                assert!(p > 0.0 && p <= last, "{n} {wins} {p}");
                last = p;
            }
        }
    }

    #[test]
    fn the_wins_a_proof_needs_at_each_length() {
        let needed = |n: usize| (0..=n).find(|&w| win_chance(n, w) <= PAIRED_LEVEL);
        // six rounds can never be proof; seven need a clean sweep
        assert_eq!(needed(5), None);
        assert_eq!(needed(6), None);
        assert_eq!(needed(7), Some(7));
        assert_eq!(needed(9), Some(9));
        assert_eq!(needed(10), Some(9));
        assert_eq!(needed(21), Some(15));
        assert_eq!(needed(100), Some(50));
    }

    #[test]
    fn a_win_must_beat_both_originals_by_the_whole_minimum_gain() {
        let base = [1.0, 1.0, 1.0, 1.0];
        let control = [1.0, 1.0, 1.0, 0.9];
        // 3% saved is a ratio of 1/0.97: 0.96 wins, 0.975 does not, and the last round has a fast control
        let candidate = [0.96, 0.975, 0.5, 0.88];
        let p = paired(&base, &candidate, &control, None, 0.03).expect("usable");
        assert_eq!((p.rounds, p.wins), (4, 2));
        assert_eq!(paired(&base, &candidate, &control, None, 0.0).expect("usable").wins, 4);
        // a tie is not a win
        assert_eq!(paired(&[1.0; 3], &[1.0; 3], &[1.0; 3], None, 0.0).expect("usable").wins, 0);
    }

    #[test]
    fn the_interval_of_a_round_leaves_out_what_a_fair_coin_allows() {
        let ones = |n: usize| vec![1.0; n];
        // Speedups of 1.01, 1.02, ... : the ends say how many were left out.
        for (n, out) in [(3, 0), (5, 0), (7, 0), (9, 1), (10, 1), (21, 5), (25, 7)] {
            #[allow(clippy::cast_precision_loss, reason = "small counts")]
            let speedups: Vec<f64> = (1..=n).map(|i| 1.0 + i as f64 / 100.0).collect();
            let candidate: Vec<f64> = speedups.iter().map(|s| 1.0 / s).collect();
            let (low, high) = round_interval(&ones(n), &candidate, &ones(n));
            assert!((low - speedups[out]).abs() < 1e-9 && (high - speedups[n - 1 - out]).abs() < 1e-9, "{n}");
        }
        assert_eq!(round_interval(&[], &[], &[]), (0.0, 0.0));
    }

    #[test]
    fn rounds_place_a_slowdown_on_its_side_of_the_limit_on_a_wandering_machine() {
        // Every round at a speed of its own, up to 3 times slower: no median says much here.
        let speed: Vec<f64> = (0..21).map(|i| 1.0 + f64::from(i * 8 % 21) / 10.0).collect();
        let at = |by: f64| speed.iter().enumerate().map(|(i, s)| s * by * (1.0 + (i % 3) as f64 / 200.0)).collect();
        let (base, control): (Vec<f64>, Vec<f64>) = (at(1.0), at(1.004));
        let judge = |by: f64| slowdown_by_rounds([&base, &at(by), &control], None, 0.05);
        assert_eq!(judge(1.0), Some(Standing::Same));
        assert_eq!(judge(1.02), Some(Standing::Same));
        assert_eq!(judge(0.5), Some(Standing::Same));
        assert_eq!(judge(1.3), Some(Standing::Slower));
        // On the limit nothing is told.
        assert_eq!(judge(1.052), None);
        assert!(slowdown_settled([&base, &at(1.3), &control], None, 0.05, true, 1));
        assert!(
            !slowdown_settled([&base, &at(1.3), &control], None, 0.05, false, 1),
            "a fixed order proves nothing by rounds"
        );
        assert_eq!(slowdown_by_rounds([&[1.0; 2], &[2.0; 2], &[1.0; 2]], None, 0.05), None);
        assert_eq!(slowdown_by_rounds([&[1.0; 7], &[f64::NAN; 7], &[1.0; 7]], None, 0.05), None);
    }

    /// A slowdown exactly on the limit is called past it, or inside it, no more often than the levels
    /// say.
    #[test]
    fn luck_seldom_puts_a_slowdown_on_the_wrong_side() {
        let sessions = 4000;
        let (mut over, mut under) = (0, 0);
        for s in 0..sessions {
            let mut rng = fastrand::Rng::with_seed(s);
            let mut draw = |by: f64| -> Vec<f64> { (0..21).map(|_| by * (1.0 + rng.f64() * 0.6)).collect() };
            let (base, control) = (draw(1.0), draw(1.0));
            // Exactly on the limit: both answers are wrong.
            match slowdown_by_rounds([&base, &draw(1.05), &control], None, 0.05) {
                Some(Standing::Slower) => over += 1,
                Some(_) => under += 1,
                None => {}
            }
        }
        assert!(over <= 8, "{over}");
        assert!(under <= sessions / 60, "{under}");
    }

    #[test]
    fn broken_or_lopsided_input_is_never_counted() {
        assert!(paired(&[1.0; 2], &[0.5; 2], &[1.0; 2], None, 0.03).is_none());
        assert!(paired(&[1.0; 4], &[0.5; 3], &[1.0; 4], None, 0.03).is_none());
        assert!(paired(&[1.0, f64::NAN, 1.0], &[0.5; 3], &[1.0; 3], None, 0.03).is_none());
        assert!(paired(&[1.0; 3], &[0.5, 0.0, 0.5], &[1.0; 3], None, 0.03).is_none());
        assert!(paired(&[1.0; 3], &[0.5; 3], &[1.0, -1.0, 1.0], None, 0.03).is_none());
        // an impossible minimum gain can never be met
        assert_eq!(paired(&[1.0; 7], &[0.1; 7], &[1.0; 7], None, 1.0).expect("usable").wins, 0);
    }

    fn gauss(rng: &mut fastrand::Rng) -> f64 {
        let (u1, u2) = (1.0 - rng.f64(), rng.f64());
        (-2.0 * u1.ln()).sqrt() * (std::f64::consts::TAU * u2).cos()
    }

    /// One session with the runs handed out in the shuffled order. `speedup` is how much faster the
    /// candidate truly is. A `hostile` machine wanders from run to run, bursts often and follows a
    /// three-run pattern; otherwise it only changes speed between rounds, by a lot, with a rare burst.
    fn session(rng: &mut fastrand::Rng, rounds: u32, speedup: f64, seed: u64, hostile: bool) -> [Vec<f64>; 3] {
        let mut sides: [Vec<f64>; 3] = Default::default();
        let mut level = 1.0_f64;
        for (i, side) in interleave_shuffled(rounds, seed).into_iter().enumerate() {
            let t = if hostile {
                level = (level * (0.08 * gauss(rng)).exp()).clamp(0.5, 2.0);
                let burst = if rng.f64() < 0.15 { 2.5 } else { 1.0 };
                level * burst * [1.0, 1.3, 1.6][i % 3] * (0.02 * gauss(rng)).exp()
            } else {
                if i % 3 == 0 {
                    level = (0.5 * gauss(rng)).exp();
                }
                let burst = if rng.f64() < 0.03 { 2.5 } else { 1.0 };
                level * burst * (0.02 * gauss(rng)).exp()
            };
            match side {
                Side::Base => sides[0].push(t),
                Side::Candidate => sides[1].push(t / speedup),
                Side::Control => sides[2].push(t),
            }
        }
        sides
    }

    #[test]
    fn unchanged_code_is_not_proven_faster_on_a_hostile_machine() {
        let mut rng = fastrand::Rng::with_seed(11);
        let mut proven = 0_u64;
        let sessions = 40_000_u64;
        for seed in 0..sessions {
            let [b, c, k] = session(&mut rng, 7, 1.0, seed, true);
            let p = paired(&b, &c, &k, None, 0.03).expect("usable");
            proven += u64::from(p.proves());
        }
        // the bound is 1 in 2187 per look: about 18 of 40 000, and fewer because of the margin
        assert!(proven <= 30, "{proven}");
    }

    #[test]
    fn a_real_gain_is_proven_where_the_interval_cannot_tell() {
        let mut rng = fastrand::Rng::with_seed(12);
        let (mut by_interval, mut by_rounds) = (0, 0);
        for seed in 0..300 {
            let [b, c, k] = session(&mut rng, 21, 1.12, seed, false);
            let l = look(&b, &c, &k, None, 0.03, seed);
            by_interval += usize::from(l.decision.standing == Standing::Faster);
            by_rounds += usize::from(l.standing == Standing::Faster);
        }
        assert!(by_rounds >= by_interval);
        assert!(by_rounds > 200 && by_interval < 100, "{by_interval} {by_rounds}");
    }

    #[test]
    fn the_rounds_never_overturn_a_loss_or_stand_in_for_a_missing_reading() {
        // slower: the candidate loses every round
        let l = look(
            &[1.0, 1.01, 0.99, 1.0, 1.02, 0.98, 1.0],
            &[1.5; 7],
            &[1.0, 0.99, 1.01, 1.0, 1.0, 1.02, 0.98],
            None,
            0.03,
            1,
        );
        assert_eq!((l.standing, l.by_rounds), (Standing::Slower, false));
        assert!(!l.worth_extending(0.03));
        // too few rounds to judge
        let l = look(&[1.0; 2], &[0.5; 2], &[1.0; 2], None, 0.03, 1);
        assert_eq!((l.standing, l.by_rounds, l.paired), (Standing::Same, false, None));
        // an unusable run: the interval rule drops it, the rounds refuse to count
        let l = look(&[1.0, f64::NAN, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0], &[0.5; 8], &[1.0; 8], None, 0.03, 1);
        assert!(l.paired.is_none() && !l.by_rounds);
    }

    #[test]
    fn a_noisy_sweep_is_kept_by_the_rounds_and_says_so() {
        // every round the machine is at a different speed; the candidate is 12% faster within its round
        let speed = [1.0, 2.2, 0.7, 1.6, 3.0, 0.9, 1.3];
        let base: Vec<f64> = speed.iter().map(|s| s * 1.00).collect();
        let control: Vec<f64> = speed.iter().map(|s| s * 1.01).collect();
        let candidate: Vec<f64> = speed.iter().map(|s| s / 1.12).collect();
        let l = look(&base, &candidate, &control, None, 0.03, 5);
        assert_eq!(l.decision.standing, Standing::Same, "the interval is far too wide: {:?}", l.decision);
        assert_eq!(l.paired.map(|p| (p.rounds, p.wins)), Some((7, 7)));
        assert_eq!((l.standing, l.by_rounds), (Standing::Faster, true));
    }

    #[test]
    fn without_a_drawn_order_the_rounds_are_reported_but_prove_nothing() {
        let speed = [1.0, 2.2, 0.7, 1.6, 3.0, 0.9, 1.3];
        let control: Vec<f64> = speed.iter().map(|s| s * 1.01).collect();
        let candidate: Vec<f64> = speed.iter().map(|s| s / 1.12).collect();
        let l = look(&speed, &candidate, &control, None, 0.03, 5).interval_only();
        assert_eq!((l.standing, l.by_rounds), (Standing::Same, false));
        assert_eq!(l.paired.map(|p| p.wins), Some(7));
        // and it is still worth a longer look, which the interval may settle
        assert!(l.worth_extending(0.03));
    }

    /// Rounds on a machine whose load jumps from run to run: base, candidate and control with their
    /// loads. `speedup` is how much faster the candidate is; `extra` is load it causes elsewhere.
    fn busy(rng: &mut fastrand::Rng, rounds: usize, speedup: f64, extra: f64) -> ([Vec<f64>; 3], [Vec<f64>; 3]) {
        let (mut times, mut load): ([Vec<f64>; 3], [Vec<f64>; 3]) = Default::default();
        for _ in 0..rounds {
            for side in 0..3 {
                let busy = 0.3 + 0.3 * rng.f64();
                let own = if side == 1 { 1.0 / speedup } else { 1.0 };
                times[side].push(own * (busy + 0.01 * gauss(rng)).exp());
                load[side].push(busy + if side == 1 { extra } else { 0.0 });
            }
        }
        (times, load)
    }

    #[test]
    fn a_promising_first_look_asks_for_more_rounds() {
        let speed = [1.0, 2.2, 0.7, 1.6, 3.0, 0.9, 1.3];
        let base: Vec<f64> = speed.to_vec();
        let control: Vec<f64> = speed.iter().map(|s| s * 1.01).collect();
        // five wins and two rounds lost to a hiccup: 4.5% by luck, not proof
        let candidate: Vec<f64> =
            speed.iter().enumerate().map(|(i, s)| if i < 2 { s * 1.4 } else { s / 1.12 }).collect();
        let l = look(&base, &candidate, &control, None, 0.03, 5);
        assert_eq!(l.standing, Standing::Same);
        assert!(l.paired.is_some_and(|p| p.wins == 5));
        assert!(l.worth_extending(0.03));
        // three wins are within plain luck
        let candidate: Vec<f64> =
            speed.iter().enumerate().map(|(i, s)| if i < 4 { s * 1.4 } else { s / 1.12 }).collect();
        let l = look(&base, &candidate, &control, None, 0.03, 5);
        assert!(l.paired.is_some_and(|p| p.wins == 3));
    }

    #[test]
    fn the_cost_of_load_is_found_without_asking_which_side_a_run_is_on() {
        let mut rng = fastrand::Rng::with_seed(3);
        let ([b, c, k], [lb, lc, lk]) = busy(&mut rng, 21, 1.1, 0.0);
        let slope = load_slope([&b, &c, &k], [&lb, &lc, &lk]);
        assert!((slope - 1.0).abs() < 0.2, "{slope}");
        assert_eq!(slope, load_slope([&c, &b, &k], [&lc, &lb, &lk]));
        // a steady load, or too few rounds, says nothing, and load never makes a run faster
        assert_eq!(load_slope([&b, &c, &k], [&[0.5; 21], &[0.5; 21], &[0.5; 21]]), 0.0);
        assert_eq!(load_slope([&b[..2], &c[..2], &k[..2]], [&lb[..2], &lc[..2], &lk[..2]]), 0.0);
        let idle = |l: &[f64]| l.iter().map(|x| 1.0 - x).collect::<Vec<f64>>();
        assert_eq!(load_slope([&b, &c, &k], [&idle(&lb), &idle(&lc), &idle(&lk)]), 0.0);
    }

    #[test]
    fn a_small_gain_is_proven_once_the_load_is_known() {
        let mut rng = fastrand::Rng::with_seed(4);
        let (mut blind, mut seeing) = (0, 0);
        for _ in 0..200 {
            let ([b, c, k], load) = busy(&mut rng, 21, 1.1, 0.0);
            blind += usize::from(paired(&b, &c, &k, None, 0.03).expect("usable").proves());
            seeing += usize::from(paired(&b, &c, &k, Some(&load), 0.03).expect("usable").proves());
        }
        assert!(blind < 40 && seeing > 120, "{blind} {seeing}");
    }

    #[test]
    fn unchanged_code_is_not_proven_faster_by_the_correction() {
        let mut rng = fastrand::Rng::with_seed(5);
        let mut proven = 0;
        for _ in 0..20_000 {
            let ([b, c, k], load) = busy(&mut rng, 7, 1.0, 0.0);
            // a margin of zero is the hardest case: every win counts
            proven += u32::from(paired(&b, &c, &k, Some(&load), 0.0).expect("usable").proves());
        }
        // 1 in 2187 is 9 of 20 000
        assert!(proven <= 18, "{proven}");
    }

    #[test]
    fn a_slowdown_is_placed_more_often_once_the_load_is_known() {
        let mut rng = fastrand::Rng::with_seed(12);
        let (mut alone, mut read) = ([0; 2], [0; 2]);
        for _ in 0..300 {
            for (at, slower, right) in [(0, 1.0, Standing::Same), (1, 1.15, Standing::Slower)] {
                let (t, load) = busy(&mut rng, 21, 1.0 / slower, 0.0);
                let judge = |load| slowdown_by_rounds([&t[0], &t[1], &t[2]], load, 0.05);
                let (without, with) = (judge(None), judge(Some(&load)));
                alone[at] += usize::from(without == Some(right));
                read[at] += usize::from(with == Some(right));
                assert!(with.is_none_or(|said| said == right), "{slower}");
            }
        }
        assert!(read[0] > alone[0] && read[1] > alone[1], "{alone:?} {read:?}");
    }

    #[test]
    fn work_moved_to_another_program_is_not_a_gain() {
        // as slow as before, while something it started elsewhere keeps an eighth of the machine busy
        let mut rng = fastrand::Rng::with_seed(6);
        let (mut corrected, mut proven) = (0, 0);
        for _ in 0..400 {
            let ([b, c, k], load) = busy(&mut rng, 21, 1.0, 0.125);
            let p = paired(&b, &c, &k, Some(&load), 0.03).expect("usable");
            corrected += u32::from(p.chance <= PAIRED_LEVEL);
            proven += u32::from(p.proves());
        }
        // the corrected count alone would be fooled; the times as measured are not
        assert!(corrected > 50 && proven <= 20, "{corrected} {proven}");
    }

    #[test]
    fn a_missing_or_impossible_load_leaves_the_times_as_they_are() {
        let mut rng = fastrand::Rng::with_seed(7);
        let ([b, c, k], load) = busy(&mut rng, 10, 1.1, 0.0);
        let plain = paired(&b, &c, &k, None, 0.03);
        assert_ne!(paired(&b, &c, &k, Some(&load), 0.03), plain);
        let mut short = load.clone();
        short[2].pop();
        assert_eq!(paired(&b, &c, &k, Some(&short), 0.03), plain);
        let mut broken = load;
        broken[0][3] = f64::NAN;
        assert_eq!(paired(&b, &c, &k, Some(&broken), 0.03), plain);
    }
}
