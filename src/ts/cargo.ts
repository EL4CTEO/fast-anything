import { posix } from 'node:path';

type Target = { name?: string; path?: string };
type Edition = string | { workspace?: boolean };

export function cargoTargets(listed: Target[] = [], auto?: boolean, edition?: Edition, inherited?: string) {
  // Before Rust 2018 an explicit target disabled discovery for its kind.
  const year = typeof edition === 'string' ? edition : edition?.workspace && inherited;
  const automatic = auto ?? (!listed.length || (!!year && year !== '2015'));
  // An explicit rename consumes the path as well as the new name.
  const paths = new Set(
    listed.flatMap((item) => (item.path ? [posix.normalize(item.path.replaceAll('\\', '/'))] : [])),
  );
  return { automatic, available: (path: string) => !paths.has(path) };
}

export const cargoPattern = (path: string) =>
  posix.normalize(path.replaceAll('\\', '/')).replace(/\/$/, '');

// Cargo expands members, but exclude entries name literal directory trees.
// An explicitly named member takes precedence even below an excluded parent.
export function cargoExcludes(members: string[], exclude: string[]) {
  const explicit = new Set(members);
  return (dir: string) =>
    !explicit.has(dir) &&
    exclude.some((path) => path === '.' || dir === path || dir.startsWith(path + '/'));
}
