//! `library-hotspot`: a fifth or more of the run inside one library, called from one project
//! function. The code that can change is the call, not the library.

use crate::attrib::below_project;
use crate::ctx::{allowed, def_place, ev, finish, make_id, pct, place, secs, share, with_line};
use crate::serialization::is_family_package;
use fa_core::finding::{Estimate, Finding, FindingStatus, Level, PlayKind};
use fa_core::profile::{Origin, Profile};
use fa_core::traits::{DetectInput, Detector};
use std::collections::BTreeMap;

/// A library holding less than this share of the run is not the story of the run.
pub const MIN_LIBRARY_SHARE: f64 = 0.2;
/// At most this part of the time is saved: the project can call the library less or
/// differently, but cannot make the library itself faster.
pub const HIGH_PART: f64 = 0.5;

/// A library function whose own code holds this part of the library's time is worth a name.
pub const NAMED_PART: f64 = 0.1;

/// The library's own functions that hold its time below `owner`, the heaviest first, at most three.
/// A person who knows them can look up what the library does there, and which call causes it.
fn heaviest(p: &Profile, owner: u32, package: &str, seconds: f64) -> Vec<String> {
    let mut own: BTreeMap<&str, f64> = BTreeMap::new();
    for stack in &p.stacks {
        let innermost = |i: &&u32| p.functions.get(**i as usize).is_some_and(|f| f.origin == Origin::Project);
        if stack.frames.iter().rev().find(innermost) != Some(&owner) {
            continue;
        }
        let Some(leaf) = stack.frames.last().and_then(|i| p.functions.get(*i as usize)) else { continue };
        // Code without a name (an arrow function, a module's top level) tells a reader nothing.
        let named = !leaf.symbol.name.is_empty() && !leaf.symbol.name.starts_with(['(', '<']);
        if named && leaf.origin == Origin::Library(package.to_owned()) {
            *own.entry(leaf.symbol.name.as_str()).or_default() += stack.self_s;
        }
    }
    let mut rows: Vec<_> = own.into_iter().filter(|(_, s)| *s >= NAMED_PART * seconds).collect();
    rows.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(b.0)));
    rows.into_iter().take(3).map(|(name, _)| format!("`{name}`")).collect()
}

/// Finds libraries that hold a big part of the run.
#[derive(Debug, Clone, Copy, Default)]
pub struct LibraryHotspot;

impl Detector for LibraryHotspot {
    fn id(&self) -> &'static str {
        "library-hotspot"
    }

    fn detect(&self, input: &DetectInput<'_>) -> Vec<Finding> {
        let plays = allowed(input, &[PlayKind::Algorithm, PlayKind::SwapDependency]);
        if plays.is_empty() {
            return Vec::new();
        }
        let swap = plays.contains(&PlayKind::SwapDependency);
        let p = input.profile;
        let by_package = below_project(
            p,
            |fs| match &fs.origin {
                Origin::Library(name) => Some(name.clone()),
                _ => None,
            },
            true,
        );
        // The best package for each project function.
        let mut best: Vec<(u32, String, f64)> = Vec::new();
        for ((owner, package), seconds) in by_package {
            let Some(owner_fn) = p.functions.get(owner as usize) else { continue };
            // Serializers have their own detector.
            if is_family_package(&package) {
                continue;
            }
            // Waiting on the outside is another detector's business: take it out of the library's time.
            let owner_id = owner_fn.symbol.id();
            let waiting: f64 =
                p.io.iter().filter(|g| g.site.as_ref().is_some_and(|s| s.id() == owner_id)).map(|g| g.total_s).sum();
            let own = seconds - waiting.min(seconds);
            if share(input, own) < MIN_LIBRARY_SHARE {
                continue;
            }
            match best.iter_mut().find(|(o, _, _)| *o == owner) {
                Some(slot) if slot.2 < own => *slot = (owner, package, own),
                Some(_) => {}
                None => best.push((owner, package, own)),
            }
        }
        let mut out = Vec::new();
        for (owner, package, seconds) in best {
            let Some(owner_fn) = p.functions.get(owner as usize) else { continue };
            let sh = share(input, seconds);
            let name = &owner_fn.symbol.name;
            let functions = heaviest(p, owner, &package, seconds);
            let mostly = match functions.as_slice() {
                [] => String::new(),
                [one] => format!(", mostly in {one}"),
                [first @ .., last] => format!(", mostly in {} and {last}", first.join(", ")),
            };
            let mut evidence = vec![
                ev("library", package.clone()),
                ev("time inside it", secs(seconds)),
                ev("share of the run", pct(sh)),
                ev("time in the function that calls it", secs(owner_fn.total_s)),
            ];
            if let Some(calls) = owner_fn.calls {
                evidence.push(ev("calls to that function", crate::ctx::num(calls)));
            }
            let mut locations = Vec::new();
            if let Some((file, sym)) = input.graph.find(&owner_fn.symbol.id()) {
                let key = package.to_ascii_lowercase().replace('-', "_");
                for c in &sym.calls {
                    if c.callee.to_ascii_lowercase().replace('-', "_").contains(&key) {
                        locations.push(place(&file.path, c.line, c.line, format!("calls `{}`", c.callee)));
                    }
                }
            }
            if locations.is_empty() {
                locations.extend(def_place(input.graph, &owner_fn.symbol.id(), format!("calls into {package}")));
            }
            let basis = format!(
                "{} of the run ({}) is inside {package}, called from `{name}`. Calling it less or differently might save up to half of that; it is never certain, because the time is not in project code.",
                pct(sh),
                secs(seconds)
            );
            out.push(finish(Finding {
                id: make_id(self.id(), &owner_fn.symbol.id()),
                detector: self.id().into(),
                title: format!("{} of the run is spent inside {package}{mostly}", pct(sh)),
                summary: format!(
                    "{} of the run ({}) is spent inside the library {package}, reached from `{name}`. The time is in the \
                     library, not in this project's own code, so the fix is usually to call it less often or in a \
                     different way{}.",
                    pct(sh),
                    secs(seconds),
                    if swap { ", or to use another library" } else { "" }
                ),
                workload: p.workload.clone(),
                targets: vec![with_line(input.graph, &owner_fn.symbol)],
                locations,
                evidence,
                share: sh,
                estimate: Estimate { low: 0.0, high: sh * HIGH_PART, confidence: Level::Low, basis },
                effort: Level::Medium,
                risk: Level::Medium,
                plays: plays.clone(),
                blockers: Vec::new(),
                status: FindingStatus::Open,
            }));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testkit::{SymExt, World, assert_readable, close, sym, target_ids};
    use fa_core::finding::PlayKind;
    use fa_core::profile::IoKind;

    const FILE: &str = "app/analyse.py";

    /// `analyse` (index 0) spends `lib_s` seconds of a 10 s run inside `package`.
    fn world(package: &str, lib_s: f64) -> World {
        let mut w = World::new(10.0);
        let analyse = w.project(FILE, "analyse", 0.2, lib_s + 0.2);
        let entry = w.library(package, "DataFrame.apply", 0.3, lib_s);
        let inner = w.library("numpy", "reduce", lib_s - 0.3, lib_s - 0.3);
        w.code(FILE, vec![sym("analyse", 5, 30).calls("pandas.read", 9, 0, None)]);
        w.stack(&[analyse, entry, inner], lib_s - 0.3);
        w.stack(&[analyse, entry], 0.3);
        w.stack(&[analyse], 0.2);
        w
    }

    fn run(w: &World) -> Vec<Finding> {
        LibraryHotspot.detect(&w.input())
    }

    #[test]
    fn a_fifth_of_the_run_inside_one_library_is_found() {
        let found = run(&world("pandas", 2.5));
        assert_eq!(found.len(), 1);
        let f = &found[0];
        assert_eq!(f.id, "library-hotspot:app/analyse.py::analyse");
        assert_eq!(target_ids(f), ["app/analyse.py::analyse"]);
        assert_eq!(f.plays, [PlayKind::Algorithm, PlayKind::SwapDependency]);
        close(f.share, 0.25);
        close(f.estimate.low, 0.0);
        close(f.estimate.high, 0.125);
        assert_eq!(f.estimate.confidence, Level::Low);
        assert_eq!(f.title, "25% of the run is spent inside pandas, mostly in `DataFrame.apply`");
        assert!(f.summary.contains("inside the library") && f.summary.contains("call it less often"));
        assert!(f.evidence.iter().any(|e| e.label == "library" && e.value == "pandas"));
        assert!(f.locations.iter().any(|l| l.line == 9));
        assert_readable(&found);
    }

    #[test]
    fn the_title_names_the_library_functions_that_hold_the_time() {
        let mut w = World::new(10.0);
        let build = w.project(FILE, "build", 0.1, 6.1);
        let visit = w.library("traverse", "visitNode", 3.0, 6.0);
        let scope = w.library("traverse", "setScope", 2.0, 2.0);
        let rare = w.library("traverse", "rare", 0.2, 0.2);
        let hidden = w.library("traverse", "(anonymous)", 0.8, 0.8);
        w.code(FILE, vec![sym("build", 5, 30)]);
        for (leaf, s) in [(scope, 2.0), (rare, 0.2), (hidden, 0.8)] {
            w.stack(&[build, visit, leaf], s);
        }
        w.stack(&[build, visit], 3.0);
        let found = run(&w);
        assert_eq!(found[0].title, "60% of the run is spent inside traverse, mostly in `visitNode` and `setScope`");
        assert_readable(&found);
    }

    #[test]
    fn the_time_goes_to_the_library_the_project_called_not_the_one_below_it() {
        let found = run(&world("pandas", 2.5));
        assert!(found[0].evidence.iter().all(|e| e.value != "numpy"));
    }

    #[test]
    fn just_under_twenty_percent_is_not_enough() {
        assert!(run(&world("pandas", 1.99)).is_empty());
        assert_eq!(run(&world("pandas", 2.0)).len(), 1);
    }

    #[test]
    fn serializers_are_left_to_the_serialization_detector() {
        assert!(run(&world("orjson", 3.0)).is_empty());
    }

    #[test]
    fn time_the_function_spends_waiting_is_taken_out() {
        let mut w = world("requests", 2.5);
        w.profile.io.push(fa_core::profile::IoGroup {
            kind: IoKind::Http,
            count: 3,
            total_s: 1.0,
            site: Some(fa_core::SymbolRef::new(FILE, "analyse", 5)),
            site_line: Some(9),
            ..fa_core::profile::IoGroup::default()
        });
        // 2.5 s - 1.0 s of waiting = 1.5 s, under a fifth of the run.
        assert!(run(&w).is_empty());
    }

    #[test]
    fn a_library_called_from_a_function_that_is_not_in_project_code_is_not_charged() {
        let mut w = world("pandas", 2.5);
        w.profile.functions[0].origin = Origin::Runtime;
        assert!(run(&w).is_empty());
    }

    #[test]
    fn with_the_library_swap_turned_off_the_text_does_not_suggest_another_library() {
        let mut w = world("pandas", 4.0);
        w.config.plays.disabled = vec![PlayKind::SwapDependency];
        let f = &run(&w)[0];
        assert_eq!(f.plays, [PlayKind::Algorithm]);
        assert!(!f.summary.contains("another library"), "{}", f.summary);
        w.config.plays.disabled.clear();
        assert!(run(&w)[0].summary.contains("another library"));
        w.config.plays.disabled = vec![PlayKind::SwapDependency, PlayKind::Algorithm];
        assert!(run(&w).is_empty());
    }
}
