# Proxyma backend API — cumulative black-box test log

Last updated: **2026-12-25**
Target: live backend `http://localhost:8080`, proxy data plane via QA orgs,
live operator CLI (`BackendApplicationKt grant-admin|revoke-admin`)
Repository point: branch `qa/2026-12-25-test-report` from `ade564d`
Companion report: [`reports/2026-12-25-backend-api-blackbox.md`](reports/2026-12-25-backend-api-blackbox.md)

This is the cumulative tested-endpoint/feature log for the backend API. Use it
to skip already-covered items on future runs unless the related area changed or
a finding is marked **Open**. Endpoint/feature statuses:

- **Covered** — validated against the contract in the last run; no open issue.
- **Open F#** — covered and failing/producing the finding F# in the report;
  re-test after the fix.
- **Observation** — behaviour recorded, not counted as a defect.
- **Not tested** — not exercised yet (also listed in the future-run queue).
- **Design-stage** — endpoint documented but not implemented; behaviour probed.

Raw results for this run: 560 check records in `/tmp/opencode/qa/results.jsonl`
and matching request/response evidence in
`/tmp/opencode/qa/evidence/evidence.jsonl`. Scripts are in `/tmp/opencode/qa/`
and were **not** committed (evidence contains access tokens and refresh
cookies). None of those secrets are reproduced in this log or the report.

## Run summary

| Verdict | Raw count | Curated disposition |
|---|---:|---|
| PASS | 442 | Passing checks and post-workaround retests |
| FAIL | 59 | 34 records evidence open findings F1–F6; 25 are harness/expectation artifacts (see below) |
| OBSERVATION | 33 | Recorded behaviours, including F5/F6 edge inputs |
| INFO | 26 | Environmental notes and design-stage probes |
| **Total** | **560** | |

Artifact FAIL accounting (25; none are product defects; corrected or retested):

- Early outsider probes used stale access token after password/state changes
  and returned `401` (3); later outsider/access-control suite passed `404`.
- Own-listener `config/validate` probes expected acceptance, but rejection by
  the own-listener policy is correct (2).
- Cascade after `If-Match: 1` unquoted bumped config from v1 to v2, so
  subsequent probes with old `"1"`/`"2"` were mis-ordered (9: #110–#116, #119,
  #123); corrected probes passed and F5 was recorded separately.
- Early proxy rate-limit first-request `502` (1); clean route-limit retest
  passed `200,200,429`.
- Early "expired token" probe used a token that was not actually expired (1);
  real expiry later measured in F6.
- Count thresholds expected `>=4` users/`3` active users when exactly 3 users
  existed (3: #240, #242, #247).
- Audit `source_ip` expected the proxy IP but direct localhost requests had peer
  `::1` (1); source IP correctly reflected the direct connection.
- Suspended token expected `401` but `403 ACCOUNT_SUSPENDED` is correct (1).
- Post-`revoke-admin` token expected `401` but non-admin on `/admin` returning
  `404 NOT_FOUND` is the documented deny-by-default response (1).
- SSE log selector bug after operator commands (1); live SSE verified working
  afterward and later SSE suite passed.
- Refresh-limit probe reused an IP already exhausted earlier (1); fresh-IP
  retest passed `30×200` then `429`.
- Auto `OPTIONS` response expected `405` but Spring's `200` with `Allow` header
  is correct (1).

## Environment and conventions

- Admin panel enabled (`PROXYMA_ADMIN_ENABLED=true`);
  `PROXYMA_ADMIN_ALLOWED_CIDRS` empty; `PROXYMA_CORS_ALLOWED_ORIGINS` empty;
  `PROXYMA_COOKIE_SECURE=false` (dev; no `Secure` cookie attribute).
- Auth rate-limit buckets keyed by socket peer address, not `X-Forwarded-For`.
  Fresh buckets were obtained by binding source `127.0.0.x` via
  `http.client.HTTPConnection(..., source_address=(...))`.
- Backend auth header `Authorization: Bearer <access-token>`; refresh cookie
  `proxyma_refresh=<value>` (`HttpOnly`, `SameSite=Strict`,
  `Path=/api/v1/auth`, 7-day `Max-Age`; `Secure` omitted in this environment).
- Proxy QA helper upstream server (`/tmp/opencode/qa/upstream.py`) listens on
  `0.0.0.0:3199` and echoes method/path/query/headers/body or sleeps/fails/sends
  large responses depending on path; QA Lab proxy reaches it as
  `host.docker.internal:3199`.
- Error bodies are `application/problem+json`; no tokens/passwords/stack traces
  were disclosed by probes.

## Known findings (open as of 2026-12-25)

| ID | Severity | Status | Summary | Report section |
|---|---|---|---|---|
| F1 | High | Open | Built-in `sql_injection` matches `Accept: */*` (and any `/*` header/body fragment) → ordinary clients blocked/logged malicious | F1 in report |
| F2 | Medium | Open | Unhandled MVC method/content-type/Accept exceptions → `500 INTERNAL_ERROR` instead of `405`/`415`/`406` | F2 in report |
| F3 | Medium | Open | Missing required JSON fields → `400 MALFORMED_REQUEST` instead of `422 VALIDATION_FAILED` field errors | F3 in report |
| F4 | Low | Open | Admin `limit` out of range → `422` with `/listUsers.limit` etc internal paths; `%00` in `q`/`action` → `409 CONFLICT` | F4 in report |
| F5 | Low | Open | Config `If-Match` unquoted accepted; quoted list containing current rejected; `3000.0` integer spelling rejected despite canonical-equality docs | F5 in report |
| F6 | Low | Open | Access tokens accepted for 60 s past JWT `exp` (Spring default clock skew), undocumented | F6 in report |

No application code was changed in response to F1–F6; re-test these rows after
fixes.

## Test data baseline left in place

All account passwords are **`12345qwert`** (verified in cleanup). Leave the
accounts/orgs in place for future QA. `u2` was granted then revoked platform
admin; only `123@gmail.com` is a platform admin at end.

| Account | User ID | Notes |
|---|---|---|
| `123@gmail.com` | `5d77dbfc-3ad9-4ff3-b3d4-1c9871587b03` | Platform admin, active, owns `skibidi` |
| `qa.owner.17@example.test` | `1fe1cb0e-dfab-42f7-9320-92d402d95852` | Normal user, active, owns QA Lab (`192.168.1.86:20001`) |
| `qa.target.17@example.test` | `a4f9fb78-fb5b-47d6-92cc-a8ae9c82307d` | Normal user, active; was temporary admin, revoked |
| `qa.refresh.20@example.test` | `0c6fd95b-5f3e-4107-bd0a-b21f2746b510` | Normal user, refresh/session tests |
| `qa.extra21a@example.test` | `592cf052-9c57-4c67-8c4d-3ae273c300d4` | Normal user, 80-character display name |
| `qa.extra21c@example.test` | `f105c13f-403b-4eed-ac5b-c2b036f47cbe` | Normal user, auth-limit tests |
| `qa.robust22@example.test` | `49c01abd-414b-40c9-9796-9bf5143761e9` | Normal user, robustness tests |
| `qa.race23@example.test` | `3ce52719-c69a-4872-842f-627f1b8edaff` | Normal user, concurrent-register winner |
| `qa.orgrace23@example.test` | `b85eb112-117b-495e-bacc-c8995ee78abf` | Normal user, owns QA Race Org 0 |

| Org | Org ID | Owner | State / proxy |
|---|---|---|---|
| `skibidi` | `ff828f11-7e19-4f0c-987c-fd7e8b52e757` | `123@gmail.com` | ONLINE, `http://192.168.1.86:20000`; untouched contract baseline |
| `QA Lab` | `5278578f-3d1c-4206-837a-b3fab8fb3353` | `qa.owner.17@example.test` | ONLINE, `http://192.168.1.86:20001`; config v25 applied |
| `QA Race Org 0` | `f8c4eeda-bde6-435f-a77a-a1722de64ef2` | `qa.orgrace23@example.test` | ONLINE; default org from concurrent-create race |

**QA Lab final config v25** (`version=published_version=applied_version=25`,
ETag `"25"`, `status=applied`): routes `echo` (GET/POST/PUT/DELETE/PATCH/
OPTIONS `/echo`), `strip` (GET `/strip`, strip_prefix), `slow` (GET `/slow`,
timeout 500 ms), `fail` (GET `/fail`, timeout 3000 ms), `dead` (GET `/dead`,
upstream `127.0.0.1:31998`), `rst` (GET `/rst`, 1/min), `xf` (GET `/xf`,
2/min), `limited` (GET `/limited`, 2/min), catch-all `any` (`/`); upstreams
`127.0.0.1:3199`; `client_ip.source=x_forwarded_for`; `trusted_ips=[]`;
detection `enabled=true`, `action=block`, `inspect=[path,query,headers,body]`,
`max_body_bytes=1024`, builtins `xss/null_bytes/path_traversal/
command_injection=true`, `sql_injection=false` (temporary workaround for F1),
custom text `qa-marker = SUPERSECRETSCANNER` (case-insensitive); auto-block
enabled rules `rate_limit_exceeded` and `malicious_request` (threshold 2,
window 60 s, ban 60 s); global rate limit 998/min.

## Coverage matrix

### Authentication, sessions and refresh tokens

| Endpoint / feature | Checks covered | Status |
|---|---|---|
| `POST /api/v1/auth/register` | Valid `201` shape (`id`, `email`, `display_name`, `is_platform_admin=false`); mixed-case email stored/compared lowercase; display_name trimmed; 80-char display name accepted; invalid email / blank+overlong fields / >80 display name → `422 VALIDATION_FAILED` with `errors[]`; duplicate email case-insensitive → `409 EMAIL_TAKEN`; weak/short/common password → `422 WEAK_PASSWORD` with `/password` errors; register 10/min per IP (10 bean-valid weak-password attempts consume budget with `Limit 10 Remaining 9..0`, 11th `429 RATE_LIMITED` + `Retry-After`); fresh IP valid `201`; bean-validation-invalid requests do not consume budget (Observation); 8 concurrent same-email → exactly 1×`201` + 7×`409 EMAIL_TAKEN`; 12 concurrent at boundary → 10×`422` + 2×`429`; missing fields → F3 | Covered; Open F3 for missing fields |
| `POST /api/v1/auth/login` | Valid `200` (`access_token`, `token_type=Bearer`, `expires_in=900`, user shape); email case-insensitive; login sets refresh cookie with `HttpOnly; SameSite=Strict; Path=/api/v1/auth; Max-Age≈7d`; refresh token not in body; wrong password vs unknown email identical `401 INVALID_CREDENTIALS`; blank fields → `422`; malformed JSON → `400 MALFORMED_REQUEST`; unknown field ignored; 6 concurrent logins all `200` distinct tokens; missing required fields → F3 | Covered; Open F3 for missing fields |
| Login rate limits | Per-account 10/min across distinct source IPs (10 wrong attempts → `401` with `Remaining 9..0`; 11th correct from third fresh IP → `429 RATE_LIMITED` + `Retry-After` + `Limit 10 Remaining 0`); different account unaffected from same IP; per-IP 10/min for distinct accounts (10×`401`, 11th valid `429`; same account from other IP `200`); `X-Forwarded-For` ignored (same peer bucket); 6 concurrent logins stay under limit and return distinct tokens | Covered |
| Access-token claims/validation | Login JWT `exp-iat=900`, claims `sub/tv/sid/jti/iss/exp/iat`; `/users/me` valid `200`, tampered token `401 UNAUTHORIZED`, missing token `401`; admin token `exp-iat=300`; password change/force-logout/suspend/refresh-reuse bump `tv` → old access tokens `401`; admin expiry accepted at `exp+10..59s`, rejected `401` at `exp+60s`; wall-clock normal-user 900 s expiry not waited | Covered; Open F6 for 60 s grace |
| `POST /api/v1/auth/refresh` | Cookie rotation returns `200` new access token (`expires_in=900`, Bearer) + new cookie; cookie attributes preserved; old access token still valid; `sid` preserved, `jti` changes; replay of just-rotated cookie inside 30 s grace → `409 REFRESH_IN_PROGRESS`, no cookie clear, family stays alive (A0/A1/A2 and winner R1→R2 valid); replay after >30 s → `401 INVALID_REFRESH_TOKEN` clears cookie, revokes whole family, bumps `tv` (A0/A1/A2 → `401`); missing/blank/invalid/tampered cookie → `401 INVALID_REFRESH_TOKEN` + clearing cookie; bad-cookie attempts leave valid session usable; response advertises refresh budget `Limit 30`; 6 concurrent same-cookie refreshes → 1×`200` + 5×`409`, family alive; 7-day sliding and 30-day family deadlines not waited | Covered |
| Refresh rate limits | Same IP 30 rotations → `200` with `RateLimit-Limit 30`, `Remaining 29..0`, 31st → `429 RATE_LIMITED` + `Retry-After` + `Remaining 0`; `429` does not invalidate cookie (same cookie from other IP still rotates `200`); bad-cookie refreshes count against budget (30×`401` then 31st `429`) | Covered |
| `POST /api/v1/auth/logout` | Cookie → `204` empty body + clearing `Set-Cookie`; logged-out cookie refresh → `401 INVALID_REFRESH_TOKEN` cleared; session 1 logout leaves session 2 refresh usable; logout without/unknown/repeated cookie → `204` idempotent + clearing cookie; logged-out cookie replay after new login → `401`, does not bump `tv` or invalidate new session; access token of logged-out session remains valid until expiry (documented; Observation); open SSE stream terminated after session logout (see SSE) | Covered; Observation |
| Password change/account lifecycle | `POST /users/me/password`: wrong current → `403 REAUTH_FAILED`; weak new → `422 WEAK_PASSWORD`; valid → `204`; existing access token and refresh cookie invalidated (`401`); suspend/force-logout/unsuspend flows covered under Admin moderation; temporary password reset for `u2` restored to `12345qwert` and old password rejected | Covered |
| Common body validation/parsing | Malformed JSON → `400 MALFORMED_REQUEST`; no body limit observed (~1 MiB JSON accepted with ignored unknown field); `Content-Type: application/json; charset=UTF-8` and `application/vnd.api+json` accepted; missing/text/plain/form content type → F2; see also JSON parser robustness | Covered; Open F2/F3 |

### Users, organisations and access control

| Endpoint / feature | Checks covered | Status |
|---|---|---|
| `GET /api/v1/users/me` | Exact profile shape (`id,email,display_name,is_platform_admin`); no token/tampered token `401`; valid token `200`; no password/secret fields | Covered |
| `PATCH /api/v1/users/me` | Display name trimmed/updated (`200`); >80 chars and blank → `422 VALIDATION_FAILED` with `/display_name`; without token `401`; other fields not accepted as required | Covered |
| `POST /api/v1/users/me/password` | Stored current password wrong → `403 REAUTH_FAILED`; weak new → `422 WEAK_PASSWORD`; valid → `204`; revokes old access token and refresh tokens | Covered |
| `POST /api/v1/orgs` | Valid → `201` (`id`, `name`, `role=owner`, `state=STARTING`, `created_at`); second owned org → `409 ORG_ALREADY_OWNED`; no token `401`; 5 concurrent creates for same user → 1×`201` + 4×`409 ORG_ALREADY_OWNED`; resulting `GET /orgs` lists one org owner | Covered |
| `GET /api/v1/orgs` | Returns owned org item (`id,name,role,state`) with role owner; one org after concurrent race | Covered |
| `GET /api/v1/orgs/{id}` | Member detail shape (`id,name,role,state,proxy,created_at`) + proxy URL/heartbeat/running config version; state progresses `STARTING`→`ONLINE`; unauthenticated `401`; unknown UUID `404`; malformed UUID `400 INVALID_PARAMETER`; outsider (valid non-member token) `404 NOT_FOUND`; proxy continues running while owner suspended | Covered |
| Access-control matrix | Outsider `404` on `GET /orgs/{id}`, `GET /orgs/{id}/config`, `POST /orgs/{id}/config/validate`, `PUT /orgs/{id}/config` (membership checked before If-Match), `POST /orgs/{id}/stream/ticket`; unauthenticated `401`; member gets org/config; non-member cannot distinguish missing org | Covered |
| Membership/invitation routes | `POST /orgs/{id}/leave`, `GET /orgs/{id}/members`, `GET /orgs/{id}/invitations` probed as design-stage → `404 NOT_FOUND`; PATCH/DELETE `/orgs/{id}` → `500` due F2 method exception | Design-stage; F2 |
| Design-stage reads/writes | `/orgs/{id}/config/versions`, `/bans`, `/logs`, `/logs/stats`, `/audit` → `404 NOT_FOUND`; not implemented per docs | Design-stage |

### Config API, validation and apply lifecycle

| Endpoint / feature | Checks covered | Status |
|---|---|---|
| `GET /api/v1/orgs/{id}/config` | Returns `version,published_version,applied_version,status,updated_at,updated_by,rejection,config` and `ETag: "<version>"`; unauthenticated `401`; outsider `404`; status/versions match apply; final QA Lab v25 applied ETag `"25"` | Covered |
| `POST /api/v1/orgs/{id}/config/validate` | Empty `{}` valid with defaults; full example accepted; boundary auto-block values accepted; missing/null/array/string wrapper `config` → `200 valid=false errors[0].path=""`; malformed JSON `400`; unknown field path (`/bogus`); enum/type errors (`client_ip.source`, `rate_limit.per`, `routes` type); route missing id/match/upstream paths; id regex/length/duplicate; path_prefix leading `/`; method invalid chars; unknown nested field; URL scheme/malformed/credentials/link-local/infrastructure/own-listener/IPv6 own-listener denied; timeout bounds 100..120000; rate limit 1..1000000; trusted IP/CIDR validation incl IPv6 accepted; max_body_bytes max 65536; custom sequence odd/non-hex/>256; auto-block rule enum/threshold/window/ban_seconds/missing; maxItems routes 50/trusted_ips 100/custom_sequences 100/rules 10; lowercase `get` accepted (Observation); malformed `config` error paths | Covered; Observation for lowercase method |
| `PUT /api/v1/orgs/{id}/config` preconditions | Missing `If-Match` → `428 PRECONDITION_REQUIRED`; stale `"1"`/`"999"`/`"0"`/`"abc"`/`W/"..."`/`*` → `412 PRECONDITION_FAILED` with `ETag` current and `current_version`; invalid body with stale If-Match → `412`; valid current → `202 {version,status:pending}` + `ETag` + `RateLimit-*`; unquoted `If-Match: 1` accepted `202` (F5); quoted list `"25", "999"` and `"999", "25"` rejected `412` (F5); invalid missing/null/unknown/semantic bodies with current If-Match → `422 VALIDATION_FAILED` errors[] and no ETag/RateLimit, no version bump; unquoted current passes precondition to validation (Observed) | Covered; Open F5 for edge cases |
| Config canonical equality | Key-order/whitespace-different identical body with current If-Match → `200`, no new version, same ETag/status; invalid bodies do not create versions; `timeout_ms: 3000.0` → `422 must be of type integer` despite docs canonical number-spelling equality (F5) | Covered; Open F5 for number-spelling case |
| Config apply/heartbeat/status | Repeated config PUTs v2→v25 accepted `202`, proxy applied within ~0 s, `published_version=applied_version=version`, `status=applied`, `updated_by` correct, `GET /orgs/{id}` `running_config_version` matches; version 4 detection/config change and v23/v25 final config applied; dead/timeout/limit behavior rechecked after restore; no stuck pending state observed | Covered |
| Config write budget | `RateLimit-*` headers observed decrementing on writes (30/min per org); full 30-write exhaustion/429/reset not driven | Not tested (headers only) |
| Config concurrency | 5 concurrent PUTs same If-Match `"23"` → exactly 1×`202` + 4×`412 PRECONDITION_FAILED`, version 24 with winner's document/ETag `"24"`; restore PUT v25 `202`; no `500` | Covered |

### Proxy data plane

| Feature | Checks covered | Status |
|---|---|---|
| Routing/methods/headers | Route matching for GET/POST/PUT/PATCH/DELETE/OPTIONS; query/path forwarded raw; `X-Test` and other request headers forwarded; `X-Forwarded-For`, `X-Forwarded-Host`, `X-Forwarded-Proto` added and Host rewritten to upstream; `strip_prefix=true` removes prefix (`/strip/abc/def`→`/abc/def`, exact `/strip`→`/`); method mismatch falls through to next/catch-all route; `HEAD` forwarded with no body; upstream response passthrough | Covered |
| Upstream errors/timeouts | Slow upstream timeout (500 ms configured) → `504 Gateway Timeout` at ~0.51 s; upstream `503` passed through with body; 1 MiB upstream response intact; connection-refused `/dead` → `502 Bad Gateway` (after F1 workaround); route-target DNS/proxy via helper worked | Covered; retested after F1 workaround |
| Route rate limits | 2/min route: first two `200`, third `429` with `Retry-After: 60` and text body `Too Many Requests\n`; 1/min route supports auto-block triggers; spoofed `X-Forwarded-For` does not reset per-IP bucket when `client_ip.source=connection`; clean retest after config restore `200,200,429` | Covered |
| Client IP / XFF | `client_ip.source=x_forwarded_for` uses XFF for route-limit buckets (2,2,429,429) and auto-ban; distinct XFF values get independent buckets; no-XFF falls back to connection IP; malformed/multi XFF values (`not-an-ip`, `1.2.3.4, 5.6.7.8`, empty, `999.999.999.999`, `2001:db8::1`) accepted and forwarded unchanged (Observation; no 500) | Covered; Observation for malformed XFF |
| Built-in/custom detection | Custom case-insensitive text `qa-marker` blocked `403` in query/header/body; custom hex `deadbeef` matched raw bytes and did not match ASCII text `deadbeef` (retested with F1 workaround); SQL injection query `1 OR 1=1` blocked; path traversal query/raw path blocked; XSS blocked; command injection blocked; null byte blocked; marker after `max_body_bytes=1024` not scanned vs marker at start blocked; blocked response `403` text `Forbidden\n` | Covered; Open F1 for `sql_injection` header false positive |
| `sql_injection` header matching | With `sql_injection=true` and `inspect` containing headers: benign request without Accept `200`, `Accept: application/json` `200`, `Accept: */*` `403`, browser Accept with `*/*` `403`, header `/*` `403`; with headers not inspected benign query `200` and `1 OR 1=1` `403` | Open F1 |
| Trusted IPs | Trusted IP skips detection (`5×` marker queries all `200`), skips route rate limit (`5×` on 1/min route `200`), not auto-banned; final QA Lab `trusted_ips=[]` | Covered (test config) |
| Auto-block | `rate_limit_exceeded` rule: 1st allowed, 2nd/3rd rate-limited triggers trial count and next request `403` banned across another route; ban persists across live config swap; expires after `ban_seconds` (tested 20 s); `malicious_request` rule: 2 detection blocks trigger ban (`403`), benign request blocked during ban, expires after 6 s; no false bans in clean checks | Covered |
| Proxy SSE emission | Live logs emitted for allowed/rate-limited/malicious/blocked actions with `id`, `client_ip`, method/path/status/upstream/latency/rule; no duplicate ids in 8-event burst; SSE connected/heartbeats see SSE section | Covered |

### SSE (stream, tickets, filters, live events)

| Feature | Checks covered | Status |
|---|---|---|
| `POST /api/v1/orgs/{id}/stream/ticket` | Unauth `401`; valid token `200 {ticket, expires_in:30}` + `RateLimit-Limit 30/Remaining 29`; ticket bound to org (wrong org `401`, not consumed); single-use after opening stream → reuse `401`; missing/blank/invalid ticket stream `401`; ticket older than ~30 s rejected `401` without consuming/opening; ticket minted from logged-out session's still-valid access token `200`, opening stream `401 UNAUTHORIZED` "The stream session is no longer valid." (Observed); ticket 30/min exhaustion not driven; access token without valid `sid` claim not separately tested | Covered; Observations |
| `GET /api/v1/orgs/{id}/stream` | Opens `200 text/event-stream` with immediate `:connected`; `Cache-Control: no-cache, no-store, max-age=0, must-revalidate`; stays open across idle heartbeats (`:heartbeat` at ~15 s, 2 by ~32 s) and later log delivery; two simultaneous subscribers receive same log; authenticated session logout terminates open stream within ~1–5 s; wrong/expired/used/missing tickets `401` | Covered |
| SSE filters | Invalid action/ip/status (`<100`, `>599`, non-numeric, bad IP) → `400 INVALID_PARAMETER`, ticket not consumed; `action=malicious` only malicious; combined `action` + `ip` ANDed; `status=429` only 429/rate_limited; repeated action filter union; `status=4xx` class; IPv4-mapped IPv6 `::ffff:203.0.113.54` canonicalizes to IPv4 client-IP match | Covered |
| Live SSE events/logs | `event: log` entries match log shape/fields and SSE `id` equals log `id`; `action=allowed` (200), `rate_limited` (429), `malicious` (403 + rule), `blocked` (403 + auto-block rule); `event: config_status` carries `{version,status}` with no SSE `id` (e.g. v23 applied); identical `PUT` returning `200` emits no `config_status`; live SSE verified after operator CLI grant/revoke; active streams terminate on session logout | Covered |

### Platform admin API and operator CLI

| Endpoint / feature | Checks covered | Status |
|---|---|---|
| Admin availability/authz | All `/api/v1/admin/**` without token → `401 UNAUTHORIZED`; malformed bearer → `401`; valid non-admin token (u1/u2) on stats/users/orgs/audit/details → `404 NOT_FOUND`; unknown `/admin/...` with non-admin → `404` (deny-by-default, no route enumeration); revoked admin token → `404` on `/admin/stats` and old token `401` elsewhere; re-login as normal user gives `900` s TTL and `/admin/stats` `404`; admin flag/status read from DB on each request | Covered |
| `GET /api/v1/admin/stats` | Exact shape `{users:{total,suspended}, orgs:{total,online,offline}}`, integer totals, `offline=total-online`, matches list counts; response carries `RateLimit-Limit 120` + Remaining/Reset; final state 9 users, 3 orgs online; admin token expiry F6 | Covered; Open F6 for expiry grace |
| `GET /api/v1/admin/users` | Exact item fields (`id,email,display_name,status,created_at,last_login_at,owns_org,membership_count`), newest-first; `q` matches email/display name case-insensitively, no-match empty; `status=active/suspended` filters; invalid status `400 INVALID_PARAMETER`; limit 1/200 accepted; limit 0/201/-1 → `422 VALIDATION_FAILED` with `/listUsers.limit` (F4); non-numeric limit `400 INVALID_PARAMETER`; cursor pagination `limit=1` walks all without duplicates newest-first; malformed cursors (`bad`, base64 `{}`, invalid chars, `123`) → `400 INVALID_CURSOR` | Covered; Open F4 for limit status/path |
| `GET /api/v1/admin/users/{id}` | Exact detail shape (`id,email,display_name,status,suspension,is_platform_admin,created_at,last_login_at,owned_org,memberships,active_sessions`); no password/token/config/log/ban secrets; user without org has `owned_org:null,memberships:[]`; admin shows `is_platform_admin:true` + owned org; `active_sessions` reflects live sessions/multiple sessions; unknown UUID `404`; malformed UUID `400`; write `user.view` audit entry (source IP direct peer) | Covered |
| `GET /api/v1/admin/orgs` | Exact summary shape (`items` with `id,name,state,owner/user_id+display_name or null,member_count,created_at`), newest-first; `q` matches org name/owner email/display name case-insensitively; `state=ONLINE/CREATING/OFFLINE` filters; invalid state `400 INVALID_PARAMETER`; `limit=0` → `422` `/listOrgs.limit` (F4); malformed cursor `400 INVALID_CURSOR`; `limit=1` pagination walks all orgs in order; count matches stats | Covered; Open F4 |
| `GET /api/v1/admin/orgs/{id}` | Exact detail shape including `members` and `proxy` metadata (`last_heartbeat_at`, `running_config_version`, `latest_config_version`, `config_status`, `active_ban_count`); no config contents/logs/ban IPs/org audit entries; `skibidi` ON/owner 123; `QA Lab` metadata running=latest=23 then 25/final; unknown UUID `404`; malformed UUID `400`; writes `org.view` audit entry | Covered (active_ban_count only observed as 0; nonzero not tested) |
| `GET /api/v1/admin/audit` | Exact entry shape newest-first (`id,timestamp,admin,target,action,summary,source_ip`), no extra secrets; `user.view` and `org.view` entries written for detail views; list reads not audited (count unchanged); operator entries `admin:null`, `source_ip:null`; `action` filter exact case-sensitive (`USER.VIEW` empty), empty/absent treated same, `%`/`_` literal; `admin_user_id` filters own/non-admin/none; unknown action empty; `from` inclusive, `to` exclusive, `from>to` `400`; invalid from/to/admin uuid `400`; `limit=0/201` → `422` `/listAudit.limit` (F4); non-numeric `400`; malformed cursor `400 INVALID_CURSOR`; `limit=1` pagination; suspend/unsuspend/force-logout/grant/revoke audit entries verified | Covered; Open F4 |
| `POST /api/v1/admin/users/{id}/suspend` | Missing fields → `400 MALFORMED_REQUEST` (F3); blank/overlong reason or blank password → `422 VALIDATION_FAILED`; malformed JSON `400`; unauth `401`; non-admin `404`; malformed UUID `400`; wrong admin password → `403 REAUTH_FAILED` no state/token change; unknown user `404`; self → `409 CANNOT_SUSPEND_SELF`; target admin → `403 ADMIN_CANNOT_TARGET_ADMIN` checked before password; success `200` updated user with trimmed `suspension {reason,suspended_at,suspended_by}`; increments token version/revokes refresh (old access token refused with `403 ACCOUNT_SUSPENDED`; correct-password login `403 ACCOUNT_SUSPENDED`, wrong-password login `401 INVALID_CREDENTIALS`); owner org keeps running/proxy traffic continues; second suspend returns `200` overwriting reason/time (Observation); audit `user.suspend` | Covered; Open F3 for missing fields |
| `POST /api/v1/admin/users/{id}/unsuspend` | Missing body → `400` F3; blank/overlong reason → `422`; unknown user `404`; success `200` active, `suspension:null`, bumps token version so pre-suspension tokens stay dead; user can login again; not risky-limit (general `Limit 120`); audit `user.unsuspend` | Covered; Open F3 for missing body |
| `POST /api/v1/admin/users/{id}/force-logout` | Missing body/reason/password → `400` F3; blank/overlong reason/blank password → `422`; wrong admin password → `403 REAUTH_FAILED`, tokens remain valid; unknown user `404`; success `204` + risky `Limit 10` headers; invalidates all access tokens (`401`) and refresh cookies (`401 INVALID_REFRESH_TOKEN`); user can login again; may target another platform admin (tested admin2 → admin1, old token immediately dead, relogin works); audit `user.force_logout` with admin ref | Covered; Open F3 for missing fields |
| Admin rate limits | 120/min per admin: headers `Limit 120 Remaining 119..`, decrement across requests, exact budget then next `429 RATE_LIMITED` + Retry-After + `Limit 120 Remaining 0`, reset after Retry-After window restores `200`; 10/min risky (`suspend`/`force-logout`): first risky action `Limit 10 Remaining 9`, actions 1..10 accepted `200` with Remaining `9..0`, 11th `429 RATE_LIMITED` + Retry-After, read-only admin routes still `200` while risky exhausted, risky routes also `429` when general exhausted, reset after window; both per-admin | Covered |
| Operator CLI `grant-admin`/`revoke-admin` | Live `BackendApplicationKt` CLI against running backend: `grant-admin <email>` exit 0; grant bumps `u2` token_version (pre-grant token `401`); granted admin login gets 5-min token, `is_platform_admin=true`, `/admin/stats` and `/admin/users` `200`; repeat grant exit 0 "already in the requested state", no new audit, token stays valid; `revoke-admin` exit 0, old token `401` elsewhere / `404` admin, re-login normal `900` s and `/admin/stats` `404`; repeat revoke idempotent; unknown email exit 1 error; missing email exit 2 usage; `platform_admin.grant`/`.revoke` audit entries admin=null/source_ip=null; admin2 force-logout of admin1 allowed/audited; live SSE still worked after commands | Covered |

### Robustness, errors, security and load

| Feature | Checks covered | Status |
|---|---|---|
| CORS | Disallowed Origin (`https://evil.example`) → `403 CORS_REJECTED` problem+json before auth handling on protected route with/without token, unknown path, `/admin`, public `/auth/login` POST (no refresh cookie); preflight `OPTIONS` with disallowed Origin → `403`, no ACAO; `Origin: null` → `403`; cross-origin port `http://localhost:3000` → `403`; same-origin `http://localhost:8080` GET `200` no ACAO; same-origin preflight `200` empty no ACAO; positive allowlist success path not tested (allowlist empty) | Covered; positive path Not tested |
| Unknown paths / routing errors | Unknown `/api/v1/...` without token → `401` (no anonymous route enumeration); with valid token → `404 NOT_FOUND` problem+json; `/api/v2/...` → `404`; `GET /` with token → `404`; bad UUID path parameter → `400 INVALID_PARAMETER`; SQL-injection UUID string → `400 INVALID_PARAMETER`; `HEAD /users/me` → `200` empty body JSON content type | Covered |
| Method / Content-Type / Accept | With valid token: method mismatches on mapped routes → `500 INTERNAL_ERROR` (F2); JSON body with `text/plain`/form-urlencoded/missing Content-Type → `500` (F2); `Accept: application/xml` → `500` (F2); `application/problem+json` Accept → `200`/`406` as representable; `OPTIONS /users/me` auto `200` with `Allow: GET,HEAD,PATCH,OPTIONS`; unauthenticated method mismatch → `401`; lowercase method tokens (`get`/`Get`/`geT`) → `401` via `/error` (Observation) | Open F2 |
| SQL injection / wildcard / NUL | Admin `q`/`action` SQLi literals (`' OR '1'='1`, stacked DROP, `%`, `_`, backslash) → `200`/`400` no 500 or SQL error leak; wildcard probes did not expand (`%`/`_` literal, 0 matches); `limit` SQLi → `400`; audit `admin_user_id` SQLi → `400`; cursor SQLi → `400 INVALID_CURSOR`; admin `q`/`action` NUL byte `%00` → `409 CONFLICT` (F4); no 500/SQL leak | Covered; Open F4 for NUL status |
| Path traversal | Raw `/api/v1/orgs/../../etc/passwd` with token → `401` problem+json instance `/error` (firewall); encoded `%2e%2e` → `401` `/error`; `%2e%2e%2f...` encoded slash → Tomcat HTML `400 Bad Request`; no file contents or stack leak; not `problem+json` for container-level rejection (Observation) | Covered; Observation |
| JSON parser robustness | Invalid UTF-8 bytes, trailing garbage, JSON `null`/array/number/string bodies, 3000-level nesting → `400 MALFORMED_REQUEST` problem+json; duplicate JSON keys accepted last-wins; unknown fields ignored; ~1 MiB body accepted; vendor `application/vnd.api+json` and charset UTF-8 accepted (Observation) | Covered; Observation |
| Actuator exposure | `GET /actuator/health` unauthenticated `200` generic groups/UP; `GET /actuator/env` with valid admin token `404 NOT_FOUND` and no env data | Covered |
| Concurrency races | 8 concurrent register same new email → 1×`201` + 7×`409 EMAIL_TAKEN`; winner can login; 5 concurrent config PUT same If-Match → 1×`202` + 4×`412 PRECONDITION_FAILED`; version/ETag/document consistent; 6 concurrent refresh same cookie → 1×`200` + 5×`409 REFRESH_IN_PROGRESS`, no family kill, winner cookie and pre-race access token remain valid; 5 concurrent org create same user → 1×`201` + 4×`409 ORG_ALREADY_OWNED`, one org listed; 6 concurrent logins → all `200` distinct tokens all valid; 12 concurrent register boundary → 10×`422 WEAK_PASSWORD` + 2×`429 RATE_LIMITED`; no unexpected 500s | Covered |
| Load | 100 `GET /users/me` at 10 workers: all `200`, p50 4.2 ms, p95 6.2 ms, max 9.5 ms, wall 0.05 s; 100 proxy `GET /echo` at 10 workers: all `200`, p50 43.0 ms, p95 48.6 ms, max 55.9 ms, wall 0.43 s | Covered |
| Cleanup verification | All accounts (`owner`, u1, u2, u3, extras, u4) login with `12345qwert`; old temp password rejected; u2 active not admin; only `123@gmail.com` platform admin; 3 orgs online (`QA Race Org 0`, `QA Lab`, `skibidi`); QA Lab config v25 applied/ETag `"25"`; proxy `/echo?x=after-v25` `200`; `/limited` clean `200,200,429`; `/dead` `502` | Covered |

## Future-run queue (not yet covered)

- [ ] Re-test **F1** after fix: default-detection traffic with `Accept: */*`, browser Accept, `/*` in headers/query/body; fresh-org default config with `action=log` should not log ordinary requests as malicious and `action=block` should pass them.
- [ ] Re-test **F2**: all unsupported methods, unsupported/missing Content-Type and unacceptable Accept cases return `405`/`415`/`406` `problem+json`.
- [ ] Re-test **F3**: missing required fields on auth/suspend/unsuspend/force-logout return `422 VALIDATION_FAILED` field errors.
- [ ] Re-test **F4**: admin `limit` out of range returns `400 INVALID_PARAMETER` without internal DTO paths; NUL `%00` in `q`/`action` returns `400 INVALID_PARAMETER`.
- [ ] Re-test **F5**: `If-Match` parsing/lenient bare value, quoted list semantics, canonical number spelling `3000.0` per docs.
- [ ] Re-test **F6** / decide policy: documented 60 s skew or strict `exp`.
- [ ] CORS allowlist positive success + preflight after restarting backend with non-empty `PROXYMA_CORS_ALLOWED_ORIGINS`; admin allowed-CIDR restriction with non-empty `PROXYMA_ADMIN_ALLOWED_CIDRS`.
- [ ] Wall-clock normal-user access-token expiry after 900 s; refresh 7-day sliding and 30-day family absolute expiry.
- [ ] Config write budget 30/min exhaustion/429/reset; stream-ticket 30/min exhaustion/429; auth rate-limit window reset after `Retry-After`.
- [ ] SSE revalidation on suspension, force-logout, membership removal, org `DELETING`, token-version bump/family expiry; ticket mint with access token missing/invalid `sid`.
- [ ] Admin org detail with `active_ban_count > 0`; admin audit pagination/filter combinations beyond covered single filters.
- [ ] Design-stage endpoints once implemented: invitations, members/roles, leave, org rename/delete, config versions, bans, org logs/audit endpoints.
- [ ] Production-environment checks: `PROXYMA_COOKIE_SECURE=true` cookies, TLS, external upstreams/DNS, backend restart persistence, higher sustained/concurrent load.
