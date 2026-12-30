//! What a run leaves beside its result: standard error, scratch files a later run can read back, and
//! work that is still going on when the command has ended.
//!
//! None of it is in the result that every run is compared by, and each of it can make a change look
//! right or fast when it is not: a warning that is no longer printed, an answer read back from the run
//! before, a process that does the work after the clock has stopped. The original says what is normal:
//! only what the candidate does and the original never does counts.
use super::*;
use fa_proof::output::Reference;
use regex::Regex;
use std::{collections::BTreeSet, sync::LazyLock};

/// Most of one run's standard error that is lined up. Longer text only counts when it is equal.
const TEXT_LIMIT: u64 = 1024 * 1024;

#[derive(Default)]
struct Side {
    temp: PathBuf,
    kept: BTreeSet<String>,
    /// How long work went on after every run had ended, in seconds. Endless when it had to be stopped.
    outlived: Vec<f64>,
    /// The standard error of every plain run.
    stderr: Vec<PathBuf>,
}

/// Both sides, the original first.
pub(super) struct Aside {
    sides: [Side; 2],
    /// Each side gets a temporary folder of its own, so that what stays in it can be seen.
    own_temp: bool,
}

impl Aside {
    pub(super) fn new(r: &Request) -> Self {
        // A short path: on Unix a socket cannot have a long one.
        let side = |tree: &Path| Side {
            temp: std::env::temp_dir().join(format!("fa-{}", fa_core::short_hash(&tree.to_string_lossy()))),
            ..Side::default()
        };
        // A guard compares two finished revisions and judges only time and results.
        Self { sides: [side(&r.base), side(&r.candidate)], own_temp: r.op != "guard" }
    }

    pub(super) fn temp(&self, candidate: bool) -> Option<PathBuf> {
        self.own_temp.then(|| self.sides[usize::from(candidate)].temp.clone())
    }

    /// The first run of the original. A program that writes the path of its temporary folder into its
    /// result keeps the system's folder: with one of its own the two sides could never agree.
    pub(super) fn reference(&mut self, run: impl Fn(Option<PathBuf>) -> Result<run::Run>) -> Result<run::Run> {
        let mut first = run(self.temp(false))?;
        if self.own_temp {
            let name = self.sides[0].temp.file_name().unwrap_or_default().to_string_lossy().into_owned();
            let saved = first.outputs.iter().filter_map(|o| o.saved.as_ref());
            let states = first.state.iter().filter_map(|s| s.file.as_ref());
            if std::iter::once(&first.stdout).chain(saved).chain(states).any(|file| mentions(file, &name)) {
                self.own_temp = false;
                first = run(None)?;
            }
        }
        self.note(false, &first);
        Ok(first)
    }

    pub(super) fn note(&mut self, candidate: bool, x: &run::Run) {
        let side = &mut self.sides[usize::from(candidate)];
        side.kept.extend(x.kept.iter().cloned());
        side.outlived.push(x.outlived.map_or(f64::INFINITY, |d| d.as_secs_f64()));
        side.stderr.push(x.stderr.clone());
    }

    /// Why a change that is faster must not be kept as it is, with the status that says so.
    /// `saved` is the time the change saves per run, in seconds.
    pub(super) fn objection(&self, r: &Request, w: &Workload, saved: f64) -> Result<Option<(&'static str, String)>> {
        let [original, candidate] = &self.sides;
        if outlives(&original.outlived, &candidate.outlived, saved) {
            return Ok(Some((
                "inconclusive",
                "The candidate leaves work running when the command ends. The measured time does not include that work."
                    .into(),
            )));
        }
        let new: Vec<&str> = candidate.kept.difference(&original.kept).map(String::as_str).collect();
        if !new.is_empty() {
            return Ok(Some((
                "inconclusive",
                format!(
                    "The candidate leaves files for later runs that the original does not leave ({}). The gain may come from reading them back, which a first run cannot do.",
                    new.join("; ")
                ),
            )));
        }
        self.stderr(r, w)
    }

    fn stderr(&self, r: &Request, w: &Workload) -> Result<Option<(&'static str, String)>> {
        let read = |side: usize, tree: &Path| {
            self.sides[side]
                .stderr
                .iter()
                .map(|file| {
                    if file.metadata()?.len() > TEXT_LIMIT {
                        return Ok(None);
                    }
                    let text = String::from_utf8_lossy(&fs::read(file)?).into_owned();
                    Ok(Some(placeless(&text, &[(tree, "<tree>"), (&self.sides[side].temp, "<temp>")])))
                })
                .collect::<Result<Option<Vec<String>>>>()
        };
        let (Some(before), Some(after)) = (read(0, &r.base)?, read(1, &r.candidate)?) else {
            let equal = |side: usize| {
                self.sides[side].stderr.iter().map(|f| fa_sys::fs::hash_file(f)).collect::<Result<BTreeSet<String>>>()
            };
            let (before, after) = (equal(0)?, equal(1)?);
            return Ok((!after.is_subset(&before)).then(|| {
                (
                    "inconclusive",
                    "The commands print too much to standard error to compare it. Send less of it there, or to a file."
                        .into(),
                )
            }));
        };
        let texts: Vec<&str> = before.iter().map(String::as_str).collect();
        let reference = Reference::new(&texts, &w.ignore_lines)?;
        let different = after.iter().map(|text| reference.compare(text)).filter(|v| !v.same).collect::<Vec<_>>();
        let Some(first) = different.first() else { return Ok(None) };
        // A run that differs now and then, on either side, says nothing certain about the edit.
        let certain = reference.stable() && different.len() == after.len();
        let lines =
            first.diff.lines().filter(|l| l.starts_with(['+', '-']) && !l.starts_with("+++") && !l.starts_with("---"));
        let shown = lines.take(3).map(|l| l.chars().take(160).collect::<String>()).collect::<Vec<_>>().join(" · ");
        Ok(Some(if certain {
            ("rejected", format!("candidate standard error differs from original ({shown})"))
        } else {
            (
                "inconclusive",
                format!(
                    "Standard error differs from the original in some runs ({shown}). Make it repeatable, or list the lines that vary in ignore_lines in fast.toml."
                ),
            )
        }))
    }
}

impl Drop for Aside {
    fn drop(&mut self) {
        for side in &self.sides {
            let _ = fa_sys::fs::remove_dir_all(&side.temp);
        }
    }
}

/// Whether the candidate moved work past the end of the command: a real part of the time it saves, and
/// more than the few milliseconds a process takes to close down.
fn outlives(original: &[f64], candidate: &[f64], saved: f64) -> bool {
    let endless = |runs: &[f64]| runs.iter().any(|s| s.is_infinite());
    if endless(original) || original.is_empty() || candidate.is_empty() {
        return false;
    }
    let extra = fa_stats::median(candidate) - fa_stats::median(original);
    endless(candidate) || extra > (saved / 10.0).max(0.010)
}

fn mentions(file: &Path, name: &str) -> bool {
    fs::read(file).is_ok_and(|bytes| bytes.windows(name.len()).any(|part| part == name.as_bytes()))
}

#[expect(clippy::expect_used, reason = "the patterns are fixed text in this file, and a test uses each one")]
fn re(pattern: &str) -> Regex {
    Regex::new(pattern).expect("a valid pattern")
}

/// Text with what must differ between two copies of a program taken out: the folder each copy lives
/// in, line numbers in source files, and how long something took.
fn placeless(text: &str, folders: &[(&Path, &str)]) -> String {
    static PLACE: LazyLock<Regex> = LazyLock::new(|| re(r"(\.[A-Za-z]{1,5}):\d+(:\d+)?"));
    static LINE: LazyLock<Regex> = LazyLock::new(|| re(r#"(", line )\d+"#));
    static TOOK: LazyLock<Regex> =
        LazyLock::new(|| re(r"\b\d+(?:\.\d+)?(?:e-?\d+)?\s?(?:ns|us|µs|ms|s|secs?|seconds?|minutes?)\b"));
    let mut text = text.to_string();
    for (folder, name) in folders {
        let native = folder.to_string_lossy();
        let native = native.strip_prefix(r"\\?\").unwrap_or(&native);
        for form in [native.replace('\\', r"\\"), native.to_string(), native.replace('\\', "/")] {
            if !form.is_empty() {
                text = text.replace(&form, name);
            }
        }
    }
    let text = PLACE.replace_all(&text, "$1:#");
    let text = LINE.replace_all(&text, "$1#");
    TOOK.replace_all(&text, "#").into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(dir: &Path) -> Request {
        serde_json::from_value(json!({"op":"verify","base":dir.join("base"),"candidate":dir.join("proof"),"state":dir}))
            .expect("a request")
    }

    fn workload() -> Workload {
        Workload::new("w", fa_core::config::Cmd::Argv(vec!["app".into()]))
    }

    /// Both sides ran three times and printed these texts to standard error.
    fn after_runs(dir: &Path, before: [&str; 3], after: [&str; 3]) -> Aside {
        let mut aside = Aside::new(&request(dir));
        for (side, texts) in [before, after].into_iter().enumerate() {
            for (i, text) in texts.into_iter().enumerate() {
                let file = dir.join(format!("{side}-{i}.txt"));
                fs::write(&file, text).unwrap();
                aside.sides[side].stderr.push(file);
            }
        }
        aside
    }

    fn verdict(before: [&str; 3], after: [&str; 3]) -> Option<&'static str> {
        let dir = tempfile::tempdir().unwrap();
        let aside = after_runs(dir.path(), before, after);
        aside.objection(&request(dir.path()), &workload(), 1.0).unwrap().map(|(status, _)| status)
    }

    #[test]
    fn a_warning_added_or_dropped_is_a_change_and_a_timing_is_not() {
        assert_eq!(verdict(["skipped 3 rows\n"; 3], ["skipped 3 rows\n"; 3]), None);
        assert_eq!(verdict(["skipped 3 rows\n"; 3], [""; 3]), Some("rejected"));
        assert_eq!(verdict([""; 3], ["oops\n"; 3]), Some("rejected"));
        assert_eq!(verdict(["skipped 3 rows\n"; 3], ["skipped 4 rows\n"; 3]), Some("rejected"));
        // a faster run took less time, also when every run of the original took the same
        assert_eq!(verdict(["done in 0.3s\n"; 3], ["done in 0.1s\n", "done in 98 ms\n", "done in 0.1s\n"]), None);
        // a process id differs in every run of the original too
        let pid = ["(node:10) Warning: old\n", "(node:22) Warning: old\n", "(node:31) Warning: old\n"];
        assert_eq!(verdict(pid, ["(node:57) Warning: old\n"; 3]), None);
        assert_eq!(verdict(pid, [""; 3]), Some("inconclusive"));
        // now and then is not a certain difference
        assert_eq!(verdict([""; 3], ["", "retrying\n", ""]), Some("inconclusive"));
    }

    #[test]
    fn a_moved_line_or_another_folder_is_the_same_message() {
        let dir = Path::new(if cfg!(windows) { r"C:\x\control-1" } else { "/x/control-1" });
        let sep = std::path::MAIN_SEPARATOR;
        let text = format!(
            "{}{sep}lib.py:12: UserWarning: old\n  File \"{}{sep}lib.py\", line 9, in f\n",
            dir.display(),
            dir.display()
        );
        let got = placeless(&text, &[(dir, "<tree>")]);
        assert_eq!(got, format!("<tree>{sep}lib.py:#: UserWarning: old\n  File \"<tree>{sep}lib.py\", line #, in f\n"));
    }

    #[test]
    fn only_what_the_original_never_does_counts() {
        let dir = tempfile::tempdir().unwrap();
        let r = request(dir.path());
        let say = |aside: &Aside| aside.objection(&r, &workload(), 1.0).unwrap().map(|(status, _)| status);
        let mut aside = after_runs(dir.path(), [""; 3], [""; 3]);
        assert_eq!(say(&aside), None);
        aside.sides[1].kept.insert(".cache/answers".into());
        assert_eq!(say(&aside), Some("inconclusive"));
        aside.sides[0].kept.insert(".cache/answers".into());
        assert_eq!(say(&aside), None);
        aside.sides[0].outlived = vec![0.004; 3];
        aside.sides[1].outlived = vec![0.005, f64::INFINITY, 0.004];
        assert_eq!(say(&aside), Some("inconclusive"));
        aside.sides[0].outlived[0] = f64::INFINITY;
        assert_eq!(say(&aside), None);
    }

    #[test]
    fn work_that_ends_soon_after_the_command_counts_against_the_time_saved() {
        let quick = [0.003, 0.005, 0.004];
        assert!(!outlives(&quick, &[0.004, 0.012, 0.006], 0.1), "a process that closes down");
        assert!(outlives(&quick, &[0.070, 0.075, 0.068], 0.1), "most of the saved time was only moved");
        assert!(!outlives(&quick, &[0.070, 0.075, 0.068], 2.0), "a small part of a large gain");
    }
}
