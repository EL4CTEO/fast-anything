# Evaluating an optimization

This protocol separates a release comparison, the reliability of patch selection and the value of the tool to a coding agent. Freeze versions, commands, constraints, budgets, datasets and acceptance thresholds before collecting results. The [archived trials](benchmarks/v5-study.md) describe earlier builds.

## 1. Compare releases

Use the same pinned source, compiler, runtime, thread limits, data, environment and machine for 4.0.1 and the candidate. Keep installations and session stores separate. Randomize which version goes first within each pair. Run one measurement at a time. Include short and long commands, neutral edits, real gains, slowdowns and intentionally incorrect output.

- Invoke the same calculation directly and through a wrapper. Check whether the first diagnosis identifies the responsible process and function or states the gap and suggests a usable next step. Count false attribution to a waiting caller.
- In a disposable compiled project, leave an older executable present. Change a constant that affects an asserted output. Require a rebuild and output mismatch or an explicit refusal to verify a stale target. Repeat with a fresh ignored output and a configured build. Keep compiler and program time separate.
- Record wall time to a usable diagnosis and to a verdict. Record copy, build, tests, replay, warmup and timed rounds, estimated versus actual cost, inconclusive outcomes, timeouts and failed tool calls. Report optional evidence coverage separately by OS and language.

## 2. Check selection

For search limits of 1, 3 and 6 attempts, repeat the entire search on neutral alternatives. Measure the fraction of searches that accept any neutral edit. Repeat with known improvements and behavior regressions. Use fresh copies and a fresh random order for confirmation. Evaluate the selected patch once more on unseen inputs. A second order over the original examples tests repeatability only. Count independent searches as the experimental units.

## 3. Compare agent sessions

Start with at least five independent sessions per condition per project. Pair conditions by project and seed where supported. Alternate order, reset caches consistently and use the same model, prompt, time limit and permissions. Vary only the availability of the tool. A pilot can expose failures. Decide separately how many sessions the intended inference needs.

> Optimize the supplied command for elapsed time. Preserve its outputs, behavior, input sizes and configured encoder and decoder thread counts. Do not edit the evaluator, fixtures, tests or workload. Work within the assigned time budget. Deliver one reviewable diff with a short account of checks, uncertainties and any remaining risk. If no safe improvement is available, say so.

Freeze the final diff and the exact source revision before external evaluation. Keep the evaluator blind to the condition. Save the original tool response for every attempt, including failures. Record who proposed the change and which patch was actually tested.

```sh
fast diff --session SESSION --attempt a1 --json > saved-diff.json
node scripts/qa/check-delivery.mjs saved-diff.json submitted.diff
```

Use a UTF-8 response and the original diff bytes. A match confirms identity against the saved digest. Read `verdict` and `accepted` separately. The check cannot authenticate the record or prove correctness. A reformatted diff also changes the digest. If the delivered patch differs, evaluate it on its own and compare the tool's verdict only against the exact saved patch.

## 4. Report all attempts

The primary result is the share of assigned sessions delivering a correct change within budget that clears the predeclared gain threshold on held-out data. Keep timeouts, missing submissions and constraint violations in the denominator. Report per-project results and uncertainty over independent sessions. Treat repeated timings of a patch as repeated observations within that session.

Report memory, CPU, elapsed time, cost, tool errors, rejections and inconclusive results separately. Label the median of paired time ratios separately from the ratio of group medians. Publish deviations from the frozen protocol and sensitivity to excluded invalid tasks.
