# Fast Anything on Windows

Open a terminal in the checkout. The local command uses this build even when the global `fast-anything` command points to V3.

## Run a first comparison

On a built checkout, run `.\fast.cmd` to open the interactive CLI. Press `/` to find a command. You can also run the memory example directly.

```powershell
.\fast.cmd doctor
.\fast.cmd demo memory
```

To build a fresh checkout, install Git, Node.js 24.14 or newer, Rust 1.101 or newer and a compatible linker. Run `npm ci` and `npm run build`. Check the [overview](v4.md) for additional tool requirements.

## Try a project

Choose a trusted, repeatable command and use test data. The command runs with your permissions. A separate working copy protects the checkout, but your program can still contact external services. Local recordings may contain sensitive data.

```powershell
.\fast.cmd optimize --native --budget 3m --cwd examples\v4-dispatch
.\fast.cmd status --cwd examples\v4-dispatch
.\fast.cmd diff --cwd examples\v4-dispatch
```

Check the output comparison, timing interval and resource use. If the result is inconclusive, repeat it on an idle machine with the same thresholds. A verified change passed the checks for this workload. Review it before using `apply`. Use `undo` to restore the previous files. Keep the same `--cwd` throughout. Use `--session ID` to select an earlier session.

## Explore a bottleneck

```powershell
.\fast.cmd scan --quick --cwd C:\projects\app -- node --import tsx src\report.ts
.\fast.cmd context --details --cwd C:\projects\app
.\fast.cmd plan --native --cwd C:\projects\app
```

Replace the path and command with your own. `context` reads the saved session and shows callers, source dependencies and checks worth running. Agents can use `fast_status` with `action: "context"`. Use `prepare` to edit a dedicated copy, then `verify` and `diff` to inspect the result.

## Check other runtimes

```powershell
.\fast.cmd go --calls --native --cwd examples\rust
.\fast.cmd go --calls --native --cwd examples\v4-driver
.\fast.cmd service --cwd examples\v4-service
.\fast.cmd languages --json
```

`--calls` requires call-level checks. `--whole` checks the complete command. Available checks depend on language, tools and function signatures. For details see [language support](languages.md), [resource limits](limits.md), [file size and cost](size.md) and [benchmark results](benchmarks/v4-real.html).
