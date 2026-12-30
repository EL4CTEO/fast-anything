//! Files and folders: atomic writes, hashes, links, locks and glob matching.

use std::fs::File;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::Duration;

use anyhow::{Context, Result, bail};

pub use crate::glob::glob_match;
pub use crate::stamp::Stamp;

/// Writes `bytes` to `path` so that readers see either the old file or the new one, never half of
/// it: the data goes to a temporary file in the same folder, then replaces the target. Missing
/// parent folders are created. A file that is replaced keeps its permissions (including a
/// read-only mark).
pub fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let parent = match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
        _ => PathBuf::from("."),
    };
    std::fs::create_dir_all(&parent).with_context(|| format!("could not create {}", parent.display()))?;
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let temp = parent.join(format!(".{name}.{}-{}.tmp", std::process::id(), COUNTER.fetch_add(1, Ordering::Relaxed)));

    let written = (|| -> io::Result<()> {
        let mut file = File::create(&temp)?;
        file.write_all(bytes)?;
        file.sync_all()
    })();
    if let Err(error) = written {
        let _ = std::fs::remove_file(&temp);
        return Err(error).with_context(|| format!("could not write {}", temp.display()));
    }
    let old_permissions = std::fs::metadata(path).ok().map(|meta| meta.permissions());
    #[cfg(unix)]
    if let Some(permissions) = &old_permissions {
        // Best effort: the content matters more than the mode bits.
        let _ = std::fs::set_permissions(&temp, permissions.clone());
    }
    // On Windows a reader that has the target open can make the rename fail for a moment.
    let mut attempt = 0;
    let mut cleared_read_only = false;
    loop {
        match std::fs::rename(&temp, path) {
            Ok(()) => break,
            Err(error) if attempt < 10 && is_sharing_violation(&error) => {
                attempt += 1;
                thread::sleep(Duration::from_millis(20 * attempt));
            }
            // A read-only target is not "busy": it is not going to change, so clear the mark once.
            Err(error)
                if !cleared_read_only
                    && cfg!(windows)
                    && error.kind() == io::ErrorKind::PermissionDenied
                    && old_permissions.as_ref().is_some_and(|p| p.readonly()) =>
            {
                cleared_read_only = true;
                make_deletable(path);
            }
            Err(error) => {
                let _ = std::fs::remove_file(&temp);
                return Err(error).with_context(|| format!("could not replace {}", path.display()));
            }
        }
    }
    if cleared_read_only && let Some(permissions) = old_permissions {
        let _ = std::fs::set_permissions(path, permissions);
    }
    Ok(())
}

/// Sixteen hex characters of the BLAKE3 hash of `bytes`: a content id, not a secret.
pub fn hash_bytes(bytes: &[u8]) -> String {
    short(&blake3::hash(bytes))
}

/// [`hash_bytes`] of a file's content, read in pieces so a big file is not loaded whole.
pub fn hash_file(path: &Path) -> Result<String> {
    let mut file = File::open(path).with_context(|| format!("could not read {}", path.display()))?;
    let mut hasher = blake3::Hasher::new();
    io::copy(&mut file, &mut hasher).with_context(|| format!("could not read {}", path.display()))?;
    Ok(short(&hasher.finalize()))
}

/// Hash the original bytes of retained lines. Keep their line endings and
/// avoid buffering an entire command's output when only timings are ignored.
pub fn hash_selected_lines(path: &Path, keep: impl Fn(&[u8]) -> bool) -> Result<String> {
    use std::io::BufRead;
    let file = File::open(path).with_context(|| format!("could not read {}", path.display()))?;
    let mut reader = io::BufReader::new(file);
    let mut hasher = blake3::Hasher::new();
    let mut line = Vec::new();
    while reader.read_until(b'\n', &mut line)? > 0 {
        let body = line.strip_suffix(b"\n").unwrap_or(&line);
        if keep(body.strip_suffix(b"\r").unwrap_or(body)) {
            hasher.update(&line);
        }
        line.clear();
    }
    Ok(short(&hasher.finalize()))
}

fn short(hash: &blake3::Hash) -> String {
    hash.to_hex().as_str()[..16].to_string()
}

/// What [`link_dir`] made.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Linked {
    /// A symbolic link (Unix) or a junction (Windows): the folder is shared, nothing was copied.
    Link,
    /// A junction could not be made, so the folder was copied. Changes in one are not seen in the other.
    Copy,
}

/// Makes `dst` show the contents of the folder `src`: a symbolic link on Unix, a junction on
/// Windows (no administrator rights needed). Only when a junction cannot be made is the folder
/// copied instead. `dst` must not exist; its parent folders are created.
pub fn link_dir(src: &Path, dst: &Path) -> Result<Linked> {
    if !src.is_dir() {
        bail!("cannot link {}: it is not a folder", src.display());
    }
    if std::fs::symlink_metadata(dst).is_ok() {
        bail!("cannot link to {}: something is already there", dst.display());
    }
    if let Some(parent) = dst.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent).with_context(|| format!("could not create {}", parent.display()))?;
    }
    #[cfg(unix)]
    {
        let target = std::fs::canonicalize(src).with_context(|| format!("could not resolve {}", src.display()))?;
        std::os::unix::fs::symlink(&target, dst)
            .with_context(|| format!("could not link {} to {}", dst.display(), target.display()))?;
        Ok(Linked::Link)
    }
    #[cfg(windows)]
    {
        match crate::junction::create(src, dst) {
            Ok(()) => Ok(Linked::Link),
            Err(_) => {
                copy_dir(src, dst)
                    .with_context(|| format!("could not link or copy {} to {}", src.display(), dst.display()))?;
                Ok(Linked::Copy)
            }
        }
    }
}

/// Copies a folder tree. Links inside it are not followed into folders (a link loop would never
/// end); a link to a file is copied as a file.
#[cfg(windows)]
fn copy_dir(src: &Path, dst: &Path) -> io::Result<()> {
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let to = dst.join(entry.file_name());
        let kind = entry.file_type()?;
        if kind.is_dir() {
            copy_dir(&entry.path(), &to)?;
        } else if kind.is_file() || (kind.is_symlink() && entry.path().is_file()) {
            std::fs::copy(entry.path(), &to)?;
        }
    }
    Ok(())
}

/// Deletes a folder, a file or a link. A link (symbolic link or junction) is removed itself and
/// never followed, so what it points to survives. Read-only files are deleted too, and on Windows
/// a file that is briefly in use is retried. A path that is already gone is fine.
pub fn remove_dir_all(path: &Path) -> Result<()> {
    remove_any(path).with_context(|| format!("could not remove {}", path.display()))
}

fn remove_any(path: &Path) -> io::Result<()> {
    let meta = match std::fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    let kind = meta.file_type();
    if kind.is_symlink() {
        // A folder link is removed like a folder (Windows), a file link like a file; neither
        // touches the target.
        return retrying(path, || std::fs::remove_dir(path).or_else(|_| std::fs::remove_file(path)));
    }
    if kind.is_dir() {
        make_deletable(path);
        for entry in std::fs::read_dir(path)? {
            remove_any(&entry?.path())?;
        }
        return retrying(path, || std::fs::remove_dir(path));
    }
    retrying(path, || std::fs::remove_file(path))
}

/// Runs `remove`, retrying a few times when Windows says the path is busy (a virus scanner or an
/// indexer holding it for a moment) and clearing a read-only bit that is in the way.
fn retrying(path: &Path, remove: impl Fn() -> io::Result<()>) -> io::Result<()> {
    let mut attempt = 0;
    loop {
        match remove() {
            Ok(()) => return Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) if attempt < 8 && (is_busy(&error) || error.kind() == io::ErrorKind::PermissionDenied) => {
                make_deletable(path);
                attempt += 1;
                if cfg!(windows) {
                    thread::sleep(Duration::from_millis(25 * attempt));
                } else {
                    // Nothing on Unix is "busy": one try after the permissions are fixed.
                    attempt = 8;
                }
            }
            Err(error) => return Err(error),
        }
    }
}

/// Clears what stops `path` from being deleted: the read-only bit of a file on Windows, a folder
/// without write access on Unix. Links are left alone.
fn make_deletable(path: &Path) {
    let Ok(meta) = std::fs::symlink_metadata(path) else { return };
    if meta.file_type().is_symlink() {
        return;
    }
    #[cfg(windows)]
    {
        let mut permissions = meta.permissions();
        if permissions.readonly() {
            #[allow(clippy::permissions_set_readonly_false)]
            permissions.set_readonly(false);
            let _ = std::fs::set_permissions(path, permissions);
        }
    }
    #[cfg(unix)]
    if meta.is_dir() {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(meta.permissions().mode() | 0o700));
    }
}

/// Windows sharing and lock violations only: a file another program has open for a moment.
/// Never true elsewhere.
fn is_sharing_violation(error: &io::Error) -> bool {
    cfg!(windows) && matches!(error.raw_os_error(), Some(32 | 33))
}

/// Windows sharing and lock violations, access denied, and "directory not empty" while a delete is
/// still settling. Never true elsewhere.
fn is_busy(error: &io::Error) -> bool {
    cfg!(windows) && matches!(error.raw_os_error(), Some(5 | 32 | 33 | 145))
}

/// Copies a file, creating the parent folders of `dst`. An existing `dst` is replaced.
pub fn copy_file(src: &Path, dst: &Path) -> Result<()> {
    if let Some(parent) = dst.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent).with_context(|| format!("could not create {}", parent.display()))?;
    }
    std::fs::copy(src, dst).with_context(|| format!("could not copy {} to {}", src.display(), dst.display()))?;
    Ok(())
}

/// An exclusive advisory lock on a file, released when this value is dropped (or the process ends).
#[derive(Debug)]
pub struct Lock {
    file: File,
    path: PathBuf,
}

impl Lock {
    /// The file that is locked.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        let _ = fs4::FileExt::unlock(&self.file);
    }
}

fn open_lock_file(path: &Path) -> Result<File> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent).with_context(|| format!("could not create {}", parent.display()))?;
    }
    std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path)
        .with_context(|| format!("could not open the lock file {}", path.display()))
}

/// Takes an exclusive lock on `path` (created when missing), waiting until nobody else holds it.
pub fn lock(path: &Path) -> Result<Lock> {
    let file = open_lock_file(path)?;
    fs4::FileExt::lock(&file).with_context(|| format!("could not lock {}", path.display()))?;
    Ok(Lock { file, path: path.to_path_buf() })
}

/// Like [`lock`], but returns `Ok(None)` at once when someone else holds the lock.
pub fn try_lock(path: &Path) -> Result<Option<Lock>> {
    let file = open_lock_file(path)?;
    match fs4::FileExt::try_lock(&file) {
        Ok(()) => Ok(Some(Lock { file, path: path.to_path_buf() })),
        Err(fs4::TryLockError::WouldBlock) => Ok(None),
        Err(fs4::TryLockError::Error(error)) => {
            Err(error).with_context(|| format!("could not lock {}", path.display()))
        }
    }
}

#[cfg(test)]
mod tests;
