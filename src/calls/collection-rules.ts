import type { Rewrite, SymbolRef } from '../model.js';
import { declarations, type Token } from './native.js';
import { rust } from './rust.js';
import { go } from './go.js';

// Recognize complete, side-effect-free membership loops only. The scanner
// bounds the exact declaration. No string, comment or macro token is erased
// before matching the declaration and body against the supported grammar.
function words(source: string) {
  return source.match(/[A-Za-z_]\w*|\d+\w*|::|:=|->|==|\+\+|\+=|\S/g)?.join(' ') ?? '';
}

function rustDistinct(head: string, body: string) {
  const sig =
    /^fn \w+ \( (\w+) : & \[ ([iu](?:8|16|32|64|128|size)) \] (?:, )?\) -> (usize|Vec < \2 >)$/.exec(head);
  if (!sig) return;
  const match =
    /^let mut (\w+) = Vec :: new \( \) ; for (\w+) in (\w+)(?: \. iter \( \))? \{ if ! \1 \. contains \( \2 \) \{ \1 \. push \( \* \2 \) ; \} \} \1( \. len \( \))?$/.exec(
      body,
    );
  if (!match) return;
  const [, out, item, input, length] = match;
  if (input !== sig[1] || new Set([out, item, input]).size !== 3 || !!length !== (sig[3] === 'usize'))
    return;
  const kind = length ? 'distinct-count' : 'distinct-values';
  // A byte has only 256 possible keys, even when interpreted as signed.
  if (sig[2] === 'u8' || sig[2] === 'i8')
    return {
      kind,
      code: `
    let mut fa_membership = [false; 256];
    let mut ${out} = ${length ? '0' : 'Vec::new()'};
    for ${item} in ${input} {
        let fa_slot = &mut fa_membership[${item}.to_ne_bytes()[0] as usize];
        if !*fa_slot {
            *fa_slot = true;
            ${length ? `${out} += 1;` : `${out}.push(*${item});`}
        }
    }
    ${out}
`,
    };
  // Short vectors can beat hashing even for millions of repeated probes.
  // Switch only on distinct key count. Preserve the prefix in discovery order.
  const insert = length
    ? `fa_membership.insert(*${item});`
    : `if fa_membership.insert(*${item}) {
            ${out}.push(*${item});
        }`;
  return {
    kind,
    code: `
    let mut ${out} = Vec::new();
    let mut fa_remaining = ${input}.iter();
    for ${item} in fa_remaining.by_ref() {
        if !${out}.contains(${item}) {
            ${out}.push(*${item});
            if ${out}.len() == 256 {
                break;
            }
        }
    }
    if fa_remaining.as_slice().is_empty() {
        return ${length ? `${out}.len()` : out};
    }
    let mut fa_membership: ::std::collections::HashSet<_> = ${out}.${length ? 'into_iter()' : 'iter().copied()'}.collect();
    for ${item} in fa_remaining {
        ${insert}
    }
    ${length ? 'fa_membership.len()' : out}
`,
  };
}

function rustLoop(head: string, body: string) {
  const sig =
    /^fn \w+ \( (\w+) : & \[ ([iu](?:8|16|32|64|128|size)) \] , (\w+) : & \[ \2 \] (?:, )?\) -> (usize|Vec < \2 >)$/.exec(
      head,
    );
  if (!sig) return;
  const filter = sig[4] !== 'usize';
  const loop = filter
    ? /^let mut (\w+) = Vec :: new \( \) ; for (\w+) in (\w+)(?: \. iter \( \))? \{ if (\w+) \. contains \( \2 \) \{ \1 \. push \( \* \2 \) ; \} \} \1$/
    : /^let mut (\w+) = 0(?:usize)? ; for (\w+) in (\w+)(?: \. iter \( \))? \{ if (\w+) \. contains \( \2 \) \{ \1 \+= 1 ; \} \} \1$/;
  const match = loop.exec(body);
  if (!match) return;
  const [, acc, item, values, lookup] = match;
  if (
    new Set([acc, item, values, lookup]).size !== 4 ||
    ![values, lookup].every((n) => n === sig[1] || n === sig[3])
  )
    return;
  return {
    kind: filter ? 'filter' : 'count',
    code: `
    let fa_membership: ::std::collections::HashSet<_> = ${lookup}.iter().copied().collect();
    let mut ${acc} = ${filter ? 'Vec::new()' : '0'};
    for ${item} in ${values} {
        if fa_membership.contains(${item}) {
            ${filter ? `${acc}.push(*${item});` : `${acc} += 1;`}
        }
    }
    ${acc}
`,
  };
}

function goLoop(head: string, body: string) {
  const sig =
    /^func \w+ \( (\w+) (?:\[ \] (\w+) )?, (\w+) \[ \] ((?:u?int)(?:8|16|32|64)?) (?:, )?\) int$/.exec(
      head,
    );
  if (!sig || (sig[2] && sig[2] !== sig[4])) return;
  const match =
    /^(?:(\w+) := 0|var (\w+) int)(?: ;)? for _ , (\w+) := range (\w+) \{ for _ , (\w+) := range (\w+) \{ if (\w+) == (\w+) \{ (\w+) \+\+(?: ;)? break(?: ;)? \}(?: ;)? \}(?: ;)? \}(?: ;)? return (\w+)(?: ;)?$/.exec(
      body,
    );
  if (!match) return;
  const [, init, decl, item, values, key, lookup, left, right, increment, ret] = match;
  const acc = init ?? decl;
  if (
    acc !== increment ||
    acc !== ret ||
    new Set([acc, item, key, values, lookup]).size !== 5 ||
    ![values, lookup].every((n) => n === sig[1] || n === sig[3]) ||
    !((left === item && right === key) || (left === key && right === item))
  )
    return;
  return {
    kind: 'count',
    code: `
	faMembership := map[${sig[4]}]struct{}{}
	for _, ${key} := range ${lookup} {
		faMembership[${key}] = struct{}{}
	}
	${acc} := 0
	for _, ${item} := range ${values} {
		if _, faPresent := faMembership[${item}]; faPresent {
			${acc}++
		}
	}
	return ${acc}
`,
  };
}

// The declaration scanner drops interiors of grouped imports. Check the
// complete use tree up to its actual semicolon, including nested groups.
function shadowedRustTypes(text: string, tokens: Token[]) {
  let useStart: number | undefined;
  const types = /\b(?:Vec|[iu](?:8|16|32|64|128|size))\b/;
  for (const [i, t] of tokens.entries()) {
    if (t.depth) continue;
    if (
      (t.value === 'std' || types.test(t.value)) &&
      ['as', 'mod', '#'].includes(tokens[i - 1]?.value ?? '')
    )
      return true;
    // A trait method on Vec can win method resolution before deref to
    // slice::contains. Without crate type information skip local traits
    // and imports that could bring custom extension traits into scope.
    if (t.value === 'trait') return true;
    if (t.value === 'use') useStart = t.end;
    if (useStart !== undefined && t.value === ';') {
      const imports = text.slice(useStart, t.start);
      if (imports.includes('*') || !/^\s*(?:::)?std\s*::/.test(imports)) return true;
      if (types.test(imports) && !/^(?::: )?std :: vec :: Vec$/.test(words(imports))) return true;
      useStart = undefined;
    }
  }
  return false;
}

export function collectionRule(
  text: string,
  focus: SymbolRef,
  mode: 'captured' | 'rust-distinct' = 'captured',
): { source: string; rule: Rewrite } | undefined {
  const language = focus.file.endsWith('.rs') ? 'rust' : focus.file.endsWith('.go') ? 'go' : undefined;
  if (!language || (mode === 'rust-distinct' && language !== 'rust')) return;
  if (mode === 'rust-distinct' && (!text.includes('contains') || !text.includes('push'))) return;
  const adapter = language === 'rust' ? rust : go;
  const bindings = adapter.discover(text, focus.file).filter((b) =>
    mode === 'captured'
      ? b.line === focus.line && b.name === focus.name
      : focus.name === '[workload]' ||
        // File-only evidence locates an explicit file::symbol at line 1.
        (focus.name === b.name && (focus.line === 1 || Math.abs(b.line - focus.line) <= 6)),
  );
  if (!bindings.length) return;
  const targets = new Map(bindings.map((b) => [b.name, b.line]));
  const tokens = declarations(text, language);
  const generated =
    language === 'rust' ? /^(?:fa_membership|fa_remaining|fa_slot)$/ : /^(?:faMembership|faPresent)$/;
  if (tokens.some((t) => !t.depth && generated.test(t.value))) return;
  if (language === 'rust' && shadowedRustTypes(text, tokens)) return;
  let result: { source: string; rule: Rewrite } | undefined;
  for (const [start, token] of tokens.entries()) {
    if (
      token.depth ||
      token.value !== (language === 'rust' ? 'fn' : 'func') ||
      targets.get(tokens[start + 1]?.value ?? '') !== token.line
    )
      continue;
    let open = start + 1;
    while (open < tokens.length && (tokens[open]!.depth || tokens[open]!.value !== '{')) open++;
    const end = tokens[open + 1];
    if (!end || end.value !== '}' || end.start - token.start > 8192) continue;
    const left = tokens[open]!;
    const head = words(text.slice(token.start, left.start));
    const body = words(text.slice(left.end, end.start));
    if ([...head.split(' '), ...body.split(' ')].some((word) => generated.test(word))) continue;
    const distinct = language === 'rust' ? rustDistinct(head, body) : undefined;
    if (!distinct && mode === 'rust-distinct') continue;
    const loop = distinct ?? (language === 'rust' ? rustLoop(head, body) : goLoop(head, body));
    if (!loop) continue;
    if (result) return; // Ambiguous workload. Never pick the first matching loop.
    const code = text.includes('\r\n') ? loop.code.replaceAll('\n', '\r\n') : loop.code;
    result = {
      source: text.slice(0, left.end) + code + text.slice(end.start),
      rule: {
        id: language + (distinct ? '-' : '-index-membership-') + loop.kind,
        line: token.line,
        strategy: 'algorithm',
        title: distinct ? 'Index distinct integer values' : 'Index repeated integer membership checks',
        reason: distinct
          ? 'Index first occurrences of integer values. This preserves input order and can cost extra memory.'
          : 'Build one set for the lookup slice. Each probe still contributes once per match, in its original order. The set uses extra memory.',
      },
    };
  }
  return result;
}
