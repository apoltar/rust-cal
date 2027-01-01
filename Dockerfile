FROM rust:bookworm AS builder
WORKDIR /app

# Cache Cargo dependency build layer so code/template deploys finish fast
COPY Cargo.toml Cargo.lock ./
RUN mkdir src \
    && echo "fn main() {}" > src/main.rs \
    && echo "" > src/lib.rs \
    && cargo build --release \
    && rm -rf src target/release/deps/rustcal* target/release/deps/librustcal* target/release/.fingerprint/rustcal* target/release/rustcal*

COPY src ./src
COPY templates ./templates
COPY static ./static

RUN touch src/main.rs src/lib.rs \
    && cargo build --release \
    && ./target/release/rustcal --version

FROM debian:bookworm-slim
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates curl gosu \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --system --uid 10001 --home /data --shell /usr/sbin/nologin rustcal \
    && mkdir -p /data && chown -R rustcal:rustcal /data

COPY --from=builder /app/target/release/rustcal /usr/local/bin/rustcal

WORKDIR /data
VOLUME ["/data"]

ENV RUSTCAL_BIND=0.0.0.0:3000
ENV RUSTCAL_DB=/data/rustcal.db
EXPOSE 3000

HEALTHCHECK --interval=30s --timeout=5s --start-period=10s --retries=3 \
    CMD curl -fsS http://127.0.0.1:3000/healthz || exit 1

ENTRYPOINT ["sh", "-c", "chown -R rustcal:rustcal /data && exec gosu rustcal /usr/local/bin/rustcal serve"]
