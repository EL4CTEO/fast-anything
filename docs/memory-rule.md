# Cutting peak memory in a Node report

The [energy forecast](../examples/v4-memory/) estimates the cost of electricity for 48 meters. It repeats a day of 15-second readings against 90 days of hourly rates. The data is deterministic and requires no downloads.

With Fast Anything installed, run the example from the repository root.

```sh
cd examples/v4-memory
node test.mjs
node report.mjs
fast optimize --native --goal memory
```

Open the report to compare peak memory and elapsed time. The optimizer works in a private copy and leaves the original files unchanged. Results depend on the machine, Node version and background activity.

## Where the memory goes

The original `forecastCents` stores 518,400 charges per meter, then calls `reduce` to add them. The program needs only the total. The `stream-sum` rewrite starts at zero and adds each charge as it is computed. The running total uses constant extra space and preserves the order of floating-point addition. Each meter’s result is rounded only when the report is printed.

Replay checks the unrounded return values. This matters because a small error can disappear when a price is rounded to cents. The workload also checks the final printed report.

## When the rule applies

The JavaScript or TypeScript function must create a private empty array, append a single numeric expression inside a simple counted or `for…of` loop and immediately return `array.reduce((sum, value) => sum + value, 0)`. The rule checks both uses against the same local binding and declines other references, shadowed receivers, different reducers and expressions whose result could still be an object or a BigInt.

The rewrite assumes standard array methods and inputs that fit in a JavaScript array. It addresses temporary storage during a large calculation. To investigate memory that remains after the work finishes, see [Node memory checks](leaks-node.md).

After building Fast Anything, run `node --test tests/v4-memory-rule.test.mjs` from the repository root to exercise the rule and its safety checks.
