//! Install the scripts embedded in a language adapter into a private session.
//! A bundle can start several harnesses in parallel, including after an upgrade.

use anyhow::{Context, Result};
use std::fs;
use std::io::Write;
use std::path::Path;

pub const STAMP_FILE: &str = ".stamp";

/// Include names as well as contents and delimit each field.
pub fn fingerprint(files: &[(&str, &str)]) -> u64 {
    let mut all = Vec::new();
    for (name, text) in files {
        all.extend_from_slice(name.as_bytes());
        all.push(0);
        all.extend_from_slice(text.as_bytes());
        all.push(0);
    }
    crate::fnv64(&all)
}

fn replace(path: &Path, text: &str) -> Result<()> {
    let mut pending = tempfile::NamedTempFile::new_in(path.parent().context("missing runtime directory")?)?;
    pending.write_all(text.as_bytes()).with_context(|| format!("writing {}", path.display()))?;
    let mut attempt = 0;
    loop {
        match pending.persist(path) {
            Ok(_) => return Ok(()),
            // A Windows reader can briefly deny delete sharing. Never unlink
            // its file to retry a move: that can remove a successful writer.
            Err(e) if cfg!(windows) && matches!(e.error.raw_os_error(), Some(32 | 33)) && attempt < 10 => {
                pending = e.file;
                attempt += 1;
                std::thread::sleep(std::time::Duration::from_millis(10 * attempt));
            }
            Err(e) => return Err(e.error).with_context(|| format!("replacing {}", path.display())),
        }
    }
}

/// Publish the stamp last. A failed or interrupted refresh will be repaired on
/// the next call, even if a different binary resumes the session.
pub fn install(dir: &Path, files: &[(&str, &str)], stamp: &str) -> Result<()> {
    let marker = dir.join(STAMP_FILE);
    let current = || {
        // A stamp can survive a removed or truncated script. Do not follow a
        // link out of the private runtime directory when checking a file.
        fs::symlink_metadata(&marker).is_ok_and(|m| m.is_file())
            && fs::read_to_string(&marker).is_ok_and(|s| s.trim() == stamp)
            && files.iter().all(|(name, text)| {
                fs::symlink_metadata(dir.join(name)).is_ok_and(|m| m.is_file() && (m.len() > 0 || text.is_empty()))
            })
    };
    if current() {
        return Ok(());
    }
    fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    let lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(dir.join(".install.lock"))
        .context("opening the runtime installation lock")?;
    lock.lock().context("locking the runtime installation")?;
    if current() {
        return Ok(());
    }
    if marker.exists() {
        replace(&marker, "")?;
    }
    for (name, text) in files {
        replace(&dir.join(name), text)?;
    }
    replace(&marker, stamp)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_current_stamp_cannot_hide_a_truncated_script() {
        let dir = tempfile::tempdir().unwrap();
        let files = [("probe.js", "start();"), ("empty.js", "")];
        install(dir.path(), &files, "v1").unwrap();
        let probe = dir.path().join("probe.js");
        fs::write(&probe, "").unwrap();
        install(dir.path(), &files, "v1").unwrap();
        assert_eq!(fs::read_to_string(&probe).unwrap(), "start();");
        assert_eq!(fs::read_to_string(dir.path().join("empty.js")).unwrap(), "");
    }

    #[test]
    fn interrupted_upgrade_invalidates_the_old_stamp_and_releases_the_lock() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let old = [("one.js", "old")];
        install(root, &old, "v1").unwrap();
        fs::create_dir(root.join("blocked")).unwrap();
        let next = [("one.js", "new"), ("blocked", "two")];
        assert!(install(root, &next, "v2").is_err());
        assert_ne!(fs::read_to_string(root.join(STAMP_FILE)).unwrap(), "v1");
        install(root, &old, "v1").unwrap();
        assert_eq!(fs::read_to_string(root.join("one.js")).unwrap(), "old");
        assert!(root.join("blocked").is_dir());
        assert!(!fs::read_dir(root).unwrap().flatten().any(|e| e.file_name().to_string_lossy().starts_with(".tmp")));
    }
}
