//! Where the private copies and the sessions of a project are kept.
//!
//! `<store>/v4/<project>/<session>/` holds `session.json`, `base/` (the project as it was measured) and
//! one folder for each trial. The store is `~/.fast-anything`, or `FAST_ANYTHING_HOME`.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context as _, Result, bail, ensure};
use fa_sys::fs::Stamp;
use regex::{Captures, Regex};

use crate::store::session::{self, Session};
use crate::{
    Progress, git, paths, sha256,
    store::{dependencies, snapshot},
};

#[derive(Debug)]
pub struct Vault {
    pub root: PathBuf,
    home: PathBuf,
    /// Why nothing can be saved for this folder.
    misplaced: Option<String>,
}

/// A private copy of the project as it is now.
#[derive(Debug, Clone)]
pub struct Taken {
    pub id: String,
    pub state: PathBuf,
    pub base: PathBuf,
    pub commit: String,
    pub tree: String,
    pub modules: Vec<String>,
}

/// What the project's files say now and the measured copy does not.
#[derive(Debug, Clone, Default)]
pub struct Changes {
    pub paths: Vec<String>,
    pub patch: String,
}

/// Creates a folder that only its owner can open.
pub fn private_dir(path: &Path) -> std::io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(path)
}

pub fn is_id(id: &str) -> bool {
    (1..=48).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn base36(mut number: u128) -> String {
    let mut digits = Vec::new();
    while number > 0 || digits.is_empty() {
        digits.push(b"0123456789abcdefghijklmnopqrstuvwxyz"[(number % 36) as usize]);
        number /= 36;
    }
    digits.iter().rev().map(|digit| char::from(*digit)).collect()
}

fn nonce() -> String {
    format!("{:010x}", fastrand::u64(..1 << 40))
}

impl Vault {
    /// `store` is another place than the usual one: a pull request review keeps nothing of the user's.
    pub fn open(cwd: &Path, store: Option<&Path>) -> Result<Vault> {
        let root = paths::project(cwd)?;
        let store = match store {
            Some(store) => store.to_path_buf(),
            None => match std::env::var_os("FAST_ANYTHING_HOME").filter(|value| !value.is_empty()) {
                Some(store) => PathBuf::from(store),
                None => std::env::home_dir().context("Cannot find your home folder.")?.join(".fast-anything"),
            },
        };
        let store = std::path::absolute(store)?;
        let home = store.join("v4").join(&sha256::hex(root.to_string_lossy().as_bytes())[..16]);
        let real = paths::spelled(&home);
        let misplaced = (real == root || paths::inside(&root, &real)).then(|| {
            format!(
                "Fast Anything keeps its saved data in {}, which is inside the folder you are in ({}). Run it from a project folder that does not contain that data, or set FAST_ANYTHING_HOME to a folder outside this one.",
                store.display(),
                root.display()
            )
        });
        Ok(Vault { root, home, misplaced })
    }

    /// The folder of this project in the store.
    pub fn home(&self) -> Result<&Path> {
        if let Some(reason) = &self.misplaced {
            bail!("{reason}");
        }
        Ok(&self.home)
    }

    pub fn dir(&self, id: &str) -> Result<PathBuf> {
        ensure!(is_id(id), "Use an ID as history shows it.");
        paths::safe(self.home()?, id)
    }

    /// The saved sessions, the latest first.
    pub fn list(&self) -> Result<Vec<String>> {
        let Ok(entries) = std::fs::read_dir(self.home()?) else { return Ok(Vec::new()) };
        let mut ids: Vec<String> = entries
            .filter_map(|entry| {
                let entry = entry.ok()?;
                let id = entry.file_name().into_string().ok()?;
                (is_id(&id) && session::file(&entry.path()).is_some()).then_some(id)
            })
            .collect();
        ids.sort_unstable_by(|a, b| b.cmp(a));
        Ok(ids)
    }

    /// A saved session, the latest one when no ID is given.
    pub fn load(&self, id: Option<&str>) -> Result<Session> {
        let id = match id {
            Some(id) => id.to_string(),
            None => self.list()?.into_iter().next().context("No session yet.")?,
        };
        let mut session =
            session::read(&self.dir(&id)?)?.with_context(|| format!("No session {id} in this project."))?;
        ensure!(session.id == id, "Session {id} is damaged. Run find again.");
        ensure!(
            session.root == self.root || paths::real(&session.root).is_ok_and(|root| root == self.root),
            "Session belongs to a different project"
        );
        session.root.clone_from(&self.root);
        Ok(session)
    }

    pub fn save(&self, session: &Session) -> Result<()> {
        session::save(&self.dir(&session.id)?, session)
    }

    /// Removes a copy that no session refers to. A folder with a session or a trial stays.
    pub fn discard(&self, id: &str) -> Result<()> {
        let dir = self.dir(id)?;
        let used =
            |name: &str| name.strip_prefix('a').is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()));
        let Ok(mut entries) = std::fs::read_dir(&dir) else { return Ok(()) };
        if session::file(&dir).is_some()
            || entries.any(|entry| entry.is_ok_and(|e| used(&e.file_name().to_string_lossy())))
        {
            return Ok(());
        }
        fa_sys::fs::remove_dir_all(&dir)
    }

    /// A new empty folder, whose name sorts after the ones before it.
    pub fn reserve(&self) -> Result<(String, PathBuf)> {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis();
        let id = format!("{}-{}", base36(now), nonce());
        let state = self.dir(&id)?;
        private_dir(self.home()?)?;
        std::fs::create_dir(&state).with_context(|| format!("Cannot create {}", state.display()))?;
        Ok((id, state))
    }

    /// Copies the project as it is now. A failed copy leaves nothing behind.
    pub fn snapshot(&self, progress: Progress) -> Result<Taken> {
        let (id, state) = self.reserve()?;
        self.fill(&id, &state, progress).inspect_err(|_| {
            // What went wrong matters more than a file that cannot be removed right now.
            let _ = self.discard(&id);
        })
    }

    fn fill(&self, id: &str, state: &Path, progress: Progress) -> Result<Taken> {
        let base = state.join("base");
        private_dir(&base)?;
        git::run(&base, &["init", "-q", "--template=", "-b", "baseline"])?;
        // The worker runs Git here with settings of its own: these two have to hold there as well.
        let config = base.join(".git").join("config");
        let mut settings = std::fs::read_to_string(&config)?;
        settings.push_str("\n[core]\n\tautocrlf = false\n\tlongpaths = true\n");
        std::fs::write(&config, settings)?;
        snapshot::configure(&base)?;
        let sources = snapshot::files(&self.root, &base, progress)?;
        ensure!(!sources.is_empty(), "No source files found in {}", self.root.display());
        snapshot::commit(&base, &sources, progress)?;
        progress("Creating the private copy");
        check_out(&base)?;
        let names = git::run(&base, &["rev-parse", "HEAD", "HEAD^{tree}"])?;
        let (commit, tree) = names.trim().split_once('\n').context("Git did not return a commit and a tree.")?;
        seal(&base)?;
        let files: Vec<String> = sources.into_iter().map(|source| source.path).collect();
        let modules = dependencies::folders(&self.root, &files);
        dependencies::mount(&self.root, &base, &modules)?;
        Ok(Taken {
            id: id.to_string(),
            commit: commit.trim().to_string(),
            tree: tree.trim().to_string(),
            state: state.to_path_buf(),
            modules,
            base,
        })
    }

    /// Makes another copy of what a session measured, in the new folder `name` of the session.
    pub fn copy(&self, session: &Session, name: &str) -> Result<PathBuf> {
        let state = self.dir(&session.id)?;
        let base = paths::safe(&state, "base")?;
        let to = paths::safe(&state, name)?;
        ensure!(!to.exists(), "Expected a new private copy");
        private_dir(&to)?;
        ensure!(share(&base, &to)? == session.commit, "The measured copy changed. Run find again.");
        snapshot::configure(&to)?;
        check_out(&to)?;
        seal(&to)?;
        let modules = match &session.modules {
            Some(modules) => modules.clone(),
            None => {
                let files = git::run(&to, &["ls-files", "-z"])?;
                dependencies::folders(&self.root, &files.split('\0').map(String::from).collect::<Vec<_>>())
            }
        };
        dependencies::mount(&self.root, &to, &modules)?;
        Ok(to)
    }

    /// The edit to check, whoever made it. What is staged in the project's own repository stays as it is.
    pub fn changes(&self, session: &Session) -> Result<Changes> {
        let state = self.dir(&session.id)?;
        let base = paths::safe(&state, "base")?;
        let index = state.join(format!("index-{}", nonce()));
        let tree = snapshot::files(&self.root, &base, &|_| {})
            .and_then(|sources| snapshot::tree(&self.root, &base, &index, &sources));
        let _ = std::fs::remove_file(&index);
        let tree = tree?;
        if tree == session.tree {
            return Ok(Changes::default());
        }
        let diff = |extra: &[&str]| {
            let mut args = vec![
                "diff",
                "--no-ext-diff",
                "--no-textconv",
                "--no-renames",
                "--no-color",
                "--src-prefix=a/",
                "--dst-prefix=b/",
                "--no-relative",
                &session.commit,
                &tree,
            ];
            args.extend(extra);
            git::run(&base, &args)
        };
        let paths = diff(&["--name-only", "-z"])?;
        Ok(Changes {
            paths: paths.split('\0').filter(|path| !path.is_empty()).map(String::from).collect(),
            patch: diff(&["--full-index", "--binary"])?,
        })
    }

    /// `text` with the files of the measured copy named as the files of the project: a failure of the
    /// project's own command names a folder nobody made. Trials keep their names; their files differ.
    pub fn own(&self, text: &str) -> String {
        own_paths(text, &self.root.to_string_lossy(), &self.home)
    }
}

/// Writes the files of the branch. Large projects can take minutes on Windows.
pub fn check_out(tree: &Path) -> Result<()> {
    let args = ["-c", "checkout.workers=8", "read-tree", "--reset", "-u", "HEAD"];
    let limit = Duration::from_secs(if cfg!(windows) { 600 } else { 120 });
    git::output(tree, git::command(tree, &args)?.timeout(limit).run()?).map(drop)
}

/// Makes `to` a repository that reads its objects from `base`, on the same commit, which it returns.
/// `git clone --shared` does this with five more processes.
fn share(base: &Path, to: &Path) -> Result<String> {
    let (from, to) = (base.join(".git"), to.join(".git"));
    let branch = Path::new("refs").join("heads").join("baseline");
    let commit =
        std::fs::read_to_string(from.join(&branch)).context("The measured copy is damaged. Run find again.")?;
    std::fs::create_dir_all(to.join("objects").join("info"))?;
    std::fs::create_dir_all(to.join("objects").join("pack"))?;
    std::fs::create_dir_all(to.join("refs").join("heads"))?;
    let objects = paths::slashes(&from.join("objects"));
    std::fs::write(to.join("objects").join("info").join("alternates"), objects + "\n")?;
    std::fs::copy(from.join("config"), to.join("config"))?;
    std::fs::write(to.join(&branch), &commit)?;
    std::fs::write(to.join("HEAD"), "ref: refs/heads/baseline\n")?;
    Ok(commit.trim().to_string())
}

/// Marks a copy as exactly what Git wrote, before anything of the project runs in it. The worker then
/// knows an untouched file by its times alone (`fa_sys::git::Sealed`).
pub fn seal(tree: &Path) -> Result<()> {
    let git = tree.join(".git");
    let mark = git.join(fa_sys::git::SEAL);
    let changed = |path: &Path| Stamp::of(path).map(|stamp| stamp.changed);
    // Git writes its index last. The clock of a file system goes in steps, and a mark with the same time
    // would vouch for nothing. Where the steps are whole seconds, the worker asks Git instead.
    let last = changed(&git.join("index"));
    for _ in 0..20 {
        let _ = std::fs::remove_file(&mark);
        std::fs::write(&mark, "")?;
        if changed(&mark) > last {
            break;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    Ok(())
}

fn own_paths(text: &str, root: &str, home: &Path) -> String {
    let home = home.to_string_lossy();
    let parts: Vec<String> = home.split(['/', '\\']).filter(|part| !part.is_empty()).map(regex::escape).collect();
    if parts.len() < 2 || !text.contains("base") {
        return text.to_string();
    }
    // The path can be written with either slash, or with doubled ones as inside a quoted string.
    let slash = r"(?:\\\\|\\|/)";
    let case = if cfg!(windows) { "(?i)" } else { "" };
    let lead = if cfg!(windows) { "" } else { "/" };
    let pattern = format!(r"{case}(?:file://)?{lead}/?{}(\\\\|\\|/)[a-z0-9-]{{1,48}}{slash}base\b", parts.join(slash));
    let Ok(copy) = Regex::new(&pattern) else { return text.to_string() };
    copy.replace_all(text, |found: &Captures| {
        // `base` has to be the whole name of the folder.
        let end = found.get(0).map_or(0, |whole| whole.end());
        if text[end..].starts_with(['.', '-']) {
            return found[0].to_string();
        }
        match &found[1] {
            "/" => root.replace('\\', "/"),
            r"\\" => root.replace('\\', r"\\"),
            _ => root.to_string(),
        }
    })
    .into_owned()
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn identifiers_sort_by_time() {
        assert_eq!(base36(0), "0");
        assert_eq!(base36(35), "z");
        assert_eq!(base36(36), "10");
        assert_eq!(nonce().len(), 10);
        assert!(is_id("mabc-0123456789") && !is_id("") && !is_id("../a") && !is_id("A"));
    }

    #[cfg(windows)]
    #[test]
    fn a_failure_names_the_file_of_the_project() {
        let home = Path::new(r"C:\Users\me\.fast-anything\v4\0123456789abcdef");
        let own = |text: &str| own_paths(text, r"D:\work\app", home);
        assert_eq!(
            own(r"at C:\Users\me\.fast-anything\v4\0123456789abcdef\ab-12\base\a.js:3"),
            r"at D:\work\app\a.js:3"
        );
        assert_eq!(own("file:///c:/users/me/.fast-anything/v4/0123456789abcdef/ab-12/base/a.js"), "D:/work/app/a.js");
        assert_eq!(
            own(r#""C:\\Users\\me\\.fast-anything\\v4\\0123456789abcdef\\ab-12\\base\\a.js""#),
            r#""D:\\work\\app\\a.js""#
        );
        let trial = r"C:\Users\me\.fast-anything\v4\0123456789abcdef\ab-12\a1\base2\a.js";
        assert_eq!(own(trial), trial);
    }
}
