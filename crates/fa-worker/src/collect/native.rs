//! A Windows program that is already built, with its symbol file (`.pdb`) beside it: it runs as it
//! is and is sampled from outside.

#[cfg(windows)]
use anyhow::{Result, ensure};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use super::{Seen, blood, by_line, hottest, inside, spent};

/// How many functions of someone else's code a note names.
const NAMED: usize = 5;

/// Fewer samples than this cannot rank functions.
const ENOUGH: u64 = 20;
/// A short program is run again until this many samples are there, or one of the two limits.
const GOOD: u64 = 300;
const RUNS: u32 = 8;
const LONG: Duration = Duration::from_secs(20);

/// The program a workload starts, when its symbol file lies beside it.
pub fn program(program: &str, folder: &Path) -> Option<PathBuf> {
    let mut path = folder.join(program);
    if path.extension().is_none() {
        path.set_extension("exe");
    }
    (path.is_file() && path.with_extension("pdb").is_file()).then_some(path)
}

/// `clean` puts the project back to where a run starts from.
#[cfg(windows)]
pub fn profile(
    start: &fa_sys::proc::Command,
    program: &Path,
    root: &Path,
    measured: f64,
    clean: impl Fn() -> Result<()>,
) -> Result<Value> {
    let started = std::time::Instant::now();
    let mut visibility = Visibility::default();
    let (mut all, mut places, mut runs, mut wall) = (Seen::default(), HashMap::new(), 0u32, 0.0);
    while runs == 0 || (all.samples < GOOD && runs < RUNS && started.elapsed() < LONG) {
        clean()?;
        let (run, stacks) = fa_sys::sample::run(start, program, None)?;
        ensure!(run.success(), "the profiling run failed. {}", run.failure_summary(6));
        visibility.observe(stacks.thread_cycles, run.processes, run.sample.cpu_s, run.sample.wall_s);
        for (known, more) in [(&mut all.stacks, stacks.counts), (&mut all.waits, stacks.waits)] {
            for (stack, count) in more {
                *known.entry(stack).or_default() += count;
            }
        }
        places.extend(stacks.places);
        for (frame, lines) in stacks.lines {
            let known = all.lines.entry(frame).or_default();
            for (place, count) in lines {
                *known.entry(place).or_default() += count;
            }
        }
        for (stack, count) in stacks.asked {
            *all.asked.entry(stack).or_default() += count;
        }
        all.samples += stacks.samples;
        wall += run.sample.wall_s;
        runs += 1;
    }
    ensure!(
        all.samples >= ENOUGH,
        "only {} samples taken, too few to tell functions apart. Give the workload more to do",
        all.samples
    );
    let took = wall / f64::from(runs);
    let mut answer = answer(&all, &places, root, took);
    if let (Some(note), Some(notes)) = (shorter(took, measured), answer["notes"].as_array_mut()) {
        notes.push(json!(note));
    }
    if let (Some(note), Some(notes)) = (visibility.note(), answer["notes"].as_array_mut()) {
        // Compact diagnoses keep only the first two notes.
        notes.insert(0, json!(note));
    }
    Ok(answer)
}

/// A large gap is one-sided evidence: a small one cannot prove that the stacks are representative.
/// Compare counters separately from elapsed time. The job's CPU time is comparable only for a
/// single process. Ignore runs with very little CPU work, even if a large fraction went unseen.
#[derive(Default)]
struct Visibility {
    checked: u64,
    total: u64,
    cpu: f64,
    wall: f64,
    unknown: bool,
}

impl Visibility {
    fn observe(&mut self, cycles: Option<(u64, u64)>, processes: Option<u32>, cpu: Option<f64>, wall: f64) {
        let (Some((checked, total)), Some(1), Some(cpu)) = (cycles, processes, cpu) else {
            self.unknown = true;
            return;
        };
        if total == 0 || checked > total || !cpu.is_finite() || cpu < 0.0 || !wall.is_finite() || wall <= 0.0 {
            self.unknown = true;
            return;
        }
        self.checked = self.checked.saturating_add(checked);
        self.total = self.total.saturating_add(total);
        self.cpu += cpu;
        self.wall += wall;
    }

    fn note(&self) -> Option<String> {
        if self.unknown || self.total == 0 || self.cpu < 0.1 || self.cpu < self.wall * 0.1 {
            return None;
        }
        let fraction = self.checked as f64 / self.total as f64;
        (fraction < 0.7).then(|| format!(
            "Only {:.0}% of process CPU cycles fell between thread readings ending in a busy stack. Short-lived threads or startup may be missed. Check idle time and hot functions with task timers.",
            fraction * 100.0
        ))
    }
}

/// What to say when the profile saw a much shorter run than the timed one.
pub(super) fn shorter(took: f64, measured: f64) -> Option<String> {
    (took * 3.0 < measured).then(|| {
        format!(
            "The timed run took {:.0} ms and the profiled ones {:.0} ms. The first start of a program can be slow, or it found its earlier work saved. In the second case list the files it leaves in `outputs`, or a `reset` command, in fast.toml.",
            measured * 1000.0,
            took * 1000.0
        )
    })
}

/// The functions whose source is in the project. When there are none, the notes name where the time
/// went all the same.
pub(super) fn answer(seen: &Seen, places: &HashMap<String, (String, u32)>, root: &Path, seconds: f64) -> Value {
    let declared = blood::declared(root, seen);
    let mut rows = blood::rows(seen, &declared, root, seconds);
    let all = seen.total() as f64;
    let own = if rows.is_empty() { sources(places, root) } else { HashMap::new() };
    if rows.is_empty() {
        let at = by_line(&seen.lines, root, |frame| {
            own.get(frame).map(|row| (row.id.as_str(), row.file.as_str(), row.line, row.end_line))
        });
        let by_id: HashMap<&str, &Own> = own.values().map(|row| (row.id.as_str(), row)).collect();
        for (id, (mine, total)) in spent(seen, |frame| own.get(frame).map(|row| row.id.as_str())) {
            let Some(row) = by_id.get(id) else { continue };
            let (mine, total) = (mine as f64 / all, total as f64 / all);
            rows.push((
                id,
                json!({"file":row.file,"name":row.name,"line":row.line,
                    "self":mine * seconds,"total":total * seconds,"share":mine,
                    "lines":at.get(id).map(|lines| hottest(lines, total * all, all))}),
            ));
        }
    }
    let mut notes = Vec::new();
    if rows.is_empty() {
        let mut ends: HashMap<&str, u64> = HashMap::new();
        for (stack, count) in seen.all() {
            let name = stack.last().map_or("", |frame| blood::written(frame));
            *ends.entry(if name.is_empty() { "code without a name" } else { name }).or_default() += count;
        }
        let mut ends: Vec<_> = ends.into_iter().collect();
        ends.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
        let list: Vec<String> = ends
            .iter()
            .take(NAMED)
            .map(|(name, count)| format!("{name} {:.0}%", *count as f64 * 100.0 / all))
            .collect();
        notes.push(format!(
            "The time goes to functions whose source is not in this project: {}. Scan from the folder that holds it to edit them.",
            list.join(", ")
        ));
    }
    let resolve = |frame: &str| own.get(frame).map(|row| row.id.as_str()).or_else(|| blood::known(frame, &declared));
    let library = |frame: &str| places.get(frame).and_then(|(file, _)| package(file));
    let mut answer = super::answer(seen, rows, resolve, library, seconds);
    answer["notes"] = json!(notes);
    answer["waits"] = json!(super::asked::waits(seen, seconds, |frame| {
        let row = own.get(frame)?;
        Some((row.file.clone(), row.name.clone(), row.line))
    }));
    answer
}

/// The package a source file was built from, where its path tells: Cargo keeps the source of
/// `regex-automata` under `registry/src/<index>/regex-automata-0.4.9/`, and vcpkg and Conan theirs alike.
fn package(file: &str) -> Option<String> {
    let parts: Vec<&str> = file.split(['/', '\\']).collect();
    let after = |names: &[&str], skip: usize| {
        let at = parts.windows(names.len()).position(|part| part == names)?;
        parts.get(at + names.len() + skip).filter(|_| at + names.len() + skip + 1 < parts.len())
    };
    let folder = after(&["registry", "src"], 1).or_else(|| after(&["git", "checkouts"], 0))?;
    // The version, or the hash of a checkout, follows the last dash that a digit or a hash comes after.
    let cut = folder.match_indices('-').find(|(at, _)| folder[at + 1..].starts_with(|c: char| c.is_ascii_digit()));
    let name = cut.map_or_else(|| folder.rsplit_once('-').map_or(*folder, |(name, _)| name), |(at, _)| &folder[..at]);
    (!name.is_empty()).then(|| name.to_owned())
}

/// A function of the project.
struct Own {
    /// The same for every form of a generic function and for the closures in it.
    id: String,
    file: String,
    name: String,
    line: u32,
    end_line: u32,
}

/// The project's function each frame stands for, found by its place in the source: a symbol file
/// writes names its own way.
fn sources(places: &HashMap<String, (String, u32)>, root: &Path) -> HashMap<String, Own> {
    let mut files: HashMap<&str, Option<(String, Vec<fa_core::graph::Symbol>)>> = HashMap::new();
    let mut found = HashMap::new();
    for (frame, (path, line)) in places {
        let file = files.entry(path).or_insert_with(|| {
            let file = inside(path, root)?;
            let symbols = fa_core::Language::from_path(&file)
                .and_then(|language| {
                    let text = std::fs::read(root.join(&file)).ok()?;
                    Some(fa_graph::index_file(&file, &String::from_utf8_lossy(&text), language).symbols)
                })
                .unwrap_or_default();
            Some((file, symbols))
        });
        let Some((file, symbols)) = file else { continue };
        // The innermost one, where a function holds another.
        let symbol = symbols
            .iter()
            .filter(|s| s.is_callable() && s.line <= *line && *line <= s.end_line)
            .max_by_key(|s| (s.line, std::cmp::Reverse(s.end_line)));
        let (name, line, end_line) =
            symbol.map_or_else(|| (short(frame), *line, *line), |s| (s.name.as_str(), s.line, s.end_line));
        let id = format!("{file}::{name}:{line}");
        found.insert(frame.clone(), Own { id, file: file.clone(), name: name.to_owned(), line, end_line });
    }
    found
}

/// The function's own name out of the one Rust puts in a symbol file: `image::impl$4::get<u8>` is `get`.
/// Other names stay whole.
fn short(frame: &str) -> &str {
    if !frame.contains('$') {
        return frame;
    }
    let path = frame.split('<').next().unwrap_or(frame);
    path.rsplit("::").find(|part| !part.is_empty() && !part.contains('$')).unwrap_or(frame)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    #[test]
    fn thread_cycles_warn_only_with_a_large_gap_and_enough_work() {
        let note = |cycles, processes, cpu, wall| {
            let mut view = Visibility::default();
            view.observe(cycles, processes, cpu, wall);
            view.note()
        };
        let warning = note(Some((32, 100)), Some(1), Some(0.3), 1.0).unwrap();
        assert!(warning.contains("32%") && warning.len() <= 220);
        assert!(note(Some((70, 100)), Some(1), Some(0.3), 1.0).is_none());
        assert!(note(Some((5, 100)), Some(1), Some(0.02), 0.1).is_none());
        assert!(note(Some((5, 100)), Some(1), Some(0.12), 2.0).is_none());
        assert!(note(Some((5, 100)), Some(2), Some(0.3), 1.0).is_none());
        assert!(note(Some((5, 100)), Some(1), None, 1.0).is_none());
        assert!(note(Some((105, 100)), Some(1), Some(0.3), 1.0).is_none());
        assert!(note(None, Some(1), Some(0.3), 1.0).is_none());
    }

    #[test]
    fn repeated_profiles_pool_cycles_and_need_complete_counters() {
        let mut view = Visibility::default();
        view.observe(Some((100, 100)), Some(1), Some(0.03), 0.1);
        view.observe(Some((200, 900)), Some(1), Some(0.21), 0.4);
        assert!(view.note().unwrap().contains("30%"));
        view.observe(None, Some(1), Some(0.3), 1.0);
        assert!(view.note().is_none());
    }

    fn seen(items: &[(&[&str], u64)]) -> Seen {
        let stacks: super::super::Stacks =
            items.iter().map(|(frames, n)| (frames.iter().map(|f| (*f).to_owned()).collect(), *n)).collect();
        Seen { samples: stacks.values().sum(), stacks, ..Seen::default() }
    }

    #[test]
    fn a_library_is_named_by_the_folder_of_its_source() {
        let at = |path: &str| package(&path.replace('/', "\\"));
        let home = "C:/me/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/";
        assert_eq!(at(&format!("{home}regex-automata-0.4.9/src/meta.rs")).as_deref(), Some("regex-automata"));
        assert_eq!(at(&format!("{home}libsqlite3-sys-0.30.1/sqlite3/sqlite3.c")).as_deref(), Some("libsqlite3-sys"));
        assert_eq!(package("/me/.cargo/git/checkouts/bstr-3f1a/9ab/src/lib.rs").as_deref(), Some("bstr"));
        assert_eq!(at("D:/shop/src/registry/src/main.rs"), None);
        assert_eq!(at("/rustc/ab12/library/core/src/str.rs"), None);
        let places = HashMap::from([
            ("find".to_owned(), (format!("{home}regex-1.11.0/src/lib.rs"), 1)),
            ("scan".to_owned(), (format!("{home}memchr-2.7.4/src/lib.rs"), 1)),
            ("run".to_owned(), ("/shop/src/a.c".to_owned(), 1)),
        ]);
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("src")).unwrap();
        std::fs::write(dir.path().join("src/a.c"), "").unwrap();
        let runs = [(&["run", "find", "scan"][..], 3), (&["run"], 1)];
        let got = answer(&seen(&runs), &places, dir.path(), 2.0);
        // The one the project called, with the ones that one uses.
        assert_eq!(got["libraries"].as_array().unwrap().len(), 1, "{got}");
        assert_eq!((&got["libraries"][0]["name"], &got["libraries"][0]["share"]), (&json!("regex"), &json!(0.75)));
        assert_eq!(got["libraries"][0]["callers"][0]["symbol"]["name"], "run");
    }

    #[test]
    fn a_program_needs_its_symbol_file() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("tool.exe"), "").unwrap();
        assert_eq!(program("tool", dir.path()), None);
        std::fs::write(dir.path().join("tool.pdb"), "").unwrap();
        assert_eq!(program("tool", dir.path()), Some(dir.path().join("tool.exe")));
        assert_eq!(program("./tool.exe", dir.path()), Some(dir.path().join("./tool.exe")));
    }

    #[test]
    fn time_goes_to_the_projects_functions_wherever_it_was_built() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("src")).unwrap();
        std::fs::write(dir.path().join("src/a.c"), "").unwrap();
        let places = HashMap::from([
            ("slow".to_owned(), ("D:\\old\\shop\\src\\a.c".to_owned(), 7)),
            ("memcpy".to_owned(), ("D:\\crt\\src\\memcpy.c".to_owned(), 1)),
        ]);
        let got = answer(&seen(&[(&["main", "slow", "memcpy"], 3), (&["main"], 1)]), &places, dir.path(), 2.0);
        let rows = got["functions"].as_array().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!((rows[0]["name"].as_str(), rows[0]["file"].as_str()), (Some("slow"), Some("src/a.c")));
        assert_eq!((rows[0]["line"].as_u64(), rows[0]["share"].as_f64()), (Some(7), Some(0.75)));
        assert!(got["notes"].as_array().unwrap().is_empty());
        assert_eq!((got["profileSeconds"].as_f64(), got["interval"].as_f64()), (Some(2.0), Some(0.5)));
    }

    #[test]
    fn frames_are_named_as_the_source_names_them() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("src")).unwrap();
        let source = "struct Shop;\nimpl Shop {\n    fn total<T>(&self, x: T) {\n        work(|| x)\n    }\n}\n";
        std::fs::write(dir.path().join("src/lib.rs"), source).unwrap();
        let own = dir.path().join("src\\lib.rs").to_string_lossy().into_owned();
        let places = HashMap::from([
            ("shop::impl$0::total<u32>".to_owned(), (own.clone(), 3)),
            ("shop::impl$0::total<u64>::closure$0".to_owned(), (own, 4)),
            ("serde::read".to_owned(), ("C:\\me\\.cargo\\registry\\src\\i\\serde-1\\src\\lib.rs".to_owned(), 3)),
        ]);
        let runs = [
            (&["shop::impl$0::total<u32>", "serde::read"][..], 1),
            (&["shop::impl$0::total<u64>::closure$0"], 1),
            (&["serde::read"], 2),
        ];
        let lib = "D:\\\\shop\\\\src\\\\lib.rs".replace("\\\\", "\\");
        let lines = HashMap::from([
            ("shop::impl$0::total<u32>".to_owned(), BTreeMap::from([((lib.clone(), 4), 1)])),
            // The second place is code of another function, put there by the compiler.
            ("shop::impl$0::total<u64>::closure$0".to_owned(), BTreeMap::from([((lib.clone(), 4), 1), ((lib, 60), 9)])),
        ]);
        let got = answer(&Seen { lines, ..seen(&runs) }, &places, dir.path(), 4.0);
        let rows = got["functions"].as_array().unwrap();
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!((rows[0]["name"].as_str(), rows[0]["line"].as_u64()), (Some("Shop::total"), Some(3)), "{rows:?}");
        assert_eq!(rows[0]["self"], 2.0);
        assert_eq!(rows[0]["lines"], json!([[4, 0.5]]), "both forms of the function add up");
        assert_eq!(short("image::buffer::impl$47::get_pixel<u8,a::B<c$> >::closure$0"), "get_pixel");
        assert_eq!(short("shop::slow"), "shop::slow");
    }

    #[test]
    fn calls_waits_and_spread_work_are_told() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.c"), "").unwrap();
        let at = |line| ("D:\\old\\a.c".to_owned(), line);
        let places = ["main", "all", "one", "two", "three"].into_iter().zip(1u32..).map(|(n, l)| (n.to_owned(), at(l)));
        let mut run = seen(&[
            (&["start", "main", "all", "one", "memcpy"], 30),
            // It calls itself: one call of it, however deep.
            (&["start", "main", "all", "two", "two", "all", "two"], 30),
            (&["start", "main", "all", "three"], 30),
        ]);
        run.waits.insert(vec!["main".to_owned(), "one".to_owned(), "NtReadFile".to_owned()], 10);
        let got = answer(&run, &places.collect(), dir.path(), 10.0);
        let rows = got["functions"].as_array().unwrap();
        let number = |name: &str| rows.iter().position(|row| row["name"] == name).unwrap();
        let row = |name: &str| &rows[number(name)];
        assert_eq!((row("one")["self"].as_f64(), row("one")["total"].as_f64()), (Some(4.0), Some(4.0)), "{rows:?}");
        // `main` only hands the work on. In `all` it spreads.
        assert!(row("all")["spans"] == true && row("main")["spans"].is_null(), "{rows:?}");
        let edge = |from: &str, to: &str| {
            let pair = |row: &&Value| row[0] == number(from) && row[1] == number(to);
            got["edges"].as_array().unwrap().iter().find(pair).map(|row| row[2].as_f64().unwrap())
        };
        assert_eq!((edge("main", "all"), edge("all", "two"), edge("main", "one")), (Some(9.0), Some(3.0), Some(1.0)));
        assert_eq!(edge("one", "main"), None);
        let outside: Vec<&str> = got["outside"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
        assert_eq!(outside, ["memcpy", "NtReadFile", "(idle)"]);
        let spent: f64 = got["stacks"].as_array().unwrap().iter().filter_map(|row| row[1].as_f64()).sum();
        assert!((spent - 10.0).abs() < 1e-9, "{got}");
    }

    #[test]
    fn a_much_shorter_profile_is_told() {
        assert_eq!(shorter(0.5, 0.6), None);
        assert!(shorter(0.1, 0.6).unwrap().contains("600 ms and the profiled ones 100 ms"));
    }

    #[test]
    fn a_program_of_someone_else_still_says_where_its_time_goes() {
        let dir = tempfile::tempdir().unwrap();
        let got = answer(
            &seen(&[(&["main", "blood$pkg_shop.total$1f"], 3), (&["main", ""], 1)]),
            &HashMap::new(),
            dir.path(),
            1.0,
        );
        assert!(got["functions"].as_array().unwrap().is_empty());
        let note = got["notes"][0].as_str().unwrap();
        assert!(note.contains("pkg_shop.total 75%, code without a name 25%"), "{note}");
    }
}
