# Replaying Elm through ports

The [CPU usage example](../examples/v4-elm/) counts how often a reading exceeds a threshold. Run it with Node and Elm 0.19.1 on `PATH`. Elm needs access to `elm/core` 1.0.5 and `elm/json` 1.1.3, either online or in `ELM_HOME`.

```sh
cd examples/v4-elm
fast scan --calls --focus src/Usage.elm::countAbove
```

The build in `fast.toml` compiles an optimized Elm worker inside each disposable copy. The trusted driver in `fast-replay.json` launches `check.mjs`, which sends one list of readings and its threshold at a time through the worker’s ports. The host checks that all percentages are integers from 0 to 100. It reports each Elm result and the unchanged arguments.

## A boundary missed by the workload

The four recorded calls return 2, 1, 0 and 0, including an empty list. Changing `percent > limit` to `percent >= limit` keeps every recorded result and the total of 3 unchanged.

Replay also tries a generated threshold of 40, half the first threshold. For `[40, 82, 91, 67]`, three readings exceed 40. The edited function counts four. Verification rejects the edit before timing it.

Run `node --test tests/v4-elm.test.mjs` from the repository root after building Fast Anything to reproduce the check. The test skips if Elm 0.19.1 is unavailable.
