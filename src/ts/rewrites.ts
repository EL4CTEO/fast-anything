import { readFileSync, statSync } from 'node:fs';
import * as t from '@babel/types';
import { protectedSource } from '../languages.js';
import { safe } from '../workspace.js';
import type { Rewrite, Scan, SymbolRef } from '../model.js';
import { symbolId, wholeFile } from '../meta.js';
import {
  findFunction,
  functionName,
  parseProgram,
  parseUnit,
  scriptFile,
  type NamedFunction,
  type Unit,
} from './syntax.js';
import { parsePairs } from './pairs.js';
import { splitRemainder } from './split.js';
import { lookupJoin } from './lookup.js';
import { membership } from './membership.js';
import { readonlyMembership, reuseConstructor } from './loop.js';
import { advanced } from './advanced.js';
import { memory } from './memory.js';
import { stringScan } from './string-scan.js';
import { literalSplits, prefix } from './prefix.js';
import { splitResults } from './split-results.js';
import { tokenPass } from './token-pass.js';
import { skipReplacement } from './skip-replacement.js';
import { dateFormat } from './intl.js';

// Necessary syntax for at least one rule, not evidence that an edit is safe. Run
// the same scope and binding checks as transform() whenever it is present.
const local = new Set(['includes', 'indexOf', 'concat']);
// Even when a membership lookup delegates to an external helper, the
// immediate callback is local. Token passes also require a map arrow.
const arrows = new Set([
  'map',
  'filter',
  'some',
  'every',
  'find',
  'findIndex',
  'flatMap',
  'reduce',
  'sort',
  'toSorted',
]);
function possible(node: t.Node) {
  if (t.isCallExpression(node)) {
    const c = node.callee;
    if (!t.isMemberExpression(c) || c.computed || !t.isIdentifier(c.property)) return false;
    const name = c.property.name;
    if (name === 'split' || t.isNewExpression(c.object)) return true;
    if (arrows.has(name)) return t.isArrowFunctionExpression(node.arguments[0]);
    return (
      t.isIdentifier(c.object) &&
      (local.has(name) ||
        ((name === 'replace' || name === 'replaceAll') &&
          t.isRegExpLiteral(node.arguments[0], { flags: 'g' })))
    );
  }
  // Loop growth copies an existing array or object, or calls concat above.
  if (t.isArrayExpression(node)) return node.elements.length > 1 && t.isSpreadElement(node.elements[0]);
  if (t.isObjectExpression(node))
    return node.properties.length === 2 && t.isSpreadElement(node.properties[0]);
  // The string scan advances two cursors in a while loop.
  return (
    t.isWhileStatement(node) &&
    t.isLogicalExpression(node.test, { operator: '&&' }) &&
    t.isBlockStatement(node.body) &&
    t.isIfStatement(node.body.body[0])
  );
}

// Build scopes only for files with a possible edit in a requested function.
// Nested expressions can also be edited by an enclosing function. Preserve
// every name for findFunction to resolve ambiguous or overlapping ranges.
function candidates(ast: t.File, targets: Scan['hot']) {
  const all = targets.some((h) => h.symbol.name === wholeFile);
  const names = new Set(targets.map((h) => h.symbol.name.split('.').at(-1)));
  const active: t.Function[] = [];
  const found = new Set<t.Function>();
  t.traverse(ast, {
    enter(node, parents) {
      if (t.isFunction(node)) {
        const name = functionName(node, parents.at(-1)?.node);
        if (name && (all || names.has(name))) active.push(node);
      }
      if (active.length && !found.has(active.at(-1)!) && possible(node))
        for (const fn of active) found.add(fn);
    },
    exit(node) {
      if (node === active.at(-1)) active.pop();
    },
  });
  return found;
}

function suggestions(unit: Unit, target: SymbolRef, root?: string, only?: Set<t.Function>) {
  if (target.name !== wholeFile) {
    const fn = findFunction(unit, target);
    return fn && (!only || only.has(fn.path.node)) ? unique(ofFunction(unit, fn, root)) : [];
  }
  // A --whole run times no function, so every one in the file may hold the edit. A function
  // inside another one finds the same edit as the outer one: keep the innermost.
  const byAddress = new Map<string, Edit>();
  for (const fn of unit.functions) {
    if (only && !only.has(fn.path.node)) continue;
    for (const e of unique(ofFunction(unit, fn, root))) byAddress.set(e.rule.id + '@' + e.rule.line, e);
  }
  return [...byAddress.values()];
}

type Edit = ReturnType<typeof ofFunction>[number];
function ofFunction(unit: Unit, fn: NamedFunction, root?: string) {
  const splits = literalSplits(unit, fn);
  return [
    ...membership(unit, fn),
    ...readonlyMembership(unit, fn),
    ...lookupJoin(unit, fn),
    ...parsePairs(unit, fn),
    ...splitRemainder(unit, fn),
    ...reuseConstructor(unit, fn),
    ...dateFormat(unit, fn),
    ...advanced(unit, fn),
    ...memory(unit, fn),
    ...stringScan(unit, fn),
    ...prefix(unit, fn, splits),
    ...splitResults(unit, fn, splits),
    ...tokenPass(unit, fn, root),
    ...skipReplacement(unit, fn),
  ];
}

function unique(edits: Edit[]) {
  // Saved edits use (rule id, line) as their address. Do not select one
  // arbitrarily when several expressions on the same line have that address.
  if (edits.length < 2) return edits;
  const keys = edits.map((e) => e.rule.id + '@' + e.rule.line);
  const once = new Map<string, boolean>();
  for (const key of keys) once.set(key, !once.has(key));
  return edits.filter((_, i) => once.get(keys[i]!));
}

// Parse a measured source at most once per scan. Syntax outside the parser's
// grammar still gets profiled and remains available to a human or agent.
export function catalog(scan: Scan, root: string) {
  const groups = new Map<string, typeof scan.hot>();
  for (const h of scan.hot) {
    if (!h.known || !scriptFile.test(h.symbol.file) || protectedSource(h.symbol.file)) continue;
    if (
      !h.self &&
      !h.calls &&
      h.symbol.name !== wholeFile &&
      !scan.issues.some((f) => f.targets.some((t) => symbolId(t) === symbolId(h.symbol)))
    )
      continue;
    const list = groups.get(h.symbol.file) ?? [];
    list.push(h);
    groups.set(h.symbol.file, list);
  }
  let budget = 8_000_000;
  for (const [file, list] of groups) {
    try {
      const path = safe(root, file),
        size = statSync(path).size;
      if (size > Math.min(1_000_000, budget)) continue;
      budget -= size;
      const text = readFileSync(path, 'utf8');
      const ast = parseProgram(file, text);
      const only = candidates(ast, list);
      if (!only.size) continue;
      const unit = parseUnit(file, text, ast);
      for (const h of list) {
        const matches = suggestions(unit, h.symbol, root, only).map((m) => m.rule);
        if (matches.length) h.rewrites = matches;
      }
    } catch {
      continue;
    }
  }
}

export function transform(text: string, target: SymbolRef, rule?: Rewrite, root?: string) {
  try {
    const unit = parseUnit(target.file, text);
    const result = suggestions(unit, target, root).find(
      (item) => !rule || (item.rule.id === rule.id && item.rule.line === rule.line),
    );
    if (result) {
      parseUnit(target.file, result.source);
      return result;
    }
  } catch {
    /* no automatic edit on incomplete or unsupported syntax */
  }
}
