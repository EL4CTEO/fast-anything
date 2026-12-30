//! Measurement boundary shared by the external language adapters.
//! The worker owns planning, recording and verification. A profile has no port state.

use crate::backend::{Lang, Profile};
use crate::hotspot::{self, Hotspot};
use crate::state::Ctx;
use crate::{rust, ui, util};
use anyhow::{Result, ensure};
use std::path::Path;

/// Measure one command in the worker's isolated checkout.
pub fn measure_command(argv: Vec<String>) -> Result<serde_json::Value> {
    ui::set_quiet(true);
    let root = std::env::current_dir()?;
    ensure!(root.join(".git").exists(), "expected an isolated checkout");
    if rust::handles(&argv) {
        return rust::measure(&root, &argv);
    }
    let mut ctx = Ctx::measurement(&root)?;
    let (lang, _, mut profile) = collect(&mut ctx, argv, None, false)?;
    let hotspots = hotspot::rank(profile.functions, profile.wall);
    profile.notes.extend(attribution_notes(lang, &hotspots));
    let functions = crate::measured_functions(lang, &hotspots);
    let interval = profile.called.as_ref().and_then(|called| called.interval);
    let called = profile.called.map(|called| called.json());
    let mut out = serde_json::json!({"functions":functions,"notes":profile.notes,"wall":profile.wall,"called":called});
    if let Some(seconds) = interval {
        out["interval"] = seconds.into();
    }
    Ok(out)
}

pub(super) fn collect(
    ctx: &mut Ctx,
    command: Vec<String>,
    duration: Option<f64>,
    keep_failed: bool,
) -> Result<(Lang, String, Profile)> {
    ensure!(!command.is_empty(), "put the command that runs your app after --, e.g.  fast scan -- python app.py");
    let command = match crate::python::unwrap_env_runner(&command, |argv| env_runner_output(&ctx.root, argv))? {
        Some(unwrapped) => {
            ui::step(format!("{} runs {}", ui::bold(command[..2].join(" ")), ui::bold(&unwrapped[0])));
            unwrapped
        }
        None => command,
    };
    let lang = crate::cfamily::refine(Lang::detect(&command[0])?, &command[1..]);
    let lang = crate::kotlin::refine(lang, &command[0], &ctx.root);
    ensure!(!keep_failed || lang.supports_keep_failed(), "--keep-failed only works with Python apps for now");
    if let Some(d) = duration {
        ensure!(lang.stops_after_duration(), "--duration is unavailable for {} on this platform", lang.label());
        ensure!(d.is_finite() && d > 0.0, "--duration takes a number of seconds, e.g. --duration 30");
    }
    // a failed scan of an Android project says why: its app runs on ART, not on a JVM (#136)
    let android = (crate::java::runner(&command[0]) == Some(crate::java::Runner::Gradle))
        .then(|| crate::java::android_module(&ctx.root))
        .flatten();
    let explain = |e: anyhow::Error| match &android {
        Some(module) => {
            let module =
                if module.as_os_str().is_empty() { "this project".into() } else { module.display().to_string() };
            e.context(format!(
                "{module} is an Android module, and Android apps run on ART, which this scan can't profile: it scans Java and Kotlin on a desktop JVM ({})",
                crate::device::hint(None)
            ))
        }
        None => e,
    };
    let exe = lang.resolve(&command[0], &command[1..], &ctx.root).map_err(explain)?;
    ctx.state.command = command.clone();
    ui::step(format!("profiling {}", ui::bold(command.join(" "))));
    if let Some(d) = duration.filter(|_| lang != Lang::CSharp) {
        ui::line(format!("  stopping it after {d}s"));
    }
    let profile = lang.profile(ctx, &exe, &command[1..], duration, keep_failed).map_err(explain)?;
    Ok((lang, exe, profile))
}

/// What the ranking can't show by itself: no call counts from a sampling profiler, and a run that
/// mostly happens outside the app's own functions (#142).
pub(super) fn attribution_notes(lang: Lang, hotspots: &[Hotspot]) -> Vec<String> {
    let mut notes = Vec::new();
    if hotspots.is_empty() {
        return notes;
    }
    if !lang.counts_calls() {
        notes.push("this profiler samples the stack instead of counting calls, so there are no call counts".into());
    }
    let top = hotspots.iter().map(|h| h.share).fold(0.0, f64::max);
    if top < 0.5 {
        notes.push(format!(
            "your biggest function takes only {:.0}% of the run: the rest is outside your functions (top-level code, the runtime, libraries, startup), which a port can't speed up",
            top * 100.0
        ));
    }
    notes
}

/// What an env runner (uv, poetry, ...) prints for a command run in the project.
fn env_runner_output(root: &Path, argv: &[&str]) -> Result<String> {
    let out = util::output(std::process::Command::new(argv[0]).args(&argv[1..]).current_dir(root), argv[0])?;
    ensure!(out.status.success(), "{} failed:\n{}", argv.join(" "), util::tail(&util::combined(&out), 10));
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}
