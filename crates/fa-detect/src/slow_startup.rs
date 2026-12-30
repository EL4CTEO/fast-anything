//! `slow-startup`: the run spends a large part of its time loading libraries before any work starts.

use crate::ctx::{ev, finish, make_id, num, pct, place, secs, share};
use fa_core::finding::{Estimate, Finding, FindingStatus, Level, PlayKind};
use fa_core::graph::SmellKind;
use fa_core::profile::{ImportStat, Origin, Profile};
use fa_core::short_hash;
use fa_core::traits::{DetectInput, Detector};
use std::collections::{BTreeMap, HashMap, HashSet};

/// Loading libraries must take at least this share of the run to matter.
pub const MIN_IMPORT_SHARE: f64 = 0.15;
/// ... and at least this many seconds: a share of a very short run is only noise.
pub const MIN_IMPORT_SECONDS: f64 = 0.2;
/// The most imports named in one finding.
pub const MAX_LISTED: usize = 5;
/// Deferring an import saves its load time only when the code never needs it on the usual path.
/// This part of the marked libraries' time is the least we promise.
pub const SURE_PART: f64 = 0.3;
/// When no import is marked as needed only by rarely-run code, the most we allow is this part of
/// the listed time (some code may still be deferred after a closer look).
pub const UNMARKED_PART: f64 = 0.3;

/// An import line has to take at least this part of the run to be worth moving.
pub const MIN_LINE_SHARE: f64 = 0.01;

/// Finds start-up time spent on libraries.
#[derive(Debug, Clone, Copy, Default)]
pub struct SlowStartup;

fn separator(c: char) -> bool {
    c == '.' || c == '/'
}

/// `pandas` and `pandas.core.frame` are the same import for our purposes; so are `lodash` and `lodash/fp`.
fn nested(a: &str, b: &str) -> bool {
    let under = |inner: &str, outer: &str| {
        inner.strip_prefix(outer).is_some_and(|rest| rest.chars().next().is_some_and(separator))
    };
    a == b || under(a, b) || under(b, a)
}

fn root(module: &str) -> &str {
    module.split(separator).find(|s| !s.is_empty()).unwrap_or(module)
}

/// The heaviest imports that do not contain each other, most expensive first.
fn listed(imports: &[ImportStat]) -> Vec<&ImportStat> {
    let mut by_cost: Vec<&ImportStat> = imports.iter().filter(|i| i.total_s > 0.0).collect();
    by_cost.sort_by(|a, b| b.total_s.total_cmp(&a.total_s));
    let mut out: Vec<&ImportStat> = Vec::new();
    for i in by_cost {
        if out.len() == MAX_LISTED {
            break;
        }
        if !out.iter().any(|o| nested(&o.module, &i.module)) {
            out.push(i);
        }
    }
    out
}

/// The project files this run loaded code from: a line in any other file loaded nothing.
fn files_that_ran(p: &Profile) -> HashSet<&str> {
    let modules = p.imports.iter().filter(|i| i.origin == Origin::Project).filter_map(|i| i.file.as_deref());
    let sampled = p.functions.iter().filter(|f| f.origin == Origin::Project).map(|f| f.symbol.file.as_str());
    let importing = p.imports.iter().filter_map(|i| i.site_file.as_deref());
    modules.chain(sampled).chain(importing).collect()
}

/// The top-level import lines in the project files that ran that load `module`, and whether each is
/// marked as needed only by rarely-run code.
fn import_lines(input: &DetectInput<'_>, ran: &HashSet<&str>, module: &str) -> Vec<(String, u32, bool)> {
    let mut out = Vec::new();
    for file in input.graph.files.iter().filter(|f| ran.contains(f.path.as_str())) {
        for imp in file.imports.iter().filter(|i| i.top_level && nested(&i.module, module)) {
            let marked = file.symbols.iter().flat_map(|s| s.smells.iter()).any(|s| {
                s.kind == SmellKind::HeavyTopLevelImport && (s.line == imp.line || s.detail.contains(root(module)))
            });
            out.push((file.path.clone(), imp.line, marked));
        }
    }
    out
}

type Place<'p> = (&'p str, u32);

/// One import line of the project that could wait, and what it loaded in this run.
struct Line<'p> {
    at: Place<'p>,
    /// The heaviest module the line itself names.
    module: &'p str,
    /// The time of everything it loaded, less what another line would load instead.
    seconds: f64,
    /// Another line that ran also names one of these modules, so both have to wait.
    also: Option<Place<'p>>,
}

/// Which line of which project file loaded what.
struct Loads<'p> {
    /// The modules each line loaded itself, by line.
    by_line: BTreeMap<Place<'p>, Vec<&'p ImportStat>>,
    /// The line that loaded each project file.
    loader: HashMap<&'p str, Place<'p>>,
    /// The top-level lines, in files that ran, that name a module (or the project file it is).
    asked: HashMap<String, Vec<Place<'p>>>,
}

impl<'p> Loads<'p> {
    fn new(input: &DetectInput<'p>, ran: &HashSet<&str>) -> Loads<'p> {
        let mut loads = Loads { by_line: BTreeMap::new(), loader: HashMap::new(), asked: HashMap::new() };
        for import in &input.profile.imports {
            if let (Some(file), Some(line)) = (import.site_file.as_deref(), import.site_line) {
                loads.by_line.entry((file, line)).or_default().push(import);
                if let Some(own) = import.file.as_deref() {
                    loads.loader.insert(own, (file, line));
                }
            }
        }
        for file in input.graph.files.iter().filter(|f| ran.contains(f.path.as_str())) {
            for i in file.imports.iter().filter(|i| i.top_level) {
                let inside = i.names.iter().map(|n| format!("{}.{}", i.module, n.split(" as ").next().unwrap_or(n)));
                let names: Vec<String> = match &i.resolved {
                    Some(own) => vec![own.clone()],
                    None => std::iter::once(i.module.clone()).chain(inside).collect(),
                };
                for name in names {
                    loads.asked.entry(name).or_default().push((file.path.as_str(), i.line));
                }
            }
        }
        loads
    }

    /// The lines above `file` that led to it being loaded, nearest first.
    fn above(&self, file: &str) -> Vec<Place<'p>> {
        let mut out: Vec<Place<'p>> = Vec::new();
        let mut next = self.loader.get(file);
        while let Some(&up) = next.filter(|up| !out.contains(up)) {
            out.push(up);
            next = self.loader.get(up.0);
        }
        out
    }

    /// A line that names `module` and runs even when `line` waits.
    fn elsewhere(&self, module: &ImportStat, line: Place<'p>) -> Option<Place<'p>> {
        let name = module.file.as_deref().unwrap_or(&module.module);
        let others = self.asked.get(name)?;
        others.iter().copied().find(|other| *other != line && !self.above(other.0).contains(&line))
    }

    /// The seconds that waiting with `line` saves on what the line `from` loaded.
    fn saved(&self, from: Place<'p>, line: Place<'p>) -> f64 {
        let modules = self.by_line.get(&from).map(Vec::as_slice).unwrap_or_default();
        modules.iter().map(|m| self.saved_on(m, line)).sum()
    }

    fn saved_on(&self, module: &'p ImportStat, line: Place<'p>) -> f64 {
        // The line itself always waits; whatever is behind it stays when something else needs it.
        let Some(own) = module.file.as_deref() else { return module.total_s };
        let mut kept = 0.0;
        for m in self.by_line.range((own, 0)..=(own, u32::MAX)).flat_map(|(_, modules)| modules) {
            kept += match self.elsewhere(m, line) {
                Some(_) => m.total_s,
                None => m.total_s - self.saved_on(m, line),
            };
        }
        (module.total_s - kept).max(0.0)
    }
}

/// The import lines that could wait until a function needs them, the ones that save most first. A line
/// that only ran because of another one in the list is left out: its time is already in that one.
fn deferrable<'p>(input: &DetectInput<'p>, ran: &HashSet<&str>) -> Vec<Line<'p>> {
    let loads = Loads::new(input, ran);
    let can_wait = |&&(file, line): &&Place<'_>| {
        let mut at = input.graph.files.iter().filter(|f| f.path == file).flat_map(|f| &f.imports);
        at.any(|i| i.top_level && i.deferrable && i.line == line)
    };
    let lines: HashSet<Place<'_>> = loads.by_line.keys().filter(can_wait).copied().collect();
    let mut out = Vec::new();
    for (&at, modules) in loads.by_line.iter().filter(|(at, _)| lines.contains(*at)) {
        if loads.above(at.0).iter().any(|up| lines.contains(up)) {
            continue;
        }
        let Some(heaviest) = modules.iter().max_by(|a, b| a.total_s.total_cmp(&b.total_s)) else { continue };
        let also = modules.iter().find_map(|m| loads.elsewhere(m, at));
        let seconds = loads.saved(at, at);
        if share(input, seconds) >= MIN_LINE_SHARE {
            out.push(Line { at, module: &heaviest.module, seconds, also });
        }
    }
    out.sort_by(|a, b| b.seconds.total_cmp(&a.seconds));
    out.truncate(MAX_LISTED);
    out
}

impl Detector for SlowStartup {
    fn id(&self) -> &'static str {
        "slow-startup"
    }

    fn detect(&self, input: &DetectInput<'_>) -> Vec<Finding> {
        let p = input.profile;
        // Own time never overlaps between imports, so it adds up to the whole cost.
        let all_s: f64 = p.imports.iter().map(|i| i.self_s).sum();
        let sh = share(input, all_s);
        if all_s < MIN_IMPORT_SECONDS || sh < MIN_IMPORT_SHARE {
            return Vec::new();
        }
        let heavy = listed(&p.imports);
        let mut evidence = vec![
            ev("time loading libraries", secs(all_s)),
            ev("share of the run", pct(sh)),
            ev("imports counted", num(p.imports.len() as u64)),
        ];
        let mut locations = Vec::new();
        let ran = files_that_ran(p);
        // Python tells which line loaded what. For the others the code map has to find the lines.
        let told = p.imports.iter().any(|i| i.site_file.is_some());
        let lazy = deferrable(input, &ran);
        // What the lines take that no other line would load instead, and what all of them take.
        let sure_s: f64 = lazy.iter().filter(|l| l.also.is_none()).map(|l| l.seconds).sum();
        let mut marked_s: f64 = lazy.iter().map(|l| l.seconds).sum();
        for l in &lazy {
            let (file, line) = l.at;
            evidence.push(ev(&format!("deferring `{}` at {file}:{line} saves up to", l.module), secs(l.seconds)));
            let mut note = format!(
                "loads `{}` at start-up, but only functions use it: importing it inside them saves up to {}",
                l.module,
                secs(l.seconds)
            );
            if let Some((other, n)) = l.also {
                note.push_str(&format!("; {other}:{n} loads it too, so both have to wait"));
            }
            locations.push(place(file, line, line, note));
        }
        for imp in &heavy {
            evidence.push(ev(&format!("`{}` loads in", imp.module), secs(imp.total_s)));
            if told {
                continue;
            }
            let lines = import_lines(input, &ran, &imp.module);
            if lines.iter().any(|(_, _, marked)| *marked) {
                marked_s += imp.total_s;
            }
            for (file, line, marked) in lines {
                let note = if marked {
                    format!(
                        "loads `{}` ({}) at start-up, but only rarely-run code needs it",
                        imp.module,
                        secs(imp.total_s)
                    )
                } else {
                    format!("loads `{}` ({}) at start-up", imp.module, secs(imp.total_s))
                };
                locations.push(place(&file, line, line, note));
            }
        }
        let listed_s: f64 = heavy.iter().map(|i| i.total_s).sum();
        let marked_share = share(input, marked_s.min(all_s));
        let sure_share = if told { share(input, sure_s.min(all_s)) } else { marked_share };
        let (low, high, confidence, basis) = if marked_s > 0.0 {
            (
                SURE_PART * sure_share,
                marked_share,
                Level::Medium,
                format!(
                    "Loading libraries takes {} ({} of the run). The ones marked as needed only by rarely-run code take {}; loading them on first use saves between {} and all of that.",
                    secs(all_s),
                    pct(sh),
                    pct(marked_share),
                    pct(SURE_PART * sure_share)
                ),
            )
        } else {
            (
                0.0,
                UNMARKED_PART * share(input, listed_s.min(all_s)),
                Level::Low,
                format!(
                    "Loading libraries takes {} ({} of the run), but no import is marked as needed only by rarely-run code, so nothing is promised; some may still be loadable on first use.",
                    secs(all_s),
                    pct(sh)
                ),
            )
        };
        let names: Vec<String> = heavy.iter().map(|i| format!("`{}`", i.module)).collect();
        vec![finish(Finding {
            id: make_id(self.id(), &short_hash("imports")),
            detector: self.id().into(),
            title: format!("{} spent loading libraries before any work starts", secs(all_s)),
            summary: format!(
                "Before the first useful line runs, the program loads its libraries, and that takes {} ({} of the run). \
                 The heaviest are {}. Loading a library only when the code that needs it runs makes the usual run start sooner.",
                secs(all_s),
                pct(sh),
                if names.is_empty() { "spread over many small imports".to_string() } else { names.join(", ") }
            ),
            workload: p.workload.clone(),
            targets: Vec::new(),
            locations,
            evidence,
            share: sh,
            estimate: Estimate { low, high, confidence, basis },
            effort: Level::Low,
            risk: Level::Medium,
            plays: vec![PlayKind::Startup],
            blockers: Vec::new(),
            status: FindingStatus::Open,
        })]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testkit::{SymExt, World, assert_readable, close, sym};
    use fa_core::profile::Origin;

    const MAIN: &str = "app/main.py";

    fn import(module: &str, self_s: f64, total_s: f64) -> ImportStat {
        ImportStat {
            module: module.into(),
            origin: Origin::Library(module.split('.').next().unwrap_or(module).into()),
            self_s,
            total_s,
            imported_by: Some(MAIN.into()),
            ..ImportStat::default()
        }
    }

    /// A 10 s run that loads pandas (and its parts), numpy and a small library: 1.55 s in all.
    fn world(marked: bool) -> World {
        let mut w = World::new(10.0);
        w.profile.imports = vec![
            import("pandas", 0.5, 1.4),
            import("numpy", 0.8, 0.8),
            import("pandas.core.frame", 0.2, 0.3),
            import("rare", 0.05, 0.05),
        ];
        let mut report = sym("report", 20, 40);
        if marked {
            report = report.smell(SmellKind::HeavyTopLevelImport, 1);
        }
        w.code(MAIN, vec![report]);
        w.import(MAIN, "pandas", 1);
        w.import(MAIN, "numpy", 2);
        w.project(MAIN, "report", 0.0, 1.0);
        w
    }

    fn run(w: &World) -> Vec<Finding> {
        SlowStartup.detect(&w.input())
    }

    #[test]
    fn heavy_imports_are_listed_without_counting_nested_ones_twice() {
        let found = run(&world(true));
        assert_eq!(found.len(), 1);
        let f = &found[0];
        assert_eq!(f.id, format!("slow-startup:{}", short_hash("imports")));
        assert!(f.targets.is_empty());
        assert_eq!(f.plays, [PlayKind::Startup]);
        close(f.share, 0.155);
        assert_eq!(f.title, "1.55s spent loading libraries before any work starts");
        let names: Vec<&str> =
            f.evidence.iter().filter(|e| e.label.ends_with("loads in")).map(|e| e.label.as_str()).collect();
        assert_eq!(names, ["`pandas` loads in", "`numpy` loads in", "`rare` loads in"]);
        assert_readable(&found);
    }

    #[test]
    fn imports_marked_as_rarely_needed_set_the_range() {
        let f = &run(&world(true))[0];
        // Only pandas (1.4 s) carries the mark.
        close(f.estimate.high, 0.14);
        close(f.estimate.low, 0.3 * 0.14);
        assert_eq!(f.estimate.confidence, Level::Medium);
        let lines: Vec<(u32, bool)> = f.locations.iter().map(|l| (l.line, l.note.contains("rarely-run"))).collect();
        assert_eq!(lines, [(1, true), (2, false)]);
        assert!(f.locations.iter().all(|l| l.file == MAIN));
    }

    #[test]
    fn with_no_marked_import_nothing_is_promised() {
        let f = &run(&world(false))[0];
        close(f.estimate.low, 0.0);
        assert_eq!(f.estimate.confidence, Level::Low);
        assert!(f.estimate.high <= 0.3 * f.share + 1e-12);
    }

    #[test]
    fn just_under_fifteen_percent_of_the_run_is_not_enough() {
        let mut w = world(true);
        w.profile.imports[3].self_s = 0.0;
        w.profile.imports[2].self_s = 0.19; // 0.5 + 0.8 + 0.19 = 1.49 s of 10 s
        assert!(run(&w).is_empty());
    }

    #[test]
    fn just_under_two_tenths_of_a_second_is_not_enough() {
        let mut w = World::new(1.0);
        w.profile.imports = vec![import("pandas", 0.19, 0.19)];
        assert!(run(&w).is_empty());
        w.profile.imports = vec![import("pandas", 0.2, 0.2)];
        assert_eq!(run(&w).len(), 1);
    }

    #[test]
    fn a_heavy_import_smell_with_no_measured_import_time_creates_nothing() {
        let mut w = world(true);
        w.profile.imports.clear();
        assert!(run(&w).is_empty());
    }

    /// What Python tells: the line of a project file that loaded a module.
    fn at(module: &str, total_s: f64, file: Option<&str>, site: (&str, u32)) -> ImportStat {
        ImportStat {
            origin: if file.is_some() { Origin::Project } else { Origin::Library(module.into()) },
            file: file.map(str::to_string),
            site_file: Some(site.0.into()),
            site_line: Some(site.1),
            ..import(module, total_s, total_s)
        }
    }

    fn line(w: &mut World, file: &str, module: &str, line: u32, deferrable: bool, resolved: Option<&str>) {
        w.code(file, vec![]);
        w.import(file, module, line);
        let added = w.graph.files.iter_mut().find(|f| f.path == file).unwrap().imports.last_mut().unwrap();
        added.deferrable = deferrable;
        added.resolved = resolved.map(str::to_string);
    }

    #[test]
    fn a_file_that_never_ran_loaded_nothing() {
        let mut w = world(true);
        for other in ["tests/examples/ceval.c", "docs/conf.py"] {
            w.code(other, vec![]);
            w.import(other, "pandas", 7);
        }
        assert!(run(&w)[0].locations.iter().all(|l| l.file == MAIN));
    }

    #[test]
    fn the_lines_to_defer_come_with_what_they_loaded() {
        let mut w = World::new(10.0);
        let cookies = "app/cookies.py";
        w.profile.imports = vec![
            at("app.cookies", 2.0, Some(cookies), (MAIN, 3)),
            at("sqlite3", 1.0, None, (cookies, 1)),
            at("asyncio", 0.5, None, (MAIN, 4)),
            at("json", 0.4, None, (MAIN, 5)),
            at("app.text", 0.3, Some("app/text.py"), (cookies, 4)),
        ];
        w.code("app/text.py", vec![]);
        line(&mut w, cookies, ".text", 4, false, Some("app/text.py"));
        line(&mut w, MAIN, ".cookies", 3, true, Some(cookies));
        line(&mut w, cookies, "sqlite3", 1, true, None);
        line(&mut w, MAIN, "asyncio", 4, true, None);
        line(&mut w, MAIN, "json", 5, false, None);
        line(&mut w, "docs/conf.py", "asyncio", 9, true, None);
        let f = &run(&w)[0];
        // sqlite3 is inside the time of the cookies, and json is needed while the module loads.
        let shown: Vec<(&str, u32)> = f.locations.iter().map(|l| (l.file.as_str(), l.line)).collect();
        assert_eq!(shown, [(MAIN, 3), (MAIN, 4)]);
        close(f.estimate.high, 0.25);
        close(f.estimate.low, 0.3 * 0.25);
        assert_eq!(f.evidence[3].label, "deferring `app.cookies` at app/main.py:3 saves up to");
        assert_readable(&run(&w));

        // A second line that loads the same module at start-up would pay for it instead.
        line(&mut w, cookies, "asyncio", 2, true, None);
        let f = &run(&w)[0];
        assert!(f.locations[1].note.contains("app/cookies.py:2 loads it too"), "{}", f.locations[1].note);
        close(f.estimate.high, 0.25);
        close(f.estimate.low, 0.3 * 0.2);

        // What the cookies bring along is loaded anyway when another file needs it.
        line(&mut w, MAIN, ".text", 6, false, Some("app/text.py"));
        close(run(&w)[0].estimate.high, 0.22);
    }

    #[test]
    fn javascript_paths_nest_by_slash() {
        assert!(nested("lodash", "lodash/fp"));
        assert!(nested("pandas.core", "pandas"));
        assert!(!nested("pandas", "pandas_profiling"));
        assert!(!nested("numpy", "pandas"));
    }
}
