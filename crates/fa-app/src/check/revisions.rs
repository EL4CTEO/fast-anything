//! Versions of a project out of its Git history, each in a private copy of its own.
//!
//! The project's repository is only read: no fetch, no hook, no filter, no ref and no index of it changes.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use anyhow::{Result, bail, ensure};
use serde_json::Value;

use crate::problems::Problem;
use crate::store::vault::{check_out, private_dir, seal};
use crate::{
    git,
    store::{private, snapshot},
    words,
};

/// The files of a version and the Git objects that hold them.
pub type Files = BTreeMap<String, String>;

/// Git on the user's own repository, local objects only.
fn local<S: AsRef<str>>(root: &Path, args: &[S]) -> Result<String> {
    let done = git::command(root, args)?
        .env("GIT_ALLOW_PROTOCOL", "")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .run()?;
    if done.stderr.to_lowercase().contains("not a git repository") {
        bail!("This folder is not inside a Git repository. Comparing versions needs one: {}", root.display());
    }
    git::output(root, done)
}

pub fn is_commit(id: &str) -> bool {
    matches!(id.len(), 40 | 64) && id.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// The commit a branch, a tag or something like `HEAD~2` stands for.
pub fn commit(root: &Path, name: &str) -> Result<String> {
    let plain = |c: char| c.is_alphanumeric() || "_./+-~^".contains(c);
    let good = name.chars().all(plain) && name.starts_with(|c: char| c.is_alphanumeric() || c == '_');
    if !good || name.contains("..") || name.len() > 512 {
        return Err(Problem::input(format!(
            "{name} is not a Git revision. Use a branch, a tag, a commit or an ancestor such as HEAD~2."
        )));
    }
    let id = match local(root, &["rev-parse", "--verify", "--end-of-options", &format!("{name}^{{commit}}")]) {
        Err(error) if !format!("{error:#}").contains("not inside a Git repository") => {
            let hint = match name {
                "HEAD" => "Commit the version you want to compare with first.",
                _ => "Use a local branch, tag or commit.",
            };
            return Err(Problem::error("revision_missing", format!("Git does not know the revision {name}."), hint));
        }
        id => id?.trim().to_string(),
    };
    ensure!(is_commit(&id), "Git gave no commit for {name}.");
    Ok(id)
}

/// The commits from `base` to `tip`, oldest first, following first parents.
pub fn history(root: &Path, base: &str, tip: &str) -> Result<Vec<String>> {
    let list = local(root, &["rev-list", "--first-parent", "--max-count=10001", tip])?;
    let mut chain: Vec<String> = list.lines().take_while(|id| *id != base).map(String::from).collect();
    if chain.is_empty() || !list.lines().any(|id| id == base) {
        return Err(Problem::input(
            "--base must be an earlier commit in the history of the later version, within 10,000 commits.",
        ));
    }
    chain.push(base.into());
    chain.reverse();
    Ok(chain)
}

/// The files that differ between two commits, inside the project.
pub fn changed(root: &Path, from: &str, to: &str) -> Result<Vec<String>> {
    let args = [
        "diff",
        "--no-ext-diff",
        "--no-textconv",
        "--relative",
        "--name-only",
        "--no-renames",
        "-z",
        from,
        to,
        "--",
        ".",
    ];
    Ok(local(root, &args)?.split('\0').filter(|path| visible(path)).map(String::from).collect())
}

pub fn subject(root: &Path, commit: &str) -> Result<String> {
    let line = local(root, &["show", "--no-show-signature", "-s", "--format=%s", commit])?;
    Ok(words::clean(line.trim()).chars().take(180).collect())
}

/// A text file as `commit` has it, or nothing when it is not there.
pub fn text(root: &Path, commit: &str, path: &str, most: usize) -> Result<Option<String>> {
    let entry = local(root, &["ls-tree", "-z", "-l", commit, "--", path])?;
    let Some((facts, _)) = entry.split_once('\t') else { return Ok(None) };
    let facts: Vec<&str> = facts.split_whitespace().collect();
    let [mode, "blob", object, size] = facts[..] else { bail!("{path} must be a regular file.") };
    ensure!(mode.starts_with("100"), "{path} must be a regular file.");
    ensure!(size.parse::<usize>().is_ok_and(|size| size <= most), "{path} is larger than {most} bytes.");
    local(root, &["cat-file", "blob", object]).map(Some)
}

/// The lines of `file` that are different in `to`, as they are numbered there.
pub fn lines(root: &Path, from: &str, to: &str, file: &str) -> Result<Vec<(u32, u32)>> {
    let args = [
        "diff",
        "--no-ext-diff",
        "--no-textconv",
        "--no-color",
        "--no-renames",
        "--relative",
        "--unified=0",
        from,
        to,
        "--",
        file,
    ];
    let hunk = |line: &str| -> Option<(u32, u32)> {
        let place = line.strip_prefix("@@ -")?.split_once(" +")?.1.split(' ').next()?;
        let (start, count) = place.split_once(',').unwrap_or((place, "1"));
        let (start, count): (u32, u32) = (start.parse().ok()?, count.parse().ok()?);
        // What was only removed leaves a gap after line `start`.
        Some((start, if count == 0 { start + 1 } else { start + count - 1 }))
    };
    Ok(local(root, &args)?.lines().filter_map(hunk).collect())
}

/// The best common ancestor, when there is exactly one.
pub fn ancestor(root: &Path, a: &str, b: &str) -> Result<String> {
    let found = local(root, &["merge-base", "--all", a, b])?.trim().to_string();
    ensure!(is_commit(&found), "The two versions need one common ancestor. Fetch the full history.");
    Ok(found)
}

/// Whether `root` is the top folder of its repository.
pub fn is_top(root: &Path) -> Result<bool> {
    Ok(local(root, &["rev-parse", "--show-prefix"])?.trim().is_empty())
}

fn visible(path: &str) -> bool {
    !path.is_empty() && !path.split('/').any(private::is_private)
}

/// The files a private copy holds.
pub fn files(tree: &Path) -> Result<Files> {
    let listed = local(tree, &["ls-files", "--stage", "-z"])?;
    let row = |row: &str| {
        let (facts, path) = row.split_once('\t')?;
        Some((path.to_string(), facts.split(' ').nth(1)?.to_string()))
    };
    Ok(listed.split('\0').filter_map(row).filter(|(path, _)| visible(path)).collect())
}

/// Writes `commit` to the new folder `to`, as a repository of its own with one commit.
///
/// `now` is a private copy of the files as they are, to compare with. On Windows Git may have written
/// them with other line ends than it stores: where that is the only difference, both copies get the same
/// bytes, or every file would look edited.
pub fn copy(root: &Path, commit: &str, to: &Path, now: Option<(&Path, &Files)>) -> Result<Files> {
    let objects = local(root, &["rev-parse", "--path-format=absolute", "--git-path", "objects"])?;
    let mut sources = vec![objects.trim().to_string()];
    let mut files = Files::new();
    let mut index = String::new();
    for entry in local(root, &["ls-tree", "-r", "-z", commit, "--", "."])?.split('\0') {
        let Some((facts, path)) = entry.split_once('\t') else { continue };
        if !visible(path) {
            continue;
        }
        let facts: Vec<&str> = facts.split(' ').collect();
        let [mode @ ("100644" | "100755"), "blob", object] = facts[..] else {
            bail!("{path} is a link or a submodule. Choose a project folder without it.");
        };
        let mut object = object.to_string();
        if let Some((tree, current)) = now
            && let Some(other) = current.get(path).filter(|other| **other != object)
            && same_but_line_ends(root, tree, path, &object)
        {
            object.clone_from(other);
        }
        index.push_str(&format!("{mode} blob {object}\t{path}\0"));
        files.insert(path.to_string(), object);
    }
    ensure!(!files.is_empty(), "No source files found at {commit}");
    if let Some((tree, _)) = now {
        sources.push(tree.join(".git").join("objects").to_string_lossy().into_owned());
    }
    private_dir(to)?;
    let format = if commit.len() == 64 { "--object-format=sha256" } else { "--object-format=sha1" };
    git::run(to, &["init", "-q", "--template=", format, "-b", "comparison"])?;
    snapshot::configure(to)?;
    // The user's objects are read while the copy is put together. Then it stands on its own.
    let quoted: Vec<String> = sources.iter().map(|path| Value::from(path.as_str()).to_string()).collect();
    let borrowed = quoted.join(if cfg!(windows) { ";" } else { ":" });
    let run = |args: &[&str], input: Option<String>| -> Result<()> {
        let command = git::command(to, args)?.env("GIT_ALTERNATE_OBJECT_DIRECTORIES", &borrowed);
        let command = if let Some(input) = input { command.stdin_text(input) } else { command };
        git::output(to, command.run()?).map(drop)
    };
    run(&["update-index", "-z", "--index-info"], Some(index))?;
    run(&["commit", "--no-verify", "-qm", "Snapshot"], None)?;
    run(&["repack", "-aq"], None)?;
    check_out(to)?;
    seal(to)?;
    Ok(files)
}

fn same_but_line_ends(root: &Path, tree: &Path, path: &str, object: &str) -> bool {
    let Ok(text) = std::fs::read(tree.join(path)) else { return false };
    if text.len() > 8 << 20 || text.contains(&0) || !text.windows(2).any(|two| two == b"\r\n") {
        return false;
    }
    let Ok(text) = String::from_utf8(text) else { return false };
    let stored = git::command(root, &["cat-file", "blob", object]).and_then(|command| command.run());
    stored.is_ok_and(|stored| stored.success() && stored.stdout == text.replace("\r\n", "\n"))
}

const LOCKS: &[&str] = &[
    "package-lock.json",
    "npm-shrinkwrap.json",
    "yarn.lock",
    "pnpm-lock.yaml",
    "bun.lock",
    "bun.lockb",
    "deno.lock",
    "uv.lock",
    "poetry.lock",
    "pdm.lock",
    "pipfile.lock",
    "pylock.toml",
    "pipfile",
    "cargo.lock",
    "go.mod",
    "go.sum",
    "gemfile.lock",
    "composer.lock",
];
/// Manifests, and the parts of them that say what is installed.
const MANIFESTS: &[(&str, &[&str])] = &[
    (
        "package.json",
        &[
            "dependencies",
            "devDependencies",
            "peerDependencies",
            "optionalDependencies",
            "bundledDependencies",
            "bundleDependencies",
            "peerDependenciesMeta",
            "overrides",
            "resolutions",
            "workspaces",
            "packageManager",
            "pnpm",
        ],
    ),
    (
        "pyproject.toml",
        &[
            "project.dependencies",
            "project.optional-dependencies",
            "project.requires-python",
            "build-system.requires",
            "dependency-groups",
            "tool.poetry.dependencies",
            "tool.poetry.dev-dependencies",
            "tool.poetry.group",
            "tool.uv",
            "tool.pdm.dev-dependencies",
        ],
    ),
    (
        "cargo.toml",
        &["dependencies", "dev-dependencies", "build-dependencies", "workspace.dependencies", "target", "patch"],
    ),
];

fn is_lock(name: &str) -> bool {
    LOCKS.contains(&name)
        || ((name.starts_with("requirements") || name.starts_with("constraints")) && name.ends_with(".txt"))
}

fn file_name(path: &str) -> String {
    path.rsplit('/').next().unwrap_or(path).to_lowercase()
}

/// Whether a file says which packages are installed.
pub fn names_packages(path: &str) -> bool {
    let name = file_name(path);
    is_lock(&name) || MANIFESTS.iter().any(|(manifest, _)| *manifest == name)
}

/// Whether two versions ask for other packages. Both run with the ones that are installed now, so the
/// comparison would say nothing true about one of them.
pub fn other_packages(a: (&Path, &Files), b: (&Path, &Files)) -> bool {
    let paths: BTreeSet<&String> = a.1.keys().chain(b.1.keys()).collect();
    paths.into_iter().filter(|path| a.1.get(*path) != b.1.get(*path)).any(|path| {
        let name = file_name(path);
        if is_lock(&name) {
            return true;
        }
        let Some((_, parts)) = MANIFESTS.iter().find(|(manifest, _)| *manifest == name) else { return false };
        let read = |(tree, files): (&Path, &Files)| -> Result<Vec<Value>> {
            if !files.contains_key(path) {
                return Ok(vec![Value::Null; parts.len()]);
            }
            let text = std::fs::read_to_string(tree.join(path))?;
            let text = text.trim_start_matches('\u{feff}');
            let data: Value = if name.ends_with(".toml") { toml::from_str(text)? } else { serde_json::from_str(text)? };
            Ok(parts.iter().map(|part| part.split('.').fold(&data, |value, key| &value[key]).clone()).collect())
        };
        // One that cannot be read could ask for anything.
        !matches!((read(a), read(b)), (Ok(a), Ok(b)) if a == b)
    })
}

/// What a search between a fast and a slow commit came to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    /// Positions of the last fast commit and the first slow one.
    pub good: usize,
    pub bad: usize,
    /// The commit that gave no answer, which ends the search.
    pub stuck: Option<usize>,
}

/// Halves the way between the first commit, known to be fast, and the last, known to be slow. `slow` tells
/// about one position, or nothing when it cannot be told.
pub fn search(count: usize, mut steps: usize, mut slow: impl FnMut(usize) -> Result<Option<bool>>) -> Result<Found> {
    let mut found = Found { good: 0, bad: count.saturating_sub(1), stuck: None };
    while found.bad - found.good > 1 && steps > 0 {
        steps -= 1;
        let middle = usize::midpoint(found.good, found.bad);
        match slow(middle)? {
            Some(true) => found.bad = middle,
            Some(false) => found.good = middle,
            None => {
                found.stuck = Some(middle);
                break;
            }
        }
    }
    Ok(found)
}

/// A commit as people write it.
pub fn short(commit: &str) -> &str {
    commit.get(..12).filter(|_| is_commit(commit)).unwrap_or(commit)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn repository() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        git::run(dir.path(), &["init", "-q", "-b", "main"]).unwrap();
        dir
    }

    fn save(dir: &Path, files: &[(&str, &str)]) -> String {
        for (name, text) in files {
            std::fs::write(dir.join(name), text).unwrap();
        }
        git::run(dir, &["add", "-A"]).unwrap();
        git::run(dir, &["commit", "-qm", "A change"]).unwrap();
        commit(dir, "HEAD").unwrap()
    }

    #[test]
    fn a_version_is_copied_without_private_files() {
        let dir = repository();
        let first = save(dir.path(), &[("a.py", "one\ntwo\n"), (".env", "KEY=1\n")]);
        let second = save(dir.path(), &[("a.py", "one\n2\n")]);
        let out = tempfile::tempdir().unwrap();
        let files = copy(dir.path(), &first, &out.path().join("base"), None).unwrap();
        assert_eq!(files.keys().collect::<Vec<_>>(), ["a.py"]);
        assert_eq!(std::fs::read_to_string(out.path().join("base/a.py")).unwrap(), "one\ntwo\n");
        assert!(!out.path().join("base/.env").exists());
        assert_eq!(changed(dir.path(), &first, &second).unwrap(), ["a.py"]);
        assert_eq!(lines(dir.path(), &first, &second, "a.py").unwrap(), [(2, 2)]);
        assert_eq!(history(dir.path(), &first, &second).unwrap(), [first.clone(), second.clone()]);
        assert_eq!(text(dir.path(), &first, "a.py", 100).unwrap().unwrap(), "one\ntwo\n");
        assert!(text(dir.path(), &first, "b.py", 100).unwrap().is_none());
        assert!(commit(dir.path(), "nope").unwrap_err().to_string().contains("does not know"));
        assert!(commit(dir.path(), "--help").is_err());
        // The files as they are now, written by an editor of Windows.
        let now = out.path().join("now");
        copy(dir.path(), &first, &now, None).unwrap();
        std::fs::write(now.join("a.py"), "one\r\ntwo\r\n").unwrap();
        git::run(&now, &["commit", "-qam", "CRLF"]).unwrap();
        let current = super::files(&now).unwrap();
        assert_ne!(current, files);
        let same = copy(dir.path(), &first, &out.path().join("same"), Some((&now, &current))).unwrap();
        assert_eq!(same, current);
    }

    #[test]
    fn other_packages_are_seen_and_other_scripts_are_not() {
        let dir = tempfile::tempdir().unwrap();
        let version = |name: &str, text: &str| {
            let tree = dir.path().join(name);
            std::fs::create_dir(&tree).unwrap();
            std::fs::write(tree.join("package.json"), text).unwrap();
            (tree, Files::from([("package.json".to_string(), name.to_string())]))
        };
        let a = version("a", r#"{"dependencies":{"x":"1"}}"#);
        let b = version("b", r#"{"dependencies":{"x":"1"},"scripts":{"t":"x"}}"#);
        let c = version("c", r#"{"dependencies":{"x":"2"}}"#);
        assert!(!other_packages((&a.0, &a.1), (&b.0, &b.1)));
        assert!(other_packages((&a.0, &a.1), (&c.0, &c.1)));
    }

    #[test]
    fn a_search_halves_the_way() {
        let run = |first: usize, steps| {
            let mut asked = Vec::new();
            let found = search(9, steps, |at| {
                asked.push(at);
                Ok(Some(at >= first))
            });
            (found.unwrap(), asked)
        };
        assert_eq!(run(6, 9), (Found { good: 5, bad: 6, stuck: None }, vec![4, 6, 5]));
        assert_eq!(run(6, 1), (Found { good: 4, bad: 8, stuck: None }, vec![4]));
        let stuck = search(9, 9, |_| Ok(None)).unwrap();
        assert_eq!(stuck, Found { good: 0, bad: 8, stuck: Some(4) });
    }
}
