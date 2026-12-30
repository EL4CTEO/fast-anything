//! The contract of fast-anything v2.
//!
//! Every other crate builds on the types here and talks to its neighbours only through them, so a
//! change in this crate is a change to the whole system. The flow they describe:
//!
//! 1. **measure**: a [`config::Workload`] runs under a language probe and becomes a
//!    [`profile::Profile`] (where time, I/O and memory went).
//! 2. **map**: the repository is indexed into a [`graph::Graph`] (symbols, calls, imports, effects).
//! 3. **find**: detectors read both and emit [`finding::Finding`]s, each with an honest estimate and
//!    the [`finding::PlayKind`]s (cures) that could fix it.
//! 4. **fix**: a [`task::Task`] gives one or more agents an isolated copy of the project and a brief;
//!    every [`task::Attempt`] is an ordinary git diff against the base commit.
//! 5. **prove**: the referee compares the base tree and the candidate tree (checks, replay of
//!    recorded calls, generated cases, interleaved timing) and writes a [`proof::Proof`].
//! 6. **deliver / guard**: the kept diff becomes a branch with its proof; budgets keep it fast.
//!
//! Rule of the house: everything is a diff between two trees, judged by one referee. No cure
//! installs itself by patching files behind the user's back.

pub mod capture;
pub mod config;
pub mod fault;
pub mod finding;
pub mod graph;
pub mod lang;
pub mod paths;
pub mod profile;
pub mod progress;
pub mod project;
pub mod proof;
pub mod protocol;
pub mod runtime;
pub mod task;
pub mod traits;
pub mod units;
pub mod wire;

pub use anyhow::{Context, Error, Result, anyhow, bail, ensure};
pub use config::{Cmd, Config, Workload};
pub use fault::{Exit, Fault};
pub use finding::{Finding, PlayKind};
pub use graph::{Graph, SymbolRef};
pub use lang::Language;
pub use paths::Layout;
pub use profile::Profile;
pub use progress::{NoProgress, Progress, ProgressEvent};
pub use project::{LangSetup, Project};
pub use proof::{Proof, Verdict};
pub use task::{Attempt, Task};
pub use units::{ByteSize, Fraction, Seconds};

/// Milliseconds since the Unix epoch.
pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

/// FNV-1a, 64 bit: stable across platforms and Rust versions, for ids and cache keys (not security).
pub fn fnv64(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in bytes {
        h = (h ^ u64::from(*b)).wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

/// Ten hex characters of [`fnv64`]: short enough to type, long enough for one project.
pub fn short_hash(text: &str) -> String {
    format!("{:016x}", fnv64(text.as_bytes()))[..10].to_string()
}

/// A path as the store and every report write it: forward slashes, no leading `./`.
pub fn norm_path(path: &str) -> String {
    let p = path.replace('\\', "/");
    p.strip_prefix("./").unwrap_or(&p).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hashes_are_stable() {
        assert_eq!(fnv64(b""), 0xcbf2_9ce4_8422_2325);
        assert_eq!(short_hash("a").len(), 10);
        assert_eq!(short_hash("a"), short_hash("a"));
        assert_ne!(short_hash("a"), short_hash("b"));
    }

    #[test]
    fn paths_are_normalised() {
        assert_eq!(norm_path(".\\src\\app.py"), ".\\src\\app.py".replace('\\', "/").trim_start_matches("./"));
        assert_eq!(norm_path("./a/b.ts"), "a/b.ts");
        assert_eq!(norm_path("a\\b.ts"), "a/b.ts");
    }
}
