//! Installed packages. They can be very large, so a private copy links to them instead of holding them.
//! Links between the packages of a workspace point at the copy, never at the original.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, ensure};
use fa_sys::fs::link_dir;

use crate::paths::{inside, is_link, real, slashes};

/// The `node_modules` folders beside the packages of `files` and above them, relative to `root`.
pub fn folders(root: &Path, files: &[String]) -> Vec<String> {
    let mut parents = BTreeSet::from([""]);
    for file in files {
        let Some(mut dir) = file.strip_suffix("/package.json") else { continue };
        while parents.insert(dir) {
            dir = dir.rsplit_once('/').map_or("", |(parent, _)| parent);
        }
    }
    parents
        .into_iter()
        .map(|dir| if dir.is_empty() { "node_modules".into() } else { format!("{dir}/node_modules") })
        .filter(|folder| root.join(folder).exists())
        .collect()
}

struct Mount<'a> {
    project: PathBuf,
    tree: &'a Path,
}

impl Mount<'_> {
    /// Where a link of the project has to lead in the copy.
    fn target(&self, link: &Path) -> Result<PathBuf> {
        let found = real(link)?;
        if !inside(&self.project, &found) {
            return Ok(found);
        }
        let own = found.strip_prefix(&self.project).unwrap_or(&found).to_path_buf();
        if own.components().any(|part| part.as_os_str() == "node_modules") {
            return Ok(found);
        }
        let copied = self.tree.join(&own);
        ensure!(copied.exists(), "Workspace dependency is missing from the snapshot: {}", slashes(&own));
        Ok(copied)
    }

    fn package(&self, from: &Path, to: &Path) -> Result<()> {
        let kind = std::fs::symlink_metadata(from)?;
        if kind.is_symlink() {
            if !from.exists() {
                return Ok(());
            }
            let target = self.target(from)?;
            if target.is_dir() {
                link_dir(&target, to)?;
            } else {
                std::fs::copy(target, to)?;
            }
        } else if kind.is_dir() {
            link_dir(from, to)?;
        } else if kind.is_file() {
            std::fs::copy(from, to)?;
        }
        Ok(())
    }

    /// The launchers of the packages. pnpm writes the folder of the project into them.
    fn launchers(&self, from: &Path, to: &Path) -> Result<()> {
        std::fs::create_dir(to)?;
        for entry in std::fs::read_dir(from)? {
            let entry = entry?;
            let (path, out) = (entry.path(), to.join(entry.file_name()));
            let kind = entry.file_type()?;
            if kind.is_symlink() {
                if !path.exists() {
                    continue;
                }
                let target = self.target(&path)?;
                #[cfg(unix)]
                std::os::unix::fs::symlink(target, out)?;
                #[cfg(not(unix))]
                std::fs::copy(target, out)?;
            } else if kind.is_file() {
                std::fs::copy(&path, &out)?;
                if entry.metadata()?.len() > 128 * 1024 {
                    continue;
                }
                let Ok(text) = String::from_utf8(std::fs::read(&path)?) else { continue };
                let (own, copy) = (self.project.to_string_lossy(), self.tree.to_string_lossy());
                let separator = std::path::MAIN_SEPARATOR;
                let moved = text
                    .replace(&format!("{own}{separator}"), &format!("{copy}{separator}"))
                    .replace(&format!("{}/", slashes(&self.project)), &format!("{}/", slashes(self.tree)));
                if moved != text {
                    std::fs::write(&out, moved)?;
                }
            }
        }
        Ok(())
    }
}

/// Gives the copy at `tree` the installed packages of the project.
pub fn mount(root: &Path, tree: &Path, folders: &[String]) -> Result<()> {
    let mount = Mount { project: real(root)?, tree };
    for folder in folders {
        ensure!(folder.ends_with("node_modules"), "Invalid dependency folder {folder}");
        let mut to = tree.to_path_buf();
        for part in folder.split('/') {
            ensure!(
                !matches!(part, "" | "." | "..") && !part.contains(['\\', ':']),
                "Invalid dependency folder {folder}"
            );
            to.push(part);
            ensure!(!is_link(&to), "Dependency folder escapes the copy: {folder}");
        }
        let from = root.join(folder);
        ensure!(from.exists() && !to.exists(), "Dependency layout changed since the scan: {folder}");
        std::fs::create_dir(&to).with_context(|| format!("Cannot create {}", to.display()))?;
        for entry in std::fs::read_dir(&from)? {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().into_owned();
            let (from, to) = (entry.path(), to.join(&name));
            if name == ".bin" {
                mount.launchers(&from, &to)?;
            } else if name.starts_with('@') && from.is_dir() {
                std::fs::create_dir(&to)?;
                for child in std::fs::read_dir(&from)? {
                    let child = child?;
                    if !child.file_name().to_string_lossy().starts_with('.') {
                        mount.package(&child.path(), &to.join(child.file_name()))?;
                    }
                }
            // Caches of bundlers and scratch space of test runners stay private to each copy.
            } else if !name.starts_with('.') || matches!(name.as_str(), ".pnpm" | ".bun") {
                mount.package(&from, &to)?;
            }
        }
    }
    let (from, to) = (root.join(".venv"), tree.join(".venv"));
    if from.is_dir() && !to.exists() {
        link_dir(&from, &to)?;
    }
    Ok(())
}
