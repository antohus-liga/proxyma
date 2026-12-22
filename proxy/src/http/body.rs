//! Request and response body handling.
//!
//! Detection needs at most the configured prefix of a request body. The proxy
//! buffers that prefix, scans it, then forwards a body that yields the buffered
//! bytes followed by the untouched remainder. Every forwarded frame is bounded
//! by an idle timeout, and request bodies can optionally be capped in size.

use std::convert::Infallible;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

use bytes::{Bytes, BytesMut};
use http_body::{Body, Frame, SizeHint};
use http_body_util::combinators::BoxBody;
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use pin_project_lite::pin_project;
use thiserror::Error;
use tokio::time::{Instant, Sleep};

/// Boxed error type used by proxy bodies.
pub type BoxError = Box<dyn std::error::Error + Send + Sync>;

/// The body type used on both sides of the proxy.
pub type ProxyBody = BoxBody<Bytes, BoxError>;

/// Body read failures that map to local HTTP responses.
#[derive(Debug, Clone, Error)]
pub enum BodyError {
    /// No body frame arrived within the configured idle timeout.
    #[error("body idle timeout")]
    Timeout,
    /// The request body exceeded the configured hard cap.
    #[error("request body exceeds the configured limit")]
    TooLarge,
    /// The client body could not be read.
    #[error("request body error: {0}")]
    Read(String),
}

/// Builds an immediately available body.
pub fn full(bytes: Bytes) -> ProxyBody {
    Full::new(bytes)
        .map_err(|never: Infallible| -> BoxError { match never {} })
        .boxed()
}

/// Builds an empty body.
pub fn empty() -> ProxyBody {
    full(Bytes::new())
}

pin_project! {
    /// Wraps a body with an idle timeout and an optional byte cap.
    pub struct LimitedBody<B> {
        #[pin]
        inner: B,
        #[pin]
        idle: Sleep,
        idle_timeout: Duration,
        idle_armed: bool,
        max_bytes: Option<u64>,
        seen: u64,
    }
}

impl<B> LimitedBody<B> {
    /// Creates a wrapper that has not seen any bytes yet.
    pub fn new(inner: B, idle_timeout: Duration, max_bytes: Option<u64>) -> Self {
        Self::with_seen(inner, idle_timeout, max_bytes, 0)
    }

    /// Creates a wrapper that already counted `seen` bytes before `inner`.
    pub fn with_seen(inner: B, idle_timeout: Duration, max_bytes: Option<u64>, seen: u64) -> Self {
        Self {
            inner,
            idle: tokio::time::sleep(Duration::ZERO),
            idle_timeout,
            idle_armed: false,
            max_bytes,
            seen,
        }
    }
}

impl<B> Body for LimitedBody<B>
where
    B: Body<Data = Bytes>,
    B::Error: Into<BoxError>,
{
    type Data = Bytes;
    type Error = BoxError;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        let mut this = self.project();

        match this.inner.poll_frame(cx) {
            Poll::Ready(Some(Ok(frame))) => {
                *this.idle_armed = false;
                if let Some(data) = frame.data_ref() {
                    *this.seen = this.seen.saturating_add(data.len() as u64);
                    if (*this.max_bytes).is_some_and(|max| *this.seen > max) {
                        return Poll::Ready(Some(Err(Box::new(BodyError::TooLarge))));
                    }
                }
                Poll::Ready(Some(Ok(frame)))
            }
            Poll::Ready(Some(Err(error))) => Poll::Ready(Some(Err(error.into()))),
            Poll::Ready(None) => Poll::Ready(None),
            Poll::Pending => {
                if !*this.idle_armed {
                    this.idle
                        .as_mut()
                        .reset(Instant::now() + *this.idle_timeout);
                    *this.idle_armed = true;
                }
                if this.idle.as_mut().poll(cx).is_ready() {
                    return Poll::Ready(Some(Err(Box::new(BodyError::Timeout))));
                }
                Poll::Pending
            }
        }
    }

    fn is_end_stream(&self) -> bool {
        self.inner.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.inner.size_hint()
    }
}

fn limited<B>(body: B, idle_timeout: Duration, max_bytes: Option<u64>) -> ProxyBody
where
    B: Body<Data = Bytes> + Send + Sync + 'static,
    B::Error: Into<BoxError>,
{
    LimitedBody::new(body, idle_timeout, max_bytes).boxed()
}

/// Wraps a request body with the client idle timeout and optional hard cap.
pub fn limited_request(
    body: Incoming,
    idle_timeout: Duration,
    max_bytes: Option<u64>,
) -> ProxyBody {
    limited(body, idle_timeout, max_bytes)
}

/// Wraps an upstream response body with the response idle timeout.
pub fn limited_response(body: Incoming, idle_timeout: Duration) -> ProxyBody {
    limited(body, idle_timeout, None)
}

pin_project! {
    /// Yields a buffered prefix before continuing with the original body.
    struct PrefixedBody<B> {
        prefix: Option<Bytes>,
        #[pin]
        rest: B,
    }
}

impl<B> Body for PrefixedBody<B>
where
    B: Body<Data = Bytes>,
    B::Error: Into<BoxError>,
{
    type Data = Bytes;
    type Error = BoxError;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        let this = self.project();
        if let Some(prefix) = this.prefix.take()
            && !prefix.is_empty()
        {
            return Poll::Ready(Some(Ok(Frame::data(prefix))));
        }
        match this.rest.poll_frame(cx) {
            Poll::Ready(Some(Ok(frame))) => Poll::Ready(Some(Ok(frame))),
            Poll::Ready(Some(Err(error))) => Poll::Ready(Some(Err(error.into()))),
            Poll::Ready(None) => Poll::Ready(None),
            Poll::Pending => Poll::Pending,
        }
    }
}

/// Reads at most `limit` bytes from the start of `body`.
///
/// The returned body yields the buffered prefix followed by the rest of the
/// original stream, so the full body still reaches the upstream and the
/// original `Content-Length` stays valid. Bytes that exceed `limit` in the
/// frame that crossed the boundary are kept and forwarded first.
pub async fn buffer_prefix<B>(
    mut body: B,
    limit: usize,
    idle_timeout: Duration,
    max_bytes: Option<u64>,
) -> Result<(Bytes, ProxyBody), BodyError>
where
    B: Body<Data = Bytes> + Send + Sync + Unpin + 'static,
    B::Error: Into<BoxError>,
{
    let mut prefix = BytesMut::new();
    let mut overflow: Option<Bytes> = None;
    let mut total: u64 = 0;

    while prefix.len() < limit {
        let frame = match tokio::time::timeout(idle_timeout, body.frame()).await {
            Err(_) => return Err(BodyError::Timeout),
            Ok(None) => break,
            Ok(Some(Err(error))) => {
                let error: BoxError = error.into();
                return Err(BodyError::Read(error.to_string()));
            }
            Ok(Some(Ok(frame))) => frame,
        };

        let Ok(data) = frame.into_data() else {
            // Trailers are not part of the inspected prefix.
            continue;
        };

        total = total.saturating_add(data.len() as u64);
        if max_bytes.is_some_and(|max| total > max) {
            return Err(BodyError::TooLarge);
        }

        let remaining = limit - prefix.len();
        if data.len() <= remaining {
            prefix.extend_from_slice(&data);
        } else {
            prefix.extend_from_slice(&data[..remaining]);
            overflow = Some(data.slice(remaining..));
            break;
        }
    }

    let prefix = prefix.freeze();
    let buffered = match &overflow {
        Some(excess) => {
            let mut combined = BytesMut::with_capacity(prefix.len() + excess.len());
            combined.extend_from_slice(&prefix);
            combined.extend_from_slice(excess);
            combined.freeze()
        }
        None => prefix.clone(),
    };
    let rest = LimitedBody::with_seen(body, idle_timeout, max_bytes, total);
    let forwarded = PrefixedBody {
        prefix: Some(buffered),
        rest,
    }
    .boxed();

    Ok((prefix, forwarded))
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::time::Duration;

    use http_body_util::BodyExt;

    use super::*;

    struct ChunksBody {
        chunks: VecDeque<Bytes>,
    }

    impl ChunksBody {
        fn new(chunks: &[&'static [u8]]) -> Self {
            Self {
                chunks: chunks
                    .iter()
                    .map(|chunk| Bytes::from_static(chunk))
                    .collect(),
            }
        }
    }

    impl Body for ChunksBody {
        type Data = Bytes;
        type Error = Infallible;

        fn poll_frame(
            mut self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
        ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
            Poll::Ready(self.chunks.pop_front().map(|chunk| Ok(Frame::data(chunk))))
        }
    }

    struct PendingBody;

    impl Body for PendingBody {
        type Data = Bytes;
        type Error = Infallible;

        fn poll_frame(
            self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
        ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
            Poll::Pending
        }
    }

    fn body_of(bytes: &'static [u8]) -> ChunksBody {
        ChunksBody::new(&[bytes])
    }

    async fn collect(body: ProxyBody) -> Vec<u8> {
        body.collect().await.unwrap().to_bytes().to_vec()
    }

    #[tokio::test]
    async fn prefix_is_buffered_and_rest_is_forwarded() {
        let (prefix, rest) = buffer_prefix(
            body_of(b"needle-and-the-rest"),
            6,
            Duration::from_secs(5),
            None,
        )
        .await
        .unwrap();
        assert_eq!(&prefix[..], b"needle");
        assert_eq!(collect(rest).await, b"needle-and-the-rest");
    }

    #[tokio::test]
    async fn body_shorter_than_limit_is_fully_forwarded() {
        let (prefix, rest) = buffer_prefix(body_of(b"short"), 64, Duration::from_secs(5), None)
            .await
            .unwrap();
        assert_eq!(&prefix[..], b"short");
        assert_eq!(collect(rest).await, b"short");
    }

    #[tokio::test]
    async fn bytes_crossing_the_limit_are_not_lost() {
        let (prefix, rest) = buffer_prefix(body_of(b"abcdefghij"), 4, Duration::from_secs(5), None)
            .await
            .unwrap();
        assert_eq!(&prefix[..], b"abcd");
        assert_eq!(collect(rest).await, b"abcdefghij");
    }

    #[tokio::test]
    async fn multiple_chunks_are_reassembled_in_order() {
        let body = ChunksBody::new(&[b"ab", b"cdef", b"gh"]);
        let (prefix, rest) = buffer_prefix(body, 5, Duration::from_secs(5), None)
            .await
            .unwrap();
        assert_eq!(&prefix[..], b"abcde");
        assert_eq!(collect(rest).await, b"abcdefgh");
    }

    #[tokio::test]
    async fn empty_body_produces_empty_prefix() {
        let (prefix, rest) = buffer_prefix(body_of(b""), 16, Duration::from_secs(5), None)
            .await
            .unwrap();
        assert!(prefix.is_empty());
        assert!(collect(rest).await.is_empty());
    }

    #[tokio::test]
    async fn hard_cap_is_enforced_while_reading_the_prefix() {
        let error = buffer_prefix(body_of(b"0123456789"), 64, Duration::from_secs(5), Some(4))
            .await
            .unwrap_err();
        assert!(matches!(error, BodyError::TooLarge));
    }

    #[tokio::test]
    async fn hard_cap_is_enforced_after_the_prefix() {
        let body = ChunksBody::new(&[b"01", b"23456789"]);
        let (prefix, rest) = buffer_prefix(body, 2, Duration::from_secs(5), Some(4))
            .await
            .unwrap();
        assert_eq!(&prefix[..], b"01");
        let error = rest.collect().await.unwrap_err();
        let body_error = error
            .downcast_ref::<BodyError>()
            .expect("body error is preserved");
        assert!(matches!(body_error, BodyError::TooLarge));
    }

    #[tokio::test(start_paused = true)]
    async fn prefix_read_times_out_without_activity() {
        let error = buffer_prefix(PendingBody, 8, Duration::from_millis(100), None)
            .await
            .unwrap_err();
        assert!(matches!(error, BodyError::Timeout));
    }

    #[tokio::test(start_paused = true)]
    async fn forwarded_body_times_out_without_activity() {
        let body = limited(PendingBody, Duration::from_millis(100), None);
        let error = body.collect().await.unwrap_err();
        assert!(matches!(
            error.downcast_ref::<BodyError>(),
            Some(BodyError::Timeout)
        ));
    }

    #[tokio::test(start_paused = true)]
    async fn ready_body_is_not_failed_when_polled_late() {
        tokio::time::advance(Duration::from_secs(10)).await;
        let body =
            LimitedBody::new(ChunksBody::new(&[b"ok"]), Duration::from_millis(100), None).boxed();
        assert_eq!(collect(body).await, b"ok");
    }
}
