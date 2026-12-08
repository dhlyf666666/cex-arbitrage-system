# System Architecture & Quantitative Design

**English** | **[简体中文](../zh-CN/architecture.md)**

---

## 1. Layered Frontend & Backend Separation

The platform separates real-time high-frequency trading execution from operator governance through four distinct planes:

1. **Market Data Plane (`src/market/`)**
   - Native async WebSocket tasks (`tokio-tungstenite` over `rustls`) connecting directly to **Binance** (`@depth5@100ms`, `@markPrice@1s`), **OKX V5** (`books5`, `funding-rate` with `ctVal` contract face-value conversion), and **Bybit V5** (`orderbook.50` delta `BTreeMap` + `tickers`).
   - Lock-free concurrent `DashMap` snapshots + `tokio::sync::broadcast` microsecond event bus (`MarketStore`).
2. **Quantitative Strategy & Risk Plane (`src/strategy/`, `src/risk/`)**
   - Zero-float `rust_decimal::Decimal` arithmetic across all L2 VWAP orderbook sweeps, taker fee deductions, funding APR calculations, and balance validations.
   - Multi-strategy scanner evaluating **Spatial**, **Spot-Perp Funding**, and **Triangular** opportunities on coalesced market ticks.
   - Pre-trade `RiskEngine` enforcing circuit breakers, L2 snapshot freshness (`max_book_staleness_ms`), per-route cooldowns, max notional/exposure caps, and multi-venue wallet sufficiency.
3. **Atomic Execution & Rollback Plane (`src/execution/`)**
   - `DynamicModeExecutor` seamlessly delegates to `PaperExecutor` (realistic L2 VWAP depth fills against live market books) or `LiveRestExecutor` (HMAC-SHA256 authenticated REST orders on Binance, OKX, Bybit).
   - `ExecutionCoordinator` dispatches 2-leg trades concurrently via `tokio::join!` and 3-leg triangular cycles sequentially with post-fee quantity propagation.
   - **Automatic Single-Leg Failure Rollback**: If an asymmetric fill occurs (Leg A fills while Leg B rejects or times out), an emergency opposite unwind order is immediately dispatched on Venue A to neutralize directional delta.
4. **Admin Control, Hot-Reload & Persistence Plane (`src/persistence/`, `src/web/`)**
   - `ConfigManager` holds an atomic versioned `RwLock<SystemConfig>` persisted automatically to `data/runtime_config.toml`.
   - `CredentialVault` stores API secrets in memory and only exposes masked identifiers (`ak_****789`) to the frontend.
   - `AuditStore` writes append-only records to `data/audit_log.jsonl` and `data/executions.jsonl`.

---

## 2. Quantitative Mathematical Models

### 2.1 Cross-Exchange Spatial Arbitrage
For target quote notional $Q_0$, walking L2 ask levels on $E_{\text{buy}}$ yields $P_{\text{buy,vwap}}$ and base quantity $q$, and walking L2 bid levels on $E_{\text{sell}}$ yields $P_{\text{sell,vwap}}$:

$$\text{Net Edge (bps)} = \frac{q \cdot P_{\text{sell,vwap}}(1 - f_{\text{sell}}) - q \cdot P_{\text{buy,vwap}}(1 + f_{\text{buy}}) - Q_0 \cdot s_{\text{buf}}}{q \cdot P_{\text{buy,vwap}}} \times 10^4$$

### 2.2 Spot-Perp Cash-and-Carry Funding Arbitrage
Given 8-hour funding rate $r_f$, Spot VWAP ask $P_{\text{spot}}$, and Perpetual VWAP bid $P_{\text{perp}}$:

$$\text{APR (\%)} = r_f \times 3 \times 365 \times 100, \qquad \text{Entry Basis (bps)} = \frac{P_{\text{perp}} - P_{\text{spot}}}{P_{\text{spot}}} \times 10^4$$

$$\text{Expected 24h Net Edge (bps)} = 3 r_f \times 10^4 + \text{Entry Basis (bps)} - (f_{\text{spot}} + f_{\text{perp}}) \times 10^4$$

### 2.3 Intra-Exchange Triangular Arbitrage
For initial quote capital $Q_0$ and venue spot taker fee $f$:

$$q_1 = \frac{Q_0}{P_{\text{ask},1}}(1 - f), \quad q_2 = \frac{q_1}{P_{\text{ask},2}}(1 - f), \quad Q_{\text{final}} = q_2 \cdot P_{\text{bid},3}(1 - f)$$

Both forward (`USDT -> A -> B -> USDT`) and reverse (`USDT -> B -> A -> USDT`) cycles are evaluated simultaneously.

---

## 3. Single-Leg Failure Rollback Sequence

```mermaid
sequenceDiagram
    participant SE as StrategyEngine
    participant RE as RiskEngine
    participant EC as ExecutionCoordinator
    participant ExA as Venue A (Buy Leg)
    participant ExB as Venue B (Sell Leg)

    SE->>RE: ArbitrageOpportunity
    RE->>EC: Pre-Trade Approved
    par Concurrent Dispatch (tokio::join!)
        EC->>ExA: Market Buy Qty Q
        EC->>ExB: Market Sell Qty Q
    end
    ExA-->>EC: FILLED (Qty Q)
    ExB-->>EC: REJECTED / TIMEOUT
    EC->>ExA: EMERGENCY ROLLBACK: Market Sell Qty Q
    ExA-->>EC: UNWIND FILLED (Delta Neutralized)
    EC->>RE: Increment Failure Counter (Auto-Trip Circuit Breaker at Limit)
```
