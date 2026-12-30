# Check a slowdown or resource increase and find where it began

Run these commands from a trusted Git project with a deterministic workload.
Install dependencies locally first. Choose inputs that can safely be run many times.

```sh
fast guard -- node bench.mjs
fast guard --base main --head HEAD --max-slowdown 5 --runs 11 --script bench
fast guard --goal memory --max-growth 5 --max-slowdown 8 -- node bench.mjs
fast investigate --since v1.2.0 --head HEAD --steps 10 -- node bench.mjs
fast investigate --since v1.2.0 --goal cpu --max-growth 10 -- node bench.mjs
```

## Check one change

`guard` compares the current working tree to `HEAD`. It reads the bytes on disk,
including edits after staging and visible untracked files. Set `--base REF` to
choose another reference. Set `--head REF` to measure a committed candidate
instead of the working tree. In CI, pass both refs explicitly, for example
`--base origin/main --head HEAD` if both exist locally.
When both revisions have the same project files, a measured guard returns
`inconclusive` even if their commit IDs differ. Check the refs and project root.

Use the same [workload selection](cli.md) as a scan. Supply a command after
`--`, use `--workload NAME` from the current project's `fast.toml`, or select a
package script with `--script` and optionally `--workspace`. A service
`--scenario` measures the whole driver, including startup and shutdown.
The same command line and current project configuration apply across all
comparisons. Script bodies, datasets and source files come from each checkout.
Review changes to the benchmark itself before drawing conclusions. Use
relative paths for project files so each invocation reads its own copy.

The worker builds and checks both copies separately before starting the timer.
`--no-infer` suppresses inferred Node checks. Explicit `--build` and `--test`
values are JSON argument arrays that override the corresponding commands
on both sides.

```sh
fast guard --build '["node","build.mjs"]' -- node dist/bench.js
```

To keep a repeatable comparison in the current project, add a named workload
and optionally a relative time budget to `fast.toml`.

```toml
[[workload]]
name = "invoices"
run = ["node", "bench.mjs"]
warmup = 1
timeout = "45s"

[[budget]]
workload = "invoices"
max_regression = "5%"

[proof]
runs = 9
```

Run `fast guard --workload invoices --details`. The slowdown limit
defaults to 5%. A named workload can set `max_regression` in one budget.
`--max-slowdown 8` overrides it with 8%. Ad hoc commands and scripts use
the CLI setting or the default. A selected workload with absolute `max_time`
or `max_memory` budgets raises an error.

The default `--goal speed` checks elapsed time. To check a second limit, choose
a [resource goal](resource-guard.md) and optionally set `--max-growth`. It
defaults to 5% and requires a resource goal. For example, the memory command
above allows peak memory to grow by 5% and elapsed time by 8%.

| Goal     | Resource                | JSON unit      |
| -------- | ----------------------- | -------------- |
| `memory` | Peak memory             | `bytes`        |
| `cpu`    | CPU time                | `seconds`      |
| `gpu`    | Sampled GPU engine time | `milliseconds` |
| `vram`   | Sampled video memory    | `bytes`        |

## Read the evidence

The worker checks the exit code and deterministic stdout, declared output
files and state dumps before timing, during warmups and on each timed run.
Include at least one observable result. A timer printed alongside a result can be excluded
using a narrow `ignore_lines` pattern in the workload. A match establishes
agreement for those observations. No call replay or write trace runs here.

Each comparison interleaves the baseline, candidate and a repeat of the
baseline as a noise control. The default is seven runs per side, or
`proof.runs` if configured. When those runs prove neither answer, the comparison
is extended once to `proof.max_runs` (21) and read again on all runs. `--runs N`
accepts 3–100 and takes exactly that many. `--timeout N`
sets a 1–3600 second limit per workload invocation, reset and build or check.
State dumps retain the worker's separate two-minute limit. Warmups are
limited to 100. A timeout stops the command and its process tree.
Server workloads in `fast.toml` require a drive command. A fixed duration
alone would measure the wait instead of a request.

For each metric, change is the candidate median divided by the baseline median,
minus one. Positive values mean more time or higher resource use. The 95%
bootstrap interval for that change uses the reciprocal of the worker's
baseline-to-candidate ratio interval with bounds reversed.

| Verdict        | Interpretation                                                                                                                  | CLI exit |
| -------------- | ------------------------------------------------------------------------------------------------------------------------------- | -------- |
| `pass`         | The upper bound is within the limit. Control noise is within the limit or the whole interval shows an improvement beyond noise. | 0        |
| `regression`   | The lower bound exceeds both the limit and control noise.                                                                       | 3        |
| `inconclusive` | Uncertainty or noise prevents a decision. Use a quieter machine, longer workload or more runs.                                  | 3        |
| `mismatch`     | Output, state or observed exit status changed. Fix the workload or investigate the behavior change first.                       | 3        |

On a busy machine the interval of a whole session is often too wide for an
answer. The elapsed time is then also read round by round, in the order drawn
for the session. Take the limit off the candidate's time: a slowdown exactly on
the limit is the slowest of its three runs 1 time in 3, and the fastest 1 time
in 3. Enough rounds as the slowest (7 of 7, 15 of 21) give `regression`, enough
as the fastest (6 of 7, 13 of 21) give `pass`. The reason then names the rounds.
When the times alone do not tell, they are read again at the same load of the
machine, [as for a gain](paired-proof.md#what-other-programs-cost).
Resource readings use the interval only.

| Replayed sessions, limit 5% | Unchanged: pass | 2% slower: called a regression | 30% slower: caught |
| --------------------------- | --------------- | ------------------------------ | ------------------ |
| Quiet, before (7 runs)      | 18 to 24%       | 0%                             | 48 to 77%          |
| Quiet, now                  | 85 to 89%       | 0%                             | over 99%           |
| Busy, before (7 runs)       | 0 to 4%         | 0%                             | 6 to 58%           |
| Busy, now                   | 24 to 72%       | 0 to 0.1%                      | 98 to 100%         |

Each cell is a range over recorded commands, 1,000 sessions each. Unchanged code
was called a regression in at most 0.1% of them. On the two worst recordings,
with every processor taken, 41% of the 30% slowdowns were caught and the rest
stayed `inconclusive`.

With a resource goal, both metrics must pass for the candidate to pass. A
regression in either metric blocks it even if the other is inconclusive.
Missing or too brief resource readings are inconclusive. The comparison can
still report elapsed time. A mismatch prevents both metric verdicts.

Invalid inputs, failing checks, missing observations, timeouts and command
failures exit with code 1. Cancellation exits with 130. Use `--json` for
`regression.status`, the resolved IDs and `regression.comparisons`. Each timed
comparison includes elapsed samples in seconds and fractional `change`, `low`,
`high` and `noise`. The `regression.slowdown` field is the allowed fraction.
`--compact` replaces elapsed samples with the run count.

With a resource goal, `regression.goal` names the resource and
`regression.growth` gives its allowed fractional increase. A measured comparison
includes `elapsedStatus` and a `resource` object with its own `status`, `goal`
and `unit`. Usable resource readings include `before` and `after` medians,
`change`, `low`, `high`, `noise` and `runs` in both JSON formats. The MCP tool
`fast_guard` takes fractions for `slowdown` and `growth`. Set `action` to
`investigate` to search the commit range.
Use `0.05` for 5%.

## Add a CI summary

`scripts/qa/guard-summary.mjs` reads one `--json` or `--compact` response
from stdin or a file and writes Markdown to stdout. It includes resolved IDs,
verdicts and measurements. It omits command arguments, output, filenames,
commit subjects and diagnostic text. Malformed input or a response over
1 MiB fails without quoting the input. Run the formatter locally with
`node scripts/qa/guard-summary.mjs guard.json`.

With a resource goal the summary shows both limits and two rows per measured
comparison. **Verdict** applies to the candidate and **Status** applies to the
metric on that row. **Median** shows baseline → candidate with units. An
unusable reading displays `Unavailable` and dashes for its statistics.
A mismatch or skipped comparison has one row with dashes for both metrics.
Elapsed-only reports keep a single row per candidate with medians in milliseconds.

This example job for a source checkout measures the invoice example against
its first parent. Use it on trusted revisions with at least two commits.
Adjust the project, workload and reference for your repository. Keep the
guard and summary in separate steps so a failed guard still fails the job.

```yaml
jobs:
  performance:
    runs-on: ubuntu-latest
    permissions:
      contents: read
    steps:
      - uses: actions/checkout@v4
        with:
          fetch-depth: 2
          persist-credentials: false
      - uses: actions/setup-node@v4
        with:
          node-version: 26
      - uses: dtolnay/rust-toolchain@stable
      - run: npm ci
      - run: npm run build
      - name: Check invoices
        id: measure
        run: |
          node dist/cli.js guard --cwd examples/ts-invoices --workload invoices \
            --base HEAD~1 --head HEAD --goal memory --max-growth 5 \
            --max-slowdown 8 --compact > "$RUNNER_TEMP/guard.json"
      - name: Write performance summary
        if: ${{ !cancelled() && steps.measure.outcome != 'skipped' }}
        run: |
          node scripts/qa/guard-summary.mjs "$RUNNER_TEMP/guard.json" >> "$GITHUB_STEP_SUMMARY"
```

The formatter exits successfully for any valid verdict, including a regression.
The guard's exit code still determines whether the comparison passed.
Protect the raw JSON as potentially sensitive data and avoid publishing
it as an artifact.

## Find the likely introducing commit

`investigate` needs a known-good `--since REF` (alias `--base`, MCP `base`).
The candidate defaults to committed `HEAD`. The reference must be a distinct
first-parent ancestor within 10,000 local commits. Each ref is resolved once.
Local branch names, tags, hashes and ancestors such as `HEAD~3` are supported.
Shallow or partial clones must already contain the required history and blobs.

1. Compare the tip against the known-good revision. Continue only on a measured regression.
2. Test the midpoint against a fresh copy of the same original reference.
   A pass moves the good boundary and a regression moves the bad boundary.
3. Stop when the two boundaries are adjacent, a midpoint is ambiguous or
   the comparison cap is reached. `--steps` counts the tip and accepts 1–32,
   with a default of 12.

The top-level verdict always describes the tip. When a comparison with a
resource goal regresses, `regression.metric` names the failing metric.
The search follows the resource
if it regressed, including when both limits failed. Otherwise it follows
elapsed time (`speed`). The CI summary names the tracked metric. A midpoint's
verdict applies only to that metric, so a midpoint can pass a memory search
even if its elapsed time regressed.

If the search stops early, `regression.range` reports the last proven
boundaries and the number of
remaining commits. Only adjacent boundaries produce a `culprit`, subject and
up to 25 changed paths in the selected project. Verify that change with
`guard --base GOOD --head BAD` using the same workload, goal and limits,
and more runs if needed. The search assumes one transition from passing
to regressing. Multiple regressions and recoveries can hide earlier crossings.
A merge represents its entire first-parent change.
Each interval applies to one comparison, without a search-wide confidence guarantee.

## Isolation

Git reads local history without fetching, switching branches, staging or
registering worktrees. Historical copies contain selected Git blobs in a new
private repository. They omit common credential filenames and reject linked
sources and submodules. Filtered objects such as Git LFS pointers are read as
stored. The temporary copies are removed after the comparison. Studio keeps
a short local summary of recent checks. Save the JSON for raw timing evidence.
These commands create no editable trial.

As with [verification](cli.md), local installed dependencies and a linked
`.venv` may be shared. Use compatible dependencies for every revision.
Fast Anything checks the project and active Python environments for signs of editable
installs or external paths. If both copies could import the live checkout,
the comparison is inconclusive. Use a clean environment and retry.

List generated results in the workload's `outputs` in `fast.toml`, even when
Git ignores them. New undeclared files can make a comparison inconclusive.
Known ignored scratch locations such as `build/tmp`, `.pytest_cache` and
Python bytecode caches are excluded from that check. Declare any results you
care about explicitly, including files created by a build or test before timing.
Private copies isolate source edits. Historical code, builds, tests
and resets retain the user's permissions and may contact external services.
Use trusted revisions, disposable data and a machine without production credentials.
