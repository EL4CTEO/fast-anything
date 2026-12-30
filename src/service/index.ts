import { createHash } from 'node:crypto';
import { fileURLToPath } from 'node:url';
import { defaultScenario, loadScenario, type Scenario } from './config.js';
import { Client } from './http.js';
import { withServer } from './server.js';

type Latencies = { requests: number; medianMs: number; p95Ms: number };
export type ServiceReport = Latencies & {
  startupMs: number;
  elapsedMs: number;
  warmup: number;
  iterations: number;
  concurrency: number;
  requestsPerSecond: number;
  checksum: string;
  routes: (Latencies & { name: string; method: string; status: number })[];
};

type Options = {
  scenario?: string;
  progress?: (step: string) => void;
  signal?: AbortSignal;
  supervised?: boolean;
};

function summarize(samples: number[]): Latencies {
  samples.sort((a, b) => a - b);
  const n = samples.length;
  return {
    requests: n,
    medianMs: (samples[Math.floor((n - 1) / 2)]! + samples[Math.floor(n / 2)]!) / 2,
    p95Ms: samples[Math.ceil(n * 0.95) - 1]!,
  };
}

async function exercise(
  client: Client,
  config: Scenario,
  signal: AbortSignal,
  startupMs: number,
  progress: Options['progress'],
): Promise<ServiceReport> {
  const { concurrency, warmup, iterations, requests } = config;
  const samples = requests.map(() => [] as number[]);
  const signatures: string[] = [];
  const failed = new AbortController();
  const stop = AbortSignal.any([signal, failed.signal]);

  // A lane always completes one ordered scenario before claiming the next iteration.
  async function phase(rounds: number, measuring: boolean) {
    let next = 0;
    async function lane() {
      while (next < rounds && !stop.aborted) {
        const round = ++next;
        for (const [i, route] of requests.entries()) {
          stop.throwIfAborted();
          try {
            const { latency, signature } = await client.measure(i, stop);
            signatures[i] ??= signature;
            if (signatures[i] !== signature) throw new Error('response changed between iterations');
            if (measuring) samples[i]!.push(latency);
          } catch (e) {
            const label = (measuring ? 'Iteration ' : 'Warmup ') + round + ' · ' + route.name;
            failed.abort(new Error(label + ' · ' + (e instanceof Error ? e.message : 'request failed')));
            return;
          }
        }
      }
    }
    await Promise.all(Array.from({ length: Math.min(concurrency, rounds) }, lane));
    stop.throwIfAborted();
  }

  if (warmup) {
    progress?.('Warming up the local service');
    await phase(warmup, false);
  }
  progress?.('Measuring ' + iterations * requests.length + ' local requests');
  const start = performance.now();
  await phase(iterations, true);
  const elapsedMs = performance.now() - start;
  const totals = summarize(samples.flat());

  // Include the complete workload definition. Reducing the request count or weakening
  // a check in a candidate must change stdout even if the remaining responses match.
  const checksum = createHash('sha256')
    .update('fast-anything/service-v1\n')
    .update(JSON.stringify(config))
    .update(JSON.stringify(signatures))
    .digest('hex');
  return {
    ...totals,
    startupMs,
    elapsedMs,
    warmup,
    iterations,
    concurrency,
    requestsPerSecond: (totals.requests * 1000) / elapsedMs,
    checksum,
    routes: requests.map(({ name, method, expect }, i) => ({
      name,
      method,
      status: expect.status,
      ...summarize(samples[i]!),
    })),
  };
}

export async function runService(root: string, options: Options = {}): Promise<ServiceReport> {
  if (options.signal?.aborted) throw new Error('Operation cancelled.');
  const config = loadScenario(root, options.scenario);
  options.progress?.('Starting the local service');
  const started = performance.now();
  return withServer(root, config, options.signal, !!options.supervised, async (port, signal) => {
    const client = new Client(port, config);
    try {
      await client.ready(signal);
      return await exercise(client, config, signal, performance.now() - started, options.progress);
    } finally {
      client.agent.destroy();
    }
  });
}

// Use an absolute driver path, but load both the project and the scenario from the
// verifier's active checkout. The native worker owns the entire process tree.
export function serviceDriver(scenario = defaultScenario): string[] {
  return [
    process.execPath,
    fileURLToPath(new URL('./driver.js', import.meta.url)),
    scenario,
    '--supervised',
  ];
}

export function renderService(report: ServiceReport, details = false): string {
  const timings = (r: Latencies) =>
    'median ' + r.medianMs.toFixed(2) + ' ms · p95 ' + r.p95Ms.toFixed(2) + ' ms';
  return [
    'Local service · ' +
      report.requests +
      ' checked requests · ' +
      report.requestsPerSecond.toFixed(1) +
      ' req/s',
    timings(report) + ' · ' + report.concurrency + ' concurrent',
    'Ready in ' +
      report.startupMs.toFixed(0) +
      ' ms · ' +
      report.warmup +
      ' warmup iterations · ' +
      report.iterations +
      ' measured',
    ...report.routes.map(
      (r) => '  ' + r.method + ' ' + r.name + ' · HTTP ' + r.status + ' · ' + timings(r),
    ),
    ...(details ? ['SHA-256 ' + report.checksum] : []),
  ].join('\n');
}
