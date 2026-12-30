//! `n-plus-one`: a loop that asks the database or the network for one thing at a time.

use crate::ctx::{allowed, ev, finish, make_id, num, one_line, pct, secs, share};
use crate::io::bundles;
use fa_core::finding::{Estimate, Finding, FindingStatus, Level, PlayKind};
use fa_core::profile::IoKind;
use fa_core::traits::{DetectInput, Detector};

/// Fewer calls than this is a short loop, not a pattern: ten is where batching starts to pay.
pub const MIN_COUNT: u64 = 10;
/// One parameter set means identical calls (that is `repeated-io`); two or more means a real
/// family of different lookups.
pub const MIN_DISTINCT: u64 = 2;
/// With this many calls and the loop in the function itself, the shape is certain.
pub const SURE_COUNT: u64 = 50;
/// A batched version still needs a couple of calls, so the saving is never total.
pub const CALLS_LEFT: u64 = 2;
/// When batching is turned off and nothing says whether the calls repeat, a cache is promised at
/// most this part of the wait: some answers may repeat, nobody knows how many.
pub const CACHE_GUESS_HIGH: f64 = 0.25;
/// Parameter counts alone cannot guarantee a positive saving from a cache.
pub const CACHE_SURE_PART: f64 = 0.0;

/// Finds loops that run one query or request per pass.
#[derive(Debug, Clone, Copy, Default)]
pub struct NPlusOne;

impl Detector for NPlusOne {
    fn id(&self) -> &'static str {
        "n-plus-one"
    }

    fn detect(&self, input: &DetectInput<'_>) -> Vec<Finding> {
        let plays = allowed(input, &[PlayKind::BatchIo, PlayKind::Cache]);
        if plays.is_empty() {
            return Vec::new();
        }
        let keep = |g: &fa_core::profile::IoGroup| {
            matches!(g.kind, IoKind::Sql | IoKind::Http)
                && g.count >= MIN_COUNT
                && share(input, g.total_s) >= crate::MIN_SHARE
                && g.distinct.is_none_or(|d| d >= MIN_DISTINCT)
        };
        let mut out = Vec::new();
        for b in bundles(input, keep) {
            let primary = b.primary();
            let (one, many, waits_on) = b.words();
            let n = b.count();
            let total = b.total_s();
            let sh = share(input, total);
            let nf = n as f64;
            // With batching turned off a cache is all that is left, and it cannot save a call
            // that is asked only once: when every call is different there is nothing to offer.
            if plays[0] == PlayKind::Cache && b.distinct().is_some_and(|d| d >= n) {
                continue;
            }
            let name = &b.target.name;
            let sure = n >= SURE_COUNT && b.in_site && b.line_known;
            let mut evidence = vec![
                ev(&format!("{many} per run"), num(n)),
                ev("time spent waiting", secs(total)),
                ev("share of the run", pct(sh)),
                ev("average wait", secs(total / nf)),
            ];
            if let Some(d) = b.distinct() {
                evidence.push(ev("different parameter sets", num(d)));
            }
            if let Some(sample) = &primary.sample {
                evidence.push(ev("example", one_line(sample, 120)));
            }
            if b.groups.len() > 1 {
                evidence.push(ev("kinds of call in this loop", num(b.groups.len() as u64)));
            }
            let (title, summary, estimate, effort) = if plays[0] == PlayKind::BatchIo {
                let (low, high) = (sh * 0.5 * (1.0 - 1.0 / nf), sh * (1.0 - CALLS_LEFT as f64 / nf));
                let confidence = if sure { Level::High } else { Level::Medium };
                let basis = format!(
                    "{} {many} took {} ({} of the run). Batching leaves about {} calls, so between half and nearly all of that wait goes away.",
                    num(n),
                    secs(total),
                    pct(sh),
                    CALLS_LEFT
                );
                (
                    format!("{} {many} where {} would do", num(n), CALLS_LEFT),
                    format!(
                        "`{name}` sends {} {many}, one for each pass of a loop. Every {one} waits on {waits_on} by itself, and \
                         together the waiting takes {} ({} of the run). Asking for everything the loop needs in a few big calls \
                         keeps the result the same and removes most of the waiting.",
                        num(n),
                        secs(total),
                        pct(sh)
                    ),
                    Estimate { low, high, confidence, basis },
                    Level::Medium,
                )
            } else {
                // Batching is turned off: the cure left is a cache, which pays only for repeats.
                let (title, estimate) = match b.distinct() {
                    Some(d) => (
                        format!("{} {many} with {} observed parameter sets", num(n), num(d)),
                        Estimate {
                            low: CACHE_SURE_PART * sh,
                            high: sh,
                            confidence: Level::Low,
                            basis: format!(
                                "{} {many} took {} ({} of the run). Counts leave reuse scope, wait per repeat and \
                                 cache overhead unknown.",
                                num(n),
                                secs(total),
                                pct(sh)
                            ),
                        },
                    ),
                    None => (
                        format!("{} {many} sent one at a time in a loop", num(n)),
                        Estimate {
                            low: 0.0,
                            high: CACHE_GUESS_HIGH * sh,
                            confidence: Level::Low,
                            basis: format!(
                                "{} {many} took {} ({} of the run). Nothing shows how many of them repeat, so no saving is promised; a cache can save only the repeats.",
                                num(n),
                                secs(total),
                                pct(sh)
                            ),
                        },
                    ),
                };
                (
                    title,
                    format!(
                        "`{name}` sends {} {many} in a loop. Check the source, permissions and freshness of each read. \
                         Preserve writes, errors and retries. Measure elapsed time and memory with a bounded cache.",
                        num(n)
                    ),
                    estimate,
                    Level::Low,
                )
            };
            out.push(finish(Finding {
                id: make_id(self.id(), &b.target.id()),
                detector: self.id().into(),
                title,
                summary,
                workload: input.profile.workload.clone(),
                targets: vec![b.target.clone()],
                locations: b.locations.clone(),
                evidence,
                share: sh,
                estimate,
                effort,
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
    use fa_core::graph::SmellKind;

    const FILE: &str = "shop/views.py";

    /// `order_list` loops over orders (lines 12-20) and runs a query on line 15.
    fn shop(count: u64, total_s: f64, distinct: Option<u64>) -> World {
        let mut w = World::new(10.0);
        w.code(FILE, vec![sym("order_list", 10, 30).looping(12, 20).calls("db.execute", 15, 1, None)]);
        w.io(IoKind::Sql, count, total_s, (FILE, "order_list", 15), distinct);
        w
    }

    fn run(w: &World) -> Vec<Finding> {
        NPlusOne.detect(&w.input())
    }

    #[test]
    fn a_query_in_a_loop_is_found_with_its_exact_estimate() {
        let w = shop(312, 4.0, Some(312));
        let found = run(&w);
        assert_eq!(found.len(), 1);
        let f = &found[0];
        assert_eq!(f.id, "n-plus-one:shop/views.py::order_list");
        assert_eq!(f.detector, "n-plus-one");
        assert_eq!(f.title, "312 database queries where 2 would do");
        assert_eq!(target_ids(f), ["shop/views.py::order_list"]);
        assert_eq!(f.targets[0].line, 10);
        assert_eq!(f.plays, [PlayKind::BatchIo, PlayKind::Cache]);
        close(f.share, 0.4);
        close(f.estimate.low, 0.4 * 0.5 * (1.0 - 1.0 / 312.0));
        close(f.estimate.high, 0.4 * (1.0 - 2.0 / 312.0));
        assert_eq!(f.estimate.confidence, Level::High);
        assert_eq!(f.workload, "main");
        assert!(f.locations.iter().any(|l| l.file == FILE && l.line == 15));
        assert!(f.evidence.iter().any(|e| e.label == "database queries per run" && e.value == "312"));
        assert!(f.evidence.iter().any(|e| e.label == "time spent waiting" && e.value == "4.00s"));
        assert_readable(&found);
    }

    #[test]
    fn the_range_at_the_threshold_is_still_ordered() {
        let w = shop(10, 1.0, None);
        let f = &run(&w)[0];
        close(f.estimate.low, 0.1 * 0.5 * 0.9);
        close(f.estimate.high, 0.1 * 0.8);
        assert_eq!(f.estimate.confidence, Level::Medium);
    }

    #[test]
    fn fewer_than_fifty_calls_is_medium_confidence() {
        let w = shop(49, 4.0, Some(49));
        assert_eq!(run(&w)[0].estimate.confidence, Level::Medium);
    }

    #[test]
    fn nine_calls_is_too_few() {
        assert!(run(&shop(9, 4.0, None)).is_empty());
    }

    #[test]
    fn a_share_just_under_two_percent_is_too_small() {
        assert!(run(&shop(300, 0.19, None)).is_empty());
        assert_eq!(run(&shop(300, 0.2, None)).len(), 1);
    }

    #[test]
    fn identical_calls_are_left_to_repeated_io() {
        assert!(run(&shop(300, 4.0, Some(1))).is_empty());
        assert_eq!(run(&shop(300, 4.0, Some(2))).len(), 1);
    }

    #[test]
    fn a_query_outside_any_loop_is_not_reported_even_when_hot() {
        let mut w = World::new(10.0);
        w.code(FILE, vec![sym("order_list", 10, 30).looping(22, 28).calls("db.execute", 15, 0, None)]);
        w.io(IoKind::Sql, 300, 4.0, (FILE, "order_list", 15), None);
        assert!(run(&w).is_empty());
    }

    #[test]
    fn a_loop_in_the_source_with_no_measured_time_is_not_reported() {
        let mut w = World::new(10.0);
        w.code(
            FILE,
            vec![
                sym("order_list", 10, 30)
                    .looping(12, 20)
                    .calls("db.execute", 15, 1, None)
                    .smell(SmellKind::IoInLoop, 15),
            ],
        );
        assert!(run(&w).is_empty());
        assert!(crate::detect(&w.input()).is_empty());
    }

    #[test]
    fn a_function_called_from_a_loop_makes_the_caller_the_target() {
        let mut w = World::new(10.0);
        w.code(
            FILE,
            vec![
                sym("order_list", 10, 30).looping(12, 20).calls("load_item", 15, 1, Some("shop/views.py::load_item")),
                sym("load_item", 40, 50).calls("db.execute", 44, 0, None),
            ],
        );
        w.io(IoKind::Sql, 80, 2.0, (FILE, "load_item", 44), None);
        let found = run(&w);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].id, "n-plus-one:shop/views.py::order_list");
        assert_eq!(target_ids(&found[0]), ["shop/views.py::order_list"]);
        assert_eq!(found[0].estimate.confidence, Level::Medium);
        assert!(found[0].locations.iter().any(|l| l.line == 15) && found[0].locations.iter().any(|l| l.line == 44));
        assert_readable(&found);
    }

    #[test]
    fn a_function_called_outside_a_loop_is_not_reported() {
        let mut w = World::new(10.0);
        w.code(
            FILE,
            vec![
                sym("order_list", 10, 30).calls("load_item", 15, 0, Some("shop/views.py::load_item")),
                sym("load_item", 40, 50).calls("db.execute", 44, 0, None),
            ],
        );
        w.io(IoKind::Sql, 80, 2.0, (FILE, "load_item", 44), None);
        assert!(run(&w).is_empty());
    }

    #[test]
    fn web_requests_get_their_own_words() {
        let mut w = World::new(10.0);
        w.code(FILE, vec![sym("sync", 10, 30).looping(12, 20).calls("requests.get", 15, 1, None)]);
        w.io(IoKind::Http, 120, 3.0, (FILE, "sync", 15), None);
        assert_eq!(run(&w)[0].title, "120 web requests where 2 would do");
    }

    #[test]
    fn other_kinds_of_outside_call_are_not_this_pattern() {
        let mut w = World::new(10.0);
        w.code(FILE, vec![sym("sync", 10, 30).looping(12, 20).calls("open", 15, 1, None)]);
        w.io(IoKind::FileRead, 120, 3.0, (FILE, "sync", 15), None);
        assert!(run(&w).is_empty());
    }

    #[test]
    fn two_groups_in_one_loop_make_one_finding() {
        let mut w = shop(100, 2.0, None);
        w.io(IoKind::Sql, 100, 1.0, (FILE, "order_list", 15), None);
        let found = run(&w);
        assert_eq!(found.len(), 1);
        close(found[0].share, 0.3);
        assert!(found[0].evidence.iter().any(|e| e.label == "kinds of call in this loop" && e.value == "2"));
    }

    #[test]
    fn a_site_missing_from_the_code_map_is_not_reported() {
        let mut w = World::new(10.0);
        w.io(IoKind::Sql, 300, 4.0, (FILE, "order_list", 15), None);
        assert!(run(&w).is_empty());
    }

    #[test]
    fn big_counts_in_the_title_and_text_have_separators() {
        let w = shop(1204, 4.0, Some(1204));
        let f = &run(&w)[0];
        assert_eq!(f.title, "1,204 database queries where 2 would do");
        assert!(f.summary.contains("1,204 database queries"), "{}", f.summary);
        assert!(f.estimate.basis.contains("1,204 database queries"), "{}", f.estimate.basis);
        assert!(!f.title.contains("1204") && !f.summary.contains("1204"));
    }

    #[test]
    fn mixed_kinds_in_one_loop_are_counted_together_and_called_outside_calls() {
        let mut w = shop(100, 2.0, None);
        w.io(IoKind::Http, 60, 1.0, (FILE, "order_list", 15), None);
        let f = &run(&w)[0];
        assert_eq!(f.title, "160 outside calls where 2 would do");
        close(f.estimate.low, 0.3 * 0.5 * (1.0 - 1.0 / 160.0));
        close(f.estimate.high, 0.3 * (1.0 - 2.0 / 160.0));
        assert!(f.evidence.iter().any(|e| e.label == "outside calls per run" && e.value == "160"));
        assert_readable(std::slice::from_ref(f));
    }

    #[test]
    fn a_site_without_a_line_is_found_through_the_loop_smell_with_medium_confidence() {
        let mut w = World::new(10.0);
        w.code(
            FILE,
            vec![
                sym("order_list", 10, 30)
                    .looping(12, 20)
                    .calls("db.execute", 15, 1, None)
                    .smell(SmellKind::IoInLoop, 15),
            ],
        );
        w.io(IoKind::Sql, 300, 4.0, (FILE, "order_list", 15), Some(300));
        w.profile.io[0].site_line = None;
        let found = run(&w);
        assert_eq!(found.len(), 1);
        let f = &found[0];
        assert_eq!(f.id, "n-plus-one:shop/views.py::order_list");
        // 300 calls would be High with the line; without it the loop is inferred.
        assert_eq!(f.estimate.confidence, Level::Medium);
        assert!(f.locations.iter().any(|l| l.note.contains("exact line was not recorded")));
        assert_readable(&found);
    }

    #[test]
    fn a_site_without_a_line_is_found_through_an_outside_call_in_a_loop() {
        let mut w = World::new(10.0);
        w.code(FILE, vec![sym("order_list", 10, 30).looping(12, 20).calls("db.execute", 15, 1, None)]);
        w.io(IoKind::Sql, 300, 4.0, (FILE, "order_list", 15), None);
        w.profile.io[0].site_line = None;
        assert_eq!(run(&w).len(), 1);
    }

    #[test]
    fn a_site_without_a_line_and_without_any_loop_mark_is_not_reported() {
        let mut w = World::new(10.0);
        // A loop exists, but only a project function is called inside it, and no smell says I/O.
        w.code(
            FILE,
            vec![
                sym("order_list", 10, 30).looping(12, 20).calls("helper", 15, 1, Some("shop/views.py::helper")),
                sym("helper", 40, 45),
            ],
        );
        w.io(IoKind::Sql, 300, 4.0, (FILE, "order_list", 15), None);
        w.profile.io[0].site_line = None;
        assert!(run(&w).is_empty());
    }

    #[test]
    fn with_batching_turned_off_a_cache_is_the_cure_and_the_numbers_follow() {
        let mut w = shop(300, 4.0, Some(30));
        w.config.plays.disabled = vec![PlayKind::BatchIo];
        let f = &run(&w)[0];
        assert_eq!(f.plays, [PlayKind::Cache]);
        close(f.estimate.high, f.share);
        close(f.estimate.low, 0.0);
        assert_eq!(f.estimate.confidence, Level::Low);
        assert_eq!(f.title, "300 database queries with 30 observed parameter sets");
        assert!(f.summary.contains("freshness") && !f.summary.contains("big calls"), "{}", f.summary);
        assert!(f.estimate.basis.contains("cache overhead") && !f.estimate.basis.contains("Batching"));
        assert_readable(std::slice::from_ref(f));
    }

    #[test]
    fn with_batching_turned_off_and_no_sign_of_repeats_no_saving_is_promised() {
        let mut w = shop(300, 4.0, None);
        w.config.plays.disabled = vec![PlayKind::BatchIo];
        let f = &run(&w)[0];
        assert_eq!(f.plays, [PlayKind::Cache]);
        close(f.estimate.low, 0.0);
        close(f.estimate.high, 0.25 * 0.4);
        assert_eq!(f.estimate.confidence, Level::Low);
        assert_eq!(f.title, "300 database queries sent one at a time in a loop");
    }

    #[test]
    fn with_batching_turned_off_calls_that_are_all_different_leave_nothing_to_offer() {
        let mut w = shop(300, 4.0, Some(300));
        w.config.plays.disabled = vec![PlayKind::BatchIo];
        assert!(run(&w).is_empty());
        // Batching is still there when it is not turned off.
        w.config.plays.disabled.clear();
        assert_eq!(run(&w).len(), 1);
    }

    #[test]
    fn with_both_cures_turned_off_nothing_is_reported() {
        let mut w = shop(300, 4.0, None);
        w.config.plays.disabled = vec![PlayKind::BatchIo, PlayKind::Cache];
        assert!(run(&w).is_empty());
    }
}
