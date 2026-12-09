# ArbitrageOS v1.0 — Commercial-Grade Dual-Portal CEX Arbitrage Platform (Rust)

**English** | **[简体中文](./README.zh-CN.md)**

An institutional-grade, commercial-ready **Centralized Exchange (CEX) Arbitrage Trading Desk & Independent Admin Control Plane** written from scratch in **Rust** (`Tokio` + native WebSockets + `rust_decimal` + `aes-gcm` AES-256-GCM Vault + `rusqlite` SQLite WAL + `Axum` + Prometheus `/metrics`).

Engineered for real-world multi-account quantitative operations across **Binance**, **OKX**, and **Bybit**, featuring strict separation between **Portal A: Real-Time Observation Desk (`/desk`, 8 Apple HIG views)** and **Portal B: Dedicated System & Risk Admin Console (`/admin`, 13 enterprise views)**, **4-Role RBAC (`SuperAdmin`, `RiskOfficer`, `QuantOperator`, `Viewer`)**, **Granular Symbol × Account × Direction × Depth Routing Rules**, **Dynamic WebSocket Connection Sharding & Bandwidth Pruning**, and **12 Enterprise Quantitative Safeguards**.

---

## Bilingual Documentation Index

| Document | English | 简体中文 |
|----------|---------|---------|
| **README Overview** | [README.md](./README.md) | [README.zh-CN.md](./README.zh-CN.md) |
| **System & 12-Domain Quantitative Architecture** | [docs/en/architecture.md](./docs/en/architecture.md) | [docs/zh-CN/architecture.md](./docs/zh-CN/architecture.md) |
| **Dual-Portal Admin & Trading Operations Guide** | [docs/en/admin-guide.md](./docs/en/admin-guide.md) | [docs/zh-CN/admin-guide.md](./docs/zh-CN/admin-guide.md) |
| **REST, RBAC Admin, WebSocket & Prometheus API** | [docs/en/api-reference.md](./docs/en/api-reference.md) | [docs/zh-CN/api-reference.md](./docs/zh-CN/api-reference.md) |

---

## UI Screenshots (Apple HIG Dual-Portal Console)

### 1. Real-Time Observation Desk (`/desk`) — Live PnL Overview & Active Strategies
![Observation Desk — Live PnL Overview](./docs/assets/en/desk-overview.png)

### 2. Real-Time Observation Desk (`/desk`) — Multi-Exchange Orderbooks & Funding Rate Ranking
![Observation Desk — Orderbooks & Funding Rates](./docs/assets/en/desk-market-orderbooks.png)

### 3. System Admin Backend (`/admin`) — Granular Trading Pair × Account × Depth Rule Matrix
![Admin Backend — Trading Pair Routing Rules](./docs/assets/en/admin-routing-rules.png)

### 4. System Admin Backend (`/admin`) — 4-Tier Market Depth (`BBO` / `L2-5` / `L2-20` / `L2-50`) & WS Sharding
![Admin Backend — Market Depth & WS Subscriptions](./docs/assets/en/admin-ws-subscriptions.png)

### 5. System Admin Backend (`/admin`) — Strategy Lifecycle Management & Strategy Details Modal
![Admin Backend — Strategy Management & Guide Modal](./docs/assets/en/admin-strategy-guide.png)

---

## What Makes ArbitrageOS v1.0 Commercial-Grade

### 1. Dual-Portal Architecture & 4-Tier RBAC (`中文 / EN`)
- **Portal A — Real-Time Observation Desk (`/desk`, 8 Apple HIG Views)**: Live Desk Overview (Protected NAV, Net PnL, 50ms Alpha Survival), Dedicated Filterable Arbitrage Opportunities Center, L2/BBO Orderbook & Funding Matrix, Live WS Shard Topology & Bandwidth Governor, Derivatives Liquidation & ADL Monitor, OMS Blotter & Residual Dust Sweeper, PnL Waterfall Attribution & Alpha Decay Analyzer, and Black-Swan Active Defense Shields.
- **Portal B — Dedicated Admin Control Console (`/admin`, 13 Enterprise Views)**: 3-Step Guided Onboarding Wizard & 1-Click Preset Marketplace, Multi-Account & Sub-Account Encrypted Vault, Market Data Depth & WS Sharding Governor, Instrument Precision & Wallet Health Catalog, Granular Symbol × Account × Direction × Depth Rule Matrix, Strategy Factory & 4-Stage Canary Lifecycle (`Backtest -> ShadowPaper -> CanaryLive -> ProductionLive`) with built-in plain-language Strategy Details modals, Event-Driven Latency Backtester, Cross-Exchange Protected NAV Transfers, Macro Base-Inventory Beta Hedger, RiskOfficer Master Ceilings, Multi-Channel Webhook Alerts, and RBAC Users & Config Version Rollback.
- **4-Role RBAC Separation**:
  - `SuperAdmin`: Full system control including AES-256-GCM encrypted API credentials and RBAC users.
  - `RiskOfficer`: Exclusively governs `MasterRiskCeiling` (hard order/exposure/drawdown caps & Black-Swan thresholds).
  - `QuantOperator`: Configures strategy instances and symbol rules, strictly bounded by `RiskOfficer` ceilings (`HTTP 403` on breach).
  - `Viewer`: Read-only audit access (`HTTP 403` on any mutating endpoint).

### 2. Granular Routing Rules & Dynamic Market Data Subscription Governor
- **Per-Symbol × Per-Account × Direction Rule Matrix (`src/rules/mod.rs`)**: Choose exact trading pairs (`BTC/USDT`, `ETH/USDT`, `SOL/USDT`, `ARB/USDT`, `XRP/USDT`, `DOGE/USDT`, cross pairs), bind specific exchange accounts/sub-accounts per pair, block one-way directions (e.g., `okx->binance`), and set per-symbol spread/notional overrides.
- **4 Configurable Depth Tiers & Auto-Sharding (`src/subscription/mod.rs`)**:
  - `BBO` (`@bookTicker` / `bbo-tbt` / `orderbook.1`) for ultra-low-latency majors (~4 kbps/stream),
  - `L2Top5` (`@depth5` / `books5`) for standard multi-level VWAP sweep,
  - `L2Top20` (`@depth20` / `books`) for thinner altcoins,
  - `L2Incremental50` (50-level incremental book with sequence validation).
  - Automatically **UNSUBSCRIBES idle pairs**, batches control frames (`<= 10` topics/frame for Bybit compliance), and splits connections across **WebSocket Shards** when stream counts grow.

### 3. Real-World Exchange Precision, UTA & Execution Safeguards
- **Cross-Venue LCM Lot Quantizer & Spot Fee-in-Base Gross-Up (`src/catalog/mod.rs`)**: Aligns order sizes across Spot lots (`0.00001 BTC`) and Perp contract multipliers (`0.01 BTC/contract` on OKX), automatically grossing up Spot Buy quantities when platform token discounts (BNB/OKB) are disabled so net received base assets match the short/sell leg without naked delta leakage, while sweeping fractional dust via `OmsAccountingEngine`.
- **Unified Trading Account (UTA) & Negative Maker Rebates (`src/accounts/mod.rs`)**: Models `ClassicSplit` vs `UnifiedTradingAccount` shared collateral, negative Maker fee rebates (e.g., `-0.50 bps`), per-account token-bucket rate limiters reserving `15%` quota for emergency unwinds, and live **NTP Server Clock Offset Diagnostics**.
- **5 Black-Swan Active Defense Shields (`src/risk/mod.rs` & `src/positions/mod.rs`)**:
  1. **Suspended-Wallet Fake-Spread Trap Shield** (checks deposit/withdraw status & caps rational spatial spread at `150 bps`),
  2. **Stablecoin Depeg Shield** (real-time BBO watch on `USDC/USDT` & `FDUSD/USDT`, halting above `35 bps` depeg),
  3. **Volatility Toxicity Shield** (halts entry during flash-crash velocity spikes),
  4. **Per-Venue Fault Isolation Pod** (isolates a single degraded exchange while healthy venues continue trading),
  5. **Perp Liquidation Distance Auto-Deleverage** (triggers synchronized dual-leg unwind if `distance_to_liq_pct < 15%`).
- **Protected NAV Cross-Chain Treasury & Macro Base-Inventory Beta Hedger (`src/treasury/mod.rs`)**:
  - Tracks **In-Flight Cross-Chain Transfers** inside `total_protected_nav_usd` (`wallet_equity + in_flight_usd`) so withdrawals never false-trigger the Daily Drawdown Kill-Switch, while routing via the cheapest open blockchain (`Arbitrum One` \$0.10 vs `TRC20` \$1.00).
  - **Macro Base-Inventory Perp Hedger** neutralizes `100%` of Spot working inventory Beta (`BTC`, `ETH`, `SOL`).

---

## Architecture Diagram

```mermaid
flowchart TB
    subgraph Portals["Dual-Portal Web Application (中文 / EN + 4-Role RBAC)"]
        Desk["Portal A: Observation Desk (/desk · 8 Apple HIG Views)"]
        Admin["Portal B: Admin Control Console (/admin · 13 Config Views)"]
    end

    subgraph ControlPlane["Axum Enterprise Control Plane & Observability"]
        RBAC["RbacManager + AES-256-GCM SecretCipher"]
        CFG["ConfigManager (SQLite Version History & 1-Click Rollback)"]
        PROM["Prometheus OpenMetrics Exporter (GET /metrics)"]
        DB[("SQLite WAL (data/arbitrage.db)")]
    end

    subgraph Core["ArbitrageOS v1.0 Rust Core (rust_decimal)"]
        SUB["SubscriptionGovernor (BBO / L2Top5 / L2Top20 / L2Inc50 + WS Shards)"]
        CAT["InstrumentCatalog (Tick/Lot Sync + LCM Quantizer + Base-Fee Gross-Up)"]
        RUL["RuleAndInstanceEngine (Symbol×Account Matrix + Shadow/Canary/Live)"]
        RSK["RiskEngine (RiskOfficer Ceilings + 5 Black-Swan Shields)"]
        OMS["ExecutionCoordinator + OmsAccountingEngine (Waterfall & Dust Sweeper)"]
        TRS["TreasuryEngine (Protected In-Flight NAV + Macro Beta Perp Hedger)"]
        LAB["BacktestAndDecayLab (50ms/150ms Alpha Decay + Event Replay)"]
    end

    Desk & Admin <--> RBAC & CFG & PROM
    RUL --> SUB & CAT
    SUB --> RSK
    CAT --> OMS
    RUL --> RSK --> OMS --> DB
    TRS --> RSK
    LAB <--> RUL
```

---

## Quickstart

```bash
git clone https://github.com/dhlyf666666/cex-arbitrage-system.git
cd cex-arbitrage-system

# Launch ArbitrageOS v1.0 (serves /desk, /admin, /ws, and /metrics on port 8080)
cargo run --release

# Configure custom AES-256-GCM master key & enforce RBAC login
ARB_MASTER_KEY="your-32-char-production-master-key" ARB_REQUIRE_LOGIN=true cargo run --release
```

### Docker Compose Deployment

```bash
cp .env.example .env
docker compose up --build -d
```

### Automated Quality & Integration Suite (19 End-to-End Tests)

```bash
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo test --all-targets
```

---

## Sponsor & Support

If **ArbitrageOS** helps your quantitative research or trading infrastructure, consider sponsoring ongoing open-source development:

- **Network**: `TRON (TRC20)` *(Only send TRON network assets such as USDT-TRC20 / TRX)*
- **TRON Address**:
  ```text
  TAyjKbXhFkoiX3LfXjXXyiYJvs6tsq9uzu
  ```

<p align="left">
  <img src="./docs/assets/tron-sponsor-qr.png" alt="TRON (TRC20) Sponsor QR — TAyjKbXhFkoiX3LfXjXXyiYJvs6tsq9uzu" width="260" />
</p>

---

## License

Released under the [MIT License](./LICENSE).
