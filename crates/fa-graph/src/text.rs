//! Small text helpers shared by the walkers.

use tree_sitter::Node;

/// Converts a count to `u32` without a lossy cast (counts above `u32::MAX` clamp).
pub(crate) fn u32_of(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

/// The source text of a node (empty if the range is somehow outside the text).
pub(crate) fn txt<'a>(n: Node<'_>, src: &'a str) -> &'a str {
    src.get(n.byte_range()).unwrap_or("")
}

/// The text without any whitespace.
pub(crate) fn squeeze(text: &str) -> String {
    text.chars().filter(|c| !c.is_whitespace()).collect()
}

/// 1-based line where the node starts.
pub(crate) fn line_of(n: Node<'_>) -> u32 {
    u32_of(n.start_position().row) + 1
}

/// 1-based line of the last character of the node (a node that ends at column 0 ends on the line before).
pub(crate) fn end_line_of(n: Node<'_>) -> u32 {
    let end = n.end_position();
    if end.column == 0 && end.row > n.start_position().row { u32_of(end.row) } else { u32_of(end.row) + 1 }
}

/// Collapses all whitespace runs to one space and cuts the text to `max` characters.
pub(crate) fn one_line(s: &str, max: usize) -> String {
    let mut out = String::with_capacity(s.len().min(max + 4));
    let mut pending_space = false;
    let mut count = 0usize;
    for ch in s.chars() {
        if ch.is_whitespace() {
            pending_space = !out.is_empty();
            continue;
        }
        if pending_space {
            out.push(' ');
            count += 1;
            pending_space = false;
        }
        if count >= max {
            out.push('…');
            return out;
        }
        out.push(ch);
        count += 1;
    }
    out
}

/// 16 hex characters of the blake3 hash of `bytes`.
pub(crate) fn hash16(bytes: &[u8]) -> String {
    let hex = blake3::hash(bytes).to_hex();
    hex.as_str()[..16].to_string()
}

/// Hash of a definition's text with trailing whitespace trimmed on every line (so CRLF and
/// trailing blanks do not change it).
pub(crate) fn body_hash(text: &str) -> String {
    let mut buf = String::with_capacity(text.len());
    for (i, line) in text.split('\n').enumerate() {
        if i > 0 {
            buf.push('\n');
        }
        buf.push_str(line.trim_end());
    }
    hash16(buf.trim_end().as_bytes())
}

/// Pushes `item` unless the list already has it.
pub(crate) fn push_unique(list: &mut Vec<String>, item: String) {
    if !list.contains(&item) {
        list.push(item);
    }
}

/// True for identifiers that read as constants: `MAX_SIZE`, `_CACHE`, `X1`.
pub(crate) fn is_upper_case(name: &str) -> bool {
    let mut has_letter = false;
    for c in name.chars() {
        if c.is_lowercase() {
            return false;
        }
        if c.is_alphabetic() {
            has_letter = true;
        }
    }
    has_letter
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_line_collapses_and_cuts() {
        assert_eq!(one_line("a   b\n  c", 80), "a b c");
        assert_eq!(one_line("abcdefghij", 4), "abcd…");
        assert_eq!(one_line("  ", 4), "");
    }

    #[test]
    fn body_hash_ignores_trailing_whitespace_and_crlf() {
        assert_eq!(body_hash("def f():\r\n    return 1  \r\n"), body_hash("def f():\n    return 1\n"));
        assert_ne!(body_hash("def f():\n    return 1"), body_hash("def f():\n    return 2"));
        assert_eq!(body_hash("x").len(), 16);
    }

    #[test]
    fn constants_are_recognised() {
        assert!(is_upper_case("MAX_SIZE"));
        assert!(is_upper_case("_CACHE"));
        assert!(!is_upper_case("Cache"));
        assert!(!is_upper_case("___"));
    }
}
