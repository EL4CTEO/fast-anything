//! One run in a fresh process: eleven memory readings and what the work answered.

use std::ffi::OsString;
use std::io::{BufRead as _, BufReader, Write as _};
use std::path::{Path, PathBuf};
use std::process::ChildStdin;
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, anyhow, bail, ensure};
use fa_sys::proc::{Command, End, Running};
use serde::Deserialize;

use super::Site;
use super::job::{Job, Runtime, Target, Work, is_python};
use crate::{Progress, paths, service};

const NODE_PROBE: &str = include_str!("../../rt/leaks.mjs");
const PYTHON_PROBE: &str = include_str!("../../rt/leaks.py");
/// How long the program under test has to answer for one checkpoint.
const REPLY_WAIT: Duration = Duration::from_secs(8);

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Checkpoint {
    pub seq: usize,
    pub bytes: u64,
    pub rss: Option<u64>,
    pub sites: Vec<Site>,
}

#[derive(Debug)]
pub(super) struct Run {
    pub samples: Vec<Checkpoint>,
    /// Two runs of the same work must give the same one.
    pub signature: String,
    pub counter: Option<String>,
}

/// The probe's folder, outside the copy it measures.
struct Folder {
    dir: PathBuf,
    script: PathBuf,
}

impl Folder {
    fn new(state: &Path, runtime: Runtime) -> Result<Folder> {
        let dir = state.join(format!("probe-{:08x}", fastrand::u32(..)));
        crate::store::vault::private_dir(&dir)?;
        let (name, text) = match runtime {
            Runtime::Python => ("probe.py", PYTHON_PROBE),
            _ => ("probe.mjs", NODE_PROBE),
        };
        let script = dir.join(name);
        std::fs::write(&script, text)?;
        Ok(Folder { dir, script })
    }

    /// Fails when the probe has said why it stopped.
    fn check_failure(&self) -> Result<()> {
        #[derive(Deserialize)]
        struct Failed {
            error: String,
        }
        let Ok(bytes) = std::fs::read(self.dir.join("failed.json")) else { return Ok(()) };
        match serde_json::from_slice::<Failed>(&bytes).map(|f| f.error).unwrap_or_default().as_str() {
            "unstable" => bail!("Function result changed for repeated inputs. Choose a deterministic function."),
            "target" => bail!("Could not replay the function. Check its export, arguments and JSON return value."),
            _ => bail!(
                "The memory probe stopped. Check runtime support or reduce the batch size (256 MiB growth guard)."
            ),
        }
    }

    /// The reply to checkpoint `seq`. The program under test wrote it, so only what names a file of the
    /// copy is passed on.
    fn checkpoint(&self, tree: &Path, seq: usize) -> Result<Checkpoint> {
        let path = self.dir.join(format!("reply-{seq}.json"));
        let small = std::fs::metadata(&path).is_ok_and(|found| found.len() <= 32 * 1024);
        let mut sample = small
            .then(|| std::fs::read(&path).ok())
            .flatten()
            .and_then(|bytes| serde_json::from_slice::<Checkpoint>(&bytes).ok())
            .filter(|c| c.seq == seq && c.sites.len() <= if seq == 10 { 8 } else { 0 })
            .context("Incomplete memory probe checkpoint.")?;
        sample.sites.retain_mut(|site| {
            let installed = site.file.split('/').any(|part| {
                ["node_modules", ".venv", "site-packages"].iter().any(|name| part.eq_ignore_ascii_case(name))
            });
            let plain = |c: char| c.is_ascii_alphanumeric() || "_$.<>-".contains(c);
            site.name = site.name.take().filter(|n| (1..=120).contains(&n.len()) && n.chars().all(plain));
            !installed
                && !site.file.contains(char::is_control)
                && site.line > 0
                && site.bytes > 0
                && paths::safe(tree, &site.file).is_ok_and(|path| path.is_file())
        });
        Ok(sample)
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fa_sys::fs::remove_dir_all(&self.dir);
    }
}

fn function(
    target: &Target,
    program: &Path,
    runtime: Runtime,
    state: &Path,
    tree: &Path,
    until: Instant,
) -> Result<Run> {
    let folder = Folder::new(state, runtime)?;
    std::fs::write(folder.dir.join("job.json"), serde_json::to_vec(target)?)?;
    let mut command = Command::new(program, tree)
        .env("FAST_LEAK_DIR", &folder.dir)
        .timeout(until.saturating_duration_since(Instant::now()))
        .keep_tail(0);
    if runtime == Runtime::Node {
        command = command.arg("--expose-gc");
    }
    let done = command.arg(&folder.script).run()?;
    ensure!(done.end != End::TimedOut, "The memory probe ran out of time.");
    folder.check_failure()?;
    ensure!(done.success(), "Memory probe exited early. Check the runtime, dependencies and function.");
    let samples = (0..=10).map(|seq| folder.checkpoint(tree, seq)).collect::<Result<_>>()?;
    let results: Vec<String> = std::fs::read(folder.dir.join("results.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .filter(|results: &Vec<String>| results.len() == target.inputs.len())
        .context("The probe did not finish comparing results.")?;
    Ok(Run { samples, signature: results.join("."), counter: None })
}

/// The worker's `--resident` monitor of one process.
struct Monitor {
    // Dropping it ends the worker.
    _worker: Running,
    ask: ChildStdin,
    replies: Receiver<String>,
    counter: Option<String>,
}

fn unavailable() -> anyhow::Error {
    anyhow!(
        "Current service memory is unavailable. Check OS support, worker version and permission to inspect the \
         server process."
    )
}

impl Monitor {
    fn start(cwd: &Path, pid: u32) -> Result<Monitor> {
        // This program answers `--engine --resident PID` itself.
        let worker = std::env::current_exe().context("Cannot find the program fast itself")?;
        let mut worker = Command::new(worker, cwd)
            .args(["--engine", "--resident", &pid.to_string()])
            .pipe_stdin()
            .pipe_stdout()
            .spawn()?;
        let ask = worker.take_stdin().ok_or_else(unavailable)?;
        let output = worker.take_stdout().ok_or_else(unavailable)?;
        let (send, replies) = channel();
        std::thread::spawn(move || {
            for line in BufReader::new(output).lines().map_while(Result::ok) {
                if send.send(line).is_err() {
                    break;
                }
            }
        });
        Ok(Monitor { _worker: worker, ask, replies, counter: None })
    }

    fn read(&mut self, seq: usize) -> Result<Checkpoint> {
        #[derive(Deserialize)]
        struct Reading {
            bytes: u64,
            counter: String,
        }
        self.ask.write_all(b"sample\n").and_then(|()| self.ask.flush()).map_err(|_| unavailable())?;
        let line = self.replies.recv_timeout(REPLY_WAIT).map_err(|_| unavailable())?;
        let reading: Reading = serde_json::from_str(&line).map_err(|_| unavailable())?;
        let known = matches!(reading.counter.as_str(), "private" | "rss");
        let same = self.counter.get_or_insert_with(|| reading.counter.clone()) == &reading.counter;
        ensure!(known && same && reading.bytes > 0, unavailable());
        let rss = (reading.counter == "rss").then_some(reading.bytes);
        Ok(Checkpoint { seq, bytes: reading.bytes, rss, sites: Vec::new() })
    }
}

/// Where the readings of a service come from.
enum Source {
    Probe(Folder),
    Monitor(Box<Monitor>),
}

impl Source {
    fn read(&mut self, tree: &Path, seq: usize, live: &service::Live) -> Result<Checkpoint> {
        let folder = match self {
            Source::Monitor(monitor) => return monitor.read(seq),
            Source::Probe(folder) => folder,
        };
        let question = serde_json::json!({"seq": seq, "final": seq == 10});
        // A name for each checkpoint: Windows cannot replace a file the probe may still be reading.
        fa_sys::fs::write_atomic(&folder.dir.join(format!("request-{seq}.json")), question.to_string().as_bytes())?;
        let reply = folder.dir.join(format!("reply-{seq}.json"));
        let until = Instant::now() + REPLY_WAIT;
        while !reply.exists() {
            folder.check_failure()?;
            live.check()?;
            ensure!(
                Instant::now() < until,
                "No checkpoint from the service. Start a single Node or Python server without workers or \
                 auto-reload."
            );
            std::thread::sleep(Duration::from_millis(25));
        }
        folder.check_failure()?;
        folder.checkpoint(tree, seq)
    }
}

/// `file:///...`, as `--import` wants a path.
fn file_url(path: &Path) -> String {
    let text = paths::slashes(path);
    let mut url = String::from(if text.starts_with("//") { "file:" } else { "file://" });
    if !text.starts_with('/') {
        url.push('/');
    }
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"/:._-~".contains(&byte) {
            url.push(char::from(byte));
        } else {
            url.push_str(&format!("%{byte:02X}"));
        }
    }
    url
}

struct Served<'a> {
    scenario: &'a service::Scenario,
    tree: &'a Path,
    runtime: Runtime,
    progress: Progress<'a>,
}

impl Served<'_> {
    fn exercise(&self, live: &service::Live, mut source: Source) -> Result<Run> {
        let scenario = self.scenario;
        let resident = self.runtime == Runtime::Resident;
        let label = if resident { "Checking process memory" } else { "Checking retained memory" };
        let mut client = service::Client::new(scenario, live.port);
        let batch = |client: &mut service::Client, rounds| {
            client.phase(rounds, live).map(drop).map_err(|failure: service::Failure| {
                if failure.changed {
                    anyhow!("Service response changed between batches. Use a deterministic scenario.")
                } else {
                    anyhow!(failure.message)
                }
            })
        };
        client.ready(live)?;
        batch(&mut client, scenario.warmup)?;
        let mut samples: Vec<Checkpoint> = Vec::new();
        for seq in 0..=10 {
            (self.progress)(&match seq {
                0 => "Warming up the local service".to_string(),
                _ => format!("{label} · batch {seq} / 10"),
            });
            batch(&mut client, scenario.iterations)?;
            // Let the server finish what follows its responses.
            std::thread::sleep(Duration::from_millis(60));
            live.check()?;
            let sample = source.read(self.tree, seq, live)?;
            let first = samples.first().map_or(sample.bytes, |first| first.bytes);
            ensure!(
                !resident || sample.bytes.saturating_sub(first) <= 256 * 1024 * 1024,
                "Service process memory grew by more than 256 MiB. Reduce the batch size."
            );
            samples.push(sample);
        }
        let counter = match source {
            Source::Monitor(monitor) => monitor.counter,
            Source::Probe(_) => None,
        };
        Ok(Run { samples, signature: client.signature(), counter })
    }
}

pub(super) fn run(job: &Job, state: &Path, tree: &Path, until: Instant, progress: Progress) -> Result<Run> {
    let scenario = match &job.work {
        Work::Function { target, program } => {
            return function(target, program, job.runtime, state, tree, until);
        }
        Work::Service(scenario) => scenario,
    };
    let served = Served { scenario, tree, runtime: job.runtime, progress };
    let launch = |scenario, env| service::Launch { root: tree, scenario, env, supervised: false, until: Some(until) };
    if job.runtime == Runtime::Resident {
        let mut env: Vec<(&str, OsString)> = Vec::new();
        if is_python(&scenario.start[0]) {
            // The project's own packages must come from the copy, not from an installed original.
            let src = tree.join("src");
            let mut folders = if src.is_dir() && !paths::is_link(&src) { vec![src] } else { Vec::new() };
            folders.push(tree.to_path_buf());
            folders.extend(std::env::split_paths(&std::env::var_os("PYTHONPATH").unwrap_or_default()));
            folders.retain(|folder| !folder.as_os_str().is_empty());
            let joined = std::env::join_paths(folders)
                .context("Use a project copy path without a Python search path separator.")?;
            env.push(("PYTHONPATH", joined));
        }
        return service::with_server(launch(scenario, &env), |live| {
            served.exercise(live, Source::Monitor(Box::new(Monitor::start(tree, live.pid)?)))
        });
    }
    // The same server, with the probe loaded before its own code.
    let folder = Folder::new(state, job.runtime)?;
    let script = match job.runtime {
        Runtime::Node => vec!["--expose-gc".to_string(), "--import".to_string(), file_url(&folder.script)],
        _ => vec![folder.script.to_string_lossy().into_owned()],
    };
    let mut probed = scenario.as_ref().clone();
    probed.start.splice(1..1, script);
    let env = [("FAST_LEAK_DIR", folder.dir.clone().into_os_string())];
    service::with_server(launch(&probed, &env), |live| served.exercise(live, Source::Probe(folder)))
}
