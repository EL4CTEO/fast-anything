# Function replay for Perl, Lua, Luau and Tcl

Select a top-level function that a trusted workload actually calls. For example, a Lua script containing `local function count(xs) ... end` can be scanned with the following command.

```sh
fast scan --calls --focus main.lua::count -- lua main.lua
```

The scan records inputs in a disposable copy. Verification replays the cases in the original and the edited program and compares the results and caller-visible arguments. A guard allows recursive calls to run inside each replayed case.

| Runtime                                                  | Supported form                                                                                                                            | Replay behavior                                                                                                                                                                                                |
| -------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| 64-bit Perl with core `JSON::PP`, `B` and `Scalar::Util` | Top-level `sub` with simple signatures, `my ($xs,$n) = @_;`, leading `my $x = shift;` assignments or fixed `$_[0]` through `$_[9]` access | Use functions with a single scalar result, including array references. Recording preserves the caller’s context. Void calls supply inputs only. Replay calls the subroutine in scalar context.                 |
| Lua 5.3+ with 64-bit integers                            | Top-level functions and methods with fixed parameters and one result                                                                      | Supports lists, tables with text keys, decimals and objects of classes set up with `X.__index = X`. A missing return becomes null.                                                                                                        |
| Luau CLI                                                 | Same declarations with optional `number`, `string`, `boolean`, `any`, `unknown` and simple list annotations such as `{number}`            | Replay receives at most 256 KiB of input encoded as escaped bytes in the disposable source. The worker extracts only lines that start with a per-run prefix. The CLI needs no filesystem access from Luau.     |
| Tcl 8.6+                                                 | A plain top-level `proc` with fixed parameter names and a braced body                                                                     | Arguments pass by value. Canonical decimal integers and space-separated lists of two or more integers use JSON numbers and lists. Other values, including the empty string and `007`, retain their exact text. |

Use UTF-8 strings and exact integers in the range ±9,007,199,254,740,991. Perl and Lua-family functions also support booleans and lists. Wider integer results use decimal strings where the runtime can represent them exactly. Luau declines numbers outside the safe range. Tcl keeps a wider integer list result as text.

Discovery can skip entire files with complex literal syntax, aliases, dynamic definitions or other ambiguous constructs. Input recording skips unsupported types such as custom objects, cyclic data, shared mutable lists, sparse Lua tables and ambiguous Perl dual values. Keep project tests for input types outside this subset, context-dependent returns and side effects. Use `--whole` for workload-only verification or a trusted `fast-replay.json` driver for custom call formats.

After `npm run build:ts`, run `node --test tests/v4-calls-dynamic.test.mjs` with the desired interpreters on `PATH`. Checks for absent interpreters are skipped.
