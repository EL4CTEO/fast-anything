use super::*;

pub(super) fn profile(argv: &[String], root: &Path, envs: Vec<(String, String)>, limit: Duration) -> Result<Value> {
    let (program, args) = argv.split_first().context("the workload is empty")?;
    let end = args.iter().position(|s| matches!(s.as_str(), "--" | "++")).unwrap_or(args.len());
    let (flags, user) = args.split_at(end);
    let root = root.canonicalize()?;
    let base = match flags.iter().position(|s| s == "--path") {
        Some(i) => root.join(flags.get(i + 1).context("missing Godot project path")?).canonicalize()?,
        None => root.clone(),
    };
    ensure!(base.starts_with(&root), "Godot project outside the workload");
    let mut profile = vec![String::from("--debug"), String::from("--profiling")];
    profile
        .extend(flags.iter().filter(|s| !matches!(s.as_str(), "--quiet" | "--debug" | "-d" | "--profiling")).cloned());
    profile.extend_from_slice(user);
    let run = fa_sys::proc::Command::new(program, &root)
        .args(profile)
        .envs(envs)
        .timeout(limit)
        .keep_tail(4 * 1024 * 1024)
        .run()?;
    ensure!(run.success(), "Godot profiling failed. {}", run.failure_summary(6));
    ensure!(!run.stdout_truncated, "Godot profile exceeded 4 MiB");
    rows(&run.stdout, &root, &base)
}

fn seconds(s: &str) -> Option<f64> {
    s.split_whitespace().next()?.split('/').next()?.parse::<f64>().ok().filter(|v| v.is_finite() && *v >= 0.0)
}

fn rows(text: &str, root: &Path, base: &Path) -> Result<Value> {
    let mut times = BTreeMap::new();
    let mut budget = 0.0;
    let mut frames = 0;
    let mut remaining = None;
    let mut lines = text.lines().skip_while(|l| *l != "BEGIN PROFILING").peekable();
    while let Some(line) = lines.next() {
        if let Some(header) = line.strip_prefix("FRAME: total: ") {
            remaining = None;
            let Some((frame, script)) = header.split_once("script: ") else { continue };
            let (Some(frame), Some(script)) = (seconds(frame), seconds(script)) else { continue };
            frames += 1;
            budget += frame.max(script);
            remaining = Some(frame.max(script));
            continue;
        }
        if line.starts_with("ACCUMULATED:") {
            break;
        }
        let Some(left) = &mut remaining else { continue };
        let Some((rank, signature)) = line.split_once(":res://") else { continue };
        let mut parts = signature.splitn(3, "::");
        let (Some(path), Some(number), Some(name)) = (parts.next(), parts.next(), parts.next()) else { continue };
        let Ok(number) = number.parse::<u32>() else { continue };
        if rank.parse::<u32>().is_err() || !path.ends_with(".gd") || number == 0 || name.is_empty() {
            continue;
        }
        let Some((total, own)) =
            lines.peek().and_then(|l| l.trim_start().strip_prefix("total: ")).and_then(|s| s.split_once("self: "))
        else {
            continue;
        };
        let (Some(total), Some(own)) = (seconds(total), seconds(own)) else { continue };
        lines.next();
        if !Path::new(path).components().all(|part| matches!(part, std::path::Component::Normal(_))) {
            continue;
        }
        let Ok(file) = base.join(path).canonicalize() else { continue };
        if !file.starts_with(base) {
            continue;
        }
        let Ok(relative) = file.strip_prefix(root) else { continue };
        if !file.is_file() {
            continue;
        }
        let entry = times.entry((relative.to_string_lossy().replace('\\', "/"), number, name)).or_insert((0.0, 0.0));
        // Dynamic calls can overlap. Charge excess self time to this frame, never to a later idle frame.
        budget += (own - *left).max(0.0);
        *left = (*left - own).max(0.0);
        entry.0 += own;
        entry.1 += total;
    }
    ensure!(
        budget > 0.0 && !times.is_empty(),
        "No GDScript frames sampled. Use a Godot 4 debug build and run active frames for several seconds."
    );
    let functions = times
        .into_iter()
        .map(|((file, line, name), (own, total))| {
            json!({
                "file":file,"line":line,"name":name,"self":own,"total":total,"share":own/budget
            })
        })
        .collect::<Vec<_>>();
    let note = format!(
        "Godot frame samples: {frames}. Function costs are estimates. Startup and parallel work can outweigh steady frames."
    );
    Ok(json!({"functions":functions, "notes":[note]}))
}

#[test]
fn godot_samples_only_project_frames() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path().canonicalize()?;
    let base = root.join("game");
    std::fs::create_dir(&base)?;
    std::fs::write(base.join("main.gd"), "")?;
    let sample = "FRAME: total: 0.04 script: 0.03/75 %
0:res://main.gd::4::tick
    total: 0.03/75 % self: 0.02/50 % tcalls: 1
1:res://missing.gd::4::tick
    total: 0.01/25 % self: 0.01/25 % tcalls: 1\n";
    let text = format!("BEGIN PROFILING\n{sample}{sample}ACCUMULATED: total: 0.0\n{sample}");
    assert_eq!(
        rows(&text, &root, &base)?["functions"],
        json!([{
            "file":"game/main.gd","name":"tick","line":4,"self":0.04,"total":0.06,"share":0.5
        }])
    );
    let overlap = sample.replace("0.02/50", "0.08/50");
    let mixed = format!("BEGIN PROFILING\n{overlap}FRAME: total: 0.08 script: 0/0 %\n");
    assert_eq!(rows(&mixed, &root, &base)?["functions"][0]["share"], 0.5);
    for bad in
        [sample.replace("0.04", "NaN"), sample.replace("main.gd", "../game/main.gd"), sample.replace("0.02", "-1")]
    {
        assert!(rows(&format!("BEGIN PROFILING\n{bad}"), &root, &base).is_err());
    }
    let parallel = text.replace("script: 0.03", "script: 0.08");
    assert_eq!(rows(&parallel, &root, &base)?["functions"][0]["share"], 0.25);
    assert!(rows("BEGIN PROFILING\nACCUMULATED: total: 0.0", &root, &base).is_err());
    Ok(())
}
