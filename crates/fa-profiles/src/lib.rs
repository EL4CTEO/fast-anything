//! fast-anything 1.x, kept whole as a library: scan, port, verify, enable, disable, bench, check,
//! go, report, status, doctor, languages, import, cuda-* and mcp for 14 languages.
//! The v2 binary calls [`run`] for `fast classic ...`.

mod agent;
mod android;
mod backend;
mod bench;
mod called;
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
mod measurement;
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

pub use measurement::measure_command;

/// The functions that took the most time of their own. The ranking puts what can be ported first,
/// which must not push the slowest function past the limit.
fn measured_functions(lang: backend::Lang, hotspots: &[hotspot::Hotspot]) -> Vec<serde_json::Value> {
    let mut slowest: Vec<&hotspot::Hotspot> = hotspots.iter().collect();
    slowest.sort_by(|a, b| b.tottime.total_cmp(&a.tottime));
    slowest
        .into_iter()
        .take(80)
        .map(|h| {
            serde_json::json!({
                "name": if h.qualname.is_empty(){ &h.name }else{ &h.qualname },
                "file":h.file, "line":h.line, "calls":lang.counts_calls().then_some(h.ncalls), "total":h.cumtime, "self":h.tottime,
                "share":h.self_share, "portable":h.portable(), "blockers":h.blockers, "lines":h.lines
            })
        })
        .collect()
}

#[test]
fn a_nonportable_cpu_leader_survives_the_profile_limit() {
    use hotspot::Hotspot;
    let mut measurements: Vec<_> = (0..80)
        .map(|i| Hotspot {
            name: format!("small_{i}"),
            tottime: 0.001,
            cumtime: 0.001,
            portability: 1.0,
            ..Default::default()
        })
        .collect();
    measurements.push(Hotspot {
        name: "expensive".into(),
        tottime: 0.8,
        cumtime: 0.8,
        blockers: vec!["uses a runtime feature".into()],
        ..Default::default()
    });
    let rows = measured_functions(backend::Lang::Python, &hotspot::rank(measurements, 1.0));
    assert_eq!(rows.len(), 80);
    assert_eq!(rows[0]["name"], "expensive");
    assert_eq!(rows[0]["portable"], false);
    assert_eq!(rows[0]["self"], 0.8);
}

#[test]
fn measured_functions_distinguish_sampling_from_a_counted_zero() {
    use backend::Lang;
    use hotspot::Hotspot;
    let row = Hotspot { name: "work".into(), tottime: 0.4, ..Hotspot::default() };
    for lang in [Lang::Node, Lang::Go, Lang::Java, Lang::Kotlin, Lang::CSharp, Lang::R] {
        let rows = measured_functions(lang, std::slice::from_ref(&row));
        assert_eq!(rows[0].get("calls"), Some(&serde_json::Value::Null), "{lang:?}");
        assert_eq!(rows[0]["self"], 0.4);
    }
    for lang in [Lang::Python, Lang::Ruby, Lang::Php, Lang::C, Lang::Cpp, Lang::Cuda, Lang::Swift, Lang::PowerShell] {
        let counted = Hotspot { ncalls: 23, ..row.clone() };
        let rows = measured_functions(lang, &[row.clone(), counted]);
        assert_eq!(rows[0]["calls"], 0, "{lang:?}");
        assert_eq!(rows[1]["calls"], 23, "{lang:?}");
    }
}
