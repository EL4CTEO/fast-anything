//! Paths: one spelling for each folder, installed tools, and names that stay inside a private copy.

use std::path::{Component, Path, PathBuf};

use anyhow::{Context as _, Result, bail, ensure};

/// The path as the file system spells it, without Windows' `\\?\` in front.
pub fn real(path: &Path) -> std::io::Result<PathBuf> {
    let full = std::fs::canonicalize(path)?;
    if cfg!(windows) {
        let text = full.to_string_lossy();
        if let Some(share) = text.strip_prefix(r"\\?\UNC\") {
            return Ok(PathBuf::from(format!(r"\\{share}")));
        }
        if let Some(plain) = text.strip_prefix(r"\\?\") {
            return Ok(PathBuf::from(plain));
        }
    }
    Ok(full)
}

/// `path` with the part of it that exists spelled like [`real`] does.
pub fn spelled(path: &Path) -> PathBuf {
    for known in path.ancestors() {
        if let (Ok(found), Ok(rest)) = (real(known), path.strip_prefix(known)) {
            return if rest.as_os_str().is_empty() { found } else { found.join(rest) };
        }
    }
    path.to_path_buf()
}

/// `path` with forward slashes.
pub fn slashes(path: &Path) -> String {
    let text = path.to_string_lossy();
    if cfg!(windows) { text.replace('\\', "/") } else { text.into_owned() }
}

/// A path to show: `~` stands for the home folder.
pub fn short(path: &str) -> String {
    match std::env::home_dir().and_then(|home| Some(path.strip_prefix(home.to_str()?)?.to_string())) {
        Some(rest) if rest.starts_with(['/', '\\']) => format!("~{rest}"),
        _ => path.to_string(),
    }
}

pub fn is_link(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|found| found.is_symlink())
}

/// The place of `file` (forward slashes) in `dir`. Refuses a name that leaves the folder or that goes
/// through a link.
pub fn safe(dir: &Path, file: &str) -> Result<PathBuf> {
    let proper = |part: &str| {
        !matches!(part, "" | "." | "..") && !part.eq_ignore_ascii_case(".git") && !part.contains([':', '\\'])
    };
    ensure!(file.split('/').all(proper), "Invalid path in a private copy: {file}");
    let mut path = dir.to_path_buf();
    for part in file.split('/') {
        path.push(part);
        ensure!(!is_link(&path), "Refusing linked path {file}");
    }
    Ok(path)
}

/// Where a tool that Fast Anything itself runs is installed. Windows looks for a program in the current
/// folder first, and that is often the project: a `git.exe` saved there must not run in place of Git.
/// The commands a user measures are not looked up here.
pub fn tool(name: &str, extensions: &[&str]) -> Option<PathBuf> {
    let search = std::env::var_os("PATH")?;
    // A relative entry names a folder of whatever project is open.
    std::env::split_paths(&search).filter(|folder| folder.is_absolute()).find_map(|folder| {
        if cfg!(windows) {
            extensions
                .iter()
                .map(|extension| folder.join(format!("{name}{extension}")))
                // Store aliases such as python.exe are links that cannot be followed.
                .find(|path| std::fs::symlink_metadata(path).is_ok_and(|found| !found.is_dir()))
        } else {
            let path = folder.join(name);
            path.is_file().then_some(path)
        }
    })
}

/// Extensions of programs that start without a shell on Windows.
pub const PROGRAMS: &[&str] = &[".com", ".exe"];

/// The project folder at `path`, or why there is none.
pub fn project(path: &Path) -> Result<PathBuf> {
    let Ok(found) = std::fs::metadata(path) else {
        bail!("No project folder at {}. Check the path given with --cwd.", path.display());
    };
    ensure!(
        found.is_dir(),
        "--cwd takes the project folder, and {} is a file. Give the folder it is in.",
        path.display()
    );
    real(path).with_context(|| format!("Cannot open {}", path.display()))
}

/// Whether `path` is below `dir`. Windows ignores the case of names.
pub fn inside(dir: &Path, path: &Path) -> bool {
    inside_with(dir, path, cfg!(windows))
}

#[derive(Debug, PartialEq, Eq)]
enum Part {
    Anchor(String),
    Normal(String),
    Parent,
}

fn fold(path: &Path, fold_case: bool) -> Vec<Part> {
    let text = |os: &std::ffi::OsStr| {
        let s = os.to_string_lossy();
        if fold_case { s.to_lowercase() } else { s.into_owned() }
    };
    let mut out: Vec<Part> = Vec::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => match out.last() {
                Some(Part::Normal(_)) => {
                    out.pop();
                }
                Some(Part::Anchor(_)) => {}
                Some(Part::Parent) | None => out.push(Part::Parent),
            },
            Component::Prefix(_) | Component::RootDir => out.push(Part::Anchor(text(part.as_os_str()))),
            Component::Normal(_) => out.push(Part::Normal(text(part.as_os_str()))),
        }
    }
    out
}

fn inside_with(dir: &Path, path: &Path, fold_case: bool) -> bool {
    let (dir, path) = (fold(dir, fold_case), fold(path, fold_case));
    if dir.is_empty() {
        matches!(path.first(), Some(Part::Normal(_)))
    } else {
        path.len() > dir.len() && path.starts_with(&dir) && matches!(path.get(dir.len()), Some(Part::Normal(_)))
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn names_that_leave_the_folder_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        for bad in ["", "../a", "a/../b", "/a", "a//b", ".git/config", "a/.GIT/x", "c:/x", r"a\b", "a/."] {
            assert!(safe(dir.path(), bad).is_err(), "{bad}");
        }
        assert_eq!(safe(dir.path(), "a/b.py").unwrap(), dir.path().join("a").join("b.py"));
    }

    #[test]
    fn a_linked_folder_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        fa_sys::fs::link_dir(other.path(), &dir.path().join("link")).unwrap();
        assert!(safe(dir.path(), "link/file").is_err());
    }

    #[test]
    fn inside_means_below() {
        assert!(inside(Path::new("/a/b"), Path::new("/a/b/c")));
        assert!(!inside(Path::new("/a/b"), Path::new("/a/b")));
        assert!(!inside(Path::new("/a/b"), Path::new("/a/bc")));
        assert_eq!(inside(Path::new("/A"), Path::new("/a/b")), cfg!(windows));
    }

    #[test]
    fn inside_folds_parent_traversal_and_relative_boundaries() {
        for (dir, path, expected) in [
            // Multi-level parent traversal out of dir must never count as inside.
            ("/proj/a", "/proj/a/../../etc/passwd", false),
            ("/proj/a", "/proj/a/../b", false),
            ("/proj/a", "/proj/a/..", false),
            ("/proj/a", "/proj/a/sub/../..", false),
            ("/proj/a", "/proj/a/./b/../../c", false),
            // Staying strictly below dir after folding `.` and `..`.
            ("/proj/a", "/proj/a/./b/../c", true),
            ("/proj/a", "/proj/a/foo/../../a/bar", true),
            // Folding to the exact same directory is not strictly inside.
            ("/proj/a", "/proj/a/.", false),
            ("/proj/a", "/proj/a/b/..", false),
            ("/proj/a/..", "/proj", false),
            ("/proj/a/..", "/proj/ab", true),
            // Prefix lookalike rejection.
            ("/proj/a", "/proj/ab", false),
            ("/proj/a", "/proj/ab/c", false),
            // Folding `..` in `dir` itself, including above filesystem root.
            ("/proj/a/b/..", "/proj/a/c", true),
            ("/proj/a/../../x", "/x/y", true),
            ("/a/../../b", "/b/c", true),
            ("/", "/a", true),
            ("/", "/", false),
            // Relative paths, `..` roots, and mixed relative/absolute boundaries.
            ("a/b", "a/b/c", true),
            ("a/b", "a/b/../c", false),
            ("a/b", "a/b/../../a/b/c", true),
            ("a", "/a/b", false),
            ("/a", "a/b", false),
            ("..", "../a", true),
            ("..", "../../a", false),
            ("..", "../..", false),
            ("..", "a", false),
            ("../a", "../a/b", true),
            ("../a", "../../a", false),
            ("../a", "../a/../../b", false),
            ("../a", "../ab", false),
            ("../a/..", "../b", true),
            (".", "a", true),
            (".", ".", false),
            (".", "../a", false),
            (".", "/a", false),
            ("a/..", "b", true),
            ("a/..", "../b", false),
            ("a/..", "/b", false),
        ] {
            assert_eq!(inside(Path::new(dir), Path::new(path)), expected, "inside({dir:?}, {path:?})");
        }

        // Case-insensitive matching (Windows) still folds `..` before comparing prefixes.
        assert!(!inside_with(Path::new("/Proj/A"), Path::new("/proj/a/../../etc/passwd"), true));
        assert!(inside_with(Path::new("/Proj/A"), Path::new("/proj/a/Sub/../File.txt"), true));
        assert!(!inside_with(Path::new("/Proj/A"), Path::new("/proj/ab/file.txt"), true));
    }
}
