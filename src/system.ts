import { commandPrompt, customEditorPath, toolPath } from './tool-path.js';
import { execFile, spawn, spawnSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';
import { chmodSync, existsSync, readFileSync, mkdirSync, renameSync, writeFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import { dirname, isAbsolute, join } from 'node:path';
import { createHash, randomBytes } from 'node:crypto';
import { createInterface } from 'node:readline';
import { stopTree } from './process-tree.js';
import type { Progress } from './model.js';
const exe = (stem: string) => stem + (process.platform === 'win32' ? '.exe' : '');
export const platformPackage = '@el4cteo/fast-anything-' + process.platform + '-' + process.arch;
// A source checkout builds the worker into bin/. An installed release takes it from the
// package for this platform, which npm selects as an optional dependency.
function locate() {
  const local = fileURLToPath(new URL('../bin/' + exe('fa-worker'), import.meta.url));
  if (existsSync(local)) return local;
  try {
    return createRequire(import.meta.url).resolve(platformPackage + '/bin/' + exe('fa-worker'));
  } catch {
    return local;
  }
}
export const bin = locate();
let executable = process.platform === 'win32';
// Some archives lose the execute bit. Restore it once for the worker and its profiler.
export function readyWorker() {
  if (executable) return;
  executable = true;
  for (const stem of ['fa-worker', 'fa-profiler']) {
    try {
      chmodSync(join(dirname(bin), stem), 0o755);
    } catch {
      // A read-only installation reports EACCES from spawn instead.
    }
  }
}
export const hash = (data: string | Buffer) => createHash('sha256').update(data).digest('hex');
export const nonce = () => randomBytes(5).toString('hex');
export function atomic(path: string, data: string | Buffer, mode = 0o600) {
  mkdirSync(dirname(path), { recursive: true, mode: 0o700 });
  const tmp = path + '.' + nonce() + '.tmp';
  writeFileSync(tmp, data, { mode, flag: 'wx' });
  renameSync(tmp, path);
}
export const read = <T>(path: string): T => JSON.parse(readFileSync(path, 'utf8'));
export const clean = (str: string) =>
  str.replace(/[\x00-\x08\x0b-\x1f\x7f-\x9f\u202a-\u202e\u2066-\u2069]/g, '');
export const errorText = (e: unknown) => clean(e instanceof Error ? e.message : String(e));
function versionFlag(name: string) {
  if (name === 'go' || name === 'zig') return 'version';
  if (name === 'lua') return '-v';
  return name === 'kotlinc' ? '-version' : '--version';
}

// An explicit port plan checks the exact compiler found on the filtered search path.
// As with doctor, run outside the project so its settings cannot select an SDK.
export function probeCompiler(name: string, file: string, search: string) {
  if (!isAbsolute(file)) return false;
  const windows = process.platform === 'win32';
  const shim = windows && /\.(cmd|bat)$/i.test(file);
  if (shim && /[%"\r\n\0]/.test(file)) return false;
  const env = { ...process.env };
  if (windows) {
    // A Worker can inherit Path instead of PATH. Do not pass both spellings.
    for (const key of Object.keys(env)) if (key.toUpperCase() === 'PATH') delete env[key];
    env.NoDefaultCurrentDirectoryInExePath = '1';
  }
  env.PATH = search;
  const flag = versionFlag(name);
  const args = shim ? ['/d', '/v:off', '/s', '/c', '""' + file + '" ' + flag + '"'] : [flag];
  const result = spawnSync(shim ? commandPrompt() : file, args, {
    cwd: dirname(process.execPath),
    env,
    timeout: 4500,
    windowsHide: true,
    windowsVerbatimArguments: shim,
    stdio: 'ignore',
  });
  return !result.error && result.status === 0;
}

// Ask every program for its version at once: one after the other they take about a second.
export async function tools(signal?: AbortSignal) {
  // Not the project: a tool reads the settings of the folder it starts in, and those can name code to
  // run. `dotnet --version` runs the SDK that a global.json there points at.
  const cwd = dirname(process.execPath);
  const names = [
    'git',
    'python',
    'python3',
    'rustc',
    'cargo',
    'clang++',
    'g++',
    'zig',
    'go',
    'ruby',
    'java',
    'javac',
    'jfr',
    'dart',
    'blood',
    'swiftc',
    ...(process.platform === 'win32' ? [] : ['bash', 'scala', 'scalac']),
    'php',
    'pwsh',
    'swift',
    'dotnet',
    'Rscript',
    'nvcc',
    'clang',
    'lua',
    'julia',
    'deno',
    'bun',
  ];
  const rows = await Promise.all(
    names.map(
      (name) =>
        new Promise<[string, string | null]>((resolve) => {
          const flag = versionFlag(name);
          const options = { cwd, encoding: 'utf8', timeout: 4500, windowsHide: true, signal } as const;
          execFile(toolPath(name), [flag], options, (error, stdout, stderr) => {
            const lines = clean(stdout || stderr || '')
              .split(/\r?\n/)
              .map((line) => line.trim())
              .filter(Boolean);
            const release =
              name === 'nvcc'
                ? lines.find((line) => /Cuda compilation tools, release/i.test(line))
                : undefined;
            resolve([name, error ? null : (release ?? lines[0] ?? null)]);
          });
        }),
    ),
  );
  signal?.throwIfAborted();
  return Object.fromEntries([['node', process.version], ...rows]) as Record<string, string | null>;
}
export function worker<T>(request: object, onProgress: Progress, signal?: AbortSignal): Promise<T> {
  signal?.throwIfAborted();
  if (!existsSync(bin))
    throw new Error(
      'Missing native worker for ' +
        process.platform +
        '-' +
        process.arch +
        '. Reinstall without --omit=optional so npm adds ' +
        platformPackage +
        ', or run npm run build in a source checkout.',
    );
  readyWorker();
  return new Promise((resolve, reject) => {
    const env = { ...process.env };
    // A parent node:test process sets a private output protocol. Project
    // tests are independent runs and need their own readable summary.
    for (const key of Object.keys(env)) if (/^NODE_TEST_CONTEXT$/i.test(key)) delete env[key];
    // A Git hook can set these to paths in the user's original working tree.
    // Commands in a private copy should always resolve their own repository.
    for (const name of Object.keys(env))
      if (
        /^GIT_(DIR|WORK_TREE|COMMON_DIR|INDEX_FILE|PREFIX|OBJECT_DIRECTORY|ALTERNATE_OBJECT_DIRECTORIES|CONFIG.*|QUARANTINE_PATH)$/i.test(
          name,
        )
      )
        delete env[name];
    if ('state' in request && typeof request.state === 'string') {
      // npm rotates timestamped debug logs even on successful runs. Keep the
      // global log directory untouched and compare real application writes.
      const logs = join(request.state, 'npm-logs');
      mkdirSync(logs, { recursive: true });
      for (const k of Object.keys(env))
        if (/^npm_config_(logs_dir|logs_max|update_notifier)$/i.test(k)) delete env[k];
      Object.assign(env, {
        npm_config_logs_dir: logs,
        npm_config_logs_max: '0',
        npm_config_update_notifier: 'false',
      });
    }
    const child = spawn(bin, ['--supervised'], { windowsHide: true, stdio: 'pipe', env });
    const cancel = () => {
      if (!child.stdin.destroyed) child.stdin.end();
    };
    signal?.addEventListener('abort', cancel, { once: true });
    let data = '',
      tail = '';
    const lines = createInterface({ input: child.stderr });
    lines.on('line', (line) => {
      try {
        onProgress(clean(JSON.parse(line).step));
      } catch {
        tail = (tail + '\n' + line).slice(-1800);
      }
    });
    child.stdout.setEncoding('utf8').on('data', (chunk) => {
      data += chunk;
    });
    child.on('error', reject);
    child.stdin.on('error', () => {});
    child.on('close', (code) => {
      signal?.removeEventListener('abort', cancel);
      if (signal?.aborted) return reject(new Error('Operation cancelled.'));
      try {
        const response = JSON.parse(data);
        if (code !== 0 || response.error) reject(new Error(response.error ?? tail));
        else resolve(response as T);
      } catch {
        reject(new Error('Worker exited (' + code + '). ' + tail));
      }
    });
    child.stdin.write(JSON.stringify(request) + '\n');
  });
}
export function launchEditor(
  program: string,
  cwd: string,
  brief: string,
  logs: string,
  advice = false,
  signal?: AbortSignal,
): Promise<string> {
  signal?.throwIfAborted();
  // External editor selected explicitly by the CLI user. No shell for arbitrary input.
  const [exe, ...args] =
    program === 'codex'
      ? ['codex', 'exec', '--sandbox', advice ? 'read-only' : 'workspace-write', '-']
      : program === 'claude'
        ? ['claude', '-p', '--allowedTools', advice ? 'Read,Glob,Grep' : 'Read,Edit,Write,Glob,Grep']
        : [program];
  const shim = process.platform === 'win32' && ['codex', 'claude'].includes(program);
  const installed = shim ? toolPath(exe!, ['.com', '.exe', '.bat', '.cmd']) : customEditorPath(exe!);
  return new Promise((resolve, reject) => {
    // The arguments are the fixed ones above, so one quoted command line holds them.
    const line = shim ? ['/d', '/s', '/c', '""' + installed + '" ' + args.join(' ') + '"'] : args;
    const child = spawn(shim ? commandPrompt() : installed, line, {
      cwd,
      windowsVerbatimArguments: shim,
      // A batch shim names node and others: those are not to come from the edited copy either.
      env: shim ? { ...process.env, NoDefaultCurrentDirectoryInExePath: '1' } : process.env,
      windowsHide: true,
      stdio: 'pipe',
      detached: process.platform !== 'win32',
    });
    const closed = new Promise<void>((done) => child.once('close', () => done()));
    // The program may be a shell shim. Cancelling just the shim leaves a
    // live editor modifying the checkout after the session lock is released.
    let stopping: Promise<void> | undefined;
    const stop = () => {
      stopping ??= stopTree(child, closed, process.platform !== 'win32').catch(reject);
    };
    signal?.addEventListener('abort', stop, { once: true });
    const timer = setTimeout(stop, 900000);
    timer.unref();
    let log = '',
      output = '';
    child.stdout.setEncoding('utf8').on('data', (d) => {
      output = (output + d).slice(-20000);
    });
    for (const s of [child.stdout, child.stderr])
      s.on('data', (d) => {
        log = (log + d).slice(-250000);
      });
    child.on('error', reject);
    child.stdin.on('error', () => {});
    child.on('close', (code) => {
      clearTimeout(timer);
      signal?.removeEventListener('abort', stop);
      try {
        atomic(join(logs, 'editor.log'), log);
      } catch (error) {
        reject(error);
        return;
      }
      if (signal?.aborted) return reject(new Error('Operation cancelled.'));
      if (stopping) return reject(new Error('Editor timed out.'));
      if (code === 0) resolve(output);
      else reject(new Error('Editor failed (' + code + '). See ' + join(logs, 'editor.log')));
    });
    child.stdin.end(brief);
  });
}
