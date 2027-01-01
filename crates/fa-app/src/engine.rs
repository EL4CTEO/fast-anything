//! What each command does, from its options to its answer.

use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, bail, ensure};
use serde_json::json;

use crate::answer::{Action, Answer, Outcome, Past, Support, Tool};
use crate::check::{self, Attempt, Same, Speed, drop_empty};
use crate::cli::options::{self, Options, WORKLOAD};
use crate::find::findings::{Findings, explain, findings};
use crate::find::languages::{self, LANGUAGES};
use crate::find::scan::{Phases, Scan};
use crate::problems::Problem;
use crate::project::{self, Execution, Request};
use crate::store::lock::Writer;
use crate::store::session::Session;
use crate::store::vault::{Taken, Vault};
use crate::{
    Progress,
    check::{plan, pull},
    cli::commands,
    find::{built, code, emitted, ignored, libraries, profile, scale},
    measure, paths, words, worker,
};

const AFTER_EDIT: &str = "After your edit: is it faster, and still right?";

pub struct Engine<'a> {
    pub vault: Vault,
    pub progress: Progress<'a>,
}

impl std::fmt::Debug for Engine<'_> {
    fn fmt(&self, out: &mut std::fmt::Formatter) -> std::fmt::Result {
        out.debug_struct("Engine").field("vault", &self.vault).finish_non_exhaustive()
    }
}

/// Runs one command. A failure names the person's own files, not the private copy the command ran in.
pub fn run(root: &Path, command: &str, options: &Options, progress: Progress) -> Result<Answer> {
    let command = commands::find(command).with_context(|| format!("Unknown command {command}."))?;
    command.accept(options)?;
    // These two read the computer, not the project.
    match command.name {
        "languages" => return languages(options.text("language")),
        "doctor" => return Ok(doctor()),
        // These have the whole command, or a place of their own for what they save.
        "check" if options.has("plan") => return plan::run(&paths::project(root)?, options, progress),
        "pr" => return pull::run(root, options, progress),
        _ => {}
    }
    let engine = Engine { vault: Vault::open(root, None)?, progress };
    let answer = match command.name {
        "find" => engine.find(options),
        "explain" => engine.explain(options),
        "check" => engine.check(options),
        "compare" => engine.compare(options),
        "history" => engine.history(),
        "report" => crate::show::report::report(&engine, options),
        "init" => engine.init(options),
        name => bail!("{name} is not there yet."),
    };
    answer.map_err(|error| match error.downcast::<Problem>() {
        Ok(problem) => Problem { message: engine.vault.own(&problem.message), ..problem }.into(),
        Err(error) => {
            let text = format!("{error:#}");
            let own = engine.vault.own(&text);
            if own == text { error } else { anyhow::anyhow!(own) }
        }
    })
}

/// The request of a person, as the project module reads it.
pub fn selected(root: &Path, options: &Options, init: bool) -> Result<Execution> {
    project::execution(
        root,
        &Request {
            argv: &options.words("argv"),
            workload: options.text("workload"),
            script: options.text("script"),
            workspace: options.text("workspace"),
            no_infer: options.has("noInfer"),
            test: &options.words("test"),
            build: &options.words("build"),
        },
        init,
    )
}

impl Engine<'_> {
    fn find(&self, options: &Options) -> Result<Answer> {
        if options.has("leaks") {
            return measure::leaks(self, options);
        }
        for key in ["resident", "inputs", "focus", "timeout"] {
            if options.has(key) {
                let typed = options::find(key).map(options::Field::typed).unwrap_or_default();
                return Err(Problem::input(format!("find takes {typed} only with --leaks.")));
            }
        }
        if options.has("runs") && !options.has("resources") {
            return Err(Problem::input("find takes --runs only with --resources."));
        }
        if options.has("sizes") {
            return scale::find(self, options);
        }
        if options.has("scenario") {
            return measure::scenario(self, options);
        }
        if options.has("workload") && options.has("argv") {
            return Err(Problem::input("Give a workload name or a command after --, not both."));
        }
        if options.has("whole") && options.any(&["profileCommand", "quick", "memory"]) {
            return Err(Problem::input(
                "--whole times no function, so it does not go with --quick, --memory or --profile-command.",
            ));
        }
        if !options.any(WORKLOAD) {
            // Without a command, run the obvious one. When there is none, or more than one, say what there is.
            let project = project::inspect(&self.vault.root)?;
            if project.workloads.is_empty() && project.benchmark.is_none() && project.suggestion.is_none() {
                return Ok(Answer {
                    outcome: Outcome::NeedsInput,
                    summary: "Say which command to measure.".into(),
                    project: Some(project),
                    ..Answer::of("find")
                });
            }
        }
        let _writer = Writer::take(self.vault.home()?)?;
        let session = self.scan(options)?;
        let mut answer = self.found(&session)?;
        if options.has("resources") {
            measure::resources(self, options, &mut answer)?;
        }
        Ok(answer)
    }

    /// The problems of a saved run, with the causes its code shows.
    pub fn findings(&self, session: &Session, scan: &Scan) -> Result<Findings> {
        let mut found = findings(scan);
        code::quote(&mut found, scan, &self.vault.dir(&session.id)?.join("base"));
        Ok(found)
    }

    /// What a saved run found, ready to show.
    pub fn found(&self, session: &Session) -> Result<Answer> {
        let scan = read(session)?;
        let found = self.findings(session, &scan)?;
        let here = || Options::default().with("session", session.id.as_str());
        let mut next = Vec::new();
        if let Some(top) = found.findings.first() {
            let place = match &top.place {
                Some(place) => place.file.clone() + &place.line.map(|line| format!(":{line}")).unwrap_or_default(),
                None => format!("{} of the run", words::percent_1(top.share)),
            };
            next.push(Action::new("explain", format!("Explain the first one, {place}"), here().with("focus", "1")));
        }
        next.push(Action::new("check", AFTER_EDIT, here()));
        Ok(Answer {
            outcome: if found.findings.is_empty() { Outcome::Ok } else { Outcome::Found },
            summary: found.summary.clone(),
            session: Some(session.id.clone()),
            scan: Some(scan),
            found: Some(found),
            next,
            ..Answer::of("find")
        })
    }

    /// Measures the command in a new private copy and saves what was seen.
    pub fn scan(&self, options: &Options) -> Result<Session> {
        let root = &self.vault.root;
        let mut run = selected(root, options, false)?;
        if let Some(script) = &run.script {
            (self.progress)(&format!("Package script {script} in {}", run.workspace.as_deref().unwrap_or(".")));
        }
        (self.progress)("Copying the project");
        let start = Instant::now();
        let taken = self.vault.snapshot(self.progress)?;
        let rust = project::needs_cargo(root, &run, options.text("workload"));
        if rust {
            libraries::lend(self.vault.home()?, &taken.base);
        }
        let copied = start.elapsed();
        let done = self.profile(&taken, &mut run, options, copied, self.progress);
        match done {
            Ok(session) => {
                if rust {
                    libraries::keep(self.vault.home()?, &taken.base);
                }
                self.vault.save(&session)?;
                Ok(session)
            }
            Err(error) => {
                let error = self.missing(error, &taken, &run, options);
                // Nothing refers to this copy. That it cannot be removed must not hide what went wrong.
                let _ = self.vault.discard(&taken.id);
                Err(error)
            }
        }
    }

    /// Says when a file is missing only because Git ignores it.
    fn missing(&self, error: anyhow::Error, taken: &Taken, run: &Execution, options: &Options) -> anyhow::Error {
        if fa_sys::proc::cancelled() || error.is::<Problem>() {
            return error;
        }
        let root = &self.vault.root;
        let builds = run.build.is_some() || project::configured_build(root);
        let argv = run.argv.clone().or_else(|| project::workload_command(root, options.text("workload")));
        let program = argv.as_ref().and_then(|argv| argv.first()).map(String::as_str);
        match ignored::explain_missing(root, &taken.base, &format!("{error:#}"), builds, program) {
            Some(better) => anyhow::anyhow!(better),
            None => error,
        }
    }

    /// One measured run in a copy that is there already.
    pub fn profile(
        &self,
        taken: &Taken,
        run: &mut Execution,
        options: &Options,
        copied: Duration,
        progress: Progress,
    ) -> Result<Session> {
        let root = &self.vault.root;
        let start = Instant::now();
        built::use_built(root, &taken.base, run, options.text("workload"))?;
        let mut request = json!({
            "op": "scan",
            "base": taken.base,
            "state": taken.state,
            "argv": run.argv,
            "workload": options.text("workload"),
            "test": run.test,
            "jsBuild": run.build,
            "jsCheck": run.typecheck,
            "jsImports": run.imports,
            "jsConfig": run.config,
            "jsLinks": taken.modules,
            "alloc": options.has("memory"),
            "goal": options.has("memory").then_some("memory"),
            "quick": options.has("quick"),
            "whole": options.has("whole"),
            // Sizes ask for more samples: the smallest ones are short runs.
            "dense": options.has("sizes"),
            "profileCommand": options.words("profileCommand"),
        });
        drop_empty(&mut request);
        let mut scan: Scan = worker::engine(&request, progress)?;
        let measured = start.elapsed();
        // A compiled program runs under a name of ours. People know it by the command they typed.
        if options.has("argv") && (run.prebuilt.is_some() || scan.command.contains("fa-program")) {
            scan.command = options.words("argv").join(" ");
        }
        profile::integrate(&mut scan, &taken.base, options.text("scenario"))?;
        if let Some(program) = &run.prebuilt {
            scan.prebuilt = true;
            if !scan.notes.iter().any(|note| note.contains("built before the scan")) {
                let note = "The program was built before it was measured, so an edit would not reach it. Set build under [checks] in fast.toml, start the program that build writes, and run fast find again.";
                scan.notes.insert(0, note.into());
            }
            let whole = options.any(&["whole", "profileCommand"]);
            if !whole
                && scan.hot.is_empty()
                && built::cargo_build(root, std::slice::from_ref(program)).is_some()
                && !scan.notes.iter().any(|note| note.contains("No Cargo build is known"))
            {
                let note = "No function was timed. No Cargo build is known for this program. Set build under [checks] in fast.toml to see its functions.";
                scan.notes.insert(0, note.into());
            }
        }
        if !scan.tests
            && let Some(warning) = &run.test_warning
        {
            scan.notes.insert(0, warning.clone());
        }
        if scan.built && scan.level == crate::find::scan::Level::Replay {
            progress("Finding the TypeScript sources of the built code");
            emitted::map_emitted(&mut scan, &taken.base)?;
        }
        let ms = |time: Duration| u64::try_from(time.as_millis()).unwrap_or(u64::MAX);
        scan.phases = Some(Phases {
            snapshot_ms: ms(copied),
            worker_ms: ms(measured),
            analysis_ms: ms(start.elapsed().saturating_sub(measured)),
        });
        Ok(Session {
            engine: Some(env!("CARGO_PKG_VERSION").into()),
            id: taken.id.clone(),
            root: root.clone(),
            created: words::now(),
            commit: taken.commit.clone(),
            tree: taken.tree.clone(),
            modules: Some(taken.modules.clone()),
            request: json!(options.0),
            execution: Some(serde_json::to_value(run)?),
            scan: serde_json::to_value(scan)?,
            attempts: Vec::new(),
        })
    }

    fn explain(&self, options: &Options) -> Result<Answer> {
        let session = self.vault.load(options.text("session"))?;
        let mut answer = self.found(&session)?;
        let (Some(scan), Some(mut found)) = (&answer.scan, answer.found.take()) else { bail!("No problem was found.") };
        let explanation = explain(scan, &found, options.text("focus"))?;
        let subject = explanation.finding.as_ref().map(|finding| finding.title.clone());
        // The question is about the first problem only.
        found.port = found.port.filter(|_| explanation.finding.as_ref().is_some_and(|finding| finding.number == 1));
        answer.summary = subject.or(explanation.function.as_ref().map(|f| f.id.clone())).unwrap_or_default();
        answer.next.retain(|action| action.command == "check");
        let check = session.attempts.last().and_then(|last| serde_json::from_value(last.clone()).ok());
        Ok(Answer {
            command: "explain",
            outcome: Outcome::Found,
            explanation: Some(explanation),
            found: Some(found),
            check,
            ..answer
        })
    }

    fn check(&self, options: &Options) -> Result<Answer> {
        if let Some(answer) = measure::check(self, options)? {
            return Ok(answer);
        }
        let _writer = Writer::take(self.vault.home()?)?;
        let mut session = self.vault.load(options.text("session"))?;
        let budget = options.whole("budget");
        let timer = budget.map(Timer::start);
        let done = check::check(&self.vault, &mut session, options, self.progress);
        let late = timer.as_ref().is_some_and(Timer::rang);
        drop(timer);
        let base = Answer { session: Some(session.id.clone()), judged: true, ..Answer::of("check") };
        match done {
            Ok(attempt) => Ok(judged(base, attempt)),
            Err(_) if late => Ok(Answer {
                outcome: Outcome::Unclear,
                summary: format!(
                    "No answer within {}. Allow more with --budget.",
                    words::plural(usize::try_from(budget.unwrap_or_default()).unwrap_or(usize::MAX), "second")
                ),
                ..base
            }),
            Err(error) => Err(error),
        }
    }

    fn history(&self) -> Result<Answer> {
        let past = |id: String| -> Option<Past> {
            let session = self.vault.load(Some(&id)).ok()?;
            let last = session.attempts.last();
            let verdict = match last {
                None => crate::show::views::NOT_CHECKED.into(),
                Some(last) => match last["verdict"]["headline"].as_str() {
                    Some(headline) => headline.into(),
                    None if last["result"]["status"] == "keep" => "Faster, checked by an earlier version.".into(),
                    None => "Not proven, checked by an earlier version.".into(),
                },
            };
            Some(Past {
                command: session.scan["command"].as_str().unwrap_or_default().into(),
                seconds: session.scan["seconds"].as_f64().unwrap_or_default(),
                created: session.created,
                verdict,
                id,
            })
        };
        let past: Vec<Past> = self.vault.list()?.into_iter().take(30).filter_map(past).collect();
        let summary = match past.len() {
            0 => "No saved run yet.".into(),
            1 => "1 saved run.".into(),
            n => format!("{n} saved runs."),
        };
        Ok(Answer { summary, history: Some(past), ..Answer::of("history") })
    }

    fn init(&self, options: &Options) -> Result<Answer> {
        let path = self.vault.root.join("fast.toml");
        ensure!(!path.exists(), "fast.toml is already there. Edit that file.");
        let text = project::config_text(&selected(&self.vault.root, options, true)?)?;
        std::fs::write(&path, text)?;
        Ok(Answer { summary: "Created fast.toml. fast find now runs the command in it.".into(), ..Answer::of("init") })
    }
}

fn judged(base: Answer, attempt: Attempt) -> Answer {
    let verdict = &attempt.verdict;
    let outcome = match (verdict.speed, verdict.result) {
        _ if verdict.ok => Outcome::Passed,
        (Speed::Unknown, Same::Same | Same::Unknown) => Outcome::Unclear,
        _ => Outcome::Failed,
    };
    let mut next = Vec::new();
    if let (false, Some(session)) = (verdict.ok, &base.session) {
        let options = Options::default().with("session", session.as_str()).with("focus", "1");
        next.push(Action::new("explain", "See the problem again", options));
    }
    Answer { outcome, summary: verdict.headline.clone(), check: Some(attempt), next, ..base }
}

pub fn read(session: &Session) -> Result<Scan> {
    serde_json::from_value(session.scan.clone())
        .with_context(|| format!("Cannot read the run {}. Run find again.", session.id))
}

/// Stops this process's work after some seconds.
#[derive(Debug)]
pub struct Timer {
    end: std::sync::Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>,
    due: Instant,
}

impl Timer {
    pub fn start(seconds: u64) -> Timer {
        let end = std::sync::Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new()));
        let limit = Duration::from_secs(seconds);
        let watched = end.clone();
        std::thread::spawn(move || {
            let (done, changed) = &*watched;
            let Ok(done) = done.lock() else { return };
            if let Ok((_, waited)) = changed.wait_timeout_while(done, limit, |done| !*done)
                && waited.timed_out()
            {
                fa_sys::proc::cancel_worker();
            }
        });
        Timer { end, due: Instant::now() + limit }
    }

    pub fn rang(&self) -> bool {
        Instant::now() >= self.due
    }
}

impl Drop for Timer {
    fn drop(&mut self) {
        if let Ok(mut done) = self.end.0.lock() {
            *done = true;
        }
        self.end.1.notify_all();
    }
}

fn languages(name: Option<&str>) -> Result<Answer> {
    let shown: Vec<&languages::Language> = match name {
        Some(name) => vec![languages::named(name)?],
        None => LANGUAGES.iter().collect(),
    };
    let support = |language: &&languages::Language| Support {
        name: language.name,
        level: language.level,
        extensions: language.extensions().collect(),
        on_path: language.installed(),
        note: language.note,
    };
    let summary = match shown[..] {
        [one] => format!("{}: {}.", one.name, one.level.describe()),
        _ => "What find can say for each language.".into(),
    };
    Ok(Answer { summary, languages: Some(shown.iter().map(support).collect()), ..Answer::of("languages") })
}

/// Asks every program for its version, all at once.
fn doctor() -> Answer {
    use rayon::prelude::*;
    const PROGRAMS: &[&str] = &[
        "git", "node", "python", "python3", "rustc", "cargo", "clang++", "g++", "zig", "go", "ruby", "java", "javac",
        "jfr", "dart", "blood", "swiftc", "bash", "scala", "php", "pwsh", "swift", "dotnet", "Rscript", "nvcc",
        "clang", "lua", "julia", "deno", "bun",
    ];
    // Not the project's folder: a tool reads the settings of the folder it starts in, and those can name
    // code to run.
    let here = std::env::current_exe().ok().and_then(|exe| Some(exe.parent()?.to_path_buf())).unwrap_or_default();
    let version = |name: &&'static str| {
        let program = paths::tool(name, paths::PROGRAMS);
        let ask = |program: std::path::PathBuf| {
            let flag = match *name {
                "go" | "zig" => "version",
                "lua" => "-v",
                _ => "--version",
            };
            let done =
                fa_sys::proc::Command::new(program, &here).args([flag]).timeout(Duration::from_secs(5)).run().ok()?;
            let said = if done.stdout.trim().is_empty() { &done.stderr } else { &done.stdout };
            let mut lines = said.lines().map(str::trim).filter(|line| !line.is_empty());
            let line = if *name == "nvcc" { lines.find(|line| line.contains("release")) } else { lines.next() };
            line.filter(|_| done.success()).map(words::clean)
        };
        Tool { name, version: program.and_then(ask) }
    };
    let tools: Vec<Tool> = PROGRAMS.par_iter().map(version).collect();
    let git = tools.iter().any(|tool| tool.name == "git" && tool.version.is_some());
    let (outcome, summary) = if git {
        (Outcome::Ok, format!("Fast Anything {} is ready.", env!("CARGO_PKG_VERSION")))
    } else {
        (Outcome::NeedsInput, "Git is missing. Fast Anything needs it to make private copies.".into())
    };
    Answer { outcome, summary, tools: Some(tools), ..Answer::of("doctor") }
}
