//! The files of a project as they are now, written into a private Git repository.
//!
//! Git gets them as one stream and keeps them in one pack, on every system: an object of its own for
//! each file takes much longer (first done for macOS and Linux by @maralski, pull request 263).

use std::collections::HashSet;
use std::io::{Read as _, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context as _, Result, bail, ensure};
use rayon::prelude::*;

use crate::{Progress, git, store::private};

/// Files up to this size are read together, in groups of at most this many files and bytes.
const SMALL: u64 = 1024 * 1024;
const GROUP: usize = 96;
const GROUP_BYTES: u64 = 3 * SMALL;

/// Never part of a copy, whatever the project says about them.
const GENERATED: &[&str] = &["__pycache__/", "*.pyc", "target/", ".DS_Store"];

/// A file of the project that goes into the copy.
#[derive(Debug, Clone)]
pub struct Source {
    /// Relative to the project, forward slashes.
    pub path: String,
    full: PathBuf,
    size: u64,
    executable: bool,
}

/// The settings of a private repository: which files it leaves alone, and that it keeps every byte.
pub fn configure(tree: &Path) -> Result<()> {
    let info = tree.join(".git").join("info");
    std::fs::create_dir_all(&info)?;
    let names: Vec<&str> = private::NAMES.iter().chain(GENERATED).copied().collect();
    std::fs::write(info.join("exclude"), names.join("\n") + "\n")?;
    // Files with mixed line endings stay as they are, and no filter of the project runs.
    std::fs::write(info.join("attributes"), "* -text -crlf -filter -ident !working-tree-encoding\n")?;
    Ok(())
}

fn exclusions() -> impl Iterator<Item = String> {
    private::NAMES
        .iter()
        .flat_map(|name| [format!(":(exclude,icase,glob)**/{name}"), format!(":(exclude,icase,glob)**/{name}/**")])
}

/// The files of `root` that Git tracks or would add. `private` is the new repository of the copy, whose
/// rules decide when the project is in no repository of its own.
pub fn files(root: &Path, private: &Path, progress: Progress) -> Result<Vec<Source>> {
    let listed = match own_repository(root)? {
        Some(listed) => listed,
        None => loose(root, private)?,
    };
    if listed.nested > 0 {
        progress(&format!("Skipping nested repositories · {}", listed.nested));
    }
    if listed.submodules > 0 {
        progress(&format!("Skipping submodules · {}", listed.submodules));
    }
    let mut reader = Reader { root, parents: HashSet::from([root.to_path_buf()]) };
    let mut seen = HashSet::new();
    let mut found = Vec::with_capacity(listed.paths.len());
    for (path, executable) in listed.paths {
        // A conflict lists one path several times.
        if seen.insert(path.clone())
            && let Some(source) = reader.read(path, executable)?
        {
            found.push(source);
        }
    }
    Ok(found)
}

#[derive(Default)]
struct Listed {
    paths: Vec<(String, bool)>,
    nested: usize,
    submodules: usize,
}

/// The inventory of the repository the project is in, with the ignore rules of its parent folders.
fn own_repository(root: &Path) -> Result<Option<Listed>> {
    let Some(top) = root.ancestors().find(|dir| dir.join(".git").exists()) else { return Ok(None) };
    let mut args: Vec<String> =
        ["ls-files", "--cached", "--others", "--stage", "-t", "--exclude-standard", "-z"].map(String::from).into();
    args.extend(private::NAMES.iter().chain(GENERATED).map(|name| format!("--exclude={name}")));
    args.extend(["--".into(), ".".into()]);
    args.extend(exclusions());
    let text = git::run(root, &args)?;
    // A project chosen on purpose below an ignored folder still has its own files.
    if text.is_empty() && top != root && git::command(root, &["check-ignore", "-q", "--", "."])?.run()?.success() {
        return Ok(None);
    }
    let mut listed = Listed::default();
    for entry in text.split('\0').filter(|entry| !entry.is_empty()) {
        let (path, executable) = if let Some(path) = entry.strip_prefix("? ") {
            (path, false)
        } else {
            // `H 100644 <object> 0<tab>path`
            let (head, path) = entry.split_once('\t').context("Unexpected Git inventory record.")?;
            let mode = head.split(' ').nth(1).context("Unexpected Git inventory record.")?;
            // Another repository at one commit of it, often not even downloaded.
            if mode == "160000" {
                listed.submodules += 1;
                continue;
            }
            (path, mode == "100755" && head.ends_with(" 0"))
        };
        // Git names another repository inside this one as a folder.
        if path.ends_with('/') {
            listed.nested += 1;
        } else {
            listed.paths.push((path.to_string(), executable));
        }
    }
    Ok(Some(listed))
}

fn loose(root: &Path, private: &Path) -> Result<Listed> {
    let mut args =
        vec![format!("--git-dir={}", private.join(".git").display()), format!("--work-tree={}", root.display())];
    args.extend(["ls-files", "--others", "--exclude-standard", "-z", "--", "."].map(String::from));
    args.extend(exclusions());
    // An index that does not exist: every file counts as new.
    let none = private.join(".git").join("no-index");
    let text = git::output(root, git::command(root, &args)?.env("GIT_INDEX_FILE", none).run()?)?;
    let paths: Vec<&str> = text.split('\0').filter(|path| !path.is_empty()).collect();
    if let Some(nested) = paths.iter().find_map(|path| path.strip_suffix('/')) {
        bail!("Linked sources or submodules require a narrower project root. {nested}");
    }
    Ok(Listed { paths: paths.into_iter().map(|path| (path.to_string(), false)).collect(), ..Listed::default() })
}

struct Reader<'a> {
    root: &'a Path,
    /// Folders already seen to be plain folders of this project.
    parents: HashSet<PathBuf>,
}

impl Reader<'_> {
    /// `false` when the folder is gone or a file now has its name.
    fn plain(&mut self, dir: &Path) -> Result<bool> {
        if self.parents.contains(dir) {
            return Ok(true);
        }
        match dir.parent() {
            Some(parent) if self.plain(parent)? => {}
            _ => return Ok(false),
        }
        let Ok(kind) = std::fs::symlink_metadata(dir) else { return Ok(false) };
        if kind.is_file() {
            return Ok(false);
        }
        ensure!(
            kind.is_dir() && !dir.join(".git").exists(),
            "Linked sources or submodules require a narrower project root. {}",
            dir.display()
        );
        self.parents.insert(dir.to_path_buf());
        Ok(true)
    }

    /// Nothing for a path Git still lists and that is deleted, or a folder now.
    fn read(&mut self, path: String, listed_executable: bool) -> Result<Option<Source>> {
        let proper = path.split('/').all(|part| {
            !matches!(part, "" | "." | "..")
                && !part.eq_ignore_ascii_case(".git")
                && !(cfg!(windows) && part.contains([':', '\\']))
        });
        ensure!(proper, "Invalid path in the project: {path}");
        let full = self.root.join(&path);
        if !self.plain(full.parent().unwrap_or(self.root))? {
            return Ok(None);
        }
        let Ok(kind) = std::fs::symlink_metadata(&full) else { return Ok(None) };
        if kind.is_dir() && !full.join(".git").exists() {
            return Ok(None);
        }
        ensure!(kind.is_file(), "Linked sources or submodules require a narrower project root. {path}");
        #[cfg(unix)]
        let executable = {
            use std::os::unix::fs::PermissionsExt as _;
            let _ = listed_executable;
            kind.permissions().mode() & 0o100 != 0
        };
        // Windows has no such mark on a file: the index of the project knows it.
        #[cfg(not(unix))]
        let executable = listed_executable;
        Ok(Some(Source { path, full, size: kind.len(), executable }))
    }
}

/// A path as fast-import reads it.
fn quoted(path: &str) -> Vec<u8> {
    let mut out = vec![b'"'];
    for byte in path.bytes() {
        match byte {
            b'"' | b'\\' => out.extend([b'\\', byte]),
            0..0x20 | 0x7f => out.extend(format!("\\{byte:03o}").bytes()),
            _ => out.push(byte),
        }
    }
    out.push(b'"');
    out
}

fn header(source: &Source) -> Vec<u8> {
    let mode = if source.executable { "100755" } else { "100644" };
    let mut out = format!("M {mode} inline ").into_bytes();
    out.extend(quoted(&source.path));
    out.extend(format!("\ndata {}\n", source.size).bytes());
    out
}

/// The record of one small file. One more byte than expected is asked for, to notice a file that grows.
fn record(source: &Source) -> Result<Vec<u8>> {
    let mut out = header(source);
    let start = out.len();
    std::fs::File::open(&source.full)
        .and_then(|file| file.take(source.size + 1).read_to_end(&mut out))
        .with_context(|| format!("Cannot read {}", source.path))?;
    ensure!((out.len() - start) as u64 == source.size, "{} changed while it was read. Try again.", source.path);
    out.push(b'\n');
    Ok(out)
}

fn write_all(sources: &[Source], mut out: impl Write, progress: Progress) -> Result<()> {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
    write!(
        out,
        "commit refs/heads/baseline\ncommitter Fast Anything <local@fast.invalid> {now} +0000\ndata 9\nSnapshot\n\n"
    )?;
    let mut rest = sources;
    while let Some(first) = rest.first() {
        let taken = if first.size > SMALL {
            out.write_all(&header(first))?;
            let file = std::fs::File::open(&first.full).with_context(|| format!("Cannot read {}", first.path))?;
            let copied = std::io::copy(&mut file.take(first.size + 1), &mut out)?;
            ensure!(copied == first.size, "{} changed while it was read. Try again.", first.path);
            out.write_all(b"\n")?;
            1
        } else {
            let mut bytes = 0;
            let group = rest.iter().take(GROUP).take_while(|source| {
                bytes += source.size;
                source.size <= SMALL && bytes <= GROUP_BYTES
            });
            let count = group.count();
            let records: Vec<Vec<u8>> = rest[..count].par_iter().map(record).collect::<Result<_>>()?;
            for record in records {
                out.write_all(&record)?;
            }
            count
        };
        rest = &rest[taken..];
        progress(&format!("Reading project files · {} / {}", sources.len() - rest.len(), sources.len()));
    }
    out.write_all(b"\ndone\n")?;
    Ok(())
}

/// Commits `sources` to the branch of the new repository at `base`.
pub fn commit(base: &Path, sources: &[Source], progress: Progress) -> Result<()> {
    // One tree of unrelated files: looking for similar ones and packing them tighter costs more than it
    // saves. Nothing waits for the disk either; a scan can be made again.
    let args = [
        "-c",
        "pack.compression=0",
        "-c",
        "core.fsync=none",
        // Git takes a pack of fewer than 100 objects apart again, into one file for each.
        "-c",
        "fastimport.unpackLimit=0",
        "fast-import",
        "--depth=0",
        "--big-file-threshold=1048576",
        "--quiet",
        "--done",
    ];
    let mut importer = git::command(base, &args)?.timeout(Duration::from_secs(600)).pipe_stdin().spawn()?;
    let stdin = importer.take_stdin().context("Git takes no input")?;
    std::thread::scope(|scope| {
        // Git can stop at any moment. Waiting for it here is what notices that, and a time limit.
        let writer = scope.spawn(move || write_all(sources, stdin, progress));
        let done = importer.wait();
        let written = match writer.join() {
            Ok(written) => written,
            Err(panic) => std::panic::resume_unwind(panic),
        };
        // A closed pipe is what a failed Git leaves behind: its own words say why.
        match written {
            Err(error)
                if !error
                    .downcast_ref::<std::io::Error>()
                    .is_some_and(|e| e.kind() == std::io::ErrorKind::BrokenPipe) =>
            {
                Err(error)
            }
            _ => git::output(base, done).map(drop),
        }
    })
}

/// The tree of `sources` in the objects of `base`, through an index of its own.
pub fn tree(root: &Path, base: &Path, index: &Path, sources: &[Source]) -> Result<String> {
    let flags = [format!("--git-dir={}", base.join(".git").display()), format!("--work-tree={}", root.display())];
    let update = |args: &[&str], paths: String| -> Result<()> {
        let args: Vec<&str> = flags.iter().map(String::as_str).chain(args.iter().copied()).collect();
        git::output(root, git::command(root, &args)?.env("GIT_INDEX_FILE", index).stdin_text(paths).run()?).map(drop)
    };
    let list = |sources: &mut dyn Iterator<Item = &Source>| sources.map(|source| source.path.clone() + "\0").collect();
    update(&["update-index", "--add", "-z", "--stdin"], list(&mut sources.iter()))?;
    let executable: String = list(&mut sources.iter().filter(|source| source.executable));
    if !executable.is_empty() {
        update(&["update-index", "--chmod=+x", "-z", "--stdin"], executable)?;
    }
    let written = git::command(base, &["write-tree"])?.env("GIT_INDEX_FILE", index).run()?;
    Ok(git::output(base, written)?.trim().to_string())
}

#[cfg(test)]
mod tests {
    use super::quoted;

    #[test]
    fn paths_are_quoted_for_git() {
        assert_eq!(quoted("a b/è.py"), "\"a b/è.py\"".as_bytes());
        assert_eq!(quoted("a\"b\\c\n"), br#""a\"b\\c\012""#);
    }
}
