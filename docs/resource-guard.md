# Guard a Git change against resource growth

Use a deterministic command in a trusted Git project. A normal [Git comparison](regressions.md) checks elapsed time. Adding a resource goal checks that resource and elapsed time independently.

```sh
fast guard --goal memory --max-growth 5 --max-slowdown 8 -- node bench.mjs
fast guard --goal cpu --workload invoices --runs 9
fast investigate --base main --head HEAD --goal memory --max-growth 5 -- node bench.mjs
```

Choose `memory` for peak memory, `cpu` for CPU time, `gpu` for sampled GPU engine time or `vram` for sampled video memory. Use the same platform and workload across revisions. For graphics, launch the GPU program directly and give it enough work to collect repeated samples.

`--max-growth 5` allows a 5% increase in the selected resource. It defaults to 5% with a resource goal and requires one. The independent elapsed limit comes from `--max-slowdown`, the selected workload’s `max_regression` budget or the 5% default, in that order. `--goal speed` keeps the elapsed-only behavior. Git comparisons reject `balanced`.

## Reading a comparison

The worker interleaves the baseline, candidate and a repeated baseline to estimate noise. Each gate compares a 95% interval for the candidate’s relative increase against its limit.

- A regression requires the entire interval to exceed both the limit and control noise.
- A pass requires the entire interval to fit inside the limit. If control noise exceeds the limit, a pass also requires a clear improvement beyond that noise.
- Missing, inconsistent or too brief readings give an inconclusive resource verdict. All three groups need positive readings for every run. CPU time needs at least 50 ms and GPU engine time at least 5 ms at each group’s median.

Both gates must pass for the candidate to pass. A proven regression in either gate blocks it even if the other gate is inconclusive. An output mismatch or changed dependency declarations still prevent attribution. The [standard Git checks](regressions.md) cover configuration, builds, tests and checkout handling.

## Following one regression

`investigate` checks the tip first. If the selected resource regresses, it follows that resource through first-parent history. This also applies if both gates fail. When only elapsed time regresses, it follows elapsed time. Each midpoint uses the original baseline. The search stops with an incomplete range if the tracked gate is inconclusive or a midpoint cannot be compared.

In JSON, `goal` identifies the selected resource, `growth` is its permitted fractional increase, and `metric` names the demonstrated regression. Each measured comparison records `elapsedStatus` and a bounded `resource` summary. Its `change`, `low`, `high` and `noise` are fractions, so `0.05` means 5%. The tip’s `status` covers both gates. A midpoint’s `status` answers the tracked question only. An earlier unrelated slowdown can therefore appear in a midpoint whose memory usage still passes.
