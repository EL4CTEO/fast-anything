import * as t from '@babel/types';
import type { NodePath } from '@babel/traverse';
import type { Rewrite } from '../model.js';
import { change, code, edit, typedFile, type Unit, type NamedFunction, type Update } from './syntax.js';
import { repeated, indent, localName } from './membership.js';
type Patch = { source: string; rule: Rewrite };
export function localEdit(unit: Unit, fn: NamedFunction, statement: string, changes: Update[]) {
  const body = fn.path.node.body;
  // Default parameters run outside the scope of declarations in the body.
  if (changes.some((change) => change.start < body.start! || change.end > body.end!)) return;
  const nl = unit.text.includes('\r\n') ? '\r\n' : '\n';
  if (t.isBlockStatement(body)) {
    const first = body.body[0];
    if (!first) return;
    const pad = indent(unit, first.start!);
    const before = unit.text.slice(unit.text.lastIndexOf('\n', first.start! - 1) + 1, first.start!);
    const singleLine = before.trim() !== '' && first.loc?.start.line === body.loc?.start.line;
    const block = singleLine ? statement + ' ' : statement.replaceAll('\n', nl + pad) + nl + pad;
    return edit(unit, fn, [...changes, { start: first.start!, end: first.start!, text: block }]);
  }
  if (!t.isArrowFunctionExpression(fn.path.node)) return;
  // Only wrap concise, unparenthesized arrow bodies. Preserve directives and
  // parenthesized expressions rather than guessing where to move a close paren.
  if (body.extra?.parenthesized || unit.text.slice(body.end!, fn.path.node.end!).trim()) return;
  const pad = indent(unit, fn.path.node.start!),
    inner = pad + '  ';
  return edit(unit, fn, [
    ...changes,
    { start: body.end!, end: body.end!, text: ';' + nl + pad + '}' },
    {
      start: body.start!,
      end: body.start!,
      text: '{' + nl + inner + statement.replaceAll('\n', nl + inner) + nl + inner + 'return ',
    },
  ]);
}

function constant(node: t.Node): boolean {
  if (
    t.isStringLiteral(node) ||
    t.isNumericLiteral(node) ||
    t.isBooleanLiteral(node) ||
    t.isNullLiteral(node)
  )
    return true;
  if (t.isTemplateLiteral(node)) return node.expressions.length === 0;
  if (t.isObjectExpression(node))
    return node.properties.every(
      (p) => t.isObjectProperty(p) && !p.computed && !p.shorthand && constant(p.value),
    );
  if (t.isArrayExpression(node)) return node.elements.every((e) => !!e && constant(e));
  return false;
}

const intl: Record<string, string[]> = {
  NumberFormat: ['format', 'formatToParts'],
  DateTimeFormat: ['format', 'formatToParts'],
  Collator: ['compare'],
  RelativeTimeFormat: ['format', 'formatToParts'],
  ListFormat: ['format', 'formatToParts'],
  PluralRules: ['select'],
};
// A `const` that holds one literal says the same as the literal written in place.
function fixed(p: NodePath, node: t.Node): t.Node {
  if (!t.isIdentifier(node)) return node;
  const binding = p.scope.getBinding(node.name);
  const decl = binding?.kind === 'const' ? binding.path.node : undefined;
  const init = t.isVariableDeclarator(decl) && t.isIdentifier(decl.id) ? decl.init : undefined;
  return init && (t.isStringLiteral(init) || t.isNumericLiteral(init) || t.isBooleanLiteral(init))
    ? init
    : node;
}
// Require a fixed constructor, no shadowing and an immediately invoked method.
// Caching per function invocation avoids retaining locales or data between requests.
function constructorKind(p: NodePath<t.NewExpression>) {
  const node = p.node;
  const member = p.parentPath;
  if (
    !member.isMemberExpression() ||
    member.node.object !== node ||
    member.node.computed ||
    !t.isIdentifier(member.node.property)
  )
    return;
  if (!member.parentPath.isCallExpression() || member.parentPath.node.callee !== member.node) return;
  const method = member.node.property.name;
  const args = node.arguments;
  if (t.isIdentifier(node.callee, { name: 'RegExp' }) && !p.scope.getBinding('RegExp')) {
    if (!['test', 'exec'].includes(method) || !args[0] || args.length > 2) return;
    if (!t.isStringLiteral(fixed(p, args[0]))) return;
    const flags = args[1] && fixed(p, args[1]);
    if (flags && (!t.isStringLiteral(flags) || /[gy]/.test(flags.value))) return;
    return 'RegExp';
  }
  if (
    !t.isMemberExpression(node.callee) ||
    node.callee.computed ||
    !t.isIdentifier(node.callee.object, { name: 'Intl' }) ||
    p.scope.getBinding('Intl')
  )
    return;
  const key = node.callee.property;
  if (!t.isIdentifier(key) || !Object.hasOwn(intl, key.name) || !intl[key.name]?.includes(method)) return;
  if (args.length > 2 || !args.every((arg) => constant(fixed(p, arg)))) return;
  return 'Intl.' + key.name;
}
export function reuseConstructor(unit: Unit, fn: NamedFunction) {
  const out: Patch[] = [];
  fn.path.traverse({
    NewExpression(p) {
      if (!repeated(p, fn.path)) return;
      const kind = constructorKind(p);
      if (!kind) return;
      const name = localName(unit, kind === 'RegExp' ? 'pattern' : 'formatter');
      const type = /\.[cm]?tsx?$/i.test(unit.file) ? ': ' + kind + ' | undefined' : '';
      const source = localEdit(unit, fn, 'let ' + name + type + ';', [
        change(p.node, '(' + name + ' ??= ' + code(unit, p.node) + ')'),
      ]);
      if (!source) return;
      out.push({
        source,
        rule: {
          id: 'reuse-constructor',
          strategy: 'cache',
          title: 'Reuse ' + kind + ' inside the loop',
          line: p.node.loc!.start.line,
          reason: 'Construct the same ' + kind + ' lazily once per call, with no cross-request state.',
        },
      });
    },
  });
  return out;
}

export function readonlyArray(id: t.Identifier) {
  const annotation = id.typeAnnotation;
  if (!t.isTSTypeAnnotation(annotation)) return false;
  const tnode = annotation.typeAnnotation;
  return (
    (t.isTSTypeOperator(tnode) && tnode.operator === 'readonly' && t.isTSArrayType(tnode.typeAnnotation)) ||
    (t.isTSTypeReference(tnode) && t.isIdentifier(tnode.typeName, { name: 'ReadonlyArray' }))
  );
}
export function immediateCallback(ref: NodePath, fn: NamedFunction) {
  const cb = ref.getFunctionParent();
  if (!cb || !cb.isArrowFunctionExpression() || cb.node.async) return;
  const call = cb.parentPath;
  if (
    !call.isCallExpression() ||
    call.getFunctionParent() !== fn.path ||
    call.node.arguments[0] !== cb.node
  )
    return;
  const method = call.node.callee;
  if (
    !t.isMemberExpression(method) ||
    method.computed ||
    !t.isIdentifier(method.property) ||
    !['map', 'filter', 'some', 'every', 'find', 'findIndex', 'flatMap'].includes(method.property.name)
  )
    return;
  return cb;
}

export function directResult(fn: NamedFunction, expr: t.Expression) {
  const body = fn.path.node.body;
  return (
    body === expr ||
    (t.isBlockStatement(body) &&
      body.body.length === 1 &&
      t.isReturnStatement(body.body[0]) &&
      body.body[0].argument === expr)
  );
}

// An accessor on either array or a projected field can change the lookup
// table between probes. Inspect only descriptors, including on the query side.
export function plainArrays(unit: Unit, ...inputs: [string, string, ...(string | undefined)[]][]) {
  const name = localName(unit, 'plainRows');
  const args = typedFile.test(unit.file)
    ? 'values: readonly unknown[], method: string, ...columns: string[]'
    : 'values, method, ...columns';
  const helper = `const ${name} = (${args}) => {
  if (!Array.isArray(values) || Object.getPrototypeOf(values) !== Array.prototype ||
      Object.prototype.hasOwnProperty.call(values, 'constructor') ||
      Object.prototype.hasOwnProperty.call(values, method) ||
      Object.prototype.hasOwnProperty.call(values, Symbol.iterator)) return false;
  for (let position = 0; position < values.length; position++) {
    const slot = Object.getOwnPropertyDescriptor(values, position);
    if (!slot || !Object.prototype.hasOwnProperty.call(slot, 'value')) return false;
    for (const column of columns) {
      if (slot.value == null) return false;
      const field = Object.getOwnPropertyDescriptor(slot.value, column);
      if (!field || !Object.prototype.hasOwnProperty.call(field, 'value')) return false;
    }
  }
  return true;
};`;
  const check = inputs
    .map(([array, method, ...fields]) => {
      const keys = [method, ...fields].filter(Boolean).map((key) => JSON.stringify(key));
      return `${name}(${array}, ${keys.join(', ')})`;
    })
    .join(' && ');
  return { helper, check };
}

function includesCall(reference: NodePath) {
  const member = reference.parentPath;
  if (
    !member?.isMemberExpression() ||
    member.node.object !== reference.node ||
    member.node.computed ||
    !t.isIdentifier(member.node.property, { name: 'includes' })
  )
    return;
  const call = member.parentPath;
  if (!call.isCallExpression() || call.node.callee !== member.node || call.node.arguments.length !== 1)
    return;
  return { call: call.node, arg: call.node.arguments[0] };
}

// Follow one immutable same-file binding. The helper must be exactly the
// two-argument includes projection, without argument defaults or other work.
function includesHelper(unit: Unit, reference: NodePath) {
  if (/\b(?:eval|with)\s*\(/.test(unit.text)) return;
  const parent = reference.parentPath;
  if (!parent?.isCallExpression()) return;
  const call = parent.node;
  if (!t.isIdentifier(call.callee) || call.arguments.length !== 2 || call.typeArguments) return;
  const side = call.arguments[0] === reference.node ? 0 : call.arguments[1] === reference.node ? 1 : -1;
  if (side === -1) return;
  const binding = parent.scope.getBinding(call.callee.name);
  if (!binding?.constant) return;
  const decl = binding.path.node;
  const helper = t.isVariableDeclarator(decl) && binding.kind === 'const' ? decl.init : decl;
  if (
    !(
      t.isFunctionDeclaration(helper) ||
      t.isArrowFunctionExpression(helper) ||
      t.isFunctionExpression(helper)
    ) ||
    helper.async ||
    helper.generator ||
    helper.params.length !== 2 ||
    t.isTSTypePredicate(helper.returnType?.typeAnnotation)
  )
    return;
  const table = helper.params[side],
    probe = helper.params[1 - side];
  if (!t.isIdentifier(table) || !t.isIdentifier(probe) || table.name === probe.name) return;
  let body: t.Node | null | undefined = helper.body;
  if (t.isBlockStatement(body)) {
    const statement = body.body[0];
    if (body.directives.length || body.body.length !== 1 || !t.isReturnStatement(statement)) return;
    body = statement.argument;
  }
  if (
    !t.isCallExpression(body) ||
    body.arguments.length !== 1 ||
    !t.isIdentifier(body.arguments[0], { name: probe.name }) ||
    !t.isMemberExpression(body.callee) ||
    body.callee.computed ||
    !t.isIdentifier(body.callee.object, { name: table.name }) ||
    !t.isIdentifier(body.callee.property, { name: 'includes' })
  )
    return;
  return { call, arg: call.arguments[1 - side], helper: call.callee.name };
}

/** Two read-only arrays, e.g. records.filter(r => allowed.includes(r.id)). */
export function readonlyMembership(unit: Unit, fn: NamedFunction) {
  const out: Patch[] = [];
  if (['Set', 'Array', 'Object', 'Symbol'].some((name) => fn.path.scope.getBinding(name))) return out;
  for (const param of fn.path.node.params) {
    if (!t.isIdentifier(param) || (typedFile.test(unit.file) && !readonlyArray(param))) continue;
    const binding = fn.path.scope.getBinding(param.name);
    if (!binding?.constant || binding.referencePaths.length !== 1) continue;
    const reference = binding.referencePaths[0]!;
    const cb = immediateCallback(reference, fn);
    if (!cb || cb.node.params.length !== 1 || !t.isIdentifier(cb.node.params[0])) continue;
    const iteration = cb.parentPath.node;
    if (
      !t.isCallExpression(iteration) ||
      iteration.arguments.length !== 1 ||
      !t.isMemberExpression(iteration.callee) ||
      !t.isIdentifier(iteration.callee.object) ||
      !t.isIdentifier(iteration.callee.property) ||
      !directResult(fn, iteration)
    )
      continue;
    const input = fn.path.scope.getBinding(iteration.callee.object.name);
    if (!input?.constant || input.kind !== 'param') continue;
    const use = includesCall(reference) ?? includesHelper(unit, reference);
    if (!use) continue;
    const { call, arg } = use;
    if (
      cb.node.body !== call &&
      !(t.isUnaryExpression(cb.node.body, { operator: '!' }) && cb.node.body.argument === call)
    )
      continue;
    const item = cb.node.params[0].name;
    let column: string | undefined;
    if (
      t.isMemberExpression(arg) &&
      !arg.computed &&
      t.isIdentifier(arg.object, { name: item }) &&
      t.isIdentifier(arg.property)
    )
      column = arg.property.name;
    else if (!t.isIdentifier(arg, { name: item })) continue;
    const name = localName(unit, param.name + 'Index');
    const guard = plainArrays(
      unit,
      [input.identifier.name, iteration.callee.property.name, column],
      [param.name, 'includes'],
    );
    const decl = `${guard.helper}
const ${name} = ${guard.check}
  ? new Set(${param.name})
  : void 0;`;
    // Reading the helper here preserves errors before a const initializer ran.
    const ready = 'helper' in use ? `typeof ${use.helper} === 'function' && ` : '';
    const lookup = `(${ready}${name} ? ${name}.has(${code(unit, arg)}) : ${code(unit, call)})`;
    const source = localEdit(unit, fn, decl, [change(call, lookup)]);
    if (source)
      out.push({
        source,
        rule: {
          id: 'readonly-membership',
          strategy: 'algorithm',
          title: 'Index the ' + param.name + ' filter',
          reason:
            'Reuse a membership index for plain arrays. Keep the original calls for getters, holes and custom methods.',
          line: param.loc!.start.line,
        },
      });
  }
  return out;
}
