# Stage 1: Build optimized Rust release binaries (ArbitrageOS v3.0 5-Crate Distributed Workspace)
# Pure headless backend image — zero embedded frontend HTML/CSS/JS (Frontend lives in frontend/Dockerfile)
FROM rust:1-bookworm AS builder

WORKDIR /app

# Cache workspace dependency compilation with locked versions across all 5 crates
COPY Cargo.toml Cargo.lock ./
COPY crates/arb-types/Cargo.toml ./crates/arb-types/Cargo.toml
COPY crates/arb-runtime/Cargo.toml ./crates/arb-runtime/Cargo.toml
COPY crates/arb-control-api/Cargo.toml ./crates/arb-control-api/Cargo.toml
COPY crates/arb-worker/Cargo.toml ./crates/arb-worker/Cargo.toml
RUN mkdir -p src crates/arb-types/src crates/arb-runtime/src crates/arb-control-api/src crates/arb-worker/src \
    && echo "fn main() {}" > src/main.rs \
    && echo "" > src/lib.rs \
    && echo "" > crates/arb-types/src/lib.rs \
    && echo "" > crates/arb-runtime/src/lib.rs \
    && echo "fn main() {}" > crates/arb-control-api/src/main.rs \
    && echo "fn main() {}" > crates/arb-worker/src/main.rs \
    && cargo build --release --workspace \
    && rm -rf src crates/arb-types/src crates/arb-runtime/src crates/arb-control-api/src crates/arb-worker/src

# Build full 5-crate workspace (arb-control-api, arb-worker, and local dev cluster launcher)
COPY crates ./crates
COPY config ./config
COPY src ./src
RUN touch crates/arb-types/src/lib.rs crates/arb-runtime/src/lib.rs \
          crates/arb-control-api/src/main.rs crates/arb-worker/src/main.rs \
          src/lib.rs src/main.rs \
    && cargo build --release --workspace --bins

# Stage 2: Minimal hardened runtime image containing arb-control-api & arb-worker binaries
FROM debian:bookworm-slim

RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates curl \
    && rm -rf /var/lib/apt/lists/* \
    && useradd -m -u 10001 arb

WORKDIR /app
COPY --from=builder /app/target/release/arb-control-api /usr/local/bin/arb-control-api
COPY --from=builder /app/target/release/arb-worker /usr/local/bin/arb-worker
COPY --from=builder /app/target/release/cex-arbitrage-system /usr/local/bin/cex-arbitrage-system
COPY config ./config
RUN mkdir -p /app/data && chown -R arb:arb /app

USER arb
EXPOSE 8080 8081 9091

ENV ARB_EXECUTION_MODE=paper
ENV ARB_FEED_MODE=hybrid_auto
ENV ARB_SERVER_HOST=0.0.0.0
ENV ARB_DATA_DIR=/app/data
ENV RUST_LOG=info,cex_arbitrage_system=info,arb_control_api=info,arb_worker=info

ENTRYPOINT ["arb-control-api"]
