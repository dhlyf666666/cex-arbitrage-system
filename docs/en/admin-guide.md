# ArbitrageOS v4.0 — Admin Console, Observation Desk & 6-Strategy Production Playbook

**English** | **[简体中文](../zh-CN/admin-guide.md)**

## 1. Physically Separated Portals: Admin Console (`:3000`) vs. Read-Only Observation Desk (`:3001`)

ArbitrageOS v4.0 separates operational mutation privileges from read-only monitoring across independent repositories and network zones:

### Portal A — Enterprise Admin Console (`cex-arbitrage-admin-web :3000` -> `arb-admin-api :8080`)

| Category | Sub-Menu | Purpose |
| :--- | :--- | :--- |
| **Quick Start** | **Setup Guide** | 3-step onboarding checklist (`Accounts -> Trading Pairs -> Strategies`) + 1-click preset templates. |
| **Exchanges & Market Data** | **Exchange Accounts** | Modal editor for Binance/OKX/Bybit/AstralX (OpenAPI V10) subaccounts, Paper/Testnet/Mainnet mode, UTA margin mode, fee schedules, BNB/OKB discount toggle, and live RTT/clock diagnostics. |
| | **Market Depth Settings** | Visual cards to pick `1-Level BBO`, `5-Level L2`, `20-Level L2`, or `50-Level Incremental`, with auto shard pooling and dynamic leased-symbol subscription pruning. |
| | **Coin Precision & Wallets** | 1-click live sync of exchange `TickSize`/`LotSize`, contract multipliers, and deposit/withdraw maintenance switches. |
| **Arbitrage Rules & Strategies** | **Trading Pairs Rules** | Toggle switches to enable/disable pairs + modal editor with **account checkboxes**, depth selector, and live `bps -> % -> USD profit per \$1,000` helper. |
| | **Strategy Management** | Promote strategies across `ShadowPaper (zero real orders) -> CanaryLive (\$250 cap) -> ProductionLive`, with built-in **6-Strategy Production Deployment Guide modals**. |
| | **Strategy Backtest** | Test strategy win rate and net profit under custom server latency (ms) and fee schedules. |
| **Cluster & Fleet Scheduling** | **Worker Fleet Scheduler** | Monitor regional `arb-worker` heartbeats, measured exchange RTTs, latency-affinity placement, manual node pinning, graceful drain, and split-brain failover drills. |
| | **Intra-Node Shards & Sandboxes** | Inspect and resize consistent-hash shard count, monitor `catch_unwind` sandbox health, and run 500-pair burst stress benchmarks. |
| **Funds & Hedging** | **Cross-Exchange Transfers** | Optimal low-fee chain routing with **Protected In-Flight NAV** (prevents false daily stop-loss trips while withdrawals are confirming). |
| | **Spot Inventory Hedge** | 1-click 1x perpetual short overlay protecting Spot BTC/ETH/SOL working inventory against market downturns. |
| **Risk & Notifications** | **Risk Limits** | Operational order/exposure/daily stop-loss limits + RiskOfficer hard ceilings and single-exchange fault isolation (hot-synced to all workers within `1.5s`). |
| | **Webhook Notifications** | Configure Feishu/Lark, Telegram, and Slack alert bots with 1-click test push. |
| **System & Permissions** | **Roles & Accounts** | Salted 10,000-round `PBKDF2-HMAC-SHA256` 4-role account directory (`SuperAdmin`, `RiskOfficer`, `Trader`, `Viewer`), active session eviction, and instant dual-portal revocation. |
| | **Config Backup & Audit Logs** | Automatic versioned TOML snapshots with **1-Click Restore** and immutable SQLite operator audit trail. |

### Portal B — Read-Only Observation Desk (`cex-arbitrage-desk-web :3001` -> `arb-desk-api :8081`)
Built for trading-floor wallboards, risk auditors, and LP observers in DMZ networks with **zero admin code, zero vault endpoints, and zero mutation buttons**: Live PnL Overview, Arbitrage Signal Feed, Multi-Venue Orderbooks & Funding APR Ranking, WS Bandwidth Load, Hedged Position Liquidation Distance & ADL Monitor, Execution Blotter & CSV Export, PnL Waterfall & 50ms Alpha Decay, Black-Swan Defense Shields, Distributed Worker Fleet Topology, and Multi-Core Shard Telemetry.

---

## 2. Production Playbook for All 6 Arbitrage Models (Prerequisites · Latency · Min Capital · Defaults)

### Quick Comparison Matrix

| Strategy Model | Prerequisites (Accounts / Fees / Inventory) | Target RTT & High-Latency Impact | Order Floor / Recommended Capital | Built-in System Defaults |
| :--- | :--- | :--- | :--- | :--- |
| **1. Cross-CEX Spot Spatial (IOC)**<br/>`spatial_taker_taker` | Spot trading APIs on ≥2 venues (no withdraw perm); **50% USDT + 50% Coin on BOTH venues**; **must enable BNB/OKB discount or VIP1+** (pays 2 Taker fees) | Primary **≤ 5 ms** (Tokyo node)<br/>At `>30 ms`, Leg 2 misses frequently, triggering single-leg auto-rollbacks that erode fees; **never run live over home broadband** | Order **≥ \$50**<br/>Total **≥ \$2,000**<br/>Optimal \$10k ~ \$100k | `BTC/ETH/SOL` · Depth `BBO` · Min Net Edge `4.2 bps` · Size `\$1,500` · Slippage Buffer `1.0 bps` · `ProductionLive` |
| **2. Cross-CEX Maker-Taker**<br/>`spatial_maker_taker` | Passive Maker leg on low-fee/rebate venue (Bybit/OKX), Taker hedge leg on price-discovery venue (Binance); Spot needs USDT+Coin, Perp Basis needs USDT only | Maker venue **≤ 3~8 ms** (SG / HK node)<br/>At `>30 ms`, slow cancels suffer **adverse selection** when toxic sweeps fill stale quotes during BTC jumps | Order **≥ \$50**<br/>Total **≥ \$1,500**<br/>Optimal \$5k ~ \$50k | `ARB/SOL` · Depth `L2Top20` · Min Net Edge `2.5 bps` · Size `\$800` · Quote Timeout `2,200 ms` · Default `ShadowPaper` |
| **3. Delta-Neutral Funding Carry**<br/>`derivatives_funding_lifecycle` | **Pure USDT on a SINGLE exchange!** Strongly recommend OKX / Bybit **Unified Trading Account (UTA)** so Spot backs Perp short margin at 85%~98% weight | **≤ 100~150 ms is sufficient**<br/>8-hour funding cycle is nearly insensitive to millisecond lag; runs reliably on standard cloud VMs | Order **≥ \$100** (\$50 Spot + \$50 Short)<br/>Total **≥ \$1,000**<br/>Scales to \$10k ~ \$500k+ | `ETH/SOL` · Depth `L2Top5` · Entry `≥ 2.5 bps/8h (≥25% APR)` · Auto-Exit `<5% APR` · Max Breakeven `2.5d` · Tranche `\$2,000` (TWAP `\$1,000`) |
| **4. Single-Venue Triangular**<br/>`auto_graph_triangular` | **Pure USDT on Binance** (deepest `ETH/BTC`, `SOL/BTC` cross books); pays 3 fees per cycle — **must enable 25% BNB discount + keep \$20~\$50 BNB buffer** | **Strictly ≤ 2~5 ms** (Tokyo AWS `ap-northeast-1`)<br/>At `>15 ms`, thin Leg-2 cross books vanish mid-cycle, forcing scratch exits back to USDT | Order **≥ \$80 ~ \$100**<br/>Total **≥ \$800**<br/>**Cap order ≤ \$2,000** (avoid self-slippage) | Auto-discovers `USDT-BTC-ETH/SOL` cycles · Depth `L2Top5` · Net Profit `≥ 3.5 bps` (post 3 fees) · Size `\$1,200` |
| **5. Zero-Fee Rebalance & VIP Assist**<br/>`vip_volume_rebalance_assist` | Enable temporarily when spatial trading depletes coin on one side (skew `>65%`) or when pushing 30-day volume toward next VIP tier | **≤ 15~25 ms**<br/>At `>50 ms`, break-even clips may slip 1~2 bps on Leg 2 (costing pennies, still cheaper than L1 gas) | Order **≥ \$100**<br/>Recommended for **≥ \$3,000** cross-venue capital | Default **Paused** · Min Net Edge `0.2 ~ 0.5 bps` (strict zero-loss floor) · Clip `\$500 ~ \$1,500` · Depth `L2Top5` |
| **6. Anchor-Target Wick Sniper**<br/>`dislocation_wick_sniper` | **3-Venue Triangle**: ① Binance + OKX dual anchors live (`≤25 bps` divergence); ② Target thin venue funded with USDT & **wallets OPEN**; ③ Binance Perp funded with USDT margin | Target venue **≤ 5~15 ms**, Binance Perp **≤ 25 ms**<br/>Flash wicks last `100~800 ms`; above `50 ms`, IOC buys arrive late and cancel harmlessly | Order **≥ \$50**<br/>Total **≥ \$2,000** (\$1k target + \$1k Binance Perp)<br/>Best clip `\$500 ~ \$1,500` | `SOL/ETH/ARB` · Mandatory Depth `L2Top20` · Trigger Band `160 ~ 1,200 bps (1.6%~12%)` (`>12%` exploit veto) · Size `\$800` · **1x Perp Lock = ON** |

---

### Practical Rollout Recommendations

1. **Best Starting Point Without Colocated Low-Latency Servers (`\$1,000 ~ \$20,000` Capital)**:
   * Start with **Model #3 (Delta-Neutral Funding Carry)** using pure `USDT` in an OKX or Bybit Unified Trading Account (UTA) at `1x ~ 2x` effective Perp leverage. Even at `80~120 ms` RTT, it captures 8-hour funding payouts cleanly with minimal fee churn.
2. **Best High-Frequency Combo on Regional Cloud Nodes (`< 10 ms` RTT in Tokyo / HK / Singapore)**:
   * Combine **Model #2 (Cross-CEX Maker-Taker)** for steady daily spread capture (cutting Taker fee overhead in half) with **Model #6 (Dislocation Wick Sniper)** lying in wait to capture `2% ~ 5%+` delta-locked returns whenever liquidation cascades hit thinner orderbooks.
   * Unlock **Model #1 (Taker-Taker IOC)** and **Model #4 (Tokyo Binance Triangular)** once BNB/OKB discounts or VIP fee tiers bring your Taker fee below `≤ 7.5 bps`.
3. **Mandatory 3-Stage Promotion Discipline**:
   * Always validate new pairs/thresholds in **`ShadowPaper`** (confirming `50ms Alpha Survival ≥ 85%` on the Observation Desk) -> promote to **`CanaryLive` (\$250 hard notional cap)** to verify live fee tiers and rollback behavior -> promote to **`ProductionLive`**.

---

## 3. Production Environment Variables

| Variable | Default | Target Services | Description |
|----------|---------|-----------------|-------------|
| `ARB_CLUSTER_SECRET` | Local dev fallback token | `arb-admin-api` / `arb-worker` / `arb-desk-api` | **Mandatory in Prod**: Shared internal cluster secret (`X-Cluster-Node-Token` constant-time verified). |
| `ARB_MASTER_KEY` | Local dev fallback key | `arb-admin-api` | **Mandatory in Prod**: Master secret for `AES-256-GCM` encryption of exchange API secrets & passphrases. |
| `ARB_ADMIN_PASSWORD` | `admin123` | `arb-admin-api` | Initial bootstrap password for `admin` (`SuperAdmin`), hashed via 10,000-round salted `PBKDF2`. |
| `ARB_AUDITOR_PASSWORD` | `auditor123` | `arb-admin-api` | Initial bootstrap password for `auditor` (`Viewer` — granted Desk access on `:8081`, rejected `403` on Admin `:8080`). |
| `ARB_DATA_DIR` | `data` | `arb-admin-api` | Persistent directory for SQLite `arbitrage.db` (WAL mode). |
