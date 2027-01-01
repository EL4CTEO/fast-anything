//! What a scan finds: functions, how much of the run they cost, and what they do besides computing.

use serde::{Deserialize, Serialize};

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
    let mut rows: Vec<(u32, f64)> = lines.into_iter().filter(|row| row.1 > 0.0 && row.1 >= total * 0.05).collect();
    rows.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
    rows.truncate(5);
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

/// A function that calls a helper with a [`PASSED_ON`] blocker gets that blocker too, through any
/// number of helpers, including ones blocked only by where they live. When a call may mean more than one function, one of them doing I/O is enough.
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

/// Fills in each function's share of the run and hands the effects of its helpers on to it.
pub fn rank(mut list: Vec<Hotspot>, wall: f64) -> Vec<Hotspot> {
    pass_on_helper_blockers(&mut list);
    for h in &mut list {
        h.share = if wall > 0.0 { (h.cumtime / wall).clamp(0.0, 1.0) } else { 0.0 };
        h.self_share = if wall > 0.0 { (h.tottime / wall).clamp(0.0, 1.0) } else { 0.0 };
    }
    list
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
