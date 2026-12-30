//! Speed and incremental behaviour on a large project.

use super::*;
use crate::{IndexOptions, build};
use fa_core::graph::Graph;
use fa_core::progress::NoProgress;

/// About 200 lines of realistic Python: classes, methods, loops, calls and imports.
fn python_module(n: usize) -> String {
    let mut s = format!("import os\nimport json\nfrom .mod_{} import Helper\n\n", (n + 1) % 100);
    for k in 0..10 {
        s.push_str(&format!(
            "class Worker{k}:\n    def __init__(self, name):\n        self.name = name\n        self.items = []\n\n    def add(self, item):\n        self.items.append(item)\n        return len(self.items)\n\n    def total(self):\n        t = 0\n        for i in self.items:\n            t += i.price * 2\n        return t\n\n    def label(self):\n        return self.name.upper() + str(self.total())\n\ndef helper_{k}(a, b=1, *rest, **kw):\n    out = []\n    for x in a:\n        if x > b:\n            out.append(json.dumps(x))\n    return out\n\n",
        ));
    }
    s
}

/// About 200 lines of realistic TypeScript.
fn ts_module(n: usize) -> String {
    let mut s = format!("import {{ Helper }} from './mod{}';\n\n", (n + 1) % 100);
    for k in 0..10 {
        s.push_str(&format!(
            "export class Service{k} {{\n  private items: number[] = [];\n\n  constructor(public name: string) {{}}\n\n  add(item: number): number {{\n    this.items.push(item);\n    return this.items.length;\n  }}\n\n  total(): number {{\n    let t = 0;\n    for (const i of this.items) {{\n      t += i * 2;\n    }}\n    return t;\n  }}\n\n  label(): string {{\n    return this.name.toUpperCase() + String(this.total());\n  }}\n}}\n\nexport function helper{k}(a: number[], b = 1): string[] {{\n  return a.filter((x) => x > b).map((x) => JSON.stringify(x));\n}}\n\n",
        ));
    }
    s
}

fn big_project(files: usize) -> Project {
    let p = Project::new();
    for n in 0..files {
        match n % 3 {
            0 | 1 => p.write(&format!("pkg{}/mod_{}.py", n % 20, n), &python_module(n)),
            _ => p.write(&format!("web{}/mod{}.ts", n % 20, n), &ts_module(n)),
        };
    }
    p
}

#[test]
fn two_thousand_files_build_fast_and_a_second_build_parses_nothing() {
    // Unoptimized timings say little, and hosted runners of private repositories have two cores.
    let limit = if cfg!(debug_assertions) { 60.0 } else { 5.0 };
    let p = big_project(2_000);
    let started = std::time::Instant::now();
    let first = build(p.root(), &IndexOptions::default(), &Graph::default(), &NoProgress).expect("build");
    let took = started.elapsed().as_secs_f64();
    assert_eq!(first.report.files_total, 2_000);
    assert_eq!(first.report.files_parsed, 2_000);
    assert!(first.report.symbols > 2_000 * 30, "{} symbols", first.report.symbols);
    assert!(first.report.parse_errors.is_empty(), "{:?}", first.report.parse_errors);
    assert!(took < limit, "building 2000 files took {took:.1}s (limit {limit}s)");

    let started = std::time::Instant::now();
    let second = build(p.root(), &IndexOptions::default(), &first.graph, &NoProgress).expect("build");
    let again = started.elapsed().as_secs_f64();
    assert_eq!(second.report.files_parsed, 0);
    assert_eq!(second.report.files_reused, 2_000);
    assert!(again < limit, "the no-change build took {again:.1}s");
    assert_eq!(second.graph, first.graph);
}

#[test]
fn the_generated_modules_are_about_two_hundred_lines() {
    let lines = python_module(0).lines().count();
    assert!((150..=300).contains(&lines), "{lines}");
    let lines = ts_module(0).lines().count();
    assert!((150..=300).contains(&lines), "{lines}");
}

/// Run explicitly in release mode. Generate snapshots in a temporary directory
/// and read this project's real TypeScript sources in place without editing them.
#[test]
#[ignore = "local benchmark, run with --release --ignored --nocapture"]
fn incremental_index_benchmark() {
    use crate::{CacheStatus, Scope, build_cached};
    let generated = big_project(2_000);
    let typescript = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../src");
    for (name, root) in [("typescript", typescript.as_path()), ("mixed", generated.root())] {
        let home = Project::new();
        let index =
            || build_cached(root, &IndexOptions::default(), home.root(), &NoProgress, Scope::Full).expect("scan");
        let (cold, status) = index();
        assert_eq!(status, CacheStatus::Cold);
        let size = std::fs::metadata(home.root().join("index-full.faidx")).expect("saved").len();
        eprintln!("{name}: {} files, {} symbols, {size} bytes", cold.report.files_total, cold.report.symbols);
        let mut empty = Vec::new();
        let mut initial = vec![cold.report.seconds];
        for i in 0..3 {
            let fresh = build(root, &IndexOptions::default(), &Graph::default(), &NoProgress).unwrap();
            assert_eq!(fresh.graph, cold.graph);
            empty.push(fresh.report.seconds);
            if i < 2 {
                let alternate = Project::new();
                let (first, status) =
                    build_cached(root, &IndexOptions::default(), alternate.root(), &NoProgress, Scope::Full).unwrap();
                assert_eq!(status, CacheStatus::Cold);
                initial.push(first.report.seconds);
            }
        }
        empty.sort_by(f64::total_cmp);
        initial.sort_by(f64::total_cmp);
        eprintln!("{name}: uncached median {:.4}s, cold median {:.4}s", empty[1], initial[1]);
        let mut times = Vec::new();
        for _ in 0..5 {
            let (warm, status) = index();
            assert_eq!(status, CacheStatus::Warm);
            assert_eq!(warm.report.files_reused, cold.report.files_total);
            assert_eq!(warm.graph, cold.graph);
            times.push(warm.report.seconds);
        }
        times.sort_by(f64::total_cmp);
        eprintln!("{name}: unchanged median {:.4}s, samples {times:?}", times[2]);
        if root == generated.root() {
            let mut edits = Vec::new();
            for n in 1..=3 {
                generated.write("pkg0/mod_0.py", &format!("{}\nnew_value = {n}\n", python_module(0)));
                let (edited, _) = index();
                assert_eq!(edited.changed, ["pkg0/mod_0.py"]);
                edits.push(edited.report.seconds);
            }
            edits.sort_by(f64::total_cmp);
            eprintln!("{name}: one edit median {:.4}s", edits[1]);
        }
    }
}
