//! Locally generated responses.
//!
//! Error bodies are deliberately small and contain no internal details,
//! upstream addresses or stack traces.

use std::convert::Infallible;

use bytes::Bytes;
use http::header::{CONNECTION, CONTENT_LENGTH, CONTENT_TYPE, RETRY_AFTER};
use http::{HeaderValue, Response, StatusCode};
use http_body_util::{BodyExt, Full};

use super::body::{BoxError, ProxyBody};

/// Builds a plain-text response with a `Content-Length` and UTF-8 content type.
pub fn text_response(status: StatusCode, message: &'static str) -> Response<ProxyBody> {
    let body = Full::new(Bytes::from_static(message.as_bytes()))
        .map_err(|never: Infallible| -> BoxError { match never {} })
        .boxed();
    Response::builder()
        .status(status)
        .header(CONTENT_TYPE, "text/plain; charset=utf-8")
        .header(CONTENT_LENGTH, message.len())
        .body(body)
        .expect("local response is always valid")
}

/// Returns the standard local error response for `status`.
pub fn error_response(status: StatusCode) -> Response<ProxyBody> {
    text_response(status, default_message(status))
}

/// Returns the `429` response with a `Retry-After` header.
pub fn rate_limited_response(retry_after_seconds: u64) -> Response<ProxyBody> {
    let mut response = error_response(StatusCode::TOO_MANY_REQUESTS);
    if let Ok(value) = HeaderValue::from_str(&retry_after_seconds.to_string()) {
        response.headers_mut().insert(RETRY_AFTER, value);
    }
    response
}

/// Marks a response as the last one on the connection.
pub fn close_connection(mut response: Response<ProxyBody>) -> Response<ProxyBody> {
    response
        .headers_mut()
        .insert(CONNECTION, HeaderValue::from_static("close"));
    response
}

fn default_message(status: StatusCode) -> &'static str {
    match status {
        StatusCode::BAD_REQUEST => "Bad Request\n",
        StatusCode::FORBIDDEN => "Forbidden\n",
        StatusCode::NOT_FOUND => "Not Found\n",
        StatusCode::REQUEST_TIMEOUT => "Request Timeout\n",
        StatusCode::PAYLOAD_TOO_LARGE => "Payload Too Large\n",
        StatusCode::TOO_MANY_REQUESTS => "Too Many Requests\n",
        StatusCode::BAD_GATEWAY => "Bad Gateway\n",
        StatusCode::GATEWAY_TIMEOUT => "Gateway Timeout\n",
        _ => "Internal Server Error\n",
    }
}

#[cfg(test)]
mod tests {
    use http_body_util::BodyExt;

    use super::*;

    #[tokio::test]
    async fn local_responses_have_small_text_bodies() {
        let response = error_response(StatusCode::NOT_FOUND);
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        assert_eq!(
            response.headers().get(CONTENT_TYPE).unwrap(),
            "text/plain; charset=utf-8"
        );
        assert_eq!(response.headers().get(CONTENT_LENGTH).unwrap(), "10");
        let body = response.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(&body[..], b"Not Found\n");
    }

    #[tokio::test]
    async fn rate_limit_response_carries_retry_after() {
        let response = rate_limited_response(42);
        assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(response.headers().get(RETRY_AFTER).unwrap(), "42");
        let body = response.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(&body[..], b"Too Many Requests\n");
    }

    #[test]
    fn close_connection_sets_header() {
        let response = close_connection(error_response(StatusCode::FORBIDDEN));
        assert_eq!(response.headers().get(CONNECTION).unwrap(), "close");
    }

    #[test]
    fn unknown_status_uses_internal_error_message() {
        assert_eq!(
            default_message(StatusCode::IM_A_TEAPOT),
            "Internal Server Error\n"
        );
    }
}
