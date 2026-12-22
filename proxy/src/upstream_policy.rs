//! Upstream URL rewriting and address policy.
//!
//! The proxy is local-first: private and loopback upstreams are allowed by
//! default. Always-denied ranges, the operator deny list and optional strict
//! mode are enforced when a URL is compiled and again when it is resolved at
//! connection time.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use ipnet::IpNet;
use thiserror::Error;
use url::{Host, Url};

use crate::client_ip::canonical_ip;
use crate::settings::Settings;

/// Policy error for an upstream URL or address.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum PolicyError {
    /// A `PROXYMA_UPSTREAM_DENY` entry could not be parsed.
    #[error("invalid upstream deny entry: {0}")]
    InvalidDenyEntry(String),
    /// `PROXYMA_HOST_GATEWAY` is not a valid host name or IP address.
    #[error("invalid host gateway: {0}")]
    InvalidHostGateway(String),
    /// The upstream URL scheme is not `http` or `https`.
    #[error("upstream URL must use http or https")]
    UnsupportedScheme,
    /// The upstream URL has no host.
    #[error("upstream URL must include a host")]
    MissingHost,
    /// The upstream URL embeds credentials.
    #[error("upstream URL must not contain credentials")]
    CredentialsNotAllowed,
    /// The target is denied by upstream policy.
    #[error("upstream target is denied by policy")]
    Denied,
    /// The target is the proxy's own listener.
    #[error("upstream target resolves to the proxy's own listener")]
    OwnListener,
}

/// The settings needed to build an [`UpstreamPolicy`].
#[derive(Debug, Clone)]
pub struct UpstreamPolicyConfig {
    /// Allow loopback, private and host upstreams.
    pub allow_private_upstreams: bool,
    /// Rewrite loopback hosts to `host_gateway`.
    pub rewrite_localhost: bool,
    /// Host used for loopback rewrites.
    pub host_gateway: String,
    /// Raw comma-separated operator deny entries.
    pub upstream_deny: Vec<String>,
    /// The proxy's listening address, used to reject self-targets.
    pub listen_addr: SocketAddr,
}

impl From<&Settings> for UpstreamPolicyConfig {
    fn from(settings: &Settings) -> Self {
        Self {
            allow_private_upstreams: settings.allow_private_upstreams,
            rewrite_localhost: settings.rewrite_localhost,
            host_gateway: settings.host_gateway.clone(),
            upstream_deny: settings.upstream_deny.clone(),
            listen_addr: settings.listen_addr,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum HostMatcher {
    Ip(IpAddr),
    Domain(String),
}

#[derive(Debug, Clone)]
struct HostPortDeny {
    host: HostMatcher,
    port: u16,
}

#[derive(Debug, Clone)]
enum DenyRule {
    HostPort(HostPortDeny),
    Cidr(IpNet),
}

/// Compiled upstream policy shared by config validation and the HTTP client.
#[derive(Debug, Clone)]
pub struct UpstreamPolicy {
    allow_private_upstreams: bool,
    rewrite_localhost: bool,
    host_gateway: String,
    gateway_for_url: String,
    deny_rules: Vec<DenyRule>,
    listen_addr: SocketAddr,
}

impl UpstreamPolicy {
    /// Builds the policy from process settings.
    pub fn from_settings(settings: &Settings) -> Result<Self, PolicyError> {
        Self::new(UpstreamPolicyConfig::from(settings))
    }

    /// Builds and validates a policy from explicit parts.
    pub fn new(config: UpstreamPolicyConfig) -> Result<Self, PolicyError> {
        let host_gateway = normalize_gateway(&config.host_gateway)?;
        let gateway_for_url = if host_gateway.parse::<Ipv6Addr>().is_ok() {
            format!("[{host_gateway}]")
        } else {
            host_gateway.clone()
        };

        let mut deny_rules = Vec::new();
        for entry in &config.upstream_deny {
            deny_rules.push(parse_deny_entry(entry)?);
        }

        Ok(Self {
            allow_private_upstreams: config.allow_private_upstreams,
            rewrite_localhost: config.rewrite_localhost,
            host_gateway,
            gateway_for_url,
            deny_rules,
            listen_addr: config.listen_addr,
        })
    }

    /// The configured gateway host for loopback rewrites.
    pub fn host_gateway(&self) -> &str {
        &self.host_gateway
    }

    /// Validates a URL and returns the URL that should actually be connected to
    /// (with loopback rewriting applied when enabled).
    pub fn prepare_url(&self, url: &Url) -> Result<Url, PolicyError> {
        if !matches!(url.scheme(), "http" | "https") {
            return Err(PolicyError::UnsupportedScheme);
        }
        if url.host().is_none() {
            return Err(PolicyError::MissingHost);
        }
        if !url.username().is_empty() || url.password().is_some() {
            return Err(PolicyError::CredentialsNotAllowed);
        }

        let port = url
            .port_or_known_default()
            .ok_or(PolicyError::MissingHost)?;

        // Check the URL as written first, so an explicit deny entry for the
        // loopback name cannot be bypassed by rewriting.
        self.check_url_target(url, port, false)?;

        let rewritten = if self.rewrite_localhost && is_rewritable_loopback(url) {
            let mut rewritten = url.clone();
            rewritten
                .set_host(Some(&self.gateway_for_url))
                .map_err(|_| PolicyError::InvalidHostGateway(self.host_gateway.clone()))?;
            rewritten
        } else {
            url.clone()
        };

        self.check_url_target(&rewritten, port, true)?;

        Ok(rewritten)
    }

    /// Validates a URL without keeping the rewritten form.
    pub fn validate_url(&self, url: &Url) -> Result<(), PolicyError> {
        self.prepare_url(url).map(|_| ())
    }

    /// Checks a host and port at request build or connection time.
    pub fn check_host_port(&self, host: &str, port: u16) -> Result<(), PolicyError> {
        let matcher = parse_host_matcher(host).map_err(|_| PolicyError::Denied)?;
        self.check_matcher(&matcher, port, true)
    }

    /// Checks a resolved socket address before a connection is attempted.
    pub fn check_resolved(&self, address: SocketAddr) -> Result<(), PolicyError> {
        self.check_ip(canonical_ip(address.ip()), address.port(), true)
    }

    /// Checks a resolved IP for the global address rules (always-denied
    /// ranges, strict mode and deny CIDRs), without port-specific rules.
    pub fn check_resolved_ip(&self, ip: IpAddr) -> Result<(), PolicyError> {
        self.check_global_ip(canonical_ip(ip))
    }

    fn check_url_target(
        &self,
        url: &Url,
        port: u16,
        check_listener: bool,
    ) -> Result<(), PolicyError> {
        match url.host() {
            Some(Host::Domain(domain)) => {
                let domain = normalize_domain(domain);
                self.check_domain(&domain, port, check_listener)
            }
            Some(Host::Ipv4(ip)) => self.check_ip(IpAddr::V4(ip), port, check_listener),
            Some(Host::Ipv6(ip)) => {
                self.check_ip(canonical_ip(IpAddr::V6(ip)), port, check_listener)
            }
            None => Err(PolicyError::MissingHost),
        }
    }

    fn check_matcher(
        &self,
        matcher: &HostMatcher,
        port: u16,
        check_listener: bool,
    ) -> Result<(), PolicyError> {
        match matcher {
            HostMatcher::Ip(ip) => self.check_ip(*ip, port, check_listener),
            HostMatcher::Domain(domain) => self.check_domain(domain, port, check_listener),
        }
    }

    fn check_domain(
        &self,
        domain: &str,
        port: u16,
        check_listener: bool,
    ) -> Result<(), PolicyError> {
        for rule in &self.deny_rules {
            if let DenyRule::HostPort(entry) = rule
                && entry.port == port
                && entry.host == HostMatcher::Domain(domain.to_owned())
            {
                return Err(PolicyError::Denied);
            }
        }
        if check_listener && domain == "localhost" && port == self.listen_addr.port() {
            return Err(PolicyError::OwnListener);
        }
        Ok(())
    }

    fn check_ip(&self, ip: IpAddr, port: u16, check_listener: bool) -> Result<(), PolicyError> {
        self.check_global_ip(ip)?;

        for rule in &self.deny_rules {
            match rule {
                DenyRule::HostPort(entry) => {
                    if entry.port == port && entry.host == HostMatcher::Ip(ip) {
                        return Err(PolicyError::Denied);
                    }
                }
                DenyRule::Cidr(_) => {}
            }
        }

        if check_listener && self.is_own_listener(ip, port) {
            return Err(PolicyError::OwnListener);
        }
        Ok(())
    }

    fn check_global_ip(&self, ip: IpAddr) -> Result<(), PolicyError> {
        if is_always_denied(ip) {
            return Err(PolicyError::Denied);
        }
        if !self.allow_private_upstreams && is_private_or_loopback(ip) {
            return Err(PolicyError::Denied);
        }
        for rule in &self.deny_rules {
            if let DenyRule::Cidr(network) = rule
                && network.contains(&ip)
            {
                return Err(PolicyError::Denied);
            }
        }
        Ok(())
    }

    fn is_own_listener(&self, ip: IpAddr, port: u16) -> bool {
        if port != self.listen_addr.port() {
            return false;
        }
        let listen_ip = canonical_ip(self.listen_addr.ip());
        let target = canonical_ip(ip);
        if listen_ip.is_unspecified() {
            target.is_loopback() || target == listen_ip
        } else {
            target == listen_ip
        }
    }
}

fn normalize_gateway(value: &str) -> Result<String, PolicyError> {
    let trimmed = value.trim();
    let inner = trimmed
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
        .unwrap_or(trimmed);
    if inner.is_empty()
        || inner
            .chars()
            .any(|c| c.is_whitespace() || matches!(c, '/' | '?' | '#' | '@'))
    {
        return Err(PolicyError::InvalidHostGateway(value.to_owned()));
    }
    if let Ok(ip) = inner.parse::<IpAddr>() {
        return Ok(canonical_ip(ip).to_string());
    }
    if trimmed.starts_with('[') || trimmed.ends_with(']') {
        return Err(PolicyError::InvalidHostGateway(value.to_owned()));
    }
    if inner.eq_ignore_ascii_case("localhost") {
        return Ok("localhost".to_owned());
    }
    match Host::parse(inner) {
        Ok(Host::Domain(domain)) if !domain.is_empty() => Ok(domain.to_ascii_lowercase()),
        _ => Err(PolicyError::InvalidHostGateway(value.to_owned())),
    }
}

fn parse_deny_entry(entry: &str) -> Result<DenyRule, PolicyError> {
    let entry = entry.trim();
    if entry.is_empty() {
        return Err(PolicyError::InvalidDenyEntry(entry.to_owned()));
    }
    if entry.contains('/') {
        let network = entry
            .parse::<IpNet>()
            .map_err(|_| PolicyError::InvalidDenyEntry(entry.to_owned()))?;
        return Ok(DenyRule::Cidr(network));
    }

    let (host, port) = entry
        .rsplit_once(':')
        .ok_or_else(|| PolicyError::InvalidDenyEntry(entry.to_owned()))?;
    let port = port
        .parse::<u16>()
        .ok()
        .filter(|port| *port != 0)
        .ok_or_else(|| PolicyError::InvalidDenyEntry(entry.to_owned()))?;
    let matcher =
        parse_host_matcher(host).map_err(|_| PolicyError::InvalidDenyEntry(entry.to_owned()))?;
    Ok(DenyRule::HostPort(HostPortDeny {
        host: matcher,
        port,
    }))
}

fn parse_host_matcher(host: &str) -> Result<HostMatcher, ()> {
    let host = host.trim();
    let inner = host
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
        .unwrap_or(host);
    if inner.is_empty()
        || inner
            .chars()
            .any(|c| c.is_whitespace() || matches!(c, '/' | '@' | '?' | '#'))
    {
        return Err(());
    }
    if let Ok(ip) = inner.parse::<IpAddr>() {
        return Ok(HostMatcher::Ip(canonical_ip(ip)));
    }
    if host.starts_with('[') || host.ends_with(']') {
        return Err(());
    }
    Ok(HostMatcher::Domain(normalize_domain(inner)))
}

fn normalize_domain(domain: &str) -> String {
    domain.trim_end_matches('.').to_ascii_lowercase()
}

fn is_rewritable_loopback(url: &Url) -> bool {
    match url.host() {
        Some(Host::Domain(domain)) => domain.eq_ignore_ascii_case("localhost"),
        Some(Host::Ipv4(ip)) => ip == Ipv4Addr::LOCALHOST,
        Some(Host::Ipv6(ip)) => ip == Ipv6Addr::LOCALHOST,
        None => false,
    }
}

fn is_always_denied(ip: IpAddr) -> bool {
    match canonical_ip(ip) {
        IpAddr::V4(ip) => ip.is_link_local() || ip.is_unspecified() || ip.is_multicast(),
        IpAddr::V6(ip) => {
            let first = ip.segments()[0];
            let link_local = (first & 0xffc0) == 0xfe80;
            link_local || ip.is_unspecified() || ip.is_multicast()
        }
    }
}

fn is_private_or_loopback(ip: IpAddr) -> bool {
    match canonical_ip(ip) {
        IpAddr::V4(ip) => ip.is_loopback() || ip.is_private(),
        IpAddr::V6(ip) => {
            let first = ip.segments()[0];
            let site_local = (first & 0xffc0) == 0xfec0;
            ip.is_loopback() || (first & 0xfe00) == 0xfc00 || site_local
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> UpstreamPolicyConfig {
        UpstreamPolicyConfig {
            allow_private_upstreams: true,
            rewrite_localhost: true,
            host_gateway: "host.docker.internal".to_owned(),
            upstream_deny: Vec::new(),
            listen_addr: "0.0.0.0:8080".parse().unwrap(),
        }
    }

    fn policy() -> UpstreamPolicy {
        UpstreamPolicy::new(config()).unwrap()
    }

    fn url(value: &str) -> Url {
        Url::parse(value).unwrap()
    }

    #[test]
    fn rewrites_loopback_hosts_to_gateway() {
        for input in [
            "http://localhost:3000/api?x=1",
            "http://127.0.0.1:3000/api?x=1",
            "http://[::1]:3000/api?x=1",
        ] {
            let prepared = policy().prepare_url(&url(input)).unwrap();
            assert_eq!(
                prepared.as_str(),
                "http://host.docker.internal:3000/api?x=1"
            );
        }
    }

    #[test]
    fn rewrite_can_be_disabled() {
        let mut cfg = config();
        cfg.rewrite_localhost = false;
        let policy = UpstreamPolicy::new(cfg).unwrap();
        let prepared = policy
            .prepare_url(&url("http://127.0.0.1:3000/api"))
            .unwrap();
        assert_eq!(prepared.as_str(), "http://127.0.0.1:3000/api");
    }

    #[test]
    fn custom_gateway_preserves_scheme_port_and_path() {
        let mut cfg = config();
        cfg.host_gateway = "192.168.1.10".to_owned();
        let policy = UpstreamPolicy::new(cfg).unwrap();
        let prepared = policy
            .prepare_url(&url("https://localhost:8443/v2/items"))
            .unwrap();
        assert_eq!(prepared.as_str(), "https://192.168.1.10:8443/v2/items");
    }

    #[test]
    fn rejects_unsupported_schemes_missing_host_and_credentials() {
        let policy = policy();
        assert_eq!(
            policy.validate_url(&url("ftp://example.com/a")),
            Err(PolicyError::UnsupportedScheme)
        );
        assert_eq!(
            policy.validate_url(&url("http://user:pass@example.com/a")),
            Err(PolicyError::CredentialsNotAllowed)
        );
        assert_eq!(
            policy.validate_url(&url("http://user@example.com/a")),
            Err(PolicyError::CredentialsNotAllowed)
        );
    }

    #[test]
    fn always_denies_link_local_unspecified_and_multicast() {
        let policy = policy();
        for addr in [
            "169.254.1.1",
            "0.0.0.0",
            "224.0.0.1",
            "239.255.255.255",
            "fe80::1",
            "::",
            "ff02::1",
            "::ffff:169.254.1.1",
        ] {
            let ip: IpAddr = addr.parse().unwrap();
            assert_eq!(
                policy.check_resolved_ip(ip),
                Err(PolicyError::Denied),
                "{addr}"
            );
        }
    }

    #[test]
    fn allows_private_and_loopback_by_default() {
        let policy = policy();
        for addr in [
            "127.0.0.1",
            "10.0.0.1",
            "172.16.0.1",
            "192.168.1.1",
            "::1",
            "fc00::1",
        ] {
            assert!(
                policy.check_resolved_ip(addr.parse().unwrap()).is_ok(),
                "{addr}"
            );
        }
        assert!(policy.check_resolved_ip("8.8.8.8".parse().unwrap()).is_ok());
    }

    #[test]
    fn strict_mode_denies_private_and_loopback() {
        let mut cfg = config();
        cfg.allow_private_upstreams = false;
        cfg.rewrite_localhost = false;
        let policy = UpstreamPolicy::new(cfg).unwrap();
        for addr in [
            "127.0.0.1",
            "10.0.0.1",
            "172.16.0.1",
            "172.31.255.254",
            "192.168.1.1",
            "::1",
            "fc00::1",
            "fd12::1",
        ] {
            let ip: IpAddr = addr.parse().unwrap();
            assert_eq!(
                policy.check_resolved_ip(ip),
                Err(PolicyError::Denied),
                "{addr}"
            );
        }
        assert!(policy.check_resolved_ip("8.8.8.8".parse().unwrap()).is_ok());
        assert!(
            policy
                .check_resolved_ip("2606:4700:4700::1111".parse().unwrap())
                .is_ok()
        );
    }

    #[test]
    fn host_port_deny_list_matches_domains_and_literal_ips() {
        let mut cfg = config();
        cfg.upstream_deny = vec![
            "backend:8080".into(),
            "nats:4222".into(),
            "10.1.2.3:5432".into(),
            "[2001:db8::1]:8123".into(),
        ];
        let policy = UpstreamPolicy::new(cfg).unwrap();

        assert_eq!(
            policy.check_host_port("backend", 8080),
            Err(PolicyError::Denied)
        );
        assert_eq!(
            policy.check_host_port("BACKEND.", 8080),
            Err(PolicyError::Denied)
        );
        assert!(policy.check_host_port("backend", 8081).is_ok());
        assert_eq!(
            policy.check_host_port("nats", 4222),
            Err(PolicyError::Denied)
        );
        assert_eq!(
            policy.check_host_port("10.1.2.3", 5432),
            Err(PolicyError::Denied)
        );
        assert!(policy.check_host_port("10.1.2.3", 5433).is_ok());
        assert_eq!(
            policy.check_resolved("10.1.2.3:5432".parse().unwrap()),
            Err(PolicyError::Denied)
        );
        assert_eq!(
            policy.check_resolved("[2001:db8::1]:8123".parse().unwrap()),
            Err(PolicyError::Denied)
        );
    }

    #[test]
    fn deny_list_is_applied_to_urls_before_and_after_rewrite() {
        let mut cfg = config();
        cfg.rewrite_localhost = false;
        cfg.upstream_deny = vec!["localhost:8080".into()];
        let policy = UpstreamPolicy::new(cfg).unwrap();
        assert_eq!(
            policy.validate_url(&url("http://localhost:8080/api")),
            Err(PolicyError::Denied)
        );

        let mut cfg = config();
        cfg.host_gateway = "10.0.0.5".into();
        cfg.upstream_deny = vec!["10.0.0.5:3000".into()];
        let policy = UpstreamPolicy::new(cfg).unwrap();
        assert_eq!(
            policy.prepare_url(&url("http://localhost:3000")),
            Err(PolicyError::Denied)
        );
        assert_eq!(
            policy.validate_url(&url("http://localhost:3000")),
            Err(PolicyError::Denied)
        );
    }

    #[test]
    fn deny_cidr_matches_literal_and_resolved_addresses() {
        let mut cfg = config();
        cfg.upstream_deny = vec!["10.0.0.0/8".into(), "2001:db8::/32".into()];
        let policy = UpstreamPolicy::new(cfg).unwrap();
        assert_eq!(
            policy.validate_url(&url("http://10.20.30.40:9000/")),
            Err(PolicyError::Denied)
        );
        assert_eq!(
            policy.check_resolved("10.20.30.40:9000".parse().unwrap()),
            Err(PolicyError::Denied)
        );
        assert_eq!(
            policy.check_resolved("[::ffff:10.20.30.40]:9000".parse().unwrap()),
            Err(PolicyError::Denied)
        );
        assert_eq!(
            policy.check_resolved("[2001:db8::5]:9000".parse().unwrap()),
            Err(PolicyError::Denied)
        );
        assert!(
            policy
                .check_resolved("8.8.8.8:9000".parse().unwrap())
                .is_ok()
        );
    }

    #[test]
    fn rejects_targets_on_the_proxy_listener() {
        let policy = policy();
        // With rewriting enabled, loopback names point at the host gateway, not
        // at the proxy's own listener.
        assert!(
            policy
                .validate_url(&url("http://localhost:8080/api"))
                .is_ok()
        );
        assert!(
            policy
                .validate_url(&url("http://127.0.0.1:8080/api"))
                .is_ok()
        );
        assert!(policy.validate_url(&url("http://[::1]:8080/api")).is_ok());

        let mut cfg = config();
        cfg.rewrite_localhost = false;
        let policy = UpstreamPolicy::new(cfg).unwrap();
        assert_eq!(
            policy.validate_url(&url("http://localhost:8080/api")),
            Err(PolicyError::OwnListener)
        );
        assert_eq!(
            policy.validate_url(&url("http://127.0.0.1:8080/api")),
            Err(PolicyError::OwnListener)
        );
        assert_eq!(
            policy.validate_url(&url("http://[::1]:8080/api")),
            Err(PolicyError::OwnListener)
        );
        assert!(
            policy
                .validate_url(&url("http://localhost:8081/api"))
                .is_ok()
        );

        assert_eq!(
            policy.check_resolved("127.0.0.1:8080".parse().unwrap()),
            Err(PolicyError::OwnListener)
        );
        assert!(
            policy
                .check_resolved("127.0.0.1:8081".parse().unwrap())
                .is_ok()
        );
        assert!(
            policy
                .check_resolved("10.0.0.1:8080".parse().unwrap())
                .is_ok()
        );

        // A rewritten loopback target is rejected when the gateway itself is
        // the proxy's listener address.
        let mut cfg = config();
        cfg.host_gateway = "127.0.0.1".into();
        let policy = UpstreamPolicy::new(cfg).unwrap();
        assert_eq!(
            policy.validate_url(&url("http://localhost:8080/api")),
            Err(PolicyError::OwnListener)
        );
    }

    #[test]
    fn specific_listener_address_only_matches_that_address() {
        let mut cfg = config();
        cfg.listen_addr = "127.0.0.1:8080".parse().unwrap();
        cfg.rewrite_localhost = false;
        let policy = UpstreamPolicy::new(cfg).unwrap();
        assert_eq!(
            policy.check_resolved("127.0.0.1:8080".parse().unwrap()),
            Err(PolicyError::OwnListener)
        );
        assert!(
            policy
                .check_resolved("127.0.0.2:8080".parse().unwrap())
                .is_ok()
        );
    }

    #[test]
    fn parses_invalid_deny_entries_and_gateway() {
        for bad in [
            "",
            "backend",
            "backend:notaport",
            "backend:0",
            ":8080",
            "10.0.0.0/99",
            "bad host:80",
        ] {
            let mut cfg = config();
            cfg.upstream_deny = vec![bad.into()];
            assert!(
                matches!(
                    UpstreamPolicy::new(cfg),
                    Err(PolicyError::InvalidDenyEntry(_))
                ),
                "expected {bad:?} to be rejected"
            );
        }

        for bad in ["", "http://host", "bad host", "[not-ip]"] {
            let mut cfg = config();
            cfg.host_gateway = bad.into();
            assert!(
                matches!(
                    UpstreamPolicy::new(cfg),
                    Err(PolicyError::InvalidHostGateway(_))
                ),
                "expected {bad:?} to be rejected"
            );
        }
    }

    #[test]
    fn accepts_bracketed_and_bare_ipv6_gateway() {
        for gateway in ["::1", "[::1]"] {
            let mut cfg = config();
            cfg.host_gateway = gateway.into();
            let policy = UpstreamPolicy::new(cfg).unwrap();
            assert_eq!(policy.host_gateway(), "::1");
            let prepared = policy.prepare_url(&url("http://localhost:3000/a")).unwrap();
            assert_eq!(prepared.as_str(), "http://[::1]:3000/a");
        }
    }

    #[test]
    fn builds_from_settings() {
        let mut values = std::collections::HashMap::new();
        values.insert(
            "PROXYMA_ORG_ID".into(),
            "00000000-0000-0000-0000-000000000000".into(),
        );
        values.insert("PROXYMA_NATS_URL".into(), "nats://127.0.0.1:4222".into());
        values.insert("PROXYMA_REWRITE_LOCALHOST".into(), "false".into());
        values.insert("PROXYMA_ALLOW_PRIVATE_UPSTREAMS".into(), "false".into());
        values.insert(
            "PROXYMA_UPSTREAM_DENY".into(),
            "backend:8080,10.0.0.0/8".into(),
        );
        let settings = Settings::from_map(&values).unwrap();
        let policy = UpstreamPolicy::from_settings(&settings).unwrap();
        assert_eq!(policy.host_gateway(), "host.docker.internal");
        assert_eq!(
            policy.check_host_port("backend", 8080),
            Err(PolicyError::Denied)
        );
        assert!(policy.validate_url(&url("http://localhost:3000")).is_ok());
        assert_eq!(
            policy.validate_url(&url("http://192.168.1.2:3000")),
            Err(PolicyError::Denied)
        );
    }
}
