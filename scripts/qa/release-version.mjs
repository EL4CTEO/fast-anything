import assert from 'node:assert/strict';
import { globSync, readFileSync } from 'node:fs';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { parseArgs } from 'node:util';
import { parse } from 'smol-toml';

const checkout = fileURLToPath(new URL('../..', import.meta.url));

export function checkReleaseVersion({ root = checkout, expected, tag } = {}) {
  const text = (path) => readFileSync(join(root, path), 'utf8');
  const json = (path) => JSON.parse(text(path));
  const toml = (path) => parse(text(path));
  const pkg = json('package.json');
  const version = pkg.version;
  assert.match(
    version,
    /^(?:0|[1-9]\d*)\.(?:0|[1-9]\d*)\.(?:0|[1-9]\d*)(?:-[0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*)?$/,
  );
  if (expected !== undefined)
    assert.equal(version, expected, 'package.json disagrees with the requested version');
  if (tag !== undefined) {
    assert.match(tag, /^v4\.5\.(?:0|[1-9]\d*)$/, 'The release tag must be v4.5.x');
    assert.equal(tag, `v${version}`, 'The release tag and package.json disagree');
  }
  const check = (actual, file) => assert.equal(actual, version, `${file} must specify ${version}`);
  const lock = json('package-lock.json');
  check(lock.version, 'package-lock.json version');
  check(lock.packages?.['']?.version, 'package-lock.json packages[""] version');
  assert.deepEqual(lock.packages[''].bin, pkg.bin, 'package-lock.json disagrees with the npm commands');
  for (const file of ['.claude-plugin/plugin.json', '.codex-plugin/plugin.json'])
    check(json(file).version, file);
  check(text('src/meta.ts').match(/^export const version = '([^']+)';$/m)?.[1], 'src/meta.ts');

  const { workspace } = toml('Cargo.toml');
  check(workspace.package.version, 'Cargo.toml workspace.package.version');
  const crates = globSync(
    workspace.members.map((member) => `${member}/Cargo.toml`),
    { cwd: root },
  );
  assert.ok(crates.length > 0, 'No Cargo workspace members found');
  const cargoLock = toml('Cargo.lock').package.filter((crate) => !crate.source);
  assert.equal(cargoLock.length, crates.length, 'Cargo.lock disagrees with the workspace member list');
  for (const file of crates) {
    const crate = toml(file).package;
    check(crate.version?.workspace ? workspace.package.version : crate.version, file);
    check(cargoLock.find(({ name }) => name === crate.name)?.version, `Cargo.lock ${crate.name}`);
  }
  const launcher = toml('launcher/Cargo.toml').package;
  check(launcher.version, 'launcher/Cargo.toml');
  const launcherLock = toml('launcher/Cargo.lock').package;
  check(
    launcherLock.find(({ name, source }) => !source && name === launcher.name)?.version,
    'launcher/Cargo.lock',
  );

  const sections = text('CHANGELOG.md').replaceAll('\r\n', '\n').split(/^## /m);
  const notes = sections.filter((section) => section.startsWith(`${version}\n`));
  assert.ok(
    notes.length === 1 && notes[0].slice(version.length).trim(),
    `CHANGELOG.md needs one populated ## ${version} section`,
  );
  return version;
}

if (import.meta.main) {
  const { values } = parseArgs({ options: { tag: { type: 'string' } } });
  console.log(checkReleaseVersion(values));
}
