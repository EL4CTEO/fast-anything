//! One writer for each project. The system frees the lock when the process that holds it ends.

use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, bail};
use rusqlite::{Connection, ErrorCode};

/// The lock of a project, held until this is dropped. 4.5.0 takes the same one.
#[derive(Debug)]
pub struct Writer {
    _held: Connection,
}

fn file(home: &Path) -> Result<PathBuf> {
    let name = home.file_name().context("a project folder has a name")?.to_string_lossy();
    Ok(home.with_file_name(".writers").join(format!("{name}.sqlite")))
}

fn busy(error: &rusqlite::Error) -> bool {
    matches!(error.sqlite_error_code(), Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked))
}

impl Writer {
    pub fn take(home: &Path) -> Result<Writer> {
        let path = file(home)?;
        crate::store::vault::private_dir(home)?;
        crate::store::vault::private_dir(path.parent().unwrap_or(home))?;
        let held = Connection::open(&path)?;
        held.busy_timeout(std::time::Duration::ZERO)?;
        match held.execute_batch("BEGIN EXCLUSIVE") {
            Ok(()) => Ok(Writer { _held: held }),
            Err(error) if busy(&error) => bail!("Another measurement is running for this project."),
            Err(error) => Err(error).with_context(|| format!("Cannot lock {}", path.display())),
        }
    }

    #[cfg(test)]
    /// Whether another process holds the lock. Asking does not take it.
    pub fn is_taken(home: &Path) -> bool {
        let Ok(path) = file(home) else { return false };
        if !path.exists() {
            return false;
        }
        Connection::open_with_flags(&path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .and_then(|found| {
                found.busy_timeout(std::time::Duration::ZERO)?;
                found.query_row("SELECT count(*) FROM sqlite_schema", [], |_| Ok(()))
            })
            .is_err()
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::Writer;

    #[test]
    fn a_second_writer_waits_for_nothing_and_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("0123456789abcdef");
        assert!(!Writer::is_taken(&home));
        let first = Writer::take(&home).unwrap();
        assert!(Writer::is_taken(&home));
        assert!(Writer::take(&home).unwrap_err().to_string().starts_with("Another measurement"));
        drop(first);
        assert!(!Writer::is_taken(&home));
        Writer::take(&home).unwrap();
    }
}
