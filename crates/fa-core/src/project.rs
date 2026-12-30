//! An opened project: where it is, what its `fast.toml` says, and the languages found in it. Every
//! layer above the adapters (measuring, judging, the arena, the engine) works from this one value.

use crate::config::Config;
use crate::lang::Language;
use crate::paths::Layout;
use crate::traits::{Detection, LanguageAdapter, Launch};
use std::path::Path;
use std::sync::Arc;

/// One language of the project, ready to use: its adapter and what the adapter found.
#[derive(Clone)]
pub struct LangSetup {
    pub adapter: Arc<dyn LanguageAdapter>,
    pub detection: Detection,
}

impl std::fmt::Debug for LangSetup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LangSetup").field("adapter", &self.adapter.name()).field("detection", &self.detection).finish()
    }
}

#[derive(Debug, Clone)]
pub struct Project {
    pub layout: Layout,
    pub config: Config,
    /// The languages found in the project, in the order the adapters were asked.
    pub langs: Vec<LangSetup>,
    /// Where measured runs keep the byte code of the Python modules they import. Without it every
    /// run compiles every module again, which a person who starts the program twice never sees.
    pub bytecode: Option<std::path::PathBuf>,
}

impl Project {
    /// `root` is the project root (where `fast.toml` is), absolute.
    pub fn new(root: impl Into<std::path::PathBuf>, config: Config, langs: Vec<LangSetup>) -> Project {
        Project { layout: Layout::new(root), config, langs, bytecode: None }
    }

    pub fn root(&self) -> &Path {
        self.layout.root()
    }

    /// The setup that runs `language`.
    pub fn lang(&self, language: Language) -> Option<&LangSetup> {
        self.langs.iter().find(|l| l.adapter.languages().contains(&language))
    }

    /// The setup that runs the source file at `path`, by its extension.
    pub fn lang_of(&self, path: &str) -> Option<&LangSetup> {
        self.lang(Language::from_path(path)?)
    }

    /// Untracked folders every isolated copy needs linked in: `workspace.link`, then what the
    /// adapters found (`.venv`, `node_modules`).
    pub fn links(&self) -> Vec<String> {
        merged(&self.config.workspace.link, self.langs.iter().map(|l| &l.detection.links))
    }

    /// Globs that are never project code: `project.exclude`, then what the adapters found.
    pub fn exclude(&self) -> Vec<String> {
        merged(&self.config.project.exclude, self.langs.iter().map(|l| &l.detection.exclude))
    }

    /// Puts every adapter's probe and harness under `.fast/rt/` (cheap when they are current) and
    /// returns the environment that makes every process started with it load the probes and read
    /// `spec_file`. A variable two adapters both set keeps the later value.
    pub fn probe_env(&self, spec_file: &Path) -> anyhow::Result<Vec<(String, String)>> {
        let mut env: Vec<(String, String)> = Vec::new();
        for lang in &self.langs {
            let rt = self.layout.rt_dir(lang.adapter.name());
            lang.adapter.install_runtime(&rt)?;
            for (key, value) in lang.adapter.probe_env(&rt, spec_file)? {
                set(&mut env, key, value);
            }
        }
        Ok(env)
    }

    /// The environment that makes the code in `tree` win over an installed copy of the project, for
    /// every language.
    pub fn tree_env(&self, tree: &Path) -> Vec<(String, String)> {
        let mut env: Vec<(String, String)> = Vec::new();
        for lang in &self.langs {
            for (key, value) in lang.adapter.tree_env(tree, &lang.detection) {
                set(&mut env, key, value);
            }
        }
        env
    }

    /// How to start the harness of `language` for the code in `tree`. `None` when the project has
    /// no adapter for that language.
    pub fn harness(&self, language: Language, tree: &Path) -> anyhow::Result<Option<Launch>> {
        let Some(lang) = self.lang(language) else { return Ok(None) };
        let rt = self.layout.rt_dir(lang.adapter.name());
        lang.adapter.install_runtime(&rt)?;
        lang.adapter.harness(&rt, tree, &lang.detection).map(Some)
    }
}

fn set(env: &mut Vec<(String, String)>, key: String, value: String) {
    match env.iter_mut().find(|(k, _)| *k == key) {
        Some(slot) => slot.1 = value,
        None => env.push((key, value)),
    }
}

fn merged<'a>(first: &'a [String], rest: impl Iterator<Item = &'a Vec<String>>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for item in first.iter().chain(rest.flatten()) {
        if !out.contains(item) {
            out.push(item.clone());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::finding::PlayKind;
    use crate::traits::NativeRecipe;
    use std::path::PathBuf;

    struct Fake(&'static str, &'static [Language]);

    impl LanguageAdapter for Fake {
        fn name(&self) -> &'static str {
            self.0
        }
        fn languages(&self) -> &'static [Language] {
            self.1
        }
        fn detect(&self, _root: &Path) -> anyhow::Result<Option<Detection>> {
            Ok(None)
        }
        fn install_runtime(&self, _rt_dir: &Path) -> anyhow::Result<()> {
            Ok(())
        }
        fn probe_env(&self, rt_dir: &Path, spec_file: &Path) -> anyhow::Result<Vec<(String, String)>> {
            Ok(vec![
                (format!("{}_RT", self.0.to_uppercase()), rt_dir.display().to_string()),
                ("FAST_PROBE_SPEC".into(), spec_file.display().to_string()),
            ])
        }
        fn tree_env(&self, tree: &Path, _detection: &Detection) -> Vec<(String, String)> {
            vec![(format!("{}_TREE", self.0.to_uppercase()), tree.display().to_string())]
        }
        fn harness(&self, rt_dir: &Path, tree: &Path, _detection: &Detection) -> anyhow::Result<Launch> {
            Ok(Launch {
                program: self.0.into(),
                args: vec![rt_dir.display().to_string()],
                env: vec![],
                cwd: tree.into(),
            })
        }
        fn brief_notes(&self, _play: PlayKind) -> Vec<String> {
            Vec::new()
        }
        fn native_recipe(&self, _root: &Path, _detection: &Detection) -> Option<NativeRecipe> {
            None
        }
    }

    fn project() -> Project {
        let lang = |name, languages, link: &str, exclude: &str| LangSetup {
            adapter: Arc::new(Fake(name, languages)),
            detection: Detection { links: vec![link.into()], exclude: vec![exclude.into()], ..Detection::default() },
        };
        let mut config = Config::default();
        config.workspace.link = vec!["data".into(), ".venv".into()];
        config.project.exclude = vec!["gen/**".into()];
        Project::new(
            PathBuf::from("/p"),
            config,
            vec![
                lang("python", &[Language::Python], ".venv", "build/**"),
                lang("node", &[Language::JavaScript, Language::TypeScript], "node_modules", "dist/**"),
            ],
        )
    }

    #[test]
    fn a_file_finds_the_adapter_that_runs_it() {
        let p = project();
        assert_eq!(p.lang_of("src/app.tsx").map(|l| l.adapter.name()), Some("node"));
        assert_eq!(p.lang_of("shop/tax.py").map(|l| l.adapter.name()), Some("python"));
        assert!(p.lang_of("native/src/lib.rs").is_none() && p.lang_of("Makefile").is_none());
        assert_eq!(p.lang(Language::JavaScript).map(|l| l.adapter.name()), Some("node"));
    }

    #[test]
    fn links_and_excludes_come_from_the_config_first_and_never_twice() {
        let p = project();
        assert_eq!(p.links(), ["data", ".venv", "node_modules"]);
        assert_eq!(p.exclude(), ["gen/**", "build/**", "dist/**"]);
    }

    #[test]
    fn environments_of_every_language_are_combined() {
        let p = project();
        let env = p.probe_env(Path::new("/p/.fast/runs/m1/spec.json")).unwrap();
        let keys: Vec<&str> = env.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(keys, ["PYTHON_RT", "FAST_PROBE_SPEC", "NODE_RT"]);
        assert!(env[0].1.replace('\\', "/").ends_with(".fast/rt/python"));
        assert_eq!(p.tree_env(Path::new("/w/t1-a1")).len(), 2);
        let launch = p.harness(Language::TypeScript, Path::new("/w/t1-a1")).unwrap().unwrap();
        assert_eq!((launch.program.as_str(), launch.cwd), ("node", PathBuf::from("/w/t1-a1")));
        assert!(launch.args[0].replace('\\', "/").ends_with(".fast/rt/node"));
    }

    #[test]
    fn a_language_without_an_adapter_has_no_harness() {
        let mut p = project();
        p.langs.truncate(1);
        assert!(p.harness(Language::TypeScript, Path::new("/w")).unwrap().is_none());
    }
}
