# Stage 1: Build optimized Rust release binary (ArbitrageOS v2.0 Multi-Crate Workspace)
FROM rust:1-bookworm AS builder

WORKDIR /app

# Cache workspace dependency compilation with locked versions
COPY Cargo.toml Cargo.lock ./
COPY crates/arb-types/Cargo.toml ./crates/arb-types/Cargo.toml
COPY crates/arb-runtime/Cargo.toml ./crates/arb-runtime/Cargo.toml
RUN mkdir -p src crates/arb-types/src crates/arb-runtime/src \
    && echo "fn main() {}" > src/main.rs \
    && echo "" > src/lib.rs \
    && echo "" > crates/arb-types/src/lib.rs \
    && echo "" > crates/arb-runtime/src/lib.rs \
    && cargo build --release \
    && rm -rf src crates/arb-types/src crates/arb-runtime/src

# Build full workspace (including crates/, embedded Web UI assets, and default config)
COPY crates ./crates
COPY config ./config
COPY web ./web
COPY src ./src
RUN touch crates/arb-types/src/lib.rs crates/arb-runtime/src/lib.rs src/lib.rs src/main.rs \
    && cargo build --release

# Stage 2: Minimal hardened runtime image
FROM debian:bookworm-slim

RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates curl \
    && rm -rf /var/lib/apt/lists/* \
    && useradd -m -u 10001 arb

WORKDIR /app
COPY --from=builder /app/target/release/cex-arbitrage-system /usr/local/bin/cex-arbitrage-system
COPY config ./config
RUN mkdir -p /app/data && chown -R arb:arb /app

USER arb
EXPOSE 8080

ENV ARB_EXECUTION_MODE=paper
ENV ARB_FEED_MODE=hybrid_auto
ENV ARB_SERVER_HOST=0.0.0.0
ENV ARB_SERVER_PORT=8080
ENV ARB_DATA_DIR=/app/data
ENV RUST_LOG=info,cex_arbitrage_system=info

HEALTHCHECK --interval=15s --timeout=3s --start-period=5s --retries=3 \
    CMD curl -fsS http://127.0.0.1:8080/api/health || exit 1

ENTRYPOINT ["cex-arbitrage-system"]
