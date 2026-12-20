//! Request-log publisher: bounded channel to JetStream with ack/retry.

use std::time::Duration;

use bytes::Bytes;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use super::{Subjects, publish_jetstream_once, publish_jetstream_with_retry};
use crate::log_entry::LogEntry;

/// Serializes a log entry, returning `None` if it exceeds the size cap.
pub fn log_payload(entry: &LogEntry) -> Option<Bytes> {
    entry.to_json_bytes().map(Bytes::from)
}

/// Runs the request-log publisher until shutdown. Buffered entries are
/// drained and published best-effort during shutdown.
pub async fn run_log_publisher(
    jetstream: async_nats::jetstream::Context,
    subjects: Subjects,
    mut logs: mpsc::Receiver<LogEntry>,
    shutdown: CancellationToken,
) {
    loop {
        tokio::select! {
            biased;
            _ = shutdown.cancelled() => {
                flush_logs(&jetstream, &subjects, &mut logs).await;
                return;
            }
            entry = logs.recv() => {
                let Some(entry) = entry else { return; };
                let Some(payload) = log_payload(&entry) else {
                    tracing::warn!("request log entry exceeded 8 KiB; dropping");
                    continue;
                };
                let outcome = publish_jetstream_with_retry(
                    &jetstream,
                    subjects.logs(),
                    payload,
                    &shutdown,
                )
                .await;
                if matches!(outcome, super::PublishOutcome::Cancelled) {
                    flush_logs(&jetstream, &subjects, &mut logs).await;
                    return;
                }
            }
        }
    }
}

async fn flush_logs(
    jetstream: &async_nats::jetstream::Context,
    subjects: &Subjects,
    logs: &mut mpsc::Receiver<LogEntry>,
) {
    while let Ok(entry) = logs.try_recv() {
        let Some(payload) = log_payload(&entry) else {
            tracing::warn!("request log entry exceeded 8 KiB during shutdown; dropping");
            continue;
        };
        if let Err(error) = publish_jetstream_once(
            jetstream,
            subjects.logs(),
            payload,
            Duration::from_millis(500),
        )
        .await
        {
            tracing::warn!(%error, "failed to flush request log during shutdown");
        }
    }
}

#[cfg(test)]
mod tests {
    use time::OffsetDateTime;

    use super::*;
    use crate::log_entry::{Action, LogEntryInput};

    #[test]
    fn log_payload_is_compact_contract_json() {
        let entry = LogEntry::new(
            "00000000-0000-0000-0000-000000000000",
            LogEntryInput {
                client_ip: "198.51.100.23".parse().unwrap(),
                method: "GET",
                path: "/api/users?token=secret",
                status: 200,
                upstream: "api",
                latency_ms: 3,
                action: Action::Allowed,
                rule: "",
                config_version: 1,
            },
            OffsetDateTime::now_utc(),
        );
        let payload = log_payload(&entry).unwrap();
        assert!(payload.len() <= crate::log_entry::MAX_LOG_ENTRY_BYTES);
        let value: serde_json::Value = serde_json::from_slice(&payload).unwrap();
        assert_eq!(value["path"], "/api/users");
        assert!(!String::from_utf8_lossy(&payload).contains("secret"));
    }
}
