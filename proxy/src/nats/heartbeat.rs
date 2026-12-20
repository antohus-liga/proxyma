//! Plain NATS liveness heartbeats.

use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use tokio_util::sync::CancellationToken;

use crate::state::SharedState;

/// Maximum encoded heartbeat payload size.
pub const MAX_HEARTBEAT_BYTES: usize = 256;

/// Encodes the heartbeat payload from `docs/nats-contract.md`.
pub fn heartbeat_payload(config_version: u64, uptime_seconds: u64) -> Bytes {
    #[derive(serde::Serialize)]
    struct Heartbeat {
        config_version: u64,
        uptime_seconds: u64,
    }
    let bytes = serde_json::to_vec(&Heartbeat {
        config_version,
        uptime_seconds,
    })
    .expect("heartbeat payload is serializable");
    debug_assert!(bytes.len() <= MAX_HEARTBEAT_BYTES);
    Bytes::from(bytes)
}

/// Publishes heartbeats every `interval` until cancellation.
pub async fn run_heartbeat(
    client: async_nats::Client,
    subject: String,
    state: Arc<SharedState>,
    interval: Duration,
    shutdown: CancellationToken,
) {
    let mut ticker = tokio::time::interval(interval);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            _ = shutdown.cancelled() => return,
            _ = ticker.tick() => {
                let payload = heartbeat_payload(
                    state.config().version(),
                    state.uptime().as_secs(),
                );
                match client.publish(subject.clone(), payload).await {
                    Ok(()) => {}
                    Err(error) => {
                        tracing::debug!(%error, "heartbeat publish failed");
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::Value;

    use super::*;

    #[test]
    fn heartbeat_has_contract_shape_and_fits_limit() {
        let payload = heartbeat_payload(7, 123);
        assert!(payload.len() <= MAX_HEARTBEAT_BYTES);
        let value: Value = serde_json::from_slice(&payload).unwrap();
        assert_eq!(
            value,
            serde_json::json!({ "config_version": 7, "uptime_seconds": 123 })
        );
    }
}
