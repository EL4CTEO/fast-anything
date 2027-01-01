#![allow(clippy::unwrap_used)]
//! Memory checks in real Node and Python processes. Skipped where they are not installed.

use fa_app::leaks::{self, Request, Status};
use fa_app::paths;
use fa_app::store::vault::Vault;

const NODE: &str = r#"
const kept = [];
let calls = 0;
export function grows(n) { kept.push(new Array(2000).fill(n)); return n; }
export function steady(n) { return new Array(2000).fill(n).length; }
export async function cached(n) { if (kept.length < 20) kept.push(new Array(2000).fill(n)); return n; }
export function unstable() { return ++calls; }
export function broken() { throw new Error('PRIVATE'); }
"#;

const PYTHON: &str = r#"
kept = []
calls = []
def grows(n):
    kept.append(bytearray(20000))
    return n
def steady(n):
    return len(bytearray(20000))
async def cached(n):
    if len(kept) < 20:
        kept.append(bytearray(20000))
    return n
def unstable(n):
    calls.append(1)
    return len(calls)
def broken(n):
    raise ValueError("PRIVATE")
"#;

const SERVER: &str = r#"
import { createServer } from 'node:http';
const kept = [];
createServer((req, res) => {
  if (req.url === '/keep') kept.push(new Array(3000).fill(req.url));
  if (req.url === '/big') kept.push(Buffer.alloc(300000, 1));
  res.writeHead(req.url === '/bad' ? 500 : 200).end('ok');
}).listen(Number(process.env.PORT), process.env.HOST);
"#;

struct Project {
    root: tempfile::TempDir,
    store: tempfile::TempDir,
}

impl Project {
    fn new() -> Project {
        let project = Project { root: tempfile::tempdir().unwrap(), store: tempfile::tempdir().unwrap() };
        for (name, text) in [("app.mjs", NODE), ("app.py", PYTHON), ("server.mjs", SERVER), ("cases.json", "[[1],[2]]")]
        {
            std::fs::write(project.root.path().join(name), text).unwrap();
        }
        project
    }

    fn check(&self, request: Request) -> anyhow::Result<leaks::Report> {
        let vault = Vault::open(self.root.path(), Some(self.store.path()))?;
        leaks::run(&vault, &request, &|_| {})
    }

    fn service(&self, path: &str) {
        let scenario = format!(
            r#"{{"start":["node","server.mjs"],"warmup":1,"iterations":10,"requests":[{{"name":"r","path":"{path}"}}]}}"#
        );
        std::fs::write(self.root.path().join("fast-service.json"), scenario).unwrap();
    }
}

fn request<'a>() -> Request<'a> {
    Request { focus: None, inputs: None, scenario: None, timeout: None, resident: false }
}

fn screen(report: &leaks::Report) -> String {
    fa_app::show::terminal::draw(&leaks::page(report, std::path::Path::new(".")), fa_app::show::terminal::look(), 100)
}

fn functions(file: &str, site: &str) {
    let project = Project::new();
    let check = |name: &str| {
        let focus = format!("{file}::{name}");
        project.check(Request { focus: Some(&focus), inputs: Some("cases.json"), ..request() })
    };
    let grows = check("grows").unwrap();
    assert_eq!((grows.status, grows.calls_per_batch), (Status::Growth, 10));
    assert_eq!(grows.sites.first().map(|s| s.file.as_str()), Some(site));
    assert!(grows.passes.iter().all(|p| p.checkpoints.len() == 11));
    assert!(screen(&grows).contains("Possible memory leak"));
    for name in ["steady", "cached"] {
        let report = check(name).unwrap();
        assert_eq!(report.status, Status::Stable, "{name}: {}", screen(&report));
        assert!(report.reason.contains("128 KiB over 10 batches (about 1.3 KiB per call)"));
    }
    let unstable = check("unstable").unwrap_err().to_string();
    assert!(unstable.contains("changed for repeated inputs"), "{unstable}");
    let broken = check("broken").unwrap_err().to_string();
    assert!(broken.contains("Could not replay the function") && !broken.contains("PRIVATE"), "{broken}");
}

#[test]
fn node_functions() {
    if paths::tool("node", paths::PROGRAMS).is_some() {
        functions("app.mjs", "app.mjs");
    }
}

#[test]
fn python_functions() {
    let names = ["python3", "python"];
    if names.iter().any(|name| paths::tool(name, paths::PROGRAMS).is_some()) {
        functions("app.py", "app.py");
    }
}

#[test]
fn a_node_server() {
    if paths::tool("node", paths::PROGRAMS).is_none() {
        return;
    }
    let project = Project::new();
    project.service("/keep");
    let report = project.check(request()).unwrap();
    assert_eq!((report.status, report.runtime), (Status::Growth, leaks::Runtime::Node));
    assert_eq!(report.sites.first().map(|s| s.file.as_str()), Some("server.mjs"));
    let json = serde_json::to_string(&report).unwrap();
    assert!(json.contains("\"callsPerBatch\":10") && json.contains("\"trendBytes\"") && json.contains("\"service\""));

    project.service("/bad");
    let error = project.check(request()).unwrap_err().to_string();
    assert_eq!(error, "expected HTTP 200, received 500");
}

// The counters are read by `fast` itself, so this one runs the program.
#[test]
fn process_counters_of_a_server() {
    if paths::tool("node", paths::PROGRAMS).is_none() {
        return;
    }
    let project = Project::new();
    project.service("/big");
    let done = std::process::Command::new(env!("CARGO_BIN_EXE_fast"))
        .args(["find", "--leaks", "--resident", "--scenario", "fast-service.json", "--json", "--cwd"])
        .arg(project.root.path())
        .env("FAST_ANYTHING_HOME", project.store.path())
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&done.stdout);
    let answer: serde_json::Value = serde_json::from_str(&said).unwrap();
    assert_eq!(answer["outcome"], "found", "{said}");
    assert_eq!(answer["leaks"]["runtime"], "resident", "{said}");
    assert!(answer["leaks"]["counter"].is_string(), "{said}");
}
