import { execFileSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';

// Only whole test files that use stored data, mocked processes or temporary
// source fixtures. Do not select individual cases from live workload suites.
const suites = [
  'brand',
  'v4-architecture',
  'v45-check-delivery',
  'v45-release-evidence',
  'v45-session-compat',
  'v5-built-programs',
  'v5-coach',
  'v5-diagnosis-budget',
  'v5-diagnosis-targets',
  'v5-package',
  'v5-verification-budget',
  'worker-build',
];

execFileSync(
  process.execPath,
  ['--test', '--test-concurrency=1', ...suites.map((name) => 'tests/' + name + '.test.mjs')],
  {
    cwd: fileURLToPath(new URL('../..', import.meta.url)),
    stdio: 'inherit',
    windowsHide: true,
  },
);
