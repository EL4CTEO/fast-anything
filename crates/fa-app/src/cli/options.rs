//! Every option there is, in one table. The command line, its help, the checks and the tools for agents are
//! all made from it.

use anyhow::{Context as _, Result, bail, ensure};
use serde_json::{Map, Value, json};

use crate::check::limits;

/// What an option takes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Kind {
    Flag,
    Text,
    /// A saved run, or several joined with commas.
    Ids,
    /// A program and its arguments. As JSON on the command line.
    Command,
    Whole(u64, u64),
    /// A fraction. A percentage on the command line, below 100 when the limit holds.
    Percent {
        below_all: bool,
    },
    Choice(&'static [&'static str]),
    Sizes,
    /// A duration on the command line, in seconds for agents.
    Budget,
    /// `500ms`, `2s`
    Time,
    /// `512MiB`, `1GB`
    Size,
}

#[derive(Debug)]
pub struct Field {
    /// Its name for agents and in saved runs.
    pub key: &'static str,
    /// Its name on the command line.
    pub flag: &'static str,
    pub kind: Kind,
    /// What stands for the value in the help.
    pub value: &'static str,
    pub about: &'static str,
}

const fn field(key: &'static str, flag: &'static str, kind: Kind, value: &'static str, about: &'static str) -> Field {
    Field { key, flag, kind, value, about }
}

pub const GOALS: &[&str] = &["speed", "memory", "cpu", "gpu", "vram"];

#[rustfmt::skip]
pub const FIELDS: &[Field] = &[
    field("argv", "", Kind::Command, "", "Command, without a shell: [\"node\",\"bench.mjs\"]."),
    field("session", "session", Kind::Ids, "ID", "Saved run (default: the latest)."),
    field("before", "", Kind::Ids, "BEFORE", "Earlier saved run. Commas add up several."),
    field("after", "", Kind::Ids, "AFTER", "Later saved run. Commas add up several."),
    field("force", "force", Kind::Flag, "", "Compare runs of two different commands anyway."),
    field("script", "script", Kind::Text, "NAME", "Run a script of package.json."),
    field("workspace", "workspace", Kind::Text, "PATH", "The package or folder that holds the script."),
    field("workload", "workload", Kind::Text, "NAME", "Run a command saved in fast.toml."),
    field("noInfer", "no-infer", Kind::Flag, "", "Do not look for a build, type check or test."),
    field("test", "test", Kind::Command, "JSON", "Test command."),
    field("build", "build", Kind::Command, "JSON", "Build command to run first."),
    field("scenario", "scenario", Kind::Text, "FILE", "Measure a local HTTP service, usually fast-service.json."),
    field("resources", "resources", Kind::Flag, "", "Also measure memory, CPU, disk and GPU over several runs."),
    field("memory", "memory", Kind::Flag, "", "Also find the functions that allocate the most memory."),
    field("quick", "quick", Kind::Flag, "", "Skip counting calls (Python, JavaScript, TypeScript)."),
    field("whole", "whole", Kind::Flag, "", "Time the whole command only."),
    field("sizes", "sizes", Kind::Sizes, "N,N,N", "Repeat with 3 to 8 input sizes and see what grows fastest. Write {n} in the command."),
    field("leaks", "leaks", Kind::Flag, "", "Repeat the same work and check whether memory keeps growing."),
    field("focus", "focus", Kind::Text, "PATH::NAME", "A function, or the number of a problem. With leaks: the function to repeat."),
    field("inputs", "inputs", Kind::Text, "FILE", "With leaks: JSON file with lists of arguments."),
    field("resident", "resident", Kind::Flag, "", "With leaks and a scenario: the memory of the server process."),
    field("timeout", "timeout", Kind::Whole(1, 3600), "SECONDS", "Most seconds for one run."),
    field("profileCommand", "profile-command", Kind::Command, "JSON", "Use your own profiler."),
    field("base", "base", Kind::Text, "REVISION", "The earlier version, as a Git revision."),
    field("head", "head", Kind::Text, "REVISION", "The later version (default: the files as they are now)."),
    field("findCommit", "find-commit", Kind::Flag, "", "Search the history between base and now for the commit that slowed it."),
    field("steps", "steps", Kind::Whole(1, 32), "N", "Most versions to measure in the search."),
    field("goal", "goal", Kind::Choice(GOALS), "WHAT", "What has to improve: speed, memory, cpu, gpu or vram (default: speed)."),
    field("gain", "gain", Kind::Percent { below_all: true }, "PERCENT", "Smallest gain that counts."),
    field("slowdown", "max-slowdown", Kind::Percent { below_all: false }, "PERCENT", "Allowed slowdown."),
    field("growth", "max-growth", Kind::Percent { below_all: false }, "PERCENT", "Allowed growth of the resource in goal."),
    field("runs", "runs", Kind::Whole(3, 100), "N", "Runs to time, from 3 to 100."),
    field("budget", "budget", Kind::Budget, "TIME", "Stop after this long, such as 90s or 10m."),
    field("maxTime", "max-time", Kind::Time, "TIME", "Limit for every run, such as 500ms or 2s."),
    field("maxMemory", "max-memory", Kind::Size, "SIZE", "Peak memory limit, such as 512MiB."),
    field("maxCpu", "max-cpu", Kind::Time, "TIME", "CPU time limit."),
    field("maxGpu", "max-gpu", Kind::Time, "TIME", "GPU time limit."),
    field("maxVram", "max-vram", Kind::Size, "SIZE", "Video memory limit."),
    field("maxRead", "max-read", Kind::Size, "SIZE", "Limit on bytes read."),
    field("maxWrite", "max-write", Kind::Size, "SIZE", "Limit on bytes written."),
    field("plan", "plan", Kind::Text, "[FILE]", "Run the checks listed in fast-checks.json."),
    field("only", "only", Kind::Text, "ID", "With plan: one of them."),
    field("dryRun", "dry-run", Kind::Flag, "", "Show what would run, and run nothing."),
    field("planHash", "plan-hash", Kind::Text, "SHA256", "With plan: refuse to run if the file changed."),
    field("noise", "noise", Kind::Flag, "", "Measure how small a change can be seen on this computer."),
    field("noiseRounds", "rounds", Kind::Whole(8, 40), "N", "With noise: how many rounds, from 8 to 40."),
    field("all", "all", Kind::Flag, "", "One page with every saved run."),
    field("profile", "profile", Kind::Choice(&["folded", "speedscope"]), "FORMAT", "Also export the stacks: folded or speedscope."),
    field("language", "", Kind::Text, "NAME", "One language."),
];

pub const WORKLOAD: &[&str] = &["argv", "script", "workspace", "workload", "noInfer"];
pub const LIMITS: &[&str] = &["maxTime", "maxMemory", "maxCpu", "maxGpu", "maxVram", "maxRead", "maxWrite"];
pub const PLAN: &[&str] = &["plan", "only", "dryRun", "planHash"];

pub fn find(key: &str) -> Option<&'static Field> {
    FIELDS.iter().find(|field| field.key == key)
}

pub fn by_flag(flag: &str) -> Option<&'static Field> {
    FIELDS.iter().find(|field| !field.flag.is_empty() && field.flag == flag)
}

impl Field {
    /// The option as a person types it.
    pub fn typed(&self) -> String {
        match (self.key, self.flag) {
            ("argv", _) => "a command after --".into(),
            (_, "") => self.value.to_string(),
            (_, flag) => format!("--{flag}"),
        }
    }

    /// What it takes, to finish "must be ..." and "needs ...".
    pub fn takes(&self) -> String {
        match self.kind {
            Kind::Flag => "no value".into(),
            Kind::Text => "a value".into(),
            Kind::Ids => "a run as history lists it, or several joined with commas".into(),
            Kind::Command => r#"a program and its arguments as JSON, such as '["npm","test"]'"#.into(),
            Kind::Whole(from, to) => format!("a whole number from {from} to {to}"),
            Kind::Percent { below_all: true } => "a percentage from 0 to under 100, such as 5".into(),
            Kind::Percent { .. } => "a percentage such as 5".into(),
            Kind::Choice(words) => {
                let (last, rest) = words.split_last().unwrap_or((&"", &[]));
                format!("{} or {last}", rest.join(", "))
            }
            Kind::Sizes => "3 to 8 different whole numbers joined with commas, such as 2000,4000,8000".into(),
            Kind::Budget => "a duration from 1 second to 24 hours, such as 90s, 5m or 1h".into(),
            Kind::Time => "an amount of time with its unit, such as 250ms or 1.5s".into(),
            Kind::Size => "an amount with its unit, such as 512MiB or 1GB (B for exact bytes)".into(),
        }
    }

    /// Reads what a person typed.
    pub fn parse(&self, text: &str) -> Result<Value> {
        let value = match self.kind {
            Kind::Flag => bail!("{} takes no value.", self.typed()),
            Kind::Whole(..) => text.parse::<u64>().ok().map(Value::from),
            Kind::Command => serde_json::from_str(text).ok(),
            Kind::Percent { .. } => percent(text).map(Value::from),
            // PowerShell hands `--sizes 100,200,400` over with spaces in it.
            Kind::Sizes => text
                .split([',', ' '])
                .filter(|part| !part.is_empty())
                .map(|part| part.parse::<u64>().ok())
                .collect::<Option<Vec<_>>>()
                .map(Value::from),
            Kind::Budget => {
                let (digits, factor) = match text.strip_suffix(['s', 'm', 'h']) {
                    Some(rest) if text.ends_with('m') => (rest, 60),
                    Some(rest) if text.ends_with('h') => (rest, 3600),
                    Some(rest) => (rest, 1),
                    None => (text, 1),
                };
                digits.parse::<u64>().ok().and_then(|n| n.checked_mul(factor)).map(Value::from)
            }
            Kind::Ids => {
                let ids: Vec<&str> = text.split([',', ' ']).filter(|id| !id.is_empty()).collect();
                Some(ids.join(",").into())
            }
            _ => Some(text.into()),
        };
        self.check(value.with_context(|| self.refusal())?)
    }

    fn refusal(&self) -> String {
        format!("{} must be {}.", self.typed(), self.takes())
    }

    /// The value itself when this option can have it.
    pub fn check(&self, value: Value) -> Result<Value> {
        let text = value.as_str().map(str::trim).unwrap_or_default();
        let good = match self.kind {
            Kind::Flag => value.is_boolean(),
            Kind::Text => !text.is_empty(),
            Kind::Ids => !text.is_empty() && text.split(',').all(crate::store::vault::is_id),
            Kind::Command => {
                value.as_array().is_some_and(|words| !words.is_empty() && words.iter().all(Value::is_string))
            }
            Kind::Whole(from, to) => value.as_u64().is_some_and(|n| (from..=to).contains(&n)),
            Kind::Percent { below_all } => value.as_f64().is_some_and(|n| n >= 0.0 && (!below_all || n < 1.0)),
            Kind::Choice(words) => words.contains(&text),
            Kind::Sizes => value.as_array().is_some_and(|sizes| {
                (3..=8).contains(&sizes.len())
                    && sizes.iter().all(|size| size.as_u64().is_some_and(|n| (1..1 << 53).contains(&n)))
            }),
            Kind::Budget => value.as_u64().is_some_and(|n| (1..=86400).contains(&n)),
            Kind::Time | Kind::Size => limits::amount(self.kind, text).is_some(),
        };
        ensure!(good, "{}", self.refusal());
        Ok(value)
    }

    /// The same as a JSON schema, kept short: what is out of range gets a clear refusal from `check`.
    pub fn schema(&self) -> Value {
        let mut schema = match self.kind {
            Kind::Flag => json!({"type": "boolean"}),
            Kind::Text | Kind::Ids | Kind::Time | Kind::Size => json!({"type": "string"}),
            Kind::Command => json!({"type": "array", "items": {"type": "string"}}),
            Kind::Whole(..) | Kind::Budget => json!({"type": "integer"}),
            Kind::Percent { .. } => json!({"type": "number"}),
            Kind::Choice(words) => json!({"type": "string", "enum": words}),
            Kind::Sizes => json!({"type": "array", "items": {"type": "integer"}}),
        };
        schema["description"] = match self.kind {
            Kind::Percent { .. } => format!("{} 0.05 is 5%.", self.about).into(),
            Kind::Budget => "Most seconds to spend.".into(),
            _ => self.about.into(),
        };
        schema
    }
}

/// `5`, `5%` or `1.1` as a fraction, rounded once: 1.1 gives the very number an agent sends as 0.011.
fn percent(text: &str) -> Option<f64> {
    let digits = text.strip_suffix('%').unwrap_or(text);
    let plain = digits.bytes().all(|b| b.is_ascii_digit() || b == b'.') && digits.bytes().any(|b| b.is_ascii_digit());
    plain.then(|| format!("{digits}e-2").parse::<f64>().ok()).flatten().filter(|n| n.is_finite())
}

/// The options of one request, by their keys.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Options(pub Map<String, Value>);

impl Options {
    /// Checks a request, whoever made it. A switch that is off is the same as none.
    pub fn read(values: Map<String, Value>) -> Result<Options> {
        let mut read = Map::new();
        for (key, value) in values {
            let field = find(&key).with_context(|| format!("Unknown option {key}."))?;
            if !value.is_null() && value != Value::Bool(false) {
                read.insert(key, field.check(value)?);
            }
        }
        Ok(Options(read))
    }

    pub fn has(&self, key: &str) -> bool {
        debug_assert!(find(key).is_some(), "{key}");
        self.0.contains_key(key)
    }

    pub fn any(&self, keys: &[&str]) -> bool {
        keys.iter().any(|key| self.has(key))
    }

    /// The first option that is none of `keys`.
    pub fn beyond(&self, keys: &[&str]) -> Option<&'static Field> {
        self.0.keys().find(|key| !keys.contains(&key.as_str())).and_then(|key| find(key))
    }

    pub fn text(&self, key: &str) -> Option<&str> {
        debug_assert!(find(key).is_some(), "{key}");
        self.0.get(key).and_then(Value::as_str)
    }

    pub fn number(&self, key: &str) -> Option<f64> {
        debug_assert!(find(key).is_some(), "{key}");
        self.0.get(key).and_then(Value::as_f64)
    }

    pub fn whole(&self, key: &str) -> Option<u64> {
        debug_assert!(find(key).is_some(), "{key}");
        self.0.get(key).and_then(Value::as_u64)
    }

    pub fn words(&self, key: &str) -> Vec<String> {
        debug_assert!(find(key).is_some(), "{key}");
        let words = self.0.get(key).and_then(Value::as_array);
        words.into_iter().flatten().filter_map(|word| Some(word.as_str()?.to_string())).collect()
    }

    pub fn set(&mut self, key: &str, value: impl Into<Value>) {
        debug_assert!(find(key).is_some(), "{key}");
        self.0.insert(key.into(), value.into());
    }

    pub fn with(mut self, key: &str, value: impl Into<Value>) -> Options {
        self.set(key, value);
        self
    }

    pub fn without(&self, keys: &[&str]) -> Options {
        Options(
            self.0
                .iter()
                .filter(|(key, _)| !keys.contains(&key.as_str()))
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
        )
    }

    pub fn only(&self, keys: &[&str]) -> Options {
        Options(
            self.0
                .iter()
                .filter(|(key, _)| keys.contains(&key.as_str()))
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
        )
    }

    /// The same as arguments of the command line, ready to paste.
    pub fn arguments(&self, command: &str) -> Vec<String> {
        let mut first = Vec::new();
        let mut args = Vec::new();
        for (key, value) in &self.0 {
            let Some(field) = find(key) else { continue };
            let text = match (field.kind, value) {
                (_, Value::String(text)) => text.clone(),
                (Kind::Percent { .. }, value) => {
                    let percent = value.as_f64().unwrap_or_default() * 100.0;
                    // 0.07 * 100 is 7.000000000000001.
                    format!("{}", (percent * 1e9).round() / 1e9)
                }
                (Kind::Sizes, Value::Array(sizes)) => sizes.iter().map(Value::to_string).collect::<Vec<_>>().join(","),
                (_, value) => value.to_string(),
            };
            match key.as_str() {
                "argv" => {}
                "focus" if command == "explain" => first.push(text),
                "before" | "after" | "language" => first.push(text),
                _ if field.kind == Kind::Flag => args.push(format!("--{}", field.flag)),
                // A value that starts with a dash would be read as the next option.
                _ if text.starts_with('-') => args.push(format!("--{}={text}", field.flag)),
                _ => args.extend([format!("--{}", field.flag), text]),
            }
        }
        first.extend(args);
        if self.has("argv") {
            first.push("--".into());
            first.extend(self.words("argv"));
        }
        first
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn parse(flag: &str, text: &str) -> Result<Value> {
        by_flag(flag).unwrap().parse(text)
    }

    #[test]
    fn names_are_unique_and_every_text_is_a_sentence() {
        for (at, field) in FIELDS.iter().enumerate() {
            let rest = &FIELDS[at + 1..];
            assert!(
                rest.iter().all(|other| other.key != field.key && (field.flag.is_empty() || other.flag != field.flag))
            );
            assert!(field.about.ends_with('.'), "{}", field.key);
        }
    }

    #[test]
    fn values_are_read_as_people_type_them() {
        for (flag, text, value) in [
            ("gain", "1.1", json!(0.011)),
            ("gain", "5%", json!(0.05)),
            ("budget", "90", json!(90)),
            ("budget", "10m", json!(600)),
            ("budget", "1h", json!(3600)),
            ("sizes", "100, 200,400", json!([100, 200, 400])),
            ("test", r#"["npm","test"]"#, json!(["npm", "test"])),
            ("runs", "7", json!(7)),
            ("max-memory", "512MiB", json!("512MiB")),
            ("goal", "memory", json!("memory")),
        ] {
            assert_eq!(parse(flag, text).unwrap(), value, "--{flag} {text}");
        }
    }

    #[test]
    fn a_refusal_says_what_to_type() {
        for (flag, text, says) in [
            ("runs", "2", "--runs must be a whole number from 3 to 100."),
            ("runs", "x", "--runs must be a whole number from 3 to 100."),
            ("gain", "100", "--gain must be a percentage from 0 to under 100, such as 5."),
            ("goal", "size", "--goal must be speed, memory, cpu, gpu or vram."),
            (
                "max-memory",
                "512",
                "--max-memory must be an amount with its unit, such as 512MiB or 1GB (B for exact bytes).",
            ),
            ("budget", "0s", "--budget must be a duration from 1 second to 24 hours, such as 90s, 5m or 1h."),
        ] {
            assert_eq!(parse(flag, text).unwrap_err().to_string(), says);
        }
    }

    #[test]
    fn options_go_back_to_the_command_line() {
        let values =
            json!({"gain": 0.07, "session": "ab-1", "quick": true, "noise": false, "argv": ["node", "a b.js"]});
        let options = Options::read(values.as_object().unwrap().clone()).unwrap();
        let args = options.arguments("check");
        assert_eq!(args, ["--gain", "7", "--quick", "--session", "ab-1", "--", "node", "a b.js"]);
        assert!(Options::read(json!({"nope": 1}).as_object().unwrap().clone()).is_err());
    }
}
