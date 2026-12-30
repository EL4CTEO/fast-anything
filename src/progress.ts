import {
  interactive,
  width,
  plain,
  clip,
  columns,
  bar,
  coral,
  mint,
  muted,
  ivory,
  bold,
} from './terminal.js';
import type { Command, Options } from './model.js';

const jobs: Partial<Record<Command, string>> = {
  check: 'Check the project',
  scan: 'Profile the workload',
  scale: 'Measure growth with input size',
  verify: 'Verify a change',
  go: 'Test optimizations',
  size: 'Inspect build size',
  optimize: 'Optimize the workload',
  guard: 'Compare revisions',
  investigate: 'Find a regression',
  leaks: 'Check memory growth',
  service: 'Measure the service',
  resources: 'Measure resource use',
  noise: 'Measure run-to-run noise',
  prepare: 'Prepare a copy',
  doctor: 'Check installed tools',
  apply: 'Apply a patch',
  undo: 'Restore the original files',
};
const objectives = {
  memory: 'Reduce peak memory',
  cpu: 'Reduce CPU time',
  gpu: 'Reduce GPU time',
  vram: 'Reduce video memory',
  speed: 'Make it faster',
  balanced: 'Balance time and memory',
  size: 'Find lossless savings',
  cost: 'Check delivery costs',
};
export function activity(command: Command, o: Options) {
  const label =
    o.goal && ['optimize', 'go', 'verify'].includes(command) ? objectives[o.goal] : jobs[command];
  return {
    label,
    budget:
      command === 'optimize' && o.goal !== 'size' && o.goal !== 'cost' ? (o.budget ?? 300) : undefined,
  };
}

type Phase =
  | 'Snapshot'
  | 'Build'
  | 'Map'
  | 'Profile'
  | 'Analyze'
  | 'Edit'
  | 'Check'
  | 'Replay'
  | 'Benchmark'
  | 'Result';
function phase(message: string): Phase | undefined {
  if (
    /^(Snapshotting|Reading project|Saving the working|Creating the isolated|Package script)/i.test(message)
  )
    return 'Snapshot';
  if (/^Building the (baseline|workload)/.test(message)) return 'Build';
  if (
    /^(Checking (?:retained|process) memory|Establishing reference|Warming up the local service)/.test(
      message,
    )
  )
    return 'Check';
  if (/^(mapping |connecting imports)/i.test(message)) return 'Map';
  if (/^(measuring |clean run |warm-up run|run under the probe|counting the calls)/i.test(message))
    return 'Profile';
  if (/^(analyzing |resolving generated|checking measured|reviewing the measured)/i.test(message))
    return 'Analyze';
  if (/^(preparing |editor )/i.test(message)) return 'Edit';
  if (
    /^(checking patch|creating the verification|creating the reference|baseline checks|candidate checks|comparing observed|establishing clean|whole-workload comparison)/i.test(
      message,
    )
  )
    return 'Check';
  if (
    /^(replaying |checking generated|checking sensitivity|generated cases|[0-9]+ recorded)/i.test(message)
  )
    return 'Replay';
  if (/^(benchmark |measuring resources|resource run)/i.test(message)) return 'Benchmark';
  if (/^a\d+ · (keep|rejected|inconclusive)/.test(message)) return 'Result';
}
const elapsed = (ms: number) =>
  ms < 60000
    ? (ms / 1000).toFixed(1) + 's'
    : Math.floor(ms / 60000) + 'm ' + String(Math.floor(ms / 1000) % 60).padStart(2, '0') + 's';

export class LiveProgress {
  private stage?: Phase;
  private history: Phase[] = [];
  private message = 'Starting';
  private since: number;
  constructor(
    private readonly started = Date.now(),
    private readonly job?: ReturnType<typeof activity>,
  ) {
    this.since = started;
  }
  update(text: string, now = Date.now()) {
    // The worker's own name for a command typed after --.
    this.message =
      plain(text)
        .trim()
        .replace(/\badhoc\b/, 'the command') || 'Working';
    const current = phase(this.message.replace(/^[a-f0-9]{7,12} · /, ''));
    if (current && current !== this.stage) {
      if (this.stage) this.history.push(this.stage);
      if (this.history.length > 5) this.history.shift();
      this.stage = current;
      this.since = now;
    }
  }
  lines(w: number, now = Date.now(), tick = 0) {
    const spin = '⠋⠙⠹⠸⠼⠴⠦⠧⠇⠏'[tick % 10]!;
    const total = elapsed(Math.max(0, now - this.started));
    const label = this.stage ?? 'Working';
    const match = this.message.match(/(\d{1,6}) (?:\/|of) (\d{1,6})/);
    const counter =
      match && Number(match[2]) > 1 && Number(match[1]) <= Number(match[2]) ? match : undefined;
    if (w < 50) {
      const short = counter ? label + '  ' + counter[1] + ' / ' + counter[2] : this.message;
      return ['  ' + coral(spin) + ' ' + clip(short, w - total.length - 7) + '  ' + muted(total)];
    }
    const previous: string[] = [];
    const duration = elapsed(Math.max(0, now - this.since));
    const fullTimer = w >= 74 ? duration + ' here · ' + total + ' total' : total;
    for (const text of [...this.history].reverse()) {
      if (columns([text, ...previous, label].join('  ›  ')) + columns(fullTimer) + 8 > w) break;
      previous.unshift(text);
    }
    const trail = previous.length ? muted(previous.join('  ›  ') + '  ›  ') : '';
    const first = '  ' + coral(spin) + ' ' + trail + ivory(label);
    const timer = previous.length ? fullTimer : total;
    const headline = first + ' '.repeat(Math.max(2, w - columns(first) - timer.length - 2)) + muted(timer);
    let status = this.message
      .replace(/^run under the probe$/i, 'Sampling the workload')
      .replace(/^counting the calls of /i, 'Counting calls to ')
      .replace(/^measuring /i, 'Measuring ');
    status = status[0]!.toUpperCase() + status.slice(1);
    const meter =
      counter && w >= 60
        ? bar(Number(counter[1]) / Number(counter[2]), Math.min(18, Math.floor(w / 5)), mint) + '  '
        : '';
    const room = w - columns(meter) - 6;
    if (counter && !clip(status, room).includes(counter[0]))
      status = counter[0] + '  ' + status.replace(counter[0], '').trim();
    const lines = [headline, '    ' + meter + clip(status, room)];
    if (this.job?.label) {
      const budget = this.job.budget;
      const cap =
        budget && w >= 67 ? (budget % 60 === 0 ? budget / 60 + 'm' : budget + 's') + ' budget   ·   ' : '';
      const tip = cap + 'Ctrl+C Stop';
      const title = clip(this.job.label, w - tip.length - 8);
      lines.unshift('  ' + bold(title) + ' '.repeat(w - columns(title) - tip.length - 4) + muted(tip));
    }
    return lines;
  }
}

export function spinner(job?: ReturnType<typeof activity>) {
  if (!interactive || !process.stderr.isTTY) return { update: (_s: string) => {}, stop: () => {} };
  const display = new LiveProgress(Date.now(), job);
  let tick = 0,
    rows = 0,
    stopped = false;
  const erase = () => (rows ? '\r\x1b[2K' + '\x1b[1A\r\x1b[2K'.repeat(rows - 1) : '');
  const paint = () => {
    if (stopped) return;
    const w = Math.min(width(), Math.max(20, (process.stderr.columns ?? 92) - 2));
    const lines = display.lines(w, Date.now(), tick++).slice(-Math.max(1, (process.stderr.rows ?? 24) - 1));
    process.stderr.write((rows ? '' : '\x1b[?25l') + erase() + lines.join('\n'));
    rows = lines.length;
  };
  const timer = setInterval(paint, 110);
  const restore = () => {
    if (rows) process.stderr.write('\x1b[?25h');
  };
  process.once('exit', restore);
  return {
    update: (text: string) => {
      display.update(text);
      paint();
    },
    stop: () => {
      if (stopped) return;
      stopped = true;
      clearInterval(timer);
      process.removeListener('exit', restore);
      if (rows) process.stderr.write(erase() + '\x1b[?25h');
    },
  };
}
