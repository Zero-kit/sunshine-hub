FROM --platform=$BUILDPLATFORM debian:bookworm-slim AS web-gateway
ARG TARGETARCH
RUN set -eu; \
    case "$TARGETARCH" in \
        amd64) arch=x86_64; sha=7197fdc842c79445453a7ceff95d41a41046356477a17e81b038e3a1e9c1d0b8 ;; \
        arm64) arch=aarch64; sha=7356c56efb03a46a6b6625c1ef59d5de1a3133c0410e15f2a12c2c44d5fb6efd ;; \
        *) echo "Moonlight Web Stream does not publish a binary for $TARGETARCH" >&2; exit 1 ;; \
    esac; \
    apt-get update; apt-get install -y --no-install-recommends ca-certificates curl; \
    curl -fsSL --retry 3 "https://github.com/MrCreativ3001/moonlight-web-stream/releases/download/v3.0.2/moonlight-web-$arch-unknown-linux-musl.tar.gz" -o /tmp/gateway.tar.gz; \
    echo "$sha  /tmp/gateway.tar.gz" | sha256sum -c -; \
    mkdir /gateway; tar -xzf /tmp/gateway.tar.gz -C /gateway --strip-components=1; chmod +x /gateway/web-server; \
    curl -fsSL --retry 3 "https://raw.githubusercontent.com/MrCreativ3001/moonlight-web-stream/cb3de8864b12b43f7904967e64c24392a7fc44f2/LICENSE" -o /gateway/LICENSE; \
    echo "8b1ba204bb69a0ade2bfcf65ef294a920f6bb361b317dba43c7ef29d96332b9b  /gateway/LICENSE" | sha256sum -c -

FROM rust:1.85-bookworm AS build
WORKDIR /app
COPY Cargo.toml Cargo.lock ./
COPY src/ ./src/
COPY static/ ./static/
RUN cargo build --locked --release

FROM debian:bookworm-slim

ENV HUB_CONFIG=/data/hub.json \
    HUB_SETUP=1 \
    HUB_WEB_STREAM_BIN=/opt/moonlight-web-stream/web-server

LABEL com.sunshine-hub.moonlight-web-stream.source="https://github.com/MrCreativ3001/moonlight-web-stream/tree/v3.0.2"

WORKDIR /app
RUN mkdir -m 700 /data \
    && touch /data/.volume \
    && chown -R 10001:10001 /data
COPY --from=build /app/target/release/moonlight-hub /usr/local/bin/moonlight-hub
COPY --from=web-gateway /gateway/ /opt/moonlight-web-stream/

USER 10001:10001
HEALTHCHECK --interval=30s --timeout=5s --start-period=10s --retries=3 \
    CMD ["moonlight-hub", "--healthcheck"]
CMD ["moonlight-hub"]
