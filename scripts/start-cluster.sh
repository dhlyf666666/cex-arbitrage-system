#!/usr/bin/env bash
set -euo pipefail

# Prefer rustup toolchain (~/.cargo/bin) ahead of Homebrew system rustc if present
if [[ -d "$HOME/.cargo/bin" ]]; then
    export PATH="$HOME/.cargo/bin:$PATH"
fi

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT_DIR"

PID_FILE="$ROOT_DIR/.cluster-pids"
LOG_DIR="$ROOT_DIR/logs"
mkdir -p "$LOG_DIR"

if [[ -f "$PID_FILE" ]]; then
    echo "[ArbitrageOS v4.0] Stopping previous cluster processes..."
    "$ROOT_DIR/scripts/stop-cluster.sh" || true
fi

export ARB_CLUSTER_SECRET="${ARB_CLUSTER_SECRET:-arb-cluster-v4-local-hmac-token}"
export ARB_EXECUTION_MODE="${ARB_EXECUTION_MODE:-paper}"
export ARB_FEED_MODE="${ARB_FEED_MODE:-hybrid_auto}"

echo "[ArbitrageOS v4.0] Building 6-crate workspace release binaries (arb-admin-api, arb-desk-api, arb-worker)..."
cargo build --release --workspace --bins

echo "[1/7] Starting Standalone Admin Control-Plane API (arb-admin-api :8080)..."
./target/release/arb-admin-api \
    --host 127.0.0.1 \
    --port 8080 \
    --desk-api-url "http://127.0.0.1:8081" \
    > "$LOG_DIR/arb-admin-api.log" 2>&1 &
echo $! >> "$PID_FILE"

sleep 1

echo "[2/7] Starting Standalone Read-Only Observation Desk API (arb-desk-api :8081 -> upstream :8080)..."
./target/release/arb-desk-api \
    --host 127.0.0.1 \
    --port 8081 \
    --admin-upstream "http://127.0.0.1:8080" \
    > "$LOG_DIR/arb-desk-api.log" 2>&1 &
echo $! >> "$PID_FILE"

echo "[3/7] Starting Execution Node #1: worker-tokyo-01 (ap-northeast-1 · Binance 2ms Affinity · :9091)..."
ARB_DATA_DIR="$ROOT_DIR/data/workers/worker-tokyo-01" \
./target/release/arb-worker \
    --node-id worker-tokyo-01 \
    --region ap-northeast-1 \
    --zone apne1-az4 \
    --control-url http://127.0.0.1:8080 \
    --listen-port 9091 \
    --shards 4 \
    --binance-rtt-ms 2 \
    --okx-rtt-ms 19 \
    --bybit-rtt-ms 24 \
    > "$LOG_DIR/worker-tokyo-01.log" 2>&1 &
echo $! >> "$PID_FILE"

echo "[4/7] Starting Execution Node #2: worker-hk-02 (ap-east-1 · OKX 2ms Affinity · :9092)..."
ARB_DATA_DIR="$ROOT_DIR/data/workers/worker-hk-02" \
./target/release/arb-worker \
    --node-id worker-hk-02 \
    --region ap-east-1 \
    --zone ape1-az2 \
    --control-url http://127.0.0.1:8080 \
    --listen-port 9092 \
    --shards 4 \
    --binance-rtt-ms 18 \
    --okx-rtt-ms 2 \
    --bybit-rtt-ms 14 \
    > "$LOG_DIR/worker-hk-02.log" 2>&1 &
echo $! >> "$PID_FILE"

echo "[5/7] Starting Execution Node #3: worker-sg-03 (ap-southeast-1 · Bybit 2ms Affinity · :9093)..."
ARB_DATA_DIR="$ROOT_DIR/data/workers/worker-sg-03" \
./target/release/arb-worker \
    --node-id worker-sg-03 \
    --region ap-southeast-1 \
    --zone apse1-az1 \
    --control-url http://127.0.0.1:8080 \
    --listen-port 9093 \
    --shards 4 \
    --binance-rtt-ms 22 \
    --okx-rtt-ms 15 \
    --bybit-rtt-ms 2 \
    > "$LOG_DIR/worker-sg-03.log" 2>&1 &
echo $! >> "$PID_FILE"

echo "[6/7] Starting Standalone Admin Console Web Service (apps/admin-web :3000 -> :8080)..."
ARB_ADMIN_WEB_PORT=3000 \
ARB_ADMIN_API_URL="http://127.0.0.1:8080" \
node "$ROOT_DIR/apps/admin-web/server.mjs" \
    > "$LOG_DIR/arb-admin-web.log" 2>&1 &
echo $! >> "$PID_FILE"

echo "[7/7] Starting Standalone Read-Only Observation Desk Web Service (apps/desk-web :3001 -> :8081)..."
ARB_DESK_WEB_PORT=3001 \
ARB_DESK_API_URL="http://127.0.0.1:8081" \
node "$ROOT_DIR/apps/desk-web/server.mjs" \
    > "$LOG_DIR/arb-desk-web.log" 2>&1 &
echo $! >> "$PID_FILE"

echo ""
echo "================================================================================"
echo "  ArbitrageOS v4.0 — 7 Physically Separated Cluster Processes Running!"
echo "================================================================================"
echo "  [1] Admin Console Web (Independent)    : http://127.0.0.1:3000"
echo "      -> Login: admin / admin123 | risk / risk123 | trader / trader123"
echo "      -> Security: Viewer (auditor) accounts are REJECTED (HTTP 403)"
echo "  [2] Observation Desk Web (Independent) : http://127.0.0.1:3001"
echo "      -> Login: auditor / auditor123 (Strictly Read-Only, Zero Admin/Mutation)"
echo "  [3] Standalone Admin-API Process       : http://127.0.0.1:8080"
echo "  [4] Standalone Read-Only Desk-API      : http://127.0.0.1:8081"
echo "  [5] Autonomous arb-worker Nodes (x3)   : :9091 (Tokyo), :9092 (HK), :9093 (SG)"
echo "  [Logs] $LOG_DIR/*.log  |  Stop all: ./scripts/stop-cluster.sh"
echo "================================================================================"
