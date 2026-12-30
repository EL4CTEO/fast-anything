import * as t from '@babel/types';
import type { Rewrite } from '../model.js';
import { change, code, edit, type NamedFunction, type Unit } from './syntax.js';
import { indent, localName } from './membership.js';
import { touchesSplitBuiltins } from './prefix.js';
import { remainder, separator } from './split.js';

const method = (n: t.Node | null | undefined, name: string, count: number) =>
  t.isCallExpression(n) &&
  !n.typeArguments &&
  n.arguments.length === count &&
  t.isMemberExpression(n.callee) &&
  !n.callee.computed &&
  t.isIdentifier(n.callee.property, { name })
    ? n.callee.object
    : undefined;

function constant(n?: t.Statement) {
  if (!t.isVariableDeclaration(n, { kind: 'const' }) || n.declarations.length !== 1) return;
  const item = n.declarations[0]!;
  if (t.isIdentifier(item.id) && item.init) return { name: item.id.name, value: item.init };
}

function assignment(n?: t.Statement) {
  let test, action;
  if (t.isIfStatement(n) && !n.alternate) {
    test = n.test;
    const body =
      t.isBlockStatement(n.consequent) && n.consequent.body.length === 1
        ? n.consequent.body[0]
        : n.consequent;
    if (t.isExpressionStatement(body)) action = body.expression;
  } else if (t.isExpressionStatement(n) && t.isLogicalExpression(n.expression, { operator: '&&' })) {
    test = n.expression.left;
    action = n.expression.right;
  }
  if (
    !t.isBinaryExpression(test, { operator: '>' }) ||
    !t.isNumericLiteral(test.right, { value: 1 }) ||
    !t.isMemberExpression(test.left) ||
    test.left.computed ||
    !t.isIdentifier(test.left.property, { name: 'length' }) ||
    !t.isAssignmentExpression(action, { operator: '=' }) ||
    !t.isMemberExpression(action.left) ||
    !action.left.computed
  )
    return;
  return {
    pair: test.left.object,
    out: action.left.object,
    key: action.left.property,
    value: action.right,
  };
}

// Read only fields 0 and 1. The callback must have no observable actions
// besides inserting one string into a newly created local dictionary.
function pairLoop(fn: NamedFunction, cb: t.Node | undefined, out: string) {
  if (
    !t.isArrowFunctionExpression(cb) ||
    cb.async ||
    cb.params.length !== 1 ||
    !t.isIdentifier(cb.params[0]) ||
    !t.isBlockStatement(cb.body) ||
    cb.body.directives.length
  )
    return;
  const row = cb.params[0].name;
  let body = cb.body.body;
  const guard = body[0];
  if (
    body.length === 1 &&
    t.isIfStatement(guard) &&
    !guard.alternate &&
    t.isIdentifier(guard.test, { name: row }) &&
    t.isBlockStatement(guard.consequent)
  )
    body = guard.consequent.body;
  if (body.length !== 2) return;
  const pair = constant(body[0]),
    assign = assignment(body[1]);
  if (
    !pair ||
    !assign ||
    out === pair.name ||
    out === row ||
    pair.name === row ||
    !t.isIdentifier(assign.pair, { name: pair.name }) ||
    !t.isIdentifier(assign.out, { name: out }) ||
    !t.isCallExpression(pair.value) ||
    !t.isIdentifier(method(pair.value, 'split', 1), { name: row })
  )
    return;
  const name = pair.name;
  function access(exp: t.Node, index: number) {
    const trimmed = method(exp, 'trim', 0);
    const field = trimmed ?? exp;
    if (
      t.isMemberExpression(field) &&
      field.computed &&
      t.isIdentifier(field.object, { name }) &&
      t.isNumericLiteral(field.property, { value: index })
    )
      return trimmed ? '.trim()' : '';
  }
  const key = access(assign.key, 0),
    value = access(assign.value, 1);
  if (key == null || value == null) return;
  const arg = pair.value.arguments[0];
  const ref = t.isIdentifier(arg) ? arg.name : undefined;
  const guarded = body !== cb.body.body;
  const split = remainder(fn.path.scope, arg);
  if (split) return { ...split, rest: true, key, value, ref, guarded };
  const literal = separator(fn.path.scope, arg);
  if (t.isStringLiteral(literal))
    return { delimiter: literal.value, nonempty: false, rest: false, key, value, ref, guarded };
}

function rows(fn: NamedFunction, arg?: t.Node) {
  const pattern = separator(fn.path.scope, arg);
  if (t.isStringLiteral(pattern)) return { delimiter: pattern.value };
  if (!pattern || !/^[a-zA-Z0-9:=,;#%&@_~! -]/.test(pattern.pattern)) return;
  const delimiter = pattern.pattern[0]!,
    suffix = pattern.pattern.slice(1);
  if (!suffix) return { delimiter };
  // A negative lookahead for a closing bracket can only reject a split
  // if that bracket actually occurs after the first delimiter.
  for (const [open, close] of [
    ['(', ')'],
    ['[', ']'],
    ['{', '}'],
  ] as const)
    if (suffix === '(?![^' + open + ']*\\' + close + ')') return { delimiter, close };
}

export function parsePairs(unit: Unit, fn: NamedFunction) {
  const result: { source: string; rule: Rewrite }[] = [];
  if (
    !unit.text.includes('.forEach') ||
    /\bRegExp\s*(?:\.|\[)/.test(unit.text) ||
    touchesSplitBuiltins(unit, fn, true)
  )
    return result;
  const { body, params } = fn.path.node;
  if (
    !t.isBlockStatement(body) ||
    body.body.length !== 3 ||
    params.length !== 1 ||
    !t.isIdentifier(params[0])
  )
    return result;
  const input = params[0].name;
  const [init, stmt, ret] = body.body;
  const out = constant(init);
  if (
    !out ||
    !t.isObjectExpression(out.value) ||
    out.value.properties.length ||
    !t.isReturnStatement(ret) ||
    !t.isIdentifier(ret.argument, { name: out.name }) ||
    !t.isExpressionStatement(stmt) ||
    !t.isCallExpression(stmt.expression)
  )
    return result;
  const outer = method(stmt.expression, 'forEach', 1);
  if (!t.isCallExpression(outer)) return result;
  const receiver = method(outer, 'split', 1);
  if (
    !receiver ||
    (!t.isIdentifier(receiver, { name: input }) &&
      !(t.isCallExpression(receiver) && t.isIdentifier(method(receiver, 'replace', 2), { name: input })))
  )
    return result;
  const row = rows(fn, outer.arguments[0]),
    pair = pairLoop(fn, stmt.expression.arguments[0], out.name);
  if (!row || !pair) return result;
  const fresh = (base: string) => localName(unit, base);
  const text = t.isIdentifier(receiver) ? input : fresh('preparedText');
  const start = fresh('fieldStart'),
    end = fresh('fieldEnd'),
    part = fresh('field');
  const mid = fresh('separatorIndex'),
    next = fresh('nextIndex');
  const delimiter = JSON.stringify(row.delimiter),
    mark = JSON.stringify(pair.delimiter);
  const limit = pair.rest ? '' : `, ${next} < 0 ? ${part}.length : ${next}`;
  const guard = row.close
    ? ` && (${end} < 0 || ${text}.indexOf(${JSON.stringify(row.close)}, ${end} + 1) < 0)`
    : '';
  // Run a preceding replacement exactly once. Reuse its value on both paths.
  const fallback = t.isIdentifier(receiver)
    ? code(unit, stmt)
    : unit.text.slice(stmt.start!, receiver.start!) + text + unit.text.slice(receiver.end!, stmt.end!);
  // A hoisted parser can run during module initialization. The first
  // split always reads its separator, the second may skip empty rows.
  const rowArg = outer.arguments[0];
  const ready = t.isIdentifier(rowArg) ? ` && ${rowArg.name} !== null` : '';
  const nonempty = pair.nonempty ? ` && ${mid} + 1 < ${part}.length` : '';
  const lines = [
    ...(text === input ? [] : [`const ${text} = ${code(unit, receiver)};`]),
    `let ${end} = typeof ${text} === 'string'${ready} ? ${text}.indexOf(${delimiter}) : null;`,
    `if (${end} !== null${guard}) {`,
    ...(pair.ref && !pair.guarded ? [`  void ${pair.ref};`] : []),
    `  let ${start} = 0;`,
    `  while (${start} < ${text}.length) {`,
    `    const ${part} = ${end} < 0 ? ${text}.slice(${start}) : ${text}.slice(${start}, ${end});`,
    ...(pair.ref && pair.guarded ? [`    if (${part}) void ${pair.ref};`] : []),
    `    const ${mid} = ${part}.indexOf(${mark});`,
    `    if (${mid} >= 0${nonempty}) {`,
    ...(pair.rest ? [] : [`      const ${next} = ${part}.indexOf(${mark}, ${mid} + 1);`]),
    `      ${out.name}[${part}.slice(0, ${mid})${pair.key}] = ${part}.slice(${mid} + 1${limit})${pair.value};`,
    '    }',
    `    if (${end} < 0) break;`,
    `    ${start} = ${end} + 1;`,
    `    ${end} = ${text}.indexOf(${delimiter}, ${start});`,
    '  }',
    `  return ${out.name};`,
    '}',
    fallback,
  ];
  const nl = unit.text.includes('\r\n') ? '\r\n' : '\n';
  const source = edit(unit, fn, [change(stmt, lines.join(nl + indent(unit, stmt.start!)))]);
  if (source)
    result.push({
      source,
      rule: {
        id: 'parse-pairs',
        strategy: 'algorithm',
        title: 'Parse key-value pairs in one pass',
        line: stmt.loc!.start.line,
        reason:
          'Scan delimiters without allocating arrays of fields. Keep repeated keys, whitespace rules and the fallback parser for complex inputs. Check for callers that inspect RegExp match state.',
      },
    });
  return result;
}
