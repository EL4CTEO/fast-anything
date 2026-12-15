//! One clean run of a workload in a tree, a run of it under the probes, and the project's own
//! checks (build, lint, tests).
//!
//! A run goes in this order: hygiene (put back what git tracks, remove the files the workload
//! writes, run its `reset` commands), the workload, its `state` commands, then collecting what it
//! left (saved outputs, probe reports, recorded cases). A workload's standard output and error
//! always go to files in the run's folder: fast-anything may itself be speaking JSON on its own
//! output, so nothing a workload prints is ever inherited. A run that prints more than 256 MiB
//! on one stream is stopped.
//!
//! Where things happen: the workload, its `reset` commands and its `state` commands run in the
//! folder `workload.cwd` names (the tree itself when it names none), and `outputs` patterns are
//! read from that same folder, because that is where a program writes. Paths in a [`Run`]
//! (`SavedOutput::path`) are relative to the tree.
//!
//! The limit of hygiene: in a copy, the files git tracks are put back and the declared outputs
//! are removed, but any other file the workload creates stays for the next run. Such files are
//! never deleted (they may be the project's own new source files or a warmed-up cache); a run
//! reports them in [`Run::problems`] so they can be declared in `outputs`.

use crate::{exec, outputs};
use anyhow::Context as _;
use fa_core::config::{Cmd, Workload, WorkloadKind};
use fa_core::profile::RunSample;
use fa_core::protocol::{ProbeReport, ProbeSpec};
use fa_core::{Fault, Progress, Project};
use fa_sys::proc::{Command, End, Running};
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::io::{Read, Seek, SeekFrom, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// How long a workload may run when `fast.toml` does not say.
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(600);
/// How long one `state` command may run.
const STATE_TIMEOUT: Duration = Duration::from_secs(120);
/// Files up to this size are copied when outputs are saved; bigger ones are only hashed.
const SAVE_LIMIT: u64 = 64 * 1024 * 1024;
/// Most bytes one output stream of a run may grow to before the run is stopped.
const OUTPUT_CAP: u64 = 256 * 1024 * 1024;
/// How much of a `state` command's output is kept as text (the whole of it is in its file).
const STATE_TEXT: usize = 1024 * 1024;

/// What is done to a tree before a run, so that every run starts from the same place.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Hygiene {
    /// Put back the tracked files that differ from the tree's HEAD, through git.
    pub restore_tracked: bool,
    /// Remove every file that matches `workload.outputs` (patterns read from the folder the
    /// workload runs in).
    pub remove_outputs: bool,
    /// Run the workload's `reset` commands, in the folder the workload runs in.
    pub run_reset: bool,
}

impl Hygiene {
    /// For an isolated copy: everything. Tracked files are put back and declared outputs removed,
    /// but a file the workload creates and nobody declares is left (and told in
    /// [`Run::problems`]), so a run starts from the same tree only when `outputs` lists what the
    /// workload writes.
    pub fn copy() -> Hygiene {
        Hygiene { restore_tracked: true, remove_outputs: true, run_reset: true }
    }

    /// For the user's own checkout: only the `reset` commands. Their files are never touched.
    pub fn checkout() -> Hygiene {
        Hygiene { restore_tracked: false, remove_outputs: false, run_reset: true }
    }
}

impl Default for Hygiene {
    /// The careful one: [`Hygiene::checkout`].
    fn default() -> Hygiene {
        Hygiene::checkout()
    }
}

/// Everything [`run`] needs to know about one run.
#[derive(Debug, Clone)]
pub struct RunSpec<'a> {
    /// The tree to run in: an isolated copy, or the project's own checkout.
    pub tree: &'a Path,
    /// What to run.
    pub workload: &'a Workload,
    /// What is done to the tree first.
    pub hygiene: Hygiene,
    /// Extra environment for this run; it wins over the workload's own, and the probe wins over it.
    pub env: Vec<(String, String)>,
    /// Where the run writes: `stdout.txt`, `stderr.txt`, `spec.json`, the probe's files, `outputs/`.
    pub out_dir: &'a Path,
    /// Run under the probes. `root`, `out_dir` and (for servers) `stop_file` are filled in here;
    /// `exclude` too unless it is given.
    pub probe: Option<ProbeSpec>,
    /// Hash the files the workload wrote and copy them to `out_dir/outputs/`.
    pub save_outputs: bool,
    /// Run the workload's `state` commands after it.
    pub run_state: bool,
}

impl<'a> RunSpec<'a> {
    /// A plain run: no probe, no extra environment, nothing saved, no state commands.
    pub fn new(tree: &'a Path, workload: &'a Workload, hygiene: Hygiene, out_dir: &'a Path) -> RunSpec<'a> {
        RunSpec {
            tree,
            workload,
            hygiene,
            env: Vec::new(),
            out_dir,
            probe: None,
            save_outputs: false,
            run_state: false,
        }
    }
}

/// A file the workload wrote.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedOutput {
    /// Relative to the tree, forward slashes.
    pub path: String,
    /// Size in bytes.
    pub size: u64,
    /// Content hash ([`fa_sys::fs::hash_file`]).
    pub hash: String,
    /// The copy under `out_dir/outputs/`; `None` when the file was too big to copy.
    pub saved: Option<PathBuf>,
}

/// What one `state` command printed.
///
/// Compare two dumps by `hash`, never by `text`: the hash covers every byte that was printed,
/// while `text` is only for people to read (it keeps the end of a very long output and turns
/// bytes that are not UTF-8 into replacement characters).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StateDump {
    /// The command as one line.
    pub command: String,
    /// It ran and exited with code 0 (and printed no more than the limit). When it could not even
    /// start, `text` says why.
    pub ok: bool,
    /// What it printed on standard output, as text: the end of it when it is longer than 1 MiB.
    pub text: String,
    /// Content hash ([`fa_sys::fs::hash_bytes`]) of every byte it printed; empty when it never
    /// started.
    pub hash: String,
    /// How many bytes it printed.
    pub size: u64,
    /// The start of the output is not in `text`.
    pub truncated: bool,
    /// The file under `out_dir` that holds everything it printed; `None` when it never started.
    pub file: Option<PathBuf>,
}

/// What one run produced.
#[derive(Debug, Clone)]
pub struct Run {
    /// Wall time, CPU time, peak memory, exit code. For a server: the drive's wall time and the
    /// server tree's CPU and memory.
    pub sample: RunSample,
    /// Exit code 0 (or any exit code when the workload allows failure), within the time limit.
    pub ok: bool,
    /// `out_dir/stdout.txt`.
    pub stdout: PathBuf,
    /// `out_dir/stderr.txt`.
    pub stderr: PathBuf,
    /// The files the workload wrote, when asked.
    pub outputs: Vec<SavedOutput>,
    /// What the `state` commands printed, when asked.
    pub state: Vec<StateDump>,
    /// Every `probe-*.json` the probes wrote, in file name order.
    pub reports: Vec<ProbeReport>,
    /// Every `cases-*.jsonl` the probes wrote.
    pub case_files: Vec<PathBuf>,
    /// Things that went wrong without stopping the run, in plain words (a report that could not
    /// be read, a server that had to be killed).
    pub problems: Vec<String>,
}

/// Compile explicit line exclusions before running a command. No varying
/// content is inferred or dropped automatically.
pub fn stdout_filter(workload: &Workload) -> anyhow::Result<Option<regex::bytes::RegexSet>> {
    if workload.ignore_lines.is_empty() || workload.stdout == fa_core::config::StdoutMode::Ignore {
        return Ok(None);
    }
    Ok(Some(regex::bytes::RegexSet::new(&workload.ignore_lines).context("invalid ignore_lines in fast.toml")?))
}

fn stdout_digest(path: &Path, workload: &Workload) -> anyhow::Result<Option<String>> {
    if workload.stdout == fa_core::config::StdoutMode::Ignore {
        return Ok(None);
    }
    let digest = if let Some(ignore) = stdout_filter(workload)? {
        fa_sys::fs::hash_selected_lines(path, |line| !ignore.is_match(line))?
    } else {
        fa_sys::fs::hash_file(path)?
    };
    Ok(Some(digest))
}

impl Run {
    /// Digest for comparing phases without passing application output to the client.
    pub fn compared_stdout(&self, workload: &Workload) -> anyhow::Result<Option<String>> {
        stdout_digest(&self.stdout, workload)
    }

    /// The end of what the run printed (standard error first), for messages.
    pub fn output_end(&self, lines: usize) -> String {
        exec::output_end(&self.stdout, &self.stderr, lines)
    }
}

/// The waits a server run uses; tests shorten them.
#[derive(Debug, Clone, Copy)]
struct Limits {
    /// Longest to wait for a server to be ready.
    ready_wait: Duration,
    /// How long a server with no ready signal is watched before it counts as ready.
    settle: Duration,
    /// How long a probed server gets to end by itself once asked to.
    stop_wait: Duration,
    /// Most bytes one output stream may grow to before the run is stopped.
    output_cap: u64,
}

impl Default for Limits {
    fn default() -> Limits {
        Limits {
            ready_wait: Duration::from_secs(60),
            settle: Duration::from_secs(2),
            stop_wait: Duration::from_secs(10),
            output_cap: OUTPUT_CAP,
        }
    }
}

/// Runs one workload in a tree, as the module documentation says.
///
/// Faults: `reset-failed` (a reset command failed), `bad-cwd` (the workload's folder is not inside
/// the tree), `server-not-ready` (a server never became ready, or ended first),
/// `ready-url-unsupported`, `bad-ready-url` and `bad-ready-line` (the ready setting cannot be
/// used). A workload that fails, runs out of time or is stopped for printing too much is not an
/// error here: it is a [`Run`] with `ok: false`.
pub fn run(project: &Project, spec: &RunSpec<'_>, progress: &dyn Progress) -> anyhow::Result<Run> {
    run_with(project, spec, progress, &Limits::default())
}

fn run_with(project: &Project, spec: &RunSpec<'_>, progress: &dyn Progress, limits: &Limits) -> anyhow::Result<Run> {
    let workload = spec.workload;
    let out_dir =
        std::path::absolute(spec.out_dir).with_context(|| format!("could not resolve {}", spec.out_dir.display()))?;
    let tree = std::path::absolute(spec.tree).with_context(|| format!("could not resolve {}", spec.tree.display()))?;
    std::fs::create_dir_all(&out_dir).with_context(|| format!("could not create {}", out_dir.display()))?;
    clear_stale(&out_dir)?;
    progress.step(&format!("running {}", workload.name));

    let mut problems: Vec<String> = Vec::new();
    // Inherited, then the hermetic defaults, then the adapters' tree variables, then the
    // workload's own, then this run's; the probe's come last. Later wins.
    let mut plain_env = crate::copies::env(project, &tree);
    plain_env.extend(workload.env.iter().map(|(k, v)| (k.clone(), v.clone())));
    plain_env.extend(spec.env.iter().cloned());
    let timeout = workload.timeout.map_or(DEFAULT_TIMEOUT, |s| s.duration());
    let links = project.links();
    let skip = skip_folders(&links);
    let (cwd, base) = workload_cwd(&tree, workload)?;

    prepare(&tree, &cwd, workload, spec.hygiene, &plain_env, &skip, timeout, &mut problems, progress)?;
    // In a copy, what the workload leaves that nothing cleans up is told to the caller.
    let untracked_before = if spec.hygiene.restore_tracked { untracked_files(&tree, &skip) } else { None };

    let mut main_env = plain_env.clone();
    if let Some(probe) = &spec.probe {
        let server = workload.kind == WorkloadKind::Server;
        main_env.extend(write_probe(project, &tree, probe, &out_dir, server)?);
    }
    let stdout = out_dir.join("stdout.txt");
    let stderr = out_dir.join("stderr.txt");
    let probed = spec.probe.is_some();

    let (sample, ok) = if workload.kind == WorkloadKind::Server {
        let setup = ServerSetup {
            workload,
            cwd: &cwd,
            plain_env: &plain_env,
            main_env: &main_env,
            out_dir: &out_dir,
            timeout,
            probed,
            limits,
        };
        run_server(&setup, &mut problems, progress)?
    } else {
        let running = exec::command(&workload.run, &cwd, &main_env)
            .timeout(timeout)
            .keep_tail(64 * 1024)
            .stdout_file(&stdout)
            .stderr_file(&stderr)
            .spawn()?;
        let flood = Flood { files: vec![stdout.clone(), stderr.clone()], cap: limits.output_cap };
        let done = supervise(running, &flood, "the workload", &mut problems);
        if done.sample.timed_out {
            problems.push(format!(
                "the workload ran out of time after {} and was stopped",
                fa_core::Seconds(done.sample.wall_s).human()
            ));
        }
        let ok = exit_ok(&done.sample, workload.allow_failure);
        (done.sample, ok)
    };

    let mut state = Vec::new();
    if spec.run_state {
        for (n, cmd) in workload.state.iter().enumerate() {
            progress.detail(&format!("reading the state: {}", cmd.display()));
            let file = out_dir.join(format!("state-{}.txt", n + 1));
            state.push(state_dump(cmd, &cwd, &plain_env, &file, limits.output_cap, &mut problems));
        }
    }
    let outputs = if spec.save_outputs {
        save_outputs(&tree, &base, workload, &skip, &out_dir, &mut problems)
    } else {
        Vec::new()
    };
    if let Some(before) = untracked_before {
        report_leftovers(&tree, &base, workload, &skip, &before, &mut problems);
    }
    let (reports, case_files) =
        if probed { read_probe_files(&out_dir, &mut problems)? } else { (Vec::new(), Vec::new()) };

    Ok(Run { sample, ok, stdout, stderr, outputs, state, reports, case_files, problems })
}

/// The folder a workload runs in (the tree, or a folder of it that `cwd` names) and that folder
/// relative to the tree (empty for the tree itself).
fn workload_cwd(tree: &Path, workload: &Workload) -> anyhow::Result<(PathBuf, String)> {
    let Some(dir) = workload.cwd.as_deref().map(str::trim).filter(|d| !d.is_empty() && *d != ".") else {
        return Ok((tree.to_path_buf(), String::new()));
    };
    match exec::safe_relative(dir) {
        Some(rel) => Ok((tree.join(&rel), rel)),
        None => Err(Fault::usage(
            "bad-cwd",
            format!("the folder `{dir}` of workload `{}` is not inside the project", workload.name),
        )
        .hint("write `cwd` as a folder inside the project, for example  cwd = \"backend\"")
        .into()),
    }
}

/// The output files of one run, watched while it goes: past `cap` bytes on one of them the run is
/// stopped, so a program that prints without end cannot fill the disk.
struct Flood {
    files: Vec<PathBuf>,
    cap: u64,
}

impl Flood {
    /// A watched file that has grown past the cap.
    fn over(&self) -> Option<&Path> {
        self.files.iter().find(|f| std::fs::metadata(f).is_ok_and(|m| m.len() > self.cap)).map(PathBuf::as_path)
    }
}

/// Waits for a running program, stopping it (and everything it started) when one of the files
/// being watched grows past the cap. The stop is told in `problems`.
fn supervise(mut running: Running, flood: &Flood, what: &str, problems: &mut Vec<String>) -> fa_sys::proc::Completed {
    // A fast disk takes a gigabyte a second: a short look-again time keeps the overshoot small.
    while let Ok(None) = running.wait_timeout(Duration::from_millis(50)) {
        if let Some(file) = flood.over() {
            let name = file.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            problems.push(format!(
                "{what} printed more than {} MiB to {name}, so it was stopped",
                flood.cap / (1024 * 1024)
            ));
            running.kill_tree();
            break;
        }
    }
    running.wait()
}

/// Exit code 0, or any exit code when failure is allowed; never after a timeout or a signal.
fn exit_ok(sample: &RunSample, allow_failure: bool) -> bool {
    !sample.timed_out
        && match sample.exit_code {
            Some(0) => true,
            Some(_) => allow_failure,
            None => false,
        }
}

/// One run thrown away: caches fill, a JIT warms up. A workload that fails here is not an error
/// (the runs that count will say so); a reset that cannot run is.
pub fn warm(project: &Project, tree: &Path, workload: &Workload, hygiene: Hygiene) -> anyhow::Result<()> {
    let dir = scratch_dir("warm");
    let spec = RunSpec::new(tree, workload, hygiene, &dir);
    let result = run(project, &spec, &fa_core::NoProgress);
    let _ = fa_sys::fs::remove_dir_all(&dir);
    result.map(|_| ())
}

/// A folder name under the system's temporary folder, for output nobody keeps.
fn scratch_dir(what: &str) -> PathBuf {
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    std::env::temp_dir().join(format!("fast-anything-{what}-{}-{}-{n}", std::process::id(), fa_core::now_ms()))
}

/// The fault for a workload that did not run clean: its exit code, the end of what it printed and
/// what to do first.
pub(crate) fn workload_failed(run: &Run, workload: &Workload) -> Fault {
    let how = if run.sample.timed_out {
        format!("ran out of time after {}", fa_core::Seconds(run.sample.wall_s).human())
    } else {
        match run.sample.exit_code {
            Some(code) => format!("failed with exit code {code}"),
            None => "was stopped before it finished".to_string(),
        }
    };
    let end = run.output_end(12);
    let end = if end.is_empty() { "it printed nothing".to_string() } else { end };
    let extra = run.problems.first().map(|p| format!(" ({p})")).unwrap_or_default();
    Fault::new("workload-failed", format!("the workload `{}` {how}{extra}: {end}", workload.name))
        .hint(format!("run  {}  by hand first, and fix what it reports", workload.run.display()))
}

// ---------------------------------------------------------------------------------- checks

/// What running one of the project's own checks gave.
#[derive(Debug, Clone, PartialEq)]
pub struct CheckRun {
    /// Exit code 0, within the time limit.
    pub ok: bool,
    /// Empty when the check passed. Otherwise the end of its output: what a person needs to see.
    pub summary: String,
    /// Wall time, CPU time, peak memory and exit code of the check.
    pub sample: RunSample,
}

/// Runs a build, lint, type-check or test command in `tree` with the workload environment plus
/// `CI=1`, standard input closed. `probe` (a spec and the folder the probe writes into) records
/// the calls made while a test suite runs. A check that cannot even start is an error, never a
/// pass.
pub fn run_check(
    project: &Project,
    tree: &Path,
    cmd: &Cmd,
    timeout: Duration,
    probe: Option<(&ProbeSpec, &Path)>,
) -> anyhow::Result<CheckRun> {
    run_check_with_env(project, tree, cmd, timeout, &[], probe)
}

/// Like [`run_check`], with additional environment variables applied after `CI=1`.
pub fn run_check_with_env(
    project: &Project,
    tree: &Path,
    cmd: &Cmd,
    timeout: Duration,
    extra_env: &[(String, String)],
    probe: Option<(&ProbeSpec, &Path)>,
) -> anyhow::Result<CheckRun> {
    let tree = std::path::absolute(tree).with_context(|| format!("could not resolve {}", tree.display()))?;
    let mut env = crate::copies::env(project, &tree);
    env.push(("CI".to_string(), "1".to_string()));
    env.extend(extra_env.iter().cloned());
    if let Some((spec, out_dir)) = probe {
        let out_dir =
            std::path::absolute(out_dir).with_context(|| format!("could not resolve {}", out_dir.display()))?;
        std::fs::create_dir_all(&out_dir).with_context(|| format!("could not create {}", out_dir.display()))?;
        clear_stale(&out_dir)?;
        env.extend(write_probe(project, &tree, spec, &out_dir, false)?);
    }
    let done = exec::command(cmd, &tree, &env).timeout(timeout).run()?;
    let ok = done.success();
    let summary = if ok {
        String::new()
    } else if done.sample.timed_out {
        let first =
            format!("it ran out of time after {} and was stopped", fa_core::Seconds(done.sample.wall_s).human());
        let tail = done.failure_summary(30);
        if tail.starts_with("it ran out of time") { first } else { format!("{first}\n{tail}") }
    } else {
        done.failure_summary(30)
    };
    Ok(CheckRun { ok, summary, sample: done.sample })
}

// ---------------------------------------------------------------------------------- hygiene

/// Does to a tree what `hygiene` says, before something is run in it: the same steps a run of
/// `workload` begins with. Returns what could not be done cleanly, in plain words.
pub(crate) fn tidy(
    project: &Project,
    tree: &Path,
    workload: &Workload,
    hygiene: Hygiene,
    progress: &dyn Progress,
) -> anyhow::Result<Vec<String>> {
    let tree = std::path::absolute(tree).with_context(|| format!("could not resolve {}", tree.display()))?;
    let mut env = crate::copies::env(project, &tree);
    env.extend(workload.env.iter().map(|(k, v)| (k.clone(), v.clone())));
    let (cwd, _) = workload_cwd(&tree, workload)?;
    let timeout = workload.timeout.map_or(DEFAULT_TIMEOUT, |s| s.duration());
    let mut problems = Vec::new();
    let skip = skip_folders(&project.links());
    prepare(&tree, &cwd, workload, hygiene, &env, &skip, timeout, &mut problems, progress)?;
    Ok(problems)
}

#[allow(clippy::too_many_arguments, reason = "one private helper that keeps run_with readable")]
fn prepare(
    tree: &Path,
    cwd: &Path,
    workload: &Workload,
    hygiene: Hygiene,
    env: &[(String, String)],
    skip: &[String],
    timeout: Duration,
    problems: &mut Vec<String>,
    progress: &dyn Progress,
) -> anyhow::Result<()> {
    if hygiene.restore_tracked {
        let restored = restore_tracked(tree)?;
        if restored > 0 {
            progress.detail(&format!("put back {restored} file(s) that git tracks"));
        }
    }
    if hygiene.remove_outputs && !workload.outputs.is_empty() {
        let base = rel_to(tree, cwd);
        for found in outputs::find(tree, &base, &workload.outputs, skip, problems).files {
            if found.through_link {
                problems.push(format!("{} is inside a linked folder, so it was not removed", found.rel));
                continue;
            }
            fa_sys::fs::remove_dir_all(&tree.join(&found.rel))?;
        }
    }
    if hygiene.run_reset {
        for cmd in &workload.reset {
            progress.detail(&format!("resetting: {}", cmd.display()));
            let done = exec::command(cmd, cwd, env).timeout(timeout).run()?;
            if !done.success() {
                return Err(Fault::new(
                    "reset-failed",
                    format!("the reset command `{}` failed: {}", cmd.display(), done.failure_summary(12)),
                )
                .hint("run it by hand in the folder the workload runs in, or fix `reset` in this workload in fast.toml")
                .into());
            }
        }
    }
    Ok(())
}

/// `dir` relative to `tree`, with forward slashes; empty when it is the tree.
fn rel_to(tree: &Path, dir: &Path) -> String {
    dir.strip_prefix(tree).map(|p| p.to_string_lossy().replace('\\', "/")).unwrap_or_default()
}

fn skip_folders(links: &[String]) -> Vec<String> {
    links.iter().filter_map(|l| exec::safe_relative(l)).collect()
}

/// A git command for `tree` that cannot be steered by the caller's environment.
fn git_in(tree: &Path) -> anyhow::Result<impl Fn(&[&str]) -> Command + use<>> {
    let git = fa_sys::proc::which("git").ok_or_else(|| {
        Fault::new("git-missing", "git is not installed, or not on your PATH")
            .hint("install git from https://git-scm.com and open a new terminal")
    })?;
    let tree = tree.to_path_buf();
    Ok(move |args: &[&str]| {
        Command::new(&git, &tree)
            .args(["-c", "core.quotepath=off", "-c", "core.longpaths=true", "-c", "gc.auto=0"])
            .args(args)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_OPTIONAL_LOCKS", "0")
            .env("LC_ALL", "C")
            .keep_tail(usize::MAX)
    })
}

/// Puts back every tracked file of `tree` (and below it) that differs from the tree's HEAD, in the
/// working folder and the index: the deleted ones, the staged ones, and the ones whose bytes were
/// rewritten with other line endings. Untracked files are left alone. Returns how many.
///
/// The list comes from what git sees by file stat (`diff-files`) and by the index (`diff-index`),
/// not from `git diff`: that one reads files through the line-ending rules and says nothing when
/// only the line endings changed. A file that was only touched is put back too, which is harmless.
fn restore_tracked(tree: &Path) -> anyhow::Result<usize> {
    let git = git_in(tree)?;
    let mut names: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    for args in [
        ["diff-files", "--name-only", "-z", "--no-renames", "--relative"].as_slice(),
        ["diff-index", "--cached", "--name-only", "-z", "--no-renames", "--relative", "HEAD"].as_slice(),
    ] {
        let listed = git(args).run()?;
        if !listed.success() {
            anyhow::bail!("git could not list the changed files in {}: {}", tree.display(), listed.failure_summary(6));
        }
        names.extend(listed.stdout.split('\0').filter(|n| !n.is_empty()).map(str::to_string));
    }
    if names.is_empty() {
        return Ok(0);
    }
    let all: Vec<&str> = names.iter().map(String::as_str).collect();
    let restored =
        git(&["restore", "--source=HEAD", "--staged", "--worktree", "--pathspec-from-file=-", "--pathspec-file-nul"])
            .env("GIT_LITERAL_PATHSPECS", "1")
            .stdin_text(all.join("\0"))
            .run()?;
    if !restored.success() {
        anyhow::bail!("git could not put back the files in {}: {}", tree.display(), restored.failure_summary(6));
    }
    Ok(names.len())
}

/// Every file of `tree` that git does not track and that is not under a link (the files of `skip`
/// are links), by path relative to the tree. `None` when git cannot say.
fn untracked_files(tree: &Path, skip: &[String]) -> Option<std::collections::BTreeSet<String>> {
    let git = git_in(tree).ok()?;
    let listed = git(&["ls-files", "-z"]).run().ok()?;
    if !listed.success() {
        return None;
    }
    let tracked: std::collections::HashSet<&str> = listed.stdout.split('\0').filter(|n| !n.is_empty()).collect();
    let mut skipped: Vec<String> = skip.to_vec();
    skipped.push(".fast-task".to_string());
    let mut files = std::collections::BTreeSet::new();
    outputs::walk(tree, "", &skipped, &mut |rel| {
        if !tracked.contains(rel) {
            files.insert(rel.to_string());
        }
    });
    Some(files)
}

/// Of `files` (relative to the tree), those that the ignore rules inside the tree cover. The user's
/// global ignore file is left out, so only what the project itself says counts. Empty when git
/// cannot say: an unknown file is then still told.
fn ignored_by_project(tree: &Path, files: &[&String]) -> std::collections::BTreeSet<String> {
    let mut ignored = std::collections::BTreeSet::new();
    if files.is_empty() {
        return ignored;
    }
    let Ok(git) = git_in(tree) else { return ignored };
    let names: Vec<&str> = files.iter().map(|f| f.as_str()).collect();
    // exit code 1 only means "none of them"; whatever it prints is the answer
    if let Ok(listed) =
        git(&["-c", "core.excludesFile=", "check-ignore", "-z", "--stdin"]).stdin_text(names.join("\0")).run()
    {
        ignored.extend(listed.stdout.split('\0').filter(|n| !n.is_empty()).map(str::to_string));
    }
    ignored
}

/// Tells in `problems` which files the run left that git does not track, that were not there
/// before it, that the project's ignore rules do not cover and that `outputs` does not declare:
/// nothing removes them before the next run.
fn report_leftovers(
    tree: &Path,
    base: &str,
    workload: &Workload,
    skip: &[String],
    before: &std::collections::BTreeSet<String>,
    problems: &mut Vec<String>,
) {
    let Some(after) = untracked_files(tree, skip) else { return };
    let declared: std::collections::BTreeSet<String> =
        outputs::find(tree, base, &workload.outputs, skip, &mut Vec::new()).files.into_iter().map(|f| f.rel).collect();
    let fresh: Vec<&String> = after.iter().filter(|f| !before.contains(*f) && !declared.contains(*f)).collect();
    // A build tool's folders and caches (`.gradle`, `build`, `obj`) are named by the project's own
    // ignore rules: the project already says they are not its results.
    let ignored = ignored_by_project(tree, &fresh);
    let fresh: Vec<&String> = fresh.into_iter().filter(|f| !ignored.contains(*f)).collect();
    if fresh.is_empty() {
        return;
    }
    let shown: Vec<&str> = fresh.iter().take(5).map(|f| f.as_str()).collect();
    let more =
        if fresh.len() > shown.len() { format!(" and {} more", fresh.len() - shown.len()) } else { String::new() };
    problems.push(format!(
        "the workload left {} file(s) that git does not track and `outputs` does not list ({}{more}); \
         they stay for the next run, so a later run may not start from the same tree: list results in `outputs`, \
         and name build folders in the project's .gitignore",
        fresh.len(),
        shown.join(", ")
    ));
}

/// Removes what an earlier run left in `out_dir`, so nothing stale is read as this run's.
fn clear_stale(out_dir: &Path) -> anyhow::Result<()> {
    let entries = std::fs::read_dir(out_dir).with_context(|| format!("could not read {}", out_dir.display()))?;
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let stale = (name.starts_with("probe-") && name.ends_with(".json"))
            || (name.starts_with("cases-") && name.ends_with(".jsonl"))
            || (name.starts_with("state-") && name.ends_with(".txt"))
            || ["stop", "spec.json", "drive-stdout.txt", "drive-stderr.txt"].contains(&name.as_str());
        if stale {
            fa_sys::fs::remove_dir_all(&entry.path())?;
        }
    }
    fa_sys::fs::remove_dir_all(&out_dir.join("outputs"))?;
    Ok(())
}

// ---------------------------------------------------------------------------------- probe

/// Writes the probe's spec into `out_dir/spec.json` and returns the environment that makes the
/// processes of the project load the probes.
fn write_probe(
    project: &Project,
    tree: &Path,
    probe: &ProbeSpec,
    out_dir: &Path,
    server: bool,
) -> anyhow::Result<Vec<(String, String)>> {
    let mut spec = probe.clone();
    spec.root = tree.to_string_lossy().into_owned();
    spec.out_dir = out_dir.to_string_lossy().into_owned();
    if spec.exclude.is_empty() {
        spec.exclude = project.exclude();
    }
    if server {
        spec.stop_file = Some(out_dir.join("stop").to_string_lossy().into_owned());
    }
    let file = out_dir.join("spec.json");
    fa_sys::fs::write_atomic(&file, &serde_json::to_vec_pretty(&spec)?)?;
    project.probe_env(&file)
}

/// Reads every `probe-*.json` (one that cannot be read becomes a problem) and lists every
/// `cases-*.jsonl`.
fn read_probe_files(out_dir: &Path, problems: &mut Vec<String>) -> anyhow::Result<(Vec<ProbeReport>, Vec<PathBuf>)> {
    let mut names: Vec<String> = std::fs::read_dir(out_dir)
        .with_context(|| format!("could not read {}", out_dir.display()))?
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    let mut reports = Vec::new();
    let mut cases = Vec::new();
    for name in names {
        if name.starts_with("probe-") && name.ends_with(".json") {
            let path = out_dir.join(&name);
            let parsed = std::fs::read(&path)
                .map_err(|e| e.to_string())
                .and_then(|bytes| serde_json::from_slice::<ProbeReport>(&bytes).map_err(|e| e.to_string()));
            match parsed {
                Ok(report) => reports.push(report),
                Err(why) => problems.push(format!("the probe report {name} could not be read: {why}")),
            }
        } else if name.starts_with("cases-") && name.ends_with(".jsonl") {
            cases.push(out_dir.join(name));
        }
    }
    Ok((reports, cases))
}

// ---------------------------------------------------------------------------------- state, outputs

/// Runs one `state` command. Everything it prints goes to `file` and is hashed from there, so two
/// dumps that differ anywhere (also past the part kept as text, or in bytes that are not text)
/// have two hashes.
fn state_dump(
    cmd: &Cmd,
    cwd: &Path,
    env: &[(String, String)],
    file: &Path,
    cap: u64,
    problems: &mut Vec<String>,
) -> StateDump {
    let command = cmd.display();
    let failed = |text: String| StateDump {
        command: command.clone(),
        ok: false,
        text,
        hash: String::new(),
        size: 0,
        truncated: false,
        file: None,
    };
    let running =
        match exec::command(cmd, cwd, env).timeout(STATE_TIMEOUT).keep_tail(STATE_TEXT).stdout_file(file).spawn() {
            Ok(running) => running,
            Err(error) => return failed(format!("could not run it: {error:#}")),
        };
    let flood = Flood { files: vec![file.to_path_buf()], cap };
    let mut stopped = Vec::new();
    let done = supervise(running, &flood, &format!("the state command `{command}`"), &mut stopped);
    let flooded = !stopped.is_empty();
    problems.extend(stopped);
    let (hash, size) = match (fa_sys::fs::hash_file(file), std::fs::metadata(file)) {
        (Ok(hash), Ok(meta)) => (hash, meta.len()),
        _ => {
            problems.push(format!("could not read back what the state command `{command}` printed"));
            return failed(format!("could not read what it printed: {}", done.failure_summary(6)));
        }
    };
    let ok = done.success() && !flooded;
    let text = if ok {
        done.stdout.clone()
    } else {
        let why = if flooded { "it printed too much and was stopped".to_string() } else { done.failure_summary(6) };
        format!("{}\n{why}", done.stdout).trim().to_string()
    };
    StateDump { command, ok, text, hash, size, truncated: done.stdout_truncated, file: Some(file.to_path_buf()) }
}

fn save_outputs(
    tree: &Path,
    base: &str,
    workload: &Workload,
    skip: &[String],
    out_dir: &Path,
    problems: &mut Vec<String>,
) -> Vec<SavedOutput> {
    let matches = outputs::find(tree, base, &workload.outputs, skip, problems);
    let place = if base.is_empty() { String::new() } else { format!(" in `{base}`, the folder it runs in") };
    for pattern in &matches.unmatched {
        problems.push(format!("the output pattern `{pattern}` matched no file after the run{place}"));
    }
    let mut saved = Vec::new();
    for found in matches.files {
        let path = tree.join(&found.rel);
        let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        let hash = match fa_sys::fs::hash_file(&path) {
            Ok(hash) => hash,
            Err(error) => {
                problems.push(format!("could not read the output {}: {error:#}", found.rel));
                continue;
            }
        };
        let copy = if size <= SAVE_LIMIT {
            let dest = out_dir.join("outputs").join(&found.rel);
            match fa_sys::fs::copy_file(&path, &dest) {
                Ok(()) => Some(dest),
                Err(error) => {
                    problems.push(format!("could not keep a copy of the output {}: {error:#}", found.rel));
                    None
                }
            }
        } else {
            None
        };
        saved.push(SavedOutput { path: found.rel, size, hash, saved: copy });
    }
    saved
}

// ---------------------------------------------------------------------------------- servers

/// What a server run needs.
struct ServerSetup<'a> {
    workload: &'a Workload,
    cwd: &'a Path,
    /// The environment without the probe: for the drive command.
    plain_env: &'a [(String, String)],
    /// The environment of the server itself: the probe included.
    main_env: &'a [(String, String)],
    out_dir: &'a Path,
    timeout: Duration,
    probed: bool,
    limits: &'a Limits,
}

/// Starts the server, waits until it is ready, drives it (or waits), stops it. Returns the sample
/// (the drive's wall time, the server tree's CPU and memory) and whether everything went as
/// planned.
fn run_server(
    setup: &ServerSetup<'_>,
    problems: &mut Vec<String>,
    progress: &dyn Progress,
) -> anyhow::Result<(RunSample, bool)> {
    let workload = setup.workload;
    let out_dir = setup.out_dir;
    // The ready setting is checked before anything is started.
    let url = workload.ready.as_deref().map(parse_ready_url).transpose()?;
    let line = workload
        .ready_line
        .as_deref()
        .map(|text| {
            Regex::new(text).map_err(|e| {
                Fault::usage("bad-ready-line", format!("`ready_line` is not a valid pattern: {e}"))
                    .hint("write a regular expression for a line the server prints when it is ready")
            })
        })
        .transpose()?;

    let stdout = out_dir.join("stdout.txt");
    let stderr = out_dir.join("stderr.txt");
    let (drive_out, drive_err) = (out_dir.join("drive-stdout.txt"), out_dir.join("drive-stderr.txt"));
    let flood = Flood {
        files: vec![stdout.clone(), stderr.clone(), drive_out.clone(), drive_err.clone()],
        cap: setup.limits.output_cap,
    };
    let started = Instant::now();
    let mut running = exec::command(&workload.run, setup.cwd, setup.main_env)
        .timeout(setup.timeout)
        .keep_tail(64 * 1024)
        .stdout_file(&stdout)
        .stderr_file(&stderr)
        .spawn()?;

    progress.detail("waiting for the server to be ready");
    if let Err(fault) = wait_ready(&mut running, url.as_ref(), line.as_ref(), [&stdout, &stderr], setup.limits, &flood)
    {
        running.kill_tree();
        drop(running.wait());
        return Err(fault.into());
    }

    // The work: a drive command, or just time.
    let (wall_s, exit_code, drive_timed_out, drive_ok) = if let Some(drive) = &workload.drive {
        progress.detail(&format!("driving it: {}", drive.display()));
        let left = setup.timeout.saturating_sub(started.elapsed()).max(Duration::from_secs(1));
        let driving = exec::command(drive, setup.cwd, setup.plain_env)
            .timeout(left)
            .keep_tail(64 * 1024)
            .stdout_file(&drive_out)
            .stderr_file(&drive_err)
            .spawn()?;
        let done = supervise(driving, &flood, "the server run", problems);
        let ok = exit_ok(&done.sample, workload.allow_failure);
        if done.sample.timed_out {
            problems.push("the drive command ran out of time and was stopped".to_string());
        } else if !ok {
            let why = exec::output_end(&drive_out, &drive_err, 6);
            problems.push(format!("the drive command failed: {why}"));
        }
        (done.sample.wall_s, done.sample.exit_code, done.sample.timed_out, ok)
    } else {
        let wait = workload.duration.map_or(Duration::from_secs(1), |d| d.duration());
        let from = Instant::now();
        while from.elapsed() < wait && running.try_wait()?.is_none() && flood.over().is_none() {
            std::thread::sleep(Duration::from_millis(25));
        }
        if flood.over().is_some() {
            problems.push("the server printed too much, so it was stopped".to_string());
        }
        (from.elapsed().as_secs_f64(), Some(0), false, true)
    };

    // It must still be there: a server that died during the run did not do the work.
    let died_early = running.try_wait()?.is_some();
    if died_early {
        problems.push("the server stopped by itself during the run".to_string());
    } else if setup.probed {
        // The stop file makes every process of the server write its report and end.
        let stop = out_dir.join("stop");
        std::fs::write(&stop, b"stop").with_context(|| format!("could not create {}", stop.display()))?;
        if running.wait_timeout(setup.limits.stop_wait)?.is_none() {
            problems.push("the server did not end when it was asked to, so it was stopped".to_string());
            running.kill_tree();
        }
    } else {
        running.kill_tree();
    }
    let done = running.wait();
    if done.sample.timed_out {
        problems.push("the server ran out of time and was stopped".to_string());
    }
    let ok = !died_early && drive_ok && !drive_timed_out && !done.sample.timed_out && flood.over().is_none();
    let sample = RunSample {
        wall_s,
        cpu_s: done.sample.cpu_s,
        peak_rss_bytes: done.sample.peak_rss_bytes,
        exit_code,
        timed_out: drive_timed_out || done.sample.timed_out,
    };
    Ok((sample, ok))
}

/// Waits until every ready signal that is set has come; with none set, until the server has
/// stayed up for a moment.
fn wait_ready(
    running: &mut Running,
    url: Option<&ReadyUrl>,
    line: Option<&Regex>,
    logs: [&Path; 2],
    limits: &Limits,
    flood: &Flood,
) -> Result<(), Fault> {
    let began = Instant::now();
    let mut watch = LogWatch::new(logs);
    let mut line_seen = line.is_none();
    let mut url_seen = url.is_none();
    let settle_only = url.is_none() && line.is_none();
    let mut last_try: Option<Instant> = None;
    loop {
        match running.try_wait() {
            Ok(Some(end)) => {
                return Err(not_ready(&format!("the server stopped before it was ready ({})", end_text(end)), logs));
            }
            Ok(None) => {}
            Err(error) => {
                return Err(Fault::new("server-not-ready", format!("could not watch the server: {error:#}")));
            }
        }
        if flood.over().is_some() {
            return Err(not_ready("the server printed far too much before it was ready", logs));
        }
        if let Some(re) = line
            && !line_seen
        {
            line_seen = watch.matches(re);
        }
        if let Some(url) = url
            && !url_seen
            && last_try.is_none_or(|t| t.elapsed() >= Duration::from_millis(100))
        {
            last_try = Some(Instant::now());
            url_seen = answers(url);
        }
        if (settle_only && began.elapsed() >= limits.settle) || (!settle_only && line_seen && url_seen) {
            return Ok(());
        }
        if !settle_only && began.elapsed() >= limits.ready_wait {
            let what = match (url, line) {
                (Some(_), Some(_)) => "answer on its ready URL and print its ready line",
                (Some(_), None) => "answer on its ready URL",
                _ => "print its ready line",
            };
            let waited = fa_core::Seconds(limits.ready_wait.as_secs_f64()).human();
            return Err(not_ready(&format!("the server did not {what} within {waited}"), logs));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn not_ready(why: &str, logs: [&Path; 2]) -> Fault {
    let end = exec::output_end(logs[0], logs[1], 12);
    let end = if end.is_empty() { "it printed nothing".to_string() } else { end };
    Fault::new("server-not-ready", format!("{why}: {end}")).hint(
        "start the server by hand and see what it says; check `ready` or `ready_line` for this workload in fast.toml",
    )
}

fn end_text(end: End) -> String {
    match end {
        End::Exited(code) => format!("it exited with code {code}"),
        End::Signaled(signal) => format!("it was stopped by signal {signal}"),
        End::TimedOut => "it ran out of time".to_string(),
        End::Killed => "it was killed".to_string(),
    }
}

/// Reads what the server prints, a little at a time, from the files its output goes to.
#[derive(Debug)]
struct LogWatch {
    /// Per stream: the file, how far it has been read, and the last line that has no end yet.
    streams: Vec<(PathBuf, u64, Vec<u8>)>,
}

impl LogWatch {
    fn new(paths: [&Path; 2]) -> LogWatch {
        LogWatch { streams: paths.iter().map(|p| (p.to_path_buf(), 0, Vec::new())).collect() }
    }

    /// Reads what is new and tells whether any line (also a half-written one) matches `re`.
    fn matches(&mut self, re: &Regex) -> bool {
        let mut hit = false;
        for (path, offset, pending) in &mut self.streams {
            let Ok(mut file) = std::fs::File::open(&*path) else { continue };
            if file.seek(SeekFrom::Start(*offset)).is_err() {
                continue;
            }
            let mut fresh = Vec::new();
            if file.read_to_end(&mut fresh).is_err() {
                continue;
            }
            *offset += fresh.len() as u64;
            pending.extend_from_slice(&fresh);
            let complete = pending.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1);
            let text = String::from_utf8_lossy(&pending[..complete]).into_owned();
            hit |= text.lines().any(|l| re.is_match(l.trim_end_matches('\r')));
            pending.drain(..complete);
            hit |= !pending.is_empty() && re.is_match(&String::from_utf8_lossy(pending));
        }
        hit
    }
}

/// Where a ready URL points.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ReadyUrl {
    host: String,
    port: u16,
    /// Path and query, starting with `/`.
    path: String,
    /// What goes in the `Host:` header.
    host_header: String,
}

fn parse_ready_url(url: &str) -> Result<ReadyUrl, Fault> {
    let text = url.trim();
    let lower = text.to_ascii_lowercase();
    if !lower.starts_with("http://") {
        let fault = if lower.starts_with("https://") {
            Fault::usage(
                "ready-url-unsupported",
                format!("the ready URL `{url}` uses https, which is not supported here"),
            )
        } else {
            Fault::usage("ready-url-unsupported", format!("the ready URL `{url}` must start with http://"))
        };
        return Err(fault.hint("use `ready_line` instead: a line the server prints when it is ready"));
    }
    let rest = &text["http://".len()..];
    let bad = || {
        Fault::usage("bad-ready-url", format!("the ready URL `{url}` is not a valid address"))
            .hint("write it like  http://127.0.0.1:8000/health")
    };
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = rest[..end].rsplit('@').next().unwrap_or_default();
    let remainder = rest[end..].split('#').next().unwrap_or_default();
    let path = if remainder.is_empty() {
        "/".to_string()
    } else if remainder.starts_with('?') {
        format!("/{remainder}")
    } else {
        remainder.to_string()
    };
    let (host, port) = if let Some(inner) = authority.strip_prefix('[') {
        let (host, after) = inner.split_once(']').ok_or_else(bad)?;
        let port = match after.strip_prefix(':') {
            Some(p) => p.parse::<u16>().map_err(|_| bad())?,
            None if after.is_empty() => 80,
            None => return Err(bad()),
        };
        (host.to_string(), port)
    } else {
        match authority.rsplit_once(':') {
            Some((host, port)) => (host.to_string(), port.parse::<u16>().map_err(|_| bad())?),
            None => (authority.to_string(), 80),
        }
    };
    if host.is_empty() {
        return Err(bad());
    }
    let shown = if host.contains(':') { format!("[{host}]") } else { host.clone() };
    let host_header = if port == 80 { shown } else { format!("{shown}:{port}") };
    Ok(ReadyUrl { host, port, path, host_header })
}

/// One plain HTTP/1.1 GET over TCP, written by hand. Any status counts as an answer.
fn answers(url: &ReadyUrl) -> bool {
    let Ok(addrs) = (url.host.as_str(), url.port).to_socket_addrs() else { return false };
    for addr in addrs {
        let Ok(mut stream) = TcpStream::connect_timeout(&addr, Duration::from_secs(1)) else { continue };
        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
        let request = format!(
            "GET {} HTTP/1.1\r\nHost: {}\r\nUser-Agent: fast-anything\r\nAccept: */*\r\nConnection: close\r\n\r\n",
            url.path, url.host_header
        );
        if stream.write_all(request.as_bytes()).is_err() {
            continue;
        }
        let mut head = [0_u8; 5];
        if stream.read_exact(&mut head).is_ok() && &head == b"HTTP/" {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests;
