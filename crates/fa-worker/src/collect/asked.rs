//! What a compiled program asked the system for, told by the functions between the project's own line and
//! the system call.

use fa_profiles::{Wait, WaitKind};
use std::collections::BTreeMap;

use super::Seen;

/// Parts of function names that settle what a stack is for, the surest first: a program that is started
/// is also read from, and a thread that is joined is waited for.
const SAYS: &[(WaitKind, &[&str])] = &[
    (
        WaitKind::Process,
        &[
            "std::process::",
            "CreateProcess",
            "std::sys::process",
            "sys.Process",
            "SystemProcess",
            "win_run_child",
            "_popen",
            "_pclose",
            "_wspawn",
            "common_spawnv",
            "ShellExecute",
            "popen",
            "pclose",
            "waitpid",
            "posix_spawn",
            "system",
        ],
    ),
    (WaitKind::Query, &["sqlite3_step", "sqlite3_exec", "PQexec", "mysql_real_query", "mysql_query", "SQLExec"]),
    (
        WaitKind::Net,
        &[
            "std::net::",
            "WSA",
            "WinHttp",
            "HttpSendRequest",
            "getaddrinfo",
            "GetAddrInfo",
            "curl_easy",
            "recv",
            "connect",
            "poll",
        ],
    ),
    (
        WaitKind::Sleep,
        &[
            "thread::sleep",
            "tasks.sleep",
            "sleep_for",
            "sleep_until",
            "SleepEx",
            "DelayExecution",
            "_sleep",
            "nanosleep",
            "usleep",
        ],
    ),
    // Below these Windows tells the wrong names, such as `RtlSleepConditionVariableCS`.
    (WaitKind::Lock, &["RtlEnterCriticalSection", "RtlAcquireSRWLock", "_Mtx_lock"]),
    (
        WaitKind::Join,
        &[
            "thread::join",
            "JoinHandle",
            "JoinInner",
            "mpsc",
            "mpmc",
            "Condvar",
            "_Cnd_",
            "SleepCondition",
            "pthread_join",
            "pthread_cond_",
            "task_native_join",
            "pool_wait",
        ],
    ),
    (
        WaitKind::Lock,
        &[
            "Mutex",
            "RwLock",
            "lock_contended",
            "AcquireSRWLock",
            "EnterCriticalSection",
            "_Mtx_lock",
            "WaitOnCritical",
            "pthread_mutex_lock",
            "mutex_lock",
        ],
    ),
    // A pause in Blood, when its `sleep` became part of the function that calls it.
    (WaitKind::Sleep, &["park_u32_timeout_since"]),
    (WaitKind::Join, &["futex", "os_sync_wait"]),
    (WaitKind::Write, &["NtWriteFile", "ZwWriteFile", "FlushBuffersFile"]),
    (
        WaitKind::Read,
        &[
            "ReadFile",
            "CreateFile",
            "OpenFile",
            "InformationFile",
            "QueryDirectoryFile",
            "AttributesFile",
            "fopen",
            "fread",
            "fgets",
            "basic_ifstream",
            "sys.Fs.",
            "SystemFs",
        ],
    ),
];

/// Printing is a write as well, and no file.
const SCREEN: [&str; 4] = ["stdio::", "Console", "_write_nolock", "printf"];

fn kind(below: &[&str]) -> Option<WaitKind> {
    // The file streams of C++ name themselves the same way for both.
    if let Some(stream) = below.iter().find(|frame| frame.contains("basic_filebuf")) {
        let writes = ["xsputn", "overflow", "sync", "convert_to_external"].iter().any(|name| stream.contains(name));
        return Some(if writes { WaitKind::Write } else { WaitKind::Read });
    }
    let has = |names: &[&str]| below.iter().any(|frame| names.iter().any(|name| frame.contains(name)));
    let Some((kind, _)) = SAYS.iter().find(|(_, names)| has(names)) else {
        // The program itself waits for a thread, a process or an event.
        let asks = ["WaitForSingleObject", "WaitForMultipleObjects", "_Thrd_join"];
        return below.first().filter(|call| asks.iter().any(|ask| call.starts_with(ask))).map(|_| WaitKind::Join);
    };
    (!matches!(kind, WaitKind::Write | WaitKind::Read) || !has(&SCREEN)).then_some(*kind)
}

/// `own` finds the function of the project a frame stands for: its file, its name and its line.
pub(super) fn waits(seen: &Seen, seconds: f64, own: impl Fn(&str) -> Option<(String, String, u32)>) -> Vec<Wait> {
    let mut found: BTreeMap<(WaitKind, String, String, u32), u64> = BTreeMap::new();
    for (stack, count) in &seen.asked {
        let Some((at, (file, name, first), line)) = stack
            .iter()
            .enumerate()
            .rev()
            .find_map(|(at, (frame, place))| Some((at, own(frame)?, place.as_ref().map_or(0, |place| place.1))))
        else {
            continue;
        };
        let below: Vec<&str> = stack[at + 1..].iter().map(|(frame, _)| frame.as_str()).collect();
        if let Some(kind) = kind(&below) {
            *found.entry((kind, file, name, if line == 0 { first } else { line })).or_default() += count;
        }
    }
    let each = seconds / seen.total() as f64;
    found
        .into_iter()
        .map(|((kind, file, name, line), count)| Wait {
            kind,
            file,
            name,
            line,
            seconds: (count as f64 * each).min(seconds),
            count: None,
            distinct: None,
            what: None,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_calls_between_say_what_for() {
        for (below, want) in [
            (&["std::thread::sleep", "WaitForSingleObject", "NtWaitForSingleObject"][..], Some(WaitKind::Sleep)),
            (
                &["std::sys::sync::mutex::futex::Mutex::lock_contended", "NtWaitForAlertByThreadId"],
                Some(WaitKind::Lock),
            ),
            (&["std::process::Command::output", "ReadFile", "NtReadFile"], Some(WaitKind::Process)),
            (&["std::fs::read_to_string::inner", "CreateFileW", "NtCreateFile"], Some(WaitKind::Read)),
            (&["std::io::stdio::_print", "NtWriteFile"], None),
            (&["std::thread::JoinInner::join", "NtWaitForSingleObject"], Some(WaitKind::Join)),
            (
                &["RtlEnterCriticalSection", "RtlSleepConditionVariableCS", "NtWaitForAlertByThreadId"],
                Some(WaitKind::Lock),
            ),
            (&["SleepConditionVariableSRW", "RtlSleepConditionVariableSRW"], Some(WaitKind::Join)),
            (&["WaitForMultipleObjects", "ZwWaitForMultipleObjects"], Some(WaitKind::Join)),
            (&["system", "common_spawnv<char>", "WaitForSingleObjectEx"], Some(WaitKind::Process)),
            (&["NtAllocateVirtualMemory"], None),
            (&["std.tasks.sleep", "std.rt.park_point", "futex"], Some(WaitKind::Sleep)),
            (&["std.sync.mutex_lock_slow", "std.rt.park_u32", "futex"], Some(WaitKind::Lock)),
            (&["std.rt.task_native_join", "futex"], Some(WaitKind::Join)),
            (&["blood$std.rt.park_u32_timeout_since$44", "RtlWaitOnAddress"], Some(WaitKind::Sleep)),
            (&["blood$std.win_run_child$c0", "GetQueuedCompletionStatusEx"], Some(WaitKind::Process)),
            (&["std.sys.Process.run", "std.run_child", "poll"], Some(WaitKind::Process)),
            (&["_ZNSt13basic_filebufIcSt11char_traitsIcEE9underflowEv", "read"], Some(WaitKind::Read)),
            (&["_ZNSt13basic_filebufIcSt11char_traitsIcEE6xsputnEPKcl", "writev"], Some(WaitKind::Write)),
            (&[], None),
        ] {
            assert_eq!(kind(below), want, "{below:?}");
        }
    }

    #[test]
    fn time_goes_to_the_innermost_line_of_the_project() {
        let frame = |name: &str, line: u32| (name.to_owned(), (line > 0).then(|| ("a.rs".to_owned(), line)));
        let asked = BTreeMap::from([
            (vec![frame("main", 9), frame("rate", 4), frame("CreateFileW", 0), frame("NtCreateFile", 0)], 300),
            (vec![frame("main", 9), frame("rate", 4), frame("ReadFile", 0), frame("NtReadFile", 0)], 200),
        ]);
        let seen = Seen { stacks: BTreeMap::from([(vec!["main".to_owned()], 1000)]), asked, ..Seen::default() };
        let own = |name: &str| (name == "main" || name == "rate").then(|| ("a.rs".to_owned(), name.to_owned(), 1));
        let got = waits(&seen, 2.0, own);
        assert_eq!(got.len(), 1, "{got:?}");
        assert_eq!((got[0].kind, got[0].name.as_str(), got[0].line, got[0].seconds), (WaitKind::Read, "rate", 4, 1.0));
    }
}
