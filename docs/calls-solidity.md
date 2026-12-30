# Replaying a pure Solidity function offline

The [tile ID example](../examples/v4-solidity/) packs two 16-bit grid coordinates into one 32-bit integer. The trusted Node driver compiles `Tiles.sol` with the local `solc` package and executes the runtime bytecode in an in-memory `@ethereumjs/evm` instance. Once the two development dependencies are installed, the workload and replay run offline. They require no RPC service, account, deployment or transaction.

## Run the example

In a copy of `examples/v4-solidity`, install its dependencies once, then run the checks and scan.

```sh
npm install --ignore-scripts --no-audit --no-fund
node check.mjs --test
node check.mjs
fast scan --calls --focus Tiles.sol::tileId
```

The workload prints `4295163906`. The driver in `fast-replay.json` records four calls. During verification it validates each argument pair, encodes the two unsigned integers using the compiler’s function selector and runs the bytecode in static mode. It checks for execution errors and verifies the result fits in 32 bits before returning the value and unchanged arguments.

## Why the total can hide a regression

Swapping the row and column in the function body preserves the workload’s total because each pair also appears in reverse order. For `(1, 2)` the original returns `65538` and the swapped version returns `131073`. Replay catches the first mismatch before timing.

This example covers one fixed numeric signature. Timing includes Node startup, compilation and the local interpreter. It measures the complete command and gives no estimate of execution costs on a network.

## Reproduce the integration test

From a built Fast Anything checkout, install the example from its own manifest. It selects a patched `tmp` dependency for the Solidity compiler. Keep this override when preparing a separate development directory.

```sh
npm ci --prefix examples/v4-solidity --ignore-scripts --no-fund
npm audit --prefix examples/v4-solidity
node --test tests/v4-solidity.test.mjs
```

Without the dependencies, the declaration check still runs and both runtime tests skip.
