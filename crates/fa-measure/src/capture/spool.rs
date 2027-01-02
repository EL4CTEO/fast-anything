//! Keep a file offset per recording. A single input with thousands of nested
//! objects can expand to several MB in memory. Selecting and splitting a
//! sample never requires the decoded payloads of two calls at the same time.
use anyhow::{Context as _, Result};
use fa_core::capture::{Case, CaseOrigin};
use std::fs::File;
use std::io::{BufRead, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

const SPOOL_BUF_BYTES: usize = 64 * 1024;

pub(super) trait Sample: Clone {
    type Key: Eq + std::hash::Hash;
    fn usable(&self) -> bool;
    fn input_key(&self) -> Option<Self::Key>;
    fn origin(&self) -> CaseOrigin;
    fn raised(&self) -> bool;
    fn number(&mut self, id: String);
}
#[cfg(test)]
impl Sample for Case {
    type Key = String;
    fn usable(&self) -> bool {
        Case::usable(self)
    }
    fn input_key(&self) -> Option<Self::Key> {
        Case::usable(self).then(|| self.input_hash())
    }
    fn origin(&self) -> CaseOrigin {
        self.origin
    }
    fn raised(&self) -> bool {
        self.raised.is_some()
    }
    fn number(&mut self, id: String) {
        self.id = id;
    }
}
#[derive(Clone, Debug)]
pub(super) struct Record {
    path: Arc<PathBuf>,
    offset: u64,
    length: usize,
    id: String,
    pub target: String,
    pub origin: CaseOrigin,
    key: Option<Arc<str>>,
    raised: bool,
    pub mutates: bool,
    pub effects: bool,
}
impl Sample for Record {
    type Key = Arc<str>;
    fn usable(&self) -> bool {
        self.key.is_some()
    }
    fn input_key(&self) -> Option<Self::Key> {
        self.key.clone()
    }
    fn origin(&self) -> CaseOrigin {
        self.origin
    }
    fn raised(&self) -> bool {
        self.raised
    }
    fn number(&mut self, id: String) {
        self.id = id;
    }
}

pub(super) fn index(path: &Path, rows: &mut Vec<Record>) -> Result<()> {
    let source = Arc::new(path.to_owned());
    let mut input = BufReader::with_capacity(
        SPOOL_BUF_BYTES,
        File::open(path).with_context(|| format!("opening {}", path.display()))?,
    );
    let mut offset = 0_u64;
    let mut line = Vec::with_capacity(4096);
    loop {
        line.clear();
        let length = input.read_until(b'\n', &mut line)?;
        if length == 0 {
            break;
        }
        let from = offset;
        offset += length as u64;
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        let case: Case = serde_json::from_slice(&line)
            .with_context(|| format!("invalid case at byte {from} in {}", path.display()))?;
        let key = case.usable().then(|| case.input_hash());
        rows.push(Record {
            path: source.clone(),
            offset: from,
            length,
            id: String::new(),
            key: key.map(Arc::from),
            raised: case.raised.is_some(),
            mutates: case.args_after.is_some() || case.kwargs_after.is_some() || case.this_after.is_some(),
            effects: case.has_effects(),
            origin: case.origin,
            target: case.target,
        });
    }
    Ok(())
}

pub(super) fn write(path: &Path, rows: Vec<Record>) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
    }
    let tmp = path.with_extension("jsonl.tmp");
    {
        let file = File::create(&tmp).with_context(|| format!("writing {}", tmp.display()))?;
        let mut out = BufWriter::with_capacity(SPOOL_BUF_BYTES, file);
        let mut current: Option<(Arc<PathBuf>, BufReader<File>, u64)> = None;
        let mut bytes = Vec::with_capacity(4096);
        for record in rows {
            let need_open =
                current.as_ref().is_none_or(|(name, _, _)| !Arc::ptr_eq(name, &record.path) && name != &record.path);
            if need_open {
                current = Some((
                    record.path.clone(),
                    BufReader::with_capacity(SPOOL_BUF_BYTES, File::open(&*record.path)?),
                    0,
                ));
            }
            let (_, reader, pos) = current.as_mut().context("missing recording file")?;
            if *pos != record.offset {
                reader.seek(SeekFrom::Start(record.offset))?;
                *pos = record.offset;
            }
            bytes.resize(record.length, 0);
            reader.read_exact(&mut bytes)?;
            *pos += record.length as u64;
            let mut case: Case = serde_json::from_slice(&bytes)?;
            // A test script may have changed a recording from an earlier process.
            anyhow::ensure!(
                case.target == record.target
                    && case.usable()
                    && record.key.as_deref() == Some(case.input_hash().as_str()),
                "a recording changed while collecting inputs"
            );
            case.id = record.id;
            case.origin = record.origin;
            serde_json::to_writer(&mut out, &case)?;
            out.write_all(b"\n")?;
        }
        out.flush()?;
    }
    std::fs::rename(&tmp, path).with_context(|| format!("writing {}", path.display()))?;
    Ok(())
}
