# CEX Arbitrage Trading & Admin Platform (Rust)

**English** | **[简体中文](./README.zh-CN.md)**

An enterprise-grade, low-latency **Centralized Exchange (CEX) Arbitrage Trading & Dynamic Configuration Platform** written in **Rust** (`Tokio` + native WebSockets + `rust_decimal` + `Axum`), featuring a complete **Frontend Monitoring Terminal + Backend Admin Management Console** (`中文 / EN` bilingual UI) where all strategy parameters, exchange fee schedules, data feed modes, API credentials, risk guardrails, and virtual portfolios can be hot-updated and persisted at runtime without restarting the engine.

---

## Documentation Index

| Document | English | 简体中文 |
|----------|---------|---------|
| **README Overview** | [README.md](./README.md) | [README.zh-CN.md](./README.zh-CN.md) |
| **System & Front/Backend Architecture** | [docs/en/architecture.md](./docs/en/architecture.md) | [docs/zh-CN/architecture.md](./docs/zh-CN/architecture.md) |
| **Admin Console & Operations Guide** | [docs/en/admin-guide.md](./docs/en/admin-guide.md) | [docs/zh-CN/admin-guide.md](./docs/zh-CN/admin-guide.md) |
| **REST, Admin & WebSocket API Reference** | [docs/en/api-reference.md](./docs/en/api-reference.md) | [docs/zh-CN/api-reference.md](./docs/zh-CN/api-reference.md) |

---

## Product Architecture Highlights

### 1. Frontend Trading Terminal + Backend Admin Console (`5-Module Web Platform`)
Built-in bilingual (`中文 / EN`) multi-view web application served directly by the Rust `Axum` backend:
1. **Live Trading Terminal**: Real-time KPIs, Cross-CEX L2 orderbook matrix (`LIVE` vs `SIM` badges), Spot-Perp funding & basis monitor, SVG cumulative PnL equity curve, multi-exchange wallets, execution/rollback audit stream, and interactive Simulation Lab.
2. **Strategy Configuration Admin**: Hot-edit minimum spread thresholds, target order notional, slippage buffers, monitored trading pairs, and add/remove custom 3-leg Triangular Arbitrage cycles.
3. **Exchanges, Feeds & API Keys Vault**: Toggle exchanges (`Binance`, `OKX`, `Bybit`), edit Spot/Perp Maker & Taker fee schedules, hot-switch between `live` (0% mock), `hybrid_auto`, and `simulated` feed modes, hot-switch `paper` / `live` execution modes (protected by credential safety checks), and manage exchange API keys in an in-memory masked vault.
4. **Risk Rules & Portfolio Admin**: Hot-tune order notional limits, aggregate derivative exposure caps, orderbook staleness thresholds, automatic Circuit Breaker thresholds, adjust/reset per-exchange balances, and export CSV execution ledgers.
5. **Config Persistence & Audit Trail**: Inspect/import persisted `data/runtime_config.toml` snapshots, restore factory defaults (`config/default.toml`), configure `X-Admin-Token` authentication, and audit every configuration mutation (`data/audit_log.jsonl`).

### 2. Zero-Restart Dynamic Hot-Reload Engine (`ConfigManager`)
- Shared lock-protected versioned configuration (`ConfigManager` + `config_version`) read dynamically on every tick across `StrategyEngine`, `RiskEngine`, `PaperExecutor`, `LiveRestExecutor`, and `MarketSimulator`.
- Every mutation made in the Admin Console is validated, applied in memory within microseconds, persisted to `data/runtime_config.toml` so changes survive restarts, and recorded in an append-only JSONL audit log.

### 3. Multi-Strategy Quantitative Core (`rust_decimal` Precision)
- **Cross-Exchange Spatial Arbitrage**: Depth-aware L2 VWAP buy on Exchange A + concurrent L2 VWAP sell on Exchange B after deducting venue taker fees and slippage buffer.
- **Spot-Perp Cash-and-Carry Funding Arbitrage**: Delta-neutral Spot Buy + Perpetual Swap Short capturing positive 8h funding yield and favorable entry basis.
- **Intra-Exchange Triangular Arbitrage**: Forward (`USDT -> A -> B -> USDT`) and Reverse (`USDT -> B -> A -> USDT`) 3-leg cycles with sequential L2 VWAP depth and post-fee quantity propagation.

### 4. Institutional Risk Guard & Single-Leg Failure Automatic Rollback
- Pre-trade checks: Circuit breaker state, route cooldown, max single-order notional, max aggregate perp exposure, L2 snapshot freshness (`max_book_staleness_ms`), and multi-venue wallet/margin sufficiency.
- **Emergency Delta-Neutral Unwind**: When dispatching concurrent multi-leg orders (`tokio::join!`), if one leg fills and the counterparty leg rejects or times out, `ExecutionCoordinator` immediately dispatches an opposite market unwind order on the filled venue to eliminate naked directional delta.

---

## System Architecture Diagram

```mermaid
flowchart TB
    subgraph WebUI["Bilingual Web Platform (Frontend + Admin Console)"]
        V1["1. Live Trading Terminal (/ws)"]
        V2["2. Strategy Config Admin"]
        V3["3. Venues, Feeds & Masked Key Vault"]
        V4["4. Risk Guardrails & Portfolio Admin"]
        V5["5. TOML Persistence & Audit Trail"]
    end

    subgraph BackendAPI["Axum HTTP / WebSocket & Admin Control Plane"]
        PUB["Public API (/api/state, /api/health, /ws)"]
        ADM["Protected Admin API (/api/admin/* + Token Auth)"]
    end

    subgraph ControlState["Hot-Reload & Persistence Plane"]
        CM["ConfigManager (Versioned RwLock + runtime_config.toml)"]
        CV["CredentialVault (Masked In-Memory Secrets)"]
        AS["AuditStore (audit_log.jsonl & executions.jsonl)"]
    end

    subgraph QuantCore["Low-Latency Rust Tokio Core"]
        MS["Lock-Free MarketStore (Binance / OKX / Bybit Native WS)"]
        SE["StrategyEngine (Spatial / Funding / Triangular)"]
        RE["RiskEngine & Auto Circuit Breaker"]
        EC["ExecutionCoordinator (Concurrent & Emergency Rollback)"]
        DE["DynamicModeExecutor (Paper L2 VWAP <-> Live HMAC-SHA256)"]
    end

    V1 <--> PUB
    V2 & V3 & V4 & V5 <--> ADM
    ADM --> CM & CV & AS
    CM --> SE & RE & DE
    CV --> DE
    MS --> SE --> RE --> EC --> DE
    EC --> AS
    MS & RE & EC --> PUB
```

---

## Quickstart

### Prerequisites
- **Rust 1.85+** (`cargo`, `rustc`) — or **Docker** (`docker compose`)

### 1. Run Locally

```bash
git clone https://github.com/dhlyf666666/cex-arbitrage-system.git
cd cex-arbitrage-system

# Default: Paper execution + Hybrid live WebSocket feed on port 8080
cargo run --release
```

Pure live exchange WebSocket mode (0% simulated fallback):

```bash
cargo run --release -- --feed live --mode paper
```

Enable Admin Console Bearer Token authentication:

```bash
ARB_ADMIN_TOKEN="your-strong-admin-token" cargo run --release
```

### 2. Run with Docker Compose

```bash
cp .env.example .env
docker compose up --build -d
```

Note: Update `docker-compose.yml` or mount `./data:/app/data` to persist runtime configuration changes and audit logs across container recreations.

### 3. Run Automated Test Suite

```bash
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo test --all-targets
```

---

## Live Trading Safety Checklist

1. Keep `execution_mode = "paper"` until your strategy parameters and risk limits are verified against `--feed live`.
2. Use **Trade-Only** API keys (never enable withdrawal permissions) and bind IP whitelists on Binance, OKX, and Bybit.
3. Configure `ARB_ADMIN_TOKEN` whenever exposing the Admin Console outside `127.0.0.1`.
4. Pre-fund inventory on each active exchange and start with conservative caps (`max_order_notional_usd = "100"`, `max_consecutive_failures = 2`).

---

## License

Released under the [MIT License](./LICENSE).
