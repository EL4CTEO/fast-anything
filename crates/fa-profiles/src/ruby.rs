//! Ruby backend. No Ruby headers or libclang needed: the port is a plain Rust library with a
//! C entry point that takes and returns JSON, called through Ruby's built-in Fiddle.
//! The same bridge works for any language that can call C.

use crate::backend::{self, Profile, Recording};
use crate::hotspot::{Hotspot, Param};
use crate::native::{cargo_toml, snake};
use crate::python::DISABLE_ENV;
use crate::state::{Ctx, Port, Verify};
use crate::util::{combined, forward_slashes, output, relative, slug, tail};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::Duration;

const RUNNER: &str = include_str!("ruby/runner.rb");
const RECORDER: &str = include_str!("ruby/recorder.rb");
const GUARDS: &[&str] = &["if__FILE__==$0", "if$0==__FILE__", "if__FILE__==$PROGRAM_NAME", "if$PROGRAM_NAME==__FILE__"];

pub fn is_ruby(program: &str) -> bool {
    let stem = crate::util::program_stem(program);
    stem == "ruby"
}

pub fn resolve(program: &str, root: &Path) -> Result<String> {
    let prog = if program.contains(['/', '\\']) { root.join(program) } else { PathBuf::from(program) };
    let out = output(Command::new(&prog).args(["-e", "puts RbConfig.ruby, RUBY_VERSION"]).current_dir(root), "ruby")?;
    ensure!(out.status.success(), "{program} failed:\n{}", tail(&combined(&out), 5));
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    let mut lines = text.lines();
    let exe = lines.next().unwrap_or_default().trim().to_string();
    let version: Vec<u32> = lines.next().unwrap_or_default().split('.').filter_map(|s| s.parse().ok()).collect();
    ensure!(version.as_slice() >= &[3, 3][..], "Ruby 3.3 or newer is needed (found {version:?})");
    Ok(exe)
}

fn main_guard(text: &str) -> Option<usize> {
    backend::line_starting(text, GUARDS)
}

fn runner(ctx: &Ctx, ruby: &str, mode: &str, job: Value, app_args: &[String]) -> Result<Output> {
    runner_for(ctx, ruby, mode, job, app_args, None)
}

/// runner, stopping the run from outside after `limit` (the app may not stop on Interrupt).
fn runner_for(
    ctx: &Ctx,
    ruby: &str,
    mode: &str,
    job: Value,
    app_args: &[String],
    limit: Option<Duration>,
) -> Result<Output> {
    let script = ctx.fast.join("runner.rb");
    fs::write(&script, RUNNER)?;
    fs::write(ctx.fast.join("recorder.rb"), RECORDER)?;
    let job_path = ctx.fast.join(format!("job-{mode}.json"));
    fs::write(&job_path, serde_json::to_vec_pretty(&job)?)?;
    let (out, killed) = crate::util::output_for(
        Command::new(ruby)
            .arg(&script)
            .arg(mode)
            .arg(&job_path)
            .arg("--")
            .args(app_args)
            .current_dir(&ctx.root)
            .stdin(Stdio::null()),
        "ruby",
        limit,
        Duration::from_secs(10),
    )?;
    ensure!(!killed, "the app was still running 15s after --duration: does it stop on Ctrl+C?");
    if !out.status.success() {
        bail!("the ruby {mode} step failed ({}):\n{}", out.status, tail(&combined(&out), 30));
    }
    Ok(out)
}

/// `duration`: interrupt the app after that many seconds (servers and GUIs that run until closed).
pub fn profile(ctx: &Ctx, ruby: &str, args: &[String], duration: Option<f64>) -> Result<Profile> {
    let result = ctx.fast.join("profile.json");
    let job = json!({ "root": ctx.root, "out": result, "duration": duration });
    let run = runner_for(ctx, ruby, "profile", job, args, duration.map(|d| Duration::from_secs_f64(d + 15.0)))?;
    let profile: Profile = serde_json::from_str(&fs::read_to_string(&result)?).context("reading the profile")?;
    Ok(profile.printed(&run))
}

fn owner(hs_owner: Option<&str>) -> &str {
    hs_owner.unwrap_or("Object")
}

/// Ruby source for a lambda that takes the method's parameters (`a, b = 2, *xs, scale: 1`) and
/// returns their values in order (`[a, b, xs, scale]`): run with instance_exec, it binds a call's
/// arguments the way the method does. Made in the method's module, so defaults see its constants.
fn binder(hs_owner: Option<&str>, params: &[Param]) -> String {
    let list: Vec<String> = params
        .iter()
        .map(|p| match (&p.default, p.kwonly, p.splat) {
            (_, _, true) => format!("*{}", p.name),
            (Some(d), true, _) => format!("{}: {d}", p.name),
            (None, true, _) => format!("{}:", p.name),
            (Some(d), false, _) => format!("{} = {d}", p.name),
            (None, false, _) => p.name.clone(),
        })
        .collect();
    let names: Vec<&str> = params.iter().map(|p| p.name.as_str()).collect();
    let code = format!("->({}) {{ [{}] }}", list.join(", "), names.join(", "));
    let base = owner(hs_owner).trim_end_matches(".singleton_class");
    format!("{base}.class_eval('{}')", code.replace('\\', "\\\\").replace('\'', "\\'"))
}

/// Wrap the method for one run: a line appended to its file (or put before the entry script's
/// "if __FILE__ == $0" block) hands it to the preloaded recorder. The file is restored afterwards.
pub fn record(ctx: &Ctx, ruby: &str, args: &[String], hs: &Hotspot, out: &Path, limit: usize) -> Result<Recording> {
    let file = ctx.root.join(&hs.file);
    let original = fs::read_to_string(&file).with_context(|| format!("reading {}", hs.file))?;
    let backup_dir = ctx.fast.join("backup");
    fs::create_dir_all(&backup_dir)?;
    let backup = backup_dir.join(slug(&hs.file));
    fs::write(&backup, &original)?;
    let line = format!(
        "$__fast_anything_wrap&.call({}, :{}, {})",
        owner(hs.owner.as_deref()),
        hs.name,
        binder(hs.owner.as_deref(), &hs.params)
    );
    let id = format!("recording {}", hs.id);
    let patched = if hs.module.as_deref() == Some("__main__") {
        backend::insert_marked(&original, "#", &id, &line, main_guard)
    } else {
        backend::append_marked(&original, "#", &id, &line)
    };
    fs::write(&file, patched)?;
    let recorder = ctx.fast.join("recorder.rb");
    fs::write(&recorder, RECORDER)?;
    let meta = out.with_extension("meta.json");
    let run = output(
        Command::new(ruby)
            .arg(format!("-r{}", recorder.display()))
            .args(args)
            .current_dir(&ctx.root)
            .env("FAST_ANYTHING_RECORD_OUT", out)
            .env("FAST_ANYTHING_RECORD_META", &meta)
            .env("FAST_ANYTHING_RECORD_LIMIT", limit.to_string())
            .env(DISABLE_ENV, "1")
            .stdin(Stdio::null()),
        "ruby",
    );
    fs::write(&file, &original)
        .with_context(|| format!("restoring {} (a copy is in {})", hs.file, backup.display()))?;
    let _ = fs::remove_file(&backup);
    let run = run?;
    ensure!(run.status.success(), "the app failed while recording ({}):\n{}", run.status, tail(&combined(&run), 30));
    serde_json::from_str(&fs::read_to_string(&meta)?).context("reading the recording summary")
}

// ------------------------------------------------------------------ the crate (C ABI, JSON in/out)

/// A Ruby default value as JSON, if it's a simple literal.
pub fn default_json(value: &str) -> Option<String> {
    let v = value.trim();
    Some(match v {
        "nil" => "null".into(),
        "true" | "false" | "[]" | "{}" => v.into(),
        _ if v.replace('_', "").parse::<i64>().is_ok() => v.replace('_', ""),
        _ if v.parse::<f64>().is_ok() => v.into(),
        _ if v.len() >= 2
            && ((v.starts_with('"') && v.ends_with('"')) || (v.starts_with('\'') && v.ends_with('\''))) =>
        {
            serde_json::to_string(&v[1..v.len() - 1]).ok()?
        }
        _ => return None,
    })
}

pub fn port_rs(hs: &Hotspot, port: &Port) -> String {
    let params: Vec<String> = hs.params.iter().map(|p| format!("{}: serde_json::Value", snake(&p.name))).collect();
    format!(
        "//! Rust port of {id} ({file}:{line}), generated by fast-anything.\n\
         //! Replace the todo!() with a faithful, fast port, and the serde_json::Value types with real ones:\n\
         //! Integer -> i64, Float -> f64, String -> String, Array -> Vec<_>, Hash -> HashMap<String, _>, nil -> Option<_>.\n\
         //! Return Err(message) where Ruby would raise. Check it with:  fast-anything verify {id}\n\n\
         #[allow(unused_variables)]\n\
         pub fn {func}({params}) -> Result<serde_json::Value, String> {{\n    todo!(\"port {id}\")\n}}\n",
        id = port.id,
        file = hs.file,
        line = hs.line,
        func = snake(&hs.name),
        params = params.join(", "),
    )
}

fn sample_calls(path: &Path, func: &str, n: usize) -> Vec<String> {
    let Ok(text) = fs::read_to_string(path) else { return vec![] };
    let clip = |s: String, n: usize| {
        if s.chars().count() <= n { s } else { format!("{}…", s.chars().take(n - 1).collect::<String>()) }
    };
    text.lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .take(n)
        .map(|case| {
            let args: Vec<String> =
                case["args"].as_array().map(|a| a.iter().map(|v| v.to_string()).collect()).unwrap_or_default();
            let outcome = match case.get("raises") {
                Some(e) => format!("raises {}", e.as_str().unwrap_or("an error")),
                None => case["result"].to_string(),
            };
            format!("{}  ->  {}", clip(format!("{func}({})", args.join(", ")), 110), clip(outcome, 60))
        })
        .collect()
}

pub fn task_md(hs: &Hotspot, helpers: &[Hotspot], port: &Port, crate_dir: &Path, held_out: usize) -> String {
    let fence = "```";
    let samples = sample_calls(&crate_dir.join("recordings.jsonl"), &hs.name, 8).join("\n");
    let mut helper_md = String::new();
    if !hs.calls.is_empty() {
        helper_md.push_str("## Helpers it calls\n\nPort these as private Rust functions in src/port.rs (they stay in Ruby for everyone else).\n\n");
        for name in &hs.calls {
            match helpers.iter().find(|h| &h.name == name) {
                Some(h) => helper_md.push_str(&format!("{fence}ruby\n{}\n{fence}\n\n", h.source)),
                None => helper_md.push_str(&format!("- `{name}`: read it in {}\n", hs.file)),
            }
        }
    }
    format!(
        "# Port `{id}` to Rust\n\n\
You're in a Rust crate fast-anything generated for this: `{dir}`.\n\
Write `{func}` in `src/port.rs` so it behaves **exactly** like the Ruby below, and runs fast.\n\
`src/lib.rs` is generated glue (JSON in, JSON out through a C entry point): don't edit it.\n\
Only edit files in this folder. Don't touch the Ruby project.\n\n\
## The original ({file}:{line})\n\n{fence}ruby\n{source}\n{fence}\n\n\
{helper_md}\
## Real calls\n\n\
fast-anything recorded {recorded} real calls (out of {seen} while the app ran). Arguments arrive as JSON. A few:\n\n{fence}\n{samples}\n{fence}\n\n{held}\
## Rules\n\n\
- Same result for every input, edge cases included: empty input, zero, negatives, NaN and infinity, non-ASCII text, very long input. verify tests these too.\n\
- Floats must match within 1e-9 of their size (or of the largest value in the same Array), and zeros keep their sign: -0.0 is not 0.0. Keep the same order of float operations.\n\
- `.sum()` of an empty float iterator is -0.0 in Rust: start float sums with `fold(0.0, |a, x| a + x)`.\n\
- Change the `serde_json::Value` parameter and return types to concrete ones: they're deserialized for you.\n\
- Ruby strings index by character: use `.chars()` (or bytes only after checking `is_ascii()`).\n\
- Ruby Integers don't overflow. `i64` is fine unless the recorded values are bigger. Keep Integer vs Float as Ruby has it.\n\
- Hash keys arrive as strings; return `Err(message)` where Ruby would raise.\n\
- Make it fast: no needless allocation, borrow, `with_capacity`, fast paths for common cases.\n\
- Keep the function name.\n\n\
## Check\n\n\
Run `cargo check` here. Then fast-anything builds the crate in release mode and replays all recorded calls against it\n\
(`fast-anything verify {id}`).\n",
        id = port.id,
        dir = crate_dir.display(),
        func = hs.name,
        file = hs.file,
        line = hs.line,
        source = hs.source,
        recorded = port.recorded.saturating_sub(held_out),
        held = backend::held_out_note(held_out),
        seen = crate::util::thousands(port.calls_seen),
    )
}

pub fn scaffold(ctx: &Ctx, hs: &Hotspot, helpers: &[Hotspot], port: &Port) -> Result<String> {
    let dir = ctx.crate_dir(port);
    fs::create_dir_all(dir.join("src"))?;
    fs::create_dir_all(dir.join(".cargo"))?;
    fs::write(dir.join("Cargo.toml"), cargo_toml(port))?;
    fs::write(dir.join(".cargo/config.toml"), backend::CARGO_CONFIG)?;
    fs::write(dir.join("src/lib.rs"), crate::native::glue_rs(hs, port, default_json, Some(crate::native::FLOATS)))?;
    let body = dir.join("src/port.rs");
    if !body.exists() {
        fs::write(&body, port_rs(hs, port))?;
    }
    let task = task_md(hs, helpers, port, &dir, ctx.held_out(port));
    fs::write(dir.join("TASK.md"), &task)?;
    Ok(task)
}

pub fn verify(ctx: &Ctx, port: &Port) -> Result<Verify> {
    let ruby = ctx.runtime()?;
    let replay = backend::replay(ctx, port)?;
    let out = replay.out;
    let (_, lib) = backend::Lang::Ruby.artifact(&port.ext);
    let job = json!({
        "lib": ctx.lib_dir().join(lib), "func": port.func, "owner": owner(port.owner.as_deref()),
        "module_file": ctx.root.join(&port.file), "cases": replay.cases, "held_out": replay.held_out, "out": out, "budget": 0.5,
    });
    runner(ctx, ruby, "verify", job, &[])?;
    let mut v: Verify = serde_json::from_str(&fs::read_to_string(&out)?).context("reading verify results")?;
    v.built = true;
    Ok(v)
}

// ------------------------------------------------------------------ the shim

pub fn shim(port: &Port, params: &[Param], lib_rel: &str) -> String {
    let owner = owner(port.owner.as_deref());
    let name = &port.func;
    let mut lines = vec![
        "# Uses the verified Rust port. FAST_ANYTHING_DISABLE=1 runs the Ruby above instead.".to_string(),
        format!("# Undo with:  fast-anything disable {}", port.id),
        "unless ENV[\"FAST_ANYTHING_DISABLE\"]".to_string(),
        "  begin".to_string(),
        "    require \"fiddle\"".to_string(),
        "    require \"json\"".to_string(),
        format!("    -> {{\n      lib = Fiddle.dlopen(File.expand_path(\"{lib_rel}\", __dir__))"),
        "      call = Fiddle::Function.new(lib[\"fa_call\"], [Fiddle::TYPE_VOIDP, Fiddle::TYPE_SIZE_T, Fiddle::TYPE_VOIDP], Fiddle::TYPE_VOIDP)".to_string(),
        "      free = Fiddle::Function.new(lib[\"fa_free\"], [Fiddle::TYPE_VOIDP, Fiddle::TYPE_SIZE_T], Fiddle::TYPE_VOID)".to_string(),
        "      # NaN and infinity, which JSON has no numbers for, travel as {\"$float\" => name}".to_string(),
        "      floats = { \"NaN\" => Float::NAN, \"Infinity\" => Float::INFINITY, \"-Infinity\" => -Float::INFINITY }".to_string(),
        "      wire = lambda do |v|".to_string(),
        "        case v".to_string(),
        "        when Float then v.finite? ? v : { \"$float\" => v.to_s }".to_string(),
        "        when Array then v.map(&wire)".to_string(),
        "        when Hash then v.transform_values(&wire)".to_string(),
        "        else v".to_string(),
        "        end".to_string(),
        "      end".to_string(),
        "      unwire = lambda do |v|".to_string(),
        "        case v".to_string(),
        "        when Array then v.map(&unwire)".to_string(),
        "        when Hash then v.size == 1 && floats.key?(v[\"$float\"]) ? floats[v[\"$float\"]] : v.transform_values(&unwire)".to_string(),
        "        else v".to_string(),
        "        end".to_string(),
        "      end".to_string(),
        format!("      bind = {}", binder(port.owner.as_deref(), params)),
        format!("      {owner}.send(:define_method, :{name}) do |*args, **kw|"),
        "        values = instance_exec(*args, **kw, &bind)".to_string(),
        "        input = begin".to_string(),
        "          JSON.generate(values)".to_string(),
        "        rescue JSON::GeneratorError".to_string(),
        "          JSON.generate(wire.(values))".to_string(),
        "        end".to_string(),
        "        size = Fiddle::Pointer.malloc(Fiddle::SIZEOF_SIZE_T, Fiddle::RUBY_FREE)".to_string(),
        "        out = call.call(input, input.bytesize, size)".to_string(),
        "        len = size[0, Fiddle::SIZEOF_SIZE_T].unpack1(\"J\")".to_string(),
        "        text = out[0, len].force_encoding(Encoding::UTF_8)".to_string(),
        "        reply = JSON.parse(text)".to_string(),
        "        reply = unwire.(reply) if text.include?('\"$float\"')".to_string(),
        "        free.call(out, len)".to_string(),
        "        raise reply[\"error\"] if reply.key?(\"error\")".to_string(),
        "        reply[\"ok\"]".to_string(),
        "      end".to_string(),
    ];
    if owner == "Object" {
        lines.push(format!("      Object.send(:private, :{name})"));
    }
    lines.extend([
        "    }.call".to_string(),
        "  rescue LoadError, Fiddle::DLError".to_string(),
        "  end".to_string(),
        "end".to_string(),
    ]);
    lines.join("\n")
}

pub fn enable(ctx: &Ctx, port: &Port) -> Result<()> {
    let file = ctx.root.join(&port.file);
    let text = fs::read_to_string(&file).with_context(|| format!("reading {}", port.file))?;
    let from = file.parent().context("file has no folder")?;
    let (_, lib) = backend::Lang::Ruby.artifact(&port.ext);
    let rel = forward_slashes(&relative(from, &ctx.lib_dir().join(lib)));
    let hs = ctx
        .state
        .hotspots
        .iter()
        .find(|h| h.id == port.id)
        .with_context(|| format!("{} isn't in the last scan", port.id))?;
    let block = shim(port, &hs.params, &rel);
    let patched = if port.module == "__main__" {
        backend::insert_marked(&text, "#", &port.id, &block, main_guard)
    } else {
        backend::append_marked(&text, "#", &port.id, &block)
    };
    fs::write(&file, patched).with_context(|| format!("writing {}", port.file))
}

pub fn disable(ctx: &Ctx, port: &Port) -> Result<()> {
    let file = ctx.root.join(&port.file);
    let text = fs::read_to_string(&file).with_context(|| format!("reading {}", port.file))?;
    fs::write(&file, backend::strip_marked(&text, "#", &port.id)).with_context(|| format!("writing {}", port.file))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duration_stops_an_app_that_runs_until_closed() {
        if !Command::new("ruby").arg("-v").output().is_ok_and(|o| o.status.success()) {
            eprintln!("no ruby on PATH, skipping");
            return;
        }
        let tmp = std::env::temp_dir();
        // macOS's temp folder is behind a symlink; the profile has the real paths
        let tmp = if cfg!(windows) { tmp } else { tmp.canonicalize().unwrap() };
        let dir = tmp.join(format!("fa-ruby-duration-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        // a server's shape: some work, then a long blocking wait
        let app = "def work(n)\n  (0...n).sum { |i| i * i % 7 }\nend\n\nif __FILE__ == $0\n  3.times { work(200_000) }\n  sleep 3600\nend\n";
        fs::write(dir.join("app.rb"), app).unwrap();
        let ctx = Ctx::open(&dir).unwrap();
        let p = profile(&ctx, "ruby", &["app.rb".into()], Some(1.0));
        let _ = fs::remove_dir_all(&dir);
        let p = p.unwrap();
        assert!(p.functions.iter().any(|f| f.name == "work" && f.ncalls == 3), "{:?}", p.functions);
        assert!((0.9..10.0).contains(&p.wall), "{}", p.wall);
    }

    #[test]
    fn splat_and_keyword_arguments_are_bound_like_the_method_binds_them() {
        let Ok(ruby) = resolve("ruby", Path::new(".")) else {
            eprintln!("no Ruby 3.3+ on PATH, skipping");
            return;
        };
        let tmp = std::env::temp_dir();
        // macOS's temp folder is behind a symlink; the profile has the real paths
        let tmp = if cfg!(windows) { tmp } else { tmp.canonicalize().unwrap() };
        let dir = tmp.join(format!("fa-rb-splat-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let lib = "module Score\n  SCALE = 3\n\n  def self.score(word, *weights, scale: SCALE, bonus: 0)\n    total = 0\n    200.times { total += word.length * (weights.sum + bonus) * scale }\n    total\n  end\nend\n";
        let app = "require_relative \"score\"\n\nt = 0\n2000.times { t += Score.score(\"ab\", 1, 2) + Score.score(\"c\", bonus: 1) + Score.score(\"d\", 4, scale: 2) }\nputs t\n";
        fs::write(dir.join("score.rb"), lib).unwrap();
        fs::write(dir.join("app.rb"), app).unwrap();
        let ctx = Ctx::open(&dir).unwrap();
        let run = || {
            let p = profile(&ctx, &ruby, &["app.rb".into()], None)?;
            let f = p.functions.iter().find(|f| f.name == "score").context("no score in the profile")?.clone();
            let hs = Hotspot {
                id: "score.Score.score".into(),
                file: "score.rb".into(),
                name: "score".into(),
                module: Some("score".into()),
                owner: f.owner.clone(),
                params: f.params.clone(),
                ..Hotspot::default()
            };
            let out = dir.join("cases.jsonl");
            record(&ctx, &ruby, &["app.rb".into()], &hs, &out, 50)?;
            let cases = fs::read_to_string(&out)?;
            // the binder the shim uses, on its own
            let bind = binder(hs.owner.as_deref(), &hs.params);
            let script = format!(
                "require \"json\"\nrequire_relative \"score\"\nbind = {bind}\nputs JSON.generate([Score.instance_exec(\"c\", bonus: 1, &bind), Score.instance_exec(\"d\", 4, 5, &bind)])\n"
            );
            fs::write(dir.join("bind.rb"), script)?;
            let bound = output(Command::new(&ruby).arg("bind.rb").current_dir(&dir), "ruby")?;
            anyhow::Ok((f, cases, bound))
        };
        let got = run();
        let _ = fs::remove_dir_all(&dir);
        let (f, cases, bound) = got.unwrap();
        assert!(f.blockers.is_empty(), "{:?}", f.blockers);
        let shape: Vec<_> =
            f.params.iter().map(|p| (p.name.as_str(), p.default.as_deref(), p.kwonly, p.splat)).collect();
        assert_eq!(
            shape,
            [
                ("word", None, false, false),
                ("weights", None, false, true),
                ("scale", Some("SCALE"), true, false),
                ("bonus", Some("0"), true, false)
            ]
        );
        let args: std::collections::BTreeSet<String> =
            cases.lines().map(|l| serde_json::from_str::<Value>(l).unwrap()["args"].to_string()).collect();
        assert_eq!(
            args.into_iter().collect::<Vec<_>>(),
            [r#"["ab",[1,2],3,0]"#, r#"["c",[],3,1]"#, r#"["d",[4],2,0]"#],
            "{cases}"
        );
        assert!(cases.lines().all(|l| !l.contains("raises")), "{cases}");
        assert_eq!(
            String::from_utf8_lossy(&bound.stdout).trim(),
            r#"[["c",[],3,1],["d",[4,5],3,0]]"#,
            "{}",
            combined(&bound)
        );
    }

    #[test]
    fn same_named_methods_in_one_file_are_profiled_apart() {
        let Ok(ruby) = resolve("ruby", Path::new(".")) else {
            eprintln!("no Ruby 3.3+ on PATH, skipping");
            return;
        };
        let tmp = std::env::temp_dir();
        // macOS's temp folder is behind a symlink; the profile has the real paths
        let tmp = if cfg!(windows) { tmp } else { tmp.canonicalize().unwrap() };
        let dir = tmp.join(format!("fa-rb-samename-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let lib = "module Fast\n  def self.call(x)\n    x + 1\n  end\nend\n\nclass Slow\n  def call(n)\n    (0...n).sum { |i| i * i % 7 }\n  end\nend\n";
        let app = "require_relative \"lib\"\n\nt = 0\n200.times { |i| t += Fast.call(i) }\n20.times { t += Slow.new.call(20_000) }\nputs t\n";
        fs::write(dir.join("lib.rb"), lib).unwrap();
        fs::write(dir.join("app.rb"), app).unwrap();
        let ctx = Ctx::open(&dir).unwrap();
        let p = profile(&ctx, &ruby, &["app.rb".into()], None);
        let _ = fs::remove_dir_all(&dir);
        let p = p.unwrap();
        let mut calls: Vec<_> = p
            .functions
            .iter()
            .filter(|f| f.name == "call")
            .map(|f| (f.line, f.ncalls, f.blockers.is_empty()))
            .collect();
        calls.sort();
        // Fast.call (portable) and Slow#call (an instance method) are two rows, not one
        assert_eq!(calls, [(2, 200, true), (8, 20, false)], "{:?}", p.functions);
    }

    #[test]
    fn unseeded_shuffle_and_sample_are_not_deterministic() {
        let Ok(ruby) = resolve("ruby", Path::new(".")) else {
            eprintln!("no Ruby 3.3+ on PATH, skipping");
            return;
        };
        let tmp = std::env::temp_dir();
        // macOS's temp folder is behind a symlink; the profile has the real paths
        let tmp = if cfg!(windows) { tmp } else { tmp.canonicalize().unwrap() };
        let dir = tmp.join(format!("fa-rb-shuffle-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let lib = "def pick(items)\n  items.shuffle.first\nend\n\ndef pick_seeded(items, rng)\n  items.shuffle(random: rng).first\nend\n";
        let app = "require_relative \"lib\"\n\nt = 0\n200.times { t += pick([1, 2, 3]) + pick_seeded([1, 2, 3], Random.new(1)) }\nputs t\n";
        fs::write(dir.join("lib.rb"), lib).unwrap();
        fs::write(dir.join("app.rb"), app).unwrap();
        let ctx = Ctx::open(&dir).unwrap();
        let p = profile(&ctx, &ruby, &["app.rb".into()], None);
        let _ = fs::remove_dir_all(&dir);
        let p = p.unwrap();
        let blockers = |name: &str| p.functions.iter().find(|f| f.name == name).map(|f| f.blockers.clone());
        assert_eq!(blockers("pick"), Some(vec!["not deterministic: items.shuffle".to_string()]), "{:?}", p.functions);
        assert_eq!(blockers("pick_seeded"), Some(vec![]), "{:?}", p.functions);
    }

    #[test]
    fn scan_applies_the_ruby_options_that_change_what_loads() {
        let Ok(ruby) = resolve("ruby", Path::new(".")) else {
            eprintln!("no Ruby 3.3+ on PATH, skipping");
            return;
        };
        let tmp = std::env::temp_dir();
        // macOS's temp folder is behind a symlink; the profile has the real paths
        let tmp = if cfg!(windows) { tmp } else { tmp.canonicalize().unwrap() };
        let dir = tmp.join(format!("fa-rb-options-test-{}", std::process::id()));
        fs::create_dir_all(dir.join("lib")).unwrap();
        fs::create_dir_all(dir.join("sub")).unwrap();
        let util = "module Util\n  def self.sq(x)\n    x * x\n  end\nend\n";
        let loop_sq = "t = 0\n300.times { |i| t += Util.sq(i) }\nputs t\n";
        fs::write(dir.join("lib/util.rb"), util).unwrap();
        fs::write(dir.join("app.rb"), format!("require \"util\"\n\n{loop_sq}")).unwrap();
        fs::write(dir.join("bare.rb"), loop_sq).unwrap();
        fs::write(
            dir.join("sub/app.rb"),
            "def twice(x)\n  x * 2\nend\n\nt = 0\n300.times { |i| t += twice(i) }\nputs t\n",
        )
        .unwrap();
        let ctx = Ctx::open(&dir).unwrap();
        let run = |args: &[&str], func: &str| {
            let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
            let p = profile(&ctx, &ruby, &args, None).map_err(|e| format!("{args:?}: {e:#}"))?;
            p.functions
                .iter()
                .find(|f| f.name == func && f.ncalls == 300)
                .map(|f| f.file.clone())
                .ok_or(format!("{args:?}: {:?}", p.functions))
        };
        let results = [
            run(&["-I", "lib", "app.rb"], "sq"),
            run(&["-Ilib", "app.rb"], "sq"),
            // -r loads the library before the script, which doesn't require it
            run(&["-I", "lib", "-r", "util", "bare.rb"], "sq"),
            run(&["-Ilib", "-rutil", "bare.rb"], "sq"),
            run(&["-C", "sub", "app.rb"], "twice"),
        ];
        let _ = fs::remove_dir_all(&dir);
        let files: Vec<String> = results.into_iter().map(|r| r.unwrap()).collect();
        assert_eq!(files, ["lib/util.rb", "lib/util.rb", "lib/util.rb", "lib/util.rb", "sub/app.rb"]);
    }

    #[test]
    fn the_recorder_keeps_arguments_a_function_changes_in_place() {
        let Ok(ruby) = resolve("ruby", Path::new(".")) else {
            eprintln!("no Ruby 3.3+ on PATH, skipping");
            return;
        };
        let tmp = std::env::temp_dir();
        // macOS's temp folder is behind a symlink; the profile has the real paths
        let tmp = if cfg!(windows) { tmp } else { tmp.canonicalize().unwrap() };
        let dir = tmp.join(format!("fa-rb-mutate-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let lib = "module Shout\n  def self.shout(s)\n    s << \"!\"\n    s.upcase.length\n  end\nend\n";
        let app = "require_relative \"shout\"\n\nt = 0\n5.times { t += Shout.shout(+\"hello\") }\nputs t\n";
        fs::write(dir.join("shout.rb"), lib).unwrap();
        fs::write(dir.join("app.rb"), app).unwrap();
        let ctx = Ctx::open(&dir).unwrap();
        let run = || {
            let p = profile(&ctx, &ruby, &["app.rb".into()], None)?;
            let f = p.functions.iter().find(|f| f.name == "shout").context("no shout in the profile")?.clone();
            let hs = Hotspot {
                id: "shout.shout".into(),
                file: "shout.rb".into(),
                name: "shout".into(),
                module: Some("shout".into()),
                owner: f.owner.clone(),
                params: f.params.clone(),
                ..Hotspot::default()
            };
            let out = dir.join("cases.jsonl");
            let rec = record(&ctx, &ruby, &["app.rb".into()], &hs, &out, 50)?;
            anyhow::Ok((rec, fs::read_to_string(&out)?))
        };
        let got = run();
        let _ = fs::remove_dir_all(&dir);
        let (rec, cases) = got.unwrap();
        // the call's own values, not what the function did to them
        assert!(rec.mutates, "{cases}");
        assert!(!cases.is_empty() && cases.lines().all(|l| l.contains(r#""args":["hello"]"#)), "{cases}");
        assert!(cases.lines().all(|l| l.contains(r#""result":6"#)), "{cases}");
    }

    #[test]
    fn ruby_defaults_become_json() {
        assert_eq!(default_json("2").as_deref(), Some("2"));
        assert_eq!(default_json("1_000").as_deref(), Some("1000"));
        assert_eq!(default_json("nil").as_deref(), Some("null"));
        assert_eq!(default_json("'a'").as_deref(), Some("\"a\""));
        assert_eq!(default_json("[]").as_deref(), Some("[]"));
        assert_eq!(default_json("SOME_CONST"), None);
        assert!(is_ruby("ruby") && is_ruby("C:\\Ruby40-x64\\bin\\ruby.exe") && !is_ruby("rubocop"));
    }

    #[test]
    fn nan_and_infinity_cross_the_bridge_tagged() {
        if !Command::new("ruby").arg("-v").output().is_ok_and(|o| o.status.success()) {
            eprintln!("no ruby on PATH, skipping");
            return;
        }
        let dir = std::env::temp_dir().join(format!("fa-ruby-wire-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("recorder.rb"), RECORDER).unwrap();
        let port = Port {
            id: "app.rb.mean".into(),
            file: "app.rb".into(),
            module: "app".into(),
            func: "mean".into(),
            ext: "fa_app_rb_mean".into(),
            crate_dir: ".fast/ports/app.rb.mean".into(),
            recorded: 1,
            calls_seen: 1,
            verify: None,
            enabled: false,
            lang: backend::Lang::Ruby,
            owner: None,
            line: 1,
            sources: vec![],
        };
        fs::write(dir.join("shim.rb"), shim(&port, &[], "../.fast/lib/libfa_app_rb_mean.so")).unwrap();
        let check = r#"
            require_relative "recorder"
            nan, inf = Float::NAN, Float::INFINITY
            args = [[1.5, nan, -inf], { "a" => inf, "$float" => "NaN" }, "NaN", 2]
            wired = FastAnything.wire(args)
            raise "wire" unless wired == [[1.5, { "$float" => "NaN" }, { "$float" => "-Infinity" }],
                                          { "a" => { "$float" => "Infinity" }, "$float" => "NaN" }, "NaN", 2]
            back = FastAnything.unwire(JSON.parse(JSON.generate(wired)))
            raise "unwire" unless FastAnything.same(back, args)
            raise "lookalike" unless FastAnything.unwire({ "$float" => "nan" }) == { "$float" => "nan" }
            raise "plain" unless JSON.generate(FastAnything.wire([1.0, -0.0])) == "[1.0,-0.0]"
            raise "tiny" if FastAnything.same(4.2441e-19, 4.2441e-28)
            raise "zero sign" if FastAnything.same(-0.0, 0.0) || !FastAnything.same(-0.0, -0.0)
            raise "list scale" unless FastAnything.same([1.0, 2.0, 5.551115123125783e-17], [1.0, 2.0, 0.0])
            raise "hash scale" if FastAnything.same({ "a" => 1.0, "b" => 5.551115123125783e-17 }, { "a" => 1.0, "b" => 0.0 })
            raise "1e-9" unless FastAnything.same(1.0, 1.0 + 5e-10) && !FastAnything.same(1.0, 1.0 + 2e-9)
            raise "ints" if FastAnything.same([10**10, 3], [10**10, 4]) || FastAnything.same(inf, -inf)
            raise "nan" unless FastAnything.same(nan, nan) && FastAnything.same([10**400, 1.0], [10**400, 1.0])
        "#;
        fs::write(dir.join("check.rb"), check).unwrap();
        let run = Command::new("ruby").arg("check.rb").current_dir(&dir).output().unwrap();
        let syntax = Command::new("ruby").args(["-c", "shim.rb"]).current_dir(&dir).output().unwrap();
        let _ = fs::remove_dir_all(&dir);
        assert!(run.status.success(), "{}", String::from_utf8_lossy(&run.stderr));
        assert!(syntax.status.success(), "{}", String::from_utf8_lossy(&syntax.stderr));
    }
}
