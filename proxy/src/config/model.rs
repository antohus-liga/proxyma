//! Proxy configuration model.
//!
//! These types mirror the JSON contract in `docs/proxy-config.md`. Serde
//! defaults match the documented defaults; required fields are marked without
//! defaults and are checked by the JSON Schema before decoding.

use serde::{Deserialize, Serialize};

use crate::client_ip::ClientIpSource;

/// Supported config schema version.
pub const SUPPORTED_SCHEMA_VERSION: u64 = 1;

/// The full config message envelope.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConfigEnvelope {
    /// Monotonic per-org config version.
    pub version: u64,
    /// Schema version of the config document.
    pub schema_version: u64,
    /// The configuration document.
    pub config: Config,
}

/// The top-level config document.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    /// Where the proxy reads the client IP from.
    pub client_ip: ClientIpConfig,
    /// IP addresses and CIDR ranges that are trusted.
    pub trusted_ips: Vec<String>,
    /// Ordered routes; the first match wins.
    pub routes: Vec<RouteConfig>,
    /// Org-wide rate limit.
    pub rate_limit: RateLimitConfig,
    /// Malicious sequence detection settings.
    pub detection: DetectionConfig,
    /// Automatic ban policy.
    pub auto_block: AutoBlockConfig,
}

/// Client IP source selection.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClientIpConfig {
    /// Source used to resolve the client IP.
    #[serde(default)]
    pub source: ClientIpSource,
}

/// One route mapping.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RouteConfig {
    /// Unique route identifier.
    pub id: String,
    /// Optional display name; defaults to `id` when compiled.
    #[serde(default)]
    pub name: Option<String>,
    /// Matching rules.
    #[serde(rename = "match")]
    pub match_config: RouteMatch,
    /// Upstream target.
    pub upstream: UpstreamConfig,
    /// Remove `match.path_prefix` before forwarding.
    #[serde(default)]
    pub strip_prefix: bool,
    /// Route-level rate limit override.
    #[serde(default)]
    pub rate_limit: Option<RateLimitConfig>,
}

/// Route matching rules.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RouteMatch {
    /// Literal path prefix; must start with `/`.
    pub path_prefix: String,
    /// Accepted HTTP methods, or all methods when omitted.
    #[serde(default)]
    pub methods: Option<Vec<String>>,
}

/// Upstream target configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpstreamConfig {
    /// `http://` or `https://` upstream URL.
    pub url: String,
    /// Timeout to upstream response headers, in milliseconds.
    #[serde(default = "default_upstream_timeout_ms")]
    pub timeout_ms: u64,
}

/// Rate-limit window unit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WindowUnit {
    /// One second.
    Second,
    /// One minute.
    #[default]
    Minute,
    /// One hour.
    Hour,
}

impl WindowUnit {
    /// Window length in seconds.
    pub fn seconds(self) -> u64 {
        match self {
            Self::Second => 1,
            Self::Minute => 60,
            Self::Hour => 3600,
        }
    }
}

/// Rate-limit settings, used both org-wide and per route.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RateLimitConfig {
    /// Whether this rate limit is enabled.
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Requests allowed per window.
    #[serde(default = "default_rate_requests")]
    pub requests: u64,
    /// Window length.
    #[serde(default)]
    pub per: WindowUnit,
}

impl Default for RateLimitConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            requests: default_rate_requests(),
            per: WindowUnit::Minute,
        }
    }
}

/// Detection action on a match.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DetectionAction {
    /// Return `403` and close the connection.
    #[default]
    Block,
    /// Forward normally and only log the match.
    Log,
}

/// Request part inspected by detection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InspectPart {
    /// Request path.
    Path,
    /// Query string.
    Query,
    /// Headers (names and values).
    Headers,
    /// Body prefix.
    Body,
}

/// Built-in detection pattern toggles.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BuiltinConfig {
    /// SQL injection fragments.
    #[serde(default = "default_true")]
    pub sql_injection: bool,
    /// Path traversal sequences.
    #[serde(default = "default_true")]
    pub path_traversal: bool,
    /// Cross-site scripting fragments.
    #[serde(default = "default_true")]
    pub xss: bool,
    /// Shell command injection fragments.
    #[serde(default = "default_true")]
    pub command_injection: bool,
    /// `%00` and raw null bytes.
    #[serde(default = "default_true")]
    pub null_bytes: bool,
}

impl Default for BuiltinConfig {
    fn default() -> Self {
        Self {
            sql_injection: true,
            path_traversal: true,
            xss: true,
            command_injection: true,
            null_bytes: true,
        }
    }
}

/// Custom sequence type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SequenceType {
    /// Literal text.
    Text,
    /// Hex-encoded bytes.
    Hex,
}

/// One user-defined literal sequence.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CustomSequence {
    /// Name reported in logs as the rule.
    pub name: String,
    /// How `value` is interpreted.
    #[serde(rename = "type")]
    pub sequence_type: SequenceType,
    /// Sequence text or hex digits.
    pub value: String,
    /// ASCII case-insensitive matching; applies only to text sequences.
    #[serde(default)]
    pub case_insensitive: bool,
}

/// Malicious sequence detection configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DetectionConfig {
    /// Master switch.
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// What to do on a match.
    #[serde(default)]
    pub action: DetectionAction,
    /// Which parts of a request to inspect.
    #[serde(default = "default_inspect")]
    pub inspect: Vec<InspectPart>,
    /// Maximum body prefix bytes to inspect.
    #[serde(default = "default_max_body_bytes")]
    pub max_body_bytes: u64,
    /// Built-in pattern set toggles.
    #[serde(default)]
    pub builtin: BuiltinConfig,
    /// User-defined literal sequences.
    #[serde(default)]
    pub custom_sequences: Vec<CustomSequence>,
}

impl Default for DetectionConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            action: DetectionAction::Block,
            inspect: default_inspect(),
            max_body_bytes: default_max_body_bytes(),
            builtin: BuiltinConfig::default(),
            custom_sequences: Vec::new(),
        }
    }
}

/// Violation kind an auto-block rule counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AutoBlockTrigger {
    /// Rate-limit rejections (`429`).
    RateLimitExceeded,
    /// Blocked malicious detections (`403`).
    MaliciousRequest,
}

impl AutoBlockTrigger {
    /// The wire name used in config, ban records, events and logs.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::RateLimitExceeded => "rate_limit_exceeded",
            Self::MaliciousRequest => "malicious_request",
        }
    }
}

/// One automatic-ban rule.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AutoBlockRule {
    /// Violation this rule counts.
    pub on: AutoBlockTrigger,
    /// Violations needed to trigger the ban.
    pub threshold: u64,
    /// Window in which violations must occur.
    pub window_seconds: u64,
    /// Ban duration in seconds, or `null` for a permanent ban.
    pub ban_seconds: Option<u64>,
}

/// Auto-block configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AutoBlockConfig {
    /// Master switch.
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Rules; when enabled with no rules, the documented defaults apply.
    #[serde(default)]
    pub rules: Vec<AutoBlockRule>,
}

impl Default for AutoBlockConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            rules: Vec::new(),
        }
    }
}

/// The two default auto-block rules used when auto-block is enabled without
/// explicit rules.
pub fn default_auto_block_rules() -> Vec<AutoBlockRule> {
    vec![
        AutoBlockRule {
            on: AutoBlockTrigger::RateLimitExceeded,
            threshold: 10,
            window_seconds: 60,
            ban_seconds: Some(900),
        },
        AutoBlockRule {
            on: AutoBlockTrigger::MaliciousRequest,
            threshold: 3,
            window_seconds: 300,
            ban_seconds: Some(86_400),
        },
    ]
}

fn default_true() -> bool {
    true
}

fn default_upstream_timeout_ms() -> u64 {
    30_000
}

fn default_rate_requests() -> u64 {
    100
}

fn default_max_body_bytes() -> u64 {
    8192
}

fn default_inspect() -> Vec<InspectPart> {
    vec![
        InspectPart::Path,
        InspectPart::Query,
        InspectPart::Headers,
        InspectPart::Body,
    ]
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn empty_config_uses_documented_defaults() {
        let config: Config = serde_json::from_value(json!({})).unwrap();
        assert_eq!(config.client_ip.source, ClientIpSource::Connection);
        assert!(config.trusted_ips.is_empty());
        assert!(config.routes.is_empty());
        assert!(config.rate_limit.enabled);
        assert_eq!(config.rate_limit.requests, 100);
        assert_eq!(config.rate_limit.per, WindowUnit::Minute);
        assert!(config.detection.enabled);
        assert_eq!(config.detection.action, DetectionAction::Block);
        assert_eq!(config.detection.max_body_bytes, 8192);
        assert_eq!(config.detection.inspect.len(), 4);
        assert!(config.detection.builtin.sql_injection);
        assert!(config.detection.builtin.path_traversal);
        assert!(config.detection.builtin.xss);
        assert!(config.detection.builtin.command_injection);
        assert!(config.detection.builtin.null_bytes);
        assert!(config.detection.custom_sequences.is_empty());
        assert!(config.auto_block.enabled);
        assert!(config.auto_block.rules.is_empty());
    }

    #[test]
    fn route_and_upstream_defaults() {
        let route: RouteConfig = serde_json::from_value(json!({
            "id": "api",
            "match": { "path_prefix": "/api" },
            "upstream": { "url": "http://localhost:3000" }
        }))
        .unwrap();
        assert_eq!(route.name, None);
        assert_eq!(route.match_config.methods, None);
        assert_eq!(route.upstream.timeout_ms, 30_000);
        assert!(!route.strip_prefix);
        assert_eq!(route.rate_limit, None);
    }

    #[test]
    fn unknown_fields_are_rejected_by_serde() {
        assert!(serde_json::from_value::<Config>(json!({ "unknown": true })).is_err());
        assert!(
            serde_json::from_value::<RouteConfig>(json!({
                "id": "a",
                "match": { "path_prefix": "/" },
                "upstream": { "url": "http://example.com" },
                "extra": 1
            }))
            .is_err()
        );
    }

    #[test]
    fn default_auto_block_rules_match_docs() {
        let rules = default_auto_block_rules();
        assert_eq!(rules.len(), 2);
        assert_eq!(rules[0].on, AutoBlockTrigger::RateLimitExceeded);
        assert_eq!(rules[0].threshold, 10);
        assert_eq!(rules[0].window_seconds, 60);
        assert_eq!(rules[0].ban_seconds, Some(900));
        assert_eq!(rules[1].on, AutoBlockTrigger::MaliciousRequest);
        assert_eq!(rules[1].threshold, 3);
        assert_eq!(rules[1].window_seconds, 300);
        assert_eq!(rules[1].ban_seconds, Some(86_400));
    }

    #[test]
    fn window_units_convert_to_seconds() {
        assert_eq!(WindowUnit::Second.seconds(), 1);
        assert_eq!(WindowUnit::Minute.seconds(), 60);
        assert_eq!(WindowUnit::Hour.seconds(), 3600);
    }
}
