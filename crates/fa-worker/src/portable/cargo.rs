//! Split only when we can name the executable Cargo would actually run.
//! The real build still uses the selected profile, crate, features and target.
use super::{Path, Value, json, tool};
use std::fs;
use std::path::PathBuf;
use std::process::Command;

fn cargo(prefix: &[String], base: &Path) -> Command {
    let mut cmd = Command::new(&prefix[0]);
    cmd.current_dir(base);
    if let Some(channel) = prefix.get(1).filter(|s| s.starts_with('+')) {
        cmd.arg(channel);
    }
    cmd
}

fn config_file(dir: &Path) -> PathBuf {
    let old = dir.join("config");
    if old.is_file() { old } else { dir.join("config.toml") }
}

fn read_config(dir: &Path) -> Option<toml::Table> {
    let path = config_file(dir);
    if !path.is_file() {
        return Some(toml::Table::new());
    }
    toml::from_str(&fs::read_to_string(path).ok()?).ok()
}

fn config_dirs(base: &Path) -> impl Iterator<Item = PathBuf> + '_ {
    let home = std::env::var_os("CARGO_HOME")
        .map(|path| base.join(path))
        .or_else(|| std::env::home_dir().map(|dir| dir.join(".cargo")));
    base.ancestors().map(|dir| dir.join(".cargo")).chain(home)
}

// An explicit checks.build may spell the private target directory as two
// arguments. Cargo uses the same lock regardless of the option spelling.
fn private_target(build: &[String]) -> bool {
    use std::path::Component;
    let Some(at) = build_at(build) else { return false };
    let mut args = build[at + 1..].iter().take_while(|a| a.as_str() != "--");
    while let Some(arg) = args.next() {
        let path = match arg.as_str() {
            "--target-dir" => args.next().map(String::as_str),
            _ => arg.strip_prefix("--target-dir="),
        };
        if let Some(path) = path {
            return Path::new(path)
                .components()
                .filter(|part| *part != Component::CurDir)
                .eq([Component::Normal("target".as_ref())]);
        }
    }
    false
}

// Config files resolve paths two levels above the file, but include paths
// start in the file's own directory. Inline --config uses the cwd for both.
fn lock_from_file(path: &Path, stack: &mut Vec<PathBuf>) -> anyhow::Result<Option<PathBuf>> {
    let id = path.canonicalize()?;
    anyhow::ensure!(!stack.contains(&id), "Circular Cargo config include");
    stack.push(id);
    let dir = path.parent().unwrap_or(path);
    let table = toml::from_str::<toml::Table>(&fs::read_to_string(path)?)
        .map_err(|_| anyhow::anyhow!("Cannot read Cargo configuration to check lockfile isolation"))?;
    let location = lock_from_table(&table, dir.parent().unwrap_or(dir), dir, stack)?;
    stack.pop();
    Ok(location)
}

fn lock_from_table(
    table: &toml::Table,
    root: &Path,
    dir: &Path,
    stack: &mut Vec<PathBuf>,
) -> anyhow::Result<Option<PathBuf>> {
    if let Some(lock) = table.get("resolver").and_then(|r| r.get("lockfile-path")).and_then(|v| v.as_str()) {
        return Ok(Some(root.join(lock)));
    }
    // The file's own values win, followed by later includes before earlier ones.
    let Some(includes) = table.get("include").and_then(toml::Value::as_array) else { return Ok(None) };
    for item in includes.iter().rev() {
        let Some(name) = item.as_str().or_else(|| item.get("path")?.as_str()) else {
            anyhow::bail!("Cannot resolve Cargo config include");
        };
        let path = dir.join(name);
        if item.get("optional").and_then(toml::Value::as_bool) == Some(true) && !path.try_exists()? {
            continue;
        }
        if let Some(lock) = lock_from_file(&path, stack)? {
            return Ok(Some(lock));
        }
    }
    Ok(None)
}

struct Options<'a> {
    configs: Vec<&'a str>,
    targets: Vec<usize>,
    end: usize,
}

// Config and output overrides must agree on where Cargo's options end. A
// positional argument starts application input, even without a separator.
fn options(argv: &[String]) -> Options<'_> {
    let run = run_at(argv);
    let mut args = argv.iter().enumerate();
    let mut found = Options { configs: vec![], targets: vec![], end: argv.len() };
    while let Some((at, arg)) = args.next() {
        match arg.as_str() {
            "--" => {
                found.end = at;
                break;
            }
            "--config" => {
                if let Some((_, value)) = args.next() {
                    found.configs.push(value);
                }
            }
            "--target-dir" => {
                found.targets.push(at);
                args.next();
            }
            "--color" | "-Z" | "--manifest-path" | "-m" | "--package" | "-p" | "--target" | "--features" | "-F"
            | "--jobs" | "-j" | "--message-format" | "--profile" | "--bin" | "--example" => {
                args.next();
            }
            _ if run.is_some_and(|sub| at > sub) && (arg == "-" || !arg.starts_with('-')) => {
                found.end = at;
                break;
            }
            _ if let Some(value) = arg.strip_prefix("--config=") => found.configs.push(value),
            _ if arg.starts_with("--target-dir=") => found.targets.push(at),
            _ => {}
        }
    }
    found
}

/// A runner or custom Cargo environment may require measuring cargo run
/// itself. CLI settings outrank the private environment in that case.
pub(super) fn pin_run(base: &Path, argv: &mut Vec<String>) -> anyhow::Result<()> {
    let Options { configs, targets, end } = options(argv);
    let overrides = configs.iter().any(|value| {
        base.join(value).is_file()
            || toml::from_str::<toml::Table>(value).is_ok_and(|t| t.contains_key("build") || t.contains_key("include"))
    });
    for &at in &targets {
        if argv[at] == "--target-dir" {
            anyhow::ensure!(
                argv.get(at + 1).is_some_and(|s| !s.is_empty() && !s.starts_with('-')),
                "expected a Cargo target directory"
            );
            argv[at + 1] = "target".into();
        } else {
            anyhow::ensure!(argv[at] != "--target-dir=", "expected a Cargo target directory");
            argv[at] = "--target-dir=target".into();
        }
    }
    if overrides {
        let mut flags = vec!["--config".to_owned(), "build.build-dir=\"target\"".to_owned()];
        if targets.is_empty() {
            flags.push("--target-dir=target".to_owned());
        }
        argv.splice(end..end, flags);
    }
    Ok(())
}

fn selected_lock(base: &Path, argv: &[String]) -> anyhow::Result<Option<PathBuf>> {
    for value in options(argv).configs.into_iter().rev() {
        let file = base.join(value);
        let lock = if file.is_file() {
            lock_from_file(&file, &mut Vec::new())?
        } else {
            let table = toml::from_str::<toml::Table>(value)
                .map_err(|_| anyhow::anyhow!("Cannot resolve Cargo --config to check lockfile isolation"))?;
            lock_from_table(&table, base, base, &mut Vec::new())?
        };
        if lock.is_some() {
            return Ok(lock);
        }
    }
    if let Some(path) = std::env::var_os("CARGO_RESOLVER_LOCKFILE_PATH") {
        return Ok(Some(base.join(path)));
    }
    for dir in config_dirs(base) {
        let file = config_file(&dir);
        if file.is_file()
            && let Some(lock) = lock_from_file(&file, &mut Vec::new())?
        {
            return Ok(Some(lock));
        }
    }
    Ok(None)
}

/// A redirected lockfile can otherwise be rewritten by *both* sides of a
/// comparison. Do not silently substitute a different set of dependencies.
pub(super) fn check_lock(base: &Path, build: &[String]) -> anyhow::Result<Option<PathBuf>> {
    if !private_target(build) && run_at(build).is_none() {
        return Ok(None);
    }
    let Some(lock) = selected_lock(base, build)? else { return Ok(None) };
    let outside = || {
        anyhow::anyhow!(
            "Cargo redirects its lockfile outside the private copy. Set resolver.lockfile-path to a project-local file or clear CARGO_RESOLVER_LOCKFILE_PATH."
        )
    };
    let rel = lock.strip_prefix(base).map_err(|_| outside())?;
    let mut parent = base.to_owned();
    let root = base.canonicalize()?;
    for part in rel.components() {
        match part {
            std::path::Component::Normal(name) => parent.push(name),
            std::path::Component::ParentDir if parent != base => {
                parent.pop();
            }
            _ => return Err(outside()),
        }
        if parent.is_symlink() || (parent.exists() && !parent.canonicalize()?.starts_with(&root)) {
            return Err(outside());
        }
    }
    Ok(Some(parent.strip_prefix(base)?.to_owned()))
}

/// A runner or [env] can change the program's runtime environment. Don't
/// replace Cargo with a direct launch when that would change the workload.
fn target_folder(base: &Path, prefix: &[String], explicit: Option<String>, overrides: &[String]) -> Option<String> {
    let mut configs = Vec::new();
    for config in overrides.iter().rev() {
        let path = base.join(config);
        let table = if path.is_file() { fs::read_to_string(path).ok()? } else { config.clone() };
        configs.push(toml::from_str::<toml::Table>(&table).ok()?);
    }
    if let Ok(value) = std::env::var("CARGO_BUILD_TARGET") {
        let mut env = toml::Table::new();
        env.insert("build".into(), toml::Value::Table(toml::Table::from_iter([("target".into(), value.into())])));
        configs.push(env);
    }
    for dir in config_dirs(base) {
        configs.push(read_config(&dir)?);
    }
    let mut target = explicit;
    for table in &configs {
        if table.contains_key("include")
            || table.get("env").and_then(toml::Value::as_table).is_some_and(|env| !env.is_empty())
        {
            return None;
        }
        if table
            .get("target")
            .and_then(|v| v.as_table())
            .is_some_and(|targets| targets.values().any(|t| t.get("runner").is_some()))
        {
            return None;
        }
        if target.is_none()
            && let Some(value) = table.get("build").and_then(|b| b.get("target"))
        {
            target = Some(
                if let Some(list) = value.as_array() {
                    let [only] = &list[..] else { return None };
                    only.as_str()?
                } else {
                    value.as_str()?
                }
                .to_owned(),
            );
        }
    }
    let Some(mut target) = target else {
        return (!std::env::vars_os().any(|(key, _)| {
            let key = key.to_string_lossy();
            key.starts_with("CARGO_TARGET_") && key.ends_with("_RUNNER")
        }))
        .then(String::new);
    };
    if target == "host-tuple" {
        let out = cargo(prefix, base).arg("-Vv").output().ok().filter(|o| o.status.success())?;
        target =
            std::str::from_utf8(&out.stdout).ok()?.lines().find_map(|s| s.strip_prefix("host: "))?.trim().to_owned();
    }
    if target.is_empty()
        || !target.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        || target.starts_with('.')
        || target.ends_with(".json")
    {
        return None;
    }
    let runner = format!("CARGO_TARGET_{}_RUNNER", target.to_ascii_uppercase().replace(['-', '.'], "_"));
    std::env::var_os(runner).is_none().then(|| format!("{target}/"))
}

/// Select a unique target just as `cargo run` would. A build may otherwise
/// accept two binaries of the same name and overwrite the first with the second.
fn target_name(
    prefix: &[String],
    base: &Path,
    manifest: Option<&str>,
    package: Option<&str>,
    selected: Option<(&str, String)>,
) -> Option<String> {
    if let Some((_, name)) = &selected {
        let file = base.join(manifest.unwrap_or("Cargo.toml"));
        if package.is_some()
            || !file.is_file()
            || !toml::from_str::<toml::Table>(&fs::read_to_string(&file).ok()?).ok()?.contains_key("workspace")
        {
            return Some(name.clone());
        }
    }
    let mut cmd = cargo(prefix, base);
    cmd.args(["metadata", "--no-deps", "--format-version", "1"]);
    if let Some(path) = manifest {
        cmd.args(["--manifest-path", path]);
    }
    let out = cmd.output().ok().filter(|o| o.status.success())?;
    let meta: Value = serde_json::from_slice(&out.stdout).ok()?;
    let defaults = meta["workspace_default_members"].as_array();
    let chosen: Vec<_> = meta["packages"]
        .as_array()?
        .iter()
        .filter(|p| match package {
            Some(spec) => {
                // Cargo validates the version constraint during the real build.
                let name = spec.split_once(['@', ':']).map_or(spec, |(name, _)| name);
                p["name"] == name
            }
            None => defaults.is_none_or(|d| d.is_empty() || d.contains(&p["id"])),
        })
        .collect();
    let (kind, requested) = if let Some((kind, name)) = selected {
        (kind, Some(name))
    } else {
        let mut preferred = chosen.iter().filter_map(|p| p["default_run"].as_str());
        let name = preferred.next();
        if preferred.next().is_some() {
            return None;
        }
        ("bin", name.map(str::to_owned))
    };
    let mut found = None;
    for p in chosen {
        for t in p["targets"].as_array()? {
            if !t["kind"].as_array()?.iter().any(|k| k == kind) {
                continue;
            }
            let name = t["name"].as_str()?;
            if requested.as_deref().is_none_or(|wanted| wanted == name) {
                if found.is_some() {
                    return None;
                }
                found = Some(name.to_owned());
            }
        }
    }
    found
}

#[cfg(test)]
pub(super) fn default_bin(base: &Path, package: Option<&str>) -> Option<String> {
    target_name(&["cargo".into()], base, None, package, None)
}

/// Paths such as target/debug/job.exe do not identify a package. Cargo build
/// can succeed with colliding output names, unlike cargo run. A project may
/// disambiguate by providing its own checks.build instead of this inference.
pub(super) fn check_inferred(base: &Path, build: &[String]) -> anyhow::Result<()> {
    let Some(at) = build_at(build) else { return Ok(()) };
    let [.., option, name] = build else { return Ok(()) };
    let kind = match option.as_str() {
        "--bin" => "bin",
        "--example" => "example",
        _ => return Ok(()),
    };
    anyhow::ensure!(
        target_name(&build[..at], base, None, None, Some((kind, name.clone()))).is_some(),
        "Cannot identify one Cargo {kind} named {name}. Choose a package with cargo run -p PACKAGE {option} {name} or set checks.build in fast.toml."
    );
    Ok(())
}

pub(super) fn selection(build: &[String]) -> Option<Value> {
    if tool(build.first()?) != "cargo" {
        return None;
    }
    // Named workloads can launch identically named programs with different
    // flags. Retain the argument boundaries without storing --config values.
    let hash = blake3::hash(&serde_json::to_vec(build).ok()?);
    let mut details = json!({"buildHash": hash.to_hex().as_str()});
    let mut args = build.iter().take_while(|a| a.as_str() != "--");
    while let Some(arg) = args.next() {
        let (key, inline) = arg.split_once('=').map_or((arg.as_str(), None), |(k, v)| (k, Some(v)));
        let name = match key {
            "-p" | "--package" => "package",
            "--manifest-path" | "-m" => "manifest",
            _ if key.starts_with("-m") => {
                details["manifest"] = json!(arg[2..].trim_start_matches('='));
                continue;
            }
            _ if key.starts_with("-p") && !key.starts_with("--") => {
                details["package"] = json!(arg[2..].trim_start_matches('='));
                continue;
            }
            _ => continue,
        };
        details[name] = json!(inline.or_else(|| args.next().map(String::as_str))?);
    }
    Some(details)
}

/// Global Cargo flags may precede the subcommand. In particular `--config`
/// consumes its own argument and can change the location of the binary.
fn command(argv: &[String]) -> Option<(usize, &str)> {
    if tool(argv.first()?) != "cargo" {
        return None;
    }
    let mut args = argv.iter().enumerate().skip(1);
    while let Some((i, arg)) = args.next() {
        match arg.as_str() {
            "--config" | "--color" | "-Z" => {
                args.next()?;
            }
            "--" => return None,
            _ if arg.starts_with(['-', '+']) => {}
            name => return Some((i, name)),
        }
    }
    None
}

pub(super) fn run_at(argv: &[String]) -> Option<usize> {
    let (at, "run" | "r") = command(argv)? else { return None };
    Some(at)
}

pub(super) fn build_at(argv: &[String]) -> Option<usize> {
    let (at, "build" | "b") = command(argv)? else { return None };
    Some(at)
}

/// A custom build is only pinned if its workload explicitly starts a program
/// under ./target. Preserve a project's own explicit output location.
pub(super) fn pin_build(build: &mut Vec<String>, program: &str) {
    use std::path::Component;
    let Some(at) = build_at(build) else { return };
    let mut parts = Path::new(program).components().filter(|c| *c != Component::CurDir);
    if parts.next() != Some(Component::Normal("target".as_ref()))
        || parts.clone().count() < 2
        || !parts.all(|c| matches!(c, Component::Normal(_)))
        || build.iter().any(|a| a == "--" || a == "--target-dir" || a.starts_with("--target-dir="))
    {
        return;
    }
    build.insert(at + 1, "--target-dir=target".into());
}

pub(super) fn short_flags(flag: &str) -> bool {
    flag.len() > 1 && flag.starts_with('-') && flag[1..].bytes().all(|b| matches!(b, b'q' | b'r' | b'v'))
}

/// `cargo run ...` split into the build and the program it runs: `(build argv, program argv)`.
/// None when the command is not a plain `cargo run`, or the program cannot be named for sure.
pub(super) fn cargo_run(argv: &[String], base: &Path) -> Option<(Vec<String>, Vec<String>)> {
    let sub = run_at(argv)?;
    let split = argv[sub + 1..].iter().position(|a| a == "--").map_or(argv.len(), |at| sub + 1 + at);
    let (options, mut rest) = (&argv[sub + 1..split], argv.get(split + 1..).unwrap_or_default());
    let (mut profile, mut triple, mut kind, mut package) = ("debug".to_owned(), None, None, None);
    // Both .cargo/config.toml and CARGO_TARGET_DIR can point outside the checkout.
    // Each copy must build and run its own executable, including during verification.
    let mut build = argv[..sub].to_vec();
    build.extend(["build".into(), "--target-dir=target".into()]);
    let mut manifest = None;
    let mut target_dir = false;
    let mut configs = Vec::new();
    let mut global = argv[1..sub].iter();
    while let Some(arg) = global.next() {
        if arg == "--config" {
            configs.push(global.next()?.clone());
        } else if let Some(value) = arg.strip_prefix("--config=") {
            configs.push(value.to_owned());
        }
    }
    let mut it = options.iter();
    while let Some(a) = it.next() {
        let start = options.len() - it.len() - 1;
        // Cargo accepts trailing program arguments without a separator. Once
        // they start, even '--' and '--locked' belong to the executable.
        if a == "-" || !a.starts_with('-') {
            rest = &argv[sub + 1 + start..];
            break;
        }
        let (flag, inline) = match a.split_once('=') {
            Some((f, v)) if f.starts_with("--") => (f, Some(v.to_owned())),
            _ => (a.as_str(), None),
        };
        let mut value = || inline.clone().or_else(|| it.next().cloned());
        match flag {
            "--release" => profile = "release".into(),
            _ if short_flags(flag) => {
                if flag.contains('r') {
                    profile = "release".into();
                }
            }
            "--profile" => {
                let selected = value()?;
                profile = match selected.as_str() {
                    "dev" | "test" => "debug".into(),
                    "bench" => "release".into(),
                    _ => selected,
                };
            }
            "--target" if triple.is_none() => triple = Some(value()?),
            "--bin" if kind.is_none() => kind = Some(("bin", value()?)),
            "--example" if kind.is_none() => kind = Some(("example", value()?)),
            "--bin" | "--example" => return None,
            "--package" | "-p" if package.is_none() => package = Some(value()?),
            _ if flag.starts_with("-p") && package.is_none() => {
                package = Some(flag[2..].trim_start_matches('=').to_owned())
            }
            "--config" => configs.push(value()?),
            "--features" | "-F" | "--jobs" | "-j" | "--color" | "-Z" | "--message-format" => {
                value()?;
            }
            "--target-dir" if !target_dir => {
                if value()?.is_empty() {
                    return None;
                }
                target_dir = true;
                continue;
            }
            _ if flag == "--manifest-path" || flag.starts_with("-m") => {
                let path = if matches!(flag, "--manifest-path" | "-m") {
                    value()?
                } else {
                    flag[2..].trim_start_matches('=').to_owned()
                };
                let full = base.join(&path).canonicalize().ok()?;
                if !full.is_file() || !full.starts_with(base.canonicalize().ok()?) || Path::new(&path).is_absolute() {
                    return None;
                }
                manifest = Some(path);
            }
            "--quiet"
            | "--verbose"
            | "--locked"
            | "--frozen"
            | "--offline"
            | "--keep-going"
            | "--timings"
            | "--all-features"
            | "--no-default-features"
            | "--ignore-rust-version" => {}
            _ if ["-j", "-F", "-Z"].iter().any(|prefix| flag.starts_with(prefix)) => {}
            // `build` also accepts flags that are illegal on `run` (e.g. --bins).
            // Leave all unknown options for Cargo to parse.
            _ => return None,
        }
        build.extend_from_slice(&options[start..options.len() - it.len()]);
    }
    if package.as_ref().is_some_and(|p| p.is_empty() || p.contains(['*', '?', '[', ']'])) {
        return None;
    }
    let prefix = &argv[..sub];
    let triple = target_folder(base, prefix, triple, &configs)?;
    let folder = if matches!(kind, Some(("example", _))) { "examples/" } else { "" };
    let implicit = kind.is_none();
    let name = target_name(prefix, base, manifest.as_deref(), package.as_deref(), kind)?;
    if implicit {
        build.extend(["--bin".into(), name.clone()]);
    }
    let exe = if cfg!(windows) { ".exe" } else { "" };
    let mut run = vec![format!("target/{triple}{profile}/{folder}{name}{exe}")];
    run.extend(rest.iter().cloned());
    Some((build, run))
}
