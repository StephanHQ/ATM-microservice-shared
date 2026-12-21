# syntax=docker/dockerfile:1.4
ARG RUST_VERSION=bookworm

# ==============================================================================
# Stage 1: Model Generation (Cached)
# ==============================================================================
FROM rust:${RUST_VERSION} AS modelgen-rust
WORKDIR /work
RUN apt-get update && apt-get install -y --no-install-recommends \
    build-essential pkg-config git protobuf-compiler ca-certificates \
    gawk sed dos2unix && rm -rf /var/lib/apt/lists/*
    
# Copy from Root context
COPY services/modelgen/rust/export_tables_as_rust_models.sh /usr/local/bin/gen_rust_models.sh
COPY greptimedb/init_tables.sql /greptimedb/init_tables.sql
RUN chmod +x /usr/local/bin/gen_rust_models.sh
RUN /usr/local/bin/gen_rust_models.sh /greptimedb/init_tables.sql /out/rust_models

# ==============================================================================
# Stage 2: Chef (Recipe Planning)
# ==============================================================================
FROM rust:${RUST_VERSION} AS chef
WORKDIR /app
RUN cargo install cargo-chef --locked
RUN apt-get update && apt-get install -y --no-install-recommends \
    protobuf-compiler libprotobuf-dev && rm -rf /var/lib/apt/lists/*

# 1. Copy Workspace Config
COPY Cargo.toml Cargo.lock ./

# 2. ISOLATION PATCH: Remove unrelated services to prevent cache invalidation
#    (Keep only the one we are building + shared libs)
RUN sed -i '/backtester_service/d' Cargo.toml && \
    sed -i '/convert_trades_service/d' Cargo.toml && \
    sed -i '/fetcher_bybit_service/d' Cargo.toml
#   (Note: We keep 'analytics_service' and 'shared/*' and 'rust_models')

# 3. Copy Shared Sources
COPY shared/ shared/
COPY rust_models/ rust_models/

# 4. Copy Target Service Source
COPY services/analytics_service/ services/analytics_service/

# 5. Overwrite with Generated Models
COPY --from=modelgen-rust /out/rust_models/src /app/rust_models/src

# 6. Prepare Recipe
RUN cargo chef prepare --recipe-path recipe.json

# ==============================================================================
# Stage 3: Cooker (Build Dependencies)
# ==============================================================================
FROM rust:${RUST_VERSION} AS cooker
WORKDIR /app
RUN apt-get update && apt-get install -y --no-install-recommends \
    protobuf-compiler libprotobuf-dev clang mold libssl-dev && rm -rf /var/lib/apt/lists/*

ENV CC=clang CXX=clang++

COPY --from=chef /app/recipe.json recipe.json

# Build dependencies - this layer is cached until Cargo.toml/lock changes
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/usr/local/cargo/git \
    --mount=type=cache,target=/app/target \
    cargo chef cook --release --recipe-path recipe.json

# ==============================================================================
# Stage 4: Builder (Compile Binary)
# ==============================================================================
FROM rust:${RUST_VERSION} AS builder
WORKDIR /app
RUN apt-get update && apt-get install -y --no-install-recommends \
    protobuf-compiler libprotobuf-dev clang mold libssl-dev && rm -rf /var/lib/apt/lists/*

ENV CC=clang CXX=clang++

# 1. Repeat Copy & Patch (Must match Chef stage exactly)
COPY Cargo.toml Cargo.lock ./
RUN sed -i '/backtester_service/d' Cargo.toml && \
    sed -i '/convert_trades_service/d' Cargo.toml && \
    sed -i '/fetcher_bybit_service/d' Cargo.toml

# 2. Copy Sources
COPY shared/ shared/
COPY rust_models/ rust_models/
COPY services/analytics_service/ services/analytics_service/
COPY --from=modelgen-rust /out/rust_models/src /app/rust_models/src

# 3. Build
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/usr/local/cargo/git \
    --mount=type=cache,target=/app/target \
    cargo build --release --bin analytics_service && \
    cp target/release/analytics_service /usr/local/bin/server

# ==============================================================================
# Stage 5: Runtime
# ==============================================================================
FROM debian:bookworm-slim
ENV TZ=UTC

RUN apt-get update && apt-get install -y --no-install-recommends \
    ca-certificates tzdata curl libssl-dev && \
    rm -rf /var/lib/apt/lists/*

WORKDIR /app
COPY --from=builder /usr/local/bin/server /usr/local/bin/analytics_service
# (Optional) Copy default config if needed, though Docker Compose usually mounts this
COPY services/analytics_service/config/ /app/config/

ENTRYPOINT ["/usr/local/bin/analytics_service"]