# Replay a Mojo command with UTF-8 input

The [Mojo example](../examples/v4-mojo) prints the number of characters needed to encode stdin as padded Base64. It counts bytes in 4 KiB chunks. For example, `€€` is six UTF-8 bytes and needs eight Base64 characters.

Run these commands from `examples/v4-mojo` on Linux with Fast Anything, Mojo 1.2.0 and a working C toolchain on PATH.

```sh
printf '%s' '€€' | mojo run length.mojo
fast scan --inputs cases.json --focus length.mojo -- ./length
```

The first command prints `8`. The scan uses the [build command](../examples/v4-mojo/fast.toml) in each isolated checkout. Every string in [cases.json](../examples/v4-mojo/cases.json) goes to a fresh process with no extra newline. Replay compares the complete stdout for each input.

The [integration test](https://github.com/EL4CTEO/fast-anything/blob/v4.5.0/tests/v4-mojo.test.mjs) changes `(byte_count + 2) // 3` to `(byte_count + 1) // 3` in a trial copy. Both versions print `4`, `4`, `8` and `0` for the four supplied inputs. Replay also tries the first character of `foo`. For `f`, the correct answer is `4` and the trial prints `0`. Verification rejects the change before timing.

From the built repository, run `node --test tests/v4-mojo.test.mjs`. The test skips when the Mojo compiler is unavailable.
