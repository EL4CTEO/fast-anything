//! The call stacks of a sampled run in short: which function of the project called which, and the library
//! that worked for it. The rows of a profile only say how long each function took.

use std::collections::{BTreeMap, HashMap};

use serde_json::{Value, json};

use crate::hotspot::Hotspot;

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
    stacks: BTreeMap<Vec<usize>, u64>,
}

impl Called {
    /// `stacks` hold the innermost frame first. `own` finds the function of the project a frame stands
    /// for, by its place in `functions`, and `library` the name of what else it belongs to. Between two
    /// functions of the project the first and the last frame are kept: the call that was made, and what
    /// it ended in.
    pub fn new<'a>(
        stacks: impl Iterator<Item = (f64, Vec<&'a str>)>,
        functions: &[Hotspot],
        own: impl Fn(&str) -> Option<usize>,
        library: impl Fn(&str) -> Option<String>,
    ) -> Called {
        let mut called = Called::default();
        let mut known: HashMap<&'a str, (usize, bool)> = HashMap::new();
        // Two frames can stand for one function: a method and a closure in it.
        let mut rows: HashMap<usize, usize> = HashMap::new();
        for (seconds, frames) in stacks {
            let mut path: Vec<(usize, bool)> = Vec::new();
            for name in frames.into_iter().rev() {
                let frame = *known.entry(name).or_insert_with(|| {
                    let Some((row, f)) = own(name).and_then(|at| Some((at, functions.get(at)?))) else {
                        called.frames.push(match library(name) {
                            Some(library) => json!({"name": name, "library": library}),
                            None => json!({"name": name}),
                        });
                        return (called.frames.len() - 1, false);
                    };
                    let at = *rows.entry(row).or_insert_with(|| {
                        let own = if f.qualname.is_empty() { &f.name } else { &f.qualname };
                        called.frames.push(json!({"name": own, "file": f.file, "line": f.line}));
                        called.frames.len() - 1
                    });
                    (at, true)
                });
                let outside = path.iter().rev().take_while(|(_, own)| !own).count();
                if !frame.1 && outside == 2 {
                    path.pop();
                }
                if path.last() != Some(&frame) {
                    path.push(frame);
                }
            }
            let micros = (seconds * 1e6).round() as u64;
            *called.stacks.entry(path.into_iter().map(|(at, _)| at).collect()).or_default() += micros;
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
        let mut stacks: Vec<(&Vec<usize>, u64)> = self.stacks.iter().map(|(path, micros)| (path, *micros)).collect();
        stacks.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
        stacks.truncate(STACKS);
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
    }
}
