//! Config acknowledgement encoding and publication.

use bytes::Bytes;
use serde::Serialize;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use super::{Subjects, publish_jetstream_with_retry};
use crate::config::validate::ValidationError;

/// Maximum serialized config acknowledgement size.
pub const MAX_ACK_BYTES: usize = 8 * 1024;

/// Result field in a config acknowledgement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AckStatus {
    /// The config was validated, compiled and installed.
    Applied,
    /// The config failed validation or compilation.
    Rejected,
}

impl AckStatus {
    fn as_str(self) -> &'static str {
        match self {
            Self::Applied => "applied",
            Self::Rejected => "rejected",
        }
    }
}

/// Application-level config acknowledgement published by the proxy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigAck {
    /// Config version being acknowledged.
    pub version: u64,
    /// Applied or rejected.
    pub status: AckStatus,
    /// Validation errors for rejected configs.
    pub errors: Vec<ValidationError>,
}

impl ConfigAck {
    /// Acknowledgement for an applied config.
    pub fn applied(version: u64) -> Self {
        Self {
            version,
            status: AckStatus::Applied,
            errors: Vec::new(),
        }
    }

    /// Acknowledgement for a rejected config.
    pub fn rejected(version: u64, errors: Vec<ValidationError>) -> Self {
        Self {
            version,
            status: AckStatus::Rejected,
            errors,
        }
    }

    /// Serializes the ack, truncating the error list to fit in [`MAX_ACK_BYTES`].
    ///
    /// Returns the encoded bytes and whether errors were dropped.
    pub fn encode(&self) -> (Bytes, bool) {
        #[derive(Serialize)]
        struct Applied<'a> {
            version: u64,
            status: &'a str,
        }
        #[derive(Serialize)]
        struct Rejected<'a> {
            version: u64,
            status: &'a str,
            errors: &'a [ValidationError],
        }

        match self.status {
            AckStatus::Applied => {
                let bytes = serde_json::to_vec(&Applied {
                    version: self.version,
                    status: self.status.as_str(),
                })
                .unwrap_or_else(|_| b"{}".to_vec());
                (Bytes::from(bytes), false)
            }
            AckStatus::Rejected => {
                let mut errors = self.errors.clone();
                let mut truncated = false;
                loop {
                    let bytes = serde_json::to_vec(&Rejected {
                        version: self.version,
                        status: self.status.as_str(),
                        errors: &errors,
                    })
                    .unwrap_or_else(|_| b"{}".to_vec());
                    if bytes.len() <= MAX_ACK_BYTES {
                        return (Bytes::from(bytes), truncated);
                    }
                    if errors.is_empty() {
                        return (Bytes::from(bytes), truncated);
                    }
                    errors.pop();
                    truncated = true;
                }
            }
        }
    }
}

/// Runs the bounded config-ack publisher task.
pub async fn run_ack_publisher(
    jetstream: async_nats::jetstream::Context,
    subjects: Subjects,
    mut acknowledgements: mpsc::Receiver<ConfigAck>,
    shutdown: CancellationToken,
) {
    loop {
        tokio::select! {
            _ = shutdown.cancelled() => return,
            ack = acknowledgements.recv() => {
                let Some(ack) = ack else { return; };
                let (payload, truncated) = ack.encode();
                if truncated {
                    tracing::warn!(
                        version = ack.version,
                        "config rejection ack exceeded 8 KiB; truncated error list"
                    );
                }
                let outcome = publish_jetstream_with_retry(
                    &jetstream,
                    subjects.config_ack(),
                    payload,
                    &shutdown,
                )
                .await;
                if matches!(outcome, super::PublishOutcome::Published) {
                    tracing::info!(
                        version = ack.version,
                        status = ack.status.as_str(),
                        "published config acknowledgement"
                    );
                }
            }
        }
    }
}

/// Enqueues an acknowledgement without blocking the config path.
pub fn enqueue_ack(sender: &mpsc::Sender<ConfigAck>, ack: ConfigAck) {
    if let Err(error) = sender.try_send(ack) {
        match error {
            mpsc::error::TrySendError::Full(ack) => {
                tracing::warn!(
                    version = ack.version,
                    "config ack queue is full; dropping acknowledgement"
                );
            }
            mpsc::error::TrySendError::Closed(ack) => {
                tracing::warn!(
                    version = ack.version,
                    "config ack publisher is closed; dropping acknowledgement"
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::Value;

    use super::*;

    #[test]
    fn encodes_applied_ack_shape() {
        let (bytes, truncated) = ConfigAck::applied(7).encode();
        assert!(!truncated);
        let value: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(
            value,
            serde_json::json!({ "version": 7, "status": "applied" })
        );
        assert!(value.get("errors").is_none());
    }

    #[test]
    fn encodes_rejected_ack_with_json_pointers() {
        let ack = ConfigAck::rejected(
            8,
            vec![
                ValidationError::new("/routes/0/id", "route id must match"),
                ValidationError::new("", "unsupported schema_version"),
            ],
        );
        let (bytes, truncated) = ack.encode();
        assert!(!truncated);
        let value: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(
            value,
            serde_json::json!({
                "version": 8,
                "status": "rejected",
                "errors": [
                    { "path": "/routes/0/id", "message": "route id must match" },
                    { "path": "", "message": "unsupported schema_version" }
                ]
            })
        );
    }

    #[test]
    fn truncates_error_list_to_ack_limit() {
        let errors = (0..200)
            .map(|index| ValidationError::new(format!("/routes/{index}/id"), "x".repeat(120)))
            .collect();
        let ack = ConfigAck::rejected(9, errors);
        let (bytes, truncated) = ack.encode();
        assert!(truncated);
        assert!(bytes.len() <= MAX_ACK_BYTES);
        let value: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(value["version"], 9);
        assert_eq!(value["status"], "rejected");
        assert!(!value["errors"].as_array().unwrap().is_empty());
    }
}
