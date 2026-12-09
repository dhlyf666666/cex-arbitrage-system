# ArbitrageOS v3.0 — Separated Frontend, Dual-API Control Plane & Autonomous Distributed CEX Arbitrage Fleet (Rust)

**English** | **[简体中文](./README.zh-CN.md)**

A commercial-grade, 3-tier **Multi-Exchange Centralized Exchange (CEX) Arbitrage Platform** engineered as a **5-Crate Rust Workspace (`arb-types` + `arb-runtime` + `arb-control-api` + `arb-worker` + core quantitative engine)** paired with a **100% Decoupled Standalone Frontend Project (`frontend/`)**.

Purpose-built for institutional multi-account trading across **Binance**, **OKX**, and **Bybit** at **500+ Trading Pairs × 100+ Concurrent Strategy Instances**:
- **100% True Frontend-Backend Separation & Firewall-Isolated API Surfaces**:
  - **Standalone Web Frontends (`frontend/`)**: Zero HTML/CSS/JS embedded inside Rust binaries. **Admin Console Web (`:3000/admin`)** and **Observation Desk Web (`:3001/desk`)** run as independent Node/Nginx web applications (`EN / 中文` bilingual).
  - **Physically Separated Backend APIs (`crates/arb-control-api`)**: **`Admin-API (:8080)`** handles 4-Role RBAC governance, AES-256-GCM API secret vault, Fleet Strategy Placement, and authenticated internal worker RPCs; **`Desk-API (:8081)`** is a **physically read-only** telemetry & RCU WebSocket router with **zero admin or mutation endpoints mounted**, safe for trading-floor wallboards without VPN privilege exposure.
- **Autonomous Headless Execution Worker Fleet (`crates/arb-worker`) + 5 Proactive Production Safeguards**:
  - Regional headless `arb-worker` binaries (`Tokyo`, `Hong Kong`, `Singapore`) auto-register heartbeats and measured exchange RTT latencies over authenticated HTTP while preserving **`0.1 µs` single-process lock-free multi-shard execution** internally inside each node!
  - Engineered proactively with **① Monotonic Fencing Lease Epochs (`HTTP 409 Conflict` split-brain zombie fencing + autonomous lease-TTL safe-hold)**, **② 3-Mode Strategy Placement Scheduler (`LatencyAffinity` / `LeastLoaded` / 1-click `ManualPin` live migration)**, **③ Cluster-Wide Dynamic Risk Quota Slicing (`NodeRiskQuota`)**, **④ Graceful Maintenance Node Drain (`Online -> Draining -> Drained`)**, and **⑤ Automatic Dead-Node Failover + Resilient Local Outbox Buffering**.
- **6 Production Arbitrage Strategy Archetypes**: Cross-CEX Spot Taker-Taker, Maker-Taker Rebate, UTA Delta-Neutral Funding Carry, Auto-Graph Triangular Cycle, Zero-Fee Rebalance & VIP Assist, and the **6th Strategy — Anchor-Target Dislocation & Flash-Wick Sniper**.

---

## Bilingual Documentation Index

| Document | English | 简体中文 |
|----------|---------|---------|
| **README Overview** | [README.md](./README.md) | [README.zh-CN.md](./README.zh-CN.md) |
| **v3.0 3-Tier Distributed Fleet, Fencing Leases & 6-Strategy Architecture** | [docs/en/architecture.md](./docs/en/architecture.md) | [docs/zh-CN/architecture.md](./docs/zh-CN/architecture.md) |
| **Dual-Portal Admin & Trading Operations Guide** | [docs/en/admin-guide.md](./docs/en/admin-guide.md) | [docs/zh-CN/admin-guide.md](./docs/zh-CN/admin-guide.md) |
| **REST, Fleet Scheduler, WebSocket & Prometheus API** | [docs/en/api-reference.md](./docs/en/api-reference.md) | [docs/zh-CN/api-reference.md](./docs/zh-CN/api-reference.md) |

---

## UI Screenshots (Apple HIG Separated Web Portals)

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

## ArbitrageOS v3.0 Commercial 3-Tier Architecture

```mermaid
flowchart TB
    subgraph Tier1["Tier 1: Standalone Separated Web Frontends (frontend/ · Node or Nginx)"]
        AdminWeb["Admin Console Web (:3000/admin)"]
        DeskWeb["Observation Desk Web (:3001/desk)"]
    end

    subgraph Tier2["Tier 2: Firewall-Separated Backend APIs & Fleet Control Plane (crates/arb-control-api)"]
        AdminAPI["Admin-API (:8080 · 4-Role RBAC / AES-256 Vault / Strategy Scheduler / Worker RPC)"]
        DeskAPI["Desk-API (:8081 · Physically Read-Only · Zero Mutation Routes · RCU WS Stream)"]
        Sched["ClusterFleetCoordinator (Fencing Lease Epochs + RTT Affinity + Sliced Risk Quotas)"]
        AdminAPI <--> Sched
        Sched --> DeskAPI
    end

    subgraph Tier3["Tier 3: Multi-Region Autonomous Execution Fleet (crates/arb-worker · Intra-Node 0.1µs Shards)"]
        W1["worker-tokyo-01 (:9091 · Tokyo · Binance 2ms RTT)"]
        W2["worker-hk-02 (:9092 · Hong Kong · OKX 2ms RTT)"]
        W3["worker-sg-03 (:9093 · Singapore · Bybit 2ms RTT)"]
    end

    AdminWeb -->|"REST Governance & Live Migration"| AdminAPI
    DeskWeb <-->|"Read-Only State & Shared RCU WS"| DeskAPI
    W1 & W2 & W3 <-->|"X-Cluster-Node-Token Heartbeat / Lease Sync / Outbox Flush"| AdminAPI
```

### Five Proactive Distributed Production Safeguards (`src/fleet/mod.rs`)
1. **Split-Brain Fencing Leases (`Monotonic Lease Epoch`)**: If a network partition isolates a worker, `arb-control-api` revokes its lease, increments `lease_epoch`, and fails strategies over to surviving workers. The partitioned worker autonomously halts new entries once `now_ms > lease_expires_at_ms`, and any stale-epoch telemetry from a zombie worker is rejected with **`HTTP 409 Conflict` (`stale_lease_fenced: true`)** — mathematically eliminating duplicate order execution.
2. **3-Mode Smart Strategy Placement & 1-Click Live Migration**:
   - `LatencyAffinity` *(default)*: Automatically places strategies onto the online worker with the lowest measured RTT to the strategy's primary exchange (e.g., `Binance` -> `worker-tokyo-01`, `OKX` -> `worker-hk-02`, `Bybit` -> `worker-sg-03`).
   - `LeastLoaded`: Balances strategies across workers by real-time CPU & assigned lease load.
   - `ManualPin`: Operators pin or hot-migrate any strategy to a specific host in 1 click from `/admin`.
3. **Cluster-Wide Dynamic Risk Quota Slicing (`NodeRiskQuota`)**: Dynamically slices global `max_total_exposure_usd` and `max_daily_drawdown_usd` across active `Online` workers so `N` distributed nodes can never collectively breach desk risk limits; cluster drawdown breach broadcasts `global_kill_switch = true` to every worker.
4. **Graceful Maintenance Node Drain (`Online -> Draining -> Drained`)**: 1-click pre-maintenance drain refuses new entries, completes in-flight dual-leg hedges, and migrates leased strategies seamlessly to peer nodes.
5. **Intra-Node `0.1 µs` Lock-Free Execution + Control-Plane Outage Resilience**: Market ticks never hop through the control plane! Each `arb-worker` connects directly to exchange WebSockets (pruning subscriptions strictly to its leased symbols), runs the 4-plane sharded runtime (`O(1)` `InvertedSymbolIndex` + `ConflatingShardMailbox` + `catch_unwind` `StrategySandboxSupervisor`), and buffers fills in a bounded local `Outbox` if `arb-control-api` restarts.

---

## Quickstart & Multi-Process Deployment

### Option 1: 1-Click Local 5-Process Separated Cluster (Recommended)

```bash
git clone https://github.com/dhlyf666666/cex-arbitrage-system.git
cd cex-arbitrage-system

# Builds & launches 5 independent OS processes:
# 1) arb-control-api (Admin-API :8080 + Read-Only Desk-API :8081)
# 2) 3 autonomous arb-worker processes (worker-tokyo-01 :9091, worker-hk-02 :9092, worker-sg-03 :9093)
# 3) Separated Node frontend servers (Admin Web :3000/admin + Observation Desk Web :3001/desk)
./scripts/start-cluster.sh

# Cleanly stop all cluster processes
./scripts/stop-cluster.sh
```

### Option 2: Multi-Host Production Deployment

```bash
# [Control-Plane Host] Start Admin-API (:8080) & Physically Read-Only Desk-API (:8081)
ARB_CLUSTER_SECRET="your-prod-cluster-secret" \
cargo run --release --bin arb-control-api -- --host 0.0.0.0 --admin-port 8080 --desk-port 8081

# [Tokyo Execution Host] Start headless execution worker with regional exchange RTT probes
ARB_CLUSTER_SECRET="your-prod-cluster-secret" \
cargo run --release --bin arb-worker -- \
  --node-id worker-tokyo-01 --region ap-northeast-1 --zone apne1-az4 \
  --control-url http://<CONTROL_HOST_IP>:8080 --listen-port 9091 --shards 8 \
  --binance-rtt-ms 2 --okx-rtt-ms 19 --bybit-rtt-ms 24

# [Frontend Web Host] Serve separated Admin (:3000) & Desk (:3001) web portals
ARB_ADMIN_API_URL="http://<CONTROL_HOST_IP>:8080" \
ARB_DESK_API_URL="http://<CONTROL_HOST_IP>:8081" \
node frontend/server.mjs
```

### Option 3: Docker Compose 5-Container Commercial Cluster

```bash
cp .env.example .env
# Launches arb-control-api + 3 regional arb-worker containers + Nginx arb-frontend (:3000 / :3001)
docker compose up --build -d
```

### Automated Quality & 5-Crate Integration Suite (24 End-to-End Tests)

```bash
node --check frontend/app.js && node --check frontend/server.mjs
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
