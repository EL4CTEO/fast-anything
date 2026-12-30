import { costName, outputWarnings, usedLibraries, wholeRun } from '../insights.js';
import { issueTitle, replayTitle, subject, symbolId } from '../meta.js';
import { amber, clip, ivory, location, mint, muted, pct, sampleBar, time } from '../terminal.js';
import { hotLines, type Page } from './page.js';

export function scan({ v, w, details, add, prose, group, command, win, overview }: Page) {
  if (v.scan && overview) {
    // Advice for choosing a plan has no reader once a change is proven.
    const warnings = new Set([...outputWarnings(v.scan), ...(win ? [] : (v.plan?.warnings ?? []))]);
    for (const warning of warnings) if (warning !== v.summary) prose(warning, 2, amber);
  }
  if (v.scan && !overview) {
    const s = v.scan;
    const kind =
      s.level === 'workload'
        ? 'Where to look  /  not timed'
        : s.level === 'profile'
          ? 'Function profile'
          : 'Where the time goes';
    group(kind);
    command(s.command, ivory);
    // The summary already says how an edit will be checked.
    if (s.callReplay && details) {
      const c = s.callReplay;
      prose(
        replayTitle(c.adapter) +
          ' · ' +
          subject(c.target) +
          ' · ' +
          (c.provided ? c.provided + ' provided' : c.recorded + ' recorded') +
          ' · ' +
          c.distinct +
          ' distinct',
        2,
      );
    }
    if (!v.plan || (win && !details))
      for (const warning of outputWarnings(s)) if (warning !== v.summary) prose(warning, 2, amber);
    if (details || !win) {
      const noun = (n: number, s: string) => n + ' ' + s + (n === 1 ? '' : 's');
      prose(
        [
          time(s.seconds) + ' baseline',
          s.buildSeconds === undefined ? '' : time(s.buildSeconds) + ' build excluded',
          noun(s.files, s.quick ? 'sampled file' : 'file'),
          details && s.symbols ? noun(s.symbols, 'symbol') : '',
        ]
          .filter(Boolean)
          .join(' · '),
        2,
        muted,
      );
      if (s.index && details)
        prose(
          'Index   ' +
            s.index.parsed +
            ' parsed · ' +
            s.index.reused +
            ' reused · ' +
            s.index.removed +
            ' removed · ' +
            time(s.index.seconds),
          2,
          muted,
        );
      if (details && s.phases)
        prose(
          'Snapshot ' +
            time(s.phases.snapshotMs / 1000) +
            ' · Worker ' +
            time(s.phases.workerMs / 1000) +
            ' · Analysis ' +
            time(s.phases.analysisMs / 1000),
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
        prose('Built as ' + symbolId(h.runtime) + ' (' + h.mapping + ')', length ? length + 14 : 11, muted);
      if (!win && h.rewrites?.[0]) prose(h.rewrites[0].title, length ? length + 14 : 11, mint);
    }
    if (!s.hot.length)
      prose(
        s.notes.find((note) => note.startsWith('The time goes to functions whose source is not')) ??
          'No project samples. Try a longer command.',
        2,
        amber,
      );
    const primary = s.opportunities?.[0];
    const account = win && !details ? [] : wholeRun(s);
    if (account.length > 1) {
      group('The whole run');
      for (const part of account)
        add('  ' + pct(part.share).padStart(6) + '   ' + clip(part.title, w - 13));
    }
    const libraries = win && !details ? [] : usedLibraries(s);
    if (libraries.length) {
      group('Time inside libraries');
      for (const { name, share, caller } of libraries)
        add(
          '  ' +
            pct(share).padStart(6) +
            '   ' +
            clip(name + (caller ? ', called by ' + caller : ''), w - 13),
        );
    }
    // A cost that is no function's own and larger than the first one to edit.
    const larger = s.issues.find(
      (i) =>
        primary &&
        i.share > primary.share &&
        !['hot-compute', 'repeated-call'].includes(i.kind) &&
        !i.targets.some((t) => symbolId(t) === symbolId(primary.focus)),
    );
    if (larger && !win && !v.plan) {
      group('Largest cost  /  ' + costName(larger.kind));
      prose(issueTitle(larger).replaceAll('`', ''), 2, ivory);
      for (const at of larger.locations?.slice(0, details ? 8 : 3) ?? [])
        prose(at.file + ':' + at.line + '   ' + at.note.replaceAll('`', ''), 2, muted);
    }
    if (primary && !win && !v.plan) {
      group('First place to look  /  ' + costName(primary.kind));
      prose(primary.focus.name + '   ·   ' + primary.evidence, 2, ivory);
      hotLines(add, primary.lines, w);
      prose(primary.suggestion);
      if (details || primary.kind !== 'hot-compute') prose(primary.caution, 2, muted);
    }
    const findings = s.issues
      .filter((f) => f.kind !== 'repeated-call' || !f.blockers?.length)
      .slice(0, details ? 8 : primary ? 0 : win ? 1 : 3);
    if (findings.length) add('');
    for (const i of findings) prose(i.title.replaceAll('`', ''));
    const cargoWarning = s.notes.find((note) => note.startsWith('Timing includes Cargo'));
    if (!details && cargoWarning) prose(cargoWarning, 2, amber);
    const notes = cargoWarning ? s.notes.filter((note) => note !== cargoWarning) : s.notes;
    if (details) for (const note of s.notes) prose('! ' + note, 2, amber);
    // Why there are no functions to show is the one note nobody should have to ask for.
    else if (s.level === 'workload' && notes.length)
      prose(notes.find((note) => note.startsWith('No function was timed')) ?? notes[0]!, 2, muted);
    else if (notes.length)
      prose(
        notes.length +
          (notes.length === 1
            ? ' profiling note. Add --details to read it.'
            : ' profiling notes. Add --details to read them.'),
        2,
        muted,
      );
  }
}
