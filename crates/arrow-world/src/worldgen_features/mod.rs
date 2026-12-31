#![forbid(unsafe_code)]
//! MC 26.3 feature-decoration data, region execution, and deterministic feature sorting.

mod data;
mod region;
mod sorter;
#[cfg(test)]
pub(crate) mod tests;

pub use data::*;
pub use region::*;
pub use sorter::*;
