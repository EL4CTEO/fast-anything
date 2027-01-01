use super::*;
use crate::testkit::Recorded;
use crate::testkit::{
    DRIVE_PY, SERVER_PY, Sandbox, fake, free_port, listening, need_python, py, py_code, read_in, write_in,
};
use fa_core::config::Config;
use fa_core::protocol::ProbeSpec;
use fa_core::traits::Detection;
use fa_core::{NoProgress, Seconds};
use serde_json::{Value, json};

#[test]
fn stdout_excludes_only_requested_lines_and_preserves_every_other_byte() {
    let area = tempfile::tempdir().unwrap();
    let path = area.path().join("stdout.txt");
    let mut w = Workload::new("bench", Cmd::Argv(vec!["demo".into()]));
    let text = b"elapsed=34 ms\r\nsum=34\r\nelapsed=789 ms\nx\xff";
    std::fs::write(&path, text).unwrap();
    assert_eq!(stdout_digest(&path, &w).unwrap(), Some(fa_sys::fs::hash_bytes(text)));
    w.ignore_lines = vec![r"^elapsed=[0-9]+ ms$".into()];
    assert_eq!(stdout_digest(&path, &w).unwrap(), Some(fa_sys::fs::hash_bytes(b"sum=34\r\nx\xff")));
    std::fs::write(&path, b"elapsed=19 ms").unwrap();
    assert_eq!(stdout_digest(&path, &w).unwrap(), Some(fa_sys::fs::hash_bytes(b"")));
    w.ignore_lines = vec!["[".into()];
    assert!(stdout_filter(&w).unwrap_err().to_string().contains("ignore_lines"));
    w.stdout = fa_core::config::StdoutMode::Ignore;
    assert!(stdout_digest(&path, &w).unwrap().is_none());
}

const ENV_PY: &str = "import json, os, sys\nprint(json.dumps({k: os.environ.get(k) for k in sys.argv[1:]}))\n";

fn env_of(run: &Run) -> Value {
    let text = std::fs::read_to_string(&run.stdout).unwrap();
    serde_json::from_str(text.lines().last().unwrap()).unwrap()
}

fn eventually(what: &str, mut check: impl FnMut() -> bool) {
    for _ in 0..100 {
        if check() {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("never became true: {what}");
}

fn quick() -> Limits {
    Limits {
        ready_wait: Duration::from_secs(2),
        settle: Duration::from_millis(300),
        stop_wait: Duration::from_secs(10),
        output_cap: OUTPUT_CAP,
    }
}

// ------------------------------------------------------------------ plain runs

#[test]
fn a_run_keeps_what_the_workload_prints_in_files_and_reports_how_it_ended() {
    let python = need_python!();
    let sandbox = Sandbox::new(&[(
        "say.py",
        "import sys\nprint('hello é')\nsys.stderr.write('warn\\n')\nsys.exit(int(sys.argv[1]))\n",
    )]);
    let project = sandbox.bare_project(Config::default());
    let out = sandbox.work.join("out 1");
    let mut workload = Workload::new("say", py(&python, "say.py", &["0"]));

    let run = run(&project, &RunSpec::new(&sandbox.root, &workload, Hygiene::checkout(), &out), &NoProgress).unwrap();
    assert!(run.ok && run.sample.exit_code == Some(0) && !run.sample.timed_out);
    assert!(run.sample.wall_s > 0.0);
    assert_eq!(run.peak_resident_bytes.is_some_and(|bytes| bytes > 0), cfg!(windows));
    assert_eq!(run.stdout, out.join("stdout.txt"));
    assert!(read_in(&out, "stdout.txt").contains("hello") && read_in(&out, "stderr.txt").trim() == "warn");

    workload.run = py(&python, "say.py", &["3"]);
    let failed =
        self::run(&project, &RunSpec::new(&sandbox.root, &workload, Hygiene::checkout(), &out), &NoProgress).unwrap();
    assert!(!failed.ok && failed.sample.exit_code == Some(3));
    assert!(failed.output_end(3).contains("warn"));
    workload.allow_failure = true;
    let allowed =
        self::run(&project, &RunSpec::new(&sandbox.root, &workload, Hygiene::checkout(), &out), &NoProgress).unwrap();
    assert!(allowed.ok && allowed.sample.exit_code == Some(3), "a non-zero exit is part of this workload");
}

#[test]
fn the_workload_runs_in_its_folder_with_its_input_closed() {
    let python = need_python!();
    let sandbox = Sandbox::new(&[(
        "sub/where.py",
        "import os, sys\nprint(os.path.basename(os.getcwd()))\nprint(len(sys.stdin.read()))\n",
    )]);
    let project = sandbox.bare_project(Config::default());
    let mut workload = Workload::new("where", py(&python, "where.py", &[]));
    workload.cwd = Some("sub".into());
    let out = sandbox.work.join("o");
    let run = run(&project, &RunSpec::new(&sandbox.root, &workload, Hygiene::checkout(), &out), &NoProgress).unwrap();
    assert!(run.ok, "reading the input must end at once: {}", run.output_end(5));
    assert_eq!(read_in(&out, "stdout.txt").lines().collect::<Vec<_>>(), ["sub", "0"]);
}

#[test]
fn the_environment_is_built_in_order_and_the_later_one_wins() {
    let python = need_python!();
    let sandbox = Sandbox::new(&[("env.py", ENV_PY)]);
    let project = sandbox.project(Config::default(), json!({}));
    let keys =
        ["NO_COLOR", "PYTHONUNBUFFERED", "FAST_ANYTHING_TEST_TREE", "FAST_ANYTHING_DISABLE", "FAST_PROBE_SPEC", "TERM"];
    let mut workload = Workload::new("env", py(&python, "env.py", &keys));
    let out = sandbox.work.join("o");
    let go = |workload: &Workload, extra: &[(&str, &str)], probe: Option<ProbeSpec>| {
        let mut spec = RunSpec::new(&sandbox.root, workload, Hygiene::checkout(), &out);
        spec.env = extra.iter().map(|(k, v)| ((*k).to_string(), (*v).to_string())).collect();
        spec.probe = probe;
        let run = run(&project, &spec, &NoProgress).unwrap();
        assert!(run.ok, "{}", run.output_end(5));
        env_of(&run)
    };

    // the hermetic defaults, then what the language asks for
    let seen = go(&workload, &[], None);
    assert_eq!(seen["NO_COLOR"], "1");
    assert_eq!(seen["PYTHONUNBUFFERED"], "1");
    assert_eq!(seen["TERM"], "dumb");
    assert_eq!(seen["FAST_ANYTHING_TEST_TREE"], sandbox.root.display().to_string());
    assert_eq!(seen["FAST_PROBE_SPEC"], Value::Null, "the probe is not on unless this run asks for it");

    // the workload's own, then this run's
    workload.env.insert("NO_COLOR".into(), "0".into());
    workload.env.insert("FAST_ANYTHING_TEST_TREE".into(), "from the workload".into());
    workload.env.insert("FAST_ANYTHING_DISABLE".into(), "1".into());
    let seen = go(&workload, &[], None);
    assert_eq!(
        (seen["NO_COLOR"].as_str(), seen["FAST_ANYTHING_TEST_TREE"].as_str()),
        (Some("0"), Some("from the workload"))
    );
    assert_eq!(seen["FAST_ANYTHING_DISABLE"], "1", "a variable of ours is kept when the run sets it");
    let seen = go(&workload, &[("NO_COLOR", "2"), ("FAST_PROBE_SPEC", "by the caller")], None);
    assert_eq!(seen["NO_COLOR"], "2");
    assert_eq!(seen["FAST_PROBE_SPEC"], "by the caller");

    // the probe's environment comes last
    let seen = go(&workload, &[("FAST_PROBE_SPEC", "by the caller")], Some(ProbeSpec::default()));
    assert_eq!(seen["FAST_PROBE_SPEC"], out.join("spec.json").display().to_string());
}

#[test]
fn a_workload_that_runs_out_of_time_is_stopped_with_everything_it_started() {
    let python = need_python!();
    let sandbox = Sandbox::new(&[
        ("beat.py", "import sys, time\nwhile True:\n    open(sys.argv[1], 'a').write('x')\n    time.sleep(0.05)\n"),
        (
            "parent.py",
            "import subprocess, sys, time\nsubprocess.Popen([sys.executable, 'beat.py', 'beat.txt'])\ntime.sleep(60)\n",
        ),
    ]);
    let project = sandbox.bare_project(Config::default());
    let mut workload = Workload::new("slow", py(&python, "parent.py", &[]));
    workload.timeout = Some(Seconds(2.0));
    workload.allow_failure = true;
    let out = sandbox.work.join("o");

    let began = Instant::now();
    let run = run(&project, &RunSpec::new(&sandbox.root, &workload, Hygiene::checkout(), &out), &NoProgress).unwrap();

    assert!(run.sample.timed_out && !run.ok, "running out of time is never ok, even when failure is allowed");
    assert!(run.problems.iter().any(|p| p.contains("ran out of time")));
    assert!(began.elapsed() < Duration::from_secs(30));
    let beat = sandbox.root.join("beat.txt");
    let size = || std::fs::metadata(&beat).map(|m| m.len()).unwrap_or(0);
    assert!(size() > 0, "the child started");
    std::thread::sleep(Duration::from_millis(400));
    let before = size();
    std::thread::sleep(Duration::from_millis(600));
    assert_eq!(before, size(), "the child is still writing: the tree was not killed");
}

const INNER: &str = "FAST_ANYTHING_TEST_INNER";
const MARKER: &str = "WORKLOAD-LINE-7731";

/// Runs only when the test below starts it: it runs a workload that prints, in a process of its own.
#[test]
#[ignore = "started by a_workload_never_prints_on_our_own_output"]
fn inner_run_a_workload_that_prints() {
    if std::env::var_os(INNER).is_none() {
        return;
    }
    let python = need_python!();
    let sandbox = Sandbox::new(&[(
        "loud.py",
        &format!("import sys\nprint('{MARKER}')\nsys.stderr.write('{MARKER}\\n')\nsys.stdout.flush()\n"),
    )]);
    let project = sandbox.bare_project(Config::default());
    let workload = Workload::new("loud", py(&python, "loud.py", &[]));
    let out = sandbox.work.join("o");
    let run = run(&project, &RunSpec::new(&sandbox.root, &workload, Hygiene::checkout(), &out), &NoProgress).unwrap();
    assert!(read_in(&out, "stdout.txt").contains(MARKER) && read_in(&out, "stderr.txt").contains(MARKER));
    assert!(run.ok);
}

#[test]
fn a_workload_never_prints_on_our_own_output() {
    let _python = need_python!();
    let exe = std::env::current_exe().unwrap();
    let out = std::process::Command::new(exe)
        .args(["--exact", "run::tests::inner_run_a_workload_that_prints", "--include-ignored", "--nocapture"])
        .env(INNER, "1")
        .output()
        .unwrap();
    let said = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert!(said.contains("1 passed"), "the inner test did not run: {said}");
    assert!(!said.contains(MARKER), "the workload's output reached ours: {said}");
}

// ------------------------------------------------------------------ hygiene

#[test]
fn moving_the_branch_alone_invalidates_a_clean_checkout() {
    let sandbox = Sandbox::new(&[("library.txt", "first")]);
    let root = &sandbox.root;
    let first = sandbox.git(&["rev-parse", "HEAD"]);
    sandbox.write("library.txt", "second");
    sandbox.commit("second");
    restore_tracked(root, None, None, &NoProgress).unwrap();
    let before = indexed_state(root).unwrap();

    std::thread::sleep(Duration::from_millis(30));
    sandbox.git(&["update-ref", "refs/heads/main", &first]);
    assert_eq!(Stamp::of(&root.join(".git/HEAD")), Some(before.head));
    assert_eq!(Stamp::of(&root.join(".git/index")), Some(before.index));
    assert!(recorded_state(root).is_none());
    restore_tracked(root, None, None, &NoProgress).unwrap();
    assert_eq!(read_in(root, "library.txt"), "first");
    assert!(sandbox.git(&["diff-index", "--cached", "--name-only", "HEAD"]).is_empty());
}

#[test]
fn packed_refs_leave_the_commit_to_git_but_still_expose_hidden_writes() {
    let sandbox = Sandbox::new(&[("library.txt", "safe")]);
    let root = &sandbox.root;
    sandbox.git(&["pack-refs", "--all", "--prune"]);
    restore_tracked(root, None, None, &NoProgress).unwrap();
    assert!(recorded_state(root).is_none());
    let file = root.join("library.txt");
    let modified = std::fs::metadata(&file).unwrap().modified().unwrap();
    std::thread::sleep(Duration::from_millis(30));
    sandbox.write("library.txt", "oops");
    std::fs::File::options().write(true).open(&file).unwrap().set_modified(modified).unwrap();
    restore_tracked(root, None, None, &NoProgress).unwrap();
    assert_eq!(read_in(root, "library.txt"), "safe");
    sandbox.git(&["checkout", "--detach", "-q"]);
    assert!(matches!(HeadRef::read(root), Some(HeadRef::Detached)));
}

#[test]
fn all_hidden_rewrites_are_restored_alongside_visible_changes_before_inventory() {
    let sandbox = Sandbox::new(&[("first", "safe"), ("second", "safe"), ("gone", "original")]);
    let root = &sandbox.root;
    restore_tracked(root, None, None, &NoProgress).unwrap();
    std::thread::sleep(Duration::from_millis(30));
    for name in ["first", "second"] {
        let file = root.join(name);
        let modified = std::fs::metadata(&file).unwrap().modified().unwrap();
        sandbox.write(name, "oops");
        std::fs::File::options().write(true).open(&file).unwrap().set_modified(modified).unwrap();
    }
    std::fs::remove_file(root.join("gone")).unwrap();
    sandbox.write("scratch.txt", "extra");
    sandbox.write(".fast-task/brief.md", "ignored");
    let files = restore_tracked(root, Some(&[]), None, &NoProgress).unwrap().unwrap();
    assert_eq!(files, ["scratch.txt".to_string()].into());
    assert_eq!(read_in(root, "first"), "safe");
    assert_eq!(read_in(root, "second"), "safe");
    assert_eq!(read_in(root, "gone"), "original");
}

#[test]
fn a_same_length_rewrite_with_the_original_timestamp_is_put_back() {
    let sandbox = Sandbox::new(&[("library.txt", "safe")]);
    // The cache belongs to standalone checkouts with their own .git directory.
    let copy = sandbox.root.clone();
    let file = copy.join("library.txt");
    restore_tracked(&copy, Some(&[]), None, &NoProgress).unwrap();
    let state = recorded_state(&copy).expect("a clean checkout is recorded");
    let original = std::fs::metadata(&file).unwrap().modified().unwrap();
    std::fs::write(&file, "oops").unwrap();
    std::fs::File::options().write(true).open(&file).unwrap().set_modified(original).unwrap();
    assert!(!tracked_changes(&copy, &state).is_empty(), "equal size and mtime hid a content change");
    restore_tracked(&copy, Some(&[]), None, &NoProgress).unwrap();
    assert_eq!(read_in(&copy, "library.txt"), "safe");
}

#[test]
fn revealing_a_hard_link_never_retimes_the_other_file() {
    let sandbox = Sandbox::new(&[("data.txt", "orig")]);
    let root = &sandbox.root;
    let tracked = root.join("data.txt");
    let outside = sandbox.work.join("other.txt");
    restore_tracked(root, None, None, &NoProgress).unwrap();
    let original = tracked.metadata().unwrap().modified().unwrap();
    std::thread::sleep(Duration::from_millis(30));
    std::fs::write(&outside, "edit").unwrap();
    std::fs::File::options().write(true).open(&outside).unwrap().set_modified(original).unwrap();
    std::fs::remove_file(&tracked).unwrap();
    std::fs::hard_link(&outside, &tracked).unwrap();

    let result = restore_tracked(root, None, None, &NoProgress);
    assert_eq!(outside.metadata().unwrap().modified().unwrap(), original);
    assert_eq!(std::fs::read(&outside).unwrap(), b"edit");
    assert!(result.unwrap_err().to_string().contains("exactly one link"));
}

#[test]
fn revealing_a_link_never_retimes_its_target() {
    let sandbox = Sandbox::new(&[("data.txt", "orig")]);
    let outside = sandbox.work.join("other.txt");
    std::fs::write(&outside, "edit").unwrap();
    let original = outside.metadata().unwrap().modified().unwrap();
    let dir = sandbox.root.join("mounted");
    if fa_sys::fs::link_dir(&sandbox.work, &dir).unwrap() == fa_sys::fs::Linked::Link {
        assert!(reveal(&sandbox.root, "mounted/other.txt").is_err());
    }
    let leaf = sandbox.root.join("leaf");
    #[cfg(unix)]
    let linked = std::os::unix::fs::symlink(&outside, &leaf);
    #[cfg(windows)]
    let linked = std::os::windows::fs::symlink_file(&outside, &leaf);
    // Creating a file symlink can require developer mode on Windows.
    if linked.is_ok() {
        assert!(reveal(&sandbox.root, "leaf").is_err());
    }
    assert_eq!(outside.metadata().unwrap().modified().unwrap(), original);
    assert_eq!(std::fs::read(&outside).unwrap(), b"edit");
}

// Git for Windows can compare mtimes in whole seconds even if the index
// records nanoseconds. Make the file older than the index so Git won't
// rescue the test by re-reading entries written in the index's own second.
#[cfg(windows)]
fn same_second_rewrite(first_run: bool) {
    let sandbox = Sandbox::new(&[("README", "test")]);
    let root = &sandbox.root;
    let file = root.join("data.txt");
    let change = |bytes: &str, millis| {
        std::fs::write(&file, bytes).unwrap();
        let time = std::time::UNIX_EPOCH + Duration::from_secs(1_600_000_000) + Duration::from_millis(millis);
        std::fs::File::options().write(true).open(&file).unwrap().set_modified(time).unwrap();
        assert_eq!(std::fs::metadata(&file).unwrap().modified().unwrap(), time);
    };
    change("orig", 125);
    sandbox.commit("known mtime before the index");
    if first_run {
        std::thread::sleep(Duration::from_millis(30));
        std::fs::write(root.join(".git").join(fa_sys::git::SEAL), "").unwrap();
        assert!(fa_sys::git::Sealed::of(root).unwrap().complete);
    } else {
        restore_tracked(root, None, None, &NoProgress).unwrap();
        assert!(recorded_state(root).is_some());
    }

    change("edit", 750);
    restore_tracked(root, None, None, &NoProgress).unwrap();
    assert_eq!(read_in(root, "data.txt"), "orig");
    let state = recorded_state(root).expect("recorded after restoration");
    assert!(tracked_changes(root, &state).is_empty());
    restore_tracked(root, None, None, &NoProgress).unwrap();
    assert_eq!(read_in(root, "data.txt"), "orig");
}

#[cfg(windows)]
#[test]
fn same_second_edit_is_restored_on_a_recorded_copy() {
    same_second_rewrite(false);
}

#[cfg(windows)]
#[test]
fn same_second_edit_is_restored_on_the_first_run_of_a_sealed_copy() {
    same_second_rewrite(true);
}

#[test]
fn a_sealed_copy_is_known_clean_without_git_until_a_file_is_touched() {
    let sandbox = Sandbox::new(&[("library.txt", "safe"), ("src/other.txt", "same")]);
    let copy = sandbox.root.clone();
    let seal = copy.join(".git").join(fa_sys::git::SEAL);
    std::thread::sleep(std::time::Duration::from_millis(30));
    std::fs::write(&seal, "").unwrap();
    let sealed = fa_sys::git::Sealed::of(&copy).unwrap();
    let total = sealed.files.len();
    if sealed.files.is_empty() {
        return; // a file system without change times
    }
    assert!(sealed.complete);
    let before = restore_tracked(&copy, Some(&[]), None, &NoProgress).unwrap().expect("an inventory");
    assert!(!before.contains("library.txt"));
    assert_eq!(recorded_state(&copy).expect("recorded from the seal").tracked.len(), total);

    // In another process nothing is recorded yet. A rewrite that hides from Git is still put back.
    forget_clean(&copy);
    std::thread::sleep(std::time::Duration::from_millis(30));
    let file = copy.join("library.txt");
    let original = std::fs::metadata(&file).unwrap().modified().unwrap();
    std::fs::write(&file, "oops").unwrap();
    std::fs::File::options().write(true).open(&file).unwrap().set_modified(original).unwrap();
    restore_tracked(&copy, Some(&[]), None, &NoProgress).unwrap();
    assert_eq!(read_in(&copy, "library.txt"), "safe");

    // The seal is now older than that file. The next run must not take it for touched once more,
    // write it again and ask Git for ever.
    let state = recorded_state(&copy).expect("recorded after the file was put back");
    assert!(tracked_changes(&copy, &state).is_empty());
    let written = Stamp::of(&file);
    restore_tracked(&copy, Some(&[]), None, &NoProgress).unwrap();
    assert_eq!(Stamp::of(&file), written);
    // And a rewrite that hides from Git is still found.
    std::fs::write(&file, "oops").unwrap();
    std::fs::File::options().write(true).open(&file).unwrap().set_modified(original).unwrap();
    restore_tracked(&copy, Some(&[]), None, &NoProgress).unwrap();
    assert_eq!(read_in(&copy, "library.txt"), "safe");
}

#[test]
fn a_copy_where_a_file_was_put_back_keeps_byte_code_like_any_other() {
    let python = need_python!();
    let module = |x: &str| format!("X = {x}\n{}", "def f(a):\n    return [a, a, a]\n".repeat(300));
    let main =
        "import os, sys\nimport mod\nprint(mod.X, os.path.exists(mod.__spec__.cached), sys.dont_write_bytecode)\n";
    let sandbox = Sandbox::new(&[("mod.py", &module("1")), ("main.py", main)]);
    let mut project = sandbox.bare_project(Config::default());
    project.bytecode = Some(sandbox.work.join("pyc"));
    // The seal the app leaves: from here on a file that is written is one it does not know.
    let copy = sandbox.root.clone();
    std::thread::sleep(std::time::Duration::from_millis(30));
    std::fs::write(copy.join(".git").join(fa_sys::git::SEAL), "").unwrap();
    std::thread::sleep(std::time::Duration::from_millis(30));
    let workload = Workload::new("main", py(&python, "main.py", &[]));
    let go = |name: &str| {
        let out = sandbox.work.join(name);
        let run = run(&project, &RunSpec::new(&copy, &workload, Hygiene::copy(), &out), &NoProgress).unwrap();
        assert!(run.ok, "{}", run.output_end(5));
        (read_in(&out, "stdout.txt").trim().to_string(), run.bytecode)
    };
    let fine = ("1 True False".to_string(), true);
    assert_eq!(go("first"), fine);
    // A planted bug of the same size, its byte code, and the original text again, within one second.
    std::fs::write(copy.join("mod.py"), module("2")).unwrap();
    let state = recorded_state(&copy).unwrap();
    assert!(!tracked_changes(&copy, &state).is_empty());
    std::fs::write(copy.join("mod.py"), module("1")).unwrap();
    for n in 0..3 {
        assert_eq!(go(&format!("again-{n}")), fine);
        assert!(recorded_state(&copy).is_some_and(|state| tracked_changes(&copy, &state).is_empty()), "run {n}");
    }
}

#[test]
fn byte_code_of_a_changed_file_never_passes_for_that_of_the_original() {
    let python = need_python!();
    // Changes its own module, loads the change in another process and ends: all within a second.
    let main = "import subprocess, sys\nimport mod\nprint(mod.X)\nsys.stdout.flush()\nopen('mod.py', 'w', newline='').write('X = 2\\n')\nsubprocess.run([sys.executable, '-c', 'import mod'])\n";
    let sandbox = Sandbox::new(&[("mod.py", "X = 1\n"), ("main.py", main)]);
    let mut project = sandbox.bare_project(Config::default());
    project.bytecode = Some(sandbox.work.join("pyc"));
    let workload = Workload::new("main", py(&python, "main.py", &[]));
    for n in 0..4 {
        let out = sandbox.work.join(format!("run-{n}"));
        let run = run(&project, &RunSpec::new(&sandbox.root, &workload, Hygiene::copy(), &out), &NoProgress).unwrap();
        assert!(run.ok, "{}", run.output_end(5));
        assert_eq!(read_in(&out, "stdout.txt").trim(), "1", "run {n}");
    }
}

const BUMP_PY: &str = "import os\nopen('data.txt', 'a').write('x')\nprint(open('data.txt').read().strip())\nprint(os.path.exists('gone.txt'))\nif os.path.exists('gone.txt'):\n    os.remove('gone.txt')\nopen('scratch.txt', 'a').write('s')\n";

#[test]
fn in_a_copy_tracked_files_are_put_back_and_in_a_checkout_they_are_left_alone() {
    let python = need_python!();
    let sandbox = Sandbox::new(&[("data.txt", "orig"), ("gone.txt", "here"), ("bump.py", BUMP_PY)]);
    let project = sandbox.bare_project(Config::default());
    let copy = sandbox.copy("copy");
    let workload = Workload::new("bump", py(&python, "bump.py", &[]));
    let go = |tree: &Path, hygiene: Hygiene, name: &str| {
        let out = sandbox.work.join(name);
        let run = run(&project, &RunSpec::new(tree, &workload, hygiene, &out), &NoProgress).unwrap();
        assert!(run.ok, "{}", run.output_end(5));
        std::fs::read_to_string(&run.stdout).unwrap().lines().map(str::to_string).collect::<Vec<_>>()
    };

    // In the copy every run starts from the commit, also when the file was deleted.
    assert_eq!(go(&copy, Hygiene::copy(), "c1"), ["origx", "True"]);
    assert_eq!(go(&copy, Hygiene::copy(), "c2"), ["origx", "True"]);
    assert_eq!(read_in(&copy, "scratch.txt"), "ss", "a file git does not track is not touched");
    assert!(Tree::open(&copy).changed_paths("HEAD").unwrap().contains(&"data.txt".to_string()));

    // In the user's own checkout nothing of theirs is touched.
    assert_eq!(go(&sandbox.root, Hygiene::checkout(), "k1"), ["origx", "True"]);
    assert_eq!(go(&sandbox.root, Hygiene::checkout(), "k2"), ["origxx", "False"]);
    assert_eq!(read_in(&sandbox.root, "data.txt"), "origxx");
    use fa_sys::git::Tree;
}

const WRITE_OUT_PY: &str = "import os\nprint('existed' if os.path.exists('out/r.txt') else 'new')\nos.makedirs('out', exist_ok=True)\nopen('out/r.txt', 'w').write('payload')\nif len(__import__('sys').argv) > 1:\n    open('out/big.bin', 'wb').write(b'0' * (65 * 1024 * 1024))\n";

#[test]
fn outputs_are_removed_before_a_run_and_saved_after_it() {
    let python = need_python!();
    let sandbox = Sandbox::new(&[("write_out.py", WRITE_OUT_PY)]);
    let project = sandbox.bare_project(Config::default());
    let copy = sandbox.copy("copy");
    let mut workload = Workload::new("out", py(&python, "write_out.py", &["big"]));
    workload.outputs = vec!["out/**".into()];
    let go = |tree: &Path, hygiene: Hygiene, name: &str| {
        let out = sandbox.work.join(name);
        let mut spec = RunSpec::new(tree, &workload, hygiene, &out);
        spec.save_outputs = true;
        let run = run(&project, &spec, &NoProgress).unwrap();
        assert!(run.ok, "{}", run.output_end(5));
        (read_in(&out, "stdout.txt").trim().to_string(), run.outputs, out)
    };

    let (first, outputs, out) = go(&copy, Hygiene::copy(), "c1");
    assert_eq!(first, "new");
    assert_eq!(outputs.iter().map(|o| o.path.as_str()).collect::<Vec<_>>(), ["out/big.bin", "out/r.txt"]);
    let small = &outputs[1];
    assert_eq!((small.size, small.hash.clone()), (7, fa_sys::fs::hash_bytes(b"payload")));
    assert_eq!(std::fs::read_to_string(small.saved.as_ref().unwrap()).unwrap(), "payload");
    assert_eq!(small.saved.as_ref().unwrap(), &out.join("outputs").join("out").join("r.txt"));
    let big = &outputs[0];
    assert_eq!(big.size, 65 * 1024 * 1024);
    assert!(big.saved.is_none() && !big.hash.is_empty(), "a file that big is hashed and not copied");

    let (second, again, _) = go(&copy, Hygiene::copy(), "c2");
    assert_eq!(second, "new", "the file of the first run was removed");
    assert_eq!(again[1].hash, small.hash);

    let (third, _, _) = go(&sandbox.root, Hygiene::checkout(), "k1");
    let (fourth, _, _) = go(&sandbox.root, Hygiene::checkout(), "k2");
    assert_eq!((third.as_str(), fourth.as_str()), ("new", "existed"), "a checkout keeps its files");
}

#[test]
fn outputs_inside_a_linked_folder_are_never_removed() {
    let python = need_python!();
    let sandbox = Sandbox::new(&[("noop.py", "print('ok')\n")]);
    write_in(&sandbox.root, "data/keep.db", "the user's database");
    let project = sandbox.bare_project(Config::default());
    let copy = sandbox.copy("copy");
    fa_sys::fs::link_dir(&sandbox.root.join("data"), &copy.join("data")).unwrap();
    assert_eq!(read_in(&copy, "data/keep.db"), "the user's database");
    let mut workload = Workload::new("noop", py(&python, "noop.py", &[]));
    workload.outputs = vec!["data/*.db".into(), "data/keep.db".into()];
    let out = sandbox.work.join("o");

    let run = run(&project, &RunSpec::new(&copy, &workload, Hygiene::copy(), &out), &NoProgress).unwrap();

    assert!(run.ok);
    assert_eq!(read_in(&sandbox.root, "data/keep.db"), "the user's database");
    assert!(run.problems.iter().any(|p| p.contains("linked folder")), "{:?}", run.problems);
}

#[test]
fn reset_commands_run_before_the_workload_and_state_commands_after_it() {
    let python = need_python!();
    let sandbox = Sandbox::new(&[("noop.py", "open('db.txt', 'w').write('rows: 3\\n')\n")]);
    let project = sandbox.bare_project(Config::default());
    let mut workload = Workload::new("db", py(&python, "noop.py", &[]));
    workload.reset = vec![py_code(&python, "open('reset-marker.txt', 'a').write('r')")];
    workload.state = vec![
        py_code(&python, "print(open('db.txt').read().strip())"),
        py_code(&python, "import sys; print('partial'); sys.exit(2)"),
        Cmd::Argv(vec!["definitely-not-a-program-xyz".into()]),
    ];
    let out = sandbox.work.join("o");
    let go = |workload: &Workload, hygiene: Hygiene, state: bool| {
        let mut spec = RunSpec::new(&sandbox.root, workload, hygiene, &out);
        spec.run_state = state;
        run(&project, &spec, &NoProgress)
    };

    let first = go(&workload, Hygiene::checkout(), true).unwrap();
    go(&workload, Hygiene::checkout(), false).unwrap();
    assert_eq!(read_in(&sandbox.root, "reset-marker.txt"), "rr", "the reset ran before each run");
    assert_eq!(first.state.len(), 3);
    assert!(first.state[0].ok && first.state[0].text.trim() == "rows: 3");
    assert!(!first.state[1].ok && first.state[1].text.contains("partial"));
    assert!(!first.state[2].ok && first.state[2].text.contains("could not run"), "{}", first.state[2].text);
    assert!(go(&workload, Hygiene::checkout(), false).unwrap().state.is_empty(), "state only when asked");

    let skipped = Hygiene { run_reset: false, ..Hygiene::checkout() };
    go(&workload, skipped, false).unwrap();
    assert_eq!(read_in(&sandbox.root, "reset-marker.txt"), "rrr");

    workload.reset = vec![py_code(&python, "import sys; sys.stderr.write('no database\\n'); sys.exit(4)")];
    let _ = std::fs::remove_file(out.join("stdout.txt"));
    let err = go(&workload, Hygiene::checkout(), false).unwrap_err();
    let fault = Fault::of(&err).unwrap();
    assert_eq!(fault.code, "reset-failed");
    assert!(fault.message.contains("no database") && fault.hint.is_some());
    assert!(!out.join("stdout.txt").exists(), "the workload did not run");
}

// ------------------------------------------------------------------ probes

#[test]
fn a_probed_run_writes_the_spec_and_reads_every_report() {
    let python = need_python!();
    let sandbox = Sandbox::new(&[
        ("child.py", "pass\n"),
        ("two.py", "import subprocess, sys\nsubprocess.run([sys.executable, 'child.py'])\n"),
    ]);
    let canned = json!({
        "profile": {"report": {"functions": [{"file": "a.py", "name": "f", "project": true, "total_s": 0.5}]}},
        "capture": {"report": {"calls_seen": {"a.py::f": 3}}, "cases": [{"id": "x", "target": "a.py::f"}]},
    });
    let detection = Detection { exclude: vec!["gen/**".into()], ..Detection::default() };
    let project = fa_core::Project::new(&sandbox.root, Config::default(), vec![fake(canned, detection)]);
    let workload = Workload::new("two", py(&python, "two.py", &[]));
    let out = sandbox.work.join("o");
    write_in(&out, "probe-1.json", "{\"pid\": 1}");
    write_in(&out, "cases-1.jsonl", "{}\n");
    write_in(&out, "stop", "left over");
    let mut spec = RunSpec::new(&sandbox.root, &workload, Hygiene::checkout(), &out);
    spec.probe = Some(ProbeSpec::default());

    let run = run(&project, &spec, &NoProgress).unwrap();

    assert!(run.ok);
    assert_eq!(run.reports.len(), 2, "the workload and the process it started both report");
    assert!(run.reports.iter().all(|r| r.functions.len() == 1 && r.pid != 1));
    assert!(!out.join("stop").exists() && run.case_files.is_empty(), "nothing left over is read");
    let written: ProbeSpec = serde_json::from_str(&read_in(&out, "spec.json")).unwrap();
    assert_eq!(written.root, sandbox.root.display().to_string());
    assert_eq!(written.out_dir, out.display().to_string());
    assert_eq!(written.exclude, ["gen/**"], "the project's excludes unless the spec has its own");
    assert_eq!(written.stop_file, None, "only servers get a stop file");

    let mut spec = RunSpec::new(&sandbox.root, &workload, Hygiene::checkout(), &out);
    spec.probe = Some(ProbeSpec {
        exclude: vec!["mine/**".into()],
        mode: fa_core::protocol::ProbeMode::Capture,
        ..ProbeSpec::default()
    });
    let run = self::run(&project, &spec, &NoProgress).unwrap();
    let written: ProbeSpec = serde_json::from_str(&read_in(&out, "spec.json")).unwrap();
    assert_eq!(written.exclude, ["mine/**"]);
    assert_eq!(run.case_files.len(), 2);
    assert!(run.case_files.iter().all(|f| f.file_name().unwrap().to_string_lossy().starts_with("cases-")));
}

#[test]
fn a_report_that_cannot_be_read_is_a_problem_and_not_an_error() {
    let python = need_python!();
    let sandbox = Sandbox::new(&[("noop.py", "pass\n")]);
    let project = sandbox.project(Config::default(), json!({"profile": {"report": {"functions": "not a list"}}}));
    let workload = Workload::new("noop", py(&python, "noop.py", &[]));
    let out = sandbox.work.join("o");
    let mut spec = RunSpec::new(&sandbox.root, &workload, Hygiene::checkout(), &out);
    spec.probe = Some(ProbeSpec::default());
    let run = run(&project, &spec, &NoProgress).unwrap();
    assert!(run.ok && run.reports.is_empty());
    assert_eq!(run.problems.len(), 1);
    assert!(run.problems[0].contains("probe-") && run.problems[0].contains("could not be read"), "{:?}", run.problems);
}

// ------------------------------------------------------------------ servers

fn server_sandbox() -> Sandbox {
    Sandbox::new(&[("server.py", SERVER_PY), ("drive.py", DRIVE_PY)])
}

fn server(python: &str, port: u16, wait: &str) -> Workload {
    let mut workload = Workload::new("api", py(python, "server.py", &[&port.to_string(), wait]));
    workload.kind = WorkloadKind::Server;
    workload.drive = Some(py(python, "drive.py", &[&port.to_string()]));
    workload
}

#[test]
fn a_server_with_a_ready_line_is_driven_and_stopped() {
    let python = need_python!();
    let sandbox = server_sandbox();
    let project = sandbox.bare_project(Config::default());
    let port = free_port();
    let mut workload = server(&python, port, "0");
    workload.ready_line = Some("READY on \\d+".into());
    let out = sandbox.work.join("o");

    let run = run(&project, &RunSpec::new(&sandbox.root, &workload, Hygiene::checkout(), &out), &NoProgress).unwrap();

    assert!(run.ok, "{:?} {}", run.problems, run.output_end(5));
    assert_eq!(
        read_in(&sandbox.root, "hits.txt").lines().collect::<Vec<_>>(),
        ["/a", "/b"],
        "only the drive called it"
    );
    assert!(run.sample.wall_s > 0.0 && run.sample.exit_code == Some(0));
    assert_eq!(run.peak_resident_bytes.is_some_and(|bytes| bytes > 0), cfg!(windows));
    assert!(read_in(&out, "stdout.txt").contains("READY on"));
    eventually("the server is gone", || !listening(port));
}

#[test]
fn a_server_with_a_ready_url_is_polled_until_it_answers_any_status() {
    let python = need_python!();
    let sandbox = server_sandbox();
    let project = sandbox.bare_project(Config::default());
    let port = free_port();
    let mut workload = server(&python, port, "0.8");
    workload.ready = Some(format!("http://127.0.0.1:{port}/missing"));
    let out = sandbox.work.join("o");

    let run = run(&project, &RunSpec::new(&sandbox.root, &workload, Hygiene::checkout(), &out), &NoProgress).unwrap();

    assert!(run.ok, "{:?} {}", run.problems, run.output_end(5));
    let hits = read_in(&sandbox.root, "hits.txt");
    let hits: Vec<&str> = hits.lines().collect();
    assert_eq!(hits.first(), Some(&"/missing"), "a 404 counts as an answer: {hits:?}");
    assert_eq!(&hits[hits.len() - 2..], ["/a", "/b"]);
    assert!(run.sample.wall_s < 5.0, "the drive's time, not the start-up wait: {}", run.sample.wall_s);
    eventually("the server is gone", || !listening(port));
}

#[test]
fn both_ready_signals_must_come_when_both_are_set() {
    let python = need_python!();
    let sandbox = server_sandbox();
    let project = sandbox.bare_project(Config::default());
    let port = free_port();
    let mut workload = server(&python, port, "0");
    workload.ready = Some(format!("http://127.0.0.1:{port}/"));
    workload.ready_line = Some("READY".into());
    let out = sandbox.work.join("o");
    let run = run(&project, &RunSpec::new(&sandbox.root, &workload, Hygiene::checkout(), &out), &NoProgress).unwrap();
    assert!(run.ok, "{:?}", run.problems);
}

#[test]
fn a_probed_server_is_stopped_through_the_stop_file_so_every_process_reports() {
    let python = need_python!();
    let sandbox = server_sandbox();
    let project = sandbox.project(
        Config::default(),
        json!({"profile": {"report": {"functions": [{"file": "server.py", "name": "handle", "project": true}]}}}),
    );
    let port = free_port();
    let mut workload = server(&python, port, "0");
    workload.ready_line = Some("READY".into());
    let out = sandbox.work.join("o");
    let mut spec = RunSpec::new(&sandbox.root, &workload, Hygiene::checkout(), &out);
    spec.probe = Some(ProbeSpec::default());

    let run = run(&project, &spec, &NoProgress).unwrap();

    assert!(run.ok, "{:?}", run.problems);
    assert_eq!(run.reports.len(), 1, "a killed server writes no report: this one was asked to end");
    assert!(run.problems.is_empty(), "it ended by itself, nobody had to kill it: {:?}", run.problems);
    let written: ProbeSpec = serde_json::from_str(&read_in(&out, "spec.json")).unwrap();
    assert_eq!(written.stop_file.as_deref(), Some(out.join("stop").display().to_string().as_str()));
    assert!(out.join("stop").exists());
    eventually("the server is gone", || !listening(port));
}

#[test]
fn a_server_without_a_ready_signal_is_given_a_moment_and_then_left_up_for_its_duration() {
    let python = need_python!();
    let sandbox = server_sandbox();
    let project = sandbox.bare_project(Config::default());
    let port = free_port();
    let mut workload = server(&python, port, "0");
    workload.drive = None;
    workload.duration = Some(Seconds(0.6));
    let out = sandbox.work.join("o");
    let spec = RunSpec::new(&sandbox.root, &workload, Hygiene::checkout(), &out);

    let run = run_with(&project, &spec, &NoProgress, &quick()).unwrap();

    assert!(run.ok, "{:?}", run.problems);
    assert!(run.sample.wall_s >= 0.55 && run.sample.wall_s < 3.0, "{}", run.sample.wall_s);
    eventually("the server is gone", || !listening(port));
}

#[test]
fn a_server_that_never_gets_ready_is_a_fault_with_the_end_of_its_output() {
    let python = need_python!();
    let sandbox = server_sandbox();
    let project = sandbox.bare_project(Config::default());
    let port = free_port();
    let mut workload = server(&python, port, "0");
    workload.ready_line = Some("this line never comes".into());
    let out = sandbox.work.join("o");
    let spec = RunSpec::new(&sandbox.root, &workload, Hygiene::checkout(), &out);

    let err = run_with(&project, &spec, &NoProgress, &quick()).unwrap_err();

    let fault = Fault::of(&err).unwrap();
    assert_eq!(fault.code, "server-not-ready");
    assert!(fault.message.contains("READY on"), "the end of its output: {}", fault.message);
    assert!(fault.hint.as_deref().unwrap().contains("ready_line"));
    eventually("the server was killed", || !listening(port));
}

#[test]
fn a_server_that_ends_before_it_is_ready_says_so() {
    let python = need_python!();
    let sandbox = server_sandbox();
    let project = sandbox.bare_project(Config::default());
    let mut workload =
        Workload::new("api", py_code(&python, "import sys; sys.stderr.write('port in use\\n'); sys.exit(3)"));
    workload.kind = WorkloadKind::Server;
    workload.ready_line = Some("READY".into());
    workload.duration = Some(Seconds(1.0));
    let out = sandbox.work.join("o");
    let err =
        run(&project, &RunSpec::new(&sandbox.root, &workload, Hygiene::checkout(), &out), &NoProgress).unwrap_err();
    let fault = Fault::of(&err).unwrap();
    assert_eq!(fault.code, "server-not-ready");
    assert!(fault.message.contains("exited with code 3") && fault.message.contains("port in use"), "{}", fault.message);
}

#[test]
fn a_ready_setting_that_cannot_be_used_is_refused_before_anything_starts() {
    let python = need_python!();
    let sandbox = server_sandbox();
    let project = sandbox.bare_project(Config::default());
    let port = free_port();
    let out = sandbox.work.join("o");
    let fault_of = |ready: Option<&str>, line: Option<&str>| {
        let mut workload = server(&python, port, "0");
        workload.ready = ready.map(str::to_string);
        workload.ready_line = line.map(str::to_string);
        let err =
            run(&project, &RunSpec::new(&sandbox.root, &workload, Hygiene::checkout(), &out), &NoProgress).unwrap_err();
        Fault::of(&err).unwrap().clone()
    };
    let https = fault_of(Some("https://localhost:8443/health"), None);
    assert_eq!(https.code, "ready-url-unsupported");
    assert!(https.hint.unwrap().contains("ready_line"));
    assert_eq!(fault_of(Some("ftp://x/y"), None).code, "ready-url-unsupported");
    assert_eq!(fault_of(Some("http://host:notaport/"), None).code, "bad-ready-url");
    assert_eq!(fault_of(None, Some("(unclosed")).code, "bad-ready-line");
    assert!(!sandbox.root.join("hits.txt").exists() && !listening(port), "nothing was started");
}

#[test]
fn a_drive_command_that_fails_makes_the_run_not_ok_unless_failure_is_allowed() {
    let python = need_python!();
    let sandbox = server_sandbox();
    let project = sandbox.bare_project(Config::default());
    let port = free_port();
    let mut workload = server(&python, port, "0");
    workload.ready_line = Some("READY".into());
    workload.drive = Some(py(&python, "drive.py", &[&port.to_string(), "1"]));
    let out = sandbox.work.join("o");
    let go = |workload: &Workload| {
        run(&project, &RunSpec::new(&sandbox.root, workload, Hygiene::checkout(), &out), &NoProgress).unwrap()
    };
    let run = go(&workload);
    assert!(!run.ok && run.sample.exit_code == Some(1));
    assert!(run.problems.iter().any(|p| p.contains("drive command failed")), "{:?}", run.problems);
    workload.allow_failure = true;
    assert!(go(&workload).ok);
    eventually("the server is gone", || !listening(port));
}

#[test]
fn a_driver_is_stopped_when_its_server_exits() {
    let python = need_python!();
    let sandbox = Sandbox::new(&[]);
    let project = sandbox.bare_project(Config::default());
    let server = py_code(
        &python,
        "import os,time\nprint('READY',flush=True)\nwhile not os.path.exists('started'): time.sleep(0.01)",
    );
    let mut workload = Workload::new("api", server);
    workload.kind = WorkloadKind::Server;
    workload.ready_line = Some("READY".into());
    workload.timeout = Some(Seconds(15.));
    workload.drive = Some(py_code(
        &python,
        "import time; open('started','w').close(); time.sleep(3); open('continued','w').close()",
    ));
    let out = sandbox.work.join("drive");
    let run = run(&project, &RunSpec::new(&sandbox.root, &workload, Hygiene::checkout(), &out), &NoProgress).unwrap();
    assert!(!run.ok);
    assert!(run.problems.iter().any(|p| p.contains("server stopped by itself")), "{:?}", run.problems);
    assert!(sandbox.root.join("started").exists());
    assert!(!sandbox.root.join("continued").exists(), "the driver continued after server exit");
}

#[test]
fn ready_urls_are_read_by_hand() {
    let url = parse_ready_url("HTTP://user@localhost:8080/health?x=1#frag").unwrap();
    assert_eq!((url.host.as_str(), url.port, url.path.as_str()), ("localhost", 8080, "/health?x=1"));
    assert_eq!(url.host_header, "localhost:8080");
    let url = parse_ready_url("http://example.test").unwrap();
    assert_eq!((url.port, url.path.as_str(), url.host_header.as_str()), (80, "/", "example.test"));
    let url = parse_ready_url("http://[::1]:9000?ping").unwrap();
    assert_eq!(
        (url.host.as_str(), url.port, url.path.as_str(), url.host_header.as_str()),
        ("::1", 9000, "/?ping", "[::1]:9000")
    );
    for bad in ["http://", "http://:80/", "http://[::1/", "http://a:99999/", "localhost:80"] {
        assert!(parse_ready_url(bad).is_err(), "{bad}");
    }
}

// ------------------------------------------------------------------ checks and warm-ups

#[test]
fn private_cargo_checks_keep_build_outputs_inside_a_braced_copy() {
    let sandbox = Sandbox::new(&[
        ("{copy}/app/Cargo.toml", "[package]\nname='app'\nversion='0.1.0'\nedition='2021'\n"),
        ("{copy}/app/src/main.rs", "fn main() {}\n"),
    ]);
    let tree = sandbox.root.join("{copy}");
    let project = sandbox.bare_project(Config::default());
    for flags in [&["--target-dir=target"][..], &["--target-dir", "./target/", "--config", "build.build-dir='outside'"]]
    {
        let args = ["cargo", "build", "--offline", "--manifest-path", "app/Cargo.toml"];
        let cmd = Cmd::Argv(args.into_iter().chain(flags.iter().copied()).map(str::to_owned).collect());
        let check = run_check(&project, &tree, &cmd, Duration::from_secs(60), None).unwrap();
        assert!(check.ok, "{}", check.summary);
        assert!(tree.join("target/debug/build").is_dir());
        assert!(!tree.join("outside").exists());
    }
}

#[test]
fn private_cargo_options_respect_custom_paths_and_application_inputs() {
    let end = |args: &[&str]| private_cargo_options(&args.iter().map(|s| s.to_string()).collect::<Vec<_>>());
    assert_eq!(end(&["cargo", "+stable", "b", "--target-dir", "target"]), Some(5));
    assert_eq!(end(&["cargo", "test", "--target-dir=./target", "--", "--config=app"]), Some(3));
    assert_eq!(end(&["cargo", "r", "--target-dir=target", "--bin", "app", "data", "--config=app"]), Some(5));
    for args in [
        &["cargo", "run", "--", "--target-dir=target"][..],
        &["cargo", "run", "+input", "--target-dir", "target"],
        &["cargo", "build", "--config", "--target-dir=target"],
        &["cargo", "build", "--target-dir", "--target-dir=target"],
        &["cargo", "build", "--target-dir=../target"],
        &["cargo", "build", "--target-dir", "target/custom"],
        &["cargo", "build", "--target-dir=target", "--target-dir=custom"],
        &["other", "build", "--target-dir=target"],
    ] {
        assert_eq!(end(args), None, "{args:?}");
    }
}

#[test]
fn a_check_gets_ci_and_reports_the_end_of_its_output_when_it_fails() {
    let python = need_python!();
    let sandbox = Sandbox::new(&[("noop.py", "pass\n")]);
    let project = sandbox.bare_project(Config::default());
    let needs_ci = py_code(
        &python,
        "import os, sys; sys.exit(0 if os.environ.get('CI') == '1' and os.environ.get('NO_COLOR') == '1' else 5)",
    );
    let pass = run_check(&project, &sandbox.root, &needs_ci, Duration::from_secs(60), None).unwrap();
    assert!(pass.ok && pass.summary.is_empty() && pass.sample.exit_code == Some(0));

    let failing =
        py_code(&python, "import sys; print('1 failed'); sys.stderr.write('E assert 1 == 2\\n'); sys.exit(1)");
    let fail = run_check(&project, &sandbox.root, &failing, Duration::from_secs(60), None).unwrap();
    assert!(!fail.ok && fail.summary.contains("assert 1 == 2"), "{}", fail.summary);

    let slow = py_code(&python, "import time; time.sleep(60)");
    let late = run_check(&project, &sandbox.root, &slow, Duration::from_secs(1), None).unwrap();
    assert!(!late.ok && late.sample.timed_out && late.summary.contains("ran out of time"), "{}", late.summary);
}

#[test]
fn a_check_that_cannot_start_is_an_error_and_never_a_pass() {
    let sandbox = Sandbox::new(&[]);
    let project = sandbox.bare_project(Config::default());
    let missing = Cmd::Argv(vec!["definitely-not-a-program-xyz".into()]);
    let err = run_check(&project, &sandbox.root, &missing, Duration::from_secs(5), None).unwrap_err();
    assert_eq!(Fault::of(&err).unwrap().code, "program-not-found");
}

#[test]
fn a_check_can_run_under_the_probe_to_record_calls() {
    let python = need_python!();
    let sandbox = Sandbox::new(&[]);
    let project =
        sandbox.project(Config::default(), json!({"capture_tests": {"cases": [{"id": "t", "target": "a.py::f"}]}}));
    let out = sandbox.work.join("tests-out");
    write_in(&out, "cases-1.jsonl", "{}\n");
    let probe = ProbeSpec { mode: fa_core::protocol::ProbeMode::Capture, edge_cases: false, ..ProbeSpec::default() };
    let check =
        run_check(&project, &sandbox.root, &py_code(&python, "pass"), Duration::from_secs(60), Some((&probe, &out)))
            .unwrap();
    assert!(check.ok);
    let files: Vec<String> = std::fs::read_dir(&out)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with("cases-"))
        .collect();
    assert_eq!(files.len(), 1, "{files:?}: the stale file is gone, this run's is there");
    assert!(read_in(&out, "spec.json").contains("\"edge_cases\": false"));
}

#[test]
fn a_warm_up_is_one_run_whose_result_is_thrown_away() {
    let python = need_python!();
    let sandbox =
        Sandbox::new(&[("count.py", "import sys\nopen('runs.txt', 'a').write('x')\nsys.exit(int(sys.argv[1]))\n")]);
    let project = sandbox.bare_project(Config::default());
    let mut workload = Workload::new("w", py(&python, "count.py", &["0"]));
    warm(&project, &sandbox.root, &workload, Hygiene::checkout()).unwrap();
    warm(&project, &sandbox.root, &workload, Hygiene::checkout()).unwrap();
    assert_eq!(read_in(&sandbox.root, "runs.txt"), "xx");
    workload.run = py(&python, "count.py", &["1"]);
    warm(&project, &sandbox.root, &workload, Hygiene::checkout()).unwrap();
    assert_eq!(read_in(&sandbox.root, "runs.txt"), "xxx", "a failing warm-up is not an error");
    workload.reset = vec![py_code(&python, "import sys; sys.exit(9)")];
    let err = warm(&project, &sandbox.root, &workload, Hygiene::checkout()).unwrap_err();
    assert_eq!(Fault::of(&err).unwrap().code, "reset-failed");
}

#[test]
fn a_failed_workload_is_described_by_its_exit_code_and_the_end_of_its_output() {
    let python = need_python!();
    let sandbox =
        Sandbox::new(&[("boom.py", "import sys\nsys.stderr.write('Traceback\\nValueError: no\\n')\nsys.exit(2)\n")]);
    let project = sandbox.bare_project(Config::default());
    let workload = Workload::new("boom", py(&python, "boom.py", &[]));
    let out = sandbox.work.join("o");
    let run = run(&project, &RunSpec::new(&sandbox.root, &workload, Hygiene::checkout(), &out), &NoProgress).unwrap();
    let fault = workload_failed(&run, &workload);
    assert_eq!(fault.code, "workload-failed");
    assert!(fault.message.contains("exit code 2") && fault.message.contains("ValueError: no"), "{}", fault.message);
    assert!(fault.hint.as_deref().unwrap().contains("by hand"));
    let _ = Recorded::default();
}

#[test]
fn a_ready_line_may_come_on_either_stream() {
    let python = need_python!();
    let sandbox = Sandbox::new(&[]);
    let project = sandbox.bare_project(Config::default());
    let mut workload = Workload::new(
        "api",
        py_code(
            &python,
            "import sys, time; time.sleep(0.3); sys.stderr.write('server is up\\n'); sys.stderr.flush(); time.sleep(30)",
        ),
    );
    workload.kind = WorkloadKind::Server;
    workload.ready_line = Some("is up$".into());
    workload.duration = Some(Seconds(0.2));
    let out = sandbox.work.join("o");
    let began = Instant::now();
    let run = run(&project, &RunSpec::new(&sandbox.root, &workload, Hygiene::checkout(), &out), &NoProgress).unwrap();
    assert!(run.ok, "{:?}", run.problems);
    assert!(began.elapsed() < Duration::from_secs(20), "the server was stopped and not waited for");
}

#[test]
fn a_workload_folder_must_stay_inside_the_project() {
    let python = need_python!();
    let sandbox = Sandbox::new(&[("noop.py", "pass\n")]);
    let project = sandbox.bare_project(Config::default());
    let mut workload = Workload::new("w", py(&python, "noop.py", &[]));
    let out = sandbox.work.join("o");
    for fine in [None, Some("."), Some(" ")] {
        workload.cwd = fine.map(str::to_string);
        assert!(
            run(&project, &RunSpec::new(&sandbox.root, &workload, Hygiene::checkout(), &out), &NoProgress).unwrap().ok
        );
    }
    workload.cwd = Some("../elsewhere".into());
    let err =
        run(&project, &RunSpec::new(&sandbox.root, &workload, Hygiene::checkout(), &out), &NoProgress).unwrap_err();
    assert_eq!(Fault::of(&err).unwrap().code, "bad-cwd");
}

#[test]
fn a_command_line_with_a_shell_runs_as_typed() {
    let python = need_python!();
    let sandbox = Sandbox::new(&[("one.py", "print('one é')\n")]);
    let project = sandbox.bare_project(Config::default());
    let line = format!("\"{python}\" one.py && \"{python}\" one.py");
    let workload = Workload::new("shell", Cmd::Shell(line));
    let out = sandbox.work.join("o");
    let run = run(&project, &RunSpec::new(&sandbox.root, &workload, Hygiene::checkout(), &out), &NoProgress).unwrap();
    assert!(run.ok, "{}", run.output_end(5));
    assert_eq!(read_in(&out, "stdout.txt").lines().count(), 2);
}

#[cfg(windows)]
#[test]
fn a_cmd_shim_runs_with_and_without_a_shell() {
    let sandbox = Sandbox::new(&[]);
    write_in(&sandbox.root, "tool.cmd", "@echo off\r\necho from the shim %1\r\n");
    let project = sandbox.bare_project(Config::default());
    let out = sandbox.work.join("o");
    let shim = sandbox.root.join("tool.cmd").display().to_string();
    for cmd in [Cmd::Shell(".\\tool.cmd one".into()), Cmd::Argv(vec![shim, "one".into()])] {
        let workload = Workload::new("shim", cmd);
        let run =
            run(&project, &RunSpec::new(&sandbox.root, &workload, Hygiene::checkout(), &out), &NoProgress).unwrap();
        assert!(run.ok, "{}", run.output_end(5));
        assert!(read_in(&out, "stdout.txt").contains("from the shim one"));
    }
}

// ------------------------------------------------------------------ what the review found

fn limited() -> Limits {
    Limits { output_cap: 1024 * 1024, ..Limits::default() }
}

#[test]
fn a_final_burst_over_the_output_cap_invalidates_the_workload_and_state() {
    let python = need_python!();
    let sandbox = Sandbox::new(&[]);
    let project = sandbox.bare_project(Config::default());
    let limits = limited();
    let mut workload = Workload::new("burst", py_code(&python, "import sys; sys.stderr.buffer.write(b'x' * 1048577)"));
    workload.allow_failure = true;
    workload.state = vec![py_code(&python, "import sys; sys.stdout.buffer.write(b'x' * 1048577)")];
    let out = sandbox.work.join("burst");
    let mut spec = RunSpec::new(&sandbox.root, &workload, Hygiene::checkout(), &out);
    spec.run_state = true;
    let run = run_with(&project, &spec, &NoProgress, &limits).unwrap();
    assert!(!run.ok);
    assert!(!run.state[0].ok);
    assert_eq!(run.problems.iter().filter(|s| s.contains("printed more than 1 MiB")).count(), 2);
    assert_eq!(std::fs::metadata(&run.stderr).unwrap().len(), limits.output_cap);
    assert_eq!(run.state[0].size, limits.output_cap);
}

const BIG_TAIL: &str = "'same line of text\\n' * 300000";

#[test]
fn state_dumps_are_compared_by_a_hash_of_every_byte_they_printed() {
    let python = need_python!();
    let sandbox = Sandbox::new(&[("noop.py", "pass\n")]);
    let project = sandbox.bare_project(Config::default());
    let mut workload = Workload::new("db", py(&python, "noop.py", &[]));
    workload.state = vec![
        py_code(&python, &format!("import sys; sys.stdout.write('AAAA\\n' + {BIG_TAIL})")),
        py_code(&python, &format!("import sys; sys.stdout.write('BBBB\\n' + {BIG_TAIL})")),
        py_code(&python, "import sys; sys.stdout.buffer.write(b'\\xff\\xfe')"),
        py_code(&python, "import sys; sys.stdout.buffer.write(b'\\xc0\\xc1')"),
        py_code(&python, "print('small')"),
    ];
    let out = sandbox.work.join("o");
    let mut spec = RunSpec::new(&sandbox.root, &workload, Hygiene::checkout(), &out);
    spec.run_state = true;

    let state = run(&project, &spec, &NoProgress).unwrap().state;

    assert!(state.iter().all(|s| s.ok), "{state:?}");
    let (a, b) = (&state[0], &state[1]);
    assert!(a.truncated && b.truncated, "the start of a long dump is not in the text");
    assert!(a.text.len() <= 1024 * 1024 + 8, "{}", a.text.len());
    assert_eq!(a.text, b.text, "the kept ends are alike: this is why the text is never what is compared");
    assert_eq!(a.size, b.size);
    assert_ne!(a.hash, b.hash, "the two dumps differ in their first line");
    let kept = std::fs::read(a.file.as_ref().unwrap()).unwrap();
    assert_eq!(kept.len() as u64, a.size);
    assert!(kept.starts_with(b"AAAA") && fa_sys::fs::hash_bytes(&kept) == a.hash, "the whole output is in the file");

    let (x, y) = (&state[2], &state[3]);
    assert_eq!(x.text, y.text, "different bytes that are not text read the same");
    assert_ne!(x.hash, y.hash);
    assert_eq!((x.size, x.truncated), (2, false));

    let small = &state[4];
    assert_eq!(small.text.trim(), "small");
    assert_eq!(small.hash, fa_sys::fs::hash_bytes(&std::fs::read(small.file.as_ref().unwrap()).unwrap()));
    assert!(!small.truncated);
}

#[test]
fn a_state_command_that_cannot_start_has_no_hash_and_one_that_prints_without_end_is_stopped() {
    let python = need_python!();
    let sandbox = Sandbox::new(&[("noop.py", "pass\n")]);
    let project = sandbox.bare_project(Config::default());
    let mut workload = Workload::new("db", py(&python, "noop.py", &[]));
    workload.state = vec![
        Cmd::Argv(vec!["definitely-not-a-program-xyz".into()]),
        py_code(&python, "import sys\nwhile True:\n    sys.stdout.write('x' * 1000 + '\\n')"),
    ];
    let out = sandbox.work.join("o");
    let mut spec = RunSpec::new(&sandbox.root, &workload, Hygiene::checkout(), &out);
    spec.run_state = true;

    let began = Instant::now();
    let run = run_with(&project, &spec, &NoProgress, &limited()).unwrap();

    assert!(!run.state[0].ok && run.state[0].hash.is_empty() && run.state[0].file.is_none());
    let flood = &run.state[1];
    assert!(!flood.ok && flood.text.contains("too much"), "{}", flood.text.chars().take(200).collect::<String>());
    assert!(!flood.hash.is_empty(), "what it printed before it was stopped is still hashed");
    assert!(run.problems.iter().any(|p| p.contains("printed more than 1 MiB")), "{:?}", run.problems);
    assert!(began.elapsed() < Duration::from_secs(60));
}

#[test]
fn a_workload_that_prints_without_end_is_stopped_before_it_fills_the_disk() {
    let python = need_python!();
    let sandbox = Sandbox::new(&[]);
    let project = sandbox.bare_project(Config::default());
    for stream in ["stdout", "stderr"] {
        let code = format!("import sys\nwhile True:\n    sys.{stream}.write('x' * 1000 + '\\n')");
        let workload = Workload::new("flood", py_code(&python, &code));
        let out = sandbox.work.join(format!("o-{stream}"));
        let began = Instant::now();

        let run = run_with(
            &project,
            &RunSpec::new(&sandbox.root, &workload, Hygiene::checkout(), &out),
            &NoProgress,
            &limited(),
        )
        .unwrap();

        assert!(!run.ok, "{stream}: a run that was stopped for printing too much did not succeed");
        assert!(run.problems.iter().any(|p| p.contains("printed more than 1 MiB")), "{:?}", run.problems);
        let size = std::fs::metadata(out.join(format!("{stream}.txt"))).unwrap().len();
        assert!(size < 200 * 1024 * 1024, "{stream}: {size} bytes were written");
        assert!(began.elapsed() < Duration::from_secs(60));
        assert_eq!(workload_failed(&run, &workload).code, "workload-failed");
    }
}

#[test]
fn a_server_that_prints_without_end_before_it_is_ready_is_a_fault() {
    let python = need_python!();
    let sandbox = Sandbox::new(&[]);
    let project = sandbox.bare_project(Config::default());
    let code = "import sys\nwhile True:\n    sys.stdout.write('x' * 1000 + '\\n')";
    let mut workload = Workload::new("noisy", py_code(&python, code));
    workload.kind = WorkloadKind::Server;
    workload.ready_line = Some("never printed".into());
    let out = sandbox.work.join("o");
    let limits = Limits { ready_wait: Duration::from_secs(60), ..limited() };
    let began = Instant::now();

    let err =
        run_with(&project, &RunSpec::new(&sandbox.root, &workload, Hygiene::checkout(), &out), &NoProgress, &limits)
            .unwrap_err();

    assert_eq!(Fault::of(&err).unwrap().code, "server-not-ready");
    assert!(began.elapsed() < Duration::from_secs(40), "it did not wait the whole minute");
}

#[test]
fn an_output_pattern_that_points_outside_the_tree_never_touches_that_file() {
    let python = need_python!();
    let sandbox = Sandbox::new(&[("noop.py", "print('ok')\n")]);
    let project = sandbox.bare_project(Config::default());
    let victim = sandbox.work.join("victim.txt");
    std::fs::write(&victim, "the user's file").unwrap();
    let copy = sandbox.copy("copy");
    let mut workload = Workload::new("noop", py(&python, "noop.py", &[]));
    workload.outputs = vec![victim.display().to_string(), "../victim.txt".into(), ".git/HEAD".into()];

    for (tree, hygiene) in [(&copy, Hygiene::copy()), (&sandbox.root, Hygiene::checkout())] {
        let out = sandbox.work.join("o");
        let mut spec = RunSpec::new(tree, &workload, hygiene, &out);
        spec.save_outputs = true;
        let run = run(&project, &spec, &NoProgress).unwrap();
        assert!(run.ok && run.outputs.is_empty(), "{:?}", run.outputs);
        assert_eq!(run.problems.iter().filter(|p| p.contains("points outside")).count(), 3, "{:?}", run.problems);
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "the user's file");
    }
    assert!(copy.join(".git").exists());
}

const SUB_WRITER_PY: &str = "import os\nprint('existed' if os.path.exists('out.txt') else 'new')\nopen('out.txt', 'a').write('r')\nos.makedirs('outdir', exist_ok=True)\nopen('outdir/a.txt', 'w').write('a')\nopen('report[1].csv', 'a').write('c')\n";

#[test]
fn output_patterns_are_read_from_the_workloads_folder_and_folders_and_odd_names_count() {
    let python = need_python!();
    let sandbox = Sandbox::new(&[("sub/w.py", SUB_WRITER_PY)]);
    let project = sandbox.bare_project(Config::default());
    let copy = sandbox.copy("copy");
    let mut workload = Workload::new("sub", py(&python, "w.py", &[]));
    workload.cwd = Some("sub".into());
    workload.outputs = vec!["out.txt".into(), "outdir".into(), "report[1].csv".into(), "never.txt".into()];
    let go = |name: &str| {
        let out = sandbox.work.join(name);
        let mut spec = RunSpec::new(&copy, &workload, Hygiene::copy(), &out);
        spec.save_outputs = true;
        let run = run(&project, &spec, &NoProgress).unwrap();
        assert!(run.ok, "{}", run.output_end(5));
        (read_in(&out, "stdout.txt").trim().to_string(), run)
    };

    let (first, run1) = go("c1");
    assert_eq!(first, "new");
    let paths: Vec<&str> = run1.outputs.iter().map(|o| o.path.as_str()).collect();
    assert_eq!(paths, ["sub/out.txt", "sub/outdir/a.txt", "sub/report[1].csv"]);
    assert!(
        run1.problems.iter().any(|p| p.contains("`never.txt` matched no file") && p.contains("sub")),
        "a pattern that matched nothing is told: {:?}",
        run1.problems
    );
    assert_eq!(run1.problems.iter().filter(|p| p.contains("matched no file")).count(), 1);

    let (second, run2) = go("c2");
    assert_eq!(second, "new", "the file of the first run was removed, wherever the workload wrote it");
    assert_eq!(read_in(&copy, "sub/out.txt"), "r", "it did not pile up");
    assert_eq!(read_in(&copy, "sub/report[1].csv"), "c");
    assert_eq!(run2.outputs[0].hash, run1.outputs[0].hash);
    assert_eq!(run2.outputs[0].saved.as_ref().unwrap(), &sandbox.work.join("c2/outputs/sub/out.txt"));
}

#[test]
fn files_a_copy_run_leaves_behind_that_nothing_declares_are_told() {
    let python = need_python!();
    let sandbox = Sandbox::new(&[("bump.py", BUMP_PY), ("data.txt", "orig"), ("gone.txt", "here")]);
    let project = sandbox.bare_project(Config::default());
    let copy = sandbox.copy("copy");
    let mut workload = Workload::new("bump", py(&python, "bump.py", &[]));
    let go = |tree: &Path, hygiene: Hygiene, workload: &Workload, name: &str| {
        let out = sandbox.work.join(name);
        let run = run(&project, &RunSpec::new(tree, workload, hygiene, &out), &NoProgress).unwrap();
        assert!(run.ok, "{}", run.output_end(5));
        run.problems
    };

    let problems = go(&copy, Hygiene::copy(), &workload, "c1");
    let told: Vec<&String> = problems.iter().filter(|p| p.contains("does not list")).collect();
    assert_eq!(told.len(), 1, "{problems:?}");
    assert!(told[0].contains("scratch.txt") && told[0].contains("1 file"), "{}", told[0]);
    assert!(
        go(&copy, Hygiene::copy(), &workload, "c2").iter().all(|p| !p.contains("does not list")),
        "it was there before this run, so this run did not leave it"
    );

    // Declared, it is removed and nothing is left to tell.
    workload.outputs = vec!["scratch.txt".into()];
    let _ = go(&copy, Hygiene::copy(), &workload, "c3");
    assert_eq!(read_in(&copy, "scratch.txt"), "s", "declared, it was removed before the run that wrote it again");
    assert!(go(&copy, Hygiene::copy(), &workload, "c4").iter().all(|p| !p.contains("does not list")));

    // The user's own checkout is not judged: its untracked files are theirs.
    workload.outputs.clear();
    assert!(go(&sandbox.root, Hygiene::checkout(), &workload, "k1").iter().all(|p| !p.contains("does not list")));
}

#[test]
fn ignored_results_are_reported_but_ignored_build_scratch_is_not() {
    let python = need_python!();
    let script = "import os\nos.makedirs('build/tmp', exist_ok=True)\nopen('build/tmp/cache.bin', 'a').write('c')\n\
                  open('notes.log', 'a').write('n')\nopen('scratch.txt', 'a').write('s')\nopen('build/report.csv','w').write('data')\nprint('done')\n";
    let sandbox = Sandbox::new(&[("make.py", script), (".gitignore", "build/\n")]);
    let project = sandbox.bare_project(Config::default());
    let copy = sandbox.copy("copy");
    let workload = Workload::new("make", py(&python, "make.py", &[]));
    let run =
        run(&project, &RunSpec::new(&copy, &workload, Hygiene::copy(), &sandbox.work.join("c1")), &NoProgress).unwrap();
    assert!(run.ok, "{}", run.output_end(5));
    let told: Vec<&String> = run.problems.iter().filter(|p| p.contains("does not list")).collect();
    assert_eq!(told.len(), 1, "{:?}", run.problems);
    assert!(
        told[0].contains("3 file")
            && told[0].contains("notes.log")
            && told[0].contains("scratch.txt")
            && told[0].contains("build/report.csv"),
        "{}",
        told[0]
    );
    assert!(!told[0].contains("cache.bin"), "ignored build scratch should stay out of the report: {}", told[0]);
    assert_eq!(read_in(&copy, "build/tmp/cache.bin"), "c", "an ignored file is left where it is");
}

#[test]
fn a_tracked_file_rewritten_with_other_line_endings_is_put_back_as_it_was_checked_out() {
    let python = need_python!();
    let sandbox = Sandbox::new(&[
        ("data.txt", "one\ntwo\n"),
        ("rewrite.py", "print(repr(open('data.txt', 'rb').read()))\nopen('data.txt', 'wb').write(b'one\\ntwo\\n')\n"),
    ]);
    sandbox.git(&["config", "core.autocrlf", "true"]);
    let project = sandbox.bare_project(Config::default());
    let copy = sandbox.copy("copy");
    let workload = Workload::new("rewrite", py(&python, "rewrite.py", &[]));
    let seen = |name: &str| {
        let out = sandbox.work.join(name);
        let run = run(&project, &RunSpec::new(&copy, &workload, Hygiene::copy(), &out), &NoProgress).unwrap();
        assert!(run.ok, "{}", run.output_end(5));
        read_in(&out, "stdout.txt").trim().to_string()
    };
    let first = seen("c1");
    assert_eq!(first, "b'one\\r\\ntwo\\r\\n'", "git checked it out with the line endings the settings ask for");

    // `git diff` calls this file unchanged: LF in the file is CRLF-normalised away. It must still be put back.
    assert_eq!(seen("c2"), first);
    assert_eq!(seen("c3"), first);
}

#[test]
fn reset_and_state_commands_run_where_the_workload_runs() {
    let python = need_python!();
    let sandbox = Sandbox::new(&[("backend/app.py", "open('app.db', 'a').write('row\\n')\n")]);
    let project = sandbox.bare_project(Config::default());
    let mut workload = Workload::new("db", py(&python, "app.py", &[]));
    workload.cwd = Some("backend".into());
    workload.reset = vec![py_code(&python, "import os\nif os.path.exists('app.db'): os.remove('app.db')")];
    workload.state = vec![py_code(&python, "print(open('app.db').read().count('row'))")];
    let out = sandbox.work.join("o");
    let mut spec = RunSpec::new(&sandbox.root, &workload, Hygiene::checkout(), &out);
    spec.run_state = true;

    for _ in 0..2 {
        let run = run(&project, &spec, &NoProgress).unwrap();
        assert!(run.ok && run.state[0].ok && run.state[0].text.trim() == "1", "{:?}", run.state);
    }
}

#[test]
fn the_index_of_a_copy_is_refreshed_once_and_an_edit_of_the_same_size_is_still_put_back() {
    let sandbox = Sandbox::new(&[("fast.toml", "[project]\n"), ("data.txt", "orig")]);
    let tree = sandbox.copy("copy");
    let git = git_in(&tree).unwrap();
    let index = git(&["rev-parse", "--git-path", "index"]).run().unwrap().stdout;
    let index = tree.join(index.trim_end());
    let written = || index.metadata().unwrap().modified().unwrap();
    let copied = written();

    // In the second of the copy, a new index would be no better than the first.
    std::thread::sleep(Duration::from_millis(1100));
    restore_tracked(&tree, None, None, &NoProgress).unwrap();
    let refreshed = written();
    assert!(refreshed > copied);
    restore_tracked(&tree, None, None, &NoProgress).unwrap();
    assert_eq!(written(), refreshed);

    std::fs::write(tree.join("data.txt"), "edit").unwrap();
    restore_tracked(&tree, None, None, &NoProgress).unwrap();
    assert_eq!(read_in(&tree, "data.txt"), "orig");
}

#[test]
fn putting_files_back_runs_no_hook_of_the_repository() {
    let sandbox = Sandbox::new(&[("fast.toml", "[project]\n"), ("data.txt", "orig")]);
    let tree = sandbox.copy("copy");
    let hooks = sandbox.work.join("hooks");
    std::fs::create_dir_all(&hooks).unwrap();
    let ran = sandbox.work.join("hook-ran");
    let hook = hooks.join("post-index-change");
    std::fs::write(&hook, format!("#!/bin/sh\necho x > '{}'\n", ran.display().to_string().replace('\\', "/"))).unwrap();
    #[cfg(unix)]
    std::fs::set_permissions(&hook, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    sandbox.git_in(&tree, &["config", "core.hooksPath", &hooks.display().to_string()]);

    std::thread::sleep(Duration::from_millis(1100));
    std::fs::write(tree.join("data.txt"), "edit").unwrap();
    restore_tracked(&tree, None, None, &NoProgress).unwrap();
    assert_eq!(read_in(&tree, "data.txt"), "orig");
    assert!(!ran.exists(), "a hook ran in the copy");
}

#[test]
fn the_refresh_is_tried_again_after_a_failure_and_done_again_for_a_new_copy() {
    let sandbox = Sandbox::new(&[("fast.toml", "[project]\n"), ("data.txt", "orig")]);
    for _ in 0..2 {
        let tree = sandbox.copy("copy");
        let folder = git_folder(&tree).unwrap();
        let marker = folder.join(REFRESHED);
        assert!(!marker.exists(), "a new copy at the same path starts unmarked");
        std::thread::sleep(Duration::from_millis(1100));
        let git = git_in(&tree).unwrap();
        // The lock makes git fail where it has a new index to write.
        std::fs::write(folder.join("index.lock"), "").unwrap();
        refresh_index(&tree, &git).unwrap();
        assert!(!marker.exists());
        std::fs::remove_file(folder.join("index.lock")).unwrap();
        refresh_index(&tree, &git).unwrap();
        assert!(marker.exists());
        fa_sys::fs::remove_dir_all(&tree).unwrap();
    }
}

#[test]
fn other_line_endings_are_put_back_after_the_index_is_refreshed() {
    let sandbox =
        Sandbox::new(&[("fast.toml", "[project]\n"), (".gitattributes", "* text=auto\n"), ("data.txt", "a\nb\n")]);
    let tree = sandbox.copy("copy");
    std::thread::sleep(Duration::from_millis(1100));
    let checked_out = read_in(&tree, "data.txt");
    let other = if checked_out.contains('\r') { "a\nb\n" } else { "a\r\nb\r\n" };
    std::fs::write(tree.join("data.txt"), other).unwrap();
    restore_tracked(&tree, None, None, &NoProgress).unwrap();
    assert!(git_folder(&tree).unwrap().join(REFRESHED).exists());
    assert_eq!(read_in(&tree, "data.txt"), checked_out);
}

#[test]
fn a_project_inside_a_bigger_repository_is_put_back_below_its_own_folder() {
    let python = need_python!();
    let sandbox = Sandbox::new(&[
        ("proj/fast.toml", "[project]\n"),
        ("proj/data.txt", "orig"),
        ("proj/bump.py", "open('data.txt', 'a').write('x')\nopen('../outside.txt', 'a').write('x')\n"),
        ("outside.txt", "orig"),
    ]);
    let project = fa_core::Project::new(sandbox.root.join("proj"), Config::default(), Vec::new());
    let copy = sandbox.copy("copy");
    let tree = copy.join("proj");
    let workload = Workload::new("bump", py(&python, "bump.py", &[]));
    for n in 0..2 {
        let out = sandbox.work.join(format!("o{n}"));
        let run = run(&project, &RunSpec::new(&tree, &workload, Hygiene::copy(), &out), &NoProgress).unwrap();
        assert!(run.ok, "{}", run.output_end(5));
        assert_eq!(read_in(&tree, "data.txt"), "origx", "every run started from the commit");
    }
    assert_eq!(
        read_in(&copy, "outside.txt"),
        "origxx",
        "what is outside the project folder is not the project's to restore"
    );
}

#[test]
fn files_a_later_run_can_read_back_and_work_left_running_are_reported() {
    let python = need_python!();
    let script = "import os, subprocess, sys, tempfile\nos.makedirs('.cache/answers', exist_ok=True)\nopen('.cache/answers/7', 'w').write('x')\n\
                  open(os.path.join(tempfile.gettempdir(), 'myapp-7.json'), 'w').write('x')\n\
                  if len(sys.argv) > 1:\n    subprocess.Popen([sys.executable, '-c', 'import time; time.sleep(20)'], stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)\nprint('done')\n";
    let sandbox = Sandbox::new(&[("make.py", script), (".gitignore", ".cache/\n")]);
    let project = sandbox.bare_project(Config::default());
    let copy = sandbox.copy("copy");
    let go = |args: &[&str], name: &str| {
        let workload = Workload::new("make", py(&python, "make.py", args));
        let out = sandbox.work.join(name);
        let mut spec = RunSpec::new(&copy, &workload, Hygiene::copy(), &out);
        spec.temp = Some(sandbox.work.join(format!("{name}-temp")));
        run(&project, &spec, &NoProgress).unwrap()
    };
    let quiet = go(&[], "k1");
    assert!(quiet.ok && quiet.outlived.is_some(), "{:?}", quiet.problems);
    let kept: Vec<&str> = quiet.kept.iter().map(String::as_str).collect();
    assert_eq!(kept, [".cache/answers", "the temporary folder, myapp"]);
    assert!(go(&["leave"], "k2").outlived.is_none());
}

#[test]
fn scratch_names_keep_only_what_every_run_shares() {
    assert_eq!(stem_of("tmpab12cd/x"), "tmp");
    assert_eq!(stem_of("1234.bin"), "tmp");
    assert_eq!(stem_of("myapp-77/x"), "myapp");
    assert_eq!(cache_of("web/node_modules/.cache/babel-1/x.json").as_deref(), Some("web/node_modules/.cache/babel"));
    assert_eq!(cache_of("src/a.txt"), None);
}
