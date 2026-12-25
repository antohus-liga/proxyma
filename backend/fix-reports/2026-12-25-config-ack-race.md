# Config ack race and applied-state reconciliation — 2026-12-25

This records a fix for a live-test finding where a newly applied config showed
as running in the overview but stayed `pending` in the config editor. It covers
the root cause, the backend changes, tests, verification and deployment notes.

| | |
|---|---|
| **Date** | 2026-12-25 |
| **Scope** | Backend config ack/heartbeat handling, docs |
| **Symptom** | Overview reported `running_config_version = 5`, but `GET /config` returned `status = pending` with `applied_version = 4` even after refreshing |
| **Root cause** | Fast proxy ack arrived before `markPublished` committed, so `recordApplied` rejected it and the ack consumer still acked the message |
| **New migration** | None |

## Why

During a live test with an organisation on config v5:

- `organisations.running_config_version = 5` and `state = ONLINE`.
- `org_config_state` had `latest_version = 5`, `published_version = 5`, but
  `applied_version = 4`.
- The proxy log showed v5 applied and an ack published.
- The NATS `ACKS` stream held the correct
  `{"version":5,"status":"applied"}` message and the `backend_acks` durable
  consumer had delivered and acked it with `num_ack_pending = 0`.

The ack was therefore delivered and acknowledged, but its database effect was
lost.

## Root cause

`OrgProvisioner.publishPendingConfigLocked()` does:

1. `controlPlane.publishConfig(...)` — publishes the envelope to JetStream.
2. `organisations.markPublished(orgId, version, ...)` — records
   `published_version` in PostgreSQL.

The local proxy can consume, apply and publish its ack within roughly a
millisecond of the JetStream publish. If the ack reaches the backend before
`markPublished()` commits, `ProxyStatusHandler.handleAck()` calls
`recordApplied()`, whose `WHERE` clause required:

```sql
:version <= published_version
```

`published_version` is still the previous version at that moment, so zero rows
are updated and `recordApplied()` returns `false`. `NatsProxyControlPlane` sees
no exception and still calls `message.ack()`, permanently consuming the ack.
`markPublished()` then sets `published_version` to the new version, but nothing
replays the lost ack.

Later heartbeats advance `organisations.running_config_version` to the version
the proxy is actually running (v5), producing the contradictory UI state:
overview says v5 is running, while `GET /config` derives `pending` from the
stale `org_config_state.applied_version = 4`.

## Changes

### 1. Race-safe applied acknowledgements

`OrganisationRepository.recordApplied()` no longer requires
`published_version` to already cover the acked version. An applied ack is
accepted when `version <= latest_version`, and advances both versions in the
same update:

```sql
UPDATE org_config_state
SET applied_version = GREATEST(COALESCE(applied_version, 0), :version),
    published_version = GREATEST(COALESCE(published_version, 0), :version),
    updated_at = :now
WHERE org_id = :orgId
  AND :version <= latest_version
  AND (applied_version IS NULL OR applied_version < :version)
```

An ack for a version from the proxy proves the config was delivered, so
advancing `published_version` there is safe. Versions above `latest_version`
and versions older than `applied_version` remain ignored. The subsequent
`markPublished()` call becomes a harmless no-op.

### 2. Heartbeat reconciliation for lost acks

`OrganisationRepository.recordHeartbeat()` now runs in a transaction and, when
the heartbeat's validated `config_version` is within `latest_version` and newer
than `applied_version`:

- advances `applied_version` and `published_version` to that version;
- clears `rejected_at`/`rejection` on that config version;
- keeps `running_config_version` bounded the same way.

`ProxyStatusHandler.handleHeartbeat()` publishes a `config_status` `applied`
live event when this reconciliation changes `applied_version`. This repairs a
lost ack automatically within one heartbeat interval and updates an open
dashboard without a manual refresh.

Rejected newer configs are safe: a proxy that rejected v5 keeps heartbeating
its previous running version, so the heartbeat does not clear the rejection.
Malformed or out-of-range heartbeats (`config_version > latest_version`) are
still ignored.

### Files touched

- `backend/src/main/kotlin/org/proxyma/backend/organisation/OrganisationRepository.kt`
  — race-safe `recordApplied`, transactional/healing `recordHeartbeat`.
- `backend/src/main/kotlin/org/proxyma/backend/proxy/ProxyStatusHandler.kt` —
  emits `config_status` when a heartbeat reconciles a missed ack.
- `backend/src/test/kotlin/org/proxyma/backend/ProxyStatusHandlerIntegrationTest.kt`
  — regression tests for the race and heartbeat healing.
- `backend/src/test/kotlin/org/proxyma/backend/ConfigApiIntegrationTest.kt` —
  verifies `GET /config` reports `applied` after heartbeat healing.
- `docs/architecture.md`, `docs/proxyma-security.md`,
  `proxy/docs/nats-contract.md` — documented the ack race and heartbeat
  reconciliation.

## Tests

New/updated backend integration tests:

- `an applied ack advances published version when publish marking lags` —
  state at `latest=5, published=4, applied=4`; ack v5 sets both to 5, updates
  `running_config_version`, emits `config_status`, and a later
  `markPublished(5)` is a no-op.
- `heartbeat repairs a missed ack and emits config status` — state at
  `latest=5, published=5, applied=4`, running v5; heartbeat 5 heals applied,
  emits one `config_status`, and repeats emit nothing.
- `older heartbeats do not clear a rejected newer config` — heartbeat at the
  running version leaves a newer rejected config untouched.
- `heartbeats trust only the subject org and require a bounded valid payload` —
  now also asserts heartbeat reconciliation advances applied state and ignores
  versions above `latest_version` and older versions.
- `heartbeat heals a missed applied ack so get config reports applied` — HTTP
  `GET /config` returns `status = applied` after a heartbeat heals a lost ack.

## Verification

```sh
cd backend
./gradlew test --console=plain
```

Targeted verification:

```sh
./gradlew test --tests 'org.proxyma.backend.ProxyStatusHandlerIntegrationTest' --console=plain
./gradlew test --tests 'org.proxyma.backend.ConfigApiIntegrationTest' --console=plain
```

## Deployment note and live recovery

The existing running backend process must be restarted to load the new classes.
No migration is required. After restart, the next heartbeat from the proxy
(within about 5 seconds) should move the currently stuck organisation from
`applied_version = 4` to `5`, clear any rejection on v5, and emit
`config_status`; the editor then shows **Applied** without restarting the proxy.

As an immediate workaround before the backend restart, restarting the proxy
container also re-fetches the latest config and republishes an equal-version
`applied` ack, which the existing code accepts once `published_version` is
already up to date.

## Residual risk

- Heartbeats are plain NATS publishes and are less durable than acks, but they
  are already used as liveness/version proof. They are validated, bounded by
  `latest_version`, and cannot regress state or clear a rejection for a version
  the proxy is not reporting as running.
- A compromised proxy credential could still lie about applying a config
  version up to `latest_version` (as it could through the ack subject); the
  subject-derived org boundary and payload validation remain in place, and
  per-org NATS credentials remain M3 work.
