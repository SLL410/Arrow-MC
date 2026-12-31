#![forbid(unsafe_code)]
//! Independent black-box verification harness for Arrow v5 (`arrow-server` / `arrow-engine`).
//!
//! Enforces §2.1 engine identity verification (`--engine-id == "arrow-engine"`, binary SHA-256,
//! git commit SHA) before accepting any T3 contract or load-test measurement.

pub mod client;
pub mod identity;

pub use client::TestClient;
pub use identity::{EngineIdentity, verify_server_identity};
