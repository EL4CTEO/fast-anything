//! Durations, fractions and sizes as people write them in `fast.toml`: `"150ms"`, `"5%"`, `"500MB"`.
//! All three also accept a bare number (seconds, a fraction of 1, bytes) and serialize as one.

#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "every cast here follows a check that the value is finite and not negative"
)]

use serde::{Deserialize, Serialize, Serializer};
use std::fmt;

#[derive(Deserialize)]
#[serde(untagged)]
enum Raw {
    Num(f64),
    Text(String),
}

fn split_unit(text: &str) -> Result<(f64, String), String> {
    let t = text.trim();
    let at = t.find(|c: char| !(c.is_ascii_digit() || c == '.' || c == '-' || c == '+' || c == '_')).unwrap_or(t.len());
    let number: f64 = t[..at].replace('_', "").parse().map_err(|_| format!("`{text}` doesn't start with a number"))?;
    Ok((number, t[at..].trim().to_ascii_lowercase()))
}

/// The longest time a setting can name. A longer one cannot become a `Duration` (or be waited for).
const LONGEST: f64 = 10.0 * 365.0 * 86_400.0;

/// A length of time, in seconds.
#[derive(Debug, Clone, Copy, PartialEq, PartialOrd, Default, Deserialize)]
#[serde(try_from = "Raw")]
pub struct Seconds(pub f64);

impl Seconds {
    pub fn parse(text: &str) -> Result<Self, String> {
        let (n, unit) = split_unit(text)?;
        let scale = match unit.as_str() {
            "" | "s" | "sec" | "secs" => 1.0,
            "ms" => 1e-3,
            "us" | "µs" => 1e-6,
            "m" | "min" | "mins" => 60.0,
            "h" | "hr" | "hrs" => 3600.0,
            other => return Err(format!("`{other}` isn't a time unit (use ms, s, m or h)")),
        };
        if n < 0.0 || !n.is_finite() {
            return Err(format!("`{text}` must be a positive length of time"));
        }
        if n * scale > LONGEST {
            return Err(format!("`{text}` is too long a time (the limit is 10 years)"));
        }
        Ok(Seconds(n * scale))
    }

    pub fn duration(self) -> std::time::Duration {
        std::time::Duration::try_from_secs_f64(self.0.max(0.0)).unwrap_or(std::time::Duration::from_secs_f64(LONGEST))
    }

    /// `850µs`, `42ms`, `1.25s`, `3m 05s`, `1h 02m`: three significant digits, never more.
    pub fn human(self) -> String {
        let s = self.0;
        if !s.is_finite() {
            "?".into()
        } else if s < 0.000_999_5 {
            format!("{:.0}µs", s * 1e6)
        } else if s < 0.999_5 {
            let ms = s * 1e3;
            if ms < 9.995 {
                format!("{ms:.2}ms")
            } else if ms < 99.95 {
                format!("{ms:.1}ms")
            } else {
                format!("{ms:.0}ms")
            }
        } else if s < 59.95 {
            if s < 9.995 { format!("{s:.2}s") } else { format!("{s:.1}s") }
        } else if s < 3600.0 {
            let total = s.round() as u64;
            format!("{}m {:02}s", total / 60, total % 60)
        } else {
            let total = (s / 60.0).round() as u64;
            format!("{}h {:02}m", total / 60, total % 60)
        }
    }
}

impl TryFrom<Raw> for Seconds {
    type Error = String;
    fn try_from(raw: Raw) -> Result<Self, String> {
        match raw {
            Raw::Num(n) if n >= 0.0 && n.is_finite() && n <= LONGEST => Ok(Seconds(n)),
            Raw::Num(n) if n.is_finite() && n > LONGEST => {
                Err(format!("{n} seconds is too long a time (the limit is 10 years)"))
            }
            Raw::Num(n) => Err(format!("{n} isn't a length of time")),
            Raw::Text(t) => Seconds::parse(&t),
        }
    }
}

impl Serialize for Seconds {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_f64(self.0)
    }
}

impl fmt::Display for Seconds {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.human())
    }
}

/// A share of something, where 1.0 is all of it. Written `"5%"` or `0.05`.
#[derive(Debug, Clone, Copy, PartialEq, PartialOrd, Default, Deserialize)]
#[serde(try_from = "Raw")]
pub struct Fraction(pub f64);

impl Fraction {
    pub fn parse(text: &str) -> Result<Self, String> {
        let (n, unit) = split_unit(text)?;
        let value = match unit.as_str() {
            "%" => n / 100.0,
            "" => n,
            "x" => n,
            other => return Err(format!("`{other}` isn't a share (write 5% or 0.05)")),
        };
        if !value.is_finite() || value < 0.0 {
            return Err(format!("`{text}` must be zero or more"));
        }
        Ok(Fraction(value))
    }

    /// `4.2%`, `37%`, `0.3%`.
    pub fn human(self) -> String {
        let p = self.0 * 100.0;
        if !p.is_finite() {
            "?".into()
        } else if p.abs() < 9.95 {
            format!("{p:.1}%")
        } else {
            format!("{p:.0}%")
        }
    }
}

impl TryFrom<Raw> for Fraction {
    type Error = String;
    fn try_from(raw: Raw) -> Result<Self, String> {
        match raw {
            Raw::Num(n) if n >= 0.0 && n.is_finite() => Ok(Fraction(n)),
            Raw::Num(n) => Err(format!("{n} isn't a share")),
            Raw::Text(t) => Fraction::parse(&t),
        }
    }
}

impl Serialize for Fraction {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_f64(self.0)
    }
}

impl fmt::Display for Fraction {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.human())
    }
}

/// A number of bytes. Written `"500MB"`, `"1.5GiB"` or a bare number.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default, Deserialize)]
#[serde(try_from = "Raw")]
pub struct ByteSize(pub u64);

impl ByteSize {
    pub fn parse(text: &str) -> Result<Self, String> {
        let (n, unit) = split_unit(text)?;
        let scale: f64 = match unit.as_str() {
            "" | "b" => 1.0,
            "kb" | "k" => 1e3,
            "mb" | "m" => 1e6,
            "gb" | "g" => 1e9,
            "kib" => 1024.0,
            "mib" => 1024.0 * 1024.0,
            "gib" => 1024.0 * 1024.0 * 1024.0,
            other => return Err(format!("`{other}` isn't a size unit (use KB, MB, GB, MiB or GiB)")),
        };
        if n < 0.0 || !n.is_finite() {
            return Err(format!("`{text}` must be a positive size"));
        }
        Ok(ByteSize((n * scale).round() as u64))
    }

    /// `812 B`, `4.2 KB`, `380 MB`, `1.6 GB` (decimal units, like the OS shows them).
    pub fn human(self) -> String {
        let b = self.0 as f64;
        let (value, unit) = if b < 1e3 {
            return format!("{} B", self.0);
        } else if b < 1e6 {
            (b / 1e3, "KB")
        } else if b < 1e9 {
            (b / 1e6, "MB")
        } else {
            (b / 1e9, "GB")
        };
        if value < 9.95 { format!("{value:.1} {unit}") } else { format!("{value:.0} {unit}") }
    }
}

impl TryFrom<Raw> for ByteSize {
    type Error = String;
    fn try_from(raw: Raw) -> Result<Self, String> {
        match raw {
            Raw::Num(n) if n >= 0.0 && n.is_finite() => Ok(ByteSize(n.round() as u64)),
            Raw::Num(n) => Err(format!("{n} isn't a size")),
            Raw::Text(t) => ByteSize::parse(&t),
        }
    }
}

impl Serialize for ByteSize {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_u64(self.0)
    }
}

impl fmt::Display for ByteSize {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.human())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_what_people_write() {
        assert_eq!(Seconds::parse("150ms").unwrap().0, 0.15);
        assert_eq!(Seconds::parse("5m").unwrap().0, 300.0);
        assert_eq!(Seconds::parse(" 2 s ").unwrap().0, 2.0);
        assert!(Seconds::parse("soon").is_err() && Seconds::parse("3 weeks").is_err());
        assert_eq!(Fraction::parse("5%").unwrap().0, 0.05);
        assert_eq!(Fraction::parse("0.2").unwrap().0, 0.2);
        assert_eq!(ByteSize::parse("500MB").unwrap().0, 500_000_000);
        assert_eq!(ByteSize::parse("1GiB").unwrap().0, 1 << 30);
    }

    #[test]
    fn a_time_too_long_to_wait_for_is_refused_not_a_panic() {
        // 3.6e23 seconds does not fit a Duration: from_secs_f64 used to panic on it.
        for text in ["99999999999999999999h", "99999999999999999999", "9999999999s"] {
            match Seconds::parse(text) {
                Ok(s) => assert!(std::panic::catch_unwind(|| s.duration()).is_ok(), "{text}"),
                Err(e) => assert!(e.contains("too long"), "{e}"),
            }
        }
        assert!(toml::from_str::<std::collections::HashMap<String, Seconds>>("a = 1e30").is_err());
        // A long but real timeout still works.
        assert_eq!(Seconds::parse("24h").unwrap().duration().as_secs(), 86_400);
    }

    #[test]
    fn read_and_write_as_numbers() {
        #[derive(Deserialize, Serialize)]
        struct T {
            a: Seconds,
            b: Fraction,
            c: ByteSize,
        }
        let t: T = toml::from_str("a = \"1m\"\nb = \"10%\"\nc = 2048").unwrap();
        assert_eq!((t.a.0, t.b.0, t.c.0), (60.0, 0.1, 2048));
        assert_eq!(serde_json::to_string(&t).unwrap(), r#"{"a":60.0,"b":0.1,"c":2048}"#);
    }

    #[test]
    fn human_forms() {
        assert_eq!(Seconds(0.0421).human(), "42.1ms");
        assert_eq!(Seconds(1.254).human(), "1.25s");
        assert_eq!(Seconds(185.0).human(), "3m 05s");
        assert_eq!(Fraction(0.042).human(), "4.2%");
        assert_eq!(Fraction(0.37).human(), "37%");
        assert_eq!(ByteSize(380_000_000).human(), "380 MB");
    }
}
