# Language support

Start with `fast-anything languages --json`. Its `support` field separates replay adapters, additional function profilers and source recognition. A source extension identifies a file. It does not prove a compiler is installed or a function was measured.

| Level returned by scan | What is measured | What verification covers |
|---|---|---|
| `replay` | Python and Node.js JavaScript or TypeScript with supported probes | Recorded and generated calls, observed writes, project checks, stable output, declared files, state, peak memory and timing |
| `profile` | Named functions from an additional adapter or a custom collector | Project checks, stable output, declared files, state, peak memory and timing |
| `workload` | Any runnable command, including an unknown runtime | The same whole-program checks as `profile`. Files are edit candidates only |

A profiler can be missing, have no usable samples or require a specific project layout. Look at `scan.level` and `scan.notes` on each run. Additional adapters only supply measurement data. Their V1 Rust-port pipeline is never selected.

See [TypeScript projects](typescript.md) for compiled NodeNext applications, workspace links, benchmarks and loader support.

## Commands to try

Pass the command after `fast-anything scan --`. Use each application's usual working directory.

| Language | Example | Constraints |
|---|---|---|
| Python | `python app.py` | Importable named functions for replay |
| JavaScript, TypeScript | `node src/main.ts` | Node loader and supported syntax for replay. Bun and Deno can use the additional profiler |
| Ruby | `ruby main.rb` | Local Ruby runtime |
| PHP | `php main.php` | PHP CLI |
| Go | `go run .` | Use a module. Separate build and execution for precise benchmarks |
| Java | `java Main.java` | A JDK is required. Maven and Gradle project layouts are also recognized |
| Kotlin | `gradle run` | JVM Gradle project |
| C | `clang -O2 main.c` | Direct compilation of an executable |
| C++ | `clang++ -O2 mix.cpp` | Use a compiler compatible with the project's standard library |
| C# | `dotnet run -c Release` | Use a .csproj for the profiler. File-based execution can fall back to workload mode |
| CUDA | `nvcc -O2 app.cu` | Host functions only. Requires the CUDA toolkit and a compatible machine |
| Swift | `swift run -c release Product` | Supported SwiftPM layout and toolchain. Single files can use `swiftc` |
| R | `Rscript main.R` | Rscript on PATH |
| PowerShell | `pwsh -NoProfile -File main.ps1` | PowerShell or Windows PowerShell |
| Rust | `cargo run --release` | A Cargo project, a `rustc` command or a program under `target/`. See [Rust](#rust). `examples/rust` shows a separate build |
| Lua, Julia, Elixir, Dart or other runtimes | `lua app.lua`, `julia main.jl`, `elixir main.exs`, `dart run` | Whole workload or a custom profiler |
| Unknown language | `your-runtime input.ext` | Use `--whole` and select a text file with `--focus input.ext` |

The clean run must complete and provide observable behavior. Print a deterministic result or checksum, declare output files via `outputs`, or supply `state` commands. A process that only exits successfully provides insufficient evidence for a whole-workload win. A new file the run leaves behind must be listed in `outputs`. Build folders the project's own `.gitignore` covers, such as `.gradle/`, `build/`, `bin/` and `obj/`, are not counted. Arbitrary external effects are not monitored in this mode. Work against disposable services and fixtures.

## Rust

`fast-anything scan -- cargo run --release` names the hot functions of a Cargo project. `fast-anything scan --cwd examples/rust-cargo -- cargo run --release --quiet` is a small one to try. The profiler also takes a `rustc` command, such as `rustc -O main.rs`, and a built program under `target/`, such as `target/release/app`. For a built program it runs the project's `[checks].build` when that is a Cargo command and otherwise `cargo build` with the profile and target from the path.

It puts a timer at the top of each function in the private copy, builds that copy into a folder of its own under the system temp directory and runs it once. Your sources, `Cargo.toml` and `Cargo.lock` are put back as soon as the build ends, and the project's own `target/` is never used. The same code runs on Windows, Linux and macOS. Dependencies are built once and kept for later scans of the same lock file. The reported times leave out the cost of the timers.

- A function of up to three lines without a loop is counted inside its callers. `const fn`, `async fn`, `#[inline(always)]` functions and functions written inside a macro are not timed.
- Procedural macro crates, and crates that are `no_std` or `no_main`, are left out and the scan says so.
- `main` has to return normally. The profile is written when it ends, so `std::process::exit` leaves no profile and the scan falls back to the whole workload.
- Only `cargo run` is profiled. Other Cargo commands, such as `cargo test`, run as a whole workload.
- Functions are listed as `Type::method` and `module::function`. To pick one with `--focus`, write `src/lib.rs::Mesh::area`.

## Build separately

For a direct compiler invocation the runner compiles an executable in the private tree and times that executable. For build systems, commands like `cargo run` and `go run` include launcher overhead. To separate them, use a project configuration and a distinct profiling command.

```toml
[[workload]]
name = "catalog"
run = ["./catalog.exe"]
warmup = 1

[checks]
build = ["go", "build", "-o", "catalog.exe", "."]
test = ["go", "test", "./..."]
```

```sh
fast-anything scan --profile-command '["go","run","."]'
fast-anything plan --native
fast-anything prepare --native --focus main.go::unique
```

The same configuration works with an arbitrary compiler, interpreter, test suite or benchmark harness. The executable and profiler should exercise the same data and code path. Avoid hard-coded paths back to the original checkout.

## Add a function profiler without changing the engine

Use `--profile-command '["@json","python","collect.py"]'` or the corresponding MCP `profileCommand` array. The executable runs in the private baseline tree. Its standard input contains `{"version":1,"workload":{...}}`. It should profile the declared workload and return a single JSON object to stdout. Log diagnostics on stderr. The response is limited to 4 MiB and 5,000 functions.

An example response has this shape.

```json
{
  "functions": [
    {"file":"src/main.lua","name":"reduce","line":12,"self":0.41,"total":0.53,"calls":240,"share":0.32,"portable":true}
  ]
}
```

Use seconds for `self` and `total` and a fraction for `share`. Required fields are the path, name and self time. The engine can derive the share from clean time when absent. Set `portable` only when a computation is self-contained. Unrecognized or protected paths are excluded from candidates. This interface cannot dictate a winner, control the judge or claim per-call replay.

## Pick an output language

`--native` keeps the source language. `--port` ranks a short list of alternative toolchains. `--target NAME` can also request one of the source families in `languages --json` or a custom language described in [the agent guide](agents.md). Some names are file-format families such as SQL, CSS or WebAssembly. Their execution steps are project-specific. Automatic generation exists for a small set of matching patterns. Use `prepare` to obtain a workspace and supply missing integrations yourself or through an agent. The validator requires an actual target source and a reproducible build or syntax check before accepting a port.
