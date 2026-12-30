// Shared by the worker and the profiler. The timers run a new binary in a
// private directory, so matching just the name could time another program.
use super::tool;

fn relative_parts(path: &str) -> Option<Vec<&str>> {
    if path.starts_with(['/', '\\']) || path.contains(':') || matches!(path.rsplit(['/', '\\']).next()?, "" | ".") {
        return None;
    }
    let parts: Vec<_> = path.split(['/', '\\']).filter(|p| !matches!(*p, "" | ".")).collect();
    (!parts.contains(&"..")).then_some(parts)
}

/// The parts after the local target folder, e.g. ["release", "examples", "bench.exe"].
pub(super) fn under_target(program: &str) -> Option<Vec<String>> {
    let parts = relative_parts(program)?;
    let at = parts.iter().position(|p| *p == "target")?;
    let tail = &parts[at + 1..];
    (tail.len() >= 2).then(|| tail.iter().map(|p| (*p).to_owned()).collect())
}

fn rustc_output(build: &[String]) -> Option<String> {
    if tool(build.first()?) != "rustc" {
        return None;
    }
    let (mut main, mut output, mut dir, mut name) = (None, None, None, None);
    let mut args = build[1..].iter().map(String::as_str);
    while let Some(arg) = args.next() {
        match arg {
            _ if output.is_some() && arg.starts_with("-o") => return None,
            "-o" => output = Some(args.next()?),
            _ if arg.starts_with("-o") => output = Some(&arg[2..]),
            "--out-dir" => dir = Some(args.next()?),
            _ if arg.starts_with("--out-dir=") => dir = arg.strip_prefix("--out-dir="),
            "--crate-name" => name = Some(args.next()?),
            _ if arg.starts_with("--crate-name=") => name = arg.strip_prefix("--crate-name="),
            // A custom link path or extra suffix may override the inferred file name.
            "--emit" if args.next()? == "link" => {}
            "--emit=link" => {}
            _ if arg.starts_with("--emit") || arg.contains("extra-filename=") => return None,
            _ if arg.ends_with(".rs") => main = arg.rsplit(['/', '\\']).next()?.strip_suffix(".rs"),
            _ => {}
        }
    }
    let main = main?;
    if let Some(output) = output {
        return Some(output.to_owned());
    }
    // rustc src/main.rs writes ./main, not ./src/main.
    let name = name.unwrap_or(main);
    Some(match dir {
        Some(dir) => format!("{dir}/{name}"),
        None => name.to_owned(),
    })
}

pub(super) fn built_by_rustc(argv: &[String], build: &[String]) -> bool {
    let (Some(program), Some(output)) = (argv.first(), rustc_output(build)) else { return false };
    let windows = cfg!(windows) || program.contains('\\') || output.contains('\\');
    let normalized = |path: &str| {
        let mut path = relative_parts(path)?.join("/");
        if windows {
            path.make_ascii_lowercase();
        }
        if path.ends_with(".exe") {
            path.truncate(path.len() - 4);
        }
        (!path.is_empty() && !path.ends_with('/')).then_some(path)
    };
    normalized(program).is_some_and(|path| normalized(&output).as_ref() == Some(&path))
}

/// An explicit rustc build must match even when the workload happens to be under target/.
pub(super) fn built_program(argv: &[String], build: Option<&[String]>) -> bool {
    match build {
        Some(build) if !build.first().is_some_and(|cmd| tool(cmd) == "cargo") => built_by_rustc(argv, build),
        _ => argv.first().is_some_and(|program| under_target(program).is_some()),
    }
}
