//! Structured request log entries published to NATS.
//!
//! The wire shape matches `docs/nats-contract.md` section 6. Query strings,
//! header values and request bodies are never part of an entry.

use std::net::IpAddr;
use std::time::{Duration, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use time::macros::format_description;
use ulid::Ulid;

/// Maximum serialized log entry size accepted for publication.
pub const MAX_LOG_ENTRY_BYTES: usize = 8 * 1024;

const MAX_PATH_CHARS: usize = 2048;
const MAX_RULE_CHARS: usize = 128;
const MAX_UPSTREAM_CHARS: usize = 64;
const MAX_METHOD_CHARS: usize = 16;
const MAX_CLIENT_IP_CHARS: usize = 45;

/// What the proxy decided to do with a request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    /// Forwarded, or answered locally with a non-policy error (`404`, `502`, `504`, `500`).
    Allowed,
    /// Rejected with `429`.
    RateLimited,
    /// Rejected because the client IP is banned, or because of the body hard cap (`413`).
    Blocked,
    /// Rejected by detection (`403`).
    Malicious,
}

impl Action {
    /// The wire representation.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Allowed => "allowed",
            Self::RateLimited => "rate_limited",
            Self::Blocked => "blocked",
            Self::Malicious => "malicious",
        }
    }
}

/// Request fields needed to construct a log entry.
#[derive(Debug, Clone)]
pub struct LogEntryInput<'a> {
    /// IP used for ban, rate-limit and detection decisions.
    pub client_ip: IpAddr,
    /// HTTP method.
    pub method: &'a str,
    /// Request path only; any query string is stripped before logging.
    pub path: &'a str,
    /// HTTP status returned to the client.
    pub status: u16,
    /// Matching route id, or empty if no route matched.
    pub upstream: &'a str,
    /// Time to upstream response headers, or time to a local response.
    pub latency_ms: u64,
    /// Decision outcome.
    pub action: Action,
    /// Detection rule, `rate_limit_exceeded`, `ban`, `body_limit`, or empty.
    pub rule: &'a str,
    /// Config snapshot version that handled the request.
    pub config_version: u64,
}

/// One request log entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogEntry {
    /// Time-ordered ULID.
    pub id: String,
    /// Organisation UUID.
    pub org_id: String,
    /// RFC3339 timestamp with milliseconds, UTC.
    pub timestamp: String,
    /// Client IP used for policy.
    pub client_ip: String,
    /// HTTP method.
    pub method: String,
    /// Path only, never the query string.
    pub path: String,
    /// HTTP status returned to the client.
    pub status: u16,
    /// Matching route id, or empty.
    pub upstream: String,
    /// Time to upstream headers or local response, in milliseconds.
    pub latency_ms: u64,
    /// Outcome.
    pub action: Action,
    /// Triggering rule, or empty.
    pub rule: String,
    /// Config version that handled the request.
    pub config_version: u64,
}

impl LogEntry {
    /// Builds an entry, applying field length caps and timestamp/ULID formatting.
    pub fn new(org_id: &str, input: LogEntryInput<'_>, timestamp: OffsetDateTime) -> Self {
        let path = input.path.split('?').next().unwrap_or("");
        let millis = timestamp.unix_timestamp_nanos().div_euclid(1_000_000);
        let system_time = match u64::try_from(millis) {
            Ok(millis) => UNIX_EPOCH + Duration::from_millis(millis),
            Err(_) => UNIX_EPOCH,
        };
        let timestamp = timestamp
            .format(format_description!(
                "[year]-[month]-[day]T[hour]:[minute]:[second].[subsecond digits:3]Z"
            ))
            .expect("fixed timestamp format always formats a valid OffsetDateTime");

        Self {
            id: Ulid::from_datetime(system_time).to_string(),
            org_id: org_id.to_owned(),
            timestamp,
            client_ip: truncate_chars(&input.client_ip.to_string(), MAX_CLIENT_IP_CHARS),
            method: truncate_chars(input.method, MAX_METHOD_CHARS),
            path: truncate_chars(path, MAX_PATH_CHARS),
            status: input.status,
            upstream: truncate_chars(input.upstream, MAX_UPSTREAM_CHARS),
            latency_ms: input.latency_ms,
            action: input.action,
            rule: truncate_chars(input.rule, MAX_RULE_CHARS),
            config_version: input.config_version,
        }
    }

    /// Serializes the entry to JSON, returning `None` if it still exceeds the
    /// 8 KiB contract limit after field truncation.
    pub fn to_json_bytes(&self) -> Option<Vec<u8>> {
        let bytes = serde_json::to_vec(self).ok()?;
        if bytes.len() <= MAX_LOG_ENTRY_BYTES {
            Some(bytes)
        } else {
            None
        }
    }
}

fn truncate_chars(value: &str, max_chars: usize) -> String {
    if value.chars().count() <= max_chars {
        value.to_owned()
    } else {
        value.chars().take(max_chars).collect()
    }
}

#[cfg(test)]
mod tests {
    use time::macros::datetime;

    use super::*;

    fn timestamp() -> OffsetDateTime {
        datetime!(2026-10-18 14:35:12 UTC)
    }

    fn sample_input() -> LogEntryInput<'static> {
        LogEntryInput {
            client_ip: "198.51.100.23".parse().unwrap(),
            method: "GET",
            path: "/api/users",
            status: 200,
            upstream: "users-api",
            latency_ms: 18,
            action: Action::Allowed,
            rule: "",
            config_version: 7,
        }
    }

    #[test]
    fn serializes_contract_shape() {
        let entry = LogEntry::new(
            "b7a1e2d4-0000-0000-0000-000000000000",
            sample_input(),
            timestamp(),
        );
        let value: serde_json::Value =
            serde_json::from_slice(&entry.to_json_bytes().unwrap()).unwrap();

        assert_eq!(value["org_id"], "b7a1e2d4-0000-0000-0000-000000000000");
        assert_eq!(value["timestamp"], "2026-10-18T14:35:12.000Z");
        assert_eq!(value["client_ip"], "198.51.100.23");
        assert_eq!(value["method"], "GET");
        assert_eq!(value["path"], "/api/users");
        assert_eq!(value["status"], 200);
        assert_eq!(value["upstream"], "users-api");
        assert_eq!(value["latency_ms"], 18);
        assert_eq!(value["action"], "allowed");
        assert_eq!(value["rule"], "");
        assert_eq!(value["config_version"], 7);

        let id = value["id"].as_str().unwrap();
        assert_eq!(id.len(), 26);
        Ulid::from_string(id).unwrap();

        let expected_keys = [
            "action",
            "client_ip",
            "config_version",
            "id",
            "latency_ms",
            "method",
            "org_id",
            "path",
            "rule",
            "status",
            "timestamp",
            "upstream",
        ];
        let object = value.as_object().unwrap();
        let mut keys: Vec<&str> = object.keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(keys, expected_keys);
    }

    #[test]
    fn strips_query_string_from_path() {
        let mut input = sample_input();
        input.path = "/api/users?token=secret";
        let entry = LogEntry::new("org", input, timestamp());
        assert_eq!(entry.path, "/api/users");
        assert!(!serde_json::to_string(&entry).unwrap().contains("secret"));
    }

    #[test]
    fn truncates_fields_to_contract_limits() {
        let long = "x".repeat(5000);
        let input = LogEntryInput {
            client_ip: "198.51.100.23".parse().unwrap(),
            method: long.as_str(),
            path: long.as_str(),
            status: 403,
            upstream: long.as_str(),
            latency_ms: 1,
            action: Action::Malicious,
            rule: long.as_str(),
            config_version: 1,
        };
        let entry = LogEntry::new("org", input, timestamp());
        assert_eq!(entry.method.chars().count(), 16);
        assert_eq!(entry.path.chars().count(), 2048);
        assert_eq!(entry.upstream.chars().count(), 64);
        assert_eq!(entry.rule.chars().count(), 128);
        assert!(entry.to_json_bytes().is_some());
    }

    #[test]
    fn truncation_respects_utf8_boundaries() {
        let value = "é".repeat(100);
        let mut input = sample_input();
        input.path = &value;
        let entry = LogEntry::new("org", input, timestamp());
        assert_eq!(entry.path.chars().count(), 100);
        // Ensure it is still valid serializable JSON.
        serde_json::to_value(&entry).unwrap();
    }

    #[test]
    fn oversized_entry_is_dropped() {
        let mut input = sample_input();
        let huge_org = "x".repeat(MAX_LOG_ENTRY_BYTES + 1024);
        let entry = LogEntry::new(
            &huge_org,
            {
                input.path = "/";
                input
            },
            timestamp(),
        );
        assert!(entry.to_json_bytes().is_none());
    }

    #[test]
    fn actions_use_wire_names() {
        assert_eq!(Action::Allowed.as_str(), "allowed");
        assert_eq!(Action::RateLimited.as_str(), "rate_limited");
        assert_eq!(Action::Blocked.as_str(), "blocked");
        assert_eq!(Action::Malicious.as_str(), "malicious");
        assert_eq!(
            serde_json::to_string(&Action::RateLimited).unwrap(),
            "\"rate_limited\""
        );
    }

    #[test]
    fn ulids_are_time_ordered() {
        let early = LogEntry::new("org", sample_input(), datetime!(2026-01-01 00:00:00 UTC));
        let late = LogEntry::new("org", sample_input(), datetime!(2026-01-01 00:00:01 UTC));
        assert!(early.id < late.id);
    }
}
