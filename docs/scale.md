# How a command grows with its input

A function that takes 2% of a run today can take most of it when the data is ten times larger. A normal scan only shows today. `scale` runs the same command at several input sizes and shows how the whole run and each function grow. A quadratic function is found while it is still small.

```sh
fast scale --sizes 4000,8000,16000,32000 -- node bench.mjs "{n}"
```

Write `"{n}"` in the command where the size goes, in quotes. Each size replaces it, in every argument that holds it (`"--rows={n}"` works). Quotes keep every shell from touching it. PowerShell turns a bare `{n}` into a script block, and the command then receives `-encodedCommand` instead of the size. Scale detects that and tells you to quote it. The command runs your code, so use it on a trusted project, as with `scan`.

## Example

`examples/v5-scale/bench.mjs` makes `n` readings. `smooth` does a fixed amount of work per reading. `closePairs` compares every reading with every other one. This is the output of the command above, copied from a real run (Windows 11, a busy PC, 14 seconds in all):

```text
  FAST ANYTHING  /  scale  /  v5-scale                                           v4.5.0

  closePairs grows faster than the whole run: about n^2.02 (1.82–2.22), quadratic. At
  10× the largest size (n = 320000) it is projected to take 76–95% of the profiled time,
  up from 41% now.

  Growth with input size  /  4 sizes  ──────────────────────────────────────────────────
  node bench.mjs {n} · n = 4000, 8000, 16000, 32000

  Function                        Growth      n^k (range)            Share at 4000 → 32000
  bench.mjs::closePairs           quadratic   n^2.02 (1.82–2.22)     5.0% → 41.0%
  bench.mjs::smooth               linear      n^0.99 (0.85–1.14)     48.5% → 53.0%
  bench.mjs::(module)             flat        n^-0.17 (-0.86–0.52)   0.9% → 0.1%
  bench.mjs::readings             unclear     n^0.04 (-1.31–1.39)    0.2% → 0.0%
  Whole run                       linear      n^0.98 (0.80–1.16)     203.5 ms → 1.71 s

  Next  Compare changes for closePairs
  fast plan --focus bench.mjs::closePairs
```

Only the last line was shortened: the tool prints the path of the script it runs from instead of `fast`.

The whole run looks linear. Inside it, `closePairs` was 5.0% of the profile at n = 4000 and is quadratic. At n = 32000 it is already 41%. The last line is the command that plans changes for it.

## How to read the table

| Column      | Meaning                                                                                                                                                                                                                                     |
| ----------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Function    | A function of your project, as `file::name`. When a file does not fit beside its name, every row shows the name alone, except module-level code (`<module>`), which keeps its file. Two functions with the same name in one file are added up. Its time is its own time plus what it called outside your project (see below). |
| Growth      | A plain label for the exponent, or `unclear`. See below.                                                                                                                                                                                    |
| n^k (range) | The time grows like n to the power k. k is the middle of the slopes between every two sizes on a log-log scale (the Theil–Sen estimate), so one bent point cannot move it far. The range is k plus or minus two standard errors. See below. |
| Share       | The share of the profiled time that was charged to the function at the smallest size and at the largest.                                                                                                                                    |
| Whole run   | The same fit for the time of the whole command, measured without the profiler. Its last column shows that time at the smallest and the largest size.                                                                                        |

**Whose time it is.** A function is charged its own time plus everything it called outside your project, down to the next function of your project: built-ins of the runtime, the standard library, installed packages. A loop that calls `Array.prototype.includes` or `sorted` spends its time inside that built-in, and the cost belongs to the function that wrote the loop. Time under another function of your project belongs to that function, so nothing is counted twice. A profile without call stacks cannot say who called what, and the function's own time is used. The share uses the wall time of the profiled run (`scan.profileSeconds` for JavaScript, TypeScript and Python), even when all of the function's samples are in built-ins.

In Node.js the profile itself needs a repair first. When a sample lands in engine code that has no frame of its own, such as the loop behind `includes` called from optimized code, V8 leaves out the frame of the function that made the call, and the sample reads as the own time of that function's caller. The probe gives such samples back to the function when two things agree: the caller's time is on a line that calls that function by name, and the samples next to it in time are inside that function. Before looking for call sites, the probe blanks comments, strings and regular expression contents. It never moves more samples than the caller has on such lines. Without this, a quadratic loop over `includes` read as flat and its caller as slow.

**The range.** Every time is assumed to be off by about 10% from run to run. A function's time is a count of profiler samples, so a function seen in a handful of samples is off by much more: the count adds its own error, about one over the number of samples. `scale` asks the profiler for samples four times closer together than a normal scan does, because its smallest sizes are short runs. How far apart they really were is measured in each profile: about 0.6 ms for Node.js and about 1 ms for Python on this PC, against 2.5 ms in a normal scan. Node.js needs at least 20 positive gaps between samples to report a measured spacing. For shorter profiles the spacing is unknown. A profile that does not say is read from its stacks (the lightest group of stacks that weigh the same is the single samples), and taken as 2.5 ms at the least. If the points sit further from the line than that, the range grows to match. A bent point is therefore a wider range, not a different exponent. A range is narrow only when the data are clean and there are enough samples. It is not a confidence interval: a cold cache, the garbage collector or a machine that changes speed in the middle of the run are not in it.

Doubling `n` multiplies the time by about 2^k.

**The label** comes from k alone, by this table. A band holds its lower edge and stops short of the next one.

| Label                        | k in the middle | Time when `n` doubles |
| ---------------------------- | --------------- | --------------------- |
| flat                         | below 0.3       | about the same        |
| sublinear                    | 0.3 up to 0.85  | less than double      |
| linear                       | 0.85 up to 1.15 | double                |
| between linear and quadratic | 1.15 up to 1.8  | 2 to 4 times          |
| quadratic                    | 1.8 up to 2.2   | 4 times               |
| between quadratic and cubic  | 2.2 up to 2.6   | 4 to 8 times          |
| cubic or worse               | 2.6 and above   | 8 times or more       |

The label is given only when the whole range sits inside its band, give or take 0.25. Otherwise the data cannot tell, and the label is `unclear`. The range decides whether to say a label, never which one: a range that reaches into the next band, or holds two whole exponents, makes the label `unclear` instead of picking a neighbour. For example k = 1.61 with a range of 0.59 to 1.82 is `unclear`, not `linear`.

Around the table:

- **The first sentence** names one function, or says plainly that none stands out. A function can be named only when all of this holds: it was measured at 3 sizes with at least 4 profiler samples each, the largest size among them; it did not vanish at a size where it had to show; its range is no wider than 1; and the low end of its range is above 1.15, the top of the linear band. A linear function is never named, even when the start-up inside the whole run makes the whole run read lower than it. Among those that pass, the one that would cost most at 10× the largest size is named, taking the low end of its range. The first row of the table is that function. The other rows follow by the same weight.
  - If the low end of its range is above the high end of the whole run's range, it **grows faster than the whole run**. Only then is there a projection.
  - Otherwise it **carries** a whole run that is steep itself: the sentence gives the whole run's growth, the function's growth and its share, and says it is not clearly faster than the rest.
  - If none passes, the sentence gives the whole run's growth and says no function stands out. That is a statement about the data, not a verdict that nothing grows: a function with few samples or a noisy range cannot be told from noise.
- **Projection.** For a function that grows faster than the whole run, the text says what its share would be at 10 times the largest size, as a range. It uses the function's own exponent and the exponent of the whole run for everything else. The low end pairs the function's low exponent with the whole run's high one, and the high end the other way round. It is a projection, not a measurement.
- **Too small to measure** lists functions that showed up at fewer than 3 sizes.
- **No growth reported.** When the whole run's time did not rise with n beyond the variation between runs, no table is printed and no label is given. See below.
- **Warnings** (in amber) say when the fit is weak: a smallest run under 50 ms, most of the profile outside your functions at the smallest sizes, a larger size that ran faster than a smaller one, two runs of one size that differ a lot, a listed function with an unclear label that had fewer than 10 profiler samples at the smallest size and 10 or more at the largest (the warning names it, says how many samples it had, and gives the `--sizes` to use instead with the time the largest run should then take), a function with samples enough at every size whose times still do not sit on one curve (the warning gives its times: a function can take a different time from run to run, and one profile a size cannot tell which point is the odd one), a function that took no time at a size where it was bound to show (it gets no label: the command did different work there), next to nothing of the profile inside your functions at every size (a command that waits), only 3 sizes, sizes closer than 2× apart, or no per-function times at all. The warnings that concern sizes say which to drop or raise.

## When the size does nothing

The smallest and largest sizes each run twice, the second time after all the others. The whole-run fit uses the faster clean time at each size. That helps keep a cold start or a busy moment out of the fit. Both times show how much one size varies on this machine.

The profiler runs separately from the clean command. When both profiles at a size give a measured sample spacing and a profiled wall time, `scale` averages each function's seconds and divides its combined seconds by the combined profiled wall time to get its share. Otherwise it uses the profile that followed the faster clean time.

Even when both profiles agree, the range keeps the uncertainty of one profile at the coarser of the two sample spacings. If the function took times a and b, the variance from sampling is at least ((a − b) / (a + b))². The usual 10% noise allowance still applies. If a function is absent from one profile and has at least 10 samples in the other, it gets no label or projection.

If the profiled command printed different output from its clean run at a size used in the fit, `scale` names the affected sizes and reports only clean timings. Check that the command produces a repeatable result with and without profiling. A mismatch in a discarded repeat cannot influence a function's fit.

The time rises when the largest size took more than 1.5 times the smallest, and by more than 1.5 times the gap between the two runs of either size. When it does not, the command prints no table and no label. It says the run time did not rise with n and gives the times it saw. There are three possible reasons: the command does not use `{n}` (a program that ignores its argument), `n` is too small to matter, or the runs vary too much to tell. Check that `{n}` reaches the work, or raise the sizes.

A larger size that ran faster than a smaller one gets its own warning, with the sizes to drop: the smaller one is usually start-up or a cold cache.

## Choose the sizes

- Use at least 4 sizes. 3 are accepted and reported as rough. 8 is the most.
- Make each size at least double the one before. The largest must be at least 4 times the smallest, or the command stops before it runs anything.
- Make the smallest run take at least 0.2 s, so that start-up is not most of it. Under 50 ms scale warns.
- Make the function you want to place take at least 10 samples at the smallest size: about 6 ms for Node.js and 11 ms for Python at the spacing above, 25 ms when the profile cannot say how far apart its samples were. Below that the function is still found, but its range stays too wide for a label, and the warning gives the sizes to use instead. Measured on a small test program with a linear pass and a quadratic `pairs` at sizes 3000 to 24000, where `pairs` takes about 5 ms at the smallest size: with samples 2.5 ms apart it had 2 samples there and read n^1.77 (1.31–2.22), `unclear`. With the closer samples it read n^1.87 (1.60–2.13) and n^1.91 (1.66–2.16), `quadratic`, in two of three runs. In the third, one size ran slow and it read n^1.67 (1.42–1.92), `between linear and quadratic`: a noisy run can still move a label to the band next to it.
- Make the largest run take a few seconds. Each size is run more than once (clean, then profiled), and the smallest and the largest run twice, so the whole command takes several times the sum of the runs.
- Use sizes that mean something for your data: rows, items, bytes.

## Other output

`--json` prints the result as `scale`, with `sizes`, `command`, `program` (seconds per size, `rises`, `repeats` with the times of the sizes that ran twice, and the fit) and `functions` (id, seconds and share per size, the fit, `headline` on the named function, and `projected` with its `low` and `high` when there is one), plus `unfitted` and `warnings`. A fit has `exponent`, `low`, `high` and `label`, which can be `unclear`. When `program.rises` is false, `functions` is empty. `--compact` keeps the first 5 functions and 3 unfitted ones and says how many it left out. `--details` adds each function's seconds per size to the text.

The session saves the scan with the faster clean time at the largest size, choosing the first on a tie. Its measurements describe that single scan, so function times can differ from the average shown in `scale`. `plan --focus FILE::function` and `context` can use it without another scan. The suggested "Profile the largest size in full" runs a normal `scan` at that size.

For an agent, call `fast_scan` with `{"action":"scale","argv":["node","bench.mjs","{n}"],"sizes":[4000,8000,16000,32000]}`. See [agents](agents.md). Each action keeps its own arguments, so `quick` and the other scan options are refused with `scale`. The legacy tool list has no `scale`.

## Other languages

For JavaScript, TypeScript and Python scale uses the sampled quick profile. For another language the worker refuses that profile and scale retries every size with the full scan, which uses the profiler for that language when one exists. A PowerShell script, for example, gives per-function rows this way, at the price of a slower run. If no profiler reads the command, only the whole run is fitted and a warning says so. A folder with no source files is refused, because there is nothing to snapshot.

## Limits

- The command needs a size knob that you can put in its arguments. `--workload`, `--script` and other scan options are not accepted.
- A projection is not a measurement. A function can change its algorithm, spill out of a cache or hit a limit before 10 times the data.
- Each size is profiled once, and the smallest and the largest twice. Caches, the garbage collector and the JIT bend the smallest sizes. A noisy machine widens the range, and the range cannot allow for a machine that gets busier or quieter in the middle of the run.
- The noise in the range is assumed (10% for a time, plus the count of samples), then widened by what the data show. With 3 or 4 sizes there are only 1 or 2 degrees of freedom to show it, so a range from 4 sizes is looser evidence than one from 8.
- The whole-run fit includes start-up time, which does not grow with `n`, so its exponent reads low when the runs are short.
- n log n cannot be told from linear at thousands of items. Its slope there is about 1.1, inside the linear band. At tens of items it reads between linear and quadratic.
- A function must be seen at 3 sizes to be fitted. A repeat that disagrees with the first profile can make a real quadratic function read as `unclear`, especially when the machine stalls. Libraries and the runtime have no rows of their own: their time is charged to the function of yours that called them.
- The repair of lost frames in Node.js needs the source line of the call and a sample inside the called function next to the lost ones. A function that never gets a sample of its own, a call through another name (a callback, `fn.bind`), a line longer than 300 characters (minified code), or code that runs through a source map is left as V8 reported it. Work of the caller itself on the line of the call can go to the called function with the lost samples, never more than the caller had on that line.
- A label can land in the band next to the true one. In a simulation of a linear function (4 doubling sizes, 10% noise, 5 to 30 samples at the smallest size) that happened in 10 to 15% of the runs; a steep label for it in under 0.2%.
- Function seconds come from the profiled run, which is slower than the clean run behind the whole-run time. Compare shares with shares and seconds with seconds.
