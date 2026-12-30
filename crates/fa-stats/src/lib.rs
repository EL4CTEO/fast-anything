//! fast-anything: the statistics behind every timing verdict.
//!
//! Pure functions, no I/O, no clock, and deterministic: every random choice comes from a seed the
//! caller passes, so the same numbers and the same seed always give the same verdict, on every
//! platform (index draws use a fixed 32-bit width, not the pointer width).
//!
//! - [`median`], [`mean`], [`quantile`], [`mad`] and [`Summary`]: plain descriptions of a set of runs.
//! - [`bootstrap_ratio`] and [`noise`]: how sure a ratio of medians is, and how far two runs of the
//!   same code drift apart on their own.
//! - [`decide`] and [`ab_result`]: faster, slower or the same, beyond both the noise and the gain
//!   worth having. [`Decision::judged`] and [`was_judged`] say whether a `Same` is a finding or
//!   only "could not tell". [`memory_decide`] does the same job for peak memory.
//! - [`decisive`]: whether the rounds taken so far already settle a session, by an exact
//!   permutation test, so the remaining ones need not be run.
//! - [`paired`] and [`look`]: a second, exact proof from the rounds the candidate won, for machines
//!   too noisy for the interval to clear its bar.
//! - [`interleave`], [`interleave_seeded`] and [`interleave_shuffled`]: the order to take the runs in.
//! - [`power`]: which gains a session can prove on this machine, replayed from a series of real
//!   wall times of an unchanged command.
//! - [`saved_share`] and [`combine_saved`]: what a part of the program is worth to the whole.
//!
//! Times are seconds as `f64`, finite and above zero. Anything else is "cannot tell", never a guess:
//! [`decide`] leaves such runs out and counts them; the ratio functions return NaN.

mod bootstrap;
mod describe;
mod early;
mod paired;
pub mod power;
mod schedule;
mod share;
mod verdict;

pub use bootstrap::{DEFAULT_SEED, Interval, NOISE_FLOOR, RESAMPLES, bootstrap_ratio, noise};
pub use describe::{Summary, mad, mean, median, quantile, summarize};
pub use early::{EARLY_ROUNDS, Early, decisive, separation_chance};
pub use paired::{
    AGREE, Look, PAIRED_LEVEL, PAIRED_PROMISING, Paired, WITHIN_LEVEL, load_slope, look, paired, round_interval,
    slowdown_by_rounds, slowdown_settled, win_chance,
};
pub use schedule::{EXTENSION_SALT, Side, interleave, interleave_seeded, interleave_shuffled, varied_slots};
pub use share::{combine_saved, saved_share};
pub use verdict::{Decision, MIN_RUNS, ab_result, decide, memory_decide, memory_unsettled, was_judged};
