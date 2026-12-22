//! Fixed-window request rate limiting.
//!
//! Counters live outside config snapshots so a config swap does not reset an
//! attacker's allowance. Org-wide counters are shared by routes that inherit
//! the org limit; overriding routes have their own counter map.

use std::net::IpAddr;
use std::sync::Arc;
use std::time::Duration;

use dashmap::DashMap;
use moka::ops::compute::{CompResult, Op};
use moka::sync::Cache;
use tokio::time::Instant;

use crate::client_ip::canonical_ip;
use crate::config::compile::{CompiledRoute, RateLimit, RouteRateLimit, RuntimeConfig};

/// Maximum configurable rate-limit window (one hour). Used as the idle bound
/// for the shared org-wide cache; per-route caches use twice their own window.
const MAX_WINDOW_IDLE: Duration = Duration::from_secs(2 * 60 * 60);

/// Result of checking a request against a rate limit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RateLimitOutcome {
    /// The request is within the limit.
    Allowed,
    /// The request exceeded the limit. `retry_after_seconds` is the value for
    /// the HTTP `Retry-After` header.
    Limited {
        /// Whole seconds until the current fixed window resets, at least 1.
        retry_after_seconds: u64,
    },
}

impl RateLimitOutcome {
    /// Whether the request should be rejected with `429`.
    pub fn is_limited(self) -> bool {
        matches!(self, Self::Limited { .. })
    }
}

#[derive(Debug, Clone, Copy)]
struct WindowCounter {
    window_start: Instant,
    count: u64,
}

impl WindowCounter {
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

/// Bounded storage for org-wide and per-route fixed-window counters.
pub struct RateLimitStore {
    org: Cache<IpAddr, WindowCounter>,
    routes: DashMap<String, Arc<Cache<IpAddr, WindowCounter>>>,
    capacity: u64,
}

impl RateLimitStore {
    /// Creates a store whose counter maps each hold at most `capacity` entries.
    pub fn new(capacity: usize) -> Self {
        let capacity = u64::try_from(capacity).unwrap_or(u64::MAX);
        let org = Cache::builder()
            .max_capacity(capacity)
            .time_to_idle(MAX_WINDOW_IDLE)
            .build();
        Self {
            org,
            routes: DashMap::new(),
            capacity,
        }
    }

    /// Applies the effective limit for a matched route.
    ///
    /// Trusted IP bypass is the caller's responsibility because trusted clients
    /// skip rate limiting before it is evaluated.
    pub fn check(
        &self,
        config: &RuntimeConfig,
        route: &CompiledRoute,
        ip: IpAddr,
        now: Instant,
    ) -> RateLimitOutcome {
        let ip = canonical_ip(ip);
        match route.rate_limit {
            RouteRateLimit::Disabled => RateLimitOutcome::Allowed,
            RouteRateLimit::Inherit => match config.org_rate_limit {
                Some(limit) => self.check_org(ip, limit, now),
                None => RateLimitOutcome::Allowed,
            },
            RouteRateLimit::Limited(limit) => self.check_route(&route.id, ip, limit, now),
        }
    }

    /// Checks the org-wide counter.
    pub fn check_org(&self, ip: IpAddr, limit: RateLimit, now: Instant) -> RateLimitOutcome {
        check_cache(&self.org, canonical_ip(ip), limit, now)
    }

    /// Checks a route-specific counter.
    pub fn check_route(
        &self,
        route_id: &str,
        ip: IpAddr,
        limit: RateLimit,
        now: Instant,
    ) -> RateLimitOutcome {
        let cache = self.route_cache(route_id, limit.window());
        check_cache(&cache, canonical_ip(ip), limit, now)
    }

    /// Drops route counter maps for routes that are no longer present in the
    /// active config. Existing maps remain in use by in-flight requests holding
    /// their own clone until those requests finish.
    pub fn retain_routes<'a, I>(&self, active_route_ids: I)
    where
        I: IntoIterator<Item = &'a str>,
    {
        let active: std::collections::HashSet<&str> = active_route_ids.into_iter().collect();
        self.routes.retain(|id, _| active.contains(id.as_str()));
    }

    fn route_cache(&self, route_id: &str, window: Duration) -> Arc<Cache<IpAddr, WindowCounter>> {
        if let Some(existing) = self.routes.get(route_id) {
            return Arc::clone(existing.value());
        }

        let idle = window.saturating_mul(2);
        let cache = Arc::new(
            Cache::builder()
                .max_capacity(self.capacity)
                .time_to_idle(idle)
                .build(),
        );
        self.routes
            .entry(route_id.to_owned())
            .or_insert_with(|| Arc::clone(&cache))
            .value()
            .clone()
    }
}

fn check_cache(
    cache: &Cache<IpAddr, WindowCounter>,
    ip: IpAddr,
    limit: RateLimit,
    now: Instant,
) -> RateLimitOutcome {
    let window = limit.window();
    let result = cache.entry(ip).and_compute_with(|entry| {
        let mut counter = entry
            .map(|entry| *entry.value())
            .unwrap_or_else(|| WindowCounter::new(now));
        counter.roll_if_elapsed(now, window);
        counter.count = counter.count.saturating_add(1);
        Op::Put(counter)
    });

    let counter = match result {
        CompResult::Inserted(entry)
        | CompResult::ReplacedWith(entry)
        | CompResult::Unchanged(entry) => entry.into_value(),
        CompResult::StillNone(_) | CompResult::Removed(_) => {
            unreachable!("a Put compute operation always returns an entry")
        }
    };

    if counter.count <= limit.requests {
        RateLimitOutcome::Allowed
    } else {
        let remaining = (counter.window_start + window).saturating_duration_since(now);
        let seconds = remaining
            .as_millis()
            .div_ceil(1000)
            .max(1)
            .try_into()
            .unwrap_or(u64::MAX);
        RateLimitOutcome::Limited {
            retry_after_seconds: seconds,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use crate::client_ip::ClientIpSource;
    use crate::config::compile::{CompiledAutoBlock, RateLimit, RouteRateLimit, RuntimeConfig};
    use crate::config::model::DetectionConfig;
    use crate::detection::CompiledDetection;

    use super::*;

    fn route(id: &str, rate_limit: RouteRateLimit) -> CompiledRoute {
        CompiledRoute {
            id: id.to_owned(),
            name: id.to_owned(),
            path_prefix: "/".to_owned(),
            methods: None,
            upstream: url::Url::parse("http://example.com").unwrap(),
            timeout: Duration::from_secs(30),
            strip_prefix: false,
            rate_limit,
        }
    }

    fn runtime(org_rate_limit: Option<RateLimit>, route: CompiledRoute) -> RuntimeConfig {
        RuntimeConfig {
            version: 1,
            routes: vec![route],
            org_rate_limit,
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
    async fn fixed_window_boundaries_and_retry_after() {
        let store = RateLimitStore::new(100);
        let limit = RateLimit {
            requests: 2,
            window_seconds: 10,
        };
        let ip: IpAddr = "203.0.113.10".parse().unwrap();

        let start = Instant::now();
        assert_eq!(store.check_org(ip, limit, start), RateLimitOutcome::Allowed);
        assert_eq!(store.check_org(ip, limit, start), RateLimitOutcome::Allowed);
        assert_eq!(
            store.check_org(ip, limit, start),
            RateLimitOutcome::Limited {
                retry_after_seconds: 10
            }
        );

        tokio::time::advance(Duration::from_secs(4)).await;
        assert_eq!(
            store.check_org(ip, limit, Instant::now()),
            RateLimitOutcome::Limited {
                retry_after_seconds: 6
            }
        );

        tokio::time::advance(Duration::from_secs(6)).await;
        let next_window = Instant::now();
        assert_eq!(
            store.check_org(ip, limit, next_window),
            RateLimitOutcome::Allowed
        );

        let other_ip: IpAddr = "198.51.100.20".parse().unwrap();
        assert_eq!(
            store.check_org(other_ip, limit, next_window),
            RateLimitOutcome::Allowed
        );
    }

    #[tokio::test(start_paused = true)]
    async fn route_override_uses_its_own_counter() {
        let store = RateLimitStore::new(100);
        let org_limit = RateLimit {
            requests: 1,
            window_seconds: 60,
        };
        let route_limit = RateLimit {
            requests: 2,
            window_seconds: 60,
        };
        let override_route = route("override", RouteRateLimit::Limited(route_limit));
        let inherit_route = route("inherit", RouteRateLimit::Inherit);
        let config = runtime(Some(org_limit), override_route.clone());
        let ip: IpAddr = "203.0.113.10".parse().unwrap();
        let now = Instant::now();

        assert_eq!(
            store.check(&config, &override_route, ip, now),
            RateLimitOutcome::Allowed
        );
        assert_eq!(
            store.check(&config, &override_route, ip, now),
            RateLimitOutcome::Allowed
        );
        assert!(store.check(&config, &override_route, ip, now).is_limited());

        // The org-wide counter has not been touched by the overriding route.
        assert_eq!(
            store.check(&config, &inherit_route, ip, now),
            RateLimitOutcome::Allowed
        );
        assert!(store.check(&config, &inherit_route, ip, now).is_limited());
    }

    #[tokio::test(start_paused = true)]
    async fn disabled_route_and_org_limits_are_not_counted() {
        let store = RateLimitStore::new(100);
        let ip: IpAddr = "203.0.113.10".parse().unwrap();
        let now = Instant::now();

        let disabled_route = route("disabled", RouteRateLimit::Disabled);
        let config = runtime(
            Some(RateLimit {
                requests: 1,
                window_seconds: 60,
            }),
            disabled_route.clone(),
        );
        for _ in 0..3 {
            assert_eq!(
                store.check(&config, &disabled_route, ip, now),
                RateLimitOutcome::Allowed
            );
        }

        let inherited = route("inherited", RouteRateLimit::Inherit);
        let no_org_limit = runtime(None, inherited.clone());
        for _ in 0..3 {
            assert_eq!(
                store.check(&no_org_limit, &inherited, ip, now),
                RateLimitOutcome::Allowed
            );
        }
    }

    #[tokio::test(start_paused = true)]
    async fn counters_survive_config_swaps_and_new_limits_apply() {
        let store = RateLimitStore::new(100);
        let ip: IpAddr = "203.0.113.10".parse().unwrap();
        let now = Instant::now();
        let route = route("api", RouteRateLimit::Inherit);

        let first = runtime(
            Some(RateLimit {
                requests: 2,
                window_seconds: 60,
            }),
            route.clone(),
        );
        assert_eq!(
            store.check(&first, &route, ip, now),
            RateLimitOutcome::Allowed
        );
        assert_eq!(
            store.check(&first, &route, ip, now),
            RateLimitOutcome::Allowed
        );

        // Lowering the limit mid-window keeps the existing count and applies
        // the new threshold immediately.
        let second = runtime(
            Some(RateLimit {
                requests: 1,
                window_seconds: 60,
            }),
            route.clone(),
        );
        assert!(store.check(&second, &route, ip, now).is_limited());
    }

    #[tokio::test(start_paused = true)]
    async fn removed_route_maps_are_pruned_and_recreated_cleanly() {
        let store = RateLimitStore::new(100);
        let ip: IpAddr = "203.0.113.10".parse().unwrap();
        let now = Instant::now();
        let limit = RateLimit {
            requests: 1,
            window_seconds: 60,
        };

        assert_eq!(
            store.check_route("old", ip, limit, now),
            RateLimitOutcome::Allowed
        );
        assert!(store.check_route("old", ip, limit, now).is_limited());
        assert!(store.routes.contains_key("old"));

        store.retain_routes(["new"]);
        assert!(!store.routes.contains_key("old"));

        // A recreated route starts with a fresh counter once its old map is gone.
        assert_eq!(
            store.check_route("old", ip, limit, now),
            RateLimitOutcome::Allowed
        );
    }
}
