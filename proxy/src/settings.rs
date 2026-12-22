//! Process settings read from the environment at startup.
//!
//! The environment contract is defined in `docs/configuration.md`. Settings are
//! parsed once and treated as immutable for the lifetime of the process.
//! Secrets are wrapped so they cannot be printed by accident.

use std::collections::HashMap;
use std::fmt;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

use thiserror::Error;

/// A string that must not appear in logs or `Debug` output.
#[derive(Clone, PartialEq, Eq)]
pub struct SecretString(String);

impl SecretString {
    /// Wraps a secret value.
    pub fn new(value: String) -> Self {
        Self(value)
    }

    /// Returns the secret value to the code that needs it.
    pub fn expose_secret(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for SecretString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<redacted>")
    }
}

impl fmt::Display for SecretString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<redacted>")
    }
}

/// Operational log output format.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LogFormat {
    /// Structured JSON lines.
    #[default]
    Json,
    /// Human-readable output for local development.
    Pretty,
}

impl LogFormat {
    fn parse(value: &str) -> Result<Self, SettingsError> {
        match value.trim() {
            "json" => Ok(Self::Json),
            "pretty" => Ok(Self::Pretty),
            _ => Err(SettingsError::invalid(
                "PROXYMA_LOG_FORMAT",
                "must be `json` or `pretty`",
            )),
        }
    }
}

/// Process settings parsed from `PROXYMA_*` environment variables.
#[derive(Debug, Clone)]
pub struct Settings {
    /// Organisation UUID. Required in every mode.
    pub org_id: String,
    /// NATS server URL. Required unless `config_file` is set.
    pub nats_url: Option<String>,
    /// Path to a NATS credentials file. Takes precedence over inline credentials.
    pub nats_creds_file: Option<PathBuf>,
    /// Inline NATS credentials. Development fallback only.
    pub nats_creds: Option<SecretString>,
    /// Optional CA certificate file for a private NATS CA.
    pub nats_ca_file: Option<PathBuf>,
    /// Require TLS to NATS.
    pub nats_tls_required: bool,
    /// Durable config consumer name. Defaults to `config_<org_id>`.
    pub config_consumer: String,
    /// NATS inbox prefix. Defaults to `_INBOX.<org_id>`.
    pub inbox_prefix: String,

    /// HTTP listener address.
    pub listen_addr: SocketAddr,
    /// Maximum concurrent client connections.
    pub max_connections: usize,
    /// Maximum time to read request headers.
    pub header_read_timeout: Duration,
    /// Maximum number of request headers.
    pub max_headers: usize,
    /// Maximum size of the request line plus headers.
    pub max_header_bytes: usize,
    /// Keep-alive idle timeout for client connections.
    pub client_idle_timeout: Duration,
    /// Maximum gap between client request-body frames.
    pub client_body_idle_timeout: Duration,
    /// Maximum gap between upstream response-body frames.
    pub upstream_body_idle_timeout: Duration,
    /// Optional hard cap on request bodies. Zero means no hard cap.
    pub max_request_body_bytes: u64,
    /// How long to wait for in-flight connections on shutdown.
    pub shutdown_grace: Duration,

    /// Allow loopback, private and host upstreams.
    pub allow_private_upstreams: bool,
    /// Raw operator-supplied upstream deny entries.
    pub upstream_deny: Vec<String>,
    /// Host used when rewriting loopback upstream hosts.
    pub host_gateway: String,
    /// Rewrite `localhost`, `127.0.0.1` and `::1` to `host_gateway`.
    pub rewrite_localhost: bool,

    /// Heartbeat publish interval.
    pub heartbeat_interval: Duration,
    /// Bounded request-log channel capacity.
    pub log_buffer: usize,
    /// Maximum active bans per organisation.
    pub ban_cap: usize,
    /// Interval for sweeping expired bans.
    pub ban_sweep_interval: Duration,
    /// Maximum entries in each rate-limit/violation counter map.
    pub rate_limit_capacity: usize,
    /// Maximum accepted config envelope size.
    pub max_config_bytes: usize,

    /// Operational log format.
    pub log_format: LogFormat,
    /// Development-only JSON config file. Overrides the NATS config consumer.
    pub config_file: Option<PathBuf>,
}

/// A settings parsing error. Messages name the variable, never its secret value.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum SettingsError {
    /// A required setting was not provided.
    #[error("missing required setting {0}")]
    Missing(&'static str),
    /// A setting was present but invalid.
    #[error("invalid value for {setting}: {message}")]
    Invalid {
        /// Environment variable name.
        setting: &'static str,
        /// Why the value was rejected.
        message: String,
    },
}

impl SettingsError {
    fn invalid(setting: &'static str, message: impl Into<String>) -> Self {
        Self::Invalid {
            setting,
            message: message.into(),
        }
    }
}

impl Settings {
    /// Reads settings from the process environment.
    pub fn from_env() -> Result<Self, SettingsError> {
        let settings = Self::from_source(|name| std::env::var(name).ok())?;
        settings.log_warnings();
        Ok(settings)
    }

    /// Reads settings from a map. Mostly useful for tests and embedded use.
    pub fn from_map(values: &HashMap<String, String>) -> Result<Self, SettingsError> {
        Self::from_source(|name| values.get(name).cloned())
    }

    fn from_source<F>(get: F) -> Result<Self, SettingsError>
    where
        F: Fn(&str) -> Option<String>,
    {
        let org_id = get("PROXYMA_ORG_ID").ok_or(SettingsError::Missing("PROXYMA_ORG_ID"))?;
        let org_id = org_id.trim();
        if !is_uuid(org_id) {
            return Err(SettingsError::invalid("PROXYMA_ORG_ID", "must be a UUID"));
        }
        let org_id = org_id.to_owned();

        let nats_url = get("PROXYMA_NATS_URL");
        if let Some(url) = &nats_url {
            validate_nats_url(url)?;
        }
        let nats_url = nats_url.map(|s| s.trim().to_owned());

        let config_file = get("PROXYMA_CONFIG_FILE").map(PathBuf::from);
        if nats_url.is_none() && config_file.is_none() {
            return Err(SettingsError::Missing("PROXYMA_NATS_URL"));
        }

        let nats_creds_file = get("PROXYMA_NATS_CREDS_FILE").map(PathBuf::from);
        let nats_creds = get("PROXYMA_NATS_CREDS").map(SecretString::new);
        let nats_ca_file = get("PROXYMA_NATS_CA_FILE").map(PathBuf::from);
        let nats_tls_required = parse_bool(&get, "PROXYMA_NATS_TLS_REQUIRED", false)?;

        let config_consumer = match get("PROXYMA_CONFIG_CONSUMER") {
            Some(value) => {
                let value = value.trim();
                if value.is_empty() || !is_consumer_name(value) {
                    return Err(SettingsError::invalid(
                        "PROXYMA_CONFIG_CONSUMER",
                        "must be a non-empty consumer name containing only letters, digits, `_` or `-`",
                    ));
                }
                value.to_owned()
            }
            None => format!("config_{org_id}"),
        };

        let inbox_prefix = match get("PROXYMA_INBOX_PREFIX") {
            Some(value) => {
                let value = value.trim();
                if value.is_empty()
                    || value.contains(char::is_whitespace)
                    || value.contains(['*', '>'])
                {
                    return Err(SettingsError::invalid(
                        "PROXYMA_INBOX_PREFIX",
                        "must be a non-empty prefix without whitespace or wildcards",
                    ));
                }
                value.to_owned()
            }
            None => format!("_INBOX.{org_id}"),
        };

        let listen_addr = match get("PROXYMA_LISTEN_ADDR") {
            Some(value) => value.trim().parse::<SocketAddr>().map_err(|_| {
                SettingsError::invalid(
                    "PROXYMA_LISTEN_ADDR",
                    "must be a socket address such as 0.0.0.0:8080",
                )
            })?,
            None => "0.0.0.0:8080"
                .parse()
                .expect("default listen address is valid"),
        };

        let max_connections = parse_usize(&get, "PROXYMA_MAX_CONNECTIONS", 1024, true)?;
        let header_read_timeout = parse_duration(
            &get,
            "PROXYMA_HEADER_READ_TIMEOUT",
            Duration::from_secs(10),
            false,
        )?;
        let max_headers = parse_usize(&get, "PROXYMA_MAX_HEADERS", 100, true)?;
        let max_header_bytes = parse_usize(&get, "PROXYMA_MAX_HEADER_BYTES", 32_768, true)?;
        let client_idle_timeout = parse_duration(
            &get,
            "PROXYMA_CLIENT_IDLE_TIMEOUT",
            Duration::from_secs(60),
            false,
        )?;
        let client_body_idle_timeout = parse_duration(
            &get,
            "PROXYMA_CLIENT_BODY_IDLE_TIMEOUT",
            Duration::from_secs(30),
            false,
        )?;
        let upstream_body_idle_timeout = parse_duration(
            &get,
            "PROXYMA_UPSTREAM_BODY_IDLE_TIMEOUT",
            Duration::from_secs(30),
            false,
        )?;
        let max_request_body_bytes = match get("PROXYMA_MAX_REQUEST_BODY_BYTES") {
            Some(value) => value.trim().parse::<u64>().map_err(|_| {
                SettingsError::invalid(
                    "PROXYMA_MAX_REQUEST_BODY_BYTES",
                    "must be a non-negative integer number of bytes",
                )
            })?,
            None => 0,
        };
        let shutdown_grace = parse_duration(
            &get,
            "PROXYMA_SHUTDOWN_GRACE",
            Duration::from_secs(10),
            true,
        )?;

        let allow_private_upstreams = parse_bool(&get, "PROXYMA_ALLOW_PRIVATE_UPSTREAMS", true)?;
        let upstream_deny = match get("PROXYMA_UPSTREAM_DENY") {
            Some(value) => value
                .split(',')
                .map(str::trim)
                .filter(|entry| !entry.is_empty())
                .map(str::to_owned)
                .collect(),
            None => Vec::new(),
        };
        let host_gateway = match get("PROXYMA_HOST_GATEWAY") {
            Some(value) => {
                let value = value.trim();
                validate_host_gateway(value)?;
                value.to_owned()
            }
            None => "host.docker.internal".to_owned(),
        };
        let rewrite_localhost = parse_bool(&get, "PROXYMA_REWRITE_LOCALHOST", true)?;

        let heartbeat_interval = parse_duration(
            &get,
            "PROXYMA_HEARTBEAT_INTERVAL",
            Duration::from_secs(5),
            false,
        )?;
        let log_buffer = parse_usize(&get, "PROXYMA_LOG_BUFFER", 10_000, true)?;
        let ban_cap = parse_usize(&get, "PROXYMA_BAN_CAP", 10_000, true)?;
        let ban_sweep_interval = parse_duration(
            &get,
            "PROXYMA_BAN_SWEEP_INTERVAL",
            Duration::from_secs(60),
            false,
        )?;
        let rate_limit_capacity = parse_usize(&get, "PROXYMA_RATE_LIMIT_CAPACITY", 100_000, true)?;
        let max_config_bytes = parse_usize(&get, "PROXYMA_MAX_CONFIG_BYTES", 1_048_576, true)?;

        let log_format = match get("PROXYMA_LOG_FORMAT") {
            Some(value) => LogFormat::parse(&value)?,
            None => LogFormat::Json,
        };

        Ok(Self {
            org_id,
            nats_url,
            nats_creds_file,
            nats_creds,
            nats_ca_file,
            nats_tls_required,
            config_consumer,
            inbox_prefix,
            listen_addr,
            max_connections,
            header_read_timeout,
            max_headers,
            max_header_bytes,
            client_idle_timeout,
            client_body_idle_timeout,
            upstream_body_idle_timeout,
            max_request_body_bytes,
            shutdown_grace,
            allow_private_upstreams,
            upstream_deny,
            host_gateway,
            rewrite_localhost,
            heartbeat_interval,
            log_buffer,
            ban_cap,
            ban_sweep_interval,
            rate_limit_capacity,
            max_config_bytes,
            log_format,
            config_file,
        })
    }

    /// Emits non-fatal warnings about precedence between settings.
    pub fn warnings(&self) -> Vec<&'static str> {
        let mut warnings = Vec::new();
        if self.nats_creds_file.is_some() && self.nats_creds.is_some() {
            warnings.push(
                "PROXYMA_NATS_CREDS_FILE and PROXYMA_NATS_CREDS are both set; the credentials file takes precedence",
            );
        }
        if self.config_file.is_some() && self.nats_url.is_some() {
            warnings.push("PROXYMA_CONFIG_FILE is set; it overrides the NATS config consumer");
        }
        warnings
    }

    fn log_warnings(&self) {
        for warning in self.warnings() {
            tracing::warn!("{warning}");
        }
    }

    /// Whether the proxy has enough NATS settings to use NATS.
    pub fn nats_enabled(&self) -> bool {
        self.nats_url.is_some()
    }
}

fn parse_bool<F>(get: &F, name: &'static str, default: bool) -> Result<bool, SettingsError>
where
    F: Fn(&str) -> Option<String>,
{
    match get(name) {
        Some(value) => match value.trim() {
            "true" => Ok(true),
            "false" => Ok(false),
            _ => Err(SettingsError::invalid(name, "must be `true` or `false`")),
        },
        None => Ok(default),
    }
}

fn parse_usize<F>(
    get: &F,
    name: &'static str,
    default: usize,
    nonzero: bool,
) -> Result<usize, SettingsError>
where
    F: Fn(&str) -> Option<String>,
{
    match get(name) {
        Some(value) => {
            let parsed = value
                .trim()
                .parse::<usize>()
                .map_err(|_| SettingsError::invalid(name, "must be a non-negative integer"))?;
            if nonzero && parsed == 0 {
                return Err(SettingsError::invalid(name, "must be greater than zero"));
            }
            Ok(parsed)
        }
        None => Ok(default),
    }
}

fn parse_duration<F>(
    get: &F,
    name: &'static str,
    default: Duration,
    allow_zero: bool,
) -> Result<Duration, SettingsError>
where
    F: Fn(&str) -> Option<String>,
{
    match get(name) {
        Some(value) => {
            let parsed = parse_human_duration(value.trim()).ok_or_else(|| {
                SettingsError::invalid(name, "must be a duration such as 500ms, 10s or 1m")
            })?;
            if parsed.is_zero() && !allow_zero {
                return Err(SettingsError::invalid(name, "must be greater than zero"));
            }
            Ok(parsed)
        }
        None => Ok(default),
    }
}

fn parse_human_duration(value: &str) -> Option<Duration> {
    let bytes = value.as_bytes();
    let mut index = 0;
    let mut total = Duration::ZERO;
    let mut components = 0;

    while index < bytes.len() {
        while index < bytes.len() && bytes[index].is_ascii_whitespace() {
            index += 1;
        }
        if index >= bytes.len() {
            break;
        }

        let number_start = index;
        while index < bytes.len() && bytes[index].is_ascii_digit() {
            index += 1;
        }
        if index == number_start {
            return None;
        }
        let number: u64 = value[number_start..index].parse().ok()?;

        while index < bytes.len() && bytes[index].is_ascii_whitespace() {
            index += 1;
        }
        let unit_start = index;
        while index < bytes.len() && bytes[index].is_ascii_alphabetic() {
            index += 1;
        }
        if index == unit_start {
            return None;
        }
        let nanos_per_unit: u64 = match &value[unit_start..index] {
            "ns" => 1,
            "us" => 1_000,
            "ms" => 1_000_000,
            "s" => 1_000_000_000,
            "m" => 60 * 1_000_000_000,
            "h" => 60 * 60 * 1_000_000_000,
            "d" => 24 * 60 * 60 * 1_000_000_000,
            "w" => 7 * 24 * 60 * 60 * 1_000_000_000,
            _ => return None,
        };
        let nanos = number.checked_mul(nanos_per_unit)?;
        total = total.checked_add(Duration::from_nanos(nanos))?;
        components += 1;
    }

    (components > 0).then_some(total)
}

fn is_uuid(value: &str) -> bool {
    if value.len() != 36 {
        return false;
    }
    value.bytes().enumerate().all(|(index, byte)| match index {
        8 | 13 | 18 | 23 => byte == b'-',
        _ => byte.is_ascii_hexdigit(),
    })
}

fn validate_nats_url(value: &str) -> Result<(), SettingsError> {
    let trimmed = value.trim();
    let parsed = url::Url::parse(trimmed).map_err(|_| {
        SettingsError::invalid("PROXYMA_NATS_URL", "must be a valid nats:// or tls:// URL")
    })?;
    if !matches!(parsed.scheme(), "nats" | "tls") {
        return Err(SettingsError::invalid(
            "PROXYMA_NATS_URL",
            "must use the nats:// or tls:// scheme",
        ));
    }
    if parsed.host_str().is_none() {
        return Err(SettingsError::invalid(
            "PROXYMA_NATS_URL",
            "must include a host",
        ));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(SettingsError::invalid(
            "PROXYMA_NATS_URL",
            "must not contain credentials",
        ));
    }
    Ok(())
}

fn is_consumer_name(value: &str) -> bool {
    value
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

fn validate_host_gateway(value: &str) -> Result<(), SettingsError> {
    if value.is_empty() {
        return Err(SettingsError::invalid(
            "PROXYMA_HOST_GATEWAY",
            "must not be empty",
        ));
    }
    if value
        .chars()
        .any(|c| c.is_whitespace() || matches!(c, '/' | '?' | '#' | '@'))
    {
        return Err(SettingsError::invalid(
            "PROXYMA_HOST_GATEWAY",
            "must be a host name or IP address without a scheme, path or credentials",
        ));
    }
    if value.starts_with('[') || value.ends_with(']') {
        // Brackets are accepted only around a valid IPv6 literal.
        let inner = value.trim_start_matches('[').trim_end_matches(']');
        if value.starts_with('[')
            && value.ends_with(']')
            && inner.parse::<std::net::Ipv6Addr>().is_ok()
        {
            return Ok(());
        }
        return Err(SettingsError::invalid(
            "PROXYMA_HOST_GATEWAY",
            "must be a valid host name or IP address",
        ));
    }
    if value.parse::<std::net::IpAddr>().is_ok() {
        return Ok(());
    }
    let valid_hostname = value.len() <= 253
        && value.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        });
    if valid_hostname {
        Ok(())
    } else {
        Err(SettingsError::invalid(
            "PROXYMA_HOST_GATEWAY",
            "must be a valid host name or IP address",
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn minimal() -> HashMap<String, String> {
        HashMap::from([
            (
                "PROXYMA_ORG_ID".to_owned(),
                "00000000-0000-0000-0000-000000000000".to_owned(),
            ),
            (
                "PROXYMA_NATS_URL".to_owned(),
                "nats://127.0.0.1:4222".to_owned(),
            ),
        ])
    }

    #[test]
    fn parses_minimal_defaults() {
        let settings = Settings::from_map(&minimal()).unwrap();
        assert_eq!(settings.org_id, "00000000-0000-0000-0000-000000000000");
        assert_eq!(settings.nats_url.as_deref(), Some("nats://127.0.0.1:4222"));
        assert_eq!(
            settings.config_consumer,
            "config_00000000-0000-0000-0000-000000000000"
        );
        assert_eq!(
            settings.inbox_prefix,
            "_INBOX.00000000-0000-0000-0000-000000000000"
        );
        assert_eq!(settings.listen_addr, "0.0.0.0:8080".parse().unwrap());
        assert_eq!(settings.max_connections, 1024);
        assert_eq!(settings.header_read_timeout, Duration::from_secs(10));
        assert_eq!(settings.max_headers, 100);
        assert_eq!(settings.max_header_bytes, 32_768);
        assert_eq!(settings.client_idle_timeout, Duration::from_secs(60));
        assert_eq!(settings.client_body_idle_timeout, Duration::from_secs(30));
        assert_eq!(settings.upstream_body_idle_timeout, Duration::from_secs(30));
        assert_eq!(settings.max_request_body_bytes, 0);
        assert_eq!(settings.shutdown_grace, Duration::from_secs(10));
        assert!(settings.allow_private_upstreams);
        assert!(settings.rewrite_localhost);
        assert_eq!(settings.host_gateway, "host.docker.internal");
        assert_eq!(settings.heartbeat_interval, Duration::from_secs(5));
        assert_eq!(settings.log_buffer, 10_000);
        assert_eq!(settings.ban_cap, 10_000);
        assert_eq!(settings.ban_sweep_interval, Duration::from_secs(60));
        assert_eq!(settings.rate_limit_capacity, 100_000);
        assert_eq!(settings.max_config_bytes, 1_048_576);
        assert_eq!(settings.log_format, LogFormat::Json);
        assert!(settings.nats_enabled());
        assert!(settings.warnings().is_empty());
    }

    #[test]
    fn requires_org_id_and_a_config_source() {
        let mut values = minimal();
        values.remove("PROXYMA_ORG_ID");
        assert_eq!(
            Settings::from_map(&values).unwrap_err(),
            SettingsError::Missing("PROXYMA_ORG_ID")
        );

        let mut values = minimal();
        values.remove("PROXYMA_NATS_URL");
        assert_eq!(
            Settings::from_map(&values).unwrap_err(),
            SettingsError::Missing("PROXYMA_NATS_URL")
        );

        values.insert("PROXYMA_CONFIG_FILE".into(), "/tmp/config.json".into());
        let settings = Settings::from_map(&values).unwrap();
        assert!(!settings.nats_enabled());
        assert_eq!(
            settings.config_file,
            Some(PathBuf::from("/tmp/config.json"))
        );
    }

    #[test]
    fn org_id_must_be_uuid() {
        for bad in [
            "",
            "not-a-uuid",
            "00000000-0000-0000-0000-00000000000g",
            "00000000000000000000000000000000",
        ] {
            let mut values = minimal();
            values.insert("PROXYMA_ORG_ID".into(), bad.into());
            assert!(matches!(
                Settings::from_map(&values),
                Err(SettingsError::Invalid {
                    setting: "PROXYMA_ORG_ID",
                    ..
                })
            ));
        }
    }

    #[test]
    fn parses_explicit_values() {
        let mut values = minimal();
        values.extend([
            (
                "PROXYMA_NATS_CREDS_FILE".into(),
                "/run/secrets/nats.creds".into(),
            ),
            ("PROXYMA_NATS_CA_FILE".into(), "/run/secrets/ca.pem".into()),
            ("PROXYMA_NATS_TLS_REQUIRED".into(), "true".into()),
            ("PROXYMA_CONFIG_CONSUMER".into(), "custom_consumer".into()),
            ("PROXYMA_INBOX_PREFIX".into(), "_INBOX.test".into()),
            ("PROXYMA_LISTEN_ADDR".into(), "127.0.0.1:9090".into()),
            ("PROXYMA_MAX_CONNECTIONS".into(), "7".into()),
            ("PROXYMA_HEADER_READ_TIMEOUT".into(), "500ms".into()),
            ("PROXYMA_MAX_HEADERS".into(), "12".into()),
            ("PROXYMA_MAX_HEADER_BYTES".into(), "4096".into()),
            ("PROXYMA_CLIENT_IDLE_TIMEOUT".into(), "1m".into()),
            ("PROXYMA_CLIENT_BODY_IDLE_TIMEOUT".into(), "2s".into()),
            ("PROXYMA_UPSTREAM_BODY_IDLE_TIMEOUT".into(), "3s".into()),
            ("PROXYMA_MAX_REQUEST_BODY_BYTES".into(), "1234".into()),
            ("PROXYMA_SHUTDOWN_GRACE".into(), "0s".into()),
            ("PROXYMA_ALLOW_PRIVATE_UPSTREAMS".into(), "false".into()),
            (
                "PROXYMA_UPSTREAM_DENY".into(),
                "backend:8080, 10.0.0.0/8,".into(),
            ),
            ("PROXYMA_HOST_GATEWAY".into(), "192.168.1.5".into()),
            ("PROXYMA_REWRITE_LOCALHOST".into(), "false".into()),
            ("PROXYMA_HEARTBEAT_INTERVAL".into(), "1s".into()),
            ("PROXYMA_LOG_BUFFER".into(), "55".into()),
            ("PROXYMA_BAN_CAP".into(), "77".into()),
            ("PROXYMA_BAN_SWEEP_INTERVAL".into(), "2m".into()),
            ("PROXYMA_RATE_LIMIT_CAPACITY".into(), "888".into()),
            ("PROXYMA_MAX_CONFIG_BYTES".into(), "2048".into()),
            ("PROXYMA_LOG_FORMAT".into(), "pretty".into()),
        ]);
        let settings = Settings::from_map(&values).unwrap();
        assert_eq!(
            settings.nats_creds_file,
            Some(PathBuf::from("/run/secrets/nats.creds"))
        );
        assert_eq!(
            settings.nats_ca_file,
            Some(PathBuf::from("/run/secrets/ca.pem"))
        );
        assert!(settings.nats_tls_required);
        assert_eq!(settings.config_consumer, "custom_consumer");
        assert_eq!(settings.inbox_prefix, "_INBOX.test");
        assert_eq!(settings.listen_addr, "127.0.0.1:9090".parse().unwrap());
        assert_eq!(settings.max_connections, 7);
        assert_eq!(settings.header_read_timeout, Duration::from_millis(500));
        assert_eq!(settings.max_headers, 12);
        assert_eq!(settings.max_header_bytes, 4096);
        assert_eq!(settings.client_idle_timeout, Duration::from_secs(60));
        assert_eq!(settings.client_body_idle_timeout, Duration::from_secs(2));
        assert_eq!(settings.upstream_body_idle_timeout, Duration::from_secs(3));
        assert_eq!(settings.max_request_body_bytes, 1234);
        assert_eq!(settings.shutdown_grace, Duration::ZERO);
        assert!(!settings.allow_private_upstreams);
        assert_eq!(
            settings.upstream_deny,
            vec!["backend:8080".to_owned(), "10.0.0.0/8".to_owned()]
        );
        assert_eq!(settings.host_gateway, "192.168.1.5");
        assert!(!settings.rewrite_localhost);
        assert_eq!(settings.heartbeat_interval, Duration::from_secs(1));
        assert_eq!(settings.log_buffer, 55);
        assert_eq!(settings.ban_cap, 77);
        assert_eq!(settings.ban_sweep_interval, Duration::from_secs(120));
        assert_eq!(settings.rate_limit_capacity, 888);
        assert_eq!(settings.max_config_bytes, 2048);
        assert_eq!(settings.log_format, LogFormat::Pretty);
    }

    #[test]
    fn invalid_values_are_rejected() {
        let cases: &[(&str, &str)] = &[
            ("PROXYMA_LISTEN_ADDR", "nope"),
            ("PROXYMA_MAX_CONNECTIONS", "0"),
            ("PROXYMA_MAX_CONNECTIONS", "-1"),
            ("PROXYMA_HEADER_READ_TIMEOUT", "soon"),
            ("PROXYMA_HEADER_READ_TIMEOUT", "0s"),
            ("PROXYMA_MAX_HEADERS", "zero"),
            ("PROXYMA_LOG_FORMAT", "xml"),
            ("PROXYMA_NATS_TLS_REQUIRED", "yes"),
            ("PROXYMA_ALLOW_PRIVATE_UPSTREAMS", "1"),
            ("PROXYMA_HOST_GATEWAY", "http://host"),
            ("PROXYMA_HOST_GATEWAY", "bad host"),
            ("PROXYMA_CONFIG_CONSUMER", "bad consumer"),
            ("PROXYMA_INBOX_PREFIX", "bad*prefix"),
            ("PROXYMA_NATS_URL", "http://localhost:4222"),
            ("PROXYMA_NATS_URL", "nats://user:pass@localhost:4222"),
            ("PROXYMA_NATS_URL", "not a url"),
            ("PROXYMA_MAX_REQUEST_BODY_BYTES", "-5"),
            ("PROXYMA_SHUTDOWN_GRACE", "forever"),
        ];
        for (name, value) in cases {
            let mut values = minimal();
            values.insert((*name).into(), (*value).into());
            assert!(
                Settings::from_map(&values).is_err(),
                "expected {name}={value} to be rejected"
            );
        }
    }

    #[test]
    fn secrets_are_redacted() {
        let secret = SecretString::new("super-secret".into());
        assert_eq!(format!("{secret:?}"), "<redacted>");
        assert_eq!(format!("{secret}"), "<redacted>");
        assert_eq!(secret.expose_secret(), "super-secret");

        let mut values = minimal();
        values.insert("PROXYMA_NATS_CREDS".into(), "super-secret".into());
        let settings = Settings::from_map(&values).unwrap();
        let debug = format!("{settings:?}");
        assert!(!debug.contains("super-secret"));
        assert!(debug.contains("<redacted>"));
    }

    #[test]
    fn parses_human_durations_and_rejects_malformed_values() {
        assert_eq!(
            parse_human_duration("500ms"),
            Some(Duration::from_millis(500))
        );
        assert_eq!(
            parse_human_duration("1h 30m"),
            Some(Duration::from_secs(5400))
        );
        assert_eq!(
            parse_human_duration("1w"),
            Some(Duration::from_secs(604_800))
        );
        assert_eq!(parse_human_duration("0s"), Some(Duration::ZERO));

        for value in [
            "",
            "10",
            "10x",
            "10.5s",
            "-1s",
            "1s trailing",
            "999999999999999999999999999999999999ns",
            "999999999999999999999999999999999999w",
        ] {
            assert!(
                parse_human_duration(value).is_none(),
                "expected {value:?} to be rejected"
            );
        }
    }

    #[test]
    fn warnings_describe_precedence() {
        let mut values = minimal();
        values.insert("PROXYMA_NATS_CREDS_FILE".into(), "/tmp/creds".into());
        values.insert("PROXYMA_NATS_CREDS".into(), "secret".into());
        values.insert("PROXYMA_CONFIG_FILE".into(), "/tmp/config.json".into());
        let settings = Settings::from_map(&values).unwrap();
        let warnings = settings.warnings();
        assert_eq!(warnings.len(), 2);
        assert!(warnings[0].contains("PROXYMA_NATS_CREDS_FILE"));
        assert!(warnings[1].contains("PROXYMA_CONFIG_FILE"));
    }
}
