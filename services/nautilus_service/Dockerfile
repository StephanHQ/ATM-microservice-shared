# syntax=docker/dockerfile:1.4
#
# NautilusTrader service — pure Rust binary, no Python.
# Two-stage build: compile in rust:latest, run in debian:bookworm-slim.

# ── Build stage ───────────────────────────────────────────────────────────────
FROM rust:latest AS builder

WORKDIR /build

# Copy the standalone nautilus_service workspace.
# Shared crates are needed because Cargo.toml references them by path.
COPY shared/indicators_core   /build/shared/indicators_core
COPY shared/strategy_core     /build/shared/strategy_core
COPY shared/trading_specs     /build/shared/trading_specs
COPY shared/historical_events /build/shared/historical_events

COPY services/nautilus_service /build/services/nautilus_service

WORKDIR /build/services/nautilus_service

# Redirect cargo output to /build/target so the cache mount and cp paths align.
ENV CARGO_TARGET_DIR=/build/target

# Build all binaries with Cargo registry cache mounted.
# The --release build is what we ship.
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/build/target \
    cargo build --release --bin nautilus_service --bin catalog_builder --bin backtest_runner --bin historical_aggregator && \
    # Copy out of the cache-mounted target dir before it's unmounted.
    cp /build/target/release/nautilus_service        /nautilus_service && \
    cp /build/target/release/catalog_builder         /catalog_builder && \
    cp /build/target/release/backtest_runner         /backtest_runner && \
    cp /build/target/release/historical_aggregator   /historical_aggregator

# ── Runtime stage ─────────────────────────────────────────────────────────────
FROM debian:trixie-slim

RUN apt-get update && apt-get install -y --no-install-recommends \
      ca-certificates libssl3 curl && \
    rm -rf /var/lib/apt/lists/*

COPY --from=builder /nautilus_service        /usr/local/bin/nautilus_service
COPY --from=builder /catalog_builder         /usr/local/bin/catalog_builder
COPY --from=builder /backtest_runner         /usr/local/bin/backtest_runner
COPY --from=builder /historical_aggregator   /usr/local/bin/historical_aggregator

COPY services/nautilus_service/config/ /app/config/

RUN mkdir -p /data/catalog

ENV NODE_CONFIG=/app/config/node.toml

HEALTHCHECK --interval=10s --timeout=5s --start-period=60s --retries=6 \
    CMD pgrep nautilus_service || exit 1

CMD ["/usr/local/bin/nautilus_service"]
