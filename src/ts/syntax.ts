import { parse, type ParserOptions } from '@babel/parser';
import traverse, { type NodePath } from '@babel/traverse';
import * as t from '@babel/types';
import type { SymbolRef } from '../model.js';

export const scriptFile = /\.[cm]?[jt]sx?$/i;
export const typedFile = /\.[cm]?tsx?$/i;
export type FunctionPath = NodePath<t.Function>;
export type NamedFunction = { name: string; line: number; end: number; path: FunctionPath };
export type Unit = {
  file: string;
  text: string;
  functions: NamedFunction[];
  comments: { start: number; end: number }[];
};
export type Update = { start: number; end: number; text: string };

export function code(unit: Unit, node: t.Node) {
  if (node.start == null || node.end == null) throw new Error('Missing source range');
  return unit.text.slice(node.start, node.end);
}

export function functionName(node: t.Function, parent: t.Node | undefined) {
  if (t.isFunctionDeclaration(node) && node.id) return node.id.name;
  if (t.isObjectMethod(node) || t.isClassMethod(node) || t.isClassPrivateMethod(node)) {
    if (t.isIdentifier(node.key) && !node.computed) return node.key.name;
    if (t.isPrivateName(node.key)) return '#' + node.key.id.name;
    return;
  }
  if (t.isVariableDeclarator(parent) && t.isIdentifier(parent.id)) return parent.id.name;
  if (
    (t.isClassProperty(parent) || t.isObjectProperty(parent)) &&
    t.isIdentifier(parent.key) &&
    !parent.computed
  )
    return parent.key.name;
  if (
    t.isAssignmentExpression(parent) &&
    t.isMemberExpression(parent.left) &&
    !parent.left.computed &&
    t.isIdentifier(parent.left.property)
  )
    return parent.left.property.name;
  if (t.isFunctionExpression(node) && node.id) return node.id.name;
}

// Keep source offsets rather than reprinting the file. Comments, formatting,
// line endings and all bytes outside the selected edits stay with the author.
export function parseProgram(file: string, text: string) {
  const plugins: NonNullable<ParserOptions['plugins']> = ['decorators-legacy'];
  if (typedFile.test(file)) plugins.push('typescript');
  if (/\.[jt]sx$|\.[cm]?js$/i.test(file)) plugins.push('jsx');
  return parse(text, {
    sourceFilename: file,
    sourceType: 'unambiguous',
    plugins,
    allowReturnOutsideFunction: true,
  });
}

export function parseUnit(file: string, text: string, ast = parseProgram(file, text)): Unit {
  const functions: NamedFunction[] = [];
  traverse(ast, {
    Function(path) {
      const name = functionName(path.node, path.parentPath?.node);
      const { loc } = path.node;
      if (name && loc) functions.push({ name, line: loc.start.line, end: loc.end.line, path });
    },
  });
  return {
    file,
    text,
    functions,
    comments: (ast.comments ?? []).map((c) => ({ start: c.start!, end: c.end! })),
  };
}

export function findFunction(unit: Unit, ref: SymbolRef) {
  const name = ref.name.split('.').at(-1);
  const all = unit.functions.filter((node) => node.name === name);
  const extent = all.filter((fn) => fn.line <= ref.line && fn.end >= ref.line);
  if (extent.length === 1) return extent[0];
  if (!ref.line && all.length === 1) return all[0];
  return all.length === 1 && Math.abs(all[0]!.line - ref.line) <= 2 ? all[0] : undefined;
}

export function change(node: t.Node, text: string): Update {
  if (node.start == null || node.end == null) throw new Error('Missing edit range');
  return { start: node.start, end: node.end, text };
}
export function edit(unit: Unit, fn: NamedFunction, updates: Update[]) {
  let result = unit.text;
  let boundary = fn.path.node.end!;
  for (const patch of updates.toSorted((a, b) => b.start - a.start)) {
    if (patch.start < fn.path.node.start! || patch.end > boundary || patch.start > patch.end) return;
    if (
      unit.comments.some(
        (c) =>
          c.start < patch.end &&
          patch.start < c.end &&
          !patch.text.includes(unit.text.slice(c.start, c.end)),
      )
    )
      return;
    result = result.slice(0, patch.start) + patch.text + result.slice(patch.end);
    boundary = patch.start;
  }
  return result;
}
