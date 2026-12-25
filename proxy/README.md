# Proxyma proxy

> Status: implemented. The proxy covers the Rust data plane and NATS integration described in
> [`docs/architecture.md`](docs/architecture.md) and [`docs/nats-contract.md`](docs/nats-contract.md).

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

The proxy covers the proxy side of M1, M2, M3 and M6 in the root [roadmap](../docs/roadmap.md). The package
layout, runtime model and crate choices are recorded in [docs/architecture.md](docs/architecture.md). The
backend control plane, hardened container lifecycle, live SSE streaming and admin panel are also implemented;
remaining platform work covers teams/invitations, org-wide audit, log history, backend ban persistence and
per-org NATS credentials.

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

## Local environment

[`.env.example`](.env.example) documents the local development settings; copy it to `.env` and adjust values
as needed. The proxy reads process environment variables, not the file itself, so load it before running:

```bash
cd proxy
set -a
. ./.env
set +a
cargo run
```

The local defaults point at the infrastructure from the root `docker-compose.yml`. In NATS mode the backend
must first create the `CONFIG` stream and `config_<org_id>` consumer; without them the proxy stays up but does
not start its listener. For standalone development, set `PROXYMA_CONFIG_FILE` and unset `PROXYMA_NATS_URL`.

For local development the proxy also accepts a JSON config file instead of a NATS config consumer:

```bash
export PROXYMA_ORG_ID=00000000-0000-0000-0000-000000000000
export PROXYMA_CONFIG_FILE=./dev-config.json
cargo run
```

This is an M2 development path, not a production mode. If `PROXYMA_NATS_URL` is set, logs, heartbeats and KV bans
still use NATS; if it is unset, the proxy runs standalone and logs to stdout only. Config acks are not published in
file mode, because there is no backend config message to acknowledge.

## Docker

Build the image from the repository root:

```bash
docker build -t proxyma-proxy ./proxy
```

The image is a small Debian runtime with CA certificates, runs as non-root UID/GID `65532`, listens on
`0.0.0.0:8080`, and writes only to stdout. It works with a read-only root filesystem and all capabilities
dropped.

Run standalone with a development config file:

```bash
docker run --rm -p 127.0.0.1:8080:8080 \
  --read-only --cap-drop ALL --security-opt no-new-privileges \
  -v "$PWD/proxy/tests/fixtures/config/valid/new-org-defaults.json:/dev-config.json:ro,Z" \
  -e PROXYMA_ORG_ID=00000000-0000-0000-0000-000000000001 \
  -e PROXYMA_CONFIG_FILE=/dev-config.json \
  proxyma-proxy
```

In production the backend starts the container, passes `PROXYMA_ORG_ID`, the NATS URL and credentials, and
sets `PROXYMA_UPSTREAM_DENY`. Attach proxy containers to the Compose `proxyma-data` network to reach NATS at
`nats://nats:4222` without gaining access to PostgreSQL or ClickHouse.

## Layout

```text
proxy/
├── Cargo.toml
├── Cargo.lock
├── Dockerfile
├── .dockerignore
├── .env.example      # local development settings; copy to ignored .env
├── rust-toolchain.toml
├── src/
│   ├── main.rs          # thin entry point
│   ├── lib.rs           # modules and run()
│   ├── config/          # config model, validation, compilation, ArcSwap
│   ├── http/            # server, request pipeline, forwarding, bodies
│   ├── detection/       # built-in and custom literal matchers
│   └── nats/            # config, acks, logs, heartbeat, bans, events
├── schema/              # config JSON Schema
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
