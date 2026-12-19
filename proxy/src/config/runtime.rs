//! Runtime config snapshot storage and version-rule helpers.

use std::sync::Arc;

use arc_swap::ArcSwap;

use super::compile::RuntimeConfig;

/// Version comparison outcome for an incoming config.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VersionDecision {
    /// Incoming version is lower than the current one: ignore it.
    Lower,
    /// Incoming version equals the current one: re-publish an applied ack.
    Equal,
    /// Incoming version is higher: validate, compile and swap.
    Higher,
}

/// Compares an incoming version with the currently applied version.
pub fn classify_version(current: u64, incoming: u64) -> VersionDecision {
    match incoming.cmp(&current) {
        std::cmp::Ordering::Less => VersionDecision::Lower,
        std::cmp::Ordering::Equal => VersionDecision::Equal,
        std::cmp::Ordering::Greater => VersionDecision::Higher,
    }
}

/// Lock-free holder for the current immutable config snapshot.
#[derive(Debug)]
pub struct ConfigStore {
    current: ArcSwap<RuntimeConfig>,
}

impl ConfigStore {
    /// Creates a store with the initial applied snapshot.
    pub fn new(initial: RuntimeConfig) -> Self {
        Self {
            current: ArcSwap::from_pointee(initial),
        }
    }

    /// Returns an owned snapshot reference for the duration of a request.
    pub fn load(&self) -> Arc<RuntimeConfig> {
        self.current.load_full()
    }

    /// Returns the currently applied config version.
    pub fn version(&self) -> u64 {
        self.current.load().version
    }

    /// Classifies an incoming version against the current snapshot.
    pub fn decide(&self, incoming_version: u64) -> VersionDecision {
        classify_version(self.version(), incoming_version)
    }

    /// Atomically swaps in a new snapshot.
    pub fn install(&self, config: RuntimeConfig) {
        self.current.store(Arc::new(config));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::compile::compile;
    use crate::config::model::Config;
    use crate::upstream_policy::{UpstreamPolicy, UpstreamPolicyConfig};

    fn policy() -> UpstreamPolicy {
        UpstreamPolicy::new(UpstreamPolicyConfig {
            allow_private_upstreams: true,
            rewrite_localhost: true,
            host_gateway: "host.docker.internal".into(),
            upstream_deny: Vec::new(),
            listen_addr: "0.0.0.0:8080".parse().unwrap(),
        })
        .unwrap()
    }

    fn runtime(version: u64) -> RuntimeConfig {
        compile(version, &Config::default(), &policy()).unwrap()
    }

    #[test]
    fn classifies_versions() {
        assert_eq!(classify_version(7, 6), VersionDecision::Lower);
        assert_eq!(classify_version(7, 7), VersionDecision::Equal);
        assert_eq!(classify_version(7, 8), VersionDecision::Higher);
        assert_eq!(classify_version(0, 0), VersionDecision::Equal);
    }

    #[test]
    fn store_swaps_snapshots_and_in_flight_holders_keep_their_version() {
        let store = ConfigStore::new(runtime(1));
        let in_flight = store.load();
        assert_eq!(store.version(), 1);
        assert_eq!(in_flight.version, 1);
        assert_eq!(store.decide(1), VersionDecision::Equal);
        assert_eq!(store.decide(2), VersionDecision::Higher);

        store.install(runtime(2));
        assert_eq!(store.version(), 2);
        assert_eq!(store.load().version, 2);
        assert_eq!(in_flight.version, 1);
    }
}
