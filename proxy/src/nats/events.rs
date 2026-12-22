//! Automatic-ban event publisher: bounded channel to JetStream with ack/retry.

use std::time::Duration;

use bytes::Bytes;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use super::{Subjects, publish_jetstream_once, publish_jetstream_with_retry};
use crate::bans::BanRecord;

/// Maximum serialized ban record/event size.
pub const MAX_BAN_RECORD_BYTES: usize = 1024;

/// Serializes a ban event, returning `None` when it exceeds the contract cap.
pub fn event_payload(record: &BanRecord) -> Option<Bytes> {
    let bytes = serde_json::to_vec(record).ok()?;
    (bytes.len() <= MAX_BAN_RECORD_BYTES).then(|| Bytes::from(bytes))
}

/// Runs the automatic-ban event publisher until shutdown.
pub async fn run_event_publisher(
    jetstream: async_nats::jetstream::Context,
    subjects: Subjects,
    mut events: mpsc::Receiver<BanRecord>,
    shutdown: CancellationToken,
) {
    loop {
        tokio::select! {
            biased;
            _ = shutdown.cancelled() => {
                flush_events(&jetstream, &subjects, &mut events).await;
                return;
            }
            record = events.recv() => {
                let Some(record) = record else { return; };
                let Some(payload) = event_payload(&record) else {
                    tracing::warn!(ip = %record.ip, "ban record exceeded 1 KiB; dropping event");
                    continue;
                };
                let outcome = publish_jetstream_with_retry(
                    &jetstream,
                    subjects.ban_events(),
                    payload,
                    &shutdown,
                )
                .await;
                if matches!(outcome, super::PublishOutcome::Cancelled) {
                    flush_events(&jetstream, &subjects, &mut events).await;
                    return;
                }
                tracing::info!(ip = %record.ip, rule = %record.rule, "published automatic-ban event");
            }
        }
    }
}

async fn flush_events(
    jetstream: &async_nats::jetstream::Context,
    subjects: &Subjects,
    events: &mut mpsc::Receiver<BanRecord>,
) {
    while let Ok(record) = events.try_recv() {
        let Some(payload) = event_payload(&record) else {
            tracing::warn!(ip = %record.ip, "ban record exceeded 1 KiB during shutdown; dropping");
            continue;
        };
        if let Err(error) = publish_jetstream_once(
            jetstream,
            subjects.ban_events(),
            payload,
            Duration::from_millis(500),
        )
        .await
        {
            tracing::warn!(%error, ip = %record.ip, "failed to flush ban event during shutdown");
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use time::macros::datetime;

    use super::*;

    #[test]
    fn ban_event_matches_contract_shape_and_fits_limit() {
        let record = BanRecord::auto(
            "198.51.100.23".parse().unwrap(),
            "rate_limit_exceeded",
            "10 rate_limit_exceeded violations in 60s",
            datetime!(2026-10-18 12:00:00 UTC),
            Some(Duration::from_secs(900)),
        );
        let payload = event_payload(&record).unwrap();
        assert!(payload.len() <= MAX_BAN_RECORD_BYTES);
        let value: serde_json::Value = serde_json::from_slice(&payload).unwrap();
        assert_eq!(value["ip"], "198.51.100.23");
        assert_eq!(value["source"], "auto");
        assert_eq!(value["rule"], "rate_limit_exceeded");
        assert_eq!(value["created_at"], "2026-10-18T12:00:00Z");
        assert_eq!(value["expires_at"], "2026-10-18T12:15:00Z");
        assert!(value["created_by"].is_null());
    }
}
