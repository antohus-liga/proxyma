# Proxy architecture

> Status: design stage. This document describes the intended Rust implementation of the proxy. The product-level
> behaviour is defined in [`../../docs/architecture.md`](../../docs/architecture.md) and
> [`../../docs/proxy-config.md`](../../docs/proxy-config.md); this document is about how the proxy is put together.

## 1. Scope

The proxy is the data plane. It owns reverse proxying, route mapping, rate limiting, malicious-sequence
detection, in-memory ban enforcement and automatic-ban reporting. It never reads a database, never writes another
organisation's subjects, and keeps serving traffic with its last good config when the control plane is down.

This document covers:

- the package and module layout;
- the runtime tasks and how they share state;
- startup and shutdown order;
- the request pipeline;
- config validation, compilation and hot reload;
- the state that must outlive a config swap;
- subsystem-level design choices;
- failure behaviour and hardening.

The exact NATS wire contract is in [`nats-contract.md`](nats-contract.md). Environment variables are in
[`configuration.md`](configuration.md). Test strategy is in [`testing.md`](testing.md).

## 2. Goals and non-goals

**Goals**

- Small, predictable binary with a mature HTTP implementation.
- Correct proxy semantics for the MVP: first-match routes, prefix stripping, timeouts, forwarded headers.
- Config changes with no restart and no dropped requests.
- Bounded memory under hostile input.
- Clean separation between the data plane and the control plane.
- Testable modules, not one large `main.rs`.

**Non-goals for the MVP**

- HTTP/2 downstream or upstream. The proxy speaks HTTP/1.1 on both sides.
- TLS termination, certificate management, redirects, response rewriting, load balancing, auth at the proxy.
- Regex-based detection.
- Horizontal scaling or failover per organisation.
- Metrics endpoints or a public health endpoint.

## 3. Package layout

The proxy is one Cargo package with a library and a thin binary. It is not a workspace. The library exists so
integration tests can drive the same code the binary runs, without spawning a process.

```text
proxy/
├── Cargo.toml
├── Cargo.lock
├── rust-toolchain.toml
├── Dockerfile
├── .dockerignore
├── schema/
│   └── config.schema.json
├── src/
│   ├── main.rs
│   ├── lib.rs
│   ├── settings.rs
│   ├── error.rs
│   ├── telemetry.rs
│   ├── app.rs
│   ├── state.rs
│   ├── config/
│   │   ├── mod.rs
│   │   ├── model.rs
│   │   ├── validate.rs
│   │   ├── compile.rs
│   │   └── runtime.rs
│   ├── http/
│   │   ├── mod.rs
│   │   ├── server.rs
│   │   ├── pipeline.rs
│   │   ├── forward.rs
│   │   ├── client.rs
│   │   ├── body.rs
│   │   └── response.rs
│   ├── routing.rs
│   ├── rate_limit.rs
│   ├── auto_block.rs
│   ├── bans.rs
│   ├── detection/
│   │   ├── mod.rs
│   │   ├── builtin.rs
│   │   └── matcher.rs
│   ├── client_ip.rs
│   ├── upstream_policy.rs
│   ├── log_entry.rs
│   └── nats/
│       ├── mod.rs
│       ├── config.rs
│       ├── ack.rs
│       ├── logs.rs
│       ├── heartbeat.rs
│       ├── bans.rs
│       └── events.rs
└── tests/
    ├── config_validation.rs
    ├── routing.rs
    ├── rate_limit.rs
    ├── detection.rs
    ├── bans.rs
    ├── forwarding.rs
    ├── hot_reload.rs
    ├── nats_integration.rs
    └── fixtures/
        ├── config/
        └── ...
```

The package and binary are named `proxyma-proxy`; the directory stays `proxy/`.

## 4. Runtime model

The process runs a multi-threaded Tokio runtime. `main` parses settings, initialises tracing, builds the shared
state, starts the background tasks and then starts the HTTP listener.

```mermaid
flowchart LR
    subgraph HTTP
        A[Accept loop]
        B[Connection task]
        C[Request pipeline]
    end

    subgraph Background
        D[Config consumer]
        E[BANS KV watch]
        F[Heartbeat]
        G[Log publisher]
        H[Ban event publisher]
    end

    N{{NATS}}
    U[Upstream]
    S[Shared state<br/>ArcSwap config<br/>rate counters<br/>ban set]

    A --> B --> C
    C --> S
    C --> U
    D --> S
    E --> S
    F --> N
    G --> N
    H --> N
```

### 4.1 Shared state

`SharedState` is an `Arc` held by every task:

```rust
struct SharedState {
    config: ArcSwap<RuntimeConfig>,
    applied_version: AtomicU64,
    rate_limits: RateLimitStore,
    auto_block: AutoBlockStore,
    bans: BanStore,
    http_client: UpstreamClient,
    log_tx: mpsc::Sender<LogEntry>,
    org_id: Arc<str>,
    started_at: Instant,
}
```

The config snapshot is immutable and swapped atomically. Everything that must survive a swap lives outside it:
rate counters, violation counters, bans, the upstream client and its connection pools, and the log channel.

### 4.2 Task supervision

Every background task is supervised by `app.rs` with a `CancellationToken`. If a task exits unexpectedly, the
process logs the error and shuts down rather than running with a half-working control channel. NATS reconnect
logic lives inside the NATS tasks, so a temporary NATS outage is not a task failure.

The HTTP accept loop is separate. It is stopped first during shutdown, then the background tasks are cancelled
and the log buffer is flushed.

## 5. Startup and shutdown

### 5.1 Startup order

The proxy must not serve traffic before it has both its config and its bans. Serving with an empty config would
return `404` for everything; serving with an empty ban set would let banned IPs through.

```mermaid
sequenceDiagram
    participant P as Proxy
    participant N as NATS
    participant L as Listener

    P->>N: connect
    P->>N: bind config consumer
    P->>N: fetch latest config
    P->>N: load BANS KV for this org
    P->>P: validate + compile config
    P->>N: publish config ack
    P->>L: start accepting traffic
    P->>N: start heartbeat
```

If NATS is unavailable at boot, the proxy retries with backoff and does not start the listener. A container that
never gets its config stays up but unhealthy; Docker's restart policy and the backend's reconciliation loop can
then do their job without a crash loop.

If the config consumer is missing, the proxy fails startup with a clear error and retries. The backend owns the
consumer; the proxy does not create it. See [`nats-contract.md`](nats-contract.md).

### 5.2 Shutdown

On `SIGTERM` or Ctrl-C:

1. Stop accepting new connections.
2. Ask active connections to finish, with a bounded grace period (`PROXYMA_SHUTDOWN_GRACE`, default 10s).
3. Cancel the background tasks.
4. Flush the log channel and the NATS client.
5. Exit.

If the grace period expires, in-flight connections are dropped. The process does not wait forever for a slow
client or a stuck upstream.

## 6. Request pipeline

Every request takes one config snapshot when it enters the pipeline and uses that snapshot for its whole life.

```mermaid
flowchart TD
    A[Request] --> B[Load config snapshot]
    B --> C{Client IP banned?}
    C -- yes --> X1[403 blocked]
    C -- no --> D{Route matches?}
    D -- no --> X2[404 allowed]
    D -- yes --> E{Trusted IP?}
    E -- yes --> F[Forward]
    E -- no --> G{Rate limit exceeded?}
    G -- yes --> X3[429 rate_limited]
    G -- no --> H{Detection match?}
    H -- block --> X4[403 malicious]
    H -- log or clean --> F
    F --> I[Upstream response]
    I --> J[Stream response and log]
```

The order is intentional and matches [`../../docs/proxy-config.md`](../../docs/proxy-config.md#2-request-pipeline):

1. **Ban check.** A banned IP is rejected before any other work.
2. **Route match.** The first route whose path prefix and methods match wins. No match means `404`.
3. **Trusted IP check.** Trusted IPs skip rate limiting and detection and are never auto-banned. Manual bans
   still apply, because the ban check already ran.
4. **Rate limit.** Rejected cheaply before any inspection.
5. **Detection.** Only requests that passed the earlier steps are inspected.
6. **Forward.** The upstream response is streamed back to the client.
7. **Log.** One entry is emitted with the snapshot's `config_version`.

### 6.1 Route matching

Routes are an ordered list. Matching is linear, which is fine for the documented maximum of 50 routes.

- `match.path_prefix` is a literal prefix check. A request matches if its path starts with the prefix.
- If `match.methods` is present, a method that is not listed does not match and the request falls through to
  the next route.
- `strip_prefix` removes the matched prefix before forwarding. An empty result becomes `/`.
- If the upstream URL has a path (for example `https://host/v2`), the forwarded path is appended to it.
- The query string is preserved but never logged.

### 6.2 Forwarded headers

Before forwarding:

- `Host` is set to the upstream authority.
- `X-Forwarded-Host` carries the original `Host`.
- `X-Forwarded-Proto` is `http`, because the proxy listener is plain HTTP.
- `X-Forwarded-For` is set to the client IP the proxy resolved for policy. It replaces any client-supplied
  value rather than appending to it, so an upstream cannot be tricked by a spoofed chain. This is a deliberate
  choice for an edge proxy.

Hop-by-hop headers are removed from both request and response, including headers named by `Connection`.

### 6.3 Body handling and detection

If detection does not inspect the body, the request body is streamed straight through.

If it does, the proxy reads at most `detection.max_body_bytes` from the start of the body, scans that prefix,
then forwards a body that yields the buffered prefix followed by the rest of the original body. The full body is
still forwarded and the original `Content-Length` stays valid. A client body idle timeout bounds how long the
proxy will wait for the prefix or later frames.

If detection blocks, the proxy returns `403` and closes the connection rather than draining the remaining body.
This keeps a hostile client from tying up a connection with a large upload after it has already been rejected.

### 6.4 Upstream timeout and response

`upstream.timeout_ms` covers sending the request through receiving the upstream response headers. A timeout
returns `504`. A connection or protocol failure returns `502`. The response body is streamed with an idle timeout
so a stalled upstream cannot hold a client connection forever.

`latency_ms` in the log entry is the time to the upstream response headers (TTFB), because the log entry is
emitted when the status is known. For responses generated locally, such as a ban, a rate limit or a missing
route, it is the time to the local response.

## 7. Config pipeline and hot reload

### 7.1 Validation

Config validation runs in this order:

```text
bytes
  -> serde_json::Value
  -> JSON Schema: shape, types, ranges, unknown fields
  -> typed decode with serde
  -> semantic checks: unique route ids, CIDR parsing, hex length, upstream policy
  -> compile into RuntimeConfig
  -> ArcSwap.store
  -> publish ack
```

The JSON Schema will live at `proxy/schema/config.schema.json`. It is the machine-readable version of
[`../../docs/proxy-config.md`](../../docs/proxy-config.md) and rejects unknown fields with
`additionalProperties: false`.

Validation collects errors with JSON Pointer paths into the config document. The ack carries every error the
proxy found:

```json
{
  "version": 7,
  "status": "rejected",
  "errors": [
    { "path": "/routes/1/upstream/url", "message": "must be a valid http or https URL" },
    { "path": "/detection/custom_sequences/0/value", "message": "hex value must have an even number of digits" }
  ]
}
```

Envelope-level failures, such as an unsupported `schema_version`, use the empty pointer `""` and name the
envelope field in the message. The pointer space is the config document, not the envelope.

### 7.2 Compilation

Compilation turns the validated model into an immutable `RuntimeConfig`:

- routes with pre-parsed methods, prefixes and upstream URLs;
- rate-limit settings;
- an Aho-Corasick matcher for built-in and custom detection sequences;
- trusted IP networks;
- auto-block rules;
- the client IP source;
- the config version.

Everything expensive happens here, off the request path. The swap itself is a single pointer exchange.

### 7.3 Version rules

| Incoming version | Action |
|---|---|
| lower than current | Ignore. JetStream-ack the message, but do not publish an app-level ack. |
| equal to current | Re-publish an `applied` ack. This recovers a lost ack when the backend republishes the same version. |
| higher than current | Validate, compile, swap, publish `applied` or `rejected`. |

The equal-version rule is a small but important addition to the documented “ignore lower than or equal”
behaviour. Without it, a lost ack leaves the dashboard pending forever, because the backend's retry job
republishes the same version and the proxy would silently ignore it.

### 7.4 Latest wins

If several config messages are queued, the updater drains the queue and compiles only the highest version.
JetStream-acks every message it has read; it publishes an app-level ack only for the version it applied or
rejected. Older versions do not need an app-level ack because the backend only cares about the latest.

### 7.5 What survives a swap

| State | Behaviour on config change |
|---|---|
| Rate-limit counters | Kept. The org-wide counter is keyed by client IP; route counters are keyed by route `id` and client IP. New limits apply to existing counters. Counters for removed routes are dropped. |
| Auto-block violation counters | Kept. Rules are re-read from the new snapshot. |
| Ban set | Kept. It has its own lifecycle and is not part of the config. |
| Upstream connection pools | Kept and shared. Pools for disappeared upstreams close after going idle. |
| In-flight requests | Finish on the snapshot they started with. |

If counters lived inside the snapshot, every config edit would reset every limit, letting a client get a fresh
allowance whenever someone edited the config.

## 8. Subsystems

### 8.1 Client IP and trusted IPs

`client_ip.source` is either `connection` (the default) or `x_forwarded_for`.

- `connection` uses the peer address of the TCP connection.
- `x_forwarded_for` parses the first valid IP from the header. This is only safe when Proxyma itself sits behind
  a trusted proxy or load balancer, which is why it is not the default.

`trusted_ips` is a list of IP addresses and CIDR ranges. It is parsed into `ipnet::IpNet` values at compile time
and checked with a linear scan, which is fine for the documented maximum of 100 entries.

Trusted clients skip rate limiting and detection and are never auto-banned. They are still subject to manual
bans, because the ban check happens before the trusted-IP check.

### 8.2 Rate limiting

Rate limits use a fixed window per client IP. Counters are stored in `moka` caches with a capacity bound and a
`time_to_idle` of roughly twice the window. Evicting a counter is acceptable; evicting an active ban is not,
which is why bans use a different structure.

There are two kinds of counter:

- **Org-wide:** one counter per client IP, shared by every route that uses the org-wide limit.
- **Route-level:** a separate counter per `(route_id, client_ip)` for a route that defines its own `rate_limit`.

A route-level `rate_limit` replaces the org-wide limit for that route; it does not stack with it. The org-wide
switch turns off the default limit, but an explicit route limit still applies.

A rejected request gets `429 Too Many Requests` with `Retry-After` set to the seconds remaining in the window.
Counters live outside the config snapshot. The org-wide counter and route counters are retained across a swap;
when a route disappears, its counter map is dropped after in-flight requests release it. Counters are in memory
and reset when the proxy restarts, as documented in the product docs.

A fixed window is simple, bounded and easy to explain. A sliding-window counter can be added later if boundary
bursts become a problem.

### 8.3 Detection

Detection is literal matching only. There are no user-supplied regular expressions.

- Built-in pattern sets cover SQL injection, path traversal, XSS, command injection and null bytes.
- Custom sequences are literal text or hex. `case_insensitive` applies only to text.
- Matchers are compiled into Aho-Corasick automatons during config compilation.
- The configured parts are inspected: path, query, headers and the body prefix.
- Path and query are scanned both raw and percent-decoded, so encoded traversal and similar patterns are caught.
- Header names and values are scanned.
- The body is scanned only up to `max_body_bytes`; the full body is still forwarded.

`detection.action` controls what happens on a match:

| Action | Behaviour | Log action | Counts toward auto-block? |
|---|---|---|---|
| `block` | Return `403`, close the connection. | `malicious` | Yes, as `malicious_request`. |
| `log` | Forward normally. | `malicious` with the matched rule. | No. |

The `log` mode exists so a user can try rules before enforcing them. Auto-banning from a detection that is only
being logged would defeat that purpose.

The matched set or custom sequence name is written to the log entry's `rule` field.

### 8.4 Bans and auto-block

Bans are state, not config. They live in a `DashMap<IpAddr, BanRecord>` so an active ban can never be silently
evicted by a cache. The map is bounded by the documented 10,000 active bans per org.

- `expires_at` is checked on every lookup. Expired entries are removed by a periodic sweep.
- A manual ban applies to trusted IPs as well.
- An automatic ban is enforced immediately in memory, then published as an event. If the backend is down, the
  ban stays enforced locally and the event is retried.
- Auto-block rules are evaluated independently. A rule counts violations per IP within its window and creates a
  ban when the threshold is reached.
- If auto-block is enabled with no rules, the two default rules from the config documentation apply.
- When the active-ban cap is reached, auto-block stops creating new bans and logs a warning.
- A permanent ban has `expires_at: null`.

Auto-block violation counters use the same bounded `moka` approach as rate limits, keyed by `(rule, client_ip)`.

The startup and reconnect behaviour of the ban set is described in [`nats-contract.md`](nats-contract.md).

### 8.5 Upstream policy

The proxy is local-first, so private and loopback upstreams are allowed by default. The guard rails are:

- `localhost`, `127.0.0.1` and `::1` are rewritten to `PROXYMA_HOST_GATEWAY` (default
  `host.docker.internal`), which is how a container reaches the host machine. The rewrite can be disabled for
  local development.
- Link-local addresses, the unspecified address and multicast are always denied.
- The operator-supplied deny list of infrastructure `host:port` pairs is always denied. This covers Proxyma's
  own backend, NATS, databases and Docker API.
- `PROXYMA_ALLOW_PRIVATE_UPSTREAMS=false` adds loopback, private and host addresses to the deny list.
- Upstream URLs with embedded credentials are rejected.
- A route that resolves to the proxy's own listener is rejected.
- Literal IPs are checked when the request is built. Hostnames are checked again when they are resolved at
  connection time, which resists DNS rebinding.
- TLS verification is always on. There is no configuration to disable it, and redirects are not followed.

The HTTP client is a hyper legacy client with a custom resolver. The resolver wraps the system resolver and
filters denied addresses before a connection is made. The client pools connections per upstream authority; pools
for upstreams that disappear from the config close after going idle.

### 8.6 Logging

Operational logs go through `tracing` to stdout. Request logs are separate: they are structured entries
published to NATS.

The request log entry matches the backend API:

| Field | Notes |
|---|---|
| `id` | ULID, time-ordered. |
| `org_id` | Included for completeness; the backend derives the org from the subject and ignores this field. |
| `timestamp` | RFC3339 with milliseconds, UTC. |
| `client_ip` | The IP used for policy. |
| `method` | HTTP method. |
| `path` | Path only, never the query string. |
| `status` | HTTP status returned to the client. |
| `upstream` | Route `id` that matched, if any. |
| `latency_ms` | Time to upstream response headers; time to the local response for bans, rate limits and missing routes. |
| `action` | `allowed`, `rate_limited`, `blocked` or `malicious`. |
| `rule` | Detection set/sequence name, `rate_limit_exceeded`, `ban`, `body_limit`, or empty. |
| `config_version` | Version of the snapshot that handled the request. |

`404`, `502` and `504` are logged as `allowed` with the relevant status, because the API's action enum has no
better value. The status carries the detail.

Field lengths are capped by the proxy (for example path 2048, rule 128, upstream 64, method 16, client IP 45).
The proxy never logs request bodies, header values or query strings.

The request path sends entries to a bounded `mpsc` channel. A publisher task batches and publishes them. If the
channel is full, entries are dropped and a warning is logged; logs are best-effort and at-least-once only while
they are in NATS.

### 8.7 NATS integration

The proxy uses `async-nats` with JetStream and KV. The full subject and payload contract is in
[`nats-contract.md`](nats-contract.md).

In summary:

- config is read from a backend-provisioned durable consumer;
- acks, ban events and heartbeats are published by the proxy;
- request logs are published to `org.<id>.logs`;
- bans are read and watched from the `BANS` KV bucket;
- NATS reconnect is handled inside the NATS tasks, and the proxy resyncs config and bans after a reconnect.

## 9. Error responses

| Condition | Status | Action |
|---|---|---|
| Client IP banned | `403` | `blocked` |
| No route matches | `404` | `allowed` |
| Rate limit exceeded | `429` | `rate_limited` |
| Detection block | `403` | `malicious` |
| Request body hard cap exceeded | `413` | `blocked` |
| Upstream connect/protocol error | `502` | `allowed` |
| Upstream timeout | `504` | `allowed` |
| Proxy internal error | `500` | `allowed` |

Error bodies are small plain-text responses. They do not include internal details, upstream addresses or stack
traces.

## 10. Failure behaviour

| Failure | Behaviour |
|---|---|
| NATS unavailable at startup | Retry with backoff; do not start the listener until config and bans are loaded. |
| NATS unavailable after startup | Keep serving the current config and bans. Buffer logs up to the configured bound, then drop with a warning. Resume and resync on reconnect. |
| Config consumer missing | Fail startup and retry. The backend owns the consumer. |
| Config rejected | Keep the last good config, publish a `rejected` ack with JSON Pointer errors. |
| Ack publish fails | Retry in the background. If the process restarts, the backend republishes and the proxy re-acks an equal version. |
| BANS KV watch fails | Keep enforcing the in-memory set. Reconnect and resync. |
| Upstream timeout | `504`; the request is logged as `allowed`. |
| Upstream connection failure | `502`; the request is logged as `allowed`. |
| Client disconnects | Drop the upstream response; do not log a completed response. |
| Background task exits unexpectedly | Log the error and shut down; Docker's restart policy brings the container back. |

## 11. Security and hardening

The proxy parses attacker-controlled bytes, so the defaults are conservative:

- Header read timeout, maximum header count and maximum header/request-line size.
- Client request-body idle timeout, per-route upstream timeout and a response-body idle timeout.
- Maximum concurrent connections, configurable by the operator.
- Optional request-body hard cap, off by default, and a client body idle timeout.
- Hop-by-hop header stripping on both directions.
- Config payload size limit before parsing.
- Bounded rate-limit, auto-block and ban storage.
- No user-supplied regexes; detection is literal matching.
- No request bodies, header values or query strings in logs.
- NATS credentials are read from a file when possible and are never logged.
- Inbound NATS messages are treated as untrusted: ban records are validated, the org is taken from the subject
  and never from the payload, and payload sizes are bounded.
- Upstream addresses are checked at config validation and again at connection time.
- TLS verification is always on.
- Dependency audit (`cargo audit`) runs in CI.

## 12. Crate choices

| Area | Crate | Why |
|---|---|---|
| Runtime | `tokio` | The ecosystem standard, and required by hyper and `async-nats`. |
| HTTP server/client | `hyper` 1, `hyper-util`, `http`, `http-body-util`, `bytes` | Mature HTTP implementation with the low-level control a proxy needs. |
| TLS upstreams | `hyper-rustls`, `rustls`, `rustls-native-certs` | No OpenSSL, native roots for internal/private CA upstreams. |
| NATS | `async-nats` | Official async client with JetStream, KV, credentials and reconnect. |
| Config validation | `serde`, `serde_json`, `jsonschema` | Typed model plus schema validation with JSON Pointer errors and unknown-field rejection. |
| Hot reload | `arc-swap` | Lock-free reads on the request path, chosen in the design docs. |
| Rate/violation counters | `moka` | Bounded keyed cache with time-based eviction. |
| Ban set | `dashmap` | Explicit map with no silent eviction of active bans. |
| IP/CIDR | `ipnet` | Trusted IPs, deny lists and strict mode. |
| Detection | `aho-corasick`, `percent-encoding` | Fast literal multi-pattern matching, including decoded forms. |
| IDs/time | `ulid`, `chrono` | Time-ordered log IDs matching the API example, RFC3339 millis. |
| Errors/logging | `thiserror`, `anyhow`, `tracing`, `tracing-subscriber` | Typed library errors and structured operational logs. |
| Task control | `tokio-util`, `futures-util`, `pin-project-lite` | Cancellation, streaming and the prefix body type. |
| Settings | `humantime`, optional `secrecy`, optional `clap` | Duration parsing, secret handling and a `check-config` CLI. |

**Not chosen**

- `axum` or `actix-web` as the server: useful frameworks, but the proxy needs direct control over HTTP/1.1
  parsing, timeouts, body streaming and connection draining. `axum` may be used as a dev-dependency for a mock
  upstream.
- `reqwest` as the client: it hides redirects, pooling and DNS resolution, which the proxy must control.
- `pingora`: heavy and oriented towards TLS termination and load balancing, which are out of scope.
- `governor`: good GCRA limiter, but the documented semantics are per-window counters per route and IP, with
  explicit bounded storage and `Retry-After`.
- `regex`: the design deliberately uses literal matching only.
- `uuid`: the API's log ID example is a ULID.

## 13. HTTP version scope

The MVP speaks HTTP/1.1 on both sides. This keeps the parser and connection handling simple and matches the
product's small scope. HTTP/2 upstream support can be added later via ALPN without changing the request model;
HTTP/2 downstream would need its own connection and timeout review.

## 14. Open questions

These are implementation details that still need a decision with the backend or during M1/M2:

- The backend granting `$JS.API.DIRECT.GET.CONFIG.<org_id>.config` and creating the `CONFIG` stream with
  `allow_direct: true`, plus the eventual-consistency caveat on replicated streams. See
  [`nats-contract.md`](nats-contract.md#42-fetching-the-latest-config-on-restart).
- Confirmation of the consumer name `config_<org_id>` and whether the backend recreates it during reconciliation.
- Whether `X-Forwarded-For` should ever append instead of replace when the proxy is explicitly deployed behind
  a trusted load balancer.
- The default request body size cap, if any. The MVP relies on timeouts and container limits.
- Whether a separate admin listener is needed later for health checks and metrics.
