# ArbitrageOS v4.0 — 5-Service REST, Cluster RPC, WebSocket & Prometheus API Reference

**English** | **[简体中文](../zh-CN/api-reference.md)**

## 1. 5-Service Network & Security Zone Overview

| Standalone Service (Repository) | Default Port | Authentication | Exposed Surface |
|---------------------------------|--------------|----------------|-----------------|
| **`arb-admin-api`** (`cex-arbitrage-system`) | `:8080` | `Authorization: Bearer <admin_token>` (`Viewer` denied `403`) | Admin REST mutations, Fleet Lease Scheduler, RBAC Directory, `/ws?token=...`, Internal Cluster RPC |
| **`arb-desk-api`** (`cex-arbitrage-desk-api`) | `:8081` | `Authorization: Bearer <desk_token>` | Read-only sanitized `/api/desk/*`, zero-lock RCU `/ws?token=...`, `/metrics` (all `/api/admin/*` & `/api/control/*` return `404`) |
| **`arb-worker`** (`cex-arbitrage-worker`) | `:9091+` | Internal probe read-only | Exposes strictly `/worker/health` and Prometheus `/metrics` |
| **Admin Console Web** (`cex-arbitrage-admin-web`) | `:3000` | Mandatory login gate | Static assets, `/runtime-config.js`, `/healthz` (same-origin Nginx proxy to `:8080` in Docker) |
| **Observation Desk Web** (`cex-arbitrage-desk-web`) | `:3001` | Mandatory login gate | Static assets, `/runtime-config.js`, `/healthz` (same-origin Nginx proxy to `:8081` in Docker) |

---

## 2. Enterprise RBAC Authentication & Session Governance (`arb-admin-api :8080`)

All protected endpoints strictly enforce salted 10,000-round `PBKDF2-HMAC-SHA256` `Authorization: Bearer <session_token>` headers:

| Method & Path | Minimum Role | Description |
|---------------|--------------|-------------|
| `POST /api/auth/login` | Public | Verify credentials and issue Bearer session (`Viewer` accounts are rejected from Admin Console with `403 Forbidden`; consecutive failures trigger brute-force lockout). |
| `GET /api/auth/me` | Authenticated | Inspect active operator identity, role, and fine-grained permission flags. |
| `POST /api/auth/logout` | Authenticated | Destroy active Bearer session token. |
| `POST /api/auth/change-password` | Authenticated | Self-service password rotation after verifying current password. |
| `GET / POST /api/admin/users` | `SuperAdmin` | List, create, or update staff accounts & roles (disabling an account immediately revokes active sessions across both Admin & Desk). |
| `POST /api/admin/users/:username/reset-password` | `SuperAdmin` | Force-reset an operator's password and evict active sessions. |
| `DELETE /api/admin/users/:username` | `SuperAdmin` | Delete operator account (protected against deleting the last enabled `SuperAdmin`). |
| `GET / DELETE /api/admin/sessions/:id` | `SuperAdmin` | List active sessions and force-evict any session immediately. |

---

## 3. Distributed Worker Fleet Scheduler & Internal Cluster RPC (`arb-admin-api :8080`)

| Method & Path | Auth Requirement | Description |
|---------------|------------------|-------------|
| `GET /api/admin/fleet` | `Trader`+ | Inspect online `arb-worker` topology, measured exchange RTTs, active strategy leases, and failover audit log. |
| `POST /api/admin/fleet/assign` | `Trader`+ | Update strategy `PlacementPolicy` (`latency_affinity` / `least_loaded` / `manual_pin`) or live-migrate across nodes (bumps `lease_epoch`). |
| `POST /api/admin/fleet/nodes/:id/drain` | `Trader`+ | Initiate graceful maintenance drain or resume active service on a worker node. |
| `POST /api/admin/fleet/nodes/:id/failover-drill` | `Trader`+ | Simulate dead-node outage to verify monotonic lease fencing and automatic failover. |
| `PUT /api/admin/fleet/policy` | `RiskOfficer`+ | Configure auto-failover toggle, `lease_ttl_ms` (default `10s`), and heartbeat timeout. |
| `POST /api/v1/cluster/internal/register` | `X-Cluster-Node-Token` | Worker node registration returning initial `lease_epoch`, sliced `NodeRiskQuota`, and `WorkerRuntimeConfigSync`. |
| `POST /api/v1/cluster/internal/heartbeat` | `X-Cluster-Node-Token` | `1.5s` lease renewal reporting real OS RSS/CPU, measured RTTs, and intra-node `ClusterRuntimeSnapshot`. |
| `POST /api/v1/cluster/internal/telemetry` | `X-Cluster-Node-Token` | Batch flush from `ResilientOutbox` (fences stale `lease_epoch` zombies with `stale_lease_fenced = true`). |
| `GET /api/v1/cluster/internal/desk-snapshot` | `X-Cluster-Node-Token` | Internal feed for `arb-desk-api (:8081)` delivering sanitized telemetry with `accounts` and `rules` stripped. |

---

## 4. Enterprise Domain & Risk Governance Endpoints (`arb-admin-api :8080`)

| Method & Path | Minimum Role | Description |
|---------------|--------------|-------------|
| `GET / PUT / DELETE /api/admin/accounts` | `SuperAdmin` | Manage exchange subaccounts (`AES-256-GCM` encrypted secrets, UTA margin mode, VIP/maker-rebate fee tiers). |
| `POST /api/admin/accounts/:id/diagnostics` | `Trader`+ | Probe exchange `/time` REST endpoint for RTT latency and NTP clock offset. |
| `GET / PUT / DELETE /api/admin/rules` | `Trader`+ | Manage per-symbol × account × blocked-direction × depth routing rules. |
| `GET / PUT / DELETE /api/admin/instances` | `Trader`+ | Manage 6-archetype strategy instances across `ShadowPaper -> CanaryLive (\$250) -> ProductionLive`. |
| `GET / PUT /api/admin/catalog` | `Trader`+ | Query or update the per-coin exchange wallet matrix (`asset_wallets`) and pair precision/multiplier specs (`specs`). |
| `POST /api/admin/catalog/sync` | `Trader`+ | Synchronize live `price_tick` & `qty_step` specs from exchange public REST endpoints. |
| `POST /api/admin/catalog/wallet-status` | `Trader`+ | Independently toggle `deposit_enabled` and `withdraw_enabled` per **Single Coin** (e.g., `BTC` or `USDT`) on an exchange — propagates to all Base/Quote Spot pairs, Treasury transfers, and distributed `arb-worker` nodes. |
| `GET / PUT /api/admin/subscriptions/config` | `Trader`+ | Hot-update market depth tiers (`BBO` / `L2-5` / `L2-20` / `L2-50`) and WS connection shard limits. |
| `POST /api/admin/treasury/transfer` | `Trader`+ | Validate source coin withdrawal & destination coin deposit health, then route cross-exchange transfers via lowest-fee open chain with Protected In-Flight NAV. |
| `POST / DELETE /api/admin/treasury/macro-hedge/sync` | `Trader`+ | Sync or unwind 100% Spot base-inventory 1x Perp short protection. |
| `GET / PUT /api/admin/risk/ceiling` | `RiskOfficer`+ | View or update `MasterRiskCeiling` hard limits and Black-Swan shield thresholds. |
| `POST /api/admin/risk/isolate-venue` | `Trader`+ | Isolate or restore an individual exchange (hot-synced to all workers within `1.5s`). |
| `POST / PUT /api/admin/database/{test,config}` | `SuperAdmin` | Probe TLS RTT latency and zero-downtime hot-switch across Cloud `PostgreSQL` (default), Cloud `MySQL`, and local `SQLite`. |
| `GET / POST /api/admin/config/rollback/:version` | `Trader`+ | Inspect versioned relational DB TOML snapshots and 1-click hot-rollback to any historical version. |

---

## 5. Standalone Read-Only Observation Desk Endpoints (`arb-desk-api :8081`)

| Method & Path | Auth Requirement | Description |
|---------------|------------------|-------------|
| `POST /api/desk/auth/login` | Public | Authenticate observer/auditor (`Viewer` and above permitted) -> issues read-only Desk Bearer session. |
| `GET /api/desk/state` | `Bearer <desk_token>` | Sanitized read-only cluster snapshot (`accounts` and `rules` absent). |
| `GET /api/desk/fleet` | `Bearer <desk_token>` | Read-only distributed worker fleet status and lease placement view. |
| `GET /api/desk/export/executions.csv` | `Bearer <desk_token>` | Export execution blotter audit CSV. |
| `GET /ws?token=<desk_token>` | `desk_token` | Zero-lock `Arc<String>` RCU real-time WebSocket stream. |
