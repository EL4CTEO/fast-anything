# Function replay in Zig, Fortran, Nim and Free Pascal

Run the project's build and workload from its root. With a trusted project that compiles a single Zig file, for example, use

```sh
fast scan --calls --focus main.zig::bump -- zig run main.zig
```

If a project builds a binary separately, configure the build in `fast.toml` so the probe can recompile the selected file. Keep the same `--focus` for verification. A supported workload must visit the function and run synchronously. An application that relies on shared references, global state, scheduling or external effects may fail to reproduce the recorded result.

| Language | Supported input forms | Results |
|---|---|---|
| Zig | File-level `fn` with typed parameters. `i8` through `i64`, `u8` through `u64`, `isize`, `usize`, integer slices and fixed arrays | A supported integer, slice, array or `void` |
| Fortran | Free-form procedure with an explicit `end function` or `end subroutine`. Declare arguments with `integer`, `integer(4)` or `integer(8)` and `::`. Scalars and one-dimensional arrays with literal extents are supported. Assumed-shape `(:)` arrays need a module or program host. | Scalar integer or subroutine |
| Nim | Unambiguous file-level `proc` with a single-line header. `int`, `int8` through `int64`, `uint8` through `uint32`, `seq[T]` and `openArray[T]`, including `var` parameters | A supported integer, sequence or `void` |
| Free Pascal | Plain `program` with a top-level function or procedure. `ShortInt`, `SmallInt`, `Integer`, `LongInt`, `Int64` and open arrays of those types. Supports `var` and `const` parameters. | Scalar integer or procedure |

The Zig probe uses the explicit I/O context in Zig 0.17. It requires a conventional `pub fn main` in the same file. The temporary source gets an initialization statement and, for a parameterless main, a `std.process.Init` parameter. Fortran procedure names and Pascal names are shown in lowercase. The Fortran probe uses Fortran 2018 and skips `intent(out)` because its input is undefined. Unsupported forms include generated declarations, overloads, generic procedures, multiline Fortran statements, nested Pascal declarations and user-defined types.

The probe writes the input, result and caller-visible arguments at return. In-place changes to an empty or nonempty vector are checked separately from the result. A procedure with no result emits JSON `null`. The probes accept at most 16 recordings per process, 8 MiB total, 2 MiB of arguments per sample and 300,000 elements per vector. Inputs must be exact JSON integers within ±9,007,199,254,740,991 and within the declared integer type. Wider outputs are decimal strings.

The tests in `tests/v4-calls-scientific.test.mjs` compile real programs when their toolchains are available. They exercise argument mutation, empty vectors, generated inputs in both orders, invalid data and ambiguous declarations.
