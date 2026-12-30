# Reduce temporary allocations in Python text processing

Splitting a large string or byte buffer can allocate a list and a copy of every field. If a measured function only counts fields or needs one field at the boundary, Fast Anything can propose a smaller operation.

| Strategy | Original expression | Operation for an exact built-in input |
| --- | --- | --- |
| `python-split-count` | `len(text.split('\n'))` | `text.count('\n') + 1` |
| `python-split-count` | `len(data.rsplit(b'::'))` | `data.count(b'::') + 1` |
| `python-split-edge` | `text.split(',')[0]` | `text[:text.find(',')] if ',' in text else text` |
| `python-split-edge` | `data.split(b'/')[-1]` | `data[data.rfind(b'/') + 1:]` |

The generated edit checks the exact input type. For example, the following function keeps its original call for string subclasses, custom objects and incompatible inputs.

```python
def count_records(text):
    return (text.count('\n') + 1 if type(text) is str else len(text.split('\n'))) - 1
```

The subtraction remains part of the caller's policy for trailing newlines. A literal split of empty input produces one empty field. Adjacent separators produce empty fields too.

## Conditions and limits

Both rules require a stable local name or parameter and a nonempty literal separator of type `str` or `bytes`. They skip whitespace splitting, extra arguments, dynamic separators, shadowed built-ins, ambiguous same-line matches and calls through aliases. The analyzer leaves property lookups and calls that compute the receiver untouched. For other restrictions see [Automatic Python edits](python-edits.md).

The count works in both directions. All occurrences of a given separator have the same width, so choosing the earliest finishing occurrence repeatedly or the latest starting occurrence repeatedly gives the same number of disjoint matches. Their positions can differ. For instance, `'aaa'.split('aa')[-1]` is `'a'`, while `'aaa'.rsplit('aa')[-1]` is empty. The analyzer skips `split(...)[-1]` and `rsplit(...)[0]` unless the separator's first character or byte never appears again in the separator. That condition rules out overlapping matches.

A field search can scan twice and still allocate the returned field. Inputs with few delimiters may see little benefit. The rules assume standard built-ins and no dynamic changes to the execution environment.

## Measure your workload

Use a trusted project with deterministic output. For example, run a Python batch with a memory objective and review the resulting patch.

```sh
fast optimize --native --goal memory -- python report.py
fast diff --session SESSION_ID
```

The [Python range example](memory-python.md) covers another way to remove temporary lists.

## Reproduce the allocation test

After building, run `node --test tests/v4-python-memory-split.test.mjs`. The test generates 65,536 log records and checks each result against both the original function and a known answer. It starts CPython's `tracemalloc` after constructing the input and stops it after each call.

| Operation | Input bytes | Original traced peak | Edited traced peak |
| --- | ---: | ---: | ---: |
| Count newline terminators in text | 2,228,224 | 5,413,208 B | 64 B |
| Count fields in bytes with `rsplit` | 2,228,224 | 4,888,920 B | 64 B |
| Read the first text record | 2,228,224 | 5,413,176 B | 74 B |
| Read the last byte record without a trailing newline | 2,228,223 | 4,888,888 B | 186 B |

These figures come from one Windows run with CPython 3.15.3. They cover allocations traced during the call. Whole-process peak memory also includes the interpreter, the input buffer and the rest of the workload. Use the normal verification result to judge the effect on your command.
