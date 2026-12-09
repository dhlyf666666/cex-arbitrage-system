# ArbitrageOS Core Engine & Admin Control-Plane Image (cex-arbitrage-system -> arb-admin-api :8080)
# Sibling repositories have their own standalone Dockerfiles:
#   - https://github.com/dhlyf666666/cex-arbitrage-worker
#   - https://github.com/dhlyf666666/cex-arbitrage-desk-api
#   - https://github.com/dhlyf666666/cex-arbitrage-admin-web
#   - https://github.com/dhlyf666666/cex-arbitrage-desk-web
FROM rust:1-bookworm AS builder

WORKDIR /app

COPY Cargo.toml Cargo.lock ./
COPY crates/arb-types/Cargo.toml ./crates/arb-types/Cargo.toml
COPY crates/arb-runtime/Cargo.toml ./crates/arb-runtime/Cargo.toml
COPY crates/arb-admin-api/Cargo.toml ./crates/arb-admin-api/Cargo.toml
RUN mkdir -p src crates/arb-types/src crates/arb-runtime/src crates/arb-admin-api/src \
    && echo "fn main() {}" > src/main.rs \
    && echo "" > src/lib.rs \
    && echo "" > crates/arb-types/src/lib.rs \
    && echo "" > crates/arb-runtime/src/lib.rs \
    && echo "fn main() {}" > crates/arb-admin-api/src/main.rs \
    && cargo build --release --workspace \
    && rm -rf src crates/arb-types/src crates/arb-runtime/src crates/arb-admin-api/src

COPY crates ./crates
COPY config ./config
COPY src ./src
RUN touch crates/arb-types/src/lib.rs crates/arb-runtime/src/lib.rs \
          crates/arb-admin-api/src/main.rs src/lib.rs src/main.rs \
    && cargo build --release -p arb-admin-api --bin arb-admin-api

FROM debian:bookworm-slim

RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates curl \
    && rm -rf /var/lib/apt/lists/* \
    && useradd -m -u 10001 arb

WORKDIR /app
COPY --from=builder /app/target/release/arb-admin-api /usr/local/bin/arb-admin-api
COPY config ./config
RUN mkdir -p /app/data && chown -R arb:arb /app

USER arb
EXPOSE 8080

ENV ARB_EXECUTION_MODE=paper
ENV ARB_FEED_MODE=hybrid_auto
ENV ARB_SERVER_HOST=0.0.0.0
ENV ARB_DATA_DIR=/app/data
ENV RUST_LOG=info,cex_arbitrage_system=info,arb_admin_api=info

ENTRYPOINT ["arb-admin-api"]
CMD ["--host", "0.0.0.0", "--port", "8080"]
