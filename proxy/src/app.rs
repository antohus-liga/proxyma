//! Process wiring: settings, telemetry, config sources, NATS tasks, signals
//! and server supervision.
//!
//! Standalone file mode runs without NATS. When NATS is configured the proxy
//! loads config and bans before binding its listener, keeps serving through
//! NATS outages, and treats unexpected background task exits as fatal.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use thiserror::Error;
use tokio::sync::{mpsc, watch};
use tokio::task::{JoinHandle, JoinSet};
use tokio_util::sync::CancellationToken;

use crate::bans::BanRecord;
use crate::config::compile::{RuntimeConfig, compile};
use crate::config::model::{Config, ConfigEnvelope};
use crate::config::runtime::VersionDecision;
use crate::config::validate::{ValidationError, ValidationFailure, validate_envelope_bytes};
use crate::error::{Error, Result};
use crate::http::client::UpstreamClient;
use crate::http::server::Server;
use crate::log_entry::LogEntry;
use crate::nats::ack::{self, ConfigAck};
use crate::nats::bans::{run_ban_sweeper, run_bans_task};
use crate::nats::config::run_config_task;
use crate::nats::events::run_event_publisher;
use crate::nats::heartbeat::run_heartbeat;
use crate::nats::logs::run_log_publisher;
use crate::nats::{
    Subjects, connect_with_retry, load_credentials, reconnect_supervisor, wait_ready,
};
use crate::settings::Settings;
use crate::state::{SharedState, SharedStateOptions};
use crate::telemetry;
use crate::upstream_policy::UpstreamPolicy;

type TaskResult = std::result::Result<(), String>;
type NamedTask = (String, TaskResult);
type InjectedTask = Pin<Box<dyn Future<Output = Result<()>> + Send + 'static>>;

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

    let shutdown = CancellationToken::new();
    let signal_shutdown = shutdown.clone();
    let mut sigterm = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    let mut sigint = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt())?;
    let mut sighup = if settings.config_file.is_some() {
        Some(tokio::signal::unix::signal(
            tokio::signal::unix::SignalKind::hangup(),
        )?)
    } else {
        None
    };
    let (reload_tx, reload_rx) = mpsc::channel(1);

    tokio::spawn(async move {
        loop {
            tokio::select! {
                result = sigterm.recv() => {
                    if result.is_some() {
                        tracing::info!("SIGTERM received; shutting down");
                        signal_shutdown.cancel();
                    }
                }
                result = sigint.recv() => {
                    if result.is_some() {
                        tracing::info!("SIGINT received; shutting down");
                        signal_shutdown.cancel();
                    }
                }
                _ = async {
                    match &mut sighup {
                        Some(signal) => { signal.recv().await; }
                        None => std::future::pending::<()>().await,
                    }
                } => {
                    tracing::info!("SIGHUP received; reloading config file");
                    let _ = reload_tx.try_send(());
                }
            }
        }
    });

    run_inner(settings, shutdown, Some(reload_rx), None).await
}

/// Runs the proxy with an externally controlled shutdown token.
///
/// Intended for integration tests so process wiring and supervision can be
/// exercised without sending OS signals. Does not initialise tracing.
pub async fn run_with_shutdown(settings: Settings, shutdown: CancellationToken) -> Result<()> {
    run_inner(Arc::new(settings), shutdown, None, None).await
}

/// Runs the proxy with an externally controlled shutdown token and one
/// additional supervised background task.
///
/// Intended for testing failure supervision: any early exit from the injected
/// task, including a successful return, is treated as an unexpected background
/// task exit. Does not initialise tracing.
#[doc(hidden)]
pub async fn run_with_shutdown_and_task<F>(
    settings: Settings,
    shutdown: CancellationToken,
    task: F,
) -> Result<()>
where
    F: Future<Output = Result<()>> + Send + 'static,
{
    run_inner(Arc::new(settings), shutdown, None, Some(Box::pin(task))).await
}

async fn run_inner(
    settings: Arc<Settings>,
    shutdown: CancellationToken,
    mut reload_rx: Option<mpsc::Receiver<()>>,
    injected_task: Option<InjectedTask>,
) -> Result<()> {
    let policy = Arc::new(UpstreamPolicy::from_settings(&settings)?);
    let http_client = UpstreamClient::new(
        Arc::clone(&policy),
        settings.header_read_timeout,
        settings.client_idle_timeout,
    )?;

    let initial_config = match &settings.config_file {
        Some(path) => {
            let config = load_config_file(path, settings.max_config_bytes, &policy)
                .map_err(|error| Error::ConfigFile(error.to_string()))?;
            tracing::info!(
                version = config.version,
                org_id = %settings.org_id,
                "loaded config file"
            );
            config
        }
        None => compile(0, &Config::default(), &policy).map_err(|errors| {
            Error::ConfigFile(format!("default config failed to compile: {errors:?}"))
        })?,
    };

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

    let app_shutdown = shutdown.child_token();
    let bg_shutdown = CancellationToken::new();
    let mut tasks: JoinSet<NamedTask> = JoinSet::new();
    let mut fatal_error: Option<Error> = None;

    let nats_connected = if settings.nats_enabled() {
        let credentials =
            load_credentials(&settings).map_err(|error| Error::Nats(error.to_string()))?;
        let (events_tx, events_rx) = mpsc::unbounded_channel();
        match connect_with_retry(&settings, credentials.as_ref(), events_tx, &app_shutdown)
            .await
            .map_err(|error| Error::Nats(error.to_string()))?
        {
            Some(client) => Some((client, events_rx)),
            None => {
                drop(state);
                return Ok(());
            }
        }
    } else {
        None
    };

    let (config_ready_tx, mut config_ready_rx) = watch::channel(settings.config_file.is_some());
    let (bans_ready_tx, mut bans_ready_rx) = watch::channel(!settings.nats_enabled());
    let mut nats_runtime: Option<(async_nats::Client, async_nats::jetstream::Context, Subjects)> =
        None;

    if let Some((client, events_rx)) = nats_connected {
        let jetstream = async_nats::jetstream::new(client.clone());
        let subjects = Subjects::new(&settings.org_id);
        let (reconnect_tx, reconnect_rx) = watch::channel(0u64);

        spawn_named(&mut tasks, "NATS reconnect supervisor", {
            let shutdown = bg_shutdown.clone();
            async move { reconnect_supervisor(events_rx, reconnect_tx, shutdown).await }
        });
        spawn_named(&mut tasks, "log publisher", {
            let jetstream = jetstream.clone();
            let subjects = subjects.clone();
            let shutdown = bg_shutdown.clone();
            async move {
                run_log_publisher(jetstream, subjects, log_rx, shutdown).await;
                Ok(())
            }
        });
        spawn_named(&mut tasks, "ban event publisher", {
            let jetstream = jetstream.clone();
            let subjects = subjects.clone();
            let shutdown = bg_shutdown.clone();
            async move {
                run_event_publisher(jetstream, subjects, event_rx, shutdown).await;
                Ok(())
            }
        });

        if settings.config_file.is_none() {
            let (ack_tx, ack_rx) = mpsc::channel::<ConfigAck>(64);
            let config_reconnect = reconnect_rx.clone();
            spawn_named(&mut tasks, "config ack publisher", {
                let jetstream = jetstream.clone();
                let subjects = subjects.clone();
                let shutdown = bg_shutdown.clone();
                async move {
                    ack::run_ack_publisher(jetstream, subjects, ack_rx, shutdown).await;
                    Ok(())
                }
            });
            spawn_named(&mut tasks, "config consumer", {
                let settings = Arc::clone(&settings);
                let client = client.clone();
                let jetstream = jetstream.clone();
                let state = Arc::clone(&state);
                let policy = Arc::clone(&policy);
                let shutdown = bg_shutdown.clone();
                async move {
                    run_config_task(
                        settings,
                        client,
                        jetstream,
                        state,
                        policy,
                        ack_tx,
                        config_ready_tx,
                        config_reconnect,
                        shutdown,
                    )
                    .await
                }
            });
        } else {
            drop(config_ready_tx);
        }

        spawn_named(&mut tasks, "bans KV watcher", {
            let jetstream = jetstream.clone();
            let client = client.clone();
            let org_id = settings.org_id.clone();
            let state = Arc::clone(&state);
            let shutdown = bg_shutdown.clone();
            async move {
                run_bans_task(
                    jetstream,
                    client,
                    org_id,
                    state,
                    bans_ready_tx,
                    reconnect_rx,
                    shutdown,
                )
                .await
            }
        });
        spawn_named(&mut tasks, "ban sweeper", {
            let state = Arc::clone(&state);
            let interval = settings.ban_sweep_interval;
            let shutdown = bg_shutdown.clone();
            async move {
                run_ban_sweeper(state, interval, shutdown).await;
                Ok(())
            }
        });

        nats_runtime = Some((client, jetstream, subjects));
    } else {
        drop(config_ready_tx);
        drop(bans_ready_tx);
        spawn_named(&mut tasks, "log sink", async move {
            log_sink(log_rx).await;
            Ok(())
        });
        spawn_named(&mut tasks, "ban event sink", async move {
            event_sink(event_rx).await;
            Ok(())
        });
    }

    if let Some(task) = injected_task {
        spawn_named(&mut tasks, "injected test task", async move {
            task.await.map_err(|error| error.to_string())
        });
    }

    // Startup gating: wait until config and bans are loaded, a task fails, or
    // shutdown is requested.
    match wait_for_ready(
        &mut config_ready_rx,
        &mut bans_ready_rx,
        &mut tasks,
        &app_shutdown,
    )
    .await
    {
        Ok(true) => {}
        Ok(false) => {}
        Err(error) => {
            tracing::error!(%error, "background task failed during startup");
            fatal_error = Some(error);
            app_shutdown.cancel();
        }
    }

    let mut server_task: Option<JoinHandle<std::io::Result<()>>> = None;
    if fatal_error.is_none() && !app_shutdown.is_cancelled() {
        match Server::bind(Arc::clone(&settings), Arc::clone(&state)).await {
            Ok(server) => {
                let addr = server.local_addr()?;
                tracing::info!(%addr, "proxy listening");
                let server_shutdown = app_shutdown.clone();
                server_task = Some(tokio::spawn(
                    async move { server.run(server_shutdown).await },
                ));

                if let Some((client, _, subjects)) = &nats_runtime {
                    spawn_named(&mut tasks, "heartbeat publisher", {
                        let client = client.clone();
                        let subject = subjects.heartbeat().to_owned();
                        let state = Arc::clone(&state);
                        let interval = settings.heartbeat_interval;
                        let shutdown = bg_shutdown.clone();
                        async move {
                            run_heartbeat(client, subject, state, interval, shutdown).await;
                            Ok(())
                        }
                    });
                }
            }
            Err(error) => {
                tracing::error!(%error, "failed to bind HTTP listener");
                fatal_error = Some(Error::Io(error));
                app_shutdown.cancel();
            }
        }
    }

    let mut server_finish_result = None;

    if fatal_error.is_none()
        && !app_shutdown.is_cancelled()
        && let Some(handle) = server_task.as_mut()
    {
        loop {
            tokio::select! {
                _ = app_shutdown.cancelled() => break,
                _ = reload_signal(&mut reload_rx) => {
                    if reload_rx.as_ref().is_some_and(|rx| rx.is_closed()) {
                        reload_rx = None;
                        continue;
                    }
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
                joined = tasks.join_next(), if !tasks.is_empty() => {
                    if let Some(joined) = joined
                        && !bg_shutdown.is_cancelled()
                        && let Some(error) = unexpected_task_failure(joined)
                    {
                        tracing::error!(%error, "background task failed; shutting down");
                        fatal_error = Some(error);
                        app_shutdown.cancel();
                        break;
                    }
                }
                result = &mut *handle => {
                    server_finish_result = Some(result);
                    break;
                }
            }
        }
    }

    if let Some(result) = server_finish_result.take() {
        server_task = None;
        match result {
            Ok(Ok(())) => {
                if !app_shutdown.is_cancelled() {
                    let error = Error::Background(
                        "HTTP server exited unexpectedly while still running".to_owned(),
                    );
                    tracing::error!(%error, "HTTP server stopped unexpectedly");
                    fatal_error = Some(error);
                    app_shutdown.cancel();
                }
            }
            Ok(Err(error)) => {
                tracing::error!(%error, "HTTP server failed");
                if fatal_error.is_none() {
                    fatal_error = Some(Error::Io(error));
                }
                app_shutdown.cancel();
            }
            Err(error) => {
                let error = Error::Background(format!("HTTP server task failed: {error}"));
                tracing::error!(%error, "HTTP server task failed");
                if fatal_error.is_none() {
                    fatal_error = Some(error);
                }
                app_shutdown.cancel();
            }
        }
    }

    // Two-phase shutdown: stop accepting/draining HTTP first, keeping
    // background publishers alive so in-flight request logs can be emitted.
    app_shutdown.cancel();
    if let Some(mut handle) = server_task.take() {
        match tokio::time::timeout(
            settings.shutdown_grace + Duration::from_secs(1),
            &mut handle,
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
                handle.abort();
                tracing::warn!("server did not stop within the shutdown grace period");
            }
        }
    }

    bg_shutdown.cancel();
    drop(nats_runtime);
    drop(state);
    drain_background_tasks(&mut tasks, Duration::from_secs(5)).await;

    match fatal_error {
        Some(error) => Err(error),
        None => Ok(()),
    }
}

fn spawn_named<F>(tasks: &mut JoinSet<NamedTask>, name: &'static str, future: F)
where
    F: Future<Output = TaskResult> + Send + 'static,
{
    tasks.spawn(async move { (name.to_owned(), future.await) });
}

fn unexpected_task_failure(
    joined: std::result::Result<NamedTask, tokio::task::JoinError>,
) -> Option<Error> {
    match joined {
        Ok((name, Ok(()))) => Some(Error::Background(format!(
            "background task `{name}` exited unexpectedly"
        ))),
        Ok((name, Err(message))) => Some(Error::Background(format!(
            "background task `{name}` failed: {message}"
        ))),
        Err(error) => Some(Error::Background(format!(
            "background task join failed: {error}"
        ))),
    }
}

async fn wait_for_ready(
    config_ready: &mut watch::Receiver<bool>,
    bans_ready: &mut watch::Receiver<bool>,
    tasks: &mut JoinSet<NamedTask>,
    shutdown: &CancellationToken,
) -> Result<bool> {
    loop {
        let waiting_config = !*config_ready.borrow();
        let waiting_bans = !*bans_ready.borrow();
        if !waiting_config && !waiting_bans {
            return Ok(true);
        }
        tokio::select! {
            _ = shutdown.cancelled() => return Ok(false),
            ready = wait_ready(config_ready, shutdown), if waiting_config => {
                if !ready {
                    if shutdown.is_cancelled() {
                        return Ok(false);
                    }
                    return Err(Error::Background(
                        "config readiness task exited before config was loaded".to_owned(),
                    ));
                }
            }
            ready = wait_ready(bans_ready, shutdown), if waiting_bans => {
                if !ready {
                    if shutdown.is_cancelled() {
                        return Ok(false);
                    }
                    return Err(Error::Background(
                        "bans readiness task exited before bans were loaded".to_owned(),
                    ));
                }
            }
            joined = tasks.join_next(), if !tasks.is_empty() => {
                if shutdown.is_cancelled() {
                    return Ok(false);
                }
                if let Some(joined) = joined
                    && let Some(error) = unexpected_task_failure(joined)
                {
                    return Err(error);
                }
            }
        }
    }
}

async fn reload_signal(rx: &mut Option<mpsc::Receiver<()>>) {
    match rx {
        Some(rx) => {
            let _ = rx.recv().await;
        }
        None => std::future::pending::<()>().await,
    }
}

async fn drain_background_tasks(tasks: &mut JoinSet<NamedTask>, limit: Duration) {
    let started = tokio::time::Instant::now();
    while let Some(remaining) = limit.checked_sub(started.elapsed())
        && !remaining.is_zero()
    {
        match tokio::time::timeout(remaining, tasks.join_next()).await {
            Ok(Some(Ok((name, Ok(()))))) => {
                tracing::debug!(task = %name, "background task stopped");
            }
            Ok(Some(Ok((name, Err(message))))) => {
                tracing::warn!(task = %name, %message, "background task failed during shutdown");
            }
            Ok(Some(Err(error))) => {
                tracing::warn!(%error, "background task join failed during shutdown");
            }
            Ok(None) => break,
            Err(_) => {
                tracing::warn!(
                    "background tasks did not stop within {} ms; aborting",
                    limit.as_millis()
                );
                break;
            }
        }
    }
    if !tasks.is_empty() {
        tasks.abort_all();
        while tasks.join_next().await.is_some() {}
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
