//! Builds a SwiftPM product or an Xcode scheme, then instruments Swift source for a single run.

use crate::backend::Profile;
use crate::hotspot::Hotspot;
use crate::hotspot::Param;
use crate::measurement::Ctx;
use crate::native::Patches;
use crate::util::{self, combined, output, tail};
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, Instant};
use tree_sitter::{Node, Parser};

const RUNTIME: &str = include_str!("swift/Runtime.swift");

pub fn is_swift(program: &str) -> bool {
    matches!(util::program_stem(program).as_str(), "swift" | "xcodebuild")
}

pub fn resolve(program: &str, args: &[String], root: &Path) -> Result<String> {
    if util::program_stem(program) == "xcodebuild" {
        ensure!(cfg!(target_os = "macos"), "xcodebuild requires macOS and Xcode; use swift run for Swift packages");
        let exe = if program.contains(['/', '\\']) { root.join(program) } else { PathBuf::from(program) };
        checked(Command::new(&exe).arg("-version").current_dir(root), "xcodebuild -version")?;
        Build::parse(&exe.to_string_lossy(), args, root)?;
        return Ok(exe.to_string_lossy().into_owned());
    }
    let exe = crate::cfamily::resolve(program, root).context("install the Swift toolchain and put swift on PATH")?;
    Build::parse(&exe, args, root)?;
    Ok(exe)
}

enum Build<'a> {
    Package { options: &'a [String], product: &'a str, args: &'a [String] },
    Xcode { options: &'a [String], args: &'a [String] },
}

impl<'a> Build<'a> {
    fn parse(exe: &str, args: &'a [String], root: &Path) -> Result<Self> {
        let end = args.iter().position(|a| a == "--").unwrap_or(args.len());
        let app = args.get(end + 1..).unwrap_or_default();
        let build = &args[..end];
        if util::program_stem(exe) == "xcodebuild" {
            ensure!(
                build.windows(2).any(|p| p[0] == "-scheme" && !p[1].starts_with('-')),
                "select a macOS app scheme with xcodebuild -scheme NAME"
            );
            let options = build.strip_suffix(&["build".into()]).unwrap_or(build);
            ensure!(
                !options.iter().any(|a| matches!(
                    a.as_str(),
                    "archive" | "clean" | "test" | "install" | "build" | "-showBuildSettings" | "-list"
                )),
                "give the Xcode scheme and build settings, optionally followed by build"
            );
            return Ok(Self::Xcode { options, args: app });
        }
        ensure!(root.join("Package.swift").is_file(), "run Fast Anything from the Swift package root (Package.swift)");
        ensure!(
            build.first().is_some_and(|a| a == "run") && build.len() >= 2,
            "use swift run -c release PRODUCT, then -- followed by any app arguments"
        );
        let product = &build[build.len() - 1];
        let options = &build[1..build.len() - 1];
        ensure!(
            !product.starts_with('-') && !product.contains(['/', '\\']) && product != "." && product != "..",
            "give the executable product name after the swift run options"
        );
        ensure!(
            !options.iter().any(|a| a == "--package-path"
                || a.starts_with("--package-path=")
                || a == "--repl"
                || a == "--skip-build"),
            "use fast --dir to select the package and allow it to build"
        );
        Ok(Self::Package { options, product, args: app })
    }

    fn args(&self) -> &[String] {
        match self {
            Self::Package { args, .. } | Self::Xcode { args, .. } => args,
        }
    }

    fn source_paths(&self, ctx: &Ctx, exe: &str) -> Result<Vec<PathBuf>> {
        match self {
            Self::Package { product, .. } => {
                let result = checked(
                    Command::new(exe).current_dir(&ctx.root).args(["package", "describe", "--type", "json"]),
                    "swift package describe",
                )?;
                let package: SwiftPackage =
                    serde_json::from_slice(&result.stdout).context("reading SwiftPM target sources")?;
                package.paths(&ctx.root, product)
            }
            Self::Xcode { .. } => {
                let mut files = Vec::new();
                sources(&ctx.root, &mut files)?;
                Ok(files)
            }
        }
    }

    fn binary(&self, ctx: &Ctx, exe: &str) -> Result<PathBuf> {
        let mut cmd = Command::new(exe);
        cmd.current_dir(&ctx.root);
        match self {
            Self::Package { options, product, .. } => {
                cmd.args(["build", "-c", "release"]).args(*options).args(["--product", product]);
                checked(&mut cmd, "swift build")?;
                let result = checked(cmd.arg("--show-bin-path"), "swift build --show-bin-path")?;
                let path = String::from_utf8(result.stdout).context("SwiftPM build path is not UTF-8")?;
                let mut bin = ctx.root.join(path.trim()).join(product);
                if cfg!(windows) {
                    bin.as_mut_os_string().push(".exe");
                }
                ensure!(bin.is_file(), "Swift package executable not found: {}", bin.display());
                Ok(bin)
            }
            Self::Xcode { options, .. } => {
                if !options.iter().any(|arg| arg == "-configuration") {
                    cmd.args(["-configuration", "Release"]);
                }
                if !options.iter().any(|arg| arg == "-destination") {
                    cmd.args(["-destination", "platform=macOS"]);
                }
                cmd.args(*options);
                let settings = checked(
                    Command::new(exe).current_dir(&ctx.root).args(cmd.get_args()).args(["-showBuildSettings", "-json"]),
                    "xcodebuild -showBuildSettings",
                )?;
                let settings: Vec<XcodeTarget> =
                    serde_json::from_slice(&settings.stdout).context("reading Xcode build settings")?;
                let bin = xcode_binary(&settings)?;
                checked(cmd.arg("build"), "xcodebuild")?;
                ensure!(bin.is_file(), "Xcode built no macOS executable at {}", bin.display());
                Ok(bin)
            }
        }
    }
}

#[derive(Deserialize)]
struct SwiftPackage {
    targets: Vec<SwiftTarget>,
}

#[derive(Deserialize)]
struct SwiftTarget {
    module_type: String,
    path: PathBuf,
    sources: Vec<PathBuf>,
    #[serde(default)]
    product_memberships: Vec<String>,
}

impl SwiftPackage {
    fn paths(self, root: &Path, product: &str) -> Result<Vec<PathBuf>> {
        let canonical_root = root.canonicalize()?;
        let mut files = Vec::new();
        for target in self
            .targets
            .into_iter()
            .filter(|t| t.module_type == "SwiftTarget" && t.product_memberships.iter().any(|name| name == product))
        {
            for file in target.sources {
                if file.extension().is_none_or(|ext| ext != "swift") {
                    continue;
                }
                let path = root.join(&target.path).join(file).canonicalize()?;
                let relative =
                    path.strip_prefix(&canonical_root).context("Swift target source lies outside the project")?;
                files.push(root.join(relative));
            }
        }
        ensure!(!files.is_empty(), "Swift package product {product:?} has no local Swift source files");
        Ok(files)
    }
}

#[derive(Deserialize)]
struct XcodeTarget {
    #[serde(rename = "buildSettings")]
    settings: BTreeMap<String, serde_json::Value>,
}

fn xcode_binary(settings: &[XcodeTarget]) -> Result<PathBuf> {
    let executables: BTreeSet<PathBuf> = settings
        .iter()
        .filter_map(|target| {
            let get = |key| target.settings.get(key)?.as_str();
            if get("PLATFORM_NAME")? != "macosx" || get("WRAPPER_EXTENSION")? != "app" {
                return None;
            }
            Some(Path::new(get("TARGET_BUILD_DIR")?).join(get("EXECUTABLE_PATH")?))
        })
        .collect();
    ensure!(executables.len() == 1, "the Xcode scheme must build exactly one macOS .app");
    executables.into_iter().next().context("missing Xcode executable")
}

fn checked(cmd: &mut Command, what: &str) -> Result<Output> {
    let result = output(cmd, what)?;
    ensure!(result.status.success(), "{what} failed ({}):\n{}", result.status, tail(&combined(&result), 40));
    Ok(result)
}

fn sources(dir: &Path, files: &mut Vec<PathBuf>) -> Result<()> {
    for entry in fs::read_dir(dir).with_context(|| format!("reading {}", dir.display()))? {
        let entry = entry?;
        let ty = entry.file_type()?;
        let path = entry.path();
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if ty.is_dir()
            && !name.starts_with('.')
            && !matches!(
                name.as_ref(),
                "Tests"
                    | "Pods"
                    | "Carthage"
                    | "build"
                    | "DerivedData"
                    | "Packages"
                    | "vendor"
                    | "node_modules"
                    | "target"
            )
        {
            sources(&path, files)?;
        } else if ty.is_file() && name.ends_with(".swift") && name != "Package.swift" {
            files.push(path);
        }
    }
    Ok(())
}

fn rust_type(s: &str) -> Option<String> {
    let s = s.trim();
    Some(match s {
        "Int" | "Int64" => "i64".into(),
        "UInt" | "UInt64" => "u64".into(),
        "Int8" => "i8".into(),
        "Int16" => "i16".into(),
        "Int32" => "i32".into(),
        "UInt8" => "u8".into(),
        "UInt16" => "u16".into(),
        "UInt32" => "u32".into(),
        "Bool" => "bool".into(),
        "Float" => "f32".into(),
        "Double" => "f64".into(),
        "String" => "String".into(),
        _ => format!("Vec<{}>", rust_type(s.strip_prefix('[')?.strip_suffix(']')?)?),
    })
}

fn parse(text: &str) -> Result<tree_sitter::Tree> {
    let mut parser = Parser::new();
    parser.set_language(&tree_sitter_swift::LANGUAGE.into()).context("initializing the Swift parser")?;
    parser.parse(text, None).context("parsing Swift")
}

fn text_at<'a>(node: Node<'_>, source: &'a str) -> &'a str {
    &source[node.byte_range()]
}

fn nodes(root: Node<'_>) -> impl Iterator<Item = Node<'_>> {
    let mut cursor = root.walk();
    let mut first = true;
    std::iter::from_fn(move || {
        if first {
            first = false;
        } else if !cursor.goto_first_child() {
            while !cursor.goto_next_sibling() {
                if !cursor.goto_parent() {
                    return None;
                }
            }
        }
        Some(cursor.node())
    })
}

#[derive(Clone)]
struct Function {
    info: Hotspot,
    params: Vec<Param>,
    start: usize,
    end: usize,
    instrument: bool,
}

fn read_functions(source: &str, file: &str) -> Result<Vec<Function>> {
    let tree = parse(source)?;
    let mut functions = Vec::new();
    for node in nodes(tree.root_node()).filter(|n| n.kind() == "function_declaration" && !n.has_error()) {
        let (Some(name), Some(body)) = (node.child_by_field_name("name"), node.child_by_field_name("body")) else {
            continue;
        };
        let name = text_at(name, source);
        let header = &source[node.start_byte()..body.start_byte()];
        let mut cursor = node.walk();
        let modifiers = node
            .named_children(&mut cursor)
            .find(|n| n.kind() == "modifiers")
            .map(|n| text_at(n, source))
            .unwrap_or_default();
        let parent = node.parent();
        let top_level = parent.is_some_and(|p| p.kind() == "source_file");
        let owner = parent
            .and_then(|p| p.parent())
            .filter(|p| p.kind() == "class_declaration")
            .and_then(|p| p.child_by_field_name("name"))
            .map(|n| text_at(n, source).to_string());
        let static_method = owner.is_some() && modifiers.split_whitespace().any(|w| w == "static");
        let special = header.split(|c: char| !c.is_alphanumeric() && c != '_').any(|w| {
            matches!(
                w,
                "async"
                    | "throws"
                    | "rethrows"
                    | "inout"
                    | "borrowing"
                    | "consuming"
                    | "sending"
                    | "isolated"
                    | "mutating"
                    | "deinit"
                    | "yield"
            )
        });
        let instrument = !special
            && !header.contains('@')
            && !header.contains("-> some ")
            && (top_level || owner.is_some())
            && !name.starts_with("__FA");
        let mut blockers = Vec::new();
        if !instrument || !(top_level || static_method) || header.contains('<') || header.contains("...") {
            blockers.push("requires a synchronous free function or static method with value parameters".into());
        }
        let ret = node.child_by_field_name("return_type").map(|n| text_at(n, source).trim()).unwrap_or("Void");
        if rust_type(ret).is_none() {
            blockers.push(format!("returns a {ret}"));
        }
        let params: Vec<_> = node
            .named_children(&mut cursor)
            .filter(|n| n.kind() == "parameter")
            .map(|p| {
                let name = p.child_by_field_name("name").map(|n| text_at(n, source)).unwrap_or_default();
                let annotation = p.child_by_field_name("type").map(|n| text_at(n, source).trim().to_string());
                Param { name: name.into(), annotation, ..Param::default() }
            })
            .collect();
        if params.iter().any(|p| {
            p.name.is_empty()
                || p.name == "_"
                || p.name.starts_with('\x60')
                || p.annotation.as_deref().and_then(rust_type).is_none()
        }) {
            blockers.push("has a parameter that is not a plain value".into());
        }
        let line = node.start_position().row as u32 + 1;
        let qualname = owner.as_ref().map_or_else(|| name.into(), |o| format!("{o}.{name}"));
        functions.push(Function {
            params,
            info: Hotspot {
                file: file.into(),
                line,
                end_line: node.end_position().row as u32 + 1,
                name: name.into(),
                qualname,
                kind: "function".into(),
                owner,
                blockers,
                ..Hotspot::default()
            },
            start: body.start_byte() + 1,
            end: body.end_byte() - 1,
            instrument,
        });
    }
    let known: BTreeSet<_> = functions.iter().map(|f| f.info.name.clone()).collect();
    for f in &mut functions {
        if f.info.portable() {
            let body =
                tree.root_node().descendant_for_byte_range(f.start - 1, f.end + 1).context("missing Swift body")?;
            effects(f, body, source, &known);
        }
    }
    Ok(functions)
}

fn effects(f: &mut Function, body: Node<'_>, source: &str, known: &BTreeSet<String>) {
    let mut locals: BTreeSet<&str> = f.params.iter().map(|p| p.name.as_str()).collect();
    for node in nodes(body) {
        let pattern = match node.kind() {
            "property_declaration" => node.child_by_field_name("name"),
            "for_statement" => node.child_by_field_name("item"),
            _ => None,
        };
        if let Some(pattern) = pattern {
            locals.extend(nodes(pattern).filter(|p| p.kind() == "simple_identifier").map(|p| text_at(p, source)));
        }
    }
    const PURE: &[&str] = &[
        "min",
        "max",
        "abs",
        "stride",
        "count",
        "isEmpty",
        "append",
        "reserveCapacity",
        "first",
        "last",
        "indices",
        "utf8",
        "utf16",
        "contains",
        "reversed",
        "sort",
        "sorted",
        "lowercased",
        "uppercased",
        "hasPrefix",
        "hasSuffix",
        "repeating",
        "capacity",
        "through",
        "from",
        "to",
        "by",
        "enumerated",
        "reduce",
        "map",
        "filter",
        "joined",
        "separator",
        "truncatingIfNeeded",
        "exactly",
    ];
    let mut calls = BTreeSet::new();
    let mut unknown = BTreeSet::new();
    for node in nodes(body) {
        if node.kind() == "simple_identifier" {
            let word = text_at(node, source);
            if locals.contains(word)
                || PURE.contains(&word)
                || rust_type(word).is_some()
                || word.strip_prefix('$').is_some_and(|n| n.parse::<u32>().is_ok())
            {
                continue;
            }
            if known.contains(word) && node.parent().is_some_and(|n| n.kind() == "call_expression") {
                if word != f.info.name {
                    calls.insert(word.to_string());
                }
            } else {
                unknown.insert(word);
            }
        } else if matches!(
            node.kind(),
            "self_expression"
                | "super_expression"
                | "macro_invocation"
                | "throw_statement"
                | "try_expression"
                | "await_expression"
                | "unsafe_expression"
        ) {
            unknown.insert(node.kind());
        }
    }
    f.info.calls = calls.into_iter().collect();
    if !unknown.is_empty() {
        f.info.blockers.push(format!(
            "uses unverified state or calls: {}",
            unknown.into_iter().take(4).collect::<Vec<_>>().join(", ")
        ));
    }
}

fn runtime(name: &str, filename: &str) -> String {
    RUNTIME.replace("__FA_RUNTIME__", name).replace("__FA_TRACE_FILE__", filename)
}

fn instrument(source: &str, mut changes: Vec<(usize, String)>, support: &str) -> String {
    changes.sort_by_key(|c| std::cmp::Reverse(c.0));
    let extra: usize = changes.iter().map(|(_, value)| value.len()).sum();
    let mut modified = String::with_capacity(source.len() + extra + 1 + support.len());
    let mut last = 0usize;
    for (offset, value) in changes.into_iter().rev() {
        modified.push_str(&source[last..offset]);
        modified.push_str(&value);
        last = offset;
    }
    modified.push_str(&source[last..]);
    modified.push('\n');
    modified.push_str(support);
    modified
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Timing {
    calls: u64,
    own: u64,
    total: u64,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Trace {
    functions: BTreeMap<usize, Timing>,
    calls: u64,
    skipped: u64,
    nanos: u64,
    cases: Vec<String>,
}

fn run(
    bin: &Path,
    args: &[String],
    ctx: &Ctx,
    trace: &Path,
    samples: usize,
    duration: Option<f64>,
) -> Result<(Output, f64)> {
    let now = Instant::now();
    let mut command = Command::new(bin);
    command
        .args(args)
        .current_dir(&ctx.root)
        .env(crate::python::DISABLE_ENV, "1")
        .env("FAST_ANYTHING_SWIFT_TRACE", trace)
        .env("FAST_ANYTHING_SWIFT_SAMPLES", samples.to_string());
    let timeout = duration.map(Duration::try_from_secs_f64).transpose().context("invalid Swift scan duration")?;
    let (result, stopped) = util::output_for(&mut command, "Swift app", timeout, Duration::from_secs(2))?;
    ensure!(
        result.status.success() || stopped,
        "the Swift app failed ({}):\n{}",
        result.status,
        tail(&combined(&result), 30)
    );
    Ok((result, now.elapsed().as_secs_f64()))
}

pub fn profile(ctx: &Ctx, exe: &str, args: &[String], duration: Option<f64>) -> Result<Profile> {
    let build = Build::parse(exe, args, &ctx.root)?;
    let mut paths = build.source_paths(ctx, exe)?;
    paths.sort_unstable();
    paths.dedup();
    let mut found = Vec::new();
    let mut traces = Vec::new();
    let trace = ctx.fast.join("swift-trace");
    fs::create_dir_all(&trace)?;
    let mut patches = Patches::new(ctx)?;
    for (number, path) in paths.iter().enumerate() {
        let text = fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        let file = util::forward_slashes(path.strip_prefix(&ctx.root)?);
        let mut changes = Vec::new();
        for f in read_functions(&text, &file)?.into_iter().filter(|f| f.instrument) {
            let i = found.len();
            changes.push((f.start, format!(" return __FAProfile.profile({i}, {{ ")));
            changes.push((f.end, "\n})\n".into()));
            found.push(f.info);
        }
        if !changes.is_empty() {
            let filename = format!("profile-{number}.json");
            let output = trace.join(&filename);
            let _ = fs::remove_file(&output);
            traces.push(output);
            patches.write(path, &instrument(&text, changes, &runtime("__FAProfile", &filename)))?;
        }
    }
    ensure!(!found.is_empty(), "no Swift functions with supported profiling signatures found");
    let bin = build.binary(ctx, exe);
    patches.restore()?;
    let (_, wall) = run(&bin?, build.args(), ctx, &trace, 0, duration)?;
    let mut functions = Vec::new();
    for path in traces.iter().filter(|p| p.is_file()) {
        let result: Trace = serde_json::from_slice(&fs::read(path)?)?;
        for (index, time) in result.functions {
            let mut hs = found.get(index).context("invalid Swift profile function index")?.clone();
            hs.ncalls = time.calls;
            hs.tottime = time.own as f64 / 1e9;
            hs.cumtime = time.total as f64 / 1e9;
            functions.push(hs);
        }
    }
    ensure!(
        !functions.is_empty(),
        "the Swift app produced no profile; check the selected product and exercise its functions"
    );
    let notes = vec!["Swift timings include instrumentation overhead. Use --calibrate for a baseline.".into()];
    Ok(Profile { wall, functions, notes, called: None, waits: Vec::new() })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn finds_value_functions_and_blocks_state() {
        let source = r#"
        let outside = 8
        func plus(_ x: Int, by y: Int) -> Int { x + y }
        func readOutside(_ x: Int) -> Int { x + outside }
        func report(_ x: Int) -> Int { print(x); return x }
        func asynchronous(_ x: Int) async -> Int { x }
        enum Work {
            static func total(_ values: [Int]) -> Int {
                var sum = 0
                for value in values { sum += value }
                return sum
            }
        }
        "#;
        let funcs = read_functions(source, "Work.swift").unwrap();
        let find = |name| funcs.iter().find(|f| f.info.name == name).unwrap();
        let plus = find("plus");
        assert!(plus.info.portable(), "{:?}", plus.info.blockers);
        assert!(!find("readOutside").info.portable());
        assert!(!find("report").info.portable());
        assert!(!find("asynchronous").instrument);
        assert!(find("total").info.portable(), "{:?}", find("total").info.blockers);
    }

    #[test]
    fn selects_only_the_macos_app_from_build_settings() {
        let settings: Vec<XcodeTarget> = serde_json::from_value(json!([
            {"buildSettings":{"PLATFORM_NAME":"macosx","WRAPPER_EXTENSION":"app",
                "TARGET_BUILD_DIR":"/tmp/build","EXECUTABLE_PATH":"App.app/Contents/MacOS/App"}},
            {"buildSettings":{"PLATFORM_NAME":"iphoneos","WRAPPER_EXTENSION":"app",
                "TARGET_BUILD_DIR":"/tmp/build","EXECUTABLE_PATH":"Other.app/Other"}}
        ]))
        .unwrap();
        assert_eq!(xcode_binary(&settings).unwrap(), Path::new("/tmp/build/App.app/Contents/MacOS/App"));
        assert!(xcode_binary(&settings[1..]).is_err());
    }

    /// swiftc, when the toolchain is installed.
    fn swiftc() -> Option<&'static str> {
        ["swiftc"].into_iter().find(|p| Command::new(p).arg("-version").output().is_ok_and(|o| o.status.success()))
    }

    /// The profiler runtime in a real build, two files each with a copy of it: a caller's own time
    /// leaves out what its callees took (across files too), a recursive function's total is its
    /// outermost call's. The times are the program's own, so these are identities, not guesses.
    #[test]
    fn the_profile_separates_own_time_from_callees_and_counts_recursion_once() {
        let Some(swiftc) = swiftc() else {
            eprintln!("no swiftc on PATH, skipping");
            return;
        };
        let dir = std::env::temp_dir().join(format!("fa-swift-profile-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let trace = dir.join("trace");
        fs::create_dir_all(&trace).unwrap();
        let sources = [
            (
                "main.swift",
                "func outer(_ n: Int) -> Int {\n    var sum = 0\n    for i in 0..<n { sum &+= inner(i) }\n    return sum\n}\n\
                 func sumTo(_ n: Int) -> Int {\n    if n == 0 { return 0 }\n    return n + sumTo(n - 1)\n}\n\
                 print(outer(300), sumTo(200))\n",
            ),
            (
                "Work.swift",
                "func inner(_ x: Int) -> Int {\n    var s = x\n    for k in 0..<3000 { s = s &* 31 &+ k }\n    return s\n}\n",
            ),
        ];
        let result = (|| -> Result<(Vec<String>, Vec<Trace>)> {
            let mut found = Vec::new();
            let mut traces = Vec::new();
            let mut files = Vec::new();
            for (number, (file, text)) in sources.iter().enumerate() {
                let mut changes = Vec::new();
                for f in read_functions(text, file)?.into_iter().filter(|f| f.instrument) {
                    changes.push((f.start, format!(" return __FAProfile.profile({}, {{ ", found.len())));
                    changes.push((f.end, "\n})\n".into()));
                    found.push(f.info.name);
                }
                let name = format!("profile-{number}.json");
                fs::write(dir.join(file), instrument(text, changes, &runtime("__FAProfile", &name)))?;
                traces.push(trace.join(name));
                files.push(dir.join(file));
            }
            let app = dir.join(if cfg!(windows) { "app.exe" } else { "app" });
            let built = Command::new(swiftc).args(&files).arg("-o").arg(&app).current_dir(&dir).output()?;
            ensure!(built.status.success(), "swiftc failed:\n{}", combined(&built));
            let ran = Command::new(&app).current_dir(&dir).env("FAST_ANYTHING_SWIFT_TRACE", &trace).output()?;
            ensure!(ran.status.success(), "the app failed:\n{}", combined(&ran));
            let traces =
                traces.iter().map(|p| Ok(serde_json::from_slice(&fs::read(p)?)?)).collect::<Result<Vec<Trace>>>()?;
            Ok((found, traces))
        })();
        let _ = fs::remove_dir_all(&dir);
        let (found, traces) = result.unwrap();
        let time = |name: &str| {
            let index = found.iter().position(|n| n == name).unwrap_or_else(|| panic!("{name} wasn't instrumented"));
            let trace =
                traces.iter().find_map(|t| t.functions.get(&index)).unwrap_or_else(|| panic!("{name}: no time"));
            (trace.calls, trace.own, trace.total)
        };
        let (outer, inner, sum) = (time("outer"), time("inner"), time("sumTo"));
        assert_eq!((outer.0, inner.0, sum.0), (1, 300, 201));
        assert!(inner.2 > 0 && inner.1 == inner.2, "a function that calls no one: {inner:?}");
        assert_eq!(outer.1 + inner.2, outer.2, "outer's own time is what inner didn't take: {outer:?} {inner:?}");
        assert!(outer.1 < outer.2, "{outer:?}");
        assert_eq!(sum.1, sum.2, "each recursive call's own time adds up to the outermost call's total: {sum:?}");
    }

    #[test]
    fn instrument_preserves_reverse_order_for_equal_offsets() {
        let src = "func f() { return 1 }\n";
        let pos = src.find('{').unwrap() + 1;
        let out = instrument(src, vec![(pos, "A".into()), (pos, "B".into())], "// rt");
        assert_eq!(out, "func f() {BA return 1 }\n\n// rt");
    }
}
