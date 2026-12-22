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

    /// The upstream HTTP client could not be built.
    #[error(transparent)]
    UpstreamClient(#[from] crate::http::client::ClientError),

    /// A configuration file could not be read, validated or compiled.
    #[error("config file error: {0}")]
    ConfigFile(String),

    /// The process is listening for signals or binding its listener failed.
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    /// NATS setup or connection configuration failed.
    #[error("NATS error: {0}")]
    Nats(String),

    /// A supervised background task failed or exited unexpectedly.
    #[error("background task failed: {0}")]
    Background(String),

    /// The selected runtime mode is not available in this build.
    #[error("unsupported mode: {0}")]
    UnsupportedMode(String),
}

/// Convenience result alias used across the crate.
pub type Result<T> = std::result::Result<T, Error>;
