//! One test per effect list, positive and near-miss, for Python and JavaScript.

use super::*;

// -- io ------------------------------------------------------------------------------------------

#[test]
fn python_io_lists_file_and_network_calls_as_written() {
    let f = py(
        "import requests\n\ndef f(path):\n    data = open(path).read()\n    r = requests.get('http://x')\n    print(data)\n    return r\n",
    );
    let io = &sym(&f, "f").effects.io;
    assert!(io.contains(&"open".to_string()), "{io:?}");
    assert!(io.contains(&"requests.get".to_string()), "{io:?}");
    assert!(io.contains(&"print".to_string()), "{io:?}");
}

#[test]
fn python_pure_arithmetic_has_no_io() {
    let f = py("def f(a, b):\n    return a * b + len([a, b])\n");
    assert!(sym(&f, "f").effects.io.is_empty());
    assert!(sym(&f, "f").effects.is_pure());
}

#[test]
fn python_a_local_named_open_is_not_io_when_it_is_a_method() {
    let f = py("def f(door):\n    return door.open()\n");
    assert!(sym(&f, "f").effects.io.is_empty());
}

#[test]
fn javascript_io_lists_fs_fetch_and_console() {
    let f = js(
        "const fs = require('fs');\nasync function f(p) {\n  const t = fs.readFileSync(p, 'utf8');\n  const r = await fetch('/x');\n  console.log(t);\n  return r;\n}\n",
    );
    let io = &sym(&f, "f").effects.io;
    for want in ["fs.readFileSync", "fetch", "console.log"] {
        assert!(io.contains(&want.to_string()), "{want} in {io:?}");
    }
}

#[test]
fn javascript_array_methods_are_not_io() {
    let f = js("function f(a) { return a.map((x) => x + 1).filter(Boolean); }\n");
    assert!(sym(&f, "f").effects.io.is_empty());
}

// -- nondeterministic ----------------------------------------------------------------------------

#[test]
fn python_nondeterministic_covers_random_time_uuid_and_aliases() {
    let f = py(
        "import random\nimport uuid\nfrom time import time as t\nimport numpy as np\n\ndef f():\n    a = random.random()\n    b = t()\n    c = uuid.uuid4()\n    d = np.random.rand(3)\n    return a, b, c, d\n",
    );
    let nd = &sym(&f, "f").effects.nondeterministic;
    for want in ["random.random", "t", "uuid.uuid4", "np.random.rand"] {
        assert!(nd.contains(&want.to_string()), "{want} in {nd:?}");
    }
}

#[test]
fn python_a_parameter_called_random_is_not_nondeterministic() {
    let f = py("def f(random):\n    return random.random()\n");
    assert!(sym(&f, "f").effects.nondeterministic.is_empty());
}

#[test]
fn javascript_nondeterministic_covers_math_random_and_dates() {
    let f = js("function f() {
          return [Math.random(), Date.now(), new Date(), Date(0).length,
                  globalThis.Math.random(), globalThis.Date.now(), globalThis.process.uptime()];
        }");
    assert_eq!(
        sym(&f, "f").effects.nondeterministic,
        [
            "Math.random",
            "Date.now",
            "new Date",
            "Date",
            "globalThis.Math.random",
            "globalThis.Date.now",
            "globalThis.process.uptime",
        ]
    );
}

#[test]
fn javascript_local_bindings_shadow_clock_and_random_sources() {
    let f = js("const Date = x => x;
        function f(globalThis) {
          const Math = globalThis.Math;
          return Date(0) + Math.random() + globalThis.Date.now();
        }
        function g(items) {
          const { Math } = globalThis;
          return items.map(process => process.uptime()).length + Math.random();
        }");
    assert!(sym(&f, "f").effects.nondeterministic.is_empty());
    assert_eq!(sym(&f, "g").effects.nondeterministic, ["Math.random"]);
}

#[test]
fn javascript_a_date_built_from_a_value_is_deterministic() {
    let f = js("function f(ms) { return new Date(ms).getFullYear(); }\n");
    assert!(sym(&f, "f").effects.nondeterministic.is_empty());
}

// -- writes_global / reads_global ----------------------------------------------------------------

#[test]
fn python_global_statement_and_container_writes_are_writes_global() {
    let f = py(
        "counter = 0\ncache = {}\n\ndef bump():\n    global counter\n    counter += 1\n\ndef remember(k, v):\n    cache[k] = v\n",
    );
    let bump = &sym(&f, "bump").effects;
    assert_eq!(bump.writes_global, vec!["counter"]);
    assert!(bump.reads_global.contains(&"counter".to_string()), "+= also reads");
    assert_eq!(sym(&f, "remember").effects.writes_global, vec!["cache[k]"]);
}

#[test]
fn python_a_local_with_the_same_name_is_not_a_global_write() {
    let f = py("counter = 0\n\ndef f():\n    counter = 5\n    counter += 1\n    return counter\n");
    let e = &sym(&f, "f").effects;
    assert!(e.writes_global.is_empty() && e.reads_global.is_empty(), "{e:?}");
}

#[test]
fn python_reads_global_lists_module_variables_but_not_constants_or_functions() {
    let f = py(
        "limit = 5\nLIMIT = 6\n\ndef helper():\n    return 1\n\ndef f(x):\n    return x < limit and x < LIMIT and helper()\n",
    );
    assert_eq!(
        sym(&f, "f").effects.reads_global,
        vec!["limit"],
        "an UPPER_CASE value that never changes is a constant"
    );
}

#[test]
fn python_an_upper_case_name_that_is_mutated_somewhere_is_state() {
    let f =
        py("REGISTRY = {}\n\ndef register(k, v):\n    REGISTRY[k] = v\n\ndef lookup(k):\n    return REGISTRY.get(k)\n");
    assert!(sym(&f, "lookup").effects.reads_global.contains(&"REGISTRY".to_string()));
    assert!(sym(&f, "register").effects.writes_global.contains(&"REGISTRY[k]".to_string()));
}

#[test]
fn javascript_module_variables_are_global_state() {
    let f = js(
        "let count = 0;\nconst seen = new Set();\nfunction bump() { count += 1; seen.add(count); return count; }\nfunction peek() { return count; }\n",
    );
    let bump = &sym(&f, "bump").effects;
    assert!(bump.writes_global.contains(&"count".to_string()), "{bump:?}");
    assert!(bump.writes_global.iter().any(|w| w.starts_with("seen")), "{bump:?}");
    assert_eq!(sym(&f, "peek").effects.reads_global, vec!["count"]);
}

#[test]
fn javascript_a_shadowing_local_is_not_global() {
    let f = js("let count = 0;\nfunction f() { let count = 1; count += 1; return count; }\n");
    let e = &sym(&f, "f").effects;
    assert!(e.writes_global.is_empty() && e.reads_global.is_empty(), "{e:?}");
}

// -- mutates_params ------------------------------------------------------------------------------

#[test]
fn python_mutating_a_parameter_is_listed_with_its_evidence() {
    let f = py("def f(items, cfg, rows, i):\n    items.append(1)\n    cfg.depth = 2\n    rows[i] = 0\n");
    let m = &sym(&f, "f").effects.mutates_params;
    for want in ["items.append", "cfg.depth", "rows[i]"] {
        assert!(m.contains(&want.to_string()), "{want} in {m:?}");
    }
}

#[test]
fn python_rebinding_the_parameter_first_means_it_is_not_the_callers_object() {
    let f = py("def f(items):\n    items = list(items)\n    items.append(1)\n    return items\n");
    assert!(sym(&f, "f").effects.mutates_params.is_empty());
}

#[test]
fn python_reading_a_parameter_does_not_mutate_it() {
    let f = py("def f(items):\n    return sorted(items), items[0], len(items)\n");
    assert!(sym(&f, "f").effects.mutates_params.is_empty());
}

#[test]
fn javascript_mutating_a_parameter() {
    let f = js("function f(list, cfg) {\n  list.push(1);\n  cfg.depth = 2;\n}\n");
    let m = &sym(&f, "f").effects.mutates_params;
    assert!(m.contains(&"list.push".to_string()), "{m:?}");
    assert!(m.contains(&"cfg.depth".to_string()), "{m:?}");
}

#[test]
fn javascript_array_copy_before_push_is_not_a_mutation() {
    let f = js("function f(list) {\n  list = [...list];\n  list.push(1);\n  return list;\n}\n");
    assert!(sym(&f, "f").effects.mutates_params.is_empty());
}

// -- reads_self / writes_self --------------------------------------------------------------------

#[test]
fn python_self_reads_and_writes() {
    let f = py("class C:\n    def f(self):\n        self.total = self.base + 1\n        return self.total\n");
    let e = &sym(&f, "C.f").effects;
    assert_eq!(e.writes_self, vec!["self.total"]);
    assert!(e.reads_self.contains(&"self.base".to_string()), "{e:?}");
}

#[test]
fn python_a_staticmethod_has_no_self_effects() {
    let f = py("class C:\n    @staticmethod\n    def f(x):\n        return x + 1\n");
    let e = &sym(&f, "C.f").effects;
    assert!(e.reads_self.is_empty() && e.writes_self.is_empty());
}

#[test]
fn python_augmented_assignment_to_self_both_reads_and_writes() {
    let f = py("class C:\n    def tick(self):\n        self.n += 1\n");
    let e = &sym(&f, "C.tick").effects;
    assert_eq!(e.writes_self, vec!["self.n"]);
    assert_eq!(e.reads_self, vec!["self.n"]);
}

#[test]
fn javascript_this_reads_and_writes() {
    let f = js("class C {\n  f() {\n    this.total = this.base + 1;\n    return this.total;\n  }\n}\n");
    let e = &sym(&f, "C.f").effects;
    assert_eq!(e.writes_self, vec!["this.total"]);
    assert!(e.reads_self.contains(&"this.base".to_string()), "{e:?}");
}

#[test]
fn javascript_this_inside_a_plain_function_callback_is_not_the_methods_this() {
    let f = js("class C {\n  f(items) {\n    return items.map(function (x) { return this.k + x; });\n  }\n}\n");
    let e = &sym(&f, "C.f").effects;
    assert!(e.reads_self.is_empty(), "{e:?}");
}

#[test]
fn javascript_this_inside_an_arrow_callback_is_the_methods_this() {
    let f = js("class C {\n  f(items) {\n    return items.map((x) => this.k + x);\n  }\n}\n");
    assert!(sym(&f, "C.f").effects.reads_self.contains(&"this.k".to_string()));
}

#[test]
fn effects_evidence_is_de_duplicated() {
    let f = py("def f(path):\n    a = open(path).read()\n    b = open(path).read()\n    return a + b\n");
    let io = &sym(&f, "f").effects.io;
    assert_eq!(io.iter().filter(|e| e.as_str() == "open").count(), 1, "{io:?}");
}

#[test]
fn python_a_parameter_that_shares_a_module_name_is_not_that_module() {
    let f = py("import random\n\ndef f(random):\n    return random.random()\n\ndef g():\n    return random.random()\n");
    assert!(sym(&f, "f").effects.nondeterministic.is_empty(), "{:?}", sym(&f, "f").effects);
    assert_eq!(sym(&f, "g").effects.nondeterministic, vec!["random.random"], "the real module still counts");
}

#[test]
fn python_a_local_that_shares_a_module_name_is_not_that_module() {
    let f = py(
        "import time, os\n\ndef f(rows):\n    time = rows[0]\n    os = rows[1]\n    return time.time() + os.getcwd()\n\ndef g():\n    import random\n    return random.random()\n",
    );
    let e = &sym(&f, "f").effects;
    assert!(e.nondeterministic.is_empty() && e.io.is_empty(), "{e:?}");
    assert_eq!(sym(&f, "g").effects.nondeterministic, vec!["random.random"], "an import inside the function binds it");
}
