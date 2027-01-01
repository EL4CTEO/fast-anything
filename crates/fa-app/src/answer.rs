//! What a command answers. The terminal, `--json`, the agents and the report all show this.

use serde::Serialize;
use serde_json::{Map, Value, json};

use crate::check::Attempt;
use crate::cli::options::Options;
use crate::find::findings::{Explanation, Finding, Findings};
use crate::find::scan::Scan;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Outcome {
    #[default]
    Ok,
    /// Something slow was found.
    Found,
    Passed,
    Failed,
    /// Not enough was measured to say.
    Unclear,
    NeedsInput,
}

/// What to do next.
#[derive(Debug, Clone, PartialEq)]
pub struct Action {
    pub command: &'static str,
    pub title: String,
    pub options: Options,
    /// The project, when the person is in another folder.
    pub folder: Option<String>,
}

impl Action {
    pub fn new(command: &'static str, title: impl Into<String>, options: Options) -> Action {
        Action { command, title: title.into(), options, folder: None }
    }
}

/// A run in the list of `history`.
#[derive(Debug, Clone, Serialize)]
pub struct Past {
    pub id: String,
    pub command: String,
    pub created: String,
    pub seconds: f64,
    pub verdict: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct Tool {
    pub name: &'static str,
    pub version: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Support {
    pub name: &'static str,
    pub level: crate::find::languages::Level,
    pub extensions: Vec<&'static str>,
    pub on_path: Vec<&'static str>,
    #[serde(skip_serializing_if = "str::is_empty")]
    pub note: &'static str,
}

#[derive(Debug, Clone, Default)]
pub struct Answer {
    pub command: &'static str,
    pub outcome: Outcome,
    /// It says yes or no, so a script can stop on it.
    pub judged: bool,
    pub summary: String,
    pub session: Option<String>,
    pub scan: Option<Scan>,
    pub found: Option<Findings>,
    pub explanation: Option<Explanation>,
    pub check: Option<Attempt>,
    /// What the project can run, when no command was given.
    pub project: Option<crate::project::Inspection>,
    pub history: Option<Vec<Past>>,
    pub tools: Option<Vec<Tool>>,
    pub languages: Option<Vec<Support>>,
    /// Answers that need no more than words and tables, ready to show, with the same as data by its name.
    pub pages: Vec<crate::show::page::Page>,
    pub data: Vec<(&'static str, Value)>,
    /// Files that were written: what each is, and its path.
    pub files: Vec<(&'static str, String)>,
    pub next: Vec<Action>,
}

/// Digits that mean something: a share with sixteen of them only costs an agent tokens.
fn short(value: Value) -> Value {
    match value {
        Value::Number(number) if number.is_f64() => {
            let exact = number.as_f64().unwrap_or_default();
            let short = format!("{exact:.3e}").parse::<f64>().unwrap_or(exact);
            // `3`, not `3.0`.
            if short.fract() == 0.0 && short.abs() < 1e15 {
                format!("{short:.0}").parse::<i64>().map_or(json!(short), Value::from)
            } else {
                json!(short)
            }
        }
        Value::Array(list) => list.into_iter().map(short).collect(),
        Value::Object(map) => map.into_iter().filter(|(_, v)| !v.is_null()).map(|(k, v)| (k, short(v))).collect(),
        other => other,
    }
}

/// The first problems with everything needed to edit them, the others in one line each.
fn finding(finding: &Finding, full: bool) -> Value {
    let mut out = json!(finding);
    if let Some(map) = out.as_object_mut() {
        map.remove("type");
        if let Some(label) = map.remove("label") {
            map.insert("kind".into(), label);
        }
        if !full {
            for key in ["lines", "places", "evidence", "try", "keep"] {
                map.remove(key);
            }
        }
    }
    out
}

impl Answer {
    pub fn of(command: &'static str) -> Answer {
        Answer { command, ..Answer::default() }
    }

    /// The exit code: 0 is fine, 3 is not proven, not right or over a limit.
    pub fn exit_code(&self) -> i32 {
        if self.judged && !matches!(self.outcome, Outcome::Ok | Outcome::Passed) { 3 } else { 0 }
    }

    /// One object for `--json` and for agents: what was found, how sure it is and what to do next.
    pub fn json(&self, agent: bool) -> Value {
        let mut out = Map::new();
        let mut put = |key: &str, value: Value| {
            if !value.is_null() {
                out.insert(key.into(), value);
            }
        };
        put("schema", json!(2));
        put("action", json!(self.command));
        put("outcome", json!(self.outcome));
        put("summary", json!(self.summary));
        put("session", json!(self.session));
        if let Some(scan) = &self.scan {
            put("command", json!(scan.command));
            put("seconds", json!(scan.seconds));
            put("usage", json!(scan.usage));
            put("level", json!(scan.level));
        }
        if let Some(found) = &self.found {
            if self.explanation.is_none() {
                put("findings", found.findings.iter().enumerate().map(|(at, f)| finding(f, at < 3)).collect());
                put("smaller", if found.smaller > 0 { json!(found.smaller) } else { Value::Null });
                put(
                    "account",
                    found.account.iter().map(|part| json!({"title": part.title, "share": part.share})).collect(),
                );
                put("notes", if found.notes.is_empty() { Value::Null } else { json!(found.notes) });
            }
            put("port", json!(found.port));
        }
        if let Some(explanation) = &self.explanation {
            for (key, value) in json!(explanation).as_object().into_iter().flatten() {
                if value.as_array().is_none_or(|rows| !rows.is_empty()) {
                    put(key, value.clone());
                }
            }
            put("finding", explanation.finding.as_ref().map_or(Value::Null, |f| finding(f, true)));
        }
        if let Some(check) = &self.check {
            put(if self.explanation.is_some() { "lastCheck" } else { "check" }, check.json());
        }
        put("project", json!(self.project));
        put("history", json!(self.history));
        put("tools", json!(self.tools));
        put("languages", json!(self.languages));
        for (key, value) in &self.data {
            put(key, value.clone());
        }
        for (key, path) in &self.files {
            put(key, json!(path));
        }
        let next = self.next.iter().map(|action| {
            let tool = if agent { format!("fast_{}", action.command) } else { format!("fast {}", action.command) };
            json!({"title": action.title, "tool": tool, "args": action.options.0})
        });
        put("next", if self.next.is_empty() { Value::Null } else { next.collect() });
        short(Value::Object(out))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_are_short_and_whole_ones_stay() {
        assert_eq!(
            short(json!({"a": 0.123_456_789, "b": 12_345_678, "c": 3.0, "d": null})),
            json!({"a": 0.1235, "b": 12_345_678, "c": 3})
        );
    }
}
