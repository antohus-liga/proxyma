#![allow(dead_code)]

pub mod nats;

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use proxyma_proxy::bans::BanRecord;
use proxyma_proxy::config::compile::{RuntimeConfig, compile};
use proxyma_proxy::config::model::ConfigEnvelope;
use proxyma_proxy::config::validate::validate_envelope_value;
use proxyma_proxy::http::client::UpstreamClient;
use proxyma_proxy::http::server::Server;
use proxyma_proxy::log_entry::LogEntry;
use proxyma_proxy::settings::Settings;
use proxyma_proxy::state::{SharedState, SharedStateOptions};
use proxyma_proxy::upstream_policy::UpstreamPolicy;
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

/// Running proxy instance for an integration test.
pub struct TestProxy {
    pub addr: SocketAddr,
    pub state: Arc<SharedState>,
    pub policy: Arc<UpstreamPolicy>,
    pub settings: Arc<Settings>,
    pub logs: mpsc::Receiver<LogEntry>,
    pub events: mpsc::Receiver<BanRecord>,
    shutdown: CancellationToken,
    task: Option<tokio::task::JoinHandle<std::io::Result<()>>>,
}

impl TestProxy {
    pub async fn start(version: u64, config: Value) -> Self {
        Self::start_with(version, config, &[]).await
    }

    pub async fn start_with(version: u64, config: Value, overrides: &[(&str, &str)]) -> Self {
        let mut values: HashMap<String, String> = HashMap::from([
            (
                "PROXYMA_ORG_ID".to_owned(),
                "00000000-0000-0000-0000-000000000000".to_owned(),
            ),
            (
                "PROXYMA_CONFIG_FILE".to_owned(),
                "/tmp/proxyma-unused-config.json".to_owned(),
            ),
            ("PROXYMA_LISTEN_ADDR".to_owned(), "127.0.0.1:0".to_owned()),
            ("PROXYMA_REWRITE_LOCALHOST".to_owned(), "false".to_owned()),
        ]);
        for (key, value) in overrides {
            values.insert((*key).to_owned(), (*value).to_owned());
        }
        let settings = Arc::new(Settings::from_map(&values).expect("test settings are valid"));
        let policy = Arc::new(
            UpstreamPolicy::from_settings(&settings).expect("test upstream policy is valid"),
        );

        let runtime = compile_envelope(version, config, &policy);
        let http_client = UpstreamClient::new(
            Arc::clone(&policy),
            settings.header_read_timeout,
            settings.client_idle_timeout,
        )
        .expect("test upstream client builds");

        let (log_tx, log_rx) = mpsc::channel(settings.log_buffer.max(4096));
        let (event_tx, event_rx) = mpsc::channel(settings.log_buffer.clamp(1, 1024));
        let state = Arc::new(SharedState::new(
            runtime,
            SharedStateOptions {
                org_id: settings.org_id.clone(),
                rate_limit_capacity: settings.rate_limit_capacity,
                ban_cap: settings.ban_cap,
                http_client,
                log_tx,
                event_tx,
            },
        ));

        let server = Server::bind(Arc::clone(&settings), Arc::clone(&state))
            .await
            .expect("test server binds");
        let addr = server.local_addr().expect("test listener has an address");
        let shutdown = CancellationToken::new();
        let task_shutdown = shutdown.clone();
        let task = tokio::spawn(async move { server.run(task_shutdown).await });

        Self {
            addr,
            state,
            policy,
            settings,
            logs: log_rx,
            events: event_rx,
            shutdown,
            task: Some(task),
        }
    }

    pub async fn shutdown(mut self) {
        self.shutdown.cancel();
        if let Some(task) = self.task.take() {
            match tokio::time::timeout(Duration::from_secs(5), task).await {
                Ok(Ok(Ok(()))) => {}
                Ok(Ok(Err(error))) => panic!("proxy server failed: {error}"),
                Ok(Err(error)) => panic!("proxy server task failed: {error}"),
                Err(_) => panic!("proxy server did not shut down in time"),
            }
        }
    }

    pub async fn next_log(&mut self) -> LogEntry {
        tokio::time::timeout(Duration::from_secs(2), self.logs.recv())
            .await
            .expect("timed out waiting for a request log")
            .expect("log channel closed")
    }

    pub async fn next_event(&mut self) -> BanRecord {
        tokio::time::timeout(Duration::from_secs(2), self.events.recv())
            .await
            .expect("timed out waiting for a ban event")
            .expect("event channel closed")
    }
}

impl Drop for TestProxy {
    fn drop(&mut self) {
        self.shutdown.cancel();
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

pub fn compile_envelope(version: u64, config: Value, policy: &UpstreamPolicy) -> RuntimeConfig {
    let envelope = serde_json::json!({
        "version": version,
        "schema_version": 1,
        "config": config,
    });
    let ConfigEnvelope {
        version, config, ..
    } = validate_envelope_value(&envelope, policy).expect("test config validates");
    compile(version, &config, policy).expect("test config compiles")
}

pub fn envelope(version: u64, config: Value) -> Value {
    serde_json::json!({
        "version": version,
        "schema_version": 1,
        "config": config,
    })
}

pub async fn spawn_upstream(router: Router) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("mock upstream binds");
    let addr = listener.local_addr().expect("mock upstream has an address");
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    addr
}

pub fn upstream_url(addr: SocketAddr) -> String {
    format!("http://{addr}")
}

pub fn http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .build()
        .expect("test HTTP client builds")
}

pub async fn raw_request(addr: SocketAddr, request: &[u8]) -> Vec<u8> {
    let mut stream = TcpStream::connect(addr).await.expect("connect to proxy");
    stream.write_all(request).await.expect("write raw request");
    let mut response = Vec::new();
    let read =
        tokio::time::timeout(Duration::from_secs(5), stream.read_to_end(&mut response)).await;
    match read {
        Ok(Ok(_)) => {}
        Ok(Err(error)) if error.kind() == std::io::ErrorKind::ConnectionReset => {}
        Ok(Err(error)) => panic!("read raw response: {error}"),
        Err(_) => panic!("timed out reading raw response"),
    }
    response
}

pub fn raw_status(response: &[u8]) -> u16 {
    let text = String::from_utf8_lossy(response);
    let status = text
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .expect("response has a status line");
    status.parse().expect("status code is numeric")
}

pub fn raw_header(response: &[u8], name: &str) -> Option<String> {
    let text = String::from_utf8_lossy(response);
    let head = text.split("\r\n\r\n").next().unwrap_or("");
    head.lines().skip(1).find_map(|line| {
        let (key, value) = line.split_once(':')?;
        key.eq_ignore_ascii_case(name)
            .then(|| value.trim().to_owned())
    })
}

pub fn raw_body(response: &[u8]) -> String {
    let separator = b"\r\n\r\n";
    match response
        .windows(separator.len())
        .position(|window| window == separator)
    {
        Some(index) => String::from_utf8_lossy(&response[index + separator.len()..]).into_owned(),
        None => String::new(),
    }
}
