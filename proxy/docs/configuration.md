# Proxy configuration

> Status: design stage. This document defines the environment contract for the Rust proxy and how it obtains and
> validates its org config. The config document itself is defined in
> [`../../docs/proxy-config.md`](../../docs/proxy-config.md); this document does not repeat the schema.

## 1. Configuration sources

The proxy has two kinds of configuration:

| Kind | Source | Changed by |
|---|---|---|
| Process settings | Environment variables (`PROXYMA_*`) | Container start |
| Org config | NATS config consumer (production) or a JSON file (development) | NATS message or `SIGHUP` |

Process settings are read once at startup. Invalid or missing required settings are a fatal startup error with a
clear message; the proxy does not start with guessed values. The names in this document are the intended contract;
defaults may be tuned during implementation.

Org config is validated and swapped at runtime. A rejected config never replaces the last good one.

## 2. Required settings

| Variable | Default | Description |
|---|---|---|
| `PROXYMA_ORG_ID` | none | Organisation UUID. Used to build NATS subjects and KV key prefixes. Required in every mode. |
| `PROXYMA_NATS_URL` | none | NATS server URL (`nats://` or `tls://`). Required unless `PROXYMA_CONFIG_FILE` is set and the proxy is running standalone. |

The org ID is validated at startup. It must be a UUID; characters that could change subject structure are
rejected.

## 3. NATS

| Variable | Default | Description |
|---|---|---|
| `PROXYMA_NATS_CREDS_FILE` | none | Path to a NATS credentials file. Preferred in production; the backend mounts it on `tmpfs`. |
| `PROXYMA_NATS_CREDS` | none | Inline credentials. Development fallback only. Never logged. |
| `PROXYMA_NATS_CA_FILE` | none | CA certificate for a private NATS CA. |
| `PROXYMA_NATS_TLS_REQUIRED` | `false` | Require TLS to NATS. Recommended for any non-local deployment. |
| `PROXYMA_CONFIG_CONSUMER` | `config_<org_id>` | Name of the backend-provisioned durable consumer. |
| `PROXYMA_INBOX_PREFIX` | `_INBOX.<org_id>` | Custom inbox prefix, so one org's proxy cannot listen to another's replies. |

Exactly one credential source should be set. If both a credentials file and inline credentials are present, the
file wins and a warning is logged. Credentials are never included in logs or error messages.

The consumer is owned by the backend. If it is missing, the proxy retries and does not start the listener. See
[`nats-contract.md`](nats-contract.md#41-the-durable-consumer).

## 4. Listener and HTTP hardening

| Variable | Default | Description |
|---|---|---|
| `PROXYMA_LISTEN_ADDR` | `0.0.0.0:8080` | Address the proxy listens on inside the container. |
| `PROXYMA_MAX_CONNECTIONS` | `1024` | Maximum concurrent client connections. Further connections wait in the accept queue or are refused. |
| `PROXYMA_HEADER_READ_TIMEOUT` | `10s` | Maximum time to read request headers. |
| `PROXYMA_MAX_HEADERS` | `100` | Maximum number of request headers. |
| `PROXYMA_MAX_HEADER_BYTES` | `32768` | Maximum size of the request line plus headers. |
| `PROXYMA_CLIENT_IDLE_TIMEOUT` | `60s` | Keep-alive idle timeout for client connections. |
| `PROXYMA_CLIENT_BODY_IDLE_TIMEOUT` | `30s` | Maximum gap between request body frames from the client, including the detection prefix read. |
| `PROXYMA_UPSTREAM_BODY_IDLE_TIMEOUT` | `30s` | Maximum gap between response body frames from an upstream. |
| `PROXYMA_MAX_REQUEST_BODY_BYTES` | `0` | Optional hard request body cap. `0` means no hard cap; detection still scans only the configured prefix. Requests over the cap get `413`. |
| `PROXYMA_SHUTDOWN_GRACE` | `10s` | How long to wait for in-flight connections on `SIGTERM`. |

Durations use human-readable units: `500ms`, `10s`, `1m`. Sizes are integer bytes unless stated otherwise.

The proxy always strips hop-by-hop headers and enforces the limits above. There is no setting to disable header
hardening.

## 5. Upstream policy

| Variable | Default | Description |
|---|---|---|
| `PROXYMA_ALLOW_PRIVATE_UPSTREAMS` | `true` | Allow loopback, private and host upstreams. Set `false` for shared servers. |
| `PROXYMA_UPSTREAM_DENY` | empty | Comma-separated infrastructure `host:port` pairs and/or CIDR ranges that are always denied. |
| `PROXYMA_HOST_GATEWAY` | `host.docker.internal` | Host name/IP used when rewriting `localhost`, `127.0.0.1` and `::1`. |
| `PROXYMA_REWRITE_LOCALHOST` | `true` | Rewrite the three loopback hosts to `PROXYMA_HOST_GATEWAY`. Disable for local development outside Docker. |

`PROXYMA_UPSTREAM_DENY` is built by the backend from its own settings. It covers Proxyma's backend, NATS,
PostgreSQL, ClickHouse and the Docker API as `address:port` pairs. The proxy always denies link-local,
unspecified and multicast addresses regardless of this list.

Addresses are checked twice: when the config is validated (literal hosts and URLs) and again when a connection
is made (resolved addresses). This is deliberate; it resists DNS rebinding.

## 6. Background tasks and bounds

| Variable | Default | Description |
|---|---|---|
| `PROXYMA_HEARTBEAT_INTERVAL` | `5s` | Heartbeat publish interval. |
| `PROXYMA_LOG_BUFFER` | `10000` | Bounded request-log buffer. Entries are dropped when full. |
| `PROXYMA_BAN_CAP` | `10000` | Maximum active bans per org. Auto-block stops at the cap. |
| `PROXYMA_BAN_SWEEP_INTERVAL` | `60s` | How often expired bans are swept from memory. |
| `PROXYMA_RATE_LIMIT_CAPACITY` | `100000` | Maximum counter entries per counter map: the org-wide map and each route map. Auto-block windows share the same bound. |
| `PROXYMA_MAX_CONFIG_BYTES` | `1048576` | Maximum accepted config envelope size. |

The ban cap and counter capacity keep memory bounded under IP rotation. Evicting a rate counter is acceptable;
evicting an active ban is not, which is why the ban store is an explicit map rather than a cache.

## 7. Logging and development

| Variable | Default | Description |
|---|---|---|
| `PROXYMA_LOG_FORMAT` | `json` | Operational log format: `json` or `pretty`. |
| `RUST_LOG` | `info` | Standard `tracing` filter. |
| `PROXYMA_CONFIG_FILE` | none | Development-only JSON config file. Overrides the NATS config consumer. |

`PROXYMA_CONFIG_FILE` is never set by the backend. If it is set, the file wins over the NATS config consumer and
a warning is logged. If `PROXYMA_NATS_URL` is also unset, the proxy runs standalone: config comes from the file,
bans start empty, and logs go to stdout only.

## 8. The org config document

### 8.1 Envelope

What travels over NATS, and what the development file must contain, is the envelope:

```json
{
  "version": 7,
  "schema_version": 1,
  "config": {}
}
```

| Field | Meaning |
|---|---|
| `version` | Monotonic per org. Used to ignore old messages and recover lost acks. |
| `schema_version` | Schema version. The proxy supports `1` and rejects newer values. |
| `config` | The document described in [`../../docs/proxy-config.md`](../../docs/proxy-config.md). |

A bare config document is not accepted. The envelope is the contract for both NATS and the development file.

### 8.2 Schema

The machine-readable schema will live at `proxy/schema/config.schema.json` and is the executable version of the
documentation. It rejects unknown fields with `additionalProperties: false`.

The proxy validates in this order:

1. Envelope shape and payload size.
2. JSON Schema: types, required fields, ranges, enums, unknown fields.
3. Typed decode with serde.
4. Semantic checks: unique route IDs, CIDR parsing, hex sequence length, upstream URL policy.
5. Compilation into the immutable runtime config.

Validation collects every problem it finds. Each problem has a JSON Pointer into the config document.

### 8.3 Rejection format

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
envelope field in the message.

### 8.4 Version rules

| Incoming version | Behaviour |
|---|---|
| Lower than current | Ignore. JetStream-ack only; no app-level ack. |
| Equal to current | Re-publish `applied`. This recovers a lost ack. |
| Higher than current | Validate, compile, swap, publish `applied` or `rejected`. |

If several versions are queued, only the highest is compiled. Older versions are JetStream-acked but do not
receive an app-level ack.

### 8.5 Defaults

Optional fields have the defaults documented in
[`../../docs/proxy-config.md`](../../docs/proxy-config.md). A new organisation starts with the safe default
config from that document: no routes, detection in `log` mode, and auto-block off.

The proxy applies the documented defaults while decoding omitted optional fields, then validates the complete
result. The backend should send explicit values for the new-org defaults so the dashboard and proxy agree on what
is running.

## 9. Development config file

For M2 development, `PROXYMA_CONFIG_FILE` points at a JSON file containing the same envelope:

```json
{
  "version": 1,
  "schema_version": 1,
  "config": {
    "routes": [
      {
        "id": "local",
        "match": { "path_prefix": "/" },
        "upstream": { "url": "http://127.0.0.1:3000" }
      }
    ],
    "detection": { "enabled": false },
    "auto_block": { "enabled": false }
  }
}
```

Behaviour:

- The file is read at startup and validated exactly like a NATS config.
- `SIGHUP` re-reads the file and applies it if the version is higher than the current one. Bump `version` to
  reload. Same-version reloads follow the normal equal-version rule and re-apply nothing.
- Config acks are not published in file mode, because there is no backend to receive them. Validation results
  go to the operational log.
- If NATS is configured, logs, heartbeats and KV bans still use it. If not, the proxy runs without NATS, with
  an empty ban set.
- File mode is for development only. The backend never sets `PROXYMA_CONFIG_FILE`.

With the rewrite enabled, `localhost` and loopback upstreams are rewritten to `host.docker.internal`. When
running the proxy directly on the host, set `PROXYMA_REWRITE_LOCALHOST=false` or point
`PROXYMA_HOST_GATEWAY` at `127.0.0.1`.

## 10. Minimal production environment

```bash
PROXYMA_ORG_ID=00000000-0000-0000-0000-000000000000
PROXYMA_NATS_URL=nats://nats:4222
PROXYMA_NATS_CREDS_FILE=/run/secrets/nats.creds
PROXYMA_LISTEN_ADDR=0.0.0.0:8080
PROXYMA_ALLOW_PRIVATE_UPSTREAMS=true
PROXYMA_UPSTREAM_DENY=backend:8080,nats:4222,postgres:5432,clickhouse:8123
PROXYMA_LOG_FORMAT=json
```

The backend adds the org ID, credentials and deny list; a user cannot influence them.

## 11. Secrets

- Prefer `PROXYMA_NATS_CREDS_FILE` over inline credentials.
- Do not put credentials in `PROXYMA_NATS_URL`.
- The proxy never logs credentials, tokens or request bodies.
- Inline credentials are wrapped so they do not appear in `Debug` output.
- Error messages name the missing or invalid setting, not its secret value.
