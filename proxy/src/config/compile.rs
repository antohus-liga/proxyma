//! Compilation of a validated config into an immutable runtime snapshot.
//!
//! Everything expensive (URL parsing/rewriting, method parsing, CIDR parsing,
//! Aho-Corasick construction) happens here, off the request path.

use std::time::Duration;

use ipnet::IpNet;
use url::Url;

use super::model::{AutoBlockTrigger, Config, RateLimitConfig, default_auto_block_rules};
use super::validate::{ValidationError, policy_error_message};
use crate::client_ip::{ClientIpSource, parse_network};
use crate::detection::CompiledDetection;
use crate::upstream_policy::UpstreamPolicy;

/// Compiled fixed-window rate limit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RateLimit {
    /// Requests allowed per window.
    pub requests: u64,
    /// Window length in seconds.
    pub window_seconds: u64,
}

impl RateLimit {
    /// Window length as a `Duration`.
    pub fn window(&self) -> Duration {
        Duration::from_secs(self.window_seconds)
    }
}

/// Route-level rate-limit behaviour.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RouteRateLimit {
    /// Use the org-wide limit (if enabled).
    Inherit,
    /// Disable rate limiting for this route.
    Disabled,
    /// Override the org-wide limit with the route's own limit.
    Limited(RateLimit),
}

/// Compiled route mapping.
#[derive(Debug, Clone)]
pub struct CompiledRoute {
    /// Unique route id.
    pub id: String,
    /// Display name; defaults to `id`.
    pub name: String,
    /// Literal path prefix.
    pub path_prefix: String,
    /// Accepted methods, or `None` for all methods.
    pub methods: Option<Vec<http::Method>>,
    /// Prepared upstream URL (loopback rewriting applied).
    pub upstream: Url,
    /// Upstream response-header timeout.
    pub timeout: Duration,
    /// Remove `path_prefix` before forwarding.
    pub strip_prefix: bool,
    /// Rate-limit override behaviour.
    pub rate_limit: RouteRateLimit,
}

/// One compiled auto-block rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompiledAutoBlockRule {
    /// Violation kind counted by this rule.
    pub on: AutoBlockTrigger,
    /// Violations needed to trigger the ban.
    pub threshold: u64,
    /// Counting window.
    pub window: Duration,
    /// Ban duration; `None` is permanent.
    pub ban: Option<Duration>,
}

/// Compiled auto-block settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompiledAutoBlock {
    /// Master switch.
    pub enabled: bool,
    /// Rules to evaluate (including injected defaults).
    pub rules: Vec<CompiledAutoBlockRule>,
}

/// Immutable configuration snapshot used by requests.
#[derive(Debug, Clone)]
pub struct RuntimeConfig {
    /// Config document version.
    pub version: u64,
    /// Compiled routes in first-match order.
    pub routes: Vec<CompiledRoute>,
    /// Org-wide rate limit, or `None` when disabled.
    pub org_rate_limit: Option<RateLimit>,
    /// Compiled detection matcher and settings.
    pub detection: CompiledDetection,
    /// Parsed trusted IP networks.
    pub trusted_ips: Vec<IpNet>,
    /// Compiled auto-block settings.
    pub auto_block: CompiledAutoBlock,
    /// Where to resolve the client IP from.
    pub client_ip_source: ClientIpSource,
}

impl RuntimeConfig {
    /// Effective rate limit for a route, honouring route overrides.
    pub fn effective_rate_limit(&self, route: &CompiledRoute) -> Option<RateLimit> {
        match route.rate_limit {
            RouteRateLimit::Inherit => self.org_rate_limit,
            RouteRateLimit::Disabled => None,
            RouteRateLimit::Limited(limit) => Some(limit),
        }
    }
}

/// Compiles a validated config into a runtime snapshot.
///
/// Validation runs before compilation, so errors here indicate a direct caller
/// skipped validation; they are returned in the same pointer format.
pub fn compile(
    version: u64,
    config: &Config,
    policy: &UpstreamPolicy,
) -> Result<RuntimeConfig, Vec<ValidationError>> {
    let mut errors = Vec::new();
    let mut routes = Vec::with_capacity(config.routes.len());

    for (index, route) in config.routes.iter().enumerate() {
        let url_path = format!("/routes/{index}/upstream/url");
        let upstream = match Url::parse(&route.upstream.url) {
            Ok(url) if matches!(url.scheme(), "http" | "https") && url.host().is_some() => {
                match policy.prepare_url(&url) {
                    Ok(prepared) => Some(prepared),
                    Err(error) => {
                        errors.push(ValidationError::new(url_path, policy_error_message(&error)));
                        None
                    }
                }
            }
            _ => {
                errors.push(ValidationError::new(
                    url_path,
                    "must be a valid http or https URL",
                ));
                None
            }
        };

        let methods = match &route.match_config.methods {
            None => None,
            Some(methods) => {
                let mut compiled = Vec::with_capacity(methods.len());
                for (method_index, method) in methods.iter().enumerate() {
                    match http::Method::from_bytes(method.as_bytes()) {
                        Ok(method) => compiled.push(method),
                        Err(_) => errors.push(ValidationError::new(
                            format!("/routes/{index}/match/methods/{method_index}"),
                            "must be a valid HTTP method",
                        )),
                    }
                }
                Some(compiled)
            }
        };

        let rate_limit = match &route.rate_limit {
            None => RouteRateLimit::Inherit,
            Some(limit) if limit.enabled => RouteRateLimit::Limited(compile_rate_limit(limit)),
            Some(_) => RouteRateLimit::Disabled,
        };

        if let Some(upstream) = upstream {
            routes.push(CompiledRoute {
                id: route.id.clone(),
                name: route.name.clone().unwrap_or_else(|| route.id.clone()),
                path_prefix: route.match_config.path_prefix.clone(),
                methods,
                upstream,
                timeout: Duration::from_millis(route.upstream.timeout_ms),
                strip_prefix: route.strip_prefix,
                rate_limit,
            });
        }
    }

    let mut trusted_ips = Vec::with_capacity(config.trusted_ips.len());
    for (index, value) in config.trusted_ips.iter().enumerate() {
        match parse_network(value) {
            Some(network) => trusted_ips.push(network),
            None => errors.push(ValidationError::new(
                format!("/trusted_ips/{index}"),
                "must be a valid IP address or CIDR range",
            )),
        }
    }

    let detection = match CompiledDetection::compile(&config.detection) {
        Ok(detection) => Some(detection),
        Err(error) => {
            let path = error
                .custom_sequence_index
                .map(|index| format!("/detection/custom_sequences/{index}/value"))
                .unwrap_or_default();
            errors.push(ValidationError::new(path, error.message));
            None
        }
    };

    let rules = if config.auto_block.enabled && config.auto_block.rules.is_empty() {
        default_auto_block_rules()
    } else {
        config.auto_block.rules.clone()
    };
    let compiled_rules = rules
        .into_iter()
        .map(|rule| CompiledAutoBlockRule {
            on: rule.on,
            threshold: rule.threshold,
            window: Duration::from_secs(rule.window_seconds),
            ban: rule.ban_seconds.map(Duration::from_secs),
        })
        .collect();

    if !errors.is_empty() {
        return Err(errors);
    }

    let Some(detection) = detection else {
        return Err(vec![ValidationError::new(
            "/detection",
            "detection configuration could not be compiled",
        )]);
    };

    Ok(RuntimeConfig {
        version,
        routes,
        org_rate_limit: config
            .rate_limit
            .enabled
            .then(|| compile_rate_limit(&config.rate_limit)),
        detection,
        trusted_ips,
        auto_block: CompiledAutoBlock {
            enabled: config.auto_block.enabled,
            rules: compiled_rules,
        },
        client_ip_source: config.client_ip.source,
    })
}

fn compile_rate_limit(config: &RateLimitConfig) -> RateLimit {
    RateLimit {
        requests: config.requests,
        window_seconds: config.per.seconds(),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::config::model::ConfigEnvelope;
    use crate::config::validate::validate_envelope_value;
    use crate::upstream_policy::UpstreamPolicyConfig;

    fn policy() -> UpstreamPolicy {
        UpstreamPolicy::new(UpstreamPolicyConfig {
            allow_private_upstreams: true,
            rewrite_localhost: true,
            host_gateway: "host.docker.internal".into(),
            upstream_deny: vec!["backend:8080".into()],
            listen_addr: "0.0.0.0:8080".parse().unwrap(),
        })
        .unwrap()
    }

    fn config_from(value: serde_json::Value) -> Config {
        let envelope = json!({ "version": 7, "schema_version": 1, "config": value });
        validate_envelope_value(&envelope, &policy())
            .map(|ConfigEnvelope { config, .. }| config)
            .unwrap()
    }

    #[test]
    fn compiles_routes_limits_and_rewrites() {
        let config = config_from(json!({
            "client_ip": { "source": "x_forwarded_for" },
            "trusted_ips": ["203.0.113.10", "10.0.0.0/24"],
            "routes": [
                {
                    "id": "users",
                    "name": "Users API",
                    "match": { "path_prefix": "/api/users", "methods": ["GET", "POST"] },
                    "upstream": { "url": "http://localhost:3000", "timeout_ms": 1500 },
                    "strip_prefix": true,
                    "rate_limit": { "requests": 30, "per": "minute" }
                },
                {
                    "id": "default",
                    "match": { "path_prefix": "/" },
                    "upstream": { "url": "https://app.internal.example.com" }
                }
            ],
            "rate_limit": { "requests": 100, "per": "hour" }
        }));

        let runtime = compile(7, &config, &policy()).unwrap();
        assert_eq!(runtime.version, 7);
        assert_eq!(runtime.client_ip_source, ClientIpSource::XForwardedFor);
        assert_eq!(runtime.trusted_ips.len(), 2);
        assert_eq!(runtime.routes.len(), 2);

        let users = &runtime.routes[0];
        assert_eq!(users.id, "users");
        assert_eq!(users.name, "Users API");
        assert_eq!(users.path_prefix, "/api/users");
        assert_eq!(
            users.methods.as_ref().unwrap(),
            &[http::Method::GET, http::Method::POST]
        );
        assert_eq!(users.upstream.as_str(), "http://host.docker.internal:3000/");
        assert_eq!(users.timeout, Duration::from_millis(1500));
        assert!(users.strip_prefix);
        assert_eq!(
            users.rate_limit,
            RouteRateLimit::Limited(RateLimit {
                requests: 30,
                window_seconds: 60
            })
        );
        assert_eq!(
            runtime.effective_rate_limit(users),
            Some(RateLimit {
                requests: 30,
                window_seconds: 60
            })
        );

        let default = &runtime.routes[1];
        assert_eq!(default.name, "default");
        assert_eq!(default.rate_limit, RouteRateLimit::Inherit);
        assert_eq!(
            runtime.effective_rate_limit(default),
            Some(RateLimit {
                requests: 100,
                window_seconds: 3600
            })
        );
    }

    #[test]
    fn route_override_and_org_disable_rules() {
        let config = config_from(json!({
            "rate_limit": { "enabled": false },
            "routes": [
                {
                    "id": "own",
                    "match": { "path_prefix": "/own" },
                    "upstream": { "url": "http://example.com" },
                    "rate_limit": { "requests": 5, "per": "second" }
                },
                {
                    "id": "off",
                    "match": { "path_prefix": "/off" },
                    "upstream": { "url": "http://example.com" },
                    "rate_limit": { "enabled": false }
                },
                {
                    "id": "inherit",
                    "match": { "path_prefix": "/" },
                    "upstream": { "url": "http://example.com" }
                }
            ]
        }));
        let runtime = compile(1, &config, &policy()).unwrap();
        assert_eq!(runtime.org_rate_limit, None);
        assert_eq!(
            runtime.effective_rate_limit(&runtime.routes[0]),
            Some(RateLimit {
                requests: 5,
                window_seconds: 1
            })
        );
        assert_eq!(runtime.effective_rate_limit(&runtime.routes[1]), None);
        assert_eq!(runtime.effective_rate_limit(&runtime.routes[2]), None);
    }

    #[test]
    fn auto_block_injects_default_rules_only_when_enabled_and_empty() {
        let runtime = compile(1, &Config::default(), &policy()).unwrap();
        assert!(runtime.auto_block.enabled);
        assert_eq!(runtime.auto_block.rules.len(), 2);
        assert_eq!(
            runtime.auto_block.rules[0].on,
            AutoBlockTrigger::RateLimitExceeded
        );
        assert_eq!(runtime.auto_block.rules[0].threshold, 10);
        assert_eq!(runtime.auto_block.rules[0].window, Duration::from_secs(60));
        assert_eq!(
            runtime.auto_block.rules[0].ban,
            Some(Duration::from_secs(900))
        );
        assert_eq!(
            runtime.auto_block.rules[1].on,
            AutoBlockTrigger::MaliciousRequest
        );
        assert_eq!(
            runtime.auto_block.rules[1].ban,
            Some(Duration::from_secs(86_400))
        );

        let disabled = config_from(json!({ "auto_block": { "enabled": false } }));
        let runtime = compile(1, &disabled, &policy()).unwrap();
        assert!(!runtime.auto_block.enabled);
        assert!(runtime.auto_block.rules.is_empty());

        let permanent = config_from(json!({
            "auto_block": {
                "enabled": true,
                "rules": [
                    { "on": "malicious_request", "threshold": 1, "window_seconds": 30, "ban_seconds": null }
                ]
            }
        }));
        let runtime = compile(1, &permanent, &policy()).unwrap();
        assert_eq!(runtime.auto_block.rules.len(), 1);
        assert_eq!(runtime.auto_block.rules[0].ban, None);
    }

    #[test]
    fn compiles_detection_matcher() {
        let config = config_from(json!({
            "detection": {
                "enabled": true,
                "action": "log",
                "max_body_bytes": 16,
                "custom_sequences": [
                    { "name": "scanner", "type": "text", "value": "sqlmap", "case_insensitive": true }
                ]
            }
        }));
        let runtime = compile(1, &config, &policy()).unwrap();
        assert!(runtime.detection.is_enabled());
        assert_eq!(
            runtime.detection.action(),
            crate::config::model::DetectionAction::Log
        );
        assert_eq!(runtime.detection.max_body_bytes(), 16);
        assert!(runtime.detection.requires_body_prefix());
        assert_eq!(
            runtime
                .detection
                .scan("/SQLMAP", None, &http::HeaderMap::new(), b""),
            Some("scanner".to_owned())
        );
    }
}
