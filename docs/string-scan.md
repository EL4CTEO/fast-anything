# Faster subsequence searches

A search for `abc` in `a…b…c` often compares a long run of nonmatching characters. The JavaScript and TypeScript `string-scan` rule recognizes a loop with two positions. One advances on every pass and the other only when the two indexed characters match. After a mismatch, a JavaScript string search can jump directly to the next possible match.

The rule inserts `indexOf` for forward scans and `lastIndexOf` for reverse scans. It keeps the original match block, including optional position writes. It requires unit steps, strict equality, local inputs and no extra work on misses. Runtime checks retain the original loop for non-string receivers, fractional positions and partial search windows. This optimization assumes standard JavaScript string methods and `Number.isInteger`. It compares UTF-16 code units, including individual surrogate halves.

## Reproduce the VS Code study

Run the following command from a built checkout on a quiet machine. It downloads the pinned VS Code 1.99.3 revision if absent and executes its code. Use a dedicated lab directory for trusted sources.

```sh
node scripts/qa/corpus/string-scan.mjs --lab target/qa/repositories --runs 11
```

The [study script](https://github.com/EL4CTEO/fast-anything/blob/v4.5.0/scripts/qa/corpus/string-scan.mjs) verifies commit `17baf841131aa23349f217ca7c570c76ee87b957`, copies the tracked common modules into a fresh project and uses a separate session store. A quick scan must attribute time to `isPatternInWord` in `src/vs/base/common/filters.ts` before the CLI tries the built-in rewrite. The source checkout stays unchanged.

Each timed command runs 16 search terms against 4,367 TypeScript paths for 30 passes. That gives 2,096,160 calls to the exported helper. The reported duration includes process startup and loading the source with `tsx`. It measures this focused workload only. It cannot predict editor latency or the speed of the full fuzzy scorer.

The verifier compares exact stdout and replays calls. Separate checks compare the original and candidate to a simple reference implementation and exercise the complete `fuzzyScore` function over the corpus. Both scorers must produce 34,476 matches and checksum `3373943974`, which also checks the position data consumed by the scorer.

The printed directory contains `result.json` with timings, control samples, replay counts and SHA-256 digests of the source, candidate, patch, driver, checks and input. Each run gets a fresh directory. Use `--runs` from 3 to 21 to choose the initial number of commands per group.

## Windows trial

A local run of Fast Anything 4.0.0-alpha.1 on Windows x64 used Node 26.15.0, `tsx` 4.23.16 and an Intel Core i5-10500. Eleven measurements per group gave the following result for the focused command.

| Original median | Candidate median | Speed ratio (95% interval) | Control noise | Peak memory ratio |
|---:|---:|---:|---:|---:|
| 600.934 ms | 433.747 ms | 1.39× (1.37–1.42×) | 1.92% | 1.006× |

The verifier kept the candidate. Elapsed time dropped by **27.8%**. The checks passed and stdout matched exactly. Replay used 24 recorded calls, including five held out, and eight generated inputs. The replay cases caught one of three planted mutations, so they provide limited coverage on their own. The separate scorer check exercises how the rest of the algorithm uses recorded match positions.
