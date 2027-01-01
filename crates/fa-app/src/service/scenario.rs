//! `fast-service.json`: what to start, and which requests to send it.

use std::collections::{BTreeMap, HashSet};
use std::path::Path;

use anyhow::{Result, anyhow, bail, ensure};
use serde::Serialize;
use serde_json::{Map, Value};

pub const FILE: &str = "fast-service.json";

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Scenario {
    pub start: Vec<String>,
    pub ready: String,
    pub ready_timeout_ms: u64,
    pub request_timeout_ms: u64,
    pub timeout_ms: u64,
    pub max_response_bytes: usize,
    pub warmup: usize,
    pub iterations: usize,
    pub concurrency: usize,
    pub requests: Vec<Route>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Route {
    pub name: String,
    pub method: String,
    pub path: String,
    pub headers: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub json: Option<Value>,
    pub expect: Expect,
}

#[derive(Debug, Clone, Serialize)]
pub struct Expect {
    pub status: u16,
    pub headers: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub json: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
}

const METHODS: [&str; 7] = ["GET", "HEAD", "POST", "PUT", "PATCH", "DELETE", "OPTIONS"];

/// The scenario in `file` of the project.
pub fn read(root: &Path, file: &str) -> Result<Scenario> {
    let mut name = file.replace('\\', "/");
    while let Some(rest) = name.strip_prefix("./") {
        name = rest.to_string();
    }
    let path = crate::paths::safe(root, &name)
        .map_err(|_| anyhow!("Use a project-relative scenario path without symlinks or traversal."))?;
    let small = std::fs::metadata(&path).is_ok_and(|found| found.is_file() && found.len() <= 512 * 1024);
    let raw = small.then(|| std::fs::read(&path).ok()).flatten().ok_or_else(|| {
        anyhow!("Use a readable service scenario file of at most 512 KiB (default fast-service.json).")
    })?;
    let raw = raw.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&raw);
    let value: Value = serde_json::from_slice(raw)
        .map_err(|_| anyhow!("Use valid UTF-8 JSON with limited nesting for the service scenario."))?;
    parse(&value)
}

/// A place in the file. Messages name places only: values and header names can be private.
struct At<'a> {
    map: &'a Map<String, Value>,
    name: String,
}

fn invalid(at: &str) -> anyhow::Error {
    let last = at.rsplit('.').next().unwrap_or_default();
    let hint = if matches!(last, "path" | "ready") {
        "Use a local path starting with one slash, without spaces, backslashes or fragments."
    } else {
        "Check its type and allowed range."
    };
    anyhow!("Invalid service scenario at {}. {hint}", if at.is_empty() { "the top" } else { at })
}

impl<'a> At<'a> {
    fn new(value: &'a Value, name: String, fields: &[&str]) -> Result<At<'a>> {
        let map = value.as_object().ok_or_else(|| invalid(&name))?;
        if map.keys().any(|key| !fields.contains(&key.as_str())) {
            let place = if name.is_empty() { "the top" } else { &name };
            // The wrong name is not repeated: a secret can be in the wrong place. The missing ones say enough.
            bail!("Unknown field at {place} of the service scenario. It takes {}.", crate::words::list(fields));
        }
        Ok(At { map, name })
    }

    fn place(&self, key: &str) -> String {
        if self.name.is_empty() { key.to_string() } else { format!("{}.{key}", self.name) }
    }

    fn number(&self, key: &str, min: u64, max: u64, default: u64) -> Result<u64> {
        let Some(value) = self.map.get(key) else { return Ok(default) };
        // `5.0` is a whole number too.
        let whole = value.as_f64().filter(|n| n.fract() == 0.0 && *n >= min as f64 && *n <= max as f64);
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "checked above")]
        whole.map(|n| n as u64).ok_or_else(|| invalid(&self.place(key)))
    }

    fn string(&self, key: &str, good: impl Fn(&str) -> bool) -> Result<Option<String>> {
        match self.map.get(key) {
            None => Ok(None),
            Some(value) => match value.as_str().filter(|text| good(text)) {
                Some(text) => Ok(Some(text.to_string())),
                None => Err(invalid(&self.place(key))),
            },
        }
    }

    fn headers(&self) -> Result<BTreeMap<String, String>> {
        let Some(value) = self.map.get("headers") else { return Ok(BTreeMap::new()) };
        let bad = || invalid(&self.place("headers"));
        let map = value.as_object().filter(|map| map.len() <= 32).ok_or_else(bad)?;
        let mut names = HashSet::new();
        map.iter()
            .map(|(key, value)| {
                let token =
                    (1..=80).contains(&key.len()) && key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-');
                let value = value.as_str().filter(|v| v.len() <= 4096 && v.bytes().all(|b| (0x20..0x7f).contains(&b)));
                match value {
                    Some(value) if token && names.insert(key.to_ascii_lowercase()) => {
                        Ok((key.clone(), value.to_string()))
                    }
                    _ => Err(bad()),
                }
            })
            .collect()
    }
}

fn local_path(path: &str) -> bool {
    path.len() <= 4096
        && path.starts_with('/')
        && !path.starts_with("//")
        && path.bytes().all(|b| b.is_ascii_graphic() && b != b'\\' && b != b'#')
}

fn list<'a>(at: &At<'a>, key: &str, max: usize) -> Result<&'a [Value]> {
    at.map
        .get(key)
        .and_then(Value::as_array)
        .filter(|items| (1..=max).contains(&items.len()))
        .map(Vec::as_slice)
        .ok_or_else(|| invalid(&at.place(key)))
}

fn parse(value: &Value) -> Result<Scenario> {
    let fields = [
        "start",
        "ready",
        "readyTimeoutMs",
        "requestTimeoutMs",
        "timeoutMs",
        "maxResponseBytes",
        "warmup",
        "iterations",
        "concurrency",
        "requests",
    ];
    let top = At::new(value, String::new(), &fields)?;
    let start = list(&top, "start", 128)?
        .iter()
        .map(|arg| arg.as_str().filter(|a| a.len() <= 8192 && !a.contains('\0')).map(String::from))
        .collect::<Option<Vec<_>>>()
        .ok_or_else(|| invalid("start"))?;
    let requests =
        list(&top, "requests", 32)?.iter().enumerate().map(|(i, value)| route(value, i)).collect::<Result<Vec<_>>>()?;
    #[allow(clippy::cast_possible_truncation, reason = "each has a small maximum")]
    let size = |key, min, max, default| top.number(key, min, max, default).map(|n| n as usize);
    let scenario = Scenario {
        start,
        ready: top.string("ready", local_path)?.unwrap_or_else(|| "/health".into()),
        ready_timeout_ms: top.number("readyTimeoutMs", 100, 60_000, 10_000)?,
        request_timeout_ms: top.number("requestTimeoutMs", 10, 60_000, 5000)?,
        timeout_ms: top.number("timeoutMs", 100, 120_000, 60_000)?,
        max_response_bytes: size("maxResponseBytes", 1, 8_388_608, 2_097_152)?,
        warmup: size("warmup", 0, 100, 2)?,
        iterations: size("iterations", 1, 1000, 10)?,
        concurrency: size("concurrency", 1, 16, 1)?,
        requests,
    };
    ensure!(!scenario.start[0].trim().is_empty(), "Service start needs an executable.");
    ensure!(
        (scenario.iterations + scenario.warmup) * scenario.requests.len() <= 10_000,
        "Service scenario exceeds 10,000 requests including warmup."
    );
    ensure!(scenario.concurrency <= scenario.iterations, "Set concurrency at or below iterations.");
    let mut names = HashSet::new();
    ensure!(scenario.requests.iter().all(|r| names.insert(&r.name)), "Use unique service request names.");
    Ok(scenario)
}

fn route(value: &Value, index: usize) -> Result<Route> {
    let at =
        At::new(value, format!("requests.{index}"), &["name", "method", "path", "headers", "text", "json", "expect"])?;
    let empty = Value::Object(Map::new());
    let want = At::new(
        at.map.get("expect").unwrap_or(&empty),
        at.place("expect"),
        &["status", "headers", "text", "json", "sha256"],
    )?;
    let word = |name: &str| {
        (1..=48).contains(&name.len())
            && name.starts_with(|c: char| c.is_ascii_alphanumeric())
            && name.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    };
    let digest = |hex: &str| hex.len() == 64 && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
    let route = Route {
        name: at.string("name", word)?.ok_or_else(|| invalid(&at.place("name")))?,
        method: at.string("method", |m| METHODS.contains(&m))?.unwrap_or_else(|| "GET".into()),
        path: at.string("path", local_path)?.ok_or_else(|| invalid(&at.place("path")))?,
        headers: at.headers()?,
        text: at.string("text", |_| true)?,
        json: at.map.get("json").cloned(),
        expect: Expect {
            status: u16::try_from(want.number("status", 200, 599, 200)?)?,
            headers: want.headers()?,
            text: want.string("text", |_| true)?,
            json: want.map.get("json").cloned(),
            sha256: want.string("sha256", digest)?,
        },
    };
    let framing = |name: &String| {
        let name = name.to_ascii_lowercase();
        let taken = ["host", "connection", "content-length", "transfer-encoding", "upgrade", "expect", "te", "trailer"];
        taken.contains(&name.as_str()) || name.starts_with("proxy-")
    };
    let place = &at.name;
    ensure!(
        !route.headers.keys().any(framing),
        "{place} cannot override the host, proxy or connection framing headers."
    );
    let both = |text: &Option<String>, json: &Option<Value>| text.is_some() && json.is_some();
    ensure!(
        !both(&route.text, &route.json) && !both(&route.expect.text, &route.expect.json),
        "{place} can specify either text or json for each body."
    );
    ensure!(
        (route.text.is_none() && route.json.is_none()) || !matches!(route.method.as_str(), "GET" | "HEAD"),
        "{place} cannot send a body with GET or HEAD."
    );
    Ok(route)
}
