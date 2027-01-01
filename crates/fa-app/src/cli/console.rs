//! `fast` alone in a terminal: what can be done here, chosen from a menu, and what to do next.

use std::path::Path;

use anyhow::Result;
use serde_json::Value;

use crate::answer::{Action, Answer};
use crate::cli::command::{line, shown, split};
use crate::cli::menu::{Item, ask, choose, confirm};
use crate::cli::options::{self, GOALS, LIMITS, Options};
use crate::engine::{self, Engine};
use crate::project::{self, Inspection, Request};
use crate::show::page::Tone;
use crate::show::terminal::{clip, look, width, wrap};
use crate::store::vault::Vault;
use crate::words::{self, percent_1};
use crate::{cli, find::findings, problems};

type Choice = (&'static str, &'static str, &'static str);
type Job = (&'static str, Options);
type Commands = Vec<(Item, Options)>;

/// The four things this tool does first. A key, its name and what it is for.
const FIND: Choice = ("find", "Find what is slow", "Run a command and list its problems");
const CHECK: Choice = ("check", "Check my edit", "Is it faster, and still right?");
const COMPARE: Choice = ("compare", "See what got slower", "Two runs, two versions, or the commit");

/// Everything else.
const MORE: &[Choice] = &[
    ("resources", "Measure memory, CPU, disk and GPU", "Several runs of a command"),
    ("leaks", "Check for memory leaks", "Does memory keep growing?"),
    ("sizes", "See what grows with the input", "Same command, bigger input"),
    ("service", "Measure the local HTTP service", "fast-service.json"),
    ("limits", "Check a command against limits", "Time, memory, CPU, disk"),
    ("plan", "Run the project checks", "fast-checks.json"),
    ("noise", "See how steady this computer is", "The smallest change that can be seen"),
    ("report", "Write a report", "One page to read offline"),
    ("all", "Write a page with every run", "All the saved runs"),
    ("history", "Go back to an earlier run", "Choose a saved one"),
    ("init", "Save a command in fast.toml", "So that fast find needs no arguments"),
    ("languages", "Languages", "What find can say for each"),
    ("doctor", "Check the installation", "Which programs are there"),
];

/// What this folder has decides what is offered.
fn offered(key: &str, root: &Path, saved: usize) -> bool {
    match key {
        "explain" | "check" | "report" | "all" | "history" => saved > 0,
        "compare" => saved > 1 || root.ancestors().any(|folder| folder.join(".git").exists()),
        "service" => root.join("fast-service.json").exists(),
        "plan" => root.join("fast-checks.json").exists(),
        _ => true,
    }
}

fn items(choices: &[Choice]) -> Vec<Item> {
    choices.iter().map(|(key, label, hint)| Item { words: (*key).into(), ..Item::new(*label, *hint) }).collect()
}

/// Picks one of `choices` and gives its key.
fn pick(title: &str, choices: &[Choice], notes: &[String]) -> Result<Option<&'static str>> {
    Ok(choose(title, items(choices), Vec::new(), notes)?.map(|at| choices[at].0))
}

fn quiet(text: &str) -> Vec<String> {
    wrap(text, width() - 4).iter().map(|part| format!("  {}", look().tone(Tone::Quiet, part))).collect()
}

fn say(text: &str) {
    println!("{}", quiet(text).join("\n"));
}

/// A command as it is typed, checked while it is typed.
fn command_line(question: &str, hint: &str, must: &str) -> Result<Option<Vec<String>>> {
    let shell = |word: &String| matches!(word.as_str(), "|" | "||" | "&&" | ";" | "&" | "<" | ">" | ">>");
    let wrong = |text: &str| match split(text) {
        Err(error) => Some(error.to_string()),
        Ok(words) if words.iter().any(shell) => Some("Use a package script for shell operators.".into()),
        Ok(words) => (!words.iter().any(|word| word.contains(must))).then(|| format!("Write {must} in the command.")),
    };
    Ok(match ask(question, hint, "", wrong)? {
        Some(text) => Some(split(&text)?),
        None => None,
    })
}

/// A value for an option, refused with the words of its field.
fn value(key: &str, question: &str, hint: &str, default: &str) -> Result<Option<Value>> {
    let Some(field) = options::find(key) else { return Ok(None) };
    let wrong = |text: &str| field.parse(text).err().map(|error| error.to_string());
    Ok(match ask(question, hint, default, wrong)? {
        Some(text) => Some(field.parse(&text)?),
        None => None,
    })
}

/// The commands a project offers: first the ones made to be measured, then its other scripts.
fn workloads(project: &Inspection, scenarios: bool) -> (Commands, Commands) {
    let none = Options::default;
    let mut works: Vec<(Item, Options)> = project
        .workloads
        .iter()
        .map(|name| (Item::new(name, "fast.toml"), none().with("workload", name.as_str())))
        .collect();
    let mut other = Vec::new();
    if let Some(argv) = &project.benchmark {
        works.push((Item::new(argv.join(" "), "Standalone benchmark"), none().with("argv", argv.as_slice())));
    }
    if let Some(file) = project.scenario.filter(|_| scenarios) {
        works.push((Item::new("Local HTTP scenario", file), none().with("scenario", file)));
    }
    let names: Vec<&String> =
        project.packages.iter().flat_map(|package| &package.scripts).chain(&project.workloads).collect();
    for package in &project.packages {
        for script in &package.scripts {
            let bench = package.benchmarks.contains(script);
            let owner = if package.dir == "." { &package.name } else { &package.dir };
            let twice = names.iter().filter(|name| **name == script).count() > 1;
            let label = if twice { format!("{owner} · {script}") } else { script.clone() };
            let hint = format!("{}{}", package.name, if bench { " · benchmark" } else { "" });
            let options = none().with("script", script.as_str()).with("workspace", package.dir.as_str());
            if bench { &mut works } else { &mut other }.push((Item::new(label, hint), options));
        }
    }
    (works, other)
}

/// What will run, as lines to read before saying yes.
fn what_runs(root: &Path, options: &Options) -> Result<Vec<String>> {
    let argv = options.words("argv");
    let request = Request {
        argv: &argv,
        workload: options.text("workload"),
        script: options.text("script"),
        workspace: options.text("workspace"),
        ..Request::default()
    };
    let run = match options.text("scenario") {
        Some(_) => project::Execution::default(),
        None => project::execution(root, &request, false)?,
    };
    let command = match (options.text("scenario"), &run.argv, options.text("workload")) {
        (Some(file), ..) => file.to_string(),
        (_, Some(argv), _) => line(argv),
        (_, _, name) => format!("fast.toml / {}", name.unwrap_or("main")),
    };
    let mut lines = vec![format!("  {}  {}", look().tone(Tone::Good, "Run"), clip(&command, width() - 9))];
    if let Some(build) = &run.build {
        lines.extend(quiet(&format!("First  {}", line(build))));
    }
    lines.extend(quiet(
        "It runs several times in a private copy. Your files stay as they are. Run only code you trust.",
    ));
    lines.push(String::new());
    Ok(lines)
}

/// Chooses a command to measure from what the project has, or takes a typed one.
/// `last` is the typed command of the latest run, offered again.
fn workload(root: &Path, scenarios: bool, last: Option<&[String]>) -> Result<Option<Options>> {
    let (mut works, other) = workloads(&project::inspect(root)?, scenarios);
    let intro = match works.is_empty() && other.is_empty() {
        true => quiet("No saved command here. Enter one you normally run in this folder."),
        false => Vec::new(),
    };
    if let Some(argv) = last {
        let again = Options::default().with("argv", argv);
        works.retain(|(_, options)| *options != again);
        works.insert(0, (Item::new(shown(&argv.join(" ")), "The last run"), again));
    }
    loop {
        let mut list: Vec<Item> = works.iter().map(|(item, _)| item.clone()).collect();
        if !other.is_empty() {
            list.push(Item::new("Other package scripts", format!("{} available", other.len())));
        }
        list.push(Item::new("Enter a command", "For example, python main.py"));
        let typed = list.len() - 1;
        // A list with one entry is no choice.
        let at = if typed == 0 {
            println!("{}", intro.join("\n"));
            0
        } else {
            let Some(at) = choose("What should run?", list, Vec::new(), &intro)? else { return Ok(None) };
            at
        };
        let options = if at < works.len() {
            works[at].1.clone()
        } else if at == typed {
            let question = "Enter a command that ends by itself and prints the same result every time";
            match command_line(question, "Example  python main.py", "")? {
                Some(argv) => Options::default().with("argv", argv),
                None if typed == 0 => return Ok(None),
                None => continue,
            }
        } else {
            let list = other.iter().map(|(item, _)| item.clone()).collect();
            let Some(at) = choose("Choose a script that ends by itself", list, Vec::new(), &[])? else { continue };
            other[at].1.clone()
        };
        let notes = what_runs(root, &options)?;
        if confirm("Measure it?", true, &notes)? == Some(true) {
            println!("{}", notes[0]);
            return Ok(Some(options));
        }
    }
}

fn goal() -> Result<Option<&'static str>> {
    const NAMES: [&str; 5] = ["Time", "Peak memory", "CPU time", "GPU time", "Video memory"];
    let list = NAMES.iter().map(|name| Item::new(*name, "")).collect();
    Ok(choose("What should get better, or at least not worse?", list, Vec::new(), &[])?.map(|at| GOALS[at]))
}

fn with_goal(options: Options, goal: &str) -> Options {
    if goal == "speed" { options } else { options.with("goal", goal) }
}

fn comparison(root: &Path, saved: usize, last: Option<&[String]>) -> Result<Option<Options>> {
    let git = root.ancestors().any(|folder| folder.join(".git").exists());
    let mut kinds: Vec<Choice> = Vec::new();
    if saved > 1 {
        kinds.push(("runs", "The last two runs of find", "Runs nothing"));
    }
    if git {
        kinds.push(("version", "My files with an earlier version", "Runs both now"));
        kinds.push(("commit", "Find the commit that slowed it", "Searches the Git history"));
    }
    let base = match pick("What should be compared?", &kinds, &[])? {
        None => return Ok(None),
        Some("runs") => return Ok(Some(Options::default())),
        Some("version") => {
            ("version", value("base", "Which earlier version? A commit, a tag or a branch", "", "HEAD")?)
        }
        Some(kind) => (kind, value("base", "A version that was still fast", "Example  v1.2.0", "")?),
    };
    let (kind, Some(base)) = base else { return Ok(None) };
    let Some(goal) = goal()? else { return Ok(None) };
    let Some(options) = workload(root, true, last)? else { return Ok(None) };
    let options = with_goal(options.with("base", base), goal);
    Ok(Some(if kind == "commit" { options.with("findCommit", true) } else { options }))
}

/// The limits for every run, one after another.
fn limits() -> Result<Option<Options>> {
    let mut options = Options::default();
    loop {
        let fields: Vec<&options::Field> = LIMITS.iter().filter_map(|key| options::find(key)).collect();
        let done = usize::from(!options.0.is_empty());
        // `maxCpu` limits what is measured as `cpu`.
        let name = |field: &options::Field| crate::check::limits::label(&field.key[3..].to_lowercase());
        let row = |f: &&options::Field| Item::new(name(f), options.text(f.key).unwrap_or("No limit"));
        let mut list: Vec<Item> = fields.iter().map(row).collect();
        if done == 1 {
            list.insert(0, Item::new("Continue with these limits", "Checked on every run"));
        }
        let Some(at) = choose("What should stay within limits?", list, Vec::new(), &[])? else { return Ok(None) };
        if at < done {
            return Ok(Some(options));
        }
        let field = fields[at - done];
        let now = options.text(field.key).unwrap_or_default().to_string();
        let off = if now.is_empty() { "" } else { " · type off to remove it" };
        let question = format!("{}, the most in one run{off}", name(field));
        let wrong = |text: &str| match text {
            "off" => None,
            text => field.parse(text).err().map(|error| error.to_string()),
        };
        match ask(&question, &format!("Example  {}", example(field)), &now, wrong)? {
            Some(text) if text == "off" => {
                options.0.remove(field.key);
            }
            Some(text) => options.set(field.key, field.parse(&text)?),
            None => {}
        }
    }
}

fn example(field: &options::Field) -> &'static str {
    if field.kind == options::Kind::Time { "500ms or 2s" } else { "512MiB or 1GB" }
}

fn leaks(root: &Path) -> Result<Option<Options>> {
    let mut kinds: Vec<Choice> = Vec::new();
    if root.join("fast-leaks.json").exists() {
        kinds.push(("function", "Check the configured function", "fast-leaks.json"));
    }
    if root.join("fast-service.json").exists() {
        kinds.push(("service", "Check the local server", "fast-service.json"));
        kinds.push(("resident", "Measure process memory", "Direct server process only"));
    }
    kinds.push(("manual", "Choose a function", "Node.js or Python"));
    loop {
        let only = kinds.len() == 1;
        let picked = if only { Some("manual") } else { pick("What should we repeat?", &kinds, &[])? };
        let Some(kind) = picked else { return Ok(None) };
        let mut options = Options::default().with("leaks", true);
        match kind {
            "service" | "resident" => options.set("scenario", "fast-service.json"),
            "manual" => {
                let wrong =
                    |text: &str| (!text.contains("::")).then(|| "Use file::function, such as app.py::handle.".into());
                let Some(focus) = ask("Source file and function name", "Example  app.mjs::processRequest", "", wrong)?
                else {
                    if only {
                        return Ok(None);
                    }
                    continue;
                };
                let wrong =
                    |text: &str| (!root.join(text).is_file()).then(|| "Enter a JSON file inside the project.".into());
                let Some(inputs) = ask("JSON file of example arguments, such as [[1], [2]]", "", "cases.json", wrong)?
                else {
                    continue;
                };
                options.set("focus", focus);
                options.set("inputs", inputs);
            }
            _ => {}
        }
        if kind == "resident" {
            options.set("resident", true);
        }
        let notes = quiet("Use trusted code and disposable data. The same work is repeated after a warm-up.");
        if confirm("Repeat it in two private copies?", true, &notes)? == Some(true) {
            return Ok(Some(options));
        }
    }
}

fn sizes() -> Result<Option<Options>> {
    let question = "Enter the command, with {n} where the size of the input goes";
    let Some(argv) = command_line(question, "Example  python main.py {n}", "{n}")? else { return Ok(None) };
    let question = "Which sizes? At least three, the largest four times the smallest or more";
    Ok(value("sizes", question, "", "1000,2000,4000")?
        .map(|sizes| Options::default().with("argv", argv).with("sizes", sizes)))
}

struct Menu<'a> {
    root: &'a Path,
    project: String,
    /// The run that the next command is about.
    session: Option<String>,
    saved: usize,
    /// The command of the latest run, when it was typed.
    last: Option<Vec<String>>,
}

impl Menu<'_> {
    fn run(&self, command: &'static str, options: &Options) -> Option<Answer> {
        let done = cli::invoke(self.root, command, options, false);
        // Ctrl+C stopped that job, not the menu.
        let stopped = fa_sys::proc::cancelled();
        fa_sys::proc::resume();
        match done {
            Ok(answer) => {
                println!("{}", cli::show(&answer, &self.project, false, true).trim_end());
                println!();
                Some(answer)
            }
            Err(error) if stopped => {
                say(&format!(
                    "Stopped. {}",
                    if error.is::<problems::Problem>() { error.to_string() } else { String::new() }
                ));
                None
            }
            Err(error) => {
                println!("{}", cli::complain(&problems::read(&error, false)));
                None
            }
        }
    }

    /// The job that a choice of the menu stands for, or nothing when the person went back.
    fn job(&mut self, choice: &str) -> Result<Option<Job>> {
        let session = match &self.session {
            Some(id) => Options::default().with("session", id.as_str()),
            None => Options::default(),
        };
        let root = self.root;
        let last = self.last.as_deref();
        let find = |options: Option<Options>| options.map(|options| ("find", options));
        Ok(match choice {
            "find" => find(workload(root, true, last)?),
            "resources" => find(workload(root, false, last)?.map(|o| o.with("resources", true))),
            "leaks" => find(leaks(root)?),
            "sizes" => find(sizes()?),
            "service" => {
                let question = "Start the server in fast-service.json in this folder? What it writes stays.";
                let yes = confirm(question, false, &[])? == Some(true);
                find(yes.then(|| Options::default().with("scenario", "fast-service.json")))
            }
            "explain" => {
                let Some(found) = self.findings() else { return Ok(None) };
                let list = found.iter().map(|f| {
                    let title = f.title.replace('`', "");
                    Item::new(title, format!("{} · {}", percent_1(f.share), f.label))
                });
                choose("Which problem?", list.collect(), Vec::new(), &[])?
                    .map(|at| ("explain", session.with("focus", found[at].number.to_string())))
            }
            "check" => goal()?.map(|goal| ("check", with_goal(session, goal))),
            "compare" => comparison(root, self.saved, last)?.map(|options| ("compare", options)),
            "limits" => match limits()? {
                Some(limits) => workload(root, true, last)?.map(|mut options| {
                    options.0.extend(limits.0);
                    ("check", options)
                }),
                None => None,
            },
            "noise" => workload(root, false, last)?.map(|options| ("check", options.with("noise", true))),
            "init" => workload(root, false, last)?.map(|options| ("init", options)),
            "report" => Some(("report", session)),
            "all" => Some(("report", Options::default().with("all", true))),
            "plan" => {
                let file = Options::default().with("plan", "fast-checks.json");
                self.run("check", &file.clone().with("dryRun", true));
                (confirm("Run these checks?", false, &[])? == Some(true)).then_some(("check", file))
            }
            "history" => {
                let past = engine::run(root, "history", &Options::default(), &|_| {})?.history.unwrap_or_default();
                let list = past.iter().map(|run| {
                    let short = run.id.get(run.id.len().saturating_sub(5)..).unwrap_or_default();
                    Item::new(shown(&run.command), format!("{} · {short}", words::age(&run.created)))
                });
                if let Some(at) = choose("Choose a run", list.collect(), Vec::new(), &[])? {
                    self.session = Some(past[at].id.clone());
                }
                None
            }
            "languages" => Some(("languages", Options::default())),
            _ => Some(("doctor", Options::default())),
        })
    }

    fn findings(&self) -> Option<Vec<findings::Finding>> {
        let session = Vault::open(self.root, None).ok()?.load(self.session.as_deref()).ok()?;
        let engine = Engine { vault: Vault::open(self.root, None).ok()?, progress: &|_| {} };
        Some(engine.findings(&session, &engine::read(&session).ok()?).ok()?.findings).filter(|found| !found.is_empty())
    }

    /// The first screen. Nothing means that the person wants to leave.
    fn home(&mut self) -> Result<Option<&'static str>> {
        let vault = Vault::open(self.root, None)?;
        let ids = vault.list().unwrap_or_default();
        self.saved = ids.len();
        if !self.session.as_ref().is_some_and(|id| ids.contains(id)) {
            self.session = ids.first().cloned();
        }
        let command = self.session.as_deref().and_then(|id| vault.load(Some(id)).ok());
        self.last = command.as_ref().and_then(|s| serde_json::from_value(s.request["argv"].clone()).ok());
        let command = command.and_then(|session| Some(shown(session.scan["command"].as_str()?)));
        let title = command.map_or("What would you like to do?".into(), |command| format!("Last run · {command}"));
        let top = self.findings().and_then(|found| found.into_iter().next());
        let top_hint = top.as_ref().map(|f| format!("{}  {}", percent_1(f.share), f.label));
        let more: Vec<Choice> = MORE.iter().copied().filter(|c| offered(c.0, self.root, self.saved)).collect();
        loop {
            let explain = top_hint.as_ref().map(|_| ("explain", "Explain a problem", ""));
            let mut main: Vec<Choice> =
                [Some(FIND), explain, Some(CHECK), Some(COMPARE)].into_iter().flatten().collect();
            main.retain(|choice| offered(choice.0, self.root, self.saved));
            main.extend([("more", "More", "Memory, limits, report and setup"), ("quit", "Quit", "")]);
            let mut list = items(&main);
            if let Some(at) = main.iter().position(|choice| choice.0 == "explain") {
                list[at].hint = top_hint.clone().unwrap_or_default();
            }
            let choice = match choose(&title, list, items(&more), &[])? {
                Some(at) => main.iter().chain(&more).nth(at).map(|choice| choice.0),
                None if confirm("Quit Fast Anything?", true, &[])? == Some(true) => return Ok(None),
                None => continue,
            };
            match choice {
                Some("quit") => return Ok(None),
                Some("more") => {
                    let mut list = more.clone();
                    list.push(("back", "Back", ""));
                    match pick("More", &list, &[])? {
                        Some("back") | None => continue,
                        chosen => return Ok(chosen),
                    }
                }
                chosen => return Ok(chosen),
            }
        }
    }

    /// What to do with an answer: go on, open the page, see everything. `false` leaves the program.
    fn after(&self, answer: &Answer, next: &mut Option<Action>) -> Result<bool> {
        let actions: Vec<&Action> = answer.next.iter().collect();
        let page = answer.files.iter().find(|(_, path)| path.ends_with(".html")).map(|(_, path)| path);
        let more = answer.found.is_some() || answer.check.is_some();
        let mut list: Vec<Item> = actions.iter().map(|action| Item::new(&action.title, "")).collect();
        let mut kinds: Vec<Choice> = Vec::new();
        if page.is_some() {
            kinds.push(("open", "Open it in the browser", ""));
        }
        if more {
            kinds.push(("details", "Show everything that was measured", ""));
        }
        if list.is_empty() && kinds.is_empty() {
            return Ok(true);
        }
        kinds.extend([("home", "Back to the menu", ""), ("quit", "Quit", "")]);
        list.extend(items(&kinds));
        loop {
            let Some(at) = choose("What next?", list.clone(), Vec::new(), &[])? else { return Ok(true) };
            if let Some(action) = actions.get(at) {
                *next = Some((*action).clone());
                return Ok(true);
            }
            match (kinds[at - actions.len()].0, page) {
                ("open", Some(path)) if open_page(path).is_err() => say(&format!("Open it by hand: {path}")),
                ("details", _) => println!("{}", cli::show(answer, &self.project, true, true).trim_end()),
                ("quit", _) => return Ok(false),
                ("home", _) => return Ok(true),
                _ => {}
            }
        }
    }
}

/// Hands a page that this program wrote to the system's own opener.
fn open_page(path: &str) -> std::io::Result<()> {
    let program = if cfg!(windows) {
        std::path::PathBuf::from(std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into()))
            .join("explorer.exe")
    } else {
        let name = if cfg!(target_os = "macos") { "open" } else { "xdg-open" };
        crate::paths::tool(name, &[]).ok_or(std::io::ErrorKind::NotFound)?
    };
    std::process::Command::new(program).arg(path).spawn().map(drop)
}

fn header(root: &Path, project: &str, saved: usize) {
    let path = crate::paths::short(&root.to_string_lossy());
    println!("{}", look().logo(project, Some(&path)).trim_end());
    let mut context: Vec<String> =
        [("fast.toml", "fast.toml"), ("fast-service.json", "HTTP service"), ("fast-leaks.json", "Memory check")]
            .iter()
            .filter(|(file, _)| root.join(file).exists())
            .map(|(_, name)| (*name).to_string())
            .collect();
    if saved > 0 {
        context.push(words::plural(saved, "saved run"));
    } else {
        context.push("Start with a command you run in this folder.".into());
    }
    println!("\n  {}\n", look().tone(Tone::Good, &clip(&context.join("  ·  "), width() - 4)));
}

/// Stays until the person leaves. Ctrl+C in a menu ends the program; during a job it stops the job.
pub fn open(folder: &Path) -> Result<i32> {
    let root = crate::paths::project(folder)?;
    let project = root.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
    let saved = Vault::open(&root, None).and_then(|vault| vault.list()).map_or(0, |ids| ids.len());
    header(&root, &project, saved);
    let mut menu = Menu { root: &root, project, session: None, saved, last: None };
    let mut next: Option<Action> = None;
    loop {
        let job = match next.take() {
            Some(action) => Ok(Some((action.command, action.options))),
            None => match menu.home()? {
                Some(choice) => menu.job(choice),
                None => return Ok(0),
            },
        };
        let (command, options) = match job {
            Ok(Some(job)) => job,
            Ok(None) => continue,
            Err(error) => {
                let problem = problems::read(&error, false);
                if problem.code == "cancelled" {
                    return Err(error);
                }
                println!("{}", cli::complain(&problem));
                continue;
            }
        };
        let Some(answer) = menu.run(command, &options) else { continue };
        if answer.session.is_some() {
            menu.session.clone_from(&answer.session);
        }
        if !menu.after(&answer, &mut next)? {
            return Ok(0);
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn every_command_and_its_folder_decide_what_is_offered() {
        let folder = tempfile::tempdir().unwrap();
        let keys =
            |saved| MORE.iter().map(|c| c.0).filter(|key| offered(key, folder.path(), saved)).collect::<Vec<_>>();
        assert!(!keys(0).contains(&"report") && keys(1).contains(&"report") && !keys(1).contains(&"service"));
        std::fs::write(folder.path().join("fast-service.json"), "{}").unwrap();
        assert!(keys(0).contains(&"service"));
    }

    #[test]
    fn scripts_of_a_project_become_commands_to_measure() {
        let folder = tempfile::tempdir().unwrap();
        let manifest = r#"{"name":"app","scripts":{"bench":"node b.js","start":"node s.js"}}"#;
        std::fs::write(folder.path().join("package.json"), manifest).unwrap();
        std::fs::write(folder.path().join("fast.toml"), "[[workload]]\nname = \"start\"\nrun = \"node s.js\"\n")
            .unwrap();
        let (works, other) = workloads(&project::inspect(folder.path()).unwrap(), true);
        let labels = |rows: &[(Item, Options)]| rows.iter().map(|(item, _)| item.label.clone()).collect::<Vec<_>>();
        assert_eq!(labels(&works), ["start", "bench"]);
        assert_eq!(labels(&other), ["app · start"]);
        assert_eq!(works[1].1.text("script"), Some("bench"));
    }
}
