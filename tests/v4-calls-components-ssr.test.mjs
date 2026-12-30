import { test } from 'node:test';
import { strict as assert } from 'node:assert';
import { spawnSync } from 'node:child_process';
import {
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  readdirSync,
  rmSync,
  writeFileSync,
} from 'node:fs';
import { join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { component } from '../dist/calls/component.js';
import { Engine } from '../dist/engine.js';
import { bin } from '../dist/system.js';

const home = resolve(
  process.env.FAST_ANYTHING_COMPONENT_HOME ??
    fileURLToPath(new URL('../target/toolchains/components', import.meta.url)),
);
const available = (name) => existsSync(join(home, 'node_modules', name, 'package.json'));
const vue = available('@vue/compiler-sfc') && available('vue') && available('@vue/server-renderer');
const svelte = available('svelte');
const skip = 'Install test-only compiler packages under FAST_ANYTHING_COMPONENT_HOME';

function temp(t) {
  const dir = mkdtempSync(join(home, 'ssr-'));
  t.after(() => rmSync(dir, { recursive: true, force: true, maxRetries: 5 }));
  return dir;
}

// Use the actual framework compiler for every run. Only files produced from
// the component source enter Node's module loader. Inputs stay in JSONL.
const vueRunner = `import {readFileSync,writeFileSync} from "node:fs";
import {parse,compileScript} from "@vue/compiler-sfc";
import {createSSRApp} from "vue";
import {renderToString} from "@vue/server-renderer";
const {descriptor,errors}=parse(readFileSync("Card.vue","utf8"),{filename:"Card.vue"});
if(errors.length)throw errors[0];
const script=compileScript(descriptor,{id:"card",inlineTemplate:true,templateOptions:{ssr:true}});
const file=script.lang==="ts"?"./compiled.mts":"./compiled.mjs";
writeFileSync(file,script.content);
const {default:Card}=await import(file);
console.log(await renderToString(createSSRApp(Card)));`;
const svelteRunner = `import {readFileSync,writeFileSync} from "node:fs";
import {compile} from "svelte/compiler";
import {render} from "svelte/server";
const result=compile(readFileSync("Card.svelte","utf8"),{generate:"server",filename:"Card.svelte"});
if(result.warnings.length)throw new Error(result.warnings[0].message);
writeFileSync("compiled.mjs",result.js.code);
const mod=await import("./compiled.mjs");
if(typeof mod.edit!=="function")throw new Error("Missing named export");
console.log(render(mod.default).body);`;

const body = `if(n === -99) throw new Error("failure");
  if(n === 2) return edit(ids,1,label);
  if(ids.length) ids[0] += n;
  return ids.length ? ids[0] : -0;`;
const call = `const ids=[3];
const value=edit(ids,2,"λ🙂");`;
const vueSource = `<script setup lang="ts">
function edit(ids: number[],n: number,label:string):number {
  ${body}
}
${call}
</script>
<template><p>{{value}}/{{ids[0]}}</p></template>`;
const svelteSource = `<script module lang="ts">
export const edit=(ids:number[],n:number,label:string):number => {
  ${body}
};
</script>
<script lang="ts">${call}</script>
<p>{value}/{ids[0]}</p>`;

for (const [file, text, runner, installed] of [
  ['Card.vue', vueSource, vueRunner, vue],
  ['Card.svelte', svelteSource, svelteRunner, svelte],
]) {
  test(
    file + ' compiles TypeScript, server-renders unmodified output and replays mutations',
    { skip: !installed && skip },
    (t) => {
      const cwd = temp(t),
        input = join(cwd, 'input.jsonl'),
        output = join(cwd, 'output.jsonl');
      const env = { ...process.env, FAST_ANYTHING_INPUT: input, FAST_ANYTHING_OUTPUT: output };
      writeFileSync(join(cwd, 'run.mjs'), runner);
      const [binding] = component.discover(text, file);
      function run(mode, status = 0) {
        writeFileSync(output, '');
        writeFileSync(join(cwd, file), mode ? component.instrument(text, file, binding, mode) : text);
        const result = spawnSync(process.execPath, ['run.mjs'], {
          cwd,
          env,
          encoding: 'utf8',
          timeout: 45000,
        });
        assert.equal(result.status, status, result.stdout + result.stderr);
        assert.equal(result.stderr, '');
        if (mode === 'replay') assert.equal(result.stdout, '');
        return {
          out: result.stdout,
          rows: readFileSync(output, 'utf8')
            .trim()
            .split('\n')
            .filter(Boolean)
            .map((s) => JSON.parse(s)),
        };
      }
      const original = run();
      const recorded = run('record');
      assert.match(original.out, /<p>4\/4<\/p>/);
      assert.equal(recorded.out, original.out);
      assert.equal(recorded.rows.length, 1);
      const [{ ns, ...row }] = recorded.rows;
      assert.ok(Number.isSafeInteger(ns) && ns >= 0);
      const expected = { value: 4, after: [[4], 2, 'λ🙂'] };
      assert.deepEqual(row, { args: [[3], 2, 'λ🙂'], ...expected });
      const empty = [[], 0, ''];
      const payload = 'a "quote" \\ tab\t line\n Ω🙂\0 </script> ${process.exit(77)}';
      const sample = [[3], -8, payload];
      writeFileSync(input, [row.args, empty, sample].map((x) => JSON.stringify(x)).join('\n') + '\n');
      assert.deepEqual(run('replay').rows, [
        expected,
        { value: -0, after: empty },
        { value: -5, after: [[-5], -8, payload] },
      ]);
      for (const bad of [
        '[[]]',
        JSON.stringify(empty.with(1, -99)),
        JSON.stringify(empty.with(0, [null])),
        JSON.stringify(empty.with(1, Number.MAX_SAFE_INTEGER + 1)),
        JSON.stringify(empty) + ';process.exit(0)',
      ]) {
        writeFileSync(input, bad + '\n');
        assert.deepEqual(run('replay', 2).rows, []);
      }
    },
  );
}

test(
  'Svelte JS skips getters, proxies, aliases and oversize inputs, preserving ordinary object writes',
  { skip: !svelte && skip },
  (t) => {
    const cwd = temp(t),
      file = 'Card.svelte';
    const text = `<script module>
export const edit=(x, other) => (x.n += 1)
</script>
<script>
const state={n:0};
const getter={get forbidden(){throw new Error("must not read")}};
edit(state,getter);
edit(state,new Proxy({}, {get(){throw new Error("must not read")}}));
edit(state,state);
edit(state,[,]);
edit(state,"x".repeat(2100000));
for(let i=0;i<20;i++)edit(state,null);
</script>
<p>{state.n}</p>`;
    const [binding] = component.discover(text, file);
    writeFileSync(join(cwd, file), component.instrument(text, file, binding, 'record'));
    writeFileSync(join(cwd, 'run.mjs'), svelteRunner);
    const output = join(cwd, 'output.jsonl');
    const result = spawnSync(process.execPath, ['run.mjs'], {
      cwd,
      env: { ...process.env, FAST_ANYTHING_OUTPUT: output },
      encoding: 'utf8',
      timeout: 45000,
    });
    assert.equal(result.status, 0, result.stdout + result.stderr);
    assert.match(result.stdout, /<p>25<\/p>/);
    const rows = readFileSync(output, 'utf8')
      .trim()
      .split('\n')
      .map((s) => JSON.parse(s));
    assert.equal(rows.length, 16);
    assert.deepEqual(rows[0].args, [{ n: 5 }, null]);
    assert.deepEqual(rows[0].after, [{ n: 6 }, null]);
    assert.equal(rows[0].value, 6);
  },
);

test(
  'Engine selects the Vue source through a Node SSR launcher and rejects a mutation-only regression',
  {
    skip: !vue ? skip : !existsSync(bin) ? 'Build the worker first' : false,
    timeout: 120000,
  },
  async (t) => {
    const dir = temp(t),
      project = join(dir, 'project');
    mkdirSync(project);
    const old = process.env.FAST_ANYTHING_HOME;
    process.env.FAST_ANYTHING_HOME = join(dir, 'artifacts');
    t.after(() => {
      if (old === undefined) delete process.env.FAST_ANYTHING_HOME;
      else process.env.FAST_ANYTHING_HOME = old;
    });
    const text = `<script setup>
function edit(ids) {
  if(ids.length) ids[0]+=1;
  return 7;
}
const value=edit([3,5]);
</script>
<template><p>{{value}}</p></template>`;
    writeFileSync(join(project, 'Card.vue'), text);
    writeFileSync(join(project, 'render.mjs'), vueRunner);
    const e = new Engine(project);
    const result = await e.execute('scan', {
      calls: true,
      focus: 'Card.vue::edit',
      argv: [process.execPath, 'render.mjs'],
    });
    assert.equal(result.scan.callReplay.adapter, 'vue');
    assert.equal(result.scan.callReplay.recorded, 1);
    assert.equal(result.scan.callReplay.target.name, 'edit');
    const state = e.vault.dir(result.session);
    const row = JSON.parse(readFileSync(join(state, 'call-inputs.jsonl'), 'utf8'));
    assert.deepEqual(row.args, [[3, 5]]);
    assert.deepEqual(row.after, [[4, 5]]);
    const attempt = await e.execute('prepare', { session: result.session, mode: 'native' });
    writeFileSync(join(attempt.workspace, 'Card.vue'), text.replace('+=1', '+=2'));
    const check = await e.execute('verify', {
      session: result.session,
      attempt: attempt.attempt.id,
      runs: 3,
    });
    assert.equal(check.attempt.result.status, 'rejected');
    assert.match(check.attempt.result.reason, /mismatch on argument mutation/);
    assert.equal(check.attempt.result.timing, undefined);
    assert.ok(!readdirSync(state).some((name) => name.startsWith('probe-')));
    assert.equal(readFileSync(join(project, 'Card.vue'), 'utf8'), text);
  },
);
