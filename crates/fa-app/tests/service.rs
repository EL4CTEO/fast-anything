#![allow(clippy::unwrap_used)]
//! Local HTTP scenarios against a real Node server. Skipped where Node is not installed.

use std::path::Path;

use fa_app::{paths, service};
use serde_json::{Value, json};

const SERVER: &str = r#"
import { createServer } from 'node:http';
import { writeFileSync } from 'node:fs';
let probes = 0, count = 0;
writeFileSync('scratch-path', process.env.FAST_SERVICE_TMP);
createServer(async (req, res) => {
  if (req.url === '/health') return res.writeHead(++probes === 1 ? 503 : 204).end();
  if (req.url === '/unready') return res.writeHead(503).end();
  if (req.url === '/hang') return setInterval(() => res.write('x'), 5);
  if (req.url === '/changed') return res.end(String(++count));
  if (req.url === '/crash') process.exit(3);
  if (req.url === '/chunks') { res.write('PRIVATE '); return res.end('body'); }
  if (req.url === '/moved') return res.writeHead(302, { location: 'http://127.0.0.1:1/' }).end();
  if (req.url === '/echo') {
    let body = '';
    for await (const data of req) body += data;
    res.writeHead(201, { 'content-type': 'application/json' });
    return res.end(body);
  }
  res.writeHead(404).end('PRIVATE data');
}).listen(Number(process.argv[2]), process.env.HOST);
"#;

fn project() -> Option<tempfile::TempDir> {
    paths::tool("node", paths::PROGRAMS)?;
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("server.mjs"), SERVER).unwrap();
    Some(dir)
}

/// A scenario with one `/chunks` request, with `change` laid over it.
fn write(root: &Path, change: Value) {
    let mut scenario = json!({
        "start": ["node", "server.mjs", "{port}"], "warmup": 0, "iterations": 1,
        "requests": [{"name": "one", "path": "/chunks"}],
    });
    for (key, value) in change.as_object().unwrap() {
        scenario[key] = value.clone();
    }
    std::fs::write(root.join(service::FILE), scenario.to_string()).unwrap();
}

fn run(root: &Path) -> anyhow::Result<service::Report> {
    service::run(root, service::FILE, &|_| {})
}

#[test]
fn a_scenario_is_checked_and_timed_and_leaves_nothing() {
    let Some(dir) = project() else { return };
    let root = dir.path();
    let requests = json!([
        {"name": "chunks", "path": "/chunks", "expect": {"text": "PRIVATE body"}},
        {"name": "echo", "method": "POST", "path": "/echo", "json": {"id": 4},
         "expect": {"status": 201, "json": {"id": 4.0}, "headers": {"Content-Type": "application/json"}}},
        {"name": "moved", "path": "/moved", "expect": {"status": 302, "text": ""}},
    ]);
    write(root, json!({"warmup": 1, "iterations": 6, "concurrency": 3, "requests": requests}));
    let report = run(root).unwrap();
    assert_eq!((report.latencies.requests, report.concurrency, report.warmup), (18, 3, 1));
    assert!(report.routes.iter().all(|r| r.latencies.requests == 6 && r.latencies.p95_ms >= r.latencies.median_ms));
    assert_eq!(report.routes.iter().map(|r| r.status).collect::<Vec<_>>(), [200, 201, 302]);
    let text = fa_app::show::terminal::draw(&service::page(&report, ""), fa_app::show::terminal::look(), 100)
        + &serde_json::to_string(&report).unwrap();
    assert!(!text.contains("PRIVATE") && text.contains("\"p95Ms\"") && text.contains("\"requestsPerSecond\""));
    let scratch = std::fs::read_to_string(root.join("scratch-path")).unwrap();
    assert!(!Path::new(&scratch).exists());

    assert_eq!(run(root).unwrap().checksum, report.checksum);
    write(root, json!({"warmup": 1, "iterations": 5, "concurrency": 3, "requests": requests}));
    assert_ne!(run(root).unwrap().checksum, report.checksum);
}

#[test]
fn a_failing_server_or_answer_says_why() {
    let Some(dir) = project() else { return };
    let root = dir.path();
    let request = |path: &str| json!([{"name": "one", "path": path}]);
    let cases = [
        (json!({"start": ["node", "missing.mjs"]}), "exited early (exit 1)"),
        (json!({"start": ["no-such-program"]}), "Could not run the service"),
        (json!({"requests": request("/crash")}), "exited early (exit 3)"),
        (json!({"requests": request("/nothing")}), "Iteration 1 · one · expected HTTP 200, received 404"),
        (json!({"requests": request("/changed"), "iterations": 2}), "response changed between iterations"),
        (json!({"requests": request("/hang"), "requestTimeoutMs": 200}), "request timed out after 200 ms"),
        (json!({"requests": request("/hang"), "timeoutMs": 1500}), "scenario timed out after 1500 ms"),
        (
            json!({"ready": "/unready", "readyTimeoutMs": 600}),
            "readiness timed out after 600 ms (last HTTP status 503)",
        ),
        (json!({"maxResponseBytes": 4}), "response exceeds 4 bytes"),
    ];
    for (change, expected) in cases {
        write(root, change);
        let error = run(root).unwrap_err().to_string();
        assert!(error.contains(expected), "{expected}: {error}");
    }
}

#[test]
fn a_bad_scenario_is_refused_without_repeating_its_values() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let route = |change: Value| {
        let mut route = json!({"name": "one", "path": "/"});
        for (key, value) in change.as_object().unwrap() {
            route[key] = value.clone();
        }
        json!({"requests": [route]})
    };
    let bad = [
        json!({"ready": "//PRIVATE"}),
        json!({"concurrency": 17}),
        json!({"iterations": 0}),
        json!({"concurrency": 2}),
        json!({"PRIVATE": 1}),
        json!({"start": [" "]}),
        json!({"requests": [{"name": "a", "path": "/"}, {"name": "a", "path": "/"}]}),
        route(json!({"path": "http://PRIVATE/"})),
        route(json!({"path": "/a\r\nPRIVATE"})),
        route(json!({"headers": {"Host": "PRIVATE"}})),
        route(json!({"headers": {"X-T": "PRIVATE\r\n"}})),
        route(json!({"json": null})),
        route(json!({"expect": {"status": 100}})),
    ];
    for change in bad {
        write(root, change.clone());
        let error = service::read(root, service::FILE).unwrap_err().to_string();
        assert!(!error.contains("PRIVATE"), "{change}: {error}");
    }
    std::fs::write(root.join(service::FILE), "{\"PRIVATE\"").unwrap();
    assert!(service::read(root, service::FILE).unwrap_err().to_string().contains("valid UTF-8 JSON"));
    assert!(service::read(root, "../x.json").unwrap_err().to_string().contains("project-relative"));
    write(root, json!({}));
    assert!(service::read(root, ".\\fast-service.json").is_ok());
}
