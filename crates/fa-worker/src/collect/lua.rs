//! Lua: what its sampler saw on the clock of the script, and the waits that were timed from outside.

use anyhow::{Context, Result};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::io::Read;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

#[derive(Deserialize)]
struct Seen {
    functions: Vec<Function>,
    waits: Vec<Waited>,
    reads: Vec<FileRead>,
}

#[derive(Deserialize)]
struct Function {
    file: String,
    name: String,
    line: u32,
    #[serde(rename = "self")]
    own: f64,
    total: f64,
    lines: Vec<(u32, f64)>,
}

/// One wait: the functions on the stack by number, innermost first, each with its line.
#[derive(Deserialize)]
struct Waited {
    kind: String,
    what: Option<String>,
    on: Vec<(usize, u32)>,
}

/// Kind, program, function and line.
type Site<'a> = (&'a str, Option<&'a str>, usize, u32);

#[derive(Deserialize)]
struct FileRead {
    at: (usize, u32),
    seconds: f64,
    count: u64,
    distinct: u64,
}

/// Reads the marks as they are written until `ended`, and tells how long each wait took.
pub(super) fn timed(marks: &Path, ended: &AtomicBool) -> Vec<f64> {
    let (mut file, mut began, mut took) = (None, Instant::now(), Vec::new());
    loop {
        // looked at before reading, so that nothing written until then is missed
        let last = ended.load(Ordering::Acquire);
        if file.is_none() {
            file = std::fs::File::open(marks).ok();
        }
        let mut new = Vec::new();
        if let Some(file) = &mut file {
            file.read_to_end(&mut new).ok();
        }
        let now = Instant::now();
        for mark in new {
            if mark == b'b' {
                began = now;
            } else {
                took.push((now - began).as_secs_f64());
            }
        }
        if last {
            return took;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}

pub(super) fn rows(text: &str, took: &[f64]) -> Result<Value> {
    let Seen { mut functions, waits, reads } =
        serde_json::from_str(text).context("the Lua profiler wrote an incomplete result")?;
    let mut lines: Vec<BTreeMap<u32, f64>> = functions.iter().map(|f| f.lines.iter().copied().collect()).collect();
    let mut told: BTreeMap<Site, (f64, u64)> = BTreeMap::new();
    for (wait, seconds) in waits.iter().zip(took) {
        for (depth, &(function, line)) in wait.on.iter().enumerate() {
            let Some(f) = functions.get_mut(function) else { continue };
            f.total += seconds;
            *lines[function].entry(line).or_default() += seconds;
            if depth == 0 {
                f.own += seconds;
                let site = told.entry((&wait.kind, wait.what.as_deref(), function, line)).or_default();
                site.0 += seconds;
                site.1 += 1;
            }
        }
    }
    let wall = functions.iter().map(|f| f.own).sum::<f64>().max(1e-9);
    let named = |function: usize| (functions[function].file.as_str(), functions[function].name.as_str());
    let mut found: Vec<Value> = told
        .into_iter()
        .map(|((kind, what, function, line), (seconds, count))| {
            let (file, name) = named(function);
            json!({"kind":kind,"file":file,"name":name,"line":line,"seconds":seconds,"count":count,"what":what})
        })
        .collect();
    found.extend(reads.iter().filter(|read| read.at.0 < functions.len()).map(|read| {
        let (file, name) = named(read.at.0);
        json!({"kind":"read","file":file,"name":name,"line":read.at.1,"seconds":read.seconds,"count":read.count,
            "distinct":read.distinct})
    }));
    let rows: Vec<Value> = functions
        .iter()
        .zip(&lines)
        .filter(|(f, _)| f.total > 0.0)
        .map(|(f, lines)| {
            let total = f.total.min(wall);
            json!({"file":f.file,"name":f.name,"line":f.line,"self":f.own,"total":total,"share":f.own / wall,
                "lines":super::hottest(lines, total, wall)})
        })
        .collect();
    Ok(json!({ "functions": rows, "waits": found, "profileSeconds": wall }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wait_counts_for_the_function_and_its_callers() {
        let text = r#"{"functions":[{"file":"a.lua","name":"fetch","line":1,"self":0.1,"total":0.1,"lines":[[2,0.1]]},
            {"file":"a.lua","name":"<module>","line":1,"self":0.1,"total":0.2,"lines":[[9,0.2]]}],
            "waits":[{"kind":"sleep","what":null,"on":[[0,3],[1,9]]},{"kind":"sleep","what":null,"on":[[0,3],[1,9]]}],
            "reads":[{"at":[1,8],"seconds":0.05,"count":40,"distinct":1}]}"#;
        let got = rows(text, &[0.3, 0.5]).unwrap();
        let near = |value: &Value, want: f64| (value.as_f64().unwrap() - want).abs() < 1e-9;
        let (fetch, top) = (&got["functions"][0], &got["functions"][1]);
        assert!(near(&fetch["self"], 0.9) && near(&fetch["share"], 0.9) && near(&top["total"], 1.0), "{got}");
        assert_eq!(fetch["lines"][0][0], 3);
        let waits: Vec<fa_profiles::Wait> = serde_json::from_value(got["waits"].clone()).unwrap();
        assert_eq!((waits[0].name.as_str(), waits[0].line, waits[0].count), ("fetch", 3, Some(2)));
        assert_eq!((waits[1].count, waits[1].distinct), (Some(40), Some(1)));
    }

    #[test]
    fn marks_are_timed_while_they_are_written() {
        let dir = tempfile::tempdir().unwrap();
        let (path, ended) = (dir.path().join("marks"), AtomicBool::new(false));
        let took = std::thread::scope(|scope| {
            let reader = scope.spawn(|| timed(&path, &ended));
            std::fs::write(&path, "b").unwrap();
            std::thread::sleep(Duration::from_millis(80));
            std::fs::OpenOptions::new()
                .append(true)
                .open(&path)
                .and_then(|mut f| std::io::Write::write_all(&mut f, b"e"))
                .unwrap();
            ended.store(true, Ordering::Release);
            reader.join().unwrap()
        });
        assert!(took.len() == 1 && took[0] > 0.05, "{took:?}");
    }
}
