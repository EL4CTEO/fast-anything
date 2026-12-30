import { toolPath } from './tool-path.js';
import { spawnSync } from 'node:child_process';
import { existsSync, statSync } from 'node:fs';
import { isAbsolute, join, relative, resolve } from 'node:path';

const installed = /(?:^|\/)(?:node_modules|site-packages|\.?venv|\.tox)\//;

/** The path of `name` from `dir` with forward slashes, or nothing when it is not a path inside it. */
function within(dir: string, name: string) {
  const path = relative(dir, resolve(dir, name));
  return path && !isAbsolute(path) && !/^\.\.(?:[\\/]|$)/.test(path)
    ? path.replaceAll('\\', '/')
    : undefined;
}
function git(root: string, args: string[]) {
  const done = spawnSync(
    toolPath('git'),
    ['-c', 'core.fsmonitor=false', '-c', 'core.quotePath=false', ...args],
    {
      cwd: root,
      encoding: 'utf8',
      windowsHide: true,
      timeout: 10000,
      maxBuffer: 8 * 1024 * 1024,
    },
  );
  return done.status === 0 ? done.stdout : '';
}

/** The paths a message may name: every quoted text, and what follows the folder of the private copy. */
function* named(message: string, base: string) {
  for (const [, name] of message.matchAll(/["'`]([^"'`\r\n]{1,400})["'`]/g)) yield name!;
  const plain = message.replaceAll('\\\\', '\\').replaceAll('\\', '/');
  const folder = base.replaceAll('\\', '/') + '/';
  for (let at = plain.indexOf(folder); at >= 0; at = plain.indexOf(folder, at + 1)) {
    const rest = /^[^\s"'`:]{1,400}/.exec(plain.slice(at + folder.length))?.[0];
    if (rest) yield folder + rest.replace(/[.,;)]+$/, '');
  }
}

/** Whether a path of the project lies in another repository inside it, which no private copy holds. */
function otherRepository(root: string, path: string) {
  const parts = path.split('/').slice(0, -1);
  return parts.some((_, i) => existsSync(join(root, ...parts.slice(0, i + 1), '.git')));
}

/** A missing executable is different from a missing dependency. Only diagnose
 * a relative program we can actually locate in the project and explain. */
export function diagnoseExcludedProgram(
  root: string,
  base: string,
  message: string,
  hasBuild: boolean,
  workload?: string,
) {
  const raw = /^cannot find the program +([^\r\n]+)$/i
    .exec(message.trim())?.[1]
    ?.trim()
    .replace(/^(['"`])(.+)\1$/, '$2');
  if (!raw || isAbsolute(raw) || !/[\\/]/.test(raw)) return;
  const rel = raw.replaceAll('\\', '/').replace(/^\.\//, '');
  if (rel.startsWith(':') || rel.split('/').some((part) => !part || part === '..' || part === '.')) return;
  if (installed.test(rel) || otherRepository(root, rel)) return;
  const names = process.platform === 'win32' && !/\.\w+$/.test(rel) ? [rel + '.exe', rel] : [rel];
  if (names.some((name) => existsSync(join(base, name)))) return;
  const file = names.find((name) => statSync(join(root, name), { throwIfNoEntry: false })?.isFile());
  if (!file) return;

  const match = /^([^\t\r\n]+?):(\d+):([^\t\r\n]+)\t/.exec(git(root, ['check-ignore', '-v', '--', file]));
  let reason: string;
  if (match) {
    const [, source, line, pattern] = match;
    if (pattern!.startsWith('!')) return;
    // Keep global Git excludes and absolute paths out of the diagnostic.
    reason =
      !isAbsolute(source!) && /(?:^|\/)\.gitignore$/.test(source!)
        ? 'excluded by .gitignore (' + source + ':' + line + ':' + pattern + ')'
        : 'excluded by Git ignore rules';
  } else if (file.split('/').slice(0, -1).includes('target') && !git(root, ['ls-files', '--', file])) {
    reason = 'excluded from isolated snapshots';
  } else return;
  const detail = file + ' exists in your project and was ' + reason + '. ';
  // The missing program can be the builder itself. Do not say it ran.
  if (hasBuild && workload && raw !== workload)
    return detail + 'Check that the tools needed by [checks].build are available in the private copy.';
  return (
    detail +
    (hasBuild
      ? 'It is still missing from the private copy after running [checks].build.'
      : 'Set [checks].build in fast.toml to create it in the private copy.')
  );
}

/**
 * The file a command failed to find, when the project has it and the private copy does not because Git
 * ignores it or it belongs to a submodule. A generated file is often like that: the command works in the project and not in the copy,
 * and the message of the program then reads as if a dependency were missing.
 */
export function ignoredFile(message: string, root: string, base: string) {
  const file = missingFile(message, root, base);
  return file && { file, submodule: otherRepository(root, file) };
}
function missingFile(message: string, root: string, base: string) {
  const missing = (path: string) =>
    !installed.test(path) && existsSync(join(root, path)) && !existsSync(join(base, path));
  if (/ENOENT|No such file|cannot find|not found|FileNotFound|os error 2/i.test(message))
    for (const name of named(message.slice(-8000), base)) {
      const plain = name.replaceAll('\\\\', '\\');
      const path = (isAbsolute(plain) ? within(base, plain) : undefined) ?? within(root, plain);
      if (path && missing(path) && (otherRepository(root, path) || git(root, ['check-ignore', '--', path])))
        return path;
    }
  const module = /No module named '([\w.]{1,200})'/.exec(message)?.[1]?.replaceAll('.', '/');
  if (!module) return;
  const files = [module + '.py', module + '/__init__.py'];
  const listed = git(root, [
    'ls-files',
    '--others',
    '--ignored',
    '--exclude-standard',
    '-z',
    '--',
    ...files.flatMap((file) => [file, ':(glob)**/' + file]),
  ]);
  return listed.split('\0').find((path) => path && missing(path));
}
