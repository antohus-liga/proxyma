//! Upstream HTTP client.
//!
//! The client speaks HTTP/1.1, verifies TLS with the system roots, never
//! follows redirects and pools connections per upstream authority. A custom
//! resolver filters denied addresses at connection time so a hostname cannot
//! be used to reach an address the config policy rejects.

use std::future::Future;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use http::Response;
use hyper::Request;
use hyper::body::Incoming;
use hyper_rustls::HttpsConnector;
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::client::legacy::connect::dns::Name;
use hyper_util::rt::{TokioExecutor, TokioTimer};
use thiserror::Error;
use tower_service::Service;
use url::Url;

use super::body::{BodyError, ProxyBody};
use crate::upstream_policy::{PolicyError, UpstreamPolicy};

/// Maximum idle connections kept per upstream authority.
const MAX_IDLE_PER_HOST: usize = 16;

/// DNS resolution failure for the policy-aware resolver.
#[derive(Debug, Error)]
pub enum ResolveError {
    /// The system resolver failed.
    #[error("upstream DNS resolution failed: {0}")]
    Io(#[from] std::io::Error),
    /// Every resolved address was denied by policy.
    #[error("upstream host `{0}` resolves only to denied addresses")]
    Denied(String),
}

/// Resolves upstream hostnames and filters addresses denied by policy.
#[derive(Clone)]
pub struct PolicyResolver {
    policy: Arc<UpstreamPolicy>,
}

impl PolicyResolver {
    /// Creates a resolver that enforces `policy` on every lookup.
    pub fn new(policy: Arc<UpstreamPolicy>) -> Self {
        Self { policy }
    }
}

impl Service<Name> for PolicyResolver {
    type Response = std::vec::IntoIter<SocketAddr>;
    type Error = ResolveError;
    type Future = Pin<Box<dyn Future<Output = Result<Self::Response, Self::Error>> + Send>>;

    fn poll_ready(&mut self, _cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, name: Name) -> Self::Future {
        let policy = Arc::clone(&self.policy);
        Box::pin(async move {
            let host = name.as_str().to_owned();
            let addresses = tokio::net::lookup_host((host.as_str(), 0))
                .await
                .map_err(ResolveError::Io)?;

            let allowed: Vec<SocketAddr> = addresses
                .filter(|address| policy.check_resolved_ip(address.ip()).is_ok())
                .collect();

            if allowed.is_empty() {
                Err(ResolveError::Denied(host))
            } else {
                Ok(allowed.into_iter())
            }
        })
    }
}

/// Failure while sending a request to an upstream.
#[derive(Debug, Error)]
pub enum SendError {
    /// The upstream did not return response headers in time.
    #[error("upstream request timed out")]
    Timeout,
    /// The connection could not be established.
    #[error("upstream connection failed: {0}")]
    Connect(String),
    /// The connection failed after it was established.
    #[error("upstream protocol error: {0}")]
    Protocol(String),
    /// The request body could not be produced.
    #[error(transparent)]
    Body(#[from] BodyError),
}

impl SendError {
    /// The local status returned for this failure.
    pub fn status(&self) -> http::StatusCode {
        match self {
            Self::Timeout => http::StatusCode::GATEWAY_TIMEOUT,
            Self::Body(BodyError::TooLarge) => http::StatusCode::PAYLOAD_TOO_LARGE,
            Self::Body(BodyError::Timeout) => http::StatusCode::REQUEST_TIMEOUT,
            Self::Body(BodyError::Read(_)) => http::StatusCode::BAD_REQUEST,
            Self::Connect(_) | Self::Protocol(_) => http::StatusCode::BAD_GATEWAY,
        }
    }
}

/// Failure while building the upstream client.
#[derive(Debug, Error)]
pub enum ClientError {
    /// The TLS client configuration could not be built.
    #[error("upstream TLS configuration failed: {0}")]
    Tls(String),
}

type Connector = HttpsConnector<HttpConnector<PolicyResolver>>;
type Inner = Client<Connector, ProxyBody>;

/// Pooled HTTP/1.1 client used for every upstream request.
#[derive(Clone)]
pub struct UpstreamClient {
    client: Arc<Inner>,
    policy: Arc<UpstreamPolicy>,
}

impl UpstreamClient {
    /// Builds a client with the system trust store and policy-aware resolver.
    pub fn new(
        policy: Arc<UpstreamPolicy>,
        connect_timeout: Duration,
        pool_idle_timeout: Duration,
    ) -> Result<Self, ClientError> {
        let mut roots = rustls::RootCertStore::empty();
        let native = rustls_native_certs::load_native_certs();
        for certificate in native.certs {
            // A certificate that cannot be parsed cannot help verification.
            let _ = roots.add(certificate);
        }
        if let Some(error) = native.errors.first() {
            tracing::warn!(error = %error, "some native root certificates could not be loaded");
        }

        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let tls = rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(|error| ClientError::Tls(error.to_string()))?
            .with_root_certificates(roots)
            .with_no_client_auth();

        let mut http = HttpConnector::new_with_resolver(PolicyResolver::new(Arc::clone(&policy)));
        http.set_connect_timeout(Some(connect_timeout));
        http.set_nodelay(true);

        let connector = hyper_rustls::HttpsConnectorBuilder::new()
            .with_tls_config(tls)
            .https_or_http()
            .enable_http1()
            .wrap_connector(http);

        let client = Client::builder(TokioExecutor::new())
            .timer(TokioTimer::new())
            .pool_idle_timeout(pool_idle_timeout)
            .pool_max_idle_per_host(MAX_IDLE_PER_HOST)
            .build(connector);

        Ok(Self {
            client: Arc::new(client),
            policy,
        })
    }

    /// Checks a target against the host/port deny list.
    pub fn check_target(&self, url: &Url) -> Result<(), PolicyError> {
        let host = url.host_str().ok_or(PolicyError::MissingHost)?;
        let port = url
            .port_or_known_default()
            .ok_or(PolicyError::MissingHost)?;
        self.policy.check_host_port(host, port)
    }

    /// Sends a request and waits for the upstream response headers.
    ///
    /// The timeout covers connection establishment, sending the request and
    /// receiving the response headers. Response bodies are streamed later and
    /// are bounded by the caller's body idle timeout.
    pub async fn send(
        &self,
        request: Request<ProxyBody>,
        timeout: Duration,
    ) -> Result<Response<Incoming>, SendError> {
        match tokio::time::timeout(timeout, self.client.request(request)).await {
            Err(_) => Err(SendError::Timeout),
            Ok(Ok(response)) => Ok(response),
            Ok(Err(error)) => Err(classify(error)),
        }
    }
}

fn classify(error: hyper_util::client::legacy::Error) -> SendError {
    if let Some(body_error) = find_body_error(&error) {
        return SendError::Body(body_error);
    }
    if error.is_connect() {
        SendError::Connect(error.to_string())
    } else {
        SendError::Protocol(error.to_string())
    }
}

fn find_body_error(error: &(dyn std::error::Error + 'static)) -> Option<BodyError> {
    let mut current = Some(error);
    while let Some(error) = current {
        if let Some(body_error) = error.downcast_ref::<BodyError>() {
            return Some(body_error.clone());
        }
        current = error.source();
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::upstream_policy::UpstreamPolicyConfig;

    fn policy() -> Arc<UpstreamPolicy> {
        Arc::new(
            UpstreamPolicy::new(UpstreamPolicyConfig {
                allow_private_upstreams: true,
                rewrite_localhost: false,
                host_gateway: "host.docker.internal".into(),
                upstream_deny: vec!["backend:8080".into(), "10.0.0.0/8".into()],
                listen_addr: "0.0.0.0:8080".parse().unwrap(),
            })
            .unwrap(),
        )
    }

    #[tokio::test]
    async fn builds_client_and_checks_targets() {
        let client =
            UpstreamClient::new(policy(), Duration::from_secs(1), Duration::from_secs(30)).unwrap();

        let allowed = Url::parse("http://example.com/api").unwrap();
        assert!(client.check_target(&allowed).is_ok());

        let denied = Url::parse("http://backend:8080/api").unwrap();
        assert_eq!(client.check_target(&denied), Err(PolicyError::Denied));

        let denied_cidr = Url::parse("http://10.1.2.3:9000/api").unwrap();
        assert_eq!(client.check_target(&denied_cidr), Err(PolicyError::Denied));
    }

    #[test]
    fn send_error_maps_to_documented_statuses() {
        assert_eq!(
            SendError::Timeout.status(),
            http::StatusCode::GATEWAY_TIMEOUT
        );
        assert_eq!(
            SendError::Connect("refused".into()).status(),
            http::StatusCode::BAD_GATEWAY
        );
        assert_eq!(
            SendError::Body(BodyError::TooLarge).status(),
            http::StatusCode::PAYLOAD_TOO_LARGE
        );
        assert_eq!(
            SendError::Body(BodyError::Timeout).status(),
            http::StatusCode::REQUEST_TIMEOUT
        );
        assert_eq!(
            SendError::Body(BodyError::Read("broken".into())).status(),
            http::StatusCode::BAD_REQUEST
        );
    }
}
