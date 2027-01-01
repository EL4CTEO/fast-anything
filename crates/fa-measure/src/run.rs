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

use crate::{bytecode, exec, outputs, testcount};
use anyhow::Context as _;
use fa_core::config::{Cmd, Workload, WorkloadKind};
use fa_core::profile::{ChildProfile, RunSample};
use fa_core::protocol::{ProbeReport, ProbeSpec};
use fa_core::{Fault, Progress, Project};
use fa_sys::fs::Stamp;
use fa_sys::proc::{Command, End, OutputGuard, OutputIssue, Running};
use rayon::prelude::*;
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::io::{Read, Seek, SeekFrom, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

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
    /// Sample only the direct process on hosts with per-process GPU counters.
    pub monitor_gpu: bool,
    /// Gather child process evidence only for the sampled run.
    pub monitor_children: bool,
    /// The folder the workload gets as the system's temporary one, unless its own environment
    /// names another. What stays in it after the run is reported in [`Run::kept`].
    pub temp: Option<PathBuf>,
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
            monitor_gpu: false,
            monitor_children: false,
            temp: None,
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
    /// Windows job count or a Linux lower bound when child work was observed.
    pub processes: Option<u32>,
    /// Exact peak working set of the directly launched program or server,
    /// when the OS can provide it separately from descendant accounting.
    pub peak_resident_bytes: Option<u64>,
    /// OS-specific I/O counters for this workload, if available.
    pub io: Option<fa_sys::proc::Io>,
    /// Process-specific hardware counters, absent on unsupported platforms.
    pub gpu: Option<fa_sys::gpu::Metrics>,
    /// Wall time, CPU time, peak memory, exit code. For a server: the drive's wall time and the
    /// server tree's CPU and memory.
    pub sample: RunSample,
    /// The share of the machine, 0.0 to 1.0, that other programs used while the workload ran. `None`
    /// for a server, and where the system does not say.
    pub load: Option<f64>,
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
    pub children: Vec<ChildProfile>,
    /// Every `cases-*.jsonl` the probes wrote.
    pub case_files: Vec<PathBuf>,
    /// Things that went wrong without stopping the run, in plain words (a report that could not
    /// be read, a server that had to be killed).
    pub problems: Vec<String>,
    /// Where the run left scratch files that a later run can read back: a known cache folder of
    /// the tree, or the temporary folder of [`RunSpec::temp`]. Names are cut to what stays the same
    /// from one run to the next.
    pub kept: std::collections::BTreeSet<String>,
    /// How long what the command had started went on after it ended (see `Completed::outlived`).
    /// `None` when it was still going when it was stopped. Zero for a server.
    pub outlived: Option<Duration>,
    /// Whether Python could keep its byte code. Runs with and without cannot be compared.
    pub bytecode: bool,
}

struct Outcome {
    sample: RunSample,
    ok: bool,
    io: Option<fa_sys::proc::Io>,
    processes: Option<u32>,
    peak_resident_bytes: Option<u64>,
    outlived: Option<Duration>,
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
    progress.step(&format!("running {}", named(workload)));

    let mut problems: Vec<String> = Vec::new();
    // Inherited, then the hermetic defaults, then the adapters' tree variables, then the
    // workload's own, then this run's; the probe's come last. Later wins.
    let mut plain_env = crate::exec::tree_env(project, &tree);
    plain_env.extend(workload.env.iter().map(|(k, v)| (k.clone(), v.clone())));
    plain_env.extend(spec.env.iter().cloned());
    let temp = spec.temp.as_ref().filter(|_| !TEMP_NAMES.iter().any(|n| workload.env.contains_key(*n)));
    if let Some(folder) = temp {
        std::fs::create_dir_all(folder).with_context(|| format!("could not create {}", folder.display()))?;
        plain_env.extend(TEMP_NAMES.map(|n| (n.to_string(), folder.to_string_lossy().into_owned())));
    }
    let timeout = workload.timeout.map_or(DEFAULT_TIMEOUT, |s| s.duration());
    let links = project.links();
    let skip = skip_folders(&links);
    let (cwd, base) = workload_cwd(&tree, workload)?;

    // Take the inventory after anything that may change it: restore, reset or output removal.
    let untracked_before = if spec.hygiene.restore_tracked && workload.outputs.is_empty() && workload.reset.is_empty() {
        restore_tracked(&tree, Some(&skip), project.bytecode.as_deref(), progress)?
    } else {
        prepare(project, &tree, &cwd, workload, spec.hygiene, &plain_env, &skip, timeout, &mut problems, progress)?;
        if spec.hygiene.restore_tracked { untracked_files(&tree, &skip) } else { None }
    };

    let linked_before = linked_caches(&tree, &skip);
    let mut main_env = plain_env.clone();
    // Only for a tree that is known to be as its commit says.
    let mut keeps_bytecode = false;
    if spec.hygiene.restore_tracked
        && let Some(folder) = &project.bytecode
        && recorded_state(&tree).is_some()
    {
        keeps_bytecode =
            bytecode::allow(&mut main_env, folder, &|name| std::env::var_os(name).is_some_and(|v| !v.is_empty()));
    }
    if let Some(probe) = &spec.probe {
        let server = workload.kind == WorkloadKind::Server;
        main_env.extend(write_probe(project, &tree, probe, &out_dir, server)?);
    }
    let stdout = out_dir.join("stdout.txt");
    let stderr = out_dir.join("stderr.txt");
    let mut gpu = None;
    let probed = spec.probe.is_some();

    let mut load = None;
    #[cfg(windows)]
    let mut children = Vec::new();
    #[cfg(not(windows))]
    let children = Vec::new();
    let Outcome { sample, ok, io, processes, peak_resident_bytes, outlived } = if workload.kind == WorkloadKind::Server
    {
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
        let output = OutputGuard::new(limits.output_cap);
        let machine = fa_sys::load::Processors::now();
        let running = exec::command(&workload.run, &cwd, &main_env)
            .timeout(timeout)
            .keep_tail(64 * 1024)
            .stdout_file(&stdout)
            .stderr_file(&stderr)
            .watch_output(&output)
            .spawn()?;
        let mut monitor = spec.monitor_gpu.then(|| fa_sys::gpu::Monitor::start(running.pid())).flatten();
        #[cfg(windows)]
        let mut child_monitor = spec.monitor_children.then(|| fa_sys::sample::ChildMonitor::new(&tree)).flatten();
        let done = supervise(
            running,
            &output,
            monitor.as_mut(),
            None,
            #[cfg(windows)]
            child_monitor.as_mut(),
        );
        load = machine.zip(done.sample.cpu_s).and_then(|(before, own)| before.others_since(own));
        gpu = monitor.and_then(fa_sys::gpu::Monitor::finish);
        if let Some(issue) = output.issue() {
            problems.push(output_problem("the workload", issue));
        }
        if done.sample.timed_out {
            problems.push(format!(
                "the workload ran out of time after {} and was stopped",
                fa_core::Seconds(done.sample.wall_s).human()
            ));
        }
        let ok = output.issue().is_none() && exit_ok(&done.sample, workload.allow_failure);
        #[cfg(windows)]
        if ok && let Some(observer) = child_monitor {
            children = observer.finish();
        }
        Outcome {
            sample: done.sample,
            ok,
            io: done.io,
            processes: done.processes,
            peak_resident_bytes: done.peak_resident_bytes,
            outlived: done.outlived,
        }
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
    let mut kept: std::collections::BTreeSet<String> =
        linked_caches(&tree, &skip).difference(&linked_before).filter_map(|f| cache_of(f)).collect();
    if let Some(before) = untracked_before {
        report_leftovers(&tree, &base, workload, &skip, &before, &mut problems, &mut kept);
    }
    if let Some(folder) = temp {
        outputs::walk(folder, "", &[], &mut |rel| {
            kept.insert(format!("the temporary folder, {}", stem_of(rel)));
        });
    }
    let (reports, case_files) =
        if probed { read_probe_files(&out_dir, &mut problems)? } else { (Vec::new(), Vec::new()) };

    Ok(Run {
        processes,
        peak_resident_bytes,
        io,
        gpu,
        sample,
        load,
        ok,
        stdout,
        stderr,
        outputs,
        state,
        reports,
        children,
        case_files,
        problems,
        kept,
        outlived,
        bytecode: keeps_bytecode,
    })
}

/// The folder a workload runs in (the tree, or a folder of it that `cwd` names) and that folder
/// relative to the tree (empty for the tree itself).
pub fn workload_cwd(tree: &Path, workload: &Workload) -> anyhow::Result<(PathBuf, String)> {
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

fn output_problem(what: &str, issue: &OutputIssue) -> String {
    match issue {
        OutputIssue::Limit { stream, cap } => {
            format!("{what} printed more than {} MiB to {stream}", cap / (1024 * 1024))
        }
        OutputIssue::Io { stream, error } => format!("{what} could not be recorded in full ({stream}): {error}"),
        OutputIssue::Unclosed => format!("{what} left output pipes open after exit and the output may be incomplete"),
    }
}

/// Wait for a program, stopping its tree if capture failed or its server died.
/// The caller checks the guard again after the last output has been drained.
fn supervise(
    mut running: Running,
    output: &OutputGuard,
    mut gpu: Option<&mut fa_sys::gpu::Monitor>,
    mut server: Option<&mut Running>,
    #[cfg(windows)] mut children: Option<&mut fa_sys::sample::ChildMonitor>,
) -> fa_sys::proc::Completed {
    let interval = if gpu.is_some() { fa_sys::gpu::POLL_INTERVAL } else { Duration::from_millis(50) };
    loop {
        #[cfg(windows)]
        let interval = children.as_ref().map_or(interval, |observer| interval.min(observer.interval()));
        if !matches!(running.wait_timeout(interval), Ok(None)) {
            break;
        }
        if output.issue().is_some() || server.as_mut().is_some_and(|s| !matches!(s.try_wait(), Ok(None))) {
            running.kill_tree();
            break;
        }
        #[cfg(windows)]
        if let Some(observer) = &mut children {
            observer.sample(&running);
        }
        if let Some(monitor) = &mut gpu {
            monitor.sample();
        }
    }
    // Try the pinned process handle once more before the output drain can
    // delay us. Drivers may already have torn the context down at this point.
    if let Some(monitor) = gpu {
        monitor.sample();
    }
    running.wait()
}

/// Exit code 0, or any exit code when failure is allowed; never after a timeout or a signal.
pub fn exit_ok(sample: &RunSample, allow_failure: bool) -> bool {
    !sample.timed_out
        && match sample.exit_code {
            Some(0) => true,
            Some(_) => allow_failure,
            None => false,
        }
}

/// Most of a run that may go into compiling Python modules before the run is taken again: where runs are
/// compared with each other, and where one only says how long the program takes.
pub const COMPARED: f64 = 0.01;
pub const TOLD: f64 = 0.1;

/// A plain run whose time counts. The first run in a new copy compiles every Python module it imports.
/// No later run does, and neither does the program where it is installed: such a run is taken again.
pub fn settled(project: &Project, spec: &RunSpec<'_>, share: f64, progress: &dyn Progress) -> anyhow::Result<Run> {
    let started = std::time::SystemTime::now();
    let first = run(project, spec, progress)?;
    let compiled = project.bytecode.as_deref().map_or(0.0, |folder| bytecode::compile_s(folder, started));
    if !first.ok || compiled <= first.sample.wall_s * share {
        return Ok(first);
    }
    progress.detail("running again, with the modules compiled");
    run(project, spec, progress)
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
pub fn workload_failed(run: &Run, workload: &Workload) -> Fault {
    let how = if run.sample.timed_out {
        format!("ran out of time after {}", fa_core::Seconds(run.sample.wall_s).human())
    } else {
        match run.sample.exit_code {
            Some(0) if !run.problems.is_empty() => "could not be measured completely".to_string(),
            Some(code) => format!("failed with exit code {code}"),
            None => "was stopped before it finished".to_string(),
        }
    };
    let end = run.output_end(12);
    let end = if end.is_empty() { "it printed nothing".to_string() } else { end };
    let extra = run.problems.first().map(|p| format!(" ({p})")).unwrap_or_default();
    let who = named(workload);
    Fault::new("workload-failed", format!("{who} {how}{extra}: {end}"))
        .hint(format!("run  {}  by hand first, and fix what it reports", workload.run.display()))
}

/// A command typed after `--` has no name of its own; the one it is filed under means nothing to a person.
pub(crate) fn named(workload: &Workload) -> String {
    if workload.name == "adhoc" { "the command".into() } else { format!("the workload `{}`", workload.name) }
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
    run_check_inner(project, tree, cmd, timeout, probe, false).map(|(check, _)| check)
}

/// Run the configured test command once and recover its reported passing count
/// when available. Lint, builds and probes keep their existing behavior.
pub fn run_counted_tests(
    project: &Project,
    tree: &Path,
    cmd: &Cmd,
    timeout: Duration,
) -> anyhow::Result<(CheckRun, Option<testcount::TestCount>)> {
    run_check_inner(project, tree, cmd, timeout, None, true)
}

/// End of Cargo's options when this check builds into the copy's own target/.
/// A separate --target-dir argument is equivalent to --target-dir=target.
/// A program's arguments never select a build directory.
fn private_cargo_options(args: &[String]) -> Option<usize> {
    if !Path::new(args.first()?).file_stem()?.to_str()?.eq_ignore_ascii_case("cargo") {
        return None;
    }
    let mut end = args.iter().position(|a| a == "--").unwrap_or(args.len());
    let mut options = args[..end].iter().enumerate().skip(1);
    let mut command = None;
    let mut private = false;
    while let Some((at, arg)) = options.next() {
        let path = match arg.as_str() {
            "--target-dir" => options.next()?.1.as_str(),
            "--config" | "--color" | "-Z" | "--manifest-path" | "-m" | "--package" | "-p" | "--exclude"
            | "--features" | "-F" | "--jobs" | "-j" | "--message-format" | "--profile" | "--target" | "--bin"
            | "--example" | "--test" | "--bench" | "--artifact-dir" => {
                options.next()?;
                continue;
            }
            _ if arg.starts_with("--target-dir=") => arg.strip_prefix("--target-dir=")?,
            _ if arg.starts_with('-') && arg != "-" => continue,
            _ if at == 1 && arg.starts_with('+') => continue,
            name if command.is_none() => {
                command = Some(name);
                continue;
            }
            _ if matches!(command, Some("run" | "r")) => {
                end = at;
                break;
            }
            _ => continue,
        };
        use std::path::Component;
        if private
            || !Path::new(path)
                .components()
                .filter(|c| *c != Component::CurDir)
                .eq([Component::Normal("target".as_ref())])
        {
            return None;
        }
        private = true;
    }
    private.then_some(end)
}

fn run_check_inner(
    project: &Project,
    tree: &Path,
    cmd: &Cmd,
    timeout: Duration,
    probe: Option<(&ProbeSpec, &Path)>,
    count: bool,
) -> anyhow::Result<(CheckRun, Option<testcount::TestCount>)> {
    let tree = std::path::absolute(tree).with_context(|| format!("could not resolve {}", tree.display()))?;
    let mut env = crate::exec::tree_env(project, &tree);
    env.push(("CI".to_string(), "1".to_string()));
    // Recent Cargo can redirect intermediate outputs separately from final
    // executables. Keep inferred builds private on both sides of a comparison.
    let mut scoped = None;
    if let Cmd::Argv(args) = cmd
        && let Some(end) = private_cargo_options(args)
    {
        // Cargo interprets braces in build.build-dir as templates. Checks
        // run from tree, whose absolute path may contain a sandbox GUID.
        env.push(("CARGO_BUILD_BUILD_DIR".into(), "target".into()));
        // A command-line --config outranks the environment. Keep this final
        // override on the Cargo side of any argument separator.
        if args[..end].iter().any(|a| a == "--config" || a.starts_with("--config=")) {
            let mut args = args.clone();
            args.splice(end..end, ["--config".into(), "build.build-dir=\"target\"".into()]);
            scoped = Some(Cmd::Argv(args));
        }
    }
    let cmd = scoped.as_ref().unwrap_or(cmd);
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
    let reported = if ok && count {
        testcount::read([(&done.stdout, done.stdout_truncated), (&done.stderr, done.stderr_truncated)])
    } else {
        None
    };
    Ok((CheckRun { ok, summary, sample: done.sample }, reported))
}

// ---------------------------------------------------------------------------------- hygiene

/// Does to a tree what `hygiene` says, before something is run in it: the same steps a run of
/// `workload` begins with. Returns what could not be done cleanly, in plain words.
pub fn tidy(
    project: &Project,
    tree: &Path,
    workload: &Workload,
    hygiene: Hygiene,
    progress: &dyn Progress,
) -> anyhow::Result<Vec<String>> {
    let tree = std::path::absolute(tree).with_context(|| format!("could not resolve {}", tree.display()))?;
    let mut env = crate::exec::tree_env(project, &tree);
    env.extend(workload.env.iter().map(|(k, v)| (k.clone(), v.clone())));
    let (cwd, _) = workload_cwd(&tree, workload)?;
    let timeout = workload.timeout.map_or(DEFAULT_TIMEOUT, |s| s.duration());
    let mut problems = Vec::new();
    let skip = skip_folders(&project.links());
    prepare(project, &tree, &cwd, workload, hygiene, &env, &skip, timeout, &mut problems, progress)?;
    Ok(problems)
}

#[allow(clippy::too_many_arguments, reason = "one private helper that keeps run_with readable")]
fn prepare(
    project: &Project,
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
        restore_tracked(tree, None, project.bytecode.as_deref(), progress)?;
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

/// Git calls in the copy `tree`.
fn git_in(tree: &Path) -> anyhow::Result<impl Fn(&[&str]) -> Command + use<>> {
    let base = fa_sys::git::command(tree, &[])?;
    Ok(move |args: &[&str]| base.clone().args(args))
}

/// Left in the git folder of a copy once its index is refreshed, and removed together with the copy.
const REFRESHED: &str = "fast-anything-refreshed";

/// Lets git trust the file times of a fresh copy, once per copy.
///
/// Git compares times in whole seconds on most systems, so it reads every file written in the same
/// second as the index again, each time it is asked what changed. In a copy that is all of them. An
/// index written in a later second ends that, and git checks the bytes once more before writing it.
///
/// This only saves time, so a tree it cannot do this for is left to git as it was.
fn refresh_index(tree: &Path, git: &impl Fn(&[&str]) -> Command) -> anyhow::Result<()> {
    let Some(folder) = git_folder(tree) else { return Ok(()) };
    let marker = folder.join(REFRESHED);
    if marker.exists() {
        return Ok(());
    }
    let Ok(written) = folder.join("index").metadata().and_then(|index| index.modified()) else {
        return Ok(());
    };
    let second = |time: SystemTime| time.duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default().as_secs();
    // In the same second, or with a time in the future, a new index would be no better.
    if second(written) >= second(SystemTime::now()) {
        return Ok(());
    }
    // A failure (a lock left behind by the program, say) is tried again before the next run.
    if git(&["update-index", "-q", "--refresh"]).run()?.success() {
        // Without the mark the index is only refreshed again.
        let _ = std::fs::write(marker, "");
    }
    Ok(())
}

/// The git folder of the checkout `tree` is in, found without starting git: a `.git` folder, or the
/// one a `.git` file names, as in a linked worktree.
fn git_folder(tree: &Path) -> Option<PathBuf> {
    let (root, dot) = tree.ancestors().map(|dir| (dir, dir.join(".git"))).find(|(_, dot)| dot.exists())?;
    if dot.is_dir() {
        return Some(dot);
    }
    let named = std::fs::read_to_string(&dot).ok()?;
    Some(root.join(named.strip_prefix("gitdir: ")?.trim_end()))
}

/// Puts back every tracked file of `tree` (and below it) that differs from the tree's HEAD, in the
/// working folder and the index: the deleted ones, the staged ones, and the ones whose bytes were
/// rewritten with other line endings. When requested, returns the inventory
/// of untracked files *after* restoration. No Git jobs survive into timing.
///
/// The list comes from what git sees by file stat (`diff-files`) and by the index (`diff-index`),
/// not from `git diff`: that one reads files through the line-ending rules and says nothing when
/// only the line endings changed. A file that was only touched is put back too, which is harmless.
/// The byte code in the folder `bytecode` that came from a file that is put back goes with it.
fn restore_tracked(
    tree: &Path,
    inventory: Option<&[String]>,
    bytecode: Option<&Path>,
    progress: &dyn Progress,
) -> anyhow::Result<Option<std::collections::BTreeSet<String>>> {
    if let Some(state) = indexed_state(tree) {
        let changes = tracked_changes(tree, &state);
        if changes.is_empty() && state.same_commit() {
            return Ok(inventory.and_then(|skip| untracked_files(tree, skip)));
        }
        // Even when the branch moved, Git needs to be told about rewrites hidden by the index.
        for change in changes {
            if let Change::Hidden(name) = change {
                reveal(tree, name)?;
            }
        }
    } else if let Some(sealed) = fa_sys::git::Sealed::of(tree) {
        // The first run in a private copy: Git need not check its own untouched checkout.
        if !sealed.complete {
            for name in &sealed.hidden {
                reveal(tree, name)?;
            }
        } else if let Some(state) = sealed_state(tree, sealed) {
            remember(tree, Some(state));
            return Ok(inventory.and_then(|skip| untracked_files(tree, skip)));
        }
    }
    forget_clean(tree);
    let git = git_in(tree)?;
    refresh_index(tree, &git)?;
    let mut names: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    let worktree = git(&["diff-files", "--name-only", "-z", "--no-renames", "--relative"]).spawn()?;
    let index = git(&["diff-index", "--cached", "--name-only", "-z", "--no-renames", "--relative", "HEAD"]).spawn()?;
    for query in [worktree, index] {
        let listed = query.wait();
        if !listed.success() {
            anyhow::bail!("git could not list the changed files in {}: {}", tree.display(), listed.failure_summary(6));
        }
        names.extend(listed.stdout.split('\0').filter(|n| !n.is_empty()).map(str::to_string));
    }
    if names.is_empty() {
        remember_clean(tree, &git);
        return Ok(inventory.and_then(|skip| untracked_files(tree, skip)));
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
    progress.detail(&format!("put back {} file(s) that git tracks", names.len()));
    if let Some(folder) = bytecode {
        bytecode::forget(folder, tree, &all);
    }
    // Recorded only when git now says that nothing differs. Without a record the seal of the copy would
    // be asked again before every run, and it can only say that these files are not the ones it knew.
    let clean = [
        &["diff-files", "--quiet", "--no-renames"][..],
        &["diff-index", "--quiet", "--cached", "--no-renames", "HEAD"][..],
    ];
    if clean.iter().all(|query| git(query).run().is_ok_and(|done| done.success())) {
        remember_clean(tree, &git);
    }
    Ok(inventory.and_then(|skip| untracked_files(tree, skip)))
}

// ---------------------------------------------------------------------------------- clean state

/// What a tree looked like the last time git confirmed that every tracked file matches HEAD.
///
/// Keeping the stamps here lets the next run in the same tree skip four git processes when nothing
/// moved: on Windows each of them costs more than a short workload's whole start-up. The stamp is
/// stricter than git's own test, which on Windows is the size and the modification time: a tool
/// that rewrites a file and puts its time back is seen here ([`Stamp`]) and pointed out to git.
#[derive(Debug)]
struct CleanState {
    /// Only while the index and HEAD are unchanged can the recorded stamps reveal rewrites.
    index: Stamp,
    head: Stamp,
    /// HEAD may name a branch that moves without rewriting HEAD or the index.
    reference: Option<HeadRef>,
    /// Every tracked file with its stamp, and its content hash when the stamp alone cannot be
    /// trusted ([`Stamp::exact`]).
    tracked: std::collections::HashMap<String, (Stamp, Option<String>)>,
}

#[derive(Debug)]
enum HeadRef {
    Detached,
    Branch(PathBuf, Stamp),
}

impl HeadRef {
    /// A direct commit or a loose branch pointing at one. Leave packed and indirect refs to Git.
    fn read(tree: &Path) -> Option<Self> {
        let git = tree.join(".git");
        let is_id = |s: &str| matches!(s.len(), 40 | 64) && s.bytes().all(|b| b.is_ascii_hexdigit());
        let head = std::fs::read_to_string(git.join("HEAD")).ok()?;
        if is_id(head.trim_end()) {
            return Some(Self::Detached);
        }
        let name = head.trim_end().strip_prefix("ref: refs/heads/")?;
        if name.contains(['\\', ':']) || name.split('/').any(|part| matches!(part, "" | "." | "..")) {
            return None;
        }
        let path = git.join("refs/heads").join(name);
        let stamp = Stamp::of(&path).filter(|s| s.exact)?;
        is_id(std::fs::read_to_string(&path).ok()?.trim_end()).then_some(Self::Branch(path, stamp))
    }
}

impl CleanState {
    /// Called only after checking HEAD and the index. On a coarse clock ask Git again.
    fn same_commit(&self) -> bool {
        self.head.exact
            && self.index.exact
            && match &self.reference {
                Some(HeadRef::Detached) => true,
                Some(HeadRef::Branch(path, stamp)) => Stamp::of(path) == Some(*stamp),
                None => false,
            }
    }
}

fn clean_states() -> &'static std::sync::Mutex<std::collections::HashMap<PathBuf, std::sync::Arc<CleanState>>> {
    static STATES: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<PathBuf, std::sync::Arc<CleanState>>>,
    > = std::sync::OnceLock::new();
    STATES.get_or_init(Default::default)
}

/// The state of a private copy that is still as Git made it (see [`fa_sys::git::Sealed`]).
fn sealed_state(tree: &Path, sealed: fa_sys::git::Sealed) -> Option<CleanState> {
    Some(CleanState {
        index: Stamp::of(&tree.join(".git/index"))?,
        head: Stamp::of(&tree.join(".git/HEAD"))?,
        reference: Some(HeadRef::read(tree)?),
        tracked: sealed.files.into_iter().map(|(name, file)| (name, (file.stamp, None))).collect(),
    })
}

fn remember(tree: &Path, state: Option<CleanState>) {
    if let Ok(mut states) = clean_states().lock() {
        match state {
            Some(state) => states.insert(tree.to_path_buf(), std::sync::Arc::new(state)),
            None => states.remove(tree),
        };
    }
}

/// Records `tree` as clean. Call only right after git said so or put back all it had listed. Failing to record is not an error:
/// the next run asks git again.
fn remember_clean(tree: &Path, git: &dyn Fn(&[&str]) -> Command) {
    let recorded = (|| {
        let (index, head) = (Stamp::of(&tree.join(".git/index"))?, Stamp::of(&tree.join(".git/HEAD"))?);
        let reference = HeadRef::read(tree);
        let listed = git(&["ls-files", "-z"]).run().ok()?;
        if !listed.success() {
            return None;
        }
        let names: Vec<&str> = listed.stdout.split('\0').filter(|n| !n.is_empty()).collect();
        let tracked = names
            .into_par_iter()
            .map(|name| {
                let path = tree.join(name);
                // A tracked link, a submodule or a missing file: leave this tree to git.
                let at = Stamp::of(&path)?;
                let hash = if at.exact { None } else { Some(fa_sys::fs::hash_file(&path).ok()?) };
                Some((name.to_string(), (at, hash)))
            })
            .collect::<Option<_>>()?;
        // The index must not have moved while the files were read.
        (Stamp::of(&tree.join(".git/index"))? == index).then_some(CleanState { index, head, reference, tracked })
    })();
    remember(tree, recorded);
}

/// The recorded state of `tree` when the index and HEAD are still the ones it was recorded with.
fn indexed_state(tree: &Path) -> Option<std::sync::Arc<CleanState>> {
    let state = clean_states().lock().ok()?.get(tree).cloned()?;
    (Stamp::of(&tree.join(".git/index")) == Some(state.index) && Stamp::of(&tree.join(".git/HEAD")) == Some(state.head))
        .then_some(state)
}

fn recorded_state(tree: &Path) -> Option<std::sync::Arc<CleanState>> {
    indexed_state(tree).filter(|state| state.same_commit())
}

#[derive(Debug)]
enum Change<'a> {
    CheckWithGit,
    Hidden(&'a str),
}

/// Check every tracked file once. A single change used to force a second, sequential scan for
/// rewrites that Git cannot see. Finish all reads before touching any timestamps.
fn tracked_changes<'a>(tree: &Path, state: &'a CleanState) -> Vec<Change<'a>> {
    state
        .tracked
        .par_iter()
        .filter_map(|(name, (at, hash))| {
            let path = tree.join(name);
            match Stamp::of(&path) {
                Some(now) if now.hides_a_change_from(at) => Some(Change::Hidden(name)),
                Some(now) if now == *at => {
                    let expected = hash.as_ref()?;
                    match fa_sys::fs::hash_file(&path) {
                        Ok(actual) if &actual == expected => None,
                        Ok(_) => Some(Change::Hidden(name)),
                        Err(_) => Some(Change::CheckWithGit),
                    }
                }
                _ => Some(Change::CheckWithGit),
            }
        })
        .collect()
}

/// Makes git look at a file rewritten with the same size and modification second.
///
/// To git such a file is untouched: it is not listed as changed, and neither `restore` nor a
/// forced checkout writes it. Another modification time is enough for git to put it back.
fn reveal(tree: &Path, name: &str) -> anyhow::Result<()> {
    if name.is_empty() || cfg!(windows) && name.contains(':') {
        anyhow::bail!("invalid tracked path: {name}");
    }
    let mut path = tree.to_path_buf();
    let mut parts = Path::new(name).components().peekable();
    while let Some(part) = parts.next() {
        let std::path::Component::Normal(part) = part else {
            anyhow::bail!("expected a tracked path inside the private copy: {name}");
        };
        path.push(part);
        if parts.peek().is_some() {
            let folder = path.symlink_metadata()?;
            anyhow::ensure!(folder.is_dir() && !folder.is_symlink(), "{name} is behind a link and cannot be put back");
        }
    }
    Stamp::reveal_to_git(&path)
        .map_err(|e| anyhow::anyhow!("{name} was rewritten by the command and cannot be put back: {e}"))
}

/// Stops trusting what was recorded for `tree`.
fn forget_clean(tree: &Path) {
    remember(tree, None);
}

/// Every file of `tree` that git does not track and that is not under a link (the files of `skip`
/// are links), by path relative to the tree. `None` when git cannot say.
fn untracked_files(tree: &Path, skip: &[String]) -> Option<std::collections::BTreeSet<String>> {
    let mut skipped: Vec<String> = skip.to_vec();
    skipped.push(".fast-task".to_string());
    let walk =
        |keep: &(dyn Fn(&str) -> bool + Sync)| outputs::walk_wide(tree, "", &skipped, keep).into_iter().collect();
    // The list git gave when it last confirmed the tree clean is still right while the index is.
    if let Some(state) = indexed_state(tree) {
        return Some(walk(&|rel| !state.tracked.contains_key(rel)));
    }
    let git = git_in(tree).ok()?;
    let listed = git(&["ls-files", "-z"]).run().ok()?;
    if !listed.success() {
        return None;
    }
    let tracked: std::collections::HashSet<&str> = listed.stdout.split('\0').filter(|n| !n.is_empty()).collect();
    Some(walk(&|rel| !tracked.contains(rel)))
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

/// Git ignore rules control source tracking, not which results matter. Only
/// exempt known scratch locations when the project also marks them as ignored.
/// In particular, results under out/, dist/ or build/ still need a declaration.
fn scratch_file(rel: &str) -> bool {
    let path = format!("/{rel}");
    SCRATCH.iter().any(|part| path.contains(part))
        || (path.contains("/__pycache__/") && (path.ends_with(".pyc") || path.ends_with(".pyo")))
}

/// Folders where build tools and test runners keep files between runs.
const SCRATCH: [&str; 17] = [
    "/.gradle/",
    "/build/tmp/",
    // What Gradle compiles on the way to a run: class files and its own bookkeeping.
    "/build/classes/",
    "/build/kotlin/",
    "/build/resources/",
    "/build/generated/",
    "/build/libs/",
    "/build/scripts/",
    "/build/install/",
    "/.kotlin/",
    "/.cache/",
    "/.pytest_cache/",
    "/.mypy_cache/",
    "/.ruff_cache/",
    "/.zig-cache/",
    // Cargo's build folder, whatever the profile or target triple.
    "/target/",
    // SwiftPM's build folder.
    "/.build/",
];

/// The names a program finds the system's temporary folder by.
const TEMP_NAMES: [&str; 3] = ["TMPDIR", "TMP", "TEMP"];

/// The part of a scratch file's name that is the same in every run: the letters the first folder
/// (or the file) starts with. Python's `tmpab12cd` is only a `tmp`.
fn stem_of(rel: &str) -> String {
    let first = rel.split('/').next().unwrap_or(rel);
    let letters: String = first.chars().take_while(|c| c.is_alphabetic()).collect();
    if letters.is_empty() || letters.starts_with("tmp") { "tmp".to_string() } else { letters }
}

/// The files in the cache folder of every linked `node_modules`. The rest of a linked folder is never
/// walked, but this one is where build tools keep what a later run reads back.
fn linked_caches(tree: &Path, links: &[String]) -> std::collections::BTreeSet<String> {
    let mut files = std::collections::BTreeSet::new();
    for link in links.iter().filter(|l| l.rsplit('/').next() == Some("node_modules")) {
        let rel = format!("{link}/.cache");
        outputs::walk(&tree.join(&rel), &rel, &[], &mut |file| {
            files.insert(file.to_string());
        });
    }
    files
}

/// Which cache a scratch file belongs to: the known folder it is in and the first name below it.
fn cache_of(rel: &str) -> Option<String> {
    let path = format!("/{rel}");
    let (at, part) = SCRATCH.iter().filter_map(|part| path.find(part).map(|at| (at, part))).min()?;
    let below = &path[at + part.len()..];
    Some(format!("{}{}", &path[1..at + part.len()], stem_of(below)))
}

/// Report new undeclared results, including those hidden from Git. These
/// files would otherwise persist unobserved between measurements.
fn report_leftovers(
    tree: &Path,
    base: &str,
    workload: &Workload,
    skip: &[String],
    before: &std::collections::BTreeSet<String>,
    problems: &mut Vec<String>,
    kept: &mut std::collections::BTreeSet<String>,
) {
    let Some(after) = untracked_files(tree, skip) else { return };
    let declared: std::collections::BTreeSet<String> =
        outputs::find(tree, base, &workload.outputs, skip, &mut Vec::new()).files.into_iter().map(|f| f.rel).collect();
    let fresh: Vec<&String> = after.iter().filter(|f| !before.contains(*f) && !declared.contains(*f)).collect();
    let scratch: Vec<_> = fresh.iter().copied().filter(|f| scratch_file(f)).collect();
    let ignored = ignored_by_project(tree, &scratch);
    kept.extend(ignored.iter().filter_map(|f| cache_of(f)));
    let fresh: Vec<&String> = fresh.into_iter().filter(|f| !ignored.contains(*f)).collect();
    if fresh.is_empty() {
        return;
    }
    let shown: Vec<&str> = fresh.iter().take(5).map(|f| f.as_str()).collect();
    let more =
        if fresh.len() > shown.len() { format!(" and {} more", fresh.len() - shown.len()) } else { String::new() };
    problems.push(format!(
        "the workload left {} file(s) that git does not track and `outputs` does not list ({}{more}); \
         list result files in `outputs` in fast.toml, even when Git ignores them. Keep scratch files outside the checkout.",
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
    // The command starts right after this.
    if spec.mode == fa_core::protocol::ProbeMode::Profile {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
        spec.started_us = u64::try_from(now.as_micros()).ok();
        spec.starter = Some(std::process::id());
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
    let output = OutputGuard::new(cap);
    let running = match exec::command(cmd, cwd, env)
        .timeout(STATE_TIMEOUT)
        .keep_tail(STATE_TEXT)
        .stdout_file(file)
        .watch_output(&output)
        .spawn()
    {
        Ok(running) => running,
        Err(error) => return failed(format!("could not run it: {error:#}")),
    };
    let done = supervise(
        running,
        &output,
        None,
        None,
        #[cfg(windows)]
        None,
    );
    if let Some(issue) = output.issue() {
        problems.push(output_problem(&format!("the state command `{command}`"), issue));
    }
    let (hash, size) = match (fa_sys::fs::hash_file(file), std::fs::metadata(file)) {
        (Ok(hash), Ok(meta)) => (hash, meta.len()),
        _ => {
            problems.push(format!("could not read back what the state command `{command}` printed"));
            return failed(format!("could not read what it printed: {}", done.failure_summary(6)));
        }
    };
    let ok = done.success() && output.issue().is_none();
    let text = if ok {
        done.stdout.clone()
    } else {
        let why = match output.issue() {
            Some(OutputIssue::Limit { .. }) => "it printed too much".to_string(),
            Some(issue) => output_problem("the state command", issue),
            None => done.failure_summary(6),
        };
        format!("{}\n{why}", done.stdout).trim().to_string()
    };
    let truncated = done.stdout_truncated || output.issue().is_some();
    StateDump { command, ok, text, hash, size, truncated, file: Some(file.to_path_buf()) }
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
fn run_server(setup: &ServerSetup<'_>, problems: &mut Vec<String>, progress: &dyn Progress) -> anyhow::Result<Outcome> {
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
    let output = OutputGuard::new(setup.limits.output_cap);
    let started = Instant::now();
    let mut running = exec::command(&workload.run, setup.cwd, setup.main_env)
        .timeout(setup.timeout)
        .keep_tail(64 * 1024)
        .stdout_file(&stdout)
        .stderr_file(&stderr)
        .watch_output(&output)
        .spawn()?;

    progress.detail("waiting for the server to be ready");
    if let Err(fault) = wait_ready(&mut running, url.as_ref(), line.as_ref(), [&stdout, &stderr], setup.limits, &output)
    {
        running.kill_tree();
        drop(running.wait());
        return Err(fault.into());
    }

    // The work: a drive command, or just time.
    let (wall_s, exit_code, drive_timed_out, drive_ok) = if let Some(drive) = &workload.drive {
        progress.detail(&format!("driving it: {}", drive.display()));
        let left = setup.timeout.saturating_sub(started.elapsed());
        let driving = exec::command(drive, setup.cwd, setup.plain_env)
            .timeout(left)
            .keep_tail(64 * 1024)
            .stdout_file(&drive_out)
            .stderr_file(&drive_err)
            .watch_output(&output)
            .spawn()?;
        let done = supervise(
            driving,
            &output,
            None,
            Some(&mut running),
            #[cfg(windows)]
            None,
        );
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
        while from.elapsed() < wait && running.try_wait()?.is_none() && output.issue().is_none() {
            std::thread::sleep(Duration::from_millis(25));
        }
        (from.elapsed().as_secs_f64(), Some(0), false, true)
    };

    // It must still be there: a server that died during the run did not do the work.
    let died_early = running.try_wait()?.is_some();
    if died_early {
        problems.push("the server stopped by itself during the run".to_string());
    } else if setup.probed && output.issue().is_none() {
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
    if let Some(issue) = output.issue() {
        problems.push(output_problem("the server run", issue));
    }
    let ok = !died_early && drive_ok && !drive_timed_out && !done.sample.timed_out && output.issue().is_none();
    let sample = RunSample {
        wall_s,
        cpu_s: done.sample.cpu_s,
        peak_rss_bytes: done.sample.peak_rss_bytes,
        exit_code,
        timed_out: drive_timed_out || done.sample.timed_out,
    };
    Ok(Outcome {
        sample,
        ok,
        io: done.io,
        processes: done.processes,
        peak_resident_bytes: done.peak_resident_bytes,
        outlived: Some(Duration::ZERO),
    })
}

/// Waits until every ready signal that is set has come; with none set, until the server has
/// stayed up for a moment.
fn wait_ready(
    running: &mut Running,
    url: Option<&ReadyUrl>,
    line: Option<&Regex>,
    logs: [&Path; 2],
    limits: &Limits,
    output: &OutputGuard,
) -> Result<(), Fault> {
    let began = Instant::now();
    let mut watch = LogWatch::new(logs);
    let mut line_seen = line.is_none();
    let mut url_seen = url.is_none();
    let settle_only = url.is_none() && line.is_none();
    let mut last_try: Option<Instant> = None;
    loop {
        if let Some(issue) = output.issue() {
            return Err(not_ready(&output_problem("the server", issue), logs));
        }
        match running.try_wait() {
            Ok(Some(end)) => {
                return Err(not_ready(&format!("the server stopped before it was ready ({})", end_text(end)), logs));
            }
            Ok(None) => {}
            Err(error) => {
                return Err(Fault::new("server-not-ready", format!("could not watch the server: {error:#}")));
            }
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
