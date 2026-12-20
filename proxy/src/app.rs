//! Process wiring: settings, telemetry, config-file mode, signals and server.
//!
//! Phase 3 supports standalone file mode (`PROXYMA_CONFIG_FILE`). NATS config
//! delivery and control-plane tasks are wired in Phase 4; until then, running
//! without a config file fails with a clear unsupported-mode error.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use thiserror::Error;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::bans::BanRecord;
use crate::config::compile::{RuntimeConfig, compile};
use crate::config::model::ConfigEnvelope;
use crate::config::runtime::VersionDecision;
use crate::config::validate::{ValidationError, ValidationFailure, validate_envelope_bytes};
use crate::error::{Error, Result};
use crate::http::client::UpstreamClient;
use crate::http::server::Server;
use crate::log_entry::LogEntry;
use crate::settings::Settings;
use crate::state::{SharedState, SharedStateOptions};
use crate::telemetry;
use crate::upstream_policy::UpstreamPolicy;

/// Failure while loading the development config file.
#[derive(Debug, Error)]
pub enum ConfigFileError {
    /// The file could not be read.
    #[error("failed to read `{}`: {source}", path.display())]
    Read {
        /// Path that could not be read.
        path: PathBuf,
        /// Underlying I/O error.
        source: std::io::Error,
    },
    /// The envelope was rejected by validation.
    #[error("config validation failed: {0:?}")]
    Validation(ValidationFailure),
    /// A validated config could not be compiled.
    #[error("config compilation failed for version {version}: {errors:?}")]
    Compile {
        /// Version being compiled.
        version: u64,
        /// Compilation problems.
        errors: Vec<ValidationError>,
    },
}

/// Loads, validates and compiles an envelope from `path`.
pub fn load_config_file(
    path: &Path,
    max_bytes: usize,
    policy: &UpstreamPolicy,
) -> std::result::Result<RuntimeConfig, ConfigFileError> {
    let bytes = std::fs::read(path).map_err(|source| ConfigFileError::Read {
        path: path.to_owned(),
        source,
    })?;
    let ConfigEnvelope {
        version, config, ..
    } = validate_envelope_bytes(&bytes, max_bytes, policy).map_err(ConfigFileError::Validation)?;
    compile(version, &config, policy).map_err(|errors| ConfigFileError::Compile { version, errors })
}

/// Result of applying a config file on startup or `SIGHUP`.
#[derive(Debug)]
pub enum ReloadOutcome {
    /// A higher version was validated, compiled and installed.
    Applied(u64),
    /// The file version equals the running version; nothing was re-applied.
    AlreadyApplied(u64),
    /// The file version is lower than the running version and was ignored.
    IgnoredLower(u64),
    /// Validation or compilation failed; the previous config stays active.
    Rejected {
        /// Version from the envelope when it could be read.
        version: Option<u64>,
        /// All validation problems found.
        errors: Vec<ValidationError>,
    },
    /// The file could not be read.
    Failed(String),
}

/// Reads `path` and applies it if its version is higher than the active one.
pub fn apply_config_file(
    state: &SharedState,
    path: &Path,
    max_bytes: usize,
    policy: &UpstreamPolicy,
) -> ReloadOutcome {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(source) => {
            let error = ConfigFileError::Read {
                path: path.to_owned(),
                source,
            };
            return ReloadOutcome::Failed(error.to_string());
        }
    };

    // Version rules run before validation: an older document is ignored as a
    // whole rather than producing validation noise for a stale version.
    if let Some(version) = version_hint(&bytes)
        && state.config().decide(version) == VersionDecision::Lower
    {
        return ReloadOutcome::IgnoredLower(version);
    }

    let ConfigEnvelope {
        version, config, ..
    } = match validate_envelope_bytes(&bytes, max_bytes, policy) {
        Ok(envelope) => envelope,
        Err(failure) => {
            return ReloadOutcome::Rejected {
                version: failure.version,
                errors: failure.errors,
            };
        }
    };

    let compiled = match compile(version, &config, policy) {
        Ok(config) => config,
        Err(errors) => {
            return ReloadOutcome::Rejected {
                version: Some(version),
                errors,
            };
        }
    };

    match state.config().decide(version) {
        VersionDecision::Lower => ReloadOutcome::IgnoredLower(version),
        VersionDecision::Equal => ReloadOutcome::AlreadyApplied(version),
        VersionDecision::Higher => {
            state.install_config(compiled);
            ReloadOutcome::Applied(version)
        }
    }
}

fn version_hint(bytes: &[u8]) -> Option<u64> {
    serde_json::from_slice::<serde_json::Value>(bytes)
        .ok()?
        .get("version")?
        .as_u64()
}

/// Runs the proxy until `SIGTERM`, `SIGINT` or a fatal task failure.
pub async fn run() -> Result<()> {
    let settings = Settings::from_env()?;
    telemetry::init(settings.log_format)?;
    let settings = Arc::new(settings);

    let policy = Arc::new(UpstreamPolicy::from_settings(&settings)?);
    let http_client = UpstreamClient::new(
        Arc::clone(&policy),
        settings.header_read_timeout,
        settings.client_idle_timeout,
    )?;

    let initial_config = match &settings.config_file {
        Some(path) => load_config_file(path, settings.max_config_bytes, &policy)
            .map_err(|error| Error::ConfigFile(error.to_string()))?,
        None => {
            return Err(Error::UnsupportedMode(
                "NATS config delivery is not available in this build; set PROXYMA_CONFIG_FILE"
                    .to_owned(),
            ));
        }
    };
    tracing::info!(
        version = initial_config.version,
        org_id = %settings.org_id,
        "loaded config file"
    );

    let (log_tx, log_rx) = mpsc::channel(settings.log_buffer);
    let (event_tx, event_rx) = mpsc::channel(settings.log_buffer.clamp(1, 1024));
    let state = Arc::new(SharedState::new(
        initial_config,
        SharedStateOptions {
            org_id: settings.org_id.clone(),
            rate_limit_capacity: settings.rate_limit_capacity,
            ban_cap: settings.ban_cap,
            http_client,
            log_tx,
            event_tx,
        },
    ));

    let log_task = tokio::spawn(log_sink(log_rx));
    let event_task = tokio::spawn(event_sink(event_rx));

    let server = Server::bind(Arc::clone(&settings), Arc::clone(&state)).await?;
    let addr = server.local_addr()?;
    tracing::info!(%addr, "proxy listening");

    let shutdown = CancellationToken::new();
    let server_shutdown = shutdown.clone();
    let mut server_task = tokio::spawn(async move { server.run(server_shutdown).await });

    let mut sighup = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::hangup())?;
    let mut sigterm = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    let mut sigint = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt())?;

    let mut server_done = false;
    let mut fatal_error = None;

    loop {
        tokio::select! {
            _ = shutdown.cancelled() => break,
            _ = sigterm.recv() => {
                tracing::info!("SIGTERM received; shutting down");
                shutdown.cancel();
            }
            _ = sigint.recv() => {
                tracing::info!("SIGINT received; shutting down");
                shutdown.cancel();
            }
            _ = sighup.recv() => {
                if let Some(path) = &settings.config_file {
                    let outcome = apply_config_file(
                        &state,
                        path,
                        settings.max_config_bytes,
                        &policy,
                    );
                    log_reload_outcome(&outcome);
                }
            }
            result = &mut server_task, if !server_done => {
                server_done = true;
                match result {
                    Ok(Ok(())) => {}
                    Ok(Err(error)) => {
                        tracing::error!(%error, "HTTP server failed");
                        fatal_error = Some(Error::Io(error));
                    }
                    Err(error) => {
                        tracing::error!(%error, "HTTP server task failed");
                        fatal_error = Some(Error::Io(std::io::Error::other(error.to_string())));
                    }
                }
                shutdown.cancel();
                break;
            }
        }
    }

    if !server_done {
        match tokio::time::timeout(
            settings.shutdown_grace + Duration::from_secs(1),
            &mut server_task,
        )
        .await
        {
            Ok(Ok(Ok(()))) => {}
            Ok(Ok(Err(error))) => {
                tracing::error!(%error, "HTTP server failed during shutdown");
                if fatal_error.is_none() {
                    fatal_error = Some(Error::Io(error));
                }
            }
            Ok(Err(error)) => {
                tracing::error!(%error, "HTTP server task failed during shutdown");
            }
            Err(_) => {
                server_task.abort();
                tracing::warn!("server did not stop within the shutdown grace period");
            }
        }
    }

    drop(state);
    drain_task(log_task, "log publisher").await;
    drain_task(event_task, "ban event publisher").await;

    match fatal_error {
        Some(error) => Err(error),
        None => Ok(()),
    }
}

fn log_reload_outcome(outcome: &ReloadOutcome) {
    match outcome {
        ReloadOutcome::Applied(version) => {
            tracing::info!(version, "config reloaded from file");
        }
        ReloadOutcome::AlreadyApplied(version) => {
            tracing::info!(version, "config version already applied; ignoring reload");
        }
        ReloadOutcome::IgnoredLower(version) => {
            tracing::info!(version, "ignoring lower config version from file");
        }
        ReloadOutcome::Rejected { version, errors } => {
            tracing::warn!(?version, errors = ?errors, "config file rejected; keeping previous config");
        }
        ReloadOutcome::Failed(message) => {
            tracing::warn!(%message, "config file reload failed; keeping previous config");
        }
    }
}

async fn drain_task<T>(handle: tokio::task::JoinHandle<T>, name: &'static str) {
    if tokio::time::timeout(Duration::from_secs(1), handle)
        .await
        .is_err()
    {
        tracing::warn!(name = name, "background task did not stop during shutdown");
    }
}

async fn log_sink(mut rx: mpsc::Receiver<LogEntry>) {
    while let Some(entry) = rx.recv().await {
        tracing::info!(
            target: "proxyma::request",
            id = %entry.id,
            org_id = %entry.org_id,
            timestamp = %entry.timestamp,
            client_ip = %entry.client_ip,
            method = %entry.method,
            path = %entry.path,
            status = entry.status,
            upstream = %entry.upstream,
            latency_ms = entry.latency_ms,
            action = entry.action.as_str(),
            rule = %entry.rule,
            config_version = entry.config_version,
            "request completed"
        );
    }
}

async fn event_sink(mut rx: mpsc::Receiver<BanRecord>) {
    while let Some(record) = rx.recv().await {
        tracing::info!(
            target: "proxyma::ban_event",
            ip = %record.ip,
            rule = %record.rule,
            reason = %record.reason,
            "automatic ban created"
        );
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::io::{Seek, Write};

    use serde_json::json;
    use tempfile::NamedTempFile;

    use super::*;
    use crate::upstream_policy::UpstreamPolicyConfig;

    fn policy() -> UpstreamPolicy {
        UpstreamPolicy::new(UpstreamPolicyConfig {
            allow_private_upstreams: true,
            rewrite_localhost: false,
            host_gateway: "host.docker.internal".into(),
            upstream_deny: Vec::new(),
            listen_addr: "127.0.0.1:0".parse().unwrap(),
        })
        .unwrap()
    }

    fn write_envelope(file: &mut NamedTempFile, version: u64) {
        let envelope = json!({
            "version": version,
            "schema_version": 1,
            "config": {
                "routes": [{
                    "id": "local",
                    "match": { "path_prefix": "/" },
                    "upstream": { "url": "http://127.0.0.1:3000" }
                }]
            }
        });
        let file = file.as_file_mut();
        file.set_len(0).unwrap();
        file.rewind().unwrap();
        serde_json::to_writer(&mut *file, &envelope).unwrap();
        file.flush().unwrap();
    }

    fn state(policy: &Arc<UpstreamPolicy>, initial: RuntimeConfig) -> SharedState {
        let client = UpstreamClient::new(
            Arc::clone(policy),
            Duration::from_secs(1),
            Duration::from_secs(30),
        )
        .unwrap();
        let (log_tx, _log_rx) = mpsc::channel(16);
        let (event_tx, _event_rx) = mpsc::channel(16);
        SharedState::new(
            initial,
            SharedStateOptions {
                org_id: "00000000-0000-0000-0000-000000000000".into(),
                rate_limit_capacity: 100,
                ban_cap: 100,
                http_client: client,
                log_tx,
                event_tx,
            },
        )
    }

    #[test]
    fn loads_valid_envelope_from_file() {
        let policy = policy();
        let mut file = NamedTempFile::new().unwrap();
        write_envelope(&mut file, 7);

        let runtime = load_config_file(file.path(), 1_048_576, &policy).unwrap();
        assert_eq!(runtime.version, 7);
        assert_eq!(runtime.routes.len(), 1);
    }

    #[test]
    fn missing_file_is_reported_as_read_error() {
        let policy = policy();
        let missing = std::env::temp_dir().join("proxyma-does-not-exist-config.json");
        let error = load_config_file(&missing, 1_048_576, &policy).unwrap_err();
        assert!(matches!(error, ConfigFileError::Read { .. }));
    }

    #[test]
    fn version_rules_apply_on_reload() {
        let policy = Arc::new(policy());
        let mut file = NamedTempFile::new().unwrap();
        write_envelope(&mut file, 2);
        let initial = load_config_file(file.path(), 1_048_576, &policy).unwrap();
        let state = state(&policy, initial);

        write_envelope(&mut file, 3);
        assert!(matches!(
            apply_config_file(&state, file.path(), 1_048_576, &policy),
            ReloadOutcome::Applied(3)
        ));
        assert_eq!(state.config().version(), 3);

        // Same version is acknowledged normally but not re-applied here.
        assert!(matches!(
            apply_config_file(&state, file.path(), 1_048_576, &policy),
            ReloadOutcome::AlreadyApplied(3)
        ));

        write_envelope(&mut file, 1);
        assert!(matches!(
            apply_config_file(&state, file.path(), 1_048_576, &policy),
            ReloadOutcome::IgnoredLower(1)
        ));
        assert_eq!(state.config().version(), 3);
    }

    #[test]
    fn lower_version_is_ignored_before_validation() {
        let policy = Arc::new(policy());
        let mut file = NamedTempFile::new().unwrap();
        write_envelope(&mut file, 5);
        let initial = load_config_file(file.path(), 1_048_576, &policy).unwrap();
        let state = state(&policy, initial);

        {
            let file = file.as_file_mut();
            file.set_len(0).unwrap();
            file.rewind().unwrap();
            serde_json::to_writer(
                &mut *file,
                &json!({ "version": 4, "schema_version": 1, "config": { "routes": "bad" } }),
            )
            .unwrap();
            file.flush().unwrap();
        }

        assert!(matches!(
            apply_config_file(&state, file.path(), 1_048_576, &policy),
            ReloadOutcome::IgnoredLower(4)
        ));
        assert_eq!(state.config().version(), 5);
    }

    #[test]
    fn invalid_reload_keeps_previous_config() {
        let policy = Arc::new(policy());
        let mut file = NamedTempFile::new().unwrap();
        write_envelope(&mut file, 2);
        let initial = load_config_file(file.path(), 1_048_576, &policy).unwrap();
        let state = state(&policy, initial);

        {
            let file = file.as_file_mut();
            file.set_len(0).unwrap();
            file.rewind().unwrap();
            serde_json::to_writer(
                &mut *file,
                &json!({ "version": 9, "schema_version": 1, "config": { "routes": "bad" } }),
            )
            .unwrap();
            file.flush().unwrap();
        }

        let outcome = apply_config_file(&state, file.path(), 1_048_576, &policy);
        match outcome {
            ReloadOutcome::Rejected { version, errors } => {
                assert_eq!(version, Some(9));
                assert!(!errors.is_empty());
            }
            other => panic!("expected rejection, got {other:?}"),
        }
        assert_eq!(state.config().version(), 2);

        // Settings parsing still accepts the file override without NATS.
        let settings = Settings::from_map(&HashMap::from([
            (
                "PROXYMA_ORG_ID".to_owned(),
                "00000000-0000-0000-0000-000000000000".to_owned(),
            ),
            (
                "PROXYMA_CONFIG_FILE".to_owned(),
                file.path().display().to_string(),
            ),
        ]))
        .unwrap();
        assert!(!settings.nats_enabled());
    }
}
