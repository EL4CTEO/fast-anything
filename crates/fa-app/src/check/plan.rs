//! `check --plan`: the checks a project keeps in a file. Each one is a command of this program with its
//! options, so it means the same here as when a person types it.

use anyhow::{Context as _, Result, ensure};
use serde::Serialize;
use serde_json::{Map, Value, json};

use crate::answer::{Action, Answer, Outcome};
use crate::cli::options::{LIMITS, Options, PLAN};
use crate::problems::{self, Problem};
use crate::show::page::{Page, Tone};
use crate::words::plural;
use crate::{Progress, cli::commands, engine, paths, sha256};

pub const FILE: &str = "fast-checks.json";

/// The kinds of a check, the command that does it and the options it may have.
const COMMAND: &[&str] = &["argv", "script", "workload", "workspace", "scenario", "noInfer", "runs"];
const KINDS: &[(&str, &str, &[&str])] = &[
    ("resources", "check", LIMITS),
    ("leaks", "find", &["focus", "inputs", "resident", "timeout"]),
    ("guard", "compare", &["test", "build", "base", "head", "goal", "slowdown", "growth", "timeout"]),
];

#[derive(Debug)]
struct Step {
    id: String,
    kind: &'static str,
    command: &'static str,
    options: Options,
}

#[derive(Debug, Serialize)]
struct Done {
    id: String,
    kind: &'static str,
    outcome: Outcome,
    summary: String,
    command: String,
}

fn step(root: &std::path::Path, value: &Value) -> Result<Step> {
    let mut fields: Map<String, Value> = value.as_object().context("Each check must be an object.")?.clone();
    let mut text = |key: &str| match fields.remove(key) {
        Some(Value::String(text)) => Ok(text),
        _ => anyhow::bail!("Each check needs {key}."),
    };
    let (id, kind) = (text("id")?, text("kind")?);
    let plain = |c: char| c.is_ascii_alphanumeric() || "._-".contains(c);
    ensure!(
        (1..=80).contains(&id.len()) && id.chars().all(plain),
        "The ID {id} may have letters, digits, dots and dashes."
    );
    let known = KINDS.iter().find(|(name, ..)| *name == kind).with_context(|| {
        let removed = if kind == "size" { " 4.5.1 no longer measures file sizes: remove this check." } else { "" };
        format!("Check {id}: the kind must be resources, leaks or guard.{removed}")
    })?;
    let (kind, command, own) = *known;
    let read = || -> Result<Options> {
        let mut options = Options::read(fields)?;
        let shared: &[&str] = if kind == "leaks" { &["scenario"] } else { COMMAND };
        if let Some(field) = options.beyond(&[shared, own].concat()) {
            return Err(commands::not_for(kind, field));
        }
        for key in ["scenario", "inputs"] {
            if let Some(file) = options.text(key) {
                paths::safe(root, file)?;
            }
        }
        match kind {
            "leaks" => options.set("leaks", true),
            _ => {
                let sources = ["argv", "script", "workload", "scenario"];
                let named = sources.iter().filter(|key| options.has(key)).count();
                ensure!(named == 1, "Choose exactly one of argv, script, workload or scenario.");
            }
        }
        if kind == "resources" {
            ensure!(options.any(LIMITS), "Set at least one limit, such as maxTime or maxMemory.");
        } else if kind == "guard" && !options.has("base") {
            options.set("base", "HEAD");
        }
        Ok(options)
    };
    let options = read().with_context(|| format!("Check {id}"))?;
    Ok(Step { id, kind, command, options })
}

/// Runs the checks of a plan, or only shows them.
pub fn run(root: &std::path::Path, options: &Options, progress: Progress) -> Result<Answer> {
    if let Some(field) = options.beyond(PLAN) {
        return Err(Problem::input(format!("--plan reads its own options from the file. Remove {}.", field.typed())));
    }
    let wrong = |message: String| {
        Problem::error("check_plan_invalid", message, "Try it with fast check --plan --dry-run, which runs nothing.")
    };
    let file = options.text("plan").unwrap_or(FILE);
    let path = paths::safe(root, file)?;
    let size = std::fs::metadata(&path).map_err(|_| wrong(format!("There is no check plan {file}.")))?;
    ensure!(size.is_file() && size.len() <= 1 << 20, "The check plan must be a file of at most 1 MiB.");
    let bytes = std::fs::read(&path)?;
    let hash = sha256::hex(&bytes);
    if options.text("planHash").is_some_and(|seen| seen != hash) {
        return Err(Problem::error(
            "check_plan_changed",
            "The check plan changed after it was read.",
            "Read it again with fast check --plan --dry-run.",
        ));
    }
    let plan: Value =
        serde_json::from_slice(&bytes).map_err(|error| wrong(format!("{file} is not valid JSON: {error}")))?;
    let rows = plan["checks"].as_array().filter(|rows| (1..=64).contains(&rows.len()) && plan["schema"] == 1);
    let rows = rows.ok_or_else(|| wrong(format!("{file} needs \"schema\": 1 and 1 to 64 checks.")))?;
    let mut steps: Vec<Step> = Vec::new();
    for row in rows {
        let step = step(root, row).map_err(|error| wrong(format!("{error:#}")))?;
        if steps.iter().any(|other| other.id == step.id) {
            return Err(wrong(format!("Two checks have the ID {}.", step.id)));
        }
        steps.push(step);
    }
    if let Some(only) = options.text("only") {
        steps.retain(|step| step.id == only);
        if steps.is_empty() {
            return Err(wrong(format!("There is no check {only}.")));
        }
    }
    let dry = options.has("dryRun");
    let total = steps.len();
    let mut done = Vec::new();
    for (at, step) in steps.into_iter().enumerate() {
        let typed = Action::new(step.command, "", step.options.clone()).line();
        let (outcome, summary) = if dry {
            (Outcome::Ok, String::new())
        } else {
            let answer = engine::run(root, step.command, &step.options, &|message| {
                progress(&format!("{} of {total}, {} · {message}", at + 1, step.id));
            });
            ensure!(!fa_sys::proc::cancelled(), "Operation cancelled.");
            match answer {
                Ok(answer) => {
                    // find answers what it saw. Here memory that keeps growing is a failure.
                    let outcome = match answer.outcome {
                        Outcome::Found if step.kind == "leaks" => Outcome::Failed,
                        Outcome::Ok => Outcome::Passed,
                        other => other,
                    };
                    (outcome, answer.summary)
                }
                // One check that cannot run does not stop the others.
                Err(error) => (Outcome::NeedsInput, problems::read(&error, false).message),
            }
        };
        done.push(Done { id: step.id, kind: step.kind, outcome, summary, command: typed });
    }
    Ok(told(&done, file, &hash, dry))
}

fn told(done: &[Done], file: &str, hash: &str, dry: bool) -> Answer {
    let count = |outcome: Outcome| done.iter().filter(|row| row.outcome == outcome).count();
    let (passed, failed, unclear) = (count(Outcome::Passed), count(Outcome::Failed), count(Outcome::Unclear));
    let broken = done.len() - passed - failed - unclear;
    let mut page = Page::new("");
    let (outcome, summary, tone) = if dry {
        (Outcome::Ok, format!("{} in {file}. Nothing was run.", plural(done.len(), "check")), Tone::Plain)
    } else {
        let mut parts = vec![format!("{passed} of {} passed", plural(done.len(), "check"))];
        for (number, word) in [(failed, "failed"), (unclear, "unclear"), (broken, "could not run")] {
            if number > 0 {
                parts.push(format!("{number} {word}"));
            }
        }
        let (outcome, tone) = match () {
            () if failed + broken > 0 => (Outcome::Failed, Tone::Bad),
            () if unclear > 0 => (Outcome::Unclear, Tone::Warn),
            () => (Outcome::Passed, Tone::Good),
        };
        (outcome, parts.join(", ") + ".", tone)
    };
    page.verdict(tone, &summary);
    for row in done {
        page.head_of(&row.id, row.kind);
        let (mark, tone) = match row.outcome {
            _ if dry => ("", Tone::Plain),
            Outcome::Passed => ("Passed. ", Tone::Good),
            Outcome::Unclear => ("Unclear. ", Tone::Warn),
            Outcome::Failed => ("Failed. ", Tone::Bad),
            _ => ("Could not run. ", Tone::Bad),
        };
        page.say(tone, format!("{mark}{}", row.summary));
        page.command(&row.command);
    }
    Answer {
        outcome,
        judged: true,
        summary,
        pages: vec![page],
        data: vec![("plan", json!({"file": file, "hash": hash, "dryRun": dry, "checks": done}))],
        ..Answer::of("check")
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn dry(text: &str) -> Result<Answer> {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(FILE), text).unwrap();
        run(dir.path(), &Options::default().with("plan", FILE).with("dryRun", true), &|_| {})
    }

    #[test]
    fn a_plan_becomes_commands() {
        let answer = dry(
            r#"{"schema":1,"checks":[{"id":"a","kind":"resources","argv":["node","x.mjs"],"maxTime":"2s"},
            {"id":"b","kind":"guard","workload":"main","slowdown":0.1},{"id":"c","kind":"leaks","focus":"a.py::f","inputs":"i.json"}]}"#,
        );
        let answer = answer.unwrap();
        assert_eq!(answer.exit_code(), 0);
        let commands: Vec<_> =
            answer.data[0].1["checks"].as_array().unwrap().iter().map(|c| c["command"].as_str().unwrap()).collect();
        assert!(commands[0].starts_with("fast check --max-time 2s "), "{}", commands[0]);
        assert!(commands[0].ends_with(" node x.mjs"), "{}", commands[0]);
        assert_eq!(commands[1], "fast compare --base HEAD --max-slowdown 10 --workload main");
        assert!(commands[2].contains("--leaks"));
    }

    #[test]
    fn a_wrong_plan_says_where() {
        for (checks, said) in [
            (r#"[{"id":"a","kind":"size","artifact":"x"}]"#, "no longer measures file sizes"),
            (r#"[{"id":"a","kind":"resources","workload":"x"}]"#, "at least one limit"),
            (r#"[{"id":"a","kind":"resources","workload":"x","argv":["y"],"maxTime":"1s"}]"#, "exactly one"),
            (r#"[{"id":"a","kind":"leaks","runs":5}]"#, "leaks does not take --runs"),
            ("[]", "1 to 64 checks"),
        ] {
            let error = dry(&format!(r#"{{"schema":1,"checks":{checks}}}"#)).unwrap_err().to_string();
            assert!(error.contains(said), "{error}");
        }
    }
}
