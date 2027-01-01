//! Whether memory keeps growing. Checkpoint 0 follows a warmup batch, each of the ten others an identical
//! batch.

use serde::{Deserialize, Serialize};

pub const BATCHES: usize = 10;

/// The smallest rise over the batches that counts. Counters of the operating system also move with the
/// allocator and other things in the process.
pub fn threshold_bytes(resident: bool) -> u64 {
    if resident { 1024 * 1024 } else { 128 * 1024 }
}

/// The fitted rise must dwarf the usual distance of a reading from the line.
const NOISE_MARGIN: f64 = 8.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Growth,
    Stable,
    Inconclusive,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Analysis {
    pub status: Status,
    pub growth_bytes: i64,
    pub bytes_per_call: f64,
    pub reason: String,
    pub trend_bytes: i64,
    pub noise_bytes: i64,
}

/// The median slope of every pair of readings (Theil-Sen): one wild reading has little pull.
fn slope(values: &[f64]) -> f64 {
    let mut slopes = Vec::new();
    for (i, a) in values.iter().enumerate() {
        for (j, b) in values.iter().enumerate().skip(i + 1) {
            slopes.push((b - a) / (j - i) as f64);
        }
    }
    fa_stats::median(&slopes)
}

#[allow(clippy::cast_possible_truncation, reason = "memory sizes are far below the limits of i64")]
fn round(value: f64) -> i64 {
    value.round() as i64
}

/// `bytes` are the eleven readings of one run, `calls` the calls or requests in one batch.
pub fn analyze(bytes: &[u64], calls: usize, resident: bool) -> Analysis {
    let mut result = Analysis {
        status: Status::Inconclusive,
        growth_bytes: 0,
        bytes_per_call: 0.0,
        reason: "The run must provide exactly 11 checkpoints and at least one call per batch.".into(),
        trend_bytes: 0,
        noise_bytes: 0,
    };
    if bytes.len() != BATCHES + 1 || calls == 0 {
        return result;
    }
    // Work from the first reading, so that the size of the baseline cannot change the verdict.
    let rise: Vec<f64> = bytes.iter().map(|&b| b as f64 - bytes[0] as f64).collect();
    let deltas: Vec<f64> = rise.windows(2).map(|pair| pair[1] - pair[0]).collect();
    let tail = &deltas[BATCHES - 3..];
    let growth = rise[BATCHES];
    let step = slope(&rise);
    let trend = step * BATCHES as f64;
    let offsets: Vec<f64> = rise.iter().enumerate().map(|(i, v)| v - step * i as f64).collect();
    let center = fa_stats::median(&offsets);
    let noise = fa_stats::mad(&offsets.iter().map(|o| o - center).collect::<Vec<_>>());
    // The halves share checkpoint 5. Both must agree with the whole run, and the later one must not be
    // slowing down as a cache that fills does.
    let (early, late) = (slope(&rise[..6]), slope(&rise[5..]));
    let rising = |delta: &f64| *delta >= step / 4.0;
    let floor = threshold_bytes(resident) as f64;
    let least = floor / BATCHES as f64;
    let sustained = trend >= floor
        && growth >= floor.max(trend / 2.0)
        && trend >= NOISE_MARGIN * noise
        && deltas.iter().filter(|d| rising(d)).count() >= 8
        && tail.iter().all(rising)
        && [early, late].iter().all(|half| *half >= step / 2.0 && *half <= step * 2.0)
        && late >= early * 2.0 / 3.0;

    let quiet = "No sustained growth was observed in this run.";
    (result.status, result.reason) = if sustained {
        let what = if resident {
            "Process memory kept rising"
        } else {
            "Retained memory kept rising after forced garbage collection"
        };
        (Status::Growth, format!("{what}, including in the last three batches."))
    } else if trend < floor {
        (Status::Stable, format!("{quiet} Any overall trend stayed below the detection floor."))
    } else if tail.iter().all(|d| d.abs() < least) {
        (Status::Stable, format!("{quiet} Memory stayed level in the last three batches."))
    } else if deltas.iter().filter(|d| **d >= least).count() <= 2 {
        (Status::Stable, format!("{quiet} Memory only rose in isolated steps."))
    } else {
        (Status::Inconclusive, "Memory moved too unevenly to tell whether the growth is sustained.".into())
    };
    result.growth_bytes = round(growth);
    result.bytes_per_call = step / calls as f64;
    result.trend_bytes = round(trend);
    result.noise_bytes = round(noise);
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(rise: [u64; 11], resident: bool) -> Status {
        analyze(&rise.map(|r| 50_000_000 + r), 10, resident).status
    }

    #[test]
    fn verdicts_for_typical_shapes() {
        const K: u64 = 1024;
        let line = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10];
        assert_eq!(run(line.map(|i| i * 40 * K), false), Status::Growth);
        // The same rise is below what a process counter can show.
        assert_eq!(run(line.map(|i| i * 40 * K), true), Status::Stable);
        assert_eq!(run(line.map(|i| i * 200 * K), true), Status::Growth);
        assert_eq!(run(line.map(|i| i * K), false), Status::Stable);
        // A cache that fills, then stays.
        assert_eq!(run(line.map(|i| i.min(5) * 100 * K), false), Status::Stable);
        // One large step.
        assert_eq!(run(line.map(|i| u64::from(i >= 4) * 900 * K), false), Status::Stable);
        // Rises early and slows down without stopping.
        let slowing = [0, 300, 550, 750, 900, 1000, 1070, 1130, 1180, 1220, 1260].map(|k| k * K);
        assert_ne!(run(slowing, false), Status::Growth);
        // One outlier does not hide a steady rise.
        let mut spiked = line.map(|i| i * 40 * K);
        spiked[4] += 900 * K;
        assert_eq!(run(spiked, false), Status::Growth);
        let linear = analyze(&line.map(|i| 50_000_000 + i * 40 * K), 10, false);
        assert_eq!(linear.growth_bytes, (400 * K) as i64);
        assert_eq!(linear.trend_bytes, (400 * K) as i64);
        assert_eq!(linear.bytes_per_call, (4 * K) as f64);
        let mut spiked_end = line.map(|i| 50_000_000 + i * 40 * K);
        spiked_end[10] += 900 * K;
        let robust = analyze(&spiked_end, 10, false);
        assert_eq!(robust.growth_bytes, (1300 * K) as i64);
        assert_eq!(robust.trend_bytes, (400 * K) as i64);
        assert_eq!(analyze(&[1, 2, 3], 10, false).status, Status::Inconclusive);
        assert_eq!(analyze(&[0; 11], 0, false).status, Status::Inconclusive);
    }
}
