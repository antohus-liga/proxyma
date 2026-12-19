//! Top-level error type for the proxy.
//!
//! Module-specific errors stay in their modules; this type is for errors that
//! cross module boundaries or abort startup.

use thiserror::Error;

use crate::settings::SettingsError;

/// Errors returned by the proxy crate.
#[derive(Debug, Error)]
pub enum Error {
    /// Invalid or missing process settings.
    #[error(transparent)]
    Settings(#[from] SettingsError),

    /// Telemetry initialisation failed.
    #[error("telemetry error: {0}")]
    Telemetry(String),

    /// The upstream policy configuration was invalid.
    #[error(transparent)]
    UpstreamPolicy(#[from] crate::upstream_policy::PolicyError),
}

/// Convenience result alias used across the crate.
pub type Result<T> = std::result::Result<T, Error>;
