# Finding work that spans functions

A busy helper can be the right place to measure and the wrong place to start an edit. For example, a lookup may already be fast for one key. A caller that requests thousands of keys in a loop could have an opportunity to batch them.

The architecture analysis uses the saved scan. It reads no source files and runs no project commands. Each suggestion identifies a primary function in `focus`, the other functions to inspect in `related`, and the call pairs in `edges`. It also specifies an experiment, a behavior to protect and a way to test the change.

## Read the evidence

| Field                 | What it establishes                                                                                                                                                                                     |
| --------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `basis: "sampled"`    | The profiler saw each caller and callee pair. Two adjacent pairs can come from different invocations.                                                                                                   |
| `basis: "resolved"`   | The source links the caller to a measured helper. At least one pair has no matching sample. Check each edge for timing evidence.                                                                        |
| `edges[].seconds`     | Inclusive profiled time for that pair across its call sites. Times can overlap. Adding them would double-count work.                                                                                    |
| `edges[].sites`       | Static source locations, loop depths and await markers. A sample for the pair cannot identify which location ran.                                                                                       |
| `focus` and `related` | Source definitions with file, name and line. Use the complete `file::name` for selections. When TypeScript was compiled, each site's file and line refer to the runtime module. Edit the mapped source. |

Call counts, distinct argument estimates, allocation totals and I/O counts describe the helper across the workload. Trace one invocation of the caller to check how much of that work belongs to it. An I/O group can have measurable wait time even when the helper has no CPU samples.

## Choose an experiment

| Kind                  | Evidence used for screening                                                                                                                                                               | First check                                                                                                                                                             |
| --------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `loop-io`             | A loop calls a helper directly or through one intermediate function. The helper has at least three timed SQL, HTTP or file read operations in one group.                                  | Confirm which operations come from this loop. Batch only independent reads where permissions, freshness, transactions and failure order permit it.                      |
| `repeated-inputs`     | A loop or multiple source lines call a helper with at least 1% self time, at least 12 calls and at least three calls per estimated distinct input.                                        | Check for repeated inputs within one invocation. If the helper depends on state or has a reuse blocker, keep every invocation and inspect argument preparation instead. |
| `allocation-boundary` | A helper has at least 1 MiB of attributed allocations. Its caller also allocates at least 1 MiB or calls it in a loop.                                                                    | Trace the lifetime of intermediates. Compare peak memory separately from cumulative allocated bytes.                                                                    |
| `shared-helper`       | A helper has at least 2% self time and two distinct sampled callers, each contributing at least 5% of its inclusive time.                                                                 | Compare input shapes and behavior from both callers before adjusting a common path.                                                                                     |
| `hot-chain`           | Two sampled pairs connect three functions. Each edge and the last helper's own work reach 2% of profile time. The middle function also reaches 2% self time or has an incoming loop call. | Trace a complete invocation. Test moving invariant work out of the loop or filtering before expensive transformations when observable effects allow it.                 |

The summary lists up to five experiments. Sampled pairs rank first. Within each evidence class, the table gives the screening order. Within a kind, the sort uses cumulative I/O time, helper self share, allocated bytes or the shorter of the two edge times for a chain. A given focus appears at most once per kind. This ordering helps decide what to inspect. Only a verified trial can establish an improvement.

The worker retains a limited number of neighbors and sites. Missing edges can reflect sampling or truncation. Quick scans have a partial source map and skip the repeated-input check. The analysis skips ambiguous or protected definitions, workload-only scans and scans with a failed output comparison.

## Keep the edit scoped

In the [workspace example](../examples/ts-workspace), `firstQuotes` calls `canonicalSku` while selecting the first quote per product. From a saved scan of that example, inspect both sides independently.

```sh
fast context --focus packages/catalog/src/orders.ts::firstQuotes --details
fast context --focus packages/normalizers/sku.ts::canonicalSku --details
```

For this example, check whether keys repeat within one order list. Compare whitespace, case and Unicode normalization, and ensure the first original row for each product is still returned in arrival order. The observed workload determines whether this boundary qualifies for a suggestion.

The editor brief searches the full ranked set for the selected function, even when it falls outside the summary. Related functions are read-only unless explicitly selected. For a joint edit in a replay session, select eligible measured functions with `--focus` and `--also`. A waiting helper with no measured calls or self time can still explain an observation but may be ineligible for a joint trial. Keep public signatures intact, run the project checks and verify the full workload before accepting a change.
