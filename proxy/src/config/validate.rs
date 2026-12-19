//! Config envelope and document validation.
//!
//! Validation order follows `docs/configuration.md`: payload size, envelope
//! shape, JSON Schema (types, ranges, enums, unknown fields), typed decode, then
//! semantic checks. Errors carry JSON Pointers into the config document;
//! envelope failures use the empty pointer `""`.

use std::collections::HashSet;
use std::sync::LazyLock;

use jsonschema::Validator;
use jsonschema::error::ValidationErrorKind;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use url::Url;

use super::model::{Config, ConfigEnvelope, SUPPORTED_SCHEMA_VERSION, SequenceType};
use crate::client_ip::parse_network;
use crate::upstream_policy::{PolicyError, UpstreamPolicy};

static SCHEMA_VALIDATOR: LazyLock<Validator> = LazyLock::new(|| {
    let schema: Value = serde_json::from_str(include_str!("../../schema/config.schema.json"))
        .expect("embedded config schema is valid JSON");
    jsonschema::validator_for(&schema).expect("embedded config schema compiles")
});

/// One validation problem with a JSON Pointer into the config document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValidationError {
    /// JSON Pointer into the config document; `""` for envelope-level errors.
    pub path: String,
    /// Human-readable explanation.
    pub message: String,
}

impl ValidationError {
    /// Creates a validation error.
    pub fn new(path: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            message: message.into(),
        }
    }
}

/// A rejected envelope. The version is preserved when it could be read so the
/// caller can publish a rejected acknowledgement for that version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidationFailure {
    /// Envelope version, when the field was present and a valid unsigned integer.
    pub version: Option<u64>,
    /// All problems found.
    pub errors: Vec<ValidationError>,
}

impl ValidationFailure {
    fn new(version: Option<u64>, errors: Vec<ValidationError>) -> Self {
        Self { version, errors }
    }
}

/// Validates raw config envelope bytes.
///
/// Oversized payloads are rejected before parsing. Invalid UTF-8 or JSON is an
/// envelope-level rejection.
pub fn validate_envelope_bytes(
    bytes: &[u8],
    max_bytes: usize,
    policy: &UpstreamPolicy,
) -> Result<ConfigEnvelope, ValidationFailure> {
    if bytes.len() > max_bytes {
        return Err(ValidationFailure::new(
            None,
            vec![ValidationError::new(
                "",
                format!("config payload exceeds maximum size of {max_bytes} bytes"),
            )],
        ));
    }

    let value: Value = serde_json::from_slice(bytes).map_err(|_| {
        ValidationFailure::new(
            None,
            vec![ValidationError::new(
                "",
                "config payload must be valid UTF-8 JSON",
            )],
        )
    })?;

    validate_envelope_value(&value, policy)
}

/// Validates an already-parsed config envelope JSON value.
pub fn validate_envelope_value(
    value: &Value,
    policy: &UpstreamPolicy,
) -> Result<ConfigEnvelope, ValidationFailure> {
    let Some(object) = value.as_object() else {
        return Err(ValidationFailure::new(
            None,
            vec![ValidationError::new(
                "",
                "config envelope must be a JSON object",
            )],
        ));
    };

    let mut envelope_errors = Vec::new();
    let allowed = ["version", "schema_version", "config"];
    for key in object.keys() {
        if !allowed.contains(&key.as_str()) {
            envelope_errors.push(ValidationError::new(
                "",
                format!("unknown envelope field `{key}`"),
            ));
        }
    }

    let version = match object.get("version") {
        Some(value) => match value.as_u64() {
            Some(version) => Some(version),
            None => {
                envelope_errors.push(ValidationError::new(
                    "",
                    "envelope field `version` must be an unsigned integer",
                ));
                None
            }
        },
        None => {
            envelope_errors.push(ValidationError::new(
                "",
                "envelope field `version` is required",
            ));
            None
        }
    };

    let schema_version = match object.get("schema_version") {
        Some(value) => match value.as_u64() {
            Some(version) if version == SUPPORTED_SCHEMA_VERSION => Some(version),
            Some(_) => {
                envelope_errors.push(ValidationError::new(
                    "",
                    format!("unsupported schema_version: expected {SUPPORTED_SCHEMA_VERSION}"),
                ));
                None
            }
            None => {
                envelope_errors.push(ValidationError::new(
                    "",
                    "envelope field `schema_version` must be an unsigned integer",
                ));
                None
            }
        },
        None => {
            envelope_errors.push(ValidationError::new(
                "",
                "envelope field `schema_version` is required",
            ));
            None
        }
    };

    let mut config_errors = Vec::new();
    let mut config = None;
    match object.get("config") {
        Some(value) => match validate_config_value(value, policy) {
            Ok(decoded) => config = Some(decoded),
            Err(errors) => config_errors = errors,
        },
        None => envelope_errors.push(ValidationError::new(
            "",
            "envelope field `config` is required",
        )),
    }

    if !envelope_errors.is_empty() || !config_errors.is_empty() {
        let mut errors = envelope_errors;
        errors.extend(config_errors);
        return Err(ValidationFailure::new(version, errors));
    }

    let (Some(version), Some(schema_version), Some(config)) = (version, schema_version, config)
    else {
        // All three are present and valid when no errors were collected.
        return Err(ValidationFailure::new(
            version,
            vec![ValidationError::new("", "config envelope is incomplete")],
        ));
    };

    Ok(ConfigEnvelope {
        version,
        schema_version,
        config,
    })
}

/// Validates a config document (the value under `config`).
pub fn validate_config_value(
    value: &Value,
    policy: &UpstreamPolicy,
) -> Result<Config, Vec<ValidationError>> {
    let mut schema_errors = collect_schema_errors(value);
    if !schema_errors.is_empty() {
        return Err(schema_errors.split_off(0));
    }

    let config: Config = serde_json::from_value(value.clone())
        .map_err(|_| vec![ValidationError::new("", "config could not be decoded")])?;

    let semantic_errors = semantic_errors(&config, policy);
    if semantic_errors.is_empty() {
        Ok(config)
    } else {
        Err(semantic_errors)
    }
}

fn collect_schema_errors(config: &Value) -> Vec<ValidationError> {
    let mut errors = Vec::new();
    for error in SCHEMA_VALIDATOR.iter_errors(config) {
        let base_path = error.instance_path().as_str();
        match error.kind() {
            ValidationErrorKind::AdditionalProperties { unexpected } => {
                for property in unexpected {
                    errors.push(ValidationError::new(
                        join_pointer(base_path, property),
                        format!("unknown field `{property}`"),
                    ));
                }
            }
            ValidationErrorKind::Required { property } => {
                let property = property.as_str().unwrap_or("");
                errors.push(ValidationError::new(
                    join_pointer(base_path, property),
                    format!("missing required field `{property}`"),
                ));
            }
            _ => {
                let message =
                    friendly_schema_message(base_path, error.kind(), &error.masked().to_string());
                errors.push(ValidationError::new(base_path.to_owned(), message));
            }
        }
    }
    errors
}

fn friendly_schema_message(path: &str, kind: &ValidationErrorKind, fallback: &str) -> String {
    if path.starts_with("/routes/") && path.ends_with("/id") {
        return "route id must match [A-Za-z0-9_-]{1,64}".to_owned();
    }
    if path.ends_with("/match/path_prefix") {
        match kind {
            ValidationErrorKind::Pattern { .. } => return "must start with /".to_owned(),
            ValidationErrorKind::MaxLength { .. } => {
                return "must be at most 256 characters".to_owned();
            }
            _ => {}
        }
    }
    if path.ends_with("/ban_seconds")
        && matches!(
            kind,
            ValidationErrorKind::Minimum { .. }
                | ValidationErrorKind::Maximum { .. }
                | ValidationErrorKind::Type { .. }
        )
    {
        return "must be between 1 and 2592000, or null".to_owned();
    }
    fallback.to_owned()
}

fn join_pointer(base: &str, segment: &str) -> String {
    let escaped = segment.replace('~', "~0").replace('/', "~1");
    if base.is_empty() {
        format!("/{escaped}")
    } else {
        format!("{base}/{escaped}")
    }
}

fn semantic_errors(config: &Config, policy: &UpstreamPolicy) -> Vec<ValidationError> {
    let mut errors = Vec::new();

    let mut seen_ids = HashSet::new();
    for (index, route) in config.routes.iter().enumerate() {
        if !seen_ids.insert(route.id.as_str()) {
            errors.push(ValidationError::new(
                format!("/routes/{index}/id"),
                "route id must be unique",
            ));
        }
        if let Some(methods) = &route.match_config.methods {
            for (method_index, method) in methods.iter().enumerate() {
                if http::Method::from_bytes(method.as_bytes()).is_err() {
                    errors.push(ValidationError::new(
                        format!("/routes/{index}/match/methods/{method_index}"),
                        "must be a valid HTTP method",
                    ));
                }
            }
        }
        validate_upstream_url(
            &route.upstream.url,
            &format!("/routes/{index}/upstream/url"),
            policy,
            &mut errors,
        );
    }

    for (index, trusted) in config.trusted_ips.iter().enumerate() {
        if parse_network(trusted).is_none() {
            errors.push(ValidationError::new(
                format!("/trusted_ips/{index}"),
                "must be a valid IP address or CIDR range",
            ));
        }
    }

    for (index, sequence) in config.detection.custom_sequences.iter().enumerate() {
        if sequence.sequence_type == SequenceType::Hex {
            let path = format!("/detection/custom_sequences/{index}/value");
            if !sequence.value.len().is_multiple_of(2) {
                errors.push(ValidationError::new(
                    path,
                    "hex value must have an even number of digits",
                ));
            } else if !sequence.value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                errors.push(ValidationError::new(
                    path,
                    "hex value must contain only hex digits",
                ));
            }
        }
    }

    errors
}

/// Validates a route upstream URL and appends a config-pointer error.
pub(crate) fn validate_upstream_url(
    value: &str,
    path: &str,
    policy: &UpstreamPolicy,
    errors: &mut Vec<ValidationError>,
) {
    let parsed = match Url::parse(value) {
        Ok(url) if matches!(url.scheme(), "http" | "https") && url.host().is_some() => url,
        _ => {
            errors.push(ValidationError::new(
                path,
                "must be a valid http or https URL",
            ));
            return;
        }
    };

    if let Err(error) = policy.validate_url(&parsed) {
        errors.push(ValidationError::new(path, policy_error_message(&error)));
    }
}

pub(crate) fn policy_error_message(error: &PolicyError) -> String {
    match error {
        PolicyError::CredentialsNotAllowed => "must not include credentials".to_owned(),
        PolicyError::Denied => "upstream target is denied by policy".to_owned(),
        PolicyError::OwnListener => "must not target the proxy listener".to_owned(),
        PolicyError::UnsupportedScheme
        | PolicyError::MissingHost
        | PolicyError::InvalidHostGateway(_) => "must be a valid http or https URL".to_owned(),
        PolicyError::InvalidDenyEntry(_) => "upstream policy is invalid".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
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

    fn envelope(config: Value) -> Value {
        json!({ "version": 7, "schema_version": 1, "config": config })
    }

    fn errors_from_bad_config(config: Value) -> Vec<ValidationError> {
        validate_envelope_value(&envelope(config), &policy())
            .unwrap_err()
            .errors
    }

    #[test]
    fn accepts_empty_and_full_configs() {
        let config = validate_config_value(&json!({}), &policy()).unwrap();
        assert_eq!(config, Config::default());

        let full = json!({
            "client_ip": { "source": "x_forwarded_for" },
            "trusted_ips": ["203.0.113.10", "10.0.0.0/24"],
            "routes": [
                {
                    "id": "users-api",
                    "name": "Users API",
                    "match": { "path_prefix": "/api/users", "methods": ["GET", "POST"] },
                    "upstream": { "url": "https://users.internal.example.com", "timeout_ms": 10000 },
                    "strip_prefix": false,
                    "rate_limit": { "requests": 30, "per": "minute" }
                },
                {
                    "id": "everything-else",
                    "match": { "path_prefix": "/" },
                    "upstream": { "url": "https://app.internal.example.com" }
                }
            ],
            "rate_limit": { "enabled": true, "requests": 100, "per": "minute" },
            "detection": {
                "enabled": true,
                "action": "block",
                "inspect": ["path", "query", "headers", "body"],
                "max_body_bytes": 8192,
                "builtin": {
                    "sql_injection": true,
                    "path_traversal": true,
                    "xss": true,
                    "command_injection": true,
                    "null_bytes": true
                },
                "custom_sequences": [
                    { "name": "scanner", "type": "text", "value": "sqlmap", "case_insensitive": true },
                    { "name": "crlf", "type": "hex", "value": "0d0a0d0a" }
                ]
            },
            "auto_block": {
                "enabled": true,
                "rules": [
                    { "on": "rate_limit_exceeded", "threshold": 10, "window_seconds": 60, "ban_seconds": 900 },
                    { "on": "malicious_request", "threshold": 3, "window_seconds": 300, "ban_seconds": 86400 }
                ]
            }
        });
        let decoded = validate_config_value(&full, &policy()).unwrap();
        assert_eq!(decoded.routes.len(), 2);
        assert_eq!(decoded.detection.custom_sequences.len(), 2);
    }

    #[test]
    fn rejects_unknown_fields_with_field_paths() {
        let errors = errors_from_bad_config(json!({
            "routes": [{
                "id": "api",
                "match": { "path_prefix": "/" },
                "upstream": { "url": "http://example.com" },
                "typo": true
            }]
        }));
        assert!(
            errors
                .iter()
                .any(|e| e.path == "/routes/0/typo" && e.message.contains("unknown field"))
        );

        let errors = errors_from_bad_config(json!({ "unexpected": 1 }));
        assert!(
            errors
                .iter()
                .any(|e| e.path == "/unexpected" && e.message.contains("unknown field"))
        );
    }

    #[test]
    fn reports_missing_required_fields_at_the_field() {
        let errors = errors_from_bad_config(json!({
            "routes": [{ "id": "api", "match": { "path_prefix": "/" } }]
        }));
        assert!(
            errors
                .iter()
                .any(|e| e.path == "/routes/0/upstream" && e.message.contains("missing required"))
        );
    }

    #[test]
    fn rejects_bad_route_ids() {
        for (id, ok) in [("good-id_1", true), ("bad id", false), ("", false)] {
            let config = json!({
                "routes": [{ "id": id, "match": { "path_prefix": "/" }, "upstream": { "url": "http://example.com" } }]
            });
            let result = validate_config_value(&config, &policy());
            if ok {
                assert!(result.is_ok(), "{id} should be valid");
            } else {
                let errors = result.unwrap_err();
                let error = errors.iter().find(|e| e.path == "/routes/0/id").unwrap();
                assert!(error.message.contains("route id must match"));
            }
        }
    }

    #[test]
    fn rejects_duplicate_route_ids() {
        let errors = errors_from_bad_config(json!({
            "routes": [
                { "id": "dup", "match": { "path_prefix": "/a" }, "upstream": { "url": "http://example.com" } },
                { "id": "dup", "match": { "path_prefix": "/b" }, "upstream": { "url": "http://example.com" } }
            ]
        }));
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0].path, "/routes/1/id");
        assert!(errors[0].message.contains("unique"));
    }

    #[test]
    fn rejects_invalid_trusted_ips() {
        let errors = errors_from_bad_config(json!({
            "trusted_ips": ["203.0.113.10", "10.0.0.0/8", "nope", "10.0.0.0/99"]
        }));
        assert_eq!(errors.len(), 2);
        assert_eq!(errors[0].path, "/trusted_ips/2");
        assert_eq!(errors[1].path, "/trusted_ips/3");
        assert!(errors[0].message.contains("valid IP address or CIDR"));
    }

    #[test]
    fn rejects_invalid_hex_and_upstream_urls() {
        let errors = errors_from_bad_config(json!({
            "routes": [
                { "id": "a", "match": { "path_prefix": "/a" }, "upstream": { "url": "ftp://example.com" } },
                { "id": "b", "match": { "path_prefix": "/b" }, "upstream": { "url": "http://user:pass@example.com" } },
                { "id": "c", "match": { "path_prefix": "/c" }, "upstream": { "url": "http://backend:8080" } }
            ],
            "detection": {
                "custom_sequences": [
                    { "name": "odd", "type": "hex", "value": "0d0a0" },
                    { "name": "bad", "type": "hex", "value": "zz" }
                ]
            }
        }));
        let paths: Vec<&str> = errors.iter().map(|e| e.path.as_str()).collect();
        assert!(paths.contains(&"/routes/0/upstream/url"));
        assert!(paths.contains(&"/routes/1/upstream/url"));
        assert!(paths.contains(&"/routes/2/upstream/url"));
        assert!(paths.contains(&"/detection/custom_sequences/0/value"));
        assert!(paths.contains(&"/detection/custom_sequences/1/value"));
        assert!(errors.iter().any(|e| e.message.contains("even number")));
        assert!(errors.iter().any(|e| e.message.contains("credentials")));
        assert!(errors.iter().any(|e| e.message.contains("denied")));
    }

    #[test]
    fn enforces_limits_and_ranges_at_field_pointers() {
        let routes: Vec<Value> = (0..51)
            .map(|index| {
                json!({
                    "id": format!("r{index}"),
                    "match": { "path_prefix": "/" },
                    "upstream": { "url": "http://example.com" }
                })
            })
            .collect();
        let errors = errors_from_bad_config(json!({
            "routes": routes,
            "rate_limit": { "requests": 0, "per": "fortnight" },
            "detection": { "max_body_bytes": 65537, "custom_sequences": [{ "name": "x", "type": "hex", "value": "" }] },
            "auto_block": { "rules": [
                { "on": "malicious_request", "threshold": 0, "window_seconds": 86401, "ban_seconds": 0 }
            ] },
            "trusted_ips": (0..101).map(|i| format!("10.0.0.{i}")).collect::<Vec<_>>()
        }));
        let paths: Vec<&str> = errors.iter().map(|e| e.path.as_str()).collect();
        assert!(paths.contains(&"/routes"));
        assert!(paths.contains(&"/rate_limit/requests"));
        assert!(paths.contains(&"/rate_limit/per"));
        assert!(paths.contains(&"/detection/max_body_bytes"));
        assert!(paths.contains(&"/detection/custom_sequences/0/value"));
        assert!(paths.contains(&"/auto_block/rules/0/threshold"));
        assert!(paths.contains(&"/auto_block/rules/0/window_seconds"));
        assert!(paths.contains(&"/auto_block/rules/0/ban_seconds"));
        assert!(paths.contains(&"/trusted_ips"));
        let ban = errors
            .iter()
            .find(|e| e.path == "/auto_block/rules/0/ban_seconds")
            .unwrap();
        assert!(ban.message.contains("between 1 and 2592000"));
    }

    #[test]
    fn allows_null_permanent_ban() {
        let config = json!({
            "auto_block": { "rules": [
                { "on": "malicious_request", "threshold": 1, "window_seconds": 1, "ban_seconds": null }
            ] }
        });
        assert!(validate_config_value(&config, &policy()).is_ok());
    }

    #[test]
    fn envelope_errors_use_empty_pointer() {
        let cases = [
            json!([]),
            json!({ "version": 1, "schema_version": 1 }),
            json!({ "version": "1", "schema_version": 1, "config": {} }),
            json!({ "version": 1, "schema_version": 2, "config": {} }),
            json!({ "version": 1, "schema_version": 1, "config": {}, "extra": true }),
        ];
        for value in cases {
            let failure = validate_envelope_value(&value, &policy()).unwrap_err();
            assert!(!failure.errors.is_empty());
            assert!(failure.errors.iter().all(|error| error.path.is_empty()));
        }
    }

    #[test]
    fn rejection_keeps_version_for_ack_when_available() {
        let failure = validate_envelope_value(
            &json!({
                "version": 7,
                "schema_version": 1,
                "config": { "trusted_ips": ["bad"] }
            }),
            &policy(),
        )
        .unwrap_err();
        assert_eq!(failure.version, Some(7));
        assert_eq!(failure.errors[0].path, "/trusted_ips/0");

        let failure = validate_envelope_value(
            &json!({ "version": 7, "schema_version": 99, "config": {} }),
            &policy(),
        )
        .unwrap_err();
        assert_eq!(failure.version, Some(7));
        assert!(failure.errors[0].message.contains("schema_version"));
    }

    #[test]
    fn rejects_oversized_and_malformed_bytes_before_parsing() {
        let too_big = vec![b' '; 101];
        let failure = validate_envelope_bytes(&too_big, 100, &policy()).unwrap_err();
        assert_eq!(failure.version, None);
        assert!(failure.errors[0].message.contains("maximum size"));

        let failure = validate_envelope_bytes(b"not-json", 100, &policy()).unwrap_err();
        assert_eq!(failure.version, None);
        assert!(failure.errors[0].message.contains("valid UTF-8 JSON"));
    }
}
