//! What a project can run: its scripts, programs and saved workloads, and which command to measure.

mod inventory;
pub(crate) mod npm;
mod programs;
pub(crate) mod tsconfig;

use std::path::{Component, Path, PathBuf};

use anyhow::{Context as _, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use toml::{Table, Value};

pub use inventory::{Checks, Inspection, Package, Suggestion, inspect};
use inventory::{Manifest, inventory, manager, root_package};
use npm::{Manager, forwarded_workspaces, launcher, loaders, script_command};

/// What the person asked for.
#[derive(Debug, Clone, Copy, Default)]
pub struct Request<'a> {
    pub argv: &'a [String],
    pub workload: Option<&'a str>,
    pub script: Option<&'a str>,
    pub workspace: Option<&'a str>,
    pub no_infer: bool,
    pub test: &'a [String],
    pub build: &'a [String],
}

/// What will run. A missing `argv` means the workload saved in `fast.toml`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Execution {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub argv: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub build: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub typecheck: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub test: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub test_warning: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub imports: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub config: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub script: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    /// A program built before the scan: running it cannot show the effect of an edit to its sources.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prebuilt: Option<String>,
}

#[derive(Debug, Clone, Copy)]
enum Kind {
    Build,
    Typecheck,
    Test,
}
const KINDS: [Kind; 3] = [Kind::Build, Kind::Typecheck, Kind::Test];

impl Execution {
    fn check(&mut self, kind: Kind) -> &mut Option<Vec<String>> {
        match kind {
            Kind::Build => &mut self.build,
            Kind::Typecheck => &mut self.typecheck,
            Kind::Test => &mut self.test,
        }
    }
}

fn given(argv: &[String]) -> Option<Vec<String>> {
    (!argv.is_empty()).then(|| argv.to_vec())
}

/// A text file without its byte-order mark.
fn text(path: &Path) -> Result<String> {
    let text = std::fs::read_to_string(path).with_context(|| format!("Cannot read {}", path.display()))?;
    Ok(text.strip_prefix('\u{feff}').map(str::to_owned).unwrap_or(text))
}

/// `path` with `.` and `..` resolved by name alone, as a shell would read it.
pub(crate) fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir if matches!(out.components().next_back(), Some(Component::Normal(_))) => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}

/// The place of `path` below `dir`, with forward slashes.
pub(crate) fn local(dir: &Path, path: &Path) -> Option<String> {
    let (dir, path) = (normalize(dir), normalize(path));
    let below = path.components().skip(dir.components().count());
    crate::paths::inside(&dir, &path).then(|| crate::paths::slashes(&below.collect::<PathBuf>()))
}

/// `fast.toml`, read loosely: the worker is the one that checks it.
struct Saved(Table);

impl Saved {
    fn read(root: &Path) -> Result<Option<Saved>> {
        let path = root.join("fast.toml");
        if !path.exists() {
            return Ok(None);
        }
        let table = text(&path)?.parse().with_context(|| format!("Cannot read {}", path.display()))?;
        Ok(Some(Saved(table)))
    }

    fn workloads(&self) -> impl Iterator<Item = &Table> {
        self.0.get("workload").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_table)
    }

    fn names(&self) -> Vec<String> {
        self.workloads().filter_map(|w| w.get("name")?.as_str().map(str::to_owned)).collect()
    }

    /// The named workload, or the first.
    fn workload(&self, name: Option<&str>) -> Option<&Table> {
        self.workloads().find(|w| name.is_none() || w.get("name").and_then(Value::as_str) == name)
    }

    fn check(&self, name: &str) -> Option<&Value> {
        let value = self.0.get("checks")?.get(name)?;
        (value.as_str() != Some("") && value.as_bool() != Some(false)).then_some(value)
    }
}

fn owned(words: &[&str]) -> Vec<String> {
    words.iter().map(|word| (*word).to_owned()).collect()
}

fn words(line: &str) -> Vec<String> {
    line.split_whitespace().map(str::to_owned).collect()
}

fn run_of(workload: &Table) -> Option<Vec<String>> {
    match workload.get("run")? {
        Value::String(line) => Some(words(line)),
        Value::Array(list) => Some(list.iter().filter_map(|a| a.as_str().map(str::to_owned)).collect()),
        _ => None,
    }
}

/// The command of a saved workload (the first one when no name is given), for display.
pub fn workload_command(root: &Path, name: Option<&str>) -> Option<Vec<String>> {
    run_of(Saved::read(root).ok()??.workload(name)?)
}

/// Whether `fast.toml` names a build: the private copy then holds the program it writes.
pub fn configured_build(root: &Path) -> bool {
    Saved::read(root).ok().flatten().is_some_and(|saved| saved.check("build").is_some())
}

/// Whether the private copy needs the Rust dependencies: a script in a mixed workspace does not.
pub fn needs_cargo(root: &Path, selected: &Execution, workload: Option<&str>) -> bool {
    if !root.join("Cargo.lock").exists() {
        return false;
    }
    let argv = selected.argv.clone().or_else(|| workload_command(root, workload));
    let Some(command) = argv.as_ref().and_then(|argv| argv.first()) else { return true };
    if selected.build.is_some() || configured_build(root) {
        return true;
    }
    let name = command.rsplit(['/', '\\']).next().unwrap_or(command).to_ascii_lowercase();
    let name = name.strip_suffix(".exe").unwrap_or(&name);
    let python =
        name.strip_prefix("python").is_some_and(|version| version.chars().all(|c| c.is_ascii_digit() || c == '.'));
    !(python || matches!(name, "node" | "py" | "deno" | "bun" | "tsx"))
}

/// A workload that starts a program directly, and the folder it runs in. A shell expression is left
/// to the worker.
pub(crate) fn direct_command(root: &Path, selected: &Execution, name: Option<&str>) -> Option<(Vec<String>, String)> {
    let plain = |line: &str| (!line.contains(['\\', '\'', '"', '&', '|', '>', '<', ';', '$'])).then(|| words(line));
    if let (Some(script), Some(workspace)) = (&selected.script, &selected.workspace) {
        let manifest = Manifest::read(&root.join(workspace)).ok()?;
        return Some((plain(manifest.script(script)?)?, workspace.clone()));
    }
    if let Some(argv) = &selected.argv {
        return Some((argv.clone(), String::new()));
    }
    let saved = Saved::read(root).ok()??;
    let workload = saved.workload(name)?;
    let argv = match workload.get("run")? {
        Value::String(line) => plain(line)?,
        _ => run_of(workload)?,
    };
    let cwd = workload.get("cwd").and_then(Value::as_str).unwrap_or_default();
    Some((argv, cwd.to_owned()))
}

/// The package a folder or name means, when it means just one.
fn find<'a>(packages: &'a [Package], value: &str) -> Option<&'a Package> {
    let key = value.replace('\\', "/");
    let key = key.strip_prefix("./").unwrap_or(&key);
    let key = key.strip_suffix('/').unwrap_or(key);
    let key = if key.is_empty() { "." } else { key };
    let mut matches = packages.iter().filter(|p| p.dir == key || p.name == key);
    matches.next().filter(|_| matches.next().is_none())
}

fn add_loaders(result: &mut Execution, root: &Path, command: &str, package: Option<&Package>) {
    let imports = loaders(command);
    if imports.is_empty() {
        return;
    }
    result.imports = Some(imports);
    result.config = package
        .and_then(|p| p.config.clone())
        .or_else(|| root.join("tsconfig.json").exists().then(|| "tsconfig.json".to_owned()));
}

/// Chooses the command to measure and the checks an edit must pass. `init` also looks for checks when
/// `fast.toml` already exists.
pub fn execution(root: &Path, request: &Request, init: bool) -> Result<Execution> {
    let Request { argv, workload, script, workspace, no_infer, .. } = *request;
    ensure!(script.is_none() || argv.is_empty(), "Select a package script or supply argv after --");
    ensure!(
        workspace.is_none() || argv.is_empty(),
        "Use --workspace with a package script. With raw argv, pass workspace flags to your command."
    );
    let by_script = script.is_some() || workspace.is_some();
    ensure!(workload.is_none() || !by_script, "Choose a fast.toml workload or a package script.");
    let saved = Saved::read(root)?;
    let configured = saved.as_ref().and_then(|s| s.workload(workload));
    if let (Some(name), None) = (workload, configured) {
        let names = saved.as_ref().map(Saved::names).unwrap_or_default();
        if names.is_empty() {
            bail!("No workload {name}: this project has none saved in fast.toml.");
        }
        bail!("No workload {name} in fast.toml. It has {}.", names.join(", "));
    }
    // Whether a package script is what gets measured, and so has to be chosen here.
    let selected = by_script || (saved.is_none() && argv.is_empty());
    let mut result =
        Execution { argv: given(argv), build: given(request.build), test: given(request.test), ..Execution::default() };
    let argv = result.argv.clone().or_else(|| configured.and_then(run_of)).unwrap_or_default();
    let program = argv.first().map(|a| a.to_ascii_lowercase()).unwrap_or_default();
    let stem = program.strip_suffix(".cmd").or_else(|| program.strip_suffix(".exe")).unwrap_or(&program);
    let node = matches!(stem, "node" | "tsx" | "ts-node" | "npm" | "pnpm" | "yarn" | "bun");
    if !(by_script || argv.is_empty() || node) {
        let inferred = !no_infer && saved.as_ref().is_none_or(|s| s.check("build").is_none());
        if inferred && result.build.is_none() {
            result.build = crate::built::godot_import(root, &argv).or_else(|| crate::built::cargo_build(root, &argv));
        }
        return Ok(result);
    }
    let launched = launcher(&argv, false);
    let direct = !selected && launched.script.is_none() && !argv.is_empty();
    if direct && (no_infer || (saved.is_some() && !init)) {
        if !no_infer {
            add_loaders(&mut result, root, &argv.join(" "), None);
        }
        return Ok(result);
    }
    let manifest = Manifest::read(root)?;
    // A direct command inherits checks from the root alone, so other workspaces are not read.
    let (manager, packages, suggestion) = if direct {
        let root_only = root_package(root, &manifest, &mut Vec::new());
        (manager(root, manifest.package_manager.as_deref()), root_only.into_iter().collect(), None)
    } else {
        let found = inventory(root, &manifest, saved.as_ref())?;
        if selected
            && !by_script
            && workload.is_none()
            && let Some(benchmark) = &found.benchmark
        {
            return execution(root, &Request { argv: benchmark, ..*request }, init);
        }
        (found.manager, found.packages, found.suggestion)
    };

    // npm takes several `--workspace` options and runs the script in each.
    let multiple = launched.workspaces.len() > 1 && launched.manager == Some(Manager::Npm);
    let requested = workspace
        .or_else(|| launched.workspaces.first().filter(|_| !multiple).map(String::as_str))
        .or_else(|| suggestion.as_ref().filter(|_| selected && script.is_none()).map(|s| s.workspace.as_str()));
    let root_pack = packages.iter().find(|p| p.dir == ".");
    let mut pack = requested.map_or(root_pack, |name| find(&packages, name));
    ensure!(requested.is_none() || pack.is_some(), "Choose one workspace package name or folder from fast inspect.");
    let mut script = script.map(str::to_owned).or(launched.script);
    if selected {
        let has = |p: &Package, name: &String| p.scripts.contains(name);
        if requested.is_none()
            && let Some(name) = &script
            && !pack.is_some_and(|p| has(p, name))
        {
            let mut owners = packages.iter().filter(|p| has(p, name));
            if let (Some(only), None) = (owners.next(), owners.next()) {
                pack = Some(only);
            }
        }
        let Some(pack) = pack else {
            match &script {
                Some(name) => bail!("No script {name} in this project."),
                None => bail!("No command to measure was given."),
            }
        };
        script = script.or_else(|| match pack.benchmarks.as_slice() {
            [only] => Some(only.clone()),
            _ => None,
        });
        let name = script.as_deref().context("No command to measure was given.")?;
        result.argv = Some(script_command(manager, pack, name)?);
    }

    let mut command = argv.join(" ");
    if let (Some(pack), Some(name)) = (pack, script.as_deref())
        && !multiple
        && let Some(body) = pack.body(name).filter(|body| !body.is_empty())
    {
        command = body.to_owned();
        result.script = Some(name.to_owned());
        result.workspace = Some(pack.dir.clone());
    }
    if no_infer {
        return Ok(result);
    }
    add_loaders(&mut result, root, &command, pack);
    let Some(pack) = pack.filter(|_| saved.is_none() || init) else { return Ok(result) };

    // Workspaces the command hands the work on to.
    let forwarded = if multiple {
        Some(launched.workspaces)
    } else if result.script.is_some() && pack.dir == "." {
        forwarded_workspaces(&command)
    } else {
        None
    };
    let script = script.as_deref();
    let run_of_package = |p: &Package, kind: Kind| -> Result<Option<Vec<String>>> {
        match p.checks.get(kind) {
            Some(name) if Some(name) != script => script_command(manager, p, name).map(Some),
            _ => Ok(None),
        }
    };
    if let Some(names) = forwarded.as_ref().filter(|names| names.len() > 1) {
        let mut targets: Vec<&Package> = Vec::new();
        for name in names {
            let target = find(&packages, name)
                .filter(|p| p.dir != ".")
                .context("Choose an unambiguous workspace package name or folder from fast inspect.")?;
            if !targets.iter().any(|p| p.dir == target.dir) {
                targets.push(target);
            }
        }
        for kind in KINDS {
            if result.check(kind).is_some() {
                continue;
            }
            // The root's own script covers the group, unless the command names the workspaces itself.
            let own = pack.checks.get(kind).is_some() && !multiple;
            let group = if own { None } else { npm::group_check(&targets, kind, script)? };
            *result.check(kind) = match group {
                Some(command) => Some(command),
                None => run_of_package(pack, kind)?,
            };
        }
        if result.test.is_none() && (pack.placeholder_test || targets.iter().any(|p| p.placeholder_test)) {
            result.test_warning = Some(inventory::TEST_WARNING.to_owned());
        }
        return Ok(result);
    }
    let fallback = match &forwarded {
        Some(names) => names.first().and_then(|name| find(&packages, name)),
        None => root_pack,
    };
    let emitted = npm::runs_output(&command);
    let builds = emitted || pack.out_dir.is_some() || selected || forwarded.is_some();
    for kind in KINDS {
        if result.check(kind).is_some() || (matches!(kind, Kind::Build) && !builds) {
            continue;
        }
        let owner = if pack.checks.get(kind).is_some() { Some(pack) } else { fallback };
        if let Some(owner) = owner {
            *result.check(kind) = run_of_package(owner, kind)?;
        }
    }
    if result.test.is_none() && (pack.placeholder_test || fallback.is_some_and(|p| p.placeholder_test)) {
        result.test_warning = Some(inventory::TEST_WARNING.to_owned());
    }
    Ok(result)
}

/// The `fast.toml` that `init` writes.
pub fn config_text(execution: &Execution) -> Result<String> {
    let run = execution.argv.as_ref().filter(|a| !a.is_empty()).context("A workload command is required")?;
    let list = |argv: &Vec<String>| Value::from(argv.clone()).to_string();
    let checks: String = [("build", &execution.build), ("typecheck", &execution.typecheck), ("test", &execution.test)]
        .into_iter()
        .filter_map(|(name, argv)| Some(format!("{name} = {}\n", list(argv.as_ref()?))))
        .collect();
    let heading = if checks.is_empty() { "" } else { "\n[checks]\n" };
    Ok(format!(
        "[[workload]]\nname = \"main\"\nrun = {}\n{heading}{checks}\n[proof]\nruns = 7\nmin_gain = \"3%\"\n",
        list(run)
    ))
}
