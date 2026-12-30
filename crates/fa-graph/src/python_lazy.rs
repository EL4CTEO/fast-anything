//! Compatibility with Python 3.15 lazy imports until tree-sitter-python parses them.
//! Only retry an erroneous tree. Keep the original text for all indexing and excerpts.
use tree_sitter::{Node, Parser, Tree};

pub(super) fn retry(parser: &mut Parser, text: &str) -> Option<Tree> {
    let mut buffer = None;
    let mut offsets = Vec::new();
    let mut line_start = 0;
    for line in text.split_inclusive('\n') {
        let start = line_start;
        line_start += line.len();
        let stmt = line.trim_start_matches([' ', '\t']);
        let Some(rest) = stmt.strip_prefix("lazy") else { continue };
        let tail = rest.trim_start_matches([' ', '\t']);
        if tail.len() == rest.len() {
            continue;
        }
        let Some(keyword) =
            ["from", "import"].into_iter().find(|kw| tail.strip_prefix(kw).is_some_and(|s| s.starts_with([' ', '\t'])))
        else {
            continue;
        };
        // Shift only the keyword, leaving indentation, module names, aliases and line endings intact.
        let pos = start + line.len() - stmt.len();
        let end = start + line.len() - tail.len() + keyword.len();
        let bytes = buffer.get_or_insert_with(|| text.as_bytes().to_vec());
        bytes[pos..pos + keyword.len()].copy_from_slice(keyword.as_bytes());
        bytes[pos + keyword.len()..end].fill(b' ');
        offsets.push(pos);
    }
    let tree = parser.parse(buffer?, None)?;
    let root = tree.root_node();
    if root.has_error() || !offsets.into_iter().all(|pos| valid_import(root, pos)) {
        return None;
    }
    Some(tree)
}

fn valid_import(root: Node<'_>, start: usize) -> bool {
    let Some(token) = root.descendant_for_byte_range(start, start + 1) else { return false };
    let Some(stmt) = token.parent() else { return false };
    if stmt.start_byte() != start || !matches!(stmt.kind(), "import_statement" | "import_from_statement") {
        return false;
    }
    let mut cursor = stmt.walk();
    if stmt.named_children(&mut cursor).any(|n| n.kind() == "wildcard_import") {
        return false;
    }
    // Lazy imports in a class, function or try suite are invalid in CPython.
    let mut ancestor = stmt.parent();
    while let Some(node) = ancestor {
        match node.kind() {
            "module" => return true,
            "block" | "if_statement" | "elif_clause" | "else_clause" | "for_statement" | "while_statement"
            | "with_statement" | "match_statement" | "case_clause" => ancestor = node.parent(),
            _ => return false,
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use crate::{Language, index_file, parse_tree};

    #[test]
    fn lazy_imports_preserve_spans_and_aliases() {
        let text = "# π\r\nlazy import math as m\r\nif ok:\r\n\tlazy from .helpers import (\r\n\t    number as num,\r\n\t)\r\ndef f(x): return m.sqrt(num(x))\r\n";
        let index = index_file("app.py", text, Language::Python);
        assert_eq!(index.parse_errors, 0);
        assert!(index.imports.iter().any(|i| i.module == "math" && i.names == ["* as m"] && i.line == 2));
        assert!(index.imports.iter().any(|i| i.module == ".helpers" && i.names == ["number as num"] && i.line == 4));
        let tree = parse_tree("app.py", text, Language::Python).unwrap();
        for word in ["math", "helpers", "number", "num(x)", "sqrt"] {
            let at = text.find(word).unwrap();
            let node = tree.root_node().descendant_for_byte_range(at, at + 1).unwrap();
            assert_eq!(node.start_byte(), at);
        }
    }

    #[test]
    fn invalid_lazy_statements_and_other_errors_survive() {
        for text in [
            "lazy from package import *\n",
            "lazy from __future__ import annotations\n",
            "lazy import\n",
            "lazy import math\nz = (\n",
            "class C:\n    lazy import x\n",
            "def f():\n    lazy import x\n",
            "try:\n    lazy import x\nexcept Exception:\n    pass\n",
        ] {
            assert_ne!(index_file("bad.py", text, Language::Python).parse_errors, 0, "{text}");
        }
    }

    #[test]
    fn lazy_is_still_an_identifier() {
        let index =
            index_file("ok.py", "lazy = 2\ns = '''\nlazy import fake\n'''\n# lazy import x\n", Language::Python);
        assert_eq!(index.parse_errors, 0);
        assert!(!index.imports.iter().any(|i| i.module == "fake" || i.module == "x"));
    }
}
