//! New inputs from recorded ones, on wire values and with no knowledge of the language.
//!
//! For a repeated (string, start, end) shape, the first few cases also exercise
//! empty and one-character subranges over nonempty storage. Otherwise a
//! generated case is a recorded one with one to three mutations at random places in its
//! arguments (and, less often, in the receiver). A mutation keeps the type of what it changes, so
//! most calls stay meaningful and reach deep into the code instead of failing at the door. About
//! 70% of the mutations are neighbours of the value (likely valid), 30% are boundaries.
//!
//! What is mutated, by wire type:
//!
//! - **integers**: +-1, +-2, doubled, halved, negated, 0, 1, -1, 2, 2^31-1, 2^31, 2^53, 2^63 (as the
//!   wire writes them), or what another seed has at the same place.
//! - **floats**: one step up or down, +-1%, negated, 0.0, -0.0, 1.0, 5e-324, 1.7e308, and (boundary
//!   only) NaN and the infinities in wire form.
//! - **bools** are flipped. **null** stays, or takes what another seed has at that place.
//! - **strings**: empty, one character, a character dropped, doubled or swapped, case changed,
//!   white space at an end, non-ASCII text (`é`, `ß`, `İ`, `日本`, `e` + U+0301, an emoji outside the
//!   BMP, a ZWJ sequence), very long (up to 10,000 characters), a string from another seed. A string
//!   that looks like a number gets numeric neighbours (`"12"` to `"13"`, `"012"`, `"-12"`, `"1e3"`).
//! - **lists**: empty, one element, one dropped, one duplicated, two swapped, reversed, shuffled,
//!   sorted, doubled, ten times longer (at most 5,000 elements), one element mutated in the same
//!   way, spliced with another seed's list at that place. **Tuples** the same, but never a
//!   different length. **Sets** as lists, then de-duplicated.
//! - **dicts** (plain, `dict` and `map` forms): one value mutated; rarely a key dropped or the key
//!   order changed (written in `dict` form, as the wire says).
//! - **objects**: one field mutated, the class kept.
//! - **bytes**: a byte flipped, dropped or added, or none at all.
//! - **dates and datetimes**: one day or one second either way, month and year ends and starts,
//!   29 February, the epoch. **Decimals** as numeric strings.
//! - **left as they are**: ndarrays, shared and ref values (a copy that breaks the ids would not
//!   be a value any more), times, timedeltas, `undefined` and values of an unknown tag. A container
//!   that holds a shared or ref value anywhere inside is never reshaped, only mutated inside.
//!
//! The depth of a mutation is limited, and one generated input is never more than 1 MiB serialized.

use crate::b64;
use fa_core::capture::{Case, CaseOrigin};
use fa_core::wire;
use serde_json::{Map, Number, Value};

/// Largest generated input, serialized.
const MAX_INPUT_BYTES: usize = 1 << 20;
/// Most elements a mutation makes a list hold.
const MAX_LIST: usize = 5000;
/// Longest string a mutation makes, in characters.
const MAX_STRING: usize = 10_000;
/// How deep into a value a mutation reaches.
const MAX_MUT_DEPTH: usize = 8;
/// How many attempts in a row may give nothing new before the space is called small.
const STALE_LIMIT: u32 = 600;
/// Share of mutations that are neighbours rather than boundaries.
const NEIGHBOURS: f64 = 0.7;

const NON_ASCII: [&str; 7] =
    ["é", "ß", "İ", "日本", "e\u{301}", "\u{1F600}", "\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}"];

#[cfg(test)]
/// Generates up to `count` new cases for `target` from the usable recorded ones in `seeds`.
///
/// Only seed cases of that target that can be replayed and made no outside calls are used: a call
/// that talked to the outside cannot be asked again with other inputs. The cases come out with ids
/// `f1`, `f2`, ..., origin [`CaseOrigin::Fuzz`], the same target and `at_ms` as their seed, mutated
/// `args`, `kwargs` and `this`, and no result: the original will be asked. The same `(seeds,
/// count, seed)` always gives the same cases. No two have the same input ([`Case::input_hash`]) and
/// none equals a seed's. There are fewer than `count` when the space of mutations is small.
pub fn generate(target: &str, seeds: &[Case], count: u32, seed: u64) -> Vec<Case> {
    generated(target, seeds, count, seed).collect()
}

/// Produce the same deterministic sequence as generate without retaining a
/// full second corpus of JSON trees. Stop pulling when the trial fails.
pub fn generated<'a>(target: &'a str, seeds: &'a [Case], count: u32, seed: u64) -> impl Iterator<Item = Case> + 'a {
    let usable: Vec<&Case> =
        seeds.iter().filter(|c| c.target == target && c.usable() && !c.has_effects() && !has_opaque(c)).collect();
    let mut seen: std::collections::HashSet<String> = seeds.iter().map(Case::input_hash).collect();
    let mut fuzzer = Fuzzer { rng: fastrand::Rng::with_seed(seed), seeds: usable.clone() };
    let columns = if count >= 4 { text_ranges(&usable) } else { Vec::new() };
    let mut ranges = 0u32;
    let limit = if columns.is_empty() { 0 } else { (count / 2).min(4) };
    let mut produced = 0;
    // Inputs with a number far above anything recorded wait until the end. As a size it can hang
    // both versions, and the caller gives up after a few hangs: the other inputs come first.
    let huge = usable.iter().map(|c| largest_int(c)).max().unwrap_or(0).max(256).saturating_mul(4);
    let mut later: Vec<Case> = Vec::new();
    let mut sorted = false;
    let mut emitted = 0;
    std::iter::from_fn(move || {
        let mut stale = 0;
        while !usable.is_empty() && produced < count && stale < STALE_LIMIT {
            let base = if ranges < limit { usable[0] } else { usable[fuzzer.rng.usize(..usable.len())] };
            let mut case = Case {
                target: target.to_string(),
                args: base.args.clone(),
                kwargs: base.kwargs.clone(),
                this: base.this.clone(),
                at_ms: base.at_ms,
                origin: CaseOrigin::Fuzz,
                ..Case::default()
            };
            let changed = if ranges < limit {
                bounded_text(&mut case, &columns, ranges);
                ranges += 1;
                true
            } else {
                let rounds = fuzzer.mutation_count();
                let mut changed = false;
                for _ in 0..rounds {
                    changed |= fuzzer.mutate_case(&mut case);
                }
                changed
            };
            if !changed || input_size(&case) > MAX_INPUT_BYTES || !seen.insert(case.input_hash()) {
                stale += 1;
                continue;
            }
            produced += 1;
            if largest_int(&case) > huge {
                later.push(case);
                continue;
            }
            return Some(numbered(case, &mut emitted));
        }
        // Largest last, so that the ones least likely to hang are asked first.
        if !std::mem::replace(&mut sorted, true) {
            later.sort_by_cached_key(|c| std::cmp::Reverse(largest_int(c)));
        }
        later.pop().map(|case| numbered(case, &mut emitted))
    })
}

/// Ids follow the order in which the cases are handed out: `f1`, `f2`, ...
fn numbered(case: Case, emitted: &mut u32) -> Case {
    *emitted += 1;
    Case { id: format!("f{emitted}"), ..case }
}

// A short range over longer backing text can expose a changed < versus <=
// even when full-length calls have the same answer. Restrict inference to
// repeatedly observed argument triples. ASCII indices agree for UTF-8 bytes,
// Unicode scalars and UTF-16 units. No function or parameter names are used.
fn text_ranges(seeds: &[&Case]) -> Vec<usize> {
    if seeds.len() < 3 {
        return Vec::new();
    }
    (0..seeds[0].args.len().saturating_sub(2).min(32))
        .filter(|&i| {
            seeds.iter().all(|case| {
                let Some([Value::String(text), start, end]) = case.args.get(i..i + 3) else { return false };
                !text.is_empty()
                    && text.is_ascii()
                    && text.len() <= MAX_STRING
                    && end.as_u64() == Some(text.len() as u64)
                    && start.as_u64().is_some_and(|s| s <= text.len() as u64)
            })
        })
        .take(2)
        .collect()
}

fn bounded_text(case: &mut Case, columns: &[usize], variant: u32) {
    // Both ranges use the same backing string. Start with one empty range,
    // alternate which one, then check an interior point and a nonzero offset.
    let Some(ch) = columns.first().and_then(|i| case.args.get(*i)).and_then(Value::as_str).and_then(|s| s.get(..1))
    else {
        return;
    };
    let text = Value::String(ch.repeat(3));
    for (n, &i) in columns.iter().enumerate() {
        let (start, end) = match variant {
            0 | 1 if u32::try_from(n) == Ok(variant) => (0, 0),
            0 | 1 => (0, 1),
            2 if n == 0 => (1, 1),
            2 => (0, 2),
            _ => (1, 2),
        };
        case.args[i] = text.clone();
        case.args[i + 1] = Value::from(start);
        case.args[i + 2] = Value::from(end);
    }
}

fn has_opaque(case: &Case) -> bool {
    case.args.iter().any(wire::contains_opaque)
        || case.kwargs.values().any(wire::contains_opaque)
        || case.this.as_ref().is_some_and(wire::contains_opaque)
}

/// The largest magnitude of any integer in a case's input.
fn largest_int(case: &Case) -> u128 {
    fn of(v: &Value) -> u128 {
        let own = int_of(v).map_or(0, i128::unsigned_abs);
        match v {
            Value::Array(items) => items.iter().map(of).fold(own, u128::max),
            Value::Object(map) => map.values().map(of).fold(own, u128::max),
            _ => own,
        }
    }
    case.args.iter().chain(case.kwargs.values()).chain(&case.this).map(of).max().unwrap_or(0)
}

fn input_size(case: &Case) -> usize {
    serde_json::to_vec(&(&case.args, &case.kwargs, &case.this)).map_or(usize::MAX, |bytes| bytes.len())
}

// ------------------------------------------------------------------------------------ places

/// One step from the root of a case's input to a value inside it.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Step {
    Arg(usize),
    Kw(String),
    This,
    Idx(usize),
    Key(String),
}

/// The value at `place` in a case, when it has one.
fn fetch<'a>(case: &'a Case, place: &[Step]) -> Option<&'a Value> {
    let (first, rest) = place.split_first()?;
    let mut value = match first {
        Step::Arg(i) => case.args.get(*i)?,
        Step::Kw(k) => case.kwargs.get(k)?,
        Step::This => case.this.as_ref()?,
        _ => return None,
    };
    for step in rest {
        value = child(value, step)?;
    }
    Some(value)
}

fn child<'a>(value: &'a Value, step: &Step) -> Option<&'a Value> {
    match (step, wire::tag(value)) {
        (Step::Idx(i), None) => value.as_array()?.get(*i),
        (Step::Idx(i), Some("tuple" | "set")) => value.get("v")?.as_array()?.get(*i),
        (Step::Idx(i), Some("dict" | "map")) => value.get("v")?.as_array()?.get(*i)?.get(1),
        (Step::Key(k), None) => value.as_object()?.get(k),
        (Step::Key(k), Some("object")) => value.get("fields")?.as_object()?.get(k),
        (Step::Key(k), Some("dict")) => value
            .get("v")?
            .as_array()?
            .iter()
            .find(|pair| pair.get(0).and_then(Value::as_str) == Some(k.as_str()))?
            .get(1),
        _ => None,
    }
}

// ----------------------------------------------------------------------------------- numbers

const TWO_31: i128 = 1 << 31;
const TWO_53: i128 = 1 << 53;
const TWO_63: i128 = 1 << 63;

fn int_of(v: &Value) -> Option<i128> {
    match v {
        Value::Number(n) => n.as_i64().map(i128::from).or_else(|| n.as_u64().map(i128::from)),
        Value::Object(_) if wire::tag(v) == Some("int") => v.get("v")?.as_str()?.trim().parse().ok(),
        _ => None,
    }
}

/// An integer as the wire writes it: plain up to 2^53, a tagged decimal string beyond.
fn wire_int(n: i128) -> Value {
    match i64::try_from(n) {
        Ok(small) if n.abs() <= TWO_53 => Value::from(small),
        _ => serde_json::json!({"$t": "int", "v": n.to_string()}),
    }
}

fn float_of(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) if n.is_f64() => n.as_f64(),
        Value::Object(_) if wire::tag(v) == Some("float") => match v.get("v")?.as_str()? {
            "NaN" => Some(f64::NAN),
            "Infinity" => Some(f64::INFINITY),
            "-Infinity" => Some(f64::NEG_INFINITY),
            "-0.0" => Some(-0.0),
            other => other.parse().ok(),
        },
        _ => None,
    }
}

/// A float as the wire writes it: plain when JSON can say it, a tagged text for NaN, the
/// infinities and minus zero.
fn wire_float(f: f64) -> Value {
    if f.is_nan() {
        serde_json::json!({"$t": "float", "v": "NaN"})
    } else if f == f64::INFINITY {
        serde_json::json!({"$t": "float", "v": "Infinity"})
    } else if f == f64::NEG_INFINITY {
        serde_json::json!({"$t": "float", "v": "-Infinity"})
    } else if f == 0.0 && f.is_sign_negative() {
        serde_json::json!({"$t": "float", "v": "-0.0"})
    } else {
        Number::from_f64(f).map_or(Value::Null, Value::Number)
    }
}

// ---------------------------------------------------------------------------------- shapes

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Shape {
    Null,
    Bool,
    Int,
    Float,
    Str,
    Decimal,
    Date,
    DateTime,
    Bytes,
    List,
    Tuple,
    Set,
    Dict,
    Map,
    Object,
    /// Mutating it would not give a value any more, or there is nothing to vary.
    Fixed,
}

fn shape(v: &Value) -> Shape {
    match v {
        Value::Null => Shape::Null,
        Value::Bool(_) => Shape::Bool,
        Value::Number(n) => {
            if n.is_f64() {
                Shape::Float
            } else {
                Shape::Int
            }
        }
        Value::String(_) => Shape::Str,
        Value::Array(_) => Shape::List,
        Value::Object(_) => match wire::tag(v) {
            None => Shape::Dict,
            Some("int") if int_of(v).is_some() => Shape::Int,
            Some("float") if float_of(v).is_some() => Shape::Float,
            Some("decimal") => Shape::Decimal,
            Some("date") => Shape::Date,
            Some("datetime") => Shape::DateTime,
            Some("bytes") => Shape::Bytes,
            Some("tuple") => Shape::Tuple,
            Some("set") => Shape::Set,
            Some("dict") => Shape::Dict,
            Some("map") => Shape::Map,
            Some("object") => Shape::Object,
            Some(_) => Shape::Fixed,
        },
    }
}

/// Whether a shared or ref value sits anywhere inside `v`.
fn contains_sharing(v: &Value) -> bool {
    match v {
        Value::Array(items) => items.iter().any(contains_sharing),
        Value::Object(map) => matches!(wire::tag(v), Some("shared" | "ref")) || map.values().any(contains_sharing),
        _ => false,
    }
}

fn escape_key(key: &str) -> String {
    if key.starts_with('$') && key.trim_start_matches('$') == "t" { format!("${key}") } else { key.to_string() }
}

fn unescape_key(key: &str) -> String {
    if key.starts_with("$$") && key.trim_start_matches('$') == "t" { key[1..].to_string() } else { key.to_string() }
}

/// A rough size in bytes of the value written as JSON; enough to tell what is far too big.
fn approx_size(v: &Value) -> usize {
    match v {
        Value::Null | Value::Bool(_) => 5,
        Value::Number(_) => 8,
        Value::String(s) => s.len() + 2,
        Value::Array(items) => 2 + items.iter().map(|i| approx_size(i) + 1).sum::<usize>(),
        Value::Object(map) => 2 + map.iter().map(|(k, i)| k.len() + 4 + approx_size(i)).sum::<usize>(),
    }
}

/// About how big `items` would be after being repeated `times` over, cut to the longest list
/// allowed: asked before building the longer list, so that a seed near the size limit is not
/// copied ten times only to be thrown away.
fn grown_size(items: &[Value], times: usize) -> usize {
    let one: usize = items.iter().map(|i| approx_size(i) + 1).sum();
    let len = items.len().max(1);
    one.saturating_mul((len * times).min(MAX_LIST).max(len)) / len
}

/// A total order over wire values, for the "sorted" mutation: by kind (null, booleans, numbers,
/// strings, everything else), then numbers by value (`f64::total_cmp`, so NaN has a place),
/// strings by text, and anything left over (equal numbers, other values) by its written form.
/// Being total matters: the sort panics on an order that contradicts itself.
fn value_order(a: &Value, b: &Value) -> std::cmp::Ordering {
    fn number(v: &Value) -> Option<f64> {
        int_of(v).map(|n| n as f64).or_else(|| float_of(v))
    }
    fn rank(v: &Value) -> u8 {
        match v {
            Value::Null => 0,
            Value::Bool(_) => 1,
            _ if number(v).is_some() => 2,
            Value::String(_) => 3,
            _ => 4,
        }
    }
    rank(a)
        .cmp(&rank(b))
        .then_with(|| match (number(a), number(b)) {
            (Some(x), Some(y)) => x.total_cmp(&y),
            _ => std::cmp::Ordering::Equal,
        })
        .then_with(|| match (a, b) {
            (Value::String(x), Value::String(y)) => x.cmp(y),
            _ => a.to_string().cmp(&b.to_string()),
        })
}

// ------------------------------------------------------------------------------------- dates

fn is_leap(year: i64) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

fn days_in_month(year: i64, month: i64) -> i64 {
    match month {
        2 if is_leap(year) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// Days since 1970-01-01 of a calendar date.
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// The calendar date of a count of days since 1970-01-01.
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(month <= 2), month, day)
}

/// An ISO 8601 date or datetime taken apart so that it can be moved by days and seconds.
struct Moment {
    days: i64,
    /// Seconds into the day, for a datetime.
    seconds: Option<i64>,
    separator: char,
    /// What follows the whole seconds: a fraction and a UTC offset, kept as written.
    tail: String,
}

impl Moment {
    fn parse(text: &str, with_time: bool) -> Option<Moment> {
        let b = text.as_bytes();
        if b.len() < 10 || !text.is_char_boundary(10) {
            return None;
        }
        let digits = |range: std::ops::Range<usize>| -> Option<i64> {
            let part = text.get(range)?;
            part.bytes().all(|c| c.is_ascii_digit()).then(|| part.parse().ok())?
        };
        let (year, month, day) = (digits(0..4)?, digits(5..7)?, digits(8..10)?);
        if b[4] != b'-'
            || b[7] != b'-'
            || !(1..=12).contains(&month)
            || !(1..=days_in_month(year, month)).contains(&day)
        {
            return None;
        }
        let days = days_from_civil(year, month, day);
        if !with_time {
            return (b.len() == 10).then_some(Moment { days, seconds: None, separator: 'T', tail: String::new() });
        }
        if b.len() < 19 || !(b[10] == b'T' || b[10] == b' ') || b[13] != b':' || b[16] != b':' {
            return None;
        }
        let (h, m, s) = (digits(11..13)?, digits(14..16)?, digits(17..19)?);
        if h > 23 || m > 59 || s > 60 {
            return None;
        }
        Some(Moment {
            days,
            seconds: Some(h * 3600 + m * 60 + s),
            separator: char::from(b[10]),
            tail: text.get(19..)?.to_string(),
        })
    }

    fn render(&self) -> Option<String> {
        let (year, month, day) = civil_from_days(self.days);
        if !(1..=9999).contains(&year) {
            return None;
        }
        let date = format!("{year:04}-{month:02}-{day:02}");
        Some(match self.seconds {
            None => date,
            Some(s) => {
                format!("{date}{}{:02}:{:02}:{:02}{}", self.separator, s / 3600, s % 3600 / 60, s % 60, self.tail)
            }
        })
    }

    fn moved(&self, days: i64, seconds: Option<i64>) -> Moment {
        Moment { days, seconds, separator: self.separator, tail: self.tail.clone() }
    }

    /// Every neighbour and boundary of the moment: (neighbours, boundaries).
    fn variants(&self) -> (Vec<Moment>, Vec<Moment>) {
        let (year, month, _) = civil_from_days(self.days);
        let mut near = vec![self.moved(self.days + 1, self.seconds), self.moved(self.days - 1, self.seconds)];
        if let Some(s) = self.seconds {
            for step in [1, -1] {
                let total = self.days * 86_400 + s + step;
                near.push(self.moved(total.div_euclid(86_400), Some(total.rem_euclid(86_400))));
            }
        }
        near.push(self.moved(days_from_civil(year, month, days_in_month(year, month)), self.seconds));
        near.push(self.moved(days_from_civil(year, month, 1), self.seconds));
        let leap = (year..year + 9).find(|y| is_leap(*y)).unwrap_or(year);
        let far = vec![
            self.moved(days_from_civil(year, 12, 31), self.seconds),
            self.moved(days_from_civil(year, 1, 1), self.seconds),
            self.moved(days_from_civil(leap, 2, 29), self.seconds),
            self.moved(0, self.seconds.map(|_| 0)),
        ];
        (near, far)
    }
}

// ------------------------------------------------------------------------------ number text

/// Text that reads as a number: digits, a sign, a point, an exponent.
fn looks_numeric(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| c.is_ascii_digit() || "+-.eE".contains(c)) && s.parse::<f64>().is_ok()
}

/// Neighbours of numeric text: the next and previous number, a leading zero, the other sign,
/// an exponent.
fn numeric_neighbours(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    if let Ok(n) = s.parse::<i128>() {
        out.push((n + 1).to_string());
        out.push((n - 1).to_string());
        out.push(match s.strip_prefix('-') {
            Some(rest) => format!("-0{rest}"),
            None => format!("0{s}"),
        });
        out.push(s.strip_prefix('-').map_or_else(|| format!("-{s}"), str::to_string));
        out.push("1e3".to_string());
        out.push(format!("{s}.0"));
    } else if let Ok(x) = s.parse::<f64>() {
        out.push(s.strip_prefix('-').map_or_else(|| format!("-{s}"), str::to_string));
        out.push(format!("{}", x * 1.01));
        out.push(format!("{s}0"));
        out.push("1e3".to_string());
        out.push(format!("{}", x + 1.0));
    }
    out.retain(|candidate| candidate != s);
    out
}

// ------------------------------------------------------------------------------------ fuzzer

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SeqOp {
    Empty,
    One,
    Drop,
    Dup,
    Swap,
    Reverse,
    Shuffle,
    Sorted,
    Doubled,
    Tenfold,
    Splice,
}

struct Fuzzer<'a> {
    rng: fastrand::Rng,
    seeds: Vec<&'a Case>,
}

impl Fuzzer<'_> {
    fn coin(&mut self, p: f64) -> bool {
        self.rng.f64() < p
    }

    /// One mutation in half the cases, two in three tenths, three in the rest.
    fn mutation_count(&mut self) -> usize {
        match self.rng.u8(0..10) {
            0..=4 => 1,
            5..=7 => 2,
            _ => 3,
        }
    }

    /// A value that a random seed has at `place`, when the types agree with `current` (anything
    /// but null may replace null).
    fn other_at(&mut self, place: &[Step], current: &Value) -> Option<Value> {
        let seed = self.seeds[self.rng.usize(..self.seeds.len())];
        let found = fetch(seed, place)?;
        let fits = if current.is_null() {
            !found.is_null()
        } else {
            !found.is_null() && wire::type_name(found) == wire::type_name(current) && shape(found) == shape(current)
        };
        fits.then(|| found.clone())
    }

    /// One of the candidates that differs from `current`: a neighbour 70% of the time, a boundary
    /// otherwise (the other group when one is empty).
    fn choose(&mut self, neighbours: Vec<Value>, boundaries: Vec<Value>, current: &Value) -> Option<Value> {
        let keep = |list: Vec<Value>| -> Vec<Value> { list.into_iter().filter(|c| c != current).collect() };
        let (neighbours, boundaries) = (keep(neighbours), keep(boundaries));
        let first_near = self.coin(NEIGHBOURS);
        let pool =
            if neighbours.is_empty() || (!boundaries.is_empty() && !first_near) { boundaries } else { neighbours };
        if pool.is_empty() {
            return None;
        }
        let at = self.rng.usize(..pool.len());
        pool.into_iter().nth(at)
    }

    /// Mutates one place in `case`: an argument, a keyword argument or (less often) the receiver.
    fn mutate_case(&mut self, case: &mut Case) -> bool {
        let slots = case.args.len() + case.kwargs.len();
        for _ in 0..6 {
            let use_this = case.this.is_some() && (slots == 0 || self.coin(0.12));
            if !use_this && slots == 0 {
                return false;
            }
            let changed = if use_this {
                let Some(this) = case.this.as_mut() else { return false };
                self.mutate_node(this, &mut vec![Step::This], 0)
            } else {
                let pick = self.rng.usize(..slots);
                if pick < case.args.len() {
                    self.mutate_node(&mut case.args[pick], &mut vec![Step::Arg(pick)], 0)
                } else {
                    let Some(name) = case.kwargs.keys().nth(pick - case.args.len()).cloned() else { return false };
                    let Some(value) = case.kwargs.get_mut(&name) else { return false };
                    self.mutate_node(value, &mut vec![Step::Kw(name)], 0)
                }
            };
            if changed {
                return true;
            }
        }
        false
    }

    /// Mutates `v` (at `place` in its case) in place. False when nothing changed.
    fn mutate_node(&mut self, v: &mut Value, place: &mut Vec<Step>, depth: usize) -> bool {
        if depth > MAX_MUT_DEPTH {
            return false;
        }
        match shape(v) {
            Shape::Null => {
                if self.coin(0.5) {
                    return false;
                }
                match self.other_at(place, v) {
                    Some(other) => {
                        *v = other;
                        true
                    }
                    None => false,
                }
            }
            Shape::Bool => {
                *v = Value::Bool(v.as_bool() != Some(true));
                true
            }
            Shape::Int => self.mutate_int(v, place),
            Shape::Float => self.mutate_float(v, place),
            Shape::Str => self.mutate_string(v, place),
            Shape::Decimal => self.mutate_decimal(v),
            Shape::Date => self.mutate_moment(v, false),
            Shape::DateTime => self.mutate_moment(v, true),
            Shape::Bytes => self.mutate_bytes(v),
            Shape::List | Shape::Tuple | Shape::Set => self.mutate_sequence(v, place, depth),
            Shape::Dict | Shape::Map => self.mutate_dict(v, place, depth),
            Shape::Object => self.mutate_object(v, place, depth),
            Shape::Fixed => false,
        }
    }

    // -------------------------------------------------------------------------------- scalars

    fn mutate_int(&mut self, v: &mut Value, place: &[Step]) -> bool {
        let Some(n) = int_of(v) else { return false };
        let mut near: Vec<Value> = [
            n.checked_add(1),
            n.checked_sub(1),
            n.checked_add(2),
            n.checked_sub(2),
            n.checked_mul(2),
            Some(n / 2),
            n.checked_neg(),
        ]
        .into_iter()
        .flatten()
        .map(wire_int)
        .collect();
        near.extend(self.other_at(place, v));
        let far = [0, 1, -1, 2, TWO_31 - 1, TWO_31, TWO_53, TWO_63].into_iter().map(wire_int).collect();
        self.replace(v, near, far)
    }

    fn mutate_float(&mut self, v: &mut Value, place: &[Step]) -> bool {
        let Some(x) = float_of(v) else { return false };
        let mut near: Vec<Value> =
            [x.next_up(), x.next_down(), x * 1.01, x * 0.99, -x].into_iter().map(wire_float).collect();
        near.extend(self.other_at(place, v));
        let far = [0.0, -0.0, 1.0, 5e-324, 1.7e308, f64::NAN, f64::INFINITY, f64::NEG_INFINITY]
            .into_iter()
            .map(wire_float)
            .collect();
        self.replace(v, near, far)
    }

    fn replace(&mut self, v: &mut Value, near: Vec<Value>, far: Vec<Value>) -> bool {
        match self.choose(near, far, v) {
            Some(new) => {
                *v = new;
                true
            }
            None => false,
        }
    }

    fn mutate_string(&mut self, v: &mut Value, place: &[Step]) -> bool {
        let Some(text) = v.as_str() else { return false };
        if looks_numeric(text) && self.coin(0.5) {
            let near: Vec<Value> = numeric_neighbours(text).into_iter().map(Value::String).collect();
            if !near.is_empty() {
                return self.replace(v, near, Vec::new());
            }
        }
        for _ in 0..4 {
            let new = if self.coin(NEIGHBOURS) { self.string_near(text, place, v) } else { self.string_far(text) };
            if let Some(new) = new.filter(|n| n != text) {
                *v = Value::String(new);
                return true;
            }
        }
        false
    }

    /// A string close to `text`: a character dropped, doubled or swapped, the case changed, white
    /// space at an end, or another seed's string.
    fn string_near(&mut self, text: &str, place: &[Step], current: &Value) -> Option<String> {
        let mut chars: Vec<char> = text.chars().collect();
        let at = if chars.is_empty() { 0 } else { self.rng.usize(..chars.len()) };
        match self.rng.u8(0..10) {
            0 if !chars.is_empty() => {
                chars.remove(at);
            }
            1 if !chars.is_empty() => {
                let c = chars[at];
                chars.insert(at, c);
            }
            2 if chars.len() > 1 => {
                let i = self.rng.usize(..chars.len() - 1);
                chars.swap(i, i + 1);
            }
            3 => return Some(text.to_uppercase()),
            4 => return Some(text.to_lowercase()),
            5 => {
                return Some(
                    chars
                        .iter()
                        .map(|c| {
                            let swapped =
                                if c.is_uppercase() { c.to_lowercase().next() } else { c.to_uppercase().next() };
                            swapped.unwrap_or(*c)
                        })
                        .collect(),
                );
            }
            6 => return Some(format!(" {text}")),
            7 => return Some(format!("{text} ")),
            8 => return Some(format!("{text}\n")),
            9 => return self.other_at(place, current).and_then(|o| o.as_str().map(str::to_string)),
            _ => return None,
        }
        Some(chars.into_iter().collect())
    }

    /// A boundary string: empty, one character, non-ASCII text, or very long.
    fn string_far(&mut self, text: &str) -> Option<String> {
        let chars: Vec<char> = text.chars().collect();
        let variant = NON_ASCII[self.rng.usize(..NON_ASCII.len())];
        match self.rng.u8(0..5) {
            0 => Some(String::new()),
            1 if !chars.is_empty() => Some(chars[self.rng.usize(..chars.len())].to_string()),
            2 => {
                let mut out = chars;
                let at = self.rng.usize(..=out.len());
                for (offset, c) in variant.chars().enumerate() {
                    out.insert(at + offset, c);
                }
                Some(out.into_iter().collect())
            }
            3 => Some(variant.to_string()),
            4 => {
                let total = [100usize, 1000, MAX_STRING][self.rng.usize(..3)];
                let unit: &[char] = if chars.is_empty() { &['a'] } else { &chars };
                Some(unit.iter().cycle().take(total).collect())
            }
            _ => None,
        }
    }

    fn mutate_decimal(&mut self, v: &mut Value) -> bool {
        let text = v.get("v").and_then(Value::as_str).unwrap_or("").to_string();
        let near: Vec<String> = numeric_neighbours(&text);
        let far: Vec<String> = ["0", "-0", "1", "-1", "0.0", "NaN", "Infinity", "1e-28"].map(String::from).to_vec();
        let wrap = |list: Vec<String>| -> Vec<Value> {
            list.into_iter().map(|s| serde_json::json!({"$t": "decimal", "v": s})).collect()
        };
        self.replace(v, wrap(near), wrap(far))
    }

    fn mutate_moment(&mut self, v: &mut Value, with_time: bool) -> bool {
        let Some(moment) = v.get("v").and_then(Value::as_str).and_then(|t| Moment::parse(t, with_time)) else {
            return false;
        };
        let tag = if with_time { "datetime" } else { "date" };
        let (near, far) = moment.variants();
        let wrap = |list: Vec<Moment>| -> Vec<Value> {
            list.iter().filter_map(Moment::render).map(|s| serde_json::json!({"$t": tag, "v": s})).collect()
        };
        self.replace(v, wrap(near), wrap(far))
    }

    fn mutate_bytes(&mut self, v: &mut Value) -> bool {
        let Some(mut data) = v.get("b64").and_then(Value::as_str).and_then(b64::decode) else { return false };
        let kind = if data.is_empty() { 2 } else { self.rng.u8(0..4) };
        match kind {
            0 => {
                let at = self.rng.usize(..data.len());
                data[at] ^= 1 << self.rng.u8(0..8);
            }
            1 => {
                let at = self.rng.usize(..data.len());
                data.remove(at);
            }
            2 => {
                let at = self.rng.usize(..=data.len());
                data.insert(at, self.rng.u8(..));
            }
            _ => data.clear(),
        }
        let Some(object) = v.as_object_mut() else { return false };
        object.insert("b64".into(), Value::String(b64::encode(&data)));
        true
    }

    // ----------------------------------------------------------------------------- containers

    fn mutate_sequence(&mut self, v: &mut Value, place: &mut Vec<Step>, depth: usize) -> bool {
        let shape = shape(v);
        let reshapable = !contains_sharing(v);
        let other = if reshapable { self.other_at(place, v) } else { None };
        let other_items: Option<&[Value]> = other.as_ref().and_then(items_ref).map(Vec::as_slice);
        let Some(items) = items_mut(v) else { return false };
        let before_len = items.len();
        let recurse = !items.is_empty() && (!reshapable || self.coin(0.35));
        if recurse {
            let i = self.rng.usize(..items.len());
            place.push(Step::Idx(i));
            let changed = self.mutate_node(&mut items[i], place, depth + 1);
            place.pop();
            if !changed {
                return false;
            }
        } else if reshapable {
            let near: &[SeqOp] = if shape == Shape::Tuple {
                &[SeqOp::Swap, SeqOp::Reverse, SeqOp::Shuffle, SeqOp::Sorted, SeqOp::Splice]
            } else {
                &[SeqOp::Drop, SeqOp::Dup, SeqOp::Swap, SeqOp::Reverse, SeqOp::Shuffle, SeqOp::Sorted, SeqOp::Splice]
            };
            let far: &[SeqOp] =
                if shape == Shape::Tuple { &[] } else { &[SeqOp::Empty, SeqOp::One, SeqOp::Doubled, SeqOp::Tenfold] };
            let use_far = !far.is_empty() && !self.coin(NEIGHBOURS);
            let pool = if use_far { far } else { near };
            let op = pool[self.rng.usize(..pool.len())];
            // an operation that keeps the length may leave the list as it was (swapping two equal
            // elements): those are the only ones that need a copy to compare with
            let snapshot = matches!(op, SeqOp::Swap | SeqOp::Reverse | SeqOp::Shuffle | SeqOp::Sorted | SeqOp::Splice)
                .then(|| items.clone());
            self.apply(op, items, other_items, shape == Shape::Tuple);
            if shape == Shape::Set {
                let mut seen = std::collections::HashSet::new();
                items.retain(|item| seen.insert(item.to_string()));
            }
            return match snapshot {
                Some(before) => *items != before,
                None => items.len() != before_len,
            };
        } else {
            return false;
        }
        if shape == Shape::Set {
            let mut seen = std::collections::HashSet::new();
            items.retain(|item| seen.insert(item.to_string()));
        }
        // an element was mutated in place: the list is not what it was
        true
    }

    fn apply(&mut self, op: SeqOp, items: &mut Vec<Value>, other: Option<&[Value]>, tuple: bool) {
        let len = items.len();
        match op {
            SeqOp::Empty => items.clear(),
            SeqOp::One if len > 0 => {
                let keep = items[self.rng.usize(..len)].clone();
                *items = vec![keep];
            }
            SeqOp::Drop if len > 0 => {
                items.remove(self.rng.usize(..len));
            }
            SeqOp::Dup if len > 0 && len < MAX_LIST => {
                let at = self.rng.usize(..len);
                let copy = items[at].clone();
                items.insert(at, copy);
            }
            SeqOp::Swap if len > 1 => {
                let (i, j) = (self.rng.usize(..len), self.rng.usize(..len - 1));
                items.swap(i, if j >= i { j + 1 } else { j });
            }
            SeqOp::Reverse => items.reverse(),
            SeqOp::Shuffle => self.rng.shuffle(items),
            SeqOp::Sorted => items.sort_by(value_order),
            SeqOp::Doubled if grown_size(items, 2) <= MAX_INPUT_BYTES => {
                let copy = items.clone();
                items.extend(copy);
                items.truncate(MAX_LIST);
            }
            SeqOp::Tenfold if grown_size(items, 10) <= MAX_INPUT_BYTES => {
                let copy = items.clone();
                for _ in 1..10 {
                    items.extend(copy.iter().cloned());
                }
                items.truncate(MAX_LIST);
            }
            SeqOp::Splice => {
                if let Some(other) = other {
                    if tuple {
                        if other.len() == len {
                            let cut = self.rng.usize(..=len);
                            items.truncate(cut);
                            items.extend(other[cut..].iter().cloned());
                        }
                    } else {
                        let cut = self.rng.usize(..=len);
                        let from = self.rng.usize(..=other.len());
                        items.truncate(cut);
                        items.extend(other[from..].iter().cloned());
                        items.truncate(MAX_LIST);
                    }
                }
            }
            _ => {}
        }
    }

    fn mutate_dict(&mut self, v: &mut Value, place: &mut Vec<Step>, depth: usize) -> bool {
        let reshapable = !contains_sharing(v);
        let roll = self.rng.f64();
        let is_map = wire::tag(v) == Some("map");
        if wire::tag(v).is_none() {
            let Some(map) = v.as_object_mut() else { return false };
            if map.is_empty() {
                return false;
            }
            let keys: Vec<String> = map.keys().cloned().collect();
            let key = keys[self.rng.usize(..keys.len())].clone();
            if roll < 0.85 || !reshapable {
                place.push(Step::Key(key.clone()));
                let changed = map.get_mut(&key).is_some_and(|value| self.mutate_node(value, place, depth + 1));
                place.pop();
                return changed;
            }
            if roll < 0.925 {
                map.remove(&key);
                return true;
            }
            if keys.len() < 2 {
                return false;
            }
            let mut order = keys.clone();
            order.sort();
            let mut shuffled = order.clone();
            self.rng.shuffle(&mut shuffled);
            if shuffled == order {
                shuffled.reverse();
            }
            if shuffled == order {
                return false;
            }
            let pairs: Vec<Value> =
                shuffled.iter().map(|k| Value::Array(vec![Value::String(unescape_key(k)), map[k].clone()])).collect();
            *v = serde_json::json!({"$t": "dict", "v": pairs});
            return true;
        }
        let Some(pairs) = v.get_mut("v").and_then(Value::as_array_mut) else { return false };
        if pairs.is_empty() {
            return false;
        }
        let at = self.rng.usize(..pairs.len());
        if roll < 0.85 || !reshapable {
            let key = pairs[at].get(0).and_then(Value::as_str).map(str::to_string);
            place.push(key.map_or(Step::Idx(at), Step::Key));
            let changed = pairs[at]
                .as_array_mut()
                .and_then(|pair| pair.get_mut(1))
                .is_some_and(|value| self.mutate_node(value, place, depth + 1));
            place.pop();
            return changed;
        }
        if roll < 0.925 {
            pairs.remove(at);
            return true;
        }
        if pairs.len() < 2 {
            return false;
        }
        let before = pairs.clone();
        self.rng.shuffle(pairs);
        if *pairs == before {
            pairs.reverse();
        }
        let changed = *pairs != before;
        // a dict whose keys came out in sorted order is written as a plain object
        if !is_map && changed {
            let keys: Option<Vec<String>> =
                pairs.iter().map(|p| p.get(0).and_then(Value::as_str).map(escape_key)).collect();
            if let Some(keys) = keys
                && keys.is_sorted()
            {
                let map: Map<String, Value> =
                    keys.into_iter().zip(pairs.iter().map(|p| p.get(1).cloned().unwrap_or(Value::Null))).collect();
                *v = Value::Object(map);
            }
        }
        changed
    }

    fn mutate_object(&mut self, v: &mut Value, place: &mut Vec<Step>, depth: usize) -> bool {
        let Some(fields) = v.get_mut("fields").and_then(Value::as_object_mut) else { return false };
        if fields.is_empty() {
            return false;
        }
        let keys: Vec<String> = fields.keys().cloned().collect();
        let key = keys[self.rng.usize(..keys.len())].clone();
        place.push(Step::Key(key.clone()));
        let changed = fields.get_mut(&key).is_some_and(|value| self.mutate_node(value, place, depth + 1));
        place.pop();
        changed
    }
}

fn items_ref(v: &Value) -> Option<&Vec<Value>> {
    match v {
        Value::Array(items) => Some(items),
        _ => match wire::tag(v) {
            Some("tuple" | "set") => v.get("v")?.as_array(),
            _ => None,
        },
    }
}

fn items_mut(v: &mut Value) -> Option<&mut Vec<Value>> {
    match v {
        Value::Array(items) => Some(items),
        Value::Object(map) => map.get_mut("v")?.as_array_mut(),
        _ => None,
    }
}

#[cfg(test)]
mod tests;
