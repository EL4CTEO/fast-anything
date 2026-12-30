//! fast-anything: runs workloads under the probes and builds profiles and captures.
//!
//! Everything about running the project's code lives here, so the referee, the arena and the
//! engine all run it the same way:
//!
//! - [`copies`]: isolated copies of the project (git worktrees outside it).
//! - [`run`]: one clean run of a workload in a tree, a run under the probes, and checks.
//! - [`profile`]: measuring a workload and assembling what the probes wrote into a
//!   [`fa_core::Profile`].
//! - [`bytecode`]: where measured runs keep the compiled Python modules.
//! - [`capture`]: recording real calls of target functions as cases.
//!
//! Library code here never prints; long steps report through [`fa_core::Progress`]. A workload's
//! output never goes to this process's own output: it is written to files.

pub mod bytecode;
pub mod capture;
pub mod copies;
mod exec;
mod outputs;
pub mod profile;
pub mod run;
pub mod testcount;

#[cfg(test)]
mod testkit;
