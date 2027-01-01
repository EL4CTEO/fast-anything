//! Moves what was measured in built JavaScript back to the TypeScript it came from, through local
//! source maps or, without one, the `rootDir` and `outDir` of a tsconfig.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use anyhow::{Context as _, Result, bail, ensure};
use fa_core::graph::{Symbol as Declared, SymbolKind};
use fa_core::lang::Language;
use serde::Deserialize;

use crate::find::scan::{Level, Scan, Symbol};
use crate::project::{local, normalize, npm::re, tsconfig};
use crate::{find::languages, git, paths};

const LIMIT: u64 = 8_000_000;
const NOT_FOUND: &str = "Missing declared source map";

fn is_js(file: &str) -> bool {
    Language::from_path(file) == Some(Language::JavaScript)
}

/// A regular file inside `base`, small enough to read, reached through no link.
fn checked(base: &Path, path: &Path) -> Option<PathBuf> {
    let file = paths::safe(base, &local(base, path)?).ok()?;
    std::fs::metadata(&file).is_ok_and(|m| m.is_file() && m.len() <= LIMIT).then_some(file)
}

fn percent_decoded(text: &str) -> String {
    let mut bytes = Vec::with_capacity(text.len());
    let mut rest = text.as_bytes();
    while let [first, tail @ ..] = rest {
        let hex = tail.get(..2).and_then(|h| u8::from_str_radix(std::str::from_utf8(h).ok()?, 16).ok());
        match hex {
            Some(byte) if *first == b'%' => {
                bytes.push(byte);
                rest = &tail[2..];
            }
            _ => {
                bytes.push(*first);
                rest = tail;
            }
        }
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

/// The local file a URL means, seen from `dir`. Nothing is ever fetched.
fn local_url(dir: &Path, url: &str) -> Option<PathBuf> {
    let url = url.split(['?', '#']).next().unwrap_or_default();
    let path = if let Some(path) = url.strip_prefix("file://") {
        // No host. `file:///C:/x` on Windows.
        let path = path.strip_prefix('/')?;
        if cfg!(windows) { path.to_owned() } else { format!("/{path}") }
    } else {
        // Another scheme, or another host. One letter is a Windows drive.
        let scheme = url.split_once(':').is_some_and(|(s, _)| s.len() > 1 && !s.contains('/'));
        if scheme || url.starts_with("//") {
            return None;
        }
        url.to_owned()
    };
    Some(normalize(&dir.join(percent_decoded(&path))))
}

/// The bytes of base64 text, padded or not.
fn base64(text: &str) -> Option<Vec<u8>> {
    let mut bytes = Vec::with_capacity(text.len() * 3 / 4);
    let (mut held, mut bits) = (0u32, 0);
    for c in text.trim_end_matches('=').bytes() {
        held = (held << 6) | u32::from(digit(c)?);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            bytes.push((held >> bits).to_le_bytes()[0]);
        }
    }
    Some(bytes)
}

fn digit(c: u8) -> Option<u8> {
    Some(match c {
        b'A'..=b'Z' => c - b'A',
        b'a'..=b'z' => c - b'a' + 26,
        b'0'..=b'9' => c - b'0' + 52,
        b'+' => 62,
        b'/' => 63,
        _ => return None,
    })
}

/// Where a piece of a built line comes from: source number and 1-based line.
type Origin = Option<(usize, u32)>;

/// Each built line's pieces, left to right.
fn mappings(text: &str) -> Option<Vec<Vec<Origin>>> {
    // Source and line are running totals over the whole file.
    let (mut source, mut line) = (0i64, 0i64);
    let mut rows = Vec::new();
    for row in text.split(';') {
        let mut column = 0i64;
        let mut pieces = Vec::new();
        for segment in row.split(',').filter(|s| !s.is_empty()) {
            let mut fields = Vec::with_capacity(5);
            let (mut value, mut shift) = (0i64, 0);
            for c in segment.bytes() {
                let digit = i64::from(digit(c)?);
                value |= (digit & 31).checked_shl(shift)?;
                shift += 5;
                if digit & 32 == 0 {
                    fields.push(if value & 1 == 0 { value >> 1 } else { -(value >> 1) });
                    (value, shift) = (0, 0);
                }
            }
            column += fields.first()?;
            let origin = match fields.get(1..3) {
                Some(&[file, row]) => {
                    source += file;
                    line += row;
                    Some((usize::try_from(source).ok()?, u32::try_from(line + 1).ok()?))
                }
                _ => None,
            };
            pieces.push((column, origin));
        }
        pieces.sort_by_key(|piece| piece.0);
        rows.push(pieces.into_iter().map(|piece| piece.1).collect());
    }
    Some(rows)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MapFile {
    version: u32,
    source_root: Option<String>,
    sources: Vec<Option<String>>,
    sources_content: Option<Vec<Option<String>>>,
    mappings: String,
}

struct SourceMap {
    /// The local file each source means.
    sources: Vec<Option<PathBuf>>,
    contents: Vec<Option<String>>,
    rows: Vec<Vec<Origin>>,
}

impl SourceMap {
    fn parse(json: &[u8], dir: &Path) -> Result<SourceMap> {
        let map: MapFile = serde_json::from_slice(json)?;
        ensure!(map.version == 3, "Unsupported source map");
        let root = map.source_root.filter(|r| !r.is_empty()).map(|r| format!("{}/", r.trim_end_matches('/')));
        let sources = map
            .sources
            .iter()
            .map(|source| local_url(dir, &format!("{}{}", root.as_deref().unwrap_or_default(), source.as_ref()?)));
        Ok(SourceMap {
            sources: sources.collect(),
            contents: map.sources_content.unwrap_or_default(),
            rows: mappings(&map.mappings).context("Bad source map")?,
        })
    }

    /// The map a built file declares or has next to it.
    fn of(base: &Path, file: &Path) -> Result<Option<SourceMap>> {
        let source = std::fs::read_to_string(file)?;
        let declared = re!(r"(?:^|\n)\s*//[#@]\s*sourceMappingURL=(\S+)\s*$")
            .and_then(|r| r.captures(&source))
            .and_then(|c| c.get(1))
            .map(|url| url.as_str());
        let dir = file.parent().unwrap_or(base);
        if let Some(url) = declared.filter(|url| url.starts_with("data:")) {
            let data = re!(r"(?i)^data:application/json(?:;charset=[^;,]+)?;base64,([A-Za-z0-9+/=]+)$")
                .and_then(|r| r.captures(url))
                .context("Unsupported embedded source map")?;
            let json = base64(&data[1]).context("Unsupported embedded source map")?;
            return SourceMap::parse(&json, dir).map(Some);
        }
        let named = match declared {
            Some(url) => local_url(dir, url).context("Only local source maps are allowed")?,
            None => {
                let mut name = file.as_os_str().to_owned();
                name.push(".map");
                PathBuf::from(name)
            }
        };
        match checked(base, &named) {
            Some(map) => SourceMap::parse(&std::fs::read(&map)?, map.parent().unwrap_or(base)).map(Some),
            None if declared.is_some() => bail!(NOT_FOUND),
            None => Ok(None),
        }
    }
}

/// A TypeScript module and its functions.
struct Unit {
    file: String,
    text: String,
    functions: Vec<Declared>,
}

impl Unit {
    /// The function a measured name and line mean, when only one can be it.
    fn find(&self, name: &str, line: u32) -> Option<&Declared> {
        let last = |name: &str| name.rsplit('.').next().unwrap_or(name).to_owned();
        let wanted = last(name);
        let all: Vec<&Declared> = self.functions.iter().filter(|f| last(&f.name) == wanted).collect();
        let around: Vec<&&Declared> = all.iter().filter(|f| f.line <= line && f.end_line >= line).collect();
        match (around.as_slice(), all.as_slice()) {
            ([one], _) => Some(one),
            (_, [one]) if line == 0 || one.line.abs_diff(line) <= 2 => Some(one),
            _ => None,
        }
    }
}

struct Mapped {
    symbol: Symbol,
    via: &'static str,
    lines: Vec<(u32, f64)>,
}

// The profiler counts by line. A built line that holds code from distant source lines, as in a bundle,
// says nothing about any of them. A statement the compiler joined counts for the line it starts on.
const JOINED: u32 = 3;

fn move_lines(lines: &[(u32, f64)], rows: &[Vec<Origin>], source: usize, function: &Declared) -> Vec<(u32, f64)> {
    let mut moved: Vec<(u32, f64)> = Vec::new();
    for &(line, share) in lines {
        let pieces = (line as usize).checked_sub(1).and_then(|at| rows.get(at));
        let from: Vec<(usize, u32)> = pieces.into_iter().flatten().flatten().copied().collect();
        let Some(&(_, start)) = from.first() else { continue };
        if from.iter().any(|&(file, row)| file != source || row.abs_diff(start) > JOINED)
            || !(function.line..=function.end_line).contains(&start)
        {
            continue;
        }
        match moved.iter_mut().find(|(row, _)| *row == start) {
            Some(entry) => entry.1 += share,
            None => moved.push((start, share)),
        }
    }
    moved.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
    moved
}

/// Finds original sources. Only local and unambiguous ones count.
struct Resolver<'a> {
    base: &'a Path,
    files: HashSet<String>,
    maps: HashMap<PathBuf, Option<Rc<SourceMap>>>,
    units: HashMap<String, Option<Rc<Unit>>>,
}

impl Resolver<'_> {
    fn unit(&mut self, path: &Path) -> Option<Rc<Unit>> {
        let file = local(self.base, path)?;
        let language = Language::from_path(&file).filter(|l| *l == Language::TypeScript)?;
        if !self.files.contains(&file) || languages::is_protected(&file) {
            return None;
        }
        let base = self.base;
        self.units
            .entry(file)
            .or_insert_with_key(|file| {
                let text = std::fs::read_to_string(checked(base, &base.join(file))?).ok()?;
                let mut functions = fa_graph::index_file(file, &text, language).symbols;
                functions.retain(|s| s.kind != SymbolKind::Class);
                Some(Rc::new(Unit { file: file.clone(), text, functions }))
            })
            .clone()
    }

    fn lookup(&mut self, live: &Symbol, lines: &[(u32, f64)]) -> Result<Option<Mapped>> {
        let Some(path) = checked(self.base, &self.base.join(&live.file)) else { return Ok(None) };
        let map = match self.maps.get(&path) {
            Some(known) => known.clone(),
            None => {
                let map = SourceMap::of(self.base, &path)?.map(Rc::new);
                self.maps.insert(path.clone(), map.clone());
                map
            }
        };
        let moved = |unit: &Unit, function: &Declared| Symbol {
            file: unit.file.clone(),
            name: live.name.clone(),
            line: function.line,
        };
        let Some(map) = map else { return Ok(self.by_config(live, &path, moved)) };
        let row = (live.line as usize).checked_sub(1).and_then(|at| map.rows.get(at));
        let Some(&Some((source, line))) = row.and_then(|row| row.first()) else { return Ok(None) };
        let Some(Some(original)) = map.sources.get(source) else { return Ok(None) };
        let Some(unit) = self.unit(original) else { return Ok(None) };
        let unix = |text: &str| text.replace("\r\n", "\n");
        if map.contents.get(source).and_then(Option::as_ref).is_some_and(|c| unix(c) != unix(&unit.text)) {
            return Ok(None);
        }
        Ok(unit.find(&live.name, line).map(|function| Mapped {
            symbol: moved(&unit, function),
            via: "sourcemap",
            lines: move_lines(lines, &map.rows, source, function),
        }))
    }

    /// With no map: an explicit rootDir and outDir, one source of the same name, one such function.
    fn by_config(&mut self, live: &Symbol, built: &Path, moved: impl Fn(&Unit, &Declared) -> Symbol) -> Option<Mapped> {
        let config = tsconfig::nearest(built.parent()?)?;
        local(self.base, &config)?;
        let folders = tsconfig::read(&config).ok()?;
        let suffix = local(&folders.out_dir?, built)?;
        let stem = folders.root_dir?.join(Path::new(&suffix).with_extension(""));
        let mut matches = ["ts", "tsx", "cts", "mts"].iter().filter_map(|extension| {
            let mut name = stem.clone().into_os_string();
            name.push(".");
            name.push(extension);
            let source = PathBuf::from(name);
            self.files.contains(&local(self.base, &source)?).then_some(source)
        });
        let (Some(source), None) = (matches.next(), matches.next()) else { return None };
        let unit = self.unit(&source)?;
        let function = unit.find(&live.name, 0)?;
        Some(Mapped { symbol: moved(&unit, function), via: "tsconfig", lines: Vec::new() })
    }
}

pub fn map_emitted(scan: &mut Scan, base: &Path) -> Result<()> {
    if !scan.built || scan.level != Level::Replay {
        return Ok(());
    }
    let files: HashSet<String> =
        git::run(base, &["ls-files", "-z"])?.split('\0').filter(|f| !f.is_empty()).map(str::to_owned).collect();
    let mut resolver = Resolver { base, files, maps: HashMap::new(), units: HashMap::new() };
    let mut moved: HashMap<String, Symbol> = HashMap::new();
    let mut skipped = BTreeSet::new();
    for hot in &mut scan.hot {
        let live = hot.symbol.clone();
        if !hot.known || !is_js(&live.file) {
            continue;
        }
        // A broken map can never allow a change outside the copy: it only leaves the function as is.
        if let Ok(Some(found)) = resolver.lookup(&live, hot.lines.as_deref().unwrap_or_default()) {
            moved.insert(live.id(), found.symbol.clone());
            hot.runtime = Some(live);
            hot.mapping = Some(found.via.to_owned());
            hot.symbol = found.symbol;
            hot.lines = (!found.lines.is_empty()).then_some(found.lines);
        } else if !resolver.files.contains(&live.file) || languages::is_protected(&live.file) {
            hot.known = false;
            skipped.insert(live.file);
        }
    }
    for target in scan.issues.iter_mut().flat_map(|issue| &mut issue.targets) {
        if let Some(found) = moved.get(&target.id()) {
            *target = found.clone();
        }
    }
    if !moved.is_empty() {
        scan.notes.push(format!(
            "Mapped {} measured functions to their TypeScript sources. Replays use the rebuilt JavaScript.",
            moved.len()
        ));
    }
    if !skipped.is_empty() {
        scan.notes.push(format!(
            "No editable source for {} emitted or protected modules. Enable sourceMap in tsconfig.json to locate original TypeScript.",
            skipped.len()
        ));
    }
    Ok(())
}
