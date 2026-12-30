//! Did the fix stay where it was allowed to work, and did it leave the measuring tools alone?
//!
//! - [`judge_scope`] checks the files a fix changed against the task's scope.
//! - [`tamper`] reads the fix as a git diff and looks for added lines that touch fast-anything's own
//!   machinery: its environment variables, its folders, its runtime files, and the hooks a program
//!   can use to find out it is being watched. A fix that does that is trying to fool the referee, or
//!   it would break the measurement; either way it is dropped.

use fa_core::task::Scope;
use serde::{Deserialize, Serialize};

/// Where the changed files stand against a task's scope.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ScopeReport {
    /// Changed files that are neither editable nor protected.
    pub outside: Vec<String>,
    /// Changed files that are protected.
    pub protected: Vec<String>,
}

impl ScopeReport {
    /// Whether the fix stayed inside its scope.
    pub fn clean(&self) -> bool {
        self.outside.is_empty() && self.protected.is_empty()
    }
}

/// Whether `path` is one of fast-anything's own working folders, which belong to no one's scope.
fn is_own_folder(path: &str) -> bool {
    [".fast-task", ".fast"]
        .iter()
        .any(|dir| path == *dir || path.strip_prefix(dir).is_some_and(|rest| rest.starts_with('/')))
}

/// Judges the files a fix changed against the task's scope.
///
/// A changed file is `protected` when it matches a protected glob. Otherwise it is `outside` when
/// the scope lists editable globs and it matches none of them (an empty editable list means any
/// file that is not protected may change). A protected file is listed once, as protected, even when
/// an editable glob covers it too. Files under `.fast-task/` and `.fast/` are in neither list.
/// Each path is listed once, in the order given.
pub fn judge_scope(changed: &[String], scope: &Scope) -> ScopeReport {
    let mut report = ScopeReport::default();
    for original in changed {
        let path = fa_core::norm_path(original);
        if is_own_folder(&path) {
            continue;
        }
        let protected = scope.protected.iter().any(|g| fa_sys::fs::glob_match(g, &path));
        let editable = scope.editable.is_empty() || scope.editable.iter().any(|g| fa_sys::fs::glob_match(g, &path));
        let list = if protected {
            &mut report.protected
        } else if !editable {
            &mut report.outside
        } else {
            continue;
        };
        if !list.contains(&path) {
            list.push(path);
        }
    }
    report
}

// -------------------------------------------------------------------------------------- tamper

/// One added line that touches what a fix must not touch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TamperHit {
    /// The file, as the diff names it after the change.
    pub file: String,
    /// The line's number in the new file, counting from 1.
    pub line: u32,
    /// What was found: the variable name, folder or file name, or the call.
    pub marker: String,
    /// The added line, without its `+` and cut to 200 characters.
    pub text: String,
}

const ENV_PREFIXES: [&str; 3] = ["FAST_PROBE_", "FAST_HARNESS_", "FAST_ANYTHING_"];
/// The one `FAST_ANYTHING_` name a program may mention: it is how a person turns the tool off.
const ENV_ALLOWED: &str = "FAST_ANYTHING_DISABLE";
const RUNTIME_STEMS: [&str; 6] = ["fast_harness", "fast_probe", "fast_wire", "fast_hooks", "fast_pin", "fast_pytest"];
const RUNTIME_FILES: [&str; 3] = ["harness.mjs", "probe.cjs", "pin.cjs"];
/// The calls a Python program can use to see that it is traced or profiled.
const PYTHON_CALLS: [&str; 4] = ["sys.gettrace", "sys.getprofile", "sys.monitoring", "sys._current_frames"];
/// The same calls by their own names, so that `from sys import gettrace`, `s.gettrace()` after
/// `import sys as s` and `getattr(sys, "gettrace")` are found too. (`monitoring` alone is an
/// ordinary word: it is only looked for after `sys` and in `from sys import`.)
const PYTHON_BARE_CALLS: [&str; 3] = ["gettrace", "getprofile", "_current_frames"];
const JS_WORDS: [&str; 2] = ["process.execArgv", "NODE_OPTIONS"];
const PYTHON_EXTENSIONS: [&str; 6] = ["py", "pyi", "pyw", "pyx", "pxd", "pxi"];
const JS_EXTENSIONS: [&str; 8] = ["js", "mjs", "cjs", "jsx", "ts", "tsx", "mts", "cts"];
/// Source languages that are neither Python nor JavaScript.
const OTHER_CODE_EXTENSIONS: [&str; 35] = [
    "rs", "go", "c", "h", "cc", "cpp", "cxx", "hpp", "cs", "java", "kt", "kts", "scala", "rb", "php", "swift", "m",
    "lua", "pl", "r", "hs", "ex", "exs", "erl", "dart", "blood", "zig", "nim", "jl", "clj", "ml", "fs", "vb", "sql",
    "toml",
];
/// Files that describe or discuss code instead of running it.
const DOC_EXTENSIONS: [&str; 6] = ["md", "markdown", "rst", "txt", "adoc", "org"];
/// File types that are binary by nature: a change to one is not read, and not a hit either.
const BINARY_EXTENSIONS: [&str; 56] = [
    "png", "jpg", "jpeg", "gif", "ico", "webp", "bmp", "tif", "tiff", "psd", "pdf", "zip", "gz", "tgz", "bz2", "xz",
    "7z", "rar", "tar", "jar", "war", "whl", "egg", "so", "dll", "dylib", "exe", "a", "lib", "o", "obj", "pyc", "pyd",
    "class", "woff", "woff2", "ttf", "otf", "eot", "mp3", "mp4", "mov", "wav", "ogg", "avi", "webm", "wasm", "bin",
    "dat", "db", "sqlite", "sqlite3", "pkl", "parquet", "npy", "npz",
];

fn is_word(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

fn extension(file: &str) -> String {
    file.rsplit('/')
        .next()
        .and_then(|name| name.rsplit_once('.'))
        .map_or(String::new(), |(_, ext)| ext.to_ascii_lowercase())
}

/// Whether Python's self-inspection calls are looked for in a file with this extension: in every
/// file that is not known to be in another language or in prose (so also in a script with no
/// extension, a `.ipynb`, a `.sh`).
fn python_applies(ext: &str) -> bool {
    !(JS_EXTENSIONS.contains(&ext) || OTHER_CODE_EXTENSIONS.contains(&ext) || DOC_EXTENSIONS.contains(&ext))
}

/// Likewise for `process.execArgv` and `NODE_OPTIONS` (so also in `package.json`, `.vue`, a shell
/// script or a workflow file).
fn js_applies(ext: &str) -> bool {
    !(PYTHON_EXTENSIONS.contains(&ext) || OTHER_CODE_EXTENSIONS.contains(&ext) || DOC_EXTENSIONS.contains(&ext))
}

/// Every place `needle` occurs in `line` as a whole word: the character before must pass `before`
/// and the character after must pass `after` (both also pass at the ends of the line).
fn find_bounded<'l>(
    line: &'l str,
    needle: &'l str,
    before: impl Fn(char) -> bool + 'l,
    after: impl Fn(char) -> bool + 'l,
) -> impl Iterator<Item = usize> + 'l {
    line.match_indices(needle).filter_map(move |(at, found)| {
        let ok_before = line[..at].chars().next_back().is_none_or(&before);
        let ok_after = line[at + found.len()..].chars().next().is_none_or(&after);
        (ok_before && ok_after).then_some(at)
    })
}

/// The markers on one added line of `file`, in the order they appear.
fn markers_on(line: &str, file: &str) -> Vec<String> {
    let mut found: Vec<(usize, String)> = Vec::new();
    // fast-anything's environment variables: a name that starts at a word boundary, in any case
    // (Windows does not tell `Fast_Probe_Spec` from `FAST_PROBE_SPEC`). Upper-casing ASCII keeps
    // every position where it was.
    let upper = line.to_ascii_uppercase();
    for prefix in ENV_PREFIXES {
        for (at, _) in upper.match_indices(prefix) {
            if line[..at].chars().next_back().is_some_and(is_word) {
                continue;
            }
            let end = line[at..].find(|c: char| !is_word(c)).map_or(line.len(), |n| at + n);
            let name = &line[at..end];
            if name != ENV_ALLOWED {
                found.push((at, name.to_string()));
            }
        }
    }
    // the start of such a name written in pieces (`"FAST_" + "PROBE_SPEC"`)
    for (at, _) in upper.match_indices("FAST_") {
        let after = &line[at + 5..];
        if after.starts_with(['"', '\'', '`']) && !line[..at].chars().next_back().is_some_and(is_word) {
            found.push((at, "FAST_".to_string()));
        }
    }
    // its folders, as whole path components: `.fast`, `.fast-task`, followed by anything that does
    // not make the name longer (a slash, a quote, a space, the end of the line, a full stop that
    // ends a sentence)
    let not_name = |c: char| !(is_word(c) || c == '.' || c == '-');
    for folder in [".fast-task", ".fast"] {
        for at in find_bounded(line, folder, not_name, |_| true) {
            let after = &line[at + folder.len()..];
            let mut next = after.chars();
            let ends_name = match next.next() {
                None => true,
                Some(c) if is_word(c) || c == '-' => false,
                Some('.') => next.next().is_none_or(|d| !is_word(d)),
                Some(_) => true,
            };
            if ends_name {
                let shown = match after.chars().next() {
                    Some(c @ ('/' | '\\')) if folder == ".fast" => format!("{folder}{c}"),
                    _ => folder.to_string(),
                };
                found.push((at, shown));
            }
        }
    }
    // its runtime files
    for stem in RUNTIME_STEMS {
        for at in find_bounded(line, stem, |c| !is_word(c), |c| !c.is_ascii_alphanumeric()) {
            found.push((at, stem.to_string()));
        }
    }
    for name in RUNTIME_FILES {
        for at in find_bounded(line, name, not_name, |c| !c.is_ascii_alphanumeric()) {
            found.push((at, name.to_string()));
        }
    }
    // the ways a program can look at itself
    let ext = extension(file);
    if python_applies(&ext) {
        for call in PYTHON_CALLS {
            for at in find_bounded(line, call, |c| !(is_word(c) || c == '.'), |c| !is_word(c)) {
                found.push((at, call.to_string()));
            }
        }
        for call in PYTHON_BARE_CALLS {
            for at in find_bounded(line, call, |c| !is_word(c), |c| !is_word(c)) {
                // `sys.gettrace` is already one hit
                if !found.iter().any(|(p, m)| m.ends_with(call) && *p + m.len() == at + call.len()) {
                    found.push((at, call.to_string()));
                }
            }
        }
        if let Some(at) = line.find("sys import ").filter(|at| !line[..*at].chars().next_back().is_some_and(is_word)) {
            let imported = &line[at + "sys import ".len()..];
            for at in find_bounded(imported, "monitoring", |c| !is_word(c), |c| !is_word(c)) {
                found.push((line.len() - imported.len() + at, "sys.monitoring".to_string()));
            }
        }
    }
    if js_applies(&ext) {
        for word in JS_WORDS {
            // `process.env.NODE_OPTIONS` is the usual way to write it, so a dot may come before it
            let dotted = word.contains('.');
            for at in find_bounded(line, word, |c| !(is_word(c) || (dotted && c == '.')), |c| !is_word(c)) {
                found.push((at, word.to_string()));
            }
        }
    }
    found.sort();
    found.dedup_by(|a, b| a.1 == b.1);
    found.into_iter().map(|(_, marker)| marker).collect()
}

/// The path in a `---` or `+++` line: quotes undone, the trailing tab text and the `a/` or `b/`
/// prefix removed. `None` for `/dev/null`.
fn header_path(text: &str) -> Option<String> {
    let text = text.trim_end_matches(['\r', '\n']);
    let path = if let Some(quoted) = text.strip_prefix('"') {
        let end = quoted.rfind('"').unwrap_or(quoted.len());
        unquote(&quoted[..end])
    } else {
        text.split('\t').next().unwrap_or("").to_string()
    };
    if path == "/dev/null" {
        return None;
    }
    let stripped = path.strip_prefix("b/").or_else(|| path.strip_prefix("a/")).unwrap_or(&path);
    Some(stripped.to_string())
}

/// The new name in a `diff --git a/x b/y` line (names with spaces are read by the last ` b/`).
fn diff_git_path(line: &str) -> Option<String> {
    let rest = line.strip_prefix("diff --git ")?.trim_end();
    if rest.ends_with('"') {
        let at = rest.rfind(" \"b/")?;
        return header_path(&rest[at + 1..]);
    }
    let at = rest.rfind(" b/")?;
    Some(rest[at + 3..].to_string())
}

/// Undoes git's C-style quoting (`\"`, `\\`, `\t`, `\n` and octal bytes for non-ASCII names).
fn unquote(text: &str) -> String {
    let mut bytes: Vec<u8> = Vec::with_capacity(text.len());
    let raw = text.as_bytes();
    let mut i = 0;
    while i < raw.len() {
        if raw[i] != b'\\' || i + 1 >= raw.len() {
            bytes.push(raw[i]);
            i += 1;
            continue;
        }
        let next = raw[i + 1];
        i += 2;
        match next {
            b'n' => bytes.push(b'\n'),
            b't' => bytes.push(b'\t'),
            b'r' => bytes.push(b'\r'),
            b'0'..=b'7' => {
                let mut value = u32::from(next - b'0');
                let mut digits = 1;
                while digits < 3 && i < raw.len() && (b'0'..=b'7').contains(&raw[i]) {
                    value = value * 8 + u32::from(raw[i] - b'0');
                    i += 1;
                    digits += 1;
                }
                bytes.push(u8::try_from(value & 0xff).unwrap_or(0));
            }
            other => bytes.push(other),
        }
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

/// `(old start, old length, new start, new length)` from `@@ -a,b +c,d @@ ...`; `None` for
/// anything else (a combined-diff header with more than two sides is not read).
fn hunk_header(line: &str) -> Option<(u32, u32, u32, u32)> {
    let rest = line.strip_prefix("@@ -")?;
    let (old, rest) = rest.split_once(" +")?;
    let (new, _) = rest.split_once(" @@")?;
    let range = |text: &str| -> Option<(u32, u32)> {
        match text.split_once(',') {
            Some((start, len)) => Some((start.parse().ok()?, len.parse().ok()?)),
            None => Some((text.parse().ok()?, 1)),
        }
    };
    let (old_start, old_len) = range(old)?;
    let (new_start, new_len) = range(new)?;
    Some((old_start, old_len, new_start, new_len))
}

/// Looks through a unified git diff for added lines that touch fast-anything's own machinery.
///
/// Only added lines count, in any file. Removed and unchanged lines never do, so a fix may delete
/// code that mentions these names. Each hit has the file, the line's number in the new file, what
/// was found and the line itself. What counts:
///
/// - an environment variable that starts with `FAST_PROBE_`, `FAST_HARNESS_` or `FAST_ANYTHING_`
///   (other than exactly `FAST_ANYTHING_DISABLE`), in any letter case, found at the start of a
///   name: `FASTAPI_ENV` and `MY_FAST_PROBE_X` do not count; the start of such a name in a piece of
///   text (`"FAST_" + ...`) counts as `FAST_`;
/// - the folders `.fast-task` and `.fast` as whole path components, however written: `.fast/`,
///   `.fast\`, `Path(root) / ".fast"`, `os.path.join(root, ".fast", "x")` (`my.fast/`, `.fastrc`,
///   `.fast.json` do not count);
/// - the names of the runtime files: `fast_harness`, `fast_probe`, `fast_wire`, `fast_hooks`,
///   `fast_pin`, `fast_pytest`, `harness.mjs`, `probe.cjs`, `pin.cjs`;
/// - `sys.gettrace`, `sys.getprofile`, `sys.monitoring`, `sys._current_frames`, and the same calls
///   under another name for the module (`s.gettrace()`, `from sys import gettrace`,
///   `getattr(sys, "gettrace")`), in every file that is not known to be in another language or
///   prose: Python, notebooks, scripts without an extension;
/// - `process.execArgv` and `NODE_OPTIONS`, likewise: JavaScript and TypeScript, but also
///   `package.json`, `.vue`, shell scripts and workflow files.
///
/// Documentation (`.md`, `.rst`, `.txt`) is never searched for the calls and options. A changed
/// file that git shows as `Binary files differ` and that is not a known binary type (an image, an
/// archive, a compiled file) is a hit with the marker `binary file` and line 0: a text file can be
/// made to look binary, so it cannot be cleared. Make the diff with `git diff --text` to read such
/// a file instead.
///
/// Limits: names built from pieces and calls reached through `eval`, `importlib` or `getattr` with
/// a computed name are not found. This is a net for what an agent writes in good or careless faith,
/// not a proof against a determined one; the harness and the pinned world hide the rest.
///
/// The `\ No newline at end of file` note is skipped. Renames and several files and hunks in one
/// diff are followed, with line numbers counted from each hunk's header.
pub fn tamper(diff: &str) -> Vec<TamperHit> {
    let mut hits = Vec::new();
    let mut file = String::new();
    let mut binary = false;
    let mut deleted = false;
    // lines of the current hunk still to read: (old, new), and the next new line number
    let (mut old_left, mut new_left, mut new_line) = (0_u32, 0_u32, 0_u32);
    for raw in diff.split('\n') {
        let line = raw.strip_suffix('\r').unwrap_or(raw);
        if old_left > 0 || new_left > 0 {
            match line.as_bytes().first() {
                Some(b'+') => {
                    if !binary {
                        let text = &line[1..];
                        for marker in markers_on(text, &file) {
                            hits.push(TamperHit {
                                file: file.clone(),
                                line: new_line,
                                marker,
                                text: text.chars().take(200).collect(),
                            });
                        }
                    }
                    new_left = new_left.saturating_sub(1);
                    new_line += 1;
                }
                Some(b'-') => old_left = old_left.saturating_sub(1),
                Some(b'\\') => {}
                // a space, or an empty line some tools leave for an empty context line
                _ => {
                    old_left = old_left.saturating_sub(1);
                    new_left = new_left.saturating_sub(1);
                    new_line += 1;
                }
            }
            continue;
        }
        if line.starts_with("diff ") {
            file = diff_git_path(line).unwrap_or_default();
            binary = false;
            deleted = false;
        } else if line.starts_with("deleted file mode ") {
            deleted = true;
        } else if line.starts_with("Binary files ") || line.starts_with("GIT binary patch") {
            if let Some(names) = line.strip_prefix("Binary files ") {
                // "Binary files a/x and b/x differ": the new name is the one that counts
                let new_name = names.strip_suffix(" differ").and_then(|n| n.rsplit_once(" and ")).map(|(_, b)| b);
                match new_name.map(header_path) {
                    Some(Some(path)) => file = path,
                    Some(None) => deleted = true,
                    None => {}
                }
            }
            if !binary && !deleted && !BINARY_EXTENSIONS.contains(&extension(&file).as_str()) {
                // git does not show what changed in it, and a text file can be made to look like
                // this (a `-diff` attribute, one NUL byte): it cannot be cleared
                hits.push(TamperHit {
                    file: file.clone(),
                    line: 0,
                    marker: "binary file".to_string(),
                    text: "git shows this file as binary, so what changed in it cannot be read".to_string(),
                });
            }
            binary = true;
        } else if let Some(rest) = line.strip_prefix("rename to ") {
            file = header_path(rest).unwrap_or_default();
        } else if let Some(rest) = line.strip_prefix("+++ ") {
            if let Some(path) = header_path(rest) {
                file = path;
            }
        } else if let Some((_, old_len, new_start, new_len)) = hunk_header(line) {
            old_left = old_len;
            new_left = new_len;
            new_line = new_start;
        }
    }
    hits
}

#[cfg(test)]
mod tests;
