//! Small helpers: paths, processes, number formatting.

use anyhow::{Context, Result, anyhow};
use std::ffi::OsString;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

pub fn absolute(p: &Path) -> PathBuf {
    std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf())
}

/// `std::env::join_paths` for PYTHONPATH, DOTNET_STARTUP_HOOKS and the like, but an entry holding the
/// separator (`:` on Unix, `;` on Windows, where join_paths would quote it and Python wouldn't unquote it)
/// is an error that names it.
pub fn join_search_path(paths: impl IntoIterator<Item = PathBuf>) -> Result<OsString> {
    let paths: Vec<PathBuf> = paths.into_iter().collect();
    let sep = if cfg!(windows) { ';' } else { ':' };
    for p in &paths {
        let s = p.to_string_lossy();
        if let Some(c) = s.chars().find(|&c| c == sep || (cfg!(windows) && c == '"')) {
            return Err(anyhow!("`{s}` can't go on a search path: it contains `{c}`"));
        }
    }
    Ok(std::env::join_paths(&paths)?)
}

/// "python3" from "python3", "/usr/bin/python3" or "C:\\Python\\python.exe", on any OS.
pub fn program_stem(program: &str) -> String {
    let name = program.rsplit(['/', '\\']).next().unwrap_or(program).to_ascii_lowercase();
    name.strip_suffix(".exe").unwrap_or(&name).to_string()
}

pub fn forward_slashes(p: &Path) -> String {
    p.to_string_lossy().replace('\\', "/")
}

/// `p` as a report names it: from the project's folder, with forward slashes.
pub fn relative(root: &Path, p: &Path) -> String {
    forward_slashes(p.strip_prefix(root).unwrap_or(p))
}

/// The files under `start` that `keep` wants, in name order. A folder that starts with a dot, or that
/// `skip` names, is not entered.
pub fn files_under(start: &Path, skip: &[&str], keep: impl Fn(&str, &Path) -> bool) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![start.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for e in entries.flatten() {
            let p = e.path();
            let name = e.file_name().to_string_lossy().into_owned();
            if p.is_dir() {
                if !name.starts_with('.') && !skip.contains(&name.as_str()) {
                    stack.push(p);
                }
            } else if keep(&name, &p) {
                out.push(p);
            }
        }
    }
    out.sort();
    out
}

pub fn output(cmd: &mut Command, what: &str) -> Result<Output> {
    cmd.output().with_context(|| format!("couldn't start {what} ({})", cmd.get_program().to_string_lossy()))
}

/// Like [`output`], but stops the command once `limit` has passed: asks it to close first (WM_CLOSE on Windows,
/// SIGTERM elsewhere), so it can shut down cleanly and write what it has, then ends it for good after `grace`.
/// Also says whether it had to be stopped.
pub fn output_for(cmd: &mut Command, what: &str, limit: Option<Duration>, grace: Duration) -> Result<(Output, bool)> {
    output_signalling(cmd, what, limit, grace, "TERM")
}

/// output_for, asking the process to stop with this signal on Unix (INT is Ctrl+C).
pub fn output_signalling(
    cmd: &mut Command,
    what: &str,
    limit: Option<Duration>,
    grace: Duration,
    signal: &str,
) -> Result<(Output, bool)> {
    output_stopping(cmd, what, limit, grace, signal, || true)
}

/// output_signalling, for an app that saves its own results on time: where it can't be asked to close (a
/// console app on Windows), it's left to run, at most `grace` longer, until `saved` says they're written.
pub fn output_stopping(
    cmd: &mut Command,
    what: &str,
    limit: Option<Duration>,
    grace: Duration,
    signal: &str,
    saved: impl Fn() -> bool,
) -> Result<(Output, bool)> {
    let Some(limit) = limit else { return Ok((output(cmd, what)?, false)) };
    let mut child = cmd
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("couldn't start {what} ({})", cmd.get_program().to_string_lossy()))?;
    /// Copies what `r` yields into `sink` as it arrives, so a reader still blocked later has left what it got.
    fn drain<R: Read + Send + 'static>(r: Option<R>, sink: Arc<Mutex<Vec<u8>>>) -> std::thread::JoinHandle<()> {
        std::thread::spawn(move || {
            let Some(mut r) = r else { return };
            let mut chunk = [0u8; 8192];
            loop {
                match r.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(n) => sink.lock().unwrap_or_else(PoisonError::into_inner).extend_from_slice(&chunk[..n]),
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                    Err(_) => break,
                }
            }
        })
    }
    let (out_buf, err_buf) = (Arc::new(Mutex::new(Vec::new())), Arc::new(Mutex::new(Vec::new())));
    let readers = [drain(child.stdout.take(), out_buf.clone()), drain(child.stderr.take(), err_buf.clone())];
    let started = Instant::now();
    let mut asked: Option<(Instant, bool)> = None;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        match asked {
            None if started.elapsed() >= limit => asked = Some((Instant::now(), ask_to_close(child.id(), signal))),
            Some((at, closing)) if at.elapsed() >= grace || (!closing && saved()) => {
                let _ = child.kill();
                break child.wait()?;
            }
            _ => {}
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    // A grandchild that inherited the pipes keeps them open after the app is gone, and its output isn't the app's:
    // wait a moment for the rest of what the app wrote, then take what there is and let the readers go.
    let until = Instant::now() + PIPE_GRACE;
    while readers.iter().any(|r| !r.is_finished()) && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(10));
    }
    let take = |buf: &Mutex<Vec<u8>>| std::mem::take(&mut *buf.lock().unwrap_or_else(PoisonError::into_inner));
    let out = Output { status, stdout: take(&out_buf), stderr: take(&err_buf) };
    Ok((out, asked.is_some()))
}

/// How long output_stopping waits for the pipes to close once the app has ended.
const PIPE_GRACE: Duration = Duration::from_secs(2);

/// Ask a process to close the way a user would. False if it can't be asked (a console app on Windows).
fn ask_to_close(pid: u32, signal: &str) -> bool {
    let flag = format!("-{signal}");
    let (program, args) = if cfg!(windows) { ("taskkill", ["/PID"]) } else { ("kill", [flag.as_str()]) };
    Command::new(program)
        .args(args)
        .arg(pid.to_string())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

pub fn combined(out: &Output) -> String {
    format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr))
}

pub fn tail(text: &str, n: usize) -> String {
    let lines: Vec<&str> = text.trim_end().lines().collect();
    lines[lines.len().saturating_sub(n)..].join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_search_path_entry_with_the_separator_is_named_in_the_error() {
        let sep = if cfg!(windows) { ';' } else { ':' };
        let ok = join_search_path([PathBuf::from("a"), PathBuf::from("b")]).unwrap();
        assert_eq!(std::env::split_paths(&ok).count(), 2);
        let err = join_search_path([PathBuf::from("a"), PathBuf::from(format!("x{sep}y"))]).unwrap_err().to_string();
        assert!(err.contains(&format!("x{sep}y")) && err.contains("can't go on a search path"), "{err}");
    }

    #[test]
    fn a_grandchild_holding_the_pipes_does_not_hold_up_the_result() {
        // the app prints and exits, but leaves a process behind that inherited its stdout and stderr
        let mut cmd = if cfg!(windows) {
            let mut c = Command::new("cmd");
            c.args(["/C", "echo hi & start /B ping -n 20 127.0.0.1 > nul"]);
            c
        } else {
            let mut c = Command::new("sh");
            c.args(["-c", "echo hi; sleep 20 &"]);
            c
        };
        let started = Instant::now();
        let (out, stopped) = output_stopping(
            &mut cmd,
            "the test app",
            Some(Duration::from_secs(60)),
            Duration::from_secs(1),
            "TERM",
            || true,
        )
        .unwrap();
        assert!(started.elapsed() < Duration::from_secs(15), "waited for the grandchild: {:?}", started.elapsed());
        assert!(!stopped && out.status.success());
        assert!(String::from_utf8_lossy(&out.stdout).contains("hi"), "{:?}", out.stdout);
    }

    #[test]
    fn output_stopping_keeps_everything_a_finished_app_wrote() {
        let mut cmd = if cfg!(windows) {
            let mut c = Command::new("cmd");
            c.args(["/C", "echo out & echo err 1>&2"]);
            c
        } else {
            let mut c = Command::new("sh");
            c.args(["-c", "echo out; echo err >&2"]);
            c
        };
        let (out, stopped) = output_stopping(
            &mut cmd,
            "the test app",
            Some(Duration::from_secs(60)),
            Duration::from_secs(1),
            "TERM",
            || true,
        )
        .unwrap();
        assert!(!stopped);
        assert!(String::from_utf8_lossy(&out.stdout).starts_with("out"), "{:?}", out.stdout);
        assert!(String::from_utf8_lossy(&out.stderr).starts_with("err"), "{:?}", out.stderr);
    }
}
