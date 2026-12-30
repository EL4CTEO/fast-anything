#!/usr/bin/env node
import { mapMcpActions } from './mcp-routes.js';
import { parseArgs } from 'node:util';
import { resolve } from 'node:path';

import type { Command, Options } from './model.js';
import { commands, inventory, version } from './meta.js';

import { help, helpData } from './help.js';
import { accepts, problem } from './problems.js';
import { demo } from './demo.js';
import { activity, spinner } from './progress.js';
import { limitFlags, limitFlag, limitKeys } from './limits.js';
import { noiseLimits } from './noise-report.js';
import { forProject, fractionFromPercent, printArg } from './commands.js';
const args = process.argv.slice(2);
const split = args.indexOf('--');
const flags = split < 0 ? args : args.slice(0, split);
const argv = split < 0 ? undefined : args.slice(split + 1);
const small = flags.includes('--compact');
const json = small || flags.includes('--json');
const legacyTools = flags.includes('--legacy-tools');
const details = flags.includes('--details');
// The command the person typed, for hints that point at its help. A value that happens to carry a command's name
// does not matter here: the hint only names a help page that exists.
const named = flags.find((a) => [...commands, 'demo', 'mcp', 'pr'].includes(a));
const strings = [
  ...limitFlags,
  'cwd',
  'config',
  'checks',
  'only',
  'plan-hash',
  'patch',
  'script',
  'workspace',
  'session',
  'attempt',
  'lines',
  'edits',
  'profile',
  'workload',
  'mode',
  'target',
  'focus',
  'also',
  'strategy',
  'agent',
  'runs',
  'gain',
  'rounds',
  'limit',
  'test',
  'build',
  'profile-command',
  'inputs',
  'scenario',
  'base',
  'since',
  'head',
  'steps',
  'timeout',
  'max-slowdown',
  'max-growth',
  'budget',
  'goal',
  'objectives',
  'artifact',
  'compare',
  'delivery',
  'baseline-delivery',
  'downloads',
  'price-per-gb',
  'storage-per-gb',
  'months',
  'currency',
  'max-bytes',
  'language',
  'sizes',
];
const booleans = [
  'dry-run',
  'github',
  'markdown',
  'autonomous',
  'confirm',
  'no-memory',
  'legacy-tools',
  'auto',
  'native',
  'port',
  'alloc',
  'quick',
  'deep',
  'bundle',
  'force',
  'whole',
  'resident',
  'calls',
  'no-infer',
  'json',
  'compact',
  'details',
  'help',
  'version',
];
// In PowerShell `--sizes 100,200,400` reaches a script as one value with spaces in it.
const list = (value: unknown) =>
  String(value)
    .trim()
    .split(/\s*,\s*|\s+/);
// node:util words its parser mistakes for programmers. Say them as this tool does: the option, what it takes.
function plain(error: unknown) {
  const code = (error as { code?: string } | undefined)?.code;
  const text = error instanceof Error ? error.message : String(error);
  if (code === 'ERR_PARSE_ARGS_UNKNOWN_OPTION')
    return new Error('Unknown option ' + (/'(-[^']+)'/.exec(text)?.[1] ?? '') + '.');
  const flag = /'--([a-z-]+)/.exec(text)?.[1];
  if (code === 'ERR_PARSE_ARGS_INVALID_OPTION_VALUE' && flag) {
    if (/does not take an argument/.test(text)) return new Error('--' + flag + ' takes no value.');
    return new Error(
      '--' +
        flag +
        ' needs ' +
        (accepts(flag, named) ?? 'a value') +
        ' (a value that starts with - is written --' +
        flag +
        '=VALUE).',
    );
  }
  return error;
}
function parse() {
  const defs: Record<string, { type: 'boolean' | 'string'; short?: string; multiple?: boolean }> = {};
  for (const k of strings) defs[k] = { type: 'string' };
  for (const k of booleans) defs[k] = { type: 'boolean' };
  defs.also!.multiple = true;
  defs.help!.short = 'h';
  defs.version!.short = 'v';
  let parsed;
  try {
    parsed = parseArgs({ args: flags, options: defs, allowPositionals: true, strict: true });
  } catch (error) {
    const said = plain(error) as Error;
    // With its -- gone, the options of the command to measure look like unknown options of fast.
    if (
      process.platform === 'win32' &&
      split < 0 &&
      said.message.startsWith('Unknown option') &&
      parseArgs({ args: flags, options: defs, allowPositionals: true, strict: false }).positionals.length >
        1
    )
      said.message += ' If it belongs to your command, write "--" first: PowerShell drops a bare --.';
    throw said;
  }
  const { values: f, positionals } = parsed;
  if (f.cwd !== undefined && !String(f.cwd).trim()) throw new Error('--cwd needs a folder path.');
  if (f.version) {
    console.log(json ? JSON.stringify({ version }) : version);
    return;
  }
  if (f.help || positionals[0] === 'help') {
    const topic = positionals[0] === 'help' ? positionals[1] : positionals[0];
    console.log(json ? JSON.stringify(helpData(topic)) : help(topic));
    return;
  }
  for (const [key, owner] of Object.entries({ lines: 'context', edits: 'verify' })) {
    if (f[key] === undefined) continue;
    if (positionals[0] !== owner)
      throw new Error('--' + key + ' is only available with fast ' + owner + '.');
    if (key === 'edits' && f.whole) {
      if (!String(f.session ?? '').trim() || f.attempt !== undefined)
        throw new Error('--edits with --whole requires --session without --attempt.');
      continue;
    }
    if (!String(f.session ?? '').trim() || !String(f.attempt ?? '').trim())
      throw new Error('--' + key + ' requires both --session and --attempt.');
  }
  if (positionals[0] === 'pr')
    return { name: 'pr', root: resolve(String(f.cwd ?? '.')), input: {}, config: undefined };
  if (f.patch !== undefined || f.github || f.markdown)
    throw new Error('Use --patch, --github or --markdown with pr.');
  if (positionals[0] === 'demo') {
    if (
      positionals.length > 2 ||
      argv ||
      Object.keys(f).some((k) => !['json', 'compact', 'details'].includes(k))
    )
      throw new Error('demo takes the name of a built-in example, and no --cwd or other project option.');
    return { ...demo(positionals[1]), config: undefined };
  }
  const modes = ['auto', 'native', 'port'].filter((k) => f[k]);
  if (modes.length + Number(!!f.mode) > 1) throw new Error('Pick exactly one mode');
  const input: Record<string, unknown> = {};
  if (argv && !argv.length) throw new Error('Add a program and its arguments after --.');
  for (const key of strings) if (key !== 'cwd' && f[key] !== undefined) input[key] = f[key];
  for (const key of Object.keys(limitKeys) as (keyof typeof limitKeys)[]) {
    const flag = limitFlag(key);
    if (f[flag] !== undefined) {
      input[key] = f[flag];
      delete input[flag];
    }
  }
  if (modes.length) input.mode = modes[0];
  if (f['dry-run']) input.dryRun = true;
  if (f['plan-hash'] !== undefined) {
    input.planHash = f['plan-hash'];
    delete input['plan-hash'];
  }
  if (f['baseline-delivery'] !== undefined) {
    input.baselineDelivery = f['baseline-delivery'];
    delete input['baseline-delivery'];
  }
  if (f.bundle) input.bundle = true;
  if (f.alloc) input.alloc = true;
  if (f.quick) input.quick = true;
  if (f.deep) input.deep = true;
  if (f.autonomous) input.autonomous = true;
  if (f.confirm) input.confirm = true;
  if (f['no-memory']) input.noMemory = true;
  if (f.objectives !== undefined) input.objectives = list(f.objectives);
  if (f.sizes !== undefined) {
    const parts = list(f.sizes);
    if (!parts.every((x) => /^\d+$/.test(x) && Number(x) > 0))
      throw new Error('Use positive whole numbers for --sizes, e.g. 2000,4000,8000.');
    input.sizes = parts.map(Number);
  }
  if (f.whole) input.whole = true;
  if (f.force) input.force = true;
  if (f.resident) input.resident = true;
  if (f.calls) input.calls = true;
  if (f['no-infer']) input.noInfer = true;
  if (f['profile-command']) {
    input.profileCommand = JSON.parse(String(f['profile-command']));
    delete input['profile-command'];
  }
  for (const key of ['runs', 'limit', 'rounds', 'steps', 'timeout']) {
    if (f[key] === undefined) continue;
    if (!/^\d+$/.test(String(f[key])))
      throw new Error('--' + key + ' must be ' + (accepts(key, positionals[0]) ?? 'a whole number') + '.');
    input[key] = Number(f[key]);
  }
  // With noise, --rounds counts timing rounds of three runs. Everywhere else it counts editing
  // rounds (1 to 4), so inside it has a name of its own.
  if (positionals[0] === 'noise' && input.rounds !== undefined) {
    const { minRounds, maxRounds } = noiseLimits;
    if (Number(input.rounds) < minRounds || Number(input.rounds) > maxRounds)
      throw new Error('--rounds must be a whole number from ' + minRounds + ' to ' + maxRounds + '.');
    input.noiseRounds = input.rounds;
    delete input.rounds;
  }
  for (const [key, flag] of Object.entries({
    downloads: 'downloads',
    pricePerGb: 'price-per-gb',
    storagePerGb: 'storage-per-gb',
    months: 'months',
    maxBytes: 'max-bytes',
  })) {
    if (f[flag] === undefined) continue;
    const n = String(f[flag]);
    if (['downloads', 'months', 'maxBytes'].includes(key) && !/^\d+$/.test(n))
      throw new Error('Use digits without separators for --' + flag + ', e.g. 50000.');
    if (!/^(?:\d+(?:\.\d+)?|\.\d+)$/.test(n))
      throw new Error('Use a nonnegative decimal number for --' + flag + '.');
    delete input[flag];
    input[key] = Number(n);
  }
  if (f.since !== undefined) {
    if (f.base !== undefined) throw new Error('Choose --base or --since.');
    input.base = f.since;
    delete input.since;
  }
  for (const key of ['slowdown', 'growth', 'gain']) {
    const flag = key === 'gain' ? key : 'max-' + key;
    if (f[flag] === undefined) continue;
    const fraction = fractionFromPercent(String(f[flag]));
    if (fraction === undefined) throw new Error('--' + flag + ' must be ' + accepts(flag) + '.');
    delete input[flag];
    input[key] = fraction;
  }
  if (f.budget !== undefined) {
    const duration = /^(\d+)([smh]?)$/.exec(String(f.budget));
    const seconds = duration
      ? Number(duration[1]) * (duration[2] === 'h' ? 3600 : duration[2] === 'm' ? 60 : 1)
      : NaN;
    if (!(seconds >= 1 && seconds <= 86400)) throw new Error('--budget must be ' + accepts('budget') + '.');
    input.budget = seconds;
  }
  for (const key of ['test', 'build']) if (f[key]) input[key] = JSON.parse(String(f[key]));
  if (f.edits !== undefined) {
    try {
      input.edits = JSON.parse(String(f.edits));
    } catch {
      // JSON.parse errors can include the source text supplied by the user.
      throw new Error('--edits needs a JSON array of {file, oldText, newText} replacements.');
    }
  }
  if (argv?.length) input.argv = argv;
  if (positionals[0] === 'compare') {
    // BEFORE and AFTER name saved sessions, not a workload.
    const ids = positionals.splice(1);
    if (ids.length > 2)
      throw new Error(
        'compare takes at most two session IDs, BEFORE and AFTER. Join the scans of one side with commas.',
      );
    if (ids[0]) input.before = list(ids[0]).join(',');
    if (ids[1]) input.after = list(ids[1]).join(',');
  }
  if (positionals.length > 1)
    throw new Error(
      'Put -- before the command to measure, e.g. ' +
        ['fast', positionals[0]!, '--', ...positionals.slice(1)].map(printArg).join(' ') +
        (process.platform === 'win32' ? '. PowerShell drops a bare --, so keep the quotes.' : ''),
    );
  const name =
    positionals[0] ?? (f.scenario ? 'service' : argv?.length || f.script || f.workspace ? 'go' : undefined);
  if (f.config !== undefined && name !== 'mcp') throw new Error('Use --config with fast mcp only.');
  if (f['legacy-tools'] && (name === 'mcp' ? !!f.config : !(json && name)))
    throw new Error('Use --legacy-tools only with mcp or a JSON command.');
  delete input.config;
  if (!name && Object.keys(input).length)
    throw new Error('Choose a command first. Try fast optimize, size or scan. See --help.');
  if (name === 'mcp' && (Object.keys(input).length || json || details))
    throw new Error('Use mcp with --cwd and optionally --config or --legacy-tools.');
  return {
    name,
    root: resolve(String(f.cwd ?? '.')),
    input: input as Options,
    config: f.config,
    legacy: !!f['legacy-tools'],
  };
}
async function invoke(root: string, cmd: Command, o: Options, guided = false) {
  const indicator = json ? undefined : spinner(activity(cmd, o));
  const control = new AbortController();
  const cancel = () => {
    if (!control.signal.aborted) indicator?.update('Stopping and cleaning up');
    control.abort(new Error('Operation cancelled.'));
  };
  process.on('SIGINT', cancel);
  process.once('SIGTERM', cancel);
  process.once('SIGHUP', cancel);
  let release: (() => void) | undefined;
  try {
    if (guided && process.stdin.isTTY) release = (await import('./menu.js')).watchStop(cancel);
    const { Engine } = await import('./engine.js');
    const e = new Engine(root, indicator?.update, control.signal, inventory(cmd));
    const done = await e.execute(cmd, o);
    const latest = json || !done.session ? undefined : e.vault.list()[0];
    const view = forProject(done, e.vault.root, json, legacyTools, latest);
    const v = json ? mapMcpActions(view, legacyTools) : view;
    indicator?.stop();
    if (!json && v.service)
      v.message = (await import('./service/index.js')).renderService(v.service, details);
    if (!json && v.regression)
      v.message = (await import('./regression/index.js')).renderRegression(v.regression, details);
    if (json) {
      const answer = small ? (await import('./compact.js')).shortAnswer(v) : v;
      console.log(JSON.stringify({ schema: 1, ...answer }));
    } else {
      const { render } = await import('./ui.js');
      console.log(render({ ...v, root: e.vault.root }, details, guided));
    }
    if (!guided && v.check) process.exitCode = v.check.exitCode;
    else if (
      !guided &&
      ((cmd === 'verify' &&
        (v.attempt?.result?.status !== 'keep' || ((v.tradeoffs || v.confirmation) && !v.winner))) ||
        ((cmd === 'go' || cmd === 'optimize') && !v.winner && !v.size?.changed) ||
        (v.size?.budget && !v.size.budget.passed) ||
        (v.resources?.limits && v.resources.limits.status !== 'pass') ||
        (v.leaks && v.leaks.status !== 'stable') ||
        (v.regression && v.regression.status !== 'pass'))
    )
      process.exitCode = 3;
    return v;
  } catch (e) {
    indicator?.stop();
    throw e;
  } finally {
    release?.();
    process.off('SIGINT', cancel);
    process.off('SIGTERM', cancel);
    process.off('SIGHUP', cancel);
  }
}
async function main() {
  const p = parse();
  if (!p) return;
  if (p.name === 'pr') {
    const { runPR } = await import('./pr/command.js');
    process.exitCode = await runPR(args);
    return;
  }
  if (p.name === 'mcp') {
    if (p.config !== undefined) {
      const { connection } = await import('./connection.js');
      console.log(connection(p.root, String(p.config)));
      return;
    }
    const { serve } = await import('./mcp.js');
    await serve(p.root, 'legacy' in p && p.legacy === true);
    return;
  }
  if (!p.name && (!process.stdin.isTTY || !process.stdout.isTTY || json)) {
    console.log(json ? JSON.stringify(helpData()) : help());
    return;
  }
  if (!p.name) {
    const { Engine } = await import('./engine.js');
    const engine = new Engine(p.root);
    const { withKeyboard, MenuInterrupt } = await import('./menu.js');
    const { consoleUI } = await import('./console.js');
    try {
      return await withKeyboard(() =>
        consoleUI(engine, (e, name, args) => invoke(e.vault.root, name, args, true)),
      );
    } catch (error) {
      if (error instanceof MenuInterrupt) {
        process.exitCode = 130;
        return;
      }
      throw error;
    }
  }
  if (!commands.includes(p.name as Command)) throw new Error('Unknown command ' + p.name + '.');
  await invoke(p.root, p.name as Command, p.input);
}
main().catch(async (e) => {
  const failure = problem(e, named);
  if (json)
    console.log(
      JSON.stringify({
        ...failure,
        error: { message: failure.error, code: failure.code, hint: failure.hint },
      }),
    );
  else {
    const { coral, muted, plain } = await import('./terminal.js');
    const text =
      '\n  ' +
      coral('×') +
      ' ' +
      failure.error.replaceAll('\n', '\n    ') +
      (failure.hint ? '\n    ' + muted(failure.hint) : '') +
      '\n';
    console.error(process.stderr.isTTY ? text : text.split('\n').map(plain).join('\n'));
  }
  process.exitCode = failure.code === 'cancelled' ? 130 : 1;
});
