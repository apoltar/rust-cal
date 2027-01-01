FROM rust:1.85-slim-bookworm AS builder
WORKDIR /app

COPY Cargo.toml ./
COPY src ./src
COPY templates ./templates
COPY static ./static

RUN cargo build --release

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --system --uid 10001 --home /data --shell /usr/sbin/nologin rustcal \
    && mkdir -p /data && chown rustcal:rustcal /data

COPY --from=builder /app/target/release/rustcal /usr/local/bin/rustcal

USER rustcal
WORKDIR /data
VOLUME ["/data"]

ENV RUSTCAL_BIND=0.0.0.0:3000
ENV RUSTCAL_DB=/data/rustcal.db
EXPOSE 3000

ENTRYPOINT ["/usr/local/bin/rustcal", "serve"]
