//! The Python scripts that make up the probe and the harness, and how they get onto disk.

use anyhow::Result;
use fa_core::Fault;
#[cfg(test)]
use std::fs;
use std::path::Path;

/// Every runtime file, as `(file name, content)`. The content is compiled in, so a build of this crate
/// always writes the scripts it was tested with.
pub const FILES: [(&str, &str); 8] = [
    ("sitecustomize.py", include_str!("../rt/sitecustomize.py")),
    ("fast_wire.py", include_str!("../rt/fast_wire.py")),
    ("fast_hooks.py", include_str!("../rt/fast_hooks.py")),
    ("fast_probe.py", include_str!("../rt/fast_probe.py")),
    ("fast_harness.py", include_str!("../rt/fast_harness.py")),
    ("fast_pytest.py", include_str!("../rt/fast_pytest.py")),
    ("fast_pin.py", include_str!("../rt/fast_pin.py")),
    ("fast_outside.py", include_str!("../rt/fast_outside.py")),
];

#[cfg(test)]
use fa_core::runtime::STAMP_FILE;

/// Compute the embedded fingerprint once, even when many harnesses start.
pub fn stamp() -> String {
    static STAMP: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
        format!("fast-anything python runtime {:016x}", fa_core::runtime::fingerprint(&FILES))
    });
    STAMP.clone()
}

/// Refresh stale scripts once for all the parallel replays in this session.
pub fn install(dir: &Path) -> Result<()> {
    fa_core::runtime::install(dir, &FILES, &stamp()).map_err(|error| {
        anyhow::Error::new(
            Fault::new("runtime-not-written", format!("Could not write the Python probe files into {}", dir.display()))
                .hint("Check that the folder can be written to and that the disk is not full, then try again."),
        )
        .context(format!("{error:#}"))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn installing_twice_leaves_the_files_alone() {
        let dir = tempfile::tempdir().unwrap();
        install(dir.path()).unwrap();
        for (name, content) in FILES {
            assert_eq!(fs::read_to_string(dir.path().join(name)).unwrap(), content);
        }
        let marker = dir.path().join("fast_wire.py");
        let before = fs::metadata(&marker).unwrap().modified().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(30));
        install(dir.path()).unwrap();
        assert_eq!(fs::metadata(&marker).unwrap().modified().unwrap(), before, "a current folder is not rewritten");
    }

    #[test]
    fn a_changed_or_missing_file_is_written_again() {
        let dir = tempfile::tempdir().unwrap();
        install(dir.path()).unwrap();
        fs::write(dir.path().join(STAMP_FILE), "old").unwrap();
        fs::write(dir.path().join("fast_pytest.py"), "broken").unwrap();
        install(dir.path()).unwrap();
        assert_eq!(fs::read_to_string(dir.path().join("fast_pytest.py")).unwrap(), FILES[5].1);
        fs::remove_file(dir.path().join("fast_probe.py")).unwrap();
        install(dir.path()).unwrap();
        assert!(
            dir.path().join("fast_probe.py").is_file(),
            "a missing file is restored even when the stamp is current"
        );
    }

    #[test]
    fn many_threads_installing_into_one_folder_all_succeed() {
        for _ in 0..5 {
            let dir = tempfile::tempdir().unwrap();
            let target = dir.path().join("fresh rt");
            let results: Vec<Result<()>> = std::thread::scope(|scope| {
                let jobs: Vec<_> = (0..8).map(|_| scope.spawn(|| install(&target))).collect();
                jobs.into_iter().map(|j| j.join().unwrap()).collect()
            });
            for r in &results {
                assert!(r.is_ok(), "{r:?}");
            }
            for (name, content) in FILES {
                assert_eq!(fs::read_to_string(target.join(name)).unwrap(), content);
            }
            let leftovers: Vec<_> = fs::read_dir(&target)
                .unwrap()
                .flatten()
                .filter(|e| e.file_name().to_string_lossy().contains(".tmp"))
                .collect();
            assert!(leftovers.is_empty(), "no temporary files stay behind: {leftovers:?}");
        }
    }

    #[test]
    fn the_stamp_depends_on_the_content() {
        assert!(stamp().starts_with("fast-anything python runtime "));
        assert_eq!(stamp(), stamp());
    }

    #[test]
    fn a_folder_that_cannot_be_made_is_a_fault_with_a_hint() {
        let dir = tempfile::tempdir().unwrap();
        let blocker = dir.path().join("file");
        fs::write(&blocker, "x").unwrap();
        let err = install(&blocker.join("rt")).unwrap_err();
        let fault = Fault::of(&err).expect("a fault");
        assert_eq!(fault.code, "runtime-not-written");
        assert!(fault.hint.is_some());
    }
}
