//! Windows process trees: one Job Object per command, so the whole tree dies with it and its CPU
//! time, peak memory and I/O can be read from the job.
#![allow(unsafe_code)]

use std::io;
use std::os::windows::io::{AsHandle, AsRawHandle};
use std::os::windows::process::{ChildExt, CommandExt};
use std::process::{Child, ChildStderr, ChildStdin, ChildStdout};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, IsProcessInJob, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_BASIC_ACCOUNTING_INFORMATION, JOBOBJECT_BASIC_AND_IO_ACCOUNTING_INFORMATION,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectBasicAccountingInformation,
    JobObjectBasicAndIoAccountingInformation, JobObjectBasicProcessIdList, JobObjectExtendedLimitInformation,
    QueryInformationJobObject, SetInformationJobObject, TerminateJobObject,
};
use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows_sys::Win32::System::Threading::{CREATE_SUSPENDED, INFINITE, ResumeThread, WaitForSingleObject};

/// How a program ended, as the OS reported it.
#[derive(Debug, Clone, Copy)]
pub(super) struct Exit {
    pub code: Option<i32>,
    pub signal: Option<i32>,
    /// When the program really exited (not when somebody asked about it).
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

/// An owned kernel handle.
#[derive(Debug)]
struct Handle(HANDLE);

// SAFETY: a kernel handle is just an id the kernel looks up; it can be used and closed from any thread.
unsafe impl Send for Handle {}

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: the handle is valid and owned by this value, and is closed exactly once.
        unsafe {
            CloseHandle(self.0);
        }
    }
}

/// A started program and the job that holds its tree.
#[derive(Debug)]
pub(super) struct Tree {
    /// Closing the job kills everything left in it (JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE).
    job: Handle,
    child: Child,
    /// Receives the instant the program exited, from a thread that waits on the process handle.
    exited: Receiver<Instant>,
    exit: Option<Exit>,
}

impl Tree {
    /// Starts `cmd` suspended, puts it in a new job, then lets it run: no code of the program,
    /// and so no process it starts, can ever be outside the job.
    pub fn spawn(cmd: &mut std::process::Command) -> io::Result<(Tree, Pipes)> {
        let job = new_job()?;
        cmd.creation_flags(CREATE_SUSPENDED);
        let mut child = cmd.spawn()?;
        let pipes = Pipes { stdin: child.stdin.take(), stdout: child.stdout.take(), stderr: child.stderr.take() };
        let started = assign_watch_and_resume(&job, &child);
        match started {
            Ok(exited) => Ok((Tree { job, child, exited, exit: None }, pipes)),
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                Err(error)
            }
        }
    }

    pub fn pid(&self) -> u32 {
        self.child.id()
    }

    pub fn process_ids(&self) -> Vec<u32> {
        #[repr(C)]
        struct Ids {
            assigned: u32,
            listed: u32,
            ids: [usize; 128],
        }
        let mut ids = Ids { assigned: 0, listed: 0, ids: [0; 128] };
        // SAFETY: this layout extends the trailing ProcessIdList array and the buffer is writable.
        let ok = unsafe {
            QueryInformationJobObject(
                self.job.0,
                JobObjectBasicProcessIdList,
                (&raw mut ids).cast(),
                size_of_u32::<Ids>(),
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            return Vec::new();
        }
        ids.ids.iter().take(ids.listed as usize).filter_map(|&id| u32::try_from(id).ok()).collect()
    }

    pub fn contains_process(&self, process: std::os::windows::io::BorrowedHandle<'_>) -> bool {
        let mut belongs = 0;
        // SAFETY: both handles are borrowed and the result is writable.
        let ok = unsafe { IsProcessInJob(process.as_raw_handle(), self.job.0, &raw mut belongs) };
        ok != 0 && belongs != 0
    }

    /// Waits up to `limit` (forever for `None`) for the program to exit.
    pub fn wait(&mut self, limit: Option<Duration>) -> io::Result<Option<Exit>> {
        if let Some(exit) = self.exit {
            return Ok(Some(exit));
        }
        let lost = || io::Error::other("the process watcher stopped");
        let at = match limit {
            Some(limit) => match self.exited.recv_timeout(limit) {
                Ok(at) => at,
                Err(RecvTimeoutError::Timeout) => return Ok(None),
                Err(RecvTimeoutError::Disconnected) => return Err(lost()),
            },
            None => self.exited.recv().map_err(|_| lost())?,
        };
        let status =
            self.child.try_wait()?.ok_or_else(|| io::Error::other("the program ended but has no exit status"))?;
        let exit = Exit { code: status.code(), signal: None, at };
        self.exit = Some(exit);
        Ok(Some(exit))
    }

    /// An exit for when the OS could not tell us how the program ended.
    pub fn lost(&self) -> Exit {
        Exit { code: None, signal: None, at: Instant::now() }
    }

    /// Cumulative job counters and the leader's own peak working set.
    pub fn usage(&self) -> Usage {
        let mut usage = Usage { peak_resident_bytes: peak_working_set(&self.child), ..Usage::default() };
        let mut accounting = JOBOBJECT_BASIC_AND_IO_ACCOUNTING_INFORMATION::default();
        // SAFETY: the buffer and its size match JobObjectBasicAndIoAccountingInformation.
        let ok = unsafe {
            QueryInformationJobObject(
                self.job.0,
                JobObjectBasicAndIoAccountingInformation,
                std::ptr::from_mut(&mut accounting).cast(),
                size_of_u32::<JOBOBJECT_BASIC_AND_IO_ACCOUNTING_INFORMATION>(),
                std::ptr::null_mut(),
            )
        };
        let have_cpu = if ok != 0 {
            usage.io = Some(super::Io {
                read_bytes: accounting.IoInfo.ReadTransferCount,
                write_bytes: accounting.IoInfo.WriteTransferCount,
            });
            true
        } else {
            // Preserve CPU reporting if the combined query failed.
            // SAFETY: BasicInfo is a writable JOBOBJECT_BASIC_ACCOUNTING_INFORMATION of the stated size.
            unsafe {
                QueryInformationJobObject(
                    self.job.0,
                    JobObjectBasicAccountingInformation,
                    std::ptr::from_mut(&mut accounting.BasicInfo).cast(),
                    size_of_u32::<JOBOBJECT_BASIC_ACCOUNTING_INFORMATION>(),
                    std::ptr::null_mut(),
                ) != 0
            }
        };
        if have_cpu {
            usage.processes = Some(accounting.BasicInfo.TotalProcesses).filter(|&n| n > 0);
            // The counters are in units of 100 nanoseconds.
            let ticks = accounting.BasicInfo.TotalUserTime.saturating_add(accounting.BasicInfo.TotalKernelTime);
            usage.cpu_s = Some(ticks as f64 / 10_000_000.0);
        }
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        // SAFETY: the buffer is a valid `JOBOBJECT_EXTENDED_LIMIT_INFORMATION` and the size passed is its size.
        let ok = unsafe {
            QueryInformationJobObject(
                self.job.0,
                JobObjectExtendedLimitInformation,
                std::ptr::from_mut(&mut limits).cast(),
                size_of_u32::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>(),
                std::ptr::null_mut(),
            )
        };
        if ok != 0 {
            // PeakProcessMemoryUsed would hide memory spread across concurrent workers.
            usage.peak_rss_bytes = Some(limits.PeakJobMemoryUsed as u64).filter(|&peak| peak > 0);
        }
        usage
    }

    /// Whether anything the program started is still running. `None` when Windows cannot say.
    pub fn busy(&self) -> Option<bool> {
        let mut accounting = JOBOBJECT_BASIC_ACCOUNTING_INFORMATION::default();
        // SAFETY: the buffer and its size match JobObjectBasicAccountingInformation.
        let ok = unsafe {
            QueryInformationJobObject(
                self.job.0,
                JobObjectBasicAccountingInformation,
                std::ptr::from_mut(&mut accounting).cast(),
                size_of_u32::<JOBOBJECT_BASIC_ACCOUNTING_INFORMATION>(),
                std::ptr::null_mut(),
            )
        };
        (ok != 0).then_some(accounting.ActiveProcesses > 0)
    }

    /// Terminates every process in the job. Windows has no gentle signal for a console program,
    /// so the grace period is not used.
    pub fn kill(&mut self, _grace: Option<Duration>) {
        // SAFETY: the job handle is valid while `self` lives. Failure means the job is already empty.
        unsafe {
            TerminateJobObject(self.job.0, 1);
        }
    }
}

/// Windows retains the high-water mark after exit while the process handle
/// is open. Query once at teardown, avoiding sampling gaps and PID reuse.
fn peak_working_set(child: &Child) -> Option<u64> {
    let cb = size_of_u32::<PROCESS_MEMORY_COUNTERS>();
    let mut counters = PROCESS_MEMORY_COUNTERS { cb, ..Default::default() };
    // SAFETY: the child owns the handle throughout the call. The writable
    // buffer and its byte size both match PROCESS_MEMORY_COUNTERS.
    let ok = unsafe { K32GetProcessMemoryInfo(child.as_raw_handle(), &raw mut counters, cb) };
    (ok != 0 && counters.PeakWorkingSetSize > 0).then_some(counters.PeakWorkingSetSize as u64)
}

/// The size of `T` as the `u32` the Windows API wants.
fn size_of_u32<T>() -> u32 {
    u32::try_from(size_of::<T>()).unwrap_or(u32::MAX)
}

/// A new job that kills its processes when its last handle closes.
fn new_job() -> io::Result<Handle> {
    // SAFETY: no security attributes and no name: an anonymous job owned by this process.
    let raw = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
    if raw.is_null() {
        return Err(io::Error::last_os_error());
    }
    let job = Handle(raw);
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    // SAFETY: the buffer is a valid `JOBOBJECT_EXTENDED_LIMIT_INFORMATION` and the size passed is its size.
    let ok = unsafe {
        SetInformationJobObject(
            job.0,
            JobObjectExtendedLimitInformation,
            std::ptr::from_ref(&limits).cast(),
            size_of_u32::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>(),
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(job)
}

/// Puts the suspended `child` in `job`, starts the thread that notes the instant it exits, then
/// resumes its only thread.
fn assign_watch_and_resume(job: &Handle, child: &Child) -> io::Result<Receiver<Instant>> {
    // SAFETY: both handles are valid: the job is owned by the caller, the process by `child`.
    if unsafe { AssignProcessToJobObject(job.0, child.as_raw_handle()) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let process = child.as_handle().try_clone_to_owned()?;
    let (send, exited) = mpsc::channel();
    // Ends when the program does: dropping the tree kills the job, so it never waits forever.
    thread::Builder::new().name("fa-sys-watcher".into()).spawn(move || {
        // SAFETY: `process` is an owned, valid process handle that stays open for the whole call.
        unsafe {
            WaitForSingleObject(process.as_raw_handle(), INFINITE);
        }
        let _ = send.send(Instant::now());
    })?;
    // Rust retains the primary thread returned by CreateProcessW. A system-wide
    // thread snapshot here would charge unrelated machine load to every run.
    // SAFETY: the suspended child's main thread handle is valid for this borrow.
    if unsafe { ResumeThread(child.main_thread_handle().as_raw_handle()) } == u32::MAX {
        return Err(io::Error::last_os_error());
    }
    Ok(exited)
}
