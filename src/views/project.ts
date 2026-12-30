import { amber, clip, ivory, mint, muted } from '../terminal.js';
import { commandLabel } from '../meta.js';
import { printArg } from '../commands.js';
import { age } from './format.js';
import { type Page } from './page.js';

export function project({ v, w, details, add, prose, group }: Page) {
  if (v.project) {
    const p = v.project;
    if (p.scenario) {
      group('Local HTTP service');
      prose(p.scenario);
    }
    if (p.workloads.length) {
      group('Saved workloads');
      prose(p.workloads.join(' · '));
    }
    if (p.benchmark) {
      group('Standalone benchmark');
      prose(p.benchmark.join(' '));
    }
    if (p.packages.length) {
      group('Packages  /  ' + p.manager);
      const shown = details
        ? p.packages
        : p.packages
            .toSorted((a, b) => Number(!!b.benchmarks.length) - Number(!!a.benchmarks.length))
            .slice(0, 8);
      for (const pkg of shown) {
        add('  ' + ivory(clip(pkg.name, w - 12)) + '   ' + muted(clip(pkg.dir, w - 12)));
        if (pkg.config && (details || pkg.outDir))
          prose(pkg.config + (pkg.outDir ? ' → ' + pkg.outDir : ''), 4, muted);
        if (pkg.benchmarks.length) prose('Benchmark    ' + pkg.benchmarks.join(', '), 4, mint);
        if (Object.keys(pkg.checks).length)
          prose('Checks       ' + Object.values(pkg.checks).join(', '), 4);
        const more = pkg.scripts.filter(
          (s) => !pkg.benchmarks.includes(s) && !Object.values(pkg.checks).includes(s),
        );
        if (more.length && (details || !pkg.benchmarks.length))
          prose('Other scripts    ' + more.join(', '), 4, muted);
      }
      if (shown.length < p.packages.length)
        prose(p.packages.length - shown.length + ' more packages. Add --details for all.', 2, muted);
    }
    if (!v.actions?.length && !p.warnings.some((line) => /-- /.test(line))) {
      group('Examples');
      const scan = '  fast scan ' + printArg('--') + ' ';
      add(scan + 'node bench.mjs\n' + scan + 'python main.py');
    }
    for (const line of p.warnings) prose(line, 2, amber);
  }
  if (details && v.languageSupport && v.languageSupport.length > 1) {
    group('Language · profiling · replay · tools on PATH');
    for (const row of v.languageSupport)
      add(
        '  ' +
          row.language.padEnd(13) +
          { builtin: 'Built in', node: 'Node JS', custom: 'Custom' }[row.profile].padEnd(13) +
          row.replay.padEnd(13) +
          clip(row.onPath.join(', ') || '—', w - 43),
      );
    prose(
      'Node JS refers to generated JavaScript. A PATH match alone does not confirm a working toolchain.',
      2,
    );
  }
  if (v.tools) {
    group('Local tool checks');
    for (const [tool, ver] of Object.entries(v.tools))
      add('  ' + (ver ? mint('✓') : muted('·')) + ' ' + tool.padEnd(13) + clip(ver ?? 'unavailable', w - 19));
  }
  if (v.history) {
    group('Sessions in this project');
    if (!v.history.length) prose('No measurements yet.');
    for (const h of v.history) {
      const kept = h.verdict === 'verified' || h.verdict === 'applied';
      const gain = kept && h.speedup ? '  ' + h.speedup.toFixed(2) + '× speed' : '';
      const when = age(h.created);
      add(
        '  ' +
          muted(h.id) +
          '  ' +
          (kept ? mint(h.verdict + gain) : h.verdict === 'open' ? 'measured' : h.verdict) +
          (when ? muted('  ·  ' + when) : ''),
      );
      add('    ' + clip(commandLabel(h.command), w - 6));
    }
  }
}
