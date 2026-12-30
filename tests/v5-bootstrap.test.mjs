import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { readFileSync } from 'node:fs';
import test from 'node:test';
import { distribution, interval } from '../dist/bootstrap.js';

function add(table, value, count) {
  table.set(value, (table.get(value) ?? 0n) + count);
}

// For tiny samples, enumerate every ordered resample, including repeated draws.
function enumerate(values) {
  const table = new Map();
  const n = values.length,
    mid = Math.floor(n / 2);
  const draws = [];
  function visit() {
    if (draws.length === n) {
      const sorted = draws.toSorted((a, b) => a - b);
      add(table, n % 2 ? sorted[mid] : (sorted[mid - 1] + sorted[mid]) / 2, 1n);
      return;
    }
    for (const x of values) {
      draws.push(x);
      visit();
      draws.pop();
    }
  }
  visit();
  return table;
}

// Independent BigInt oracle. Group equal values first. Both central draws
// equal v unless at least half the draws are strictly below or strictly
// above v. For even n, a split exactly in half belongs to both exclusions.
function oracle(values) {
  const n = values.length,
    h = Math.ceil(n / 2);
  const total = BigInt(n) ** BigInt(n);
  const factorial = [1n];
  for (let i = 1; i <= n; i++) factorial.push(factorial.at(-1) * BigInt(i));
  const binomial = factorial.map((v, i) => factorial[n] / (v * factorial[n - i]));
  const tail = (m) => {
    let sum = 0n;
    for (let i = h; i <= n; i++)
      sum += binomial[i] * BigInt(m) ** BigInt(i) * BigInt(n - m) ** BigInt(n - i);
    return sum;
  };
  const counts = new Map();
  for (const value of values) counts.set(value, (counts.get(value) ?? 0) + 1);
  const groups = [...counts].sort(([x], [y]) => x - y);
  const table = new Map();
  const power = (x) => BigInt(x) ** BigInt(h);
  let below = 0;
  for (const [v, same] of groups) {
    const above = n - below - same;
    let diagonal = total - tail(below) - tail(above);
    if (n % 2 === 0) {
      diagonal += binomial[h] * power(below) * power(above);
      // When the central values differ, one half must end at v and
      // the other start at a distinct w. Count the two events directly.
      const first = power(below + same) - power(below);
      let higher = above;
      for (const [w, count] of groups) {
        if (w <= v) continue;
        const second = power(higher) - power(higher - count);
        add(table, (v + w) / 2, binomial[h] * first * second);
        higher -= count;
      }
    }
    add(table, v, diagonal);
    below += same;
  }
  assert.equal(
    [...table.values()].reduce((s, c) => s + c, 0n),
    total,
  );
  return table;
}

function checkMass(values, table) {
  const result = distribution(values);
  const expected = [...table].sort(([x], [y]) => x - y);
  assert.equal(result.mass.length, expected.length);
  let through = 0n;
  for (const [i, [value, count]] of expected.entries()) {
    through += count;
    assert.equal(result.mass[i].value, value);
    assert.equal(result.mass[i].cumulative, through);
  }
  assert.equal(result.total, BigInt(values.length) ** BigInt(values.length));
  return result;
}

// The exhaustive product is small here. Check both endpoints including ties.
function product(x, y) {
  const table = new Map();
  let total = 0n;
  for (const [a, m] of x)
    for (const [b, k] of y) {
      add(table, a / b, m * k);
      total += m * k;
    }
  const sorted = [...table].sort(([a], [b]) => a - b);
  function quantile(q) {
    let count = 0n;
    return sorted.find(([, mass]) => 40n * (count += mass) >= q * total)[0];
  }
  return { low: quantile(1n), high: quantile(39n) };
}

// For big samples, certify the exact quantile without constructing the
// product. Binary search each numerator's row independently, counting all
// outcomes strictly below and at or below the proposed endpoint.
function certify(a, b, value, q) {
  const y = [...b].sort(([x], [y]) => y - x);
  const prefix = [0n];
  for (const [, count] of y) prefix.push(prefix.at(-1) + count);
  let below = 0n,
    through = 0n,
    total = 0n;
  for (const [x, count] of a) {
    function mass(inclusive) {
      let lo = 0,
        hi = y.length;
      while (lo < hi) {
        const mid = (lo + hi) >>> 1;
        const r = x / y[mid][0];
        if (inclusive ? r <= value : r < value) lo = mid + 1;
        else hi = mid;
      }
      return count * prefix[lo];
    }
    below += mass(false);
    through += mass(true);
    total += count * prefix.at(-1);
  }
  assert.ok(40n * below < q * total && q * total <= 40n * through, 'Expected quantile ' + q + '/40');
}

test('all ordered resamples agree on odd and even medians, ties and both ratio endpoints', () => {
  for (const values of [
    [3, 1, 2],
    [5, 1, 7, 3],
    [2, 9, 2, 7, 4],
    [8, 2, 6, 2, 4, 6],
  ]) {
    const other = values.map((v, i) => v + (i + 1) / 7);
    const x = enumerate(values),
      y = enumerate(other);
    assert.deepEqual(oracle(values), x);
    assert.deepEqual(oracle(other), y);
    const a = checkMass(Object.freeze(values), x),
      b = checkMass(other, y);
    assert.deepEqual(interval(a, b), product(x, y));
  }
});

test('the full product agrees on small samples and adjacent doubles', () => {
  for (let n = 3; n <= 21; n++) {
    const x = Array.from({ length: n }, (_, i) => 1 + ((7 * i) % 13) * Number.EPSILON);
    const y = Array.from({ length: n }, (_, i) => 1 + ((3 * i) % 11) * Number.EPSILON);
    const a = oracle(x),
      b = oracle(y);
    assert.deepEqual(interval(checkMass(x, a), checkMass(y, b)), product(a, b));
  }
});

test('stored Vue and Zod benchmark samples reproduce both exact time and control intervals', () => {
  for (const name of ['vue-custom', 'vue-pairs', 'zod-confirmation']) {
    const path = new URL('../docs/benchmarks/' + name + '-windows-x64.json', import.meta.url);
    const { base, trial, control } = JSON.parse(readFileSync(path, 'utf8')).timing.samples;
    const a = oracle(base),
      original = checkMass(base, a);
    for (const side of [trial, control]) {
      const b = oracle(side);
      assert.deepEqual(interval(original, checkMass(side, b)), product(a, b), name);
    }
  }
});

for (const n of [22, 30, 50, 100]) {
  test(
    n + ' runs: every median mass and both exact quantiles agree with independent integer counts',
    () => {
      // The pair sums are all distinct. Their high part identifies i+j
      // and their low part i^2+j^2. At 100 runs this gives 5,050 medians.
      const x = Array.from({ length: n }, (_, i) => 1_000_000 + 30_000 * i + i * i);
      const y = Array.from({ length: n }, (_, i) => 2_000_000 + 40_001 * i + 2 * i * i).reverse();
      const a = oracle(x),
        b = oracle(y);
      assert.equal(a.size, (n * (n + 1)) / 2);
      assert.equal(b.size, a.size);
      const original = checkMass(x, a),
        trial = checkMass(y, b);
      const result = interval(original, trial);
      certify(a, b, result.low, 1n);
      certify(a, b, result.high, 39n);
      if (n === 22) assert.deepEqual(result, product(a, b));
      // Large tails can reverse the conclusion without changing the median.
      const flat = Array(n).fill(1000),
        mixed = Array(n)
          .fill(500)
          .fill(4000, 0, n / 2 - 1);
      const drift = interval(distribution(flat), distribution(mixed));
      assert.deepEqual(drift, product(oracle(flat), oracle(mixed)));
      assert.equal(drift.low, 0.25);
      assert.equal(drift.high, 2);
    },
  );
}

test('one integer of mass decides a tie even when the probabilities round to the same double', () => {
  // Isolate the quantile search with exact weights on both sides of 1/40
  // and 39/40. The difference is much smaller than one floating-point step.
  const u = 10n ** 140n;
  for (const delta of [-1n, 0n, 1n]) {
    const total = 40n * u;
    let cumulative = 0n,
      fraction = 0;
    const mass = [u + delta, 38n * u, u - delta].map((weight, i) => {
      cumulative += weight;
      fraction += Number((weight << 52n) / total) / 2 ** 52;
      return { value: i + 1, cumulative, fraction };
    });
    const actual = interval({ mass, total }, distribution([1, 1, 1]));
    assert.deepEqual(actual, delta < 0n ? { low: 2, high: 3 } : { low: 1, high: 2 });
  }
});

test('malformed direct replay cannot trap the interval calculation in a loop', () => {
  // Keep the timeout outside the calculation. A synchronous infinite loop
  // would otherwise stop the test runner itself.
  const module = new URL('../dist/bootstrap.js', import.meta.url).href;
  const script = `
    import assert from 'node:assert/strict';
    import { distribution, interval } from ${JSON.stringify(module)};
    const invalid = { total: 2n, mass: [
      { value: -0, cumulative: 1n, fraction: 0.5 },
      { value: 1, cumulative: 2n, fraction: 1 }
    ] };
    assert.throws(() => interval(invalid, distribution([1, 1, 1])), RangeError);
  `;
  const result = spawnSync(process.execPath, ['--input-type=module', '-e', script], {
    timeout: 5000,
    encoding: 'utf8',
    windowsHide: true,
  });
  assert.equal(result.status, 0, result.error?.message ?? result.stderr);
});

test('a search can span zero to infinity and still handle finite even midpoints', () => {
  const tiny = Number.MIN_VALUE,
    huge = Number.MAX_VALUE;
  const spread = distribution([tiny, 1, huge]);
  // Both ends have mass at least (7/27)², greater than 1/40.
  assert.deepEqual(interval(spread, spread), { low: 0, high: Infinity });
  // Two outcomes at each value. The six evenly split sequences of draws
  // each have 2^4 assignments. Adding the two central values would overflow.
  const mixed = new Map([
    [huge / 2, 80n],
    [(huge / 4) * 3, 96n],
    [huge, 80n],
  ]);
  const even = checkMass([huge, huge / 2, huge, huge / 2], mixed);
  assert.deepEqual(interval(even, even), product(mixed, mixed));
});

test('the supported range includes constant large and tiny measurements and rejects invalid samples', () => {
  for (const value of [Number.MIN_VALUE, 1, Number.MAX_VALUE]) {
    const x = distribution([value, value, value, value]);
    assert.deepEqual(interval(x, x), { low: 1, high: 1 });
  }
  for (const row of [
    [],
    [1, 2],
    Array(101).fill(1),
    [1, 2, 0],
    [1, 2, -1],
    [1, NaN, 2],
    [1, Infinity, 2],
    Array(3),
  ])
    assert.throws(() => distribution(row), RangeError);
});

test('changing sample sizes reuses only ranks, never an earlier observation or a returned row', () => {
  for (const n of [9, 17, 23, 8, 13, 19, 10, 21, 45, 12, 8, 9, 17, 23]) {
    const values = Array.from({ length: n }, (_, i) => (i % 5) + 1);
    const first = checkMass(values, oracle(values));
    first.mass[0].value = -1;
    first.mass[0].cumulative = 0n;
    first.mass[0].fraction = 1;
    const shifted = values.map((value) => value + n);
    const a = oracle(values),
      b = oracle(shifted);
    assert.deepEqual(interval(checkMass(values, a), checkMass(shifted, b)), product(a, b));
  }
});
