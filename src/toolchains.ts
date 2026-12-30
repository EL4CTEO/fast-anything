import { accessSync, constants, lstatSync, statSync } from 'node:fs';
import { delimiter, isAbsolute, join } from 'node:path';
import { probeCompiler } from './system.js';
import { variable } from './tool-path.js';

// Only these built-in compilers have a version check. Project-defined tool
// names are looked up for availability but never run by the planner.
const compilers = new Set([
  'clang++',
  'g++',
  'rustc',
  'zig',
  'go',
  'clang',
  'gfortran',
  'swiftc',
  'nvcc',
  'dotnet',
  'javac',
  'kotlinc',
  'wat2wasm',
]);

function extensions() {
  if (process.platform !== 'win32') return [''];
  const types = ['.com', '.exe', '.bat', '.cmd'];
  const order = (variable('PATHEXT') ?? '')
    .toLowerCase()
    .split(';')
    .filter((ext) => types.includes(ext));
  return [...new Set([...order, ...types, ''])];
}

export function executableLookup(installed?: Record<string, string | null>, verify = false) {
  if (installed) return (name: string) => Object.hasOwn(installed, name) && !!installed[name];
  const cache = new Map<string, boolean>();
  const paths = (variable('PATH') ?? '')
    .split(delimiter)
    .map((dir) => dir.replace(/^"|"$/g, ''))
    .filter(isAbsolute);
  const suffix = extensions();
  function locate(name: string) {
    for (const dir of paths)
      for (const ext of suffix) {
        const file = join(dir, name + ext);
        try {
          if (!statSync(file, { throwIfNoEntry: false })?.isFile()) continue;
          accessSync(file, constants.X_OK);
          return file;
        } catch {
          // A Windows Store alias may only be visible to lstat.
          if (process.platform === 'win32') {
            try {
              if (lstatSync(file).isSymbolicLink()) return file;
            } catch {}
          }
        }
      }
  }
  return (name: string) => {
    if (!cache.has(name)) {
      const file = locate(name);
      cache.set(
        name,
        !!file && (!verify || !compilers.has(name) || probeCompiler(name, file, paths.join(delimiter))),
      );
    }
    return cache.get(name) ?? false;
  };
}
