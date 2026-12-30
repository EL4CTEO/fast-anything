import type { Command, Options } from './model.js';
import { fileURLToPath } from 'node:url';

export const examples = [
  { value: 'memory', label: 'Use less memory', hint: 'calculate a power bill' },
  { value: 'speed', label: 'Make it faster', hint: 'route messages' },
  { value: 'cpu', label: 'Use less CPU time', hint: 'route messages' },
  { value: 'leaks', label: 'Spot a memory leak', hint: 'find retained readings' },
  { value: 'matrix', label: 'Optimize matrix calculations', hint: 'Requires Python and NumPy' },
  { value: 'resources', label: 'Measure resource use', hint: 'inspect a workload' },
];

export function demo(kind = 'memory'): { root: string; name: Command; input: Options } {
  if (!examples.some((e) => e.value === kind))
    throw new Error('Try fast demo memory, speed, cpu, leaks, matrix or resources.');
  if (kind === 'matrix') {
    const root = fileURLToPath(new URL('../examples/v4-matrix/', import.meta.url));
    return {
      root,
      name: 'optimize',
      input: { goal: 'memory', mode: 'native', budget: 300, runs: 7, limit: 1 },
    };
  }
  const folder =
    kind === 'leaks' ? 'v4-leaks' : kind === 'speed' || kind === 'cpu' ? 'v4-dispatch' : 'v4-memory';
  const root = fileURLToPath(new URL('../examples/' + folder + '/', import.meta.url));
  if (kind === 'leaks' || kind === 'resources') return { root, name: kind, input: {} };
  return {
    root,
    name: 'optimize',
    input: { goal: kind as Options['goal'], mode: 'native', budget: 180, runs: 5, limit: 1 },
  };
}
