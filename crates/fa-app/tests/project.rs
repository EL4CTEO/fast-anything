//! What a project can run, which command is chosen, and how built programs and JavaScript are followed.
#![allow(clippy::unwrap_used)]

use std::path::Path;

use fa_app::built::{cargo_build, use_built};
use fa_app::emitted::map_emitted;
use fa_app::ignored::explain_missing;
use fa_app::project::{Execution, Request, config_text, execution, inspect, needs_cargo};
use fa_app::scan::{Hot, Issue, Level, Scan, Symbol};
use tempfile::TempDir;

fn put(root: &Path, file: &str, text: &str) {
    let path = root.join(file);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

fn tree(files: &[(&str, &str)]) -> TempDir {
    let dir = tempfile::tempdir().unwrap();
    for (file, text) in files {
        put(dir.path(), file, text);
    }
    dir
}

fn words(line: &str) -> Vec<String> {
    line.split_whitespace().map(str::to_owned).collect()
}

fn joined(command: &Option<Vec<String>>) -> String {
    command.as_deref().unwrap_or_default().join(" ")
}

fn chosen(root: &Path, request: Request) -> Execution {
    execution(root, &request, false).unwrap()
}

fn typed(root: &Path, line: &str) -> Execution {
    chosen(root, Request { argv: &words(line), ..Request::default() })
}

fn refused(root: &Path, request: Request) -> String {
    execution(root, &request, false).unwrap_err().to_string()
}

const WORKSPACE: &[(&str, &str)] = &[
    (
        "package.json",
        r#"{"workspaces":["apps/*","!apps/skip"],"scripts":{"test":"node t.js","typecheck":"tsc --noEmit"}}"#,
    ),
    ("apps/report/package.json", r#"{"name":"@s/report","scripts":{"bench":"node --import tsx b.ts"}}"#),
    ("apps/report/tsconfig.json", "// comment\n{\"compilerOptions\": {\"strict\": true,},}"),
    ("apps/skip/package.json", "{}"),
];

#[test]
fn the_only_workspace_benchmark_is_chosen_with_the_root_checks() {
    let root = tree(WORKSPACE);
    let found = inspect(root.path()).unwrap();
    let dirs: Vec<&str> = found.packages.iter().map(|p| p.dir.as_str()).collect();
    assert_eq!(dirs, [".", "apps/report"]);
    let plan = chosen(root.path(), Request::default());
    assert_eq!(joined(&plan.argv), "npm --silent --workspace=./apps/report run bench");
    assert_eq!(joined(&plan.test), "npm --silent run test");
    assert_eq!(joined(&plan.typecheck), "npm --silent run typecheck");
    assert_eq!(plan.imports, Some(words("tsx")));
    assert_eq!(plan.config.as_deref(), Some("apps/report/tsconfig.json"));
    for request in [
        Request { script: Some("bench"), ..Request::default() },
        Request { workspace: Some("@s/report"), ..Request::default() },
    ] {
        assert_eq!(chosen(root.path(), request), plan);
    }
    let own = words("make all");
    let explicit = chosen(root.path(), Request { build: &own, test: &own, ..Request::default() });
    assert_eq!((explicit.build, explicit.test), (Some(own.clone()), Some(own)));
    let bare = chosen(root.path(), Request { no_infer: true, ..Request::default() });
    assert_eq!((bare.test, bare.imports), (None, None));
    let saved: toml::Table = config_text(&plan).unwrap().parse().unwrap();
    assert_eq!(saved["workload"][0]["name"].as_str(), Some("main"));
    assert_eq!(saved["checks"]["test"].as_array().unwrap().len(), 4);
    assert_eq!(saved["proof"]["runs"].as_integer(), Some(7));
}

#[test]
fn requests_that_name_nothing_are_refused() {
    let root = tree(WORKSPACE);
    let argv = words("node x.js");
    let cases = [
        (Request { script: Some("bench"), argv: &argv, ..Request::default() }, "supply argv"),
        (Request { workspace: Some("../outside"), ..Request::default() }, "workspace package"),
        (Request { script: Some("nope"), ..Request::default() }, "No script nope"),
        (Request { workload: Some("jobs"), ..Request::default() }, "none saved in fast.toml"),
    ];
    for (request, message) in cases {
        let said = refused(root.path(), request);
        assert!(said.contains(message), "{said}");
    }
    let empty = tree(&[("main.py", "")]);
    assert!(refused(empty.path(), Request::default()).contains("No command to measure was given"));
}

#[test]
fn package_manager_commands_are_read() {
    let root = tree(&[
        ("package.json", r#"{"workspaces":["apps/*"],"scripts":{"bench":"node --import tsx r.ts"}}"#),
        ("apps/report/package.json", r#"{"name":"@s/report","scripts":{"bench":"ts-node b.ts"}}"#),
    ]);
    let named = [
        "npm run -w apps/report bench",
        "npm run -w=apps/report bench",
        "npm run --workspace @s/report bench",
        "NPM.CMD run bench -w apps/report -- -w 4",
        "pnpm --dir=./apps/report run bench",
        "pnpm -C apps/report run bench",
        "bun.exe --cwd=./apps/report run bench",
        "yarn --silent workspace @s/report run bench",
    ];
    for line in named {
        let plan = typed(root.path(), line);
        assert_eq!(
            (plan.workspace.as_deref(), plan.imports),
            (Some("apps/report"), Some(words("ts-node/register"))),
            "{line}"
        );
    }
    let own = ["npm run bench -- --workspace=other", "pnpm -w run bench", "bun run bench --cwd fixtures"];
    for line in own {
        assert_eq!(typed(root.path(), line).workspace.as_deref(), Some("."), "{line}");
    }
    assert_eq!(typed(root.path(), "npm exec -- run bench").script, None);
}

#[test]
fn scripts_that_never_end_are_not_inferred() {
    let root = tree(&[(
        "package.json",
        r#"{"scripts":{"benchmark":"vitest --watch","bench:watch":"tsc -w a.ts","bench:ui":"npm run -w p bench -- --ui",
            "bench:chain":"npm run bench && tsc -w a.ts","bench:pnpm":"pnpm run -w p bench",
            "bench:missing":"npm run bench -w","test":"echo \"Error: no test specified\" && exit 1"}}"#,
    )]);
    let found = inspect(root.path()).unwrap();
    assert_eq!(found.packages[0].benchmarks, Vec::<String>::new());
    assert_eq!(found.packages[0].checks.test, None);
}

#[test]
fn only_a_literal_placeholder_test_is_skipped() {
    let message = |said: &str| format!("node -e \"console.error('{said}'); process.exit(1)\"");
    let placeholder = message("Run a test script: ./check.sh --run <file>.");
    let cases = [
        (vec![("test", placeholder.clone())], None),
        (vec![("test", r#"echo "Error: no test specified" && exit 1"#.to_owned())], None),
        (vec![("test", placeholder.clone()), ("test:unit", "node --test".to_owned())], Some("test:unit")),
        (vec![("test", placeholder.clone()), ("pretest", "node checks.js".to_owned())], Some("test")),
        (vec![("test", message("Tests failed"))], Some("test")),
        (vec![("test", message("Run tests $(node c.js)"))], Some("test")),
        (vec![("test", format!("node s.js && {placeholder}"))], Some("test")),
    ];
    for (scripts, expected) in cases {
        let manifest =
            serde_json::json!({ "scripts": scripts.iter().cloned().collect::<std::collections::BTreeMap<_, _>>() });
        let root = tree(&[("package.json", &manifest.to_string())]);
        let plan = typed(root.path(), "node bench.mjs");
        assert_eq!(plan.test.as_ref().and_then(|t| t.last()).map(String::as_str), expected, "{manifest}");
        assert_eq!(plan.test_warning.is_some(), expected.is_none(), "{manifest}");
    }
}

#[test]
fn checks_cover_every_workspace_a_benchmark_is_forwarded_to() {
    let member = r#"{"scripts":{"bench":"node b.js","test":"node t.js","build":"tsc"}}"#;
    let root = tree(&[
        ("package.json", r#"{"workspaces":["pkg/*"],"scripts":{"bench":"npm run bench -w pkg/a -w pkg/b"}}"#),
        ("pkg/a/package.json", member),
        ("pkg/b/package.json", member),
    ]);
    let both = "npm --silent --workspace=./pkg/a --workspace=./pkg/b run";
    let plan = typed(root.path(), "npm run bench");
    assert_eq!(joined(&plan.test), format!("{both} test"));
    assert_eq!(joined(&plan.build), format!("{both} build"));
    put(root.path(), "pkg/b/package.json", r#"{"scripts":{"bench":"node b.js","test:ci":"x"}}"#);
    let script = Request { script: Some("bench"), ..Request::default() };
    assert!(refused(root.path(), script).contains("different test scripts"));
}

#[test]
fn a_direct_command_does_not_read_other_workspaces() {
    let root = tree(&[
        ("package.json", r#"{"workspaces":["p/*"],"scripts":{"build":"tsc","test":"node t.js"}}"#),
        ("p/editing/package.json", "{"),
        ("tsconfig.json", r#"{"compilerOptions":{"outDir":"dist"}}"#),
    ]);
    let plan = typed(root.path(), "node --import tsx src/main.ts");
    assert_eq!(joined(&plan.build), "npm --silent run build");
    assert_eq!(joined(&plan.test), "npm --silent run test");
    let broken = inspect(root.path()).unwrap_err();
    assert!(format!("{broken:#}").contains("package.json"), "{broken:#}");
}

#[test]
fn a_single_benchmark_file_is_the_command() {
    for (file, command) in [
        ("bench.py", "python bench.py"),
        ("orders.bench.cjs", "node orders.bench.cjs"),
        ("perf.ts", "node --import tsx perf.ts"),
    ] {
        let root = tree(&[(file, ""), ("node_modules/tsx/package.json", "{}")]);
        assert_eq!(joined(&chosen(root.path(), Request::default()).argv), command);
    }
    for (source, loader) in [
        ("import { run } from \"./run.ts\";", true),
        ("// import \"./run.ts\";", false),
        ("import \"./run.js\";", false),
    ] {
        let root = tree(&[("bench.mjs", source), ("node_modules/tsx/package.json", "{}")]);
        let argv = joined(&chosen(root.path(), Request::default()).argv);
        assert_eq!(argv.contains("tsx"), loader, "{source}");
    }
    let two = tree(&[("bench.py", ""), ("benchmark.mjs", "")]);
    assert_eq!(inspect(two.path()).unwrap().benchmark, None);
}

#[test]
fn blood_go_and_cargo_programs_are_found() {
    let package = |name: &str| format!("[package]\nname = \"{name}\"\n");
    let (shop, other, legacy) = (package("shop"), package("other"), package("legacy"));
    let main = "package main\n";
    let cases: &[(&[(&str, &str)], &str)] = &[
        (&[("package.blood", "// entry: \"no\"\nentry: \"main.blood\"")], "blood run main.blood"),
        (
            &[
                ("go.mod", ""),
                ("cmd/shop/main.go", main),
                ("cmd/shop-bench/main.go", main),
                ("vendor/x-bench/main.go", main),
                ("tools/go.mod", ""),
                ("tools/bench/main.go", main),
            ],
            "go run ./cmd/shop-bench",
        ),
        (
            &[
                ("Cargo.toml", "[workspace]\nmembers = [\"crates/*\"]\nexclude = [\"crates/legacy\"]\n"),
                ("crates/legacy/Cargo.toml", &legacy),
                ("crates/legacy/src/bin/bench.rs", ""),
                ("crates/shop/Cargo.toml", &shop),
                ("crates/shop/src/main.rs", ""),
                ("crates/shop/examples/perf.rs", ""),
                ("crates/other/Cargo.toml", &other),
                ("crates/other/src/bin/server/main.rs", ""),
            ],
            "cargo run --release -p shop --example perf",
        ),
        (
            // A renamed target takes its file along.
            &[
                (
                    "Cargo.toml",
                    "[package]\nname=\"perf\"\nedition=\"2021\"\n[[bin]]\nname=\"serve\"\npath=\"./src/bin/bench.rs\"\n",
                ),
                ("src/main.rs", ""),
                ("src/bin/bench.rs", ""),
            ],
            "cargo run --release --bin perf",
        ),
    ];
    for (files, command) in cases {
        let root = tree(files);
        assert_eq!(joined(&inspect(root.path()).unwrap().benchmark), *command);
    }
}

#[test]
fn a_program_in_target_brings_its_cargo_build() {
    let root = tree(&[("Cargo.toml", ""), ("Cargo.lock", "")]);
    for (program, build) in [
        ("target/release/app.exe", "--release --bin app"),
        (r".\target\debug\app", "--bin app"),
        ("target/release/examples/load", "--release --example load"),
        ("target/dist/app", "--profile dist --bin app"),
        ("target/x86_64-pc-windows-msvc/release/app", "--target x86_64-pc-windows-msvc --release --bin app"),
    ] {
        let expected = format!("cargo build --target-dir=target {build}");
        assert_eq!(joined(&cargo_build(root.path(), &words(program))), expected, "{program}");
    }
    for program in ["app", "bin/app", "target/app", "target/release/deps/app-1", "/target/release/app"] {
        assert_eq!(cargo_build(root.path(), &[program.to_owned()]), None, "{program}");
    }
    assert!(typed(root.path(), "target/release/app").build.is_some());
    for (line, needed) in [("node x.js", false), ("python3.12 x.py", false), ("cargo run", true), ("make", true)] {
        let selected = Execution { argv: Some(words(line)), ..Execution::default() };
        assert_eq!(needs_cargo(root.path(), &selected, None), needed, "{line}");
    }
}

#[test]
fn programs_the_copy_cannot_rebuild_are_marked() {
    let exe = if cfg!(windows) { "out/app.exe" } else { "out/app" };
    let root = tree(&[(exe, "")]);
    let empty = tree(&[]);
    let run = |base: &Path, argv: &str, build: Option<&str>| {
        let mut selected = Execution { argv: Some(words(argv)), build: build.map(words), ..Execution::default() };
        use_built(root.path(), base, &mut selected, None).unwrap();
        selected
    };
    let moved = run(empty.path(), "./out/app 9", None);
    assert_eq!(moved.prebuilt.as_deref(), Some("out/app"));
    assert_eq!(moved.argv.unwrap()[0], root.path().join(exe).to_string_lossy());
    let copy = tree(&[(exe, "")]);
    for (base, argv, build) in
        [(&copy, "out/app", None), (&empty, "out/app", Some("make")), (&empty, "app", None), (&empty, "out/none", None)]
    {
        let selected = run(base.path(), argv, build);
        assert_eq!((selected.argv, selected.prebuilt), (Some(words(argv)), None), "{argv}");
    }
}

#[test]
fn a_native_or_emitted_file_in_the_copy_is_prebuilt_under_a_build() {
    let config = "[checks]\nbuild=[\"make\"]\n[[workload]]\nname=\"report\"\ncwd=\"app\"\nrun=[\"./out/r.exe\"]\n";
    let files = [("fast.toml", config), ("app/out/r.exe", "MZ\0\0")];
    let (root, copy, clean) = (tree(&files), tree(&files), tree(&files[..1]));
    for (base, expected) in [(&copy, Some("app/out/r.exe")), (&clean, None)] {
        let mut selected = Execution::default();
        use_built(root.path(), base.path(), &mut selected, Some("report")).unwrap();
        assert_eq!(selected.prebuilt.as_deref(), expected);
    }
    let js = [
        ("package.json", r#"{"scripts":{"report":"node dist/r.js"}}"#),
        ("tsconfig.json", r#"{"compilerOptions":{"outDir":"./dist"}}"#),
        ("fast.toml", "[checks]\nbuild=[\"node\"]\n"),
        ("dist/r.js", ""),
    ];
    let (root, copy, clean) = (tree(&js), tree(&js), tree(&js[..3]));
    for (base, expected) in [(&copy, Some("dist/r.js")), (&clean, None)] {
        let mut selected = chosen(root.path(), Request { script: Some("report"), ..Request::default() });
        use_built(root.path(), base.path(), &mut selected, None).unwrap();
        assert_eq!(selected.prebuilt.as_deref(), expected);
    }
}

fn repository(files: &[(&str, &str)]) -> TempDir {
    let root = tree(files);
    fa_app::git::run(root.path(), &["init", "-q"]).unwrap();
    fa_app::git::run(root.path(), &["add", "-A"]).unwrap();
    root
}

fn map_one(base: &Path, line: u32, lines: Option<Vec<(u32, f64)>>) -> Scan {
    let live = Symbol { file: "dist/index.js".into(), name: "active".into(), line };
    let mut scan = Scan {
        level: Level::Replay,
        built: true,
        hot: vec![Hot { symbol: live.clone(), known: true, lines, ..Hot::default() }],
        issues: vec![Issue { targets: vec![live], ..Issue::default() }],
        ..Scan::default()
    };
    map_emitted(&mut scan, base).unwrap();
    scan
}

#[test]
fn a_source_map_moves_a_function_and_its_lines_to_typescript() {
    let source = "// one\n// two\nexport function active(items: string[]) {\n  return items.length\n}\n";
    let base = repository(&[("src/index.ts", source)]);
    // Built lines 1 to 3 come from source lines 3 to 5.
    let map = |content: &str, path: &str| {
        serde_json::json!({ "version": 3, "sources": [path], "sourcesContent": [content], "mappings": "AAEA;EACA;AACA" })
            .to_string()
    };
    let built =
        |url: &str| format!("function active(items) {{\n  return items.length\n}}\n//# sourceMappingURL={url}\n");
    put(base.path(), "dist/index.js", &built("index.js.map"));
    put(base.path(), "dist/index.js.map", &map(source, "../src/index.ts"));
    let scan = map_one(base.path(), 1, Some(vec![(2, 0.5), (9, 0.1)]));
    let hot = &scan.hot[0];
    assert_eq!(
        (hot.symbol.file.as_str(), hot.symbol.line, hot.mapping.as_deref()),
        ("src/index.ts", 3, Some("sourcemap"))
    );
    assert_eq!(hot.runtime.as_ref().unwrap().file, "dist/index.js");
    assert_eq!(hot.lines, Some(vec![(4, 0.5)]));
    assert_eq!(scan.issues[0].targets[0], hot.symbol);
    // {"version":3,"sources":["../src/index.ts"],"mappings":"AAEA"}
    let inline = "data:application/json;base64,eyJ2ZXJzaW9uIjozLCJzb3VyY2VzIjpbIi4uL3NyYy9pbmRleC50cyJdLCJtYXBwaW5ncyI6IkFBRUEifQ==";
    put(base.path(), "dist/index.js", &built(inline));
    assert_eq!(map_one(base.path(), 1, None).hot[0].symbol.file, "src/index.ts");
    let refused = [
        ("https://invalid.example/map", None),
        ("missing.map", None),
        ("data:application/json;base64,e30=", None),
        ("index.js.map", Some(map("export function active() {}", "../src/index.ts"))),
        ("index.js.map", Some(map(source, "../../outside.ts"))),
        ("index.js.map", Some(map(source, "webpack://src/index.ts"))),
    ];
    for (url, content) in refused {
        put(base.path(), "dist/index.js", &built(url));
        if let Some(content) = content {
            put(base.path(), "dist/index.js.map", &content);
        }
        assert!(!map_one(base.path(), 1, None).hot[0].known, "{url}");
    }
}

#[test]
fn without_a_map_root_dir_and_out_dir_must_point_at_one_function() {
    let function = "export function active() {}\n";
    let config = r#"{ "extends": "./base" }"#;
    let shared = r#"{"compilerOptions":{"rootDir":"src","outDir":"dist"}}"#;
    let two = format!("{function}{function}");
    let cases: [(&[(&str, &str)], bool); 3] = [
        (&[("src/index.ts", function)], true),
        (&[("src/index.ts", function), ("src/index.tsx", function)], false),
        (&[("src/index.ts", &two)], false),
    ];
    for (sources, mapped) in cases {
        let mut files = vec![("tsconfig.json", config), ("base.json", shared)];
        files.extend_from_slice(sources);
        let base = repository(&files);
        put(base.path(), "dist/index.js", "export function active(){}");
        let scan = map_one(base.path(), 1, None);
        assert_eq!(scan.hot[0].mapping.as_deref() == Some("tsconfig"), mapped);
        assert_eq!(scan.hot[0].known, mapped);
    }
}

#[test]
fn a_file_only_the_project_has_is_named() {
    let root = tree(&[
        (".gitignore", "_version.py\ndata.json\nvenv/\ntarget/\n"),
        ("src/_version.py", ""),
        ("data.json", "{}"),
        ("new.json", "{}"),
        ("venv/site-packages/click.py", ""),
        ("extra/.git/HEAD", ""),
        ("extra/helper.py", ""),
        ("target/release/app.exe", ""),
    ]);
    fa_app::git::run(root.path(), &["init", "-q"]).unwrap();
    let base = tree(&[]);
    let explain = |message: &str| explain_missing(root.path(), base.path(), message, false, None);
    let inside = base.path().join("data.json");
    for (message, file) in [
        ("ModuleNotFoundError: No module named '_version'".to_owned(), "src/_version.py"),
        ("No such file or directory: 'data.json'".to_owned(), "data.json"),
        (format!("ENOENT: no such file, open '{}'", inside.display()), "data.json"),
        (format!("stat {}: file not found", inside.display()), "data.json"),
    ] {
        let said = explain(&message).unwrap();
        assert!(
            said.ends_with(&format!(
                "\n{file} is in your project, but Git ignores it, so the private copy does not have it."
            )),
            "{said}"
        );
    }
    let nested = explain("FileNotFoundError: No such file or directory: 'extra/helper.py'").unwrap();
    assert!(nested.contains("in a repository of its own"), "{nested}");
    for message in [
        "No such file or directory: 'new.json'",
        "No such file or directory: 'gone.json'",
        "No such file or directory: '../../x.json'",
        "ModuleNotFoundError: No module named 'click'",
        "ValueError: bad value 'data.json'",
    ] {
        assert_eq!(explain(message), None, "{message}");
    }
    let program = explain("cannot find the program target/release/app.exe").unwrap();
    assert!(
        program.starts_with(
            "target/release/app.exe exists in your project and was excluded by .gitignore (.gitignore:4:target/). "
        ),
        "{program}"
    );
    assert!(program.ends_with("Set [checks].build in fast.toml to create it in the private copy."), "{program}");
}

#[test]
fn godot_import_respects_the_command_boundary() {
    let dir = tree(&[("game/project.godot", "config_version=5")]);
    let argv = words("godot4 --path game --headless -- --path other");
    let request = Request { argv: &argv, ..Request::default() };
    let run = chosen(dir.path(), request);
    assert_eq!(joined(&run.build), "godot4 --headless --path game --import");
    assert_eq!(run.argv, Some(argv.clone()));
    assert!(chosen(dir.path(), Request { no_infer: true, ..request }).build.is_none());
    assert_eq!(joined(&chosen(dir.path(), Request { build: &words("make assets"), ..request }).build), "make assets");
    for command in [
        "godot --path game --import",
        "godot --path game --editor",
        "godot --path game/../game",
        "godot --path",
        "godot --path missing",
        "other --path game",
    ] {
        let argv = words(command);
        assert!(chosen(dir.path(), Request { argv: &argv, ..Request::default() }).build.is_none(), "{command}");
    }
}
