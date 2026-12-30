//! Finding the project's source files.

use anyhow::{Context, Result};
use fa_core::fault::Fault;
use fa_core::lang::Language;
use globset::{Glob, GlobSet, GlobSetBuilder};
use ignore::WalkBuilder;
use rayon::prelude::*;
use std::collections::HashSet;
use std::path::{Path, PathBuf};

/// Folders that never hold the project's own source, at any depth.
pub(crate) const SKIP_DIRS: &[&str] = &[
    ".git",
    ".fast",
    "node_modules",
    ".venv",
    "venv",
    "__pycache__",
    "dist",
    "build",
    ".next",
    "coverage",
    "target",
    "vendor",
    "site-packages",
    ".tox",
    ".mypy_cache",
    ".pytest_cache",
    ".ruff_cache",
];

/// Files above this size are generated or data, not source.
pub(crate) const MAX_FILE_BYTES: u64 = 1_500_000;
/// Long lines normally indicate minified or generated code.
pub(crate) const MAX_LINE_CHARS: usize = 5_000;
/// Bound the extra work of parsing inline lookup tables and Unicode ranges.
const MAX_TABLE_BYTES: usize = 64 * 1024;

/// Extra source budget for resolving observed modules through their packages.
pub(crate) const MAX_PACKAGE_FILES: usize = 128;
const MAX_PACKAGE_BYTES: u64 = 4 * 1024 * 1024;

/// What to index.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IndexOptions {
    /// Globs on project-relative paths (`src/**`, `*.py`): when not empty, only matching files are indexed.
    /// A folder name (`src`) means everything under it.
    pub include: Vec<String>,
    /// Globs on project-relative paths: matching files are left out.
    pub exclude: Vec<String>,
    /// The languages to index; empty means all of them.
    pub languages: Vec<Language>,
}

/// A source file found on disk.
#[derive(Debug, Clone)]
pub(crate) struct Candidate {
    pub rel: String,
    pub abs: PathBuf,
    pub language: Language,
}

fn globs(patterns: &[String], what: &str) -> Result<Option<GlobSet>> {
    if patterns.is_empty() {
        return Ok(None);
    }
    let mut b = GlobSetBuilder::new();
    for p in patterns {
        let p = fa_core::norm_path(p.trim());
        let p = p.trim_end_matches('/');
        if p.is_empty() {
            continue;
        }
        for variant in [p.to_string(), format!("{p}/**")] {
            let g = Glob::new(&variant).map_err(|e| {
                anyhow::Error::new(
                    Fault::usage("bad-glob", format!("`{p}` is not a valid pattern in {what}: {e}"))
                        .hint("Use patterns like `src/**` or `*.py`."),
                )
            })?;
            b.add(g);
        }
    }
    Ok(Some(b.build().with_context(|| format!("building the {what} patterns"))?))
}

pub(crate) fn is_declaration_or_stub(rel: &str) -> bool {
    let low = rel.to_ascii_lowercase();
    low.ends_with(".d.ts") || low.ends_with(".d.mts") || low.ends_with(".d.cts") || low.ends_with(".pyi")
}

fn is_minified_name(rel: &str) -> bool {
    let low = rel.to_ascii_lowercase();
    low.ends_with(".min.js") || low.ends_with(".min.mjs") || low.ends_with(".min.cjs")
}

fn package_entry(path: &Path) -> bool {
    matches!(
        path.file_name().and_then(|n| n.to_str()),
        Some(
            "__init__.py"
                | "index.ts"
                | "index.tsx"
                | "index.mts"
                | "index.cts"
                | "index.js"
                | "index.jsx"
                | "index.mjs"
                | "index.cjs"
        )
    )
}

fn named_declaration(head: &str) -> bool {
    let mut parts = head.split_ascii_whitespace();
    if !matches!(parts.next(), Some("var" | "const" | "let")) {
        return false;
    }
    let Some(name) = parts.next() else { return false };
    parts.next().is_none()
        && !name.as_bytes()[0].is_ascii_digit()
        && name.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'$'))
}

// Scanner implementations sometimes keep Unicode ranges on one line. Accept a standalone
// regex literal only when most of the line consists of hexadecimal character escapes.
// No inner slash, statement, identifier or alternative escape can hide in the pattern.
fn unicode_ranges(literal: &str, line_len: usize) -> bool {
    let Some(pattern) = literal.strip_prefix('/').and_then(|s| s.strip_suffix("/g").or_else(|| s.strip_suffix('/')))
    else {
        return false;
    };
    let mut bytes = pattern.as_bytes();
    let mut escaped = 0;
    while let Some((&c, rest)) = bytes.split_first() {
        if c != b'\\' {
            if !c.is_ascii_digit() && !b"[]-|()?:#*".contains(&c) {
                return false;
            }
            bytes = rest;
            continue;
        }
        let digits = match rest.first() {
            Some(b'u') => 4,
            Some(b'x') => 2,
            _ => return false,
        };
        let Some(hex) = rest.get(1..=digits) else { return false };
        if !hex.iter().all(u8::is_ascii_hexdigit) {
            return false;
        }
        escaped += digits + 2;
        bytes = &rest[digits + 1..];
    }
    escaped * 2 > line_len
}

fn scanner_table(line: &[u8]) -> bool {
    let Ok(line) = std::str::from_utf8(line) else { return false };
    let length = line.len();
    let line = line.trim();
    if let Some(literal) = line.strip_prefix("return ").and_then(|s| s.strip_suffix(';')) {
        return unicode_ranges(literal, length);
    }
    let decl = line.strip_prefix("export ").unwrap_or(line).trim_start();
    let Some((head, list)) = decl.split_once('=') else { return false };
    let head = head.trim_end();
    let list = list.trim();
    if let Some(literal) = list.strip_suffix(';')
        && literal.starts_with('/')
    {
        return named_declaration(head) && unicode_ranges(literal, length);
    }
    // A single, named, flat array of decimal literals. Reject calls, spreads and extra declarations.
    if !named_declaration(head.strip_suffix(": number[]").unwrap_or(head)) {
        return false;
    }
    let list = list.strip_suffix(';').unwrap_or(list).trim_end();
    let Some(values) = list.strip_prefix('[').and_then(|s| s.strip_suffix(']')) else { return false };
    let values = values.trim_end();
    values.strip_suffix(',').unwrap_or(values).split(',').all(|value| {
        let value = value.trim();
        value.len() <= 32 && value.parse::<f64>().is_ok_and(f64::is_finite)
    })
}

/// Count characters without the CRLF. A small table inside a JS or TS source
/// file is allowed only if most bytes still belong to ordinary lines.
pub(crate) fn has_long_line(bytes: &[u8], language: Language) -> bool {
    let mut tables = 0;
    bytes.split(|b| *b == b'\n').any(|l| {
        let l = l.strip_suffix(b"\r").unwrap_or(l);
        // Characters never outnumber bytes, so only a line that is long in bytes needs counting.
        if l.len() <= MAX_LINE_CHARS || String::from_utf8_lossy(l).chars().count() <= MAX_LINE_CHARS {
            return false;
        }
        tables += l.len();
        !matches!(language, Language::JavaScript | Language::TypeScript)
            || tables > MAX_TABLE_BYTES
            || tables * 2 >= bytes.len()
            || !scanner_table(l)
    })
}

/// Walks the project and returns the source files that match the options (before looking inside them).
pub(crate) fn walk(root: &Path, opts: &IndexOptions) -> Result<Vec<Candidate>> {
    walk_selected(root, opts, None)
}

/// A quick scan can skip entire directories that the probe did not observe.
/// Probe paths are only a filter. The walker still decides what may be opened.
pub(crate) fn walk_selected(
    root: &Path,
    opts: &IndexOptions,
    selected: Option<&HashSet<&str>>,
) -> Result<Vec<Candidate>> {
    if !root.is_dir() {
        return Err(anyhow::Error::new(
            Fault::usage("no-such-folder", format!("`{}` is not a folder", root.display()))
                .hint("Run the command from the project folder, or pass the right path."),
        ));
    }
    let include = globs(&opts.include, "include")?;
    let exclude = globs(&opts.exclude, "exclude")?;
    let parents = selected.map(|paths| {
        paths
            .iter()
            .flat_map(|path| Path::new(path).ancestors().skip(1))
            .map(|dir| root.join(dir))
            .collect::<HashSet<_>>()
    });
    let walker = WalkBuilder::new(root)
        .hidden(false)
        .git_ignore(true)
        .git_exclude(true)
        .git_global(false)
        .ignore(true)
        .parents(false)
        .require_git(false)
        .follow_links(false)
        .filter_entry(move |e| {
            if e.depth() == 0 {
                return true;
            }
            let is_dir = e.file_type().is_some_and(|t| t.is_dir());
            !is_dir
                || (!e.file_name().to_str().is_some_and(|n| SKIP_DIRS.contains(&n))
                    && parents.as_ref().is_none_or(|dirs| dirs.contains(e.path())))
        })
        .build();
    let mut out = Vec::new();
    let mut packages = Vec::new();
    for entry in walker {
        let Ok(entry) = entry else { continue };
        if !entry.file_type().is_some_and(|t| t.is_file()) {
            continue;
        }
        let Ok(rel_path) = entry.path().strip_prefix(root) else { continue };
        let rel = fa_core::norm_path(&rel_path.to_string_lossy());
        let observed = selected.is_none_or(|paths| paths.contains(rel.as_str()));
        if !observed && !package_entry(rel_path) {
            continue;
        }
        let Some(language) = Language::from_path(&rel) else { continue };
        if is_declaration_or_stub(&rel) || is_minified_name(&rel) {
            continue;
        }
        if !opts.languages.is_empty() && !opts.languages.contains(&language) {
            continue;
        }
        if include.as_ref().is_some_and(|g| !g.is_match(&rel)) || exclude.as_ref().is_some_and(|g| g.is_match(&rel)) {
            continue;
        }
        let size = entry.metadata().ok().map(|m| m.len());
        if size.is_some_and(|bytes| bytes > MAX_FILE_BYTES) {
            continue;
        }
        let candidate = Candidate { rel, abs: entry.path().to_path_buf(), language };
        if observed {
            out.push(candidate);
        } else if let Some(size) = size {
            packages.push((candidate, size));
        }
    }
    if !packages.is_empty() {
        // Only use files already encountered on the way to eligible observed
        // sources of the same language family. No recursive import walking.
        let ancestors: HashSet<_> = out
            .iter()
            .flat_map(|file| Path::new(&file.rel).ancestors().skip(1).map(move |dir| (dir, file.language.adapter())))
            .collect();
        packages.retain(|(file, _)| {
            Path::new(&file.rel).parent().is_some_and(|dir| ancestors.contains(&(dir, file.language.adapter())))
        });
        packages.sort_unstable_by(|(a, _), (b, _)| a.rel.cmp(&b.rel));
        let mut budget = MAX_PACKAGE_BYTES;
        for (file, bytes) in packages.into_iter().take(MAX_PACKAGE_FILES) {
            if bytes <= budget {
                budget -= bytes;
                out.push(file);
            }
        }
    }
    out.sort_by(|a, b| a.rel.cmp(&b.rel));
    Ok(out)
}

/// The project's source files, relative to `root`, with forward slashes, sorted.
///
/// Honours `.gitignore`; always skips `.git`, `.fast`, `node_modules`, virtual environments,
/// caches, build output (`dist`, `build`, `target`, `.next`, `coverage`) and `vendor`; leaves out
/// declaration files (`*.d.ts`), Python stubs (`*.pyi`), minified files and files over 1.5 MB.
/// Lines over 5,000 characters are excluded except for bounded numeric arrays in JavaScript
/// and TypeScript sources. `include` and `exclude` are globs.
pub fn discover(root: &Path, opts: &IndexOptions) -> Result<Vec<String>> {
    let found = walk(root, opts)?;
    let mut kept: Vec<String> = found
        .par_iter()
        .filter(|c| std::fs::read(&c.abs).map(|b| !has_long_line(&b, c.language)).unwrap_or(true))
        .map(|c| c.rel.clone())
        .collect();
    kept.sort();
    Ok(kept)
}
