# Proof by paired rounds

Some machines are never steady: a laptop that heats up, a shared build server, a PC with a browser open. On them a real gain often ends as "inconclusive", because the usual rule compares the median of all original runs with the median of all candidate runs, and a slow minute widens both.

Fast Anything 4.5 can also use wins within rounds to support a gain. This test and the interval test have different assumptions.

## How it works

A timing session takes rounds. Each round runs the original, the candidate and the original again (the control), a few seconds apart. In Fast Anything 4.5 the order of the three inside every round is drawn at random, from a number that is new for every session.

After the rounds, Fast Anything counts how many the candidate **won**: slowed down by the whole minimum gain, it was still faster than both runs of the original in its round.

Suppose each turn has a fastest slot, the draw is independent, and running one version leaves the next run unaffected. An unchanged candidate has at most one chance in three of winning a round. Winning all seven rounds then has probability at most 1 in 2,187.

**Check for lingering effects.** A candidate that leaves the disk busy can make the original look slower on the next run. Even a fresh draw can repeat that effect. Reset shared state between launches or let the workload finish its background work, then run a fresh comparison. A second comparison cannot correct a bias shared by both.

A change is kept on the rounds when luck that good is rarer than 1 in 2,000:

| Rounds taken | Wins needed  |
| ------------ | ------------ |
| 3 to 6       | cannot prove |
| 7            | 7            |
| 9            | 9            |
| 10           | 9            |
| 21           | 15           |

Fast Anything 4.5 checks this count after the first pass and at most one extension. Under the assumptions above, the chance of an unchanged program clearing the paired count at either look is at most 1 in 1,000 per comparison. The interval rule, early stopping and a search across many patches have separate risks.

When the first pass is promising but not proof (4 to 6 wins of 7), the session is extended once to `max_runs`, as it already was for a close interval.

## What other programs cost

On a busy PC, most of what makes the three runs of a round differ is the load other programs put on the machine. For every run Fast Anything reads which share of the processors other programs used (Windows and Linux). After the runs it works out, from all of them and without asking which side they belong to, how much longer a run takes on a fuller machine, and compares the runs of a round as if the load had been the same. Because the sides are not told apart, unchanged code still wins a round 1 time in 3.

Two things keep a corrected count honest. The times as measured must agree: the candidate has to be the fastest of its round more often than luck gives 1 time in 20. And the measured speedup must be past the minimum gain, as always. The loads are saved in `timing.paired.load`, and the coordinator repeats the correction from them.

When every processor is taken all the time, the share says little and the correction does not help.

## The interval of the rounds

`timing.paired` also has `low` and `high`: the 95% interval of the speedup inside a round, from the times as measured. A change is only kept on its rounds when that interval is above 1. The interval of the whole session, in `timing.low` and `timing.high`, compares medians taken minutes apart. On a machine that wanders it can include "no gain" while the rounds prove one, so for a change kept by rounds the interval of the rounds is the one to read.

Asking the interval of the whole session to exclude "no gain" as well was tried and dropped. It costs real gains and prevents nothing: over 14 recorded series, 1,500 sessions each, unchanged code was kept in 0.00 to 0.07% with or without it, while a true gain of 20% on a quiet command fell from 99% to 75% proven.

## What you see

```text
Rounds         Won 16 of 21 paired rounds · chance at this look ≈ 1 in 13,792 · kept by rounds
```

The line appears when the rounds are what kept the change, when they came close, and with `--details`. In `--json` the same facts are in `timing.paired`:

```json
{
  "rounds": 21,
  "wins": 16,
  "chance": 0.00007250720747961724,
  "level": 0.0005,
  "low": 1.042,
  "high": 1.131,
  "proves": true,
  "order": "drawn",
  "orderSeed": "9c1d0a57e2b4f613"
}
```

`chance` is the luck needed at that one look. `proves` is true only when the interval did not clear its bar, the rounds did, and the change was kept. `order` says the order of the runs was drawn for this session; `orderSeed` is the number it was drawn from. The reason of such a result is `candidate won enough paired rounds beyond the minimum gain`. The 95% interval, the noise and every run are still reported as before.

The coordinator counts the rounds again from the saved runs. It is a plain count with no random draw, so it must match the worker exactly. A result whose count does not match is not kept.

`timing.recheck.paired.proves` says whether the rounds independently meet the statistical criteria. `timing.recheck.paired.decided` says whether the exact timing check needed those rounds to pass. When the interval and the rounds both pass, `timing.paired.proves` is false and `timing.recheck.paired.proves` is true. Read `result.status` for the final verdict.

## What it does not do

- It never overturns "slower", and it is not used when a run was unusable.
- It is not used for memory, CPU, GPU or I/O goals. Those read their intervals as before. `guard` counts rounds [for its own question](regressions.md#read-the-evidence).
- It needs at least 7 rounds. `--runs 5` can still be proven by the interval, not by the rounds.
- Pinning `seed` under `[proof]` repeats the order. The terminal and compact evidence show a descriptive count. The raw `chance` value remains available for auditing. It has no statistical interpretation for a fixed order.
- The measured speedup must itself be past the minimum gain.
- Correctness checks, replay and the memory budget are unchanged. Winning rounds only answers "is it faster".

## What it was measured on

Recorded run times of unchanged commands from this PC were replayed as thousands of sessions, with the candidate's times divided by a known speedup. Default settings: 7 rounds, extended to 21, minimum gain 3%.

| Series (how noisy)         | True speedup | Kept by V4 rule | Kept before the paired proof | Kept by the paired proof |
| -------------------------- | ------------ | --------------- | ---------------------------- | ------------------------ |
| Python catalog (very)      | 1.25×        | 3%              | 7%                           | 56%                      |
| Python catalog (very)      | 2×           | 68%             | 72%                          | 98%                      |
| Node invoices (noisy)      | 1.25×        | 52%             | 57%                          | 87%                      |
| Node dispatch (moderate)   | 1.12×        | 55%             | 65%                          | 89%                      |
| Unseen Python table render | 1.12×        | 51%             | 52%                          | 89%                      |
| Unseen Node memory command | 1.08×        | 33%             | 33%                          | 72%                      |

Unchanged code was kept in 0.00% to 0.02% of sessions on every real series (3,000 to 6,000 sessions each).

Later, four more series were taken on purpose under a load that kept all processors busy (588 to 1,596 runs, 6,000 sessions each). Unchanged code was kept in 0.00% to 0.02% of sessions on three of them, and in 0.08% on a program that takes one of two speeds at random. That share counts both rules together.

The first version of this rule used the old fixed run order. On one real series it kept unchanged code in 0.15% of sessions, above its own limit. Drawing the order of every round removed that (0.00%) at no cost in power, and is the reason the order is now drawn.

On a live test, a small program was run on a simulated wandering machine (it goes from full speed to 1.8 times slower and back every 24 seconds) with a real patch and with a patch that changes nothing. Before the paired proof it kept the real patch 2 times in 6. With it, 6 times in 6. Neither kept the empty patch.

With the load of each run known, and 4 wins of 7 enough for more rounds, five new recordings gave these shares of sessions kept (1,500 each, after the rule on the interval of the rounds):

| Series                   | Gain 5%: before, now | Gain 8%  | Gain 12% | Unchanged code |
| ------------------------ | -------------------- | -------- | -------- | -------------- |
| Node loop, busy          | 4%, 5%               | 33%, 56% | 72%, 81% | 0.00%          |
| Python loop, busy        | 1%, 0%               | 6%, 12%  | 29%, 57% | 0.00%          |
| TypeScript example, busy | 1%, 1%               | 13%, 36% | 45%, 81% | 0.00%          |
| Longer Python, busy      | 0%, 1%               | 5%, 12%  | 36%, 67% | 0.00%          |
| Longer Node, quiet       | 50%, 38%             | 74%, 67% | 85%, 83% | 0.00%          |

A gain of 5% stays out of reach on a busy PC. It is only 2% past the minimum gain, and 21 rounds cannot show 2% when single runs differ by 6% and more. On a quiet machine the correction adds a little noise of its own and costs a few points.

## The drawn order and the other two rules

Before 5.0 the runs followed a fixed, balanced pattern. A fixed sequence can repeatedly favour one side if the machine has a similar rhythm. Random draws balance the slots on average. Individual sessions can still line up with that rhythm.

That matters for the two rules that are not exact tests. On a contrived machine that is always fast in the same place of every round, replayed sessions of unchanged code were called faster by the interval rule in about 0.5% of sessions with the drawn order (none with the old pattern). On the same machine the old pattern is the one that fails when the machine is in step with its 18-run cycle: 1 session in 3. The early stop is protected in two ways: it waits for four rounds, and it does not fire while the candidate has sat in only one place of its rounds. On recorded timings from real commands the drawn order and the old pattern gave the same results.

## When the original slows down after the trial

On a speed comparison with a freshly drawn order and at least seven rounds, Fast Anything 4.5 can flag a possible interaction between launches. It checks the original runs that followed a candidate within one or two launches, including across round boundaries. The flag requires all of them to be slower than every more distant original, their median to be at least 8% higher, at least three observations per group and repeated switches between the two groups.

The optional `timing.slowerAfterTrial` value is the shortest matching window, 1 or 2. A warning on a winning patch asks you to reset shared state and finish background work before rechecking. It leaves the measured verdict unchanged. Other changes in system load can produce the same pattern. A short run can easily miss it, and silence gives no guarantee of independence.

## Limits

- The bound rests on three things: the order is drawn afresh for the session; how long a run takes does not depend on which side ran just before it; and, for a gain that exists but is under the minimum, the candidate is faster by about the same share whether the machine is fast or slow at that moment.
- A gain close to the minimum is still hard to prove: each round must be won by the whole minimum gain.
- A slow command costs more when a promising first pass is extended to 21 rounds. Name `--runs` to fix the count.
- The numbers above come from one Windows PC. `fast noise` measures what can be proven for your command on your machine.
