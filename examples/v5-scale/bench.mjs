// A report over n readings. Run it as `node bench.mjs 4000`.
// `smooth` does a fixed amount of work per reading, so its cost grows in step with n.
// `closePairs` compares every reading with every other one, so its cost grows with n squared.
// At a few thousand readings `smooth` is most of the run. `scale` shows which one takes over.

function readings(n) {
  // A fixed sequence, so every run with the same n prints the same result.
  const values = new Float64Array(n);
  let seed = 12345;
  for (let i = 0; i < n; i++) {
    seed = (seed * 1103515245 + 12345) % 2147483648;
    values[i] = seed / 2147483648;
  }
  return values;
}

export function smooth(values) {
  let total = 0;
  for (let i = 0; i < values.length; i++) {
    let x = values[i];
    for (let step = 0; step < 2500; step++) x = (x * 0.999 + 0.001 * step) % 7;
    total += x;
  }
  return total;
}

export function closePairs(values) {
  let pairs = 0;
  for (let i = 0; i < values.length; i++)
    for (let j = i + 1; j < values.length; j++) if (Math.abs(values[i] - values[j]) < 0.0001) pairs++;
  return pairs;
}

const n = Number(process.argv[2] ?? 2000);
if (!Number.isInteger(n) || n < 1) throw new Error('Pass a positive whole number of readings.');
const values = readings(n);
console.log(
  n + ' readings · smoothed ' + smooth(values).toFixed(3) + ' · close pairs ' + closePairs(values),
);
