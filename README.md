# ArbitrageOS v4.0 — Five Physically Isolated Services, Enterprise PBKDF2 RBAC & Distributed CEX Arbitrage Fleet (Rust)

**English** | **[简体中文](./README.zh-CN.md)**

A commercial-grade **Multi-Exchange Centralized Exchange (CEX) Arbitrage Platform** engineered as a **6-Crate Rust Workspace (`arb-types` + `arb-runtime` + `arb-admin-api` + `arb-desk-api` + `arb-worker` + core engine)** paired with **two completely separate standalone web projects (`apps/admin-web/` and `apps/desk-web/`)**.

Purpose-built for institutional multi-account trading across **Binance**, **OKX**, and **Bybit** at **500+ Trading Pairs × 100+ Concurrent Strategy Instances**:
- **100% Physical Codebase & OS-Process Separation Between Admin Governance and Read-Only Observation (5 Deployable Services)**:
  1. **`apps/admin-web` (Standalone Admin Console Web `:3000`)**: Pure governance & fleet scheduling console (zero observation-desk views, zero portal switchers, zero client role dropdowns). Accessible strictly to authenticated `SuperAdmin`, `RiskOfficer`, and `QuantOperator` sessions (`Viewer` accounts are rejected at login with `HTTP 403 Forbidden`).
  2. **`apps/desk-web` (Standalone Read-Only Observation Desk Web `:3001`)**: Pure read-only PnL, market orderbook, hedged carry, and fleet telemetry application — **zero admin HTML/JS, zero vault fields, zero order/mutation buttons**, safe for DMZ deployment, LPs, auditors, and trading-floor wallboards.
  3. **`crates/arb-admin-api` (Standalone Control-Plane & Fleet Scheduler API `:8080`)**: Deployed inside the private operator network; enforces salted PBKDF2 sessions, `AES-256-GCM` secret vault, `MasterRiskCeiling`, `ClusterFleetCoordinator`, and internal worker RPCs.
  4. **`crates/arb-desk-api` (Standalone Read-Only Observation Desk API `:8081`)**: **Completely independent Rust binary & OS process**; pulls sanitized read-only cluster telemetry (stripping `accounts` vault entries and internal `rules`) over `X-Cluster-Node-Token` and streams zero-lock RCU WebSocket frames. Contains **zero write/admin/order code**.
  5. **`crates/arb-worker` (Multi-Region Headless Execution Worker Fleet `:9091/:9092/:9093...`)**: Reports real OS RSS memory & CPU plus measured exchange RTT probes while preserving **`0.1 µs` single-process lock-free multi-shard execution** internally!
- **Real Cryptographic Authentication, SQLite User Directory & Session Governance (`src/security/mod.rs`)**:
  - Every REST and `/ws?token=...` endpoint mandates server-issued Bearer session tokens (`10,000`-round `PBKDF2-HMAC-SHA256` with 128-bit random salt persisted in SQLite `rbac_users`).
  - Built-in **5-attempt brute-force lockout (60s)**, **full operator account CRUD**, **password change/reset**, **instant multi-service session revocation on account disable**, and **1-click active session force-signout**.
- **6 Production Arbitrage Strategy Archetypes + 5 Distributed Split-Brain Safeguards**: Cross-CEX Spot Taker-Taker, Maker-Taker Rebate, UTA Delta-Neutral Funding Carry, Auto-Graph Triangular Cycle, Zero-Fee Rebalance & VIP Assist, and the **6th Strategy — Anchor-Target Dislocation & Flash-Wick Sniper**.

---

## Bilingual Documentation Index

| Document | English | 简体中文 |
|----------|---------|---------|
| **README Overview** | [README.md](./README.md) | [README.zh-CN.md](./README.zh-CN.md) |
| **v4.0 5-Service Isolation, PBKDF2 RBAC & Distributed Fleet Architecture** | [docs/en/architecture.md](./docs/en/architecture.md) | [docs/zh-CN/architecture.md](./docs/zh-CN/architecture.md) |
| **Admin Console & Read-Only Observation Desk Guide** | [docs/en/admin-guide.md](./docs/en/admin-guide.md) | [docs/zh-CN/admin-guide.md](./docs/zh-CN/admin-guide.md) |
| **REST, Fleet Scheduler, WebSocket & Prometheus API** | [docs/en/api-reference.md](./docs/en/api-reference.md) | [docs/zh-CN/api-reference.md](./docs/zh-CN/api-reference.md) |

---

## UI Screenshots (Apple HIG Separated Web Services)

### 1. Standalone Observation Desk (`apps/desk-web :3001`) — Live PnL Overview & Active Strategies
![Observation Desk — Live PnL Overview](./docs/assets/en/desk-overview.png)

### 2. Standalone Observation Desk (`apps/desk-web :3001`) — Multi-Exchange Orderbooks & Funding Rate Ranking
![Observation Desk — Orderbooks & Funding Rates](./docs/assets/en/desk-market-orderbooks.png)

### 3. Standalone Admin Console (`apps/admin-web :3000`) — Granular Trading Pair × Account × Depth Rule Matrix
![Admin Backend — Trading Pair Routing Rules](./docs/assets/en/admin-routing-rules.png)

### 4. Standalone Admin Console (`apps/admin-web :3000`) — 4-Tier Market Depth (`BBO` / `L2-5` / `L2-20` / `L2-50`) & WS Sharding
![Admin Backend — Market Depth & WS Subscriptions](./docs/assets/en/admin-ws-subscriptions.png)

### 5. Standalone Admin Console (`apps/admin-web :3000`) — Strategy Lifecycle Management & Strategy Details Modal
![Admin Backend — Strategy Management & Guide Modal](./docs/assets/en/admin-strategy-guide.png)

---

## ArbitrageOS v4.0 Five-Service Physical Isolation Topology

```mermaid
flowchart TB
    subgraph ZoneAdmin["Private Control Network (Operators Only · Viewer Login Rejected HTTP 403)"]
        AdminWeb["Standalone Admin Web Process\napps/admin-web (:3000)"]
        AdminAPI["Standalone Admin-API Process\ncrates/arb-admin-api (:8080)\nPBKDF2 Auth · AES-256 Vault · Fleet Scheduler"]
        AdminWeb -->|"Bearer Token REST & WS"| AdminAPI
    end

    subgraph ZoneDesk["Observer / Audit DMZ Network (Physically Read-Only · Zero Vault or Mutation Routes)"]
        DeskWeb["Standalone Desk Web Process\napps/desk-web (:3001)"]
        DeskAPI["Standalone Read-Only Desk-API Process\ncrates/arb-desk-api (:8081)\nSanitized Telemetry Sync · Zero Write Code · RCU WS"]
        DeskWeb <-->|"Read-Only Bearer Session & RCU WS"| DeskAPI
    end

    subgraph ZoneExec["Regional Execution Zone (Intra-Node 0.1µs Lock-Free Shards · Direct CEX WS)"]
        W1["arb-worker: worker-tokyo-01 (:9091 · Tokyo · Binance 2ms)"]
        W2["arb-worker: worker-hk-02 (:9092 · Hong Kong · OKX 2ms)"]
        W3["arb-worker: worker-sg-03 (:9093 · Singapore · Bybit 2ms)"]
    end

    DeskAPI -->|"X-Cluster-Node-Token Sanitized Sync & Auth Verify"| AdminAPI
    W1 & W2 & W3 <-->|"X-Cluster-Node-Token Heartbeat / Fencing Lease Sync / Outbox Flush"| AdminAPI
```

### 4-Tier RBAC Roles & Physical Service Access Matrix (SQLite-Persisted, Changeable After First Sign-In)

| Initial Account / Password | Role (`UserRole`) | Read-Only Observation Desk (`:3001` -> `:8081`) | Admin Console (`:3000` -> `:8080`) | Privileges |
|----------------------------|-------------------|-------------------------------------------------|------------------------------------|------------|
| `admin` / `admin123` | **`SuperAdmin`** | ✓ Permitted | ✓ Permitted | Full system control (`AES-256-GCM` API key vault, operator user CRUD, password resets, active session kicks, config rollback) |
| `risk` / `risk123` | **`RiskOfficer`** | ✓ Permitted | ✓ Permitted | Governs `MasterRiskCeiling`, per-venue fault isolation & strategy controls; denied access to API key vault & user management |
| `trader` / `trader123` | **`QuantOperator`** | ✓ Permitted | ✓ Permitted | Manages pair rules, strategy lifecycles & worker placement (bounded by `MasterRiskCeiling`); denied vault & ceiling edits |
| `auditor` / `auditor123` | **`Viewer`** | ✓ **Observation Desk Only** | ✕ **Rejected (`HTTP 403`)** | Strictly read-only observation & CSV blotter export on isolated Desk service |

---

## Quickstart & 7-Process Separated Deployment

### Option 1: 1-Click Local 7-Process Physically Separated Cluster (Recommended)

```bash
git clone https://github.com/dhlyf666666/cex-arbitrage-system.git
cd cex-arbitrage-system

# Compiles & starts 7 independent OS processes:
# [1] arb-admin-api      (:8080 Standalone Admin & Fleet Control-Plane API)
# [2] arb-desk-api       (:8081 Standalone Read-Only Observation Desk API)
# [3..5] arb-worker x 3  (:9091 Tokyo / :9092 Hong Kong / :9093 Singapore Headless Workers)
# [6] apps/admin-web     (:3000 Standalone Admin Console Web Server)
# [7] apps/desk-web      (:3001 Standalone Read-Only Observation Desk Web Server)
./scripts/start-cluster.sh

# Cleanly stop all 7 cluster processes
./scripts/stop-cluster.sh
```

### Option 2: Multi-Host / Multi-Zone Production Deployment

```bash
# 1. [Private Control Host] Launch standalone arb-admin-api (:8080) & apps/admin-web (:3000)
ARB_CLUSTER_SECRET="your-prod-cluster-secret" \
cargo run --release --bin arb-admin-api -- --host 0.0.0.0 --port 8080
ARB_ADMIN_API_URL="http://<ADMIN_API_IP>:8080" node apps/admin-web/server.mjs

# 2. [Observer DMZ Host] Launch standalone read-only arb-desk-api (:8081) & apps/desk-web (:3001)
ARB_CLUSTER_SECRET="your-prod-cluster-secret" \
cargo run --release --bin arb-desk-api -- --host 0.0.0.0 --port 8081 --admin-upstream http://<ADMIN_API_IP>:8080
ARB_DESK_API_URL="http://<DESK_API_IP>:8081" node apps/desk-web/server.mjs

# 3. [Tokyo / HK / SG Execution Hosts] Launch headless arb-worker binaries
ARB_CLUSTER_SECRET="your-prod-cluster-secret" \
cargo run --release --bin arb-worker -- \
  --node-id worker-tokyo-01 --region ap-northeast-1 --zone apne1-az4 \
  --control-url http://<ADMIN_API_IP>:8080 --listen-port 9091 --shards 8 \
  --binance-rtt-ms 2 --okx-rtt-ms 19 --bybit-rtt-ms 24
```

### Option 3: Docker Compose 7-Container Commercial Cluster

```bash
cp .env.example .env
# Launches arb-admin-api + arb-desk-api + 3 regional arb-worker containers + arb-admin-web (:3000) + arb-desk-web (:3001)
docker compose up --build -d
```

### Automated Quality & 6-Crate Integration Suite (25 End-to-End Tests)

```bash
node --check apps/admin-web/admin.js && node --check apps/desk-web/desk.js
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
