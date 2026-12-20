//! Durable config consumer, startup fetch and version handling.
//!
//! The backend owns the durable consumer. This task binds to it, reads the
//! latest retained message with a subject-scoped Direct Get, applies version
//! rules and JetStream-acks messages from the consumer. It retries transient
//! failures forever and only exits on shutdown.

use std::sync::Arc;
use std::time::Duration;

use async_nats::jetstream::consumer::pull;
use async_nats::jetstream::{self, Message};
use bytes::Bytes;
use futures_util::{FutureExt, StreamExt};
use tokio::sync::{mpsc, watch};
use tokio_util::sync::CancellationToken;

use super::ack::{ConfigAck, enqueue_ack};
use super::{CONFIG_STREAM, ReadySender, Subjects, direct_get_latest, mark_ready};
use crate::config::compile::compile;
use crate::config::runtime::VersionDecision;
use crate::config::validate::{ValidationError, validate_envelope_bytes};
use crate::settings::Settings;
use crate::state::SharedState;
use crate::upstream_policy::UpstreamPolicy;

/// Result of evaluating one config payload (or a batch's highest version).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigOutcome {
    /// Envelope version could not be read; no app-level ack is possible.
    Malformed(Vec<ValidationError>),
    /// Incoming version was lower than the running config; ignore it.
    Lower(u64),
    /// Version is running (either just applied or equal and re-acknowledged).
    Applied(u64),
    /// Version was rejected; the previous config stays active.
    Rejected {
        /// Version being rejected.
        version: u64,
        /// Validation or compilation errors.
        errors: Vec<ValidationError>,
    },
}

impl ConfigOutcome {
    /// App-level ack to publish, if the version could be read.
    pub fn app_ack(&self) -> Option<ConfigAck> {
        match self {
            Self::Applied(version) => Some(ConfigAck::applied(*version)),
            Self::Rejected { version, errors } => {
                Some(ConfigAck::rejected(*version, errors.clone()))
            }
            Self::Malformed(_) | Self::Lower(_) => None,
        }
    }
}

/// Validates, compiles and installs config payloads with version rules.
pub struct ConfigProcessor {
    state: Arc<SharedState>,
    policy: Arc<UpstreamPolicy>,
    max_bytes: usize,
    loaded: bool,
}

impl ConfigProcessor {
    /// Creates a processor for a state that has not applied a real config yet.
    pub fn new(state: Arc<SharedState>, policy: Arc<UpstreamPolicy>, max_bytes: usize) -> Self {
        Self {
            state,
            policy,
            max_bytes,
            loaded: false,
        }
    }

    /// Whether a valid config has been applied.
    pub fn loaded(&self) -> bool {
        self.loaded
    }

    /// Applies one payload according to the version rules.
    pub fn process_payload(&mut self, payload: &[u8]) -> ConfigOutcome {
        let Some(version) = version_hint(payload) else {
            let errors = validate_envelope_bytes(payload, self.max_bytes, &self.policy)
                .err()
                .map(|failure| failure.errors)
                .unwrap_or_default();
            return ConfigOutcome::Malformed(errors);
        };

        if self.loaded {
            match self.state.config().decide(version) {
                VersionDecision::Lower => return ConfigOutcome::Lower(version),
                VersionDecision::Equal => return ConfigOutcome::Applied(version),
                VersionDecision::Higher => {}
            }
        }

        let envelope = match validate_envelope_bytes(payload, self.max_bytes, &self.policy) {
            Ok(envelope) => envelope,
            Err(failure) => {
                return ConfigOutcome::Rejected {
                    version: failure.version.unwrap_or(version),
                    errors: failure.errors,
                };
            }
        };

        let compiled = match compile(envelope.version, &envelope.config, &self.policy) {
            Ok(compiled) => compiled,
            Err(errors) => {
                return ConfigOutcome::Rejected {
                    version: envelope.version,
                    errors,
                };
            }
        };

        self.state.install_config(compiled);
        self.loaded = true;
        ConfigOutcome::Applied(envelope.version)
    }

    /// Applies a drained consumer batch: only the highest readable version is
    /// validated and applied.
    pub fn process_batch(&mut self, payloads: &[Bytes]) -> ConfigOutcome {
        let Some(highest) = payloads
            .iter()
            .filter_map(|payload| version_hint(payload))
            .max()
        else {
            return self.process_payload(payloads.first().map(Bytes::as_ref).unwrap_or(&[]));
        };
        let payload = payloads
            .iter()
            .rev()
            .find(|payload| version_hint(payload) == Some(highest))
            .expect("highest version came from this batch");
        self.process_payload(payload)
    }
}

fn version_hint(bytes: &[u8]) -> Option<u64> {
    serde_json::from_slice::<serde_json::Value>(bytes)
        .ok()?
        .get("version")?
        .as_u64()
}

/// Runs the config consumer task until shutdown.
#[allow(clippy::too_many_arguments)]
pub async fn run_config_task(
    settings: Arc<Settings>,
    client: async_nats::Client,
    jetstream: jetstream::Context,
    state: Arc<SharedState>,
    policy: Arc<UpstreamPolicy>,
    ack_tx: mpsc::Sender<ConfigAck>,
    ready_tx: ReadySender,
    mut reconnect_rx: watch::Receiver<u64>,
    shutdown: CancellationToken,
) -> Result<(), String> {
    let subjects = Subjects::new(&settings.org_id);
    let mut processor = ConfigProcessor::new(state, policy, settings.max_config_bytes);
    let mut delay = Duration::from_millis(100);

    loop {
        if shutdown.is_cancelled() {
            return Ok(());
        }
        // Mark the current reconnect generation as seen before starting a
        // session; a reconnect during setup makes `changed()` fire immediately.
        reconnect_rx.borrow_and_update();
        match run_session(
            &settings,
            &client,
            &jetstream,
            &subjects,
            &mut processor,
            &ack_tx,
            &ready_tx,
            &mut reconnect_rx,
            &shutdown,
        )
        .await
        {
            SessionEnd::Stopped => return Ok(()),
            SessionEnd::Reconnect => {
                delay = Duration::from_millis(100);
                tracing::info!("NATS reconnected; rebinding config consumer");
            }
            SessionEnd::Retry(message) => {
                tracing::warn!(%message, retry_in_ms = delay.as_millis(), "config consumer unavailable; retrying");
                tokio::select! {
                    _ = shutdown.cancelled() => return Ok(()),
                    _ = tokio::time::sleep(delay) => {}
                }
                delay = (delay * 2).min(Duration::from_secs(5));
            }
        }
    }
}

enum SessionEnd {
    Stopped,
    Reconnect,
    Retry(String),
}

#[allow(clippy::too_many_arguments)]
async fn run_session(
    settings: &Settings,
    client: &async_nats::Client,
    jetstream: &jetstream::Context,
    subjects: &Subjects,
    processor: &mut ConfigProcessor,
    ack_tx: &mpsc::Sender<ConfigAck>,
    ready_tx: &ReadySender,
    reconnect_rx: &mut watch::Receiver<u64>,
    shutdown: &CancellationToken,
) -> SessionEnd {
    let stream = match jetstream.get_stream(CONFIG_STREAM).await {
        Ok(stream) => stream,
        Err(error) => {
            return SessionEnd::Retry(format!("failed to bind stream `{CONFIG_STREAM}`: {error}"));
        }
    };
    let consumer = match stream
        .get_consumer::<pull::Config>(&settings.config_consumer)
        .await
    {
        Ok(consumer) => consumer,
        Err(error) => {
            return SessionEnd::Retry(format!(
                "failed to bind backend-owned config consumer `{}`: {error}",
                settings.config_consumer
            ));
        }
    };

    let latest = match direct_get_latest(client, CONFIG_STREAM, subjects.config()).await {
        Ok(latest) => latest,
        Err(error) => {
            return SessionEnd::Retry(format!("failed to read latest config: {error}"));
        }
    };

    let outcome = processor.process_payload(&latest);
    record_outcome(outcome, ack_tx, ready_tx, "startup/reconnect fetch");

    let mut messages = match consumer.messages().await {
        Ok(messages) => messages,
        Err(error) => {
            return SessionEnd::Retry(format!("failed to start config consumer messages: {error}"));
        }
    };

    loop {
        let first = tokio::select! {
            _ = shutdown.cancelled() => return SessionEnd::Stopped,
            changed = reconnect_rx.changed() => {
                return if changed.is_err() {
                    SessionEnd::Retry("NATS reconnect monitor closed".to_owned())
                } else {
                    SessionEnd::Reconnect
                };
            }
            next = messages.next() => next,
        };

        let Some(first) = first else {
            return SessionEnd::Retry("config consumer message stream ended".to_owned());
        };
        let first = match first {
            Ok(message) => message,
            Err(error) => {
                return SessionEnd::Retry(format!("config consumer stream error: {error}"));
            }
        };

        // `max_ack_pending: 1` normally delivers one message at a time, but
        // drain anything already buffered so queued versions coalesce.
        let mut batch: Vec<Message> = vec![first];
        let mut buffered_error = None;
        loop {
            match messages.next().now_or_never() {
                Some(Some(Ok(message))) => batch.push(message),
                Some(Some(Err(error))) => {
                    buffered_error = Some(format!("config consumer stream error: {error}"));
                    break;
                }
                Some(None) => {
                    buffered_error = Some("config consumer message stream ended".to_owned());
                    break;
                }
                None => break,
            }
        }

        let payloads: Vec<Bytes> = batch
            .iter()
            .map(|message| message.payload.clone())
            .collect();
        let outcome = processor.process_batch(&payloads);

        for message in &batch {
            if let Err(error) = message.ack().await {
                tracing::warn!(%error, "failed to JetStream-ack config message");
            }
        }
        record_outcome(outcome, ack_tx, ready_tx, "config consumer");

        if let Some(error) = buffered_error {
            return SessionEnd::Retry(error);
        }
    }
}

fn record_outcome(
    outcome: ConfigOutcome,
    ack_tx: &mpsc::Sender<ConfigAck>,
    ready_tx: &ReadySender,
    source: &'static str,
) {
    match &outcome {
        ConfigOutcome::Malformed(errors) => {
            tracing::warn!(
                source,
                ?errors,
                "config envelope has no readable version; ignoring"
            );
        }
        ConfigOutcome::Lower(version) => {
            tracing::info!(source, version, "ignoring lower config version");
        }
        ConfigOutcome::Applied(version) => {
            tracing::info!(source, version, "config applied");
            mark_ready(ready_tx);
        }
        ConfigOutcome::Rejected { version, errors } => {
            tracing::warn!(
                source,
                version,
                ?errors,
                "config rejected; keeping previous config"
            );
        }
    }
    if let Some(ack) = outcome.app_ack() {
        enqueue_ack(ack_tx, ack);
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use tokio::sync::mpsc;

    use super::*;
    use crate::config::compile::RuntimeConfig;
    use crate::http::client::UpstreamClient;
    use crate::settings::Settings;
    use crate::state::SharedStateOptions;
    use crate::upstream_policy::UpstreamPolicyConfig;

    fn policy() -> Arc<UpstreamPolicy> {
        Arc::new(
            UpstreamPolicy::new(UpstreamPolicyConfig {
                allow_private_upstreams: true,
                rewrite_localhost: false,
                host_gateway: "host.docker.internal".into(),
                upstream_deny: Vec::new(),
                listen_addr: "127.0.0.1:0".parse().unwrap(),
            })
            .unwrap(),
        )
    }

    fn state(policy: &Arc<UpstreamPolicy>) -> Arc<SharedState> {
        let initial: RuntimeConfig =
            compile(0, &crate::config::model::Config::default(), policy).unwrap();
        let client = UpstreamClient::new(
            Arc::clone(policy),
            Duration::from_secs(1),
            Duration::from_secs(30),
        )
        .unwrap();
        let (log_tx, _log_rx) = mpsc::channel(8);
        let (event_tx, _event_rx) = mpsc::channel(8);
        Arc::new(SharedState::new(
            initial,
            SharedStateOptions {
                org_id: "00000000-0000-0000-0000-000000000000".into(),
                rate_limit_capacity: 16,
                ban_cap: 16,
                http_client: client,
                log_tx,
                event_tx,
            },
        ))
    }

    fn envelope(version: u64, routes: serde_json::Value) -> Bytes {
        Bytes::from(
            serde_json::to_vec(&json!({
                "version": version,
                "schema_version": 1,
                "config": { "routes": routes }
            }))
            .unwrap(),
        )
    }

    fn route(id: &str) -> serde_json::Value {
        json!({
            "id": id,
            "match": { "path_prefix": "/" },
            "upstream": { "url": "http://127.0.0.1:3000" }
        })
    }

    #[test]
    fn applies_higher_valid_versions_and_reacks_equal() {
        let policy = policy();
        let state = state(&policy);
        let mut processor = ConfigProcessor::new(Arc::clone(&state), policy, 1_048_576);

        assert_eq!(
            processor.process_payload(&envelope(7, json!([route("api")]))),
            ConfigOutcome::Applied(7)
        );
        assert_eq!(state.config().version(), 7);
        assert!(processor.loaded());

        assert_eq!(
            processor.process_payload(&envelope(7, json!([route("other")]))),
            ConfigOutcome::Applied(7)
        );
        assert_eq!(state.config().version(), 7);
        assert_eq!(state.config().load().routes[0].id, "api");
    }

    #[test]
    fn lower_versions_are_ignored_before_validation() {
        let policy = policy();
        let state = state(&policy);
        let mut processor = ConfigProcessor::new(Arc::clone(&state), policy, 1_048_576);
        processor.process_payload(&envelope(5, json!([route("api")])));

        let invalid_lower = Bytes::from(
            json!({ "version": 4, "schema_version": 1, "config": { "routes": "bad" } }).to_string(),
        );
        assert_eq!(
            processor.process_payload(&invalid_lower),
            ConfigOutcome::Lower(4)
        );
        assert_eq!(state.config().version(), 5);
    }

    #[test]
    fn rejects_invalid_higher_versions_and_keeps_previous() {
        let policy = policy();
        let state = state(&policy);
        let mut processor = ConfigProcessor::new(Arc::clone(&state), policy, 1_048_576);
        processor.process_payload(&envelope(2, json!([route("api")])));

        let outcome = processor.process_payload(&envelope(
            8,
            json!([{
                "id": "bad id",
                "match": { "path_prefix": "/" },
                "upstream": { "url": "http://127.0.0.1:3000" }
            }]),
        ));
        match &outcome {
            ConfigOutcome::Rejected { version, errors } => {
                assert_eq!(*version, 8);
                assert!(!errors.is_empty());
                assert_eq!(outcome_ack_version(&outcome), Some(8));
            }
            other => panic!("expected rejection, got {other:?}"),
        }
        assert_eq!(state.config().version(), 2);
    }

    fn outcome_ack_version(outcome: &ConfigOutcome) -> Option<u64> {
        outcome.app_ack().map(|ack| ack.version)
    }

    #[test]
    fn envelope_errors_use_empty_pointer_in_rejected_ack() {
        let policy = policy();
        let state = state(&policy);
        let mut processor = ConfigProcessor::new(Arc::clone(&state), policy, 1_048_576);
        let payload =
            Bytes::from(json!({ "version": 9, "schema_version": 2, "config": {} }).to_string());
        let outcome = processor.process_payload(&payload);
        match outcome {
            ConfigOutcome::Rejected { version, errors } => {
                assert_eq!(version, 9);
                assert_eq!(errors[0].path, "");
            }
            other => panic!("expected rejection, got {other:?}"),
        }
    }

    #[test]
    fn batch_applies_only_highest_version() {
        let policy = policy();
        let state = state(&policy);
        let mut processor = ConfigProcessor::new(Arc::clone(&state), policy, 1_048_576);
        let payloads = vec![
            envelope(3, json!([route("three")])),
            envelope(5, json!([route("five")])),
            envelope(4, json!([route("four")])),
        ];
        assert_eq!(
            processor.process_batch(&payloads),
            ConfigOutcome::Applied(5)
        );
        assert_eq!(state.config().version(), 5);
        assert_eq!(state.config().load().routes[0].id, "five");
    }

    #[test]
    fn unreadable_version_is_malformed_without_app_ack() {
        let policy = policy();
        let state = state(&policy);
        let mut processor = ConfigProcessor::new(state, policy, 1_048_576);
        let outcome = processor.process_payload(b"not json");
        assert!(matches!(outcome, ConfigOutcome::Malformed(_)));
        assert!(outcome.app_ack().is_none());
    }

    #[test]
    fn settings_default_consumer_name_is_org_scoped() {
        let map = std::collections::HashMap::from([
            (
                "PROXYMA_ORG_ID".to_owned(),
                "00000000-0000-0000-0000-000000000000".to_owned(),
            ),
            (
                "PROXYMA_NATS_URL".to_owned(),
                "nats://127.0.0.1:4222".to_owned(),
            ),
        ]);
        let settings = Settings::from_map(&map).unwrap();
        assert_eq!(
            settings.config_consumer,
            "config_00000000-0000-0000-0000-000000000000"
        );
    }
}
