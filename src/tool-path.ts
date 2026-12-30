import { lstatSync } from 'node:fs';
import { isAbsolute, join, parse } from 'node:path';

const found = new Map<string, string>();
/**
 * A variable of this process. Windows ignores the case of names, and so does `process.env` on the main
 * thread, but in a Worker it is a plain copy: there the search path may be there only as `Path`.
 */
export function variable(name: string) {
  const exact = process.env[name];
  if (exact !== undefined || process.platform !== 'win32') return exact;
  const wanted = name.toUpperCase();
  const key = Object.keys(process.env).find((key) => key.toUpperCase() === wanted);
  return key === undefined ? undefined : process.env[key];
}
const system = () => join(variable('SystemRoot') ?? 'C:\\Windows', 'System32');
export const commandPrompt = () => join(system(), 'cmd.exe');

/**
 * Where a tool that Fast Anything itself runs is installed. Windows looks for a program in the current
 * folder before the search path, and that folder is often the project: a `git.exe` or `codex.bat` saved
 * there would run in place of the real one, even for a command that is meant to run nothing.
 * The commands a user measures are not looked up here: they run the way the user wrote them.
 */
export function toolPath(name: string, extensions: readonly string[] = ['.com', '.exe']) {
  if (process.platform !== 'win32') return name;
  const search = variable('PATH') ?? '';
  const key = [name, ...extensions, search].join('\0');
  let path = found.get(key);
  if (path) return path;
  for (const entry of search.split(';')) {
    const folder = entry.replace(/^"|"$/g, '');
    // A relative entry names a folder of whatever project is open.
    if (!isAbsolute(folder)) continue;
    path = extensions
      .map((extension) => join(folder, name + extension))
      .find((candidate) => {
        try {
          // Store aliases such as python.exe are links that cannot be followed with stat.
          return !lstatSync(candidate).isDirectory();
        } catch {
          return false;
        }
      });
    if (path) {
      found.set(key, path);
      return path;
    }
  }
  // Not installed. Name a place that cannot be the project, so starting it fails as before.
  return join(system(), extensions.includes('') ? name : name + '.exe');
}

// Only an explicitly selected custom editor may bypass PATH. A Windows path
// rooted on the current drive (\editor.exe) still depends on the project.
export function customEditorPath(program: string) {
  if (process.platform !== 'win32') return program;
  const native = /\.(?:exe|com)$/i.test(program);
  if (native && isAbsolute(program) && parse(program).root.length > 1) return program;
  if (/[\\/:]/.test(program) || /\.(?:cmd|bat)$/i.test(program))
    throw new Error('Use --agent with a name on PATH or an absolute path to an .exe or .com file.');
  return toolPath(program, native ? [''] : undefined);
}
