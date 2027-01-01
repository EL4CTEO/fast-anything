//! Programs of projects without scripts: one benchmark file, or those a Blood, Go or Cargo project declares.

use std::collections::BTreeSet;
use std::path::Path;

use fa_core::lang::Language;
use toml::{Table, Value};

use super::inventory::member_dirs;
use super::npm::{matches, re};
use super::{normalize, owned, text};
use crate::paths;

fn read(path: &Path) -> String {
    text(path).unwrap_or_default()
}

/// Names and types in a folder, sorted. Links are reported as links.
fn entries(dir: &Path) -> Vec<(String, std::fs::FileType)> {
    let mut found: Vec<_> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| Some((e.file_name().to_string_lossy().into_owned(), e.file_type().ok()?)))
        .collect();
    found.sort_by(|a, b| a.0.cmp(&b.0));
    found
}

/// Whether a JavaScript file imports a TypeScript file next to it, and so needs a loader.
fn imports_typescript(path: &Path, name: &str) -> bool {
    let small = std::fs::metadata(path).is_ok_and(|m| m.len() <= 256 * 1024);
    let source = if small { read(path) } else { String::new() };
    matches(re!(r#"(?i)\.[cm]?tsx?['"]"#), &source)
        && Language::from_path(name).is_some_and(|language| {
            fa_graph::index_file(name, &source, language)
                .imports
                .iter()
                .any(|i| i.top_level && matches(re!(r"(?i)^\./.*\.[cm]?tsx?$"), &i.module))
        })
}

/// The one command a project without benchmark scripts clearly offers. Nothing is picked among several.
pub(super) fn standalone(root: &Path, warnings: &mut Vec<String>) -> Option<Vec<String>> {
    let files: Vec<String> = entries(root)
        .into_iter()
        .filter(|(name, kind)| kind.is_file() && crate::find::languages::is_benchmark(name))
        .map(|(name, _)| name)
        .collect();
    let file = match files.as_slice() {
        [] => return blood(root, warnings).or_else(|| compiled(root, warnings)),
        [one] => one,
        _ => {
            warnings.push("Several benchmark files are available. Pass one command after --.".to_owned());
            return None;
        }
    };
    let lower = file.to_ascii_lowercase();
    if lower.ends_with(".py") {
        return Some(owned(&["python", file]));
    }
    let typescript = lower.ends_with("ts");
    let tsx = root.join("node_modules/tsx/package.json").exists()
        && (typescript || imports_typescript(&root.join(file), file));
    Some(if tsx { owned(&["node", "--import", "tsx", file]) } else { owned(&["node", file]) })
}

/// The programs a Blood project declares: the `entry` of every `package.blood` near the root.
fn blood(root: &Path, warnings: &mut Vec<String>) -> Option<Vec<String>> {
    fn look(dir: &Path, depth: u32, found: &mut BTreeSet<String>) {
        let source = read(&dir.join("package.blood"));
        let lines = source.lines().filter(|line| !line.trim_start().starts_with("//"));
        if let Some(entry) = re!(r#"\bentry:\s*"([0-9A-Za-z_.]+)""#) {
            for line in lines {
                found.extend(entry.captures_iter(line).map(|c| c[1].to_owned()));
            }
        }
        for (name, kind) in entries(dir) {
            if depth < 3 && kind.is_dir() && !name.starts_with('.') && name != "target" && name != "node_modules" {
                look(&dir.join(name), depth + 1, found);
            }
        }
    }
    if !root.join("package.blood").exists() && !root.join("workspace.blood").exists() {
        return None;
    }
    let mut found = BTreeSet::new();
    look(root, 0, &mut found);
    let names: Vec<String> = found.into_iter().collect();
    match names.as_slice() {
        [] => None,
        [one] => Some(owned(&["blood", "run", one])),
        [first, ..] => {
            warnings.push(format!(
                "{} Blood programs are available. Pass one with its input, e.g. -- blood run {first} -- ARGS. Found {}{}",
                names.len(),
                names[..names.len().min(40)].join(", "),
                if names.len() > 40 { " and more." } else { "." }
            ));
            None
        }
    }
}

/// `go run ./cmd/app` for every folder of the module that holds a `package main`.
fn go(root: &Path) -> Vec<Vec<String>> {
    fn look(root: &Path, dir: &str, depth: u32, found: &mut Vec<Vec<String>>) {
        let folder = root.join(dir);
        let files = entries(&folder);
        let main = files.iter().any(|(name, _)| {
            name.ends_with(".go") && !name.ends_with("_test.go") && {
                let source = read(&folder.join(name));
                matches(re!(r"(?m)^package main\b"), &source) && !matches(re!(r"(?m)^//go:build ignore\b"), &source)
            }
        });
        if main {
            let target = if dir.is_empty() { ".".to_owned() } else { format!("./{dir}") };
            found.push(owned(&["go", "run", &target]));
        }
        for (name, kind) in files {
            let skipped = name.starts_with(['.', '_'])
                || ["target", "node_modules", "vendor", "testdata"].contains(&name.as_str());
            // Another go.mod below is another module.
            if depth < 3 && kind.is_dir() && !skipped && !folder.join(&name).join("go.mod").exists() {
                let next = if dir.is_empty() { name } else { format!("{dir}/{name}") };
                look(root, &next, depth + 1, found);
            }
        }
    }
    let mut found = Vec::new();
    if root.join("go.mod").exists() {
        look(root, "", 0, &mut found);
    }
    found
}

fn manifest(dir: &Path) -> Option<Table> {
    let file = dir.join("Cargo.toml");
    // Only a regular file: a link could lead anywhere. Cargo itself explains a broken one.
    if !std::fs::symlink_metadata(&file).is_ok_and(|m| m.is_file()) {
        return None;
    }
    read(&file).parse().ok()
}

fn strings(value: Option<&Value>) -> Vec<String> {
    let list = value.and_then(Value::as_array);
    list.into_iter().flatten().filter_map(|v| v.as_str().map(str::to_owned)).collect()
}

/// The names of the programs (`bin`) or examples of a package.
fn targets(dir: &Path, manifest: &Table, kind: &str, inherited: Option<&str>) -> BTreeSet<String> {
    let package = manifest.get("package");
    let listed: Vec<&Value> = manifest.get(kind).and_then(Value::as_array).into_iter().flatten().collect();
    let field = |item: &&Value, key| item.get(key).and_then(Value::as_str).map(str::to_owned);
    let mut found: BTreeSet<String> = listed.iter().filter_map(|item| field(item, "name")).collect();
    let edition = package.and_then(|p| p.get("edition"));
    let year = edition.and_then(Value::as_str).or_else(|| {
        edition?.get("workspace")?.as_bool().filter(|yes| *yes)?;
        inherited
    });
    let auto = if kind == "bin" { "autobins" } else { "autoexamples" };
    // Before Rust 2018 an explicit target turned discovery off for its kind.
    let automatic = package
        .and_then(|p| p.get(auto)?.as_bool())
        .unwrap_or_else(|| listed.is_empty() || year.is_some_and(|year| year != "2015"));
    if !automatic || (kind == "bin" && !dir.join("src").is_dir()) {
        return found;
    }
    // A renamed target takes its source file along.
    let taken: BTreeSet<String> = listed
        .iter()
        .filter_map(|item| field(item, "path"))
        .map(|path| paths::slashes(&normalize(Path::new(&path.replace('\\', "/")))))
        .collect();
    let file =
        |path: &str| !taken.contains(path) && std::fs::symlink_metadata(dir.join(path)).is_ok_and(|m| m.is_file());
    if kind == "bin" && file("src/main.rs") {
        found.extend(package.and_then(|p| p.get("name")?.as_str()).map(str::to_owned));
    }
    let folder = if kind == "bin" { "src/bin" } else { "examples" };
    for (name, entry) in entries(&dir.join(folder)) {
        if name.starts_with('.') {
        } else if entry.is_file() {
            found.extend(name.strip_suffix(".rs").filter(|_| file(&format!("{folder}/{name}"))).map(str::to_owned));
        } else if entry.is_dir() && file(&format!("{folder}/{name}/main.rs")) {
            found.insert(name);
        }
    }
    found
}

/// `cargo run --release` for every program and example of the package or workspace.
fn cargo(root: &Path, warnings: &mut Vec<String>) -> Vec<Vec<String>> {
    let Some(top) = manifest(root) else { return Vec::new() };
    let workspace = top.get("workspace");
    let members = strings(workspace.and_then(|w| w.get("members")));
    let exclude = strings(workspace.and_then(|w| w.get("exclude")));
    let inherited = workspace.and_then(|w| w.get("package")?.get("edition")?.as_str());
    let own = top.contains_key("package").then(String::new);
    let dirs = own.into_iter().chain(member_dirs(root, &members, &exclude, warnings, "Cargo.toml"));
    let mut found = Vec::new();
    for dir in dirs {
        let folder = root.join(&dir);
        let Some(package) = (if dir.is_empty() { Some(top.clone()) } else { manifest(&folder) }) else { continue };
        let Some(name) = package.get("package").and_then(|p| p.get("name")?.as_str()) else { continue };
        let mut run = owned(&["cargo", "run", "--release"]);
        if workspace.is_some() {
            run.extend(owned(&["-p", name]));
        }
        // The target is named even when there is one: the package can have another name.
        for (kind, flag) in [("bin", "--bin"), ("example", "--example")] {
            for target in targets(&folder, &package, kind, inherited) {
                found.push([run.clone(), owned(&[flag, &target])].concat());
            }
        }
    }
    found
}

/// The programs of a Go module or Cargo package. Only a name that says benchmark is taken: another
/// program may need input, or run until it is closed.
fn compiled(root: &Path, warnings: &mut Vec<String>) -> Option<Vec<String>> {
    let mut programs = go(root);
    programs.extend(cargo(root, warnings));
    let measured: Vec<&Vec<String>> = programs
        .iter()
        .filter(|program| {
            let target = program.last().map(String::as_str).unwrap_or_default();
            let target = target.rsplit('/').next().unwrap_or(target);
            matches(re!(r"(?i)(?:^|[-_])(?:bench(?:mark)?s?|perf|workload)(?:$|[-_])"), target)
        })
        .collect();
    if let [one] = measured.as_slice() {
        return Some((*one).clone());
    }
    if programs.is_empty() {
        return None;
    }
    let shown: Vec<String> = programs.iter().take(12).map(|p| p.join(" ")).collect();
    let count = match programs.len() {
        1 => "one program".to_owned(),
        many => format!("{many} programs"),
    };
    warnings.push(format!(
        "This project has {count}: {}{}. Pass one after -- with an input that makes it work for a second or more.",
        shown.join(", "),
        if shown.len() < programs.len() { " and more" } else { "" }
    ));
    None
}
