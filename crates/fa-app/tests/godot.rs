//! Run with cargo test -p fa-app --test godot -- --ignored
#![cfg(target_os = "linux")]

use std::process::Command;

#[test]
#[ignore = "needs Godot 4, Git and /usr/bin/sleep"]
fn godot_reports_the_function_cause_and_line() -> anyhow::Result<()> {
    let home = tempfile::tempdir()?;
    let root = home.path().join("repo");
    let game = root.join("game");
    std::fs::create_dir_all(&game)?;
    std::fs::write(game.join("project.godot"), "config_version=5\n")?;
    let script = include_str!("fixtures/bench.gd");
    std::fs::write(game.join("bench.gd"), script)?;
    for args in ["init -q", "add game", "-c user.name=test -c user.email=t@example.invalid commit -qm fixture"] {
        assert!(Command::new("git").args(args.split_whitespace()).current_dir(&root).status()?.success());
    }
    let fast = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_fast"))
            .current_dir(&root)
            .env("HOME", home.path())
            .env("XDG_DATA_HOME", home.path().join("data"))
            .args(args)
            .output()
    };
    for (mode, kind, code) in [
        ("compute", "Nested loop", "for j in 800:"),
        ("pause", "Idle wait", "OS.delay_msec(20)"),
        ("locked", "Lock wait", "mutex.lock()"),
        ("reads", "Repeated I/O", "FileAccess.get_file_as_string"),
        ("spawn", "Process", "OS.execute"),
    ] {
        // Give the debugger time to emit frame samples even on fast runners.
        let mut args = vec!["find", "--json", "--", "godot", "--headless", "--max-fps", "45"];
        if mode == "pause" {
            args.push("--quiet");
        }
        args.extend(["--path", "game", "-s", "res://bench.gd", "--", mode]);
        let out = fast(&args)?;
        assert!(out.status.success(), "{out:?}");
        let report: serde_json::Value = serde_json::from_slice(&out.stdout)?;
        let found = report["findings"].as_array().is_some_and(|rows| {
            rows.iter().any(|row| {
                let at = &row["where"];
                row["kind"] == kind
                    && at["function"] == mode
                    && at["file"] == "game/bench.gd"
                    && at["line"]
                        .as_u64()
                        .and_then(|line| line.checked_sub(1))
                        .and_then(|n| script.lines().nth(n as usize))
                        .is_some_and(|s| s.trim().starts_with(code))
            })
        });
        assert!(found, "{mode}: {report}");
        if mode == "compute" {
            let path = game.join("bench.gd");
            std::fs::write(&path, script.replace("return result", "return result + 1"))?;
            let checked = fast(&["check", "--json", "--runs", "3"])?;
            std::fs::write(&path, script)?;
            let answer: serde_json::Value = serde_json::from_slice(&checked.stdout)?;
            assert_eq!(answer["check"]["result"], "changed", "{answer}");
        }
        assert!(!game.join(".godot").exists());
        assert!(!home.path().join("data/godot/app_userdata").exists());
    }
    Ok(())
}
