//! The languages the code map reads. Python, JavaScript and TypeScript also have an adapter that
//! runs single functions; the others are measured and replayed by the coordinator.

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
    Shell,
    Blood,
}

impl Language {
    pub const ALL: [Language; 22] = [
        Language::Python,
        Language::JavaScript,
        Language::TypeScript,
        Language::Rust,
        Language::C,
        Language::Cpp,
        Language::CSharp,
        Language::Go,
        Language::Ruby,
        Language::Php,
        Language::PowerShell,
        Language::Java,
        Language::R,
        Language::Swift,
        Language::Kotlin,
        Language::Vue,
        Language::Svelte,
        Language::Dart,
        Language::Scala,
        Language::Lua,
        Language::Shell,
        Language::Blood,
    ];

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
            "sh" | "bash" => Language::Shell,
            "blood" => Language::Blood,
            "vue" => Language::Vue,
            "svelte" => Language::Svelte,
            _ => return None,
        })
    }

    pub const fn label(self) -> &'static str {
        match self {
            Language::Python => "Python",
            Language::JavaScript => "JavaScript",
            Language::TypeScript => "TypeScript",
            Language::Rust => "Rust",
            Language::C => "C",
            Language::Cpp => "C++",
            Language::CSharp => "C#",
            Language::Go => "Go",
            Language::Ruby => "Ruby",
            Language::Php => "PHP",
            Language::PowerShell => "PowerShell",
            Language::Java => "Java",
            Language::R => "R",
            Language::Swift => "Swift",
            Language::Kotlin => "Kotlin",
            Language::Dart => "Dart",
            Language::Scala => "Scala",
            Language::Lua => "Lua",
            Language::Shell => "Shell",
            Language::Blood => "Blood",
            Language::Vue => "Vue",
            Language::Svelte => "Svelte",
        }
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
            Language::Shell => "shell",
            Language::Blood => "blood",
        }
    }

    /// The Markdown code-fence name.
    pub const fn fence(self) -> &'static str {
        match self {
            Language::Python => "python",
            Language::JavaScript => "js",
            Language::TypeScript => "ts",
            Language::Rust => "rust",
            Language::C => "c",
            Language::Cpp => "cpp",
            Language::CSharp => "csharp",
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
            Language::Shell => "shell",
            Language::Blood => "blood",
            Language::Vue => "vue",
            Language::Svelte => "svelte",
        }
    }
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
