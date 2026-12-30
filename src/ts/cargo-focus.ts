import { readFileSync, statSync } from 'node:fs';
import { createRequire } from 'node:module';
import { dirname, isAbsolute, matchesGlob, posix } from 'node:path';
import type { Scan } from '../model.js';
import { safe } from '../workspace.js';
import { cargoExcludes, cargoPattern, cargoTargets } from './cargo.js';
import { cargoBuild } from './built.js';

const load = createRequire(import.meta.url);
type Target = { name?: string; path?: string };
type Manifest = {
  package?: {
    name: string;
    version?: string | { workspace?: boolean };
    edition?: string | { workspace?: boolean };
    autobins?: boolean;
    autoexamples?: boolean;
    'default-run'?: string;
  };
  bin?: Target[];
  example?: Target[];
  workspace?: { members?: string[]; exclude?: string[]; package?: { version?: string; edition?: string } };
};

const slash = (path: string) => path.replaceAll('\\', '/');

// Prefer the program the worker actually ran. A command left whole can still
// identify a target, but only Cargo's own options (before --) count.
function requested(base: string, argv: string[], selector?: Scan['cargoTarget']) {
  // An absolute prebuilt program can belong to another checkout.
  if (argv[0] && isAbsolute(argv[0]) && slash(argv[0]).includes('/target/')) return null;
  const built = cargoBuild(base, argv);
  if (built)
    return {
      example: built.at(-2) === '--example',
      name: built.at(-1),
      pkg: selector?.package,
      manifest: selector?.manifest,
    };
  if (!/^cargo(?:\.exe)?$/i.test(posix.basename(slash(argv[0] ?? '')))) return;
  let run = false;
  const options = new Map<string, string>();
  for (let i = 1; i < argv.length; i++) {
    const arg = argv[i]!;
    if (arg === '--') break;
    if (!run && arg.startsWith('+')) continue;
    if (!arg.startsWith('-') || arg === '-') {
      // Cargo also accepts trailing program arguments without a separator.
      if (run) break;
      if (arg !== 'run' && arg !== 'r') return;
      run = true;
      continue;
    }
    const key = /^-[mp]/.test(arg) ? arg.slice(0, 2) : arg.split('=', 1)[0]!;
    if (
      !/^(?:--(?:bin|example|package|manifest-path|profile|target|target-dir|features|jobs|color|config|message-format)|-[mpjFZ])$/.test(
        key,
      )
    )
      continue;
    const value = arg === key ? argv[++i] : arg.slice(key.length).replace(/^=/, '');
    if (!value || value === '--') return null;
    options.set(key, value);
  }
  if (!run) return;
  const example = options.get('--example');
  if (example && options.has('--bin')) return null;
  return {
    example: example !== undefined,
    name: example ?? options.get('--bin'),
    pkg: options.get('-p') ?? options.get('--package'),
    manifest: options.get('-m') ?? options.get('--manifest-path'),
  };
}

// Only an unsplit cargo run without a target needs to enumerate binaries.
// Index them once, even in a workspace with many packages.
function implicitBins(paths: string[]) {
  const bins = new Map<string, string[]>();
  for (const path of paths) {
    const match = /^(.*\/)?src\/bin\/([^/]+)(?:\.rs|\/main\.rs)$/.exec(path);
    if (!match) continue;
    const file = (match[1] ?? '') + 'Cargo.toml';
    const names = bins.get(file) ?? [];
    names.push(match[2]!);
    bins.set(file, names);
  }
  return bins;
}

/**
 * undefined means this isn't a Cargo program. An empty list means the
 * program cannot be resolved uniquely, so don't rank unrelated files by loops.
 * Resolve only tracked paths and never run Cargo to suggest an entry point.
 */
export function cargoFocus(
  base: string,
  argv: string[],
  paths: string[],
  selector?: Scan['cargoTarget'],
): string[] | undefined {
  try {
    // cargoBuild checks for Cargo.toml next to the package, which can be
    // below a project root without a Cargo.toml of its own.
    const manifest = selector?.manifest && posix.normalize(slash(selector.manifest));
    if (manifest && !paths.includes(manifest)) return [];
    const run = requested(manifest ? dirname(safe(base, manifest)) : base, argv, selector);
    if (run === null) return [];
    if (!run) return;
    const tracked = new Set(paths);
    const top = posix.normalize(slash(run.manifest ?? 'Cargo.toml'));
    if (!tracked.has(top)) return [];
    let budget = 4_000_000;
    function read(file: string) {
      const path = safe(base, file);
      budget -= statSync(path).size;
      if (budget < 0) throw new Error('Cargo manifests exceed the source suggestion budget');
      return (load('smol-toml') as typeof import('smol-toml')).parse(
        readFileSync(path, 'utf8'),
      ) as Manifest;
    }
    const root = read(top);
    const manifests = [top];
    if (root.workspace?.members) {
      const members = root.workspace.members.map(cargoPattern);
      const excluded = cargoExcludes(members, (root.workspace.exclude ?? []).map(cargoPattern));
      for (const file of paths) {
        if (file === top || !file.endsWith('/Cargo.toml')) continue;
        const dir = posix.relative(posix.dirname(top), posix.dirname(file));
        if (!excluded(dir) && members.some((glob) => matchesGlob(dir, glob))) manifests.push(file);
      }
    }
    const found: string[] = [];
    let implicit: ReturnType<typeof implicitBins> | undefined;
    for (const file of manifests) {
      const manifest = file === top ? root : read(file);
      const pkg = manifest.package;
      if (!pkg) continue;
      if (run.pkg && run.pkg !== pkg.name) {
        const version =
          typeof pkg.version === 'string'
            ? pkg.version
            : pkg.version?.workspace && root.workspace?.package?.version;
        if (!version || run.pkg !== pkg.name + '@' + version) continue;
      }
      const name = run.name ?? pkg['default-run'];
      const dir = posix.dirname(file);
      const listed = (run.example ? manifest.example : manifest.bin) ?? [];
      const { automatic, available } = cargoTargets(
        listed,
        run.example ? pkg.autoexamples : pkg.autobins,
        pkg.edition,
        root.workspace?.package?.edition,
      );
      const folder = run.example ? 'examples' : 'src/bin';
      const names = new Set<string>();
      if (name) names.add(name);
      else {
        for (const item of listed) if (item.name) names.add(item.name);
        if (automatic) {
          names.add(pkg.name);
          implicit ??= implicitBins(paths);
          for (const bin of implicit.get(file) ?? []) names.add(bin);
        }
      }
      for (const target of names) {
        if (/[/\\]/.test(target)) return [];
        const declared = listed.filter((item) => item.name === target);
        if (declared.length > 1) return [];
        const path = declared[0]?.path;
        if (path !== undefined) {
          if (posix.isAbsolute(slash(path))) return [];
          found.push(posix.join(dir, slash(path)));
        } else if (declared.length || automatic) {
          const options = [folder + '/' + target + '.rs', folder + '/' + target + '/main.rs'];
          if (!run.example && target === pkg.name) options.push('src/main.rs');
          for (const option of options) {
            if (!available(option)) continue;
            const source = posix.join(dir, option);
            if (tracked.has(source)) found.push(source);
          }
        }
        if (found.length > 1) return [];
      }
    }
    if (found.length !== 1 || !tracked.has(found[0]!)) return [];
    if (!statSync(safe(base, found[0]!)).isFile()) return [];
    return found;
  } catch {
    // A missing, malformed or linked manifest cannot establish a source.
    return [];
  }
}
