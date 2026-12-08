# Languages

`fast-anything languages` prints this list for your machine (`--json` for tools).

## Supported

| language | run it as | how the app reaches its port |
|---|---|---|
| Python 3.10+ | `python app.py` | PyO3 extension module |
| JavaScript / TypeScript | `node app.ts` (22+), `bun`, `deno run -A` | napi-rs addon |
| Ruby 3.3+ | `ruby app.rb` | C entry point through Fiddle |
| Java 22+ | `java App.java`, Maven, Gradle | C entry point through the FFM API |
| Kotlin/JVM | Gradle, `src/main/kotlin` | C entry point through the FFM API |
| Go 1.22+ | `go run .` | C entry point (cgo, or syscall on Windows) |
| PHP 8.1+ | `php app.php` | C entry point through the FFI extension |
| C / C++ | `clang`, `gcc`, `icx` | C entry point, typed |
| CUDA host code | `nvcc -O2 -std=c++17 app.cu` | C entry point for deterministic host functions |
| Swift 6+ | `swift run -c release PRODUCT`, `xcodebuild -scheme SCHEME` on macOS | C entry point through a dynamically loaded Rust library |
| C# / .NET 8+ | `dotnet run -c Release` | C entry point through P/Invoke |
| R 4.0+ | `Rscript app.R` | C entry point through `.C()` |
| PowerShell 7+ / Windows PowerShell 5.1 | `pwsh app.ps1`, `powershell -File app.ps1` | C entry point through a compiled C# bridge |

## Roadmap

The languages asked for in [#193](https://github.com/EL4CTEO/fast-anything/issues/193), and where each stands. A language is worth a backend when its functions are slow enough for a Rust port to win, and when the app can call a native library in its own process.

| language | status | why |
|---|---|---|
| PowerShell | **shipped in 1.5.0** | interpreted and slow in loops, so ports win big; functions can be swapped at run time |
| Lua (LuaJIT) | next | its FFI is built in and functions can be swapped at run time, like PowerShell's |
| Dart / Flutter | considering | `dart:ffi` can call the port; functions can't be swapped at run time, so it needs source rewriting like Kotlin's |
| Objective-C | considering | needs an Objective-C source and runtime adapter |
| Scala, Groovy, Clojure | considering | they run on the JVM, where the Java bridge already works; each needs its own reader and recorder |
| F#, VB.NET | considering | they run on .NET, where the C# bridge already works; each needs its own reader and recorder |
| Julia | considering | `ccall` is built in, but Julia already compiles to native code, so a port wins little |
| Perl | considering | no FFI in core Perl: it would need FFI::Platypus from CPAN |
| Elixir, Erlang | considering | ports would be NIFs, which need the `erl_nif` ABI rather than the plain C entry point |
| Android NDK / JNI | considering | `scan --android` ranks an app's methods on the device today; porting them needs per-ABI builds packaged into the APK |
| Zig, Nim, D, Crystal, V, Fortran, Haskell, OCaml | not planned | they compile to native code already: a Rust port of the same loop rarely wins, and verify would say so |
| Bash, POSIX sh, Zsh, Fish, Batch | not planned | shell functions work on processes and text streams and have no way to call into a library |
| Rust functions in CUDA kernels | experimental | compile explicit Rust device code and link it into a CUDA kernel wrapper |
| Assembly, COBOL | not planned | no profiler-and-recorder story that would give verified ports |
| CMake, Dockerfile | not planned | build systems have no functions to port |

Want one of the "considering" languages sooner? Open an issue with an app you'd run it on: a real workload is what moves a language up.

## Swift and CUDA

**Swift.** Use Swift 6 or newer. From a Swift package root, pass the executable product name after the build options. For Xcode, pass a scheme that builds exactly one macOS .app and select any required project or workspace. Put app arguments after a second `--` in either command. Build the Swift app and Rust library for the same architecture and use development signing settings that permit loading the library. The port runs in the app process, and `disable` restores the source.

Swift profiles synchronous functions and ports deterministic free functions and static methods taking and returning numbers, strings, booleans or arrays of these types. Use `scan --duration` for an interactive macOS app and close the app normally when recording. A repeatable executable work loop gives `bench` comparable samples.

**CUDA.** Use the CUDA Toolkit, a supported host compiler, and a compatible NVIDIA driver. On Windows, run from a Visual Studio Developer PowerShell or Command Prompt. Pass the nvcc command that compiles and links the app and choose the architecture for your GPU. Device functions, kernel launches, runtime calls and unresolved external calls stay in the CUDA application. CUDA arrays resident on the device and kernel code remain outside the host port interface.

The host profile includes elapsed time waiting for the GPU. With [Nsight Systems](https://docs.nvidia.com/nsight-systems/UserGuide/index.html) on PATH, run `fast-anything cuda-trace --original` and `fast-anything cuda-trace` after enabling a port. These commands save the raw capture and CUDA API, kernel and copy summaries in `.fast/cuda/`. Use [Nsight Compute](https://docs.nvidia.com/nsight-compute/NsightCompute/index.html) for kernel counters. Use CUDA events to time GPU work and keep synchronization and output checks in the app for the end-to-end benchmark. The CUDA example can print a kernel event time when `FAST_ANYTHING_CUDA_EVENTS=1` is set.

### Rust device functions

The experimental `cuda-device` command links explicitly exported Rust C ABI functions into a CUDA wrapper. Match argument and result types at the boundary. The wrapper controls the kernel entry point, launch geometry and GPU memory access. The Rust source uses `no_std`. Set the GPU architecture to the hardware that will load the module.

From `examples/cuda-host`, use the following build and GPU comparison:

```sh
rustup target add nvptx64-nvidia-cuda
fast-anything cuda-device --rust device.rs --wrapper device-wrapper.cu --arch sm_86
nvcc -arch=sm_86 -O2 device-compare.cu -lcuda -o device-compare
```

Run `device-compare` with the printed `kernel.cubin` path. It launches both implementations on the GPU and compares their synchronized results. To build for a different GPU, use its architecture in both commands. The regular `scan` and `port` workflow targets host functions. Device code uses the explicit wrapper and an application test.

## Adding a language

Each language is one module in `src/` (plus its helper scripts in a folder of the same name), and one arm per function in `Lang` (`src/backend.rs`). A backend answers seven questions:

| function | what it does |
|---|---|
| `resolve` | finds the runtime the command names and checks its version |
| `profile` | runs the app and returns its functions with time, calls, parameters, source and blockers (why one can't be ported) |
| `record` | runs the app again and writes real calls to one function as JSON lines: `{"args": [...], "result": ...}` |
| `scaffold` | creates the port's crate and its `TASK.md` |
| `verify` | builds the port and replays the recorded calls against it |
| `enable` / `disable` | switch the app to the port and back; the file comes back byte for byte |

Most of that is shared. A language that can load a native library only has to write the first three and the switch:

- **The crate, TASK.md and verify** come from `src/native.rs`: the port is a `cdylib` with one C entry point (`fa_call`: a JSON array of arguments in, `{"ok": result}` or `{"error": message}` out), and verify replays the recordings against it without the language's runtime. A backend fills in a `Flavor`: type names, default values and the rules an agent needs to hear about the language.
- **Temporary edits** (a recorder line for one run) go through `native::Patches`, which restores every file even if the run is killed.
- **Lasting edits** (the block `enable` adds) go between markers from `backend::insert_marked`, which `disable` strips.
- **Edge cases**: at the end of a recorded run the recorder asks the original function for answers to special numbers, non-ASCII text, empty and bigger inputs, and writes them as `"derived"` cases. Copy the lists from an existing recorder so every language is tested the same way.

`src/powershell.rs` with `src/powershell/` is the newest and smallest example of the whole path; `src/php.rs` shows the variant for languages where a function can't be swapped at run time (a line goes inside its body instead). Add an example app under `examples/` with a `reference/port.rs`, an end-to-end step in `.github/workflows/ci.yml`, a row in `src/languages.rs` and a check in `src/doctor.rs`.

## Following one port: Python

What `fast-anything port` and `fast-anything verify` run for a Python app, and the function where each step starts.

| step | where | what it does |
|---|---|---|
| CLI | the `Cmd::Port` and `Cmd::Verify` arms of `run` in `src/main.rs` | the match arms call `pipeline::port` and `pipeline::verify` |
| pipeline | `pipeline::port` and `pipeline::verify` in `src/pipeline.rs` | picks the function, makes the crate folder, then reaches `record`, `scaffold` and `verify` through `Lang::record`, `Lang::scaffold` and `Lang::verify` in `src/backend.rs` |
| record | `pipeline::port`, `python::record` in `src/python.rs`, `cmd_record` in `src/python/runner.py` | runs the app again with `Recorder.wrap` (`src/python/runner.py`) around the function and writes `recordings.jsonl` |
| hold-out | `pipeline::port`, `backend::hold_out` in `src/backend.rs` | moves every 5th recorded call out of the crate, so the port never sees it |
| scaffold | `pipeline::port`, `python::scaffold` in `src/python.rs` | writes `Cargo.toml` and `TASK.md` |
| verify | `pipeline::verify`, `python::verify` in `src/python.rs`, `cmd_verify` in `src/python/runner.py` | builds with `backend::build` (`src/backend.rs`); `python::verify` replays the cases; `cmd_verify` compares each result with `same` |

The CI step "end to end on the demo" (in `examples/fuzzy-dedupe`) runs `scan`, `port`, `verify`, `enable`, `check` and `disable` with a reference port instead of an agent, so it covers this whole path.
