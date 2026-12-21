# services/catalog_service/Dockerfile
# syntax=docker/dockerfile:1.4
ARG RUST_VERSION=bookworm

FROM rust:${RUST_VERSION} AS builder
WORKDIR /app

COPY Cargo.toml Cargo.lock ./
COPY shared/ shared/

RUN --mount=type=cache,id=cat-reg,target=/usr/local/cargo/registry \
    --mount=type=cache,id=cat-target,target=/app/target \
    cargo build --release --package indicators_core --bin catalog_server --features server && \
    cp target/release/catalog_server /app/catalog_server

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y ca-certificates && rm -rf /var/lib/apt/lists/*

COPY --from=builder /app/catalog_server /usr/local/bin/catalog_server

ENV CATALOG_ADDR=0.0.0.0:8080
EXPOSE 8080
CMD ["catalog_server"]
