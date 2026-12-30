//! Verify an entire Cargo snapshot, including the contents of compiler outputs.
//! Only reads files. The coordinator handles ownership and publication.
use anyhow::{Context, Result, ensure};
use rayon::prelude::*;
use serde::Deserialize;
use std::{
    fs::{self, File},
    io::Read,
    path::{Component, Path, PathBuf},
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    root: PathBuf,
    key: String,
    files: Vec<(PathBuf, u64)>,
}

fn artifact(root: &Path, path: &Path, size: u64) -> Result<blake3::Hash> {
    ensure!(path.components().all(|part| matches!(part, Component::Normal(_))), "Invalid Cargo artifact name");
    let file = root.join(path);
    ensure!(
        file.symlink_metadata()?.is_file() && file.canonicalize()?.starts_with(root),
        "Cargo artifact is not a private file"
    );
    let mut input = File::open(file)?.take(size + 1);
    let mut hasher = blake3::Hasher::new();
    hasher.update_reader(&mut input)?;
    ensure!(input.limit() == 1, "Cargo artifact changed size");
    Ok(hasher.finalize())
}

pub(super) fn digest(request: &str) -> Result<String> {
    let Manifest { root, key, files } = serde_json::from_str(request)?;
    ensure!(
        root.is_absolute() && fs::symlink_metadata(&root)?.is_dir() && !files.is_empty(),
        "Expected a private Cargo snapshot"
    );
    let root = root.canonicalize()?;
    let bytes = files.iter().try_fold(0_u64, |sum, (_, size)| sum.checked_add(*size)).context("Invalid size")?;
    ensure!(bytes <= 3 * 1024 * 1024 * 1024, "Cargo snapshot too large");
    // A verification can check two independent copies at the same time.
    // Keep an upper bound on parallel reads and combine in manifest order.
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get().min(4)).min(files.len());
    let pool = rayon::ThreadPoolBuilder::new().num_threads(threads).build()?;
    let hashes: Vec<_> =
        pool.install(|| files.par_iter().map(|(path, size)| artifact(&root, path, *size)).collect::<Result<_>>())?;
    let mut all = blake3::Hasher::new();
    all.update(key.as_bytes());
    for hash in hashes {
        all.update(hash.as_bytes());
    }
    Ok(all.finalize().to_hex().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn complete_files_in_manifest_order_are_required() -> Result<()> {
        let root = tempfile::tempdir()?;
        let verify =
            |list: &[(&str, u64)]| digest(&json!({"root": root.path(), "key": "test", "files": list}).to_string());
        let path = root.path().join("lib.rlib");
        let mut bytes = vec![1; 1_048_577];
        fs::write(&path, &bytes)?;
        fs::write(root.path().join("empty"), [])?;
        let list = [("lib.rlib", bytes.len() as u64), ("empty", 0)];
        let key = verify(&list)?;
        assert_eq!(verify(&list)?, key);
        assert_ne!(verify(&[list[1], list[0]])?, key);
        bytes[524_288] = 2;
        fs::write(&path, &bytes)?;
        assert_ne!(verify(&list)?, key);
        assert!(verify(&[("lib.rlib", list[0].1 - 1)]).is_err());
        assert!(verify(&[("lib.rlib", list[0].1 + 1)]).is_err());
        assert!(verify(&[("../empty", 0)]).is_err());
        assert!(verify(&[("empty", u64::MAX)]).is_err());
        Ok(())
    }
}
