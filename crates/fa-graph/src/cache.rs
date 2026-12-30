//! Per-project, replaceable source metadata. A miss costs a parse, never a scan.
//!
//! The file contains one line per source file, the name of its content ([`Contents::id`], or `-`)
//! and its FileIndex as positional JSON, followed by a BLAKE3 checksum.
//! The checksum includes the format, extractor, resolver, project and scope. Verify it
//! before decoding. No cached path is ever passed to the filesystem.

use crate::build::{Built, Contents, Earlier, Links, build_from};
use crate::discover::{IndexOptions, walk_selected};
use crate::facts::{EXTRACTOR_VERSION, Facts};
use anyhow::{Context as _, Result, ensure};
use fa_core::{Progress, graph::FileIndex};
use rayon::prelude::*;
use serde::Serialize;
use serde_json::ser::{CharEscape, CompactFormatter, Formatter};
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{self, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;
use tempfile::NamedTempFile;

// Bump on any field-order or schema change in FileIndex or its nested types.
const FORMAT: &[u8] = b"fa-graph/v3";
const MAX_BYTES: usize = 128 * 1024 * 1024;
/// Keep the verified input buffer for small incremental rewrites. A large
/// project releases its buffer immediately after decoding as before.
const KEEP_ENCODED_BYTES: usize = 8 * 1024 * 1024;
const MAX_FILES: usize = 100_000;

/// Quick scans index observed sources and nearby package entry points.
/// They never evict a complete map.
#[derive(Debug, Clone, Copy)]
pub enum Scope<'a> {
    Full,
    Observed(&'a HashSet<&'a str>),
}

/// Whether the previous map was available. Reuse counts come from the current scan.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum CacheStatus {
    Cold,
    Warm,
    Rebuilt,
    Unavailable,
}

/// A cached index and the name its content had.
type Row = (FileIndex, Option<String>);
/// The same, to write.
type RowRef<'a> = (&'a FileIndex, Option<&'a str>);

#[derive(Debug, Default)]
struct Saved {
    files: Vec<Row>,
    encoded: Option<String>,
}

/// FileIndex contains fixed-layout structs, vectors and scalar values. Serde's
/// derived readers accept the struct fields in declaration order as an array.
/// Write just those values, keeping JSON escaping and the streaming byte limit.
/// This formatter is private to the index: never use it for maps (whose keys
/// are data), structs with optional field omission, or public JSON.
#[derive(Default)]
struct Positional {
    key: bool,
}

impl Formatter for Positional {
    fn begin_object<W: Write + ?Sized>(&mut self, w: &mut W) -> io::Result<()> {
        self.begin_array(w)
    }

    fn end_object<W: Write + ?Sized>(&mut self, w: &mut W) -> io::Result<()> {
        self.end_array(w)
    }

    fn begin_object_key<W: Write + ?Sized>(&mut self, w: &mut W, first: bool) -> io::Result<()> {
        self.key = true;
        self.begin_array_value(w, first)
    }

    fn begin_object_value<W: Write + ?Sized>(&mut self, _: &mut W) -> io::Result<()> {
        self.key = false;
        Ok(())
    }

    fn begin_string<W: Write + ?Sized>(&mut self, w: &mut W) -> io::Result<()> {
        if self.key { Ok(()) } else { CompactFormatter.begin_string(w) }
    }

    fn end_string<W: Write + ?Sized>(&mut self, w: &mut W) -> io::Result<()> {
        if self.key { Ok(()) } else { CompactFormatter.end_string(w) }
    }

    fn write_string_fragment<W: Write + ?Sized>(&mut self, w: &mut W, s: &str) -> io::Result<()> {
        if self.key { Ok(()) } else { CompactFormatter.write_string_fragment(w, s) }
    }

    fn write_char_escape<W: Write + ?Sized>(&mut self, w: &mut W, c: CharEscape) -> io::Result<()> {
        if self.key { Ok(()) } else { CompactFormatter.write_char_escape(w, c) }
    }
}

fn write_index(w: impl Write, f: &FileIndex) -> serde_json::Result<()> {
    f.serialize(&mut serde_json::Serializer::with_formatter(w, Positional::default()))
}

struct Cache {
    path: PathBuf,
    hash: blake3::Hasher,
}

impl Cache {
    fn digest(path: &Path, resolver: u32) -> blake3::Hasher {
        let mut hash = blake3::Hasher::new();
        hash.update(FORMAT)
            .update(&EXTRACTOR_VERSION.to_le_bytes())
            .update(&resolver.to_le_bytes())
            .update(path.as_os_str().as_encoded_bytes())
            .update(b"\0");
        hash
    }

    fn new(home: &Path, root: &Path, scope: Scope<'_>) -> Result<Self> {
        let home = home.canonicalize()?;
        ensure!(home.is_dir() && !home.starts_with(root.canonicalize()?), "cache must be outside the snapshot");
        let name = match scope {
            Scope::Full => "index-full.faidx",
            Scope::Observed(_) => "index-quick.faidx",
        };
        let path = home.join(name);
        match fs::symlink_metadata(&path) {
            Ok(meta) => ensure!(meta.is_file(), "not a regular cache file"),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        let hash = Self::digest(&path, crate::resolve::RESOLVER_VERSION);
        Ok(Self { path, hash })
    }

    fn read(&self) -> Result<Option<Saved>> {
        let file = match File::open(&self.path) {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        let size = usize::try_from(file.metadata()?.len())?;
        ensure!((blake3::OUT_LEN..=MAX_BYTES).contains(&size), "bad index size");
        let mut buf = Vec::with_capacity(size + 1);
        file.take(size as u64 + 1).read_to_end(&mut buf)?;
        ensure!(buf.len() == size, "index changed while reading");
        let (body, checksum) = buf.split_at(size - blake3::OUT_LEN);
        ensure!(self.hash.clone().update(body).finalize().as_bytes() == checksum, "stale or corrupt index");
        buf.truncate(size - blake3::OUT_LEN);
        let text = String::from_utf8(buf)?;
        let rows: Vec<_> = text.lines().take(MAX_FILES + 1).collect();
        ensure!(rows.len() <= MAX_FILES, "too many index entries");
        let files = rows
            .into_par_iter()
            .map(|row| {
                let (id, row) = row.split_once(' ').context("bad index row")?;
                let f: FileIndex = serde_json::from_str(row)?;
                ensure!(Facts::version_of(&f.imports) == Some(EXTRACTOR_VERSION), "stale extractor");
                Ok((f, (id != "-").then(|| id.to_string())))
            })
            .collect::<Result<Vec<_>>>()?;
        ensure!(files.windows(2).all(|p| p[0].0.path < p[1].0.path), "invalid index order");
        let encoded = (text.capacity() <= KEEP_ENCODED_BYTES).then_some(text);
        Ok(Some(Saved { files, encoded }))
    }

    fn write<'a>(
        &self,
        files: impl ExactSizeIterator<Item = RowRef<'a>>,
        limit: usize,
        reuse: Option<(&str, &[String])>,
    ) -> Result<()> {
        ensure!(files.len() <= MAX_FILES, "too many index entries");
        let mut tmp = NamedTempFile::new_in(self.path.parent().ok_or_else(|| io::Error::other("no cache parent"))?)?;
        let mut writer = BufWriter::with_capacity(
            128 * 1024,
            DigestWriter { file: tmp.as_file_mut(), hash: self.hash.clone(), remaining: limit - blake3::OUT_LEN },
        );
        let mut previous = reuse.map(|(body, changed)| (body.lines(), changed));
        for (f, id) in files {
            let id = id.filter(|id| !id.is_empty() && !id.contains(char::is_whitespace)).unwrap_or("-");
            writer.write_all(id.as_bytes())?;
            writer.write_all(b" ")?;
            // Same sorted paths and links. Refresh the content ID above even
            // for a copied record. Every parsed file gets fresh hashes below.
            let saved = match &mut previous {
                Some((lines, changed)) => {
                    let (_, json) = lines.next().and_then(|line| line.split_once(' ')).context("missing index row")?;
                    changed.binary_search(&f.path).is_err().then_some(json)
                }
                None => None,
            };
            if let Some(json) = saved {
                writer.write_all(json.as_bytes())?;
            } else {
                write_index(&mut writer, f)?;
            }
            writer.write_all(b"\n")?;
        }
        writer.flush()?;
        let checksum = writer.get_ref().hash.finalize();
        drop(writer);
        tmp.write_all(checksum.as_bytes())?;
        tmp.persist(&self.path)?;
        Ok(())
    }

    fn refresh(
        &self,
        built: &mut Built,
        retained: &[Row],
        contents: Option<&dyn Contents>,
        status: CacheStatus,
        limit: usize,
        encoded: Option<&str>,
    ) -> CacheStatus {
        fn named<'a>(f: &'a FileIndex, contents: Option<&'a dyn Contents>) -> RowRef<'a> {
            (f, contents.and_then(|known| known.id(&f.path)))
        }
        let row = |f| named(f, contents);
        let current = &built.graph.files;
        // Historical quick entries are optional. If the combined map no
        // longer fits, give the current selection the entire budget.
        if !retained.is_empty() && current.len() + retained.len() <= MAX_FILES {
            let retained = retained.iter().map(|(f, id)| (f, id.as_deref()));
            let mut merged: Vec<RowRef<'_>> = current.iter().map(row).chain(retained).collect();
            merged.sort_unstable_by(|a, b| a.0.path.cmp(&b.0.path));
            if self.write(merged.into_iter(), limit, None).is_ok() {
                return status;
            }
        }
        let reuse = encoded.map(|body| (body, built.changed.as_slice()));
        if self.write(current.iter().map(row), limit, reuse).is_ok() {
            return status;
        }
        // The last committed map may be several scans old. Parsing and
        // reuse still describe actual work, but repeating removals would
        // imply a comparison with the immediately preceding scan.
        built.removed.clear();
        built.report.files_removed = 0;
        CacheStatus::Unavailable
    }
}

/// Limit bytes on disk even for unusually large individual symbols. Buffer
/// above the digest so each update covers many JSON tokens.
struct DigestWriter<'a> {
    file: &'a mut File,
    hash: blake3::Hasher,
    remaining: usize,
}

impl Write for DigestWriter<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if buf.len() > self.remaining {
            return Err(io::Error::other("index exceeds cache budget"));
        }
        self.file.write_all(buf)?;
        self.remaining -= buf.len();
        self.hash.update(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

/// [`build_cached_with`] for a tree of which nothing is known: every file is read.
pub fn build_cached(
    root: &Path,
    opts: &IndexOptions,
    home: &Path,
    progress: &dyn Progress,
    scope: Scope<'_>,
) -> Result<(Built, CacheStatus)> {
    build_cached_with(root, opts, home, progress, scope, None)
}

/// Index the current snapshot, sharing only source metadata between snapshots
/// under the same private project directory. Always rediscover. A file is hashed again unless
/// `contents` names the bytes it has now and the cached index was made from those bytes. Relink
/// every graph except a complete map with unchanged inputs to this resolver.
pub fn build_cached_with(
    root: &Path,
    opts: &IndexOptions,
    home: &Path,
    progress: &dyn Progress,
    scope: Scope<'_>,
    contents: Option<&dyn Contents>,
) -> Result<(Built, CacheStatus)> {
    let started = Instant::now();
    progress.step("Mapping sources");
    let selected = match scope {
        Scope::Full => None,
        Scope::Observed(paths) => Some(paths),
    };
    let candidates = walk_selected(root, opts, selected)?;
    let cache = Cache::new(home, root, scope).ok();
    let (Saved { files: previous, encoded }, mut status) = match cache.as_ref().map(Cache::read) {
        Some(Ok(Some(files))) => (files, CacheStatus::Warm),
        Some(Ok(None)) => (Saved::default(), CacheStatus::Cold),
        Some(Err(_)) => (Saved::default(), CacheStatus::Rebuilt),
        None => (Saved::default(), CacheStatus::Unavailable),
    };
    let encoded = encoded.filter(|_| selected.is_none());
    // Missing from a probe does not imply removal. Only entries requested by
    // this probe or discovered as package context can enter its active map.
    let (active, retained) = if let Some(paths) = selected {
        let discovered: HashSet<_> = candidates.iter().map(|c| c.rel.as_str()).collect();
        previous.into_iter().partition(|(f, _)| paths.contains(f.path.as_str()) || discovered.contains(f.path.as_str()))
    } else {
        (previous, Vec::new())
    };
    // A name learned now spares the next scan the read, so it is worth writing down.
    let learned = contents.is_some_and(|known| {
        let named: HashMap<_, _> = active.iter().map(|(f, id)| (f.path.as_str(), id.as_deref())).collect();
        candidates.iter().any(|c| {
            let old = named.get(c.rel.as_str());
            known.id(&c.rel).is_some_and(|id| old.is_some_and(|old| *old != Some(id)))
        })
    });
    let active = active.into_iter().map(|(f, id)| -> Earlier<'static> { (Cow::Owned(f), id) });
    let links = match (scope, status) {
        (Scope::Observed(_), _) => Links::Partial,
        (Scope::Full, CacheStatus::Warm) => Links::CachedFull,
        (Scope::Full, _) => Links::Full,
    };
    let (mut built, unchanged_links) = build_from(candidates, active, contents, progress, started, links);
    let same = status == CacheStatus::Warm && built.changed.is_empty() && built.removed.is_empty() && !learned;
    if let Some(cache) = cache.filter(|_| !same) {
        let previous = encoded.as_deref().filter(|_| unchanged_links);
        status = cache.refresh(&mut built, &retained, contents, status, MAX_BYTES, previous);
    }
    built.report.seconds = started.elapsed().as_secs_f64();
    Ok((built, status))
}

#[cfg(test)]
mod tests {
    use super::*;
    use fa_core::{Language, NoProgress};

    fn files(cache: &Cache) -> Vec<FileIndex> {
        cache.read().unwrap().unwrap().files.into_iter().map(|(file, _)| file).collect()
    }

    #[test]
    fn positional_cache_v3_field_order() {
        use fa_core::graph::{Smell, SmellKind, Symbol};
        // A round trip alone would miss two fields swapping positions in
        // both the reader and writer. Pin the names in serialization order.
        let symbol = Symbol {
            params: vec![Default::default()],
            calls: vec![Default::default()],
            loops: vec![Default::default()],
            smells: vec![Smell { kind: SmellKind::NestedLoop, line: 0, detail: String::new() }],
            ..Default::default()
        };
        let file = FileIndex {
            path: String::new(),
            language: Language::Python,
            hash: String::new(),
            lines: 0,
            parse_errors: 0,
            symbols: vec![symbol],
            imports: vec![Default::default()],
        };
        let named = concat!(
            r#"{"path":"","language":"python","hash":"","lines":0,"parse_errors":0,"symbols":["#,
            r#"{"name":"","kind":"function","line":0,"end_line":0,"params":[{"name":"","type_hint":null,"#,
            r#""default":null,"variadic":false,"keyword_variadic":false,"keyword_only":false}],"returns":null,"#,
            r#""is_async":false,"is_generator":false,"exported":false,"decorators":[],"calls":[{"callee":"","#,
            r#""line":0,"loop_depth":0,"awaited":false,"resolved":null}],"loops":[{"line":0,"end_line":0,"#,
            r#""depth":0,"over":null}],"effects":{"io":[],"nondeterministic":[],"writes_global":[],"#,
            r#""reads_global":[],"mutates_params":[],"reads_self":[],"writes_self":[]},"smells":["#,
            r#"{"kind":"nested-loop","line":0,"detail":""}],"body_hash":""}],"imports":[{"module":"","#,
            r#""names":[],"line":0,"top_level":false,"deferrable":false,"resolved":null}]}"#,
        );
        assert_eq!(serde_json::to_string(&file).unwrap(), named, "review Positional and bump FORMAT");
    }

    #[test]
    fn dense_map_fits_a_smaller_budget_without_losing_source_metadata() {
        let p = crate::tests::Project::new().with_fixtures();
        let home = tempfile::tempdir().unwrap();
        let cache = Cache::new(home.path(), p.root(), Scope::Full).unwrap();
        p.write("café.py", "def show(value='\"\\\\🦀'):\n    print(value)\n");
        let mut built = p.build();
        // A miniature version of a project overflowing the 128 MiB limit:
        // repeated field names alone make ordinary JSON too big.
        let named = serde_json::to_vec(&built.graph).unwrap().len();
        let budget = named * 2 / 3;
        assert_eq!(cache.refresh(&mut built, &[], None, CacheStatus::Cold, budget, None), CacheStatus::Cold);
        assert!(fs::metadata(&cache.path).unwrap().len() <= budget as u64);
        assert_eq!(files(&cache), built.graph.files);
    }

    #[test]
    fn copying_verified_rows_refreshes_ids_and_still_obeys_the_byte_budget() {
        let p = crate::tests::Project::new().with_fixtures();
        let home = tempfile::tempdir().unwrap();
        let cache = Cache::new(home.path(), p.root(), Scope::Full).unwrap();
        let graph = p.build().graph;
        cache.write(graph.files.iter().map(|f| (f, None)), MAX_BYTES, None).unwrap();
        let old = fs::read(&cache.path).unwrap();
        let body = cache.read().unwrap().unwrap().encoded.unwrap();
        let rewrite =
            |limit| cache.write(graph.files.iter().map(|f| (f, Some(f.hash.as_str()))), limit, Some((&body, &[])));
        assert!(rewrite(old.len()).is_err());
        assert_eq!(fs::read(&cache.path).unwrap(), old);
        rewrite(MAX_BYTES).unwrap();
        let rows = cache.read().unwrap().unwrap().files;
        for (f, id) in &rows {
            assert_eq!(id.as_ref(), Some(&f.hash));
        }
        assert_eq!(files(&cache), graph.files);
    }

    #[test]
    fn a_different_resolver_version_invalidates_an_unchanged_full_map() {
        let p = crate::tests::Project::new().with_fixtures();
        let home = tempfile::tempdir().unwrap();
        let mut cache = Cache::new(home.path(), p.root(), Scope::Full).unwrap();
        cache.hash = Cache::digest(&cache.path, crate::resolve::RESOLVER_VERSION.wrapping_add(1));
        let fresh = p.build();
        cache.write(fresh.graph.files.iter().map(|f| (f, None)), MAX_BYTES, None).unwrap();
        let (built, status) =
            build_cached(p.root(), &IndexOptions::default(), home.path(), &NoProgress, Scope::Full).unwrap();
        assert_eq!(status, CacheStatus::Rebuilt);
        assert_eq!(built.report.files_reused, 0);
        assert_eq!(built.graph, fresh.graph);
    }

    #[test]
    fn pre_alias_javascript_index_is_rebuilt_once_then_reused() {
        let root = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let source = "function roll() { const draw = Math.random; return draw(); }";
        fs::write(root.path().join("roll.js"), source).unwrap();
        let cache = Cache::new(home.path(), root.path(), Scope::Full).unwrap();
        let mut old = crate::index_file("roll.js", source, Language::JavaScript);
        // Version 24 did not see through the local alias. Preserve the source
        // hash and a valid checksum, as on a real in-place update.
        old.imports.last_mut().unwrap().names[0] = "version\u{1f}24".into();
        old.symbols[0].effects.nondeterministic.clear();
        cache.write(std::iter::once((&old, None)), MAX_BYTES, None).unwrap();
        let rebuild =
            || build_cached(root.path(), &IndexOptions::default(), home.path(), &NoProgress, Scope::Full).unwrap();
        let (first, status) = rebuild();
        assert_eq!(status, CacheStatus::Rebuilt);
        assert_eq!(first.report.files_parsed, 1);
        assert_eq!(first.graph.files[0].symbols[0].effects.nondeterministic, ["draw"]);
        let (next, status) = rebuild();
        assert_eq!(status, CacheStatus::Warm);
        assert_eq!(next.report.files_reused, 1);
        assert_eq!(next.graph, first.graph);
    }

    #[test]
    fn stale_extractor_fails_open_even_with_a_valid_checksum() {
        let root = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        fs::write(root.path().join("f.py"), "x=1").unwrap();
        let cache = Cache::new(home.path(), root.path(), Scope::Full).unwrap();
        let mut stale = crate::index_file("f.py", "x=1", Language::Python);
        stale.imports.clear();
        cache.write(std::iter::once((&stale, None)), MAX_BYTES, None).unwrap();
        let (built, status) =
            build_cached(root.path(), &IndexOptions::default(), home.path(), &NoProgress, Scope::Full).unwrap();
        assert_eq!(status, CacheStatus::Rebuilt);
        assert_eq!(built.report.files_parsed, 1);
        assert_eq!(files(&cache), built.graph.files);
    }

    #[test]
    fn oversized_cache_is_rejected_and_writes_never_exceed_budget() {
        let root = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let cache = Cache::new(home.path(), root.path(), Scope::Full).unwrap();
        let mut file = File::create(&cache.path).unwrap();
        let mut writer = DigestWriter { file: &mut file, hash: cache.hash.clone(), remaining: 3 };
        writer.write_all(b"abc").unwrap();
        assert!(writer.write_all(b"d").is_err());
        assert_eq!(file.metadata().unwrap().len(), 3);
        file.set_len(MAX_BYTES as u64 + 1).unwrap();
        assert!(cache.read().unwrap_err().to_string().contains("size"));
    }

    #[test]
    fn overflow_discards_optional_history_first_and_suppresses_stale_removal_counts() {
        let p = crate::tests::Project::new();
        let home = tempfile::tempdir().unwrap();
        let cache = Cache::new(home.path(), p.root(), Scope::Full).unwrap();
        p.write("old.py", "x=1");
        let older = p.build();
        cache.write(older.graph.files.iter().map(|f| (f, None)), MAX_BYTES, None).unwrap();
        fs::remove_file(p.root().join("old.py")).unwrap();
        p.write("new.py", "x=2");
        let mut next = crate::build(p.root(), &IndexOptions::default(), &older.graph, &NoProgress).unwrap();
        assert_eq!(next.removed, ["old.py"]);
        let mut encoded = Vec::new();
        write_index(&mut encoded, &next.graph.files[0]).unwrap();
        let one_record = encoded.len() + 3 + blake3::OUT_LEN;
        assert_eq!(
            cache.refresh(&mut next, &[], None, CacheStatus::Warm, one_record - 1, None),
            CacheStatus::Unavailable
        );
        assert_eq!(next.report.files_removed, 0);
        assert!(next.removed.is_empty());
        assert_eq!(next.report.files_parsed, 1);
        assert_eq!(files(&cache), older.graph.files, "previous file survived the failed update");

        let history: Vec<Row> = older.graph.files.iter().map(|f| (f.clone(), None)).collect();
        assert_eq!(cache.refresh(&mut next, &history, None, CacheStatus::Warm, one_record, None), CacheStatus::Warm);
        assert_eq!(files(&cache), next.graph.files, "only the current selection fits");
    }
}
