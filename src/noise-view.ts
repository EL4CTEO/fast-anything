import { bar, mint, amber, coral, muted, bold, ivory, pad, time, pct, wrap } from './terminal.js';
import { noiseLimits, percent, roundsText, type NoiseReport } from './noise-report.js';

type Out = {
  add: (line: string) => void;
  prose: (text: string, indent?: number, color?: (s: string) => string) => void;
  group: (title: string) => void;
};

/** The terminal view: a few lines, then a small table of the curve. */
export function renderNoise(r: NoiseReport, out: Out, w: number, details = false) {
  const tone = r.rating === 'quiet' ? mint : r.rating === 'usable' ? amber : coral;
  // Narrow terminals put each label above its text instead of beside it.
  const side = w >= 56;
  const room = Math.max(12, w - (side ? 20 : 8));
  const row = (name: string, text: string | string[], paint: (s: string) => string = ivory) => {
    const parts = [text].flat().flatMap((one) => wrap(one, room));
    if (side)
      parts.forEach((part, i) =>
        out.add((i === 0 ? '  ' + muted(pad(name, 16)) : ' '.repeat(18)) + paint(part)),
      );
    else {
      out.add('  ' + muted(name));
      for (const part of parts) out.add('    ' + paint(part));
    }
  };
  out.group('Noise  /  ' + r.runs + ' runs');
  out.prose(r.command.join(' '), 2, muted);
  if (r.session) out.prose('Command taken from session ' + r.session, 2, muted);
  out.add('');
  row('Steadiness', 'typical run ' + time(r.seconds.median) + ' · runs differ by about ' + pct(r.spread));
  row(
    'Smallest gain',
    r.provable.gain === null
      ? 'none up to ' + percent(r.curve.at(-1)?.gain ?? 0.5)
      : percent(r.provable.gain) + ' · ' + roundsText(r.provable.rounds),
    tone,
  );
  row('Rating', r.rating, (s) => bold(tone(s)));
  row('Advice', r.advice);
  out.add('');
  const barWidth = Math.max(0, Math.min(20, w - 46));
  out.add(
    '  ' +
      muted(
        'Real gain'.padEnd(11) +
          'Kept faster'.padStart(12) +
          (barWidth ? ' '.repeat(barWidth + 2) : '') +
          'Rounds'.padStart(8),
      ),
  );
  for (const point of r.curve) {
    const proven = point.kept >= noiseLimits.provableShare;
    out.add(
      '  ' +
        ivory(percent(point.gain).padEnd(11)) +
        (proven ? mint : ivory)(percent(point.kept).padStart(12)) +
        (barWidth ? '  ' + bar(point.kept, barWidth, proven ? mint : coral) : '') +
        muted(point.rounds.toFixed(1).padStart(8)),
    );
  }
  if (details) {
    out.add('');
    out.prose(
      r.sessions +
        ' replayed sessions per gain from ' +
        r.runs +
        ' runs' +
        (r.wrapped ? ', read as a ring' : '') +
        ' · up to ' +
        r.settings.maxRuns +
        ' rounds, minimum gain ' +
        percent(r.settings.minGain) +
        ' · runs took ' +
        time(r.seconds.min) +
        ' to ' +
        time(r.seconds.max) +
        ', 90th percentile ' +
        time(r.seconds.p90),
      2,
      muted,
    );
  }
}
