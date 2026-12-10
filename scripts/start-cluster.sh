#!/usr/bin/env bash
set -euo pipefail

# Prefer rustup toolchain (~/.cargo/bin) ahead of Homebrew system rustc if present
if [[ -d "$HOME/.cargo/bin" ]]; then
    export PATH="$HOME/.cargo/bin:$PATH"
fi

CORE_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
PARENT_DIR="$(cd "$CORE_DIR/.." && pwd)"

WORKER_DIR="${ARB_WORKER_REPO_DIR:-$PARENT_DIR/cex-arbitrage-worker}"
DESK_API_DIR="${ARB_DESK_API_REPO_DIR:-$PARENT_DIR/cex-arbitrage-desk-api}"
ADMIN_WEB_DIR="${ARB_ADMIN_WEB_REPO_DIR:-$PARENT_DIR/cex-arbitrage-admin-web}"
DESK_WEB_DIR="${ARB_DESK_WEB_REPO_DIR:-$PARENT_DIR/cex-arbitrage-desk-web}"

PID_FILE="$CORE_DIR/.cluster-pids"
LOG_DIR="$CORE_DIR/logs"
mkdir -p "$LOG_DIR"

if [[ -f "$PID_FILE" ]]; then
    echo "[ArbitrageOS v4.0 Suite] Stopping previous cluster processes..."
    "$CORE_DIR/scripts/stop-cluster.sh" || true
fi

# Auto-clone or fast-forward update sibling repositories so all 5 repos stay synchronized
ensure_sibling_repo() {
    local dir="$1"
    local repo_name="$2"
    if [[ ! -d "$dir" ]]; then
        echo "[ArbitrageOS Multi-Repo] Cloning sibling repository dhlyf666666/${repo_name} -> ${dir} ..."
        git clone "https://github.com/dhlyf666666/${repo_name}.git" "$dir"
    elif [[ -d "$dir/.git" && "${ARB_SKIP_AUTO_PULL:-0}" != "1" ]]; then
        if [[ -z "$(git -C "$dir" status --porcelain 2>/dev/null || true)" ]]; then
            echo "[ArbitrageOS Multi-Repo] Syncing latest origin/main for ${repo_name} (${dir}) ..."
            git -C "$dir" pull --ff-only origin main || echo "[WARN] Auto-pull skipped for ${repo_name} (offline or diverged)"
        fi
    fi
    if [[ -d "$dir/.git" ]]; then
        echo "[ArbitrageOS Multi-Repo] ${repo_name} @ $(git -C "$dir" rev-parse --short HEAD 2>/dev/null || echo 'unknown')"
    fi
}

echo "[ArbitrageOS Multi-Repo] cex-arbitrage-system @ $(git -C "$CORE_DIR" rev-parse --short HEAD 2>/dev/null || echo 'unknown')"
ensure_sibling_repo "$WORKER_DIR" "cex-arbitrage-worker"
ensure_sibling_repo "$DESK_API_DIR" "cex-arbitrage-desk-api"
ensure_sibling_repo "$ADMIN_WEB_DIR" "cex-arbitrage-admin-web"
ensure_sibling_repo "$DESK_WEB_DIR" "cex-arbitrage-desk-web"

export ARB_CLUSTER_SECRET="${ARB_CLUSTER_SECRET:-arb-cluster-v4-local-hmac-token}"
export ARB_EXECUTION_MODE="${ARB_EXECUTION_MODE:-paper}"
export ARB_FEED_MODE="${ARB_FEED_MODE:-hybrid_auto}"

SHARED_TARGET="${CARGO_TARGET_DIR:-$PARENT_DIR/.arbitrageos-target}"

echo "[Build 1/3] Building Core Control-Plane repo (cex-arbitrage-system -> arb-admin-api)..."
cargo build --release --target-dir "$SHARED_TARGET" --manifest-path "$CORE_DIR/Cargo.toml" -p arb-admin-api --bin arb-admin-api

echo "[Build 2/3] Building Standalone Read-Only Desk-API repo (cex-arbitrage-desk-api -> arb-desk-api)..."
cargo build --release --target-dir "$SHARED_TARGET" --manifest-path "$DESK_API_DIR/Cargo.toml" --bin arb-desk-api

echo "[Build 3/3] Building Autonomous Execution Worker repo (cex-arbitrage-worker -> arb-worker)..."
cargo build --release --target-dir "$SHARED_TARGET" --manifest-path "$WORKER_DIR/Cargo.toml" --bin arb-worker

echo "[1/7] Starting arb-admin-api (:8080) from cex-arbitrage-system..."
(
    cd "$CORE_DIR"
    exec "$SHARED_TARGET/release/arb-admin-api" \
        --host 127.0.0.1 \
        --port 8080 \
        --desk-api-url "http://127.0.0.1:8081"
) > "$LOG_DIR/arb-admin-api.log" 2>&1 &
ADMIN_API_PID=$!
echo "$ADMIN_API_PID" >> "$PID_FILE"

echo "      Waiting for arb-admin-api (:8080) database bootstrap & port bind..."
for _ in $(seq 1 60); do
    if curl -fsS "http://127.0.0.1:8080/api/health" >/dev/null 2>&1; then
        break
    fi
    if ! kill -0 "$ADMIN_API_PID" 2>/dev/null; then
        echo "[ERROR] arb-admin-api exited prematurely. Check $LOG_DIR/arb-admin-api.log" >&2
        exit 1
    fi
    sleep 0.5
done

echo "[2/7] Starting arb-desk-api (:8081) from cex-arbitrage-desk-api..."
"$SHARED_TARGET/release/arb-desk-api" \
    --host 127.0.0.1 \
    --port 8081 \
    --admin-upstream "http://127.0.0.1:8080" \
    > "$LOG_DIR/arb-desk-api.log" 2>&1 &
echo $! >> "$PID_FILE"

echo "[3/7] Starting worker-tokyo-01 (:9091) from cex-arbitrage-worker..."
ARB_DATA_DIR="$CORE_DIR/data/workers/worker-tokyo-01" \
"$SHARED_TARGET/release/arb-worker" \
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

echo "[4/7] Starting worker-hk-02 (:9092) from cex-arbitrage-worker..."
ARB_DATA_DIR="$CORE_DIR/data/workers/worker-hk-02" \
"$SHARED_TARGET/release/arb-worker" \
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

echo "[5/7] Starting worker-sg-03 (:9093) from cex-arbitrage-worker..."
ARB_DATA_DIR="$CORE_DIR/data/workers/worker-sg-03" \
"$SHARED_TARGET/release/arb-worker" \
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

echo "[6/7] Starting Admin Console Web (:3000) from cex-arbitrage-admin-web..."
ARB_ADMIN_WEB_PORT=3000 \
ARB_ADMIN_API_URL="http://127.0.0.1:8080" \
node "$ADMIN_WEB_DIR/server.mjs" \
    > "$LOG_DIR/arb-admin-web.log" 2>&1 &
echo $! >> "$PID_FILE"

echo "[7/7] Starting Read-Only Observation Desk Web (:3001) from cex-arbitrage-desk-web..."
ARB_DESK_WEB_PORT=3001 \
ARB_DESK_API_URL="http://127.0.0.1:8081" \
node "$DESK_WEB_DIR/server.mjs" \
    > "$LOG_DIR/arb-desk-web.log" 2>&1 &
echo $! >> "$PID_FILE"

echo ""
echo "================================================================================"
echo "  ArbitrageOS v4.0 — 5 Independent Git Repositories / 7 Processes Running!"
echo "================================================================================"
echo "  [Repo 1] cex-arbitrage-system    -> arb-admin-api      : http://127.0.0.1:8080"
echo "  [Repo 2] cex-arbitrage-desk-api  -> arb-desk-api       : http://127.0.0.1:8081"
echo "  [Repo 3] cex-arbitrage-worker    -> 3 regional nodes   : :9091, :9092, :9093"
echo "  [Repo 4] cex-arbitrage-admin-web -> Admin Console Web  : http://127.0.0.1:3000"
echo "           Login: admin/admin123 | risk/risk123 | trader/trader123 (auditor=403)"
echo "  [Repo 5] cex-arbitrage-desk-web  -> Observation Desk   : http://127.0.0.1:3001"
echo "           Login: auditor/auditor123 (Strictly Read-Only)"
echo "================================================================================"
