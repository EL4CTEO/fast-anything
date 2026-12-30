import { symbolId, wholeFile } from '../meta.js';
import type { Attempt, Search, SymbolRef } from '../model.js';

type Scope = { focus: SymbolRef; additional?: { focus: SymbolRef }[] };

function sites(scopes: Scope[]) {
  const keys = new Map<string, string>();
  for (const scope of scopes) {
    for (const { focus } of [scope, ...(scope.additional ?? [])]) {
      if ([wholeFile, '[stdin]', '(module)', '<module>'].includes(focus.name)) continue;
      keys.set(symbolId(focus), focus.file);
    }
  }
  return keys;
}

// Count source functions once across retries and overlapping bundles.
// The final hand-off is a draft. It has consumed no verification trial.
export function searchCoverage(plans: Scope[], attempts: Attempt[]): Search['coverage'] {
  const planned = sites(plans);
  if (!planned.size) return;
  const trials = attempts.filter((a) => a.implementation === 'builtin');
  const tried = sites(trials);
  const replayed = new Set<string>();
  for (const trial of trials) {
    for (const { result } of [trial, ...(trial.previous ?? [])]) {
      if (result?.level !== 'replay') continue;
      for (const target of result.replay?.targets ?? []) {
        const { recorded, generated, provided } = target.counts;
        if (tried.has(target.source) && (recorded > 0 || generated > 0 || (provided ?? 0) > 0))
          replayed.add(target.source);
      }
    }
  }
  return {
    plannedFunctions: planned.size,
    plannedFiles: new Set(planned.values()).size,
    triedFunctions: tried.size,
    triedFiles: new Set(tried.values()).size,
    replayedFunctions: replayed.size,
  };
}

export function coverageText(c: NonNullable<Search['coverage']>) {
  return (
    'Tried ' +
    c.triedFunctions +
    ' of ' +
    c.plannedFunctions +
    (c.plannedFunctions === 1 ? ' planned function' : ' planned functions') +
    ' in ' +
    c.triedFiles +
    ' of ' +
    c.plannedFiles +
    (c.plannedFiles === 1 ? ' file' : ' files') +
    '. Functions with replay evidence · ' +
    c.replayedFunctions +
    '.'
  );
}
