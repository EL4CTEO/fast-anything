//! Python backend: profile with cProfile, record real calls, scaffold a PyO3 crate, build it,
//! replay the recordings against it, and swap it in with a small reversible shim.

use crate::backend::{self, Profile, Recording};
use crate::hotspot::Hotspot;
use crate::state::{Ctx, Port, Verify};
use crate::util::{combined, forward_slashes, output, relative, rust_ident, tail};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::Duration;

const RUNNER: &str = include_str!("python/runner.py");
const HOOK: &str = include_str!("python/sitecustomize.py");
const PYO3: &str = "0.30";
/// rust-numpy, for NDArray parameters and results; its versions follow PyO3's.
const NUMPY: &str = "0.30";
pub const DISABLE_ENV: &str = "FAST_ANYTHING_DISABLE";

pub fn is_python(program: &str) -> bool {
    let stem = crate::util::program_stem(program);
    stem == "py" || stem.starts_with("python") || stem.starts_with("pypy")
}

/// Tools that run a command inside a project's virtualenv: `uv run app.py`, `poetry run python app.py`.
const ENV_RUNNERS: &[&str] = &["uv", "poetry", "pipenv", "pdm", "hatch", "rye"];

/// `uv run [python] app.py ...` (and the other ENV_RUNNERS) as `<the env's python> app.py ...`, so
/// every later run uses the same interpreter and packages. `query` runs the runner's own python
/// and returns what it prints. None when the command doesn't start with a runner.
pub fn unwrap_env_runner(command: &[String], query: impl Fn(&[&str]) -> Result<String>) -> Result<Option<Vec<String>>> {
    let runner = crate::util::program_stem(command.first().map(String::as_str).unwrap_or_default());
    if !ENV_RUNNERS.contains(&runner.as_str()) || command.get(1).map(String::as_str) != Some("run") {
        return Ok(None);
    }
    let mut rest = &command[2..];
    if rest.first().is_some_and(|a| is_python(a)) {
        rest = &rest[1..];
    }
    let shown = command[..2].join(" ");
    match rest.first().map(String::as_str) {
        None => bail!("name the script after {shown}, e.g.  fast scan -- {shown} app.py"),
        Some(a) if a.starts_with('-') && a != "-m" => bail!(
            "fast-anything can't pass options to {shown}. Get its interpreter with  {shown} python -c \"import sys; print(sys.executable)\"  and scan with that: fast scan -- <that python> app.py"
        ),
        Some(a) if a != "-m" && !a.ends_with(".py") => bail!(
            "{a} isn't a .py script. Run the code it starts as  {shown} python -m <module>  or  {shown} python <script>.py"
        ),
        _ => {}
    }
    let mut ask = command[..2].iter().map(String::as_str).collect::<Vec<_>>();
    // -X utf8: a piped stdout is in the ANSI code page on Windows, and the path is read back as UTF-8
    ask.extend(["python", "-X", "utf8", "-c", "import sys; print(sys.executable)"]);
    let exe = query(&ask)?.trim().to_string();
    ensure!(!exe.is_empty(), "{shown} didn't say which python it uses");
    Ok(Some(std::iter::once(exe).chain(rest.iter().cloned()).collect()))
}

/// Whether `arg` is a Windows Python Launcher (`py`) version selector such as `-3`, `-3.13`,
/// `-3.13.1`, `-3.13t`, `-3.13t-64`, `-3-arm64`, `-V:3.13`, `-V:`, or `--version:3.13`.
/// Excludes `-0`/`-0p` (`--list`), `-V`, and plain Python flags.
fn is_py_version_selector(arg: &str) -> bool {
    if arg.starts_with("-V:") || arg.starts_with("--version:") {
        return true;
    }
    let Some(rest) = arg.strip_prefix('-') else {
        return false;
    };
    let (ver, suffix) = match rest.find('-') {
        Some(i) => (&rest[..i], Some(&rest[i + 1..])),
        None => (rest, None),
    };
    // Free-threaded builds (PEP 703) allow a trailing `t`/`T` before any arch suffix (e.g. `-3.13t-64`).
    let ver = ver.strip_suffix(['t', 'T']).unwrap_or(ver);
    let mut parts = ver.split('.');
    let valid_ver = match (parts.next(), parts.next(), parts.next(), parts.next()) {
        // py.exe only treats single-digit major versions 2 and 3 as short selectors (`-2...`, `-3...`).
        (Some("2" | "3"), min, micro, None) => {
            let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
            min.is_none_or(digits) && micro.is_none_or(digits)
        }
        _ => false,
    };
    let valid_suffix = match suffix {
        None => true,
        Some(s) => !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric()),
    };
    valid_ver && valid_suffix
}

/// Split off a leading Windows Python Launcher (`py`) version selector.
/// Only applies when `program` is `py`; `python`/`python3` and `py` without a selector are untouched.
fn split_py_launcher_selector<'a>(program: &str, args: &'a [String]) -> (Option<&'a str>, &'a [String]) {
    if crate::util::program_stem(program) == "py"
        && let Some((first, rest)) = args.split_first()
        && is_py_version_selector(first)
    {
        return (Some(first.as_str()), rest);
    }
    (None, args)
}

/// The absolute interpreter path behind python, python3, py, .venv/bin/python, ...
pub fn resolve(program: &str, args: &[String], root: &Path) -> Result<String> {
    if !is_python(program) {
        bail!(
            "fast-anything v0.1 speaks Python. Start the command with python, e.g.\n    fast scan -- python app.py\n  (Node/TypeScript is next on the roadmap)"
        );
    }
    let prog = if program.contains(['/', '\\']) { root.join(program) } else { PathBuf::from(program) };
    let selector = if cfg!(windows) { split_py_launcher_selector(program, args).0 } else { None };
    let mut cmd = Command::new(&prog);
    if let Some(sel) = selector {
        cmd.arg(sel);
    }
    let out = output(
        utf8_output(cmd.args(["-c", "import sys; print(sys.executable); print(*sys.version_info[:2])"]))
            .current_dir(root),
        "python",
    )?;
    ensure!(out.status.success(), "{program} failed:\n{}", tail(&combined(&out), 5));
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    let mut lines = text.lines();
    let exe = lines.next().unwrap_or_default().trim().to_string();
    let version: Vec<u32> =
        lines.next().unwrap_or_default().split_whitespace().filter_map(|s| s.parse().ok()).collect();
    ensure!(!exe.is_empty(), "couldn't find the interpreter behind {program}");
    ensure!(version.as_slice() >= &[3, 10][..], "Python 3.10 or newer is needed (found {version:?})");
    Ok(exe)
}

/// Drop a leading Windows `py` launcher version selector when `ctx.state.command` started with `py`.
/// Shared by `profile`, `record` (via `helper`), and `bench` so the resolved `python.exe` and
/// `runner.py` never receive launcher-only flags like `-3`, `-3.13`, or `-V:3.13`.
fn strip_launcher_selector<'a>(ctx: &Ctx, args: &'a [String]) -> &'a [String] {
    if cfg!(windows) {
        let program = ctx.state.command.first().map(String::as_str).unwrap_or_default();
        split_py_launcher_selector(program, args).1
    } else {
        args
    }
}

/// What bench runs for Python: the resolved interpreter with any Windows `py` launcher version
/// selector stripped.
pub fn bench_command(ctx: &Ctx, python: &str) -> Result<(String, Vec<String>)> {
    let args = strip_launcher_selector(ctx, ctx.state.command.get(1..).unwrap_or_default());
    Ok((python.to_string(), args.to_vec()))
}

/// Make Python write UTF-8 to a pipe: on Windows (before Python 3.15) that is the ANSI code page, which
/// mangles a path like `C:\Users\Dánièle\venv` once it's read back as UTF-8.
fn utf8_output(cmd: &mut Command) -> &mut Command {
    cmd.env("PYTHONIOENCODING", "utf-8").env("PYTHONUTF8", "1")
}

fn helper_command(ctx: &Ctx, python: &str, runner: &Path, mode: &str, job_path: &Path, app_args: &[String]) -> Command {
    let app_args = strip_launcher_selector(ctx, app_args);
    let mut cmd = Command::new(python);
    cmd.arg(runner).arg(mode).arg(job_path).arg("--").args(app_args).current_dir(&ctx.root).stdin(Stdio::null());
    utf8_output(&mut cmd);
    cmd
}

fn helper(ctx: &Ctx, python: &str, mode: &str, job: Value, app_args: &[String]) -> Result<Output> {
    helper_for(ctx, python, mode, job, app_args, None)
}

/// helper, stopping the run from outside after `limit` (the app may ignore the runner's Ctrl+C).
fn helper_for(
    ctx: &Ctx,
    python: &str,
    mode: &str,
    job: Value,
    app_args: &[String],
    limit: Option<Duration>,
) -> Result<Output> {
    let runner = ctx.fast.join("runner.py");
    fs::write(&runner, RUNNER)?;
    let job_path = ctx.fast.join(format!("job-{mode}.json"));
    fs::write(&job_path, serde_json::to_vec_pretty(&job)?)?;
    let mut cmd = helper_command(ctx, python, &runner, mode, &job_path, app_args);
    if mode != "verify" {
        watch_workers(ctx, &mut cmd, &runner, &job_path, mode)?;
    }
    let (out, killed) = crate::util::output_for(&mut cmd, "python", limit, Duration::from_secs(10))?;
    if killed {
        bail!(
            "the app was still running {}s after --duration: does it stop on Ctrl+C?",
            limit.unwrap_or_default().as_secs()
        );
    }
    if !out.status.success() {
        bail!("the python {mode} run failed ({}):\n{}", out.status, tail(&combined(&out), 30));
    }
    Ok(out)
}

/// Let the app's multiprocessing workers profile or record too: a sitecustomize first on PYTHONPATH
/// wraps each worker (see python/sitecustomize.py), which leaves its results in .fast/children.
fn watch_workers(ctx: &Ctx, cmd: &mut Command, runner: &Path, job: &Path, mode: &str) -> Result<()> {
    let hook = ctx.fast.join("hook");
    fs::create_dir_all(&hook)?;
    fs::write(hook.join("sitecustomize.py"), HOOK)?;
    let children = ctx.fast.join("children");
    let _ = fs::remove_dir_all(&children);
    fs::create_dir_all(&children)?;
    let mut paths = vec![hook];
    if let Some(existing) = std::env::var_os("PYTHONPATH") {
        paths.extend(std::env::split_paths(&existing));
    }
    // A project path with the separator in it (legal on Linux: `/work/x:a`) can't go on PYTHONPATH,
    // so the main process is still profiled or recorded, and its worker processes aren't (#212).
    let joined = match crate::util::join_search_path(paths) {
        Ok(joined) => joined,
        Err(e) => {
            crate::ui::warn(format!("not hooking multiprocessing workers, only the main process is covered: {e}"));
            return Ok(());
        }
    };
    cmd.env("PYTHONPATH", joined)
        .env("FAST_ANYTHING_CHILDREN", &children)
        .env("FAST_ANYTHING_RUNNER", runner)
        .env("FAST_ANYTHING_JOB", job)
        .env("FAST_ANYTHING_MODE", mode);
    Ok(())
}

/// `duration`: stop the app after that many seconds (as Ctrl+C would), for servers and GUIs.
/// `keep_failed`: rank the profile even when the app exits non-zero or raises (the runner adds a note).
pub fn profile(
    ctx: &Ctx,
    python: &str,
    app_args: &[String],
    duration: Option<f64>,
    keep_failed: bool,
) -> Result<Profile> {
    let out = ctx.fast.join("profile.json");
    let job = json!({ "root": ctx.root, "out": out, "max": 40, "duration": duration, "keep_failed": keep_failed });
    let limit = duration.map(|d| Duration::from_secs_f64(d + 15.0));
    let run = helper_for(ctx, python, "profile", job, app_args, limit)?;
    let profile: Profile = serde_json::from_str(&fs::read_to_string(&out)?).context("reading the profile")?;
    Ok(profile.printed(&run))
}

const MAIN_GUARD: &[&str] =
    &["if__name__==\"__main__\":", "if__name__=='__main__':", "if\"__main__\"==__name__:", "if'__main__'==__name__:"];

fn main_guard(text: &str) -> Option<usize> {
    backend::line_starting(text, MAIN_GUARD)
}

pub fn record(
    ctx: &Ctx,
    python: &str,
    app_args: &[String],
    hs: &Hotspot,
    out: &Path,
    limit: usize,
) -> Result<Recording> {
    let module = hs.module.as_deref().context("this function can't be imported")?;
    let meta = out.with_extension("meta.json");
    let job = json!({ "module": module, "func": hs.name, "owner": hs.owner, "out": out, "meta": meta, "limit": limit });
    if module != "__main__" {
        helper(ctx, python, "record", job, app_args)?;
    } else {
        // The entry script can't be patched from outside: insert a wrapping line before its
        // if __name__ == "__main__" block for this run, then put the file back byte for byte.
        let file = ctx.root.join(&hs.file);
        let original = fs::read_to_string(&file).with_context(|| format!("reading {}", hs.file))?;
        let backup_dir = ctx.fast.join("backup");
        fs::create_dir_all(&backup_dir)?;
        let backup = backup_dir.join(crate::util::slug(&hs.file));
        fs::write(&backup, &original)?;
        let wrap = match hs.owner.as_deref() {
            Some(cls) => format!(
                "try:\n    {cls}.{f} = staticmethod(__fast_anything_wrap__({cls}.{f}))\nexcept NameError:\n    pass",
                f = hs.name
            ),
            None => format!("try:\n    {f} = __fast_anything_wrap__({f})\nexcept NameError:\n    pass", f = hs.name),
        };
        fs::write(&file, backend::insert_marked(&original, "#", &format!("recording {}", hs.id), &wrap, main_guard))?;
        let run = helper(ctx, python, "record", job, app_args);
        fs::write(&file, &original)
            .with_context(|| format!("restoring {} (a copy is in {})", hs.file, backup.display()))?;
        let _ = fs::remove_file(&backup);
        run?;
    }
    serde_json::from_str(&fs::read_to_string(&meta)?).context("reading the recording summary")
}

// ------------------------------------------------------------------ the Rust crate

/// Rust type for a Python annotation, if there's an obvious one.
pub fn rust_type(annotation: &str, owned: bool) -> Option<String> {
    rust_type_in(annotation, owned, &|_| None)
}

/// rust_type, with `known` naming the Rust type for other names (structs generated for dataclasses).
fn rust_type_in(annotation: &str, owned: bool, known: &dyn Fn(&str) -> Option<String>) -> Option<String> {
    rust_type_at(annotation, owned, false, known)
}

/// `returned`: a tuple[T, ...] in the result has to stay a tuple, and a Vec would come back as a list.
fn rust_type_at(
    annotation: &str,
    owned: bool,
    returned: bool,
    known: &dyn Fn(&str) -> Option<String>,
) -> Option<String> {
    let a: String = annotation.chars().filter(|c| !c.is_whitespace()).collect();
    let a = a.trim_start_matches("typing.");
    let inner = |prefix: &[&str]| {
        prefix
            .iter()
            .find_map(|p| a.strip_prefix(p).and_then(|r| r.strip_prefix('[')).and_then(|r| r.strip_suffix(']')))
    };
    if let Some(x) = a.strip_suffix("|None").or_else(|| a.strip_prefix("None|")).or_else(|| inner(&["Optional"])) {
        return rust_type_at(x, owned, returned, known).map(|t| format!("Option<{t}>"));
    }
    Some(match a {
        "int" => "i64".into(),
        "float" => "f64".into(),
        "bool" => "bool".into(),
        "str" if owned => "String".into(),
        "str" => "&str".into(),
        "bytes" if owned => "Vec<u8>".into(),
        "bytes" => "&[u8]".into(),
        "bytearray" if owned => "Vec<u8>".into(),
        // PyO3's &[u8] only takes bytes; a Cow borrows those and copies a bytearray
        "bytearray" => "std::borrow::Cow<'_, [u8]>".into(),
        "None" if owned => "()".into(),
        _ => {
            if let Some(t) = known(a) {
                t
            } else if let Some(x) = inner(&["NDArray", "npt.NDArray", "np.typing.NDArray", "numpy.typing.NDArray"]) {
                let elem = numpy_elem(x)?;
                if owned {
                    format!("Py<numpy::PyArrayDyn<{elem}>>")
                } else {
                    format!("numpy::PyReadonlyArrayDyn<'_, {elem}>")
                }
            } else if let Some(x) = inner(&["list", "List", "Sequence"]) {
                format!("Vec<{}>", rust_type_at(x, true, returned, known)?)
            } else if let Some(x) = inner(&["tuple", "Tuple"]) {
                let raw_parts = split_top(x);
                let any_length = raw_parts.len() == 2 && raw_parts[1].trim() == "...";
                if any_length && returned {
                    "Py<pyo3::types::PyTuple>".into()
                } else if any_length {
                    format!("Vec<{}>", rust_type_in(&raw_parts[0], true, known)?)
                } else {
                    let parts: Option<Vec<String>> =
                        raw_parts.iter().map(|p| rust_type_at(p, true, returned, known)).collect();
                    let parts = parts?;
                    if parts.iter().any(|p| p == "...") {
                        return None;
                    }
                    if parts.len() == 1 { format!("({},)", parts[0]) } else { format!("({})", parts.join(", ")) }
                }
            } else if let Some(x) = inner(&["dict", "Dict", "Mapping"]) {
                let kv = split_top(x);
                if kv.len() != 2 {
                    return None;
                }
                let key = rust_type_in(&kv[0], true, known)?;
                let value = rust_type_at(&kv[1], true, returned, known)?;
                if key.contains("f64") {
                    return None; // f64 is neither Eq nor Hash: no HashMap key
                }
                if returned {
                    // a HashMap would come back in a random order; a dict keeps the order it was built in
                    "Py<pyo3::types::PyDict>".into()
                } else {
                    format!("std::collections::HashMap<{key}, {value}>")
                }
            } else {
                let x = inner(&["set", "Set", "frozenset"])?;
                let elem = rust_type_in(x, true, known)?;
                if elem.contains("f64") {
                    return None; // f64 is neither Eq nor Hash: no HashSet element
                }
                format!("std::collections::HashSet<{elem}>")
            }
        }
    })
}

/// Rust element type for a NumPy dtype in NDArray[...]: np.float64 -> f64.
fn numpy_elem(dtype: &str) -> Option<&'static str> {
    let d = dtype.trim_start_matches("numpy.").trim_start_matches("np.");
    Some(match d {
        "float64" | "double" => "f64",
        "float32" | "single" => "f32",
        "int64" => "i64",
        "int32" => "i32",
        "int16" => "i16",
        "int8" => "i8",
        "uint64" => "u64",
        "uint32" => "u32",
        "uint16" => "u16",
        "uint8" => "u8",
        "bool" | "bool_" => "bool",
        _ => return None,
    })
}

/// NumPy's name for a dtype string as recorded ("<f8" -> float64).
fn dtype_name(dtype: &str) -> &str {
    match dtype.trim_start_matches(['<', '>', '|', '=']) {
        "f8" => "float64",
        "f4" => "float32",
        "i8" => "int64",
        "i4" => "int32",
        "i2" => "int16",
        "i1" => "int8",
        "u8" => "uint64",
        "u4" => "uint32",
        "u2" => "uint16",
        "u1" => "uint8",
        "b1" => "bool",
        other => other,
    }
}

/// A recorded array as Python would show it: array([1.0, 2.5], dtype=float64), or just its shape.
fn array_value(dtype: &str, shape: &[Value], data: &str) -> String {
    let kind = dtype.trim_start_matches(['<', '>', '|', '=']);
    let name = dtype_name(dtype);
    let dims: Vec<String> = shape.iter().map(|d| d.to_string()).collect();
    let size: usize = kind.get(1..).and_then(|n| n.parse().ok()).unwrap_or(0);
    let bytes = base64_decode(data).filter(|_| dims.len() == 1 && size > 0 && size <= 8 && !dtype.starts_with('>'));
    let Some(bytes) = bytes else {
        let trailing = if dims.len() == 1 { "," } else { "" };
        return format!("array(shape=({}{trailing}), dtype={name})", dims.join(", "));
    };
    let mut values: Vec<String> = bytes
        .chunks_exact(size)
        .take(8)
        .map(|c| {
            let mut b = [0u8; 8];
            b[..size].copy_from_slice(c);
            match kind.as_bytes()[0] {
                b'f' if size == 8 => format!("{:?}", f64::from_le_bytes(b)),
                b'f' => format!("{:?}", f32::from_le_bytes([b[0], b[1], b[2], b[3]])),
                b'b' => (if b[0] != 0 { "True" } else { "False" }).to_string(),
                b'i' => {
                    let shift = 64 - 8 * size as u32;
                    ((i64::from_le_bytes(b) << shift) >> shift).to_string()
                }
                _ => u64::from_le_bytes(b).to_string(),
            }
        })
        .collect();
    if bytes.len() / size > 8 {
        values.push("…".into());
    }
    format!("array([{}], dtype={name})", values.join(", "))
}

fn base64_decode(text: &str) -> Option<Vec<u8>> {
    let digit = |c: u8| match c {
        b'A'..=b'Z' => Some(c - b'A'),
        b'a'..=b'z' => Some(c - b'a' + 26),
        b'0'..=b'9' => Some(c - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    };
    let (mut out, mut acc, mut bits) = (Vec::new(), 0u32, 0);
    for c in text.bytes().filter(|&c| c != b'=') {
        acc = (acc << 6) | digit(c)? as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    Some(out)
}

/// Split "a,b[c,d],e" on top-level commas.
fn split_top(s: &str) -> Vec<String> {
    let (mut depth, mut cur, mut out) = (0, String::new(), vec![]);
    for c in s.chars() {
        match c {
            '[' => depth += 1,
            ']' => depth -= 1,
            ',' if depth == 0 => {
                out.push(std::mem::take(&mut cur));
                continue;
            }
            _ => {}
        }
        cur.push(c);
    }
    out.push(cur);
    out
}

fn ident(name: &str) -> String {
    rust_ident(name)
}

/// Unescape a single Python string literal (as emitted by `ast.unparse`, e.g. `'\\n'`, `"don't"`).
/// Returns None for compound expressions (`"a" + "b"`), prefixes (`b"..."`), or unknown escapes.
fn parse_py_str_literal(v: &str) -> Option<String> {
    let quote = match v.as_bytes() {
        [q @ (b'\'' | b'"'), .., end] if v.len() >= 2 && *end == *q => *q as char,
        _ => return None,
    };
    let inner = &v[1..v.len() - 1];
    let mut chars = inner.chars().peekable();
    let mut out = String::with_capacity(inner.len());
    while let Some(c) = chars.next() {
        if c == quote {
            // Unescaped closing quote before the end, e.g. `"a" + "b"`.
            return None;
        }
        if c != '\\' {
            out.push(c);
            continue;
        }
        let esc = chars.next()?;
        match esc {
            '\\' => out.push('\\'),
            '\'' => out.push('\''),
            '"' => out.push('"'),
            'a' => out.push('\x07'),
            'b' => out.push('\x08'),
            'f' => out.push('\x0c'),
            'n' => out.push('\n'),
            'r' => out.push('\r'),
            't' => out.push('\t'),
            'v' => out.push('\x0b'),
            '0'..='7' => {
                let mut val = esc.to_digit(8)?;
                for _ in 0..2 {
                    if let Some(&d) = chars.peek()
                        && ('0'..='7').contains(&d)
                    {
                        val = val * 8 + chars.next()?.to_digit(8)?;
                    } else {
                        break;
                    }
                }
                out.push(char::from_u32(val)?);
            }
            'x' | 'u' | 'U' => {
                let n = match esc {
                    'x' => 2,
                    'u' => 4,
                    _ => 8,
                };
                let mut hex = String::with_capacity(n);
                for _ in 0..n {
                    let d = chars.next()?;
                    if !d.is_ascii_hexdigit() {
                        return None;
                    }
                    hex.push(d);
                }
                let code = u32::from_str_radix(&hex, 16).ok()?;
                out.push(char::from_u32(code)?);
            }
            _ => return None,
        }
    }
    Some(out)
}

/// A Python default value as a PyO3 signature default compatible with `rust_ty`, if it's a simple literal.
fn rust_default(value: &str, rust_ty: &str) -> Option<String> {
    let v = value.trim();
    if v == "None" {
        return Some("None".into());
    }
    let (inner, is_option) = match rust_ty.strip_prefix("Option<").and_then(|s| s.strip_suffix('>')) {
        Some(inner) => (inner, true),
        None => (rust_ty, false),
    };
    let lit = match inner {
        "bool" => match v {
            "True" => "true".into(),
            "False" => "false".into(),
            _ => return None,
        },
        "i64" => v.parse::<i64>().ok()?.to_string(),
        "f64" => {
            let stripped = v.strip_prefix('+').unwrap_or(v);
            let unsigned = stripped.strip_prefix('-').unwrap_or(stripped);
            if !unsigned.bytes().next().is_some_and(|b| b.is_ascii_digit()) {
                return None;
            }
            if !stripped.parse::<f64>().is_ok_and(f64::is_finite) {
                return None;
            }
            if stripped.contains(['.', 'e', 'E']) {
                stripped.to_string()
            } else if stripped == "-0" {
                "0.0".into()
            } else {
                format!("{stripped}.0")
            }
        }
        "&str" => format!("{:?}", parse_py_str_literal(v)?),
        _ => return None,
    };
    Some(if is_option { format!("Some({lit})") } else { lit })
}

/// The PyO3 signature default for a parameter: its typed literal, or None when the Python default
/// isn't a compatible literal (the port then gets Option<T> = None and applies the default itself).
fn signature_default(p: &crate::hotspot::Param, rust_ty: &str) -> Option<String> {
    p.default.as_deref().map(|d| rust_default(d, rust_ty).unwrap_or_else(|| "None".into()))
}

/// The annotation names this class (as a whole word: Point in list[Point], not in PointCloud).
fn mentions(annotation: Option<&str>, class: &str) -> bool {
    annotation.is_some_and(|a| a.split(|c: char| !c.is_alphanumeric() && c != '_').any(|w| w == class))
}

/// Rust name for the struct of a dataclass or NamedTuple: its own, unless that would hide a Rust
/// prelude type (a NamedTuple called Box).
fn struct_name(class: &str) -> String {
    const PRELUDE: &[&str] = &[
        "Box",
        "Vec",
        "String",
        "Option",
        "Some",
        "None",
        "Result",
        "Ok",
        "Err",
        "Self",
        "Copy",
        "Clone",
        "Send",
        "Sync",
        "Sized",
        "Drop",
        "Fn",
        "FnMut",
        "FnOnce",
        "Default",
        "Iterator",
        "ToString",
        "ToOwned",
        "Into",
        "From",
        "AsRef",
        "AsMut",
        "Eq",
        "PartialEq",
        "Ord",
        "PartialOrd",
        "Extend",
        "IntoIterator",
        "Unpin",
    ];
    if PRELUDE.contains(&class) { format!("Py{class}") } else { class.to_string() }
}

/// `#[derive(FromPyObject)]` structs for the dataclasses and NamedTuples the parameters use, when
/// every field has a Rust type; PyO3 reads them field by field, by attribute.
/// Returns (Python class name, Rust struct definition).
fn record_structs(hs: &Hotspot) -> Vec<(String, String)> {
    let mut out = vec![];
    let in_params = |name: &str| hs.params.iter().any(|p| mentions(p.annotation.as_deref(), name));
    for (name, fields) in hs.records.iter().filter(|(name, _)| in_params(name)) {
        let Some(types) =
            fields.iter().map(|f| f.annotation.as_deref().and_then(|a| rust_type(a, true))).collect::<Option<Vec<_>>>()
        else {
            continue;
        };
        let mut def = format!("#[derive(FromPyObject)]\n#[allow(dead_code)]\nstruct {} {{\n", struct_name(name));
        for (f, ty) in fields.iter().zip(types) {
            if ident(&f.name) != f.name {
                def.push_str(&format!("    #[pyo3(attribute(\"{}\"))]\n", f.name));
            }
            def.push_str(&format!("    {}: {ty},\n", ident(&f.name)));
        }
        def.push_str("}\n\n");
        out.push((name.clone(), def));
    }
    out
}

fn param_rust_type(p: &crate::hotspot::Param, known: &dyn Fn(&str) -> Option<String>) -> String {
    // `*args` arrives as one tuple and `**kwargs` as an optional dict (None when no keyword was passed).
    if p.splat {
        return "&Bound<'_, PyTuple>".into();
    }
    if p.kwsplat {
        return "Option<&Bound<'_, PyDict>>".into();
    }
    p.annotation.as_deref().and_then(|a| rust_type_in(a, false, known)).unwrap_or_else(|| "&Bound<'_, PyAny>".into())
}

pub fn lib_rs(hs: &Hotspot, port: &Port) -> String {
    let structs = record_structs(hs);
    let known = |a: &str| structs.iter().any(|(name, _)| name == a).then(|| struct_name(a));
    let param_tys: Vec<String> = hs.params.iter().map(|p| param_rust_type(p, &known)).collect();
    let mut params: Vec<String> = hs
        .params
        .iter()
        .zip(&param_tys)
        .map(|(p, base_ty)| {
            let ty = if signature_default(p, base_ty).as_deref() == Some("None") && !base_ty.starts_with("Option<") {
                format!("Option<{base_ty}>")
            } else {
                base_ty.clone()
            };
            format!("{}: {ty}", ident(&p.name))
        })
        .collect();
    let signature = if hs.params.iter().any(|p| p.default.is_some() || p.kwonly || p.splat || p.kwsplat) {
        let mut parts = vec![];
        for (i, (p, base_ty)) in hs.params.iter().zip(&param_tys).enumerate() {
            // A bare `*` starts the keyword-only parameters, unless `*args` already did.
            if p.kwonly && (i == 0 || !(hs.params[i - 1].kwonly || hs.params[i - 1].splat)) {
                parts.push("*".to_string());
            }
            parts.push(if p.splat {
                format!("*{}", ident(&p.name))
            } else if p.kwsplat {
                format!("**{}", ident(&p.name))
            } else {
                match signature_default(p, base_ty) {
                    Some(d) => format!("{} = {d}", ident(&p.name)),
                    None => ident(&p.name),
                }
            });
        }
        format!("#[pyo3(signature = ({}))]\n", parts.join(", "))
    } else {
        String::new()
    };
    // Generated record structs derive only FromPyObject (for parameters); a returned
    // dataclass/NamedTuple must construct the original Python class as Py<PyAny>.
    let ret = hs
        .returns
        .as_deref()
        .and_then(|a| rust_type_at(a, true, true, &|_| None))
        .unwrap_or_else(|| "Py<PyAny>".into());
    if ret.contains("PyTuple") || ret.contains("PyDict") {
        params.insert(0, "py: Python<'_>".into());
    }
    let func = ident(&hs.name);
    let pyfunction = if func.strip_prefix("r#").unwrap_or(&func) == hs.name {
        "#[pyfunction]".to_string()
    } else {
        format!("#[pyfunction(name = {:?})]", hs.name)
    };
    format!(
        "//! Rust port of {id} ({file}:{line}), generated by fast-anything.\n\
         //! Replace the todo!() with a faithful, fast port. TASK.md has the original and real calls.\n\
         //! Check it with:  fast verify {id}\n\n\
         use pyo3::prelude::*;\n\
         {types}\n\
         {structs}\
         {pyfunction}\n\
         {signature}\
         #[allow(unused_variables)]\n\
         fn {func}({params}) -> PyResult<{ret}> {{\n    todo!(\"port {id}\")\n}}\n\n\
         #[pymodule]\n\
         fn {ext}(m: &Bound<'_, PyModule>) -> PyResult<()> {{\n    m.add_function(wrap_pyfunction!({func}, m)?)?;\n    Ok(())\n}}\n",
        id = port.id,
        file = hs.file,
        line = hs.line,
        params = params.join(", "),
        ext = port.ext,
        types = match (hs.params.iter().any(|p| p.splat), hs.params.iter().any(|p| p.kwsplat),) {
            (true, true) => "use pyo3::types::{PyDict, PyTuple};\n",
            (true, false) => "use pyo3::types::PyTuple;\n",
            (false, true) => "use pyo3::types::PyDict;\n",
            (false, false) => "",
        },
        structs = structs.iter().map(|(_, def)| def.as_str()).collect::<String>(),
    )
}

fn cargo_toml(port: &Port, numpy: bool) -> String {
    format!(
        "# Rust port of {id}, generated by fast-anything.\n\
         [package]\nname = \"{ext}\"\nversion = \"0.1.0\"\nedition = \"2024\"\npublish = false\n\n\
         [lib]\nname = \"{ext}\"\ncrate-type = [\"cdylib\"]\n\n\
         [dependencies]\npyo3 = {{ version = \"{PYO3}\", features = [\"extension-module\", \"abi3-py310\"] }}\n{numpy}\n{profile}",
        id = port.id,
        ext = port.ext,
        numpy = if numpy { format!("numpy = \"{NUMPY}\"\n") } else { String::new() },
        profile = backend::RELEASE_PROFILE,
    )
}

/// Render a recorded JSON value the way Python would print it.
fn py_value(v: &Value) -> String {
    match v {
        Value::Null => "None".into(),
        Value::Bool(b) => {
            if *b {
                "True".into()
            } else {
                "False".into()
            }
        }
        Value::Number(n) => n.to_string(),
        Value::String(s) => serde_json::to_string(s).unwrap_or_default(),
        Value::Array(items) => format!("[{}]", items.iter().map(py_value).collect::<Vec<_>>().join(", ")),
        Value::Object(map) => match map.iter().next() {
            Some((tag, Value::Array(items))) if tag == "$tuple" => {
                let inner: Vec<String> = items.iter().map(py_value).collect();
                if inner.len() == 1 { format!("({},)", inner[0]) } else { format!("({})", inner.join(", ")) }
            }
            Some((tag, Value::Array(items))) if tag == "$set" && items.is_empty() => "set()".into(),
            Some((tag, Value::Array(items))) if tag == "$set" => {
                format!("{{{}}}", items.iter().map(py_value).collect::<Vec<_>>().join(", "))
            }
            Some((tag, Value::Array(pairs))) if tag == "$dict" => {
                let inner: Vec<String> = pairs
                    .iter()
                    .filter_map(|p| p.as_array())
                    .filter(|p| p.len() == 2)
                    .map(|p| format!("{}: {}", py_value(&p[0]), py_value(&p[1])))
                    .collect();
                format!("{{{}}}", inner.join(", "))
            }
            Some((tag, Value::String(s))) if tag == "$bytes" => {
                format!("__import__('base64').b64decode({s:?})")
            }
            Some((tag, Value::String(s))) if tag == "$bytearray" => {
                format!("bytearray(__import__('base64').b64decode({s:?}))")
            }
            Some((tag, Value::String(s))) if tag == "$float" => format!("float({s:?})"),
            Some((tag, Value::Array(p))) if tag == "$ndarray" && p.len() == 3 => array_value(
                p[0].as_str().unwrap_or_default(),
                p[1].as_array().map(Vec::as_slice).unwrap_or_default(),
                p[2].as_str().unwrap_or_default(),
            ),
            Some((tag, Value::Array(p))) if tag == "$npscalar" && p.len() == 2 => {
                format!("np.{}({})", dtype_name(p[0].as_str().unwrap_or_default()), py_value(&p[1]))
            }
            Some((tag, Value::Array(parts))) if tag == "$obj" && parts.len() == 3 => {
                let class = parts[1].as_str().unwrap_or_default();
                let fields: Vec<String> = parts[2]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|f| f.as_array().filter(|f| f.len() == 2))
                    .map(|f| format!("{}={}", f[0].as_str().unwrap_or_default(), py_value(&f[1])))
                    .collect();
                format!("{}({})", class.rsplit('.').next().unwrap_or(class), fields.join(", "))
            }
            _ => v.to_string(),
        },
    }
}

fn clip(s: &str, n: usize) -> String {
    if s.chars().count() <= n { s.to_string() } else { format!("{}…", s.chars().take(n - 1).collect::<String>()) }
}

pub fn sample_calls(path: &Path, func: &str, n: usize) -> Vec<String> {
    let Ok(text) = fs::read_to_string(path) else { return vec![] };
    text.lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .take(n)
        .map(|case| {
            let mut args: Vec<String> =
                case["args"].as_array().map(|a| a.iter().map(py_value).collect()).unwrap_or_default();
            if let Some(kw) = case["kwargs"].as_object() {
                args.extend(kw.iter().map(|(k, v)| format!("{k}={}", py_value(v))));
            }
            let outcome = match case.get("raises") {
                Some(e) => format!("raises {}", e.as_str().unwrap_or("an exception")),
                None => py_value(&case["result"]),
            };
            format!("{}  ->  {}", clip(&format!("{func}({})", args.join(", ")), 110), clip(&outcome, 60))
        })
        .collect()
}

pub fn task_md(hs: &Hotspot, helpers: &[Hotspot], port: &Port, crate_dir: &Path, held_out: usize) -> String {
    let fence = "```";
    let samples = sample_calls(&crate_dir.join("recordings.jsonl"), &hs.name, 8).join("\n");
    let mut notes = String::new();
    for w in &hs.warnings {
        notes.push_str(&format!("- Note: {w}.\n"));
    }
    let structs: Vec<String> = record_structs(hs).into_iter().map(|(name, _)| name).collect();
    for (name, fields) in &hs.records {
        let list: Vec<String> =
            fields.iter().map(|f| format!("{}: {}", f.name, f.annotation.as_deref().unwrap_or("?"))).collect();
        notes.push_str(&format!("- Note: `{name}` is a dataclass/NamedTuple in {} ({}).", hs.file, list.join(", ")));
        if structs.contains(name) {
            notes.push_str(&format!(
                " As a parameter it arrives as the Rust struct `{}` in src/lib.rs.",
                struct_name(name)
            ));
        }
        if mentions(hs.returns.as_deref(), name) {
            notes.push_str(&format!(
                " The result must be a `{name}` too: get the class with `py.import(\"{}\")?.getattr(\"{name}\")?` and call it; verify checks the class and every field.",
                hs.module.as_deref().unwrap_or_default()
            ));
        }
        notes.push('\n');
    }
    if lib_rs(hs, port).contains("numpy::") {
        notes.push_str("- Note: NDArray parameters arrive as `numpy::PyReadonlyArrayDyn` (`.as_array()` gives an ndarray view, `.as_slice()` a slice when contiguous); return arrays as `Py<numpy::PyArrayDyn<T>>`, e.g. `numpy::ndarray::Array::from(vec).into_dyn().into_pyarray(py).unbind()` with `use numpy::IntoPyArray`. verify compares shape, dtype and values.\n");
    }
    let known = |a: &str| structs.iter().any(|name| name == a).then(|| struct_name(a));
    for p in hs.params.iter().filter(|p| p.splat || p.kwsplat) {
        notes.push_str(&format!(
            "- Note: `{}{}` arrives as {}.\n",
            if p.splat { "*" } else { "**" },
            p.name,
            if p.splat {
                "a `PyTuple` of the extra positional arguments"
            } else {
                "an `Option<&Bound<PyDict>>`: None when no keyword argument was passed"
            },
        ));
    }
    for p in hs.params.iter().filter(|p| !p.splat && !p.kwsplat) {
        let ty = param_rust_type(p, &known);
        if let Some(d) = p.default.as_deref().filter(|d| rust_default(d, &ty).is_none()) {
            notes.push_str(&format!(
                "- Note: `{}` defaults to `{d}` in Python; the Rust signature takes `None` for it, use that default then.\n",
                p.name
            ));
        }
    }
    format!(
        "# Port `{id}` to Rust\n\n\
You're in a Rust crate fast-anything generated for this: `{dir}`.\n\
Write `{func}` in `src/lib.rs` so it behaves **exactly** like the Python below, and runs fast.\n\
Only edit files in this folder. Don't touch the Python project.\n\n\
## The original ({file}:{line})\n\n{fence}python\n{source}\n{fence}\n\n\
{helpers}## Real calls\n\n\
fast-anything recorded {recorded} real calls (out of {seen} while the app ran). A few:\n\n{fence}\n{samples}\n{fence}\n\n{held}\
## Rules\n\n\
- Same result for every input, edge cases included: empty input, zero, negatives, NaN and infinity, non-ASCII text, very long input. verify tests these too.\n\
- Python `str` indexes by Unicode code point: use `.chars()` (or bytes only after checking `is_ascii()`).\n\
- Python ints don't overflow. `i64` is fine unless the recorded values are bigger.\n\
- Floats must match within 1e-9 of their size (or of the largest value in the same list), and zeros keep their sign: -0.0 is not 0.0. Keep the same order of float operations.\n\
- `.sum()` of an empty float iterator is -0.0 in Rust: start float sums with `fold(0.0, |a, x| a + x)`.\n\
- `str.split()` splits on everything `str.isspace()` accepts, which is four characters more than Rust's `split_whitespace`: `\\x1c`-`\\x1f` are whitespace in Python and not in Rust. Where the original splits, split on `c.is_whitespace() || ('\\x1c'..='\\x1f').contains(&c)`.\n\
- `round(x, n)` rounds the exact binary value with ties to even (`0.3125` rounds to `0.312`, not `0.313`), while `(x * 1000.0).round()` breaks ties away from zero: use `round_ties_even()` on the scaled value, or format with `:.n` and parse it back.\n\
- Where Python raises, raise too (`PyValueError::new_err(...)`, `PyKeyError`, ...).\n\
- Make it fast: no needless allocation or cloning, borrow inputs, `with_capacity`, fast paths for common cases.\n\
- std only, unless a crate clearly pays off. Keep the function and module names as they are.\n\
{notes}\n\
## Check\n\n\
Run `cargo check` here. Then fast-anything builds the crate in release mode and replays all {total} recorded calls against it\n\
(`fast verify {id}`).\n",
        id = port.id,
        dir = crate_dir.display(),
        func = hs.name,
        file = hs.file,
        line = hs.line,
        source = hs.source,
        recorded = port.recorded.saturating_sub(held_out),
        held = backend::held_out_note(held_out),
        total = port.recorded,
        seen = crate::util::thousands(port.calls_seen),
        helpers = helpers_md(hs, helpers),
    )
}

/// Create the crate (never overwriting a src/lib.rs that's already there) and its TASK.md.
pub fn scaffold(ctx: &Ctx, hs: &Hotspot, helpers: &[Hotspot], port: &Port) -> Result<String> {
    let dir = ctx.crate_dir(port);
    fs::create_dir_all(dir.join("src"))?;
    fs::create_dir_all(dir.join(".cargo"))?;
    fs::write(dir.join("Cargo.toml"), cargo_toml(port, lib_rs(hs, port).contains("numpy::")))?;
    fs::write(dir.join(".cargo/config.toml"), backend::CARGO_CONFIG)?;
    let lib = dir.join("src/lib.rs");
    if !lib.exists() {
        fs::write(&lib, lib_rs(hs, port))?;
    }
    let task = task_md(hs, helpers, port, &dir, ctx.held_out(port));
    fs::write(dir.join("TASK.md"), &task)?;
    Ok(task)
}

/// TASK.md section listing the same-file functions the target calls, to port alongside it.
pub fn helpers_md(hs: &Hotspot, helpers: &[Hotspot]) -> String {
    if hs.calls.is_empty() {
        return String::new();
    }
    let mut out = "## Helpers it calls\n\nPort these as private Rust functions in the same crate (they stay in Python for everyone else).\n\n".to_string();
    for name in &hs.calls {
        match helpers.iter().find(|h| &h.name == name) {
            Some(h) => out.push_str(&format!("```python\n{}\n```\n\n", h.source)),
            None => out.push_str(&format!("- `{name}`: read it in {}\n", hs.file)),
        }
    }
    out
}

// ------------------------------------------------------------------ verify

pub fn verify(ctx: &Ctx, port: &Port) -> Result<Verify> {
    let python = ctx.runtime()?;
    let replay = backend::replay(ctx, port)?;
    let out = replay.out;
    let job = json!({
        "base": ctx.base_dir(), "libdir": ctx.lib_dir(), "ext": port.ext, "module": port.module,
        "module_file": ctx.root.join(&port.file),
        "func": port.func, "owner": port.owner, "cases": replay.cases, "held_out": replay.held_out, "out": out, "budget": 0.5,
    });
    helper(ctx, python, "verify", job, &[])?;
    let mut v: Verify = serde_json::from_str(&fs::read_to_string(&out)?).context("reading verify results")?;
    v.built = true;
    Ok(v)
}

// ------------------------------------------------------------------ the shim

/// Lines appended to the module (between markers) that swap in the Rust function.
pub fn shim(port: &Port, lib_rel: &str) -> String {
    let f = &port.func;
    [
        "# Uses the verified Rust port. FAST_ANYTHING_DISABLE=1 runs the Python above instead.",
        &format!("# Undo with:  fast disable {}", port.id),
        "def _fast_anything_load():",
        "    import os, sys",
        "    if os.environ.get(\"FAST_ANYTHING_DISABLE\"):",
        "        return None",
        &format!("    lib = os.path.normpath(os.path.join(os.path.dirname(os.path.abspath(__file__)), \"{lib_rel}\"))"),
        "    if lib not in sys.path:",
        "        sys.path.append(lib)",
        "    try:",
        &format!("        from {} import {f}", port.ext),
        "    except ImportError:",
        "        return None",
        &format!("    return {f}"),
        &match port.owner.as_deref() {
            Some(cls) => format!("{cls}.{f} = staticmethod(_fast_anything_load() or {cls}.{f})"),
            None => format!("{f} = _fast_anything_load() or {f}"),
        },
        "del _fast_anything_load",
    ]
    .join("\n")
}

pub fn strip_shim(text: &str, id: &str) -> String {
    backend::strip_marked(text, "#", id)
}

pub fn add_shim(text: &str, port: &Port, lib_rel: &str) -> String {
    if port.module == "__main__" {
        // before the if __name__ == "__main__" block, so the app's main code sees the Rust version
        backend::insert_marked(text, "#", &port.id, &shim(port, lib_rel), main_guard)
    } else {
        backend::append_marked(text, "#", &port.id, &shim(port, lib_rel))
    }
}

pub fn enable(ctx: &Ctx, port: &Port) -> Result<()> {
    let file = ctx.root.join(&port.file);
    let text = fs::read_to_string(&file).with_context(|| format!("reading {}", port.file))?;
    let from = file.parent().context("module has no folder")?;
    let lib_rel = forward_slashes(&relative(from, &ctx.lib_dir()));
    fs::write(&file, add_shim(&text, port, &lib_rel)).with_context(|| format!("writing {}", port.file))
}

pub fn disable(ctx: &Ctx, port: &Port) -> Result<()> {
    let file = ctx.root.join(&port.file);
    let text = fs::read_to_string(&file).with_context(|| format!("reading {}", port.file))?;
    fs::write(&file, strip_shim(&text, &port.id)).with_context(|| format!("writing {}", port.file))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn py_launcher_version_selectors_split_and_strip_for_bench() {
        let argv = |s: &str| s.split_whitespace().map(String::from).collect::<Vec<_>>();
        for (prog, raw, want_sel, want_rest) in [
            ("py", "-3 app.py", Some("-3"), vec!["app.py"]),
            ("py", "-3.13 app.py arg1", Some("-3.13"), vec!["app.py", "arg1"]),
            ("py", "-3.13.1 app.py", Some("-3.13.1"), vec!["app.py"]),
            ("py", "-3t app.py", Some("-3t"), vec!["app.py"]),
            ("py", "-3.13t-64 app.py", Some("-3.13t-64"), vec!["app.py"]),
            ("py", "-V:3.13 -u app.py", Some("-V:3.13"), vec!["-u", "app.py"]),
            ("py", "--version:3.13 app.py", Some("--version:3.13"), vec!["app.py"]),
            ("py", "-V: app.py", Some("-V:"), vec!["app.py"]),
            ("py", "--version: app.py", Some("--version:"), vec!["app.py"]),
            ("py", "-3.13-64 app.py", Some("-3.13-64"), vec!["app.py"]),
            ("C:\\Windows\\py.exe", "-V:PythonCore/3.13 app.py", Some("-V:PythonCore/3.13"), vec!["app.py"]),
            ("py", "app.py", None, vec!["app.py"]),
            ("py", "-u app.py", None, vec!["-u", "app.py"]),
            ("py", "-0 app.py", None, vec!["-0", "app.py"]),
            ("py", "-1 app.py", None, vec!["-1", "app.py"]),
            ("py", "-10 app.py", None, vec!["-10", "app.py"]),
            ("py", "-V app.py", None, vec!["-V", "app.py"]),
            ("py", "--VERSION:3.13 app.py", None, vec!["--VERSION:3.13", "app.py"]),
            ("python", "-3 app.py", None, vec!["-3", "app.py"]),
            ("python", "app.py", None, vec!["app.py"]),
            ("python3", "-V:3.13 app.py", None, vec!["-V:3.13", "app.py"]),
        ] {
            let args = argv(raw);
            let (sel, rest) = split_py_launcher_selector(prog, &args);
            assert_eq!(sel, want_sel, "{prog} {raw}");
            assert_eq!(rest, want_rest.as_slice(), "{prog} {raw}");
        }

        // Verify bench_command strips the selector on Windows and leaves non-Windows untouched.
        let dir = std::env::temp_dir().join(format!("fa-py-bench-cmd-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let mut ctx = Ctx::open(&dir).unwrap();
        ctx.state.runtime = Some("C:\\Python313\\python.exe".into());
        for (cmd, win_want, non_win_want) in [
            (argv("py -3 app.py"), argv("app.py"), argv("-3 app.py")),
            (argv("py -3.13 app.py --flag"), argv("app.py --flag"), argv("-3.13 app.py --flag")),
            (argv("py -V:3.13 -u app.py"), argv("-u app.py"), argv("-V:3.13 -u app.py")),
            (argv("py app.py"), argv("app.py"), argv("app.py")),
            (argv("python app.py"), argv("app.py"), argv("app.py")),
        ] {
            ctx.state.command = cmd.clone();
            let (exe, got) = crate::backend::Lang::Python.bench_command(&ctx).unwrap();
            assert_eq!(exe, "C:\\Python313\\python.exe");
            let want = if cfg!(windows) { win_want } else { non_win_want };
            assert_eq!(got, want, "{cmd:?}");
            // Verify profile and record pass the exact same stripped args to runner.py (no selector after --).
            for mode in ["profile", "record"] {
                let helper_cmd = helper_command(
                    &ctx,
                    "C:\\Python313\\python.exe",
                    Path::new("runner.py"),
                    mode,
                    Path::new("job.json"),
                    &cmd[1..],
                );
                let passed: Vec<String> = helper_cmd
                    .get_args()
                    .skip_while(|a| *a != "--")
                    .skip(1)
                    .map(|a| a.to_string_lossy().into_owned())
                    .collect();
                assert_eq!(passed, want, "{mode} runner args for {cmd:?}");
            }
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn py_launcher_scan_and_bench_work_with_version_selectors() {
        if !cfg!(windows) || !Command::new("py").arg("--version").output().is_ok_and(|o| o.status.success()) {
            eprintln!("no Windows py launcher on PATH, skipping");
            return;
        }
        let ver_out = Command::new("py")
            .args(["-c", "import sys; print(f'{sys.version_info[0]}.{sys.version_info[1]}')"])
            .output()
            .unwrap();
        assert!(ver_out.status.success());
        let xy = String::from_utf8_lossy(&ver_out.stdout).trim().to_string();
        let dir = std::env::temp_dir().join(format!("fa-py-launcher-e2e-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("work.py"), "def crunch(n: int) -> int:\n    return sum(i * i for i in range(n))\n")
            .unwrap();
        fs::write(
            dir.join("app.py"),
            "import sys\nfrom work import crunch\nif __name__ == '__main__':\n\
             \x20   for bad in ('-3', '-V:', '--version:'):\n\
             \x20       assert not any(a.startswith(bad) for a in sys.orig_argv), sys.orig_argv\n\
             \x20   print(sum(crunch(500) for _ in range(50)))\n",
        )
        .unwrap();
        // Verify resolve forwards the selector to py.exe (a nonexistent version must fail instead of falling back).
        assert!(
            resolve("py", &[String::from("-V:fast-anything-nonexistent/3.99"), String::from("app.py")], &dir).is_err(),
            "nonexistent py launcher selector must fail resolve"
        );
        for cmd in [
            vec!["py".into(), "-3".into(), "app.py".into()],
            vec!["py".into(), format!("-{xy}"), "app.py".into()],
            vec!["py".into(), format!("-V:{xy}"), "app.py".into()],
            vec!["py".into(), "app.py".into()],
            vec!["python".into(), "app.py".into()],
        ] {
            crate::pipeline::scan(&dir, cmd.clone(), None).unwrap_or_else(|e| panic!("scan {cmd:?} failed: {e:#}"));
            let ctx = Ctx::open(&dir).unwrap();
            let (_, bench_args) = crate::backend::Lang::Python.bench_command(&ctx).unwrap();
            assert_eq!(bench_args, ["app.py"], "bench args for {cmd:?}");
            let ported = crate::pipeline::port(&dir, Some("work.crunch"), 10)
                .unwrap_or_else(|e| panic!("port {cmd:?} failed: {e:#}"));
            assert_eq!(ported.calls_seen, 50, "recorded calls for {cmd:?}");
            crate::pipeline::enable(&dir, Some("work.crunch"), true)
                .unwrap_or_else(|e| panic!("enable {cmd:?} failed: {e:#}"));
            crate::pipeline::bench(&dir, 1).unwrap_or_else(|e| panic!("bench {cmd:?} failed: {e:#}"));
            crate::pipeline::disable(&dir, Some("work.crunch"))
                .unwrap_or_else(|e| panic!("disable {cmd:?} failed: {e:#}"));
        }
        let _ = fs::remove_dir_all(&dir);
    }

    fn port() -> Port {
        Port {
            id: "fuzzy.levenshtein".into(),
            file: "fuzzy.py".into(),
            module: "fuzzy".into(),
            func: "levenshtein".into(),
            ext: "fa_fuzzy_levenshtein".into(),
            crate_dir: ".fast/ports/fuzzy.levenshtein".into(),
            recorded: 3,
            calls_seen: 10,
            verify: None,
            enabled: false,
            lang: crate::backend::Lang::Python,
            owner: None,
            line: 1,
            sources: vec![],
        }
    }

    #[test]
    fn shim_round_trips() {
        for original in ["def f():\n    return 1\n", "def f():\r\n    return 1\r\n", "x = 1"] {
            let on = add_shim(original, &port(), ".fast/lib");
            assert!(on.contains("from fa_fuzzy_levenshtein import levenshtein"));
            assert_eq!(add_shim(&on, &port(), ".fast/lib"), on, "enabling twice changes nothing");
            let off = strip_shim(&on, "fuzzy.levenshtein");
            assert_eq!(off.trim_end(), original.trim_end());
            if original.ends_with('\n') {
                assert_eq!(off, original);
            }
        }
    }

    #[test]
    fn shim_for_a_static_method() {
        let port = Port { owner: Some("Text".into()), ..port() };
        let on = add_shim("class Text:\n    pass\n", &port, ".fast/lib");
        assert!(on.contains("Text.levenshtein = staticmethod(_fast_anything_load() or Text.levenshtein)"), "{on}");
        assert_eq!(strip_shim(&on, "fuzzy.levenshtein"), "class Text:\n    pass\n");
    }

    #[test]
    fn duration_stops_an_app_that_runs_until_closed() {
        let Some(python) = ["python3", "python"]
            .into_iter()
            .find(|p| Command::new(p).arg("--version").output().is_ok_and(|o| o.status.success()))
        else {
            eprintln!("no python on PATH, skipping");
            return;
        };
        let tmp = std::env::temp_dir();
        // macOS's temp folder is behind a symlink; the profile has the real paths
        let tmp = if cfg!(windows) { tmp } else { tmp.canonicalize().unwrap() };
        let dir = tmp.join(format!("fa-py-duration-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        // a server's shape: some work, then a long blocking wait
        let app = "import time\n\ndef work(n):\n    return sum(i * i for i in range(n))\n\nif __name__ == '__main__':\n    while True:\n        work(20000)\n        time.sleep(0.05)\n        if work(1) > 0:\n            time.sleep(3600)\n";
        fs::write(dir.join("app.py"), app.replace("work(1) > 0", "time.time() < 0")).unwrap();
        fs::write(dir.join("slow.py"), app).unwrap();
        let ctx = Ctx::open(&dir).unwrap();
        let started = std::time::Instant::now();
        let looping = profile(&ctx, python, &["app.py".into()], Some(1.0), false);
        let blocked = profile(&ctx, python, &["slow.py".into()], Some(1.0), false);
        let took = started.elapsed().as_secs_f64();
        let _ = fs::remove_dir_all(&dir);
        for p in [looping.unwrap(), blocked.unwrap()] {
            assert!(p.functions.iter().any(|f| f.name == "work"), "{:?}", p.functions);
            assert!((0.9..5.0).contains(&p.wall), "{}", p.wall);
        }
        assert!(took < 12.0, "{took}");
    }

    #[test]
    fn reading_the_environment_or_argv_blocks() {
        let Some(python) = ["python3", "python"]
            .into_iter()
            .find(|p| Command::new(p).arg("--version").output().is_ok_and(|o| o.status.success()))
        else {
            eprintln!("no python on PATH, skipping");
            return;
        };
        let dir = std::env::temp_dir().join(format!("fa-environ-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("runner.py"), RUNNER).unwrap();
        fs::write(
            dir.join("work.py"),
            "import json\nimport os\nimport sys\n\n\
             def subscript(x):\n    return x * int(os.environ['SCALE'])\n\n\
             def chained(x):\n    return os.environ['PATHS'].split(':') + [x]\n\n\
             def member(x):\n    return x if 'CI' in os.environ else -x\n\n\
             def argv(x):\n    return len(sys.argv[1]) + x\n\n\
             def getenv(x):\n    return x * int(os.environ.get('SCALE', 1))\n\n\
             def constants(x):\n    return x + len(os.sep) + sys.maxsize\n\n\
             def keys(x):\n    return [k for k in os.environb] + [x]\n\n\
             def orig(x):\n    return sys.orig_argv[0] + x\n\n\
             def load():\n    return json.load(sys.stdin)\n\n\
             def write(x):\n    sys.stdout.write(x)\n",
        )
        .unwrap();
        let check = "import runpy, sys, os\n\
                     d = sys.argv[1]\n\
                     describe = runpy.run_path(os.path.join(d, 'runner.py'))['describe']\n\
                     f = os.path.join(d, 'work.py')\n\
                     want = {5: ('subscript', ['does I/O: os.environ']), 8: ('chained', ['does I/O: os.environ']),\n\
                             11: ('member', ['does I/O: os.environ']), 14: ('argv', ['does I/O: sys.argv']),\n\
                             17: ('getenv', ['does I/O: os.environ.get']), 20: ('constants', []),\n\
                             23: ('keys', ['does I/O: os.environb']), 26: ('orig', ['does I/O: sys.orig_argv']),\n\
                             29: ('load', ['does I/O: sys.stdin']), 32: ('write', ['does I/O: sys.stdout.write'])}\n\
                     for line, (name, blockers) in want.items():\n\
                     \x20   got = describe(f, line, name, None, d)['blockers']\n\
                     \x20   assert got == blockers, (name, got)\n";
        let out = Command::new(python).args(["-I", "-c", check]).arg(&dir).output().unwrap();
        let _ = fs::remove_dir_all(&dir);
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    }

    #[test]
    fn class_methods_that_dont_use_cls_are_portable() {
        let Some(python) = ["python3", "python"]
            .into_iter()
            .find(|p| Command::new(p).arg("--version").output().is_ok_and(|o| o.status.success()))
        else {
            eprintln!("no python on PATH, skipping");
            return;
        };
        let dir = std::env::temp_dir().join(format!("fa-classmethod-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("runner.py"), RUNNER).unwrap();
        fs::write(
            dir.join("text.py"),
            "class Text:\n    LIMIT = 3\n\n    @classmethod\n    def lev(cls, a: str, b: str = 'x') -> int:\n        return len(a) + len(b)\n\n    @classmethod\n    def capped(cls, a: str) -> int:\n        return min(len(a), cls.LIMIT)\n",
        )
        .unwrap();
        let check = "import runpy, sys, os\n\
                     d = sys.argv[1]\n\
                     describe = runpy.run_path(os.path.join(d, 'runner.py'))['describe']\n\
                     f = os.path.join(d, 'text.py')\n\
                     info = describe(f, 5, 'lev', None, d)\n\
                     assert info['owner'] == 'Text' and info['blockers'] == [], info\n\
                     assert [(p['name'], p['default']) for p in info['params']] == [('a', None), ('b', \"'x'\")], info['params']\n\
                     info = describe(f, 9, 'capped', None, d)\n\
                     assert info['blockers'] == ['classmethod that uses cls (one that doesn\\'t can move)'], info\n";
        let out = Command::new(python).args(["-I", "-c", check]).arg(&dir).output().unwrap();
        let _ = fs::remove_dir_all(&dir);
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    }

    #[test]
    fn star_args_and_kwargs_are_parameters() {
        let Some(python) = ["python3", "python"]
            .into_iter()
            .find(|p| Command::new(p).arg("--version").output().is_ok_and(|o| o.status.success()))
        else {
            eprintln!("no python on PATH, skipping");
            return;
        };
        let dir = std::env::temp_dir().join(format!("fa-varargs-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("runner.py"), RUNNER).unwrap();
        fs::write(
            dir.join("v.py"),
            "def both(a: int, *args: int, scale: int = 2, **kw: int) -> int:\n    return a\n\n\
             def only_kw(a: int, **kw) -> int:\n    return a\n\n\
             def bare(a: int, *, b: int = 1) -> int:\n    return a\n\n\
             class C:\n    @classmethod\n    def make(cls, *args: int) -> int:\n        return len(args)\n",
        )
        .unwrap();
        let check = "import runpy, sys, os\n\
                     d = sys.argv[1]\n\
                     describe = runpy.run_path(os.path.join(d, 'runner.py'))['describe']\n\
                     f = os.path.join(d, 'v.py')\n\
                     def shape(line, name):\n    \
                         info = describe(f, line, name, None, d)\n    \
                         assert info['blockers'] == [], info\n    \
                         assert not any('missing type hints' in w for w in info['warnings']), info['warnings']\n    \
                         return [(p['name'], bool(p.get('splat')), bool(p.get('kwsplat')), bool(p.get('kwonly'))) for p in info['params']]\n\
                     assert shape(1, 'both') == [('a', False, False, False), ('args', True, False, False), ('scale', False, False, True), ('kw', False, True, False)]\n\
                     assert shape(4, 'only_kw') == [('a', False, False, False), ('kw', False, True, False)]\n\
                     assert shape(7, 'bare') == [('a', False, False, False), ('b', False, False, True)]\n\
                     assert shape(11, 'make') == [('args', True, False, False)]\n";
        let out = Command::new(python).args(["-I", "-c", check]).arg(&dir).output().unwrap();
        let _ = fs::remove_dir_all(&dir);
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    }

    #[test]
    fn static_methods_are_portable() {
        let Some(python) = ["python3", "python"]
            .into_iter()
            .find(|p| Command::new(p).arg("--version").output().is_ok_and(|o| o.status.success()))
        else {
            eprintln!("no python on PATH, skipping");
            return;
        };
        let dir = std::env::temp_dir().join(format!("fa-static-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("runner.py"), RUNNER).unwrap();
        fs::write(
            dir.join("text.py"),
            "class Text:\n    @staticmethod\n    def lev(a: str, b: str) -> int:\n        return 0\n\n    def size(self) -> int:\n        return 0\n",
        )
        .unwrap();
        let check = "import runpy, sys, os\n\
                     d = sys.argv[1]\n\
                     describe = runpy.run_path(os.path.join(d, 'runner.py'))['describe']\n\
                     f = os.path.join(d, 'text.py')\n\
                     info = describe(f, 3, 'lev', None, d)\n\
                     assert info['owner'] == 'Text' and info['blockers'] == [], info\n\
                     info = describe(f, 6, 'size', None, d)\n\
                     assert info['owner'] is None and info['blockers'], info\n";
        let out = Command::new(python).args(["-I", "-c", check]).arg(&dir).output().unwrap();
        let _ = fs::remove_dir_all(&dir);
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    }

    /// Calls reached through an import: `sp.run` after `import subprocess as sp`, `system` after
    /// `from os import system`. Each case says what `describe` must block, and what it must leave alone
    /// (shadowed names, imports in another function, pure calls, the checks that worked without imports).
    const IMPORT_CASES: &str = r#"import ast, os, runpy, sys
runner, d = sys.argv[1], sys.argv[2]
describe = runpy.run_path(runner)["describe"]
CASES = [
    # (name, source, function, expected blockers)
    ("alias", "import subprocess as sp\ndef f(x):\n    sp.run(['true'])\n    return x\n", "f", ["does I/O: subprocess.run"]),
    ("from", "from os import system\ndef f(x):\n    system('true')\n    return x\n", "f", ["does I/O: os.system"]),
    ("path", "from pathlib import Path\ndef f(x, p):\n    Path(p).write_text(str(x))\n    return x\n", "f", ["does I/O: pathlib.Path"]),
    ("random", "from random import random\ndef f(x):\n    return x + random()\n", "f", ["not deterministic: random.random"]),
    ("local import", "def f(x):\n    from time import sleep\n    sleep(0)\n    return x\n", "f", ["not deterministic: time.sleep"]),
    ("gzip open (regression)", "from gzip import open\ndef f(p):\n    return open(p).read()\n", "f", ["does I/O: open"]),
    ("rich print (regression)", "from rich import print\ndef f(x):\n    print(x)\n    return x\n", "f", ["does I/O: print"]),
    ("builtins alias", "import builtins as b\ndef f(p):\n    return b.open(p)\n", "f", ["does I/O: open"]),
    ("numpy random (regression)", "from numpy import random\ndef f():\n    return random.random()\n", "f", ["not deterministic: random.random"]),
    ("local leak FP", "def other():\n    import random as r\n    return r.random()\n\ndef pure(r):\n    return r.get('k')\n", "pure", []),
    ("local overwrite FN", "import random as r\ndef impure():\n    return r.random()\ndef other():\n    import math as r\n    return r.sqrt(4)\n", "impure", ["not deterministic: random.random"]),
    ("local overwrite FP", "import math as m\ndef pure(x):\n    return m.sqrt(x)\ndef other():\n    import random as m\n    return m.random()\n", "pure", []),
    ("main leak FP", "def parse(p):\n    return p.split('/')\n\nif __name__ == '__main__':\n    import pathlib as p\n    p.Path('x').write_text('hi')\n", "parse", []),
    ("param shadow", "from os import path\ndef f(path):\n    return path.strip()\n", "f", []),
    ("local assign shadow", "from os import system\ndef f(x):\n    system = lambda v: v + 1\n    return system(x)\n", "f", []),
    ("nested def shadow", "from os import system\ndef f(x):\n    def system(y):\n        return y + 1\n    return system(x)\n", "f", []),
    ("class shadow", "from pathlib import Path\nclass Path:\n    pass\ndef f(x):\n    return Path(x)\n", "f", []),
    ("local import beats top", "def run(x):\n    return x + 1\ndef danger(cmd):\n    from subprocess import run\n    run(cmd)\n    return 0\n", "danger", ["does I/O: subprocess.run"]),
    ("top beats module import", "from subprocess import run\ndef run(x):\n    return x + 1\ndef f(x):\n    return run(x)\n", "f", []),
    ("try/except both", "try:\n    import subprocess as sp\nexcept ImportError:\n    import my_stub as sp\ndef f(x):\n    sp.run(['true'])\n    return x\n", "f", ["does I/O: subprocess.run"]),
    ("relative shadows", "import random as helper\ndef f():\n    from . import helper\n    return helper.compute()\n", "f", []),
    ("urlparse pure", "from urllib.parse import urlparse\ndef f(u):\n    return urlparse(u).netloc\n", "f", []),
    ("timedelta pure", "from datetime import date, timedelta\ndef f(y):\n    return date(y, 1, 1) + timedelta(days=1)\n", "f", []),
    ("datetime.now nondet", "from datetime import datetime\ndef f():\n    return datetime.now()\n", "f", ["not deterministic: datetime.now"]),
    ("os.path.join pure", "from os.path import join\ndef f(a, b):\n    return join(a, b)\n", "f", []),
    ("os.path.exists io", "from os.path import exists\ndef f(p):\n    return exists(p)\n", "f", ["does I/O: os.path.exists"]),
    ("StringIO pure", "from io import StringIO\ndef f(s):\n    return StringIO(s).read()\n", "f", []),
    ("math pure", "from math import sqrt\ndef f(x):\n    return sqrt(x)\n", "f", []),
    ("future", "from __future__ import annotations\ndef f(x: int) -> int:\n    return x\n", "f", []),
    ("dotted alias", "import os.path as osp\ndef f(p):\n    return osp.getsize(p)\n", "f", ["does I/O: os.path.getsize"]),
    ("plain dotted import", "import os.path\ndef f(p):\n    return os.path.getsize(p)\n", "f", ["does I/O: os.path.getsize"]),
    ("pl alias is pathlib", "import pathlib as pl\ndef f(p, x):\n    pl.Path(p).write_text(str(x))\n    return x\n", "f", ["does I/O: pathlib.Path"]),
    ("numpy random alias", "from numpy import random as rng\ndef f():\n    return rng.random()\n", "f", ["not deterministic: numpy.random.random"]),
    ("comprehension target", "import pathlib as p\ndef f(items):\n    xs = [p.strip() for p in items]\n    p.Path('o').write_text('x')\n    return xs\n", "f", ["does I/O: pathlib.Path"]),
    ("nested def binding", "from os import system\ndef f(x):\n    def inner():\n        system = 1\n    return system(x)\n", "f", ["does I/O: os.system"]),
    ("nested def import", "import random as r\ndef f():\n    def inner():\n        import math as r\n    return r.random()\n", "f", ["not deterministic: random.random"]),
    ("nested import stays inside", "import math as m\ndef f(x):\n    def inner():\n        import subprocess as m\n    return m.sqrt(x)\n", "f", []),
    ("lambda param", "from os import path\ndef f(items):\n    return sorted(items, key=lambda path: path.lower())\n", "f", []),
    ("nested def param", "from os import path\ndef f(items):\n    def norm(path):\n        return path.strip()\n    return [norm(i) for i in items]\n", "f", []),
    ("main guard import counts", "def f(x):\n    return p.Path(x).read_text()\nif __name__ == '__main__':\n    import pathlib as p\n    f('x')\n", "f", ["does I/O: pathlib.Path"]),
    ("polyfill def", "try:\n    from subprocess import run\nexcept ImportError:\n    def run(cmd):\n        return None\ndef f(cmd):\n    run(cmd)\n    return 0\n", "f", ["does I/O: subprocess.run"]),
    ("import after def", "def run(x):\n    return x + 1\nfrom subprocess import run\ndef f(x):\n    return run(x)\n", "f", ["does I/O: subprocess.run"]),
    ("module reassign", "from os import path\npath = {'a': 1}\ndef f(k):\n    return path.get(k)\n", "f", []),
    ("module relative after", "import random as helper\nfrom . import helper\ndef f():\n    return helper.compute()\n", "f", []),
    ("match capture", "from os import path\ndef f(x):\n    match x:\n        case str() as path:\n            return path.strip()\n    return x\n", "f", []),
    ("builtins param", "def f(builtins, x):\n    return builtins.open(x)\n", "f", []),
    ("plain builtins import", "import builtins\ndef f(x):\n    return builtins.open(x)\n", "f", ["does I/O: open"]),
    ("fromisoformat pure", "from datetime import date\ndef f(s):\n    return date.fromisoformat(s)\n", "f", []),
    ("datetime alias now", "from datetime import datetime as dt\ndef f():\n    return dt.now()\n", "f", ["not deterministic: datetime.datetime.now"]),
    ("uuid5 pure", "from uuid import uuid5, NAMESPACE_DNS\ndef f(s):\n    return uuid5(NAMESPACE_DNS, s)\n", "f", []),
    ("class method scope", "import subprocess as sp\nclass C:\n    sp = 1\n    @staticmethod\n    def f(x):\n        sp.run(['true'])\n        return x\n", "f", ["does I/O: subprocess.run"]),
    ("np.random", "import numpy as np\ndef f(n):\n    return np.random.rand(n)\n", "f", ["not deterministic: numpy.random.rand"]),
    ("local import then reassign", "def f(k):\n    from os import path\n    path = {'a': 1}\n    return path.get(k)\n", "f", []),
    ("two local imports", "def f(x):\n    import subprocess as m\n    import math as m\n    return m.sqrt(x)\n", "f", []),
    ("local import then relative", "def f():\n    import random as helper\n    from . import helper\n    return helper.compute()\n", "f", []),
    ("param then later import", "def f(p):\n    s = p.strip()\n    import pathlib as p\n    return p.PurePath(s)\n", "f", []),
    ("comprehension first iterable", "from pathlib import Path\ndef f():\n    return [Path.name for Path in Path('.').iterdir()]\n", "f", ["does I/O: pathlib.Path"]),
    ("nested default", "import random as r\ndef f():\n    def inner(r=r.random()):\n        return r\n    return inner()\n", "f", ["not deterministic: random.random"]),
    ("nested decorator", "import random as r\nfrom functools import lru_cache\ndef f():\n    @lru_cache(maxsize=r.randint(1, 9))\n    def g(r):\n        return r\n    return g(1)\n", "f", ["not deterministic: random.randint"]),
    ("own default", "from os import getcwd\ndef f(getcwd=getcwd()):\n    return getcwd\n", "f", ["does I/O: os.getcwd"]),
    ("class body is no scope for methods", "import subprocess as sp\ndef f(x):\n    class C:\n        sp = 1\n        def m(self):\n            sp.run(['true'])\n    C().m()\n    return x\n", "f", ["does I/O: subprocess.run"]),
    ("class import stays in class", "import math as m\ndef f(x):\n    class C:\n        import subprocess as m\n        def g(self):\n            return m.sqrt(x)\n    return C().g()\n", "f", []),
    ("bare annotation", "from pathlib import Path\nPath: object\ndef f(p):\n    Path(p).write_text('hi')\n", "f", ["does I/O: pathlib.Path"]),
    ("module for target", "import subprocess as sp\nfor sp in []:\n    pass\ndef f():\n    sp.run(['true'])\n", "f", ["does I/O: subprocess.run"]),
    ("rebound module name", "import time\nFLAG = True\nif FLAG:\n    time = lambda x: x + 1\ndef f(x):\n    return time(x)\n", "f", []),
    ("if-branch local binding", "from os import path\ndef f(x):\n    if x:\n        path = x\n    return path.strip()\n", "f", []),
    ("rebind from own value", "def f():\n    import subprocess as sp\n    sp = sp.run(['true'])\n    return sp\n", "f", ["does I/O: subprocess.run"]),
    ("with target from own call", "def f():\n    from pathlib import Path\n    with Path('x').open() as Path:\n        pass\n", "f", ["does I/O: pathlib.Path"]),
    ("class in class", "import subprocess as sp\ndef f():\n    class C:\n        sp = 1\n        class D:\n            y = sp.run(['true'])\n    return C\n", "f", ["does I/O: subprocess.run"]),
    ("recursion limit query", "import sys\ndef f(x):\n    return min(x, sys.getrecursionlimit())\n", "f", []),
    ("recursion limit change", "import sys\ndef f(x):\n    sys.setrecursionlimit(5000)\n    return x\n", "f", ["changes interpreter state: sys.setrecursionlimit"]),
    ("recursion limit imported", "from sys import setrecursionlimit\ndef f(x):\n    setrecursionlimit(5000)\n    return x\n", "f", ["changes interpreter state: sys.setrecursionlimit"]),
    ("direct os.path.join pure", "import os\ndef f(a, b):\n    return os.path.join(a, b)\n", "f", []),
    ("direct timedelta pure", "import datetime\ndef f(n):\n    return datetime.timedelta(seconds=n)\n", "f", []),
    ("direct urllib.parse.quote pure", "import urllib.parse\ndef f(s):\n    return urllib.parse.quote(s)\n", "f", []),
    ("direct StringIO pure", "import io\ndef f(s):\n    return io.StringIO(s).getvalue()\n", "f", []),
    ("direct PurePosixPath pure", "import pathlib\ndef f(a, b):\n    return str(pathlib.PurePosixPath(a, b))\n", "f", []),
    ("direct uuid5 pure", "import uuid\ndef f(s):\n    return str(uuid.uuid5(uuid.NAMESPACE_DNS, s))\n", "f", []),
    ("direct os.path.exists io", "import os\ndef f(p):\n    return os.path.exists(p)\n", "f", ["does I/O: os.path.exists"]),
    ("direct os.listdir io", "import os\ndef f(p):\n    return os.listdir(p)\n", "f", ["does I/O: os.listdir"]),
    ("direct datetime.now nondet", "import datetime\ndef f():\n    return datetime.datetime.now()\n", "f", ["not deterministic: datetime.datetime.now"]),
    ("direct uuid4 nondet", "import uuid\ndef f():\n    return uuid.uuid4()\n", "f", ["not deterministic: uuid.uuid4"]),
    ("direct urlopen io", "import urllib.request\ndef f(u):\n    return urllib.request.urlopen(u)\n", "f", ["does I/O: urllib.request.urlopen"]),
    ("aliased time as datetime nondet", "import time as datetime\ndef f():\n    return datetime.time()\n", "f", ["not deterministic: time.time"]),
    ("param named time shadows module", "def f(time: str) -> list[str]:\n    return time.split(':')\n", "f", []),
    ("param named time with import time", "import time\ndef f(time: str) -> list[str]:\n    return time.split(':')\n", "f", []),
    ("param named os shadows module", "import os\ndef f(os: str) -> str:\n    return os.strip().lower()\n", "f", []),
    ("param named uuid shadows module", "def f(uuid: str) -> str:\n    return uuid.replace('-', '')\n", "f", []),
    ("comprehension var named time", "import time\ndef f(items):\n    return [time.strip() for time in items]\n", "f", []),
    ("local var named os", "def f(s):\n    os = s.strip()\n    return os.lower()\n", "f", []),
    ("param named open shadows builtin", "def f(open, x):\n    return open(x)\n", "f", []),
    ("module def open shadows builtin", "def open(x):\n    return x + 1\ndef f(x):\n    return open(x)\n", "f", []),
    ("import math as time is pure", "import math as time\ndef f(x):\n    return time.sqrt(x)\n", "f", []),
    ("param named os shadows os.environ", "import os\ndef f(os):\n    return os.environ\n", "f", []),
    ("param named time then local import time still blocks", "def f(time):\n    s = time.strip()\n    import time\n    return time.time() + len(s)\n", "f", ["not deterministic: time.time"]),
    ("unbound os.listdir still blocks", "def f(p):\n    return os.listdir(p)\n", "f", ["does I/O: os.listdir"]),
    ("unbound os.environ still blocks", "def f():\n    return os.environ['X']\n", "f", ["does I/O: os.environ"]),
    ("aliased os.environ still blocks", "import os as _os\ndef f():\n    return _os.environ['X']\n", "f", ["does I/O: os.environ"]),
    ("conditional main print does not shadow builtin", "def f(x):\n    print(x)\nif __name__ == '__main__':\n    print = lambda *a: None\n", "f", ["does I/O: print"]),
    ("conditional module def open does not shadow builtin", "import sys\nif sys.version_info < (3, 9):\n    def open(p):\n        return p\ndef f(p):\n    return open(p)\n", "f", ["does I/O: open"]),
    ("conditional module os assignment does not shadow unbound os", "if False:\n    os = 'linux'\ndef f():\n    return os.listdir('.')\n", "f", ["does I/O: os.listdir"]),
    ("module del open does not shadow builtin", "open = lambda p: p\ndel open\ndef f(p):\n    return open(p)\n", "f", ["does I/O: open"]),
    ("class body rhs reads outer os before binding", "import os\ndef f():\n    class C:\n        os = os.listdir('.')\n    return C\n", "f", ["does I/O: os.listdir"]),
    ("class body reads outer os.environ before later binding", "import os\ndef f():\n    class C:\n        x = os.environ['PATH']\n        os = 'x'\n    return C\n", "f", ["does I/O: os.environ"]),
    ("class body rhs reads builtin open before binding", "def f(p):\n    class C:\n        open = open(p).read()\n    return C\n", "f", ["does I/O: open"]),
    ("class body conditional binding does not shadow outer os", "import os\ndef f(cond):\n    class C:\n        if cond:\n            os = 'x'\n        x = os.listdir('.')\n    return C\n", "f", ["does I/O: os.listdir"]),
    ("class body unconditional binding shadows later use", "import os\ndef f():\n    class C:\n        os = 'x'\n        y = os.strip()\n    return C\n", "f", []),
    ("nested param annotation evaluated in outer scope", "import time\ndef f():\n    def inner(time: time.time()):\n        return 1\n    return inner(1)\n", "f", ["not deterministic: time.time"]),
]
fails = 0
for i, (label, src, func, want) in enumerate(CASES):
    f = os.path.join(d, f"case{i}.py")
    open(f, "w").write(src)
    line = next(n.lineno for n in ast.walk(ast.parse(src)) if isinstance(n, ast.FunctionDef) and n.name == func)
    info = describe(f, line, func, None, d)
    got = info["blockers"] if info else None
    ok = got == want and info["module"] == f"case{i}"
    fails += not ok
    if not ok:
        print("FAIL", label, f"got={got} want={want}", file=sys.stderr)
# array-library warning kept when imported, skipped when shadowed by parameter
src = "import numpy as np\ndef f(x):\n    return np.sum(x)\ndef g(np):\n    return np.strip()\n"
f = os.path.join(d, "arr.py"); open(f, "w").write(src)
w = describe(f, 2, "f", None, d)["warnings"]
ok = any(x.startswith("already uses np,") for x in w); fails += not ok
if not ok:
    print("FAIL numpy warning", w, file=sys.stderr)
w2 = describe(f, 4, "g", None, d)["warnings"]
ok2 = not any(x.startswith("already uses np,") for x in w2); fails += not ok2
if not ok2:
    print("FAIL shadowed numpy warning", w2, file=sys.stderr)
# local parameter shadowing a top-level helper should not report it as a helper call
src = "def open(x):\n    return x + 1\ndef f(open, x):\n    return open(x)\ndef g(x):\n    return open(x)\n"
f = os.path.join(d, "hlp.py"); open(f, "w").write(src)
wf = describe(f, 3, "f", None, d)["warnings"]
wg = describe(f, 5, "g", None, d)["warnings"]
if any(x.startswith("calls open,") for x in wf) or not any(x.startswith("calls open,") for x in wg):
    fails += 1
    print("FAIL helpers shadow", wf, wg, file=sys.stderr)
sys.exit(1 if fails else 0)
"#;

    #[test]
    fn io_through_an_import_is_seen() {
        let Some(python) = ["python3", "python"]
            .into_iter()
            .find(|p| Command::new(p).arg("--version").output().is_ok_and(|o| o.status.success()))
        else {
            eprintln!("no python on PATH, skipping");
            return;
        };
        let dir = std::env::temp_dir().join(format!("fa-import-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("runner.py"), RUNNER).unwrap();
        let out = Command::new(python)
            .args(["-I", "-c", IMPORT_CASES])
            .arg(dir.join("runner.py"))
            .arg(&dir)
            .output()
            .unwrap();
        let _ = fs::remove_dir_all(&dir);
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    }

    #[test]
    fn direct_pure_stdlib_call_is_portable_in_scan() {
        let Some(python) = ["python3", "python"]
            .into_iter()
            .find(|p| Command::new(p).arg("--version").output().is_ok_and(|o| o.status.success()))
        else {
            eprintln!("no python on PATH, skipping");
            return;
        };
        let tmp = std::env::temp_dir();
        let tmp = if cfg!(windows) { tmp } else { tmp.canonicalize().unwrap() };
        let dir = tmp.join(format!("fa-pure-direct-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("work.py"),
            "import os\n\n\
             def join_all(items: list[tuple[str, str]]) -> int:\n\
             \x20   total = 0\n\
             \x20   for a, b in items:\n\
             \x20       total += len(os.path.join(a, b))\n\
             \x20   return total\n",
        )
        .unwrap();
        fs::write(
            dir.join("app.py"),
            "import work\n\n\
             if __name__ == '__main__':\n\
             \x20   pairs = [('dir', f'file_{i}.txt') for i in range(200)]\n\
             \x20   total = 0\n\
             \x20   for _ in range(300):\n\
             \x20       total += work.join_all(pairs)\n\
             \x20   print(total)\n",
        )
        .unwrap();
        let scanned = crate::pipeline::scan(&dir, vec![python.into(), "app.py".into()], None);
        let _ = fs::remove_dir_all(&dir);
        let scanned = scanned.unwrap();
        let h = scanned
            .hotspots
            .iter()
            .find(|h| h.name == "join_all")
            .unwrap_or_else(|| panic!("missing hotspot join_all; got {:?}", scanned.hotspots));
        assert!(h.portable() && h.blockers.is_empty(), "join_all should be portable, got {:?}", h.blockers);
    }

    #[test]
    fn keep_failed_ranks_a_run_that_exits_non_zero() {
        let Some(python) = ["python3", "python"]
            .into_iter()
            .find(|p| Command::new(p).arg("--version").output().is_ok_and(|o| o.status.success()))
        else {
            eprintln!("no python on PATH, skipping");
            return;
        };
        let tmp = std::env::temp_dir();
        let tmp = if cfg!(windows) { tmp } else { tmp.canonicalize().unwrap() };
        let dir = tmp.join(format!("fa-py-keep-failed-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("work.py"), "def crunch(n: int) -> int:\n    return sum(i * i for i in range(n))\n")
            .unwrap();
        fs::write(
            dir.join("app.py"),
            "import sys\nfrom work import crunch\n\n\
             if __name__ == '__main__':\n\
             \x20   print(sum(crunch(2000) for _ in range(300)))\n\
             \x20   sys.exit(3)\n",
        )
        .unwrap();
        let cmd: Vec<String> = vec![python.into(), "app.py".into()];
        let default = crate::pipeline::scan(&dir, cmd.clone(), None);
        let kept = crate::pipeline::scan_with(&dir, cmd, None, false, true);
        // a raised exception is kept too, and its traceback stays in the app's output
        fs::write(dir.join("boom.py"), "from work import crunch\ncrunch(2000)\nraise ValueError('boom')\n").unwrap();
        let raised = crate::pipeline::scan_with(&dir, vec![python.into(), "boom.py".into()], None, false, true);
        let _ = fs::remove_dir_all(&dir);
        assert!(default.is_err(), "without --keep-failed a failing run still aborts the scan");
        let kept = kept.unwrap();
        assert!(kept.hotspots.iter().any(|h| h.name == "crunch"), "{:?}", kept.hotspots);
        assert!(
            kept.notes.iter().any(|n| n.contains("exited with status 3") && n.contains("--keep-failed")),
            "{:?}",
            kept.notes
        );
        let raised = raised.unwrap();
        assert!(raised.notes.iter().any(|n| n.contains("raised ValueError")), "{:?}", raised.notes);
        assert!(raised.app_output.is_some());
    }

    #[test]
    fn shadowed_stdlib_param_is_portable_in_scan() {
        let Some(python) = ["python3", "python"]
            .into_iter()
            .find(|p| Command::new(p).arg("--version").output().is_ok_and(|o| o.status.success()))
        else {
            eprintln!("no python on PATH, skipping");
            return;
        };
        let tmp = std::env::temp_dir();
        let tmp = if cfg!(windows) { tmp } else { tmp.canonicalize().unwrap() };
        let dir = tmp.join(format!("fa-py-shadow-scan-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("work.py"),
            "import time\n\n\
             def parse_clock(time: str, os: str) -> int:\n\
             \x20   total = 0\n\
             \x20   for _ in range(400):\n\
             \x20       h, m, s = time.split(':')\n\
             \x20       total += int(h) * 3600 + int(m) * 60 + int(s) + len(os.strip())\n\
             \x20   return total\n",
        )
        .unwrap();
        fs::write(
            dir.join("app.py"),
            "from work import parse_clock\n\n\
             if __name__ == '__main__':\n\
             \x20   print(sum(parse_clock('12:34:56', ' win ') for _ in range(300)))\n",
        )
        .unwrap();
        let scanned = crate::pipeline::scan(&dir, vec![python.into(), "app.py".into()], None);
        let _ = fs::remove_dir_all(&dir);
        let scanned = scanned.unwrap();
        let h = scanned
            .hotspots
            .iter()
            .find(|h| h.name == "parse_clock")
            .unwrap_or_else(|| panic!("missing hotspot parse_clock; got {:?}", scanned.hotspots));
        assert!(h.portable() && h.blockers.is_empty(), "parse_clock should be portable, got {:?}", h.blockers);
    }

    #[test]
    fn maps_annotations() {
        assert_eq!(rust_type("str", false).as_deref(), Some("&str"));
        assert_eq!(rust_type("str", true).as_deref(), Some("String"));
        assert_eq!(rust_type("bytes", false).as_deref(), Some("&[u8]"));
        assert_eq!(rust_type("bytes", true).as_deref(), Some("Vec<u8>"));
        assert_eq!(rust_type("bytearray", false).as_deref(), Some("std::borrow::Cow<'_, [u8]>"));
        assert_eq!(rust_type("bytearray", true).as_deref(), Some("Vec<u8>"));
        assert_eq!(rust_type("list[int]", false).as_deref(), Some("Vec<i64>"));
        assert_eq!(rust_type("List[str]", false).as_deref(), Some("Vec<String>"));
        assert_eq!(rust_type("list[bytes]", false).as_deref(), Some("Vec<Vec<u8>>"));
        assert_eq!(rust_type("tuple[int, float]", true).as_deref(), Some("(i64, f64)"));
        assert_eq!(rust_type("tuple[int]", true).as_deref(), Some("(i64,)"));
        assert_eq!(
            rust_type("dict[str, list[float]]", true).as_deref(),
            Some("std::collections::HashMap<String, Vec<f64>>")
        );
        assert_eq!(rust_type("float | None", false).as_deref(), Some("Option<f64>"));
        assert_eq!(rust_type("Optional[int]", false).as_deref(), Some("Option<i64>"));
        assert_eq!(rust_type("MyClass", false), None);
        assert_eq!(rust_type("tuple[int, ...]", true).as_deref(), Some("Vec<i64>"));
        assert_eq!(rust_type("tuple[str, ...]", true).as_deref(), Some("Vec<String>"));
        // f64 is neither Eq nor Hash: no HashSet or HashMap of it would compile
        assert_eq!(rust_type("set[int]", false).as_deref(), Some("std::collections::HashSet<i64>"));
        for no_hash in ["set[float]", "frozenset[float]", "dict[float, int]", "dict[tuple[int, float], str]"] {
            assert_eq!(rust_type(no_hash, false), None, "{no_hash}");
        }
        assert_eq!(
            rust_type("dict[str, float]", false).as_deref(),
            Some("std::collections::HashMap<String, f64>"),
            "only the key has to be hashable"
        );
    }

    #[test]
    fn dicts_come_back_in_order_and_bytearrays_are_accepted() {
        use crate::hotspot::Param;
        let param = |name: &str, annotation: &str| Param {
            name: name.into(),
            annotation: Some(annotation.into()),
            ..Param::default()
        };
        // a returned dict is built by the port, so it keeps the order it was built in
        for (returns, want) in [
            ("dict[str, int]", "(py: Python<'_>) -> PyResult<Py<pyo3::types::PyDict>>"),
            ("typing.Dict[str, list[float]]", "-> PyResult<Py<pyo3::types::PyDict>>"),
            ("Mapping[str, int]", "-> PyResult<Py<pyo3::types::PyDict>>"),
            ("dict[str, int] | None", "-> PyResult<Option<Py<pyo3::types::PyDict>>>"),
            ("list[dict[str, int]]", "-> PyResult<Vec<Py<pyo3::types::PyDict>>>"),
            ("tuple[int, dict[str, int]]", "-> PyResult<(i64, Py<pyo3::types::PyDict>)>"),
            ("dict[float, int]", "-> PyResult<Py<PyAny>>"),
        ] {
            let lib = lib_rs(&Hotspot { returns: Some(returns.into()), ..Hotspot::default() }, &port());
            assert!(lib.contains(want), "{returns}:\n{lib}");
            assert!(!lib.contains("HashMap"), "{returns}:\n{lib}");
        }
        // a parameter is only read, so a HashMap does
        let hs = Hotspot {
            name: "f".into(),
            params: vec![param("d", "dict[str, int]"), param("raw", "bytearray"), param("frozen", "bytes")],
            returns: Some("int".into()),
            ..Hotspot::default()
        };
        let lib = lib_rs(&hs, &port());
        assert!(
            lib.contains(
                "fn f(d: std::collections::HashMap<String, i64>, raw: std::borrow::Cow<'_, [u8]>, frozen: &[u8]) -> PyResult<i64>"
            ),
            "{lib}"
        );
        let hs = Hotspot { params: vec![param("seen", "set[float]")], ..Hotspot::default() };
        assert!(lib_rs(&hs, &port()).contains("(seen: &Bound<'_, PyAny>)"), "an f64 set has no Rust type");
        let v: Value = serde_json::from_str(r#"{"$bytearray": "aGVsbG8="}"#).unwrap();
        assert_eq!(py_value(&v), r#"bytearray(__import__('base64').b64decode("aGVsbG8="))"#);
    }

    #[test]
    fn renders_python_values() {
        let v: Value = serde_json::from_str(
            r#"[null, true, "a", {"$bytes": "aGVsbG8="}, {"$tuple": [1, 2]}, {"$dict": [["k", 1.5]]}]"#,
        )
        .unwrap();
        assert_eq!(
            py_value(&v),
            r#"[None, True, "a", __import__('base64').b64decode("aGVsbG8="), (1, 2), {"k": 1.5}]"#
        );
        let sets: Value = serde_json::from_str(r#"[{"$set": []}, {"$set": [1]}, {"$dict": []}]"#).unwrap();
        assert_eq!(py_value(&sets), "[set(), {1}, {}]");
    }

    #[test]
    fn signature_keeps_required_params_before_optional() {
        use crate::hotspot::Param;
        let param = |name: &str, annotation: &str, default: Option<&str>, kwonly: bool| Param {
            name: name.into(),
            annotation: Some(annotation.into()),
            default: default.map(Into::into),
            kwonly,
            splat: false,
            kwsplat: false,
        };
        let mut hs = Hotspot {
            name: "join_words".into(),
            params: vec![
                param("words", "list[str]", None, false),
                param("n", "int", Some("3"), false),
                param("sep", "str", Some("SEP"), false),
            ],
            ..Hotspot::default()
        };
        let lib = lib_rs(&hs, &port());
        assert!(lib.contains("#[pyo3(signature = (words, n = 3, sep = None))]"), "{lib}");
        assert!(lib.contains("fn join_words(words: Vec<String>, n: i64, sep: Option<&str>)"), "{lib}");

        hs.params = vec![param("a", "int", Some("1"), false), param("b", "int", None, true)];
        let lib = lib_rs(&hs, &port());
        assert!(lib.contains("#[pyo3(signature = (a = 1, *, b))]"), "{lib}");
        assert!(lib.contains("fn join_words(a: i64, b: i64)"), "{lib}");
    }

    #[test]
    fn star_args_and_kwargs_reach_the_stub_signature() {
        use crate::hotspot::Param;
        let p = |name: &str, annotation: Option<&str>| Param {
            name: name.into(),
            annotation: annotation.map(Into::into),
            ..Param::default()
        };
        let mut hs = Hotspot {
            name: "total".into(),
            params: vec![
                p("a", Some("int")),
                Param { splat: true, ..p("args", None) },
                Param { kwonly: true, default: Some("2".into()), ..p("scale", Some("int")) },
                Param { kwsplat: true, ..p("kw", None) },
            ],
            ..Hotspot::default()
        };
        let lib = lib_rs(&hs, &port());
        assert!(lib.contains("use pyo3::types::{PyDict, PyTuple};"), "{lib}");
        assert!(lib.contains("#[pyo3(signature = (a, *args, scale = 2, **kw))]"), "{lib}");
        assert!(
            lib.contains("fn total(a: i64, args: &Bound<'_, PyTuple>, scale: i64, kw: Option<&Bound<'_, PyDict>>)"),
            "{lib}"
        );

        // only **kwargs: no bare `*`, only the dict import
        hs.params = vec![p("a", Some("int")), Param { kwsplat: true, ..p("kw", None) }];
        let lib = lib_rs(&hs, &port());
        assert!(lib.contains("use pyo3::types::PyDict;") && !lib.contains("PyTuple"), "{lib}");
        assert!(lib.contains("#[pyo3(signature = (a, **kw))]"), "{lib}");

        // a plain signature is unchanged: no extra imports, no signature attribute
        hs.params = vec![p("a", Some("int"))];
        let lib = lib_rs(&hs, &port());
        assert!(!lib.contains("pyo3::types") && !lib.contains("#[pyo3("), "{lib}");
        assert!(lib.contains("use pyo3::prelude::*;\n\n#[pyfunction]"), "{lib}");
    }

    #[test]
    fn a_project_path_with_the_separator_skips_worker_hooks_instead_of_failing() {
        let sep = if cfg!(windows) { ';' } else { ':' };
        let has_path = |cmd: &Command| cmd.get_envs().any(|(k, v)| k == "PYTHONPATH" && v.is_some());
        for (name, hooked) in [("plain", true), (&format!("with{sep}sep"), false)] {
            let dir = std::env::temp_dir().join(format!("fa-py-workers-{}-{name}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            let ctx = Ctx::open(&dir).unwrap();
            let mut cmd = Command::new("python3");
            watch_workers(&ctx, &mut cmd, Path::new("runner.py"), Path::new("job.json"), "scan").unwrap();
            assert_eq!(has_path(&cmd), hooked, "{name}");
            let _ = fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn task_md_warns_about_python_whitespace_and_rounding() {
        let dir = std::env::temp_dir().join(format!("fa-py-task-traps-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let hs = Hotspot { name: "split_words".into(), file: "work.py".into(), line: 1, ..Hotspot::default() };
        let md = task_md(&hs, &[], &port(), &dir, 0);
        let _ = fs::remove_dir_all(&dir);
        // 0.3125 * 1000.0 is exact, so a port that rounds the scaled value lands on 0.313: the
        // brief has to name the trap, not only the 1e-9 tolerance above it.
        assert!(md.contains("str.isspace()"), "{md}");
        assert!(md.contains("\\x1c"), "the whitespace rule names the code points Python splits on: {md}");
        assert!(md.contains("round_ties_even"), "the rounding rule must name what to use instead: {md}");
        assert!(md.contains("0.312"), "{md}");
    }

    #[test]
    fn scaffold_defaults_match_rust_types_and_unescape_strings() {
        use crate::hotspot::Param;
        let p = |name: &str, annotation: Option<&str>, default: Option<&str>| Param {
            name: name.into(),
            annotation: annotation.map(Into::into),
            default: default.map(Into::into),
            kwonly: false,
            splat: false,
            kwsplat: false,
        };
        let hs = Hotspot {
            name: "scale".into(),
            file: "work.py".into(),
            line: 1,
            params: vec![
                p("xs", Some("list[float]"), None),
                p("factor", Some("float"), Some("1")),
                p("bias", Some("float"), Some("-2")),
                p("pos_i", Some("int"), Some("+1")),
                p("pos_f", Some("float"), Some("+2")),
                p("pos_fd", Some("float"), Some("+1.5")),
                p("big_f", Some("float"), Some("100000000000000000000")),
                p("neg_z", Some("float"), Some("-0")),
                p("neg_zf", Some("float"), Some("-0.0")),
                p("tol", Some("float"), Some("1e-6")),
                p("flag", Some("bool"), Some("False")),
                p("opt_b", Some("bool | None"), Some("True")),
                p("bad_b", Some("bool"), Some("1")),
                p("sep", Some("str"), Some(r"'\n'")),
                p("quote", Some("str"), Some(r#""don't""#)),
                p("tab", Some("str"), Some(r"'\t'")),
                p("slash", Some("str"), Some(r"'\\'")),
                p("cap", Some("int | None"), Some("10")),
                p("opt_none", Some("int | None"), Some("None")),
                p("opt_const", Some("Optional[int]"), Some("CONST")),
                p("opt_f", Some("Optional[float]"), Some("0")),
                p("opt_s", Some("str | None"), Some(r"'\n'")),
                p("untyped", None, Some("5")),
                p("compound", Some("str"), Some(r#""a" + "b""#)),
                p("bad_inf", Some("float"), Some("inf")),
                p("bare_dot", Some("float"), Some(".5")),
            ],
            returns: Some("float".into()),
            ..Hotspot::default()
        };
        let lib = lib_rs(&hs, &port());
        assert!(
            lib.contains(
                "#[pyo3(signature = (xs, factor = 1.0, bias = -2.0, pos_i = 1, pos_f = 2.0, pos_fd = 1.5, big_f = 100000000000000000000.0, neg_z = 0.0, neg_zf = -0.0, tol = 1e-6, flag = false, opt_b = Some(true), bad_b = None, sep = \"\\n\", quote = \"don't\", tab = \"\\t\", slash = \"\\\\\", cap = Some(10), opt_none = None, opt_const = None, opt_f = Some(0.0), opt_s = Some(\"\\n\"), untyped = None, compound = None, bad_inf = None, bare_dot = None))]"
            ),
            "{lib}"
        );
        assert!(
            lib.contains(
                "fn scale(xs: Vec<f64>, factor: f64, bias: f64, pos_i: i64, pos_f: f64, pos_fd: f64, big_f: f64, neg_z: f64, neg_zf: f64, tol: f64, flag: bool, opt_b: Option<bool>, bad_b: Option<bool>, sep: &str, quote: &str, tab: &str, slash: &str, cap: Option<i64>, opt_none: Option<i64>, opt_const: Option<i64>, opt_f: Option<f64>, opt_s: Option<&str>, untyped: Option<&Bound<'_, PyAny>>, compound: Option<&str>, bad_inf: Option<f64>, bare_dot: Option<f64>)"
            ),
            "{lib}"
        );

        // TASK.md notes must list the exact same parameters that fell back to None
        // and must NOT complain about typed defaults (or explicit `= None`) emitted directly.
        let dir = std::env::temp_dir().join(format!("fa-py-defaults-task-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let md = task_md(&hs, &[], &port(), &dir, 0);
        let _ = fs::remove_dir_all(&dir);
        assert!(md.contains("`bad_b` defaults to `1`"), "{md}");
        assert!(md.contains("`opt_const` defaults to `CONST`"), "{md}");
        assert!(md.contains("`untyped` defaults to `5`"), "{md}");
        assert!(md.contains("`compound` defaults to `\"a\" + \"b\"`"), "{md}");
        assert!(md.contains("`bad_inf` defaults to `inf`"), "{md}");
        assert!(md.contains("`bare_dot` defaults to `.5`"), "{md}");
        assert!(!md.contains("`factor` defaults to"), "{md}");
        assert!(!md.contains("`pos_i` defaults to"), "{md}");
        assert!(!md.contains("`big_f` defaults to"), "{md}");
        assert!(!md.contains("`sep` defaults to"), "{md}");
        assert!(!md.contains("`cap` defaults to"), "{md}");
        assert!(!md.contains("`opt_none` defaults to"), "{md}");

        // Direct string literal parser checks (empty, octal, hex, unicode, rejection of bad escapes/compounds/surrogates).
        assert_eq!(parse_py_str_literal(r#""""#).as_deref(), Some(""));
        assert_eq!(parse_py_str_literal("''").as_deref(), Some(""));
        assert_eq!(parse_py_str_literal("\""), None);
        assert_eq!(parse_py_str_literal(r"'\n\t\r\\'\''").as_deref(), None);
        assert_eq!(parse_py_str_literal(r"'\n\t\r\\\''").as_deref(), Some("\n\t\r\\'"));
        assert_eq!(parse_py_str_literal(r"'\x41\u00e9\U0001f600\0'").as_deref(), Some("Aé😀\0"));
        assert_eq!(parse_py_str_literal(r#""a" + "b""#), None);
        assert_eq!(parse_py_str_literal(r"b'abc'"), None);
        assert_eq!(parse_py_str_literal(r"'\q'"), None);
        assert_eq!(parse_py_str_literal(r"'\ud800'"), None);
        assert_eq!(parse_py_str_literal(r"'\x+a'"), None);
        assert_eq!(parse_py_str_literal(r"'\u-001'"), None);
        assert_eq!(rust_default("-.5", "f64"), None);
    }

    #[test]
    fn tuple_returns_stay_tuples() {
        for (returns, want) in [
            ("tuple[int, ...]", "(py: Python<'_>) -> PyResult<Py<pyo3::types::PyTuple>>"),
            ("typing.Tuple[str, ...]", "-> PyResult<Py<pyo3::types::PyTuple>>"),
            ("tuple[int, ...] | None", "-> PyResult<Option<Py<pyo3::types::PyTuple>>>"),
            ("list[tuple[int, ...]]", "-> PyResult<Vec<Py<pyo3::types::PyTuple>>>"),
            ("tuple[int, float]", "-> PyResult<(i64, f64)>"),
            ("list[tuple[int, int]]", "-> PyResult<Vec<(i64, i64)>>"),
        ] {
            let lib = lib_rs(&Hotspot { returns: Some(returns.into()), ..Hotspot::default() }, &port());
            assert!(lib.contains(want), "{lib}");
        }
    }

    #[test]
    fn verify_tells_ints_from_floats() {
        let Some(python) = ["python3", "python"]
            .into_iter()
            .find(|p| Command::new(p).arg("--version").output().is_ok_and(|o| o.status.success()))
        else {
            eprintln!("no python on PATH, skipping");
            return;
        };
        let runner = std::env::temp_dir().join(format!("fa-runner-test-{}.py", std::process::id()));
        fs::write(&runner, RUNNER).unwrap();
        let check = "import math, runpy, sys\n\
                     same = runpy.run_path(sys.argv[1])['same']\n\
                     assert not same(3.0, 3) and not same(3, 3.0)\n\
                     assert not same([1.5, 2.0], [1.5, 2])\n\
                     assert not same({'k': 2.0}, {'k': 2})\n\
                     assert same(3.0, 3.0 + 1e-12) and same(3, 3) and same((1.0, 2), (1.0, 2))\n\
                     assert not same((1, 2), [1, 2]) and not same([(1, 2)], [[1, 2]])\n\
                     assert same(float('nan'), float('nan')) and not same(True, 1)\n\
                     assert not same(4.2441e-19, 4.2441e-28) and not same(-0.0, 0.0) and same(-0.0, -0.0)\n\
                     assert same([1.0, 2.0, 5.551115123125783e-17], [1.0, 2.0, 0.0])\n\
                     assert same((1, 5.551115123125783e-17), (1, 0.0)) and not same([[1.0], 5.551115123125783e-17], [[1.0], 0.0])\n\
                     assert not same({'a': 1.0, 'b': 5.551115123125783e-17}, {'a': 1.0, 'b': 0.0})\n\
                     assert same({'a': 1, 'b': 2}, {'a': 1, 'b': 2}) and not same({'a': 1, 'b': 2}, {'b': 2, 'a': 1})\n\
                     assert not same([{'a': 1, 'b': 2}], [{'b': 2, 'a': 1}]) and not same({'a': 1}, {'a': 1, 'b': 2})\n\
                     assert same(1.0, 1.0 + 5e-10) and not same(1.0, 1.0 + 2e-9)\n\
                     assert not same(math.inf, -math.inf) and not same([1e308, math.inf], [1e308, 1e308])\n\
                     assert same([10 ** 400, 1.0], [10 ** 400, 1.0]) and not same([10 ** 400, 1.0], [10 ** 400 + 1, 1.0])\n";
        let out = Command::new(python).args(["-I", "-c", check]).arg(&runner).output().unwrap();
        let _ = fs::remove_file(&runner);
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    }

    #[test]
    fn verify_wants_the_same_exception_not_a_panic() {
        let Some(python) = ["python3", "python"]
            .into_iter()
            .find(|p| Command::new(p).arg("--version").output().is_ok_and(|o| o.status.success()))
        else {
            eprintln!("no python on PATH, skipping");
            return;
        };
        let runner = std::env::temp_dir().join(format!("fa-runner-raises-{}.py", std::process::id()));
        fs::write(&runner, RUNNER).unwrap();
        let check = "import runpy, sys\n\
                     ns = runpy.run_path(sys.argv[1])\n\
                     raises_like, best_pass = ns['raises_like'], ns['best_pass']\n\
                     class PanicException(BaseException): pass\n\
                     assert raises_like(ValueError('x'), 'ValueError')\n\
                     assert not raises_like(KeyError('x'), 'ValueError')\n\
                     assert not raises_like(PanicException('index out of bounds'), 'ValueError')\n\
                     assert not raises_like(None, 'ValueError')\n\
                     def panics(*a):\n    raise PanicException('boom')\n\
                     assert best_pass(panics, [((), {})], 0.0) >= 0\n";
        let out = Command::new(python).args(["-I", "-c", check]).arg(&runner).output().unwrap();
        let _ = fs::remove_file(&runner);
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    }

    #[test]
    fn env_runners_resolve_to_their_python() {
        let cmd = |s: &str| s.split_whitespace().map(String::from).collect::<Vec<_>>();
        let query = |argv: &[&str]| -> Result<String> {
            // -X utf8: the path comes back through a pipe, which is in the ANSI code page on Windows
            assert_eq!(&argv[1..], ["run", "python", "-X", "utf8", "-c", "import sys; print(sys.executable)"]);
            Ok(format!("/proj/.venv-{}/bin/python\n", argv[0]))
        };
        let got = |s: &str| unwrap_env_runner(&cmd(s), query);
        assert_eq!(got("uv run app.py data.txt").unwrap().unwrap(), cmd("/proj/.venv-uv/bin/python app.py data.txt"));
        assert_eq!(got("poetry run python app.py").unwrap().unwrap(), cmd("/proj/.venv-poetry/bin/python app.py"));
        assert_eq!(got("pdm run python3 -m pkg").unwrap().unwrap(), cmd("/proj/.venv-pdm/bin/python -m pkg"));
        assert!(got("python app.py").unwrap().is_none());
        assert!(got("uv pip list").unwrap().is_none());
        assert!(got("uv run --with numpy app.py").unwrap_err().to_string().contains("can't pass options"));
        assert!(got("uv run pytest").unwrap_err().to_string().contains("isn't a .py script"));
        assert!(got("uv run").is_err());
    }

    #[test]
    fn dataclass_parameters_get_structs() {
        use crate::hotspot::Param;
        let field = |name: &str, annotation: &str| Param {
            name: name.into(),
            annotation: Some(annotation.into()),
            ..Param::default()
        };
        let mut hs = Hotspot {
            name: "closest".into(),
            params: vec![
                Param { name: "points".into(), annotation: Some("list[Point]".into()), ..Param::default() },
                Param { name: "box".into(), annotation: Some("Box".into()), ..Param::default() },
            ],
            returns: Some("Stats".into()),
            ..Hotspot::default()
        };
        hs.records.insert("Point".into(), vec![field("x", "float"), field("type", "str")]);
        hs.records.insert("Box".into(), vec![field("lo", "float"), field("hi", "float")]);
        hs.records.insert("Stats".into(), vec![field("n", "int")]);
        hs.records.insert("Shape".into(), vec![field("p", "Polygon")]);
        let lib = lib_rs(&hs, &port());
        assert!(lib.contains("fn closest(points: Vec<Point>, r#box: PyBox) -> PyResult<Py<PyAny>>"), "{lib}");
        assert!(lib.contains("struct PyBox {\n    lo: f64,\n    hi: f64,\n}"), "{lib}");
        assert!(lib.contains("#[pyo3(attribute(\"type\"))]\n    r#type: String,"), "{lib}");
        assert!(!lib.contains("struct Stats"), "only parameter types get a struct: {lib}");

        let v: Value = serde_json::from_str(r#"{"$obj": ["geo", "Point", [["x", 1.5], ["type", "a"]]]}"#).unwrap();
        assert_eq!(py_value(&v), r#"Point(x=1.5, type="a")"#);

        // Non-rawable Rust keywords (crate, self, super, Self) must not emit invalid r#crate / r#self.
        let mut kw_hs = Hotspot {
            name: "crate".into(),
            params: vec![
                Param { name: "super".into(), annotation: Some("str".into()), ..Param::default() },
                Param { name: "rec".into(), annotation: Some("Rec".into()), ..Param::default() },
            ],
            returns: Some("int".into()),
            ..Hotspot::default()
        };
        kw_hs.records.insert("Rec".into(), vec![field("crate", "int"), field("self", "str")]);
        let kw_lib = lib_rs(&kw_hs, &port());
        assert!(kw_lib.contains("#[pyfunction(name = \"crate\")]"), "{kw_lib}");
        assert!(kw_lib.contains("fn crate_(super_: &str, rec: Rec) -> PyResult<i64>"), "{kw_lib}");
        assert!(kw_lib.contains("#[pyo3(attribute(\"crate\"))]\n    crate_: i64,"), "{kw_lib}");
        assert!(kw_lib.contains("#[pyo3(attribute(\"self\"))]\n    self_: String,"), "{kw_lib}");
        assert!(!kw_lib.contains("r#crate") && !kw_lib.contains("r#self") && !kw_lib.contains("r#super"), "{kw_lib}");
    }

    #[test]
    fn returned_parameter_dataclass_falls_back_to_pyany() {
        use crate::hotspot::Param;
        let field = |name: &str, annotation: &str| Param {
            name: name.into(),
            annotation: Some(annotation.into()),
            ..Param::default()
        };
        let make_hs = |name: &str, param_ty: &str, ret_ty: &str| {
            let mut hs = Hotspot {
                name: name.into(),
                params: vec![Param { name: "p".into(), annotation: Some(param_ty.into()), ..Param::default() }],
                returns: Some(ret_ty.into()),
                ..Hotspot::default()
            };
            hs.records.insert("Point".into(), vec![field("x", "float"), field("y", "float")]);
            hs
        };

        for (name, param_ty, ret_ty, want_param) in [
            ("shift", "Point", "Point", "p: Point"),
            ("shift_all", "list[Point]", "list[Point]", "p: Vec<Point>"),
            ("maybe_shift", "Point", "Point | None", "p: Point"),
            ("with_idx", "Point", "tuple[Point, int]", "p: Point"),
            ("by_key", "Point", "dict[str, Point]", "p: Point"),
        ] {
            let lib = lib_rs(&make_hs(name, param_ty, ret_ty), &port());
            assert!(
                lib.contains(&format!("fn {name}({want_param}) -> PyResult<Py<PyAny>>")),
                "{name} ({ret_ty}) must return Py<PyAny>, not a FromPyObject-only struct:\n{lib}"
            );
        }

        // Control: primitive return type still maps to a concrete Rust type when parameter is a dataclass.
        let lib = lib_rs(&make_hs("norm", "Point", "float"), &port());
        assert!(lib.contains("fn norm(p: Point) -> PyResult<f64>"), "{lib}");
    }

    #[test]
    fn records_round_trip_in_the_runner() {
        let Some(python) = ["python3", "python"]
            .into_iter()
            .find(|p| Command::new(p).arg("--version").output().is_ok_and(|o| o.status.success()))
        else {
            eprintln!("no python on PATH, skipping");
            return;
        };
        let dir = std::env::temp_dir().join(format!("fa-records-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("runner.py"), RUNNER).unwrap();
        fs::write(
            dir.join("geo.py"),
            "from dataclasses import dataclass, field\nfrom typing import NamedTuple\n\n\
             @dataclass(frozen=True)\nclass P:\n    x: float\n    y: float\n\n\
             class B(NamedTuple):\n    lo: float\n    hi: float\n\n\
             @dataclass\nclass C:\n    n: int\n    seen: int = field(init=False, default=0)\n\n\
             def f(ps: list[P], b: B) -> C:\n    return C(len(ps))\n",
        )
        .unwrap();
        let check = "import runpy, sys, os, json\n\
                     d = sys.argv[1]; sys.path.insert(0, d)\n\
                     ns = runpy.run_path(os.path.join(d, 'runner.py'))\n\
                     enc, dec, same, edges, small, variants, describe = (ns[k] for k in ('enc', 'dec', 'same', 'edges', 'small', 'variants', 'describe'))\n\
                     import geo, random\n\
                     c = geo.C(3); object.__setattr__(c, 'seen', 7)\n\
                     for v in (geo.P(1.0, 2.0), geo.B(0.0, 5.0), c, [geo.P(1.0, 2.0)]):\n\
                     \x20   back = dec(json.loads(json.dumps(enc(v))))\n\
                     \x20   assert same(v, back) and type(back) is type(v), (v, back)\n\
                     assert enc(geo.B(0.0, 5.0))['$obj'][:2] == ['geo', 'B']\n\
                     assert not same(geo.B(0.0, 5.0), (0.0, 5.0)) and not same(geo.P(1.0, 2.0), geo.P(1.0, 3.0))\n\
                     b = geo.B(0.0, 5.0)\n\
                     assert edges(b) == [] and small(b) is b and variants(b, random.Random(0)) == []\n\
                     info = describe(os.path.join(d, 'geo.py'), 18, 'f', None, d)\n\
                     assert set(info['records']) == {'P', 'B', 'C'}, info['records']\n\
                     assert info['records']['C'] == [{'name': 'n', 'annotation': 'int'}, {'name': 'seen', 'annotation': 'int'}]\n";
        let out = Command::new(python).args(["-I", "-c", check]).arg(&dir).output().unwrap();
        let _ = fs::remove_dir_all(&dir);
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    }

    #[test]
    fn numpy_arrays_map_and_render() {
        assert_eq!(rust_type("npt.NDArray[np.float64]", false).as_deref(), Some("numpy::PyReadonlyArrayDyn<'_, f64>"));
        assert_eq!(rust_type("NDArray[numpy.int32]", true).as_deref(), Some("Py<numpy::PyArrayDyn<i32>>"));
        assert_eq!(rust_type("list[npt.NDArray[np.uint8]]", false).as_deref(), Some("Vec<Py<numpy::PyArrayDyn<u8>>>"));
        assert_eq!(rust_type("npt.NDArray[np.complex128]", false), None);
        assert_eq!(rust_type("np.ndarray", false), None, "no dtype, no typed array");
        // [1.5, -2.0] as little-endian float64, [-1, 300] as int16
        let v: Value = serde_json::from_str(
            r#"[{"$ndarray": ["<f8", [2], "AAAAAAAA+D8AAAAAAAAAwA=="]}, {"$ndarray": ["<i2", [2], "//8sAQ=="]},
                {"$ndarray": ["<f8", [2, 3], ""]}, {"$npscalar": ["<f8", 0.5]}]"#,
        )
        .unwrap();
        assert_eq!(
            py_value(&v),
            "[array([1.5, -2.0], dtype=float64), array([-1, 300], dtype=int16), array(shape=(2, 3), dtype=float64), np.float64(0.5)]"
        );
        let hs = Hotspot {
            name: "f".into(),
            params: vec![crate::hotspot::Param {
                name: "xs".into(),
                annotation: Some("npt.NDArray[np.float64]".into()),
                ..Default::default()
            }],
            ..Hotspot::default()
        };
        assert!(cargo_toml(&port(), lib_rs(&hs, &port()).contains("numpy::")).contains("numpy = \"0.30\""));
        assert!(!cargo_toml(&port(), false).contains("numpy"));
    }

    #[test]
    fn numpy_values_in_the_runner() {
        let Some(python) = ["python3", "python"]
            .into_iter()
            .find(|p| Command::new(p).args(["-c", "import numpy"]).output().is_ok_and(|o| o.status.success()))
        else {
            eprintln!("no python with numpy on PATH, skipping");
            return;
        };
        let runner = std::env::temp_dir().join(format!("fa-runner-numpy-{}.py", std::process::id()));
        fs::write(&runner, RUNNER).unwrap();
        let check = "import runpy, sys, json, math, os\n\
                     import numpy as np\n\
                     ns = runpy.run_path(sys.argv[1])\n\
                     enc, dec, same, edges, bigger, variants = (ns[k] for k in ('enc', 'dec', 'same', 'edges', 'bigger', 'variants'))\n\
                     Unsupported = ns['Unsupported']\n\
                     a = np.array([[1.5, -2.0, 3.0], [0.0, 4.0, 5.0]])\n\
                     arrays = (a, a[:, ::-1], np.array(7), np.arange(5, dtype=np.int16), np.array([True, False]))\n\
                     for v in (*arrays, np.float64(2.5), np.int32(7), [a[0], a[1]]):\n\
                     \x20   back = dec(json.loads(json.dumps(enc(v))))\n\
                     \x20   assert same(v, back), (v, back)\n\
                     assert type(dec(json.loads(json.dumps(enc(np.int32(7)))))) is np.int32\n\
                     assert not same(a, a.astype(np.float32)) and not same(a, a.tolist()) and not same(a, a[0])\n\
                     assert same(np.array([math.nan, 1.0]), np.array([math.nan, 1.0 + 1e-12]))\n\
                     assert not same(np.array([1.0, -0.0]), np.array([1.0, 0.0])) and same(np.array([-0.0]), np.array([-0.0]))\n\
                     assert not same(np.array([4.2441e-19, 5e-19]), np.array([4.2441e-28, 5e-28])) and same(np.array([4.2441e-19, 0.0]), np.array([4.2441e-19, 1e-30]))\n\
                     assert same(np.array([[1.0, 2.0], [5.551115123125783e-17, math.inf]]), np.array([[1.0, 2.0], [0.0, math.inf]]))\n\
                     assert not same(np.array([math.inf, 1.0]), np.array([-math.inf, 1.0])) and not same(np.array([math.inf]), np.array([1e308]))\n\
                     assert not same(np.array([1.0, 1.0]), np.array([1.0, 1.0 + 2e-9])) and same(np.zeros((0, 2)), np.zeros((0, 2)))\n\
                     assert same(np.float64(0.5), 0.5) and not same(np.int64(3), 3.0)\n\
                     x = np.array([1.0, 2.0, 3.0])\n\
                     e = edges(x); assert len(e[0]) == 0 and math.isnan(e[1][0]) and x[0] == 1.0\n\
                     assert edges(np.array([1, 2], dtype=np.uint8))[1][0] == 0\n\
                     assert list(bigger(x, 2)) == [1.0, 2.0, 3.0, 1.0, 2.0, 3.0]\n\
                     import random; assert all(isinstance(v, np.ndarray) for v in variants(x, random.Random(0)))\n\
                     try:\n    enc(np.zeros(1 << 18)); raise SystemExit('big array recorded')\nexcept Unsupported: pass\n\
                     try:\n    enc(np.array(['a'])); raise SystemExit('str array recorded')\nexcept Unsupported: pass\n\
                     # NaN and infinity in a NumPy scalar are written like any float's, as valid JSON\n\
                     for odd in (np.float64('nan'), np.float32('inf'), np.float64('-inf')):\n\
                     \x20   back = dec(json.loads(json.dumps(enc(odd), allow_nan=False)))\n\
                     \x20   assert type(back) is type(odd) and same(odd, back), (odd, back)\n\
                     assert enc(np.float64('nan')) == {'$npscalar': ['<f8', {'$float': 'nan'}]} == enc(np.float64('nan'))\n\
                     assert enc(np.float64(2.5)) == {'$npscalar': ['<f8', 2.5]} and dec({'$npscalar': ['<f8', 2.5]}) == 2.5\n\
                     Recorder = ns['Recorder']\n\
                     rec = Recorder(5, 0)\n\
                     double = rec.wrap(lambda x: x * 2)\n\
                     double(np.float64('nan')); double(np.float32('inf')); double(np.float64(1.5))\n\
                     assert not rec.mutates and rec.skipped == 0 and len(rec.kept) == 3, (rec.mutates, rec.skipped, rec.unsupported)\n\
                     import tempfile, shutil\n\
                     tmp = tempfile.mkdtemp()\n\
                     try:\n\
                     \x20   out, meta = os.path.join(tmp, 'rec.jsonl'), os.path.join(tmp, 'rec.meta.json')\n\
                     \x20   rec.write(out, meta)\n\
                     \x20   def strict(c):\n\
                     \x20       raise ValueError('not JSON: ' + c)\n\
                     \x20   with open(out, encoding='utf-8') as f:\n\
                     \x20       assert len([json.loads(l, parse_constant=strict) for l in f]) == 3\n\
                     finally:\n\
                     \x20   shutil.rmtree(tmp, ignore_errors=True)\n";
        let out = Command::new(python).args(["-I", "-c", check]).arg(&runner).output().unwrap();
        let _ = fs::remove_file(&runner);
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    }

    #[test]
    fn verify_gives_up_on_edge_inputs_the_original_never_returns_on() {
        let Some(python) = ["python3", "python"]
            .into_iter()
            .find(|p| Command::new(p).arg("--version").output().is_ok_and(|o| o.status.success()))
        else {
            eprintln!("no python on PATH, skipping");
            return;
        };
        let dir = std::env::temp_dir().join(format!("fa-hang-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("lib")).unwrap();
        fs::write(dir.join("runner.py"), RUNNER).unwrap();
        // -1 // 10 is -1: the made-up edge input -1 sends this loop round forever
        fs::write(
            dir.join("work.py"),
            "def digit_sum(n: int) -> int:\n    s = 0\n    while n:\n        s += n % 10\n        n //= 10\n    return s\n",
        )
        .unwrap();
        fs::write(dir.join("lib/fa_digit_sum.py"), "def digit_sum(n):\n    return sum(int(c) for c in str(n))\n")
            .unwrap();
        fs::write(
            dir.join("cases.jsonl"),
            "{\"args\": [123], \"kwargs\": {}, \"result\": 6}\n{\"args\": [4567], \"kwargs\": {}, \"result\": 22}\n",
        )
        .unwrap();
        let job = json!({
            "base": dir, "libdir": dir.join("lib"), "ext": "fa_digit_sum", "module": "work",
            "module_file": dir.join("work.py"), "func": "digit_sum", "owner": null,
            "cases": dir.join("cases.jsonl"), "held_out": 0, "out": dir.join("verify.json"), "budget": 0.1,
        });
        fs::write(dir.join("job.json"), job.to_string()).unwrap();
        let mut cmd = Command::new(python);
        cmd.arg(dir.join("runner.py")).arg("verify").arg(dir.join("job.json")).current_dir(&dir).stdin(Stdio::null());
        let started = std::time::Instant::now();
        let ran = crate::util::output_for(&mut cmd, "python", Some(Duration::from_secs(90)), Duration::from_secs(5));
        let took = started.elapsed().as_secs_f64();
        let report = fs::read_to_string(dir.join("verify.json"));
        let _ = fs::remove_dir_all(&dir);
        let (out, killed) = ran.unwrap();
        assert!(!killed, "verify was still running after 90s: an edge input the original never returns on hung it");
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        let report: Value = serde_json::from_str(&report.unwrap()).unwrap();
        assert_eq!(report["failed"], 0, "{report}");
        assert_eq!(report["edges"], 2, "0 and 1 are kept, -1 is given up on: {report}");
        assert!(took < 30.0, "{took}");
    }

    #[test]
    fn recording_never_breaks_the_app() {
        let Some(python) = ["python3", "python"]
            .into_iter()
            .find(|p| Command::new(p).arg("--version").output().is_ok_and(|o| o.status.success()))
        else {
            eprintln!("no python on PATH, skipping");
            return;
        };
        let dir = std::env::temp_dir().join(format!("fa-recording-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("runner.py"), RUNNER).unwrap();
        fs::write(
            dir.join("tree.py"),
            "from dataclasses import dataclass, field\nfrom typing import Optional\n\n\
             @dataclass\nclass Node:\n    value: int\n    parent: Optional['Node']\n    children: list\n\n\
             @dataclass\nclass P:\n    a: int\n    b: int = field(init=False)\n\n\
             def total(n):\n    return n.value + sum(total(c) for c in n.children)\n",
        )
        .unwrap();
        let check = "import runpy, sys, os, json, tempfile, shutil\n\
                     d = sys.argv[1]; sys.path.insert(0, d)\n\
                     ns = runpy.run_path(os.path.join(d, 'runner.py'))\n\
                     Recorder, enc, Unsupported = ns['Recorder'], ns['enc'], ns['Unsupported']\n\
                     import tree\n\
                     rec = Recorder(10, 0)\n\
                     root = tree.Node(1, None, []); root.children.append(tree.Node(2, root, []))\n\
                     assert rec.wrap(tree.total)(root) == 3, 'a parent back-pointer made the wrapper raise'\n\
                     cyc = []; cyc.append(cyc)\n\
                     assert rec.wrap(len)(cyc) == 1, 'a list that holds itself'\n\
                     deep = []\n\
                     for _ in range(5000): deep = [deep]\n\
                     assert rec.wrap(lambda x: 1)(deep) == 1, 'nested deeper than the recursion limit'\n\
                     assert rec.wrap(lambda x: 7)(tree.P.__new__(tree.P)) == 7, 'a dataclass field that was never set'\n\
                     assert rec.wrap(len)('\\ud800x') == 2, 'a str with a lone surrogate'\n\
                     assert list(rec.wrap(lambda: {'\\ud800': 1})()) == ['\\ud800'], 'one as a result'\n\
                     assert rec.wrap(lambda x: x + 1)(1) == 2\n\
                     assert (rec.calls, rec.skipped, len(rec.kept)) == (7, 6, 1), (rec.calls, rec.skipped, rec.unsupported)\n\
                     for odd in ('\\ud800', cyc, tree.P.__new__(tree.P)):\n\
                     \x20   try:\n\
                     \x20       enc(odd); raise SystemExit('recorded %r' % (odd,))\n\
                     \x20   except (Unsupported, RecursionError): pass\n\
                     rec.kept.append({'args': [float('nan')], 'kwargs': {}, 'result': 1})  # not valid JSON\n\
                     tmp = tempfile.mkdtemp()\n\
                     try:\n\
                     \x20   out, meta = os.path.join(tmp, 'rec.jsonl'), os.path.join(tmp, 'rec.meta.json')\n\
                     \x20   rec.write(out, meta)\n\
                     \x20   with open(out, encoding='utf-8') as f:\n\
                     \x20       assert len([json.loads(l) for l in f]) == 1\n\
                     \x20   with open(meta, encoding='utf-8') as f:\n\
                     \x20       m = json.load(f)\n\
                     finally:\n\
                     \x20   shutil.rmtree(tmp, ignore_errors=True)\n\
                     assert (m['calls'], m['kept'], m['skipped']) == (7, 1, 7), m\n\
                     for why in ('str with lone surrogates', 'dataclass with an unset field', 'value nested too deeply or containing itself'):\n\
                     \x20   assert why in m['unsupported'], m['unsupported']\n";
        let out = Command::new(python).args(["-I", "-c", check]).arg(&dir).output().unwrap();
        let _ = fs::remove_dir_all(&dir);
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    }

    #[test]
    fn bytearrays_are_replayed_as_bytearrays() {
        let Some(python) = ["python3", "python"]
            .into_iter()
            .find(|p| Command::new(p).arg("--version").output().is_ok_and(|o| o.status.success()))
        else {
            eprintln!("no python on PATH, skipping");
            return;
        };
        let runner = std::env::temp_dir().join(format!("fa-runner-bytearray-{}.py", std::process::id()));
        fs::write(&runner, RUNNER).unwrap();
        let check = "import json, random, runpy, sys\n\
                     ns = runpy.run_path(sys.argv[1])\n\
                     enc, dec, edges, small, bigger, variants = (ns[k] for k in ('enc', 'dec', 'edges', 'small', 'bigger', 'variants'))\n\
                     b = bytearray(b'abc')\n\
                     assert enc(b) == {'$bytearray': 'YWJj'} and enc(b'abc') == {'$bytes': 'YWJj'}\n\
                     back = dec(json.loads(json.dumps(enc(b))))\n\
                     assert type(back) is bytearray and back == b, back\n\
                     assert type(dec(json.loads(json.dumps(enc(b'abc'))))) is bytes\n\
                     assert [type(e) for e in edges(b)] == [bytearray] * 3 and edges(b)[1:] == [b'abc\\x00', b'\\xffabc']\n\
                     assert type(small(bytearray(100))) is bytearray and len(small(bytearray(100))) == 64\n\
                     assert type(bigger(b, 4)) is bytearray and len(bigger(b, 4)) == 12\n\
                     assert variants(b, random.Random(0)) and all(type(v) is bytearray for v in variants(b, random.Random(0)))\n";
        let out = Command::new(python).args(["-I", "-c", check]).arg(&runner).output().unwrap();
        let _ = fs::remove_file(&runner);
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    }

    #[test]
    fn decorated_functions_are_blocked_and_still_recorded() {
        let Some(python) = ["python3", "python"]
            .into_iter()
            .find(|p| Command::new(p).arg("--version").output().is_ok_and(|o| o.status.success()))
        else {
            eprintln!("no python on PATH, skipping");
            return;
        };
        let dir = std::env::temp_dir().join(format!("fa-decorated-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("runner.py"), RUNNER).unwrap();
        fs::write(
            dir.join("deco.py"),
            "import functools\nfrom functools import lru_cache\n\n\
             @lru_cache(maxsize=None)\ndef cached(n: int) -> int:\n    return n * 2\n\n\
             @functools.cache\ndef cached2(n: int) -> int:\n    return n * 3\n\n\
             def timed(f):\n    @functools.wraps(f)\n    def inner(*a, **k):\n        return f(*a, **k)\n    return inner\n\n\
             @timed\ndef logged(n: int) -> int:\n    return n + 1\n\n\
             def plain(n: int) -> int:\n    return n - 1\n\n\
             class Text:\n    @staticmethod\n    def lev(a: str) -> int:\n        return len(a)\n\n\
             \x20   @classmethod\n    def make(cls, a: str) -> int:\n        return len(a)\n",
        )
        .unwrap();
        let check = "import ast, runpy, sys, os\n\
                     d = sys.argv[1]; sys.path.insert(0, d)\n\
                     ns = runpy.run_path(os.path.join(d, 'runner.py'))\n\
                     describe, Recorder = ns['describe'], ns['Recorder']\n\
                     f = os.path.join(d, 'deco.py')\n\
                     lines = {n.name: n.lineno for n in ast.walk(ast.parse(open(f).read())) if isinstance(n, ast.FunctionDef)}\n\
                     why = ': the port would replace the decorator too'\n\
                     for name, deco in (('cached', 'lru_cache(maxsize=None)'), ('cached2', 'functools.cache'), ('logged', 'timed')):\n\
                     \x20   info = describe(f, lines[name], name, None, d)\n\
                     \x20   assert info['blockers'] == ['decorated with @' + deco + why] and info['portability'] == 0.0, (name, info['blockers'])\n\
                     for name in ('plain', 'lev', 'make'):\n\
                     \x20   info = describe(f, lines[name], name, None, d)\n\
                     \x20   assert info['blockers'] == [], (name, info['blockers'])\n\
                     import deco\n\
                     rec = Recorder(5, 0)\n\
                     job = {'module': 'deco', 'func': 'cached', 'owner': None}\n\
                     rec.install(job)\n\
                     assert deco.cached(2) == 4 and deco.cached(2) == 4 and rec.calls == 2, 'an lru_cache was not recorded'\n\
                     rec.install(job)  # already wrapped: not twice\n\
                     assert deco.cached(3) == 6 and rec.calls == 3 and len(rec.kept) == 3, (rec.calls, len(rec.kept))\n\
                     rec2 = Recorder(5, 0)\n\
                     rec2.install({'module': 'deco', 'func': 'logged', 'owner': None})\n\
                     assert deco.logged(1) == 2 and rec2.calls == 1, 'a functools.wraps decorator was not recorded'\n";
        let out = Command::new(python).args(["-I", "-c", check]).arg(&dir).output().unwrap();
        let _ = fs::remove_dir_all(&dir);
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    }

    #[test]
    fn resolve_reads_a_non_ascii_interpreter_path_whatever_the_console_encoding() {
        let Some(python) = ["python3", "python"]
            .into_iter()
            .find(|p| Command::new(p).arg("--version").output().is_ok_and(|o| o.status.success()))
        else {
            eprintln!("no python on PATH, skipping");
            return;
        };
        let base = std::env::temp_dir().join(format!("fa-resolve-{}", std::process::id()));
        let venv = base.join("Dánièle").join("venv");
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();
        let made = Command::new(python).args(["-m", "venv", "--without-pip"]).arg(&venv).output();
        if !made.is_ok_and(|o| o.status.success()) {
            eprintln!("can't make a virtualenv here, skipping");
            let _ = fs::remove_dir_all(&base);
            return;
        }
        let venv_python = venv.join(if cfg!(windows) { "Scripts" } else { "bin" }).join(if cfg!(windows) {
            "python.exe"
        } else {
            "python"
        });
        let site = Command::new(&venv_python)
            .args(["-X", "utf8", "-c", "import sysconfig; print(sysconfig.get_path('purelib'))"])
            .output()
            .unwrap();
        let site = PathBuf::from(String::from_utf8_lossy(&site.stdout).trim());
        assert!(site.is_dir(), "no site-packages in the virtualenv: {site:?}");
        // this machine's console is in the ANSI code page, unless Python is told to write UTF-8: the
        // default of a Windows pipe before Python 3.15
        fs::write(
            site.join("sitecustomize.py"),
            "import os, sys\nif not os.environ.get('PYTHONIOENCODING') and os.environ.get('PYTHONUTF8') != '1':\n    sys.stdout.reconfigure(encoding='cp1252')\n",
        )
        .unwrap();
        let resolved = resolve(&venv_python.to_string_lossy(), &[], &base);
        let _ = fs::remove_dir_all(&base);
        let exe = resolved.unwrap();
        assert!(exe.contains("Dánièle"), "the interpreter path came back as {exe}");
    }

    #[test]
    fn spots_python() {
        assert!(is_python("python"));
        assert!(is_python("python3.12"));
        assert!(is_python(".venv/bin/python"));
        assert!(is_python("C:\\Python313\\python.exe"));
        assert!(is_python("py"));
        assert!(!is_python("node"));
    }

    #[test]
    fn utf8_bom_python_file_scans_enables_and_restores_byte_for_byte() {
        let Some(python) = ["python3", "python"]
            .into_iter()
            .find(|p| Command::new(p).arg("--version").output().is_ok_and(|o| o.status.success()))
        else {
            eprintln!("no python on PATH, skipping");
            return;
        };
        let tmp = std::env::temp_dir();
        let tmp = if cfg!(windows) { tmp } else { tmp.canonicalize().unwrap() };
        let dir = tmp.join(format!("fa-py-bom-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let work_bytes = b"\xef\xbb\xbfdef crunch(n: int) -> int:\r\n    t = 0\r\n    for i in range(n):\r\n        t += (i * i) % 97\r\n    return t\r\n";
        fs::write(dir.join("work.py"), work_bytes).unwrap();
        fs::write(
            dir.join("app.py"),
            b"\xef\xbb\xbffrom work import crunch\r\nif __name__ == '__main__':\r\n    print(sum(crunch(500) for _ in range(50)))\r\n",
        )
        .unwrap();
        let scanned = crate::pipeline::scan(&dir, vec![python.into(), "app.py".into()], None).unwrap();
        let h = scanned.hotspots.iter().find(|h| h.name == "crunch").expect("BOM python file should appear in scan");
        assert!(h.portable(), "crunch should be portable, got {:?}", h.blockers);
        crate::pipeline::port(&dir, Some("work.crunch"), 10).unwrap();
        let ctx = Ctx::open(&dir).unwrap();
        let port = &ctx.state.ports["work.crunch"];
        assert!(!port.sources.is_empty(), "verbatim source should be captured for BOM file");
        assert!(!ctx.stale(port), "fresh BOM port must not be reported stale");
        crate::pipeline::enable(&dir, Some("work.crunch"), true).unwrap();
        let enabled_bytes = fs::read(dir.join("work.py")).unwrap();
        assert!(enabled_bytes.starts_with(b"\xef\xbb\xbf"), "enable must preserve UTF-8 BOM");
        assert!(!Ctx::open(&dir).unwrap().stale(port), "enabled BOM port must not be reported stale");
        crate::pipeline::disable(&dir, Some("work.crunch")).unwrap();
        let restored_bytes = fs::read(dir.join("work.py")).unwrap();
        assert_eq!(restored_bytes, work_bytes, "disable must restore BOM file byte for byte");
        let edited = String::from_utf8_lossy(work_bytes).replace("t = 0", "t = 1");
        fs::write(dir.join("work.py"), edited.as_bytes()).unwrap();
        let stale_after_edit = Ctx::open(&dir).unwrap().stale(port);
        let _ = fs::remove_dir_all(&dir);
        assert!(stale_after_edit, "editing first-line BOM function must trigger stale detection");
    }

    struct WorkerEnv {
        python: &'static str,
        dir: PathBuf,
    }

    impl WorkerEnv {
        fn new(tag: &str, files: &[(&str, &str)]) -> Option<Self> {
            let python = ["python3", "python"]
                .into_iter()
                .find(|p| Command::new(p).arg("--version").output().is_ok_and(|o| o.status.success()));
            let Some(python) = python else {
                eprintln!("no python on PATH, skipping");
                return None;
            };
            // macOS's temp folder is a symlink and Python reports the files' real paths; on Windows,
            // canonicalize() would give a \\?\ path Python doesn't use
            let tmp = std::env::temp_dir();
            let tmp = if cfg!(windows) { tmp } else { tmp.canonicalize().unwrap() };
            let dir = tmp.join(format!("fa-{tag}-{}", std::process::id()));
            fs::create_dir_all(dir.join("hook")).unwrap();
            fs::create_dir_all(dir.join("children")).unwrap();
            fs::write(dir.join("hook/sitecustomize.py"), HOOK).unwrap();
            fs::write(dir.join("runner.py"), RUNNER).unwrap();
            for (name, body) in files {
                fs::write(dir.join(name), body).unwrap();
            }
            Some(Self { python, dir })
        }

        fn run(&self, mode: &str, job: Value, extra: &[&str]) {
            let job_path = self.dir.join(format!("job-{mode}.json"));
            let children = self.dir.join("children");
            fs::write(&job_path, job.to_string()).unwrap();
            let _ = fs::remove_dir_all(&children);
            fs::create_dir_all(&children).unwrap();
            let mut cmd = Command::new(self.python);
            cmd.args([
                self.dir.join("runner.py").as_os_str(),
                mode.as_ref(),
                job_path.as_os_str(),
                "--".as_ref(),
                "app.py".as_ref(),
            ])
            .args(extra)
            .current_dir(&self.dir)
            .env("PYTHONPATH", self.dir.join("hook"))
            .env("FAST_ANYTHING_CHILDREN", &children)
            .env("FAST_ANYTHING_RUNNER", self.dir.join("runner.py"))
            .env("FAST_ANYTHING_JOB", &job_path)
            .env("FAST_ANYTHING_MODE", mode);
            let out = cmd.output().unwrap();
            assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        }
    }

    impl Drop for WorkerEnv {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    fn assert_workers_profiled_and_recorded(tag: &str, app: &str) {
        let Some(env) =
            WorkerEnv::new(tag, &[("work.py", "def sq(x: int) -> int:\n    return x * x\n"), ("app.py", app)])
        else {
            return;
        };
        env.run("profile", json!({ "root": env.dir, "out": env.dir.join("profile.json"), "max": 40 }), &[]);
        let profile: Value = serde_json::from_str(&fs::read_to_string(env.dir.join("profile.json")).unwrap()).unwrap();
        let sq = profile["functions"].as_array().unwrap().iter().find(|f| f["name"] == "sq").cloned();
        env.run(
            "record",
            json!({ "module": "work", "func": "sq", "owner": null, "limit": 500,
                    "out": env.dir.join("rec.jsonl"), "meta": env.dir.join("rec.meta.json") }),
            &[],
        );
        let meta: Value = serde_json::from_str(&fs::read_to_string(env.dir.join("rec.meta.json")).unwrap()).unwrap();
        let recorded = fs::read_to_string(env.dir.join("rec.jsonl")).unwrap().lines().count();
        assert_eq!(sq.map(|f| f["ncalls"].clone()), Some(json!(20)), "sq ran 20 times in the workers");
        assert_eq!((meta["calls"].clone(), recorded), (json!(20), 20));
    }

    #[test]
    fn workers_are_profiled_and_recorded() {
        assert_workers_profiled_and_recorded(
            "workers-test",
            "from concurrent.futures import ProcessPoolExecutor\nfrom multiprocessing import get_context\n\
             from work import sq\n\nif __name__ == \"__main__\":\n\
             \x20   with ProcessPoolExecutor(2, mp_context=get_context(\"spawn\")) as pool:\n\
             \x20       print(sum(pool.map(sq, range(20))))\n",
        );
    }

    #[test]
    fn pool_context_manager_workers_are_profiled_and_recorded() {
        assert_workers_profiled_and_recorded(
            "pool-with-test",
            "from multiprocessing import Pool\nfrom work import sq\n\nif __name__ == \"__main__\":\n\
             \x20   with Pool(2) as pool:\n\
             \x20       print(sum(pool.map(sq, range(20))))\n",
        );
    }

    #[cfg(unix)]
    #[test]
    fn forked_pool_workers_are_profiled_and_recorded() {
        // a forked worker starts with the parent's profiler still on (fork isn't the default
        // everywhere: macOS and Python 3.14 use spawn or forkserver)
        assert_workers_profiled_and_recorded(
            "pool-fork-test",
            "from multiprocessing import get_context\nfrom work import sq\n\nif __name__ == \"__main__\":\n\
             \x20   with get_context(\"fork\").Pool(2) as pool:\n\
             \x20       print(sum(pool.map(sq, range(20))))\n",
        );
    }

    #[test]
    fn pool_terminate_does_not_run_queued_tasks_or_hang() {
        let tasks = "import pathlib, time\n\n\
             def sq(x: int) -> int:\n    return x * x\n\n\
             def hold(started_path: str) -> None:\n\
             \x20   pathlib.Path(started_path).write_text('1', encoding='utf-8')\n\
             \x20   time.sleep(1.0)\n\n\
             def side_effect(marker_path: str) -> None:\n\
             \x20   pathlib.Path(marker_path).write_text('ran', encoding='utf-8')\n";
        let app = "import pathlib, sys, time\n\
             from multiprocessing import Pool\n\
             from multiprocessing.pool import Pool as PoolClass, ThreadPool\n\
             from tasks import hold, side_effect, sq\n\n\
             class TrackedPool(PoolClass):\n\
             \x20   close_calls = 0\n\
             \x20   def close(self):\n\
             \x20       TrackedPool.close_calls += 1\n\
             \x20       super().close()\n\n\
             if __name__ == \"__main__\":\n\
             \x20   started, marker = pathlib.Path(sys.argv[1]), pathlib.Path(sys.argv[2])\n\
             \x20   with Pool(1) as pool:\n\
             \x20       pool.apply_async(hold, (str(started),))\n\
             \x20       pool.apply_async(side_effect, (str(marker),))\n\
             \x20       deadline = time.monotonic() + 10\n\
             \x20       while not started.exists() and time.monotonic() < deadline:\n\
             \x20           time.sleep(0.02)\n\
             \x20       assert started.exists(), 'worker did not start blocking task'\n\
             \x20   assert not marker.exists(), 'queued task ran after terminate'\n\
             \x20   with TrackedPool(2) as pool:\n\
             \x20       assert pool.map(sq, range(4)) == [0, 1, 4, 9]\n\
             \x20   assert TrackedPool.close_calls == 0, 'terminate must not call subclass close()'\n\
             \x20   with ThreadPool(2) as pool:\n\
             \x20       assert pool.map(sq, range(4)) == [0, 1, 4, 9]\n\
             \x20   with Pool(2) as pool:\n\
             \x20       res = pool.apply_async(sq, (5,))\n\
             \x20       pool.close()\n\
             \x20       assert res.get() == 25\n\
             \x20   t1 = time.monotonic()\n\
             \x20   with Pool(1, initializer=time.sleep, initargs=(30,)) as pool:\n\
             \x20       pass\n\
             \x20   assert time.monotonic() - t1 < 10, 'terminate hung on stuck initializer'\n";
        let Some(env) = WorkerEnv::new("pool-term-test", &[("tasks.py", tasks), ("app.py", app)]) else {
            return;
        };
        let started = env.dir.join("started.txt");
        let marker = env.dir.join("marker.txt");
        env.run(
            "profile",
            json!({ "root": env.dir, "out": env.dir.join("profile.json"), "max": 40 }),
            &[started.to_str().unwrap(), marker.to_str().unwrap()],
        );
        assert!(!marker.exists(), "queued task must not execute after terminate");
    }

    #[test]
    fn package_reexports_are_recorded() {
        let Some(python) = ["python3", "python"]
            .into_iter()
            .find(|p| Command::new(p).arg("--version").output().is_ok_and(|o| o.status.success()))
        else {
            eprintln!("no python on PATH, skipping");
            return;
        };
        let tmp = std::env::temp_dir();
        let tmp = if cfg!(windows) { tmp } else { tmp.canonicalize().unwrap() };
        let base = tmp.join(format!("fa-py-reexport-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);

        // 1. Package __init__.py re-exports function directly and under an alias; nested subpackage re-exports too.
        let d1 = base.join("pkg-func");
        fs::create_dir_all(d1.join("mypkg/sub")).unwrap();
        fs::write(d1.join("mypkg/__init__.py"), "from .sub import crunch, crunch as compute\n").unwrap();
        fs::write(d1.join("mypkg/sub/__init__.py"), "from .core import crunch\n").unwrap();
        fs::write(
            d1.join("mypkg/sub/core.py"),
            "def crunch(n: int) -> int:\n    return sum((i * i) % 97 for i in range(n))\n",
        )
        .unwrap();
        fs::write(
            d1.join("app.py"),
            "import mypkg\nfrom mypkg import crunch\n\
             if __name__ == '__main__':\n\
             \x20   print(sum(crunch(100) + mypkg.compute(100) for _ in range(15)))\n",
        )
        .unwrap();
        let scanned = crate::pipeline::scan(&d1, vec![python.into(), "app.py".into()], None).unwrap();
        let h = scanned
            .hotspots
            .iter()
            .find(|h| h.id == "mypkg.sub.core.crunch")
            .unwrap_or_else(|| panic!("missing mypkg.sub.core.crunch; got {:?}", scanned.hotspots));
        assert!(h.portable(), "crunch should be portable, got {:?}", h.blockers);
        let ported = crate::pipeline::port(&d1, Some("mypkg.sub.core.crunch"), 100).unwrap();
        assert_eq!(ported.calls_seen, 30, "both direct and aliased re-exports must be recorded");
        assert_eq!(ported.recorded, 30);

        // 2. Package __init__.py re-exports a @staticmethod and @classmethod as top-level callables.
        // 2. Re-exported @staticmethod, @classmethod, subclass @classmethod, plus unloaded LazyLoader
        //    and hostile ModuleType subclasses in sys.modules must not crash or trigger lazy imports.
        let d2 = base.join("pkg-methods");
        fs::create_dir_all(d2.join("textpkg")).unwrap();
        fs::write(
            d2.join("textpkg/__init__.py"),
            "import importlib.util, sys, types\n\
             from .ops import Ops, SubOps\n\
             score_s = Ops.score_s\n\
             score_c = Ops.score_c\n\
             sub_c = SubOps.score_c\n\n\
             # Unloaded lazy module whose execution would fail if touched during Recorder.install.\n\
             _lazy_spec = importlib.util.spec_from_loader(\n\
             \x20   'textpkg._never_load',\n\
             \x20   importlib.util.LazyLoader(\n\
             \x20       type('_Loader', (), {\n\
             \x20           'create_module': staticmethod(lambda spec: None),\n\
             \x20           'exec_module': staticmethod(lambda mod: (_ for _ in ()).throw(RuntimeError('lazy loaded'))),\n\
             \x20       })()\n\
             \x20   ),\n\
             )\n\
             _lazy_mod = importlib.util.module_from_spec(_lazy_spec)\n\
             _lazy_spec.loader.exec_module(_lazy_mod)\n\
             sys.modules['textpkg._never_load'] = _lazy_mod\n\n\
             # ModuleType subclass with raising __dict__ property and another with raising __setattr__.\n\
             class _BadDict(types.ModuleType):\n\
             \x20   @property\n\
             \x20   def __dict__(self):\n\
             \x20       raise RuntimeError('dict boom')\n\
             sys.modules['textpkg._bad_dict'] = _BadDict('textpkg._bad_dict')\n\n\
             class _FrozenMod(types.ModuleType):\n\
             \x20   def __setattr__(self, k, v):\n\
             \x20       raise RuntimeError('frozen')\n\
             _frozen = _FrozenMod('textpkg._frozen')\n\
             types.ModuleType.__dict__['__dict__'].__get__(_frozen, types.ModuleType)['alias'] = Ops.score_s\n\
             sys.modules['textpkg._frozen'] = _frozen\n",
        )
        .unwrap();
        fs::write(
            d2.join("textpkg/ops.py"),
            "class Ops:\n\
             \x20   @staticmethod\n\
             \x20   def score_s(n: int) -> int:\n\
             \x20       return sum((i * 3) % 97 for i in range(n))\n\n\
             \x20   @classmethod\n\
             \x20   def score_c(cls, n: int) -> int:\n\
             \x20       return sum((i * 5) % 97 for i in range(n))\n\n\
             class SubOps(Ops):\n\
             \x20   pass\n",
        )
        .unwrap();
        fs::write(
            d2.join("app.py"),
            "from textpkg import score_s, score_c, sub_c\n\
             if __name__ == '__main__':\n\
             \x20   print(sum(score_s(100) + score_c(100) + sub_c(100) for _ in range(10)))\n",
        )
        .unwrap();
        crate::pipeline::scan(&d2, vec![python.into(), "app.py".into()], None).unwrap();
        let p_s = crate::pipeline::port(&d2, Some("textpkg.ops.Ops.score_s"), 50).unwrap();
        assert_eq!(p_s.calls_seen, 10, "re-exported staticmethod must be recorded");
        let p_c = crate::pipeline::port(&d2, Some("textpkg.ops.Ops.score_c"), 50).unwrap();
        assert_eq!(p_c.calls_seen, 20, "re-exported classmethod and subclass classmethod must both be recorded");

        // 3. Multiprocessing spawned workers using a package re-export are also recorded.
        let d3 = base.join("pkg-mp");
        fs::create_dir_all(d3.join("w")).unwrap();
        fs::write(d3.join("w/__init__.py"), "from .core import sq\n").unwrap();
        fs::write(d3.join("w/core.py"), "def sq(x: int) -> int:\n    return x * x\n").unwrap();
        fs::write(
            d3.join("app.py"),
            "from concurrent.futures import ProcessPoolExecutor\n\
             from multiprocessing import get_context\n\
             from w import sq\n\
             if __name__ == '__main__':\n\
             \x20   with ProcessPoolExecutor(2, mp_context=get_context('spawn')) as pool:\n\
             \x20       print(sum(pool.map(sq, range(12))))\n",
        )
        .unwrap();
        crate::pipeline::scan(&d3, vec![python.into(), "app.py".into()], None).unwrap();
        let p_mp = crate::pipeline::port(&d3, Some("w.core.sq"), 50).unwrap();
        assert_eq!(p_mp.calls_seen, 12, "re-exported function in spawned workers must be recorded");

        let _ = fs::remove_dir_all(&base);
    }
}
