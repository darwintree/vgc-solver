#![forbid(unsafe_code)]

pub mod arena;
pub mod backup;
pub mod child;
pub mod dominance;
pub mod frontier;
pub mod matrix;
pub mod memory_budget;
pub mod memory_report;
pub mod persistent;
pub mod pp_domain;
mod prior;
pub mod protect;
pub(crate) mod reclaim;
mod residual;
pub mod search;
pub mod sided;
pub mod signatures;
pub mod worker;

#[cfg(test)]
mod matrix_tests;

#[cfg(test)]
mod worker_tests;

#[cfg(test)]
mod hp_set;
