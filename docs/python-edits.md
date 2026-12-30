# Automatic Python edits

Replay scans can suggest small Python changes for measured functions. Run a trusted workload, inspect its plan and choose an offered strategy. The example assumes a script called `app.py` and a plan that offers `python-membership`.

```sh
fast scan -- python app.py
fast plan --native
fast optimize --native --strategy python-membership --session SESSION_ID
fast diff --session SESSION_ID
```

Replace `SESSION_ID` with the ID from the scan. Verification and timing run in private copies. Review the diff before applying a winning patch.

## What the analyzer recognizes

| Strategy                           | Starting code                                                                                                                                                                               | Proposed change                                                                                                                                                                                                       |
| ---------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `algorithm` (rule `python-dedupe`) | A function building a new list by appending each value only if it is absent.                                                                                                                | For exact lists and tuples of strings, integers, floats, booleans or `None`, use `dict.fromkeys` to retain the first occurrence of every value. Keep the original loop for generators, subclasses and other inputs.   |
| `python-membership`                | A fresh local list used only as the right operand of `in` or `not in` inside a loop.                                                                                                        | Build a set if every item has exact type `str` or `int`. Query it only for those same exact types. Keep list comparison for other values, including unhashable probes and subclasses.                                 |
| `python-append`                    | A private list repeatedly assigned its previous contents plus another freshly constructed list, followed by a direct return.                                                                | Append a single element or extend with the new list. Avoid copying all preceding elements on every iteration.                                                                                                         |
| `python-regex`                     | A constant pattern passed to a standard `re` matcher in a loop, or a repeated `re.compile` whose local result is used only for boolean matching or `findall`.                               | Compile once when the original statement first executes. Empty inputs and earlier `continue` statements can still avoid compilation.                                                                                  |
| `python-stream`                    | A list comprehension read once by `sum`, `min`, `max`, `any` or `all`, over values the analyzer knows to be integers or strings. Offered with `--goal memory` only.                         | Hand the values over one by one without the temporary list. It is usually a little slower. `any` and `all` stop early, so their values must also be unable to fail.                                                   |
| `python-memo`                      | A module function whose answer depends only on one to three text or number arguments, called at least 1,000 times and at least four times per distinct set of arguments.                    | Remember the last 1,024 answers in a private helper with `functools.lru_cache`. The public function keeps its name, signature and docstring, checks the exact types and runs the original body for every other input. |
| `python-pattern`                   | Constant patterns passed to `re.match`, `re.search`, `re.sub` and similar calls anywhere in a function or method called at least 1,000 times, when their lines take at least 1% of the run. | Compile each pattern once under a name above the function or class. Every other argument is passed on as it was written.                                                                                              |
| `python-regex-dispatch`            | An ordered lexer loop trying `match(text, offset)` until the first hit. The matcher line must take at least 1% of the run in a sampled function with recorded calls. | Use an ordered alternation to select the rule. Run its original matcher and leave the callback, token emission and state changes in place. |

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

For `python-memo` the analyzer follows the type of every value in the body. It skips functions that read ordinary module settings, call unknown code, use custom decoders, return lists, print or read the clock. A compiled pattern defined earlier in the module can be used while it still refers to the same object. Replacing or deleting the pattern sends the call through the original body.

The cache retains up to 1,024 sets of arguments and results per function. If a result can refer to an input, such as `text.strip()` on clean text, the edit checks that an equal input from a later call gets the right object. It also checks the elements of flat tuples and rebuilds the outer tuple. These checks and the extra storage can outweigh the time saved on short calls.

Other immutable results can be shared across calls. For example, a function returning `text.upper()` can now return the same string object twice. Skip this edit if callers depend on the identity of computed values, or if the application changes interpreter settings that affect the answer, such as the integer conversion limit set by `sys.set_int_max_str_digits()`.

`python-pattern` leaves out a pattern that is invalid or that gives a warning, since both would move from the call to the import. Loading the module then compiles the patterns even if a short run never uses them.

## Ordered lexer rules

`python-regex-dispatch` can help when each token requires many unsuccessful matches. The selector drops captures and marks the end of each branch. The callback still receives a match from the original pattern, with its groups, offsets and pattern identity. A miss retries the final rule so the loop finishes with its usual local values.

The selector handles exact strings of 1,024 to 65,536 characters and exact lists or tuples of 16 to 96 three-item tuples. Each row must start with a bound `re.Pattern.match`. Preparation limits pattern size and nesting. Unsupported flags, backreferences, named groups, custom matchers and changed list entries use the original loop. List entries are checked by identity after each token, including when a callback or consumer changes the rules.

Each invocation can retain up to four rule tables and their prepared selectors until the function returns or the generator closes. Compiling a selector also uses Python's regex cache. Avoid the edit if object destruction timing or cache eviction is observable. A small input or an expensive winning rule can make the extra work outweigh the savings.

Generators cannot be replayed as individual calls. For a single edit, leave off `--calls` so verification can compare the full command. Use a workload that emits a digest of every token, and include project tests for callbacks, state changes and error paths.

## Limits

The analyzer uses Python's standard `ast` module in an isolated `-I -S` process. The program is fixed. It receives source text over standard input and parses it without importing the project. The workload and project tests themselves execute project code, so use trusted projects.

- The catalog examines up to 192 hot rows, 512 KiB per UTF-8 file and 3 MiB of source per scan. Each helper invocation has a 4.5 second timeout. A missing interpreter, unsupported syntax or a timeout leaves manual editing available.
- The analyzer matches the function or class method by name and definition or decorator line. It skips nested functions, dynamic namespace access and several other ambiguous cases. Most loop edits also skip generators and comprehensions. It checks for rebinding of required builtins and rejects escaping or mutable list aliases.
- Applying a rule repeats discovery on the candidate text and checks the rule ID and line. Edits use UTF-8 byte offsets from the AST and reparse the result. Unchanged text retains its line endings, comments and byte-order mark.
- The rules assume standard builtins and the standard `re` module. Runtime monkey-patching, frame inspection and concurrent mutation can invalidate static assumptions. Replay covers only the cases that ran. Keep project tests for input types, failure paths and state changes that a workload might miss.

After a TypeScript build, run `node --test tests/v4-python-edits.test.mjs tests/v5-python-answers.test.mjs tests/v5-python-memo-guard.test.mjs tests/v5-python-regex-dispatch.test.mjs` to compare original and edited fixtures and exercise the rejection cases.
