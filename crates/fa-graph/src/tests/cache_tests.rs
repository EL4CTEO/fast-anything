use super::Project;
use crate::{Built, CacheStatus, IndexOptions, Scope, build_cached, build_cached_with};
use fa_core::NoProgress;
use fa_core::progress::{ProgressEvent, Recorded};
use std::fs;

fn scan(p: &Project, home: &Project, scope: Scope<'_>) -> (Built, CacheStatus) {
    build_cached(p.root(), &IndexOptions::default(), home.root(), &NoProgress, scope).expect("scan")
}

#[test]
fn changes_to_the_complete_selection_force_relinking() {
    let (p, home) = (Project::new(), Project::new());
    p.write("app.py", "from source import helper\ndef run(): return helper()\n");
    p.write("source.py", "def helper(): return 1\n");
    let all = IndexOptions::default();
    let filtered = IndexOptions { exclude: vec!["source.py".into()], ..IndexOptions::default() };
    let check = |opts: &IndexOptions, expect_link: bool| {
        let progress = Recorded::default();
        let (built, _) = build_cached(p.root(), opts, home.root(), &progress, Scope::Full).unwrap();
        let linked = progress.events().contains(&ProgressEvent::Detail("connecting imports and calls".into()));
        assert_eq!(linked, expect_link);
        let fresh = crate::build(p.root(), opts, &Default::default(), &NoProgress).unwrap();
        assert_eq!(built.graph, fresh.graph);
        built
    };
    check(&all, true);
    let unchanged = check(&all, false);
    assert_eq!(unchanged.graph.callees("app.py::run"), ["source.py::helper"]);
    assert_eq!(unchanged.report.files_reused, 2);

    // Neither the caller nor its imports changed, only discovery.
    let removed = check(&filtered, true);
    assert!(removed.changed.is_empty());
    assert_eq!(removed.removed, ["source.py"]);
    assert!(check(&filtered, false).graph.callees("app.py::run").is_empty());
    assert_eq!(check(&all, true).changed, ["source.py"]);
    p.write("source.py", "def renamed(): return 1\n");
    assert_eq!(check(&all, true).changed, ["source.py"]);
    assert!(check(&all, false).graph.callees("app.py::run").is_empty());
}

#[test]
fn repeated_body_edits_only_reuse_edges_while_every_resolver_input_matches() {
    let (p, home) = (Project::new(), Project::new());
    let check = |changed: &[&str], expect_link: bool| {
        let progress = Recorded::default();
        let (built, _) = build_cached(p.root(), &IndexOptions::default(), home.root(), &progress, Scope::Full).unwrap();
        let linked = progress.events().contains(&ProgressEvent::Detail("connecting imports and calls".into()));
        assert_eq!(linked, expect_link, "{changed:?}");
        assert_eq!(built.changed, changed);
        let fresh = p.build();
        assert_eq!(built.graph, fresh.graph);
        assert_eq!(scan(&p, &home, Scope::Full).0.graph, fresh.graph, "cache persisted every edit");
        built.graph
    };
    let edit = |constant: u8, alias: &str| {
        p.write("api.ts", &format!(
            "import {{ inc }} from './math';\nfunction inner() {{ return inc({constant}); }}\nexport {{ inner as {alias} }};\n"
        ));
    };
    p.write("main.ts", "import { run } from './api'; export function main() { run(); }");
    p.write("math.ts", "export function inc(n: number) { return n + 1; }");
    edit(1, "run");
    let first = check(&["api.ts", "main.ts", "math.ts"], true);
    for n in 2..5 {
        edit(n, "run");
        let next = check(&["api.ts"], false);
        assert_ne!(next.files[0].symbols[0].body_hash, first.files[0].symbols[0].body_hash);
        assert_eq!(next.callees("api.ts::inner"), ["math.ts::inc"]);
    }
    // Same definition, different alias in private facts.
    edit(4, "act");
    assert!(check(&["api.ts"], true).callees("main.ts::main").is_empty());
    edit(5, "run");
    assert_eq!(check(&["api.ts"], true).callees("main.ts::main"), ["api.ts::inner"]);
    // An individually reusable edit must lose its edge when another file changes.
    edit(6, "run");
    p.write("math.ts", "export function add(n: number) { return n + 1; }");
    assert!(check(&["api.ts", "math.ts"], true).callees("api.ts::inner").is_empty());
    edit(7, "run");
    assert!(check(&["api.ts"], false).callees("api.ts::inner").is_empty());
    edit(8, "run");
    p.write("math.ts", "export function add(n: number) { return n + 2; }");
    check(&["api.ts", "math.ts"], false);
}

#[test]
fn a_deep_star_collision_cannot_make_a_shorter_alias_look_unique_after_edits() {
    let (p, home) = (Project::new(), Project::new());
    let check = |expected: &[&str]| {
        let cached = scan(&p, &home, Scope::Full).0;
        let fresh = p.build();
        assert_eq!(cached.graph, fresh.graph);
        assert_eq!(scan(&p, &home, Scope::Full).0.graph, fresh.graph);
        assert_eq!(fresh.graph.callees("use.ts::run"), expected);
    };
    p.write("use.ts", "import { helper } from './top'; export function run() { helper(); }");
    p.write("a.ts", "function alpha(x: number) {} export { alpha as helper };");
    p.write("b.ts", "function beta() {} export { beta as helper };");
    p.write("top.ts", "export * from './a'; export * from './chain1';");
    for i in 1..8 {
        p.write(&format!("chain{i}.ts"), &format!("export * from './chain{}';", i + 1));
    }
    p.write("chain8.ts", "export * from './b';");
    check(&[]); // The conflicting export is just beyond the depth limit.
    p.write("chain7.ts", "export * from './b';");
    check(&[]);
    p.write("chain7.ts", "export * from './a';");
    check(&["a.ts::alpha"]);
    p.write("a.ts", "function alpha(x: string) {} export { alpha as helper };");
    check(&["a.ts::alpha"]);
    fs::remove_file(p.root().join("a.ts")).unwrap();
    check(&[]);
}

#[test]
fn a_caller_supplied_graph_cannot_vouch_for_its_edges() {
    let p = Project::new();
    p.write("a.py", "def f(): pass\ndef g(): f()\n");
    let mut previous = p.build().graph;
    previous.files[0].symbols[1].calls[0].resolved = Some("old.py::gone".into());
    let built = crate::build(p.root(), &IndexOptions::default(), &previous, &NoProgress).unwrap();
    assert_eq!(built.report.files_reused, 1);
    assert_eq!(built.graph.callees("a.py::g"), ["a.py::f"]);
}

#[test]
fn fresh_checkouts_reuse_by_content_and_relink_after_edits_moves_and_deletions() {
    let home = Project::new();
    let first = Project::new().with_fixtures();
    let second = Project::new().with_fixtures();
    let (a, status) = scan(&first, &home, Scope::Full);
    assert_eq!(status, CacheStatus::Cold);
    assert_eq!(a.report.files_parsed, 12);
    let (b, status) = scan(&second, &home, Scope::Full);
    assert_eq!(status, CacheStatus::Warm);
    assert_eq!(b.report.files_reused, 12);
    assert_eq!(a.graph, b.graph);

    // Same byte count, different name. The old call in app.py must lose its edge.
    second.write("shop/pricing.py", &super::PY_PRICING.replace("def tax(", "def vat("));
    fs::remove_file(second.root().join("shop/utils.py")).expect("remove");
    fs::rename(second.root().join("src/lib/math.ts"), second.root().join("src/math.ts")).expect("rename");
    let (c, status) = scan(&second, &home, Scope::Full);
    assert_eq!(status, CacheStatus::Warm);
    assert_eq!(c.report.files_reused, 9);
    assert_eq!(c.changed, ["shop/pricing.py", "src/math.ts"]);
    assert_eq!(c.removed, ["shop/utils.py", "src/lib/math.ts"]);
    assert_eq!(c.graph, second.build().graph);
    assert!(c.graph.callers("shop/pricing.py::tax").is_empty());
    assert_eq!(scan(&second, &home, Scope::Full).0.report.files_reused, 11);
}

#[test]
fn partial_maps_obey_discovery_rules_and_never_evict_full_maps() {
    let home = Project::new();
    let p = Project::new().with_fixtures();
    p.write("src/third/.gitignore", "sub/ignore.ts\n");
    p.write("src/third/sub/ignore.ts", "export const test = 0;");
    p.write("dist/bundle.js", "let test = 1;");
    let (full, _) = scan(&p, &home, Scope::Full);
    let selected = ["src/lib/math.ts", "src/third/sub/ignore.ts", "dist/bundle.js", "../outside.py"].into();
    let (partial, status) = scan(&p, &home, Scope::Observed(&selected));
    assert_eq!(status, CacheStatus::Cold);
    assert_eq!(partial.changed, ["src/lib/math.ts"]);
    let (next, status) = scan(&p, &home, Scope::Observed(&["app.py", "src/lib/math.ts"].into()));
    assert_eq!(status, CacheStatus::Warm);
    assert_eq!(next.report.files_reused, 1);
    assert_eq!(next.changed, ["app.py"]);
    let (again, _) = scan(&p, &home, Scope::Full);
    assert_eq!(again.report.files_reused, 12);
    assert_eq!(again.graph, full.graph);

    let opts = IndexOptions { exclude: vec!["src/**".into()], ..IndexOptions::default() };
    let (filtered, _) = build_cached(p.root(), &opts, home.root(), &NoProgress, Scope::Full).expect("filter");
    assert_eq!(filtered.report.files_removed, 7);
    assert_eq!(filtered.report.files_reused, 5);
}

#[test]
fn disjoint_probes_retain_metadata_without_leaking_old_edges_or_reporting_removals() {
    let home = Project::new();
    let p = Project::new();
    p.write("app.py", "from source import helper\ndef run(): return helper()\n");
    p.write("source.py", "def helper(): return 1\n");
    p.write("other.py", "def unrelated(): pass\n");
    let both = ["app.py", "source.py"].into();
    let first = scan(&p, &home, Scope::Observed(&both)).0;
    assert_eq!(first.graph.callees("app.py::run"), ["source.py::helper"]);
    for paths in [["other.py"].into(), Default::default(), ["app.py"].into()] {
        let (next, status) = scan(&p, &home, Scope::Observed(&paths));
        assert_eq!(status, CacheStatus::Warm);
        assert_eq!(next.report.files_removed, 0);
        assert!(next.removed.is_empty());
        assert_eq!(next.report.files_total, paths.len());
        assert!(next.graph.callees("app.py::run").is_empty());
    }
    let back = scan(&p, &home, Scope::Observed(&both)).0;
    assert_eq!(back.report.files_reused, 2);
    assert_eq!(back.graph, first.graph);
    p.write("source.py", "def renamed(): return 1\n");
    let changed = scan(&p, &home, Scope::Observed(&both)).0;
    assert_eq!(changed.changed, ["source.py"]);
    assert!(changed.graph.callees("app.py::run").is_empty());
    fs::remove_file(p.root().join("source.py")).unwrap();
    assert_eq!(scan(&p, &home, Scope::Observed(&both)).0.removed, ["source.py"]);
    assert!(scan(&p, &home, Scope::Observed(&both)).0.removed.is_empty());
    assert_eq!(scan(&p, &home, Scope::Observed(&["other.py"].into())).0.report.files_reused, 1);
}

#[test]
fn quick_resolves_observed_paths_via_ancestor_packages_without_walking_imports() {
    let home = Project::new();
    let p = Project::new();
    p.write("backend/run.py", "from pkg.util import slow\ndef run(): return slow()\n");
    p.write("backend/pkg/util.py", "def slow(): return 1\n");
    p.write("backend/pkg/__init__.py", "");
    p.write("src/main.ts", "import { slow } from './lib/index.ts'; export function run(){ return slow(); }");
    p.write("src/lib/slow.ts", "export function slow(){ return 1; }");
    p.write("src/lib/index.ts", "export * from './slow.ts';");
    for path in ["backend/pkg/index.ts", "src/lib/__init__.py", "src/lib/unseen/index.ts", "src/lib/spare.ts"] {
        p.write(path, "");
    }
    let paths = ["backend/run.py", "backend/pkg/util.py", "src/main.ts", "src/lib/slow.ts"].into();
    let first = scan(&p, &home, Scope::Observed(&paths)).0;
    assert_eq!(first.report.files_total, 6);
    assert_eq!(first.graph.callees("backend/run.py::run"), ["backend/pkg/util.py::slow"]);
    assert_eq!(first.graph.callees("src/main.ts::run"), ["src/lib/slow.ts::slow"]);
    assert_eq!(scan(&p, &home, Scope::Observed(&paths)).0.report.files_reused, 6);

    p.write("src/lib/.gitignore", "index.ts\n");
    let opts = IndexOptions { exclude: vec!["backend/pkg/__init__.py".into()], ..IndexOptions::default() };
    let (narrow, _) = build_cached(p.root(), &opts, home.root(), &NoProgress, Scope::Observed(&paths)).unwrap();
    assert_eq!(narrow.report.files_total, 4);
    assert_eq!(narrow.report.files_removed, 0);
    assert!(narrow.graph.callees("backend/run.py::run").is_empty());
    assert!(narrow.graph.callees("src/main.ts::run").is_empty());
}

#[test]
fn quick_does_not_choose_a_wildcard_export_when_an_alternative_is_missing() {
    let home = Project::new();
    let p = Project::new();
    p.write("a.py", "def helper(): pass\n");
    p.write("b.py", "def other(): pass\n");
    p.write("main.py", "from a import *\nfrom b import *\ndef run(): helper()\n");
    p.write("a.ts", "export function helper() {}");
    p.write("b.ts", "export function other() {}");
    p.write("index.ts", "export * from './a'; export * from './b';");
    p.write("main.ts", "import {helper} from './index'; export function run(){ helper(); }");
    let paths = ["main.py", "a.py", "main.ts", "a.ts"].into();
    let partial = scan(&p, &home, Scope::Observed(&paths)).0;
    assert!(partial.graph.callees("main.py::run").is_empty());
    assert!(partial.graph.callees("main.ts::run").is_empty());
    let full = scan(&p, &home, Scope::Full).0;
    assert_eq!(full.graph.callees("main.py::run"), ["a.py::helper"]);
    assert_eq!(full.graph.callees("main.ts::run"), ["a.ts::helper"]);
    p.write("b.py", "def helper(): pass\n");
    p.write("b.ts", "export function helper() {}");
    let ambiguous = scan(&p, &home, Scope::Full).0;
    assert!(ambiguous.graph.callees("main.py::run").is_empty());
    assert!(ambiguous.graph.callees("main.ts::run").is_empty());
}

#[test]
fn corrupt_truncated_or_foreign_cache_is_replaced_and_never_used() {
    let p = Project::new().with_fixtures();
    let original = Project::new();
    let other = Project::new();
    let (full, _) = scan(&p, &original, Scope::Full);
    let src = original.root().join("index-full.faidx");
    let dst = other.root().join("index-full.faidx");
    fs::copy(src, &dst).expect("copy between projects");
    for pass in 0..3 {
        if pass == 1 {
            let mut raw = fs::read(&dst).expect("read");
            raw[0] ^= 1;
            fs::write(&dst, raw).expect("corrupt");
        } else if pass == 2 {
            fs::write(&dst, b"partial file").expect("truncate");
        }
        let (rebuilt, status) = scan(&p, &other, Scope::Full);
        assert_eq!(status, CacheStatus::Rebuilt);
        assert_eq!(rebuilt.report.files_reused, 0);
        assert_eq!(rebuilt.graph, full.graph);
        assert_eq!(scan(&p, &other, Scope::Full).1, CacheStatus::Warm);
    }
}

#[test]
fn an_unsafe_or_unwritable_cache_never_prevents_a_scan() {
    let p = Project::new().with_fixtures();
    let home = Project::new();
    fs::create_dir(home.root().join("index-full.faidx")).expect("occupied cache path");
    for dir in [&p, &home] {
        let (fresh, status) = scan(&p, dir, Scope::Full);
        assert_eq!(status, CacheStatus::Unavailable);
        assert_eq!(fresh.graph, p.build().graph);
    }
    assert!(!p.root().join("index-full.faidx").exists());
    assert!(home.root().join("index-full.faidx").is_dir());
}

/// Vouches for the files of a project with contents kept apart from it, and remembers what was asked.
struct Vouched {
    files: std::collections::BTreeMap<String, String>,
    fail_after: usize,
    asked: std::sync::Mutex<Vec<String>>,
}

impl crate::Contents for Vouched {
    fn id(&self, path: &str) -> Option<&str> {
        self.files.get(path).map(String::as_str)
    }
    fn read(&self, ids: &[&str], each: &mut dyn FnMut(Vec<u8>) -> anyhow::Result<()>) -> anyhow::Result<()> {
        for (n, id) in ids.iter().enumerate() {
            anyhow::ensure!(n < self.fail_after, "no more");
            self.asked.lock().unwrap().push(id.to_string());
            // The name of the bytes tells them apart here: "7" is `def f7(): return 7`.
            each(format!("def f{id}(): return {id}\n").into_bytes())?;
        }
        Ok(())
    }
}

#[test]
fn known_contents_replace_reads_and_an_unknown_or_changed_file_is_still_read() {
    let (home, p) = (Project::new(), Project::new());
    let mut known = Vouched { files: Default::default(), fail_after: usize::MAX, asked: Default::default() };
    for n in 0..40 {
        p.write(&format!("m{n:02}.py"), &format!("def f{n}(): return {n}\n"));
        known.files.insert(format!("m{n:02}.py"), n.to_string());
    }
    p.write("own.py", "def own(): return f1()\n");
    let with = |known: &Vouched| {
        build_cached_with(p.root(), &IndexOptions::default(), home.root(), &NoProgress, Scope::Full, Some(known))
            .unwrap()
    };
    // The first contents come from the caller, the rest from the disk when that fails.
    known.fail_after = 25;
    let (cold, status) = with(&known);
    assert_eq!((status, cold.report.files_parsed), (CacheStatus::Cold, 41));
    assert_eq!(known.asked.lock().unwrap().len(), 25);
    assert_eq!(cold.graph, p.build().graph, "the same map as from the disk");

    // Nothing is read again: not from the caller, and not from the disk, which now disagrees.
    known.asked.lock().unwrap().clear();
    p.write("m03.py", "def other(): return 0\n");
    let (warm, status) = with(&known);
    assert_eq!((status, warm.report.files_reused), (CacheStatus::Warm, 41));
    assert!(known.asked.lock().unwrap().is_empty());
    assert_eq!(warm.graph, cold.graph);

    // The caller no longer vouches for it, so the change is seen.
    known.files.remove("m03.py");
    let (changed, _) = with(&known);
    assert_eq!(changed.changed, ["m03.py"]);
    assert_eq!(changed.graph, p.build().graph);

    // Another name for the bytes: the old index is not used, whatever the disk says.
    known.files.insert("m05.py".into(), "55".into());
    p.write("m05.py", "def f55(): return 55\n");
    let (renamed, _) = with(&known);
    assert_eq!(renamed.changed, ["m05.py"]);
    assert_eq!(renamed.graph, p.build().graph);
}

#[test]
fn a_map_made_from_the_disk_learns_the_names_of_the_contents() {
    let (home, p) = (Project::new(), Project::new());
    let mut known = Vouched { files: Default::default(), fail_after: 0, asked: Default::default() };
    for n in 0..20 {
        p.write(&format!("m{n:02}.py"), &format!("def f{n}(): return {n}\n"));
        known.files.insert(format!("m{n:02}.py"), n.to_string());
    }
    scan(&p, &home, Scope::Full);
    let with =
        || build_cached_with(p.root(), &IndexOptions::default(), home.root(), &NoProgress, Scope::Full, Some(&known));
    assert_eq!(with().unwrap().0.report.files_reused, 20);
    // Proof that the names were kept: files that can no longer be parsed as they were are not looked at.
    for n in 0..20 {
        p.write(&format!("m{n:02}.py"), "changed = 1\n");
    }
    assert_eq!(with().unwrap().0.report.files_reused, 20);
}
