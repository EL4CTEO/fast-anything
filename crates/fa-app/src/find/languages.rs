//! The languages: which files they are, how much `find` can say, and which files are not the program itself.

use std::path::Path;
use std::sync::LazyLock;

use anyhow::{Result, bail};
use regex::Regex;
use serde::Serialize;

use crate::paths;

/// How much `find` can say. A language is `Complete` only when it passes the same test as the others: a slow
/// computation, a pause, a lock, a file read again and another program, each found on the right line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    Complete,
    Functions,
    Command,
}

impl Level {
    pub fn name(self) -> &'static str {
        match self {
            Level::Complete => "Complete",
            Level::Functions => "Functions",
            Level::Command => "Command",
        }
    }

    pub fn describe(self) -> &'static str {
        match self {
            Level::Complete => "function, line, cause and waits",
            Level::Functions => "the time of each function",
            Level::Command => "the time and resources of the whole command",
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Language {
    pub id: &'static str,
    pub name: &'static str,
    pub level: Level,
    extensions: &'static str,
    tools: &'static str,
    /// What it needs, or what it does not cover.
    pub note: &'static str,
}

const fn lang(
    id: &'static str,
    name: &'static str,
    level: Level,
    extensions: &'static str,
    tools: &'static str,
    note: &'static str,
) -> Language {
    Language { id, name, level, extensions, tools, note }
}

#[rustfmt::skip]
pub const LANGUAGES: &[Language] = &[
    lang("python", "Python", Level::Complete, "py pyw", "python python3 py", ""),
    lang("javascript", "JavaScript", Level::Complete, "js mjs cjs jsx", "node", ""),
    lang("typescript", "TypeScript", Level::Complete, "ts tsx mts cts", "node", ""),
    lang("ruby", "Ruby", Level::Functions, "rb rake", "ruby", ""),
    lang("php", "PHP", Level::Functions, "php phtml", "php", ""),
    lang("java", "Java", Level::Complete, "java", "java javac", "Needs JDK 17 or later and the sources in the project."),
    lang("kotlin", "Kotlin", Level::Complete, "kt kts", "kotlinc gradle java", "Needs JDK 17 or later. Run it with Gradle or java -jar. Android is not covered."),
    lang("go", "Go", Level::Complete, "go", "go", ""),
    lang("rust", "Rust", Level::Complete, "rs", "rustc cargo", "Waits are measured on Windows. On Linux and macOS they are read from the source."),
    lang("zig", "Zig", Level::Command, "zig", "zig", ""),
    lang("c", "C", Level::Complete, "c h", "clang gcc cl", "Use the compile command or a program built with -g. On Windows with cl: clang and gcc give only the functions there."),
    lang("cpp", "C++", Level::Complete, "cpp cc cxx hpp hh hxx", "clang++ g++ cl", "Use the compile command or a program built with -g. On Windows with cl: clang and gcc give only the functions there."),
    lang("cuda", "CUDA", Level::Functions, "cu cuh", "nvcc", "Times the host functions, with nvcc and a compatible GPU. Work on the GPU is part of the command."),
    lang("swift", "Swift", Level::Functions, "swift", "swiftc swift", "Use a SwiftPM program or a supported Xcode scheme."),
    lang("csharp", "C#", Level::Complete, "cs csx", "dotnet", "Use dotnet run with an SDK project. The first run fetches Roslyn and TraceEvent from NuGet."),
    lang("r", "R", Level::Functions, "r", "Rscript", ""),
    lang("powershell", "PowerShell", Level::Complete, "ps1 psm1", "pwsh powershell", "Blocks of ForEach-Object -Parallel are timed as a whole."),
    lang("lua", "Lua", Level::Complete, "lua", "lua lua5.3 lua5.4 lua5.5", "Run a Lua 5.3 or later script directly. Luau is another runtime."),
    lang("luau", "Luau", Level::Command, "luau", "luau", ""),
    lang("julia", "Julia", Level::Command, "jl", "julia", ""),
    lang("scala", "Scala", Level::Functions, "scala sc", "scalac scala scala-cli sbt java jfr", "Needs a JDK with jfr. Run Scala directly or start compiled classes with java."),
    lang("dart", "Dart", Level::Functions, "dart", "dart", "Run a script on the Dart VM and let main return."),
    lang("elixir", "Elixir", Level::Command, "ex exs", "elixir", ""),
    lang("erlang", "Erlang", Level::Command, "erl hrl", "erl erlc", ""),
    lang("haskell", "Haskell", Level::Command, "hs lhs", "ghc", ""),
    lang("ocaml", "OCaml", Level::Command, "ml mli", "ocamlc", ""),
    lang("clojure", "Clojure", Level::Command, "clj cljs cljc", "clj clojure", ""),
    lang("fsharp", "F#", Level::Command, "fs fsx", "dotnet", ""),
    lang("vb", "Visual Basic", Level::Command, "vb", "dotnet", ""),
    lang("perl", "Perl", Level::Command, "pl pm", "perl", ""),
    lang("shell", "Shell", Level::Complete, "sh bash zsh fish", "sh bash", "Needs Bash 5 or later. Scripts for zsh and fish are not read."),
    lang("batch", "Batch", Level::Command, "bat cmd", "cmd", ""),
    lang("fortran", "Fortran", Level::Command, "f f90 f95 f03 f08", "gfortran", ""),
    lang("nim", "Nim", Level::Command, "nim", "nim", ""),
    lang("groovy", "Groovy", Level::Command, "groovy", "groovy", ""),
    lang("crystal", "Crystal", Level::Command, "cr", "crystal", ""),
    lang("objectivec", "Objective-C", Level::Command, "m mm", "clang", ""),
    lang("d", "D", Level::Command, "d di", "dmd ldc2 gdc", ""),
    lang("odin", "Odin", Level::Command, "odin", "odin", ""),
    lang("pascal", "Pascal", Level::Command, "pas pp", "fpc", ""),
    lang("gdscript", "GDScript", Level::Command, "gd", "godot godot4", ""),
    lang("solidity", "Solidity", Level::Command, "sol", "solc solcjs", ""),
    lang("sql", "SQL", Level::Command, "sql", "sqlite3 node", ""),
    lang("css", "CSS", Level::Command, "css scss", "node", ""),
    lang("vue", "Vue", Level::Command, "vue", "node", "Times the JavaScript generated from the components."),
    lang("svelte", "Svelte", Level::Command, "svelte", "node", "Times the JavaScript generated from the components."),
    lang("assembly", "Assembly", Level::Command, "asm s", "nasm as clang", ""),
    lang("wasm", "WebAssembly", Level::Command, "wat", "wat2wasm wasmtime", ""),
    lang("jvm", "JVM", Level::Command, "j", "java", ""),
    lang("cobol", "COBOL", Level::Command, "cob cbl", "cobc", ""),
    lang("racket", "Racket", Level::Command, "rkt", "racket", ""),
    lang("scheme", "Scheme", Level::Command, "scm", "scheme chezscheme guile", ""),
    lang("lisp", "Lisp", Level::Command, "lisp lsp", "sbcl clisp", ""),
    lang("haxe", "Haxe", Level::Command, "hx", "haxe", ""),
    lang("v", "V", Level::Command, "v", "v", ""),
    lang("tcl", "Tcl", Level::Command, "tcl", "tclsh", ""),
    lang("gleam", "Gleam", Level::Command, "gleam", "gleam", ""),
    lang("elm", "Elm", Level::Command, "elm", "elm", ""),
    lang("vhdl", "VHDL", Level::Command, "vhd vhdl", "ghdl", ""),
    lang("verilog", "Verilog", Level::Command, "sv", "iverilog verilator", ""),
    lang("mojo", "Mojo", Level::Command, "mojo", "mojo", ""),
    lang("blood", "Blood", Level::Complete, "blood", "blood", "Use a Blood package with Clang 16 or later. On Windows Blood writes no lines for computations. A single .blood file runs as a whole."),
];

impl Language {
    pub fn extensions(&self) -> impl Iterator<Item = &'static str> {
        self.extensions.split(' ')
    }

    /// Programs that run or build it, the usual one first.
    pub fn tools(&self) -> impl Iterator<Item = &'static str> {
        self.tools.split(' ')
    }

    /// Those of its programs that are on this computer.
    pub fn installed(&self) -> Vec<&'static str> {
        self.tools().filter(|tool| paths::tool(tool, &[".com", ".exe", ".bat", ".cmd"]).is_some()).collect()
    }
}

fn extension(file: &str) -> &str {
    Path::new(file).extension().and_then(|found| found.to_str()).unwrap_or_default()
}

/// The language of a file, by its name.
pub fn of(file: &str) -> Option<&'static Language> {
    let wanted = extension(file).to_ascii_lowercase();
    LANGUAGES.iter().find(|language| !wanted.is_empty() && language.extensions().any(|one| one == wanted))
}

/// The language a person names: its name, its ID or an extension.
pub fn named(name: &str) -> Result<&'static Language> {
    let wanted = name.trim().to_lowercase();
    let id = match wanted.as_str() {
        "c++" => "cpp",
        "c#" => "csharp",
        "f#" => "fsharp",
        "objective-c" => "objectivec",
        "objective-c++" => "objectivec",
        "vb.net" => "vb",
        "webassembly" => "wasm",
        other => other,
    };
    let found = LANGUAGES
        .iter()
        .find(|language| language.id == id || language.name.to_lowercase() == id)
        .or_else(|| of(&format!("x.{}", id.rsplit('.').next().unwrap_or_default())));
    match found {
        Some(language) => Ok(language),
        None => bail!("Unknown language or extension: {name}. Run languages to list them."),
    }
}

fn matches(pattern: &'static LazyLock<Option<Regex>>, text: &str) -> bool {
    pattern.as_ref().is_some_and(|pattern| pattern.is_match(text))
}

/// Tests, settings, installed and generated files: never named as slow code to change.
pub fn is_protected(file: &str) -> bool {
    static NAMES: LazyLock<Option<Regex>> = LazyLock::new(|| {
        Regex::new(
            r"(?ix)
            (^|/)(?:fast-(?:service|replay)\.json|checks?\.[cm]?[jt]sx?)$
            | (^|/)(?:__tests__|tests?|specs?|fixtures?|\.github|\.git|vendor|node_modules|\.venv|target|dist|build)(?:/|$)
            | (^|[/._-])(?:test|spec)(?:[._-]|$)
            | (?:^|/)(?:fast\.toml|fast-targets\.json|Cargo\.toml|package\.json|go\.mod|Makefile|CMakeLists\.txt|.*lock(?:\.json)?)$
            | (?-i:(?:Test|Tests|Spec)\.\w+$)",
        )
        .ok()
    });
    matches(&NAMES, file)
}

/// Whether a file name says it holds a benchmark, not the program it measures.
pub fn is_benchmark(name: &str) -> bool {
    static NAMES: LazyLock<Option<Regex>> = LazyLock::new(|| {
        Regex::new(r"(?i)^(?:\w[\w.-]*[.-])?(?:bench(?:mark)?|perf|workload)\.(?:py|[cm]?[jt]s)$").ok()
    });
    matches(&NAMES, name)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn languages_are_found_by_name_alias_and_extension() {
        for (name, id) in
            [("Python", "python"), ("c#", "csharp"), (".tsx", "typescript"), ("C++", "cpp"), ("rs", "rust")]
        {
            assert_eq!(named(name).unwrap().id, id);
        }
        assert!(named("klingon").is_err());
        assert_eq!(of("a/b.PY").unwrap().id, "python");
        assert!(of("Makefile").is_none());
    }

    #[test]
    fn every_extension_belongs_to_one_language() {
        let all: Vec<_> = LANGUAGES.iter().flat_map(Language::extensions).collect();
        let unique: std::collections::HashSet<_> = all.iter().collect();
        assert_eq!(all.len(), unique.len());
    }

    #[test]
    fn tests_and_settings_are_not_slow_code() {
        for file in
            ["tests/a.py", "src/a.test.ts", "node_modules/x/i.js", "package.json", "src/UserTest.java", "Cargo.lock"]
        {
            assert!(is_protected(file), "{file}");
        }
        for file in ["src/contest.py", "latest.js", "src/builder.rs", "greatest.py"] {
            assert!(!is_protected(file), "{file}");
        }
        assert!(is_benchmark("bench.py") && is_benchmark("sort-bench.mjs") && !is_benchmark("benchmarks.txt"));
    }
}
