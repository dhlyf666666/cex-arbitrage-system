# ArbitrageOS v2.0 — Multi-Crate Sharded High-Concurrency Architecture & 6-Strategy Engine

**English** | **[简体中文](../zh-CN/architecture.md)**

## 1. Eliminating Monolith Demo Bottlenecks at 500+ Pairs × 100+ Strategies

Toy arbitrage repositories typically cram market ingestion, full-universe strategy loops, order execution, synchronous SQLite writes, and per-tab WebSocket JSON serialization into a single monolithic loop. Scaling to **500+ trading pairs × 60–100+ active strategy instances** immediately triggers four failure modes:
1. **$O(\text{Pairs} \times \text{Strategies})$ Redundant Full-Universe Scans**: A single tick on `DOGE/USDT` forces a full scan across all 500 pairs and 60 strategies, wasting hundreds of millions of CPU evaluations per minute.
2. **Unbounded Queue Lag Under Market Bursts**: Volatility spikes push 50,000+ depth events/sec; naive FIFO channels accumulate multi-second lag, causing strategies to trade on stale prices.
3. **Single-Strategy Panic Blast Radius & Synchronous Disk `fsync` Stalls**: One unhandled panic in an experimental strategy crashes the entire binary, while synchronous SQLite writes stall hot worker threads for milliseconds.
4. **UI Observer Lock Contention**: Every open browser dashboard tab repeatedly clones thousands of orderbooks and serializes multi-megabyte JSON snapshots directly on trading locks.

---

## 2. ArbitrageOS v2.0 Multi-Crate Workspace & 4 Decoupled Runtime Planes

ArbitrageOS v2.0 splits the codebase into a **3-Crate Cargo Workspace** (`crates/arb-types`, `crates/arb-runtime`, and the root execution/control-plane crate) and decouples runtime execution into **4 Isolated Planes** (deployable either in-process via `--role all-in-one` or horizontally across separate containers/processes via `--role md-gateway | strategy-shard | oms-executor | control-plane`):

```mermaid
flowchart LR
    subgraph P1["Plane 1: MD-Gateway & O(1) Router"]
        WS["Sharded Exchange WS Feeds (Binance / OKX / Bybit)"]
        IDX["O(1) FNV-1a InvertedSymbolIndex"]
        WS --> IDX
    end

    subgraph P2["Plane 2: Consistent-Hash Strategy Shards (1..32)"]
        MB0["Shard-0 ConflatingShardMailbox"]
        MB1["Shard-1..N ConflatingShardMailbox"]
        SB["Per-Strategy catch_unwind Sandbox + µs SLA Watchdog"]
        MB0 & MB1 --> SB
    end

    subgraph P3["Plane 3: OMS Executor & 6-Shield Risk Gate"]
        QNT["Cross-Venue LCM Quantizer + Base-Fee Gross-Up"]
        RSK["6 Black-Swan Shields + Mandatory Open-Wallet Gate"]
        EXE["Atomic Dual-Leg IOC / Maker-Taker / Auto-Rollback"]
        QNT --> RSK --> EXE
    end

    subgraph P4["Plane 4: Async WAL & Zero-Lock RCU Control Plane"]
        WAL["AsyncBatchWriter (<100ns try_enqueue + Batched WAL)"]
        RCU["RcuSnapshotBroadcaster (Shared Arc<String> Frame)"]
        UI["/desk Observation Desk & /admin Control Console"]
        WAL --> DB[("SQLite WAL")]
        RCU --> UI
    end

    IDX -->|"FNV-1a Base-Asset Hash"| MB0 & MB1
    SB -->|"Net-Positive Signals Only"| QNT
    EXE -->|"Bounded Non-Blocking mpsc"| WAL
    EXE --> RCU
```

### Core Systems Engineering Primitives (`crates/arb-runtime`)
- **$O(1)$ Inverted Dirty-Symbol Index (`InvertedSymbolIndex`)**: Pre-indexes `Symbol -> { shard_id, strategy_ids, triangle_indices }`. Under 500 pairs × 60 strategies, **>99%** of redundant strategy scans are pruned automatically.
- **Consistent-Hash Partitioned Shards + Latest-Tick Conflation (`ConflatingShardMailbox`)**: Hashes base assets via FNV-1a so related pairs and triangular cycles stay lock-free on a single shard. Under 25,000+ tick bursts, if a symbol is already marked dirty before the shard drains, intermediate stale ticks are **coalesced in $O(1)$**, bounding memory to $O(\text{Unique Symbols})$ with zero queue lag.
- **Per-Strategy Fault Sandbox (`StrategySandboxSupervisor`)**: Wraps every strategy evaluation inside `std::panic::catch_unwind` + microsecond latency budget tracking. A panicking or runaway strategy is quarantined (`QuarantinedPanic` / `QuarantinedLatencySla`) in isolation while sibling strategies and worker shards keep trading uninterrupted.
- **Async Write-Behind WAL Batcher (`AsyncBatchWriter`)**: Hot execution paths perform a `< 100 ns` non-blocking `try_enqueue`, while a dedicated `spawn_blocking` task commits batched SQLite WAL transactions off the hot path.
- **RCU Pre-Serialized UI Snapshot Broadcaster (`RcuSnapshotBroadcaster`)**: Publishes a single shared `Arc<String>` JSON frame (capping serialized orderbooks at `48` out of `1,500+` in-memory books) so 100+ concurrent WebSocket tabs add zero lock contention to trading shards.

---

## 3. Six Production Arbitrage Strategy Archetypes (New 6th Dislocation & Flash-Wick Sniper)

| # | Archetype | Execution Alpha & Risk Safeguards |
|---|-----------|-----------------------------------|
| **1** | **Cross-CEX Spot Taker-Taker (`SpatialTakerTaker`)** | Simultaneous buy-cheap / sell-rich IOC limit orders with Cross-Venue LCM quantization and millisecond single-leg auto-rollback. |
| **2** | **Cross-CEX Maker-Taker Rebate (`SpatialMakerTaker`)** | Rests passive Post-Only orders on follower venues to cut fees by 50%+ (or earn Maker rebates), firing instant IOC hedges upon fill. |
| **3** | **UTA Delta-Neutral Funding Carry (`DerivativesFundingLifecycle`)** | Long Spot + Short 1x Perp to harvest 8h/4h funding yield with zero directional Beta and `<15%` liquidation distance auto-deleveraging. |
| **4** | **Auto-Graph Triangular Cycle (`AutoGraphTriangular`)** | Single-exchange pure-USDT 3-leg graph cycles (`USDT -> BTC -> ETH -> USDT`) discovered automatically from enabled pairs. |
| **5** | **Zero-Fee Rebalancer & VIP Assist (`VipVolumeRebalanceAssist`)** | Rebalances split cross-exchange inventory at net break-even (`>= +0.1 bps` after fees), saving on-chain withdrawal fees while building VIP volume. |
| **6** | **Anchor-Target Dislocation & Wick Sniper (`DislocationWickSniper`)** | **Captures thin-venue liquidity vacuums & flash wicks (`160..1200 bps` / `1.6%..12%`)**: requires **Dual-Anchor Consensus** (`Binance + OKX` agreeing within $\le 25\text{ bps}$), enforces **mandatory open deposits/withdrawals** + a `1,200 bps` exploit ceiling, snipes the dislocated Spot book on L2 VWAP, and **locks 100% directional Beta on millisecond zero with a 1x Perp hedge on the primary anchor**. |

---

## 4. Quantitative Formulas & Safeguards

### 4.1 Cross-Venue LCM Step Alignment & Spot Fee-in-Base Gross-Up
When buying Spot on an account without platform-token fee deduction (no BNB/OKB discount), the exchange deducts the Taker fee $f_{\text{buy}}$ from the purchased Base Asset. `quantize_dual_leg` computes:
1. Shared base step $S_{\text{common}} = \operatorname{LCM}(S_{\text{buy}} \cdot M_{\text{buy}},\; S_{\text{sell}} \cdot M_{\text{sell}})$
2. Matched hedged net quantity $Q_{\text{net}} = \lfloor \frac{\text{Notional}}{P_{\text{ask}} \cdot S_{\text{common}}} \rfloor \cdot S_{\text{common}}$
3. Grossed-up buy quantity $Q_{\text{buy}} = \lceil \frac{Q_{\text{net}}}{(1 - f_{\text{buy}}) \cdot S_{\text{buy,eff}}} \rceil \cdot S_{\text{buy,eff}}$, recording any micro excess into `OmsAccountingEngine` for 1-click dust sweeping.

### 4.2 Protected NAV During Cross-Chain Rebalancing
$$\text{Protected NAV}_{\text{USD}} = \sum_{v \in \text{Venues}} \text{WalletEquity}_v + \sum_{t \in \text{InFlight}} Q_{t,\text{net}} \cdot P_{\text{mid}}(t.\text{asset})$$
Daily Drawdown validation references Protected NAV rather than raw wallet drops, preventing false emergency halts when \$25,000+ is confirming on-chain.
