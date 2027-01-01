//! `fast report`: the saved runs as files to read offline or to share, and their stacks for other tools.

use std::path::{Path, PathBuf};

use anyhow::{Result, ensure};
use serde_json::{Value, json};

use crate::answer::{Answer, Outcome};
use crate::check::{Attempt, Same, Speed};
use crate::cli::command::shown;
use crate::cli::options::Options;
use crate::engine::Engine;
use crate::find::findings::explain;
use crate::problems::Problem;
use crate::show::page::{Page, Row, Tone};
use crate::store::session::Session;
use crate::words::{clean, seconds};
use crate::{
    show::{html, views},
    store::vault,
};

/// How many of the problems get their whole explanation.
const EXPLAINED: usize = 3;

/// A part of the report: a page, and the line that opens it when it starts closed or can be closed.
struct Part {
    fold: Option<(String, bool)>,
    page: Page,
}

pub fn report(engine: &Engine, options: &Options) -> Result<Answer> {
    if options.has("all") {
        ensure!(!options.any(&["session", "profile"]), Problem::input("--all takes no --session and no --profile."));
        return all(engine);
    }
    let session = engine.vault.load(options.text("session"))?;
    let dir = engine.vault.dir(&session.id)?;
    let mut answer = Answer { session: Some(session.id.clone()), ..Answer::of("report") };
    if let Some(format) = options.text("profile") {
        answer.files.push(("profile", slashed(&export(&session, &dir, format)?)));
        answer.summary = "The stacks are written.".into();
        return Ok(answer);
    }
    let (parts, flame) = run(engine, &session, EXPLAINED)?;
    let body = body(&parts) + &html::flame(&flame);
    write(&mut answer, &dir, &name(&engine.vault.root), &body, &parts)?;
    Ok(answer)
}

fn name(root: &Path) -> String {
    root.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default()
}

fn slashed(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// Both files, each one whole or not at all, in a folder that only its owner opens.
fn write(answer: &mut Answer, dir: &Path, project: &str, body: &str, parts: &[Part]) -> Result<()> {
    vault::private_dir(dir)?;
    let markdown: String = parts.iter().map(|part| part.page.markdown()).collect();
    let files = [
        ("report", dir.join("report.html"), html::document(project, body)),
        ("markdown", dir.join("report.md"), format!("# {} · Fast Anything\n{markdown}", clean(project))),
    ];
    for (what, path, text) in files {
        fa_sys::fs::write_atomic(&path, text.as_bytes())?;
        answer.files.push((what, slashed(&path)));
    }
    answer.summary = "The report is written.".into();
    Ok(())
}

fn body(parts: &[Part]) -> String {
    let part = |part: &Part| match &part.fold {
        Some((summary, open)) => html::fold(summary, *open, &html::blocks(&part.page.blocks)),
        None => html::blocks(&part.page.blocks),
    };
    parts.iter().map(part).collect()
}

fn last_check(session: &Session) -> Option<Attempt> {
    session.attempts.iter().rev().find_map(|attempt| serde_json::from_value(attempt.clone()).ok())
}

type Flame = Vec<(Vec<String>, f64)>;

/// One run: the answer first, its problems, the first ones explained and the last check.
fn run(engine: &Engine, session: &Session, explained: usize) -> Result<(Vec<Part>, Flame)> {
    let mut answer = engine.found(session)?;
    answer.next.clear();
    let check = last_check(session);
    let mut top = Page::new("");
    match &check {
        Some(attempt) => {
            let v = &attempt.verdict;
            let tone = match (v.ok, v.result, v.speed) {
                (true, ..) => Tone::Good,
                (_, Same::Changed, _) | (_, _, Speed::Slower | Speed::NotFaster) => Tone::Bad,
                _ => Tone::Warn,
            };
            top.verdict(tone, format!("Last check: {}", v.headline));
        }
        None => {
            let tone = if answer.outcome == Outcome::Found { Tone::Strong } else { Tone::Good };
            top.verdict(tone, &answer.summary);
        }
    }
    top.say(Tone::Quiet, format!("{} · run {}", session.created.chars().take(10).collect::<String>(), session.id));
    top.blocks.extend(views::page(&answer, "", true, false).blocks);
    let mut parts = vec![Part { fold: None, page: top }];

    if let (Some(scan), Some(mut found)) = (&answer.scan, answer.found.take()) {
        found.port = None;
        let many = found.findings.len().min(explained);
        if many > 0 {
            let mut head = Page::new("");
            head.head("Explained");
            parts.push(Part { fold: None, page: head });
        }
        for at in 0..many {
            let mut explanation = explain(scan, &found, Some(&(at + 1).to_string()))?;
            explanation.others.clear();
            let finding = &found.findings[at];
            let summary = format!("{}. {}", finding.number, finding.title);
            let one = Answer { explanation: Some(explanation), found: Some(found.clone()), ..Answer::of("explain") };
            let mut page = views::page(&one, "", true, false);
            // The line that opens it says the title already.
            page.blocks.remove(0);
            parts.push(Part { fold: Some((summary, at == 0)), page });
        }
    }
    if let Some(attempt) = check {
        let one = Answer { check: Some(attempt), ..Answer::of("check") };
        let mut page = Page::new("");
        page.head("Last check");
        // The first screen gave the headline in large letters.
        page.blocks.extend(views::page(&one, "", true, false).blocks.into_iter().skip(1));
        parts.push(Part { fold: None, page });
    }
    let flame = answer.scan.map(|scan| scan.flame).unwrap_or_default();
    Ok((parts, flame))
}

/// Every saved run of the project on one page, the newest first.
fn all(engine: &Engine) -> Result<Answer> {
    // Says that there is none yet in the words every command uses.
    engine.vault.load(None)?;
    let mut rows = Vec::new();
    let mut runs = Vec::new();
    let mut damaged = 0;
    for id in engine.vault.list()? {
        let loaded = engine.vault.load(Some(&id)).and_then(|session| Ok((run(engine, &session, 0)?.0, session)));
        let Ok((parts, session)) = loaded else {
            damaged += 1;
            continue;
        };
        let command = shown(session.scan["command"].as_str().unwrap_or_default());
        let date = session.created.chars().take(16).collect::<String>().replace('T', " ");
        let time = seconds(session.scan["seconds"].as_f64().unwrap_or_default());
        let check = last_check(&session).map_or("Not checked".into(), |attempt| attempt.verdict.headline);
        rows.push(Row::new([date.clone(), command.clone(), time.clone(), check]));
        // The runs are closed, so that the table is what is seen first.
        let mut page = Page::new("");
        page.blocks.extend(parts.into_iter().flat_map(|part| part.page.blocks));
        runs.push(Part { fold: Some((format!("{date} · {command} · {time}"), false)), page });
    }
    let mut top = Page::new("");
    top.verdict(Tone::Strong, crate::words::plural(rows.len(), "saved run"));
    top.table(&["When (UTC)", "Command", "Took", "Last check"], rows);
    if damaged > 0 {
        top.say(Tone::Warn, format!("{} could not be read.", crate::words::plural(damaged, "run")));
    }
    runs.insert(0, Part { fold: None, page: top });
    let mut answer = Answer::of("report");
    write(&mut answer, engine.vault.home()?, &name(&engine.vault.root), &body(&runs), &runs)?;
    Ok(answer)
}

/// Each stack once, with its seconds. `;` separates frames and a line break ends a stack in the folded
/// format, so a name can hold neither.
fn stacks(flame: &[(Vec<String>, f64)]) -> Vec<(Vec<String>, f64)> {
    let mut at = std::collections::HashMap::<String, usize>::new();
    let mut rows: Vec<(Vec<String>, f64)> = Vec::new();
    for (names, time) in flame {
        if names.is_empty() || !(time.is_finite() && *time > 0.0) {
            continue;
        }
        let frame = |name: &String| {
            let name = clean(name).replace([';', '\n', '\u{2028}', '\u{2029}'], ":").trim().to_string();
            if name.is_empty() { "(unknown)".into() } else { name }
        };
        let frames: Vec<String> = names.iter().map(frame).collect();
        match at.entry(frames.join(";")) {
            std::collections::hash_map::Entry::Occupied(known) => rows[*known.get()].1 += time,
            std::collections::hash_map::Entry::Vacant(new) => {
                new.insert(rows.len());
                rows.push((frames, *time));
            }
        }
    }
    rows
}

/// Collapsed stacks, `root;caller;leaf count`. Flame graph tools expect whole counts: microseconds.
fn folded(stacks: &[(Vec<String>, f64)]) -> String {
    let line = |(frames, time): &(Vec<String>, f64)| {
        let count = (time * 1e6).round();
        (count > 0.0).then(|| format!("{} {count:.0}\n", frames.join(";")))
    };
    stacks.iter().filter_map(line).collect()
}

/// The file format of speedscope with one sampled profile.
fn speedscope(stacks: &[(Vec<String>, f64)], name: &str) -> Value {
    let mut index = std::collections::HashMap::new();
    let mut frames = Vec::new();
    let samples: Vec<Vec<usize>> = stacks
        .iter()
        .map(|(names, _)| {
            let at = |frame: &String| {
                *index.entry(frame.clone()).or_insert_with(|| {
                    frames.push(json!({"name": frame}));
                    frames.len() - 1
                })
            };
            names.iter().map(at).collect()
        })
        .collect();
    let weights: Vec<f64> = stacks.iter().map(|(_, time)| *time).collect();
    let profile = json!({"type": "sampled", "name": name, "unit": "seconds", "startValue": 0,
        "endValue": weights.iter().sum::<f64>(), "samples": samples, "weights": weights});
    json!({"$schema": "https://www.speedscope.app/file-format-schema.json", "exporter": "fast-anything",
        "name": name, "activeProfileIndex": 0, "shared": {"frames": frames}, "profiles": [profile]})
}

fn export(session: &Session, dir: &Path, format: &str) -> Result<PathBuf> {
    let scan = crate::engine::read(session)?;
    let rows = stacks(&scan.flame);
    let (file, text) = match format {
        "folded" => ("profile.folded", folded(&rows)),
        _ if rows.is_empty() => ("", String::new()),
        _ => ("profile.speedscope.json", speedscope(&rows, &scan.command).to_string()),
    };
    ensure!(!text.is_empty(), "Nothing to export. The scan in {} saved no stack samples.", session.id);
    let path = dir.join(file);
    fa_sys::fs::write_atomic(&path, text.as_bytes())?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stacks_are_merged_and_cannot_break_their_line() {
        let flame = [
            (vec!["main".to_string(), "a;b\nc".into()], 0.5),
            (vec!["main".into(), "a:b:c".into()], 0.25),
            (vec!["tiny".into()], 1e-9),
            (vec![], 1.0),
        ];
        let rows = stacks(&flame);
        assert_eq!(folded(&rows), "main;a:b:c 750000\n");
        let out = speedscope(&rows, "x");
        assert_eq!(out["profiles"][0]["samples"], json!([[0, 1], [2]]));
        assert_eq!(out["shared"]["frames"][1]["name"], "a:b:c");
    }
}
