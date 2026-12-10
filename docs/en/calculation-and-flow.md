# ArbitrageOS v4.0 — End-to-End Execution Flow & Quant Calculation Guide (Plain-English Edition)

**English** | **[简体中文](../zh-CN/calculation-and-flow.md)**

This guide explains every step of **ArbitrageOS** — from the microsecond an exchange WebSocket price tick arrives, to real-depth VWAP pricing, fee & lot-step arithmetic across all 6 arbitrage models, emergency single-leg rollback, and cross-exchange in-flight NAV protection — using plain language and concrete hand-calculated dollar examples.

---

## 1. The Core Unit Used Everywhere: What Is `bps` (Basis Points)?

Arbitrage captures razor-thin edges where writing `0.00075` everywhere is error-prone. Every spread, fee, and threshold in ArbitrageOS uses **`bps` (1/10,000th, or 0.01%)**:

| `bps` Value | Percentage | Decimal | Dollar Value on a **$1,000** Trade | Typical Meaning |
| :--- | :--- | :--- | :--- | :--- |
| **`1 bps`** | `0.01%` | `0.0001` | **$0.10** | Tiny price slippage |
| **`5 bps`** | `0.05%` | `0.0005` | **$0.50** | Typical minimum net profit floor on majors |
| **`7.5 bps`** | `0.075%` | `0.00075` | **$0.75** | Binance Spot taker fee with 25% BNB discount |
| **`10 bps`** | `0.10%` | `0.0010` | **$1.00** | Default retail Spot taker fee (0.1%) |
| **`100 bps`** | `1.00%` | `0.0100` | **$10.00** | 1% price spread |
| **`150 bps`** | `1.50%` | `0.0150` | **$15.00** | Spatial fake-spread trap safety ceiling |

> **Quick Mental Math**: Think of `X bps` as **"$X per $10,000 traded"** (or **$0.10 × X per $1,000 traded**).

---

## 2. The 8-Step End-to-End Trade Lifecycle

Every market update passes through an 8-stage pipeline in sub-millisecond memory inside `arb-worker` (or standalone engine):

```mermaid
flowchart TD
    S1["Step 1: Ingest & Conflate Live Market Ticks\nNative WebSocket feeds from Binance / OKX / Bybit / AstralX\nConsistent-hashed by base coin to a dedicated CPU shard; stale ticks dropped"]
    S2["Step 2: Sweep Orderbook for True VWAP Fill Price\nWalks Ask/Bid levels for your exact USD size instead of trusting Top-of-Book"]
    S3["Step 3: 6-Archetype Net Profit Calculation\nNet Profit = Gross Spread - Both Leg Fees - Slippage Buffer ± Inventory Skew Bias"]
    S4["Step 4: Two-Layer Governance Gate\nLayer 1 [Trading Pair Rules] Guardrail -> Layer 2 [Strategy Instances] Match\nOverlapping limits enforce the stricter intersection"]
    S5["Step 5: Cross-Venue LCM Lot Alignment & Fee Gross-Up\nAligns contract/step multiples + grosses up Spot buys when fee is deducted in coin"]
    S6["Step 6: 7-Gate Risk Engine Final Veto\nBook freshness / Base+Quote wallet health / Stablecoin depeg / Balances / Drawdown caps"]
    S7["Step 7: Concurrent Execution & Instant Single-Leg Rollback\ntokio::join! fires legs simultaneously; if 1 leg fails, instantly unwinds the filled leg"]
    S8["Step 8: PnL Waterfall Attribution & Async Cloud SQL Flush\nTracks Gross/Fees/Slippage/Dust and batches writes to Cloud PostgreSQL or MySQL (0ms hot-path cost)"]

    S1 --> S2 --> S3 --> S4 --> S5 --> S6 --> S7 --> S8
```

---

## 3. Steps 1–2: True VWAP Orderbook Sweep (Avoiding the "Best-Price Illusion")

Source: `crates/arb-types/src/market.rs` (`vwap_buy_by_quote` / `vwap_sell_base`)

### Why Top-of-Book Alone Loses Money
Naive bots see `Ask 1 = $3,000` on Venue A and `Bid 1 = $3,005` on Venue B and fire a $1,000 order — without realizing `Ask 1` only had $50 of liquidity, pushing their real fill price up to `$3,008` at `Ask 3`.

### Hand-Calculated Example (Buying $1,000 of `ETH/USDT` on Binance)
Suppose Binance's Ask book currently holds:
- **Ask Level 1**: `$3,000.00` × `0.10 ETH` (worth `$300.00`)
- **Ask Level 2**: `$3,001.50` × `0.50 ETH` (worth `$1,500.75`)

ArbitrageOS walks the book with `$1,000.00`:
1. Consumes all of Ask 1: spends `$300.00` for `0.100000 ETH` (`$700.00` remaining).
2. Spends the remaining `$700.00` at Ask 2: `700 / 3001.50 = 0.233217 ETH`.
3. Total acquired: `0.333217 ETH`.
4. **True VWAP Buy Price** = `$1,000 / 0.333217 = $3,001.05` (`$1.05` higher than the headline Ask 1!).
5. **Depth Coverage Safety Ratio (`min_depth_coverage_ratio`)**: The orderbook must also hold at least **1.5×** your target order size (e.g., ≥ `$1,500` visible liquidity for a `$1,000` trade) before the strategy even considers entering.

---

## 4. Step 3: Exact Profit Math Across All 6 Arbitrage Models

### Model 1: Cross-Exchange Concurrent Taker-Taker (`SpatialTakerTaker`, `src/strategy/spatial.rs`)
Pre-positions funds on two exchanges and simultaneously buys the cheaper venue and sells the richer venue.
- **Formula**: `Net Profit = Sell Proceeds - Buy Cost - Buy Taker Fee - Sell Taker Fee - Slippage Reserve`
- **Worked $1,000 `ETH/USDT` Example**:
  1. Buy on Binance: spend `$1,000.00` at `$3,000.00` VWAP -> `0.333333 ETH`.
  2. Sell on OKX: sell `0.333333 ETH` at `$3,006.90` VWAP -> `$1,002.30`.
  3. Gross Profit: `$1,002.30 - $1,000.00 = $2.30` (**`23.0 bps`**).
  4. Minus Binance Taker Fee (`7.5 bps`): `$0.75`.
  5. Minus OKX Taker Fee (`8.0 bps`): `$0.80`.
  6. Minus Slippage Buffer (`1.5 bps`): `$0.15`.
  7. **Net Profit**: `$2.30 - $0.75 - $0.80 - $0.15 = +$0.60` (**`+6.0 bps`**). Exceeds `5.0 bps` threshold -> **Execute!**

### Model 2: Lead-Lag Passive Maker + Instant Taker Hedge (`SpatialMakerTaker`)
Rests a `Post-Only` limit order on the slower exchange first (paying low maker fee or earning negative-fee maker rebates), and instantly fires an IOC hedge on the liquid anchor venue upon fill. Cuts total two-leg fee drag roughly in half, while auto-canceling within milliseconds if the anchor price moves away.

### Model 3: Delta-Neutral Perpetual Funding Carry (`DerivativesFundingLifecycle`, `src/strategy/funding.rs`)
Buys `$1,000` Spot and shorts `$1,000` `1x` Perpetual Futures on the same coin. Price moves cancel out (`+$100` Spot gain offsets `-$100` Perp loss), harvesting recurring 8h/4h funding payments paid by longs to shorts.
1. **Annualized Yield (APR)**: At `3.0 bps` (`0.03%`) per 8h cycle × 3 cycles/day = `9.0 bps/day` -> **`32.85% APR`**.
2. **Basis & Break-Even Filter**: Entry fees (`7.5 bps` Spot + `4.0 bps` Perp = `11.5 bps`) ÷ `9.0 bps/day` ≈ `1.28 days` to break even. Skips entry if break-even exceeds `max_breakeven_days` or Perp trades at an excessive discount (`basis_bps < -max_adverse_basis_bps`).
3. **Auto-Deleverage Guard**: If a sudden rally shrinks the Perp short's `distance_to_liq_pct` below **`15%`**, the position guardian automatically unwinds an equal slice of both Spot and Perp to restore margin safety.

### Model 4: Intra-Exchange 3-Leg Triangular Cycle (`AutoGraphTriangular`, `src/strategy/triangular.rs`)
Rotates `USDT -> ETH -> BTC -> USDT` inside a single exchange (deducting **3 consecutive trading fees**).
- **Worked $1,000 Example on Binance (`0.075%` fee per leg)**:
  1. Buy `ETH/USDT` @ `$3,000` -> `0.333083 ETH` after fee 1;
  2. Sell `ETH/BTC` @ `0.032000` -> `0.01065067 BTC` after fee 2;
  3. Sell `BTC/USDT` @ `$94,200` -> **`1,002.54 USDT`** after fee 3 -> **`+$2.54 (+25.4 bps)` net profit** after `22.5 bps` of triple fees.

### Model 5: VIP Volume Farming & Zero-Fee Inventory Migration (`VipVolumeRebalanceAssist`)
Executes near-break-even routes (e.g., down to `-0.2 bps`, or `$0.02` per `$1,000`) to unlock higher exchange VIP tiers or shift inventory across venues without chain fees, strictly capped by `daily_fee_budget_usd`.

### Model 6: Dual-Anchor Price Dislocation & Flash-Wick Sniper (`DislocationWickSniper`, `src/strategy/dislocation.rs`)
Safely captures `1.6%–12%` liquidity-vacuum flash wicks on thinner exchanges while avoiding exchange hacks or frozen-wallet traps via **4 Iron Safeguards**:
1. **Dual-Anchor Consensus (`anchor_div_bps ≤ 25 bps`)**: Both major reference venues (e.g., Binance `$100.05` and OKX `$99.95`) must agree within `0.25%`, proving the broader market is calm rather than crashing.
2. **Bounded Dislocation Band (`160..1200 bps`)**: Rejects catastrophic `> 12%` drops caused by token mint exploits or venue insolvency.
3. **Mandatory Dual-Coin Open-Wallet Check**: Both `Base` and `Quote` coin deposits & withdrawals on the target exchange must be open.
4. **Instant `1x` Anchor Perp Delta-Lock**: Simultaneously buys the dislocated Spot wick (`$96.80`) and opens an equal `1x` Perp short (`$100.00`) on Binance to lock in the `~3.1%` net spread immediately with zero market-direction exposure.

---

## 5. Steps 4–6: Two-Layer Rule Intersection, LCM Lot Alignment & Spot Fee Gross-Up

1. **Two-Layer Rule Intersection (`src/rules/mod.rs` & `src/engine.rs`)**
   - Allowed Accounts = `[Layer-1 Pair Rule Accounts] ∩ [Layer-2 Strategy Bound Accounts]`;
   - Order Size = `min(Pair Max USD Cap, Strategy Order USD, Risk Max Order USD)` (plus `$250` cap in `CanaryLive`);
   - Net Spread Floor = `max(Pair Min Spread, Strategy Min Spread)`.
2. **Cross-Venue LCM Lot Quantization (`common_base_step`, `src/catalog/mod.rs`)**
   - Aligns mismatched exchange lot steps (e.g., Binance Spot `0.0001 ETH` vs. OKX Perp `1 contract = 0.1 ETH` -> `LCM = 0.1 ETH`, flooring `0.3333 ETH` cleanly to `0.3000 ETH` on both legs so zero unhedged delta remains).
3. **Spot Fee-in-Base Gross-Up (When BNB/OKB Fee Discount Is Off)**
   - Without platform-token fee deduction, Spot buys deduct fees from the purchased coin (`1.0000 ETH` bought -> `0.9990 ETH` received, leaving a `0.0010 ETH` deficit against a `1.0000 ETH` short/sell leg).
   - ArbitrageOS automatically grosses up the buy leg: `Buy Qty = ceil(Matched Net Qty / (1 - Buy Fee Rate))` aligned to the buy step, tracking any tiny fractional remainder in the **Dust Pool** (swept back to `USDT` once `≥ $5`).
4. **Dynamic Inventory Skew Bias (`InventoryRebalancer`)**
   - Lowers required spread thresholds on directions that naturally move surplus `USDT` / coins back toward equilibrium and raises thresholds on skew-worsening directions.

---

## 6. Steps 7–8: Instant Single-Leg Rollback & Protected In-Flight NAV

1. **Concurrent Dual-Leg Firing & Emergency Rollback (`src/execution/coordinator.rs`)**
   - Fires both legs concurrently via `tokio::join!`. If Leg A fills while Leg B rejects, the coordinator **immediately fires an opposing market unwind on Leg A** within milliseconds to neutralize directional exposure (booking the small spread/fee cost under `rollback_friction_usd`). If an emergency rollback itself ever fails, the global **Circuit Breaker** trips immediately and dispatches webhook alerts.
2. **Protected In-Flight NAV (`src/treasury/mod.rs`)**
   - During cross-exchange blockchain withdrawals, `Protected Total NAV = Live Exchange Equity + In-Flight On-Chain Transfers`, ensuring funds confirming on-chain never look like a sudden trading loss or false-trigger the Daily Drawdown Kill-Switch.
