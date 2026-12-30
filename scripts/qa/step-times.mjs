// Where the time of one command goes, step by step.
//
//   node scripts/qa/step-times.mjs <project> <command> ['<json options>']
//   node scripts/qa/step-times.mjs examples/python go '{"mode":"native","limit":1}'
//
// Each line is: milliseconds since the start, milliseconds the step took, the step as the
// engine announced it. Run it on a copy: `go` creates trials and history for the project.
// Build first (`npm run build`). The last line is a JSON summary.
import { pathToFileURL, fileURLToPath } from 'node:url';
import { dirname, join, resolve } from 'node:path';
import { performance } from 'node:perf_hooks';

const [project, command, json = '{}'] = process.argv.slice(2);
if (!project || !command) {
  console.error("usage: node scripts/qa/step-times.mjs <project> <command> ['<json options>']");
  process.exit(2);
}
const root = resolve(dirname(fileURLToPath(import.meta.url)), '..', '..');
const { Engine } = await import(pathToFileURL(join(root, 'dist', 'engine.js')).href);
const start = performance.now();
const steps = [];
const engine = new Engine(resolve(project), (text) => {
  steps.push([Math.round(performance.now() - start), String(text).slice(0, 110)]);
});
const view = await engine.execute(command, JSON.parse(json));
const total = Math.round(performance.now() - start);
steps.forEach(([at, text], i) => {
  const took = (i + 1 < steps.length ? steps[i + 1][0] : total) - at;
  console.log(String(at).padStart(7), String(took).padStart(6), text);
});
const trial = view.attempts?.find((a) => a.id === view.winner) ?? view.attempts?.at(-1);
console.log(
  JSON.stringify({
    total,
    outcome: view.outcome,
    status: trial?.result?.status,
    speedup: trial?.result?.timing?.speedup,
    settled: trial?.result?.timing?.settled,
    phases: view.scan?.phases,
  }),
);
