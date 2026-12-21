# services/indicator_keys_service/Dockerfile
# syntax=docker/dockerfile:1.4
ARG RUST_VERSION=bookworm

FROM rust:${RUST_VERSION} AS builder
WORKDIR /app

COPY Cargo.toml Cargo.lock ./
COPY shared/ shared/

RUN --mount=type=cache,id=ik-reg,target=/usr/local/cargo/registry \
    --mount=type=cache,id=ik-target,target=/app/target \
    cargo build --release --package indicators_core --bin indicator_keys --features server && \
    cp target/release/indicator_keys /app/indicator_keys

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y ca-certificates && rm -rf /var/lib/apt/lists/*

COPY --from=builder /app/indicator_keys /usr/local/bin/indicator_keys

ENV INDICATOR_KEYS_ADDR=0.0.0.0:8081
EXPOSE 8081
CMD ["indicator_keys"]
