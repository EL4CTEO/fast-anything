//! fast-anything languages: what it speaks, which of those runtimes are installed here, and where
//! the languages people asked for stand (docs/LANGUAGES.md says how a backend is added).

use crate::doctor;
use crate::ui::{self, bold, dim, green, yellow};
use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
pub struct Language {
    pub name: &'static str,
    /// How an app in it is run under fast-anything.
    pub run: &'static str,
    /// How the app reaches its Rust port.
    pub bridge: &'static str,
    pub installed: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct Planned {
    pub name: &'static str,
    /// "experimental", "next", "considering" or "not planned".
    pub status: &'static str,
    pub why: &'static str,
}

#[derive(Debug, Clone, Serialize)]
pub struct Report {
    pub supported: Vec<Language>,
    pub roadmap: Vec<Planned>,
}

/// Name, how it runs, how it reaches the port, and the doctor check for its runtime.
const SUPPORTED: [(&str, &str, &str, &str); 15] = [
    ("Python 3.10+", "python app.py", "PyO3 extension module", "python"),
    ("JavaScript / TypeScript", "node app.ts  (22+; or bun, deno run -A)", "napi-rs addon", "node"),
    ("Rust", "cargo run --release  (or rustc -O main.rs)", "native Rust (in-language)", "cargo"),
    ("Ruby 3.3+", "ruby app.rb", "C entry point through Fiddle", "ruby"),
    ("Java 22+", "java App.java  (or Maven, Gradle)", "C entry point through the FFM API", "java"),
    ("Kotlin/JVM", "gradle run  (src/main/kotlin, JDK 22+)", "C entry point through the FFM API", "java"),
    ("Go 1.22+", "go run .", "C entry point (cgo, or syscall on Windows)", "go"),
    ("PHP 8.1+", "php app.php", "C entry point through the FFI extension", "php"),
    ("C", "clang -O2 main.c  (or gcc, icx)", "C entry point, typed", "clang"),
    ("C++", "clang++ -O2 main.cpp  (or g++, icpx)", "C entry point, typed", "clang"),
    ("CUDA host", "nvcc -O2 -std=c++17 app.cu", "C entry point for deterministic host functions", "nvcc"),
    ("Swift 6+", "swift run -c release PRODUCT  (or xcodebuild -scheme SCHEME)", "C entry point", "swift"),
    ("C# / .NET 8+", "dotnet run -c Release", "C entry point through P/Invoke", "dotnet"),
    ("R 4.0+", "Rscript app.R", "C entry point through .C()", "Rscript"),
    (
        "PowerShell 7+ / 5.1",
        "pwsh app.ps1  (or powershell -File app.ps1)",
        "C entry point through a compiled C# bridge",
        "pwsh",
    ),
];

/// The languages asked for in the roadmap issue (#193), with where each stands and why.
const ROADMAP: [(&str, &str, &str); 14] = [
    ("Lua (LuaJIT)", "next", "its FFI is built in and functions can be swapped at run time, like PowerShell's"),
    (
        "Dart / Flutter",
        "considering",
        "dart:ffi can call the port; functions can't be swapped at run time, so it needs source rewriting like Kotlin's",
    ),
    ("Objective-C", "considering", "needs an Objective-C source and runtime adapter"),
    (
        "Scala, Groovy, Clojure",
        "considering",
        "they run on the JVM, where the Java bridge already works; each needs its own reader and recorder",
    ),
    (
        "F#, VB.NET",
        "considering",
        "they run on .NET, where the C# bridge already works; each needs its own reader and recorder",
    ),
    ("Julia", "considering", "ccall is built in, but Julia already compiles to native code, so a port wins little"),
    ("Perl", "considering", "no FFI in core Perl: it would need FFI::Platypus from CPAN"),
    (
        "Elixir, Erlang",
        "considering",
        "ports would be NIFs, which need the erl_nif ABI rather than the plain C entry point",
    ),
    (
        "Zig, Nim, D, Crystal, V, Fortran, Haskell, OCaml",
        "not planned",
        "they compile to native code already: a Rust port of the same loop rarely wins, and verify would say so",
    ),
    (
        "Bash, POSIX sh, Zsh, Fish, Batch",
        "not planned",
        "shell functions work on processes and text streams and have no way to call into a library; PowerShell is supported",
    ),
    (
        "Rust functions in CUDA kernels",
        "experimental",
        "cuda-device links explicit Rust device code; automated kernel porting needs a replay interface",
    ),
    ("Assembly, COBOL", "not planned", "no profiler-and-recorder story that would give verified ports"),
    (
        "CMake, Dockerfile",
        "not planned",
        "build systems have no functions to port; scan already runs apps through Maven, Gradle, dotnet and plain compiler commands",
    ),
    (
        "Android NDK / JNI",
        "considering",
        "scan --android ranks an app's methods on the device today; porting them needs per-ABI builds packaged into the APK",
    ),
];

pub fn report() -> Report {
    let tools = doctor::check().tools;
    let installed = |tool: &str| tools.iter().any(|t| t.name == tool && t.ok);
    Report {
        supported: SUPPORTED
            .iter()
            .map(|&(name, run, bridge, tool)| Language { name, run, bridge, installed: installed(tool) })
            .collect(),
        roadmap: ROADMAP.iter().map(|&(name, status, why)| Planned { name, status, why }).collect(),
    }
}

pub fn run() {
    let report = report();
    for l in &report.supported {
        let mark = if l.installed { green("✓") } else { yellow("·") };
        ui::line(format!("  {mark} {:<24} {}", bold(l.name), dim(format!("fast-anything scan -- {}", l.run))));
    }
    let here = report.supported.iter().filter(|l| l.installed).count();
    ui::line(format!(
        "\n  {here} of {} are installed here (✓); fast-anything doctor says what's missing",
        report.supported.len()
    ));
    ui::line(format!("\n  {}", bold("Roadmap")));
    for p in &report.roadmap {
        ui::line(format!("  {:<12} {}  {}", dim(p.status), bold(p.name), dim(p.why)));
    }
    ui::line(format!("\n  {}", dim("How a language is added: docs/LANGUAGES.md")));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::Lang;

    #[test]
    fn every_backend_is_listed_and_every_listing_has_a_doctor_check() {
        let report = report();
        let tools = doctor::check().tools;
        for (name, _, _, tool) in SUPPORTED {
            assert!(tools.iter().any(|t| t.name == tool), "{name} has no doctor check");
        }
        for program in [
            "python",
            "node",
            "ruby",
            "java",
            "go",
            "php",
            "clang",
            "clang++",
            "dotnet",
            "Rscript",
            "pwsh",
            "swift",
            "xcodebuild",
            "nvcc",
            "cargo",
            "rustc",
        ] {
            let label = Lang::detect(program).unwrap().label();
            let label = if label == "JavaScript" { "JavaScript / TypeScript" } else { label };
            assert!(
                report.supported.iter().any(|l| l.name == label || l.name.starts_with(&format!("{label} "))),
                "{label} isn't listed"
            );
        }
        assert!(
            report.roadmap.iter().all(|p| ["experimental", "next", "considering", "not planned"].contains(&p.status))
        );
        let json = serde_json::to_value(&report).unwrap();
        assert!(json["supported"][0]["installed"].is_boolean() && json["roadmap"][0]["why"].is_string());
    }
}
