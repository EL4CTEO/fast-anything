import { odds } from './calibration.js';
import type { Timing } from './model.js';
import { drawnSeed, loadNote, timingThreshold } from './meta.js';
import { targetMetric } from './measurements.js';

export const distributionStyle = `
.timing{--plot:#e7e5df;--result:var(--orange)}
.timing.verified{--result:var(--green)}
.dist{display:grid;grid-template-columns:9em 1fr 7.2em;align-items:center;gap:6px 18px;font:14px/1.5 ui-monospace,Consolas,monospace;font-variant-numeric:tabular-nums;margin:10px 0 16px}
.dist>strong{text-align:right;font-weight:600}.dist>.accent{color:var(--result)}
.axis{display:flex;justify-content:space-between;color:var(--muted);font-size:12px}
.strip{position:relative;height:39px;background:linear-gradient(90deg,var(--line) 1px,transparent 1px) left center/25% 100%;border-right:1px solid var(--line);color:var(--plot)}
.strip:before{content:'';position:absolute;inset:50% 0 auto;height:1px;background:var(--line)}
.strip.control{color:var(--muted)}
.strip i,.strip b{position:absolute;background:currentColor;left:var(--x);transform:translate(-50%,-50%);top:50%}
.strip i{top:calc(50% + var(--y));width:6px;height:6px;border-radius:50%;opacity:.65}
.strip b{height:31px;width:2px;box-shadow:0 0 0 2px #141516}
.gate{display:flex;flex-wrap:wrap;gap:8px 26px;padding-top:16px;border-top:1px solid var(--line)}
.gate strong{font-weight:550;margin-right:6px}.gate div{display:flex;flex-direction:column;gap:2px;flex:auto}
.gate small{font-size:10px}.gate strong{font-size:17px;font-variant-numeric:tabular-nums}
.timing p{font-size:14px}.timing .conclusion{margin:18px 0 0;color:var(--text);line-height:1.55}.timing .conclusion strong{color:var(--result);font-weight:600}
@media(max-width:640px){.dist{grid-template-columns:6.7em 1fr 6em;gap:10px;font-size:12px}.axis{font-size:10px}
.gate{display:grid;grid-template-columns:1fr 1fr;gap:15px}.gate strong{font-size:15px}.strip i{height:5px;width:5px}}
@media print{.timing,.timing.verified{--plot:#222;--result:#24362d}.strip{print-color-adjust:exact}.strip b{box-shadow:0 0 0 2px white}.timing .conclusion{color:#222}}
`;
const ms = (n: number) => (n * 1000).toFixed(1) + ' ms';
const ratio = (n: number) => n.toFixed(3) + '×';
const pct = (n: number) => (100 * n).toFixed(1) + '%';
const median = (values: number[]) => {
  const middle = Math.floor(values.length / 2);
  return values.length % 2 ? values[middle]! : (values[middle - 1]! + values[middle]!) / 2;
};

// All three series use the same horizontal scale. Stack neighbouring dots to
// show repeated values, while keeping their measured positions unchanged.
export function distribution(t: Timing, verified: boolean) {
  const groups = [
    { title: 'Original', data: t.samples.base, style: '' },
    { title: 'Control', data: t.samples.control, style: 'control' },
    { title: 'Candidate', data: t.samples.trial, style: 'accent' },
  ];
  if (!groups.every((g) => Array.isArray(g.data))) return '';
  const samples = groups.flatMap((g) => g.data);
  if (
    !samples.length ||
    groups.some((g) => !g.data.length) ||
    !samples.every((v) => Number.isFinite(v) && v > 0)
  )
    return '';
  const min = Math.min(...samples),
    max = Math.max(...samples);
  const pad = (max - min || max) * 0.06;
  const low = Math.max(0, min - pad),
    high = max + pad;
  const x = (value: number) => (100 * (value - low)) / (high - low);
  const lanes = [0, -6, 6, -12, 12];
  const rows = groups
    .map(({ title, data, style }) => {
      const sorted = data.toSorted((a, b) => a - b);
      const middle = median(sorted);
      let pos = -100,
        lane = 0;
      const dots = sorted
        .map((v) => {
          const at = x(v);
          lane = at - pos < 1.6 ? (lane + 1) % lanes.length : 0;
          pos = at;
          return `<i title="${ms(v)}" style="--x:${at.toFixed(3)}%;--y:${lanes[lane]}px"></i>`;
        })
        .join('');
      const label = `${title}, ${data.length} measurements, range ${ms(sorted[0]!)} to ${ms(sorted.at(-1)!)}`;
      return `<span class="${style}">${title}</span><div class="strip ${style}" role="img" aria-label="${label}">${dots}<b style="--x:${x(middle).toFixed(3)}%"></b></div><strong class="${style}">${ms(middle)}</strong>`;
    })
    .join('');
  const cost = targetMetric(t);
  const gate = cost ? undefined : timingThreshold(t);
  const evidence = gate
    ? `<div class="gate">
 <div><small>95% speedup interval</small><strong>${ratio(t.low)} – ${ratio(t.high)}</strong></div>
 <div><small>Required lower bound</small><strong>&gt; ${ratio(gate.ratio)}</strong></div>
 <div><small>Control noise</small><strong>${pct(t.noise)}</strong></div>
 <div><small>Minimum saving</small><strong>${pct(t.minGain)}</strong></div>
 </div>`
    : '';
  let note = cost
    ? `<p class="conclusion">95% elapsed speed ratio ${ratio(t.low)} – ${ratio(t.high)}. The slowdown limit is ${pct(t.maxSlowdown ?? 0.05)}. The selected resource must also improve beyond control noise and the minimum saving of ${pct(t.minGain)}.</p>`
    : '';
  if (gate) {
    const above = t.low > gate.ratio;
    // When the interval fell short, the rounds may still have proved the gain: say which did.
    const won = !above && t.paired?.proves && drawnSeed(t.paired) ? t.paired : undefined;
    const rounds = won
      ? ` The candidate still won <strong>${won.wins} of ${won.rounds}</strong> paired rounds by more than the minimum saving${loadNote(t)}. With a gain under the minimum that happens by luck in at most ${odds(won.chance)} sessions at one look, and the count cleared the timing threshold.${won.low && won.high ? ` Inside a round it was ${ratio(won.low)} – ${ratio(won.high)} faster (95% interval).` : ''}`
      : '';
    note = `<p class="conclusion">The lower bound of <strong>${ratio(t.low)}</strong> ${above ? 'cleared' : 'did not clear'} the ${gate.basis} threshold.${rounds}${(above || won) && !verified ? ' Timing alone cannot qualify a patch.' : ''}</p>`;
  }
  return `<section class="timing ${verified ? 'verified' : ''}"><div><h2><small class="num">01</small>Elapsed time</h2><small>${t.samples.base.length} runs per series</small></div>
 <div class="dist"><small>Run</small><div class="axis"><span>${ms(low)}</span><span>${ms(high)}</span></div><small style="text-align:right">Median</small>${rows}</div>
 <p>Each dot represents one run. The vertical mark shows the median. The control repeats the original to measure natural variation.</p>
 ${evidence}${note}</section>`;
}
