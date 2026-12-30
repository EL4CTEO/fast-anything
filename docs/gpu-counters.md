# Interpreting GPU and memory comparisons

Use the GPU executable directly for `resources`, `--goal gpu` and `--goal vram`. Keep the input, device and output checks the same for each run. A launcher that delegates work to a child process can leave its own GPU counters almost unchanged.

## What the counters cover

If a command starts other processes, `resources.directGpu` may still show samples from the process Fast Anything launched. The field includes the observed process counts and a `direct-process-only` scope. These diagnostics exclude children. They cannot establish a saving, satisfy a limit or substitute for absent entries in `resources.metrics`. A missing measurement is unknown. macOS currently has no GPU counter in this workflow.

- `gpu` measures sampled engine time in milliseconds. Concurrent engines can overlap, so their accumulated time can exceed elapsed time.
- `vram` measures the highest observed dedicated video memory in bytes. Shared system memory is outside this measurement.
- Windows reads per-process WDDM counters using a handle tied to the launched process. Linux reads DRM client records through a pinned process directory. Client counters present at the Linux launch snapshot can include earlier work and start at their observed value. A client first seen later contributes its first reported burst. Duplicate descriptors for a client count once.

The process monitor requests a reading every 5 ms while graphics measurement is active and tries once more at exit. Actual gaps depend on scheduling and the driver. Ordinary workloads keep the existing 50 ms supervision interval. Some drivers release their counters during shutdown.

## When a comparison is usable

Every run in the reference, candidate and repeated reference groups must provide a usable reading. If the runner observes a child process, the graphics comparison is unavailable. On Windows the job must report exactly one process. Linux combines periodic checks with [child accounting at exit](process-costs.md#linux-and-other-unix-systems). Unwaited workers and processes with no visible counters can still escape detection.

**Engine time** requires at least three observed advances per run and a median of at least 5 ms in each group. Repeated reads of an idle context cannot satisfy the advance count. The runner tracks the longest observed gap between polls and the time since the last readable engine counters. It reserves twice the larger interval, with a minimum reserve of 10 ms, when checking savings. The GPU comparison bounds also include this margin so a Git guard can return an inconclusive verdict on a close result.

**Video memory** requires three positive readings within 10% of each run's observed peak. One isolated high reading alongside many small allocations cannot establish a saving. The [CUDA example](../examples/v4-gpu) exercises the same allocation pattern repeatedly and validates each result before printing a checksum.

Sampling can miss a short-lived allocation, a complete client lifetime or parallel work during shutdown. The timing margin is a conservative heuristic. Interpret a successful comparison as evidence about repeated sampled activity. For an exact account of a final dispatch or a brief high-water mark, use a device profiler with event tracing.

## Process memory across children

The `memory` objective measures a different resource. On Windows the peak covers committed memory across the entire process job. On Unix `wait4` provides the largest individual resident peak among the leader and descendants it waited for. Simultaneous allocations in separate processes can exceed that reading. When child processes are observed on Unix, the worker withholds memory savings and the memory comparison ratio. A speed trial still checks the configured growth limit against the largest individual peak. That check cannot establish a limit on aggregate resident memory.
