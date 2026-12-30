//! The Blood grammar for tree-sitter, from <https://github.com/anomalyco/tree-sitter-blood> at commit
//! 53868306130cb4039580b2d12bf9d57684f93ab8 (22 December 2026, MIT). `parser.c`, `scanner.c` and the
//! headers are the published files, unchanged; `grammar.js` is what they were generated from.

use tree_sitter_language::LanguageFn;

unsafe extern "C" {
    fn tree_sitter_blood() -> *const ();
}

/// The grammar, for `tree_sitter::Parser::set_language`.
// SAFETY: the generated function takes nothing and returns a static table.
pub const LANGUAGE: LanguageFn = unsafe { LanguageFn::from_raw(tree_sitter_blood) };
