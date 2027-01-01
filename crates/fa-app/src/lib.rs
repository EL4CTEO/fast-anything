//! Fast Anything: finds slow code, explains it with evidence, and measures whether an edit helped.

pub mod answer;
pub mod check;
pub mod cli;
pub mod engine;
pub mod find;
pub mod git;
pub mod leaks;
pub mod mcp;
pub mod measure;
pub mod paths;
pub mod problems;
pub mod project;
pub mod service;
pub mod sha256;
pub mod show;
pub mod store;
pub mod words;
pub mod worker;

/// Says what is going on now, in a few words.
pub type Progress<'a> = &'a (dyn Fn(&str) + Sync);
