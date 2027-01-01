//! End-to-end evidence for arbitrary languages. Optional profilers only locate code.
//! They do not participate in the correctness decision.
use super::*;
use fa_core::Profile;
use fa_core::profile::{Edge, FunctionStat, Origin, RunSample, Stack};
use fa_measure::run::{self, RunSpec};
use std::time::Duration;
mod cargo;
#[path = "../../fa-profiles/src/rust/command.rs"]
mod rust_command;
mod waits;
use cargo::cargo_run;
#[cfg(test)]
use cargo::default_bin;

fn tool(s: &str) -> String {
    Path::new(s).file_stem().unwrap_or_default().to_string_lossy().to_ascii_lowercase()
}
pub fn argv(w: &Workload) -> Vec<String> {
    match &w.run {
        Cmd::Argv(args) => args.clone(),
        Cmd::Shell(line) if !line.contains(['\\', '\'', '"', '&', '|', '>', '<', ';', '$']) => {
            line.split_whitespace().map(str::to_owned).collect()
        }
        Cmd::Shell(_) => Vec::new(),
    }
}
pub fn deep(w: &Workload) -> bool {
    let args = argv(w);
    let Some(raw) = args.first() else { return false };
    let name = tool(raw);
    name.starts_with("python")
        || matches!(
            name.as_str(),
            "py" | "pythonw"
                | "pytest"
                | "pypy"
                | "node"
                | "nodejs"
                | "tsx"
                | "ts-node"
                | "ts-node-esm"
                | "pnpm"
                | "npm"
                | "npx"
                | "yarn"
                | "uv"
                | "poetry"
        )
}
/// A program whose work is to start others: a shell, a batch file, a task runner. The probes for
/// Python and Node reach those others through the environment, so such a command may well be made of
/// functions we can time, and only a run can tell.
pub fn launcher(w: &Workload) -> bool {
    let args = argv(w);
    let Some(program) = args.first() else {
        // A line only a shell can read.
        return matches!(&w.run, Cmd::Shell(_));
    };
    let lower = program.to_ascii_lowercase();
    [".cmd", ".bat", ".sh"].iter().any(|end| lower.ends_with(end))
        || matches!(
            tool(program).as_str(),
            "cmd" | "sh" | "bash" | "dash" | "zsh" | "make" | "gmake" | "mingw32-make" | "just" | "task" | "ninja"
        )
}
pub fn compiler(program: &str) -> bool {
    matches!(
        tool(program).as_str(),
        "gcc" | "g++" | "clang" | "clang++" | "cc" | "c++" | "icx" | "icpx" | "nvcc" | "cl"
    )
}
/// `cl /O2 main.c`: the same build writing `file`, with object files kept out of the project.
fn msvc_build(argv: &[String], file: &str, state: &Path) -> Result<Vec<String>> {
    ensure!(
        !argv
            .iter()
            .any(|a| matches!(a.to_ascii_lowercase().as_str(), "/c" | "/e" | "/ep" | "/p" | "/ld" | "/ldd" | "/zs")),
        "pass a complete executable or use fast.toml checks.build"
    );
    let objects = state.join("obj");
    std::fs::create_dir_all(&objects)?;
    let output = |a: &String| {
        let lower = a.to_ascii_lowercase();
        ["/fe", "-fe", "/fo", "-fo"].iter().any(|flag| lower.starts_with(flag))
    };
    let split = argv.iter().position(|a| a.eq_ignore_ascii_case("/link")).unwrap_or(argv.len());
    let mut args: Vec<String> = argv[..split].iter().filter(|a| !output(a)).cloned().collect();
    args.extend(["/nologo".to_owned(), format!("/Fe:{file}"), format!("/Fo{}\\", objects.display())]);
    args.extend(argv[split..].iter().cloned());
    Ok(args)
}

/// `go run ...` split into the build and the program it runs: `(build argv, program argv)`.
/// None when the command is not a plain `go run` of a package or of Go files.
pub fn go_run(argv: &[String]) -> Option<(Vec<String>, Vec<String>)> {
    if tool(argv.first()?) != "go" || argv.get(1).map(String::as_str) != Some("run") {
        return None;
    }
    let mut flags = Vec::new();
    let mut at = 2;
    while let Some(a) = argv.get(at).filter(|a| a.starts_with('-')) {
        let name = a.trim_start_matches('-').split('=').next().unwrap_or_default();
        match name {
            "tags" | "ldflags" | "gcflags" | "asmflags" | "mod" | "modfile" | "p" | "pgo" | "trimpath" | "race"
            | "buildvcs" | "v" | "a" => {
                flags.push(a.clone());
                let alone = matches!(name, "trimpath" | "race" | "buildvcs" | "v" | "a");
                if !alone && !a.contains('=') {
                    flags.push(argv.get(at + 1)?.clone());
                    at += 1;
                }
            }
            // Another folder, another runner or a flag not listed: leave the command whole.
            _ => return None,
        }
        at += 1;
    }
    // One package, or the Go files that make the program.
    let first = argv.get(at)?;
    let mut end = at + 1;
    if first.ends_with(".go") {
        while argv.get(end).is_some_and(|a| a.ends_with(".go")) {
            end += 1;
        }
    }
    let file = if cfg!(windows) { "fa-program.exe" } else { "fa-program" };
    let mut build = vec![argv[0].clone(), "build".to_owned()];
    build.extend(flags);
    build.extend(["-o".to_owned(), file.to_owned()]);
    build.extend(argv[at..end].iter().cloned());
    let mut run = vec![format!("./{file}")];
    run.extend(argv[end..].iter().cloned());
    Some((build, run))
}

/// `blood run ...` split into the build and the program it runs: `(build argv, program argv)`.
/// None for a single file, which Blood runs in a folder of its own and keeps built by itself, and
/// for a flag not listed.
pub fn blood_run(argv: &[String]) -> Option<(Vec<String>, Vec<String>)> {
    if tool(argv.first()?) != "blood" || argv.get(1).map(String::as_str) != Some("run") {
        return None;
    }
    let split = argv.iter().position(|a| a == "--").unwrap_or(argv.len());
    let (mut flags, mut entry, mut dev) = (Vec::new(), None, false);
    let mut it = argv[2..split].iter();
    while let Some(a) = it.next() {
        match a.split('=').next().unwrap_or_default() {
            "--dev" => dev = true,
            "--release" => dev = false,
            "--symbols" | "--frozen" => flags.push(a.clone()),
            "--db" | "--store-branch" => {
                flags.push(a.clone());
                if !a.contains('=') {
                    flags.push(it.next()?.clone());
                }
            }
            name if name.starts_with('-') || name.ends_with(".blood") || entry.is_some() => return None,
            _ => entry = Some(a.clone()),
        }
    }
    let file = if cfg!(windows) { "fa-program.exe" } else { "fa-program" };
    let mut build = vec![argv[0].clone(), "build".to_owned()];
    build.extend(entry);
    build.push(if dev { "--dev" } else { "--release" }.to_owned());
    build.extend(flags);
    build.extend(["-o".to_owned(), file.to_owned()]);
    let mut run = vec![format!("./{file}")];
    run.extend(argv.get(split + 1..).unwrap_or_default().iter().cloned());
    Some((build, run))
}

/// The parts of a `blood build` command: where its entry stands, if it names one.
fn blood_entry(argv: &[String]) -> Option<Option<usize>> {
    if tool(argv.first()?) != "blood" || argv.get(1).map(String::as_str) != Some("build") {
        return None;
    }
    let mut at = 2;
    while let Some(a) = argv.get(at) {
        if !a.starts_with('-') {
            return Some(Some(at));
        }
        let takes = ["-o", "--emit", "--opt", "--lto", "--pgo", "--emit-header", "--rt-prefix", "--state-type"];
        let more = ["--target", "--db", "--store-branch", "--color"];
        at += if takes.contains(&a.as_str()) || more.contains(&a.as_str()) { 2 } else { 1 };
    }
    Some(None)
}

/// The entry a `blood build` command names.
#[cfg(not(windows))]
pub fn blood_named_entry(argv: &[String]) -> Option<String> {
    blood_entry(argv).flatten().map(|at| argv[at].clone())
}

/// `swift run ...` split into the build and the program it runs: `(build argv, program argv)`.
/// None when the product is not named, an option is not known, or SwiftPM does not say where it
/// puts the program inside the package.
pub fn swift_run(argv: &[String], base: &Path) -> Option<(Vec<String>, Vec<String>)> {
    let (flags, product, rest) = swift_run_parts(argv)?;
    let mut ask = std::process::Command::new(&argv[0]);
    ask.arg("build").args(&flags).arg("--show-bin-path").current_dir(base);
    let out = ask.output().ok().filter(|o| o.status.success())?;
    let shown = String::from_utf8_lossy(&out.stdout).lines().last()?.trim().to_owned();
    // The folder may not exist before the first build: compare the paths as text.
    let plain = |path: &Path| path.to_string_lossy().replace('\\', "/").trim_start_matches("//?/").to_owned();
    let root = plain(&std::fs::canonicalize(base).ok()?);
    let folder = plain(Path::new(&shown));
    let same = |a: &str, b: &str| if cfg!(windows) { a.eq_ignore_ascii_case(b) } else { a == b };
    let head = folder.get(..root.len()).filter(|head| same(head, &root))?;
    let inside = folder.get(head.len()..)?.strip_prefix('/')?.to_owned();
    let file = if cfg!(windows) { format!("{product}.exe") } else { product.clone() };
    let mut build = vec![argv[0].clone(), "build".to_owned()];
    build.extend(flags);
    build.extend(["--product".to_owned(), product]);
    let mut run = vec![format!("{inside}/{file}")];
    run.extend(rest);
    Some((build, run))
}

/// The build options, the product and the program's own arguments of a `swift run`.
fn swift_run_parts(argv: &[String]) -> Option<(Vec<String>, String, Vec<String>)> {
    if tool(argv.first()?) != "swift" || argv.get(1).map(String::as_str) != Some("run") {
        return None;
    }
    let mut flags = Vec::new();
    let mut at = 2;
    while let Some(a) = argv.get(at).filter(|a| a.starts_with('-')) {
        let name = a.trim_start_matches('-').split('=').next().unwrap_or_default();
        match name {
            "c" | "configuration" | "Xswiftc" | "Xcc" | "Xcxx" | "Xlinker" | "arch" | "triple" | "sdk" | "j"
            | "jobs" | "build-system" => {
                flags.push(a.clone());
                if !a.contains('=') {
                    flags.push(argv.get(at + 1)?.clone());
                    at += 1;
                }
            }
            "static-swift-stdlib" | "v" | "verbose" | "q" | "quiet" | "disable-sandbox" => flags.push(a.clone()),
            // Another folder, a skipped build or a flag not listed: leave the command whole.
            _ => return None,
        }
        at += 1;
    }
    let product = argv.get(at)?.clone();
    Some((flags, product, argv[at + 1..].to_vec()))
}

/// `gradle run ...` split into the build and the program it runs: `(build argv, program argv)`.
/// Gradle takes seconds to start, more than many programs run. None when the build has more
/// than one project, does not apply the application plugin, or the command carries an option
/// that is not known.
pub fn gradle_run(argv: &[String], base: &Path) -> Option<(Vec<String>, Vec<String>)> {
    let (flags, rest) = gradle_run_parts(argv)?;
    let read = |names: [&str; 2]| names.iter().find_map(|name| std::fs::read_to_string(base.join(name)).ok());
    let settings = read(["settings.gradle.kts", "settings.gradle"])?;
    let build_file = read(["build.gradle.kts", "build.gradle"])?;
    let code = |text: &str| text.lines().filter(|l| !l.trim_start().starts_with("//")).collect::<Vec<_>>().join("\n");
    let (settings, build_file) = (code(&settings), code(&build_file));
    if settings.contains("include") || !build_file.contains("application") {
        return None;
    }
    // `rootProject.name = "shop"`: the start script takes the name of the project.
    let named = settings.split_once("rootProject.name")?.1.trim_start().strip_prefix('=')?.trim_start();
    let quote = named.chars().next().filter(|c| *c == '"' || *c == '\'')?;
    let name = named[1..].split_once(quote)?.0;
    let simple = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.';
    if name.is_empty() || !name.chars().all(simple) || build_file.contains("applicationName") {
        return None;
    }
    let script = if cfg!(windows) { format!("{name}.bat") } else { name.to_owned() };
    let mut build = vec![argv[0].clone(), "installDist".to_owned()];
    build.extend(flags);
    let mut run = vec![format!("build/install/{name}/bin/{script}")];
    run.extend(rest);
    Some((build, run))
}

/// The build options and the program's own arguments of a `gradle run`.
fn gradle_run_parts(argv: &[String]) -> Option<(Vec<String>, Vec<String>)> {
    if !matches!(tool(argv.first()?).as_str(), "gradle" | "gradlew") {
        return None;
    }
    let (mut flags, mut rest, mut runs) = (Vec::new(), Vec::new(), false);
    for a in &argv[1..] {
        match a.as_str() {
            "run" if !runs => runs = true,
            "-q" | "--quiet" | "--offline" | "--console=plain" | "--no-daemon" | "--daemon" => flags.push(a.clone()),
            _ => {
                // `--args=a b`: words without quotes, as Gradle splits them.
                let words = a.strip_prefix("--args=").filter(|w| !w.contains(['"', '\'', '\\']))?;
                rest.extend(words.split_whitespace().map(str::to_owned));
            }
        }
    }
    runs.then_some((flags, rest))
}

/// `dotnet run ...` split into the build and the program it runs: `(build argv, program argv)`.
/// None when the command is not a plain `dotnet run`, when a launch profile shapes the run, or
/// when the built program cannot be named for sure.
pub fn dotnet_run(argv: &[String], base: &Path) -> Option<(Vec<String>, Vec<String>)> {
    if tool(argv.first()?) != "dotnet" || argv.get(1).map(String::as_str) != Some("run") {
        return None;
    }
    let split = argv.iter().position(|a| a == "--").unwrap_or(argv.len());
    let (options, rest) = (&argv[2..split], argv.get(split + 1..).unwrap_or_default());
    let (mut project, mut shared, mut properties) = (None, Vec::new(), Vec::new());
    let mut it = options.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--project" => project = Some(it.next()?.clone()),
            "-c" | "--configuration" => properties.push(format!("-p:Configuration={}", it.next()?)),
            "-f" | "--framework" => properties.push(format!("-p:TargetFramework={}", it.next()?)),
            "-r" | "--runtime" => properties.push(format!("-p:RuntimeIdentifier={}", it.next()?)),
            "--no-restore" | "--no-launch-profile" | "--nologo" => {}
            _ if a.starts_with("-p:") || a.starts_with("--property:") || a.starts_with("/p:") => shared.push(a.clone()),
            // Anything else may change what runs: leave the command whole.
            _ => return None,
        }
    }
    let folder = match &project {
        Some(p) if Path::new(p).extension().is_some() => base.join(p).parent()?.to_path_buf(),
        Some(p) => base.join(p),
        None => base.to_path_buf(),
    };
    // A launch profile adds arguments and environment that only `dotnet run` applies.
    if folder.join("Properties").join("launchSettings.json").exists()
        && !options.iter().any(|a| a == "--no-launch-profile")
    {
        return None;
    }
    let mut ask = std::process::Command::new(&argv[0]);
    ask.current_dir(base).arg("msbuild");
    if let Some(p) = &project {
        ask.arg(p);
    }
    let out = ask
        .args(&properties)
        .args(&shared)
        .args(["-getProperty:TargetPath", "-nologo"])
        .output()
        .ok()
        .filter(|o| o.status.success())?;
    let target = PathBuf::from(String::from_utf8_lossy(&out.stdout).trim());
    let root = base.canonicalize().ok()?;
    let inside =
        target.parent()?.canonicalize().ok().filter(|dir| dir.starts_with(&root)).is_some() || target.starts_with(base);
    if !inside || !target.extension().is_some_and(|e| e.eq_ignore_ascii_case("dll")) {
        return None;
    }
    let relative = target.strip_prefix(base).ok()?.to_string_lossy().replace('\\', "/");
    let mut build = vec![argv[0].clone(), "build".to_owned()];
    build.extend(project.iter().cloned());
    build.extend(properties.iter().cloned());
    build.extend(shared.iter().cloned());
    build.extend(["--nologo".to_owned(), "-v".to_owned(), "q".to_owned()]);
    let mut run = vec![argv[0].clone(), relative];
    run.extend(rest.iter().cloned());
    Some((build, run))
}

/// The build of a Rust program with the source lines in its symbol file. They change nothing in the
/// code, and the program can then be sampled as it is.
pub fn with_lines(build: &[String]) -> Option<Vec<String>> {
    let mut build = build.to_vec();
    if tool(build.first()?) == "rustc" {
        let chosen = build.iter().any(|a| a == "-g" || a.contains("debuginfo") || a.contains("strip"));
        return (!chosen).then(|| {
            build.push("-Cdebuginfo=line-tables-only".into());
            build
        });
    }
    let at = cargo::build_at(&build)?;
    let named = |a: &String| a.strip_prefix("--profile=").map(str::to_owned);
    let profile = build
        .iter()
        .find_map(named)
        .or_else(|| build.iter().position(|a| a == "--profile").and_then(|i| build.get(i + 1).cloned()))
        .or_else(|| {
            build[at + 1..]
                .iter()
                .any(|a| a == "--release" || (cargo::short_flags(a) && a.contains('r')))
                .then(|| "release".to_owned())
        })?;
    // The profile of a plain build has everything already.
    if matches!(profile.as_str(), "dev" | "test") {
        return None;
    }
    let set = |key: &str, value: &str| ["--config".to_owned(), format!("profile.{profile}.{key}=\"{value}\"")];
    build.splice(at + 1..at + 1, [set("debug", "line-tables-only"), set("strip", "none")].concat());
    Some(build)
}

/// A trial or historical revision can have different Cargo configuration
/// from the baseline. Resolve paths in the tree that will run Cargo.
pub(super) fn check_trial_cargo(tree: &Path, build: Option<&Cmd>, w: &Workload) -> Result<()> {
    if let Some(Cmd::Argv(args)) = build {
        cargo::check_lock(tree, args)?;
    }
    // Include the two output overrides added by configure for unsplit runs.
    if w.cwd.is_none()
        && w.drive.is_none()
        && w.env
            .iter()
            .all(|(k, v)| matches!(k.as_str(), "CARGO_TARGET_DIR" | "CARGO_BUILD_BUILD_DIR") && v == "target")
        && let Cmd::Argv(args) = &w.run
        && cargo::run_at(args).is_some()
    {
        cargo::check_lock(tree, args)?;
    }
    Ok(())
}

/// For a direct compiler invocation the workload is the resulting executable.
pub fn configure(cfg: &mut Config, r: &Request) -> Result<()> {
    // A named argv workload has the same build boundary as the identical command
    // after `--`. Never move a build out of a custom cwd or environment.
    if let Some(w) = cfg.workloads.iter_mut().find(|w| r.workload.as_ref().is_none_or(|name| w.name == *name))
        && w.cwd.is_none()
        && w.env.is_empty()
        && w.drive.is_none()
        && let Cmd::Argv(args) = &mut w.run
    {
        if let Some(Cmd::Argv(build)) = &mut cfg.checks.build
            && let Some(program) = args.first()
        {
            if *build == r.js_build {
                cargo::check_inferred(&r.base, build)?;
            }
            cargo::pin_build(build, program);
            cargo::check_lock(&r.base, build)?;
        } else if cfg.checks.build.is_none()
            && let Some((build, run)) = cargo_run(args, &r.base)
        {
            cargo::check_lock(&r.base, &build)?;
            cfg.checks.build = Some(Cmd::Argv(build));
            w.run = Cmd::Argv(run);
            return Ok(());
        }
        if cargo::run_at(args).is_some() {
            // Even with a separate build, an unsplit Cargo command has its
            // own lock and can override both target and intermediate paths.
            cargo::check_lock(&r.base, args)?;
            cargo::pin_run(&r.base, args)?;
            w.env.insert("CARGO_TARGET_DIR".into(), "target".into());
            w.env.insert("CARGO_BUILD_BUILD_DIR".into(), "target".into());
        }
    }
    let Some(program) = r.argv.first() else { return Ok(()) };
    if cfg.checks.build.is_none()
        && let Some((build, run)) = go_run(&r.argv)
    {
        cfg.checks.build = Some(Cmd::Argv(build));
        cfg.workloads[0].run = Cmd::Argv(run);
        return Ok(());
    }
    if cfg.checks.build.is_none()
        && let Some((build, run)) = blood_run(&r.argv)
    {
        cfg.checks.build = Some(Cmd::Argv(build));
        cfg.workloads[0].run = Cmd::Argv(run);
        return Ok(());
    }
    if cfg.checks.build.is_none()
        && let Some((build, run)) = swift_run(&r.argv, &r.base)
    {
        cfg.checks.build = Some(Cmd::Argv(build));
        cfg.workloads[0].run = Cmd::Argv(run);
        return Ok(());
    }
    if cfg.checks.build.is_none()
        && let Some((build, run)) = gradle_run(&r.argv, &r.base)
    {
        cfg.checks.build = Some(Cmd::Argv(build));
        cfg.workloads[0].run = Cmd::Argv(run);
        return Ok(());
    }
    // `dotnet run`: the same, so the timer holds the program and not the build check around it.
    if cfg.checks.build.is_none()
        && let Some((build, run)) = dotnet_run(&r.argv, &r.base)
    {
        cfg.checks.build = Some(Cmd::Argv(build));
        cfg.workloads[0].run = Cmd::Argv(run);
        return Ok(());
    }
    if !compiler(program) && !matches!(tool(program).as_str(), "rustc" | "swiftc" | "gfortran" | "flang") {
        return Ok(());
    }
    ensure!(
        cfg.checks.build.is_none(),
        "when checks.build is set, pass the built program as the workload and the compiler as --profile-command"
    );
    ensure!(
        !r.argv.iter().any(|a| matches!(a.as_str(), "-c" | "-S" | "-E" | "-shared")),
        "pass a complete executable or use fast.toml checks.build"
    );
    let file = if cfg!(windows) { "fa-program.exe" } else { "fa-program" };
    if tool(program) == "cl" {
        cfg.checks.build = Some(Cmd::Argv(msvc_build(&r.argv, file, &r.state)?));
        cfg.workloads[0].run = Cmd::Argv(vec![format!("./{file}")]);
        return Ok(());
    }
    let mut args = Vec::new();
    let mut it = r.argv.iter();
    while let Some(a) = it.next() {
        if a == "-o" {
            it.next();
            continue;
        }
        if a.starts_with("-o") && a.len() > 2 {
            continue;
        }
        args.push(a.clone());
    }
    args.extend(["-o".to_owned(), file.to_owned()]);
    cfg.checks.build = Some(Cmd::Argv(args));
    cfg.workloads[0].run = Cmd::Argv(vec![format!("./{file}")]);
    Ok(())
}
// The optional profiler owns the tool builds as well as the profiled run.
// A cold Go SDK can compile go/types, the profile hooks and go tool pprof
// on first use. This allowance never changes the plain workload timeout.
fn profiler_limit(w: &Workload, args: &[String], rust: bool) -> Duration {
    if let Some(timeout) = w.timeout {
        return timeout.duration();
    }
    let go = matches!(args, [program, action, _, ..] if tool(program) == "go" && action == "run");
    Duration::from_secs(if rust {
        900
    } else if go {
        300
    } else {
        180
    })
}

fn profiler_report(payload: Value, program: &str, measured: f64) -> Value {
    let mut report = crate::collect::with_calls(payload);
    // Sampled profiles already have the denominator of their stacks. Timers
    // have no stacks or sampling period, but do report the profiled wall time.
    if report["profileSeconds"].is_null()
        && let Some(wall) = report["wall"].as_f64().filter(|&s| s > 0.0)
    {
        report["profileSeconds"] = json!(wall);
        // Flag a large gap, ignoring short runs where startup can dominate.
        if compiler(program) && measured > 0.0 && wall >= 2.0 * measured && wall - measured >= 0.1 {
            let note = json!(format!(
                "The instrumented program took {wall:.3}s and the plain run took {measured:.3}s. Per-call timers can distort the cost of short functions."
            ));
            if let Some(notes) = report["notes"].as_array_mut() {
                notes.push(note);
            } else {
                report["notes"] = json!([note]);
            }
        }
    }
    report
}

/// A cargo run profile builds itself. Only a workload executable needs
/// the original build command and the lock selected by that build.
fn rust_profile_build(base: &Path, args: &[String], workload_build: Option<&Cmd>) -> Result<(String, PathBuf)> {
    if cargo::run_at(args).is_some() {
        return Ok((String::new(), cargo::check_lock(base, args)?.unwrap_or_default()));
    }
    if let Some(Cmd::Argv(build)) = workload_build {
        return Ok((serde_json::to_string(build)?, cargo::check_lock(base, build)?.unwrap_or_default()));
    }
    Ok(Default::default())
}

/// `measured` is what the plain run took, in seconds.
fn collector(p: &Project, w: &Workload, r: &Request, args: &[String], measured: f64) -> Result<Value> {
    let program = args.first().context("use argv to enable an optional language profiler")?;
    let name = tool(program);
    if (!r.profile_command.is_empty() || w.profile.is_some()) && program == "@json" {
        let adapter = args.get(1).context("pass the profiler executable after @json")?;
        Events.step("Collecting a custom function profile");
        let out = fa_sys::proc::Command::new(adapter, &r.base)
            .args(args.iter().skip(2))
            .envs(p.tree_env(&r.base))
            .stdin_text(serde_json::to_string(&json!({"version":1,"workload":w}))?)
            .timeout(w.timeout.map(|t| t.duration()).unwrap_or(Duration::from_secs(180)))
            .keep_tail(4 * 1024 * 1024)
            .run()?;
        ensure!(
            out.success() && !out.stdout_truncated,
            "custom profiler failed or output exceeded 4 MiB. {}",
            out.failure_summary(4)
        );
        let payload: Value =
            serde_json::from_str(out.stdout.trim()).context("custom profiler must return a JSON object")?;
        ensure!(payload["functions"].is_array(), "custom profiler did not return functions");
        return Ok(payload);
    }
    if crate::collect::covers(&name, &r.base) {
        ensure!(
            w.cwd.is_none() && w.env.is_empty() && w.drive.is_none(),
            "custom cwd, environment or driver uses whole-workload validation"
        );
        Events.step(&format!("Profiling with the {name} adapter"));
        let envs = p.tree_env(&r.base);
        let limit = w.timeout.map(|t| t.duration()).unwrap_or(Duration::from_secs(180));
        return crate::collect::profile(&name, args, &r.base, envs, limit);
    }
    let blood = match &p.config.checks.build {
        _ if name == "blood" => blood_run(args).map(|(build, run)| (build, run[1..].to_vec())),
        Some(Cmd::Argv(build)) if blood_entry(build).is_some() => Some((build.clone(), args[1..].to_vec())),
        _ => None,
    };
    if let Some((build, args)) = blood {
        ensure!(
            w.cwd.is_none() && w.env.is_empty() && w.drive.is_none(),
            "custom cwd, environment or driver uses whole-workload validation"
        );
        Events.step("Profiling with the blood adapter");
        let limit = w.timeout.map(|t| t.duration()).unwrap_or(Duration::from_secs(300));
        return crate::collect::blood::profile(&build, &args, &r.base, p.tree_env(&r.base), limit);
    }
    let supported = compiler(program)
        || matches!(
            name.as_str(),
            "go" | "java"
                | "mvn"
                | "mvnw"
                | "gradle"
                | "gradlew"
                | "ruby"
                | "php"
                | "swift"
                | "xcodebuild"
                | "dotnet"
                | "rscript"
                | "pwsh"
                | "powershell"
                | "bun"
                | "deno"
        );
    // A Rust program: `cargo run`, `rustc`, the program cargo built under target/, or the program
    // the project's own `rustc` build command writes.
    let workload_build = p.config.checks.build.as_ref().filter(|_| argv(w) == args);
    let build_args = match workload_build {
        Some(Cmd::Argv(build)) => Some(build.as_slice()),
        _ => None,
    };
    let rust = matches!(name.as_str(), "cargo" | "rustc") || rust_command::built_program(args, build_args);
    // Sampling the program as it is takes one more run. The timers for Rust need several builds, so
    // they only follow when the samples say nothing.
    #[cfg(windows)]
    use crate::collect::native::program as with_symbols;
    #[cfg(unix)]
    use crate::collect::watched::program as with_symbols;
    if !supported
        && (cfg!(windows) || !rust)
        && w.drive.is_none()
        && let started = argv(w)
        && (r.profile_command.is_empty() && w.profile.is_none() || started == args)
        && let (folder, _) = run::workload_cwd(&r.base, w)?
        && let Some(built) = started.first().and_then(|program| with_symbols(program, &folder))
    {
        Events.step("Sampling the program with its own symbols");
        // The same start as the measured run: declared outputs gone and the reset commands run.
        let clean = || run::tidy(p, &r.base, w, Hygiene::copy(), &Events).map(|_| ());
        let limit = w.timeout.map(|t| t.duration()).unwrap_or(Duration::from_secs(300));
        let mut envs = p.tree_env(&r.base);
        envs.extend(w.env.clone());
        let start = fa_sys::proc::Command::new(&built, &folder)
            .args(&started[1..])
            .envs(envs)
            .timeout(limit)
            .keep_tail(64 * 1024);
        #[cfg(windows)]
        let found = crate::collect::native::profile(&start, &built, &r.base, measured, clean);
        #[cfg(unix)]
        let found = crate::collect::watched::profile(start, &built, "cc", &r.base, measured, clean);
        let named = |found: &Value| found["functions"].as_array().is_some_and(|rows| !rows.is_empty());
        if cfg!(windows) && !rust || found.as_ref().is_ok_and(named) {
            let mut found = found?;
            if p.config.checks.build.is_none() {
                found["prebuilt"] = json!(true);
                if let Some(notes) = found["notes"].as_array_mut() {
                    notes.push(json!("This program was built before the scan, so an edit would not reach it. Add its build command as `build` under [checks] in fast.toml before you verify a change."));
                }
            }
            return Ok(found);
        }
    }
    // A compile command: the same program is built with its symbols. The timers follow when that says nothing.
    if compiler(program) && w.cwd.is_none() && w.env.is_empty() && w.drive.is_none() {
        let dir = tempfile::tempdir().context("a folder for the build")?;
        let envs = p.tree_env(&r.base);
        if let Some((built, rest)) = fa_profiles::build_with_symbols(&r.base, dir.path(), args, &envs)? {
            Events.step("Sampling the program with its own symbols");
            let clean = || run::tidy(p, &r.base, w, Hygiene::copy(), &Events).map(|_| ());
            let limit = w.timeout.map(|t| t.duration()).unwrap_or(Duration::from_secs(300));
            let start = fa_sys::proc::Command::new(&built, &r.base).args(&rest).envs(envs).timeout(limit);
            let start = start.keep_tail(64 * 1024);
            #[cfg(windows)]
            let found = crate::collect::native::profile(&start, &built, &r.base, measured, clean);
            #[cfg(unix)]
            let found = crate::collect::watched::profile(start, &built, program, &r.base, measured, clean);
            if let Ok(found) = found
                && found["functions"].as_array().is_some_and(|rows| !rows.is_empty())
            {
                return Ok(found);
            }
        }
    }
    // Native samples above describe the actual executable. Without a known
    // build, timers would rebuild a prebuilt program with guessed flags.
    if rust && !supported && !matches!(name.as_str(), "cargo" | "rustc") && argv(w) == args {
        ensure!(
            matches!(&p.config.checks.build, Some(Cmd::Argv(_))),
            "No Cargo build is known for this executable. Set checks.build before profiling its functions."
        );
    }
    ensure!(supported || rust, "no function profiler for {name}");
    ensure!(
        w.cwd.is_none() && w.env.is_empty() && w.drive.is_none(),
        "custom cwd, environment or driver uses whole-workload validation"
    );
    Events.step(&format!("Profiling with the {name} adapter"));
    // The Rust profiler rebuilds the program with timers: it needs the project's own build command
    // when the workload is the built program, and time for a first build of the dependencies.
    let (build, cargo_lock) =
        if rust { rust_profile_build(&r.base, args, workload_build)? } else { Default::default() };
    let out = fa_sys::proc::Command::new(std::env::current_exe()?, &r.base)
        .args([crate::ENGINE, "--profiler"])
        .envs(p.tree_env(&r.base))
        .env("FAST_ANYTHING_BUILD", build)
        .env("FAST_ANYTHING_CARGO_LOCK", cargo_lock.as_os_str())
        .stdin_text(serde_json::to_string(args)?)
        .timeout(profiler_limit(w, args, rust))
        .keep_tail(4 * 1024 * 1024)
        .run()?;
    ensure!(out.success(), "{}", out.failure_summary(4));
    let payload: Value = serde_json::from_str(out.stdout.trim()).context("incomplete profiler response")?;
    Ok(profiler_report(payload, program, measured))
}

pub fn scan(p: &Project, w: &Workload, r: &Request) -> Result<Value> {
    let root = r.state.join("baseline");
    Events.step("Measuring the complete workload");
    let sample = run::settled(p, &RunSpec::new(&r.base, w, Hygiene::copy(), &root), run::TOLD, &Events)?;
    if !sample.ok {
        let mut said = sample.output_end(6);
        if said.is_empty() {
            // Some programs only answer with their exit code: a search that found nothing, a check that says no.
            said = match sample.sample.exit_code {
                _ if sample.sample.timed_out => "it ran out of time and printed nothing".to_owned(),
                Some(code) => format!("it ended with exit code {code} and printed nothing"),
                None => "it was stopped before it finished and printed nothing".to_owned(),
            };
        }
        anyhow::bail!("baseline failed. {said}");
    }
    let mut args = if !r.profile_command.is_empty() {
        r.profile_command.clone()
    } else if let Some(argv) = &w.profile {
        argv.clone()
    } else if r
        .argv
        .first()
        .is_some_and(|x| compiler(x) || matches!(tool(x).as_str(), "rustc" | "swiftc" | "gfortran" | "flang"))
    {
        r.argv.clone()
    } else if r
        .argv
        .first()
        .is_some_and(|x| matches!(tool(x).as_str(), "dotnet" | "go" | "swift" | "gradle" | "gradlew" | "blood"))
        && r.argv.iter().skip(1).any(|a| a == "run")
    {
        // The timed workload is the built program; the profiler still starts from the project.
        r.argv.clone()
    } else {
        argv(w)
    };
    let mut notes = Vec::new();
    if cargo::run_at(&argv(w)).is_some() {
        notes.push("Timing includes Cargo and any compilation it performs. To time only the program, set checks.build in fast.toml and run the resulting executable.".into());
    }
    let data = if r.whole {
        Value::Null
    } else {
        match collector(p, w, r, &args, sample.sample.wall_s) {
            Ok(value) => value,
            Err(e) if args.first().is_some_and(|x| x == "@json") => return Err(e),
            Err(e) => {
                notes.push(format!(
                    "Using whole-workload evidence. {}",
                    e.to_string().lines().next().unwrap_or("no profiler")
                ));
                Value::Null
            }
        }
    };
    // A configured profiler can run a different executable. Without a
    // function profile, suggestions must refer to the workload we timed.
    if data.is_null() && (!r.profile_command.is_empty() || w.profile.is_some()) {
        args = argv(w);
    }
    notes.extend(data["notes"].as_array().into_iter().flatten().filter_map(|n| n.as_str().map(str::to_owned)));
    let mut functions = data["functions"].clone();
    let mut waits: Vec<fa_profiles::Wait> = serde_json::from_value(data["waits"].clone()).unwrap_or_default();
    let profiled = data["profileSeconds"].as_f64().filter(|&s| s > 0.0).unwrap_or(sample.sample.wall_s);
    if let Some(rows) = functions.as_array_mut().filter(|_| !r.quick) {
        let options = index_options(p);
        let home = r.state.parent().unwrap_or(&r.base);
        waits::jumped(&r.base, rows, &mut waits, profiled, || {
            fa_graph::build_cached(&r.base, &options, home, &Events, fa_graph::Scope::Full)
                .ok()
                .map(|(built, _)| built.graph)
        });
    }
    let (index, links, graph) =
        if r.quick { (Value::Null, Value::Null, None) } else { describe(p, r, &data, &mut functions) };
    if let Some(rows) = functions.as_array_mut() {
        waits::without_joins(rows, &waits, profiled);
    }
    let issues = match (&graph, functions.as_array()) {
        (Some(graph), Some(rows)) => {
            waits::find(&r.base, graph, rows, &waits, (sample.sample.wall_s, sample.sample.cpu_s), profiled)
        }
        _ => Vec::new(),
    };
    notes.push("Whole-workload verification compares checks, exit, output, declared files, state and timing. No per-call replay or write trace.".into());
    let usage = json!({"peakBytes":sample.sample.peak_rss_bytes,"cpuSeconds":sample.sample.cpu_s});
    let mut out = json!({"level":"workload","usage":usage,"profileArgv":args,"seconds":sample.sample.wall_s,"workload":w.name,
      "command":w.run.display(),"files":0,"symbols":0,"languages":[],"probes":0,"notes":notes,
      "issues":issues,"hot":[],"flame":flame(&data),"account":crate::account::of(&stacked(&data), &Default::default()),"ports":p.config.play_enabled(fa_core::PlayKind::NativePort),
      "checks":crate::context::checks(&p.config),"built":p.config.checks.build.is_some(),
      "tests":p.config.checks.test.is_some(),"runs":p.config.proof.runs,"gain":p.config.proof.min_gain.0});
    if let Some(Cmd::Argv(build)) = &p.config.checks.build
        && let Some(selected) = cargo::selection(build)
    {
        out["cargoTarget"] = selected;
    }
    // Without a profiler there are none, and a list that is null cannot be read.
    if functions.is_array() {
        out["functions"] = functions;
    }
    if !index.is_null() {
        out["index"] = index;
    }
    if !links.is_null() {
        out["links"] = links;
    }
    if data["libraries"].is_array() {
        out["libraries"] = data["libraries"].clone();
    }
    if data["prebuilt"] == true {
        out["prebuilt"] = json!(true);
    }
    // `scale` reads from these how far off the time of a function can be.
    for key in ["profileSeconds", "interval"] {
        if data[key].as_f64().is_some_and(|seconds| seconds > 0.0) {
            out[key] = data[key].clone();
        }
    }
    Ok(out)
}

/// The symbol a profiler row names. Profilers differ in how much of the path they keep
/// (`Duplicates`, `Shop.Duplicates`, `Demo.Shop.Duplicates`): when the whole name is not there,
/// the last part decides, and the line picks between two of the same name.
fn named<'a>(
    symbols: &'a [fa_core::graph::Symbol],
    name: &str,
    line: Option<u64>,
) -> Option<&'a fa_core::graph::Symbol> {
    // Some code maps keep only the first overload. Even a single exact
    // match cannot explain a line outside its definition. A missing line
    // or a zero leaves only the name, which must then be unique.
    let exact = symbols.iter().any(|s| s.name == name);
    let wanted = name.rsplit(['.', ':']).next().unwrap_or(name);
    let line = line.filter(|&n| n > 0);
    let mut matches = symbols.iter().filter(|s| {
        line.is_none_or(|n| u64::from(s.line) <= n && n <= u64::from(s.end_line))
            && if exact { s.name == name } else { s.name.rsplit(['.', ':']).next() == Some(wanted) }
    });
    let first = matches.next()?;
    matches.next().is_none().then_some(first)
}

/// The stacks and calls of a collector that tells them, as a profile of the shared kind. The functions of
/// the project come first, as their rows do.
fn stacked(data: &Value) -> Profile {
    let list = |key: &str| data[key].as_array().map(Vec::as_slice).unwrap_or_default();
    let index = |value: &Value| value.as_u64().and_then(|at| u32::try_from(at).ok());
    let mut functions: Vec<FunctionStat> = list("functions")
        .iter()
        .map(|row| {
            let text = |key: &str| row[key].as_str().unwrap_or_default();
            let line = index(&row["line"]).unwrap_or(0);
            FunctionStat {
                symbol: fa_core::SymbolRef::new(text("file"), text("name"), line),
                self_s: row["self"].as_f64().unwrap_or(0.0),
                total_s: row["total"].as_f64().unwrap_or(0.0),
                ..FunctionStat::default()
            }
        })
        .collect();
    functions.extend(list("outside").iter().filter_map(Value::as_str).map(|name| FunctionStat {
        symbol: fa_core::SymbolRef::new("", name, 0),
        origin: Origin::Runtime,
        ..FunctionStat::default()
    }));
    Profile {
        sample: RunSample { wall_s: data["profileSeconds"].as_f64().unwrap_or(0.0), ..RunSample::default() },
        functions,
        edges: list("edges")
            .iter()
            .filter_map(|row| {
                Some(Edge {
                    caller: index(&row[0])?,
                    callee: index(&row[1])?,
                    total_s: row[2].as_f64()?,
                    ..Edge::default()
                })
            })
            .collect(),
        stacks: list("stacks")
            .iter()
            .filter_map(|row| {
                let frames = row[0].as_array()?.iter().filter_map(index).collect();
                Some(Stack { frames, self_s: row[1].as_f64()? })
            })
            .collect(),
        ..Profile::default()
    }
}

/// The heaviest stacks by name, for the flame graph.
fn flame(data: &Value) -> Vec<Value> {
    let profile = stacked(data);
    let name = |at: &u32| profile.functions.get(*at as usize).map(|f| f.symbol.name.as_str());
    let row = |stack: &Stack| json!([stack.frames.iter().filter_map(name).collect::<Vec<_>>(), stack.self_s]);
    profile.stacks.iter().take(400).map(row).collect()
}

fn index_options(p: &Project) -> fa_graph::IndexOptions {
    fa_graph::IndexOptions { include: p.config.project.include.clone(), exclude: p.exclude(), languages: Vec::new() }
}

/// Reads the measured source files into the code map and adds to each timed function what the
/// map knows about it: where it ends, its loops and the slow patterns in its body. Returns the
/// numbers of the map, or null when no measured file is in a language the map reads, and what is known
/// around the heaviest functions: who calls them and what they call.
fn describe(p: &Project, r: &Request, data: &Value, functions: &mut Value) -> (Value, Value, Option<Graph>) {
    let none = (Value::Null, Value::Null, None);
    let Some(rows) = functions.as_array_mut() else { return none };
    let files: Vec<String> = rows
        .iter()
        .filter_map(|row| row["file"].as_str())
        .filter(|file| relative_path(file) && fa_core::Language::from_path(file).is_some())
        .map(str::to_owned)
        .collect();
    if files.is_empty() {
        return none;
    }
    let paths: std::collections::HashSet<&str> = files.iter().map(String::as_str).collect();
    let options = index_options(p);
    let home = r.state.parent().unwrap_or(&r.base);
    let Ok((built, cache)) =
        fa_graph::build_cached(&r.base, &options, home, &Events, fa_graph::Scope::Observed(&paths))
    else {
        return none;
    };
    let mut spans = Vec::new();
    for row in rows {
        let (Some(file), Some(name)) = (row["file"].as_str(), row["name"].as_str()) else { continue };
        let Some(symbol) = built.graph.file(file).and_then(|f| named(&f.symbols, name, row["line"].as_u64())) else {
            continue;
        };
        let smells: Vec<Value> =
            symbol.smells.iter().take(8).map(|s| json!({"kind": s.kind, "line": s.line, "detail": s.detail})).collect();
        if row["spans"] == true {
            spans.push(fa_core::SymbolRef::new(file, name, symbol.line));
        }
        row["endLine"] = json!(symbol.end_line);
        row["loops"] = json!(symbol.loops.iter().map(|l| l.depth).max().unwrap_or(0));
        row["smells"] = json!(smells);
        row["pure"] = json!(symbol.effects.is_pure());
    }
    let report = &built.report;
    let index = json!({"parsed":report.files_parsed,"reused":report.files_reused,"removed":report.files_removed,
        "seconds":report.seconds,"cache":cache});
    let links = data["edges"]
        .is_array()
        .then(|| crate::context::describe(&stacked(data), &built.graph, true, &spans, &Default::default(), &r.base).1);
    (index, json!(links), Some(built.graph))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(items: &[&str]) -> Vec<String> {
        items.iter().map(|x| (*x).to_owned()).collect()
    }

    #[test]
    fn profile_names_resolve_overloads_only_with_a_unique_match() {
        let symbol = |name: &str, line, end_line| fa_core::graph::Symbol {
            name: name.to_owned(),
            line,
            end_line,
            ..Default::default()
        };
        let overloads = [symbol("compute", 3, 10), symbol("compute", 15, 23), symbol("Other.compute", 26, 34)];
        let at = |name, line| named(&overloads, name, line).map(|s| s.line);
        assert_eq!(at("compute", Some(15)), Some(15));
        assert_eq!(at("compute", Some(23)), Some(15));
        assert_eq!(at("compute", Some(5)), Some(3));
        for line in [None, Some(0), Some(13), Some(30)] {
            assert_eq!(at("compute", line), None);
        }
        assert_eq!(at("Other.compute", None), Some(26));
        assert_eq!(at("ns::compute", Some(19)), Some(15));
        assert_eq!(at("ns::compute", None), None);
        let nested = [symbol("f", 1, 25), symbol("f", 8, 15)];
        assert!(named(&nested, "f", Some(10)).is_none());
        assert_eq!(named(&nested, "f", Some(22)), Some(&nested[0]));
        assert_eq!(named(&nested[..1], "f", None), Some(&nested[0]));
        assert_eq!(named(&nested[..1], "f", Some(0)), Some(&nested[0]));
        assert!(named(&nested[..1], "f", Some(26)).is_none());
    }

    #[test]
    fn a_program_that_starts_others_is_known() {
        let is = |run: Cmd| launcher(&Workload::new("x", run));
        for args in [&["cmd", "/c", "steps.cmd"][..], &["./steps.cmd"], &["bash", "x"], &["make", "test"]] {
            assert!(is(Cmd::Argv(s(args))), "{args:?}");
        }
        assert!(is(Cmd::Shell("node a.js && python b.py".into())));
        for args in [&["node", "a.sh"][..], &["go", "run", "."], &["./app.exe"], &["pwsh", "x.ps1"]] {
            assert!(!is(Cmd::Argv(s(args))), "{args:?}");
        }
        assert!(!is(Cmd::Shell("node a.js".into())));
    }

    #[test]
    fn blood_run_splits_into_a_build_and_the_program_it_starts() {
        let exe = if cfg!(windows) { "fa-program.exe" } else { "fa-program" };
        let (build, run) = blood_run(&s(&["blood", "run", "shop.main", "--", "--size", "9"])).unwrap();
        assert_eq!(build, s(&["blood", "build", "shop.main", "--release", "-o", exe]));
        assert_eq!(run, s(&[&format!("./{exe}"), "--size", "9"]));
        let (build, run) = blood_run(&s(&["blood", "run", "--dev", "--symbols"])).unwrap();
        assert_eq!(build, s(&["blood", "build", "--dev", "--symbols", "-o", exe]));
        assert_eq!(run.len(), 1);
        for whole in [
            &["blood", "run", "script.blood"][..],
            &["blood", "run", "--target", "wasm32", "a.main"],
            &["blood", "run", "a.main", "b.main"],
            &["blood", "test"],
            &["go", "run", "a.main"],
        ] {
            assert!(blood_run(&s(whole)).is_none(), "{whole:?}");
        }
    }

    #[test]
    fn profiler_report_keeps_timer_wall_without_inventing_a_sample_period() {
        let payload = json!({"functions":[{"self":12.68}], "notes":["existing"], "wall":41.1819765, "called":null});
        let got = profiler_report(payload, "tools/cl.exe", 0.4365552);
        assert_eq!(got["profileSeconds"], 41.1819765);
        assert_eq!(got["functions"][0]["self"], 12.68);
        assert!(got.get("interval").is_none());
        assert_eq!(got["notes"][0], "existing");
        let note = got["notes"][1].as_str().unwrap();
        assert!(note.contains("41.182s") && note.contains("0.437s") && note.contains("timers"));
        for (program, wall, plain) in
            [("clang++", 1.2, 1.0), ("gcc", 0.02, 0.001), ("cl", 4.0, 0.0), ("java", 4.0, 0.5)]
        {
            let got = profiler_report(json!({"wall":wall, "notes":[]}), program, plain);
            assert_eq!(got["profileSeconds"], wall);
            assert_eq!(got["notes"], json!([]));
        }
        for payload in [json!({}), json!({"wall":0}), json!({"wall":-1})] {
            let got = profiler_report(payload, "clang", 1.0);
            assert!(got.get("profileSeconds").is_none());
        }
    }

    #[test]
    fn profiler_report_preserves_the_measured_stack_denominator() {
        let payload = json!({"wall":7.0,"interval":0.01, "functions":[], "notes":[],
            "called":{"frames":[{"name":"(idle)"}],"stacks":[[[0],500_000]]}});
        let got = profiler_report(payload, "go", 0.25);
        assert_eq!(got["profileSeconds"], 0.5);
        assert_eq!(got["interval"], 0.01);
        assert_eq!(got["notes"], json!([]));
    }

    #[test]
    fn go_profiler_limit_preserves_configured_timeouts() {
        let mut w = Workload::new("parse", Cmd::Argv(s(&["./fa-program"])));
        let profile = s(&["tools/go.exe", "run", "."]);
        assert_eq!(profiler_limit(&w, &profile, false), Duration::from_secs(300));
        assert_eq!(profiler_limit(&w, &s(&["go", "test", "./..."]), false), Duration::from_secs(180));
        assert_eq!(profiler_limit(&w, &s(&["java", "App.java"]), false), Duration::from_secs(180));
        assert_eq!(profiler_limit(&w, &s(&["cargo", "run"]), true), Duration::from_secs(900));
        for seconds in [7_u32, 1200] {
            w.timeout = Some(fa_core::Seconds(f64::from(seconds)));
            assert_eq!(profiler_limit(&w, &profile, false), Duration::from_secs(seconds.into()));
        }
    }

    #[test]
    fn go_run_splits_into_a_build_and_the_program_it_starts() {
        let s = |a: &[&str]| a.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        let exe = if cfg!(windows) { "fa-program.exe" } else { "fa-program" };
        let (build, run) = go_run(&s(&["go", "run", "-tags", "fast", "-race", "./cmd/app", "--size", "9"])).unwrap();
        assert_eq!(build, s(&["go", "build", "-tags", "fast", "-race", "-o", exe, "./cmd/app"]));
        assert_eq!(run, s(&[&format!("./{exe}"), "--size", "9"]));
        let (build, run) = go_run(&s(&["go", "run", "main.go", "shop.go", "in.txt"])).unwrap();
        assert_eq!(build, s(&["go", "build", "-o", exe, "main.go", "shop.go"]));
        assert_eq!(run, s(&[&format!("./{exe}"), "in.txt"]));
        // `-buildvcs` is a switch: the word after it is the package.
        let (build, run) = go_run(&s(&["go", "run", "-buildvcs", "./cmd/app", "9"])).unwrap();
        assert_eq!(build, s(&["go", "build", "-buildvcs", "-o", exe, "./cmd/app"]));
        assert_eq!(run, s(&[&format!("./{exe}"), "9"]));
        for whole in [
            &["go", "test", "./..."][..],
            &["go", "run"],
            &["go", "run", "-C", "x", "."],
            &["go", "run", "-exec", "x", "."],
        ] {
            assert!(go_run(&s(whole)).is_none(), "{whole:?}");
        }
    }

    #[test]
    fn swift_run_names_its_build_options_product_and_arguments() {
        let s = |a: &[&str]| a.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        let (flags, product, rest) =
            swift_run_parts(&s(&["swift", "run", "-c", "release", "-Xswiftc", "-O", "Shop", "--size", "9"])).unwrap();
        assert_eq!(flags, s(&["-c", "release", "-Xswiftc", "-O"]));
        assert_eq!(product, "Shop");
        assert_eq!(rest, s(&["--size", "9"]));
        for whole in [
            &["swift", "build"][..],
            &["swift", "run"],
            &["swift", "run", "-c", "release"],
            &["swift", "run", "--skip-build", "Shop"],
            &["swift", "run", "--package-path", "x", "Shop"],
        ] {
            assert!(swift_run_parts(&s(whole)).is_none(), "{whole:?}");
        }
    }

    #[test]
    fn gradle_run_becomes_an_install_and_its_start_script() {
        let s = |a: &[&str]| a.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        let dir = std::env::temp_dir().join(format!("fa-gradle-run-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("settings.gradle.kts"), "// include(\"old\")\nrootProject.name = \"shop\"\n").unwrap();
        std::fs::write(dir.join("build.gradle.kts"), "plugins { application }\n").unwrap();
        let script = if cfg!(windows) { "build/install/shop/bin/shop.bat" } else { "build/install/shop/bin/shop" };
        let (build, run) = gradle_run(&s(&["gradle", "run", "-q", "--args=--size 9"]), &dir).unwrap();
        assert_eq!(build, s(&["gradle", "installDist", "-q"]));
        assert_eq!(run, s(&[script, "--size", "9"]));
        for whole in [
            &["gradle", "build"][..],
            &["gradle", "test", "run"],
            &["gradle", ":app:run"],
            &["gradle", "run", "-Pfast=1"],
            &["gradle", "run", "--args=\"a b\""],
            &["mvn", "run"],
        ] {
            assert!(gradle_run(&s(whole), &dir).is_none(), "{whole:?}");
        }
        // More than one project, or no application plugin: the command stays whole.
        std::fs::write(dir.join("build.gradle.kts"), "plugins { java }\n").unwrap();
        assert!(gradle_run(&s(&["gradle", "run"]), &dir).is_none());
        std::fs::write(dir.join("build.gradle.kts"), "plugins { application }\n").unwrap();
        std::fs::write(dir.join("settings.gradle.kts"), "rootProject.name = \"shop\"\ninclude(\"app\")\n").unwrap();
        assert!(gradle_run(&s(&["gradle", "run"]), &dir).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn dotnet_run_is_left_whole_when_the_program_cannot_be_named() {
        let s = |a: &[&str]| a.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        for whole in [
            &["dotnet", "test"][..],
            &["dotnet", "run", "--launch-profile", "Dev"],
            &["dotnet", "run", "--no-build"],
            &["dotnet", "run", "input.txt"],
            &["cargo", "run"],
        ] {
            assert!(dotnet_run(&s(whole), Path::new(".")).is_none(), "{whole:?}");
        }
    }

    #[test]
    fn rust_timer_fallback_respects_the_build_output() {
        let build = s(&["rustc", "main.rs", "-obin/job.exe"]);
        assert!(rust_command::built_program(&s(&[r".\bin\job.exe", "data"]), Some(&build)));
        assert!(!rust_command::built_program(&s(&["other/job.exe"]), Some(&build)));
        let split = s(&["./target/release/job.exe", "data"]);
        assert!(!rust_command::built_program(&split, Some(&build)));
        let cargo = s(&["cargo", "build", "--target-dir=target", "--release", "--bin", "job"]);
        assert!(rust_command::built_program(&split, Some(&cargo)));
        assert!(!rust_command::built_program(&s(&["/other/target/release/job.exe"]), Some(&cargo)));
    }

    #[test]
    fn a_rust_build_keeps_its_source_lines() {
        let lines =
            ["--config", "profile.release.debug=\"line-tables-only\"", "--config", "profile.release.strip=\"none\""];
        let got = with_lines(&s(&["cargo", "+nightly", "build", "--release", "-p", "app"])).unwrap();
        assert_eq!(got, s(&[&["cargo", "+nightly", "build"][..], &lines, &["--release", "-p", "app"]].concat()));
        let got = with_lines(&s(&["cargo", "build", "--profile", "fast"])).unwrap();
        assert_eq!(got[3], "profile.fast.debug=\"line-tables-only\"");
        let got = with_lines(&s(&["cargo", "+stable", "--color", "never", "build", "-qr"])).unwrap();
        assert_eq!(&got[5..9], &s(&lines));
        assert_eq!(with_lines(&s(&["cargo", "test", "--", "build", "-r"])), None);
        assert_eq!(with_lines(&s(&["cargo", "build"])), None);
        assert_eq!(with_lines(&s(&["go", "build"])), None);
        let got = with_lines(&s(&["rustc", "-O", "a.rs"])).unwrap();
        assert_eq!(got.last().unwrap(), "-Cdebuginfo=line-tables-only");
        assert_eq!(with_lines(&s(&["rustc", "-g", "a.rs"])), None);
    }

    #[test]
    fn inferred_cargo_builds_reject_external_but_preserve_private_lockfiles() {
        let project = tempfile::tempdir().unwrap();
        let base = project.path();
        let build = s(&["cargo", "build", "--target-dir=target"]);
        let mut args = build.clone();
        args.extend(s(&["--config", "resolver.lockfile-path='../shared/Cargo.lock'"]));
        assert!(cargo::check_lock(base, &args).is_err());
        args.extend(s(&["--config", "resolver.lockfile-path='sub/Cargo.lock'"]));
        cargo::check_lock(base, &args).unwrap();
        std::fs::create_dir(base.join(".cargo")).unwrap();
        std::fs::write(base.join(".cargo/config.toml"), "[resolver]\nlockfile-path='../shared/Cargo.lock'\n").unwrap();
        assert!(cargo::check_lock(base, &build).is_err());
        cargo::check_lock(base, &args).unwrap();
        cargo::check_lock(base, &s(&["cargo", "build", "--target-dir=custom"])).unwrap();
    }

    #[test]
    fn cargo_file_locks_follow_the_declaring_config_and_cli_precedence() {
        let project = tempfile::tempdir().unwrap();
        let base = project.path().join("app");
        std::fs::create_dir_all(base.join(".cargo")).unwrap();
        std::fs::create_dir_all(base.join("tools/conf")).unwrap();
        let lock = "[resolver]\nlockfile-path='locks/Cargo.lock'\n";
        std::fs::write(base.join("root.toml"), lock).unwrap();
        std::fs::write(base.join("tools/conf/private.toml"), lock).unwrap();
        // A config directly in app/ resolves paths in its parent, outside this copy.
        let mut args = s(&["cargo", "--config", "root.toml", "build", "--target-dir=target"]);
        assert!(cargo::check_lock(&base, &args).is_err());
        args.push("--config=tools/conf/private.toml".into());
        assert_eq!(cargo::check_lock(&base, &args).unwrap(), Some("tools/locks/Cargo.lock".into()));
        args.extend(s(&["--config", "resolver.lockfile-path='override/Cargo.lock'"]));
        assert_eq!(cargo::check_lock(&base, &args).unwrap(), Some("override/Cargo.lock".into()));
        args.extend(s(&["--config", "root.toml"]));
        assert!(cargo::check_lock(&base, &args).is_err());
        let (build, run) =
            cargo_run(&s(&["cargo", "run", "--config", "tools/conf/private.toml", "--bin=app", "--", "42"]), &base)
                .unwrap();
        assert_eq!(cargo::check_lock(&base, &build).unwrap(), Some("tools/locks/Cargo.lock".into()));
        assert_eq!(run[1], "42");
    }

    #[test]
    fn cargo_fallback_checks_included_locks_without_interpreting_program_arguments() {
        let project = tempfile::tempdir().unwrap();
        let base = project.path().join("app");
        std::fs::create_dir_all(base.join(".cargo")).unwrap();
        std::fs::create_dir_all(base.join("tools/conf")).unwrap();
        std::fs::write(base.join(".cargo/unsafe.toml"), "[resolver]\nlockfile-path='../shared/Cargo.lock'\n").unwrap();
        std::fs::write(base.join("tools/conf/local.toml"), "[resolver]\nlockfile-path='locks/Cargo.lock'\n").unwrap();
        let config = base.join(".cargo/run.toml");
        std::fs::write(&config, "include=['unsafe.toml']\n[env]\nMODE='cargo'\n").unwrap();
        let r = Request { base: base.clone(), ..Default::default() };
        let workload = |args: &[String]| Config {
            workloads: vec![Workload::new("app", Cmd::Argv(args.to_vec()))],
            ..Config::default()
        };
        let mut args = s(&["cargo", "--config=.cargo/run.toml", "run", "--bin", "app"]);
        for separator in ["--", "input"] {
            let mut input = args.clone();
            input.extend(s(&[separator, "--config", "resolver.lockfile-path='local/Cargo.lock'"]));
            assert!(configure(&mut workload(&input), &r).is_err());
        }
        std::fs::write(&config, "include=['unsafe.toml', {path='missing.toml', optional=true}, '../tools/conf/local.toml']\n[env]\nMODE='cargo'\n").unwrap();
        args.extend(s(&["input", "--config", ".cargo/unsafe.toml", "--", "tail"]));
        assert_eq!(cargo::check_lock(&base, &args).unwrap(), Some("tools/locks/Cargo.lock".into()));
        let mut cfg = workload(&args);
        configure(&mut cfg, &r).unwrap();
        // A config file (including its includes) can also redirect build
        // outputs. Keep all original options and the exact application tail.
        let mut pinned = args.clone();
        pinned.splice(5..5, s(&["--config", "build.build-dir=\"target\"", "--target-dir=target"]));
        assert_eq!(argv(&cfg.workloads[0]), pinned);
        assert!(cfg.checks.build.is_none());
        std::fs::write(base.join(".cargo/config.toml"), "include=['unsafe.toml']\n").unwrap();
        let run = s(&["cargo", "run", "--bin", "app"]);
        assert!(configure(&mut workload(&run), &r).is_err());
        std::fs::write(&config, "include=['unsafe.toml']\n[resolver]\nlockfile-path='private/Cargo.lock'\n").unwrap();
        assert_eq!(cargo::check_lock(&base, &args).unwrap(), Some("private/Cargo.lock".into()));
        std::fs::write(&config, "include=['run.toml']\n").unwrap();
        assert!(cargo::check_lock(&base, &args).is_err());
        assert!(!project.path().join("shared").exists());
    }

    #[test]
    fn cargo_output_overrides_stop_at_the_program_arguments() {
        let temp = tempfile::tempdir().unwrap();
        for start in ["input", "--", "-"] {
            let mut args = s(&["cargo", "+stable", "r", "--bin", "job", "--target-dir=../elsewhere", "-F", "extra"]);
            let input = s(&[start, "--target-dir", "saved", "--config", "build.target-dir='data'"]);
            args.extend(input.clone());
            cargo::pin_run(temp.path(), &mut args).unwrap();
            assert_eq!(args[5], "--target-dir=target");
            assert_eq!(&args[8..], input);
        }
        let mut args = s(&["cargo", "run", "--config", "build.target-dir='../shared'", "--", "in"]);
        cargo::pin_run(temp.path(), &mut args).unwrap();
        assert_eq!(&args[4..], s(&["--config", "build.build-dir=\"target\"", "--target-dir=target", "--", "in"]));
        let mut invalid = s(&["cargo", "run", "--target-dir"]);
        assert!(cargo::pin_run(temp.path(), &mut invalid).is_err());
    }

    #[test]
    fn cargo_profile_command_selects_its_own_lock_and_preserves_the_workload_build() {
        let project = tempfile::tempdir().unwrap();
        let base = project.path();
        std::fs::create_dir(base.join(".cargo")).unwrap();
        std::fs::write(base.join(".cargo/profile.toml"), "[resolver]\nlockfile-path='probe/Cargo.lock'\n").unwrap();
        let build =
            s(&["cargo", "build", "--target-dir=target", "--config", "resolver.lockfile-path='app/Cargo.lock'"]);
        let cmd = Cmd::Argv(build.clone());
        let run = s(&["cargo", "run", "--config=.cargo/profile.toml", "input", "--config", "ignored.toml"]);
        for selected in [None, Some(&cmd)] {
            let (forwarded, lock) = rust_profile_build(base, &run, selected).unwrap();
            assert!(forwarded.is_empty());
            assert_eq!(lock, Path::new("probe/Cargo.lock"));
        }
        let (forwarded, lock) = rust_profile_build(base, &s(&["target/debug/app"]), Some(&cmd)).unwrap();
        assert_eq!(serde_json::from_str::<Vec<String>>(&forwarded).unwrap(), build);
        assert_eq!(lock, Path::new("app/Cargo.lock"));
        std::fs::write(base.join(".cargo/profile.toml"), "[resolver]\nlockfile-path='../shared/Cargo.lock'\n").unwrap();
        assert!(rust_profile_build(base, &run, Some(&cmd)).is_err());
        let mut cfg = Config { workloads: vec![Workload::new("app", Cmd::Argv(run))], ..Default::default() };
        cfg.checks.build = Some(cmd);
        assert!(configure(&mut cfg, &Request { base: base.to_owned(), ..Default::default() }).is_err());
    }

    #[test]
    fn cargo_trial_resolves_includes_in_each_copy_and_keeps_cli_overrides() {
        let project = tempfile::tempdir().unwrap();
        let base = project.path().join("base");
        let trial = project.path().join("trial");
        for (root, path) in [(&base, "local"), (&trial, "../shared")] {
            std::fs::create_dir_all(root.join(".cargo")).unwrap();
            std::fs::write(root.join(".cargo/check.toml"), "include=['lock.toml']\n[env]\nMODE='test'\n").unwrap();
            std::fs::write(root.join(".cargo/lock.toml"), format!("[resolver]\nlockfile-path='{path}/Cargo.lock'\n"))
                .unwrap();
        }
        let mut build = s(&["cargo", "build", "--target-dir=target", "--config=.cargo/check.toml"]);
        let program = Workload::new("app", Cmd::Argv(s(&["target/debug/app"])));
        let cmd = Cmd::Argv(build.clone());
        check_trial_cargo(&base, Some(&cmd), &program).unwrap();
        assert!(check_trial_cargo(&trial, Some(&cmd), &program).is_err());
        build.extend(s(&["--config", "resolver.lockfile-path='local/Cargo.lock'"]));
        check_trial_cargo(&trial, Some(&Cmd::Argv(build)), &program).unwrap();
        let run = s(&["cargo", "run", "--config=.cargo/check.toml", "--bin=app"]);
        let mut cfg = Config { workloads: vec![Workload::new("app", Cmd::Argv(run))], ..Default::default() };
        configure(&mut cfg, &Request { base, ..Default::default() }).unwrap();
        assert!(cfg.checks.build.is_none());
        assert!(check_trial_cargo(&trial, None, &cfg.workloads[0]).is_err());
        check_trial_cargo(&trial, Some(&Cmd::Argv(s(&["other", "--config=missing"]))), &program).unwrap();
        assert!(!project.path().join("shared").exists());
    }

    #[test]
    fn cargo_lock_selection_accepts_both_target_dir_spellings() {
        let project = tempfile::tempdir().unwrap();
        let base = project.path();
        for target in [&["--target-dir=target"][..], &["--target-dir", "target"], &["--target-dir", "./target/"]] {
            let mut build = s(&["cargo", "build", "--bin", "job"]);
            build.extend(s(target));
            build.extend(s(&["--config", "resolver.lockfile-path='locks/Cargo.lock'"]));
            assert_eq!(cargo::check_lock(base, &build).unwrap(), Some("locks/Cargo.lock".into()));
            build.extend(s(&["--config", "resolver.lockfile-path='../shared/Cargo.lock'"]));
            assert!(cargo::check_lock(base, &build).is_err());
        }
    }

    #[test]
    fn cargo_selection_distinguishes_build_flags_without_exposing_their_values() {
        let flags = s(&[
            "cargo",
            "build",
            "-m=tools/Cargo.toml",
            "-p",
            "one",
            "--config",
            "env.FLAG='private'",
            "--features",
            "a,b",
        ]);
        let chosen = cargo::selection(&flags).unwrap();
        assert_eq!(chosen["package"], "one");
        assert_eq!(chosen["manifest"], "tools/Cargo.toml");
        assert!(!chosen.to_string().contains("private"));
        assert_eq!(cargo::selection(&flags).unwrap(), chosen);
        let mut other = flags.clone();
        *other.last_mut().unwrap() = "c".into();
        assert_ne!(chosen["buildHash"], cargo::selection(&other).unwrap()["buildHash"]);
        assert_ne!(
            cargo::selection(&s(&["cargo", "build", "-p", "a b"])).unwrap()["buildHash"],
            cargo::selection(&s(&["cargo", "build", "-p", "a", "b"])).unwrap()["buildHash"]
        );
        assert!(cargo::selection(&s(&["go", "build"])).is_none());
    }

    #[test]
    fn cargo_requires_a_unique_default_among_selected_packages() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        let manifest = base.join("Cargo.toml");
        let workspace = "[workspace]\nresolver = '2'\nmembers = ['alpha', 'beta']\n";
        std::fs::write(&manifest, workspace).unwrap();
        let write_member = |name: &str, default: &str| {
            let member = base.join(name);
            std::fs::create_dir_all(member.join("src")).unwrap();
            std::fs::write(member.join("src/main.rs"), "fn main() {}").unwrap();
            let package = format!("[package]\nname = '{name}'\nversion = '0.1.0'\n{default}");
            std::fs::write(member.join("Cargo.toml"), package).unwrap();
        };
        write_member("alpha", "");
        write_member("beta", "");
        assert_eq!(default_bin(base, None), None);
        assert_eq!(default_bin(base, Some("beta")).as_deref(), Some("beta"));
        write_member("alpha", "default-run = 'alpha'");
        assert_eq!(default_bin(base, None).as_deref(), Some("alpha"));
        write_member("beta", "default-run = 'beta'");
        assert_eq!(default_bin(base, None), None);
        std::fs::write(&manifest, workspace.replace("'alpha', 'beta'", "'beta', 'alpha'")).unwrap();
        assert_eq!(default_bin(base, None), None);
        std::fs::write(manifest, format!("{workspace}default-members = ['alpha']\n")).unwrap();
        assert_eq!(default_bin(base, None).as_deref(), Some("alpha"));
        assert_eq!(default_bin(base, Some("beta")).as_deref(), Some("beta"));
    }

    #[test]
    fn cargo_run_splits_into_a_build_and_the_program_it_starts() {
        let exe = if cfg!(windows) { ".exe" } else { "" };
        let base = Path::new(".");
        let (build, run) =
            cargo_run(&s(&["cargo", "run", "--release", "-q", "-p", "geom", "--example", "bench", "--", "1500"]), base)
                .unwrap();
        assert_eq!(
            build,
            s(&["cargo", "build", "--target-dir=target", "--release", "-q", "-p", "geom", "--example", "bench"])
        );
        assert_eq!(run, vec![format!("target/release/examples/bench{exe}"), "1500".to_owned()]);
        let (build, run) = cargo_run(
            &s(&[
                "cargo",
                "+nightly",
                "run",
                "--bin=app",
                "--target",
                "x86_64-unknown-linux-gnu",
                "--features",
                "fast",
            ]),
            base,
        )
        .unwrap();
        assert_eq!(build[..3], s(&["cargo", "+nightly", "build"]));
        assert_eq!(run, vec![format!("target/x86_64-unknown-linux-gnu/debug/app{exe}")]);
        for (profile, dir) in [("bench", "release"), ("test", "debug"), ("dev", "debug"), ("dist", "dist")] {
            let (build, run) = cargo_run(&s(&["cargo", "run", "--profile", profile, "--bin", "app"]), base).unwrap();
            assert_eq!(build[3..5], s(&["--profile", profile]));
            assert_eq!(run, vec![format!("target/{dir}/app{exe}")]);
        }
        for dir in [&["--target-dir", "../external folder"][..], &["--target-dir=C:/other"]] {
            let mut args = s(&["cargo", "run", "--release"]);
            args.extend(s(dir));
            args.extend(s(&["--bin", "spazio", "--", "--target-dir", "program input"]));
            let (build, run) = cargo_run(&args, base).unwrap();
            assert_eq!(build, s(&["cargo", "build", "--target-dir=target", "--release", "--bin", "spazio"]));
            assert_eq!(run, s(&[&format!("target/release/spazio{exe}"), "--target-dir", "program input"]));
        }
        for input in ["-", "input"] {
            let (build, run) =
                cargo_run(&s(&["cargo", "r", "-qr", "--bin=app", input, "--locked", "--", "data"]), base).unwrap();
            assert_eq!(build, s(&["cargo", "build", "--target-dir=target", "-qr", "--bin=app"]));
            assert_eq!(run, s(&[&format!("target/release/app{exe}"), input, "--locked", "--", "data"]));
        }
        // Not a plain `cargo run`, or a program that sits somewhere else: the command stays whole.
        for whole in [
            &["cargo", "test"][..],
            &["cargo", "run", "--bins", "--bin=app"],
            &["cargo", "run", "--bin=app", "--workspace"],
            &["cargo", "run", "-p", "one", "-p", "two", "--bin=app"],
            &["cargo", "run", "--package=*", "--bin=app"],
            &["cargo", "run", "--manifest-path", "x/Cargo.toml", "--bin", "app"],
            &["cargo", "run", "--target-dir"],
            &["cargo", "run", "--target-dir=a", "--target-dir=b", "--bin", "app"],
            &["cargo", "--", "run", "--bin", "app"],
            &["./run.sh", "run", "--bin", "app"],
        ] {
            assert!(cargo_run(&s(whole), base).is_none(), "{whole:?}");
        }
    }

    #[test]
    fn named_cargo_workload_builds_only_the_selected_program() {
        let args = s(&["cargo", "run", "--bin", "app", "--", "data"]);
        let workloads =
            vec![Workload::new("other", Cmd::Argv(s(&["cargo", "test"]))), Workload::new("selected", Cmd::Argv(args))];
        let mut cfg = Config { workloads, ..Config::default() };
        let r = Request { workload: Some("selected".into()), ..Default::default() };
        let mut custom = cfg.clone();
        custom.workloads[1].cwd = Some("nested".into());
        configure(&mut custom, &r).unwrap();
        assert!(custom.checks.build.is_none());
        let other = cfg.workloads[0].clone();
        configure(&mut cfg, &r).unwrap();
        assert_eq!(cfg.workloads[0], other);
        assert_eq!(cfg.checks.build, Some(Cmd::Argv(s(&["cargo", "build", "--target-dir=target", "--bin", "app"]))));
        assert_eq!(
            argv(&cfg.workloads[1]),
            s(&[if cfg!(windows) { "target/debug/app.exe" } else { "target/debug/app" }, "data"])
        );
    }
}
