# NATS contract

> Status: design stage. This is the interface between the backend and the Rust proxy. It is a contract: changing a
> subject, consumer name or payload field changes both sides. Product-level context is in
> [`../../docs/architecture.md`](../../docs/architecture.md#8-nats-subject-layout); this document records the exact
> proxy-side behaviour.

## 1. Purpose

The backend and proxy communicate only through NATS. The proxy:

- reads config from a backend-provisioned durable consumer;
- publishes config acknowledgements, request logs, heartbeats and automatic-ban events;
- reads and watches the `BANS` KV bucket for its own organisation.

The proxy never publishes to `org.<id>.config`, never writes to `BANS`, and never touches another organisation's
subjects.

All subject names use the organisation ID from `PROXYMA_ORG_ID`. The org ID is a UUID. The proxy validates it at
startup and refuses to start if it contains characters that could break subject construction.

## 2. Connection and credentials

| Setting | Environment variable | Notes |
|---|---|---|
| Server URL | `PROXYMA_NATS_URL` | Required in production. `nats://` or `tls://`. |
| Credentials file | `PROXYMA_NATS_CREDS_FILE` | Preferred. The backend mounts it on `tmpfs`. |
| Inline credentials | `PROXYMA_NATS_CREDS` | Development fallback only. Never logged. |
| CA file | `PROXYMA_NATS_CA_FILE` | Optional, for a private CA. |
| Require TLS | `PROXYMA_NATS_TLS_REQUIRED` | Default `false` for local installs. |
| Inbox prefix | `PROXYMA_INBOX_PREFIX` | Default `_INBOX.<org_id>`. Required for isolation. |
| Config consumer | `PROXYMA_CONFIG_CONSUMER` | Default `config_<org_id>`. |

The proxy uses `async-nats` with JetStream and rustls. Credentials are read once at startup. If inline credentials
are used, they are wrapped so they cannot appear in `Debug` output or logs.

## 3. Subjects

| Subject | Direction | Persistence | Purpose |
|---|---|---|---|
| `org.<id>.config` | Backend → Proxy | `CONFIG` stream, last message per subject | Config updates |
| `org.<id>.config.ack` | Proxy → Backend | `ACKS` stream, short retention | Applied/rejected confirmation |
| `org.<id>.logs` | Proxy → Backend | `LOGS` stream, limits-based | Request log entries |
| `org.<id>.heartbeat` | Proxy → Backend | Plain NATS | Liveness signal |
| `org.<id>.events.ban` | Proxy → Backend | `EVENTS` stream, limits-based | Automatic-ban report |
| `BANS` KV, key `<org_id>.<ip>` | Backend writes, proxy reads/watches | JetStream KV | Current bans |

### 3.1 Streams

| Stream | Subjects | Retention |
|---|---|---|
| `CONFIG` | `org.*.config` | Maximum 1 message per subject, so the latest config is always retained |
| `ACKS` | `org.*.config.ack` | Short, by age |
| `LOGS` | `org.*.logs` | Limits-based, enough to survive a backend outage |
| `EVENTS` | `org.*.events.ban` | Limits-based |

The `CONFIG` stream must be created with `allow_direct: true`, because the proxy uses the subject-appended
Direct Get API to read the latest config on startup.

### 3.2 Proxy permissions

The proxy's NATS user is scoped to its own org:

| Permission | Subjects |
|---|---|
| Publish | `org.<id>.config.ack`, `org.<id>.logs`, `org.<id>.heartbeat`, `org.<id>.events.ban` |
| Subscribe | `org.<id>.config` |
| KV read/watch | `$KV.BANS.<id>.>` |
| Inbox | `_INBOX.<id>.>` |
| JetStream API | Bind/consume/ack its own config consumer, `$JS.API.DIRECT.GET.CONFIG.<id>.config`, read its own KV keys, and publish acks/events |

The proxy must not be able to read another org's config, logs or KV keys. The backend enforces this with per-org
NATS credentials; the proxy assumes the permissions are correct and never constructs a subject for another org.

## 4. Config delivery

### 4.1 The durable consumer

The **backend creates the consumer per organisation**, before starting the container. The proxy only binds to it.

| Consumer field | Value |
|---|---|
| Stream | `CONFIG` |
| Name | `config_<org_id>` (override with `PROXYMA_CONFIG_CONSUMER`) |
| Durable | Yes |
| Filter subject | `org.<id>.config` |
| Deliver policy | `last_per_subject` |
| Ack policy | `explicit` |
| Ack wait | 30 seconds |
| Max ack pending | 1 |
| Max deliver | 10 |
| Replay policy | `instant` |

The proxy binds by name. If the consumer does not exist, the proxy logs a clear error, does not start the
listener, and retries. It does not create the consumer itself; that would weaken the permission model and hide a
backend lifecycle bug.

`last_per_subject` gives a first-start proxy the current config even if the backend published it before the
container booted.

### 4.2 Fetching the latest config on restart

A durable consumer's ack state survives proxy restarts. If a previous proxy incarnation already acknowledged
config v7, a restarted proxy that only binds to the consumer will not receive v7 again. It needs a way to read
the retained latest config on every start.

The startup sequence is therefore:

1. Bind to the durable consumer.
2. Fetch the latest retained message for `org.<id>.config` with a **subject-scoped** JetStream read.
3. Apply it if its version is newer than the current one (normally the current one is empty at startup).
4. Start consuming updates from the durable consumer.
5. Deduplicate by version, so the startup fetch and the consumer can overlap safely.

If the startup read fails, the proxy retries and does not start the listener. It must never serve with an empty or
stale-by-omission config just because a previous incarnation already acknowledged the latest message.

The preferred mechanism is NATS direct get with the subject appended to the API subject:
`$JS.API.DIRECT.GET.CONFIG.org.<id>.config`. This is the subject-appended form of the Direct Get API, which exists
specifically so that NATS permissions can restrict a client to specific subjects inside a stream. The `CONFIG`
stream must be created with `allow_direct: true`.

The important property is that the permission is **scoped to this org's config subject**; a proxy must not be
able to request another org's config by changing a payload field. The subject-appended form gives that property;
the JSON-payload form (`$JS.API.DIRECT.GET.CONFIG` with `last_by_subj`) does not.

Direct Get may answer from a replica and is therefore eventually consistent on a replicated stream. The local
Proxyma deployment uses a single NATS server, where this is not an issue. If replication is added later, the
startup read should move to a leader-coherent path or a per-start consumer.

If the deployed NATS version or permission model cannot provide a subject-scoped read, the fallback is a
short-lived ephemeral consumer with `deliver_policy = last_per_subject`, created by the proxy with a name scoped
to its org (for example `config_boot_<org_id>_<random>`), read once and deleted. This requires a consumer-create
permission scoped by consumer name, and is less preferred because it adds a write permission to the proxy.

### 4.3 Envelope

Every config message is:

```json
{
  "version": 7,
  "schema_version": 1,
  "config": {}
}
```

| Field | Type | Meaning |
|---|---|---|
| `version` | unsigned integer | Monotonic per org. The proxy compares it with the version it is running. |
| `schema_version` | unsigned integer | Version of the config schema. The proxy supports `1` and rejects newer values. |
| `config` | object | The document described in [`../../docs/proxy-config.md`](../../docs/proxy-config.md). |

The proxy validates the whole message. A config that fails validation is rejected as a whole; the running config
is never partially replaced. Unknown fields are rejected.

The maximum accepted config payload is `PROXYMA_MAX_CONFIG_BYTES`, default 1 MiB. Larger messages are rejected
without parsing.

### 4.4 Acknowledgements

After applying or rejecting a config, the proxy publishes to `org.<id>.config.ack`:

```json
{
  "version": 7,
  "status": "applied"
}
```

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

| Field | Notes |
|---|---|
| `version` | Echoes the config version. Required. |
| `status` | `applied` or `rejected`. |
| `errors` | Present only when `status` is `rejected`. Each entry has a JSON Pointer `path` and a human-readable `message`. |

`path` points into the **config document**, not the envelope. For example, `/routes/1/upstream/url` refers to
`config.routes[1].upstream.url`. Envelope-level failures, such as an unsupported `schema_version`, use the empty
pointer `""` and name the envelope field in the message.

Ack publishing uses JetStream publish with ack and retry. If the ack cannot be published, the config is still
applied locally. The backend's retry job republishes the same version; the proxy then re-publishes the `applied`
ack. This is why equal versions are acknowledged rather than ignored.

### 4.5 Version rules

| Incoming version | JetStream ack | App-level ack | Action |
|---|---|---|---|
| Lower than current | Yes | No | Ignore; the running config is already newer. |
| Equal to current | Yes | Yes, `applied` | Re-ack to recover a lost ack. |
| Higher than current | Yes, after apply/reject | Yes, `applied` or `rejected` | Validate, compile, swap, then ack. |

The JetStream ack and the app-level ack are separate. The JetStream ack tells NATS the message was processed; the
app-level ack tells the backend which config version is actually running.

### 4.6 Latest wins

If several config messages are queued, the updater drains the queue and compiles only the highest version. It
JetStream-acks every message it read, but publishes an app-level ack only for the version it applied or rejected.
Older versions do not need an app-level ack because the backend tracks the latest version, not every
intermediate one.

### 4.7 Rejection format

The proxy returns every validation problem it found, each with a JSON Pointer. Examples:

```json
{
  "version": 8,
  "status": "rejected",
  "errors": [
    { "path": "/routes/0/id", "message": "route id must match [A-Za-z0-9_-]{1,64}" },
    { "path": "/trusted_ips/2", "message": "must be a valid IP address or CIDR range" },
    { "path": "/auto_block/rules/0/ban_seconds", "message": "must be between 1 and 2592000, or null" }
  ]
}
```

A rejected config never replaces the last good config.

### 4.8 Backend ack consumer (implementation detail)

The backend consumes `org.*.config.ack` through a durable push consumer named `backend_acks` on the `ACKS` stream:

| Consumer field | Value |
|---|---|
| Stream | `ACKS` |
| Durable/name | `backend_acks` |
| Filter subject | `org.*.config.ack` |
| Deliver policy | `new` |
| Ack policy | `explicit` |
| Ack wait | 30 seconds |

The backend validates the subject org UUID, size (8 KiB), strict UTF-8 JSON (no duplicate keys/trailing tokens), `version` (positive integer), `status` (`applied`/`rejected`) and rejection `errors` shape before updating PostgreSQL. Malformed acks are acked and dropped. A handler exception leaves the message unacked for redelivery. Applied/rejected state changes publish a live `config_status` SSE event; equal/repeated acks that do not change stored state are idempotent and publish nothing. An applied ack for `version <= latest_version` advances both `published_version` and `applied_version`, even if the backend's post-publish `published_version` update has not committed yet; this prevents a fast proxy ack from being discarded. `version > latest_version` and older versions are ignored. This consumer does not change the proxy's publish contract above.

## 5. Heartbeat

The proxy publishes a heartbeat on `org.<id>.heartbeat` every `PROXYMA_HEARTBEAT_INTERVAL` (default 5 seconds):

```json
{
  "config_version": 7,
  "uptime_seconds": 123
}
```

- It is a plain NATS publish, not JetStream; no persistence is needed.
- It is best-effort. A missed heartbeat is normal during a NATS outage.
- The backend marks the org `OFFLINE` after several missed intervals.
- The backend treats the payload as untrusted and validates it.
- The reported `config_version` is bounded by the latest saved config version. If it is newer than the backend's stored `applied_version`, the backend advances `published_version`/`applied_version` to it and clears any rejection for that version; this reconciles state if an ack was lost. It never moves state backwards or beyond `latest_version`.

Heartbeats start only after the proxy has loaded config and bans and started serving traffic.

## 6. Request logs

### 6.1 Entry

```json
{
  "id": "01JA7Y6Z8K5Q3V4M2N1P0R9S8T",
  "org_id": "b7a1e2d4-...",
  "timestamp": "2026-10-18T14:35:12.482Z",
  "client_ip": "198.51.100.23",
  "method": "GET",
  "path": "/api/users",
  "status": 200,
  "upstream": "users-api",
  "latency_ms": 18,
  "action": "allowed",
  "rule": "",
  "config_version": 7
}
```

| Field | Type | Notes |
|---|---|---|
| `id` | string | ULID, time-ordered. |
| `org_id` | string | Included for completeness. The backend derives the org from the subject and ignores this field. |
| `timestamp` | string | RFC3339 with milliseconds, UTC. |
| `client_ip` | string | The IP used for ban, rate-limit and detection decisions. |
| `method` | string | HTTP method. |
| `path` | string | Path only. The query string is never logged. |
| `status` | integer | HTTP status returned to the client. |
| `upstream` | string | Matching route `id`, or empty if no route matched. |
| `latency_ms` | integer | Time to upstream response headers; time to the local response for bans, rate limits and missing routes. |
| `action` | string | `allowed`, `rate_limited`, `blocked` or `malicious`. |
| `rule` | string | Detection set/sequence name, `rate_limit_exceeded`, `ban`, `body_limit`, or empty. |
| `config_version` | integer | Config version that handled the request. |

Field limits are enforced by the proxy before publishing: path 2048, rule 128, upstream 64, method 16, client IP
45, and a total JSON entry of 8 KiB. Longer values are truncated. Bodies, header values and query strings are
never included.

`404`, `502` and `504` responses are logged as `allowed`, because the API's action enum has no better value. The
status carries the detail.

### 6.2 Delivery

- Logs are at-least-once while they are in NATS. Duplicates are possible and acceptable.
- The request path sends entries to a bounded channel. A publisher task batches and publishes them.
- If the channel is full, entries are dropped and a warning is logged. Logs are best-effort; the proxy must not
  block requests or grow without bound when NATS is down.
- On reconnect and shutdown, the publisher flushes what it can.

The backend validates every field again and must not trust the payload's `org_id`.

### 6.3 Backend log consumer (implementation detail)

The backend consumes `org.*.logs` through a durable push consumer named `backend_logs` on the `LOGS` stream:

| Consumer field | Value |
|---|---|
| Stream | `LOGS` |
| Durable/name | `backend_logs` |
| Filter subject | `org.*.logs` |
| Deliver policy | `all` (so entries retained during a backend restart are delivered) |
| Ack policy | `explicit` |
| Ack wait | 30 seconds |

The org is always derived from the subject's lowercase UUID; payload `org_id` is ignored. Each entry is validated again by the backend: raw size ≤ 8 KiB, strict UTF-8, strict JSON with no duplicate keys or trailing tokens, only known fields, required field types/limits (id `[A-Za-z0-9_-]{1,64}`, timestamp parseable, literal client IP, non-empty method ≤16 code points, path ≤2048, status 100–599, upstream ≤64, latency ≥0, action enum, rule ≤128, config version ≥0). The normalized live event delivered over SSE omits `org_id` and uses the log `id` as the SSE event id. The backend **always** JetStream-acks the message after handling, even when the payload is malformed/poison or the handler throws, so bad entries are dropped rather than blocking the consumer. M1 has no ClickHouse history consumer yet; the proxy's publish behaviour is unchanged.

## 7. Bans

### 7.1 Ban record

The value stored in KV and published in a ban event is the same shape as the backend API:

```json
{
  "ip": "198.51.100.23",
  "source": "auto",
  "reason": "10 rate_limit_exceeded violations in 60s",
  "rule": "rate_limit_exceeded",
  "created_by": null,
  "created_at": "2026-10-18T12:00:00Z",
  "expires_at": "2026-10-18T12:15:00Z"
}
```

| Field | Notes |
|---|---|
| `ip` | A single IPv4 or IPv6 address. CIDR bans are not in the MVP. |
| `source` | `auto` or `manual`. |
| `reason` | Human-readable reason. |
| `rule` | Triggering rule, for example `rate_limit_exceeded` or `malicious_request`. |
| `created_by` | User ID for a manual ban, `null` for an automatic one. |
| `created_at` | RFC3339 timestamp. |
| `expires_at` | RFC3339 timestamp, or `null` for a permanent ban. |

The proxy validates the record before using it. A malformed record is ignored and logged; it never becomes a ban.

### 7.2 KV keys

The `BANS` bucket key is:

```text
<org_id>.<ip>
```

Colons in the IP are replaced with underscores, so an IPv6 address such as `2001:db8::1` becomes
`2001_db8__1`. IPv4 dots are left as they are.

Example:

```text
b7a1e2d4-....198.51.100.23
b7a1e2d4-....2001_db8__1
```

The proxy only reads and watches keys with its own `<org_id>.` prefix. The record's `ip` field is the source of
truth for the address; the key is used for mapping KV updates to entries.

### 7.3 Startup load

Before serving traffic, the proxy loads every active ban for its org from `BANS`:

1. Read all keys with the `<org_id>.` prefix.
2. Parse and validate each record.
3. Drop entries whose `expires_at` has passed.
4. Build the in-memory ban set.
5. Start watching the bucket for changes.

A proxy that cannot load its bans must not serve traffic. An empty ban set is only valid after a successful read.

### 7.4 Automatic-ban events

When an auto-block rule triggers, the proxy:

1. Adds the ban to the in-memory set immediately.
2. Publishes the ban record to `org.<id>.events.ban` using JetStream publish with ack and retry.
3. Logs the blocked request as `action = blocked`.

If the backend is down, the ban stays enforced and the event waits in the proxy's retry queue. The backend
deduplicates an event for an IP that already has an active ban, then writes the record to `BANS`.

The proxy enforces the documented cap of 10,000 active bans per org. At the cap, auto-block stops creating new
bans and logs a warning. Manual bans delivered by the backend are still applied; the backend owns the API-level
cap check.

### 7.5 Expiry

The proxy checks `expires_at` on every lookup, so an expired ban stops applying at the right moment even if no
sweep has run. A background sweep removes expired entries every `PROXYMA_BAN_SWEEP_INTERVAL` (default 60
seconds).

### 7.6 Reconnect and resync

The ban set must be resynced after a NATS reconnect, but it must not discard automatic bans that are still local
and not yet persisted by the backend.

The rule is:

- Apply KV history/watch events **onto the existing set**. A `Put` upserts; a `Delete` or `Purge` removes.
- Do not replace the whole set with a fresh read.
- A local automatic ban that has no KV event stays in place. It is either not yet persisted or deliberately
  still pending.
- A KV delete removes the entry even if it was originally local, because a manual unban wins.
- If the KV history is unavailable or trimmed, upsert the current keys and keep the existing set. Over-banning
  is safer than unbanning an attacker; the next full restart will rebuild from KV.

This preserves the documented restart gap: if the proxy restarts before the backend persists a fresh automatic
ban, that ban is not in KV and is lost until the backend catches up. The event itself is not lost.

## 8. Reconnect behaviour

| Situation | Proxy behaviour |
|---|---|
| NATS disconnects after startup | Keep serving the current config and bans. Buffer logs up to the bound, then drop. Retry in the background. |
| NATS reconnects | Re-bind the config consumer, fetch the latest config, compare versions, and re-ack if equal. Resync bans as in section 7.6. Resume heartbeats. Flush logs. |
| NATS unavailable at startup | Retry with backoff. Do not start the listener. |
| Config consumer missing | Fail startup and retry. The backend owns the consumer. |
| BANS watch fails | Keep enforcing the in-memory set. Recreate the watch and resync on reconnect. |
| Ack publish fails | Retry with backoff. The config remains applied locally. |
| Ban event publish fails | Retry with backoff. The ban remains enforced locally. |

## 9. Payload limits

| Payload | Maximum | Behaviour on excess |
|---|---|---|
| Config envelope | 1 MiB (`PROXYMA_MAX_CONFIG_BYTES`) | Reject with an envelope-level error. |
| Config ack | 8 KiB | Truncate the error list and log a warning. |
| Log entry | 8 KiB | Truncate fields; drop the entry if it still does not fit. |
| Heartbeat | 256 bytes | Must fit; a larger payload is a bug. |
| Ban record | 1 KiB | Ignore the record and log a warning. |

All payloads are UTF-8 JSON. The proxy rejects invalid UTF-8 and malformed JSON without panicking. The NATS
server's `max_payload` must be at least as large as `PROXYMA_MAX_CONFIG_BYTES`, plus room for protocol overhead.

## 10. Compatibility

- Subject names, consumer names, KV key encoding and JSON field names are part of this contract.
- `schema_version` starts at `1`. Adding an optional field with a default does not bump it. Renaming, removing
  or changing the meaning of a field does.
- A proxy that sees a `schema_version` newer than it understands rejects the config rather than guessing.
- The backend and proxy must change this document together when the contract changes.

## 11. Example flows

### 11.1 First start

```mermaid
sequenceDiagram
    participant BE as Backend
    participant N as NATS
    participant PX as Proxy

    BE->>N: create durable consumer config_ORG_ID
    BE->>N: publish config v1 to org.ORG_ID.config
    BE->>PX: start container
    PX->>N: connect with org credentials
    PX->>N: bind consumer config_ORG_ID
    PX->>N: read latest config v1 (subject-scoped)
    PX->>PX: validate + compile + apply
    PX->>N: publish ack {v1, applied}
    PX->>N: load BANS KV
    PX->>PX: start listener
    PX->>N: heartbeat
```

### 11.2 Config update

```mermaid
sequenceDiagram
    participant BE as Backend
    participant N as NATS
    participant PX as Proxy

    BE->>N: publish config v2
    N->>PX: deliver v2 from durable consumer
    PX->>PX: validate + compile v2
    alt valid
        PX->>PX: ArcSwap.store(v2)
        PX->>N: JetStream ack
        PX->>N: publish ack {v2, applied}
    else invalid
        PX->>N: JetStream ack
        PX->>N: publish ack {v2, rejected, errors}
    end
```

### 11.3 Automatic ban

```mermaid
sequenceDiagram
    participant PX as Proxy
    participant N as NATS
    participant BE as Backend

    PX->>PX: threshold reached
    PX->>PX: add IP to in-memory ban set
    PX->>N: publish org.ORG_ID.events.ban
    N-->>BE: deliver event
    BE->>BE: persist ban in PostgreSQL
    BE->>N: put record in BANS KV
    N-->>PX: KV put
    PX->>PX: upsert (already known)
```
