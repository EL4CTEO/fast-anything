# V4 performance studies

[Open the interactive study](benchmarks/v4-real.html) · [Raw samples](benchmarks/v4-real.json) · [V3 and V4 scanner measurements](benchmarks/v4-windows-x64.json)

The study is a single offline HTML file. Save it locally and open it in a browser to inspect individual samples and calculate a download estimate. It sends no project data anywhere. The source and project links open external websites when clicked.

## What took less time?

These are particular workloads on public source code. Fast Anything selected and edited a function in Zod automatically. Coding agents wrote the three other changes in disposable copies. V4 checked behavior and timed the four commands. Results apply only to the tested workloads.

| Project and workload | Original | Trial | Speedup | Output and additional checks |
|---|---:|---:|---:|---|
| [VS Code 1.151.0](https://github.com/EL4CTEO/fast-anything/blob/v4.5.0/scripts/qa/feats/vscode/README.md) · score and rank 22,589 real file paths for 68 queries | 1.975 s | 0.844 s | **2.34×** | All 1,536,052 scores or misses, including highlights and order. 41 project tests passed with one existing skip. A separate 271,335-call comparison included Unicode and ties. |
| [NetworkX 3.7](https://github.com/EL4CTEO/fast-anything/blob/v4.5.0/scripts/qa/feats/networkx/README.md) · clustering on the [Stanford AstroPh graph](https://snap.stanford.edu/data/ca-AstroPh.html) | 4.384 s | 1.856 s | **2.36×** | Identical output file and stdout for 18,772 authors. 63 tests per version and a separate check on 33,986 small graphs. |
| [Pygments 2.21.0](https://github.com/EL4CTEO/fast-anything/blob/v4.5.0/scripts/qa/feats/pygments/README.md) · produce HTML for the Lodash test file | 1.385 s | 0.910 s | **1.52×** | All 5,961,146 output bytes matched. 237 tests per version and 11 separate output comparisons. |
| [Zod 4.1.12](https://github.com/EL4CTEO/fast-anything/blob/v4.5.0/scripts/qa/feats/zod/README.md) · construct 128 numeric enum schemas and validate 1,024 inputs | 0.895 s | 0.657 s | **1.36×** | Built-in edit. All 766 selected Zod tests passed per version. Replay caught three planted errors. 49,184 additional validation results matched. |

Each row uses three interleaved series of 11 whole-command runs. The control is an unchanged copy. Speedup divides the original median by the trial median. The page shows each run, the control, 95% resampling intervals, CPU time, peak memory and the tested scope. The additional exact calculation enumerates the probability of each possible resampled median. It still describes the same observations. It gives no independence from machine load, dataset selection or trial selection.

The first automatic VS Code edit achieved about 1.06×. The larger gain required changing the scoring algorithm. In NetworkX, an earlier change used about 21% more memory and failed the configured limit. A second graph gave little gain. The page includes earlier trials and an inconclusive result. Behavior checks cover only exercised inputs, outputs and settings.

## What used less memory?

These are separate experiments with memory as the objective. Their inputs and edits differ from the speed studies above. A coding agent edited NetworkX. V4 produced the VS Code edit automatically.

| Workload and counter | Original | Trial | Reduction | Evidence |
|---|---:|---:|---:|---|
| [NetworkX graph export](../scripts/qa/feats/ram/README.md) · Python peak working set | 191.02 MiB | 82.49 MiB | 56.8% | [Native counter](../scripts/qa/feats/ram/replication.json) with 11 runs per group. Independent in-process readings agreed within 1%. All 9,039,738 output bytes matched. |
| Same export · Windows job commitment | 533.95 MiB | 73.93 MiB | 86.2% | Same 33 observations. The new path also avoids importing NumPy. The [first run](../scripts/qa/feats/ram/evidence.json) found 86.1% less committed memory. |
| [VS Code line counter](../scripts/qa/feats/count-lines/README.md) · Node peak working set | 91.01 MiB | 71.18 MiB | 21.8% | [Automatic selection](../scripts/qa/feats/count-lines/automatic.json) with 11 runs per group. The helper counted 300,254 lines in two unchanged files. Both counts matched and replay caught all three planted errors. |
| Same line counter · Windows job commitment | 49.49 MiB | 29.07 MiB | 41.3% | Same 33 observations. [Earlier replication](../scripts/qa/feats/count-lines/replication.json) with an explicit target found 41.2% less committed memory. |

The [Windows counters](process-costs.md) answer different questions. The working set measures physical RAM for a single process. Job commitment covers the command and its children. The VS Code experiment measures a single helper outside the editor. The NetworkX edit handles a narrow class of plain graphs and uses the original writer for unsupported cases.

## Memory, graphics and transfer

- [debug.js](https://github.com/EL4CTEO/fast-anything/blob/v4.5.0/scripts/qa/feats/leak/README.md) reproduces a historical retention bug and its upstream fix. V4 flagged growth before the fix and a stable trend after it. A separate retention check saw 500 of 500 weak references survive before the fix and zero after. The project authors wrote the fix.
- [Blender Classroom](https://github.com/EL4CTEO/fast-anything/blob/v4.5.0/scripts/qa/feats/blender/README.md) shows a rejection. A single blue value differed by one in the second decoded frame. There is no verified rendering speedup. GPU diagnostics exclude child processes in this run.
- [Monaco Editor](https://github.com/EL4CTEO/fast-anything/blob/v4.5.0/scripts/qa/feats/monaco/README.md) uses all 141 files of the minified distribution. V4 staged 127 verified Brotli files, left one on gzip and counted 13 at full size. The complete transfer dropped from 4,085,738 bytes with on-demand gzip to 3,603,075 bytes, **11.8% less**. Serving both originals and staged copies uses 21,417,752 logical bytes. A browser may request only a subset. Installed size is unchanged.

## How long does Fast Anything itself take?

The controlled Windows comparison used one pinned checkout of each of 12 repositories. For every project and scan mode it ran V3, V4 with an empty source index, and V4 with index reuse, three times each. All 216 runs matched expected workload output, identified a named function in a tracked file and produced a native plan targeting a tracked file. This tests scanning and planning. No patch was timed or applied by this comparison.

| Scan | V4 first scan | V4 repeat |
|---|---:|---:|
| Full | 12.0% less time | 13.2% less time |
| Quick | 13.8% less time | 13.1% less time |

These are medians of the 12 per-project percentage changes. Per-project times are medians of three complete CLI launches. V4 had a smaller median in all 12 projects in this run. Some differences are small. For VS Code the full first scan took 35.283 s against 35.405 s for V3. A difference of 0.3% is too small to treat as a reliable win.

The index starts cold before each warm run. OS caches remain active. The [earlier run under load](benchmarks/v4-initial-windows-x64.json) showed smaller, mixed gains. Keep it separate. The [measurement procedure](https://github.com/EL4CTEO/fast-anything/blob/v4.5.0/scripts/qa/corpus/README-v4.md) explains the ordering, build fingerprints and how to repeat the comparison. Both datasets refer to specific preview builds. Later UI and verification changes have their own tests.

## Recheck the evidence

On a built checkout, run these checks without fetching external projects.

```sh
npm run evidence:verify
node scripts/qa/corpus/summary-v4.mjs docs/benchmarks/v4-windows-x64.json
node --test tests/v4-benchmark-evidence.test.mjs tests/v4-calibration.test.mjs
```

Use the project links above to rerun an experiment with its original sources and data. Recorded on Windows x64, Intel Core i5-10500, 16 GiB RAM, RTX 3050, Node 26.15.0 and Python 3.15.3. All results are local observations. No project endorsement is implied.
