# Skipping an unchanged token pass

The JavaScript and TypeScript `token-pass` edit targets a two-stage tokenizer. The first stage splits the input into tokens, transforms a few special tokens and joins the results. The second stage tokenizes that string again. When the input contains none of the special characters, the edit can pass it directly to the second stage.

```js
function expand(text, replace) {
  return text
    .match(/X+|./g)
    .map((token) => {
      const first = token[0];
      if (first === 'X') return replace(token);
      return token;
    })
    .join('')
    .match(/\w+|./g);
}
```

The rule requires a global first pattern with a final dot alternative and earlier alternatives that consume at least one character. It recognizes a callback that checks the first UTF-16 code unit against literal characters and returns the original token outside that branch. The second match must also cover ordinary characters, so it updates legacy RegExp match state.

The original expression still runs for blank strings, line terminators, special characters and non-string receivers. Named patterns must be single-use constants. A custom receiver can retain and modify a pattern, so the generated code also checks each named pattern's prototype, own properties, writable index, source and flags. The edit assumes standard JavaScript built-ins. Like any candidate, it needs verification on the intended workload.

## Reproduce the formatter check

Run the [differential tests](https://github.com/EL4CTEO/fast-anything/blob/v4.5.0/tests/v4-auto-coverage.test.mjs) from a built checkout. They cover callback side effects, errors, changed matchers, UTF-16 boundaries and stale edits.

```sh
node --test tests/v4-auto-coverage.test.mjs
```

For the [optional CLI check](https://github.com/EL4CTEO/fast-anything/blob/v4.5.0/tests/v4-auto-coverage-date-fns.test.mjs), point `FAST_DATE_FNS_SOURCE` at a trusted local checkout of [the pinned date-fns revision](https://github.com/EL4CTEO/fast-anything/blob/v4.5.0/scripts/qa/corpus/revisions.json). The check copies 38 source files into a temporary project and uses the existing TypeScript loader. It runs the [32,000-date driver](https://github.com/EL4CTEO/fast-anything/blob/v4.5.0/scripts/qa/corpus/drivers/date-fns.mjs) eight times per process to reduce the share of startup time. Set `FAST_DATE_FNS_PASSES=1` to run the original single pass.

The same test file also runs a separate coverage check. It cycles through 24 patterns, including localized `P` and `p` formats, quoted letters, Unicode and literal separators. It compares 32,000 formatted dates, checks the original checksum and requires replay to catch all three planted mutations. The timing driver stays unchanged.

```powershell
$env:FAST_DATE_FNS_SOURCE = 'C:\path\to\date-fns'
node --test tests/v4-auto-coverage-date-fns.test.mjs
```

## Local results

On Windows x64 with an Intel Core i5-10500, Node 26.15.0 and tsx 4.23.16, a quick scan attributed work to `src/format/index.ts::format` in date-fns v4.1.0. In the **256,000-date** trial, the verifier kept the candidate after 11 measurements per group. The median fell from **1,308.00 ms to 1,120.67 ms** (14.3% less elapsed time). The speed ratio was 1.167× with a 95% interval of 1.130–1.218× and control noise of 6.01%.

Each pass produced the expected checksum `225595887`. Replay covered 24 recorded calls and eight generated cases, skipped none and caught two of three planted bugs. The surviving mutation limits the evidence from replay. The measured candidate had SHA-256 `cd6439a7a0d3b028f78dadefcc8d992b421e8a539bc1483f53dcf408934390d0`.

A second Windows QA run on the updated rule used the same date-fns revision, eight passes per process and 11 measurements per group. It reduced the median from **1,182.55 ms to 1,037.55 ms** (12.3% less elapsed time), with a speed ratio of 1.140× and a 95% interval of 1.123–1.184×. Output matched. The replay again caught two of three mutations, with the off-by-one change surviving. This run used patch digest `ca24e79bd6dbd974aeb62e4c9abf7e4d484a4c11498680eaf675946c4cbec620`.

The separate coverage check used the same patch digest. It reproduced checksum `466237274` and caught all three mutations. Changing `substring[0]` to `substring[-1]` on line 376 caused an exception on a recorded localized format. This three-run check did not establish a speed gain. V4 returned an inconclusive verdict and left the project unchanged. The original timing workload still detected only two mutations.

Earlier seven-run trials during development were inconclusive for both the original single pass and the longer command. The accepted result applies only to the longer formatter workload on this machine. It gives no speed estimate for the single pass, other date formats or the rest of the corpus.
