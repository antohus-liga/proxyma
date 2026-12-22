//! NATS connection, JetStream config delivery and control-plane tasks.
//!
//! The wire contract is documented in `docs/nats-contract.md`. This module
//! owns subject construction, connection/credential setup and shared retry
//! helpers; individual tasks live in sibling modules.

pub mod ack;
pub mod bans;
pub mod config;
pub mod events;
pub mod heartbeat;
pub mod logs;

use std::time::Duration;

use async_nats::jetstream::context::PublishError;
use async_nats::{ConnectOptions, Event, Request};
use bytes::Bytes;
use tokio::sync::{mpsc, watch};
use tokio_util::sync::CancellationToken;

use crate::settings::Settings;

/// Stream holding configuration updates.
pub const CONFIG_STREAM: &str = "CONFIG";
/// Key-value bucket holding bans.
pub const BANS_BUCKET: &str = "BANS";

/// Subject names scoped to one organisation.
#[derive(Debug, Clone)]
pub struct Subjects {
    org_id: String,
    config: String,
    config_ack: String,
    logs: String,
    heartbeat: String,
    ban_events: String,
}

impl Subjects {
    /// Builds the exact subject names for `org_id`.
    pub fn new(org_id: &str) -> Self {
        Self {
            org_id: org_id.to_owned(),
            config: format!("org.{org_id}.config"),
            config_ack: format!("org.{org_id}.config.ack"),
            logs: format!("org.{org_id}.logs"),
            heartbeat: format!("org.{org_id}.heartbeat"),
            ban_events: format!("org.{org_id}.events.ban"),
        }
    }

    /// Organisation UUID used in the subjects.
    pub fn org_id(&self) -> &str {
        &self.org_id
    }

    /// Config update subject consumed by the proxy.
    pub fn config(&self) -> &str {
        &self.config
    }

    /// Config acknowledgement subject published by the proxy.
    pub fn config_ack(&self) -> &str {
        &self.config_ack
    }

    /// Request log subject published by the proxy.
    pub fn logs(&self) -> &str {
        &self.logs
    }

    /// Heartbeat subject published by the proxy.
    pub fn heartbeat(&self) -> &str {
        &self.heartbeat
    }

    /// Automatic-ban event subject published by the proxy.
    pub fn ban_events(&self) -> &str {
        &self.ban_events
    }
}

/// Readiness signal used by startup gating.
pub type ReadySender = watch::Sender<bool>;

/// Marks a startup stage ready.
pub fn mark_ready(sender: &ReadySender) {
    if !*sender.borrow() {
        let _ = sender.send(true);
    }
}

/// Waits for a readiness flag, the shutdown signal, or cancellation.
pub async fn wait_ready(ready: &mut watch::Receiver<bool>, shutdown: &CancellationToken) -> bool {
    if *ready.borrow() {
        return true;
    }
    loop {
        tokio::select! {
            _ = shutdown.cancelled() => return false,
            result = ready.changed() => {
                if result.is_err() || *ready.borrow() {
                    return *ready.borrow();
                }
            }
        }
    }
}

/// Failure setting up NATS connection options.
#[derive(Debug, thiserror::Error)]
pub enum NatsSetupError {
    /// Credentials file could not be read.
    #[error("failed to read NATS credentials file `{}`: {source}", path.display())]
    CredentialsRead {
        /// Path that failed to read.
        path: std::path::PathBuf,
        /// Underlying I/O error.
        source: std::io::Error,
    },
    /// Credentials could not be parsed.
    #[error("invalid NATS credentials: {0}")]
    Credentials(String),
    /// Connect options could not be built.
    #[error("could not configure NATS client: {0}")]
    Options(String),
}

/// Credentials loaded once at startup, never logged.
pub enum LoadedCredentials {
    /// Contents of a credentials file.
    File(String),
    /// Inline credentials from an environment variable.
    Inline(String),
}

impl std::fmt::Debug for LoadedCredentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("<redacted>")
    }
}

impl LoadedCredentials {
    fn expose(&self) -> &str {
        match self {
            Self::File(value) | Self::Inline(value) => value,
        }
    }
}

/// Reads the configured credentials once. File credentials win over inline.
pub fn load_credentials(settings: &Settings) -> Result<Option<LoadedCredentials>, NatsSetupError> {
    if let Some(path) = &settings.nats_creds_file {
        let contents =
            std::fs::read_to_string(path).map_err(|source| NatsSetupError::CredentialsRead {
                path: path.clone(),
                source,
            })?;
        return Ok(Some(LoadedCredentials::File(contents)));
    }
    Ok(settings
        .nats_creds
        .as_ref()
        .map(|secret| LoadedCredentials::Inline(secret.expose_secret().to_owned())))
}

/// Builds connection options for one connection attempt.
pub fn connect_options(
    settings: &Settings,
    credentials: Option<&LoadedCredentials>,
    events_tx: mpsc::UnboundedSender<Event>,
) -> Result<ConnectOptions, NatsSetupError> {
    let mut options = ConnectOptions::new()
        .name("proxyma-proxy")
        .custom_inbox_prefix(&settings.inbox_prefix)
        .require_tls(settings.nats_tls_required)
        .max_reconnects(None)
        .connection_timeout(Duration::from_secs(5))
        .request_timeout(Some(Duration::from_secs(5)))
        .event_callback(move |event| {
            if matches!(
                event,
                Event::Connected | Event::Disconnected | Event::Closed
            ) {
                let _ = events_tx.send(event);
            }
            async {}
        });

    if let Some(ca) = &settings.nats_ca_file {
        options = options.add_root_certificates(ca.clone());
    }
    if let Some(credentials) = credentials {
        options = options
            .credentials(credentials.expose())
            .map_err(|error| NatsSetupError::Credentials(error.to_string()))?;
    }
    Ok(options)
}

/// Connects to NATS, retrying with backoff until success or shutdown.
pub async fn connect_with_retry(
    settings: &Settings,
    credentials: Option<&LoadedCredentials>,
    events_tx: mpsc::UnboundedSender<Event>,
    shutdown: &CancellationToken,
) -> Result<Option<async_nats::Client>, NatsSetupError> {
    let Some(url) = settings.nats_url.as_deref() else {
        return Err(NatsSetupError::Options(
            "PROXYMA_NATS_URL is not configured".to_owned(),
        ));
    };
    let mut delay = Duration::from_millis(100);
    let mut attempt = 0u64;
    loop {
        if shutdown.is_cancelled() {
            return Ok(None);
        }
        attempt += 1;
        let options = connect_options(settings, credentials, events_tx.clone())?;
        let result = tokio::select! {
            _ = shutdown.cancelled() => return Ok(None),
            result = options.connect(url) => result,
        };
        match result {
            Ok(client) => {
                tracing::info!(attempt, "connected to NATS");
                return Ok(Some(client));
            }
            Err(error) => {
                tracing::warn!(attempt, %error, retry_in_ms = delay.as_millis(), "NATS connection failed; retrying");
                tokio::select! {
                    _ = shutdown.cancelled() => return Ok(None),
                    _ = tokio::time::sleep(delay) => {}
                }
                delay = (delay * 2).min(Duration::from_secs(5));
            }
        }
    }
}

/// Watches async-nats connection events and increments a reconnection
/// generation on each reconnect after the initial connection.
pub async fn reconnect_supervisor(
    mut events: mpsc::UnboundedReceiver<Event>,
    reconnect_tx: watch::Sender<u64>,
    shutdown: CancellationToken,
) -> Result<(), String> {
    let mut saw_initial_connect = false;
    loop {
        tokio::select! {
            _ = shutdown.cancelled() => return Ok(()),
            event = events.recv() => {
                let Some(event) = event else { return Ok(()); };
                match event {
                    Event::Connected => {
                        if !saw_initial_connect {
                            saw_initial_connect = true;
                            tracing::info!("NATS connection established");
                        } else {
                            reconnect_tx.send_modify(|generation| *generation += 1);
                            tracing::info!(
                                generation = *reconnect_tx.borrow(),
                                "NATS reconnected; resyncing state"
                            );
                        }
                    }
                    Event::Disconnected => {
                        tracing::warn!("NATS disconnected; keeping current config and retrying");
                    }
                    Event::Closed => {
                        return Err("NATS connection closed unexpectedly".to_owned());
                    }
                    _ => {}
                }
            }
        }
    }
}

/// Result of a cancellable JetStream publish-with-ack retry loop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PublishOutcome {
    /// Publish ack received.
    Published,
    /// Cancelled before the ack arrived.
    Cancelled,
}

/// Publishes to JetStream and waits for the publish ack, retrying with
/// exponential backoff until it succeeds or `shutdown` is cancelled.
pub async fn publish_jetstream_with_retry(
    jetstream: &async_nats::jetstream::Context,
    subject: &str,
    payload: Bytes,
    shutdown: &CancellationToken,
) -> PublishOutcome {
    let mut delay = Duration::from_millis(50);
    loop {
        if shutdown.is_cancelled() {
            return PublishOutcome::Cancelled;
        }
        let publish = async {
            let ack = jetstream
                .publish(subject.to_owned(), payload.clone())
                .await?;
            ack.await?;
            Ok::<(), PublishError>(())
        };
        let result = tokio::select! {
            _ = shutdown.cancelled() => return PublishOutcome::Cancelled,
            result = publish => result,
        };
        match result {
            Ok(()) => return PublishOutcome::Published,
            Err(error) => {
                tracing::warn!(%error, subject, retry_in_ms = delay.as_millis(), "JetStream publish failed; retrying");
                tokio::select! {
                    _ = shutdown.cancelled() => return PublishOutcome::Cancelled,
                    _ = tokio::time::sleep(delay) => {}
                }
                delay = (delay * 2).min(Duration::from_secs(5));
            }
        }
    }
}

/// Performs a single best-effort JetStream publish with ack bounded by
/// `timeout`. Used to flush buffered entries during shutdown.
pub async fn publish_jetstream_once(
    jetstream: &async_nats::jetstream::Context,
    subject: &str,
    payload: Bytes,
    timeout: Duration,
) -> Result<(), PublishError> {
    let publish = async {
        let ack = jetstream.publish(subject.to_owned(), payload).await?;
        ack.await?;
        Ok(())
    };
    tokio::time::timeout(timeout, publish)
        .await
        .unwrap_or_else(|_| {
            Err(PublishError::new(
                async_nats::jetstream::context::PublishErrorKind::TimedOut,
            ))
        })
}

/// Subject-scoped Direct Get of the latest retained message on `subject`.
///
/// Uses `$JS.API.DIRECT.GET.<stream>.<subject>` so permissions can be scoped
/// to the organisation's config subject without granting stream-wide reads.
pub async fn direct_get_latest(
    client: &async_nats::Client,
    stream: &str,
    subject: &str,
) -> Result<Bytes, String> {
    let api_subject = format!("$JS.API.DIRECT.GET.{stream}.{subject}");
    let response = client
        .send_request(api_subject, Request::new())
        .await
        .map_err(|error| format!("direct get request failed: {error}"))?;
    if let Some(status) = response.status {
        if status == async_nats::StatusCode::NOT_FOUND {
            return Err("no retained config message found".to_owned());
        }
        let description = response
            .description
            .as_deref()
            .unwrap_or("direct get failed");
        return Err(format!(
            "direct get returned status {status}: {description}"
        ));
    }
    Ok(response.payload)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subjects_are_org_scoped() {
        let subjects = Subjects::new("00000000-0000-0000-0000-000000000001");
        assert_eq!(
            subjects.config(),
            "org.00000000-0000-0000-0000-000000000001.config"
        );
        assert_eq!(
            subjects.config_ack(),
            "org.00000000-0000-0000-0000-000000000001.config.ack"
        );
        assert_eq!(
            subjects.logs(),
            "org.00000000-0000-0000-0000-000000000001.logs"
        );
        assert_eq!(
            subjects.heartbeat(),
            "org.00000000-0000-0000-0000-000000000001.heartbeat"
        );
        assert_eq!(
            subjects.ban_events(),
            "org.00000000-0000-0000-0000-000000000001.events.ban"
        );
    }

    #[test]
    fn credentials_debug_is_redacted() {
        let credentials = LoadedCredentials::Inline("secret-value".to_owned());
        assert_eq!(format!("{credentials:?}"), "<redacted>");
    }
}
