//! What went wrong, in one sentence, and what to do about it.

use std::fmt;

use crate::cli::options;
use crate::words::{closest, sentence};

const BUILD_HINT: &str =
    "Set build under [checks] in fast.toml, start the program that build writes, and run fast find again.";

/// A failure that knows its own code and hint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    pub code: &'static str,
    pub message: String,
    pub hint: String,
}

impl Problem {
    pub fn error(code: &'static str, message: impl Into<String>, hint: impl Into<String>) -> anyhow::Error {
        Problem { code, message: message.into(), hint: hint.into() }.into()
    }

    pub fn rebuild(message: &str) -> anyhow::Error {
        Problem::error("rebuild_required", message, BUILD_HINT)
    }

    /// An option or a command that cannot be used like this.
    pub fn input(message: impl Into<String>) -> anyhow::Error {
        Problem::error("invalid_input", message, "")
    }
}

impl fmt::Display for Problem {
    fn fmt(&self, out: &mut fmt::Formatter) -> fmt::Result {
        out.write_str(&self.message)
    }
}

impl std::error::Error for Problem {}

/// Commands of earlier versions, and what does the same now.
const RENAMED: &[(&str, &str)] = &[
    ("scan", "find"),
    ("inspect", "find"),
    ("resources", "find --resources"),
    ("leaks", "find --leaks"),
    ("scale", "find --sizes"),
    ("service", "find --scenario"),
    ("noise", "check --noise"),
    ("verify", "check"),
    ("context", "explain"),
    ("status", "explain"),
    ("guard", "compare --base"),
    ("investigate", "compare --find-commit"),
    ("studio", "report --all"),
];
const REMOVED: &[&str] = &["optimize", "go", "prepare", "apply", "undo", "diff", "size", "demo"];

pub fn unknown_command(name: &str) -> anyhow::Error {
    if let Some((_, now)) = RENAMED.iter().find(|(old, _)| *old == name) {
        return Problem::error("command_moved", format!("fast {name} is now fast {now}."), "");
    }
    if REMOVED.contains(&name) {
        let message = format!(
            "fast {name} was removed in 4.5.1. Fast Anything no longer edits code: fast find shows what is slow, you or your agent edit it, and fast check tells whether it worked."
        );
        return Problem::error("command_moved", message, "");
    }
    let hint = match closest(name, crate::cli::commands::COMMANDS.iter().map(|command| command.name)) {
        Some(meant) => format!("Did you mean fast {meant}?"),
        None => "Run fast --help to list the commands.".into(),
    };
    Problem::error("invalid_input", format!("Unknown command {name}."), hint)
}

/// Failures known by their words, most of them from the worker or from the program that was measured: the
/// words, the code and the hint. The first match wins.
const KNOWN: &[(&[&str], &str, &str)] = &[
    (&["stopped."], "cancelled", ""),
    (
        &["build failed."],
        "build_failed",
        "Run the build in the project folder and correct it. If the command is wrong, change build under [checks] in fast.toml.",
    ),
    (
        &["print a deterministic result", "declare output files or state", "declare outputs or state"],
        "missing_output",
        "Make the command print a stable result, such as a total or a checksum, or name its output files in fast.toml.",
    ),
    (&["check plan changed after review"], "check_plan_changed", "Read it again with fast check --plan --dry-run."),
    (&["check plan", "check id"], "check_plan_invalid", "Try it with fast check --plan --dry-run, which runs nothing."),
    (&["no session yet"], "session_missing", "Run fast find first, with the command to measure."),
    (&["no session", "session belongs"], "session_missing", "fast history lists the saved runs."),
    (&["git does not know the revision"], "revision_missing", ""),
    (
        &["no command to measure", "workspace package", "no script", "no workload", "unknown workload"],
        "workload_required",
        "fast find alone lists what it can measure. Or give a command, such as fast find -- node bench.mjs.",
    ),
    (&["no source files found"], "no_source", "Run it from the project folder that holds the code the command runs."),
    (
        &["a repository of its own, so the private copy"],
        "file_ignored",
        "Run Fast Anything in that repository, or measure a command that does not need it.",
    ),
    (
        &["exists in your project and was excluded"],
        "excluded_artifact",
        "Set build under [checks] in fast.toml, so the private copy can make it.",
    ),
    (
        &["but git ignores it"],
        "file_ignored",
        "Create it in the command you measure, or track it in Git if it holds nothing private.",
    ),
    (
        &["cannot find package", "cannot find module", "err_module_not_found", "cannot resolve", "modulenotfounderror"],
        "dependency_missing",
        "Install the dependencies and run the command once in the project.",
    ),
    (&["run find again"], "snapshot_changed", ""),
    (&["no problem"], "focus_missing", ""),
    (
        &["cannot find the program"],
        "program_missing",
        "Check the spelling and that the program is on PATH, or give its full path.",
    ),
    (&["compiler", "not found on path"], "tool_missing", "fast doctor shows which tools are installed."),
    (&["another measurement is running"], "busy", "Wait for it to finish."),
    (
        &["not inside a git repository"],
        "git_required",
        "Run it from a folder that Git tracks, with the commits you want to compare.",
    ),
];

/// These may be said by the measured program itself. The others are about this tool only.
const BY_PROGRAM: &[&str] = &["build_failed", "file_ignored", "dependency_missing", "excluded_artifact"];

/// A failure ready to show. `agent` is told about tools and fields, not about a command line.
pub fn read(error: &anyhow::Error, agent: bool) -> Problem {
    let text = |text: &str| if agent { for_agent(text) } else { text.to_string() };
    if let Some(problem) = error.downcast_ref::<Problem>() {
        return Problem { message: text(&bounded(&problem.message)), hint: text(&problem.hint), code: problem.code };
    }
    let raw = bounded(&crate::words::clean(&format!("{error:#}")));
    let message = match raw.strip_prefix("baseline build failed.") {
        Some(rest) => format!("The build failed: {}", rest.trim_start()),
        None => match raw.strip_prefix("baseline failed.") {
            Some(rest) => format!("The command failed: {}", rest.trim_start()),
            None => sentence(&raw),
        },
    };
    let printed = message.starts_with("The command failed");
    let lower = raw.to_lowercase();
    let known = KNOWN.iter().find(|(says, code, _)| {
        says.iter().any(|words| lower.contains(words)) && (!printed || BY_PROGRAM.contains(code))
    });
    let (code, hint) = known.map_or(("operation_failed", ""), |(_, code, hint)| (*code, *hint));
    // Windows does not look for `name.cmd` in the current folder when this variable is set.
    // Its shell then says `'name' is not recognized ...`, in the language of the computer.
    let not_found = raw.split_once(": ").is_some_and(|(_, said)| said.trim_start().starts_with(['\'', '"']));
    let hidden = cfg!(windows)
        && printed
        && known.is_none()
        && not_found
        && std::env::var_os("NoDefaultCurrentDirectoryInExePath").is_some();
    let hint = if hidden {
        "This Windows does not look for programs in the current folder. If the command runs a script by name, write .\\name.cmd, not name.cmd."
    } else {
        hint
    };
    // What a program printed stays as it is. Only this tool's own sentences name its commands.
    Problem { message: if printed { message } else { text(&message) }, hint: text(hint), code }
}

/// One failed command can print a line without end. The start and the end say the most.
fn bounded(text: &str) -> String {
    let count = text.chars().count();
    if count <= 4000 {
        return text.to_string();
    }
    let (start, end): (String, String) = (text.chars().take(1200).collect(), text.chars().skip(count - 2400).collect());
    format!("{start} … [{} characters left out] … {end}", count - 3600)
}

/// Says a sentence written for the command line in the words of an agent: tools and their fields.
pub fn for_agent(text: &str) -> String {
    let mut out = String::new();
    let mut words = text.split_inclusive(' ').peekable();
    while let Some(word) = words.next() {
        let bare = |word: &str| word.trim_end().trim_end_matches(['.', ',', ':', ')']).to_string();
        let tail = |word: &str| word[bare(word).len()..].to_string();
        if word == "fast "
            && let Some(next) = words.peek()
            && crate::cli::commands::TOOLS.contains(&bare(next).as_str())
        {
            out.push_str(&format!("fast_{}{}", bare(next), tail(next)));
            words.next();
        } else if let Some(field) = word.strip_prefix("--").and_then(|flag| options::by_flag(&bare(flag))) {
            out.push_str(&format!("{}{}", field.key, tail(word)));
        } else {
            out.push_str(word);
        }
    }
    out.replace("a command after --", "argv")
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::anyhow;

    #[test]
    fn failures_get_a_code_and_a_hint() {
        for (text, code, message) in [
            ("baseline build failed. exit 1", "build_failed", "The build failed: exit 1"),
            (
                "baseline failed. Error: Cannot find module 'x'",
                "dependency_missing",
                "The command failed: Error: Cannot find module 'x'",
            ),
            ("baseline failed. no session for you", "operation_failed", "The command failed: no session for you"),
            ("No session yet.", "session_missing", "No session yet."),
            ("cannot find the program nope", "program_missing", "Cannot find the program nope"),
            ("something else", "operation_failed", "Something else"),
        ] {
            let problem = read(&anyhow!("{text}"), false);
            assert_eq!((problem.code, problem.message.as_str()), (code, message));
        }
        assert!(unknown_command("optimize").to_string().contains("no longer edits code"));
        assert_eq!(unknown_command("guard").to_string(), "fast guard is now fast compare --base.");
    }

    #[test]
    fn an_agent_reads_about_tools_and_fields() {
        assert_eq!(
            for_agent("Run fast find first, or use more --runs. See --max-slowdown, and fast history."),
            "Run fast_find first, or use more runs. See slowdown, and fast history."
        );
        assert_eq!(for_agent("find does not take a command after --."), "find does not take argv.");
    }

    #[test]
    fn a_long_message_keeps_its_ends() {
        let text = read(&anyhow!("start{}end", "x".repeat(9000)), false).message;
        assert!(text.starts_with("Start") && text.ends_with("end") && text.chars().count() < 3700);
    }
}
