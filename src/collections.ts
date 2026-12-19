import type { Attempt } from './model.js';

// Replace only an entire recognized membership loop. The trial must still pass
// all normal gates. Type checks retain the slow path for heterogeneous inputs.
export function indexedCollection(text: string, attempt: Attempt): string | undefined {
  const file = attempt.focus.file;
  const normalized = text.replaceAll('\r\n', '\n');
  const transform = (pattern: RegExp, render: (...parts: string[]) => string) => {
    const m = pattern.exec(normalized);
    if (!m) return;
    const line = normalized.slice(0, m.index).split('\n').length;
    const inlinedRustCallee =
      file.endsWith('.rs') && !!m[1] && attempt.focus.name === 'main' && normalized.includes(m[1] + '(');
    if (
      attempt.focus.name !== '[workload]' &&
      !inlinedRustCallee &&
      Math.abs(line - attempt.focus.line) > 6
    )
      return;
    const out = normalized.slice(0, m.index) + render(...m) + normalized.slice(m.index + m[0].length);
    return text.includes('\r\n') ? out.replaceAll('\n', '\r\n') : out;
  };
  if (file.endsWith('.rb'))
    return transform(
      /^def (\w+)\((\w+)\)\n  (\w+) = \[\]\n  \2.each do \|(\w+)\|\n    \3 << \4 unless \3.include\?\(\4\)\n  end\n  \3\nend$/m,
      (body, name, input) => `def ${name}(${input})
  return ${input}.uniq if ${input}.instance_of?(Array) && ${input}.all? { |x| x.instance_of?(Integer) }
${body.split('\n').slice(1).join('\n')}`,
    );
  if (file.endsWith('.php'))
    return transform(
      /^function (\w+)\(array \$(\w+)\): array \{\n    \$(\w+) = \[\];\n    foreach \(\$\2 as \$(\w+)\) \{\n        if \(!in_array\(\$\4, \$\3, true\)\) \$\3\[\] = \$\4;\n    \}\n    return \$\3;\n\}/m,
      (body, name, input) => `function ${name}(array $${input}): array {
    if (count(array_filter($${input}, 'is_int')) === count($${input})) {
        return array_keys(array_fill_keys($${input}, true));
    }
${body.split('\n').slice(1).join('\n')}`,
    );
  if (file.endsWith('.go'))
    return transform(
      /^func (\w+)\((\w+) \[\]int\) \[\]int \{\s+var (\w+) \[\]int\s+for _, (\w+) := range \2 \{\s+(\w+) := false\s+for _, (\w+) := range \3 \{\s+if \4 == \6 \{\s+\5 = true\s+break\s+\}\s+\}\s+if !\5 \{\s+\3 = append\(\3, \4\)\s+\}\s+\}\s+return \3\s+\}$/m,
      (_, name, input) => `func ${name}(${input} []int) []int {
	var out []int
	seen := make(map[int]struct{})
	for _, value := range ${input} {
		if _, ok := seen[value]; !ok {
			seen[value] = struct{}{}
			out = append(out, value)
		}
	}
	return out
}`,
    );
  if (file.endsWith('.rs'))
    return transform(
      /^fn (\w+)\((\w+): &\[(i32|u32|u64|i64|usize)\]\) -> usize \{\s+let mut (\w+) = Vec::new\(\);\s+for (\w+) in \2 \{\s+if !\4.contains\(\5\) \{\s+\4.push\(\*\5\);\s+\}\s+\}\s+\4.len\(\)\s+\}$/m,
      (_, name, input, ty) => `fn ${name}(${input}: &[${ty}]) -> usize {
    ${input}.iter().copied().collect::<std::collections::HashSet<_>>().len()
}`,
    );
  if (file.endsWith('.java'))
    return transform(
      /static int (\w+)\(int\[\] (\w+)\) \{\s+var (\w+) = new ArrayList<Integer>\(\);\s+for \(int (\w+) : \2\) if \(!\3.contains\(\4\)\) \3.add\(\4\);\s+return \3.size\(\);\s+\}/,
      (_, name, input) => `static int ${name}(int[] ${input}) {
        var unique = new java.util.HashSet<Integer>();
        for (int value : ${input}) unique.add(value);
        return unique.size();
    }`,
    );
  if (file.endsWith('.cs'))
    return transform(
      /static int (\w+)\(int\[\] (\w+)\) \{\s+var (\w+) = new List<int>\(\);\s+foreach \(var (\w+) in \2\) if \(!\3.Contains\(\4\)\) \3.Add\(\4\);\s+return \3.Count;\s+\}/,
      (_, name, input) => `static int ${name}(int[] ${input}) {
        return new System.Collections.Generic.HashSet<int>(${input}).Count;
    }`,
    );
  if (file.endsWith('.swift'))
    return transform(
      /func (\w+)\(_ (\w+): \[Int\]\) -> Int \{\s+var (\w+) = \[Int\]\(\)\s+for (\w+) in \2 where !\3.contains\(\4\) \{ \3.append\(\4\) \}\s+return \3.count\s+\}/,
      (_, name, input) => `func ${name}(_ ${input}: [Int]) -> Int {
    return Set(${input}).count
}`,
    );
  if (/\.(cpp|cxx|cc)$/.test(file)) {
    const result = transform(
      /^int (\w+)\(const std::vector<int>& (\w+)\) \{\s+std::vector<int> (\w+);\s+for \(int (\w+) : \2\) \{\s+bool (\w+) = false;\s+for \(int (\w+) : \3\) if \(\6 == \4\) \{ \5 = true; break; \}\s+if \(!\5\) \3.push_back\(\4\);\s+\}\s+return static_cast<int>\(\3.size\(\)\);\s+\}$/m,
      (_, name, input) => `int ${name}(const std::vector<int>& ${input}) {
    std::unordered_set<int> unique(${input}.begin(), ${input}.end());
    return static_cast<int>(unique.size());
}`,
    );
    if (result)
      return normalized.includes('#include <unordered_set>')
        ? result
        : '#include <unordered_set>\n' + result;
  }
}
