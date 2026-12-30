# Architecture

The unit of work is an experiment against a frozen source snapshot. One session owns the baseline. Each attempt owns its focus, strategy, language, patch and evidence. A single workload can therefore compare alternative algorithms and different target languages.

```text
Interactive console   JSON CLI   MCP over stdio
         └───────────────┼───────────────┘
                  TypeScript Engine
           ┌─────────────┼──────────────┐
         Planner       Vault       Local editor
           └─────────────┼──────────────┘
                   JSON process API
                         │
                  Rust fa-worker
              ┌──────────┴──────────┐
         Profile and map       Verify and time
     Replay / Profile / App   Reference / Trial
```

## TypeScript

- `src/engine.ts` owns user operations and comparison selection. The CLI and MCP share this implementation. `src/engine/scanning.ts` measures a command in a private copy, and `src/engine/verification.ts` decides about one trial. Both load with the first command that needs them. A newly forced comparison restricts eligibility to its own trials.
- `src/planner.ts` considers measured self time, call counts, effect analysis, detectors, local compilers, project build files and user constraints. It chooses candidates independently of the worker language. Legacy detector estimates are excluded from the interface.
- `src/insights.ts` ranks direct CPU costs and attributed waits. It keeps runtime observations separate from possible dependencies. The CLI, MCP context, editor task and report share these observations.
- `src/checkout.ts` runs snapshot and clone work off the Node event loop. On Windows, large Git workspaces read small files in bounded groups and stream large files in chunks directly into a private Git pack. Git can consume each group while the next one is read. The user's index, history and object store stay separate. A clean checkout is created from this pack with long path support. Cancelling a scan discards its pending snapshot. An interrupted trial directory stays untouched if another trial starts.
- `src/ts/project.ts` reads the project's package layout, scripts, tsconfig and saved workloads. Each session records the resolved invocation and inferred checks for reuse.
- `src/ts/emitted.ts` resolves generated modules with local source maps or an explicit source and output directory mapping. The planner displays the tracked TypeScript function and retains the emitted symbol for replay.
- `src/ts/rewrites.ts` maps measured functions to syntax-aware edits. Each transformation uses lexical bindings, checks references and updates source ranges inside the selected function. Other code stays byte-for-byte unchanged.
- `src/recipes.ts` implements bounded deterministic starter edits. A custom editor is a local command receiving a brief. A connected MCP agent uses its own file tools in the returned checkout.
- `src/workspace.ts` owns a per-project writer lock, snapshots, private Git repositories and staged patch inspection. Saved sessions use atomic replacements. Status, context and local planning remain readable under the writer lock and show a busy state. A patch is reconstructed in a fresh checkout for proof. Source hashes are checked again at delivery. Rollback compares bytes before touching user files. A process can stop between file replacements. Fast Anything saves the attempt and patch digest before it changes a file and clears that record after the last replacement. After an interruption, `undo` checks the whole set against the original and verified digests before recovering it. An independent edit stops recovery. A per-project SQLite transaction releases the writer lock when the process exits. No background database service is required.
- `src/guidance.ts` turns each result into a state, a human summary and structured next actions. `src/commands.ts` writes those actions as commands, and `src/compact.ts` shortens a result for agents and scripts. `src/console.ts` presents commands relevant to the saved session. `src/mcp.ts` defines typed tools with progress reporting and cancellation. `src/ui.ts` renders a compact console and `src/report.ts` generates offline evidence including a sampled call tree.

## Rust

A full scan indexes the source tree before running the profiler. A quick scan builds its index from the sampled paths after profiling, preserving the project's exclusions and skipping the argument census. A partial graph cannot certify a safe port or a cache. Verification always uses fresh control and trial checkouts. `fa-worker/src/context.rs` stores a bounded set of sampled edges, resolved sites, file imports, side effects, allocation statistics and wait counts. Measured waits may identify a source location that never appeared on a CPU sample.

The new `fa-worker` consumes one request on stdin. The operations are `version`, `scan` and `verify`. Progress events go to stderr. A single JSON response goes to stdout. Only the coordinator constructs internal paths. Supervised requests use a single JSON line. The coordinator keeps stdin open until the worker returns or the request is cancelled. On disconnect the worker stops starting commands and tears down its active process trees.

The worker uses adapted measurement, system, graph, detector, language, statistical and proof libraries from the unfinished V2 tree. The V2 CLI, arena, engine, user interface and MCP placeholders are absent. The TypeScript planner owns target selection. Inherited Rust-specific adapter scaffolds remain available inside their library crates but are not the selection policy.

The auxiliary `fa-profiler` process isolates the 1.8.2 language-specific collectors under `crates/fa-profiles`. Its binary entrypoint accepts an argv vector and emits measurements. Fast Anything calls the profiling path only. Neither a legacy porting command nor an agent is invoked by that bridge. Its internal declarations include upstream library code and tests. The generic runner works without this bridge.

`src/languages.ts` maps runtime measurements back to files in the private snapshot. It rejects test paths and ignores external frames. The source registry supplies candidate paths for unknown runtimes. Such paths have no inferred timing. Fast Anything can also consume a custom profiler response from a trusted process. See [the language interface](languages.md).

In replay mode the verifier uses the project-configured checks, call capture and fresh harnesses for the original, its repeat control and each candidate. It caps capture at 160 calls per target before extra edge cases, fuzzy input generation at 64 and planted mutations at three. It refuses a trial with no usable recording, no stable reference, unobserved peak memory or missing probe reports. When the verifier plants mutations, replay must catch at least one per target that received them. A surviving mutation highlights a possible gap in the inputs. See the [formatter example](automatic-coverage.md#local-results). The worker hashes stdout in each phase. Only lines explicitly selected by `ignore_lines` are omitted. The remaining bytes preserve their original line endings. When the profiler or argument counter changes stdout, the scan drops the counts and surfaces a warning. A changed recording or write trace cannot establish a win. The recorder keeps a digest with the local cases so a cached recording must agree with the new clean run. Replay evidence includes the recording status of project tests and per-target counts for workload calls, retained tests, unusable inputs and held-out examples. A test failure during recording makes the attempt inconclusive and forces fresh capture on retry. Replay compares mutations to named Python arguments, checks bound SQL values and HTTP bodies, and rejects missing recorded writes. A failed independent timing recheck excludes an otherwise eligible winner.

For SQL, a shared profiling key cannot substitute for the original statement and its parameter values. Local SQLite databases in the Node harness can answer directly. A different question leaves the original recording unused. The HTTP adapters compare the method, URL and a digest of the body. The Node adapter hashes each request chunk and accepts strings, buffers and URL search parameters for fetch. An unreadable stream cannot establish equivalence. Header-only changes and unobserved side effects still need project checks. Arbitrary SQL functions can have side effects even in a read query. Add a state check for those cases.

The argument census uses bounded structural samples. Node inspects data properties directly to avoid invoking getters. Python takes a prefix of each built-in collection without copying it in full. An incomplete count in any reporting process leaves the distinct input estimate unavailable for that function.

Whole-workload verification builds each checkout separately and compares deterministic results. It requires a nonempty observed stdout or declared output or state, compares it before timing and on every timed run, and does not claim per-call replay, mutation testing or write tracing. In both paths the coordinator can ask an editor for a ranked hypothesis. A validated choice may reorder the alternatives but cannot expand scope, override an explicit target or change the acceptance criteria.

## Search and replay

`src/optimizer.ts` enumerates eligible trials, deduplicates equivalent edits and ranks only passing attempts in the current comparison. `src/engine.ts` owns a monotonic deadline and propagates cancellation to child processes. Each result keeps a separate patch and evidence. A combined edit must pass a new verification.

The [source index](incremental.md) caches extracted syntax by content and extractor version. Links are resolved on the current snapshot. The [snapshot reader](snapshots.md) can stream a private Git pack on Windows. The caches exclude workload evidence and verdicts.

`src/calls` resolves a supported signature or a trusted driver and creates disposable instrumented copies. `fa-worker` builds and supervises these copies. The coordinator validates bounded JSON Lines, checks record and reverse replay, and rejects mismatched returns or argument mutations before uninstrumented workload checks. The `--inputs` path compares per-process stdout and hashes framed output for timed runs. See [the protocol](call-replay.md).

`src/service` manages loopback lifetimes and response summaries. `src/regression` reconstructs Git revisions in private workspaces. `src/studio` renders bounded local summaries into a self-contained HTML file.

## Combined changes

The coordinator fixes the source scope before editing. A same-language replay trial can select up to eight functions. Each additional function must be measured, unique and changed. The worker compares syntax trees and checks for changes to other existing functions. Generated JavaScript must be rebuilt from each source in both copies. The verifier records calls to all selected functions in one run, then starts independent reference, control and candidate harnesses per target. Even one mismatch prevents timing the patch. A passing trial has a single set of whole-workload timings and separate replay counts for every function.

Recordings remain on disk. A small index of offsets and metadata lets the sampler choose calls before loading their contents. Verification streams recorded cases, generates new inputs lazily and keeps bounded seed and mutation pools. Smaller cases can replace larger ones in the mutation pool so a single expensive input cannot crowd out boundary cases. Every selected recorded case still runs against the original and the candidate. At least one usable item can exceed a pool budget. Individual large inputs still need to fit in memory. Every verification gets a fresh control checkout. Rechecking an attempt preserves previous results for review.

## Local storage

`FAST_ANYTHING_HOME` defaults to `~/.fast-anything`. Sessions are under `v4/<project-key>/<session>/`. The private snapshot uses standard Git ignore rules and excludes common dependency folders and credential filenames. Ignored assets or required symlinks can make a workload fail. For a Git project, the inventory includes tracked files even when ignored, plus visible untracked files. Current working-tree bytes are copied into a private Git index. Parent ignore rules apply when scanning a package inside a larger repository. The store is outside the original working tree. A non-Git project can still be measured. Use `history` to locate a session. Retain the session until you no longer need its rollback data.
