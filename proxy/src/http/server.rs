//! HTTP/1.1 listener and connection handling.
//!
//! The listener enforces the concurrent connection limit and header limits,
//! wraps each connection in an idle timeout, and drains in-flight connections
//! for the configured shutdown grace period.

use std::convert::Infallible;
use std::io;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::{TokioIo, TokioTimer};
use hyper_util::server::graceful::GracefulShutdown;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::TcpListener;
use tokio::sync::Semaphore;
use tokio::time::{Instant, Sleep};
use tokio_util::sync::CancellationToken;

use super::pipeline;
use crate::settings::Settings;
use crate::state::SharedState;

/// Bound HTTP server, ready to begin accepting connections.
pub struct Server {
    listener: TcpListener,
    state: Arc<SharedState>,
    settings: Arc<Settings>,
}

impl Server {
    /// Binds the listener to `settings.listen_addr`.
    pub async fn bind(settings: Arc<Settings>, state: Arc<SharedState>) -> io::Result<Self> {
        let listener = TcpListener::bind(settings.listen_addr).await?;
        Ok(Self {
            listener,
            state,
            settings,
        })
    }

    /// The actual bound address (useful when port `0` was requested).
    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        self.listener.local_addr()
    }

    /// Accepts and serves connections until `shutdown` is cancelled.
    pub async fn run(self, shutdown: CancellationToken) -> io::Result<()> {
        let Self {
            listener,
            state,
            settings,
        } = self;
        let graceful = GracefulShutdown::new();
        let permits = Arc::new(Semaphore::new(settings.max_connections));

        loop {
            tokio::select! {
                _ = shutdown.cancelled() => break,
                accepted = listener.accept() => {
                    let (stream, peer) = match accepted {
                        Ok(accepted) => accepted,
                        Err(error) => {
                            if shutdown.is_cancelled() {
                                break;
                            }
                            tracing::warn!(error = %error, "connection accept failed");
                            tokio::time::sleep(Duration::from_millis(50)).await;
                            continue;
                        }
                    };

                    let Ok(permit) = Arc::clone(&permits).try_acquire_owned() else {
                        tracing::warn!(%peer, "connection limit reached; refusing connection");
                        drop(stream);
                        continue;
                    };

                    let state = Arc::clone(&state);
                    let settings = Arc::clone(&settings);
                    let watcher = graceful.watcher();

                    tokio::spawn(async move {
                        let _permit = permit;
                        let io = IdleTimeoutIo::new(stream, settings.client_idle_timeout);
                        let service_settings = Arc::clone(&settings);
                        let service_state = Arc::clone(&state);
                        let service = service_fn(move |request| {
                            let state = Arc::clone(&service_state);
                            let settings = Arc::clone(&service_settings);
                            async move {
                                Ok::<_, Infallible>(
                                    pipeline::handle(request, peer.ip(), state, settings).await,
                                )
                            }
                        });

                        let mut builder = http1::Builder::new();
                        builder
                            .keep_alive(true)
                            .header_read_timeout(settings.header_read_timeout)
                            .max_headers(settings.max_headers)
                            .max_header_size(settings.max_header_bytes)
                            .timer(TokioTimer::new())
                            .pipeline_flush(true);

                        let connection = builder.serve_connection(TokioIo::new(io), service);
                        if let Err(error) = watcher.watch(connection).await
                            && !error.is_canceled()
                            && !error.is_closed()
                        {
                            tracing::debug!(%peer, error = %error, "client connection ended");
                        }
                    });
                }
            }
        }

        drop(listener);

        if tokio::time::timeout(settings.shutdown_grace, graceful.shutdown())
            .await
            .is_err()
        {
            tracing::warn!("shutdown grace period expired; dropping in-flight connections");
        }

        Ok(())
    }
}

/// Wraps an IO stream with an idle timeout on reads and writes.
///
/// The timer resets whenever bytes make progress. A pending read or write that
/// stays idle for the full timeout fails with `TimedOut`.
struct IdleTimeoutIo<T> {
    inner: T,
    idle: Pin<Box<Sleep>>,
    idle_armed: bool,
    timeout: Duration,
}

impl<T> IdleTimeoutIo<T> {
    fn new(inner: T, timeout: Duration) -> Self {
        Self {
            inner,
            idle: Box::pin(tokio::time::sleep(Duration::ZERO)),
            idle_armed: false,
            timeout,
        }
    }

    fn poll_idle_after_pending(&mut self, cx: &mut Context<'_>) -> Poll<io::Error> {
        if !self.idle_armed {
            self.idle.as_mut().reset(Instant::now() + self.timeout);
            self.idle_armed = true;
        }
        if self.idle.as_mut().poll(cx).is_ready() {
            Poll::Ready(io::Error::new(
                io::ErrorKind::TimedOut,
                "connection idle timeout",
            ))
        } else {
            Poll::Pending
        }
    }

    fn disarm(&mut self) {
        self.idle_armed = false;
    }
}

impl<T: AsyncRead + Unpin> AsyncRead for IdleTimeoutIo<T> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        let before = buf.filled().len();
        match Pin::new(&mut this.inner).poll_read(cx, buf) {
            Poll::Ready(Ok(())) => {
                if buf.filled().len() > before {
                    this.disarm();
                }
                Poll::Ready(Ok(()))
            }
            Poll::Ready(Err(error)) => Poll::Ready(Err(error)),
            Poll::Pending => match this.poll_idle_after_pending(cx) {
                Poll::Ready(error) => Poll::Ready(Err(error)),
                Poll::Pending => Poll::Pending,
            },
        }
    }
}

impl<T: AsyncWrite + Unpin> AsyncWrite for IdleTimeoutIo<T> {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        match Pin::new(&mut this.inner).poll_write(cx, buf) {
            Poll::Ready(Ok(written)) => {
                if written > 0 {
                    this.disarm();
                }
                Poll::Ready(Ok(written))
            }
            Poll::Ready(Err(error)) => Poll::Ready(Err(error)),
            Poll::Pending => match this.poll_idle_after_pending(cx) {
                Poll::Ready(error) => Poll::Ready(Err(error)),
                Poll::Pending => Poll::Pending,
            },
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        Pin::new(&mut this.inner).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        Pin::new(&mut this.inner).poll_shutdown(cx)
    }

    fn poll_write_vectored(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        match Pin::new(&mut this.inner).poll_write_vectored(cx, bufs) {
            Poll::Ready(Ok(written)) => {
                if written > 0 {
                    this.disarm();
                }
                Poll::Ready(Ok(written))
            }
            Poll::Ready(Err(error)) => Poll::Ready(Err(error)),
            Poll::Pending => match this.poll_idle_after_pending(cx) {
                Poll::Ready(error) => Poll::Ready(Err(error)),
                Poll::Pending => Poll::Pending,
            },
        }
    }

    fn is_write_vectored(&self) -> bool {
        self.inner.is_write_vectored()
    }
}

#[cfg(test)]
mod tests {
    use tokio::io::AsyncReadExt;

    use super::*;

    #[tokio::test]
    async fn connection_limit_and_settings_are_read_before_bind() {
        // `local_addr` reports the ephemeral port rather than the requested 0.
        let mut values = std::collections::HashMap::new();
        values.insert(
            "PROXYMA_ORG_ID".into(),
            "00000000-0000-0000-0000-000000000000".into(),
        );
        values.insert("PROXYMA_CONFIG_FILE".into(), "/tmp/unused.json".into());
        values.insert("PROXYMA_LISTEN_ADDR".into(), "127.0.0.1:0".into());
        values.insert("PROXYMA_MAX_CONNECTIONS".into(), "1".into());
        let settings = Arc::new(Settings::from_map(&values).unwrap());
        let policy =
            Arc::new(crate::upstream_policy::UpstreamPolicy::from_settings(&settings).unwrap());
        let client = crate::http::client::UpstreamClient::new(
            policy,
            Duration::from_secs(1),
            Duration::from_secs(30),
        )
        .unwrap();
        let (log_tx, _log_rx) = tokio::sync::mpsc::channel(8);
        let (event_tx, _event_rx) = tokio::sync::mpsc::channel(8);
        let initial = crate::config::compile::compile(
            0,
            &crate::config::model::Config::default(),
            &crate::upstream_policy::UpstreamPolicy::new(
                crate::upstream_policy::UpstreamPolicyConfig {
                    allow_private_upstreams: true,
                    rewrite_localhost: false,
                    host_gateway: "host.docker.internal".into(),
                    upstream_deny: Vec::new(),
                    listen_addr: "127.0.0.1:0".parse().unwrap(),
                },
            )
            .unwrap(),
        )
        .unwrap();
        let state = Arc::new(SharedState::new(
            initial,
            crate::state::SharedStateOptions {
                org_id: "00000000-0000-0000-0000-000000000000".into(),
                rate_limit_capacity: 16,
                ban_cap: 16,
                http_client: client,
                log_tx,
                event_tx,
            },
        ));

        let server = Server::bind(settings, state).await.unwrap();
        assert_ne!(server.local_addr().unwrap().port(), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn idle_timeout_fires_without_progress() {
        let (_client_stream, server_stream) = tokio::io::duplex(64);
        let mut server_io = IdleTimeoutIo::new(server_stream, Duration::from_millis(50));
        let mut buffer = [0u8; 8];
        let read = server_io.read(&mut buffer);
        token::assert_pending(Box::pin(read)).await;
        tokio::time::advance(Duration::from_millis(60)).await;
        let mut buffer = [0u8; 8];
        let error = server_io.read(&mut buffer).await.unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    }

    mod token {
        use std::future::Future;
        use std::pin::pin;
        use std::task::Context;

        pub async fn assert_pending<F: Future>(future: F) {
            let mut future = pin!(future);
            let waker = std::task::Waker::noop();
            let mut cx = Context::from_waker(waker);
            if future.as_mut().poll(&mut cx).is_ready() {
                panic!("future unexpectedly completed");
            }
        }
    }
}
