FROM rust:1.85-bookworm AS build
WORKDIR /app
COPY Cargo.toml Cargo.lock ./
COPY src/ ./src/
COPY static/ ./static/
RUN cargo build --locked --release

FROM debian:bookworm-slim

ENV HUB_CONFIG=/data/hub.json \
    HUB_SETUP=1

WORKDIR /app
RUN mkdir -m 700 /data \
    && touch /data/.volume \
    && chown -R 10001:10001 /data
COPY --from=build /app/target/release/moonlight-hub /usr/local/bin/moonlight-hub

USER 10001:10001
HEALTHCHECK --interval=30s --timeout=5s --start-period=10s --retries=3 \
    CMD ["moonlight-hub", "--healthcheck"]
CMD ["moonlight-hub"]
