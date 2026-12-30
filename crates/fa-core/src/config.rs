//! `fast.toml`: what the project is, how to exercise it, how to check it, and how strict to be.
//!
//! ```toml
//! [[workload]]
//! name = "import"
//! run = "python -m shop.import data/orders.csv"
//!
//! [checks]
//! test = "pytest -q"
//! ```
//!
//! Everything else has a default. Unknown keys are an error, so a typo never goes unnoticed.

use crate::fault::Fault;
use crate::finding::PlayKind;
use crate::lang::Language;
use crate::units::{ByteSize, Fraction, Seconds};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;

pub const CONFIG_FILE: &str = "fast.toml";

/// A command. A string runs through the platform shell (`sh -c`, `cmd /C`), exactly as the user
/// would type it; an array runs directly, with no shell in between.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Cmd {
    Shell(String),
    Argv(Vec<String>),
}

impl Cmd {
    pub fn is_empty(&self) -> bool {
        match self {
            Cmd::Shell(s) => s.trim().is_empty(),
            Cmd::Argv(a) => a.is_empty() || a[0].trim().is_empty(),
        }
    }

    /// The command as one line, for messages.
    pub fn display(&self) -> String {
        match self {
            Cmd::Shell(s) => s.trim().to_string(),
            Cmd::Argv(a) => a
                .iter()
                .map(|p| if p.is_empty() || p.contains(char::is_whitespace) { format!("\"{p}\"") } else { p.clone() })
                .collect::<Vec<_>>()
                .join(" "),
        }
    }
}

impl Default for Cmd {
    fn default() -> Self {
        Cmd::Shell(String::new())
    }
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub project: ProjectConfig,
    #[serde(rename = "workload", skip_serializing_if = "Vec::is_empty")]
    pub workloads: Vec<Workload>,
    pub checks: Checks,
    pub workspace: WorkspaceConfig,
    pub agent: AgentConfig,
    pub proof: ProofConfig,
    pub compare: CompareConfig,
    pub capture: CaptureConfig,
    pub plays: PlaysConfig,
    #[serde(rename = "budget", skip_serializing_if = "Vec::is_empty")]
    pub budgets: Vec<Budget>,
    pub limits: Limits,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ProjectConfig {
    pub name: Option<String>,
    /// Empty: detected from the files.
    pub languages: Vec<Language>,
    /// Globs of what counts as the project's own code. Empty: every file git tracks.
    pub include: Vec<String>,
    /// Globs never indexed, measured as project code or edited (generated files, vendored code).
    pub exclude: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WorkloadKind {
    /// A command that does its work and exits.
    #[default]
    Run,
    /// The test suite: also yields per-test durations.
    Test,
    /// A benchmark that prints or records its own numbers; timed as a whole like `run`.
    Bench,
    /// A long-running process, exercised by `drive` or left up for `duration`.
    Server,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StdoutMode {
    /// Compare stdout byte for byte after any explicit line exclusions.
    #[default]
    Compare,
    Ignore,
}

/// One named way to exercise the project. Workloads are what gets measured, compared and guarded.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Workload {
    pub name: String,
    pub run: Cmd,
    /// Optional profiler argv. Measurement and verification always use run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<Vec<String>>,
    #[serde(default)]
    pub kind: WorkloadKind,
    /// Relative to the project root.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout: Option<Seconds>,
    /// Runs thrown away before timing starts (caches, JIT warm-up).
    #[serde(default)]
    pub warmup: u32,
    /// `server`: a URL that answers once the process is ready.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ready: Option<String>,
    /// `server`: a line (regular expression) the process prints once it is ready.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ready_line: Option<String>,
    /// `server`: the command that exercises it; the measurement ends when this exits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub drive: Option<Cmd>,
    /// `server` without `drive`: how long to keep it up.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration: Option<Seconds>,
    /// Globs of files the workload writes; the candidate must write the same bytes (a SQLite file
    /// is compared by content, not by bytes). They are removed before each run, so a file that is
    /// no longer written is a missing file.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub outputs: Vec<String>,
    #[serde(default)]
    pub stdout: StdoutMode,
    /// Regular expressions of stdout lines never compared (timestamps, durations, ids).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ignore_lines: Vec<String>,
    /// A non-zero exit code is part of the workload, not a failure.
    #[serde(default)]
    pub allow_failure: bool,
    /// Commands run in the tree before every run of this workload, to put back what a run changes
    /// (a database, a cache folder). Files git tracks are put back without being asked.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reset: Vec<Cmd>,
    /// Commands that print the state the workload leaves behind (`sqlite3 app.db .dump`,
    /// `pg_dump --data-only shop`); the candidate must leave the same.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub state: Vec<Cmd>,
}

impl Workload {
    pub fn new(name: impl Into<String>, run: Cmd) -> Self {
        Workload {
            name: name.into(),
            run,
            profile: None,
            kind: WorkloadKind::Run,
            cwd: None,
            env: BTreeMap::new(),
            timeout: None,
            warmup: 0,
            ready: None,
            ready_line: None,
            drive: None,
            duration: None,
            outputs: Vec::new(),
            stdout: StdoutMode::Compare,
            ignore_lines: Vec::new(),
            allow_failure: false,
            reset: Vec::new(),
            state: Vec::new(),
        }
    }
}

/// The project's own quality gates. A candidate that fails one is dropped before anything is timed.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Checks {
    pub build: Option<Cmd>,
    pub lint: Option<Cmd>,
    pub typecheck: Option<Cmd>,
    pub test: Option<Cmd>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub extra: Vec<NamedCheck>,
    /// Longest any single check may run.
    pub timeout: Option<Seconds>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NamedCheck {
    pub name: String,
    pub run: Cmd,
}

/// How an isolated copy of the project (a git worktree) is made runnable.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct WorkspaceConfig {
    /// Untracked folders shared with every copy by link: `node_modules`, `.venv`, datasets.
    pub link: Vec<String>,
    /// Untracked files copied into every copy: `.env`, local settings.
    pub copy: Vec<String>,
    /// Commands run once in a fresh copy.
    pub setup: Vec<Cmd>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AgentKind {
    #[default]
    Claude,
    Codex,
    /// `command` reads the brief on stdin and edits the files in its working directory.
    Custom,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AgentConfig {
    pub kind: AgentKind,
    pub command: Option<Cmd>,
    pub model: Option<String>,
    pub effort: Option<String>,
    /// Longest one agent session may run.
    pub timeout: Seconds,
    /// Independent candidates per finding.
    pub attempts: u32,
    /// Candidates worked on at the same time.
    pub parallel: u32,
    /// Times a candidate may come back with the referee's feedback before it is dropped.
    pub rounds: u32,
}

impl Default for AgentConfig {
    fn default() -> Self {
        AgentConfig {
            kind: AgentKind::Claude,
            command: None,
            model: None,
            effort: None,
            timeout: Seconds(30.0 * 60.0),
            attempts: 2,
            parallel: 2,
            rounds: 3,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ProofConfig {
    /// Timed runs per side before a verdict is attempted.
    pub runs: u32,
    /// Timed runs per side at most, when the first ones are too noisy to call.
    pub max_runs: u32,
    /// Stop timing before `runs` rounds when an exact test already settles the verdict.
    pub early_stop: bool,
    /// A measured gain below this is not worth a change.
    pub min_gain: Fraction,
    /// Peak memory may grow by this much at most.
    pub max_memory_growth: Fraction,
    /// Generated cases per target function, on top of the recorded ones.
    pub fuzz: u32,
    /// Wrong versions of each target function the referee plants to check that its own cases can
    /// tell wrong from right; 0 turns the check off.
    pub planted_bugs: u32,
    /// Share of recorded calls the agent never sees.
    pub holdout: Fraction,
    pub case_timeout: Seconds,
    /// Fixed seed for generated cases and for the pinned world. Unset: one is derived from the
    /// task, so every attempt of a task is judged on exactly the same evidence; it is kept in the
    /// proof.
    pub seed: Option<u64>,
}

impl Default for ProofConfig {
    fn default() -> Self {
        ProofConfig {
            runs: 7,
            max_runs: 21,
            early_stop: true,
            min_gain: Fraction(0.03),
            max_memory_growth: Fraction(0.15),
            fuzz: 200,
            planted_bugs: 8,
            holdout: Fraction(0.2),
            case_timeout: Seconds(10.0),
            seed: None,
        }
    }
}

/// What "the same result" means. The default is exact equality (NaN equals NaN).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CompareConfig {
    /// Relative tolerance for floats everywhere; 0 means exact.
    pub float_tolerance: f64,
    #[serde(rename = "rule", skip_serializing_if = "Vec::is_empty")]
    pub rules: Vec<CompareRule>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CompareRule {
    /// Glob over symbol ids (`shop/orders.py::*`, `**::Cart.total`).
    pub target: String,
    /// Lists compare as bags (same elements, any order) and the key order of dicts and objects
    /// stops mattering. Without it both are part of the result.
    pub unordered: bool,
    /// Fields left out of the comparison, as paths into the value: `$.created_at`, `$[*].id`.
    pub ignore: Vec<String>,
    pub float_tolerance: Option<f64>,
    /// Exceptions must carry the same message, not just the same type.
    pub exception_message: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CaptureConfig {
    /// Calls recorded per function.
    pub limit: u32,
    /// Key names (case-insensitive substrings) whose values are masked wherever a value is shown
    /// to an agent or written to a report. Recordings stay on this machine, under `.fast/`.
    pub redact: Vec<String>,
    /// Also record what the function asks the outside world (environment, SQL, HTTP), so it can
    /// be replayed in isolation. The clock and randomness are pinned at replay, never recorded.
    pub effects: bool,
    /// Also record the calls the project's own tests make (`checks.test`): tests are written for
    /// the corner inputs a normal run rarely sees.
    pub tests: bool,
}

impl Default for CaptureConfig {
    fn default() -> Self {
        CaptureConfig {
            limit: 300,
            redact: [
                "password",
                "passwd",
                "secret",
                "token",
                "authorization",
                "api_key",
                "apikey",
                "cookie",
                "session",
            ]
            .map(String::from)
            .to_vec(),
            effects: true,
            tests: true,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NativeMode {
    /// Rust where it clearly pays, the project's own language everywhere else.
    #[default]
    Auto,
    /// Only the project's own language.
    Never,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PlaysConfig {
    pub native: NativeMode,
    pub disabled: Vec<PlayKind>,
}

/// A promise the project makes about one workload; `guard` fails when it is broken.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Budget {
    pub workload: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_time: Option<Seconds>,
    /// Against the saved baseline.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_regression: Option<Fraction>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_memory: Option<ByteSize>,
}

/// Ceilings on what one `fix` may spend.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Limits {
    /// Total agent time, in minutes.
    pub agent_minutes: Option<u32>,
    /// Total candidates.
    pub attempts: Option<u32>,
}

impl Config {
    /// Read and validate `<root>/fast.toml`.
    pub fn load(root: &Path) -> anyhow::Result<Config> {
        let path = root.join(CONFIG_FILE);
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Err(Fault::usage("no-config", format!("there is no {CONFIG_FILE} in {}", root.display()))
                    .hint("run  fast init  to create one")
                    .into());
            }
            Err(e) => return Err(anyhow::Error::new(e).context(format!("reading {}", path.display()))),
        };
        Config::parse(&text)
    }

    /// Parse and validate the text of a `fast.toml`.
    pub fn parse(text: &str) -> anyhow::Result<Config> {
        let config: Config = toml::from_str(text).map_err(|e| {
            Fault::usage("bad-config", format!("{CONFIG_FILE} can't be read: {}", e.to_string().trim_end()))
                .hint("fix the line it points at; unknown keys are rejected so a typo can't hide")
        })?;
        config.validate()?;
        Ok(config)
    }

    fn validate(&self) -> anyhow::Result<()> {
        let bad = |message: String| Fault::usage("bad-config", format!("{CONFIG_FILE}: {message}"));
        let mut seen = std::collections::BTreeSet::new();
        for w in &self.workloads {
            let name_ok = !w.name.is_empty()
                && w.name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.');
            if !name_ok {
                return Err(bad(format!("workload name `{}` must be letters, digits, `-`, `_` or `.`", w.name)).into());
            }
            if !seen.insert(w.name.as_str()) {
                return Err(bad(format!("two workloads are called `{}`", w.name)).into());
            }
            if w.run.is_empty() {
                return Err(bad(format!("workload `{}` has an empty `run`", w.name)).into());
            }
            if w.profile.as_ref().is_some_and(|argv| argv.first().is_none_or(|s| s.trim().is_empty())) {
                return Err(bad(format!("workload `{}` needs a nonempty profile command", w.name)).into());
            }
            if w.kind == WorkloadKind::Server && w.drive.is_none() && w.duration.is_none() {
                return Err(bad(format!(
                    "workload `{}` is a server: give it `drive` (a command that sends it work) or `duration`",
                    w.name
                ))
                .into());
            }
        }
        for b in &self.budgets {
            if !seen.contains(b.workload.as_str()) {
                return Err(bad(format!("a budget names workload `{}`, which doesn't exist", b.workload)).into());
            }
        }
        if !(0.0..0.9).contains(&self.proof.holdout.0) {
            return Err(bad("proof.holdout must be between 0% and 90%".into()).into());
        }
        if self.proof.runs < 3 || self.proof.max_runs < self.proof.runs {
            return Err(bad("proof.runs must be at least 3, and proof.max_runs at least proof.runs".into()).into());
        }
        if self.agent.kind == AgentKind::Custom && self.agent.command.as_ref().is_none_or(Cmd::is_empty) {
            return Err(bad("agent.kind = \"custom\" needs agent.command".into()).into());
        }
        Ok(())
    }

    /// The workload called `name`, or the first one when no name is given.
    pub fn workload(&self, name: Option<&str>) -> anyhow::Result<&Workload> {
        let names = || self.workloads.iter().map(|w| w.name.as_str()).collect::<Vec<_>>().join(", ");
        match name {
            None => self.workloads.first().ok_or_else(|| {
                Fault::usage("no-workload", format!("{CONFIG_FILE} has no workload yet"))
                    .hint("add one:  [[workload]]  name = \"main\"  run = \"<the command that runs your app>\"")
                    .into()
            }),
            Some(n) => self.workloads.iter().find(|w| w.name == n).ok_or_else(|| {
                Fault::usage("unknown-workload", format!("there is no workload called `{n}`"))
                    .hint(format!("workloads in {CONFIG_FILE}: {}", names()))
                    .into()
            }),
        }
    }

    pub fn play_enabled(&self, play: PlayKind) -> bool {
        !self.plays.disabled.contains(&play)
            && !(play == PlayKind::NativePort && self.plays.native == NativeMode::Never)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_minimal_file_is_enough() {
        let c = Config::parse("[[workload]]\nname = \"main\"\nrun = \"python app.py\"\n").unwrap();
        assert_eq!(c.workloads[0].run, Cmd::Shell("python app.py".into()));
        assert_eq!(c.workload(None).unwrap().name, "main");
        assert_eq!((c.proof.runs, c.agent.attempts, c.capture.limit), (7, 2, 300));
        assert_eq!((c.proof.planted_bugs, c.capture.tests), (8, true));
        assert!(c.play_enabled(PlayKind::NativePort));
    }

    #[test]
    fn the_full_shape_parses() {
        let c = Config::parse(
            r#"
[project]
languages = ["python", "typescript"]
exclude = ["migrations/**"]

[[workload]]
name = "api"
kind = "server"
run = ["uvicorn", "shop.api:app"]
ready = "http://127.0.0.1:8000/health"
drive = "python scripts/load.py"
timeout = "2m"
env = { APP_ENV = "bench" }
outputs = ["shop.db"]
reset = ["python scripts/seed.py"]
state = ["sqlite3 shop.db .dump", ["pg_dump", "--data-only", "shop"]]

[[workload]]
name = "tests"
kind = "test"
run = "pytest -q"

[checks]
test = "pytest -q"
lint = "ruff check ."

[workspace]
link = [".venv"]

[agent]
kind = "codex"
attempts = 3

[proof]
min_gain = "5%"
case_timeout = "500ms"
planted_bugs = 4

[capture]
tests = false

[compare]
float_tolerance = 1e-9
[[compare.rule]]
target = "shop/orders.py::*"
unordered = true
ignore = ["$.created_at"]

[plays]
native = "never"
disabled = ["swap-dependency"]

[[budget]]
workload = "api"
max_regression = "5%"
max_memory = "500MB"
"#,
        )
        .unwrap();
        assert_eq!(c.workloads[0].kind, WorkloadKind::Server);
        assert_eq!(c.workloads[0].timeout, Some(Seconds(120.0)));
        assert_eq!(c.proof.min_gain, Fraction(0.05));
        assert_eq!(c.budgets[0].max_memory, Some(ByteSize(500_000_000)));
        assert!(!c.play_enabled(PlayKind::NativePort) && !c.play_enabled(PlayKind::SwapDependency));
        assert!(c.compare.rules[0].unordered);
        assert_eq!(c.workloads[0].reset, vec![Cmd::Shell("python scripts/seed.py".into())]);
        assert_eq!(c.workloads[0].state[0], Cmd::Shell("sqlite3 shop.db .dump".into()));
        assert_eq!(c.workloads[0].state[1].display(), "pg_dump --data-only shop");
        assert_eq!((c.proof.planted_bugs, c.capture.tests, c.capture.limit), (4, false, 300));
        // and it writes back as TOML that parses to the same thing
        let again = Config::parse(&toml::to_string(&c).unwrap()).unwrap();
        assert_eq!(again, c);
    }

    #[test]
    fn mistakes_are_named() {
        let fault = |text: &str| {
            let err = Config::parse(text).unwrap_err();
            Fault::of(&err).cloned().expect("a fault")
        };
        assert!(fault("[[workload]]\nname = \"a\"\nrun = \"x\"\ntimeot = 3\n").message.contains("timeot"));
        assert!(fault("[[workload]]\nname = \"a b\"\nrun = \"x\"\n").message.contains("letters"));
        assert!(
            fault("[[workload]]\nname = \"a\"\nrun = \"x\"\n[[workload]]\nname = \"a\"\nrun = \"y\"\n")
                .message
                .contains("two workloads")
        );
        assert!(fault("[[workload]]\nname = \"s\"\nkind = \"server\"\nrun = \"x\"\n").message.contains("drive"));
        assert!(fault("[[budget]]\nworkload = \"nope\"\n").message.contains("doesn't exist"));
        assert_eq!(fault("x = 1").exit.code(), 2);
        let c = Config::parse("[[workload]]\nname = \"a\"\nrun = \"x\"\n").unwrap();
        let err = c.workload(Some("b")).unwrap_err();
        assert!(Fault::of(&err).unwrap().hint.as_deref().unwrap().contains("a"));
    }
}
