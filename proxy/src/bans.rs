//! In-memory ban enforcement and KV resynchronisation.
//!
//! Bans are state, separate from the config snapshot. The store uses an
//! explicit map so an active ban cannot be silently evicted; expiry is checked
//! on every lookup and a periodic sweep removes stale entries.

use std::net::IpAddr;
use std::sync::Mutex;

use dashmap::DashMap;
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

use crate::client_ip::canonical_ip;

/// Where a ban originated.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BanSource {
    /// Created by an auto-block rule.
    Auto,
    /// Created manually by a user or operator.
    Manual,
}

/// Ban record stored in the `BANS` KV bucket, logged in events and mirrored in
/// the proxy's in-memory ban set.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BanRecord {
    /// Single IPv4 or IPv6 address.
    pub ip: IpAddr,
    /// Whether the ban came from auto-block or a manual action.
    pub source: BanSource,
    /// Human-readable reason.
    pub reason: String,
    /// Triggering rule (`rate_limit_exceeded`, `malicious_request`, or a manual rule).
    pub rule: String,
    /// User id for manual bans, `None` for automatic bans.
    pub created_by: Option<String>,
    /// RFC3339 creation timestamp.
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    /// RFC3339 expiry timestamp, or `None` for a permanent ban.
    #[serde(default, with = "time::serde::rfc3339::option")]
    pub expires_at: Option<OffsetDateTime>,
}

impl BanRecord {
    /// Creates an automatic ban record.
    pub fn auto(
        ip: IpAddr,
        rule: impl Into<String>,
        reason: impl Into<String>,
        now: OffsetDateTime,
        ban_duration: Option<std::time::Duration>,
    ) -> Self {
        Self {
            ip: canonical_ip(ip),
            source: BanSource::Auto,
            reason: reason.into(),
            rule: rule.into(),
            created_by: None,
            created_at: now,
            expires_at: ban_duration.map(|duration| now + duration),
        }
    }

    /// Returns whether the ban is still active at `now`.
    pub fn is_active(&self, now: OffsetDateTime) -> bool {
        self.expires_at.is_none_or(|expiry| expiry > now)
    }

    fn canonicalized(mut self) -> Self {
        self.ip = canonical_ip(self.ip);
        self
    }
}

/// Outcome of inserting an automatic ban.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AutoInsertOutcome {
    /// A new ban was inserted and should be reported to the backend.
    Inserted,
    /// The IP already had an active ban; no new event is needed.
    AlreadyBanned,
    /// The active-ban cap is full; auto-block stops creating new bans.
    CapReached,
}

/// Outcome of applying a ban record from the `BANS` KV bucket.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PutOutcome {
    /// A new ban was added.
    Inserted,
    /// An existing ban for the same IP was replaced.
    Replaced,
    /// The record was already expired and was ignored.
    Expired,
}

/// Thread-safe in-memory ban set with a strict auto-ban cap.
pub struct BanStore {
    bans: DashMap<IpAddr, BanRecord>,
    cap: usize,
    auto_insert_lock: Mutex<()>,
}

impl BanStore {
    /// Creates an empty store with the maximum active ban count.
    pub fn new(cap: usize) -> Self {
        Self {
            bans: DashMap::new(),
            cap,
            auto_insert_lock: Mutex::new(()),
        }
    }

    /// Returns whether `ip` has an active ban at `now`.
    ///
    /// Expired entries are removed lazily on lookup, so expiry takes effect at
    /// the exact timestamp even if the sweep task has not run.
    pub fn is_banned(&self, ip: IpAddr, now: OffsetDateTime) -> bool {
        let ip = canonical_ip(ip);
        let active = self
            .bans
            .get(&ip)
            .is_some_and(|record| record.is_active(now));
        if active {
            true
        } else {
            self.bans.remove_if(&ip, |_, record| !record.is_active(now));
            false
        }
    }

    /// Returns a copy of the active ban for `ip`, if any.
    pub fn active_ban(&self, ip: IpAddr, now: OffsetDateTime) -> Option<BanRecord> {
        let ip = canonical_ip(ip);
        let record = self.bans.get(&ip).map(|record| record.clone());
        match record {
            Some(record) if record.is_active(now) => Some(record),
            Some(_) => {
                self.bans.remove_if(&ip, |_, record| !record.is_active(now));
                None
            }
            None => None,
        }
    }

    /// Inserts an automatic ban if the IP is not already actively banned and
    /// the active-ban cap has room.
    ///
    /// Manual and KV-sourced bans bypass the automatic cap because the backend
    /// owns the API-level cap check.
    pub fn insert_auto(&self, record: BanRecord, now: OffsetDateTime) -> AutoInsertOutcome {
        let record = record.canonicalized();
        let ip = record.ip;
        let _guard = self
            .auto_insert_lock
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());

        if self.is_banned(ip, now) {
            return AutoInsertOutcome::AlreadyBanned;
        }
        if self.bans.len() >= self.cap {
            self.sweep_expired(now);
            if self.bans.len() >= self.cap {
                return AutoInsertOutcome::CapReached;
            }
        }

        self.bans.insert(ip, record);
        AutoInsertOutcome::Inserted
    }

    /// Applies a `Put` from the `BANS` KV bucket.
    ///
    /// Expired records are ignored so a stale replay cannot unban a currently
    /// enforced local automatic ban.
    pub fn apply_put(&self, record: BanRecord, now: OffsetDateTime) -> PutOutcome {
        if !record.is_active(now) {
            return PutOutcome::Expired;
        }
        let record = record.canonicalized();
        let ip = record.ip;
        match self.bans.insert(ip, record) {
            Some(_) => PutOutcome::Replaced,
            None => PutOutcome::Inserted,
        }
    }

    /// Applies a KV delete or manual unban for `ip`.
    pub fn apply_delete(&self, ip: IpAddr) -> Option<BanRecord> {
        self.bans
            .remove(&canonical_ip(ip))
            .map(|(_, record)| record)
    }

    /// Removes every ban, matching a KV purge for this organisation's prefix.
    pub fn clear(&self) {
        self.bans.clear();
    }

    /// Removes expired entries and returns how many were removed.
    pub fn sweep_expired(&self, now: OffsetDateTime) -> usize {
        let before = self.bans.len();
        self.bans.retain(|_, record| record.is_active(now));
        before.saturating_sub(self.bans.len())
    }

    /// Number of records currently stored, including not-yet-swept expired
    /// entries. Use `sweep_expired` or `is_banned` for active enforcement.
    pub fn stored_len(&self) -> usize {
        self.bans.len()
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use time::macros::datetime;

    use super::*;

    fn auto_record(ip: &str, now: OffsetDateTime, ban_seconds: Option<u64>) -> BanRecord {
        BanRecord::auto(
            ip.parse().unwrap(),
            "rate_limit_exceeded",
            "10 violations in 60s",
            now,
            ban_seconds.map(Duration::from_secs),
        )
    }

    fn manual_record(ip: &str, now: OffsetDateTime) -> BanRecord {
        BanRecord {
            ip: ip.parse().unwrap(),
            source: BanSource::Manual,
            reason: "abuse".to_owned(),
            rule: "manual".to_owned(),
            created_by: Some("user-1".to_owned()),
            created_at: now,
            expires_at: None,
        }
    }

    #[test]
    fn expiry_is_checked_on_lookup() {
        let now = datetime!(2026-10-18 12:00:00 UTC);
        let store = BanStore::new(100);
        let ip: IpAddr = "198.51.100.23".parse().unwrap();
        let record = auto_record("198.51.100.23", now, Some(60));
        assert_eq!(store.insert_auto(record, now), AutoInsertOutcome::Inserted);

        assert!(store.is_banned(ip, datetime!(2026-10-18 12:00:59 UTC)));
        assert!(!store.is_banned(ip, datetime!(2026-10-18 12:01:00 UTC)));
        assert_eq!(store.stored_len(), 0);
    }

    #[test]
    fn permanent_bans_never_expire_and_sweep_removes_expired_only() {
        let now = datetime!(2026-10-18 12:00:00 UTC);
        let store = BanStore::new(100);
        let permanent: IpAddr = "198.51.100.1".parse().unwrap();
        let expiring: IpAddr = "198.51.100.2".parse().unwrap();

        store.apply_put(auto_record("198.51.100.1", now, None), now);
        store.apply_put(auto_record("198.51.100.2", now, Some(10)), now);
        assert_eq!(store.stored_len(), 2);

        let later = now + time::Duration::seconds(10);
        assert_eq!(store.sweep_expired(later), 1);
        assert!(store.is_banned(permanent, later));
        assert!(!store.is_banned(expiring, later));
    }

    #[test]
    fn kv_put_delete_and_expired_replay_semantics() {
        let now = datetime!(2026-10-18 12:00:00 UTC);
        let store = BanStore::new(100);
        let ip: IpAddr = "198.51.100.23".parse().unwrap();

        let manual = manual_record("198.51.100.23", now);
        assert_eq!(store.apply_put(manual.clone(), now), PutOutcome::Inserted);
        assert_eq!(store.apply_put(manual, now), PutOutcome::Replaced);

        assert_eq!(store.apply_delete(ip).unwrap().source, BanSource::Manual);
        assert!(!store.is_banned(ip, now));

        let expired = auto_record("198.51.100.24", now, Some(1));
        let later = now + time::Duration::seconds(2);
        assert_eq!(store.apply_put(expired, later), PutOutcome::Expired);
    }

    #[test]
    fn local_auto_ban_stays_across_resync_unless_deleted() {
        let now = datetime!(2026-10-18 12:00:00 UTC);
        let store = BanStore::new(100);
        let ip: IpAddr = "198.51.100.23".parse().unwrap();

        let local = auto_record("198.51.100.23", now, Some(900));
        assert_eq!(store.insert_auto(local, now), AutoInsertOutcome::Inserted);

        // An unrelated KV record does not replace the local set.
        store.apply_put(manual_record("198.51.100.24", now), now);
        assert!(store.is_banned(ip, now));

        // An expired replay for the same IP must not remove the local ban.
        let expired = auto_record("198.51.100.23", now, Some(1));
        let later = now + time::Duration::seconds(2);
        assert_eq!(store.apply_put(expired, later), PutOutcome::Expired);
        assert!(store.is_banned(ip, later));

        // A KV delete/manual unban wins and removes it.
        assert!(store.apply_delete(ip).is_some());
        assert!(!store.is_banned(ip, later));
    }

    #[test]
    fn auto_ban_cap_blocks_new_bans_but_manual_bans_still_apply() {
        let now = datetime!(2026-10-18 12:00:00 UTC);
        let store = BanStore::new(1);
        let first: IpAddr = "198.51.100.1".parse().unwrap();
        let second: IpAddr = "198.51.100.2".parse().unwrap();

        assert_eq!(
            store.insert_auto(auto_record("198.51.100.1", now, Some(60)), now),
            AutoInsertOutcome::Inserted
        );
        assert_eq!(
            store.insert_auto(auto_record("198.51.100.2", now, Some(60)), now),
            AutoInsertOutcome::CapReached
        );
        assert_eq!(
            store.insert_auto(auto_record("198.51.100.1", now, Some(60)), now),
            AutoInsertOutcome::AlreadyBanned
        );
        assert!(!store.is_banned(second, now));

        // Manual KV puts bypass the auto-block cap.
        assert_eq!(
            store.apply_put(manual_record("198.51.100.2", now), now),
            PutOutcome::Inserted
        );
        assert!(store.is_banned(second, now));
        assert!(store.is_banned(first, now));
    }

    #[test]
    fn cap_reclaims_expired_entries_before_rejecting() {
        let now = datetime!(2026-10-18 12:00:00 UTC);
        let store = BanStore::new(1);
        store.insert_auto(auto_record("198.51.100.1", now, Some(1)), now);

        let later = now + time::Duration::seconds(2);
        assert_eq!(
            store.insert_auto(auto_record("198.51.100.2", later, Some(60)), later),
            AutoInsertOutcome::Inserted
        );
        assert!(store.is_banned("198.51.100.2".parse().unwrap(), later));
    }

    #[test]
    fn ipv4_mapped_addresses_are_canonicalised() {
        let now = datetime!(2026-10-18 12:00:00 UTC);
        let store = BanStore::new(100);
        let mapped: IpAddr = "::ffff:198.51.100.23".parse().unwrap();
        let plain: IpAddr = "198.51.100.23".parse().unwrap();

        assert_eq!(
            store.insert_auto(auto_record("::ffff:198.51.100.23", now, Some(60)), now),
            AutoInsertOutcome::Inserted
        );
        assert!(store.is_banned(plain, now));
        assert_eq!(store.active_ban(mapped, now).unwrap().ip, plain);
    }

    #[test]
    fn ban_record_serializes_contract_shape() {
        let now = datetime!(2026-10-18 12:00:00 UTC);
        let record = auto_record("198.51.100.23", now, Some(900));
        let value = serde_json::to_value(&record).unwrap();
        assert_eq!(
            value,
            serde_json::json!({
                "ip": "198.51.100.23",
                "source": "auto",
                "reason": "10 violations in 60s",
                "rule": "rate_limit_exceeded",
                "created_by": null,
                "created_at": "2026-10-18T12:00:00Z",
                "expires_at": "2026-10-18T12:15:00Z"
            })
        );

        let decoded: BanRecord = serde_json::from_value(value).unwrap();
        assert_eq!(decoded, record);

        let permanent = serde_json::to_value(auto_record("198.51.100.23", now, None)).unwrap();
        assert!(permanent["expires_at"].is_null());

        let unknown = serde_json::json!({
            "ip": "198.51.100.23",
            "source": "auto",
            "reason": "x",
            "rule": "x",
            "created_by": null,
            "created_at": "2026-10-18T12:00:00Z",
            "expires_at": null,
            "extra": true
        });
        assert!(serde_json::from_value::<BanRecord>(unknown).is_err());
    }
}
