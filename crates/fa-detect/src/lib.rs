//! fast-anything: detectors that turn a measurement and the code map into findings.
//!
//! The principle: a finding exists only when measured time says the place matters. The source
//! (smells, loops, effects) explains and classifies; it never creates a finding by itself. Every
//! number in a finding comes from the profile, and estimates are conservative ranges with a stated
//! basis.
//!
//! This crate is pure: no I/O, no processes. Use [`detect`] to get findings for one profile and
//! one code map, [`plan`] to add them up, and [`caveats`] for what the measurement cannot say.

#![deny(missing_docs)]
#![cfg_attr(test, allow(clippy::too_many_lines))]

mod attrib;
mod caveats;
mod ctx;
mod dedupe;
pub mod hot_compute;
mod io;
pub mod library_hotspot;
pub mod memory_churn;
pub mod n_plus_one;
mod plan;
mod reach;
pub mod repeated_call;
pub mod repeated_io;
pub mod sequential_waits;
pub mod serialization;
pub mod slow_startup;
pub mod slow_tests;
#[cfg(test)]
mod testkit;

pub use caveats::caveats;
pub use plan::plan;

use fa_core::finding::Finding;
use fa_core::traits::{DetectInput, Detector};

/// Nothing below this share of the run's wall time is reported (2%).
pub const MIN_SHARE: f64 = 0.02;

/// Every detector, in the order their ids are listed in the documentation.
pub fn detectors() -> Vec<Box<dyn Detector>> {
    vec![
        Box::new(n_plus_one::NPlusOne),
        Box::new(repeated_io::RepeatedIo),
        Box::new(sequential_waits::SequentialWaits),
        Box::new(hot_compute::HotCompute),
        Box::new(repeated_call::RepeatedCall),
        Box::new(slow_startup::SlowStartup),
        Box::new(serialization::Serialization),
        Box::new(library_hotspot::LibraryHotspot),
        Box::new(slow_tests::SlowTests),
        Box::new(memory_churn::MemoryChurn),
    ]
}

/// Runs every detector and returns the findings worth showing, best first.
///
/// Detectors already leave out the cures the project's configuration turns off and write their
/// estimate and text for the first cure that is left; here a finding with no cure left at all is
/// dropped as a safety net. Findings that explain the same measured time are merged, and the
/// total share never goes past the whole run.
pub fn detect(input: &DetectInput<'_>) -> Vec<Finding> {
    let mut all: Vec<Finding> = Vec::new();
    for d in detectors() {
        all.extend(d.detect(input));
    }
    for f in &mut all {
        f.plays.retain(|p| input.config.play_enabled(*p));
    }
    all.retain(|f| !f.plays.is_empty() && f.share >= MIN_SHARE);
    sort(&mut all);
    let mut merged = dedupe::dedupe(all, input.graph);
    sort(&mut merged);
    dedupe::fit_to_run(merged)
}

fn sort(findings: &mut [Finding]) {
    findings.sort_by(|a, b| b.score().total_cmp(&a.score()).then_with(|| a.id.cmp(&b.id)));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testkit::{SymExt, World, assert_readable, close, sym};
    use fa_core::config::NativeMode;
    use fa_core::finding::PlayKind;
    use fa_core::graph::SmellKind;
    use fa_core::profile::{IoKind, Origin};

    const SHOP: &str = "shop/views.py";
    const CALC: &str = "app/calc.py";

    #[test]
    fn there_is_one_detector_per_id_in_the_spec() {
        let ids: Vec<&str> = detectors().iter().map(|d| d.id()).collect();
        assert_eq!(
            ids,
            [
                "n-plus-one",
                "repeated-io",
                "sequential-waits",
                "hot-compute",
                "repeated-call",
                "slow-startup",
                "serialization",
                "library-hotspot",
                "slow-tests",
                "memory-churn"
            ]
        );
        for id in ids {
            assert!(id.chars().all(|c| c.is_ascii_lowercase() || c == '-'), "{id}");
        }
    }

    #[test]
    fn the_smallest_share_reported_is_two_percent() {
        close(MIN_SHARE, 0.02);
    }

    /// A shop whose `order_list` runs 300 queries in a loop (3 s of 10 s), plus a pure hot function
    /// `rank` (4 s) called by `main`.
    fn shop() -> World {
        let mut w = World::new(10.0);
        let main = w.project(SHOP, "main", 0.2, 9.0);
        let orders = w.project(SHOP, "order_list", 0.1, 3.5);
        let rank = w.project(CALC, "rank", 4.0, 4.0);
        w.edge(main, orders, 3.5);
        w.edge(main, rank, 4.0);
        w.code(
            SHOP,
            vec![
                sym("main", 1, 9).calls("order_list", 3, 0, Some("shop/views.py::order_list")).calls(
                    "rank",
                    4,
                    0,
                    Some("app/calc.py::rank"),
                ),
                sym("order_list", 10, 30).looping(12, 20).calls("db.execute", 15, 1, None),
            ],
        );
        w.code(CALC, vec![sym("rank", 5, 40).smell(SmellKind::LinearSearchInLoop, 20)]);
        w.io(IoKind::Sql, 300, 3.0, (SHOP, "order_list", 15), Some(300));
        w
    }

    #[test]
    fn findings_come_back_best_first_with_stable_ids() {
        let w = shop();
        let found = detect(&w.input());
        let ids: Vec<&str> = found.iter().map(|f| f.id.as_str()).collect();
        // 300 queries in a loop (High confidence) outrank a pattern in a hotter function (Medium).
        assert_eq!(ids, ["n-plus-one:shop/views.py::order_list", "hot-compute:app/calc.py::rank"]);
        assert!(found.windows(2).all(|p| p[0].score() >= p[1].score()));
        assert_readable(&found);
        // The same inputs give the same findings.
        assert_eq!(found, detect(&w.input()));
    }

    #[test]
    fn the_plan_adds_up_the_findings_that_do_not_overlap() {
        let w = shop();
        let found = detect(&w.input());
        let p = plan(&found, &w.profile, &w.graph);
        assert_eq!(p.findings.len(), 2);
        close(p.low, found.iter().map(|f| f.estimate.low).sum::<f64>());
        close(p.high, found.iter().map(|f| f.estimate.high).sum::<f64>().min(1.0 - p.untouchable));
        assert!(p.high <= 1.0 && p.low <= p.high);
    }

    #[test]
    fn a_play_the_project_turned_off_is_taken_out_and_the_rest_reordered() {
        let mut w = shop();
        // The counts suggest repeated parameters but do not establish which reads are reusable.
        w.profile.io[0].distinct = Some(100);
        w.config.plays.disabled = vec![PlayKind::BatchIo];
        let found = detect(&w.input());
        let orders = found.iter().find(|f| f.detector == "n-plus-one").unwrap();
        assert_eq!(orders.plays, [PlayKind::Cache]);
        // The numbers and the words describe the cure that is left, not the one turned off.
        assert!(!orders.summary.contains("big calls") && !orders.title.contains("where 2 would do"), "{orders:?}");
        close(orders.estimate.high, orders.share);
        close(orders.estimate.low, 0.0);
        assert!(!orders.estimate.basis.contains("Batching"), "{}", orders.estimate.basis);
        assert_readable(&found);
    }

    /// `n` functions, each running 50 queries (2.5% of a 10 s run) in its own loop and calling the next.
    fn chain_of_loops(n: usize, extra_symbols: usize) -> World {
        let mut w = World::new(10.0);
        let id = |i: usize| format!("f{i}");
        let mut symbols = Vec::new();
        for i in 0..n {
            let mut s = sym(&id(i), 10 + 10 * u32::try_from(i).unwrap_or(0), 19 + 10 * u32::try_from(i).unwrap_or(0));
            let base = s.line;
            s = s.looping(base + 2, base + 6).calls("db.execute", base + 3, 1, None);
            if i + 1 < n {
                s = s.calls(&id(i + 1), base + 8, 0, Some(&format!("{SHOP}::{}", id(i + 1))));
            }
            w.io(IoKind::Sql, 50, 0.25, (SHOP, &id(i), base + 3), Some(50));
            symbols.push(s);
        }
        // The rest of a big code map: a long chain no finding touches.
        let mut other = Vec::new();
        for i in 0..extra_symbols {
            let mut s = sym(&format!("g{i}"), 1, 2);
            if i + 1 < extra_symbols {
                s = s.calls(&format!("g{}", i + 1), 1, 0, Some(&format!("lib/other.py::g{}", i + 1)));
            }
            other.push(s);
        }
        w.code(SHOP, symbols);
        w.code("lib/other.py", other);
        w
    }

    #[test]
    fn independent_waits_on_one_call_chain_are_all_reported_and_all_planned() {
        let w = chain_of_loops(30, 0);
        let found = detect(&w.input());
        assert_eq!(found.len(), 30, "{:?}", found.iter().map(|f| &f.id).collect::<Vec<_>>());
        assert!(found.iter().all(|f| f.detector == "n-plus-one" && f.targets.len() == 1));
        let p = plan(&found, &w.profile, &w.graph);
        assert_eq!(p.findings.len(), 30);
        close(p.low, found.iter().map(|f| f.estimate.low).sum::<f64>());
        close(p.high, found.iter().map(|f| f.estimate.high).sum::<f64>());
    }

    #[test]
    fn a_big_code_map_with_many_findings_is_fast_end_to_end() {
        let w = chain_of_loops(30, 4000);
        let began = std::time::Instant::now();
        let found = detect(&w.input());
        let planned = plan(&found, &w.profile, &w.graph);
        assert_eq!(found.len(), 30);
        assert_eq!(planned.findings.len(), 30);
        assert!(began.elapsed().as_secs() < 5, "{:?}", began.elapsed());
    }

    #[test]
    fn time_in_a_serializer_below_project_code_is_inside_the_plan() {
        // handler has 0.1 s of its own and 6 s of JSON encoding below it, in a 10 s run.
        let mut w = World::new(10.0);
        let handler = w.project(SHOP, "handler", 0.1, 6.1);
        let enc = w.func("json/encoder.py", "JSONEncoder.encode", Origin::Runtime, 6.0, 6.0);
        w.code(SHOP, vec![sym("handler", 10, 30)]);
        w.stack(&[handler, enc], 6.0);
        w.stack(&[handler], 0.1);
        let found = detect(&w.input());
        assert_eq!(found.len(), 1);
        close(found[0].share, 0.6);
        let p = plan(&found, &w.profile, &w.graph);
        close(p.untouchable, 0.39);
        close(p.low, 0.12);
        close(p.high, 0.42);
    }

    #[test]
    fn native_never_removes_the_port_and_leaves_the_other_cure_first() {
        let mut w = shop();
        w.graph.files[1].symbols = vec![sym("rank", 5, 40)];
        let before = detect(&w.input());
        assert_eq!(
            before.iter().find(|f| f.detector == "hot-compute").unwrap().plays,
            [PlayKind::NativePort, PlayKind::Algorithm]
        );
        w.config.plays.native = NativeMode::Never;
        let after = detect(&w.input());
        assert_eq!(after.iter().find(|f| f.detector == "hot-compute").unwrap().plays, [PlayKind::Algorithm]);
    }

    #[test]
    fn a_finding_whose_every_play_is_off_is_dropped() {
        let mut w = shop();
        w.config.plays.disabled = vec![PlayKind::BatchIo, PlayKind::Cache];
        let found = detect(&w.input());
        assert!(found.iter().all(|f| f.detector != "n-plus-one"));
        assert_eq!(found.len(), 1);
    }

    #[test]
    fn two_cures_for_the_same_waiting_are_one_finding_with_both_stories() {
        let mut w = World::new(10.0);
        w.code(SHOP, vec![sym("order_list", 10, 30).looping(12, 20).calls("db.execute", 15, 1, None)]);
        // 100 queries, 10 different ones: both "batch them" and "remember them" apply.
        w.io(IoKind::Sql, 100, 3.0, (SHOP, "order_list", 15), Some(10));
        let found = detect(&w.input());
        assert_eq!(found.len(), 1);
        // The lower confidence in cache savings now ranks the batch finding first.
        assert_eq!(found[0].detector, "n-plus-one");
        assert!(found[0].plays.contains(&PlayKind::BatchIo) && found[0].plays.contains(&PlayKind::Cache));
        assert!(found[0].evidence.iter().any(|e| e.label == "also explained by" && e.value == "repeated-io"));
        assert_readable(&found);
    }

    #[test]
    fn cache_only_waits_allow_zero_reusable_reads_after_merging() {
        // A loop may issue the same statement and parameters on different connections.
        // Cover n-plus-one alone, repeated-io alone and the overlapping pair.
        for (calls, distinct) in [(99, 33), (10, 1), (100, 10)] {
            let mut w = World::new(10.0);
            w.code(SHOP, vec![sym("order_list", 10, 30).looping(12, 20).calls("db.execute", 15, 1, None)]);
            w.io(IoKind::Sql, calls, 3.0, (SHOP, "order_list", 15), Some(distinct));
            w.config.plays.disabled = vec![PlayKind::BatchIo];
            let found = detect(&w.input());
            assert_eq!(found.len(), 1);
            let f = &found[0];
            assert_eq!(f.plays, [PlayKind::Cache]);
            close(f.estimate.low, 0.0);
            close(f.estimate.high, f.share);
            assert_eq!(f.estimate.confidence, fa_core::finding::Level::Low);
            assert_readable(&found);
        }
    }

    #[test]
    fn waiting_and_converting_in_one_function_are_both_reported() {
        let mut w = World::new(10.0);
        let handler = w.project(SHOP, "handler", 0.1, 5.1);
        let enc = w.func("json/encoder.py", "JSONEncoder.encode", Origin::Runtime, 2.0, 2.0);
        w.code(SHOP, vec![sym("handler", 10, 30).looping(12, 20).calls("db.execute", 15, 1, None)]);
        w.io(IoKind::Sql, 100, 3.0, (SHOP, "handler", 15), None);
        w.stack(&[handler, enc], 2.0);
        let found = detect(&w.input());
        let mut ids: Vec<&str> = found.iter().map(|f| f.detector.as_str()).collect();
        ids.sort_unstable();
        assert_eq!(ids, ["n-plus-one", "serialization"]);
    }

    #[test]
    fn findings_never_claim_more_than_the_whole_run() {
        let mut w = World::new(10.0);
        let a = w.project(SHOP, "a", 0.1, 7.1);
        let b = w.project(CALC, "b", 0.1, 6.1);
        let enc = w.func("json/encoder.py", "JSONEncoder.encode", Origin::Runtime, 6.0, 6.0);
        w.code(SHOP, vec![sym("a", 10, 30).looping(12, 20).calls("db.execute", 15, 1, None)]);
        w.code(CALC, vec![sym("b", 10, 30)]);
        w.io(IoKind::Sql, 100, 7.0, (SHOP, "a", 15), None);
        w.stack(&[b, enc], 6.0);
        let _ = a;
        let found = detect(&w.input());
        let total: f64 = found.iter().map(|f| f.share).sum();
        assert!(total <= 1.0 + 1e-9, "{total}");
        // The better finding stays whole; the weaker one is cut down to what is left of the run.
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].detector, "n-plus-one");
        close(found[0].share, 0.7);
        assert_eq!(found[1].detector, "serialization");
        close(found[1].share, 0.3);
        // Its range shrinks with it: 0.6 * 0.7 = 0.42 and 0.6 * 0.2 = 0.12, halved.
        close(found[1].estimate.high, 0.21);
        close(found[1].estimate.low, 0.06);
        assert!(found[1].evidence.iter().any(|e| e.label == "share cut down"));
    }

    #[test]
    fn smells_alone_never_make_a_finding() {
        let mut w = World::new(10.0);
        let kinds = [
            SmellKind::NestedLoop,
            SmellKind::LinearSearchInLoop,
            SmellKind::SortInLoop,
            SmellKind::IoInLoop,
            SmellKind::AwaitInLoop,
            SmellKind::DeepCopyInLoop,
            SmellKind::SerializeInLoop,
            SmellKind::RecursionWithoutMemo,
            SmellKind::HeavyTopLevelImport,
        ];
        let mut s = sym("everything", 1, 100).looping(5, 50).calls("db.execute", 10, 2, None).asynchronous();
        for (i, k) in kinds.into_iter().enumerate() {
            s = s.smell(k, 10 + u32::try_from(i).unwrap_or(0));
        }
        w.code(SHOP, vec![s]);
        w.import(SHOP, "pandas", 1);
        assert!(detect(&w.input()).is_empty());
    }

    #[test]
    fn an_empty_profile_and_an_empty_map_give_nothing() {
        let w = World::new(0.0);
        assert!(detect(&w.input()).is_empty());
        let empty = fa_core::Profile::default();
        let graph = fa_core::Graph::default();
        let config = fa_core::Config::default();
        assert!(detect(&DetectInput { profile: &empty, graph: &graph, config: &config }).is_empty());
    }
}
