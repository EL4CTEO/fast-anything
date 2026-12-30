use super::*;
use fa_core::Fault;

/// Runs plain git for test setup and checks, with a known identity and no prompts.
fn git(dir: &Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .args(["-c", "user.name=Test", "-c", "user.email=test@example.com", "-c", "core.quotepath=off"])
        .args(args)
        .current_dir(dir)
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .expect("git runs");
    assert!(out.status.success(), "git {args:?} failed: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim_end().to_string()
}

fn write(dir: &Path, path: &str, text: &str) {
    let file = dir.join(path);
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(file, text).unwrap();
}

fn read(dir: &Path, path: &str) -> String {
    std::fs::read_to_string(dir.join(path)).unwrap()
}

const APP: &str = "def add(a, b):\n    return a + b\n";

/// A repository with one commit, inside a folder whose name has spaces and non-ASCII letters, and
/// a sibling folder for worktrees.
struct Sandbox {
    _dir: tempfile::TempDir,
    root: PathBuf,
    spare: PathBuf,
    repo: Repo,
}

impl Sandbox {
    fn new() -> Sandbox {
        let dir = tempfile::Builder::new().prefix("fa git é 日本 ").tempdir().unwrap();
        let root = dir.path().join("my repo");
        let spare = dir.path().join("work é");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&spare).unwrap();
        git(&root, &["init", "-q", "-b", "main"]);
        // The machine running the tests may convert line endings on checkout; these tests compare bytes.
        git(&root, &["config", "core.autocrlf", "false"]);
        write(&root, "src/app.py", APP);
        write(&root, "src/naïve é.py", "x = 1\n");
        write(&root, "tests/test_a.py", "def test_a():\n    assert True\n");
        write(&root, "tests/test_b.py", "def test_b():\n    assert True\n");
        write(&root, "fast.toml", "[project]\n");
        write(&root, ".gitignore", "ignored.log\n");
        git(&root, &["add", "-A"]);
        git(&root, &["commit", "-q", "-m", "start"]);
        let repo = Repo::discover(&root).unwrap();
        Sandbox { _dir: dir, root, spare, repo }
    }

    /// A worktree on a new branch at HEAD.
    fn worktree(&self, name: &str) -> (Tree, String) {
        let base = self.repo.head().unwrap();
        let path = self.spare.join(name);
        self.repo.worktree_add(&path, &base, &format!("fa/{name}")).unwrap();
        (Tree::open(&path), base)
    }
}

fn same_folder(a: &Path, b: &Path) -> bool {
    std::fs::canonicalize(a).unwrap() == std::fs::canonicalize(b).unwrap()
}

fn fault_code(err: &anyhow::Error) -> String {
    Fault::of(err).map(|f| f.code.clone()).unwrap_or_else(|| format!("not a fault: {err:#}"))
}

#[test]
fn a_folder_outside_any_repository_is_a_fault_with_a_hint() {
    let dir = tempfile::Builder::new().prefix("fa no git é ").tempdir().unwrap();
    let err = Repo::discover(dir.path()).unwrap_err();
    let fault = Fault::of(&err).expect("a fault");
    assert_eq!(fault.code, "not-a-git-repo");
    assert_eq!(fault.hint.as_deref(), Some("run  git init  and make a first commit"));
    assert_eq!(fault_code(&Repo::discover(&dir.path().join("missing")).unwrap_err()), "not-a-git-repo");
}

#[test]
fn discover_finds_the_top_folder_from_a_subfolder_or_a_file() {
    let sb = Sandbox::new();
    assert!(same_folder(sb.repo.root(), &sb.root));
    let from_folder = Repo::discover(&sb.root.join("src")).unwrap();
    assert!(same_folder(from_folder.root(), &sb.root));
    let from_file = Repo::discover(&sb.root.join("src").join("app.py")).unwrap();
    assert!(same_folder(from_file.root(), &sb.root));
}

#[test]
fn head_branch_and_dirtiness_are_reported() {
    let sb = Sandbox::new();
    let head = sb.repo.head().unwrap();
    assert_eq!(head, git(&sb.root, &["rev-parse", "HEAD"]));
    assert_eq!(sb.repo.branch().unwrap().as_deref(), Some("main"));
    assert!(!sb.repo.is_dirty().unwrap());

    write(&sb.root, "ignored.log", "noise");
    assert!(!sb.repo.is_dirty().unwrap(), "ignored files do not count");
    write(&sb.root, "new é.txt", "x");
    assert!(sb.repo.is_dirty().unwrap(), "a new file counts");
    std::fs::remove_file(sb.root.join("new é.txt")).unwrap();
    write(&sb.root, "src/app.py", "changed\n");
    assert!(sb.repo.is_dirty().unwrap(), "an edit counts");

    git(&sb.root, &["checkout", "-q", "--detach", "HEAD"]);
    assert_eq!(sb.repo.branch().unwrap(), None);
}

#[test]
fn a_repository_without_commits_says_so() {
    let dir = tempfile::Builder::new().prefix("fa empty é ").tempdir().unwrap();
    git(dir.path(), &["init", "-q", "-b", "main"]);
    let repo = Repo::discover(dir.path()).unwrap();
    let err = repo.head().unwrap_err();
    let fault = Fault::of(&err).expect("a fault");
    assert_eq!(fault.code, "no-commits");
    assert!(fault.hint.as_deref().unwrap().contains("git commit"));
    assert_eq!(repo.branch().unwrap().as_deref(), Some("main"));
}

#[test]
fn tracked_files_are_listed_with_their_real_names() {
    let sb = Sandbox::new();
    let files = sb.repo.tracked_files().unwrap();
    assert!(files.contains(&"src/naïve é.py".to_string()), "{files:?}");
    assert!(files.contains(&"tests/test_a.py".to_string()));
    assert_eq!(files.len(), 6);
}

#[test]
fn a_clean_tree_snapshots_to_head() {
    let sb = Sandbox::new();
    assert_eq!(sb.repo.snapshot().unwrap(), sb.repo.head().unwrap());
    assert!(git(&sb.root, &["for-each-ref", "refs/fast-anything/"]).is_empty());
}

#[test]
fn a_snapshot_holds_the_working_tree_and_leaves_the_user_state_untouched() {
    let sb = Sandbox::new();
    write(&sb.root, "src/app.py", "def add(a, b):\n    return b + a  # edited\n");
    std::fs::remove_file(sb.root.join("tests/test_b.py")).unwrap();
    write(&sb.root, "staged é.txt", "staged new\n");
    git(&sb.root, &["add", "staged é.txt"]);
    write(&sb.root, "notes/untracked.md", "untracked\r\nwith crlf\r\n");
    write(&sb.root, "ignored.log", "must not be in the snapshot");
    git(&sb.root, &["status", "--porcelain"]); // lets git refresh its index before we compare

    let head = sb.repo.head().unwrap();
    let status_before = git(&sb.root, &["status", "--porcelain=v1", "--untracked-files=all"]);
    let index = sb.root.join(".git").join("index");
    let index_before = crate::fs::hash_file(&index).unwrap();
    let staged_before = git(&sb.root, &["diff", "--cached", "--name-status"]);

    let snap = sb.repo.snapshot().unwrap();

    assert_ne!(snap, head);
    assert_eq!(git(&sb.root, &["status", "--porcelain=v1", "--untracked-files=all"]), status_before);
    assert_eq!(git(&sb.root, &["diff", "--cached", "--name-status"]), staged_before);
    assert_eq!(crate::fs::hash_file(&index).unwrap(), index_before, "the real index was not touched");
    assert_eq!(sb.repo.head().unwrap(), head);
    assert_eq!(sb.repo.branch().unwrap().as_deref(), Some("main"));
    assert_eq!(read(&sb.root, "src/app.py"), "def add(a, b):\n    return b + a  # edited\n");

    assert_eq!(git(&sb.root, &["rev-parse", &format!("{snap}^")]), head, "the snapshot sits on top of HEAD");
    assert_eq!(git(&sb.root, &["show", &format!("{snap}:src/app.py")]), "def add(a, b):\n    return b + a  # edited");
    assert_eq!(git(&sb.root, &["show", &format!("{snap}:staged é.txt")]), "staged new");
    assert_eq!(git(&sb.root, &["show", &format!("{snap}:notes/untracked.md")]), "untracked\r\nwith crlf");
    let files = git(&sb.root, &["ls-tree", "-r", "--name-only", &snap]);
    assert!(!files.contains("tests/test_b.py"), "a deleted file is not in it");
    assert!(!files.contains("ignored.log"), "an ignored file is not in it");
    assert!(files.contains("tests/test_a.py"));
    assert_eq!(
        git(&sb.root, &["rev-parse", &format!("refs/fast-anything/snapshots/{snap}")]),
        snap,
        "kept alive by a ref"
    );

    let leftovers: Vec<_> = std::fs::read_dir(sb.root.join(".git"))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.contains("snapshot"))
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");
}

#[test]
fn snapshotting_twice_in_a_row_gives_snapshots_with_the_same_tree() {
    let sb = Sandbox::new();
    write(&sb.root, "extra.txt", "x");
    let one = sb.repo.snapshot().unwrap();
    let two = sb.repo.snapshot().unwrap();
    assert_eq!(
        git(&sb.root, &["rev-parse", &format!("{one}^{{tree}}")]),
        git(&sb.root, &["rev-parse", &format!("{two}^{{tree}}")])
    );
}

#[test]
fn a_worktree_can_be_added_and_removed_and_its_branch_deleted() {
    let sb = Sandbox::new();
    write(&sb.root, "dirty.txt", "from the user\n");
    let snap = sb.repo.snapshot().unwrap();
    let path = sb.spare.join("deep").join("attempt é 1");
    sb.repo.worktree_add(&path, &snap, "fa/attempt-1").unwrap();

    assert_eq!(read(&path, "dirty.txt"), "from the user\n", "the worktree starts from the snapshot");
    assert_eq!(read(&path, "src/app.py"), APP);
    assert!(sb.repo.branch_exists("fa/attempt-1").unwrap());
    assert_eq!(Tree::open(&path).head().unwrap(), snap);
    assert_eq!(sb.repo.branch().unwrap().as_deref(), Some("main"), "the user's branch did not move");
    assert!(git(&sb.root, &["worktree", "list"]).contains("attempt"));

    let err = sb.repo.worktree_add(&sb.spare.join("again"), &snap, "fa/attempt-1").unwrap_err();
    assert_eq!(fault_code(&err), "branch-exists");

    sb.repo.worktree_remove(&path).unwrap();
    assert!(!path.exists());
    assert!(!git(&sb.root, &["worktree", "list"]).contains("attempt"), "git forgot it");
    assert!(sb.repo.branch_exists("fa/attempt-1").unwrap(), "the branch stays until it is deleted");
    sb.repo.worktree_remove(&path).unwrap(); // already gone: still fine
    sb.repo.branch_delete("fa/attempt-1").unwrap();
    assert!(!sb.repo.branch_exists("fa/attempt-1").unwrap());
    assert!(sb.repo.branch_delete("fa/attempt-1").is_err());
}

#[test]
fn removing_a_worktree_that_was_deleted_by_hand_still_works() {
    let sb = Sandbox::new();
    let (tree, _) = sb.worktree("gone");
    std::fs::remove_dir_all(tree.path()).unwrap();
    sb.repo.worktree_remove(tree.path()).unwrap();
    assert!(!git(&sb.root, &["worktree", "list"]).contains("gone"));
}

#[test]
fn removing_a_worktree_never_touches_what_a_linked_folder_points_to() {
    let sb = Sandbox::new();
    let (tree, _) = sb.worktree("linked");
    let outside = sb.spare.join("shared deps");
    std::fs::create_dir_all(outside.join("pkg")).unwrap();
    std::fs::write(outside.join("pkg").join("lib.js"), "keep").unwrap();
    crate::fs::link_dir(&outside, &tree.path().join("node_modules")).unwrap();
    write(tree.path(), "src/extra.py", "x");

    sb.repo.worktree_remove(tree.path()).unwrap();
    assert!(!tree.path().exists());
    assert_eq!(std::fs::read_to_string(outside.join("pkg").join("lib.js")).unwrap(), "keep");
}

#[test]
fn changed_paths_lists_edits_deletions_and_new_files_but_not_ignored_ones() {
    let sb = Sandbox::new();
    let (tree, base) = sb.worktree("changes");
    let wt = tree.path();
    assert!(tree.changed_paths(&base).unwrap().is_empty());
    write(wt, "src/app.py", "edited\n");
    std::fs::remove_file(wt.join("tests/test_b.py")).unwrap();
    write(wt, "src/naïve é.py", "x = 2\n");
    write(wt, "new/deeper/file.txt", "new");
    write(wt, "ignored.log", "noise");
    write(wt, "staged.txt", "s");
    git(wt, &["add", "staged.txt"]);
    assert_eq!(
        tree.changed_paths(&base).unwrap(),
        ["new/deeper/file.txt", "src/app.py", "src/naïve é.py", "staged.txt", "tests/test_b.py"]
    );
}

#[test]
fn changed_paths_sees_work_that_was_already_committed() {
    let sb = Sandbox::new();
    let (tree, base) = sb.worktree("committed");
    write(tree.path(), "src/app.py", "edited\n");
    git(tree.path(), &["commit", "-qam", "agent commit"]);
    assert_eq!(tree.changed_paths(&base).unwrap(), ["src/app.py"]);
}

#[test]
fn restore_paths_puts_matching_files_back_and_deletes_new_ones() {
    let sb = Sandbox::new();
    let (tree, base) = sb.worktree("restore");
    let wt = tree.path();
    write(wt, "tests/test_a.py", "def test_a():\n    assert False\n");
    std::fs::remove_file(wt.join("tests/test_b.py")).unwrap();
    write(wt, "tests/sub/new_test.py", "new");
    write(wt, "tests/staged_test.py", "staged");
    git(wt, &["add", "tests/staged_test.py"]);
    write(wt, "fast.toml", "[project]\nname = \"tampered\"\n");
    write(wt, "src/app.py", "def add(a, b):\n    return a + b + 0\n");
    write(wt, "src/helper.py", "new helper");

    let globs = vec!["tests/**".to_string(), "fast.toml".to_string()];
    let restored = tree.restore_paths(&base, &globs).unwrap();
    assert_eq!(
        restored,
        ["fast.toml", "tests/staged_test.py", "tests/sub/new_test.py", "tests/test_a.py", "tests/test_b.py"]
    );

    assert_eq!(read(wt, "tests/test_a.py"), "def test_a():\n    assert True\n");
    assert_eq!(read(wt, "tests/test_b.py"), "def test_b():\n    assert True\n");
    assert_eq!(read(wt, "fast.toml"), "[project]\n");
    assert!(!wt.join("tests/sub/new_test.py").exists());
    assert!(!wt.join("tests/sub").exists(), "the emptied folder is gone too");
    assert!(!wt.join("tests/staged_test.py").exists());
    assert_eq!(read(wt, "src/app.py"), "def add(a, b):\n    return a + b + 0\n", "unmatched edits stay");
    assert_eq!(tree.changed_paths(&base).unwrap(), ["src/app.py", "src/helper.py"]);
    let staged = git(wt, &["diff", "--cached", "--name-only"]);
    assert!(!staged.contains("tests"), "the index is back too: {staged}");
    assert!(tree.restore_paths(&base, &globs).unwrap().is_empty(), "nothing left to restore");
    assert!(tree.restore_paths(&base, &[]).unwrap().is_empty());
}

#[test]
fn restore_paths_matches_names_with_spaces_and_non_ascii_letters() {
    let sb = Sandbox::new();
    let (tree, base) = sb.worktree("unicode");
    write(tree.path(), "src/naïve é.py", "x = 99\n");
    let restored = tree.restore_paths(&base, &["src/na*.py".to_string()]).unwrap();
    assert_eq!(restored, ["src/naïve é.py"]);
    assert_eq!(read(tree.path(), "src/naïve é.py"), "x = 1\n");
}

#[test]
fn exclude_locally_hides_new_files_and_is_added_only_once() {
    let sb = Sandbox::new();
    let (tree, base) = sb.worktree("exclude");
    write(tree.path(), ".fast/run.json", "{}");
    write(tree.path(), "keep.txt", "k");
    assert_eq!(tree.changed_paths(&base).unwrap(), [".fast/run.json", "keep.txt"]);
    tree.exclude_locally(".fast/").unwrap();
    tree.exclude_locally(".fast/").unwrap();
    assert_eq!(tree.changed_paths(&base).unwrap(), ["keep.txt"]);
    let file = tree.git_dir().unwrap().join(EXCLUDE_FILE);
    let text = std::fs::read_to_string(file).unwrap();
    assert_eq!(text.lines().filter(|l| *l == ".fast/").count(), 1, "{text}");
}

#[test]
fn exclude_locally_never_touches_the_users_own_repository() {
    let sb = Sandbox::new();
    let (tree, _) = sb.worktree("exclude-private");
    let shared = sb.root.join(".git").join("info").join("exclude");
    let before = std::fs::read(&shared).ok();
    let config_before = std::fs::read(sb.root.join(".git").join("config")).unwrap();
    tree.exclude_locally("agent-scratch/").unwrap();
    assert_eq!(std::fs::read(&shared).ok(), before, "the shared info/exclude is untouched");
    assert_eq!(std::fs::read(sb.root.join(".git").join("config")).unwrap(), config_before);

    // The user's own file with the same name is still seen in their checkout.
    write(&sb.root, "agent-scratch/x.txt", "mine\n");
    assert!(git(&sb.root, &["status", "--porcelain"]).contains("agent-scratch/"));
    assert!(sb.repo.is_dirty().unwrap());
    // And the worktree does hide it, for every call that matters.
    write(tree.path(), "agent-scratch/x.txt", "scratch\n");
    assert_eq!(tree.changed_paths(&sb.repo.head().unwrap()).unwrap(), Vec::<String>::new());
    assert_eq!(tree.commit_all("nothing", &[]).unwrap(), None);
}

#[test]
fn the_excluded_patterns_go_away_with_the_worktree() {
    let sb = Sandbox::new();
    let (tree, _) = sb.worktree("exclude-gone");
    tree.exclude_locally("scratch/").unwrap();
    let file = tree.git_dir().unwrap().join(EXCLUDE_FILE);
    assert!(file.is_file());
    sb.repo.worktree_remove(tree.path()).unwrap();
    assert!(!file.exists(), "git's own folder for the worktree is gone");
}

#[test]
fn exclude_locally_keeps_the_users_global_ignore_file_in_force() {
    let sb = Sandbox::new();
    let global = sb.spare.join("global ignore é");
    std::fs::write(&global, "*.tmp").unwrap(); // no final newline, on purpose
    git(&sb.root, &["config", "core.excludesFile", &global.to_string_lossy()]);
    let (tree, base) = sb.worktree("exclude-global");
    write(tree.path(), "a.tmp", "t");
    write(tree.path(), "scratch/b.txt", "s");
    write(tree.path(), "keep.txt", "k");
    assert_eq!(tree.changed_paths(&base).unwrap(), ["keep.txt", "scratch/b.txt"]);
    tree.exclude_locally("scratch/").unwrap();
    assert_eq!(tree.changed_paths(&base).unwrap(), ["keep.txt"], "both the global pattern and ours apply");
    tree.exclude_locally("keep.txt").unwrap();
    assert_eq!(tree.changed_paths(&base).unwrap(), Vec::<String>::new(), "adding a second pattern keeps the first");
    let text = std::fs::read_to_string(tree.git_dir().unwrap().join(EXCLUDE_FILE)).unwrap();
    assert!(text.starts_with("*.tmp\n"), "{text}");
}

#[test]
fn exclude_locally_refuses_empty_and_multi_line_patterns() {
    let sb = Sandbox::new();
    let (tree, _) = sb.worktree("exclude-bad");
    assert!(tree.exclude_locally("  ").is_err());
    assert!(tree.exclude_locally("a\n!important").is_err());
    assert!(!tree.git_dir().unwrap().join(EXCLUDE_FILE).exists());
}

#[test]
fn patterns_added_by_two_threads_at_once_are_all_kept() {
    let sb = Sandbox::new();
    let (tree, base) = sb.worktree("exclude-race");
    let handles: Vec<_> = (0..6)
        .map(|n| {
            let tree = tree.clone();
            std::thread::spawn(move || tree.exclude_locally(&format!("dir{n}/")).unwrap())
        })
        .collect();
    for handle in handles {
        handle.join().unwrap();
    }
    for n in 0..6 {
        write(tree.path(), &format!("dir{n}/f.txt"), "x");
    }
    assert_eq!(tree.changed_paths(&base).unwrap(), Vec::<String>::new());
}

#[test]
fn commit_all_commits_everything_except_the_excluded_paths() {
    let sb = Sandbox::new();
    let (tree, base) = sb.worktree("commit");
    let wt = tree.path();
    assert_eq!(tree.commit_all("nothing to do", &[]).unwrap(), None);

    // A hook that always fails, and a signing request nobody can satisfy: neither may matter.
    git(&sb.root, &["config", "commit.gpgsign", "true"]);
    git(&sb.root, &["config", "gpg.program", "definitely-not-gpg"]);
    let hooks = sb.root.join(".git").join("hooks");
    std::fs::create_dir_all(&hooks).unwrap();
    for hook in ["pre-commit", "commit-msg", "post-commit"] {
        write(&hooks, hook, "#!/bin/sh\nexit 1\n");
    }

    write(wt, "src/app.py", "def add(a, b):\n    return a + b  # faster\n");
    write(wt, "notes é.md", "notes\n");
    write(wt, "tests/test_a.py", "tampered\n");
    write(wt, "tests/brand_new.py", "new test\n");
    write(wt, ".fast/state.json", "{}");
    let exclude = vec!["tests/**".to_string(), ".fast/**".to_string()];
    let commit = tree.commit_all("Speed up add\n\nBecause é.", &exclude).unwrap().expect("a commit");

    assert_eq!(tree.head().unwrap(), commit);
    assert_eq!(git(wt, &["rev-parse", &format!("{commit}^")]), base);
    assert_eq!(git(wt, &["diff", "--name-only", &base, &commit]), "notes é.md\nsrc/app.py");
    assert_eq!(
        git(wt, &["log", "-1", "--format=%an <%ae>|%cn|%B"]).trim_end(),
        "fast-anything <fast-anything@localhost>|fast-anything|Speed up add\n\nBecause é."
    );
    assert_eq!(read(wt, "tests/test_a.py"), "tampered\n", "the working folder keeps the excluded edit");
    let status = git(wt, &["status", "--porcelain=v1", "--untracked-files=all"]);
    assert!(status.contains(" M tests/test_a.py"), "{status}");
    assert!(status.contains("?? tests/brand_new.py"), "{status}");
    assert!(!status.contains("src/app.py"));

    assert_eq!(tree.commit_all("again", &exclude).unwrap(), None, "only excluded changes are left");
    let stat = tree.diff_stat(&base, &commit).unwrap();
    assert_eq!((stat.files, stat.insertions, stat.deletions), (2, 2, 1));
}

#[test]
fn commit_all_without_excludes_takes_deletions_too() {
    let sb = Sandbox::new();
    let (tree, base) = sb.worktree("commit-del");
    std::fs::remove_file(tree.path().join("tests/test_b.py")).unwrap();
    let commit = tree.commit_all("remove a test", &[]).unwrap().unwrap();
    assert_eq!(git(tree.path(), &["diff", "--name-status", &base, &commit]), "D\ttests/test_b.py");
}

#[test]
fn diff_and_diff_stat_describe_the_change_between_two_commits() {
    let sb = Sandbox::new();
    let (tree, base) = sb.worktree("diff");
    let wt = tree.path();
    write(wt, "src/app.py", "def add(a, b):\n    total = a + b\n    return total\n");
    write(wt, "src/naïve é.py", "x = 1\ny = 2\n");
    std::fs::remove_file(wt.join("tests/test_b.py")).unwrap();
    std::fs::write(wt.join("blob.bin"), [0_u8, 159, 146, 150, 0, 1, 2]).unwrap();
    let head = tree.commit_all("change", &[]).unwrap().unwrap();

    let patch = tree.diff(&base, &head).unwrap();
    assert!(patch.contains("+++ b/src/app.py"), "{patch}");
    assert!(patch.contains("+    total = a + b"));
    assert!(patch.contains("GIT binary patch"), "{patch}");
    assert_eq!(patch, sb.repo.diff(&base, &head).unwrap());

    let stat = tree.diff_stat(&base, &head).unwrap();
    assert_eq!(stat.files, 4);
    assert_eq!(stat.insertions, 2 + 1);
    assert_eq!(stat.deletions, 1 + 2);
    let mut paths = stat.paths.clone();
    paths.sort();
    assert_eq!(paths, ["blob.bin", "src/app.py", "src/naïve é.py", "tests/test_b.py"]);
    assert_eq!(stat, sb.repo.diff_stat(&base, &head).unwrap());
    assert_eq!(tree.diff_stat(&base, &base).unwrap(), DiffStat::default());
    assert_eq!(tree.diff(&base, &base).unwrap(), "");
}

/// A commit made in a worktree that edits `src/app.py`.
fn candidate(sb: &Sandbox, name: &str, app: &str) -> String {
    let (tree, _) = sb.worktree(name);
    write(tree.path(), "src/app.py", app);
    tree.commit_all("candidate", &[]).unwrap().unwrap()
}

#[test]
fn cherry_pick_applies_a_candidate_to_the_checked_out_branch_and_revert_undoes_it() {
    let sb = Sandbox::new();
    let commit = candidate(&sb, "pick", "def add(a, b):\n    return a + b  # fast\n");
    write(&sb.root, "unrelated.txt", "my own uncommitted work\n");

    let head = sb.repo.cherry_pick(&commit).unwrap();
    assert_eq!(head, sb.repo.head().unwrap());
    assert_eq!(sb.repo.branch().unwrap().as_deref(), Some("main"));
    assert_eq!(read(&sb.root, "src/app.py"), "def add(a, b):\n    return a + b  # fast\n");
    assert_eq!(read(&sb.root, "unrelated.txt"), "my own uncommitted work\n", "unrelated work is kept");
    assert_eq!(git(&sb.root, &["log", "-1", "--format=%s"]), "candidate");

    let after_revert = sb.repo.revert(&head).unwrap();
    assert_ne!(after_revert, head);
    assert_eq!(after_revert, sb.repo.head().unwrap());
    assert_eq!(read(&sb.root, "src/app.py"), APP);
    assert_eq!(read(&sb.root, "unrelated.txt"), "my own uncommitted work\n");
}

#[test]
fn a_conflicting_cherry_pick_aborts_cleanly() {
    let sb = Sandbox::new();
    let commit = candidate(&sb, "conflict", "def add(a, b):\n    return a + b  # candidate\n");
    write(&sb.root, "src/app.py", "def add(a, b):\n    return a + b  # user\n");
    git(&sb.root, &["commit", "-qam", "user edits the same line"]);
    let head = sb.repo.head().unwrap();

    let err = sb.repo.cherry_pick(&commit).unwrap_err();
    let fault = Fault::of(&err).expect("a fault");
    assert_eq!(fault.code, "apply-conflict");
    assert!(fault.hint.as_deref().unwrap().contains("nothing was changed"));

    assert_eq!(sb.repo.head().unwrap(), head);
    assert_eq!(git(&sb.root, &["status", "--porcelain=v1"]), "");
    assert!(!sb.root.join(".git").join("CHERRY_PICK_HEAD").exists());
    assert_eq!(read(&sb.root, "src/app.py"), "def add(a, b):\n    return a + b  # user\n");
    assert!(!read(&sb.root, "src/app.py").contains("<<<<<<<"));
}

#[test]
fn a_revert_that_conflicts_aborts_cleanly_too() {
    let sb = Sandbox::new();
    let commit = candidate(&sb, "revert-conflict", "def add(a, b):\n    return a + b  # one\n");
    let applied = sb.repo.cherry_pick(&commit).unwrap();
    write(&sb.root, "src/app.py", "def add(a, b):\n    return a + b  # two\n");
    git(&sb.root, &["commit", "-qam", "later edit"]);
    let head = sb.repo.head().unwrap();
    let err = sb.repo.revert(&applied).unwrap_err();
    assert_eq!(fault_code(&err), "apply-conflict");
    assert_eq!(sb.repo.head().unwrap(), head);
    assert_eq!(git(&sb.root, &["status", "--porcelain=v1"]), "");
}

#[test]
fn cherry_pick_refuses_when_the_user_has_uncommitted_edits_to_the_same_files() {
    let sb = Sandbox::new();
    let commit = candidate(&sb, "dirty", "def add(a, b):\n    return a + b  # fast\n");
    write(&sb.root, "src/app.py", "def add(a, b):\n    return a + b  # my edit in progress\n");
    let head = sb.repo.head().unwrap();

    let err = sb.repo.cherry_pick(&commit).unwrap_err();
    let fault = Fault::of(&err).expect("a fault");
    assert_eq!(fault.code, "dirty-tree");
    assert!(fault.message.contains("src/app.py"), "{}", fault.message);
    assert!(fault.hint.is_some());
    assert_eq!(sb.repo.head().unwrap(), head);
    assert_eq!(read(&sb.root, "src/app.py"), "def add(a, b):\n    return a + b  # my edit in progress\n");
}

#[test]
fn cherry_pick_refuses_when_an_untracked_file_is_in_the_way() {
    let sb = Sandbox::new();
    let (tree, _) = sb.worktree("clash");
    write(tree.path(), "added.txt", "from the candidate\n");
    let commit = tree.commit_all("adds a file", &[]).unwrap().unwrap();
    write(&sb.root, "added.txt", "the user's own file\n");
    let err = sb.repo.cherry_pick(&commit).unwrap_err();
    assert_eq!(fault_code(&err), "dirty-tree");
    assert_eq!(read(&sb.root, "added.txt"), "the user's own file\n");
}

#[test]
fn cherry_pick_does_not_mix_with_an_operation_the_user_has_in_progress() {
    let sb = Sandbox::new();
    let commit = candidate(&sb, "busy", "def add(a, b):\n    return a + b  # fast\n");
    // The user starts their own conflicting cherry-pick and leaves it unfinished.
    git(&sb.root, &["checkout", "-q", "-b", "other"]);
    write(&sb.root, "other.txt", "1\n");
    git(&sb.root, &["add", "-A"]);
    git(&sb.root, &["commit", "-qm", "other 1"]);
    write(&sb.root, "other.txt", "2\n");
    git(&sb.root, &["commit", "-qam", "other 2"]);
    git(&sb.root, &["checkout", "-q", "main"]);
    write(&sb.root, "other.txt", "mine\n");
    git(&sb.root, &["add", "-A"]);
    git(&sb.root, &["commit", "-qm", "main other"]);
    let theirs = git(&sb.root, &["rev-parse", "other"]);
    let started = std::process::Command::new("git")
        .args(["-c", "user.name=T", "-c", "user.email=t@t", "cherry-pick", &theirs])
        .current_dir(&sb.root)
        .output()
        .unwrap();
    assert!(!started.status.success(), "the setup needs a conflict");
    assert!(sb.root.join(".git").join("CHERRY_PICK_HEAD").exists());

    let err = sb.repo.cherry_pick(&commit).unwrap_err();
    assert_eq!(fault_code(&err), "operation-in-progress");
    assert!(sb.root.join(".git").join("CHERRY_PICK_HEAD").exists(), "the user's operation was not aborted");
}

#[test]
fn applying_the_same_change_twice_says_it_is_already_there() {
    let sb = Sandbox::new();
    let commit = candidate(&sb, "twice", "def add(a, b):\n    return a + b  # fast\n");
    sb.repo.cherry_pick(&commit).unwrap();
    let head = sb.repo.head().unwrap();
    let err = sb.repo.cherry_pick(&commit).unwrap_err();
    assert_eq!(fault_code(&err), "already-applied");
    assert_eq!(sb.repo.head().unwrap(), head);
    assert!(!sb.root.join(".git").join("CHERRY_PICK_HEAD").exists());
}

#[test]
fn cherry_pick_of_something_that_is_not_a_commit_is_an_error() {
    let sb = Sandbox::new();
    let err = sb.repo.cherry_pick("0123456789abcdef0123456789abcdef01234567").unwrap_err();
    assert!(format!("{err:#}").contains("no commit"), "{err:#}");
}

#[test]
fn a_snapshot_can_be_compared_with_head() {
    let sb = Sandbox::new();
    write(&sb.root, "src/app.py", "def add(a, b):\n    return b + a\n");
    let snap = sb.repo.snapshot().unwrap();
    let stat = sb.repo.diff_stat(&sb.repo.head().unwrap(), &snap).unwrap();
    assert_eq!(stat.paths, ["src/app.py"]);
}

#[test]
fn line_endings_are_treated_as_git_would_treat_them_for_a_commit() {
    let sb = Sandbox::new();
    git(&sb.root, &["config", "core.autocrlf", "true"]);
    write(&sb.root, "crlf.txt", "one\r\ntwo\r\n");
    let snap = sb.repo.snapshot().unwrap();
    assert_eq!(
        git(&sb.root, &["show", &format!("{snap}:crlf.txt")]),
        "one\ntwo",
        "stored with LF, as a commit would store it"
    );
    assert_eq!(read(&sb.root, "crlf.txt"), "one\r\ntwo\r\n", "the user's file is untouched");
    let (tree, base) = sb.worktree("crlf");
    write(tree.path(), "src/app.py", "def add(a, b):\r\n    return a + b  # crlf\r\n");
    let commit = tree.commit_all("crlf edit", &[]).unwrap().unwrap();
    assert_eq!(tree.diff_stat(&base, &commit).unwrap().files, 1);
}

#[test]
fn git_variables_in_our_own_environment_cannot_redirect_us() {
    // A process started from inside a git hook has GIT_DIR set; our commands must ignore it.
    let sb = Sandbox::new();
    let other = tempfile::Builder::new().prefix("fa other é ").tempdir().unwrap();
    git(other.path(), &["init", "-q", "-b", "main"]);
    let run = Runner::new(&sb.root).unwrap();
    let hijacked =
        run.command(&["rev-parse", "--show-toplevel"]).env("GIT_DIR", other.path().join(".git")).run().unwrap();
    assert!(same_folder(Path::new(hijacked.stdout.trim()), &sb.root), "{}", hijacked.stdout);
}

#[test]
fn removing_a_folder_that_is_not_a_worktree_deletes_nothing() {
    let sb = Sandbox::new();
    let (tree, _) = sb.worktree("keeper");
    let other = sb.spare.join("important é");
    write(&other, "important.txt", "do not lose me\n");

    for wrong in [&other, &sb.root, &sb.spare, &sb.root.join("src")] {
        let err = sb.repo.worktree_remove(wrong).unwrap_err();
        let fault = Fault::of(&err).expect("a fault");
        assert_eq!(fault.code, "not-a-worktree", "{wrong:?}");
        assert!(fault.hint.is_some());
    }
    assert_eq!(read(&other, "important.txt"), "do not lose me\n");
    assert!(sb.root.join(".git").is_dir(), "the user's repository is intact");
    assert_eq!(read(&sb.root, "src/app.py"), APP);
    assert!(tree.path().is_dir(), "the real worktree was not touched either");
    assert!(git(&sb.root, &["worktree", "list"]).contains("keeper"));
}

#[test]
fn a_worktree_cannot_be_removed_through_a_repo_opened_inside_it_when_it_is_that_repos_own_folder() {
    let sb = Sandbox::new();
    let (tree, _) = sb.worktree("self");
    let inside = Repo::discover(tree.path()).unwrap();
    let err = inside.worktree_remove(tree.path()).unwrap_err();
    assert_eq!(fault_code(&err), "not-a-worktree");
    assert!(tree.path().join("src").is_dir());
    // The main checkout is refused from there too.
    assert_eq!(fault_code(&inside.worktree_remove(&sb.root).unwrap_err()), "not-a-worktree");
    assert!(sb.root.join(".git").is_dir());
}

#[test]
fn a_worktree_is_found_whatever_the_spelling_of_its_path() {
    let sb = Sandbox::new();
    let (tree, _) = sb.worktree("spelling");
    let roundabout = tree.path().join("src").join("..");
    sb.repo.worktree_remove(&roundabout).unwrap();
    assert!(!tree.path().exists());
    assert!(!git(&sb.root, &["worktree", "list"]).contains("spelling"));
}

#[test]
fn a_failed_worktree_add_leaves_no_branch_and_no_folder_behind() {
    let sb = Sandbox::new();
    let base = sb.repo.head().unwrap();

    // A folder that already holds files: refused with a hint, and the files stay.
    let busy = sb.spare.join("busy");
    write(&busy, "mine.txt", "x");
    let err = sb.repo.worktree_add(&busy, &base, "fa/retry").unwrap_err();
    let fault = Fault::of(&err).expect("a fault");
    assert_eq!(fault.code, "folder-not-empty");
    assert!(fault.hint.is_some());
    assert!(!sb.repo.branch_exists("fa/retry").unwrap());
    assert_eq!(read(&busy, "mine.txt"), "x");

    // A commit git cannot find.
    let fresh = sb.spare.join("fresh");
    assert!(sb.repo.worktree_add(&fresh, "0123456789012345678901234567890123456789", "fa/retry").is_err());
    assert!(!sb.repo.branch_exists("fa/retry").unwrap());

    // So the same name works at once on a retry, and an empty existing folder is accepted.
    std::fs::create_dir_all(&fresh).unwrap();
    sb.repo.worktree_add(&fresh, &base, "fa/retry").unwrap();
    assert!(fresh.join("src").join("app.py").is_file());
}

#[test]
fn a_snapshot_can_be_released_and_old_ones_pruned() {
    let sb = Sandbox::new();
    write(&sb.root, "one.txt", "1");
    let first = sb.repo.snapshot().unwrap();
    write(&sb.root, "two.txt", "2");
    let second = sb.repo.snapshot().unwrap();
    let refs = || git(&sb.root, &["for-each-ref", "--format=%(refname)", "refs/fast-anything/snapshots"]);
    assert_eq!(refs().lines().count(), 2);

    sb.repo.snapshot_release(&first).unwrap();
    assert_eq!(refs(), format!("refs/fast-anything/snapshots/{second}"));
    sb.repo.snapshot_release(&first).unwrap(); // already released: fine
    sb.repo.snapshot_release(&sb.repo.head().unwrap()).unwrap(); // HEAD has no ref: fine

    assert_eq!(sb.repo.snapshot_prune(std::time::Duration::from_secs(3600)).unwrap(), 0, "too young to go");
    assert_eq!(refs().lines().count(), 1);
    assert_eq!(sb.repo.snapshot_prune(std::time::Duration::ZERO).unwrap(), 1);
    assert_eq!(refs(), "");
    assert_eq!(sb.repo.snapshot_prune(std::time::Duration::ZERO).unwrap(), 0, "nothing left is fine");
}

#[test]
fn snapshots_made_at_the_same_time_by_many_threads_all_work() {
    let sb = Sandbox::new();
    write(&sb.root, "busy.txt", "x");
    let handles: Vec<_> = (0..8)
        .map(|_| {
            let repo = sb.repo.clone();
            std::thread::spawn(move || repo.snapshot().unwrap())
        })
        .collect();
    let shas: Vec<String> = handles.into_iter().map(|h| h.join().unwrap()).collect();
    let tree = git(&sb.root, &["rev-parse", &format!("{}^{{tree}}", shas[0])]);
    for sha in &shas {
        assert_eq!(git(&sb.root, &["rev-parse", &format!("{sha}^{{tree}}")]), tree);
    }
    let leftovers: Vec<_> = std::fs::read_dir(sb.root.join(".git"))
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().starts_with("fast-anything-snapshot"))
        .collect();
    assert!(leftovers.is_empty(), "temporary index files were left behind");
}

#[test]
fn a_binary_change_survives_in_the_diff_and_applies_with_git_apply() {
    let sb = Sandbox::new();
    std::fs::write(sb.root.join("bin.dat"), [0_u8, 1, 2, 255, 254, 0]).unwrap();
    git(&sb.root, &["add", "bin.dat"]);
    git(&sb.root, &["commit", "-q", "-m", "add binary"]);
    let (tree, base) = sb.worktree("binary");
    std::fs::write(tree.path().join("bin.dat"), [9_u8, 0, 0, 200, 201, 202, 0, 7]).unwrap();
    write(tree.path(), "src/app.py", "def add(a, b):\n    return b + a\n");
    let head = tree.commit_all("change both", &[]).unwrap().unwrap();

    let patch = tree.diff(&base, &head).unwrap();
    assert!(patch.contains("GIT binary patch"), "{patch}");
    let file = sb.spare.join("change.patch");
    std::fs::write(&file, &patch).unwrap();
    git(&sb.root, &["apply", "--check", "--binary", &file.to_string_lossy()]);
    git(&sb.root, &["apply", "--binary", &file.to_string_lossy()]);
    assert_eq!(std::fs::read(sb.root.join("bin.dat")).unwrap(), [9_u8, 0, 0, 200, 201, 202, 0, 7]);
}

#[test]
fn cherry_picking_a_merge_commit_checks_the_files_the_merge_changed() {
    let sb = Sandbox::new();
    // other: edits a test. topic: edits app.py. The merge of topic into other changes app.py
    // compared with its first parent.
    git(&sb.root, &["checkout", "-q", "-b", "topic"]);
    write(&sb.root, "src/app.py", "def add(a, b):\n    return a + b  # topic\n");
    git(&sb.root, &["commit", "-q", "-am", "topic work"]);
    git(&sb.root, &["checkout", "-q", "-b", "other", "main"]);
    write(&sb.root, "tests/test_a.py", "def test_a():\n    assert 1\n");
    git(&sb.root, &["commit", "-q", "-am", "other work"]);
    git(&sb.root, &["merge", "-q", "--no-ff", "-m", "merge topic", "topic"]);
    let merge = git(&sb.root, &["rev-parse", "HEAD"]);
    git(&sb.root, &["checkout", "-q", "main"]);

    write(&sb.root, "src/app.py", "def add(a, b):\n    return a + b  # my edit\n");
    let err = sb.repo.cherry_pick(&merge).unwrap_err();
    let fault = Fault::of(&err).expect("a fault");
    assert_eq!(fault.code, "dirty-tree");
    // This sentence comes from our own check of the touched files, not from git's refusal.
    assert!(fault.message.contains("src/app.py"), "{}", fault.message);
    assert_eq!(read(&sb.root, "src/app.py"), "def add(a, b):\n    return a + b  # my edit\n");
}
