# ArbitrageOS v0.2 — Enterprise CEX Quantitative Workstation (Rust)

**English** | **[简体中文](./README.zh-CN.md)**

An institutional-grade, low-latency **Centralized Exchange (CEX) Arbitrage Trading Workstation & Control Plane** written in **Rust** (`Tokio` + native WebSockets + `rust_decimal` + `rusqlite` SQLite WAL + `Axum`).

Designed for professional quantitative arbitrage operations across **Binance**, **OKX**, and **Bybit**, combining a **6-Domain Prop-Desk Workstation UI (`中文 / EN`)** with **Inventory-Aware Dynamic Spread Bias**, **Full-Lifecycle Spot-Perp Hedged Position Management**, **Embedded SQLite WAL Persistence**, **Daily Drawdown Kill-Switch**, **Single-Leg Emergency Rollback**, and **Multi-Channel Webhook Alerting** (Feishu/Lark, Slack, Telegram).

---

## Documentation Index

| Document | English | 简体中文 |
|----------|---------|---------|
| **README Overview** | [README.md](./README.md) | [README.zh-CN.md](./README.zh-CN.md) |
| **System & Quantitative Architecture** | [docs/en/architecture.md](./docs/en/architecture.md) | [docs/zh-CN/architecture.md](./docs/zh-CN/architecture.md) |
| **Workstation & Admin Operations Guide** | [docs/en/admin-guide.md](./docs/en/admin-guide.md) | [docs/zh-CN/admin-guide.md](./docs/zh-CN/admin-guide.md) |
| **REST, Admin & WebSocket API Reference** | [docs/en/api-reference.md](./docs/en/api-reference.md) | [docs/zh-CN/api-reference.md](./docs/zh-CN/api-reference.md) |

---

## Enterprise Capabilities (v0.2)

### 1. Six-Domain Institutional Prop-Desk Workstation (`中文 / EN`)
1. **Execution Desk**: Real-time Net PnL, Win Rate %, Profit Factor, Max Drawdown vs Daily Stop-Loss, Edge Capture Efficiency %, Microsecond Dispatch Latency, Live Scanner Queue, and SQL-Filterable Multi-Leg Blotter with CSV export.
2. **L2 Depth & Spread Matrix**: Multi-venue 5-level L2 Orderbook Depth Ladders with horizontal liquidity volume bars, interactive VWAP Slippage Impact Calculator (`$1k`–`$25k`), and a live **$3 \times 3$ Post-Fee Net Executable Spread Heatmap**.
3. **Spot-Perp Hedged Positions & Inventory Rebalancer**:
   - **Full-Lifecycle Cash-and-Carry Position Desk (`PositionManager`)**: Tracks open `Long Spot + Short Perp` hedges, marks basis PnL & live APR to market continuously, settles 8-hour funding payouts, auto-unwinds positions when APR drops below `auto_exit_annualized_yield_pct`, and supports **1-Click Atomic Dual-Leg Unwind (`Close Position`)**.
   - **Cross-Exchange Inventory Skew & Rebalancer (`InventoryRebalancer`)**: Monitors per-asset (`USDT`, `BTC`, `ETH`, `SOL`) venue share `%`, generates cross-venue transfer plans, and feeds **Inventory-Aware Dynamic Spread Bias (`inventory_skew_bias_bps`)** into the Spatial engine so naturally rebalancing routes get execution priority without chain withdrawal fees.
4. **Strategy Engine Config**: Zero-restart hot-reloading for Spatial (spread, notional, slippage, L2 depth coverage ratio, skew bias), Funding (entry/exit APR, adverse basis, max open positions), and Triangular (custom 3-leg cycle builder).
5. **Risk Guardrails & Webhook Alert Gateway**: Pre-trade notional/exposure/staleness checks, **Daily Max Drawdown Kill-Switch**, automatic consecutive-failure Circuit Breaker, in-app Severity Alert Center, and async HTTP push notifications to **Feishu/Lark**, **Slack**, and **Telegram**.
6. **Exchange Gateways, SQLite WAL & Ops**: Live per-venue WebSocket health & latency telemetry, VIP fee schedule management, encrypted in-memory Masked API Key Vault, embedded **SQLite WAL database (`data/arbitrage.db`)**, `runtime_config.toml` snapshot editor, immutable Audit Trail, and isolated QA Fault-Drill Sandbox.

---

## System Architecture

```mermaid
flowchart TB
    subgraph Workstation["6-Module Quantitative Workstation (中文 / EN)"]
        M1["1. Execution Desk & Blotter"]
        M2["2. 5-Level L2 Depth & 3x3 Spread Matrix"]
        M3["3. Hedged Positions & Inventory Rebalancer"]
        M4["4. Strategy Engine Hot-Config"]
        M5["5. Risk Guard & Webhook Alerts"]
        M6["6. Exchange Gateways, Vault & SQLite Ops"]
    end

    subgraph ControlPlane["Axum Backend & Dynamic Control Plane"]
        WS["Real-Time Telemetry Stream (/ws)"]
        ADM["Protected Control API (/api/admin/*)"]
        CM["ConfigManager (Hot-Reload + runtime_config.toml)"]
        DB[("Embedded SQLite WAL (data/arbitrage.db)")]
        AL["AlertManager (Feishu / Slack / Telegram)"]
    end

    subgraph TradingCore["Rust Tokio Low-Latency Core (rust_decimal)"]
        MS["Lock-Free MarketStore (Binance / OKX / Bybit Native WS)"]
        SE["StrategyEngine (Skew-Biased Spatial / Funding / Triangular)"]
        PM["PositionManager (MTM, Funding Accrual & Auto-Exit)"]
        RE["RiskEngine (Pre-Trade + Daily Drawdown Kill-Switch)"]
        EC["ExecutionCoordinator (Concurrent Join & Emergency Rollback)"]
    end

    Workstation <--> WS & ADM
    ADM --> CM & DB & AL & PM
    MS --> SE & PM
    SE --> RE --> EC
    EC --> PM & DB & AL
```

---

## Quickstart

```bash
git clone https://github.com/dhlyf666666/cex-arbitrage-system.git
cd cex-arbitrage-system

# Run workstation locally on http://localhost:8080 (Paper execution + Hybrid live WS feeds)
cargo run --release

# Strict 100% live exchange WebSocket feeds (0% synthetic fallback)
cargo run --release -- --feed live --mode paper

# Run with Admin Bearer Token protection
ARB_ADMIN_TOKEN="your-strong-secret" cargo run --release
```

### Docker Compose Deployment

```bash
cp .env.example .env
docker compose up --build -d
```

### Verification & Automated Tests

```bash
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo test --all-targets
```

---

## License

Released under the [MIT License](./LICENSE).
