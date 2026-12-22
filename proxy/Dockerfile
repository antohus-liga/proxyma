FROM rust:1.99.0-slim-bookworm AS builder

RUN apt-get update \
    && apt-get install -y --no-install-recommends build-essential ca-certificates \
    && rm -rf /var/lib/apt/lists/*

WORKDIR /build

COPY Cargo.toml Cargo.lock ./
COPY src ./src
COPY schema ./schema

RUN cargo build --release --locked --bin proxyma-proxy

FROM debian:bookworm-slim AS runtime

RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/*

COPY --from=builder /build/target/release/proxyma-proxy /usr/local/bin/proxyma-proxy

LABEL org.opencontainers.image.title="Proxyma proxy" \
      org.opencontainers.image.description="Per-organisation reverse proxy for Proxyma" \
      org.opencontainers.image.licenses="MIT"

# The backend supplies the organisation ID, NATS connection and deny list.
# This default keeps the listener reachable through the container's published port.
ENV PROXYMA_LISTEN_ADDR=0.0.0.0:8080

EXPOSE 8080

USER 65532:65532

ENTRYPOINT ["/usr/local/bin/proxyma-proxy"]
