//! Tracing initialisation for operational logs.

use tracing_subscriber::EnvFilter;

use crate::error::{Error, Result};
use crate::settings::LogFormat;

/// Initialises the global `tracing` subscriber from `RUST_LOG` (default `info`).
///
/// Returns an error if `RUST_LOG` is not a valid filter or if a global
/// subscriber was already installed.
pub fn init(format: LogFormat) -> Result<()> {
    let filter = std::env::var("RUST_LOG").unwrap_or_else(|_| "info".to_owned());
    let filter = build_filter(&filter)?;
    let builder = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stdout);

    let result = match format {
        LogFormat::Json => builder.json().try_init(),
        LogFormat::Pretty => builder.try_init(),
    };
    result.map_err(|error| Error::Telemetry(error.to_string()))
}

/// Builds an `EnvFilter` from a filter string, returning a readable error.
pub fn build_filter(filter: &str) -> Result<EnvFilter> {
    EnvFilter::try_new(filter)
        .map_err(|error| Error::Telemetry(format!("invalid RUST_LOG filter: {error}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_valid_filters() {
        for filter in ["info", "debug", "proxyma_proxy=debug,info"] {
            assert!(build_filter(filter).is_ok());
        }
    }

    #[test]
    fn rejects_invalid_filters() {
        assert!(matches!(
            build_filter("=not a filter"),
            Err(Error::Telemetry(_))
        ));
    }
}
