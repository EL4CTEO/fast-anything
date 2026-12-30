use super::*;
use fa_core::Fault;
use std::time::Duration;

/// A folder with a space and non-ASCII letters in its name, as real projects have.
fn temp() -> tempfile::TempDir {
    tempfile::Builder::new().prefix("fa sys é 日本 ").tempdir().unwrap()
}

fn python() -> String {
    let names: &[&str] = if cfg!(windows) { &["python", "python3"] } else { &["python3", "python"] };
    names.iter().find_map(|name| which(name)).expect("these tests need Python on PATH").to_string_lossy().into_owned()
}

fn script(dir: &Path, name: &str, body: &str) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, body).unwrap();
    path
}

fn py(dir: &Path, code: &str) -> Command {
    Command::new(python(), dir).args(["-c", code])
}

/// A script that appends a character to a file every 50 ms, for as long as it lives.
const HEARTBEAT: &str = "import sys, time\nwhile True:\n    with open(sys.argv[1], 'a') as f:\n        f.write('x')\n    time.sleep(0.05)\n";

fn size(path: &Path) -> u64 {
    std::fs::metadata(path).map(|m| m.len()).unwrap_or(0)
}

/// The file has been written to, and is not growing any more: whoever wrote it is gone.
fn assert_writer_is_gone(path: &Path) {
    assert!(size(path) > 0, "the heartbeat never started, so this check proves nothing");
    std::thread::sleep(Duration::from_millis(300));
    let before = size(path);
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(before, size(path), "something is still writing to {}", path.display());
}

#[test]
fn a_direct_program_reports_its_output_and_exit_code() {
    let dir = temp();
    let done = py(dir.path(), "import sys; print('out'); sys.stderr.write('err'); sys.exit(3)").run().unwrap();
    assert_eq!(done.end, End::Exited(3));
    assert_eq!(done.stdout.trim(), "out");
    assert_eq!(done.stderr.trim(), "err");
    assert!(!done.success());
    assert_eq!(done.sample.exit_code, Some(3));
    assert!(!done.sample.timed_out);
    assert!(done.sample.wall_s > 0.0);
}

#[test]
fn a_shell_line_keeps_quotes_spaces_and_non_ascii_letters() {
    let dir = temp();
    let show = script(
        dir.path(),
        "show args.py",
        "import sys\nfor a in sys.argv[1:]:\n    sys.stdout.buffer.write(a.encode('utf-8') + b'|')\n",
    );
    let line = format!("\"{}\" \"{}\" \"ünï cödé 日本\" \"a  b\" plain", python(), show.display());
    let done = Command::from_cmd(&Cmd::Shell(line), dir.path()).run().unwrap();
    assert!(done.success(), "{}", done.failure_summary(10));
    assert_eq!(done.stdout, "ünï cödé 日本|a  b|plain|");
}

#[test]
fn a_shell_line_can_chain_commands() {
    let dir = temp();
    let done = Command::from_cmd(&Cmd::Shell("echo one && echo two".into()), dir.path()).run().unwrap();
    assert!(done.success());
    let lines: Vec<&str> = done.stdout.lines().map(str::trim).collect();
    assert_eq!(lines, ["one", "two"]);
}

#[test]
fn an_argv_command_runs_without_a_shell() {
    let dir = temp();
    let code = "import sys; sys.stdout.buffer.write('|'.join(sys.argv[1:]).encode('utf-8'))";
    let cmd = Cmd::Argv(vec![
        python(),
        "-c".into(),
        code.into(),
        "a&b".into(),
        "c d".into(),
        "é".into(),
        "%PATH%".into(),
        "$HOME".into(),
    ]);
    let done = Command::from_cmd(&cmd, dir.path()).run().unwrap();
    assert!(done.success(), "{}", done.failure_summary(10));
    assert_eq!(done.stdout, "a&b|c d|é|%PATH%|$HOME");
}

#[test]
fn the_platform_shell_has_the_expected_shape() {
    let (program, args) = shell();
    if cfg!(windows) {
        assert!(program.to_lowercase().ends_with("cmd.exe"), "{program}");
        assert_eq!(args, ["/D", "/S", "/C"]);
    } else {
        assert_eq!((program.as_str(), args.as_slice()), ("sh", ["-c".to_string()].as_slice()));
    }
}

#[test]
fn a_timeout_kills_a_child_and_the_grandchild_it_started() {
    let dir = temp();
    let beat = dir.path().join("beat.txt");
    script(dir.path(), "beat.py", HEARTBEAT);
    let child = script(
        dir.path(),
        "child.py",
        "import subprocess, sys, time\nsubprocess.Popen([sys.executable, 'beat.py', sys.argv[1]])\ntime.sleep(60)\n",
    );
    let started = Instant::now();
    let done = Command::new(python(), dir.path()).arg(&child).arg(&beat).timeout(Duration::from_secs(3)).run().unwrap();
    assert_eq!(done.end, End::TimedOut);
    assert!(done.sample.timed_out);
    assert_eq!(done.sample.exit_code, None);
    assert!(started.elapsed() < Duration::from_secs(20), "took {:?}", started.elapsed());
    assert_writer_is_gone(&beat);
}

#[test]
fn a_chatty_child_cannot_deadlock_and_only_the_end_is_kept() {
    let dir = temp();
    let code = "import sys\n\
        block = 'x' * 65535 + '\\n'\n\
        for i in range(800):\n\
        \x20   sys.stdout.write(block)\n\
        \x20   sys.stderr.write(block)\n\
        sys.stdout.write('END-OUT\\n')\n\
        sys.stderr.write('END-ERR\\n')\n";
    let done = py(dir.path(), code).run().unwrap();
    assert!(done.success(), "{}", done.failure_summary(5));
    for (text, end, truncated) in
        [(&done.stdout, "END-OUT", done.stdout_truncated), (&done.stderr, "END-ERR", done.stderr_truncated)]
    {
        assert!(text.len() <= 1 << 20, "kept {} bytes", text.len());
        assert!(text.len() > 1 << 19, "kept only {} bytes", text.len());
        assert!(text.trim_end().ends_with(end), "ends with {:?}", &text[text.len() - 20..]);
        assert!(truncated);
    }
    let small = py(dir.path(), "print('a' * 5000); print('tail')").keep_tail(100).run().unwrap();
    assert_eq!(small.stdout.len(), 100);
    assert!(small.stdout.ends_with("aaa\ntail\n") || small.stdout.ends_with("aaa\r\ntail\r\n"));
}

#[test]
fn a_small_output_is_kept_whole_and_not_marked_cut() {
    let dir = temp();
    let done = py(dir.path(), "print('hello')").run().unwrap();
    assert_eq!(done.stdout.trim(), "hello");
    assert!(!done.stdout_truncated && !done.stderr_truncated);
}

#[test]
fn output_files_get_everything_even_when_memory_keeps_a_tail() {
    let dir = temp();
    let out = dir.path().join("logs").join("deep").join("out.log");
    let err = dir.path().join("logs").join("err.log");
    let code = "import sys\nfor i in range(40000):\n    print('line %d' % i)\n    sys.stderr.write('e%d\\n' % i)\n";
    let done = py(dir.path(), code).stdout_file(&out).stderr_file(&err).keep_tail(200).run().unwrap();
    assert!(done.success());
    assert!(done.stdout.len() <= 200 && done.stdout.contains("line 39999"));
    let text = std::fs::read_to_string(&out).unwrap();
    assert!(text.starts_with("line 0"));
    assert_eq!(text.lines().count(), 40000);
    assert_eq!(std::fs::read_to_string(&err).unwrap().lines().count(), 40000);
}

#[test]
fn io_linux_block_units_are_checked_and_keep_read_and_write_separate() {
    assert_eq!(Io::from_linux_blocks(3, 5), Some(Io { read_bytes: 1536, write_bytes: 2560 }));
    assert_eq!(Io::from_linux_blocks(0, 0), Some(Io { read_bytes: 0, write_bytes: 0 }));
    assert_eq!(Io::from_linux_blocks(-1, 0), None);
    assert_eq!(Io::from_linux_blocks(0, -1), None);
    assert_eq!(Io::from_linux_blocks(u64::MAX / 512 + 1, 0), None);
    assert_eq!(Io::from_linux_blocks(0, u64::MAX), None);
}

#[test]
fn io_without_usage_is_unknown() {
    assert_eq!(sys::Usage::default().io, None);
    assert_eq!(sys::Usage::default().processes, None);
    assert_eq!(sys::Usage::default().peak_resident_bytes, None);
}

#[cfg(windows)]
#[test]
fn windows_peak_working_set_survives_release_and_excludes_children() {
    let dir = temp();
    let probe =
        py(dir.path(), "import sys; sys.stdout.buffer.write(sys._base_executable.encode('utf-8'))").run().unwrap();
    assert!(probe.success(), "{}", probe.failure_summary(5));
    let code = r#"
import subprocess, sys
allocate = 'block = bytearray(48 << 20); del block'
if sys.argv[1] == 'child':
    subprocess.run([sys.executable, '-S', '-c', allocate], check=True)
else:
    exec(allocate)
"#;
    let measure = |mode: &str, processes| {
        let run = Command::new(probe.stdout.trim(), dir.path())
            .args(["-S", "-c", code, mode])
            .timeout(Duration::from_secs(15))
            .run()
            .unwrap();
        assert!(run.success(), "{}", run.failure_summary(5));
        assert_eq!(run.processes, Some(processes), "{mode}");
        assert!(run.sample.peak_rss_bytes.expect("job commit") >= 48 << 20);
        run.peak_resident_bytes.expect("direct peak working set after exit")
    };
    let direct = measure("direct", 1);
    let delegated = measure("child", 2);
    assert!(direct >= 48 << 20, "{direct}");
    assert!(direct >= delegated + (24 << 20), "{direct} vs {delegated}");
}

#[cfg(windows)]
#[test]
fn windows_job_peak_and_process_count_survive_all_exits() {
    let dir = temp();
    // Bypass the Python launcher, which may add a process of its own.
    let probe =
        py(dir.path(), "import sys; sys.stdout.buffer.write(sys._base_executable.encode('utf-8'))").run().unwrap();
    assert!(probe.success(), "{}", probe.failure_summary(5));
    let program = probe.stdout.trim();
    let alone = Command::new(program, dir.path()).args(["-S", "-c", "pass"]).run().unwrap();
    assert!(alone.success(), "{}", alone.failure_summary(5));
    assert_eq!(alone.processes, Some(1));

    // The overlap is guaranteed by a pipe handshake. Each child holds its allocation
    // until the parent acknowledges it, and both are reaped before their parent exits.
    let code = r#"
import subprocess, sys
worker = """
import ctypes, sys
# Reserve and commit private read/write pages without faulting them into the working set.
allocate = ctypes.windll.kernel32.VirtualAlloc
allocate.restype = ctypes.c_void_p
allocate.argtypes = [ctypes.c_void_p, ctypes.c_size_t, ctypes.c_uint32, ctypes.c_uint32]
if not allocate(None, 32 * 1024**2, 0x2000 | 0x1000, 0x04):
    raise ctypes.WinError()
print('ready', flush=True)
sys.stdin.read()
"""
def start():
    p = subprocess.Popen([sys.executable, '-S', '-c', worker], stdin=subprocess.PIPE, stdout=subprocess.PIPE)
    if p.stdout.readline().strip() != b'ready':
        raise RuntimeError('worker did not allocate')
    return p
def finish(p):
    p.stdin.close()
    if p.wait() != 0:
        raise RuntimeError('worker failed')
if sys.argv[1] == 'together':
    first, second = start(), start()
    finish(first)
    finish(second)
else:
    finish(start())
    finish(start())
"#;
    let measure = |mode: &str| {
        let run = Command::new(program, dir.path())
            .args(["-S", "-c", code, mode])
            .timeout(Duration::from_secs(15))
            .run()
            .unwrap();
        assert!(run.success(), "{}", run.failure_summary(5));
        assert_eq!(run.processes, Some(3), "{mode}");
        run.sample.peak_rss_bytes.expect("job commit after exit")
    };
    let sequential = measure("sequential");
    let concurrent = measure("together");
    eprintln!("Windows job peak committed bytes: sequential={sequential}, concurrent={concurrent}");
    assert!(sequential >= 32 << 20);
    assert!(concurrent >= 64 << 20);
    assert!(concurrent >= sequential + (24 << 20), "{concurrent} vs {sequential}");
}

#[cfg(windows)]
#[test]
fn io_windows_job_includes_descendant_pipe_transfers_before_tail_truncation() {
    let dir = temp();
    let text = "x".repeat(128 * 1024);
    let code = "import subprocess, sys\n\
        child = 'import sys; sys.stdout.buffer.write(sys.stdin.buffer.read())'\n\
        subprocess.run([sys.executable, '-c', child], check=True)\n";
    let done = py(dir.path(), code).stdin_text(&text).keep_tail(4).run().unwrap();
    assert!(done.success(), "{}", done.failure_summary(5));
    assert_eq!(done.stdout, "xxxx");
    assert!(done.stdout_truncated);
    assert!(done.sample.cpu_s.is_some());
    assert!(done.sample.peak_rss_bytes.is_some());
    let io = done.io.expect("Windows job transfer counters");
    assert!(io.read_bytes >= text.len() as u64, "{io:?}");
    assert!(io.write_bytes >= text.len() as u64, "{io:?}");
}

#[test]
fn linux_child_accounting_distinguishes_own_counters_and_unusual_process_names() {
    // Fields 4 to 17. The leader's own counters are all positive.
    let mut fields = [1, 200, 200, 0, -1, 4194304, 9, 0, 7, 0, 10, 4, 0, 0];
    let stat = |fields: &[i32]| {
        let mut bytes = b"200 (a ) b (\xFF\n) Z ".to_vec();
        bytes.extend(fields.iter().map(i32::to_string).collect::<Vec<_>>().join(" ").as_bytes());
        bytes
    };
    assert!(!waited_for_children(&stat(&fields)));
    for field in [11, 13, 16, 17] {
        fields[field - 4] = 1;
        assert!(waited_for_children(&stat(&fields)));
        fields[field - 4] = 0;
    }
    assert!(!waited_for_children(b"1 (short) Z 0 0 0 0 0 0 0 1"));
    assert!(!waited_for_children(b"1 (running) R 0 0 0 0 0 0 0 1 0 1 0 0 0 0"));
}

#[cfg(target_os = "linux")]
#[test]
fn linux_observes_short_waited_for_children_without_any_live_poll() {
    if !Path::new("/proc/self/stat").is_file() {
        return;
    }
    let dir = temp();
    let cmd =
        py(dir.path(), "import subprocess, sys; subprocess.run([sys.executable, '-S', '-c', 'pass'], check=True)");
    let mut running = cmd.spawn().unwrap();
    // Exercise the non-polling wait path regardless of machine load.
    let exit = running.tree.wait(None).unwrap().unwrap();
    running.record_exit(exit);
    let done = running.wait();
    assert!(done.success(), "{}", done.failure_summary(5));
    assert_eq!(done.processes, Some(2));
    assert!(done.sample.cpu_s.is_some());
}

#[cfg(target_os = "linux")]
#[test]
fn linux_observes_a_child_started_by_a_worker_thread_without_claiming_an_exact_count() {
    if !Path::new("/proc/thread-self/children").is_file() {
        return;
    }
    let dir = temp();
    let code = r#"
import subprocess, sys, threading
def worker():
    subprocess.run([sys.executable, '-S', '-c', 'import time; time.sleep(0.6)'], check=True)
    print('finished')
t = threading.Thread(target=worker)
t.start()
t.join()
"#;
    let done = py(dir.path(), code).timeout(Duration::from_secs(10)).run().unwrap();
    assert!(done.success(), "{}", done.failure_summary(5));
    assert_eq!(done.stdout.trim(), "finished");
    assert_eq!(done.processes, Some(2));
    let alone = py(dir.path(), "import time; time.sleep(0.2)").run().unwrap();
    assert!(alone.success());
    assert_eq!(alone.processes, None, "a negative poll cannot establish a single-process workload");
}

#[cfg(target_os = "linux")]
#[test]
fn io_linux_returns_whole_blocks_when_accounting_is_available() {
    let dir = temp();
    let code = "import os, resource\n\
        with open('data', 'wb') as f:\n\
        \x20   f.write(b'x' * 65536)\n\
        \x20   f.flush()\n\
        \x20   os.fsync(f.fileno())\n\
        print(resource.getrusage(resource.RUSAGE_SELF).ru_oublock)\n";
    let done = py(dir.path(), code).run().unwrap();
    assert!(done.success(), "{}", done.failure_summary(5));
    let observed = done.stdout.trim().parse::<u64>().unwrap();
    // tmpfs and page-cache hits can legitimately report zero storage I/O.
    if let Some(io) = done.io {
        assert_eq!(io.read_bytes % 512, 0);
        assert_eq!(io.write_bytes % 512, 0);
        assert!(io.write_bytes >= observed * 512);
    } else {
        assert_eq!(observed, 0);
        assert!(!Path::new("/proc/self/io").is_file());
    }
}

#[cfg(all(unix, not(target_os = "linux")))]
#[test]
fn io_on_other_unix_systems_is_unknown() {
    let dir = temp();
    let done = py(dir.path(), "print('x')").run().unwrap();
    assert!(done.success());
    assert_eq!(done.io, None);
    assert_eq!(done.processes, None);
}

#[test]
fn cpu_time_and_peak_memory_are_reported_for_a_busy_child() {
    let dir = temp();
    let code = "import time\nblock = bytearray(150 * 1024 * 1024)\nfor i in range(0, len(block), 4096):\n    block[i] = 1\nend = time.time() + 0.6\nwhile time.time() < end or time.process_time() < 0.5:\n    pass\n";
    let done = py(dir.path(), code).run().unwrap();
    assert!(done.success());
    let cpu = done.sample.cpu_s.expect("cpu time");
    let peak = done.sample.peak_rss_bytes.expect("peak memory");
    #[cfg(unix)]
    assert!(done.peak_resident_bytes.is_none(), "wait4 can include descendants");
    assert!(cpu >= 0.4, "cpu {cpu}");
    assert!(cpu <= done.sample.wall_s * 3.0 + 1.0, "cpu {cpu} wall {}", done.sample.wall_s);
    assert!(peak >= 120_000_000, "peak {peak}");
    assert!(peak < 4_000_000_000, "peak {peak}");
    assert!(done.sample.wall_s >= 0.6);
}

#[test]
fn cpu_time_counts_the_children_of_the_child_too() {
    let dir = temp();
    // Burn processor time, not elapsed time: a busy machine gives the child only a share of each second.
    let burn = script(
        dir.path(),
        "burn.py",
        "import time\nwhile time.process_time() < 0.8:\n    pass\nprint(time.process_time())\n",
    );
    let parent =
        script(dir.path(), "parent.py", "import subprocess, sys\nsubprocess.run([sys.executable, sys.argv[1]])\n");
    let done = Command::new(python(), dir.path()).arg(&parent).arg(&burn).run().unwrap();
    assert!(done.success());
    let child = done.stdout.trim().parse::<f64>().unwrap();
    let total = done.sample.cpu_s.unwrap();
    // The clocks may round by one 15.6 ms tick.
    assert!(child >= 0.8 && total >= child - 0.02, "cpu {total}, the child alone used {child}");
}

#[test]
fn text_is_fed_to_standard_input_exactly() {
    let dir = temp();
    let text = "héllo\r\nwörld 日本\n\nlast line without newline";
    let done =
        py(dir.path(), "import sys; sys.stdout.buffer.write(sys.stdin.buffer.read())").stdin_text(text).run().unwrap();
    assert!(done.success());
    assert_eq!(done.stdout, text);
}

#[test]
fn a_program_that_never_reads_its_input_still_finishes() {
    let dir = temp();
    let big = "x".repeat(8 << 20);
    let done = py(dir.path(), "print('done')").stdin_text(big).run().unwrap();
    assert!(done.success());
    assert_eq!(done.stdout.trim(), "done");
}

#[test]
fn invalid_utf8_is_replaced_not_an_error() {
    let dir = temp();
    let done = py(dir.path(), "import sys; sys.stdout.buffer.write(b'a\\xff\\xfeb')").run().unwrap();
    assert!(done.success());
    assert_eq!(done.stdout, "a\u{fffd}\u{fffd}b");
}

#[test]
fn guarded_capture_accepts_the_exact_budget_independently_on_both_streams() {
    let dir = temp();
    let guard = OutputGuard::new(4);
    let done = py(dir.path(), "import sys; sys.stdout.write('1234'); sys.stderr.write('abcd')")
        .watch_output(&guard)
        .run()
        .unwrap();
    assert!(done.success());
    assert!(guard.issue().is_none());
    assert_eq!(done.stdout, "1234");
    assert_eq!(done.stderr, "abcd");
}

#[test]
fn failed_log_writes_cannot_look_like_a_complete_recording() {
    let dir = temp();
    let path = script(dir.path(), "log", "");
    let read_only = std::fs::File::open(&path).unwrap();
    let guard = OutputGuard::new(100);
    let drain = Drain::start(&b"payload"[..], 64, Some(read_only), Some(guard.clone()), "stdout");
    assert!(drain.wait_until(Instant::now() + Duration::from_secs(5)));
    assert!(matches!(guard.issue(), Some(OutputIssue::Io { stream: "stdout", .. })));
    assert_eq!(size(&path), 0);
}

#[test]
fn a_grandchild_that_keeps_the_pipes_open_cannot_hang_run() {
    let dir = temp();
    let beat = dir.path().join("beat.txt");
    script(dir.path(), "beat.py", HEARTBEAT);
    let child = script(
        dir.path(),
        "child.py",
        "import subprocess, sys, time\nsubprocess.Popen([sys.executable, 'beat.py', sys.argv[1]])\ntime.sleep(1)\nprint('child done')\n",
    );
    let started = Instant::now();
    let guard = OutputGuard::new(1024);
    let done = Command::new(python(), dir.path()).arg(&child).arg(&beat).watch_output(&guard).run().unwrap();
    assert_eq!(done.end, End::Exited(0));
    assert!(matches!(guard.issue(), Some(OutputIssue::Unclosed)));
    assert_eq!(done.stdout.trim(), "child done");
    assert!(started.elapsed() < Duration::from_secs(15), "took {:?}", started.elapsed());
    assert_writer_is_gone(&beat);
}

#[test]
fn a_missing_program_is_a_fault_with_a_hint() {
    let dir = temp();
    let err = Command::new("definitely-not-a-real-program-xyz", dir.path()).run().unwrap_err();
    let fault = Fault::of(&err).expect("a fault");
    assert_eq!(fault.code, "program-not-found");
    assert!(fault.hint.as_deref().unwrap().contains("PATH"));
}

#[test]
fn a_missing_folder_is_a_fault_with_a_hint() {
    let dir = temp();
    let err = Command::new(python(), dir.path().join("nope")).arg("-V").run().unwrap_err();
    let fault = Fault::of(&err).expect("a fault");
    assert_eq!(fault.code, "folder-missing");
    assert!(fault.hint.is_some());
}

#[test]
fn environment_variables_are_set_and_removed_in_order() {
    let dir = temp();
    let code = "import os; print(os.environ.get('FA_ONE', '-'), os.environ.get('FA_TWO', '-'), os.environ.get('FA_THREE', '-'))";
    let done = py(dir.path(), code)
        .env("FA_ONE", "1")
        .env("FA_TWO", "2")
        .env_remove("FA_TWO")
        .envs([("FA_THREE", "3 é")])
        .run()
        .unwrap();
    assert_eq!(done.stdout.trim(), "1 - 3 é");
}

#[test]
fn a_path_set_on_the_command_is_used_to_find_the_program() {
    let dir = temp();
    let bin = dir.path().join("bin");
    std::fs::create_dir(&bin).unwrap();
    let tool = if cfg!(windows) { "fa-tool.cmd" } else { "fa-tool" };
    let body = if cfg!(windows) { "@echo off\r\necho from the tool\r\n" } else { "#!/bin/sh\necho from the tool\n" };
    let file = script(&bin, tool, body);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let _ = file;
    let system = std::env::var_os("PATH").unwrap_or_default();
    let joined = std::env::join_paths(std::iter::once(bin.clone()).chain(std::env::split_paths(&system))).unwrap();
    let done = Command::new("fa-tool", dir.path()).env("PATH", joined).run().unwrap();
    assert!(done.success(), "{}", done.failure_summary(5));
    assert_eq!(done.stdout.trim(), "from the tool");
}

#[cfg(windows)]
#[test]
fn a_cmd_shim_runs_with_its_arguments_intact() {
    let dir = temp();
    script(dir.path(), "shim.cmd", "@echo off\r\necho first=%1\r\necho second=%2\r\nexit /b 7\r\n");
    let cmd = Cmd::Argv(vec!["shim".into(), "a b".into(), "x&y".into()]);
    let done = Command::from_cmd(&cmd, dir.path()).env("PATH", dir.path()).run().unwrap();
    assert_eq!(done.end, End::Exited(7));
    let lines: Vec<&str> = done.stdout.lines().map(str::trim).collect();
    assert_eq!(&lines[..2], ["first=\"a b\"", "second=\"x&y\""]);
}

#[cfg(unix)]
#[test]
fn a_program_stopped_by_a_signal_is_reported_as_signaled() {
    let dir = temp();
    let done = py(dir.path(), "import os, signal; os.kill(os.getpid(), signal.SIGKILL)").run().unwrap();
    assert_eq!(done.end, End::Signaled(9));
    assert_eq!(done.sample.exit_code, None);
}

#[test]
fn a_running_program_hands_over_its_pipes_for_a_harness() {
    let dir = temp();
    let code = "import sys\nfor line in sys.stdin:\n    sys.stdout.write(line.upper())\n    sys.stdout.flush()\n";
    let mut running = py(dir.path(), code).pipe_stdin().pipe_stdout().spawn().unwrap();
    let mut stdin = running.take_stdin().expect("stdin");
    let mut stdout = std::io::BufReader::new(running.take_stdout().expect("stdout"));
    let mut reply = String::new();
    for word in ["alpha", "beta"] {
        writeln!(stdin, "{word}").unwrap();
        stdin.flush().unwrap();
        reply.clear();
        std::io::BufRead::read_line(&mut stdout, &mut reply).unwrap();
        assert_eq!(reply.trim(), word.to_uppercase());
    }
    drop(stdin);
    let done = running.wait();
    assert!(done.success());
    assert_eq!(done.stdout, "", "a piped stdout belongs to the caller");
}

#[test]
fn try_wait_sees_the_end_of_a_short_program_and_wait_still_has_its_output() {
    let dir = temp();
    let mut running = py(dir.path(), "print('short')").spawn().unwrap();
    assert!(running.pid() > 0);
    let started = Instant::now();
    let end = loop {
        if let Some(end) = running.try_wait().unwrap() {
            break end;
        }
        assert!(started.elapsed() < Duration::from_secs(20));
        std::thread::sleep(Duration::from_millis(10));
    };
    assert_eq!(end, End::Exited(0));
    assert_eq!(running.wait().stdout.trim(), "short");
}

#[test]
fn kill_tree_stops_a_server_and_wait_reports_killed() {
    let dir = temp();
    let beat = dir.path().join("beat.txt");
    let beat_script = script(dir.path(), "beat.py", HEARTBEAT);
    let mut running = Command::new(python(), dir.path()).arg(&beat_script).arg(&beat).spawn().unwrap();
    let started = Instant::now();
    while size(&beat) == 0 {
        assert!(started.elapsed() < Duration::from_secs(20), "the program never started");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(running.try_wait().unwrap(), None);
    running.kill_tree();
    let done = running.wait();
    assert_eq!(done.end, End::Killed);
    assert!(!done.success());
    assert_writer_is_gone(&beat);
}

#[test]
fn dropping_a_running_program_kills_its_tree() {
    let dir = temp();
    let beat = dir.path().join("beat.txt");
    script(dir.path(), "beat.py", HEARTBEAT);
    let child = script(
        dir.path(),
        "child.py",
        "import subprocess, sys, time\nsubprocess.Popen([sys.executable, 'beat.py', sys.argv[1]])\ntime.sleep(60)\n",
    );
    let running = Command::new(python(), dir.path()).arg(&child).arg(&beat).spawn().unwrap();
    let started = Instant::now();
    while size(&beat) == 0 {
        assert!(started.elapsed() < Duration::from_secs(20), "the grandchild never started");
        std::thread::sleep(Duration::from_millis(20));
    }
    drop(running);
    assert_writer_is_gone(&beat);
}

#[test]
fn a_time_limit_applies_to_a_spawned_program_too() {
    let dir = temp();
    let running = py(dir.path(), "import time; time.sleep(60)").timeout(Duration::from_millis(500)).spawn().unwrap();
    let started = Instant::now();
    let done = running.wait();
    assert_eq!(done.end, End::TimedOut);
    assert!(started.elapsed() < Duration::from_secs(20));
}

#[test]
fn wall_time_is_close_to_the_real_duration_of_a_short_program() {
    let dir = temp();
    let done = py(dir.path(), "import time; time.sleep(0.4)").run().unwrap();
    assert!(done.sample.wall_s >= 0.4, "{}", done.sample.wall_s);
    assert!(done.sample.wall_s < 5.0, "{}", done.sample.wall_s);
}

#[test]
fn the_failure_summary_is_the_end_of_stderr_then_stdout_then_a_sentence() {
    let sample = RunSample::default();
    let base = Completed {
        end: End::Exited(1),
        stdout: "out 1\nout 2\n".into(),
        stderr: "\ne1\ne2\ne3\ne4\n\n".into(),
        stdout_truncated: false,
        stderr_truncated: false,
        sample,
        peak_resident_bytes: None,
        io: None,
        processes: None,
        outlived: Some(Duration::ZERO),
    };
    assert_eq!(base.failure_summary(2), "e3\ne4");
    assert_eq!(base.failure_summary(10), "e1\ne2\ne3\ne4");
    let only_out = Completed { stderr: "  \n".into(), ..base.clone() };
    assert_eq!(only_out.failure_summary(1), "out 2");
    let nothing = Completed { stdout: String::new(), stderr: String::new(), ..base.clone() };
    assert!(nothing.failure_summary(5).contains("exit"), "{}", nothing.failure_summary(5));
    let timed = Completed { end: End::TimedOut, ..nothing.clone() };
    assert!(timed.failure_summary(5).contains("ran out of time"));
}

#[test]
fn display_shows_the_shell_line_or_a_quoted_command() {
    let dir = Path::new(".");
    assert_eq!(Command::from_cmd(&Cmd::Shell("  make test  ".into()), dir).display(), "make test");
    let argv = Command::from_cmd(&Cmd::Argv(vec!["python".into(), "-m".into(), "my tests".into()]), dir);
    assert_eq!(argv.display(), "python -m \"my tests\"");
}

#[test]
fn an_empty_command_is_a_usage_fault() {
    let dir = temp();
    for cmd in [Cmd::Shell("   ".into()), Cmd::Argv(vec![])] {
        let err = Command::from_cmd(&cmd, dir.path()).run().unwrap_err();
        let fault = Fault::of(&err).expect("a fault");
        assert_eq!((fault.code.as_str(), fault.exit.code()), ("empty-command", 2));
    }
}

#[test]
fn commands_and_running_programs_can_move_between_threads() {
    fn is_send<T: Send>() {}
    is_send::<Command>();
    is_send::<Running>();
    is_send::<Completed>();
}

/// The name of Python as a person would type it.
fn bare_python() -> &'static str {
    if cfg!(windows) { "python" } else { "python3" }
}

#[test]
fn a_bare_program_name_is_found_on_the_inherited_path() {
    let dir = temp();
    let done = Command::new(bare_python(), dir.path()).arg("--version").run().unwrap();
    assert!(done.success(), "{}", done.failure_summary(5));
    assert!(format!("{}{}", done.stdout, done.stderr).contains("Python"));

    // Setting some other variable must not stop the lookup either.
    let done = Command::new(bare_python(), dir.path()).arg("--version").env("FA_OTHER", "1").run().unwrap();
    assert!(done.success(), "{}", done.failure_summary(5));

    let git = Command::new("git", dir.path()).arg("--version").run().unwrap();
    assert!(git.success(), "{}", git.failure_summary(5));
    assert!(git.stdout.starts_with("git version"), "{}", git.stdout);
}

#[test]
fn an_argv_command_with_a_bare_name_runs_without_any_path_setting() {
    let dir = temp();
    let cmd = Cmd::Argv(vec![bare_python().into(), "-c".into(), "print('é ok')".into()]);
    let done = Command::from_cmd(&cmd, dir.path()).run().unwrap();
    assert!(done.success(), "{}", done.failure_summary(5));
    assert_eq!(done.stdout.trim(), "é ok");
}

#[cfg(windows)]
#[test]
fn a_bare_cmd_shim_on_the_real_path_runs() {
    // npm and pnpm are .cmd shims on Windows. Use whichever this machine has.
    let shim = ["npm", "pnpm", "yarn"]
        .into_iter()
        .find(|name| which(name).is_some_and(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("cmd"))));
    let Some(shim) = shim else { return };
    let dir = temp();
    let done = Cmd::Argv(vec![shim.into(), "--version".into()]);
    let done = Command::from_cmd(&done, dir.path()).run().unwrap();
    assert!(done.success(), "{shim}: {}", done.failure_summary(5));
    assert!(done.stdout.trim().chars().next().is_some_and(|c| c.is_ascii_digit()), "{}", done.stdout);
}

#[test]
fn wall_time_is_the_real_run_time_even_when_wait_is_called_late() {
    let dir = temp();
    let running = py(dir.path(), "print('quick')").spawn().unwrap();
    std::thread::sleep(Duration::from_secs(2));
    let done = running.wait();
    assert!(done.success());
    assert!(done.sample.wall_s < 1.5, "wall_s counted the wait: {}", done.sample.wall_s);
    assert_eq!(done.stdout.trim(), "quick");
}

#[test]
fn a_late_wait_cannot_approve_a_program_that_finished_after_its_deadline() {
    let dir = temp();
    let running = py(dir.path(), "import time; time.sleep(0.15)").timeout(Duration::from_millis(75)).spawn().unwrap();
    std::thread::sleep(Duration::from_secs(1));
    let done = running.wait();
    assert_eq!(done.end, End::TimedOut);
    assert!(done.sample.timed_out);
    assert_eq!(done.sample.exit_code, None);
}

#[cfg(windows)]
#[test]
#[ignore = "manual timing of a no-op shell command"]
fn windows_short_command_overhead() {
    let dir = temp();
    let cmd = Command::from_cmd(&Cmd::Shell("exit /b 0".into()), dir.path());
    let mut samples = Vec::new();
    for _ in 0..31 {
        let run = cmd.run().unwrap();
        assert!(run.success());
        assert_eq!(run.processes, Some(1));
        samples.push(run.sample.wall_s * 1000.);
    }
    samples.sort_by(f64::total_cmp);
    eprintln!("Windows short command (31 runs): median {:.3} ms, min {:.3} ms", samples[15], samples[0]);
}

#[test]
fn an_untaken_piped_stdin_is_closed_so_wait_cannot_hang() {
    let dir = temp();
    let started = Instant::now();
    let running = py(dir.path(), "import sys; data = sys.stdin.read(); print(len(data))")
        .pipe_stdin()
        .timeout(Duration::from_secs(60))
        .spawn()
        .unwrap();
    let done = running.wait();
    assert_eq!(done.end, End::Exited(0), "{}", done.failure_summary(5));
    assert_eq!(done.stdout.trim(), "0");
    assert!(started.elapsed() < Duration::from_secs(30));
}

#[test]
fn an_untaken_piped_stdout_is_drained_so_a_chatty_child_cannot_block() {
    let dir = temp();
    let started = Instant::now();
    let running = py(dir.path(), "import sys; sys.stdout.write('x' * 300000); print('END')")
        .pipe_stdout()
        .timeout(Duration::from_secs(60))
        .spawn()
        .unwrap();
    let done = running.wait();
    assert_eq!(done.end, End::Exited(0), "{}", done.failure_summary(5));
    assert!(done.stdout.trim_end().ends_with("xEND"), "kept {} bytes", done.stdout.len());
    assert!(started.elapsed() < Duration::from_secs(30));
}

#[test]
fn a_taken_piped_stdout_is_still_the_callers_alone() {
    let dir = temp();
    let mut running = py(dir.path(), "print('for the caller')").pipe_stdout().spawn().unwrap();
    let mut text = String::new();
    running.take_stdout().expect("stdout").read_to_string(&mut text).unwrap();
    assert_eq!(text.trim(), "for the caller");
    assert_eq!(running.wait().stdout, "");
}
