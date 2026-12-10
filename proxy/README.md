# Proxyma proxy

> Status: design stage. The Rust code in this directory is still the Cargo scaffold and dependency setup. This
> document and the documents under [`docs/`](docs/) describe the intended proxy, not working code.

The Proxyma proxy is the data-plane component: one small Rust process per organisation that forwards traffic,
applies rate limits and detection rules, enforces IP bans, and reports request logs, config acknowledgements and
heartbeats over NATS.

It is deliberately not a general-purpose production proxy. The product-level behaviour and the config contract
live in the root docs:

- [Architecture](../docs/architecture.md)
- [Proxy configuration](../docs/proxy-config.md)
- [Design decisions](../docs/design-decisions.md)
- [Security and isolation](../docs/proxyma-security.md)
- [Roadmap](../docs/roadmap.md)

## What it does

- Reverse-proxies HTTP/1.1 requests to the upstream configured for the first matching route.
- Applies path-prefix matching, method filtering, `strip_prefix` and per-route timeouts.
- Enforces org-wide and per-route rate limits per client IP.
- Detects literal malicious byte sequences and either blocks or logs them.
- Enforces manual and automatic IP bans from an in-memory set.
- Loads config and bans from NATS before serving traffic, and applies config changes without a restart.
- Publishes request logs, config acks and heartbeats to NATS.

The proxy never reads or writes a database and never talks to another organisation's NATS subjects.

## Status

Design stage. The implementation milestones are M1, M2, M3 and M6 in the root [roadmap](../docs/roadmap.md).
The package layout, runtime model and crate choices are recorded in [docs/architecture.md](docs/architecture.md).

## Build

Requires Rust 1.89 or newer. The package uses edition 2024, and the locked dependency set currently needs 1.89.

```bash
cd proxy
cargo build
```

A release build:

```bash
cargo build --release
```

`Cargo.lock` is committed for the binary; CI uses `--locked`.

## Run

In production the backend starts the proxy inside a per-org container. At minimum the proxy needs an org ID and
a NATS connection:

```bash
export PROXYMA_ORG_ID=00000000-0000-0000-0000-000000000000
export PROXYMA_NATS_URL=nats://nats:4222
export PROXYMA_NATS_CREDS_FILE=/run/secrets/nats.creds
cargo run
```

The default listener is `0.0.0.0:8080`. The full environment contract is in
[docs/configuration.md](docs/configuration.md).

For local development the proxy will also accept a JSON config file instead of a NATS config consumer:

```bash
export PROXYMA_ORG_ID=00000000-0000-0000-0000-000000000000
export PROXYMA_CONFIG_FILE=./dev-config.json
cargo run
```

This is an M2 development path, not a production mode. If `PROXYMA_NATS_URL` is set, logs, heartbeats and KV bans
still use NATS; if it is unset, the proxy runs standalone and logs to stdout only. Config acks are not published in
file mode, because there is no backend config message to acknowledge.

## Docker

The image will be built from this directory once the Dockerfile lands in M1:

```bash
docker build -t proxyma-proxy ./proxy
docker run --rm -p 8080:8080 \
  -e PROXYMA_ORG_ID=00000000-0000-0000-0000-000000000000 \
  -e PROXYMA_NATS_URL=nats://nats:4222 \
  proxyma-proxy
```

The container runs as a non-root user and does not need a writable root filesystem. The proxy only writes to
stdout, so the root filesystem can be mounted read-only.

## Layout

```text
proxy/
├── Cargo.toml
├── Cargo.lock
├── rust-toolchain.toml
├── src/
│   ├── main.rs          # thin entry point
│   ├── lib.rs           # modules and run()
│   ├── config/          # config model, validation, compilation, ArcSwap
│   ├── http/            # server, request pipeline, forwarding, bodies
│   ├── detection/       # built-in and custom literal matchers
│   └── nats/            # config, acks, logs, heartbeat, bans, events
├── schema/              # config JSON Schema (planned)
├── tests/               # integration tests and shared fixtures
└── docs/                # implementation docs
```

## Documentation

- [Architecture](docs/architecture.md): runtime model, request pipeline, hot reload, state and crate choices.
- [NATS contract](docs/nats-contract.md): subjects, consumer, payloads, KV keys and reconnect behaviour.
- [Configuration](docs/configuration.md): environment variables, config sources and validation.
- [Testing](docs/testing.md): test layers, fixtures, NATS integration, CI and load testing.

## License

MIT. See the repository [LICENSE](../LICENSE).
