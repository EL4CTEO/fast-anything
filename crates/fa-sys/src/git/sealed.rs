//! What is still as Git checked it out, found without starting Git and without opening a file.
//!
//! The coordinator creates [`SEAL`] in the git folder of a private copy as soon as Git has written
//! its files, before any program runs there. A file whose size and times are the ones Git noted in
//! the index, and which the system last changed before the seal, holds the bytes of its index entry.
//! The change time is what makes this stricter than Git's own test: a program that rewrites a file
//! and puts the modification time back cannot put that one back.
//!
//! This matters most on Windows, where starting Git costs more than a short workload, and where the
//! first read of each new file waits for the virus scanner.

use super::Runner;
use crate::stamp::Stamp;
use anyhow::{Context as _, Result, ensure};
use rayon::iter::Either;
use rayon::prelude::*;
use std::collections::HashMap;
use std::io::{BufRead as _, BufReader, Read as _};
use std::path::{Path, PathBuf};

/// The file whose change time says when the copy was complete, inside `.git`.
pub const SEAL: &str = "fast-anything-sealed";

/// A tracked file that nobody changed since the checkout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SealedFile {
    /// What the file system says about it now.
    pub stamp: Stamp,
    /// The Git object with its content.
    pub blob: String,
}

/// The files of a private copy that are as Git left them.
#[derive(Debug, Clone)]
pub struct Sealed {
    tree: PathBuf,
    /// By path relative to the tree, forward slashes.
    pub files: HashMap<String, SealedFile>,
    /// The files Git takes for unchanged, by size and modification time, that were written or touched
    /// after the seal: only reading them tells.
    pub hidden: Vec<String>,
    /// Every tracked file is in `files`, and the index and HEAD are the ones of the checkout. The
    /// tree is then clean.
    pub complete: bool,
}

impl Sealed {
    /// Looks at the copy at `tree`. `None` when it has no seal or its index is in a form that is
    /// not read here; the caller then asks Git and reads the files.
    pub fn of(tree: &Path) -> Option<Sealed> {
        let git = tree.join(".git");
        let seal = Stamp::of(&git.join(SEAL)).filter(|seal| seal.exact)?;
        let before = |path: &Path| Stamp::of(path).is_some_and(|s| s.exact && s.changed < seal.changed);
        let entries = entries(&std::fs::read(git.join("index")).ok()?)?;
        let total = entries.len();
        let (files, hidden): (HashMap<_, _>, Vec<_>) = entries
            .into_par_iter()
            .filter_map(|entry| {
                let stamp = Stamp::of(&tree.join(&entry.path))?;
                let same = entry.plain && stamp.len == u64::from(entry.size) && stamp.same_git_time(entry.modified);
                let untouched = stamp.modified == entry.modified && stamp.exact && stamp.changed < seal.changed;
                same.then_some(if untouched {
                    Either::Left((entry.path, SealedFile { stamp, blob: entry.blob }))
                } else {
                    Either::Right(entry.path)
                })
            })
            .partition_map(|file| file);
        let branch = std::fs::read_to_string(git.join("HEAD")).ok()?;
        let complete = files.len() == total
            && before(&git.join("index"))
            && before(&git.join("HEAD"))
            // A branch that moved, or one kept in another file, is for Git to judge.
            && branch.trim_end().strip_prefix("ref: ").is_some_and(|name| before(&git.join(name)));
        Some(Sealed { tree: tree.to_path_buf(), files, hidden, complete })
    }

    /// Hands the content of `blobs` to `each`, in the same order, read from Git's pack by one
    /// process. An error can come after some of them.
    pub fn read(&self, blobs: &[&str], each: &mut dyn FnMut(Vec<u8>) -> Result<()>) -> Result<()> {
        let runner = Runner::new(&self.tree)?;
        let mut list = blobs.join("\n");
        list.push('\n');
        let mut running =
            runner.command(&["cat-file", "--batch", "--buffer"]).stdin_text(list).pipe_stdout().spawn()?;
        let mut output = BufReader::with_capacity(256 * 1024, running.take_stdout().context("no output from git")?);
        for blob in blobs {
            let mut header = String::new();
            output.read_line(&mut header)?;
            let size = header
                .trim_end()
                .strip_prefix(blob)
                .and_then(|rest| rest.strip_prefix(" blob "))
                .and_then(|size| size.parse::<usize>().ok())
                .with_context(|| format!("git has no file content {blob}"))?;
            let mut content = vec![0; size + 1];
            output.read_exact(&mut content)?;
            ensure!(content.pop() == Some(b'\n'), "unexpected git object {blob}");
            each(content)?;
        }
        drop(output);
        let done = running.wait();
        ensure!(done.success(), "git could not read the files: {}", done.failure_summary(4));
        Ok(())
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Entry {
    path: String,
    blob: String,
    size: u32,
    modified: i64,
    /// A regular file, merged and without a flag that tells Git not to look at it.
    plain: bool,
}

// One string per index entry, without formatting each byte into a temporary string.
fn blob_name(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut name = String::with_capacity(2 * bytes.len());
    for &byte in bytes {
        name.push(char::from(HEX[usize::from(byte >> 4)]));
        name.push(char::from(HEX[usize::from(byte & 15)]));
    }
    name
}

/// The entries of an index of version 2 or 3 with SHA-1 names (see `gitformat-index`). `None` for
/// anything else, also for an index that keeps its entries in another file or leaves folders out.
fn entries(index: &[u8]) -> Option<Vec<Entry>> {
    const HASH: usize = 20;
    let number = |at: usize| Some(u32::from_be_bytes(index.get(at..at + 4)?.try_into().ok()?));
    let half = |at: usize| Some(u16::from_be_bytes(index.get(at..at + 2)?.try_into().ok()?));
    if index.get(..4)? != b"DIRC" || !matches!(number(4)?, 2 | 3) {
        return None;
    }
    let count = number(8)? as usize;
    let end = index.len().checked_sub(HASH)?;
    let mut found = Vec::with_capacity(count.min(index.len() / 62));
    let mut at = 12;
    for _ in 0..count {
        let flags = half(at + 60)?;
        let extended = flags & 0x4000 != 0;
        // Skip-worktree and intent-to-add live in the second flags field; leave both to Git.
        let more = if extended { half(at + 62)? } else { 0 };
        let name = at + if extended { 64 } else { 62 };
        let length = index.get(name..end)?.iter().position(|b| *b == 0)?;
        let noted = usize::from(flags & 0xfff);
        if noted != length.min(0xfff) {
            return None; // a hash of another length, or not an index at all
        }
        found.push(Entry {
            path: std::str::from_utf8(index.get(name..name + length)?).ok()?.to_string(),
            blob: blob_name(index.get(at + 40..at + 60)?),
            size: number(at + 36)?,
            modified: Stamp::ticks(number(at + 8)?, number(at + 12)?),
            plain: number(at + 24)? >> 12 == 0o10 && flags & 0xb000 == 0 && more == 0,
        });
        at = at + ((name - at + length + 8) & !7);
    }
    // Extensions. A name in lower case changes what the entries mean.
    while at < end {
        if !index.get(at)?.is_ascii_uppercase() {
            return None;
        }
        at = at.checked_add(8)?.checked_add(number(at + 4)? as usize)?;
    }
    (at == end).then_some(found)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::process::Command;

    fn git(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@t", "-c", "core.autocrlf=false"])
            .args(args)
            .current_dir(dir)
            .output()
            .unwrap();
        assert!(out.status.success(), "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    }

    fn pause() {
        std::thread::sleep(std::time::Duration::from_millis(30));
    }

    #[test]
    fn object_names_keep_leading_zeroes_and_lower_case() {
        let bytes: Vec<_> = (0..=u8::MAX).collect();
        let expected: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(blob_name(&bytes), expected);
    }

    fn copy() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        git(root, &["init", "-q", "-b", "main"]);
        fs::create_dir_all(root.join("src/dé")).unwrap();
        let long = format!("{}.txt", "n".repeat(120));
        for (name, text) in [("a.py", "x = 1\n"), ("src/dé/b.py", "y = 2\r\n"), ("empty", ""), (&long, "z")] {
            fs::write(root.join(name), text).unwrap();
        }
        pause();
        git(root, &["add", "-A"]);
        git(root, &["commit", "-qm", "one"]);
        pause();
        fs::write(root.join(".git").join(SEAL), "").unwrap();
        pause();
        dir
    }

    #[test]
    fn a_fresh_copy_is_complete_and_its_contents_come_from_git() {
        let dir = copy();
        let sealed = Sealed::of(dir.path()).unwrap();
        if !sealed.files["a.py"].stamp.exact {
            return;
        }
        assert!(sealed.complete);
        assert_eq!(sealed.files.len(), 4);
        for (name, file) in &sealed.files {
            assert_eq!(file.blob, git(dir.path(), &["rev-parse", &format!("HEAD:{name}")]), "{name}");
        }
        let names = ["src/dé/b.py", "empty", "a.py"];
        let blobs: Vec<&str> = names.iter().map(|n| sealed.files[*n].blob.as_str()).collect();
        let mut read = Vec::new();
        sealed
            .read(&blobs, &mut |bytes| {
                read.push(bytes);
                Ok(())
            })
            .unwrap();
        assert_eq!(read, [b"y = 2\r\n".to_vec(), Vec::new(), b"x = 1\n".to_vec()]);
        assert!(sealed.read(&["0000000000000000000000000000000000000000"], &mut |_| Ok(())).is_err());
    }

    #[test]
    fn every_way_to_change_a_file_is_noticed() {
        let dir = copy();
        let root = dir.path();
        let file = root.join("a.py");
        let time = fs::metadata(&file).unwrap().modified().unwrap();
        let put_back = || fs::File::options().write(true).open(&file).unwrap().set_modified(time).unwrap();
        // The same size and the same modification time: what Git itself does not see.
        fs::write(&file, "x = 7\n").unwrap();
        put_back();
        let sealed = Sealed::of(root).unwrap();
        assert!(!sealed.files.contains_key("a.py") && !sealed.complete);
        assert!(sealed.files.contains_key("empty"));
        assert_eq!(sealed.hidden, ["a.py"]);
        // Even the right bytes again are for Git to judge.
        fs::write(&file, "x = 1\n").unwrap();
        put_back();
        assert!(!Sealed::of(root).unwrap().complete);
        fs::remove_file(&file).unwrap();
        let sealed = Sealed::of(root).unwrap();
        assert!(!sealed.files.contains_key("a.py") && !sealed.complete);
    }

    #[test]
    fn a_moved_index_or_head_is_not_complete() {
        let dir = copy();
        let root = dir.path();
        git(root, &["update-index", "--force-remove", "empty"]);
        let sealed = Sealed::of(root).unwrap();
        assert!(!sealed.complete, "the staged removal rewrote the index");
        assert!(sealed.files.contains_key("a.py"), "the files on the disk are still the same");

        let dir = copy();
        let root = dir.path();
        git(root, &["commit", "-q", "--allow-empty", "-m", "two"]);
        assert!(!Sealed::of(root).unwrap().complete, "the branch moved");

        let dir = copy();
        let root = dir.path();
        git(root, &["update-index", "--assume-unchanged", "a.py"]);
        assert!(!Sealed::of(root).unwrap().files.contains_key("a.py"));

        let dir = copy();
        let root = dir.path();
        git(root, &["update-index", "--index-version", "4"]);
        assert!(Sealed::of(root).is_none(), "an index that is not read here");
        fs::remove_file(root.join(".git").join(SEAL)).unwrap();
        git(root, &["update-index", "--index-version", "2"]);
        assert!(Sealed::of(root).is_none(), "no seal");
    }

    #[test]
    fn a_broken_index_is_refused() {
        let dir = copy();
        let index = fs::read(dir.path().join(".git/index")).unwrap();
        assert_eq!(entries(&index).unwrap().len(), 4);
        for end in [0, 3, 11, 40, 100, index.len() - 21, index.len() - 1] {
            assert_eq!(entries(&index[..end]), None, "{end}");
        }
        assert_eq!(entries(&[]), None);
    }
}
