//! Are two answers the same?
//!
//! The referee asks the original and the candidate the same question and reads the two answers
//! with the `[compare]` rules of the project. The same code reads the original against itself (the
//! control, see [`stable`]), so a function that answers two ways by itself is never held against a
//! candidate.
//!
//! Values are wire values (see [`fa_core::wire`]) and are read by what they mean, not by how they
//! are written: `1` and `1.0` are different numbers, a list is not a tuple, a plain JSON object is a
//! dict whose keys are in sorted order, and a value that is shared on one side and copied on the
//! other is a difference.

use crate::b64;
use fa_core::capture::Raised;
use fa_core::config::CompareConfig;
use fa_core::proof::FailureKind;
use fa_core::protocol::HarnessReply;
use fa_core::wire::{self, preview};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::{BTreeSet, HashMap};

/// Longest text a difference carries for one side.
const SHOW: usize = 240;
/// Most items matched against each other when an order does not matter and a tolerance is set.
const MATCH_LIMIT: usize = 2000;
/// Deepest nesting that is followed. Wire values come from JSON, which stops far earlier.
const MAX_DEPTH: usize = 400;

static NULL: Value = Value::Null;

// ------------------------------------------------------------------------------------ answers

/// Why a call has no answer to compare.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum CallFailure {
    /// No reply came in time; the process was stopped.
    Timeout,
    /// The harness process died or spoke nonsense. The text is the end of what it wrote to stderr.
    Crash(String),
    /// The harness answered `ok: false`: it could not serve the call. The text is its reason.
    Error(String),
}

impl CallFailure {
    fn describe(&self) -> String {
        match self {
            CallFailure::Timeout => "it did not answer in time".into(),
            CallFailure::Crash(text) if text.trim().is_empty() => "the process died".into(),
            CallFailure::Crash(text) => format!("the process died: {}", text.trim()),
            CallFailure::Error(text) => format!("the harness refused the call: {}", text.trim()),
        }
    }

    /// The kind of failure the referee reports it as.
    fn kind(&self) -> FailureKind {
        match self {
            CallFailure::Timeout => FailureKind::Timeout,
            CallFailure::Crash(_) | CallFailure::Error(_) => FailureKind::Crash,
        }
    }

    fn same_way(&self, other: &CallFailure) -> bool {
        std::mem::discriminant(self) == std::mem::discriminant(other)
    }
}

/// What one side said about one call: the value or the exception, what the call did to its
/// arguments, and whether it stayed inside the recorded outside world. Stored with the evidence of a
/// task, so it is serializable.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Answer {
    /// The returned value. Absent when the call raised. A returned `null` and an absent result are
    /// the same thing (a harness writing `"result": null` reads back as absent).
    pub result: Option<Value>,
    /// The exception the call ended with.
    pub raised: Option<Raised>,
    /// The arguments after the call, only when the call changed one in place.
    pub args_after: Option<Vec<Value>>,
    /// The encoded keyword arguments after a mutation.
    pub kwargs_after: Option<Value>,
    /// The receiver after the call, only when the call changed it.
    pub this_after: Option<Value>,
    /// What the answer shows its caller beyond its data (see `HarnessReply::traits`).
    pub traits: Vec<String>,
    /// Places in the result that hold a container an earlier call already returned. It depends on
    /// the calls made before, so [`compare`] leaves it to a referee that made the same ones.
    pub reused: Vec<String>,
    /// False when the call reached outside for something it had no recorded answer for.
    pub effects_ok: bool,
    /// What was refused, one line each.
    pub refused: Vec<String>,
    /// Positions of recorded outside answers nobody asked for.
    pub effects_unused: Vec<u32>,
    /// Set when there is no answer at all.
    pub failure: Option<CallFailure>,
    /// How long the call took, in seconds.
    pub dur_s: Option<f64>,
}

impl Default for Answer {
    fn default() -> Self {
        Answer {
            result: None,
            raised: None,
            args_after: None,
            kwargs_after: None,
            this_after: None,
            traits: Vec::new(),
            reused: Vec::new(),
            effects_ok: true,
            refused: Vec::new(),
            effects_unused: Vec::new(),
            failure: None,
            dur_s: None,
        }
    }
}

impl Answer {
    /// The answer a harness reply stands for. A reply with `ok: false` is a [`CallFailure::Error`].
    pub fn from_reply(reply: &HarnessReply) -> Answer {
        if !reply.ok {
            let why = reply.error.clone().unwrap_or_else(|| "the harness could not serve the call".into());
            return Answer { failure: Some(CallFailure::Error(why)), ..Answer::default() };
        }
        Answer {
            result: reply.result.clone(),
            raised: reply.raised.clone(),
            args_after: reply.args_after.clone(),
            kwargs_after: reply.kwargs_after.clone(),
            this_after: reply.this_after.clone(),
            traits: reply.traits.clone(),
            reused: reply.reused.clone(),
            effects_ok: reply.effects_ok.unwrap_or(true),
            refused: reply.refused.clone(),
            effects_unused: reply.effects_unused.clone(),
            failure: None,
            dur_s: reply.dur_s,
        }
    }

    /// The answer of a call that did not finish in time.
    pub fn timeout() -> Answer {
        Answer { failure: Some(CallFailure::Timeout), ..Answer::default() }
    }

    /// The answer of a call whose process died. `text` is what the process last wrote to stderr.
    pub fn crash(text: impl Into<String>) -> Answer {
        Answer { failure: Some(CallFailure::Crash(text.into())), ..Answer::default() }
    }

    fn summary(&self) -> String {
        if let Some(failure) = &self.failure {
            return failure.describe();
        }
        if let Some(raised) = &self.raised {
            return describe_raised(raised);
        }
        format!("returned {}", show(self.result.as_ref().unwrap_or(&NULL)))
    }
}

fn describe_raised(raised: &Raised) -> String {
    if raised.message.is_empty() {
        format!("raised {}", raised.type_name)
    } else {
        cut(&format!("raised {}: {}", raised.type_name, raised.message))
    }
}

// -------------------------------------------------------------------------------------- rules

/// What "the same" means for one target function.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Rules {
    /// Relative tolerance for floats; 0 means exact.
    pub float_tolerance: f64,
    /// Lists compare as bags, and the key order of dicts stops mattering.
    pub unordered: bool,
    /// Paths into the value that are left out (`$.created_at`, `$[*].id`).
    pub ignore: Vec<String>,
    /// Exceptions must carry the same message and fields, not just the same type.
    pub exception_message: bool,
    /// A set keeps the order its items were added in, and iterating shows it (JavaScript).
    pub ordered_sets: bool,
    /// Node uses tagged integers for BigInt, a distinct type even for small values.
    pub distinct_bigint: bool,
}

impl Rules {
    /// The rules for the function `target_id` (`shop/orders.py::Cart.total`). Every rule of the
    /// project whose glob matches the whole id applies, in order: `unordered` and
    /// `exception_message` are OR-ed, `ignore` lists are joined, and the last `float_tolerance`
    /// given wins. `compare.float_tolerance` is where it starts.
    pub fn for_target(config: &CompareConfig, target_id: &str) -> Rules {
        let mut rules = Rules { float_tolerance: sane_tolerance(config.float_tolerance), ..Rules::default() };
        for rule in &config.rules {
            if !fa_sys::fs::glob_match(&rule.target, target_id) {
                continue;
            }
            rules.unordered |= rule.unordered;
            rules.exception_message |= rule.exception_message;
            rules.ignore.extend(rule.ignore.iter().cloned());
            if let Some(tolerance) = rule.float_tolerance {
                rules.float_tolerance = sane_tolerance(tolerance);
            }
        }
        rules
    }

    /// Whether every ignore pattern is a path this module can read (`$.a.b`, `$[*].id`, `.a`,
    /// `[0]`, ...). A pattern it cannot read would be dropped and the comparison would stay strict
    /// without a word, so call this when the rules are built and show the fault to the person who
    /// wrote `fast.toml`: a `bad-config` fault that names the pattern.
    pub fn check_ignore(&self) -> Result<(), fa_core::Fault> {
        match self.ignore.iter().find(|p| parse_pattern(p).is_none()) {
            None => Ok(()),
            Some(bad) => Err(fa_core::Fault::usage(
                "bad-config",
                format!("the ignore path `{bad}` in the compare rules is not a path I can read"),
            )
            .hint("write it like $.created_at, $.items[*].id or $[0].meta.* in the [compare] rules of fast.toml")),
        }
    }

    /// One plain line for the proof: `exactly`, or for example
    /// `floats within 1e-9, lists in any order, ignoring $.created_at`.
    pub fn describe(&self) -> String {
        let mut parts = Vec::new();
        if self.float_tolerance > 0.0 {
            let t = self.float_tolerance;
            parts.push(if t >= 1e-3 { format!("floats within {t}") } else { format!("floats within {t:e}") });
        }
        if self.unordered {
            parts.push("lists in any order".to_string());
        }
        if self.exception_message {
            parts.push("exception messages must match".to_string());
        }
        if !self.ignore.is_empty() {
            parts.push(format!("ignoring {}", self.ignore.join(", ")));
        }
        if parts.is_empty() { "exactly".to_string() } else { parts.join(", ") }
    }
}

/// A tolerance that can be used: finite and not negative, else exact.
fn sane_tolerance(t: f64) -> f64 {
    if t.is_finite() && t > 0.0 { t } else { 0.0 }
}

// ------------------------------------------------------------------------------------- paths

/// One step into a value.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Seg {
    Key(String),
    Index(usize),
    /// A key that is not a string (a tuple, a number), written as it prints.
    Raw(String),
}

type Path = Vec<Seg>;

/// One step of an ignore pattern.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Pat {
    Key(String),
    AnyKey,
    Index(usize),
    AnyIndex,
}

/// Reads `$.a.b[2][*].*` and friends. `None` when it is not a path.
fn parse_pattern(text: &str) -> Option<Vec<Pat>> {
    let text = text.trim();
    let owned;
    let text = if text.starts_with('$') {
        text
    } else if text.starts_with(['[', '.']) {
        owned = format!("${text}");
        &owned
    } else {
        owned = format!("$.{text}");
        &owned
    };
    let chars: Vec<char> = text.chars().skip(1).collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        match chars[i] {
            '.' => {
                let start = i + 1;
                let mut end = start;
                while end < chars.len() && chars[end] != '.' && chars[end] != '[' {
                    end += 1;
                }
                let name: String = chars[start..end].iter().collect();
                if name.is_empty() {
                    return None;
                }
                out.push(if name == "*" { Pat::AnyKey } else { Pat::Key(name) });
                i = end;
            }
            '[' => {
                let close = chars[i..].iter().position(|c| *c == ']')? + i;
                let inner: String = chars[i + 1..close].iter().collect();
                let inner = inner.trim();
                if inner == "*" {
                    out.push(Pat::AnyIndex);
                } else if let Ok(n) = inner.parse::<usize>() {
                    out.push(Pat::Index(n));
                } else if inner.len() >= 2
                    && (inner.starts_with('"') && inner.ends_with('"')
                        || inner.starts_with('\'') && inner.ends_with('\''))
                {
                    out.push(Pat::Key(inner[1..inner.len() - 1].to_string()));
                } else {
                    return None;
                }
                i = close + 1;
            }
            _ => return None,
        }
    }
    Some(out)
}

fn parse_patterns(texts: &[String]) -> Vec<Vec<Pat>> {
    texts.iter().filter_map(|t| parse_pattern(t)).collect()
}

fn pattern_matches(pattern: &[Pat], path: &[Seg]) -> bool {
    pattern.len() == path.len()
        && pattern.iter().zip(path).all(|(p, s)| match (p, s) {
            (Pat::Key(k), Seg::Key(s)) => k == s,
            (Pat::AnyKey, Seg::Key(_) | Seg::Raw(_)) => true,
            (Pat::Index(n), Seg::Index(i)) => n == i,
            (Pat::AnyIndex, Seg::Index(_)) => true,
            _ => false,
        })
}

fn is_ignored(ignore: &[Vec<Pat>], path: &[Seg]) -> bool {
    ignore.iter().any(|p| pattern_matches(p, path))
}

fn child_ignored(ignore: &[Vec<Pat>], path: &mut Path, seg: Seg) -> bool {
    if ignore.is_empty() {
        return false;
    }
    path.push(seg);
    let hit = is_ignored(ignore, path);
    path.pop();
    hit
}

fn render_path(path: &[Seg]) -> String {
    let mut out = String::from("$");
    for seg in path {
        match seg {
            Seg::Key(k) if !k.is_empty() && k.chars().all(|c| c.is_alphanumeric() || c == '_') => {
                out.push('.');
                out.push_str(k);
            }
            Seg::Key(k) => {
                out.push('[');
                out.push_str(&serde_json::to_string(k).unwrap_or_default());
                out.push(']');
            }
            Seg::Index(i) => out.push_str(&format!("[{i}]")),
            Seg::Raw(text) => out.push_str(&format!("[{text}]")),
        }
    }
    out
}

// ------------------------------------------------------------------------------------- texts

fn show(v: &Value) -> String {
    preview(v, SHOW)
}

fn cut(text: &str) -> String {
    if text.chars().count() <= SHOW {
        text.to_string()
    } else {
        let head: String = text.chars().take(SHOW - 1).collect();
        format!("{head}…")
    }
}

/// `show(v)` followed by a note, still at most [`SHOW`] characters.
fn noted(v: &Value, note: &str) -> String {
    let room = SHOW.saturating_sub(note.chars().count() + 1).max(20);
    cut(&format!("{} {}", preview(v, room), note))
}

// --------------------------------------------------------------------------------- differences

/// The first place where two values differ.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValueDiff {
    /// Where, like `$.items[3].price`.
    pub path: String,
    /// What the original has there (at most 240 characters).
    pub expected: String,
    /// What the candidate has there (at most 240 characters).
    pub got: String,
}

/// The first difference between `expected` and `got` under `rules`, or `None` when they are the
/// same. The rules of the module doc apply: numbers by kind, order and key order, sets as bags,
/// sharing, and the `ignore` paths on both sides.
pub fn first_difference(expected: &Value, got: &Value, rules: &Rules) -> Option<ValueDiff> {
    let ignore = parse_patterns(&rules.ignore);
    Walker::new(rules, &ignore).root(expected, got)
}

/// Whether `a` and `b` are the same under `rules`.
pub fn same(a: &Value, b: &Value, rules: &Rules) -> bool {
    first_difference(a, b, rules).is_none()
}

// ------------------------------------------------------------------------------------- kinds

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Null,
    Bool,
    Num,
    Str,
    List,
    Tuple,
    Set,
    Dict,
    Map,
    Object,
    Ndarray,
    Bytes,
    Text,
    Undefined,
    Opaque,
    Other,
}

fn kind(v: &Value) -> Kind {
    match v {
        Value::Null => Kind::Null,
        Value::Bool(_) => Kind::Bool,
        Value::Number(_) => Kind::Num,
        Value::String(_) => Kind::Str,
        Value::Array(_) => Kind::List,
        Value::Object(_) => match wire::tag(v) {
            None => Kind::Dict,
            Some("int" | "float") => {
                if num_of(v).is_some() {
                    Kind::Num
                } else {
                    Kind::Other
                }
            }
            Some("bytes") => Kind::Bytes,
            Some("tuple") => Kind::Tuple,
            Some("set") => Kind::Set,
            Some("map") => Kind::Map,
            Some("dict") => Kind::Dict,
            Some("object") => Kind::Object,
            Some("ndarray") => Kind::Ndarray,
            Some("undefined") => Kind::Undefined,
            Some("opaque") => Kind::Opaque,
            Some("date" | "datetime" | "time" | "timedelta" | "decimal") => Kind::Text,
            Some(_) => Kind::Other,
        },
    }
}

/// A number as the wire writes it.
#[derive(Debug, Clone, PartialEq)]
enum Num {
    /// An integer, as normalised decimal text (any size).
    Int(String),
    Float(f64),
}

fn num_of(v: &Value) -> Option<Num> {
    match v {
        Value::Number(n) => {
            if n.is_f64() {
                n.as_f64().map(Num::Float)
            } else {
                Some(Num::Int(n.to_string()))
            }
        }
        Value::Object(map) => match wire::tag(v) {
            Some("int") => map.get("v")?.as_str().map(|s| Num::Int(normalise_int(s))),
            Some("float") => match map.get("v")?.as_str()? {
                "NaN" => Some(Num::Float(f64::NAN)),
                "Infinity" => Some(Num::Float(f64::INFINITY)),
                "-Infinity" => Some(Num::Float(f64::NEG_INFINITY)),
                "-0.0" => Some(Num::Float(-0.0)),
                other => other.trim().parse::<f64>().ok().map(Num::Float),
            },
            _ => None,
        },
        _ => None,
    }
}

/// Decimal integer text without a plus sign or leading zeros; `-0` is `0`.
fn normalise_int(text: &str) -> String {
    let t = text.trim();
    let (negative, digits) = match t.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, t.strip_prefix('+').unwrap_or(t)),
    };
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return t.to_string();
    }
    let trimmed = digits.trim_start_matches('0');
    if trimmed.is_empty() {
        "0".to_string()
    } else if negative {
        format!("-{trimmed}")
    } else {
        trimmed.to_string()
    }
}

/// Whether two floats are the same: exactly (NaN equals NaN, 0.0 and -0.0 differ), or, with a
/// tolerance, within `tolerance` of the larger one.
fn float_same(a: f64, b: f64, tolerance: f64) -> bool {
    if a.is_nan() || b.is_nan() {
        return a.is_nan() && b.is_nan();
    }
    if tolerance > 0.0 {
        a == b || (a.is_finite() && b.is_finite() && (a - b).abs() <= tolerance * a.abs().max(b.abs()))
    } else {
        a.to_bits() == b.to_bits()
    }
}

fn int_as_float(text: &str) -> Option<f64> {
    // Rust can parse a perfectly finite (very large) integer as infinity.
    text.parse::<f64>().ok().filter(|n| n.is_finite())
}

fn text_of<'v>(v: &'v Value, key: &str) -> &'v str {
    v.get(key).and_then(Value::as_str).unwrap_or("")
}

fn items_of(v: &Value) -> Option<&Vec<Value>> {
    match v {
        Value::Array(items) => Some(items),
        _ => v.get("v")?.as_array(),
    }
}

/// The element type of an array's `dtype` when it is one this module can read: a letter (`f` float,
/// `i` signed, `u` unsigned) and the size in bytes. Little-endian only.
fn parse_dtype(dtype: &str) -> Option<(char, usize)> {
    let name = dtype.strip_prefix(['<', '=', '|']).unwrap_or(dtype);
    Some(match name {
        "float32" | "f4" => ('f', 4),
        "float64" | "f8" | "double" => ('f', 8),
        "int8" | "i1" => ('i', 1),
        "int16" | "i2" => ('i', 2),
        "int32" | "i4" => ('i', 4),
        "int64" | "i8" => ('i', 8),
        "uint8" | "u1" | "bool" | "b1" | "?" => ('u', 1),
        "uint16" | "u2" => ('u', 2),
        "uint32" | "u4" => ('u', 4),
        "uint64" | "u8" => ('u', 8),
        _ => return None,
    })
}

fn element_bytes(bytes: &[u8], index: usize, size: usize) -> Option<&[u8]> {
    bytes.get(index * size..(index + 1) * size)
}

fn read_float(bytes: &[u8], index: usize, size: usize) -> Option<f64> {
    let b = element_bytes(bytes, index, size)?;
    match size {
        4 => Some(f64::from(f32::from_le_bytes(b.try_into().ok()?))),
        8 => Some(f64::from_le_bytes(b.try_into().ok()?)),
        _ => None,
    }
}

/// One element of an array as text, for a message.
fn element_text(bytes: &[u8], index: usize, class: char, size: usize) -> String {
    let Some(b) = element_bytes(bytes, index, size) else {
        return "(nothing)".to_string();
    };
    match class {
        'f' => read_float(bytes, index, size).map_or_else(|| "?".to_string(), |f| f.to_string()),
        'i' => {
            let mut buf = [if b[size - 1] & 0x80 != 0 { 0xff } else { 0 }; 8];
            buf[..size].copy_from_slice(b);
            i64::from_le_bytes(buf).to_string()
        }
        _ => {
            let mut buf = [0u8; 8];
            buf[..size].copy_from_slice(b);
            u64::from_le_bytes(buf).to_string()
        }
    }
}

fn unravel(shape: &Value, mut flat: usize) -> Vec<usize> {
    let dims: Vec<usize> = shape
        .as_array()
        .map(|a| a.iter().filter_map(|d| d.as_u64().and_then(|d| usize::try_from(d).ok())).collect())
        .unwrap_or_default();
    if dims.is_empty() || dims.contains(&0) {
        return vec![flat];
    }
    let mut out = vec![0; dims.len()];
    for (slot, dim) in out.iter_mut().zip(&dims).rev() {
        *slot = flat % dim;
        flat /= dim;
    }
    out
}

// -------------------------------------------------------------------------------- sharing

enum Sharing<'a> {
    Plain,
    Shared(u64, &'a Value),
    Ref(u64),
}

fn sharing(v: &Value) -> Sharing<'_> {
    let id = v.get("id").and_then(Value::as_u64);
    match (wire::tag(v), id) {
        (Some("shared"), Some(id)) => Sharing::Shared(id, v.get("v").unwrap_or(&NULL)),
        (Some("ref"), Some(id)) => Sharing::Ref(id),
        _ => Sharing::Plain,
    }
}

// ----------------------------------------------------------------------------- dict entries

/// The key of a dict entry: a string, or (for a map) any other value.
#[derive(Debug, Clone, Copy)]
enum KeyRef<'a> {
    Str(&'a str),
    Val(&'a Value),
}

impl KeyRef<'_> {
    fn seg(self) -> Seg {
        match self {
            KeyRef::Str(s) => Seg::Key(s.to_string()),
            KeyRef::Val(v) => Seg::Raw(preview(v, 40)),
        }
    }

    fn text(self) -> String {
        match self {
            KeyRef::Str(s) => serde_json::to_string(s).unwrap_or_default(),
            KeyRef::Val(v) => show(v),
        }
    }
}

/// The entries of a dict (plain or tagged) or a map, in the order the value has them (a plain
/// object: sorted by key), without the entries an ignore path matches. `None` when the value is
/// not written the way the wire table says.
fn entries<'v>(v: &'v Value, ignore: &[Vec<Pat>], path: &mut Path) -> Option<Vec<(KeyRef<'v>, &'v Value)>> {
    let mut out = Vec::new();
    let map = v.as_object()?;
    if wire::tag(v).is_none() {
        let mut keys: Vec<&String> = map.keys().collect();
        keys.sort();
        for key in keys {
            if !child_ignored(ignore, path, Seg::Key(key.clone())) {
                out.push((KeyRef::Str(key), &map[key]));
            }
        }
    } else {
        for pair in map.get("v")?.as_array()? {
            let [key, value] = pair.as_array()?.as_slice() else { return None };
            let key = match key {
                Value::String(s) => KeyRef::Str(s),
                other => KeyRef::Val(other),
            };
            if !child_ignored(ignore, path, key.seg()) {
                out.push((key, value));
            }
        }
    }
    Some(out)
}

// ---------------------------------------------------------------------------------- canonical

/// Sort keys and matching hints for order-free comparisons. They omit sharing and
/// cannot prove equality on their own.
struct Canon<'a> {
    unordered: bool,
    ignore: &'a [Vec<Pat>],
    /// Write every number (and the bytes of an array) as a placeholder: two values that could be
    /// the same under a float tolerance have the same text.
    skeleton: bool,
    ordered_sets: bool,
    distinct_bigint: bool,
}

impl Canon<'_> {
    fn of(&self, v: &Value) -> String {
        let mut out = String::new();
        self.write(v, &mut Vec::new(), &mut out, 0);
        out
    }

    /// The canonical text of one item of a bag: its key (if it has one) and its value.
    fn item(&self, item: &Item<'_>, path: &mut Path) -> String {
        let mut text = item.key.map(|k| self.key(k)).unwrap_or_default();
        text.push('=');
        path.push(item.key.map_or(Seg::Index(item.idx), KeyRef::seg));
        self.write(item.val, path, &mut text, 0);
        path.pop();
        text
    }

    fn key(&self, key: KeyRef<'_>) -> String {
        match key {
            KeyRef::Str(s) => serde_json::to_string(s).unwrap_or_default(),
            KeyRef::Val(v) => Canon { unordered: false, ignore: &[], skeleton: false, ..*self }.of(v),
        }
    }

    fn write(&self, v: &Value, path: &mut Path, out: &mut String, depth: usize) {
        if depth > MAX_DEPTH {
            out.push('~');
            return;
        }
        match sharing(v) {
            Sharing::Shared(_, inner) => return self.write(inner, path, out, depth + 1),
            Sharing::Ref(_) => {
                out.push('R');
                return;
            }
            Sharing::Plain => {}
        }
        match kind(v) {
            Kind::Null => out.push('n'),
            Kind::Bool => out.push(if v.as_bool() == Some(true) { 't' } else { 'f' }),
            Kind::Str => {
                out.push('s');
                out.push_str(&serde_json::to_string(v).unwrap_or_default());
            }
            Kind::Num if self.distinct_bigint && wire::tag(v) == Some("int") => {
                out.push('b');
                out.push_str(&normalise_int(text_of(v, "v")));
            }
            Kind::Num if self.skeleton => out.push('N'),
            Kind::Num => match num_of(v) {
                Some(Num::Int(text)) => {
                    out.push('i');
                    out.push_str(&text);
                }
                Some(Num::Float(f)) if f.is_nan() => out.push_str("fNaN"),
                Some(Num::Float(f)) => out.push_str(&format!("f{:016x}", f.to_bits())),
                None => out.push('?'),
            },
            Kind::List | Kind::Tuple | Kind::Set => {
                let k = kind(v);
                out.push(match k {
                    Kind::List => 'L',
                    Kind::Tuple => 'T',
                    _ => 'S',
                });
                if k == Kind::Set && v.get("frozen").and_then(Value::as_bool) == Some(true) {
                    out.push('!');
                }
                let mut parts = Vec::new();
                for (i, item) in items_of(v).map_or(&[][..], Vec::as_slice).iter().enumerate() {
                    if child_ignored(self.ignore, path, Seg::Index(i)) {
                        continue;
                    }
                    path.push(Seg::Index(i));
                    let mut s = String::new();
                    self.write(item, path, &mut s, depth + 1);
                    path.pop();
                    parts.push(s);
                }
                if self.unordered || (k == Kind::Set && !self.ordered_sets) {
                    parts.sort();
                }
                out.push('[');
                out.push_str(&parts.join(","));
                out.push(']');
            }
            Kind::Dict | Kind::Map => {
                out.push(if kind(v) == Kind::Dict { 'D' } else { 'M' });
                let mut parts = Vec::new();
                if let Some(found) = entries(v, self.ignore, path) {
                    for (key, value) in found {
                        path.push(key.seg());
                        let mut s = self.key(key);
                        s.push(':');
                        self.write(value, path, &mut s, depth + 1);
                        path.pop();
                        parts.push(s);
                    }
                } else {
                    out.push_str(&v.to_string());
                }
                if self.unordered {
                    parts.sort();
                }
                out.push('{');
                out.push_str(&parts.join(","));
                out.push('}');
            }
            Kind::Object | Kind::Other => {
                out.push('O');
                out.push_str(&serde_json::to_string(text_of(v, "class")).unwrap_or_default());
                out.push_str(wire::tag(v).unwrap_or(""));
                let empty = Map::new();
                let fields = if kind(v) == Kind::Object {
                    v.get("fields").and_then(Value::as_object).unwrap_or(&empty)
                } else {
                    v.as_object().unwrap_or(&empty)
                };
                let names: BTreeSet<&String> = fields.keys().filter(|k| k.as_str() != wire::TAG).collect();
                out.push('(');
                for name in names {
                    if child_ignored(self.ignore, path, Seg::Key(name.clone())) {
                        continue;
                    }
                    out.push_str(&serde_json::to_string(name).unwrap_or_default());
                    out.push(':');
                    path.push(Seg::Key(name.clone()));
                    self.write(&fields[name], path, out, depth + 1);
                    path.pop();
                    out.push(',');
                }
                out.push(')');
            }
            Kind::Ndarray => {
                out.push('A');
                out.push_str(text_of(v, "dtype"));
                out.push_str(&v.get("shape").map(Value::to_string).unwrap_or_default());
                out.push_str(if v.get("scalar").and_then(Value::as_bool) == Some(true) { "s" } else { "a" });
                if !self.skeleton {
                    out.push_str(&digest_of(text_of(v, "b64")));
                }
            }
            Kind::Bytes => {
                out.push('B');
                out.push_str(text_of(v, "class"));
                out.push(':');
                out.push_str(&digest_of(text_of(v, "b64")));
            }
            Kind::Text => {
                out.push('X');
                out.push_str(wire::tag(v).unwrap_or(""));
                out.push(':');
                out.push_str(text_of(v, "v"));
            }
            Kind::Undefined => out.push('u'),
            Kind::Opaque => {
                out.push('?');
                out.push_str(text_of(v, "class"));
            }
        }
    }
}

/// Sixteen hex characters standing for the bytes a base64 text holds.
fn digest_of(b64_text: &str) -> String {
    match b64::decode(b64_text) {
        Some(bytes) => blake3::hash(&bytes).to_hex().as_str()[..16].to_string(),
        None => format!("raw:{b64_text}"),
    }
}

// ----------------------------------------------------------------------------------- walker

/// One element of an order-free comparison: a list item, or an entry of a dict or map.
#[derive(Debug, Clone, Copy)]
struct Item<'a> {
    idx: usize,
    key: Option<KeyRef<'a>>,
    val: &'a Value,
}

#[derive(Default)]
struct Links {
    ab: HashMap<u64, u64>,
    ba: HashMap<u64, u64>,
    at_a: HashMap<u64, String>,
    at_b: HashMap<u64, String>,
}

struct Walker<'r> {
    rules: &'r Rules,
    ignore: &'r [Vec<Pat>],
    tol: f64,
    links: Links,
    /// Only whether values differ matters, not how: no text is made for a difference.
    quiet: bool,
}

impl<'r> Walker<'r> {
    fn new(rules: &'r Rules, ignore: &'r [Vec<Pat>]) -> Self {
        Walker { rules, ignore, tol: sane_tolerance(rules.float_tolerance), links: Links::default(), quiet: false }
    }

    fn canon(&self) -> Canon<'r> {
        Canon {
            unordered: self.rules.unordered,
            ignore: self.ignore,
            skeleton: false,
            ordered_sets: self.rules.ordered_sets,
            distinct_bigint: self.rules.distinct_bigint,
        }
    }

    fn diff(&self, path: &[Seg], expected: String, got: String) -> ValueDiff {
        if self.quiet {
            return ValueDiff { path: String::new(), expected: String::new(), got: String::new() };
        }
        ValueDiff { path: render_path(path), expected: cut(&expected), got: cut(&got) }
    }

    fn diff_at(&self, path: &mut Path, seg: Seg, expected: String, got: String) -> ValueDiff {
        path.push(seg);
        let d = self.diff(path, expected, got);
        path.pop();
        d
    }

    fn different(&self, path: &[Seg], a: &Value, b: &Value) -> ValueDiff {
        if self.quiet {
            return self.diff(path, String::new(), String::new());
        }
        self.diff(path, show(a), show(b))
    }

    /// Compares two whole values (the path `$`), unless the rules ignore the whole value.
    fn root(&mut self, a: &Value, b: &Value) -> Option<ValueDiff> {
        if is_ignored(self.ignore, &[]) {
            return None;
        }
        self.cmp(a, b, &mut Vec::new(), 0)
    }

    fn cmp(&mut self, a: &Value, b: &Value, path: &mut Path, depth: usize) -> Option<ValueDiff> {
        if depth > MAX_DEPTH {
            return Some(self.diff(path, "a value nested too deeply to compare".into(), show(b)));
        }
        match (sharing(a), sharing(b)) {
            (Sharing::Plain, Sharing::Plain) => {}
            (Sharing::Shared(i, inner_a), Sharing::Shared(j, inner_b)) => {
                self.links.at_a.insert(i, render_path(path));
                self.links.at_b.insert(j, render_path(path));
                if let Some(d) = self.link(i, j, path) {
                    return Some(d);
                }
                return self.cmp(inner_a, inner_b, path, depth + 1);
            }
            (Sharing::Ref(i), Sharing::Ref(j)) => return self.refs(i, j, path),
            (sa, sb) => {
                let side = |s: &Sharing<'_>, v: &Value| match s {
                    Sharing::Plain => noted(v, "(a separate copy)"),
                    Sharing::Shared(_, inner) => noted(inner, "(the same object is used in more than one place)"),
                    Sharing::Ref(_) => "the same object as another place in the value".to_string(),
                };
                return Some(self.diff(path, side(&sa, a), side(&sb, b)));
            }
        }
        let (ka, kb) = (kind(a), kind(b));
        if ka == Kind::Opaque || kb == Kind::Opaque {
            let side = |k: Kind, v: &Value| {
                if k == Kind::Opaque { noted(v, "(not data: cannot be compared)") } else { show(v) }
            };
            return Some(self.diff(path, side(ka, a), side(kb, b)));
        }
        if ka != kb {
            return Some(self.different(path, a, b));
        }
        match ka {
            Kind::Null | Kind::Undefined | Kind::Opaque => None,
            Kind::Bool => (a != b).then(|| self.different(path, a, b)),
            Kind::Str => (a != b).then(|| self.different(path, a, b)),
            Kind::Num => self.numbers(a, b, path),
            Kind::List => self.sequence(a, b, self.rules.unordered, path, depth),
            Kind::Tuple => self.sequence(a, b, self.rules.unordered, path, depth),
            Kind::Set => {
                let frozen = |v: &Value| v.get("frozen").and_then(Value::as_bool) == Some(true);
                if frozen(a) != frozen(b) {
                    return Some(self.different(path, a, b));
                }
                self.sequence(a, b, self.rules.unordered || !self.rules.ordered_sets, path, depth)
            }
            Kind::Dict | Kind::Map => self.dict(a, b, path, depth),
            Kind::Object => self.object(a, b, path, depth),
            Kind::Ndarray => self.ndarray(a, b, path),
            Kind::Bytes => self.bytes(a, b, path),
            Kind::Text => {
                (wire::tag(a) != wire::tag(b) || text_of(a, "v") != text_of(b, "v")).then(|| self.different(path, a, b))
            }
            Kind::Other => {
                if wire::tag(a) != wire::tag(b) {
                    return Some(self.different(path, a, b));
                }
                let (Some(ma), Some(mb)) = (a.as_object(), b.as_object()) else {
                    return Some(self.different(path, a, b));
                };
                self.fields(ma, mb, path, depth)
            }
        }
    }

    /// Two references: they must point at corresponding shared values. A reference to a value that
    /// was never written out (it lies in an ignored part, or the data is damaged) can only be the
    /// same as a reference to the same id. Kept out of `cmp` so that deep values cost less stack.
    #[inline(never)]
    fn refs(&mut self, i: u64, j: u64, path: &Path) -> Option<ValueDiff> {
        if (!self.links.at_a.contains_key(&i) || !self.links.at_b.contains_key(&j)) && i != j {
            return Some(self.diff(
                path,
                "a reference to a value that is not in the data".to_string(),
                "a reference to another value that is not in the data".to_string(),
            ));
        }
        self.link(i, j, path)
    }

    /// Records that the shared value `i` of the original is the shared value `j` of the candidate,
    /// or says they cannot be, because one of them is already paired with another.
    fn link(&mut self, i: u64, j: u64, path: &Path) -> Option<ValueDiff> {
        let links = &mut self.links;
        let clash = links.ab.get(&i).is_some_and(|x| *x != j) || links.ba.get(&j).is_some_and(|y| *y != i);
        if clash {
            let place = |map: &HashMap<u64, String>, id: u64| {
                map.get(&id).map_or_else(|| "another place".to_string(), |p| format!("the value at {p}"))
            };
            return Some(self.diff(
                path,
                format!("the same object as {}", place(&self.links.at_a, i)),
                format!("the same object as {}, which is a different one", place(&self.links.at_b, j)),
            ));
        }
        links.ab.insert(i, j);
        links.ba.insert(j, i);
        None
    }

    fn numbers(&self, a: &Value, b: &Value, path: &[Seg]) -> Option<ValueDiff> {
        if self.rules.distinct_bigint {
            let bigint = |v| wire::tag(v) == Some("int");
            if bigint(a) != bigint(b) {
                let display = |v| if bigint(v) { noted(v, "(BigInt)") } else { noted(v, "(Number)") };
                return Some(self.diff(path, display(a), display(b)));
            }
        }
        let (Some(x), Some(y)) = (num_of(a), num_of(b)) else { return (a != b).then(|| self.different(path, a, b)) };
        let equal = match (&x, &y) {
            (Num::Int(p), Num::Int(q)) => p == q,
            (Num::Float(p), Num::Float(q)) => float_same(*p, *q, self.tol),
            (Num::Int(s), Num::Float(f)) | (Num::Float(f), Num::Int(s)) => {
                self.tol > 0.0 && int_as_float(s).is_some_and(|i| float_same(i, *f, self.tol))
            }
        };
        (!equal).then(|| self.different(path, a, b))
    }

    fn sequence(&mut self, a: &Value, b: &Value, unordered: bool, path: &mut Path, depth: usize) -> Option<ValueDiff> {
        let (Some(la), Some(lb)) = (items_of(a), items_of(b)) else {
            return (a != b).then(|| self.different(path, a, b));
        };
        let (xs, ys) = (pick_items(la, self.ignore, path), pick_items(lb, self.ignore, path));
        if unordered { self.unordered(&xs, &ys, path, depth) } else { self.in_order(&xs, &ys, a, b, path, depth) }
    }

    fn cmp_items(&mut self, x: Item<'_>, y: Item<'_>, path: &mut Path, depth: usize) -> Option<ValueDiff> {
        match (x.key, y.key) {
            (Some(kx), Some(ky)) => {
                if !self.keys_equal(kx, ky, path, depth) {
                    return Some(self.diff(path, format!("the key {}", kx.text()), format!("the key {}", ky.text())));
                }
                path.push(kx.seg());
            }
            _ => path.push(Seg::Index(x.idx)),
        }
        let found = self.cmp(x.val, y.val, path, depth + 1);
        path.pop();
        found
    }

    fn keys_equal(&mut self, a: KeyRef<'_>, b: KeyRef<'_>, path: &mut Path, depth: usize) -> bool {
        match (a, b) {
            (KeyRef::Str(p), KeyRef::Str(q)) => p == q,
            (KeyRef::Val(p), KeyRef::Val(q)) => {
                // Keys compare exactly, even under value tolerances. An object used as
                // a key can also occur in another key, a value or a different argument.
                let strict = Rules {
                    ordered_sets: self.rules.ordered_sets,
                    distinct_bigint: self.rules.distinct_bigint,
                    ..Rules::default()
                };
                let mut key = Walker::new(&strict, &[]);
                key.links = std::mem::take(&mut self.links);
                path.push(a.seg());
                let same = key.cmp(p, q, path, depth + 1).is_none();
                path.pop();
                self.links = key.links;
                same
            }
            _ => false,
        }
    }

    /// Items compared one by one, in the order they come.
    fn in_order(
        &mut self,
        xs: &[Item<'_>],
        ys: &[Item<'_>],
        a: &Value,
        b: &Value,
        path: &mut Path,
        depth: usize,
    ) -> Option<ValueDiff> {
        for (x, y) in xs.iter().zip(ys) {
            if let Some(d) = self.cmp_items(*x, *y, path, depth) {
                return Some(d);
            }
        }
        if xs.len() != ys.len() {
            let side = |n: usize, v: &Value| {
                let word = if n == 1 { "item" } else { "items" };
                let head = format!("{n} {word}: ");
                cut(&format!("{head}{}", preview(v, SHOW.saturating_sub(head.chars().count()).max(20))))
            };
            return Some(self.diff(path, side(xs.len(), a), side(ys.len(), b)));
        }
        None
    }

    /// Items compared as bags.
    fn unordered(&mut self, xs: &[Item<'_>], ys: &[Item<'_>], path: &mut Path, depth: usize) -> Option<ValueDiff> {
        if self.tol > 0.0 {
            if xs.len().max(ys.len()) > MATCH_LIMIT {
                let note = "(more than 2,000 items: compared in order, not in any order)";
                let found = self.in_order_items(xs, ys, path, depth);
                return found.map(|mut d| {
                    d.got = cut_with_note(&d.got, note);
                    d
                });
            }
            return self.matching(xs, ys, path, depth);
        }
        let (cx, cy) = (self.sorted_by_canon(xs, path), self.sorted_by_canon(ys, path));
        // walk both sorted lists: what is left over on either side has no partner
        let (mut only_x, mut only_y) = (Vec::new(), Vec::new());
        let (mut i, mut j) = (0, 0);
        while i < cx.len() && j < cy.len() {
            match cx[i].0.cmp(&cy[j].0) {
                std::cmp::Ordering::Equal => {
                    if let Some(d) = self.cmp_items(cx[i].1, cy[j].1, path, depth) {
                        return Some(d);
                    }
                    i += 1;
                    j += 1;
                }
                std::cmp::Ordering::Less => {
                    only_x.push(cx[i].1);
                    i += 1;
                }
                std::cmp::Ordering::Greater => {
                    only_y.push(cy[j].1);
                    j += 1;
                }
            }
        }
        only_x.extend(cx[i..].iter().map(|c| c.1));
        only_y.extend(cy[j..].iter().map(|c| c.1));
        self.report_unmatched(&only_x, &only_y, path)
    }

    fn sorted_by_canon<'v>(&self, items: &[Item<'v>], path: &mut Path) -> Vec<(String, Item<'v>)> {
        let canon = self.canon();
        let mut out: Vec<(String, Item<'v>)> = items.iter().map(|item| (canon.item(item, path), *item)).collect();
        out.sort_by(|p, q| p.0.cmp(&q.0));
        out
    }

    fn in_order_items(&mut self, xs: &[Item<'_>], ys: &[Item<'_>], path: &mut Path, depth: usize) -> Option<ValueDiff> {
        for (x, y) in xs.iter().zip(ys) {
            if let Some(d) = self.cmp_items(*x, *y, path, depth) {
                return Some(d);
            }
        }
        if xs.len() != ys.len() {
            let (n, m) = (xs.len(), ys.len());
            return Some(self.diff(path, format!("{n} items"), format!("{m} items")));
        }
        None
    }

    /// The difference to report when some items have no partner on the other side: the first one
    /// of each side, in the order the lists were written.
    fn report_unmatched(&self, only_x: &[Item<'_>], only_y: &[Item<'_>], path: &mut Path) -> Option<ValueDiff> {
        let text = |item: Item<'_>| match item.key {
            Some(k) => cut(&format!("{}: {}", k.text(), preview(item.val, SHOW - 40))),
            None => show(item.val),
        };
        let seg = |item: Item<'_>| item.key.map_or(Seg::Index(item.idx), KeyRef::seg);
        match (first_of(only_x), first_of(only_y)) {
            (Some(x), Some(y)) => Some(self.diff_at(path, seg(x), text(x), text(y))),
            (Some(x), None) => Some(self.diff_at(path, seg(x), text(x), "(no equal item on this side)".into())),
            (None, Some(y)) => Some(self.diff_at(path, seg(y), "(no equal item on this side)".into(), text(y))),
            (None, None) => None,
        }
    }

    /// Bags compared with a tolerance: an item matches any item it is the same as, and every item
    /// needs its own partner (a matching, so a chain of near values cannot trick it).
    fn matching(&mut self, xs: &[Item<'_>], ys: &[Item<'_>], path: &mut Path, depth: usize) -> Option<ValueDiff> {
        let canon = self.canon();
        let text_of_item = |item: &Item<'_>, path: &mut Path| canon.item(item, path);
        // items that are exactly equal go together first: most of a big bag
        let mut by_text: HashMap<String, Vec<usize>> = HashMap::new();
        // Pop equal sort keys in their original order, including repeated references.
        for (j, y) in ys.iter().enumerate().rev() {
            by_text.entry(text_of_item(y, path)).or_default().push(j);
        }
        let mut partner_of_x: Vec<Option<usize>> = vec![None; xs.len()];
        let mut taken_y = vec![false; ys.len()];
        for (i, x) in xs.iter().enumerate() {
            if let Some(list) = by_text.get_mut(&text_of_item(x, path))
                && let Some(j) = list.pop()
            {
                partner_of_x[i] = Some(j);
                taken_y[j] = true;
            }
        }
        let left_x: Vec<usize> = (0..xs.len()).filter(|i| partner_of_x[*i].is_none()).collect();
        let left_y: Vec<usize> = (0..ys.len()).filter(|j| !taken_y[*j]).collect();
        // who may pair with whom: only items of the same shape (the same text once every number is
        // blanked out), and of those only the ones whose first number is close enough
        let skeleton = Canon { skeleton: true, ..self.canon() };
        let mut groups: HashMap<String, Group> = HashMap::new();
        for (slot, &j) in left_y.iter().enumerate() {
            let text = skeleton.item(&ys[j], path);
            let lead = self.lead_of_item(&ys[j], path);
            groups.entry(text).or_default().add(slot, lead);
        }
        for group in groups.values_mut() {
            group.sorted.sort_by(|p, q| p.0.total_cmp(&q.0));
        }
        let mut adjacent: Vec<Vec<usize>> = Vec::with_capacity(left_x.len());
        for &i in &left_x {
            let text = skeleton.item(&xs[i], path);
            let lead = self.lead_of_item(&xs[i], path);
            let mut row = Vec::new();
            if let Some(group) = groups.get(&text) {
                for slot in group.candidates(lead, self.tol) {
                    if self.items_same(xs[i], ys[left_y[slot]], path) {
                        row.push(slot);
                    }
                }
            }
            row.sort_unstable();
            adjacent.push(row);
        }
        let mut owner: Vec<Option<usize>> = vec![None; left_y.len()];
        for u in 0..left_x.len() {
            let mut seen = vec![false; left_y.len()];
            augment(u, &adjacent, &mut seen, &mut owner);
        }
        for (slot, who) in owner.iter().enumerate() {
            if let Some(u) = who {
                partner_of_x[left_x[*u]] = Some(left_y[slot]);
                taken_y[left_y[slot]] = true;
            }
        }
        let only_x: Vec<Item<'_>> = left_x.iter().filter(|&&i| partner_of_x[i].is_none()).map(|&i| xs[i]).collect();
        let only_y: Vec<Item<'_>> = left_y.iter().filter(|&&j| !taken_y[j]).map(|&j| ys[j]).collect();
        if !only_x.is_empty() || !only_y.is_empty() {
            return self.report_unmatched(&only_x, &only_y, path);
        }
        // A sort key cannot establish object identity or make an opaque item comparable.
        // Check the chosen pairing in one walk, with the links from the enclosing value.
        // Quiet walks only select possible partners and need no second pass of their own.
        if !self.quiet {
            for (x, partner) in xs.iter().zip(partner_of_x) {
                if let Some(j) = partner
                    && let Some(diff) = self.cmp_items(*x, ys[j], path, depth)
                {
                    return Some(diff);
                }
            }
        }
        None
    }

    fn lead_of_item(&self, item: &Item<'_>, path: &mut Path) -> Option<f64> {
        path.push(item.key.map_or(Seg::Index(item.idx), KeyRef::seg));
        let lead = self.lead_number(item.val, path, 0);
        path.pop();
        lead
    }

    /// The first number of a value, found the same way in two values that are the same, whatever
    /// order their parts were written in: entries by key, fields by name, lists in order (or not at
    /// all when lists compare in any order). `None` when there is no such number.
    fn lead_number(&self, v: &Value, path: &mut Path, depth: usize) -> Option<f64> {
        if depth > 64 {
            return None;
        }
        if let Sharing::Shared(_, inner) = sharing(v) {
            return self.lead_number(inner, path, depth + 1);
        }
        match kind(v) {
            Kind::Num => match num_of(v)? {
                Num::Float(f) => Some(f),
                Num::Int(text) => int_as_float(&text),
            },
            Kind::List | Kind::Tuple if !self.rules.unordered => {
                for (i, item) in items_of(v)?.iter().enumerate() {
                    if child_ignored(self.ignore, path, Seg::Index(i)) {
                        continue;
                    }
                    path.push(Seg::Index(i));
                    let found = self.lead_number(item, path, depth + 1);
                    path.pop();
                    if found.is_some() {
                        return found;
                    }
                }
                None
            }
            Kind::Dict | Kind::Map => {
                let mut found = entries(v, self.ignore, path)?;
                found.sort_by_cached_key(|(key, _)| key.text());
                for (key, value) in found {
                    path.push(key.seg());
                    let lead = self.lead_number(value, path, depth + 1);
                    path.pop();
                    if lead.is_some() {
                        return lead;
                    }
                }
                None
            }
            Kind::Object => {
                let fields = v.get("fields")?.as_object()?;
                let mut names: Vec<&String> = fields.keys().collect();
                names.sort();
                for name in names {
                    if child_ignored(self.ignore, path, Seg::Key(name.clone())) {
                        continue;
                    }
                    path.push(Seg::Key(name.clone()));
                    let lead = self.lead_number(&fields[name], path, depth + 1);
                    path.pop();
                    if lead.is_some() {
                        return lead;
                    }
                }
                None
            }
            _ => None,
        }
    }

    fn items_same(&self, x: Item<'_>, y: Item<'_>, path: &mut Path) -> bool {
        let mut fresh = Walker::new(self.rules, self.ignore);
        fresh.quiet = true;
        fresh.cmp_items(x, y, path, 1).is_none()
    }

    fn dict(&mut self, a: &Value, b: &Value, path: &mut Path, depth: usize) -> Option<ValueDiff> {
        let (Some(ea), Some(eb)) = (entries(a, self.ignore, path), entries(b, self.ignore, path)) else {
            return (a != b).then(|| self.different(path, a, b));
        };
        let unordered = self.rules.unordered;
        let all_strings = ea.iter().chain(eb.iter()).all(|(k, _)| matches!(k, KeyRef::Str(_)));
        if all_strings {
            let lookup = |list: &[(KeyRef<'_>, &Value)]| -> HashMap<String, usize> {
                list.iter()
                    .enumerate()
                    .filter_map(|(n, (k, _))| if let KeyRef::Str(s) = k { Some(((*s).to_string(), n)) } else { None })
                    .collect()
            };
            let (index_a, index_b) = (lookup(&ea), lookup(&eb));
            for (key, value) in &ea {
                if let KeyRef::Str(s) = key
                    && !index_b.contains_key(*s)
                {
                    return Some(self.diff_at(path, key.seg(), show(value), "(missing)".into()));
                }
            }
            for (key, value) in &eb {
                if let KeyRef::Str(s) = key
                    && !index_a.contains_key(*s)
                {
                    return Some(self.diff_at(path, key.seg(), "(missing)".into(), show(value)));
                }
            }
            for (key, va) in &ea {
                let KeyRef::Str(s) = key else { continue };
                let vb = eb[index_b[*s]].1;
                path.push(key.seg());
                let found = self.cmp(va, vb, path, depth + 1);
                path.pop();
                if found.is_some() {
                    return found;
                }
            }
            if !unordered {
                let names =
                    |list: &[(KeyRef<'_>, &Value)]| list.iter().map(|(k, _)| k.text()).collect::<Vec<_>>().join(", ");
                let (na, nb) = (names(&ea), names(&eb));
                if na != nb {
                    return Some(self.diff(
                        path,
                        format!("keys in this order: {na}"),
                        format!("keys in this order: {nb}"),
                    ));
                }
            }
            return None;
        }
        let (xs, ys) = (items_of_entries(&ea), items_of_entries(&eb));
        if unordered { self.unordered(&xs, &ys, path, depth) } else { self.in_order(&xs, &ys, a, b, path, depth) }
    }

    fn object(&mut self, a: &Value, b: &Value, path: &mut Path, depth: usize) -> Option<ValueDiff> {
        let (ca, cb) = (text_of(a, "class"), text_of(b, "class"));
        if ca != cb {
            return Some(self.diff(path, noted(a, &format!("[class {ca}]")), noted(b, &format!("[class {cb}]"))));
        }
        let empty = Map::new();
        let fa = a.get("fields").and_then(Value::as_object).unwrap_or(&empty);
        let fb = b.get("fields").and_then(Value::as_object).unwrap_or(&empty);
        self.fields(fa, fb, path, depth)
    }

    /// Named fields, in no particular order, present on both sides or on neither.
    fn fields(
        &mut self,
        ma: &Map<String, Value>,
        mb: &Map<String, Value>,
        path: &mut Path,
        depth: usize,
    ) -> Option<ValueDiff> {
        let names: BTreeSet<&String> = ma.keys().chain(mb.keys()).filter(|k| k.as_str() != wire::TAG).collect();
        for name in names {
            if child_ignored(self.ignore, path, Seg::Key(name.clone())) {
                continue;
            }
            match (ma.get(name), mb.get(name)) {
                (Some(x), Some(y)) => {
                    path.push(Seg::Key(name.clone()));
                    let found = self.cmp(x, y, path, depth + 1);
                    path.pop();
                    if found.is_some() {
                        return found;
                    }
                }
                (Some(x), None) => {
                    return Some(self.diff_at(path, Seg::Key(name.clone()), show(x), "(missing)".into()));
                }
                (None, Some(y)) => {
                    return Some(self.diff_at(path, Seg::Key(name.clone()), "(missing)".into(), show(y)));
                }
                (None, None) => {}
            }
        }
        None
    }

    fn bytes(&self, a: &Value, b: &Value, path: &[Seg]) -> Option<ValueDiff> {
        let (class_a, class_b) = (a.get("class").and_then(Value::as_str), b.get("class").and_then(Value::as_str));
        if class_a != class_b {
            let name = |c: Option<&str>| c.unwrap_or("bytes").to_string();
            return Some(self.diff(
                path,
                format!("{} of {}", name(class_a), show(a)),
                format!("{} of {}", name(class_b), show(b)),
            ));
        }
        match (b64::decode(text_of(a, "b64")), b64::decode(text_of(b, "b64"))) {
            (Some(x), Some(y)) if x == y => None,
            (Some(x), Some(y)) => {
                let at = x.iter().zip(&y).position(|(p, q)| p != q);
                let side = |bytes: &[u8]| match at {
                    Some(k) => format!("{} bytes, byte {k} is 0x{:02x}", bytes.len(), bytes[k]),
                    None => format!("{} bytes", bytes.len()),
                };
                Some(self.diff(path, side(&x), side(&y)))
            }
            _ => (text_of(a, "b64") != text_of(b, "b64")).then(|| self.different(path, a, b)),
        }
    }

    fn ndarray(&self, a: &Value, b: &Value, path: &mut Path) -> Option<ValueDiff> {
        let scalar = |v: &Value| v.get("scalar").and_then(Value::as_bool) == Some(true);
        if text_of(a, "dtype") != text_of(b, "dtype") || a.get("shape") != b.get("shape") || scalar(a) != scalar(b) {
            return Some(self.different(path, a, b));
        }
        let (Some(x), Some(y)) = (b64::decode(text_of(a, "b64")), b64::decode(text_of(b, "b64"))) else {
            return (text_of(a, "b64") != text_of(b, "b64")).then(|| self.different(path, a, b));
        };
        let element = parse_dtype(text_of(a, "dtype"));
        let shape = a.get("shape").unwrap_or(&NULL);
        let describe = |bytes: &[u8], index: usize| match element {
            Some((class, size)) => element_text(bytes, index, class, size),
            None => bytes.get(index).map_or_else(|| "(nothing)".to_string(), |b| format!("byte 0x{b:02x}")),
        };
        let place = |path: &mut Path, index: usize| {
            for step in unravel(shape, index) {
                path.push(Seg::Index(step));
            }
        };
        if self.tol > 0.0
            && let Some(('f', size)) = element
            && x.len() == y.len()
            && x.len() % size == 0
        {
            for index in 0..x.len() / size {
                let (p, q) = (read_float(&x, index, size)?, read_float(&y, index, size)?);
                if !float_same(p, q, self.tol) {
                    let base = path.len();
                    place(path, index);
                    let d = self.diff(path, p.to_string(), q.to_string());
                    path.truncate(base);
                    return Some(d);
                }
            }
            return None;
        }
        if x == y {
            return None;
        }
        let size = element.map_or(1, |(_, s)| s);
        let at = x.iter().zip(&y).position(|(p, q)| p != q).unwrap_or_else(|| x.len().min(y.len()));
        let index = at / size;
        let base = path.len();
        place(path, index);
        let d = self.diff(path, describe(&x, index), describe(&y, index));
        path.truncate(base);
        Some(d)
    }
}

/// The items of a list an ignore path does not skip.
fn pick_items<'v>(list: &'v [Value], ignore: &[Vec<Pat>], path: &mut Path) -> Vec<Item<'v>> {
    (0..list.len())
        .filter(|i| !child_ignored(ignore, path, Seg::Index(*i)))
        .map(|i| Item { idx: i, key: None, val: &list[i] })
        .collect()
}

/// The item that comes first in the order the lists were written.
fn first_of<'v>(items: &[Item<'v>]) -> Option<Item<'v>> {
    items.iter().min_by_key(|i| i.idx).copied()
}

fn items_of_entries<'v>(list: &[(KeyRef<'v>, &'v Value)]) -> Vec<Item<'v>> {
    list.iter().enumerate().map(|(idx, (key, val))| Item { idx, key: Some(*key), val }).collect()
}

fn cut_with_note(text: &str, note: &str) -> String {
    let room = SHOW.saturating_sub(note.chars().count() + 1);
    let head: String = text.chars().take(room).collect();
    format!("{head} {note}")
}

/// The items of one shape in a bag compared with a tolerance, found by their first number.
#[derive(Default)]
struct Group {
    /// `(first number, slot)` of the items that have a usable first number, sorted by it.
    sorted: Vec<(f64, usize)>,
    /// The slots of the items that have none (or a NaN), which may pair with anything of the shape.
    anywhere: Vec<usize>,
}

impl Group {
    fn add(&mut self, slot: usize, lead: Option<f64>) {
        match lead {
            Some(f) if !f.is_nan() => self.sorted.push((f, slot)),
            _ => self.anywhere.push(slot),
        }
    }

    /// The slots an item with first number `lead` could be the same as. Every pair that is the
    /// same is among them: two numbers within a relative tolerance `t` of each other lie within
    /// `[v * (1 - t), v / (1 - t)]` of `v` (a window made a little wider to be safe).
    fn candidates(&self, lead: Option<f64>, tolerance: f64) -> Vec<usize> {
        let everything = || self.sorted.iter().map(|p| p.1).chain(self.anywhere.iter().copied()).collect();
        let Some(v) = lead.filter(|v| v.is_finite() && tolerance < 0.5) else { return everything() };
        let (a, b) = (v * (1.0 - tolerance), v / (1.0 - tolerance));
        let slack = 1e-9 * v.abs() + f64::MIN_POSITIVE;
        let (lo, hi) = (a.min(b) - slack, a.max(b) + slack);
        let start = self.sorted.partition_point(|p| p.0 < lo);
        let mut found: Vec<usize> = self.sorted[start..].iter().take_while(|p| p.0 <= hi).map(|p| p.1).collect();
        found.extend(self.anywhere.iter().copied());
        found
    }
}

/// One step of the search for a perfect pairing (Kuhn's algorithm): tries to give `u` a partner,
/// moving others to a different one when needed.
fn augment(u: usize, adjacent: &[Vec<usize>], seen: &mut [bool], owner: &mut [Option<usize>]) -> bool {
    for &slot in &adjacent[u] {
        if seen[slot] {
            continue;
        }
        seen[slot] = true;
        let free = match owner[slot] {
            None => true,
            Some(other) => augment(other, adjacent, seen, owner),
        };
        if free {
            owner[slot] = Some(u);
            return true;
        }
    }
    false
}

// ---------------------------------------------------------------------------------- answers

/// One place where the candidate's answer is not the original's.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Mismatch {
    /// What kind of difference it is.
    pub kind: FailureKind,
    /// Where in the answer, like `$.items[3].price` (`args[1]...` for a changed argument).
    pub path: String,
    /// What the original did.
    pub expected: String,
    /// What the candidate did.
    pub got: String,
}

fn mismatch(kind: FailureKind, path: &str, expected: String, got: String) -> Mismatch {
    Mismatch { kind, path: path.to_string(), expected: cut(&expected), got: cut(&got) }
}

/// Whether the candidate's answer `got` differs from the original's `expected`, and where. In
/// this order: a candidate that failed where the original did not (a timeout, a dead process); a
/// value where an exception was expected or the other way round, then the exception's type (and
/// message when the rules ask for it); the returned value; what the call did to its arguments and
/// receiver (absent means unchanged); a candidate that reached outside for an answer the original
/// did not need. How the answer came (as a promise, as a value that cannot be changed) counts like
/// the value itself.
pub fn compare(expected: &Answer, got: &Answer, rules: &Rules) -> Option<Mismatch> {
    match (&expected.failure, &got.failure) {
        (Some(e), Some(g)) if e.same_way(g) => return None,
        (_, Some(g)) => {
            return Some(mismatch(g.kind(), "$", expected.summary(), g.describe()));
        }
        (Some(e), None) => {
            // the original could not answer and the candidate did: it is the candidate's answer
            // that has nothing to be compared with, not a failure of the candidate
            return Some(mismatch(FailureKind::Result, "$", e.describe(), got.summary()));
        }
        (None, None) => {}
    }
    match (&expected.raised, &got.raised) {
        (None, None) => {}
        (Some(e), Some(g)) => {
            if e.type_name != g.type_name || (rules.exception_message && e.message != g.message) {
                return Some(mismatch(FailureKind::Exception, "$", expected.summary(), got.summary()));
            }
            if rules.exception_message && e.detail != g.detail {
                let fields = |r: &Raised| r.detail.as_ref().map_or_else(|| "no other fields".to_string(), show);
                return Some(mismatch(FailureKind::Exception, "$ fields", fields(e), fields(g)));
            }
        }
        _ => return Some(mismatch(FailureKind::Exception, "$", expected.summary(), got.summary())),
    }
    let ignore = parse_patterns(&rules.ignore);
    if expected.raised.is_none() {
        let result = |a: &Answer| a.result.clone().unwrap_or(Value::Null);
        let diff = Walker::new(rules, &ignore).root(&result(expected), &result(got));
        if let Some(d) = diff {
            return Some(mismatch(FailureKind::Result, &d.path, d.expected, d.got));
        }
    }
    if expected.traits != got.traits {
        let list = |traits: &[String]| if traits.is_empty() { "a plain value".into() } else { traits.join(", ") };
        return Some(mismatch(FailureKind::Result, "$ form", list(&expected.traits), list(&got.traits)));
    }
    if let Some(found) = compare_mutation(expected, got, rules, &ignore) {
        return Some(found);
    }
    if !got.effects_ok && expected.effects_ok {
        let refused = if got.refused.is_empty() {
            "it reached outside the recorded answers".to_string()
        } else {
            got.refused.join("; ")
        };
        return Some(mismatch(FailureKind::Effects, "$", "no calls to the outside world".into(), refused));
    }
    None
}

fn compare_mutation(expected: &Answer, got: &Answer, rules: &Rules, ignore: &[Vec<Pat>]) -> Option<Mismatch> {
    let mut walker = Walker::new(rules, ignore);
    let moved = |d: ValueDiff, name: String| {
        let rest = d.path.strip_prefix('$').unwrap_or(&d.path);
        mismatch(FailureKind::Mutation, &format!("{name}{rest}"), d.expected, d.got)
    };
    match (&expected.args_after, &got.args_after) {
        (None, None) => {}
        (Some(e), Some(g)) => {
            for (i, (x, y)) in e.iter().zip(g).enumerate() {
                if let Some(d) = walker.root(x, y) {
                    return Some(moved(d, format!("args[{i}]")));
                }
            }
            if e.len() != g.len() {
                return Some(mismatch(
                    FailureKind::Mutation,
                    "args",
                    format!("{} arguments after the call", e.len()),
                    format!("{} arguments after the call", g.len()),
                ));
            }
        }
        (Some(e), None) => {
            return Some(mismatch(
                FailureKind::Mutation,
                "args",
                cut(&format!("changed in place: {}", show(&Value::Array(e.clone())))),
                "left as they were".into(),
            ));
        }
        (None, Some(g)) => {
            return Some(mismatch(
                FailureKind::Mutation,
                "args",
                "left as they were".into(),
                cut(&format!("changed in place: {}", show(&Value::Array(g.clone())))),
            ));
        }
    }
    match (&expected.kwargs_after, &got.kwargs_after) {
        (None, None) => {}
        (Some(e), Some(g)) => {
            if let Some(d) = walker.root(e, g) {
                return Some(moved(d, "kwargs".into()));
            }
        }
        (e, g) => {
            let state = |v: &Option<Value>| match v {
                Some(value) => cut(&format!("changed in place: {}", show(value))),
                None => "left as they were".into(),
            };
            return Some(mismatch(FailureKind::Mutation, "kwargs", state(e), state(g)));
        }
    }
    match (&expected.this_after, &got.this_after) {
        (None, None) => None,
        (Some(e), Some(g)) => walker.root(e, g).map(|d| moved(d, "this".to_string())),
        (Some(e), None) => Some(mismatch(
            FailureKind::Mutation,
            "this",
            cut(&format!("changed in place: {}", show(e))),
            "left as it was".into(),
        )),
        (None, Some(g)) => Some(mismatch(
            FailureKind::Mutation,
            "this",
            "left as it was".into(),
            cut(&format!("changed in place: {}", show(g))),
        )),
    }
}

/// The positions of recorded outside answers that the original asked for and the candidate did
/// not (`effects_unused` of the candidate, without those the original did not use either). Whether
/// that matters depends on what they are: an unused read is a shorter way, an unused write is a
/// write the candidate no longer makes. Only the referee knows which is which (it has the case's
/// `effects`), so [`compare`] leaves them alone and [`compare_dropped_writes`] judges them.
pub fn dropped_effects(expected: &Answer, got: &Answer) -> Vec<u32> {
    got.effects_unused.iter().copied().filter(|n| !expected.effects_unused.contains(n)).collect()
}

/// A mismatch of kind `Effects` when the candidate no longer makes a recorded write the original
/// made. `is_write(n)` says whether the recorded answer at position `n` of the case's `effects` is
/// a write (SQL that is not a read, a request that is not a GET, a mail, a subprocess).
pub fn compare_dropped_writes(expected: &Answer, got: &Answer, is_write: impl Fn(u32) -> bool) -> Option<Mismatch> {
    if expected.failure.is_some() || got.failure.is_some() {
        return None;
    }
    let dropped: Vec<u32> = dropped_effects(expected, got).into_iter().filter(|n| is_write(*n)).collect();
    let first = dropped.first()?;
    let more = if dropped.len() > 1 { format!(" (and {} more)", dropped.len() - 1) } else { String::new() };
    Some(mismatch(
        FailureKind::Effects,
        "$",
        format!("the original made the recorded write number {first}{more}"),
        "the candidate no longer makes it".to_string(),
    ))
}

/// The control: whether the original, asked twice the same question in the same world, gave the
/// same answer. A function that does not is unstable, and what it answers proves nothing about a
/// candidate.
pub fn stable(first: &Answer, second: &Answer, rules: &Rules) -> bool {
    first.effects_ok == second.effects_ok && compare(first, second, rules).is_none()
}

#[cfg(test)]
mod tests;
