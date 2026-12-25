# Proxyma

> *Always near, always here.*

![Status](https://img.shields.io/badge/status-MVP%20in%20progress-yellow)
![CI](https://github.com/antohus-liga/proxyma/actions/workflows/ci.yml/badge.svg)
![Frontend CI](https://github.com/antohus-liga/proxyma/actions/workflows/frontend.yml/badge.svg)
![Proxy CI](https://github.com/antohus-liga/proxyma/actions/workflows/proxy.yml/badge.svg)
![License](https://img.shields.io/badge/license-MIT-blue)

**Proxyma is a reverse proxy you don't have to babysit.**

Sign up, create an organisation, and you get your own proxy instance, running in its own container, ready to be configured from a web dashboard. No servers to set up, no config files to hand-edit, no digging through terminals to see what's going on. Set up your rate limits and routes, then watch the traffic roll in live.

<sub>The name comes from the Latin *proxima* ("nearest"). That's the idea: a proxy that's always close to you and always ready.</sub>

## Who is this for?

Small teams and solo developers who want a proxy without the setup overhead. It's built around simplicity and accessibility.

It is **not** meant to be a production-scale proxy. It's a backend-focused project that keeps the proxy itself small on purpose. If you need to handle millions of requests per second, you want something else. If you want something that just works and is easy to understand, hi, welcome.

## Features

Legend: ✅ done · 🚧 in progress · 📝 planned

### The proxy
- ✅ **Rate limiting**: keep traffic in check
- ✅ **API mapping**: route incoming paths to your upstream services
- ✅ **Automatic IP blocking**: break a rule and your IP gets blocked (in-memory today; persistent bans are planned)
- ✅ **Basic malicious byte-sequence detection**: catches the obvious nasties
- ✅ **Zero-downtime config changes**: new settings apply instantly, with no restart and no dropped requests

### The platform
- 🚧 **One isolated proxy per organisation**: each org gets its own container (per-org NATS credentials and deletion cleanup are still planned)
- 🚧 **Web dashboard**: configure the proxy and watch it work (auth, onboarding, overview, plain JSON config editor, live traffic and the admin panel are in; structured editors, teams, history and ban views are planned)
- ✅ **Live log stream**: see requests as they happen (live only; searchable history is planned)
- 📝 **Teams**: invite people to your org and manage the proxy together
- 🚧 **Roles**: owner, co-owner and member (the schema and owner role exist; invitations and role management are planned)
- 🚧 **Audit trail**: every action inside an org is recorded, so you always know who changed what (platform-admin audit and admin actions on orgs are recorded; org-wide audit writes and viewing are planned)
- ✅ **Admin panel**: operators can see users and orgs (metadata only) and suspend accounts

## Roles

Every organisation has an owner, and the owner can bring in others.

| | Member | Co-owner | Owner |
|---|---|---|---|
| View proxy config | ✅ | ✅ | ✅ |
| Edit proxy config | ✅ | ✅ | ✅ |
| View live logs | ✅ | ✅ | ✅ |
| View audit trail | ✅ | ✅ | ✅ |
| Ban / unban IPs manually | ✅ | ✅ | ✅ |
| Invite / remove people | ❌ | ✅ | ✅ |
| Assign roles | ❌ | ✅ | ✅ |
| Delete the organisation | ❌ | ❌ | ✅ |

The table above is the target role matrix. Today an organisation is created with an
owner membership; invitations, co-owner/member management, manual bans, org-wide audit
and organisation deletion are not implemented yet. Platform-admin actions are audited.

## How it works

1. You create an organisation on the website.
2. The backend spins up a fresh Docker container running your own Proxyma proxy.
3. When you change the config in the dashboard, the backend saves it and pushes it to your proxy.
4. Your proxy sends its logs back to the backend, which streams them live to your browser.

```mermaid
flowchart LR
    UI[Dashboard<br/>Vue + TS] -- REST --> BE[Backend<br/>Kotlin + Spring]
    BE -- SSE logs --> UI
    BE -- spawns --> PX[Proxy container<br/>Rust]
    BE -- config --> NATS{{NATS JetStream}}
    NATS -- config --> PX
    PX -- logs --> NATS
    NATS -- logs --> BE
    BE --> PG[(PostgreSQL)]
    BE --> CH[(ClickHouse)]
```

The details live in [`docs/architecture.md`](docs/architecture.md).

## Tech stack

| Part | Tech | Why |
|---|---|---|
| Proxy | Rust | Fast, small and safe for something that sits in front of traffic |
| Backend | Kotlin + Spring (JDK 21) | Manages orgs, users, containers and config |
| Dashboard | Vue + TypeScript + Vite | Lightweight, quick to iterate on |
| Messaging | NATS JetStream | Durable delivery of config and logs between backend and proxies |
| App data | PostgreSQL | Users, orgs, roles, config, audit trail |
| Logs | ClickHouse | Built for append-heavy log data |
| Live logs | Server-Sent Events | One-way streaming, simpler and cheaper than WebSockets |
| Isolation | Docker | One container per organisation |

## Getting started

> Proxyma is in active development. The walking skeleton works end to end: register,
> create an organisation, provision a hardened proxy container, edit its JSON config
> and watch live request logs. Structured config editors, teams/invitations, persistent
> ban management, ClickHouse log history, org-wide audit, org deletion and per-org NATS
> credentials are still planned or in progress.

**You'll need:**
- JDK 21
- Bun (for the dashboard, via Vite)
- Rust and Cargo
- Docker (the backend uses it to spawn proxy containers)

1. Copy `backend/.env.example` to `backend/.env` and set `PROXYMA_JWT_SECRET`; the defaults connect to the
   Compose services and the host Docker daemon. Compose also reads `DB_PASSWORD` from this file.
2. Start the supporting services (PostgreSQL, ClickHouse, NATS)
```bash
docker compose --env-file backend/.env up -d
```
3. Build the proxy image the backend launches (default `proxyma-proxy:local`)
```bash
docker build -t proxyma-proxy:local ./proxy
```
4. Run the backend
```bash
cd backend
./run.sh
```
5. Run the dashboard
```bash
cd frontend
bun install
bun run dev
```
6. Open the dashboard (by default at `http://localhost:5173`), create an organisation, and you're in. The backend will spawn your proxy container from the image you just built. New proxies are bound to `127.0.0.1` on ports `20000-20999` and join the Compose `proxyma-data` network to reach NATS. To make proxies reachable on the LAN, set `PROXYMA_PROXY_BIND_ADDRESS=0.0.0.0` and `PROXYMA_PROXY_PUBLIC_HOST=<LAN IP or hostname>` in `backend/.env` and restart the backend; existing proxy containers must be recreated to pick up the new bind address. Set `PROXYMA_PROXY_UPSTREAM_DENY` in `backend/.env` to add extra forbidden upstream addresses/ports to the built-in infrastructure deny list. Host services used as upstreams must listen on `0.0.0.0` so the container can reach them through `host.docker.internal`.

Platform administration is **off by default**. To use `/admin`, set `PROXYMA_ADMIN_ENABLED=true`
in `backend/.env`, restart the backend, and grant your account platform-admin access:

```bash
cd backend
./gradlew bootRun --args='grant-admin you@example.com'
```

Optionally restrict the admin API to trusted networks with `PROXYMA_ADMIN_ALLOWED_CIDRS`.
While disabled, the dashboard treats `/admin` as unavailable and shows the normal not-found page.

## Tests

Backend tests use a throwaway PostgreSQL container through Testcontainers, so Docker must be
running:

```bash
cd backend
./gradlew test
```

The integration classes are skipped automatically when no Docker daemon is reachable. CI runs the
full suite on every push and pull request, and fails if any test was skipped, so a broken Docker
setup cannot silently hide integration coverage.

## Repository structure

```
proxyma/
├── proxy/      # The reverse proxy (Rust)
├── backend/    # Orgs, users, containers, config and logs (Kotlin + Spring)
├── frontend/   # The dashboard (Vue + TypeScript + Vite)
└── docs/       # Architecture, design decisions and more
```

## Documentation

The deeper stuff lives in [`docs/`](docs/):

- [Architecture](docs/architecture.md): how the pieces talk to each other
- [Design decisions](docs/design-decisions.md): why things are built the way they are, and the trade-offs
- [Security and isolation](docs/proxyma-security.md): how orgs are kept apart
- [Proxy configuration](docs/proxy-config.md): everything you can configure
- [API reference](docs/api.md): backend endpoints
- [Roadmap](docs/roadmap.md): what's built and what's next

## Roadmap

- [x] Walking skeleton: create an org, spawn a proxy, push a route, see live logs
- [x] Proxy features: rate limiting, detection, auto-blocking, zero-downtime config reload
- [ ] Reliable, isolated config delivery between backend and proxies — 🚧 control channel, acks, retries, hardening and reconciliation are done; per-org NATS credentials and org deletion are pending
- [ ] Teams, roles and audit trail — 🚧 auth, refresh rotation, rate limits, org switcher and platform audit are done; invitations, role management and org-wide audit are pending
- [ ] Searchable log history — 🚧 live SSE log streaming is done; ClickHouse history/search and stats are pending
- [ ] Persistent IP bans — 🚧 proxy KV ban enforcement and auto-ban reporting are done; backend persistence, ban API and dashboard are pending
- [x] Admin panel
- [ ] Release polish: demo, screenshots, contributor docs

Details are in [`docs/roadmap.md`](docs/roadmap.md).

## Contributing

Small contributions on the existing stuff are welcome once the project is off the ground. Until then, feel free to open an issue with ideas or questions.

## License

[MIT](LICENSE)
