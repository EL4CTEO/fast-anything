import { closeSync, existsSync, openSync, readSync, realpathSync, statSync } from 'node:fs';
import { basename, isAbsolute, join, relative, resolve, sep } from 'node:path';
import { configuredBuild, directCommand, emittedEntry, type Execution } from './project.js';

const parts = (program: string) =>
  program
    .replaceAll('\\', '/')
    .split('/')
    .filter((part) => part && part !== '.');

/**
 * The cargo command that writes `target/release/app`. `target/` never enters a private copy, so the
 * copy has to build the program, and a trial needs the build in any case.
 */
export function cargoBuild(root: string, argv: string[]): string[] | undefined {
  const program = argv[0];
  if (!program || isAbsolute(program) || !existsSync(join(root, 'Cargo.toml'))) return;
  const [folder, ...rest] = parts(program);
  if (folder !== 'target' || rest.includes('..')) return;
  // Match the path the workload starts even with a shared target-dir in Cargo
  // config or CARGO_TARGET_DIR. Each trial must run its own build.
  const build = ['cargo', 'build', '--target-dir=target'];
  // target/<triple>/<profile>/...
  if (rest.length > 2 && !(rest.length === 3 && rest[1] === 'examples') && rest[0]!.split('-').length > 2)
    build.push('--target', rest.shift()!);
  const profile = rest.shift();
  if (profile === 'release') build.push('--release');
  else if (profile !== 'debug') build.push('--profile', profile ?? '');
  const kind = rest.length === 2 && rest[0] === 'examples' ? '--example' : '--bin';
  if (kind === '--example') rest.shift();
  if (!profile || rest.length !== 1) return;
  return [...build, kind, rest[0]!.replace(/\.exe$/i, '')];
}

const projectPath = (root: string, path: string) => {
  const local = relative(root, path);
  return local && !isAbsolute(local) && local !== '..' && !local.startsWith('..' + sep) ? local : undefined;
};

const programFile = (path: string) =>
  (process.platform === 'win32' && !/\.\w+$/.test(path) ? [path, path + '.exe'] : [path]).find((name) =>
    statSync(name, { throwIfNoEntry: false })?.isFile(),
  );

function nativeBinary(path: string) {
  const bytes = Buffer.alloc(4);
  try {
    const fd = openSync(path, 'r');
    try {
      if (readSync(fd, bytes, 0, bytes.length, 0) !== bytes.length) return false;
    } finally {
      closeSync(fd);
    }
  } catch {
    return false;
  }
  return (
    bytes.subarray(0, 2).equals(Buffer.from('MZ')) ||
    bytes.readUInt32BE() === 0x7f454c46 ||
    [0xfeedface, 0xfeedfacf, 0xcefaedfe, 0xcffaedfe, 0xcafebabe, 0xcafebabf].includes(bytes.readUInt32BE())
  );
}

/** Mark build outputs that cannot pick up edits in a private checkout. */
export function useBuilt(root: string, base: string, selected: Execution, workload?: string) {
  const command = directCommand(base, selected, workload);
  const [runner, entry] = command?.argv ?? [];
  if (!runner) return;
  const js =
    !!entry && /^(?:node|nodejs)(?:\.exe)?$/i.test(basename(runner)) && /\.[cm]?jsx?$/i.test(entry);
  const program = js ? entry : runner;
  // Node's entry is a file. A bare executable name is looked up on PATH.
  if (!js && !/[\\/]/.test(program)) return;
  const local = projectPath(root, resolve(root, command?.cwd ?? '.', program));
  if (!local) return;
  const own = programFile(join(root, local));
  const path = parts(local).join('/');
  if (isAbsolute(program)) {
    // An absolute path in the project always executes the original, even with a build in the snapshot.
    if (own || cargoBuild(root, [local])) selected.prebuilt = path;
    return;
  }
  const copied = programFile(join(base, local));
  if (copied && !projectPath(base, realpathSync(copied))) {
    selected.prebuilt = path;
    return;
  }
  // Files already in the snapshot are restored between runs. A build may replace the file,
  // only for run hygiene to restore the previous build. Use a generated output outside the snapshot.
  const emitted = js && emittedEntry(base, local, selected.config);
  if (copied && (emitted || (!js && nativeBinary(copied)))) {
    selected.prebuilt = path;
    return;
  }
  if (selected.build?.length || configuredBuild(base)) return;
  if (!copied && own && (emitted || !js)) selected.prebuilt = path;
  // Where no build was configured, an existing local executable can still provide a diagnostic scan.
  // Keep the full named workload (including its cwd and output checks) under the worker's control.
  if (!js && !copied && own && selected.argv && !selected.script)
    selected.argv = [own, ...selected.argv.slice(1)];
}
