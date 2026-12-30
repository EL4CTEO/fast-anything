import type { NodePath, Binding } from '@babel/traverse';
import * as t from '@babel/types';
import { change, code, edit, type NamedFunction, type Unit, type Update } from './syntax.js';
import type { Rewrite } from '../model.js';

type Use = { call: NodePath<t.CallExpression>; op: 'includes' | 'indexOf' | 'push' };
type Patch = { rule: Rewrite; source: string };

export function repeated(path: NodePath, within: NodePath) {
  for (let scope: NodePath | null = path.parentPath; scope && scope !== within; scope = scope.parentPath) {
    if (scope.isLoop()) return true;
    if (scope.isFunction()) {
      const invocation = scope.parentPath;
      if (!invocation?.isCallExpression()) return false;
      const c = invocation.node.callee;
      if (
        t.isMemberExpression(c) &&
        !c.computed &&
        t.isIdentifier(c.property) &&
        [
          'filter',
          'map',
          'some',
          'every',
          'find',
          'findIndex',
          'findLast',
          'findLastIndex',
          'flatMap',
          'reduce',
          'reduceRight',
          'forEach',
          'sort',
          'toSorted',
        ].includes(c.property.name)
      )
        return true;
      return false;
    }
  }
  return false;
}

function method(ref: NodePath): Use | undefined {
  const member = ref.parentPath;
  if (
    !member?.isMemberExpression() ||
    member.node.object !== ref.node ||
    member.node.computed ||
    !t.isIdentifier(member.node.property)
  )
    return;
  const op = member.node.property.name;
  if (op !== 'includes' && op !== 'push' && op !== 'indexOf') return;
  const call = member.parentPath;
  if (
    !call.isCallExpression() ||
    call.node.callee !== member.node ||
    call.node.arguments.length !== 1 ||
    !t.isExpression(call.node.arguments[0])
  )
    return;
  if (op === 'push' && !call.parentPath.isExpressionStatement()) return;
  return { call, op };
}

// indexOf returns the first matching position under strict equality. Converting
// a *membership* comparison to Set.has is valid only when NaN is excluded
// and the input cannot contain holes. An observed numeric index must stay intact.
function polarity(call: NodePath<t.CallExpression>) {
  const binary = call.parentPath;
  if (!binary.isBinaryExpression() || binary.node.left !== call.node) return;
  const right = binary.node.right,
    op = binary.node.operator;
  if (t.isNumericLiteral(right, { value: 0 })) {
    if (op === '>=') return 'positive';
    if (op === '<') return 'negative';
  }
  if (t.isUnaryExpression(right, { operator: '-' }) && t.isNumericLiteral(right.argument, { value: 1 })) {
    if (op === '!==' || op === '!=' || op === '>') return 'positive';
    if (op === '===' || op === '==' || op === '<=') return 'negative';
  }
}

function dense(node: t.Node | undefined | null, scope: NodePath): boolean {
  if (t.isArrayExpression(node)) return node.elements.every((e) => e !== null && !t.isSpreadElement(e));
  if (!t.isCallExpression(node) || !t.isMemberExpression(node.callee) || node.callee.computed) return false;
  const { object, property } = node.callee;
  if (!t.isIdentifier(property)) return false;
  if (
    t.isIdentifier(object, { name: 'Object' }) &&
    !scope.scope.getBinding('Object') &&
    ['values', 'keys', 'entries'].includes(property.name)
  )
    return true;
  if (
    t.isIdentifier(object, { name: 'Array' }) &&
    !scope.scope.getBinding('Array') &&
    property.name === 'from'
  )
    return true;
  return ['filter', 'map', 'flatMap', 'slice'].includes(property.name) && dense(object, scope);
}
export function localName(unit: Unit, prefix: string) {
  // Babel records decoded names across nested bindings and free references.
  // An escaped identifier can shadow a generated local without spelling it out.
  const program = unit.functions[0]?.path.scope.getProgramParent();
  let index = 0,
    local = prefix;
  while (unit.text.includes(local) || program?.hasReference(local) || program?.hasGlobal(local))
    local = prefix + ++index;
  return local;
}
export function indent(unit: Unit, pos: number) {
  return unit.text.slice(unit.text.lastIndexOf('\n', pos - 1) + 1, pos).match(/^\s*/)?.[0] ?? '';
}
function argumentsOf(unit: Unit, call: t.CallExpression) {
  return unit.text.slice(call.callee.end!, call.end!);
}
function elementType(unit: Unit, id: t.Identifier): string | undefined {
  if (!id.typeAnnotation) return '';
  if (!t.isTSTypeAnnotation(id.typeAnnotation)) return;
  const type = id.typeAnnotation.typeAnnotation;
  if (t.isTSArrayType(type)) return '<' + code(unit, type.elementType) + '>';
  if (
    t.isTSTypeReference(type) &&
    t.isIdentifier(type.typeName, { name: 'Array' }) &&
    type.typeArguments?.params.length === 1
  )
    return code(unit, type.typeArguments);
}

function proposed(
  unit: Unit,
  fn: NamedFunction,
  p: NodePath<t.VariableDeclarator>,
  binding: Binding,
): Patch | undefined {
  const id = p.node.id,
    init = p.node.init;
  const decl = p.parentPath;
  if (
    !t.isIdentifier(id) ||
    !init ||
    !decl.isVariableDeclaration() ||
    decl.node.kind !== 'const' ||
    !decl.parentPath.isBlockStatement() ||
    decl.node.declarations.length !== 1 ||
    !binding.constant ||
    p.scope.getBinding('Set') ||
    !dense(init, p)
  )
    return;
  const type = elementType(unit, id);
  if (type === undefined) return;
  const empty = t.isArrayExpression(init) && init.elements.length === 0;
  let returned = false;
  const uses: Use[] = [];
  for (const ref of binding.referencePaths) {
    if (ref.node.start! < p.node.end!) return;
    if (
      ref.parentPath?.isReturnStatement() &&
      ref.parentPath.parentPath === decl.parentPath &&
      decl.parentPath.node.body.at(-1) === ref.parentPath.node
    ) {
      returned = true;
      continue;
    }
    const action = method(ref);
    if (!action) return;
    uses.push(action);
  }
  const lookup = uses.filter((x) => x.op !== 'push'),
    writes = uses.filter((x) => x.op === 'push');
  if (!lookup.some((x) => repeated(x.call, decl.parentPath)) || empty !== !!writes.length) return;
  const index = lookup.some((x) => x.op === 'indexOf');
  if (index && (writes.length || lookup.some((x) => x.op === 'includes') || p.scope.getBinding('Number')))
    return;
  // A callback can be retained or suspended until after the caller has
  // mutated the returned array. A private side index would then be stale.
  if (returned && (!empty || uses.some(({ call }) => call.getFunctionParent() !== fn.path))) return;
  const changes: Update[] = [];
  const name = returned ? localName(unit, id.name + 'Index') : id.name;
  const nl = unit.text.includes('\r\n') ? '\r\n' : '\n';
  if (returned) {
    // A parallel index preserves the original array, including -0 and duplicates.
    const at = decl.node.end!;
    changes.push({
      start: at,
      end: at,
      text: nl + indent(unit, decl.node.start!) + 'const ' + name + ' = new Set' + type + '();',
    });
  } else {
    if (id.typeAnnotation) changes.push(change(id.typeAnnotation, ''));
    let contents = empty ? '' : code(unit, init);
    if (index) contents += '.' + 'filter(value => !Number.isNaN(value))';
    changes.push(change(init, 'new Set' + type + '(' + contents + ')'));
  }
  for (const { call, op } of uses) {
    const callee = call.node.callee;
    if (!t.isMemberExpression(callee)) return;
    if (op === 'indexOf') {
      const kind = polarity(call);
      if (!kind) return;
      const expr = (kind === 'negative' ? '!' : '') + name + '.has' + argumentsOf(unit, call.node);
      changes.push(change(call.parentPath.node, expr));
    } else if (op === 'push' && returned) {
      const arg = call.node.arguments[0],
        stmt = call.parentPath;
      if (!t.isIdentifier(arg) || !call.scope.getBinding(arg.name) || !stmt.isExpressionStatement()) return;
      const old = code(unit, stmt.node),
        statement = name + '.add(' + arg.name + ');';
      const pad = indent(unit, stmt.node.start!);
      if (stmt.parentPath.isBlockStatement()) changes.push(change(stmt.node, statement + nl + pad + old));
      else if (stmt.parentPath.isIfStatement() || stmt.parentPath.isLoop())
        changes.push(change(stmt.node, '{ ' + statement + ' ' + old + ' }'));
      else return;
    } else {
      changes.push(change(callee.property, op === 'push' ? 'add' : 'has'));
      if (returned) changes.push(change(callee.object, name));
    }
  }
  const source = edit(unit, fn, changes);
  if (!source) return;
  const reason = index
    ? 'Build a lookup set once. Exclude NaN to preserve indexOf equality.'
    : returned
      ? 'Track membership in a side set while returning the original ordered array.'
      : 'Use a Set for repeated membership checks. The local collection never escapes.';
  return {
    source,
    rule: {
      id: 'membership',
      strategy: 'algorithm',
      title: 'Index repeated searches in ' + id.name,
      reason,
      line: id.loc?.start.line ?? fn.line,
    },
  };
}

const unsafeMembership = new WeakMap<Unit, boolean>();
const sensitive = new Set(['prototype', '__proto__', 'getPrototypeOf', 'eval', 'globalThis']);
const builtins = new Set(['Set', 'Array', 'Object', 'Number', 'Symbol']);

// Direct eval or a with scope can bypass binding analysis. Prototype
// overrides elsewhere in the module can change either side of the edit.
function unsafeEnvironment(unit: Unit, fn: NamedFunction) {
  const cached = unsafeMembership.get(unit);
  if (cached !== undefined) return cached;
  const program = fn.path.scope.getProgramParent().path.node;
  const unsafe = t.traverseFast(program, (n) => {
    if (t.isWithStatement(n)) return t.traverseFast.stop;
    if (t.isIdentifier(n) && sensitive.has(n.name)) return t.traverseFast.stop;
    if (t.isStringLiteral(n) && sensitive.has(n.value)) return t.traverseFast.stop;
    if (t.isAssignmentExpression(n) && t.isIdentifier(n.left) && builtins.has(n.left.name))
      return t.traverseFast.stop;
    if (!t.isMemberExpression(n) && !t.isOptionalMemberExpression(n)) return;
    if (!t.isIdentifier(n.object)) return;
    if (n.computed && builtins.has(n.object.name)) return t.traverseFast.stop;
    if (
      ['window', 'global', 'self'].includes(n.object.name) &&
      (n.computed || (t.isIdentifier(n.property) && builtins.has(n.property.name)))
    )
      return t.traverseFast.stop;
    if (n.object.name === 'Number' && t.isIdentifier(n.property, { name: 'isNaN' }))
      return t.traverseFast.stop;
  });
  unsafeMembership.set(unit, unsafe);
  return unsafe;
}

export function membership(unit: Unit, fn: NamedFunction) {
  const found: Patch[] = [];
  fn.path.traverse({
    VariableDeclarator(p) {
      if (!t.isIdentifier(p.node.id) || p.getFunctionParent() !== fn.path) return;
      const b = p.scope.getBinding(p.node.id.name);
      if (!b || b.path !== p) return;
      const solution = proposed(unit, fn, p, b);
      if (solution) found.push(solution);
    },
  });
  return found.length && unsafeEnvironment(unit, fn) ? [] : found;
}
