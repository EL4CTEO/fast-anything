//! Local HTTP scenarios: start a server, send it the requests of `fast-service.json`, check the answers
//! and time them.

use std::path::Path;
use std::time::Instant;

use anyhow::{Result, anyhow};
use serde::{Deserialize, Serialize};

mod http;
mod scenario;
mod server;

pub(crate) use http::{Client, Failure};
pub use scenario::{Expect, FILE, Route, Scenario, read};
pub(crate) use server::{Launch, Live, with_server};

use crate::show::page::{Page, Row, Tone};
use crate::{Progress, sha256};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Latencies {
    pub requests: usize,
    pub median_ms: f64,
    pub p95_ms: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RouteReport {
    pub name: String,
    pub method: String,
    pub status: u16,
    #[serde(flatten)]
    pub latencies: Latencies,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Report {
    #[serde(flatten)]
    pub latencies: Latencies,
    pub startup_ms: f64,
    pub elapsed_ms: f64,
    pub warmup: usize,
    pub iterations: usize,
    pub concurrency: usize,
    pub requests_per_second: f64,
    pub checksum: String,
    pub routes: Vec<RouteReport>,
}

fn summarize(mut samples: Vec<f64>) -> Latencies {
    samples.sort_by(f64::total_cmp);
    let n = samples.len();
    // The nearest rank, so that p95 is a time that was measured.
    let p95_ms = samples.get((n * 95).div_ceil(100).saturating_sub(1)).copied().unwrap_or_default();
    Latencies { requests: n, median_ms: fa_stats::median(&samples), p95_ms }
}

fn measure(root: &Path, file: &str, progress: Progress, supervised: bool) -> Result<Report> {
    let scenario = read(root, file)?;
    progress("Starting the local service");
    let started = Instant::now();
    let launch = Launch { root, scenario: &scenario, env: &[], supervised, until: None };
    with_server(launch, |live| {
        let mut client = Client::new(&scenario, live.port);
        client.ready(live)?;
        let startup_ms = started.elapsed().as_secs_f64() * 1000.0;
        let failed = |phase: &str, f: Failure| anyhow!("{phase} {} · {} · {}", f.round, f.route, f.message);
        if scenario.warmup > 0 {
            progress("Warming up the local service");
            client.phase(scenario.warmup, live).map_err(|f| failed("Warmup", f))?;
        }
        live.check()?;
        progress(&format!("Measuring {} local requests", scenario.iterations * scenario.requests.len()));
        let start = Instant::now();
        let samples = client.phase(scenario.iterations, live).map_err(|f| failed("Iteration", f))?;
        let elapsed_ms = start.elapsed().as_secs_f64() * 1000.0;
        live.check()?;
        let totals = summarize(samples.concat());
        // The whole scenario is part of the checksum: fewer requests or a weaker check must change it.
        let evidence = format!("fast-anything/service-v1\n{}{}", serde_json::to_string(&scenario)?, client.signature());
        Ok(Report {
            startup_ms,
            elapsed_ms,
            warmup: scenario.warmup,
            iterations: scenario.iterations,
            concurrency: scenario.concurrency,
            requests_per_second: totals.requests as f64 * 1000.0 / elapsed_ms,
            checksum: sha256::hex(evidence.as_bytes()),
            routes: scenario
                .requests
                .iter()
                .zip(samples)
                .map(|(route, samples)| RouteReport {
                    name: route.name.clone(),
                    method: route.method.clone(),
                    status: route.expect.status,
                    latencies: summarize(samples),
                })
                .collect(),
            latencies: totals,
        })
    })
}

/// Measures the scenario in `file` of the project.
pub fn run(root: &Path, file: &str, progress: Progress) -> Result<Report> {
    measure(root, file, progress, false)
}

/// The command that runs the scenario as a workload of its own. `program` is `fast` itself.
pub fn argv(program: &Path, file: &str) -> Vec<String> {
    vec![program.to_string_lossy().into_owned(), "--service-driver".into(), file.into()]
}

/// `fast --service-driver <scenario>`, in the project folder. It prints one line that only the scenario
/// and the answers decide: no times, ports, paths or server output.
pub fn driver(args: &[String]) -> i32 {
    let file = args.first().map_or(FILE, String::as_str);
    let report = std::env::current_dir().map_err(Into::into).and_then(|root| measure(&root, file, &|_| {}, true));
    match report {
        Ok(report) => {
            println!("service-sha256 {}", report.checksum);
            0
        }
        Err(error) => {
            eprintln!("{error}");
            if fa_sys::proc::cancelled() { 130 } else { 1 }
        }
    }
}

/// The report as a screen, under its closing sentence.
pub fn page(report: &Report, summary: &str) -> Page {
    let mut p = Page::new("");
    p.verdict(Tone::Plain, summary);
    let ms = |time: f64| format!("{time:.2} ms");
    let requests = report.latencies.requests;
    p.fact("Requests", format!("{requests} checked, {} at a time", report.concurrency));
    p.fact("Throughput", format!("{:.1} requests a second", report.requests_per_second));
    p.fact("Ready after", format!("{:.0} ms", report.startup_ms));
    let row = |name: String, status: String, l: &Latencies| Row::new([name, status, ms(l.median_ms), ms(l.p95_ms)]);
    let mut rows: Vec<Row> = report
        .routes
        .iter()
        .map(|r| row(format!("{} {}", r.method, r.name), r.status.to_string(), &r.latencies))
        .collect();
    if report.routes.len() > 1 {
        rows.push(row("All requests".into(), String::new(), &report.latencies));
    }
    p.table(&["Request", "Status", "Median", "95th percentile"], rows);
    p
}
