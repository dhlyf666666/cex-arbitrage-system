# ArbitrageOS v1.0 — System & 12-Domain Quantitative Architecture

**English** | **[简体中文](../zh-CN/architecture.md)**

## 1. Architectural Philosophy: Commercial Product vs. Toy Demo

Most open-source CEX arbitrage repositories stop at a toy script that polls BBO prices and fires two market orders without accounting for **contract multipliers**, **Spot Fee-in-Base delta leakage**, **WebSocket stream quotas**, **frozen-wallet fake spreads**, or **in-flight withdrawal drawdown traps**.

**ArbitrageOS v1.0** is engineered around 12 decoupled Rust domain engines (`Tokio` + `rust_decimal` + `DashMap` + `rusqlite` SQLite WAL + `aes-gcm`) and a **Dual-Portal Web Architecture (`/desk` + `/admin`)**:

| Module | Source Path | Core Quantitative & Engineering Responsibility |
|--------|-------------|------------------------------------------------|
| **Security & RBAC** | `src/security/mod.rs` | `AES-256-GCM` authenticated secret encryption (`ARB_MASTER_KEY`), masked API key views, 4-role RBAC (`Viewer`, `QuantOperator`, `RiskOfficer`, `SuperAdmin`). |
| **Multi-Account Registry** | `src/accounts/mod.rs` | Named exchange sub-accounts, `Mainnet` / `ExchangeTestnet` / `LocalPaper`, `ClassicSplit` vs `UnifiedTradingAccount (UTA)`, negative Maker rebates, per-account token-bucket rate limiter (`15%` unwind reserve), and NTP server clock offset calibration. |
| **Instrument Catalog & Quantizer** | `src/catalog/mod.rs` | Live REST precision sync (OKX V5 & Binance Vision), `contract_multiplier` (`0.01 BTC/ct`), dynamic `1h/4h/8h` funding cycles, multi-chain fee/status router, Cross-Venue LCM Lot Quantizer, and **Spot Fee-in-Base Gross-Up**. |
| **Subscription Governor** | `src/subscription/mod.rs` | 4 configurable depth tiers (`Bbo`, `L2Top5`, `L2Top20`, `L2Incremental50`), push speed tiers, dynamic `SUBSCRIBE/UNSUBSCRIBE` topic diff pruning, Bybit `<=10` batch framing, and multi-connection WS sharding. |
| **Rules & Strategy Factory** | `src/rules/mod.rs` | Per-symbol × per-account × directional block rule matrix, 5 strategy archetypes (`SpatialTakerTaker`, `SpatialMakerTaker`, `DerivativesFundingLifecycle`, `AutoGraphTriangular`, `VipVolumeRebalanceAssist`), and 4-stage Canary lifecycle (`Backtest -> ShadowPaper -> CanaryLive -> ProductionLive`). |
| **OMS, Dust & Waterfall** | `src/oms/mod.rs` | Residual fractional dust ledger & `sweep_ready_dust`, plus institutional PnL Waterfall attribution (`+Gross Spread +Funding +Maker Rebates +Basis -Taker Fees -Slippage -Rollback Friction`). |
| **Treasury & Macro Hedger** | `src/treasury/mod.rs` | **Protected In-Flight NAV** (`wallet_equity + in_flight_usd` preventing false drawdown stops during withdrawals), **Macro Base-Inventory Beta Perp Hedger**, and Local vs. Exchange Ledger Reconciler. |
| **Backtest & Alpha Decay Lab** | `src/backtest/mod.rs` | Real-time 50ms & 150ms post-signal orderbook survival measurement + deterministic event-driven network RTT latency replay backtester. |
| **Risk & 5 Black-Swan Shields** | `src/risk/mod.rs` | `RiskOfficer` `MasterRiskCeiling` enforcement + 5 Active Shields (Frozen-Wallet/150bps Spread Cap, USDC/FDUSD Depeg Guard, Volatility Toxicity, Per-Venue Isolation, Perp `<15%` Liq Distance Auto-Deleverage). |
| **Persistence & Rollback** | `src/persistence/mod.rs` | Embedded SQLite WAL (`executions`, `hedged_positions`, `system_alerts`, `audit_logs`, `config_versions`) with **1-Click Historical Config Rollback**. |

---

## 2. Key Quantitative Formulas & Safeguards

### 2.1 Cross-Venue LCM Step Alignment & Spot Fee-in-Base Gross-Up
When buying Spot on an account without platform-token fee deduction (no BNB/OKB discount), the exchange deducts the Taker fee $f_{\text{buy}}$ directly from the purchased Base Asset. If Leg A buys $Q$ and Leg B shorts/sells $Q$, the trader is left with a naked net short delta of $-Q \cdot f_{\text{buy}}$ after every trade.

`quantize_dual_leg` computes:
1. Shared base step $S_{\text{common}} = \operatorname{LCM}(S_{\text{buy}} \cdot M_{\text{buy}},\; S_{\text{sell}} \cdot M_{\text{sell}})$
2. Matched hedged net quantity $Q_{\text{net}} = \lfloor \frac{\text{Notional}}{P_{\text{ask}} \cdot S_{\text{common}}} \rfloor \cdot S_{\text{common}}$
3. Grossed-up buy order quantity $Q_{\text{buy}} = \lceil \frac{Q_{\text{net}}}{(1 - f_{\text{buy}}) \cdot S_{\text{buy,eff}}} \rceil \cdot S_{\text{buy,eff}}$, recording any micro excess $(Q_{\text{buy}}(1 - f_{\text{buy}}) - Q_{\text{net}})$ into `OmsAccountingEngine` for periodic dust sweeping.

### 2.2 Protected NAV During Cross-Chain Rebalancing
$$\text{Protected NAV}_{\text{USD}} = \sum_{v \in \text{Venues}} \text{WalletEquity}_v + \sum_{t \in \text{InFlight}} Q_{t,\text{net}} \cdot P_{\text{mid}}(t.\text{asset})$$
Daily Drawdown validation references Protected NAV & realized trading drawdown rather than raw wallet equity drops, eliminating false emergency halts when \$25,000+ is in transit across Arbitrum or TRON.
