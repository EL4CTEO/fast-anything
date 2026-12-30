//! The order in which timed runs are taken. The fixed orders balance warm-up and drift exactly; the
//! shuffled order balances them only on average, and in exchange no machine can be in step with it.

use crate::bootstrap::mix;

/// One of the things that get timed in a session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Side {
    /// The original code.
    Base,
    /// The changed code.
    Candidate,
    /// The original code again: the noise control.
    Control,
}

/// Mixed into the seed so the order does not share a stream with the bootstrap draws.
const ORDER_SALT: u64 = 3;

/// Reorders the extra runs of an extended session. The first pass draws its order from the
/// session's order seed; the extension draws from that seed XOR this value, so the extra rounds do
/// not repeat the first schedule. A verification and the replay behind `noise` (see
/// [`power`](crate::power)) must use the same value, or the replay stops being a model of the
/// verification. That is why there is one definition, here.
pub const EXTENSION_SALT: u64 = 0x9E37_79B9_7F4A_7C15;

use Side::{Base as A, Candidate as B, Control as C};

/// Every order of three sides, in the order a long session walks through them. Each pair of
/// neighbours is a reversal of each other (`ABC` `CBA`), so over six rounds every side sits in
/// every slot exactly twice.
const SIX: [[Side; 3]; 6] = [[A, B, C], [C, B, A], [B, C, A], [A, C, B], [C, A, B], [B, A, C]];

/// What follows the whole six-round blocks, for 0 to 5 rounds left over. Each one keeps first and
/// last slots within one of even, and (except for a single round) every side's average slot equal.
const REST: [&[[Side; 3]]; 6] = [
    &[],
    &[[A, B, C]],
    &[[A, B, C], [C, B, A]],
    &[[A, B, C], [B, C, A], [C, A, B]],
    &[[A, B, C], [C, B, A], [B, C, A], [A, C, B]],
    &[[A, B, C], [B, C, A], [C, A, B], [A, C, B], [B, C, A]],
];

/// The order of timed runs for one session: `runs_per_side` rounds, each round taking every side
/// once, flattened into one list. Each side appears exactly `runs_per_side` times.
///
/// The order within a round is counterbalanced, so no side is systematically first or last:
/// with a control, rounds go `ABC CBA BCA ACB CAB BAC` (`A` is [`Side::Base`], `B` the candidate,
/// `C` the control) and repeat; without one, `AB BA AB BA`. Run the list from front to back.
///
/// The first run is always [`Side::Base`], so a cold start lands on the original. One cold run is
/// shrugged off by the medians, but a warm-up that lasts several runs is not. Either run one
/// discarded warm-up round first, or use [`interleave_seeded`], which also rotates who goes first.
pub fn interleave(runs_per_side: u32, with_control: bool) -> Vec<Side> {
    let rounds = runs_per_side as usize;
    if !with_control {
        return (0..rounds).flat_map(|i| if i % 2 == 0 { [A, B] } else { [B, A] }).collect();
    }
    let mut out = Vec::with_capacity(rounds * 3);
    for _ in 0..rounds / SIX.len() {
        out.extend(SIX.iter().flatten());
    }
    out.extend(REST[rounds % SIX.len()].iter().flatten());
    out
}

/// The six ways to name the three sides of the plan.
const NAMINGS: [[Side; 3]; 6] = [[A, B, C], [A, C, B], [B, A, C], [B, C, A], [C, A, B], [C, B, A]];

/// Like [`interleave`], but `seed` decides which side plays which part of the pattern, so over many
/// sessions every side takes its turn at going first and a cold start is not always paid by the
/// original. The same `seed` always gives the same order. Every property of [`interleave`] holds
/// (each side exactly `runs_per_side` times, counterbalanced slots) because the sides are only
/// renamed, never reordered inside the pattern.
pub fn interleave_seeded(runs_per_side: u32, with_control: bool, seed: u64) -> Vec<Side> {
    let pick = mix(seed, ORDER_SALT);
    let naming = if with_control {
        NAMINGS[(pick % 6) as usize % NAMINGS.len()]
    } else if pick.is_multiple_of(2) {
        [A, B, C]
    } else {
        [B, A, C]
    };
    let rename = |side: Side| match side {
        A => naming[0],
        B => naming[1],
        C => naming[2],
    };
    interleave(runs_per_side, with_control).into_iter().map(rename).collect()
}

/// Mixed into the seed so the shuffled order does not share a stream with anything else.
const SHUFFLE_SALT: u64 = 4;

/// The order of timed runs for `rounds` rounds of three sides, every round in an order of its own,
/// drawn from `seed`: each of the six orders is as likely as the others and no round depends on
/// another. The same `seed` always gives the same list. Each side appears exactly `rounds` times,
/// once per round, so run `i` of every side belongs to round `i`.
///
/// [`interleave`] balances the slots exactly, but its pattern is fixed: a machine in step with its
/// 18-run cycle favours one side in every session. With a seed that is new for every session and
/// that nothing on the machine depends on, no pattern can be in step with a drawn order, and the
/// round count of [`crate::paired`] becomes a test: with nothing changed, the draw alone decides
/// which side gets the fastest slot of a round. The price is the exact balance: a machine whose
/// speed depends on the place in the round can favour a side by luck for a few rounds, which is
/// why an early stop also checks [`varied_slots`].
pub fn interleave_shuffled(rounds: u32, seed: u64) -> Vec<Side> {
    let mut rng = fastrand::Rng::with_seed(mix(seed, SHUFFLE_SALT));
    let mut out = Vec::with_capacity(rounds as usize * 3);
    for _ in 0..rounds {
        // a `u32` draw, so the order is the same on every platform
        out.extend(NAMINGS[rng.u32(..6) as usize]);
    }
    out
}
/// True when no regular rhythm of the machine explains why the candidate got the places it did.
///
/// A session may only end early while this holds. With nothing changed, a machine that is fast for
/// one run in every round can hand all of those runs to the candidate, and four rounds in a row are
/// then a clean separation. The draw makes that rare (1 in 81), but not as rare as an early stop
/// promises. Two rhythms reach every round exactly once, and both are refused:
///
/// - a steady beat: something that comes back after the same stretch of time, whole number of runs
///   or not. The candidate's places in the session then lie on a straight line, rounded down;
/// - a pattern of rounds that repeats, seen at least twice.
///
/// Refusing costs a round or two on an unlucky draw, never a verdict. Load without any rhythm is
/// what the permutation test itself accounts for.
pub fn varied_slots(order: &[Side]) -> bool {
    let rounds = order.len() / 3;
    if rounds < crate::EARLY_ROUNDS || !order.len().is_multiple_of(3) {
        return false;
    }
    let places: Vec<usize> =
        order.iter().enumerate().filter(|(_, side)| **side == Side::Candidate).map(|(i, _)| i).collect();
    places.len() == rounds && !steady_beat(&places) && !repeats(&places)
}

/// Could one event per round, always `step` runs apart, have hit exactly these places? Run `p` is
/// hit when the event falls in `[p, p + 1)`, so two hits `n` rounds and `d` runs apart allow any
/// step between `(d - 1) / n` and `(d + 1) / n`. The beat exists when all pairs leave one in common.
fn steady_beat(places: &[usize]) -> bool {
    let (mut low, mut high) = (0.0_f64, f64::INFINITY);
    for (i, a) in places.iter().enumerate() {
        for (n, b) in places[i + 1..].iter().enumerate() {
            #[allow(clippy::cast_precision_loss, reason = "places in a session of at most 300 runs")]
            let (d, n) = ((b - a) as f64, (n + 1) as f64);
            low = low.max((d - 1.0) / n);
            high = high.min((d + 1.0) / n);
        }
    }
    low < high - 1e-9
}

/// Do the places inside the rounds follow a pattern of one or more rounds, seen at least twice?
fn repeats(places: &[usize]) -> bool {
    (1..=places.len() / 2).any(|period| places[period..].iter().zip(places).all(|(a, b)| a % 3 == b % 3))
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: [Side; 3] = [A, B, C];

    /// A session in which the candidate sat in these places of its rounds.
    fn candidate_in(slots: &[usize]) -> Vec<Side> {
        slots.iter().flat_map(|slot| std::array::from_fn::<_, 3, _>(|i| if i == *slot { B } else { A })).collect()
    }

    #[test]
    fn places_that_a_rhythm_explains_are_not_varied() {
        // the same place, alternating places, and a pattern of three rounds seen twice
        assert!(!varied_slots(&candidate_in(&[1, 1, 1, 1])));
        assert!(!varied_slots(&candidate_in(&[0, 1, 0, 1])));
        assert!(!varied_slots(&candidate_in(&[0, 2, 1, 0, 2, 1])));
        // something that comes back every 3.5 runs, or every 2.7
        assert!(!varied_slots(&candidate_in(&[0, 0, 1, 1])));
        assert!(!varied_slots(&candidate_in(&[2, 2, 1, 1])));
        // no rhythm gives these
        assert!(varied_slots(&candidate_in(&[0, 2, 1, 0])));
        assert!(varied_slots(&candidate_in(&[1, 1, 0, 2])));
        // too short to tell, or cut in the middle of a round
        assert!(!varied_slots(&candidate_in(&[0, 2, 1])));
        assert!(!varied_slots(&candidate_in(&[0, 2, 1, 0])[..11]));
    }

    #[test]
    fn a_beat_of_any_length_is_recognised_wherever_it_starts() {
        // one fast run every `step` runs: whenever it hits every round once, it must be refused
        let mut checked = 0;
        for step in (200..=400).map(|s| f64::from(s) / 100.0) {
            for phase in (0..30).map(|p| f64::from(p) / 10.0) {
                #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "small and positive")]
                let hits: Vec<usize> = (0..12).map(|k| (phase + step * f64::from(k)) as usize).collect();
                for rounds in 4..=6 {
                    let inside: Vec<usize> = hits.iter().copied().filter(|h| *h < 3 * rounds).collect();
                    if inside.len() == rounds && inside.iter().enumerate().all(|(r, h)| h / 3 == r) {
                        let slots: Vec<usize> = inside.iter().map(|h| h % 3).collect();
                        assert!(!varied_slots(&candidate_in(&slots)), "step {step} phase {phase}: {slots:?}");
                        checked += 1;
                    }
                }
            }
        }
        assert!(checked > 100, "{checked}");
    }

    #[test]
    fn most_draws_may_still_settle_at_the_first_look() {
        let free = (0..81).filter(|n| varied_slots(&candidate_in(&[n % 3, n / 3 % 3, n / 9 % 3, n / 27]))).count();
        assert_eq!(free, 54);
    }

    /// How often `side` sits at slot `slot` of its round.
    fn at_slot(order: &[Side], width: usize, side: Side, slot: usize) -> usize {
        order.chunks(width).filter(|round| round[slot] == side).count()
    }

    fn spread(counts: impl Iterator<Item = usize>) -> usize {
        let v: Vec<usize> = counts.collect();
        v.iter().max().copied().unwrap_or(0) - v.iter().min().copied().unwrap_or(0)
    }

    #[test]
    fn every_side_appears_exactly_the_asked_number_of_times() {
        for runs in 0..=30u32 {
            for with_control in [false, true] {
                let order = interleave(runs, with_control);
                let sides: &[Side] = if with_control { &ALL } else { &ALL[..2] };
                assert_eq!(order.len(), runs as usize * sides.len());
                for side in sides {
                    assert_eq!(order.iter().filter(|s| *s == side).count(), runs as usize, "{runs} {with_control}");
                }
                if !with_control {
                    assert!(!order.contains(&C));
                }
            }
        }
    }

    #[test]
    fn every_round_takes_each_side_once() {
        for runs in 1..=13u32 {
            let order = interleave(runs, true);
            for round in order.chunks(3) {
                let mut r = round.to_vec();
                r.sort();
                assert_eq!(r, ALL.to_vec());
            }
        }
    }

    #[test]
    fn no_side_is_systematically_first_or_last() {
        for runs in 1..=10u32 {
            let order = interleave(runs, true);
            let firsts = spread(ALL.iter().map(|s| at_slot(&order, 3, *s, 0)));
            let lasts = spread(ALL.iter().map(|s| at_slot(&order, 3, *s, 2)));
            assert!(firsts <= 1 && lasts <= 1, "runs {runs}: firsts {firsts}, lasts {lasts}");
        }
    }

    #[test]
    fn the_average_slot_is_equal_for_every_side_except_after_a_lone_round() {
        for runs in 1..=30u32 {
            let order = interleave(runs, true);
            let slot_sum =
                |side: Side| -> usize { order.chunks(3).map(|r| r.iter().position(|s| *s == side).unwrap_or(0)).sum() };
            let gap = spread(ALL.iter().map(|s| slot_sum(*s)));
            if runs % 6 == 1 {
                assert!(gap <= 2, "runs {runs}: gap {gap}");
            } else {
                assert_eq!(gap, 0, "runs {runs}");
            }
        }
    }

    #[test]
    fn a_full_block_of_six_rounds_follows_the_documented_pattern() {
        let order = interleave(6, true);
        let letters: String = order
            .iter()
            .map(|s| match s {
                A => 'A',
                B => 'B',
                C => 'C',
            })
            .collect();
        assert_eq!(letters, "ABCCBABCAACBCABBAC");
    }

    #[test]
    fn without_a_control_the_two_sides_swap_places_each_round() {
        assert_eq!(interleave(4, false), vec![A, B, B, A, A, B, B, A]);
        for runs in 1..=10u32 {
            let order = interleave(runs, false);
            let firsts = spread([A, B].iter().map(|s| at_slot(&order, 2, *s, 0)));
            assert!(firsts <= 1, "runs {runs}");
        }
    }

    #[test]
    fn the_plain_order_always_starts_with_the_original() {
        for runs in 1..=8u32 {
            assert_eq!(interleave(runs, true)[0], A);
            assert_eq!(interleave(runs, false)[0], A);
        }
    }

    #[test]
    fn a_seeded_order_is_repeatable_and_balanced_for_every_seed() {
        for seed in 0..40u64 {
            for runs in 1..=10u32 {
                let order = interleave_seeded(runs, true, seed);
                assert_eq!(order, interleave_seeded(runs, true, seed));
                for side in ALL {
                    assert_eq!(order.iter().filter(|s| **s == side).count(), runs as usize);
                }
                let firsts = spread(ALL.iter().map(|s| at_slot(&order, 3, *s, 0)));
                let lasts = spread(ALL.iter().map(|s| at_slot(&order, 3, *s, 2)));
                assert!(firsts <= 1 && lasts <= 1, "seed {seed} runs {runs}");
                let plain = interleave_seeded(runs, false, seed);
                assert_eq!(plain.len(), runs as usize * 2);
                assert!(!plain.contains(&C));
                assert!(spread([A, B].iter().map(|s| at_slot(&plain, 2, *s, 0))) <= 1);
            }
        }
    }

    #[test]
    fn seeds_rotate_who_goes_first() {
        for with_control in [true, false] {
            let firsts: std::collections::HashSet<Side> =
                (0..60u64).map(|seed| interleave_seeded(3, with_control, seed)[0]).collect();
            assert_eq!(firsts.len(), if with_control { 3 } else { 2 }, "{firsts:?}");
        }
        // and the original is not first more than about half of the time for three sides
        let base_first = (0..300u64).filter(|s| interleave_seeded(5, true, *s)[0] == A).count();
        assert!((60..=140).contains(&base_first), "{base_first}");
    }

    #[test]
    fn zero_runs_is_an_empty_plan() {
        assert!(interleave(0, true).is_empty());
        assert!(interleave(0, false).is_empty());
    }

    #[test]
    fn one_run_each_is_one_round() {
        assert_eq!(interleave(1, true), vec![A, B, C]);
        assert_eq!(interleave(1, false), vec![A, B]);
    }
    #[test]
    fn a_shuffled_order_takes_every_side_once_per_round() {
        for rounds in 0..=40u32 {
            let order = interleave_shuffled(rounds, 9);
            assert_eq!(order.len(), rounds as usize * 3);
            for round in order.chunks(3) {
                let mut sides = round.to_vec();
                sides.sort();
                assert_eq!(sides, ALL);
            }
        }
        assert_eq!(interleave_shuffled(12, 5), interleave_shuffled(12, 5));
        assert_ne!(interleave_shuffled(12, 5), interleave_shuffled(12, 6));
    }

    #[test]
    fn a_shuffled_order_uses_all_six_orders_alike_and_does_not_repeat_a_pattern() {
        let order = interleave_shuffled(60_000, 1);
        let mut seen = std::collections::BTreeMap::new();
        for round in order.chunks(3) {
            *seen.entry(round.to_vec()).or_insert(0usize) += 1;
        }
        assert_eq!(seen.len(), 6);
        // 10 000 each on average; 3% either way is more than ten standard deviations
        assert!(seen.values().all(|n| (9_700..=10_300).contains(n)), "{seen:?}");
        // a round says nothing about the next: each of the 36 pairs of neighbours is as common
        let rounds: Vec<&[Side]> = order.chunks(3).collect();
        let mut pairs = std::collections::BTreeMap::new();
        for w in rounds.windows(2) {
            *pairs.entry((w[0].to_vec(), w[1].to_vec())).or_insert(0usize) += 1;
        }
        assert_eq!(pairs.len(), 36);
        assert!(pairs.values().all(|n| (1_450..=1_890).contains(n)), "{pairs:?}");
    }
}
