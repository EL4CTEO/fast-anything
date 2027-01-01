//! `compare`: two saved runs, two versions of the project, or the commit between them that slowed it.

use anyhow::{Context as _, Result};
use serde_json::{Value, json};

use crate::answer::{Action, Answer, Outcome};
use crate::check::revisions::{self, short};
use crate::check::versions::{Allowed, Block, Compared, Job, State, compare, signed};
use crate::cli::options::{Options, WORKLOAD};
use crate::engine::{Engine, selected};
use crate::problems::Problem;
use crate::project::Execution;
use crate::show::page::{Page, Row, Tone};
use crate::store::lock::Writer;
use crate::words::{list, percent_1, plural};
use crate::{check::runs, service};

impl Engine<'_> {
    pub fn compare(&self, options: &Options) -> Result<Answer> {
        if !options.any(&["base", "head", "findCommit"]) {
            return match options.beyond(&["before", "after", "force"]) {
                None => runs::answer(&self.vault, options),
                Some(field) => Err(Problem::input(format!(
                    "compare takes {} only with --base. Without it, compare reads saved runs.",
                    field.typed()
                ))),
            };
        }
        if options.any(&["before", "after", "force"]) {
            return Err(Problem::input("Compare saved runs or versions, not both."));
        }
        let search = options.has("findCommit");
        if search && !options.has("base") {
            return Err(Problem::input("Name a version that was still fast, with --base."));
        }
        if options.has("steps") && !search {
            return Err(Problem::input("Use --steps with --find-commit."));
        }
        let root = &self.vault.root;
        let scenario = options.text("scenario");
        let execution = match scenario {
            Some(_) if options.any(WORKLOAD) => {
                return Err(Problem::input("Choose a scenario or a command, not both."));
            }
            Some(file) => {
                let program = std::env::current_exe().context("Cannot find my own program.")?;
                let words = |key: &str| options.has(key).then(|| options.words(key));
                Execution {
                    argv: Some(service::argv(&program, file)),
                    test: words("test"),
                    build: words("build"),
                    ..Execution::default()
                }
            }
            None => selected(root, options, false)?,
        };
        let job = Job {
            root,
            config: std::fs::read_to_string(root.join("fast.toml")).unwrap_or_default(),
            execution,
            workload: options.text("workload").map(String::from),
            runs: options.whole("runs"),
            timeout: options.whole("timeout"),
            allowed: Allowed::read(options)?,
            same_is_pass: search,
        };
        let base = revisions::commit(root, options.text("base").unwrap_or("HEAD"))?;
        let _writer = Writer::take(self.vault.home()?)?;
        if search {
            return self.find_commit(&job, &base, options);
        }
        let head = options.text("head").map(|head| revisions::commit(root, head)).transpose()?;
        let found = compare(&self.vault, &job, &base, head.as_deref(), self.progress)?;
        let mut next = Vec::new();
        if found.state == State::Worse && head.is_none() && scenario.is_none() {
            next.push(Action::new("find", "See which function takes the time now", options.only(WORKLOAD)));
        }
        Ok(told(&found, &base, next))
    }

    /// Halves the history between a fast version and a slow one.
    fn find_commit(&self, job: &Job, base: &str, options: &Options) -> Result<Answer> {
        let tip = revisions::commit(job.root, options.text("head").unwrap_or("HEAD"))?;
        let chain = revisions::history(job.root, base, &tip)?;
        if chain.len() < 2 {
            return Err(Problem::input("--base and the later version are the same commit."));
        }
        let run = |later: &str| compare(&self.vault, job, base, Some(later), self.progress);
        let last = run(&tip)?;
        let worst = last.rows.iter().find(|row| row.state == State::Worse).map(|row| row.metric.clone());
        let Some(metric) = worst else {
            let mut answer = told(&last, base, Vec::new());
            if let Some(page) = answer.pages.first_mut() {
                page.say(
                    Tone::Plain,
                    match last.state {
                        State::Changed => {
                            "Speed is compared only while the result stays the same, so no commit can be searched for."
                        }
                        State::Unclear => {
                            "Without a clear answer for the later version, no commit can be searched for."
                        }
                        _ => "The later version is not over the limit, so there is no commit to search for.",
                    },
                );
            }
            return Ok(answer);
        };
        let mut probes = Vec::new();
        let steps = usize::try_from(options.whole("steps").unwrap_or(12)).unwrap_or(12);
        let found = revisions::search(chain.len(), steps, |at| {
            (self.progress)(&format!("Commit {at} of {}", chain.len() - 1));
            let one = run(&chain[at])?;
            let row = one.rows.iter().find(|row| row.metric == metric);
            let slow = match row.map(|row| row.state) {
                Some(State::Worse) => Some(true),
                Some(State::Pass) => Some(false),
                None if one.block == Some(Block::Unchanged) => Some(false),
                _ => None,
            };
            probes.push(
                json!({"commit": chain[at], "slow": slow, "change": row.map(|row| row.change), "reason": one.reason}),
            );
            Ok(slow)
        })?;
        let (good, bad) = (&chain[found.good], &chain[found.bad]);
        let mut answer = told(&last, base, Vec::new());
        let mut page = Page::new("");
        let files = revisions::changed(job.root, good, bad)?;
        let mut data = json!({"metric": metric, "good": good, "bad": bad, "files": files, "probes": probes});
        if found.bad - found.good == 1 {
            let subject = revisions::subject(job.root, bad)?;
            answer.summary = format!("Commit {} made it worse: {subject}", short(bad));
            data["commit"] = json!(bad);
            data["subject"] = json!(subject);
            page.verdict(Tone::Bad, &answer.summary);
        } else {
            let left = plural(found.bad - found.good, "commit");
            answer.summary = format!("It got worse between {} and {}, {left}.", short(good), short(bad));
            page.verdict(Tone::Warn, &answer.summary);
            let why = match found.stuck {
                Some(at) => format!(
                    "{} gave no clear answer: {}",
                    short(&chain[at]),
                    probes[probes.len() - 1]["reason"].as_str().unwrap_or_default()
                ),
                None => format!("Stopped after {}. Allow more with --steps.", plural(probes.len(), "step")),
            };
            page.say(Tone::Warn, why);
        }
        if !files.is_empty() {
            let shown: Vec<&String> = files.iter().take(8).collect();
            let more = if files.len() > 8 { format!(" and {} more", files.len() - 8) } else { String::new() };
            page.fact("Files", list(&shown) + &more);
        }
        page.say(
            Tone::Quiet,
            format!("{} measured between them. This assumes it got worse only once.", plural(probes.len(), "commit")),
        );
        page.head_of("The latest version", short(&tip));
        // Its verdict is told above. The table says by how much.
        let rest = answer.pages.remove(0).blocks.into_iter().skip(1);
        page.blocks.extend(rest);
        answer.pages = vec![page];
        answer.data.push(("search", data));
        Ok(answer)
    }
}

/// The rows of one comparison as a table.
pub fn table(page: &mut Page, compared: &Compared) {
    let row = |row: &crate::check::versions::Row| {
        let (tone, word) = match row.state {
            _ if row.limit.is_none() => (Tone::Quiet, ""),
            State::Worse => (Tone::Bad, "over"),
            State::Pass => (Tone::Good, "within"),
            _ => (Tone::Warn, "unclear"),
        };
        let limit = row.limit.map(|limit| format!("+{}", percent_1(limit))).unwrap_or_default();
        let read = row.before > 0.0;
        let show = |amount: f64| if read { row.unit.show(amount) } else { "–".into() };
        let change = if read { signed(row.change) } else { "–".into() };
        let name = crate::check::limits::label(&row.metric).to_string();
        Row::new([name, show(row.before), show(row.after), change, limit, word.into()]).tone(tone)
    };
    page.table(&["", "Before", "After", "Change", "Limit", ""], compared.rows.iter().map(row));
}

/// What was seen to be the same, in one line.
pub fn proven(compared: &Compared) -> String {
    let seen = &compared.observed;
    let mut facts: Vec<String> = Vec::new();
    if seen["stdout"] == "exact" {
        facts.push("the same output".into());
    }
    for (key, name) in [("files", "equal output file"), ("state", "equal state check")] {
        if let Some(n) = seen[key].as_u64().and_then(|n| usize::try_from(n).ok()).filter(|n| *n > 0) {
            facts.push(plural(n, name));
        }
    }
    if compared.checks.iter().any(|check| check == "test") {
        facts.push(match compared.tests["after"].as_u64() {
            Some(n) => format!("{n} tests passed"),
            None => "the tests passed".into(),
        });
    }
    crate::words::sentence(&list(&facts))
}

fn told(found: &Compared, base: &str, next: Vec<Action>) -> Answer {
    let first = found.rows.iter().find(|row| row.state == State::Worse);
    let (tone, outcome, summary) = match found.state {
        State::Pass => {
            // Better only when the whole range says so, by more than the earlier version differs from itself.
            let better = found.rows.iter().find(|row| row.limit.is_some() && row.high < 0.0 && row.change < -row.noise);
            let summary = better.map_or("Not slower than the limit allows.".into(), |row| {
                format!("Better: {} {}.", crate::check::limits::label(&row.metric), signed(row.change))
            });
            (Tone::Good, Outcome::Passed, summary)
        }
        State::Worse => {
            let row = first.or(found.rows.first());
            let what = row.map(|row| (crate::check::limits::label(&row.metric), signed(row.change)));
            (
                Tone::Bad,
                Outcome::Failed,
                what.map_or(String::new(), |(name, change)| format!("Worse: {name} {change}.")),
            )
        }
        State::Changed => (Tone::Bad, Outcome::Failed, "The two versions do not give the same result.".into()),
        State::Unclear => (Tone::Warn, Outcome::Unclear, "I cannot tell.".into()),
    };
    let mut page = Page::new("");
    page.verdict(tone, &summary);
    page.say(Tone::Plain, &found.reason);
    let later = found.candidate.as_str();
    page.fact_in(Tone::Quiet, "Versions", format!("{} → {}", short(base), short(later)));
    table(&mut page, found);
    if !found.rows.is_empty() {
        page.say(Tone::Quiet, format!("{}. {} of each version, in turns.", proven(found), plural(found.runs, "run")));
    }
    let mut data = found.json();
    data.insert("base".into(), Value::from(base));
    Answer {
        outcome,
        judged: true,
        summary: if found.state == State::Unclear { format!("{summary} {}", found.reason) } else { summary },
        pages: vec![page],
        data: vec![("compare", Value::Object(data))],
        next,
        ..Answer::of("compare")
    }
}
