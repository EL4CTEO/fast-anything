//! Replays timing sessions from real wall times, to compare stopping rules before they ship.
//!
//!     cargo run --release -p fa-stats --example sessions -- times.txt [runs] [max_runs] [min_gain] [trials]
//!
//! `times.txt` holds wall times in seconds of one unchanged command, one per line, in the order
//! they were taken. A session takes consecutive times from a random place in the file, hands them
//! to the three sides in the scheduled order (so drift and bursts stay where they really were) and
//! divides the candidate's by a true speedup. For each speedup it prints how often the fixed rule
//! (all `runs` rounds, extended once to `max_runs` on a close call) and the early rule (the same,
//! but stopping as soon as [`fa_stats::decisive`] settles it) keep the candidate, call it slower,
//! and how many rounds they took.

use fa_core::proof::Standing;
use fa_stats::{Side, decide, decisive, interleave_shuffled};

/// The worker's "close call": the median is past the bar, the interval is not.
fn close_call(d: &fa_stats::Decision, gain: f64) -> bool {
    d.judged && d.standing == Standing::Same && d.speedup > (1.0 + d.noise).max(1.0 / (1.0 - gain))
}

struct Outcome {
    standing: Standing,
    rounds: usize,
}

fn session(times: &[f64], speedup: f64, runs: u32, max_runs: u32, gain: f64, seed: u64, early: bool) -> Outcome {
    let mut rng = fastrand::Rng::with_seed(seed);
    let need = 3 * max_runs as usize;
    let start = rng.usize(..times.len() - need);
    let mut next = times[start..start + need].iter().copied();
    let mut sides: [Vec<f64>; 3] = Default::default();
    let mut target = runs;
    loop {
        let done = sides[0].len();
        let order_seed = if done == 0 { seed } else { seed ^ fa_stats::EXTENSION_SALT };
        let remaining = target - u32::try_from(done).unwrap_or(u32::MAX);
        for (i, side) in interleave_shuffled(remaining, order_seed).iter().enumerate() {
            let t = next.next().unwrap_or(1.0);
            match side {
                Side::Base => sides[0].push(t),
                Side::Candidate => sides[1].push(t / speedup),
                Side::Control => sides[2].push(t),
            }
            let rounds = sides[0].len();
            if early
                && i % 3 == 2
                && done == 0
                && rounds < target as usize
                && let Some(e) = decisive(&sides[0], &sides[1], &sides[2], gain, seed)
            {
                return Outcome { standing: e.decision.standing, rounds };
            }
        }
        let d = decide(&sides[0], &sides[1], &sides[2], gain, seed);
        if !(target < max_runs && close_call(&d, gain)) {
            return Outcome { standing: d.standing, rounds: sides[0].len() };
        }
        target = max_runs;
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(file) = args.first() else {
        eprintln!("usage: sessions times.txt [runs=7] [max_runs=21] [min_gain=0.03] [trials=4000]");
        std::process::exit(2);
    };
    let number = |i: usize, default: f64| args.get(i).and_then(|s| s.parse::<f64>().ok()).unwrap_or(default);
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "small counts typed by a person")]
    let (runs, max_runs, gain, trials) =
        (number(1, 7.0) as u32, number(2, 21.0) as u32, number(3, 0.03), number(4, 4000.0) as u64);
    let text = std::fs::read_to_string(file).unwrap_or_default();
    let times: Vec<f64> =
        text.lines().filter_map(|l| l.trim().parse::<f64>().ok()).filter(|t| t.is_finite() && *t > 0.0).collect();
    if times.len() < 3 * max_runs as usize + 2 {
        eprintln!("need more than {} times, found {}", 3 * max_runs, times.len());
        std::process::exit(2);
    }
    println!("{} times · {runs} runs, up to {max_runs} · minimum gain {gain} · {trials} sessions per row", times.len());
    println!("speedup | fixed: kept slower rounds | early: kept slower rounds | verdicts that differ");
    for speedup in [1.0, 1.02, 1.03, 1.05, 1.08, 1.12, 1.25, 1.5, 2.0, 5.0, 0.9, 0.5] {
        let mut tally = [[0_u64; 3]; 2];
        let mut differ = 0_u64;
        for t in 0..trials {
            let seed = t.wrapping_mul(0x9E37_79B9).wrapping_add(17);
            let fixed = session(&times, speedup, runs, max_runs, gain, seed, false);
            let quick = session(&times, speedup, runs, max_runs, gain, seed, true);
            for (row, o) in [(0, &fixed), (1, &quick)] {
                tally[row][0] += u64::from(o.standing == Standing::Faster);
                tally[row][1] += u64::from(o.standing == Standing::Slower);
                tally[row][2] += o.rounds as u64;
            }
            differ += u64::from(fixed.standing != quick.standing);
        }
        #[allow(clippy::cast_precision_loss, reason = "tallies of a few thousand sessions")]
        let share = |n: u64| 100.0 * n as f64 / trials as f64;
        #[allow(clippy::cast_precision_loss, reason = "tallies of a few thousand sessions")]
        let mean = |n: u64| n as f64 / trials as f64;
        println!(
            "{speedup:>7.2} | {:>6.2}% {:>6.2}% {:>5.2} | {:>6.2}% {:>6.2}% {:>5.2} | {:>5.2}%",
            share(tally[0][0]),
            share(tally[0][1]),
            mean(tally[0][2]),
            share(tally[1][0]),
            share(tally[1][1]),
            mean(tally[1][2]),
            share(differ)
        );
    }
}
