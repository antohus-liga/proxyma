# Backend API black-box test report — 2026-12-25

Live black-box QA of the Proxyma backend, org/proxy control path, proxy data
plane, live SSE stream, platform-admin API and operator CLI. Testing used only
HTTP requests (`curl`, `requests`, `http.client`), the running backend CLI and
the live proxy containers; no test suite, browser or frontend was used and no
application code was modified.

| | |
|---|---|
| **Date** | 2026-12-25 |
| **Scope** | Backend auth/users/orgs/config, proxy routing/detection/limits/auto-ban, SSE, platform admin, operator CLI, validation, robustness, concurrency/load |
| **Target** | `http://localhost:8080` (backend) + QA Lab proxy `http://192.168.1.86:20001` + `skibidi` proxy `http://192.168.1.86:20000` |
| **Repository point** | Branch `qa/2026-12-25-test-report` from `ade564d`; this report and the test log are the only committed files |
| **Test log** | [`../TEST_LOG.md`](../TEST_LOG.md) |
| **Result** | Core behaviour passes. 6 open findings (1 High, 2 Medium, 3 Low); no auth bypass, secret/config/log leak or race corruption found |
| **Raw check records** | 560: 442 PASS, 59 FAIL, 33 OBSERVATION, 26 INFO (25 FAIL records are harness/expectation artifacts and were corrected or retested; 34 FAIL records document the open findings) |

## Findings summary

| ID | Severity | Status | Finding |
|---|---|---|---|
| F1 | **High** | Open | Built-in `sql_injection` detection matches ordinary `Accept: */*` headers, flagging normal clients as malicious (blocked with `action=block`, logged as malicious with the default `action=log`) |
| F2 | **Medium** | Open | Unhandled Spring MVC method/content-type/Accept errors return `500 INTERNAL_ERROR` instead of `405`/`415`/`406` `problem+json` |
| F3 | **Medium** | Open | Missing required JSON fields return `400 MALFORMED_REQUEST` ("The request body could not be read.") instead of the documented `422 VALIDATION_FAILED` with field errors |
| F4 | **Low** | Open | Admin list/search edge cases return wrong errors: out-of-range `limit` is `422` with internal DTO paths; `%00` in `q`/`action` is `409 CONFLICT` |
| F5 | **Low** | Open | Config precondition edge cases: unquoted `If-Match: <n>` accepted, quoted lists containing the current version rejected, and `timeout_ms: 3000.0` rejected despite documented canonical number-spelling equality |
| F6 | **Low** | Open | Access tokens stay valid for a 60-second grace window past JWT `exp` (undocumented; consistent with Spring Security's default clock skew) |

All findings are left open: this task was QA only, with application changes
explicitly deferred until the report is acknowledged.

---

## F1 — High — `sql_injection` false positive on `Accept: */*`

**Affected:** proxy malicious-request detection when built-in `sql_injection`
is enabled and `detection.inspect` includes `headers` (the new-org defaults are
`sql_injection: true`, `inspect: ["path","query","headers","body"]`,
`action: "log"`).

**Expected:** a benign request with standard client headers is allowed in block
mode, or logged as `allowed` in log mode.

**Actual:** any inspected header containing the two bytes `/*` triggers the
built-in `sql_injection` rule. The near-universal HTTP header
`Accept: */*` therefore matches. With `detection.action=block` the request is
`403 Forbidden`; in the default new-org `action=log` mode the same request is
recorded as `action=malicious` / rule `sql_injection`.

Reproduced against QA Lab with `sql_injection=true`, `inspect` including
`headers`, and `action=block`:

| Request to proxy `/echo` | Status |
|---|---|
| no `Accept` header (minimal request) | `200` |
| `Accept: application/json` | `200` |
| `Accept: */*` | `403 Forbidden` |
| browser-style `Accept: text/html,...,*/*;q=0.8` | `403 Forbidden` |
| `X-Test: /*` | `403 Forbidden` |
| with `headers` not in `inspect`: benign query | `200` (and `1 OR 1=1` still `403`) |

This was also the cause of the first proxy integration failures: a dead
upstream, a marker beyond `max_body_bytes`, a 2/min route-limit check and an
ASCII `deadbeef` check all returned `403` on normal requests until
`sql_injection` was disabled or `Accept: */*` was avoided. After retesting they
behaved correctly (e.g. dead upstream `502`, route limit `200,200,429`).

**Impact:** default new orgs will mark ordinary curl, `requests`, browser and
service clients as malicious in logs/SSE; operators enabling block mode break
normal clients; an enabled `malicious_request` auto-block rule can ban normal
clients rapidly. **Root-cause pointer:** the SQL-injection fragment list
includes bare `/*` and matching is applied to inspected headers as well as
paths/queries/bodies.

**Workaround used during the rest of QA:** QA Lab's final config v25 has
`sql_injection=false` (with `action=block`); the finding was reproduced before
toggling it.

---

## F2 — Medium — Unhandled MVC errors become `500 INTERNAL_ERROR`

**Affected:** backend error handling for unsupported HTTP methods, unsupported
or missing `Content-Type`, and unmet `Accept`.

**Expected:** `405 METHOD_NOT_ALLOWED`, `415 UNSUPPORTED_MEDIA_TYPE` or `406
NOT_ACCEPTABLE` in the standard `problem+json` shape (and never a `500` for
client input). **Actual:** `500` with:

```json
{"type":"about:blank","title":"Internal Server Error","status":500,
 "detail":"Something went wrong.","instance":"/api/v1/...","code":"INTERNAL_ERROR"}
```

Verified with a valid access token unless noted:

- **Method mismatch** → `500 INTERNAL_ERROR` on `PATCH`/`DELETE
  /api/v1/orgs/{id}`, `POST /api/v1/orgs/{id}/stream`, `GET
  /api/v1/orgs/{id}/stream/ticket`, `DELETE /api/v1/users/me`, `POST
  /api/v1/admin/stats`, `PUT /api/v1/orgs/{id}/config/validate`, `GET
  /api/v1/auth/login`, `DELETE /api/v1/orgs`, `PUT /api/v1/users/me/password`.
- **Content-Type** → `POST /api/v1/auth/login` with a JSON body and
  `Content-Type: text/plain`, `application/x-www-form-urlencoded`, or no
  `Content-Type` at all → `500 INTERNAL_ERROR`.
- **Accept** → `GET /api/v1/users/me` with `Accept: application/xml` → `500
  INTERNAL_ERROR`.

Notes:

- `OPTIONS /api/v1/users/me` with a valid token auto-answers `200` with
  `Allow: GET,HEAD,PATCH,OPTIONS`; this is correct Spring behaviour and not a
  defect.
- No stack trace or internal detail leaked; unauthenticated method mismatch
  still returns `401 UNAUTHORIZED` before routing (as documented).
- **Root-cause pointer:** MVC exceptions (`HttpRequestMethodNotSupportedException`,
  `HttpMediaTypeNotSupportedException`, `HttpMediaTypeNotAcceptableException`)
  are not mapped in `GlobalExceptionHandler` and fall through to the generic
  `Exception` → `500` handler.

---

## F3 — Medium — Missing required body fields return `400 MALFORMED_REQUEST`

**Affected:** endpoints with non-null Kotlin request DTO fields. An absent JSON
field fails deserialization before bean validation and is mapped as a generic
body-read failure. A present-but-blank field correctly returns `422
VALIDATION_FAILED` with `errors[]`.

| Request | Actual | Expected |
|---|---|---|
| `POST /api/v1/auth/register` `{}` or missing `display_name` | `400 MALFORMED_REQUEST` | `422 VALIDATION_FAILED` with field paths |
| `POST /api/v1/auth/login` missing required field(s), e.g. `{"email":"..."}` with no `password` | `400 MALFORMED_REQUEST` | `422 VALIDATION_FAILED` |
| `POST /api/v1/admin/users/{id}/suspend` `{}` / missing `reason` / missing `password` | `400 MALFORMED_REQUEST` | `422 VALIDATION_FAILED` errors[] |
| `POST /api/v1/admin/users/{id}/unsuspend` `{}` | `400 MALFORMED_REQUEST` | `422` (docs: reason required, `422` otherwise) |
| `POST /api/v1/admin/users/{id}/force-logout` `{}` / missing `reason` / missing `password` | `400 MALFORMED_REQUEST` | `422` (docs: missing reason `422`) |

Actual body:

```json
{"type":"about:blank","title":"Bad Request","status":400,
 "detail":"The request body could not be read.","instance":"...","code":"MALFORMED_REQUEST"}
```

In contrast, `PUT /api/v1/orgs/{id}/config` with missing or null `config`
correctly returns `422 VALIDATION_FAILED` with `errors[0].path = ""`. Malformed
JSON itself correctly returns `400 MALFORMED_REQUEST`. Impact is client-facing
contract inconsistency and loss of actionable field errors; no auth or
precondition check is bypassed (suspend/force-logout still require admin auth
and succeed only with reauth).

---

## F4 — Low — Admin query parameter edge cases

**Out-of-range `limit` returns `422 VALIDATION_FAILED` with internal DTO
names** instead of `400 INVALID_PARAMETER`:

- `GET /api/v1/admin/users?limit=0`, `limit=201`, `limit=-1` →
  `errors[0].path` `/listUsers.limit`
- `GET /api/v1/admin/orgs?limit=0` → `/listOrgs.limit`
- `GET /api/v1/admin/audit?limit=0`, `limit=201` → `/listAudit.limit`

Example: `{"status":422,...,"code":"VALIDATION_FAILED","errors":[{"path":"/listUsers.limit","message":"must be at least 1"}]}`.
Non-numeric `limit` already returns `400 INVALID_PARAMETER`, and malformed
cursors return `400 INVALID_CURSOR`.

**NUL byte in filter/search parameters returns `409 CONFLICT`** (PostgreSQL
UTF-8 error surfaced through the conflict mapping) instead of `400
INVALID_PARAMETER`: `GET /api/v1/admin/users?q=a%00b`, `GET
/api/v1/admin/orgs?q=a%00b`, `GET /api/v1/admin/audit?action=a%00b` all return
`409` problem+json with `code: "CONFLICT"`. No `500` and no SQL error text
leaked. Other injection probes (`' OR '1'='1`, stacked DROP, `%`, `_`, SQLi in
UUID/cursor/limit) were handled safely (literal match, empty result or `400`).

---

## F5 — Low — Config `If-Match` and canonical number-spelling edge cases

1. **Unquoted `If-Match` accepted.** At config v1, `If-Match: 1` with a valid
   body returned `202` and created v2. At v25, `If-Match: 25` passed the
   precondition (the invalid test body then produced `422` validation failure).
   Docs say an unparseable `If-Match` should return `412 PRECONDITION_FAILED`.
2. **Quoted list containing current version rejected.** At v25,
   `If-Match: "25", "999"` and `If-Match: "999", "25"` both returned `412`
   (`current_version: 25`), even though the current version is present in the
   list. A stale-only `"999"` correctly returned `412`.
3. **Equivalent number spelling rejected before canonical equality.** With a
   valid current `If-Match`, sending the valid config with route `timeout_ms`
   values spelled `3000.0` returned `422 VALIDATION_FAILED` with
   `/routes/*/upstream/timeout_ms` `"must be of type integer"` (5 routes), even
   though docs state canonical equality ignores equivalent number spellings
   (`1` vs `1.0`).

None of these probes changed config content or version (invalid bodies were
used for v25 probes; final version remained 25, `applied`). Severity is low:
precondition semantics are stricter/looser than documented at the edges and
can confuse clients using standard ETag lists or unquoted values.

---

## F6 — Low — 60-second post-`exp` access-token grace

A saved admin token had `exp - iat = 300` (five-minute admin TTL). Requests to
`GET /api/v1/admin/stats` and `GET /api/v1/users/me` using that token were
still `200` at `exp+10s` and every second through `exp+59s`. At `exp+60s` both
returned `401 UNAUTHORIZED` problem+json ("Authentication is required or the
access token is invalid.").

This matches Spring Security's default `JwtTimestampValidator` clock skew of
60 seconds. It is a small, consistent grace window rather than a validation
bug, but it is not documented: docs say access tokens expire and admin tokens
last 5 minutes, while effective admin token lifetime is about 6 minutes. No
other expiry bypass was found; retired tokens (`tv` bump), revoked refresh
families and suspended accounts are rejected immediately.

---

## Other observations (not counted as defects)

- **SSE ticket from a logged-out family:** using the still-valid access token of
  a logged-out session, `POST /stream/ticket` returns `200` with a ticket, but
  opening `GET /stream?ticket=...` with it returns `401 UNAUTHORIZED` "The
  stream session is no longer valid." (fail-closed; mint could reject earlier).
- **Double suspend:** suspending an already-suspended user returns `200` and
  overwrites the `suspension.reason` and `suspended_at`; no idempotence or
  conflict guard is specified.
- **Register validation vs rate limit:** 12 invalid-email register requests
  from one IP all returned `422 VALIDATION_FAILED` with no `RateLimit-*`
  headers and were not counted toward the 10/min register budget; bean-valid
  weak-password requests were counted and led to `429`.
- **Logout scope:** logout revokes the refresh family/cookie but an
  already-issued access token stays valid until expiry (documented; password
  change, force-logout, suspension and refresh reuse do invalidate access
  tokens through `tv`).
- **Admin audit filters:** empty `action=` is treated as absent; `action` is
  exact and case-sensitive (`USER.VIEW` matches none); `%` and `_` are literal.
- **CORS:** disallowed `Origin` wins over auth on protected, unknown, public
  and `/admin` routes with `403 CORS_REJECTED` problem+json and no ACAO;
  preflight `OPTIONS` and `Origin: null` also `403`; same-origin
  (`http://localhost:8080`) allowed. The backend had an empty
  `PROXYMA_CORS_ALLOWED_ORIGINS` allowlist, so the positive allowlist success
  path is untested.
- **Path/method edge handling:** raw dot-segment traversal returns `401
  UNAUTHORIZED` on `/error` via the firewall; encoded `%2f` traversal is
  rejected by Tomcat with an HTML `400` page (not `problem+json`); lowercase
  method tokens return `401` on `/error`. No file contents or stack leak.
- **JSON parser leniencies:** duplicate keys are accepted last-wins, unknown
  fields are ignored, a ~1 MiB JSON body is accepted (no configured JSON body
  limit), and `application/vnd.api+json` is accepted. Malformed JSON, invalid
  UTF-8, trailing garbage, `null`/array/number/string roots and 3000-level
  nesting return `400 MALFORMED_REQUEST`.
- **Actuator:** `/actuator/health` is public `200` with generic UP/groups;
  `/actuator/env` is `404` even with an admin token.

---

## Areas verified (highlights)

Full endpoint-by-endpoint coverage and skip list are in
[`../TEST_LOG.md`](../TEST_LOG.md).

- **Auth & sessions:** register/login shape, case-insensitive email, no
  user-enumeration difference, cookie attributes, rotation, grace replay,
  reuse/theft family revocation, bad-cookie handling, logout idempotence and
  session isolation, password change/force-logout/suspend invalidation,
  validation boundaries, auth rate limits (per-account login 10/min across IPs,
  per-IP login 10/min, register 10/min, refresh 30/min; XFF ignored).
- **Orgs & access:** one-owned-org rule, state transitions, member detail,
  outsider/unknown/malformed 404/400/401 semantics; design-stage membership/
  invitation endpoints return 404 (and rename/delete org hit F2 `500`).
- **Config:** schema and semantic validation suite (routes, URLs, SSRF/own
  listener/infra denial, bounds, hex, auto-block, max items), ETag/If-Match
  412/428, canonical equality order/whitespace, invalid-body 422 with no version
  bump, apply/status/heartbeat agreement, and concurrent same-If-Match writes
  (1×202 + 4×412).
- **Proxy:** methods/path prefixes/strip-prefix/fallback/catch-all, forwarded
  headers and Host rewrite, 504 timeout, 502 dead upstream, 503 passthrough,
  1 MiB response, route and global limits with `Retry-After`, trusted-IP
  bypass, custom and built-in detection, auto-ban trigger/persistence/expiry,
  client-IP XFF behavior (except F1 SQLi header issue).
- **SSE:** ticket auth/single-use/TTL/wrong-org/filters, `:connected` comment,
  15s heartbeats, live `allowed`/`rate_limited`/`malicious`/`blocked` logs with
  matching `id`, `config_status` events, filters (action/ip/status/class/AND),
  multi-subscriber delivery, stream termination on logout.
- **Platform admin & operator CLI:** 401/404 deny-by-default availability,
  stats/users/orgs/audit shapes and filters/pagination, detail views without
  secrets, suspend/unsuspend/force-logout (reauth, self/peer guards, token and
  refresh revocation, org continuity, audit), 120/min general + 10/min risky
  limits with reset, live `grant-admin`/`revoke-admin` idempotence and audit.
- **Concurrency/load:** 8 concurrent register same email (1×201 + 7×409), 5
  concurrent config writes (1×202 + 4×412), 6 concurrent refresh same cookie
  (1×200 + 5×409, family alive), 5 concurrent org creates (1×201 + 4×409), 6
  concurrent logins (all 200 distinct tokens), 12 concurrent register boundary
  (10×422 + 2×429); 100 backend `GET /users/me` at 10 workers p95 ≈ 6 ms and
  100 proxy `/echo` p95 ≈ 49 ms, all 200.
- **Cleanup/state:** all QA accounts end with password `12345qwert`; `u2` is
  active with platform admin revoked; only `123@gmail.com` is platform admin;
  3 orgs online; QA Lab config v25 applied.

## Raw result accounting

| Verdict | Count | Curated interpretation |
|---|---:|---|
| PASS | 442 | Passing checks and post-workaround retests |
| FAIL | 59 | 34 records evidence F1–F6; 25 are test-harness/expectation artifacts (stale token, count thresholds, reused rate-limit IP, wrong expected code for `OPTIONS`/`ACCOUNT_SUSPENDED`/non-admin 404, SSE selector bug, cascade from the unquoted `If-Match` probe) that were corrected or retested |
| OBSERVATION | 33 | Documented behaviours and edge cases, including F5/F6 inputs |
| INFO | 26 | Environmental notes and design-stage endpoint probes |
| **Total** | **560** | Raw records in `/tmp/opencode/qa/results.jsonl`; raw evidence (contains tokens/cookies) is not committed |

## Test data left in place

All test accounts use password `12345qwert` (verified after cleanup).

| Account | User ID | Role / notes |
|---|---|---|
| `123@gmail.com` | `5d77dbfc-3ad9-4ff3-b3d4-1c9871587b03` | Platform admin; owns `skibidi`; active |
| `qa.owner.17@example.test` | `1fe1cb0e-dfab-42f7-9320-92d402d95852` | Normal user; owns QA Lab; active |
| `qa.target.17@example.test` | `a4f9fb78-fb5b-47d6-92cc-a8ae9c82307d` | Normal user; was platform admin temporarily then revoked; active |
| `qa.refresh.20@example.test` | `0c6fd95b-5f3e-4107-bd0a-b21f2746b510` | Normal user; refresh/session QA |
| `qa.extra21a@example.test` | `592cf052-9c57-4c67-8c4d-3ae273c300d4` | Normal user; 80-char display name |
| `qa.extra21c@example.test` | `f105c13f-403b-4eed-ac5b-c2b036f47cbe` | Normal user; auth-limit QA |
| `qa.robust22@example.test` | `49c01abd-414b-40c9-9796-9bf5143761e9` | Normal user; robustness QA |
| `qa.race23@example.test` | `3ce52719-c69a-4872-842f-627f1b8edaff` | Normal user; concurrent-register winner |
| `qa.orgrace23@example.test` | `b85eb112-117b-495e-bacc-c8995ee78abf` | Normal user; owns QA Race Org 0 |

| Org | Org ID | Owner | State / notes |
|---|---|---|---|
| `skibidi` | `ff828f11-7e19-4f0c-987c-fd7e8b52e757` | `123@gmail.com` | ONLINE; proxy `http://192.168.1.86:20000` untouched |
| `QA Lab` | `5278578f-3d1c-4206-837a-b3fab8fb3353` | `qa.owner.17@example.test` | ONLINE; proxy `http://192.168.1.86:20001`; config v25 applied |
| `QA Race Org 0` | `f8c4eeda-bde6-435f-a77a-a1722de64ef2` | `qa.orgrace23@example.test` | ONLINE; created by concurrent-org race |

QA Lab final config (version 25, `published_version = applied_version = 25`,
`status = applied`, ETag `"25"`): upstream helper routes `echo`, `strip`,
`slow` (timeout 500 ms), `fail` (timeout 3000 ms), `dead` (127.0.0.1:31998),
`rst` (limit 1/min), `xf` (limit 2/min), `limited` (limit 2/min), catch-all
`any`; `client_ip.source = x_forwarded_for`; `trusted_ips = []`; detection
`action = block`, inspects path/query/headers/body, `max_body_bytes = 1024`,
builtins `xss`/`null_bytes`/`path_traversal`/`command_injection` true and
`sql_injection = false` (workaround for F1), custom case-insensitive text
`qa-marker = SUPERSECRETSCANNER`; auto-block enabled with
`rate_limit_exceeded` and `malicious_request` (threshold 2, window 60, ban 60);
global limit 998/min.

A local QA echo/slow/fail/big upstream helper (outside the repo) was running on
`0.0.0.0:3199` for proxy tests. Test scripts and raw evidence live under
`/tmp/opencode/qa/` and were intentionally not committed (evidence includes
access tokens and refresh cookies; none are reproduced in these docs).

## Untested / not covered

- **CORS allowlist success path:** `PROXYMA_CORS_ALLOWED_ORIGINS` was empty;
  testing an allowed cross-origin request/preflight requires a backend restart.
  Admin allowed-CIDR restriction was also unset (`PROXYMA_ADMIN_ALLOWED_CIDRS`
  empty).
- **Wall-clock expiry windows:** normal-user access-token expiry (900 s),
  refresh-token sliding 7-day expiry and 30-day family deadline were not waited
  out; only JWT `exp-iat=900` and admin-token expiry (300 s + 60 s grace) were
  measured.
- **Rate-limit windows not exhausted:** config-write 30/min per org and
  stream-ticket 30/min per user exhaustion/reset were not driven to `429`;
  auth-window reset after `Retry-After` was not waited out (admin limits were
  tested through reset).
- **SSE revalidation triggers beyond logout:** suspension/force-logout,
  membership removal, org `DELETING`, token-version bump, family expiry and
  ticket/TTL boundary conditions other than `>30 s` expired ticket were not
  all exercised; a ticket-mint attempt with an access token lacking a valid
  `sid` claim was not separately probed.
- **Design-stage endpoints:** invitations, members, leave, org rename/delete,
  config versions, bans and org audit/log endpoints are not implemented
  (returned `404`; PATCH/DELETE org hit F2 `500`), so their functional
  contracts were not tested.
- **Environment/scale:** production TLS/`Secure` cookie flag
  (`PROXYMA_COOKIE_SECURE=false` locally), real external upstreams/DNS,
  browser/frontend flows, backend restart/persistence, higher sustained load,
  and nonzero `active_ban_count` in admin org detail were not covered.
- **Default-new-org traffic:** F1 was reproduced with default-equivalent
  detection settings on QA Lab, not by sending traffic through a freshly
  created untouched-default org.
