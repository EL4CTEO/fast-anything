import { reach } from '../insights.js';
import { captureBudgetMs } from '../diagnosis.js';
import { scopeId } from '../meta.js';
import { lstatSync, readFileSync, realpathSync, writeFileSync } from 'node:fs';
import { randomBytes } from 'node:crypto';
import { mkdtemp, rm } from 'node:fs/promises';
import { join } from 'node:path';
import { isDeepStrictEqual } from 'node:util';
import { copy } from '../checkout.js';
import { sqlMembership } from '../sql.js';
import type { Attempt, Progress, ReplayCounts, Session, Hot } from '../model.js';
import { symbolId } from '../meta.js';
import { atomic, hash, worker } from '../system.js';
import { git, safe, type Vault } from '../workspace.js';
import {
  adapter,
  configured,
  discover,
  fromConfig,
  fromInputs,
  measuredTarget,
  source,
  type Site,
} from './catalog.js';
import {
  answers,
  compare,
  encode,
  records,
  suite,
  verifyBaseline,
  type RecordRow,
  type Suite,
} from './evidence.js';
import type { ProbeMode } from './types.js';

export type Project = { vault: Vault; session: Session; progress: Progress; signal?: AbortSignal };
const root = ({ vault: v, session: s }: Project) => v.dir(s.id);
const recorded = 'call-inputs.jsonl';

function read(path: string, max: number) {
  const stat = lstatSync(path);
  if (!stat.isFile() || stat.nlink !== 1 || stat.size < 1 || stat.size > max)
    throw new Error('Invalid call evidence file.');
  return new TextDecoder('utf-8', { fatal: true }).decode(readFileSync(path));
}

// Re-parse the edited source. The chosen overload must still be unique and
// have the exact same public signature. Source lines can move after an edit.
async function inject(tree: string, site: Site, mode: ProbeMode, payload?: string) {
  if (site.driver) return;
  const { file } = site.target;
  const text = source(tree, file);
  const a = await adapter(site.adapter);
  const [binding, ...rest] = a?.discover(text, file, tree).filter((b) => b.name === site.target.name) ?? [];
  if (
    !a ||
    !binding ||
    rest.length ||
    binding.signature !== site.binding.signature ||
    !isDeepStrictEqual(binding.parameters, site.binding.parameters)
  )
    throw new Error('The selected function signature changed or became ambiguous.');
  if (a.inline && payload && Buffer.byteLength(payload) > 256 * 1024)
    throw new Error('Inline probe input exceeds 256 KiB.');
  const inline = a.inline ? { payload, prefix: 'FA_' + randomBytes(12).toString('hex') + '_' } : undefined;
  const result = a.instrument(text, file, binding, mode, inline, tree);
  if (!result || result === text) throw new Error('The selected function cannot be instrumented.');
  writeFileSync(safe(tree, file), result);
  return { prefix: inline?.prefix, entry: a.entry?.(mode) };
}

async function probe(ctx: Project, site: Site, cases?: Suite, patch?: string, build?: string[]) {
  const { vault: v, session: s, progress, signal } = ctx;
  signal?.throwIfAborted();
  const state = root(ctx);
  // Leave room for nested build artifacts under the Windows linker path limit.
  // The worker validates these names together, including the random suffix.
  const short = process.platform === 'win32';
  const dir = await mkdtemp(join(state, short ? 'p-' : 'probe-'));
  const identity = realpathSync(dir);
  const tree = join(dir, short ? 't' : 'checkout');
  try {
    await copy(v, s, tree, progress, signal);
    signal?.throwIfAborted();
    if (patch) git(tree, ['apply', '--index', '--whitespace=nowarn', '-'], Buffer.from(patch));
    const mode = cases ? 'replay' : 'record';
    if (cases) atomic(join(dir, 'input.jsonl'), cases.payload);
    const injected = await inject(tree, site, mode, cases?.payload);
    const driver = site.driver;
    await worker(
      {
        op: 'calls',
        base: tree,
        state,
        whole: true,
        build,
        argv: s.execution?.argv ?? s.request.argv,
        workload: s.request.workload,
        jsBuild: s.execution?.build,
        jsLinks: s.modules,
        calls: {
          mode,
          driver: driver && (cases ? driver.run : (driver.record ?? driver.run)),
          ...injected,
          transport: driver?.transport ?? 'files',
        },
      },
      progress,
      signal,
    );
    return read(join(dir, 'output.jsonl'), (cases ? 32 : 8) * 1024 * 1024);
  } finally {
    // Never follow a replacement directory created by the target.
    if (lstatSync(dir, { throwIfNoEntry: false })?.isDirectory() && realpathSync(dir) === identity)
      await rm(dir, { recursive: true, force: true, maxRetries: 5, retryDelay: 100 });
  }
}

async function addEvidence(s: Session, site: Site, rows: RecordRow[], base: string) {
  const { target, adapter } = site;
  const scan = s.scan;
  const provided = site.driver?.cases?.length ?? 0;
  const observed = rows.length - provided;
  const distinct = new Set(rows.map((r) => encode(r.args))).size;
  const ns = rows.every((r) => typeof r.ns === 'number') ? rows.reduce((n, r) => n + r.ns!, 0) : 0;
  // Elapsed call time can include child calls. Never label it as self time.
  const measured = measuredTarget(scan.hot, target);
  const h: Hot = measured
    ? { ...measured }
    : {
        symbol: target,
        pure: false,
        known: true,
        share: 0,
        total: ns / 1e9,
        self: 0,
        calls: observed || null,
        distinct: observed ? distinct : null,
        sampled: false,
      };
  if (site.driver && target.file.toLowerCase().endsWith('.sql')) {
    const text = source(base, target.file);
    const change = sqlMembership(text);
    if (change) h.rewrites = [change.rule];
  }
  if (adapter === 'rust' || adapter === 'go') {
    const { collectionRule } = await import('./collection-rules.js');
    const change = collectionRule(source(base, target.file), target);
    if (change) h.rewrites = [change.rule];
  }
  scan.callReplay = {
    target,
    adapter,
    recorded: observed,
    provided,
    distinct,
    ...(ns ? { observedSeconds: ns / 1e9 } : {}),
  };
  if (!measured) scan.symbols++;
  if (!measured && observed) scan.probes++;
  // Workload-only scans used to have one synthetic row per file. Replace
  // that row with the captured declaration without losing the other files.
  if (measured && symbolId(h.symbol) !== symbolId(target)) {
    const previous = symbolId(h.symbol);
    for (const issue of scan.issues) {
      issue.targets = issue.targets.map((t) => (symbolId(t) === previous ? target : t));
      if (issue.id === 'cpu:' + previous) issue.id = 'cpu:' + symbolId(target);
    }
  }
  h.symbol = target;
  scan.hot = [
    h,
    ...scan.hot.filter(
      (item) =>
        item !== measured && !(item.symbol.file === target.file && item.symbol.name === '[workload]'),
    ),
  ];
  const checks =
    adapter === 'command' ? 'stdout for each isolated command' : 'return values and argument mutations';
  scan.notes.unshift(
    (provided ? 'Provided ' + provided : 'Captured ' + observed) +
      ((provided || observed) === 1 ? ' input for ' : ' inputs for ') +
      scopeId(target) +
      '. Verification will also compare ' +
      checks +
      '. No write trace.',
  );
}

export async function collect(ctx: Project, budgetDeadline?: number) {
  const { session: s, progress, signal } = ctx;
  const { scan, request: o } = s;
  if (scan.level === 'replay' || o.whole || o.scenario) return;
  if (o.profileCommand && !o.calls) return;
  // Its probes would never be built into the program.
  if (scan.prebuilt && !o.calls) return;
  const base = join(root(ctx), 'base');
  let sites: Site[];
  try {
    sites = o.inputs
      ? [fromInputs(base, o)]
      : o.calls && configured(base)
        ? [fromConfig(base, o.focus)]
        : await discover(base, scan, o.focus);
  } catch (error) {
    if (o.calls) throw error;
    scan.notes.push('No unique replay target. Use --calls with --focus path::function to require one.');
    return;
  }
  // Recording builds and runs the program again. When making a function twice as fast would not
  // bring the smallest gain that counts, that is not worth it, unless someone chose it.
  if (!o.calls && !o.focus && !o.inputs && (!o.goal || o.goal === 'speed'))
    sites = sites.filter((site) => {
      const h = measuredTarget(scan.hot, site.target);
      return !h || h.sampled === false || !(h.self > 0) || reach(h) >= 2 * (scan.gain ?? 0.03);
    });
  // Budgeted scans can share a deadline with a follow-up trial.
  // Wait for discovery so a missing target is never reported as a budget issue.
  let capture = ctx;
  let timeout: AbortSignal | undefined;
  if (sites.length && budgetDeadline !== undefined && !o.calls && !o.inputs && !o.focus) {
    signal?.throwIfAborted();
    const ms = captureBudgetMs(scan, (budgetDeadline - performance.now()) / 1000);
    if (!ms) {
      scan.notes.unshift('Skipped optional call replay to leave time for whole-command verification.');
      return;
    }
    timeout = AbortSignal.timeout(ms);
    capture = { ...ctx, signal: signal ? AbortSignal.any([signal, timeout]) : timeout };
  }
  let buildIssue: string | undefined;
  for (const site of sites.slice(0, o.calls ? 3 : 1)) {
    signal?.throwIfAborted();
    progress('Recording calls · ' + symbolId(site.target));
    try {
      const data = site.driver?.cases
        ? site.driver.cases.map((args) => encode({ args })).join('\n') + '\n'
        : await probe(capture, site);
      const rows = records(data, site.binding);
      // Recording can succeed on a stateful or context-dependent function
      // which cannot be called independently. Validate the original inputs
      // before advertising replay. Verification repeats this on fresh trees.
      const inputs = suite(site.binding, rows, false);
      const baseline = answers(await probe(capture, site, inputs), inputs, true);
      verifyBaseline(rows, inputs, baseline);
      capture.signal?.throwIfAborted();
      atomic(join(root(ctx), recorded), data);
      s.callDigest = hash(data);
      await addEvidence(s, site, rows, base);
      return;
    } catch (error) {
      signal?.throwIfAborted();
      if (timeout?.aborted) {
        scan.notes.unshift(
          'Optional call replay ran out of time. Verification will use the whole command.',
        );
        return;
      }
      // Only expose fixed worker outcomes. Diagnostics may contain project data.
      if (o.calls && error instanceof Error) {
        if (error.message === 'probe build failed')
          buildIssue ??=
            'An isolated call probe failed to build. Check the build command in a clean checkout.' +
            (process.platform === 'win32' ? ' For long paths, try a shorter FAST_ANYTHING_HOME.' : '');
        if (error.message === 'probe build timed out')
          buildIssue ??= 'An isolated call probe build timed out. Check the build timeout in fast.toml.';
      }
      // Never promote partial or malformed data. Keep command-only coverage
      // unless the user specifically required replay.
    }
  }
  if (o.calls)
    throw new Error(
      sites.length
        ? 'No usable calls recorded. ' +
            (buildIssue ?? 'Check the target, driver, supported values and workload.')
        : o.focus
          ? o.focus +
            ' cannot be replayed on its own: it needs a top-level function with supported parameters. Use --whole to compare the entire command, or configure fast-replay.json.'
          : 'No supported function found. Choose --focus path::function or configure fast-replay.json.',
    );
  if (sites.length)
    scan.notes.push(
      'No usable call samples. Verification will use the complete workload. Use --calls to require function replay.',
    );
}

export async function checkCalls(
  ctx: Project,
  attempt: Attempt,
  patch: string,
): Promise<ReplayCounts | undefined> {
  const { session: s, progress, signal } = ctx;
  const summary = s.scan.callReplay;
  if (!summary) return;
  if (symbolId(attempt.focus) !== symbolId(summary.target)) {
    if (s.request.calls)
      throw new Error(
        'Call replay requires the recorded target. Start a new scan with the intended --focus.',
      );
    return;
  }
  const base = join(root(ctx), 'base');
  const focus = symbolId(summary.target);
  const site = s.request.inputs
    ? fromInputs(base, s.request)
    : ['driver', 'command'].includes(summary.adapter)
      ? fromConfig(base, focus)
      : (await discover(base, s.scan, focus))[0];
  if (!site || site.adapter !== summary.adapter)
    throw new Error('Recorded call target unavailable. Scan again.');
  const data = read(join(root(ctx), recorded), 8 * 1024 * 1024);
  if (hash(data) !== s.callDigest) throw new Error('Recorded call evidence changed. Scan again.');
  const rows = records(data, site.binding);
  const controls = async (cases: Suite) => {
    const result = answers(await probe(ctx, site, cases), cases, true);
    verifyBaseline(rows, cases, result);
    return result;
  };
  let cases = suite(site.binding, rows, site.driver?.generate ?? true);
  let reference,
    skipped = 0;
  progress(
    'Replaying ' +
      cases.inputs.length +
      ' inputs on the original ' +
      (site.adapter === 'command' ? 'command' : 'function'),
  );
  try {
    try {
      reference = await controls(cases);
    } catch (error) {
      signal?.throwIfAborted();
      // A type-valid generated input can still be outside the application's
      // domain. Only the original program may exclude generated cases.
      if (
        !cases.extra ||
        (error instanceof Error &&
          /^(Baseline|(?:probe build|probe execution|command replay) timed out)/.test(error.message))
      )
        throw error;
      skipped = cases.extra;
      progress('Generated cases unavailable. Repeating the original inputs only');
      cases = suite(site.binding, rows, false);
      reference = await controls(cases);
    }
  } catch {
    signal?.throwIfAborted();
    throw new Error(
      'Inconclusive replay. The original function could not reproduce its recorded behavior.',
    );
  }
  progress(
    site.adapter === 'command'
      ? 'Checking candidate output for each command input'
      : 'Checking returns and argument mutations on an isolated candidate',
  );
  let result;
  try {
    result = answers(await probe(ctx, site, cases, patch, attempt.build), cases, false);
  } catch (error) {
    signal?.throwIfAborted();
    if (error instanceof Error && error.message.startsWith('Call replay mismatch')) throw error;
    if (
      error instanceof Error &&
      /^(?:probe build|probe execution|command replay) timed out/.test(error.message)
    )
      throw new Error('Inconclusive replay. Candidate build or execution timed out.');
    throw new Error('Candidate call replay failed. Check the signature, build and results.');
  }
  compare(reference, result, site.adapter === 'command' ? 'stdout' : 'return value');
  return {
    adapter: site.adapter,
    recorded: summary.provided ? 0 : cases.original,
    provided: summary.provided ? cases.original : 0,
    generated: cases.extra,
    witnesses: cases.inputs.length,
    heldOut: 0,
    skipped,
    caught: 0,
    mutants: 0,
  };
}
