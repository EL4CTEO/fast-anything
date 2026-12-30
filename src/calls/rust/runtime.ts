import type { FunctionSite } from '../native.js';
import type { ProbeMode } from '../types.js';
import { decoder, encoder } from './codec.js';
import { codecs, type Node } from './types.js';

const append = String.raw`
    fn append(line: String, used: &mut usize, limit: usize) -> Option<()> {
        use ::std::io::Write;
        if *used + line.len() > limit { return None }
        let path = ::std::env::var_os("FAST_ANYTHING_OUTPUT")?;
        let mut file = ::std::fs::OpenOptions::new().create(true).append(true).open(path).ok()?;
        file.write_all(line.as_bytes()).ok()?;
        *used += line.len();
        Some(())
    }
`;

const record = String.raw`
    struct Budget { captured: usize, written: usize, rejected: usize }
    static BUDGET: ::std::sync::Mutex<Budget> =
        ::std::sync::Mutex::new(Budget { captured: 0, written: 0, rejected: 0 });

    pub(super) fn capture(args: &[&dyn Put]) -> Option<String> {
        let mut budget = BUDGET.lock().ok()?;
        if budget.captured >= 16 || budget.written >= 8<<20 || budget.rejected >= 16<<20 { return None }
        // A large receiver can exceed MAX_INPUT on every call. Charge the discarded
        // prefix too, reserving the second half of that allowance for small arguments.
        let limit = if budget.rejected < 8<<20 { MAX_INPUT } else { 256 };
        let before = match try_encode(args,true,limit) {
            Ok(text) => text,
            Err(bytes) => {
                budget.rejected += bytes;
                return None;
            }
        };
        budget.captured += 1;
        Some(before)
    }
    pub(super) fn record(before:String, ns:u128, args:&[&dyn Put], value:&dyn Put) -> Option<()> {
        if ns > SAFE as u128 { return None }
        let after = encode(args,false)?;
        let result = encode(value,false)?;
        if before.len()+after.len()+result.len()>8<<20 { return None }
        let line = format!("{{\"args\":{},\"value\":{},\"after\":{},\"ns\":{}}}\n",before,result,after,ns);
        append(line,&mut BUDGET.lock().ok()?.written,8<<20)
    }
`;

const replay = String.raw`
    pub(super) fn start() {
        use ::std::sync::atomic::{AtomicBool, Ordering};
        static STARTED: AtomicBool = AtomicBool::new(false);
        if !STARTED.swap(true,Ordering::SeqCst) {
            ::std::process::exit(if replay().is_some() {0} else {1});
        }
    }

    fn replay() -> Option<()> {
        use ::std::io::{BufRead, BufReader, Read};
        let file = ::std::fs::File::open(::std::env::var_os("FAST_ANYTHING_INPUT")?).ok()?;
        let mut reader = BufReader::new(file.take((16<<20)+1));
        let (mut count, mut input, mut output) = (0,0,0);
        loop {
            let mut line = String::new();
            let size = reader.read_line(&mut line).ok()?;
            if size == 0 { break }
            count += 1;
            input += size;
            if count > 48 || input > 16<<20 || line.trim_end_matches(['\n','\r']).len()>MAX_INPUT {
                return None
            }
            let (value,after) = call(Reader(&line))?;
            let result = format!("{{\"value\":{},\"after\":{}}}\n", value, after);
            append(result,&mut output,32<<20)?;
        }
        (count>0).then_some(())
    }
`;

// Replay uses owned local storage even for borrowed inputs. An owned argument
// moves into the callee, so its caller-visible observation stays unchanged:
// what it was before the call is kept as text and reported as the "after".
function invocation(site: FunctionSite, mode: ProbeMode) {
  const names: string[] = [],
    types: string[] = [],
    pass: string[] = [],
    after: string[] = [];
  const read: string[] = [],
    snapshots: string[] = [];
  const raw = mode === 'record' ? '__fast_anything_v4::Raw' : 'Raw';
  for (const [i, arg] of site.args.entries()) {
    const { type } = arg;
    const receiver = arg.self && mode === 'record';
    const name = receiver ? 'self' : '__fast_anything_v4_a' + i;
    const prefix = type.startsWith('&mut ') ? '&mut ' : type.startsWith('&') ? '&' : '';
    names.push(name);
    types.push(receiver ? prefix + 'self' : name + ':' + type);
    if (i) read.push('r.expect(",")?;');
    read.push(`let ${prefix === '&mut ' ? 'mut ' : ''}${name}: ${arg.local} = Get::get(&mut r)?;`);
    pass.push((mode === 'replay' ? prefix : '') + name);
    if (!prefix && !arg.copy) {
      const saved = '__fast_anything_v4_s' + i;
      snapshots.push(`let ${saved} = ${raw}::of(&${name});`);
      after.push('&' + saved);
    } else after.push('&' + name);
  }
  const before = '&[' + names.map((n) => '&' + n).join(',') + ']';
  const observed = '&[' + after.join(',') + ']';
  const store = snapshots.join('\n');
  const original = (site.owner ? 'Self::' : '') + '__fast_anything_v4_original';
  if (mode === 'record') {
    const result = site.results.length ? '->' + site.results[0] : '';
    return `fn ${site.name.value}(${types.join(',')})${result} {
        let __fast_anything_v4_before = match __fast_anything_v4::capture(${before}) {
            ::std::option::Option::Some(__fast_anything_v4_data) => __fast_anything_v4_data,
            ::std::option::Option::None => return ${original}(${pass.join(',')}),
        };
        ${store}
        let __fast_anything_v4_start = ::std::time::Instant::now();
        let __fast_anything_v4_value = ${original}(${pass.join(',')});
        let _ = __fast_anything_v4::record(__fast_anything_v4_before,__fast_anything_v4_start.elapsed().as_nanos(),${observed},&__fast_anything_v4_value);
        __fast_anything_v4_value
    }
    fn __fast_anything_v4_original`;
  }
  const target = 'super::' + (site.owner ? site.owner + '::' : '') + site.name.value;
  return String.raw`
    fn call(mut r: Reader<'_>) -> Option<(String,String)> {
        r.expect("[")?;
        ${read.join('\n')}
        r.expect("]")?;
        r.expect("")?;
        if !r.0.is_empty() { return None }
        let args: &[&dyn Put] = ${before};
        encode(args,true)?;
        ${store}
        let value = ${target}(${pass.join(',')});
        let after: &[&dyn Put] = ${observed};
        Some((encode(&value,false)?,encode(after,false)?))
    }
`;
}

export function instrumentRust(text: string, site: FunctionSite, mode: ProbeMode): string {
  const code = invocation(site, mode);
  const source =
    mode === 'record'
      ? text.slice(0, site.start) + code + text.slice(site.name.end)
      : text.slice(0, site.body) + '\n__fast_anything_v4::start();\n' + text.slice(site.body);
  const runtime = mode === 'record' ? record : decoder + replay + code;
  const nodes = [...site.args, site.output].flatMap((t) => (t?.node ? [t.node as Node] : []));
  return (
    source +
    '\n#[allow(dead_code, unused_imports)]\nmod __fast_anything_v4 {\n' +
    encoder +
    append +
    runtime +
    codecs(nodes, mode === 'replay') +
    '\n}\n'
  );
}
