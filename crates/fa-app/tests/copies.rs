//! Private copies of real folders: what goes in, what stays out, and what an edit looks like.
#![allow(clippy::unwrap_used)]

use std::path::{Path, PathBuf};
use std::process::Command;

use fa_app::store::session::Session;
use fa_app::store::vault::{Taken, Vault};
use serde_json::json;

struct Project {
    _dir: tempfile::TempDir,
    root: PathBuf,
    vault: Vault,
}

fn write(root: &Path, path: &str, text: &str) {
    let path = root.join(path);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

fn git(root: &Path, args: &[&str]) {
    let identity = ["-c", "user.name=t", "-c", "user.email=t@t.invalid", "-c", "core.autocrlf=false"];
    assert!(Command::new("git").args(identity).args(args).current_dir(root).output().unwrap().status.success());
}

impl Project {
    fn new(files: &[(&str, &str)], repository: bool) -> Project {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("my project");
        std::fs::create_dir(&root).unwrap();
        for (path, text) in files {
            write(&root, path, text);
        }
        if repository {
            git(&root, &["init", "-q"]);
            git(&root, &["add", "-A"]);
            git(&root, &["commit", "-qm", "first"]);
        }
        let vault = Vault::open(&root, Some(&dir.path().join("store"))).unwrap();
        Project { _dir: dir, root, vault }
    }

    fn take(&self) -> Taken {
        self.vault.snapshot(&|_| {}).unwrap()
    }

    fn session(&self, taken: &Taken) -> Session {
        let session = Session {
            engine: None,
            id: taken.id.clone(),
            root: self.vault.root.clone(),
            created: "2026-01-01T00:00:00Z".into(),
            commit: taken.commit.clone(),
            tree: taken.tree.clone(),
            modules: Some(taken.modules.clone()),
            request: json!({}),
            execution: None,
            scan: json!({}),
            attempts: vec![],
        };
        self.vault.save(&session).unwrap();
        session
    }
}

fn text(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap()
}

#[test]
fn a_copy_holds_the_files_as_they_are_now() {
    for repository in [true, false] {
        let project = Project::new(
            &[
                ("a.py", "one\r\ntwo\n"),
                ("dir/ünï code.py", "x"),
                ("empty", ""),
                (".gitignore", "secret.txt\nout/\n"),
                ("secret.txt", "s"),
                ("out/x", "x"),
                (".env", "KEY=1"),
                ("deep/.env.local", "KEY=1"),
                ("deep/server.pem", "k"),
            ],
            repository,
        );
        write(&project.root, "new.py", "not in git yet");
        write(&project.root, "__pycache__/a.pyc", "written by a run");
        let taken = project.take();
        assert_eq!(text(&taken.base.join("a.py")), "one\r\ntwo\n");
        assert_eq!(text(&taken.base.join("dir/ünï code.py")), "x");
        assert_eq!(text(&taken.base.join("empty")), "");
        assert_eq!(text(&taken.base.join("new.py")), "not in git yet");
        for left in ["secret.txt", "out", ".env", "deep", "__pycache__"] {
            assert!(!taken.base.join(left).exists(), "{left} repository={repository}");
        }
    }
}

#[test]
fn deleted_files_and_files_that_became_folders_are_no_problem() {
    let project = Project::new(&[("gone.py", "x"), ("a", "file"), ("dir/b.py", "b"), ("keep.py", "k")], true);
    std::fs::remove_file(project.root.join("gone.py")).unwrap();
    std::fs::remove_file(project.root.join("a")).unwrap();
    write(&project.root, "a/inner.py", "now a folder");
    std::fs::remove_dir_all(project.root.join("dir")).unwrap();
    write(&project.root, "dir", "now a file");
    let taken = project.take();
    assert!(!taken.base.join("gone.py").exists());
    assert_eq!(text(&taken.base.join("a/inner.py")), "now a folder");
    assert_eq!(text(&taken.base.join("dir")), "now a file");
    // The same files again are no change.
    let session = project.session(&taken);
    assert!(project.vault.changes(&session).unwrap().paths.is_empty());
}

#[test]
fn an_edit_is_found_and_nothing_is_staged_in_the_project() {
    for repository in [true, false] {
        let project = Project::new(&[("a.py", "one\n"), ("b.py", "b\n"), ("c.py", "c\n")], repository);
        let taken = project.take();
        let session = project.session(&taken);
        write(&project.root, "a.py", "two\n");
        write(&project.root, "new/n.py", "n\n");
        std::fs::remove_file(project.root.join("b.py")).unwrap();
        let changes = project.vault.changes(&session).unwrap();
        assert_eq!(changes.paths, ["a.py", "b.py", "new/n.py"]);
        assert!(changes.patch.contains("-one\n+two\n"));
        if repository {
            let staged =
                Command::new("git").args(["diff", "--cached", "--name-only"]).current_dir(&project.root).output();
            assert!(staged.unwrap().stdout.is_empty());
        }
        // A trial starts from what was measured, not from the files as they are now.
        let trial = project.vault.copy(&session, "a1").unwrap();
        assert_eq!(text(&trial.join("a.py")), "one\n");
        assert!(trial.join("b.py").exists() && !trial.join("new").exists());
        assert!(project.vault.copy(&session, "a1").is_err());
        for copy in [&taken.base, &trial] {
            assert!(fa_sys::git::Sealed::of(copy).is_some_and(|sealed| sealed.complete), "{}", copy.display());
        }
    }
}

#[test]
fn packages_are_linked_and_workspace_links_lead_to_the_copy() {
    let project = Project::new(
        &[
            ("package.json", "{}"),
            (".gitignore", "node_modules\n"),
            ("packages/own/package.json", "{}"),
            ("packages/own/i.js", "own"),
            ("node_modules/dep/i.js", "dep"),
            ("node_modules/@s/dep/i.js", "scoped"),
            ("node_modules/.cache/x", "cache"),
        ],
        true,
    );
    fa_sys::fs::link_dir(&project.root.join("packages/own"), &project.root.join("node_modules/own")).unwrap();
    let taken = project.take();
    assert_eq!(taken.modules, ["node_modules"]);
    let modules = taken.base.join("node_modules");
    assert_eq!(text(&modules.join("dep/i.js")), "dep");
    assert_eq!(text(&modules.join("@s/dep/i.js")), "scoped");
    assert!(!modules.join(".cache").exists());
    write(&project.root, "packages/own/i.js", "edited");
    assert_eq!(text(&modules.join("own/i.js")), "own");
    // Removing the copy leaves the installed packages alone.
    project.vault.discard(&taken.id).unwrap();
    assert!(!taken.state.exists());
    assert_eq!(text(&project.root.join("node_modules/dep/i.js")), "dep");
}

#[test]
fn a_failed_copy_leaves_nothing_and_a_saved_one_stays() {
    let empty = Project::new(&[(".env", "x")], false);
    let error = empty.vault.snapshot(&|_| {}).unwrap_err().to_string();
    assert!(error.starts_with("No source files found"), "{error}");
    assert_eq!(std::fs::read_dir(empty.vault.home().unwrap()).unwrap().count(), 0);

    let project = Project::new(&[("a.py", "x")], false);
    let taken = project.take();
    project.session(&taken);
    project.vault.discard(&taken.id).unwrap();
    assert_eq!(project.vault.list().unwrap(), [taken.id.as_str()]);
    assert_eq!(project.vault.load(None).unwrap().commit, taken.commit);
    assert!(project.vault.load(Some("other")).unwrap_err().to_string().contains("No session other"));
}

#[test]
fn a_linked_source_is_refused() {
    let project = Project::new(&[("a.py", "x")], false);
    let other = tempfile::tempdir().unwrap();
    write(other.path(), "x.py", "outside");
    fa_sys::fs::link_dir(other.path(), &project.root.join("link")).unwrap();
    // Git on Windows walks into a junction, on other systems it lists the link itself.
    let error = project.vault.snapshot(&|_| {}).unwrap_err().to_string();
    assert!(error.starts_with("Linked sources"), "{error}");
}

#[test]
fn saved_data_inside_the_project_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let vault = Vault::open(dir.path(), Some(&dir.path().join("store"))).unwrap();
    assert!(vault.snapshot(&|_| {}).unwrap_err().to_string().contains("FAST_ANYTHING_HOME"));
}
