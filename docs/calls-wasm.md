# Replaying a WebAssembly export

The [signature comparison example](../examples/v4-wasm/) uses WebAssembly Text Format (WAT), WABT’s `wat2wasm` compiler and Node’s built-in WebAssembly API. Run the scan with Node and `wat2wasm` on `PATH`.

```sh
cd examples/v4-wasm
fast scan --calls --focus distance.wat::distance
```

The build command in `fast.toml` compiles `distance.wat` in each disposable copy. The Node host loads the resulting module and calls its `distance` export. The export accepts two signed 32-bit integers and counts the bit positions where they differ. Only the Node host reads files or sends call records, so the module’s import interface stays unchanged.

The trusted `fast-replay.json` driver points at the same host, `check.mjs`. During recording it saves the four argument pairs in the workload’s first batch. During replay it validates each pair before JavaScript can coerce arguments to `i32`. The host writes the return value and unchanged integer arguments for each case.

## Why generated cases help

The four recorded pairs have no set bits in common. Replacing `i32.xor` with `i32.or` produces the same workload checksum. Halving the first input of `(12, 3)` generates `(6, 3)`. XOR produces two set bits and OR produces three. Replay detects the wrong return value before timing.

A correct optimization to try in a prepared copy is replacing the function body, including both locals, with `(i32.popcnt (i32.xor (local.get $a) (local.get $b)))`. Keep the module and function declarations. Verification still measures the entire command, including host overhead.

This driver covers the numeric export shown. A module that writes linear memory needs a host that also checks the affected bytes. Run `node --test tests/v4-wasm.test.mjs` from the repository root after building Fast Anything to exercise the compiler, host and full verification path.
