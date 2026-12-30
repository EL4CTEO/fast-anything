//! Compares ways of judging the same timing session, on real wall times.
//!
//!     cargo run --release -p fa-stats --example estimators -- times.txt [runs] [min_gain] [trials]
//!
//! Every rule sees the same `runs` rounds (no extension, no early stop) taken from consecutive
//! times of one unchanged command, with the candidate's divided by a true speedup:
//!
//! - `medians`: the shipped rule, [`fa_stats::decide`]. Each side is resampled on its own.
//! - `rounds`: the same ratio of medians, but whole rounds are resampled together, so whatever hit
//!   all three runs of a round stays together.
//! - `pairs`: the median of the per-round ratios `base / candidate`, rounds resampled together.
//!
//! All three use the same bar: the lower end must clear `max(1 + noise, 1 / (1 - min_gain))`,
//! with the noise measured the same way between the original and its control.

use fa_core::proof::Standing;
use fa_stats::{Side, decide, interleave_shuffled, median};

const RESAMPLES: usize = 2000;

fn quantile(sorted: &[f64], q: f64) -> f64 {
    #[allow(
        clippy::cast_precision_loss,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "an index into a short list"
    )]
    let at = ((sorted.len() - 1) as f64 * q).round() as usize;
    sorted[at]
}

/// 95% interval of `stat` over rounds resampled together.
fn block_interval(rounds: usize, seed: u64, stat: &dyn Fn(&[usize]) -> f64) -> (f64, f64) {
    let mut rng = fastrand::Rng::with_seed(seed);
    let mut picks = vec![0_usize; rounds];
    let mut values = Vec::with_capacity(RESAMPLES);
    for _ in 0..RESAMPLES {
        for p in &mut picks {
            *p = rng.usize(..rounds);
        }
        values.push(stat(&picks));
    }
    values.sort_unstable_by(f64::total_cmp);
    (quantile(&values, 0.025), quantile(&values, 0.975))
}

fn verdict(low: f64, high: f64, noise: f64, gain: f64) -> Standing {
    if low > (1.0 + noise).max(1.0 / (1.0 - gain)) {
        Standing::Faster
    } else if high < 1.0 / (1.0 + noise) {
        Standing::Slower
    } else {
        Standing::Same
    }
}

fn noise_of((low, high): (f64, f64)) -> f64 {
    (low - 1.0).abs().max((high - 1.0).abs()).max(0.005)
}

fn by_rounds(b: &[f64], c: &[f64], k: &[f64], gain: f64, seed: u64) -> Standing {
    let pick = |xs: &[f64], at: &[usize]| median(&at.iter().map(|i| xs[*i]).collect::<Vec<f64>>());
    let (low, high) = block_interval(b.len(), seed, &|at| pick(b, at) / pick(c, at));
    let noise = noise_of(block_interval(b.len(), seed ^ 1, &|at| pick(b, at) / pick(k, at)));
    verdict(low, high, noise, gain)
}

fn by_pairs(b: &[f64], c: &[f64], k: &[f64], gain: f64, seed: u64) -> Standing {
    let ratios = |xs: &[f64], ys: &[f64]| xs.iter().zip(ys).map(|(x, y)| x / y).collect::<Vec<f64>>();
    let (gainr, noiser) = (ratios(b, c), ratios(b, k));
    let pick = |xs: &[f64], at: &[usize]| median(&at.iter().map(|i| xs[*i]).collect::<Vec<f64>>());
    let (low, high) = block_interval(b.len(), seed, &|at| pick(&gainr, at));
    let noise = noise_of(block_interval(b.len(), seed ^ 1, &|at| pick(&noiser, at)));
    verdict(low, high, noise, gain)
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(file) = args.first() else {
        eprintln!("usage: estimators times.txt [runs=7] [min_gain=0.03] [trials=3000]");
        std::process::exit(2);
    };
    let number = |i: usize, default: f64| args.get(i).and_then(|s| s.parse::<f64>().ok()).unwrap_or(default);
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "small counts typed by a person")]
    let (runs, gain, trials) = (number(1, 7.0) as u32, number(2, 0.03), number(3, 3000.0) as u64);
    let text = std::fs::read_to_string(file).unwrap_or_default();
    let times: Vec<f64> =
        text.lines().filter_map(|l| l.trim().parse::<f64>().ok()).filter(|t| t.is_finite() && *t > 0.0).collect();
    let need = 3 * runs as usize;
    if times.len() < need + 2 {
        eprintln!("need more than {need} times, found {}", times.len());
        std::process::exit(2);
    }
    println!("{} times · {runs} rounds · minimum gain {gain} · {trials} sessions per row", times.len());
    println!("speedup | medians: kept slower | rounds: kept slower | pairs: kept slower");
    for speedup in [1.0, 1.02, 1.03, 1.05, 1.08, 1.12, 1.25, 1.5, 2.0, 5.0, 0.9, 0.5] {
        let mut tally = [[0_u64; 2]; 3];
        for t in 0..trials {
            let seed = t.wrapping_mul(0x9E37_79B9).wrapping_add(17);
            let mut rng = fastrand::Rng::with_seed(seed);
            let start = rng.usize(..times.len() - need);
            let mut sides: [Vec<f64>; 3] = Default::default();
            for (side, t) in interleave_shuffled(runs, seed).iter().zip(&times[start..start + need]) {
                match side {
                    Side::Base => sides[0].push(*t),
                    Side::Candidate => sides[1].push(*t / speedup),
                    Side::Control => sides[2].push(*t),
                }
            }
            let [b, c, k] = &sides;
            let verdicts =
                [decide(b, c, k, gain, seed).standing, by_rounds(b, c, k, gain, seed), by_pairs(b, c, k, gain, seed)];
            for (row, v) in verdicts.iter().enumerate() {
                tally[row][0] += u64::from(*v == Standing::Faster);
                tally[row][1] += u64::from(*v == Standing::Slower);
            }
        }
        #[allow(clippy::cast_precision_loss, reason = "tallies of a few thousand sessions")]
        let share = |n: u64| 100.0 * n as f64 / trials as f64;
        println!(
            "{speedup:>7.2} | {:>6.2}% {:>6.2}% | {:>6.2}% {:>6.2}% | {:>6.2}% {:>6.2}%",
            share(tally[0][0]),
            share(tally[0][1]),
            share(tally[1][0]),
            share(tally[1][1]),
            share(tally[2][0]),
            share(tally[2][1]),
        );
    }
}
