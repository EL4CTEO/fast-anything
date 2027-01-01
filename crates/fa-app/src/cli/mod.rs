//! The command line: reads what was typed, runs it and shows the answer.

pub mod command;
pub mod commands;
pub mod console;
pub mod help;
pub mod menu;
pub mod options;

use std::io::{IsTerminal as _, Write as _};
use std::path::PathBuf;

use anyhow::{Result, bail};
use serde_json::{Value, json};

use crate::answer::Answer;
use crate::cli::command::line;
use crate::cli::options::{Kind, Options};
use crate::problems::{self, Problem};
use crate::show::page::Tone;
use crate::show::progress::{Spinner, job};
use crate::show::terminal::{Ink, draw, look, width};
use crate::{check::pull, engine, mcp, show::views};

/// What was typed, before it means anything.
#[derive(Debug, Default)]
struct Typed {
    words: Vec<String>,
    options: Options,
    cwd: Option<String>,
    config: Option<String>,
    json: bool,
    details: bool,
    help: bool,
    version: bool,
    github: bool,
    markdown: bool,
}

fn parse(args: &[String]) -> Result<Typed> {
    let split = args.iter().position(|arg| arg == "--");
    let (own, argv) = args.split_at(split.unwrap_or(args.len()));
    let mut typed = Typed::default();
    let mut rest = own.iter().peekable();
    while let Some(arg) = rest.next() {
        let Some(flag) = arg.strip_prefix('-').filter(|flag| !flag.is_empty()) else {
            typed.words.push(arg.clone());
            continue;
        };
        let flag = flag.strip_prefix('-').unwrap_or(match flag {
            "h" => "help",
            "v" => "version",
            _ => "",
        });
        let (name, value) = match flag.split_once('=') {
            Some((name, value)) => (name, Some(value.to_string())),
            None => (flag, None),
        };
        // A value that starts with a dash is written --name=VALUE, so a forgotten one is noticed.
        let mut need =
            |takes: String| match value.clone().or_else(|| rest.next_if(|next| !next.starts_with('-')).cloned()) {
                Some(value) => Ok(value),
                None => {
                    let hint = format!("A value that starts with - is written --{name}=VALUE.");
                    Err(Problem::error("invalid_input", format!("--{name} needs {takes}."), hint))
                }
            };
        let switch = match name {
            "json" => Some(&mut typed.json),
            "details" => Some(&mut typed.details),
            "help" => Some(&mut typed.help),
            "version" => Some(&mut typed.version),
            "github" => Some(&mut typed.github),
            "markdown" => Some(&mut typed.markdown),
            _ => None,
        };
        let field = options::by_flag(name);
        let takes_none = switch.is_some() || field.is_some_and(|field| matches!(field.kind, Kind::Flag));
        if takes_none && value.is_some() {
            return Err(Problem::input(format!("--{name} takes no value.")));
        }
        match (switch, name, field) {
            (Some(switch), ..) => *switch = true,
            (_, "cwd", _) => typed.cwd = Some(need("a folder".into())?),
            (_, "config", _) => typed.config = Some(need("json or toml".into())?),
            // Alone it means the usual file.
            (_, "plan", _) => {
                let file = value.or_else(|| rest.next_if(|next| !next.starts_with('-')).cloned());
                typed.options.set("plan", file.unwrap_or_else(|| "fast-checks.json".into()));
            }
            (.., Some(field)) if matches!(field.kind, Kind::Flag) => typed.options.set(field.key, true),
            (.., Some(field)) => {
                let text = need(field.takes())?;
                typed.options.set(field.key, field.parse(&text).map_err(|error| Problem::input(error.to_string()))?);
            }
            _ => {
                // With its -- gone, the options of the measured command look like unknown options of fast.
                let flags = options::FIELDS.iter().map(|field| field.flag).filter(|flag| !flag.is_empty());
                let flags: Vec<&str> = flags.chain(["json", "details", "help", "version", "cwd"]).collect();
                // --slowdown for --max-slowdown.
                let part = || {
                    flags
                        .iter()
                        .copied()
                        .find(|flag| name.len() > 3 && flag.split_once('-').is_some_and(|(_, end)| end == name))
                };
                let meant = crate::words::closest(name, flags.iter().copied()).or_else(part);
                let hint = if cfg!(windows) && split.is_none() && typed.words.len() > 1 {
                    "If it belongs to your command, write \"--\" first: PowerShell drops a bare --.".into()
                } else if let Some(meant) = meant {
                    format!("Did you mean --{meant}?")
                } else {
                    let command = typed.words.first().filter(|word| commands::find(word).is_some());
                    let command = command.map(|word| format!("{word} ")).unwrap_or_default();
                    format!("Run fast {command}--help to list the options.")
                };
                return Err(Problem::error("invalid_input", format!("Unknown option {arg}."), hint));
            }
        }
    }
    if let Some(argv) = argv.get(1..) {
        if argv.is_empty() {
            return Err(Problem::input("Add a program and its arguments after --."));
        }
        typed.options.set("argv", argv);
    }
    Ok(typed)
}

/// The words after the command, which mean something else for each of them.
fn place(command: &str, words: &[String], options: &mut Options) -> Result<()> {
    let mut put = |key: &str, word: &String| -> Result<()> {
        let Some(field) = options::find(key) else { bail!("Unknown option {key}.") };
        options.set(key, field.parse(word).map_err(|error| Problem::input(error.to_string()))?);
        Ok(())
    };
    match (command, words) {
        (_, []) => Ok(()),
        ("compare", [before]) => put("before", before),
        ("compare", [before, after]) => put("before", before).and_then(|()| put("after", after)),
        ("compare", _) => Err(Problem::input(
            "compare takes at most two saved runs, BEFORE and AFTER. Join the runs of one side with commas.",
        )),
        ("explain", [focus]) => put("focus", focus),
        ("languages", [name]) => put("language", name),
        ("explain" | "languages", _) => Err(Problem::input(format!("fast {command} takes at most one name."))),
        (_, words) => {
            let mut whole = vec!["fast".to_string(), command.to_string(), "--".into()];
            whole.extend_from_slice(words);
            let quotes = if cfg!(windows) { " PowerShell drops a bare --, so keep the quotes." } else { "" };
            Err(Problem::input(format!("Put -- before the command to measure: {}{quotes}", line(&whole))))
        }
    }
}

/// Runs a command with its moving lines.
pub fn invoke(root: &std::path::Path, command: &str, options: &Options, quiet: bool) -> Result<Answer> {
    let spinner = (!quiet).then(|| Spinner::start(job(command, options)));
    let progress = |message: &str| {
        if let Some(spinner) = &spinner {
            spinner.update(message);
        }
    };
    engine::run(root, command, options, &progress)
}

/// The answer for a person: `menu` when there is one that says what comes next.
pub fn show(answer: &Answer, project: &str, details: bool, menu: bool) -> String {
    draw(&views::page(answer, project, details, !menu), look(), width())
}

fn print(text: &str) {
    let mut out = std::io::stdout().lock();
    // A reader such as `head` may have gone away.
    let _ = writeln!(out, "{}", text.trim_end_matches('\n')).and_then(|()| out.flush());
}

fn start(args: &[String]) -> Result<i32> {
    let mut typed = parse(args)?;
    let mut words = std::mem::take(&mut typed.words);
    if typed.version {
        let version = env!("CARGO_PKG_VERSION");
        print(&if typed.json { json!({"version": version}).to_string() } else { version.into() });
        return Ok(0);
    }
    if typed.help || words.first().is_some_and(|word| word == "help") {
        words.retain(|word| word != "help");
        let topic = words.first().map(String::as_str);
        print(&if typed.json { help::data(topic)?.to_string() } else { help::text(topic)? });
        return Ok(0);
    }
    let folder = PathBuf::from(typed.cwd.as_deref().unwrap_or("."));
    if !folder.is_dir() {
        return Err(Problem::input(format!("There is no folder {}.", folder.display())));
    }
    // A command alone is the question this tool is for.
    let name = match words.is_empty() {
        false => words.remove(0),
        true if !typed.options.0.is_empty() => "find".into(),
        true if typed.json || !std::io::stdin().is_terminal() || !look().moves => {
            print(&if typed.json { help::data(None)?.to_string() } else { help::text(None)? });
            return Ok(0);
        }
        true => return crate::cli::console::open(&folder),
    };
    if typed.config.is_some() && name != "mcp" {
        return Err(Problem::input("Use --config with fast mcp only."));
    }
    if (typed.github || typed.markdown) && name != "pr" {
        return Err(Problem::input("Use --github or --markdown with fast pr."));
    }
    let Some(command) = commands::find(&name) else { return Err(problems::unknown_command(&name)) };
    place(command.name, &words, &mut typed.options)?;
    command.accept(&typed.options)?;
    if command.name == "mcp" {
        match &typed.config {
            Some(format) => print(&mcp::connection(&folder, format)?),
            None => mcp::serve(&crate::paths::project(&folder)?)?,
        }
        return Ok(0);
    }
    if typed.github {
        if !typed.options.0.is_empty() {
            return Err(Problem::input("--github takes the commits from the pull request. Remove the other options."));
        }
        typed.options = pull::from_github(&pull::event()?, |name| std::env::var(name).ok())?;
    }
    if typed.markdown && typed.json {
        return Err(Problem::input("Choose --markdown or --json."));
    }
    let mut answer = invoke(&folder, command.name, &typed.options, typed.json || typed.markdown)?;
    if typed.markdown {
        print(&views::page(&answer, "", typed.details, false).markdown());
    } else if typed.json {
        let mut out = answer.json(false);
        if let (true, Some(scan)) = (typed.details, &answer.scan) {
            out["scan"] = json!(scan);
        }
        print(&out.to_string());
    } else {
        let root = crate::paths::project(&folder)?;
        let here = std::env::current_dir().ok().and_then(|here| crate::paths::project(&here).ok());
        let elsewhere = (here.as_ref() != Some(&root)).then(|| root.to_string_lossy().into_owned());
        let latest = crate::store::vault::Vault::open(&root, None).and_then(|vault| vault.list()).unwrap_or_default();
        for action in &mut answer.next {
            // Every command uses the latest run by itself, so its ID only makes the line longer.
            if action.options.0.get("session").and_then(Value::as_str) == latest.first().map(String::as_str) {
                action.options = action.options.without(&["session"]);
            }
            action.folder.clone_from(&elsewhere);
        }
        let project = root.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
        print(&show(&answer, &project, typed.details, false));
    }
    Ok(answer.exit_code())
}

/// Shows what went wrong.
pub fn complain(problem: &Problem) -> String {
    let look = look();
    let mut out = format!("\n  {} {}\n", look.paint(Ink::Brand, "×"), problem.message.replace('\n', "\n    "));
    if !problem.hint.is_empty() {
        out.push_str(&format!("    {}\n", look.tone(Tone::Quiet, &problem.hint)));
    }
    out
}

/// Runs the program with these arguments. The number is its exit code.
pub fn run(args: &[String]) -> i32 {
    fa_sys::term::stop_on_ctrl_c();
    match start(args) {
        Ok(code) => code,
        Err(error) => {
            let problem = problems::read(&error, false);
            let own = args.iter().take_while(|arg| *arg != "--");
            if own.into_iter().any(|arg| arg == "--json") {
                let error = json!({"message": problem.message, "code": problem.code, "hint": problem.hint});
                print(&json!({"schema": 2, "outcome": "error", "error": error}).to_string());
            } else {
                eprintln!("{}", complain(&problem));
            }
            if problem.code == "cancelled" { 130 } else { 1 }
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn typed(line: &str) -> Result<Typed> {
        parse(&line.split(' ').map(String::from).collect::<Vec<_>>())
    }

    #[test]
    fn options_are_read_wherever_they_are() {
        let read = typed("find --runs 5 --resources --json --max-memory=1GB -- node --runs x").unwrap();
        assert_eq!(read.words, ["find"]);
        assert!(read.json);
        assert_eq!(
            Value::Object(read.options.0),
            json!({"runs": 5, "resources": true, "maxMemory": "1GB", "argv": ["node", "--runs", "x"]})
        );
        assert_eq!(typed("check --plan --dry-run").unwrap().options.text("plan"), Some("fast-checks.json"));
        assert_eq!(typed("check --plan other.json").unwrap().options.text("plan"), Some("other.json"));
    }

    #[test]
    fn mistakes_are_named() {
        for (line, says) in [
            ("find --runs", "--runs needs a whole number from 3 to 100."),
            ("find --runs --json", "--runs needs a whole number from 3 to 100."),
            ("find --runs 2", "--runs must be a whole number from 3 to 100."),
            ("find --json=1", "--json takes no value."),
            ("find --nope", "Unknown option --nope."),
            ("find -x", "Unknown option -x."),
            ("find --", "Add a program and its arguments after --."),
        ] {
            assert_eq!(typed(line).unwrap_err().to_string(), says);
        }
        let mut options = Options::default();
        let refused = place("find", &["node".into(), "a.js".into()], &mut options).unwrap_err().to_string();
        assert!(refused.starts_with("Put -- before the command to measure: fast find "), "{refused}");
    }
}
