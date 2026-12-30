import type { View } from './model.js';
import { amber, bold, coral, ivory, mint, muted, plain, wrap } from './terminal.js';
import { clean } from './system.js';
import { commandText } from './commands.js';
import { compareLines } from './compare-view.js';
import { renderNoise } from './noise-view.js';
import { checks } from './views/checks.js';
import { architecture, context } from './views/context.js';
import { buildOutputs, shortenHome } from './views/format.js';
import { leaks } from './views/leaks.js';
import { page, type Page } from './views/page.js';
import { plan } from './views/plan.js';
import { project } from './views/project.js';
import { regression } from './views/regression.js';
import { resources } from './views/resources.js';
import { scale } from './views/scale.js';
import { scan } from './views/scan.js';
import { size } from './views/size.js';
import { featuredTrial, trials } from './views/trials.js';

export { age } from './views/format.js';
export { logo } from './terminal.js';
export { help } from './help.js';
export { spinner } from './progress.js';

function message({ v, w, add, prose }: Page) {
  if (!v.message || v.studio || v.action === 'status') return;
  // Doctor writes "Label   value" lines. They keep their column: the label, then the value wrapped
  // under itself. A regression summary also has runs of spaces, and is prose.
  const shape = /^(\S+) {2,}(\S.*)$/;
  const rows = v.message.split('\n');
  const labels = v.action === 'doctor' && w >= 48 ? rows.map((s) => shape.exec(s)?.[1] ?? '') : [];
  const column = Math.max(0, ...labels.map((label) => label.length)) + 2;
  for (const s of rows) {
    const pair = labels.length ? shape.exec(s) : null;
    if (!pair) {
      prose(s);
      continue;
    }
    wrap(pair[2]!, w - column - 4).forEach((part, i) =>
      add('  ' + (i ? ' '.repeat(column) : bold(pair[1]!.padEnd(column))) + part),
    );
  }
}

function summary({ v, prose, showTrials, win }: Page) {
  if ((v.action === 'undo' || v.action === 'apply') && v.attempt) {
    const { files, paths } = v.attempt;
    for (const path of files ? Object.keys(files) : (paths ?? [])) {
      const isNew = files?.[path]?.[0] === null;
      const change = v.action === 'undo' ? (isNew ? 'Removed' : 'Restored') : isNew ? 'Added' : 'Updated';
      prose(change + ' · ' + path, 2, ivory);
    }
  }
  if (
    v.summary &&
    v.summary !== 'Done.' &&
    v.summary !== v.message &&
    ![
      'history',
      'compare',
      'context',
      'plan',
      'init',
      'languages',
      'doctor',
      'undo',
      'apply',
      'guard',
      'investigate',
      'service',
      'check',
      'resources',
      'noise',
      'leaks',
    ].includes(v.action)
  ) {
    let content = v.summary.split('\n')[0]!;
    if (showTrials && v.undone && !v.busy && !v.delivery)
      content = 'This change was undone. Your project has its original files.';
    if (showTrials && !v.busy && !v.delivery && !v.applied && !v.undone) {
      if (win) content = 'Your project is unchanged. Review the patch before applying it.';
      else if (v.winner && v.action === 'verify')
        content = 'The verified patch is still ' + v.winner + '. Your project is unchanged.';
      else if (v.outcome === 'rejected' || v.outcome === 'inconclusive')
        content = 'Your project is unchanged.';
    }
    prose(
      content,
      2,
      v.outcome === 'rejected'
        ? coral
        : v.outcome === 'inconclusive'
          ? amber
          : v.outcome === 'verified'
            ? mint
            : ivory,
    );
  }
}

// The files a command leaves behind, and what to do next.
function ending({ v, w, details, guided, add, prose, overview, results }: Page) {
  if (v.workspace) add('\n  ' + bold('Edit this copy') + '\n  ' + plain(v.workspace));
  if (v.brief && details) add('\n  ' + clean(v.brief).replaceAll('\n', '\n  '));
  if (v.brief && !details) prose('The task brief is in TASK.md next to the edit folder.', 2, muted);
  if (v.diff && v.attempt) {
    const outputs = buildOutputs(v.attempt);
    if (outputs.length) prose('Build outputs included with this patch · ' + outputs.join(', '), 2, amber);
  }
  if (v.diff)
    add(
      '\n' +
        clean(v.diff.trimEnd())
          .split('\n')
          .map((l) => (l.startsWith('+') ? mint(l) : l.startsWith('-') ? coral(l) : l))
          .join('\n'),
    );
  if (v.studio) add('  ' + bold('Dashboard') + '  ' + muted(plain(shortenHome(v.studio.path))));
  if (v.report && (v.action === 'report' || details))
    add('\n  ' + bold('Report') + '  ' + muted(plain(shortenHome(v.report))));
  if (v.profile) add('  ' + bold('Profile') + ' ' + muted(plain(shortenHome(v.profile.path))));
  if (!guided && overview && (v.scan || results.some((a) => a.result?.timing)))
    prose('Add --details for the full breakdown.', 2, muted);
  if (guided) return;
  if (v.actions?.length) {
    const all = v.action === 'inspect' || v.action === 'compare' || details;
    for (const a of v.actions.slice(0, all ? 10 : 1)) {
      add('');
      const tone = a.effect === 'apply' || a.effect === 'undo' ? amber : mint;
      for (const [i, part] of wrap(a.title, w - 9).entries())
        add((i ? '        ' : '  ' + muted('Next  ')) + tone(part));
      // Let the terminal soft-wrap the command. Hard line breaks break copy/paste.
      add('  ' + bold(plain(commandText(a))));
    }
  } else if (v.next) add('\n  ' + mint('→') + ' ' + bold(plain(v.next)));
}

export function render(v: View, details = false, guided = false) {
  const p = page(v, details, guided);
  if (v.summary && ((v.busy && v.action !== 'status') || (v.delivery && v.action === 'context')))
    p.prose(v.summary, 2, amber);
  if (v.check) checks(p);
  else if (v.compare) compareLines(v.compare, p);
  else if (v.size) size(p);
  else if (v.resources) resources(p);
  else if (v.scale) {
    // The answer first, then the table it comes from.
    summary(p);
    scale(p);
  } else if (v.noise) renderNoise(v.noise, p, p.w, details);
  else if (v.leaks) leaks(p);
  else if (v.regression && !details) regression(p);
  else message(p);
  // A verified change speaks first; that nothing was touched yet comes after it.
  if (v.size) p.add('');
  if (!p.win && !v.scale) summary(p);
  featuredTrial(p);
  if (p.win) {
    p.add('');
    summary(p);
  }
  context(p);
  project(p);
  scan(p);
  architecture(p);
  plan(p);
  trials(p);
  ending(p);
  const text = p.lines.join('\n') + '\n';
  // Sections add their own space. Two of them in a row leave one empty line, except inside a patch.
  const patch = v.diff ? text.indexOf(clean(v.diff).split('\n')[0]!) : text.length;
  return text.slice(0, patch).replace(/\n{3,}(?=.|$)/g, '\n\n') + text.slice(patch);
}
