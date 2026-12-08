FROM --platform=$BUILDPLATFORM node:26.4.0-bookworm-slim AS node

FROM --platform=$BUILDPLATFORM rust:1.99.0-bookworm AS web-gateway
ENV RUSTUP_TOOLCHAIN=1.99.0
COPY --from=node /usr/local/bin/node /usr/local/bin/node
COPY --from=node /usr/local/lib/node_modules/npm/ /usr/local/lib/node_modules/npm/
RUN ln -s ../lib/node_modules/npm/bin/npm-cli.js /usr/local/bin/npm \
    && rustup target add wasm32-unknown-unknown \
    && cargo install --locked wasm-bindgen-cli --version 0.2.128

WORKDIR /src/moonlight-web-stream
COPY vendor/moonlight-web-stream/package.json vendor/moonlight-web-stream/package-lock.json ./
RUN npm ci
COPY vendor/moonlight-common-rust/ /src/moonlight-common-rust/
COPY vendor/moonlight-web-stream/ ./
RUN npm run build

ARG BUILDARCH
ARG TARGETARCH
RUN set -eu; \
    case "$TARGETARCH" in \
        amd64) arch=x86_64 ;; \
        arm64) arch=aarch64 ;; \
        *) echo "Unsupported Moonlight Web Stream target: $TARGETARCH" >&2; exit 1 ;; \
    esac; \
    target="$arch-unknown-linux-gnu"; \
    if [ "$BUILDARCH" = "$TARGETARCH" ]; then \
        cargo build --locked --release; \
        binary=target/release/web-server; \
    else \
        apt-get update; \
        apt-get install -y --no-install-recommends "gcc-$arch-linux-gnu" "libc6-dev-$TARGETARCH-cross"; \
        rm -rf /var/lib/apt/lists/*; \
        rustup target add "$target"; \
        CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=aarch64-linux-gnu-gcc \
        CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER=x86_64-linux-gnu-gcc \
        cargo build --locked --release --target "$target"; \
        binary="target/$target/release/web-server"; \
    fi; \
    install -Dm755 "$binary" /gateway/web-server; \
    mv dist /gateway/static; \
    install -Dm644 LICENSE /gateway/LICENSE; \
    install -Dm644 ../moonlight-common-rust/LICENSE /gateway/LICENSE.moonlight-common-rust

FROM --platform=$BUILDPLATFORM rust:1.85-bookworm AS build
WORKDIR /app
COPY Cargo.toml Cargo.lock ./
COPY src/ ./src/
COPY static/ ./static/
ARG BUILDARCH
ARG TARGETARCH
RUN set -eu; \
    if [ "$BUILDARCH" = "$TARGETARCH" ]; then \
        cargo build --locked --release; \
        binary=target/release/moonlight-hub; \
    else \
        case "$TARGETARCH" in \
            amd64) arch=x86_64 ;; \
            arm64) arch=aarch64 ;; \
            *) echo "Unsupported Sunshine Hub target: $TARGETARCH" >&2; exit 1 ;; \
        esac; \
        target="$arch-unknown-linux-gnu"; \
        apt-get update; \
        apt-get install -y --no-install-recommends "gcc-$arch-linux-gnu" "libc6-dev-$TARGETARCH-cross"; \
        rm -rf /var/lib/apt/lists/*; \
        rustup target add "$target"; \
        CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=aarch64-linux-gnu-gcc \
        CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER=x86_64-linux-gnu-gcc \
        cargo build --locked --release --target "$target"; \
        binary="target/$target/release/moonlight-hub"; \
    fi; \
    install -Dm755 "$binary" /hub/moonlight-hub
RUN install -dm700 /hub/rootfs/data && touch /hub/rootfs/data/.volume

FROM debian:bookworm-slim

ENV HUB_CONFIG=/data/hub.json \
    HUB_SETUP=1 \
    HUB_WEB_STREAM_BIN=/opt/moonlight-web-stream/web-server

LABEL com.sunshine-hub.moonlight-web-stream.source="https://github.com/MrCreativ3001/moonlight-web-stream/tree/v3.0.2"

WORKDIR /app
COPY --from=build --chown=10001:10001 /hub/rootfs/ /
COPY --from=build /hub/moonlight-hub /usr/local/bin/moonlight-hub
COPY --from=web-gateway /gateway/ /opt/moonlight-web-stream/

USER 10001:10001
HEALTHCHECK --interval=30s --timeout=5s --start-period=10s --retries=3 \
    CMD ["moonlight-hub", "--healthcheck"]
CMD ["moonlight-hub"]
