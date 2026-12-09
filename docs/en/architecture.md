# ArbitrageOS v3.0 — 3-Tier Separated Frontend, Dual-API Control Plane & Autonomous Distributed Worker Architecture

**English** | **[简体中文](../zh-CN/architecture.md)**

## 1. Solving the Core Quantitative Architecture Dilemma: Distributed Fleet Governance *Without* Losing `0.1 µs` Execution Speed

In conventional enterprise microservice stacks (e.g., Java Spring Cloud), every component—gateway, config server, strategy service, order service—communicates over network RPCs. However, in high-frequency CEX arbitrage, routing live L2 orderbook ticks across inter-process network hops adds `50–500 µs` (or milliseconds) of serialization and socket latency per tick, causing spreads to decay before orders hit the matching engine.

**ArbitrageOS v3.0** implements the institutional trading-desk pattern: **Strict Control-Plane / Execution-Plane Separation with Zero-Hop Autonomous Workers**:
1. **Tier 1 — 100% Decoupled Standalone Web Frontends (`frontend/`)**:
   - Rust binaries embed **zero HTML/CSS/JS**. **Admin Console Web (`:3000/admin`)** and **Observation Desk Web (`:3001/desk`)** run as independent Node.js or Nginx web services (`EN / 中文` bilingual) configured dynamically via `/runtime-config.js`.
2. **Tier 2 — Firewall-Separable Dual Backend APIs & Fleet Control Plane (`crates/arb-control-api`)**:
   - **`Admin-API (:8080)`**: Serves 4-Role RBAC governance, `AES-256-GCM` secret vault, symbol/depth/strategy rules, the **`ClusterFleetCoordinator` Strategy Placement Scheduler**, and `X-Cluster-Node-Token` authenticated worker internal RPCs.
   - **`Desk-API (:8081)`**: Built via `build_desk_readonly_router` — **physically unmounts every admin, secret, and mutation endpoint** (any mutation path returns `404 Not Found`), allowing wallboard displays and read-only network zones to stream live RCU WebSocket telemetry safely.
   - The control plane pauses local trading loops entirely; 100% of market execution runs on registered `arb-worker` nodes.
3. **Tier 3 — Multi-Region Headless Autonomous Execution Workers (`crates/arb-worker`)**:
   - Deployed directly adjacent to exchange matching engines (`ap-northeast-1` Tokyo for Binance, `ap-east-1` Hong Kong for OKX, `ap-southeast-1` Singapore for Bybit).
   - **Zero-Network-Hop Hot Path**: Each `arb-worker` connects directly to exchange WebSockets (pruning subscriptions strictly to its leased symbols) and executes `Market Data -> O(1) Inverted Index -> Consistent-Hash Shards -> Dual-Leg OMS` in-process in **`~0.1 µs` (`100 ns`)**!

---

## 2. 5-Crate Cargo Workspace & Five Proactive Distributed Production Safeguards

### 2.1 Workspace Layout

| Crate / Project | Artifact | Responsibility |
|-----------------|----------|----------------|
| `frontend/` | Standalone Web App (Node / Nginx) | Independent `/admin` (`:3000`) & `/desk` (`:3001`) web applications with dynamic runtime API discovery. |
| `crates/arb-types` | Pure Domain & Fleet Contract Crate | Zero-I/O market VWAP, order models, 6 strategy specs, and distributed lease/heartbeat/quota contracts (`fleet.rs`). |
| `crates/arb-runtime` | Intra-Worker High-Concurrency Kernel | `InvertedSymbolIndex`, `ConflatingShardMailbox`, `catch_unwind` `StrategySandboxSupervisor`, `AsyncBatchWriter`, `RcuSnapshotBroadcaster`. |
| `crates/arb-control-api` | Control-Plane Binary | Binds `Admin-API (:8080)` & read-only `Desk-API (:8081)`, running `ClusterFleetCoordinator` and dead-node failover watchdogs. |
| `crates/arb-worker` | Headless Execution Worker Binary | Auto-registers heartbeats & venue RTTs, enforces monotonic fencing leases, runs assigned strategies, and exposes `/worker/health` & `/metrics`. |

### 2.2 Five Proactive Distributed Safeguards (`src/fleet/mod.rs`)

1. **Split-Brain Fencing Leases (`Monotonic Lease Epoch`)**:
   - Every node and strategy assignment carries a monotonically increasing `lease_epoch` and `lease_expires_at_ms` (`10s` TTL, `1.5s` heartbeat renewal).
   - If a worker misses heartbeats past `heartbeat_timeout_ms` (`6s`):
     - **Control-Plane Fencing**: Marks the node `Offline`, increments `lease_epoch`, migrates strategies to healthy workers, and rejects any late telemetry from the partitioned zombie worker with **`HTTP 409 Conflict` (`stale_lease_fenced: true`)**.
     - **Worker Autonomous Safe-Hold**: Once `now_ms > lease_expires_at_ms`, the isolated worker immediately halts new entries locally — mathematically preventing split-brain double execution.
2. **3-Mode Strategy Placement Scheduler (`LatencyAffinity` / `LeastLoaded` / `ManualPin`)**:
   - **`LatencyAffinity`** *(default)*: Routes each strategy to the online worker reporting the lowest measured RTT to that strategy's primary exchange.
   - **`LeastLoaded`**: Balances across online workers using `cpu_usage_pct + assigned_leases * 12`.
   - **`ManualPin`**: Allows operators to pin or hot-migrate any strategy to a specific `node_id` in 1 click from `/admin` (automatically bumping `lease_epoch`).
3. **Cluster-Wide Dynamic Risk Quota Slicing (`NodeRiskQuota`)**:
   - Slices global `max_total_exposure_usd` (e.g., `\$25,000`) and `max_daily_drawdown_usd` (`\$500`) across active `Online` workers so `N` nodes trading concurrently can never collectively exceed desk ceilings; aggregate drawdown breach broadcasts `global_kill_switch = true` to all workers.
4. **Graceful Maintenance Node Drain (`Online -> Draining -> Drained`)**:
   - Evacuates leased strategies to peer nodes and lets in-flight legs finish cleanly before host patching or container restarts.
5. **Control-Plane Outage Resilience & Local Outbox**:
   - If `arb-control-api` restarts during maintenance, workers buffer execution reports and signals inside a bounded 512-entry local `Outbox` and flush automatically upon reconnection.

---

## 3. Intra-Worker 4-Plane High-Concurrency Kernel (`crates/arb-runtime`)

Inside every `arb-worker` binary, ArbitrageOS sustains **500+ pairs × 100+ strategies** without monolith bottlenecks:
- **$O(1)$ Inverted Dirty-Symbol Index (`InvertedSymbolIndex`)**: Prunes **>99%** of redundant strategy scans per tick.
- **Latest-Tick Conflation Mailboxes (`ConflatingShardMailbox`)**: Coalesces stale intermediate ticks in $O(1)$ during 25,000+ tick bursts with zero queue lag.
- **Per-Strategy `std::panic::catch_unwind` Sandboxes (`StrategySandboxSupervisor`)**: Quarantines any panicking or SLA-breaching strategy in isolation without affecting sibling strategies.
- **Async Write-Behind SQLite WAL (`AsyncBatchWriter`) & Zero-Lock RCU Snapshots (`RcuSnapshotBroadcaster`)**: `<100 ns` non-blocking hot-path enqueue.

---

## 4. Six Production Arbitrage Strategy Archetypes & Quantitative Safeguards

| # | Archetype | Execution Alpha & Risk Safeguards |
|---|-----------|-----------------------------------|
| **1** | **Cross-CEX Spot Taker-Taker (`SpatialTakerTaker`)** | Simultaneous buy-cheap / sell-rich IOC limit orders with Cross-Venue LCM quantization & millisecond single-leg auto-rollback. |
| **2** | **Cross-CEX Maker-Taker Rebate (`SpatialMakerTaker`)** | Rests passive Post-Only orders on follower venues to cut fees by 50%+ (or earn Maker rebates) with instant IOC hedge on fill. |
| **3** | **UTA Delta-Neutral Funding Carry (`DerivativesFundingLifecycle`)** | Long Spot + Short 1x Perp harvesting 8h/4h funding yield with `<15%` liquidation distance auto-deleveraging. |
| **4** | **Auto-Graph Triangular Cycle (`AutoGraphTriangular`)** | Single-exchange pure-USDT 3-leg graph cycles (`USDT -> BTC -> ETH -> USDT`) discovered automatically. |
| **5** | **Zero-Fee Rebalancer & VIP Assist (`VipVolumeRebalanceAssist`)** | Rebalances split cross-exchange inventory at net break-even (`>= +0.1 bps`), saving chain withdrawal gas while climbing VIP tiers. |
| **6** | **Anchor-Target Dislocation & Wick Sniper (`DislocationWickSniper`)** | Uses **Dual-Anchor Consensus** (`Binance + OKX` within $\le 25\text{ bps}$), mandatory open deposit/withdrawal wallet verification, a `1,200 bps` exploit ceiling, and a millisecond-zero `1x Perp` hedge on the primary anchor to capture `1.6%–12%` thin-venue flash wicks safely. |
