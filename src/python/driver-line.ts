import { benchmarkFile, protectedSource } from '../languages.js';
import type { Scan } from '../model.js';

// A Python module can sit below the self-time cutoff. Inspect the full
// profile, but only report a directly invoked benchmark in this checkout.
export function driverLine(scan: Scan, argv = scan.profileArgv) {
  const { interval, profileSeconds: wall } = scan;
  const top = scan.account?.find((row) => row.kind === 'top-level')?.share ?? 0;
  if (
    scan.level !== 'replay' ||
    scan.callReplay ||
    scan.prebuilt ||
    scan.stdoutChecks?.profile !== true ||
    Object.values(scan.stdoutChecks).includes(false) ||
    !interval ||
    !Number.isFinite(interval) ||
    interval <= 0 ||
    !wall ||
    !Number.isFinite(wall) ||
    wall <= 0 ||
    !(top > 0.5 && top <= 1) ||
    !argv ||
    !/(?:^|[\\/])python(?:\d+(?:\.\d+)*)?(?:\.exe)?$/i.test(argv[0] ?? '')
  )
    return;
  const entry = argv.slice(1).find((arg) => !/^-(?:[BEIsSu]|OO?)$/.test(arg));
  const file = entry?.replaceAll('\\', '/').replace(/^\.\//, '');
  if (
    !file ||
    file.length > 240 ||
    !/^(?:\w[\w.-]*\/)*\w[\w.-]*\.py$/.test(file) ||
    !benchmarkFile.test(file.split('/').at(-1)!) ||
    protectedSource(file)
  )
    return;
  const rows = scan.hot.filter((h) => h.symbol.name === '<module>' && h.symbol.file === file);
  const h = rows[0];
  if (rows.length !== 1 || !h?.sampled || !h.charged || !h.lines?.length) return;
  const [line, share] = h.lines[0]!;
  if (
    !Number.isSafeInteger(line) ||
    line < 1 ||
    !(h.charged > wall / 2 && h.charged <= h.total && h.total <= wall) ||
    !(share > 0.5 && share <= 1 && share * wall <= h.total + interval)
  )
    return;
  // Line samples include calls. As with importSites, discount ALL downstream
  // project work before requiring about ten samples. Report only the measured share.
  if (share * wall - (h.total - h.charged) < 10 * interval) return;
  return (
    'Driver ' +
    h.symbol.file +
    ':' +
    line +
    ' accounts for ' +
    (share * 100).toFixed(1) +
    '% of profiled time including calls. It is outside the whole-command edit scope.'
  );
}
