# Run a project's performance checks

Keep the limits and the commands that matter to your project in `fast-checks.json`. Run `fast check --dry-run` to read the plan without launching any commands. A normal run measures each selected check in order and shows a result for each one. It leaves source changes for a separate optimization session.

## Try the included example

From a built checkout, preview the [example plan](../examples/v4-dispatch/fast-checks.json), run both checks, then read the file size by itself.

```sh
node dist/cli.js check --cwd examples/v4-dispatch --dry-run
node dist/cli.js check --cwd examples/v4-dispatch
node dist/cli.js check --cwd examples/v4-dispatch --only module --json
```

The menu offers the same review when it finds a project plan. Read the selected commands and their referenced scripts before approving them. Workloads run with your permissions and can affect external systems. Use trusted code and disposable inputs.

## Make a plan

This example allows exactly 10 MiB for an existing build and measures a Node command five times. Each run must meet both limits.

```json
{
  "schema": 1,
  "checks": [
    { "id": "download", "kind": "size", "artifact": "dist", "maxBytes": 10485760 },
    {
      "id": "report",
      "kind": "resources",
      "argv": ["node", "report.mjs"],
      "runs": 5,
      "maxTime": "2s",
      "maxMemory": "512MiB"
    }
  ]
}
```

Use a regular UTF-8 JSON file inside the project, up to 1 MiB. A plan accepts 1–64 entries. Each `id` starts with an ASCII letter or digit, can also contain a period, underscore or hyphen, and is at most 80 characters. Duplicate IDs and unknown options fail before the first workload runs. Selecting an ID still validates the entire plan.

| Kind | What to provide | What passes |
|---|---|---|
| `size` | `artifact` and a nonnegative integer `maxBytes` | The [logical build size](size.md) stays at or below the cap. This reads existing files and launches no build. |
| `resources` | One workload and at least one [limit](limits.md) | Every measured run stays within each limit and output checks succeed. |
| `leaks` | A [Node](leaks-node.md) or [Python](leaks-python.md) function in `focus` with `inputs`, a local service `scenario` or the default `fast-leaks.json` | Both measured passes report a stable trend. This covers the exercised inputs and duration. |
| `guard` | One workload, optional `base` and `head` revisions and optional thresholds | Elapsed time and any requested resource stay within the regression thresholds. Insufficient evidence leaves the check inconclusive. |

For a workload use exactly one of `argv`, `script`, `workload` or `scenario`. Supply an optional project `workspace` with `script`. Pass each argument as its own string. Use `runs` between 3 and 100. Resource limits include `maxTime`, `maxCpu`, `maxMemory`, `maxGpu`, `maxVram`, `maxRead` and `maxWrite`. Missing required counters cannot pass.

A guard can use `test` and `build` argument arrays. Pin distinct base and head revisions in CI. A measured comparison of identical source trees is inconclusive. Set `goal` to `memory`, `cpu`, `gpu` or `vram` for an additional check. In JSON, `slowdown` and `growth` are fractions. A value of `0.05` allows five percent. On Windows, `maxMemory` and memory goals use committed memory across the job. See [process counters](process-costs.md).

## Pin the reviewed plan

Use `--checks path/to/plan.json` for another file. The JSON preview returns `check.planHash`, the SHA-256 digest of the bytes read from the plan. Run the returned action to use `--plan-hash` with that digest. A changed file requires another review. The digest covers only the plan file. It cannot pin scripts, referenced configuration, dependencies, repository state or the environment.

An MCP client can call `fast_inspect`, then `fast_check` with `{"dryRun":true,"only":"report"}`. Inspect `check.results[].config` and the referenced files. For an authorized run, use the returned action's `tool` and `args`. Every result has its own `id`, `status` and `summary`. A guard mismatch or limit failure is an ordinary check result. Inspect the structured status even when a tool request succeeds.

| CLI exit | Status | Meaning |
|---|---|---|
| 0 | `preview` or `pass` | The plan was read or every selected check passed. |
| 3 | `fail` or `inconclusive` | A check failed or a required measurement could not be established. |
| 1 | `error` or invalid input | An operation failed or the plan could not be read. |
| 130 | Interrupted | Cancellation stopped the remaining work. |

If one check errors, later independent checks can still run. The summary gives errors priority over failed checks and failures priority over inconclusive results. Repeating only a failed check leaves the rest of the plan untested for that run.

## Require checks before a patch can win

Use a complete, reviewed plan with `optimize` to hold each promising trial to the same checks. This example assumes the project has a `bench` script.

```sh
fast check --checks fast-checks.json --dry-run --json
fast optimize --autonomous --script bench --checks fast-checks.json --plan-hash HASH
```

Read all the commands, scripts and referenced files. Replace `HASH` with the preview's `check.planHash`. Leave out `--only`, `--dry-run` and any guard `base` or `head` fields when optimizing. The optimizer always compares the original project snapshot with the submitted patch. A plan for a standalone comparison of two other revisions needs a separate file.

The plan digest covers the JSON bytes. At the start of the search Fast Anything additionally records the applicable manifests, selected configuration, named service scenarios and input cases. These must agree with the snapshot and stay unchanged during verification and application. The snapshot does not freeze your environment, installed dependencies or external data.

- Each passing primary trial gets a fresh copy for the plan. A guard checks the original snapshot against the patch. A resource check compares outputs and tests every candidate run against the requested ceilings.
- A size check reads the submitted files. It does not run a build. A leak check tests the candidate over the configured inputs.
- A failed, missing or incomplete result keeps a trial out of the ranking. Rechecking an edited trial runs the entire plan again. To change the plan, start a new search.
- Inspect `attempt.result.suite` or `attempts[].result.suite` for the failed step, summary and plan hash. The offline report includes the plan and the outcome of each step.

## Passing test totals

When an original test command prints a recognized summary, Fast Anything checks that the trial reports at least as many passing tests in the same format. Fewer passing tests block the change even when the command exits successfully. A missing or changed summary on the trial makes this comparison inconclusive. The original and candidate totals appear under `testCounts` in the trial or Git comparison.

Recognized formats include Node's test runner, simple TAP, Cargo tests, pytest, Python's `unittest` and Jest. If the original summary cannot be read reliably, Fast Anything still checks the exit code. Counts alone cannot prove that the same test cases ran or establish equivalent coverage.

For `python -m unittest`, the total after `Ran` can include skipped tests and expected failures. Fast Anything excludes both when the progress line has one mark per test and matches the summary. A skipped class or subtest can make those counts disagree. In that case, or when quiet or verbose output omits the marks needed to check the exclusions, the count is unknown.
