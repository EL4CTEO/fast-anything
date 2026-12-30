//! The files that run inside Node (the probe, the harness and their helpers), how they are written
//! to disk, and how a process is told to load them.

use anyhow::{Context, Result};
use fa_core::Fault;
use std::path::{Path, PathBuf};

/// Every runtime file, by name. They are embedded so the binary needs nothing next to it.
pub(crate) const FILES: &[(&str, &str)] = &[
    ("probe.cjs", include_str!("../rt/probe.cjs")),
    ("frames.cjs", include_str!("../rt/frames.cjs")),
    ("layout.cjs", include_str!("../rt/layout.cjs")),
    ("wire.cjs", include_str!("../rt/wire.cjs")),
    ("wrap.cjs", include_str!("../rt/wrap.cjs")),
    ("outside.cjs", include_str!("../rt/outside.cjs")),
    ("effects.cjs", include_str!("../rt/effects.cjs")),
    ("pin.cjs", include_str!("../rt/pin.cjs")),
    ("closed.cjs", include_str!("../rt/closed.cjs")),
    ("workers.cjs", include_str!("../rt/workers.cjs")),
    ("workerpreload.cjs", include_str!("../rt/workerpreload.cjs")),
    ("capture.cjs", include_str!("../rt/capture.cjs")),
    ("sandbox.cjs", include_str!("../rt/sandbox.cjs")),
    ("loader.mjs", include_str!("../rt/loader.mjs")),
    ("harness.mjs", include_str!("../rt/harness.mjs")),
    ("compiler-ready.mts", "export const ready: boolean = true;\n"),
    ("compiler-ready.cts", "const ready: boolean = true; module.exports = ready;\n"),
];

/// The oldest Node this adapter supports.
pub(crate) const MIN_NODE_MAJOR: u64 = 20;

#[cfg(test)]
use fa_core::runtime::STAMP_FILE;

/// Compute the embedded fingerprint once, even when many harnesses start.
pub(crate) fn stamp() -> String {
    static STAMP: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
        format!("{}-{:016x}", env!("CARGO_PKG_VERSION"), fa_core::runtime::fingerprint(FILES))
    });
    STAMP.clone()
}

/// Refresh stale scripts once for all the parallel replays in this session.
pub(crate) fn install(dir: &Path) -> Result<()> {
    fa_core::runtime::install(dir, FILES, &stamp()).map_err(|error| {
        anyhow::Error::new(
            Fault::new(
                "runtime-not-written",
                format!("Could not write the Node.js probe files into {}", dir.display()),
            )
            .hint("Check that the folder can be written to and that the disk is not full, then try again."),
        )
        .context(format!("{error:#}"))
    })
}

/// A path as Node wants it inside `NODE_OPTIONS` and in arguments: absolute, forward slashes.
pub(crate) fn node_path(path: &Path) -> String {
    let abs = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let text = abs.to_string_lossy().replace('\\', "/");
    // The `\\?\` prefix that canonical paths carry on Windows becomes `//?/`: Node does not need it.
    text.strip_prefix("//?/").map(str::to_string).unwrap_or(text)
}

/// A value for `NODE_OPTIONS`: double-quoted, with `\` and `"` escaped, as Node reads it.
pub(crate) fn quote_option_value(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for c in value.chars() {
        if c == '"' || c == '\\' {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('"');
    out
}

/// `existing` (the user's own `NODE_OPTIONS`, if any) followed by a `--require` of the probe in `rt_dir`.
/// Merging twice gives the same text.
pub fn merge_node_options(existing: Option<&str>, rt_dir: &Path) -> String {
    let probe = rt_dir.join("probe.cjs");
    let require = format!("--require {}", quote_option_value(&node_path(&probe)));
    match existing.map(str::trim).filter(|e| !e.is_empty()) {
        Some(existing) if existing.contains(&require) => existing.to_string(),
        Some(existing) => format!("{existing} {require}"),
        None => require,
    }
}

/// The `node` that would run the project: the first on `PATH`.
pub(crate) fn find_node() -> Result<PathBuf> {
    which::which("node").map_err(|_| {
        Fault::new("node-not-found", "Node.js was not found on this machine")
            .hint("Install Node.js 20 or newer from https://nodejs.org, then try again")
            .into()
    })
}

/// The version `node` reports, without the leading `v`: `22.11.0`.
pub(crate) fn node_version(node: &Path) -> Result<String> {
    let out = std::process::Command::new(node)
        .arg("--version")
        .output()
        .with_context(|| format!("running {} --version", node.display()))?;
    let text = String::from_utf8_lossy(&out.stdout);
    let version = text.trim().trim_start_matches('v').to_string();
    anyhow::ensure!(!version.is_empty(), "{} --version printed nothing", node.display());
    Ok(version)
}

/// The numbers of a version text: `22.11.0` gives `[22, 11, 0]`.
pub(crate) fn version_parts(version: &str) -> Vec<u64> {
    version
        .split(|c: char| !c.is_ascii_digit())
        .filter(|p| !p.is_empty())
        .take(3)
        .filter_map(|p| p.parse().ok())
        .collect()
}

/// Whether `version` is at least `major.minor`.
pub(crate) fn at_least(version: &str, major: u64, minor: u64) -> bool {
    let parts = version_parts(version);
    let have = (parts.first().copied().unwrap_or(0), parts.get(1).copied().unwrap_or(0));
    have >= (major, minor)
}

/// Whether Node runs TypeScript by itself (type stripping, on by default from 22.18 and 23.6).
pub(crate) fn strips_types(version: &str) -> bool {
    let parts = version_parts(version);
    let major = parts.first().copied().unwrap_or(0);
    let minor = parts.get(1).copied().unwrap_or(0);
    major >= 24 || (major == 23 && minor >= 6) || (major == 22 && minor >= 18)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn options_are_merged_not_replaced() {
        let rt = Path::new("/work/proj/.fast/rt/node");
        let merged = merge_node_options(Some("--max-old-space-size=512"), rt);
        assert!(merged.starts_with("--max-old-space-size=512 --require \""), "{merged}");
        assert!(merged.ends_with("probe.cjs\""), "{merged}");
        assert_eq!(merge_node_options(Some(&merged), rt), merged, "merging twice changes nothing");
        assert!(merge_node_options(None, rt).starts_with("--require "));
        assert!(merge_node_options(Some("  "), rt).starts_with("--require "));
    }

    #[test]
    fn paths_with_spaces_and_quotes_are_quoted_for_node() {
        assert_eq!(quote_option_value("a b/c"), "\"a b/c\"");
        assert_eq!(quote_option_value("a\"b\\c"), "\"a\\\"b\\\\c\"");
        let merged = merge_node_options(None, Path::new("/tmp/my dir/\u{e9}t\u{e9}/rt"));
        assert!(merged.contains("my dir/\u{e9}t\u{e9}/rt/probe.cjs"), "{merged}");
    }

    #[test]
    fn windows_paths_use_forward_slashes() {
        assert_eq!(
            node_path(Path::new("C:\\Users\\me\\.fast\\rt")).replace("//?/", ""),
            node_path(Path::new("C:/Users/me/.fast/rt")).replace("//?/", "")
        );
        assert!(!node_path(Path::new("rel/dir")).contains('\\'));
    }

    #[test]
    fn versions_compare_by_number_not_by_text() {
        assert!(at_least("22.11.0", 20, 0));
        assert!(!at_least("18.20.1", 20, 0));
        assert!(at_least("20.0.0", 20, 0));
        assert!(strips_types("22.18.0") && strips_types("26.14.0") && strips_types("23.6.0"));
        assert!(!strips_types("22.17.9") && !strips_types("23.5.0") && !strips_types("20.11.0"));
        assert_eq!(version_parts("v22.9.1-nightly"), vec![22, 9, 1]);
    }

    #[test]
    fn parallel_replays_refresh_a_stale_runtime_without_losing_files() {
        let dir = tempfile::tempdir().unwrap();
        let rt = dir.path();
        install(rt).unwrap();
        std::fs::write(rt.join(STAMP_FILE), "old").unwrap();
        let gate = std::sync::Barrier::new(8);
        std::thread::scope(|scope| {
            let workers: Vec<_> = (0..8)
                .map(|_| {
                    scope.spawn(|| {
                        gate.wait();
                        install(rt)
                    })
                })
                .collect();
            for worker in workers {
                worker.join().unwrap().unwrap();
            }
        });
        for (name, text) in FILES {
            assert_eq!(std::fs::read_to_string(rt.join(name)).unwrap(), *text, "{name}");
        }
        assert_eq!(std::fs::read_to_string(rt.join(STAMP_FILE)).unwrap(), stamp());
        assert!(std::fs::read_dir(rt).unwrap().all(|f| !f.unwrap().file_name().to_string_lossy().contains(".tmp")));
    }

    #[test]
    fn the_runtime_is_written_once_and_rewritten_when_the_stamp_changes() {
        let dir = tempfile::tempdir().unwrap();
        let rt = dir.path().join("rt").join("node");
        install(&rt).unwrap();
        for (name, text) in FILES {
            assert_eq!(std::fs::read_to_string(rt.join(name)).unwrap(), *text, "{name}");
        }
        // current: left alone (a marker added to a file survives)
        let probe = rt.join("probe.cjs");
        std::fs::write(&probe, "// edited").unwrap();
        install(&rt).unwrap();
        assert_eq!(std::fs::read_to_string(&probe).unwrap(), "// edited");
        // stale stamp: rewritten
        std::fs::write(rt.join(STAMP_FILE), "old").unwrap();
        install(&rt).unwrap();
        assert!(std::fs::read_to_string(&probe).unwrap().contains("fast-anything probe"));
        // a missing file is also repaired
        std::fs::remove_file(rt.join("wire.cjs")).unwrap();
        install(&rt).unwrap();
        assert!(rt.join("wire.cjs").is_file());
    }
}
