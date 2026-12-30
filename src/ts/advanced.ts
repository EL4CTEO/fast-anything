import type { NodePath } from '@babel/traverse';
import * as t from '@babel/types';
import type { Rewrite } from '../model.js';
import { localEdit } from './loop.js';
import { indent, localName } from './membership.js';
import { change, code, edit, typedFile, type NamedFunction, type Unit, type Update } from './syntax.js';

type Patch = { source: string; rule: Rewrite };
// Track every reference replaced by the edit. Any other use must be safe
// across iterations, including captures in callbacks and nested functions.
type Bucket = {
  kind: 'bucket';
  slot: string;
  items: t.Expression[];
  key: t.Expression;
  map: boolean;
  own: t.Node[];
};
type Growth =
  | { kind: 'array'; items: (t.Expression | t.SpreadElement)[]; concat?: t.Expression[]; own: t.Node[] }
  | { kind: 'object'; key: string; value: t.Expression; own: t.Node[] }
  | Bucket;
type Step = { path: NodePath; growth: Growth };

const arrayReads = ['includes', 'indexOf', 'at'];
const ids = {
  array: ['append', 'Append to '],
  object: ['assign', 'Update '],
  bucket: ['bucket', 'Grow the buckets of '],
} as const;

const unshadowed = (path: NodePath, ...names: string[]) =>
  names.every((name) => !path.scope.getBinding(name));

const on = (node: t.Node, name: string, method: string) =>
  t.isMemberExpression(node) &&
  !node.computed &&
  t.isIdentifier(node.object, { name }) &&
  t.isIdentifier(node.property, { name: method });

function bare(node: t.Node): t.Node {
  return t.isTSAsExpression(node) ||
    t.isTSSatisfiesExpression(node) ||
    t.isTSTypeAssertion(node) ||
    t.isTSNonNullExpression(node)
    ? bare(node.expression)
    : node;
}

// A bucket shortcut may skip the second read. Only consider primitive
// literals, local names and a single field that we can check at runtime.
function stable(node: t.Node): node is t.Expression {
  return (
    t.isIdentifier(node) ||
    t.isStringLiteral(node) ||
    t.isNumericLiteral(node) ||
    (t.isMemberExpression(node) &&
      t.isIdentifier(node.object) &&
      !node.computed &&
      t.isIdentifier(node.property))
  );
}

// Only fresh containers may be modified in place.
function empty(node: t.Node, path: NodePath) {
  const value = bare(node);
  if (t.isArrayExpression(value)) return value.elements.length ? undefined : 'array';
  if (t.isObjectExpression(value)) return value.properties.length ? undefined : 'object';
  if (t.isNewExpression(value))
    return t.isIdentifier(value.callee, { name: 'Map' }) &&
      !value.arguments.length &&
      unshadowed(path, 'Map')
      ? 'map'
      : undefined;
  if (
    t.isCallExpression(value) &&
    on(value.callee, 'Object', 'create') &&
    value.arguments.length === 1 &&
    t.isNullLiteral(value.arguments[0]) &&
    unshadowed(path, 'Object')
  )
    return 'bare';
}

const frozenType = (unit: Unit, ...nodes: (t.Node | null | undefined)[]) =>
  nodes.some((node) => node && /\breadonly\b|\bReadonly/.test(code(unit, node)));

function written(path: NodePath): boolean {
  const parent = path.parentPath!;
  const node = parent.node;
  if (bare(node) !== node) return written(parent);
  return (
    (t.isAssignmentExpression(node) && node.left === path.node) ||
    t.isUpdateExpression(node) ||
    t.isUnaryExpression(node, { operator: 'delete' }) ||
    (t.isForXStatement(node) && node.left === path.node) ||
    parent.isArrayPattern() ||
    parent.isAssignmentPattern() ||
    parent.isRestElement() ||
    (parent.isObjectProperty() && parent.parentPath.isObjectPattern())
  );
}

// A read must not retain an alias to the container.
function read(ref: NodePath, owner: t.Node, methods: string[]) {
  if (ref.getFunctionParent()?.node !== owner) return false;
  const parent = ref.parentPath!;
  const node = parent.node;
  if (t.isBinaryExpression(node, { operator: 'in' })) return node.right === ref.node;
  if (t.isCallExpression(node))
    return (
      node.arguments[0] === ref.node && on(node.callee, 'Object', 'hasOwn') && unshadowed(ref, 'Object')
    );
  if (!t.isMemberExpression(node) || node.object !== ref.node || written(parent)) return false;
  const use = parent.parentPath!.node;
  if (t.isTaggedTemplateExpression(use) || t.isOptionalCallExpression(use) || bare(use) !== use)
    return false;
  if (!t.isCallExpression(use) || use.callee !== node) return true;
  return !node.computed && t.isIdentifier(node.property) && methods.includes(node.property.name);
}

const pushed = (ref: NodePath) => {
  const call = ref.parentPath!.parentPath!;
  return (
    call.isCallExpression() &&
    t.isMemberExpression(call.node.callee) &&
    call.node.callee.object === ref.node &&
    !call.node.callee.computed &&
    t.isIdentifier(call.node.callee.property, { name: 'push' }) &&
    call.parentPath.isExpressionStatement()
  );
};

// Bucket references may only be probed or reset. Reading a bucket can expose it.
function probe(ref: NodePath, map: boolean) {
  let use: NodePath = ref.parentPath!;
  const first = use.node;
  if (t.isBinaryExpression(first, { operator: 'in' })) return first.right === ref.node;
  if (t.isCallExpression(first))
    return (
      first.arguments[0] === ref.node && on(first.callee, 'Object', 'hasOwn') && unshadowed(ref, 'Object')
    );
  if (!t.isMemberExpression(first) || first.object !== ref.node) return false;
  if (map) {
    if (first.computed) return false;
    const call = use.parentPath!;
    const node = call.node;
    if (!t.isCallExpression(node) || node.callee !== first || !t.isIdentifier(first.property)) return false;
    if (first.property.name === 'has') return true;
    const value = node.arguments[1];
    if (first.property.name === 'set')
      return (
        call.parentPath!.isExpressionStatement() && t.isArrayExpression(value) && !value.elements.length
      );
    if (first.property.name !== 'get') return false;
    use = call;
  }
  const holder = use.parentPath!.node;
  if (t.isUnaryExpression(holder, { operator: '!' })) return true;
  if (t.isIfStatement(holder) || t.isConditionalExpression(holder)) return holder.test === use.node;
  if (t.isBinaryExpression(holder) && ['==', '===', '!=', '!=='].includes(holder.operator))
    return t.isNullLiteral(holder.right) || t.isIdentifier(holder.right, { name: 'undefined' });
  return (
    !map &&
    t.isAssignmentExpression(holder) &&
    holder.left === use.node &&
    ['=', '||=', '??='].includes(holder.operator) &&
    t.isArrayExpression(holder.right) &&
    !holder.right.elements.length &&
    use.parentPath!.parentPath!.isExpressionStatement()
  );
}

const plain = (node: t.Node | null) => !!node && !t.isSpreadElement(node) && !t.isSequenceExpression(node);

const holderOf = (node: t.Node): t.Node =>
  t.isCallExpression(node) ? holderOf(node.callee) : (node as t.MemberExpression).object;

// [...(slot || []), item] or slot ? [...slot, item] : [item]
function bucketValue(unit: Unit, node: t.Node, slot: (n: t.Node) => boolean) {
  let array = node,
    miss: t.ArrayExpression | undefined;
  const own: t.Node[] = [];
  if (t.isConditionalExpression(node) && slot(node.test)) {
    if (!t.isArrayExpression(node.alternate)) return;
    miss = node.alternate;
    array = node.consequent;
    own.push(holderOf(node.test));
  }
  if (!t.isArrayExpression(array)) return;
  const [head, ...items] = array.elements;
  if (!t.isSpreadElement(head) || !items.length || !items.every(plain)) return;
  let from: t.Node = head.argument;
  if (
    !miss &&
    t.isLogicalExpression(from) &&
    from.operator !== '&&' &&
    t.isArrayExpression(from.right) &&
    !from.right.elements.length
  ) {
    from = from.left;
  }
  if (!slot(from)) return;
  if (
    miss &&
    (miss.elements.length !== items.length ||
      miss.elements.some((e, i) => !e || code(unit, e) !== code(unit, items[i]!)))
  )
    return;
  own.push(holderOf(from));
  return { items: items as t.Expression[], own };
}

function growth(unit: Unit, node: t.Node, name: string, any = false): Growth | undefined {
  const spread = (n: t.Node | null | undefined) =>
    t.isSpreadElement(n) && t.isIdentifier(n.argument, { name }) ? n.argument : undefined;
  if (t.isArrayExpression(node)) {
    const [head, ...items] = node.elements;
    const own = spread(head);
    if (
      !own ||
      !items.length ||
      !items.every((e) => !!e && !t.isSequenceExpression(t.isSpreadElement(e) ? e.argument : e))
    )
      return;
    return { kind: 'array', items: items as (t.Expression | t.SpreadElement)[], own: [own] };
  }
  if (t.isCallExpression(node)) {
    const list = node.arguments[0];
    if (!on(node.callee, name, 'concat') || !list) return;
    const listed =
      node.arguments.length === 1 &&
      t.isArrayExpression(list) &&
      list.elements.length > 0 &&
      list.elements.every(plain);
    // concat(x) adds one item or many: only the value can tell which.
    if (!listed) {
      if (!any || !node.arguments.every((x) => t.isExpression(x))) return;
      return { kind: 'array', items: [], concat: node.arguments, own: [holderOf(node)] };
    }
    return { kind: 'array', items: list.elements as t.Expression[], own: [holderOf(node)] };
  }
  if (!t.isObjectExpression(node) || node.properties.length !== 2) return;
  const [head, prop] = node.properties;
  const own = spread(head);
  if (!own || !t.isObjectProperty(prop) || prop.shorthand) return;
  const value = prop.value as t.Expression;
  const actual = bare(value);
  // Anonymous functions and classes would acquire the descriptor name 'value'.
  if (t.isFunction(actual) || t.isClassExpression(actual) || t.isSequenceExpression(actual)) return;
  const key = prop.key;
  if (!prop.computed) {
    const text = t.isIdentifier(key)
      ? key.name
      : t.isStringLiteral(key) || t.isNumericLiteral(key)
        ? String(key.value)
        : undefined;
    if (text === undefined || text === '__proto__') return;
    return { kind: 'object', key: JSON.stringify(text), value, own: [own] };
  }
  if (t.isSequenceExpression(key)) return;
  const id = code(unit, key);
  const bucket = stable(key)
    ? bucketValue(
        unit,
        value,
        (n) =>
          t.isMemberExpression(n) &&
          n.computed &&
          t.isIdentifier(n.object, { name }) &&
          code(unit, n.property) === id,
      )
    : undefined;
  if (!bucket) return { kind: 'object', key: id, value, own: [own] };
  const slot = name + '[' + id + ']';
  if (!t.isExpression(key)) return;
  return { ...bucket, kind: 'bucket', slot, key, map: false, own: [own, ...bucket.own] };
}

// target[key] = [...(target[key] || []), item] or map.set(key, [...])
function bucketStep(
  unit: Unit,
  node: t.ExpressionStatement,
  name: string,
  map: boolean,
): Bucket | undefined {
  const expr = node.expression;
  let slot: string, value: t.Node, target: t.Node;
  let bucketKey: t.Expression;
  let same: (n: t.Node) => boolean;
  if (map) {
    if (!t.isCallExpression(expr) || !on(expr.callee, name, 'set') || expr.arguments.length !== 2) return;
    const [key, next] = expr.arguments;
    if (!t.isExpression(key) || !t.isExpression(next) || !stable(key)) return;
    const id = code(unit, key);
    slot = `${name}.get(${id})`;
    bucketKey = key;
    same = (n) =>
      t.isCallExpression(n) &&
      on(n.callee, name, 'get') &&
      n.arguments.length === 1 &&
      code(unit, n.arguments[0]!) === id;
    value = next;
    target = holderOf(expr);
  } else {
    if (!t.isAssignmentExpression(expr, { operator: '=' }) || !t.isMemberExpression(expr.left)) return;
    const left = expr.left;
    if (!t.isIdentifier(left.object, { name }) || !stable(left.property)) return;
    slot = code(unit, left);
    bucketKey = left.computed ? left.property : t.stringLiteral((left.property as t.Identifier).name);
    same = (n) => t.isMemberExpression(n) && code(unit, n) === slot;
    value = expr.right;
    target = left.object;
  }
  const found = bucketValue(unit, value, same);
  if (found) return { ...found, kind: 'bucket', slot, key: bucketKey, map, own: [target, ...found.own] };
}

function extend(unit: Unit, step: Growth, name: string, original: string): string[] {
  if (step.kind === 'object')
    return [
      `Object.defineProperties(${name}, { [${step.key}]: { value: ${code(unit, step.value)}, writable: true, enumerable: true, configurable: true } });`,
    ];
  if (step.kind === 'array') {
    const list = step.items.map((item) => code(unit, item)).join(', ');
    if (!step.items.some((item) => t.isSpreadElement(item))) return [`${name}.push(${list});`];
    // Evaluate the tail before writing, so exceptions cannot leave partial results.
    // Avoid push(...tail) for inputs larger than the engine's argument limit.
    const tail = localName(unit, 'tail'),
      element = localName(unit, 'element');
    const loop = `  for (const ${element} of ${tail}) ${name}.push(${element});`;
    return ['{', `  const ${tail} = [${list}];`, loop, '}'];
  }
  // A repeated property read must have no observable effect. Never push into
  // an inherited array or let a user-defined coercion decide the storage key.
  const bucket = localName(unit, 'bucket');
  const descriptor = localName(unit, 'keyDescriptor');
  const items = step.items.map((item) => code(unit, item)).join(', ');
  const setup: string[] = [];
  const checks: string[] = [];
  const key = step.key;
  let value: string;
  if (t.isMemberExpression(key) && t.isIdentifier(key.object) && t.isIdentifier(key.property)) {
    setup.push(
      '  const ' +
        descriptor +
        ' = ' +
        key.object.name +
        ' == null ? undefined : Object.getOwnPropertyDescriptor(' +
        key.object.name +
        ', ' +
        JSON.stringify(key.property.name) +
        ');',
    );
    checks.push(descriptor, 'Object.hasOwn(' + descriptor + ', "value")');
    value = descriptor + '.value';
  } else value = t.isStringLiteral(key) ? JSON.stringify(key.value) : code(unit, key);
  if (!step.map) {
    if (!t.isStringLiteral(key) && !t.isNumericLiteral(key))
      checks.push(
        '(' +
          ['string', 'number', 'symbol']
            .map((type) => 'typeof ' + value + ' === "' + type + '"')
            .join(' || ') +
          ')',
      );
    checks.push('Object.hasOwn(' + name + ', ' + value + ')');
  }
  const access = checks.length ? checks.join(' && ') + ' ? ' + step.slot + ' : undefined' : step.slot;
  return [
    '{',
    ...setup,
    '  const ' + bucket + ' = ' + access + ';',
    '  if (Array.isArray(' + bucket + ')) ' + bucket + '.push(' + items + ');',
    '  else { ' + original + ' }',
    '}',
  ];
}

function builtinArray(node: t.Node, path: NodePath): boolean {
  if (t.isArrayExpression(node)) return true;
  if (!t.isCallExpression(node) || !t.isMemberExpression(node.callee) || node.callee.computed) return false;
  const { object, property } = node.callee;
  if (!t.isIdentifier(property)) return false;
  if (t.isIdentifier(object)) {
    if (object.name === 'Object')
      return ['keys', 'values', 'entries'].includes(property.name) && unshadowed(path, 'Object');
    return object.name === 'Array' && ['from', 'of'].includes(property.name) && unshadowed(path, 'Array');
  }
  return (
    ['filter', 'map', 'slice', 'flatMap', 'flat', 'concat', 'sort', 'reverse'].includes(property.name) &&
    builtinArray(object, path)
  );
}

/** Copying an accumulator (or its buckets) inside reduce. */
function reductions(unit: Unit, fn: NamedFunction) {
  const out: Patch[] = [];
  const nl = unit.text.includes('\r\n') ? '\r\n' : '\n';
  fn.path.traverse({
    CallExpression(p) {
      const { callee, arguments: args } = p.node;
      if (!t.isMemberExpression(callee) || callee.computed || args.length !== 2) return;
      if (!t.isIdentifier(callee.property, { name: 'reduce' })) return;
      const cb = p.get('arguments')[0]!;
      if (!cb.isArrowFunctionExpression() || cb.node.async || cb.node.typeParameters) return;
      const params = cb.node.params;
      const first = params[0];
      if (params.length < 2 || params.length > 3 || !t.isIdentifier(first)) return;
      if (params.some((x) => t.isRestElement(x) || t.isAssignmentPattern(x))) return;
      const acc = first.name;
      const binding = cb.scope.getBinding(acc);
      if (!binding || binding.identifier !== first || !binding.constant) return;
      const kind = empty(args[1]!, p);
      if (!kind || frozenType(unit, p.node.typeArguments, first.typeAnnotation, args[1])) return;
      if (!unshadowed(cb, 'Array', 'Object')) return;

      const body = cb.node.body;
      const last = t.isBlockStatement(body) ? body.body.at(-1) : undefined;
      const result = !t.isBlockStatement(body)
        ? body
        : t.isReturnStatement(last)
          ? last.argument
          : undefined;
      if (!result) return;
      // Every other return must use this binding, never a borrowed container.
      let borrowed = false;
      cb.traverse({
        Function(q) {
          q.skip();
        },
        ReturnStatement(q) {
          if (
            q.node !== last &&
            (!t.isIdentifier(q.node.argument, { name: acc }) || q.scope.getBinding(acc) !== binding)
          )
            borrowed = true;
        },
      });
      if (borrowed) return;
      const returned = (ref: NodePath) =>
        ref.parentPath!.isReturnStatement() && ref.getFunctionParent()?.node === cb.node;

      // Keep the original callback (including its arity) for custom reducers.
      // Do not read a receiver twice unless it is a bound name.
      const proven = builtinArray(callee.object, p);
      const changes: Update[] = [];
      if (!proven) {
        const input = callee.object;
        if (!t.isIdentifier(input) || !p.scope.getBinding(input.name) || !unshadowed(p, 'Object', 'Array'))
          return;
        const statement = p.getStatementParent();
        if (statement?.isExpressionStatement() && statement.node.start === p.node.start) return;
        const name = input.name;
        const guard =
          'Array.isArray(' +
          name +
          ') && Object.getPrototypeOf(' +
          name +
          ') === Array.prototype && !Object.hasOwn(' +
          name +
          ', "reduce")';
        const start = p.node.start!,
          end = p.node.end!;
        changes.push(
          { start, end: start, text: '(' + guard + ' ? ' },
          { start: end, end, text: ' : ' + code(unit, p.node) + ')' },
        );
      }
      let type: Growth['kind'], line: number;

      if (t.isIdentifier(result, { name: acc })) {
        if (kind === 'array') return;
        const steps: { path: NodePath<t.ExpressionStatement>; growth: Bucket }[] = [];
        cb.traverse({
          Function(q) {
            q.skip();
          },
          ExpressionStatement(q) {
            if (q.scope.getBinding(acc) !== binding || !unshadowed(q, 'Object', 'Array')) return;
            const found = bucketStep(unit, q.node, acc, kind === 'map');
            if (found) steps.push({ path: q, growth: found });
          },
        });
        if (!steps.length) return;
        const own = new Set(steps.flatMap((s) => s.growth.own));
        if (
          !binding.referencePaths.every(
            (ref) => own.has(ref.node) || returned(ref) || probe(ref, kind === 'map'),
          )
        )
          return;
        for (const step of steps) {
          const pad = indent(unit, step.path.node.start!);
          const fast = extend(unit, step.growth, acc, code(unit, step.path.node)).join(nl + pad);
          changes.push(change(step.path.node, fast));
        }
        type = 'bucket';
        line = steps[0]!.path.node.loc!.start.line;
      } else {
        let value: t.Node = result,
          kept: t.Node | undefined,
          skip: string | undefined;
        if (t.isConditionalExpression(result)) {
          const yes = t.isIdentifier(result.consequent, { name: acc });
          if (yes === t.isIdentifier(result.alternate, { name: acc })) return;
          value = yes ? result.alternate : result.consequent;
          kept = yes ? result.consequent : result.alternate;
          skip = yes ? code(unit, result.test) : `!(${code(unit, result.test)})`;
        }
        const step = growth(unit, value, acc);
        // Spreading a null-prototype object would change its prototype.
        if (!step || kind !== (step.kind === 'array' ? 'array' : 'object')) return;
        const own = new Set(step.own);
        if (kept) own.add(kept);
        const others = binding.referencePaths.filter((ref) => !own.has(ref.node) && !returned(ref));
        const methods = step.kind === 'array' ? arrayReads : [];
        if (
          !others.every((ref) => (step.kind === 'bucket' ? probe(ref, false) : read(ref, cb.node, methods)))
        )
          return;
        const lines = [
          ...(skip ? [`if (${skip}) return ${acc};`] : []),
          ...extend(unit, step, acc, `return ${code(unit, value)};`),
          `return ${acc};`,
        ];
        const pad = indent(unit, t.isBlockStatement(body) ? last!.start! : cb.node.start!);
        if (t.isBlockStatement(body)) changes.push(change(last!, lines.join(nl + pad)));
        else {
          const arrow = unit.text.indexOf('=>', (cb.node.returnType ?? params.at(-1)!).end!);
          if (arrow < cb.node.start! || arrow >= body.start!) return;
          changes.push({
            start: arrow + 2,
            end: cb.node.end!,
            text: ' {' + nl + pad + '  ' + lines.join(nl + pad + '  ') + nl + pad + '}',
          });
        }
        type = step.kind;
        line = result.loc!.start.line;
      }
      const next = edit(unit, fn, changes);
      if (next)
        out.push({
          source: next,
          rule: {
            id: type === 'bucket' ? 'group-bucket' : 'reduce-' + ids[type][0],
            strategy: 'algorithm',
            title: ids[type][1] + acc + ' in place',
            line,
            reason:
              'Grow the private accumulator instead of copying it for every element.' +
              (proven ? '' : ' Custom reducers keep the copying path.'),
          },
        });
    },
  });
  return out;
}

// list.concat(...values), but on the list itself. The values are arguments, so
// they are worked out after the list is read and before it grows; the small
// concat decides which of them are lists, keeps holes and fails before any write.
// Copying a short list costs less than that, so short lists are still copied.
function concatHelper(unit: Unit, name: string, single: boolean) {
  const typed = typedFile.test(unit.file);
  const values = single ? 'value' : '...values';
  const type = single ? 'T | ConcatArray<T>' : '(T | ConcatArray<T>)[]';
  return [
    typed
      ? `const ${name} = <T,>(list: T[], ${values}: ${type}): T[] => {`
      : `const ${name} = (list, ${values}) => {`,
    `  if (list.length < 64) return list.concat(${values});`,
    `  const added = ${typed ? '([] as T[])' : '[]'}.concat(${values});`,
    '  const size = list.length;',
    '  for (let i = 0; i < added.length; i++) {',
    `    if (added[i] !== undefined || i in added) list[size + i] = added[i]${typed ? '!' : ''};`,
    '  }',
    '  if (list.length !== size + added.length) list.length = size + added.length;',
    '  return list;',
    '};',
  ].join('\n');
}

// Find the statement surrounding a synchronous loop in the declaring block.
function loopRegion(step: NodePath, block: NodePath, forEach: boolean) {
  let looped = false;
  for (let node = step; node.parentPath; node = node.parentPath) {
    const parent: NodePath = node.parentPath;
    if (parent === block) return { node: node.node, looped };
    if (parent.isLoop()) looped = true;
    else if (parent.isFunction()) {
      const call = parent.parentPath;
      if (!forEach || parent.node.async || parent.node.generator || !call?.isCallExpression()) return;
      const callee = call.node.callee;
      if (call.node.arguments[0] !== parent.node || !t.isMemberExpression(callee) || callee.computed)
        return;
      if (!t.isIdentifier(callee.property, { name: 'forEach' })) return;
      looped = true;
    }
  }
}

/** Copying a fresh collection or its buckets on each pass through a loop. */
function loops(unit: Unit, fn: NamedFunction) {
  const out: Patch[] = [];
  const nl = unit.text.includes('\r\n') ? '\r\n' : '\n';
  fn.path.traverse({
    VariableDeclarator(p) {
      const { id, init } = p.node;
      const decl = p.parentPath;
      if (!t.isIdentifier(id) || !init || !decl.isVariableDeclaration()) return;
      const block = decl.parentPath;
      if (!['let', 'const'].includes(decl.node.kind) || !block.isBlockStatement()) return;
      const name = id.name;
      const binding = p.scope.getBinding(name);
      if (!binding || binding.path.node !== p.node) return;
      const kind = empty(init, p);
      if (!kind || frozenType(unit, id.typeAnnotation, init)) return;
      const reassigned = binding.constantViolations.length > 0;
      const steps: Step[] = [];
      // A callback that replaces the list keeps doing so: it may run at any time.
      const copies: Growth[] = [];
      if (reassigned) {
        if (decl.node.kind !== 'let') return;
        for (const write of binding.constantViolations) {
          const node = write.node;
          if (!t.isAssignmentExpression(node, { operator: '=' }) || !t.isIdentifier(node.left, { name }))
            return;
          const found = growth(unit, node.right, name, true);
          const statement = write.parentPath;
          if (!found || !statement?.isExpressionStatement()) return;
          if (kind !== (found.kind === 'array' ? 'array' : 'object')) return;
          if (found.kind === 'array' && write.getFunctionParent() !== p.getFunctionParent())
            copies.push(found);
          else steps.push({ path: statement, growth: found });
        }
      } else if (kind !== 'array') {
        block.traverse({
          ExpressionStatement(q) {
            if (q.scope.getBinding(name) !== binding) return;
            const found = bucketStep(unit, q.node, name, kind === 'map');
            if (found) steps.push({ path: q, growth: found });
          },
        });
      }
      if (!steps.length || !steps.every((s) => unshadowed(s.path, 'Object', 'Array'))) return;
      const regions = steps.map((s) => loopRegion(s.path, block, !reassigned));
      if (!regions.every((r) => !!r) || !regions.some((r) => r.looped)) return;
      const from = Math.min(...regions.map((r) => r.node.start!));
      const to = Math.max(...regions.map((r) => r.node.end!));
      const bucket = steps.some((s) => s.growth.kind === 'bucket');
      // Another assignment could have installed an externally owned array.
      if (bucket && steps.some((s) => s.growth.kind !== 'bucket')) return;
      const own = new Set([...steps.map((s) => s.growth), ...copies].flatMap((g) => g.own));
      const safe = binding.referencePaths.every((ref) => {
        if (own.has(ref.node)) return true;
        // Hoisted declarations after the loop can still be called within it.
        if (ref.node.start! >= to)
          return !ref.findParent((x) => x.isFunctionDeclaration() && x.node.start! > block.node.start!);
        if (ref.node.start! < from) return false;
        const home = ref.getFunctionParent()?.node;
        if (ref.parentPath!.isReturnStatement()) return home === p.getFunctionParent()?.node;
        if (bucket) return probe(ref, kind === 'map');
        // The list may also grow by plain pushes of the function itself.
        if (kind === 'array' && home === p.getFunctionParent()?.node && pushed(ref)) return true;
        return (
          steps.some((s) => s.path.getFunctionParent()?.node === home) &&
          read(ref, home!, kind === 'array' ? arrayReads : [])
        );
      });
      if (!safe) return;
      const whole = copies.length > 0 || steps.some((s) => s.growth.kind === 'array' && s.growth.concat);
      const append = localName(unit, 'append');
      const single = steps.every((s) => s.growth.kind !== 'array' || (s.growth.concat ?? [0]).length === 1);
      const changes = steps.map(({ path, growth: g }) => {
        if (whole && g.kind === 'array') {
          const text = (g.concat ?? g.items).map((x) => code(unit, x)).join(', ');
          return change(path.node, `${name} = ${append}(${name}, ${g.concat ? text : `[${text}]`});`);
        }
        const text = extend(unit, g, name, code(unit, path.node));
        return change(path.node, text.join(nl + indent(unit, path.node.start!)));
      });
      const source = whole
        ? localEdit(unit, fn, concatHelper(unit, append, single), changes)
        : edit(unit, fn, changes);
      const type = bucket ? 'bucket' : steps[0]!.growth.kind;
      if (source)
        out.push({
          source,
          rule: {
            id: type === 'bucket' ? 'group-bucket' : 'loop-' + ids[type][0],
            strategy: 'algorithm',
            title: ids[type][1] + name + ' in place',
            line: steps[0]!.path.node.loc!.start.line,
            reason: 'Grow the local collection inside the loop instead of copying it on every iteration.',
          },
        });
    },
  });
  return out;
}

// (a, b) => a.x - b.x or b.x - a.x
function ranking(node: t.Node | undefined) {
  if (!t.isArrowFunctionExpression(node) || node.async || node.params.length !== 2) return;
  const [a, b] = node.params;
  if (!t.isIdentifier(a) || !t.isIdentifier(b)) return;
  let body: t.Node = node.body;
  if (t.isBlockStatement(body)) {
    const only = body.body[0];
    if (body.body.length !== 1 || !t.isReturnStatement(only) || !only.argument) return;
    body = only.argument;
  }
  if (!t.isBinaryExpression(body, { operator: '-' })) return;
  const chain = (n: t.Node): string[] | undefined => {
    if (t.isIdentifier(n)) return [n.name];
    if (!t.isMemberExpression(n) || n.computed || !t.isIdentifier(n.property)) return;
    const base = chain(n.object);
    return base && [...base, n.property.name];
  };
  const left = chain(body.left),
    right = chain(body.right);
  if (!left || !right || left.slice(1).join('.') !== right.slice(1).join('.')) return;
  const ascending = left[0] === a.name && right[0] === b.name;
  if (!ascending && !(left[0] === b.name && right[0] === a.name)) return;
  return { ascending, keys: left.slice(1) };
}

// Only copied arrays whose sorted head is immediately consumed.
function sortedInput(node: t.Node) {
  let sorted: t.Node | undefined;
  if (t.isMemberExpression(node) && node.computed && t.isNumericLiteral(node.property, { value: 0 }))
    sorted = node.object;
  else if (
    t.isCallExpression(node) &&
    t.isMemberExpression(node.callee) &&
    !node.callee.computed &&
    t.isIdentifier(node.callee.property, { name: 'at' }) &&
    node.arguments.length === 1 &&
    t.isNumericLiteral(node.arguments[0], { value: 0 })
  )
    sorted = node.callee.object;
  if (!t.isCallExpression(sorted) || sorted.arguments.length !== 1) return;
  const callee = sorted.callee;
  if (!t.isMemberExpression(callee) || callee.computed || !t.isIdentifier(callee.property)) return;
  const target = callee.object;
  let input: t.Node | undefined;
  if (callee.property.name === 'toSorted') input = target;
  else if (callee.property.name !== 'sort') return;
  else if (t.isArrayExpression(target)) {
    const only = target.elements[0];
    if (target.elements.length === 1 && t.isSpreadElement(only)) input = only.argument;
  } else if (
    t.isCallExpression(target) &&
    t.isMemberExpression(target.callee) &&
    !target.callee.computed &&
    t.isIdentifier(target.callee.property, { name: 'slice' }) &&
    (!target.arguments.length ||
      (target.arguments.length === 1 && t.isNumericLiteral(target.arguments[0], { value: 0 })))
  )
    input = target.callee.object;
  const order = ranking(sorted.arguments[0]);
  if (order && t.isIdentifier(input)) return { input: input.name, ...order };
}

/** Select a finite minimum or maximum in one pass, preserving the first tie. */
function firstBySort(unit: Unit, fn: NamedFunction) {
  const out: Patch[] = [];
  if (!unshadowed(fn.path, 'Array', 'Object', 'Number', 'Symbol')) return out;
  const typed = typedFile.test(unit.file);
  const visit = (p: NodePath) => {
    const node = p.node;
    const found = sortedInput(node);
    if (!found || !p.scope.getBinding(found.input) || written(p)) return;
    if (p.getFunctionParent() !== fn.path) return;
    const parent = p.parentPath!.node;
    if ((t.isCallExpression(parent) && parent.callee === node) || t.isTaggedTemplateExpression(parent))
      return;
    // A leading parenthesis could attach to the previous expression (ASI).
    const statement = p.getStatementParent();
    if (statement?.isExpressionStatement() && statement.node.start === node.start) return;
    const { input, keys, ascending } = found;
    const last = keys.at(-1) ?? 'value';
    const name = localName(
      unit,
      (ascending ? 'lowest' : 'highest') + last[0]!.toUpperCase() + last.slice(1),
    );
    // Inspect descriptors before reading data. Accessors and holes go
    // directly to the original sort, with their original read order.
    const score = keys.flatMap((key, i) => {
      const parent = i ? 'field' + (i - 1) + '.value' : 'item',
        field = 'field' + i;
      return [
        '    if (' + parent + ' == null) return;',
        '    const ' +
          field +
          ' = Object.getOwnPropertyDescriptor(' +
          parent +
          ', ' +
          JSON.stringify(key) +
          ');',
        '    if (!' + field + ' || !Object.hasOwn(' + field + ', "value")) return;',
      ];
    });
    const helper = [
      typed ? `function ${name}<T>(values: Iterable<T>): T | undefined {` : `function ${name}(values) {`,
      '  if (!Array.isArray(values) || values.length < 2 || Object.getPrototypeOf(values) !== Array.prototype) return;',
      "  if (['constructor', 'slice', 'toSorted', Symbol.iterator].some((key) => Object.hasOwn(values, key))) return;",
      `  let best${typed ? ': T | undefined' : ''};`,
      '  let rank = 0;',
      '  for (let position = 0; position < values.length; position++) {',
      '    const entry = Object.getOwnPropertyDescriptor(values, position);',
      '    if (!entry || !Object.hasOwn(entry, "value")) return;',
      '    const item = entry.value' + (typed ? ' as T' : '') + ';',
      ...score,
      '    const score = ' + (keys.length ? 'field' + (keys.length - 1) + '.value' : 'item') + ';',
      '    if (typeof score !== "number" || !Number.isFinite(score)) return;',
      `    if (position === 0 || score ${ascending ? '<' : '>'} rank) {`,
      '      best = item;',
      '      rank = score;',
      '    }',
      '  }',
      '  return best;',
      '}',
    ].join('\n');
    const source = localEdit(unit, fn, helper, [
      change(node, `(${name}(${input}) ?? ${code(unit, node)})`),
    ]);
    if (source)
      out.push({
        source,
        rule: {
          id: 'first-by-sort',
          strategy: 'algorithm',
          title: 'Scan ' + input + ' once instead of sorting',
          line: node.loc!.start.line,
          reason:
            'Select the first ranked element in one pass. Sparse, non-finite and custom inputs still use the original sort.',
        },
      });
  };
  fn.path.traverse({ MemberExpression: visit, CallExpression: visit });
  return out;
}

export function advanced(unit: Unit, fn: NamedFunction) {
  return [...reductions(unit, fn), ...loops(unit, fn), ...firstBySort(unit, fn)];
}
