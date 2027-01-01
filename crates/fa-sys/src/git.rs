//! Git through its command line. Output is machine-readable (`-z`), the language and the prompts
//! are fixed, hooks and signing are off, and nothing touches the user's branch, index or working
//! files unless a function says so.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use anyhow::{Result, bail};
use fa_core::Fault;

mod sealed;
pub use sealed::{SEAL, Sealed, SealedFile};

use crate::proc::{Command, Completed};

/// The git program, found once.
fn git_program() -> Result<PathBuf> {
    static GIT: OnceLock<PathBuf> = OnceLock::new();
    if let Some(found) = GIT.get() {
        return Ok(found.clone());
    }
    let found = crate::proc::which("git").ok_or_else(|| {
        Fault::new("git-missing", "git is not installed, or not on your PATH")
            .hint("install git from https://git-scm.com and open a new terminal")
    })?;
    Ok(GIT.get_or_init(|| found).clone())
}

/// A git call in `cwd` with the settings every call here shares: no hooks, no signing, no prompts,
/// and nothing of the caller's environment that would point it at another repository.
pub fn command(cwd: &Path, args: &[&str]) -> Result<Command> {
    Ok(Runner::new(cwd)?.command(args))
}

/// Runs git in one folder with the settings every call shares.
#[derive(Debug, Clone)]
struct Runner {
    git: PathBuf,
    cwd: PathBuf,
}

impl Runner {
    fn new(cwd: &Path) -> Result<Runner> {
        Ok(Runner { git: git_program()?, cwd: cwd.to_path_buf() })
    }

    fn command(&self, args: &[&str]) -> Command {
        // A folder that does not exist, so git finds no hooks to run.
        let no_hooks = std::env::temp_dir().join("fast-anything-no-hooks");
        Command::new(&self.git, &self.cwd)
            .args([
                "-c",
                "core.quotepath=off",
                "-c",
                "core.longpaths=true",
                "-c",
                "gc.auto=0",
                "-c",
                "advice.detachedHead=false",
                "-c",
                "commit.gpgsign=false",
            ])
            .arg("-c")
            .arg(format!("core.hooksPath={}", no_hooks.display()))
            .args(args)
            // Variables that would point git at another repository than the folder we run in.
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env_remove("GIT_INDEX_FILE")
            .env_remove("GIT_COMMON_DIR")
            .env_remove("GIT_OBJECT_DIRECTORY")
            .env_remove("GIT_PREFIX")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("LC_ALL", "C")
            .env("GIT_OPTIONAL_LOCKS", "0")
            .env("GIT_EDITOR", "true")
            .keep_tail(usize::MAX)
    }

    /// Runs git and returns what happened, whatever the exit code.
    fn exec(&self, command: Command) -> Result<Completed> {
        command.run()
    }

    /// Runs git; a non-zero exit is an error that carries git's own words.
    fn ok(&self, command: Command) -> Result<Completed> {
        let done = self.exec(command)?;
        if done.success() {
            return Ok(done);
        }
        bail!("git failed: {}", done.failure_summary(8))
    }

    /// Output of a git call that prints NUL-separated items.
    fn list(&self, args: &[&str]) -> Result<Vec<String>> {
        Ok(self.ok(self.command(args))?.stdout.split('\0').filter(|p| !p.is_empty()).map(str::to_string).collect())
    }
}

fn head_of(run: &Runner) -> Result<String> {
    let done = run.exec(run.command(&["rev-parse", "--verify", "--quiet", "HEAD^{commit}"]))?;
    if done.success() {
        return Ok(done.stdout.trim().to_string());
    }
    Err(Fault::new("no-commits", "the repository has no commits yet")
        .hint("make a first commit:  git add -A  and  git commit -m start")
        .into())
}

/// A checkout of a repository.
#[derive(Debug, Clone)]
pub struct Tree {
    path: PathBuf,
}

impl Tree {
    /// Opens the checkout whose top folder is `path`. Nothing is checked until a method runs.
    pub fn open(path: &Path) -> Tree {
        Tree { path: std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf()) }
    }

    /// The commit this checkout is on.
    pub fn head(&self) -> Result<String> {
        head_of(&Runner::new(&self.path)?)
    }

    /// Every path that differs from `base_commit`: tracked files that changed or were deleted
    /// (committed or not) and new files that are not ignored. Relative, with forward slashes,
    /// sorted.
    pub fn changed_paths(&self, base_commit: &str) -> Result<Vec<String>> {
        let run = Runner::new(&self.path)?;
        let mut paths = run.list(&["diff", "--name-only", "-z", "--no-renames", base_commit, "--"])?;
        paths.extend(run.list(&["ls-files", "-z", "--others", "--exclude-standard"])?);
        paths.sort();
        paths.dedup();
        Ok(paths)
    }
}

#[cfg(test)]
mod tests;
