//! Running programs: a builder, bounded output, timeouts, whole-tree kills, CPU, memory and I/O.
//!
//! Every command runs in its own process tree (a Job Object on Windows, a process group on Unix),
//! so a timeout or a drop takes down the child and everything it started. Output is drained on
//! threads, so a chatty child can never deadlock, and only the end of it is kept in memory.

use std::ffi::{OsStr, OsString};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{ChildStdin, ChildStdout};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use fa_core::Fault;
use fa_core::config::Cmd;
use fa_core::profile::RunSample;

#[cfg(unix)]
mod unix;
#[cfg(unix)]
use unix as sys;

// Linux /proc/<pid>/stat fields 11, 13, 16 and 17 count faults and CPU
// ticks of waited-for children. The name in parentheses can contain spaces,
// ')' and non-UTF-8 bytes. Parse only the numeric suffix of a zombie record.
#[cfg(any(target_os = "linux", test))]
fn waited_for_children(stat: &[u8]) -> bool {
    let Some(end) = stat.iter().rposition(|&b| b == b')') else { return false };
    let Ok(tail) = std::str::from_utf8(&stat[end + 1..]) else { return false };
    let mut fields = tail.split_ascii_whitespace();
    if fields.next() != Some("Z") {
        return false;
    }
    let mut seen = false;
    for field in 4..=17 {
        let Some(value) = fields.next().and_then(|v| v.parse::<i128>().ok()) else { return false };
        seen |= matches!(field, 11 | 13 | 16 | 17) && value > 0;
    }
    seen
}

#[cfg(windows)]
mod windows;
#[cfg(windows)]
use windows as sys;

// A supervised CLI worker handles exactly one request. A closed coordinator
// pipe should unwind active process trees even if the command has no timeout.
static CANCELLED: AtomicBool = AtomicBool::new(false);

/// Stop all current and future subprocesses in this single-request worker.
pub fn cancel_worker() {
    CANCELLED.store(true, Ordering::Release);
}

/// Whether the supervising client has cancelled the active request.
pub fn cancelled() -> bool {
    CANCELLED.load(Ordering::Acquire)
}

/// Bytes of each output stream kept in memory unless [`Command::keep_tail`] says otherwise.
const DEFAULT_TAIL: usize = 1 << 20;

/// How long to wait for the output pipes to close after the program has exited. Past this, a
/// descendant is assumed to hold them open and the tree is killed.
const PIPE_GRACE: Duration = Duration::from_secs(2);

/// The same wait when no process of the tree is left.
const PIPE_GRACE_ALONE: Duration = Duration::from_secs(20);

/// How long to wait for the pipes once the tree has been killed, before giving up on them.
const PIPE_GRACE_AFTER_KILL: Duration = Duration::from_secs(1);

/// How long what a program started may outlive it before it counts as work left running.
const LEFTOVER_GRACE: Duration = Duration::from_millis(150);

/// How long a program gets to stop on its own (Unix: after SIGTERM) before it is killed for good.
const KILL_GRACE: Duration = Duration::from_secs(1);

/// The platform shell as a program and the arguments that come before the command line:
/// `sh -c` on Unix, `cmd /D /S /C` on Windows.
pub fn shell() -> (String, Vec<String>) {
    #[cfg(windows)]
    {
        let program =
            std::env::var("ComSpec").ok().filter(|p| !p.trim().is_empty()).unwrap_or_else(|| "cmd.exe".to_string());
        (program, vec!["/D".into(), "/S".into(), "/C".into()])
    }
    #[cfg(not(windows))]
    {
        ("sh".to_string(), vec!["-c".to_string()])
    }
}

/// Finds a program on `PATH` the way a shell would (honouring `.exe`, `.cmd` and friends on
/// Windows). A name with a path in it is checked as it is.
pub fn which(program: &str) -> Option<PathBuf> {
    ::which::which(program).ok()
}

/// A program to run, with everything it needs. Build it, then [`Command::run`] or
/// [`Command::spawn`] it.
#[derive(Debug, Clone)]
pub struct Command {
    program: OsString,
    args: Vec<OsString>,
    /// Windows only: text appended to the command line exactly as written (for `cmd /S /C "..."`).
    #[cfg(windows)]
    raw_tail: Option<OsString>,
    /// What to show people instead of the program and its arguments (the shell line).
    shown: Option<String>,
    cwd: PathBuf,
    env: Vec<(OsString, Option<OsString>)>,
    stdin_text: Option<String>,
    pipe_stdin: bool,
    pipe_stdout: bool,
    timeout: Option<Duration>,
    stdout_file: Option<PathBuf>,
    stderr_file: Option<PathBuf>,
    keep_tail: usize,
    output_guard: Option<OutputGuard>,
}

impl Command {
    /// A direct run of `program` (looked up on `PATH` when it has no folder in it) in `cwd`.
    pub fn new(program: impl AsRef<OsStr>, cwd: impl AsRef<Path>) -> Command {
        Command {
            program: program.as_ref().to_os_string(),
            args: Vec::new(),
            #[cfg(windows)]
            raw_tail: None,
            shown: None,
            cwd: cwd.as_ref().to_path_buf(),
            env: Vec::new(),
            stdin_text: None,
            pipe_stdin: false,
            pipe_stdout: false,
            timeout: None,
            stdout_file: None,
            stderr_file: None,
            keep_tail: DEFAULT_TAIL,
            output_guard: None,
        }
    }

    /// The command a `fast.toml` entry describes. A string runs through the platform shell; a list
    /// runs directly, with no shell in between.
    pub fn from_cmd(cmd: &Cmd, cwd: &Path) -> Command {
        match cmd {
            Cmd::Shell(line) => Command::shell_line(line.trim(), cwd),
            Cmd::Argv(argv) => {
                let mut parts = argv.iter();
                let mut command = Command::new(parts.next().map(String::as_str).unwrap_or_default(), cwd);
                command.args.extend(parts.map(OsString::from));
                command
            }
        }
    }

    fn shell_line(line: &str, cwd: &Path) -> Command {
        let (program, prefix) = shell();
        let mut command = Command::new(program, cwd);
        command.args.extend(prefix.into_iter().map(OsString::from));
        #[cfg(windows)]
        {
            // With /S, cmd strips exactly the outer quotes and runs the rest as typed, so the line
            // must bypass the normal argument quoting.
            command.raw_tail = Some(OsString::from(format!("\"{line}\"")));
        }
        #[cfg(not(windows))]
        command.args.push(OsString::from(line));
        command.shown = Some(line.to_string());
        command
    }

    /// Adds one argument.
    #[must_use]
    pub fn arg(mut self, arg: impl AsRef<OsStr>) -> Command {
        self.args.push(arg.as_ref().to_os_string());
        self
    }

    /// Adds several arguments.
    #[must_use]
    pub fn args<I, S>(mut self, args: I) -> Command
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        self.args.extend(args.into_iter().map(|a| a.as_ref().to_os_string()));
        self
    }

    /// Sets one environment variable (the rest is inherited).
    #[must_use]
    pub fn env(mut self, key: impl AsRef<OsStr>, value: impl AsRef<OsStr>) -> Command {
        self.env.push((key.as_ref().to_os_string(), Some(value.as_ref().to_os_string())));
        self
    }

    /// Sets several environment variables.
    #[must_use]
    pub fn envs<I, K, V>(mut self, vars: I) -> Command
    where
        I: IntoIterator<Item = (K, V)>,
        K: AsRef<OsStr>,
        V: AsRef<OsStr>,
    {
        self.env.extend(vars.into_iter().map(|(k, v)| (k.as_ref().to_os_string(), Some(v.as_ref().to_os_string()))));
        self
    }

    /// Removes one inherited environment variable.
    #[must_use]
    pub fn env_remove(mut self, key: impl AsRef<OsStr>) -> Command {
        self.env.push((key.as_ref().to_os_string(), None));
        self
    }

    /// Feeds this text to the program's standard input, then closes it.
    #[must_use]
    pub fn stdin_text(mut self, text: impl Into<String>) -> Command {
        self.stdin_text = Some(text.into());
        self
    }

    /// Leaves standard input open for [`Running::take_stdin`] (a harness that talks line by line).
    #[must_use]
    pub fn pipe_stdin(mut self) -> Command {
        self.pipe_stdin = true;
        self
    }

    /// Leaves standard output unread for [`Running::take_stdout`]. It is then not kept in memory
    /// and not written to a file. Standard error is still captured.
    #[must_use]
    pub fn pipe_stdout(mut self) -> Command {
        self.pipe_stdout = true;
        self
    }

    /// The longest the program may run. Past it the whole tree is killed and the run ends as
    /// [`End::TimedOut`].
    #[must_use]
    pub fn timeout(mut self, limit: Duration) -> Command {
        self.timeout = Some(limit);
        self
    }

    /// Also writes all of standard output to this file (parent folders are created).
    #[must_use]
    pub fn stdout_file(mut self, path: impl AsRef<Path>) -> Command {
        self.stdout_file = Some(path.as_ref().to_path_buf());
        self
    }

    /// Also writes all of standard error to this file (parent folders are created).
    #[must_use]
    pub fn stderr_file(mut self, path: impl AsRef<Path>) -> Command {
        self.stderr_file = Some(path.as_ref().to_path_buf());
        self
    }

    /// Limit each captured stream, including streams without log files. The
    /// caller checks the shared guard after waiting, even for a zero exit.
    #[must_use]
    pub fn watch_output(mut self, guard: &OutputGuard) -> Command {
        self.output_guard = Some(guard.clone());
        self
    }

    /// How many bytes of each output stream to keep in memory. It is always the end of the output
    /// that is kept. The default is 1 MiB.
    #[must_use]
    pub fn keep_tail(mut self, bytes: usize) -> Command {
        self.keep_tail = bytes;
        self
    }

    /// The command as one line, for messages.
    pub fn display(&self) -> String {
        if let Some(line) = &self.shown {
            return line.clone();
        }
        std::iter::once(&self.program)
            .chain(self.args.iter())
            .map(|part| {
                let part = part.to_string_lossy();
                if part.is_empty() || part.contains(char::is_whitespace) {
                    format!("\"{part}\"")
                } else {
                    part.into_owned()
                }
            })
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// Runs the program and waits for it. On timeout the whole process tree is killed. Only
    /// failing to start the program at all is an error.
    pub fn run(&self) -> Result<Completed> {
        Ok(self.spawn()?.wait())
    }

    /// Starts the program and returns at once: for servers and harnesses.
    pub fn spawn(&self) -> Result<Running> {
        anyhow::ensure!(!cancelled(), "worker cancelled");
        if !self.cwd.is_dir() {
            return Err(Fault::new(
                "folder-missing",
                format!("the folder to run in does not exist: {}", self.cwd.display()),
            )
            .hint("check the cwd in fast.toml, or create the folder")
            .into());
        }
        if self.program.is_empty() || self.shown.as_deref().is_some_and(|line| line.trim().is_empty()) {
            return Err(Fault::usage("empty-command", "there is no command to run")
                .hint("write the command in fast.toml, for example  run = \"python main.py\"")
                .into());
        }
        let program = self.resolve()?;
        let mut cmd = std::process::Command::new(&program);
        cmd.args(&self.args).current_dir(&self.cwd);
        #[cfg(windows)]
        if let Some(raw) = &self.raw_tail {
            std::os::windows::process::CommandExt::raw_arg(&mut cmd, raw);
        }
        for (key, value) in &self.env {
            match value {
                Some(value) => cmd.env(key, value),
                None => cmd.env_remove(key),
            };
        }
        let feed = self.stdin_text.is_some();
        cmd.stdin(if feed || self.pipe_stdin { std::process::Stdio::piped() } else { std::process::Stdio::null() });
        cmd.stdout(std::process::Stdio::piped());
        cmd.stderr(std::process::Stdio::piped());

        let out_file = open_log(self.stdout_file.as_deref())?;
        let err_file = open_log(self.stderr_file.as_deref())?;

        let started = Instant::now();
        let (tree, pipes) =
            sys::Tree::spawn(&mut cmd).with_context(|| format!("could not start {}", self.display()))?;

        let mut stdin = pipes.stdin;
        if let Some(text) = &self.stdin_text
            && let Some(pipe) = stdin.take()
        {
            feed_stdin(pipe, text.clone());
        }
        let mut stdout = pipes.stdout;
        let mut late_out_file = None;
        let out = if self.pipe_stdout {
            late_out_file = out_file;
            None
        } else {
            stdout.take().map(|pipe| Drain::start(pipe, self.keep_tail, out_file, self.output_guard.clone(), "stdout"))
        };
        let err =
            pipes.stderr.map(|pipe| Drain::start(pipe, self.keep_tail, err_file, self.output_guard.clone(), "stderr"));

        Ok(Running {
            tree,
            started,
            deadline: self.timeout.map(|limit| started + limit),
            stdin,
            stdout,
            out,
            err,
            keep_tail: self.keep_tail,
            output_guard: self.output_guard.clone(),
            late_out_file,
            cause: Cause::Natural,
            exit: None,
            cleaned: false,
        })
    }

    /// The program as a full path, or a fault that says it is missing.
    fn resolve(&self) -> Result<PathBuf> {
        let path_override = self
            .env
            .iter()
            .rev()
            .find(|(key, _)| key.to_string_lossy().eq_ignore_ascii_case("PATH"))
            .map(|(_, value)| value.clone());
        // `which_in` takes `None` to mean "search nowhere", so the inherited PATH must be passed in.
        let search = match path_override {
            Some(Some(paths)) => Some(paths),
            Some(None) => Some(OsString::new()),
            None => Some(std::env::var_os("PATH").unwrap_or_default()),
        };
        ::which::which_in(&self.program, search, &self.cwd).map_err(|_| {
            let name = self.program.to_string_lossy();
            Fault::new("program-not-found", format!("cannot find the program {name}"))
                .hint(format!("install {name}, or make sure it is on your PATH"))
                .into()
        })
    }
}

/// How a run ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum End {
    /// The program exited on its own with this code.
    Exited(i32),
    /// The program was stopped by this signal (Unix only) that we did not send.
    Signaled(i32),
    /// It ran past its time limit and the tree was killed.
    TimedOut,
    /// It was stopped on request with [`Running::kill_tree`].
    Killed,
}

/// I/O charged to a run by the operating system. On Windows this includes file, pipe, network
/// and device transfers across the job. Linux counts block I/O for the leader and the descendants
/// it waited for. Compare only runs with the same accounting scope.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Io {
    /// Bytes charged to reads.
    pub read_bytes: u64,
    /// Bytes charged to writes.
    pub write_bytes: u64,
}

#[cfg(any(target_os = "linux", test))]
impl Io {
    /// Linux's `task_io_get_inblock` and `task_io_get_oublock` use fixed 512-byte units.
    fn from_linux_blocks(input: impl TryInto<u64>, output: impl TryInto<u64>) -> Option<Self> {
        Some(Self {
            read_bytes: input.try_into().ok()?.checked_mul(512)?,
            write_bytes: output.try_into().ok()?.checked_mul(512)?,
        })
    }
}

/// A finished run: how it ended, the end of its output, and what it cost.
#[derive(Debug, Clone, PartialEq)]
pub struct Completed {
    /// How it ended.
    pub end: End,
    /// The end of standard output (see [`Command::keep_tail`]), invalid UTF-8 replaced.
    pub stdout: String,
    /// The end of standard error, invalid UTF-8 replaced.
    pub stderr: String,
    /// Whether the start of standard output was dropped to stay within the tail size.
    pub stdout_truncated: bool,
    /// Whether the start of standard error was dropped to stay within the tail size.
    pub stderr_truncated: bool,
    /// Wall time (from start to the real exit, even if `wait` is called later), CPU time and peak
    /// memory. Windows reports peak concurrent committed memory across the job. Unix uses
    /// `wait4` on the program and descendants it waited for. Linux reports the largest
    /// individual peak RSS within that set, which can miss overlapping child allocations.
    pub sample: RunSample,
    /// Peak resident bytes for the directly launched process alone, when
    /// available. Independent of the workload memory counter in `sample`.
    pub peak_resident_bytes: Option<u64>,
    /// Operating system I/O accounting, when available. See [`Io`] for platform differences.
    pub io: Option<Io>,
    /// Process count including the program itself. Windows counts all processes assigned to
    /// the job. Linux reports a lower bound when a child was seen. None means unknown.
    pub processes: Option<u32>,
    /// How long the program's output or something it had started went on after it ended, which
    /// `sample.wall_s` does not include. A few milliseconds are normal. `None` when that work was
    /// still going when it was stopped. On Unix a process in a session of its own is not seen.
    pub outlived: Option<Duration>,
}

impl Completed {
    /// Whether the program exited on its own with code 0.
    pub fn success(&self) -> bool {
        self.end == End::Exited(0)
    }

    /// What a person needs to see after a failure: the last `max_lines` lines of standard error,
    /// or of standard output when error is empty, or else a sentence saying how it ended.
    pub fn failure_summary(&self, max_lines: usize) -> String {
        for stream in [&self.stderr, &self.stdout] {
            let lines: Vec<&str> = stream.trim().lines().map(str::trim_end).collect();
            if lines.is_empty() {
                continue;
            }
            let from = lines.len().saturating_sub(max_lines.max(1));
            return lines[from..].join("\n");
        }
        match self.end {
            End::Exited(code) => format!("it exited with code {code} and printed nothing"),
            End::Signaled(signal) => format!("it was stopped by signal {signal} and printed nothing"),
            End::TimedOut => format!("it ran out of time after {:.1}s and printed nothing", self.sample.wall_s),
            End::Killed => "it was stopped and printed nothing".to_string(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Cause {
    Natural,
    TimedOut,
    Killed,
}

/// A program that is running now, in its own process tree. Dropping it kills the tree.
#[derive(Debug)]
pub struct Running {
    tree: sys::Tree,
    started: Instant,
    deadline: Option<Instant>,
    stdin: Option<ChildStdin>,
    stdout: Option<ChildStdout>,
    out: Option<Drain>,
    err: Option<Drain>,
    /// What [`Running::wait`] needs to drain a piped standard output nobody took.
    keep_tail: usize,
    output_guard: Option<OutputGuard>,
    late_out_file: Option<std::fs::File>,
    cause: Cause,
    exit: Option<sys::Exit>,
    /// The tree has been killed after the program ended, so there is nothing left to clean up.
    cleaned: bool,
}

impl Running {
    /// The process id of the program (the root of the tree).
    pub fn pid(&self) -> u32 {
        self.tree.pid()
    }

    #[cfg(windows)]
    pub(crate) fn process_ids(&self) -> Vec<u32> {
        self.tree.process_ids()
    }

    #[cfg(windows)]
    pub(crate) fn contains_process(&self, process: std::os::windows::io::BorrowedHandle<'_>) -> bool {
        self.tree.contains_process(process)
    }

    /// The program's standard input, when it was asked for with [`Command::pipe_stdin`].
    pub fn take_stdin(&mut self) -> Option<ChildStdin> {
        self.stdin.take()
    }

    /// The program's standard output, when it was asked for with [`Command::pipe_stdout`].
    pub fn take_stdout(&mut self) -> Option<ChildStdout> {
        self.stdout.take()
    }

    /// How the run ended if it has ended, without waiting. A run past its time limit is killed
    /// here, as in [`Running::wait`].
    pub fn try_wait(&mut self) -> Result<Option<End>> {
        self.wait_timeout(Duration::ZERO)
    }

    /// Waits up to `limit` for the program to end. `None` means it is still running.
    pub fn wait_timeout(&mut self, limit: Duration) -> Result<Option<End>> {
        let until = Instant::now() + limit;
        loop {
            if let Some(exit) = &self.exit {
                return Ok(Some(self.end_of(exit)));
            }
            let now = Instant::now();
            anyhow::ensure!(!cancelled(), "worker cancelled");
            let mut slice = until.saturating_duration_since(now).min(Duration::from_millis(100));
            let mut expired = false;
            if let Some(deadline) = self.deadline {
                let left = deadline.saturating_duration_since(now);
                if left <= slice {
                    slice = left;
                    expired = true;
                }
            }
            match self.tree.wait(Some(slice)).context("could not wait for the program")? {
                Some(exit) => self.record_exit(exit),
                None if expired => self.time_out(),
                None if Instant::now() < until => continue,
                None => return Ok(None),
            }
        }
    }

    /// Kills the program and everything it started. On Unix it is asked to stop first and killed
    /// for good after a second; on Windows the tree is terminated at once. A later
    /// [`Running::wait`] reports [`End::Killed`].
    pub fn kill_tree(&mut self) {
        if self.exit.is_none() {
            match self.tree.wait(Some(Duration::ZERO)) {
                Ok(Some(exit)) => self.record_exit(exit),
                _ => self.cause = Cause::Killed,
            }
        }
        self.tree.kill(Some(KILL_GRACE));
    }

    /// Waits for the program to end (or run out of time), collects its output and what it cost,
    /// and leaves nothing of its tree running.
    ///
    /// A piped standard input that was not taken is closed first, so a program that reads to the
    /// end of its input is not left waiting for ever. A piped standard output that was not taken
    /// is read like a normal one, so a chatty program cannot block on a full pipe.
    pub fn wait(mut self) -> Completed {
        self.stdin = None;
        if let Some(pipe) = self.stdout.take() {
            self.out = Some(Drain::start(
                pipe,
                self.keep_tail,
                self.late_out_file.take(),
                self.output_guard.clone(),
                "stdout",
            ));
        }
        let exit = loop {
            match self.wait_timeout(Duration::from_secs(3600)) {
                Ok(Some(_)) => break self.exit.take().unwrap_or_else(|| self.tree.lost()),
                Ok(None) => {}
                Err(_) => {
                    self.cause = Cause::Killed;
                    self.tree.kill(None);
                    break self.tree.lost();
                }
            }
        };
        let end = self.end_of(&exit);
        let wall_s = exit.at.saturating_duration_since(self.started).as_secs_f64();
        // The program is gone. Give the pipes a moment to drain; if a descendant still holds them
        // open, take the tree down and keep what has arrived.
        let readers = [self.out.as_ref(), self.err.as_ref()];
        let until = Instant::now() + PIPE_GRACE;
        let mut drained = readers.iter().flatten().all(|reader| reader.wait_until(until));
        // Nothing of the program runs any more, so nobody holds the pipes: on a busy machine what it
        // wrote is only late.
        if !drained && self.tree.busy() == Some(false) {
            let until = Instant::now() + PIPE_GRACE_ALONE;
            drained = readers.iter().flatten().all(|reader| reader.wait_until(until));
        }
        if !drained {
            if let Some(guard) = &self.output_guard {
                guard.fail(OutputIssue::Unclosed);
            }
            self.tree.kill(None);
            let until = Instant::now() + PIPE_GRACE_AFTER_KILL;
            for reader in readers.iter().flatten() {
                reader.wait_until(until);
            }
        }
        // A console host or a helper that is closing down ends by itself within this grace.
        let until = Instant::now() + LEFTOVER_GRACE;
        let mut busy = self.tree.busy() == Some(true);
        while busy && Instant::now() < until {
            thread::sleep(Duration::from_millis(2));
            busy = self.tree.busy() == Some(true);
        }
        let outlived = (drained && !busy).then(|| exit.at.elapsed());
        self.tree.kill(None);
        // Descendants may keep working after the leader exits. Read the job's cumulative
        // counters after draining the pipes, while we still hold the job handle.
        let usage = self.tree.usage();
        self.cleaned = true;

        let (stdout, stdout_truncated) = self.out.take().map(Drain::take).unwrap_or_default();
        let (stderr, stderr_truncated) = self.err.take().map(Drain::take).unwrap_or_default();
        let exit_code = match end {
            End::Exited(code) => Some(code),
            _ => None,
        };
        Completed {
            end,
            stdout,
            stderr,
            stdout_truncated,
            stderr_truncated,
            sample: RunSample {
                wall_s,
                cpu_s: usage.cpu_s,
                peak_rss_bytes: usage.peak_rss_bytes,
                exit_code,
                timed_out: end == End::TimedOut,
            },
            peak_resident_bytes: usage.peak_resident_bytes,
            io: usage.io,
            processes: usage.processes,
            outlived,
        }
    }

    fn record_exit(&mut self, exit: sys::Exit) {
        // A slow poll (e.g. GPU setup or a server readiness check) can see a
        // successful exit already queued even though it missed the deadline.
        if self.cause == Cause::Natural && self.deadline.is_some_and(|until| exit.at > until) {
            self.cause = Cause::TimedOut;
            self.tree.kill(None);
        }
        self.exit = Some(exit);
    }

    fn time_out(&mut self) {
        self.cause = Cause::TimedOut;
        self.deadline = None;
        self.tree.kill(Some(KILL_GRACE));
    }

    fn end_of(&self, exit: &sys::Exit) -> End {
        match self.cause {
            Cause::TimedOut => End::TimedOut,
            Cause::Killed => End::Killed,
            Cause::Natural => match (exit.signal, exit.code) {
                (Some(signal), _) => End::Signaled(signal),
                (None, Some(code)) => End::Exited(code),
                (None, None) => End::Killed,
            },
        }
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        if !self.cleaned {
            self.tree.kill(None);
        }
    }
}

/// Opens a log file for appending output to, creating its folders.
fn open_log(path: Option<&Path>) -> Result<Option<std::fs::File>> {
    let Some(path) = path else { return Ok(None) };
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent).with_context(|| format!("could not create {}", parent.display()))?;
    }
    let file = std::fs::File::create(path).with_context(|| format!("could not create {}", path.display()))?;
    Ok(Some(file))
}

/// Writes `text` to the program's input on a thread, then closes it. A program that stops reading
/// early is its own business: the exit status tells the story.
fn feed_stdin(mut pipe: ChildStdin, text: String) {
    // Detached on purpose: it ends when the text is written or the pipe closes.
    drop(thread::spawn(move || {
        let _ = pipe.write_all(text.as_bytes());
    }));
}

/// The end of a stream, within a byte budget.
#[derive(Debug, Default)]
struct Tail {
    bytes: Vec<u8>,
    limit: usize,
    dropped: bool,
}

impl Tail {
    fn new(limit: usize) -> Tail {
        Tail { bytes: Vec::new(), limit, dropped: false }
    }

    fn push(&mut self, chunk: &[u8]) {
        self.bytes.extend_from_slice(chunk);
        // Trimming only when the buffer holds twice the budget keeps the copying amortised.
        if self.bytes.len() > self.limit.saturating_mul(2).max(64 * 1024) {
            self.trim();
        }
    }

    fn trim(&mut self) {
        if self.bytes.len() > self.limit {
            let excess = self.bytes.len() - self.limit;
            self.bytes.drain(..excess);
            self.dropped = true;
        }
    }

    /// The kept text and whether the start was dropped.
    fn finish(&mut self) -> (String, bool) {
        self.trim();
        let mut start = 0;
        if self.dropped {
            // The cut may have landed inside a character: skip its leftover bytes.
            while start < 3 && self.bytes.get(start).is_some_and(|b| b & 0xC0 == 0x80) {
                start += 1;
            }
        }
        (String::from_utf8_lossy(&self.bytes[start..]).into_owned(), self.dropped)
    }
}

/// The first reason the full output of a guarded run could not be collected.
#[derive(Debug)]
pub enum OutputIssue {
    Limit { stream: &'static str, cap: u64 },
    Io { stream: &'static str, error: std::io::Error },
    Unclosed,
}

/// One guard per measurement. Its streams each get the full byte budget.
/// A server and its driver can share the same first failure.
#[derive(Debug, Clone)]
pub struct OutputGuard {
    cap: u64,
    issue: Arc<OnceLock<OutputIssue>>,
}

impl OutputGuard {
    pub fn new(cap: u64) -> Self {
        Self { cap, issue: Arc::default() }
    }

    pub fn issue(&self) -> Option<&OutputIssue> {
        self.issue.get()
    }

    fn fail(&self, issue: OutputIssue) {
        let _ = self.issue.set(issue);
    }
}

/// A thread that reads one stream to its end into a [`Tail`] (and a file, when asked).
#[derive(Debug)]
struct Drain {
    tail: Arc<Mutex<Tail>>,
    /// Disconnects when the thread ends.
    ended: Receiver<()>,
}

impl Drain {
    fn start<R: Read + Send + 'static>(
        mut pipe: R,
        keep: usize,
        mut file: Option<std::fs::File>,
        guard: Option<OutputGuard>,
        stream: &'static str,
    ) -> Drain {
        let tail = Arc::new(Mutex::new(Tail::new(keep)));
        let (alive, ended) = mpsc::channel::<()>();
        let shared = Arc::clone(&tail);
        // Detached on purpose: if a stray descendant keeps the pipe open the thread outlives the
        // run, holding nothing but the buffer.
        drop(thread::spawn(move || {
            let _alive = alive;
            let mut chunk = vec![0_u8; 64 * 1024];
            let mut left = guard.as_ref().map_or(u64::MAX, |g| g.cap);
            loop {
                match pipe.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(n) => {
                        // Enforce the budget before writing. A child can fill a
                        // log and exit entirely between two supervisor polls.
                        let keep = n.min(usize::try_from(left).unwrap_or(usize::MAX));
                        left -= keep as u64;
                        let data = &chunk[..keep];
                        if let Some(f) = file.as_mut()
                            && let Err(error) = f.write_all(data)
                        {
                            if let Some(guard) = &guard {
                                guard.fail(OutputIssue::Io { stream, error });
                                break;
                            }
                            file = None;
                        }
                        if let Ok(mut tail) = shared.lock() {
                            tail.push(data);
                        }
                        if keep < n
                            && let Some(guard) = &guard
                        {
                            guard.fail(OutputIssue::Limit { stream, cap: guard.cap });
                            break;
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                    Err(error) => {
                        if let Some(guard) = &guard {
                            guard.fail(OutputIssue::Io { stream, error });
                        }
                        break;
                    }
                }
            }
            // A waiter may read or hash the log as soon as the channel closes.
            drop(file);
        }));
        Drain { tail, ended }
    }

    /// Waits until `until` for the stream to end. True when it has.
    fn wait_until(&self, until: Instant) -> bool {
        matches!(
            self.ended.recv_timeout(until.saturating_duration_since(Instant::now())),
            Err(mpsc::RecvTimeoutError::Disconnected)
        )
    }

    fn take(self) -> (String, bool) {
        match self.tail.lock() {
            Ok(mut tail) => tail.finish(),
            Err(_) => (String::new(), false),
        }
    }
}

#[cfg(test)]
mod tests;
