//! Git through its command line. Output is machine-readable (`-z`), the language and the prompts
//! are fixed, hooks and signing are off, and nothing touches the user's branch, index or working
//! files unless a function says so.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context, Result, bail};
use fa_core::Fault;
use fa_core::task::DiffStat;

mod sealed;
pub use sealed::{SEAL, Sealed, SealedFile};

use crate::fs::glob_match;
use crate::proc::{Command, Completed};

/// The identity of the commits fast-anything makes, so they work on a machine with no git setup.
const IDENTITY_NAME: &str = "fast-anything";
const IDENTITY_EMAIL: &str = "fast-anything@localhost";

/// The file in a checkout's git folder that holds its own ignore patterns, and the line after
/// which they start.
const EXCLUDE_FILE: &str = "fast-anything-exclude";
const EXCLUDE_MARKER: &str = "# fast-anything: patterns for this checkout only";

/// Where the snapshots of the working tree are kept alive: `refs/fast-anything/snapshots/<sha>`.
const SNAPSHOT_REF_PREFIX: &str = "refs/fast-anything/snapshots/";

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

/// Runs git in one folder with the settings every call shares.
#[derive(Debug, Clone)]
struct Runner {
    git: PathBuf,
    cwd: PathBuf,
    /// A file of ignore patterns that replaces the user's global one for these calls (see
    /// [`Tree::exclude_locally`]).
    excludes: Option<PathBuf>,
}

impl Runner {
    fn new(cwd: &Path) -> Result<Runner> {
        Ok(Runner { git: git_program()?, cwd: cwd.to_path_buf(), excludes: None })
    }

    fn command(&self, args: &[&str]) -> Command {
        // A folder that does not exist, so git finds no hooks to run.
        let no_hooks = std::env::temp_dir().join("fast-anything-no-hooks");
        let excludes = self
            .excludes
            .as_ref()
            .map(|file| format!("core.excludesFile={}", file.to_string_lossy().replace('\\', "/")));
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
            .args(excludes.iter().flat_map(|setting| ["-c", setting.as_str()]))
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

    /// Output of a git call, without the final newline.
    fn text(&self, args: &[&str]) -> Result<String> {
        Ok(self.ok(self.command(args))?.stdout.trim_end_matches(['\r', '\n']).to_string())
    }

    /// Output of a git call that prints NUL-separated items.
    fn list(&self, args: &[&str]) -> Result<Vec<String>> {
        Ok(self.ok(self.command(args))?.stdout.split('\0').filter(|p| !p.is_empty()).map(str::to_string).collect())
    }

    /// Whether a git call succeeds (exit code 0).
    fn succeeds(&self, args: &[&str]) -> Result<bool> {
        Ok(self.exec(self.command(args))?.success())
    }
}

/// A git repository, opened at its top folder.
#[derive(Debug, Clone)]
pub struct Repo {
    root: PathBuf,
    run: Runner,
}

impl Repo {
    /// Finds the repository that contains `start` (a folder or a file).
    ///
    /// Fault `not-a-git-repo` when there is none.
    pub fn discover(start: &Path) -> Result<Repo> {
        let not_a_repo = || {
            Fault::new("not-a-git-repo", format!("{} is not inside a git repository", start.display()))
                .hint("run  git init  and make a first commit")
        };
        let dir = if start.is_dir() { start } else { start.parent().unwrap_or(start) };
        if !dir.is_dir() {
            return Err(not_a_repo().into());
        }
        let run = Runner::new(dir)?;
        let done = run.exec(run.command(&["rev-parse", "--show-toplevel"]))?;
        if !done.success() {
            if done.stderr.contains("dubious ownership") {
                return Err(Fault::new(
                    "git-unsafe-folder",
                    format!("git does not trust the owner of {}", dir.display()),
                )
                .hint(format!("run  git config --global --add safe.directory \"{}\"", dir.display()))
                .into());
            }
            return Err(not_a_repo().into());
        }
        let root = PathBuf::from(done.stdout.trim_end_matches(['\r', '\n']));
        Ok(Repo { run: Runner { cwd: root.clone(), ..run }, root })
    }

    /// The top folder of the repository.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The commit that is checked out.
    ///
    /// Fault `no-commits` when the repository has none yet.
    pub fn head(&self) -> Result<String> {
        head_of(&self.run)
    }

    /// The branch that is checked out, or `None` on a detached HEAD.
    pub fn branch(&self) -> Result<Option<String>> {
        let done = self.run.exec(self.run.command(&["symbolic-ref", "--quiet", "--short", "HEAD"]))?;
        match done.end {
            crate::proc::End::Exited(0) => Ok(Some(done.stdout.trim().to_string())),
            crate::proc::End::Exited(1) => Ok(None),
            _ => bail!("could not read the current branch: {}", done.failure_summary(4)),
        }
    }

    /// Whether the working tree has changes: edits to tracked files, or new files that are not ignored.
    pub fn is_dirty(&self) -> Result<bool> {
        Ok(!self
            .run
            .ok(self.run.command(&["status", "--porcelain=v1", "-z", "--untracked-files=normal"]))?
            .stdout
            .is_empty())
    }

    /// A commit that holds the working tree as it is now (tracked changes and untracked files that
    /// are not ignored), made without touching the user's index, branch or files: the files go
    /// into a temporary index, whose tree becomes a commit on top of HEAD. The commit is kept
    /// alive under `refs/fast-anything/snapshots/<sha>`. A clean tree returns HEAD itself.
    pub fn snapshot(&self) -> Result<String> {
        let head = self.head()?;
        if !self.is_dirty()? {
            return Ok(head);
        }
        let git_dir = PathBuf::from(self.run.text(&["rev-parse", "--absolute-git-dir"])?);
        // The counter keeps two snapshots made in the same millisecond by this process apart.
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let temp = TempIndex(git_dir.join(format!(
            "fast-anything-snapshot-{}-{}-{}.index",
            std::process::id(),
            fa_core::now_ms(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        )));
        // Start from the real index when there is one: git then skips re-reading unchanged files.
        let real = self.run.text(&["rev-parse", "--git-path", "index"])?;
        let real = self.root.join(real);
        if real.is_file() {
            std::fs::copy(&real, &temp.0).with_context(|| format!("could not copy {}", real.display()))?;
        }
        let with_index = |args: &[&str]| self.run.command(args).env("GIT_INDEX_FILE", &temp.0);
        // Two snapshots that write the same object at the same moment can collide on Windows ("unable
        // to write file ...: Permission denied"). Writing objects can be asked again: the second time
        // the object is there, or the other writer is done.
        let writing = |args: &[&str]| {
            let mut tries = 0;
            loop {
                match self.run.ok(with_index(args)) {
                    Err(e) if tries < 5 && format!("{e:#}").contains("unable to write") => {
                        tries += 1;
                        std::thread::sleep(std::time::Duration::from_millis(40 * tries));
                    }
                    other => return other,
                }
            }
        };
        writing(&["add", "-A"])?;
        let tree = writing(&["write-tree"])?.stdout.trim().to_string();
        if tree == self.run.text(&["rev-parse", "--verify", "HEAD^{tree}"])? {
            return Ok(head);
        }
        let commit = writing(&[
            "-c",
            &format!("user.name={IDENTITY_NAME}"),
            "-c",
            &format!("user.email={IDENTITY_EMAIL}"),
            "commit-tree",
            &tree,
            "-p",
            &head,
            "-m",
            "fast-anything: snapshot of the working tree",
        ])?
        .stdout
        .trim()
        .to_string();
        self.run.text(&["update-ref", &format!("{SNAPSHOT_REF_PREFIX}{commit}"), &commit])?;
        Ok(commit)
    }

    /// Lets go of a snapshot made by [`Repo::snapshot`]: its ref is deleted, so git may collect
    /// the commit once nothing else uses it. A snapshot that has no ref (or that is HEAD itself,
    /// which a clean tree returns) is fine: nothing happens.
    pub fn snapshot_release(&self, sha: &str) -> Result<()> {
        let name = format!("{SNAPSHOT_REF_PREFIX}{sha}");
        if self.run.succeeds(&["show-ref", "--verify", "--quiet", &name])? {
            self.run.text(&["update-ref", "-d", &name])?;
        }
        Ok(())
    }

    /// Releases every snapshot made more than `older_than` ago and returns how many it released.
    pub fn snapshot_prune(&self, older_than: std::time::Duration) -> Result<usize> {
        let listing = self.run.text(&[
            "for-each-ref",
            "--format=%(refname) %(committerdate:unix)",
            SNAPSHOT_REF_PREFIX.trim_end_matches('/'),
        ])?;
        let now = fa_core::now_ms() / 1000;
        let mut released = 0;
        for line in listing.lines() {
            let Some((name, made)) = line.rsplit_once(' ') else { continue };
            let Ok(made) = made.parse::<u64>() else { continue };
            if now.saturating_sub(made) >= older_than.as_secs() {
                self.run.text(&["update-ref", "-d", name])?;
                released += 1;
            }
        }
        Ok(released)
    }

    /// Creates a new checkout of `commit` at `path` on a new branch `branch`.
    ///
    /// Fault `branch-exists` when the branch is already there. Parent folders are created.
    pub fn worktree_add(&self, path: &Path, commit: &str, branch: &str) -> Result<()> {
        if self.branch_exists(branch)? {
            return Err(Fault::new("branch-exists", format!("the branch {branch} already exists"))
                .hint(format!("pick another name, or remove it with  git branch -D {branch}"))
                .into());
        }
        let path = std::path::absolute(path).with_context(|| format!("could not resolve {}", path.display()))?;
        let taken = match std::fs::read_dir(&path) {
            Ok(mut entries) => entries.next().is_some(),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
            Err(_) => path.exists(),
        };
        if taken {
            return Err(Fault::new("folder-not-empty", format!("{} already exists and is not empty", path.display()))
                .hint("pick a folder that does not exist yet, or empty this one first")
                .into());
        }
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).with_context(|| format!("could not create {}", parent.display()))?;
        }
        let path_text = path.to_string_lossy();
        let added = self.run.ok(self.run.command(&["worktree", "add", "--quiet", "-b", branch, &path_text, commit]));
        if let Err(error) = added {
            // The branch did not exist before this call. Git may have made it before it failed.
            if self.branch_exists(branch).unwrap_or(false) {
                let _ = self.branch_delete(branch);
            }
            return Err(error);
        }
        Ok(())
    }

    /// Removes the checkout at `path` and forgets it. Works when the folder is already gone.
    ///
    /// Only a linked checkout of this repository is ever deleted: the main checkout, this
    /// repository's own top folder and any folder git does not list as a worktree are refused
    /// with Fault `not-a-worktree`, and nothing is touched. The folder is deleted by
    /// [`crate::fs::remove_dir_all`], which never follows a link into the folder it points to.
    pub fn worktree_remove(&self, path: &Path) -> Result<()> {
        let path = std::path::absolute(path).with_context(|| format!("could not resolve {}", path.display()))?;
        let wanted = path_key(&path);
        let listed = self.worktree_paths()?;
        let is_linked = listed.iter().skip(1).any(|listed| path_key(listed) == wanted);
        let is_ours = wanted == path_key(&self.root) || listed.first().is_some_and(|main| path_key(main) == wanted);
        let exists = std::fs::symlink_metadata(&path).is_ok();
        if is_ours || (!is_linked && exists) {
            return Err(Fault::new("not-a-worktree", format!("{} is not a checkout made for a try", path.display()))
                .hint("nothing was deleted. Pass the folder that  git worktree list  shows for the try")
                .into());
        }
        if is_linked {
            // Outside Windows `absolute` keeps a `..`, and a folder cannot be removed by a name
            // that ends inside itself: use the folder's real name there.
            let roundabout =
                path.components().any(|c| matches!(c, std::path::Component::ParentDir | std::path::Component::CurDir));
            let path = if roundabout { std::fs::canonicalize(&path).unwrap_or(path) } else { path };
            crate::fs::remove_dir_all(&path)?;
            let path_text = path.to_string_lossy();
            // The folder is gone, so this usually has nothing left to do; `prune` settles the rest.
            let _ = self.run.exec(self.run.command(&["worktree", "remove", "--force", "--force", &path_text]));
        }
        self.run.ok(self.run.command(&["worktree", "prune"]))?;
        Ok(())
    }

    /// The top folders of every worktree git knows, the main checkout first.
    fn worktree_paths(&self) -> Result<Vec<PathBuf>> {
        let mut done = self.run.exec(self.run.command(&["worktree", "list", "--porcelain", "-z"]))?;
        let mut separator = '\0';
        if !done.success() {
            // Git older than 2.36 has no -z.
            done = self.run.ok(self.run.command(&["worktree", "list", "--porcelain"]))?;
            separator = '\n';
        }
        Ok(done
            .stdout
            .split(separator)
            .filter_map(|line| line.trim_end_matches('\r').strip_prefix("worktree "))
            .map(PathBuf::from)
            .collect())
    }

    /// Deletes a branch, even when it is not merged.
    pub fn branch_delete(&self, name: &str) -> Result<()> {
        self.run.ok(self.run.command(&["branch", "-D", "--quiet", name]))?;
        Ok(())
    }

    /// Whether a local branch with this name exists.
    pub fn branch_exists(&self, name: &str) -> Result<bool> {
        self.run.succeeds(&["show-ref", "--verify", "--quiet", &format!("refs/heads/{name}")])
    }

    /// Every file git tracks, relative to the root, with forward slashes.
    pub fn tracked_files(&self) -> Result<Vec<String>> {
        self.run.list(&["ls-files", "-z"])
    }

    /// The patch from `base` to `head`, in a form `git apply` accepts (binary files included). The
    /// text is read as UTF-8 with bad bytes replaced, so use it for showing and storing; a file
    /// that is not UTF-8 text will not apply byte for byte from it.
    pub fn diff(&self, base: &str, head: &str) -> Result<String> {
        diff_of(&self.run, base, head)
    }

    /// How big the change from `base` to `head` is, and which files it touches.
    pub fn diff_stat(&self, base: &str, head: &str) -> Result<DiffStat> {
        diff_stat_of(&self.run, base, head)
    }

    /// Applies `commit` on top of the checked-out branch of this repository (the user's own
    /// checkout) and returns the new HEAD.
    ///
    /// Fault `dirty-tree` when the user has uncommitted changes to files the commit touches,
    /// `operation-in-progress` when a merge, rebase or cherry-pick is already underway, and
    /// `apply-conflict` when the change does not fit: the attempt is then cleanly aborted and
    /// the checkout is as it was.
    pub fn cherry_pick(&self, commit: &str) -> Result<String> {
        self.apply(Op::CherryPick, commit)
    }

    /// Undoes `commit` with a new commit on the checked-out branch and returns the new HEAD.
    /// The faults are those of [`Repo::cherry_pick`].
    pub fn revert(&self, commit: &str) -> Result<String> {
        self.apply(Op::Revert, commit)
    }

    fn apply(&self, op: Op, commit: &str) -> Result<String> {
        let sha = self
            .run
            .text(&["rev-parse", "--verify", "--quiet", &format!("{commit}^{{commit}}")])
            .with_context(|| format!("there is no commit {commit}"))?;
        self.head()?;
        self.ensure_no_operation()?;

        let parents =
            self.run.text(&["rev-list", "--parents", "-n", "1", &sha])?.split_whitespace().count().saturating_sub(1);
        // A merge commit is compared with its first parent, the one `-m 1` below applies it against.
        let touched = if parents > 1 {
            self.run.list(&["diff", "--name-only", "-z", "--no-renames", &format!("{sha}^1"), &sha, "--"])?
        } else {
            self.run.list(&[
                "diff-tree",
                "--no-commit-id",
                "--name-only",
                "-r",
                "-z",
                "--no-renames",
                "--root",
                &sha,
            ])?
        };
        let mut busy: Vec<String> = self.run.list(&["diff", "--name-only", "-z", "HEAD", "--"])?;
        busy.extend(self.run.list(&["ls-files", "-z", "--others", "--exclude-standard"])?);
        let busy: HashSet<&String> = busy.iter().collect();
        let clash: Vec<&String> = touched.iter().filter(|path| busy.contains(path)).collect();
        if !clash.is_empty() {
            return Err(dirty_tree(&clash));
        }

        let mut command = self.run.command(&[op.name(), "--no-edit"]);
        if parents > 1 {
            command = command.args(["-m", "1"]);
        }
        command = command.arg(&sha);
        if !self.run.succeeds(&["var", "GIT_COMMITTER_IDENT"])? || !self.run.succeeds(&["var", "GIT_AUTHOR_IDENT"])? {
            command = command
                .env("GIT_AUTHOR_NAME", IDENTITY_NAME)
                .env("GIT_AUTHOR_EMAIL", IDENTITY_EMAIL)
                .env("GIT_COMMITTER_NAME", IDENTITY_NAME)
                .env("GIT_COMMITTER_EMAIL", IDENTITY_EMAIL);
        }
        let done = self.run.exec(command)?;
        if done.success() {
            return self.head();
        }
        // It stopped. Find out why, and leave the checkout as it was.
        let conflicted = !self.run.list(&["diff", "--name-only", "--diff-filter=U", "-z"])?.is_empty();
        let started = self.operation_in_progress()?;
        if started {
            let _ = self.run.exec(self.run.command(&[op.name(), "--abort"]));
        }
        if conflicted {
            return Err(Fault::new(
                "apply-conflict",
                format!("the change does not fit your branch: the same lines were edited there ({})", op.verb()),
            )
            .hint(format!(
                "nothing was changed. Run fast-anything again from your current code, or try by hand with  git {} {}",
                op.name(),
                &sha[..sha.len().min(12)]
            ))
            .into());
        }
        if started {
            return Err(Fault::new("already-applied", "this change is already in your branch")
                .hint("there is nothing to apply")
                .into());
        }
        let said = done.failure_summary(6);
        if said.contains("overwritten") || said.contains("uncommitted") {
            return Err(Fault::new("dirty-tree", "you have uncommitted changes that this change would overwrite")
                .hint("commit or stash your changes, then try again")
                .into());
        }
        bail!("git {} failed: {said}", op.name())
    }

    /// Fault `operation-in-progress` when the user is in the middle of a merge, rebase, cherry-pick
    /// or revert: ours would mix with it, and aborting ours would abort theirs.
    fn ensure_no_operation(&self) -> Result<()> {
        if self.operation_in_progress()? {
            return Err(Fault::new(
                "operation-in-progress",
                "a merge, rebase, cherry-pick or revert is already in progress in your repository",
            )
            .hint("finish it or abort it first, then try again")
            .into());
        }
        Ok(())
    }

    fn operation_in_progress(&self) -> Result<bool> {
        let git_dir = PathBuf::from(self.run.text(&["rev-parse", "--absolute-git-dir"])?);
        Ok(["CHERRY_PICK_HEAD", "MERGE_HEAD", "REVERT_HEAD", "rebase-merge", "rebase-apply"]
            .iter()
            .any(|name| git_dir.join(name).exists()))
    }
}

/// A form of a folder path that two spellings of the same folder share: resolved when it exists,
/// forward slashes, no trailing slash, and lower case on Windows.
fn path_key(path: &Path) -> String {
    let resolved = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let text = resolved.to_string_lossy().replace('\\', "/");
    let text = text.strip_prefix("//?/").unwrap_or(&text).trim_end_matches('/');
    if cfg!(windows) { text.to_lowercase() } else { text.to_string() }
}

#[derive(Debug, Clone, Copy)]
enum Op {
    CherryPick,
    Revert,
}

impl Op {
    fn name(self) -> &'static str {
        match self {
            Op::CherryPick => "cherry-pick",
            Op::Revert => "revert",
        }
    }

    fn verb(self) -> &'static str {
        match self {
            Op::CherryPick => "applying it",
            Op::Revert => "undoing it",
        }
    }
}

fn dirty_tree(files: &[&String]) -> anyhow::Error {
    let shown: Vec<&str> = files.iter().take(3).map(|f| f.as_str()).collect();
    let more = files.len().saturating_sub(shown.len());
    let tail = if more > 0 { format!(" and {more} more") } else { String::new() };
    Fault::new(
        "dirty-tree",
        format!("you have uncommitted changes in files this change also touches: {}{tail}", shown.join(", ")),
    )
    .hint("commit or stash your changes, then try again")
    .into()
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

fn diff_of(run: &Runner, base: &str, head: &str) -> Result<String> {
    Ok(run
        .ok(run.command(&[
            "diff",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            "--binary",
            "--find-renames",
            base,
            head,
            "--",
        ]))?
        .stdout)
}

fn diff_stat_of(run: &Runner, base: &str, head: &str) -> Result<DiffStat> {
    let out =
        run.ok(run.command(&["diff", "--numstat", "-z", "--no-ext-diff", "--no-renames", base, head, "--"]))?.stdout;
    let mut stat = DiffStat::default();
    for entry in out.split('\0').filter(|e| !e.is_empty()) {
        let mut fields = entry.splitn(3, '\t');
        // Binary files report `-` for both counts.
        let added = fields.next().and_then(|n| n.parse::<u32>().ok()).unwrap_or(0);
        let removed = fields.next().and_then(|n| n.parse::<u32>().ok()).unwrap_or(0);
        let Some(path) = fields.next() else { continue };
        stat.files += 1;
        stat.insertions += added;
        stat.deletions += removed;
        stat.paths.push(path.to_string());
    }
    Ok(stat)
}

/// A temporary index file, deleted when it goes out of scope.
#[derive(Debug)]
struct TempIndex(PathBuf);

impl Drop for TempIndex {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
        let mut lock = self.0.clone().into_os_string();
        lock.push(".lock");
        let _ = std::fs::remove_file(lock);
    }
}

/// A checkout (a worktree, usually one made by [`Repo::worktree_add`]) where an agent works.
#[derive(Debug, Clone)]
pub struct Tree {
    path: PathBuf,
}

impl Tree {
    /// Opens the checkout whose top folder is `path`. Nothing is checked until a method runs.
    pub fn open(path: &Path) -> Tree {
        Tree { path: std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf()) }
    }

    /// The top folder of the checkout.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Git in this checkout, with this checkout's own ignore patterns in force.
    fn run(&self) -> Result<Runner> {
        let mut run = Runner::new(&self.path)?;
        if let Some(git_dir) = self.git_dir() {
            let file = git_dir.join(EXCLUDE_FILE);
            if file.is_file() {
                run.excludes = Some(file);
            }
        }
        Ok(run)
    }

    /// The folder where git keeps this checkout's own files: `.git` itself, or for a linked
    /// worktree the folder `.git` points to (which git deletes when the worktree is removed).
    fn git_dir(&self) -> Option<PathBuf> {
        let dot_git = self.path.join(".git");
        if dot_git.is_dir() {
            return Some(dot_git);
        }
        let text = std::fs::read_to_string(&dot_git).ok()?;
        let target = text.lines().find_map(|line| line.strip_prefix("gitdir:"))?.trim();
        Some(self.path.join(target))
    }

    /// The commit this checkout is on.
    pub fn head(&self) -> Result<String> {
        head_of(&self.run()?)
    }

    /// Every path that differs from `base_commit`: tracked files that changed or were deleted
    /// (committed or not) and new files that are not ignored. Relative, with forward slashes,
    /// sorted.
    pub fn changed_paths(&self, base_commit: &str) -> Result<Vec<String>> {
        let run = self.run()?;
        let mut paths = run.list(&["diff", "--name-only", "-z", "--no-renames", base_commit, "--"])?;
        paths.extend(run.list(&["ls-files", "-z", "--others", "--exclude-standard"])?);
        paths.sort();
        paths.dedup();
        Ok(paths)
    }

    /// Puts every changed path that matches one of `globs` back as it is in `base_commit`, and
    /// deletes it when the base has no such file. Returns the paths it dealt with, sorted.
    pub fn restore_paths(&self, base_commit: &str, globs: &[String]) -> Result<Vec<String>> {
        let matched: Vec<String> =
            self.changed_paths(base_commit)?.into_iter().filter(|p| globs.iter().any(|g| glob_match(g, p))).collect();
        if matched.is_empty() {
            return Ok(matched);
        }
        let run = self.run()?;
        let in_base: HashSet<String> =
            run.list(&["ls-tree", "-r", "-z", "--name-only", base_commit])?.into_iter().collect();
        let (restore, remove): (Vec<&String>, Vec<&String>) = matched.iter().partition(|p| in_base.contains(*p));

        if !remove.is_empty() {
            let names = remove.iter().map(|p| p.as_str()).collect::<Vec<_>>().join("\0");
            run.ok(run.command(&["update-index", "--force-remove", "-z", "--stdin"]).stdin_text(names))?;
            for path in &remove {
                let file = self.path.join(path);
                crate::fs::remove_dir_all(&file)?;
                self.remove_empty_parents(&file);
            }
        }
        if !restore.is_empty() {
            let names = restore.iter().map(|p| p.as_str()).collect::<Vec<_>>().join("\0");
            let source = format!("--source={base_commit}");
            let command = run
                .command(&[
                    "restore",
                    &source,
                    "--staged",
                    "--worktree",
                    "--pathspec-from-file=-",
                    "--pathspec-file-nul",
                ])
                .env("GIT_LITERAL_PATHSPECS", "1")
                .stdin_text(names);
            run.ok(command)?;
        }
        Ok(matched)
    }

    /// Removes the folders above a deleted file that have become empty, up to the checkout's top.
    fn remove_empty_parents(&self, file: &Path) {
        let mut dir = file.parent();
        while let Some(folder) = dir {
            if folder == self.path || !folder.starts_with(&self.path) || std::fs::remove_dir(folder).is_err() {
                break;
            }
            dir = folder.parent();
        }
    }

    /// Makes the git calls of this [`Tree`] ignore `pattern` (a `.gitignore` line) in this
    /// checkout only.
    ///
    /// The patterns are kept in a file in the checkout's own git folder, so they go away with the
    /// worktree. Nothing is written to the repository's shared `info/exclude`, to its config, or
    /// to the working files: the user's own checkout never sees the pattern. The file is used as
    /// `core.excludesFile` by [`Tree::changed_paths`], [`Tree::restore_paths`] and
    /// [`Tree::commit_all`], and starts with a copy of the user's global ignore file so that
    /// stays in force. Plain `git` run by hand in the checkout does not use it.
    pub fn exclude_locally(&self, pattern: &str) -> Result<()> {
        let pattern = pattern.trim();
        if pattern.is_empty() || pattern.contains(['\n', '\r']) {
            bail!("an ignore pattern must be one non-empty line");
        }
        let git_dir = self.git_dir().ok_or_else(|| anyhow::anyhow!("{} is not a git checkout", self.path.display()))?;
        let file = git_dir.join(EXCLUDE_FILE);
        // Two workers adding patterns at once must not lose each other's.
        let mut lock_name = file.clone().into_os_string();
        lock_name.push(".lock");
        let _lock = crate::fs::lock(Path::new(&lock_name))?;
        let mut patterns: Vec<String> = match std::fs::read_to_string(&file) {
            Ok(text) => text.lines().skip_while(|line| *line != EXCLUDE_MARKER).skip(1).map(str::to_string).collect(),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(error) => return Err(error).with_context(|| format!("could not read {}", file.display())),
        };
        if patterns.iter().any(|known| known == pattern) {
            return Ok(());
        }
        patterns.push(pattern.to_string());
        let mut text = self.global_excludes()?;
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str(EXCLUDE_MARKER);
        text.push('\n');
        for known in &patterns {
            text.push_str(known);
            text.push('\n');
        }
        crate::fs::write_atomic(&file, text.as_bytes())
    }

    /// What the user's global ignore file says (empty when there is none).
    fn global_excludes(&self) -> Result<String> {
        // A runner without this checkout's override, or git would answer with our own file.
        let plain = Runner::new(&self.path)?;
        let asked = plain.exec(plain.command(&["config", "--get", "--type=path", "core.excludesFile"]))?;
        let named = asked.stdout.trim();
        let file = if asked.success() && !named.is_empty() {
            PathBuf::from(named)
        } else {
            let config_home =
                std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()).map(PathBuf::from).or_else(|| {
                    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"))?;
                    Some(PathBuf::from(home).join(".config"))
                });
            match config_home {
                Some(dir) => dir.join("git").join("ignore"),
                None => return Ok(String::new()),
            }
        };
        match std::fs::read(&file) {
            Ok(bytes) => Ok(String::from_utf8_lossy(&bytes).into_owned()),
            Err(_) => Ok(String::new()),
        }
    }

    /// Commits every change except the paths matching `exclude` (they stay as they are in the
    /// working folder, unstaged). Returns the new commit, or `None` when there was nothing to
    /// commit. No hooks, no signing, and a fixed author, so it works on any machine.
    pub fn commit_all(&self, message: &str, exclude: &[String]) -> Result<Option<String>> {
        let run = self.run()?;
        run.ok(run.command(&["add", "-A"]))?;
        if !exclude.is_empty() {
            let staged = run.list(&["diff", "--cached", "--name-only", "-z", "--no-renames", "HEAD", "--"])?;
            let skip: Vec<&str> =
                staged.iter().filter(|p| exclude.iter().any(|g| glob_match(g, p))).map(String::as_str).collect();
            if !skip.is_empty() {
                run.ok(run
                    .command(&["reset", "-q", "HEAD", "--pathspec-from-file=-", "--pathspec-file-nul"])
                    .env("GIT_LITERAL_PATHSPECS", "1")
                    .stdin_text(skip.join("\0")))?;
            }
        }
        if run.succeeds(&["diff", "--cached", "--quiet", "HEAD", "--"])? {
            return Ok(None);
        }
        let command = run
            .command(&[
                "-c",
                &format!("user.name={IDENTITY_NAME}"),
                "-c",
                &format!("user.email={IDENTITY_EMAIL}"),
                "commit",
                "--quiet",
                "--no-verify",
                "--no-gpg-sign",
                "--no-post-rewrite",
                "-F",
                "-",
            ])
            .stdin_text(message.to_string());
        run.ok(command)?;
        Ok(Some(run.text(&["rev-parse", "--verify", "HEAD"])?))
    }

    /// The patch from `base` to `head`; see [`Repo::diff`] for what it can and cannot carry.
    pub fn diff(&self, base: &str, head: &str) -> Result<String> {
        diff_of(&self.run()?, base, head)
    }

    /// How big the change from `base` to `head` is, and which files it touches.
    pub fn diff_stat(&self, base: &str, head: &str) -> Result<DiffStat> {
        diff_stat_of(&self.run()?, base, head)
    }
}

#[cfg(test)]
mod tests;
