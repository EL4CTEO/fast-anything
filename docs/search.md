# Find a patch worth reviewing

Start with a command that represents real work. This example uses the included invoice project. Run it from a built checkout.

```sh
node dist/cli.js optimize --cwd examples/ts-invoices --native --autonomous --objectives speed,memory --budget 3m
```

Fast Anything measures the original, tries changes in private copies and reports the result. It can leave a patch ready for review, a draft that needs an edit, or an explanation of what stopped the search. Your files stay in place until you explicitly apply a winner. Run trusted workloads only. Project commands still have your user permissions.

## Choose a goal

| What you need | Command flags |
|---|---|
| A faster command | `--goal speed` |
| Lower peak memory, with up to 2% more elapsed time | `--goal memory --max-slowdown 2` |
| A faster command that stays under a fixed memory ceiling | `--goal speed --max-memory 512MiB` |
| A faster command, ranking the passing patches on time and peak memory together | `--objectives speed,memory` |
| Lower CPU time, ranking the passing patches on CPU and elapsed time | `--objectives cpu,speed --max-slowdown 3` |

The **first goal must improve** under the usual verification rules. If you also supply `--goal`, it must match the first entry. Use two to five different entries from `speed`, `memory`, `cpu`, `gpu` and `vram`. A secondary metric can get worse. Use [limits](limits.md) for a hard ceiling on every run. Use [build size and delivery](size.md) separately for `size` and `cost`.

On Windows the memory goal uses committed memory for the entire job. Direct-process working set, where available, appears separately. GPU readings depend on the machine and the program. A missing reading cannot count as a saving.

## What autonomous search does

1. **Start from the measured work.** Fast Anything can use [caller and dependency observations](architecture-insights.md) to suggest experiments. An observation alone never qualifies a patch.
2. **Try local changes.** `--autonomous` enables deep search with six trials and five minutes by default. Change these with `--limit` and `--budget`. [Performance memory](performance-memory.md) can reorder built-in edits for a matching project snapshot. Use `--no-memory` to opt out.
3. **Cover several files.** With replay available, the automatic planner can try several groups of up to eight distinct functions. A group can span files. If replay identifies a function with no usable calls or no detected planted faults, the planner can try the other edits together on a fresh copy. Otherwise a rejected group of three or more edits can be split. Untried groups take their first turn before these retries. Each retry uses a trial and must pass all checks. Explicit scopes stay fixed.
4. **Check the whole command.** The worker checks configured tests and observed behavior, then compares the original, unchanged controls and the trial. A pinned [project plan](checks.md#require-checks-before-a-patch-can-win) adds checks for other workloads. An error, failure or incomplete result keeps that patch out of the ranking.
5. **Leave the decision to you.** With time left and no winner, Fast Anything can prepare a scoped editing copy and a `TASK.md` brief. A deadline stops further trials and checkouts. A completed draft can still be returned. External editing requires an explicit CLI `--agent` selection. MCP never starts an external editor.

## Work on several source files with one command

When a compiler or library has to change both sides of an internal interface, use one whole-command trial. For example, in a Rust project with a workload named `parse`, run

```sh
fast optimize --whole --native --confirm --focus parser/src/buffer.rs --also parser/src/ext.rs --also parser/src/ident.rs --also parser/src/token.rs --runs 19 --budget 30m --workload parse
```

Name two to eight distinct application source files in one language. Use paths relative to the project root. Keep the driver, tests, build files and benchmark inputs outside this list. The scope stays fixed. Edit only the returned private workspace and use its suggested `verify` command. Fast Anything rejects changes beyond the selected sources.

Use a representative input corpus and independent checks. For a parser, compare the entire syntax tree with the reference output and check diagnostics for malformed inputs. The result covers the full command, the observable outputs and the configured checks. There is no replay of individual functions in this mode. A gain on a particular corpus does not establish a speedup for every program in that language.

## Confirm one patch after selection

Use `--confirm` when you want another measurement after trying alternatives.

```sh
node dist/cli.js optimize --cwd examples/ts-invoices --native --autonomous --confirm --runs 9 --budget 10m
```

Fast Anything freezes the selected patch, creates fresh copies, repeats behavior checks and draws a new order for timing. The second comparison uses a fixed number of rounds. With `--runs 9` that means nine original runs, nine unchanged controls and nine candidate runs. Otherwise it uses the configured count. The time budget covers both stages. The search may leave time for confirmation by stopping the first stage early.

The second stage can confirm only the chosen patch. An interruption, a fixed `proof.seed`, a different patch, changed test or replay coverage, or an inconclusive second measurement leaves no applicable winner. The runner-up is never promoted automatically. The policy follows the session. A later `verify` must pass both stages again.

Check `confirmation.status` and `winner` in the full JSON. A successful confirmation records the first result in the attempt's last `previous` entry and the second in `result`. Each has its own interval and order seed. The evidence digest helps detect accidental changes to those records. It cannot authenticate the file's author. The repeated checks can use the same recorded inputs, so a second pass does not extend the claim to other workloads or provide a multiple-comparison guarantee.

## Read the result

For autonomous searches with function replay, `search.coverage` counts distinct source functions and files in the initial plans and the built-in edits actually tried. A retry of the same function counts once. `replayedFunctions` counts targets with reported replay cases. A draft left for editing does not count. These numbers describe the search and say nothing about unexercised code or language-wide speedups.

- **Verified** means a patch was selected for review. Inspect the patch and the inputs that were exercised. Compare the before and after medians for every goal.
- **Needs an edit** means the returned workspace is ready. Edit only that copy. Use the suggested `verify` command so the exact trial and session are selected.
- **Inconclusive** means the evidence could not identify a winner. Check for missing counters, close results or an expired time budget. A longer, representative workload may resolve noisy measurements.
- **Rejected** means a trial failed a check. Read the failed step and compare the program outputs before changing the trial.

Replace `ID` with the session shown in the result. Keep the same project directory.

```sh
node dist/cli.js status --cwd examples/ts-invoices --session ID --details
node dist/cli.js report --cwd examples/ts-invoices --session ID
node dist/cli.js diff --cwd examples/ts-invoices --session ID
```

After reviewing a winner, use `apply --session ID` in that project. Reverse it with `undo --session ID`. A hand-edited draft needs a fresh `verify` first.

## How several goals are ranked

Only passing trials from the active comparison participate. Each selected metric needs comparable measurements from the same runs, including unchanged controls. Time and resource readings use their own units. Very small CPU or GPU timings and incomplete readings can exclude a patch.

Each metric gets a conservative ratio of original to candidate. A value above one favors the candidate. A gain within control noise earns no credit. The reported medians still show what was measured, including any increases.

Fast Anything keeps alternatives when the measurements leave room for a trade-off. One patch removes another from consideration only when it matches or exceeds its conservative ratios on all selected goals and beats its measured ratio on at least one. The score is the geometric mean of the conservative ratios with equal weight. It serves only to rank patches. A unique top score above one is required. Ties leave the original in place.

In `--json` and MCP results, `decision` explains the selection. `tradeoffs.frontier` lists the remaining choices, `excluded` names trials that could not be compared and `rivals` flags alternatives whose measured score reaches the leader's conservative score. These rankings cannot establish which patch will win on a different workload. A passing trial without a `winner` cannot be applied.
