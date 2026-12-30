//! Which files `discover` lists.

use super::*;
use crate::{IndexOptions, discover};

fn found(p: &Project, opts: &IndexOptions) -> Vec<String> {
    discover(p.root(), opts).expect("discover")
}

fn all(p: &Project) -> Vec<String> {
    found(p, &IndexOptions::default())
}

#[test]
fn lists_python_javascript_and_typescript_files_sorted_with_forward_slashes() {
    let p = Project::new();
    for f in ["z.py", "b/y.ts", "a.js", "b/c/x.tsx", "b/w.mjs", "notes.md", "data.json"] {
        p.write(f, "x\n");
    }
    assert_eq!(all(&p), vec!["a.js", "b/c/x.tsx", "b/w.mjs", "b/y.ts", "z.py"]);
}

#[test]
fn skips_the_always_ignored_folders_at_any_depth() {
    let p = Project::new();
    p.write("keep.py", "x = 1\n");
    for d in [
        ".git",
        ".fast",
        "node_modules",
        ".venv",
        "venv",
        "__pycache__",
        "dist",
        "build",
        ".next",
        "coverage",
        "target",
    ] {
        p.write(&format!("{d}/inner.py"), "x = 1\n");
        p.write(&format!("pkg/{d}/inner.js"), "x = 1\n");
    }
    assert_eq!(all(&p), vec!["keep.py"]);
}

#[test]
fn honours_gitignore_files_with_or_without_a_git_repo() {
    let p = Project::new();
    p.write(".gitignore", "generated/\n*.tmp.py\n!keep.tmp.py\n/only_root.py\n");
    p.write("src/a.py", "x = 1\n");
    p.write("generated/g.py", "x = 1\n");
    p.write("src/scratch.tmp.py", "x = 1\n");
    p.write("src/keep.tmp.py", "x = 1\n");
    p.write("only_root.py", "x = 1\n");
    p.write("sub/only_root.py", "x = 1\n");
    assert_eq!(all(&p), vec!["src/a.py", "src/keep.tmp.py", "sub/only_root.py"]);
}

#[test]
fn a_nested_gitignore_applies_to_its_own_folder() {
    let p = Project::new();
    p.write("a/.gitignore", "secret.py\n");
    p.write("a/secret.py", "x = 1\n");
    p.write("a/open.py", "x = 1\n");
    p.write("b/secret.py", "x = 1\n");
    assert_eq!(all(&p), vec!["a/open.py", "b/secret.py"]);
}

#[test]
fn skips_minified_declaration_and_oversized_files() {
    let p = Project::new();
    p.write("app.js", "function a() { return 1; }\n");
    p.write("app.min.js", "function a(){return 1}\n");
    p.write("types.d.ts", "export declare function f(): void;\n");
    p.write("stub.pyi", "def f() -> None: ...\n");
    p.write("long_line.js", &format!("var x = '{}';\n", "a".repeat(5_100)));
    p.write("fine_line.js", &format!("var x = '{}';\n", "a".repeat(4_900)));
    p.write_bytes(
        "huge.py",
        &vec![b'#'; 1_600_000]
            .iter()
            .enumerate()
            .map(|(i, b)| if i % 80 == 79 { b'\n' } else { *b })
            .collect::<Vec<u8>>(),
    );
    assert_eq!(all(&p), vec!["app.js", "fine_line.js"]);
}

#[test]
fn scanners_with_bounded_number_tables_are_code_but_minified_data_stays_out() {
    let p = Project::new();
    let table = format!("var identifierPart = [{}6e3, 43e3];", "1024, 1026, ".repeat(480));
    let code = format!(
        "{}\nfunction scan(c) {{ return identifierPart.includes(c); }}\n",
        "// Scanner rules use Unicode identifier intervals.\n".repeat(165)
    );
    p.write("scanner.js", &format!("{table}\n{code}"));
    let typed = table.replace("var identifierPart", "export const identifierPart: number[]");
    p.write("lexer.ts", &format!("{typed}\r\n{code}"));
    p.write("just-data.js", &table);
    p.write("bundle.min.js", &format!("{table}\n{code}"));
    p.write("other.py", &format!("{table}\n{code}"));
    p.write("calls.js", &format!("{}\n{code}", table.replace("6e3", "next()")));
    p.write("mixed.js", &format!("{table}\nlet s = '{}';\n{code}", "s".repeat(5_100)));
    p.write("too-much.js", &format!("{}{}", format!("{table}\n").repeat(12), code.repeat(12)));
    assert_eq!(all(&p), vec!["lexer.ts", "scanner.js"]);
    let built = p.build();
    assert_eq!(built.report.files_parsed, 2);
    assert!(built.report.parse_errors.is_empty());
    for file in &built.graph.files {
        assert!(file.symbols.iter().any(|s| s.name == "scan"), "{}", file.path);
    }
}

#[test]
fn standalone_unicode_ranges_do_not_hide_the_surrounding_source() {
    let p = Project::new();
    let ranges = r"\xA0-\xFF\u0300-\u036F".repeat(240);
    let pattern = format!(r"/[#*0-9]\uFE0F?|\uD83C[{ranges}](?:\u200D)?/g");
    let code = "// The scanner checks each input token.\n".repeat(180);
    let declared = format!("var ID_Start = /[{ranges}]/;");
    let returned = format!("function scan() {{\n  return {pattern};\n}}\n");
    p.write("identifier.ts", &format!("{declared}\r\n{code}function scan(c) {{ return ID_Start.test(c); }}"));
    p.write("emoji.mjs", &format!("{code}{returned}"));
    p.write("bundle.min.js", &format!("{code}{returned}"));
    p.write("other.py", &format!("{code}{returned}"));
    p.write("only-data.js", &declared);
    p.write("trailing.js", &format!("{code}{declared} run();"));
    p.write("inline.js", &format!("{code}const x = {pattern}; run(); const y = /a/;"));
    p.write("call.js", &format!("{code}const x = compile({pattern});"));
    p.write("bad-escape.js", &format!(r"{code}const x = /[{ranges}\u12]/;"));
    p.write("plain.js", &format!("{code}const x = /{}/;", "x".repeat(5100)));
    p.write("mixed.js", &format!("{code}{code}{returned}let x = '{}';", "x".repeat(5100)));
    p.write("mostly-digits.js", &format!(r"{code}const x = /[\u00A0{}]/;", "0".repeat(5100)));
    p.write("too-much.js", &format!("{code}{returned}").repeat(14));
    assert_eq!(all(&p), vec!["emoji.mjs", "identifier.ts"]);
    let built = p.build();
    assert_eq!(built.report.files_parsed, 2);
    assert!(built.report.parse_errors.is_empty());
    for file in &built.graph.files {
        assert!(file.symbols.iter().any(|s| s.name == "scan"), "{}", file.path);
    }
}

#[test]
fn include_and_exclude_are_globs_on_relative_paths() {
    let p = Project::new();
    for f in ["src/a.py", "src/deep/b.py", "tests/t.py", "src/c.js", "tools/x.py"] {
        p.write(f, "x = 1\n");
    }
    let only_src = IndexOptions { include: vec!["src/**".into()], ..IndexOptions::default() };
    assert_eq!(found(&p, &only_src), vec!["src/a.py", "src/c.js", "src/deep/b.py"]);
    let by_name = IndexOptions { include: vec!["src".into()], ..IndexOptions::default() };
    assert_eq!(
        found(&p, &by_name),
        vec!["src/a.py", "src/c.js", "src/deep/b.py"],
        "a bare folder name means everything under it"
    );
    let no_tests = IndexOptions { exclude: vec!["tests/**".into(), "**/*.js".into()], ..IndexOptions::default() };
    assert_eq!(found(&p, &no_tests), vec!["src/a.py", "src/deep/b.py", "tools/x.py"]);
    let both =
        IndexOptions { include: vec!["src/**".into()], exclude: vec!["src/deep/**".into()], ..IndexOptions::default() };
    assert_eq!(found(&p, &both), vec!["src/a.py", "src/c.js"]);
}

#[test]
fn the_language_filter_keeps_only_those_languages() {
    let p = Project::new();
    for f in ["a.py", "b.js", "c.ts"] {
        p.write(f, "x\n");
    }
    let opts = IndexOptions { languages: vec![Language::Python, Language::TypeScript], ..IndexOptions::default() };
    assert_eq!(found(&p, &opts), vec!["a.py", "c.ts"]);
}

#[test]
fn a_bad_glob_is_a_plain_fault_with_a_stable_code() {
    let p = Project::new();
    p.write("a.py", "x = 1\n");
    let opts = IndexOptions { include: vec!["src/[".into()], ..IndexOptions::default() };
    let err = discover(p.root(), &opts).expect_err("bad glob");
    assert_eq!(fa_core::fault::Fault::of(&err).expect("a Fault").code, "bad-glob");
}

#[test]
fn a_path_that_is_not_a_folder_is_a_plain_fault() {
    let p = Project::new();
    let file = p.write("a.py", "x = 1\n");
    let err = discover(&file, &IndexOptions::default()).expect_err("not a folder");
    assert_eq!(fa_core::fault::Fault::of(&err).expect("a Fault").code, "no-such-folder");
}

#[test]
fn paths_with_spaces_and_non_ascii_names_are_listed() {
    let p = Project::new();
    p.write("my project/modulo città.py", "def f():\n    return 1\n");
    p.write("日本/テスト.ts", "export const x = 1;\n");
    assert_eq!(all(&p), vec!["my project/modulo città.py", "日本/テスト.ts"]);
}

#[test]
fn an_empty_project_lists_nothing() {
    assert!(all(&Project::new()).is_empty());
}

#[test]
fn package_context_has_independent_file_and_byte_limits_without_dropping_probed_files() {
    use crate::discover::{MAX_PACKAGE_FILES, walk_selected};
    let p = Project::new();
    let mut files = Vec::new();
    for i in 0..=MAX_PACKAGE_FILES {
        let rel = format!("pkg{i}/module.py");
        p.write(&rel, "");
        p.write(&format!("pkg{i}/__init__.py"), "");
        files.push(rel);
    }
    let paths = files.iter().map(String::as_str).collect();
    let found = walk_selected(p.root(), &IndexOptions::default(), Some(&paths)).unwrap();
    assert_eq!(found.len(), files.len() + MAX_PACKAGE_FILES);
    assert!(files.iter().all(|rel| found.iter().any(|file| &file.rel == rel)));

    for i in 0..3 {
        std::fs::File::create(p.root().join(format!("pkg{i}/__init__.py"))).unwrap().set_len(1_450_000).unwrap();
    }
    let paths = files.iter().take(3).map(String::as_str).collect();
    let found = walk_selected(p.root(), &IndexOptions::default(), Some(&paths)).unwrap();
    assert_eq!(found.len(), 5);
}

#[test]
fn a_crlf_file_with_a_line_of_exactly_the_limit_is_kept_and_one_char_more_is_not() {
    let p = Project::new();
    let exact = format!("x = '{}'", "a".repeat(5_000 - 6));
    assert_eq!(exact.chars().count(), 5_000);
    p.write_bytes("lf.py", format!("{exact}\n").as_bytes());
    p.write_bytes("crlf.py", format!("{exact}\r\n").as_bytes());
    p.write_bytes("long.py", format!("{exact}b\r\n").as_bytes());
    assert_eq!(all(&p), vec!["crlf.py", "lf.py"]);
}

#[test]
fn the_line_limit_counts_characters_not_bytes() {
    let p = Project::new();
    // 3,000 two-byte characters: 6,000 bytes but 3,000 characters.
    let text = format!("# {}\nx = 1\n", "é".repeat(3_000));
    p.write_bytes("accents.py", text.as_bytes());
    assert_eq!(all(&p), vec!["accents.py"]);
    let long = format!("# {}\n", "é".repeat(5_001));
    p.write_bytes("long.py", long.as_bytes());
    assert_eq!(all(&p), vec!["accents.py"]);
}
