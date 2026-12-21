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
    matches!(tool(program).as_str(), "gcc" | "g++" | "clang" | "clang++" | "cc" | "c++" | "icx" | "icpx" | "nvcc")
}
/// For a direct compiler invocation the workload is the resulting executable.
pub fn configure(cfg: &mut Config, r: &Request) -> Result<()> {
    let Some(program) = r.argv.first() else { return Ok(()) };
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
    if !r.profile_command.is_empty() && program == "@json" {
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
    // The Rust profiler rebuilds the program with timers: when the workload is the built program it
    // needs the project's own build command, and a first build of the dependencies takes time.
    let limit = Duration::from_secs(if rust { 900 } else { 180 });
    let mut command = fa_sys::proc::Command::new(bin, &r.base).envs(p.tree_env(&r.base));
    if let (true, Some(Cmd::Argv(build))) = (rust, &p.config.checks.build) {
        command = command.env("FAST_ANYTHING_BUILD", serde_json::to_string(build)?);
    }
    let out = command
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
    } else if r
        .argv
        .first()
        .is_some_and(|x| compiler(x) || matches!(tool(x).as_str(), "rustc" | "swiftc" | "gfortran" | "flang"))
    {
        r.argv.clone()
    } else {
        argv(w)
    };
    let mut notes = Vec::new();
    let data = if r.whole {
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
    notes.push("Whole-workload verification compares checks, exit, output, declared files, state and timing. No per-call replay or write trace.".into());
    Ok(
        json!({"level":"workload","functions":data["functions"],"profileArgv":args,"seconds":sample.sample.wall_s,"workload":w.name,
      "command":w.run.display(),"files":0,"symbols":0,"languages":[],"probes":0,"notes":notes,
      "issues":[],"hot":[],"flame":[],"ports":p.config.play_enabled(fa_core::PlayKind::NativePort),
      "tests":p.config.checks.test.is_some(),"runs":p.config.proof.runs,"gain":p.config.proof.min_gain.0}),
    )
}
