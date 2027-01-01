//! What keeps every run in a tree starting from the same place: tracked files put back as they were,
//! and what a run left behind found and told.

use super::*;

/// Git calls in the copy `tree`.
pub(super) fn git_in(tree: &Path) -> anyhow::Result<impl Fn(&[&str]) -> Command + use<>> {
    let base = fa_sys::git::command(tree, &[])?;
    Ok(move |args: &[&str]| base.clone().args(args))
}

/// Left in the git folder of a copy once its index is refreshed, and removed together with the copy.
pub(super) const REFRESHED: &str = "fast-anything-refreshed";

/// Lets git trust the file times of a fresh copy, once per copy.
///
/// Git compares times in whole seconds on most systems, so it reads every file written in the same
/// second as the index again, each time it is asked what changed. In a copy that is all of them. An
/// index written in a later second ends that, and git checks the bytes once more before writing it.
///
/// This only saves time, so a tree it cannot do this for is left to git as it was.
pub(super) fn refresh_index(tree: &Path, git: &impl Fn(&[&str]) -> Command) -> anyhow::Result<()> {
    let Some(folder) = git_folder(tree) else { return Ok(()) };
    let marker = folder.join(REFRESHED);
    if marker.exists() {
        return Ok(());
    }
    let Ok(written) = folder.join("index").metadata().and_then(|index| index.modified()) else {
        return Ok(());
    };
    let second = |time: SystemTime| time.duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default().as_secs();
    // In the same second, or with a time in the future, a new index would be no better.
    if second(written) >= second(SystemTime::now()) {
        return Ok(());
    }
    // A failure (a lock left behind by the program, say) is tried again before the next run.
    if git(&["update-index", "-q", "--refresh"]).run()?.success() {
        // Without the mark the index is only refreshed again.
        let _ = std::fs::write(marker, "");
    }
    Ok(())
}

/// The git folder of the checkout `tree` is in, found without starting git: a `.git` folder, or the
/// one a `.git` file names, as in a linked worktree.
pub(super) fn git_folder(tree: &Path) -> Option<PathBuf> {
    let (root, dot) = tree.ancestors().map(|dir| (dir, dir.join(".git"))).find(|(_, dot)| dot.exists())?;
    if dot.is_dir() {
        return Some(dot);
    }
    let named = std::fs::read_to_string(&dot).ok()?;
    Some(root.join(named.strip_prefix("gitdir: ")?.trim_end()))
}

/// Puts back every tracked file of `tree` (and below it) that differs from the tree's HEAD, in the
/// working folder and the index: the deleted ones, the staged ones, and the ones whose bytes were
/// rewritten with other line endings. When requested, returns the inventory
/// of untracked files *after* restoration. No Git jobs survive into timing.
///
/// The list comes from what git sees by file stat (`diff-files`) and by the index (`diff-index`),
/// not from `git diff`: that one reads files through the line-ending rules and says nothing when
/// only the line endings changed. A file that was only touched is put back too, which is harmless.
/// The byte code in the folder `bytecode` that came from a file that is put back goes with it.
pub(super) fn restore_tracked(
    tree: &Path,
    inventory: Option<&[String]>,
    bytecode: Option<&Path>,
    progress: &dyn Progress,
) -> anyhow::Result<Option<std::collections::BTreeSet<String>>> {
    if let Some(state) = indexed_state(tree) {
        let changes = tracked_changes(tree, &state);
        if changes.is_empty() && state.same_commit() {
            return Ok(inventory.and_then(|skip| untracked_files(tree, skip)));
        }
        // Even when the branch moved, Git needs to be told about rewrites hidden by the index.
        for change in changes {
            if let Change::Hidden(name) = change {
                reveal(tree, name)?;
            }
        }
    } else if let Some(sealed) = fa_sys::git::Sealed::of(tree) {
        // The first run in a private copy: Git need not check its own untouched checkout.
        if !sealed.complete {
            for name in &sealed.hidden {
                reveal(tree, name)?;
            }
        } else if let Some(state) = sealed_state(tree, sealed) {
            remember(tree, Some(state));
            return Ok(inventory.and_then(|skip| untracked_files(tree, skip)));
        }
    }
    forget_clean(tree);
    let git = git_in(tree)?;
    refresh_index(tree, &git)?;
    let mut names: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    let worktree = git(&["diff-files", "--name-only", "-z", "--no-renames", "--relative"]).spawn()?;
    let index = git(&["diff-index", "--cached", "--name-only", "-z", "--no-renames", "--relative", "HEAD"]).spawn()?;
    for query in [worktree, index] {
        let listed = query.wait();
        if !listed.success() {
            anyhow::bail!("git could not list the changed files in {}: {}", tree.display(), listed.failure_summary(6));
        }
        names.extend(listed.stdout.split('\0').filter(|n| !n.is_empty()).map(str::to_string));
    }
    if names.is_empty() {
        remember_clean(tree, &git);
        return Ok(inventory.and_then(|skip| untracked_files(tree, skip)));
    }
    let all: Vec<&str> = names.iter().map(String::as_str).collect();
    let restored =
        git(&["restore", "--source=HEAD", "--staged", "--worktree", "--pathspec-from-file=-", "--pathspec-file-nul"])
            .env("GIT_LITERAL_PATHSPECS", "1")
            .stdin_text(all.join("\0"))
            .run()?;
    if !restored.success() {
        anyhow::bail!("git could not put back the files in {}: {}", tree.display(), restored.failure_summary(6));
    }
    progress.detail(&format!("put back {} file(s) that git tracks", names.len()));
    if let Some(folder) = bytecode {
        bytecode::forget(folder, tree, &all);
    }
    // Recorded only when git now says that nothing differs. Without a record the seal of the copy would
    // be asked again before every run, and it can only say that these files are not the ones it knew.
    let clean = [
        &["diff-files", "--quiet", "--no-renames"][..],
        &["diff-index", "--quiet", "--cached", "--no-renames", "HEAD"][..],
    ];
    if clean.iter().all(|query| git(query).run().is_ok_and(|done| done.success())) {
        remember_clean(tree, &git);
    }
    Ok(inventory.and_then(|skip| untracked_files(tree, skip)))
}

// ---------------------------------------------------------------------------------- clean state

/// What a tree looked like the last time git confirmed that every tracked file matches HEAD.
///
/// Keeping the stamps here lets the next run in the same tree skip four git processes when nothing
/// moved: on Windows each of them costs more than a short workload's whole start-up. The stamp is
/// stricter than git's own test, which on Windows is the size and the modification time: a tool
/// that rewrites a file and puts its time back is seen here ([`Stamp`]) and pointed out to git.
#[derive(Debug)]
pub(super) struct CleanState {
    /// Only while the index and HEAD are unchanged can the recorded stamps reveal rewrites.
    pub(super) index: Stamp,
    pub(super) head: Stamp,
    /// HEAD may name a branch that moves without rewriting HEAD or the index.
    pub(super) reference: Option<HeadRef>,
    /// Every tracked file with its stamp, and its content hash when the stamp alone cannot be
    /// trusted ([`Stamp::exact`]).
    pub(super) tracked: std::collections::HashMap<String, (Stamp, Option<String>)>,
}

#[derive(Debug)]
pub(super) enum HeadRef {
    Detached,
    Branch(PathBuf, Stamp),
}

impl HeadRef {
    /// A direct commit or a loose branch pointing at one. Leave packed and indirect refs to Git.
    pub(super) fn read(tree: &Path) -> Option<Self> {
        let git = tree.join(".git");
        let is_id = |s: &str| matches!(s.len(), 40 | 64) && s.bytes().all(|b| b.is_ascii_hexdigit());
        let head = std::fs::read_to_string(git.join("HEAD")).ok()?;
        if is_id(head.trim_end()) {
            return Some(Self::Detached);
        }
        let name = head.trim_end().strip_prefix("ref: refs/heads/")?;
        if name.contains(['\\', ':']) || name.split('/').any(|part| matches!(part, "" | "." | "..")) {
            return None;
        }
        let path = git.join("refs/heads").join(name);
        let stamp = Stamp::of(&path).filter(|s| s.exact)?;
        is_id(std::fs::read_to_string(&path).ok()?.trim_end()).then_some(Self::Branch(path, stamp))
    }
}

impl CleanState {
    /// Called only after checking HEAD and the index. On a coarse clock ask Git again.
    pub(super) fn same_commit(&self) -> bool {
        self.head.exact
            && self.index.exact
            && match &self.reference {
                Some(HeadRef::Detached) => true,
                Some(HeadRef::Branch(path, stamp)) => Stamp::of(path) == Some(*stamp),
                None => false,
            }
    }
}

pub(super) fn clean_states() -> &'static std::sync::Mutex<std::collections::HashMap<PathBuf, std::sync::Arc<CleanState>>>
{
    static STATES: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<PathBuf, std::sync::Arc<CleanState>>>,
    > = std::sync::OnceLock::new();
    STATES.get_or_init(Default::default)
}

/// The state of a private copy that is still as Git made it (see [`fa_sys::git::Sealed`]).
pub(super) fn sealed_state(tree: &Path, sealed: fa_sys::git::Sealed) -> Option<CleanState> {
    Some(CleanState {
        index: Stamp::of(&tree.join(".git/index"))?,
        head: Stamp::of(&tree.join(".git/HEAD"))?,
        reference: Some(HeadRef::read(tree)?),
        tracked: sealed.files.into_iter().map(|(name, file)| (name, (file.stamp, None))).collect(),
    })
}

pub(super) fn remember(tree: &Path, state: Option<CleanState>) {
    if let Ok(mut states) = clean_states().lock() {
        match state {
            Some(state) => states.insert(tree.to_path_buf(), std::sync::Arc::new(state)),
            None => states.remove(tree),
        };
    }
}

/// Records `tree` as clean. Call only right after git said so or put back all it had listed. Failing to record is not an error:
/// the next run asks git again.
pub(super) fn remember_clean(tree: &Path, git: &dyn Fn(&[&str]) -> Command) {
    let recorded = (|| {
        let (index, head) = (Stamp::of(&tree.join(".git/index"))?, Stamp::of(&tree.join(".git/HEAD"))?);
        let reference = HeadRef::read(tree);
        let listed = git(&["ls-files", "-z"]).run().ok()?;
        if !listed.success() {
            return None;
        }
        let names: Vec<&str> = listed.stdout.split('\0').filter(|n| !n.is_empty()).collect();
        let tracked = names
            .into_par_iter()
            .map(|name| {
                let path = tree.join(name);
                // A tracked link, a submodule or a missing file: leave this tree to git.
                let at = Stamp::of(&path)?;
                let hash = if at.exact { None } else { Some(fa_sys::fs::hash_file(&path).ok()?) };
                Some((name.to_string(), (at, hash)))
            })
            .collect::<Option<_>>()?;
        // The index must not have moved while the files were read.
        (Stamp::of(&tree.join(".git/index"))? == index).then_some(CleanState { index, head, reference, tracked })
    })();
    remember(tree, recorded);
}

/// The recorded state of `tree` when the index and HEAD are still the ones it was recorded with.
pub(super) fn indexed_state(tree: &Path) -> Option<std::sync::Arc<CleanState>> {
    let state = clean_states().lock().ok()?.get(tree).cloned()?;
    (Stamp::of(&tree.join(".git/index")) == Some(state.index) && Stamp::of(&tree.join(".git/HEAD")) == Some(state.head))
        .then_some(state)
}

pub(super) fn recorded_state(tree: &Path) -> Option<std::sync::Arc<CleanState>> {
    indexed_state(tree).filter(|state| state.same_commit())
}

#[derive(Debug)]
pub(super) enum Change<'a> {
    CheckWithGit,
    Hidden(&'a str),
}

/// Check every tracked file once. A single change used to force a second, sequential scan for
/// rewrites that Git cannot see. Finish all reads before touching any timestamps.
pub(super) fn tracked_changes<'a>(tree: &Path, state: &'a CleanState) -> Vec<Change<'a>> {
    state
        .tracked
        .par_iter()
        .filter_map(|(name, (at, hash))| {
            let path = tree.join(name);
            match Stamp::of(&path) {
                Some(now) if now.hides_a_change_from(at) => Some(Change::Hidden(name)),
                Some(now) if now == *at => {
                    let expected = hash.as_ref()?;
                    match fa_sys::fs::hash_file(&path) {
                        Ok(actual) if &actual == expected => None,
                        Ok(_) => Some(Change::Hidden(name)),
                        Err(_) => Some(Change::CheckWithGit),
                    }
                }
                _ => Some(Change::CheckWithGit),
            }
        })
        .collect()
}

/// Makes git look at a file rewritten with the same size and modification second.
///
/// To git such a file is untouched: it is not listed as changed, and neither `restore` nor a
/// forced checkout writes it. Another modification time is enough for git to put it back.
pub(super) fn reveal(tree: &Path, name: &str) -> anyhow::Result<()> {
    if name.is_empty() || cfg!(windows) && name.contains(':') {
        anyhow::bail!("invalid tracked path: {name}");
    }
    let mut path = tree.to_path_buf();
    let mut parts = Path::new(name).components().peekable();
    while let Some(part) = parts.next() {
        let std::path::Component::Normal(part) = part else {
            anyhow::bail!("expected a tracked path inside the private copy: {name}");
        };
        path.push(part);
        if parts.peek().is_some() {
            let folder = path.symlink_metadata()?;
            anyhow::ensure!(folder.is_dir() && !folder.is_symlink(), "{name} is behind a link and cannot be put back");
        }
    }
    Stamp::reveal_to_git(&path)
        .map_err(|e| anyhow::anyhow!("{name} was rewritten by the command and cannot be put back: {e}"))
}

/// Stops trusting what was recorded for `tree`.
pub(super) fn forget_clean(tree: &Path) {
    remember(tree, None);
}

/// Every file of `tree` that git does not track and that is not under a link (the files of `skip`
/// are links), by path relative to the tree. `None` when git cannot say.
pub(super) fn untracked_files(tree: &Path, skip: &[String]) -> Option<std::collections::BTreeSet<String>> {
    let mut skipped: Vec<String> = skip.to_vec();
    skipped.push(".fast-task".to_string());
    let walk =
        |keep: &(dyn Fn(&str) -> bool + Sync)| outputs::walk_wide(tree, "", &skipped, keep).into_iter().collect();
    // The list git gave when it last confirmed the tree clean is still right while the index is.
    if let Some(state) = indexed_state(tree) {
        return Some(walk(&|rel| !state.tracked.contains_key(rel)));
    }
    let git = git_in(tree).ok()?;
    let listed = git(&["ls-files", "-z"]).run().ok()?;
    if !listed.success() {
        return None;
    }
    let tracked: std::collections::HashSet<&str> = listed.stdout.split('\0').filter(|n| !n.is_empty()).collect();
    Some(walk(&|rel| !tracked.contains(rel)))
}

/// Of `files` (relative to the tree), those that the ignore rules inside the tree cover. The user's
/// global ignore file is left out, so only what the project itself says counts. Empty when git
/// cannot say: an unknown file is then still told.
pub(super) fn ignored_by_project(tree: &Path, files: &[&String]) -> std::collections::BTreeSet<String> {
    let mut ignored = std::collections::BTreeSet::new();
    if files.is_empty() {
        return ignored;
    }
    let Ok(git) = git_in(tree) else { return ignored };
    let names: Vec<&str> = files.iter().map(|f| f.as_str()).collect();
    // exit code 1 only means "none of them"; whatever it prints is the answer
    if let Ok(listed) =
        git(&["-c", "core.excludesFile=", "check-ignore", "-z", "--stdin"]).stdin_text(names.join("\0")).run()
    {
        ignored.extend(listed.stdout.split('\0').filter(|n| !n.is_empty()).map(str::to_string));
    }
    ignored
}

/// Git ignore rules control source tracking, not which results matter. Only
/// exempt known scratch locations when the project also marks them as ignored.
/// In particular, results under out/, dist/ or build/ still need a declaration.
pub(super) fn scratch_file(rel: &str) -> bool {
    let path = format!("/{rel}");
    SCRATCH.iter().any(|part| path.contains(part))
        || (path.contains("/__pycache__/") && (path.ends_with(".pyc") || path.ends_with(".pyo")))
}

/// Folders where build tools and test runners keep files between runs.
pub(super) const SCRATCH: [&str; 17] = [
    "/.gradle/",
    "/build/tmp/",
    // What Gradle compiles on the way to a run: class files and its own bookkeeping.
    "/build/classes/",
    "/build/kotlin/",
    "/build/resources/",
    "/build/generated/",
    "/build/libs/",
    "/build/scripts/",
    "/build/install/",
    "/.kotlin/",
    "/.cache/",
    "/.pytest_cache/",
    "/.mypy_cache/",
    "/.ruff_cache/",
    "/.zig-cache/",
    // Cargo's build folder, whatever the profile or target triple.
    "/target/",
    // SwiftPM's build folder.
    "/.build/",
];

/// The names a program finds the system's temporary folder by.
pub(super) const TEMP_NAMES: [&str; 3] = ["TMPDIR", "TMP", "TEMP"];

/// The part of a scratch file's name that is the same in every run: the letters the first folder
/// (or the file) starts with. Python's `tmpab12cd` is only a `tmp`.
pub(super) fn stem_of(rel: &str) -> String {
    let first = rel.split('/').next().unwrap_or(rel);
    let letters: String = first.chars().take_while(|c| c.is_alphabetic()).collect();
    if letters.is_empty() || letters.starts_with("tmp") { "tmp".to_string() } else { letters }
}

/// The files in the cache folder of every linked `node_modules`. The rest of a linked folder is never
/// walked, but this one is where build tools keep what a later run reads back.
pub(super) fn linked_caches(tree: &Path, links: &[String]) -> std::collections::BTreeSet<String> {
    let mut files = std::collections::BTreeSet::new();
    for link in links.iter().filter(|l| l.rsplit('/').next() == Some("node_modules")) {
        let rel = format!("{link}/.cache");
        outputs::walk(&tree.join(&rel), &rel, &[], &mut |file| {
            files.insert(file.to_string());
        });
    }
    files
}

/// Which cache a scratch file belongs to: the known folder it is in and the first name below it.
pub(super) fn cache_of(rel: &str) -> Option<String> {
    let path = format!("/{rel}");
    let (at, part) = SCRATCH.iter().filter_map(|part| path.find(part).map(|at| (at, part))).min()?;
    let below = &path[at + part.len()..];
    Some(format!("{}{}", &path[1..at + part.len()], stem_of(below)))
}

/// Report new undeclared results, including those hidden from Git. These
/// files would otherwise persist unobserved between measurements.
pub(super) fn report_leftovers(
    tree: &Path,
    base: &str,
    workload: &Workload,
    skip: &[String],
    before: &std::collections::BTreeSet<String>,
    problems: &mut Vec<String>,
    kept: &mut std::collections::BTreeSet<String>,
) {
    let Some(after) = untracked_files(tree, skip) else { return };
    let declared: std::collections::BTreeSet<String> =
        outputs::find(tree, base, &workload.outputs, skip, &mut Vec::new()).files.into_iter().map(|f| f.rel).collect();
    let fresh: Vec<&String> = after.iter().filter(|f| !before.contains(*f) && !declared.contains(*f)).collect();
    let scratch: Vec<_> = fresh.iter().copied().filter(|f| scratch_file(f)).collect();
    let ignored = ignored_by_project(tree, &scratch);
    kept.extend(ignored.iter().filter_map(|f| cache_of(f)));
    let fresh: Vec<&String> = fresh.into_iter().filter(|f| !ignored.contains(*f)).collect();
    if fresh.is_empty() {
        return;
    }
    let shown: Vec<&str> = fresh.iter().take(5).map(|f| f.as_str()).collect();
    let more =
        if fresh.len() > shown.len() { format!(" and {} more", fresh.len() - shown.len()) } else { String::new() };
    problems.push(format!(
        "the workload left {} file(s) that git does not track and `outputs` does not list ({}{more}); \
         list result files in `outputs` in fast.toml, even when Git ignores them. Keep scratch files outside the checkout.",
        fresh.len(),
        shown.join(", ")
    ));
}
