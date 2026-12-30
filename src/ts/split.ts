import * as t from '@babel/types';
import type { Scope } from '@babel/traverse';
import { change, code, edit, type Unit, type NamedFunction } from './syntax.js';
import { touchesSplitBuiltins } from './prefix.js';
import { indent, localName, repeated } from './membership.js';
import type { Rewrite } from '../model.js';

// A literal separator followed by one greedy capture of the entire remainder.
// With String.split the capture is element 1 and the trailing empty string is
// element 2. A + capture needs at least one code unit after the separator.
export function separator(scope: Scope, arg: t.Node | null | undefined) {
  if (t.isIdentifier(arg)) {
    const binding = scope.getBinding(arg.name);
    if (
      !binding?.constant ||
      binding.kind !== 'const' ||
      binding.referencePaths.length !== 1 ||
      binding.referencePaths[0]?.node !== arg ||
      !binding.path.isVariableDeclarator() ||
      !t.isIdentifier(binding.path.node.id) ||
      !binding.path.parentPath.parentPath?.isProgram()
    )
      return;
    const init = binding.path.node.init;
    arg = init;
  }
  if (t.isStringLiteral(arg) && arg.value.length === 1) return arg;
  if (t.isRegExpLiteral(arg) && !/[^gs]/.test(arg.flags)) return arg;
}

export function remainder(scope: Scope, value: t.Node | null | undefined) {
  const arg = separator(scope, value);
  if (!t.isRegExpLiteral(arg)) return;
  for (const atom of ['[^]', '[\\s\\S]', '[\\S\\s]', ...(arg.flags.includes('s') ? ['.'] : [])]) {
    for (const quantifier of ['+', '*']) {
      const suffix = '(' + atom + quantifier + ')';
      if (!arg.pattern.endsWith(suffix)) continue;
      const literal = arg.pattern.slice(0, -suffix.length);
      if (!/^[a-zA-Z0-9:=,;#%&@_~! -]$/.test(literal)) return;
      return { delimiter: literal, nonempty: quantifier === '+' };
    }
  }
}

export function splitRemainder(unit: Unit, fn: NamedFunction) {
  const out: { source: string; rule: Rewrite }[] = [];
  if (
    !unit.text.includes('.split') ||
    /\bRegExp\s*(?:\.|\[)/.test(unit.text) ||
    touchesSplitBuiltins(unit, fn, true)
  )
    return out;
  fn.path.traverse({
    CallExpression(p) {
      const call = p.node;
      const member = call.callee;
      if (
        !t.isMemberExpression(member) ||
        !t.isIdentifier(member.object) ||
        member.computed ||
        !t.isIdentifier(member.property, { name: 'split' }) ||
        call.arguments.length !== 1 ||
        call.typeArguments ||
        !repeated(p, fn.path)
      )
        return;
      const binding = p.scope.getBinding(member.object.name);
      if (!binding?.constant || !['param', 'const', 'let'].includes(binding.kind)) return;
      const split = remainder(p.scope, call.arguments[0]);
      if (!split) return;
      const init = p.parentPath;
      if (!init.isVariableDeclarator() || init.node.init !== call || !t.isIdentifier(init.node.id)) return;
      const declaration = init.parentPath;
      if (
        !declaration.isVariableDeclaration({ kind: 'const' }) ||
        declaration.node.declarations.length !== 1 ||
        !declaration.parentPath.isBlockStatement()
      )
        return;
      const name = member.object.name;
      const idx = localName(unit, 'separatorIndex');
      const pos = declaration.node.start!;
      const nl = unit.text.includes('\r\n') ? '\r\n' : '\n';
      const padding = indent(unit, pos);
      const line = unit.text.slice(unit.text.lastIndexOf('\n', pos - 1) + 1, pos);
      const gap = line.trim() ? ' ' : nl + padding;
      // A hoisted function can run before a module-level const is initialized.
      // Keep that read on the string path. Custom receivers still run the original call.
      const arg = call.arguments[0];
      const ready = t.isIdentifier(arg) ? ` && ${arg.name} !== null` : '';
      const first = `const ${idx} = typeof ${name} === 'string'${ready} ? ${name}.indexOf('${split.delimiter}') : null;`;
      const miss = idx + ' < 0' + (split.nonempty ? ' || ' + idx + ' === ' + name + '.length - 1' : '');
      const fallback = code(unit, call);
      const expr = `${idx} === null ? ${fallback}${gap}  : ${miss} ? [${name}]${gap}  : [${name}.slice(0, ${idx}), ${name}.slice(${idx} + 1), '']`;
      const source = edit(unit, fn, [{ start: pos, end: pos, text: first + gap }, change(call, expr)]);
      if (source)
        out.push({
          source,
          rule: {
            id: 'split-remainder',
            strategy: 'algorithm',
            title: 'Split at the first ' + JSON.stringify(split.delimiter),
            line: call.loc!.start.line,
            reason:
              'Use a literal search inside the loop. Preserve the captured suffix, missing separators and trailing empty field. Check for callers relying on global RegExp match state.',
          },
        });
    },
  });
  return out;
}
