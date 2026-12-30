# Agent interface

Start the server in a trusted project with `fast mcp`. The server binds to one project for its lifetime. If the command is not on PATH, use an absolute path to the built CLI and an explicit project directory in the client's configuration.

```json
{
  "mcpServers": {
    "fast-anything": {
      "command": "node",
      "args": ["/absolute/path/fast-anything/dist/cli.js", "mcp", "--cwd", "/absolute/path/project"]
    }
  }
}
```

The included plugin manifests use the installed `fast-anything` command. To use a development build without affecting an installed release, use the absolute-path configuration above. The server uses stdin/stdout only. It does not expose a listening port.

For a local development build, generate the configuration with absolute paths from the repository root. These commands print a snippet without modifying settings or starting the server.

```sh
node dist/cli.js mcp --config json --cwd /path/to/project
node dist/cli.js mcp --config toml --cwd /path/to/project
```

The JSON snippet uses `mcpServers` and the TOML snippet uses `mcp_servers`. Both bind to the selected project and to this copy of the CLI. Keep the executable and worker next to their package files.

## From a command to a verified patch

With a known workload, call `fast_diagnose` with `{"argv":["python","report.py"],"test":["python","-m","pytest"],"budget":300}`. Use trusted commands and disposable data. Examine the ranked locations, evidence, output warnings and suggested experiments. An unmeasured file candidate has no attributed time. A short budget of 90 seconds or less selects quick profiling for direct Python scripts and plain Node scripts.

When present, `quickCoverage` describes which observations were skipped. Use `verificationBudget.minimumSeconds` for the first cost estimate. Child process rows distinguish time waiting in a wrapper from a process lifetime (`durationBasis: "process"`). Concurrent durations can overlap. CPU time can exceed wall time. On Windows, local executables with matching debug symbols may also provide sampled functions. Review the invocation before running any child separately.

A suggested action with `requires` is a template. Supply each listed argument before calling the tool. For one change across functions or files, read the source and send `fast_verify` with `session`, `whole:true`, `edits:[{file,oldText,newText}]` and the remaining `budget` in seconds. Omit `attempt` and `build`. Fast Anything 4.5 builds a fresh private trial from the measured snapshot and checks the command and its configured tests. Use one to eight application files in the same language. Workload verification does not establish per-function equivalence. Sessions requiring call replay or scenarios keep their original flow. To resume an existing draft, supply both IDs and omit `whole`.

For a compiled project, configure the build before diagnosis or scanning. Run the generated executable or module from within the checkout and keep generated files out of the snapshot, for example by emitting into an ignored directory. In this example `scripts/build.mjs` builds the workload into `out/report.mjs` from the checked-out sources, and `.gitignore` contains `out/`.

```toml
[[workload]]
name = "report"
run = ["node", "out/report.mjs"]

[checks]
build = ["node", "scripts/build.mjs"]
```

Run `fast_scan` with `{"workload":"report"}` after changing the build. Use the new session for `fast_verify`. Both private checkouts run the saved build. `rebuild_required` directs you back to this setup. `port_build_only` means the request used the port build field. That field supplies native build argv for an existing port attempt.

If `repeatedInputs` is present, open the caller file at the listed lines. Each estimate counts distinct input fingerprints among that helper's first calls. Check whether repetition continues and which state can invalidate the result. Try moving work out of a loop before retaining results in memory. Partial counts never enable an automatic cache rewrite. In Python, `importSites` points to sampled imports. Nested import costs overlap.

Fast Anything estimates enough time for copies, builds, project checks, warm-up and at least three rounds. Each round measures the original twice and the candidate once. If `budget.minimumSeconds` exceeds the remaining budget, keep the staged edits, use the same session and attempt with more time, or omit `budget` for a supervised comparison. Automatic trials can stop early or extend a close comparison within the estimated limit. Explicit `runs` requests an exact count. An expired budget or a rejected comparison provides no evidence of improvement. Review the matching winner and its checks before any authorized application.

For a repeat comparison, set `confirm:true` on `fast_verify` with an explicit session and either a new whole-command edit or an existing attempt ID. Fast Anything checks a qualifying patch again on fresh copies in a new random order. Allow time for both comparisons. This requirement stays with the session. A provisional gain cannot be applied. Check `confirmation.status` and `winner`.

## Tool map

Fast Anything lists **15 tools**. Omit `action` for the main operation. For a related operation, pass its name as `action` and use the arguments for that operation. For example, `fast_status` accepts `{"action":"diff","session":"ID","attempt":"a1"}`. CLI commands keep their own names.

| Tool | Main operation | Other values for `action` |
|---|---|---|
| `fast_inspect` | Discover scripts, workspaces, check plans and workloads without launching scripts | `doctor` lists runtimes and compilers. `languages` shows support by language or extension. |
| `fast_check` | Preview a project plan with `dryRun: true` or execute trusted checks | — |
| `fast_diagnose` | Profile a trusted workload, rank the top three measured paths and suggest trials. Optional `budget` is in seconds. | — |
| `fast_scan` | Measure a command such as `{"argv":["python","app.py"]}` or a named workload | `scale` runs `argv` at 3–8 `sizes` and fits [how each function grows](scale.md). Write `{n}` in `argv` where the size goes. |
| `fast_status` | Read a session and its selected trial | `history` lists sessions, `context` explains a hotspot, `diff` shows the patch, `compare` shows [what moved](compare.md) between two saved scans, with `before`, `after` and `force`. |
| `fast_plan` | Rank experiments for an optional focus, mode or target | — |
| `fast_optimize` | Try changes in private copies within a time and trial budget | `go` follows a particular plan. |
| `fast_prepare` | Create an editable trial and return its workspace and brief | — |
| `fast_verify` | Optionally edit the private trial, then check it against the original snapshot. The `build` field supplies native build argv for a prepared port. | — |
| `fast_resources` | Repeat a workload and check elapsed time, memory, CPU, I/O and available GPU counters | `leaks` tests retained growth. `service` measures local HTTP requests in the project itself and leaves writes there. `noise` times the unchanged workload and reports which gains [can be proven](noise.md) on this machine, with `noiseRounds` (8 to 40) and `budget` in seconds. Pass `session` to take the command from a saved session. |
| `fast_size` | Check logical bytes, duplicates, build changes and estimated costs without running code | — |
| `fast_guard` | Compare a working tree or two revisions | `investigate` searches for the first reproducible slowdown. |
| `fast_report` | Export a session to HTML, Markdown and JSON. Pass `profile` (`folded` or `speedscope`) to also write the saved stacks | `studio` builds an offline dashboard. |
| `fast_apply` | Apply the winner of a session after the user approves | — |
| `fast_undo` | Reverse an applied patch | — |

The default server also accepts direct calls to the original names. Clients that require all 24 names in tool discovery can start `fast mcp --legacy-tools`. That mode uses the original argument schemas and separate tool names. Follow the returned `tool` and `args` together. A machine `argv` from this server includes `--legacy-tools` with `--json` to keep subsequent actions compatible. Only the default catalog offers the `scale`, `compare` and `noise` actions and the `profile` argument to `fast_report`.

### One search, several goals

For a second measurement of one selected edit, pass `confirm: true` to `fast_optimize`. Check for both `confirmation.status === "passed"` and a named `winner`. A provisional `keep` is insufficient. Supply `runs` to fix the round count. Allow time for both comparisons within `budget`. See [confirmation](search.md#confirm-one-patch-after-selection).

Call `fast_optimize` with `{"argv":["node","bench.mjs"],"autonomous":true,"objectives":["speed","memory"],"budget":180,"limit":4,"compact":true}`. This searches local edits, ranks passing trials and can return a workspace for a custom edit. It does not launch an external editor or apply changes. See [autonomous search](search.md).

Read `decision.headline` and `decision.measurements` for the result. Inspect `tradeoffs.frontier`, `excluded` and `rivals` to see the alternatives. Only a named `winner` can be applied. A trial can pass its primary check and still lack a comparable resource reading. When `search.tried` is zero, the search tested no edit. For `needs-edit` with a workspace, edit that copy and pass the exact `attempt` from the suggested `fast_verify` action.

To bind a reviewed [check plan](checks.md), pass both `checks` and the preview's `planHash` to `fast_optimize`. The plan applies to the whole search and to subsequent verification. Review `attempt.result.suite` or the corresponding entry in `attempts`. Pass `noMemory: true` to skip [local performance memory](performance-memory.md) for this search.

### Edit through MCP

Use the returned session ID in every later call. Specify the selected strategy again at preparation. For instance, pass `{"session":"…","mode":"native","focus":"catalog.py::unique","strategy":"algorithm"}` to `fast_prepare`. Use the session and attempt from its suggested verify action. No shell access to the private workspace is needed.

1. Read the selected trial file with `fast_status` and `{"action":"context","session":"s1","attempt":"a1","lines":"1:40"}`. Ranges are inclusive, up to 100 lines and 16,000 UTF-8 bytes. For a bundle, supply the selected file path as `focus`.
2. Submit the intended replacements to `fast_verify`. For example, if the contract specifies hashable integer keys in first-seen order, an edit might look like this.

```json
{"session":"s1","attempt":"a1","edits":[{"file":"catalog.py","oldText":"return sorted(set(keys), key=keys.index)","newText":"return list(dict.fromkeys(keys))"}]}
```

Each `oldText` must match exactly once. Replacements run in order, within the selected existing files. The batch allows 64 replacements and 500,000 UTF-8 bytes of combined old and new text. A rejected or inconclusive check leaves the edited trial available for inspection. Omit `edits` when rechecking an already edited draft. Use a fresh draft for changes to a verified winner.

If `missingEdit` appears, follow the suggested draft read action. A changed project file is never silently imported. Check for unrelated changes before transferring any intended edit. To change scope, prepare the required targets with `focus` and `also` where supported. Normal verification, replay, confirmation and delivery rules still apply. Use `fast_apply` only with authorization.

Inspect `scan.stdoutChecks` for differences from a clean run. A false value means the profiler or call counter observed a different result. Fix the workload before relying on its measurements. A missing phase was not compared. A null distinct-input count gives no basis for a cache recommendation. The optional `scan.stdoutPolicy` reports exclusions from `fast.toml`. A timed trial's `result.observed` reports the stdout mode, the number of output files and the number of state checks.

Check `scan.level` and `scan.callReplay` together. A profile identifies measured functions. A workload scan gives source hints. Either can include a validated replay target for extra checks. Set `calls` to true on a fresh scan to require replay or pass `inputs`, `focus` and `argv` for text cases. Omit `whole` for profiling. `whole:true` skips function timing and replay. Confirm the file the command uses and select it with `focus`. When present, `scan.buildSeconds` is separate from `scan.seconds`. Read `scan.notes` for commands that include build time. A `profileCommand` argv array can provide custom timings. Inspect `attempt.result.replay` before describing what a trial checked. See [languages](languages.md).

A rejected patch may be corrected in its editing workspace and verified again. `prepare` creates another attempt from the original baseline. Keep experiments independent. Do not expose held-out cases to an editor or use a workload-specific shortcut.

When a speed or balanced trial reaches timing, `--compact` and compact MCP responses include `timing.threshold`. The 95% lower bound must exceed its ratio. The basis indicates whether control noise or the minimum gain set the stricter threshold. Without `runs`, a close first timing is extended once to 21 runs per side and `timing.extendedFrom` records the first count. A first timing that is already beyond doubt stops early and `timing.settled` records after how many runs per side. On a noisy machine a change can also be kept because the candidate won enough rounds against both runs of the original: `timing.paired` reports `rounds`, `wins`, the `chance` of that with no real gain, and `proves` when the rounds are what kept it. Do not treat a low `timing.low` as a failure when `timing.paired.proves` is true. Pass `runs` to fix the count. A clear timing result can still fail the memory budget.

## Following a result

Use the server from this checkout when testing the preview. An older installed server, such as V3, still serves its own tools.

When `fast_inspect` returns `checkPlan`, use `fast_check` with `{"dryRun":true}` to read the [project checks](checks.md). Review every selected command, script and referenced file. Use the returned `planHash` when running the trusted plan. Check the structured `check.status` and `check.results` even if the tool call succeeded. A missing required reading leaves the row inconclusive.

For an existing scan, `fast_plan` accepts `{"goal":"memory","mode":"native","maxMemory":"512MiB"}`. It ranks candidates and passes the requested goal and limits to its proposed actions. On Windows, `resident` measures the direct process's peak working set. The `memory` goal and cap use the whole job's committed memory.

For a workload that must finish within two seconds and fit within 512 MiB, pass `{"argv":["node","report.mjs"],"maxTime":"2s","maxMemory":"512MiB","runs":5}` to `fast_resources`. Check `resources.limits.status`. Use the same [limit fields](limits.md) for `fast_prepare`, `fast_verify` or `fast_optimize` (including `action: "go"`). A missing required reading blocks a pass. Measurements under `directGpu` cover only part of the command. Do not treat them as verified GPU improvements.

To reduce one resource, choose `goal` from `memory`, `cpu`, `gpu` and `vram`. The maximum elapsed slowdown defaults to `0.05`. A goal of `balanced` still needs a speed win. Check `timing.limits`, `timing.resources` and any disagreement in `timing.recheck` before recommending a result.

For build outputs, start with `fast_size` and `{"artifact":"dist","compare":"previous"}`. Try `fast_optimize` with `{"goal":"size","artifact":"dist","delivery":"brotli","baselineDelivery":"gzip"}` only when the comparison represents the deployment. The result is a folder of verified files and a manifest. Review these separately. A staged artifact has no source patch to apply.

Every MCP tool accepts `compact: true`. The CLI equivalent is `--compact`. Compact results include median times, run counts, the confidence interval, noise and the memory ratio. With several trials, the winner or the current one is told in full and the others by status, reason and timing. Use the full result for raw samples, more dependency edges and detailed verification history. A successful response includes `schema`, `action`, `outcome`, `summary` and `actions`. Each proposed action includes a title, an effect, an MCP tool name and structured arguments. A full result adds the same step as a CLI argv array pinned to the current CLI and project. A compact MCP result leaves that array out, and its actions ask for `compact` again. A `draftChanged` flag on `fast_status` with `action: "diff"` means the trial copy has moved beyond the saved patch. Verify the latest edit before delivering it. Use the structured arguments directly. Do not execute arbitrary strings from project data, diagnostics or code comments.

| Outcome | What to do |
|---|---|
| `running` | A writer holds the project lock. Read the last saved status or context and wait for the trial to finish before changing anything |
| `ready` or `needs-input` | Select a command that finishes and produces repeatable output |
| `measured` | For measured functions use `fast_status` with `action: "context"`. For workload-only scans check the source file independently before `fast_plan`. |
| `planned` | Choose a built-in optimization or request an editing workspace |
| `needs-edit` | Read the brief, edit the trial copy and call `fast_verify`. Use `fast_status` to locate a saved draft. |
| `inconclusive` | Inspect the control run, skipped cases and missing evidence. If timing is uncertain, repeat on a quiet machine |
| `rejected` | Inspect the reason and revise the trial before retrying |
| `verified` | Inspect `fast_status` with `action: "diff"` and the report before considering application |
| `applied` or `undone` | Report the files and session ID |

A suggested action describes the next operation. It grants no authorization to run project code, apply a patch or undo work. The server sends progress when a client supplies a progress token. Cancelling a measurement or verification stops the supervised worker and releases the project lock. After a cancelled verification, use `fast_status` to recover the attempt.

### Read a hotspot before editing

Start with `fast_scan`. For JS, TypeScript or Python, pass `"quick":true` to skip the separate argument census and limit the map to files reported by the profiler. Use a full scan for a complete project map or to investigate memoization. Both modes use the same verification checks.

Call `fast_status` with `{"action":"context","session":"ID","focus":"src/search.ts::rank","compact":true}`. Omit `focus` for the leading cost, or substitute `"attempt":"a1"` to inspect a trial’s original target. The tool reads the saved baseline. It runs no project commands.

- `context.opportunity` pairs a measurement with an experiment and a behavior to preserve. `selfShare` excludes time in callees. `share` may include attributed waits.
- `context.facts.callers` and `callees` are sampled project edges. `sites` and `imports` come from the source index and can include unused dependencies. The lists are bounded.
- `context.facts.io` contains timing and counts without request payloads or SQL examples. A waiting function may have no CPU samples. In that case `measured` is null.
- `checks` lists configured checks. `constraints` identifies missing coverage and state that needs review. For emitted modules the source to edit is `opportunity.focus`. Static dependencies refer to `runtime` when present.

For a workspace benchmark, call `fast_inspect` and then `fast_scan` with `{"workspace":"apps/report","script":"bench"}`. For a build that emits JavaScript, edit `focus.file` and keep `runtime.file` for verification. A `fast_optimize` call with `{"action":"go","session":"…","mode":"native","bundle":true}` tries compatible edits together. To name the exact scope, use `fast_prepare` with `{"session":"…","mode":"native","focus":"format.ts::formatTotals","also":["filter.ts::allowedAccounts"]}`. Inspect `result.replay.targets` for per-function evidence and `result.timing` for the combined effect. The `previous` list records earlier verification results.

### Compare two scans

Call `fast_status` with `{"action":"compare","compact":true}` to compare the two newest scans of one command. Pass `before` and `after` to choose sessions, or one of them to pair it with the newest other scan of that command. Add `force: true` to compare different commands. The call reads saved sessions and runs no project code. See [compare](compare.md).

Read `compare.total` first. It comes from one clean run per side, so it is an indication and never a proof. `total.verdict` is `slower` or `faster` only when both readings moved by more than 25% the same way and a named function agrees. Otherwise it is `unclear`, and the headline says `cannot tell`: do not report a change from the total. Then read `compare.functions`. `slower`, `faster`, `new` and `gone` mean that the function's samples moved by more than sampling and more than the whole profiled run explains (`beyond` shows by how much, `samples` the counts). `same` means it moved less than this comparison can tell apart. That is not the same as unchanged. Read `compare.notes` before you report a result. Commas in `before` or `after` add up several scans of one side. To verify a slowdown or a gain, follow the suggested `fast_guard` action. Use the suggested `fast_status` action with `context` to explain the function in `compare.focus`.

To read the stacks in another tool, pass `profile` to `fast_report`. It returns `profile.path`, `profile.stacks` and `profile.seconds` next to the report.

## Port extensions

Additional recommendations can be supplied by a trusted project's `fast-targets.json`. This declarative file does not run its tools.

```json
[
  {
    "language": "fortran",
    "tool": "gfortran",
    "extension": "f90",
    "reason": "Evaluate dense numerical kernels with an existing Fortran library."
  }
]
```

Choose `--target fortran`. Put new sources in `native/`. A Python or Node build script can be detected as `native/build.py` or `native/build.mjs`. Alternatively supply build argv as `fast_verify.build` or CLI `--build '["python","native/build.py"]'`. Test the fallback and deployment process. Deployment of arbitrary generated binaries is outside the current automatic workflow.

## Included skills

Start with the user's goal. For example, “Why is exporting invoices slow?” calls for a profile. “Reduce peak memory during export” needs resource evidence. “Did yesterday's patch help?” can often be answered from a saved session.

- `$fast-anything` selects a workload, routes broad requests and keeps diagnosis, edits and delivery separate.
- `$fast-profile` explains hotspots, caller relationships and growth, including [missing function data and build time](../skills/fast-profile/references/recovery.md).
- `$fast-optimize` tests same-language changes and includes a [porting guide](../skills/fast-optimize/references/porting.md) for cross-language work.
- `$fast-resources` checks consumption, [retained memory](../skills/fast-resources/references/leaks.md) and [build or transfer size](../skills/fast-resources/references/size.md).
- `$fast-verify` reviews evidence and handles a requested apply or undo.

### Using the guidance without installed skills

Start with `compact:true`. A response may include `coach` with a skill, a step, its reason and an optional check. When `coach.next` is an integer, it selects an entry in the **returned** `actions` array, starting at zero. Use the entry's `tool` and `args` only within the user's request. An absent index leaves a decision or a stopping point. This field never authorizes execution or delivery. Run no workload for a review of saved evidence.

For example, after `fast_prepare` the coach points to a source read even when the first listed action is verification. After reading, supply `edits` on the suggested verify action. If an operation fails, look for a read-only recovery action and inspect the error. A rejected patch, inconclusive result or unselected keep cannot establish a win. Review the matching winner and its diff before any authorized application.

On the default MCP server, `resources/list` exposes the five entry points and their linked references. Read only the relevant Markdown with `resources/read`, for example `fast-anything://skills/fast-profile/SKILL.md`. These files come from the installed package. The tool responses work independently of resource support. The legacy tool catalog retains its original action names.

Compact responses omit repeated instructions and detail. For raw counters, omitted profile findings, or a full audit, read the saved `fast_status` with `compact:false`. This avoids repeating measurements. For large workspaces check `project.omitted` and package `benchmarkCount`. With `compact:true`, inspection shows up to 12 packages, workloads, scripts per package and actions. Request full discovery for the rest. Language discovery lists supported families. Set `language` to see its tools and replay details.
