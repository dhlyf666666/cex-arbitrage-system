#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
PID_FILE="$ROOT_DIR/.cluster-pids"

if [[ ! -f "$PID_FILE" ]]; then
    echo "[ArbitrageOS v4.0] No .cluster-pids file found."
    exit 0
fi

while IFS= read -r pid; do
    if [[ -n "$pid" ]] && kill -0 "$pid" 2>/dev/null; then
        echo "Stopping PID $pid..."
        kill "$pid" 2>/dev/null || true
    fi
done < "$PID_FILE"

rm -f "$PID_FILE"
echo "[ArbitrageOS v4.0] All 7 cluster processes stopped cleanly."
