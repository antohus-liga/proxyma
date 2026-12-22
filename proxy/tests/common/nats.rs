//! Shared NATS integration-test fixture.
//!
//! Supports an external NATS server (`PROXYMA_TEST_NATS_URL`) and
//! Testcontainers (`PROXYMA_TEST_NATS=container`). The fixture provisions the
//! control-plane streams, durable config consumer and `BANS` KV bucket exactly
//! as the backend contract describes. Tests in one binary are serialized so
//! they can safely share the `BANS` bucket and stream names.

use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use async_nats::jetstream::Context;
use async_nats::jetstream::consumer::{AckPolicy, DeliverPolicy, ReplayPolicy, pull};
use async_nats::jetstream::stream;
use bytes::Bytes;
use testcontainers::runners::AsyncRunner;
use testcontainers::{ContainerAsync, ImageExt};
use testcontainers_modules::nats::{Nats, NatsServerCmd};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::OwnedMutexGuard;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

const CONFIG_STREAM: &str = "CONFIG";
const ACKS_STREAM: &str = "ACKS";
const LOGS_STREAM: &str = "LOGS";
const EVENTS_STREAM: &str = "EVENTS";
const BANS_BUCKET: &str = "BANS";

static TEST_LOCK: OnceLock<Arc<tokio::sync::Mutex<()>>> = OnceLock::new();
static ORG_COUNTER: AtomicU64 = AtomicU64::new(1);
static CAPTURED_LOGS: Mutex<String> = Mutex::new(String::new());
static LOG_INIT: OnceLock<()> = OnceLock::new();

struct CaptureWriter;

impl std::io::Write for CaptureWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if let Ok(mut logs) = CAPTURED_LOGS.lock()
            && logs.len() < 1_048_576
        {
            logs.push_str(&String::from_utf8_lossy(buf));
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for CaptureWriter {
    type Writer = CaptureWriter;

    fn make_writer(&'a self) -> Self::Writer {
        CaptureWriter
    }
}

/// Installs the shared test tracing subscriber that also captures log lines
/// for deterministic startup/failure assertions.
pub fn init_test_logging() {
    LOG_INIT.get_or_init(|| {
        let filter = tracing_subscriber::EnvFilter::try_from_default_env()
            .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
        let _ = tracing_subscriber::fmt()
            .with_env_filter(filter)
            .with_writer(CaptureWriter)
            .try_init();
    });
}

/// Clears captured tracing output before one scenario.
pub fn clear_captured_logs() {
    if let Ok(mut logs) = CAPTURED_LOGS.lock() {
        logs.clear();
    }
}

/// Returns a snapshot of captured tracing output.
pub fn captured_logs() -> String {
    CAPTURED_LOGS
        .lock()
        .map(|logs| logs.clone())
        .unwrap_or_default()
}

/// Waits until captured tracing output contains `needle`.
pub async fn wait_for_log(needle: &str, timeout: Duration) {
    within(timeout, &format!("log containing {needle:?}"), async {
        loop {
            if captured_logs().contains(needle) {
                return;
            }
            tokio::task::yield_now().await;
        }
    })
    .await;
}

/// Shared control-plane provisioning and client handles for one test.
pub struct NatsHarness {
    /// NATS URL available to both the fixture client and the proxy.
    pub url: String,
    /// Unique organisation UUID for this test.
    pub org_id: String,
    /// Direct client used by the test to inspect and drive the backend side.
    pub client: async_nats::Client,
    /// JetStream context for the direct client.
    pub jetstream: Context,
    _container: Option<ContainerAsync<Nats>>,
    _guard: OwnedMutexGuard<()>,
}

impl NatsHarness {
    /// Starts or connects to NATS, or returns `None` when NATS tests are not
    /// configured and are not required.
    pub async fn start() -> Option<Self> {
        let lock = TEST_LOCK
            .get_or_init(|| Arc::new(tokio::sync::Mutex::new(())))
            .clone();
        let guard = lock.lock_owned().await;

        let require = std::env::var("PROXYMA_REQUIRE_NATS")
            .map(|value| value == "1")
            .unwrap_or(false);
        let external_url = std::env::var("PROXYMA_TEST_NATS_URL")
            .ok()
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty());
        let use_container = std::env::var("PROXYMA_TEST_NATS")
            .map(|value| value.trim().eq_ignore_ascii_case("container"))
            .unwrap_or(false);

        let (url, container) = match (external_url, use_container) {
            (Some(url), _) => (url, None),
            (None, true) => {
                let command = NatsServerCmd::default().with_jetstream();
                let container = Nats::default()
                    .with_cmd(&command)
                    .start()
                    .await
                    .expect("start NATS Testcontainer");
                let host = container.get_host().await.expect("NATS container host");
                let port = container
                    .get_host_port_ipv4(4222)
                    .await
                    .expect("NATS container port");
                (format!("nats://{host}:{port}"), Some(container))
            }
            (None, false) => {
                if require {
                    panic!(
                        "PROXYMA_REQUIRE_NATS=1 but neither PROXYMA_TEST_NATS_URL nor \
                         PROXYMA_TEST_NATS=container is set"
                    );
                }
                eprintln!(
                    "warning: skipping NATS integration test; set PROXYMA_TEST_NATS_URL or \
                     PROXYMA_TEST_NATS=container (or PROXYMA_REQUIRE_NATS=1 to require it)"
                );
                return None;
            }
        };

        let options = async_nats::ConnectOptions::new()
            .connection_timeout(Duration::from_secs(5))
            .request_timeout(Some(Duration::from_secs(5)));
        let client = tokio::time::timeout(Duration::from_secs(10), options.connect(url.as_str()))
            .await
            .unwrap_or_else(|_| panic!("timed out connecting test client to {url}"))
            .unwrap_or_else(|error| panic!("failed to connect test client to {url}: {error}"));
        let jetstream = async_nats::jetstream::new(client.clone());

        ensure_streams(&jetstream)
            .await
            .unwrap_or_else(|error| panic!("failed to provision NATS streams: {error}"));
        ensure_bans_bucket(&jetstream)
            .await
            .unwrap_or_else(|error| panic!("failed to provision BANS bucket: {error}"));

        let org_id = unique_org_id();
        Some(Self {
            url,
            org_id,
            client,
            jetstream,
            _container: container,
            _guard: guard,
        })
    }

    /// Subject prefix for this test's organisation.
    pub fn org_subject(&self, suffix: &str) -> String {
        format!("org.{}.{}", self.org_id, suffix)
    }

    /// Name of the backend-owned durable config consumer.
    pub fn config_consumer(&self) -> String {
        format!("config_{}", self.org_id)
    }

    /// Creates the contract durable consumer for this test's org.
    pub async fn create_config_consumer(
        &self,
    ) -> async_nats::jetstream::consumer::Consumer<pull::Config> {
        let stream = self
            .jetstream
            .get_stream(CONFIG_STREAM)
            .await
            .expect("CONFIG stream exists");
        stream
            .create_consumer(pull::Config {
                durable_name: Some(self.config_consumer()),
                filter_subject: self.org_subject("config"),
                deliver_policy: DeliverPolicy::LastPerSubject,
                ack_policy: AckPolicy::Explicit,
                ack_wait: Duration::from_secs(30),
                max_ack_pending: 1,
                max_deliver: 10,
                replay_policy: ReplayPolicy::Instant,
                ..Default::default()
            })
            .await
            .expect("backend config consumer is created")
    }

    /// Creates the contract durable consumer and publishes version 1 of a
    /// config document wrapped in the delivery envelope.
    pub async fn provision(&self, config: serde_json::Value) {
        self.create_config_consumer().await;
        self.publish_config(&envelope(1, config)).await;
    }

    /// Publishes a config envelope directly to this org's config subject and
    /// returns the JetStream stream sequence of the stored message.
    pub async fn publish_config(&self, envelope: &serde_json::Value) -> u64 {
        let payload = serde_json::to_vec(envelope).expect("config envelope serializes");
        self.publish_config_bytes(Bytes::from(payload)).await
    }

    /// Publishes raw config payload bytes to this org's config subject and
    /// returns the JetStream stream sequence of the stored message.
    pub async fn publish_config_bytes(&self, payload: Bytes) -> u64 {
        let ack = self
            .jetstream
            .publish(self.org_subject("config"), payload)
            .await
            .expect("publish config");
        let ack = ack.await.expect("config stored");
        ack.sequence
    }

    /// Returns whether the backend-owned config consumer currently exists.
    pub async fn config_consumer_exists(&self) -> bool {
        let stream = self
            .jetstream
            .get_stream(CONFIG_STREAM)
            .await
            .expect("CONFIG stream exists");
        stream
            .get_consumer::<pull::Config>(&self.config_consumer())
            .await
            .is_ok()
    }

    /// Waits until the durable config consumer has JetStream-acknowledged at
    /// least `stream_sequence`.
    pub async fn wait_consumer_acked(&self, stream_sequence: u64) {
        let stream = self
            .jetstream
            .get_stream(CONFIG_STREAM)
            .await
            .expect("CONFIG stream exists");
        let consumer = stream
            .get_consumer::<pull::Config>(&self.config_consumer())
            .await
            .expect("config consumer exists");
        within(
            Duration::from_secs(10),
            "config consumer ack floor",
            async {
                loop {
                    let info = consumer.get_info().await.expect("consumer info");
                    if info.ack_floor.stream_sequence >= stream_sequence {
                        return;
                    }
                    tokio::task::yield_now().await;
                }
            },
        )
        .await;
    }

    /// Opens the shared `BANS` KV bucket.
    pub async fn bans(&self) -> async_nats::jetstream::kv::Store {
        self.jetstream
            .get_key_value(BANS_BUCKET)
            .await
            .expect("BANS bucket exists")
    }

    /// Puts a value under an org-scoped KV key.
    pub async fn put_ban(&self, key: &str, value: Bytes) {
        self.bans()
            .await
            .put(key, value)
            .await
            .expect("ban put stored");
    }

    /// Deletes an org-scoped KV key.
    pub async fn delete_ban(&self, key: &str) {
        self.bans()
            .await
            .delete(key)
            .await
            .expect("ban delete stored");
    }

    /// Subscribes to a core NATS subject and flushes the subscription.
    pub async fn subscribe(&self, subject: &str) -> async_nats::Subscriber {
        let subscriber = self
            .client
            .subscribe(subject.to_owned())
            .await
            .unwrap_or_else(|error| panic!("failed to subscribe to {subject}: {error}"));
        self.client
            .flush()
            .await
            .unwrap_or_else(|error| panic!("failed to flush subscription: {error}"));
        subscriber
    }
}

/// Reads the next JSON payload from a NATS subscriber before `timeout`.
pub async fn next_json<T: serde::de::DeserializeOwned>(
    subscriber: &mut async_nats::Subscriber,
    timeout: Duration,
    label: &str,
) -> T {
    let message = tokio::time::timeout(timeout, futures_util::StreamExt::next(subscriber))
        .await
        .unwrap_or_else(|_| panic!("timed out waiting for {label}"))
        .unwrap_or_else(|| panic!("subscription closed while waiting for {label}"));
    serde_json::from_slice(&message.payload).unwrap_or_else(|error| {
        panic!(
            "invalid {label} JSON {:?}: {error}",
            String::from_utf8_lossy(&message.payload)
        )
    })
}

/// Reads the next raw payload from a NATS subscriber before `timeout`.
pub async fn next_message(
    subscriber: &mut async_nats::Subscriber,
    timeout: Duration,
    label: &str,
) -> async_nats::Message {
    tokio::time::timeout(timeout, futures_util::StreamExt::next(subscriber))
        .await
        .unwrap_or_else(|_| panic!("timed out waiting for {label}"))
        .unwrap_or_else(|| panic!("subscription closed while waiting for {label}"))
}

/// Waits for an acknowledgement matching `version` and `status`, skipping
/// unrelated acknowledgements.
pub async fn next_ack(
    subscriber: &mut async_nats::Subscriber,
    version: u64,
    status: &str,
    timeout: Duration,
) -> serde_json::Value {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        let ack = next_json::<serde_json::Value>(subscriber, remaining, "config ack").await;
        if ack["version"] == version && ack["status"] == status {
            return ack;
        }
    }
}

/// Waits until `future` completes or panics with `label` after `timeout`.
pub async fn within<F: std::future::Future>(
    timeout: Duration,
    label: &str,
    future: F,
) -> F::Output {
    tokio::time::timeout(timeout, future)
        .await
        .unwrap_or_else(|_| panic!("timed out waiting for {label}"))
}

/// Waits until the listener at `addr` accepts TCP connections, failing if the
/// proxy task exits first.
pub async fn wait_for_listener(
    addr: SocketAddr,
    task: &mut JoinHandle<proxyma_proxy::error::Result<()>>,
) {
    within(Duration::from_secs(10), "proxy listener", async {
        loop {
            if TcpStream::connect(addr).await.is_ok() {
                return;
            }
            if task.is_finished() {
                let result = (&mut *task).await;
                panic!("proxy exited before binding listener: {result:?}");
            }
            tokio::task::yield_now().await;
        }
    })
    .await;
}

/// Returns whether the listener at `addr` refuses a TCP connection right now.
pub async fn listener_refuses(addr: SocketAddr) -> bool {
    TcpStream::connect(addr).await.is_err()
}

/// Removes the `BANS` bucket. The next harness start recreates it; tests that
/// use this must recreate it themselves before finishing when needed.
pub async fn delete_bans_bucket(jetstream: &Context) {
    match jetstream.delete_key_value(BANS_BUCKET).await {
        Ok(_) => {}
        Err(error) => panic!("failed to delete BANS bucket: {error}"),
    }
}

/// Recreates the `BANS` bucket.
pub async fn create_bans_bucket(jetstream: &Context) {
    match jetstream.get_key_value(BANS_BUCKET).await {
        Ok(_) => {}
        Err(_) => {
            let config = async_nats::jetstream::kv::Config {
                bucket: BANS_BUCKET.to_owned(),
                history: 10,
                max_value_size: 2048,
                ..Default::default()
            };
            jetstream
                .create_key_value(config)
                .await
                .expect("BANS bucket is created");
        }
    }
}

async fn ensure_streams(jetstream: &Context) -> Result<(), String> {
    ensure_stream(
        jetstream,
        CONFIG_STREAM,
        vec!["org.*.config".to_owned()],
        |config| {
            config.max_messages_per_subject = 1;
            config.allow_direct = true;
        },
    )
    .await?;
    ensure_stream(
        jetstream,
        ACKS_STREAM,
        vec!["org.*.config.ack".to_owned()],
        |config| {
            config.max_age = Duration::from_secs(3600);
        },
    )
    .await?;
    ensure_stream(
        jetstream,
        LOGS_STREAM,
        vec!["org.*.logs".to_owned()],
        |config| {
            config.max_age = Duration::from_secs(24 * 3600);
            config.max_bytes = 64 * 1024 * 1024;
        },
    )
    .await?;
    ensure_stream(
        jetstream,
        EVENTS_STREAM,
        vec!["org.*.events.ban".to_owned()],
        |config| {
            config.max_age = Duration::from_secs(24 * 3600);
            config.max_bytes = 64 * 1024 * 1024;
        },
    )
    .await?;
    Ok(())
}

async fn ensure_stream(
    jetstream: &Context,
    name: &str,
    subjects: Vec<String>,
    customize: impl FnOnce(&mut stream::Config),
) -> Result<(), String> {
    if let Ok(stream) = jetstream.get_stream(name).await {
        let config = &stream.cached_info().config;
        if name == CONFIG_STREAM {
            assert!(config.allow_direct, "CONFIG stream must allow direct get");
            assert_eq!(
                config.max_messages_per_subject, 1,
                "CONFIG stream must retain one message per subject"
            );
        }
        return Ok(());
    }
    let mut config = stream::Config {
        name: name.to_owned(),
        subjects,
        storage: stream::StorageType::File,
        ..Default::default()
    };
    customize(&mut config);
    jetstream
        .create_stream(config)
        .await
        .map(|_| ())
        .map_err(|error| format!("create stream {name}: {error}"))
}

async fn ensure_bans_bucket(jetstream: &Context) -> Result<(), String> {
    match jetstream.get_key_value(BANS_BUCKET).await {
        Ok(_) => Ok(()),
        Err(_) => {
            let config = async_nats::jetstream::kv::Config {
                bucket: BANS_BUCKET.to_owned(),
                history: 10,
                max_value_size: 2048,
                ..Default::default()
            };
            jetstream
                .create_key_value(config)
                .await
                .map(|_| ())
                .map_err(|error| format!("create BANS bucket: {error}"))
        }
    }
}

fn unique_org_id() -> String {
    let counter = ORG_COUNTER.fetch_add(1, Ordering::Relaxed) as u128;
    let pid = std::process::id() as u128;
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    let value = nanos ^ (pid << 64) ^ (counter << 32);
    let hex = format!("{value:032x}");
    format!(
        "{}-{}-{}-{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..32]
    )
}

/// Parses a plain `nats://host:port` URL into a socket target for the relay.
pub fn nats_target(url: &str) -> SocketAddr {
    let parsed = url::Url::parse(url).expect("test NATS URL parses");
    let host = parsed.host_str().expect("test NATS URL has host");
    let port = parsed.port().unwrap_or(4222);
    let mut addrs =
        std::net::ToSocketAddrs::to_socket_addrs(&(host, port)).expect("test NATS host resolves");
    addrs.next().expect("test NATS host has address")
}

/// TCP relay between the proxy and NATS, used to simulate NATS outages and
/// startup unavailability without stopping the underlying server.
pub struct TcpRelay {
    /// Address the proxy connects to.
    pub addr: SocketAddr,
    stop: CancellationToken,
    task: JoinHandle<()>,
}

impl TcpRelay {
    /// Starts a relay forwarding immediately.
    pub async fn start(bind_addr: SocketAddr, target: SocketAddr) -> std::io::Result<Self> {
        Self::start_inner(bind_addr, target).await
    }

    async fn start_inner(bind_addr: SocketAddr, target: SocketAddr) -> std::io::Result<Self> {
        let listener = TcpListener::bind(bind_addr).await?;
        let addr = listener.local_addr()?;
        let stop = CancellationToken::new();
        let task_stop = stop.clone();
        let task = tokio::spawn(async move {
            let mut connections = tokio::task::JoinSet::new();
            loop {
                tokio::select! {
                    _ = task_stop.cancelled() => break,
                    accepted = listener.accept() => {
                        let Ok((mut incoming, _peer)) = accepted else {
                            break;
                        };
                        let connection_stop = task_stop.child_token();
                        connections.spawn(async move {
                            let Ok(mut outgoing) = TcpStream::connect(target).await else {
                                return;
                            };
                            tokio::select! {
                                _ = connection_stop.cancelled() => {}
                                _ = tokio::io::copy_bidirectional(&mut incoming, &mut outgoing) => {}
                            }
                        });
                    }
                    Some(_) = connections.join_next(), if !connections.is_empty() => {}
                }
            }
            connections.abort_all();
            while connections.join_next().await.is_some() {}
        });
        Ok(Self { addr, stop, task })
    }

    /// URL for the proxy to connect to this relay.
    pub fn url(&self) -> String {
        format!("nats://{}", self.addr)
    }

    /// Closes the listener and drops all active connections.
    pub async fn stop(mut self) {
        self.stop.cancel();
        let _ = (&mut self.task).await;
    }
}

impl Drop for TcpRelay {
    fn drop(&mut self) {
        self.stop.cancel();
        self.task.abort();
    }
}

/// JSON config envelope helper.
pub fn envelope(version: u64, config: serde_json::Value) -> serde_json::Value {
    serde_json::json!({
        "version": version,
        "schema_version": 1,
        "config": config,
    })
}
