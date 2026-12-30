import type { ProbeMode } from '../types.js';

// Keep all declarations inside the target. In particular, do not add a Vue
// setup binding, a new Svelte export or a client-side import of a Node module.
export function componentEntry(
  name: string,
  params: string[],
  types: string[],
  unit: boolean,
  ts: boolean,
  mode: ProbeMode,
) {
  const any = ts ? ': any' : '';
  const record = mode === 'record';
  const invoke = `const __faCallsValue${any} = __faCallsGlobal.Reflect.apply(${name},void 0,__faCallsArgs);`;
  const value = unit
    ? '(__faCallsValue===void 0 ? "null" : __faCallsEncode(__faCallsValue,8388608,true))'
    : '__faCallsEncode(__faCallsValue,8388608,true)';
  const action = record
    ? String.raw`
        __faCallsState.attempts++;
        const __faCallsArgs${any} = [${params.join(', ')}];
        let __faCallsBefore${any};
        try { __faCallsBefore = __faCallsInput(__faCallsArgs); } catch {}
        if (__faCallsBefore !== void 0) {
          const __faCallsStart = __faCallsProcess.hrtime.bigint();
          ${invoke}
          const __faCallsNs = __faCallsProcess.hrtime.bigint() - __faCallsStart;
          try {
            __faCallsAppend('{"args":' + __faCallsBefore + ',"value":' + ${value}
              + ',"after":' + __faCallsEncode(__faCallsArgs,8388608,true) + ',"ns":' + __faCallsNs + '}');
            __faCallsState.records++;
          } catch {}
          return __faCallsValue;
        }`
    : String.raw`
        const __faCallsLines = __faCallsFs.readFileSync(__faCallsProcess.env.FAST_ANYTHING_INPUT, 'utf8').split('\n');
        if (__faCallsLines.at(-1) === '') __faCallsLines.pop();
        if (!__faCallsLines.length || __faCallsLines.length > 48) throw 0;
        for (const __faCallsLine of __faCallsLines) {
          if (__faCallsGlobal.Buffer.byteLength(__faCallsLine)>2097152) throw 0;
          const __faCallsArgs = __faCallsGlobal.JSON.parse(__faCallsLine);
          __faCallsInput(__faCallsArgs);
          ${invoke}
          __faCallsAppend('{"value":' + ${value} + ',"after":' + __faCallsEncode(__faCallsArgs,8388608,true) + '}');
        }
        __faCallsProcess.exit(0);`;

  return String.raw`{
  const __faCallsGlobal = globalThis${ts ? ' as any' : ''};
  const __faCallsProcess = __faCallsGlobal.process;
  const __faCallsPath = __faCallsProcess?.env?.FAST_ANYTHING_OUTPUT;
  if (__faCallsPath && typeof __faCallsProcess.getBuiltinModule === "function") {
    const __faCallsKey = __faCallsGlobal.Symbol.for("fast-anything:calls:" + __faCallsPath);
    const __faCallsState = __faCallsProcess[__faCallsKey] ??= {busy:false,records:0,attempts:0};
    if (!__faCallsState.busy${record ? ' && __faCallsState.records < 16 && __faCallsState.attempts < 64' : ''}) {
      __faCallsState.busy = true;
      try {
        const __faCallsFs = __faCallsProcess.getBuiltinModule('node:fs');
        const __faCallsIsProxy = __faCallsProcess.getBuiltinModule('node:util').types.isProxy;
        const __faCallsAppend = (row${any}) => {
          const size = __faCallsFs.existsSync(__faCallsPath) ? __faCallsFs.statSync(__faCallsPath).size : 0;
          if (size + __faCallsGlobal.Buffer.byteLength(row) + 1 > ${record ? 8388608 : 33554432}) throw 0;
          __faCallsFs.appendFileSync(__faCallsPath, row + '\n', 'utf8');
        };
        ${encoder(any)}
        const __faCallsInput = (args${any}) => {
          const types${any} = ${JSON.stringify(types)};
          if (!__faCallsGlobal.Array.isArray(args) || types.length !== args.length) throw 0;
          const json = __faCallsEncode(args,2097152,false);
          for (let i=0;i<types.length;i++) {
            const type=types[i], value=args[i];
            if (type.endsWith("[]")) {
              const item=type.slice(0,-2);
              if (!__faCallsGlobal.Array.isArray(value)) throw 0;
              if (item!=="json") for (const x of value) if (typeof x!==item) throw 0;
            } else if (type!=="json" && typeof value!==type) throw 0;
          }
          return json;
        };
        ${action}
      } ${record ? 'finally { __faCallsState.busy = false; }' : 'catch { __faCallsProcess.exit(2); }'}
    }
  }
}`;
}

// Traverse data descriptors once. JSON.stringify on the input object itself
// could invoke a getter or toJSON method, collapse holes, or erase signed zero.
// In results and final arguments, one leading NUL marks bigint decimal text.
// Escape any string starting with NUL by doubling it. Inputs stay plain JSON.
function encoder(any: string) {
  return `const __faCallsEncode = (root${any},limit${any},output${any}) => {
          const seen = new __faCallsGlobal.WeakSet();
          const parts${any} = [];
          let bytes = 0;
          const put = (s${any}) => {
            bytes += __faCallsGlobal.Buffer.byteLength(s);
            if (bytes > limit) throw 0;
            parts.push(s);
          };
          const visit = (x${any},depth${any})${any} => {
            if (depth > 13) throw 0;
            if (x===null || typeof x==="boolean" || typeof x==="string") {
              if (typeof x==="string" && x.length>limit) throw 0;
              if (output && typeof x==="string" && x[0]==="\\u0000") x="\\u0000"+x;
              return put(__faCallsGlobal.JSON.stringify(x));
            }
            if (typeof x==="number") {
              if (!__faCallsGlobal.Number.isFinite(x) || (__faCallsGlobal.Number.isInteger(x) && !__faCallsGlobal.Number.isSafeInteger(x))) throw 0;
              return put(__faCallsGlobal.Object.is(x,-0) ? "-0" : __faCallsGlobal.String(x));
            }
            if (output && typeof x==="bigint") return put(__faCallsGlobal.JSON.stringify("\\u0000"+__faCallsGlobal.String(x)));
            if (typeof x!=="object" || __faCallsIsProxy(x) || seen.has(x)) throw 0;
            seen.add(x);
            const array=__faCallsGlobal.Array.isArray(x);
            const object=__faCallsGlobal.Object;
            if (object.getPrototypeOf(x)!==(array ? __faCallsGlobal.Array.prototype : object.prototype)) throw 0;
            if (!output && !object.isExtensible(x)) throw 0;
            if (array && (x.length>300000 || (!output && !object.getOwnPropertyDescriptor(x,"length").writable))) throw 0;
            const keys=__faCallsGlobal.Reflect.ownKeys(x);
            if (array && keys.length!==x.length+1) throw 0;
            const n=array?x.length:keys.length;
            if (n>300000) throw 0;
            put(array?"[":"{");
            for (let i=0;i<n;i++) {
              if (i) put(",");
              const key=array ? __faCallsGlobal.String(i) : keys[i];
              if (typeof key!=="string") throw 0;
              const d=object.getOwnPropertyDescriptor(x,key);
              if (!d || !d.enumerable || !object.hasOwn(d,"value") || (!output && (!d.writable || !d.configurable))) throw 0;
              if (!array) { put(__faCallsGlobal.JSON.stringify(key)); put(":"); }
              visit(d.value,depth+1);
            }
            put(array?"]":"}");
          };
          visit(root,0);
          return parts.join("");
        };`;
}
