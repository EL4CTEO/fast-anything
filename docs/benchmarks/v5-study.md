# Archived Fast Anything V5 benchmarks

These are archived Windows x64 observations from a private 5.0.0 development build. The released code and its dependencies can differ. See the [evaluation protocol](../evaluation.md) for how to test a new version.

## Verified edits

We scanned **14 projects on Windows x64**. Two custom edits passed twice with identical output. The repeat trials used 15 runs each for the original, an unchanged control and the edit. The separate invoice demo used a built-in edit and 13 runs per group. Memory refers to peak Windows job commit. [Raw samples](v5-trials.json)

| Workload | Original | Edited | Speedup | 95% interval | Peak memory change |
| --- | ---: | ---: | ---: | ---: | ---: |
| DuckDB · Five reports from one CSV | 0.947 s | 0.325 s | **2.92×** | 2.61–3.13× | -12.0% |
| Fast Anything · Inspect a 238-file build | 0.716 s | 0.604 s | **1.19×** | 1.14–1.25× | +3.8% |
| Invoice demo · Format and filter an invoice report | 0.859 s | 0.133 s | **6.47×** | 6.26–6.75× | -25.7% |

## Original workloads

Stable releases checked on 26–27 December 2026. Separate runs of the original commands. Medians include startup. CPU is cumulative processor time and memory is peak Windows job commit.

| Project | Version | Workload | Median | CPU | Memory |
| --- | --- | --- | ---: | ---: | ---: |
| VS Code | 1.151.1 | Score 16 queries against 12,589 file paths twice | 0.843 s | 1.109 s | 132.4 MiB |
| TypeScript | 7.1.2 | Transpile 16 TypeScript AST modules | 0.713 s | 0.641 s | 122.2 MiB |
| CPython | 3.15.3 | Parse a TOML file 65 times | 0.488 s | 0.312 s | 10.9 MiB |
| Prettier | 3.10.3 | Format 35 JavaScript modules | 0.349 s | 0.594 s | 61.0 MiB |
| pandas | 3.1.2 | Join and group 400,000 rows | 5.398 s | 2.734 s | 97.2 MiB |
| Godot | 4.8-stable | Validate XML and generate the class reference | 2.636 s | 2.172 s | 94.6 MiB |
| Blender | 5.3.1 | Export five scene templates to JSON | 8.259 s | 5.188 s | 40.1 MiB |
| FFmpeg | 9.1 | Scale and encode 180 frames | 3.623 s | 5.344 s | 99.1 MiB |
| Ollama | 0.40.26 | Parse 400,000 text streams | 0.611 s | 0.484 s | 19.1 MiB |
| Bun | 1.5.0 | Transpile 157 scripts four times | 0.419 s | 0.344 s | 67.4 MiB |
| DuckDB | 2.0.1 | Aggregate 4,980 CSV rows | 1.617 s | 1.062 s | 48.9 MiB |
| Bevy | 0.20.1 | Advance 4,096 timers over 4,096 frames | 0.108 s | 0.094 s | 1.0 MiB |
| Vite | 8.4.6 | Build four ES modules | 0.952 s | 0.625 s | 120.7 MiB |
| Fast Anything V5 | 5.0.0 local | Inspect a 238-file build six times | 0.820 s | 0.734 s | 148.5 MiB |

## Native engine checks

- **Godot 4.8-stable** — Find 96 shortest paths on a grid. Median 0.446 s across 3 runs.
- **Blender 5.3.1** — Render a 224 × 224 image in Cycles on CPU. Median 3.700 s across 3 runs.

## Scope

- Stable releases checked on 26–27 December 2026. Fast Anything is a local working tree, including uncommitted changes. Source IDs record the upstream revisions.
- Selected tasks only. Each scan starts at the project root. Runtime measurements include startup and other jobs running on the PC. A workload scan does not identify a timed source function.
- CPU time is cumulative job CPU time. Memory is the median peak Windows job commit. Process working set is recorded separately. Each sample series was checked for identical output.
- Bun used the entire release checkout. Bevy and Ollama used compiled drivers for bevy_time and the thinking parser. TypeScript used the 7.1.2 compiler with noCheck and noResolve, with syntax checks on emitted modules.
- Blender exported five bundled templates from the installed build after matching Git LFS SHA-256 values. The native render and the Godot routing workload ran separately. Godot XML passed but 280 code samples failed language parity.
- The number of omitted symbolic links is recorded per project. Resource checks and optimization comparisons used separate sessions. Compare times within a paired trial only.

[All samples and release references](v5-projects.json) · [Paired trials](v5-trials.json) · [PR study](v5-pull-requests.json)
