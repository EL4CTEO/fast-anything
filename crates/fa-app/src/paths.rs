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
    // The bash that Windows brings starts a Linux that may not be there.
    let brought = |folder: &Path| {
        let folder = folder.to_string_lossy().to_ascii_lowercase();
        cfg!(windows) && name == "bash" && ["system32", "sysnative", "windowsapps"].iter().any(|at| folder.contains(at))
    };
    // A relative entry names a folder of whatever project is open.
    std::env::split_paths(&search).filter(|folder| folder.is_absolute() && !brought(folder)).find_map(|folder| {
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
    let parts = |path: &Path| -> Vec<String> {
        path.components()
            .filter(|part| !matches!(part, Component::CurDir))
            .map(|part| {
                let text = part.as_os_str().to_string_lossy();
                if cfg!(windows) { text.to_lowercase() } else { text.into_owned() }
            })
            .collect()
    };
    let (dir, path) = (parts(dir), parts(path));
    path.len() > dir.len() && path.starts_with(&dir)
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
}
