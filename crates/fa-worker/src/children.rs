//! The programs a workload starts: what to call them, and which of them were seen from inside.
//!
//! A command line can hold a password, a token or a customer's name, so none is passed on. A program
//! is told by its own name and by what only the project decides: a script or program that is a file of
//! the project, the name of a package script, the name of a Python module.
use fa_core::profile::{ChildProfile, FunctionStat, IoGroup, IoKind, Origin};
use fa_core::{Profile, SymbolRef};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

/// Names longer than this are not names.
const NAME: usize = 60;
/// Programs named of one shell line.
const CHAIN: usize = 3;
/// A wait shorter than this share of the run is not worth a line.
const SMALL: f64 = 0.02;

fn plain(name: &str, more: &str) -> bool {
    !name.is_empty() && name.len() <= NAME && name.chars().all(|c| c.is_ascii_alphanumeric() || more.contains(c))
}

/// If `text` is wrapped in a single matching pair of quotes (`"..."` or `'...'`), returns the
/// inner slice. Returns `None` if the opening quote closes before the end of `text` or if quotes
/// are unmatched.
fn unquote(text: &str) -> Option<&str> {
    let bytes = text.as_bytes();
    let quote = match bytes.first().copied()? {
        q @ (b'"' | b'\'') => q,
        _ => return None,
    };
    let mut i = 1;
    while i < bytes.len() {
        if quote == b'"' && bytes[i] == b'\\' {
            i += 2;
            continue;
        }
        if bytes[i] == quote {
            return (i + 1 == bytes.len()).then(|| &text[1..i]);
        }
        i += 1;
    }
    None
}

/// The project's own file that `word` names, as a path from `root`.
fn file(word: &str, root: &Path) -> Option<String> {
    let path = unquote(word).unwrap_or(word).replace('\\', "/");
    let base = root.to_string_lossy().replace('\\', "/");
    let base = base.trim_end_matches('/');
    // `C:/work/shop` and `c:/work/shop` are one folder.
    let inside = (!base.is_empty())
        .then(|| path.get(..base.len()).filter(|start| start.eq_ignore_ascii_case(base)))
        .flatten()
        .and_then(|_| path[base.len()..].strip_prefix('/'))
        .unwrap_or_else(|| {
            let mut s = path.as_str();
            while let Some(rest) = s.strip_prefix("./") {
                s = rest;
            }
            s
        });
    if inside.is_empty() || inside.split('/').any(|seg| seg == "..") {
        return None;
    }
    let normalized = inside.split('/').filter(|seg| !seg.is_empty() && *seg != ".").collect::<Vec<_>>().join("/");
    (crate::relative_path(&normalized) && root.join(&normalized).is_file()).then_some(normalized)
}

fn is_windows_root(s: &str) -> bool {
    let b = s.as_bytes();
    (b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && matches!(b[2], b'/' | b'\\'))
        || (b.len() >= 2 && matches!(b[0], b'/' | b'\\') && matches!(b[1], b'/' | b'\\'))
}

/// Finds the byte index immediately after the first `.exe` suffix (ASCII case-insensitive) that
/// ends on whitespace or end-of-string at or after `start`.
fn find_exe_end(command: &str, start: usize) -> Option<usize> {
    let bytes = command.as_bytes();
    let last = bytes.len().checked_sub(4)?;
    for i in start.saturating_sub(4)..=last {
        if bytes[i..i + 4].eq_ignore_ascii_case(b".exe") {
            let end = i + 4;
            if end == bytes.len() || bytes[end].is_ascii_whitespace() {
                return Some(end);
            }
        }
    }
    None
}

/// The program at the start of `command` and the rest. A path with spaces in it, as in
/// `C:\Program Files\nodejs\node.exe a.js`, ends at its `.exe`.
fn split(command: &str) -> (&str, &str) {
    let command = command.trim();
    if let Some(q) = command.as_bytes().first().copied().filter(|&b| b == b'"' || b == b'\'')
        && let Some(end) = command[1..].find(q as char)
    {
        return (&command[1..end + 1], &command[end + 2..]);
    }
    let word = command.find(char::is_whitespace).unwrap_or(command.len());
    let end = if is_windows_root(command) && command[..word].contains(['/', '\\']) {
        find_exe_end(command, word).unwrap_or(word)
    } else {
        word
    };
    // Lowercase ASCII letters are as long as capital ones, so a place in one is a place in the other.
    command.split_at_checked(end).unwrap_or((command, ""))
}

/// What to call the program `command` starts: `python tools/gen.py`, `npm run build`, `git`.
pub fn label(command: &str, root: &Path) -> Option<String> {
    let (program, rest) = split(command);
    let path = program.replace('\\', "/");
    let base = path.rsplit('/').next()?;
    let name = ["exe", "cmd", "bat"]
        .iter()
        .find_map(|end| {
            let (stem, tail) = base.rsplit_once('.')?;
            tail.eq_ignore_ascii_case(end).then_some(stem)
        })
        .unwrap_or(base);
    if name.eq_ignore_ascii_case("cmd") || matches!(name, "sh" | "bash" | "dash" | "zsh") {
        return shell(rest, root).or_else(|| Some(name.to_ascii_lowercase()));
    }
    if let Some(own) = file(program, root) {
        return Some(own);
    }
    if !plain(name, "._-+") {
        return None;
    }
    let words: Vec<&str> = rest.split_whitespace().collect();
    if matches!(name, "npm" | "pnpm" | "yarn" | "bun")
        && let ["run", script, ..] = words[..]
        && plain(script, ":._-")
    {
        return Some(format!("{name} run {script}"));
    }
    if name.starts_with("py")
        && let ["-m", module, ..] = words[..]
        && plain(module, "._")
    {
        return Some(format!("{name} -m {module}"));
    }
    // The first word that is no option: any later one belongs to the program it starts.
    let script = words.iter().find(|word| !word.starts_with('-')).and_then(|word| file(word, root));
    Some(script.map_or_else(|| name.to_owned(), |script| format!("{name} {script}")))
}

/// `/d /s /c node a.js && python b.py` as `node a.js && python b.py`; the file a shell runs otherwise.
fn shell(rest: &str, root: &Path) -> Option<String> {
    let mut left = rest.trim();
    let line = loop {
        let (word, more) = left.split_once(char::is_whitespace).unwrap_or((left, ""));
        if word.eq_ignore_ascii_case("/c") || (word.starts_with('-') && !word.starts_with("--") && word.ends_with('c'))
        {
            break more.trim();
        }
        if !word.starts_with(['/', '-']) || more.is_empty() {
            return file(word, root);
        }
        left = more.trim_start();
    };
    let names = shell_commands(line, root, 0);
    (!names.is_empty()).then(|| names.into_iter().take(CHAIN).collect::<Vec<_>>().join(" && "))
}

/// Splits `line` on unquoted shell command operators (`&&`, `||`, `;`, `|`, `&`) while keeping
/// quoted text and fd redirections (`2>&1`, `<&0`, `&>log`, `&>>log`) intact.
fn split_unquoted_segments(line: &str) -> Vec<&str> {
    let bytes = line.as_bytes();
    let mut segments = Vec::new();
    let mut start = 0;
    let mut i = 0;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        match quote {
            Some(b'\'') => {
                if b == b'\'' {
                    quote = None;
                }
                i += 1;
            }
            Some(b'"') => {
                if b == b'\\' {
                    i += 2;
                    continue;
                }
                if b == b'"' {
                    quote = None;
                }
                i += 1;
            }
            Some(_) => unreachable!(),
            None => {
                if b == b'\\' {
                    i += 2;
                    continue;
                }
                if b == b'"' || b == b'\'' {
                    quote = Some(b);
                    i += 1;
                    continue;
                }
                // Keep fd duplication (`>&1`, `<&0`, `2>&-`) and `&>` / `&>>` redirections in-segment.
                if matches!(b, b'>' | b'<') && bytes.get(i + 1) == Some(&b'&') {
                    i += 2;
                    while i < bytes.len() && (bytes[i].is_ascii_digit() || bytes[i] == b'-') {
                        i += 1;
                    }
                    continue;
                }
                if b == b'&' && bytes.get(i + 1) == Some(&b'>') {
                    i += if bytes.get(i + 2) == Some(&b'>') { 3 } else { 2 };
                    continue;
                }
                if matches!(b, b';' | b'|' | b'&') {
                    let seg = line[start..i].trim();
                    if !seg.is_empty() {
                        segments.push(seg);
                        if segments.len() == CHAIN {
                            return segments;
                        }
                    }
                    i += if matches!(b, b'&' | b'|') && bytes.get(i + 1) == Some(&b) { 2 } else { 1 };
                    start = i;
                    continue;
                }
                i += 1;
            }
        }
    }
    let tail = line[start..].trim();
    if !tail.is_empty() {
        segments.push(tail);
    }
    segments
}

fn skip_shell_word(bytes: &[u8], i: &mut usize) {
    let mut quote: Option<u8> = None;
    while *i < bytes.len() {
        let b = bytes[*i];
        match quote {
            Some(b'\'') => {
                if b == b'\'' {
                    quote = None;
                }
                *i += 1;
            }
            Some(b'"') => {
                if b == b'\\' {
                    *i = (*i + 2).min(bytes.len());
                    continue;
                }
                if b == b'"' {
                    quote = None;
                }
                *i += 1;
            }
            _ => {
                if b == b'\\' {
                    *i = (*i + 2).min(bytes.len());
                    continue;
                }
                if b == b'"' || b == b'\'' {
                    quote = Some(b);
                    *i += 1;
                    continue;
                }
                if b.is_ascii_whitespace() || matches!(b, b';' | b'|' | b'&' | b'<' | b'>') {
                    break;
                }
                *i += 1;
            }
        }
    }
}

/// Removes unquoted shell redirections (`2>&1`, `>&2`, `<&0`, `&>/dev/null`, `> out.log`, `2>err`)
/// from one command segment while leaving quoted text untouched.
fn strip_redirections(segment: &str) -> String {
    let bytes = segment.as_bytes();
    let mut out = String::with_capacity(segment.len());
    let mut copied = 0;
    let mut i = 0;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        match quote {
            Some(b'\'') => {
                if b == b'\'' {
                    quote = None;
                }
                i += 1;
            }
            Some(b'"') => {
                if b == b'\\' {
                    i += 2;
                    continue;
                }
                if b == b'"' {
                    quote = None;
                }
                i += 1;
            }
            Some(_) => unreachable!(),
            None => {
                if b == b'\\' {
                    i += 2;
                    continue;
                }
                if b == b'"' || b == b'\'' {
                    quote = Some(b);
                    i += 1;
                    continue;
                }
                let op_start = {
                    let mut d = i;
                    while d < bytes.len() && bytes[d].is_ascii_digit() {
                        d += 1;
                    }
                    d
                };
                let redir_end = if matches!(bytes.get(op_start), Some(b'>' | b'<')) {
                    let mut r = op_start + 1;
                    if bytes.get(r) == Some(&b'&') {
                        r += 1;
                        while r < bytes.len() && (bytes[r].is_ascii_digit() || bytes[r] == b'-') {
                            r += 1;
                        }
                        Some(r)
                    } else {
                        while r < bytes.len() && matches!(bytes[r], b'>' | b'<') {
                            r += 1;
                        }
                        if matches!(bytes.get(op_start), Some(b'>')) && bytes.get(r) == Some(&b'|') {
                            r += 1;
                        }
                        if matches!(bytes.get(op_start), Some(b'<'))
                            && bytes.get(r) == Some(&b'<')
                            && bytes.get(r) == Some(&b'-')
                        {
                            r += 1;
                        }
                        while r < bytes.len() && bytes[r].is_ascii_whitespace() {
                            r += 1;
                        }
                        skip_shell_word(bytes, &mut r);
                        Some(r)
                    }
                } else if op_start == i && bytes[i..].starts_with(b"&>") {
                    let mut r = i + 2;
                    if bytes.get(r) == Some(&b'>') {
                        r += 1;
                    }
                    while r < bytes.len() && bytes[r].is_ascii_whitespace() {
                        r += 1;
                    }
                    skip_shell_word(bytes, &mut r);
                    Some(r)
                } else {
                    None
                };
                if let Some(end) = redir_end {
                    out.push_str(&segment[copied..i]);
                    i = end;
                    copied = end;
                    continue;
                }
                i += 1;
            }
        }
    }
    out.push_str(&segment[copied..]);
    out.trim().to_owned()
}

fn shell_commands(line: &str, root: &Path, depth: u8) -> Vec<String> {
    if depth >= 4 || line.is_empty() {
        return Vec::new();
    }
    let mut names = Vec::new();
    for seg in split_unquoted_segments(line) {
        let cleaned = strip_redirections(seg);
        if cleaned.is_empty() {
            continue;
        }
        if let Some(inner) = unquote(&cleaned) {
            for name in shell_commands(inner, root, depth + 1) {
                names.push(name);
                if names.len() == CHAIN {
                    return names;
                }
            }
        } else if let Some(name) = label(&cleaned, root) {
            names.push(name);
            if names.len() == CHAIN {
                return names;
            }
        }
    }
    names
}

/// The programs that reported on themselves, by the same names.
pub fn seen<'a>(argvs: impl Iterator<Item = &'a [String]>, root: &Path) -> BTreeSet<String> {
    argvs
        .filter_map(|argv| {
            let joined = argv
                .iter()
                .map(|arg| {
                    if arg.contains(char::is_whitespace)
                        && !arg.contains('"')
                        && !arg.ends_with('\\')
                        && unquote(arg).is_none()
                    {
                        format!("\"{arg}\"")
                    } else {
                        arg.clone()
                    }
                })
                .collect::<Vec<_>>()
                .join(" ");
            label(&joined, root)
        })
        .collect()
}

/// Everything a scan knows about the programs a workload started.
#[derive(Debug, Default)]
pub struct Children {
    /// The programs that reported on themselves.
    pub seen: BTreeSet<String>,
    /// For every place that started one: the program, the seconds until it ended and how many.
    waits: Vec<Wait>,
    observed: BTreeMap<u32, ChildProfile>,
    reporting: BTreeSet<u32>,
}

#[derive(Debug)]
struct Wait {
    site: Option<(String, String)>,
    symbol: Option<SymbolRef>,
    line: Option<u32>,
    name: String,
    seconds: f64,
    count: u64,
    pids: BTreeSet<u32>,
}

impl Children {
    pub fn of(p: &Profile, seen: BTreeSet<String>, root: &Path) -> Children {
        let mut waits: Vec<Wait> = Vec::new();
        for op in p.io.iter().filter(|op| op.kind == IoKind::Subprocess) {
            let site = op.site.as_ref().map(|s| (s.file.clone(), s.name.clone()));
            let name = label(&op.key, root).unwrap_or_else(|| "another program".to_owned());
            match waits.iter_mut().find(|w| w.site == site && w.name == name) {
                Some(known) => {
                    known.seconds += op.total_s;
                    known.count = known.count.saturating_add(op.count);
                    if known.line != op.site_line {
                        known.line = None;
                    }
                    for &pid in &op.child_pids {
                        if known.pids.len() < 64 {
                            known.pids.insert(pid);
                        }
                    }
                }
                None => waits.push(Wait {
                    site,
                    symbol: op.site.clone(),
                    line: op.site_line,
                    name,
                    seconds: op.total_s,
                    count: op.count,
                    pids: op.child_pids.iter().copied().take(64).collect(),
                }),
            }
        }
        waits.sort_by(|a, b| b.seconds.total_cmp(&a.seconds).then(a.name.cmp(&b.name)));
        Children { seen, waits, ..Default::default() }
    }

    pub fn with_observation(mut self, observed: Vec<ChildProfile>, reporting: BTreeSet<u32>) -> Self {
        self.observed = observed.into_iter().map(|child| (child.pid, child)).collect();
        self.reporting = reporting;
        self
    }

    fn known(&self, wait: &Wait) -> bool {
        if wait.pids.is_empty() {
            return wait.name.split(" && ").all(|one| self.seen.contains(one));
        }
        wait.pids.len() as u64 == wait.count && wait.pids.iter().all(|pid| self.reporting.contains(pid))
    }

    fn profiles<'a>(&'a self, wait: &'a Wait) -> impl Iterator<Item = &'a ChildProfile> + 'a {
        wait.pids.iter().filter_map(|pid| self.observed.get(pid))
    }

    fn at<'a>(&'a self, f: &'a FunctionStat) -> impl Iterator<Item = &'a Wait> {
        self.waits
            .iter()
            .filter(|w| w.site.as_ref().is_some_and(|(file, name)| *file == f.symbol.file && *name == f.symbol.name))
    }

    /// What a function started, slowest first. `profiled` says that the program's own functions are
    /// in the scan too.
    pub fn row(&self, f: &FunctionStat) -> Vec<Value> {
        let row = |w: &Wait| json!({"command":w.name,"seconds":w.seconds,"count":w.count,"profiled":self.known(w)});
        self.at(f).take(5).map(row).collect()
    }

    /// Costs evidenced by launch/wait hooks and same-run observations of those child PIDs.
    pub fn evidence(&self, run: f64, root: &Path) -> Vec<Value> {
        let mut rows = Vec::new();
        let mut linked = BTreeSet::new();
        for wait in &self.waits {
            let children: Vec<_> = self.profiles(wait).collect();
            linked.extend(wait.pids.iter().copied());
            let cpu: Vec<_> =
                children.iter().filter_map(|child| child.cpu_s).filter(|s| s.is_finite() && *s >= 0.0).collect();
            let cpu_s: f64 = cpu.iter().sum();
            let rank = wait.seconds.max(cpu_s);
            if rank <= 0.0 || rank < run * SMALL {
                continue;
            }
            let mut row =
                json!({"command":wait.name,"seconds":wait.seconds,"count":wait.count,"profiled":self.known(wait)});
            if let Some(site) = &wait.symbol {
                row["site"] = json!(site);
            }
            if let Some(line) = wait.line {
                row["line"] = json!(line);
            }
            if !cpu.is_empty() {
                row["cpuSeconds"] = json!(cpu_s);
                row["cpuCount"] = json!(cpu.len());
            }
            if let Some(first) = children.first().filter(|first| children.iter().all(|c| c.image == first.image)) {
                row["image"] = json!(first.image);
                native_evidence(&mut row, &children, root);
            }
            rows.push((rank, row));
        }
        for child in self.observed.values() {
            if linked.contains(&child.pid) || self.reporting.contains(&child.pid) {
                continue;
            }
            let (Some(cpu), Some(wall)) = (child.cpu_s, child.wall_s) else { continue };
            if !cpu.is_finite() || cpu <= 0.0 || cpu < run * SMALL || !wall.is_finite() || wall <= 0.0 {
                continue;
            }
            let mut row = json!({
                "command": child.image, "image": child.image, "durationBasis": "process", "seconds": wall,
                "count": 1, "profiled": false, "cpuSeconds": cpu, "cpuCount": 1
            });
            native_evidence(&mut row, &[child], root);
            rows.push((cpu, row));
        }
        rows.sort_by(|(a, _), (b, _)| b.total_cmp(a));
        rows.into_iter().take(10).map(|(_, row)| row).collect()
    }

    /// Of the time a function waited, `waited`, the part its programs account for themselves.
    pub fn accounted(&self, f: &FunctionStat, waited: f64) -> f64 {
        waited.min(self.at(f).filter(|w| self.known(w)).map(|w| w.seconds).sum())
    }

    /// The time spent waiting for programs whose own functions are in the profile.
    pub fn told(&self) -> f64 {
        self.waits.iter().filter(|w| self.known(w)).map(|w| w.seconds).sum()
    }

    /// The functions that waited long enough to be told of, which a sampler of busy code may miss.
    pub fn sites(&self, run: f64) -> impl Iterator<Item = &(String, String)> {
        self.waits.iter().filter(move |w| w.seconds >= run * SMALL).filter_map(|w| w.site.as_ref())
    }

    /// One line for the programs that took time and could not be seen from inside.
    pub fn note(&self, run: f64) -> Option<String> {
        let mut hidden: BTreeMap<&str, f64> = BTreeMap::new();
        for w in self.waits.iter().filter(|w| !self.known(w) && !self.profiles(w).any(|p| !p.functions.is_empty())) {
            // Of a shell line only the parts nobody saw are named.
            for one in w.name.split(" && ").filter(|one| !self.seen.contains(*one) || !w.pids.is_empty()) {
                *hidden.entry(one).or_default() += w.seconds;
            }
        }
        let mut rows: Vec<(&str, f64)> = hidden.into_iter().filter(|(_, spent)| *spent >= run * SMALL).collect();
        rows.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(b.0)));
        let list: Vec<String> =
            rows.iter().take(5).map(|(name, spent)| format!("{name} up to {:.0} ms", spent * 1000.0)).collect();
        (!list.is_empty()).then(|| {
            format!(
                "Waiting for child processes without function timings: {}. Review the child command and scan it directly for function-level evidence.",
                list.join(", ")
            )
        })
    }
}

fn native_evidence(row: &mut Value, children: &[&ChildProfile], root: &Path) {
    let samples: u64 = children.iter().map(|c| c.samples).sum();
    if samples == 0 {
        return;
    }
    row["nativeSamples"] = json!(samples);
    let mut found = BTreeMap::new();
    for f in children.iter().flat_map(|child| &child.functions) {
        let file = f.file.as_deref().and_then(|path| super::collect::inside(path, root));
        let line = f.line.filter(|_| file.is_some());
        *found.entry((&f.name, file, line)).or_insert(0_u64) += f.samples;
    }
    let mut found: Vec<_> = found.into_iter().collect();
    found.sort_by(|(a, ac), (b, bc)| bc.cmp(ac).then(a.cmp(b)));
    if !found.is_empty() {
        row["nativeFunctions"] = json!(
            found
                .into_iter()
                .take(5)
                .map(|((name, file, line), samples)| {
                    let mut function = json!({"name":name,"samples":samples});
                    if let Some(file) = file {
                        function["file"] = json!(file);
                    }
                    if let Some(line) = line {
                        function["line"] = json!(line);
                    }
                    function
                })
                .collect::<Vec<_>>()
        );
    }
}

/// Does this frame only wait for another program or another thread of this one?
pub fn waits(f: &FunctionStat) -> Option<Waits> {
    if f.origin == Origin::Project {
        return None;
    }
    let file = f.symbol.file.replace('\\', "/");
    let name = f.symbol.name.rsplit('.').next().unwrap_or_default();
    let ends = |path: &str| file.ends_with(path);
    if ends("node:child_process") || ends("node:internal/child_process") || ends("/subprocess.py") {
        return Some(Waits::Program);
    }
    let thread = (ends("/threading.py") && matches!(name, "wait" | "join" | "_wait_for_tstate_lock"))
        || (ends("/concurrent/futures/_base.py") && matches!(name, "result" | "wait"));
    thread.then_some(Waits::Thread)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Waits {
    Program,
    Thread,
}

/// Is this operation the start of a program?
pub fn command(op: &IoGroup, root: &Path) -> Option<String> {
    (op.kind == IoKind::Subprocess).then(|| label(&op.key, root)).flatten()
}

#[cfg(test)]
mod tests {
    use super::*;
    use fa_core::SymbolRef;

    fn project() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        for file in ["tools/gen.py", "tools/crunch.exe", "build.mjs", "steps.cmd", "run.sh"] {
            let path = dir.path().join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "").unwrap();
        }
        dir
    }

    #[test]
    fn a_program_is_named_without_its_arguments() {
        let dir = project();
        let name = |command: &str| label(command, dir.path());
        let own = dir.path().join("build.mjs").to_string_lossy().into_owned();
        for (command, want) in [
            ("python tools/gen.py --count 3 --token=SECRET", "python tools/gen.py"),
            ("/usr/bin/python3.12 -u tools/gen.py SECRET", "python3.12 tools/gen.py"),
            (r"C:\Program Files\nodejs\node.exe build.mjs SECRET", "node build.mjs"),
            (r#""C:\Program Files\nodejs\node.exe" build.mjs"#, "node build.mjs"),
            (&format!("node {own}"), "node build.mjs"),
            (r"tools\crunch.exe SECRET", "tools/crunch.exe"),
            ("curl -u me:SECRET https://example.com", "curl"),
            ("mysql SECRET tools/gen.py", "mysql"),
            ("git clone https://SECRET@host/x", "git"),
            ("npm run build:ts -- --key SECRET", "npm run build:ts"),
            ("npm run SECRET/x", "npm"),
            ("python -m pytest -k SECRET", "python -m pytest"),
            (
                r"C:\WINDOWS\system32\cmd.exe /d /s /c node build.mjs && python tools/gen.py SECRET",
                "node build.mjs && python tools/gen.py",
            ),
            (r#"/bin/sh -c node build.mjs"#, "node build.mjs"),
            ("bash run.sh SECRET", "run.sh"),
            ("cmd /c steps.cmd", "steps.cmd"),
            ("bash SECRET", "bash"),
        ] {
            assert_eq!(name(command).as_deref(), Some(want), "{command}");
        }
        assert_eq!(name("PASSWORD=SECRET ./x"), None);
        assert_eq!(name(""), None);
    }

    fn op(file: &str, name: &str, key: &str, total_s: f64) -> IoGroup {
        IoGroup {
            kind: IoKind::Subprocess,
            key: key.into(),
            count: 1,
            total_s,
            site: Some(SymbolRef::new(file, name, 1)),
            ..IoGroup::default()
        }
    }

    #[test]
    fn time_is_told_once_and_programs_nobody_saw_are_named() {
        let dir = project();
        let io = vec![
            op("build.mjs", "steps", "python tools/gen.py SECRET", 0.5),
            op("build.mjs", "steps", "tools/crunch.exe SECRET", 0.4),
            op("build.mjs", "steps", "tools/crunch.exe OTHER", 0.2),
            op("build.mjs", "brief", "git status", 0.001),
        ];
        let p = Profile { io, ..Profile::default() };
        let argv: Vec<String> = ["C:\\py\\python.exe", "tools/gen.py", "SECRET"].map(str::to_owned).to_vec();
        let c = Children::of(&p, seen([argv.as_slice()].into_iter(), dir.path()), dir.path());
        let steps = FunctionStat { symbol: SymbolRef::new("build.mjs", "steps", 1), ..FunctionStat::default() };
        let rows = c.row(&steps);
        assert_eq!(rows.len(), 2);
        assert_eq!(
            (rows[0]["command"].as_str(), rows[0]["profiled"].as_bool()),
            (Some("tools/crunch.exe"), Some(false))
        );
        assert_eq!(
            (rows[1]["command"].as_str(), rows[1]["profiled"].as_bool()),
            (Some("python tools/gen.py"), Some(true))
        );
        // Of 1.1 s of waiting, the half second of the Python program is in its own functions.
        assert_eq!(c.accounted(&steps, 1.1), 0.5);
        assert_eq!(c.sites(1.0).count(), 2);
        let note = c.note(1.0).unwrap();
        assert!(
            note.contains("tools/crunch.exe up to 600 ms") && !note.contains("gen.py") && !note.contains("git"),
            "{note}"
        );
        assert!(!note.contains("SECRET") && !serde_json::to_string(&rows).unwrap().contains("SECRET"));
    }

    #[test]
    fn child_cost_and_symbols_follow_the_pid_and_keep_wait_and_cpu_separate() {
        let dir = project();
        let mut launch = op("build.mjs", "steps", "tools/crunch.exe --password SECRET", 0.4);
        launch.count = 2;
        launch.site_line = Some(8);
        launch.child_pids = vec![14, 16];
        let profile = Profile { io: vec![launch], ..Profile::default() };
        let actual = ChildProfile {
            pid: 14,
            image: "tools/crunch.exe".into(),
            cpu_s: Some(0.7),
            wall_s: Some(0.4),
            samples: 30,
            functions: vec![
                fa_core::profile::ChildFunction {
                    name: "work".into(),
                    file: Some(dir.path().join("tools/gen.py").to_string_lossy().into_owned()),
                    line: Some(3),
                    samples: 19,
                },
                fa_core::profile::ChildFunction {
                    name: "dependency".into(),
                    file: Some("C:/PRIVATE/path/not-in-project.cpp".into()),
                    line: Some(23),
                    samples: 5,
                },
            ],
        };
        let unrelated = ChildProfile { pid: 15, cpu_s: Some(0.03), ..actual.clone() };
        let observed = Children::of(&profile, BTreeSet::from(["tools/crunch.exe".into()]), dir.path())
            .with_observation(vec![actual, unrelated], BTreeSet::from([15]));
        let rows = observed.evidence(1.0, dir.path());
        assert_eq!(rows.len(), 1);
        let row = &rows[0];
        assert_eq!(row["profiled"], false);
        assert_eq!(row["seconds"], 0.4);
        assert_eq!(row["cpuSeconds"], 0.7);
        assert_eq!(row["cpuCount"], 1);
        assert_eq!(row["count"], 2);
        assert_eq!(row["site"], json!({"file":"build.mjs","name":"steps","line":1}));
        assert_eq!(row["line"], 8);
        assert_eq!(row["image"], "tools/crunch.exe");
        assert_eq!(row["nativeSamples"], 30);
        assert_eq!(
            row["nativeFunctions"],
            json!([{"name":"work","file":"tools/gen.py","line":3,"samples":19},{"name":"dependency","samples":5}])
        );
        assert!(!row.to_string().contains("SECRET") && !row.to_string().contains("PRIVATE"));
    }

    #[test]
    fn wait_only_rows_and_unlinked_native_descendants_use_their_own_duration() {
        let dir = project();
        let launch = op("build.mjs", "steps", "tools/crunch.exe --token=SECRET", 0.7);
        let profile = Profile { io: vec![launch], ..Profile::default() };
        let native = ChildProfile {
            pid: 80,
            image: "worker.exe".into(),
            cpu_s: Some(0.5),
            wall_s: Some(0.6),
            samples: 4,
            functions: Vec::new(),
        };
        let rows = Children::of(&profile, BTreeSet::new(), dir.path())
            .with_observation(vec![native], BTreeSet::new())
            .evidence(1.0, dir.path());
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["seconds"], 0.7);
        assert!(!rows[0].as_object().unwrap().contains_key("cpuSeconds"));
        assert_eq!(rows[1]["durationBasis"], "process");
        assert_eq!(rows[1]["seconds"], 0.6);
        assert_eq!(rows[1]["cpuSeconds"], 0.5);
        assert_eq!(rows[1]["nativeSamples"], 4);
        assert!(!rows[1].as_object().unwrap().contains_key("site"));
        assert!(!rows[1].as_object().unwrap().contains_key("nativeFunctions"));
        assert!(!serde_json::to_string(&rows).unwrap().contains("SECRET"));
    }

    #[test]
    fn a_frame_that_waits_is_no_work() {
        let frame = |file: &str, name: &str| FunctionStat {
            symbol: SymbolRef::new(file, name, 1),
            origin: Origin::Runtime,
            ..FunctionStat::default()
        };
        assert_eq!(waits(&frame("node:internal/child_process", "spawnSync")), Some(Waits::Program));
        assert_eq!(waits(&frame("C:\\py\\Lib\\subprocess.py", "Popen.wait")), Some(Waits::Program));
        assert_eq!(waits(&frame("/usr/lib/python3/threading.py", "Condition.wait")), Some(Waits::Thread));
        assert_eq!(waits(&frame("/usr/lib/python3/json/decoder.py", "decode")), None);
    }

    #[test]
    fn shell_parsing_handles_quotes_redirections_and_later_exe_arguments() {
        let dir = project();
        let hidden_dir = dir.path().join(".hidden");
        std::fs::create_dir_all(&hidden_dir).unwrap();
        std::fs::write(hidden_dir.join("run.sh"), "").unwrap();
        let name = |command: &str| label(command, dir.path());

        for (command, want) in [
            // .exe in a later argument must not swallow earlier command tokens
            (r"tools/myrunner build.mjs C:\other\tool.exe", "myrunner build.mjs"),
            (r"tools/myrunner.exe.bak build.mjs C:\other\tool.exe", "myrunner.exe.bak build.mjs"),
            (r"C:\Program Files\nodejs\node.exe C:\other\tool.exe", "node"),
            ("'/usr/local/my node/node' build.mjs", "node build.mjs"),
            // Single-quoted and multi-quoted shell commands
            ("/bin/sh -c 'node build.mjs && python tools/gen.py'", "node build.mjs && python tools/gen.py"),
            (r#"cmd /c "node build.mjs" && "python tools/gen.py""#, "node build.mjs && python tools/gen.py"),
            (r#"cmd /c "C:\Program Files\nodejs\node.exe" build.mjs"#, "node build.mjs"),
            // Redirections containing & must not split into phantom commands
            (r#"/bin/sh -c "node build.mjs 2>&1""#, "node build.mjs"),
            (r#"/bin/sh -c "node build.mjs" 2>&1"#, "node build.mjs"),
            (r#"/bin/sh -c "python tools/gen.py 2>&1 | tee out.log""#, "python tools/gen.py && tee"),
            (
                r#"/bin/sh -c "node build.mjs &>/dev/null || python tools/gen.py""#,
                "node build.mjs && python tools/gen.py",
            ),
            (r#"/bin/sh -c "node build.mjs >/dev/null 2>&1 &""#, "node build.mjs"),
            // Operators inside quotes must not split commands
            (r#"/bin/sh -c 'echo "a && b | c; d" && node build.mjs 2>&1'"#, "echo && node build.mjs"),
            // Paths outside root stay rejected; hidden dotfiles inside root stay intact
            ("node /etc/passwd", "node"),
            ("node .hidden/run.sh", "node .hidden/run.sh"),
        ] {
            assert_eq!(name(command).as_deref(), Some(want), "{command}");
        }

        // Root with a trailing separator and interior `.` segments normalize cleanly
        let trailing_root = std::path::PathBuf::from(format!("{}/", dir.path().display()));
        let abs_build = dir.path().join("build.mjs").to_string_lossy().into_owned();
        assert_eq!(label(&format!("node {abs_build}"), &trailing_root).as_deref(), Some("node build.mjs"));
        assert_eq!(label("node ./tools/./gen.py", dir.path()).as_deref(), Some("node tools/gen.py"));
        assert_eq!(label("python tools/../tools/gen.py", dir.path()).as_deref(), Some("python"));

        // Malformed/truncated inputs and secret arguments never panic or leak secrets
        for tricky in [
            r"C:\\",
            r"C:\a",
            r"/bin/sh -c 'node > foo\",
            r#"/bin/sh -c "node \"#,
            r"/bin/sh -c 'echo '\''héllo'\'' > out.log 2>&1'",
            r#"/bin/sh -c "curl -u me:SECRET https://example.com 2>&1""#,
            r#"/bin/sh -c "node build.mjs > SECRET_FILE.txt 2>&1""#,
        ] {
            let got = name(tricky);
            if let Some(ref s) = got {
                assert!(!s.contains("SECRET"), "leaked secret for {tricky}: {s}");
            }
        }
        assert_eq!(name(r#"/bin/sh -c 'echo "héllo" > out.log 2>&1'"#).as_deref(), Some("echo"));
        assert_eq!(name(r"/bin/sh -c 'echo '\''héllo'\'' > out.log 2>&1'").as_deref(), Some("sh"));

        // `seen` preserves arguments containing spaces (e.g. project paths with spaces or shell `-c`)
        let spaced_dir = dir.path().join("sub dir");
        std::fs::create_dir_all(&spaced_dir).unwrap();
        std::fs::write(spaced_dir.join("build.mjs"), "").unwrap();
        let spaced_path = spaced_dir.join("build.mjs").to_string_lossy().into_owned();
        let argv = ["/usr/bin/node".to_owned(), spaced_path.clone()];
        assert_eq!(
            label(&format!("/usr/bin/node \"{spaced_path}\""), dir.path()),
            seen([argv.as_slice()].into_iter(), dir.path()).into_iter().next().map(Into::into)
        );
        let sh_argv = ["/bin/sh".to_owned(), "-c".to_owned(), "node build.mjs && python tools/gen.py".to_owned()];
        let seen_set = seen([sh_argv.as_slice()].into_iter(), dir.path());
        assert!(seen_set.contains("node build.mjs && python tools/gen.py"), "{seen_set:?}");
    }
}
