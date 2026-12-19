//! Proxyma's per-organisation reverse proxy.
//!
//! This crate is under construction. See `docs/architecture.md` for the intended design,
//! `docs/nats-contract.md` for the backend interface and `docs/configuration.md` for the
//! environment contract.

pub mod client_ip;
pub mod config;
pub mod detection;
pub mod error;
pub mod log_entry;
pub mod settings;
pub mod telemetry;
pub mod upstream_policy;
