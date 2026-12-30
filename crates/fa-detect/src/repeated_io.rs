//! `repeated-io`: queries or requests with recurring parameter sets.

use crate::ctx::{allowed, ev, finish, make_id, num, one_line, pct, secs, share};
use crate::io::bundles;
use fa_core::finding::{Estimate, Finding, FindingStatus, Level, PlayKind};
use fa_core::profile::{IoGroup, IoKind};
use fa_core::traits::{DetectInput, Detector};

/// Five identical calls already waste a visible amount; fewer is just normal code.
pub const MIN_COUNT: u64 = 5;
/// At least this many calls per different parameter set: below that, the calls are mostly
/// different from each other and batching (`n-plus-one`) is the better story.
pub const REPEAT_FACTOR: u64 = 5;
/// Historical threshold for recognizing a repeated pattern, independent of cache savings.
pub const SURE_COUNT: u64 = 20;
/// A batched version still needs a couple of calls, so the saving is never total.
pub const CALLS_LEFT: u64 = 2;
/// Parameter counts alone cannot guarantee a positive saving from a cache.
pub const SURE_PART: f64 = 0.0;

/// Finds outside calls that repeat with the same input.
#[derive(Debug, Clone, Copy, Default)]
pub struct RepeatedIo;

fn repeats(g: &IoGroup) -> bool {
    g.count >= MIN_COUNT && g.distinct.is_some_and(|d| d.max(1) * REPEAT_FACTOR <= g.count)
}

impl Detector for RepeatedIo {
    fn id(&self) -> &'static str {
        "repeated-io"
    }

    fn detect(&self, input: &DetectInput<'_>) -> Vec<Finding> {
        let plays = allowed(input, &[PlayKind::Cache, PlayKind::BatchIo]);
        if plays.is_empty() {
            return Vec::new();
        }
        let keep = |g: &IoGroup| {
            matches!(g.kind, IoKind::Sql | IoKind::Http) && repeats(g) && share(input, g.total_s) >= crate::MIN_SHARE
        };
        let mut out = Vec::new();
        for b in bundles(input, keep) {
            let primary = b.primary();
            let (one, many, waits_on) = b.words();
            let n = b.count();
            let distinct = b.distinct().unwrap_or(1).max(1);
            let total = b.total_s();
            let sh = share(input, total);
            let mut evidence = vec![
                ev(&format!("{many} per run"), num(n)),
                ev("different ones among them", num(distinct)),
                ev("time spent waiting", secs(total)),
                ev("share of the run", pct(sh)),
            ];
            if let Some(sample) = &primary.sample {
                evidence.push(ev("example", one_line(sample, 120)));
            }
            let name = &b.target.name;
            let (title, summary, estimate, effort) = if plays[0] == PlayKind::Cache {
                (
                    format!("{} {many} with {} observed parameter sets", num(n), num(distinct)),
                    format!(
                        "`{name}` contacts {waits_on} {} times. Check the source, permissions and freshness of each read. \
                         Preserve writes, errors and retries. Measure elapsed time and memory with a bounded cache.",
                        num(n)
                    ),
                    Estimate {
                        low: SURE_PART * sh,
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
                    Level::Low,
                )
            } else {
                // Caching is turned off: the cure left is one big call instead of many small ones.
                let nf = n as f64;
                (
                    format!("{} {many} where {} would do", num(n), CALLS_LEFT),
                    format!(
                        "`{name}` sends the same {one} {} times, and each one waits on {waits_on} by itself. \
                         Asking for everything the loop needs in a few big calls keeps the result the same and \
                         removes most of the waiting.",
                        num(n)
                    ),
                    Estimate {
                        low: sh * 0.5 * (1.0 - 1.0 / nf),
                        high: sh * (1.0 - CALLS_LEFT as f64 / nf),
                        confidence: Level::Medium,
                        basis: format!(
                            "{} {many} took {} ({} of the run). Batching leaves about {CALLS_LEFT} calls, so between half and nearly all of that wait goes away.",
                            num(n),
                            secs(total),
                            pct(sh)
                        ),
                    },
                    Level::Medium,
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

    const FILE: &str = "shop/prices.py";

    fn world(count: u64, distinct: Option<u64>, total_s: f64) -> World {
        let mut w = World::new(10.0);
        w.code(FILE, vec![sym("price_all", 5, 30).looping(8, 20).calls("db.execute", 12, 1, None)]);
        w.io(IoKind::Sql, count, total_s, (FILE, "price_all", 12), distinct);
        w
    }

    fn run(w: &World) -> Vec<Finding> {
        RepeatedIo.detect(&w.input())
    }

    #[test]
    fn repeated_queries_have_an_observed_wait_but_no_guaranteed_saving() {
        let found = run(&world(100, Some(4), 3.0));
        assert_eq!(found.len(), 1);
        let f = &found[0];
        assert_eq!(f.id, "repeated-io:shop/prices.py::price_all");
        assert_eq!(f.title, "100 database queries with 4 observed parameter sets");
        assert_eq!(target_ids(f), ["shop/prices.py::price_all"]);
        assert_eq!(f.plays, [PlayKind::Cache, PlayKind::BatchIo]);
        close(f.share, 0.3);
        close(f.estimate.high, f.share);
        close(f.estimate.low, 0.0);
        assert_eq!(f.estimate.confidence, Level::Low);
        assert!(f.summary.contains("freshness"));
        assert_readable(&found);
    }

    #[test]
    fn one_distinct_call_per_five_is_the_edge() {
        assert_eq!(run(&world(100, Some(20), 3.0)).len(), 1);
        assert!(run(&world(100, Some(21), 3.0)).is_empty());
    }

    #[test]
    fn four_calls_are_too_few() {
        assert!(run(&world(4, Some(1), 3.0)).is_empty());
        assert_eq!(run(&world(5, Some(1), 3.0)).len(), 1);
    }

    #[test]
    fn an_unknown_number_of_distinct_calls_is_not_enough() {
        assert!(run(&world(100, None, 3.0)).is_empty());
    }

    #[test]
    fn a_share_just_under_two_percent_is_too_small() {
        assert!(run(&world(100, Some(2), 0.19)).is_empty());
    }

    #[test]
    fn a_few_repeats_are_low_confidence() {
        assert_eq!(run(&world(10, Some(1), 3.0))[0].estimate.confidence, Level::Low);
    }

    #[test]
    fn repeats_with_no_loop_in_the_source_are_not_reported() {
        let mut w = World::new(10.0);
        w.code(FILE, vec![sym("price_all", 5, 30).calls("db.execute", 12, 0, None)]);
        w.io(IoKind::Sql, 100, 3.0, (FILE, "price_all", 12), Some(2));
        assert!(run(&w).is_empty());
    }

    #[test]
    fn a_loop_with_the_smell_and_identical_calls_that_cost_nothing_is_not_reported() {
        // Every mark in the source says "repeated query in a loop", but the calls took 0.05 s of 10.
        let mut w = World::new(10.0);
        w.code(
            FILE,
            vec![
                sym("price_all", 5, 30).looping(8, 20).calls("db.execute", 12, 1, None).smell(SmellKind::IoInLoop, 12),
            ],
        );
        w.io(IoKind::Sql, 100, 0.05, (FILE, "price_all", 12), Some(2));
        assert!(run(&w).is_empty());
        assert!(crate::detect(&w.input()).is_empty());
        // And with no measured calls at all, the smell alone is nothing.
        w.profile.io.clear();
        assert!(crate::detect(&w.input()).is_empty());
    }

    #[test]
    fn big_counts_have_separators() {
        let f = &run(&world(1500, Some(20), 3.0))[0];
        assert_eq!(f.title, "1,500 database queries with 20 observed parameter sets");
        assert!(f.summary.contains("1,500 times"), "{}", f.summary);
    }

    #[test]
    fn with_caching_turned_off_batching_is_the_cure_and_the_numbers_follow() {
        let mut w = world(100, Some(4), 3.0);
        w.config.plays.disabled = vec![PlayKind::Cache];
        let f = &run(&w)[0];
        assert_eq!(f.plays, [PlayKind::BatchIo]);
        close(f.estimate.low, 0.3 * 0.5 * (1.0 - 1.0 / 100.0));
        close(f.estimate.high, 0.3 * (1.0 - 2.0 / 100.0));
        assert_eq!(f.estimate.confidence, Level::Medium);
        assert_eq!(f.title, "100 database queries where 2 would do");
        assert!(f.summary.contains("big calls") && !f.summary.contains("Keeping the answers"), "{}", f.summary);
        assert!(f.estimate.basis.contains("Batching") && !f.estimate.basis.contains("memory"), "{}", f.estimate.basis);
        assert_readable(std::slice::from_ref(f));
    }

    #[test]
    fn a_site_without_a_line_is_low_confidence() {
        let mut w = world(100, Some(4), 3.0);
        w.profile.io[0].site_line = None;
        let mut s = sym("price_all", 5, 30).looping(8, 20).calls("db.execute", 12, 1, None);
        s = s.smell(SmellKind::IoInLoop, 12);
        w.graph.files[0].symbols[0] = s;
        let found = run(&w);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].estimate.confidence, Level::Low);
    }
}
