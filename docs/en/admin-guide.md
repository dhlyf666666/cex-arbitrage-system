# ArbitrageOS v1.0 — Dual-Portal Admin & Trading Desk Operations Guide

**English** | **[简体中文](../zh-CN/admin-guide.md)**

## 1. Dual-Portal Navigation (`/desk` vs `/admin`)

ArbitrageOS v1.0 cleanly separates high-frequency monitoring from configuration governance:
- **Portal A — Trading Desk (`/desk`)**: Designed for live desk monitoring. Contains 6 views:
  1. **Live Desk Overview**: Protected NAV, Net Realized PnL, 50ms Signal Survival %, PnL SVG curve, and Fault/Black-Swan Drills.
  2. **L2/BBO Matrix & WS Shards**: Live orderbook spreads alongside active WebSocket shards and bandwidth savings.
  3. **Derivatives & Liquidation Monitor**: Tracks leverage, margin ratio %, distance to liquidation (`<15%` auto-deleverage), 1–5 ADL indicator lights, break-even days, and `4h/8h` funding settlement.
  4. **OMS Blotter & Dust Sweeper**: SQLite execution audit table, CSV export, Auto-Graph discovered triangles, and 1-Click Dust Sweeper.
  5. **PnL Waterfall & Alpha Decay**: Full gross-to-net PnL decomposition and 50ms/150ms post-signal orderbook decay measurements.
  6. **5 Black-Swan Shields & Alerts**: Real-time shield health and 1-click single-venue fault isolation (`Isolate Venue`).

- **Portal B — Admin Control Console (`/admin`)**: Dedicated back-office configuration center with 9 modules:
  1. **3-Step Guided Onboarding & Preset Marketplace**: 1-click instantiation of 4 institutional templates into `ShadowPaper`.
  2. **Multi-Account Encrypted Vault**: Configure sub-accounts, `UnifiedTradingAccount (UTA)`, negative Maker rebates, BNB/OKB fee discount toggle, and run **NTP Clock Offset Diagnostics**.
  3. **Instrument Catalog & Live Sync**: Sync live `price_tick` and `qty_step` from OKX V5 & Binance REST; toggle wallet maintenance status.
  4. **Symbol × Account × Depth Rule Matrix**: Enable/disable individual pairs, select allowed sub-accounts, block specific directions, and override subscription depth (`BBO`, `L2Top5`, `L2Top20`, `L2Incremental50`).
  5. **Market Data Subscription Governor**: Tune global depth tier, push speed (`Realtime`, `100ms`, `1000ms`), max streams per WS shard, and Bybit 10-topic batch size.
  6. **Strategy Factory & Canary Promotion**: Promote instances safely through `ShadowPaper -> CanaryLive ($250 cap) -> ProductionLive`.
  7. **Treasury & Macro Beta Hedger**: Sync 100% Perp Short coverage over Spot BTC/ETH/SOL inventory and execute Protected-NAV cross-chain transfers.
  8. **Backtest Lab & RiskOfficer Master Ceilings**: Run latency-decay replay backtests and manage hard risk ceilings.
  9. **RBAC Users & Config Version Rollback**: Inspect operator roles, audit logs, and 1-click rollback to any prior configuration version.

## 2. Production Security Environment Variables

| Variable | Default | Purpose |
|----------|---------|---------|
| `ARB_MASTER_KEY` | dev key | Passphrase used to derive the 256-bit `AES-256-GCM` encryption key for API secrets at rest. |
| `ARB_REQUIRE_LOGIN` | `false` | Set `true` in shared deployments to enforce username/password RBAC session tokens (`POST /api/auth/login`). |
| `ARB_ADMIN_PASSWORD` | `admin123` | Initial password for the `admin` (`SuperAdmin`) user. |
| `ARB_DATA_DIR` | `data` | Directory storing `arbitrage.db` (SQLite WAL) and `runtime_config.toml`. |
