# Function replay in Go and Rust

Use `--calls` to require a recording. Choose a function that the workload reaches and that can run repeatedly with independent arguments. Run the command from the project root. For a project laid out like [examples/go](../examples/go), use

```sh
fast scan --calls --focus main.go::unique -- go run .
```

For the configured build and workload in [examples/rust](../examples/rust), use

```sh
fast scan --calls --focus main.rs::unique_count --workload catalog
```

Check `scan.callReplay` for the selected function, number of recordings and distinct inputs. Keep the same focus when preparing an edit. Verification compares the candidate with the original on the same inputs, including repeats in reverse order. For example, an edit that sorts a slice in place can produce the correct return value and still fail the argument mutation check.

## Supported declarations

The probes select one unambiguous file-level function with a plain name and named parameters. They add standard-library code to a temporary source copy. The project must rebuild that copy and run it. A command that always runs an existing binary cannot collect calls.

|               | Go                                                                                                              | Rust                                                                                                                                                                                   |
| ------------- | --------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Scalars       | Signed and unsigned integer types through 64 bits, `byte`, `rune`, `float32`, `float64`, `bool`, UTF-8 `string` | Signed and unsigned integers through 128 bits, `usize`, `isize`, `f32`, `f64`, `bool`, `String`                                                                                        |
| Collections   | `[]T` and `[N]T`                                                                                                | `Vec<T>`, `[T; N]`, `&[T]` and `&mut [T]`, nested to any depth, `Option<T>`, `Result<T, E>` and tuples of up to four values                                                            |
| Project types | None                                                                                                            | Structs, tuple structs, unit-only enums and type aliases without generic or lifetime parameters, built from the types above. A type from another file of the crate needs public fields |
| Methods       | None                                                                                                            | Functions of a plain `impl Type { }` block at file scope, with `self`, `&self`, `&mut self` or no receiver. Select one with `--focus path.rs::Type::method`                            |
| Arguments     | Grouped names are supported. Nil slices stay distinct from empty slices. `[]byte` uses numeric elements.        | Owned values, shared or mutable borrows, including `&str` and `&mut str`                                                                                                               |
| Results       | Zero, one or multiple supported results. Multiple results form a JSON array.                                    | Unit or one owned value of a supported type                                                                                                                                            |

Go functions and methods also take and return the package's own structs, private fields included, pointers, maps, nested slices and `error` results. A method records its receiver as the first argument. One object reached twice in a call is left out. Fixed lengths must be decimal literals up to 16,384. Go channels, functions, interface values, generic functions and types, trait implementations, references inside a type, variadic parameters, raw pointers and Rust `async`, `const`, `unsafe` and foreign functions are outside automatic coverage. One recorded input holds at most 2 MiB and 300,000 items per collection: record on a workload of that size. The adapters use a conservative source scanner and the project's compiler. For other signatures, consider a project-specific `fast-replay.json` driver.

## What a recording covers

Each sample stores arguments at entry, elapsed nanoseconds, the result and caller-visible arguments at return. Timings include nested calls. Go slices preserve changes to elements visible through the original slice, and Rust mutable borrows preserve changes to the borrowed value. Reassigning a Go parameter or consuming a Rust value leaves the caller's recorded input unchanged. The Go recorder skips overlapping slice arguments.

Each probe process records at most 16 calls and 8 MiB total. It skips argument lists above 2 MiB, arrays above 300,000 elements, nonfinite floats and integer inputs outside the exact JSON range of ±9,007,199,254,740,991. Wider integer outputs use decimal strings. Inputs are decoded into the declared types, including width and array length checks. The probe never inserts recorded values into source code.

The Rust recorder also limits work discarded while encoding inputs. A method can receive a large index thousands of times. After 8 MiB of rejected prefixes the recorder tries only argument lists up to 256 bytes. After 16 MiB it stops trying. The program continues to run, and a rejected input never produces a partial record. Later large calls can be missing from the sample. Choose a smaller representative fixture or verify the entire command when those calls matter.

Replay starts on the first visit to the selected function. Recursive calls run its normal body. After writing the observations the replay process exits, so work following that first call runs only in the full workload. Use disposable fixtures and services. Initialization and the target itself can perform external writes. Calls do not reproduce pointer identity, spare capacity, concurrent scheduling, or arbitrary global state. The original must reproduce its recorded observations before a candidate can pass. Ordinary workload checks and timing use copies without probes.
