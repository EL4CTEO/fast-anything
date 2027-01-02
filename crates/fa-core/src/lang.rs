//! The languages the code map reads. Python, JavaScript and TypeScript also have an adapter that
//! runs single functions; the others are measured and replayed by the app.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Language {
    Python,
    JavaScript,
    TypeScript,
    Rust,
    C,
    Cpp,
    CSharp,
    Go,
    Ruby,
    Php,
    PowerShell,
    Java,
    R,
    Swift,
    Kotlin,
    Vue,
    Svelte,
    Dart,
    Scala,
    Lua,
    GDScript,
    Shell,
    Blood,
}

impl Language {
    /// The language of a source file, by extension. `None` for anything the engine doesn't index.
    pub fn from_path(path: &str) -> Option<Language> {
        let ext = path.rsplit('.').next()?.to_ascii_lowercase();
        Some(match ext.as_str() {
            "py" | "pyi" => Language::Python,
            "js" | "mjs" | "cjs" | "jsx" => Language::JavaScript,
            "ts" | "mts" | "cts" | "tsx" => Language::TypeScript,
            "rs" => Language::Rust,
            "c" | "h" => Language::C,
            "cpp" | "cc" | "cxx" | "hpp" | "hh" | "hxx" | "cu" => Language::Cpp,
            "cs" => Language::CSharp,
            "go" => Language::Go,
            "rb" | "rake" => Language::Ruby,
            "php" => Language::Php,
            "ps1" | "psm1" => Language::PowerShell,
            "java" => Language::Java,
            "r" => Language::R,
            "swift" => Language::Swift,
            "kt" => Language::Kotlin,
            "dart" => Language::Dart,
            "scala" | "sc" => Language::Scala,
            "lua" => Language::Lua,
            "gd" => Language::GDScript,
            "sh" | "bash" => Language::Shell,
            "blood" => Language::Blood,
            "vue" => Language::Vue,
            "svelte" => Language::Svelte,
            _ => return None,
        })
    }

    /// The adapter that runs it: JavaScript and TypeScript share the Node.js one.
    pub const fn adapter(self) -> &'static str {
        match self {
            Language::Python => "python",
            Language::JavaScript | Language::TypeScript | Language::Vue | Language::Svelte => "node",
            Language::Rust => "rust",
            Language::C | Language::Cpp => "cfamily",
            Language::CSharp => "dotnet",
            Language::Go => "go",
            Language::Ruby => "ruby",
            Language::Php => "php",
            Language::PowerShell => "powershell",
            Language::Java => "java",
            Language::R => "r",
            Language::Swift => "swift",
            Language::Kotlin => "kotlin",
            Language::Dart => "dart",
            Language::Scala => "scala",
            Language::Lua => "lua",
            Language::GDScript => "gdscript",
            Language::Shell => "shell",
            Language::Blood => "blood",
        }
    }
}

/// Direct Godot invocations, including a path to the editor binary.
pub fn is_godot(program: &str) -> bool {
    std::path::Path::new(program).file_name().and_then(|s| s.to_str()).is_some_and(|name| {
        matches!(name.to_ascii_lowercase().as_str(), "godot" | "godot4" | "godot.exe" | "godot4.exe")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn by_extension() {
        assert_eq!(Language::from_path("src/app.py"), Some(Language::Python));
        assert_eq!(Language::from_path("src/App.TSX"), Some(Language::TypeScript));
        assert_eq!(Language::from_path("lib/x.mjs"), Some(Language::JavaScript));
        assert_eq!(Language::from_path("crates/geom/src/lib.rs"), Some(Language::Rust));
        assert_eq!(Language::from_path("src/cart.blood"), Some(Language::Blood));
        assert_eq!(Language::from_path("Makefile"), None);
        assert_eq!(serde_json::to_string(&Language::TypeScript).unwrap(), "\"typescript\"");
    }
}
