//! The byte code of the Python modules a measured run imports.
//!
//! A run without it compiles every module it imports, every time. For a program with many modules
//! that is most of the run, and time that nobody who has the program installed ever waits for. So a
//! run in a private copy reads and writes byte code like any other Python program, but in a folder of
//! ours (`PYTHONPYCACHEPREFIX`): the copy stays as Git made it, and so do the folders outside it.
//!
//! Python itself decides whether a stored module is still that of its source. The part of the folder
//! that belongs to a copy is thrown away with [`Bytecode`], so nothing goes from one request to the next.

use std::path::{Component, Path, PathBuf};
use std::time::SystemTime;

const OFF: &str = "PYTHONDONTWRITEBYTECODE";
const FOLDER: &str = "PYTHONPYCACHEPREFIX";
/// Bytes of byte code that Python compiles in a second on a common PC. Only an order of size.
const COMPILED_PER_S: f64 = 5e6;

/// The folder shared by every copy, for as long as the copies under `state` are used. The modules of
/// Python itself and of installed packages stay in it, those of the copies are removed at both ends.
#[derive(Debug)]
pub struct Bytecode {
    parts: Vec<PathBuf>,
}

impl Bytecode {
    /// `folder` is the shared folder, `state` the folder that holds the private copies.
    pub fn new(folder: &Path, state: &Path) -> Bytecode {
        let mut parts = vec![part_of(folder, state)];
        // A program can also find itself by the real name of its folder.
        if let Ok(real) = state.canonicalize() {
            let real = part_of(folder, &real);
            if !parts.contains(&real) {
                parts.push(real);
            }
        }
        parts.retain(|part| part != folder);
        let kept = Bytecode { parts };
        kept.clear();
        kept
    }

    fn clear(&self) {
        for part in &self.parts {
            let _ = fa_sys::fs::remove_dir_all(part);
        }
    }
}

impl Drop for Bytecode {
    fn drop(&mut self) {
        self.clear();
    }
}

/// Where Python keeps the byte code of the modules under `dir`: the full path without its drive.
fn part_of(folder: &Path, dir: &Path) -> PathBuf {
    folder.join(dir.components().filter(|c| matches!(c, Component::Normal(_))).collect::<PathBuf>())
}

/// Lets a run keep byte code in `folder`, unless the project or the person chose otherwise.
/// `inherited` tells whether a variable is set in the environment the run inherits. Returns whether the
/// run may.
pub(crate) fn allow(env: &mut Vec<(String, String)>, folder: &Path, inherited: &dyn Fn(&str) -> bool) -> bool {
    let ours = |(key, value): &(String, String)| key == OFF && value == "1";
    let first = env.iter().position(ours);
    let chosen =
        env.iter().enumerate().any(|(n, (key, _))| Some(n) != first && [OFF, FOLDER].iter().any(|name| key == name));
    if chosen || inherited(OFF) || inherited(FOLDER) {
        return false;
    }
    // Set but empty is the same as not set for Python.
    env.push((OFF.to_string(), String::new()));
    env.push((FOLDER.to_string(), folder.to_string_lossy().into_owned()));
    true
}

/// Removes the byte code of `files` of the copy at `tree`. A module is known by the size and the second
/// of its source: one that was changed and put back within that second would pass for the original.
pub(crate) fn forget(folder: &Path, tree: &Path, files: &[&str]) {
    let real = tree.canonicalize().ok();
    for name in files.iter().filter(|name| name.ends_with(".py")) {
        for tree in [Some(tree), real.as_deref()].into_iter().flatten() {
            let source = part_of(folder, &tree.join(name));
            let (Some(dir), Some(stem)) = (source.parent(), source.file_stem()) else { continue };
            let start = format!("{}.", stem.to_string_lossy());
            for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
                if entry.file_name().to_string_lossy().starts_with(&start) {
                    let _ = std::fs::remove_file(entry.path());
                }
            }
        }
    }
}

/// About how many seconds went into the byte code written to `folder` since `then`.
pub(crate) fn compile_s(folder: &Path, then: SystemTime) -> f64 {
    let mut bytes = 0;
    let mut folders = vec![folder.to_path_buf()];
    while let Some(next) = folders.pop() {
        for entry in std::fs::read_dir(next).into_iter().flatten().flatten() {
            let Ok(kind) = entry.file_type() else { continue };
            if kind.is_dir() {
                folders.push(entry.path());
            } else if let Ok(meta) = entry.metadata()
                && meta.modified().is_ok_and(|at| at >= then)
            {
                bytes += meta.len();
            }
        }
    }
    bytes as f64 / COMPILED_PER_S
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs.iter().map(|(k, v)| ((*k).to_string(), (*v).to_string())).collect()
    }

    #[test]
    fn a_run_keeps_byte_code_unless_somebody_chose_otherwise() {
        let folder = Path::new("cache");
        let mut plain = env(&[(OFF, "1"), ("TERM", "dumb")]);
        assert!(allow(&mut plain, folder, &|_| false));
        assert_eq!(plain[2..], env(&[(OFF, ""), (FOLDER, "cache")]));
        for chosen in [env(&[(OFF, "1"), (OFF, "1")]), env(&[(OFF, "1"), (FOLDER, "mine")])] {
            let mut same = chosen.clone();
            assert!(!allow(&mut same, folder, &|_| false));
            assert_eq!(same, chosen);
        }
        for name in [OFF, FOLDER] {
            let mut same = env(&[(OFF, "1")]);
            assert!(!allow(&mut same, folder, &|asked| asked == name));
            assert_eq!(same, env(&[(OFF, "1")]));
        }
    }

    #[test]
    fn only_the_part_of_the_copies_goes_away() {
        let dir = tempfile::tempdir().unwrap();
        let (folder, state) = (dir.path().join("pyc"), dir.path().join("session"));
        std::fs::create_dir_all(&state).unwrap();
        let copy = part_of(&folder, &state).join("base");
        let library = folder.join("lib");
        for made in [&copy, &library] {
            std::fs::create_dir_all(made).unwrap();
            std::fs::write(made.join("m.pyc"), [0; 1000]).unwrap();
        }
        assert!(compile_s(&folder, SystemTime::UNIX_EPOCH) > compile_s(&library, SystemTime::UNIX_EPOCH));
        let later = SystemTime::now() + std::time::Duration::from_secs(60);
        assert_eq!(compile_s(&folder, later), 0.0);
        let kept = Bytecode::new(&folder, &state);
        assert!(!copy.exists() && library.join("m.pyc").exists());
        std::fs::create_dir_all(&copy).unwrap();
        drop(kept);
        assert!(!copy.exists() && library.join("m.pyc").exists());
    }
}
