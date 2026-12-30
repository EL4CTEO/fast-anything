# TypeScript projects

## Pick the right command

Start in the repository root. Run `fast inspect` to read package names, workspaces, build scripts, test scripts and existing `fast.toml` workloads. This command never installs dependencies or runs a project script. Install the project's usual dependencies before measuring.

```sh
fast scan --script bench --workspace @store/report
fast scan --script bench --workspace apps/report
fast scan -- node --import tsx src/report.ts
fast scan -- node dist/report.js
```

These are four alternative invocations. The workspace options accept a manifest name or a relative directory. `inspect` recognizes npm, pnpm, Yarn and Bun layouts. npm and pnpm were exercised with live workspaces on Windows. The runtime inside a package script determines what can be recorded. Check `scan.level` and the profiling notes on each run. Some runtimes only support whole-command comparisons.

A useful benchmark finishes, returns deterministic output and exercises meaningful work. A development server, watcher or test suite that prints elapsed time usually makes a poor benchmark. Put checks in the checks section and use a separate program that prints a stable result for timing. Startup and the package manager are part of the end-to-end time when you measure a package script.

## Run the bundled workspace

From a built source checkout, install the example's dependencies once. Run the following in the repository root.

```sh
npm install --prefix examples/ts-workspace --ignore-scripts
node dist/cli.js inspect --cwd examples/ts-workspace
node dist/cli.js go --native --cwd examples/ts-workspace --workspace apps/report --script bench
node dist/cli.js status --cwd examples/ts-workspace --details
node dist/cli.js diff --cwd examples/ts-workspace
```

The example uses a linked local catalog package, a path alias, a TypeScript loader, a separate type check and tests. Each project copy gets its own `node_modules` layout. Internal package links point into the corresponding copy. External package contents and a Python virtual environment may be shared. The copies isolate edits, but commands still run with your account's permissions. Avoid commands that modify installed dependencies or use live data.

## Builds and checks

Use `fast init --script bench --workspace apps/report` to save a detected command and checks. Review the generated `fast.toml`. An existing file is preserved. The chosen package takes priority over root scripts. When there is no configuration, Fast Anything can infer a build for generated output, a type check and a test command. Check the planned commands in the menu or use `--no-infer` to disable inferred commands and Node loaders. A configured build runs outside the benchmark.

```toml
[[workload]]
name = "report"
run = ["node", "dist/report.js"]

[checks]
build = ["npm", "run", "build"]
typecheck = ["npm", "run", "typecheck"]
test = ["npm", "test"]

[proof]
runs = 9
min_gain = "3%"
```

Use local TypeScript source maps when possible. The profiler measures the executing JavaScript and maps named functions to tracked TypeScript. Without a map, an explicit `rootDir` and `outDir` can be used if exactly one tracked source and one declaration match. Remote URLs, missing declared maps, stale embedded sources and ambiguous mappings cannot establish an editable TypeScript target. Rebuild before measuring and check `--details` for the mapping. Verification builds both versions again, checks that the emitted module changed and replays its JavaScript. Review the resulting source patch and rebuild your project after applying it.

## Choose a change

`--native` keeps the language. `--port` ranks other languages. `--auto` can consider both. For supported JS and TS functions the built-in editor looks for repeated membership checks, read-only first-match or grouped joins and repeated construction of formatters or stateless regular expressions. It conserves first-match order and handles cases like signed zero, duplicate keys and `NaN`. Dynamic code, unusual prototypes, proxies and hidden input mutation still require review. Consult `fast plan --details` for the actual options.

Run a two-file example with no dependencies after building the CLI.

```sh
node dist/cli.js go --bundle --cwd examples/ts-invoices
node dist/cli.js diff --cwd examples/ts-invoices
node dist/cli.js report --cwd examples/ts-invoices
```

The editor can simplify a loop that repeatedly splits strings with a literal separator and one greedy capture of the rest, such as `header.split(/:([^]+)/)`. It checks for a missing or trailing separator and keeps the extra field returned by `split`. Review code that observes global RegExp match state or changes built-in methods.

A simple key-value parser can also avoid intermediate arrays. The editor recognizes a split followed by a loop that fills a fresh dictionary from exactly two fields. Literal field splits keep the first two fields. A greedy capture keeps the complete suffix. Trimming and repeated keys retain their original behavior. A guarded separator can fall back to the existing parser when a closing bracket might change the split. Custom callbacks and more complex patterns require a separate edit.

For a projection like `authors.map(a => posts.filter(p => p.authorId === a.id))` on two read-only array parameters, the grouped join builds a per-call index. Each lookup returns a fresh array in the original order. The editor keeps the original path for holes, property getters, subclasses and custom array methods. Strict equality still excludes `NaN` keys. Check the memory trade-off on your data.

For CommonJS modules compiled by `tsx`, the recorder watches bindings inside the generated module wrapper. This also captures calls between functions in the same file. At binding time it reads a fixed set of own boolean build flags, including `__DEV__`, `__PROD__`, `__TEST__`, `__DEBUG__`, `__SSR__`, `__CLIENT__`, `__SERVER__` and `__BROWSER__`. Getters and non-boolean values are skipped. The reference, control and candidate replay workers restore the same values. Conflicting workload configurations require separate trials. The details view reports the names of restored flags.

When a TypeScript loader emits several functions on the same line, the Node probe consults its in-memory source map using both line and column. It accepts a position only inside the same source file. Precompiled JS with a separate TS source uses the build mapping described above.

`--bundle` tests up to three functions with built-in changes. To edit an explicit set, run the following from the project root using an installed CLI.

```sh
fast scan
fast prepare --native --focus format.ts::formatTotals --also filter.ts::allowedAccounts
fast verify --attempt a1
```

Edit the returned trial copy before verification. Replace `a1` with the actual attempt ID. Repeat `--also` up to seven times. Every selected function must be measured and changed. A combined trial has one end-to-end speed result and separate checks for each function. Cross-language ports and whole-workload mode use a single focus.

## Interpret the result

- **Verified** means the patch passed the configured checks for this workload. Use `diff` to review it. Apply with `apply --session ID` only when you want the change. Undo with the same session ID.
- **Needs an edit** gives you a workspace and an implementation brief. The original source is unchanged.
- **Inconclusive** means the evidence was insufficient. If the machine was busy, run `verify --session ID --attempt a1 --runs 21` on a quieter machine. The new report retains earlier results.
- **Rejected** means a check failed, a behavioral mismatch was observed or the change exceeded a limit. Read `status --details` and the report before revising the trial.

Use `--compact` for a shorter JSON result. Every suggested action includes an argv array and an MCP tool with matching arguments. See [the agent interface](agents.md).
