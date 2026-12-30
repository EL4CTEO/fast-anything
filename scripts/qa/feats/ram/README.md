# NetworkX 3.7 · Exporting a research collaboration graph

An agent edited one file in a private copy of [NetworkX 3.7](https://github.com/networkx/networkx/tree/49ca2290b80c1389eb4d8d8e49dcba73f8fec016). Fast Anything V4 checked the complete command and judged the memory savings. This is a custom edit, with no automatic rewrite or upstream submission.

The task converts the [Stanford SNAP AstroPh collaboration archive](https://snap.stanford.edu/data/ca-AstroPh.html) into a file another graph tool can open. It includes Python startup, decompression, parsing, constructing the graph, writing the GraphML document and hashing it. Both versions use `nx.write_graphml_xml`, NetworkX’s standard-library XML writer. NetworkX can route `nx.write_graphml` to an existing incremental lxml writer when lxml is installed. This comparison covers the explicit standard-library API only.

## Repeat with the native RAM counter

The [repeat study](./replication.json) used the same worker as the [automatic VS Code study](../count-lines/automatic.json). The graph, original source, patch, export workload and output hashes match the earlier study. This worker records the peak working set of the direct Python process alongside job commitment.

| Median over 11 runs per group |   Original |    Edited | Reduction |
| ----------------------------- | ---------: | --------: | --------: |
| Peak RAM of Python            | 191.02 MiB | 82.49 MiB |     56.8% |
| Peak Windows job commitment   | 533.95 MiB | 73.93 MiB |     86.2% |
| Elapsed time                  |    2.499 s |   1.810 s |     27.6% |

Three additional in-process measurements on each side found 191.41 and 82.65 MiB respectively. Both medians agree with the worker within 1%. Without site packages, the separate control still found 54.6% lower physical memory use. The repeated checks confirmed identical files, matching graph structure and the same test and differential results.

## Earlier measurements

**Peak working set dropped 56.7%, from 191.24 MiB to 82.75 MiB**, in three fresh-process observations per version. V4 independently verified an **86.1% reduction in peak Windows job commitment** across 33 interleaved runs. Elapsed time improved from 2.540 s to 1.818 s.

| Measurement                                     | Original median | Edited median | Reduction |
| ----------------------------------------------- | --------------: | ------------: | --------: |
| Python peak working set, normal startup         |      191.24 MiB |     82.75 MiB |     56.7% |
| Python peak working set, site packages disabled |      181.57 MiB |     82.52 MiB |     54.6% |
| V4 peak job commitment, normal startup          |      533.86 MiB |     73.97 MiB |     86.1% |
| V4 whole-command elapsed time                   |         2.540 s |       1.818 s |     28.4% |

V4 alternated 11 original, 11 edited and 11 repeated original runs with `--goal memory`, a 3% minimum saving and a 5% slowdown allowance. The 95% interval for original over edited commitment was 7.204–7.230×, with 0.5% control noise. Elapsed speedup was 1.397×, with an interval of 1.371–1.458× and 6.1% control noise. The elapsed lower bound clears that noise. The verdict was `keep`.

The direct measurements use [working_set.py](https://github.com/EL4CTEO/fast-anything/blob/v4.5.0/scripts/qa/feats/ram/working_set.py) outside V4. After the same export, each Python process queries its own `PeakWorkingSetSize` and `PeakPagefileUsage` through `K32GetProcessMemoryInfo`. Each mode runs in the order original, edited, edited, original, original, edited. These six readings per mode are descriptive, with no confidence interval. Every run prints the same file digest.

The large difference between commitment and working set matters here. Normal startup makes NumPy 2.5.4 available to both versions. The original exporter imports it and the edited branch does not. In a separate `python -S` control that excludes host site packages on both sides, the peak working set still falls 54.6%. This control also excludes other site-package initialization, so it cannot isolate NumPy’s cost exactly. A process that already loaded NumPy should expect less benefit from avoiding the import.

Windows job commitment is the maximum concurrent committed virtual memory across the command’s job. A working set measures pages resident in physical memory for one process and can include shared pages. These are separate counters. The [saved evidence](evidence.json) contains the raw measurements in bytes and seconds.

### What changed

The ordinary writer constructs a document tree containing an XML element for each node and edge. It also registers NumPy data types even when the graph has no data keys. The candidate checks for data before writing, escapes and caches each node label once, and writes nodes and edges in iteration order through a buffered text stream. This avoids keeping an XML object per edge. A plain graph needs no data type registry.

The extra validation pass costs time and the label cache grows with node count. A data attribute on the last edge still sends the whole graph to the original writer, paying an extra scan. The new branch covers nonempty simple graphs and digraphs with integer or string identifiers, no graph, node or edge data, UTF-8 output and buffered binary streams. Other encodings, views, subclasses, multigraphs and attributed graphs retain the existing writer. As with other streaming exporters, callers should keep the graph stable during the write.

### Correctness

- V4 compared exact stdout and one declared output file for the complete workload. This mode does not replay individual calls or inventory external side effects.
- Two fresh, separate source copies passed 64 upstream GraphML tests and doctests each. One upstream doctest marked `+SKIP` was skipped on both sides.
- The independent checker compared 3,110 documents per side with the unchanged tree writer. It covers every four-node undirected graph and three-node directed graph including loops, both pretty-print modes, empty and singleton graphs, escaped and Unicode identifiers, and several fallback cases.
- Both copies emitted byte-identical AstroPh files for 18,772 authors and 198,110 edges. The 9,039,738 bytes have SHA-256 `8237c3d536667975fde848b112a94bfabeaae0d038466813e0869b08e4259f35`. The [GrQc network](https://snap.stanford.edu/data/ca-GrQc.html) provided an additional correctness check with 5,242 nodes and 14,496 edges. Both copies produced the same 734,569 bytes. The checker read both documents back and compared every adjacency with the source graph.

## Reproduce

Use the built V4 repository, Git, Node and a Python environment with NumPy installed in its site-packages. The study host used Python 3.15.3 and NumPy 2.5.4. The following commands assume a fresh checkout. Skip existing inputs when reusing the [NetworkX clustering study](https://github.com/EL4CTEO/fast-anything/blob/v4.5.0/scripts/qa/feats/networkx/README.md).

```sh
git clone --branch networkx-3.7 --depth 1 https://github.com/networkx/networkx.git target/feats/r/networkx
python -m pip install --target target/feats/pylibs pytest==9.2.0 hypothesis==6.177.0
python -m pip install --no-deps --target target/feats/nx-metadata networkx==3.7
python -m pip install --no-deps --target target/astra-ram/python-deps lxml==6.2.1
curl --create-dirs -fL https://snap.stanford.edu/data/ca-AstroPh.txt.gz -o target/feats/data/ca-AstroPh.txt.gz
curl --create-dirs -fL https://snap.stanford.edu/data/ca-GrQc.txt.gz -o target/feats/data/ca-GrQc.txt.gz
node scripts/qa/feats/ram/reproduce.mjs
```

The runner verifies the commit and both archive hashes, scans a new copy, and edits only the workspace V4 returned. lxml is present to enable the upstream tests. The workload calls the standard-library writer directly. Keep NumPy out of the three `--target` directories so the separate `-S` control can exclude it. A quiet machine helps reduce variation.

The printed study directory under `target/astra-ram` contains raw logs, independent checks and a sanitized `evidence.json`. To separate preparation from timing, use `--prepare-only` and then `--resume <study-directory>`. The runner checks the source, candidate and workload identities again before verification. A result other than `keep` exits with status 3. The script runs V4’s independent recount on the original JSON before selecting fields for publication.
