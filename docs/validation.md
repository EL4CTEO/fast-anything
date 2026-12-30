# Local validation

## Private macOS check

In a private development checkout, open **Actions → Private macOS check → Run workflow** and select Apple Silicon (`macos-26`) or Intel (`macos-26-intel`). Each manual run uses one GitHub-hosted Mac for up to 15 minutes. Check the account’s included usage before starting. The workflow never publishes a package or a release. Pushes to the private repository skip the public build and release jobs.

The check verifies native binaries, reports and resource limits, runs memory checks and installs the local package to exercise the CLI, MCP, apply and undo. It uses a release build without link-time optimization for faster compilation. A pass covers the selected architecture and tests only. It does not establish a release benchmark or validate graphics hardware. Cross-compiling on another OS cannot replace the native check.

## V4 preview

Start with the [V4 studies](v4-benchmarks.md). They include the 12-project scanner comparison, separate code changes timed end to end, a historical memory leak, verified delivery sizes and a rejected Blender trial. The [interactive page](benchmarks/v4-real.html) works offline. Historical sections below refer to their listed versions.

The repository and library measurements below were made with the 3.0.0-alpha.2 build on Windows x64. The toolchain was Node 26.14.0, npm 12.2.3, TypeScript 7.0.2, Rust 1.100.1, Git 2.56.1 and Python 3.15.3. No remote model was invoked. The 3.0.0 checks come first.

## 3.0.0 on live examples

Each row is one complete trial of the 3.0.0 build on Windows x64. It scans a program from `examples`, opens a private copy, makes a real edit that keeps the output and runs `verify`. Times are medians for the whole command. The GPU for the CUDA row was an RTX 3050 with CUDA 13.5.

| Language | Command | Function found | Before | After | Ratio | Verdict |
|---|---|---|---:|---:|---:|---|
| TypeScript | `node report.ts` | `formatTotals`, `allowedAccounts` | 1.03 s | 193 ms | 5.33× | Verified, 136 calls replayed |
| PHP | `php main.php` | `unique_ids` | 537 ms | 87 ms | 6.20× | Verified |
| Rust | built `catalog` | whole workload | 244 ms | 41 ms | 5.92× | Verified |
| C++ | `clang++ -O2 main.cpp` | `unique_count` | 194 ms | 44 ms | 4.42× | Verified |
| Ruby | `ruby main.rb` | `unique` | 608 ms | 223 ms | 2.72× | Verified |
| CUDA | `nvcc -O2 app.cu` | `count_multiples` | 390 ms | 167 ms | 2.34× | Verified |
| Go | `go run .` | `unique` | 483 ms | 294 ms | 1.65× | Verified after the extension from 5 to 21 runs |
| PowerShell | `pwsh -File main.ps1` | `Get-SquareSum` | 570 ms | 350 ms | 1.63× | Verified |
| Java | `java Main.java` | `uniqueCount` | 823 ms | 544 ms | 1.51× | Verified |
| R | `Rscript app.R` | `levenshtein` | 6.51 s | 5.06 s | 1.29× | Verified |
| Kotlin | `gradle -q run` | `levenshtein` | 5.58 s | 4.80 s | 1.16× | Verified |
| C# | `dotnet run -c Release` | `UniqueCount` | 2.45 s | 2.22 s | 1.11× | Verified |
| Swift | `swift run -c release Catalog` | `uniqueCount` | 1.46 s | 1.29 s | 1.13× | Inconclusive after the extension from 7 to 21 runs |

The Swift lower bound was 1.04× against a required 1.058×, so the patch could not be applied. `swift run`, `dotnet run` and `gradle run` include the launcher in every measurement. Build separately for a sharper result, as described in [languages](languages.md#build-separately).

On Windows x64 the 3.0.0 workspace passed 1,799 Rust tests and all 86 application tests. On Ubuntu 24.04 x64 under WSL 2 it passed 1,807 Rust tests and 85 application tests. The remaining one is for Windows only and was skipped. On both systems the packages were assembled as for a release and installed from local archives. The install check below then passed with the prebuilt worker. macOS was not run locally.

These trials found defects that 3.0.0 fixes. Gradle, .NET and SwiftPM projects were rejected because their build folders counted as undeclared output. Folders the project's own `.gitignore` covers are now left out. On Linux, removing a private copy through a path with `..` left the folder behind. One test assumed Windows paths and one depended on thread timing. All three pass on both systems now.

## Twelve public repositories

The [comparison](repositories.md) covers 16,916 tracked files across twelve pinned checkouts. All 108 command outputs matched the expected result. The driver exercises one workload per library, including VS Code’s fuzzy search, NetworkX shortest paths, Vue class and style normalization, and Markdown rendering in Marked. V3 attributed positive self time to a named project function on every run. V1 met this criterion on six projects and had lower median latency. Zod and Vue had a built-in same-language edit at the top of the plan in all six V3 scans each. The other ten projects required a custom edit for the selected focus. The comparison records hashes for the CLI build and both executables. The HTML renderer was updated separately after the scanner build.

### Zod from source

On a full checkout of [Zod 4.1.12](https://github.com/colinhacks/zod/tree/3b946107b6c94b2ac8ff9fb451160c34dc4dd794), Node loaded TypeScript directly with `tsx`. The numeric enum workload built 128 schemas. The first comparison of the `getEnumValues` index was inconclusive with nine runs per side and 96.4% control noise. A second check of the identical patch used 21 runs per side. The median fell from 1,235.9 ms to 948.5 ms, a 23.3% reduction. The speed ratio was 1.30× with a 95% interval of 1.19–1.42×. Peak memory was 1.01× the original.

A second independent session used the same checkout and identical patch after upgrading the probes and adding the stdout checks. Its initial 21-run series was inconclusive with 12.0% noise. On 45 runs per side, the median fell from 1,193.2 ms to 910.4 ms, a **23.7% reduction**. The speed ratio was 1.31× with a 95% interval of 1.26–1.33×. Control noise was 5.3% and peak memory was 1.01×. The [repeat experiment](benchmarks/zod-confirmation-windows-x64.json) includes the earlier inconclusive measurement in that session. The [interactive report](benchmark-zod-source.html) shows all 135 original, control and candidate measurements.

The verifier checked 28 recorded calls, including six held out, and eight generated cases. It caught all three planted errors. Separately, the original and the verified source passed all 766 runtime tests in 67 upstream Classic files. See the [complete timings and test counts](benchmarks/zod-source-windows-x64.json). The compiled npm package below is a separate experiment.

### Vue from source

On [Vue 3.5.13](https://github.com/vuejs/core/tree/6eb29d345aa73746207f80c89ee8b37ff7b949c9), the workload combined 85,000 class and style normalizations. In the first trial, the recorder initially missed calls inside a `tsx` CommonJS wrapper and the replay lacked `__DEV__`. After the recorder and harness were fixed, the same built-in patch cleared behavior checks but missed the timing threshold twice. Its final speed ratio was 1.07× with 9.7% noise. [All attempts](benchmarks/vue-source-windows-x64.json) are retained.

The second trial used a custom edit prepared in a fresh checkout. Common declarations use literal separators. Inputs with comments or potentially nested semicolons retain the existing parser. The entire command took 322.0 ms after the change and 363.4 ms before it. This **11.4% reduction** passed the timing gate on 21 runs per side with 2.9% control noise. See the [interactive comparison](benchmark-vue.html) and [raw data](benchmarks/vue-custom-windows-x64.json).

A later [built-in key-value parser](benchmarks/vue-pairs-windows-x64.json) removed temporary arrays and kept a fallback for potentially nested separators. It ran the original comment replacement once. On 21 runs per side it cut the median by 6.8% with 7.0% noise. On 45 runs per side the same patch took 345.8 ms versus 388.0 ms. Its 95% lower bound of 1.063× missed the required 1.074×. Both measurements stayed [inconclusive](benchmark-vue-pairs.html) and the tool blocked application.

Each variant replayed 22 captured calls including four held out and eight additional generated cases. Three planted errors were caught. The original and all three edits passed all 57 tests from five shared-package files. Each edit also matched the original on 25,014 deterministic CSS inputs in both development and production mode.

In both the Vue and Zod source checkouts, the verified patch was applied only in the disposable repository. Each workload returned the same output before application, with the patch, and after undo. The restored file matched the original SHA-256 digest and Git showed no tracked changes.

### Reproduce a source trial

Use the [repository runner](repositories.md) to create the checkouts under `target/qa/repositories`. The following PowerShell example uses the same Node loader and time zone as the source measurement. It executes code from the pinned project.

```powershell
$lab = (Resolve-Path target/qa/repositories).Path
$env:FAST_ANYTHING_HOME = "$lab\store\trial"
$env:TZ = "UTC"
$env:NODE_ENV = "production"
$env:TSX_DISABLE_CACHE = "1"
$project = "zod"
$root = "$lab\r\$project"
$scan = node dist/cli.js scan --quick --json --cwd $root -- node --import tsx fa-workload.mjs | ConvertFrom-Json
node dist/cli.js context --cwd $root --session $scan.session
node dist/cli.js go --native --cwd $root --session $scan.session --limit 1 --runs 9
```

If timing is inconclusive, inspect the control noise. For the same trial, `verify --session ID --attempt a1 --runs 21` repeats the checks and retains the earlier result. Keep the same project folder and session store. To reproduce the independent Zod session, start with 21 runs in `go` and use 45 in `verify`.

The optional upstream comparison installs pinned test dependencies outside the application. It runs separate copies of the original and the measured candidate with the same test files. It checks hashes for the driver, patch and edited source before loading the candidate.

```powershell
New-Item -ItemType Directory -Force "$lab\upstream-tools"
Copy-Item scripts/qa/corpus/upstream-tools.json "$lab\upstream-tools\package.json"
Remove-Item Env:NODE_ENV -ErrorAction SilentlyContinue
npm install --prefix "$lab\upstream-tools" --ignore-scripts --no-audit --no-fund
node scripts/qa/corpus/check-upstream.mjs --lab $lab --home $env:FAST_ANYTHING_HOME --project $project --session $scan.session
```

For Vue, set `$project` to `"vue"` before setting `$root`. Select `packages/shared/src/normalizeProp.ts::parseStringStyle` with `--focus`. The current first strategy is the key-value parser. Use 21 runs, then `verify --runs 45` for the follow-up with the same session and attempt. On this pinned revision, `--strategy algorithm-38` selects the earlier split-only edit. The following commands reproduce the separate custom trial from the same saved Vue scan.

```powershell
$trial = node dist/cli.js prepare --native --cwd $root --session $scan.session --focus packages/shared/src/normalizeProp.ts::parseStringStyle --json | ConvertFrom-Json
$patch = (Resolve-Path docs/benchmarks/vue-style.patch).Path
git -C $trial.workspace apply --check $patch
git -C $trial.workspace apply $patch
node dist/cli.js verify --cwd $root --session $scan.session --attempt $trial.attempt.id --runs 21
node scripts/qa/corpus/check-upstream.mjs --lab $lab --home $env:FAST_ANYTHING_HOME --project vue --session $scan.session --attempt $trial.attempt.id
```

Vitest covers Zod’s Classic suite and Vue’s shared package. The same script also runs TypeScript 7.0.2 in strict mode on the edited module and its imports, with Vue’s upstream global declarations for that project. It emits declarations to a temporary directory, then compares the hash of each relative path and file content. All 11 declarations in the Zod check and all three in the Vue check were identical before and after each edit. The JSON files record the compiler options and combined digest. These checks cover a subset of each monorepo. Use `--types-only` to skip Vitest and check the declarations with the compiler installed in Fast Anything.

## A compiled TypeScript library

The experiment used a disposable copy of Zod 4.6.7 from the installed npm release. The harness kept the upstream TypeScript sources and seven upstream test suites, and supplied a focused package manifest, NodeNext build and workload. The workload constructs 128 schemas with `z.enum`, then calls `safeParse` on a mixture of valid and invalid inputs. Four numeric enums have 128, 512, 2,048 and 4,096 entries with reverse mappings. This is a measurement of that workload only.

Fast Anything attributed the largest sampled cost to `getEnumValues`. It mapped `dist/v4/core/util.js` to `src/v4/core/util.ts` and proposed a membership index for repeated searches. Filtering out `NaN` preserved the behavior of the original `indexOf` comparison. A separate edge check compared empty objects, duplicate values, negative zero, infinities and `NaN`.

| Measurement | First series | Follow-up |
|---|---:|---:|
| Runs per side, plus an equally sized second baseline | 9 | 21 |
| Original median | 741.5 ms | 676.5 ms |
| Edited median | 425.6 ms | 396.1 ms |
| 95% interval for speed ratio | 0.85–3.67× | 1.68–1.74× |
| Original vs original noise | 109.5% | 2.9% |
| Decision | Inconclusive | Verified |

The first result could not be applied. Its original runs spanned 0.65–2.11 seconds. The follow-up repeated the same patch with more samples and the same threshold. Its median speed ratio was **1.71×** with a **41.4% reduction** in elapsed time and a peak memory ratio of 0.99×. Read the [offline report](benchmark-typescript.html) for the measurement and the earlier inconclusive attempt.

The verifier replayed 28 recorded calls including 6 held out, checked 16 generated cases, and detected all 3 planted errors. After application in the disposable project, 237 tests across 7 suites passed. The workload checksum was `2999631808` before the edit, after the edit and after undo. The restored source was byte-identical to the installed library. The source checkout of Fast Anything and the original dependency were never edited by that trial.

## Reproduce the library run

From a built development checkout, choose a new directory under `target`. The setup script installs pinned development tools in that directory. Use `--no-install` to prepare only the source and configuration.

```sh
node scripts/qa/zod.mjs target/case-zod
node dist/cli.js go --native --cwd target/case-zod --limit 1 --runs 9
node dist/cli.js status --cwd target/case-zod --details
node dist/cli.js report --cwd target/case-zod
```

If the timing is inconclusive, inspect the control samples before repeating the measurement. When a winner exists, the optional round-trip script checks the selected patch, applies it to the unmodified disposable source, runs the checks again and undoes it. Replace `ID` with that session's ID.

```sh
node dist/cli.js verify --cwd target/case-zod --session ID --attempt a1 --runs 21
node scripts/qa/roundtrip.mjs target/case-zod ID
```

## Other checks

- In three local snapshot runs per implementation on the VS Code checkout, the median fell from 16.59 s to 10.55 s when small reads were grouped and streamed into Git. All six snapshots had the same tree ID and 8,137 files, including the driver and its local configuration. This diagnostic measured snapshot preparation alone. Background disk activity can affect the result.
- The workspace passed 1,797 standard Rust tests, including all 298 profiler tests, with no failures. The optional Node N-API and Python PyO3 scaffold tests also passed when run separately. The remaining ignored entry is a child harness launched from its parent test. LLVM-MinGW with Clang 23.1.7 was placed on PATH for the test process. The default local Clang 19 does not compile the installed MSVC standard library.
- All 85 application tests passed with no skips. Coverage includes SQLite queries in loops, serial waits, allocations, quick scans, context, CLI and MCP continuations, cancellation, keyboard navigation, project discovery, compiled output, typed edits, private copies, replay, memory, drift checks and rollback. See `tests` for the executable acceptance cases.
- A real npm and pnpm workspace layout used `tsx`, path aliases, a local package link, type checking and project tests. The invoice example combined changes in two source files. A separate edit that passed the project's small test suite but changed one account was rejected during replay of the second function, before timing.
- A large TypeScript workspace test was measured with debug builds. Its worker process peaked at approximately 1,046 MB before streaming and 141 MB after indexing captured calls and bounding the input pools. These are sampled Windows peak working set figures for the worker process. They exclude child processes, and depend on call sizes and the workload.
- Earlier exploratory checks used disposable copies of the unfinished V2 shop and feed workloads. A faster median for title deduplication in the feed did not clear the noise threshold. Live profile scans also reached Ruby, PHP, Go, Java, SwiftPM, .NET, C, C++ and PowerShell. Rust and shell programs ran with whole-command evidence. Kotlin, R and CUDA were first run on live applications for 3.0.0. See the table at the top.

## Earlier comparison across languages

The [Python and port comparison](benchmark-windows.html) comes from an earlier development build. It uses an intentionally simple sum of squares. Each alternative had a separate original control and five runs per side.

| Candidate | Original median | Candidate median | Ratio |
|---|---:|---:|---:|
| Python closed form | 679 ms | 92 ms | 7.35× |
| C++ extension | 609 ms | 120 ms | 5.10× |
| Rust extension | 675 ms | 99 ms | 6.82× |

Original-against-original noise was high, from 32% to 42%. The improvements cleared that threshold, while the confidence intervals of the three alternatives overlap. The planner therefore kept the in-language option. Results depend on the command, compiler flags, machine and workload.

## Install check

The package test installs the local archive in a fresh directory, starts the CLI and connects an MCP client over stdio. It checks the 14 default tool names and all five skills. On the invoice example it verifies two functions, requests context for the winner, compares CLI and MCP diffs, and checks the report before applying and undoing the patch. It compares the final source bytes with the original and runs the command again.

## Check the build

```sh
npm ci
npm run build
npm test
npm run test:rust
npm pack --ignore-scripts
node scripts/qa/package-smoke.mjs
```

Build and pack on each target platform. Windows x64 and Linux x64 were exercised locally. macOS was not. The repository has a CI matrix for Linux, macOS and Windows. No remote CI result is implied.
