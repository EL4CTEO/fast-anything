// Trusted, private pilot. Run this wrapper from the target branch. Only the
// parent sees Actions' writable files. GitHub never receives workload logs.
import { spawnSync } from 'node:child_process';
import { appendFileSync, lstatSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { exitFor, githubRange } from '../dist/pr/command.js';
import { headline, renderReview, source } from '../dist/pr/report.js';
import { hash } from '../dist/system.js';

const env = process.env;
const tell = (path, text) => appendFileSync(path, text + '\n');
const escape = (s) => s.replaceAll('%', '%25').replaceAll('\r', '%0D').replaceAll('\n', '%0A');
function publish(report, folder) {
  const verified = report.suggestion?.status === 'verified';
  const file = source(report);
  const line = verified ? report.suggestion.line : report.diagnosis?.hotspot?.line;
  const location =
    file && /^[\w.@+ /-]+$/.test(file) && Number.isSafeInteger(line) && line > 0
      ? ',file=' + file + ',line=' + line
      : '';
  const summary = renderReview(report, true);
  if (verified) {
    const patch = join(folder, 'candidate.patch');
    const stat = lstatSync(patch);
    if (!stat.isFile() || stat.size < 1 || stat.size > 500000) throw new Error();
    const bytes = readFileSync(patch);
    if (!report.suggestion.saved || hash(bytes) !== report.suggestion.sha256) throw new Error();
    writeFileSync(join(env.RUNNER_TEMP, 'fast-anything.patch'), bytes, { mode: 0o600, flag: 'wx' });
  }
  tell(env.GITHUB_STEP_SUMMARY, summary);
  if (verified) tell(env.GITHUB_OUTPUT, 'verified=true');
  const level = exitFor(report.status) ? 'error' : 'notice';
  const text = headline(report) + (verified ? ' A verified patch is available for human review.' : '');
  console.log('::' + level + ' title=Fast Anything' + location + '::' + escape(text));
}

function main() {
  const event = JSON.parse(readFileSync(env.GITHUB_EVENT_PATH, 'utf8'));
  const refs = githubRange(event, env);
  const folder = mkdtempSync(join(env.RUNNER_TEMP, 'fa-job-'));
  try {
    const childEnv = { PATH: env.PATH, HOME: folder, LANG: 'C.UTF-8', CI: 'true', TMPDIR: folder };
    if (process.platform === 'win32')
      Object.assign(childEnv, {
        SystemRoot: env.SystemRoot,
        PATHEXT: env.PATHEXT,
        ComSpec: env.ComSpec,
        USERPROFILE: folder,
        TEMP: folder,
        TMP: folder,
      });
    for (const key of [
      'GITHUB_EVENT_NAME',
      'GITHUB_EVENT_PATH',
      'GITHUB_REPOSITORY',
      'GITHUB_REPOSITORY_ID',
      'GITHUB_ACTOR',
      'GITHUB_TRIGGERING_ACTOR',
    ])
      childEnv[key] = env[key];
    const result = spawnSync(
      process.execPath,
      [
        fileURLToPath(new URL('../dist/cli.js', import.meta.url)),
        'pr',
        '--github',
        '--json',
        '--patch',
        join(folder, 'candidate.patch'),
      ],
      {
        env: childEnv,
        encoding: 'utf8',
        maxBuffer: 2 * 1024 * 1024,
        timeout: 9 * 60 * 1000,
      },
    );
    if (result.error || ![0, 3].includes(result.status)) throw new Error();
    const report = JSON.parse(result.stdout);
    if (
      report.action !== 'pr' ||
      report.schema !== 1 ||
      report.base !== refs.base ||
      report.head !== refs.head ||
      report.status === 'preview' ||
      exitFor(report.status) !== result.status
    )
      throw new Error();
    publish(report, folder);
    process.exitCode = result.status;
  } finally {
    rmSync(folder, { recursive: true, force: true, maxRetries: 4 });
  }
}
try {
  main();
} catch {
  console.error(
    '::error title=Fast Anything::Review could not finish. Check the trusted event, policy, checkout and runtime.',
  );
  process.exitCode = 1;
}
