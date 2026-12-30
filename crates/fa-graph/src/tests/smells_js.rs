//! JavaScript and TypeScript smells: a positive case and a near miss for each.

use super::*;
use fa_core::graph::SmellKind::*;

#[test]
fn nested_loop_over_two_independent_arrays() {
    let f = js(
        "function f(a, b) {\n  const out = [];\n  for (const x of a) {\n    for (const y of b) { out.push([x, y]); }\n  }\n  return out;\n}\n",
    );
    assert!(has_smell(&f, "f", NestedLoop));
}

#[test]
fn nested_loop_with_callbacks_counts_too() {
    let f = js("function f(a, b) { return a.map((x) => b.map((y) => [x, y])); }\n");
    assert!(has_smell(&f, "f", NestedLoop));
}

#[test]
fn nested_loop_over_the_items_own_field_is_fine() {
    let f = js("function f(rows) { return rows.map((r) => r.cells.map((c) => c.v)); }\n");
    assert!(!has_smell(&f, "f", NestedLoop));
}

#[test]
fn linear_search_includes_in_a_loop() {
    let f = js("function f(items, wanted) {\n  return items.filter((x) => wanted.includes(x));\n}\n");
    assert!(has_smell(&f, "f", LinearSearchInLoop));
}

#[test]
fn linear_search_in_a_set_or_a_literal_list_is_fine() {
    let f = js(
        "function f(items, wanted) {\n  const w = new Set(wanted);\n  return items.filter((x) => w.has(x));\n}\nfunction g(items) {\n  return items.filter((x) => ['a', 'b'].includes(x));\n}\nfunction h(items) {\n  return items.filter((x) => x.tags.includes('new'));\n}\n",
    );
    assert!(!has_smell(&f, "f", LinearSearchInLoop));
    assert!(!has_smell(&f, "g", LinearSearchInLoop), "a literal list is tiny");
    assert!(!has_smell(&f, "h", LinearSearchInLoop), "the item's own field");
}

#[test]
fn string_concat_in_a_loop() {
    let f = js("function f(parts) {\n  let s = '';\n  for (const p of parts) { s += p; }\n  return s;\n}\n");
    assert!(has_smell(&f, "f", StringConcatInLoop));
}

#[test]
fn numeric_accumulation_is_not_string_concat() {
    let f = js("function f(parts) {\n  let n = 0;\n  for (const p of parts) { n += p.size; }\n  return n;\n}\n");
    assert!(!has_smell(&f, "f", StringConcatInLoop));
}

#[test]
fn regex_constructed_in_a_loop() {
    let f = js("function f(lines) {\n  return lines.filter((l) => new RegExp('^a+').test(l));\n}\n");
    assert!(has_smell(&f, "f", RegexCompileInLoop));
}

#[test]
fn a_regex_literal_hoisted_out_of_the_loop_is_fine() {
    let f = js("const RE = /^a+/;\nfunction f(lines) { return lines.filter((l) => RE.test(l)); }\n");
    assert!(!has_smell(&f, "f", RegexCompileInLoop));
}

#[test]
fn sort_in_a_loop() {
    let f = js("function f(items, qs) {\n  return qs.map((q) => items.sort()[0]);\n}\n");
    assert!(has_smell(&f, "f", SortInLoop));
}

#[test]
fn sorting_each_items_own_list_is_still_a_sort_in_a_loop() {
    let f = js("function f(groups) { return groups.map((g) => g.sort()); }\n");
    assert!(has_smell(&f, "f", SortInLoop), "the spec has no exception for the loop's own item");
}

#[test]
fn a_sort_outside_every_loop_is_fine() {
    let f = js("function f(groups) { const s = groups.sort(); return s.map((g) => g.length); }\n");
    assert!(!has_smell(&f, "f", SortInLoop));
}

#[test]
fn printing_and_logging_in_a_loop_are_io_in_a_loop() {
    let f = js("function f(items) {\n  for (const x of items) { console.log(x); }\n}\n");
    assert!(has_smell(&f, "f", IoInLoop), "console.log is io, so the loop has io in it");
    let g = js("function g(items) { console.log(items.length); return items; }\n");
    assert!(!has_smell(&g, "g", IoInLoop), "one log outside any loop");
}

#[test]
fn io_in_a_loop() {
    let f = js(
        "const fs = require('fs');\nfunction f(paths) {\n  const out = [];\n  for (const p of paths) { out.push(fs.readFileSync(p, 'utf8')); }\n  return out;\n}\n",
    );
    assert!(has_smell(&f, "f", IoInLoop));
}

#[test]
fn logging_on_a_way_out_of_the_loop_is_not_io_on_every_pass() {
    // marked's blockTokens: the error path logs and stops, so the log runs once at most.
    let silent = js(
        "function f(src, opts) {\n  while (src) {\n    if (src.length > 3) {\n      if (opts.silent) {\n        console.error('Infinite loop');\n        break;\n      } else {\n        throw new Error('Infinite loop');\n      }\n    }\n    src = src.slice(1);\n  }\n}\n",
    );
    assert!(!has_smell(&silent, "f", IoInLoop), "a log followed by the break that ends the one loop");
    let bail = js(
        "const fs = require('fs');\nfunction f(paths) {\n  for (const p of paths) {\n    if (!p) {\n      fs.writeFileSync('log.txt', 'empty path');\n      return null;\n    }\n    use(p);\n  }\n}\n",
    );
    assert!(!has_smell(&bail, "f", IoInLoop), "a write followed by a return");
    let raised = js(
        "function f(items) {\n  for (const x of items) {\n    if (x < 0) {\n      throw new Error(read(x));\n    }\n    use(x);\n  }\n}\nconst fs = require('fs');\nfunction read(x) { return fs.readFileSync(String(x), 'utf8'); }\n",
    );
    assert!(!has_smell(&raised, "f", IoInLoop), "a call inside the thrown error");
}

#[test]
fn logging_that_does_not_end_the_loop_is_still_io_in_a_loop() {
    // the same calls, but the pass goes on afterwards
    let goes_on = js(
        "function f(items) {\n  for (const x of items) {\n    if (x < 0) {\n      console.error('negative', x);\n    }\n    use(x);\n  }\n}\n",
    );
    assert!(has_smell(&goes_on, "f", IoInLoop), "no exit after the log");
    let skipped = js(
        "function f(items) {\n  for (const x of items) {\n    if (x < 0) {\n      console.error('negative', x);\n      continue;\n    }\n    use(x);\n  }\n}\n",
    );
    assert!(has_smell(&skipped, "f", IoInLoop), "a continue starts the next pass");
    let switched = js(
        "function f(items) {\n  for (const x of items) {\n    switch (x.kind) {\n      case 'a':\n        console.log(x);\n        break;\n      default:\n        use(x);\n    }\n  }\n}\n",
    );
    assert!(has_smell(&switched, "f", IoInLoop), "a break inside a switch only ends the case");
    let inner = js(
        "function f(rows) {\n  for (const r of rows) {\n    for (const c of r) {\n      if (c < 0) {\n        console.error('bad', c);\n        break;\n      }\n    }\n  }\n}\n",
    );
    assert!(has_smell(&inner, "f", IoInLoop), "a break out of an inner loop leaves the outer one running");
    let caught = js(
        "function f(items) {\n  for (const x of items) {\n    try {\n      console.error('trying', x);\n      throw new Error('no');\n    } catch (e) {\n      use(e);\n    }\n  }\n}\n",
    );
    assert!(has_smell(&caught, "f", IoInLoop), "a throw that the loop itself catches");
    let callback = js("function f(items) {\n  items.forEach((x) => {\n    console.log(x);\n    return;\n  });\n}\n");
    assert!(has_smell(&callback, "f", IoInLoop), "a return in a callback ends one pass, not the loop");
    let after = js("function f(items) {\n  for (const x of items) {\n    console.log(x);\n  }\n  return items;\n}\n");
    assert!(has_smell(&after, "f", IoInLoop), "what follows the loop says nothing about its passes");
}

#[test]
fn io_outside_loops_is_fine() {
    let f = js(
        "const fs = require('fs');\nfunction f(p) {\n  const t = fs.readFileSync(p, 'utf8');\n  return t.split('\\n').map((l) => l.trim());\n}\n",
    );
    assert!(!has_smell(&f, "f", IoInLoop));
}

#[test]
fn await_in_a_for_of_loop() {
    let f = js(
        "async function f(urls) {\n  const out = [];\n  for (const u of urls) { out.push(await fetch(u)); }\n  return out;\n}\n",
    );
    assert!(has_smell(&f, "f", AwaitInLoop));
}

#[test]
fn await_with_promise_all_is_fine() {
    let f = js("async function f(urls) {\n  return await Promise.all(urls.map((u) => fetch(u)));\n}\n");
    assert!(!has_smell(&f, "f", AwaitInLoop));
}

#[test]
fn an_await_inside_an_async_callback_does_not_wait_for_the_outer_loop() {
    let f = js(
        "async function f(urls) {\n  await Promise.all(urls.map(async (u) => { const r = await fetch(u); return r; }));\n}\n",
    );
    assert!(!has_smell(&f, "f", AwaitInLoop));
}

#[test]
fn deep_copy_with_json_roundtrip_is_one_deep_copy_smell() {
    let f = js(
        "function f(tpl, n) {\n  const out = [];\n  for (let i = 0; i < n; i++) { out.push(JSON.parse(JSON.stringify(tpl))); }\n  return out;\n}\n",
    );
    assert!(has_smell(&f, "f", DeepCopyInLoop));
    assert!(!has_smell(&f, "f", SerializeInLoop), "the round trip is reported once, as a deep copy");
}

#[test]
fn cloning_the_items_own_value_is_a_deep_copy_in_a_loop() {
    let f = js("function f(rows) { return rows.map((r) => structuredClone(r)); }\n");
    assert!(has_smell(&f, "f", DeepCopyInLoop));
    let g = js(
        "function g(rows) { const out = []; for (const r of rows) { out.push(JSON.parse(JSON.stringify(r))); } return out; }\n",
    );
    assert!(has_smell(&g, "g", DeepCopyInLoop), "the JSON round trip of the loop variable");
    assert!(!has_smell(&g, "g", SerializeInLoop), "...is reported once, as a deep copy");
}

#[test]
fn a_deep_copy_outside_every_loop_is_fine() {
    let f = js("function f(a) { const b = structuredClone(a); return b.map((x) => x + 1); }\n");
    assert!(!has_smell(&f, "f", DeepCopyInLoop));
}

#[test]
fn serialising_in_a_loop() {
    let f = js(
        "function f(cfg, n) {\n  const out = [];\n  for (let i = 0; i < n; i++) { out.push(JSON.stringify(cfg)); }\n  return out;\n}\n",
    );
    assert!(has_smell(&f, "f", SerializeInLoop));
}

#[test]
fn serialising_once_is_fine() {
    let f = js("function f(rows) { return JSON.stringify(rows.map((r) => r.id)); }\n");
    assert!(!has_smell(&f, "f", SerializeInLoop));
}

#[test]
fn array_shift_in_a_loop() {
    let f = js("function f(q) {\n  const out = [];\n  while (q.length) { out.push(q.shift()); }\n  return out;\n}\n");
    assert!(has_smell(&f, "f", QueueOnArrayInLoop));
}

#[test]
fn pop_from_the_end_is_fine() {
    let f = js("function f(q) {\n  const out = [];\n  while (q.length) { out.push(q.pop()); }\n  return out;\n}\n");
    assert!(!has_smell(&f, "f", QueueOnArrayInLoop));
}

#[test]
fn typescript_recursion_without_memo() {
    let f =
        ts("export function fib(n: number): number {\n  if (n < 2) return n;\n  return fib(n - 1) + fib(n - 2);\n}\n");
    assert!(has_smell(&f, "fib", RecursionWithoutMemo));
}

#[test]
fn a_memoised_or_single_branch_recursion_is_fine() {
    let f = ts(
        "const memo = new Map<number, number>();\nexport function fib(n: number): number {\n  if (n < 2) return n;\n  const hit = memo.get(n);\n  if (hit !== undefined) return hit;\n  const v = fib(n - 1) + fib(n - 2);\n  memo.set(n, v);\n  return v;\n}\nexport function fact(n: number): number { return n < 2 ? 1 : n * fact(n - 1); }\n",
    );
    assert!(!has_smell(&f, "fib", RecursionWithoutMemo));
    assert!(!has_smell(&f, "fact", RecursionWithoutMemo));
}

#[test]
fn repeated_work_reading_a_fixed_file_on_every_call() {
    let f = js(
        "const fs = require('fs');\nfunction rates() {\n  return JSON.parse(fs.readFileSync('rates.json', 'utf8'));\n}\n",
    );
    assert!(has_smell(&f, "rates", RepeatedWork));
}

#[test]
fn reading_the_file_a_parameter_names_is_fine() {
    let f = js("const fs = require('fs');\nfunction read(p) { return fs.readFileSync(p, 'utf8'); }\n");
    assert!(!has_smell(&f, "read", RepeatedWork));
}

#[test]
fn heavy_top_level_import_in_javascript() {
    let f = js(
        "import _ from 'lodash';\nimport path from 'path';\nexport function a(x) { return _.uniq(x); }\nexport function b(p) { return path.basename(p); }\n",
    );
    let s = sym(&f, "a").smells.iter().find(|s| s.kind == HeavyTopLevelImport).expect("smell");
    assert_eq!(s.line, 1);
    assert!(has_smell(&f, "b", HeavyTopLevelImport), "any module used by exactly one function, not only big ones");
}

#[test]
fn a_js_import_used_by_two_functions_or_at_load_time_is_not_lazy_material() {
    let two = js(
        "import _ from 'lodash';\nexport function a(x) { return _.uniq(x); }\nexport function b(x) { return _.sum(x); }\n",
    );
    assert!(!has_smell(&two, "a", HeavyTopLevelImport) && !has_smell(&two, "b", HeavyTopLevelImport));
    let at_load = js("import _ from 'lodash';\nconst ids = _.range(3);\nexport function a() { return _.uniq(ids); }\n");
    assert!(!has_smell(&at_load, "a", HeavyTopLevelImport), "also used when the module loads");
    let default_value = js(
        "import _ from 'lodash';\nexport function a(x = _.noop) { return _.uniq(x); }\nexport function b() { return 1; }\n",
    );
    assert!(!has_smell(&default_value, "a", HeavyTopLevelImport), "a default value runs when the module loads");
    let relative = js("import { f } from './f.js';\nexport function a(x) { return f(x); }\n");
    assert!(!has_smell(&relative, "a", HeavyTopLevelImport), "a project file is not a library to load lazily");
}

#[test]
fn a_type_only_import_of_a_heavy_library_is_free() {
    let f = ts("import type { Dayjs } from 'dayjs';\nexport function a(d: Dayjs) { return d; }\n");
    assert!(!has_smell(&f, "a", HeavyTopLevelImport));
}

#[test]
fn a_js_method_with_no_parameters_that_calls_this_is_not_constant() {
    let f = js(
        "class T {\n  total() {\n    let t = 0;\n    for (let i = 0; i < 100; i++) { t += this.price(i); }\n    return t;\n  }\n}\n",
    );
    assert!(!has_smell(&f, "T.total", RepeatedWork));
    let g = js(
        "function table() {\n  let t = 0;\n  for (let i = 0; i < 100; i++) { t += Math.sqrt(i); }\n  return t;\n}\n",
    );
    assert!(has_smell(&g, "table", RepeatedWork));
}

#[test]
fn a_reducer_that_builds_a_string_concatenates_on_every_item() {
    for body in [
        "return p.reduce((out, x) => out + x + ',', '');",
        "return p.reduce((out, x) => `${out}<li>${x}</li>`, '<ul>');",
        "return p.reduce((out, x) => { out += x; return out; }, '');",
        "return p.reduceRight((out, x) => (x.ok ? out.concat(x.name) : out), '');",
        "return p.reduce(function (out, x) { return x + out; }, String(p.length));",
        "const start = ''; return p.reduce((out, x) => out + x, start);",
        "return _.reduce(p, (out, x) => out + x, '');",
    ] {
        let f = js(&format!("function f(p) {{\n  {body}\n}}\n"));
        assert!(has_smell(&f, "f", StringConcatInLoop), "{body}");
    }
}

#[test]
fn a_reducer_that_adds_numbers_or_builds_a_list_is_not_string_concat() {
    for body in [
        "return p.reduce((n, x) => n + x, 0);",
        "return p.reduce((n, x) => n + x.length, 0);",
        "return p.reduce((n, x) => n + x);",
        "return p.reduce((all, x) => all.concat(x), []);",
        "return p.reduce((out, x) => (x > out.length ? x : out), '');",
        "return p.reduce((out, x) => `${out}`, '') + p.join('');",
        "let n = 0; for (const x of p) { n = n + x + 1; } const out = p.reduce((a, x) => a, ''); return n + out;",
    ] {
        let f = js(&format!("function f(p) {{\n  {body}\n}}\n"));
        assert!(!has_smell(&f, "f", StringConcatInLoop), "{body}");
    }
}

#[test]
fn every_way_of_adding_to_a_string_in_a_loop_is_seen() {
    for (start, step) in [
        ("''", "s = s + x + ',';"),
        ("''", "s = x + s;"),
        ("''", "s = `${s}${x}`;"),
        ("''", "s = s.concat(x);"),
        ("''", "s = x ? s + x : s;"),
        ("p.join(',')", "s += x;"),
        ("p.title + '\\n'", "s += x;"),
        ("p.title.trim()", "s += x;"),
    ] {
        let f =
            js(&format!("function f(p) {{\n  let s = {start};\n  for (const x of p) {{ {step} }}\n  return s;\n}}\n"));
        assert!(has_smell(&f, "f", StringConcatInLoop), "{start} {step}");
    }
}

#[test]
fn a_string_is_followed_through_one_other_name() {
    for text in [
        "function f(p) {\n  const empty = '';\n  let s = empty;\n  p.forEach((x) => {\n    s += x;\n  });\n  return s;\n}\n",
        "const HEAD = '<ul>';\nfunction f(p) {\n  let s = HEAD;\n  for (const x of p) { s += x; }\n  return s;\n}\n",
        "let buf = '';\nfunction f(p) {\n  for (const x of p) { buf += x; }\n}\n",
    ] {
        assert!(has_smell(&js(text), "f", StringConcatInLoop), "{text}");
    }
}

#[test]
fn a_value_made_from_itself_or_a_number_does_not_start_a_string() {
    for text in [
        // Changing the string inside the loop does not make it a new one each pass.
        "function f(p) {\n  const total = 0;\n  let n = total;\n  for (const x of p) { n += x; }\n  return n;\n}\n",
        "function f(p) {\n  let out = [];\n  for (const x of p) { out = out.concat(x); }\n  return out;\n}\n",
        "let n = 0;\nfunction f(p) {\n  for (const x of p) { n += x; }\n}\n",
        "const HEAD = '';\nfunction f(p) {\n  let HEAD = 0;\n  for (const x of p) { HEAD += x; }\n  return HEAD;\n}\n",
        "function f(p) {\n  for (const x of p) {\n    let s = x.trim();\n    s += '!';\n    x.out = s;\n  }\n}\n",
    ] {
        assert!(!has_smell(&js(text), "f", StringConcatInLoop), "{text}");
    }
    let f = js(
        "function f(p) {\n  let s = '';\n  for (const x of p) {\n    s += x;\n    s = s.trim();\n  }\n  return s;\n}\n",
    );
    assert!(has_smell(&f, "f", StringConcatInLoop), "trimming the string does not start it over");
}

#[test]
fn searching_a_string_or_a_set_under_another_name_is_not_a_list_search() {
    for text in [
        "function f(words, line) {\n  const hay = line.toLowerCase();\n  return words.some((w) => hay.includes(w));\n}\n",
        "function f(words, parts) {\n  const hay = parts.join(' ');\n  return words.filter((w) => hay.includes(w));\n}\n",
        "function f(words) {\n  const text = 'abc';\n  const hay = text;\n  return words.filter((w) => hay.includes(w));\n}\n",
        "function f(items, ids) {\n  const known = new Set(ids);\n  const s = known;\n  return items.filter((x) => s.includes(x));\n}\n",
    ] {
        assert!(!has_smell(&js(text), "f", LinearSearchInLoop), "{text}");
    }
    let f = js(
        "function f(items, ids) {\n  const list = [...ids];\n  const s = list;\n  return items.filter((x) => s.includes(x));\n}\n",
    );
    assert!(has_smell(&f, "f", LinearSearchInLoop), "another name for a list is still a list");
}

#[test]
fn a_built_in_passed_to_an_iterator_runs_once_per_item() {
    for (body, kind) in [
        ("return p.map(JSON.parse);", SerializeInLoop),
        ("p.forEach(JSON.stringify);", SerializeInLoop),
        ("const parse = JSON.parse; return p.map((x) => parse(x));", SerializeInLoop),
        ("const parse = JSON.parse; return p.map(parse);", SerializeInLoop),
        ("return p.map(structuredClone);", DeepCopyInLoop),
        ("const Pattern = RegExp; return p.filter((x) => new Pattern('^a').test(x));", RegexCompileInLoop),
    ] {
        let f = js(&format!("function f(p) {{\n  {body}\n}}\n"));
        assert!(has_smell(&f, "f", kind), "{body}");
    }
}

#[test]
fn a_built_in_outside_a_loop_or_a_method_of_ones_own_is_not_one() {
    for body in [
        "return JSON.parse(p);",
        "const parse = JSON.parse; return parse(p);",
        "return p.map(this.parse);",
        "return p.find(JSON.parse);",
        "let parse = JSON.parse; parse = Number; return p.map((x) => parse(x));",
    ] {
        let f = js(&format!("function f(p) {{\n  {body}\n}}\n"));
        assert!(!has_smell(&f, "f", SerializeInLoop), "{body}");
    }
}
