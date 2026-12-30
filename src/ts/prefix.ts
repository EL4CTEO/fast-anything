import * as t from '@babel/types';
import type { Binding, NodePath } from '@babel/traverse';
import { code, edit, typedFile, type Unit, type NamedFunction } from './syntax.js';
import type { Rewrite } from '../model.js';

// `value.split(literal)[0]` builds every token and keeps one. A limit of 1 keeps
// the call, its receiver and its static type, and stops at the first delimiter.
// Other receivers see precisely the original call, including arguments.length.

function firstElement(node: t.Node) {
  return t.isMemberExpression(node) && node.computed && t.isNumericLiteral(node.property, { value: 0 });
}

// Only the first element of the result can ever be observed.
function onlyFirst(call: NodePath<t.CallExpression>, fn: NamedFunction, unit: Unit) {
  const parent = call.parentPath;
  if (firstElement(parent.node) && (parent.node as t.MemberExpression).object === call.node) return true;
  if (!parent.isVariableDeclarator() || parent.node.init !== call.node) return false;
  const id = parent.node.id;
  if (t.isArrayPattern(id)) {
    const item = id.elements[0];
    return (
      id.elements.length === 1 &&
      (t.isIdentifier(item) || (t.isAssignmentPattern(item) && t.isIdentifier(item.left)))
    );
  }
  if (!t.isIdentifier(id) || !parent.parentPath.isVariableDeclaration({ kind: 'const' })) return false;
  if (/\beval\b/.test(unit.text.slice(fn.path.node.start!, fn.path.node.end!))) return false;
  const binding = parent.scope.getBinding(id.name);
  return (
    !!binding?.constant &&
    binding.referencePaths.length > 0 &&
    binding.referencePaths.every(
      (ref) =>
        !!ref.parentPath &&
        firstElement(ref.parentPath.node) &&
        (ref.parentPath.node as t.MemberExpression).object === ref.node,
    )
  );
}

function annotation(node: t.Node) {
  const type = (node as t.Identifier).typeAnnotation;
  return t.isTSTypeAnnotation(type) ? type.typeAnnotation : undefined;
}

// `null` and `undefined` must already be narrowed away for the source to compile.
function stringType(type: t.TSType | undefined): boolean {
  if (t.isTSUnionType(type))
    return (
      type.types.some((item) => t.isTSStringKeyword(item)) &&
      type.types.every(
        (item) => t.isTSStringKeyword(item) || t.isTSNullKeyword(item) || t.isTSUndefinedKeyword(item),
      )
    );
  return t.isTSStringKeyword(type);
}

function stringList(type: t.TSType | undefined): boolean {
  if (t.isTSTypeOperator(type) && type.operator === 'readonly') type = type.typeAnnotation;
  if (t.isTSArrayType(type)) return t.isTSStringKeyword(type.elementType);
  return (
    t.isTSTypeReference(type) &&
    t.isIdentifier(type.typeName) &&
    /^(Readonly)?Array$/.test(type.typeName.name) &&
    type.typeArguments?.params.length === 1 &&
    t.isTSStringKeyword(type.typeArguments.params[0])
  );
}

// The expression is a list of strings: annotated as one, or split from a string.
function strings(path: NodePath, node: t.Node): boolean {
  if (t.isIdentifier(node)) {
    const binding = path.scope.getBinding(node.name);
    return !!binding && stringList(annotation(binding.identifier));
  }
  if (!t.isCallExpression(node) || !t.isMemberExpression(node.callee) || node.callee.computed) return false;
  const { object, property } = node.callee;
  if (!t.isIdentifier(object) || !t.isIdentifier(property, { name: 'split' })) return false;
  const binding = path.scope.getBinding(object.name);
  return !!binding && stringType(annotation(binding.identifier));
}

// In TypeScript require evidence of a string receiver so that the generated
// string methods and optional split limit will still type-check.
function typedString(binding: Binding) {
  const id = binding.identifier;
  if (id.typeAnnotation) return stringType(annotation(id));
  const path = binding.path;
  if (path.isVariableDeclarator()) {
    // Only a plain loop variable: no initializer and no destructuring.
    if (path.node.init || !t.isIdentifier(path.node.id)) return false;
    const loop = path.parentPath.parentPath;
    return !!loop?.isForOfStatement() && !loop.node.await && strings(loop, loop.node.right);
  }
  // A contextually typed callback: `lines.map((line) => ...)`.
  const callback = binding.scope.path;
  const call = callback.parentPath;
  if (
    binding.kind !== 'param' ||
    !callback.isFunction() ||
    callback.node.params[0] !== id ||
    !call?.isCallExpression() ||
    call.node.arguments[0] !== callback.node
  )
    return false;
  const method = call.node.callee;
  return (
    t.isMemberExpression(method) &&
    !method.computed &&
    t.isIdentifier(method.property) &&
    /^(map|filter|forEach|flatMap|some|every|find|findIndex)$/.test(method.property.name) &&
    strings(call, method.object)
  );
}

export type LiteralSplit = {
  path: NodePath<t.CallExpression>;
  delimiter: t.StringLiteral;
  name: string;
  guard: string;
};

// Check the whole file once, including aliases made outside the measured function.
// Parsed names also catch escaped identifiers and comments inside property reads.
const unsafeFiles = new WeakMap<Unit, boolean>();
const sensitive = new Set(['prototype', '__proto__', 'getPrototypeOf', 'eval']);
export function touchesSplitBuiltins(unit: Unit, fn: NamedFunction, regex = false) {
  // A read such as const Alias = RegExp can expose legacy capture state.
  if (regex && fn.path.scope.getProgramParent().hasGlobal('RegExp')) return true;
  const cached = unsafeFiles.get(unit);
  if (cached !== undefined) return cached;
  const program = fn.path.scope.getProgramParent().path.node;
  const unsafe = t.traverseFast(program, (node) => {
    if (t.isWithStatement(node)) return t.traverseFast.stop;
    if (t.isIdentifier(node) && sensitive.has(node.name)) return t.traverseFast.stop;
    if (t.isStringLiteral(node) && sensitive.has(node.value)) return t.traverseFast.stop;
    if (!t.isMemberExpression(node) && !t.isOptionalMemberExpression(node)) return;
    if (!t.isIdentifier(node.object)) return;
    if (node.computed && /^(String|Array|Object|Symbol)$/.test(node.object.name))
      return t.traverseFast.stop;
    if (node.object.name === 'Symbol' && t.isIdentifier(node.property, { name: 'split' }))
      return t.traverseFast.stop;
  });
  unsafeFiles.set(unit, unsafe);
  return unsafe;
}

// Collect the common evidence once for all consumers of a literal split.
export function literalSplits(unit: Unit, fn: NamedFunction) {
  const out: LiteralSplit[] = [];
  if (!unit.text.includes('.split') || touchesSplitBuiltins(unit, fn)) return out;
  fn.path.traverse({
    CallExpression(p) {
      const call = p.node;
      const member = call.callee;
      // Replacing a statement's first token with '(' can turn an automatic
      // semicolon boundary into a continuation of the preceding expression.
      if (p.findParent((x) => x.isExpressionStatement() && x.node.start === call.start)) return;
      if (
        !t.isMemberExpression(member) ||
        member.computed ||
        !t.isIdentifier(member.object) ||
        !t.isIdentifier(member.property, { name: 'split' }) ||
        call.arguments.length !== 1 ||
        call.typeArguments
      )
        return;
      const delimiter = call.arguments[0];
      // Inserting inside parentheses would create a comma expression.
      if (!t.isStringLiteral(delimiter) || !delimiter.value || delimiter.extra?.parenthesized) return;
      const binding = p.scope.getBinding(member.object.name);
      if (
        !binding?.constant ||
        binding.scope.path.isProgram() ||
        !['param', 'const', 'let', 'var'].includes(binding.kind)
      )
        return;
      if (p.scope.getBinding('undefined') || p.findParent((x) => x.isWithStatement())) return;
      if (typedFile.test(unit.file) && !typedString(binding)) return;
      // Avoid narrowing the fallback to never for a statically string parameter.
      // Keep the original call intact for any custom receiver, including proxies.
      const name = code(unit, member.object);
      const guard = typedFile.test(unit.file) ? '(' + name + ' as unknown)' : name;
      out.push({ path: p, name, guard, delimiter });
    },
  });
  return out;
}

export function prefix(unit: Unit, fn: NamedFunction, splits = literalSplits(unit, fn)) {
  const out: { source: string; rule: Rewrite }[] = [];
  for (const { path: p, name, guard, delimiter } of splits) {
    if (!onlyFirst(p, fn, unit)) continue;
    const call = p.node;
    const fast = name + '.split(' + code(unit, delimiter) + ', 1)';
    // In destructuring, V8 reports a different exception for a conditional
    // expression that fails to iterate. Keep the call as the initializer.
    const destructuring = p.parentPath.isVariableDeclarator() && t.isArrayPattern(p.parentPath.node.id);
    const tuple = typedFile.test(unit.file) ? ' as const' : '';
    const source = edit(
      unit,
      fn,
      destructuring
        ? [
            {
              start: delimiter.end!,
              end: delimiter.end!,
              text: ', ...(typeof ' + guard + " === 'string' ? [1]" + tuple + ' : []' + tuple + ')',
            },
          ]
        : [
            {
              start: call.start!,
              end: call.start!,
              text: '(typeof ' + guard + " === 'string' ? " + fast + ' : ',
            },
            { start: call.end!, end: call.end!, text: ')' },
          ],
    );
    if (source)
      out.push({
        source,
        rule: {
          id: 'split-prefix',
          strategy: 'algorithm',
          title: 'Stop splitting at the first ' + JSON.stringify(delimiter.value),
          line: call.loc!.start.line,
          reason:
            'Read only the first token of primitive strings. Keep the original call for other receivers.',
        },
      });
  }
  return out;
}
