//! Vue and Svelte files. Only their `<script>` blocks are code: everything else is blanked, byte
//! for byte, so the TypeScript parser reads the blocks and every position still fits the file.

pub(crate) fn scripts_only(text: &str) -> String {
    let mut out: Vec<u8> = text.bytes().map(|b| if b == b'\n' || b == b'\r' { b } else { b' ' }).collect();
    let lower = text.to_ascii_lowercase();
    let mut at = 0;
    while let Some(found) = lower[at..].find('<').map(|i| at + i) {
        let rest = &lower[found..];
        if rest.starts_with("<!--") {
            at = rest.find("-->").map_or(text.len(), |i| found + i + 3);
            continue;
        }
        let tag = ["script", "style"].into_iter().find(|name| {
            rest[1..].starts_with(name)
                && matches!(rest.as_bytes().get(name.len() + 1), Some(b'>' | b' ' | b'\t' | b'\r' | b'\n' | b'/'))
        });
        let Some(tag) = tag else {
            at = found + 1;
            continue;
        };
        let Some(open) = tag_end(&lower, found) else { break };
        let close = format!("</{tag}");
        let end = lower[open..].find(&close).map_or(text.len(), |i| open + i);
        if tag == "script" {
            out[open..end].copy_from_slice(&text.as_bytes()[open..end]);
            // Two blocks are separate statements even without a semicolon between them.
            if end < out.len() {
                out[end] = b';';
            }
        }
        at = end.max(found + 1);
    }
    // Whole characters are either copied or blanked, so this is still UTF-8.
    String::from_utf8(out).unwrap_or_default()
}

/// The byte after the `>` that ends the tag starting at `start`, quoted attributes skipped.
fn tag_end(text: &str, start: usize) -> Option<usize> {
    let mut quote = None;
    for (i, c) in text[start..].char_indices() {
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => {}
            None if c == '"' || c == '\'' => quote = Some(c),
            None if c == '>' => return Some(start + i + 1),
            None => {}
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use fa_core::Language;

    const CARD: &str = "<!-- <script>no()</script> -->\n<script setup lang=\"ts\">\nfunction common(a: number[], b: number[]) {\n  let n = 0\n  for (const x of a) for (const y of b) if (x === y) n++\n  return n\n}\n</script>\n<template><p>{{ 'è' }}</p></template>\n<style>p { color: red }</style>\n";

    #[test]
    fn only_scripts_survive_and_positions_hold() {
        let masked = scripts_only(CARD);
        assert_eq!(masked.len(), CARD.len());
        assert_eq!(masked.lines().count(), CARD.lines().count());
        assert!(!masked.contains("template") && !masked.contains("color") && !masked.contains("no()"), "{masked}");
        assert_eq!(masked.find("function"), CARD.find("function"));
    }

    #[test]
    fn a_component_is_indexed_like_typescript() {
        let index = crate::index_file("Card.vue", CARD, Language::Vue);
        assert_eq!(index.parse_errors, 0);
        let common = index.symbols.iter().find(|s| s.name == "common").expect("common");
        assert_eq!(common.line, 3);
    }
}
