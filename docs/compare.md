# Compare two scans

`compare` shows what moved between two saved scans of the same command. It reads the saved sessions only. It runs no project code and writes no files.

Use it after you change code and scan again. It names the functions that got slower, got faster, appeared or disappeared, and only those that moved by more than sampling and the machine can explain. Everything else is counted in one line and left unnamed.

```sh
fast scan --quick -- python app.py
# change the code, then measure again
fast scan --quick -- python app.py
fast compare
```

## What it claims, and what it does not

- **A function is named only with evidence.** A profile counts samples, one about every 2.6 ms. A function that has 3 samples in one scan and 8 in the next has not necessarily changed. `compare` names a function only when its share of the samples moved by more than sampling alone produces, with an allowance for the number of functions it looked at.
- **Unchanged code is not blamed.** Scanning the same code again names no function. The rule is strict on purpose: it is set so that, when only sampling differs, naming any function by chance is expected about once in a thousand comparisons. A pause of the machine inside one scan is not sampling chance (see Limits).
- **The whole run is called faster or slower only when it is clear.** Two single runs of the same code differ by 20% or more on a busy machine, now and then by far more. Otherwise the headline gives the number and says `cannot tell`.
- **It does not say a function did not move.** A function that is not named moved less than this comparison can tell apart. It may have moved. Add scans to see more (see below), or use `guard`.
- **It is not a proof.** One scan per side cannot prove a change. `guard` repeats the runs against a Git baseline and gives a verified answer. Every result points to it.

## An example

This is real output. In `click`, the function `split_opt` was made to do extra work. The paths in the **Next** lines are shortened to `fast`.

```text
  FAST ANYTHING  /  compare  /  click                                            v4.5.0

  Total 388.6 ms → 557.0 ms · 43.3% slower
  python fa-workload.py
  Before   mxwdrxbb-b9a7809414   2026-12-20 21:51 UTC
  After    mxwdrz91-417803c7e6   2026-12-20 21:51 UTC

  Slower  /  self time  ────────────────────────────────────────────────────────────────
  src/click/parser.py::split_opt                        2.6 ms →   185.0 ms   +182.4 ms

  The clean runs differ by +43.3% but the profiled runs by +142.8%. Two readings of the
  same code should be closer. A busy machine can cause this.
  One scan each is not a proof. Use guard for a verified comparison.

  Next  Explain split_opt
  fast context --focus src/click/parser.py::split_opt

  Next  Check for a regression with repeated runs
  fast guard -- python fa-workload.py
```

`split_opt` went from 1 sample to 71. That is far beyond sampling, and beyond what the whole run's change explains. It is listed. The other 39 functions moved less than the samples can show. The total is called slower because the clean run and the profiled run both moved by more than 25%, in the same direction, and a named function moved the same way.

The machine was busy while these scans ran. The same code scanned twice, in `lodash`, read like this:

```text
  Total 355.3 ms → 281.6 ms · -20.8%, cannot tell
  node fa-workload.mjs
  Before   mxwcquep-9d218b721d   2026-12-20 21:22 UTC
  After    mxwcqwh9-e39e6777ab   2026-12-20 21:22 UTC

  The total moved -20.8% but no function moved by more than its samples allow. That is
  not called faster or slower: the machine alone can move one clean run that much. To
  see more, scan each side two more times and add the scans up: compare
  BEFORE1,BEFORE2,BEFORE3 AFTER1,AFTER2,AFTER3.
```

Nothing changed in the code between these two scans. The totals differ by 21%. No function is named, and the headline says `cannot tell`. Add `--details` to see the 15 largest moves under **Too close to tell apart**, the number of samples and every note.

## How to read it

**Total** is the time of one clean run on each side. Nothing was profiled during it.

**The function rows** are self time from the profiled run. That run is slower than the clean one, so the rows do not add up to the total. Use them to see which function moved, not to explain every second of the total.

**Sampled**, shown with `--details`, is the number of samples on each side and the time one sample stands for. The size is read from each scan's own stacks: a stack weighs a whole number of samples, so the lightest big group of stacks that weigh about the same is the single samples (a few odd fractions below them are not). A program with only a few functions has only a few stacks, and two that agree are enough. A scan whose stacks do not agree uses the spacing its own profiler measured, when the scan saved it. A scan without it borrows the size the other scans of the comparison show (their median). When no scan shows it, a sample is taken as long as the stacks suggest and at most 50 ms, which gives fewer samples and names less. When the stacks and the profiler both give a size, the larger one is used. The size is never read as smaller than it is: counts that are too high would name functions that did not move.

Functions are matched by file and name. A moved line does not matter. Two closures with the same name in one file add up under one row.

| Label                   | Meaning                                                                                   |
| ----------------------- | ----------------------------------------------------------------------------------------- |
| Slower                  | Its samples rose beyond sampling and beyond what the whole run's change explains          |
| Faster                  | Its samples fell beyond sampling and beyond what the whole run's change explains          |
| New                     | No samples before, enough samples now to rule out sampling                                |
| Gone                    | Samples before, none now, and enough to rule out sampling                                 |
| Too close to tell apart | Shown with `--details`. Moved less than this comparison can tell apart. It may have moved |

JSON uses `slower`, `faster`, `new`, `gone` and `same`. `same` means "moved less than this comparison can tell apart", not "did not move".

### The rule for a function

Per-function time is a count of samples: seconds divided by the time one sample stands for. For each function the comparison asks whether its samples moved by more than chance. It uses the two counts and the two totals. The yardstick is how the part of the run that did not change moved: a function that kept its place would have that factor. It is first read from the functions that have samples on both sides. A function seen on one side only is new or gone and says nothing about the machine: a large one that is gone takes the whole run down, and against the whole run every function that stayed would read as slower. The functions that can be told apart from the yardstick are left out and it is read again from the rest. When all of them are told apart and one holds two thirds of the samples, that one is the yardstick: a run that grew because a small function did would otherwise make the big, unchanged function look faster. The test is an exact binomial test of how the function's samples split between before and after, given that factor. It is two-sided.

A function is named when all of these hold:

1. **Enough samples.** At least 5 on the two sides together.
2. **Beyond sampling.** The p-value is below 0.001 divided by the number of functions with enough samples (a Bonferroni allowance). With 10 functions that is 0.0001 for each. So naming one function wrongly in 1000 comparisons of unchanged code is the aim, not one in 20.
3. **Beyond the run-to-run noise of the functions.** One call of a function takes several samples in a row, so counts of unchanged code vary a little more than independent samples would. The comparison assumes a variance twice that of sampling alone. When there are 8 or more functions with enough samples, it reads the noise from them and uses more if they show more.
4. **Beyond the old thresholds.** The change is also at least the larger of 5% of the larger value and 1% of the run (the larger clean total), and the function moved from where the whole run's change would put it. These were the whole rule before. They stay as a second condition.

**New** and **Gone** also need the function to have no samples on one side, and the same strength of evidence as above. One sample of 5 ms appearing or disappearing is not new or gone.

The numbers it needs are small. With 10 or 11 functions looked at, a function with no samples before needs about 25 after to be new. A function that kept its share and grew with the run is never named.

### The headline

The headline says `faster` or `slower` only when all of these hold:

1. The clean run moved by more than a factor of 1.25 in either direction, and by more than the spread of the scans on a side when it has two or more.
2. The profiled run moved by more than the same amount, in the same direction.
3. At least one function is named, and the named functions move the same way.

If not, the headline gives the number and says `cannot tell` (or `no change` when it is under 0.05%). The reason: sustained load on the machine can double one clean run, and consecutive scans share the machine's mood. A function's share of the samples does not depend on how fast the machine ran, so a named function is the evidence that the code changed.

A note says so when the total moved by 5% or more and was not called: _The total moved +25.1%... That is not called faster or slower._

### The line about the rest

Everything that does not pass is counted in one line: `N functions moved less than this comparison can tell apart.` It counts every matched function that was not named, not only the ones shown.

## Which sessions it uses

| Command                | Sessions                                                                                                 |
| ---------------------- | -------------------------------------------------------------------------------------------------------- |
| `compare`              | The two newest scans of one command. Newer scans of other commands are skipped, and a note says how many |
| `compare ID`           | That scan and the newest other scan of the same command. The older one is BEFORE                         |
| `compare BEFORE AFTER` | Exactly those two, in that order                                                                         |
| `compare A,B,C D,E,F`  | Several scans on each side, added up (see below)                                                         |

It looks at the 50 newest sessions. It refuses when:

- there are fewer than two saved sessions,
- no two scans measured the same command (use `--force` to compare different commands),
- an ID is not in this project, or the same ID is on both sides (the message names it),
- the IDs measured different commands, unless you add `--force`,
- more than 16 scans are on one side.

With `--force`, a note says the commands differ and `comparable` is false.

## Add up several scans

One scan has about 100 samples in the project's own functions on a short run, and often fewer. That is enough to name a function that took 30% of the run's time. It is not enough to name a small one. More scans give more samples.

Separate the IDs of one side with commas. `compare A,B,C D,E,F` adds up the scans of each side. Each side needs scans of the same command, and no ID may be on both sides. Sample counts add up, so the test sees all of them. Function seconds are the mean of the scans. The total is the geometric mean of the clean runs. With two or more scans on a side, the spread between them can also raise the floor for the headline: it never lowers it.

With one list only, `compare A,B,C` adds up those scans and takes the newest other scan of the same command as the other side.

JSON adds `sessions` to a side that was added up. `session` stays the newest of them. A pooled result is still not a proof: the scans were taken one after another on the same machine.

## Notes it adds

- The scans used different modes (quick and full) or different engine versions. Function times may not be like for like.
- BEFORE is newer than AFTER.
- The clean runs and the profiled runs moved by very different amounts (more than 20% apart), for example +90% and +1%. One of them met a busy machine. Scan again.
- `N functions moved less than this comparison can tell apart.` (see above)
- The total moved by 5% or more and is not called faster or slower. It says whether any function was named and whether the named ones account for it. With one scan each side and no function named, it also says how to add scans up.
- At least one scan saved no function times. Only the totals are compared.
- Always: one scan each is not a proof (or: N scans before and M after are added up, still not a proof). Use `guard`.

## Limits

- **It is an indication.** One scan per side cannot prove a change. `guard` repeats the runs against a Git baseline and gives a verified answer. Every result points to it.
- **It misses small changes.** A function that gains 5% of the run is usually not named from one scan on each side. It is counted in the line about the rest. That is the cost of not blaming code that did not change.
- **A function that is most of the profile cannot be told from the whole run.** If one function holds 60% of the samples and gets 30% slower, the whole profile grows by nearly as much as the function does. The test compares the function with the whole run, so it cannot show the difference. The total then says `cannot tell`. This is the same rule as before: slower or faster only beyond what the whole run's change explains.
- **A uniform change leaves no trace in shares.** If every function gets slower by the same factor, whether from the code, the machine or the Python version, no function is named, and the total is called only if a named function moved too.
- **The floor is a fixed number.** The headline needs a move of more than 1.25 in both the clean run and the profiled run. On a very busy machine one clean run can move more than that by itself. The named function is what stops that from being called a change. A real change below the floor is reported as `cannot tell` with its number.
- **A pause inside one scan looks like a change.** If the machine stalls for 100 ms while one function runs, that function has far more samples in that scan than in the other, and `compare` names it. Two scans alone cannot tell a pause from a change. Scan again: a change shows again and a pause does not. Adding up scans helps only partly.
- **Samples come in bursts.** The comparison assumes a variance twice that of independent samples. A function that is called in short bursts can show more than that on unchanged code. The rule is calibrated to repeated scans of unchanged code, but not to every program.
- It compares elapsed and self time. It does not compare memory, CPU or I/O.
- A scan without function times, such as a whole-workload scan, compares totals only. The total is then never called faster or slower, because no function can agree with it.
- At most 15 functions are returned. Named functions come first. `--compact` and compact MCP results keep the 8 largest that were named.

## Use it from an agent

Call `fast_status` with `{"action":"compare"}`. Pass `before`, `after` or `force` as needed. The result is `compare` with `before`, `after`, `command`, `total`, `profiled`, `evidence`, `functions`, `comparable` and `notes`. Pass commas in `before` or `after` to add up scans. `total` has `ratio`, `delta` and `verdict` (`faster`, `slower` or `unclear`). `evidence` has the size of one sample, the samples on each side, how many functions were looked at, the noise it assumed and how many moved less than it can tell apart. Each function has `id`, `before`, `after`, `delta`, `beyond`, `samples` and `change`. `focus` names the function that `context` can explain, and `workload` is set for a named `fast.toml` workload. The call runs no project code.

`compare` is an action of `fast_status` only. It has no tool of its own, and the `--legacy-tools` server does not offer it. See [agents](agents.md).

To look at the stacks themselves, use `report --profile`. See [reading the report](cli.md#read-the-report).
