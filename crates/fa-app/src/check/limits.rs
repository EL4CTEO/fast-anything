//! Hard limits a person sets, such as `--max-memory 512MiB`. Every measured run has to stay under them.

use serde::{Deserialize, Serialize};

use crate::cli::options::{self, Kind, LIMITS, Options};

/// What each limit is about: the resource, its name for people, and the unit it is measured in.
const MEASURES: &[(&str, &str, Unit)] = &[
    ("maxTime", "elapsed", Unit::Seconds),
    ("maxMemory", "memory", Unit::Bytes),
    ("maxCpu", "cpu", Unit::Seconds),
    ("maxGpu", "gpu", Unit::Milliseconds),
    ("maxVram", "vram", Unit::Bytes),
    ("maxRead", "read", Unit::Bytes),
    ("maxWrite", "write", Unit::Bytes),
];

/// The resources that are measured, in the order they are shown.
pub const METRICS: &[(&str, &str)] = &[
    ("memory", "Peak memory"),
    ("resident", "Peak RAM (direct)"),
    ("cpu", "CPU time"),
    ("gpu", "GPU engine time"),
    ("vram", "Video memory"),
    ("read", "Read I/O"),
    ("write", "Write I/O"),
];

pub fn label(metric: &str) -> &'static str {
    METRICS.iter().find(|(key, _)| *key == metric).map_or("Elapsed time", |(_, label)| label)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Unit {
    Seconds,
    Milliseconds,
    Bytes,
}

impl Unit {
    /// `1.234 s`, `512.0 MiB`
    pub fn show(self, amount: f64) -> String {
        match self {
            Unit::Seconds if amount < 1.0 => format!("{:.1} ms", amount * 1000.0),
            Unit::Seconds => format!("{amount:.3} s"),
            Unit::Milliseconds => format!("{amount:.2} ms"),
            Unit::Bytes => {
                let (mut size, mut unit) = (amount, "B");
                for next in ["KiB", "MiB", "GiB"] {
                    if size.abs() >= 1024.0 {
                        (size, unit) = (size / 1024.0, next);
                    }
                }
                let digits = if unit == "B" { 0 } else { 1 + usize::from(unit == "GiB") };
                format!("{size:.digits$} {unit}")
            }
        }
    }
}

/// `250ms`, `1.5s`, `512MiB` in seconds or whole bytes.
pub fn amount(kind: Kind, text: &str) -> Option<f64> {
    let split = text.find(|c: char| c.is_ascii_alphabetic())?;
    let (digits, unit) = text.split_at(split);
    let plain = digits.starts_with(|c: char| c.is_ascii_digit())
        && digits.ends_with(|c: char| c.is_ascii_digit())
        && digits.bytes().all(|b| b.is_ascii_digit() || b == b'.');
    if !plain {
        return None;
    }
    if kind == Kind::Time {
        // Through the decimal text, so that 250ms is exactly 0.25.
        let power = match unit {
            "ms" => "e-3",
            "s" => "",
            _ => return None,
        };
        return format!("{digits}{power}").parse().ok();
    }
    let factor: f64 = match unit {
        "B" => 1.0,
        "KB" => 1e3,
        "MB" => 1e6,
        "GB" => 1e9,
        "TB" => 1e12,
        "KiB" => 1024.0,
        "MiB" => 1_048_576.0,
        "GiB" => 1_073_741_824.0,
        "TiB" => 1_099_511_627_776.0,
        _ => return None,
    };
    // Bytes are counted whole. A part of one is not allowed.
    let bytes = (digits.parse::<f64>().ok()? * factor).floor();
    (bytes < 9_007_199_254_740_992.0).then_some(bytes)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Pass,
    Exceeded,
    Unavailable,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Limit {
    pub metric: String,
    pub requested: String,
    pub limit: f64,
    pub unit: Unit,
    pub observed_max: Option<f64>,
    pub runs: usize,
    pub above: Option<usize>,
    pub status: Status,
}

impl Limit {
    pub fn text(&self) -> String {
        let name = label(&self.metric);
        let (Some(most), Some(above)) = (self.observed_max, self.above) else {
            return format!("{name}: the limit of {} could not be checked, some readings are missing.", self.requested);
        };
        let shown = self.unit.show(most);
        let shown = if above > 0 && shown == self.unit.show(self.limit) { format!("{shown} ({most})") } else { shown };
        let runs = self.runs;
        let limit = &self.requested;
        if above > 0 {
            format!("{name}: up to {shown}, over the limit of {limit} in {above} of {runs} runs.")
        } else {
            format!("{name}: never more than {shown}, under the limit of {limit} in all {runs} runs.")
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Report {
    pub status: Status,
    pub checks: Vec<Limit>,
}

impl Report {
    pub fn summary(&self) -> String {
        match self.checks.iter().find(|check| check.status == self.status && self.status != Status::Pass) {
            Some(check) => check.text(),
            None => "Every run stayed under all the limits.".into(),
        }
    }
}

/// Holds the readings of every run against the limits in `options`. `read` gives those of a resource, or of
/// the elapsed time.
pub fn check(options: &Options, read: impl Fn(&str) -> Vec<f64>) -> Option<Report> {
    let runs = read("elapsed").len();
    let checks: Vec<Limit> = MEASURES
        .iter()
        .filter_map(|&(key, metric, unit)| {
            let requested = options.text(key)?;
            let limit = amount(options::find(key)?.kind, requested)?;
            let limit = if unit == Unit::Milliseconds { limit * 1000.0 } else { limit };
            let values = read(metric);
            let complete = runs > 0 && values.len() == runs && values.iter().all(|v| v.is_finite() && *v >= 0.0);
            let above = complete.then(|| values.iter().filter(|v| **v > limit).count());
            Some(Limit {
                metric: metric.into(),
                requested: requested.into(),
                limit,
                unit,
                observed_max: complete.then(|| values.iter().copied().fold(0.0, f64::max)),
                runs,
                above,
                status: match above {
                    None => Status::Unavailable,
                    Some(0) => Status::Pass,
                    Some(_) => Status::Exceeded,
                },
            })
        })
        .collect();
    let worst = |status| checks.iter().any(|check| check.status == status);
    let status = if worst(Status::Exceeded) {
        Status::Exceeded
    } else if worst(Status::Unavailable) {
        Status::Unavailable
    } else {
        Status::Pass
    };
    (!checks.is_empty()).then_some(Report { status, checks })
}

pub fn any(options: &Options) -> bool {
    options.any(LIMITS)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn amounts_are_exact() {
        assert_eq!(amount(Kind::Time, "250ms"), Some(0.25));
        assert_eq!(amount(Kind::Time, "1.5s"), Some(1.5));
        assert_eq!(amount(Kind::Size, "1.5KiB"), Some(1536.0));
        assert_eq!(amount(Kind::Size, "0.5B"), Some(0.0));
        for wrong in ["5", "5m", "s", ".5s", "5.s", "1e3s", "-1s"] {
            assert_eq!(amount(Kind::Time, wrong), None, "{wrong}");
        }
        assert_eq!(amount(Kind::Size, "10mb"), None);
    }

    #[test]
    fn every_run_counts() {
        let options = Options::default().with("maxTime", "1s").with("maxMemory", "1KiB");
        let read = |memory: Vec<f64>| {
            check(&options, |key| if key == "elapsed" { vec![0.5, 0.9, 0.7] } else { memory.clone() }).unwrap()
        };
        assert_eq!(read(vec![10.0, 1024.0, 30.0]).status, Status::Pass);
        let over = read(vec![10.0, 1025.0, 30.0]);
        assert_eq!(over.status, Status::Exceeded);
        assert_eq!(over.summary(), "Peak memory: up to 1.0 KiB (1025), over the limit of 1KiB in 1 of 3 runs.");
        assert_eq!(read(vec![10.0]).status, Status::Unavailable);
        assert!(check(&Options::default(), |_| vec![1.0]).is_none());
    }

    #[test]
    fn amounts_are_shown_short() {
        assert_eq!(Unit::Bytes.show(536_870_912.0), "512.0 MiB");
        assert_eq!(Unit::Bytes.show(12.0), "12 B");
        assert_eq!(Unit::Bytes.show(1_610_612_736.0), "1.50 GiB");
        assert_eq!(Unit::Seconds.show(0.0123), "12.3 ms");
    }
}
