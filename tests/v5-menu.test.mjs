import assert from 'node:assert/strict';
import { test } from 'node:test';
import { spawnSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';
import { homeFor, menuFor, workloadChoices } from '../dist/console.js';
import { MenuState } from '../dist/menu.js';

const driver = fileURLToPath(new URL('./guided.mjs', import.meta.url));
const none = { git: false, scenario: false, checks: false };
const values = (items) => items.map((item) => item.value);

test('noise and compare are in the guided menu, under More tools, and compare waits for two scans', () => {
  assert.ok(values(menuFor()).includes('noise'));
  assert.ok(values(menuFor()).includes('compare'));

  const alone = homeFor(undefined, none);
  assert.ok(values(alone.more).includes('noise'));
  assert.ok(!values(alone.home).includes('noise'));
  // one saved scan, or none, is not enough to compare
  assert.ok(![...alone.home, ...alone.more].some((item) => item.value === 'compare'));

  const twice = homeFor(undefined, { ...none, compare: true });
  assert.ok(values(twice.more).includes('compare'));
  assert.ok(!values(twice.home).includes('compare'));
  // the front of the menu is the same as before
  assert.deepEqual(values(twice.home), values(alone.home));

  // each can be found by what a person would type
  const menu = new MenuState('Project', twice.home, twice.more);
  for (const [typed, found] of [
    ['proven', 'noise'],
    ['steady', 'noise'],
    ['busy machine', 'noise'],
    ['two scans', 'compare'],
    ['slower faster', 'compare'],
  ]) {
    menu.search(typed);
    assert.equal(menu.current.value, found, typed);
  }
});

test('noise can be chosen from the workloads but not from a service scenario', () => {
  const project = {
    workloads: ['catalog'],
    scenario: 'fast-service.json',
    packages: [{ dir: '.', name: 'demo', scripts: ['bench'], benchmarks: ['bench'] }],
  };
  const labels = (choices) => choices.works.map((work) => work.label);
  assert.deepEqual(labels(workloadChoices(project)), ['catalog', 'Local HTTP scenario', 'bench']);
  // noise times a plain command; a scenario starts a server, which it cannot time
  assert.deepEqual(labels(workloadChoices(project, false)), ['catalog', 'bench']);
  assert.ok(!workloadChoices(project, false).works.some((work) => work.options.scenario));
});

for (const [mode, name] of [
  ['noise', 'noise from the menu measures a typed command and shows its curve'],
  ['compare', 'compare from the menu shows what moved between the two newest scans'],
  ['back', 'going back clears each question and its notes from the screen'],
]) {
  test(name, { timeout: 150000 }, () => {
    const result = spawnSync(process.execPath, [driver, mode], {
      encoding: 'utf8',
      windowsHide: true,
      timeout: 140000,
    });
    assert.equal(result.status, 0, result.stderr.slice(-1500));
  });
}
