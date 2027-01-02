//! The call stacks of a sampled run in short: which function of the project called which, and the library
//! that worked for it. The rows of a profile only say how long each function took.

use serde_json::{Value, json};

use crate::hotspot::Hotspot;
use crate::util::FastMap;

/// The most stacks told. The rest are the lightest ones.
const STACKS: usize = 6000;

/// Where the time went that no function of the program used.
pub const COLLECTOR: &str = "(garbage collector)";
pub const IDLE: &str = "(idle)";

#[derive(Debug, Default)]
pub struct Called {
    /// Seconds represented by one CPU sample, when the profiler can establish it.
    pub(crate) interval: Option<f64>,
    frames: Vec<Value>,
    /// The frames of a stack by number, outermost first, and the microseconds it stands for.
    stacks: FastMap<Vec<usize>, u64>,
}

impl Called {
    /// `stacks` hold the innermost frame first. `own` finds the function of the project a frame stands
    /// for, by its place in `functions`, and `library` the name of what else it belongs to. Between two
    /// functions of the project the first and the last frame are kept: the call that was made, and what
    /// it ended in.
    #[allow(dead_code)]
    pub fn new<'a>(
        stacks: impl Iterator<Item = (f64, Vec<&'a str>)>,
        functions: &[Hotspot],
        own: impl Fn(&str) -> Option<usize>,
        library: impl Fn(&str) -> Option<String>,
    ) -> Called {
        Called::from_iter(stacks, functions, own, library)
    }

    pub(crate) fn from_iter<'a, I>(
        stacks: impl Iterator<Item = (f64, I)>,
        functions: &[Hotspot],
        own: impl Fn(&str) -> Option<usize>,
        library: impl Fn(&str) -> Option<String>,
    ) -> Called
    where
        I: IntoIterator<Item = &'a str>,
        I::IntoIter: DoubleEndedIterator,
    {
        let (lower, _) = stacks.size_hint();
        let mut called = Called {
            stacks: FastMap::with_capacity_and_hasher(lower.min(4096), Default::default()),
            ..Called::default()
        };
        let mut known: FastMap<&'a str, (usize, bool)> = FastMap::default();
        // Two frames can stand for one function: a method and a closure in it.
        let mut rows: FastMap<usize, usize> = FastMap::default();
        let mut path: Vec<usize> = Vec::with_capacity(32);
        for (seconds, frames) in stacks {
            path.clear();
            let mut outside = 0usize;
            let mut last: Option<(usize, bool)> = None;
            for name in frames.into_iter().rev() {
                let frame = if let Some(&frame) = known.get(name) {
                    frame
                } else {
                    let entry = if let Some((row, f)) = own(name).and_then(|at| Some((at, functions.get(at)?))) {
                        let at = if let Some(&at) = rows.get(&row) {
                            at
                        } else {
                            let own = if f.qualname.is_empty() { &f.name } else { &f.qualname };
                            called.frames.push(json!({"name": own, "file": f.file, "line": f.line}));
                            let at = called.frames.len() - 1;
                            rows.insert(row, at);
                            at
                        };
                        (at, true)
                    } else {
                        called.frames.push(match library(name) {
                            Some(library) => json!({"name": name, "library": library}),
                            None => json!({"name": name}),
                        });
                        (called.frames.len() - 1, false)
                    };
                    known.insert(name, entry);
                    entry
                };
                if !frame.1 && outside == 2 {
                    path.pop();
                    outside = 1;
                    last = path.last().map(|&at| (at, false));
                }
                if last != Some(frame) {
                    path.push(frame.0);
                    last = Some(frame);
                    outside = if frame.1 { 0 } else { outside + 1 };
                }
            }
            let micros = (seconds * 1e6).round() as u64;
            if let Some(total) = called.stacks.get_mut(&path) {
                *total += micros;
            } else {
                called.stacks.insert(path.clone(), micros);
            }
        }
        called
    }

    /// Time no sample covers, under a name of its own.
    pub fn add(&mut self, name: &str, seconds: f64) {
        if seconds > 0.0 {
            self.frames.push(json!({"name": name}));
            *self.stacks.entry(vec![self.frames.len() - 1]).or_default() += (seconds * 1e6).round() as u64;
        }
    }

    pub fn json(&self) -> Value {
        let cmp = |a: &(&Vec<usize>, u64), b: &(&Vec<usize>, u64)| b.1.cmp(&a.1).then(a.0.cmp(b.0));
        let mut stacks: Vec<(&Vec<usize>, u64)> = self.stacks.iter().map(|(path, micros)| (path, *micros)).collect();
        if stacks.len() > STACKS {
            stacks.select_nth_unstable_by(STACKS, cmp);
            stacks.truncate(STACKS);
        }
        stacks.sort_by(cmp);
        json!({"frames": self.frames, "stacks": stacks})
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stack_keeps_the_project_and_the_ends_of_the_rest() {
        let functions = [Hotspot { name: "main".into(), file: "a.go".into(), line: 3, ..Hotspot::default() }];
        let stacks = [
            (
                0.5,
                vec![
                    "memmove",
                    "re.step",
                    "re.run",
                    "re.Match",
                    "main.main.func1",
                    "main.main",
                    "rt.start",
                    "rt.main",
                    "rt.goexit",
                ],
            ),
            (0.25, vec!["memmove", "re.step", "re.Match", "main.main", "rt.start", "rt.main", "rt.goexit"]),
        ];
        let own = |name: &str| name.starts_with("main.").then_some(0);
        let mut called =
            Called::new(stacks.into_iter(), &functions, own, |name| name.starts_with("re.").then(|| "re".to_owned()));
        called.add(IDLE, 0.25);
        called.add(IDLE, -1.0);
        let got = called.json();
        let names = |at: usize| -> Vec<&str> {
            let path = got["stacks"][at][0].as_array().unwrap();
            path.iter().map(|i| got["frames"][i.as_u64().unwrap() as usize]["name"].as_str().unwrap()).collect()
        };
        assert_eq!(got["stacks"].as_array().unwrap().len(), 2);
        assert_eq!(
            (names(0), &got["stacks"][0][1]),
            (vec!["rt.goexit", "rt.start", "main", "re.Match", "memmove"], &json!(750_000))
        );
        assert_eq!((names(1), &got["stacks"][1][1]), (vec!["(idle)"], &json!(250_000)));
        let frame = |name: &str| got["frames"].as_array().unwrap().iter().find(|f| f["name"] == name).unwrap().clone();
        assert_eq!(frame("main"), json!({"name": "main", "file": "a.go", "line": 3}));
        assert_eq!(frame("re.Match")["library"], "re");

        // Collapsing 3 outside frames where first and third share the same frame index must deduplicate.
        let dup =
            Called::new([(0.5, vec!["re.a", "re.b", "re.a"])].into_iter(), &[], |_| None, |_| Some("re".to_owned()));
        assert_eq!(dup.json()["stacks"], json!([[[0], 500_000]]));
    }

    #[test]
    fn json_truncates_past_stack_limit_with_exact_tie_breaking() {
        let total_unique = STACKS + 500;
        let names: Vec<String> = (0..total_unique).map(|i| format!("fn_{i}")).collect();
        let functions: Vec<Hotspot> = names
            .iter()
            .enumerate()
            .map(|(i, n)| Hotspot { name: n.clone(), file: "a.go".into(), line: (i + 1) as u32, ..Default::default() })
            .collect();
        let stacks = names.iter().enumerate().map(|(i, n)| {
            // Give all stacks the same weight so tie-breaking by frame path is exercised across the cut.
            let weight = if i < 50 { 0.005 } else { 0.001 };
            (weight, vec![n.as_str()])
        });
        let mut called =
            Called::new(stacks, &functions, |name| name.strip_prefix("fn_").and_then(|s| s.parse().ok()), |_| None);
        let got = called.json();
        let got_stacks = got["stacks"].as_array().unwrap();
        assert_eq!(got_stacks.len(), STACKS);
        // Verify sorted descending by micros, then ascending by frame index.
        for w in got_stacks.windows(2) {
            let (m0, p0) = (w[0][1].as_u64().unwrap(), w[0][0][0].as_u64().unwrap());
            let (m1, p1) = (w[1][1].as_u64().unwrap(), w[1][0][0].as_u64().unwrap());
            assert!(m0 > m1 || (m0 == m1 && p0 < p1), "out of order: ({m0}, {p0}) before ({m1}, {p1})");
        }
        // Sanity-check add() still merges properly.
        called.add(IDLE, 1.0);
        assert_eq!(called.json()["stacks"][0][1], json!(1_000_000));
    }
}
