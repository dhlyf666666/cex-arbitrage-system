# ArbitrageOS v1.0 — Enterprise Admin Backend & Observation Desk Guide

**English** | **[简体中文](../zh-CN/admin-guide.md)**

## 1. Dual-Portal Layout: Classic Enterprise Admin (`/admin`) vs. Live Observation Desk (`/desk`)

ArbitrageOS v1.0 uses two distinct visual and navigational designs tailored to each role:

### Portal B — System Admin Backend (`/admin` · Classic Light Back-Office & 2-Level Menu)

| Category | Sub-Menu | Purpose |
| :--- | :--- | :--- |
| **Quick Start** | **Setup Guide** | 3-step onboarding checklist (`Accounts -> Trading Pairs -> Strategies`) + 1-click preset templates. |
| **Exchanges & Market Data** | **Exchange Accounts** | Modal editor for Binance/OKX/Bybit accounts, Paper/Testnet/Mainnet mode, UTA margin mode, fee rates, BNB/OKB discount toggle, and RTT/clock diagnostics. |
| | **Market Depth Settings** | Visual cards to pick `1-Level BBO`, `5-Level L2`, `20-Level L2`, or `50-Level Incremental`, with auto connection sharding and idle pair unsubscription. |
| | **Coin Precision & Wallets** | 1-click live sync of exchange `TickSize`/`LotSize`, contract multipliers, and deposit/withdraw maintenance switches. |
| **Arbitrage Rules & Strategies** | **Trading Pairs Rules** | Toggle switches to enable/disable pairs + modal editor with **visual account checkboxes**, depth selector, and live `bps -> % -> USD profit per $1,000` helper. |
| | **Strategy Management** | Manage running strategies and promote across `Shadow Trial (no real orders) -> Small Canary ($250 cap) -> Full Production`. |
| | **Strategy Backtest** | Test strategy win rate and net profit under custom server latency (ms) and fee schedules. |
| **Funds & Hedging** | **Cross-Exchange Transfers** | Optimal low-fee blockchain routing with **Protected In-Flight NAV** (prevents false daily stop-loss trips while withdrawals are confirming). |
| | **Spot Inventory Hedge** | 1-click 1x perpetual short overlay protecting Spot BTC/ETH/SOL working inventory against market downturns. |
| **Risk & Notifications** | **Risk Limits** | Operational order/exposure/daily stop-loss limits + RiskOfficer hard safety ceilings and single-exchange fault isolation. |
| | **Webhook Notifications** | Configure Feishu/Lark, Telegram, and Slack alert bots with 1-click test push. |
| **System & Permissions** | **Roles & Accounts** | Visual 4-role permission matrix (`SuperAdmin`, `RiskOfficer`, `QuantOperator`, `Viewer`) and account list. |
| | **Config Backup & Audit Logs** | Automatic versioned snapshots with **1-Click Restore** and full operator audit trail. |

### Portal A — Live Observation Desk (`/desk` · Dark Quantitative Monitor, 6 Views)
1. **Live Overview**: Protected NAV, Net Profit SVG curve, 50ms signal survival %, simulation test buttons.
2. **Orderbooks & WS Status**: Real-time bid/ask spreads, funding rates, and active WebSocket connection shards.
3. **Hedged Positions**: Distance to liquidation (`<15%` auto-deleverage), 1–5 ADL risk lights, accrued funding interest.
4. **Trade History & Dust**: Execution audit table, CSV export, and 1-click fractional dust converter (`>= $5` to USDT).
5. **PnL Breakdown & Decay**: Gross income vs. fees/slippage/rollback costs and 50ms/150ms post-signal survival stats.
6. **Safety Shields & Alerts**: Frozen-wallet fake-spread shield, stablecoin peg monitor, and alert history.
