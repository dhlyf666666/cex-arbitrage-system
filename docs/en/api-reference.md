# ArbitrageOS v1.0 — REST, RBAC Admin, WebSocket & Prometheus API Reference

**English** | **[简体中文](../zh-CN/api-reference.md)**

## 1. Portals, Real-Time Streams & Observability

| Method & Path | Description |
|---------------|-------------|
| `GET /` or `GET /desk` | Portal A: Real-Time Quantitative Trading Desk UI (6 views). |
| `GET /admin` | Portal B: Dedicated System Configuration & Risk Admin Console UI (9 views). |
| `GET /ws` | Real-time WebSocket push stream delivering full `DashboardStatePayload`. |
| `GET /metrics` | Prometheus OpenMetrics exporter (`arbitrage_net_pnl_usd`, `arbitrage_protected_nav_usd`, `arbitrage_active_ws_topics`, etc.). |
| `GET /api/health` | Liveness, config version, execution/feed mode, and circuit breaker status. |
| `GET /api/state` | Full snapshot including stats, risk shields, accounts, rules, instances, WS shards, waterfall, dust, treasury, and alpha decay. |

## 2. RBAC Authentication & User Roles

Headers supported on all `/api/admin/*` and `/api/control/*` endpoints:
- `Authorization: Bearer <session_token>` (obtained from `POST /api/auth/login`)
- `X-Simulated-Role: super_admin | risk_officer | quant_operator | viewer` (in local workstation mode when `ARB_REQUIRE_LOGIN=false`)

| Endpoint | Minimum Role | Description |
|----------|--------------|-------------|
| `POST /api/auth/login` | Public | Authenticate `{ "username", "password" }` -> returns `UserSession` token. |
| `GET /api/auth/status` | Public | Current authentication requirement and active `UserRole`. |
| `GET /api/admin/users` | `Viewer` | List RBAC operator accounts. |
| `POST /api/admin/users` | `SuperAdmin` | Create or update RBAC user and role. |

## 3. Enterprise v1.0 Domain Management Endpoints

| Method & Path | Minimum Role | Description |
|---------------|--------------|-------------|
| `GET / PUT /api/admin/accounts` | `Viewer` / `SuperAdmin` | List or upsert exchange accounts (`AES-256-GCM` secret encryption, UTA mode, VIP fees). |
| `DELETE /api/admin/accounts/:id` | `SuperAdmin` | Delete exchange account and reconcile WS subscriptions. |
| `POST /api/admin/accounts/:id/diagnostics` | `QuantOperator` | Probe exchange `/time` REST endpoint for RTT & NTP server clock offset. |
| `GET /api/admin/catalog` | `Viewer` | List all Spot/Perp `InstrumentSpec`s and multi-chain network routes. |
| `PUT /api/admin/catalog/spec` | `QuantOperator` | Upsert custom tick/lot/multiplier specification. |
| `POST /api/admin/catalog/sync` | `QuantOperator` | Sync live `tickSize` & `lotSize` from OKX V5 and Binance Vision REST. |
| `POST /api/admin/catalog/wallet-status` | `QuantOperator` | Update deposit/withdraw wallet health (triggers Frozen-Wallet Shield when suspended). |
| `GET / PUT / DELETE /api/admin/rules` | `Viewer` / `QuantOperator` | Manage per-symbol × account × direction × depth routing rules (hot-reconciles WS topics). |
| `GET / PUT /api/admin/instances` | `Viewer` / `QuantOperator` | Manage strategy instances & Canary lifecycle stages (bounded by `MasterRiskCeiling`). |
| `POST /api/admin/presets/:id/instantiate` | `QuantOperator` | 1-click instantiate an onboarding strategy preset template. |
| `GET /api/admin/subscriptions` | `Viewer` | Inspect active WS shards, native channels, pruned topics, and bandwidth saved %. |
| `PUT /api/admin/subscriptions/config` | `QuantOperator` | Hot-update global `DepthTier`, `PushSpeed`, shard capacity, and batch framing. |
| `GET /api/admin/treasury` | `Viewer` | Protected NAV, Macro Beta Perp Hedge coverage, in-flight transfers, and reconciliation. |
| `POST /api/admin/treasury/transfer` | `QuantOperator` | Initiate optimal-chain transfer with Protected In-Flight NAV. |
| `POST /api/admin/treasury/transfer/:id/settle` | `QuantOperator` | Credit arrived cross-chain transfer to destination exchange wallet. |
| `POST / DELETE /api/admin/treasury/macro-hedge/sync` | `QuantOperator` | Sync or clear 100% Macro Base-Inventory Perp Short hedge. |
| `POST /api/admin/oms/dust/sweep` | `QuantOperator` | Sweep accumulated fractional base-asset dust (`>= $5`) into USDT. |
| `POST /api/admin/backtest/run` | `QuantOperator` | Run deterministic event-driven network RTT latency replay backtest. |
| `GET / PUT /api/admin/risk/ceiling` | `Viewer` / `RiskOfficer` | View or update `MasterRiskCeiling` & 5 Black-Swan Shield thresholds. |
| `POST /api/admin/risk/isolate-venue` | `QuantOperator` | Isolate or restore a single exchange without halting healthy venues. |
| `GET /api/admin/config/versions` | `Viewer` | List historical TOML configuration snapshots from SQLite `config_versions`. |
| `POST /api/admin/config/rollback/:version` | `QuantOperator` | 1-click hot-rollback system configuration to historical `version`. |
