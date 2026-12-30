# Verify one function or one input at a time

A matching aggregate can hide an incorrect individual answer. Fast Anything can make the original and modified programs answer the same inputs before starting a full workload comparison.

## Choose a verification path

```sh
fast scan --calls --focus main.go::unique -- go run .
fast go --calls --native --cwd examples/rust
fast scan --inputs cases.json --focus src/main.ml -- ./catalog
fast go --calls --native --cwd examples/v4-driver
fast scan --whole -- ./catalog
```

- Python, Node.js JavaScript and TypeScript use the integrated replay engine by default. It can also check observed writes and test its coverage with planted changes.
- On other supported files, a normal scan can try an automatic probe in a temporary copy. It requires a unique supported signature that the workload reaches. A failed automatic capture leaves whole-program evidence only. A fresh `scan`, `go` or `optimize` with `--calls` requires replay. A trusted `fast-replay.json` takes precedence when you explicitly pass `--calls`. A custom `--profile-command` needs explicit `--calls` to add another probe.
- `--inputs` runs the same executable with individual text inputs and compares complete stdout. Use this for a filter, compiler wrapper, simulator or other batch command.
- `--whole` disables function probes. Use it when the workload depends on mutable service state, cannot be replayed independently, or any extra calls would be unsafe.

For a new session, use `--focus file::function` to select the declaration explicitly. Afterward use `--session ID` without repeating the recording options. A required replay session refuses a different target. For a profile or workload scan, check `scan.callReplay`. For a verified trial, check `result.replay`. An adapter name identifies the extra gate. This is separate from the function profiler that determines `scan.level`.

### What gets compared

1. Capture input arguments, with return values and post-call arguments when available. Run another original copy to check that the captured cases can be replayed independently.
2. Deduplicate inputs and derive up to eight additional cases. Typical changes include empty lists, reversed values and shorter strings. A supplied length constraint stays fixed. The original program must accept the extra cases. If it cannot process the generated batch, verification may retry the original inputs alone and report the excluded count. Instability or disagreement with recorded results makes replay inconclusive.
3. Rebuild and replay the baseline and candidate in separate disposable trees. Run the inputs forward and backward to expose order dependence. A missing result, a different return value or an observable argument mutation stops verification. A change to a required automatic signature also fails.
4. Only an uninstrumented program is timed. Run configured checks, compare complete workload outputs and declared state, and check memory and timing. A matching replay alone cannot produce a winner.

The separate adapters are limited to one target per comparison. They do not trace arbitrary writes, aliases, exceptions, asynchronous tasks, device kernels or every runtime type. Some languages encode large integer results as strings. A pass establishes agreement on represented values and configured observations only. Do not equate time inside a call with sampled self time.

## Text input files

Create a project file such as `cases.json`. Include line breaks inside a string if the program expects them.

```json
["", "alpha\n", "a,b,a\n", "città 🚲\n"]
```

Use `--inputs cases.json --focus src/filter.ml -- ./filter`. Pass an explicit source path and an argv after `--`. The file must contain one to sixteen strings in a UTF-8 JSON array, up to 1 MiB. Build a compiled program in `[checks].build` if needed. The command must exit successfully and produce nonempty UTF-8 stdout of at most 2 MiB per case. Text input is written directly to stdin. It is never expanded in a shell command or inserted into argv.

Each timed run includes a fresh child process for each supplied input, in order, and checks a digest of the framed outputs. Repeated inputs count toward workload timing. Separate replay checks compare distinct outputs, including whitespace. This mode cannot observe mutations inside the child program. Use a language driver if you need that evidence.

## Bring a driver

Put `fast-replay.json` in the project root and run `fast scan --calls`. All scripts and build commands run with your permissions. Inspect them before use. The [SQL example](../examples/v4-driver) runs a real prepared statement using `node:sqlite`. The [WebAssembly example](calls-wasm.md) uses an existing export.

```json
{
  "version": 1,
  "targets": [
    {
      "file": "count.sql",
      "name": "customers",
      "line": 1,
      "parameters": ["int"],
      "run": ["node", "--no-warnings", "check.mjs"]
    }
  ]
}
```

A target names a source file in the snapshot, a function or query, a one-based line and a parameter list. Choose exactly one matching target with `--focus` if multiple targets exist. The supported shapes are `int`, `uint`, `float`, `bool`, `string`, `ints`, `uints`, `strings` and `json`. Use finite numbers and integers exactly representable in JavaScript. Avoid keys repeated in a JSON object.

| Field | Contract |
|---|---|
| `run` | Nonempty argument array for the replay program, run from the project root |
| `record` | Optional argv for recording. Defaults to `run` when there are no supplied cases |
| `cases` | Optional arrays of arguments. Use this instead of `record` for one to sixteen provided cases |
| `generate` | Defaults to true. Use false when only the supplied or observed inputs are valid |
| `transport` | `stdio` by default. Also supports `files`, `text` and `json` |

For `stdio` the program reads `FAST_ANYTHING_MODE`. In `record` mode write one JSON object per line to stdout. Only `args` is required. Optional `value` and `after` let the verifier check its control run against the original workload. Optional `ns` is a nonnegative elapsed time in nanoseconds.

```json
{"args":[3],"value":450,"after":[3]}
```

In `replay` mode read one JSON argument array per line from stdin. Emit exactly one object per line with both `value` and `after`, in the same order. Include all arguments in `after`. Use `null` for a void result. Send diagnostics to stderr.

```json
{"value":450,"after":[3]}
```

For `files` use `FAST_ANYTHING_INPUT` during replay and `FAST_ANYTHING_OUTPUT` in both modes. These private paths carry the same JSON Lines protocol. For `text` and `json` supply `cases`. Each input starts a fresh process. The former passes one string verbatim, the latter a JSON argument array followed by a newline. Stdout becomes the observed value. Process startup is part of timing only when the workload also launches those processes.

Record at most 16 calls and 8 MiB total, with an argument array up to 2 MiB. A replay batch has at most 48 responses including the reversed pass, with a 32 MiB total limit. Raw call inputs remain in the local session. The CLI, MCP responses and Studio expose counts and labels. Do not share the private session folder or run a driver against sensitive production data.

### SQL trial

With an explicit SQL driver, a narrow rule can test replacing a positive correlated `EXISTS` in a single count query with a single-column `IN` lookup. It preserves the comparison order and rejects negation, extra predicates inside the subquery, duplicate aliases, additional statements and unknown query forms. Different engines and data distributions can favor either plan. Use a representative fixture, exercise NULLs, duplicates and missing rows, and review the result before applying.
