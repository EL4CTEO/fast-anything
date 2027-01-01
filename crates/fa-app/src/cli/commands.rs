//! The commands: what each is for, the options it takes, and how it is used. The help, the checks and the
//! tools for agents read this table.

use crate::cli::options::{self, Options};
use crate::problems::Problem;

/// The four that do the work, which agents have as tools.
pub const TOOLS: &[&str] = &["find", "explain", "compare", "check"];

#[derive(Debug)]
pub struct Command {
    pub name: &'static str,
    /// One line for the list of commands.
    pub title: &'static str,
    pub about: &'static str,
    /// The keys of the options it takes.
    pub options: &'static [&'static str],
    pub usage: &'static [&'static str],
    pub examples: &'static [&'static str],
    /// Options of this command alone, and what they do.
    pub own: &'static [(&'static str, &'static str)],
    /// The same for an agent. Empty for a command that is no tool.
    pub agent: &'static str,
}

#[rustfmt::skip]
pub const COMMANDS: &[Command] = &[
    Command {
        name: "find",
        title: "Run a command in a private copy and list everything that makes it slow",
        about: "Slow computing, waits, locks, repeated reads and queries, slow start-up, memory and disk, with the most expensive first. Your files are never changed.",
        options: &[
            "argv", "script", "workspace", "workload", "noInfer", "test", "build", "scenario", "resources", "runs",
            "memory", "quick", "whole", "sizes", "leaks", "focus", "inputs", "resident", "timeout", "profileCommand",
        ],
        usage: &["find -- COMMAND ...", "find --script NAME", "find --scenario FILE"],
        examples: &[
            "find -- python main.py", "find --script bench", "find --resources -- node bench.mjs",
            "find --sizes 1000,2000,4000 -- node bench.mjs {n}", "find --leaks --focus app.py::handle --inputs cases.json",
        ],
        own: &[],
        agent: "Run a trusted command in a private copy and list what makes it slow, most expensive first: computing, waits, locks, repeated reads and queries, start-up, memory, disk. Each problem has its line, share, evidence, certainty and what to try. Give one of argv, script, workload or scenario. With none it lists what the project can run.",
    },
    Command {
        name: "explain",
        title: "Explain one problem: line, cause, who calls it, time lost and how sure it is",
        about: "",
        options: &["focus", "session"],
        usage: &["explain [NUMBER | PATH::FUNCTION]"],
        examples: &["explain", "explain 2", "explain src/store.py::load"],
        own: &[],
        agent: "All about one problem of the last fast_find: cause, callers, time lost, what to try and what must stay the same. Runs nothing.",
    },
    Command {
        name: "compare",
        title: "See what got slower between two runs or two versions, and find the commit",
        about: "Without options it compares the last two runs of find for the same command. With --base it runs both versions now.",
        options: &[
            "before", "after", "force", "base", "head", "findCommit", "steps", "goal", "slowdown", "growth", "argv",
            "script", "workspace", "workload", "noInfer", "test", "build", "scenario", "runs", "timeout",
        ],
        usage: &["compare [BEFORE AFTER]", "compare --base REVISION [-- COMMAND ...]", "compare --find-commit --base REVISION"],
        examples: &["compare", "compare --base main -- python main.py", "compare --find-commit --base v1.2.0 -- node bench.mjs"],
        own: &[],
        agent: "What got slower. Without arguments: the last two fast_find runs, function by function, running nothing. With base: run the command on that Git revision and on the current files. With findCommit and a base that was still fast: find the commit that slowed it.",
    },
    Command {
        name: "check",
        title: "After your edit: is it faster, and is the result still right?",
        about: "Compares your files as they are now with the version that find measured. The answer is faster, not faster or \"I cannot tell\".",
        options: &[
            "session", "goal", "gain", "slowdown", "runs", "budget", "maxTime", "maxMemory", "maxCpu", "maxGpu",
            "maxVram", "maxRead", "maxWrite", "plan", "only", "dryRun", "planHash", "noise", "noiseRounds", "argv",
            "script", "workspace", "workload", "noInfer", "scenario",
        ],
        usage: &["check", "check --max-memory 512MiB -- COMMAND ...", "check --plan [FILE]", "check --noise -- COMMAND ..."],
        examples: &["check", "check --goal memory", "check --plan --dry-run", "check --max-time 2s --max-memory 512MiB -- python main.py"],
        own: &[],
        agent: "After your edit: compare the files with the version fast_find measured. Says faster, not faster, slower or unknown, and whether the result is the same. Also: a command with limits such as maxMemory (does every run stay under?), plan (dryRun first), noise with a command (how small a change can be seen here).",
    },
    Command {
        name: "report",
        title: "Write a page with the results, to read offline or to share",
        about: "",
        options: &["session", "all", "profile"],
        usage: &["report", "report --all"],
        examples: &["report", "report --profile speedscope"],
        own: &[],
        agent: "",
    },
    Command { name: "history", title: "List the saved runs of this project", about: "", options: &[], usage: &["history"], examples: &[], own: &[], agent: "" },
    Command {
        name: "init",
        title: "Save the command to measure in fast.toml",
        about: "",
        options: &["argv", "script", "workspace", "workload", "noInfer", "test", "build"],
        usage: &["init -- COMMAND ...", "init --script NAME"],
        examples: &["init -- python main.py"],
        own: &[],
        agent: "",
    },
    Command {
        name: "languages",
        title: "Show what find can say for each language",
        about: "",
        options: &["language"],
        usage: &["languages [NAME]"],
        examples: &["languages", "languages go"],
        own: &[],
        agent: "",
    },
    Command { name: "doctor", title: "Check that everything needed is installed", about: "", options: &[], usage: &["doctor"], examples: &[], own: &[], agent: "" },
    Command {
        name: "mcp",
        title: "Connect an AI agent: the same four commands as tools",
        about: "",
        options: &[],
        usage: &["mcp --config json", "mcp"],
        examples: &["mcp --config json"],
        own: &[("--config json|toml", "Print the settings to paste in your agent.")],
        agent: "",
    },
    Command {
        name: "pr",
        title: "Measure a pull request with the rules in .github/fast-anything.json",
        about: "",
        options: &["base", "head", "dryRun"],
        usage: &["pr --base REVISION --head REVISION", "pr --github"],
        examples: &["pr --base main --head HEAD --dry-run"],
        own: &[
            ("--github", "Read the pull request from GitHub Actions."),
            ("--markdown", "Write the result as Markdown."),
        ],
        agent: "",
    },
];

pub fn find(name: &str) -> Option<&'static Command> {
    COMMANDS.iter().find(|command| command.name == name)
}

impl Command {
    /// Refuses, by its name, an option that belongs to another command.
    pub fn accept(&self, options: &Options) -> anyhow::Result<()> {
        match options.beyond(self.options) {
            None => Ok(()),
            Some(field) => Err(not_for(self.name, field)),
        }
    }
}

pub fn not_for(command: &str, field: &options::Field) -> anyhow::Error {
    Problem::input(format!("{command} does not take {}.", field.typed()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_option_belongs_to_a_command() {
        for command in COMMANDS {
            for key in command.options {
                assert!(options::find(key).is_some(), "{} takes the unknown {key}", command.name);
            }
            assert_eq!(command.agent.is_empty(), !TOOLS.contains(&command.name));
        }
        for field in options::FIELDS {
            assert!(COMMANDS.iter().any(|command| command.options.contains(&field.key)), "{}", field.key);
        }
    }

    #[test]
    fn an_option_of_another_command_is_refused_by_name() {
        let refused =
            |name: &str, options: Options| find(name).and_then(|c| c.accept(&options).err()).map(|e| e.to_string());
        assert_eq!(
            refused("explain", Options::default().with("runs", 5)).as_deref(),
            Some("explain does not take --runs.")
        );
        assert_eq!(
            refused("history", Options::default().with("argv", ["x"].as_slice())).as_deref(),
            Some("history does not take a command after --.")
        );
        assert_eq!(refused("find", Options::default().with("runs", 5)), None);
    }
}
