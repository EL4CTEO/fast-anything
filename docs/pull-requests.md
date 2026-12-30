# Fast Anything for pull requests

A developer opens a pull request. Fast Anything compares the submitted commit with its common ancestor, checks the output and tests, then flags changes that exceed the project’s limits. A regression can come with a downloadable patch. **The developer decides whether to apply it.** A verified suggestion leaves the submitted revision’s verdict unchanged.

The review is for trusted code. The check covers the selected workloads. It cannot certify an entire application.

[Read the summary](benchmarks/v4-history.md) or [open the offline report](benchmarks/v4-history.html) for seven historical changes in Zod, Next.js, debug and VS Code. It separates detection from repair, lists the unchanged controls, and shows every uncertain result. [Download the raw samples](benchmarks/v4-history.json) or [repeat the study](../scripts/qa/history/README.md).

## Read the result on GitHub

Open **Checks → Performance and behavior** on the pull request. Open the Actions run for the full summary. The table shows the original median, the submitted revision, its percentage change, the permitted increase and, if verified, the proposed result.

| Result                 | What to do                                                                                                           |
| ---------------------- | -------------------------------------------------------------------------------------------------------------------- |
| Passed                 | The measured changes stayed inside the configured limits with matching observed behavior. Check which workloads ran. |
| Performance regression | Inspect the changed function and the first failing commit or remaining range. Review the patch if one is attached.   |
| Behavior changed       | Check program results and tests before considering speed.                                                            |
| More evidence needed   | Inspect the reported cause. Common examples include noise, unavailable counters, changed inputs and build failures.  |
| No matching changes    | No workload ran. A skipped check supplies no performance evidence.                                                   |

A failed performance check is a signal for the reviewer. The review does not configure repository merge rules.

## Try it locally

Use a built checkout and a local repository with full Git history. Install the project’s locked dependencies first. Commit `.github/fast-anything.json` on the target branch before branching for a change. From the project root, run

```sh
fast pr --base main --head HEAD --dry-run
fast pr --base main --head HEAD --patch review.patch
```

When using the source checkout, substitute `node /path/to/fast-anything/dist/cli.js` for `fast`. Use `--cwd PATH` for a separate repository. Patch destinations are relative to the calling directory. Choose a new file each time. The review never replaces an existing path.

- `--dry-run` resolves the commits, policy, selected tasks and limits without running project commands.
- `--details` includes the intervals, noise, full revision IDs and policy SHA-256. `--markdown` formats a GitHub summary.
- `--json --details` adds per-run numeric values to each measured row. The `base`, `control` and `trial` arrays use that row's units. These samples let a reviewer recompute the medians.
- `--json` emits a single report for tools. `--compact` omits the per-metric intervals and noise. The patch and raw process output stay out of both formats.
- Exit `0` means passed, skipped or preview. Check `status`. Exit `3` means a regression, mismatch or inconclusive result, including regressions with verified suggestions. Invalid inputs and runtime errors use `1`. Cancellation uses `130`.

## Choose a workload

Example for a project with an existing test suite and a deterministic reporting command

```json
{
  "schema": 1,
  "project": ".",
  "runs": 7,
  "timeout": 45,
  "test": ["node", "--test", "test/invoices.test.mjs"],
  "protect": ["fixtures", "bench"],
  "suggest": ["src/invoices.mjs"],
  "workloads": [
    {
      "id": "quarterly-billing",
      "run": ["node", "bench/quarter.mjs"],
      "maxIncreasePercent": { "time": 15, "memory": 10, "cpu": 20 }
    }
  ]
}
```

Paths are relative to `project`. Use files or directories with forward slashes. Commands are argument arrays. Keep credentials out of the policy.

- Choose 1–8 workloads and 3–21 measured runs per group. The optional timeout is 1–180 seconds for each guard command. The CLI has an overall eight-minute limit.
- Each workload needs `time`. Add `memory`, `cpu`, `gpu` or `vram` to make that measurement mandatory. Values are maximum percentage increases. CPU time measures processor work. Peak memory on Windows is committed memory across the job. GPU engine time and video memory require [supported counters](gpu-counters.md). An unavailable required reading cannot pass.
- Use `"workload": "existing-name"` in place of `run` for an existing `[[workload]]` in `fast.toml`. This keeps declared output files and state checks. Direct commands compare stdout. Printing a constant success message cannot establish that a database or output file was correct. Use named workloads for those results. Ignored or filtered stdout cannot establish a match.
- Use `whenChanged` to select a workload only for changes under the listed files or directories. Omitted workloads appear in the report. Leave it out to check every scoped change.
- Protect indirect drivers, fixtures and test inputs with `protect`. Direct command paths, common test and benchmark folders, configuration and dependency files already receive protection. Changes to protected inputs on either side of the common ancestor require a separate review.
- Use `build` to supply a build command before comparisons. The current patch generator requires a supported replayable function, a test command and a workload that runs without a separate build. Omit `suggest` for measurements and diagnosis only.

## How a patch earns a recommendation

1. Read the policy from the pinned target commit. Compare the merge base with the submitted head in separate, disposable Git snapshots. The local branch, index and uncommitted edits stay in place.
2. Run the same tests and compare observed results. Interleave original, unchanged control and submitted runs. Compare 95% change intervals with the limits and control noise. For each required metric, the CLI also counts the possible resampled medians exactly. It keeps the wider bounds and higher control noise from the two calculations. An increase counts as a regression only when its entire interval exceeds both the limit and control noise. A result within the limit passes when control noise stays within that limit or the whole speedup interval exceeds the noise threshold. If the first reading is inconclusive, Fast Anything 4.5 measures the workload once more with 21 runs per group and judges only the second measurement against the same limits. The report says when this happened. A result that is still unsettled stays inconclusive. Older GPU readings without a polling window retain the worker’s interval. See [regression checks](regressions.md).
3. For a regression, trace one failing metric through up to four intermediate first-parent commits. The search assumes a single transition. An inconclusive probe leaves a range. A profiled function must overlap changed lines or contain both sides of a deletion to appear as a lead. Deleting lines between functions leaves both neighbors unmarked. Its share of profiled time does not measure its share of allocated memory.
4. Try one built-in rewrite in a temporary copy. Require the exact winning patch, complete recorded and held-out call checks, all planted errors caught and a consistent statistical recount. The test run under the recorder must pass. Missing recording details, unusable calls or inconsistent replay counts block export. Only a changed source file inside `suggest` is eligible.
5. Check every selected workload again against the original baseline. Only a full pass permits export. The report includes the patch SHA-256. A changed head requires a fresh review.

Download the patch, inspect its contents and compare the reported SHA-256 with `sha256sum fast-anything.patch`, `shasum -a 256 fast-anything.patch` or PowerShell’s `Get-FileHash fast-anything.patch`. At the reported PR commit, run `git apply --check fast-anything.patch`. This checks applicability without applying the change. Review the diff before approving it. Push an approved change yourself to trigger a fresh review.

## When a developer or an AI agent writes the fix

A change can add useful behavior and increase memory use. For example, an existing logger might need to respond to new settings. Reverting the change could save memory and break that feature. A withheld suggestion is a useful time to involve the author.

1. Save the original review with `--json --details`. Identify the submitted commit, merge base, affected workload, metric and permitted increase. State which new behavior needs to survive.
2. Start the proposed edit in a separate copy of the submitted revision. Write a focused check for the new behavior. Keep the project's benchmark inputs and limits fixed.
3. Compare the edit with the submitted revision for behavior. Compare the edited revision with the original baseline for cost. Repeat the full set of affected workloads. If the original and new outputs differ intentionally, document that change and review the baseline separately. A mismatch cannot certify a speedup.
4. Show the reviewer the diff, the author of the change, observed results, test coverage and any uncertainty. Let the reviewer approve the change.

A short request for a coding agent could read

> Review the attached Fast Anything result. Preserve the behavior introduced by the submitted commit. Try one small fix in a disposable copy. Run the tests and the affected workloads. Give me the diff, the before and after measurements, and anything you could not verify. Leave my working files unchanged.

## Scope of the workflow

The [workflow](https://github.com/EL4CTEO/fast-anything/blob/v4.5.0/.github/workflows/fast-anything-pr.yml) targets private, same-repository pull requests to `release/**` authored and triggered by the repository owner. It builds the checker from the pinned target, runs on a standard Ubuntu runner with read-only repository access, and uploads only a verified patch for seven days. The job summary contains no raw project logs or source code. There is no automatic commit, merge or deployment.

**Run trusted revisions only.** Project commands execute with the permissions of the machine running them. Disposable checkouts do not isolate arbitrary code. External dependencies may be linked into the snapshots. Use a clean, disposable runner with an immutable installation and no credentials. Keep installation steps out of the workload. Editable installs and links back to a live working tree can invalidate comparisons. The review refuses common cases. Do not enable this workflow for untrusted forks.

The [repository policy](https://github.com/EL4CTEO/fast-anything/blob/v4.5.0/.github/fast-anything.json) exercises Fast Anything’s source index on V4 tests. A change to [the metering example](../examples/pr-metering) also runs monthly and quarterly calculations on generated readings. That example demonstrates a controlled regression. For an independent exercise with a real VS Code helper and two pinned files, see the [three-commit review](../scripts/qa/feats/count-lines/README.md#simulated-pull-request).
