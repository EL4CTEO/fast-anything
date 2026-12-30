import { odds, recheckLabel } from '../calibration.js';
import { limitText } from '../limits.js';
import { labels, measuredRows, memoryScope, quantity, targetMetric } from '../measurements.js';
import {
  drawnSeed,
  loadNote,
  replayLabel,
  replayWarning,
  timingWarning,
  sensitivity,
  subject,
  symbolId,
  scopeId,
  wholeFile,
  uncertainTiming,
} from '../meta.js';
import type { Attempt, Timing } from '../model.js';
import {
  amber,
  bar,
  bold,
  clip,
  columns,
  coral,
  ivory,
  mint,
  muted,
  pct,
  plain,
  time,
  width,
  wrap,
} from '../terminal.js';
import { type Axis } from '../tradeoffs.js';
import { buildOutputs, difference, why } from './format.js';
import { factLines } from './page.js';

/** What a verified change is worth, in the words of its goal. */
function gained(t: Timing) {
  const goal = targetMetric(t);
  const metric = goal ? t.resources?.[goal] : undefined;
  if (!goal) return t.speedup > 1 ? t.speedup.toFixed(2) + '× faster' : '';
  if (!metric || !(metric.before > metric.after)) return '';
  return (
    pct(1 - metric.after / metric.before) +
    ' less ' +
    labels[goal].replace(/^(?!GPU|CPU)\w/, (c) => c.toLowerCase())
  );
}

export function trial(
  a: Attempt,
  winner: string | undefined,
  details: boolean,
  axes: readonly Axis[] = [],
) {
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
    ? a.additional.length +
      1 +
      (a.focus.name === wholeFile ? ' files in one patch' : ' functions in one patch')
    : a.implementation === 'custom'
      ? 'Custom edit · ' + subject(a.focus)
      : a.implementation === 'editor'
        ? 'Editor · ' + subject(a.focus)
        : (a.choice.rewrite?.title ??
          // A built-in rewrite with no title of its own is described by its reason; the bare strategy
          // name ("algorithm") says nothing about what changed.
          (a.choice.kind === 'local' && a.choice.strategy === 'algorithm' && a.choice.reason
            ? a.choice.reason.split(/\.(?:\s|$)/)[0]!.trim() || a.choice.strategy
            : a.choice.strategy));
  const target = a.id + ' / ' + a.choice.language;
  const goal = targetMetric(t);
  const fact = (label: string, text: string, tone = (s: string) => s) =>
    lines.push(...factLines(label, text, w, tone));
  if (a.id === winner) {
    // The one line to read when reading only one.
    lines.push('  ' + mint('✓ ') + bold(label) + (t ? '   ' + bold(mint(gained(t))) : ''));
    lines.push(...wrap(name, w - 4).map((s) => '  ' + ivory(s)));
  } else if (w < columns(label + name + target) + 10) {
    lines.push('  ' + label + '   ' + muted(clip(target, w - columns(label) - 6)));
    lines.push(...wrap(name, w - 4).map((s) => '  ' + ivory(s)));
  } else lines.push('  ' + label + '   ' + ivory(plain(name)) + '   ' + muted(plain(target)));
  if (r && r.status !== 'keep' && !t?.limits?.checks.some((c) => limitText(c) === r.reason)) {
    const tone = r.status === 'rejected' ? coral : amber;
    lines.push(...wrap(why(r), w - 4).map((s) => '  ' + tone(s)));
  }
  if (a.additional?.length) {
    for (const h of [{ focus: a.focus, rewrite: a.choice.rewrite }, ...a.additional]) {
      const evidence = p?.targets?.find((entry) => entry.source === symbolId(h.focus))?.counts;
      const tested = evidence ? ' · ' + (evidence.recorded + evidence.generated) + ' calls' : '';
      lines.push('    ' + clip(scopeId(h.focus) + tested, w - 6));
      if (details && h.rewrite) lines.push('    ' + muted(clip(h.rewrite.title, w - 6)));
    }
  }
  if (t) {
    const duration = (n: number) => (n >= 1 ? quantity(n, 'seconds') : time(n));
    const metric = goal ? t.resources?.[goal] : undefined;
    const note = (text: string, tone = muted) => {
      for (const part of wrap(text, w - 4)) lines.push('  ' + tone(part));
    };
    if (goal && !metric) note(labels[goal] + ' unavailable for this command.', amber);
    else {
      const { before, after } = metric ?? t;
      const format = (n: number) => (metric ? quantity(n, metric.unit) : duration(n));
      const longest = Math.max(before, after);
      const paint = after > before ? amber : a.id === winner ? mint : ivory;
      const title = goal ? labels[goal] : 'Elapsed time per run';
      const sampled = goal === 'vram' || goal === 'gpu';
      const n = Math.min(32, w - Math.max(columns(format(before)), columns(format(after))) - 16);
      if (a.id === winner && longest > 0 && n >= 10) {
        lines.push(
          '',
          '  ' + bold(title) + (sampled ? muted('  ·  sampled') : ''),
          '  Before   ' + bar(before / longest, n, muted) + '   ' + format(before),
          '  After    ' + bar(after / longest, n, paint) + '   ' + paint(format(after)),
          '',
        );
      } else {
        note(title + (sampled ? ' (sampled)' : '') + '   ' + format(before) + ' → ' + format(after), ivory);
      }
      const ratio =
        !goal && t.speedup > 0 && a.id !== winner ? ' · ' + t.speedup.toFixed(2) + '× speed' : '';
      if (a.id === winner) fact('Per run', difference(before, after, format), paint);
      else note(difference(before, after, format) + ratio, paint);
      if (details && metric && metric.low != null && metric.high != null && metric.noise != null) {
        const threshold = Math.max(1 + metric.noise, 1 / (1 - t.minGain));
        note(
          'Resource ratio (original / trial)   95% interval ' +
            metric.low.toFixed(2) +
            '–' +
            metric.high.toFixed(2) +
            '× · required lower bound > ' +
            threshold.toFixed(2) +
            '×',
        );
      }
    }
    if (goal)
      fact(
        'Elapsed time',
        duration(t.before) + ' → ' + duration(t.after) + ' · ' + difference(t.before, t.after, duration),
        ivory,
      );
    for (const row of measuredRows(t)) {
      if (
        row.selected ||
        (!details &&
          !axes.some((axis) => axis === row.key) &&
          row.key !== 'memory' &&
          !(goal && row.key === 'cpu') &&
          !(goal === 'memory' && row.key === 'resident'))
      )
        continue;
      const change = row.change === '—' ? '' : ' · ' + row.change;
      fact(row.label, row.before + ' → ' + row.after + change, muted);
    }
    if (t.resources?.resident && (details || goal === 'memory')) note(memoryScope);
    if (
      goal !== 'memory' &&
      t.resources &&
      !t.resources.memory &&
      t.memoryRatio == null &&
      r?.reason !== 'missing peak memory samples'
    )
      note('Peak memory unavailable for the whole command.');
    for (const check of t.limits?.checks ?? [])
      note(limitText(check), check.status === 'pass' ? mint : amber);
    if (t.recheck && (details || !t.recheck.agrees))
      note(recheckLabel(t.recheck, t), t.recheck.agrees ? muted : amber);
    if (details) {
      note(
        'Time ratio · 95% interval ' +
          t.low.toFixed(2) +
          '–' +
          t.high.toFixed(2) +
          '× · noise ' +
          pct(t.noise) +
          ' · peak memory ' +
          (t.memoryRatio == null ? 'unavailable' : t.memoryRatio.toFixed(2) + '× original'),
      );
    }
    const threshold = uncertainTiming(r);
    if (threshold) note(threshold.message);
    // The rounds are shown when they are what kept the change, when they came close, or on request.
    const won = t.paired;
    const drawn = !!drawnSeed(won);
    if (drawn && won?.proves && won.low && won.high)
      fact(
        'Inside a round',
        won.low.toFixed(2) + '–' + won.high.toFixed(2) + '× faster · 95% interval',
        muted,
      );
    if (won && (details || (drawn && (won.proves || won.chance <= 0.05))))
      fact(
        'Rounds',
        'Won ' +
          won.wins +
          ' of ' +
          won.rounds +
          ' paired rounds' +
          loadNote(t) +
          (drawn ? ' · chance at this look ≈ ' + odds(won.chance) : ' · descriptive count only') +
          (drawn && won.proves && r?.status === 'keep' ? ' · kept by rounds' : ''),
        drawn && won.proves && r?.status === 'keep' ? mint : muted,
      );
    const runs = t.samples.base.length;
    const count = details
      ? runs +
        ' runs per side' +
        (t.extendedFrom ? ', extended from ' + t.extendedFrom : '') +
        (t.settled ? ', settled early of ' + t.settled.planned : '') +
        ' · minimum gain ' +
        pct(t.minGain)
      : runs + (runs === 1 ? ' run' : ' runs') + ' per version';
    fact(
      'Runs',
      count + (goal && t.maxSlowdown !== undefined ? ' · Allowed slowdown ' + pct(t.maxSlowdown) : ''),
      muted,
    );
  }
  if (r?.testCounts) {
    const c = r.testCounts;
    const value = c.after === null ? 'unconfirmed' : String(c.after);
    lines.push(
      ...wrap('Passing tests · ' + c.runner + ' · ' + c.before + ' → ' + value, w - 4).map(
        (s) => '  ' + (c.after === null || c.after < c.before ? amber(s) : muted(s)),
      ),
    );
  }
  if (r?.suite) {
    const suite = r.suite;
    if (suite.status === 'pass')
      lines.push(...wrap(suite.summary + ' · ' + suite.path, w - 4).map((s) => '  ' + mint(s)));
    for (const step of suite.results) {
      if (!details && step.status === 'pass') continue;
      const title = step.id + ' · ' + step.status + ' · ' + step.summary.split('\n')[0];
      const color = step.status === 'pass' ? muted : step.status === 'fail' ? coral : amber;
      lines.push(...wrap(title, w - 6).map((s) => '    ' + color(s)));
    }
  }
  const checks = [...(r?.checks ?? [])];
  if (p)
    checks.push(
      p.recorded +
        p.generated +
        (p.provided ?? 0) +
        (p.adapter === 'command' ? ' inputs checked' : ' calls checked'),
    );
  const warning = replayWarning(r);
  if (p?.mutants && !warning) checks.push(p.caught + '/' + p.mutants + ' planted errors caught');
  if (t) {
    const observed = r?.observed;
    if (observed?.stdout === 'exact') checks.push('output matched');
    if (observed?.stdout === 'filtered') checks.push('filtered output matched');
    if (observed?.files)
      checks.push(observed.files + (observed.files === 1 ? ' output file' : ' output files'));
    if (observed?.state)
      checks.push(observed.state + (observed.state === 1 ? ' state check' : ' state checks'));
  }
  if (checks.length) {
    if (a.id === winner && w >= 56) fact('Checks', checks.join('  ·  '), mint);
    else {
      const body = wrap(checks.join('  ·  '), w - 7);
      lines.push(...body.map((s, i) => '  ' + (i === 0 ? mint('✓  ') : '   ') + s));
    }
  }
  if (warning) lines.push(...wrap(warning, w - 4).map((s) => '  ' + amber(s)));
  const interference = timingWarning(r);
  if (interference) lines.push(...wrap(interference, w - 4).map((s) => '  ' + amber(s)));
  if (a.paths?.length && (details || a.id === winner)) {
    const shown = details ? a.paths : a.paths.slice(0, 2);
    const more = a.paths.length - shown.length;
    fact('Patch', shown.join(', ') + (more ? ' and ' + more + ' more' : ''), muted);
    const outputs = buildOutputs(a);
    if (outputs.length) fact('Build outputs', outputs.join(', '), muted);
  }
  if (r?.observed?.stdout === 'ignored' || r?.observed?.stdout === 'empty')
    lines.push(...wrap('Standard output ' + r.observed.stdout, w - 4).map((s) => '  ' + amber(s)));
  if (p?.buildFlags?.length)
    lines.push('    ' + muted(clip('Replayed with ' + p.buildFlags.join(', '), w - 6)));
  if (p && details) {
    const text = p.adapter
      ? replayLabel(p)
      : p.recorded +
        ' recorded, including ' +
        p.heldOut +
        ' held out · ' +
        p.generated +
        ' generated · ' +
        p.skipped +
        ' skipped';
    lines.push(...wrap(text, w - 6).map((s) => '    ' + muted(s)));
    if (p.capture) {
      const dropped = p.capture.targets.reduce((n, t) => n + t.unusable, 0);
      const fromTests = p.capture.targets.reduce((n, t) => n + t.fromTests, 0);
      const coverage =
        'Test recording ' +
        p.capture.tests +
        ' · ' +
        fromTests +
        ' test cases kept · ' +
        dropped +
        ' unusable calls';
      lines.push(
        ...wrap(coverage, w - 6).map(
          (s) => '    ' + (p.capture!.tests === 'failed' || dropped ? amber(s) : muted(s)),
        ),
      );
    }
    for (const note of sensitivity(p)) lines.push(...wrap(note, w - 6).map((s) => '    ' + muted(s)));
  }
  if (r?.level === 'workload')
    lines.push(
      ...wrap(r.fallback ?? 'Entire command only. No individual calls replayed.', w - 4).map(
        (s) => '  ' + amber(s),
      ),
    );
  if (r && details && r.status !== 'keep') {
    const raw = r.reason.split('\n');
    if (raw[0] === why(r) || uncertainTiming(r) || t?.limits?.checks.some((c) => limitText(c) === raw[0]))
      raw.shift();
    for (const line of raw) lines.push(...wrap(line, w - 6).map((s) => '    ' + muted(s)));
  }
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
