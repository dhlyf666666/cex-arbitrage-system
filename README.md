# ArbitrageOS v4.0 — Five-Repository Commercial Multi-CEX Arbitrage Suite (Core Engine & Control-Plane Repo)

**English** | **[简体中文](./README.zh-CN.md)**

**ArbitrageOS** is architected as a **5-Repository Commercial Polyrepo Suite** enforcing strict Git source-code access boundaries, independent CI/CD pipelines, and physical network-zone isolation across **Binance**, **OKX**, **Bybit**, and **AstralX (OpenAPI V10)**:

## ArbitrageOS Five-Repository Commercial Suite

| Independent Repository | Service Role | Default Port | Codebase & Network Security Zone |
|------------------------|--------------|--------------|----------------------------------|
| **1. [`cex-arbitrage-system`](https://github.com/dhlyf666666/cex-arbitrage-system)** *(This Repo)* | Core Rust Quant Engine (`arb-types` / `arb-runtime`) & **`arb-admin-api`** Control-Plane | `:8080` | **Core Quant & Private Control Zone** (Salted PBKDF2 Auth, AES-256 Vault, Fleet Scheduler; zero frontend code) |
| **2. [`cex-arbitrage-worker`](https://github.com/dhlyf666666/cex-arbitrage-worker)** | Autonomous Headless Execution Node (**`arb-worker`**) | `:9091+` | **Exchange-Adjacent Colocation (Tokyo / HK / SG)** (`0.1 µs` lock-free multi-shard kernel + split-brain fencing leases) |
| **3. [`cex-arbitrage-desk-api`](https://github.com/dhlyf666666/cex-arbitrage-desk-api)** | Physically Isolated Read-Only **`arb-desk-api`** | `:8081` | **Observer / Audit DMZ** (**Zero Cargo dependency on core engine** — zero strategy alpha, zero vault, zero write routes) |
| **4. [`cex-arbitrage-admin-web`](https://github.com/dhlyf666666/cex-arbitrage-admin-web)** | Standalone Enterprise **Admin Console Web** | `:3000` | **Internal Admin Frontend Team** (Mandatory PBKDF2 login gate; `Viewer` accounts rejected `HTTP 403`) |
| **5. [`cex-arbitrage-desk-web`](https://github.com/dhlyf666666/cex-arbitrage-desk-web)** | Standalone Read-Only **Observation Desk Web** | `:3001` | **Audit / LP / Wallboard Team (DMZ)** (Zero admin views, zero vault modals, zero mutation buttons) |

---

## Bilingual Documentation Index

| Document | English | 简体中文 |
|----------|---------|---------|
| **README Overview** | [README.md](./README.md) | [README.zh-CN.md](./README.zh-CN.md) |
| **Low-Latency Rust Systems & Engineering Internals Deep-Dive (Lock-Free / Shards / Fencing)** | [docs/en/engineering-internals.md](./docs/en/engineering-internals.md) | [docs/zh-CN/engineering-internals.md](./docs/zh-CN/engineering-internals.md) |
| **End-to-End Execution Flow & 6-Model Quant Calculation Guide (Worked Dollar Examples)** | [docs/en/calculation-and-flow.md](./docs/en/calculation-and-flow.md) | [docs/zh-CN/calculation-and-flow.md](./docs/zh-CN/calculation-and-flow.md) |
| **v4.0 5-Service Isolation, PBKDF2 RBAC & Distributed Fleet Architecture** | [docs/en/architecture.md](./docs/en/architecture.md) | [docs/zh-CN/architecture.md](./docs/zh-CN/architecture.md) |
| **Admin Console & Read-Only Observation Desk Guide** | [docs/en/admin-guide.md](./docs/en/admin-guide.md) | [docs/zh-CN/admin-guide.md](./docs/zh-CN/admin-guide.md) |
| **REST, Fleet Scheduler, WebSocket & Prometheus API** | [docs/en/api-reference.md](./docs/en/api-reference.md) | [docs/zh-CN/api-reference.md](./docs/zh-CN/api-reference.md) |

---

## UI Screenshots (Apple HIG Separated Web Services)

### 1. Standalone Observation Desk (`cex-arbitrage-desk-web :3001`) — Live PnL Overview & Active Strategies
![Observation Desk — Live PnL Overview](./docs/assets/en/desk-overview.png)

### 2. Standalone Observation Desk (`cex-arbitrage-desk-web :3001`) — Multi-Exchange Orderbooks & Funding Rate Ranking
![Observation Desk — Orderbooks & Funding Rates](./docs/assets/en/desk-market-orderbooks.png)

### 3. Standalone Admin Console (`cex-arbitrage-admin-web :3000`) — Granular Trading Pair × Account × Depth Rule Matrix
![Admin Backend — Trading Pair Routing Rules](./docs/assets/en/admin-routing-rules.png)

### 4. Standalone Admin Console (`cex-arbitrage-admin-web :3000`) — 4-Tier Market Depth (`BBO` / `L2-5` / `L2-20` / `L2-50`) & WS Sharding
![Admin Backend — Market Depth & WS Subscriptions](./docs/assets/en/admin-ws-subscriptions.png)

### 5. Standalone Admin Console (`cex-arbitrage-admin-web :3000`) — Strategy Lifecycle Management & Strategy Details Modal
![Admin Backend — Strategy Management & Guide Modal](./docs/assets/en/admin-strategy-guide.png)

---

## ArbitrageOS v4.0 Five-Service Physical Isolation Topology

```mermaid
flowchart TB
    subgraph ZoneAdmin["Private Control Network (Operators Only · Viewer Login Rejected HTTP 403)"]
        AdminWeb["Standalone Admin Web Process\ncex-arbitrage-admin-web (:3000)"]
        AdminAPI["Standalone Admin-API Process\ncrates/arb-admin-api (:8080)\nPBKDF2 Auth · AES-256 Vault · Fleet Scheduler"]
        AdminWeb -->|"Bearer Token REST & WS"| AdminAPI
    end

    subgraph ZoneDesk["Observer / Audit DMZ Network (Physically Read-Only · Zero Vault or Mutation Routes)"]
        DeskWeb["Standalone Desk Web Process\ncex-arbitrage-desk-web (:3001)"]
        DeskAPI["Standalone Read-Only Desk-API Process\ncex-arbitrage-desk-api (:8081)\nSanitized Telemetry Sync · Zero Write Code · RCU WS"]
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

### 4-Tier RBAC Roles & Physical Service Access Matrix (PostgreSQL / MySQL / SQLite Persisted)

| Initial Account / Password | Role (`UserRole`) | Read-Only Observation Desk (`:3001` -> `:8081`) | Admin Console (`:3000` -> `:8080`) | Privileges |
|----------------------------|-------------------|-------------------------------------------------|------------------------------------|------------|
| `admin` / `admin123` | **`SuperAdmin`** | ✓ Permitted | ✓ Permitted | Full system control (`AES-256-GCM` API key vault, Cloud DB hot-switch, operator user CRUD, password resets, session kicks, config rollback) |
| `risk` / `risk123` | **`RiskOfficer`** | ✓ Permitted | ✓ Permitted | Governs `MasterRiskCeiling`, per-venue fault isolation & strategy controls; denied access to API key vault & user management |
| `trader` / `trader123` | **`QuantOperator`** | ✓ Permitted | ✓ Permitted | Manages pair rules, strategy lifecycles & worker placement (bounded by `MasterRiskCeiling`); denied vault & ceiling edits |
| `auditor` / `auditor123` | **`Viewer`** | ✓ **Observation Desk Only** | ✕ **Rejected (`HTTP 403`)** | Strictly read-only observation & CSV blotter export on isolated Desk service |

### Cloud Relational Persistence (`PostgreSQL` Default + `MySQL / TiDB Serverless` + `SQLite` Fallback)

- **Zero Trading-Path Latency (`0.00 ms` Impact)**: Regional `arb-worker` execution nodes remain **100% database-free and in-memory**; only `arb-admin-api` (`:8080`) connects to the database via an async connection pool + background batched write-behind WAL pipeline.
- **Configuration-Driven & Runtime Hot-Switchable**: Defaults to `driver = "postgres"` in `config/default.toml` (overridable via `ARB_DATABASE_DRIVER=postgres|mysql|sqlite` and `ARB_DATABASE_URL` / `DATABASE_URL`, or hot-switched live with 1-click TLS connection probing inside `cex-arbitrage-admin-web` -> **Cloud DB & Config Backup**).
- **Cloud Free-Tier Ready**: Built-in TLS (`rustls`), automatic compatibility with **Aiven PostgreSQL**, **Supabase PgBouncer (`:6543` transaction pooler)**, **Neon Serverless Postgres**, and **TiDB Cloud Serverless / MySQL 8.0**, persisting all **9 core tables** (`rbac_users`, `exchange_accounts` [with `AES-256-GCM` ciphertexts], `routing_rules`, `strategy_instances`, `config_versions`, `executions`, `hedged_positions`, `system_alerts`, `audit_logs`).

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
# [6] cex-arbitrage-admin-web     (:3000 Standalone Admin Console Web Server)
# [7] cex-arbitrage-desk-web      (:3001 Standalone Read-Only Observation Desk Web Server)
./scripts/start-cluster.sh

# Cleanly stop all 7 cluster processes
./scripts/stop-cluster.sh
```

### Option 2: Multi-Host / Multi-Zone Production Deployment

```bash
# 1. [Private Control Host] Launch standalone arb-admin-api (:8080) & cex-arbitrage-admin-web (:3000)
ARB_CLUSTER_SECRET="your-prod-cluster-secret" \
cargo run --release --bin arb-admin-api -- --host 0.0.0.0 --port 8080
ARB_ADMIN_API_URL="http://<ADMIN_API_IP>:8080" node ../cex-arbitrage-admin-web/server.mjs

# 2. [Observer DMZ Host] Launch standalone read-only arb-desk-api (:8081) & cex-arbitrage-desk-web (:3001)
ARB_CLUSTER_SECRET="your-prod-cluster-secret" \
cargo run --release --bin arb-desk-api -- --host 0.0.0.0 --port 8081 --admin-upstream http://<ADMIN_API_IP>:8080
ARB_DESK_API_URL="http://<DESK_API_IP>:8081" node ../cex-arbitrage-desk-web/server.mjs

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
node --check ../cex-arbitrage-admin-web/admin.js && node --check ../cex-arbitrage-desk-web/desk.js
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
