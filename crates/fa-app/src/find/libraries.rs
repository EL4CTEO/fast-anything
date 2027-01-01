//! The compiled external crates of a Rust project, kept between its private copies.
//!
//! A first build of the dependencies can take minutes, and every copy starts without one. Cargo keeps each
//! crate in a folder of its own, `<profile>/build/<crate>/<hash>`, so those of other people's crates can be
//! copied. The project's own crates are always built again: Cargo knows them by name and time, and would
//! take the program of one copy for that of another. (That is also why the copies cannot share one
//! `build-dir`.)

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
use rayon::prelude::*;
use regex::Regex;

use crate::sha256;

const STORE: &str = ".cargo-libraries-v3";
/// More than this is not worth copying for every trial.
const MOST: u64 = 3 << 30;

/// Puts the libraries kept from an earlier build into a new copy. Without them Cargo only takes longer.
pub fn lend(home: &Path, tree: &Path) {
    let target = tree.join("target");
    if let Some((key, _)) = external(tree)
        && !target.exists()
        && copy(&home.join(STORE).join(key), &target).is_err()
    {
        let _ = fa_sys::fs::remove_dir_all(&target);
    }
}

/// Keeps the libraries of a finished build. Only those of the latest `Cargo.lock` stay.
pub fn keep(home: &Path, tree: &Path) {
    let Some((key, names)) = external(tree) else { return };
    let store = home.join(STORE);
    if store.join(&key).exists() {
        return;
    }
    let fresh = home.join(format!("{STORE}.new"));
    let done = (|| {
        let _ = fa_sys::fs::remove_dir_all(&fresh);
        let units = units(&tree.join("target"), &names)?;
        let size: u64 = units.par_iter().map(|unit| size(&tree.join("target").join(unit))).sum();
        if units.is_empty() || size > MOST {
            return Ok(());
        }
        units.par_iter().try_for_each(|unit| copy(&tree.join("target").join(unit), &fresh.join(&key).join(unit)))?;
        let _ = fa_sys::fs::remove_dir_all(&store);
        // Complete or not there at all.
        std::fs::rename(&fresh, &store).context("Cannot keep the compiled libraries")
    })();
    if done.is_err() {
        let _ = fa_sys::fs::remove_dir_all(&fresh);
    }
}

/// A key for `Cargo.lock` and the crates in it that come from elsewhere and share no name with one of the
/// project.
fn external(tree: &Path) -> Option<(String, BTreeSet<String>)> {
    if std::env::var_os("CARGO_TARGET_DIR").is_some() {
        return None;
    }
    let lock = std::fs::read_to_string(tree.join("Cargo.lock")).ok()?;
    let line = |block: &str, key: &str| {
        block.lines().find_map(|line| Some(line.strip_prefix(key)?.trim().trim_matches('"').to_string()))
    };
    let (mut elsewhere, mut own) = (BTreeSet::new(), BTreeSet::new());
    for block in lock.split("[[package]]").skip(1) {
        // Another table may follow the last package.
        let block = block.split("\n[").next().unwrap_or(block);
        let Some(name) = line(block, "name = ") else { continue };
        if line(block, "source = ").is_some() {
            elsewhere.insert(name)
        } else {
            own.insert(name)
        };
    }
    let names: BTreeSet<String> = elsewhere.difference(&own).cloned().collect();
    (!names.is_empty()).then(|| (sha256::hex(lock.as_bytes())[..16].to_string(), names))
}

fn folders(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else { return Vec::new() };
    entries.flatten().filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir())).map(|e| e.path()).collect()
}

/// The finished units of the named crates, relative to `target`.
fn units(target: &Path, names: &BTreeSet<String>) -> Result<Vec<PathBuf>> {
    let hash = Regex::new("^[a-f0-9]{16}$")?;
    // `release/build`, or `x86_64-pc-windows-msvc/release/build` with a target.
    let profiles = folders(target).into_iter().flat_map(|dir| {
        let inner = folders(&dir);
        std::iter::once(dir).chain(inner)
    });
    let mut found = Vec::new();
    for dir in profiles.flat_map(|profile| folders(&profile.join("build"))) {
        if !dir.file_name().is_some_and(|name| names.contains(&*name.to_string_lossy())) {
            continue;
        }
        for unit in folders(&dir) {
            // Cargo empties the mark of a unit before it compiles it, and writes the hash when it is done.
            let finished = std::fs::read_dir(unit.join("fingerprint")).is_ok_and(|marks| {
                marks.flatten().any(|mark| {
                    mark.path().extension().is_none()
                        && std::fs::read_to_string(mark.path()).is_ok_and(|text| hash.is_match(&text))
                })
            });
            if finished {
                found.push(unit.strip_prefix(target)?.to_path_buf());
            }
        }
    }
    Ok(found)
}

fn size(dir: &Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(dir) else { return 0 };
    entries
        .flatten()
        .map(|entry| match entry.metadata() {
            Ok(meta) if meta.is_dir() => size(&entry.path()),
            Ok(meta) => meta.len(),
            Err(_) => 0,
        })
        .sum()
}

/// Copies a folder with the times of its files, which Cargo compares.
fn copy(from: &Path, to: &Path) -> Result<()> {
    let entries: Vec<_> = std::fs::read_dir(from)?.collect::<std::io::Result<_>>()?;
    std::fs::create_dir_all(to)?;
    entries.par_iter().try_for_each(|entry| {
        let (kind, to) = (entry.file_type()?, to.join(entry.file_name()));
        if kind.is_dir() {
            return copy(&entry.path(), &to);
        }
        anyhow::ensure!(kind.is_file(), "a link among the compiled libraries");
        std::fs::copy(entry.path(), &to)?;
        // Windows keeps the time by itself.
        #[cfg(unix)]
        std::fs::File::options()
            .write(true)
            .open(&to)?
            .set_times(std::fs::FileTimes::new().set_modified(entry.metadata()?.modified()?))?;
        Ok(())
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    const LOCK: &str = "version = 4\n\n[[package]]\nname = \"app\"\nversion = \"0.1.0\"\n\n[[package]]\nname = \"serde\"\nversion = \"1.0.0\"\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\n\n[[package]]\nname = \"app\"\nversion = \"2.0.0\"\nsource = \"registry+x\"\n\n[[patch.unused]]\nname = \"other\"\nsource = \"registry+x\"\n";

    #[test]
    fn only_finished_crates_of_others_are_kept() {
        let dir = tempfile::tempdir().unwrap();
        let (home, first, second) = (dir.path().join("home"), dir.path().join("a"), dir.path().join("b"));
        for tree in [&first, &second] {
            std::fs::create_dir_all(tree).unwrap();
            std::fs::write(tree.join("Cargo.lock"), LOCK).unwrap();
        }
        std::fs::create_dir_all(&home).unwrap();
        let unit = |krate: &str, hash: &str, mark: &str| {
            let unit = first.join("target/release/build").join(krate).join(hash);
            std::fs::create_dir_all(unit.join("fingerprint")).unwrap();
            std::fs::create_dir_all(unit.join("out")).unwrap();
            std::fs::write(unit.join("fingerprint/lib-x"), mark).unwrap();
            std::fs::write(unit.join("out/libx.rlib"), krate).unwrap();
        };
        unit("serde", "0123456789abcdef", "fedcba9876543210");
        unit("serde", "1123456789abcdef", "");
        unit("app", "2123456789abcdef", "fedcba9876543210");
        keep(&home, &first);
        lend(&home, &second);
        let build = second.join("target/release/build");
        let rlib = "serde/0123456789abcdef/out/libx.rlib";
        assert_eq!(std::fs::read_to_string(build.join(rlib)).unwrap(), "serde");
        let time = |path: &Path| path.metadata().unwrap().modified().unwrap();
        assert_eq!(time(&build.join(rlib)), time(&first.join("target/release/build").join(rlib)));
        assert!(!build.join("serde/1123456789abcdef").exists() && !build.join("app").exists());

        // Another lock file has other libraries.
        let third = dir.path().join("c");
        std::fs::create_dir_all(&third).unwrap();
        std::fs::write(third.join("Cargo.lock"), LOCK.replace("1.0.0", "1.0.1")).unwrap();
        lend(&home, &third);
        assert!(!third.join("target").exists());
    }
}
