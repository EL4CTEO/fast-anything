//! Everything fast-anything knows about a project, kept in <project>/.fast/state.json.

use crate::backend::Lang;
use crate::bench::BenchResult;
use crate::hotspot::Hotspot;
use crate::util;
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

const GITIGNORE: &str = "# fast-anything: commit ports/*/src and Cargo.toml (your Rust ports); skip the rest\n\
target/\nlib/\nbin/\nbackup/\nhook/\nchildren/\nrunner.*\nrecorder.*\nDescribe.java\n*.txt\njob-*.json\nprofile.*\n*.pprof\nverify.json\n*.jsonl\n*.meta.json\n*.log\njob-*.R\nstartup.R\nbridge.R\nRprof.out*\n*.rds\n";

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct State {
    pub version: u32,
    /// How the app is run, e.g. ["python", "app.py"].
    pub command: Vec<String>,
    pub lang: Lang,
    /// Absolute path of the interpreter (python, node).
    #[serde(alias = "python")]
    pub runtime: Option<String>,
    /// Folder Python imports the app's modules from, relative to the project.
    pub base: String,
    pub wall: f64,
    /// Median time of the app without the profiler, from  scan --calibrate.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unprofiled: Option<f64>,
    pub hotspots: Vec<Hotspot>,
    pub ports: BTreeMap<String, Port>,
    pub bench: Option<BenchResult>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Port {
    pub id: String,
    pub file: String,
    pub module: String,
    pub func: String,
    /// Name of the compiled extension module.
    pub ext: String,
    pub crate_dir: String,
    pub recorded: usize,
    pub calls_seen: u64,
    pub verify: Option<Verify>,
    pub enabled: bool,
    #[serde(default)]
    pub lang: Lang,
    #[serde(default)]
    pub owner: Option<String>,
    /// Where the function started when it was ported (to find it again among overloads).
    #[serde(default)]
    pub line: u32,
    /// Source of the function and the helpers ported with it, as recorded (only text found verbatim
    /// in the file). When one of them is gone, the original changed and the port may be stale.
    #[serde(default)]
    pub sources: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Verify {
    pub built: bool,
    pub build_log: Option<String>,
    pub total: usize,
    /// Of total: extra cases made by shrinking recorded inputs, answered by the original.
    pub derived: usize,
    /// Of derived: edge cases (special numbers, non-ASCII text, empty and much bigger inputs).
    pub edges: usize,
    /// Of total, not derived: recorded calls kept out of the crate folder (see backend::hold_out).
    pub held_out: usize,
    pub passed: usize,
    pub failed: usize,
    pub failures: Vec<Failure>,
    pub micro: Option<Micro>,
    pub lang: Lang,
    /// Hash of the crate's sources this result is for (see backend::source_hash).
    pub source_hash: Option<String>,
    /// The port was switched on and this verify failed, so the app is back on the original code.
    pub switched_off: bool,
}

/// The forms a source may take in the file: as recorded, or with const and let swapped (a Node
/// port switches its function's const to let while enabled).
fn forms(source: &str) -> [String; 3] {
    let source = source.strip_prefix('\u{feff}').unwrap_or(source).replace("\r\n", "\n");
    [source.replacen("const ", "let ", 1), source.replacen("let ", "const ", 1), source]
}

/// The file without fast-anything's own marked blocks: an enabled Java, Go, C#, C/C++, PHP or
/// Kotlin port puts one inside the function's body, and that isn't a change to the original.
fn without_blocks(text: &str) -> String {
    let text = without_inline(text.strip_prefix('\u{feff}').unwrap_or(text));
    let mut out = String::with_capacity(text.len());
    let mut inside = false;
    let mut lines = text.split_inclusive('\n').peekable();
    while let Some(line) = lines.next() {
        if !inside && line.contains(">>> fast-anything: ") {
            if lines.peek().is_some_and(|next| next.trim_end_matches(['\r', '\n']) == crate::backend::OWNED_LINE_BREAK)
            {
                let nl = if line.ends_with("\r\n") { "\r\n" } else { "\n" };
                if out.ends_with(nl) {
                    out.truncate(out.len() - nl.len());
                }
            }
            inside = true;
        }
        if !inside {
            out.push_str(line);
        }
        if inside && line.contains("<<< fast-anything: ") {
            inside = false;
        }
    }
    out
}

/// The text without the blocks fast-anything puts inside a line (` /* // >>> fast-anything: id >>> */ ...
/// /* // <<< fast-anything: id <<< */`, after a Kotlin expression body's `=`).
fn without_inline(text: &str) -> String {
    let (begin, end) = (" /* // >>> fast-anything: ", " <<< */");
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(b) = rest.find(begin) {
        let line_end = rest[b..].find('\n').map_or(rest.len(), |n| b + n);
        let close = rest[b..line_end]
            .find("/* // <<< fast-anything: ")
            .and_then(|c| rest[b + c..line_end].find(end).map(|e| b + c + e + end.len()));
        let Some(close) = close else { break };
        out.push_str(&rest[..b]);
        rest = &rest[close..];
    }
    out.push_str(rest);
    out
}

/// The source appears in the file as whole lines.
pub(crate) fn found(text: &str, source: &str) -> bool {
    let text = format!("\n{}\n", without_blocks(text).replace("\r\n", "\n"));
    forms(source).iter().any(|s| text.contains(&format!("\n{}\n", s.trim_end_matches('\n'))))
}

/// The sources that start a line in the file, each extended to the end of its last line so that
/// found() can match it as whole lines (see Port::sources).
pub fn verbatim(text: &str, sources: &[&str]) -> Vec<String> {
    let text = format!("\n{}\n", without_blocks(text).replace("\r\n", "\n"));
    sources
        .iter()
        .filter(|s| !s.trim().is_empty())
        .filter_map(|s| {
            forms(s).iter().find_map(|form| {
                let at = text.find(&format!("\n{form}"))? + 1;
                let end = at + form.len() + text[at + form.len()..].find('\n')?;
                Some(text[at..end].to_string())
            })
        })
        .collect()
}

impl Verify {
    pub fn ok(&self) -> bool {
        self.built && self.total > 0 && self.failed == 0
    }

    /// Right, but slower per call than the original: the cost of crossing into Rust outweighs the work.
    pub fn slower(&self) -> bool {
        self.micro.is_some_and(|m| m.speedup > 0.0 && m.speedup < 1.0)
    }

    /// The original's own work per call is under one clock read, so per-call times are mostly the
    /// clock and can't show Rust saving anything (only where clock_ns was measured).
    pub fn too_cheap(&self) -> bool {
        self.micro.is_some_and(|m| m.clock_ns > 0.0 && m.original_ns < 2.0 * m.clock_ns)
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Failure {
    pub case: usize,
    pub call: String,
    pub expected: String,
    pub got: String,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Micro {
    /// Per call in the original language.
    #[serde(alias = "python_ns")]
    pub original_ns: f64,
    pub rust_ns: f64,
    pub speedup: f64,
    /// What one clock read costs, where the original was timed with a read before and after each
    /// call (C-bridge languages); 0 where whole passes were timed.
    pub clock_ns: f64,
}

/// Whether the project has a .fast/state.json that can't be read or parsed.
pub fn unreadable(root: &Path) -> bool {
    fs::read(util::absolute(root).join(".fast").join("state.json"))
        .is_ok_and(|bytes| serde_json::from_slice::<State>(&bytes).is_err())
}

/// What opening a project does about a state.json that can't be parsed.
#[derive(PartialEq)]
enum Unreadable {
    Fail,
    MoveAside,
}

pub struct Ctx {
    pub root: PathBuf,
    pub fast: PathBuf,
    pub state: State,
}

impl Ctx {
    /// A disposable profiling context. Never import, replace or save old project state.
    pub fn measurement(root: &Path) -> Result<Ctx> {
        let root = util::absolute(root);
        let fast = root.join(".fast");
        fs::create_dir_all(&fast).context("creating profiler scratch space")?;
        ensure!(
            fs::symlink_metadata(&fast)?.is_dir() && fast.canonicalize()?.starts_with(root.canonicalize()?),
            "profiler scratch directory escapes its checkout"
        );
        Ok(Ctx { root, fast, state: State::default() })
    }

    /// The original changed since the port recorded it: its recorded calls and its Rust may be out of date.
    pub fn stale(&self, port: &Port) -> bool {
        let Ok(text) = fs::read_to_string(self.root.join(&port.file)) else { return false };
        port.sources.iter().any(|s| !found(&text, s))
    }

    pub fn open(root: &Path) -> Result<Ctx> {
        Ctx::open_as(root, Unreadable::Fail)
    }

    /// [`Ctx::open`], except that a state.json that can't be parsed (cut short, merge conflict markers) is
    /// moved aside to state.json.bad and replaced by an empty state, for the command that writes a new one anyway.
    pub fn open_or_reset(root: &Path) -> Result<Ctx> {
        Ctx::open_as(root, Unreadable::MoveAside)
    }

    fn open_as(root: &Path, on_bad: Unreadable) -> Result<Ctx> {
        let root = util::absolute(root);
        ensure!(root.is_dir(), "{} isn't a folder", root.display());
        let fast = root.join(".fast");
        fs::create_dir_all(&fast).context("creating .fast/")?;
        let gitignore = fast.join(".gitignore");
        if !gitignore.exists() {
            fs::write(&gitignore, GITIGNORE)?;
        }
        let path = fast.join("state.json");
        let state = if path.exists() {
            match serde_json::from_slice(&fs::read(&path).context("reading .fast/state.json")?) {
                Ok(state) => state,
                Err(e) if on_bad == Unreadable::MoveAside => {
                    let bad = fast.join("state.json.bad");
                    fs::rename(&path, &bad)
                        .with_context(|| format!("moving the unreadable {} aside", path.display()))?;
                    crate::ui::notice(format!(
                        "{} can't be read ({e}); it was moved to {} and this scan starts from an empty state. Ports under .fast/ports are kept, but no longer listed",
                        path.display(),
                        bad.display()
                    ));
                    State { version: 1, ..State::default() }
                }
                Err(e) => {
                    return Err(e).context(
                        "reading .fast/state.json (it can't be parsed: run  fast scan -- ...  to start over, which keeps the old file as state.json.bad, or delete it)",
                    );
                }
            }
        } else {
            State { version: 1, ..State::default() }
        };
        Ok(Ctx { root, fast, state })
    }

    pub fn save(&self) -> Result<()> {
        let tmp = self.fast.join("state.json.tmp");
        fs::write(&tmp, serde_json::to_string_pretty(&self.state)?)?;
        fs::rename(&tmp, self.fast.join("state.json")).context("saving .fast/state.json")
    }

    /// The interpreter or compiler of the last scan. A state without the command of that scan counts as no
    /// scan: the commands that run the app again slice it.
    pub fn runtime(&self) -> Result<&str> {
        self.state
            .runtime
            .as_deref()
            .filter(|_| !self.state.command.is_empty())
            .context("no scan yet: run  fast scan -- python your_app.py  (or node)")
    }

    pub fn lib_dir(&self) -> PathBuf {
        self.fast.join("lib")
    }

    pub fn crate_dir(&self, port: &Port) -> PathBuf {
        self.root.join(port.crate_dir.replace('/', std::path::MAIN_SEPARATOR_STR))
    }

    /// Recorded calls of the port kept out of its crate folder, so the agent writing it never sees them.
    pub fn holdout(&self, port: &Port) -> PathBuf {
        let name = Path::new(&port.crate_dir).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        self.fast.join("holdout").join(format!("{name}.jsonl"))
    }

    /// How many recorded calls of the port are held out.
    pub fn held_out(&self, port: &Port) -> usize {
        util::count_lines(&self.holdout(port))
    }

    pub fn base_dir(&self) -> PathBuf {
        self.root.join(if self.state.base.is_empty() { "." } else { &self.state.base })
    }

    /// Accepts a full id, a bare function name, or nothing when there's exactly one port.
    pub fn resolve_port(&self, id: Option<&str>) -> Result<String> {
        let ports = &self.state.ports;
        let names = || ports.keys().cloned().collect::<Vec<_>>().join(", ");
        match id {
            None => match ports.len() {
                0 => bail!("nothing ported yet: run  fast port"),
                1 => Ok(ports.keys().next().cloned().unwrap_or_default()),
                _ => bail!("which one? {}", names()),
            },
            Some(id) if ports.contains_key(id) => Ok(id.to_string()),
            Some(id) => {
                let suffix = format!(".{id}");
                let hits: Vec<&String> =
                    ports.values().filter(|p| p.func == id || p.id.ends_with(&suffix)).map(|p| &p.id).collect();
                match hits.as_slice() {
                    [one] => Ok((*one).clone()),
                    [] if ports.is_empty() => bail!("nothing ported yet: run  fast port {id}"),
                    [] => bail!("no port called {id} (have: {})", names()),
                    _ => bail!("{id} is ambiguous: {}", names()),
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project_with_state(name: &str, state: &[u8]) -> PathBuf {
        let root = std::env::temp_dir().join(format!("fa-state-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join(".fast")).unwrap();
        fs::write(root.join(".fast/state.json"), state).unwrap();
        root
    }

    #[test]
    fn a_state_that_cant_be_read_says_what_to_do_and_scan_starts_over() {
        let cases: [(&str, &[u8]); 3] = [
            ("cut", br#"{ "version": 1, "#),
            ("conflict", b"<<<<<<< HEAD\n{}\n=======\n{}\n>>>>>>> x\n"),
            ("bytes", b"\xff\xfe{"),
        ];
        for (name, bytes) in cases {
            let root = project_with_state(name, bytes);
            assert!(unreadable(&root), "{name}");
            let err = format!("{:#}", Ctx::open(&root).err().expect("a state that can't be parsed"));
            assert!(err.contains(".fast/state.json") && err.contains("fast scan"), "{name}: {err}");
            assert_eq!(fs::read(root.join(".fast/state.json")).unwrap(), bytes, "open leaves the file alone");

            let ctx = Ctx::open_or_reset(&root).unwrap();
            assert!(ctx.state.command.is_empty() && ctx.state.ports.is_empty() && ctx.state.version == 1);
            assert_eq!(fs::read(root.join(".fast/state.json.bad")).unwrap(), bytes, "{name}: kept for the user");
            assert!(!root.join(".fast/state.json").exists() && !unreadable(&root));
            ctx.save().unwrap();
            assert!(Ctx::open(&root).is_ok(), "{name}: scan's own save is readable");
            let _ = fs::remove_dir_all(root);
        }
        // a state that reads fine is never moved
        let root = project_with_state("fine", br#"{"version":1,"command":["python","app.py"],"runtime":"python"}"#);
        assert!(!unreadable(&root));
        assert_eq!(Ctx::open_or_reset(&root).unwrap().state.command, ["python", "app.py"]);
        assert!(!root.join(".fast/state.json.bad").exists());
        assert!(!unreadable(&root.join("no-such-project")));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn a_state_without_the_scan_command_is_no_scan_yet() {
        // runtime (or the old `python` key) is there, the command isn't: every re-run slices the command
        let root = project_with_state("nocommand", br#"{"version":1,"python":"python","hotspots":[]}"#);
        let ctx = Ctx::open(&root).unwrap();
        assert_eq!(ctx.state.runtime.as_deref(), Some("python"));
        let err = ctx.runtime().unwrap_err().to_string();
        assert!(err.starts_with("no scan yet"), "{err}");
        let root2 = project_with_state("command", br#"{"version":1,"command":["python","app.py"],"python":"python"}"#);
        assert_eq!(Ctx::open(&root2).unwrap().runtime().unwrap(), "python");
        let _ = fs::remove_dir_all(root);
        let _ = fs::remove_dir_all(root2);
    }

    #[test]
    fn slower_only_when_measured_below_one() {
        let v = |speedup| Verify {
            micro: Some(Micro { original_ns: 1.0, rust_ns: 1.0, speedup, clock_ns: 0.0 }),
            ..Verify::default()
        };
        assert!(v(0.5).slower());
        assert!(!v(1.4).slower());
        assert!(!v(0.0).slower(), "no measurement isn't slower");
        assert!(!Verify::default().slower());
    }

    #[test]
    fn too_cheap_only_under_two_clock_reads() {
        let v = |original_ns, clock_ns| Verify {
            micro: Some(Micro { original_ns, rust_ns: original_ns, speedup: 1.0, clock_ns }),
            ..Verify::default()
        };
        assert!(v(25.0, 22.0).too_cheap() && !v(25.0, 22.0).slower(), "1.0x, but mostly the clock");
        assert!(v(43.9, 22.0).too_cheap());
        assert!(!v(44.0, 22.0).too_cheap(), "work of one clock read on top of the read itself");
        assert!(!v(1800.0, 22.0).too_cheap());
        assert!(!v(25.0, 0.0).too_cheap(), "whole passes timed: no clock to compare");
        assert!(!Verify::default().too_cheap());
        let old: Micro = serde_json::from_str(r#"{"original_ns": 25.0, "rust_ns": 24.0, "speedup": 1.04}"#).unwrap();
        assert_eq!(old.clock_ns, 0.0);
        assert!(!Verify { micro: Some(old), ..Verify::default() }.too_cheap(), "state from before clock_ns");
    }

    #[test]
    fn blocks_in_the_body_are_not_changes() {
        let original = "static int lev(String a) {\n    return a.length();\n}\n";
        let kept = verbatim(original, &["static int lev(String a) {\n    return a.length();\n}"]);
        let enabled = "static int lev(String a) {\n    // >>> fast-anything: Fuzzy.lev >>>\n    if (X.ON) return X.call(a);\n    // <<< fast-anything: Fuzzy.lev <<<\n    return a.length();\n}\n";
        assert!(found(enabled, &kept[0]), "an enabled port isn't a change to the original");
        assert_eq!(verbatim(enabled, &["static int lev(String a) {\n    return a.length();\n}"]), kept);
        assert!(!found(&enabled.replace("a.length()", "a.length() + 1"), &kept[0]));
    }

    #[test]
    fn bridge_splices_preserve_verbatim_source_checks() {
        for nl in ["\n", "\r\n"] {
            for original in
                ["int f(int x) { return x; }".to_string(), format!("int f(int x) {{{nl}    return x;{nl}}}{nl}")]
            {
                let after_opening = original.find('{').unwrap() + 1;
                let before_closing = original.rfind('}').unwrap();
                let mut enabled = original.clone();
                enabled.insert_str(before_closing, &crate::backend::splice_marked("f end", "}", nl));
                enabled.insert_str(after_opening, &crate::backend::splice_marked("f", "if (on) return fast(x);", nl));
                enabled.push_str(&crate::backend::splice_marked("f bridge", "static int on;", nl));
                assert!(found(&enabled, &original), "{enabled:?}");
                assert!(!found(&enabled.replace("return x;", "return 2 * x;"), &original));
            }
        }
    }

    #[test]
    fn sources_are_found_verbatim() {
        let file = "def f(x):\r\n    return x\r\n\r\nexport let g = (n) => n;\n";
        let kept = verbatim(file, &["def f(x):\n    return x", "export const g = (n) => n", "def h(): pass", "  "]);
        assert_eq!(kept, ["def f(x):\n    return x", "export let g = (n) => n;"], "extended to the end of the line");
        assert!(found(&file.replace("export let", "export const"), &kept[1]), "const or let");
        let edited = file.replace("return x", "return x + 1");
        assert!(!found(&edited, &kept[0]), "an edited function is no longer found");
        assert!(found(&format!("x = 1\n{}", kept[0]), &kept[0]), "at the end of a file without a final newline");

        // Leading UTF-8 BOM in either the file or the recorded source matches symmetrically.
        let bom_file = "\u{feff}def f(x):\n    return x\n";
        let plain_src = "def f(x):\n    return x";
        let bom_src = "\u{feff}def f(x):\n    return x";
        assert_eq!(verbatim(bom_file, &[plain_src]), [plain_src]);
        assert_eq!(verbatim(bom_file, &[bom_src]), [plain_src]);
        assert!(found(bom_file, plain_src));
        assert!(found(bom_file, bom_src));
        assert!(!found(&bom_file.replace("return x", "return x + 1"), plain_src));
    }
}
