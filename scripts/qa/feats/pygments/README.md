# Pygments ordered-rule experiment

Run from the root of a built V4 checkout. The runner needs `python`, `node`
and `git` on PATH. It reads two trusted local checkouts and rejects a different
HEAD. It never fetches repositories or installs packages.

| Input                                                                                                 | Commit                                     | Default location          |
| ----------------------------------------------------------------------------------------------------- | ------------------------------------------ | ------------------------- |
| [Pygments 2.21.0](https://github.com/pygments/pygments/tree/a43b45dcf081b6010c6ab4428f149f7f6d2499c4) | `a43b45dcf081b6010c6ab4428f149f7f6d2499c4` | `target/feats/r/pygments` |
| [Lodash](https://github.com/lodash/lodash/tree/f299b52f39486275a9e6483b60a410e06520c538)              | `f299b52f39486275a9e6483b60a410e06520c538` | `target/v4lab/r/lodash`   |

```sh
python -B scripts/qa/feats/pygments/run.py prepare
python -B scripts/qa/feats/pygments/run.py check
python -B scripts/qa/feats/pygments/run.py verify --runs 11
```

The recorded trial passed 237 selected tests on both copies and 11 exact comparisons. It ran in 0.910 s against 1.385 s on Windows x64. The earlier three-run trial was inconclusive. This was an agent-written candidate. V4 verified the complete command separately from the pytest and multi-input checks.

Use `--pygments`, `--lodash` and `--lab` on each command for alternate paths.
Use a fresh lab for `prepare`. The default is `target/feats/pyg-lab`, with
`FAST_ANYTHING_HOME` inside it. The check takes `--pylibs` pointing to an
isolated directory containing pytest and its dependencies. The default is
`target/feats/pylibs`. The initial checks used Python 3.15.3 and pytest 9.2.0.

## Workload and edit

The timed workload is `python -B -m pygments -l javascript -f html INPUT`.
INPUT is the exact Git blob for Lodash's `test/test.js`, 806,098 bytes with
SHA-256 `11444e3ed9a629f1e1eda35fc4808857e650c266abc6b050bb59b15eeff45633`.
Pygments reads this file as text. The command includes Python startup, lexing,
HTML formatting and complete stdout. No output is cached.

The runner stages Pygments in a private copy and uses V4 whole-command scan,
context, native plan and native prepare. The custom `patch.py` edits only the
prepared copy of `pygments/lexer.py`. On longer inputs the trial combines
compatible regex rules into an ordered alternation. An outer capture identifies
the first matching rule. Callbacks rematch with the original expression so their
group numbers and metadata are preserved. Unsupported patterns, including
backreferences, conditionals and inline flags, retain the original dispatch.
The change can add regex compilation and capture costs. Results for one lexer
or input size cannot establish a gain across languages.

## Evidence

`check` runs selected upstream tests in both copies, exercises dispatch edge
cases in `rules.py`, and compares entire outputs byte for byte. `check.json`
contains input revisions, original and trial file hashes, byte counts and
SHA-256 hashes for each HTML or raw token comparison. These checks are
separate from V4 verification. Only the Lodash test source is timed.

`verify.json` contains V4's verdict, samples and control noise for the latest
verification. Keep previous files when repeating a run. Exit code 3 indicates
the trial failed to earn a keep, including an inconclusive timing. Whole-command
verification checks stdout without individual function replay or outside write
tracing. The runner never applies the trial. Keep the lab private because it
contains source files and local paths.
