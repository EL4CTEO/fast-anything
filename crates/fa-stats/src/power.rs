//! What a timing session can prove on this machine, found by replaying sessions.
//!
//! [`replay`] takes the wall times of an unchanged command, in the order they were taken, and plays
//! many timing sessions from them, as a verification would see them: consecutive times from a
//! random place in the series, handed to the three sides in the order a verification would draw
//! (so drift and bursts stay where they really were), with the candidate's times made faster by a
//! known share. For each share it counts how often the session policy keeps the candidate as
//! faster, how many rounds it took, and how often the rounds the candidate won (see [`look`])
//! were what proved it. The answer is "which gains does this machine let us prove".
//!
//! Nothing here runs a program. The same series and seed always give the same answer.

use crate::bootstrap::NOISE_FLOOR;
use crate::schedule::interleave_shuffled_into;
use crate::verdict::gain_ratio;
use crate::{DEFAULT_SEED, EXTENSION_SALT, Side, decisive, look, varied_slots};
use fa_core::{config::ProofConfig, proof::Standing};
use std::{fmt, ops::Range};

/// The shares of time saved that [`replay`] tries: 0 (nothing changed), then up to half.
pub const GAINS: [f64; 10] = [0.0, 0.01, 0.02, 0.03, 0.05, 0.08, 0.12, 0.2, 0.3, 0.5];

/// Fewest times a series may have. Below this a series cannot show its own spread.
pub const MIN_TIMES: usize = 12;

/// Fewest sessions per gain that a caller should ask for. Fewer give rough shares.
pub const MIN_SESSIONS: usize = 400;

/// Most sessions per gain. More only costs time.
pub const MAX_SESSIONS: usize = 4000;

/// Fewest different starting places a series must offer before sessions stay inside it. With
/// fewer, sessions would repeat each other, so the series is read as a ring (see [`Power::wrapped`]).
const MIN_STARTS: usize = 12;

/// Most threads used. The caller's machine is often busy with timing work of its own.
const MAX_THREADS: usize = 4;

/// Keeps the stream that draws a session's run order apart from the one that picks its starting place.
const ORDER_SALT: u64 = 0xD1B5_4A32_D192_ED03;

/// The rules of a session. [`Policy::default`] is what a verification uses unless `fast.toml` says
/// otherwise.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Policy {
    /// Rounds in the first pass.
    pub runs: u32,
    /// Rounds at most, after the one extension of a close call.
    pub max_runs: u32,
    /// The smallest gain worth having, as a share of time saved.
    pub min_gain: f64,
    /// Whether a session may stop before `runs` rounds when [`decisive`] says it is settled.
    pub early_stop: bool,
}

impl Default for Policy {
    fn default() -> Self {
        let proof = ProofConfig::default();
        Policy { runs: proof.runs, max_runs: proof.max_runs, min_gain: proof.min_gain.0, early_stop: proof.early_stop }
    }
}

/// What was found for one true gain.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Row {
    /// The true share of time saved that the candidate was given.
    pub gain: f64,
    /// The share of sessions that kept the candidate as faster, 0.0 to 1.0.
    pub kept: f64,
    /// The share of sessions, 0.0 to 1.0, that were kept on the strength of the rounds the
    /// candidate won and not of the interval. A part of `kept`, never more.
    pub by_rounds: f64,
    /// Rounds per side the sessions took, on average.
    pub rounds: f64,
}

/// The answer of [`replay`].
#[derive(Debug, Clone, PartialEq)]
pub struct Power {
    /// One row per entry of [`GAINS`], in the same order.
    pub rows: Vec<Row>,
    /// Sessions played for each gain.
    pub sessions: usize,
    /// True when the series was too short to give enough different starting places without
    /// running past its end, so sessions were read as a ring: after the last time comes the first.
    /// The shares are then a rougher estimate, because sessions overlap each other.
    pub wrapped: bool,
}

/// Why [`replay`] refused its input.
#[derive(Debug, Clone, PartialEq)]
pub enum PowerError {
    /// Fewer than [`MIN_TIMES`] times.
    TooFewTimes { found: usize },
    /// A time that is not a finite number above zero.
    BadTime { index: usize, value: f64 },
    /// A setting that cannot be used, with the reason.
    BadSetting(&'static str),
    /// The shares of the machine used by other programs do not go with the times.
    BadLoad,
    /// Zero sessions asked for.
    NoSessions,
}

impl fmt::Display for PowerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PowerError::TooFewTimes { found } => {
                write!(f, "need at least {MIN_TIMES} wall times to replay sessions, found {found}")
            }
            PowerError::BadTime { index, value } => {
                write!(f, "wall time {} is {value}. Every time must be a number above zero", index + 1)
            }
            PowerError::BadLoad => f.write_str("every wall time needs a load from 0 to 1"),
            PowerError::BadSetting(why) => f.write_str(why),
            PowerError::NoSessions => f.write_str("need at least one session to replay"),
        }
    }
}

impl std::error::Error for PowerError {}

/// Check the input without replaying anything.
fn check(times: &[f64], load: Option<&[f64]>, policy: &Policy, sessions: usize) -> Result<(), PowerError> {
    if times.len() < MIN_TIMES {
        return Err(PowerError::TooFewTimes { found: times.len() });
    }
    if let Some((index, value)) = times.iter().copied().enumerate().find(|(_, t)| !t.is_finite() || *t <= 0.0) {
        return Err(PowerError::BadTime { index, value });
    }
    if load.is_some_and(|l| l.len() != times.len() || !l.iter().all(|x| (0.0..=1.0).contains(x))) {
        return Err(PowerError::BadLoad);
    }
    if policy.runs < 3 {
        return Err(PowerError::BadSetting("runs must be at least 3 rounds"));
    }
    if policy.max_runs < policy.runs || policy.max_runs > 100 {
        return Err(PowerError::BadSetting("maxRuns must be from runs up to 100 rounds"));
    }
    if !(0.0..1.0).contains(&policy.min_gain) {
        return Err(PowerError::BadSetting("minGain must be a share from 0 up to, not including, 1"));
    }
    if sessions == 0 {
        return Err(PowerError::NoSessions);
    }
    Ok(())
}

/// Turn one number into another, well spread: how every session gets a seed of its own.
fn splitmix(x: u64) -> u64 {
    let mut z = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// A cheap test that is true whenever [`decisive`] could say yes. It can only settle a session when
/// every candidate run is clear of every original run, on one side, by at least `NOISE_FLOOR` and
/// `min_gain`, so anything else saves the two bootstrap runs `decisive` starts with. Exact, not an
/// approximation: a unit test checks that `decisive` never answers where this says no.
fn may_be_settled(base: &[f64], candidate: &[f64], control: &[f64], min_gain: f64) -> bool {
    let ends = |xs: &[f64]| xs.iter().fold((f64::INFINITY, 0.0_f64), |(lo, hi), x| (lo.min(*x), hi.max(*x)));
    let (base_lo, base_hi) = ends(base);
    let (control_lo, control_hi) = ends(control);
    let (candidate_lo, candidate_hi) = ends(candidate);
    let min_bar = (1.0 + NOISE_FLOOR).max(gain_ratio(min_gain));
    candidate_hi * min_bar < base_lo.min(control_lo) || candidate_lo > base_hi.max(control_hi) * (1.0 + NOISE_FLOOR)
}

/// Reusable per-worker buffers for replaying many sessions without per-session heap allocations.
#[derive(Default)]
struct SessionScratch {
    sides: [Vec<f64>; 3],
    load: [Vec<f64>; 3],
    order: Vec<Side>,
}

/// What one replayed session ended with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Outcome {
    /// The session called the candidate faster.
    kept: bool,
    /// ...on the strength of the rounds it won, not of the interval. Only when `kept` too.
    by_rounds: bool,
    /// Rounds per side the session took.
    rounds: usize,
}

/// THE SESSION POLICY. One timing session, from the times `next` hands out in order.
///
/// This does what the timing loop of `fa-worker/src/verify.rs` does for a speed trial with no fixed
/// run count, no memory reading and no pinned `proof.seed`, step by step:
///
/// 1. Every round of three runs is handed out in an order drawn for that round alone
///    ([`interleave_shuffled`]). The order seed is new for every session (here: from `seed`, which
///    [`tally`] mixes from the seed of the whole replay and the session's number, so no two sessions
///    share an order); the extension is drawn from the order seed XOR [`EXTENSION_SALT`].
/// 2. After each complete round of the first pass, when early stop is on and the candidate has
///    sat in places no rhythm of the machine explains ([`varied_slots`]), [`decisive`] may settle the
///    session (it answers nothing before `EARLY_ROUNDS` rounds by itself). A settled session is
///    kept when it says faster.
/// 3. At the end of a pass the session is read with [`look`]: the interval and the rounds the
///    candidate won, together. It is kept when `look.standing` is `Faster`.
/// 4. A close call ([`Look::worth_extending`](crate::Look::worth_extending)) is extended once, to
///    `max_runs`, and read again on all the runs.
///
/// `seed` draws the order of the runs and nothing else. The intervals are drawn from
/// [`DEFAULT_SEED`], as in a verification of a project that pins no `proof.seed`: the worker uses
/// one fixed seed for them, so the same runs give the same verdict whatever their order. A seed
/// of its own for every replayed session would be a different rule, and the replay would answer
/// for a verification that does not exist.
///
/// It is a copy on purpose: the worker's loop also spends time on memory readings and progress
/// events, and cannot be called without a program to run. A change to that loop needs the same
/// change here; the tests below pin the behaviour that matters.
///
/// `next` gives a time and, when it is known, the share of the machine other programs used then.
///
/// `saved` is the true share of time the candidate saves: its times are the original's times
/// multiplied by `1 - saved`, which is the same as dividing them by the speedup `1 / (1 - saved)`.
fn replay_session_with(
    next: &mut impl FnMut() -> (f64, Option<f64>),
    saved: f64,
    policy: &Policy,
    seed: u64,
    scratch: &mut SessionScratch,
) -> Outcome {
    let limit = policy.max_runs.clamp(policy.runs, 100);
    let order_seed = splitmix(seed ^ ORDER_SALT);
    let mut target = policy.runs;
    for side in &mut scratch.sides {
        side.clear();
    }
    for side in &mut scratch.load {
        side.clear();
    }
    let mut has_load = false;
    loop {
        let done = scratch.sides[0].len();
        let pass_seed = if done == 0 { order_seed } else { order_seed ^ EXTENSION_SALT };
        let remaining = target.saturating_sub(u32::try_from(done).unwrap_or(u32::MAX));
        interleave_shuffled_into(remaining, pass_seed, &mut scratch.order);
        for (i, &side) in scratch.order.iter().enumerate() {
            let (time, busy) = next();
            let (at, time) = match side {
                Side::Base => (0, time),
                Side::Candidate => (1, time * (1.0 - saved)),
                Side::Control => (2, time),
            };
            scratch.sides[at].push(time);
            if let Some(b) = busy {
                has_load = true;
                scratch.load[at].push(b);
            } else if has_load {
                scratch.load[at].push(f64::NAN);
            }
            let rounds = scratch.sides[0].len();
            if policy.early_stop
                && done == 0
                && i % 3 == 2
                && rounds < target as usize
                && varied_slots(&scratch.order[..=i])
                && may_be_settled(&scratch.sides[0], &scratch.sides[1], &scratch.sides[2], policy.min_gain)
                && let Some(settled) =
                    decisive(&scratch.sides[0], &scratch.sides[1], &scratch.sides[2], policy.min_gain, DEFAULT_SEED)
            {
                return Outcome { kept: settled.decision.standing == Standing::Faster, by_rounds: false, rounds };
            }
        }
        let load_arg = has_load.then_some(&scratch.load);
        let seen =
            look(&scratch.sides[0], &scratch.sides[1], &scratch.sides[2], load_arg, policy.min_gain, DEFAULT_SEED);
        if !(target < limit && seen.worth_extending(policy.min_gain)) {
            return Outcome {
                kept: seen.standing == Standing::Faster,
                by_rounds: seen.by_rounds,
                rounds: scratch.sides[0].len(),
            };
        }
        target = limit;
    }
}

#[cfg(test)]
fn replay_session(next: &mut impl FnMut() -> (f64, Option<f64>), saved: f64, policy: &Policy, seed: u64) -> Outcome {
    let mut scratch = SessionScratch::default();
    replay_session_with(next, saved, policy, seed, &mut scratch)
}

/// The part of the answer that depends only on the series and the policy.
struct Plan<'a> {
    times: &'a [f64],
    load: Option<&'a [f64]>,
    policy: Policy,
    seed: u64,
    /// Starting places to choose from: all the places a session fits without running past the end,
    /// or every place of a ring.
    starts: u32,
}

/// What a number of sessions added up to at one gain. Whole numbers, so the order of the work, and
/// so the number of threads, never changes the sum.
#[derive(Debug, Clone, Copy, Default)]
struct Tally {
    kept: u64,
    by_rounds: u64,
    rounds: u64,
}

impl Tally {
    fn add(&mut self, other: Tally) {
        self.kept += other.kept;
        self.by_rounds += other.by_rounds;
        self.rounds += other.rounds;
    }
}

/// Play the sessions in `range` at every gain and add up what they ended with.
fn tally(plan: &Plan<'_>, range: Range<usize>) -> [Tally; GAINS.len()] {
    let mut counts = [Tally::default(); GAINS.len()];
    let len = plan.times.len();
    let mut scratch = SessionScratch::default();
    for index in range {
        // Every session has a seed of its own, so its run order is its own. The same session (start
        // and seed) is played at every gain, so the curve compares like with like and does not
        // wobble from one gain to the next.
        let seed = splitmix(plan.seed ^ splitmix(index as u64));
        let start = fastrand::Rng::with_seed(seed).u32(..plan.starts) as usize;
        for (slot, saved) in counts.iter_mut().zip(GAINS) {
            let mut at = start;
            let mut next = || {
                let place = at % len;
                at += 1;
                (plan.times[place], plan.load.map(|l| l[place]))
            };
            let outcome = replay_session_with(&mut next, saved, &plan.policy, seed, &mut scratch);
            slot.kept += u64::from(outcome.kept);
            slot.by_rounds += u64::from(outcome.by_rounds);
            slot.rounds += outcome.rounds as u64;
        }
    }
    counts
}

/// Replay `sessions` timing sessions at each of the [`GAINS`] from `times`, the wall seconds of an
/// unchanged command in the order they were taken, under `policy`. `load` is the share of the machine
/// other programs used during each of those runs, where it is known.
///
/// A session starts at a random place and takes consecutive times. If the series is long enough to
/// give at least a dozen different starts without running past its end, sessions stay inside it.
/// Otherwise the series is read as a ring and [`Power::wrapped`] says so.
///
/// # Errors
///
/// [`PowerError`] when there are fewer than [`MIN_TIMES`] times, a time is not a finite number
/// above zero, the loads do not fit, the policy cannot be used or `sessions` is zero.
pub fn replay(
    times: &[f64],
    load: Option<&[f64]>,
    policy: &Policy,
    sessions: usize,
    seed: u64,
) -> Result<Power, PowerError> {
    check(times, load, policy, sessions)?;
    let limit = policy.max_runs.clamp(policy.runs, 100);
    let need = 3 * limit as usize;
    let fits = (times.len() + 1).saturating_sub(need);
    let wrapped = fits < MIN_STARTS;
    // A series is far shorter than u32::MAX times; the cap only keeps the draw in range.
    let starts = u32::try_from(if wrapped { times.len() } else { fits }).unwrap_or(u32::MAX);
    let plan = Plan { times, load, policy: *policy, seed, starts };
    let threads = std::thread::available_parallelism().map_or(1, usize::from).clamp(1, MAX_THREADS).min(sessions);
    let chunk = sessions.div_ceil(threads);
    let mut counts = [Tally::default(); GAINS.len()];
    std::thread::scope(|scope| {
        let workers: Vec<_> = (0..threads)
            .map(|k| {
                let range = (k * chunk).min(sessions)..((k + 1) * chunk).min(sessions);
                let plan = &plan;
                scope.spawn(move || tally(plan, range))
            })
            .collect();
        for worker in workers {
            // A panic in a worker is a bug, not a result: let it surface.
            let part = worker.join().unwrap_or_else(|panic| std::panic::resume_unwind(panic));
            for (total, one) in counts.iter_mut().zip(part) {
                total.add(one);
            }
        }
    });
    #[allow(clippy::cast_precision_loss, reason = "tallies of a few thousand sessions")]
    let rows = GAINS
        .iter()
        .zip(counts)
        .map(|(gain, sum)| Row {
            gain: *gain,
            kept: sum.kept as f64 / sessions as f64,
            by_rounds: sum.by_rounds as f64 / sessions as f64,
            rounds: sum.rounds as f64 / sessions as f64,
        })
        .collect();
    Ok(Power { rows, sessions, wrapped })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{EARLY_ROUNDS, decide, interleave_shuffled};

    /// A standard normal draw (Box-Muller).
    fn gauss(rng: &mut fastrand::Rng) -> f64 {
        let (u1, u2) = (1.0 - rng.f64(), rng.f64());
        (-2.0 * u1.ln()).sqrt() * (std::f64::consts::TAU * u2).cos()
    }

    /// `n` timings of one command: log-normal wobble of about `sd`, and now and then a run that
    /// something else on the machine slowed down by `burst` times or more.
    fn series(seed: u64, n: usize, sd: f64, burst: f64) -> Vec<f64> {
        let mut rng = fastrand::Rng::with_seed(seed);
        (0..n)
            .map(|_| {
                let t = (sd * gauss(&mut rng)).exp();
                if rng.f64() < 0.1 { t * (1.0 + burst * (1.0 + rng.f64())) } else { t }
            })
            .collect()
    }

    /// `n` timings whose speed swings slowly: by `swing` (a share) every `period` runs, with a
    /// log-normal wobble of about `sd` on top.
    fn drift(seed: u64, n: usize, sd: f64, swing: f64, period: f64) -> Vec<f64> {
        let mut rng = fastrand::Rng::with_seed(seed);
        (0..n)
            .map(|i| {
                #[allow(clippy::cast_precision_loss, reason = "a test series index")]
                let phase = std::f64::consts::TAU * i as f64 / period;
                (1.0 + swing * phase.sin()) * (sd * gauss(&mut rng)).exp()
            })
            .collect()
    }

    /// `n` timings of a machine that is much faster at the same place of every three runs (every
    /// third time is `fast` times the others), with a small wobble on top.
    fn slotted(seed: u64, n: usize, fast: f64) -> Vec<f64> {
        let mut rng = fastrand::Rng::with_seed(seed);
        (0..n).map(|i| if i % 3 == 0 { fast } else { 1.0 } * (0.01 * gauss(&mut rng)).exp()).collect()
    }

    fn row(power: &Power, gain: f64) -> Row {
        *power.rows.iter().find(|r| (r.gain - gain).abs() < 1e-12).expect("gain on the grid")
    }

    /// Fewer sessions than the real thing, because tests run unoptimized.
    const FEW: usize = 80;

    #[test]
    fn a_perfectly_steady_series_proves_small_gains_and_never_a_gain_that_is_not_there() {
        let power = replay(&[1.0; 63], None, &Policy::default(), FEW, 7).expect("replay");
        assert_eq!(power.rows.len(), GAINS.len());
        for gain in [0.0, 0.01, 0.02, 0.03] {
            assert_eq!(row(&power, gain).kept, 0.0, "gain {gain}");
        }
        for gain in [0.05, 0.08, 0.5] {
            assert_eq!(row(&power, gain).kept, 1.0, "gain {gain}");
            // identical times settle a session at the first round an early stop may look at, unless a
            // rhythm of the machine explains the places the candidate drew (27 of the 81 draws of
            // four rounds): those take a fifth round, a few a sixth or seventh
            let rounds = row(&power, gain).rounds;
            assert!(rounds >= EARLY_ROUNDS as f64 && rounds < EARLY_ROUNDS as f64 + 0.9, "gain {gain}: {rounds}");
            // ...and by the separation of the runs, not by the count of rounds won
            assert_eq!(row(&power, gain).by_rounds, 0.0, "gain {gain}");
        }
    }

    #[test]
    fn a_very_noisy_series_cannot_prove_a_small_gain() {
        let times = series(3, 63, 0.3, 1.0);
        let power = replay(&times, None, &Policy::default(), FEW, 7).expect("replay");
        assert!(row(&power, 0.05).kept < 0.5, "{:?}", power.rows);
        assert!(row(&power, 0.08).kept < 0.5, "{:?}", power.rows);
        // a large enough gain still shows through
        assert!(row(&power, 0.5).kept > 0.8, "{:?}", power.rows);
        assert!(row(&power, 0.0).kept <= FALSE_KEEP_BOUND, "{:?}", power.rows);
    }

    /// What an unchanged program may be called faster by: the interval (1 in 1000 or fewer, by its
    /// own level), the early stop (under 0.25%) and the rounds won (under 0.1%) add up to about this.
    const FALSE_KEEP_BOUND: f64 = 0.003;

    /// Sessions of an unchanged candidate on `times` (read as a ring), played one by one: how many
    /// the policy kept as faster. Only gain 0, so far more sessions fit in the time of a test.
    fn false_keeps(times: &[f64], sessions: usize, seed: u64) -> usize {
        let policy = Policy::default();
        (0..sessions)
            .filter(|&index| {
                let seed = splitmix(seed ^ splitmix(index as u64));
                let mut at = fastrand::Rng::with_seed(seed).usize(..times.len());
                let mut next = || {
                    at += 1;
                    (times[(at - 1) % times.len()], None)
                };
                replay_session(&mut next, 0.0, &policy, seed).kept
            })
            .count()
    }

    #[test]
    fn no_gain_is_almost_never_kept_even_on_a_noisy_series() {
        for (seed, sd, burst) in [(1, 0.01, 0.2), (2, 0.05, 0.5), (3, 0.3, 1.0)] {
            let times = series(seed, 63, sd, burst);
            let power = replay(&times, None, &Policy::default(), FEW, 11).expect("replay");
            let zero = row(&power, 0.0);
            assert!(zero.kept <= FALSE_KEEP_BOUND, "sd {sd}: {:?}", power.rows);
            assert!(zero.by_rounds <= zero.kept, "sd {sd}: {:?}", power.rows);
            // many more sessions, at gain 0 only
            let kept = false_keeps(&times, MANY, 5);
            assert!(kept as f64 / MANY as f64 <= FALSE_KEEP_BOUND, "sd {sd}: {kept} of {MANY}");
        }
    }

    /// Sessions for [`false_keeps`]: 0.3% of this is under one session, so not one may be kept.
    const MANY: usize = 250;

    /// Play the sessions of 4,000 seeds in which the candidate drew the fast run of each of the first
    /// four rounds, on a machine where `fast` says which runs those are. Returns how many there were.
    fn unlucky_sessions(fast: impl Fn(usize) -> bool) -> usize {
        let mut played = 0;
        for seed in 0..4000 {
            let order = interleave_shuffled(7, splitmix(seed ^ ORDER_SALT));
            if !(0..12).all(|run| (order[run] == Side::Candidate) == fast(run)) {
                continue;
            }
            let mut run = 0;
            let mut next = || {
                run += 1;
                (if run <= 12 && fast(run - 1) { 1.0 } else { 2.0 }, None)
            };
            let answer = replay_session(&mut next, 0.0, &Policy::default(), seed);
            assert!(!answer.kept, "an unchanged program was kept after {} rounds, seed {seed}", answer.rounds);
            assert!(answer.rounds >= 7, "seed {seed}");
            played += 1;
        }
        played
    }

    #[test]
    fn no_rhythm_of_the_machine_settles_an_unchanged_program_early() {
        // A fast run in every round, and each time the draw hands it to the candidate: 1 session in
        // 81, five times the budget of the early stop. The fast run comes back every three runs, in
        // alternating places, or every 3.5 runs.
        for (name, hits) in [("same place", [0, 3, 6, 9]), ("alternating", [0, 4, 6, 10]), ("every 3.5", [0, 3, 7, 10])]
        {
            let played = unlucky_sessions(|run| hits.contains(&run));
            assert!(played > 20, "{name}: {played}");
        }
    }

    #[test]
    fn a_machine_that_is_fast_in_one_place_of_every_round_cannot_fake_an_early_stop() {
        // With nothing changed, the candidate is in the fast place of all of its first four rounds
        // in 1 session of 81, and then every candidate run beats every run of the original. The
        // early stop refuses places that a rhythm explains, so none of those sessions is settled;
        // without that rule about 1 session in 80 would be kept.
        let times = slotted(1, 63, 0.5);
        let kept = false_keeps(&times, 400, 9);
        assert!(kept as f64 / 400.0 <= FALSE_KEEP_BOUND, "{kept} of 400");
        let power = replay(&times, None, &Policy::default(), FEW, 11).expect("replay");
        assert!(row(&power, 0.0).kept <= FALSE_KEEP_BOUND, "{:?}", power.rows);
    }

    #[test]
    fn a_machine_that_drifts_is_proved_by_the_rounds_where_the_interval_cannot() {
        // Speed swings by 40% over about 40 runs: a run is fairly compared with the runs next to
        // it, never with the whole session, so the interval is wide and the rounds are not.
        let times = drift(1, 63, 0.005, 0.4, 40.0);
        let power = replay(&times, None, &Policy::default(), FEW, 11).expect("replay");
        let (low, enough) = (row(&power, 0.03), row(&power, 0.12));
        assert!(low.kept <= 0.05, "{:?}", power.rows);
        assert!(enough.kept > 0.7, "{:?}", power.rows);
        assert!(enough.by_rounds > 0.6, "{:?}", power.rows);
        // a close first pass was extended, once, to the most rounds the policy allows at most
        assert!(enough.rounds > f64::from(Policy::default().runs), "{:?}", power.rows);
        assert!(enough.rounds <= f64::from(Policy::default().max_runs), "{:?}", power.rows);
        assert_eq!(row(&power, 0.0).by_rounds, 0.0, "{:?}", power.rows);
        for r in &power.rows {
            assert!(r.by_rounds <= r.kept, "{r:?}");
        }
    }

    #[test]
    fn a_larger_gain_is_kept_at_least_as_often_give_or_take_chance() {
        for (seed, sd, burst) in [(5, 0.02, 0.3), (6, 0.1, 0.6)] {
            let power = replay(&series(seed, 63, sd, burst), None, &Policy::default(), FEW, 3).expect("replay");
            for pair in power.rows.windows(2) {
                assert!(pair[1].kept + 0.1 >= pair[0].kept, "sd {sd}: {:?}", power.rows);
            }
        }
    }

    #[test]
    fn a_larger_gain_settles_in_fewer_rounds_on_a_steady_series() {
        let power = replay(&series(9, 63, 0.01, 0.0), None, &Policy::default(), FEW, 3).expect("replay");
        assert!(row(&power, 0.5).rounds <= row(&power, 0.05).rounds, "{:?}", power.rows);
        assert!(row(&power, 0.5).rounds <= f64::from(Policy::default().max_runs));
        assert!(row(&power, 0.0).rounds >= f64::from(Policy::default().runs) - 1e-9, "{:?}", power.rows);
    }

    #[test]
    fn the_same_series_and_seed_give_the_same_answer_and_another_seed_a_nearby_one() {
        let times = series(4, 63, 0.05, 0.4);
        let a = replay(&times, None, &Policy::default(), FEW, 5).expect("replay");
        assert_eq!(a, replay(&times, None, &Policy::default(), FEW, 5).expect("replay"));
        let b = replay(&times, None, &Policy::default(), FEW, 6).expect("replay");
        assert_ne!(a, b);
        for (x, y) in a.rows.iter().zip(&b.rows) {
            assert!((x.kept - y.kept).abs() < 0.35, "{x:?} {y:?}");
        }
    }

    #[test]
    fn the_intervals_come_from_the_seed_of_a_verification_not_from_a_seed_of_the_session() {
        // Three equal times in every round: whatever order is drawn, every side sees the same
        // numbers. Only the draws of the intervals could tell two sessions apart, so one fixed
        // seed for them means every session of this series ends the same way, at every gain.
        let rounds = series(11, 7, 0.06, 0.0);
        let times: Vec<f64> = rounds.iter().flat_map(|t| [*t; 3]).collect();
        let policy = Policy { runs: 7, max_runs: 7, early_stop: false, ..Policy::default() };
        // Find the gain at which the interval's low end meets the bar, for the seed of a
        // verification. A seed of its own for each session would end some of them on the other side.
        let proves = |saved: f64| {
            let candidate: Vec<f64> = rounds.iter().map(|t| t * (1.0 - saved)).collect();
            decide(&rounds, &candidate, &rounds, policy.min_gain, DEFAULT_SEED).standing == Standing::Faster
        };
        let (mut low, mut high) = (0.0, 0.5);
        assert!(!proves(low) && proves(high));
        for _ in 0..30 {
            let middle = (low + high) / 2.0;
            if proves(middle) { high = middle } else { low = middle }
        }
        for step in -8..=8 {
            let saved = high + 0.0005 * f64::from(step);
            let ends = |seed: u64| {
                let mut at = 0;
                let mut next = || {
                    at += 1;
                    (times[(at - 1) % times.len()], None)
                };
                replay_session(&mut next, saved, &policy, seed)
            };
            let first = ends(1);
            for seed in 2..=20 {
                assert_eq!(ends(seed), first, "saved {saved}, session seed {seed}");
            }
        }
    }

    #[test]
    fn a_short_series_is_read_as_a_ring_and_a_long_one_is_not() {
        let policy = Policy::default();
        // 63 times is exactly one longest session: one start, so sessions would repeat each other
        assert!(replay(&series(1, 63, 0.05, 0.0), None, &policy, 8, 1).expect("replay").wrapped);
        assert!(replay(&series(1, 20, 0.05, 0.0), None, &policy, 8, 1).expect("replay").wrapped);
        // 63 + 11 times give twelve different starts that stay inside the series
        assert!(replay(&series(1, 63 + 10, 0.05, 0.0), None, &policy, 8, 1).expect("replay").wrapped);
        assert!(!replay(&series(1, 63 + 11, 0.05, 0.0), None, &policy, 8, 1).expect("replay").wrapped);
        assert!(!replay(&series(1, 120, 0.05, 0.0), None, &policy, 8, 1).expect("replay").wrapped);
    }

    #[test]
    fn a_session_never_runs_past_the_end_of_a_series_that_is_not_wrapped() {
        let times = series(2, 100, 0.05, 0.3);
        let policy = Policy::default();
        let plan = Plan { times: &times, load: None, policy, seed: 9, starts: 100 - 63 + 1 };
        let mut furthest = 0;
        for index in 0..200 {
            let seed = splitmix(plan.seed ^ splitmix(index));
            let start = fastrand::Rng::with_seed(seed).u32(..plan.starts) as usize;
            let mut at = start;
            let mut next = || {
                furthest = furthest.max(at);
                at += 1;
                (times[at - 1], None)
            };
            replay_session(&mut next, 0.0, &policy, seed);
        }
        assert!(furthest < times.len());
    }

    #[test]
    fn knowing_the_load_proves_gains_the_times_alone_cannot_and_none_that_are_not_there() {
        // other programs take 30 to 60% of the machine and make a run up to a third slower
        let mut rng = fastrand::Rng::with_seed(21);
        let load: Vec<f64> = (0..200).map(|_| 0.3 + 0.3 * rng.f64()).collect();
        let times: Vec<f64> = load.iter().map(|busy| (busy + 0.02 * gauss(&mut rng)).exp()).collect();
        let play = |load| replay(&times, load, &Policy::default(), 200, 5).expect("replay");
        let (blind, seeing) = (play(None), play(Some(&load)));
        assert!(row(&blind, 0.08).kept < 0.3, "{blind:?}");
        assert!(row(&seeing, 0.08).kept > 0.45, "{seeing:?}");
        for gain in [0.0, 0.01, 0.02] {
            assert_eq!(row(&seeing, gain).kept, 0.0, "gain {gain}");
        }
        let short = replay(&times, Some(&load[1..]), &Policy::default(), 10, 5).expect_err("must be refused");
        assert!(short.to_string().contains("load"));
    }

    #[test]
    fn what_cannot_be_replayed_is_refused_with_a_reason() {
        let policy = Policy::default();
        let refused = |times: &[f64], policy: &Policy, sessions: usize| {
            replay(times, None, policy, sessions, 1).expect_err("must be refused").to_string()
        };
        assert!(refused(&[1.0; 11], &policy, 10).contains("at least 12"));
        assert!(refused(&[], &policy, 10).contains("found 0"));
        let mut bad = vec![1.0; 30];
        bad[4] = f64::NAN;
        assert!(refused(&bad, &policy, 10).contains("wall time 5 is NaN"));
        bad[4] = 0.0;
        assert!(refused(&bad, &policy, 10).contains("wall time 5 is 0"));
        bad[4] = -1.0;
        assert!(refused(&bad, &policy, 10).contains("above zero"));
        bad[4] = f64::INFINITY;
        assert!(refused(&bad, &policy, 10).contains("inf"));
        assert!(refused(&[1.0; 30], &policy, 0).contains("at least one session"));
        let bad_policy = |change: fn(&mut Policy)| {
            let mut p = policy;
            change(&mut p);
            refused(&[1.0; 30], &p, 10)
        };
        assert!(bad_policy(|p| p.runs = 2).contains("runs must be at least 3"));
        assert!(bad_policy(|p| p.max_runs = 5).contains("maxRuns"));
        assert!(bad_policy(|p| p.max_runs = 101).contains("maxRuns"));
        assert!(bad_policy(|p| p.min_gain = f64::NAN).contains("minGain"));
        assert!(bad_policy(|p| p.min_gain = 1.0).contains("minGain"));
        assert!(bad_policy(|p| p.min_gain = -0.1).contains("minGain"));
    }

    #[test]
    fn the_cheap_test_never_says_no_where_decisive_says_yes() {
        let mut rng = fastrand::Rng::with_seed(21);
        let mut settled = 0;
        for round in 0..400_u64 {
            let rounds = 3 + rng.usize(..5);
            let sd = [0.005, 0.02, 0.1][rng.usize(..3)];
            let saved = [0.0, 0.03, 0.1, 0.4][rng.usize(..4)];
            let take = |rng: &mut fastrand::Rng, scale: f64| -> Vec<f64> {
                (0..rounds).map(|_| scale * (sd * gauss(rng)).exp()).collect()
            };
            let base = take(&mut rng, 1.0);
            let candidate = take(&mut rng, 1.0 - saved);
            let control = take(&mut rng, 1.0);
            if decisive(&base, &candidate, &control, 0.03, round).is_some() {
                settled += 1;
                assert!(may_be_settled(&base, &candidate, &control, 0.03), "{base:?} {candidate:?} {control:?}");
            }
        }
        // the property was exercised, not vacuous
        assert!(settled > 20, "{settled}");
    }
}
