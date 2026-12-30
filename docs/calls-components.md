# Vue and Svelte call replay in Node

Use a trusted server-side rendering command that compiles the component from its checkout and renders it on Node. Supply the original component path and the function name. For example, a project with a renderer in `render.mjs` can select a function in either component format.

```sh
fast scan --calls --focus Card.vue::edit -- node render.mjs
fast scan --calls --focus Card.svelte::edit -- node render.mjs
```

The worker selects the component source even when the launcher is JavaScript. The normal project command supplies the Vue or Svelte compiler, any TypeScript processing and the renderer. The probe obtains file access through Node's `process.getBuiltinModule`. Use a command that rebuilds from source and actually reaches the selected function. A prebuilt page, browser-only interaction or cached bundle can leave the probe without any calls.

## Eligible functions

The adapter accepts synchronous top-level named functions and single `const` bindings initialized with arrows or anonymous function expressions. It recognizes inline JavaScript and TypeScript in Vue's normal and setup scripts and Svelte's instance and module scripts. For instance, this function changes an array before returning a number.

```vue
<script setup lang="ts">
function edit(ids: number[], delta: number): number {
  if (ids.length) ids[0] += delta
  return ids.length
}
const ids = [3, 5]
const count = edit(ids, 1)
</script>
<template><p>{{ count }}</p></template>
```

The observable return is `2`, and the first argument becomes `[4, 5]`. Increasing the delta inside the function changes the argument even if the rendered count stays at two. Verification checks both observations.

The adapter parses each eligible script with Babel and checks that the name resolves to one stable binding. It inserts the probe inside the selected function, retaining exports, directives, script attributes and markup. It skips external scripts, conflicting bindings, reassigned functions, methods, async functions, generators, overloads, and parameters with defaults, destructuring or rest syntax. It may decline complex markup when it cannot identify the script boundaries reliably.

## Values and runtime behavior

Use ordinary JSON data. Supported TypeScript parameter annotations include `number`, `boolean`, `string`, `unknown`, `any`, the file's own interfaces and type aliases, object and tuple types, unions of these, and arrays of all of them. Numeric values must be finite and integral values must be within JavaScript's safe range. Signed zero is preserved. A void result becomes `null`. In return values and final arguments the probe tags bigint decimal text so that `42n`, `42` and `"42"` compare differently. If an earlier recording used untagged bigint values, scan again to refresh it.

Capture skips proxies, accessors, sparse arrays, shared object references, cycles and nonstandard prototypes. Reactive framework state often contains proxies. Prefer a function that receives plain input data. The recorder tries up to 64 calls, keeping up to 16 successful observations within 8 MiB. Inputs must fit in 2 MiB of UTF-8 JSON. Objects and arrays are bounded in size and depth.

Captures stay in the local session and can include sensitive values. Replay runs in a disposable copy. At first entry it checks each input, invokes the function, writes the result and final arguments, then exits. The separate whole-workload check covers behavior elsewhere in the renderer. Neither the timed workload nor the delivered patch contains the probe.
