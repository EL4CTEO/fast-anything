//! Python smells: for each one, a positive case and a near miss that must stay quiet.

use super::*;
use fa_core::graph::SmellKind::*;

#[test]
fn nested_loop_over_two_independent_collections() {
    let f = py(
        "def f(a, b):\n    out = []\n    for x in a:\n        for y in b:\n            out.append((x, y))\n    return out\n",
    );
    assert!(has_smell(&f, "f", NestedLoop));
    let s = &sym(&f, "f").smells[0];
    assert_eq!(s.line, 4);
    assert!(s.detail.contains("for y in b"), "{}", s.detail);
}

#[test]
fn nested_loop_over_the_current_items_own_parts_is_fine() {
    let f = py(
        "def f(rows):\n    n = 0\n    for row in rows:\n        for cell in row:\n            n += cell\n    return n\n",
    );
    assert!(!has_smell(&f, "f", NestedLoop));
}

#[test]
fn nested_loop_over_a_tiny_fixed_range_is_fine() {
    let f = py("def f(rows):\n    for r in rows:\n        for k in range(3):\n            r.touch(k)\n");
    assert!(!has_smell(&f, "f", NestedLoop));
}

#[test]
fn linear_search_in_a_loop_over_a_list() {
    let f = py(
        "def f(items, wanted):\n    out = []\n    for x in items:\n        if x in wanted:\n            out.append(x)\n    return out\n",
    );
    assert!(has_smell(&f, "f", LinearSearchInLoop));
}

#[test]
fn linear_search_with_a_set_built_first_is_fine() {
    let f = py(
        "def f(items, wanted):\n    wanted = set(wanted)\n    out = []\n    for x in items:\n        if x in wanted:\n            out.append(x)\n    return out\n",
    );
    assert!(!has_smell(&f, "f", LinearSearchInLoop));
}

#[test]
fn linear_search_through_index_in_a_loop() {
    let f = py(
        "def f(items, order):\n    pos = []\n    for x in items:\n        pos.append(order.index(x))\n    return pos\n",
    );
    assert!(has_smell(&f, "f", LinearSearchInLoop));
}

#[test]
fn membership_test_on_a_dict_or_a_string_needle_is_fine() {
    let f = py(
        "def f(items, table):\n    return [x for x in items if x in table]\n\ndef g(lines):\n    return [l for l in lines if 'error' in l]\n",
    );
    assert!(!has_smell(&f, "f", LinearSearchInLoop), "named like a lookup table");
    assert!(!has_smell(&f, "g", LinearSearchInLoop), "substring test on the loop's own item");
}

#[test]
fn string_concat_in_a_loop() {
    let f = py("def f(parts):\n    s = ''\n    for p in parts:\n        s += p\n    return s\n");
    assert!(has_smell(&f, "f", StringConcatInLoop));
}

#[test]
fn string_concat_of_a_fresh_string_per_iteration_is_fine() {
    let f = py(
        "def f(parts):\n    out = []\n    for p in parts:\n        line = ''\n        line += p\n        out.append(line)\n    return out\n\ndef g(parts):\n    total = 0\n    for p in parts:\n        total += p\n    return total\n",
    );
    assert!(!has_smell(&f, "f", StringConcatInLoop));
    assert!(!has_smell(&f, "g", StringConcatInLoop), "numbers, not strings");
}

#[test]
fn regex_compiled_in_a_loop() {
    let f = py(
        "import re\n\ndef f(lines):\n    out = []\n    for l in lines:\n        out.append(re.match(r'\\d+', l))\n    return out\n",
    );
    assert!(has_smell(&f, "f", RegexCompileInLoop));
}

#[test]
fn a_precompiled_regex_used_in_a_loop_is_fine() {
    let f = py("import re\nPAT = re.compile(r'\\d+')\n\ndef f(lines):\n    return [PAT.match(l) for l in lines]\n");
    assert!(!has_smell(&f, "f", RegexCompileInLoop));
}

#[test]
fn sort_in_a_loop_of_something_not_built_by_the_loop() {
    let f = py(
        "def f(items, queries):\n    out = []\n    for q in queries:\n        out.append(sorted(items)[0])\n    return out\n",
    );
    assert!(has_smell(&f, "f", SortInLoop));
}

#[test]
fn sorting_the_loops_own_item_is_still_a_sort_in_a_loop() {
    let f = py("def f(groups):\n    return [sorted(g) for g in groups]\n");
    assert!(has_smell(&f, "f", SortInLoop), "the spec has no exception for the loop's own item");
}

#[test]
fn a_sort_outside_every_loop_is_fine() {
    let f = py("def f(groups):\n    ordered = sorted(groups)\n    return [len(g) for g in ordered]\n");
    assert!(!has_smell(&f, "f", SortInLoop));
}

#[test]
fn printing_and_logging_in_a_loop_are_io_in_a_loop() {
    let f = py("import logging\n\ndef f(items):\n    for x in items:\n        print(x)\n        logging.info(x)\n");
    assert!(has_smell(&f, "f", IoInLoop), "print and logging are io, so the loop has io in it");
    let g = py("def g(items):\n    print(len(items))\n    return items\n");
    assert!(!has_smell(&g, "g", IoInLoop), "one print outside any loop");
    let h = py("def h(items, fh):\n    for x in items:\n        fh.write(x)\n");
    assert!(!has_smell(&h, "h", IoInLoop), "`fh` is a parameter, not a file this function opened");
    let i =
        py("def i(items):\n    with open('out.txt', 'w') as fh:\n        for x in items:\n            fh.write(x)\n");
    assert!(has_smell(&i, "i", IoInLoop), "writing to a file opened here, in a loop");
}

#[test]
fn io_in_a_loop() {
    let f = py(
        "import requests\n\ndef f(urls):\n    out = []\n    for u in urls:\n        out.append(requests.get(u))\n    return out\n",
    );
    assert!(has_smell(&f, "f", IoInLoop));
}

#[test]
fn io_before_the_loop_is_fine() {
    let f = py(
        "import requests\n\ndef f(urls):\n    r = requests.get('http://x')\n    return [u + r.text for u in urls]\n",
    );
    assert!(!has_smell(&f, "f", IoInLoop));
}

#[test]
fn await_in_a_loop() {
    let f = py(
        "async def f(urls, session):\n    out = []\n    for u in urls:\n        out.append(await session.get(u))\n    return out\n",
    );
    assert!(has_smell(&f, "f", AwaitInLoop));
}

#[test]
fn await_in_a_loop_that_returns_early_or_sleeps_is_fine() {
    let f = py(
        "async def f(urls, session):\n    for u in urls:\n        r = await session.get(u)\n        if r.ok:\n            return r\n\nasync def g():\n    while True:\n        await asyncio.sleep(1)\n",
    );
    assert!(!has_smell(&f, "f", AwaitInLoop), "first success wins: the iterations depend on each other");
    assert!(!has_smell(&f, "g", AwaitInLoop));
}

#[test]
fn deep_copy_in_a_loop() {
    let f = py("import copy\n\ndef f(template, n):\n    return [copy.deepcopy(template) for _ in range(n)]\n");
    assert!(has_smell(&f, "f", DeepCopyInLoop));
}

#[test]
fn deep_copy_of_the_loops_own_item_is_still_a_deep_copy_in_a_loop() {
    let f = py("import copy\n\ndef f(rows):\n    return [copy.deepcopy(r) for r in rows]\n");
    assert!(has_smell(&f, "f", DeepCopyInLoop));
    let g = py(
        "import copy\n\ndef g(items):\n    out = []\n    for item in items:\n        out.append(copy.deepcopy(item))\n    return out\n",
    );
    assert!(has_smell(&g, "g", DeepCopyInLoop));
}

#[test]
fn a_deep_copy_outside_every_loop_is_fine() {
    let f = py("import copy\n\ndef f(a):\n    b = copy.deepcopy(a)\n    return [x for x in b]\n");
    assert!(!has_smell(&f, "f", DeepCopyInLoop));
}

#[test]
fn serialising_in_a_loop() {
    let f = py(
        "import json\n\ndef f(cfg, n):\n    out = []\n    for i in range(n):\n        out.append(json.dumps(cfg))\n    return out\n",
    );
    assert!(has_smell(&f, "f", SerializeInLoop));
}

#[test]
fn serialising_once_after_the_loop_is_fine() {
    let f = py("import json\n\ndef f(rows):\n    out = [r * 2 for r in rows]\n    return json.dumps(out)\n");
    assert!(!has_smell(&f, "f", SerializeInLoop));
}

#[test]
fn list_used_as_a_queue_in_a_loop() {
    let f = py("def f(q):\n    out = []\n    while q:\n        out.append(q.pop(0))\n    return out\n");
    assert!(has_smell(&f, "f", QueueOnArrayInLoop));
}

#[test]
fn a_deque_or_a_pop_from_the_end_is_fine() {
    let f = py(
        "from collections import deque\n\ndef f(items):\n    q = deque(items)\n    out = []\n    while q:\n        out.append(q.popleft())\n    return out\n\ndef g(q):\n    out = []\n    while q:\n        out.append(q.pop())\n    return out\n",
    );
    assert!(!has_smell(&f, "f", QueueOnArrayInLoop));
    assert!(!has_smell(&f, "g", QueueOnArrayInLoop));
}

#[test]
fn recursion_without_memo_for_overlapping_subproblems() {
    let f = py("def fib(n):\n    if n < 2:\n        return n\n    return fib(n - 1) + fib(n - 2)\n");
    assert!(has_smell(&f, "fib", RecursionWithoutMemo));
}

#[test]
fn recursion_with_a_cache_or_a_single_branch_is_fine() {
    let f = py(
        "import functools\n\n@functools.lru_cache(maxsize=None)\ndef fib(n):\n    if n < 2:\n        return n\n    return fib(n - 1) + fib(n - 2)\n\ndef fact(n):\n    return 1 if n < 2 else n * fact(n - 1)\n\ndef walk(node):\n    return [walk(c) for c in node.children]\n",
    );
    assert!(!has_smell(&f, "fib", RecursionWithoutMemo), "cached");
    assert!(!has_smell(&f, "fact", RecursionWithoutMemo), "one self call");
    assert!(!has_smell(&f, "walk", RecursionWithoutMemo), "tree walk, subproblems do not overlap");
}

#[test]
fn repeated_work_reading_the_same_file_on_every_call() {
    let f = py("import json\n\ndef rate(code):\n    cfg = json.load(open('rates.json'))\n    return cfg[code]\n");
    assert!(has_smell(&f, "rate", RepeatedWork));
}

#[test]
fn reading_a_file_named_by_a_parameter_is_fine() {
    let f = py(
        "def load(path):\n    with open(path) as fh:\n        return fh.read()\n\ndef save():\n    with open('out.txt', 'w') as fh:\n        fh.write('x')\n",
    );
    assert!(!has_smell(&f, "load", RepeatedWork));
    assert!(!has_smell(&f, "save", RepeatedWork), "writing is not repeated reading");
}

#[test]
fn heavy_top_level_import_used_by_one_function() {
    let f = py("import numpy as np\n\ndef a(x):\n    return np.mean(x)\n\ndef b(x):\n    return x + 1\n");
    let s = sym(&f, "a").smells.iter().find(|s| s.kind == HeavyTopLevelImport).expect("smell");
    assert_eq!(s.line, 1, "points at the import line");
    assert!(s.detail.contains("numpy"), "{}", s.detail);
}

#[test]
fn a_heavy_import_used_widely_or_inside_the_function_or_a_light_one_is_fine() {
    let f = py("import numpy as np\n\ndef a(x):\n    return np.mean(x)\n\ndef b(x):\n    return np.sum(x)\n");
    assert!(!has_smell(&f, "a", HeavyTopLevelImport) && !has_smell(&f, "b", HeavyTopLevelImport), "two users");
    let g = py("def a(x):\n    import numpy as np\n    return np.mean(x)\n");
    assert!(!has_smell(&g, "a", HeavyTopLevelImport), "already lazy");
    let h = py("from typing import List\n\ndef a(x: List[int]):\n    return x\n");
    assert!(!has_smell(&h, "a", HeavyTopLevelImport), "typing only describes types");
    let at_load = py("import numpy as np\n\nLIMIT = np.inf\n\ndef a(x):\n    return np.mean(x) + LIMIT\n");
    assert!(!has_smell(&at_load, "a", HeavyTopLevelImport), "also used when the module loads");
    let default = py("import numpy as np\n\ndef a(x=np.nan):\n    return np.mean(x)\n");
    assert!(!has_smell(&default, "a", HeavyTopLevelImport), "a default value runs when the module loads");
    let annotation = py("from pandas import DataFrame\n\ndef a(x: DataFrame):\n    return len(x)\n");
    assert!(!has_smell(&annotation, "a", HeavyTopLevelImport), "an annotation is not a use");
    let relative = py("from . import helpers\n\ndef a(x):\n    return helpers.go(x)\n");
    assert!(!has_smell(&relative, "a", HeavyTopLevelImport), "a project module is not a library to load lazily");
}

#[test]
fn any_module_used_by_exactly_one_function_is_reported_not_only_big_libraries() {
    let f = py("import os\n\ndef a(x):\n    return os.getcwd() + x\n\ndef b(x):\n    return x\n");
    assert!(has_smell(&f, "a", HeavyTopLevelImport));
}

#[test]
fn every_smell_kind_has_a_one_line_detail() {
    let f = py(
        "def f(a, b):\n    out = []\n    for x in a:\n        for y in b:\n            out.append((x, y))\n    return out\n",
    );
    for s in &sym(&f, "f").smells {
        assert!(!s.detail.contains('\n') && !s.detail.is_empty());
    }
}

#[test]
fn a_method_with_no_parameters_that_calls_self_is_not_constant() {
    let f = py(
        "class T:\n    def total(self):\n        t = 0\n        for i in range(100):\n            t += self.price(i)\n        return t\n",
    );
    assert!(!has_smell(&f, "T.total", RepeatedWork));
}

#[test]
fn a_function_with_no_parameters_that_calls_a_project_function_is_not_constant() {
    let f = py("def nop():\n    out = []\n    for i in range(10):\n        out.append(helper(i))\n    return out\n");
    assert!(!has_smell(&f, "nop", RepeatedWork), "`helper` may read anything");
}

#[test]
fn a_function_with_no_parameters_that_only_computes_is_repeated_work() {
    let f = py(
        "import math\n\ndef table():\n    out = []\n    for i in range(1000):\n        out.append(math.sqrt(i) + len(out))\n    return out\n",
    );
    assert!(has_smell(&f, "table", RepeatedWork));
    let g = py("def total():\n    t = 0\n    for i in range(100):\n        t += i\n    return t\n");
    assert!(has_smell(&g, "total", RepeatedWork), "no calls at all: the same value every time");
}

#[test]
fn recursion_wants_two_stepping_calls() {
    let fib = py("def fib(n):\n    if n < 2:\n        return n\n    return fib(n - 1) + fib(n - 2)\n");
    assert!(has_smell(&fib, "fib", RecursionWithoutMemo));
    let tree = py(
        "def size(node):\n    if node is None:\n        return 0\n    return 1 + size(node.left) + size(node.right)\n",
    );
    assert!(!has_smell(&tree, "size", RecursionWithoutMemo), "two different subtrees do not overlap");
}

#[test]
fn an_import_that_only_functions_use_can_be_deferred() {
    let deferrable = |text: &str| {
        let f = py(text);
        f.imports.iter().filter(|i| i.deferrable).map(|i| i.line).collect::<Vec<_>>()
    };
    assert_eq!(
        deferrable("import numpy as np\n\ndef a(x):\n    return np.mean(x)\n\ndef b(x):\n    return np.sum(x)\n"),
        [1]
    );
    assert_eq!(deferrable("from .cookies import load\n\nclass A:\n    def a(self):\n        return load()\n"), [1]);
    for needed in [
        "import numpy as np\n\ndef a(x=np.nan):\n    return x\n",
        "import numpy as np\n\nLIMIT = np.inf\n\ndef a():\n    return np.inf\n",
        "from .base import Base\n\nclass A(Base):\n    def a(self):\n        return Base\n",
        "from app import route\n\n@route('/')\ndef a():\n    return route\n",
        "from pandas import DataFrame\n\ndef a(x: DataFrame):\n    return DataFrame(x)\n",
        "from .a import exported\n",
        "from .a import exported\n\n__all__ = ['exported']\n\ndef a():\n    return exported\n",
        "from .a import *\n\ndef a():\n    return exported\n",
        "def a():\n    import numpy\n    return numpy.nan\n",
    ] {
        assert!(deferrable(needed).is_empty(), "{needed}");
    }
}

#[test]
fn a_function_run_for_each_item_is_a_loop() {
    for (body, kind) in [
        ("return list(map(json.loads, p))", SerializeInLoop),
        ("return list(map(lambda x: json.loads(x), p))", SerializeInLoop),
        ("return list(filter(lambda x: json.loads(x), p))", SerializeInLoop),
        ("return sorted(p, key=lambda x: re.sub('a', '', x))", RegexCompileInLoop),
        ("p.sort(key=lambda x: json.dumps(x))", SerializeInLoop),
        ("return max(p, key=lambda x: copy.deepcopy(x))", DeepCopyInLoop),
        ("return list(map(os.remove, p))", IoInLoop),
        ("return reduce(lambda a, x: a + x, p, '')", StringConcatInLoop),
    ] {
        let f = py(&format!("import copy, json, os, re\nfrom functools import reduce\ndef f(p):\n    {body}\n"));
        assert!(has_smell(&f, "f", kind), "{body}: {:?}", smells_of(&f, "f"));
    }
}

#[test]
fn one_call_or_a_look_alike_is_not_a_loop() {
    for body in [
        "return json.loads(p)",
        "return max(json.loads(p), 3)",
        "return sorted(json.loads(p))",
        "return max(a, b, key=lambda x: json.dumps(x))",
        "return reduce(lambda a, x: a + x, p, 0)",
        "return reduce(lambda a, x: a + x, p)",
        "return client.map(json.loads, p)",
    ] {
        let f = py(&format!("import json\nfrom functools import reduce\ndef f(p, a, b, client):\n    {body}\n"));
        let found = smells_of(&f, "f");
        assert!(!found.contains(&SerializeInLoop) && !found.contains(&StringConcatInLoop), "{body}: {found:?}");
    }
}

#[test]
fn a_dotted_function_under_another_name_is_still_it() {
    for text in [
        "import json\ndef f(p):\n    loads = json.loads\n    return [loads(x) for x in p]\n",
        "import json\n_loads = json.loads\ndef f(p):\n    for x in p:\n        _loads(x)\n",
        "import json\ndef f(p):\n    loads = json.loads\n    return list(map(loads, p))\n",
    ] {
        assert!(has_smell(&py(text), "f", SerializeInLoop), "{text}");
    }
    for text in [
        "import json\ndef f(p, box):\n    loads = box.loads\n    return [loads(x) for x in p]\n",
        "import json\ndef f(p):\n    loads = json.loads\n    loads = len\n    return [loads(x) for x in p]\n",
        "import json\n_loads = json.loads\ndef f(p, _loads):\n    return [_loads(x) for x in p]\n",
    ] {
        assert!(!has_smell(&py(text), "f", SerializeInLoop), "{text}");
    }
}

#[test]
fn a_string_is_followed_through_one_other_name_and_grows_in_any_order() {
    for text in [
        "def f(p):\n    empty = ''\n    s = empty\n    for x in p:\n        s += x\n    return s\n",
        "HEAD = 'a'\ndef f(p):\n    s = HEAD\n    for x in p:\n        s += x\n    return s\n",
        "def f(p, t):\n    s = t.strip()\n    for x in p:\n        s += x\n    return s\n",
        "def f(p):\n    s = ''\n    for x in p:\n        s = s + x + ','\n    return s\n",
        "def f(p):\n    s = ''\n    for x in p:\n        s = x + s\n    return s\n",
        "def f(p):\n    s = ''\n    for x in p:\n        s = f'{s},{x}'\n    return s\n",
    ] {
        assert!(has_smell(&py(text), "f", StringConcatInLoop), "{text}");
    }
    for text in [
        "def f(p, start):\n    d = start.replace(day=1)\n    for x in p:\n        d += x\n    return d\n",
        "def f(p):\n    none = 0\n    n = none\n    for x in p:\n        n = n + x + 1\n    return n\n",
        "def f(p):\n    out = []\n    for x in p:\n        out = out + x\n    return out\n",
    ] {
        assert!(!has_smell(&py(text), "f", StringConcatInLoop), "{text}");
    }
}

#[test]
fn looking_inside_a_string_or_a_set_under_another_name_is_not_a_list_search() {
    for text in [
        "def f(words, line):\n    text = line.lower()\n    return [w for w in words if w in text]\n",
        "def f(words, parts):\n    text = ' '.join(parts)\n    hay = text\n    return [w for w in words if w in hay]\n",
        "def f(items, ids):\n    known = set(ids)\n    s = known\n    return [x for x in items if x in s]\n",
    ] {
        assert!(!has_smell(&py(text), "f", LinearSearchInLoop), "{text}");
    }
    let f = py("def f(items, ids):\n    known = list(ids)\n    s = known\n    return [x for x in items if x in s]\n");
    assert!(has_smell(&f, "f", LinearSearchInLoop), "another name for a list is still a list");
}
