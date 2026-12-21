//! fast-anything 1.x, kept whole as a library: scan, port, verify, enable, disable, bench, check,
//! go, report, status, doctor, languages, import, cuda-* and mcp for 14 languages.
//! The v2 binary calls [`run`] for `fast-anything classic ...`.

mod agent;
mod android;
mod backend;
mod bench;
mod cfamily;
mod check;
mod cli;
mod csharp;
mod cuda;
mod device;
mod doctor;
mod golang;
mod hotspot;
mod java;
mod kotlin;
mod languages;
mod mcp;
mod native;
mod node;
mod php;
mod pipeline;
mod powershell;
mod python;
mod r;
mod report;
mod ruby;
mod rust;
mod sha256;
mod show;
mod state;
mod swift;
mod ui;
mod util;

/// The 1.x release this crate carries. Everything 1.x writes into user projects or compares with
/// recorded state reports this version, not the workspace one.
pub const CLASSIC_VERSION: &str = "1.8.2";

/// The hidden command verify re-launches its own program with (`<exe> __replay <job.json>`). A host
/// binary that embeds this crate must forward it to [`run`] (or call [`replay`]), or point
/// [`REPLAY_EXE_ENV`] at a program that does.
pub const REPLAY_COMMAND: &str = "__replay";

/// Environment variable naming the program verify launches for `__replay`, instead of the current one.
pub const REPLAY_EXE_ENV: &str = "FA_CLASSIC_REPLAY_EXE";

/// Replays the recorded calls of a verify job file (what `__replay` does); for hosts that forward
/// the hidden command in-process. Failures are printed like any 1.x error.
pub fn replay(job: &std::path::Path) -> std::process::ExitCode {
    match native::replay(job) {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(e) => {
            ui::error(format!("{e:#}"));
            std::process::ExitCode::FAILURE
        }
    }
}

/// One language row of 1.x's `languages` table, for the v2 `languages` command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClassicLanguage {
    /// Display name, e.g. "Python 3.10+".
    pub name: String,
    /// How an app in it is run, e.g. "python app.py".
    pub run_as: String,
    /// How the app reaches its Rust port.
    pub bridge: String,
    /// Whether the runtime it needs is installed on this machine.
    pub installed: bool,
}

/// The languages 1.x speaks, and which of them are installed here.
pub fn language_rows() -> Vec<ClassicLanguage> {
    languages::report()
        .supported
        .into_iter()
        .map(|l| ClassicLanguage {
            name: l.name.to_string(),
            run_as: l.run.to_string(),
            bridge: l.bridge.to_string(),
            installed: l.installed,
        })
        .collect()
}

/// Runs the 1.x command line with `args` (args[0] is the program name) and returns its exit code.
/// Does what 1.x `main` did: it prints to the terminal and exits on usage errors.
pub fn run<I, T>(args: I) -> std::process::ExitCode
where
    I: IntoIterator<Item = T>,
    T: Into<std::ffi::OsString> + Clone,
{
    cli::run_args(args)
}

/// Export only measurements. V3 owns all strategy decisions and patch application.
pub fn measure_command(argv: Vec<String>) -> anyhow::Result<serde_json::Value> {
    ui::set_quiet(true);
    let root = std::env::current_dir()?;
    anyhow::ensure!(root.join(".git").exists(), "expected an isolated checkout");
    if rust::handles(&argv) {
        return rust::measure(&root, &argv);
    }
    let out = pipeline::scan(&root, argv, None)?;
    let functions: Vec<_> = out
        .hotspots
        .iter()
        .take(80)
        .map(|h| {
            serde_json::json!({
                "name": if h.qualname.is_empty(){ &h.name }else{ &h.qualname },
                "file":h.file, "line":h.line, "calls":h.ncalls, "total":h.cumtime, "self":h.tottime,
                "share":h.self_share, "portable":h.portable(), "blockers":h.blockers
            })
        })
        .collect();
    Ok(serde_json::json!({"functions":functions,"notes":out.notes,"wall":out.wall}))
}
