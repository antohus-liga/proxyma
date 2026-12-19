//! Automatic-ban rule counters and triggering.
//!
//! Each rule is evaluated independently per client IP in its own fixed window.
//! Counters live outside the config snapshot and are keyed by rule index plus
//! client IP so they survive config swaps and rule changes apply live.

use std::net::IpAddr;
use std::sync::Arc;
use std::time::Duration;

use dashmap::DashMap;
use moka::ops::compute::{CompResult, Op};
use moka::sync::Cache;
use time::OffsetDateTime;
use tokio::time::Instant;

use crate::bans::BanRecord;
use crate::client_ip::{canonical_ip, is_trusted};
use crate::config::compile::{CompiledAutoBlockRule, RuntimeConfig};
use crate::config::model::AutoBlockTrigger;

/// One auto-block rule that reached its threshold.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AutoBlockTriggered {
    /// Position of the rule in the compiled snapshot.
    pub rule_index: usize,
    /// Violation kind that triggered the rule.
    pub trigger: AutoBlockTrigger,
    /// Configured threshold.
    pub threshold: u64,
    /// Counting window.
    pub window: Duration,
    /// Ban duration; `None` means permanent.
    pub ban_duration: Option<Duration>,
}

impl AutoBlockTriggered {
    /// Human-readable reason stored in the ban record.
    pub fn reason(&self) -> String {
        format!(
            "{} {} violations in {}s",
            self.threshold,
            self.trigger.as_str(),
            self.window.as_secs()
        )
    }

    /// Builds the automatic ban record for this trigger.
    pub fn ban_record(&self, ip: IpAddr, now: OffsetDateTime) -> BanRecord {
        BanRecord::auto(
            ip,
            self.trigger.as_str(),
            self.reason(),
            now,
            self.ban_duration,
        )
    }
}

#[derive(Debug, Clone, Copy)]
struct ViolationWindow {
    window_start: Instant,
    count: u64,
}

impl ViolationWindow {
    fn new(now: Instant) -> Self {
        Self {
            window_start: now,
            count: 0,
        }
    }

    fn roll_if_elapsed(&mut self, now: Instant, window: Duration) {
        if now
            .checked_duration_since(self.window_start)
            .unwrap_or_default()
            >= window
        {
            self.window_start = now;
            self.count = 0;
        }
    }
}

/// Bounded per-rule violation counters.
pub struct AutoBlockStore {
    rules: DashMap<usize, Arc<Cache<IpAddr, ViolationWindow>>>,
    capacity: u64,
}

impl AutoBlockStore {
    /// Creates an empty store. Each rule's map holds at most `capacity` IPs.
    pub fn new(capacity: usize) -> Self {
        Self {
            rules: DashMap::new(),
            capacity: u64::try_from(capacity).unwrap_or(u64::MAX),
        }
    }

    /// Records one violation of `trigger` for `ip`.
    ///
    /// Trusted IPs and disabled auto-block configs never count. Every enabled
    /// rule matching the trigger is evaluated independently; the first rule in
    /// config order that reaches its threshold is returned. A rule's counter
    /// resets once it triggers, so one ban window does not emit repeated events.
    pub fn record_violation(
        &self,
        config: &RuntimeConfig,
        ip: IpAddr,
        trigger: AutoBlockTrigger,
        now: Instant,
    ) -> Option<AutoBlockTriggered> {
        if !config.auto_block.enabled {
            return None;
        }
        let ip = canonical_ip(ip);
        if is_trusted(ip, &config.trusted_ips) {
            return None;
        }

        let mut triggered = None;
        for (rule_index, rule) in config.auto_block.rules.iter().enumerate() {
            if rule.on != trigger {
                continue;
            }
            let did_trigger = self.record_rule_violation(rule_index, rule, ip, now);
            if did_trigger && triggered.is_none() {
                triggered = Some(AutoBlockTriggered {
                    rule_index,
                    trigger: rule.on,
                    threshold: rule.threshold,
                    window: rule.window,
                    ban_duration: rule.ban,
                });
            }
        }
        triggered
    }

    /// Drops counters for rule indexes that no longer exist in the active
    /// config.
    pub fn retain_rule_count(&self, rule_count: usize) {
        self.rules.retain(|index, _| *index < rule_count);
    }

    fn record_rule_violation(
        &self,
        rule_index: usize,
        rule: &CompiledAutoBlockRule,
        ip: IpAddr,
        now: Instant,
    ) -> bool {
        let cache = self.rule_cache(rule_index, rule.window);
        let mut reached = false;
        let result = cache.entry(ip).and_compute_with(|entry| {
            let mut window = entry
                .map(|entry| *entry.value())
                .unwrap_or_else(|| ViolationWindow::new(now));
            window.roll_if_elapsed(now, rule.window);
            window.count = window.count.saturating_add(1);
            if window.count >= rule.threshold {
                reached = true;
                window = ViolationWindow::new(now);
            }
            Op::Put(window)
        });
        let _ = match result {
            CompResult::Inserted(entry)
            | CompResult::ReplacedWith(entry)
            | CompResult::Unchanged(entry) => entry,
            CompResult::StillNone(_) | CompResult::Removed(_) => {
                unreachable!("a Put compute operation always returns an entry")
            }
        };
        reached
    }

    fn rule_cache(
        &self,
        rule_index: usize,
        window: Duration,
    ) -> Arc<Cache<IpAddr, ViolationWindow>> {
        if let Some(existing) = self.rules.get(&rule_index) {
            return Arc::clone(existing.value());
        }

        let cache = Arc::new(
            Cache::builder()
                .max_capacity(self.capacity)
                .time_to_idle(window.saturating_mul(2))
                .build(),
        );
        self.rules
            .entry(rule_index)
            .or_insert_with(|| Arc::clone(&cache))
            .value()
            .clone()
    }
}

#[cfg(test)]
mod tests {
    use time::macros::datetime;

    use super::*;
    use crate::client_ip::ClientIpSource;
    use crate::config::compile::{CompiledAutoBlock, RuntimeConfig};
    use crate::config::model::DetectionConfig;
    use crate::detection::CompiledDetection;

    fn rule(
        on: AutoBlockTrigger,
        threshold: u64,
        window_seconds: u64,
        ban_seconds: Option<u64>,
    ) -> CompiledAutoBlockRule {
        CompiledAutoBlockRule {
            on,
            threshold,
            window: Duration::from_secs(window_seconds),
            ban: ban_seconds.map(Duration::from_secs),
        }
    }

    fn runtime(
        enabled: bool,
        rules: Vec<CompiledAutoBlockRule>,
        trusted_ips: Vec<&str>,
    ) -> RuntimeConfig {
        RuntimeConfig {
            version: 1,
            routes: Vec::new(),
            org_rate_limit: None,
            detection: CompiledDetection::compile(&DetectionConfig::default()).unwrap(),
            trusted_ips: trusted_ips
                .into_iter()
                .map(|value| crate::client_ip::parse_network(value).unwrap())
                .collect(),
            auto_block: CompiledAutoBlock { enabled, rules },
            client_ip_source: ClientIpSource::Connection,
        }
    }

    #[tokio::test(start_paused = true)]
    async fn threshold_triggers_within_window_and_resets_after() {
        let store = AutoBlockStore::new(100);
        let config = runtime(
            true,
            vec![rule(AutoBlockTrigger::MaliciousRequest, 3, 60, Some(900))],
            Vec::new(),
        );
        let ip: IpAddr = "203.0.113.10".parse().unwrap();
        let start = Instant::now();

        assert!(
            store
                .record_violation(&config, ip, AutoBlockTrigger::MaliciousRequest, start)
                .is_none()
        );
        assert!(
            store
                .record_violation(&config, ip, AutoBlockTrigger::MaliciousRequest, start)
                .is_none()
        );
        let triggered = store
            .record_violation(&config, ip, AutoBlockTrigger::MaliciousRequest, start)
            .unwrap();
        assert_eq!(triggered.rule_index, 0);
        assert_eq!(triggered.threshold, 3);
        assert_eq!(triggered.window, Duration::from_secs(60));
        assert_eq!(triggered.ban_duration, Some(Duration::from_secs(900)));
        assert_eq!(triggered.reason(), "3 malicious_request violations in 60s");

        // Counter reset on trigger: the fourth violation starts a new count.
        assert!(
            store
                .record_violation(&config, ip, AutoBlockTrigger::MaliciousRequest, start)
                .is_none()
        );

        // After the window passes, old violations no longer count.
        tokio::time::advance(Duration::from_secs(61)).await;
        let later = Instant::now();
        assert!(
            store
                .record_violation(&config, ip, AutoBlockTrigger::MaliciousRequest, later)
                .is_none()
        );
        assert!(
            store
                .record_violation(&config, ip, AutoBlockTrigger::MaliciousRequest, later)
                .is_none()
        );
        assert!(
            store
                .record_violation(&config, ip, AutoBlockTrigger::MaliciousRequest, later)
                .is_some()
        );
    }

    #[tokio::test(start_paused = true)]
    async fn rules_are_independent_and_counters_survive_swaps() {
        let store = AutoBlockStore::new(100);
        let ip: IpAddr = "203.0.113.10".parse().unwrap();
        let now = Instant::now();
        let first = runtime(
            true,
            vec![
                rule(AutoBlockTrigger::RateLimitExceeded, 2, 60, Some(600)),
                rule(AutoBlockTrigger::MaliciousRequest, 2, 60, None),
            ],
            Vec::new(),
        );

        assert!(
            store
                .record_violation(&first, ip, AutoBlockTrigger::RateLimitExceeded, now)
                .is_none()
        );
        assert!(
            store
                .record_violation(&first, ip, AutoBlockTrigger::MaliciousRequest, now)
                .is_none()
        );

        // A new snapshot keeps existing counters for the same rule indexes.
        let second = runtime(
            true,
            vec![
                rule(AutoBlockTrigger::RateLimitExceeded, 2, 60, Some(600)),
                rule(AutoBlockTrigger::MaliciousRequest, 2, 60, None),
            ],
            Vec::new(),
        );
        let triggered = store
            .record_violation(&second, ip, AutoBlockTrigger::MaliciousRequest, now)
            .unwrap();
        assert_eq!(triggered.rule_index, 1);
        assert_eq!(triggered.ban_duration, None);
        let record = triggered.ban_record(ip, datetime!(2026-10-18 12:00:00 UTC));
        assert_eq!(record.source, crate::bans::BanSource::Auto);
        assert_eq!(record.expires_at, None);

        let rate_triggered = store
            .record_violation(&second, ip, AutoBlockTrigger::RateLimitExceeded, now)
            .unwrap();
        assert_eq!(rate_triggered.rule_index, 0);
        assert_eq!(rate_triggered.ban_duration, Some(Duration::from_secs(600)));
    }

    #[tokio::test(start_paused = true)]
    async fn trusted_ips_and_disabled_configs_never_count() {
        let store = AutoBlockStore::new(100);
        let active_rule = vec![rule(AutoBlockTrigger::RateLimitExceeded, 1, 60, None)];
        let disabled = runtime(false, active_rule.clone(), Vec::new());
        let trusted = runtime(true, active_rule, vec!["198.51.100.0/24"]);
        let ip: IpAddr = "198.51.100.24".parse().unwrap();
        let now = Instant::now();

        assert!(
            store
                .record_violation(&disabled, ip, AutoBlockTrigger::RateLimitExceeded, now)
                .is_none()
        );
        assert!(
            store
                .record_violation(&trusted, ip, AutoBlockTrigger::RateLimitExceeded, now)
                .is_none()
        );
    }

    #[tokio::test(start_paused = true)]
    async fn removed_rules_drop_their_counter_maps() {
        let store = AutoBlockStore::new(100);
        let now = Instant::now();
        let ip: IpAddr = "203.0.113.10".parse().unwrap();
        let config = runtime(
            true,
            vec![rule(AutoBlockTrigger::MaliciousRequest, 2, 60, None)],
            Vec::new(),
        );

        assert!(
            store
                .record_violation(&config, ip, AutoBlockTrigger::MaliciousRequest, now)
                .is_none()
        );
        assert!(store.rules.contains_key(&0));
        store.retain_rule_count(0);
        assert!(!store.rules.contains_key(&0));

        // The rebuilt rule index starts from a clean counter.
        assert!(
            store
                .record_violation(&config, ip, AutoBlockTrigger::MaliciousRequest, now)
                .is_none()
        );
    }
}
