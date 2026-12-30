//! What a scan finds: functions, how much of the run they cost, and whether they can move to Rust.

use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

/// Functions under this share of the run aren't worth porting. It applies to the time a port can
/// actually speed up (the function's own body, plus helpers it covers) as well as to its total.
pub const WORTH_IT: f64 = 0.02;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Param {
    pub name: String,
    pub annotation: Option<String>,
    /// Default value as source text, e.g. "2" or "None".
    pub default: Option<String>,
    /// Keyword-only (after `*` in Python; Ruby's keyword arguments).
    pub kwonly: bool,
    /// Takes the remaining positional arguments, as one array (Ruby's `*rest`, Python's `*args`).
    pub splat: bool,
    /// Takes the remaining keyword arguments, as one mapping (Python's `**kwargs`).
    pub kwsplat: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Hotspot {
    pub id: String,
    pub file: String,
    pub line: u32,
    pub end_line: u32,
    pub name: String,
    pub qualname: String,
    pub module: Option<String>,
    pub kind: String,
    pub ncalls: u64,
    pub tottime: f64,
    pub cumtime: f64,
    /// Share of the run spent in this function, callees included.
    pub share: f64,
    /// Share of the run spent in this function's own body, excluding callees.
    pub self_share: f64,
    /// Share of the run in this function's own body plus the bodies of the helpers it covers: the
    /// time a port can speed up. None in state saved before it was stored.
    pub own_share: Option<f64>,
    /// 0 = can't be ported, 1 = ideal candidate.
    pub portability: f64,
    pub score: f64,
    pub blockers: Vec<String>,
    pub warnings: Vec<String>,
    pub params: Vec<Param>,
    pub returns: Option<String>,
    pub source: String,
    /// Functions from the same file this one calls.
    pub calls: Vec<String>,
    /// A portable caller that takes about as long: porting it covers this one too,
    /// and saves a Python/JS -> Rust crossing per call.
    pub covered_by: Option<String>,
    /// Ruby: the module (or Object) whose method this is, as a Ruby expression.
    /// Python: the class of a @staticmethod.
    pub owner: Option<String>,
    /// Python: dataclasses and NamedTuples from the same file that the signature uses, with their fields.
    pub records: std::collections::BTreeMap<String, Vec<Param>>,
    /// The lines most of its time goes to, the calls it waits for included, and their share of the run.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub lines: Vec<(u32, f64)>,
}

/// The lines worth telling of a function that took `total`, with their share of `all`: the heaviest
/// first, without those that took little of it.
pub(crate) fn hottest(lines: impl IntoIterator<Item = (u32, f64)>, total: f64, all: f64) -> Vec<(u32, f64)> {
    let mut rows: Vec<(u32, f64)> = lines.into_iter().filter(|row| row.1 > 0.0 && row.1 >= total * 0.05).collect();
    rows.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
    rows.truncate(5);
    rows.into_iter().map(|(line, spent)| (line, (spent / all).min(1.0))).collect()
}

impl Hotspot {
    pub fn portable(&self) -> bool {
        self.blockers.is_empty()
    }

    pub fn worth_it(&self) -> bool {
        self.portable() && self.covered_by.is_none() && self.share >= WORTH_IT && !self.in_callees()
    }

    /// How good a pick this is among overloads, which share an id: 0 the one worth porting, 1 one that can be
    /// ported, 2 neither.
    pub fn pick_order(&self) -> u8 {
        if self.worth_it() {
            0
        } else if self.portable() {
            1
        } else {
            2
        }
    }

    /// Most of the time is in calls this function makes that a port can't take along (a database,
    /// the network, a library), not in its own body.
    pub fn in_callees(&self) -> bool {
        self.own_share.is_some_and(|own| own < WORTH_IT)
    }

    /// Share of `wall` spent in this function's own body (excludes callees), falling back to
    /// `tottime / wall` for state saved before `self_share` was stored.
    pub fn effective_self_share(&self, wall: f64) -> f64 {
        if self.self_share > 0.0 {
            self.self_share
        } else if wall > 0.0 && self.tottime > 0.0 {
            (self.tottime / wall).clamp(0.0, 1.0)
        } else {
            0.0
        }
    }

    /// Why it isn't worth porting, if it isn't.
    pub fn why_not(&self) -> Option<String> {
        if let Some(by) = &self.covered_by {
            Some(format!("covered by {by}"))
        } else if let Some(b) = self.blockers.first() {
            Some(b.clone())
        } else if self.share < WORTH_IT {
            Some(format!(
                "too small to matter ({:.1}% of the run, {:.0}% needed)",
                self.share * 100.0,
                WORTH_IT * 100.0
            ))
        } else {
            self.own_share.filter(|&own| own < WORTH_IT).map(|own| {
                format!(
                    "time is in its callees or I/O, not its own code ({:.1}% self of {:.1}% total, {:.0}% needed)",
                    own * 100.0,
                    self.share * 100.0,
                    WORTH_IT * 100.0
                )
            })
        }
    }
}

/// Blockers about what a function does, not where it lives or what its signature looks like.
/// A helper with one of these can't be ported inside its caller either: the Rust copy would have to do
/// the same thing, and verify only compares results, so a port that skipped it would still pass.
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

/// Whether `called`, as written at a call site in `file`, is the name `name`.
/// PHP function and method names are case-insensitive and may be written `\name`.
fn same_name(file: &str, called: &str, name: &str) -> bool {
    if file.ends_with(".php") { called.trim_start_matches('\\').eq_ignore_ascii_case(name) } else { called == name }
}

/// Python and Node only record calls to module-level functions, so there a call never means a method.
const MODULE_LEVEL_CALLS: [&str; 9] = [".py", ".js", ".mjs", ".cjs", ".jsx", ".ts", ".mts", ".cts", ".tsx"];

/// Indices of the functions a call to `called` from `caller` may mean: same file, same name, never the
/// caller itself (an overload shares its name, not its line). When some of them are also the closer
/// match, only those: in Python and Node a module-level function, elsewhere one with the caller's kind
/// and owner, so a method of the caller's own class over one of another class. Overloads all stay in.
fn helper_indices(list: &[Hotspot], caller: &Hotspot, called: &str) -> Vec<usize> {
    let all: Vec<usize> = (0..list.len())
        .filter(|&j| {
            let g = &list[j];
            g.file == caller.file
                && same_name(&caller.file, called, &g.name)
                && !(g.line == caller.line && g.name == caller.name)
        })
        .collect();
    let module_level = MODULE_LEVEL_CALLS.iter().any(|e| caller.file.ends_with(e));
    let near: Vec<usize> = all
        .iter()
        .copied()
        .filter(|&j| {
            let g = &list[j];
            if module_level {
                g.kind == "function" && g.owner.is_none()
            } else {
                g.kind == caller.kind && g.owner == caller.owner
            }
        })
        .collect();
    if near.is_empty() { all } else { near }
}

/// The functions a call to `called` from `caller` may mean (see [`helper_indices`]).
/// `rank` and `port` both find helpers through this.
pub fn helpers_named<'a>(list: &'a [Hotspot], caller: &Hotspot, called: &str) -> Vec<&'a Hotspot> {
    helper_indices(list, caller, called).into_iter().map(|j| &list[j]).collect()
}

/// A function that calls a helper with a [`PASSED_ON`] blocker gets that blocker too, through any
/// number of helpers, including ones blocked only by where they live (they're ported inside the caller
/// all the same). When a call may mean more than one function, one of them doing I/O is enough.
fn pass_on_helper_blockers(list: &mut [Hotspot]) {
    // what each function passes on to its callers, if anything
    let mut passed: Vec<Option<String>> =
        list.iter().map(|h| h.blockers.iter().find(|b| PASSED_ON.iter().any(|p| b.starts_with(p))).cloned()).collect();
    loop {
        let mut found = Vec::new();
        for (i, h) in list.iter().enumerate().filter(|(i, _)| passed[*i].is_none()) {
            let hit = h.calls.iter().find_map(|called| {
                let b = helper_indices(list, h, called).into_iter().find_map(|j| passed[j].as_ref())?;
                let verb = if b.starts_with("not ") { "is " } else { "" };
                Some(format!("calls {called}, which {verb}{b}"))
            });
            if let Some(blocker) = hit {
                found.push((i, blocker));
            }
        }
        if found.is_empty() {
            return;
        }
        for (i, blocker) in found {
            list[i].blockers.push(blocker.clone());
            passed[i] = Some(blocker);
        }
    }
}

/// Functions that call each other (a recursive-descent parser's expr, term and factor) take about the
/// same share and each calls the next, so each would be covered by another and none would be left to
/// port. In every such ring the one with the biggest share, the first listed on a tie, stays uncovered:
/// it's the way in, and the others are still ported inside it. `covers[i]` is the function covering `i`.
fn uncover_one_per_ring(covers: &mut [Option<usize>], list: &[Hotspot]) {
    let mut done = vec![false; covers.len()];
    for start in 0..covers.len() {
        let mut path = Vec::new();
        let mut at = Some(start);
        while let Some(i) = at.filter(|&i| !done[i] && !path.contains(&i)) {
            path.push(i);
            at = covers[i];
        }
        // the walk stopped on its own path: from there on it's a ring
        if let Some(from) = at.and_then(|i| path.iter().position(|&p| p == i)) {
            let keep =
                path[from..].iter().copied().min_by(|&a, &b| list[b].share.total_cmp(&list[a].share).then(a.cmp(&b)));
            if let Some(keep) = keep {
                covers[keep] = None;
            }
        }
        for i in path {
            done[i] = true;
        }
    }
}

/// Give each function an id and a score (time share x portability), best first.
pub fn rank(mut list: Vec<Hotspot>, wall: f64) -> Vec<Hotspot> {
    pass_on_helper_blockers(&mut list);
    for h in &mut list {
        h.id = match h.module.as_deref() {
            Some(m) if m != "__main__" => format!("{m}.{}", h.qualname),
            _ => format!("{}:{}", h.file, h.qualname),
        };
        h.share = if wall > 0.0 { (h.cumtime / wall).clamp(0.0, 1.0) } else { 0.0 };
        h.self_share = if wall > 0.0 { (h.tottime / wall).clamp(0.0, 1.0) } else { 0.0 };
        h.portability = if h.portable() { h.portability.clamp(0.0, 1.0) } else { 0.0 };
        h.score = h.share * h.portability;
    }
    // Prefer the outermost portable function: one call into Rust instead of one per inner call.
    // A helper blocked only by where it lives or its signature is also covered by its portable caller.
    let mut covers: Vec<Option<usize>> = (0..list.len())
        .map(|i| {
            let h = &list[i];
            if h.blockers.iter().any(|b| PASSED_ON.iter().any(|p| b.starts_with(p))) {
                return None;
            }
            (0..list.len())
                .filter(|&j| {
                    let g = &list[j];
                    g.portable()
                        && j != i
                        && g.share >= 0.9 * h.share
                        && g.calls.iter().any(|c| helper_indices(&list, g, c).contains(&i))
                })
                .max_by(|&a, &b| list[a].share.total_cmp(&list[b].share))
        })
        .collect();
    uncover_one_per_ring(&mut covers, &list);
    // A function's own time counts for the outermost function that covers it.
    let mut own = vec![0.0; list.len()];
    for i in 0..list.len() {
        let mut root = i;
        for _ in 0..list.len() {
            match covers[root] {
                Some(j) => root = j,
                None => break,
            }
        }
        own[root] += list[i].self_share;
    }
    for (h, own) in list.iter_mut().zip(own) {
        h.own_share = Some(own);
    }
    for (i, cover) in covers.into_iter().enumerate() {
        if let Some(j) = cover {
            list[i].covered_by = Some(list[j].id.clone());
            list[i].score = 0.0;
        }
    }
    list.sort_by(|a, b| b.score.total_cmp(&a.score).then(b.share.total_cmp(&a.share)));
    best_overload_first(&mut list);
    list
}

/// Overloads share an id, and whatever looks a function up by id takes the first one listed. So among
/// functions with the same id, the one worth porting (else one that can be ported) takes the earliest of
/// their places; the rest of the order stays.
fn best_overload_first(list: &mut [Hotspot]) {
    let mut places: std::collections::HashMap<&str, Vec<usize>> = std::collections::HashMap::new();
    for (i, h) in list.iter().enumerate() {
        places.entry(h.id.as_str()).or_default().push(i);
    }
    let shared: Vec<Vec<usize>> = places.into_values().filter(|p| p.len() > 1).collect();
    for places in shared {
        let mut group: Vec<Hotspot> = places.iter().map(|&i| std::mem::take(&mut list[i])).collect();
        group.sort_by_key(Hotspot::pick_order);
        for (&i, h) in places.iter().zip(group) {
            list[i] = h;
        }
    }
}

/// Credits one stack sample to the app's methods on it. `frames` runs from where the sample stopped
/// outward; `None` is a frame outside the app (the runtime, a library).
///
/// A method's own time takes the samples that stopped in it or in library code it called: the nearest app
/// method up the stack pays for `List.Contains` or `ArrayList.contains`. Its total takes every sample it is
/// on, once however often it recurs.
pub(crate) fn credit(
    frames: impl IntoIterator<Item = Option<usize>>,
    count: u64,
    own: &mut HashMap<usize, u64>,
    total: &mut HashMap<usize, u64>,
) {
    let mut seen = HashSet::new();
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

    fn hs(name: &str, module: Option<&str>, cumtime: f64, portability: f64, blocked: bool) -> Hotspot {
        Hotspot {
            name: name.into(),
            qualname: name.into(),
            file: "app.py".into(),
            module: module.map(Into::into),
            cumtime,
            // a leaf by default: all its time is its own
            tottime: cumtime,
            portability,
            blockers: if blocked { vec!["does I/O: print".into()] } else { vec![] },
            ..Default::default()
        }
    }

    #[test]
    fn outer_loop_covers_inner_function() {
        let mut outer = hs("find_duplicates", Some("fuzzy"), 9.9, 1.0, false);
        outer.calls = vec!["lev".into()];
        let ranked = rank(vec![hs("lev", Some("fuzzy"), 9.5, 1.0, false), outer], 10.0);
        assert_eq!(ranked[0].id, "fuzzy.find_duplicates");
        assert_eq!(ranked[1].covered_by.as_deref(), Some("fuzzy.find_duplicates"));
        assert!(!ranked[1].worth_it());
    }

    #[test]
    fn time_in_callees_is_not_worth_porting() {
        // 60% of the run is inside the function, but only 0.2% in its own body: the rest is a database
        let mut query = hs("fetch_rows", Some("app"), 6.0, 1.0, false);
        query.tottime = 0.02;
        let ranked = rank(vec![query], 10.0);
        assert!(!ranked[0].worth_it() && ranked[0].in_callees());
        let why = ranked[0].why_not().unwrap();
        assert!(why.starts_with("time is in its callees or I/O") && why.contains("0.2% self of 60.0% total"), "{why}");
    }

    #[test]
    fn self_time_of_covered_helpers_counts_for_their_caller() {
        // the driver's own body is 0.1%, but the helper it covers is 59%: porting the driver ports both
        let mut driver = hs("driver", Some("app"), 6.0, 1.0, false);
        driver.tottime = 0.01;
        driver.calls = vec!["lev".into()];
        let mut lev = hs("lev", Some("app"), 5.9, 1.0, false);
        lev.tottime = 5.9;
        let ranked = rank(vec![lev, driver], 10.0);
        assert_eq!(ranked[0].id, "app.driver");
        assert!(ranked[0].worth_it(), "{:?}", ranked[0].own_share);
        assert!((ranked[0].own_share.unwrap() - 0.591).abs() < 1e-9);
        // state saved before own_share existed keeps its old verdict
        let legacy = Hotspot { share: 0.5, self_share: 0.0, ..Hotspot::default() };
        assert!(legacy.own_share.is_none() && legacy.worth_it());
    }

    #[test]
    fn rank_computes_self_and_total_shares() {
        let mut driver = hs("driver", Some("app"), 10.0, 1.0, true);
        driver.tottime = 0.5;
        let mut leaf = hs("leaf", Some("app"), 9.5, 1.0, false);
        leaf.tottime = 9.5;
        let ranked = rank(vec![driver, leaf], 10.0);
        assert_eq!(ranked[0].id, "app.leaf");
        assert!((ranked[0].share - 0.95).abs() < 1e-9);
        assert!((ranked[0].self_share - 0.95).abs() < 1e-9);
        assert_eq!(ranked[1].id, "app.driver");
        assert!((ranked[1].share - 1.0).abs() < 1e-9);
        assert!((ranked[1].self_share - 0.05).abs() < 1e-9);
        assert!((ranked[1].effective_self_share(10.0) - 0.05).abs() < 1e-9);

        let legacy = Hotspot { tottime: 2.5, cumtime: 5.0, share: 0.5, ..Hotspot::default() };
        assert!((legacy.effective_self_share(10.0) - 0.25).abs() < 1e-9);
    }

    #[test]
    fn portable_beats_bigger_but_blocked() {
        let ranked = rank(
            vec![
                hs("main", Some("__main__"), 10.0, 1.0, true),
                hs("lev", Some("fuzzy"), 9.0, 1.0, false),
                hs("norm", Some("fuzzy"), 0.1, 1.0, false),
            ],
            10.0,
        );
        assert_eq!(ranked[0].id, "fuzzy.lev");
        assert!((ranked[0].share - 0.9).abs() < 1e-9);
        assert!((ranked[0].self_share - 0.9).abs() < 1e-9);
        assert_eq!(ranked[1].id, "fuzzy.norm");
        assert_eq!(ranked[2].id, "app.py:main");
        assert_eq!(ranked[2].score, 0.0);
        assert!(!ranked[1].worth_it());
    }

    fn calling(mut h: Hotspot, calls: &[&str]) -> Hotspot {
        h.calls = calls.iter().map(|c| c.to_string()).collect();
        h
    }

    fn blocked_by(mut h: Hotspot, blocker: &str) -> Hotspot {
        h.blockers = vec![blocker.into()];
        h
    }

    fn by_id<'a>(ranked: &'a [Hotspot], id: &str) -> &'a Hotspot {
        ranked.iter().find(|h| h.id == id).unwrap()
    }

    #[test]
    fn caller_of_a_helper_that_does_io_is_blocked() {
        // build_all spends its time waiting on run_tool's subprocess: porting it would drop the subprocess
        let ranked = rank(
            vec![
                calling(hs("build_all", Some("work"), 9.9, 1.0, false), &["checksum", "run_tool"]),
                blocked_by(hs("run_tool", Some("work"), 9.8, 1.0, false), "does I/O: subprocess.run"),
                hs("checksum", Some("work"), 0.1, 1.0, false),
            ],
            10.0,
        );
        let outer = by_id(&ranked, "work.build_all");
        assert!(!outer.portable() && !outer.worth_it());
        assert_eq!(outer.blockers, ["calls run_tool, which does I/O: subprocess.run"]);
        assert_eq!(outer.score, 0.0);
        assert!(ranked.iter().all(|h| !h.worth_it()), "nothing here is worth porting");
    }

    #[test]
    fn helper_blockers_pass_up_a_chain_and_through_cycles() {
        let ranked = rank(
            vec![
                calling(hs("top", Some("m"), 10.0, 1.0, false), &["mid"]),
                calling(hs("mid", Some("m"), 9.0, 1.0, false), &["leaf", "top"]),
                blocked_by(hs("leaf", Some("m"), 8.0, 1.0, false), "not deterministic: random.random"),
            ],
            10.0,
        );
        assert_eq!(by_id(&ranked, "m.mid").blockers, ["calls leaf, which is not deterministic: random.random"]);
        assert_eq!(
            by_id(&ranked, "m.top").blockers,
            ["calls mid, which calls leaf, which is not deterministic: random.random"]
        );
    }

    #[test]
    fn where_a_helper_lives_does_not_block_its_caller() {
        // a helper is ported inside its caller, so being a method or living in the entry script doesn't matter,
        // and a same-named function in another file isn't the helper
        let ranked = rank(
            vec![
                calling(hs("outer", Some("m"), 10.0, 1.0, false), &["inner", "save"]),
                blocked_by(hs("inner", Some("m"), 9.0, 1.0, false), "nested function"),
                Hotspot {
                    file: "other.py".into(),
                    ..blocked_by(hs("save", Some("other"), 1.0, 1.0, false), "does I/O: open")
                },
            ],
            10.0,
        );
        assert!(by_id(&ranked, "m.outer").worth_it());
        let inner = by_id(&ranked, "m.inner");
        assert_eq!(inner.covered_by.as_deref(), Some("m.outer"));
        assert_eq!(inner.why_not().as_deref(), Some("covered by m.outer"));
    }

    #[test]
    fn helper_blockers_pass_through_a_helper_blocked_only_by_where_it_lives() {
        let ranked = rank(
            vec![
                calling(hs("top", Some("m"), 10.0, 1.0, false), &["mid"]),
                calling(blocked_by(hs("mid", Some("m"), 9.0, 1.0, false), "nested function"), &["leaf"]),
                blocked_by(hs("leaf", Some("m"), 8.0, 1.0, false), "does I/O: open"),
            ],
            10.0,
        );
        assert_eq!(by_id(&ranked, "m.top").blockers, ["calls mid, which calls leaf, which does I/O: open"]);
    }

    #[test]
    fn a_blocked_caller_no_longer_covers_its_portable_helper() {
        let ranked = rank(
            vec![
                calling(hs("outer", Some("m"), 10.0, 1.0, false), &["crunch", "save"]),
                hs("crunch", Some("m"), 9.5, 1.0, false),
                blocked_by(hs("save", Some("m"), 0.4, 1.0, false), "does I/O: open"),
            ],
            10.0,
        );
        assert_eq!(ranked[0].id, "m.crunch");
        assert!(ranked[0].worth_it() && ranked[0].covered_by.is_none());
        assert!(!by_id(&ranked, "m.outer").portable());
    }

    #[test]
    fn a_cycle_without_blockers_stays_portable() {
        let ranked = rank(
            vec![
                calling(hs("a", Some("m"), 10.0, 1.0, false), &["b"]),
                calling(hs("b", Some("m"), 9.0, 1.0, false), &["a"]),
            ],
            10.0,
        );
        assert!(ranked.iter().all(|h| h.portable()));
    }

    #[test]
    fn functions_that_call_each_other_leave_one_to_port() {
        // a recursive-descent parser: each takes about the whole run and calls the next
        let ring = |expr: f64, term: f64, factor: f64| {
            rank(
                vec![
                    calling(hs("parse_factor", Some("calc"), factor, 1.0, false), &["parse_expr"]),
                    calling(hs("parse_expr", Some("calc"), expr, 1.0, false), &["parse_term"]),
                    calling(hs("parse_term", Some("calc"), term, 1.0, false), &["parse_factor"]),
                ],
                10.0,
            )
        };
        let ranked = ring(9.82, 9.81, 9.80);
        assert_eq!(ranked[0].id, "calc.parse_expr", "the way in is the one to port");
        assert!(ranked[0].worth_it() && ranked[0].covered_by.is_none());
        assert_eq!(by_id(&ranked, "calc.parse_term").covered_by.as_deref(), Some("calc.parse_expr"));
        assert_eq!(by_id(&ranked, "calc.parse_factor").covered_by.as_deref(), Some("calc.parse_term"));
        assert_eq!(ranked.iter().filter(|h| h.worth_it()).count(), 1);

        // a sampling profiler can give them all the same share: still exactly one, the first listed
        let ranked = ring(9.8, 9.8, 9.8);
        assert_eq!(ranked[0].id, "calc.parse_factor");
        assert_eq!(ranked.iter().filter(|h| h.worth_it()).count(), 1);

        // two that call each other
        let ranked = rank(
            vec![
                calling(hs("is_odd", Some("m"), 9.0, 1.0, false), &["is_even"]),
                calling(hs("is_even", Some("m"), 10.0, 1.0, false), &["is_odd"]),
            ],
            10.0,
        );
        assert!(by_id(&ranked, "m.is_even").worth_it());
        assert_eq!(by_id(&ranked, "m.is_odd").covered_by.as_deref(), Some("m.is_even"));
    }

    #[test]
    fn a_ring_called_from_a_portable_function_is_ported_inside_it() {
        let ranked = rank(
            vec![
                calling(hs("parse_expr", Some("calc"), 9.8, 1.0, false), &["parse_term"]),
                calling(hs("parse_term", Some("calc"), 9.7, 1.0, false), &["parse_expr"]),
                calling(hs("evaluate", Some("calc"), 9.9, 1.0, false), &["parse_expr"]),
            ],
            10.0,
        );
        assert_eq!(ranked[0].id, "calc.evaluate");
        assert_eq!(by_id(&ranked, "calc.parse_expr").covered_by.as_deref(), Some("calc.evaluate"));
        assert_eq!(by_id(&ranked, "calc.parse_term").covered_by.as_deref(), Some("calc.parse_expr"));
        assert_eq!(ranked.iter().filter(|h| h.worth_it()).count(), 1);
    }

    #[test]
    fn a_method_of_the_same_name_is_not_the_helper() {
        // `outer` calls the top-level `run`, not `Runner.run`, whichever the profiler listed first
        let function = |h: Hotspot| Hotspot { kind: "function".into(), ..h };
        let method = |h: Hotspot| Hotspot { kind: "method".into(), qualname: "Runner.run".into(), ..h };
        let outer = || function(calling(hs("outer", Some("m"), 10.0, 1.0, false), &["run"]));
        let ranked = rank(
            vec![
                outer(),
                method(blocked_by(hs("run", Some("m"), 5.0, 1.0, false), "does I/O: print")),
                function(hs("run", Some("m"), 0.1, 1.0, false)),
            ],
            10.0,
        );
        assert!(by_id(&ranked, "m.outer").portable());
        let ranked = rank(
            vec![
                outer(),
                method(hs("run", Some("m"), 5.0, 1.0, false)),
                function(blocked_by(hs("run", Some("m"), 0.1, 1.0, false), "does I/O: subprocess.run")),
            ],
            10.0,
        );
        assert_eq!(by_id(&ranked, "m.outer").blockers, ["calls run, which does I/O: subprocess.run"]);
    }

    #[test]
    fn in_python_a_bare_call_from_a_staticmethod_means_the_module_level_function() {
        let static_in_text = |h: Hotspot| Hotspot { kind: "method".into(), owner: Some("Text".into()), ..h };
        let ranked = rank(
            vec![
                static_in_text(calling(hs("clean", Some("m"), 10.0, 1.0, false), &["norm"])),
                static_in_text(hs("norm", Some("m"), 5.0, 1.0, false)),
                Hotspot {
                    kind: "function".into(),
                    ..blocked_by(hs("norm", Some("m"), 0.1, 1.0, false), "does I/O: open")
                },
            ],
            10.0,
        );
        assert_eq!(by_id(&ranked, "m.clean").blockers, ["calls norm, which does I/O: open"]);
    }

    #[test]
    fn php_helpers_are_covered_by_their_caller_whatever_the_case() {
        let php = |h: Hotspot| Hotspot { file: "app.php".into(), ..h };
        let ranked = rank(
            vec![
                php(calling(hs("outer", Some("m"), 10.0, 1.0, false), &["\\CRUNCH"])),
                php(hs("crunch", Some("m"), 9.5, 1.0, false)),
            ],
            10.0,
        );
        assert_eq!(by_id(&ranked, "m.crunch").covered_by.as_deref(), Some("m.outer"));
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
                vec![
                    at(calling(hs("outer", Some("m"), 10.0, 1.0, false), &["bump"])),
                    at(blocked_by(hs("bump", Some("m"), 9.0, 1.0, false), blocker)),
                ],
                10.0,
            );
            assert_eq!(by_id(&ranked, "m.outer").blockers, [format!("calls bump, which {blocker}")], "{file}");
        }
    }

    #[test]
    fn signature_and_ruby_super_blockers_do_not_pass_on() {
        for blocker in ["calls super", "returns nothing (void)", "takes vararg"] {
            let ranked = rank(
                vec![
                    calling(hs("outer", Some("m"), 10.0, 1.0, false), &["inner"]),
                    blocked_by(hs("inner", Some("m"), 9.0, 1.0, false), blocker),
                ],
                10.0,
            );
            assert!(by_id(&ranked, "m.outer").portable(), "{blocker}");
            let inner = by_id(&ranked, "m.inner");
            assert_eq!(inner.covered_by.as_deref(), Some("m.outer"), "{blocker}");
            assert_eq!(inner.why_not().as_deref(), Some("covered by m.outer"), "{blocker}");
        }
    }

    #[test]
    fn php_helper_names_ignore_case_and_a_leading_backslash() {
        for called in ["runtool", "\\runTool"] {
            let php = |h: Hotspot| Hotspot { file: "app.php".into(), ..h };
            let ranked = rank(
                vec![
                    php(calling(hs("outer", Some("m"), 10.0, 1.0, false), &[called])),
                    php(blocked_by(hs("runTool", Some("m"), 9.0, 1.0, false), "does I/O: exec")),
                ],
                10.0,
            );
            assert!(!by_id(&ranked, "m.outer").portable(), "{called}");
        }
    }

    #[test]
    fn overloads_share_an_id_and_the_one_worth_porting_comes_first() {
        // work(n) hands over to the loop in work(n, mod): all the time is in its callee, so the delegator
        // takes the bigger share and would list first
        let overload = |line: u32, cumtime: f64, tottime: f64| Hotspot {
            line,
            file: "App.java".into(),
            tottime,
            ..hs("work", Some("App"), cumtime, 1.0, false)
        };
        let ranked = rank(vec![overload(2, 9.9, 0.0), overload(6, 9.5, 9.5)], 10.0);
        assert!(ranked.iter().all(|h| h.id == "App.work"));
        assert_eq!((ranked[0].line, ranked[1].line), (6, 2));
        assert!(ranked[0].worth_it() && !ranked[1].worth_it() && ranked[1].in_callees());
        assert_eq!(ranked.iter().map(Hotspot::pick_order).collect::<Vec<_>>(), [0, 1]);
        // the order of the rest doesn't change
        let other = Hotspot { file: "App.java".into(), ..hs("scan", Some("App"), 9.7, 1.0, false) };
        let ranked = rank(vec![overload(2, 9.9, 0.0), other, overload(6, 9.5, 9.5)], 10.0);
        assert_eq!(
            ranked.iter().map(|h| (h.id.as_str(), h.line)).collect::<Vec<_>>(),
            [("App.work", 6), ("App.scan", 0), ("App.work", 2)]
        );
    }

    #[test]
    fn an_overload_that_calls_its_sibling_covers_it() {
        // C++: f(int x) { return f(x, 7); }, and the loop is in f(int x, int m)
        let overload = |line: u32, cumtime: f64, tottime: f64, calls: &[&str]| Hotspot {
            line,
            file: "main.cpp".into(),
            tottime,
            ..calling(hs("f", Some("main"), cumtime, 1.0, false), calls)
        };
        let ranked = rank(vec![overload(3, 9.0, 9.0, &[]), overload(8, 9.5, 0.1, &["f"])], 10.0);
        assert_eq!(ranked[0].line, 8, "the outer one is the one to port");
        assert!(ranked[0].worth_it() && ranked[0].covered_by.is_none());
        assert_eq!(ranked[1].covered_by.as_deref(), Some("main.f"));
        assert!((ranked[0].own_share.unwrap() - 0.91).abs() < 1e-9, "{:?}", ranked[0].own_share);
        // a function never covers itself
        let ranked = rank(vec![overload(8, 9.5, 9.5, &["f"])], 10.0);
        assert!(ranked[0].worth_it() && ranked[0].covered_by.is_none());
    }
}
