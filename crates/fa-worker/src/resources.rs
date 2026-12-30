//! Evidence for the three interleaved populations. A missing reading is a gap,
//! never a zero. The timing gate and the resource-saving gate are independent.
use fa_core::proof::Standing;
use fa_measure::run::Run;
use fa_stats::{Decision, decide, median};
use fa_sys::gpu::Metrics;
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Goal {
    #[default]
    Speed,
    Balanced,
    Memory,
    Cpu,
    Gpu,
    Vram,
}

const METRICS: [(Goal, &str, &str); 4] = [
    (Goal::Memory, "memory", "bytes"),
    (Goal::Cpu, "cpu", "seconds"),
    (Goal::Gpu, "gpu", "milliseconds"),
    (Goal::Vram, "vram", "bytes"),
];

impl Goal {
    pub fn resource(self) -> bool {
        !matches!(self, Self::Speed | Self::Balanced)
    }
    pub fn graphics(self) -> bool {
        matches!(self, Self::Gpu | Self::Vram)
    }
}

fn engine_covered(m: &Metrics) -> bool {
    m.engine_samples >= 3 && m.window_ms.is_finite() && m.window_ms > 0.
}

fn vram_covered(m: &Metrics) -> bool {
    m.vram_samples >= 3
}

/// Descriptive only. Kept outside Resources so comparisons, gates and
/// optimization targets cannot consume incomplete process-tree measurements.
#[derive(Default)]
pub(super) struct DirectGpu {
    process_counts: Vec<Option<u32>>,
    engine: Vec<f64>,
    vram: Vec<u64>,
}

impl DirectGpu {
    pub fn observe(&mut self, processes: Option<u32>, gpu: Option<Metrics>) {
        self.process_counts.push(processes);
        if let Some(ms) = gpu.filter(engine_covered).and_then(|m| m.engine_ms).filter(|x| x.is_finite() && *x > 0.) {
            self.engine.push(ms);
        }
        if let Some(bytes) = gpu.filter(vram_covered).and_then(|m| m.peak_vram_bytes).filter(|x| *x > 0) {
            self.vram.push(bytes);
        }
    }

    pub fn readings(&self) -> Option<Value> {
        if !self.process_counts.iter().flatten().any(|&count| count > 1) {
            return None;
        }
        let runs = self.process_counts.len();
        let gpu = (self.engine.len() == runs)
            .then(|| json!({"unit":"milliseconds","median":median(&self.engine),"samples":self.engine}));
        let vram = (self.vram.len() == runs)
            .then(|| json!({"unit":"bytes","median":median_bytes(&self.vram),"samples":self.vram}));
        (gpu.is_some() || vram.is_some())
            .then(|| json!({"scope":"direct-process-only","processCounts":self.process_counts,"gpu":gpu,"vram":vram}))
    }
}

type Samples = [Vec<f64>; 3];

#[derive(Default, Debug)]
pub(super) struct Resources {
    // metric, side (reference, candidate, repeat of reference), run
    values: [Samples; 4],
    // Keep this direct-process diagnostic separate from objectives. It
    // cannot satisfy a memory limit or substitute for missing job counters.
    resident: Samples,
    // Real zeroes are meaningful for I/O, especially on warm filesystem caches.
    // These are descriptive readings only, never a pass/fail condition.
    io: [[Vec<u64>; 3]; 2],
    counts: [usize; 3],
    gpu_window_ms: f64,
    children: bool,
}

impl Resources {
    pub fn observe(&mut self, side: usize, run: &Run) {
        if let Some(bytes) = run.peak_resident_bytes.filter(|&n| n > 0) {
            self.resident[side].push(bytes as f64);
        }
        if let Some(io) = run.io {
            self.io[0][side].push(io.read_bytes);
            self.io[1][side].push(io.write_bytes);
        }
        self.observe_costs(side, run.processes, run.sample.peak_rss_bytes, run.sample.cpu_s, run.gpu, cfg!(windows));
    }

    fn observe_costs(
        &mut self,
        side: usize,
        processes: Option<u32>,
        peak: Option<u64>,
        cpu_s: Option<f64>,
        gpu: Option<Metrics>,
        windows: bool,
    ) {
        let children = processes.is_some_and(|n| n > 1);
        self.children |= children;
        // Windows reports whole-job commitment. Unix wait4 reports the
        // largest individual RSS, which misses simultaneous allocations.
        let memory = peak.filter(|_| windows || !children);
        // Only the directly launched PID has a graphics monitor. On Windows,
        // an unavailable job count cannot establish a single-process run.
        let gpu = gpu.filter(|_| !children && (!windows || processes == Some(1)));
        let engine = gpu.filter(engine_covered);
        if let Some(m) = engine {
            self.gpu_window_ms = self.gpu_window_ms.max(m.window_ms);
        }
        self.push(
            side,
            [
                memory.map(|n| n as f64),
                cpu_s,
                engine.and_then(|m| m.engine_ms),
                gpu.filter(vram_covered).and_then(|m| m.peak_vram_bytes).map(|n| n as f64),
            ],
        );
    }

    fn push(&mut self, side: usize, row: [Option<f64>; 4]) {
        self.counts[side] += 1;
        for (columns, value) in self.values.iter_mut().zip(row) {
            if let Some(n) = value.filter(|x| x.is_finite() && *x > 0.0) {
                columns[side].push(n);
            }
        }
    }

    fn metrics(&self) -> impl Iterator<Item = (Option<Goal>, &'static str, &'static str, &Samples)> {
        METRICS
            .into_iter()
            .zip(&self.values)
            .map(|((goal, name, unit), values)| (Some(goal), name, unit, values))
            .chain(std::iter::once((None, "resident", "bytes", &self.resident)))
    }

    pub fn readings(&self) -> Value {
        let mut result = json!({});
        for (name, values) in ["read", "write"].iter().zip(&self.io) {
            let runs = &values[0];
            result[*name] = if runs.is_empty() || runs.len() != self.counts[0] {
                Value::Null
            } else {
                json!({"unit":"bytes","median":median_bytes(runs),"samples":runs})
            };
        }
        for (_, name, unit, columns) in self.metrics() {
            let runs = &columns[0];
            result[name] = if runs.is_empty() || runs.len() != self.counts[0] {
                Value::Null
            } else {
                json!({"unit":unit,"median":median(runs),"samples":runs})
            };
        }
        result
    }

    fn measured(&self, samples: &Samples) -> bool {
        samples.iter().zip(self.counts).all(|(values, n)| n >= fa_stats::MIN_RUNS && values.len() == n)
    }

    pub fn comparable_memory(&self) -> bool {
        self.measured(&self.values[0])
    }

    // Reserve two observed polling windows for unseen engine activity. Widen
    // both ends for Git guards. Using the smallest reading on each side also
    // covers the smallest median in a bootstrap resample. This is a margin,
    // not a guarantee of complete accounting across parallel GPU engines.
    fn gpu_bounds(&self, d: &Decision, base: &[f64], trial: &[f64]) -> (f64, f64) {
        let scale = |side: &[f64]| {
            let smallest = side.iter().copied().fold(f64::INFINITY, f64::min);
            1.0 + 2.0 * self.gpu_window_ms / smallest
        };
        (d.ci_low / scale(trial), d.ci_high * scale(base))
    }

    pub fn comparison(&self, gain: f64, seed: u64) -> Value {
        let mut result = json!({});
        for (name, values) in ["read", "write"].iter().zip(&self.io) {
            if values.iter().zip(self.counts).any(|(v, n)| v.len() != n || n < fa_stats::MIN_RUNS) {
                result[*name] = Value::Null;
                continue;
            }
            let [base, trial, control] = values;
            let before = median_bytes(base);
            let after = median_bytes(trial);
            let ratio = (before > 0.0).then_some(after / before);
            result[*name] = json!({"unit":"bytes","before":before,"after":after,"ratio":ratio,
                "saving":ratio.map(|r|1.-r),"low":null,"high":null,"noise":null,
                "samples":{"base":base,"trial":trial,"control":control}});
        }
        for (metric, name, unit, samples) in self.metrics() {
            let gpu = metric == Some(Goal::Gpu);
            if !self.measured(samples) || (gpu && samples.iter().any(|side| median(side) < 5.)) {
                result[name] = Value::Null;
                continue;
            }
            let [base, trial, control] = samples;
            let d = decide(base, trial, control, gain, seed);
            let (low, high) = if gpu { self.gpu_bounds(&d, base, trial) } else { (d.ci_low, d.ci_high) };
            let before = median(base);
            let after = median(trial);
            result[name] = json!({
                "before":before,"after":after,"unit":unit,"ratio":after/before,
                "saving":1.0-after/before,"low":low,"high":high,
                "noise":d.noise,"samples":{"base":base,"trial":trial,"control":control}
            });
            if gpu {
                // Preserve the sampling uncertainty used by gpu_bounds() so an
                // independent recount can apply the same conservative guard.
                result[name]["windowMs"] = json!(self.gpu_window_ms);
            }
        }
        result
    }

    pub fn verdict(
        &self,
        goal: Goal,
        time: &Decision,
        slowdown: f64,
        gain: f64,
        seed: u64,
    ) -> (&'static str, &'static str) {
        let Some(i) = METRICS.iter().position(|(metric, _, _)| *metric == goal) else {
            return ("inconclusive", "missing resource objective");
        };
        if !self.measured(&self.values[i]) {
            if self.children && goal.graphics() {
                return (
                    "inconclusive",
                    "GPU counters cover only the direct process and the workload started children",
                );
            }
            if self.children && goal == Goal::Memory {
                return ("inconclusive", "missing a whole-tree peak memory measurement for a multi-process workload");
            }
            return if goal.graphics() {
                ("inconclusive", "not enough process-specific GPU readings. Run the GPU executable directly for longer")
            } else {
                ("inconclusive", "missing resource readings. Try a longer workload")
            };
        }
        let [base, trial, control] = &self.values[i];
        // Very short CPU measurements can round to a single scheduler tick.
        // A single step between ticks is not convincing evidence of savings.
        let floor = match goal {
            Goal::Cpu => 0.05,
            Goal::Gpu => 5.0,
            _ => 0.0,
        };
        if [base, trial, control].iter().any(|side| median(side) < floor) {
            return ("inconclusive", "resource use is too brief to judge. Repeat more work within each run");
        }
        if !time.judged
            || time.ignored_runs != 0
            || [time.ci_low, time.ci_high, time.noise].iter().any(|v| !v.is_finite() || *v <= 0.)
            || time.ci_high < time.ci_low
        {
            return ("inconclusive", "missing reliable timing for the slowdown limit");
        }
        // Match intervalStatus in src/regression/resources.ts. Invert the
        // speed ratio before comparison and avoid subtracting 1 at equality.
        if 1.0 / time.ci_high > 1.0 + slowdown.max(time.noise) {
            return ("rejected", "elapsed time exceeds the requested slowdown limit");
        }
        if 1.0 / time.ci_low > 1.0 + slowdown {
            return ("inconclusive", "timing uncertainty crosses the slowdown limit");
        }
        // A tight base/trial interval alone can hide a drifting machine. As
        // in Git comparisons, require a speed gain beyond the control noise
        // when that noise already exceeds the entire slowdown allowance.
        if time.noise > slowdown && time.ci_low <= 1.0 + time.noise {
            return (
                "inconclusive",
                "control timing noise exceeds the slowdown limit. Repeat with a steadier workload",
            );
        }
        let d = decide(base, trial, control, gain, seed);
        if !d.judged || d.ignored_runs != 0 || d.standing == Standing::Same {
            return ("inconclusive", "resource savings did not clear noise and the minimum gain");
        }
        if d.standing == Standing::Slower {
            return ("rejected", "the candidate used more of the selected resource");
        }
        if goal == Goal::Gpu && self.gpu_bounds(&d, base, trial).0 <= (1.0 + d.noise).max(1.0 / (1.0 - gain)) {
            return ("inconclusive", "GPU engine savings are too small to separate from the sampling window");
        }
        (
            "keep",
            match goal {
                Goal::Memory => "lower peak memory within the slowdown limit",
                Goal::Cpu => "less CPU time within the slowdown limit",
                Goal::Gpu => "lower sampled GPU engine time within the slowdown limit",
                Goal::Vram => "lower sampled video memory within the slowdown limit",
                _ => unreachable!(),
            },
        )
    }
}

fn median_bytes(values: &[u64]) -> f64 {
    median(&values.iter().map(|&v| v as f64).collect::<Vec<_>>())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn readings(reduced: f64) -> Resources {
        let mut r = Resources::default();
        for (i, k) in [1.0, reduced, 1.0].into_iter().enumerate() {
            for _ in 0..7 {
                r.push(i, [Some(200_000_000.0 * k), Some(0.65 * k), Some(35.0 * k), Some(72_000_000.0 * k)]);
            }
        }
        r
    }
    fn time(multiplier: f64) -> Decision {
        decide(&[1.; 7], &[multiplier; 7], &[1.; 7], 0.03, 37)
    }

    fn graphics(ms: f64, bytes: u64) -> Metrics {
        Metrics {
            engine_ms: Some(ms),
            peak_vram_bytes: Some(bytes),
            samples: 8,
            engine_samples: 5,
            vram_samples: 3,
            window_ms: 5.,
        }
    }

    fn measured_trial(windows: bool, processes: Option<u32>, peak: u64, trial: Metrics) -> Resources {
        let mut r = Resources::default();
        for side in 0..3 {
            for _ in 0..5 {
                let (n, memory, gpu) = if side == 1 {
                    (processes, peak, trial)
                } else {
                    (Some(1), 400_000_000, graphics(100., 172_695_552))
                };
                r.observe_costs(side, n, Some(memory), Some(0.5), Some(gpu), windows);
            }
        }
        r
    }

    fn verdict(r: &Resources, goal: Goal) -> &'static str {
        r.verdict(goal, &time(1.), 0.05, 0.03, 42).0
    }

    #[test]
    fn resident_reports_all_three_groups_without_changing_the_memory_goal() {
        let mut r = readings(1.2);
        let base = vec![40_960.; 7];
        let trial = vec![20_480.; 7];
        let control = vec![45_056.; 7];
        r.resident = [base.clone(), trial.clone(), control.clone()];
        assert_eq!(r.readings()["resident"], json!({"unit":"bytes","median":40_960.,"samples":base}));
        let d = decide(&base, &trial, &control, 0.03, 42);
        assert_eq!(
            r.comparison(0.03, 42)["resident"],
            json!({"unit":"bytes","before":40_960.,"after":20_480.,"ratio":0.5,"saving":0.5,
                "low":d.ci_low,"high":d.ci_high,"noise":d.noise,
                "samples":{"base":base,"trial":trial,"control":control}})
        );
        assert_eq!(verdict(&r, Goal::Memory), "rejected");
        r.values[0][1].pop();
        assert!(!r.comparable_memory());
        assert_eq!(verdict(&r, Goal::Memory), "inconclusive");
        assert_eq!(r.comparison(0.03, 42)["resident"]["saving"], 0.5);
        assert!(serde_json::from_str::<Goal>(r#""resident""#).is_err());
    }

    #[test]
    fn missing_resident_readings_are_independent_of_job_commit() {
        for side in 0..3 {
            let mut r = readings(0.5);
            assert!(r.readings()["resident"].is_null());
            r.resident = std::array::from_fn(|_| vec![40_960.; 7]);
            r.resident[side].pop();
            assert_eq!(r.readings()["resident"].is_null(), side == 0);
            assert!(r.comparison(0.03, 42)["resident"].is_null());
            assert!(r.comparable_memory());
            assert_eq!(verdict(&r, Goal::Memory), "keep");
        }
    }

    #[test]
    fn observed_children_enable_only_a_separate_direct_process_diagnostic() {
        let mut direct = DirectGpu::default();
        let mut metrics = Resources::default();
        assert!(direct.readings().is_none());
        for (count, ms, bytes) in [(Some(1), 8., 30), (None, 2., 10), (Some(21), 4., 20)] {
            assert!(direct.readings().is_none());
            let gpu = Some(graphics(ms, bytes));
            direct.observe(count, gpu);
            metrics.observe_costs(0, count, Some(100), Some(1.), gpu, false);
        }
        assert_eq!(
            direct.readings(),
            Some(json!({
                "scope":"direct-process-only","processCounts":[1,null,21],
                "gpu":{"unit":"milliseconds","median":4.0,"samples":[8.0,2.0,4.0]},
                "vram":{"unit":"bytes","median":20.0,"samples":[30,10,20]}
            }))
        );
        assert_eq!(metrics.readings()["gpu"], Value::Null);
        assert_eq!(metrics.readings()["vram"], Value::Null);
        direct.observe(Some(3), None);
        assert!(direct.readings().is_none());
    }

    #[test]
    fn direct_diagnostics_require_independent_coverage_on_every_run() {
        let full = graphics(25., 35_000_000);
        for sparse in [
            Metrics { engine_samples: 2, ..full },
            Metrics { window_ms: f64::NAN, ..full },
            Metrics { window_ms: 0., ..full },
            graphics(f64::INFINITY, 35_000_000),
            graphics(0., 35_000_000),
        ] {
            let mut direct = DirectGpu::default();
            direct.observe(Some(2), Some(sparse));
            direct.observe(Some(3), Some(full));
            let data = direct.readings().unwrap_or_default();
            assert_eq!(data["gpu"], Value::Null);
            assert_eq!(data["vram"]["samples"], json!([35_000_000, 35_000_000]));
        }
        for sparse in [Metrics { vram_samples: 2, ..full }, graphics(25., 0)] {
            let mut direct = DirectGpu::default();
            direct.observe(Some(2), Some(full));
            direct.observe(Some(2), Some(sparse));
            let data = direct.readings().unwrap_or_default();
            assert_eq!(data["gpu"]["samples"], json!([25.0, 25.0]));
            assert_eq!(data["vram"], Value::Null);
        }
    }

    #[test]
    fn moving_allocations_or_gpu_work_to_children_cannot_earn_a_saving() {
        let gpu = graphics(25., 35_000_000);
        let job = measured_trial(true, Some(5), 600_000_000, gpu);
        let unix = measured_trial(false, Some(2), 150_000_000, gpu);
        assert_eq!(verdict(&job, Goal::Memory), "rejected");
        assert_eq!(verdict(&unix, Goal::Memory), "inconclusive");
        assert!(!unix.comparable_memory());
        assert_eq!(unix.comparison(0.03, 42)["memory"], Value::Null);
        for runs in [job, unix, measured_trial(true, None, 150_000_000, gpu)] {
            assert_eq!(verdict(&runs, Goal::Gpu), "inconclusive");
            assert_eq!(verdict(&runs, Goal::Vram), "inconclusive");
            let delta = runs.comparison(0.03, 42);
            assert!(delta["gpu"].is_null() && delta["vram"].is_null());
        }
    }

    #[test]
    fn a_sampling_gap_or_very_short_candidate_cannot_be_a_gpu_win() {
        let mut gpu = graphics(80., 139_141_120);
        gpu.window_ms = 15.;
        let r = measured_trial(true, Some(1), 400_000_000, gpu);
        assert_eq!(verdict(&r, Goal::Gpu), "inconclusive");
        assert_eq!(r.comparison(0.03, 42)["gpu"]["windowMs"], 15.);
        assert!(r.comparison(0.03, 42)["vram"].get("windowMs").is_none());
        assert!(r.comparison(0.03, 42)["gpu"]["low"].as_f64().is_some_and(|x| x < 1.));
        assert_eq!(verdict(&r, Goal::Vram), "keep");
        gpu.engine_ms = Some(2.);
        let tiny = measured_trial(true, Some(1), 400_000_000, gpu);
        assert_eq!(verdict(&tiny, Goal::Gpu), "inconclusive");
        assert!(tiny.comparison(0.03, 42)["gpu"].is_null());
    }

    #[test]
    fn engine_and_resident_memory_need_independent_positive_frames() {
        let mut gpu = graphics(50., 139_141_120);
        gpu.engine_samples = 1;
        let sparse_engine = measured_trial(false, None, 400_000_000, gpu);
        assert_eq!(verdict(&sparse_engine, Goal::Gpu), "inconclusive");
        assert_eq!(verdict(&sparse_engine, Goal::Vram), "keep");
        gpu.engine_samples = 5;
        gpu.vram_samples = 1;
        let sparse_memory = measured_trial(true, Some(1), 400_000_000, gpu);
        assert_eq!(verdict(&sparse_memory, Goal::Gpu), "keep");
        assert_eq!(verdict(&sparse_memory, Goal::Vram), "inconclusive");
    }
    #[test]
    fn useful_reductions_can_trade_a_little_time_but_must_be_real() {
        for (goal, name, _) in METRICS {
            let judge = |r: Resources, t| r.verdict(goal, &time(t), 0.05, 0.03, 42).0;
            assert_eq!(judge(readings(0.5), 1.01), "keep", "{name}");
            assert_eq!(judge(readings(0.5), 1.08), "rejected");
            assert_eq!(judge(readings(1.), 0.82), "inconclusive");
            assert_eq!(judge(readings(1.20), 0.9), "rejected");
            let mut r = readings(0.5);
            let index = METRICS.iter().position(|(m, _, _)| *m == goal).unwrap_or_default();
            r.values[index][2].pop();
            assert_eq!(r.comparison(0.03, 42)[name], Value::Null);
            assert_eq!(judge(r, 0.9), "inconclusive");
        }
    }
    #[test]
    fn a_single_tick_candidate_or_a_noisy_time_control_cannot_earn_a_resource_win() {
        let mut r = readings(0.5);
        r.values[1][1].fill(0.015625);
        assert_eq!(verdict(&r, Goal::Cpu), "inconclusive");
        // Preserve the measurements for per-run limits and diagnostics.
        assert_eq!(r.comparison(0.03, 42)["cpu"]["after"], 0.015625);
        r.values[1][1].fill(0.05);
        assert_eq!(verdict(&r, Goal::Cpu), "keep");

        let judge = |trial| {
            let d = decide(&[1.; 7], &[trial; 7], &[1.3; 7], 0.03, 42);
            r.verdict(Goal::Memory, &d, 0.05, 0.03, 42).0
        };
        assert_eq!(judge(1.), "inconclusive");
        assert_eq!(judge(0.5), "keep");
    }

    #[test]
    fn elapsed_time_and_resource_noise_have_independent_boundaries() {
        let r = readings(0.5);
        let judge = |low, high, noise| {
            let d = Decision { ci_low: low, ci_high: high, noise, ..time(1.) };
            r.verdict(Goal::Memory, &d, 0.05, 0.03, 42).0
        };
        assert_eq!(judge(1. / 1.05, 1., 0.05), "keep");
        assert_eq!(judge(1. / 1.051, 1., 0.05), "inconclusive");
        assert_eq!(judge(1. / 1.07, 1. / 1.06, 0.1), "inconclusive");
        assert_eq!(judge(1. / 1.07, 1. / 1.06, 0.05), "rejected");
        assert_eq!(judge(1.07, 1.1, 0.07), "inconclusive");
        assert_eq!(judge(1.071, 1.1, 0.07), "keep");
        assert_eq!(judge(1., 1., f64::NAN), "inconclusive");
    }

    #[test]
    fn zeros_missing_samples_and_tiny_cpu_times_cannot_win() {
        let mut r = Resources::default();
        for (side, n) in [0.02, 0.01, 0.02].into_iter().enumerate() {
            for _ in 0..5 {
                r.push(side, [Some(0.), Some(n), Some(f64::NAN), None]);
            }
        }
        for (metric, _, _) in METRICS {
            assert_eq!(r.verdict(metric, &time(1.), 0.1, 0.03, 3).0, "inconclusive");
        }
        assert_eq!(r.readings()["memory"], Value::Null);
        let mut d = time(1.0);
        d.ci_low = 0.85;
        assert_eq!(readings(0.6).verdict(Goal::Memory, &d, 0.05, 0.02, 0).0, "inconclusive");
    }
}
