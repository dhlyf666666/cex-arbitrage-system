# Admin Console & Operations Guide

**English** | **[简体中文](../zh-CN/admin-guide.md)**

---

## 1. Accessing the Web Platform

Once the Rust backend is running, open the Web Platform in your browser. The top bar provides:
- **Language Switcher (`EN / 中文`)**: Toggles the entire interface between English and Simplified Chinese instantly.
- **Pause / Resume Engine**: Temporarily suspends order dispatch while keeping market feeds and signal scanning active.
- **Engage Kill-Switch / Reset Circuit Breaker**: Immediately halts all trading at the Risk Engine layer or clears an auto-tripped circuit breaker.
- **Config Version Badge (`CFG v1`, `CFG v2`, ...)**: Increments atomically whenever any backend parameter is modified.

---

## 2. Using the 5 Functional Modules

### Tab 1: Live Trading Terminal
- Monitor Net Realized PnL, Filled Arbitrages, Single-Leg Rollbacks, Microsecond Dispatch Latency, and L2 Market Updates.
- Verify feed authenticity in the **Cross-Exchange Spot L2 Matrix**: `LIVE` indicates direct native exchange WebSocket data; `SIM` indicates synthetic fallback data.
- Use the **Simulation Lab** toolbar to inject controlled dislocations or test the **Single-Leg Failure Rollback** mechanism in Paper mode.

### Tab 2: Strategy Config Admin
- Adjust `min_net_spread_bps`, `target_notional_usd`, `slippage_buffer_bps`, and monitored trading pairs for **Spatial Arbitrage**.
- Adjust `min_funding_rate_bps`, `min_annualized_yield_pct`, and `max_adverse_basis_bps` for **Spot-Perp Funding Arbitrage**.
- Manage **Triangular Arbitrage** parameters and dynamically add or remove custom `USDT -> Asset A -> Asset B -> USDT` cycles.
- Click **Save & Hot-Apply Strategy Config**: changes take effect on the very next tick and persist to `data/runtime_config.toml`.

### Tab 3: Venues, Feeds & API Keys
- **Execution Mode**: Switch between `paper` (zero financial risk) and `live` (authenticated REST orders). *Safety Guard*: the backend refuses to enter `live` mode unless at least one exchange has valid API credentials configured.
- **Feed Mode**: Hot-switch between `hybrid_auto`, `live` (100% real exchange WS, 0% mock), and `simulated`.
- **Per-Exchange Settings**: Toggle Binance/OKX/Bybit and edit Maker/Taker fee schedules (in bps) and WS/REST URLs.
- **API Credentials Vault**: Submit exchange API Keys, Secrets, and OKX Passphrase into the backend memory vault. Raw secrets are never returned by any GET endpoint—only masked status tags (e.g., `READY (ak_****789)`) are displayed.

### Tab 4: Risk Rules & Portfolio Admin
- Hot-update `max_order_notional_usd`, `max_total_exposure_usd`, `max_book_staleness_ms`, `max_consecutive_failures`, `cooldown_ms_per_route`, and `simulated_leg_failure_rate`.
- Adjust individual paper wallet balances per venue/asset, reset all paper wallets & perp hedges, clear telemetry history, or download the CSV execution ledger.

### Tab 5: Config Persistence & Audit Trail
- **Admin Token Authentication**: If the backend was started with `ARB_ADMIN_TOKEN=...`, paste the token into the Admin Auth box to authorize all `/api/admin/*` mutations.
- **TOML Snapshot Editor**: Inspect or bulk-import a full `runtime_config.toml` configuration, or restore factory defaults (`config/default.toml`) with one click.
- **Audit Trail**: Review every configuration mutation with timestamp, config version, category, and change summary.
