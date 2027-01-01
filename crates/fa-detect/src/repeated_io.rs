//! `repeated-io`: queries or requests with recurring parameter sets.

use crate::attrib::below_project;
use crate::ctx::{allowed, ev, finish, make_id, num, one_line, pct, place, secs, share, with_line};
use crate::io::bundles;
use crate::serialization::family;
use fa_core::finding::{Estimate, Finding, FindingStatus, Level, PlayKind};
use fa_core::profile::{IoGroup, IoKind};
use fa_core::traits::{DetectInput, Detector};

/// Five identical calls already waste a visible amount; fewer is just normal code.
pub const MIN_COUNT: u64 = 5;
/// At least this many calls per different parameter set: below that, the calls are mostly
/// different from each other and batching (`n-plus-one`) is the better story.
pub const REPEAT_FACTOR: u64 = 5;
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

/// The evidence label of a file that is read again and again.
pub(crate) const REREAD: &str = "reads of the same file";

/// Calls that turn the text of a file into data.
const PARSERS: [&str; 12] = [
    "json.load",
    "json.loads",
    "JSON.parse",
    "pickle.load",
    "pickle.loads",
    "yaml.load",
    "yaml.safe_load",
    "tomllib.load",
    "tomllib.loads",
    "csv.reader",
    "csv.DictReader",
    "ElementTree.parse",
];

/// One file read many times from one function. Reading alone is often cheap: what follows is the cost,
/// so where the function parses what it read, its measured time is the time that reading once would touch.
fn reread(input: &DetectInput<'_>) -> Vec<Finding> {
    let plays = allowed(input, &[PlayKind::Cache]);
    if plays.is_empty() {
        return Vec::new();
    }
    let p = input.profile;
    let parsing = below_project(p, |fs| family(fs).map(|_| ()), true);
    let mut out = Vec::new();
    for g in p.io.iter().filter(|g| g.kind == IoKind::FileRead && g.count >= MIN_COUNT) {
        let Some(site) = &g.site else { continue };
        let id = site.id();
        // The top level of a file is in no function of the code map, and its reads repeat all the same.
        let symbol = input.graph.find(&id);
        let top = matches!(site.name.as_str(), "(module)" | "<module>");
        let Some(file) = symbol.map(|(file, _)| file).or_else(|| input.graph.file(&site.file).filter(|_| top)) else {
            continue;
        };
        let symbol = symbol.map(|(_, symbol)| symbol);
        // A file written between the reads has to be read again.
        let written: u64 = p.io.iter().filter(|w| w.kind == IoKind::FileWrite && w.key == g.key).map(|w| w.count).sum();
        if written * REPEAT_FACTOR >= g.count {
            continue;
        }
        // The time of a whole top level is the time of the run, so only its reads are counted there.
        let parses = symbol.is_some_and(|s| s.calls.iter().any(|c| PARSERS.contains(&c.callee.as_str())));
        let at = p.functions.iter().position(|f| f.symbol.id() == id);
        let whole = at.map_or(0.0, |i| p.functions[i].total_s);
        let seconds = if parses { whole.max(g.total_s) } else { g.total_s };
        let sh = share(input, seconds);
        if sh < crate::MIN_SHARE {
            continue;
        }
        let parser_s: f64 =
            at.map_or(0.0, |i| parsing.iter().filter(|((o, ()), _)| *o as usize == i).map(|(_, s)| *s).sum());
        let name = symbol.map_or_else(|| format!("the top level of {}", file.path), |s| format!("`{}`", s.name));
        let what = one_line(&g.key, 80);
        let mut evidence = vec![ev(REREAD, num(g.count)), ev("time opening and reading", secs(g.total_s))];
        if parses {
            if parser_s > 0.0 {
                evidence.push(ev("time sampled inside the parser", secs(parser_s)));
            }
            evidence.push(ev(&format!("time in {name} altogether"), secs(whole)));
        }
        evidence.push(ev("share of the run", pct(sh)));
        let done = if parses { "read and parsed" } else { "read" };
        out.push(finish(Finding {
            id: make_id("repeated-io", &id),
            detector: "repeated-io".into(),
            title: format!("`{what}` is {done} {} times in {name}, {} of the run", num(g.count), pct(sh)),
            summary: format!(
                "The same file, `{what}`, is opened {} times in {name}{}. Reading it took {}; {} took {} ({} of the \
                 run). Reading it once and keeping the result does that work a single time.",
                num(g.count),
                if parses { " and parses it again after each" } else { "" },
                secs(g.total_s),
                if parses { "the function" } else { "that reading" },
                secs(seconds),
                pct(sh)
            ),
            workload: p.workload.clone(),
            targets: vec![with_line(input.graph, site)],
            locations: g
                .site_line
                .map(|l| place(&file.path, l, l, "reads the same file on every call"))
                .into_iter()
                .collect(),
            evidence,
            share: sh,
            estimate: Estimate {
                low: SURE_PART * sh,
                high: sh,
                confidence: Level::Low,
                basis: format!(
                    "{} reads of one file, {} of the run in the function that makes them. What one read and its \
                     parsing cost by themselves was not measured.",
                    num(g.count),
                    pct(sh)
                ),
            },
            effort: Level::Low,
            risk: Level::Medium,
            plays: plays.clone(),
            blockers: Vec::new(),
            status: FindingStatus::Open,
        }));
    }
    out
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
        let mut out = reread(input);
        let keep = |g: &IoGroup| {
            matches!(g.kind, IoKind::Sql | IoKind::Http) && repeats(g) && share(input, g.total_s) >= crate::MIN_SHARE
        };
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

    /// `rate` opens `rates.json` `count` times (45 ms of reading) and parses it: 3.6 s of 3.65 s.
    fn rates(count: u64, parses: bool) -> World {
        let mut w = World::new(3.65);
        let mut s = sym("rate", 6, 8);
        if parses {
            s = s.calls("json.load", 8, 0, None);
        }
        w.code(FILE, vec![s]);
        w.project(FILE, "rate", 3.0, 3.6);
        w.io(IoKind::FileRead, count, 0.045, (FILE, "rate", 7), None);
        w
    }

    #[test]
    fn a_file_parsed_again_and_again_is_charged_with_the_parsing() {
        let w = rates(220, true);
        let found = crate::detect(&w.input());
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].detector, "repeated-io");
        assert!(found[0].title.contains("read and parsed 220 times"), "{}", found[0].title);
        close(found[0].share, 3.6 / 3.65);
        assert_readable(&found);
    }

    #[test]
    fn a_file_read_again_at_the_top_level_is_named_with_its_line() {
        let mut w = World::new(2.0);
        w.code(FILE, vec![]);
        w.io(IoKind::FileRead, 3000, 1.4, (FILE, "(module)", 19), None);
        let found = crate::detect(&w.input());
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(found[0].title.contains("read 3,000 times in the top level of"), "{}", found[0].title);
        assert_eq!(found[0].locations[0].line, 19);
        close(found[0].share, 0.7);
    }

    #[test]
    fn a_file_read_again_without_a_parser_counts_only_the_reading() {
        assert!(run(&rates(220, false)).is_empty());
        assert!(run(&rates(4, true)).is_empty());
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
