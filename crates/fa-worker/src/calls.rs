//! Run an instrumented program only in a disposable checkout, with the same
//! supervision and build settings as the original. Never return call data
//! or the target's diagnostics on the worker's public response channel.
use super::*;
use fa_measure::run;
use fa_sys::proc::Command;
use std::{
    fs,
    io::Write,
    time::{Duration, Instant},
};

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Probe {
    mode: Mode,
    #[serde(default)]
    driver: Vec<String>,
    transport: Transport,
    prefix: Option<String>,
    /// The entry of a Blood program that holds nothing but the replay.
    entry: Option<String>,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Transport {
    Files,
    Stdio,
    Text,
    Json,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Mode {
    Record,
    Replay,
}

// Keep the original layout for existing callers. The Windows CLI shortens
// both names together so nested build artifacts still fit linker path limits.
fn probe_names(dir: &Path, base: &Path) -> bool {
    let Some(name) = dir.file_name().and_then(|v| v.to_str()) else { return false };
    match base.file_name().and_then(|v| v.to_str()) {
        Some("checkout") => name.starts_with("probe-"),
        #[cfg(windows)]
        Some("t") => name
            .strip_prefix("p-")
            .is_some_and(|suffix| suffix.len() == 6 && suffix.bytes().all(|c| c.is_ascii_alphanumeric())),
        _ => false,
    }
}

pub(super) fn execute(p: &Project, w: &Workload, r: &Request) -> Result<Value> {
    let probe = r.calls.as_ref().context("missing probe configuration")?;
    let dir = r.base.parent().context("missing probe directory")?;
    ensure!(
        dir.parent() == Some(r.state.as_path())
            && probe_names(dir, &r.base)
            && !dir.symlink_metadata()?.file_type().is_symlink()
            && !r.base.symlink_metadata()?.file_type().is_symlink(),
        "expected a private probe checkout"
    );
    let input = dir.join("input.jsonl");
    let output = dir.join("output.jsonl");
    let replay = probe.mode == Mode::Replay;
    let mode = if replay { "replay" } else { "record" };
    ensure!(probe.transport == Transport::Files || !probe.driver.is_empty(), "expected an explicit replay driver");
    if let Some(prefix) = &probe.prefix {
        ensure!(
            probe.driver.is_empty()
                && prefix.len() == 28
                && prefix.starts_with("FA_")
                && prefix.ends_with('_')
                && prefix.as_bytes()[3..27].iter().all(u8::is_ascii_hexdigit),
            "invalid inline probe"
        );
    }
    ensure!(w.drive.is_none() || !probe.driver.is_empty(), "a server needs a separate replay driver");
    let target_build = (!r.build.is_empty()).then(|| Cmd::Argv(r.build.clone()));
    // A Blood function has no effects to write a file with. While recording it prints its arguments
    // as diagnostics; the replay is a second program of the same package.
    let mut diagnostics = false;
    for cmd in [target_build.as_ref(), p.config.checks.build.as_ref()].into_iter().flatten() {
        let mut cmd = cmd.clone();
        if let Cmd::Argv(argv) = &cmd {
            let other = match &probe.entry {
                Some(entry) if replay => portable::blood_other_entry(argv, entry),
                _ if !replay && probe.prefix.is_some() => portable::blood_dev(argv),
                _ => None,
            };
            if let Some(other) = other {
                diagnostics = !replay;
                cmd = Cmd::Argv(other);
            }
        }
        Events.step("Building an isolated call probe");
        let timeout = p.config.checks.timeout.map(|t| t.duration()).unwrap_or(Duration::from_secs(300));
        let built = run::run_check(p, &r.base, &cmd, timeout, None)?;
        ensure!(!built.sample.timed_out, "probe build timed out");
        ensure!(built.ok, "probe build failed");
    }
    let driver = (!probe.driver.is_empty()).then(|| Cmd::Argv(probe.driver.clone()));
    let limit = if replay { 32 * 1024 * 1024 } else { 8 * 1024 * 1024 };
    let timeout = w.timeout.map(|t| t.duration()).unwrap_or(Duration::from_secs(120));
    let stdout = probe.transport == Transport::Stdio || probe.prefix.is_some();
    let launch = || -> Result<Command> {
        let job = run::probe_command(p, &r.base, w, driver.as_ref(), &Events)
            .map_err(|_| anyhow::anyhow!("could not prepare probe workload"))?;
        Ok(job.env("FAST_ANYTHING_MODE", mode).env_remove("FAST_ANYTHING_INPUT").env_remove("FAST_ANYTHING_OUTPUT"))
    };
    ensure!(!output.try_exists()?, "unexpected output before probe launch");
    if replay {
        let stat = input.symlink_metadata()?;
        ensure!(stat.is_file() && stat.len() <= 16 * 1024 * 1024, "invalid replay input");
        if matches!(probe.transport, Transport::Text | Transport::Json) {
            run_cases(&fs::read_to_string(input)?, probe.transport, launch, &output, timeout, limit)?;
            return Ok(json!({"ok":true}));
        }
    }
    if diagnostics && let Some(prefix) = &probe.prefix {
        let rows = diagnosed(launch()?, prefix, &dir.join("diagnostics.txt"), timeout, w.allow_failure)?;
        ensure!(!rows.is_empty(), "no call data from probe");
        fs::write(&output, rows)?;
        return Ok(json!({"ok":true}));
    }
    let mut job =
        launch()?.env("FAST_ANYTHING_OUTPUT", &output).timeout(timeout).keep_tail(if stdout { limit } else { 4096 });
    if replay {
        job = job.env("FAST_ANYTHING_INPUT", &input);
        if probe.transport == Transport::Stdio {
            job = job.stdin_text(fs::read_to_string(input)?);
        }
    }
    let result = job.run()?;
    ensure!(!result.sample.timed_out, "probe execution timed out");
    // A nonzero workload exit may be deliberate. A replay driver or an
    // instrumented replay must always finish the entire batch successfully.
    let allow_failure = w.allow_failure && !replay && driver.is_none();
    ensure!(run::exit_ok(&result.sample, allow_failure), "{mode} probe failed");
    if stdout {
        ensure!(!result.stdout_truncated, "oversized probe results");
        let mut file = fs::File::create_new(&output)?;
        if let Some(prefix) = &probe.prefix {
            for line in result.stdout.lines().filter_map(|s| s.strip_prefix(prefix)) {
                ensure!(!line.contains('\u{fffd}'), "invalid probe encoding");
                writeln!(file, "{line}")?;
            }
        } else {
            ensure!(!result.stdout.contains('\u{fffd}'), "invalid probe encoding");
            file.write_all(result.stdout.as_bytes())?;
        }
    }
    let meta = output.symlink_metadata().context("no call data from probe")?;
    ensure!(meta.is_file() && meta.len() > 0 && meta.len() <= limit as u64, "invalid or empty call data");
    Ok(json!({"ok":true}))
}

/// The calls a program reports on standard error, one line each, wherever in the line `prefix`
/// stands. It is stopped once enough of them are there: a hot function may be called for ever.
fn diagnosed(job: Command, prefix: &str, path: &Path, timeout: Duration, allow_failure: bool) -> Result<String> {
    use std::io::{BufRead, BufReader};
    const CALLS: usize = 16;
    const ROW: usize = 2 * 1024 * 1024;
    const ALL: usize = 8 * 1024 * 1024;
    let mut running = job.stderr_file(path).timeout(timeout).keep_tail(4096).spawn()?;
    let mut reader = BufReader::new(fs::File::open(path)?);
    let (mut rows, mut count, mut line) = (String::new(), 0, Vec::new());
    let mut read = || -> Result<bool> {
        // A line without its end is still being written.
        while count < CALLS && reader.read_until(b'\n', &mut line)? > 0 && line.ends_with(b"\n") {
            let text = std::str::from_utf8(&line).context("invalid probe encoding")?;
            if let Some((_, row)) = text.trim_end().split_once(prefix) {
                count += 1;
                if row.len() <= ROW && rows.len() + row.len() < ALL {
                    rows.push_str(row);
                    rows.push('\n');
                }
            }
            line.clear();
        }
        Ok(count == CALLS)
    };
    loop {
        let ended = running.wait_timeout(Duration::from_millis(20))?.is_some();
        if read()? {
            running.kill_tree();
            running.wait();
            return Ok(rows);
        }
        if ended {
            break;
        }
    }
    let result = running.wait();
    // The last lines can reach the file after the program has ended.
    read()?;
    ensure!(!result.sample.timed_out, "probe execution timed out");
    ensure!(run::exit_ok(&result.sample, allow_failure), "record probe failed");
    Ok(rows)
}

// One process per input. Only stdin varies. No input is interpolated into
// a shell command, the process list or the environment. Compare complete
// UTF-8 stdout, preserving whitespace. Bound the total wall time of a batch.
fn run_cases(
    data: &str,
    transport: Transport,
    launch: impl Fn() -> Result<Command>,
    path: &Path,
    timeout: Duration,
    limit: usize,
) -> Result<()> {
    let start = Instant::now();
    let mut file = fs::File::create_new(path)?;
    let mut bytes = 0;
    ensure!(!data.is_empty(), "expected command inputs");
    for (i, line) in data.lines().enumerate() {
        ensure!(i < 48, "too many command inputs");
        let args: Vec<Value> = serde_json::from_str(line)?;
        let input = if transport == Transport::Text {
            ensure!(args.len() == 1, "expected one text parameter");
            args[0].as_str().context("expected text")?.to_owned()
        } else {
            format!("{line}\n")
        };
        let job = launch()?;
        let left = timeout.saturating_sub(start.elapsed());
        ensure!(!left.is_zero(), "command replay timed out");
        let result = one_case(job, input, left)?;
        // A child process cannot mutate its caller's input. Keep the original
        // encoded arguments, including signed zeros, for the common comparator.
        let encoded = serde_json::to_string(&result)?;
        let row = format!("{{\"value\":{encoded},\"after\":{line}}}\n");
        bytes += row.len();
        ensure!(bytes <= limit, "oversized command results");
        file.write_all(row.as_bytes())?;
    }
    Ok(())
}

fn one_case(command: Command, input: String, timeout: Duration) -> Result<String> {
    let result = command.stdin_text(input).timeout(timeout).keep_tail(2 * 1024 * 1024).run()?;
    ensure!(!result.sample.timed_out, "command replay timed out");
    ensure!(
        result.success()
            && !result.stdout_truncated
            && !result.stdout.is_empty()
            && !result.stdout.contains('\u{fffd}'),
        "expected a successful command with bounded UTF-8 output"
    );
    Ok(result.stdout)
}

// Fast path for --inputs. Timed runs include one fresh process per supplied
// input, in file order. Only a framed digest enters stdout, logs and reports.
pub(super) fn workload() -> Result<Value> {
    let mut args = std::env::args().skip(2);
    let name = args.next().context("missing input file")?;
    let argv: Vec<_> = args.collect();
    ensure!(relative_path(&name) && !argv.is_empty(), "expected relative input file and command");
    let cwd = std::env::current_dir()?;
    let file = cwd.join(name);
    let metadata = file.symlink_metadata()?;
    ensure!(
        metadata.is_file() && metadata.len() <= 1024 * 1024 && file.canonicalize()?.starts_with(cwd.canonicalize()?),
        "invalid input file"
    );
    let text = fs::read_to_string(file)?;
    let inputs: Vec<String> = serde_json::from_str(text.trim_start_matches('\u{feff}'))?;
    ensure!((1..=16).contains(&inputs.len()), "expected one to sixteen text inputs");
    let cmd = Cmd::Argv(argv);
    let mut digest = blake3::Hasher::new();
    for input in inputs {
        let output = one_case(
            Command::from_cmd(&cmd, &cwd)
                .env_remove("FAST_ANYTHING_MODE")
                .env_remove("FAST_ANYTHING_INPUT")
                .env_remove("FAST_ANYTHING_OUTPUT"),
            input,
            Duration::from_secs(300),
        )?;
        digest.update(&(output.len() as u64).to_le_bytes());
        digest.update(output.as_bytes());
    }
    Ok(json!({"stdout":digest.finalize().to_hex().as_str()}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probe_directory_and_checkout_names_must_match() {
        let valid = |dir: &str, leaf: &str| probe_names(Path::new(dir), &Path::new(dir).join(leaf));
        assert!(valid("probe-b74zA2", "checkout"));
        assert_eq!(valid("p-b74zA2", "t"), cfg!(windows));
        assert!(!valid("probe-b74zA2", "t"));
        assert!(!valid("p-b74zA2", "checkout"));
        assert!(!valid("p-b74zA", "t"));
        assert!(!valid("p-b74zA21", "t"));
        assert!(!valid("p-b74-A2", "t"));
    }

    fn node(script: &str, dir: &Path) -> Command {
        Command::new("node", dir).args(["-e", script])
    }

    #[test]
    fn calls_are_read_from_the_diagnostics_of_a_program() {
        let dir = tempfile::tempdir().unwrap();
        let limit = Duration::from_secs(30);
        let few = "for (const i of [1, 2]) console.error('main.blood:4: FA_x_{\"args\":[' + i + ']}'); console.error('other')";
        let rows = diagnosed(node(few, dir.path()), "FA_x_", &dir.path().join("a"), limit, false).unwrap();
        assert_eq!(rows, "{\"args\":[1]}\n{\"args\":[2]}\n");
        // Never ends by itself: the first calls are enough.
        let many = "setInterval(() => console.error('FA_x_{}'), 1)";
        let rows = diagnosed(node(many, dir.path()), "FA_x_", &dir.path().join("b"), limit, false).unwrap();
        assert_eq!(rows.lines().count(), 16);
        let failed = node("console.error('FA_x_{}'); process.exit(3)", dir.path());
        assert!(diagnosed(failed, "FA_x_", &dir.path().join("c"), limit, false).is_err());
    }
}
