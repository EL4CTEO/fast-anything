//! Small helpers: paths, processes, number formatting.

use anyhow::{Context, Result, anyhow};
use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::hash::{BuildHasherDefault, Hash, Hasher};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

/// Fast non-cryptographic hasher for internal integer and string-keyed profile tables.
#[derive(Default)]
pub struct FxHasher {
    hash: u64,
}

const FX_K: u64 = 0x517c_c1b7_2722_0a95;

impl FxHasher {
    #[inline]
    fn add(&mut self, word: u64) {
        self.hash = (self.hash.rotate_left(5) ^ word).wrapping_mul(FX_K);
    }
}

impl Hasher for FxHasher {
    #[inline]
    fn write(&mut self, mut bytes: &[u8]) {
        while bytes.len() >= 8 {
            let word =
                u64::from_ne_bytes([bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7]]);
            self.add(word);
            bytes = &bytes[8..];
        }
        if bytes.len() >= 4 {
            let word = u32::from_ne_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
            self.add(u64::from(word));
            bytes = &bytes[4..];
        }
        if bytes.len() >= 2 {
            let word = u16::from_ne_bytes([bytes[0], bytes[1]]);
            self.add(u64::from(word));
            bytes = &bytes[2..];
        }
        if let Some(&b) = bytes.first() {
            self.add(u64::from(b));
        }
    }

    #[inline]
    fn write_u8(&mut self, i: u8) {
        self.add(u64::from(i));
    }

    #[inline]
    fn write_u16(&mut self, i: u16) {
        self.add(u64::from(i));
    }

    #[inline]
    fn write_u32(&mut self, i: u32) {
        self.add(u64::from(i));
    }

    #[inline]
    fn write_u64(&mut self, i: u64) {
        self.add(i);
    }

    #[inline]
    fn write_usize(&mut self, i: usize) {
        self.add(i as u64);
    }

    #[inline]
    fn finish(&self) -> u64 {
        self.hash
    }
}

pub type FastMap<K, V> = HashMap<K, V, BuildHasherDefault<FxHasher>>;
pub type FastSet<K> = HashSet<K, BuildHasherDefault<FxHasher>>;

/// Stack-backed small set for deduplicating call-stack frames without heap allocation on typical stacks.
pub struct SmallSeen<T: Copy + Eq + Hash> {
    inline: [Option<T>; 16],
    len: usize,
    spill: Option<FastSet<T>>,
}

impl<T: Copy + Eq + Hash> SmallSeen<T> {
    #[inline]
    pub fn new() -> Self {
        Self { inline: [None; 16], len: 0, spill: None }
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.spill.as_ref().map_or(self.len == 0, FastSet::is_empty)
    }

    #[inline]
    pub fn clear(&mut self) {
        self.len = 0;
        if let Some(spill) = &mut self.spill {
            spill.clear();
        }
    }

    #[inline]
    pub fn insert(&mut self, value: T) -> bool {
        if let Some(spill) = &mut self.spill {
            return spill.insert(value);
        }
        if self.len == 0 {
            self.inline[0] = Some(value);
            self.len = 1;
            return true;
        }
        for slot in &self.inline[..self.len] {
            if *slot == Some(value) {
                return false;
            }
        }
        if self.len < self.inline.len() {
            self.inline[self.len] = Some(value);
            self.len += 1;
            return true;
        }
        let mut spill: FastSet<T> = FastSet::with_capacity_and_hasher(32, BuildHasherDefault::default());
        spill.insert(value);
        for slot in &self.inline[..self.len] {
            if let Some(v) = *slot {
                spill.insert(v);
            }
        }
        self.spill = Some(spill);
        true
    }
}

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

    #[test]
    fn small_seen_remains_exact_after_spill_and_clear_reuse() {
        const NAMES: [&str; 24] = [
            "f0", "f1", "f2", "f3", "f4", "f5", "f6", "f7", "f8", "f9", "f10", "f11", "f12", "f13", "f14", "f15",
            "f16", "f17", "f18", "f19", "f20", "f21", "f22", "f23",
        ];
        let mut seen = SmallSeen::<&str>::new();
        assert!(seen.is_empty());
        for (i, &name) in NAMES[..20].iter().enumerate() {
            assert!(seen.insert(name), "first insert {i}");
            assert!(!seen.is_empty());
        }
        seen.clear();
        assert!(seen.is_empty());

        assert!(seen.insert("first"));
        assert!(!seen.is_empty());
        assert!(!seen.insert("first"), "duplicate first frame after spill+clear must be rejected");
        assert!(!seen.is_empty());

        seen.clear();
        assert!(seen.is_empty());
        assert!(seen.insert("other"));
        assert!(!seen.is_empty());
        assert!(!seen.insert("other"));

        // Multiple spill -> clear -> recursive cycles.
        for round in 0..3 {
            seen.clear();
            assert!(seen.is_empty());
            for &name in &NAMES[..20 + round] {
                assert!(seen.insert(name));
                assert!(!seen.is_empty());
            }
            seen.clear();
            assert!(seen.is_empty());
            let rec = NAMES[20 + round];
            assert!(seen.insert(rec));
            assert!(!seen.is_empty());
            assert!(!seen.insert(rec), "round {round}: recursive frame after spill+clear must not reinsert");
        }
    }
}
