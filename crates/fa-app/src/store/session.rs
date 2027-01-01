//! What is saved about one `find`, in the format 4.5.0 wrote.

use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Session {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub engine: Option<String>,
    pub id: String,
    pub root: PathBuf,
    pub created: String,
    /// The commit and the tree of the private copy that was measured.
    pub commit: String,
    pub tree: String,
    /// The `node_modules` folders the copies share with the project.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub modules: Option<Vec<String>>,
    pub request: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub execution: Option<Value>,
    pub scan: Value,
    #[serde(default)]
    pub attempts: Vec<Value>,
}

/// 4.5.0 kept sessions with a second confirmation under a name of their own.
const FILES: [&str; 2] = ["session.json", "session-confirmation.json"];

/// The file of the session in `dir`, when one was saved.
pub fn file(dir: &Path) -> Option<PathBuf> {
    FILES.iter().map(|name| dir.join(name)).find(|path| path.is_file())
}

pub fn read(dir: &Path) -> Result<Option<Session>> {
    let Some(path) = file(dir) else { return Ok(None) };
    let text = std::fs::read(&path).with_context(|| format!("Cannot read {}", path.display()))?;
    let session = serde_json::from_slice(&text).with_context(|| format!("Cannot read {}", path.display()))?;
    Ok(Some(session))
}

pub fn save(dir: &Path, session: &Session) -> Result<()> {
    let path = file(dir).unwrap_or_else(|| dir.join(FILES[0]));
    fa_sys::fs::write_atomic(&path, &serde_json::to_vec_pretty(session)?)
}
