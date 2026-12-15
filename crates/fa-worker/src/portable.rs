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
fn cmd_argv(cmd: &Cmd) -> Vec<String> {
    match cmd {
        Cmd::Argv(args) => args.clone(),
        Cmd::Shell(line) if !line.contains(['\\', '\'', '"', '&', '|', '>', '<', ';', '$']) => {
            line.split_whitespace().map(str::to_owned).collect()
        }
        Cmd::Shell(_) => Vec::new(),
    }
}

fn is_script_or_non_rust_runner(program: &str) -> bool {
    let name = tool(program);
    if matches!(
        name.as_str(),
        "sh" | "bash"
            | "zsh"
            | "dash"
            | "fish"
            | "cmd"
            | "powershell"
            | "pwsh"
            | "ruby"
            | "python"
            | "python3"
            | "py"
            | "pypy"
            | "node"
            | "nodejs"
            | "bun"
            | "deno"
            | "php"
            | "perl"
            | "swift"
            | "go"
            | "java"
            | "rscript"
            | "lua"
            | "dotnet"
            | "env"
    ) {
        return true;
    }
    Path::new(program)
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| {
            matches!(
                ext.to_ascii_lowercase().as_str(),
                "sh" | "bash"
                    | "zsh"
                    | "py"
                    | "rb"
                    | "js"
                    | "mjs"
                    | "cjs"
                    | "ts"
                    | "php"
                    | "pl"
                    | "ps1"
                    | "swift"
                    | "go"
                    | "java"
                    | "lua"
                    | "r"
            )
        })
}

fn is_cargo_target_binary(program: &str) -> bool {
    if is_script_or_non_rust_runner(program) {
        return false;
    }
    let norm = program.replace('\\', "/");
    let parts: Vec<&str> = norm.split('/').filter(|s| !s.is_empty() && *s != ".").collect();
    parts
        .iter()
        .position(|seg| *seg == "target")
        .is_some_and(|idx| idx + 1 < parts.len())
}

fn rustc_output_target(build_args: &[String]) -> Option<String> {
    let mut i = 1;
    let mut first_rs = None;
    while i < build_args.len() {
        let a = &build_args[i];
        if a == "-o" {
            return build_args.get(i + 1).cloned();
        }
        if let Some(rest) = a.strip_prefix("-o")
            && !rest.is_empty()
        {
            return Some(rest.to_owned());
        }
        if !a.starts_with('-') && a.ends_with(".rs") && first_rs.is_none() {
            first_rs = Path::new(a)
                .file_stem()
                .and_then(|s| s.to_str())
                .map(str::to_owned);
        }
        i += 1;
    }
    first_rs
}

fn normalize_exec_rel(path: &str) -> String {
    let norm = path.replace('\\', "/");
    let trimmed = norm.strip_prefix("./").unwrap_or(&norm);
    trimmed.strip_suffix(".exe").unwrap_or(trimmed).to_owned()
}

fn rust_profile_request(
    p: &Project,
    w: &Workload,
    r: &Request,
    args: &[String],
) -> Option<(Vec<String>, Vec<(String, String)>)> {
    let mut env = Vec::new();
    if let Some(cache) = cargo_cache::cache_dir(&r.state, "cargo-cache-profile") {
        env.push(("FA_RUST_PROFILE_TARGET_DIR".to_owned(), cache.to_string_lossy().into_owned()));
    }
    let run_args = argv(w);
    if let Some(build_cmd) = &p.config.checks.build {
        let build_args = cmd_argv(build_cmd);
        if let Some(first) = build_args.first() {
            let btool = tool(first);
            if btool == "cargo" {
                let run_prog = run_args.first()?;
                if tool(run_prog) == "cargo" {
                    return Some((run_args, env));
                }
                if !is_cargo_target_binary(run_prog) {
                    return None;
                }
                let mut profile_argv = build_args;
                if let Some(bin) = Path::new(run_prog).file_stem().and_then(|s| s.to_str()) {
                    env.push(("FA_RUST_WORKLOAD_BIN".to_owned(), bin.to_owned()));
                }
                if run_args.len() > 1 {
                    profile_argv.push("--".to_owned());
                    profile_argv.extend(run_args.iter().skip(1).cloned());
                }
                return Some((profile_argv, env));
            }
            if btool == "rustc" {
                let run_prog = run_args.first()?;
                if is_script_or_non_rust_runner(run_prog) {
                    return None;
                }
                let expected = rustc_output_target(&build_args)?;
                if normalize_exec_rel(run_prog) != normalize_exec_rel(&expected) {
                    return None;
                }
                let mut profile_argv = build_args;
                if run_args.len() > 1 {
                    profile_argv.push("--".to_owned());
                    profile_argv.extend(run_args.iter().skip(1).cloned());
                }
                return Some((profile_argv, env));
            }
        }
    }
    let program = args.first()?;
    let name = tool(program);
    if matches!(name.as_str(), "cargo" | "rustc") {
        return Some((args.to_vec(), env));
    }
    // Direct invocation of a prebuilt Cargo binary inside `target/` of a Cargo project.
    if r.base.join("Cargo.toml").is_file() && is_cargo_target_binary(program) {
        let candidate = if Path::new(program).is_absolute() {
            PathBuf::from(program)
        } else {
            r.base.join(program)
        };
        if candidate.is_file() {
            env.push(("FA_RUST_DIRECT_BIN".to_owned(), "1".to_owned()));
            return Some((args.to_vec(), env));
        }
    }
    None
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
    let rust_req = if r.profile_command.is_empty() {
        rust_profile_request(p, w, r, args)
    } else if matches!(name.as_str(), "cargo" | "rustc") {
        let mut env = Vec::new();
        if let Some(cache) = cargo_cache::cache_dir(&r.state, "cargo-cache-profile") {
            env.push(("FA_RUST_PROFILE_TARGET_DIR".to_owned(), cache.to_string_lossy().into_owned()));
        }
        Some((args.to_vec(), env))
    } else {
        None
    };
    let (prof_args, extra_env, label) = if let Some((r_args, r_env)) = rust_req {
        (r_args, r_env, "rust".to_owned())
    } else {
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
        ensure!(supported, "no function profiler for {name}");
        (args.to_vec(), Vec::new(), name)
    };
    ensure!(
        w.cwd.is_none() && w.env.is_empty() && w.drive.is_none(),
        "custom cwd, environment or driver uses whole-workload validation"
    );
    Events.step(&format!("Profiling with the {label} adapter"));
    let bin = std::env::current_exe()?.with_file_name(if cfg!(windows) { "fa-profiler.exe" } else { "fa-profiler" });
    let mut cmd = fa_sys::proc::Command::new(bin, &r.base);
    cmd = cmd
        .envs(p.tree_env(&r.base))
        .envs(extra_env)
        .stdin_text(serde_json::to_string(&prof_args)?)
        .timeout(w.timeout.map(|t| t.duration()).unwrap_or(Duration::from_secs(300)))
        .keep_tail(4 * 1024 * 1024);
    let out = cmd.run()?;
    ensure!(out.success(), "{}", out.failure_summary(4));
    let payload: Value = serde_json::from_str(out.stdout.trim()).context("incomplete profiler response")?;
    Ok(payload)
}

pub fn scan(p: &Project, w: &Workload, r: &Request) -> Result<Value> {
    let root = r.state.join("baseline");
    if let Some(cmd) = &p.config.checks.build {
        Events.step("Building the baseline outside the timer");
        let done = cargo_cache::run_check(
            p,
            &r.state,
            &r.base,
            cmd,
            p.config.checks.timeout.map(|s| s.duration()).unwrap_or(Duration::from_secs(600)),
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
    if let Some(prof_notes) = data.get("notes").and_then(Value::as_array) {
        for n in prof_notes {
            if let Some(text) = n.as_str() {
                notes.push(text.to_owned());
            }
        }
    }
    notes.push("Whole-workload verification compares checks, exit, output, declared files, state and timing. No per-call replay or write trace.".into());
    Ok(
        json!({"level":"workload","functions":data["functions"],"profileArgv":args,"seconds":sample.sample.wall_s,"workload":w.name,
      "command":w.run.display(),"files":0,"symbols":0,"languages":[],"probes":0,"notes":notes,"checks":context::checks(&p.config),
      "issues":[],"hot":[],"flame":[],"ports":p.config.play_enabled(fa_core::PlayKind::NativePort),
      "built":p.config.checks.build.is_some(),"tests":p.config.checks.test.is_some(),"runs":p.config.proof.runs,"gain":p.config.proof.min_gain.0}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_req(base: &Path, state: &Path) -> Request {
        Request { base: base.to_path_buf(), state: state.to_path_buf(), ..Request::default() }
    }

    #[test]
    fn cargo_build_does_not_hijack_non_rust_run_commands() {
        let dir = std::env::temp_dir().join(format!("fa-portable-p13-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("Cargo.toml"), "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n").unwrap();
        std::fs::write(dir.join("run.sh"), "#!/bin/sh\necho ok\n").unwrap();

        let state = dir.join("state");
        std::fs::create_dir_all(&state).unwrap();
        let req = mk_req(&dir, &state);

        let mut cfg = Config::default();
        cfg.checks.build = Some(Cmd::Argv(vec!["cargo".into(), "build".into(), "--release".into()]));
        let proj = Project::new(&state, cfg, Vec::new());

        for non_rust in [
            vec!["./run.sh".to_owned()],
            vec!["ruby".to_owned(), "app.rb".to_owned()],
            vec!["swift".to_owned(), "main.swift".to_owned()],
        ] {
            let w = Workload::new("adhoc", Cmd::Argv(non_rust.clone()));
            assert!(
                rust_profile_request(&proj, &w, &req, &non_rust).is_none(),
                "must not hijack non-Rust workload {non_rust:?}"
            );
        }

        // Valid Cargo target binary must still route to Rust profiler.
        let rust_bin = vec!["./target/release/demo".to_owned(), "--rounds".to_owned(), "3".to_owned()];
        let w_ok = Workload::new("adhoc", Cmd::Argv(rust_bin.clone()));
        let routed = rust_profile_request(&proj, &w_ok, &req, &rust_bin)
            .expect("target/release binary must route to Rust profiler");
        assert_eq!(routed.0, vec!["cargo", "build", "--release", "--", "--rounds", "3"]);
        assert!(routed.1.iter().any(|(k, v)| k == "FA_RUST_WORKLOAD_BIN" && v == "demo"));

        // rustc build only routes when workload matches the compiled output binary.
        let mut rcfg = Config::default();
        rcfg.checks.build = Some(Cmd::Argv(vec![
            "rustc".into(),
            "-O".into(),
            "main.rs".into(),
            "-o".into(),
            "fa-program".into(),
        ]));
        let rproj = Project::new(&state, rcfg, Vec::new());
        let w_sh = Workload::new("adhoc", Cmd::Argv(vec!["./run.sh".into()]));
        assert!(rust_profile_request(&rproj, &w_sh, &req, &["./run.sh".into()]).is_none());
        let w_bin = Workload::new("adhoc", Cmd::Argv(vec!["./fa-program".into(), "--n".into(), "5".into()]));
        assert!(
            rust_profile_request(
                &rproj,
                &w_bin,
                &req,
                &["./fa-program".into(), "--n".into(), "5".into()]
            )
            .is_some()
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
