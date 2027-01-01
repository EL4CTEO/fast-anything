//! A workload that is a server: start it, wait until it is ready, drive it, stop it.

use super::*;

/// What a server run needs.
pub(super) struct ServerSetup<'a> {
    pub(super) workload: &'a Workload,
    pub(super) cwd: &'a Path,
    /// The environment without the probe: for the drive command.
    pub(super) plain_env: &'a [(String, String)],
    /// The environment of the server itself: the probe included.
    pub(super) main_env: &'a [(String, String)],
    pub(super) out_dir: &'a Path,
    pub(super) timeout: Duration,
    pub(super) probed: bool,
    pub(super) limits: &'a Limits,
}

/// Starts the server, waits until it is ready, drives it (or waits), stops it. Returns the sample
/// (the drive's wall time, the server tree's CPU and memory) and whether everything went as
/// planned.
pub(super) fn run_server(
    setup: &ServerSetup<'_>,
    problems: &mut Vec<String>,
    progress: &dyn Progress,
) -> anyhow::Result<Outcome> {
    let workload = setup.workload;
    let out_dir = setup.out_dir;
    // The ready setting is checked before anything is started.
    let url = workload.ready.as_deref().map(parse_ready_url).transpose()?;
    let line = workload
        .ready_line
        .as_deref()
        .map(|text| {
            Regex::new(text).map_err(|e| {
                Fault::usage("bad-ready-line", format!("`ready_line` is not a valid pattern: {e}"))
                    .hint("write a regular expression for a line the server prints when it is ready")
            })
        })
        .transpose()?;

    let stdout = out_dir.join("stdout.txt");
    let stderr = out_dir.join("stderr.txt");
    let (drive_out, drive_err) = (out_dir.join("drive-stdout.txt"), out_dir.join("drive-stderr.txt"));
    let output = OutputGuard::new(setup.limits.output_cap);
    let started = Instant::now();
    let mut running = exec::command(&workload.run, setup.cwd, setup.main_env)
        .timeout(setup.timeout)
        .keep_tail(64 * 1024)
        .stdout_file(&stdout)
        .stderr_file(&stderr)
        .watch_output(&output)
        .spawn()?;

    progress.detail("waiting for the server to be ready");
    if let Err(fault) = wait_ready(&mut running, url.as_ref(), line.as_ref(), [&stdout, &stderr], setup.limits, &output)
    {
        running.kill_tree();
        drop(running.wait());
        return Err(fault.into());
    }

    // The work: a drive command, or just time.
    let (wall_s, exit_code, drive_timed_out, drive_ok) = if let Some(drive) = &workload.drive {
        progress.detail(&format!("driving it: {}", drive.display()));
        let left = setup.timeout.saturating_sub(started.elapsed());
        let driving = exec::command(drive, setup.cwd, setup.plain_env)
            .timeout(left)
            .keep_tail(64 * 1024)
            .stdout_file(&drive_out)
            .stderr_file(&drive_err)
            .watch_output(&output)
            .spawn()?;
        let done = supervise(
            driving,
            &output,
            None,
            Some(&mut running),
            #[cfg(windows)]
            None,
        );
        let ok = exit_ok(&done.sample, workload.allow_failure);
        if done.sample.timed_out {
            problems.push("the drive command ran out of time and was stopped".to_string());
        } else if !ok {
            let why = exec::output_end(&drive_out, &drive_err, 6);
            problems.push(format!("the drive command failed: {why}"));
        }
        (done.sample.wall_s, done.sample.exit_code, done.sample.timed_out, ok)
    } else {
        let wait = workload.duration.map_or(Duration::from_secs(1), |d| d.duration());
        let from = Instant::now();
        while from.elapsed() < wait && running.try_wait()?.is_none() && output.issue().is_none() {
            std::thread::sleep(Duration::from_millis(25));
        }
        (from.elapsed().as_secs_f64(), Some(0), false, true)
    };

    // It must still be there: a server that died during the run did not do the work.
    let died_early = running.try_wait()?.is_some();
    if died_early {
        problems.push("the server stopped by itself during the run".to_string());
    } else if setup.probed && output.issue().is_none() {
        // The stop file makes every process of the server write its report and end.
        let stop = out_dir.join("stop");
        std::fs::write(&stop, b"stop").with_context(|| format!("could not create {}", stop.display()))?;
        if running.wait_timeout(setup.limits.stop_wait)?.is_none() {
            problems.push("the server did not end when it was asked to, so it was stopped".to_string());
            running.kill_tree();
        }
    } else {
        running.kill_tree();
    }
    let done = running.wait();
    if done.sample.timed_out {
        problems.push("the server ran out of time and was stopped".to_string());
    }
    if let Some(issue) = output.issue() {
        problems.push(output_problem("the server run", issue));
    }
    let ok = !died_early && drive_ok && !drive_timed_out && !done.sample.timed_out && output.issue().is_none();
    let sample = RunSample {
        wall_s,
        cpu_s: done.sample.cpu_s,
        peak_rss_bytes: done.sample.peak_rss_bytes,
        exit_code,
        timed_out: drive_timed_out || done.sample.timed_out,
    };
    Ok(Outcome {
        sample,
        ok,
        io: done.io,
        processes: done.processes,
        peak_resident_bytes: done.peak_resident_bytes,
        outlived: Some(Duration::ZERO),
    })
}

/// Waits until every ready signal that is set has come; with none set, until the server has
/// stayed up for a moment.
pub(super) fn wait_ready(
    running: &mut Running,
    url: Option<&ReadyUrl>,
    line: Option<&Regex>,
    logs: [&Path; 2],
    limits: &Limits,
    output: &OutputGuard,
) -> Result<(), Fault> {
    let began = Instant::now();
    let mut watch = LogWatch::new(logs);
    let mut line_seen = line.is_none();
    let mut url_seen = url.is_none();
    let settle_only = url.is_none() && line.is_none();
    let mut last_try: Option<Instant> = None;
    loop {
        if let Some(issue) = output.issue() {
            return Err(not_ready(&output_problem("the server", issue), logs));
        }
        match running.try_wait() {
            Ok(Some(end)) => {
                return Err(not_ready(&format!("the server stopped before it was ready ({})", end_text(end)), logs));
            }
            Ok(None) => {}
            Err(error) => {
                return Err(Fault::new("server-not-ready", format!("could not watch the server: {error:#}")));
            }
        }
        if let Some(re) = line
            && !line_seen
        {
            line_seen = watch.matches(re);
        }
        if let Some(url) = url
            && !url_seen
            && last_try.is_none_or(|t| t.elapsed() >= Duration::from_millis(100))
        {
            last_try = Some(Instant::now());
            url_seen = answers(url);
        }
        if (settle_only && began.elapsed() >= limits.settle) || (!settle_only && line_seen && url_seen) {
            return Ok(());
        }
        if !settle_only && began.elapsed() >= limits.ready_wait {
            let what = match (url, line) {
                (Some(_), Some(_)) => "answer on its ready URL and print its ready line",
                (Some(_), None) => "answer on its ready URL",
                _ => "print its ready line",
            };
            let waited = fa_core::Seconds(limits.ready_wait.as_secs_f64()).human();
            return Err(not_ready(&format!("the server did not {what} within {waited}"), logs));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

pub(super) fn not_ready(why: &str, logs: [&Path; 2]) -> Fault {
    let end = exec::output_end(logs[0], logs[1], 12);
    let end = if end.is_empty() { "it printed nothing".to_string() } else { end };
    Fault::new("server-not-ready", format!("{why}: {end}")).hint(
        "start the server by hand and see what it says; check `ready` or `ready_line` for this workload in fast.toml",
    )
}

pub(super) fn end_text(end: End) -> String {
    match end {
        End::Exited(code) => format!("it exited with code {code}"),
        End::Signaled(signal) => format!("it was stopped by signal {signal}"),
        End::TimedOut => "it ran out of time".to_string(),
        End::Killed => "it was killed".to_string(),
    }
}

/// Reads what the server prints, a little at a time, from the files its output goes to.
#[derive(Debug)]
pub(super) struct LogWatch {
    /// Per stream: the file, how far it has been read, and the last line that has no end yet.
    pub(super) streams: Vec<(PathBuf, u64, Vec<u8>)>,
}

impl LogWatch {
    pub(super) fn new(paths: [&Path; 2]) -> LogWatch {
        LogWatch { streams: paths.iter().map(|p| (p.to_path_buf(), 0, Vec::new())).collect() }
    }

    /// Reads what is new and tells whether any line (also a half-written one) matches `re`.
    pub(super) fn matches(&mut self, re: &Regex) -> bool {
        let mut hit = false;
        for (path, offset, pending) in &mut self.streams {
            let Ok(mut file) = std::fs::File::open(&*path) else { continue };
            if file.seek(SeekFrom::Start(*offset)).is_err() {
                continue;
            }
            let mut fresh = Vec::new();
            if file.read_to_end(&mut fresh).is_err() {
                continue;
            }
            *offset += fresh.len() as u64;
            pending.extend_from_slice(&fresh);
            let complete = pending.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1);
            let text = String::from_utf8_lossy(&pending[..complete]).into_owned();
            hit |= text.lines().any(|l| re.is_match(l.trim_end_matches('\r')));
            pending.drain(..complete);
            hit |= !pending.is_empty() && re.is_match(&String::from_utf8_lossy(pending));
        }
        hit
    }
}

/// Where a ready URL points.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ReadyUrl {
    pub(super) host: String,
    pub(super) port: u16,
    /// Path and query, starting with `/`.
    pub(super) path: String,
    /// What goes in the `Host:` header.
    pub(super) host_header: String,
}

pub(super) fn parse_ready_url(url: &str) -> Result<ReadyUrl, Fault> {
    let text = url.trim();
    let lower = text.to_ascii_lowercase();
    if !lower.starts_with("http://") {
        let fault = if lower.starts_with("https://") {
            Fault::usage(
                "ready-url-unsupported",
                format!("the ready URL `{url}` uses https, which is not supported here"),
            )
        } else {
            Fault::usage("ready-url-unsupported", format!("the ready URL `{url}` must start with http://"))
        };
        return Err(fault.hint("use `ready_line` instead: a line the server prints when it is ready"));
    }
    let rest = &text["http://".len()..];
    let bad = || {
        Fault::usage("bad-ready-url", format!("the ready URL `{url}` is not a valid address"))
            .hint("write it like  http://127.0.0.1:8000/health")
    };
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = rest[..end].rsplit('@').next().unwrap_or_default();
    let remainder = rest[end..].split('#').next().unwrap_or_default();
    let path = if remainder.is_empty() {
        "/".to_string()
    } else if remainder.starts_with('?') {
        format!("/{remainder}")
    } else {
        remainder.to_string()
    };
    let (host, port) = if let Some(inner) = authority.strip_prefix('[') {
        let (host, after) = inner.split_once(']').ok_or_else(bad)?;
        let port = match after.strip_prefix(':') {
            Some(p) => p.parse::<u16>().map_err(|_| bad())?,
            None if after.is_empty() => 80,
            None => return Err(bad()),
        };
        (host.to_string(), port)
    } else {
        match authority.rsplit_once(':') {
            Some((host, port)) => (host.to_string(), port.parse::<u16>().map_err(|_| bad())?),
            None => (authority.to_string(), 80),
        }
    };
    if host.is_empty() {
        return Err(bad());
    }
    let shown = if host.contains(':') { format!("[{host}]") } else { host.clone() };
    let host_header = if port == 80 { shown } else { format!("{shown}:{port}") };
    Ok(ReadyUrl { host, port, path, host_header })
}

/// One plain HTTP/1.1 GET over TCP, written by hand. Any status counts as an answer.
pub(super) fn answers(url: &ReadyUrl) -> bool {
    let Ok(addrs) = (url.host.as_str(), url.port).to_socket_addrs() else { return false };
    for addr in addrs {
        let Ok(mut stream) = TcpStream::connect_timeout(&addr, Duration::from_secs(1)) else { continue };
        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
        let request = format!(
            "GET {} HTTP/1.1\r\nHost: {}\r\nUser-Agent: fast-anything\r\nAccept: */*\r\nConnection: close\r\n\r\n",
            url.path, url.host_header
        );
        if stream.write_all(request.as_bytes()).is_err() {
            continue;
        }
        let mut head = [0_u8; 5];
        if stream.read_exact(&mut head).is_ok() && &head == b"HTTP/" {
            return true;
        }
    }
    false
}
