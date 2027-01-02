//! fast-anything: the code map (tree-sitter index of symbols, calls, imports and effects).
//!
//! The map answers "what is in this repository and how does it connect" for Python, JavaScript,
//! TypeScript, Rust, C, C++ and C#:
//!
//! - [`discover`] lists the project's source files;
//! - [`index_file`] turns one file's text into a [`FileIndex`] (pure: no knowledge of other files);
//! - [`resolve`] connects imports and calls across files;
//! - [`build`] does all of that for a project, in parallel, reusing every file whose content hash
//!   did not change since the previous map;
//! - [`plant_bugs`] makes small wrong versions of one function, for the referee's control;
//! - [`diff_trees`] says which functions a candidate changed.
//!
//! # Conventions in the data
//!
//! The contract in `fa_core::graph` has fixed fields, so a few facts ride in existing ones:
//!
//! - The last entry of `FileIndex::imports` is not an import: it carries what the walkers learned
//!   about base classes, local names, instance types and default exports, plus the extractor version
//!   (see [`is_fact_import`]). Skip it when listing imports.
//! - `Import::names` entries read `orig as alias` when a name is renamed, `* as ns` when a module
//!   is bound to a name (`import numpy as np`, `import * as fs from "fs"`, `const fs = require("fs")`),
//!   `default as x` for a default import and `*` for a star import.
//! - A JavaScript re-export (`export { a as b } from "./x"`, `export * from "./y"`) is an `Import`
//!   whose names start with `export `: `export a as b`, `export *`, `export * as ns`.
//! - Smells follow the spec's rules, with these precision choices: `IoInLoop` counts every call
//!   classified as io (print, logging and file writes too); `DeepCopyInLoop` and `SortInLoop` do not
//!   look at the argument; `RecursionWithoutMemo` wants two calls to the function itself whose
//!   arguments step a parameter (`n - 1`, `n - 2`); `RepeatedWork` on a function without parameters
//!   needs a loop, a returned value, no io and no call but pure builtins and methods of its own
//!   values; `HeavyTopLevelImport` fires for any non-relative, non-type-only module that exactly
//!   one function uses and nothing runs at load time.
//! - The evidence strings in `Effects` are source text: a mutated parameter is listed as the
//!   target was written (`items.append`, `cfg.depth`, `rows[i]`).

mod component;
mod facts;
mod generic;
mod heavy;
mod js;
mod kotlin;
mod light;
mod model;
mod mutate;
mod php;
mod powershell;
mod py;
mod python_lazy;
mod r;
mod ruby;
mod smells;
mod swift;
mod tables;
mod text;
mod treediff;

mod build;
mod cache;
mod discover;
mod resolve;

pub use build::{Built, Contents, IndexReport};
pub use cache::{CacheStatus, Scope, build_cached, build_cached_with};
pub use discover::IndexOptions;
pub use facts::is_fact_import;
pub use mutate::{Mutant, plant_bugs};
pub use treediff::{ChangeKind, SymbolChange, TreeDiff, diff_trees};
#[cfg(test)]
pub(crate) use {build::build, build::build_matching, discover::discover, resolve::resolve};

use fa_core::graph::FileIndex;
use fa_core::lang::Language;
use std::cell::RefCell;
use tree_sitter::{Node, Parser, Tree};

/// Trees nested deeper than this are indexed on a thread with a big stack.
const DEEP_TREE: usize = 90;
/// Trees nested deeper than this are not analysed (generated code); the file counts one parse error.
const MAX_TREE_DEPTH: usize = 4000;

#[derive(Default)]
struct Parsers {
    python: Option<Parser>,
    javascript: Option<Parser>,
    typescript: Option<Parser>,
    tsx: Option<Parser>,
    rust: Option<Parser>,
    c: Option<Parser>,
    cpp: Option<Parser>,
    csharp: Option<Parser>,
    go: Option<Parser>,
    ruby: Option<Parser>,
    php: Option<Parser>,
    powershell: Option<Parser>,
    java: Option<Parser>,
    r: Option<Parser>,
    swift: Option<Parser>,
    kotlin: Option<Parser>,
    dart: Option<Parser>,
    scala: Option<Parser>,
    lua: Option<Parser>,
    gdscript: Option<Parser>,
    shell: Option<Parser>,
    blood: Option<Parser>,
}

thread_local! {
    /// One parser per grammar per thread: creating a parser per file would dominate the run time.
    static PARSERS: RefCell<Parsers> = RefCell::new(Parsers::default());
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Grammar {
    Python,
    JavaScript,
    TypeScript,
    Tsx,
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
    Dart,
    Scala,
    Lua,
    GDScript,
    Shell,
    Blood,
    /// A Vue or Svelte file: TypeScript once all but its scripts is blanked.
    Component,
}

fn grammar_for(path: &str, language: Language) -> Grammar {
    match language {
        Language::Python => Grammar::Python,
        Language::JavaScript => Grammar::JavaScript,
        Language::Rust => Grammar::Rust,
        Language::C => Grammar::C,
        Language::Cpp => Grammar::Cpp,
        Language::CSharp => Grammar::CSharp,
        Language::Go => Grammar::Go,
        Language::Ruby => Grammar::Ruby,
        Language::Php => Grammar::Php,
        Language::PowerShell => Grammar::PowerShell,
        Language::Java => Grammar::Java,
        Language::R => Grammar::R,
        Language::Swift => Grammar::Swift,
        Language::Kotlin => Grammar::Kotlin,
        Language::Dart => Grammar::Dart,
        Language::Scala => Grammar::Scala,
        Language::Lua => Grammar::Lua,
        Language::GDScript => Grammar::GDScript,
        Language::Shell => Grammar::Shell,
        Language::Blood => Grammar::Blood,
        // A component file is parsed as TypeScript once everything but its scripts is blanked.
        Language::Vue | Language::Svelte => Grammar::Component,
        Language::TypeScript => {
            if path.to_ascii_lowercase().ends_with(".tsx") {
                Grammar::Tsx
            } else {
                Grammar::TypeScript
            }
        }
    }
}

fn make_parser(g: Grammar) -> Option<Parser> {
    let mut p = Parser::new();
    let lang: tree_sitter::Language = match g {
        Grammar::Python => tree_sitter_python::LANGUAGE.into(),
        Grammar::JavaScript => tree_sitter_javascript::LANGUAGE.into(),
        Grammar::TypeScript => tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
        Grammar::Tsx => tree_sitter_typescript::LANGUAGE_TSX.into(),
        Grammar::Rust => tree_sitter_rust::LANGUAGE.into(),
        Grammar::C => tree_sitter_c::LANGUAGE.into(),
        Grammar::Cpp => tree_sitter_cpp::LANGUAGE.into(),
        Grammar::CSharp => tree_sitter_c_sharp::LANGUAGE.into(),
        Grammar::Go => tree_sitter_go::LANGUAGE.into(),
        Grammar::Ruby => tree_sitter_ruby::LANGUAGE.into(),
        Grammar::Php => tree_sitter_php::LANGUAGE_PHP.into(),
        Grammar::PowerShell => tree_sitter_powershell::LANGUAGE.into(),
        Grammar::Java => tree_sitter_java::LANGUAGE.into(),
        Grammar::R => tree_sitter_r::LANGUAGE.into(),
        Grammar::Swift => tree_sitter_swift::LANGUAGE.into(),
        Grammar::Kotlin => tree_sitter_kotlin_ng::LANGUAGE.into(),
        Grammar::Dart => tree_sitter_dart::LANGUAGE.into(),
        Grammar::Scala => tree_sitter_scala::LANGUAGE.into(),
        Grammar::Lua => tree_sitter_lua::LANGUAGE.into(),
        Grammar::GDScript => tree_sitter_gdscript::LANGUAGE.into(),
        Grammar::Shell => tree_sitter_bash::LANGUAGE.into(),
        Grammar::Blood => fa_tree_sitter_blood::LANGUAGE.into(),
        Grammar::Component => tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
    };
    p.set_language(&lang).ok()?;
    Some(p)
}

fn parse(text: &str, g: Grammar) -> Option<Tree> {
    PARSERS.with(|cell| {
        let mut parsers = cell.borrow_mut();
        let slot = match g {
            Grammar::Python => &mut parsers.python,
            Grammar::JavaScript => &mut parsers.javascript,
            Grammar::TypeScript => &mut parsers.typescript,
            Grammar::Tsx => &mut parsers.tsx,
            Grammar::Rust => &mut parsers.rust,
            Grammar::C => &mut parsers.c,
            Grammar::Cpp => &mut parsers.cpp,
            Grammar::CSharp => &mut parsers.csharp,
            Grammar::Go => &mut parsers.go,
            Grammar::Ruby => &mut parsers.ruby,
            Grammar::Php => &mut parsers.php,
            Grammar::PowerShell => &mut parsers.powershell,
            Grammar::Java => &mut parsers.java,
            Grammar::R => &mut parsers.r,
            Grammar::Swift => &mut parsers.swift,
            Grammar::Kotlin => &mut parsers.kotlin,
            Grammar::Dart => &mut parsers.dart,
            Grammar::Scala => &mut parsers.scala,
            Grammar::Lua => &mut parsers.lua,
            Grammar::GDScript => &mut parsers.gdscript,
            Grammar::Shell => &mut parsers.shell,
            Grammar::Blood => &mut parsers.blood,
            Grammar::Component => &mut parsers.typescript,
        };
        if slot.is_none() {
            *slot = make_parser(g);
        }
        match g {
            Grammar::Component => slot.as_mut()?.parse(component::scripts_only(text), None),
            Grammar::Python => {
                let parser = slot.as_mut()?;
                let tree = parser.parse(text, None)?;
                if tree.root_node().has_error() && text.contains("lazy") {
                    return python_lazy::retry(parser, text).or(Some(tree));
                }
                Some(tree)
            }
            _ => slot.as_mut()?.parse(text, None),
        }
    })
}

/// The syntax tree of a file's text (a leading byte-order mark is not part of it), for the callers
/// that need the tree itself.
pub(crate) fn parse_tree(path: &str, text: &str, language: Language) -> Option<Tree> {
    parse(text.strip_prefix('\u{feff}').unwrap_or(text), grammar_for(path, language))
}

/// ERROR and MISSING nodes, and how deep the tree goes.
fn tree_stats(root: Node<'_>) -> (u32, usize) {
    let mut errors = 0u32;
    let mut max_depth = 0usize;
    let mut depth = 0usize;
    let mut cursor = root.walk();
    loop {
        let node = cursor.node();
        if node.is_error() || node.is_missing() {
            errors += 1;
        }
        max_depth = max_depth.max(depth);
        // Subtrees without errors cannot hold any: only the depth still needs them.
        if cursor.goto_first_child() {
            depth += 1;
            continue;
        }
        loop {
            if cursor.goto_next_sibling() {
                break;
            }
            if !cursor.goto_parent() {
                return (errors, max_depth);
            }
            depth = depth.saturating_sub(1);
        }
    }
}

/// What the walkers return for one file: symbols, imports and where each function sits.
type Extracted = (Vec<fa_core::graph::Symbol>, Vec<fa_core::graph::Import>, Vec<model::FnSpan>);

fn extract(root: Node<'_>, text: &str, language: Language) -> Extracted {
    match language {
        Language::Python => py::extract(root, text),
        Language::JavaScript | Language::TypeScript => js::extract(root, text),
        Language::Rust => generic::extract(root, text, generic::Dialect::Rust),
        Language::C => generic::extract(root, text, generic::Dialect::C),
        Language::Cpp => generic::extract(root, text, generic::Dialect::Cpp),
        Language::CSharp => generic::extract(root, text, generic::Dialect::CSharp),
        Language::Go => generic::extract(root, text, generic::Dialect::Go),
        Language::Ruby => ruby::extract(root, text),
        Language::Php => php::extract(root, text),
        Language::PowerShell => powershell::extract(root, text),
        Language::Java => generic::extract(root, text, generic::Dialect::Java),
        Language::R => r::extract(root, text),
        Language::Swift => swift::extract(root, text),
        Language::Kotlin => kotlin::extract(root, text),
        Language::Vue | Language::Svelte => js::extract(root, text),
        Language::Dart | Language::Scala | Language::Lua | Language::GDScript | Language::Shell | Language::Blood => {
            light::extract(root, text, language)
        }
    }
}

/// Runs the extraction on the current thread, or on a thread with a big stack for deep trees.
fn extract_guarded(tree: &Tree, text: &str, language: Language, depth: usize) -> Option<Extracted> {
    let run =
        || std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| extract(tree.root_node(), text, language))).ok();
    if depth <= DEEP_TREE {
        return run();
    }
    if depth > MAX_TREE_DEPTH {
        return None;
    }
    std::thread::scope(|s| {
        std::thread::Builder::new()
            .stack_size(256 * 1024 * 1024)
            .spawn_scoped(s, run)
            .ok()
            .and_then(|h| h.join().ok())
            .flatten()
    })
}

/// A parsed file with the places of its functions, for the code that works on the text itself.
pub(crate) struct Parsed<'a> {
    pub tree: Tree,
    /// The text that was parsed: the file without its byte-order mark. Every byte offset is into it.
    pub src: &'a str,
    /// Syntax errors tree-sitter recovered from.
    pub errors: u32,
    /// How deep the tree goes.
    pub depth: usize,
    pub spans: Vec<model::FnSpan>,
}

/// Parses a file and finds where each of its functions sits. `None` when the parser gives up or the
/// tree is too deep to be analysed (generated code).
pub(crate) fn parse_with_spans<'a>(path: &str, text: &'a str, language: Language) -> Option<Parsed<'a>> {
    let src = text.strip_prefix('\u{feff}').unwrap_or(text);
    let tree = parse(src, grammar_for(path, language))?;
    let (errors, depth) = tree_stats(tree.root_node());
    let (_, _, spans) = extract_guarded(&tree, src, language, depth)?;
    Some(Parsed { tree, src, errors, depth, spans })
}

/// Indexes one file: its symbols, imports, calls, loops, effects and smells.
///
/// Pure: it knows nothing about other files, so `Import::resolved` and `CallSite::resolved` stay
/// empty until [`resolve`] runs. Broken source never panics: the parser recovers, `parse_errors`
/// counts what it could not read, and the index is best-effort. A leading byte-order mark and CRLF
/// line ends are fine. `path` is relative to the project root (backslashes are turned into slashes).
pub fn index_file(path: &str, text: &str, language: Language) -> FileIndex {
    index_hashed(fa_core::norm_path(path), text, language, text::hash16(text.as_bytes()))
}

fn index_hashed(path: String, text: &str, language: Language, hash: String) -> FileIndex {
    let body = text.strip_prefix('\u{feff}').unwrap_or(text);
    let lines = text::u32_of(body.lines().count());
    let grammar = grammar_for(&path, language);
    let mut index =
        FileIndex { path, language, hash, lines, parse_errors: 0, symbols: Vec::new(), imports: Vec::new() };
    let Some(tree) = parse(body, grammar) else {
        index.parse_errors = 1;
        index.imports.push(facts::Facts::default().into_import());
        return index;
    };
    let (errors, depth) = tree_stats(tree.root_node());
    index.parse_errors = errors;
    match extract_guarded(&tree, body, language, depth) {
        Some((symbols, imports, _)) => {
            index.symbols = symbols;
            index.imports = imports;
        }
        None => index.parse_errors = index.parse_errors.max(1),
    }
    if !index.imports.iter().any(is_fact_import) {
        index.imports.push(facts::Facts::default().into_import());
    }
    index
}

#[cfg(test)]
mod tests;
