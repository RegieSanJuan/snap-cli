//! Shared test fixtures and the tool-neutral browser CLI benchmark.
//!
//! The benchmark measures any tool that implements [`adapter::ToolAdapter`]
//! against offline fixtures served by [`fixture::FixtureServer`]. Every command
//! runs under a deadline through [`process::run`], every result is written as
//! a raw record by [`record::Recorder`], and [`report`] turns those records
//! into the metrics defined in `PLAN.md` §6.
//!
//! Nothing here is linked into the `snap-cli` binary.

pub mod adapter;
pub mod fixture;
pub mod metrics;
pub mod process;
pub mod record;
pub mod report;
pub mod scenario;
