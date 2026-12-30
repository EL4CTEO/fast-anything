# Replay individual COBOL invoice charges

[The billing example](../examples/v4-cobol) adds a flat delivery fee to each order. Pickup is free, standard delivery costs 500 cents and express delivery costs 900 cents. All amounts use integer cents.

Run these commands from `examples/v4-cobol` with Fast Anything and a working GnuCOBOL toolchain on PATH. The `cobc` compiler must be able to build a native executable.

```sh
node check.mjs
fast scan --calls --focus invoice.cob::price-order -- node check.mjs
```

The ordinary run prints `Invoice total in cents 15239`. The trusted driver in `fast-replay.json` compiles `invoice.cob` in a temporary directory, sends a batch of fixed-width records over standard input and reads one charge per order. Replay uses the same four orders in both directions. Each input has a six-digit subtotal and a delivery code of 0, 1 or 2.

The [integration test](https://github.com/EL4CTEO/fast-anything/blob/v4.5.0/tests/v4-cobol.test.mjs) swaps the standard and express rates in a trial copy. The total stays unchanged because this batch contains one order of each paid type.

| Order | Original charge | Swapped rates |
|---|---:|---:|
| Pickup | 1,299 | 1,299 |
| Standard | 8,000 | 8,400 |
| Express | 1,440 | 1,040 |
| Pickup | 4,500 | 4,500 |
| **Total** | **15,239** | **15,239** |

Verification rejects the second order before timing. Run `node --test tests/v4-cobol.test.mjs` from the built repository to reproduce it. The test skips when `cobc` is unavailable.
