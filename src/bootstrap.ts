// The exact bootstrap of a median: each of the n^n ordered resamples of
// the n observations has weight one. Only the middle rank (two middle
// ranks for even n) matters. The number of ways to draw each rank pair
// depends on n alone. Never cache the observations themselves.
type Ranks = { lower: number; upper: number; count: bigint; fraction: number };
type Mass = { value: number; cumulative: bigint; fraction: number };
type Distribution = { mass: Mass[]; total: bigint };
// Odd samples need just one row per rank. All supported odd sizes together
// use 2,499 rows, less than one size of 100. Keep only the two most recent
// even sizes, where each table can grow quadratically.
const oddRanks = new Map<number, Ranks[]>();
const evenRanks = new Map<number, Ranks[]>();

function rankWeights(n: number) {
  const tables = n % 2 ? oddRanks : evenRanks;
  const cached = tables.get(n);
  if (cached) return cached;
  const h = Math.ceil(n / 2);
  const choose = [1n];
  for (let i = 1; i <= n; i++) choose.push((choose[i - 1]! * BigInt(n + 1 - i)) / BigInt(i));
  const powers = Array.from({ length: n + 1 }, (_, x) => {
    const row = [1n],
      b = BigInt(x);
    for (let i = 1; i <= n; i++) row.push(row[i - 1]! * b);
    return row;
  });
  const difference = (k: number) => powers[k]![h]! - powers[k - 1]![h]!;
  const total = powers[n]![n]!;
  const out: Ranks[] = [];
  function add(k: number, j: number, count: bigint) {
    if (!count) return;
    // Round down once. All prefix sums of these multiples of 2^-52 are exact.
    const fraction = Number((count << 52n) / total) / 2 ** 52;
    out.push({ lower: k - 1, upper: j - 1, count, fraction });
  }
  let previous = 0n;
  for (let k = 1; k <= n; k++) {
    // The h-th draw in sorted order is at most rank k if at least h
    // draws land in the first k positions, each with k possible choices.
    let cumulative = 0n;
    for (let i = h; i <= n; i++) cumulative += choose[i]! * powers[k]![i]! * powers[n - k]![n - i]!;
    let atRank = cumulative - previous;
    previous = cumulative;
    if (n % 2 === 0) {
      // For distinct middle ranks k < j there are exactly h draws on
      // either side. Require a maximum of k and a minimum of j.
      const lower = choose[h]! * difference(k);
      for (let j = k + 1; j <= n; j++) {
        const count = lower * difference(n - j + 1);
        atRank -= count;
        add(k, j, count);
      }
    }
    add(k, k, atRank);
  }
  if (tables === evenRanks && tables.size === 2) tables.delete(tables.keys().next().value!);
  tables.set(n, out);
  return out;
}

/** Distribution of the median of a resample drawn with replacement. */
export function distribution(values: readonly number[]): Distribution {
  if (values.length < 3 || values.length > 100)
    throw new RangeError('Expected 3 to 100 observations per side.');
  for (const value of values)
    if (!Number.isFinite(value) || value <= 0)
      throw new RangeError('Expected positive finite observations.');
  const ordered = values.toSorted((a, b) => a - b);
  const n = ordered.length;
  // Peak-memory counters in particular can be identical in every run.
  if (ordered[0] === ordered[n - 1]) {
    const total = BigInt(n) ** BigInt(n);
    return { mass: [{ value: ordered[0]!, cumulative: total, fraction: 1 }], total };
  }
  const weights = rankWeights(n);
  // An odd sample has only one central rank, already in sorted order.
  // Accumulate directly and emit only the final prefix of a tied value.
  if (n % 2) {
    const mass: Mass[] = [];
    let total = 0n,
      prefix = 0;
    for (let i = 0; i < n; i++) {
      const rank = weights[i]!;
      total += rank.count;
      prefix += rank.fraction;
      const value = ordered[i]!;
      if (i + 1 === n || value !== ordered[i + 1])
        mass.push({ value, cumulative: total, fraction: prefix });
    }
    return { mass, total };
  }
  const mass = weights.map(({ lower, upper, count, fraction }) => {
    const x = ordered[lower]!,
      y = ordered[upper]!;
    const mid = lower === upper ? x : (x + y) / 2;
    return { value: Number.isFinite(mid) ? mid : x / 2 + y / 2, cumulative: count, fraction };
  });
  mass.sort((a, b) => a.value - b.value);
  // Distinct pairs can have the same midpoint. Retain the last prefix at each value.
  let total = 0n,
    prefix = 0,
    used = 0;
  for (const row of mass) {
    total += row.cumulative;
    prefix += row.fraction;
    row.cumulative = total;
    row.fraction = prefix;
    if (used && mass[used - 1]!.value === row.value) used--;
    mass[used++] = row;
  }
  mass.length = used;
  return { mass, total };
}

// Exact number of pairs x/y <= cut, used only when rounding might change
// the answer. Count the entire eligible suffix of y for each x.
function exactCount(a: Distribution, b: Distribution, cut: number) {
  let count = 0n,
    previous = 0n,
    j = 0;
  for (const row of a.mass) {
    while (j < b.mass.length && row.value / b.mass[j]!.value > cut) j++;
    if (j === b.mass.length) break;
    const tail = b.total - (j ? b.mass[j - 1]!.cumulative : 0n);
    count += (row.cumulative - previous) * tail;
    previous = row.cumulative;
  }
  return count;
}

// At 100 runs each median can take 5,050 values. Avoid storing and sorting
// all 25,502,500 ratios. As x increases, the first y with x/y <= cut only
// moves right. One linear sweep gives the mass below the cut and the nearest
// attainable ratios on either side. Compare actual quotients to preserve ties.
function partition(a: Distribution, b: Distribution, cut: number, q: 1 | 39) {
  const x = a.mass,
    y = b.mass;
  const px = x.at(-1)!.fraction,
    py = y.at(-1)!.fraction;
  let left = 0,
    right = Infinity;
  let cdf = 0,
    previous = 0,
    j = 0;
  for (const row of x) {
    // Each quotient can be the nearest attainable boundary. Reuse the
    // comparison value instead of dividing the same pair a second time.
    let ratio = row.value / y[j]!.value;
    if (ratio > cut) {
      let excluded;
      do {
        excluded = ratio;
        if (++j === y.length) break;
        ratio = row.value / y[j]!.value;
      } while (ratio > cut);
      right = Math.min(right, excluded);
      if (j === y.length) break;
    }
    left = Math.max(left, ratio);
    cdf += (row.fraction - previous) * (j ? py - y[j - 1]!.fraction : py);
    previous = row.fraction;
  }
  // Rounding rank weights down omits at most (1-px)+(1-py) joint mass.
  // Prefix differences are exact. Each product and each addition incurs
  // at most one epsilon of absolute error (all partial sums below 2).
  // Allow extra margin for q/40 and the comparison. If the bound overlaps
  // the threshold, decide on integer counts, including exact equality.
  const error = 1 - px + (1 - py) + (4 * x.length + 8) * Number.EPSILON;
  const reached =
    Math.abs(cdf - q / 40) > error
      ? cdf >= q / 40
      : exactCount(a, b, cut) * 40n >= BigInt(q) * a.total * b.total;
  return { reached, left, right };
}

/** Equal-tailed 95% interval of the ratio of two independently resampled medians. */
export function interval(a: Distribution, b: Distribution) {
  const x = a.mass,
    y = b.mass;
  // Nonnegative IEEE doubles have the same order as their unsigned bit
  // patterns. Bisecting those integers always advances, even for adjacent
  // doubles. Both endpoints stay attainable. At most 63 sweeps per quantile.
  const bits = new DataView(new ArrayBuffer(16));
  function quantile(q: 1 | 39) {
    let low = x[0]!.value / y.at(-1)!.value;
    let high = x.at(-1)!.value / y[0]!.value;
    // Replay can supply a malformed distribution directly. A valid search
    // halves a nonnegative 63-bit range on every step, even with ties.
    let remaining = 63;
    while (low < high) {
      if (remaining-- === 0) throw new RangeError('Invalid median distribution.');
      // Exact floor((bits(low) + bits(high)) / 2) in two 32-bit words.
      // Both sums fit in 33 bits. Divide the high sum before narrowing it,
      // so even its carry bit survives. The low word inherits the odd bit.
      bits.setFloat64(0, low);
      bits.setFloat64(8, high);
      const lower = bits.getUint32(4) + bits.getUint32(12);
      const upper = bits.getUint32(0) + bits.getUint32(8) + (lower >= 2 ** 32 ? 1 : 0);
      bits.setUint32(0, Math.floor(upper / 2));
      bits.setUint32(4, (upper << 31) | (lower >>> 1));
      const p = partition(a, b, bits.getFloat64(0), q);
      if (p.reached) high = p.left;
      else low = p.right;
    }
    return low;
  }
  return { low: quantile(1), high: quantile(39) };
}
