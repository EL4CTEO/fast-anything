# Function replay in D, Odin and V

Choose a synchronous, file-level function with a plain declaration, named arguments and at most eight parameters. Run the program from its project root with a command that rebuilds the temporary source. For example, for an Odin project with `bump` in `main.odin`, use

```sh
fast scan --calls --focus main.odin::bump -- odin run .
```

| Language | Example declaration | Supported types |
|---|---|---|
| D | `int bump(int[] xs, int step) {` | `int`, `long` and their dynamic arrays |
| Odin | `bump :: proc(xs: []i32, step: i32) -> i32 {` | `int`, `i32`, `i64` and their slices |
| V | `fn bump(mut xs []int, step int) int {` | `int`, `i64` and their arrays, including `mut` arrays |

Use one physical line for the signature and opening brace. Return a supported integer or no value. The latter records JSON `null`. A mutable vector must be the only vector argument. The probes check the caller-visible elements after the function returns, including when a result stays unchanged. D distinguishes null and empty arrays. Odin and V compare vector contents. The probes do not model underlying addresses, spare capacity, concurrency, or external effects.

Keep the selected function free of overloads, conditional declarations, generated signatures and custom types. V needs an explicit module line. Its probe temporarily sets `FAST_ANYTHING_V_ACTIVE` in the disposable process to guard recursive calls. Avoid programs that inspect or modify this marker.

The coordinator uses at most 16 recordings per process, 8 MiB total and 2 MiB per argument list. Integer inputs must fit their declared type and the exact JSON range of ±9,007,199,254,740,991. Wider outputs are decimal strings. The compiler tests in `tests/v4-calls-systems.test.mjs` use `ldc2`, `odin` and `v` when available.
