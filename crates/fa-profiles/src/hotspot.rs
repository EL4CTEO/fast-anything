//! What a scan finds: functions, how much of the run they cost, and what they do besides computing.

use crate::util::{FastMap, SmallSeen};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::hash::BuildHasher;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Param {
    pub name: String,
    pub annotation: Option<String>,
    /// Default value as source text, e.g. "2" or "None".
    pub default: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Hotspot {
    pub file: String,
    pub line: u32,
    pub end_line: u32,
    pub name: String,
    pub qualname: String,
    pub kind: String,
    pub ncalls: u64,
    pub tottime: f64,
    pub cumtime: f64,
    /// Share of the run spent in this function, callees included.
    pub share: f64,
    /// Share of the run spent in this function's own body, excluding callees.
    pub self_share: f64,
    pub blockers: Vec<String>,
    /// Functions from the same file this one calls.
    pub calls: Vec<String>,
    /// Ruby: the module (or Object) whose method this is, as a Ruby expression.
    /// Python: the class of a @staticmethod.
    pub owner: Option<String>,
    /// The lines most of its time goes to, the calls it waits for included, and their share of the run.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub lines: Vec<(u32, f64)>,
}

/// The lines worth telling of a function that took `total`, with their share of `all`: the heaviest
/// first, without those that took little of it.
pub(crate) fn hottest(lines: impl IntoIterator<Item = (u32, f64)>, total: f64, all: f64) -> Vec<(u32, f64)> {
    let cmp = |a: &(u32, f64), b: &(u32, f64)| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0));
    let mut rows: Vec<(u32, f64)> = lines.into_iter().filter(|row| row.1 > 0.0 && row.1 >= total * 0.05).collect();
    if rows.len() > 5 {
        rows.select_nth_unstable_by(5, cmp);
        rows.truncate(5);
    }
    rows.sort_by(cmp);
    rows.into_iter().map(|(line, spent)| (line, (spent / all).min(1.0))).collect()
}

impl Hotspot {
    /// Nothing was found that the function does besides computing its result.
    pub fn portable(&self) -> bool {
        self.blockers.is_empty()
    }
}

/// Blockers about what a function does, not where it lives or what its signature looks like.
/// Its caller does the same thing through it, so it is no safer to cache or move than the helper.
/// The backends word them differently, so this lists each wording.
const PASSED_ON: [&str; 9] = [
    "does I/O",
    "changes interpreter state",
    "not deterministic",
    "writes global state",
    "writes static fields",
    "writes package-level variables",
    "writes instance, class or global variables",
    "uses global variables",
    "keeps static variables",
];

/// Python and Node only record calls to module-level functions, so there a call never means a method.
const MODULE_LEVEL_CALLS: [&str; 9] = [".py", ".js", ".mjs", ".cjs", ".jsx", ".ts", ".mts", ".cts", ".tsx"];

#[inline]
fn is_module_level_file(file: &str) -> bool {
    MODULE_LEVEL_CALLS.iter().any(|e| file.ends_with(e))
}

#[inline]
fn is_near_helper(caller: &Hotspot, candidate: &Hotspot, module_level: bool) -> bool {
    if module_level {
        candidate.kind == "function" && candidate.owner.is_none()
    } else {
        candidate.kind == caller.kind && candidate.owner == caller.owner
    }
}

#[inline]
fn ascii_lower_stack<'a>(text: &str, buf: &'a mut [u8; 64]) -> Option<&'a str> {
    let bytes = text.as_bytes();
    if bytes.len() > buf.len() || !bytes.is_ascii() {
        return None;
    }
    for (dst, &src) in buf[..bytes.len()].iter_mut().zip(bytes) {
        *dst = src.to_ascii_lowercase();
    }
    std::str::from_utf8(&buf[..bytes.len()]).ok()
}

/// A function that calls a helper with a [`PASSED_ON`] blocker gets that blocker too, through any
/// number of helpers, including ones blocked only by where they live. When a call may mean more than one function, one of them doing I/O is enough.
fn pass_on_helper_blockers(list: &mut [Hotspot]) {
    let n = list.len();
    if n == 0 {
        return;
    }
    // Track (owner_index, blocker_index) for each function's first PASSED_ON blocker without cloning strings.
    let mut passed_ref: Vec<Option<(u32, u32)>> = vec![None; n];
    let mut has_caller = false;
    for (i, h) in list.iter().enumerate() {
        if !h.calls.is_empty() {
            has_caller = true;
        }
        if let Some(k) = h.blockers.iter().position(|b| PASSED_ON.iter().any(|p| b.starts_with(p))) {
            passed_ref[i] = Some((i as u32, k as u32));
        }
    }
    let mut frontier: Vec<u32> = (0..n as u32).filter(|&j| passed_ref[j as usize].is_some()).collect();
    if !has_caller || frontier.is_empty() {
        return;
    }

    // Index functions once by (file_id, name) so every call lookup is O(1) instead of scanning `list`.
    let mut file_ids: FastMap<&str, usize> = FastMap::default();
    let mut file_meta: Vec<(bool, bool)> = Vec::new(); // (is_php, is_module_level)
    let mut exact_buckets: Vec<FastMap<&str, Vec<u32>>> = Vec::new();
    let mut php_buckets: Vec<FastMap<String, Vec<u32>>> = Vec::new();
    for (j, h) in list.iter().enumerate() {
        let fid = *file_ids.entry(h.file.as_str()).or_insert_with(|| {
            let id = file_meta.len();
            let is_php = h.file.ends_with(".php");
            file_meta.push((is_php, is_module_level_file(&h.file)));
            exact_buckets.push(FastMap::default());
            php_buckets.push(FastMap::default());
            id
        });
        let j = j as u32;
        if file_meta[fid].0 {
            php_buckets[fid].entry(h.name.to_ascii_lowercase()).or_default().push(j);
        } else {
            exact_buckets[fid].entry(h.name.as_str()).or_default().push(j);
        }
    }

    // Build a flat reverse call graph (caller, call_slot, next_edge) only for callers without a blocker yet.
    let mut head: Vec<u32> = vec![u32::MAX; n];
    let mut edges: Vec<(u32, u32, u32)> = Vec::new();
    let mut scratch: Vec<u32> = Vec::new();
    let mut php_buf = [0u8; 64];
    for (i, h) in list.iter().enumerate() {
        if passed_ref[i].is_some() || h.calls.is_empty() {
            continue;
        }
        let fid = file_ids[h.file.as_str()];
        let (is_php, module_level) = file_meta[fid];
        let caller = i as u32;
        for (slot, called) in h.calls.iter().enumerate() {
            let cands: &[u32] = if is_php {
                let trimmed = called.trim_start_matches('\\');
                if let Some(lower) = ascii_lower_stack(trimmed, &mut php_buf) {
                    php_buckets[fid].get(lower).map_or(&[], Vec::as_slice)
                } else {
                    php_buckets[fid].get(&trimmed.to_ascii_lowercase()).map_or(&[], Vec::as_slice)
                }
            } else {
                exact_buckets[fid].get(called.as_str()).map_or(&[], Vec::as_slice)
            };
            if cands.is_empty() {
                continue;
            }
            scratch.clear();
            let mut near_count = 0usize;
            for &j in cands {
                let g = &list[j as usize];
                if g.line == h.line && g.name == h.name {
                    continue;
                }
                scratch.push(j);
                if is_near_helper(h, g, module_level) {
                    near_count += 1;
                }
            }
            if scratch.is_empty() {
                continue;
            }
            let targets: &[u32] = if near_count == 0 || near_count == scratch.len() {
                &scratch
            } else {
                let mut write = 0usize;
                for read in 0..scratch.len() {
                    let j = scratch[read];
                    if is_near_helper(h, &list[j as usize], module_level) {
                        scratch[write] = j;
                        write += 1;
                    }
                }
                &scratch[..write]
            };
            let slot = slot as u32;
            for &target in targets {
                let t = target as usize;
                let edge_id = edges.len() as u32;
                edges.push((caller, slot, head[t]));
                head[t] = edge_id;
            }
        }
    }
    if edges.is_empty() {
        return;
    }

    // Multi-source layered BFS preserves exact wave order and lexicographically smallest (call_slot, target_idx).
    let mut best: Vec<(u32, u32)> = vec![(u32::MAX, u32::MAX); n];
    let mut next_frontier: Vec<u32> = Vec::new();
    let mut pending: Vec<(usize, u32, String)> = Vec::new();
    while !frontier.is_empty() {
        next_frontier.clear();
        for &src in &frontier {
            let mut e = head[src as usize];
            while e != u32::MAX {
                let (caller, slot, next) = edges[e as usize];
                e = next;
                let c = caller as usize;
                if passed_ref[c].is_some() {
                    continue;
                }
                let cand = (slot, src);
                let cur = best[c];
                if cur.0 == u32::MAX {
                    best[c] = cand;
                    next_frontier.push(caller);
                } else if cand < cur {
                    best[c] = cand;
                }
            }
        }
        if next_frontier.is_empty() {
            break;
        }
        pending.clear();
        for &caller in &next_frontier {
            let c = caller as usize;
            let (slot, src) = best[c];
            best[c] = (u32::MAX, u32::MAX);
            let (owner, blk_idx) = passed_ref[src as usize].unwrap_or_default();
            let base = list[owner as usize].blockers[blk_idx as usize].as_str();
            let verb = if base.starts_with("not ") { "is " } else { "" };
            pending.push((c, src, format!("calls {}, which {verb}{base}", list[c].calls[slot as usize])));
        }
        for (caller, _, msg) in pending.drain(..) {
            list[caller].blockers.push(msg);
            passed_ref[caller] = Some((caller as u32, (list[caller].blockers.len() - 1) as u32));
        }
        std::mem::swap(&mut frontier, &mut next_frontier);
    }
}

/// Fills in each function's share of the run and hands the effects of its helpers on to it.
pub fn rank(mut list: Vec<Hotspot>, wall: f64) -> Vec<Hotspot> {
    pass_on_helper_blockers(&mut list);
    for h in &mut list {
        h.share = if wall > 0.0 { (h.cumtime / wall).clamp(0.0, 1.0) } else { 0.0 };
        h.self_share = if wall > 0.0 { (h.tottime / wall).clamp(0.0, 1.0) } else { 0.0 };
    }
    list
}

/// Credits one stack sample to the app's methods on it. `frames` runs from where the sample stopped
/// outward; `None` is a frame outside the app (the runtime, a library).
///
/// A method's own time takes the samples that stopped in it or in library code it called: the nearest app
/// method up the stack pays for `List.Contains` or `ArrayList.contains`. Its total takes every sample it is
/// on, once however often it recurs.
pub(crate) fn credit<S: BuildHasher>(
    frames: impl IntoIterator<Item = Option<usize>>,
    count: u64,
    own: &mut HashMap<usize, u64, S>,
    total: &mut HashMap<usize, u64, S>,
) {
    let mut seen = SmallSeen::<usize>::new();
    for i in frames.into_iter().flatten() {
        if seen.is_empty() {
            *own.entry(i).or_default() += count;
        }
        if seen.insert(i) {
            *total.entry(i).or_default() += count;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn library_time_is_the_cost_of_the_app_method_that_called_it() {
        let (mut own, mut total) = (HashMap::new(), HashMap::new());
        // stopped in a library called by method 1, which method 0 called
        credit([None, None, Some(1), Some(0)], 90, &mut own, &mut total);
        // stopped in method 0 itself
        credit([Some(0), None], 6, &mut own, &mut total);
        // a library calls back into the app: the callback (2) pays, not the method that started it (1)
        credit([None, Some(2), None, Some(1), Some(0)], 3, &mut own, &mut total);
        // recursion: own time once, total once
        credit([Some(1), Some(1), Some(0)], 1, &mut own, &mut total);
        // no app method on the stack: nobody is charged
        credit([None, None], 50, &mut own, &mut total);
        assert_eq!((own.get(&0), own.get(&1), own.get(&2)), (Some(&6), Some(&91), Some(&3)));
        assert_eq!((total.get(&0), total.get(&1), total.get(&2)), (Some(&100), Some(&94), Some(&3)));
        // every sample with an app method on it is charged to exactly one method
        assert_eq!(own.values().sum::<u64>(), 100);
    }

    fn hs(name: &str, cumtime: f64, blocked: bool) -> Hotspot {
        Hotspot {
            name: name.into(),
            qualname: name.into(),
            file: "app.py".into(),
            cumtime,
            // a leaf by default: all its time is its own
            tottime: cumtime,
            blockers: if blocked { vec!["does I/O: print".into()] } else { vec![] },
            ..Default::default()
        }
    }

    #[test]
    fn rank_computes_the_share_of_the_run() {
        let ranked = rank(vec![hs("driver", 10.0, true), hs("leaf", 9.5, false)], 10.0);
        assert_eq!((named(&ranked, "driver").share, named(&ranked, "leaf").share), (1.0, 0.95));
        assert_eq!(rank(vec![hs("leaf", 9.5, false)], 0.0)[0].share, 0.0);
        let mut outer = hs("outer", 10.0, false);
        outer.tottime = 0.5;
        assert!((rank(vec![outer], 10.0)[0].self_share - 0.05).abs() < 1e-9);
    }

    fn calling(mut h: Hotspot, calls: &[&str]) -> Hotspot {
        h.calls = calls.iter().map(|c| c.to_string()).collect();
        h
    }

    fn blocked_by(mut h: Hotspot, blocker: &str) -> Hotspot {
        h.blockers = vec![blocker.into()];
        h
    }

    fn named<'a>(ranked: &'a [Hotspot], name: &str) -> &'a Hotspot {
        ranked.iter().find(|h| h.name == name).unwrap()
    }

    #[test]
    fn caller_of_a_helper_that_does_io_is_blocked() {
        // build_all spends its time waiting on run_tool's subprocess: so it cannot be cached
        let ranked = rank(
            vec![
                calling(hs("build_all", 9.9, false), &["checksum", "run_tool"]),
                blocked_by(hs("run_tool", 9.8, false), "does I/O: subprocess.run"),
                hs("checksum", 0.1, false),
            ],
            10.0,
        );
        let outer = named(&ranked, "build_all");
        assert!(!outer.portable());
        assert_eq!(outer.blockers, ["calls run_tool, which does I/O: subprocess.run"]);
    }

    #[test]
    fn helper_blockers_pass_up_a_chain_and_through_cycles() {
        let ranked = rank(
            vec![
                calling(hs("top", 10.0, false), &["mid"]),
                calling(hs("mid", 9.0, false), &["leaf", "top"]),
                blocked_by(hs("leaf", 8.0, false), "not deterministic: random.random"),
            ],
            10.0,
        );
        assert_eq!(named(&ranked, "mid").blockers, ["calls leaf, which is not deterministic: random.random"]);
        assert_eq!(
            named(&ranked, "top").blockers,
            ["calls mid, which calls leaf, which is not deterministic: random.random"]
        );
    }

    #[test]
    fn helper_blockers_pass_through_a_helper_blocked_only_by_where_it_lives() {
        let ranked = rank(
            vec![
                calling(hs("top", 10.0, false), &["mid"]),
                calling(blocked_by(hs("mid", 9.0, false), "nested function"), &["leaf"]),
                blocked_by(hs("leaf", 8.0, false), "does I/O: open"),
            ],
            10.0,
        );
        assert_eq!(named(&ranked, "top").blockers, ["calls mid, which calls leaf, which does I/O: open"]);
    }

    #[test]
    fn a_cycle_without_blockers_stays_portable() {
        let ranked = rank(vec![calling(hs("a", 10.0, false), &["b"]), calling(hs("b", 9.0, false), &["a"])], 10.0);
        assert!(ranked.iter().all(|h| h.portable()));
    }

    #[test]
    fn a_method_of_the_same_name_is_not_the_helper() {
        // `outer` calls the top-level `run`, not `Runner.run`, whichever the profiler listed first
        let function = |h: Hotspot| Hotspot { kind: "function".into(), ..h };
        let method = |h: Hotspot| Hotspot { kind: "method".into(), qualname: "Runner.run".into(), ..h };
        let outer = || function(calling(hs("outer", 10.0, false), &["run"]));
        let ranked = rank(
            vec![
                outer(),
                method(blocked_by(hs("run", 5.0, false), "does I/O: print")),
                function(hs("run", 0.1, false)),
            ],
            10.0,
        );
        assert!(named(&ranked, "outer").portable());
        let ranked = rank(
            vec![
                outer(),
                method(hs("run", 5.0, false)),
                function(blocked_by(hs("run", 0.1, false), "does I/O: subprocess.run")),
            ],
            10.0,
        );
        assert_eq!(named(&ranked, "outer").blockers, ["calls run, which does I/O: subprocess.run"]);
    }

    #[test]
    fn in_python_a_bare_call_from_a_staticmethod_means_the_module_level_function() {
        let static_in_text = |h: Hotspot| Hotspot { kind: "method".into(), owner: Some("Text".into()), ..h };
        let ranked = rank(
            vec![
                static_in_text(calling(hs("clean", 10.0, false), &["norm"])),
                static_in_text(hs("norm", 5.0, false)),
                Hotspot { kind: "function".into(), ..blocked_by(hs("norm", 0.1, false), "does I/O: open") },
            ],
            10.0,
        );
        assert_eq!(named(&ranked, "clean").blockers, ["calls norm, which does I/O: open"]);
    }

    #[test]
    fn each_backends_wording_passes_on() {
        for (file, blocker) in [
            ("App.java", "writes static fields"),
            ("Program.cs", "writes static fields"),
            ("main.go", "writes package-level variables"),
            ("app.rb", "writes instance, class or global variables"),
            ("app.php", "uses global variables"),
            ("main.c", "keeps static variables"),
            ("app.py", "writes global state"),
        ] {
            let at = |h: Hotspot| Hotspot { file: file.into(), ..h };
            let ranked = rank(
                vec![at(calling(hs("outer", 10.0, false), &["bump"])), at(blocked_by(hs("bump", 9.0, false), blocker))],
                10.0,
            );
            assert_eq!(named(&ranked, "outer").blockers, [format!("calls bump, which {blocker}")], "{file}");
        }
    }

    #[test]
    fn signature_and_ruby_super_blockers_do_not_pass_on() {
        for blocker in ["calls super", "returns nothing (void)", "takes vararg"] {
            let ranked = rank(
                vec![calling(hs("outer", 10.0, false), &["inner"]), blocked_by(hs("inner", 9.0, false), blocker)],
                10.0,
            );
            assert!(named(&ranked, "outer").portable(), "{blocker}");
        }
    }

    #[test]
    fn php_helper_names_ignore_case_and_a_leading_backslash() {
        for called in ["runtool", "\\runTool"] {
            let php = |h: Hotspot| Hotspot { file: "app.php".into(), ..h };
            let ranked = rank(
                vec![
                    php(calling(hs("outer", 10.0, false), &[called])),
                    php(blocked_by(hs("runTool", 9.0, false), "does I/O: exec")),
                ],
                10.0,
            );
            assert!(!named(&ranked, "outer").portable(), "{called}");
        }
    }

    #[test]
    fn credit_deduplicates_past_inline_capacity() {
        let (mut own, mut total) = (HashMap::new(), HashMap::new());
        let frames: Vec<Option<usize>> = (0..32).map(Some).chain([Some(0), Some(10), Some(31), None]).collect();
        credit(frames, 5, &mut own, &mut total);
        assert_eq!(own.get(&0), Some(&5));
        assert_eq!(own.len(), 1);
        assert_eq!(total.len(), 32);
        assert!(total.values().all(|&v| v == 5));
    }

    #[test]
    fn helper_blockers_propagate_over_long_chain_and_match_wave_semantics() {
        let n = 300;
        let mut list = Vec::with_capacity(n);
        for i in 0..n - 1 {
            let name = format!("f{i}");
            let next = format!("f{}", i + 1);
            list.push(Hotspot { line: (i + 1) as u32, ..calling(hs(&name, 1.0, false), &[&next]) });
        }
        list.push(Hotspot { line: n as u32, ..blocked_by(hs(&format!("f{}", n - 1), 1.0, false), "does I/O: socket") });
        let ranked = rank(list, 10.0);
        assert!(ranked.iter().all(|h| !h.portable()));
        assert!(ranked[0].blockers[0].starts_with("calls f1, which calls f2, which"));
        assert!(ranked[0].blockers[0].ends_with("does I/O: socket"));

        // Multi-wave tie-breaking: caller has calls [a, b]; `a` reaches blocker in 2 hops, `b` in 1 hop.
        // Wave 1 must pick `b` (1 hop) before `a` (2 hops) is resolved.
        let ranked = rank(
            vec![
                Hotspot { line: 1, ..calling(hs("entry", 1.0, false), &["slow_mid", "fast_io"]) },
                Hotspot { line: 2, ..calling(hs("slow_mid", 1.0, false), &["slow_io"]) },
                blocked_by(hs("fast_io", 1.0, false), "writes global state: g1"),
                blocked_by(hs("slow_io", 1.0, false), "does I/O: disk"),
            ],
            10.0,
        );
        assert_eq!(named(&ranked, "entry").blockers, ["calls fast_io, which writes global state: g1"]);

        // Overload tie-breaking within a single call name: lower index blocked target wins.
        let ranked = rank(
            vec![
                Hotspot { line: 1, ..calling(hs("entry", 1.0, false), &["ov"]) },
                Hotspot { line: 2, ..blocked_by(hs("ov", 1.0, false), "does I/O: first") },
                Hotspot { line: 3, ..blocked_by(hs("ov", 1.0, false), "writes global state: second") },
            ],
            10.0,
        );
        assert_eq!(named(&ranked, "entry").blockers, ["calls ov, which does I/O: first"]);
    }
}
