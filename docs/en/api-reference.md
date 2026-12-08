# REST, Admin & WebSocket API Reference

**English** | **[简体中文](../zh-CN/api-reference.md)**

---

## 1. Authentication

When the environment variable `ARB_ADMIN_TOKEN` is set to a non-empty string, all `/api/admin/*` and `/api/control/*` endpoints require authentication via either header:

- `X-Admin-Token: <your-token>`
- `Authorization: Bearer <your-token>`

Optional audit attribution header:
- `X-Admin-Actor: <operator-name>` (defaults to `"admin-console"` in audit logs).

Check auth status:
- `GET /api/auth/status` -> `{"auth_required": true, "authenticated": false}`

---

## 2. Public Monitoring & Streaming Endpoints

| Method | Path | Description |
|--------|------|-------------|
| `GET` | `/` | Serves the bilingual Web Trading Terminal & Admin Console |
| `GET` | `/ws` | Real-time WebSocket stream pushing `DashboardStatePayload` JSON frames |
| `GET` | `/api/health` | Health probe returning `status`, `config_version`, `execution_mode`, `feed_mode`, `circuit_breaker_active` |
| `GET` | `/api/state` | Full current `DashboardStatePayload` snapshot (`stats`, `risk`, `books`, `funding`, `wallets`, `recent_opportunities`, `recent_executions`, `pnl_curve`) |

---

## 3. Quick Runtime Control Endpoints

| Method | Path | Request JSON Body | Description |
|--------|------|-------------------|-------------|
| `POST` | `/api/control/pause` | `{"paused": true}` | Pause or resume automated order dispatch |
| `POST` | `/api/control/strategy` | `{"strategy": "spatial" \| "funding_rate" \| "triangular", "enabled": true}` | Hot-toggle an individual strategy |
| `POST` | `/api/control/circuit-breaker` | `{"action": "trip" \| "reset", "reason": "..."}` | Engage manual kill-switch or reset circuit breaker |
| `POST` | `/api/sim/inject` | `{"scenario": "spatial" \| "funding" \| "triangular" \| "rollback"}` | Inject simulation dislocation or trigger single-leg rollback drill |

---

## 4. Admin Configuration & Management Endpoints (`/api/admin/*`)

| Method | Path | Description |
|--------|------|-------------|
| `GET` | `/api/admin/config` | Returns `{ version, runtime_file, config, toml_raw }` |
| `PUT` | `/api/admin/config/strategies` | Validates, hot-reloads, and persists `StrategiesConfig` (`spatial`, `funding`, `triangular` + `cycles`) |
| `PUT` | `/api/admin/config/exchanges` | Validates, hot-reloads, and persists `execution_mode`, `feed_mode`, `symbols`, and per-exchange fee/endpoint configs (enforces credential safety check for `live` mode) |
| `PUT` | `/api/admin/config/risk` | Validates, hot-reloads, and persists `RiskConfig` guardrails |
| `POST` | `/api/admin/config/import-toml` | Validates and hot-imports a complete TOML configuration string (`{"toml": "..."}`) |
| `POST` | `/api/admin/config/reset` | Restores factory `config/default.toml` settings and resets circuit breaker |
| `GET` | `/api/admin/credentials` | Returns masked API credential readiness (`binance_key_masked: "ak_****789"`, never raw secrets) |
| `PUT` | `/api/admin/credentials` | Updates or clears exchange API keys/secrets/passphrase in `CredentialVault` |
| `POST` | `/api/admin/portfolio/balance` | Adjusts virtual spot balance (`{"exchange": "binance", "asset": "USDT", "amount": "80000"}`) |
| `POST` | `/api/admin/portfolio/reset` | Resets all paper wallets and clears open perp hedges |
| `DELETE` | `/api/admin/telemetry` | Resets execution counters and PnL curve history |
| `GET` | `/api/admin/export/executions.csv` | Downloads CSV execution and PnL ledger |
| `GET` | `/api/admin/executions` | SQLite filtered execution blotter (`?strategy=...&status=...&limit=100`) |
| `POST` | `/api/admin/positions/:id/close` | Atomically unwinds an open Spot-Perp hedged position (`Sell Spot + Buy Perp`) |
| `POST` | `/api/admin/positions/settle-funding` | Settles an 8h funding interval across open Spot-Perp hedges |
| `POST` | `/api/admin/portfolio/rebalance` | Executes cross-venue inventory rebalance transfer (`from_exchange`, `to_exchange`, `asset`, `amount`) |
| `PUT` | `/api/admin/config/alerts` | Updates Feishu/Slack/Telegram webhook channels and alert triggers |
| `POST` | `/api/admin/alerts/ack` | Marks all system alerts as acknowledged in SQLite |
| `POST` | `/api/admin/alerts/test` | Dispatches a connectivity test alert to configured webhooks |
| `GET` | `/api/admin/audit-logs` | Returns chronological list of SQLite-persisted `AuditEntry` records |
