//! Whether the project's Python environment loads the project from its own folder.
//!
//! An editable install (`pip install -e .`) does. The two private copies of a comparison would then run the
//! very same code.

use std::path::{Path, PathBuf};

/// The file that makes the environment do so, when there is one.
pub fn shared(root: &Path) -> Option<String> {
    let active = std::env::var_os("VIRTUAL_ENV").map(PathBuf::from);
    let environments = [Some(root.join(".venv")), active].into_iter().flatten();
    environments.flat_map(|environment| packages(&environment)).find_map(|(environment, dir)| {
        let mut files: Vec<PathBuf> = std::fs::read_dir(&dir).ok()?.flatten().map(|entry| entry.path()).collect();
        files.sort();
        let found = files.iter().find(|file| leads_out(&environment, &dir, file))?;
        Some(found.file_name()?.to_string_lossy().into_owned())
    })
}

/// The folders with the installed packages of an environment.
fn packages(environment: &Path) -> Vec<(PathBuf, PathBuf)> {
    let lib = environment.join(if cfg!(windows) { "Lib" } else { "lib" });
    let versions: Vec<PathBuf> = if cfg!(windows) {
        vec![lib]
    } else {
        std::fs::read_dir(lib).into_iter().flatten().flatten().map(|entry| entry.path()).collect()
    };
    versions.into_iter().map(|dir| (environment.to_path_buf(), dir.join("site-packages"))).collect()
}

fn leads_out(environment: &Path, dir: &Path, file: &Path) -> bool {
    let name = file.file_name().unwrap_or_default().to_string_lossy().to_lowercase();
    if name.starts_with("__editable__") || name.ends_with(".egg-link") {
        return true;
    }
    if !name.ends_with(".pth") {
        return false;
    }
    // One that cannot be read could say anything.
    let Ok(text) = std::fs::read_to_string(file) else { return true };
    text.lines().map(str::trim).filter(|line| !line.is_empty() && !line.starts_with('#')).any(|line| {
        if line.starts_with("import ") || line.starts_with("import\t") {
            let line = line.to_lowercase();
            return line.contains("editable") || line.contains("_finder");
        }
        let real = |path: &Path| crate::paths::real(path).ok();
        match (real(environment), real(&dir.join(line))) {
            (Some(environment), Some(path)) => path != environment && !crate::paths::inside(&environment, &path),
            _ => false,
        }
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn an_editable_install_is_seen() {
        let dir = tempfile::tempdir().unwrap();
        let site = if cfg!(windows) { ".venv/Lib/site-packages" } else { ".venv/lib/python3.13/site-packages" };
        let site = dir.path().join(site);
        std::fs::create_dir_all(site.join("requests")).unwrap();
        std::fs::write(site.join("ok.pth"), "# note\nrequests\nimport os\n").unwrap();
        if std::env::var_os("VIRTUAL_ENV").is_none() {
            assert_eq!(shared(dir.path()), None);
        }
        std::fs::write(site.join("app.pth"), format!("{}\n", dir.path().display())).unwrap();
        assert_eq!(shared(dir.path()).unwrap(), "app.pth");
    }
}
