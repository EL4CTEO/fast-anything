# Call replay for Clojure, Erlang, Elixir, Haxe and Gleam

Choose a deterministic function reached by the project's normal command. Use `scan --calls --focus path::name` with that command. For example, a tracked Haxe application with a public static function called `edit` can run the probe through its interpreter.

```sh
fast scan --calls --focus Main.hx::edit -- haxe --main Main --interp
```

The check uses disposable source copies. Recording snapshots the inputs before the call, saves the result, final arguments and elapsed nanoseconds, and lets the application continue. Replay takes over at the function's first call, processes the JSON input lines and exits. A guard prevents recursion from starting another replay. Timing includes calls made by the selected function.

## Supported declarations

| Language | Supported functions | Values |
| --- | --- | --- |
| Clojure | Top-level, public, single-arity `defn` in a `.clj` file | Integers, Booleans and flat integer vectors. An explicit `^clojure.lang.IPersistentList` hint preserves list semantics. |
| Erlang | A single named clause in a `.erl` module, explicitly exported by name and arity | Integers, Booleans, flat integer lists and UTF-8 binaries |
| Elixir | Public `def` with parenthesized arguments in a single `defmodule` in `.ex` or `.exs` | Integers, Booleans, flat integer lists and UTF-8 binaries |
| Haxe | Public static functions with a block body and explicit parameter and return types, on system targets | `Int`, `Bool`, `String`, `Array<Int>`, `Array<String>` and `Void` results |
| Gleam | Public typed `pub fn` on the Erlang target, with at least one integer or integer-list parameter | `Int`, `List(Int)` and `Bool` |

For example, the following declarations give the probe explicit parameter types.

```clojure
(defn score [^clojure.lang.IPersistentList xs ^long n]
  (+ (reduce + xs) n))
```

```erlang
-export([score/2]).
score(Xs, N) when is_list(Xs), is_integer(N) -> lists:sum(Xs) + N.
```

```elixir
def score(xs, n) when is_list(xs) and is_integer(n), do: Enum.sum(xs) + n
```

Clojure also accepts ordinary unhinted names. The reader for replay data recognizes only compact JSON integers, Booleans and integer arrays. It never submits input to Clojure's code reader. Erlang and Elixir use the OTP `json` module and support simple type guards. Gleam parses the accepted JSON subset directly and uses Erlang standard library functions for file access. Haxe uses `haxe.Json` and `sys.io.File`. The adapters add no application dependencies.

## When to use a driver

The scanners deliberately skip ambiguous declarations, overloads, pattern-matching heads, destructuring, and many macro or directive forms. Use single-process workloads. The probes do not restore distributed state or preserve object identity. For the immutable collections supported here, post-call arguments equal the inputs. Haxe checks actual array contents after each call. If the application requires external state, a custom transport or a different runtime target, choose a replay driver or whole-workload verification.

The recorder attempts up to 64 calls and stores up to 16 successful observations within 8 MiB. Inputs must fit in 2 MiB of JSON. Collections are limited to 300,000 elements. Inputs outside the JSON-safe integer range of ±9,007,199,254,740,991 are skipped. Where the language permits wider integers, wider results are represented as decimal strings. Haxe `Int` inputs are checked against signed 32-bit bounds. Keep session data private if the workload contains sensitive values.
