# Limits on resource use

A fast run can still use too much memory. Set a limit on each resource you care about. Fast Anything compares **every measured run** with the corresponding ceiling. These checks happen after execution. They do not restrict what the operating system lets a program consume.

## Measure first

```sh
fast resources --runs 5 --max-memory 512MiB --max-time 2s -- node report.mjs
```

This requires repeatable output and checks five measured runs. One reading above 512 MiB or 2 seconds is enough to fail. Equality passes. The summary shows the maximum, your threshold and how many runs were over. The ordinary measurement table still shows medians.

Use a trusted project with disposable test data. Checking a local HTTP scenario starts a real server. Pick a representative dataset and record the machine and runtime you used.

## Apply the same limits to proposed code

```sh
fast optimize --goal speed --max-memory 512MiB --max-cpu 1.5s --script bench
fast optimize --goal memory --max-slowdown 3 --max-time 2s --script bench
fast status --details
```

The first command seeks a speedup within two absolute limits. The second seeks less memory with a relative slowdown allowance and an absolute elapsed-time limit. Checks apply to the proposed version. The original can be over budget. The existing output, replay, memory and statistical checks still apply.

In the guided menu choose **More tools → Set resource limits**. Select a metric, enter an amount and repeat for any other metrics. Choose **Continue with these limits**. Use `off` in an existing field to remove a limit before running.

## Flags and MCP fields

| CLI | MCP | Reading | Example |
|---|---|---|---|
| `--max-time` | `maxTime` | Elapsed time per run | `900ms` |
| `--max-memory` | `maxMemory` | Peak process or job memory | `512MiB` |
| `--max-cpu` | `maxCpu` | Aggregate CPU time | `1.5s` |
| `--max-gpu` | `maxGpu` | Sampled GPU engine time | `300ms` |
| `--max-vram` | `maxVram` | Sampled dedicated video memory | `2GiB` |
| `--max-read` | `maxRead` | Reported read I/O | `12MB` |
| `--max-write` | `maxWrite` | Reported write I/O | `4096B` |

Use `ms` or `s` for durations. Bytes accept `B`, `KB`, `MB`, `GB`, `TB` or the binary prefixes `KiB`, `MiB`, `GiB`, `TiB`. Use a decimal point, up to nine fractional digits and no spaces in the CLI or MCP argument. A fractional byte threshold rounds down. `1GB` is 1,000,000,000 bytes. `1GiB` is 1,073,741,824 bytes.

Concurrent CPU threads and GPU engines can accumulate more time than the wall clock. OS counters have different scopes. Read the [process measurement notes](process-costs.md) and [graphics notes](gpu-counters.md). Short peaks can fall between samples. If a counter is unavailable for any run, Fast Anything cannot confirm that limit. A GPU reading for only part of a process tree never satisfies a whole-workload limit.

## Scripts and agents

The supported commands are `resources`, `optimize` for code, `go`, `prepare` and `verify`. Use `size --max-bytes` for built files. Git comparisons use their own [relative thresholds](regressions.md). `--budget` sets a search deadline. It is separate from the elapsed limit on each measured run.

For a measurement, read `resources.limits`. For a code change, read `result.timing.limits` on the attempt. Compact responses retain the decision, the maximum and counts. Use the complete response to inspect raw samples. The status can be `pass`, `exceeded` or `inconclusive`. An unavailable counter is marked `unavailable` on its check. One confirmed breach takes precedence over missing readings elsewhere.

A noninteractive CLI measurement returns exit 3 for exceeded or inconclusive limits. Verification and search return exit 3 when there is no eligible change. An invalid flag or malformed unit returns exit 1. Over MCP, inspect `outcome` and the limits even when the tool call succeeded.

A trial keeps its limits after a restart. Passing new values to `verify` replaces those ceilings. Unspecified limits carry over, including when you change the goal. Checking an older trial restores its single goal while honoring the session’s current ceilings. If the goal is unchanged, its current slowdown allowance also carries over. An active multi-goal search keeps its primary goal. Start a fresh scan or search without `--session` for a clean set of constraints.

To check a saved full JSON response independently, run `node scripts/qa/recount.mjs result.json` from the Fast Anything package. The script recalculates each ceiling, the observed maximum and the number of violations from the raw readings. It rejects a claimed pass based on partial GPU diagnostics. A successful recount can confirm a correctly reported failure. Check the printed outcome.
