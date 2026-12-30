import type { NodePath, Scope } from '@babel/traverse';
import * as t from '@babel/types';
import type { Rewrite } from '../model.js';
import { change, code, edit, typedFile, type NamedFunction, type Unit } from './syntax.js';

// Prove that *every* match needs the first literal. Only ordinary /g is accepted:
// case folding, Unicode sets and stateful sticky matches need different reasoning.
function marker(pattern: string) {
  const syntax = '^$\\.*+?()[]{}|/';
  let first = pattern[0];
  if (!first) return;
  let end = 1;
  if (first === '\\') {
    const escaped = pattern[1];
    if (!escaped) return;
    if (escaped === 'r') first = '\r';
    else if (escaped === 'n') first = '\n';
    else if (escaped === 't') first = '\t';
    else if (syntax.includes(escaped)) first = escaped;
    else return;
    end = 2;
  } else if (syntax.includes(first) || first < ' ' || first > '~') return;
  if (/[*?{]/.test(pattern[end] ?? '')) return;

  // An alternative inside a group after the marker is fine. One at the top
  // level could bypass it. Escaped parentheses and character classes don't nest.
  let depth = 0,
    inClass = false;
  for (let i = end; i < pattern.length; i++) {
    const c = pattern[i];
    if (c === '\\') i++;
    else if (inClass) inClass = c !== ']';
    else if (c === '[') inClass = true;
    else if (c === '(') depth++;
    else if (c === ')') depth--;
    else if (c === '|' && !depth) return;
  }
  if (!depth && !inClass) return first;
}

// The transformation relies on the standard string and RegExp methods.
const unsafeFiles = new WeakMap<Unit, boolean>();
const sensitive = new Set(['prototype', '__proto__', 'getPrototypeOf', 'eval']);
const methods = new Set(['replace', 'replaceAll', 'indexOf', 'exec']);

function keyName(node: t.Node | null | undefined, computed: boolean) {
  if (!computed && t.isIdentifier(node)) return node.name;
  if (t.isStringLiteral(node)) return node.value;
  if (t.isTemplateLiteral(node) && !node.expressions.length) return node.quasis[0]?.value.cooked;
}

function fixed(scope: Scope, node: t.Node | undefined) {
  if (t.isIdentifier(node)) {
    const binding = scope.getBinding(node.name);
    if (binding?.constant && binding.path.isVariableDeclarator()) return binding.path.node.init;
  }
  return node;
}

function methodKey(scope: Scope, key: t.Node | undefined, computed = true) {
  const value = computed ? fixed(scope, key) : key;
  // Symbol.replace and Symbol.match also participate in string replacement.
  if (t.isMemberExpression(value))
    return ['replace', 'match'].includes(keyName(value.property, value.computed) ?? '');
  return methods.has(keyName(value, computed) ?? '');
}

// The receiver of a write may be an alias of a built-in prototype. Only the
// property name is needed to rule out the edit, regardless of that alias.
function writesMethod(n: t.Node, scope: Scope) {
  const target = t.isAssignmentExpression(n)
    ? n.left
    : t.isUpdateExpression(n) || t.isUnaryExpression(n, { operator: 'delete' })
      ? n.argument
      : undefined;
  if (t.isMemberExpression(target) || t.isOptionalMemberExpression(target))
    return methodKey(scope, target.property, target.computed);
  if (!t.isCallExpression(n) || !t.isMemberExpression(n.callee)) return false;
  const { object, property, computed } = n.callee;
  const name = keyName(property, computed);
  if (name === '__defineGetter__') return methodKey(scope, n.arguments[0]);
  if (
    name === 'defineProperty' ||
    (t.isIdentifier(object, { name: 'Reflect' }) && (name === 'set' || name === 'deleteProperty'))
  )
    return methodKey(scope, n.arguments[1]);
  if (name !== 'assign' && name !== 'defineProperties') return false;
  return n.arguments.slice(1).some((arg) => {
    const source = fixed(scope, arg);
    return (
      t.isObjectExpression(source) &&
      source.properties.some(
        (prop) => !t.isSpreadElement(prop) && methodKey(scope, prop.key, prop.computed),
      )
    );
  });
}

function touchesBuiltins(unit: Unit, fn: NamedFunction) {
  const known = unsafeFiles.get(unit);
  if (known !== undefined) return known;
  let unsafe = false;
  fn.path.scope.getProgramParent().path.traverse({
    enter(path) {
      const n = path.node;
      if (
        sensitive.has(keyName(n, false) ?? '') ||
        writesMethod(n, path.scope) ||
        ((t.isMemberExpression(n) || t.isOptionalMemberExpression(n)) &&
          t.isIdentifier(n.object) &&
          ((n.computed && /^(String|RegExp|Object|Symbol)$/.test(n.object.name)) ||
            (n.object.name === 'Symbol' && t.isIdentifier(n.property, { name: 'replace' }))))
      ) {
        unsafe = true;
        path.stop();
      }
    },
  });
  unsafeFiles.set(unit, unsafe);
  return unsafe;
}

// A custom receiver can return any value. V8 quotes the original expression in
// errors from destructuring, iteration and calls. Even a nested conditional can
// change that message, e.g. when spreading (text.replace(...) ?? null).
function namedInError(call: NodePath<t.CallExpression>) {
  let p: NodePath | null = call;
  while (p && !p.isStatement() && !p.isFunction()) {
    const parent = p.parent;
    if (
      p.key === 'callee' ||
      p.key === 'tag' ||
      t.isSpreadElement(parent) ||
      t.isYieldExpression(parent, { delegate: true }) ||
      (t.isForOfStatement(parent) && p.key === 'right') ||
      (t.isVariableDeclarator(parent) && t.isPattern(parent.id)) ||
      ((t.isAssignmentExpression(parent) || t.isAssignmentPattern(parent)) && t.isPattern(parent.left))
    )
      return true;
    p = p.parentPath;
  }
  return false;
}

export function skipReplacement(unit: Unit, fn: NamedFunction) {
  const out: { source: string; rule: Rewrite }[] = [];
  // Every accepted literal ends in /g. The property name, on the other
  // hand, may be escaped or separated from its dot by a comment.
  if (!code(unit, fn.path.node).includes('/g')) return out;
  const typed = typedFile.test(unit.file);
  fn.path.traverse({
    Function(p) {
      p.skip();
    },
    CallExpression(p) {
      const call = p.node;
      const member = call.callee;
      if (
        !t.isMemberExpression(member) ||
        member.computed ||
        !t.isIdentifier(member.object) ||
        !t.isIdentifier(member.property) ||
        !['replace', 'replaceAll'].includes(member.property.name) ||
        call.typeArguments ||
        call.arguments.length !== 2 ||
        p.parentPath.isConditionalExpression()
      )
        return;

      // Skipping an argument must not suppress a getter or other user code. A shared
      // RegExp also has observable lastIndex and could have escaped on a prior call.
      const [pattern, replacement] = call.arguments;
      if (
        !t.isRegExpLiteral(pattern, { flags: 'g' }) ||
        !(
          t.isStringLiteral(replacement) ||
          t.isArrowFunctionExpression(replacement) ||
          t.isFunctionExpression(replacement)
        )
      )
        return;
      const required = marker(pattern.pattern);
      if (!required) return;
      const input = p.scope.getBinding(member.object.name);
      if (
        !input?.constant ||
        input.scope !== fn.path.scope ||
        !['param', 'const', 'let'].includes(input.kind)
      )
        return;
      const type = input.identifier.typeAnnotation;
      if (typed && !(t.isTSTypeAnnotation(type) && t.isTSStringKeyword(type.typeAnnotation))) return;

      // Starting a statement with '(' can turn an automatic semicolon boundary into a call.
      if (
        namedInError(p) ||
        p.findParent(
          (a) => a.isWithStatement() || (a.isExpressionStatement() && a.node.start === call.start),
        ) ||
        touchesBuiltins(unit, fn)
      )
        return;
      const name = code(unit, member.object);
      const guard = typed ? '(' + name + ' as unknown)' : name;
      const test = `typeof ${guard} === 'string' && ${name}.indexOf(${JSON.stringify(required)}) < 0`;
      const patch = change(call, `(${test} ? ${name} : ${code(unit, call)})`);
      const source = edit(unit, fn, [patch]);
      if (source)
        out.push({
          source,
          rule: {
            id: 'skip-replacement',
            strategy: 'algorithm',
            title: 'Skip impossible replacements in ' + name,
            line: call.loc!.start.line,
            reason:
              'Every match needs ' +
              JSON.stringify(required) +
              '. Return the original string when that character is absent. Keep the replacement for possible matches and custom receivers.',
          },
        });
    },
  });
  return out;
}
