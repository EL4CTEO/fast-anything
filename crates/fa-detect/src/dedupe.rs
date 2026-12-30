//! Two findings that explain the same measured time are one finding: the better one stays and
//! carries the other's evidence, plays, places and targets. Findings that explain different time
//! are all kept, even when they sit on one call chain. Afterwards no more than the whole run is
//! ever claimed.

use crate::MIN_SHARE;
use crate::ctx::{ev, pct};
use crate::reach::{Claim, Reach};
use fa_core::Graph;
use fa_core::finding::Finding;

fn absorb(keep: &mut Finding, other: Finding) {
    if other.detector == keep.detector {
        // The same story about another function: its numbers, under the same labels, would only blur
        // the ones that count.
        if let Some(t) = other.targets.first() {
            keep.evidence.push(ev("the same time also shows in", format!("`{}` ({})", t.name, pct(other.share))));
        }
    } else {
        keep.evidence.push(ev("also explained by", other.detector.clone()));
        for e in other.evidence {
            keep.evidence.push(ev(&format!("{}: {}", other.detector, e.label), e.value));
        }
    }
    for p in other.plays {
        if !keep.plays.contains(&p) {
            keep.plays.push(p);
        }
    }
    for l in other.locations {
        if !keep.locations.contains(&l) {
            keep.locations.push(l);
        }
    }
    // The cure of the absorbed finding may be applied to its own function, so a fix has to
    // preserve that one too. The better finding's targets stay first.
    for t in other.targets {
        if !keep.targets.iter().any(|k| k.id() == t.id()) {
            keep.targets.push(t);
        }
    }
}

/// Merges findings that explain the same time (see [`Claim::same_time`]). `sorted` must be in the
/// order findings are listed in (best first), so the better one of two is always the one kept.
pub(crate) fn dedupe(sorted: Vec<Finding>, graph: &Graph) -> Vec<Finding> {
    let reach = Reach::new(graph);
    let mut kept: Vec<(Finding, Claim)> = Vec::new();
    for f in sorted {
        let claim = Claim::new(&f, &reach);
        match kept.iter().position(|(_, k)| k.same_time(&claim)) {
            Some(at) => absorb(&mut kept[at].0, f),
            None => kept.push((f, claim)),
        }
    }
    kept.into_iter().map(|(f, _)| f).collect()
}

/// Makes the findings, best first, claim at most the whole run between them. A finding that does
/// not fit is cut down to what is left (its range shrinks with it, and it says so); one that is
/// left with less than the smallest share worth reporting is dropped.
pub(crate) fn fit_to_run(sorted: Vec<Finding>) -> Vec<Finding> {
    let mut used: f64 = 0.0;
    let mut out = Vec::new();
    for mut f in sorted {
        let room = (1.0 - used).max(0.0);
        if f.share > room + 1e-9 {
            if room < MIN_SHARE {
                continue;
            }
            let scale = room / f.share;
            f.estimate.low *= scale;
            f.estimate.high *= scale;
            f.share = room;
            f.evidence.push(ev(
                "share cut down",
                format!("to {}, because other findings already account for the rest of the run", pct(room)),
            ));
        }
        used += f.share;
        out.push(f);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testkit::{chain_graph, close};
    use fa_core::SymbolRef;
    use fa_core::finding::{Estimate, Evidence, Level, PlayKind};

    fn finding(detector: &str, target: &str, mid: f64, play: PlayKind) -> Finding {
        Finding {
            id: format!("{detector}:a.py::{target}"),
            detector: detector.into(),
            targets: vec![SymbolRef::new("a.py", target, 1)],
            share: mid,
            estimate: Estimate { low: mid, high: mid, confidence: Level::High, basis: String::new() },
            plays: vec![play],
            evidence: vec![Evidence::new("seen", detector)],
            effort: Level::Low,
            risk: Level::Low,
            ..Finding::default()
        }
    }

    /// `outer` calls `inner`; `lone` calls nothing.
    fn graph() -> Graph {
        let mut g = chain_graph(&["outer", "inner"]);
        g.files[0].symbols.push(fa_core::graph::Symbol { name: "lone".into(), ..Default::default() });
        g
    }

    #[test]
    fn two_findings_about_the_same_waiting_become_one_with_both_cures() {
        let a = finding("repeated-io", "outer", 0.3, PlayKind::Cache);
        let b = finding("n-plus-one", "outer", 0.2, PlayKind::BatchIo);
        let out = dedupe(vec![a, b], &graph());
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].detector, "repeated-io");
        assert_eq!(out[0].plays, [PlayKind::Cache, PlayKind::BatchIo]);
        assert!(out[0].evidence.iter().any(|e| e.label == "also explained by" && e.value == "n-plus-one"));
        assert!(out[0].evidence.iter().any(|e| e.label == "n-plus-one: seen"));
        close(out[0].share, 0.3);
    }

    #[test]
    fn two_findings_of_one_kind_do_not_repeat_their_numbers() {
        let a = finding("repeated-call", "outer", 0.3, PlayKind::Cache);
        let b = finding("repeated-call", "inner", 0.2, PlayKind::Cache);
        let out = dedupe(vec![a, b], &graph());
        let told: Vec<String> = out[0].evidence.iter().map(|e| format!("{}={}", e.label, e.value)).collect();
        assert_eq!(told, ["seen=repeated-call", "the same time also shows in=`inner` (20%)"]);
    }

    #[test]
    fn a_target_reachable_from_another_counts_as_the_same_computing() {
        let a = finding("hot-compute", "outer", 0.3, PlayKind::Algorithm);
        let b = finding("repeated-call", "inner", 0.2, PlayKind::Cache);
        let out = dedupe(vec![a.clone(), b.clone()], &graph());
        assert_eq!(out.len(), 1);
        // Both functions are named, the better finding's first.
        let ids: Vec<String> = out[0].targets.iter().map(SymbolRef::id).collect();
        assert_eq!(ids, ["a.py::outer", "a.py::inner"]);
        // The other way round too: the better finding is the inner one.
        let out = dedupe(vec![b, a], &graph());
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].detector, "repeated-call");
        assert_eq!(out[0].targets[0].id(), "a.py::inner");
    }

    #[test]
    fn waits_at_different_sites_on_one_call_chain_are_all_kept() {
        let names: Vec<String> = (0..30).map(|i| format!("f{i}")).collect();
        let refs: Vec<&str> = names.iter().map(String::as_str).collect();
        let g = chain_graph(&refs);
        let all: Vec<Finding> = names.iter().map(|n| finding("n-plus-one", n, 0.02, PlayKind::BatchIo)).collect();
        let out = dedupe(all, &g);
        assert_eq!(out.len(), 30);
        assert!(out.iter().all(|f| f.targets.len() == 1 && f.evidence.len() == 1));
    }

    #[test]
    fn waiting_and_computing_in_the_same_function_are_both_kept() {
        let a = finding("n-plus-one", "outer", 0.3, PlayKind::BatchIo);
        let b = finding("serialization", "outer", 0.2, PlayKind::SwapDependency);
        assert_eq!(dedupe(vec![a, b], &graph()).len(), 2);
    }

    #[test]
    fn unrelated_functions_are_both_kept() {
        let a = finding("hot-compute", "outer", 0.3, PlayKind::Algorithm);
        let b = finding("hot-compute", "lone", 0.2, PlayKind::Algorithm);
        assert_eq!(dedupe(vec![a, b], &graph()).len(), 2);
    }

    #[test]
    fn findings_with_no_targets_never_merge_by_target() {
        let mut a = finding("slow-startup", "x", 0.3, PlayKind::Startup);
        let mut b = finding("slow-tests", "y", 0.2, PlayKind::TestSpeed);
        a.targets.clear();
        b.targets.clear();
        assert_eq!(dedupe(vec![a, b], &graph()).len(), 2);
    }

    #[test]
    fn the_same_id_twice_is_one_finding() {
        let a = finding("hot-compute", "lone", 0.3, PlayKind::Algorithm);
        assert_eq!(dedupe(vec![a.clone(), a], &graph()).len(), 1);
    }

    #[test]
    fn a_big_code_map_and_many_findings_are_fast() {
        let names: Vec<String> = (0..4000).map(|i| format!("f{i}")).collect();
        let refs: Vec<&str> = names.iter().map(String::as_str).collect();
        let g = chain_graph(&refs);
        let all: Vec<Finding> =
            names.iter().step_by(130).map(|n| finding("hot-compute", n, 0.02, PlayKind::Algorithm)).collect();
        let count = all.len();
        let began = std::time::Instant::now();
        // Each one reaches the next: they are all the same computing, so one stays.
        assert_eq!(dedupe(all, &g).len(), 1, "{count} findings");
        assert!(began.elapsed().as_secs() < 5, "{:?}", began.elapsed());
    }

    #[test]
    fn findings_that_do_not_fit_in_the_run_are_cut_down_not_dropped_whole() {
        let a = finding("n-plus-one", "outer", 0.7, PlayKind::BatchIo);
        let b = finding("serialization", "lone", 0.6, PlayKind::SwapDependency);
        let c = finding("hot-compute", "inner", 0.5, PlayKind::Algorithm);
        let out = fit_to_run(vec![a, b, c]);
        assert_eq!(out.len(), 2, "nothing is left for the third");
        close(out[0].share, 0.7);
        close(out[1].share, 0.3);
        close(out[1].estimate.high, 0.3);
        assert!(out[1].evidence.iter().any(|e| e.label == "share cut down"));
        close(out.iter().map(|f| f.share).sum::<f64>(), 1.0);
    }

    #[test]
    fn a_finding_that_fits_is_left_alone() {
        let a = finding("n-plus-one", "outer", 0.4, PlayKind::BatchIo);
        let out = fit_to_run(vec![a.clone()]);
        assert_eq!(out, [a]);
    }
}
