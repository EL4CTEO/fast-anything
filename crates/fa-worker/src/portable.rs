//! End-to-end evidence for arbitrary languages. Optional profilers only locate code.
//! They do not participate in the correctness decision.
use super::*;
use fa_measure::run::{self, RunSpec};
use std::time::Duration;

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
/// `cargo run ...` split into the build and the program it runs: `(build argv, program argv)`.
/// None when the command is not a plain `cargo run`, or the program cannot be named for sure.
pub fn cargo_run(argv: &[String], base: &Path) -> Option<(Vec<String>, Vec<String>)> {
    if tool(argv.first()?) != "cargo" || std::env::var_os("CARGO_TARGET_DIR").is_some() {
        return None;
    }
    let sub = argv.iter().skip(1).position(|a| !a.starts_with('-') && !a.starts_with('+'))? + 1;
    if argv[sub] != "run" && argv[sub] != "r" {
        return None;
    }
    let split = argv.iter().position(|a| a == "--").unwrap_or(argv.len());
    let (options, rest) = (&argv[sub + 1..split], argv.get(split + 1..).unwrap_or_default());
    let (mut profile, mut triple, mut kind, mut package) = ("debug".to_owned(), None, None, None);
    let mut it = options.iter();
    while let Some(a) = it.next() {
        let (flag, inline) = match a.split_once('=') {
            Some((f, v)) if f.starts_with("--") => (f, Some(v.to_owned())),
            _ => (a.as_str(), None),
        };
        let mut value = || inline.clone().or_else(|| it.next().cloned());
        match flag {
            "--release" | "-r" => profile = "release".into(),
            "--profile" => profile = value().map(|p| if p == "dev" { "debug".into() } else { p })?,
            "--target" => triple = Some(value()?),
            "--bin" => kind = Some(("", value()?)),
            "--example" => kind = Some(("examples/", value()?)),
            "--package" | "-p" => package = Some(value()?),
            "--features" | "-F" | "--jobs" | "-j" | "--color" | "--config" | "-Z" | "--message-format" => {
                value()?;
            }
            // A different manifest or target folder moves the program: leave the command whole.
            "--manifest-path" | "--target-dir" => return None,
            _ if flag.starts_with('-') => {}
            // A positional argument before `--` is an argument of the program.
            _ => return None,
        }
    }
    let (folder, name) = match kind {
        Some(found) => found,
        None => ("", default_bin(base, package.as_deref())?),
    };
    let mut build = argv[..sub].to_vec();
    build.push("build".into());
    build.extend(options.iter().cloned());
    let mut program = "target/".to_owned();
    if let Some(triple) = triple {
        program.push_str(&format!("{triple}/"));
    }
    program.push_str(&format!("{profile}/{folder}{name}{}", if cfg!(windows) { ".exe" } else { "" }));
    let mut run = vec![program];
    run.extend(rest.iter().cloned());
    Some((build, run))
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
                let alone = matches!(name, "trimpath" | "race" | "v" | "a");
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

/// The one program `cargo run` would start for this package (or the workspace's default).
fn default_bin(base: &Path, package: Option<&str>) -> Option<String> {
    let out = std::process::Command::new("cargo")
        .current_dir(base)
        .args(["metadata", "--no-deps", "--format-version", "1"])
        .output()
        .ok()
        .filter(|o| o.status.success())?;
    let meta: Value = serde_json::from_slice(&out.stdout).ok()?;
    let packages: Vec<&Value> = meta["packages"].as_array()?.iter().collect();
    let chosen: Vec<&Value> = match package {
        Some(name) => packages.into_iter().filter(|p| p["name"] == name).collect(),
        None => {
            let defaults = meta["workspace_default_members"].as_array().cloned().unwrap_or_default();
            packages.into_iter().filter(|p| defaults.is_empty() || defaults.contains(&p["id"])).collect()
        }
    };
    let mut defaults = chosen.iter().filter_map(|p| p["default_run"].as_str());
    if let Some(name) = defaults.next() {
        return defaults.next().is_none().then(|| name.to_owned());
    }
    let mut bins = Vec::new();
    for p in &chosen {
        for t in p["targets"].as_array().into_iter().flatten() {
            if t["kind"].as_array().is_some_and(|k| k.iter().any(|x| x == "bin")) {
                bins.push(t["name"].as_str()?.to_owned());
            }
        }
    }
    (bins.len() == 1).then(|| bins.remove(0))
}

/// For a direct compiler invocation the workload is the resulting executable.
pub fn configure(cfg: &mut Config, r: &Request) -> Result<()> {
    let Some(program) = r.argv.first() else { return Ok(()) };
    // `cargo run`: build outside the timer, time the program itself.
    if cfg.checks.build.is_none()
        && let Some((build, run)) = cargo_run(&r.argv, &r.base)
    {
        cfg.checks.build = Some(Cmd::Argv(build));
        cfg.workloads[0].run = Cmd::Argv(run);
        return Ok(());
    }
    if cfg.checks.build.is_none()
        && let Some((build, run)) = go_run(&r.argv)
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
fn collector(p: &Project, w: &Workload, r: &Request, args: &[String]) -> Result<Value> {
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
    // A Rust program: `cargo run`, `rustc`, or the program cargo built under target/.
    let rust = matches!(name.as_str(), "cargo" | "rustc")
        || program.replace('\\', "/").split('/').any(|part| part == "target");
    ensure!(supported || rust, "no function profiler for {name}");
    ensure!(
        w.cwd.is_none() && w.env.is_empty() && w.drive.is_none(),
        "custom cwd, environment or driver uses whole-workload validation"
    );
    Events.step(&format!("Profiling with the {name} adapter"));
    let bin = std::env::current_exe()?.with_file_name(if cfg!(windows) { "fa-profiler.exe" } else { "fa-profiler" });
    // The Rust profiler rebuilds the program with timers: it needs the project's own build command
    // when the workload is the built program, and time for a first build of the dependencies.
    let build = match &p.config.checks.build {
        Some(Cmd::Argv(build)) if rust => serde_json::to_string(build)?,
        _ => String::new(),
    };
    let limit = Duration::from_secs(if rust { 900 } else { 180 });
    let out = fa_sys::proc::Command::new(bin, &r.base)
        .envs(p.tree_env(&r.base))
        .env("FAST_ANYTHING_BUILD", build)
        .stdin_text(serde_json::to_string(args)?)
        .timeout(w.timeout.map(|t| t.duration()).unwrap_or(limit))
        .keep_tail(4 * 1024 * 1024)
        .run()?;
    ensure!(out.success(), "{}", out.failure_summary(4));
    let payload: Value = serde_json::from_str(out.stdout.trim()).context("incomplete profiler response")?;
    Ok(payload)
}

pub fn scan(p: &Project, w: &Workload, r: &Request) -> Result<Value> {
    let root = r.state.join("baseline");
    if let Some(cmd) = &p.config.checks.build {
        Events.step("Building the baseline outside the timer");
        let done = run::run_check(
            p,
            &r.base,
            cmd,
            p.config.checks.timeout.map(|s| s.duration()).unwrap_or(Duration::from_secs(600)),
            None,
        )?;
        ensure!(done.ok, "baseline build failed. {}", done.summary)
    }
    for _ in 0..w.warmup {
        run::warm(p, &r.base, w, Hygiene::copy())?;
    }
    Events.step("Measuring the complete workload");
    let sample = run::run(p, &RunSpec::new(&r.base, w, Hygiene::copy(), &root), &Events)?;
    ensure!(sample.ok, "baseline failed. {}", sample.output_end(6));
    let args = if !r.profile_command.is_empty() {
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
        .is_some_and(|x| matches!(tool(x).as_str(), "dotnet" | "go" | "swift" | "gradle" | "gradlew"))
        && r.argv.iter().skip(1).any(|a| a == "run")
    {
        // The timed workload is the built program; the profiler still starts from the project.
        r.argv.clone()
    } else {
        argv(w)
    };
    let mut notes = Vec::new();
    let data = if r.whole || (r.portable_target && deep(w) && w.profile.is_none()) {
        Value::Null
    } else {
        match collector(p, w, r, &args) {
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
    notes.extend(data["notes"].as_array().into_iter().flatten().filter_map(|n| n.as_str().map(str::to_owned)));
    let mut functions = data["functions"].clone();
    let index = if r.quick { Value::Null } else { describe(p, r, &mut functions) };
    notes.push("Whole-workload verification compares checks, exit, output, declared files, state and timing. No per-call replay or write trace.".into());
    let mut out = json!({"level":"workload","functions":functions,"profileArgv":args,"seconds":sample.sample.wall_s,"workload":w.name,
      "command":w.run.display(),"files":0,"symbols":0,"languages":[],"probes":0,"notes":notes,
      "issues":[],"hot":[],"flame":[],"ports":p.config.play_enabled(fa_core::PlayKind::NativePort),
      "tests":p.config.checks.test.is_some(),"runs":p.config.proof.runs,"gain":p.config.proof.min_gain.0});
    if !index.is_null() {
        out["index"] = index;
    }
    Ok(out)
}

/// Reads the measured source files into the code map and adds to each timed function what the
/// map knows about it: where it ends, its loops and the slow patterns in its body. Returns the
/// numbers of the map, or null when no measured file is in a language the map reads.
/// The symbol a profiler row names. Profilers differ in how much of the path they keep
/// (`Duplicates`, `Shop.Duplicates`, `Demo.Shop.Duplicates`): when the whole name is not there,
/// the last part decides, and the line picks between two of the same name.
fn named<'a>(
    symbols: &'a [fa_core::graph::Symbol],
    name: &str,
    line: Option<u64>,
) -> Option<&'a fa_core::graph::Symbol> {
    if let Some(exact) = symbols.iter().find(|s| s.name == name) {
        return Some(exact);
    }
    let last = |full: &'a str| full.rsplit(['.', ':']).next().unwrap_or(full);
    let wanted = name.rsplit(['.', ':']).next().unwrap_or(name);
    let mut same: Vec<&fa_core::graph::Symbol> = symbols.iter().filter(|s| last(&s.name) == wanted).collect();
    if same.len() > 1
        && let Some(line) = line
    {
        same.retain(|s| u64::from(s.line) <= line && line <= u64::from(s.end_line));
    }
    (same.len() == 1).then(|| same[0])
}

fn describe(p: &Project, r: &Request, functions: &mut Value) -> Value {
    let Some(rows) = functions.as_array_mut() else { return Value::Null };
    let files: Vec<String> = rows
        .iter()
        .filter_map(|row| row["file"].as_str())
        .filter(|file| relative_path(file) && fa_core::Language::from_path(file).is_some())
        .map(str::to_owned)
        .collect();
    if files.is_empty() {
        return Value::Null;
    }
    let paths: std::collections::HashSet<&str> = files.iter().map(String::as_str).collect();
    let options = fa_graph::IndexOptions {
        include: p.config.project.include.clone(),
        exclude: p.exclude(),
        languages: Vec::new(),
    };
    let home = r.state.parent().unwrap_or(&r.base);
    let Ok((built, cache)) =
        fa_graph::build_cached(&r.base, &options, home, &Events, fa_graph::Scope::Observed(&paths))
    else {
        return Value::Null;
    };
    for row in rows {
        let (Some(file), Some(name)) = (row["file"].as_str(), row["name"].as_str()) else { continue };
        let Some(symbol) = built.graph.file(file).and_then(|f| named(&f.symbols, name, row["line"].as_u64())) else {
            continue;
        };
        let smells: Vec<Value> =
            symbol.smells.iter().take(8).map(|s| json!({"kind": s.kind, "line": s.line, "detail": s.detail})).collect();
        row["endLine"] = json!(symbol.end_line);
        row["loops"] = json!(symbol.loops.iter().map(|l| l.depth).max().unwrap_or(0));
        row["smells"] = json!(smells);
        row["pure"] = json!(symbol.effects.is_pure());
    }
    let report = &built.report;
    json!({"parsed":report.files_parsed,"reused":report.files_reused,"removed":report.files_removed,
        "seconds":report.seconds,"cache":cache})
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(items: &[&str]) -> Vec<String> {
        items.iter().map(|x| (*x).to_owned()).collect()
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
        write_member("alpha", "default-run = 'alpha'");
        assert_eq!(default_bin(base, None).as_deref(), Some("alpha"));
        write_member("beta", "default-run = 'beta'");
        assert_eq!(default_bin(base, None), None);
        std::fs::write(manifest, format!("{workspace}default-members = ['alpha']\n")).unwrap();
        assert_eq!(default_bin(base, None).as_deref(), Some("alpha"));
        assert_eq!(default_bin(base, Some("beta")).as_deref(), Some("beta"));
    }

    #[test]
    fn cargo_run_splits_into_a_build_and_the_program_it_starts() {
        if std::env::var_os("CARGO_TARGET_DIR").is_some() {
            return;
        }
        let exe = if cfg!(windows) { ".exe" } else { "" };
        let base = Path::new(".");
        let (build, run) =
            cargo_run(&s(&["cargo", "run", "--release", "-q", "-p", "geom", "--example", "bench", "--", "1500"]), base)
                .unwrap();
        assert_eq!(build, s(&["cargo", "build", "--release", "-q", "-p", "geom", "--example", "bench"]));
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
        let (_, run) = cargo_run(&s(&["cargo", "run", "--profile", "bench", "--bin", "app"]), base).unwrap();
        assert_eq!(run, vec![format!("target/bench/app{exe}")]);
        // Not a plain `cargo run`, or a program that sits somewhere else: the command stays whole.
        for whole in [
            &["cargo", "test"][..],
            &["cargo", "run", "--manifest-path", "x/Cargo.toml", "--bin", "app"],
            &["cargo", "run", "--target-dir", "out", "--bin", "app"],
            &["./run.sh", "run", "--bin", "app"],
        ] {
            assert!(cargo_run(&s(whole), base).is_none(), "{whole:?}");
        }
    }
}
