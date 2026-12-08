# CEX Arbitrage System (Rust)

High-performance, low-latency **Centralized Exchange (CEX) Arbitrage Engine** written in **Rust** (`Tokio` + native WebSockets + `rust_decimal` + `Axum`).

Built with a modular multi-strategy architecture supporting **Cross-Exchange Spatial Arbitrage**, **Spot-Perp Cash-and-Carry Funding Rate Arbitrage**, and **Intra-Exchange Triangular Arbitrage** across **Binance**, **OKX**, and **Bybit**, complete with **Paper Trading**, **Institutional Pre-Trade Risk Management**, **Single-Leg Failure Automatic Rollback**, a **Real-Time Web Monitoring Terminal**, and **Docker** deployment.

---

## Core Capabilities

- **Low-Latency Concurrent Market Plane (`src/market/`)**
  - Native async WebSocket connectors (`tokio-tungstenite` + `rustls`) for **Binance** (`@depth5@100ms`, `@markPrice@1s`), **OKX V5** (`books5`, `funding-rate` with contract face-value `ctVal` normalization), and **Bybit V5** (`orderbook.50` incremental BTreeMap book & `tickers`).
  - Lock-free concurrent `DashMap` L2 snapshot store + `tokio::sync::broadcast` event bus.
  - **Hybrid Auto-Fallback Microstructure Feed (`hybrid_auto`)**: Streams live exchange WebSockets where reachable and seamlessly complements geo-restricted/offline feeds using live-anchored synthetic L2 depth & funding dynamics.
- **Exact Financial Precision (`rust_decimal`)**
  - Every price, L2 VWAP depth sweep, taker fee deduction, funding yield, and balance ledger uses `Decimal` arithmetic—zero `f64` rounding drift.
- **Modular Multi-Strategy Engine (`src/strategy/`)**
  1. **Cross-Exchange Spatial Arbitrage**: Depth-aware L2 VWAP buy on Exchange A + concurrent L2 VWAP sell on Exchange B after deducting venue taker fees and slippage buffer.
  2. **Spot-Perp Funding Rate Arbitrage (Cash & Carry)**: Delta-neutral Spot Buy + Perpetual Swap Short capturing positive 8h funding yield + locked entry basis.
  3. **Intra-Exchange Triangular Arbitrage**: Evaluates both forward (`USDT -> A -> B -> USDT`) and reverse (`USDT -> B -> A -> USDT`) 3-leg cycles with sequential L2 VWAP quantity & fee propagation.
- **Strict Risk Engine & Single-Leg Failure Rollback (`src/risk/`, `src/execution/`)**
  - Pre-trade guards: Orderbook staleness threshold, max single-order notional, max aggregate derivative exposure, per-route cooldown, multi-venue asset/margin balance checks, and automatic **Circuit Breaker** after $N$ consecutive failures.
  - **Emergency Delta-Neutral Unwind**: When dispatching concurrent multi-leg orders (`tokio::join!`), if one leg fills and the counterparty leg rejects or times out, `ExecutionCoordinator` immediately dispatches an emergency opposite rollback order on the filled venue to eliminate naked directional exposure.
- **Paper Trading & Authenticated Live REST Adapters**
  - Safe out-of-the-box **Paper Mode** executing against live L2 orderbook depth with virtual multi-exchange wallets and deterministic fault-injection testing.
  - Production **Live REST Executor** implementing HMAC-SHA256 signing for Binance (`/api/v3/order`, `/fapi/v1/order`), OKX V5 (`/api/v5/trade/order`), and Bybit V5 (`/v5/order/create`).
- **Self-Contained Real-Time Web Terminal (`src/web/`, `web/`)**
  - Embedded into the single Rust binary (`include_str!`), streaming live state at 4–5 Hz over `/ws` with interactive strategy toggles, manual kill-switch / circuit-breaker reset, and a **Simulation Lab** to inject spatial spreads, funding spikes, triangular dislocations, or single-leg rollback drills on demand.

---

## System Architecture

```mermaid
flowchart LR
    subgraph Exchanges["CEX Market Feeds (WS)"]
        BN["Binance Spot / Perp"]
        OK["OKX V5 Public WS"]
        BY["Bybit V5 Public WS"]
        SIM["Microstructure Simulator"]
    end

    subgraph Core["Rust Tokio Engine"]
        MS["Lock-Free MarketStore (DashMap)"]
        SE["StrategyEngine (Spatial / Funding / Triangular)"]
        RE["RiskEngine & Circuit Breaker"]
        EC["ExecutionCoordinator (Atomic & Rollback)"]
        PF["AccountPortfolio"]
    end

    subgraph Exec["Execution Adapters"]
        PE["PaperExecutor (L2 VWAP Sim)"]
        LE["LiveRestExecutor (HMAC-SHA256)"]
    end

    subgraph UI["Axum Monitoring & Control"]
        WS["WebSocket Stream /ws"]
        API["REST Control & Sim API"]
        WEB["Real-Time Web Terminal"]
    end

    BN --> MS
    OK --> MS
    BY --> MS
    SIM --> MS
    MS --> SE
    SE --> RE
    RE --> EC
    EC --> PE
    EC --> LE
    PE --> PF
    LE --> PF
    MS --> WS
    PF --> WS
    WS --> WEB
    WEB --> API
    API --> RE
    API --> SE
    API --> SIM
```

### Single-Leg Failure Automatic Rollback Flow

```mermaid
sequenceDiagram
    participant SE as StrategyEngine
    participant RE as RiskEngine
    participant EC as ExecutionCoordinator
    participant ExA as Exchange A (Buy Leg)
    participant ExB as Exchange B (Sell Leg)

    SE->>RE: ArbitrageOpportunity (Buy ExA / Sell ExB)
    RE->>EC: Approved (Balances, Freshness, Limits OK)
    par Concurrent Dispatch (tokio::join!)
        EC->>ExA: Market/IOC Buy Qty Q
        EC->>ExB: Market/IOC Sell Qty Q
    end
    ExA-->>EC: FILLED (Qty Q @ Price P_A)
    ExB-->>EC: REJECTED / TIMEOUT
    Note over EC: Asymmetric Fill Detected -> Naked Delta Risk!
    EC->>ExA: EMERGENCY ROLLBACK: Market Sell Qty Q
    ExA-->>EC: ROLLBACK FILLED (Delta Neutralized)
    EC->>RE: Record Failure (Trip Circuit Breaker if >= Threshold)
```

---

## Strategy Mathematical Models

### 1. Cross-Exchange Spatial Arbitrage
For target quote size $Q_0$, walking L2 ask levels on $E_{\text{buy}}$ yields $P_{\text{buy,vwap}}$ and base quantity $q$, and walking L2 bid levels on $E_{\text{sell}}$ yields $P_{\text{sell,vwap}}$:

$$\text{Net Edge (bps)} = \frac{q \cdot P_{\text{sell,vwap}}(1 - f_{\text{sell}}) - q \cdot P_{\text{buy,vwap}}(1 + f_{\text{buy}}) - Q_0 \cdot s_{\text{buf}}}{q \cdot P_{\text{buy,vwap}}} \times 10^4$$

### 2. Spot-Perp Cash-and-Carry Funding Arbitrage
Given 8-hour funding rate $r_f$, Spot VWAP ask $P_{\text{spot}}$, and Perpetual VWAP bid $P_{\text{perp}}$:

$$\text{APR (\%)} = r_f \times 3 \times 365 \times 100, \qquad \text{Entry Basis (bps)} = \frac{P_{\text{perp}} - P_{\text{spot}}}{P_{\text{spot}}} \times 10^4$$

### 3. Intra-Exchange Triangular Arbitrage
For initial quote capital $Q_0$ and venue taker fee $f$:

$$q_1 = \frac{Q_0}{P_{\text{ask},1}}(1 - f), \quad q_2 = \frac{q_1}{P_{\text{ask},2}}(1 - f), \quad Q_{\text{final}} = q_2 \cdot P_{\text{bid},3}(1 - f)$$

$$\text{Net Profit} = Q_{\text{final}} - Q_0$$

---

## Quickstart

### Prerequisites
- **Rust 1.80+** (`cargo`, `rustc`) — or **Docker** (`docker compose`)

### 1. Run Locally (Safe Paper Trading + Hybrid Live/Sim Feed)

```bash
cargo run --release
```

Then open **`http://localhost:8080`** in your browser to view the real-time L2 spreads, funding rates, PnL curve, and interactive Simulation Lab controls.

CLI overrides:

```bash
# Pure deterministic offline simulation mode on port 9090
cargo run --release -- --mode paper --feed simulated --port 9090

# Custom configuration file
cargo run --release -- --config config/default.toml
```

### 2. Run Test Suite

```bash
cargo test --all-targets
```

### 3. Run with Docker Compose

```bash
cp .env.example .env
docker compose up --build -d
```

Check health:

```bash
curl http://localhost:8080/api/health
```

---

## REST & WebSocket API Reference

| Method | Endpoint | Description |
|--------|----------|-------------|
| `GET` | `/` | Real-time Web Monitoring & Control Terminal |
| `GET` | `/ws` | Live WebSocket stream pushing `DashboardStatePayload` |
| `GET` | `/api/health` | Health check & active mode metadata |
| `GET` | `/api/state` | Full JSON snapshot of stats, books, funding, wallets, PnL, and logs |
| `POST` | `/api/control/pause` | `{"paused": true \| false}` — pause or resume order dispatch |
| `POST` | `/api/control/strategy` | `{"strategy": "spatial" \| "funding_rate" \| "triangular", "enabled": true}` |
| `POST` | `/api/control/circuit-breaker` | `{"action": "trip" \| "reset", "reason": "..."}` |
| `POST` | `/api/sim/inject` | `{"scenario": "spatial" \| "funding" \| "triangular" \| "rollback"}` |

---

## Live Trading Safety Checklist

By default, `execution_mode = "paper"` guarantees **zero real orders** are ever transmitted. Before switching to `ARB_EXECUTION_MODE=live`:

1. Configure exchange API keys (`BINANCE_API_KEY`, `OKX_API_KEY`, `BYBIT_API_KEY`, etc.) in `.env` with **Spot/Futures Trade permission ONLY** (never enable withdrawal permissions) and **IP whitelisting**.
2. Pre-fund both sides of cross-exchange routes so concurrent dual-leg execution does not require slow on-chain cross-exchange transfers mid-trade.
3. Start with conservative risk caps in `config/default.toml` (`max_order_notional_usd = "100"`, `max_consecutive_failures = 2`).

---

## License

Released under the [MIT License](./LICENSE).
