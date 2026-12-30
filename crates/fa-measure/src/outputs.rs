//! Finding the files a workload writes (`workload.outputs`): the patterns are read from the folder
//! the workload runs in, matched against the tree, and never through a link, so a linked folder
//! (the user's own data) is never walked into. A pattern may not leave the tree.

use fa_sys::fs::glob_match;
use rayon::prelude::*;
use std::collections::BTreeSet;
use std::path::Path;

/// One file that matches an output pattern.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Found {
    /// Relative to the tree, forward slashes.
    pub rel: String,
    /// Some folder above the file is a link: the file is really somebody else's.
    pub through_link: bool,
}

/// What [`find`] found.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Matches {
    /// Every file that matched, sorted by path.
    pub files: Vec<Found>,
    /// The patterns (as written) that are fine but matched no file now.
    pub unmatched: Vec<String>,
}

/// The pattern as a clean relative one, or `None` when it could reach outside the tree (absolute,
/// a drive, a folder up) or into the folders fast-anything and git keep their own files in.
/// A trailing `/` is kept: it means the whole folder.
fn clean_pattern(glob: &str, base: &str) -> Option<String> {
    let whole_folder = fa_core::norm_path(glob.trim()).ends_with('/');
    let pattern = crate::exec::safe_relative(glob.trim())?;
    let top = join(base, &pattern);
    let first = top.split('/').next().unwrap_or_default();
    if first.eq_ignore_ascii_case(".git") || first.eq_ignore_ascii_case(".fast") {
        return None;
    }
    Some(if whole_folder { format!("{pattern}/") } else { pattern })
}

fn has_meta(text: &str) -> bool {
    text.contains(['*', '?', '[', '{'])
}

fn join(base: &str, rest: &str) -> String {
    match (base.is_empty(), rest.is_empty()) {
        (true, _) => rest.to_string(),
        (_, true) => base.to_string(),
        _ => format!("{base}/{rest}"),
    }
}

/// Every file of `tree` matching one of `globs`, sorted.
///
/// `base` is the folder the patterns are read from (relative to the tree, empty for the tree
/// itself): the folder the workload runs in, because that is where it writes. A pattern that
/// names an existing file is that file, even when it has `[`, `]`, `{` or `}` in its name; one that
/// names a folder means everything in it. `skip` lists folders (relative to the tree) that are not
/// walked into (linked folders). A pattern that cannot be used becomes a line in `problems`.
pub(crate) fn find(tree: &Path, base: &str, globs: &[String], skip: &[String], problems: &mut Vec<String>) -> Matches {
    let mut found: BTreeSet<String> = BTreeSet::new();
    let mut linked: BTreeSet<String> = BTreeSet::new();
    let mut unmatched: Vec<String> = Vec::new();
    for glob in globs {
        let Some(mut pattern) = clean_pattern(glob, base) else {
            let text = format!(
                "the output pattern `{glob}` points outside the project, or into .git or .fast, and was ignored"
            );
            if !problems.contains(&text) {
                problems.push(text);
            }
            continue;
        };
        let before = (found.len(), linked.len());
        let exact = join(base, pattern.trim_end_matches('/'));
        if !pattern.ends_with('/') && tree.join(&exact).is_file() {
            // A name is a name before it is a pattern.
            if ancestor_is_link(tree, &exact) {
                linked.insert(exact);
            } else {
                found.insert(exact);
            }
        } else {
            if !pattern.ends_with('/') && tree.join(&exact).is_dir() {
                pattern.push('/');
            }
            // A plain name that is not there matches nothing; anything else is walked.
            if has_meta(&pattern) || pattern.ends_with('/') {
                walk_pattern(tree, base, &pattern, skip, &mut found);
            }
        }
        if (found.len(), linked.len()) == before {
            unmatched.push(glob.clone());
        }
    }
    let mut files: Vec<Found> = found.into_iter().map(|rel| Found { rel, through_link: false }).collect();
    files.extend(linked.into_iter().map(|rel| Found { rel, through_link: true }));
    files.sort_by(|a, b| a.rel.cmp(&b.rel));
    Matches { files, unmatched }
}

/// Walks the only place a pattern can match: below the folders before its first wildcard.
fn walk_pattern(tree: &Path, base: &str, pattern: &str, skip: &[String], found: &mut BTreeSet<String>) {
    let segments: Vec<&str> = pattern.split('/').collect();
    let fixed = segments.iter().take_while(|s| !has_meta(s)).count();
    let prefix = join(base, &segments[..fixed.min(segments.len().saturating_sub(1))].join("/"));
    let start = if prefix.is_empty() { tree.to_path_buf() } else { tree.join(&prefix) };
    let skipped = skip.iter().any(|s| prefix == *s || prefix.starts_with(&format!("{s}/")));
    let linked_start = !prefix.is_empty() && ancestor_is_link(tree, &format!("{prefix}/_"));
    if skipped || linked_start || !start.is_dir() {
        return;
    }
    let below = if base.is_empty() { String::new() } else { format!("{base}/") };
    walk(&start, &prefix, skip, &mut |rel| {
        if let Some(inside) = rel.strip_prefix(below.as_str())
            && glob_match(pattern, inside)
        {
            found.insert(rel.to_string());
        }
    });
}

/// Calls `each` with the relative path of every file below `dir` (itself at `rel`), not following
/// links to folders and not entering `.git`, `.fast` (at the top) or the `skip` folders.
pub(crate) fn walk(dir: &Path, rel: &str, skip: &[String], each: &mut dyn FnMut(&str)) {
    let mut folders = Vec::new();
    level(dir, rel, skip, each, &mut folders);
    for (path, child) in folders {
        walk(&path, &child, skip, each);
    }
}

/// The files [`walk`] finds that `keep` accepts, in no order, with several folders read at once.
pub(crate) fn walk_wide(dir: &Path, rel: &str, skip: &[String], keep: &(dyn Fn(&str) -> bool + Sync)) -> Vec<String> {
    let (mut files, mut folders) = (Vec::new(), Vec::new());
    let mut each = |file: &str| {
        if keep(file) {
            files.push(file.to_string());
        }
    };
    level(dir, rel, skip, &mut each, &mut folders);
    files.par_extend(folders.into_par_iter().flat_map_iter(|(path, child)| walk_wide(&path, &child, skip, keep)));
    files
}

/// One folder of a walk: its files go to `each`, the folders to go into to `folders`.
fn level(
    dir: &Path,
    rel: &str,
    skip: &[String],
    each: &mut dyn FnMut(&str),
    folders: &mut Vec<(std::path::PathBuf, String)>,
) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let child = if rel.is_empty() { name.clone() } else { format!("{rel}/{name}") };
        let Ok(kind) = entry.file_type() else { continue };
        if kind.is_symlink() {
            // A link to a file is a file; a link to a folder is not followed.
            let path = entry.path();
            if !path.is_dir() && path.is_file() {
                each(&child);
            }
        } else if kind.is_dir() {
            let skipped = name == ".git" || (child == ".fast") || skip.iter().any(|s| s == &child);
            if !skipped {
                folders.push((entry.path(), child));
            }
        } else if kind.is_file() {
            each(&child);
        }
    }
}

/// Whether a folder above `rel` (inside `tree`) is a symbolic link or a junction.
pub(crate) fn ancestor_is_link(tree: &Path, rel: &str) -> bool {
    let mut path = tree.to_path_buf();
    let parts: Vec<&str> = rel.split('/').filter(|p| !p.is_empty()).collect();
    for part in parts.iter().take(parts.len().saturating_sub(1)) {
        path.push(part);
        if std::fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_symlink()) {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(dir: &Path, rel: &str) {
        let path = dir.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "x").unwrap();
    }

    fn names(matches: &Matches) -> Vec<&str> {
        matches.files.iter().map(|f| f.rel.as_str()).collect()
    }

    fn look(dir: &Path, base: &str, globs: &[&str], problems: &mut Vec<String>) -> Matches {
        let globs: Vec<String> = globs.iter().map(|g| (*g).to_string()).collect();
        find(dir, base, &globs, &[], problems)
    }

    #[test]
    fn globs_and_plain_paths_find_files_and_only_files() {
        let dir = tempfile::tempdir().unwrap();
        for f in ["out/a.csv", "out/deep/b.csv", "out/c.txt", "app.db", "src/x.py", ".git/config", "dir/inner"] {
            write(dir.path(), f);
        }
        let mut problems = Vec::new();
        let found = |globs: &[&str], problems: &mut Vec<String>| look(dir.path(), "", globs, problems);
        assert_eq!(names(&found(&["out/**/*.csv"], &mut problems)), ["out/a.csv", "out/deep/b.csv"]);
        assert_eq!(names(&found(&["app.db", "nothing.db", "out/*.txt"], &mut problems)), ["app.db", "out/c.txt"]);
        assert_eq!(names(&found(&["out/"], &mut problems)).len(), 3);
        assert_eq!(names(&found(&["**/config"], &mut problems)), Vec::<&str>::new(), ".git is never walked");
        assert!(problems.is_empty());
    }

    #[test]
    fn the_wide_walk_finds_the_files_of_the_plain_one() {
        let dir = tempfile::tempdir().unwrap();
        for f in ["a", "b/c", "b/d/e", "b/.git/x", ".git/y", ".fast/z", "b/.fast/k", "skip/me", "b/skip/n"] {
            write(dir.path(), f);
        }
        let skip = ["skip".to_string()];
        let mut plain = Vec::new();
        walk(dir.path(), "", &skip, &mut |f| plain.push(f.to_string()));
        let mut wide = walk_wide(dir.path(), "", &skip, &|_| true);
        plain.sort();
        wide.sort();
        assert_eq!(wide, plain);
        assert_eq!(wide, ["a", "b/.fast/k", "b/c", "b/d/e", "b/skip/n"]);
        assert_eq!(walk_wide(dir.path(), "", &skip, &|f| f == "a"), ["a"]);
    }

    #[test]
    fn a_pattern_that_names_a_folder_means_everything_in_it() {
        let dir = tempfile::tempdir().unwrap();
        for f in ["out/a.csv", "out/deep/b.csv", "outer.txt"] {
            write(dir.path(), f);
        }
        let mut problems = Vec::new();
        let found = look(dir.path(), "", &["out"], &mut problems);
        assert_eq!(names(&found), ["out/a.csv", "out/deep/b.csv"], "a folder name is not a file, so it is the folder");
        assert!(found.unmatched.is_empty() && problems.is_empty());
    }

    #[test]
    fn a_name_with_brackets_is_a_name_before_it_is_a_pattern() {
        let dir = tempfile::tempdir().unwrap();
        for f in ["report[1].csv", "report1.csv", "{x}/a.txt"] {
            write(dir.path(), f);
        }
        let mut problems = Vec::new();
        let found = look(dir.path(), "", &["report[1].csv"], &mut problems);
        assert_eq!(names(&found), ["report[1].csv"], "the file itself, not the one the pattern would also match");
        let found = look(dir.path(), "", &["report[0-9].csv"], &mut problems);
        assert_eq!(names(&found), ["report1.csv"], "a pattern that is not a name is still a pattern");
        let found = look(dir.path(), "", &["{x}"], &mut problems);
        assert_eq!(names(&found), ["{x}/a.txt"], "a folder with braces in its name");
    }

    #[test]
    fn patterns_are_read_from_the_folder_the_workload_runs_in() {
        let dir = tempfile::tempdir().unwrap();
        for f in ["sub/out.txt", "sub/deep/x.csv", "out.txt", "other/y.csv"] {
            write(dir.path(), f);
        }
        let mut problems = Vec::new();
        let found = look(dir.path(), "sub", &["out.txt", "**/*.csv", "*.csv"], &mut problems);
        assert_eq!(names(&found), ["sub/deep/x.csv", "sub/out.txt"], "paths stay relative to the tree");
        assert_eq!(found.unmatched, ["*.csv"], "no csv directly in sub");
        let found = look(dir.path(), "sub", &["sub/out.txt"], &mut problems);
        assert!(names(&found).is_empty() && found.unmatched == ["sub/out.txt"], "not read from the tree's top");
    }

    #[test]
    fn a_pattern_that_cannot_stay_inside_the_tree_is_refused() {
        let outside = tempfile::tempdir().unwrap();
        write(outside.path(), "victim.txt");
        let victim = outside.path().join("victim.txt").to_string_lossy().into_owned();
        let dir = tempfile::tempdir().unwrap();
        for f in [".git/config", ".fast/x.db", "ok.txt"] {
            write(dir.path(), f);
        }
        let mut problems = Vec::new();
        let bad = [
            victim.as_str(),
            "../outside.txt",
            "/etc/passwd",
            "C:/Windows/win.ini",
            ".git/config",
            ".fast/x.db",
            ".GIT/config",
            "",
        ];
        let found = look(dir.path(), "", &bad, &mut problems);
        // Outside Windows a drive letter is only a folder name: that pattern is allowed and matches nothing.
        let harmless: &[&str] = if cfg!(windows) { &[] } else { &["C:/Windows/win.ini"] };
        assert!(found.files.is_empty(), "{found:?}");
        assert_eq!(found.unmatched, harmless, "{found:?}");
        assert_eq!(problems.len(), bad.len() - harmless.len(), "{problems:?}");
        let found = look(dir.path(), "", &["ok.txt"], &mut Vec::new());
        assert_eq!(names(&found), ["ok.txt"]);
    }

    #[test]
    fn a_pattern_that_matches_nothing_is_told() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "a.txt");
        let mut problems = Vec::new();
        let found = look(dir.path(), "", &["a.txt", "gone.txt", "none/*.csv", "nofolder"], &mut problems);
        assert_eq!(names(&found), ["a.txt"]);
        assert_eq!(found.unmatched, ["gone.txt", "none/*.csv", "nofolder"]);
    }

    #[test]
    fn a_skipped_folder_is_not_walked() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "data/big.bin");
        write(dir.path(), "out/a.bin");
        let globs = vec!["**/*.bin".to_string()];
        let found = find(dir.path(), "", &globs, &["data".to_string()], &mut Vec::new());
        assert_eq!(names(&found), ["out/a.bin"]);
    }
}
