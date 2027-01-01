//! One server: started without a shell, watched while it is used, and stopped with all it started.

use std::ffi::OsString;
use std::net::{Ipv4Addr, TcpListener};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, anyhow, bail, ensure};
use fa_sys::proc::{self, Command, End, Running};

use super::scenario::Scenario;

/// The running server as its user sees it.
#[derive(Debug)]
pub(crate) struct Live {
    pub port: u16,
    pub pid: u32,
    stopped: AtomicBool,
}

impl Live {
    /// Fails once the server has to be given up on. [`with_server`] then says why.
    pub fn check(&self) -> Result<()> {
        ensure!(!self.stopped.load(Ordering::Relaxed), "The service was stopped.");
        Ok(())
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Launch<'a> {
    pub root: &'a Path,
    pub scenario: &'a Scenario,
    pub env: &'a [(&'a str, OsString)],
    /// Another program already watches our process group and kills it as a whole.
    #[cfg_attr(not(unix), allow(dead_code))]
    pub supervised: bool,
    /// The end of the caller's own time, when that is sooner than the scenario's.
    pub until: Option<Instant>,
}

enum Process {
    Tree(Box<Running>),
    /// Unix, when supervised: the server stays in our group, so whoever kills us takes it too.
    #[cfg(unix)]
    Child(std::process::Child),
}

impl Process {
    fn pid(&self) -> u32 {
        match self {
            Process::Tree(tree) => tree.pid(),
            #[cfg(unix)]
            Process::Child(child) => child.id(),
        }
    }

    /// Why the server is gone, if it is within `wait`.
    fn gone(&mut self, wait: Duration) -> Option<String> {
        let status = match self {
            Process::Tree(tree) => match tree.wait_timeout(wait) {
                Ok(None) => return None,
                Ok(Some(End::Exited(code))) => format!(" (exit {code})"),
                _ => String::new(),
            },
            #[cfg(unix)]
            Process::Child(child) => {
                std::thread::sleep(wait);
                match child.try_wait() {
                    Ok(None) => return None,
                    Ok(Some(end)) => end.code().map(|code| format!(" (exit {code})")).unwrap_or_default(),
                    Err(_) => String::new(),
                }
            }
        };
        Some(format!("Service exited early{status}. Check the server and its HOST and PORT settings."))
    }

    fn stop(&mut self) {
        match self {
            Process::Tree(tree) => tree.kill_tree(),
            #[cfg(unix)]
            Process::Child(child) => {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }

    /// Stops it and waits, so its files are free to remove.
    fn finish(mut self) {
        self.stop();
        match self {
            Process::Tree(tree) => drop(tree.wait()),
            #[cfg(unix)]
            Process::Child(_) => {}
        }
    }
}

/// `npm` is a batch file on Windows. Its script runs directly, so that arguments stay as they are.
fn program(root: &Path, start: &[String]) -> Result<(PathBuf, Vec<String>)> {
    let (name, args) = start.split_first().context("Service start needs an executable.")?;
    let mut args = args.to_vec();
    let failed = || anyhow!("Could not run the service. Check the start command.");
    if !cfg!(windows) {
        return Ok((name.into(), args));
    }
    if name.eq_ignore_ascii_case("npm") || name.eq_ignore_ascii_case("npm.cmd") {
        let node = crate::paths::tool("node", crate::paths::PROGRAMS).ok_or_else(failed)?;
        let npm = node.with_file_name("node_modules").join("npm").join("bin").join("npm-cli.js");
        ensure!(npm.is_file(), "npm was not found next to Node. Use the server executable directly.");
        args.insert(0, npm.to_string_lossy().into_owned());
        return Ok((node, args));
    }
    let found = proc::which(name).or_else(|| proc::which(&root.join(name).to_string_lossy()));
    let batch = found.is_some_and(|path| {
        path.extension().is_some_and(|e| e.eq_ignore_ascii_case("cmd") || e.eq_ignore_ascii_case("bat"))
    });
    ensure!(!batch, "Could not run the service. Batch files need a shell. Start the program itself.");
    Ok((name.into(), args))
}

fn start(launch: Launch, port: u16, temp: &Path) -> Result<Process> {
    let fill = |arg: &String| arg.replace("{port}", &port.to_string()).replace("{host}", "127.0.0.1");
    let argv: Vec<String> = launch.scenario.start.iter().map(fill).collect();
    let (program, args) = program(launch.root, &argv)?;
    let mut env: Vec<(&str, OsString)> =
        vec![("HOST", "127.0.0.1".into()), ("PORT", port.to_string().into()), ("FAST_SERVICE_TMP", temp.into())];
    env.extend(launch.env.iter().cloned());
    #[cfg(unix)]
    if launch.supervised {
        use std::process::Stdio;
        let child = std::process::Command::new(program)
            .args(args)
            .current_dir(launch.root)
            .env_remove("FAST_LEAK_DIR")
            .envs(env)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .context("Could not run the service. Check the start command.")?;
        return Ok(Process::Child(child));
    }
    let command = Command::new(program, launch.root).args(args).env_remove("FAST_LEAK_DIR").envs(env).keep_tail(0);
    let running = command.spawn().context("Could not run the service. Check the start command.")?;
    Ok(Process::Tree(Box::new(running)))
}

struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fa_sys::fs::remove_dir_all(&self.0);
    }
}

/// Starts the server of the scenario, lets `exercise` talk to it, and stops it.
pub(crate) fn with_server<T: Send>(launch: Launch, exercise: impl FnOnce(&Live) -> Result<T> + Send) -> Result<T> {
    ensure!(!proc::cancelled(), "Operation cancelled.");
    let port = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .and_then(|socket| socket.local_addr())
        .context("No local service port available.")?
        .port();
    let temp = Scratch(std::env::temp_dir().join(format!("fast-service-{:016x}", fastrand::u64(..))));
    crate::store::vault::private_dir(&temp.0)?;
    let limit = launch.scenario.timeout_ms;
    let mut until = Instant::now() + Duration::from_millis(limit);
    until = launch.until.map_or(until, |outer| outer.min(until));
    let mut process = start(launch, port, &temp.0)?;
    let live = Live { port, pid: process.pid(), stopped: AtomicBool::new(false) };
    let (result, reason) = std::thread::scope(|scope| {
        let job = scope.spawn(|| exercise(&live));
        let mut reason = None;
        while !job.is_finished() {
            if reason.is_some() {
                std::thread::sleep(Duration::from_millis(5));
                continue;
            }
            reason = if proc::cancelled() {
                Some("Operation cancelled.".to_string())
            } else if Instant::now() >= until {
                Some(format!("Service scenario timed out after {limit} ms."))
            } else {
                process.gone(Duration::from_millis(5))
            };
            if reason.is_some() {
                // Stopping the server also ends every request that is waiting for it.
                live.stopped.store(true, Ordering::Relaxed);
                process.stop();
            }
        }
        let result = job.join().unwrap_or_else(|panic| std::panic::resume_unwind(panic));
        // A crash breaks the connection a moment before the exit can be seen.
        if result.is_err() && reason.is_none() {
            reason = process.gone(Duration::from_millis(100));
        }
        (result, reason)
    });
    process.finish();
    match reason {
        Some(reason) => bail!("{reason}"),
        None => result,
    }
}
