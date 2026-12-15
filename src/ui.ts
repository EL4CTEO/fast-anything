import { basename } from 'node:path';
import { homedir } from 'node:os';
import type { View, Attempt } from './model.js';
import { symbolId, trialName, uncertainTiming } from './meta.js';
import { clean } from './system.js';
import {
  width,
  clip,
  columns,
  wrap,
  coral,
  ivory,
  mint,
  muted,
  bold,
  amber,
  plain,
  pct,
  time,
  bar,
  sampleBar,
  location,
  logo,
} from './terminal.js';
import { helpText } from './help.js';
import { costName, outputWarnings } from './insights.js';
import { commandText } from './guidance.js';
export { logo };
export const help = (topic?: string) =>
  logo(topic ? 'Help  /  ' + plain(topic) : undefined, !topic) + helpText(topic);
const shortenHome = (path: string) =>
  path.startsWith(homedir()) ? '~' + path.slice(homedir().length) : path;

function trial(a: Attempt, winner: string | undefined, details: boolean) {
  const { result: r } = a,
    t = r?.timing,
    p = r?.replay;
  const label =
    a.id === winner
      ? mint('Verified')
      : !r
        ? amber('Needs an edit')
        : r.status === 'keep'
          ? mint('Passed')
          : r.status === 'inconclusive'
            ? amber('Inconclusive')
            : coral('Rejected');
  const w = width(),
    lines: string[] = [];
  const name = a.additional?.length
    ? a.additional.length + 1 + ' functions in one patch'
    : a.implementation === 'custom'
      ? 'Custom edit · ' + a.focus.name
      : a.implementation === 'editor'
        ? 'Editor · ' + a.focus.name
        : (a.choice.rewrite?.title ?? a.choice.strategy);
  const target = a.id + ' / ' + a.choice.language;
  lines.push(
    '  ' +
      label +
      '   ' +
      ivory(clip(name, w - columns(label) - columns(target) - 12)) +
      '   ' +
      muted(target),
  );
  if (a.additional?.length) {
    for (const h of [{ focus: a.focus, rewrite: a.choice.rewrite }, ...a.additional]) {
      const evidence = p?.targets?.find((entry) => entry.source === symbolId(h.focus))?.counts;
      const tested = evidence ? ' · ' + (evidence.recorded + evidence.generated) + ' calls' : '';
      lines.push('    ' + clip(symbolId(h.focus) + tested, w - 6));
      if (details && h.rewrite) lines.push('    ' + muted(clip(h.rewrite.title, w - 6)));
    }
  }
  if (t) {
    const gain = 1 - t.after / t.before;
    const faster = gain > 0;
    const change = (faster ? mint : coral)((faster ? '−' : '+') + pct(Math.abs(gain)) + ' time');
    if (w >= 68 && a.id === winner) {
      const n = Math.min(32, w - 44),
        long = Math.max(t.before, t.after);
      lines.push(
        '',
        '  Before   ' + bar(t.before / long, n, muted) + '   ' + time(t.before),
        '  After    ' +
          bar(t.after / long, n, mint) +
          '   ' +
          bold(time(t.after)) +
          '    ' +
          mint(t.speedup.toFixed(2) + '×') +
          '   ' +
          change,
      );
    } else {
      lines.push(
        '  ' +
          time(t.before) +
          ' → ' +
          time(t.after) +
          '   ' +
          bold(t.speedup.toFixed(2) + '×') +
          (w > 49 ? '   ' + change : ''),
      );
    }
    if (details || r?.status !== 'keep') {
      const evidence =
        '95% interval ' +
        t.low.toFixed(2) +
        '–' +
        t.high.toFixed(2) +
        '×   noise ' +
        pct(t.noise) +
        '   peak memory ' +
        (t.memoryRatio ? t.memoryRatio.toFixed(2) + '×' : 'unavailable');
      lines.push(...wrap(evidence, w - 6).map((s) => '    ' + muted(s)));
      if (details)
        lines.push(
          '    ' +
            muted(
              t.samples.base.length +
                ' runs per side' +
                (t.extendedFrom ? ', extended from ' + t.extendedFrom : '') +
                ' · minimum gain ' +
                pct(t.minGain),
            ),
        );
    }
  }
  const checks = [...(r?.checks ?? [])];
  if (p) checks.push(p.recorded + p.generated + ' replayed calls');
  if (t) {
    const observed = r?.observed;
    if (!observed || observed.stdout === 'exact') checks.push('output');
    if (observed?.stdout === 'filtered') checks.push('filtered output');
    if (observed?.files)
      checks.push(observed.files + (observed.files === 1 ? ' output file' : ' output files'));
    if (observed?.state)
      checks.push(observed.state + (observed.state === 1 ? ' state check' : ' state checks'));
  }
  if (r?.status === 'keep' && t?.memoryRatio) checks.push('memory');
  if (checks.length) {
    const body = wrap(checks.join('  ·  '), w - 7);
    lines.push(...body.map((s, i) => '  ' + (i === 0 ? mint('✓  ') : '   ') + s));
  }
  if (r?.observed?.stdout === 'ignored' || r?.observed?.stdout === 'empty')
    lines.push('    ' + muted('Standard output ' + r.observed.stdout));
  if (p?.buildFlags?.length)
    lines.push('    ' + muted(clip('Replayed with ' + p.buildFlags.join(', '), w - 6)));
  if (p && details) {
    const text =
      p.recorded +
      ' recorded, including ' +
      p.heldOut +
      ' held out · ' +
      p.generated +
      ' generated · ' +
      p.skipped +
      ' skipped · ' +
      p.caught +
      '/' +
      p.mutants +
      ' planted errors caught';
    lines.push(...wrap(text, w - 6).map((s) => '    ' + muted(s)));
  }
  if (r?.level === 'workload')
    lines.push('  ' + amber('Entire command only. No individual calls replayed.'));
  if (r && r.status !== 'keep')
    lines.push(
      ...wrap(uncertainTiming(r)?.message ?? r.reason.split('\n')[0] ?? '', w - 6).map((s) => '    ' + s),
    );
  if (r && details && r.reason?.includes('\n'))
    lines.push('    ' + clean(r.reason.split('\n').slice(1).join('\n')).replaceAll('\n', '\n    '));
  if (details)
    for (const previous of a.previous ?? []) {
      const timing = previous.result.timing;
      lines.push(
        '    ' +
          muted(
            'Earlier check · ' +
              previous.result.status +
              (timing ? ' · ' + timing.samples.base.length + ' runs · noise ' + pct(timing.noise) : ''),
          ),
      );
    }
  return lines.join('\n');
}

export function render(v: View, details = false) {
  const w = width();
  const lines: string[] = [];
  const add = (line: string) => {
    lines.push(line);
  };
  const prose = (text: string, indent = 2, color = (s: string) => s) => {
    for (const part of wrap(text, w - indent - 2)) add(' '.repeat(indent) + color(part));
  };
  const group = (title: string) => {
    const label = clip(title, w - 7);
    add('\n  ' + bold(label) + '  ' + muted('─'.repeat(Math.max(0, w - columns(label) - 6))));
  };
  const context = [v.action, v.session ?? (v.root ? basename(v.root) : '')].filter(Boolean).join('   /   ');
  add(logo(context).trimEnd());
  const results = (v.attempts ?? (v.attempt ? [v.attempt] : [])).filter((a) => !v.busy || a.result);
  const win = results.find((a) => a.id === v.winner);
  const showTrials =
    results.length > 0 && v.action !== 'diff' && v.action !== 'undo' && v.action !== 'apply';
  if (v.busy && v.action !== 'status' && v.summary) prose(v.summary, 2, amber);
  if (v.message && v.action !== 'status') for (const s of v.message.split('\n')) prose(s);
  if (
    v.summary &&
    v.summary !== 'Done.' &&
    v.summary !== v.message &&
    !['history', 'context', 'plan', 'init', 'languages', 'doctor', 'undo', 'apply'].includes(v.action)
  ) {
    const content =
      win && showTrials && v.outcome === 'verified'
        ? 'Review the patch before applying. Your source is unchanged.'
        : showTrials && v.outcome === 'inconclusive' && uncertainTiming(results.at(-1)?.result)
          ? 'Timing inconclusive. Your project is unchanged.'
          : v.summary.split('\n')[0]!;
    prose(content, 2, v.outcome === 'rejected' ? coral : v.outcome === 'inconclusive' ? amber : ivory);
  }
  if (showTrials && win) {
    group('Result  /  ' + (win.additional?.length ? 'Combined changes' : win.focus.name));
    add(trial(win, v.winner, details));
  }
  if (v.context) {
    const { opportunity: o, measured: m, facts: f, checks, constraints, alternatives, runtime } = v.context;
    group('Focus  /  ' + costName(o.kind));
    prose(symbolId(o.focus) + '   ·   line ' + o.focus.line, 2, ivory);
    prose(o.evidence, 2, muted);
    if (m) prose(time(m.self) + ' self   ·   ' + time(m.total) + ' with callees', 2, muted);
    if (runtime) prose('Runs as ' + symbolId(runtime), 2, muted);
    group('What to try');
    prose(o.suggestion, 2, mint);
    prose(o.caution);
    if (f) {
      if (f.callers.length || f.callees.length) {
        group('Sampled calls');
        for (const [caption, rows] of [
          ['From', f.callers],
          ['Into', f.callees],
        ] as const) {
          for (const row of rows.slice(0, details ? 5 : 2))
            prose(caption + '   ' + symbolId(row.symbol) + '   ·   ' + time(row.seconds));
        }
      }
      const sites = f.sites.filter((s) => s.target || s.loopDepth || s.awaited || details);
      if (sites.length || (details && f.imports.length)) {
        group('Source dependencies');
        for (const site of sites.slice(0, details ? 8 : 3))
          prose(
            [
              'L' + site.line,
              site.target ?? site.name,
              site.loopDepth ? 'in loop' : '',
              site.awaited ? 'awaited' : '',
            ]
              .filter(Boolean)
              .join('   ·   '),
          );
        if (details && f.imports.length)
          prose('File imports   ' + f.imports.map((i) => i.file ?? i.module).join(', '), 2, muted);
      }
    }
    group('Verification');
    if (checks.length) prose('Project checks   ' + checks.join('  ·  '), 2, ivory);
    for (const text of constraints) prose(text, 2, amber);
    if (!constraints.length) prose('Compare behavior and full command timing before applying.', 2, muted);
    if (details && alternatives.length) {
      group('Other measured functions');
      for (const row of alternatives) prose(symbolId(row.focus) + '   ·   ' + pct(row.selfShare) + ' self');
    }
  }
  if (v.project) {
    const p = v.project;
    if (p.configured) {
      group('Saved workloads');
      add('  ' + (p.workloads.map(plain).join(' · ') || 'No workloads in fast.toml'));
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
    if (p.cargo?.packages.length) {
      group(p.cargo.workspace ? 'Cargo workspace' : 'Cargo');
      const shown = details ? p.cargo.packages : p.cargo.packages.slice(0, 8);
      for (const pkg of shown) {
        add('  ' + ivory(clip(pkg.name, w - 12)) + '   ' + muted(clip(pkg.dir, w - 12)));
        if (pkg.benchmarks.length) prose('Benchmarks   ' + pkg.benchmarks.join(', '), 4, mint);
        const otherBins = pkg.bins.filter((b) => !pkg.benchmarks.includes(b));
        if (otherBins.length) prose('Binaries     ' + otherBins.join(', '), 4);
        if (pkg.benches.length)
          prose(
            'Cargo benches  ' + pkg.benches.map((b) => 'cargo bench --bench ' + b).join(', '),
            4,
            muted,
          );
        prose('Checks       ' + pkg.checks.test.join(' '), 4, muted);
      }
      if (shown.length < p.cargo.packages.length)
        prose(p.cargo.packages.length - shown.length + ' more crates. Add --details for all.', 2, muted);
    }
    if (!v.actions?.length) {
      group('Examples');
      if (p.cargo?.packages.length) {
        const sampleBin =
          p.cargo.suggestion?.bin ??
          p.cargo.packages.flatMap((pkg) => (pkg.benchmarks.length ? pkg.benchmarks : pkg.bins))[0];
        const sampleBench = p.cargo.packages.flatMap((pkg) => pkg.benches)[0];
        add(
          sampleBin
            ? '  fast-anything scan -- cargo run --release --bin ' +
                sampleBin +
                '\n  fast-anything init -- cargo run --release --bin ' +
                sampleBin
            : sampleBench
              ? '  fast-anything scan -- cargo bench --bench ' +
                sampleBench +
                '\n  fast-anything init -- cargo bench --bench ' +
                sampleBench
              : '  fast-anything scan -- cargo run --release',
        );
      } else {
        add('  fast-anything scan -- node bench.mjs\n  fast-anything scan -- python main.py');
      }
    }
    for (const line of p.warnings) prose(line, 2, amber);
  }
  if (v.tools) {
    group('Installed tools');
    for (const [tool, ver] of Object.entries(v.tools))
      add('  ' + (ver ? mint('✓') : muted('·')) + ' ' + tool.padEnd(13) + clip(ver ?? 'not found', w - 19));
  }
  if (v.history) {
    group('Sessions in this project');
    if (!v.history.length) prose('No measurements yet.');
    for (const h of v.history) {
      add('  ' + muted(h.id) + '  ' + (h.verdict === 'verified' ? mint('verified') : h.verdict));
      add('    ' + clip(h.command, w - 6));
    }
  }
  if (v.scan) {
    const s = v.scan;
    const kind =
      s.level === 'workload'
        ? 'Source files'
        : s.level === 'profile'
          ? 'Function profile'
          : 'Where the time goes';
    group(kind);
    add('  ' + ivory(clip(s.command, w - 6)));
    if (!v.plan || (win && !details))
      for (const warning of outputWarnings(s)) if (warning !== v.summary) prose(warning, 2, amber);
    if (details || !win) {
      const noun = (n: number, s: string) => n + ' ' + s + (n === 1 ? '' : 's');
      prose(
        [
          time(s.seconds) + ' baseline',
          noun(s.files, s.quick ? 'sampled file' : 'file'),
          noun(s.symbols, 'symbol'),
        ].join(' · '),
        2,
        muted,
      );
      if (s.quick)
        prose(
          'Quick scan   ·   No argument counts. Run scan again without --quick for the full map.',
          2,
          muted,
        );
      const checks = [v.execution?.build, v.execution?.typecheck, v.execution?.test].filter(Boolean);
      if (checks.length) prose('Checks   ' + checks.map((c) => c!.join(' ')).join('  /  '), 2, muted);
    }
    if (s.level === 'workload')
      for (const h of s.hot.slice(0, details ? 20 : 6)) add('  ' + clip(h.symbol.file));
    const length = w < 43 ? 0 : w < 60 ? 7 : 16;
    const sample = s.hot.filter((h) => h.self > 0).slice(0, details ? 18 : win ? 3 : 6);
    if (sample.length) add('');
    for (const h of sample) {
      const label = location(h.symbol.file, h.symbol.name, w - length - (length ? 15 : 12));
      add(
        '  ' +
          (length ? sampleBar(h.share, length) + '   ' : '') +
          pct(h.share).padStart(6) +
          '   ' +
          (h.rewrites?.length ? ivory(label) : muted(label)),
      );
      if (details && h.runtime)
        prose('Built as ' + symbolId(h.runtime) + ' (' + h.mapping + ')', length + 15, muted);
      if (!win && h.rewrites?.[0]) prose(h.rewrites[0].title, length + 15, mint);
    }
    if (!s.hot.length) prose('No project samples. Try a longer command.', 2, amber);
    const primary = s.opportunities?.[0];
    if (primary && !win && !v.plan) {
      group('First place to look  /  ' + costName(primary.kind));
      prose(primary.focus.name + '   ·   ' + primary.evidence, 2, ivory);
      prose(primary.suggestion);
      if (details || primary.kind !== 'hot-compute') prose(primary.caution, 2, muted);
    }
    const findings = s.issues
      .filter((f) => f.kind !== 'repeated-call' || !f.blockers?.length)
      .slice(0, details ? 8 : primary ? 0 : win ? 1 : 3);
    if (findings.length) add('');
    for (const i of findings) prose(i.title.replaceAll('`', ''));
    if (details) for (const note of s.notes) prose('! ' + note, 2, amber);
    else if (s.notes.length)
      prose(s.notes.length + ' profiling notes. Add --details to inspect them.', 2, amber);
  }
  if (v.plan && (details || !win)) {
    const p = v.plan;
    group(
      'Options  /  ' + (p.mode === 'native' ? 'same language' : p.mode === 'port' ? 'port' : 'automatic'),
    );
    prose(symbolId(p.focus) + (p.share ? '   ' + pct(p.share) : ''), 2, ivory);
    for (const target of p.additional ?? []) prose('Also   ' + symbolId(target.focus), 2, ivory);
    if (!v.scan) prose(p.reason.replaceAll('`', ''));
    if (p.advice) prose('Agent recommendation   ' + p.advice.strategy + ' · ' + p.advice.reason, 2, mint);
    for (const [i, c] of p.choices.entries()) {
      if (!details && i >= 5) {
        prose(p.choices.length - i + ' more. Add --details to compare them.', 2, muted);
        break;
      }
      const heading = c.rewrite?.title ?? c.strategy;
      add(
        '  ' +
          (c.available ? mint(String(i + 1).padStart(2, '0')) : muted('--')) +
          '  ' +
          clip(heading, w - 10),
      );
      prose(
        [c.language, c.rewrite ? c.strategy : '', !c.available ? 'missing ' + c.tool : '']
          .filter(Boolean)
          .join(' · '),
        6,
        muted,
      );
      if (v.action === 'plan' || details) prose(c.reason, 6);
    }
    for (const note of p.warnings) prose(note, 2, amber);
  }
  const timed = results.filter((a) => a.result?.timing);
  const table = showTrials && w >= 72 && timed.length > 1;
  if (table) {
    group('Comparison  /  whole workload');
    const field = (s: string, n: number) => {
      const label = clip(s, n);
      return label + ' '.repeat(n - columns(label));
    };
    const nameWidth = w - 55;
    const row = (name: string, before: string, after: string, ratio: string, interval: string) =>
      '  ' +
      field(name, nameWidth) +
      ' ' +
      before.padStart(10) +
      '  ' +
      after.padStart(10) +
      '  ' +
      ratio.padStart(7) +
      '  ' +
      interval.padStart(16);
    add(muted(row('Trial', 'Before', 'After', 'Speedup', '95% interval')));
    for (const a of timed) {
      const t = a.result!.timing!;
      const paint =
        a === win
          ? mint
          : a.result?.status === 'inconclusive'
            ? amber
            : a.result?.status === 'rejected'
              ? coral
              : ivory;
      add(
        paint(
          row(
            a.id + '  ' + trialName(a),
            time(t.before),
            time(t.after),
            t.speedup.toFixed(2) + '×',
            t.low.toFixed(2) + '–' + t.high.toFixed(2) + '×',
          ),
        ),
      );
      const note =
        a === win
          ? 'Verified winner'
          : a.result?.status === 'keep'
            ? 'Passed checks'
            : (a.result?.status === 'inconclusive' ? 'Inconclusive' : 'Rejected') +
              '   ·   ' +
              (uncertainTiming(a.result)?.message ?? a.result!.reason.split('\n')[0]!);
      prose(note + '   ·   noise ' + pct(t.noise), 4, muted);
    }
  }
  if (showTrials && results.some((a) => a !== win && (!table || details || !a.result?.timing))) {
    group(win ? 'Other trials' : 'Trials');
    for (const a of results.filter((a) => a !== win && (!table || details || !a.result?.timing)))
      add(trial(a, v.winner, details));
  }
  if (v.workspace) add('\n  ' + bold('Edit this copy') + '\n  ' + plain(v.workspace));
  if (v.brief && details) add('\n  ' + clean(v.brief).replaceAll('\n', '\n  '));
  if (v.brief && !details) prose('The task brief is in TASK.md next to the edit folder.', 2, muted);
  if (v.diff)
    add(
      '\n' +
        clean(v.diff)
          .split('\n')
          .map((l) => (l.startsWith('+') ? mint(l) : l.startsWith('-') ? coral(l) : l))
          .join('\n'),
    );
  if (v.report && (v.action === 'report' || details))
    add('\n  ' + bold('Report') + '  ' + muted(plain(shortenHome(v.report))));
  if (v.actions?.length) {
    const all = v.action === 'inspect' || details;
    for (const a of v.actions.slice(0, all ? 10 : 1)) {
      const title = a.effect === 'apply' ? amber(a.title) : mint(plain(a.title));
      add('\n  ' + title + '\n  ' + bold(plain(commandText(a))));
    }
  } else if (v.next) add('\n  ' + mint('→') + ' ' + bold(plain(v.next)));
  return lines.join('\n') + '\n';
}

export { spinner } from './progress.js';
