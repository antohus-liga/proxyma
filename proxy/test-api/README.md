# Proxyma test API

Two tiny FastAPI services for manually testing proxy routing through
[`proxy-config.json`](proxy-config.json):

| Service | File | Port | Endpoints |
|---|---|---|---|
| Orders | `service_a.py` | `3101` | `GET /health`, `GET /orders/{order_id}` |
| Users | `service_b.py` | `3102` | `GET /health`, `GET /users/{user_id}` |

The proxy config strips the `/service-a` and `/service-b` prefixes before forwarding:

- `/service-a/*` -> `http://127.0.0.1:3101/*`
- `/service-b/*` -> `http://127.0.0.1:3102/*`

## Run

First install the Python dependencies once:

```bash
cd proxy/test-api
uv sync
```

Start the two microservices in separate terminals:

```bash
cd proxy/test-api
uv run uvicorn service_a:app --host 127.0.0.1 --port 3101
```

```bash
cd proxy/test-api
uv run uvicorn service_b:app --host 127.0.0.1 --port 3102
```

Start the proxy in standalone mode in a third terminal. It loads the JSON config
directly, so NATS is disabled for this test:

```bash
cd proxy
set -a; . ./.env; set +a
unset PROXYMA_NATS_URL
PROXYMA_CONFIG_FILE=./test-api/proxy-config.json cargo run
```

## Try it

```bash
curl http://127.0.0.1:8080/service-a/health
curl http://127.0.0.1:8080/service-a/orders/1
curl http://127.0.0.1:8080/service-b/health
curl http://127.0.0.1:8080/service-b/users/2
```

Expected responses:

```json
{"service":"orders","status":"ok"}
{"id":1,"item":"keyboard","quantity":2}
{"service":"users","status":"ok"}
{"id":2,"name":"Linus Torvalds","role":"member"}
```

Unknown IDs return the upstream's `404` JSON, and unmatched paths return the proxy's `404`.
