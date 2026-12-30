import type { NodePath } from '@babel/traverse';
import * as t from '@babel/types';
import type { Rewrite } from '../model.js';
import { localName, repeated } from './membership.js';
import { change, code, edit, typedFile, type NamedFunction, type Unit } from './syntax.js';

// The options must be a fresh, private object with ordinary own data properties.
// Spreads have already copied their values by the time the constructor is called.
function privateOptions(p: NodePath<t.NewExpression>, options: t.Node) {
  let obj: t.Node | null | undefined = options;
  if (t.isIdentifier(options)) {
    const b = p.scope.getBinding(options.name);
    if (
      !b?.constant ||
      b.kind !== 'const' ||
      !b.path.isVariableDeclarator() ||
      !t.isIdentifier(b.path.node.id) ||
      b.path.getFunctionParent() !== p.getFunctionParent() ||
      b.referencePaths.length !== 1 ||
      b.referencePaths[0]?.node !== options
    )
      return false;
    obj = b.path.node.init;
  }
  if (!t.isObjectExpression(obj)) return false;
  let zone = false;
  for (const prop of obj.properties) {
    if (t.isSpreadElement(prop)) {
      zone = true;
      continue;
    }
    if (!t.isObjectProperty(prop) || prop.computed) return false;
    const name = t.isIdentifier(prop.key)
      ? prop.key.name
      : t.isStringLiteral(prop.key)
        ? prop.key.value
        : '';
    if (!name || name === '__proto__') return false;
    if (name === 'timeZone') zone = true;
  }
  return zone;
}

// Cache the formatter alone. Time inputs and outputs are never retained.
// A hoisted, uninitialized module variable also works when a cyclic import
// calls the original function before its own module has finished evaluating.
function helper(name: string, store: string, supported: string, environment: string, typed: boolean) {
  const shape = typed
    ? ': Map<string, { ctor: typeof Intl.DateTimeFormat; format: { deref(): Intl.DateTimeFormat | undefined } }> | undefined'
    : '';
  const params = typed
    ? 'C: typeof Intl.DateTimeFormat, locale: ConstructorParameters<typeof Intl.DateTimeFormat>[0], opts: Intl.DateTimeFormatOptions'
    : 'C, locale, opts';
  // Map's empty constructor defaults both type parameters to any. Keep
  // that inference out of the selected function's public return type.
  const result = typed ? ': Intl.DateTimeFormat' : '';
  // Use only ES2020 syntax and structural types. Older engines can execute
  // the original expression without ever having to provide a WeakRef.
  return `var ${store}${shape};
var ${environment} =
  typeof globalThis === "object" && Object.getOwnPropertyDescriptor(globalThis, "Intl")?.value;
function ${supported}() {
  if (!${environment}) return false;
  const intl = Object.getOwnPropertyDescriptor(globalThis, "Intl")?.value;
  if (intl !== ${environment} || intl !== Intl) return false;
  const Ref = Object.getOwnPropertyDescriptor(globalThis, "WeakRef")?.value;
  if (
    typeof Ref !== "function" ||
    Function.prototype.toString.call(Ref) !== "function WeakRef() { [native code] }"
  )
    return false;
  const deref = Object.getOwnPropertyDescriptor(Ref.prototype, "deref")?.value;
  if (
    typeof deref !== "function" ||
    Function.prototype.toString.call(deref) !== "function deref() { [native code] }"
  )
    return false;
  let ctor;
  try {
    ctor = Object.getOwnPropertyDescriptor(intl, "DateTimeFormat")?.value;
  } catch {
    // A proxy installed before import may allow access but deny inspection.
    ${environment} = false;
    return false;
  }
  if (
    typeof ctor !== "function" ||
    Function.prototype.toString.call(ctor) !== "function DateTimeFormat() { [native code] }"
  )
    return false;
  const method = Object.getOwnPropertyDescriptor(ctor.prototype, "formatToParts")?.value;
  return (
    typeof method === "function" &&
    Function.prototype.toString.call(method) === "function formatToParts() { [native code] }"
  );
}
function ${name}(${params})${result} {
  if (
    typeof locale !== "string" ||
    !locale ||
    locale.length > 96 ||
    !Object.prototype.hasOwnProperty.call(opts, "timeZone") ||
    typeof opts.timeZone !== "string" ||
    !opts.timeZone
  )
    return new C(locale, opts);
  const names = [
    "localeMatcher",
    "calendar",
    "numberingSystem",
    "hour12",
    "hourCycle",
    "timeZone",
    "weekday",
    "era",
    "year",
    "month",
    "day",
    "dayPeriod",
    "hour",
    "minute",
    "second",
    "fractionalSecondDigits",
    "timeZoneName",
    "formatMatcher",
    "dateStyle",
    "timeStyle",
  ];
  if (names.some((k) => k in Object.prototype)) return new C(locale, opts);
  let key = locale.length + ":" + locale;
  for (const [k, v] of Object.entries(opts)) {
    if (!names.includes(k) || typeof v !== "string" || v.length > 96) return new C(locale, opts);
    key += k.length + ":" + k + v.length + ":" + v;
  }
  const cache = ${store} || (${store} = new Map());
  const prior = cache.get(key);
  const live = prior && prior.ctor === C && prior.format.deref();
  if (live) return live;
  const format = new C(locale, opts);
  if (cache.size >= 8) cache.clear();
  const Ref = Object.getOwnPropertyDescriptor(globalThis, "WeakRef")?.value;
  cache.set(key, { ctor: C, format: new Ref(format) });
  return format;
}`;
}

export function dateFormat(unit: Unit, fn: NamedFunction) {
  const out: { rule: Rewrite; source: string }[] = [];
  if (
    !unit.text.includes('DateTimeFormat') ||
    !unit.text.includes('formatToParts') ||
    !fn.path.isFunctionDeclaration() ||
    !fn.path.node.id
  )
    return out;
  const decl = fn.path.parentPath.isExportDeclaration() ? fn.path.parentPath : fn.path;
  const top = decl.parentPath;
  if (
    !top?.isProgram() ||
    top.node.sourceType !== 'module' ||
    ['Map', 'Object', 'Function', 'Intl', 'ConstructorParameters', 'WeakRef', 'globalThis'].some((name) =>
      top.scope.getBinding(name),
    ) ||
    /\b(?:eval|with)\s*\(|\bDateTimeFormat\s*\.\s*prototype\b|\\u(?:[\da-fA-F]{4}|\{)/.test(unit.text)
  )
    return out;
  const at = fn.path.node.end!;
  if (!/^[ \t]*(?:\r?\n|$)/.test(unit.text.slice(at))) return out;
  const nl = unit.text.includes('\r\n') ? '\r\n' : '\n';
  fn.path.traverse({
    Function(p) {
      p.skip();
    },
    NewExpression(p) {
      const n = p.node;
      const member = p.parentPath;
      const [locale, opts] = n.arguments;
      if (
        !t.isMemberExpression(n.callee) ||
        n.callee.computed ||
        !t.isIdentifier(n.callee.object, { name: 'Intl' }) ||
        !t.isIdentifier(n.callee.property, { name: 'DateTimeFormat' }) ||
        p.scope.getBinding('Intl') ||
        !member.isMemberExpression() ||
        member.node.object !== n ||
        member.node.computed ||
        !t.isIdentifier(member.node.property, { name: 'formatToParts' }) ||
        !member.parentPath.isCallExpression() ||
        member.parentPath.node.callee !== member.node ||
        member.parentPath.node.start !== n.start ||
        n.arguments.length !== 2 ||
        !locale ||
        !opts ||
        !(t.isStringLiteral(locale) || t.isIdentifier(locale)) ||
        !privateOptions(p, opts) ||
        repeated(p, fn.path)
      )
        return;
      const callSite = member.parentPath;
      const surrounding = callSite.parentPath;
      if (
        surrounding.isConditionalExpression() &&
        t.isCallExpression(surrounding.node.test) &&
        t.isIdentifier(surrounding.node.test.callee) &&
        /^hasNativeDateFormatter\d*$/.test(surrounding.node.test.callee.name)
      )
        return;
      const name = localName(unit, 'getDateFormatter');
      const store = localName(unit, 'dateFormatters');
      const supported = localName(unit, 'hasNativeDateFormatter');
      const environment = localName(unit, 'dateFormatIntl');
      const call = name + '(Intl.DateTimeFormat, ' + code(unit, locale) + ', ' + code(unit, opts) + ')';
      // Test native data descriptors before evaluating either argument.
      // Accessors, replacements and absent methods take the untouched
      // expression, retaining evaluation order and engine error messages.
      const tail = unit.text.slice(n.end!, callSite.node.end!).replace(/^\s+(?=\.)/, '');
      const original = code(unit, n) + tail;
      const continuation =
        surrounding.isMemberExpression() && surrounding.node.object === callSite.node
          ? (unit.text.slice(callSite.node.end!).match(/^\s+(?=\.)/)?.[0].length ?? 0)
          : 0;
      const start = unit.text.lastIndexOf('\n', n.start!) + 1;
      const indent = unit.text.slice(start, n.start!).match(/^[ \t]*/)?.[0] ?? '';
      const gap = nl + indent;
      const guarded =
        '(' +
        gap +
        '  ' +
        supported +
        '()' +
        gap +
        '    ? ' +
        call +
        tail +
        gap +
        '    : ' +
        original +
        gap +
        ')';
      const text =
        nl +
        nl +
        helper(name, store, supported, environment, typedFile.test(unit.file)).replaceAll('\n', nl);
      const replacement = change(callSite.node, guarded);
      replacement.end += continuation;
      const source = edit(unit, fn, [replacement, { start: at, end: at, text }]);
      if (source)
        out.push({
          source,
          rule: {
            id: 'intl-date-format',
            strategy: 'cache',
            line: n.loc!.start.line,
            title: 'Reuse date formatters for explicit locales and time zones',
            reason:
              'Keep at most eight native formatters in the module, keyed by string options. Format every date separately and bypass the cache for defaults or custom values.',
          },
        });
    },
  });
  return out;
}
