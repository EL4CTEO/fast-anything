//! Where a native program spends its time on Windows, for compilers whose own profiler only runs
//! elsewhere: its threads are stopped for an instant, again and again, and their call stacks read.
#![allow(unsafe_code)]

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::sync::mpsc::Receiver;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use anyhow::{Result, ensure};
use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::Diagnostics::Debug::{
    CONTEXT, GetThreadContext, IMAGEHLP_LINEW64, ReadProcessMemory, STACKFRAME64, SYMBOL_INFOW, SYMOPT_DEFERRED_LOADS,
    SYMOPT_FAIL_CRITICAL_ERRORS, SYMOPT_LOAD_LINES, StackWalk64, SymCleanup, SymFromAddrW, SymFunctionTableAccess64,
    SymGetLineFromAddrW64, SymGetModuleBase64, SymInitializeW, SymRefreshModuleList, SymSetOptions,
};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
};
use windows_sys::Win32::System::ProcessStatus::K32EnumProcessModules;
use windows_sys::Win32::System::Threading::{
    GetCurrentThread, GetThreadPriority, GetThreadTimes, OpenProcess, OpenThread, PROCESS_QUERY_INFORMATION,
    PROCESS_VM_READ, ResumeThread, SetThreadPriority, SuspendThread, THREAD_GET_CONTEXT, THREAD_PRIORITY_HIGHEST,
    THREAD_QUERY_INFORMATION, THREAD_SUSPEND_RESUME,
};
use windows_sys::Win32::System::WindowsProgramming::{QueryProcessCycleTime, QueryThreadCycleTime};

use crate::proc::{Command, Completed};

mod children;
pub use children::ChildMonitor;

/// Frames read of one stack. The rest of a deeper one is left out at the outer end.
const DEPTH: usize = 192;
const NAME: usize = 1024;
/// Being stopped and started again costs a waiting thread some thousands of cycles by itself. One
/// that works spends millions between two looks.
const BUSY: u64 = 200_000;
const PAUSE: Duration = Duration::from_millis(1);

/// The most time one look counts for. The next one can come late when every core is busy, and then
/// says little about all that went on since.
const LATE: Duration = Duration::from_millis(50);

/// The stacks a run was seen in, outermost function first, and the microseconds each stands for.
///
/// A look stands for the time since the one before, and the threads that worked at that moment share
/// it. So the counts add up to the time that passed and not to the work of all threads: a second in
/// which one thread works is worth as much as a second in which eight do.
#[derive(Debug, Default)]
pub struct Stacks {
    pub counts: BTreeMap<Vec<String>, u64>,
    /// How many stacks were read.
    pub samples: u64,
    /// Cycles between two readings on one thread ending with a busy stack, and process cycles
    /// at exit. A first reading covers the thread's life so far and does not qualify.
    pub thread_cycles: Option<(u64, u64)>,
    /// Looks at a moment when no thread worked: the program waited for a disk, another program or the
    /// clock. Each is the stack of the thread that says best what for. They are part of `lines` and of
    /// `samples`, and not of `counts`. Counted as those are.
    pub waits: BTreeMap<Vec<String>, u64>,
    /// A source file and line of each function, where the symbol file knows it: the line it starts at,
    /// or for one the compiler put into its caller, a line inside it.
    pub places: HashMap<String, (String, u32)>,
    /// For each function, the places it was at: its own line that ran, or the one with the call that
    /// was not over yet. A function that calls itself counts where it was last.
    pub lines: HashMap<String, BTreeMap<(String, u32), u64>>,
}

/// A frame and the place in its source it was at.
type Frame = (String, Place);
type Place = Option<(String, u32)>;

/// dbghelp may only be used by one thread at a time.
static DBGHELP: Mutex<()> = Mutex::new(());

#[derive(Debug)]
struct Handle(HANDLE);

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: the handle is valid, owned by this value and closed once.
        unsafe { CloseHandle(self.0) };
    }
}

/// The symbols of one process, forgotten again at the end.
struct Symbols<'a>(&'a Handle);

impl Drop for Symbols<'_> {
    fn drop(&mut self) {
        // SAFETY: made for this handle by `SymInitializeW`, and dropped before the handle.
        unsafe { SymCleanup(self.0.0) };
    }
}

#[repr(C, align(16))]
struct Registers(CONTEXT);

#[derive(Debug)]
struct Thread {
    handle: Handle,
    cycles: u64,
    /// When it started. The first one is the program's own.
    born: u64,
}

/// Runs `command` to its end and reads the stack of every busy thread about once a millisecond.
/// Names come from the `.pdb` beside `program`, exactly as the compiler wrote them. A symbol file
/// may leave out functions other files cannot call: where the linker wrote a `map`, it is asked
/// first for the program's own code.
pub fn run(command: &Command, program: &Path, map: Option<&Path>) -> Result<(Completed, Stacks)> {
    let map = match map {
        Some(path) => read_map(&std::fs::read_to_string(path)?),
        None => Vec::new(),
    };
    let _alone = DBGHELP.lock().unwrap_or_else(PoisonError::into_inner);
    let mut running = command.spawn()?;
    let pid = running.pid();
    // SAFETY: plain values in, a handle or null out.
    let process = Handle(unsafe { OpenProcess(PROCESS_QUERY_INFORMATION | PROCESS_VM_READ, 0, pid) });
    ensure!(!process.0.is_null(), "the program ended before it could be watched");
    let folder: Vec<u16> =
        program.parent().unwrap_or(Path::new(".")).to_string_lossy().encode_utf16().chain([0]).collect();
    // SAFETY: the options are flags. The path ends in a zero and outlives the call. Naming it keeps
    // dbghelp away from the symbol servers the user may have set in the environment.
    let ready = unsafe {
        SymSetOptions(SYMOPT_DEFERRED_LOADS | SYMOPT_FAIL_CRITICAL_ERRORS | SYMOPT_LOAD_LINES);
        SymInitializeW(process.0, folder.as_ptr(), 0)
    };
    ensure!(ready != 0, "Windows could not read the program's symbols");
    let symbols = Symbols(&process);

    let mut threads: HashMap<u32, Thread> = HashMap::new();
    // For each stack the time it stands for and how often it was read.
    let mut seen: HashMap<Vec<u64>, (u64, u64)> = HashMap::new();
    let mut listed: Option<Instant> = None;
    let mut refreshed: Option<(Instant, Duration)> = None;
    let mut home = 0;
    let mut waits: HashMap<Vec<u64>, (u64, u64)> = HashMap::new();
    let mut asleep: HashMap<u64, bool> = HashMap::new();
    let mut last = Instant::now();
    let mut paused = Duration::ZERO;
    let mut checked_cycles = 0u64;
    COPY.take();
    let lists = list_threads(pid);
    let ahead = Ahead::new();
    while running.wait_timeout(Duration::ZERO)?.is_none() {
        // Waiting for the process itself would take a whole tick of the clock, 15 ms.
        std::thread::sleep(PAUSE);
        if listed.is_none_or(|at| at.elapsed() > Duration::from_millis(50)) {
            // Reading the module list takes tens of milliseconds, and few programs load a library late.
            if refreshed.is_none_or(|(at, wait)| at.elapsed() > wait) {
                // SAFETY: the handle is open and dbghelp knows it.
                unsafe { SymRefreshModuleList(process.0) };
                let wait = refreshed.map_or(Duration::from_millis(100), |(_, wait)| wait * 4);
                if home == 0 {
                    home = first_module(&process);
                }
                refreshed = Some((Instant::now(), wait));
            }
            listed = Some(Instant::now());
        }
        if let Some(alive) = lists.try_iter().last() {
            follow(&alive, &mut threads);
            // Reading a large symbol file takes a while. The program waits for it once, or the
            // start of a short run would go by unseen.
            if home != 0 && paused.is_zero() {
                paused = load(&process, home, &threads).max(Duration::from_nanos(1));
                last = Instant::now();
            }
        }
        let mut busy = Vec::new();
        for thread in threads.values_mut() {
            // The innermost frame says whether the thread worked or had just gone to wait.
            let before = thread.cycles;
            if worked(thread)
                && let Some(stack) = read(&process, thread)
                && !sleeps(&process, &stack, &mut asleep)
            {
                if before != 0 {
                    checked_cycles = checked_cycles.saturating_add(thread.cycles.saturating_sub(before));
                }
                busy.push(stack);
            }
        }
        let since = std::mem::replace(&mut last, Instant::now()).elapsed().min(LATE);
        let part = (u64::try_from(since.as_micros()).unwrap_or(0) / (busy.len() as u64).max(1)).max(1);
        if busy.is_empty()
            && let Some(stack) = waiting(&process, &threads, &mut asleep)
        {
            count(&mut waits, stack, part);
        }
        for stack in busy {
            count(&mut seen, stack, part);
        }
    }
    drop(ahead);
    let mut done = running.wait();
    done.sample.wall_s = (done.sample.wall_s - paused.as_secs_f64()).max(0.0);
    let mut process_cycles = 0;
    // SAFETY: the process handle remains open with query rights and the counter is writable.
    let counted = unsafe { QueryProcessCycleTime(process.0, &raw mut process_cycles) } != 0;

    let file = std::fs::File::open(program.with_extension("pdb")).ok();
    let data = file
        .and_then(|file| pdb_addr2line::pdb::PDB::open(file).ok())
        .and_then(|pdb| pdb_addr2line::ContextPdbData::try_from_pdb(pdb).ok());
    let nested = data.as_ref().and_then(|data| data.make_context().ok());
    let mut names: HashMap<u64, Vec<Frame>> = HashMap::new();
    let mut stacks = Stacks {
        thread_cycles: (counted && process_cycles > 0 && checked_cycles <= process_cycles)
            .then_some((checked_cycles, process_cycles)),
        ..Stacks::default()
    };
    let mut places = HashMap::new();
    let work = seen.into_iter().map(|(stack, count)| (stack, count, true));
    for (stack, (count, times), worked) in work.chain(waits.into_iter().map(|(stack, count)| (stack, count, false))) {
        let frames: Vec<Frame> = stack
            .iter()
            .enumerate()
            .rev()
            .flat_map(|(depth, &address)| {
                // A return address is the instruction after the call, which may be the next function.
                let at = if depth == 0 { address } else { address.saturating_sub(1) };
                names
                    .entry(at)
                    .or_insert_with(|| {
                        // SAFETY: the handle is open and dbghelp knows it.
                        let own = home != 0 && unsafe { SymGetModuleBase64(process.0, at) } == home;
                        let known = own.then(|| mapped(&map, at - home)).flatten();
                        if let Some(name) = known {
                            return vec![(name, place(&process, at))];
                        }
                        let (name, start) = name(&process, at);
                        if !own {
                            return vec![(name, None)];
                        }
                        if let Some(place) = place(&process, start) {
                            places.entry(name.clone()).or_insert(place);
                        }
                        let rva = u32::try_from(at - home).ok();
                        let (outer, inner) = nested
                            .as_ref()
                            .zip(rva)
                            .and_then(|(symbols, at)| inlined(symbols, at))
                            .unwrap_or_else(|| (place(&process, at), Vec::new()));
                        for (name, place) in &inner {
                            if let Some(place) = place {
                                places.entry(name.clone()).or_insert_with(|| place.clone());
                            }
                        }
                        let mut frames = vec![(name, outer)];
                        frames.extend(inner);
                        frames
                    })
                    .clone()
            })
            .collect();
        let mut seen = HashSet::new();
        for (name, place) in frames.iter().rev() {
            if let Some(place) = place
                && seen.insert(name)
            {
                *stacks.lines.entry(name.clone()).or_default().entry(place.clone()).or_default() += count;
            }
        }
        let frames = frames.into_iter().map(|(name, _)| name).collect();
        let kind = if worked { &mut stacks.counts } else { &mut stacks.waits };
        *kind.entry(frames).or_default() += count;
        stacks.samples += times;
    }
    stacks.places = places;
    drop(symbols);
    Ok((done, stacks))
}

/// Puts the thread that looks before the ones it looks at, which may keep every core busy. It
/// sleeps between two looks.
struct Ahead(i32);

impl Ahead {
    fn new() -> Ahead {
        // SAFETY: the pseudo handle of this thread is always valid.
        unsafe {
            let before = GetThreadPriority(GetCurrentThread());
            SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
            Ahead(before)
        }
    }
}

impl Drop for Ahead {
    fn drop(&mut self) {
        // SAFETY: as above.
        unsafe { SetThreadPriority(GetCurrentThread(), self.0) };
    }
}

/// Reads the program's own symbols while its threads stand still, and says how long they stood.
fn load(process: &Handle, home: u64, threads: &HashMap<u32, Thread>) -> Duration {
    let start = Instant::now();
    // SAFETY: the handles carry the right to suspend.
    let still: Vec<&Thread> =
        threads.values().filter(|thread| unsafe { SuspendThread(thread.handle.0) } != u32::MAX).collect();
    name(process, home);
    for thread in still {
        // SAFETY: undoes the one suspension above.
        unsafe { ResumeThread(thread.handle.0) };
    }
    start.elapsed()
}

/// The stack that tells what the program waits for while none of its threads works: that of a thread
/// inside a call that does something, such as opening a file, or else that of its first thread. The
/// threads Windows keeps ready for work started in the same instant and say nothing.
fn waiting(process: &Handle, threads: &HashMap<u32, Thread>, asleep: &mut HashMap<u64, bool>) -> Option<Vec<u64>> {
    let mut main: Option<((bool, u64), Vec<u64>)> = None;
    for thread in threads.values() {
        let Some(stack) = read(process, thread) else { continue };
        if !sleeps(process, &stack, asleep) {
            return Some(stack);
        }
        let spare = stack.first().is_some_and(|&at| name(process, at).0.ends_with("ViaWorkerFactory"));
        let order = (spare, thread.born);
        if main.as_ref().is_none_or(|(least, _)| order < *least) {
            main = Some((order, stack));
        }
    }
    main.map(|(_, stack)| stack)
}

/// Whether the innermost frame of a stack is a call a thread sleeps in.
fn sleeps(process: &Handle, stack: &[u64], asleep: &mut HashMap<u64, bool>) -> bool {
    stack.first().is_some_and(|&at| *asleep.entry(at).or_insert_with(|| waits(&name(process, at).0)))
}

fn count(stacks: &mut HashMap<Vec<u64>, (u64, u64)>, stack: Vec<u64>, part: u64) {
    let row = stacks.entry(stack).or_default();
    row.0 += part;
    row.1 += 1;
}

/// Whether a function of Windows is one a thread sleeps in: it was seen on its way in or out, and
/// the time until it wakes is nobody's work.
fn waits(name: &str) -> bool {
    let Some(call) = name.strip_prefix("Zw").or_else(|| name.strip_prefix("Nt")) else { return false };
    call.starts_with("WaitFor")
        || call.starts_with("SignalAndWait")
        || matches!(
            call,
            "DelayExecution"
                | "YieldExecution"
                | "RemoveIoCompletion"
                | "RemoveIoCompletionEx"
                | "AlertThreadByThreadId"
        )
}

/// The functions of a linker map, by their distance from the start of the program.
fn read_map(text: &str) -> Vec<(u64, String)> {
    let hex = |digits: &str| u64::from_str_radix(digits, 16).ok();
    let base =
        text.lines().find_map(|line| hex(line.trim().strip_prefix("Preferred load address is ")?.trim())).unwrap_or(0);
    let mut found: Vec<(u64, String)> = text
        .lines()
        .filter_map(|line| {
            // ` 0001:000027c0       name 00000001400037c0     file.o`
            let (section, rest) = line.trim().split_once(' ')?;
            section.split_once(':').filter(|(s, o)| s.len() == 4 && o.len() == 8)?;
            let mut end = 0;
            for word in rest.split_inclusive(' ') {
                let digits = word.trim();
                if end > 0 && digits.len() == 16 && hex(digits).is_some_and(|at| at >= base) {
                    let name = rest[..end].trim();
                    return (!name.is_empty()).then(|| Some((hex(digits)? - base, name.to_owned())))?;
                }
                end += word.len();
            }
            None
        })
        .collect();
    found.sort();
    found
}

fn mapped(map: &[(u64, String)], at: u64) -> Option<String> {
    let next = map.partition_point(|(start, _)| *start <= at);
    map.get(next.checked_sub(1)?).map(|(_, name)| name.clone())
}

/// Where the program itself was loaded, or 0 while Windows cannot say yet.
fn first_module(process: &Handle) -> u64 {
    let mut module = std::ptr::null_mut();
    let mut needed = 0;
    let room = size_u32::<windows_sys::Win32::Foundation::HMODULE>();
    // SAFETY: the handle is open and there is room for the one entry asked for.
    let ok = unsafe { K32EnumProcessModules(process.0, &raw mut module, room, &raw mut needed) };
    if ok == 0 { 0 } else { module as u64 }
}

/// Lists the threads of the process on a thread of its own, until nobody listens: Windows goes
/// through every thread of the machine for it, which takes tens of milliseconds.
fn list_threads(pid: u32) -> Receiver<Vec<u32>> {
    let (send, lists) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        while find_threads(pid).is_none_or(|alive| send.send(alive).is_ok()) {
            std::thread::sleep(Duration::from_millis(20));
        }
    });
    lists
}

/// The threads the process has now.
fn find_threads(pid: u32) -> Option<Vec<u32>> {
    // SAFETY: plain values in, a handle out.
    let raw = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) };
    if raw == INVALID_HANDLE_VALUE {
        return None;
    }
    let list = Handle(raw);
    let mut entry = THREADENTRY32 { dwSize: size_u32::<THREADENTRY32>(), ..THREADENTRY32::default() };
    let mut alive = Vec::new();
    // SAFETY: the snapshot is open and the entry says its own size.
    let mut more = unsafe { Thread32First(list.0, &raw mut entry) } != 0;
    while more {
        if entry.th32OwnerProcessID == pid {
            alive.push(entry.th32ThreadID);
        }
        // SAFETY: as above.
        more = unsafe { Thread32Next(list.0, &raw mut entry) } != 0;
    }
    Some(alive)
}

/// Drops the threads that ended and opens the new ones.
fn follow(alive: &[u32], threads: &mut HashMap<u32, Thread>) {
    threads.retain(|id, _| alive.contains(id));
    for &id in alive {
        if threads.contains_key(&id) {
            continue;
        }
        let access = THREAD_SUSPEND_RESUME | THREAD_GET_CONTEXT | THREAD_QUERY_INFORMATION;
        // SAFETY: plain values in, a handle or null out.
        let handle = unsafe { OpenThread(access, 0, id) };
        if !handle.is_null() {
            let handle = Handle(handle);
            let born = born(&handle);
            threads.insert(id, Thread { handle, cycles: 0, born });
        }
    }
}

/// When a thread started, or the end of time where Windows does not say.
fn born(thread: &Handle) -> u64 {
    let [mut start, mut end, mut kernel, mut user] = [FILETIME::default(); 4];
    // SAFETY: the handle is open and the four records outlive the call.
    let known = unsafe { GetThreadTimes(thread.0, &raw mut start, &raw mut end, &raw mut kernel, &raw mut user) } != 0;
    if known { u64::from(start.dwHighDateTime) << 32 | u64::from(start.dwLowDateTime) } else { u64::MAX }
}

/// Whether the thread did anything since the last look.
fn worked(thread: &mut Thread) -> bool {
    let mut cycles = 0;
    // SAFETY: the thread handle is open and the counter outlives the call.
    if unsafe { QueryThreadCycleTime(thread.handle.0, &raw mut cycles) } == 0 {
        return false;
    }
    let spent = cycles.saturating_sub(thread.cycles);
    thread.cycles = cycles;
    spent >= BUSY
}

/// The addresses on the thread's stack, innermost first.
fn read(process: &Handle, thread: &Thread) -> Option<Vec<u64>> {
    // SAFETY: the handle carries the right to suspend; it is resumed below on every path.
    if unsafe { SuspendThread(thread.handle.0) } == u32::MAX {
        return None;
    }
    // Only the copy is taken while the thread stands still. Its frames are found afterwards.
    let mut registers = Registers(CONTEXT::default());
    let machine = platform::prepare(&mut registers.0);
    // SAFETY: the thread is suspended and the record is aligned as Windows asks.
    let known = unsafe { GetThreadContext(thread.handle.0, &raw mut registers.0) } != 0;
    let mut frame = STACKFRAME64::default();
    if known {
        platform::start(&registers.0, &mut frame);
        COPY.with_borrow_mut(|copy| copy.take(process, frame.AddrStack.Offset));
    }
    // SAFETY: undoes the one suspension above.
    unsafe { ResumeThread(thread.handle.0) };
    if !known {
        return None;
    }
    Some(walk(process, thread, machine, registers, frame)).filter(|stack| !stack.is_empty())
}

/// The part of a stack that is copied. Deeper frames are read from the running program.
const STACK: usize = 256 * 1024;
/// Farther than this above the top of the stack is no longer the stack.
const REACH: u64 = 1 << 30;
const PAGE: u64 = 4096;

/// What a walk reads: the stack as it was, and the pages of the program files, which do not change.
#[derive(Default)]
struct Copy {
    from: u64,
    stack: Vec<u8>,
    pages: HashMap<u64, Vec<u8>>,
}

thread_local! {
    static COPY: RefCell<Copy> = RefCell::default();
}

impl Copy {
    /// Copies the stack from its top at `from`. Asking Windows where it ends would take longer than
    /// the copy, so the copy just stops there.
    fn take(&mut self, process: &Handle, from: u64) {
        self.from = from;
        self.stack.resize(STACK, 0);
        let got = fetch(process.0, from, &mut self.stack);
        self.stack.truncate(got);
    }

    fn read(&mut self, process: HANDLE, from: u64, to: &mut [u8]) -> bool {
        if let Some(bytes) = part(&self.stack, self.from, from, to.len()) {
            to.copy_from_slice(bytes);
            return true;
        }
        let page = from / PAGE * PAGE;
        let stack = from.checked_sub(self.from).is_some_and(|above| above < REACH);
        if stack || from + to.len() as u64 > page + PAGE {
            return fetch(process, from, to) == to.len();
        }
        let bytes = self.pages.entry(page).or_insert_with(|| {
            let mut bytes = vec![0; usize::try_from(PAGE).unwrap_or(0)];
            let got = fetch(process, page, &mut bytes);
            bytes.truncate(got);
            bytes
        });
        let Some(bytes) = part(bytes, page, from, to.len()) else { return false };
        to.copy_from_slice(bytes);
        true
    }
}

/// `size` bytes at the address `from`, out of a copy that begins at `start`.
fn part(copy: &[u8], start: u64, from: u64, size: usize) -> Option<&[u8]> {
    let at = usize::try_from(from.checked_sub(start)?).ok()?;
    copy.get(at..at.checked_add(size)?)
}

/// Reads the other process into `to` and says how many bytes there were.
fn fetch(process: HANDLE, from: u64, to: &mut [u8]) -> usize {
    let mut got = 0;
    // SAFETY: the handle may read the process, and `to` has room for its own length. A read that
    // stops early is told by the number of bytes.
    unsafe { ReadProcessMemory(process, from as *const _, to.as_mut_ptr().cast(), to.len(), &raw mut got) };
    got
}

/// Reads for `StackWalk64`.
unsafe extern "system" fn recall(
    process: HANDLE,
    from: u64,
    to: *mut core::ffi::c_void,
    size: u32,
    got: *mut u32,
) -> i32 {
    // SAFETY: dbghelp gives room for `size` bytes and a place for their number.
    let to = unsafe { std::slice::from_raw_parts_mut(to.cast::<u8>(), size as usize) };
    let ok = COPY.with_borrow_mut(|copy| copy.read(process, from, to));
    // SAFETY: as above.
    unsafe { *got = if ok { size } else { 0 } };
    i32::from(ok)
}

fn walk(
    process: &Handle,
    thread: &Thread,
    machine: u32,
    mut registers: Registers,
    mut frame: STACKFRAME64,
) -> Vec<u64> {
    let mut stack = Vec::with_capacity(32);
    while stack.len() < DEPTH {
        // SAFETY: both handles are open, `recall` reads the copy or the other process, and the
        // other functions are dbghelp's own. The records live on this stack for the whole walk.
        let more = unsafe {
            StackWalk64(
                machine,
                process.0,
                thread.handle.0,
                &raw mut frame,
                (&raw mut registers.0).cast(),
                Some(recall),
                Some(SymFunctionTableAccess64),
                Some(SymGetModuleBase64),
                None,
            )
        };
        if more == 0 || frame.AddrPC.Offset == 0 {
            break;
        }
        stack.push(frame.AddrPC.Offset);
    }
    stack
}

/// The place in the function at `rva`, and the functions the compiler put into it, outermost first,
/// each with the place it was at. Windows itself leaves them out for some functions, so the symbol
/// file is read directly.
fn inlined(symbols: &pdb_addr2line::Context<'_, '_>, rva: u32) -> Option<(Place, Vec<Frame>)> {
    let mut found = symbols.find_frames(rva).ok()??.frames;
    let place = |file: Option<std::borrow::Cow<'_, str>>, line| file.map(std::borrow::Cow::into_owned).zip(line);
    // Innermost first, and last the function that holds them all.
    let outer = found.pop()?;
    let mut frames: Vec<Frame> = found
        .into_iter()
        .filter_map(|frame| {
            let name = frame.function?;
            Some((name.strip_suffix("()").unwrap_or(&name).to_owned(), place(frame.file, frame.line)))
        })
        .collect();
    frames.reverse();
    Some((place(outer.file, outer.line), frames))
}

/// The name of the function at `address`, or an empty one where nothing is known.
fn name(process: &Handle, address: u64) -> (String, u64) {
    #[repr(C)]
    struct Room {
        info: SYMBOL_INFOW,
        rest: [u16; NAME],
    }
    let mut room = Room { info: SYMBOL_INFOW::default(), rest: [0; NAME] };
    room.info.SizeOfStruct = size_u32::<SYMBOL_INFOW>();
    room.info.MaxNameLen = u32::try_from(NAME).unwrap_or(0);
    let mut offset = 0;
    // SAFETY: the record says its size and has room after it for the characters it promises.
    if unsafe { SymFromAddrW(process.0, address, &raw mut offset, (&raw mut room).cast()) } == 0 {
        return (String::new(), address);
    }
    let length = usize::try_from(room.info.NameLen).unwrap_or(0).min(NAME);
    // SAFETY: the name starts at `Name` and `length` characters of it lie inside `room`.
    let text = unsafe {
        let start = (&raw const room).cast::<u8>().add(std::mem::offset_of!(SYMBOL_INFOW, Name)).cast::<u16>();
        std::slice::from_raw_parts(start, length)
    };
    (String::from_utf16_lossy(text).trim_end_matches('\0').to_owned(), room.info.Address)
}

/// The source file and line of the instruction at `address`.
fn place(process: &Handle, address: u64) -> Option<(String, u32)> {
    let mut line = IMAGEHLP_LINEW64 { SizeOfStruct: size_u32::<IMAGEHLP_LINEW64>(), ..IMAGEHLP_LINEW64::default() };
    let mut offset = 0;
    // SAFETY: the handle is open, dbghelp knows it, and the record says its own size.
    let found = unsafe { SymGetLineFromAddrW64(process.0, address, &raw mut offset, &raw mut line) } != 0;
    if !found || line.FileName.is_null() {
        return None;
    }
    // SAFETY: dbghelp answers with a text of its own that ends in a zero. It is copied before the
    // next call to dbghelp.
    let file = unsafe {
        let length = (0..32_768).take_while(|&at| *line.FileName.add(at) != 0).count();
        String::from_utf16_lossy(std::slice::from_raw_parts(line.FileName, length))
    };
    Some((file, line.LineNumber))
}

fn size_u32<T>() -> u32 {
    u32::try_from(size_of::<T>()).unwrap_or(0)
}

#[cfg(target_arch = "x86_64")]
mod platform {
    use super::{CONTEXT, STACKFRAME64};
    use windows_sys::Win32::System::Diagnostics::Debug::{AddrModeFlat, CONTEXT_FULL_AMD64};

    pub fn prepare(registers: &mut CONTEXT) -> u32 {
        registers.ContextFlags = CONTEXT_FULL_AMD64;
        0x8664
    }

    pub fn pc(registers: &CONTEXT) -> u64 {
        registers.Rip
    }

    pub fn start(registers: &CONTEXT, frame: &mut STACKFRAME64) {
        for (address, value) in [
            (&mut frame.AddrPC, registers.Rip),
            (&mut frame.AddrStack, registers.Rsp),
            (&mut frame.AddrFrame, registers.Rbp),
        ] {
            address.Offset = value;
            address.Mode = AddrModeFlat;
        }
    }
}

#[cfg(target_arch = "aarch64")]
mod platform {
    use super::{CONTEXT, STACKFRAME64};
    use windows_sys::Win32::System::Diagnostics::Debug::{AddrModeFlat, CONTEXT_FULL_ARM64};

    pub fn prepare(registers: &mut CONTEXT) -> u32 {
        registers.ContextFlags = CONTEXT_FULL_ARM64;
        0xAA64
    }

    pub fn pc(registers: &CONTEXT) -> u64 {
        registers.Pc
    }

    pub fn start(registers: &CONTEXT, frame: &mut STACKFRAME64) {
        // SAFETY: every variant of the register block is plain integers.
        let fp = unsafe { registers.Anonymous.Anonymous.Fp };
        for (address, value) in
            [(&mut frame.AddrPC, registers.Pc), (&mut frame.AddrStack, registers.Sp), (&mut frame.AddrFrame, fp)]
        {
            address.Offset = value;
            address.Mode = AddrModeFlat;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PROGRAM: &str = r#"
#[inline(never)] fn fa_slow_part(n: u64) -> u64 { let mut x = 1u64; for i in 0..n { x = std::hint::black_box(x.wrapping_mul(31) ^ i); } x }
#[inline(always)] fn fa_put_inside(x: u64, n: u64) -> u64 { let mut x = x; for i in 0..n { x = std::hint::black_box(x.wrapping_mul(17) ^ i); } x }
#[inline(never)] fn fa_quick_part(n: u64) -> u64 { fa_put_inside(1, n) }
fn main() {
    let still = std::thread::spawn(|| std::thread::sleep(std::time::Duration::from_millis(200)));
    println!("{}", fa_slow_part(400_000_000) ^ fa_quick_part(100_000_000));
    still.join().unwrap();
    if std::env::args().len() > 1 { fa_rest(); fa_share() }
}
#[inline(never)] fn fa_rest() { std::thread::sleep(std::time::Duration::from_millis(1500)); println!("rested"); }
#[inline(never)] fn fa_share() {
    let start = std::time::Instant::now();
    let all: Vec<_> = (0..3).map(|_| std::thread::spawn(|| fa_threads(700_000_000))).collect();
    for one in all { println!("{}", one.join().unwrap()); }
    println!("{}", start.elapsed().as_secs_f64());
}
#[inline(never)] fn fa_threads(n: u64) -> u64 { let mut x = 1u64; for i in 0..n { x = std::hint::black_box(x.wrapping_mul(37) ^ i); } x }
"#;

    #[test]
    fn a_part_of_a_copy_never_reaches_past_it() {
        let copy = [1, 2, 3, 4];
        assert_eq!(part(&copy, 100, 101, 2), Some(&[2, 3][..]));
        assert_eq!(part(&copy, 100, 100, 4), Some(&copy[..]));
        for (from, size) in [(99, 1), (103, 2), (200, 1), (u64::MAX, 8)] {
            assert_eq!(part(&copy, 100, from, size), None, "{from} {size}");
        }
    }

    #[test]
    fn a_thread_that_goes_to_wait_does_no_work() {
        for name in
            ["ZwWaitForSingleObject", "NtWaitForAlertByThreadId", "NtDelayExecution", "ZwWaitForWorkViaWorkerFactory"]
        {
            assert!(waits(name), "{name}");
        }
        for name in ["NtWriteFile", "ZwMapViewOfSection", "WaitForAll", "dag_wait", ""] {
            assert!(!waits(name), "{name}");
        }
    }

    #[test]
    fn a_linker_map_names_every_function() {
        let map = read_map(
            " app\n\n Preferred load address is 0000000140000000\n\n Start         Length     Name  Class\n \
             0001:00000000 0000c7cdH .text  CODE\n\n  Address  Publics by Value  Rva+Base  Lib:Object\n\n \
             0001:00000200       blood$a.sum<i64, u8>$9f 0000000140001200 f   a.o\n \
             0001:00000100       main                    0000000140001100     a.o\n",
        );
        assert_eq!(map, [(0x1100, "main".to_owned()), (0x1200, "blood$a.sum<i64, u8>$9f".to_owned())]);
        assert_eq!(mapped(&map, 0x11ff).as_deref(), Some("main"));
        assert_eq!(mapped(&map, 0x1300).as_deref(), Some("blood$a.sum<i64, u8>$9f"));
        assert_eq!(mapped(&map, 0x10), None);
    }

    #[test]
    fn the_slow_function_of_a_native_program_is_found() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("main.rs"), PROGRAM).unwrap();
        let built = Command::new("rustc", dir.path()).args(["-O", "-g", "main.rs", "-o", "app.exe"]).run().unwrap();
        assert!(built.success(), "{}", built.stderr);
        let program = dir.path().join("app.exe");
        let (done, stacks) = run(&Command::new(&program, dir.path()), &program, None).unwrap();
        assert!(done.success() && !done.stdout.trim().is_empty(), "the program must run as it always does");
        let within = |part: &str| -> u64 {
            stacks.counts.iter().filter(|(s, _)| s.iter().any(|f| f.contains(part))).map(|(_, n)| n).sum()
        };
        let (slow, quick) = (within("fa_slow_part"), within("fa_quick_part"));
        assert!(slow > 20_000 && slow > 2 * quick && quick > 0, "slow {slow}, quick {quick}: {stacks:?}");
        // The sleeping thread was looked at too, and cost nothing.
        assert!(slow + quick > stacks.counts.values().sum::<u64>() * 8 / 10, "{stacks:?}");
        assert!(
            stacks.counts.keys().any(|s| {
                let at = |part: &str| s.iter().position(|f| f.contains(part));
                at("main").is_some_and(|main| at("fa_slow_part").is_some_and(|slow| main < slow))
            }),
            "callers come first: {stacks:?}"
        );
        // The compiler put this one into its caller. It is seen all the same, inside that caller.
        assert!(within("fa_put_inside") * 10 > quick * 9, "{stacks:?}");
        let (_, (file, line)) = stacks.places.iter().find(|(name, _)| name.contains("fa_put_inside")).unwrap();
        assert!(file.ends_with("main.rs") && *line == 3, "{file}:{line}");
        // `main` was at the line with the call while the slow function ran.
        let (_, lines) = stacks.lines.iter().find(|(name, _)| *name == "main::main").unwrap();
        let ((file, line), count) = lines.iter().max_by_key(|(_, count)| **count).unwrap();
        assert!(file.ends_with("main.rs") && *line == 7 && count * 10 > slow * 9, "{lines:?}");
    }

    #[test]
    fn a_wait_counts_and_threads_share_the_time() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("main.rs"), PROGRAM).unwrap();
        let built = Command::new("rustc", dir.path()).args(["-O", "-g", "main.rs", "-o", "app.exe"]).run().unwrap();
        assert!(built.success(), "{}", built.stderr);
        let program = dir.path().join("app.exe");
        let (done, stacks) = run(&Command::new(&program, dir.path()).args(["all"]), &program, None).unwrap();
        assert!(done.success(), "{}", done.stderr);
        let within = |stacks: &BTreeMap<Vec<String>, u64>, part: &str| -> f64 {
            stacks.iter().filter(|(s, _)| s.iter().any(|f| f.contains(part))).map(|(_, n)| *n as f64).sum()
        };
        let all = (stacks.counts.values().sum::<u64>() + stacks.waits.values().sum::<u64>()) as f64;
        let rest = within(&stacks.waits, "fa_rest") / all * done.sample.wall_s;
        assert!((1.1..1.9).contains(&rest), "a wait of 1.5 s was seen as {rest:.2} s");
        assert!(within(&stacks.counts, "fa_rest") < all * 0.02);
        // Three threads work side by side for some time: that time counts, not three times of it.
        let took: f64 = done.stdout.lines().last().unwrap().parse().unwrap();
        let share = within(&stacks.counts, "fa_threads") / all * done.sample.wall_s;
        assert!((took * 0.7..took * 1.3).contains(&share), "{took:.2} s of three threads were seen as {share:.2} s");
    }
}
