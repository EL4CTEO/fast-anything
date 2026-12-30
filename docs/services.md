# Measure a local HTTP service

Use `service` when the work you care about happens after a server starts listening. Fast Anything launches a fresh process, waits for a successful health check, runs a sequence of HTTP requests and stops the server. It reports client-side median latency, p95 and throughput. Use the same scenario with `scan` and `verify` to test a code change in private copies.

## Try the order reports API

From a built checkout, run either command.

```sh
node dist/cli.js service --cwd examples/v4-service
node dist/cli.js service --cwd examples/v4-service --json
```

The [example server](../examples/v4-service/server.mjs) creates an in-memory SQLite database with 80,000 synthetic orders on each start. The [scenario](../examples/v4-service/fast-service.json) checks recent orders, a summary for 24 customer IDs, an empty history and a validation error. Two warmup iterations precede 12 measured iterations, giving 48 measured responses.

Look at the row for `account-summary`. The [data layer](../examples/v4-service/orders.mjs) calculates paid totals separately for each input ID. Without an index each query scans the table. The [example patch](../examples/v4-service/index.patch) adds an index on customer, day and order ID. The cost of building the index counts toward verification time.

## Try the automatic index

```sh
node dist/cli.js go --cwd examples/v4-service --scenario fast-service.json --native --focus orders.mjs --runs 11
node dist/cli.js diff --cwd examples/v4-service
```

With a scenario selected, Fast Anything can try a single-column index for repeated parameterized SQLite reads. It parses the source without opening a database. This built-in change recognizes a named ESM import of `DatabaseSync` from `node:sqlite`, a literal `:memory:` constructor, static setup and seeding of one table, and prepared reads sharing one unindexed equality key. File-backed databases, dynamic SQL, SQL comments, templates, escaping database handles, existing indexes and ambiguous queries fall outside its scope.

The suggested key comes from the source. The tool has no individual query timings. It inserts one index after seeding in a private checkout, runs the checks and measures the complete command. A successful patch remains in the session for review until you choose `apply`. The next section tests a separate hand-written composite index.

## Test the composite index in a private checkout

Run these commands in PowerShell from the built repository root. The patch changes only the prepared copy.

```powershell
$project = "examples/v4-service"
$scan = node dist/cli.js scan --cwd $project --scenario fast-service.json --json | ConvertFrom-Json
$trial = node dist/cli.js prepare --cwd $project --session $scan.session --native --focus orders.mjs --json | ConvertFrom-Json
git -C $trial.workspace apply --check index.patch
git -C $trial.workspace apply index.patch
node dist/cli.js service --cwd $trial.workspace
node dist/cli.js verify --cwd $project --session $scan.session --attempt $trial.attempt.id --runs 11
node dist/cli.js diff --cwd $project --session $scan.session --attempt $trial.attempt.id
```

`scan --scenario` selects whole-workload verification. The driver prints a single SHA-256 line that covers the scenario and observations. A changed response or a weakened scenario changes the line. Failed requests, mismatched evidence or failed project checks prevent a timing win. The example's [additional checks](../examples/v4-service/check.mjs) exercise totals for more accounts and day ranges.

## Windows verification results

On Windows x64 with Node 26.14.0, both edits passed the project checks and produced identical stdout. The built-in index changed only `orders.mjs` and reduced full-command time by **57.8%**. The first composite-index result was inconclusive because the control varied too much. An 11-run repeat of that edit cleared the timing threshold.

| Index | Runs per group | Original median | With index | Speed ratio (95% interval) | Control noise | Verdict |
|---|---:|---:|---:|---:|---:|---|
| Built-in | 11 | 1.323 s | 0.559 s | 2.37× (2.29–2.39×) | 5.51% | Keep |
| Composite | 5 | 1.363 s | 0.577 s | 2.36× (1.27–4.15×) | 68.84% | Inconclusive |
| Composite | 11 | 1.303 s | 0.540 s | 2.41× (2.29–2.53×) | 5.77% | Keep |

Each group measures the full command, including driver and server startup, database preparation, readiness, warmup, measured requests and shutdown. The three groups are the original, a second original for noise estimation and the candidate. A single `service` run measures a different interval and cannot certify a patch.

## Configure your own project

Create `fast-service.json` in your project root. With an installed CLI, run `fast service`. To keep multiple scenarios, use a project-relative path such as `fast service --scenario checks/catalog.json`. Set `--cwd` to the project root if needed. The server runs there even when the scenario is in a subdirectory.

```json
{
  "start": ["node", "server.mjs"],
  "ready": "/health",
  "warmup": 2,
  "iterations": 30,
  "concurrency": 3,
  "requests": [
    {
      "name": "list",
      "path": "/catalog?limit=1",
      "expect": { "status": 200, "json": [{ "sku": "demo" }] }
    },
    {
      "name": "quote",
      "method": "POST",
      "path": "/quote",
      "json": { "sku": "demo", "count": 2 },
      "expect": { "status": 200, "json": { "cents": 798 } }
    }
  ]
}
```

`start` is an executable and its arguments, launched directly without a shell. Use a foreground server. The child receives `HOST=127.0.0.1`, a fresh `PORT` and a temporary directory in `FAST_SERVICE_TMP`. Make the server read these settings or use `{host}` and `{port}` in its arguments. For example, an installed Python application could use `["python", "-m", "uvicorn", "app:api", "--host", "{host}", "--port", "{port}"]`. Build any required artifacts before previewing. Use the project's normal build and test configuration for private trials.

The client sends plain HTTP/1.1 directly to the allocated IPv4 loopback port. Specify request and readiness paths starting with one slash. Percent-encode spaces and non-ASCII characters. Absolute URLs, host overrides, fragments and proxy or framing headers are rejected. The client never follows redirects. A readiness GET must finish with a 2xx status. The client retries connection failures and unsuccessful statuses until the readiness deadline.

### Request checks

- Give each request a unique public `name` of up to 48 characters. Begin with a letter or digit and use letters, digits, dots, underscores or hyphens.
- `method` defaults to `GET`. Other supported methods are `HEAD`, `POST`, `PUT`, `PATCH`, `DELETE` and `OPTIONS`.
- Supply optional string `headers` and one body, either `json` or UTF-8 `text`. GET and HEAD take no body. JSON sets the content type to `application/json` by default.
- `expect.status` defaults to 200. Set `expect.headers` for exact values by case-insensitive header name. `expect.json` compares the entire parsed value, including array order. `expect.text` compares the complete UTF-8 bytes. For a large fixture, `expect.sha256` accepts a lowercase hexadecimal SHA-256 digest of the body.
- Every repetition, including warmup, must return the same status, raw body bytes, content type, content encoding and redirect location for that request. A timestamp or generated ID in a response will fail this check. Seed predictable test data and fix the clock in the application if needed. The first failure ends the run without a partial score.

Verification also hashes semantic response headers such as cache policy, ETag, content disposition, cookies, CORS and security headers. A dynamic cookie can make a scenario nonrepeatable. Transport metadata such as Date and Keep-Alive is excluded. Pick deterministic fixtures and use stable response values.

The automatic SQLite trial requires any declared primary key to use the exact SQLite `INTEGER PRIMARY KEY` rowid form. Other primary keys may have an implicit index and a different traversal order. Use an application-specific trial for those layouts.

### Limits

Use one to 32 requests in a UTF-8 JSON file of at most 512 KiB. The total including warmup is capped at 10,000 scenario requests. All numeric options are integers.

| Option | Default | Range | Meaning |
|---|---:|---:|---|
| `warmup` | 2 | 0–100 | Unmeasured iterations |
| `iterations` | 10 | 1–1,000 | Measured iterations across all clients |
| `concurrency` | 1 | 1–16 | Concurrent iterations, at most `iterations` |
| `readyTimeoutMs` | 10,000 | 100–60,000 | Deadline for a successful GET on `ready`, which defaults to `/health` |
| `requestTimeoutMs` | 5,000 | 10–60,000 | Per-request deadline through the last body byte |
| `timeoutMs` | 60,000 | 100–120,000 | Overall deadline from launch through the measured phase |
| `maxResponseBytes` | 2,097,152 | 1–8,388,608 | Maximum body size per response, including readiness |

Within each iteration the client awaits each request in array order. Concurrent iterations share the server and can overlap. Use repeatable operations and independent fixtures. The harness does not replay cookies or extract IDs for the next request.

### Read the results

`service --json` returns the measurements under `service`. Each route includes its public label, method, checked status, request count, median and nearest-rank p95. Latency spans sending the request through receiving the body on a client that reuses connections. Overall percentiles pool individual requests. Throughput divides the measured request count by elapsed seconds, including client validation. Startup and warmup are excluded. Small samples can make p95 equal the slowest request.

Use `scan --scenario fast-service.json` and select an application file with `prepare --focus` to compare a patch. For Git comparisons, pass the same `--scenario` option to `guard` or `investigate`. Keep the scenario and its fixtures available and equivalent at every revision. Changing the requested work or its checks changes the evidence even when responses still match.

### Trust and data

Run only trusted code with synthetic, disposable data. A preview executes the configured command in your project with your environment and permissions. Loopback restrictions apply to the HTTP client. The application itself can access files, credentials, databases and networks. Bind it to the supplied host and disable external integrations, background daemons and automatic reloaders.

Server stdout and stderr are discarded. Reports expose request names, methods, status codes, timings and a checksum. Studio keeps a local summary of recent timings and public route labels. The harness keeps paths, headers and request and response bodies out of reports. Private verification copies include project files such as the scenario, so keep secrets out of the scenario and its filenames. A checksum can reveal equality across runs.

On completion, a failed check, cancellation or timeout, the runner closes the client, stops the server and removes its temporary directory. Files the application writes elsewhere remain its responsibility. A forced termination of the runner or a detached daemon can bypass normal cleanup.
