# Changelog

## 4.5.2

- Java, Kotlin, C, C++, Lua and Blood now get the line, the cause and the waits. Fourteen languages are complete.
- Java and Kotlin need JDK 17 or later, no longer 22. Kotlin programs started with `java -jar` work, not only Gradle.
- C and C++ work on Linux and macOS too, from the compile command or from a program built with `-g`.
- In Kotlin, a search written `!list.contains(x)` is recognised.

### Find and explain

- On Node 24, the time of a function that the compiler puts into its caller, such as one that calls `Math.sin`, goes to that function. It was given to the file.
- In Python, threads that run the same function side by side and an idle event loop are counted once. They could show more time than the run took.
- A file read again and again at the top level of a script is named, and so are sleeps inside a pool of threads.
- `.filter(…)[0]` and a Python list built with an `if` are recognised as searches. A search that takes most of the time of a repeated call is named as the cause, with its own line.
- Kotlin functions that take or return a function keep their name, and `go run -buildvcs` finds the package. Reported by 0xKattyEye in #268 and #269.
- The leak check shows the line that allocates, and its JSON holds the trend of the whole run. The trend was reported by 0xKattyEye in #270.

### Check and compare

- When the new version fails, prints something else on standard error or the program changes its output by itself, the answer says so. Some of these were "I cannot tell".
- The output of a failed test keeps its lines and names your files, not those of the private copy.
- Calls with huge made-up numbers are asked last and given up sooner, so more of the other calls are compared.
- `compare --base` says "Better" with the number when the new version is clearly better.
- Deleting the private copies of a large project is about three times faster on Windows.

### Command line and agents

- A wrong command or option gets "Did you mean …?". Agents are told which arguments a tool takes.
- `languages` shows its notes whole, `doctor` lists what is missing in one line, and limits, services and `compare` say more plainly what happened.

## 4.5.1

A big update. Fast Anything now finds and explains slow code and checks your edit. It no longer edits code. See the [upgrade guide](docs/upgrading.md) and the [contributors](CONTRIBUTORS.md).

### New way of working

- Four functions, the same on the command line and as MCP tools: `find`, `explain`, `compare` and `check`. You or your agent edit the code.
- One Rust program, `fast`. npm only installs it and starts it. `fast` and `fast-anything` are both command names.
- `fast` alone opens a menu. `report`, `history`, `init`, `languages`, `doctor`, `mcp` and `pr` are there too.

### Find

- One problem for each cause, with its line, share of the run, evidence, what to try and what must stay the same. Each says whether the cause was measured, read from the code or unknown.
- Waiting is named as such: polling, lock waits, idle pauses, serial waits and repeated reads.
- Searches through a list and lists matched one by one are named. Idea and case for the matching by Jaikishan Bagul (ProNoob-Dev) in #267.
- Go, Rust, C#, PowerShell and Shell now get the line, the cause and the waits as well, like Python and JavaScript. In Rust the waits are measured on Windows only so far.
- C and C++ built with `cl` get the same on Windows, from the compile command or from a program with its `.pdb`.
- Waiting for another program, the network, a database or a disk is named, in place of "CPU time".
- Three language levels: complete, functions only, whole command. `fast languages` lists them.
- Options for resources, allocations, input sizes (`--sizes`), memory leaks (`--leaks`) and local services (`--scenario`).

### Explain

- Line, cause, callers and callees, time lost, best possible gain and how sure it is.
- When a heavy computation in an interpreted language takes half the run or more, it can ask whether to prepare a port to Rust. It never does it.

### Check

- Compares your files with the copy that `find` measured, in private copies, with the runs taken in turns. Answers whether it is faster and whether the result is the same.
- For Python, JavaScript and TypeScript it can repeat single calls, and says how many planted errors those calls caught, with a warning when they missed some. Reported by FelicioX in #265, proposed by Guailoudou in #266.
- Also limits (`--max-time`, `--max-memory` and more), a check plan (`--plan`) and noise (`--noise`).

### Compare

- Compare saved runs function by function, or two versions with `--base`.
- `--find-commit` names the commit that slowed the command.

### For agents

- Four MCP tools replace the earlier catalog. Answers carry an `outcome` of `found`, `passed`, `failed`, `unclear`, `needs-input` or `error`.
- One short skill, `fast-anything`, replaces the five skills.

### Removed

- Automatic optimization, ports to other languages, apply and undo, and file-size measurement. Run `undo` with 4.5.0 before upgrading if you want to take an applied change back.
- The TypeScript engine, the older examples and the older documentation pages.

### Faster and lighter

- The npm package no longer brings JavaScript libraries. It installs one program for your system.
- A private copy is no longer read again, file by file, after each run. Investigated by maralski in #263 and #264.

### Fixes

- A made-up input that both versions fail on no longer counts as a changed result.
- Import time no longer includes the work a module does at its top level. Slow code outside functions is named by its file and line.
- Shares and the best possible gain are measured against the real run time, not one that includes a slower start under the probe.
- A timer set inside a library, such as a database driver, is no longer read as a pause of your program.
- C# programs start on macOS and Linux also when .NET is installed outside its usual folder.

### Upgrade

- Old command names say what replaced them. In `fast-checks.json`, remove checks of kind `size`. `.github/fast-anything.json` stays valid.
- Run `fast mcp --config json` again and update your agent's settings.

## 4.5.0

See [agent setup](docs/agents.md) and [contributor credits](CONTRIBUTORS.md).

### Profiling and diagnosis

- Align `languages` and `doctor` with the 21 source families that have built-in function timing. Vue and Svelte expose component calls and profile generated JavaScript on Node.
- The JSON inventory now reports `profile` as `builtin`, `node` or `custom`. Use `replay` to distinguish integrated replay, automatic probes and drivers. Ruby call replay now works with JSON 3.
- Add `fast_diagnose` alongside the 14 existing MCP tools. Report measured child process costs where available, gaps in function coverage and steps for investigating wrappers.
- Compare saved scans, inspect input scaling and estimate timing noise with `compare`, `scale` and `noise`.
- Separate build time from runtime. Report repeated inputs by call site, costly imports, callers and incomplete samples. Represent unavailable call counts as null.
- Reuse compatible source graphs, follow more TypeScript re-exports and group Python edits by file.

### Verification and delivery

- Estimate the cost of copying, building, checking, warming up and comparing programs. Keep the trial available when verification needs more time.
- Configure project builds before scanning. Flag stale compiled targets and explain when a port can supply its own build command.
- Support batch search and whole-command edits across multiple files. Use `--confirm` for a second comparison of the selected patch in fresh copies. Isolate these sessions from clients that cannot enforce confirmation.
- Record paired rounds, early settlement, interference warnings and replay gaps. Keep fixed-run controls for reproducibility. Expose patch digests for comparison with a delivered diff.
- Tighten executable lookup, temporary copy checks, private file exclusions and Windows command quoting.

### Distribution

- Check version metadata, archived measurements and installed package contents before release. Validate the main and legacy MCP catalogs and the six native package targets.

## 4.0.1

Fast Anything 4 is free and open source. Run `fast-anything` to open the guided terminal or `fast-anything demo memory` to try it on an included example.

- Profile CPU time, memory, I/O and GPU counters where supported. Check for memory growth and compare build sizes.
- Run a saved check plan, investigate a regression across commits or compare two local revisions with `fast-anything pr`.
- Review measurements in the offline studio and inspect patches before applying them.
- Keep the Windows executable lookup and snapshot protections from 3.5.0.

### Fixes

- Start CLI help without loading the runtime validation library.
- Keep credentials out of local revision comparisons using the same exclusions as project snapshots.
- Preserve the original TypeScript filter when a lookup could change how getters or custom arrays behave.
- Verify built-in compilers before recommending them in an explicit port plan.
- Remove the project copy a failed scan left in the session store.
- Report a `timeout` too long to represent as an error instead of stopping the worker.
- Let `doctor` and `languages` run when the saved data sits inside the current folder.
- Suggest a whole-run scan or another function when no call of the chosen function could be recorded, instead of "Retry".
- Suggest an `undo` that `fast_undo` accepts after an interrupted apply.
- Name the typed command's own help after a wrong option, and say plainly when a session id is unknown.
- Stop flagging a log line right before `return` or `throw` as I/O in a loop (JavaScript, TypeScript and Python).
- Run the batch example where Windows hides the current folder from `cmd.exe`, and point `fast-anything-llvm.cmd` at `target\toolchains`.

## 3.5.0

### Security

- Windows: a `git.exe` or another tool inside the project is no longer run in place of the one on `PATH`, read-only commands included. If you use Fast Anything on Windows with repositories you did not write, update.
- Private copies also leave out `.netrc`, `.git-credentials`, `.envrc`, `id_rsa` and `id_ed25519`.

### Faster

- Commands start without loading `zod` and `yaml`: in our measurement on Windows `--help` went from 472 ms to 157 ms and `inspect` from 281 ms to 197 ms.

### Fixed

- Rust: a program with an `async main`, such as one under `#[tokio::main]`, now gets a function profile. (#254, @noegng)
- TypeScript: the first-match lookup rewrite leaves custom arrays, getters and type predicates alone. (#253, @brixtonpham)
- Built-in edits change the focused function when an earlier one has the same code. (#249, #250, @ZeroTrustZein)
- Lengths and sizes too large to hold are refused instead of crashing or saturating. (#251, @baimocn)
- Python: the reported peak memory includes child processes the run waited for. (#247, @KTakahiro-muse)
- A session lock left empty by an interrupted run no longer blocks the project.

## 3.2.0

### Added

- Rust: `scan` on a Cargo project, a `cargo run` command, a built program or a single `rustc` file now names the hot functions. It times them in a private build and leaves your sources as they were. See [Languages](docs/languages.md) and `examples/rust-cargo`.

### Fixed

- Node: queries through `pg`, `better-sqlite3` and `mysql2` are timed when the program imports them from an ES module. (#243, #244, @gabogoses, @tannn86)
- Package scripts: `npm run -w`, `pnpm --dir`, `yarn workspace`, `bun --cwd` and arguments after `--` are read correctly from a raw command. (#241, @brixtonpham)
- Ruby: a function that calls `shuffle` or `sample` without a seed is marked as not deterministic. (#245, @tannn86)

## 3.1.1

### Changed

- A shorter README, with a link to the V4 preview. No change to the tool.

## 3.1.0

### Fixed

- PowerShell: profiling and recording pass on only the parameters the caller gave, so `[ValidateSet]` and similar no longer break the run. (#227, @graviton711)
- Windows: `doctor` and `plan` find tools installed as `.cmd` or `.bat`. (#238, @brixtonpham)
- `PROOF.md` and the HTML and JSON reports are refreshed after `verify`, `apply` and `undo`. (#228, @gkgy)
- A port target counts as available only when its tool really runs, not when a stub is on `PATH`. (#228, @gkgy)
- A program left out of the private copy by `.gitignore` is now explained, with the rule that matched. (#228, @gkgy)
- `PROOF.md` shows commands and messages as written. (#240, @rudycelekli)
- Better detection of I/O, clock and random calls in PHP, C and C++, Kotlin, Python and JavaScript. (#233 to #237, @tannn86)

## 3.0.0

V3 is a rewrite. It measures a real command, tries changes in private copies and delivers a verified patch. Coming from 1.x? Read [Moving from V1 to V3](https://github.com/EL4CTEO/fast-anything/blob/v4.5.0/docs/migrating-from-v1.md) first: the commands and the install have changed.

### Added

- Same-language fixes with `--native`, next to ports with `--port`. `--auto` compares both on one baseline.
- Built-in edits for common JavaScript and TypeScript patterns, tried with `go` and combined with `--bundle`.
- `context` explains a hotspot from a saved scan: callers, dependencies, I/O and the checks that apply.
- `prepare`, `verify`, `diff`, `apply` and `undo`. Every trial runs in its own copy. `undo` restores the original bytes.
- Call replay with held-out calls, generated cases and planted bugs for Python, JavaScript and TypeScript. Function profiling for 15 languages. `--whole` for any program with repeatable output.
- A timing verdict that interleaves the original, the candidate and a second original, and reports a 95% interval, the noise and the peak memory ratio.
- A close first timing is extended once, from 7 to 21 runs per side, before the verdict. `--runs N` fixes the count. `[proof] max_runs` sets the limit.
- Projects driven by a build tool can be verified. Folders the project's own `.gitignore` covers, such as `.gradle/`, `build/`, `bin/` and `obj/`, are no longer counted as undeclared output.
- An MCP server with 15 tools and four skills. The CLI and the server share sessions.
- An offline HTML report with a zoomable flame graph and every raw sample.
- Prebuilt workers for Windows x64, Linux x64 and arm64 (glibc), and macOS arm64 and x64.

### Changed

- The CLI now needs Node 24.14 or newer.
- `go` without `--agent` no longer calls a coding agent. It runs built-in edits or prepares a copy for you to edit.
- Results are delivered as a patch. `enable` and `disable` are replaced by `apply` and `undo`.
- Sessions are stored under `~/.fast-anything`. Set `FAST_ANYTHING_HOME` to move them.

### Removed

- `port`, `enable`, `disable`, `check`, `bench` and `import` as commands. The migration guide lists the replacements.
- `scan --android`. Device profiling stays in 1.x.
- `cargo install fast-anything`. The crate stays at 1.x.

## 1.8.2

- `report`: pipes in function IDs are escaped in Markdown tables, so a generic or union type no longer breaks the table (#217).
- New logo: the F mark, a custom wordmark and the brand colours.
- The README points to the official site under Install.

## 1.8.1

A code-review sweep over every backend: 49 verified fixes, each with a regression test.

- Python: calls the tool makes to the original on made-up inputs are time-limited, so a hanging function can't stall `port` or `verify`. A recursive or self-referential value, or a string with lone surrogates, drops only that call from the recording. NumPy scalars keep their dtype, and NaN or inf record as valid JSON. Returned dicts scaffold as `PyDict` and `bytearray` as `Cow<[u8]>`. Functions wrapped by a decorator such as `lru_cache` are blocked, since the port would replace the decorator. The interpreter query reads UTF-8, so a user folder with accents works.
- Node: `describe` finds the right body for multi-line arrows and for functions whose return type is an object type. `verify` passes the app's `--require`, `--import` and `--loader` flags to the runner, and says why the original failed to load. The recorder keeps within a 64 MB budget. `BigInt`, typed arrays, `Set` and `Map` compare strictly, and NaN, Infinity and -0 inside typed arrays are recorded. Destructured parameters compile.
- C and C++: a multi-line `#define` in a CRLF file no longer leaks into the next function, non-ASCII bytes in a signature no longer break the parser, `long` is 32-bit on Windows, nested, `inline` and anonymous namespaces are bridged, and the bridge loads a port from a path with non-ASCII characters.
- Java and Kotlin: JFR samples keep 64 frames, so callers deep above the leaf are credited. JFR options with spaces are passed as separate arguments. Kotlin string and char literals, and `fun interface`, no longer confuse the parser. A non-ASCII comment after the release version no longer panics. Java `!`, `~` and unary minus are no longer counted as writes.
- Go: package state declared in other files is seen, helpers in sibling files show up as calls, files mode passes absolute paths, `_` parameters are named by position, replay has a time limit, and the profile ranking is linear instead of quadratic.
- C#, PowerShell and Swift: C# overloads are told apart. PowerShell reports a failed native command mid-script correctly. The C# bridge tracks call frames per thread. The Swift bridge is per port and its timing is per thread.
- PHP, Ruby and R: PHP finds sources across the project root (skipping `vendor`, `node_modules` and the like). Ruby methods are keyed by their definition line, so two methods with one name stay apart. Ruby handles `-C`, `-I` and `-r`, and snapshots string arguments at call time.
- CLI, MCP and Android: `adb` output no longer mixes stderr into results, the MCP server honors `-C`, tool arguments are validated, and `scan --duration` rejects zero, NaN and absurd values.
- CI and docs: the release workflow has a `verify-tag` job, and publishing needs it: the tag must match `Cargo.toml`, both plugin manifests, the npm package and a `## <version>` heading in this file. SKILL.md now covers Swift and CUDA and the `src/port.rs` layout.
- `port` and `go` pick, among overloads that share an id, the one worth porting instead of the first listed (a delegating `work(n)` over the hot `work(n, mod)`); an overload that calls its sibling now covers it, and `go` ports each id once.
- Ids that differ only by case or punctuation (`work` and `Work`, `a_b.f` and `a.b_f`) no longer overwrite each other's crate, recordings and library: when a new port's folder or extension name is already taken by another port, it gets a short tag of its exact id. Every other name is what it has always been, so existing ports and hand-written ones keep working. Java, Kotlin, C#, PHP, Go and C-family ports whose bridge files would still collide say so instead of overwriting.
- `scan --duration` no longer waits for a helper process the app left running that still holds its output pipes: it returns about two seconds after the app ends.
- `--agent`: the log tail is shown even when the agent wrote it in the console's code page, and an agent that exits before reading its prompt is reported by its exit status instead of a broken pipe.
- A `.fast/state.json` that can't be parsed now says how to recover; `scan` moves it aside to `state.json.bad` and starts over, and `clean --all` removes `.fast`. A state without the scan command no longer panics `port`.

## 1.8.0

- `scan`: a function is marked "port it" only when its own code (plus the helpers a port would cover) takes at least 2% of the run. Functions whose time is in callees or I/O now say "time is in callees/I/O" instead of "port it".
- `scan --keep-failed` (Python): rank the profile of an app or test suite that exits non-zero or raises, with a note that the run failed. Without it, a failing run still aborts the scan.
- Python: a hotspot that takes and returns the same dataclass or NamedTuple no longer scaffolds an uncompilable PyO3 return type (#209).
- Python: the port brief warns about `str.split()` splitting on the four extra whitespace characters U+001C to U+001F and `round()` rounding ties to even (#213).
- C and C++: functions with the brace on its own line or a multi-line signature keep their full signature and line (#210).
- Scaffolds escape `crate`, `self`, `super` and Rust 2024 keywords in generated identifiers (#211).
- `scan`, `port` and `record` no longer abort when the project path holds the search-path separator (`:` on Unix, `;` on Windows): multiprocessing workers just aren't hooked, with a warning. `--keep-failed` no longer calls a clean `sys.exit(0)` a failure (#212).

Thanks @nasif-naseef, @aidless, @brixtonpham and @Sinfinal.

## 1.7.0

- Swift 6+ support for SwiftPM executable products and macOS Xcode app schemes. Scan, record, verify and benchmark deterministic Swift functions, then restore the original sources with `disable`. (#198)
- CUDA host profiling and verified Rust ports for deterministic host functions in nvcc builds. Use `cuda-trace` to capture kernel launches, transfers and CUDA API activity with Nsight Systems. (#197)
- Experimental `cuda-device` builds a GPU module by linking explicit Rust device code into a CUDA kernel wrapper. The example compares the original and Rust implementations on the GPU.
- The Codex agent preset now uses `--sandbox workspace-write`. (#206, #207)
- Preserve C and C++ link argument order, restore source files byte for byte, and protect temporary source edits when multiple runs use the same project.

Thanks @mohitkap12-a11y, @KiaroSama and @Phat0101.

## 1.6.0

- New `check` command for CI: verify enabled ports, compare whole-app output and paired timings, and emit a Markdown or JSON verdict. Set `--max-slowdown` to a percentage budget. Bench results now retain the individual wall-time samples.
- Recording large calls: holdout selection skips unused argument and result values during JSON decoding.
- Python: scaffold positional and keyword variadics (#203). Keep the original shape of zero-dimensional NumPy arrays (#204); re-record affected inputs to repair old recordings.
- Android reports now include captures in nested output directories (#205).

Thanks @Raktim94 and @shiaho777.

## 1.5.1

Fixes from the issue tracker.

- Python: `scan -C` finds the project's files when the directory is a symbolic link (#199, #202).
- Bun, Node, Deno: a function with a parameter typed from a runtime module (`Database` from `bun:sqlite`, `Stats` from `node:fs`) is blocked in `scan` with "takes Database from bun:sqlite, which isn't plain data" instead of being recommended and then rejected by `port` (#200).
- A helper that a portable caller covers is now labelled "covered by X" in `scan`, `status` and the report, not "ported inside X": a Rust caller may still call the original helper (#201).
- Test: the too-cheap-to-time test no longer flips at the threshold on macOS (#196).

Thanks @viwe-monai and @coygeek. Swift (#198) and the roadmap's excluded languages (#197) stay on the roadmap, see docs/LANGUAGES.md.

## 1.5.0

PowerShell, and a roadmap for the languages people asked for (#193).

- **PowerShell**: `fast-anything scan -- pwsh app.ps1` (PowerShell 7+ on Windows, Linux and macOS) or `powershell -File app.ps1` (Windows PowerShell 5.1). Functions in scripts, dot-sourced files and modules are ranked, recorded, verified and switched like any other language, entry-script functions included. The demo runs 14× faster end to end (`examples/fuzzy-dedupe-ps`).
  - Read with PowerShell's own parser: `scan` says when a function does I/O, isn't deterministic, uses or writes outer variables, takes pipeline input or runs a program.
  - A port gives its caller what the pipeline would: nothing, one value or an array (`ps::Output` in the crate).
  - `scan --duration` works for scripts that run until closed.
- `fast-anything languages` (and `--json`): the languages it speaks, which runtimes are installed here, and the roadmap.
- `docs/LANGUAGES.md`: where every requested language stands and why, and how a backend is added.
- `doctor` checks for PowerShell.
- R: #189 (warning when an enabled module is sourced from `Rscript -e`) is fixed since 1.0.0.

Thanks @KiaroSama and @coygeek.

## 1.0.0

First stable release. The commands, flags and `--json`/MCP output you use today are now the stable interface.

- R: the generated shim no longer warns when a module is sourced from `Rscript -e` (no `--file=` argument); regression test added (#189).
- `port --attempts` and `--samples` now show their help text.
- README: the wordmark follows GitHub's light/dark theme (#194).
- License: MIT or Apache-2.0, at your option (was MIT).

Thanks @noname9006 and @coygeek.

## 0.9.2

- `scan` and `go` accept the app command with or without `--`, which PowerShell drops (#175, #179).
- Node: an entry script guarded by `process.argv[1] === fileURLToPath(import.meta.url)` (or the `pathToFileURL` form) can be ported (#174).
- Node: `port` refuses a function whose Map or Set would reach Rust as `{}`, and says why (#177).
- Python: `sys.getrecursionlimit` no longer blocks a function; `sys.setrecursionlimit` is reported as "changes interpreter state", not I/O (#176).
- `verify`: says when it switches a failing port off, under `--json` and MCP too (`switched_off`), and when a port is still switched on (#178).
- Dependencies: anyhow 1.0.105, clap 4.6.10. CI runs on Python 3.15, Node 26, Ruby 4.0 and PHP 8.5.

Thanks @nickfast2025, @pasjonatprogramowania and @HunterSpence.

## 0.9.1

- PHP: `scan` no longer aborts on a trailing comma after the last parameter or an empty parameter list split over two lines (#171), nor on source files that aren't UTF-8; files are patched as bytes and restored byte-identical (#172).
- `scan`, `status` and the report show a helper blocked only by where it lives or its signature as "ported inside" its portable caller instead of as blocked (#142).
- README: the Results note that ports use every core, so whole-app speedups scale with the machine's thread count, with an independent reproduction (#169).

Thanks @alekb, @leodalaqua, @brixtonpham and @dgtlchika.

## 0.9.0

- `scan --android <package>`: ranks an Android app's own methods on a device with adb + simpleperf, with device and build metadata; the report shows it as on-device (ART) evidence (#136).
- `scan --explain`: says what a scan would profile (language, runtime, Android modules and their layout) without running the app (#136).
- `scan --calibrate`: times the app without the profiler and shows the profiler's overhead (#142).
- `scan` keeps what the app printed in `.fast/app.log` (#142).
- Node: a low-attribution scan says where the rest of the run went (#164).
- README rewritten; demo GIFs show the current output.

Thanks @JuggyBob and @brixtonpham.

## 0.8.11

- `import gfxinfo`, `json`, `perfetto`, `simpleperf`: keeps evidence measured on an Android device with its device and build metadata and a SHA-256 of the raw input. The report shows it in its own "On-device (ART)" section and never as a speed-up against the host numbers; Perfetto and simpleperf files are stored, not parsed (#143).
- `doctor`: a JDK found through `JAVA_HOME` that is older than 22 shows as too old instead of not found; `adb` is listed as not used (#136).
- `scan`: notes when the profiler has no call counts, and when most of the run is outside the app's functions (#142).
- `report`: says when no port is switched on any more (#142).

Thanks @JuggyBob.

## 0.8.10

- `scan` and the report show a function's own time next to its total, callees included (#163, #142).
- `scan`: when a Gradle project with an Android module can't be scanned, the error says Android apps run on ART and only desktop JVMs are profiled (#136).

Thanks @brixtonpham and @JuggyBob.

## 0.8.9

- `--json` for machine-readable output (#145).
- Java and Kotlin: NaN and infinity pass between the app and the port (#162); C and C++ too (#150).
- `bench`: waits for the app when reading its output fails (#148); the report says when and where it ran, with the scan that chose the ports (#149).
- `verify`: refuses to enable a port too cheap to time per call (#151) and deletes the working copy of held-out calls (#147).
- Python: typed PyO3 defaults and string-literal unescaping (#156), shadowed stdlib names (#155), package re-exports (#154). Node: shadowed IO names and pure crypto/fs (#153), ES module syntax without `"type"` (#152).
- Tests build C without FMA contraction (#160) and enable the port before `bench` on Windows (#157); TASK.md notes an empty f64 sum is -0.0 (#146).

Thanks @Plastic-time, @Butterski, @mohitmishra786, @brixtonpham and @JuggyBob.

## 0.8.8

- `bench`: rounds with an A/A control (the original against itself), a faster/slower/noise verdict, and CPU time next to wall time (#138).
- `verify`: floats compare relative to their size (or their array's largest value), and -0.0 isn't 0.0 (#139).
- `port`: every 5th recorded call is held out from the agent, so a port can't special-case the calls it was shown (#141).
- C: the app calls the port through a typed entry point instead of JSON: no per-call JSON overhead, and NaN/infinity results come back as they are (#140).
- Python: ports build without LTO like the other languages, 4–9× faster rebuilds (#137).
- Go, C#, PHP: NaN and infinity pass between the app and the port (#130, #132, #134). Python: `Pool` workers' profiles and recordings are no longer lost (#128).
- `bench` refuses to run with no ports enabled; the report says "slower" when the app got slower; `doctor` exits 0 when scanning works without Rust (#142).

Thanks @Butterski, @mohitmishra786 and @JuggyBob.

## 0.8.7

- Go: variadic functions (#111), functions returning `(T, error)` (#107), and functions next to `main()` (#103) can be ported.
- Java and Kotlin: functions with varargs can be ported (#109, #113); Java and PHP record edge cases (#93, #95).
- C/C++: the bridge's variables no longer clash with parameter names (#99); an array's length is recorded (#97).
- Node: CommonJS exports (#80), regex literals (#88), I/O through imports (#102) and UTF-8 BOM files (#86).
- Python: pure stdlib calls no longer block a function (#82); UTF-8 BOM files (#86).
- Ruby: NaN and infinity cross the bridge (#91).
- `scan`: mutually recursive functions leave one to port.
- `scan --duration 30` works for every language, not only C# (#115).
- Kotlin: functions with an expression body can be ported (#123). Ruby: methods with `*rest` or keyword arguments can be ported (#125).
- C/C++: derived and edge cases run in child processes, so one that crashes or hangs is skipped (#105, #121); Java records edge cases too.
- PHP: functions in braced namespaces can be ported (#117).
- Python: `@classmethod`s that don't use `cls` can be ported (#119); Windows `py -3.13` launcher selectors work with `bench` (#84).
- Plugin: agents marketplace and Codex plugin.

## 0.8.6

- C#: apps start through their own launcher (`App.exe`), as `dotnet run` does, so WinUI 3 / Windows App SDK apps no longer crash with `0xc000027b` (#79).
- C#: `scan --duration 30` stops a GUI or server after 30 seconds and ranks what ran (#79).
- C#: async methods, lambdas and local functions count toward the method that holds them; waiting threads no longer dilute the shares (#79).
- C#: when the time is in libraries reached from `Main` or async code, `scan` says which; `dotnet test` gets a clear explanation (#79).
- `doctor` tells "ready to scan" from "ready to port": scanning doesn't need Rust (#79).
- MCP `fast_scan` returns `why_not` for each function and the scan's notes.
- `clean` removes the build cache; `clean --all` switches every port back and resets `.fast` (#76).
- Python: a repeated SIGTERM no longer cuts off a worker writing its results.

Thanks @JuggyBob and @ashp15205.

## 0.8.5

- `scan`: a function whose helper does I/O or is nondeterministic is no longer ranked portable (#75).
- Python: I/O and randomness reached through an import alias are detected (#77); `os.environ`, `sys.argv` and the standard streams block without a call too (#78).

Thanks @OnurrUgur.

## 0.8.1

- `build` and `enable` require the Rust sources that passed verify (#67, #64).
- `go --agent` restores the best attempt's Cargo files, `build.rs` and sources (#68, #65).
- `disable` refuses a block with a missing marker instead of reporting success (#69, #66).
- `scan` and `status` trim long function ids from the front, so the function name stays visible (#72, #71).
- Python: `with multiprocessing.Pool(...)` workers are profiled and recorded on Windows (#74, #73).

Thanks @Jack-mi and @Plastic-time.

## 0.8.0

- R apps: `Rscript app.R`, through the C bridge and base R's `.C()`; no packages or R headers (#58).
- Kotlin/JVM: Gradle apps with sources in `src/main/kotlin` (#63).
- Python: ports functions that take or return NumPy arrays (#49), dataclasses and NamedTuples (#47); profiles and records inside `multiprocessing` workers (#51).
- Python verify tells tuples from lists; a `tuple[T, ...]` return stays a tuple (#60).
- Node.js: static methods can be ported (#43).
- An enabled port is no longer reported as stale because of its own block (#62).

Thanks @mohitmishra786 and @vaibhavppandey.

## 0.7.0

- JavaScript/TypeScript apps also run on Bun and Deno (#55); `doctor` checks them.
- Node.js: `worker_threads` are profiled and recorded too (#53).
- Warns when the original changed since its port was recorded (#29).
- `disable --all` switches every port back at once (#41).
- Python: `scan` runs through `uv run`, `poetry run` and other env runners (#34).

Thanks @mohitmishra786.

## 0.6.2

- npm: the launcher sets the binary's execute bit, fixing `EACCES` on macOS and Linux (#27, thanks @podsni).
- Python verify only accepts the exception type the original raises; a Rust panic no longer counts (#23).
- `build` won't put an enabled port live if its Rust changed since verify (#25).
- `doctor` checks minimum runtime versions and PHP's FFI extension (#31).
- `go --agent` sends a right-but-slower port back to the agent for speed, and keeps the best right attempt (#35).
- `verify --all` re-checks every port (#38).
- MCP: progress notifications during long tool calls (#44).

Thanks @mohitmishra786.

## 0.6.1

- Python: verify tells ints from floats (#9); `@staticmethod`s can be ported (#13).
- Node.js: verify checks functions that aren't exported (#15); entry-script functions port when the main code sits under `if (import.meta.main)` or `require.main === module` (#17); `const` functions port (declared with `let` while enabled, put back on disable) (#19); typed-array edge cases, `Uint8ClampedArray`, `Buffer` and `Set<string>` (#22). Thanks @mohitmishra786 and @ashp15205.
- `bench` warns when the app prints something else with the Rust ports (#11).
- C/C++: Intel oneAPI compilers (`icx`, `icpx`, `dpcpp`); `-fsycl` builds profile host code only (#21, thanks @Asahi-Prv).

## 0.6.0

- C# / .NET 8+: `fast-anything scan -- dotnet run -c Release`. Profiled with the runtime's own EventPipe sampler (nothing to install), sources read with Roslyn, ports called through NativeLibrary. Static methods taking numbers, strings, arrays, lists and string-keyed dictionaries; verify adds edge cases and shrunk inputs. Thanks @JuggyBob for the request (#3).
- `port` refuses functions that change their arguments in place (seen while recording): a port only returns a value, so verify could pass a port that drops those changes (#4).
- Python: parameters with non-literal defaults and keyword-only parameters get valid PyO3 signatures (#5, thanks @mohitmishra786); TASK.md shows an empty set as `set()` (#7).
- Ports rebuild about 4× faster after each edit (no LTO, parallel codegen; no measurable runtime cost).

## 0.5.1

- Python: keyword arguments get edge cases and smaller inputs in verify; `bytes`, `bytearray` and `tuple[T, ...]` map to Rust types; fixed generated byte literals. Thanks @ashp15205 (#1).

## 0.5.0

- Edge cases in verify: NaN, ±infinity, -0.0, 0 and ±1, non-ASCII text (accents, CJK, emoji, combining marks), empty and up to 4,096-item inputs, built from the recorded calls and answered by the original. Python, Node.js/TypeScript, Ruby, Go and C++.
- A port that's right but slower per call than the original (the call into Rust costs more than the work) isn't enabled; `enable --force` overrides.

## 0.4.0

- C and C++ (gcc or clang): `fast-anything scan -- clang -O2 main.c lib.c`. fast-anything builds the app itself, profiles every function for one run, and loads ports with LoadLibrary or dlopen. C ports take numbers, strings and `const T *` + length arrays; C++ ports also take std::string, vector, array, map and pair.
- Java apps built with Maven (`mvn -q compile exec:java`) or Gradle (`gradle -q run`): sources come from `src/main/java`, every JVM the build starts is profiled, and Gradle runs without its daemon.

## 0.3.0

- PHP (8.1+): apps run as `php app.php`. Profiled with a one-line timer per function for one run, parsed with PHP's tokenizer, ports called through the FFI extension.

## 0.2.0

- Java (22+): apps run as `java App.java`. Profiled with Flight Recorder, parsed with javac's own parser, ports called through the FFM API.
- Go (1.22+): apps run as `go run .`. Profiled with pprof, bench times a prebuilt binary so the compiler isn't counted. Ports load through the Windows loader or dlopen.
- Ports for the C-bridge languages are now verified by fast-anything itself, in a child process, so a crashing port can't take it down.
- Temporary edits made while profiling or recording are backed up in `.fast/backup` and restored even after an interrupted run.

## 0.1.0

- Profile, port, verify, enable, bench and report for Python (PyO3), Node.js/TypeScript (napi-rs) and Ruby (C ABI + JSON via Fiddle, no headers needed).
- Ports functions in the entry script too, when its main code is under a main guard.
- Ports the outermost hot loop, with the helpers it calls, so the app crosses into Rust once instead of per call.
- Verifies against up to 500 real recorded calls plus derived cases (shrunk inputs answered by the original).
- `go --agent claude|codex|<cmd>`: the whole loop in one command. `doctor` checks your toolchain.
- MCP server (`fast-anything mcp`), Claude Code plugin and agent skill.
- npm (`npm i -g @el4cteo/fast-anything`) and crates.io packages, prebuilt binaries for Windows, macOS and Linux.
