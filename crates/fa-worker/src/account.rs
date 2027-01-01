//! Where all of a run's time went, so that the functions of a scan never pass for the whole of it.

use crate::children::{self, Children, Waits};
use fa_core::Profile;
use fa_core::profile::{FunctionStat, Origin};
use serde_json::{Value, json};
use std::collections::BTreeMap;

/// What a stack was busy with, told by the innermost frame that settles it. None for a thread that
/// waits for another one: the time is that other one's.
fn kind(stack: &[&FunctionStat]) -> Option<&'static str> {
    for f in stack.iter().rev() {
        match children::waits(f) {
            Some(Waits::Program | Waits::Loop) => return Some("idle"),
            Some(Waits::Thread) => return None,
            None => {}
        }
        let (file, name) = (f.symbol.file.as_str(), f.symbol.name.as_str());
        match f.origin {
            Origin::Project if name.starts_with("<module") || name == "(module)" => return Some("top-level"),
            Origin::Project => return Some("project"),
            _ if file.contains("importlib") || file.starts_with("node:internal/modules/") => return Some("loading"),
            _ => {}
        }
        match name {
            "(garbage collector)" => return Some("collector"),
            "(idle)" => return Some("idle"),
            _ => {}
        }
    }
    Some(if stack.iter().any(|f| matches!(f.origin, Origin::Library(_))) { "library" } else { "runtime" })
}

/// The parts of the run as shares of it, the largest first. What no sample saw is the time before
/// the program's first line and after its last: `outside`. Waiting for a program that is in the
/// profile itself is left out, because that program's own time is there.
pub fn of(p: &Profile, started: &Children) -> Vec<Value> {
    let mut seconds: BTreeMap<&str, f64> = BTreeMap::new();
    let mut files: BTreeMap<&str, f64> = BTreeMap::new();
    for stack in &p.stacks {
        let frames: Vec<&FunctionStat> = stack.frames.iter().filter_map(|&i| p.functions.get(i as usize)).collect();
        if let Some(kind) = kind(&frames).filter(|_| !frames.is_empty()) {
            *seconds.entry(kind).or_default() += stack.self_s;
            let file = frames.iter().rev().find(|f| kind == "top-level" && f.origin == Origin::Project);
            if let Some(f) = file {
                *files.entry(f.symbol.file.as_str()).or_default() += stack.self_s;
            }
        }
    }
    if let Some(idle) = seconds.get_mut("idle") {
        *idle = (*idle - started.told()).max(0.0);
    }
    let seen: f64 = seconds.values().sum();
    if seen <= 0.0 || p.wall() <= 0.0 {
        return Vec::new();
    }
    // Several threads or processes can work at once: then these are shares of all their work.
    let all = p.wall().max(seen);
    seconds.insert("outside", all - seen);
    let mut rows: Vec<(&str, f64)> = seconds.into_iter().filter(|(_, spent)| *spent >= all * 0.005).collect();
    rows.sort_by(|a, b| b.1.total_cmp(&a.1));
    let mut files: Vec<(&str, f64)> = files.into_iter().map(|(file, spent)| (file, spent / all)).collect();
    files.retain(|(_, share)| *share >= 0.02);
    files.sort_by(|a, b| b.1.total_cmp(&a.1));
    files.truncate(5);
    rows.into_iter()
        .map(|(kind, spent)| {
            let mut row = json!({"kind": kind, "share": spent / all});
            if kind == "top-level" {
                row["files"] = json!(files);
            }
            row
        })
        .collect()
}

/// The share of the run each library takes, the largest first, with the functions of the project that
/// ask for it. A library's time is its own and that of the runtime it uses, up to the next function of
/// the project: a callback counts for the project.
pub fn libraries(p: &Profile) -> Vec<Value> {
    /// The seconds of a library, and those each function that asks for it accounts for.
    type Spent<'a> = (f64, BTreeMap<String, (f64, &'a FunctionStat)>);
    let mut found: BTreeMap<&str, Spent> = BTreeMap::new();
    let mut seen = 0.0;
    for stack in &p.stacks {
        let frames = || stack.frames.iter().rev().filter_map(|&i| p.functions.get(i as usize));
        if frames().next().is_some_and(|f| children::waits(f).is_none()) {
            seen += stack.self_s;
        }
        let mut library = None;
        for f in frames() {
            match &f.origin {
                Origin::Library(name) => library = library.or(Some(name.as_str())),
                Origin::Project => {
                    if let Some(name) = library {
                        let row = found.entry(name).or_default();
                        row.0 += stack.self_s;
                        row.1.entry(f.symbol.id()).or_insert((0.0, f)).0 += stack.self_s;
                    }
                    library = None;
                    break;
                }
                Origin::Runtime => {}
            }
        }
        // Loaded or started without a function of the project.
        if let Some(name) = library {
            found.entry(name).or_default().0 += stack.self_s;
        }
    }
    let all = p.wall().max(seen);
    let mut rows: Vec<_> = found.into_iter().filter(|(_, (spent, _))| all > 0.0 && *spent >= all * 0.02).collect();
    rows.sort_by(|a, b| b.1.0.total_cmp(&a.1.0));
    rows.truncate(5);
    rows.into_iter()
        .map(|(name, (spent, callers))| {
            let mut callers: Vec<_> = callers.into_values().collect();
            callers.sort_by(|a, b| b.0.total_cmp(&a.0));
            callers.truncate(3);
            let callers: Vec<_> =
                callers.into_iter().map(|(s, f)| json!({"symbol": f.symbol, "share": s / all})).collect();
            json!({"name": name, "share": spent / all, "callers": callers})
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use fa_core::SymbolRef;
    use fa_core::profile::{RunSample, Stack};

    #[test]
    fn every_second_of_the_run_is_accounted_for() {
        let f = |file: &str, name: &str, origin| FunctionStat {
            symbol: SymbolRef::new(file, name, 1),
            origin,
            ..Default::default()
        };
        let stack = |frames: &[u32], self_s| Stack { frames: frames.to_vec(), self_s };
        let p = Profile {
            sample: RunSample { wall_s: 10.0, ..Default::default() },
            functions: vec![
                f("app.py", "<module>", Origin::Project),
                f("<frozen importlib._bootstrap>", "_find_and_load", Origin::Runtime),
                f("/site/numpy/__init__.py", "<module>", Origin::Library("numpy".into())),
                f("app.py", "work", Origin::Project),
                f("<v8>", "(garbage collector)", Origin::Runtime),
                f("/lib/threading.py", "run", Origin::Runtime),
                f("/lib/asyncio/base_events.py", "BaseEventLoop._run_once", Origin::Runtime),
                f("/lib/selectors.py", "SelectSelector.select", Origin::Runtime),
            ],
            stacks: vec![
                stack(&[0], 1.0),
                stack(&[0, 1, 2], 3.0),
                // The library a function calls is that function's time, also while a module loads.
                stack(&[0, 1, 3, 2], 2.0),
                stack(&[0, 3, 4], 0.5),
                stack(&[5, 2], 1.0),
                stack(&[5], 0.01),
                // A loop with nothing to run is no work of the code that started it.
                stack(&[0, 6, 7], 0.5),
            ],
            ..Default::default()
        };
        let rows = of(&p, &Children::default());
        let share = |kind: &str| rows.iter().find(|r| r["kind"] == kind).map_or(0.0, |r| r["share"].as_f64().unwrap());
        let near = |a: f64, b: f64| (a - b).abs() < 1e-9;
        assert_eq!(rows[0]["kind"], "loading");
        assert!(
            near(share("loading"), 0.3) && near(share("project"), 0.2) && near(share("top-level"), 0.1),
            "{rows:?}"
        );
        let top = rows.iter().find(|r| r["kind"] == "top-level").unwrap();
        assert_eq!(top["files"][0][0], "app.py", "{top}");
        assert!(
            near(share("collector"), 0.05)
                && near(share("library"), 0.1)
                && near(share("idle"), 0.05)
                && near(share("outside"), 0.199)
        );
        assert!(of(&Profile::default(), &Children::default()).is_empty());
    }

    #[test]
    fn waiting_for_a_program_in_the_profile_is_told_once() {
        let f = |file: &str, name: &str, origin| FunctionStat {
            symbol: SymbolRef::new(file, name, 1),
            origin,
            ..Default::default()
        };
        let op = |key: &str, total_s| fa_core::profile::IoGroup {
            kind: fa_core::profile::IoKind::Subprocess,
            key: key.into(),
            count: 1,
            total_s,
            ..Default::default()
        };
        let stack = |frames: &[u32], self_s| Stack { frames: frames.to_vec(), self_s };
        let p = Profile {
            sample: RunSample { wall_s: 10.0, ..Default::default() },
            functions: vec![
                f("build.mjs", "build", Origin::Project),
                f("node:internal/child_process", "spawnSync", Origin::Runtime),
                f("tools/gen.py", "render", Origin::Project),
                f("/lib/threading.py", "Thread.join", Origin::Runtime),
            ],
            // Six seconds for a Python program that was profiled, two for one that was not.
            stacks: vec![stack(&[0, 1], 8.0), stack(&[2], 5.0), stack(&[2, 3], 4.0)],
            io: vec![op("python x.py", 6.0), op("git status", 2.0)],
            ..Default::default()
        };
        let seen = ["python".to_owned()].into_iter().collect();
        let rows = of(&p, &Children::of(&p, seen, std::path::Path::new(".")));
        let share = |kind: &str| rows.iter().find(|r| r["kind"] == kind).map_or(0.0, |r| r["share"].as_f64().unwrap());
        assert!((share("project") - 0.5).abs() < 1e-9 && (share("idle") - 0.2).abs() < 1e-9, "{rows:?}");
    }

    #[test]
    fn a_library_is_named_with_the_function_that_asks_for_it() {
        let f = |file: &str, name: &str, origin| FunctionStat {
            symbol: SymbolRef::new(file, name, 1),
            origin,
            ..Default::default()
        };
        let stack = |frames: &[u32], self_s| Stack { frames: frames.to_vec(), self_s };
        let p = Profile {
            sample: RunSample { wall_s: 10.0, ..Default::default() },
            functions: vec![
                f("app.py", "main", Origin::Project),
                f("app.py", "read", Origin::Project),
                f("/site/tokens/__init__.py", "next", Origin::Library("tokens".into())),
                f("/lib/re.py", "match", Origin::Runtime),
                f("/site/rare/__init__.py", "f", Origin::Library("rare".into())),
            ],
            stacks: vec![
                stack(&[0, 1, 2], 2.0),
                stack(&[0, 1, 2, 3], 1.0),
                stack(&[0, 2], 0.5),
                // The library called back: that time is the project's.
                stack(&[0, 2, 1], 4.0),
                stack(&[0, 3], 1.0),
                stack(&[0, 4], 0.1),
            ],
            ..Default::default()
        };
        let rows = libraries(&p);
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(rows[0]["name"], "tokens");
        assert!((rows[0]["share"].as_f64().unwrap() - 0.35).abs() < 1e-9);
        assert_eq!(rows[0]["callers"][0]["symbol"]["name"], "read");
        assert_eq!(rows[0]["callers"].as_array().unwrap().len(), 2);
        assert!(libraries(&Profile::default()).is_empty());
    }
}
