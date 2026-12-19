//! Shared runtime state that survives config swaps.
//!
//! The config snapshot is immutable and swapped atomically. Counters, bans,
//! organisation identity and startup time live here, outside that snapshot, so
//! reloading config does not reset policy state.

use std::sync::Arc;
use std::time::Duration;

use tokio::time::Instant;

use crate::auto_block::AutoBlockStore;
use crate::bans::BanStore;
use crate::config::compile::RuntimeConfig;
use crate::config::runtime::ConfigStore;
use crate::rate_limit::RateLimitStore;

/// State shared by the request pipeline and background tasks.
pub struct SharedState {
    config: ConfigStore,
    rate_limits: RateLimitStore,
    auto_block: AutoBlockStore,
    bans: BanStore,
    org_id: Arc<str>,
    started_at: Instant,
}

impl SharedState {
    /// Builds shared state from the startup config and bounded-store limits.
    pub fn new(
        initial_config: RuntimeConfig,
        org_id: impl Into<Arc<str>>,
        rate_limit_capacity: usize,
        ban_cap: usize,
    ) -> Self {
        Self {
            config: ConfigStore::new(initial_config),
            rate_limits: RateLimitStore::new(rate_limit_capacity),
            auto_block: AutoBlockStore::new(rate_limit_capacity),
            bans: BanStore::new(ban_cap),
            org_id: org_id.into(),
            started_at: Instant::now(),
        }
    }

    /// Current immutable config snapshot store.
    pub fn config(&self) -> &ConfigStore {
        &self.config
    }

    /// Apply a compiled config snapshot and prune counters for removed routes
    /// and auto-block rules.
    pub fn install_config(&self, config: RuntimeConfig) {
        let rule_count = config.auto_block.rules.len();
        let active_route_ids: Vec<String> =
            config.routes.iter().map(|route| route.id.clone()).collect();
        self.config.install(config);
        self.rate_limits
            .retain_routes(active_route_ids.iter().map(String::as_str));
        self.auto_block.retain_rule_count(rule_count);
    }

    /// Rate-limit counter store.
    pub fn rate_limits(&self) -> &RateLimitStore {
        &self.rate_limits
    }

    /// Auto-block violation counter store.
    pub fn auto_block(&self) -> &AutoBlockStore {
        &self.auto_block
    }

    /// In-memory ban store.
    pub fn bans(&self) -> &BanStore {
        &self.bans
    }

    /// Organisation UUID used to build NATS subjects and KV keys.
    pub fn org_id(&self) -> &str {
        &self.org_id
    }

    /// Process uptime, used by heartbeats.
    pub fn uptime(&self) -> Duration {
        self.started_at.elapsed()
    }
}

#[cfg(test)]
mod tests {
    use std::net::IpAddr;

    use time::macros::datetime;

    use super::*;
    use crate::bans::{AutoInsertOutcome, BanRecord};
    use crate::client_ip::ClientIpSource;
    use crate::config::compile::{CompiledAutoBlock, CompiledRoute, RateLimit, RouteRateLimit};
    use crate::config::model::DetectionConfig;
    use crate::detection::CompiledDetection;
    use crate::rate_limit::RateLimitOutcome;

    fn route(id: &str) -> CompiledRoute {
        CompiledRoute {
            id: id.to_owned(),
            name: id.to_owned(),
            path_prefix: "/".to_owned(),
            methods: None,
            upstream: url::Url::parse("http://example.com").unwrap(),
            timeout: Duration::from_secs(1),
            strip_prefix: false,
            rate_limit: RouteRateLimit::Limited(RateLimit {
                requests: 1,
                window_seconds: 60,
            }),
        }
    }

    fn runtime(version: u64, routes: Vec<CompiledRoute>) -> RuntimeConfig {
        RuntimeConfig {
            version,
            routes,
            org_rate_limit: None,
            detection: CompiledDetection::compile(&DetectionConfig::default()).unwrap(),
            trusted_ips: Vec::new(),
            auto_block: CompiledAutoBlock {
                enabled: false,
                rules: Vec::new(),
            },
            client_ip_source: ClientIpSource::Connection,
        }
    }

    #[tokio::test(start_paused = true)]
    async fn config_swaps_keep_counters_and_bans_and_prune_removed_routes() {
        let old_route = route("api");
        let state = SharedState::new(runtime(1, vec![old_route.clone()]), "org-1", 100, 100);
        let ip: IpAddr = "203.0.113.10".parse().unwrap();
        let now = Instant::now();

        assert_eq!(
            state
                .rate_limits()
                .check(&state.config().load(), &old_route, ip, now),
            RateLimitOutcome::Allowed
        );
        assert_eq!(
            state
                .rate_limits()
                .check(&state.config().load(), &old_route, ip, now),
            RateLimitOutcome::Limited {
                retry_after_seconds: 60
            }
        );

        let wall_now = datetime!(2026-10-18 12:00:00 UTC);
        let ban = BanRecord::auto(ip, "rule", "reason", wall_now, None);
        assert_eq!(
            state.bans().insert_auto(ban, wall_now),
            AutoInsertOutcome::Inserted
        );

        // Removing the route drops its counter map; the ban survives the swap.
        let new_route = route("other");
        state.install_config(runtime(2, vec![new_route.clone()]));
        assert_eq!(state.config().version(), 2);
        assert_eq!(state.org_id(), "org-1");
        assert!(state.bans().is_banned(ip, wall_now));
        assert!(state.uptime() >= Duration::ZERO);

        assert_eq!(
            state
                .rate_limits()
                .check(&state.config().load(), &new_route, ip, now),
            RateLimitOutcome::Allowed
        );

        // Re-adding the old route id starts from a fresh counter map.
        state.install_config(runtime(3, vec![old_route.clone()]));
        assert_eq!(
            state
                .rate_limits()
                .check(&state.config().load(), &old_route, ip, now),
            RateLimitOutcome::Allowed
        );
    }
}
