# Watch a service's current memory use

Run the [example service](../examples/v4-service) from the repository root with Fast Anything.

```sh
fast leaks --cwd examples/v4-service --scenario fast-service.json --resident
```

Fast Anything samples one service process between batches of requests. Node and Python services normally use their runtime probes. Add `--resident` to select process counters instead. Other service runtimes use process counters automatically. This option applies only to service scenarios.

Set `start` to launch the program that actually handles HTTP requests, such as `["java", "-jar", "app.jar"]`, `["dotnet", "Server.dll"]` or `["./server"]`. Build the server first and make it available in the private checkout. Common launchers such as `npm start`, `go run` and `cargo run` are rejected. Disable hot reload and worker pools. Custom wrappers, virtual environment launchers and programs that fork can hide growth because the check follows only the initial PID. Use a single process that listens on `HOST` and `PORT`.

Python checks look for packages in the snapshot's `src/` directory and project root before fallback paths from installed packages or `PYTHONPATH`. For example, `src/pkg/api.py` can import `pkg.store` from the same private checkout. Use trusted code and a test environment. The service can still contact external systems or write to absolute paths.

## What gets measured

Each of two fresh processes runs the configured warmup, one baseline batch and ten measured batches. A batch repeats the request list `iterations` times. The probe waits for responses to finish before each reading. Background tasks can still be active. A failed expectation or a change to the response body, status or compared headers stops the check, including differences between fresh processes.

| Platform | Counter | Interpretation |
| --- | --- | --- |
| Windows | `private` | [Current private committed bytes](https://learn.microsoft.com/en-us/windows/win32/api/psapi/ns-psapi-process_memory_counters_ex) for the process, including pages that may be outside physical RAM. |
| Linux | `rss` | [Current resident set](https://docs.kernel.org/filesystems/proc.html) from `VmRSS`, converted from KiB to bytes. The kernel can approximate this figure. |
| macOS | `rss` | Current resident bytes from the [process resource record](https://github.com/apple-oss-distributions/xnu/blob/main/bsd/sys/resource.h). |

The worker retains a Windows process handle or an open Linux procfs file. On macOS it checks the start time in each reading. If the process exits, access is denied or a counter is unavailable, the measurement stops. It never substitutes zero or follows a replacement service.

## Reading the result

The JSON report gives `runtime: "resident"`, the platform's `counter`, `thresholdBytes` and eleven readings in each pass. Each checkpoint's `bytes` is the current counter value. Its `rss` is null for Windows private memory. Allocation sites are unavailable.

Both runs must show a consistent rise through the final batches. The minimum rise per run is 1 MiB for process counters and 128 KiB for managed probes. Divide the threshold by ten times the number of requests or calls per batch to estimate the smallest detectable growth per operation. With ten requests per batch, the process threshold is about 10.2 KiB per request. A default function check with one input and five calls per batch needs about 2.6 KiB per call. Smaller changes can produce `stable`. Increase `iterations` to investigate gradual growth. Process checks stop if a reading exceeds the baseline by more than 256 MiB. This check cannot limit sudden allocations between readings.

**Interpret growth as a reason to investigate.** Caches, allocator behavior, shared pages and delayed garbage collection can affect these counters. The sampler reads OS accounting data only. It cannot identify retained objects, force garbage collection or establish that a leak exists. Compare repeated runs of the same workload using the same platform and counter. For runtime-specific detail, see the [Node](leaks-node.md) and [Python](leaks-python.md) probes.
