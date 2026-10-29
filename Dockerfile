# syntax=docker/dockerfile:1

FROM node:24-bookworm AS frontend
WORKDIR /web
COPY sisyphus-web/package.json sisyphus-web/package-lock.json ./
RUN npm ci
COPY sisyphus-web/ ./
RUN npm run build

FROM rust:1-bookworm AS builder
WORKDIR /app
COPY Cargo.toml Cargo.lock ./
COPY sisyphus-proto/ ./sisyphus-proto/
COPY sisyphus-model/ ./sisyphus-model/
COPY sisyphus-storage/ ./sisyphus-storage/
COPY sisyphus-store/ ./sisyphus-store/
COPY sisyphus-server/ ./sisyphus-server/
COPY sisyphus-agent/ ./sisyphus-agent/
COPY sisyphus-codegen/ ./sisyphus-codegen/
COPY --from=frontend /web/dist ./sisyphus-web/dist
RUN SISYPHUS_SKIP_WEB_BUILD=1 cargo build --locked --release -p sisyphus-server --no-default-features

FROM debian:bookworm-slim AS runtime
RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        git subversion ca-certificates tini wget \
    && rm -rf /var/lib/apt/lists/*

RUN useradd --system --create-home --home-dir /data --shell /usr/sbin/nologin sisyphus \
    && install -d -o sisyphus -g sisyphus -m 0700 /config /data

COPY --from=builder /app/target/release/sisyphus-server /usr/local/bin/sisyphus-server

USER sisyphus
VOLUME ["/config", "/data"]
EXPOSE 8080 50051
HEALTHCHECK --interval=30s --timeout=3s --start-period=10s --retries=3 \
    CMD address="${SISYPHUS_REST_ADDR:-0.0.0.0:8080}"; \
        case "$address" in \
            0.0.0.0:*) address="127.0.0.1:${address##*:}" ;; \
            \[::\]:*) address="[::1]:${address##*:}" ;; \
        esac; \
        wget --quiet --tries=1 --spider \
            "${SISYPHUS_HEALTHCHECK_URL:-http://${address}/healthz}" || exit 1

ENV SISYPHUS_CONFIG_DIR=/config
ENV SISYPHUS_DATA_DIR=/data
ENTRYPOINT ["/usr/bin/tini", "--", "sisyphus-server"]
