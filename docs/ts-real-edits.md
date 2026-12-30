# JavaScript and TypeScript edits

Fast Anything can propose these local algorithm edits for measured JavaScript and TypeScript functions. Run your usual workload with `fast go --native`, then review the proposed patch with `fast diff --session ID`. The usual checks, replay and timing criteria still apply.

## Reuse a date formatter

The `intl-date-format` rule looks for a native `Intl.DateTimeFormat` instance used immediately by `formatToParts`. It can reuse a formatter for a short explicit locale and the same string options, including an explicit time zone. The module holds at most eight weak references. Each invocation still formats its own date. The cache holds neither dates nor returned parts.

The generated code falls back to the original operation when the options rely on defaults or coercion, the runtime lacks native weak references, or it detects a custom formatter. It assumes ordinary built-ins at module initialization. If your application instruments built-ins, depends on allocation counts or replaces its internationalization data at runtime, check these behaviors explicitly. Test locale changes, invalid dates and transitions into and out of daylight saving time on every supported runtime.

## Count fields or read the last field without splitting the whole string

| Rule | Example | What changes for primitive strings |
| --- | --- | --- |
| `split-count` | `text.split('\n').length` | Count fields by searching for non-overlapping separators with `indexOf`. |
| `split-suffix` | `path.split('/').pop()` or `path.split('/').at(-1)` | Use `path.slice(path.lastIndexOf('/') + 1)`. |

The count starts at one, even for empty input. Each match advances by the separator's full UTF-16 length. Empty fields and trailing separators count. Existing adjustments such as subtracting a final newline stay in place.

The suffix rule accepts a single UTF-16 code unit. A missing separator returns the input and a final separator returns an empty string. Longer separators can overlap. For example, `'aaa'.split('aa').pop()` returns `'a'`, while taking the suffix after the last occurrence would return an empty string.

## When the rules apply

- The receiver must be a stable local variable or parameter. The call must pass one nonempty string literal. For TypeScript, the scanner also checks for a string type through an annotation, a typed loop or a supported callback.
- The result is read directly in a supported value expression. The rules skip writes, ambiguous edits on one line, computed calls, optional splits, regular expressions, extra arguments and receivers such as getters or function calls.
- A runtime check keeps the original expression for other receivers, including boxed strings, proxies and user-defined methods.
- These edits assume standard string and array methods. The scanner skips visible uses of prototypes, `eval`, `Symbol.split` and other signs of possible overrides. It cannot detect every dynamic alias or changes made by another module. Review applications that patch built-ins before applying a change.

## Matched measurements

A local Windows run used Node 26.15.0 and VS Code revision `b0a88f1ae0e77a6c2f8c67a67ff4f514ab307a97`. The harness selected edits through the catalog and transformed the original source in memory. It checked the complete outputs before timing, warmed up each pair, then alternated execution order for 12 paired samples. The input was 114 TypeScript files in `src/vs/base/common` totaling 1,443,054 bytes, or their relative paths for Emmet.

| Operation | Calls per sample | Original median | Candidate median | Ratio |
| --- | ---: | ---: | ---: | ---: |
| Console compactor `countLines` | 3,648 | 46.86 ms | 34.37 ms | 1.36× |
| Full `compact` call on the same files as shell output | 114 | 52.59 ms | 52.64 ms | 1.00× |
| Emmet `getPathBaseName` | 233,472 | 54.51 ms | 27.16 ms | 2.01× |

The line counter improved in isolation. Total compaction time stayed effectively unchanged. Check the effect on your own command, especially for short inputs or very frequent separators.

## CLI verification

The CLI test extracts the original Emmet helper into a temporary project and processes 12,804 TypeScript paths under VS Code's `src` directory 32 times per command. It asks `go --native` to try one edit with seven measurement runs. Each command includes Node startup, loading the path list and computing a checksum.

The CLI accepted `split-suffix` at **256.07 ms → 177.99 ms** (1.44×). Replay covered 260 recorded calls and 64 generated cases, skipped none and caught both planted bugs. This measures a path-processing batch. It gives no estimate of the speed of the VS Code application.

## Reproduce locally

Build Fast Anything first. The ordinary regression tests run without VS Code.

```sh
node --test tests/v4-ts-real-splits.test.mjs
```

For the optional benchmark and CLI proof, set `FAST_VSCODE_SOURCE` to a trusted local VS Code checkout. These tests execute code from that checkout and leave its files untouched. Run the tests sequentially to limit interference.

```powershell
$env:FAST_VSCODE_SOURCE = 'C:\src\vscode'
node --test --test-concurrency=1 tests/v4-ts-real-benchmark.test.mjs tests/v4-ts-real-proof.test.mjs
```

The benchmark prints paired medians. The CLI test also prints the actual verification decision. It checks correctness and replay coverage independently of timing, so a noisy run can finish with an inconclusive decision.
