# Proxy testing

> Status: implemented strategy. This document describes how the proxy is tested. It is separate from the README so
> the README stays a quick start and the test strategy can grow without turning into a wall of commands.

## 1. Test layers

| Layer | Depends on | Purpose |
|---|---|---|
| Unit | Nothing external | Config validation, routing, rate limiting, detection, bans, client IP, upstream policy, log entries |
| Integration without NATS | A mock upstream | HTTP forwarding, headers, bodies, timeouts, hot reload, error responses |
| NATS integration | A real NATS server with JetStream | Config consumer/acks, heartbeat, logs, KV bans, reconnect |
| Failure | Mock upstream and/or NATS | Startup without NATS, NATS loss after start, upstream timeout, shutdown |
| Shared fixtures | Nothing external | Valid and invalid configs, reusable by the Kotlin validator |
| Load/soak | A running proxy | Stability under load and across config swaps |

The first three layers run in CI. Failure tests run in CI where they can be made deterministic. Load tests are
run manually or as a separate scheduled job, not on every pull request.

## 2. Unit tests

Unit tests live beside the modules they test and in `tests/` where they exercise a public module. They must not
open sockets or read the real environment.

| Area | What to cover |
|---|---|
| Config schema/model | Required fields, defaults, unknown-field rejection, type errors, schema version, payload size |
| Validation | Every limit from [`../../docs/proxy-config.md`](../../docs/proxy-config.md#10-validation-rules), JSON Pointer construction, multiple errors |
| Routing | First match wins, method fall-through, prefix matching, `strip_prefix`, upstream base path, query preservation |
| Rate limiting | Fixed window boundaries, org-wide counter shared across routes, route override, org-wide off, `Retry-After`, counter eviction, counters surviving a swap |
| Detection | Each built-in set, text/hex custom sequences, case sensitivity, percent-encoded forms, null bytes, body prefix only, `block` vs `log` |
| Auto-block | Threshold, window, permanent bans, independent rules, trusted IP exemption, cap, no counting in detection `log` mode |
| Bans | Expiry on lookup, sweep, KV put/delete, local auto-ban precedence, resync merge |
| Client IP | Connection source, XFF parsing, invalid XFF, trusted CIDR matching |
| Upstream policy | Localhost rewrite, credentials rejected, link-local/unspecified/multicast denied, strict mode, deny list |
| Log entries | ULID, timestamp format, field limits, action mapping, no query/body/header leakage |
| Settings | Required env vars, duration parsing, invalid values, secret redaction |

Time-dependent tests use `tokio::time::pause` and advance time explicitly. Do not `sleep` in unit tests.

## 3. Integration without NATS

These tests start the proxy's library on an ephemeral port and a mock upstream, then send real HTTP requests.
`axum` is a good choice for the mock upstream because it can simulate slow responses, streaming bodies and
disconnects. `reqwest` is the test client.

Cover:

- forwarding status, headers and body;
- request and response hop-by-hop header stripping;
- `Host`, `X-Forwarded-For`, `X-Forwarded-Host`, `X-Forwarded-Proto`;
- `strip_prefix` and upstream base paths;
- `404` for no route, `429` with `Retry-After`, `403` for bans and detection, `413` for a body hard cap, `502`
  for connect errors, `504` for timeouts;
- request body prefix scanning with a body larger than `max_body_bytes`, including that the full body still
  reaches the upstream;
- client request-body idle timeout while reading the detection prefix;
- blocked detection closing the connection without draining the body;
- response body idle timeout and client disconnect;
- config rejection leaving the previous config running;
- hot reload under concurrent requests: no failed requests, each log entry carries a coherent
  `config_version`.

The test harness should expose a small helper that starts a proxy with a given envelope and returns its address
and a shutdown handle. That keeps each test short and makes the startup/shutdown path itself tested.

## 4. NATS integration

NATS tests need a real server with JetStream enabled. Two modes are supported:

| Mode | How | Use |
|---|---|---|
| External server | `PROXYMA_TEST_NATS_URL=nats://127.0.0.1:4222` | Local development and CI service container |
| Testcontainers | `PROXYMA_TEST_NATS=container` | Local runs with Docker, no separately managed server |

If neither is configured, only the NATS tests are skipped, with a warning. CI sets `PROXYMA_TEST_NATS_URL` and
`PROXYMA_REQUIRE_NATS=1`; the integration test fails if NATS is not reachable in that mode, so a broken CI
service cannot silently hide coverage.

Cover:

- binding to the pre-created durable consumer and loading the latest retained config;
- the startup fetch when the consumer has already acknowledged the latest config;
- applying a new config and publishing an `applied` ack;
- rejecting an invalid config and publishing a `rejected` ack with JSON Pointer errors;
- re-acking an equal version after a simulated lost ack;
- ignoring an older version;
- coalescing queued versions and applying only the highest;
- heartbeat payload and interval;
- log entries published to `org.<id>.logs`;
- loading `BANS` on startup, applying a put, applying a delete, and ignoring malformed records;
- publishing an `events.ban` event when an auto-block fires;
- reconnect: stop and restart NATS, or drop the connection, then verify config/bans resync and heartbeats resume.

The test will need a helper that creates the stream, consumer and KV bucket the way the backend does (see
[`nats-contract.md`](nats-contract.md)). Keep that setup in one place so the contract is exercised, not duplicated
ad hoc.

## 5. Failure tests

Failure tests are deterministic and do not require the public internet:

- NATS unreachable at startup: the listener must not accept traffic; retries must continue.
- NATS goes away after startup: traffic keeps flowing with the current config; logs are buffered and then
  dropped at the bound; reconnect resyncs.
- Config consumer missing: startup fails and retries; the proxy does not create the consumer.
- Upstream timeout: `504`, logged as `allowed`.
- Upstream connection refused: `502`, logged as `allowed`.
- Client disconnects mid-response: the upstream response is dropped and no completed log entry is emitted.
- `SIGTERM` during in-flight requests: the listener stops, requests finish within the grace period, logs flush.
- Background task failure: the process shuts down cleanly rather than running degraded.

Where a test needs a port that refuses connections, bind a listener and drop it, or use a reserved address. Do
not rely on an external host being down.

## 6. Shared config fixtures

The config fixtures are the cross-component contract. Put them under:

```text
tests/fixtures/config/
├── valid/
│   ├── minimal.json
│   ├── full-example.json
│   └── ...
└── invalid/
    ├── unknown-field.json
    ├── bad-route-id.json
    ├── bad-hex.json
    ├── bad-cidr.json
    ├── too-many-routes.json
    └── ...
```

Each invalid fixture has an expected result file next to it, for example `bad-route-id.expected.json`:

```json
{
  "errors": [
    { "path": "/routes/0/id", "message": "route id must match [A-Za-z0-9_-]{1,64}" }
  ]
}
```

Rules:

- Fixtures contain the full envelope, not a bare config, so the same file tests the real delivery format.
- Assert on `path` exactly; assert that `message` contains a stable substring, not the whole sentence, so error
  wording can improve without breaking every fixture.
- Keep the fixtures free of secrets and unrealistic values.
- The Kotlin validator runs the same directory in backend tests, which satisfies the shared test-case
  requirement from the roadmap.

A test also asserts that every file in `valid/` passes both the JSON Schema and the semantic checks, and that
every file in `invalid/` fails with the expected pointers.

## 7. Hot reload and load testing

### 7.1 Hot reload under load

This is a required test, not a benchmark:

1. Start the proxy with config v1 and a mock upstream.
2. Start a fixed number of concurrent clients sending requests.
3. Swap through several configs, including a rejected one.
4. Assert every request succeeded, no request used a half-old/half-new config, and every log entry has a valid
   `config_version` that corresponds to a real config.
5. Assert the rejected version never became active.

### 7.2 Load and soak

Run manually before a milestone, or in a scheduled job:

```bash
oha -z 30s -c 50 http://127.0.0.1:8080/api/users
```

Check:

- error rate is zero for the mock upstream;
- memory stays bounded with IP rotation;
- throughput does not collapse during config swaps;
- the proxy shuts down cleanly afterwards.

`criterion` can benchmark route matching and detection compilation, which are the two places where config size
could hurt. Do not benchmark the mock upstream's overhead and call it proxy throughput.

## 8. Running tests locally

```bash
cd proxy

# Unit and no-NATS integration tests
cargo test

# Formatting and lints
cargo fmt --all -- --check
cargo clippy --all-targets --all-features -- -D warnings

# NATS integration against an existing server
PROXYMA_TEST_NATS_URL=nats://127.0.0.1:4222 \
PROXYMA_REQUIRE_NATS=1 \
cargo test --test nats_integration -- --nocapture

# Or let Testcontainers start NATS
PROXYMA_TEST_NATS=container cargo test --test nats_integration
```

A quick local NATS server with JetStream:

```bash
nats-server -js
```

`cargo nextest run` can replace `cargo test` for speed; the test code must not depend on which runner is used.

## 9. CI

Add a path-filtered workflow at `.github/workflows/proxy.yml` for changes under `proxy/**`:

1. Check out.
2. Set up the Rust toolchain from `rust-toolchain.toml`.
3. Cache Cargo artifacts.
4. `cargo fmt --all -- --check`.
5. `cargo clippy --all-targets --all-features -- -D warnings`.
6. Start NATS with JetStream as a service container, or use Testcontainers.
7. `PROXYMA_TEST_NATS_URL=... PROXYMA_REQUIRE_NATS=1 cargo test --all-targets`.
8. `cargo audit` (or `cargo deny check` for advisories and licenses).
9. `cargo build --release --locked`.
10. Optionally build the Docker image.

The CI job must fail if the NATS integration tests were skipped, matching the backend's policy of not letting a
broken service container turn into a green run with no integration coverage.

## 10. What not to test

- Real public upstreams: use a mock. Tests must not depend on the network or an external service's uptime.
- Real DNS rebinding: test the resolver policy with controlled resolver results instead.
- Browser behaviour in the proxy suite: that belongs to the dashboard's tests.
- Exact error wording in every fixture: assert on the JSON Pointer and a stable substring.
- Timing-sensitive sleeps: use paused Tokio time or a mock clock.
