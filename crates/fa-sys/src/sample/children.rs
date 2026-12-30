//! Sample the work already being done by a workload's native child, in the same run.
//! Only the instruction pointer is read. No stack walk, symbol load or child restart is needed
//! while the workload is live.

use super::{DBGHELP, Handle, Registers, Symbols, first_module, name, place, platform, size_u32, worked};
use crate::proc::Running;
use fa_core::profile::{ChildFunction, ChildProfile};
use std::collections::{BTreeMap, HashMap};
use std::ffi::OsString;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::io::{AsRawHandle, BorrowedHandle};
use std::path::{Path, PathBuf};
use std::ptr::null;
use std::sync::PoisonError;
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{FILETIME, WAIT_OBJECT_0};
use windows_sys::Win32::Storage::FileSystem::SYNCHRONIZE;
use windows_sys::Win32::System::Diagnostics::Debug::{
    CONTEXT, GetThreadContext, IMAGEHLP_MODULEW64, SYMOPT_DISABLE_SYMSRV_AUTODETECT, SYMOPT_EXACT_SYMBOLS,
    SYMOPT_FAIL_CRITICAL_ERRORS, SYMOPT_IGNORE_CVREC, SYMOPT_IGNORE_NT_SYMPATH, SYMOPT_LOAD_LINES, SymGetModuleInfoW64,
    SymInitializeW, SymLoadModuleExW, SymPdb, SymSetOptions,
};
use windows_sys::Win32::System::ProcessStatus::{K32GetModuleInformation, MODULEINFO};
use windows_sys::Win32::System::Threading::{
    GetProcessIdOfThread, GetProcessTimes, IsWow64Process2, OpenProcess, PROCESS_QUERY_INFORMATION,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_VM_READ, QueryFullProcessImageNameW, ResumeThread, SuspendThread,
    WaitForSingleObject,
};

const PROCESSES: usize = 64;
const NATIVE: usize = 2;
const MAX_SAMPLES: u64 = 10_000;
const MIN_SAMPLES: u64 = 20;
const DISCOVER: Duration = Duration::from_millis(100);
const READ_THREADS: Duration = Duration::from_millis(150);

/// A bounded observer for the workload's job. Failure to observe a child leaves the wrapper
/// timing available. It does not change the workload's exit status.
#[derive(Debug)]
pub struct ChildMonitor {
    root: PathBuf,
    root_path: String,
    children: BTreeMap<u32, Child>,
    discovered: Option<Instant>,
}

#[derive(Debug)]
struct Child {
    process: Handle,
    image: String,
    native: Option<Native>,
}

#[derive(Debug)]
struct Native {
    image: std::fs::File,
    path: PathBuf,
    pdb: PathBuf,
    process: Handle,
    base: u64,
    size: u32,
    threads: HashMap<u32, super::Thread>,
    listed: Option<Instant>,
    samples: u64,
    pcs: BTreeMap<u32, u64>,
}

impl ChildMonitor {
    pub fn new(root: &Path) -> Option<Self> {
        let root_path = path_prefix(root);
        Some(Self { root: root.canonicalize().ok()?, root_path, children: BTreeMap::new(), discovered: None })
    }

    /// Only poll rapidly once there is a project binary to sample.
    pub fn interval(&self) -> Duration {
        if self.children.values().any(|child| {
            child.native.as_ref().is_some_and(|native| native.samples < MAX_SAMPLES) && alive(&child.process)
        }) {
            Duration::from_millis(12)
        } else {
            Duration::from_millis(50)
        }
    }

    pub fn sample(&mut self, running: &Running) {
        if self.children.len() < PROCESSES && self.discovered.is_none_or(|at| at.elapsed() >= DISCOVER) {
            self.discovered = Some(Instant::now());
            let mut candidates = self.children.values().filter(|child| child.native.is_some()).count();
            for pid in running.process_ids() {
                if self.children.len() == PROCESSES {
                    break;
                }
                if pid == running.pid() || self.children.contains_key(&pid) {
                    continue;
                }
                if let Some(child) = Child::open(running, pid, &self.root, &self.root_path, candidates < NATIVE) {
                    candidates += usize::from(child.native.is_some());
                    self.children.insert(pid, child);
                }
            }
        }
        for (&pid, child) in &mut self.children {
            if let Some(native) = &mut child.native
                && alive(&child.process)
            {
                native.sample(pid);
            }
        }
    }

    pub fn finish(self) -> Vec<ChildProfile> {
        self.children
            .into_iter()
            .map(|(pid, child)| {
                let (samples, functions) = child.native.map_or_else(|| (0, Vec::new()), Native::resolve);
                let (cpu_s, wall_s) = costs(&child.process).map_or((None, None), |(cpu, wall)| (Some(cpu), wall));
                ChildProfile { pid, image: child.image, cpu_s, wall_s, samples, functions }
            })
            .collect()
    }
}

impl Child {
    fn open(running: &Running, pid: u32, root: &Path, root_path: &str, sample: bool) -> Option<Self> {
        let process = open(running, pid, PROCESS_QUERY_LIMITED_INFORMATION | SYNCHRONIZE)?;
        let path = image_path(&process)?;
        let canonical = path_prefix(&path).starts_with(root_path).then(|| path.canonicalize().ok()).flatten();
        let local = canonical.as_deref().and_then(|path| path.strip_prefix(root).ok());
        let image =
            local.unwrap_or_else(|| Path::new(path.file_name().unwrap_or_default())).to_str()?.replace('\\', "/");
        if image.is_empty() || image.len() > 200 || image.chars().any(char::is_control) {
            return None;
        }
        let native = if sample && local.is_some() {
            canonical.and_then(|path| Native::open(running, pid, root, path))
        } else {
            None
        };
        Some(Self { process, image, native })
    }
}

impl Native {
    fn open(running: &Running, pid: u32, root: &Path, path: PathBuf) -> Option<Self> {
        let pdb = path.with_extension("pdb").canonicalize().ok()?;
        pdb.strip_prefix(root).ok()?;
        if !pdb.is_file() || path.extension().is_none_or(|ext| !ext.eq_ignore_ascii_case("exe")) {
            return None;
        }
        let process = open(running, pid, PROCESS_QUERY_INFORMATION | PROCESS_VM_READ)?;
        let mut machine = 0;
        let mut native = 0;
        // SAFETY: the process is open and both output values are writable.
        if unsafe { IsWow64Process2(process.0, &raw mut machine, &raw mut native) } == 0 || machine != 0 {
            return None;
        }
        let base = first_module(&process);
        let mut module = MODULEINFO::default();
        // SAFETY: the process is open and the module and buffer come from the corresponding APIs.
        if base == 0
            || unsafe { K32GetModuleInformation(process.0, base as _, &raw mut module, size_u32::<MODULEINFO>()) } == 0
        {
            return None;
        }
        let image = std::fs::File::open(&path).ok()?;
        Some(Self {
            image,
            path,
            pdb,
            process,
            base,
            size: module.SizeOfImage,
            threads: HashMap::new(),
            listed: None,
            samples: 0,
            pcs: BTreeMap::new(),
        })
    }

    fn sample(&mut self, pid: u32) {
        if self.samples >= MAX_SAMPLES {
            return;
        }
        if self.listed.is_none_or(|at| at.elapsed() >= READ_THREADS) {
            self.listed = Some(Instant::now());
            if let Some(mut found) = super::find_threads(pid) {
                found.truncate(64);
                super::follow(&found, &mut self.threads);
                // SAFETY: each handle is open. Check its owner before any suspension.
                self.threads.retain(|_, thread| unsafe { GetProcessIdOfThread(thread.handle.0) } == pid);
            }
        }
        let mut sampled = 0;
        for thread in self.threads.values_mut() {
            let first = thread.cycles == 0;
            if !worked(thread) || first || sampled >= 8 {
                continue;
            }
            if let Some(pc) = instruction(thread) {
                self.samples += 1;
                sampled += 1;
                if let Some(rva) =
                    pc.checked_sub(self.base).and_then(|rva| u32::try_from(rva).ok()).filter(|&rva| rva < self.size)
                {
                    *self.pcs.entry(rva).or_default() += 1;
                }
            }
        }
    }

    fn resolve(self) -> (u64, Vec<ChildFunction>) {
        (self.samples, self.functions().unwrap_or_default())
    }

    fn functions(&self) -> Option<Vec<ChildFunction>> {
        if self.pcs.values().sum::<u64>() < MIN_SAMPLES {
            return None;
        }
        let _lock = DBGHELP.lock().unwrap_or_else(PoisonError::into_inner);
        let search = wide(self.path.parent()?);
        // DbgHelp treats semicolons as search-path separators.
        if search.contains(&u16::from(b';')) {
            return None;
        }
        let image = wide(&self.path);
        // SAFETY: DbgHelp is locked and the argument lives through the call. Use a single local
        // directory and ignore the symbol path in the environment or embedded in the binary.
        let initialized = unsafe {
            SymSetOptions(
                SYMOPT_EXACT_SYMBOLS
                    | SYMOPT_LOAD_LINES
                    | SYMOPT_FAIL_CRITICAL_ERRORS
                    | SYMOPT_IGNORE_NT_SYMPATH
                    | SYMOPT_IGNORE_CVREC
                    | SYMOPT_DISABLE_SYMSRV_AUTODETECT,
            );
            SymInitializeW(self.process.0, search.as_ptr(), 0)
        };
        if initialized == 0 {
            return None;
        }
        let _symbols = Symbols(&self.process);
        // SAFETY: the symbol session, captured image file and arguments are all valid here.
        let base = unsafe {
            SymLoadModuleExW(
                self.process.0,
                self.image.as_raw_handle(),
                image.as_ptr(),
                null(),
                self.base,
                self.size,
                null(),
                0,
            )
        };
        let mut module = IMAGEHLP_MODULEW64 { SizeOfStruct: size_u32::<IMAGEHLP_MODULEW64>(), ..Default::default() };
        // SAFETY: the module was registered above and the caller provides a writable buffer.
        if base == 0
            || unsafe { SymGetModuleInfoW64(self.process.0, base, &raw mut module) } == 0
            || module.SymType != SymPdb
            || module.PdbUnmatched != 0
        {
            return None;
        }
        let end = module.LoadedPdbName.iter().position(|&ch| ch == 0)?;
        let loaded = PathBuf::from(OsString::from_wide(&module.LoadedPdbName[..end])).canonicalize().ok()?;
        if loaded != self.pdb {
            return None;
        }
        let mut found = BTreeMap::<(String, u64), ChildFunction>::new();
        for (&rva, &samples) in &self.pcs {
            let pc = base + u64::from(rva);
            let (symbol, start) = name(&self.process, pc);
            if symbol.is_empty() || symbol.len() > 200 || symbol.chars().any(char::is_control) {
                continue;
            }
            found
                .entry((symbol.clone(), start))
                .or_insert_with(|| {
                    let source = place(&self.process, start).or_else(|| place(&self.process, pc));
                    let (file, line) = source.map_or((None, None), |(file, line)| (Some(file), Some(line)));
                    ChildFunction { name: symbol, file, line, samples: 0 }
                })
                .samples += samples;
        }
        let mut functions: Vec<_> = found.into_values().collect();
        functions.sort_by(|a, b| b.samples.cmp(&a.samples).then(a.name.cmp(&b.name)).then(a.line.cmp(&b.line)));
        functions.truncate(5);
        Some(functions)
    }
}

fn open(running: &Running, pid: u32, rights: u32) -> Option<Handle> {
    // SAFETY: plain values in, an owned process handle or null out.
    let raw = unsafe { OpenProcess(rights, 0, pid) };
    if raw.is_null() {
        return None;
    }
    let handle = Handle(raw);
    // SAFETY: the non-null handle is owned by this scope and the borrow ends before it does.
    running.contains_process(unsafe { BorrowedHandle::borrow_raw(raw) }).then_some(handle)
}

fn alive(process: &Handle) -> bool {
    // SAFETY: the process handle is open with SYNCHRONIZE rights.
    unsafe { WaitForSingleObject(process.0, 0) != WAIT_OBJECT_0 }
}

fn costs(process: &Handle) -> Option<(f64, Option<f64>)> {
    if alive(process) {
        return None;
    }
    let [mut start, mut end, mut kernel, mut user] = [FILETIME::default(); 4];
    // SAFETY: the process stays open after exit and all times are writable.
    let ok = unsafe { GetProcessTimes(process.0, &raw mut start, &raw mut end, &raw mut kernel, &raw mut user) };
    let ticks = |time: FILETIME| (u64::from(time.dwHighDateTime) << 32) | u64::from(time.dwLowDateTime);
    let seconds = |ticks: u64| ticks as f64 / 10_000_000.0;
    (ok != 0).then(|| {
        let cpu = seconds(ticks(kernel).saturating_add(ticks(user)));
        let wall = ticks(end).checked_sub(ticks(start)).map(seconds).filter(|s| *s > 0.0);
        (cpu, wall)
    })
}

fn image_path(process: &Handle) -> Option<PathBuf> {
    let mut buffer = vec![0u16; 32_768];
    let mut len = u32::try_from(buffer.len()).ok()?;
    // SAFETY: the process is open and the buffer has room for len wide characters.
    let ok = unsafe { QueryFullProcessImageNameW(process.0, 0, buffer.as_mut_ptr(), &raw mut len) };
    (ok != 0).then(|| PathBuf::from(OsString::from_wide(&buffer[..len as usize])))
}

fn wide(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain([0]).collect()
}

fn path_prefix(path: &Path) -> String {
    let path = path.to_string_lossy().replace('\\', "/").to_ascii_lowercase();
    format!("{}/", path.trim_start_matches("//?/").trim_end_matches('/'))
}

fn instruction(thread: &super::Thread) -> Option<u64> {
    // SAFETY: the owned thread handle has suspend rights, and each successful suspend below is undone.
    if unsafe { SuspendThread(thread.handle.0) } == u32::MAX {
        return None;
    }
    let mut registers = Registers(CONTEXT::default());
    platform::prepare(&mut registers.0);
    // SAFETY: the thread is suspended and the buffer is properly aligned.
    let ok = unsafe { GetThreadContext(thread.handle.0, &raw mut registers.0) };
    // SAFETY: undo this observer's one suspension.
    unsafe { ResumeThread(thread.handle.0) };
    (ok != 0).then(|| platform::pc(&registers.0)).filter(|&pc| pc > 0)
}
