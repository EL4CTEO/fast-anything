//! A command that works in the project can fail in the private copy because Git ignores a file, or the
//! file belongs to a submodule. The program's own message then reads as if a dependency were missing.

use std::path::{Path, PathBuf};

use regex::Regex;

use crate::git;
use crate::project::{local, npm::re};

fn installed(path: &str) -> bool {
    re!(r"(?:^|/)(?:node_modules|site-packages|\.?venv|\.tox)/").is_some_and(|found| found.is_match(path))
}

/// What Git prints, or nothing when it fails.
fn said(root: &Path, args: &[&str]) -> String {
    git::run(root, args).unwrap_or_default()
}

/// Whether a path of the project lies in another repository inside it, which no private copy holds.
fn other_repository(root: &Path, path: &str) -> bool {
    path.match_indices('/').any(|(end, _)| root.join(&path[..end]).join(".git").exists())
}

/// The missing program of "cannot find the program X", explained when X is in the project.
fn program_detail(root: &Path, base: &Path, message: &str, builds: bool, program: Option<&str>) -> Option<String> {
    let found = re!(r"(?i)^cannot find the program +([^\r\n]+)$")?.captures(message.trim())?;
    let raw = found[1].trim();
    let raw = ['\'', '"', '`']
        .iter()
        .find_map(|&q| raw.strip_prefix(q)?.strip_suffix(q).filter(|inner| !inner.is_empty()))
        .unwrap_or(raw);
    if Path::new(raw).has_root() || Path::new(raw).is_absolute() || !raw.contains(['/', '\\']) {
        return None;
    }
    let rel = raw.replace('\\', "/");
    let rel = rel.strip_prefix("./").unwrap_or(&rel);
    if rel.starts_with(':') || rel.split('/').any(|part| matches!(part, "" | "." | "..")) {
        return None;
    }
    if installed(rel) || other_repository(root, rel) {
        return None;
    }
    let mut names = vec![rel.to_owned()];
    if cfg!(windows) && Path::new(rel).extension().is_none() {
        names.insert(0, format!("{rel}.exe"));
    }
    if names.iter().any(|name| base.join(name).exists()) {
        return None;
    }
    let file = names.iter().find(|name| root.join(name).is_file())?;
    let ignored = said(root, &["check-ignore", "-v", "--", file]);
    let rule = re!(r"^([^\t\r\n]+?):(\d+):([^\t\r\n]+)\t").and_then(|r| r.captures(&ignored));
    let reason = if let Some(rule) = rule {
        let (source, line, pattern) = (&rule[1], &rule[2], &rule[3]);
        if pattern.starts_with('!') {
            return None;
        }
        // Global excludes and absolute paths stay out of the message.
        let local_file = !Path::new(source).is_absolute() && source.rsplit('/').next() == Some(".gitignore");
        if local_file {
            format!("excluded by .gitignore ({source}:{line}:{pattern})")
        } else {
            "excluded by Git ignore rules".to_owned()
        }
    } else if file.split('/').rev().skip(1).any(|part| part == "target")
        && said(root, &["ls-files", "--", file]).is_empty()
    {
        "excluded from isolated snapshots".to_owned()
    } else {
        return None;
    };
    let detail = format!("{file} exists in your project and was {reason}. ");
    // The missing program can be the builder itself, so do not say that it ran.
    let next = match program {
        Some(program) if builds && program != raw => {
            "Check that the tools needed by [checks].build are available in the private copy."
        }
        _ if builds => "It is still missing from the private copy after running [checks].build.",
        _ => "Set [checks].build in fast.toml to create it in the private copy.",
    };
    Some(detail + next)
}

/// The paths a message may name: every quoted text, and what follows the folder of the private copy.
fn named(message: &str, base: &Path) -> Vec<String> {
    let quoted = re!(r#"["'`]([^"'`\r\n]{1,400})["'`]"#);
    let mut names: Vec<String> =
        quoted.into_iter().flat_map(|r| r.captures_iter(message)).map(|c| c[1].to_owned()).collect();
    let plain = message.replace(r"\\", r"\").replace('\\', "/");
    let folder = format!("{}/", base.to_string_lossy().replace('\\', "/"));
    let rest: Option<&Regex> = re!(r#"^[^\s"'`:]{1,400}"#);
    for (at, _) in plain.match_indices(&folder) {
        if let Some(found) = rest.and_then(|r| r.find(&plain[at + folder.len()..])) {
            names.push(folder.clone() + found.as_str().trim_end_matches(['.', ',', ';', ')']));
        }
    }
    names
}

/// A file the failed command did not find, which the project has and the private copy does not.
fn missing_file(root: &Path, base: &Path, message: &str) -> Option<String> {
    let missing = |path: &str| !installed(path) && root.join(path).exists() && !base.join(path).exists();
    let not_found = re!(r"(?i)ENOENT|No such file|cannot find|not found|FileNotFound|os error 2");
    if not_found.is_some_and(|r| r.is_match(message)) {
        let start = message.char_indices().rev().nth(7999).map_or(0, |(at, _)| at);
        for name in named(&message[start..], base) {
            let plain = name.replace(r"\\", r"\");
            let within = |dir: &Path| local(dir, &dir.join(PathBuf::from(&plain)));
            let path = Some(&plain).filter(|p| Path::new(p).is_absolute()).and_then(|_| within(base));
            if let Some(path) = path.or_else(|| within(root))
                && missing(&path)
                && (other_repository(root, &path) || !said(root, &["check-ignore", "--", &path]).is_empty())
            {
                return Some(path);
            }
        }
    }
    let module = re!(r"No module named '([0-9A-Za-z_.]{1,200})'")?.captures(message)?[1].replace('.', "/");
    let files = [format!("{module}.py"), format!("{module}/__init__.py")];
    let mut args = vec!["ls-files", "--others", "--ignored", "--exclude-standard", "-z", "--"];
    let nested: Vec<String> = files.iter().map(|file| format!(":(glob)**/{file}")).collect();
    args.extend(files.iter().chain(&nested).map(String::as_str));
    said(root, &args).split('\0').find(|path| !path.is_empty() && missing(path)).map(str::to_owned)
}

/// The message to show for a failed run when the private copy lacks something the project has.
/// `builds` says whether a build ran first, `program` is what the workload starts.
pub fn explain_missing(root: &Path, base: &Path, message: &str, builds: bool, program: Option<&str>) -> Option<String> {
    if let Some(detail) = program_detail(root, base, message, builds, program) {
        return Some(detail);
    }
    let file = missing_file(root, base, message)?;
    let why = if other_repository(root, &file) { "in a repository of its own" } else { "Git ignores it" };
    Some(format!("{message}\n{file} is in your project, but {why}, so the private copy does not have it."))
}
