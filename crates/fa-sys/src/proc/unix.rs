//! Unix process trees: one process group per command, killed with signals, measured with `wait4`.
//!
//! CPU time, peak memory and Linux block I/O come from `wait4` on the group leader. Orphaned
//! descendants are excluded. Linux peak RSS is the largest individual peak in the group of
//! waited-for processes. A separate bounded observation can positively identify child work.
#![allow(unsafe_code)]

use std::io;
use std::os::unix::process::CommandExt;
use std::process::{ChildStderr, ChildStdin, ChildStdout};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

/// How a program ended, as the OS reported it.
#[derive(Debug, Clone, Copy)]
pub(super) struct Exit {
    pub code: Option<i32>,
    pub signal: Option<i32>,
    /// When the program really exited (the reaper thread notes it).
    pub at: Instant,
}

/// What a run cost, where the OS says.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct Usage {
    pub cpu_s: Option<f64>,
    pub peak_rss_bytes: Option<u64>,
    pub peak_resident_bytes: Option<u64>,
    pub io: Option<super::Io>,
    pub processes: Option<u32>,
}

/// The pipes of a freshly started program.
#[derive(Debug)]
pub(super) struct Pipes {
    pub stdin: Option<ChildStdin>,
    pub stdout: Option<ChildStdout>,
    pub stderr: Option<ChildStderr>,
}

#[derive(Debug, Clone, Copy)]
struct Reaped {
    exit: Exit,
    usage: Usage,
}

/// The root of a process group.
#[derive(Debug)]
pub(super) struct Tree {
    pid: u32,
    reaped: Receiver<io::Result<Reaped>>,
    done: Option<Reaped>,
    #[cfg(target_os = "linux")]
    children: ChildWatch,
}

// Piggyback on the existing wait timeouts, including for callers that poll rapidly.
// Avoid another watcher thread, scanning all system PIDs or reading a large child list.
#[cfg(target_os = "linux")]
#[derive(Debug)]
struct ChildWatch {
    checked: Instant,
    seen: bool,
}

#[cfg(target_os = "linux")]
impl ChildWatch {
    fn poll(&mut self, pid: u32) {
        use std::io::Read;

        if self.seen || self.checked.elapsed() < Duration::from_millis(100) {
            return;
        }
        self.checked = Instant::now();
        let Ok(tasks) = std::fs::read_dir(format!("/proc/{pid}/task")) else { return };
        // A child is listed under the thread that spawned it. Bound work even on
        // machines with hundreds of threads. Missing children files or short-lived
        // processes leave the count unknown; a negative poll never proves solitude.
        self.seen = tasks.take(16).flatten().any(|task| {
            let mut first = [0];
            std::fs::File::open(task.path().join("children")).and_then(|mut file| file.read_exact(&mut first)).is_ok()
                && first[0].is_ascii_digit()
        });
    }
}

impl Tree {
    /// Starts `cmd` as the leader of a new process group.
    pub fn spawn(cmd: &mut std::process::Command) -> io::Result<(Tree, Pipes)> {
        cmd.process_group(0);
        let mut child = cmd.spawn()?;
        let pipes = Pipes { stdin: child.stdin.take(), stdout: child.stdout.take(), stderr: child.stderr.take() };
        let pid = child.id();
        // The standard library's handle is only kept for its pipes: reaping is done here, with
        // `wait4`, because that is the only call that reports the CPU time and peak memory of the
        // program and of the descendants it waited for.
        drop(child);
        let (send, reaped) = mpsc::channel();
        if let Err(error) = thread::Builder::new().name("fa-sys-reaper".into()).spawn(move || {
            let _ = send.send(reap(pid));
        }) {
            // A thread limit must not leave the command running unsupervised.
            if let Ok(group) = i32::try_from(pid)
                && group > 1
            {
                signal_group(group, libc::SIGKILL);
            }
            let _ = reap(pid);
            return Err(error);
        }
        let tree = Tree {
            pid,
            reaped,
            done: None,
            #[cfg(target_os = "linux")]
            children: ChildWatch { checked: Instant::now(), seen: false },
        };
        Ok((tree, pipes))
    }

    pub fn pid(&self) -> u32 {
        self.pid
    }

    /// Waits up to `limit` (forever for `None`) for the program to exit.
    pub fn wait(&mut self, limit: Option<Duration>) -> io::Result<Option<Exit>> {
        if let Some(done) = &self.done {
            return Ok(Some(done.exit));
        }
        let received = match limit {
            Some(limit) => match self.reaped.recv_timeout(limit) {
                Ok(message) => message,
                Err(RecvTimeoutError::Timeout) => {
                    #[cfg(target_os = "linux")]
                    self.children.poll(self.pid);
                    return Ok(None);
                }
                Err(RecvTimeoutError::Disconnected) => return Err(io::Error::other("the process reaper stopped")),
            },
            None => self.reaped.recv().map_err(|_| io::Error::other("the process reaper stopped"))?,
        };
        let done = received?;
        self.done = Some(done);
        Ok(Some(done.exit))
    }

    /// An exit for when the OS could not tell us how the program ended.
    pub fn lost(&self) -> Exit {
        Exit { code: None, signal: None, at: Instant::now() }
    }

    /// What the program cost; empty until it has exited.
    pub fn usage(&self) -> Usage {
        let usage = self.done.map(|d| d.usage).unwrap_or_default();
        #[cfg(target_os = "linux")]
        if self.children.seen {
            return Usage { processes: Some(2), ..usage };
        }
        usage
    }

    /// Whether anything the program started is still running in its group. A process that made a
    /// session of its own is not seen.
    pub fn busy(&self) -> Option<bool> {
        self.group().map(group_alive)
    }

    /// Kills the whole group. With a grace period the group is asked to stop first (SIGTERM) and
    /// killed for good when the period ends or when everything in it has gone, whichever is first.
    pub fn kill(&mut self, grace: Option<Duration>) {
        let Some(group) = self.group() else { return };
        // A group id is only ours while something is left in it: once the leader has been reaped
        // and the group is empty, the number could belong to somebody else.
        if !group_alive(group) {
            return;
        }
        if let Some(grace) = grace {
            let until = Instant::now() + grace;
            signal_group(group, libc::SIGTERM);
            let _ = self.wait(Some(grace));
            while Instant::now() < until && group_alive(group) {
                thread::sleep(Duration::from_millis(10));
            }
        }
        if group_alive(group) {
            signal_group(group, libc::SIGKILL);
        }
    }

    /// The process group id, as a signed number for `kill`.
    fn group(&self) -> Option<i32> {
        i32::try_from(self.pid).ok().filter(|pid| *pid > 1)
    }
}

/// Sends `signal` to every process of the group.
fn signal_group(group: i32, signal: i32) {
    // SAFETY: `kill` only sends a signal. A negative pid addresses the process group `group`,
    // which this crate created for the program (its leader's pid), never our own group.
    unsafe {
        libc::kill(-group, signal);
    }
}

/// Whether any process is left in the group.
fn group_alive(group: i32) -> bool {
    // SAFETY: signal 0 only checks that the group can be signalled; nothing is sent.
    let result = unsafe { libc::kill(-group, 0) };
    result == 0 || io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

/// A helper can start and finish between all live polls. Wait for the
/// leader's exit without releasing its PID, then check for accounting left
/// by reaped children. Always fall back to wait4 if this is unavailable.
#[cfg(target_os = "linux")]
fn exit_snapshot(pid: u32) -> Option<(Instant, bool)> {
    use std::io::Read;
    let mut info = std::mem::MaybeUninit::<libc::siginfo_t>::uninit();
    loop {
        // SAFETY: this is our own child. waitid writes to a valid buffer,
        // WNOWAIT keeps it waitable, and its status is collected by wait4.
        if unsafe { libc::waitid(libc::P_PID, pid, info.as_mut_ptr(), libc::WEXITED | libc::WNOWAIT) } == 0 {
            break;
        }
        if io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
            return None;
        }
    }
    let at = Instant::now();
    let mut stat = [0; 4096];
    let children = std::fs::File::open(format!("/proc/{pid}/stat"))
        .and_then(|mut file| file.read(&mut stat))
        .is_ok_and(|n| super::waited_for_children(&stat[..n]));
    Some((at, children))
}

/// Blocks until the child `pid` ends, and reports how and what it cost.
fn reap(pid: u32) -> io::Result<Reaped> {
    #[cfg(target_os = "linux")]
    let snapshot = exit_snapshot(pid);
    let pid = libc::pid_t::try_from(pid).map_err(io::Error::other)?;
    let mut status: libc::c_int = 0;
    // SAFETY: an all-zero `rusage` is a valid value (plain integers).
    let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
    loop {
        // SAFETY: `status` and `usage` are valid for writes for the whole call, and `pid` is our own child.
        let result = unsafe { libc::wait4(pid, &mut status, 0, &mut usage) };
        if result == pid {
            break;
        }
        let error = io::Error::last_os_error();
        if result == -1 && error.kind() == io::ErrorKind::Interrupted {
            continue;
        }
        return Err(error);
    }
    #[cfg(target_os = "linux")]
    let (at, children) = snapshot.unwrap_or_else(|| (Instant::now(), false));
    #[cfg(not(target_os = "linux"))]
    let (at, children) = (Instant::now(), false);
    let (code, signal) = if libc::WIFEXITED(status) {
        (Some(libc::WEXITSTATUS(status)), None)
    } else if libc::WIFSIGNALED(status) {
        (None, Some(libc::WTERMSIG(status)))
    } else {
        (None, None)
    };
    let seconds = |t: libc::timeval| t.tv_sec as f64 + t.tv_usec as f64 / 1_000_000.0;
    let cpu_s = seconds(usage.ru_utime) + seconds(usage.ru_stime);
    // `ru_maxrss` is in bytes on macOS and in kibibytes everywhere else.
    let unit: u64 = if cfg!(any(target_os = "macos", target_os = "ios")) { 1 } else { 1024 };
    let peak = u64::try_from(usage.ru_maxrss).unwrap_or(0).saturating_mul(unit);
    #[cfg(target_os = "linux")]
    let io = linux_io(&usage);
    #[cfg(not(target_os = "linux"))]
    let io = None;
    Ok(Reaped {
        exit: Exit { code, signal, at },
        usage: Usage {
            cpu_s: Some(cpu_s),
            peak_rss_bytes: (peak > 0).then_some(peak),
            // wait4 may include waited descendants. Live RSS polling can
            // miss the last peak, so no leader-only counter is available.
            peak_resident_bytes: None,
            io,
            processes: children.then_some(2),
        },
    })
}

#[cfg(target_os = "linux")]
fn linux_io(usage: &libc::rusage) -> Option<super::Io> {
    // Kernels built without CONFIG_TASK_IO_ACCOUNTING always return two zeroes. The same
    // option exposes /proc/self/io. Check for it once if we ever see an ambiguous zero.
    static ACCOUNTING: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if usage.ru_inblock == 0
        && usage.ru_oublock == 0
        && !ACCOUNTING.get_or_init(|| std::path::Path::new("/proc/self/io").is_file())
    {
        return None;
    }
    super::Io::from_linux_blocks(usage.ru_inblock, usage.ru_oublock)
}
