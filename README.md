# ArbitrageOS v2.0 — Partitioned Multi-Shard CEX Arbitrage Runtime & Dual-Portal Control Plane (Rust)

**English** | **[简体中文](./README.zh-CN.md)**

An institutional-grade, high-concurrency **Centralized Exchange (CEX) Arbitrage Trading Runtime & Governance Control Plane** engineered from scratch as a **3-Crate Rust Workspace (`arb-types` + `arb-runtime` + core engine)** (`Tokio` multi-shard runtime + native WebSockets + `rust_decimal` + `aes-gcm` AES-256-GCM Vault + `rusqlite` Async Write-Behind WAL + `Axum` + Prometheus `/metrics`).

Designed for real-world multi-account quantitative trading across **Binance**, **OKX**, and **Bybit** at **500+ Trading Pairs × 100+ Concurrent Strategy Instances**:
- **Zero-Monolith 4-Plane Partitioned Architecture**: Combines an **$O(1)$ FNV-1a Inverted Dirty-Symbol Dispatch Index (>99% redundant scan pruning)**, **Consistent-Hash Worker Shards (`1..32 Shards`)**, **Latest-Tick Conflation Mailboxes (zero burst queue lag)**, **Per-Strategy `std::panic::catch_unwind` Fault Sandboxes**, **Async Write-Behind SQLite WAL Batching (`<100 ns` hot-path enqueue)**, and **Zero-Lock RCU Shared JSON WebSocket Broadcasting** — runnable all-in-one or horizontally split via `--role`.
- **6 Production Arbitrage Strategy Archetypes**: Now featuring the **6th Strategy — Anchor-Target Dislocation & Flash-Wick Sniper**, using `Binance + OKX` Dual-Anchor Consensus (`<= 25 bps`) to snipe `1.6%–12%` thin-venue liquidity vacuums while locking 100% directional Beta on millisecond zero with a `1x Perp` hedge.
- **Apple HIG Dual-Portal Web Console (`EN / 中文`)**: Strict separation between **Portal A: Real-Time Observation Desk (`/desk`, 9 views)** and **Portal B: Dedicated Admin & Cluster Control Console (`/admin`, 14 views)** governed by **4-Role RBAC**.

---

## Bilingual Documentation Index

| Document | English | 简体中文 |
|----------|---------|---------|
| **README Overview** | [README.md](./README.md) | [README.zh-CN.md](./README.zh-CN.md) |
| **v2.0 Sharded High-Concurrency & 6-Strategy Architecture** | [docs/en/architecture.md](./docs/en/architecture.md) | [docs/zh-CN/architecture.md](./docs/zh-CN/architecture.md) |
| **Dual-Portal Admin & Trading Operations Guide** | [docs/en/admin-guide.md](./docs/en/admin-guide.md) | [docs/zh-CN/admin-guide.md](./docs/zh-CN/admin-guide.md) |
| **REST, Cluster Governance, WebSocket & Prometheus API** | [docs/en/api-reference.md](./docs/en/api-reference.md) | [docs/zh-CN/api-reference.md](./docs/zh-CN/api-reference.md) |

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

## What Makes ArbitrageOS v2.0 Production-Grade

### 1. High-Scale 4-Plane Sharded Runtime (`crates/arb-runtime` & `crates/arb-types`)
- **Multi-Crate Cargo Workspace & Distributed Node Roles**: Decouples pure domain types (`crates/arb-types`), high-concurrency runtime primitives (`crates/arb-runtime`), and exchange/control-plane logic. Run in-process (`--role all-in-one --shards 8`) or split into dedicated nodes (`--role md-gateway | strategy-shard | oms-executor | control-plane`).
- **$O(1)$ Inverted Dirty-Symbol Index & Online Shard Resizing**: Maps `Symbol -> { shard_id, strategy_ids, triangle_indices }` via FNV-1a base-asset hashing, pruning **>99%** of naive $O(\text{Pairs} \times \text{Strategies})$ scans and supporting **zero-downtime hot shard resizing (`1..32 Shards`)** from `/admin`.
- **Latest-Tick Conflation Backpressure (`ConflatingShardMailbox`)**: Coalesces intermediate stale ticks in $O(1)$ during 25,000+ tick market bursts so queue lag never accumulates and memory stays strictly $O(\text{Unique Symbols})$.
- **Per-Strategy `catch_unwind` Fault Sandbox & SLA Watchdog (`StrategySandboxSupervisor`)**: Isolates any panicking or latency-breaching strategy (`QuarantinedPanic` / `QuarantinedLatencySla`) without crashing worker threads or interrupting sibling strategies (includes 1-click live panic fault drills & recovery in `/admin`).
- **Async Write-Behind WAL Batcher & Zero-Lock RCU UI Broadcaster**: Non-blocking `<100 ns` `mpsc` enqueue with batched SQLite WAL commits on `spawn_blocking`, plus a pre-serialized shared `Arc<String>` WebSocket snapshot cache serving 100+ browser tabs with zero trading-lock contention.

### 2. Six Production Arbitrage Strategy Archetypes
1. **Cross-CEX Spot Taker-Taker (`SpatialTakerTaker`)**: Simultaneous dual-leg IOC limit orders with Cross-Venue LCM step quantization and millisecond single-leg auto-rollback.
2. **Cross-CEX Maker-Taker Rebate (`SpatialMakerTaker`)**: Rests passive Post-Only limit orders on follower venues to cut fees by 50%+ (or earn Maker rebates) with instant IOC hedging on fill.
3. **UTA Delta-Neutral Funding Carry (`DerivativesFundingLifecycle`)**: Long Spot + Short 1x Perp to collect 8h/4h funding payouts with `<15%` liquidation distance auto-deleveraging.
4. **Auto-Graph Triangular Cycle (`AutoGraphTriangular`)**: Single-exchange pure-USDT 3-leg cross-rate cycles (`USDT -> BTC -> ETH -> USDT`) discovered automatically.
5. **Zero-Fee Inventory Rebalancer & VIP Assist (`VipVolumeRebalanceAssist`)**: Rebalances split coin/USDT inventory at net break-even after fees, saving withdrawal gas while climbing VIP tiers.
6. **Anchor-Target Dislocation & Flash-Wick Sniper (`DislocationWickSniper`)**: Uses **Dual-Anchor Consensus** (`Binance + OKX` aligned within `<= 25 bps`) to detect genuine single-venue flash-wick liquidity vacuums (`160..1200 bps` / `1.6%..12%`), enforcing **4 Iron Safeguards**: ① Dual-anchor alignment, ② Mandatory open deposit/withdrawal wallet status, ③ `1,200 bps` exploit ceiling, and ④ Millisecond-zero `1x Perp` delta-lock hedge on the primary anchor.

### 3. Enterprise Execution, Treasury & Risk Safeguards
- **Cross-Venue LCM Lot Quantizer & Spot Fee-in-Base Gross-Up (`src/catalog/mod.rs`)**: Aligns Spot lots and Perp contract multipliers while grossing up Spot Buy orders when BNB/OKB fee discounts are disabled to eliminate naked short delta leakage.
- **Protected In-Flight NAV & Macro Spot Inventory Beta Hedger (`src/treasury/mod.rs`)**: Prevents cross-chain rebalancing withdrawals from false-triggering Daily Drawdown Kill-Switches and locks 100% of working Spot inventory USD value via 1x Perp shorts.
- **4-Role RBAC (`SuperAdmin`, `RiskOfficer`, `QuantOperator`, `Viewer`)**, **AES-256-GCM Secret Vault**, **4-Tier Market Depth Governor (`BBO / L2-5 / L2-20 / L2-50`)**, and **1-Click SQLite Config Version Rollback**.

---

## Architecture Diagram (ArbitrageOS v2.0)

```mermaid
flowchart TB
    subgraph Portals["Dual-Portal Web Console (EN / 中文 + 4-Role RBAC)"]
        Desk["Portal A: Observation Desk (/desk · 9 Apple HIG Views)"]
        Admin["Portal B: Admin & Cluster Console (/admin · 14 Governance Views)"]
    end

    subgraph Runtime["crates/arb-runtime — 4-Plane High-Concurrency Kernel"]
        IDX["Plane 1: MD-Gateway + O(1) FNV-1a InvertedSymbolIndex"]
        SHD["Plane 2: Consistent-Hash Shards (1..32) + Conflating Mailboxes + catch_unwind Sandboxes"]
        OMS["Plane 3: Atomic OMS Coordinator + LCM Quantizer + 6 Risk Shields"]
        PIP["Plane 4: Async Write-Behind WAL Batcher + RCU Shared Arc<String> WS Broadcaster"]
    end

    subgraph Domains["Enterprise Domain Engines & Storage"]
        STR["6 Arbitrage Engines (Spatial / Maker-Taker / Funding / Triangular / VIP / Wick Sniper)"]
        SUB["SubscriptionGovernor (BBO..L2-50 + Idle Topic Pruning + WS Shards)"]
        TRS["TreasuryEngine (Protected In-Flight NAV + Macro 1x Perp Hedger)"]
        DB[("SQLite WAL (Batched Commits & Config Rollback)")]
    end

    IDX --> SHD --> STR --> OMS --> PIP
    PIP --> DB
    PIP <--> Desk & Admin
    SUB --> IDX
    TRS --> OMS
```

---

## Quickstart

```bash
git clone https://github.com/dhlyf666666/cex-arbitrage-system.git
cd cex-arbitrage-system

# 1. Launch ArbitrageOS v2.0 All-in-One Multi-Shard Runtime (serves /desk, /admin, /ws, and /metrics on 8080)
cargo run --release -- --role all-in-one --shards 8

# 2. Or launch dedicated distributed plane roles
cargo run --release -- --role strategy-shard --shards 12 --port 8082

# 3. Production mode with custom AES-256-GCM master key & enforced RBAC login
ARB_MASTER_KEY="your-32-char-production-master-key" ARB_REQUIRE_LOGIN=true cargo run --release
```

### Docker Compose Deployment (Single-Node or Distributed Multi-Plane)

```bash
cp .env.example .env
# Single-node multi-shard deployment
docker compose up --build -d

# Distributed multi-container planes (md-gateway + strategy-shard + control-plane)
docker compose --profile distributed up --build -d
```

### Automated Quality & Workspace Integration Suite (22 End-to-End Tests)

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --all-targets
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
