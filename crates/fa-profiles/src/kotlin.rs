//! Kotlin backend (Kotlin/JVM): Gradle projects with sources in src/main/kotlin, run as
//! gradle run. The JVM side is the Java backend's. Kotlin's own part is reading the sources
//! (top-level functions, object and companion members, extension functions).

use crate::backend::{Lang, Profile};
use crate::java::{self, Method, Runner};
use crate::measurement::Ctx;
use anyhow::{Result, ensure};
use std::fs;
use std::path::{Path, PathBuf};

/// A Gradle build with Kotlin sources is a Kotlin app.
pub fn refine(lang: Lang, program: &str, root: &Path) -> Lang {
    let build = java::runner(program) == Some(Runner::Gradle);
    if lang == Lang::Java && build && !kotlin_files(root).is_empty() { Lang::Kotlin } else { lang }
}

fn kotlin_files(root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else { continue };
        for e in entries.flatten() {
            let p = e.path();
            let name = e.file_name().to_string_lossy().into_owned();
            if p.is_dir() {
                if !name.starts_with('.') && !["build", "target", "out", "node_modules"].contains(&name.as_str()) {
                    stack.push(p);
                }
            } else if name.ends_with(".kt") && in_kotlin_sources(&p) {
                out.push(p);
            }
        }
    }
    out.sort();
    out
}

/// .../src/main/kotlin/...
fn in_kotlin_sources(p: &Path) -> bool {
    let parts: Vec<String> = p.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect();
    parts.windows(3).any(|w| w == ["src", "main", "kotlin"])
}

// ------------------------------------------------------------------ reading Kotlin

/// The source with comments, strings and char literals blanked out (same length, newlines kept),
/// so braces, parentheses and keywords can be found by scanning. A literal keeps its quotes, so a
/// line that ends with one still ends with something (`= c == 'a'` doesn't end with `==`).
fn code_only(src: &str) -> String {
    let b = src.as_bytes();
    let mut out = b.to_vec();
    let mut i = 0;
    while i < b.len() {
        let end = if b[i..].starts_with(b"//") {
            b[i..].iter().position(|&c| c == b'\n').map_or(b.len(), |p| i + p)
        } else if b[i..].starts_with(b"/*") {
            let (mut depth, mut j) = (0, i);
            while j < b.len() {
                if b[j..].starts_with(b"/*") {
                    depth += 1;
                    j += 2;
                } else if b[j..].starts_with(b"*/") {
                    depth -= 1;
                    j += 2;
                    if depth == 0 {
                        break;
                    }
                } else {
                    j += 1;
                }
            }
            j
        } else if b[i] == b'"' || b[i] == b'\'' {
            string_end(b, i)
        } else {
            i += 1;
            continue;
        };
        for c in &mut out[i..end] {
            if *c != b'\n' {
                *c = b' ';
            }
        }
        // a terminated literal keeps its quotes (a comment, or a literal the file ends in, doesn't)
        if (b[i] == b'"' || b[i] == b'\'') && end - i >= 2 && b[end - 1] == b[i] {
            out[i] = b[i];
            out[end - 1] = b[i];
        }
        i = end;
    }
    String::from_utf8(out).unwrap_or_default()
}

/// Where the string (raw """ too) or char literal starting at i ends, ${...} templates included.
fn string_end(b: &[u8], i: usize) -> usize {
    if b[i] == b'\'' {
        let mut j = i + 1;
        while j < b.len() && b[j] != b'\'' {
            j += if b[j] == b'\\' { 2 } else { 1 };
        }
        return (j + 1).min(b.len());
    }
    let raw = b[i..].starts_with(b"\"\"\"");
    let mut j = i + if raw { 3 } else { 1 };
    while j < b.len() {
        if raw && b[j..].starts_with(b"\"\"\"") {
            // a raw string can end with extra quotes: """a"""" is the string a"
            let mut k = j + 3;
            while k < b.len() && b[k] == b'"' {
                k += 1;
            }
            return k;
        }
        if !raw && b[j] == b'"' {
            return j + 1;
        }
        if !raw && b[j] == b'\\' {
            j += 2;
            continue;
        }
        if b[j..].starts_with(b"${") {
            let mut depth = 0;
            while j < b.len() {
                match b[j] {
                    b'{' => depth += 1,
                    b'}' => {
                        depth -= 1;
                        if depth == 0 {
                            break;
                        }
                    }
                    b'"' | b'\'' => {
                        j = string_end(b, j);
                        continue;
                    }
                    _ => {}
                }
                j += 1;
            }
        }
        j += 1;
    }
    b.len()
}

/// The last byte of the expression body whose `=` is at `eq` (in code_only text): it runs to a
/// line break outside brackets, unless the line ends with an operator or the next one goes on
/// with one (`.call()`, `?: x`, `&& y`, `else`), or to the bracket that closes around it.
fn expression_end(code: &[u8], eq: usize) -> usize {
    let mut depth = 0i32;
    let mut k = eq + 1;
    while k < code.len() {
        match code[k] {
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' if depth == 0 => break,
            b')' | b']' | b'}' => depth -= 1,
            b';' if depth == 0 => break,
            b'\n' if depth == 0 => {
                let so_far = code[eq + 1..k].trim_ascii();
                let rest = code[k..].trim_ascii_start();
                // `=` ends the line: the body starts on the next one
                let open = so_far.is_empty();
                // (not `!` or `>`: `x!!` and `as List<Int>` can end one)
                let dangling = so_far.last().is_some_and(|ch| b"=+-*/%&|<,.:?".contains(ch));
                let goes_on =
                    [&b"."[..], b"?.", b"?:", b"&&", b"||", b"as ", b"as?"].iter().any(|w| rest.starts_with(w))
                        || word_at(rest, 0, "else");
                if !(open || dangling || goes_on) {
                    break;
                }
            }
            _ => {}
        }
        k += 1;
    }
    code[..k].trim_ascii_end().len().saturating_sub(1).max(eq)
}

/// The index of the bracket matching the one at `open` (in code_only text).
fn matching(code: &[u8], open: usize) -> Option<usize> {
    let (o, c) = (
        code[open],
        match code[open] {
            b'(' => b')',
            b'{' => b'}',
            b'<' => b'>',
            _ => b']',
        },
    );
    let mut depth = 0;
    let mut k = open;
    while k < code.len() {
        if o == b'<' && code[k] == b'-' && code.get(k + 1) == Some(&b'>') {
            k += 2;
            continue;
        }
        let ch = code[k];
        if ch == o {
            depth += 1;
        } else if ch == c {
            depth -= 1;
            if depth == 0 {
                return Some(k);
            }
        }
        k += 1;
    }
    None
}

fn is_ident(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_'
}

/// The whole word at i (no identifier characters right before or after).
fn word_at(code: &[u8], i: usize, word: &str) -> bool {
    code[i..].starts_with(word.as_bytes())
        && (i == 0 || !is_ident(code[i - 1]))
        && code.get(i + word.len()).is_none_or(|&c| !is_ident(c))
}

fn words(text: &str) -> Vec<&str> {
    text.split(|c: char| !(c.is_alphanumeric() || c == '_' || c == '@')).filter(|w| !w.is_empty()).collect()
}

#[derive(Clone)]
enum Scope {
    Top,
    /// a class, object or companion: its JVM class and how Kotlin code names it
    Type {
        jvm: String,
        name: String,
        object: bool,
    },
    Other,
}

const IO: &[&str] = &[
    "println(",
    "print(",
    "readLine(",
    "readln(",
    "File(",
    "java.io.",
    "kotlin.io.",
    "Files.",
    "System.out",
    "System.err",
    "Paths.",
    "URL(",
    "Socket(",
    "ProcessBuilder(",
    "Runtime.getRuntime",
];
const NONDET: &[&str] = &[
    "Random",
    "random(",
    "shuffled(",
    "shuffle(",
    "currentTimeMillis",
    "nanoTime",
    "UUID",
    "Clock.",
    "Instant.now",
    "LocalDate.now",
    "LocalDateTime.now",
];
const COROUTINES: &[&str] = &["launch", "async", "runBlocking", "withContext", "delay("];

/// Every function fast-anything can name in one Kotlin file.
fn describe_file(path: &Path) -> Vec<Method> {
    let Ok(src) = fs::read_to_string(path) else { return vec![] };
    let code = code_only(&src);
    let c = code.as_bytes();
    let line_of = |pos: usize| src[..pos].matches('\n').count() as u32 + 1;

    let package = code
        .lines()
        .find_map(|l| l.trim().strip_prefix("package ").map(|p| p.trim().trim_end_matches(';').to_string()))
        .unwrap_or_default();
    let qualify = |name: &str| if package.is_empty() { name.to_string() } else { format!("{package}.{name}") };
    // top-level functions live in <File>Kt, or the name @file:JvmName gives
    let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let file_class = src
        .find("@file:JvmName(\"")
        .and_then(|i| src[i + 15..].split('"').next().map(String::from))
        .unwrap_or_else(|| {
            let mut chars = stem.chars();
            chars.next().map(|f| f.to_uppercase().collect::<String>() + chars.as_str()).unwrap_or_default() + "Kt"
        });

    struct Found {
        jvm: String,
        owner: String,
        decl: usize,
        name: String,
        returns: Option<String>,
        body: Option<(usize, usize)>,
        expression: bool,
        prefix: String,
        generic: bool,
        instance: bool,
    }
    let mut found: Vec<Found> = Vec::new();
    let mut stack = vec![Scope::Top];
    let mut boundary = 0; // where the current statement's header starts
    let mut i = 0;
    while i < c.len() {
        match c[i] {
            b'{' => {
                let header = code[boundary..i].trim();
                let w = words(header);
                let parent = stack.last().cloned().unwrap_or(Scope::Other);
                let scope = if matches!(parent, Scope::Other) || w.contains(&"fun") {
                    Scope::Other
                } else if let Some(k) = w.iter().position(|x| *x == "object") {
                    let anonymous = header.contains('=')
                        || header[header.find("object").unwrap_or(0) + 6..].trim_start().starts_with(':');
                    let companion = k > 0 && w[k - 1] == "companion";
                    let named = w
                        .get(k + 1)
                        .filter(|n| n.chars().next().is_some_and(char::is_alphabetic))
                        .map(|n| n.to_string());
                    match (&parent, anonymous, companion) {
                        (_, true, _) => Scope::Other,
                        (Scope::Type { jvm, name, .. }, _, true) => {
                            let own = named.unwrap_or_else(|| "Companion".into());
                            Scope::Type { jvm: format!("{jvm}${own}"), name: name.clone(), object: true }
                        }
                        (Scope::Top, _, false) => {
                            let own = named.unwrap_or_default();
                            Scope::Type { jvm: qualify(&own), name: own, object: true }
                        }
                        (Scope::Type { jvm, name, .. }, _, false) => {
                            let own = named.unwrap_or_default();
                            Scope::Type { jvm: format!("{jvm}${own}"), name: format!("{name}.{own}"), object: true }
                        }
                        _ => Scope::Other,
                    }
                } else if let Some(k) = w.iter().position(|x| *x == "class" || *x == "interface") {
                    let own = w.get(k + 1).map(|s| s.to_string()).unwrap_or_default();
                    match &parent {
                        Scope::Top => Scope::Type { jvm: qualify(&own), name: own, object: false },
                        Scope::Type { jvm, name, .. } => {
                            Scope::Type { jvm: format!("{jvm}${own}"), name: format!("{name}.{own}"), object: false }
                        }
                        Scope::Other => Scope::Other,
                    }
                } else {
                    Scope::Other
                };
                stack.push(scope);
                boundary = i + 1;
            }
            b'}' => {
                stack.pop();
                boundary = i + 1;
            }
            b';' => boundary = i + 1,
            b'f' if word_at(c, i, "fun") => {
                // A method of a class needs an object: it is named in the profile and blocked.
                let collect = match stack.last() {
                    Some(Scope::Top) => Some((qualify(&file_class), file_class.clone(), false)),
                    Some(Scope::Type { jvm, name, object }) => {
                        Some((jvm.clone(), name.rsplit('.').next().unwrap_or(name).to_string(), !object))
                    }
                    _ => None,
                };
                if let Some((jvm, owner, instance)) = collect {
                    // the declaration: its line (modifiers) and the annotation lines right above it
                    let line_start = |pos: usize| code[..pos].rfind('\n').map_or(0, |p| p + 1);
                    let mut prefix_start = line_start(i).max(boundary);
                    while prefix_start > boundary {
                        let above = line_start(prefix_start - 1).max(boundary);
                        if !code[above..prefix_start].trim().starts_with('@') {
                            break;
                        }
                        prefix_start = above;
                    }
                    while prefix_start < i && c[prefix_start].is_ascii_whitespace() {
                        prefix_start += 1;
                    }
                    let mut j = i + 3;
                    while j < c.len() && c[j].is_ascii_whitespace() {
                        j += 1;
                    }
                    // `fun interface Validator {` declares a type, not a function
                    if word_at(c, j, "interface") {
                        i += 3;
                        continue;
                    }
                    let generic = c.get(j) == Some(&b'<');
                    if generic {
                        j = matching(c, j).map_or(c.len(), |k| k + 1);
                    }
                    let Some(open) = c[j..].iter().position(|&ch| ch == b'(').map(|p| j + p) else {
                        i += 3;
                        continue;
                    };
                    let target = code[j..open].trim();
                    // `fun String.shout`: an extension is named without its receiver
                    let name = match target.rfind('.') {
                        Some(dot) if target[..dot].matches('<').count() == target[..dot].matches('>').count() => {
                            &target[dot + 1..]
                        }
                        _ => target,
                    };
                    let Some(close) = matching(c, open) else { break };
                    let mut k = close + 1;
                    while k < c.len() && c[k].is_ascii_whitespace() && c[k] != b'\n' {
                        k += 1;
                    }
                    let mut returns = None;
                    if c.get(k) == Some(&b':') {
                        let mut depth = 0usize;
                        let start = k + 1;
                        while k < c.len() {
                            if c[k] == b'-' && c.get(k + 1) == Some(&b'>') {
                                k += 2;
                                continue;
                            }
                            match c[k] {
                                b'<' | b'(' => depth += 1,
                                b'>' | b')' => depth = depth.saturating_sub(1),
                                b'{' | b'=' | b'\n' if depth == 0 => break,
                                _ => {}
                            }
                            k += 1;
                        }
                        returns = Some(src[start..k].trim().to_string());
                    }
                    while k < c.len() && c[k].is_ascii_whitespace() {
                        k += 1;
                    }
                    let (body, expression) = match c.get(k) {
                        Some(b'{') => (matching(c, k).map(|e| (k, e)), false),
                        Some(b'=') => (Some((k, expression_end(c, k))), true),
                        _ => (None, false),
                    };
                    found.push(Found {
                        jvm,
                        owner,
                        decl: i,
                        name: name.trim().to_string(),
                        returns,
                        body,
                        expression,
                        prefix: code[prefix_start..i].to_string(),
                        generic,
                        instance,
                    });
                    // skip the signature; the body's braces are scanned as usual
                    i = close + 1;
                    continue;
                }
                i += 3;
                continue;
            }
            _ => {}
        }
        i += 1;
    }

    let names: Vec<String> = found.iter().map(|f| f.name.clone()).collect();
    found
        .into_iter()
        .map(|f| {
            let mut blockers = Vec::new();
            let modifiers = words(&f.prefix);
            if modifiers.contains(&"suspend") {
                blockers.push("suspend function".to_string());
            }
            if modifiers.contains(&"inline") {
                blockers.push("inline function".to_string());
            }
            if f.generic {
                blockers.push("generic".to_string());
            }
            if f.instance {
                blockers.push("instance method".to_string());
            }
            if f.body.is_none() {
                blockers.push("no body".to_string());
            }
            match f.returns.as_deref() {
                None if f.expression => blockers.push("expression body without a declared return type".to_string()),
                None | Some("Unit") => blockers.push("returns nothing (Unit)".to_string()),
                _ => {}
            }
            let body = f.body.map(|(b, e)| &code[b..=e]).unwrap_or_default();
            let io: Vec<&str> = IO.iter().filter(|w| body.contains(*w)).map(|w| w.trim_end_matches('(')).collect();
            if !io.is_empty() {
                blockers.push(format!("does I/O: {}", io[..io.len().min(3)].join(", ")));
            }
            let nondet: Vec<&str> =
                NONDET.iter().filter(|w| body.contains(*w)).map(|w| w.trim_end_matches(['(', '.'])).collect();
            if !nondet.is_empty() {
                blockers.push(format!("not deterministic: {}", nondet[..nondet.len().min(3)].join(", ")));
            }
            let b = body.as_bytes();
            if COROUTINES.iter().any(|w| (0..b.len()).any(|k| word_at(b, k, w.trim_end_matches('(')))) {
                blockers.push("uses coroutines".to_string());
            }
            let calls: Vec<String> = names
                .iter()
                .filter(|n| {
                    **n != f.name
                        && (0..b.len())
                            .any(|k| word_at(b, k, n) && b[k + n.len()..].trim_ascii_start().starts_with(b"("))
                })
                .cloned()
                .collect();
            let end = f.body.map_or_else(|| src[f.decl..].find('\n').map_or(src.len(), |p| f.decl + p), |(_, e)| e + 1);
            Method {
                class: f.jvm,
                owner: f.owner,
                name: f.name,
                path: path.to_path_buf(),
                line: line_of(f.decl),
                end_line: line_of(end.saturating_sub(1)),
                blockers,
                calls,
            }
        })
        .filter(|m| !m.name.is_empty())
        .collect()
}

fn describe(ctx: &Ctx) -> Result<Vec<Method>> {
    let files = kotlin_files(&ctx.root);
    ensure!(!files.is_empty(), "no Kotlin sources (src/main/kotlin) in this project");
    Ok(files.iter().flat_map(|f| describe_file(f)).collect())
}

pub fn profile(ctx: &Ctx, program: &str, args: &[String], duration: Option<f64>) -> Result<Profile> {
    java::profile_with(ctx, program, args, duration, |_| describe(ctx))
}

// ------------------------------------------------------------------ editing the source

#[cfg(test)]
mod tests {

    use super::*;

    fn describe_text(name: &str, text: &str) -> Vec<Method> {
        let dir =
            std::env::temp_dir().join(format!("fa-kt-{}-{name}", std::process::id())).join("src/main/kotlin/demo");
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join(name);
        fs::write(&file, text).unwrap();
        let out = describe_file(&file);
        let _ = fs::remove_dir_all(dir.ancestors().nth(4).unwrap());
        out
    }

    #[test]
    fn reads_kotlin_functions() {
        let ms = describe_text(
            "fuzzy.kt",
            "package demo\n\n// fun commented(x: Int): Int { return x }\nval s = \"fun inString(x: Int) { ${ \"}\" }\"\n\n\
             fun levenshtein(a: String, b: String): Int {\n    return a.length + helper(b)\n}\n\n\
             private fun helper(s: String) = s.length\n\n\
             fun String.shout(times: Int = 2): String {\n    return this.repeat(times)\n}\n\n\
             object Stats {\n    @JvmStatic\n    fun mean(xs: List<Double>): Double {\n        val f = fun(y: Int): Int { return y }\n        return xs.sum() / xs.size\n    }\n}\n\n\
             class Box(val v: Int) {\n    fun get(): Int { return v }\n    companion object {\n        fun make(v: Int): Box { return Box(v) }\n    }\n}\n\n\
             suspend fun later(x: Int): Int { return x }\nfun log(x: Int) { println(x) }\n",
        );
        let by = |n: &str| {
            ms.iter()
                .find(|m| m.name == n)
                .unwrap_or_else(|| panic!("no {n}: {:?}", ms.iter().map(|m| &m.name).collect::<Vec<_>>()))
        };
        let names: Vec<&str> = ms.iter().map(|m| m.name.as_str()).collect();
        assert!(!names.contains(&"commented") && !names.contains(&"inString"), "{names:?}");
        // A method of a class is named, so a profile can point at it, and marked as using its object.
        assert_eq!(by("get").class, "demo.Box");
        assert!(by("get").blockers.iter().any(|b| b.starts_with("instance method")));
        assert!(by("make").blockers.is_empty(), "{:?}", by("make").blockers);
        let lev = by("levenshtein");
        assert_eq!((lev.class.as_str(), lev.line), ("demo.FuzzyKt", 6));
        assert!(lev.blockers.is_empty() && lev.calls == ["helper"], "{:?} {:?}", lev.blockers, lev.calls);
        assert!(by("helper").blockers.iter().any(|b| b.starts_with("expression body")));
        assert_eq!(by("shout").class, "demo.FuzzyKt", "an extension is named without its receiver");
        assert_eq!(by("mean").class, "demo.Stats");
        assert_eq!(by("make").class, "demo.Box$Companion");
        assert!(by("later").blockers.contains(&"suspend function".to_string()));
        assert!(
            by("log").blockers.iter().any(|b| b.contains("I/O"))
                && by("log").blockers.iter().any(|b| b.contains("Unit"))
        );
        let named = describe_text("tools.kt", "@file:JvmName(\"Tools\")\npackage demo\nfun one(): Int { return 1 }\n");
        assert_eq!(named[0].class, "demo.Tools");
    }

    #[test]
    fn an_expression_body_that_ends_in_a_literal_ends_there() {
        let text = "package demo\n\n\
                    fun isVowel(c: Char): Boolean = c == 'a' || c == 'e' || c == 'u'\n\n\
                    fun greet(name: String): String = \"Hello, \" + name + \"!\"\n\n\
                    fun orElse(s: String?): String = s ?: \"x\"\n\n\
                    fun lit(): String = \"lit\"\n\n\
                    fun raw(): String = \"\"\"a\"b\"\"\"\n\n\
                    fun main() { println(\"hi\") }\n";
        let ms = describe_text("lits.kt", text);
        let lines: Vec<(&str, u32, u32)> = ms.iter().map(|m| (m.name.as_str(), m.line, m.end_line)).collect();
        assert_eq!(
            lines,
            [("isVowel", 3, 3), ("greet", 5, 5), ("orElse", 7, 7), ("lit", 9, 9), ("raw", 11, 11), ("main", 13, 13)]
        );
        for m in ms.iter().filter(|m| m.name != "main") {
            // none of them reaches into main: no I/O blocker, and no call to it
            assert!(m.blockers.iter().all(|b| !b.contains("I/O")), "{}: {:?}", m.name, m.blockers);
            assert!(m.calls.is_empty(), "{}: {:?}", m.name, m.calls);
        }
    }

    #[test]
    fn a_fun_interface_doesnt_hide_the_functions_after_it() {
        let text = "package demo\n\nfun interface Validator {\n    fun validate(x: Int): Boolean\n}\n\n\
                    fun first(x: Int): Int {\n    return x + 1\n}\n\nfun second(x: Int): Int {\n    return x * 2\n}\n";
        let ms = describe_text("iface.kt", text);
        let names: Vec<&str> = ms.iter().map(|m| m.name.as_str()).collect();
        assert_eq!(names, ["first", "second"]);
        assert_eq!((ms[0].line, ms[1].line), (7, 11));
    }

    #[test]
    fn expression_bodies_are_portable() {
        let text = "package demo\n\nfun twice(xs: List<Int>): List<Int> =\n    xs.map { it * 2 }\n        .filter { it > 0 }\n\n\
                    fun total(xs: IntArray): Long = xs.fold(0L) { s, x ->\n    s + x\n}\n\n\
                    fun noisy(x: Int): Int = x.also { println(it) }\n\nfun after(x: Int): Int {\n    return x\n}\n";
        let ms = describe_text("expr.kt", text);
        let by = |n: &str| ms.iter().find(|m| m.name == n).unwrap();
        assert!(by("twice").blockers.is_empty(), "{:?}", by("twice").blockers);
        assert_eq!((by("twice").line, by("twice").end_line), (3, 5));
        assert_eq!((by("total").line, by("total").end_line), (7, 9));
        assert!(by("noisy").blockers.iter().any(|b| b.contains("I/O")), "{:?}", by("noisy").blockers);
        assert!(by("after").blockers.is_empty());
    }

    #[test]
    fn function_type_return_types_keep_body_and_blockers() {
        let text = "package demo\n\n\
                    fun makeAdder(x: Int): (Int) -> Int {\n    return { y -> helper(x, y) }\n}\n\n\
                    fun builders(): List<() -> Unit> = listOf { println(\"hi\") }\n\n\
                    fun curry(): (Int) -> (Int) -> Int =\n    { a -> { b -> a + b } }\n\n\
                    fun <F : () -> Unit> runWith(f: F) {\n    f()\n}\n\n\
                    private fun helper(a: Int, b: Int): Int = a + b\n";
        let ms = describe_text("arrows.kt", text);
        let by = |n: &str| {
            ms.iter()
                .find(|m| m.name == n)
                .unwrap_or_else(|| panic!("no {n}: {:?}", ms.iter().map(|m| &m.name).collect::<Vec<_>>()))
        };
        let adder = by("makeAdder");
        assert_eq!((adder.line, adder.end_line), (3, 5));
        assert!(adder.blockers.is_empty(), "{:?}", adder.blockers);
        assert_eq!(adder.calls, ["helper"]);

        let builders = by("builders");
        assert_eq!((builders.line, builders.end_line), (7, 7));
        assert!(builders.blockers.iter().any(|b| b.contains("I/O")), "{:?}", builders.blockers);
        assert!(builders.blockers.iter().all(|b| !b.starts_with("no body")), "{:?}", builders.blockers);

        let curry = by("curry");
        assert_eq!((curry.line, curry.end_line), (9, 10));
        assert!(curry.blockers.is_empty(), "{:?}", curry.blockers);

        let runner = by("runWith");
        assert_eq!((runner.line, runner.end_line), (12, 14));
        assert!(runner.blockers.iter().any(|b| b == "generic"), "{:?}", runner.blockers);
        assert!(runner.blockers.iter().any(|b| b.contains("Unit")), "{:?}", runner.blockers);
        assert!(runner.blockers.iter().all(|b| !b.starts_with("no body")), "{:?}", runner.blockers);
    }
}
