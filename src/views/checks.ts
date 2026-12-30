import { printArg } from '../commands.js';
import { limitKeys } from '../limits.js';
import { labels } from '../measurements.js';
import type { Options } from '../model.js';
import { amber, coral, ivory, mint, muted, plain } from '../terminal.js';
import { type Page } from './page.js';

// Preserve argument boundaries and spacing in the review. Escape control
// characters before printing them so the reviewed command stays visible.
function previewFields(config: Options) {
  const names: Partial<Record<keyof Options, string>> = {
    argv: 'Command',
    script: 'Package script',
    workspace: 'Package',
    workload: 'Saved command',
    build: 'Build',
    test: 'Test',
    scenario: 'Service',
    focus: 'Function',
    inputs: 'Examples',
    artifact: 'Files',
    maxBytes: 'Size limit',
    base: 'Compare with',
    head: 'Revision',
    slowdown: 'Allowed slowdown',
    growth: 'Allowed growth',
    goal: 'Goal',
    timeout: 'Timeout',
    noInfer: 'Skip inferred checks',
    resident: 'Measure process memory',
    runs: 'Runs',
  };
  const arg = (value: string) => {
    if (plain(value) === value && !/[\u2028\u2029]/.test(value)) return printArg(value);
    return JSON.stringify(value).replace(
      /[\x7f-\x9f\u2028-\u202e\u2066-\u2069]/g,
      (c) => '\\u' + c.charCodeAt(0).toString(16).padStart(4, '0'),
    );
  };
  return Object.entries(config).map(([field, value]) => {
    const key = field as keyof Options;
    const metric = Object.hasOwn(limitKeys, key) ? limitKeys[key as keyof typeof limitKeys] : undefined;
    const name = metric
      ? (metric === 'elapsed' ? 'Elapsed time' : labels[metric]) + ' limit'
      : (names[key] ?? field);
    let text: string;
    if (Array.isArray(value)) text = value.map((item) => arg(String(item))).join(' ');
    else if (typeof value === 'boolean') text = value ? 'Yes' : 'No';
    else if (typeof value === 'string') text = arg(value);
    else if (key === 'growth' || key === 'slowdown') text = Number((value * 100).toPrecision(12)) + '%';
    else if (key === 'maxBytes') text = value.toLocaleString('en-US') + ' bytes';
    else text = String(value) + (key === 'timeout' ? ' s' : '');
    return { name, text };
  });
}

export function checks({ v, add, prose, group }: Page) {
  if (!v.check) return;
  const check = v.check;
  const kinds = {
    resources: 'Resource use',
    size: 'Build size',
    leaks: 'Memory growth',
    guard: 'Git comparison',
  };
  const statuses = {
    preview: 'Preview',
    pass: 'Passed',
    fail: 'Failed',
    inconclusive: 'Inconclusive',
    error: 'Could not run',
  };
  const tones = { preview: ivory, pass: mint, fail: coral, inconclusive: amber, error: coral };
  group('Project checks');
  prose(check.path, 2, muted);
  prose(check.summary, 2, tones[check.status]);
  for (const result of check.results) {
    add('');
    prose(
      statuses[result.status] + ' · ' + result.id + ' · ' + kinds[result.kind],
      2,
      tones[result.status],
    );
    if (check.status === 'preview' && result.config) {
      const fields = previewFields(result.config);
      for (const { name, text } of fields) add('    ' + muted(name) + '  ' + text);
      if (result.kind === 'leaks' && !result.config.scenario && !result.config.focus)
        prose('Uses fast-leaks.json or the local service in fast-service.json.', 4, muted);
    } else {
      for (const line of result.summary.split('\n')) prose(line, 4);
      if (result.error?.hint) prose(result.error.hint, 4, amber);
    }
  }
  if (check.status === 'preview') {
    add('');
    prose(
      check.runsCode
        ? 'Review the commands, project scripts and referenced files before running these checks.'
        : 'Only file sizes will be read. No project commands are needed.',
      2,
      muted,
    );
  }
}
