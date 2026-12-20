mod common;

use std::net::SocketAddr;
use std::sync::Arc;

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::Request as AxumRequest;
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response as AxumResponse;
use axum::routing::{get, post};
use futures_util::StreamExt;
use proxyma_proxy::app::{ReloadOutcome, apply_config_file};
use proxyma_proxy::bans::{BanRecord, BanSource, PutOutcome};
use proxyma_proxy::log_entry::Action;
use serde_json::{Value, json};
use time::OffsetDateTime;

use common::{
    TestProxy, envelope, http_client, raw_body, raw_header, raw_request, raw_status,
    spawn_upstream, upstream_url,
};

fn proxy_config(upstream: &str) -> Value {
    json!({
        "routes": [{
            "id": "app",
            "match": { "path_prefix": "/" },
            "upstream": { "url": upstream, "timeout_ms": 2000 }
        }],
        "rate_limit": { "enabled": false },
        "detection": { "enabled": false },
        "auto_block": { "enabled": false }
    })
}

fn custom_detection(action: &str, inspect: &[&str], max_body_bytes: u64, custom: Value) -> Value {
    json!({
        "enabled": true,
        "action": action,
        "inspect": inspect,
        "max_body_bytes": max_body_bytes,
        "builtin": {
            "sql_injection": false,
            "path_traversal": false,
            "xss": false,
            "command_injection": false,
            "null_bytes": false
        },
        "custom_sequences": custom
    })
}

async fn fallback_ok() -> &'static str {
    "ok"
}

async fn echo_body(body: Bytes) -> Bytes {
    body
}

async fn hang() -> AxumResponse {
    std::future::pending::<()>().await;
    unreachable!("pending never resolves")
}

#[tokio::test]
async fn forwards_headers_strips_hop_by_hop_and_logs_route() {
    async fn observe(request: AxumRequest) -> AxumResponse {
        let (parts, _body) = request.into_parts();
        let get = |name: &str| {
            parts
                .headers
                .get(name)
                .and_then(|value| value.to_str().ok())
                .map(str::to_owned)
        };
        let mut forbidden = Vec::new();
        for name in [
            "connection",
            "x-remove-me",
            "keep-alive",
            "te",
            "transfer-encoding",
        ] {
            if parts.headers.contains_key(name) {
                forbidden.push(name);
            }
        }
        let report = json!({
            "method": parts.method.as_str(),
            "path": parts.uri.path(),
            "query": parts.uri.query(),
            "host": get("host"),
            "x_forwarded_for": get("x-forwarded-for"),
            "x_forwarded_host": get("x-forwarded-host"),
            "x_forwarded_proto": get("x-forwarded-proto"),
            "x_custom": get("x-custom"),
            "forbidden": forbidden,
        });
        let body = serde_json::to_vec(&report).unwrap();
        AxumResponse::builder()
            .status(StatusCode::CREATED)
            .header("content-type", "application/json")
            .header("x-keep", "yes")
            .header("connection", "x-response-hop")
            .header("x-response-hop", "remove-me")
            .header("keep-alive", "timeout=1")
            .body(Body::from(body))
            .unwrap()
    }

    let upstream = spawn_upstream(Router::new().route("/v1/api/users/42", get(observe))).await;
    let config = json!({
        "routes": [{
            "id": "users",
            "match": { "path_prefix": "/api/users" },
            "upstream": { "url": format!("{}/v1", upstream_url(upstream)) }
        }],
        "rate_limit": { "enabled": false },
        "detection": { "enabled": false },
        "auto_block": { "enabled": false }
    });
    let mut proxy = TestProxy::start(1, config).await;

    let request = concat!(
        "GET /api/users/42?page=2&x=a%20b HTTP/1.1\r\n",
        "Host: client.example\r\n",
        "Connection: close, x-remove-me\r\n",
        "X-Remove-Me: secret\r\n",
        "Keep-Alive: timeout=5\r\n",
        "TE: trailers\r\n",
        "X-Forwarded-For: 198.51.100.7\r\n",
        "X-Custom: kept\r\n",
        "\r\n"
    );
    let response = raw_request(proxy.addr, request.as_bytes()).await;

    assert_eq!(raw_status(&response), 201);
    assert_eq!(raw_header(&response, "x-keep").as_deref(), Some("yes"));
    assert_eq!(raw_header(&response, "x-response-hop"), None);
    assert_eq!(raw_header(&response, "keep-alive"), None);

    let report: Value = serde_json::from_str(&raw_body(&response)).unwrap();
    assert_eq!(report["method"], "GET");
    assert_eq!(report["path"], "/v1/api/users/42");
    assert_eq!(report["query"], "page=2&x=a%20b");
    assert_eq!(report["host"], upstream.to_string());
    assert_eq!(report["x_forwarded_for"], "127.0.0.1");
    assert_eq!(report["x_forwarded_host"], "client.example");
    assert_eq!(report["x_forwarded_proto"], "http");
    assert_eq!(report["x_custom"], "kept");
    assert_eq!(report["forbidden"], json!([]));

    let log = proxy.next_log().await;
    assert_eq!(log.method, "GET");
    assert_eq!(log.path, "/api/users/42");
    assert_eq!(log.status, 201);
    assert_eq!(log.upstream, "users");
    assert_eq!(log.action, Action::Allowed);
    assert_eq!(log.rule, "");
    assert_eq!(log.config_version, 1);

    proxy.shutdown().await;
}

#[tokio::test]
async fn strip_prefix_and_upstream_base_path_compose() {
    async fn echo_path(request: AxumRequest) -> String {
        let uri = request.uri();
        match uri.query() {
            Some(query) => format!("{}?{query}", uri.path()),
            None => uri.path().to_owned(),
        }
    }

    let upstream = spawn_upstream(Router::new().fallback(echo_path)).await;
    let config = json!({
        "routes": [{
            "id": "users",
            "match": { "path_prefix": "/api/users" },
            "upstream": { "url": format!("{}/v2", upstream_url(upstream)) },
            "strip_prefix": true
        }],
        "rate_limit": { "enabled": false },
        "detection": { "enabled": false },
        "auto_block": { "enabled": false }
    });
    let mut proxy = TestProxy::start(1, config).await;

    let response = http_client()
        .get(format!(
            "http://{}/api/users/42?expand=1&q=a%20b",
            proxy.addr
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(response.text().await.unwrap(), "/v2/42?expand=1&q=a%20b");

    let log = proxy.next_log().await;
    assert_eq!(log.path, "/api/users/42");
    assert_eq!(log.status, 200);
    assert_eq!(log.upstream, "users");
    assert_eq!(log.action, Action::Allowed);

    proxy.shutdown().await;
}

#[tokio::test]
async fn no_route_returns_404_allowed() {
    let upstream = spawn_upstream(Router::new().fallback(fallback_ok)).await;
    let config = json!({
        "routes": [{
            "id": "api",
            "match": { "path_prefix": "/api" },
            "upstream": { "url": upstream_url(upstream) }
        }],
        "rate_limit": { "enabled": false },
        "detection": { "enabled": false },
        "auto_block": { "enabled": false }
    });
    let mut proxy = TestProxy::start(1, config).await;

    let response = http_client()
        .get(format!("http://{}/missing", proxy.addr))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 404);
    assert_eq!(response.text().await.unwrap(), "Not Found\n");

    let log = proxy.next_log().await;
    assert_eq!(log.status, 404);
    assert_eq!(log.upstream, "");
    assert_eq!(log.action, Action::Allowed);
    assert_eq!(log.rule, "");

    proxy.shutdown().await;
}

#[tokio::test]
async fn rate_limit_auto_bans_with_event_and_retry_after() {
    let upstream = spawn_upstream(Router::new().fallback(fallback_ok)).await;
    let config = json!({
        "routes": [{
            "id": "app",
            "match": { "path_prefix": "/" },
            "upstream": { "url": upstream_url(upstream) }
        }],
        "rate_limit": { "enabled": true, "requests": 1, "per": "minute" },
        "detection": { "enabled": false },
        "auto_block": {
            "enabled": true,
            "rules": [{
                "on": "rate_limit_exceeded",
                "threshold": 1,
                "window_seconds": 60,
                "ban_seconds": 60
            }]
        }
    });
    let mut proxy = TestProxy::start(1, config).await;
    let client = http_client();
    let url = format!("http://{}/", proxy.addr);

    let first = client.get(&url).send().await.unwrap();
    assert_eq!(first.status(), 200);
    assert_eq!(first.text().await.unwrap(), "ok");
    let first_log = proxy.next_log().await;
    assert_eq!(first_log.action, Action::Allowed);

    let second = client.get(&url).send().await.unwrap();
    assert_eq!(second.status(), 429);
    let retry_after: u64 = second
        .headers()
        .get("retry-after")
        .unwrap()
        .to_str()
        .unwrap()
        .parse()
        .unwrap();
    assert!((1..=60).contains(&retry_after));
    assert_eq!(second.text().await.unwrap(), "Too Many Requests\n");
    let second_log = proxy.next_log().await;
    assert_eq!(second_log.status, 429);
    assert_eq!(second_log.action, Action::RateLimited);
    assert_eq!(second_log.rule, "rate_limit_exceeded");

    let event = proxy.next_event().await;
    assert_eq!(event.ip.to_string(), "127.0.0.1");
    assert_eq!(event.source, BanSource::Auto);
    assert_eq!(event.rule, "rate_limit_exceeded");
    assert!(event.expires_at.is_some());

    let third = client.get(&url).send().await.unwrap();
    assert_eq!(third.status(), 403);
    assert_eq!(third.text().await.unwrap(), "Forbidden\n");
    let third_log = proxy.next_log().await;
    assert_eq!(third_log.status, 403);
    assert_eq!(third_log.action, Action::Blocked);
    assert_eq!(third_log.rule, "ban");

    proxy.shutdown().await;
}

#[tokio::test]
async fn manual_ban_beats_trusted_ip() {
    let upstream = spawn_upstream(Router::new().fallback(fallback_ok)).await;
    let config = json!({
        "trusted_ips": ["127.0.0.1"],
        "routes": [{
            "id": "app",
            "match": { "path_prefix": "/" },
            "upstream": { "url": upstream_url(upstream) }
        }],
        "rate_limit": { "enabled": false },
        "detection": { "enabled": false },
        "auto_block": { "enabled": false }
    });
    let mut proxy = TestProxy::start(1, config).await;
    let now = OffsetDateTime::now_utc();
    let record = BanRecord {
        ip: "127.0.0.1".parse().unwrap(),
        source: BanSource::Manual,
        reason: "operator ban".to_owned(),
        rule: "manual".to_owned(),
        created_by: Some("user-1".to_owned()),
        created_at: now,
        expires_at: None,
    };
    assert_eq!(
        proxy.state.bans().apply_put(record, now),
        PutOutcome::Inserted
    );

    let response = http_client()
        .get(format!("http://{}/", proxy.addr))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 403);
    assert_eq!(response.text().await.unwrap(), "Forbidden\n");
    let log = proxy.next_log().await;
    assert_eq!(log.status, 403);
    assert_eq!(log.action, Action::Blocked);
    assert_eq!(log.rule, "ban");

    proxy.shutdown().await;
}

#[tokio::test]
async fn trusted_ip_bypasses_rate_limit_and_detection() {
    let upstream = spawn_upstream(Router::new().fallback(fallback_ok)).await;
    let config = json!({
        "trusted_ips": ["127.0.0.1"],
        "routes": [{
            "id": "app",
            "match": { "path_prefix": "/" },
            "upstream": { "url": upstream_url(upstream) }
        }],
        "rate_limit": { "enabled": true, "requests": 1, "per": "minute" },
        "detection": custom_detection(
            "block",
            &["path"],
            64,
            json!([{ "name": "scanner", "type": "text", "value": "evil" }])
        ),
        "auto_block": {
            "enabled": true,
            "rules": [{
                "on": "malicious_request",
                "threshold": 1,
                "window_seconds": 60,
                "ban_seconds": 60
            }]
        }
    });
    let mut proxy = TestProxy::start(1, config).await;
    let client = http_client();
    let url = format!("http://{}/evil", proxy.addr);

    for _ in 0..2 {
        let response = client.get(&url).send().await.unwrap();
        assert_eq!(response.status(), 200);
        assert_eq!(response.text().await.unwrap(), "ok");
        let log = proxy.next_log().await;
        assert_eq!(log.status, 200);
        assert_eq!(log.action, Action::Allowed);
        assert_eq!(log.rule, "");
    }

    proxy.shutdown().await;
}

#[tokio::test]
async fn detection_blocks_body_prefix_without_draining() {
    let upstream = spawn_upstream(Router::new().route("/upload", post(echo_body))).await;
    let config = json!({
        "routes": [{
            "id": "upload",
            "match": { "path_prefix": "/upload" },
            "upstream": { "url": upstream_url(upstream) }
        }],
        "rate_limit": { "enabled": false },
        "detection": custom_detection(
            "block",
            &["body"],
            16,
            json!([{ "name": "body-scanner", "type": "text", "value": "BADBODY" }])
        ),
        "auto_block": { "enabled": false }
    });
    let mut proxy = TestProxy::start(1, config).await;

    // Deliberately announce a large body and send only the 16-byte prefix.
    // A blocking response must close without waiting for the remaining bytes.
    let mut request = concat!(
        "POST /upload HTTP/1.1\r\n",
        "Host: test\r\n",
        "Content-Length: 1000000\r\n",
        "Connection: close\r\n",
        "\r\n"
    )
    .as_bytes()
    .to_vec();
    request.extend_from_slice(b"xxBADBODYyyyyyyy");

    let response = raw_request(proxy.addr, &request).await;
    assert_eq!(raw_status(&response), 403);
    assert_eq!(
        raw_header(&response, "connection").as_deref(),
        Some("close")
    );
    assert_eq!(raw_body(&response), "Forbidden\n");

    let log = proxy.next_log().await;
    assert_eq!(log.status, 403);
    assert_eq!(log.upstream, "upload");
    assert_eq!(log.action, Action::Malicious);
    assert_eq!(log.rule, "body-scanner");

    proxy.shutdown().await;
}

#[tokio::test]
async fn detection_scans_only_body_prefix_and_forwards_full_body() {
    let upstream = spawn_upstream(Router::new().route("/upload", post(echo_body))).await;
    let config = json!({
        "routes": [{
            "id": "upload",
            "match": { "path_prefix": "/upload" },
            "upstream": { "url": upstream_url(upstream) }
        }],
        "rate_limit": { "enabled": false },
        "detection": custom_detection(
            "block",
            &["body"],
            16,
            json!([{ "name": "needle", "type": "text", "value": "NEEDLE" }])
        ),
        "auto_block": { "enabled": false }
    });
    let mut proxy = TestProxy::start(1, config).await;

    let mut body = b"0123456789abcdef".to_vec();
    body.extend_from_slice(b"NEEDLE-after-the-scanned-prefix-and-more-bytes");
    let response = http_client()
        .post(format!("http://{}/upload", proxy.addr))
        .body(body.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(response.bytes().await.unwrap().as_ref(), body.as_slice());

    let log = proxy.next_log().await;
    assert_eq!(log.status, 200);
    assert_eq!(log.action, Action::Allowed);
    assert_eq!(log.rule, "");
    assert!(log.latency_ms < 2000);

    proxy.shutdown().await;
}

#[tokio::test]
async fn detection_log_mode_forwards_and_does_not_auto_ban() {
    let upstream = spawn_upstream(Router::new().fallback(fallback_ok)).await;
    let config = json!({
        "routes": [{
            "id": "app",
            "match": { "path_prefix": "/" },
            "upstream": { "url": upstream_url(upstream) }
        }],
        "rate_limit": { "enabled": false },
        "detection": custom_detection(
            "log",
            &["path"],
            64,
            json!([{ "name": "scan", "type": "text", "value": "evil" }])
        ),
        "auto_block": {
            "enabled": true,
            "rules": [{
                "on": "malicious_request",
                "threshold": 1,
                "window_seconds": 60,
                "ban_seconds": 60
            }]
        }
    });
    let mut proxy = TestProxy::start(1, config).await;
    let client = http_client();
    let url = format!("http://{}/evil", proxy.addr);

    for _ in 0..2 {
        let response = client.get(&url).send().await.unwrap();
        assert_eq!(response.status(), 200);
        assert_eq!(response.text().await.unwrap(), "ok");
        let log = proxy.next_log().await;
        assert_eq!(log.status, 200);
        assert_eq!(log.action, Action::Malicious);
        assert_eq!(log.rule, "scan");
    }
    assert!(proxy.events.try_recv().is_err());

    proxy.shutdown().await;
}

#[tokio::test]
async fn body_hard_cap_returns_413() {
    let upstream = spawn_upstream(Router::new().route("/", post(echo_body))).await;
    let config = proxy_config(&upstream_url(upstream));
    let mut proxy =
        TestProxy::start_with(1, config, &[("PROXYMA_MAX_REQUEST_BODY_BYTES", "16")]).await;
    let client = http_client();
    let url = format!("http://{}/", proxy.addr);

    let at_limit = client.post(&url).body(vec![b'a'; 16]).send().await.unwrap();
    assert_eq!(at_limit.status(), 200);
    assert_eq!(at_limit.text().await.unwrap().len(), 16);
    proxy.next_log().await;

    let over_limit = client.post(&url).body(vec![b'a'; 32]).send().await.unwrap();
    assert_eq!(over_limit.status(), 413);
    assert_eq!(over_limit.text().await.unwrap(), "Payload Too Large\n");
    let log = proxy.next_log().await;
    assert_eq!(log.status, 413);
    assert_eq!(log.action, Action::Blocked);
    assert_eq!(log.rule, "body_limit");

    proxy.shutdown().await;
}

#[tokio::test]
async fn chunked_body_hard_cap_returns_413_while_streaming() {
    let upstream = spawn_upstream(Router::new().route("/", post(echo_body))).await;
    let config = proxy_config(&upstream_url(upstream));
    let mut proxy =
        TestProxy::start_with(1, config, &[("PROXYMA_MAX_REQUEST_BODY_BYTES", "16")]).await;

    let request = concat!(
        "POST / HTTP/1.1\r\n",
        "Host: test\r\n",
        "Transfer-Encoding: chunked\r\n",
        "Connection: close\r\n",
        "\r\n",
        "a\r\n0123456789\r\n",
        "a\r\nabcdefghij\r\n",
        "0\r\n\r\n"
    );
    let response = raw_request(proxy.addr, request.as_bytes()).await;
    assert_eq!(raw_status(&response), 413);
    assert_eq!(raw_body(&response), "Payload Too Large\n");

    let log = proxy.next_log().await;
    assert_eq!(log.status, 413);
    assert_eq!(log.action, Action::Blocked);
    assert_eq!(log.rule, "body_limit");

    proxy.shutdown().await;
}

#[tokio::test]
async fn upstream_connection_failure_returns_502() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let dead_addr: SocketAddr = listener.local_addr().unwrap();
    drop(listener);

    let config = proxy_config(&upstream_url(dead_addr));
    let mut proxy = TestProxy::start(1, config).await;

    let response = http_client()
        .get(format!("http://{}/", proxy.addr))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 502);
    assert_eq!(response.text().await.unwrap(), "Bad Gateway\n");
    let log = proxy.next_log().await;
    assert_eq!(log.status, 502);
    assert_eq!(log.upstream, "app");
    assert_eq!(log.action, Action::Allowed);
    assert_eq!(log.rule, "");

    proxy.shutdown().await;
}

#[tokio::test]
async fn upstream_timeout_returns_504() {
    let upstream = spawn_upstream(Router::new().fallback(hang)).await;
    let config = json!({
        "routes": [{
            "id": "app",
            "match": { "path_prefix": "/" },
            "upstream": { "url": upstream_url(upstream), "timeout_ms": 100 }
        }],
        "rate_limit": { "enabled": false },
        "detection": { "enabled": false },
        "auto_block": { "enabled": false }
    });
    let mut proxy = TestProxy::start(1, config).await;

    let response = http_client()
        .get(format!("http://{}/", proxy.addr))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 504);
    assert_eq!(response.text().await.unwrap(), "Gateway Timeout\n");
    let log = proxy.next_log().await;
    assert_eq!(log.status, 504);
    assert_eq!(log.upstream, "app");
    assert_eq!(log.action, Action::Allowed);

    proxy.shutdown().await;
}

#[tokio::test]
async fn client_body_idle_timeout_while_reading_prefix_returns_408() {
    let upstream = spawn_upstream(Router::new().fallback(fallback_ok)).await;
    let config = json!({
        "routes": [{
            "id": "app",
            "match": { "path_prefix": "/" },
            "upstream": { "url": upstream_url(upstream) }
        }],
        "rate_limit": { "enabled": false },
        "detection": custom_detection(
            "block",
            &["body"],
            64,
            json!([{ "name": "never", "type": "text", "value": "NEVERMATCH" }])
        ),
        "auto_block": { "enabled": false }
    });
    let mut proxy =
        TestProxy::start_with(1, config, &[("PROXYMA_CLIENT_BODY_IDLE_TIMEOUT", "100ms")]).await;

    let request = concat!(
        "POST / HTTP/1.1\r\n",
        "Host: test\r\n",
        "Content-Length: 100\r\n",
        "Connection: close\r\n",
        "\r\n",
        "hello"
    );
    let response = raw_request(proxy.addr, request.as_bytes()).await;
    assert_eq!(raw_status(&response), 408);
    assert_eq!(raw_body(&response), "Request Timeout\n");
    let log = proxy.next_log().await;
    assert_eq!(log.status, 408);
    assert_eq!(log.upstream, "app");
    assert_eq!(log.action, Action::Allowed);
    assert_eq!(log.rule, "");

    proxy.shutdown().await;
}

#[tokio::test]
async fn upstream_response_body_idle_timeout_aborts_stream() {
    async fn streaming() -> AxumResponse {
        let first = futures_util::stream::iter(vec![Ok::<Bytes, std::io::Error>(
            Bytes::from_static(b"first-chunk"),
        )]);
        let stream = first.chain(futures_util::stream::pending());
        AxumResponse::builder()
            .status(StatusCode::OK)
            .header("content-type", "text/plain")
            .body(Body::from_stream(stream))
            .unwrap()
    }

    let upstream = spawn_upstream(Router::new().fallback(streaming)).await;
    let config = proxy_config(&upstream_url(upstream));
    let mut proxy = TestProxy::start_with(
        1,
        config,
        &[("PROXYMA_UPSTREAM_BODY_IDLE_TIMEOUT", "100ms")],
    )
    .await;

    let request = "GET / HTTP/1.1\r\nHost: test\r\nConnection: close\r\n\r\n";
    let response = raw_request(proxy.addr, request.as_bytes()).await;
    assert_eq!(raw_status(&response), 200);
    assert!(
        raw_body(&response).contains("first-chunk"),
        "expected the first chunk to be forwarded, got: {:?}",
        raw_body(&response)
    );

    let log = proxy.next_log().await;
    assert_eq!(log.status, 200);
    assert_eq!(log.action, Action::Allowed);

    proxy.shutdown().await;
}

#[tokio::test]
async fn x_forwarded_for_source_is_used_for_policy_and_upstream_header() {
    async fn echo_forwarded_for(headers: HeaderMap) -> String {
        headers
            .get("x-forwarded-for")
            .and_then(|value| value.to_str().ok())
            .unwrap_or("")
            .to_owned()
    }

    let upstream = spawn_upstream(Router::new().fallback(echo_forwarded_for)).await;
    let config = json!({
        "client_ip": { "source": "x_forwarded_for" },
        "routes": [{
            "id": "app",
            "match": { "path_prefix": "/" },
            "upstream": { "url": upstream_url(upstream) }
        }],
        "rate_limit": { "enabled": false },
        "detection": { "enabled": false },
        "auto_block": { "enabled": false }
    });
    let mut proxy = TestProxy::start(1, config).await;

    let response = http_client()
        .get(format!("http://{}/", proxy.addr))
        .header("x-forwarded-for", "203.0.113.9, 10.0.0.1")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(response.text().await.unwrap(), "203.0.113.9");
    let log = proxy.next_log().await;
    assert_eq!(log.client_ip, "203.0.113.9");

    proxy.shutdown().await;
}

#[tokio::test]
async fn config_file_reload_rules_and_rejection_keep_previous_config() {
    async fn upstream_a() -> &'static str {
        "A"
    }
    async fn upstream_b() -> &'static str {
        "B"
    }

    let a = spawn_upstream(Router::new().fallback(upstream_a)).await;
    let b = spawn_upstream(Router::new().fallback(upstream_b)).await;
    let mut proxy = TestProxy::start(1, proxy_config(&upstream_url(a))).await;
    let client = http_client();
    let url = format!("http://{}/", proxy.addr);
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("config.json");

    let response = client.get(&url).send().await.unwrap();
    assert_eq!(response.text().await.unwrap(), "A");
    proxy.next_log().await;

    std::fs::write(
        &path,
        serde_json::to_vec(&envelope(2, proxy_config(&upstream_url(b)))).unwrap(),
    )
    .unwrap();
    assert!(matches!(
        apply_config_file(
            &proxy.state,
            &path,
            proxy.settings.max_config_bytes,
            &proxy.policy,
        ),
        ReloadOutcome::Applied(2)
    ));
    assert_eq!(proxy.state.config().version(), 2);
    let response = client.get(&url).send().await.unwrap();
    assert_eq!(response.text().await.unwrap(), "B");
    let log = proxy.next_log().await;
    assert_eq!(log.config_version, 2);

    let invalid = json!({
        "version": 3,
        "schema_version": 1,
        "config": {
            "routes": [{
                "id": "broken",
                "match": { "path_prefix": "/" },
                "upstream": { "url": "not a url" }
            }]
        }
    });
    std::fs::write(&path, serde_json::to_vec(&invalid).unwrap()).unwrap();
    match apply_config_file(
        &proxy.state,
        &path,
        proxy.settings.max_config_bytes,
        &proxy.policy,
    ) {
        ReloadOutcome::Rejected { version, errors } => {
            assert_eq!(version, Some(3));
            assert!(!errors.is_empty());
        }
        other => panic!("expected rejection, got {other:?}"),
    }
    assert_eq!(proxy.state.config().version(), 2);
    let response = client.get(&url).send().await.unwrap();
    assert_eq!(response.text().await.unwrap(), "B");
    let log = proxy.next_log().await;
    assert_eq!(log.config_version, 2);

    std::fs::write(
        &path,
        serde_json::to_vec(&envelope(1, proxy_config(&upstream_url(a)))).unwrap(),
    )
    .unwrap();
    assert!(matches!(
        apply_config_file(
            &proxy.state,
            &path,
            proxy.settings.max_config_bytes,
            &proxy.policy,
        ),
        ReloadOutcome::IgnoredLower(1)
    ));
    assert_eq!(proxy.state.config().version(), 2);

    std::fs::write(
        &path,
        serde_json::to_vec(&envelope(2, proxy_config(&upstream_url(b)))).unwrap(),
    )
    .unwrap();
    assert!(matches!(
        apply_config_file(
            &proxy.state,
            &path,
            proxy.settings.max_config_bytes,
            &proxy.policy,
        ),
        ReloadOutcome::AlreadyApplied(2)
    ));
    assert_eq!(proxy.state.config().version(), 2);

    proxy.shutdown().await;
}

#[tokio::test]
async fn hot_reload_under_concurrent_requests_logs_coherent_versions() {
    async fn upstream_a() -> &'static str {
        "A"
    }
    async fn upstream_b() -> &'static str {
        "B"
    }

    let a = spawn_upstream(Router::new().fallback(upstream_a)).await;
    let b = spawn_upstream(Router::new().fallback(upstream_b)).await;
    let mut proxy = TestProxy::start(1, proxy_config(&upstream_url(a))).await;
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("config.json");

    std::fs::write(
        &path,
        serde_json::to_vec(&envelope(2, proxy_config(&upstream_url(b)))).unwrap(),
    )
    .unwrap();
    assert!(matches!(
        apply_config_file(
            &proxy.state,
            &path,
            proxy.settings.max_config_bytes,
            &proxy.policy,
        ),
        ReloadOutcome::Applied(2)
    ));

    let client = http_client();
    let url = format!("http://{}/", proxy.addr);
    let barrier = Arc::new(tokio::sync::Barrier::new(9));
    const CLIENTS: usize = 8;
    const REQUESTS_PER_CLIENT: usize = 40;

    let mut tasks = Vec::new();
    for _ in 0..CLIENTS {
        let client = client.clone();
        let url = url.clone();
        let barrier = Arc::clone(&barrier);
        tasks.push(tokio::spawn(async move {
            barrier.wait().await;
            for _ in 0..REQUESTS_PER_CLIENT {
                let response = client.get(&url).send().await.unwrap();
                assert_eq!(response.status(), 200);
                let body = response.text().await.unwrap();
                assert!(body == "A" || body == "B", "unexpected body: {body}");
            }
        }));
    }

    barrier.wait().await;
    tokio::task::yield_now().await;

    std::fs::write(
        &path,
        serde_json::to_vec(&envelope(3, proxy_config(&upstream_url(a)))).unwrap(),
    )
    .unwrap();
    assert!(matches!(
        apply_config_file(
            &proxy.state,
            &path,
            proxy.settings.max_config_bytes,
            &proxy.policy,
        ),
        ReloadOutcome::Applied(3)
    ));

    let invalid = json!({
        "version": 4,
        "schema_version": 1,
        "config": { "routes": "not-an-array" }
    });
    std::fs::write(&path, serde_json::to_vec(&invalid).unwrap()).unwrap();
    assert!(matches!(
        apply_config_file(
            &proxy.state,
            &path,
            proxy.settings.max_config_bytes,
            &proxy.policy,
        ),
        ReloadOutcome::Rejected {
            version: Some(4),
            ..
        }
    ));

    std::fs::write(
        &path,
        serde_json::to_vec(&envelope(5, proxy_config(&upstream_url(b)))).unwrap(),
    )
    .unwrap();
    assert!(matches!(
        apply_config_file(
            &proxy.state,
            &path,
            proxy.settings.max_config_bytes,
            &proxy.policy,
        ),
        ReloadOutcome::Applied(5)
    ));

    for task in tasks {
        task.await.expect("client task succeeded");
    }
    assert_eq!(proxy.state.config().version(), 5);

    let expected_logs = CLIENTS * REQUESTS_PER_CLIENT;
    for _ in 0..expected_logs {
        let log = proxy.next_log().await;
        assert_eq!(log.status, 200);
        assert_eq!(log.upstream, "app");
        assert_eq!(log.action, Action::Allowed);
        assert!(
            matches!(log.config_version, 1 | 2 | 3 | 5),
            "unexpected config version {}",
            log.config_version
        );
    }

    proxy.shutdown().await;
}
