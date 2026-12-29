# Automatic Python edits

Replay scans can suggest small Python changes for measured functions. Run a trusted workload, inspect its plan and choose an offered strategy. The example assumes a script called `app.py` and a plan that offers `python-membership`.

```sh
fast-anything scan -- python app.py
fast-anything plan --native
fast-anything optimize --native --strategy python-membership --session SESSION_ID
fast-anything diff --session SESSION_ID
```

Replace `SESSION_ID` with the ID from the scan. Verification and timing run in private copies. Review the diff before applying a winning patch.

## What the analyzer recognizes

| Strategy | Starting code | Proposed change |
| --- | --- | --- |
| `algorithm` (rule `python-dedupe`) | A function building a new list by appending each value only if it is absent. | For exact lists and tuples of strings, integers, floats, booleans or `None`, use `dict.fromkeys` to retain the first occurrence of every value. Keep the original loop for generators, subclasses and other inputs. |
| `algorithm` (rule `python-group-join`) | A function rescanning every row for each parent and collecting the rows whose key matches. | For exact lists and tuples of exact dicts with exact string or integer keys, index the rows once and copy each group out. Keep the original nested loop for other inputs, including bool, float, `None` and missing keys. |
| `python-membership` | A fresh local list used only as the right operand of `in` or `not in` inside a loop. | Build a set if every item has exact type `str` or `int`. Query it only for those same exact types. Keep list comparison for other values, including unhashable probes and subclasses. |
| `python-append` | A private list repeatedly assigned its previous contents plus another freshly constructed list, followed by a direct return. | Append a single element or extend with the new list. Avoid copying all preceding elements on every iteration. |
| `python-regex` | A constant pattern passed to a standard `re` matcher in a loop, or a repeated `re.compile` whose local result is used only for boolean matching or `findall`. | Compile once when the original statement first executes. Empty inputs and earlier `continue` statements can still avoid compilation. |

For example, the following loop can benefit from a membership index when both input collections are large.

```python
def select(ids, queries):
    eligible = list(ids)
    selected = []
    for key in queries:
        if key in eligible:
            selected.append(key)
    return selected
```

The edit keeps iteration over `queries`, including its order and repeated values. The extra set costs memory and setup time. For a small list, an early exit or a one-off probe, it can make the function slower. Python also maintains its own regex cache. Measure each candidate with a representative command and check both runtime and memory.

## Limits

The analyzer uses Python's standard `ast` module in an isolated `-I -S` process. The program is fixed. It receives source text over standard input and parses it without importing the project. The workload and project tests themselves execute project code, so use trusted projects.

- The catalog examines up to 192 hot rows, 512 KiB per UTF-8 file and 3 MiB of source per scan. Each helper invocation has a 4.5 second timeout. A missing interpreter, unsupported syntax or a timeout leaves manual editing available.
- The analyzer matches the function or class method by name and definition or decorator line. It skips nested functions, generators, comprehensions, dynamic namespace access and several other ambiguous cases. It checks for rebinding of required builtins and rejects escaping or mutable list aliases.
- Applying a rule repeats discovery on the candidate text and checks the rule ID and line. Edits use UTF-8 byte offsets from the AST and reparse the result. Unchanged text retains its line endings, comments and byte-order mark.
- The rules assume standard builtins and the standard `re` module. Runtime monkey-patching, frame inspection and concurrent mutation can invalidate static assumptions. Replay covers only the cases that ran. Keep project tests for input types, failure paths and state changes that a workload might miss.

After a TypeScript build, run `node --test tests/v4-python-edits.test.mjs` to compare original and edited fixtures and exercise the rejection cases.
