mod common;

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::State as AxumState;
use axum::routing::get;
use bytes::Bytes;
use common::nats::{
    NatsHarness, TcpRelay, clear_captured_logs, create_bans_bucket, delete_bans_bucket, envelope,
    init_test_logging, listener_refuses, nats_target, next_ack, next_json, next_message,
    wait_for_listener, wait_for_log, within,
};
use common::{http_client, spawn_upstream, upstream_url};
use futures_util::StreamExt;
use proxyma_proxy::app::{run_with_shutdown, run_with_shutdown_and_task};
use proxyma_proxy::bans::{BanRecord, BanSource};
use proxyma_proxy::error::{Error, Result as ProxyResult};
use proxyma_proxy::settings::Settings;
use serde_json::{Value, json};
use time::OffsetDateTime;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

const WAIT: Duration = Duration::from_secs(15);
const BUFFERED_REQUESTS: usize = 6;

struct RunningProxy {
    addr: SocketAddr,
    shutdown: CancellationToken,
    task: Option<JoinHandle<ProxyResult<()>>>,
}

impl RunningProxy {
    fn task_mut(&mut self) -> &mut JoinHandle<ProxyResult<()>> {
        self.task.as_mut().expect("proxy task present")
    }

    fn is_finished(&self) -> bool {
        self.task.as_ref().is_some_and(|task| task.is_finished())
    }

    async fn wait_listening(&mut self) {
        let addr = self.addr;
        wait_for_listener(addr, self.task_mut()).await;
    }

    async fn finish(mut self) -> ProxyResult<()> {
        let task = self.task.take().expect("proxy task present");
        within(WAIT, "proxy task completion", task)
            .await
            .unwrap_or_else(|error| panic!("proxy task join failed: {error}"))
    }

    async fn stop(self) {
        self.shutdown.cancel();
        match self.finish().await {
            Ok(()) => {}
            Err(error) => panic!("proxy exited with error: {error}"),
        }
    }
}

impl Drop for RunningProxy {
    fn drop(&mut self) {
        self.shutdown.cancel();
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

async fn reserve_addr() -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    listener.local_addr().unwrap()
}

fn settings(
    org_id: &str,
    nats_url: &str,
    listen_addr: SocketAddr,
    overrides: &[(&str, &str)],
) -> Settings {
    let mut values = HashMap::from([
        ("PROXYMA_ORG_ID".to_owned(), org_id.to_owned()),
        ("PROXYMA_NATS_URL".to_owned(), nats_url.to_owned()),
        ("PROXYMA_LISTEN_ADDR".to_owned(), listen_addr.to_string()),
        ("PROXYMA_REWRITE_LOCALHOST".to_owned(), "false".to_owned()),
    ]);
    for (key, value) in overrides {
        values.insert((*key).to_owned(), (*value).to_owned());
    }
    Settings::from_map(&values).expect("test settings are valid")
}

fn route_config(upstream: &str) -> Value {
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

fn xff_config(upstream: &str) -> Value {
    let mut config = route_config(upstream);
    config["client_ip"] = json!({ "source": "x_forwarded_for" });
    config
}

fn auto_ban_config(upstream: &str) -> Value {
    json!({
        "client_ip": { "source": "x_forwarded_for" },
        "routes": [{
            "id": "app",
            "match": { "path_prefix": "/" },
            "upstream": { "url": upstream, "timeout_ms": 2000 }
        }],
        "rate_limit": { "enabled": true, "requests": 1, "per": "minute" },
        "detection": { "enabled": false },
        "auto_block": {
            "enabled": true,
            "rules": [{
                "on": "rate_limit_exceeded",
                "threshold": 1,
                "window_seconds": 60,
                "ban_seconds": 900
            }]
        }
    })
}

async fn spawn_proxy(settings: Settings) -> RunningProxy {
    init_test_logging();
    let addr = settings.listen_addr;
    let shutdown = CancellationToken::new();
    let task_shutdown = shutdown.clone();
    let task = tokio::spawn(run_with_shutdown(settings, task_shutdown));
    RunningProxy {
        addr,
        shutdown,
        task: Some(task),
    }
}

async fn start_proxy(settings: Settings) -> RunningProxy {
    let mut proxy = spawn_proxy(settings).await;
    proxy.wait_listening().await;
    proxy
}

async fn get_as(addr: SocketAddr, ip: &str, path: &str) -> (u16, String) {
    let response = http_client()
        .get(format!("http://{addr}{path}"))
        .header("x-forwarded-for", ip)
        .send()
        .await
        .unwrap_or_else(|error| panic!("request {path} as {ip} failed: {error}"));
    let status = response.status().as_u16();
    let body = response
        .text()
        .await
        .unwrap_or_else(|error| panic!("read body for {path}: {error}"));
    (status, body)
}

async fn wait_for_status(addr: SocketAddr, ip: &str, path: &str, expected: u16, label: &str) {
    within(WAIT, label, async {
        loop {
            let (status, _) = get_as(addr, ip, path).await;
            if status == expected {
                return;
            }
            tokio::task::yield_now().await;
        }
    })
    .await;
}

fn ban_json(ip: &str, expires_at: Option<OffsetDateTime>) -> Vec<u8> {
    let record = BanRecord {
        ip: ip.parse().unwrap(),
        source: BanSource::Manual,
        reason: "abuse".to_owned(),
        rule: "manual".to_owned(),
        created_by: Some("user-1".to_owned()),
        created_at: OffsetDateTime::now_utc(),
        expires_at,
    };
    serde_json::to_vec(&record).unwrap()
}

fn manual_ban_json(ip: &str) -> Vec<u8> {
    ban_json(
        ip,
        Some(OffsetDateTime::now_utc() + time::Duration::hours(1)),
    )
}

async fn next_heartbeat_with_version(
    heartbeats: &mut async_nats::Subscriber,
    version: u64,
) -> Value {
    let deadline = tokio::time::Instant::now() + WAIT;
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        let heartbeat: Value = next_json(heartbeats, remaining, "heartbeat").await;
        if heartbeat["config_version"] == version {
            assert!(heartbeat["uptime_seconds"].is_u64());
            return heartbeat;
        }
    }
}

#[tokio::test]
async fn startup_direct_get_loads_acked_config_and_publishes_ack_heartbeat_and_log() {
    let Some(harness) = NatsHarness::start().await else {
        return;
    };
    async fn ok() -> &'static str {
        "ok"
    }
    let upstream = spawn_upstream(axum::Router::new().fallback(ok)).await;
    harness
        .provision(route_config(&upstream_url(upstream)))
        .await;

    // Simulate a previous proxy incarnation acknowledging v1 through the
    // durable consumer, so the new instance must use Direct Get to see it.
    let consumer = harness
        .jetstream
        .get_stream("CONFIG")
        .await
        .unwrap()
        .get_consumer::<async_nats::jetstream::consumer::pull::Config>(&harness.config_consumer())
        .await
        .unwrap();
    let mut messages = consumer.messages().await.unwrap();
    let message = within(WAIT, "config consumer delivery", messages.next())
        .await
        .unwrap()
        .unwrap();
    message.ack().await.unwrap();
    drop(messages);

    let mut acks = harness.subscribe(&harness.org_subject("config.ack")).await;
    let mut heartbeats = harness.subscribe(&harness.org_subject("heartbeat")).await;
    let mut logs = harness.subscribe(&harness.org_subject("logs")).await;

    let addr = reserve_addr().await;
    let proxy = start_proxy(settings(
        &harness.org_id,
        &harness.url,
        addr,
        &[("PROXYMA_HEARTBEAT_INTERVAL", "1s")],
    ))
    .await;

    let ack = next_ack(&mut acks, 1, "applied", WAIT).await;
    assert_eq!(ack, json!({ "version": 1, "status": "applied" }));

    let heartbeat = next_heartbeat_with_version(&mut heartbeats, 1).await;
    assert!(serde_json::to_vec(&heartbeat).unwrap().len() <= 256);

    let response = http_client()
        .get(format!("http://{}/hello?token=secret", proxy.addr))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(response.text().await.unwrap(), "ok");

    let log: Value = next_json(&mut logs, WAIT, "request log").await;
    assert_eq!(log["org_id"], harness.org_id);
    assert_eq!(log["path"], "/hello");
    assert_eq!(log["status"], 200);
    assert_eq!(log["upstream"], "app");
    assert_eq!(log["config_version"], 1);
    assert_eq!(log["action"], "allowed");
    assert_eq!(log["rule"], "");
    assert!(!serde_json::to_string(&log).unwrap().contains("secret"));

    proxy.stop().await;
}

#[tokio::test]
async fn config_updates_apply_reject_reack_ignore_lower_and_malformed() {
    let Some(harness) = NatsHarness::start().await else {
        return;
    };
    async fn one() -> &'static str {
        "one"
    }
    async fn two() -> &'static str {
        "two"
    }
    async fn three() -> &'static str {
        "three"
    }
    let upstream1 = spawn_upstream(axum::Router::new().fallback(one)).await;
    let upstream2 = spawn_upstream(axum::Router::new().fallback(two)).await;
    let upstream3 = spawn_upstream(axum::Router::new().fallback(three)).await;
    harness
        .provision(xff_config(&upstream_url(upstream1)))
        .await;

    let mut acks = harness.subscribe(&harness.org_subject("config.ack")).await;
    let mut logs = harness.subscribe(&harness.org_subject("logs")).await;

    let addr = reserve_addr().await;
    let proxy = start_proxy(settings(&harness.org_id, &harness.url, addr, &[])).await;
    let ack = next_ack(&mut acks, 1, "applied", WAIT).await;
    assert_eq!(ack, json!({ "version": 1, "status": "applied" }));

    let (status, body) = get_as(proxy.addr, "203.0.113.10", "/one").await;
    assert_eq!((status, body.as_str()), (200, "one"));
    let log: Value = next_json(&mut logs, WAIT, "v1 request log").await;
    assert_eq!(log["path"], "/one");
    assert_eq!(log["config_version"], 1);

    // Higher valid version is applied.
    harness
        .publish_config(&envelope(2, xff_config(&upstream_url(upstream2))))
        .await;
    let ack = next_ack(&mut acks, 2, "applied", WAIT).await;
    assert_eq!(ack, json!({ "version": 2, "status": "applied" }));
    let (status, body) = get_as(proxy.addr, "203.0.113.11", "/two").await;
    assert_eq!((status, body.as_str()), (200, "two"));
    let log: Value = next_json(&mut logs, WAIT, "v2 request log").await;
    assert_eq!(log["path"], "/two");
    assert_eq!(log["config_version"], 2);

    // Higher invalid version is rejected with JSON Pointer errors and does
    // not replace the running config.
    let mut invalid = xff_config(&upstream_url(upstream2));
    invalid["routes"][0]["upstream"]["url"] = json!("ftp://example.com");
    harness.publish_config(&envelope(3, invalid)).await;
    let ack = next_ack(&mut acks, 3, "rejected", WAIT).await;
    let errors = ack["errors"].as_array().expect("rejected ack has errors");
    assert!(errors.iter().any(|error| {
        error["path"] == "/routes/0/upstream/url"
            && error["message"]
                .as_str()
                .is_some_and(|message| message.contains("http"))
    }));
    let (status, body) = get_as(proxy.addr, "203.0.113.12", "/still-two").await;
    assert_eq!((status, body.as_str()), (200, "two"));
    let log: Value = next_json(&mut logs, WAIT, "post-rejection log").await;
    assert_eq!(log["path"], "/still-two");
    assert_eq!(log["config_version"], 2);

    // Equal version is re-acknowledged to recover a lost ack.
    harness
        .publish_config(&envelope(2, xff_config(&upstream_url(upstream2))))
        .await;
    let ack = next_ack(&mut acks, 2, "applied", WAIT).await;
    assert_eq!(ack, json!({ "version": 2, "status": "applied" }));

    // Lower version is ignored before validation and produces no app-level
    // ack. Wait for the JetStream ack first so we know it was delivered.
    let lower_seq = harness
        .publish_config(&envelope(1, json!({ "routes": "bad" })))
        .await;
    harness.wait_consumer_acked(lower_seq).await;
    harness
        .publish_config(&envelope(4, xff_config(&upstream_url(upstream3))))
        .await;
    let mut seen_after_lower = Vec::new();
    loop {
        let ack: Value = next_json(&mut acks, WAIT, "ack after lower").await;
        seen_after_lower.push(ack.clone());
        if ack["version"] == 4 {
            break;
        }
    }
    assert!(
        seen_after_lower.iter().all(|ack| ack["version"] != 1),
        "lower version produced an app-level ack: {seen_after_lower:?}"
    );
    assert_eq!(
        seen_after_lower.last().unwrap(),
        &json!({ "version": 4, "status": "applied" })
    );
    let (status, body) = get_as(proxy.addr, "203.0.113.13", "/four").await;
    assert_eq!((status, body.as_str()), (200, "three"));
    let log: Value = next_json(&mut logs, WAIT, "v4 request log").await;
    assert_eq!(log["path"], "/four");
    assert_eq!(log["config_version"], 4);

    // A malformed envelope has no readable version: it is JetStream-acked by
    // the consumer but produces no app-level ack.
    let malformed_seq = harness
        .publish_config_bytes(Bytes::from_static(b"not-json"))
        .await;
    harness.wait_consumer_acked(malformed_seq).await;
    harness
        .publish_config(&envelope(5, xff_config(&upstream_url(upstream1))))
        .await;
    let ack: Value = next_json(&mut acks, WAIT, "ack after malformed").await;
    assert_eq!(ack, json!({ "version": 5, "status": "applied" }));
    let (status, body) = get_as(proxy.addr, "203.0.113.14", "/five").await;
    assert_eq!((status, body.as_str()), (200, "one"));
    let log: Value = next_json(&mut logs, WAIT, "v5 request log").await;
    assert_eq!(log["path"], "/five");
    assert_eq!(log["config_version"], 5);

    proxy.stop().await;
}

#[tokio::test]
async fn rejected_config_at_startup_gates_listener_until_valid_update_arrives() {
    let Some(harness) = NatsHarness::start().await else {
        return;
    };
    async fn ok() -> &'static str {
        "ok"
    }
    let upstream = spawn_upstream(axum::Router::new().fallback(ok)).await;
    harness.create_config_consumer().await;
    let mut invalid = xff_config(&upstream_url(upstream));
    invalid["routes"][0]["upstream"]["url"] = json!("ftp://example.com");
    harness.publish_config(&envelope(1, invalid)).await;

    let mut acks = harness.subscribe(&harness.org_subject("config.ack")).await;
    let mut logs = harness.subscribe(&harness.org_subject("logs")).await;
    let addr = reserve_addr().await;
    let mut proxy = spawn_proxy(settings(&harness.org_id, &harness.url, addr, &[])).await;

    let ack = next_ack(&mut acks, 1, "rejected", WAIT).await;
    assert_eq!(ack["status"], "rejected");
    assert!(
        ack["errors"]
            .as_array()
            .unwrap()
            .iter()
            .any(|error| error["path"] == "/routes/0/upstream/url")
    );
    assert!(
        listener_refuses(proxy.addr).await,
        "listener must stay closed while startup config is rejected"
    );
    assert!(!proxy.is_finished());

    harness
        .publish_config(&envelope(2, xff_config(&upstream_url(upstream))))
        .await;
    let ack = next_ack(&mut acks, 2, "applied", WAIT).await;
    assert_eq!(ack, json!({ "version": 2, "status": "applied" }));
    proxy.wait_listening().await;

    let (status, body) = get_as(proxy.addr, "203.0.113.15", "/after-valid").await;
    assert_eq!((status, body.as_str()), (200, "ok"));
    let log: Value = next_json(&mut logs, WAIT, "applied startup recovery log").await;
    assert_eq!(log["path"], "/after-valid");
    assert_eq!(log["config_version"], 2);

    proxy.stop().await;
}

#[tokio::test]
async fn latest_retained_config_is_applied_and_burst_reaches_highest_version() {
    let Some(harness) = NatsHarness::start().await else {
        return;
    };
    async fn ok() -> &'static str {
        "ok"
    }
    let upstream = spawn_upstream(axum::Router::new().fallback(ok)).await;
    harness.create_config_consumer().await;
    let config = xff_config(&upstream_url(upstream));
    for version in 1..=5 {
        harness
            .publish_config(&envelope(version, config.clone()))
            .await;
    }

    let mut acks = harness.subscribe(&harness.org_subject("config.ack")).await;
    let mut logs = harness.subscribe(&harness.org_subject("logs")).await;
    let addr = reserve_addr().await;
    let proxy = start_proxy(settings(&harness.org_id, &harness.url, addr, &[])).await;

    let ack = next_ack(&mut acks, 5, "applied", WAIT).await;
    assert_eq!(ack, json!({ "version": 5, "status": "applied" }));
    let (status, body) = get_as(proxy.addr, "203.0.113.20", "/latest").await;
    assert_eq!((status, body.as_str()), (200, "ok"));
    let log: Value = next_json(&mut logs, WAIT, "latest config log").await;
    assert_eq!(log["path"], "/latest");
    assert_eq!(log["config_version"], 5);

    for version in 6..=10 {
        harness
            .publish_config(&envelope(6 + (version - 6), config.clone()))
            .await;
    }
    let ack = next_ack(&mut acks, 10, "applied", WAIT).await;
    assert_eq!(ack, json!({ "version": 10, "status": "applied" }));
    let (status, body) = get_as(proxy.addr, "203.0.113.21", "/burst").await;
    assert_eq!((status, body.as_str()), (200, "ok"));
    let log: Value = next_json(&mut logs, WAIT, "burst config log").await;
    assert_eq!(log["path"], "/burst");
    assert_eq!(log["config_version"], 10);

    proxy.stop().await;
}

#[tokio::test]
async fn bans_kv_loads_startup_bans_applies_live_put_delete_and_ignores_malformed() {
    let Some(harness) = NatsHarness::start().await else {
        return;
    };
    async fn ok() -> &'static str {
        "ok"
    }
    let upstream = spawn_upstream(axum::Router::new().fallback(ok)).await;
    harness.provision(xff_config(&upstream_url(upstream))).await;
    let org = harness.org_id.clone();
    harness
        .put_ban(
            &format!("{org}.198.51.100.23"),
            Bytes::from(manual_ban_json("198.51.100.23")),
        )
        .await;
    harness
        .put_ban(
            &format!("{org}.2001_db8__1"),
            Bytes::from(manual_ban_json("2001:db8::1")),
        )
        .await;
    harness
        .put_ban(
            &format!("{org}.203.0.113.200"),
            Bytes::from(ban_json(
                "203.0.113.200",
                Some(OffsetDateTime::now_utc() - time::Duration::hours(1)),
            )),
        )
        .await;

    let addr = reserve_addr().await;
    let proxy = start_proxy(settings(&harness.org_id, &harness.url, addr, &[])).await;

    assert_eq!(
        get_as(proxy.addr, "198.51.100.23", "/banned-v4").await.0,
        403
    );
    assert_eq!(get_as(proxy.addr, "2001:db8::1", "/banned-v6").await.0, 403);
    assert_eq!(get_as(proxy.addr, "203.0.113.200", "/expired").await.0, 200);

    harness
        .put_ban(
            &format!("{org}.203.0.113.9"),
            Bytes::from(manual_ban_json("203.0.113.9")),
        )
        .await;
    wait_for_status(
        proxy.addr,
        "203.0.113.9",
        "/live-put",
        403,
        "live KV ban put",
    )
    .await;

    harness.delete_ban(&format!("{org}.203.0.113.9")).await;
    wait_for_status(
        proxy.addr,
        "203.0.113.9",
        "/live-delete",
        200,
        "live KV ban delete",
    )
    .await;

    harness
        .put_ban(
            &format!("{org}.203.0.113.10"),
            Bytes::from_static(b"{not json"),
        )
        .await;
    harness
        .put_ban(
            &format!("{org}.203.0.113.11"),
            Bytes::from(manual_ban_json("203.0.113.11")),
        )
        .await;
    wait_for_status(
        proxy.addr,
        "203.0.113.11",
        "/fence",
        403,
        "valid KV ban after malformed record",
    )
    .await;
    assert_eq!(
        get_as(proxy.addr, "203.0.113.10", "/malformed").await.0,
        200
    );

    proxy.stop().await;
}

#[tokio::test]
async fn missing_bans_bucket_gates_listener_and_recovers_when_created() {
    let Some(harness) = NatsHarness::start().await else {
        return;
    };
    async fn ok() -> &'static str {
        "ok"
    }
    let upstream = spawn_upstream(axum::Router::new().fallback(ok)).await;
    harness.provision(xff_config(&upstream_url(upstream))).await;
    let mut acks = harness.subscribe(&harness.org_subject("config.ack")).await;

    delete_bans_bucket(&harness.jetstream).await;
    clear_captured_logs();
    let addr = reserve_addr().await;
    let mut proxy = spawn_proxy(settings(&harness.org_id, &harness.url, addr, &[])).await;

    let _ = next_ack(&mut acks, 1, "applied", WAIT).await;
    wait_for_log("failed to open BANS bucket", WAIT).await;
    assert!(
        listener_refuses(proxy.addr).await,
        "listener must stay closed while BANS bucket cannot be loaded"
    );
    assert!(!proxy.is_finished());

    create_bans_bucket(&harness.jetstream).await;
    proxy.wait_listening().await;
    let (status, body) = get_as(proxy.addr, "203.0.113.30", "/ready").await;
    assert_eq!((status, body.as_str()), (200, "ok"));
    proxy.stop().await;
}

#[tokio::test]
async fn auto_ban_enforces_locally_and_publishes_contract_event_and_logs() {
    let Some(harness) = NatsHarness::start().await else {
        return;
    };
    async fn ok() -> &'static str {
        "ok"
    }
    let upstream = spawn_upstream(axum::Router::new().fallback(ok)).await;
    harness
        .provision(auto_ban_config(&upstream_url(upstream)))
        .await;
    let mut logs = harness.subscribe(&harness.org_subject("logs")).await;
    let mut events = harness.subscribe(&harness.org_subject("events.ban")).await;
    let addr = reserve_addr().await;
    let proxy = start_proxy(settings(&harness.org_id, &harness.url, addr, &[])).await;
    let ip = "203.0.113.50";

    let (status, body) = get_as(proxy.addr, ip, "/one").await;
    assert_eq!((status, body.as_str()), (200, "ok"));
    let log: Value = next_json(&mut logs, WAIT, "allowed log").await;
    assert_eq!(log["path"], "/one");
    assert_eq!(log["status"], 200);
    assert_eq!(log["action"], "allowed");
    assert_eq!(log["rule"], "");
    assert_eq!(log["config_version"], 1);

    let response = http_client()
        .get(format!("http://{}/two", proxy.addr))
        .header("x-forwarded-for", ip)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 429);
    assert!(response.headers().contains_key("retry-after"));
    let _ = response.text().await;
    let log: Value = next_json(&mut logs, WAIT, "rate limited log").await;
    assert_eq!(log["path"], "/two");
    assert_eq!(log["status"], 429);
    assert_eq!(log["action"], "rate_limited");
    assert_eq!(log["rule"], "rate_limit_exceeded");

    let message = next_message(&mut events, WAIT, "auto-ban event").await;
    assert!(message.payload.len() <= 1024);
    let event: Value = serde_json::from_slice(&message.payload).unwrap();
    assert_eq!(event["ip"], ip);
    assert_eq!(event["source"], "auto");
    assert_eq!(event["rule"], "rate_limit_exceeded");
    assert_eq!(event["reason"], "1 rate_limit_exceeded violations in 60s");
    assert!(event["created_by"].is_null());
    assert!(event["created_at"].is_string());
    assert!(event["expires_at"].is_string());

    let (status, _) = get_as(proxy.addr, ip, "/three").await;
    assert_eq!(status, 403);
    let log: Value = next_json(&mut logs, WAIT, "blocked ban log").await;
    assert_eq!(log["path"], "/three");
    assert_eq!(log["status"], 403);
    assert_eq!(log["action"], "blocked");
    assert_eq!(log["rule"], "ban");

    proxy.stop().await;
}

#[tokio::test]
async fn reconnect_resyncs_config_and_bans_flushes_bounded_logs_and_resumes_heartbeat() {
    let Some(harness) = NatsHarness::start().await else {
        return;
    };
    async fn one() -> &'static str {
        "one"
    }
    async fn two() -> &'static str {
        "two"
    }
    async fn three() -> &'static str {
        "three"
    }
    let upstream1 = spawn_upstream(axum::Router::new().fallback(one)).await;
    let upstream2 = spawn_upstream(axum::Router::new().fallback(two)).await;
    let upstream3 = spawn_upstream(axum::Router::new().fallback(three)).await;
    harness
        .provision(xff_config(&upstream_url(upstream1)))
        .await;
    let org = harness.org_id.clone();
    harness
        .put_ban(
            &format!("{org}.198.51.100.23"),
            Bytes::from(manual_ban_json("198.51.100.23")),
        )
        .await;

    let mut acks = harness.subscribe(&harness.org_subject("config.ack")).await;
    let mut heartbeats = harness.subscribe(&harness.org_subject("heartbeat")).await;
    let mut logs = harness.subscribe(&harness.org_subject("logs")).await;
    let mut events = harness.subscribe(&harness.org_subject("events.ban")).await;

    let relay_addr = reserve_addr().await;
    let relay = TcpRelay::start(relay_addr, nats_target(&harness.url))
        .await
        .expect("start TCP relay");
    let proxy_addr = reserve_addr().await;
    let proxy = start_proxy(settings(
        &harness.org_id,
        &relay.url(),
        proxy_addr,
        &[
            ("PROXYMA_HEARTBEAT_INTERVAL", "1s"),
            ("PROXYMA_LOG_BUFFER", "1"),
        ],
    ))
    .await;
    let _ = next_ack(&mut acks, 1, "applied", WAIT).await;

    // Consume all logs produced before the outage so the post-reconnect log
    // count only reflects buffered outage requests.
    let (status, body) = get_as(proxy.addr, "203.0.113.1", "/v1").await;
    assert_eq!((status, body.as_str()), (200, "one"));
    let log: Value = next_json(&mut logs, WAIT, "v1 log").await;
    assert_eq!(log["path"], "/v1");
    assert_eq!(log["config_version"], 1);

    let (status, _) = get_as(proxy.addr, "198.51.100.23", "/banned-before").await;
    assert_eq!(status, 403);
    let log: Value = next_json(&mut logs, WAIT, "banned log").await;
    assert_eq!(log["path"], "/banned-before");
    assert_eq!(log["action"], "blocked");

    harness
        .publish_config(&envelope(2, auto_ban_config(&upstream_url(upstream2))))
        .await;
    let _ = next_ack(&mut acks, 2, "applied", WAIT).await;

    let (status, body) = get_as(proxy.addr, "203.0.113.2", "/v2").await;
    assert_eq!((status, body.as_str()), (200, "two"));
    let log: Value = next_json(&mut logs, WAIT, "v2 log").await;
    assert_eq!(log["path"], "/v2");
    assert_eq!(log["config_version"], 2);

    let auto_ip = "203.0.113.50";
    let (status, body) = get_as(proxy.addr, auto_ip, "/auto1").await;
    assert_eq!((status, body.as_str()), (200, "two"));
    let log: Value = next_json(&mut logs, WAIT, "auto allowed log").await;
    assert_eq!(log["path"], "/auto1");

    let (status, _) = get_as(proxy.addr, auto_ip, "/auto2").await;
    assert_eq!(status, 429);
    let log: Value = next_json(&mut logs, WAIT, "auto rate-limited log").await;
    assert_eq!(log["path"], "/auto2");
    assert_eq!(log["action"], "rate_limited");

    let event: Value = next_json(&mut events, WAIT, "auto-ban event").await;
    assert_eq!(event["ip"], auto_ip);

    let (status, _) = get_as(proxy.addr, auto_ip, "/auto3").await;
    assert_eq!(status, 403);
    let log: Value = next_json(&mut logs, WAIT, "auto blocked log").await;
    assert_eq!(log["path"], "/auto3");
    assert_eq!(log["action"], "blocked");

    // Sever the proxy's NATS connection. Serving continues using the current
    // config and bans, and logs buffer up to the bound.
    relay.stop().await;

    for index in 0..BUFFERED_REQUESTS {
        let ip = format!("203.0.113.{}", 101 + index);
        let path = format!("/buffered-{index}");
        let (status, body) = get_as(proxy.addr, &ip, &path).await;
        assert_eq!((status, body.as_str()), (200, "two"));
    }
    let (status, _) = get_as(proxy.addr, "198.51.100.23", "/blocked-stream").await;
    assert_eq!(status, 403, "bans stay enforced during a NATS outage");
    let (status, _) = get_as(proxy.addr, auto_ip, "/local-ban-stream").await;
    assert_eq!(status, 403, "local auto-ban stays enforced during outage");

    // Backend state changes while the proxy cannot hear NATS.
    harness
        .publish_config(&envelope(3, xff_config(&upstream_url(upstream3))))
        .await;
    harness
        .put_ban(
            &format!("{org}.203.0.113.77"),
            Bytes::from(manual_ban_json("203.0.113.77")),
        )
        .await;
    harness.delete_ban(&format!("{org}.198.51.100.23")).await;

    let _relay = TcpRelay::start(relay_addr, nats_target(&harness.url))
        .await
        .expect("restart TCP relay");

    let ack = next_ack(&mut acks, 3, "applied", WAIT).await;
    assert_eq!(ack, json!({ "version": 3, "status": "applied" }));
    let _ = next_heartbeat_with_version(&mut heartbeats, 3).await;

    wait_for_status(
        proxy.addr,
        "203.0.113.77",
        "/resynced-ban",
        403,
        "new KV ban applied on reconnect resync",
    )
    .await;
    wait_for_status(
        proxy.addr,
        "198.51.100.23",
        "/resynced-delete",
        200,
        "KV delete applied on reconnect resync",
    )
    .await;
    assert_eq!(
        get_as(proxy.addr, auto_ip, "/local-ban-survives").await.0,
        403,
        "local auto-ban must survive KV resync"
    );

    let (status, body) = get_as(proxy.addr, "203.0.113.200", "/v3").await;
    assert_eq!((status, body.as_str()), (200, "three"));

    let deadline = tokio::time::Instant::now() + WAIT;
    let mut buffered_paths = Vec::new();
    loop {
        // Keep issuing the fence request. Early attempts can be dropped while
        // the one-slot log buffer is occupied by an outage entry or an
        // in-flight JetStream publish retry. Once the backlog drains, a fence
        // entry will be accepted and observed.
        let (status, body) = get_as(proxy.addr, "203.0.113.201", "/fence").await;
        assert_eq!((status, body.as_str()), (200, "three"));

        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        let log: Value = next_json(&mut logs, remaining, "post-reconnect log").await;
        let path = log["path"].as_str().unwrap_or_default();
        if path.starts_with("/buffered-") {
            buffered_paths.push(path.to_owned());
        }
        if path == "/fence" {
            assert_eq!(log["config_version"], 3);
            assert_eq!(log["status"], 200);
            break;
        }
    }
    assert!(
        !buffered_paths.is_empty(),
        "at least the first buffered log should flush after reconnect"
    );
    assert!(
        buffered_paths.len() <= 2,
        "log buffer bound should drop excess entries, got {buffered_paths:?}"
    );
    assert!(
        buffered_paths.len() < BUFFERED_REQUESTS,
        "all outage requests were logged instead of bounded: {buffered_paths:?}"
    );

    proxy.stop().await;
    drop(_relay);
}

#[tokio::test]
async fn nats_unavailable_at_startup_retries_and_gates_listener() {
    let Some(harness) = NatsHarness::start().await else {
        return;
    };
    async fn ok() -> &'static str {
        "ok"
    }
    let upstream = spawn_upstream(axum::Router::new().fallback(ok)).await;
    harness.provision(xff_config(&upstream_url(upstream))).await;
    let mut acks = harness.subscribe(&harness.org_subject("config.ack")).await;
    let mut logs = harness.subscribe(&harness.org_subject("logs")).await;

    let relay_addr = reserve_addr().await;
    let proxy_addr = reserve_addr().await;
    let relay_url = format!("nats://{relay_addr}");
    let mut proxy = spawn_proxy(settings(&harness.org_id, &relay_url, proxy_addr, &[])).await;

    assert!(
        listener_refuses(proxy.addr).await,
        "listener must not bind while NATS is unreachable"
    );
    assert!(!proxy.is_finished());

    let relay = TcpRelay::start(relay_addr, nats_target(&harness.url))
        .await
        .expect("start relay");
    proxy.wait_listening().await;
    let ack = next_ack(&mut acks, 1, "applied", WAIT).await;
    assert_eq!(ack, json!({ "version": 1, "status": "applied" }));
    let (status, body) = get_as(proxy.addr, "203.0.113.40", "/after-retry").await;
    assert_eq!((status, body.as_str()), (200, "ok"));
    let log: Value = next_json(&mut logs, WAIT, "log after NATS retry").await;
    assert_eq!(log["path"], "/after-retry");
    assert_eq!(log["config_version"], 1);

    proxy.stop().await;
    drop(relay);
}

#[tokio::test]
async fn missing_config_consumer_gates_startup_retries_and_is_not_auto_created() {
    let Some(harness) = NatsHarness::start().await else {
        return;
    };
    async fn ok() -> &'static str {
        "ok"
    }
    let upstream = spawn_upstream(axum::Router::new().fallback(ok)).await;
    harness
        .publish_config(&envelope(1, xff_config(&upstream_url(upstream))))
        .await;
    let mut acks = harness.subscribe(&harness.org_subject("config.ack")).await;

    clear_captured_logs();
    let addr = reserve_addr().await;
    let mut proxy = spawn_proxy(settings(&harness.org_id, &harness.url, addr, &[])).await;

    wait_for_log("failed to bind backend-owned config consumer", WAIT).await;
    assert!(
        listener_refuses(proxy.addr).await,
        "listener must stay closed while the config consumer is missing"
    );
    assert!(!proxy.is_finished());
    assert!(
        !harness.config_consumer_exists().await,
        "proxy must not create the backend-owned config consumer"
    );

    harness.create_config_consumer().await;
    proxy.wait_listening().await;
    let ack = next_ack(&mut acks, 1, "applied", WAIT).await;
    assert_eq!(ack, json!({ "version": 1, "status": "applied" }));
    let (status, body) = get_as(proxy.addr, "203.0.113.41", "/consumer-created").await;
    assert_eq!((status, body.as_str()), (200, "ok"));

    proxy.stop().await;
}

#[derive(Clone)]
struct SlowState {
    started: Arc<tokio::sync::Mutex<Option<oneshot::Sender<()>>>>,
    release: Arc<tokio::sync::Notify>,
}

async fn slow_handler(AxumState(state): AxumState<SlowState>) -> &'static str {
    if let Some(started) = state.started.lock().await.take() {
        let _ = started.send(());
    }
    state.release.notified().await;
    "slow-ok"
}

struct ChildProxy {
    addr: SocketAddr,
    child: Option<std::process::Child>,
}

impl ChildProxy {
    fn spawn(env: HashMap<String, String>, addr: SocketAddr) -> Self {
        let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_proxyma-proxy"));
        command.env_clear();
        for (key, value) in env {
            command.env(key, value);
        }
        command
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        let child = command.spawn().expect("spawn proxyma-proxy binary");
        Self {
            addr,
            child: Some(child),
        }
    }

    fn pid(&self) -> u32 {
        self.child.as_ref().expect("child present").id()
    }

    fn try_wait(&mut self) -> Option<std::process::ExitStatus> {
        self.child
            .as_mut()
            .expect("child present")
            .try_wait()
            .expect("poll child proxy")
    }

    fn send_sigterm(&self) {
        let status = std::process::Command::new("kill")
            .arg("-TERM")
            .arg(self.pid().to_string())
            .status()
            .expect("run kill");
        assert!(status.success(), "kill -TERM failed: {status}");
    }

    async fn wait_listening(&mut self) {
        let addr = self.addr;
        within(WAIT, "child proxy listener", async {
            loop {
                if TcpStream::connect(addr).await.is_ok() {
                    return;
                }
                if let Some(status) = self.try_wait() {
                    panic!("child proxy exited before listening: {status}");
                }
                tokio::task::yield_now().await;
            }
        })
        .await;
    }

    async fn wait_listener_closed(&mut self) {
        let addr = self.addr;
        within(WAIT, "child listener to stop accepting", async {
            loop {
                if listener_refuses(addr).await {
                    return;
                }
                if let Some(status) = self.try_wait() {
                    panic!("child proxy exited before listener closed: {status}");
                }
                tokio::task::yield_now().await;
            }
        })
        .await;
    }

    async fn wait_exit(&mut self) -> std::process::ExitStatus {
        let mut child = self.child.take().expect("child present");
        within(WAIT, "child proxy exit", async {
            loop {
                if let Some(status) = child.try_wait().expect("poll child proxy") {
                    return status;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
    }
}

impl Drop for ChildProxy {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

#[tokio::test]
async fn sigterm_drains_in_flight_request_and_flushes_log_before_exit() {
    let Some(harness) = NatsHarness::start().await else {
        return;
    };
    let (started_tx, started_rx) = oneshot::channel();
    let state = SlowState {
        started: Arc::new(tokio::sync::Mutex::new(Some(started_tx))),
        release: Arc::new(tokio::sync::Notify::new()),
    };
    let upstream = spawn_upstream(
        axum::Router::new()
            .route("/slow", get(slow_handler))
            .with_state(state.clone()),
    )
    .await;
    harness
        .provision(route_config(&upstream_url(upstream)))
        .await;
    let mut logs = harness.subscribe(&harness.org_subject("logs")).await;

    let proxy_addr = reserve_addr().await;
    let env = HashMap::from([
        ("PROXYMA_ORG_ID".to_owned(), harness.org_id.clone()),
        ("PROXYMA_NATS_URL".to_owned(), harness.url.clone()),
        ("PROXYMA_LISTEN_ADDR".to_owned(), proxy_addr.to_string()),
        ("PROXYMA_REWRITE_LOCALHOST".to_owned(), "false".to_owned()),
        ("PROXYMA_HEARTBEAT_INTERVAL".to_owned(), "1s".to_owned()),
        ("PROXYMA_SHUTDOWN_GRACE".to_owned(), "5s".to_owned()),
    ]);
    let mut child = ChildProxy::spawn(env, proxy_addr);
    child.wait_listening().await;

    let client = http_client();
    let request = tokio::spawn(async move {
        let response = client
            .get(format!("http://{proxy_addr}/slow"))
            .send()
            .await
            .expect("slow request sent");
        let status = response.status().as_u16();
        let body = response.text().await.expect("slow body read");
        (status, body)
    });
    within(WAIT, "upstream request started", started_rx)
        .await
        .expect("test release channel open");

    child.send_sigterm();
    child.wait_listener_closed().await;
    state.release.notify_one();

    let (status, body) = within(WAIT, "in-flight request completion", request)
        .await
        .expect("request task join");
    assert_eq!((status, body.as_str()), (200, "slow-ok"));

    let exit = child.wait_exit().await;
    assert!(exit.success(), "child proxy exited unsuccessfully: {exit}");

    let log: Value = next_json(&mut logs, WAIT, "flushed shutdown log").await;
    assert_eq!(log["path"], "/slow");
    assert_eq!(log["status"], 200);
    assert_eq!(log["action"], "allowed");
    assert_eq!(log["config_version"], 1);
}

#[tokio::test]
async fn background_task_failure_shuts_down_running_proxy_cleanly() {
    let upstream = "http://127.0.0.1:3000";
    let file = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(
        file.path(),
        serde_json::to_vec(&envelope(1, route_config(upstream))).unwrap(),
    )
    .unwrap();
    let addr = reserve_addr().await;
    let settings = Settings::from_map(&HashMap::from([
        (
            "PROXYMA_ORG_ID".to_owned(),
            "00000000-0000-0000-0000-000000000001".to_owned(),
        ),
        (
            "PROXYMA_CONFIG_FILE".to_owned(),
            file.path().display().to_string(),
        ),
        ("PROXYMA_LISTEN_ADDR".to_owned(), addr.to_string()),
        ("PROXYMA_REWRITE_LOCALHOST".to_owned(), "false".to_owned()),
    ]))
    .unwrap();

    let (fail_tx, fail_rx) = oneshot::channel::<()>();
    let shutdown = CancellationToken::new();
    let task_shutdown = shutdown.clone();
    let mut task = tokio::spawn(run_with_shutdown_and_task(
        settings,
        task_shutdown,
        async move {
            let _ = fail_rx.await;
            Ok(())
        },
    ));
    wait_for_listener(addr, &mut task).await;

    fail_tx.send(()).expect("inject task failure");
    let result = within(WAIT, "supervised failure shutdown", task)
        .await
        .unwrap_or_else(|error| panic!("proxy task join failed: {error}"));
    match result {
        Err(Error::Background(message)) => {
            assert!(
                message.contains("injected test task"),
                "unexpected background error: {message}"
            );
        }
        other => panic!("expected supervised Background error, got {other:?}"),
    }
    assert!(
        listener_refuses(addr).await,
        "listener must stop accepting after background task failure"
    );
}
