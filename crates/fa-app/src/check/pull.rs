//! `pr`: measures a pull request by the rules in `.github/fast-anything.json` of its base branch.
//!
//! Commands, limits and settings all come from the base branch. A pull request that changes one of them, a
//! driver or the packages cannot be judged by itself, and nothing of it runs.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::answer::{Answer, Outcome};
use crate::check::compare::{proven, table};
use crate::check::revisions::{self, short};
use crate::check::versions::{Allowed, Block, Compared, Job, State, compare, signed};
use crate::cli::options::Options;
use crate::engine::{Engine, Timer, read};
use crate::problems::Problem;
use crate::project::Execution;
use crate::show::page::{Page, Tone};
use crate::store::vault::{Vault, private_dir};
use crate::words::{list, percent, percent_1, plural};
use crate::{
    Progress,
    check::limits,
    paths, sha256,
    store::{dependencies, private},
};

pub const FILE: &str = ".github/fast-anything.json";
/// The most runs a policy may ask for, and the size of the one repeat of a reading that settled nothing.
const MOST: u64 = 21;
/// A review that takes longer than this many seconds stops.
const LIMIT: u64 = 8 * 60;

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Policy {
    schema: u32,
    #[serde(default = "here")]
    project: String,
    #[serde(default = "seven")]
    runs: u64,
    #[serde(default = "seconds")]
    timeout: u64,
    build: Option<Vec<String>>,
    test: Option<Vec<String>>,
    #[serde(default)]
    protect: Vec<String>,
    /// Up to 4.5.0 this listed files for automatic patches. Old policies stay valid.
    #[serde(default, rename = "suggest")]
    _suggest: Vec<String>,
    workloads: Vec<Workload>,
}

fn here() -> String {
    ".".into()
}
fn seven() -> u64 {
    7
}
fn seconds() -> u64 {
    45
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Workload {
    id: String,
    run: Option<Vec<String>>,
    workload: Option<String>,
    when_changed: Option<Vec<String>>,
    /// By metric: `time`, which every workload has, and any of the resources.
    max_increase_percent: BTreeMap<String, f64>,
}

impl Workload {
    fn allowed(&self) -> Allowed {
        let of = |name: &str| self.max_increase_percent.get(name).map(|percent| percent / 100.0);
        let others = ["gpu", "vram", "cpu", "memory"];
        Allowed {
            time: of("time"),
            others: others.iter().filter_map(|name| Some(((*name).to_string(), of(name)?))).collect(),
        }
    }
}

/// A path a policy may name: relative, plain and not private.
fn plain(path: &str) -> bool {
    path.len() <= 240
        && path.split('/').all(|part| {
            let good = |c: char| c.is_ascii_alphanumeric() || "._@+- ".contains(c);
            !part.is_empty()
                && !part.starts_with(' ')
                && !part.ends_with(['.', ' '])
                && part.chars().all(good)
                && !part.eq_ignore_ascii_case(".git")
                && !private::is_private(part)
        })
}

fn policy(text: &str) -> Result<Policy> {
    let wrong = |what: &str| Problem::input(format!("{FILE} on the base branch: {what}"));
    let policy: Policy = serde_json::from_str(text).map_err(|error| wrong(&error.to_string()))?;
    let command = |argv: &Option<Vec<String>>| {
        argv.as_ref().is_none_or(|argv| {
            (1..=64).contains(&argv.len())
                && !argv[0].trim().is_empty()
                && argv.iter().all(|word| word.len() <= 4096 && !word.contains(['\0', '\r', '\n']))
        })
    };
    let id = |id: &str| {
        (1..=48).contains(&id.len())
            && !id.starts_with('-')
            && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
    };
    let names: BTreeSet<String> = policy.workloads.iter().map(|w| w.id.to_lowercase()).collect();
    let limits = |w: &Workload| {
        w.max_increase_percent.contains_key("time")
            && w.max_increase_percent.iter().all(|(key, limit)| {
                ["time", "memory", "cpu", "gpu", "vram"].contains(&key.as_str()) && (0.0..=1000.0).contains(limit)
            })
    };
    let changed = |w: &Workload| w.when_changed.iter().flatten().all(|path| plain(path));
    let rules: [(bool, &str); 9] = [
        (policy.schema == 1, "schema must be 1."),
        (policy.project == "." || plain(&policy.project), "project must be a folder of the repository."),
        ((3..=MOST).contains(&policy.runs), "runs must be from 3 to 21."),
        ((1..=180).contains(&policy.timeout), "timeout must be from 1 to 180 seconds."),
        ((1..=8).contains(&policy.workloads.len()), "it needs 1 to 8 workloads."),
        (
            names.len() == policy.workloads.len() && policy.workloads.iter().all(|w| id(&w.id)),
            "each workload needs its own id, of letters, digits and dashes.",
        ),
        (
            policy.workloads.iter().all(|w| w.run.is_some() != w.workload.is_some() && command(&w.run))
                && command(&policy.test)
                && command(&policy.build),
            "each workload needs either run, a program with its arguments, or workload, a name in fast.toml.",
        ),
        (
            policy.workloads.iter().all(limits),
            "maxIncreasePercent needs time, and may have memory, cpu, gpu and vram, from 0 to 1000.",
        ),
        (
            policy.protect.iter().all(|path| plain(path)) && policy.workloads.iter().all(changed),
            "protect and whenChanged list files or folders, without wildcards.",
        ),
    ];
    match rules.iter().find(|(good, _)| !good) {
        Some((_, what)) => Err(wrong(what)),
        None => Ok(policy),
    }
}

fn within(path: &str, folders: impl IntoIterator<Item = impl AsRef<str>>) -> bool {
    let mut folders = folders.into_iter();
    folders
        .any(|folder| path.strip_prefix(folder.as_ref()).is_some_and(|rest| rest.is_empty() || rest.starts_with('/')))
}

/// The files a command names: scripts, modules and selected tests. What those read in turn belongs in
/// `protect`.
fn drivers(paths: &mut BTreeSet<String>, argv: &[String], folder: &str) {
    for (at, word) in argv.iter().enumerate() {
        let word = word.replace('\\', "/");
        let value = match word.strip_prefix('-') {
            Some(flag) => match flag.split_once('=') {
                Some((_, value)) => value,
                None => continue,
            },
            None => &word,
        };
        let value = value.split("::").next().unwrap_or_default().trim_matches(['"', '\'']);
        let joined = if folder.is_empty() || folder == "." { value.into() } else { format!("{folder}/{value}") };
        let path = joined.split('/').filter(|part| *part != ".").collect::<Vec<_>>().join("/");
        if value.starts_with('/') || !plain(&path) {
            continue;
        }
        if at > 0 && argv[at - 1] == "-m" {
            let module = path.replace('.', "/");
            for file in [module.clone(), format!("src/{module}")] {
                paths.insert(format!("{file}.py"));
                paths.insert(file);
            }
        }
        if !path.rsplit('/').next().unwrap_or_default().contains('.') {
            paths.extend([".js", ".mjs", ".cjs", ".ts", ".py"].map(|end| format!("{path}{end}")));
        }
        paths.insert(path);
    }
}

fn words(value: Option<&toml::Value>) -> Vec<String> {
    match value {
        Some(toml::Value::Array(words)) => words.iter().filter_map(|word| Some(word.as_str()?.to_string())).collect(),
        Some(toml::Value::String(line)) => line.split_whitespace().map(String::from).collect(),
        _ => Vec::new(),
    }
}

/// The files that decide what is measured. A change of one of them is not judged.
fn inputs(policy: &Policy, config: &str) -> Result<BTreeSet<String>> {
    let config: toml::Table = toml::from_str(config).context("fast.toml on the base branch cannot be read.")?;
    let fixed = ["fast.toml", "fast-checks.json", ".github", "package.json", "tests", "test", "benchmarks"];
    let mut paths: BTreeSet<String> = fixed.iter().map(ToString::to_string).chain(policy.protect.clone()).collect();
    for argv in [&policy.test, &policy.build].into_iter().flatten() {
        drivers(&mut paths, argv, "");
    }
    if let Some(checks) = config.get("checks").and_then(toml::Value::as_table) {
        for name in ["test", "build", "lint", "typecheck"] {
            drivers(&mut paths, &words(checks.get(name)), "");
        }
        for extra in checks.get("extra").and_then(toml::Value::as_array).into_iter().flatten() {
            drivers(&mut paths, &words(extra.get("run")), "");
        }
    }
    let none = Vec::new();
    let known = config.get("workload").and_then(toml::Value::as_array).unwrap_or(&none);
    let many = |w: &toml::Value, key: &str| w.get(key).and_then(toml::Value::as_array).cloned().unwrap_or_default();
    for w in &policy.workloads {
        if let Some(argv) = &w.run {
            if known.iter().any(|k| !many(k, "outputs").is_empty() || !many(k, "state").is_empty()) {
                let what = "Use workload instead of run, so the files and state checks of fast.toml stay in force.";
                return Err(Problem::input(format!("Workload {}: {what}", w.id)));
            }
            drivers(&mut paths, argv, "");
            continue;
        }
        let name = w.workload.as_deref();
        let mut same = known.iter().filter(|k| k.get("name").and_then(toml::Value::as_str) == name);
        let (Some(k), None) = (same.next(), same.next()) else {
            return Err(Problem::input(format!("Workload {}: fast.toml must have it exactly once.", w.id)));
        };
        if k.get("stdout").and_then(toml::Value::as_str) == Some("ignore") || !many(k, "ignore_lines").is_empty() {
            return Err(Problem::input(format!("Workload {}: a review needs the whole output, unfiltered.", w.id)));
        }
        let folder = k.get("cwd").and_then(toml::Value::as_str).unwrap_or_default();
        for value in
            ["run", "drive"].iter().filter_map(|key| k.get(key)).chain(&many(k, "state")).chain(&many(k, "reset"))
        {
            drivers(&mut paths, &words(Some(value)), folder);
        }
    }
    Ok(paths.into_iter().map(|path| path.to_lowercase()).collect())
}

/// What will be measured, on which commits.
#[derive(Debug)]
struct Review {
    repo: PathBuf,
    root: PathBuf,
    prefix: String,
    policy: Policy,
    hash: String,
    config: String,
    inputs: BTreeSet<String>,
    base: String,
    /// The common ancestor, which the head is compared with.
    fork: String,
    head: String,
    changed: Vec<String>,
    outside: usize,
    /// A file that decides what is measured, and changed.
    tainted: Option<String>,
}

impl Review {
    fn plan(repo: &Path, base: &str, head: &str) -> Result<Review> {
        if !revisions::is_top(repo)? {
            return Err(Problem::input("Start the review in the top folder of the repository."));
        }
        let (base, head) = (revisions::commit(repo, base)?, revisions::commit(repo, head)?);
        let fork = revisions::ancestor(repo, &base, &head)?;
        let text = revisions::text(repo, &base, FILE, 64 << 10)?
            .ok_or_else(|| Problem::input(format!("Commit {FILE} on the base branch first.")))?;
        let policy = policy(&text)?;
        let top = policy.project == ".";
        let prefix = if top { String::new() } else { format!("{}/", policy.project) };
        let root = if top { repo.to_path_buf() } else { paths::safe(repo, &policy.project)? };
        let config = revisions::text(repo, &base, &format!("{prefix}fast.toml"), 1 << 20)?.unwrap_or_default();
        let inputs = inputs(&policy, &config)?;
        let mut review = Review {
            repo: repo.into(),
            hash: sha256::hex(text.as_bytes()),
            changed: Vec::new(),
            outside: 0,
            tainted: None,
            root,
            prefix,
            policy,
            config,
            inputs,
            base,
            fork,
            head,
        };
        let files = revisions::changed(repo, &review.fork, &review.head)?;
        // What changed on the base branch since then counts as well: its commands run on both versions.
        let upstream = revisions::changed(repo, &review.fork, &review.base)?;
        review.tainted = files.iter().chain(&upstream).find(|file| review.decides(file)).cloned();
        review.changed = files.iter().filter_map(|file| file.strip_prefix(&review.prefix)).map(String::from).collect();
        review.outside = files.len() - review.changed.len();
        Ok(review)
    }

    fn decides(&self, file: &str) -> bool {
        let file = file.to_lowercase();
        let Some(own) = file.strip_prefix(&self.prefix.to_lowercase()) else {
            return file.starts_with(".github/") || revisions::names_packages(&file);
        };
        let name = own.rsplit('/').next().unwrap_or(own);
        file.starts_with(".github/")
            || revisions::names_packages(own)
            || name == "fast.toml"
            || within(own, &self.inputs)
    }

    fn measure(&self, vault: &Vault, w: &Workload, later: &str, progress: Progress) -> Result<Compared> {
        let run = |runs: u64| {
            let execution = Execution {
                argv: w.run.clone(),
                build: self.policy.build.clone(),
                test: self.policy.test.clone(),
                ..Execution::default()
            };
            let job = Job {
                root: &self.root,
                config: self.config.clone(),
                execution,
                workload: w.workload.clone(),
                runs: Some(runs),
                timeout: Some(self.policy.timeout),
                allowed: w.allowed(),
                same_is_pass: later != self.head,
            };
            compare(vault, &job, &self.fork, Some(later), progress).map(|found| self.complete(found))
        };
        let first = run(self.policy.runs)?;
        // The usual reason is a coarse CPU clock. One larger sample is then judged alone, by the same limits.
        let open = first.state == State::Unclear && first.block.is_none() && self.policy.runs < MOST;
        if !open || first.rows.iter().any(|row| row.limit.is_some() && row.before <= 0.0) {
            return Ok(first);
        }
        progress(&format!("Once more, with {MOST} runs"));
        run(MOST)
    }

    /// A pass needs a result that was seen, and tests that ran.
    fn complete(&self, mut found: Compared) -> Compared {
        if found.rows.is_empty() {
            return found;
        }
        let seen = |key: &str| found.observed[key].as_u64().unwrap_or(0) > 0;
        let config: toml::Table = toml::from_str(&self.config).unwrap_or_default();
        let tests =
            self.policy.test.is_some() || config.get("checks").is_some_and(|checks| checks.get("test").is_some());
        let count = |key: &str| found.tests[key].as_u64();
        let lacking = if found.observed["stdout"] != "exact" && !seen("files") && !seen("state") {
            Some("The command shows no result to compare. Print one, or name its output files in fast.toml.")
        } else if tests && !found.checks.iter().any(|check| check == "test") {
            Some("The tests did not run.")
        } else if count("before").is_some_and(|before| count("after").is_none_or(|after| after < before)) {
            Some("Fewer tests ran than before.")
        } else {
            None
        };
        if let Some(reason) = lacking {
            (found.state, found.reason, found.block) = (State::Unclear, reason.into(), Some(Block::Execution));
        }
        found
    }
}

/// Where a regression came from.
#[derive(Debug, Default, Serialize)]
struct Origin {
    #[serde(skip_serializing_if = "Option::is_none")]
    commits: Option<[String; 2]>,
    /// Whether the second commit directly follows the first.
    adjacent: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    function: Option<Function>,
}

#[derive(Debug, Serialize)]
struct Function {
    file: String,
    name: String,
    line: u32,
    share: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    cause: Option<String>,
    #[serde(rename = "try", skip_serializing_if = "Option::is_none")]
    attempt: Option<String>,
}

/// The same workload and limit, on the commits between.
fn commits(
    review: &Review,
    vault: &Vault,
    w: &Workload,
    metric: &str,
    progress: Progress,
) -> Result<([String; 2], bool)> {
    let chain = revisions::history(&review.repo, &review.fork, &review.head)?;
    let found = revisions::search(chain.len(), 4, |at| {
        // A commit that changed what is measured proves nothing about the code.
        if revisions::changed(&review.repo, &review.fork, &chain[at])?.iter().any(|file| review.decides(file)) {
            return Ok(None);
        }
        let one = review.measure(vault, w, &chain[at], progress)?;
        Ok(match one.rows.iter().find(|row| row.metric == metric).map(|row| row.state) {
            Some(State::Worse) => Some(true),
            Some(State::Pass) => Some(false),
            None if one.block == Some(Block::Unchanged) => Some(false),
            _ => None,
        })
    })?;
    Ok(([chain[found.good].clone(), chain[found.bad].clone()], found.bad - found.good == 1))
}

/// The slowest function among those the pull request changed.
fn function(review: &Review, folder: &Path, w: &Workload, progress: Progress) -> Result<Option<Function>> {
    let tree = folder.join("proposed");
    let files = revisions::copy(&review.root, &review.head, &tree, None)?;
    let modules = dependencies::folders(&review.root, &files.into_keys().collect::<Vec<_>>());
    dependencies::mount(&review.root, &tree, &modules)?;
    let mut options = Options::default().with("noInfer", true);
    for (key, argv) in [("argv", &w.run), ("build", &review.policy.build)] {
        if let Some(argv) = argv {
            options.set(key, argv.as_slice());
        }
    }
    if let Some(name) = &w.workload {
        options.set("workload", name.as_str());
    }
    let engine = Engine { vault: Vault::open(&tree, Some(&folder.join("runs")))?, progress };
    let session = engine.scan(&options)?;
    let scan = read(&session)?;
    let mut hot: Vec<_> =
        scan.hot.iter().filter(|h| h.known && h.own > 0.0 && review.changed.contains(&h.symbol.file)).collect();
    hot.sort_by(|a, b| b.own.total_cmp(&a.own));
    let found = engine.findings(&session, &scan)?;
    for h in hot.into_iter().take(40) {
        let (first, last) =
            (h.symbol.line, scan.facts(h).map_or(h.symbol.line, |facts| facts.end_line.max(h.symbol.line)));
        let lines = revisions::lines(&review.root, &review.fork, &review.head, &h.symbol.file)?;
        if !lines.iter().any(|(from, to)| *from <= last && *to >= first) {
            continue;
        }
        let here = found.findings.iter().find(|finding| {
            finding
                .place
                .as_ref()
                .is_some_and(|place| place.file == h.symbol.file && place.function.as_ref() == Some(&h.symbol.name))
        });
        return Ok(Some(Function {
            file: format!("{}{}", review.prefix, h.symbol.file),
            name: h.symbol.name.clone(),
            line: here.and_then(|finding| finding.place.as_ref()?.line).unwrap_or(first),
            share: h.share,
            cause: here.map(|finding| finding.label.clone()),
            attempt: here.map(|finding| finding.attempt.clone()),
        }));
    }
    Ok(None)
}

/// A folder of our own in the system's temporary one, gone at the end.
struct Temporary(PathBuf);

impl Temporary {
    fn new() -> Result<Temporary> {
        let path = std::env::temp_dir().join(format!("fast-pr-{:016x}", fastrand::u64(..)));
        private_dir(&path)?;
        Ok(Temporary(path))
    }
}

impl Drop for Temporary {
    fn drop(&mut self) {
        // The answer is known by now. A file that is still open must not hide it.
        let _ = fa_sys::fs::remove_dir_all(&self.0);
    }
}

pub fn run(root: &Path, options: &Options, progress: Progress) -> Result<Answer> {
    let (Some(base), Some(head)) = (options.text("base"), options.text("head")) else {
        return Err(Problem::input("Give --base REVISION and --head REVISION, or use --github in GitHub Actions."));
    };
    let review = Review::plan(&paths::project(root)?, base, head)?;
    let concerned = |w: &&Workload| {
        w.when_changed.as_ref().is_none_or(|paths| review.changed.iter().any(|file| within(file, paths)))
    };
    let (chosen, left): (Vec<_>, Vec<_>) = review.policy.workloads.iter().partition(concerned);
    let mut told =
        Told { review: &review, left: left.iter().map(|w| w.id.as_str()).collect(), checks: Vec::new(), origin: None };
    if options.has("dryRun") {
        return Ok(told.answer(Some(&chosen)));
    }
    if review.tainted.is_some() || review.changed.is_empty() || chosen.is_empty() {
        return Ok(told.answer(None));
    }
    let folder = Temporary::new()?;
    let vault = Vault::open(&review.root, Some(&folder.0.join("saved")))?;
    let timer = Timer::start(LIMIT);
    let late = |error: anyhow::Error| match timer.rang() {
        true => Problem::error(
            "timeout",
            "The review took more than eight minutes and was stopped.",
            "Use fewer runs or less work in each.",
        ),
        false => error,
    };
    for w in &chosen {
        let step = |message: &str| progress(&format!("{} · {message}", w.id));
        let found = match review.measure(&vault, w, &review.head, &step) {
            Err(error) if fa_sys::proc::cancelled() => return Err(late(error)),
            Err(error) => Err(format!("{error:#}")),
            Ok(found) => Ok(found),
        };
        told.checks.push((w.id.clone(), found));
    }
    let worst = told
        .checks
        .iter()
        .flat_map(|(id, found)| found.iter().flat_map(|found| &found.rows).map(move |row| (id, row)))
        .filter(|(_, row)| row.state == State::Worse)
        .max_by(|(_, a), (_, b)| (a.low - a.limit.unwrap_or(0.0)).total_cmp(&(b.low - b.limit.unwrap_or(0.0))))
        .map(|(id, row)| (id.clone(), row.metric.clone()));
    if let (State::Worse, Some((id, metric))) = (told.state(), worst)
        && let Some(w) = chosen.iter().find(|w| w.id == id)
    {
        // The comparison stands without either of these.
        let step = |message: &str| progress(&format!("Looking for the cause · {message}"));
        let commits = commits(&review, &vault, w, &metric, &step).ok();
        let function = function(&review, &folder.0, w, &step).ok().flatten();
        ensure!(!fa_sys::proc::cancelled() || timer.rang(), "Operation cancelled.");
        let adjacent = commits.as_ref().is_some_and(|(_, adjacent)| *adjacent);
        told.origin = Some(Origin { commits: commits.map(|(pair, _)| pair), adjacent, function });
    }
    Ok(told.answer(None))
}

struct Told<'a> {
    review: &'a Review,
    left: Vec<&'a str>,
    checks: Vec<(String, Result<Compared, String>)>,
    origin: Option<Origin>,
}

impl Told<'_> {
    fn state(&self) -> State {
        State::all(self.checks.iter().map(|(_, found)| found.as_ref().map_or(State::Unclear, |found| found.state)))
    }

    /// `plan` lists what would run, when nothing did.
    fn answer(&self, plan: Option<&[&Workload]>) -> Answer {
        let r = self.review;
        let (status, outcome, tone, summary) = match self.state() {
            _ if plan.is_some() => ("preview", Outcome::Ok, Tone::Plain, "Nothing was run."),
            _ if r.tainted.is_some() => {
                ("unclear", Outcome::Unclear, Tone::Warn, "This pull request changes how it is measured.")
            }
            _ if self.checks.is_empty() => ("skipped", Outcome::Ok, Tone::Plain, "Nothing that is measured changed."),
            State::Pass => ("pass", Outcome::Passed, Tone::Good, "Not slower than the limits allow."),
            State::Worse => {
                ("worse", Outcome::Failed, Tone::Bad, "This pull request makes the project slower or heavier.")
            }
            State::Changed => ("changed", Outcome::Failed, Tone::Bad, "This pull request changes the result."),
            State::Unclear => ("unclear", Outcome::Unclear, Tone::Warn, "I cannot tell yet."),
        };
        let mut page = Page::new("");
        page.verdict(tone, summary);
        if let Some(file) = &r.tainted {
            page.say(
                Tone::Warn,
                format!("{file} decides what is measured or which packages are used, so this pull request needs a review by a person."),
            );
        }
        for (id, found) in &self.checks {
            page.head(id);
            match found {
                Err(why) => {
                    page.say(Tone::Warn, "The comparison could not run. Try the build and the command by hand.");
                    page.say(Tone::Quiet, why.lines().next().unwrap_or_default());
                }
                Ok(found) => {
                    table(&mut page, found);
                    if !found.rows.is_empty() {
                        page.say(
                            Tone::Quiet,
                            format!("{}. {} of each version, in turns.", proven(found), plural(found.runs, "run")),
                        );
                    }
                    page.say(Tone::Plain, if found.state == State::Pass { "" } else { &found.reason });
                }
            }
        }
        if let Some(origin) = &self.origin {
            page.head("Where it comes from");
            if let Some([from, to]) = &origin.commits {
                let text = if origin.adjacent {
                    format!("{} is the first commit over the limit.", short(to))
                } else {
                    format!("Between {} and {}.", short(from), short(to))
                };
                page.fact("Commit", text);
            }
            if let Some(f) = &origin.function {
                page.fact("Function", format!("{} in {}:{}, {} of the run", f.name, f.file, f.line, percent(f.share)));
                page.fact("Cause", f.cause.clone().unwrap_or_default());
                page.fact("Try", f.attempt.clone().unwrap_or_default());
            }
        }
        for w in plan.into_iter().flatten() {
            page.head(&w.id);
            page.command(
                w.run
                    .as_ref()
                    .map_or_else(|| w.workload.clone().unwrap_or_default(), |argv| crate::cli::command::line(argv)),
            );
            let limit = |(key, limit): (&String, &f64)| {
                let name = if key == "time" { "Elapsed time" } else { limits::label(key) };
                format!("{name} +{limit}%")
            };
            page.say(
                Tone::Plain,
                format!("At most {}.", list(&w.max_increase_percent.iter().map(limit).collect::<Vec<_>>())),
            );
        }
        page.head("What was compared");
        page.fact("Commits", format!("{} → {}", short(&r.fork), short(&r.head)));
        let outside =
            if r.outside > 0 { format!(", {} outside {}", r.outside, r.policy.project) } else { String::new() };
        page.fact("Files", format!("{} changed{outside}", plural(r.changed.len(), "file")));
        if !self.left.is_empty() {
            page.fact("Left out", format!("{}, whose files did not change", list(&self.left)));
        }
        if let Some(row) = self.checks.iter().find_map(|(_, found)| found.as_ref().ok()?.rows.first()) {
            let spread = format!("{} to {}, noise {}", signed(row.low), signed(row.high), percent_1(row.noise));
            page.fact_in(Tone::Quiet, "First interval", spread);
        }
        let checks: Vec<Value> = self
            .checks
            .iter()
            .map(|(id, found)| match found {
                Ok(found) => {
                    let mut row = found.json();
                    row.insert("id".into(), json!(id));
                    Value::Object(row)
                }
                Err(_) => json!({"id": id, "state": "unclear", "block": "execution"}),
            })
            .collect();
        let data = json!({
            "status": status, "base": r.base, "ancestor": r.fork, "head": r.head, "policyHash": r.hash,
            "project": r.policy.project, "changedFiles": r.changed.len(), "outsideProject": r.outside,
            "protected": r.tainted, "leftOut": self.left, "checks": checks, "origin": self.origin,
        });
        Answer {
            outcome,
            judged: true,
            summary: summary.into(),
            pages: vec![page],
            data: vec![("pr", data)],
            ..Answer::of("pr")
        }
    }
}

/// The two commits of the pull request GitHub Actions runs for. Only one that the owner of a private
/// repository opened from inside it: its code runs here.
pub fn from_github(event: &Value, env: impl Fn(&str) -> Option<String>) -> Result<Options> {
    let (repo, pull, sender) = (&event["repository"], &event["pull_request"], &event["sender"]);
    let owner = &repo["owner"];
    let is = |value: &Value, name: &str| {
        let text = value.as_str().map(String::from).or_else(|| value.as_u64().map(|n| n.to_string()));
        text.is_some() && text == env(name)
    };
    let same = |a: &Value, b: &Value| !a.is_null() && a == b;
    let action = event["action"].as_str().unwrap_or_default();
    let commit = |side: &str| pull[side]["sha"].as_str().filter(|sha| revisions::is_commit(sha));
    let trusted = env("GITHUB_EVENT_NAME").as_deref() == Some("pull_request")
        && ["opened", "reopened", "synchronize", "ready_for_review"].contains(&action)
        && repo["private"] == true
        && is(&repo["id"], "GITHUB_REPOSITORY_ID")
        && is(&repo["full_name"], "GITHUB_REPOSITORY")
        && is(&owner["login"], "GITHUB_ACTOR")
        && is(&owner["login"], "GITHUB_TRIGGERING_ACTOR")
        && ["head", "base"].iter().all(|side| same(&pull[side]["repo"]["id"], &repo["id"]))
        && [sender, &pull["user"]]
            .iter()
            .all(|user| same(&user["id"], &owner["id"]) && same(&user["login"], &owner["login"]));
    match (commit("base"), commit("head")) {
        (Some(base), Some(head)) if trusted => Ok(Options::default().with("base", base).with("head", head)),
        _ => bail!("--github needs a pull request that the owner of a private repository opened from inside it."),
    }
}

/// Reads the event file GitHub Actions names.
pub fn event() -> Result<Value> {
    let read = || -> Option<Value> {
        let path = std::env::var_os("GITHUB_EVENT_PATH")?;
        let small = std::fs::metadata(&path).ok()?.len() <= 8 << 20;
        small.then(|| std::fs::read(&path).ok()).flatten().and_then(|text| serde_json::from_slice(&text).ok())
    };
    read().ok_or_else(|| Problem::input("--github works only in a pull request run of GitHub Actions."))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    const GOOD: &str = r#"{"schema":1,"suggest":["a.py"],"workloads":[{"id":"main","run":["python","-m","bench.main","tests/a.py::one"],"maxIncreasePercent":{"time":20,"cpu":10}}]}"#;

    #[test]
    fn a_policy_is_read_and_a_wrong_one_says_where() {
        let good = policy(GOOD).unwrap();
        assert_eq!((good.runs, good.timeout, good.project.as_str()), (7, 45, "."));
        assert_eq!(good.workloads[0].allowed().others, [("cpu".to_string(), 0.1)]);
        for (from, to, said) in [
            ("\"schema\":1", "\"schema\":2", "schema"),
            ("\"time\":20,", "", "time"),
            ("\"id\":\"main\"", "\"id\":\"-x\"", "its own id"),
            ("\"id\"", "\"other\":1,\"id\"", "other"),
            ("[\"a.py\"]", "[\"a.py\"],\"protect\":[\"../x\"]", "protect"),
            ("[\"a.py\"]", "[\"a.py\"],\"runs\":99", "runs"),
        ] {
            let error = policy(&GOOD.replace(from, to)).unwrap_err().to_string();
            assert!(error.contains(said), "{error}");
        }
    }

    #[test]
    fn the_files_of_a_command_are_protected() {
        let paths = inputs(&policy(GOOD).unwrap(), "[checks]\ntest = \"node checks/run\"\n").unwrap();
        for path in ["bench/main.py", "tests/a.py", "checks/run.mjs", "fast.toml"] {
            assert!(paths.contains(path), "{path} in {paths:?}");
        }
        assert!(within("tests/deep/b.py", &paths));
        assert!(!within("testsuite.py", &paths));
        assert!(inputs(&policy(GOOD).unwrap(), "[[workload]]\nname='a'\nrun='x'\noutputs=['o']\n").is_err());
    }

    #[test]
    fn only_a_pull_request_of_the_owner_runs() {
        let (user, sha) = (json!({"id": 1, "login": "me"}), "a".repeat(40));
        let side = json!({"sha": sha, "repo": {"id": 5}});
        let mut event = json!({
            "action": "opened", "sender": user, "repository": {"id": 5, "private": true, "full_name": "me/x", "owner": user},
            "pull_request": {"user": user, "base": side, "head": side},
        });
        let env = |name: &str| {
            Some(
                match name {
                    "GITHUB_EVENT_NAME" => "pull_request",
                    "GITHUB_REPOSITORY_ID" => "5",
                    "GITHUB_REPOSITORY" => "me/x",
                    _ => "me",
                }
                .to_string(),
            )
        };
        assert_eq!(from_github(&event, env).unwrap().text("base"), Some(sha.as_str()));
        assert!(from_github(&event, |_| None).is_err());
        event["pull_request"]["head"]["repo"]["id"] = json!(6);
        assert!(from_github(&event, env).is_err());
    }
}
