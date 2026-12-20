//! Request/response translation between the client and an upstream.
//!
//! Hop-by-hop headers are removed in both directions, forwarded headers are
//! replaced rather than appended, and the upstream request uses origin-form
//! with the route's rewritten path and the original query string.

use std::net::IpAddr;

use http::header::{CONNECTION, HOST, HeaderName, HeaderValue, TRANSFER_ENCODING};
use http::{HeaderMap, Method, Request, Response, StatusCode, Uri, Version};
use hyper::body::Incoming;
use thiserror::Error;
use url::Url;

use super::body::ProxyBody;
use super::client::{SendError, UpstreamClient};
use crate::config::compile::CompiledRoute;
use crate::upstream_policy::PolicyError;

/// Failure while constructing the upstream request.
#[derive(Debug, Error)]
pub enum ForwardError {
    /// The compiled upstream URL had no usable authority.
    #[error("upstream URL has no valid authority")]
    InvalidAuthority,
    /// A generated header value was not valid.
    #[error("generated header value is invalid")]
    InvalidHeader,
    /// The target was rejected by upstream policy at request time.
    #[error(transparent)]
    Policy(#[from] PolicyError),
}

impl ForwardError {
    /// The local status returned for this failure.
    pub fn status(&self) -> StatusCode {
        match self {
            Self::Policy(_) => StatusCode::BAD_GATEWAY,
            Self::InvalidAuthority | Self::InvalidHeader => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }
}

/// Headers that apply to one connection and must not be forwarded.
pub fn is_hop_by_hop(name: &HeaderName) -> bool {
    matches!(
        name.as_str(),
        "connection"
            | "keep-alive"
            | "proxy-authenticate"
            | "proxy-authorization"
            | "proxy-connection"
            | "te"
            | "trailer"
            | "transfer-encoding"
            | "upgrade"
    )
}

/// Removes hop-by-hop headers, including names listed by `Connection`.
pub fn strip_hop_by_hop(headers: &mut HeaderMap) {
    let mut remove: Vec<HeaderName> = headers
        .keys()
        .filter(|name| is_hop_by_hop(name))
        .cloned()
        .collect();
    for value in headers.get_all(CONNECTION) {
        let Ok(value) = value.to_str() else {
            continue;
        };
        for token in value.split(',') {
            let token = token.trim();
            if token.is_empty() {
                continue;
            }
            if let Ok(name) = HeaderName::from_bytes(token.as_bytes()) {
                remove.push(name);
            }
        }
    }

    for name in remove {
        headers.remove(name);
    }
}

/// Builds the upstream request from the incoming request parts.
#[allow(clippy::too_many_arguments)]
pub fn build_request(
    method: Method,
    upstream_url: &Url,
    mut headers: HeaderMap,
    body: ProxyBody,
    client_ip: IpAddr,
    original_host: Option<HeaderValue>,
) -> Result<Request<ProxyBody>, ForwardError> {
    let authority = upstream_url
        .authority()
        .parse::<http::uri::Authority>()
        .map_err(|_| ForwardError::InvalidAuthority)?;
    let host =
        HeaderValue::from_str(authority.as_str()).map_err(|_| ForwardError::InvalidHeader)?;
    let forwarded_for =
        HeaderValue::from_str(&client_ip.to_string()).map_err(|_| ForwardError::InvalidHeader)?;

    strip_hop_by_hop(&mut headers);
    headers.insert(HOST, host);
    headers.insert(
        HeaderName::from_static("x-forwarded-proto"),
        HeaderValue::from_static("http"),
    );
    headers.insert(HeaderName::from_static("x-forwarded-for"), forwarded_for);
    if let Some(original_host) = original_host {
        headers.insert(HeaderName::from_static("x-forwarded-host"), original_host);
    }

    let path_and_query = match upstream_url.query() {
        Some(query) => format!("{}?{query}", upstream_url.path()),
        None => upstream_url.path().to_owned(),
    };
    // The hyper legacy client requires absolute-form URIs to choose the pool
    // key and rewrites them to origin-form on the wire for non-proxy requests.
    let uri = format!(
        "{}://{}{}",
        upstream_url.scheme(),
        authority.as_str(),
        path_and_query
    )
    .parse::<Uri>()
    .map_err(|_| ForwardError::InvalidAuthority)?;

    let mut request = Request::new(body);
    *request.method_mut() = method;
    *request.uri_mut() = uri;
    *request.version_mut() = Version::HTTP_11;
    *request.headers_mut() = headers;
    Ok(request)
}

/// Sends a request upstream and returns the response headers.
#[allow(clippy::too_many_arguments)]
pub async fn forward(
    client: &UpstreamClient,
    route: &CompiledRoute,
    upstream_url: &Url,
    method: Method,
    headers: HeaderMap,
    body: ProxyBody,
    client_ip: IpAddr,
    original_host: Option<HeaderValue>,
) -> Result<Response<Incoming>, ForwardOutcome> {
    client
        .check_target(upstream_url)
        .map_err(|error| ForwardOutcome::Build(ForwardError::Policy(error)))?;

    let request = build_request(
        method,
        upstream_url,
        headers,
        body,
        client_ip,
        original_host,
    )
    .map_err(ForwardOutcome::Build)?;

    client
        .send(request, route.timeout)
        .await
        .map_err(ForwardOutcome::Send)
}

/// Either request construction or the upstream exchange failed.
#[derive(Debug, Error)]
pub enum ForwardOutcome {
    /// The request could not be built.
    #[error(transparent)]
    Build(#[from] ForwardError),
    /// The upstream exchange failed.
    #[error(transparent)]
    Send(#[from] SendError),
}

/// Removes hop-by-hop headers from an upstream response.
pub fn strip_response_headers(headers: &mut HeaderMap) {
    strip_hop_by_hop(headers);
    // Hyper frames the response itself; a forwarded transfer-encoding would
    // make the client and proxy disagree about the framing.
    headers.remove(TRANSFER_ENCODING);
}

#[cfg(test)]
mod tests {
    use http::header::{CONTENT_LENGTH, HeaderValue};
    use http_body_util::BodyExt;

    use super::super::body;
    use super::*;

    fn headers() -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert("host", HeaderValue::from_static("client.example"));
        headers.insert("x-kept", HeaderValue::from_static("yes"));
        headers.insert(
            "connection",
            HeaderValue::from_static("keep-alive, x-remove"),
        );
        headers.insert("x-remove", HeaderValue::from_static("secret"));
        headers.insert("keep-alive", HeaderValue::from_static("timeout=5"));
        headers.insert("te", HeaderValue::from_static("trailers"));
        headers.insert("x-forwarded-for", HeaderValue::from_static("spoofed"));
        headers.insert(CONTENT_LENGTH, HeaderValue::from_static("3"));
        headers
    }

    #[test]
    fn strips_standard_and_connection_named_headers() {
        let mut headers = headers();
        strip_hop_by_hop(&mut headers);
        assert!(!headers.contains_key("connection"));
        assert!(!headers.contains_key("x-remove"));
        assert!(!headers.contains_key("keep-alive"));
        assert!(!headers.contains_key("te"));
        assert_eq!(headers.get("x-kept").unwrap(), "yes");
        assert_eq!(headers.get(CONTENT_LENGTH).unwrap(), "3");
    }

    #[tokio::test]
    async fn builds_origin_form_request_with_forwarded_headers() {
        let url = Url::parse("http://upstream.internal:8080/v2/items?page=2").unwrap();
        let request = build_request(
            Method::GET,
            &url,
            headers(),
            body::empty(),
            "203.0.113.9".parse().unwrap(),
            Some(HeaderValue::from_static("client.example")),
        )
        .unwrap();

        assert_eq!(request.method(), Method::GET);
        assert_eq!(request.version(), Version::HTTP_11);
        assert_eq!(request.uri().path(), "/v2/items");
        assert_eq!(request.uri().query(), Some("page=2"));
        assert_eq!(
            request.headers().get(HOST).unwrap(),
            "upstream.internal:8080"
        );
        assert_eq!(request.headers().get("x-kept").unwrap(), "yes");
        assert!(!request.headers().contains_key("x-remove"));
        assert!(!request.headers().contains_key("connection"));
        assert_eq!(
            request.headers().get("x-forwarded-for").unwrap(),
            "203.0.113.9"
        );
        assert_eq!(
            request.headers().get("x-forwarded-host").unwrap(),
            "client.example"
        );
        assert_eq!(request.headers().get("x-forwarded-proto").unwrap(), "http");
    }

    #[tokio::test]
    async fn preserves_body_and_original_length() {
        let url = Url::parse("http://upstream.internal/echo").unwrap();
        let request = build_request(
            Method::POST,
            &url,
            headers(),
            body::full(bytes::Bytes::from_static(b"abc")),
            "203.0.113.9".parse().unwrap(),
            None,
        )
        .unwrap();

        let collected = request.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(&collected[..], b"abc");
    }

    #[test]
    fn response_hop_by_hop_headers_are_removed() {
        let mut headers = HeaderMap::new();
        headers.insert("connection", HeaderValue::from_static("x-hop"));
        headers.insert("x-hop", HeaderValue::from_static("remove"));
        headers.insert("transfer-encoding", HeaderValue::from_static("chunked"));
        headers.insert("content-type", HeaderValue::from_static("text/plain"));

        strip_response_headers(&mut headers);
        assert!(!headers.contains_key("connection"));
        assert!(!headers.contains_key("x-hop"));
        assert!(!headers.contains_key("transfer-encoding"));
        assert_eq!(headers.get("content-type").unwrap(), "text/plain");
    }
}
