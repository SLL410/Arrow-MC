//! Consolidated N3/N4 outer-entrypoint contracts (D-036).
//! Keep new test modules under this single integration test crate so they
//! share one linker invocation and one pinned official-data load.

#[path = "t2_n3_wiring_suite/common.rs"]
mod common;
#[path = "t2_n3_wiring_suite/perf_invariants.rs"]
mod perf_invariants;
