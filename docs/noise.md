# What can be proven on this machine

On a busy machine a real speedup often cannot be proven. Nothing tells you that before you try. `noise` does. It times your **unchanged** command many times, then works out which gains a verification could prove from runs like these.

```sh
fast noise -- node main.ts
fast noise --script bench
fast noise --workload catalog --rounds 12
fast noise --session ID
```

It needs the same thing `resources` needs: a command that finishes and prints a repeatable result. It runs in a private copy and changes nothing in your project. It is not a verification. It cannot say whether an edit helps. It says how small a gain you could trust.

## An example

This is a real run on `examples/typescript` on a Windows PC that was also busy with other work. It used the default 21 rounds, so 63 runs.

```text
  Noise  /  63 runs  ───────────────────────────────────────────────────────────────────
  node main.ts

  Steadiness      typical run 344.1 ms · runs differ by about 3.2%
  Smallest gain   8% · about 15 rounds
  Rating          usable
  Advice          Gains under 8% cannot be proven here with the default settings.
                  Close other programs or use a quieter machine to prove smaller gains.
                  A gain of 20% is proven in about 5 rounds.

  Real gain   Kept faster                        Rounds
  0%                   0%  ░░░░░░░░░░░░░░░░░░░░     7.0
  1%                   0%  ░░░░░░░░░░░░░░░░░░░░     7.0
  2%                   0%  ░░░░░░░░░░░░░░░░░░░░     7.3
  3%                   0%  ░░░░░░░░░░░░░░░░░░░░     8.3
  5%                  28%  ██████░░░░░░░░░░░░░░    13.0
  8%                  85%  █████████████████░░░    14.8
  12%                100%  ████████████████████     9.9
  20%                100%  ████████████████████     5.1
  30%                100%  ████████████████████     4.1
  50%                100%  ████████████████████     4.0
```

The same command with `--rounds 8` (24 runs, 13 s instead of 26 s) gave the same smallest gain, 8%, in about 14 rounds, but a rougher curve: 8% was kept in 100% of the sessions instead of 85%, and 5% in 22% instead of 28%. Fewer runs give a rougher answer, and the output says when the replay had to reuse them.

## How to read it

- **Steadiness.** The typical run time, and how much one run differs from the next, as a share of the typical time.
- **Smallest gain.** The smallest gain, on the grid below, that at least 80% of the replayed sessions proved, and how many rounds it took on average. A round is three runs: the original, the candidate and the original again.
- **Rating.** `quiet` when that gain is 5% or less. `usable` up to 15%. `noisy` beyond that, or when none of the gains tried was proven.
- **The table.** One row for each real gain from 0% to 50%. _Kept faster_ is the share of replayed sessions that called the candidate faster, by either of the two proofs described below. _Rounds_ is the average number of rounds they took. In JSON the same row has `byRounds`: the share of all sessions that were kept only because the candidate won enough rounds, which is the part of _Kept faster_ the interval could not have given. The 0% row is the check on the method: when nothing changed, it should stay at or near 0%. If it climbs, the advice says so.
- **Advice.** Plain sentences from the same numbers, for example which gains are out of reach and what to do about it. After a `noisy` result the suggested next step is to measure again once other programs are closed.

The grid is 0, 1, 2, 3, 5, 8, 12, 20, 30 and 50%. A gain is the share of time saved: 20% means the candidate takes 80% of the original's time.

## Options

| Option | Meaning |
|---|---|
| `--rounds N` | Rounds of three runs, 8 to 40. Default 21, so 63 runs. |
| `--budget DURATION` | The most time to spend running the command, such as `90`, `90s` or `2m`. Default 90 seconds. A slow command gets fewer rounds, never fewer than 8, and the output says so. The budget pays for the timed runs. The warm-up, the copy of the project and the replay come on top. |
| `--script NAME`, `--workload NAME`, `-- COMMAND ...` | Choose the command, as for `scan` and `resources`. |
| `--session ID` | Take the command from a saved session. See below. |

`--rounds` here counts timing rounds. For `go` and `optimize` the same flag counts editing rounds. In JSON and MCP the noise option is `noiseRounds`.

Three warm-up runs come first and are not kept. They also show how long one run takes, which is how the budget lowers the rounds.

MCP clients call `fast_resources` with `{"action": "noise"}`. There is no separate tool, and `--legacy-tools` lists the same 24 names as before. Use `--json` for the full result. It has the curve, `provable`, `rating`, `advice` and the raw run times in `samples`. `--compact` leaves out the raw times.

### From a saved session

When a verification ends "inconclusive" because the gain did not clear the noise and the minimum gain, the suggested next steps include **See the smallest gain that can be proven here**. It is `noise --session ID`: it times the command that session scanned, with no need to type it again.

The command is chosen the way the scan chose it: the command after `--`, the named workload, or the package script (with its workspace), or the project's default when the scan named nothing. `--session` cannot be combined with another way to choose the command. A session that scanned a local service scenario cannot be used, because `noise` times a command and not a scenario. The error says so and points to `resources --scenario`. The result names the session (`session` in JSON). In MCP pass `session` with `{"action": "noise"}`.

## How it is computed

The command runs 3 × _rounds_ times in a private copy, one after the other, and the wall times are kept in the order they were taken. The worker then replays at least 400 timing sessions for each real gain, with the same rules a verification uses. A session starts at a random place in the series and takes consecutive times. It hands them out the way a verification does: every round of three runs (the original, the candidate, the original again) gets its own random order, so slow stretches and bursts stay where they really were. It makes the candidate's times faster by the gain being tried. It uses the default settings: 7 rounds, a minimum gain of 3%, one extension to 21 rounds on a close call, and a stop as soon as the runs taken so far already settle the question (after at least 4 rounds, and only when no rhythm of the machine explains the places the candidate drew). The intervals are drawn from the one fixed seed a verification uses, so a replayed session reads its runs the way a verification would. The share of sessions that end as "faster" is the _Kept faster_ column. The same series and seed always give the same answer.

A session ends as "faster" by one of two proofs, the same two a verification uses (see [proof by paired rounds](paired-proof.md)):

- **The interval.** The candidate's typical time is below the original's by more than the larger of the minimum gain and the noise seen between the two runs of the original, and the low end of a 95% interval around that ratio is above the same bar. It looks at the whole session at once, so one slow stretch of the machine makes it wider and the proof harder.
- **The rounds won.** A round is won when the candidate beats both runs of the original in that round, by the minimum gain. If the candidate changed nothing, a round is won with chance at most 1 in 3, whatever the machine does, because the order inside the round is drawn at random. A count of wins that luck would give less than 1 time in 2,000 is a proof: 7 of 7 rounds, or 15 of 21. This proof only compares runs taken moments apart, so a slow minute costs it nothing. It can only add a "faster", never take one away.

A close or promising first pass can extend once. The 0% row estimates how often the timing rules accept a change with no speed gain on this series. The rate depends on the pattern of the runs. For example, with one fast slot in every round, the interval can pass even when the [paired count](paired-proof.md) falls short. The replay ends at the worker verdict, before the coordinator rechecks the timing or confirms a selected patch.

No project code runs in the replay. It is arithmetic on the times, and takes about a second or two (1.1 s for 63 runs on the machine above).

## Limits

- The answer holds for this command, on this machine, at this moment. Another command, another load or another hour can change it.
- A replay from one series is an estimate. With 400 sessions per gain, a share can be off by a few points. A gain near the 80% line may be called either way.
- A series that is too short to give a dozen different starting places is read as a ring: after the last time comes the first. This happens with the default 63 runs, and sessions overlap each other. The result then says `wrapped: true`. Take more rounds for a firmer answer.
- Only the default verification settings are used. A project that sets `runs`, `max_runs` or `min_gain` under `[proof]` verifies by its own settings. A project that pins `seed` under `[proof]` also gets a fixed order of runs and no proof by rounds, so it can prove less than the replay says.
- Runs are collected the way `resources` collects them, including its graphics counters on a machine that has them. That adds a little to each run, so a verification, which does not use them for a speed goal, can be slightly quieter.
- A change that makes the command a different size of job (a bigger input, a cold cache) is not covered. Measure with the input you will verify with.
