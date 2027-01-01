//! The text of the lines the time goes to, read from the measured copy when an answer is given and never
//! saved.

use std::collections::HashMap;
use std::path::Path;
use std::sync::LazyLock;

use regex::Regex;

use crate::find::findings::{Certainty, Finding, Findings, Place, from_function};
use crate::find::kinds;
use crate::find::scan::Scan;
use crate::paths;

const LONGEST: usize = 160;

/// Fewer calls than this do not make a search a repeated one.
const MANY: u64 = 50;

/// Adds the text of the hot lines, and the causes that only the text shows. A file that cannot be read leaves
/// the numbers.
pub fn quote(found: &mut Findings, scan: &Scan, base: &Path) {
    let mut files: HashMap<String, Vec<String>> = HashMap::new();
    for finding in &mut found.findings {
        if finding.kind == "repeated-call"
            && let Some(inner) = inner_search(finding, scan, base)
        {
            if finding.number <= 1 {
                found.summary = found.summary.replacen(&finding.title, &inner.title, 1);
            }
            *finding = inner;
        }
        let Some(place) = &finding.place else { continue };
        let text = files.entry(place.file.clone()).or_insert_with(|| read(base, &place.file).unwrap_or_default());
        if finding.kind == "nested-loop"
            && let Some((one, other)) = finding.lines.iter().take(2).find_map(|line| matched(line_of(text, line.line)?))
        {
            finding.label = "Matching one by one".into();
            finding.evidence.push(format!("{one} is compared with {other} for every pair"));
            finding.attempt =
                "Go through the inner list once and index it by that key. Then look each match up in the index.".into();
        }
        // Python is seen on the line after a slow comparison, when that line calls something.
        if finding.kind == "top-level"
            && let Some(first) = finding.lines.first_mut()
            && let Some(above) = first.line.checked_sub(1).filter(|above| asks_a_list(text, *above))
            && line_of(text, above)
                .is_some_and(|code| code.trim_start().starts_with("if ") && code.trim_end().ends_with(':'))
        {
            first.line = above;
            finding.place = Some(Place { line: Some(above), ..place.clone() });
        }
        let Some(place) = &finding.place else { continue };
        let calls = scan.hot.iter().find(|hot| place.is(&hot.symbol)).and_then(|hot| hot.calls);
        let by_hand = finding.lines.iter().take(1).any(|line| line_of(text, line.line).is_some_and(walks));
        if finding.kind == "hot-compute"
            && (by_hand
                || calls.is_none_or(|calls| calls >= MANY)
                    && finding.lines.iter().take(2).any(|line| searches(text, line.line)))
            || finding.kind == "top-level" && finding.lines.iter().take(1).any(|line| asks_a_list(text, line.line))
        {
            let whole = finding.kind == "hot-compute" && !by_hand;
            let kind = "linear-search-in-loop";
            finding.kind = kind.into();
            finding.family = kinds::type_of(kind);
            finding.label = kinds::name(kind);
            finding.certainty = Certainty::Likely;
            let each = if whole { "call" } else { "pass" };
            finding.evidence.push(format!("Every {each} goes through the list to find a match"));
            finding.attempt = if whole {
                "Index the list once by the value it is searched for, before the calls. Then look each one up in the index."
            } else {
                "Keep the values in a set as well, and ask the set."
            }
            .into();
            finding.keep = "Keep the first match when there are several, and the answer when there is none.".into();
            if finding.number <= 1 {
                found.port = None;
            }
        } else if matches!(finding.kind.as_str(), "hot-compute" | "top-level")
            && let Some(what) = finding.lines.iter().take(1).find_map(|line| {
                let code = without_texts(line_of(text, line.line)?);
                let again = line.loop_depth.is_some_and(|depth| depth > 0) || code.contains("=>");
                built(&code).filter(|_| again || calls.is_some_and(|calls| calls >= MANY))
            })
        {
            finding.label = "Built again each time".into();
            finding.certainty = Certainty::Likely;
            finding.evidence.push(format!("{what} is made anew for every item"));
            finding.attempt = format!("Make {what} once, outside the loop or the function, and use it for every item.");
            finding.keep = "Keep one for each set of options, and check that it holds no state between uses.".into();
            if finding.number <= 1 {
                found.port = None;
            }
        }
        for line in &mut finding.lines {
            line.code = quoted(text, line.line);
        }
    }
}

/// The search that takes most of the time of a function called again and again with the same inputs. Making it
/// quick helps every call, where keeping the answers helps only those that repeat.
fn inner_search(finding: &Finding, scan: &Scan, base: &Path) -> Option<Finding> {
    let place = finding.place.as_ref()?;
    let at = scan
        .issues
        .iter()
        .position(|issue| issue.kind == finding.kind && issue.targets.first().is_some_and(|target| place.is(target)))?;
    let mut scan = scan.clone();
    let issue = scan.issues.remove(at);
    let hot = scan.hot.iter().find(|hot| {
        let line = hot.lines.as_deref().and_then(<[_]>::first).filter(|(_, share)| *share >= finding.share * 0.6);
        issue.targets.iter().any(|target| target.same(&hot.symbol))
            && hot.calls.is_none_or(|calls| calls >= MANY)
            && line.is_some_and(|(line, _)| read(base, &hot.symbol.file).is_some_and(|text| searches(&text, *line)))
    })?;
    let inner = from_function(&scan, hot);
    (inner.kind == "hot-compute").then(|| Finding {
        number: finding.number,
        share: finding.share,
        seconds: finding.seconds,
        up_to: finding.up_to,
        evidence: std::iter::once(finding.title.clone()).chain(inner.evidence).collect(),
        ..inner
    })
}

/// The text of one line of a file, as `quote` writes it.
pub fn line(base: &Path, file: &str, line: u64) -> Option<String> {
    quoted(&read(base, file)?, u32::try_from(line).ok()?)
}

fn quoted(text: &[String], line: u32) -> Option<String> {
    let code = without_texts(line_of(text, line)?.trim());
    let code = match code.char_indices().nth(LONGEST) {
        Some((end, _)) => format!("{}…", &code[..end]),
        None => code,
    };
    (!code.is_empty()).then_some(code)
}

fn line_of(text: &[String], line: u32) -> Option<&str> {
    text.get((line as usize).wrapping_sub(1)).map(String::as_str)
}

/// The two sides of `post.author_id == author.id`, which joins two lists when it stands in a loop inside a
/// loop. Jaikishan Bagul (ProNoob-Dev) brought this case in pull request 267.
fn matched(code: &str) -> Option<(String, String)> {
    static PAIR: LazyLock<Option<Regex>> = LazyLock::new(|| {
        let side = r#"([A-Za-z_$][\w$]*)(?:\??\.|->|\[['"])([A-Za-z_][\w-]*)(?:['"]\])?"#;
        Regex::new(&format!(r"{side}\s*={{2,3}}\s*{side}")).ok()
    });
    let found = PAIR.as_ref()?.captures(code)?;
    let side = |at: usize| format!("{}.{}", &found[at], &found[at + 1]);
    (found[1] != found[3]).then(|| (side(1), side(3)))
}

/// An object on this line that is slow to make and can be used again, such as a formatter or a pattern.
fn built(code: &str) -> Option<String> {
    static COSTLY: LazyLock<Option<Regex>> = LazyLock::new(|| {
        Regex::new(
            r"\bnew\s+(Intl\.\w+|RegExp|SimpleDateFormat|DecimalFormat|ObjectMapper|Gson)\b|\b(re\.compile|Pattern\.compile|DateTimeFormatter\.ofPattern|Regex::new|regexp\.(?:Must)?Compile|template\.New)\(",
        )
        .ok()
    });
    let found = COSTLY.as_ref()?.captures(code)?;
    found.get(1).or_else(|| found.get(2)).map(|name| name.as_str().to_string())
}

/// Whether this line asks if a list holds a value: `list.includes(x)`, or `x in name` where the name is a list.
fn asks_a_list(text: &[String], line: u32) -> bool {
    static ASKS: LazyLock<Option<Regex>> =
        LazyLock::new(|| Regex::new(r"\.(?:includes|indexOf)\(|\bin\s+([A-Za-z_]\w*)\s*(?:\W|$)").ok());
    let code = line_of(text, line).map(without_texts).unwrap_or_default();
    let code = code.trim();
    let Some(found) = ASKS.as_ref().filter(|_| !code.starts_with("for ") || code.contains(".includes(")) else {
        return false;
    };
    let Some(found) = found.captures(code) else { return false };
    let Some(name) = found.get(1) else { return true };
    text.iter().any(|line| {
        let set = line.trim().strip_prefix(name.as_str()).map(str::trim_start).and_then(|rest| rest.strip_prefix('='));
        set.is_some_and(|value| value.trim_start().starts_with(['[']) || value.trim_start().starts_with("list("))
    })
}

/// Whether this line looks for one item of a list by comparing each: a loop that stops at the first match, or
/// `find(x => x.id === id)` and its like in one line.
fn searches(text: &[String], line: u32) -> bool {
    static LOOP: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new(r"^\W*(?:for|foreach|while|loop)\b").ok());
    static EQUAL: LazyLock<Option<Regex>> =
        LazyLock::new(|| Regex::new(r"[\w)\]'\x22]\s*={2,3}\s*[\w('\x22&*$@-]|\.equals\(|\beq\b").ok());
    static ASKED: LazyLock<Option<Regex>> = LazyLock::new(|| {
        Regex::new(
            r"(?i)(?:\bnext\(|\[).+\bfor\b.+\bin\b.+\bif\b|\.filter\(.+\)\s*(?:\[0\]|\.at\(0\)|\.shift\(\))|\.(?:find|findIndex|some|any|position|first\w*|detect)\s*[({]",
        )
        .ok()
    });
    let is = |rule: &LazyLock<Option<Regex>>, at: u32| {
        let code = line_of(text, at).map(without_texts);
        code.is_some_and(|code| rule.as_ref().is_some_and(|rule| rule.is_match(&code)))
    };
    let stops = |at: u32| {
        line_of(text, at)
            .is_some_and(|code| code.split(|c: char| !c.is_alphanumeric()).any(|w| w == "return" || w == "break"))
    };
    let compared = if is(&LOOP, line) && !is(&EQUAL, line) { line + 1 } else { line };
    is(&EQUAL, compared)
        && (is(&ASKED, compared)
            || (is(&LOOP, compared.saturating_sub(1)) || is(&LOOP, compared)) && (compared..compared + 3).any(stops))
}

/// A search written as one line: `while (k < used && seen[k] != i) k++;`.
fn walks(code: &str) -> bool {
    static WALK: LazyLock<Option<Regex>> = LazyLock::new(|| {
        Regex::new(
            r"^\s*(?:while|for)\s*\([^{]*\b(\w+)\s*\][^{]*(?:!=|\bstrcmp\b)[^{]*\)\s*(?:\+\+\s*(\w+)|(\w+)\s*\+\+)?\s*;",
        )
        .ok()
    });
    let Some(found) = WALK.as_ref().and_then(|walk| walk.captures(code)) else { return false };
    found.get(2).or(found.get(3)).map_or(code.contains(&format!("{}++", &found[1])), |step| *step.as_str() == found[1])
}

fn read(base: &Path, file: &str) -> Option<Vec<String>> {
    let path = paths::safe(base, file).ok()?;
    let small = std::fs::metadata(&path).ok()?.len() <= 4_000_000;
    let text = small.then(|| std::fs::read(&path)).and_then(Result::ok)?;
    Some(String::from_utf8_lossy(&text).lines().map(String::from).collect())
}

/// A line of code without what its texts say: a query, an address or a key belongs to the reader and is not
/// needed to see what the line does. A text that goes on in the next line is left out up to the end.
pub fn without_texts(code: &str) -> String {
    let mut out = String::new();
    let mut rest = code;
    while let Some(first) = rest.chars().next() {
        let mark = [r#"""""#, "'''", "\"", "'", "`"].into_iter().find(|mark| rest.starts_with(mark));
        // An apostrophe inside a word is no text: don't, Rust's lifetimes and digits as in 1'000.
        let word = |c: char| c.is_ascii_alphanumeric() || c == '_';
        let before = out.chars().next_back();
        let inside = before.is_some_and(|c| c.is_ascii_digit() || c == '<' || c == '&')
            || (out.chars().rev().take(3).count() == 3 && out.chars().rev().take(3).all(word));
        let Some(mark) = mark.filter(|mark| *mark != "'" || !inside) else {
            out.push(first);
            rest = &rest[first.len_utf8()..];
            continue;
        };
        let text = &rest[mark.len()..];
        let mut end = None;
        let mut letters = text.char_indices();
        while let Some((at, c)) = letters.next() {
            if text[at..].starts_with(mark) {
                end = Some(at);
                break;
            }
            if c == '\\' {
                letters.next();
            }
        }
        let said = &text[..end.unwrap_or(text.len())];
        out.push_str(mark);
        // A key between brackets is a name, like the one after a dot.
        let key = before == Some('[')
            && end.is_some_and(|end| text[end + mark.len()..].starts_with(']'))
            && said.len() <= 32
            && said.chars().all(word);
        out.push_str(if !key && said.chars().count() > 4 { "…" } else { said });
        match end {
            Some(end) => {
                out.push_str(mark);
                rest = &text[end + mark.len()..];
            }
            None => break,
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::super::findings::findings;
    use super::super::scan::{Hot, Issue, Scan, Symbol};
    use super::{asks_a_list, built, matched, searches, walks, without_texts};

    #[test]
    fn texts_are_left_out_and_code_stays() {
        for (code, shown) in [
            (r#"db.query("select secret from t", id)"#, r#"db.query("…", id)"#),
            (r#"x = 'ab' + "a\"bcdef" "#, r#"x = 'ab' + "…" "#),
            ("fn a<'a>(x: &'a str) {", "fn a<'a>(x: &'a str) {"),
            ("if post['author_id'] == x['two words']:", "if post['author_id'] == x['…']:"),
            ("n = 1'000'000;", "n = 1'000'000;"),
            (r#"sql = """select a"#, r#"sql = """…"#),
            ("s = `https://x.y/${key}` + é", "s = `…` + é"),
        ] {
            assert_eq!(without_texts(code), shown);
        }
    }

    #[test]
    fn a_search_through_a_list_is_seen() {
        let found = |code: &str, line: u32| searches(&code.lines().map(String::from).collect::<Vec<_>>(), line);
        let python = "for c in customers:\n    if c['id'] == id:\n        return c\n";
        assert!(found(python, 1) && found(python, 2) && !found(python, 3));
        assert!(found("for _, c := range list {\n\tif c.ID == id {\n\t\treturn &c", 2));
        assert!(found("return next((c for c in items if c.id == id), None)", 1));
        assert!(found("return items.find((item) => item.id === id);", 1));
        assert!(found("return users.filter((u) => u.id === order.user)[0];", 1));
        assert!(found("return [b for a, b in self.edges if a == v]", 1));
        assert!(!found("return users.filter((u) => u.id === order.user);", 1));
        for other in [
            "for c in items:\n    if c.id == id:\n        total += 1\n        n += 1\n",
            "x = items.find('name')",
            "while a == b:\n    a = step(a)",
            "for i in range(n):\n    t = (t * 31 + i) % m\nreturn t",
        ] {
            assert!(!found(other, 1) && !found(other, 2), "{other}");
        }
    }

    #[test]
    fn a_search_inside_a_repeated_call_is_the_cause() {
        let dir = tempfile::tempdir().unwrap();
        let text = "const label = (o) =>\n  userOf(o);\nconst userOf = (o) =>\n  users.find((u) => u.id === o.user);\n";
        std::fs::write(dir.path().join("a.js"), text).unwrap();
        let symbol = |name: &str, line: u32| Symbol { file: "a.js".into(), name: name.into(), line };
        let (label, user) = (symbol("label", 1), symbol("userOf", 3));
        let hot = |symbol: &Symbol, own: f64, line: u32| Hot {
            symbol: symbol.clone(),
            own,
            total: 0.7,
            share: own,
            lines: Some(vec![(line, 0.65)]),
            calls: Some(900),
            distinct: Some(90),
            ..Hot::default()
        };
        let scan = Scan {
            seconds: 1.0,
            profile_seconds: Some(1.0),
            hot: vec![hot(&user, 0.65, 4), hot(&label, 0.01, 2)],
            issues: vec![Issue {
                kind: "repeated-call".into(),
                title: "`label` runs 900 times for about 90 different inputs".into(),
                targets: vec![label, user],
                share: 0.66,
                ..Issue::default()
            }],
            ..Scan::default()
        };
        let mut found = findings(&scan);
        super::quote(&mut found, &scan, dir.path());
        let first = &found.findings[0];
        assert_eq!((first.kind.as_str(), first.number), ("linear-search-in-loop", 1), "{first:?}");
        assert_eq!(first.place.as_ref().and_then(|place| place.line), Some(4));
        assert!(first.attempt.contains("Index the list once"), "{}", first.attempt);
    }

    #[test]
    fn an_object_that_could_be_used_again_is_seen() {
        for (code, what) in [
            ("rows.map((r) => new Intl.NumberFormat('en', o).format(r.n))", Some("Intl.NumberFormat")),
            ("m = re.compile(p).match(line)", Some("re.compile")),
            ("const m = new Map();", None),
            ("pattern.compile_all()", None),
        ] {
            assert_eq!(built(code).as_deref(), what, "{code}");
        }
    }

    #[test]
    fn a_question_to_a_list_is_told_from_one_to_a_set() {
        let asks = |code: &str, line: u32| asks_a_list(&code.lines().map(String::from).collect::<Vec<_>>(), line);
        assert!(asks("seen = []\nfor x in xs:\n    if x not in seen:", 3));
        assert!(!asks("seen = set()\nfor x in xs:\n    if x not in seen:", 3));
        assert!(!asks("xs = [1]\nfor x in xs:", 2));
        assert!(asks("for (const i of n) if (!seen.includes(i)) seen.push(i);", 1));
    }

    #[test]
    fn a_search_by_hand_in_one_line_is_seen() {
        for code in [
            "        while (k < used && seen[k] != i) k++;",
            "while (k < n && strcmp(names[k], name) != 0) ++k;",
            "for (k = 0; k < n && ids[k] != id; k++);",
        ] {
            assert!(walks(code), "{code}");
        }
        for code in ["while (x[i] != 0) { work(x[i]); i++; }", "while (k < n) k++;", "while (a[j] != b) k++;"] {
            assert!(!walks(code), "{code}");
        }
    }

    #[test]
    fn a_comparison_of_two_keys_is_seen() {
        let found = |code: &str| matched(code).map(|(one, other)| format!("{one} {other}"));
        assert_eq!(found("if post['author_id'] == author['id']:").as_deref(), Some("post.author_id author.id"));
        assert_eq!(found("if (post.authorId === author.id) x()").as_deref(), Some("post.authorId author.id"));
        for other in ["if a.x == a.y:", "if a[i] == b[j]:", "x.y = z.w", "if a.x == 3:"] {
            assert_eq!(found(other), None, "{other}");
        }
    }
}
