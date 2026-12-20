//! `BANS` key-value loading, live watch, resync and expiry sweep.
//!
//! Bans live in a per-org key range inside the `BANS` JetStream KV bucket.
//! Startup uses an ordered ephemeral consumer with `last_per_subject` so the
//! current ban set is loaded before serving traffic. Reconnects recreate that
//! consumer and apply history onto the existing in-memory set; local automatic
//! bans are never discarded just because they are not in KV yet.

use std::net::IpAddr;
use std::sync::Arc;
use std::time::Duration;

use async_nats::HeaderMap;
use async_nats::jetstream::consumer::push::OrderedConfig;
use async_nats::jetstream::consumer::{DeliverPolicy, ReplayPolicy};
use futures_util::StreamExt;
use time::OffsetDateTime;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use super::events::MAX_BAN_RECORD_BYTES;
use super::{BANS_BUCKET, ReadySender, mark_ready};
use crate::bans::{BanRecord, BanStore, PutOutcome};
use crate::client_ip::canonical_ip;
use crate::state::SharedState;

const KV_OPERATION_HEADER: &str = "KV-Operation";

/// Operation carried by a KV stream message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KvOperation {
    /// Insert or replace a record.
    Put,
    /// Delete marker for one key.
    Delete,
    /// Purge marker for one key.
    Purge,
}

/// Outcome of applying one KV stream message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KvUpdateOutcome {
    /// A new active ban was inserted from a Put.
    Inserted,
    /// An active ban was replaced from a Put.
    Replaced,
    /// A Put record was already expired and ignored.
    Expired,
    /// A Delete/Purge removed an existing ban.
    Deleted,
    /// A Delete/Purge found no entry or record was ignored.
    NoOp,
    /// Subject was outside this org's prefix or had a malformed key.
    IgnoredKey,
    /// Put payload was malformed, non-UTF-8, or exceeded 1 KiB.
    MalformedRecord,
}

/// Encodes the KV key for an org and IP (`<org>.<ip>` with `:` → `_`).
pub fn ban_key(org_id: &str, ip: IpAddr) -> String {
    let ip = canonical_ip(ip);
    format!("{org_id}.{}", ip.to_string().replace(':', "_"))
}

/// Decodes the IP suffix of a KV key (`2001_db8__1` → `2001:db8::1`).
pub fn decode_key_ip(suffix: &str) -> Option<IpAddr> {
    if suffix.is_empty() {
        return None;
    }
    suffix.replace('_', ":").parse().ok()
}

/// Decodes a KV ban record, enforcing UTF-8, JSON shape and the 1 KiB cap.
pub fn decode_ban_record(payload: &[u8]) -> Result<BanRecord, String> {
    if payload.len() > MAX_BAN_RECORD_BYTES {
        return Err(format!(
            "ban record exceeds {MAX_BAN_RECORD_BYTES} bytes ({} bytes)",
            payload.len()
        ));
    }
    if std::str::from_utf8(payload).is_err() {
        return Err("ban record is not valid UTF-8".to_owned());
    }
    serde_json::from_slice::<BanRecord>(payload)
        .map_err(|error| format!("malformed ban record: {error}"))
}

/// Reads the KV operation headers from a raw stream message.
pub fn kv_operation(headers: Option<&HeaderMap>) -> KvOperation {
    match headers
        .and_then(|headers| headers.get(KV_OPERATION_HEADER))
        .map(|value| value.as_str())
    {
        Some("DEL") => KvOperation::Delete,
        Some("PURGE") => KvOperation::Purge,
        _ => KvOperation::Put,
    }
}

/// Applies one raw KV message onto `store`, preserving all existing entries
/// not referenced by the message.
pub fn apply_kv_update(
    store: &BanStore,
    org_prefix: &str,
    subject: &str,
    operation: KvOperation,
    payload: &[u8],
    now: OffsetDateTime,
) -> KvUpdateOutcome {
    let Some(suffix) = subject.strip_prefix(org_prefix) else {
        return KvUpdateOutcome::IgnoredKey;
    };
    if suffix.is_empty() || suffix.contains(['*', '>', ' ', '\t', '\r', '\n']) {
        return KvUpdateOutcome::IgnoredKey;
    }
    match operation {
        KvOperation::Put => match decode_ban_record(payload) {
            Ok(record) => match store.apply_put(record, now) {
                PutOutcome::Inserted => KvUpdateOutcome::Inserted,
                PutOutcome::Replaced => KvUpdateOutcome::Replaced,
                PutOutcome::Expired => KvUpdateOutcome::Expired,
            },
            Err(_) => KvUpdateOutcome::MalformedRecord,
        },
        KvOperation::Delete | KvOperation::Purge => {
            let Some(ip) = decode_key_ip(suffix) else {
                return KvUpdateOutcome::IgnoredKey;
            };
            if store.apply_delete(ip).is_some() {
                KvUpdateOutcome::Deleted
            } else {
                KvUpdateOutcome::NoOp
            }
        }
    }
}

/// Runs the bans KV watcher and resyncer until shutdown.
pub async fn run_bans_task(
    jetstream: async_nats::jetstream::Context,
    client: async_nats::Client,
    org_id: String,
    state: Arc<SharedState>,
    ready_tx: ReadySender,
    mut reconnect_rx: watch::Receiver<u64>,
    shutdown: CancellationToken,
) -> Result<(), String> {
    let subject_prefix = format!("$KV.{BANS_BUCKET}.{org_id}.");
    let filter_subject = format!("{subject_prefix}>");
    let mut delay = Duration::from_millis(100);

    loop {
        if shutdown.is_cancelled() {
            return Ok(());
        }
        reconnect_rx.borrow_and_update();
        match run_bans_session(
            &jetstream,
            &client,
            &subject_prefix,
            &filter_subject,
            &state,
            &ready_tx,
            &mut reconnect_rx,
            &shutdown,
        )
        .await
        {
            BansSessionEnd::Stopped => return Ok(()),
            BansSessionEnd::Reconnect => {
                delay = Duration::from_millis(100);
                tracing::info!("NATS reconnected; resyncing bans KV onto existing set");
            }
            BansSessionEnd::Retry(message) => {
                tracing::warn!(%message, retry_in_ms = delay.as_millis(), "BANS KV unavailable; retrying");
                tokio::select! {
                    _ = shutdown.cancelled() => return Ok(()),
                    _ = tokio::time::sleep(delay) => {}
                }
                delay = (delay * 2).min(Duration::from_secs(5));
            }
        }
    }
}

enum BansSessionEnd {
    Stopped,
    Reconnect,
    Retry(String),
}

#[allow(clippy::too_many_arguments)]
async fn run_bans_session(
    jetstream: &async_nats::jetstream::Context,
    client: &async_nats::Client,
    subject_prefix: &str,
    filter_subject: &str,
    state: &Arc<SharedState>,
    ready_tx: &ReadySender,
    reconnect_rx: &mut watch::Receiver<u64>,
    shutdown: &CancellationToken,
) -> BansSessionEnd {
    let bucket = match jetstream.get_key_value(BANS_BUCKET).await {
        Ok(bucket) => bucket,
        Err(error) => return BansSessionEnd::Retry(format!("failed to open BANS bucket: {error}")),
    };

    let consumer = match bucket
        .stream
        .create_consumer(OrderedConfig {
            deliver_subject: client.new_inbox(),
            description: Some("proxyma bans watcher".to_owned()),
            filter_subject: filter_subject.to_owned(),
            deliver_policy: DeliverPolicy::LastPerSubject,
            replay_policy: ReplayPolicy::Instant,
            ..Default::default()
        })
        .await
    {
        Ok(consumer) => consumer,
        Err(error) => {
            return BansSessionEnd::Retry(format!("failed to create bans KV consumer: {error}"));
        }
    };

    let mut initial_remaining = consumer.cached_info().num_pending;
    let already_ready = initial_remaining == 0;
    if already_ready {
        mark_ready(ready_tx);
    }

    let mut messages = match consumer.messages().await {
        Ok(messages) => messages,
        Err(error) => {
            return BansSessionEnd::Retry(format!("failed to watch bans KV messages: {error}"));
        }
    };

    loop {
        let next = tokio::select! {
            _ = shutdown.cancelled() => return BansSessionEnd::Stopped,
            changed = reconnect_rx.changed() => {
                return if changed.is_err() {
                    BansSessionEnd::Retry("NATS reconnect monitor closed".to_owned())
                } else {
                    BansSessionEnd::Reconnect
                };
            }
            next = messages.next() => next,
        };

        let message = match next {
            Some(Ok(message)) => message,
            Some(Err(error)) => {
                return BansSessionEnd::Retry(format!("bans KV watch error: {error}"));
            }
            None => return BansSessionEnd::Retry("bans KV watch ended".to_owned()),
        };

        let operation = kv_operation(message.headers.as_ref());
        let outcome = apply_kv_update(
            state.bans(),
            subject_prefix,
            message.subject.as_str(),
            operation,
            &message.payload,
            OffsetDateTime::now_utc(),
        );
        log_update(outcome, message.subject.as_str());

        if initial_remaining > 0 {
            initial_remaining -= 1;
            if initial_remaining == 0 {
                mark_ready(ready_tx);
            }
        }
    }
}

fn log_update(outcome: KvUpdateOutcome, subject: &str) {
    match outcome {
        KvUpdateOutcome::Inserted | KvUpdateOutcome::Replaced | KvUpdateOutcome::Deleted => {
            tracing::info!(?outcome, subject, "bans KV applied");
        }
        KvUpdateOutcome::Expired | KvUpdateOutcome::NoOp => {
            tracing::debug!(?outcome, subject, "bans KV update ignored");
        }
        KvUpdateOutcome::IgnoredKey => {
            tracing::warn!(
                subject,
                "ignoring bans KV update with invalid org-scoped key"
            );
        }
        KvUpdateOutcome::MalformedRecord => {
            tracing::warn!(subject, "ignoring malformed bans KV record");
        }
    }
}

/// Sweeps expired bans every `interval` until shutdown.
pub async fn run_ban_sweeper(
    state: Arc<SharedState>,
    interval: Duration,
    shutdown: CancellationToken,
) {
    let mut ticker = tokio::time::interval_at(tokio::time::Instant::now() + interval, interval);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            _ = shutdown.cancelled() => return,
            _ = ticker.tick() => {
                let removed = state.bans().sweep_expired(OffsetDateTime::now_utc());
                if removed > 0 {
                    tracing::info!(removed, "swept expired bans");
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use time::macros::datetime;

    use super::*;
    use crate::bans::BanSource;

    const ORG: &str = "00000000-0000-0000-0000-000000000001";
    const PREFIX: &str = "$KV.BANS.00000000-0000-0000-0000-000000000001.";

    fn record(ip: &str) -> String {
        serde_json::json!({
            "ip": ip,
            "source": "manual",
            "reason": "abuse",
            "rule": "manual",
            "created_by": "user-1",
            "created_at": "2026-10-18T12:00:00Z",
            "expires_at": "2026-10-18T13:00:00Z"
        })
        .to_string()
    }

    #[test]
    fn encodes_and_decodes_kv_keys() {
        let v4: IpAddr = "198.51.100.23".parse().unwrap();
        let v6: IpAddr = "2001:db8::1".parse().unwrap();
        assert_eq!(ban_key(ORG, v4), format!("{ORG}.198.51.100.23"));
        assert_eq!(ban_key(ORG, v6), format!("{ORG}.2001_db8__1"));
        assert_eq!(decode_key_ip("198.51.100.23"), Some(v4));
        assert_eq!(decode_key_ip("2001_db8__1"), Some(v6));
        assert_eq!(decode_key_ip("not-an-ip"), None);
    }

    #[test]
    fn rejects_oversized_and_malformed_records() {
        assert!(decode_ban_record(b"not json").is_err());
        let huge = serde_json::json!({
            "ip": "198.51.100.23",
            "source": "manual",
            "reason": "x".repeat(MAX_BAN_RECORD_BYTES),
            "rule": "manual",
            "created_by": "u",
            "created_at": "2026-10-18T12:00:00Z",
            "expires_at": null
        });
        assert!(decode_ban_record(huge.to_string().as_bytes()).is_err());
        assert!(decode_ban_record(record("198.51.100.23").as_bytes()).is_ok());
    }

    #[test]
    fn put_delete_and_malformed_apply_onto_existing_set() {
        let now = datetime!(2026-10-18 12:00:00 UTC);
        let store = BanStore::new(100);
        let subject = format!("{PREFIX}198.51.100.23");

        assert_eq!(
            apply_kv_update(
                &store,
                PREFIX,
                &subject,
                KvOperation::Put,
                record("198.51.100.23").as_bytes(),
                now,
            ),
            KvUpdateOutcome::Inserted
        );
        assert!(store.is_banned("198.51.100.23".parse().unwrap(), now));
        assert_eq!(
            store
                .active_ban("198.51.100.23".parse().unwrap(), now)
                .unwrap()
                .source,
            BanSource::Manual
        );

        // A malformed record is ignored and does not remove existing bans.
        assert_eq!(
            apply_kv_update(&store, PREFIX, &subject, KvOperation::Put, b"{bad", now,),
            KvUpdateOutcome::MalformedRecord
        );
        assert!(store.is_banned("198.51.100.23".parse().unwrap(), now));

        assert_eq!(
            apply_kv_update(&store, PREFIX, &subject, KvOperation::Delete, b"", now),
            KvUpdateOutcome::Deleted
        );
        assert!(!store.is_banned("198.51.100.23".parse().unwrap(), now));
    }

    #[test]
    fn kv_update_supports_ipv6_purge_and_org_scoping() {
        let now = datetime!(2026-10-18 12:00:00 UTC);
        let store = BanStore::new(100);
        let subject = format!("{PREFIX}2001_db8__1");
        assert_eq!(
            apply_kv_update(
                &store,
                PREFIX,
                &subject,
                KvOperation::Put,
                record("2001:db8::1").as_bytes(),
                now,
            ),
            KvUpdateOutcome::Inserted
        );
        assert!(store.is_banned("2001:db8::1".parse().unwrap(), now));
        assert_eq!(
            apply_kv_update(&store, PREFIX, &subject, KvOperation::Purge, b"", now),
            KvUpdateOutcome::Deleted
        );
        assert_eq!(
            apply_kv_update(
                &store,
                PREFIX,
                "$KV.BANS.other-org.198.51.100.1",
                KvOperation::Delete,
                b"",
                now,
            ),
            KvUpdateOutcome::IgnoredKey
        );
    }

    #[test]
    fn expired_put_is_ignored() {
        let now = datetime!(2026-10-18 12:00:00 UTC);
        let later = now + time::Duration::hours(2);
        let store = BanStore::new(100);
        let subject = format!("{PREFIX}198.51.100.23");
        assert_eq!(
            apply_kv_update(
                &store,
                PREFIX,
                &subject,
                KvOperation::Put,
                record("198.51.100.23").as_bytes(),
                later,
            ),
            KvUpdateOutcome::Expired
        );
        assert!(!store.is_banned("198.51.100.23".parse().unwrap(), later));
    }
}
