# Performance memory

On a fresh `optimize` scan, Fast Anything can use earlier measurements from this
project to decide which built-in edits to try first. This matters when a budget
or trial limit leaves time for only part of the queue.

For example, suppose a combined edit was measurably slower, but one of its
individual edits passed. On the next matching scan, the individual edit can
move ahead of the combination. Both stay in the queue. Every attempted change
still runs through the current verification process. Only this search's results
can qualify for its winner.

To keep the ordinary planner order for one search, add `--no-memory` or set
`noMemory` to `true` in the MCP request.

```sh
fast optimize --native --budget 90s --limit 2 -- node bench.mjs
fast optimize --native --budget 90s --limit 2 --no-memory -- node bench.mjs
```

## Which results count

- The engine version, project root and entire snapshot tree must match. Even an edit to a
  different file starts a new history for that tree. Reverting the file makes
  the earlier snapshot eligible again.
- The workload, argument boundaries, resolved execution settings, checks,
  reviewed plan, scan mode, run settings, gain threshold, ordered objectives,
  slowdown allowance and [resource limits](limits.md) must match. Search
  budgets and trial limits may differ.
- A built-in rewrite can count while it still carries its first verdict and
  belongs to the previous session's active comparison. The language, strategy,
  source, runtime mapping, rule and line must match every target. A bundle has
  its own record. Its members never inherit its result.
- A kept result needs consistent measurements that clear the threshold for its
  goal. A rejection counts only with a measured regression or a confirmed
  limit violation. Build failures, output mismatches, missing measurements,
  inconclusive results and conflicting bootstrap checks contribute nothing.

Each previous session contributes at most one result per matching experiment.
The score is `(kept - rejected) / (kept + rejected + 2)`. Untried edits start
at zero. Repeated successes or regressions carry more weight than a single
outcome. Equal scores keep their original order. For `--goal memory`, edits
that avoid temporary storage keep their slots relative to other edits.

The planner keeps its ordinary order for fixed targets or strategies, explicit
groups, call replay selections, ports, external editors, resumed sessions and
queues with fewer than two local rewrites.

## Reading the result

When prior measurements contribute, the JSON result includes `search.memory`.

| Field | Meaning |
| --- | --- |
| `sessions` | Previous sessions that contributed a measurement |
| `kept` | Matching earlier successes |
| `rejected` | Matching earlier measured regressions or limit violations |
| `matched` | Distinct experiments in this queue with prior evidence |
| `moved` | Queue entries that changed position, including displaced entries |

A value of zero for `moved` means the planner already had the same order.
The counters describe past observations and queue order. Check the current
attempts for fresh measurements.

## Local history and limits

Ranking reads existing session metadata in the project's local Vault. It adds
no database, opens no saved source or patch files, and runs no historical
commands. The summary contains only the five counts above. Sessions started
with `--no-memory` are also excluded as future evidence.

The lookup probes up to 64 recent session folders and checks up to 16 saved
records. A record must date from the last 30 days to affect ranking. The lookup
reads at most 4 MiB per session and 12 MiB in total, and examines the last 64
attempts per session. It skips linked, incomplete or unreadable records. If the
project Vault has more than 1,024 entries, the planner skips this lookup.
Installed dependencies, machine load and external data can change between scans,
which is why every trial still needs a fresh measurement.
