//! Building the whole map, reusing what did not change.

use crate::discover::{Candidate, IndexOptions, has_long_line, walk};
use crate::facts::{EXTRACTOR_VERSION, Facts};
use crate::text::hash16;
use anyhow::Result;
use fa_core::graph::{FileIndex, Graph};
use fa_core::progress::Progress;
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::borrow::Cow;
use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

/// What one [`build`] did.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct IndexReport {
    /// Source files in the map.
    pub files_total: usize,
    /// Files read and parsed this time (new or changed).
    pub files_parsed: usize,
    /// Files taken unchanged from the previous map.
    pub files_reused: usize,
    /// Files of the previous map that are gone (deleted, ignored or filtered out).
    pub files_removed: usize,
    /// Symbols in the map.
    pub symbols: usize,
    /// Paths of files with syntax errors; their index is best-effort.
    pub parse_errors: Vec<String>,
    /// Wall time of the whole build.
    pub seconds: f64,
}

/// The result of [`build`].
#[derive(Debug, Clone)]
pub struct Built {
    /// The new map, files sorted by path, imports and calls resolved.
    pub graph: Graph,
    /// Files that are new or changed since `previous`, sorted.
    pub changed: Vec<String>,
    /// Files of `previous` that are no longer in the map, sorted.
    pub removed: Vec<String>,
    /// The numbers.
    pub report: IndexReport,
}

/// Source files whose content is known without opening them, because something the caller trusts
/// vouches for it. On Windows the first read of each new file waits for the virus scanner, and a
/// snapshot consists of new files.
pub trait Contents: Sync {
    /// A name of the bytes the file at this project path holds now. Two files with one name have the
    /// same bytes. `None` when only reading the file can tell.
    fn id(&self, path: &str) -> Option<&str>;
    /// Hands the bytes named by `ids` to `each`, in the same order.
    fn read(&self, ids: &[&str], each: &mut dyn FnMut(Vec<u8>) -> Result<()>) -> Result<()>;
}

/// Fewer files than this are read from the disk: asking for their contents starts a process.
const WORTH_ASKING: usize = 16;
/// Contents that may wait for a free thread, in bytes.
const WAITING_BYTES: usize = 64 * 1024 * 1024;

/// An index made earlier, with the name its content had then ([`Contents::id`]).
pub(crate) type Earlier<'a> = (Cow<'a, FileIndex>, Option<String>);

enum Outcome {
    Reused(FileIndex),
    /// Parsed this time; the flag says whether its old edges still fit.
    Parsed(FileIndex, bool),
    Skipped(String),
}

/// Maps the project under `root`.
///
/// Every file whose content hash (16 hex characters of the blake3 hash of its bytes) is unchanged, and
/// whose index was made by this version of the extractors, is taken from `previous` without parsing it
/// again (an index from an older extractor is made again, so a better extractor is never held back by
/// a stored map); the others are parsed in parallel (one parser per
/// thread). Then every import and call is resolved again, because a change in one file can change the
/// meaning of a name in another.
pub fn build(root: &Path, opts: &IndexOptions, previous: &Graph, progress: &dyn Progress) -> Result<Built> {
    build_matching(root, opts, previous, progress, |_| true)
}

/// Limit parsing to selected project paths, keeping the same exclusions, symlink
/// handling and size limits as a full index. A partial graph cannot prove purity.
/// Previously indexed paths outside the selection are not removals.
pub fn build_matching(
    root: &Path,
    opts: &IndexOptions,
    previous: &Graph,
    progress: &dyn Progress,
    keep: impl Fn(&str) -> bool,
) -> Result<Built> {
    let started = Instant::now();
    progress.step("mapping the code");
    let mut candidates = walk(root, opts)?;
    let total = candidates.len();
    candidates.retain(|file| keep(&file.rel));
    let links = if candidates.len() < total { Links::Partial } else { Links::Full };
    let active = previous.files.iter().filter(|file| keep(&file.path)).map(|file| (Cow::Borrowed(file), None));
    Ok(build_from(candidates, active, None, progress, started, links).0)
}

/// Only a verified full cache is known to contain the current resolver's
/// output for exactly the previous files. A caller-supplied graph may have
/// arbitrary edges and a quick cache can contain rows from several probes.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Links {
    Full,
    Partial,
    CachedFull,
}

/// One file on its way into the map.
enum Slot<'a> {
    /// Its bytes are still needed. The index made earlier may turn out to fit them.
    Open(Candidate, Option<Cow<'a, FileIndex>>),
    Done(Outcome),
}

/// The earlier index was made by these extractors for this language.
fn usable(old: &FileIndex, c: &Candidate) -> bool {
    old.language == c.language && Facts::version_of(&old.imports) == Some(EXTRACTOR_VERSION)
}

/// The resolver never reads content hashes or the previous edges themselves.
/// Compare every other field, including private facts and ordering. Comparing
/// the complete records also keeps future graph fields in the check by default.
/// If any check fails anywhere, link() rewrites every edge in the graph.
fn restore_edges(mut old: FileIndex, new: &mut FileIndex) -> bool {
    if old.symbols.len() != new.symbols.len() || old.imports.len() != new.imports.len() {
        return false;
    }
    old.hash.clone_from(&new.hash);
    for (prior, current) in old.imports.iter().zip(&mut new.imports) {
        current.resolved.clone_from(&prior.resolved);
    }
    for (prior, current) in old.symbols.iter_mut().zip(&mut new.symbols) {
        prior.body_hash.clone_from(&current.body_hash);
        for (before, after) in prior.calls.iter().zip(&mut current.calls) {
            after.resolved.clone_from(&before.resolved);
        }
    }
    old == *new
}

fn index_bytes(c: Candidate, old: Option<Cow<'_, FileIndex>>, bytes: &[u8], cached_full: bool) -> Outcome {
    let hash = hash16(bytes);
    match old {
        Some(old) if old.hash == hash && usable(&old, &c) => Outcome::Reused(old.into_owned()),
        _ if has_long_line(bytes, c.language) => Outcome::Skipped(String::new()),
        old => {
            let mut file = crate::index_hashed(c.rel, &String::from_utf8_lossy(bytes), c.language, hash);
            let same = cached_full && old.is_some_and(|old| restore_edges(old.into_owned(), &mut file));
            Outcome::Parsed(file, same)
        }
    }
}

/// Indexes the files whose content is known, while the contents arrive. What cannot be had this way
/// stays open, to be read from the disk.
fn read_known<'a>(
    known: &dyn Contents,
    slots: &mut [Slot<'a>],
    cached_full: bool,
    finished: &(dyn Fn(Outcome) -> Slot<'a> + Sync),
) {
    let mut wanted: Vec<(&str, &mut Slot<'a>)> = slots
        .iter_mut()
        .filter_map(|slot| {
            let Slot::Open(c, _) = slot else { return None };
            Some((known.id(&c.rel)?, slot))
        })
        .collect();
    if wanted.len() < WORTH_ASKING {
        return;
    }
    let ids: Vec<&str> = wanted.iter().map(|(id, _)| *id).collect();
    let waiting = AtomicUsize::new(0);
    rayon::in_place_scope(|scope| {
        let mut slots = wanted.drain(..).map(|(_, slot)| slot);
        // On an error the slots that got nothing are read from the disk.
        let _ = known.read(&ids, &mut |bytes| {
            let Some(slot) = slots.next() else { return Ok(()) };
            let (size, waiting) = (bytes.len(), &waiting);
            let mut work = move || {
                if let Slot::Open(c, old) = slot {
                    let (c, old) = (c.clone(), old.take());
                    *slot = finished(index_bytes(c, old, &bytes, cached_full));
                }
            };
            if waiting.load(Ordering::Relaxed) > WAITING_BYTES {
                work();
            } else {
                waiting.fetch_add(size, Ordering::Relaxed);
                scope.spawn(move |_| {
                    work();
                    waiting.fetch_sub(size, Ordering::Relaxed);
                });
            }
            Ok(())
        });
    });
}

/// Take ownership of disk-backed entries so a warm build never needs two
/// copies of the graph. The public in-memory API still borrows its input.
/// The flag certifies that the complete ordered file set and all edges
/// match the previous cache. Only then can untouched rows be copied as-is.
pub(crate) fn build_from<'a>(
    candidates: Vec<Candidate>,
    previous: impl Iterator<Item = Earlier<'a>>,
    contents: Option<&dyn Contents>,
    progress: &dyn Progress,
    started: Instant,
    links: Links,
) -> (Built, bool) {
    let total = candidates.len();
    let mut prev: HashMap<_, _> = previous.map(|file| (file.0.path.clone(), Some(file))).collect();
    let jobs: Vec<_> = candidates
        .into_iter()
        .map(|c| {
            let old = prev.get_mut(&c.rel).and_then(Option::take);
            (c, old)
        })
        .collect();
    let done = AtomicUsize::new(0);
    let finished = |outcome| -> Slot<'a> {
        let n = done.fetch_add(1, Ordering::Relaxed) + 1;
        if n.is_multiple_of(64) || n == total {
            progress.tick(n as u64, total as u64);
        }
        Slot::Done(outcome)
    };
    let id = |c: &Candidate| contents.and_then(|known| known.id(&c.rel));
    // What an earlier map says about the same bytes comes first. Then the files that need reading.
    let mut slots: Vec<Slot<'a>> = jobs
        .into_par_iter()
        .map(|(c, old)| match (id(&c), old) {
            (Some(now), Some((old, Some(then)))) if now == then && usable(&old, &c) => {
                finished(Outcome::Reused(old.into_owned()))
            }
            (_, old) => Slot::Open(c, old.map(|(old, _)| old)),
        })
        .collect();
    let cached_full = links == Links::CachedFull;
    if let Some(known) = contents {
        read_known(known, &mut slots, cached_full, &finished);
    }
    slots.par_iter_mut().for_each(|slot| {
        if let Slot::Open(c, old) = slot {
            let outcome = match std::fs::read(&c.abs) {
                Err(e) => Outcome::Skipped(format!("skipped {}: {e}", c.rel)),
                Ok(bytes) => index_bytes(c.clone(), old.take(), &bytes, cached_full),
            };
            *slot = finished(outcome);
        }
    });

    let mut files: Vec<FileIndex> = Vec::with_capacity(total);
    let mut changed: Vec<String> = Vec::new();
    let mut reused = 0usize;
    let mut same_inputs = cached_full;
    for slot in slots {
        let Slot::Done(outcome) = slot else { continue };
        match outcome {
            Outcome::Reused(f) => {
                reused += 1;
                files.push(f);
            }
            Outcome::Parsed(f, same) => {
                same_inputs &= same;
                changed.push(f.path.clone());
                files.push(f);
            }
            Outcome::Skipped(msg) => {
                if !msg.is_empty() {
                    progress.warn(&msg);
                }
            }
        }
    }
    // The walk is sorted and the parallel collection preserves its order.
    for file in &files {
        prev.remove(&file.path);
    }
    let mut removed: Vec<String> = prev.into_keys().collect();
    removed.sort();

    let mut graph = Graph { files };
    // Resolution depends only on the ordered file indexes and the partial
    // flag. Even one added or removed file can change links in other files.
    let unchanged_links = same_inputs && removed.is_empty();
    if !unchanged_links {
        progress.detail("connecting imports and calls");
        crate::resolve::link(&mut graph, links == Links::Partial);
    }

    let symbols: usize = graph.files.iter().map(|f| f.symbols.len()).sum();
    let parse_errors: Vec<String> = graph.files.iter().filter(|f| f.parse_errors > 0).map(|f| f.path.clone()).collect();
    let report = IndexReport {
        files_total: graph.files.len(),
        files_parsed: changed.len(),
        files_reused: reused,
        files_removed: removed.len(),
        symbols,
        parse_errors,
        seconds: started.elapsed().as_secs_f64(),
    };
    progress.done(&format!("{} files, {} symbols", report.files_total, report.symbols));
    (Built { graph, changed, removed, report }, unchanged_links)
}
