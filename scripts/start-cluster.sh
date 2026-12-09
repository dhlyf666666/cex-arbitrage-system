#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT_DIR"

PID_FILE="$ROOT_DIR/.cluster-pids"
LOG_DIR="$ROOT_DIR/logs"
mkdir -p "$LOG_DIR"

if [[ -f "$PID_FILE" ]]; then
    echo "[ArbitrageOS v3.0] Stopping previous cluster processes..."
    "$ROOT_DIR/scripts/stop-cluster.sh" || true
fi

export ARB_CLUSTER_SECRET="${ARB_CLUSTER_SECRET:-arb-cluster-v3-local-hmac-token}"
export ARB_EXECUTION_MODE="${ARB_EXECUTION_MODE:-paper}"
export ARB_FEED_MODE="${ARB_FEED_MODE:-hybrid_auto}"

echo "[ArbitrageOS v3.0] Building release binaries (arb-control-api & arb-worker)..."
cargo build --release --workspace --bins

echo "[1/5] Starting Separated Backend API Services (Admin-API :8080 | Read-Only Desk-API :8081)..."
./target/release/arb-control-api --host 127.0.0.1 --admin-port 8080 --desk-port 8081 \
    > "$LOG_DIR/arb-control-api.log" 2>&1 &
echo $! >> "$PID_FILE"

sleep 1

echo "[2/5] Starting Execution Node #1: worker-tokyo-01 (ap-northeast-1 · Binance 2ms Affinity · :9091)..."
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

echo "[3/5] Starting Execution Node #2: worker-hk-02 (ap-east-1 · OKX 2ms Affinity · :9092)..."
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

echo "[4/5] Starting Execution Node #3: worker-sg-03 (ap-southeast-1 · Bybit 2ms Affinity · :9093)..."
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

echo "[5/5] Starting Separated Frontend Web Portals (Admin Web :3000 | Observation Desk Web :3001)..."
ARB_ADMIN_WEB_PORT=3000 \
ARB_DESK_WEB_PORT=3001 \
ARB_ADMIN_API_URL="http://127.0.0.1:8080" \
ARB_DESK_API_URL="http://127.0.0.1:8081" \
node "$ROOT_DIR/frontend/server.mjs" \
    > "$LOG_DIR/arb-frontend.log" 2>&1 &
echo $! >> "$PID_FILE"

echo ""
echo "================================================================================"
echo "  ArbitrageOS v3.0 Commercial Distributed Cluster Started Successfully!"
echo "================================================================================"
echo "  [Frontend] Admin Console Web     : http://127.0.0.1:3000/admin"
echo "  [Frontend] Observation Desk Web  : http://127.0.0.1:3001/desk"
echo "  [Backend]  Admin-API & Scheduler : http://127.0.0.1:8080/api/admin/fleet"
echo "  [Backend]  Read-Only Desk-API    : http://127.0.0.1:8081/api/desk/state"
echo "  [Workers]  3 Autonomous Nodes    : :9091 (Tokyo), :9092 (HK), :9093 (SG)"
echo "  [Logs]     $LOG_DIR/*.log  |  Stop all: ./scripts/stop-cluster.sh"
echo "================================================================================"
