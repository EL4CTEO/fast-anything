import { test } from 'node:test';
import { strict as assert } from 'node:assert';
import {
  mkdtempSync,
  writeFileSync,
  mkdirSync,
  readFileSync,
  rmSync,
  symlinkSync,
  existsSync,
  realpathSync,
  statSync,
} from 'node:fs';
import { execFileSync } from 'node:child_process';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import { Vault, git, safe } from '../dist/workspace.js';
const tmp = mkdtempSync(join(tmpdir(), 'node dependencies è-'));
process.env.FAST_ANYTHING_HOME = join(tmp, 'vault');
test.after(() => rmSync(tmp, { force: true, recursive: true, maxRetries: 4 }));
function put(path, text) {
  mkdirSync(dirname(path), { recursive: true });
  writeFileSync(path, typeof text === 'string' ? text : JSON.stringify(text));
}
function mount(source, target) {
  mkdirSync(dirname(target), { recursive: true });
  symlinkSync(source, target, process.platform === 'win32' ? 'junction' : 'dir');
}
function app(name) {
  const root = join(tmp, name);
  const write = (file, data) => put(join(root, file), data);
  write('package.json', { name: 'store', private: true, workspaces: ['apps/*', 'packages/*'] });
  write('apps/api/package.json', { name: '@store/api', type: 'module' });
  write(
    'apps/api/index.mjs',
    `import {version} from '@store/items'; import {sum} from '@store/tools'; console.log(version,sum(1,2))`,
  );
  write('packages/items/package.json', { name: '@store/items', type: 'module', exports: './index.js' });
  write('packages/items/index.js', `export const version='original'\n`);
  write('packages/tools/package.json', { name: '@store/tools', type: 'module', exports: './index.js' });
  write('packages/tools/index.js', `export {sum} from 'external'`);
  write('packages/tools/node_modules/external/package.json', {
    name: 'external',
    type: 'module',
    exports: './index.js',
  });
  write('packages/tools/node_modules/external/index.js', `export const sum=(x,y)=>x+y`);
  write('node_modules/.cache/ignored', 'stale');
  write('node_modules/.bin/ping', 'local-tool');
  mount(join(root, 'packages/items'), join(root, 'node_modules/@store/items'));
  mount(join(root, 'packages/tools'), join(root, 'apps/api/node_modules/@store/tools'));
  return root;
}
const launch = (dir) =>
  execFileSync(process.execPath, ['apps/api/index.mjs'], {
    cwd: dir,
    encoding: 'utf8',
    windowsHide: true,
  }).trim();
test('workspace dependencies resolve in each trial and never execute original packages', async () => {
  const root = app('monorepo');
  assert.equal(launch(root), 'original 3');
  const vault = new Vault(root),
    snap = await vault.snapshot();
  const trial = join(snap.state, 'temp');
  await vault.clone(snap, trial);
  const file = 'packages/items/index.js';
  put(join(trial, file), `export const version='candidate'\n`);
  assert.equal(launch(trial), 'candidate 3');
  assert.equal(launch(snap.base), 'original 3');
  assert.equal(launch(root), 'original 3');
  for (const dir of [snap.base, trial]) {
    // the temp folder itself may sit behind a link (/var on macOS): compare real paths
    const real = realpathSync(dir);
    assert.equal(realpathSync(join(dir, 'node_modules/@store/items')), join(real, 'packages/items'));
    assert.equal(
      realpathSync(join(dir, 'apps/api/node_modules/@store/tools')),
      join(real, 'packages/tools'),
    );
    assert.ok(!existsSync(join(dir, 'node_modules/.cache/ignored')));
    assert.ok(statSync(join(dir, 'node_modules/.bin/ping')).isFile());
  }
  put(join(trial, 'node_modules/.cache/run'), 'new');
  assert.ok(!existsSync(join(root, 'node_modules/.cache/run')));
  assert.equal(git(trial, ['status', '--porcelain']).trim(), 'M packages/items/index.js');
});
test('safe path checks terminate for non-normalized roots and refuse links', () => {
  const root = app('paths');
  assert.equal(safe(root + '/./', 'packages/items/index.js'), join(root, 'packages/items/index.js'));
  assert.throws(() => safe(root, 'node_modules/@store/items/index.js'), /linked/);
});
test('a checkout preserves file bytes in projects with Git normalization rules', async () => {
  const root = join(tmp, 'line endings');
  put(join(root, 'package.json'), { name: 'endings' });
  put(join(root, '.gitattributes'), '*.ts text eol=lf\n');
  const path = join(root, 'lib.ts');
  put(path, 'export const a = 1\r\n// già\r\n');
  const v = new Vault(root),
    snap = await v.snapshot(),
    trial = join(snap.state, 'trial');
  await v.clone(snap, trial);
  assert.deepEqual(readFileSync(join(snap.base, 'lib.ts')), readFileSync(path));
  assert.deepEqual(readFileSync(join(trial, 'lib.ts')), readFileSync(path));
});
test('tracked ignored sources keep the latest unstaged bytes while secrets and caches stay out', async () => {
  const root = join(tmp, 'tracked');
  const project = join(root, 'apps', 'web');
  const path = join(project, 'src', '[active].ts');
  put(join(root, '.gitignore'), '**/src/*.ts\n**/.env*\n**/node_modules/\n');
  put(path, 'export const answer = 1\n');
  put(join(project, 'src', '.env.development'), 'private');
  put(join(project, 'src', 'service.KEY'), 'private');
  put(join(project, 'src', '.npmrc'), 'private');
  put(join(project, 'package.json'), { name: 'not-published', private: true });
  put(join(project, 'node_modules', '.cache', 'old'), 'private');
  git(root, ['init', '-q']);
  git(root, ['add', '-f', '--', 'apps']);
  const before = git(root, ['ls-files', '-s']);
  put(path, 'export const answer = 2\n');
  put(join(project, 'src', 'untracked.ts'), 'should be ignored');
  const vault = new Vault(project),
    snap = await vault.snapshot();
  assert.deepEqual(readFileSync(join(snap.base, 'src', '[active].ts')), readFileSync(path));
  const names = git(snap.base, ['ls-files']).trim().split('\n');
  assert.deepEqual(names, ['package.json', 'src/[active].ts']);
  assert.equal(git(root, ['ls-files', '-s']), before);
  const trial = join(snap.state, 'test-edit');
  await vault.clone(snap, trial);
  assert.deepEqual(readFileSync(join(trial, 'src', '[active].ts')), readFileSync(path));
});
