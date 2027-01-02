//! C and C++ backend: apps built with gcc or clang, e.g.  clang -O2 main.c fuzzy.c  (app arguments
//! after a second --). fast-anything builds the binary itself into .fast/bin. Profiled with a
//! one-line timer per function for one run and read with a small declaration parser.

use crate::backend::{Lang, Profile};
use crate::hotspot::Hotspot;
use crate::hotspot::Param;
use crate::measurement::Ctx;
use crate::native::Patches;
use crate::python::DISABLE_ENV;
use crate::util::{self, combined, output, tail};
use anyhow::{Context, Result, ensure};
use serde_json::Value;
use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::hash::{BuildHasherDefault, Hasher};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

#[derive(Default)]
struct FxHasher {
    hash: u64,
}

const FX_K: u64 = 0x517c_c1b7_2722_0a95;

impl FxHasher {
    #[inline]
    fn add(&mut self, word: u64) {
        self.hash = (self.hash.rotate_left(5) ^ word).wrapping_mul(FX_K);
    }
}

impl Hasher for FxHasher {
    #[inline]
    fn write(&mut self, mut bytes: &[u8]) {
        while bytes.len() >= 8 {
            let word =
                u64::from_ne_bytes([bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7]]);
            self.add(word);
            bytes = &bytes[8..];
        }
        if bytes.len() >= 4 {
            let word = u32::from_ne_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
            self.add(u64::from(word));
            bytes = &bytes[4..];
        }
        if bytes.len() >= 2 {
            let word = u16::from_ne_bytes([bytes[0], bytes[1]]);
            self.add(u64::from(word));
            bytes = &bytes[2..];
        }
        if let Some(&b) = bytes.first() {
            self.add(u64::from(b));
        }
    }

    #[inline]
    fn write_u8(&mut self, i: u8) {
        self.add(u64::from(i));
    }

    #[inline]
    fn write_u16(&mut self, i: u16) {
        self.add(u64::from(i));
    }

    #[inline]
    fn write_u32(&mut self, i: u32) {
        self.add(u64::from(i));
    }

    #[inline]
    fn write_u64(&mut self, i: u64) {
        self.add(i);
    }

    #[inline]
    fn write_usize(&mut self, i: usize) {
        self.add(i as u64);
    }

    #[inline]
    fn finish(&self) -> u64 {
        self.hash
    }
}

type FastSet<K> = HashSet<K, BuildHasherDefault<FxHasher>>;

const PROF_H: &str = include_str!("cfamily/prof.h");
const PROF_C: &str = include_str!("cfamily/prof.c");
const CLOCK_H: &str = include_str!("cfamily/clock.h");

/// Intel oneAPI: icx (C, clang-based), icpx and dpcpp (C++). icx-cl takes MSVC-style flags, so it isn't listed.
const C_COMPILERS: &[&str] = &["gcc", "clang", "cc", "icx"];
const CPP_COMPILERS: &[&str] = &["g++", "clang++", "c++", "icpx", "dpcpp"];
const C_EXT: &[&str] = &["c"];
const CPP_EXT: &[&str] = &["cc", "cpp", "cxx", "c++", "C"];
/// Compiler flags whose value is the next argument.
const VALUE_FLAGS: &[&str] =
    &["-o", "-I", "-D", "-U", "-include", "-isystem", "-L", "-l", "-x", "-MF", "-MT", "-target"];

fn base_name(program: &str) -> String {
    // gcc-14, clang-19, x86_64-linux-gnu-g++ ...
    let stem = util::program_stem(program);
    stem.rsplit('-').find(|p| !p.chars().all(|c| c.is_ascii_digit() || c == '.')).unwrap_or(&stem).to_string()
}

/// Microsoft's compiler: `cl /O2 main.c`. One program builds C and C++, by file extension.
pub fn msvc(program: &str) -> bool {
    util::program_stem(program).eq_ignore_ascii_case("cl")
}

/// `/Fe:app.exe`, `/Feapp.exe` or `-Fe...`: where cl writes the program or its object files.
fn msvc_output(arg: &str) -> bool {
    let lower = arg.to_ascii_lowercase();
    ["/fe", "-fe", "/fo", "-fo"].iter().any(|flag| lower.starts_with(flag))
}

pub fn detect(program: &str) -> Option<Lang> {
    let b = base_name(program);
    if msvc(program) {
        Some(Lang::C)
    } else if b == "nvcc" {
        Some(Lang::Cuda)
    } else if CPP_COMPILERS.contains(&b.as_str()) {
        Some(Lang::Cpp)
    } else if C_COMPILERS.contains(&b.as_str()) {
        Some(Lang::C)
    } else {
        None
    }
}

/// A C compiler given C++ sources still builds C++.
pub fn refine(lang: Lang, args: &[String]) -> Lang {
    if lang == Lang::C && Build::parse(args, lang).is_ok_and(|b| b.sources.iter().any(|s| is_cpp_file(s))) {
        Lang::Cpp
    } else {
        lang
    }
}

fn is_cpp_file(path: &str) -> bool {
    Path::new(path).extension().is_some_and(|e| CPP_EXT.contains(&e.to_string_lossy().as_ref()))
}

fn cpp_backend(lang: Lang) -> bool {
    matches!(lang, Lang::Cpp | Lang::Cuda)
}

pub fn resolve(program: &str, root: &Path) -> Result<String> {
    let prog = if program.contains(['/', '\\']) { root.join(program) } else { PathBuf::from(program) };
    // cl has no --version: alone it prints its banner and succeeds.
    let mut probe = Command::new(&prog);
    if !msvc(program) {
        probe.arg("--version");
    }
    let out = output(probe.current_dir(root), program).with_context(|| {
        if msvc(program) { "cl is not on PATH: run from a Developer Command Prompt for Visual Studio" } else { "" }
    })?;
    ensure!(out.status.success(), "{program} failed:\n{}", tail(&combined(&out), 5));
    Ok(prog.to_string_lossy().into_owned())
}

/// compiler [flags] sources... [-o out] [-- app args]
struct Build {
    compile: Vec<String>,
    sources: Vec<String>,
    /// cl only: `/link` and everything after it, which must stay last.
    link: Vec<String>,
    args: Vec<String>,
}

impl Build {
    fn parse(args: &[String], lang: Lang) -> Result<Build> {
        let (compile, app) = match args.iter().position(|a| a == "--") {
            Some(i) => (&args[..i], args[i + 1..].to_vec()),
            None => (args, Vec::new()),
        };
        // cl hands everything after /link to the linker.
        let split = compile.iter().position(|a| cfg!(windows) && a.eq_ignore_ascii_case("/link"));
        let (compile, link) = match split {
            Some(i) => (&compile[..i], compile[i..].to_vec()),
            None => (compile, Vec::new()),
        };
        let (mut ordered, mut sources) = (Vec::new(), Vec::new());
        const CUDA_VALUE_FLAGS: &[&str] = &[
            "--arch",
            "--compiler-bindir",
            "--gpu-architecture",
            "--gpu-code",
            "--generate-code",
            "--include-path",
            "--library",
            "--library-path",
            "--linker-options",
            "--options-file",
            "--pre-include",
            "--std",
            "-arch",
            "-ccbin",
            "-code",
            "-gencode",
            "-optf",
            "-Xcompiler",
            "-Xlinker",
            "-Xnvlink",
            "-Xptxas",
        ];
        let mut i = 0;
        while i < compile.len() {
            let a = &compile[i];
            if a == "-o" || (lang == Lang::Cuda && a == "--output-file") {
                ensure!(i + 1 < compile.len(), "{a} needs a path");
                i += 2;
                continue;
            }
            if lang == Lang::Cuda && (a.starts_with("--output-file=") || a.starts_with("-o=")) {
                i += 1;
                continue;
            }
            if cfg!(windows) && msvc_output(a) {
                i += 1;
                continue;
            }
            let ext = Path::new(a).extension().map(|e| e.to_string_lossy().into_owned()).unwrap_or_default();
            ordered.push(a.clone());
            if !a.starts_with('-')
                && !(cfg!(windows) && a.starts_with('/'))
                && (C_EXT.contains(&ext.as_str())
                    || CPP_EXT.contains(&ext.as_str())
                    || (lang == Lang::Cuda && ext == "cu"))
            {
                sources.push(a.clone());
            } else if VALUE_FLAGS.contains(&a.as_str())
                || (lang == Lang::Cuda && CUDA_VALUE_FLAGS.contains(&a.as_str()))
            {
                ensure!(i + 1 < compile.len(), "{a} needs an argument");
                ordered.push(compile[i + 1].clone());
                i += 1;
            }
            i += 1;
        }
        ensure!(
            !sources.is_empty(),
            "give the sources to compile:  fast scan -- {}  (app arguments after a second --)",
            if lang == Lang::Cuda { "nvcc -O2 main.cu" } else { "clang -O2 main.c fuzzy.c" }
        );
        if lang == Lang::Cuda {
            ensure!(
                !ordered.iter().any(|a| matches!(
                    a.as_str(),
                    "-c" | "--compile"
                        | "-dc"
                        | "--device-c"
                        | "-ptx"
                        | "--ptx"
                        | "-cubin"
                        | "--cubin"
                        | "--fatbin"
                        | "-fatbin"
                        | "-lib"
                        | "--lib"
                        | "--device-link"
                        | "-dlink"
                        | "--dryrun"
                        | "-E"
                        | "--preprocess"
                )),
                "give the nvcc command that links a runnable CUDA app"
            );
        }
        Ok(Build { compile: ordered, sources, link, args: app })
    }
}

fn binary(ctx: &Ctx) -> PathBuf {
    ctx.fast.join("bin").join(if cfg!(windows) { "app.exe" } else { "app" })
}

/// Copies the runtime files into .fast/cfa and returns that folder.
fn runtime_dir(ctx: &Ctx) -> Result<PathBuf> {
    let dir = ctx.fast.join("cfa");
    fs::create_dir_all(&dir)?;
    for (name, text) in [("fa_prof.h", PROF_H.to_string()), ("fa_clock.h", CLOCK_H.to_string())] {
        fs::write(dir.join(name), text)?;
    }
    Ok(dir)
}

fn compile(ctx: &Ctx, cc: &str, b: &Build, extra: &[PathBuf], include: Option<&Path>) -> Result<PathBuf> {
    compile_in(ctx, cc, b, extra, include, &[])
}

fn compile_in(
    ctx: &Ctx,
    cc: &str,
    b: &Build,
    extra: &[PathBuf],
    include: Option<&Path>,
    envs: &[(String, String)],
) -> Result<PathBuf> {
    let bin = binary(ctx);
    fs::create_dir_all(bin.parent().context("bin")?)?;
    let mut cmd = Command::new(cc);
    cmd.args(&b.compile).args(extra).current_dir(&ctx.root).envs(envs.iter().map(|(k, v)| (k, v)));
    if msvc(cc) {
        // Object files go beside the program, not into the project folder.
        let objects = ctx.fast.join("obj");
        fs::create_dir_all(&objects)?;
        cmd.arg("/nologo").arg(format!("/Fe:{}", bin.display())).arg(format!("/Fo{}\\", objects.display()));
        if let Some(h) = include {
            cmd.arg(format!("/FI{}", h.display()));
        }
        cmd.args(&b.link);
    } else {
        cmd.arg("-o").arg(&bin);
        if let Some(h) = include {
            cmd.arg(if detect(cc) == Some(Lang::Cuda) { "--pre-include" } else { "-include" }).arg(h);
        }
    }
    let out = output(&mut cmd, cc)?;
    ensure!(out.status.success(), "building the app failed:\n{}", errors_first(&combined(&out)));
    Ok(bin)
}

/// Compiler output with the error lines (and a few after each) first: warnings can bury them.
fn errors_first(log: &str) -> String {
    let lines: Vec<&str> = log.lines().collect();
    let mut keep = Vec::new();
    for (i, l) in lines.iter().enumerate() {
        if l.contains("error") && !l.contains("warning") {
            keep.extend(lines[i..(i + 4).min(lines.len())].iter().copied());
        }
    }
    if keep.is_empty() { tail(log, 30) } else { keep.into_iter().take(40).collect::<Vec<_>>().join("\n") }
}

/// run, ending the app after `duration` seconds (and stopping it from outside 15s later).
fn run_for(
    ctx: &Ctx,
    bin: &Path,
    b: &Build,
    env: &[(&str, &Path)],
    derive: bool,
    duration: Option<f64>,
) -> Result<(std::process::Output, bool)> {
    let mut cmd = Command::new(bin);
    if let Some(d) = duration {
        cmd.env("FAST_ANYTHING_STOP_AFTER_MS", ((d * 1000.0) as u64).to_string());
    }
    cmd.args(&b.args).current_dir(&ctx.root).env(DISABLE_ENV, "1").stdin(Stdio::null());
    for (k, v) in env {
        cmd.env(k, v);
    }
    if !derive {
        cmd.env("FAST_ANYTHING_RECORD_DERIVE", "0");
    }
    util::output_for(
        &mut cmd,
        "the app",
        duration.map(|d| Duration::from_secs_f64(d.ceil() + 15.0)),
        Duration::from_secs(10),
    )
}

// ------------------------------------------------------------------ reading the source

/// A source file's text. The patches work on offsets into one text, so it has to be UTF-8: a file
/// saved in cp1252 or Latin-1 (accented letters in a comment, say) is told so, not just that its
/// stream wasn't valid.
fn read_source(path: &Path, shown: &str) -> Result<String> {
    let bytes = fs::read(path).with_context(|| format!("reading {shown}"))?;
    String::from_utf8(bytes).map_err(|e| {
        anyhow::anyhow!(
            "{shown} isn't UTF-8 (byte {} isn't): save the file as UTF-8, then run this again",
            e.utf8_error().valid_up_to() + 1
        )
    })
}

/// The source with comments, string and character literals and preprocessor lines blanked out
/// (same length, newlines kept), so braces and parentheses can be counted.
fn blank(src: &str) -> String {
    let b = src.as_bytes();
    let mut out = b.to_vec();
    let mut i = 0;
    let mut line_start = true;
    let wipe = |out: &mut Vec<u8>, from: usize, to: usize| {
        for c in &mut out[from..to] {
            if *c != b'\n' {
                *c = b' ';
            }
        }
    };
    // a UTF-8 byte order mark (Windows editors write one) isn't code: it would hide the # of a first-line directive
    if b.starts_with(&[0xEF, 0xBB, 0xBF]) {
        wipe(&mut out, 0, 3);
        i = 3;
    }
    while i < b.len() {
        let c = b[i];
        if line_start && c == b'#' {
            let start = i;
            // a directive goes on after a backslash at the end of its line, also in a CRLF file (i > start + 1 after a \r)
            while i < b.len() && !(b[i] == b'\n' && b[i - 1] != b'\\' && !(b[i - 1] == b'\r' && b[i - 2] == b'\\')) {
                i += 1;
            }
            wipe(&mut out, start, i);
            continue;
        }
        if c == b'\n' {
            line_start = true;
            i += 1;
            continue;
        }
        if !c.is_ascii_whitespace() {
            line_start = false;
        }
        if c == b'/' && b.get(i + 1) == Some(&b'/') {
            let start = i;
            while i < b.len() && b[i] != b'\n' {
                i += 1;
            }
            wipe(&mut out, start, i);
        } else if c == b'/' && b.get(i + 1) == Some(&b'*') {
            let start = i;
            i += 2;
            while i + 1 < b.len() && !(b[i] == b'*' && b[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(b.len());
            wipe(&mut out, start, i);
        } else if c == b'"' || c == b'\'' {
            let start = i;
            i += 1;
            while i < b.len() && b[i] != c && b[i] != b'\n' {
                i += if b[i] == b'\\' { 2 } else { 1 };
            }
            i = (i + 1).min(b.len());
            wipe(&mut out, start + 1, i.saturating_sub(1).max(start + 1));
        } else {
            i += 1;
        }
    }
    String::from_utf8(out).unwrap_or_default()
}

fn words(s: &str) -> impl Iterator<Item = &str> {
    s.split(|c: char| !(c.is_alphanumeric() || c == '_')).filter(|w| !w.is_empty())
}

const SPECIFIERS: &[&str] = &[
    "static",
    "inline",
    "extern",
    "constexpr",
    "consteval",
    "virtual",
    "explicit",
    "friend",
    "__inline",
    "__forceinline",
    "__host__",
    "__device__",
    "__global__",
    "register",
];
const KEYWORDS: &[&str] = &[
    "if",
    "for",
    "while",
    "switch",
    "catch",
    "return",
    "sizeof",
    "else",
    "do",
    "case",
    "new",
    "delete",
    "throw",
    "alignof",
    "decltype",
    "static_assert",
    "defined",
];

#[derive(Debug, Clone)]
struct CFunc {
    name: String,
    namespaces: Vec<String>,
    class: Option<String>,
    is_static: bool,
    template: bool,
    device: bool,
    constant: bool,
    decl_start: usize,
    body_open: usize,
    body_close: usize,
    params: Vec<Param>,
    ret: String,
}

#[derive(Debug)]
enum Scope {
    /// `namespace a::b {` is two names; `namespace {` is one empty name.
    Namespace(Vec<String>),
    Transparent,
    Class(String),
    Body(usize),
    Other,
}

fn match_back(s: &[u8], close: usize, open: u8, shut: u8) -> Option<usize> {
    let mut depth = 0i32;
    let mut i = close as isize;
    while i >= 0 {
        let c = s[i as usize];
        if c == shut {
            depth += 1;
        } else if c == open {
            depth -= 1;
            if depth == 0 {
                return Some(i as usize);
            }
        }
        i -= 1;
    }
    None
}

fn split_top(s: &str, sep: u8) -> Vec<&str> {
    let b = s.as_bytes();
    let (mut depth, mut start, mut out) = (0i32, 0, Vec::new());
    for (i, &c) in b.iter().enumerate() {
        match c {
            b'(' | b'<' | b'[' | b'{' => depth += 1,
            b')' | b'>' | b']' | b'}' => depth -= 1,
            _ if c == sep && depth == 0 => {
                out.push(&s[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    out.push(&s[start..]);
    out
}

fn squash(s: &str) -> String {
    s.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .replace(" *", "*")
        .replace("* ", "*")
        .replace(" &", "&")
        .replace("& ", "&")
        .replace("< ", "<")
        .replace(" >", ">")
        .replace(", ", ",")
}

/// Where the name at the end of `s` starts, after the last char that can't be in one (`also`: more
/// chars that can). That char may be wider than a byte: compilers take a no-break space as whitespace.
fn ident_start(s: &str, also: &[char]) -> usize {
    s.char_indices()
        .rev()
        .find(|&(_, c)| !(c.is_alphanumeric() || c == '_' || also.contains(&c)))
        .map_or(0, |(i, c)| i + c.len_utf8())
}

fn parse_params(list: &str) -> Vec<Param> {
    let list = list.trim();
    if list.is_empty() || list == "void" {
        return vec![];
    }
    split_top(list, b',')
        .into_iter()
        .map(|p| {
            let mut parts = split_top(p, b'=').into_iter();
            let decl = parts.next().unwrap_or_default().trim();
            let default = parts.next().map(|d| d.trim().to_string());
            let (decl, array) = match decl.strip_suffix(']').and_then(|d| d.rfind('[').map(|i| &d[..i])) {
                Some(d) => (d.trim_end(), true),
                None => (decl, false),
            };
            let name_start = ident_start(decl, &[]);
            let (ty, name) = (decl[..name_start].trim(), &decl[name_start..]);
            let (ty, name) = if ty.is_empty() || ty.ends_with("::") { (decl, "") } else { (ty, name) };
            let ty = if array { format!("{}*", ty.trim()) } else { ty.to_string() };
            Param { name: name.to_string(), annotation: Some(squash(&ty)), default }
        })
        .collect()
}

fn parse_blanked(text: &str) -> Vec<CFunc> {
    let b = text.as_bytes();
    let mut stack: Vec<Scope> = Vec::new();
    let mut body_depth = 0usize;
    let mut stmt = 0usize;
    let mut found: Vec<CFunc> = Vec::new();
    for i in 0..b.len() {
        match b[i] {
            b'{' => {
                if body_depth > 0 {
                    stack.push(Scope::Other);
                    body_depth += 1;
                    continue;
                }
                let raw_head = &text[stmt..i];
                let head = raw_head.trim_start();
                let decl_start = stmt + (raw_head.len() - head.len());
                let head = head.trim_end();
                let w: Vec<&str> = words(head).collect();
                let namespace =
                    w.iter().position(|x| *x == "namespace").filter(|&k| w[..k].iter().all(|x| *x == "inline"));
                let scope = if let Some(k) = namespace {
                    let mut names: Vec<String> = w[k + 1..].iter().map(|s| s.to_string()).collect();
                    if names.is_empty() {
                        names.push(String::new());
                    }
                    Scope::Namespace(names)
                } else if w == ["extern"] {
                    Scope::Transparent
                } else if let Some(k) = w
                    .iter()
                    .position(|x| ["class", "struct", "union"].contains(x))
                    .filter(|_| !head.contains('(') && !head.contains('='))
                {
                    if w.get(k).is_some_and(|x| *x == "union") {
                        body_depth += 1;
                        Scope::Other
                    } else {
                        Scope::Class(w.get(k + 1).map(|s| s.to_string()).unwrap_or_default())
                    }
                } else if let Some(f) = function_head(head, decl_start, i, &stack) {
                    found.push(f);
                    body_depth += 1;
                    Scope::Body(found.len() - 1)
                } else {
                    body_depth += 1;
                    Scope::Other
                };
                stack.push(scope);
                stmt = i + 1;
            }
            b'}' => {
                if let Some(popped) = stack.pop() {
                    match popped {
                        Scope::Body(k) => {
                            body_depth = body_depth.saturating_sub(1);
                            found[k].body_close = i;
                        }
                        Scope::Other => {
                            body_depth = body_depth.saturating_sub(1);
                        }
                        Scope::Namespace(_) | Scope::Transparent | Scope::Class(_) => {}
                    }
                }
                if body_depth == 0 {
                    stmt = i + 1;
                }
            }
            b';' if body_depth == 0 => stmt = i + 1,
            b':' if body_depth == 0 && b.get(i + 1) != Some(&b':') && i > 0 && b[i - 1] != b':' => {
                let head = text[stmt..i].trim();
                if ["public", "private", "protected"].contains(&head) {
                    stmt = i + 1;
                }
            }
            _ => {}
        }
    }
    found.retain(|f| f.body_close > f.body_open);
    found
}

#[allow(dead_code)]
fn parse(src: &str) -> Vec<CFunc> {
    parse_blanked(&blank(src))
}

fn function_head(head: &str, decl_start: usize, brace: usize, stack: &[Scope]) -> Option<CFunc> {
    let hb = head.as_bytes();
    let close = head.rfind(')')?;
    let after = &head[close + 1..];
    if !words(after).all(|w| ["const", "noexcept", "override", "final", "mutable"].contains(&w))
        || after.contains("->")
        || after.contains(':')
    {
        return None;
    }
    let open = match_back(hb, close, b'(', b')')?;
    let before = head[..open].trim_end();
    let name_start = ident_start(before, &[':', '~']);
    let name = &before[name_start..];
    let prefix = before[..name_start].trim();
    if name.is_empty()
        || prefix.is_empty()
        || KEYWORDS.contains(&name)
        || name.contains("operator")
        || name.contains('~')
    {
        return None;
    }
    let template = prefix.starts_with("template");
    let is_static = words(prefix).any(|w| w == "static");
    let mut ret = drop_linkage(prefix);
    if template && let Some(gt) = ret.find('>') {
        ret = ret[gt + 1..].to_string();
    }
    let ret = squash(&words_except(&ret, SPECIFIERS));
    let namespaces = stack
        .iter()
        .filter_map(|s| if let Scope::Namespace(n) = s { Some(n) } else { None })
        .flatten()
        .cloned()
        .collect();
    let class = stack.iter().rev().find_map(|s| if let Scope::Class(n) = s { Some(n.clone()) } else { None });
    Some(CFunc {
        name: name.to_string(),
        namespaces,
        class,
        is_static,
        template,
        device: words(prefix).any(|word| matches!(word, "__device__" | "__global__")),
        constant: words(prefix).any(|word| matches!(word, "constexpr" | "consteval")),
        decl_start,
        body_open: brace,
        body_close: 0,
        params: parse_params(&head[open + 1..close]),
        ret,
    })
}

/// `extern "C"` without the word and the literal, which blank() leaves as quotes around spaces.
fn drop_linkage(prefix: &str) -> String {
    let (mut out, mut rest) = (String::new(), prefix);
    while let Some(at) = rest.find("extern") {
        let (before, tail) = (&rest[..at], &rest[at + "extern".len()..]);
        out.push_str(before);
        match tail
            .trim_start()
            .strip_prefix('"')
            .and_then(|t| t.split_once('"'))
            .filter(|(text, _)| text.trim().is_empty())
        {
            Some((_, after)) => rest = after,
            None => {
                out.push_str("extern");
                rest = tail;
            }
        }
    }
    out + rest
}

/// Removes whole words (specifiers, attributes) from a declaration, keeping everything else.
fn words_except(s: &str, drop: &[&str]) -> String {
    let mut out = String::new();
    let mut word = String::new();
    let flush = |word: &mut String, out: &mut String| {
        if !drop.contains(&word.as_str()) {
            out.push_str(word);
        }
        word.clear();
    };
    for c in s.chars() {
        if c.is_alphanumeric() || c == '_' {
            word.push(c);
        } else {
            flush(&mut word, &mut out);
            out.push(c);
        }
    }
    flush(&mut word, &mut out);
    let out = out.trim().to_string();
    // [[nodiscard]] and __attribute__((...))
    let mut cleaned = out.clone();
    while let Some(a) = cleaned.find("[[") {
        let Some(z) = cleaned[a..].find("]]") else { break };
        cleaned.replace_range(a..a + z + 2, "");
    }
    while let Some(a) = cleaned.find("__attribute__") {
        let rest = &cleaned[a..];
        let Some(open) = rest.find('(') else { break };
        let Some(close) = match_forward(rest.as_bytes(), open) else { break };
        cleaned.replace_range(a..a + close + 1, "");
    }
    cleaned.trim().to_string()
}

fn match_forward(s: &[u8], open: usize) -> Option<usize> {
    let mut depth = 0;
    for (i, &c) in s.iter().enumerate().skip(open) {
        if c == b'(' {
            depth += 1;
        } else if c == b')' {
            depth -= 1;
            if depth == 0 {
                return Some(i);
            }
        }
    }
    None
}

// ------------------------------------------------------------------ types

#[derive(Debug, Clone, Copy, PartialEq)]
enum Scalar {
    Int { signed: bool, rust: &'static str },
    Float(&'static str),
    Bool,
}

/// The Rust types of C `long` and `unsigned long`: 32 bits on Windows (LLP64, also with mingw),
/// 64 bits on Linux and macOS. The recorded values and the typed bridge are 64 bits either way.
const LONG: (&str, &str) = if cfg!(windows) { ("i32", "u32") } else { ("i64", "u64") };

fn scalar(t: &str) -> Option<Scalar> {
    let t = squash(t).replace("const ", "").replace("std::", "");
    let t = t.trim();
    let int = |signed, rust| Some(Scalar::Int { signed, rust });
    match t {
        "char" | "signed char" | "int8_t" => int(true, "i8"),
        "unsigned char" | "uint8_t" => int(false, "u8"),
        "short" | "short int" | "signed short" | "int16_t" => int(true, "i16"),
        "unsigned short" | "unsigned short int" | "uint16_t" => int(false, "u16"),
        "int" | "signed" | "signed int" | "int32_t" => int(true, "i32"),
        "unsigned" | "unsigned int" | "uint32_t" => int(false, "u32"),
        "long" | "long int" => int(true, LONG.0),
        "long long" | "long long int" | "int64_t" | "ssize_t" | "ptrdiff_t" | "intptr_t" => int(true, "i64"),
        "unsigned long" | "unsigned long int" => int(false, LONG.1),
        "unsigned long long" | "unsigned long long int" | "uint64_t" | "size_t" | "uintptr_t" => int(false, "u64"),
        "float" => Some(Scalar::Float("f32")),
        "double" | "long double" => Some(Scalar::Float("f64")),
        "bool" | "_Bool" => Some(Scalar::Bool),
        _ => None,
    }
}

/// What a C parameter is to the recorder and the bridge.
#[derive(Debug, Clone, PartialEq)]
enum CKind {
    Scalar(Scalar),
    Str,
    /// const T* data whose length is the parameter at this index
    Array(Scalar, usize),
    Len,
}

fn c_kinds(params: &[Param]) -> std::result::Result<Vec<CKind>, String> {
    let mut kinds: Vec<Option<CKind>> = vec![None; params.len()];
    for (i, p) in params.iter().enumerate() {
        let t = squash(p.annotation.as_deref().unwrap_or(""));
        if kinds[i].is_some() {
            continue;
        }
        if let Some(s) = scalar(&t) {
            kinds[i] = Some(CKind::Scalar(s));
        } else if t == "const char*" || t == "char const*" {
            kinds[i] = Some(CKind::Str);
        } else if let Some(inner) = t.strip_suffix('*').filter(|_| t.starts_with("const ") || t.contains(" const*")) {
            let inner = inner.replace("const", "");
            let s = scalar(&inner).ok_or_else(|| format!("takes a {t}"))?;
            let len = params.get(i + 1).and_then(|n| scalar(n.annotation.as_deref().unwrap_or("")));
            ensure_len(len, &t)?;
            kinds[i] = Some(CKind::Array(s, i + 1));
            kinds[i + 1] = Some(CKind::Len);
        } else if t.ends_with('*') {
            return Err(format!("takes a pointer it may write through ({t})"));
        } else {
            return Err(format!("takes a {t}"));
        }
    }
    Ok(kinds.into_iter().map(|k| k.unwrap_or(CKind::Len)).collect())
}

fn ensure_len(len: Option<Scalar>, t: &str) -> std::result::Result<(), String> {
    match len {
        Some(Scalar::Int { .. }) => Ok(()),
        _ => Err(format!("takes a {t} without a length right after it")),
    }
}

/// C++ types fast-anything can carry across: scalars, std::string, vector, array, map/unordered_map
/// with string keys and pair, by value or const reference.
fn cpp_rust_type(t: &str) -> Option<String> {
    let t = squash(t);
    let t = t.trim().trim_start_matches("const ").trim_end_matches('&').trim();
    let t = t.strip_suffix(" const").unwrap_or(t).trim();
    if let Some(s) = scalar(t) {
        return Some(scalar_rust(s).into());
    }
    let t = t.strip_prefix("std::").unwrap_or(t);
    if t == "string" || t == "const char*" {
        return Some("String".into());
    }
    let (raw, inner) = t.strip_suffix('>')?.split_once('<')?;
    let args = split_top(inner, b',');
    Some(match (raw, args.as_slice()) {
        ("vector", [x, ..]) => format!("Vec<{}>", cpp_rust_type(x)?),
        ("array", [x, n]) => format!("[{}; {}]", cpp_rust_type(x)?, n.trim().parse::<usize>().ok()?),
        ("map", [k, v, ..]) if cpp_rust_type(k)? == "String" => {
            format!("std::collections::BTreeMap<String, {}>", cpp_rust_type(v)?)
        }
        ("unordered_map", [k, v, ..]) if cpp_rust_type(k)? == "String" => {
            format!("std::collections::HashMap<String, {}>", cpp_rust_type(v)?)
        }
        ("pair", [a, b]) => format!("({}, {})", cpp_rust_type(a)?, cpp_rust_type(b)?),
        _ => return None,
    })
}

fn scalar_rust(s: Scalar) -> &'static str {
    match s {
        Scalar::Int { rust, .. } | Scalar::Float(rust) => rust,
        Scalar::Bool => "bool",
    }
}

#[inline]
fn is_io_word(w: &str) -> bool {
    matches!(
        w,
        "printf"
            | "fprintf"
            | "puts"
            | "fputs"
            | "putchar"
            | "fputc"
            | "fwrite"
            | "fread"
            | "fopen"
            | "fclose"
            | "fgets"
            | "fgetc"
            | "getchar"
            | "scanf"
            | "fscanf"
            | "perror"
            | "system"
            | "exit"
            | "abort"
            | "getline"
            | "cout"
            | "cerr"
            | "cin"
            | "clog"
            | "ofstream"
            | "ifstream"
            | "fstream"
            | "sleep"
            | "usleep"
            | "Sleep"
            | "remove"
            | "rename"
            | "getenv"
            | "open"
            | "read"
            | "write"
            | "close"
            | "send"
            | "recv"
            | "socket"
            | "thread"
            | "async"
    )
}

#[inline]
fn is_stream_or_thread_io(w: &str) -> bool {
    matches!(w, "cout" | "cerr" | "cin" | "clog" | "ofstream" | "ifstream" | "fstream" | "thread")
}

#[inline]
fn is_nondet_word(w: &str) -> bool {
    matches!(
        w,
        "rand"
            | "srand"
            | "random"
            | "time"
            | "clock"
            | "random_device"
            | "system_clock"
            | "steady_clock"
            | "high_resolution_clock"
            | "mt19937"
            | "default_random_engine"
    )
}

#[inline]
fn is_cuda_scalar_type(w: &str) -> bool {
    matches!(
        w,
        "auto"
            | "bool"
            | "char"
            | "double"
            | "float"
            | "int"
            | "long"
            | "short"
            | "size_t"
            | "int8_t"
            | "int16_t"
            | "int32_t"
            | "int64_t"
            | "uint8_t"
            | "uint16_t"
            | "uint32_t"
            | "uint64_t"
    )
}

#[inline]
fn is_cuda_ignored_token(w: &str) -> bool {
    matches!(
        w,
        "std"
            | "const"
            | "volatile"
            | "unsigned"
            | "signed"
            | "break"
            | "continue"
            | "case"
            | "default"
            | "true"
            | "false"
            | "nullptr"
            | "static_cast"
            | "const_cast"
            | "reinterpret_cast"
            | "nullptr_t"
            | "if"
            | "for"
            | "while"
            | "switch"
            | "catch"
            | "return"
            | "sizeof"
            | "else"
            | "do"
            | "new"
            | "delete"
            | "throw"
            | "alignof"
            | "decltype"
            | "static_assert"
            | "defined"
    )
}

struct FileFuncIndex<'a> {
    same_class_or_free: FastSet<(Option<&'a str>, &'a str)>,
    host_funcs: FastSet<&'a str>,
}

impl<'a> FileFuncIndex<'a> {
    fn new(funcs: &'a [CFunc], cuda: bool) -> Self {
        let mut same_class_or_free = FastSet::with_capacity_and_hasher(funcs.len(), BuildHasherDefault::default());
        for f in funcs {
            same_class_or_free.insert((f.class.as_deref(), f.name.as_str()));
        }
        let mut host_funcs = if cuda {
            FastSet::with_capacity_and_hasher(funcs.len(), BuildHasherDefault::default())
        } else {
            FastSet::default()
        };
        if cuda {
            for f in funcs {
                if !f.device {
                    host_funcs.insert(f.name.as_str());
                }
            }
        }
        Self { same_class_or_free, host_funcs }
    }

    #[inline]
    fn has_same_class(&self, class: Option<&str>, name: &str) -> bool {
        self.same_class_or_free.contains(&(class, name))
    }

    #[inline]
    fn is_host_func(&self, name: &str) -> bool {
        self.host_funcs.contains(name)
    }
}

struct LineIndex(Vec<usize>);

impl LineIndex {
    fn new(src: &str) -> Self {
        Self(src.bytes().enumerate().filter_map(|(i, b)| (b == b'\n').then_some(i)).collect())
    }

    #[inline]
    fn line_of(&self, offset: usize) -> u32 {
        let count = self.0.partition_point(|&nl| nl < offset);
        u32::try_from(count).unwrap_or(u32::MAX).saturating_add(1)
    }
}

fn blockers(f: &CFunc, body: &str, cpp: bool, index: &FileFuncIndex<'_>) -> (Vec<String>, Vec<String>) {
    let mut blockers = Vec::new();
    if f.class.is_some() && !f.is_static {
        blockers.push("instance method".into());
    }
    if f.name.contains("::") {
        blockers.push("method defined outside its class".into());
    }
    if f.template {
        blockers.push("template".into());
    }
    if f.name == "main" {
        blockers.push("the entry point".into());
    }
    if f.params.iter().any(|p| p.name.is_empty()) {
        blockers.push("has unnamed parameters".into());
    }
    if cpp {
        for p in &f.params {
            let t = p.annotation.clone().unwrap_or_default();
            if (t.ends_with('&') && !t.starts_with("const")) || t.ends_with("&&") {
                blockers.push(format!("takes a non-const reference ({t})"));
            } else if cpp_rust_type(&t).is_none() {
                blockers.push(format!("takes a {t}"));
            }
        }
        if f.ret == "void" {
            blockers.push("returns nothing (void)".into());
        } else if f.ret.ends_with('&') || f.ret.ends_with('*') || cpp_rust_type(&f.ret).is_none() {
            blockers.push(format!("returns a {}", f.ret));
        }
    } else {
        if let Err(e) = c_kinds(&f.params) {
            blockers.push(e);
        }
        if f.ret == "void" {
            blockers.push("returns nothing (void)".into());
        } else if scalar(&f.ret).is_none() {
            blockers.push(format!("returns a {}", f.ret));
        }
    }
    let b = body.as_bytes();
    let (mut io, mut nondet, mut helpers) = (Vec::new(), Vec::new(), Vec::new());
    let mut statics = false;
    let mut i = 0;
    while i < b.len() {
        if b[i].is_ascii_alphabetic() || b[i] == b'_' {
            let start = i;
            i += 1;
            while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') {
                i += 1;
            }
            let w = &body[start..i];
            let member = start >= 1 && (b[start - 1] == b'.' || (start >= 2 && b[start - 2..start] == *b"->"));
            let mut j = i;
            while j < b.len() && b[j] == b' ' {
                j += 1;
            }
            let call = b.get(j) == Some(&b'(');
            if w == "static" {
                statics = true;
            }
            if !member {
                if is_io_word(w) && (call || is_stream_or_thread_io(w)) {
                    io.push(w.to_string());
                }
                if is_nondet_word(w) {
                    nondet.push(w.to_string());
                }
                if call && w != f.name && index.has_same_class(f.class.as_deref(), w) {
                    helpers.push(w.to_string());
                }
            }
        } else {
            i += 1;
        }
    }
    io.dedup();
    nondet.dedup();
    helpers.sort();
    helpers.dedup();
    if !io.is_empty() {
        blockers.push(format!("does I/O: {}", io.iter().take(3).cloned().collect::<Vec<_>>().join(", ")));
    }
    if !nondet.is_empty() {
        blockers.push(format!("not deterministic: {}", nondet.iter().take(3).cloned().collect::<Vec<_>>().join(", ")));
    }
    if statics {
        blockers.push("keeps static variables".into());
    }
    (blockers, helpers)
}

struct Described {
    path: PathBuf,
    f: CFunc,
    hs: Hotspot,
}

/// Device functions and code that can reach the CUDA runtime stay in the original binary.
fn cuda_unsafe_call(body: &str, index: &FileFuncIndex<'_>) -> bool {
    if body.contains("<<<") {
        return true;
    }
    let mut remaining = body;
    while let Some(start) = remaining.find(|c: char| c.is_alphabetic() || c == '_') {
        remaining = &remaining[start..];
        let end = remaining.find(|c: char| !c.is_alphanumeric() && c != '_').unwrap_or(remaining.len());
        let name = &remaining[..end];
        remaining = &remaining[end..];
        if remaining.trim_start().starts_with('(')
            && !KEYWORDS.contains(&name)
            && !matches!(name, "static_cast" | "int" | "long" | "float" | "double" | "bool")
            && !index.is_host_func(name)
        {
            return true;
        }
    }
    false
}

fn cuda_external_state(function: &CFunc, body: &str, index: &FileFuncIndex<'_>) -> bool {
    let mut locals: Vec<&str> = function.params.iter().map(|p| p.name.as_str()).collect();
    let start = body.as_ptr() as usize;
    let mut prev: Option<(&str, usize)> = None;
    for token in words(body) {
        let token_start = token.as_ptr() as usize - start;
        if let Some((kind, kind_end)) = prev
            && is_cuda_scalar_type(kind)
            && body[kind_end..token_start].chars().all(char::is_whitespace)
        {
            locals.push(token);
        }
        prev = Some((token, token_start + token.len()));
    }
    for token in words(body) {
        if token.starts_with(|c: char| !c.is_ascii_digit())
            && !is_cuda_scalar_type(token)
            && !is_cuda_ignored_token(token)
            && !locals.contains(&token)
            && !index.is_host_func(token)
        {
            return true;
        }
    }
    false
}

fn describe(ctx: &Ctx, b: &Build, lang: Lang) -> Result<Vec<Described>> {
    let mut out = Vec::new();
    for s in &b.sources {
        let path = util::absolute(&ctx.root.join(s));
        let src = read_source(&path, s)?;
        let cpp = cpp_backend(lang) || is_cpp_file(s);
        let text = blank(&src);
        let funcs = parse_blanked(&text);
        let index = FileFuncIndex::new(&funcs, lang == Lang::Cuda);
        let lines = LineIndex::new(&src);
        let file = util::forward_slashes(path.strip_prefix(&ctx.root).unwrap_or(&path));
        for f in &funcs {
            let body = &text[f.body_open + 1..f.body_close];
            let (mut blockers, calls) = blockers(f, body, cpp, &index);
            if f.constant {
                blockers.push("requires compile-time evaluation".into());
            }
            if lang == Lang::Cuda {
                if f.device || cuda_unsafe_call(body, &index) {
                    blockers.push("CUDA execution or an unverified external call".into());
                } else if cuda_external_state(f, body, &index) {
                    blockers.push("uses state outside the CUDA host function's arguments and locals".into());
                }
            }
            let line = lines.line_of(f.decl_start);
            let mut qual: Vec<String> = f.namespaces.iter().filter(|n| !n.is_empty()).cloned().collect();
            qual.extend(f.class.clone());
            qual.push(f.name.clone());
            let hs = Hotspot {
                file: file.clone(),
                line,
                end_line: lines.line_of(f.body_close),
                name: f.name.clone(),
                qualname: qual.join("."),
                kind: "function".into(),
                blockers,
                calls,
                owner: f.class.clone(),
                ..Hotspot::default()
            };
            out.push(Described { path: path.clone(), f: f.clone(), hs });
        }
    }
    Ok(out)
}

fn insert_at(text: &str, mut at: Vec<(usize, String)>) -> String {
    at.sort_by_key(|a| std::cmp::Reverse(a.0));
    let extra: usize = at.iter().map(|(_, piece)| piece.len()).sum();
    let mut out = String::with_capacity(text.len() + extra);
    let mut last = 0usize;
    for (offset, piece) in at.into_iter().rev() {
        out.push_str(&text[last..offset]);
        out.push_str(&piece);
        last = offset;
    }
    out.push_str(&text[last..]);
    out
}

/// The build with one runtime source added, written in the language the compiler builds.
fn runtime_source(dir: &Path, name: &str, text: &str, lang: Lang) -> Result<PathBuf> {
    let path = dir.join(format!("{name}.{}", if cpp_backend(lang) { "cpp" } else { "c" }));
    fs::write(&path, text)?;
    Ok(path)
}

/// `duration`: end the app after that many seconds (servers that run until closed).
pub fn profile(ctx: &Ctx, cc: &str, args: &[String], lang: Lang, duration: Option<f64>) -> Result<Profile> {
    let b = Build::parse(args, lang)?;
    let mut patches = Patches::new(ctx)?;
    let found = describe(ctx, &b, lang)?;
    let dir = runtime_dir(ctx)?;
    let prof_c = runtime_source(&dir, "fa_prof", PROF_C, lang)?;
    let mut by_file: BTreeMap<&Path, Vec<(usize, String)>> = BTreeMap::new();
    for (i, d) in found.iter().enumerate() {
        if !d.f.device && !d.f.constant {
            let at = by_file.entry(&d.path).or_default();
            if msvc(cc) && !is_cpp_file(&d.path.to_string_lossy()) && !cpp_backend(lang) {
                // C under cl has no scope-exit hook: the body runs inside __try/__finally.
                at.push((d.f.body_open + 1, format!(" FA_PROF_BEGIN({i})")));
                at.push((d.f.body_close, " FA_PROF_END ".to_string()));
            } else {
                at.push((d.f.body_open + 1, format!(" FA_PROF({i});")));
            }
        }
    }
    for (path, at) in by_file {
        let text = read_source(path, &path.to_string_lossy())?;
        patches.write(path, &insert_at(&text, at))?;
    }
    let bin = compile(ctx, cc, &b, &[prof_c], Some(&dir.join("fa_prof.h")));
    patches.restore()?;
    let bin = bin?;
    let out = ctx.fast.join("profile.json");
    let _ = fs::remove_file(&out);
    let (ran, killed) = run_for(ctx, &bin, &b, &[("FAST_ANYTHING_PROF_OUT", &out)], true, duration)?;
    ensure!(!killed, "the app was still running 15s after --duration");
    ensure!(ran.status.success(), "the app failed ({}):\n{}", ran.status, tail(&combined(&ran), 30));
    let result: Value = serde_json::from_str(
        &fs::read_to_string(&out).context("the profiler wrote nothing: does main return normally?")?,
    )?;
    let wall = result["wall"].as_f64().unwrap_or(0.0);
    let stats = result["stats"].as_object().cloned().unwrap_or_default();
    let stat = |i: usize| stats.get(&i.to_string()).and_then(Value::as_array).cloned();
    let mut functions = Vec::new();
    for (i, d) in found.iter().enumerate() {
        let helper = found
            .iter()
            .enumerate()
            .any(|(j, g)| stat(j).is_some() && g.path == d.path && g.hs.calls.contains(&d.f.name));
        let mut hs = d.hs.clone();
        match stat(i) {
            Some(s) => {
                hs.ncalls = s[0].as_u64().unwrap_or(0);
                hs.tottime = s[1].as_f64().unwrap_or(0.0);
                hs.cumtime = s[2].as_f64().unwrap_or(0.0);
                functions.push(hs);
            }
            None if helper => functions.push(hs),
            None => {}
        }
    }
    let notes = if lang == Lang::Cuda {
        vec!["nvcc built the original GPU kernels. Function timings are host elapsed time. Use Nsight Systems to measure GPU kernels and transfers.".into()]
    } else {
        Vec::new()
    };
    Ok(Profile { wall, functions, notes, called: None, waits: Vec::new() })
}

/// Builds what a compile command says with the symbols the sampler reads, in `dir`: the program and its
/// arguments. None for another command, and for a compiler that writes its symbols in another form.
pub fn build_with_symbols(
    root: &Path,
    dir: &Path,
    command: &[String],
    envs: &[(String, String)],
) -> Result<Option<(PathBuf, Vec<String>)>> {
    let Some((program, args)) = command.split_first() else { return Ok(None) };
    let Some(lang) = detect(program).map(|lang| refine(lang, args)).filter(|lang| *lang != Lang::Cuda) else {
        return Ok(None);
    };
    let ctx = Ctx { root: util::absolute(root), fast: util::absolute(dir), command: Vec::new() };
    let cc = resolve(program, root)?;
    let mut build = Build::parse(args, lang)?;
    if msvc(program) {
        build.compile.extend(["/Zi".into(), format!("/Fd{}", ctx.fast.join("types.pdb").display())]);
    } else {
        build.compile.extend(["-g".into(), "-gcodeview".into()]);
    }
    let Ok(bin) = compile_in(&ctx, &cc, &build, &[], None, envs) else { return Ok(None) };
    Ok(bin.with_extension("pdb").is_file().then_some((bin, build.args)))
}

// ------------------------------------------------------------------ the typed entry point

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn a_compile_command_is_built_with_symbols() {
        let (project, out) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        fs::write(project.path().join("main.c"), "int main(void) { return 0; }\n").unwrap();
        let build = |command: &[&str]| {
            let command: Vec<String> = command.iter().map(|word| (*word).to_owned()).collect();
            build_with_symbols(project.path(), out.path(), &command, &[])
        };
        assert!(build(&["python", "main.py"]).unwrap().is_none());
        // needs a Developer Command Prompt: INCLUDE and LIB say where the headers and libraries are
        if Command::new("cl").output().is_err() || std::env::var_os("INCLUDE").is_none() {
            eprintln!("no cl on PATH, skipping");
            return;
        }
        let (built, args) = build(&["cl", "/O2", "main.c", "--", "7"]).unwrap().unwrap();
        assert!(built.starts_with(util::absolute(out.path())) && built.with_extension("pdb").is_file());
        assert_eq!(args, ["7"]);
        let left: Vec<_> = fs::read_dir(project.path()).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(left, ["main.c"]);
    }

    #[cfg(windows)]
    #[test]
    fn cl_builds_c_and_cpp_and_keeps_linker_options_last() {
        assert_eq!(detect("cl"), Some(Lang::C));
        assert_eq!(detect("C:\\VS\\bin\\CL.EXE"), Some(Lang::C));
        let args: Vec<String> =
            ["/O2", "/EHsc", "main.cpp", "/Fe:app.exe", "/Foout\\", "/link", "/STACK:8000000", "--", "7"]
                .iter()
                .map(|a| a.to_string())
                .collect();
        assert_eq!(refine(Lang::C, &args), Lang::Cpp);
        let b = Build::parse(&args, Lang::Cpp).unwrap();
        assert_eq!(b.compile, ["/O2", "/EHsc", "main.cpp"]);
        assert_eq!(b.sources, ["main.cpp"]);
        assert_eq!(b.link, ["/link", "/STACK:8000000"]);
        assert_eq!(b.args, ["7"]);
    }

    #[test]
    fn duration_ends_an_app_that_runs_until_closed() {
        let Some(cc) = ["cc", "gcc", "clang"].into_iter().find(|c| Command::new(c).arg("--version").output().is_ok())
        else {
            eprintln!("no C compiler on PATH, skipping");
            return;
        };
        let tmp = std::env::temp_dir();
        // macOS's temp folder is behind a symlink; the profile has the real paths
        let tmp = if cfg!(windows) { tmp } else { tmp.canonicalize().unwrap() };
        let dir = tmp.join(format!("fa-c-duration-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        // a server's shape: work, forever
        let main = "long work(long n) {\n    long s = 0;\n    for (long i = 0; i < n; i++) s += i * i % 7;\n    return s;\n}\n\nint main(void) {\n    volatile long sink = 0;\n    for (;;) sink += work(20000000);\n}\n";
        fs::write(dir.join("main.c"), main).unwrap();
        let ctx = Ctx::new(&dir).unwrap();
        let p = profile(&ctx, cc, &["-O1".into(), "main.c".into()], Lang::C, Some(1.0));
        let after = fs::read_to_string(dir.join("main.c")).unwrap();
        let _ = fs::remove_dir_all(&dir);
        let p = p.unwrap();
        assert!(p.functions.iter().any(|f| f.name == "work" && f.ncalls > 0), "{:?}", p.functions);
        assert!((0.9..10.0).contains(&p.wall), "{}", p.wall);
        assert_eq!(after, main);
    }

    #[test]
    fn finds_c_and_cpp_functions() {
        let c = "#include <stdio.h>\n/* a { comment */\nstatic int lev(const char *a, const char *b) {\n  return 0;\n}\n\nlong count(const int *xs, size_t n, int max)\n{\n  if (n) { return 1; }\n  printf(\"{\");\n  return 0;\n}\nint main(void) { return lev(\"a\", \"b\"); }\n";
        assert_eq!(detect("icpx"), Some(Lang::Cpp));
        assert_eq!(detect("C:\\oneAPI\\bin\\dpcpp.exe"), Some(Lang::Cpp));
        assert_eq!(detect("icx"), Some(Lang::C));
        assert_eq!(detect("icx-cl"), None);
        let f = parse(c);
        assert_eq!(f.iter().map(|f| f.name.as_str()).collect::<Vec<_>>(), ["lev", "count", "main"]);
        assert_eq!(f[0].ret, "int");
        assert!(f[0].is_static);
        assert_eq!(
            c_kinds(&f[1].params).unwrap(),
            vec![CKind::Array(scalar("int").unwrap(), 1), CKind::Len, CKind::Scalar(scalar("int").unwrap())]
        );
        let cpp = "namespace text {\nclass Fuzzy {\npublic:\n  static std::vector<std::pair<int, int>> find(const std::vector<std::string> &names, int max = 2) {\n    return {};\n  }\n  int size() const { return 0; }\n};\n}\n";
        let f = parse(cpp);
        assert_eq!(f.len(), 2);
        assert_eq!(f[0].class.as_deref(), Some("Fuzzy"));
        assert_eq!(f[0].namespaces, ["text"]);
        assert_eq!(f[0].params[1].default.as_deref(), Some("2"));
        assert_eq!(cpp_rust_type(&f[0].ret).as_deref(), Some("Vec<(i32, i32)>"));
        assert_eq!(cpp_rust_type("const std::vector<std::string>&").as_deref(), Some("Vec<String>"));
        assert_eq!(detect("clang++"), Some(Lang::Cpp));
        assert_eq!(detect("/usr/bin/gcc-14"), Some(Lang::C));
        assert_eq!(detect("clang-cl"), None.or(detect("clang-cl")));
        let b =
            Build::parse(&["-O2".into(), "main.c".into(), "-o".into(), "app".into(), "--".into(), "x".into()], Lang::C)
                .unwrap();
        assert_eq!(
            (b.compile, b.sources, b.args),
            (vec!["-O2".to_string(), "main.c".to_string()], vec!["main.c".to_string()], vec!["x".to_string()])
        );
    }

    /// (name, return type) of each function found.
    fn found(src: &str) -> Vec<(String, String)> {
        parse(src).into_iter().map(|f| (f.name, f.ret)).collect()
    }

    #[test]
    fn files_as_windows_editors_save_them_scan_like_unix_ones() {
        // a macro over two lines, one whose second line opens a brace nothing closes, then two functions
        let lf = "#include <stdio.h>\n#define MIN(a, b) \\\n    ((a) < (b) ? (a) : (b))\n#define OPEN_BLOCK(x) \\\n    if (x) {\nint smaller(int a, int b) { return MIN(a, b); }\nint add(int a, int b) { return a + b; }\n";
        let want = vec![("smaller".to_string(), "int".to_string()), ("add".to_string(), "int".to_string())];
        assert_eq!(found(lf), want);
        // CRLF line ends: the backslash is followed by \r before the \n
        assert_eq!(found(&lf.replace('\n', "\r\n")), want);
        // a byte order mark in front of the #include on the first line
        assert_eq!(found(&format!("\u{feff}{lf}")), want);
        assert_eq!(found(&format!("\u{feff}{}", lf.replace('\n', "\r\n"))), want);
        let f = parse("\u{feff}#include <stdio.h>\nint add(int a, int b) { return a + b; }\n");
        assert_eq!((f[0].ret.as_str(), f[0].decl_start), ("int", "\u{feff}#include <stdio.h>\n".len()));
        // the text offsets into it stay the file's own
        let crlf = "#define N \\\r\n    3\r\nint three(void) { return N; }\r\n";
        let f = parse(crlf);
        assert_eq!(&crlf[f[0].body_open..=f[0].body_close], "{ return N; }");
    }

    #[test]
    fn a_source_that_isnt_utf8_is_told_so() {
        let dir = std::env::temp_dir().join(format!("fa-cfamily-cp1252-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        // a comment in cp1252: the e acute is the single byte 0xE9
        fs::write(dir.join("a.c"), b"/* caf\xe9 */\nint add(int a, int b) { return a + b; }\n").unwrap();
        let ctx = Ctx::new(&dir).unwrap();
        let build = Build::parse(&["cc".into(), "a.c".into()], Lang::C).unwrap();
        let err = describe(&ctx, &build, Lang::C).err().map(|e| e.to_string());
        let _ = fs::remove_dir_all(&dir);
        let err = err.expect("describe refuses the file");
        assert!(err.starts_with("a.c isn't UTF-8 (byte 7 isn't): save the file as UTF-8"), "{err}");
    }

    #[test]
    fn non_ascii_whitespace_in_code_doesnt_panic() {
        // compilers take a no-break space (U+00A0, two bytes) and U+3000 (three bytes) as whitespace
        let f = parse("int\u{a0}add(int a, int b) { return a + b; }\n");
        assert_eq!((f[0].name.as_str(), f[0].ret.as_str()), ("add", "int"));
        let f = parse("int add(int\u{a0}a, int\u{3000}b) { return a + b; }\n");
        assert_eq!(
            f[0].params.iter().map(|p| (p.name.as_str(), p.annotation.as_deref())).collect::<Vec<_>>(),
            [("a", Some("int")), ("b", Some("int"))]
        );
        let body = "return\u{3000}a + b;\n    return\u{a0}rand();";
        let index = FileFuncIndex::new(&f, false);
        let (stops, ..) = blockers(&f[0], body, false, &index);
        assert!(stops.iter().any(|b| b.starts_with("not deterministic: rand")), "{stops:?}");
    }

    #[test]
    fn namespaces_and_extern_c_are_read_whole() {
        let src = "namespace util::math {\nint mul(int a, int b) { return a * b; }\n}\nnamespace {\nint inner(int a) { return a; }\n}\ninline namespace v1 {\nint ver(int a) { return a; }\n}\nnamespace a { namespace b {\nint nested(int a) { return a; }\n} }\nextern \"C\" int add(int a, int b) { return a + b; }\nextern \"C\" {\nint sub(int a, int b) { return a - b; }\n}\nextern \"C\" __attribute__((unused)) static unsigned flag(void) { return 1; }\n";
        let f = parse(src);
        let seen: Vec<(&str, Vec<&str>, &str)> = f
            .iter()
            .map(|f| (f.name.as_str(), f.namespaces.iter().map(String::as_str).collect(), f.ret.as_str()))
            .collect();
        assert_eq!(
            seen,
            [
                ("mul", vec!["util", "math"], "int"),
                ("inner", vec![""], "int"),
                ("ver", vec!["v1"], "int"),
                ("nested", vec!["a", "b"], "int"),
                ("add", vec![], "int"),
                ("sub", vec![], "int"),
                ("flag", vec![], "unsigned"),
            ]
        );
        assert!(!f[4].is_static && f[6].is_static);
        // an extern "C" function is as portable as any other
        let index = FileFuncIndex::new(&f, false);
        let (stops, ..) = blockers(&f[4], "return a + b;", true, &index);
        assert!(stops.is_empty(), "{stops:?}");
    }

    /// A C++ compiler that can include the standard library on this machine (clang 19 with a newer MSVC STL
    /// refuses to, unless told to go on).
    fn cpp_compiler() -> Option<&'static str> {
        ["c++", "g++", "clang++"].into_iter().find(|c| Command::new(c).arg("--version").output().is_ok())
    }

    /// Whether this compiler can write its output into `dir`. MinGW's ld is ANSI-only on Windows, so a folder
    /// outside the ANSI code page is out of its reach: the bridge is for the toolchains that can.
    fn toolchain_writes_to(cc: &str, dir: &Path) -> bool {
        fs::write(dir.join("probe.c"), "int main(void) { return 0; }\n").unwrap();
        let out = dir.join(if cfg!(windows) { "probe.exe" } else { "probe" });
        Command::new(cc).arg("probe.c").arg("-o").arg(out).current_dir(dir).output().is_ok_and(|o| o.status.success())
    }

    #[test]
    fn profile_writes_to_a_folder_outside_the_ansi_code_page() {
        let c = ["cc", "gcc", "clang"].into_iter().find(|c| Command::new(c).arg("--version").output().is_ok());
        let cases = [(c, Lang::C, "main.c", "-O1"), (cpp_compiler(), Lang::Cpp, "main.cpp", "-std=c++17")];
        let tmp = std::env::temp_dir();
        let tmp = if cfg!(windows) { tmp } else { tmp.canonicalize().unwrap() };
        for (cc, lang, file, flag) in cases {
            let Some(cc) = cc else {
                eprintln!("no compiler for {file} on PATH, skipping");
                continue;
            };
            let dir = tmp.join(format!("fa-{file}-\u{e9}\u{65e5}\u{672c}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            if !toolchain_writes_to(cc, &dir) {
                eprintln!("{cc} can't write to a folder outside the ANSI code page, skipping {file}");
                let _ = fs::remove_dir_all(&dir);
                continue;
            }
            let main = "int work(int n) {\n    int s = 0;\n    for (int i = 0; i < n; i++) s += i * i % 7;\n    return s;\n}\n\nint main() {\n    int t = 0;\n    for (int k = 1; k < 30; k++) t += work(k * 1000);\n    return t > 0 ? 0 : 1;\n}\n";
            fs::write(dir.join(file), main).unwrap();
            let args = [flag, "-D_ALLOW_COMPILER_AND_STL_VERSION_MISMATCH", file].map(String::from);
            let ctx = Ctx::new(&dir).unwrap();
            let profiled = profile(&ctx, cc, &args, lang, None);
            let _ = fs::remove_dir_all(&dir);
            let profiled = profiled.unwrap_or_else(|e| panic!("{file}: {e:#}"));
            assert!(profiled.functions.iter().any(|f| f.name == "work" && f.ncalls == 29), "{:?}", profiled.functions);
        }
    }

    #[test]
    fn nvcc_keeps_link_order_and_never_treats_device_code_as_host() {
        let flags = ["-O2", "app.cu", "-lcublas", "-Xcompiler", "flags.cpp", "-o", "ignored.exe", "--", "7"];
        let args: Vec<_> = flags.into_iter().map(str::to_string).collect();
        let build = Build::parse(&args, Lang::Cuda).unwrap();
        assert_eq!(build.sources, ["app.cu"]);
        assert_eq!(build.compile, flags[..5]);
        assert_eq!(build.args, ["7"]);
        assert!(Build::parse(&["-ptx".into(), "app.cu".into()], Lang::Cuda).is_err());
        assert_eq!(detect("C:\\CUDA\\bin\\nvcc.exe"), Some(Lang::Cuda));

        let source = "__global__ void kernel(int *out) { *out = 5; }\n\
            __host__ __device__ int shared(int x) { return x; }\n\
            __host__ int launch(int x) { kernel<<<1, 1>>>(nullptr); return x; }\n\
            int pure(int x) { if (x != 0) return x; return 5; }\n";
        let funcs = parse(source);
        assert_eq!(funcs.len(), 4);
        assert!(funcs[0].device && funcs[1].device);
        assert!(!funcs[2].device && !funcs[3].device);
        let body = |i: usize| &source[funcs[i].body_open + 1..funcs[i].body_close];
        let index = FileFuncIndex::new(&funcs, true);
        assert!(cuda_unsafe_call(body(2), &index));
        assert!(!cuda_unsafe_call(body(3), &index));
        assert!(cuda_unsafe_call("return cudaMemcpy(dst, src, count, kind);", &index));
        assert!(!cuda_external_state(&funcs[3], "int local = x; return local;", &index));
        assert!(cuda_external_state(&funcs[3], "return static_cast<int>(device_count);", &index));
    }

    #[test]
    fn describe_preserves_multiline_and_allman_signatures() {
        let dir = std::env::temp_dir().join(format!("fa-cfamily-desc-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let c_src = concat!(
            "#include <stddef.h>\n",
            "// leading comment\n",
            "long count(const int *xs, size_t n, int max)\n",
            "{\n",
            "    return (long) n + max;\n",
            "}\n\n",
            "int weighted_sum(\n",
            "    const int *xs,\n",
            "    size_t n,\n",
            "    int weight\n",
            ") {\n",
            "    return weight;\n",
            "}\n\n",
            "int *first_ptr(int *xs)\n",
            "{\n",
            "    return xs;\n",
            "}\n\n",
            "int inline_ok(int a) { return a + 1; }\n",
        );
        let cpp_src = concat!(
            "#include <utility>\n",
            "std::pair<int, int> make_pair_fn(\n",
            "    int a,\n",
            "    int b\n",
            ")\n",
            "{\n",
            "    return {a, b};\n",
            "}\n",
        );
        fs::write(dir.join("demo.c"), c_src).unwrap();
        fs::write(dir.join("demo.cpp"), cpp_src).unwrap();

        let ctx = Ctx::new(&dir).unwrap();
        let c_desc = describe(&ctx, &Build::parse(&["cc".into(), "demo.c".into()], Lang::C).unwrap(), Lang::C).unwrap();
        fn by<'a>(items: &'a [Described], name: &str) -> &'a Hotspot {
            &items.iter().find(|d| d.hs.name == name).unwrap().hs
        }

        let count = by(&c_desc, "count");
        assert_eq!((count.line, count.end_line), (3, 6));

        let wsum = by(&c_desc, "weighted_sum");
        assert_eq!((wsum.line, wsum.end_line), (8, 14));

        let fptr = by(&c_desc, "first_ptr");
        assert_eq!((fptr.line, fptr.end_line), (16, 19));

        let inline_ok = by(&c_desc, "inline_ok");
        assert_eq!((inline_ok.line, inline_ok.end_line), (21, 21));

        let cpp_desc =
            describe(&ctx, &Build::parse(&["c++".into(), "demo.cpp".into()], Lang::Cpp).unwrap(), Lang::Cpp).unwrap();
        let mp = by(&cpp_desc, "make_pair_fn");
        assert_eq!((mp.line, mp.end_line), (2, 8));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn insert_at_preserves_reverse_order_for_equal_offsets() {
        let src = "int f() { return 1; }\n";
        let pos = src.find('{').unwrap() + 1;
        let out = insert_at(src, vec![(pos, "A".into()), (pos, "B".into())]);
        assert_eq!(out, "int f() {BA return 1; }\n");
    }

    #[test]
    fn line_index_matches_byte_scan_across_all_offsets() {
        let src = "alpha\nbeta\r\ngamma\ndelta";
        let index = LineIndex::new(src);
        for offset in 0..=src.len() + 5 {
            let expected = src[..offset.min(src.len())].bytes().filter(|&c| c == b'\n').count() as u32 + 1;
            assert_eq!(index.line_of(offset), expected, "offset={offset}");
        }
    }
}
