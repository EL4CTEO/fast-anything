//! Failures meant for the person at the keyboard: each says what went wrong and what to do next.
//!
//! Library code returns `anyhow::Result`. When the cause is something the user can act on, the error
//! is (or wraps) a [`Fault`]; the CLI and the MCP server look for one with [`Fault::of`] and render
//! its message, hint and exit code. Anything else is a bug or an OS failure and exits with 1.

use serde::{Deserialize, Serialize};
use std::fmt;

/// The process exit codes of `fast-anything`. They are part of the public interface.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Exit {
    /// 0: done.
    Ok,
    /// 1: something broke (a tool is missing, a run crashed, an I/O error).
    #[default]
    Failure,
    /// 2: the command line or `fast.toml` is wrong.
    Usage,
    /// 3: it ran, and the answer is no (a proof failed, a budget was exceeded).
    Rejected,
}

impl Exit {
    pub const fn code(self) -> u8 {
        match self {
            Exit::Ok => 0,
            Exit::Failure => 1,
            Exit::Usage => 2,
            Exit::Rejected => 3,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Fault {
    /// Stable, kebab-case, machine-readable: `no-config`, `workload-failed`, `not-a-git-repo`.
    pub code: String,
    /// One or two plain sentences. No trailing period.
    pub message: String,
    /// The next thing to try, as a sentence or a command.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
    #[serde(default)]
    pub exit: Exit,
}

impl Fault {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Fault { code: code.into(), message: message.into(), hint: None, exit: Exit::Failure }
    }

    /// A mistake in the command line or the configuration (exit code 2).
    pub fn usage(code: impl Into<String>, message: impl Into<String>) -> Self {
        Fault { exit: Exit::Usage, ..Fault::new(code, message) }
    }

    /// The tool worked and the answer is no (exit code 3).
    pub fn rejected(code: impl Into<String>, message: impl Into<String>) -> Self {
        Fault { exit: Exit::Rejected, ..Fault::new(code, message) }
    }

    #[must_use]
    pub fn hint(mut self, hint: impl Into<String>) -> Self {
        self.hint = Some(hint.into());
        self
    }

    /// The fault an error carries, however much context was added on top of it.
    pub fn of(err: &anyhow::Error) -> Option<&Fault> {
        err.chain().find_map(|cause| cause.downcast_ref::<Fault>())
    }
}

impl fmt::Display for Fault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Fault {}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Context;

    #[test]
    fn a_fault_survives_added_context() {
        let err: anyhow::Error = Fault::usage("no-config", "no fast.toml here").hint("run  fast init").into();
        let err = Err::<(), _>(err).context("loading the project").unwrap_err();
        let fault = Fault::of(&err).expect("still there");
        assert_eq!((fault.code.as_str(), fault.exit.code()), ("no-config", 2));
        assert_eq!(fault.hint.as_deref(), Some("run  fast init"));
        assert!(Fault::of(&anyhow::anyhow!("plain")).is_none());
    }
}
