# ArbitrageOS v4.0 — Low-Latency Rust Systems & Engineering Internals Deep-Dive

**English** | **[简体中文](../zh-CN/engineering-internals.md)**

While [calculation-and-flow.md](./calculation-and-flow.md) covers quant financial formulas, this document dives into the **low-level Rust systems engineering** behind ArbitrageOS: how it achieves **`~0.1 µs` intra-node dispatch, zero queue lag under 500-pair volatility spikes, `catch_unwind` per-strategy fault isolation, zero hot-path database I/O blocking across Cloud PostgreSQL/MySQL, and split-brain-free distributed worker failover**.

---

## 1. Intra-Node 4-Plane Actor Runtime & Lock-Free Hot Path

Every execution node partitions work across **4 decoupled runtime planes** so the trading hot path (Plane 1 -> Plane 2 -> Plane 3) performs **zero disk I/O, zero database queries, and zero global mutex locking**:

```mermaid
flowchart LR
    subgraph Plane1["1. Market Data Plane (MD-Gateway)"]
        WS["Sharded Native Exchange WS Pools\n(<=10 args/frame batching & auto-split)"]
        Store["Lock-Free MarketStore\nDashMap + Arc COW Immutable Snapshots"]
        Router["O(1) FNV-1a Inverted Symbol Index\nBase-Asset Consistent Hashing"]
        WS -->|"Atomic Arc pointer swap"| Store
        WS -->|"Dirty symbol"| Router
    end

    subgraph Plane2["2. Partitioned Compute Plane (Strategy Shards)"]
        MB0["Shard 0 ConflatingMailbox\n(VecDeque + HashSet O(1) dedup)"]
        MB1["Shard 1..N ConflatingMailboxes\n50 burst ticks coalesce into latest 1"]
        SB["Strategy Fault Sandbox\ncatch_unwind + 8000µs SLA Breaker"]
        Router -->|"O(1) shard route"| MB0 & MB1
        MB0 & MB1 -->|"Wake dedicated shard task"| SB
    end

    subgraph Plane3["3. Execution & Risk Plane (OMS Executor)"]
        Quant["LCM Step Quantizer & Fee Gross-Up"]
        Risk["7-Gate In-Memory Atomic Risk Engine"]
        Coord["tokio::join! Concurrent Dual-Leg Firing\nInstant Single-Leg Emergency Rollback"]
        SB --> Quant --> Risk --> Coord
    end

    subgraph Plane4["4. Persistence & Broadcast Plane (Cold Plane)"]
        WAL["AsyncBatchWriter (<100ns try_send)\nMicro-batched PostgreSQL/MySQL/SQLite commits"]
        RCU["RcuSnapshotBroadcaster\nwatch::Sender<Arc<String>> zero-lock fan-out"]
        Coord -.->|"Non-blocking try_send"| WAL
        Store -.->|"Single pre-serialized JSON frame"| RCU
    end
```

---

## 2. Ten Core Systems Engineering Mechanisms

### 1. Stack-Allocated 128-Bit Fixed-Point `Decimal` (`f64` Banned System-Wide)
- **Problem**: IEEE-754 binary `f64` suffers representation drift (`0.1 + 0.2 = 0.30000000000000004`), causing `raw_qty / qty_step` flooring bugs (`2.9999999999999996 -> 2`) that break dual-leg hedge neutrality and trigger exchange `LOT_SIZE` rejections.
- **Implementation**: Every price, quantity, fee, and PnL uses `rust_decimal::Decimal` — a 16-byte `Copy` stack struct (96-bit integer mantissa + sign + base-10 scale `0..28`) with **zero heap allocation** and exact decimal arithmetic.

### 2. Lock-Free Concurrent Orderbook Store: Sharded `DashMap` + `Arc<OrderBookSnapshot>` COW
- **Source**: `src/market/store.rs`
- **Design**:
  1. Fine-grained `DashMap` hash buckets eliminate global `RwLock<HashMap>` contention across concurrent exchange WS feeds;
  2. Values are immutable `Arc<OrderBookSnapshot>` pointers (Copy-On-Write): WS tasks build snapshots outside the bucket lock and swap the 8-byte pointer in tens of nanoseconds; strategy shards call `Arc::clone` (`~5–10 ns` atomic refcount increment), exit the bucket immediately, and sweep 20 L2 levels completely lock-free.

### 3. `O(1)` 64-Bit `FNV-1a` Inverted Dispatch Index & Base-Asset Shard Affinity
- **Source**: `crates/arb-runtime/src/index.rs`
- **Three Optimizations**:
  1. **Branchless Deterministic 64-bit `FNV-1a`** (`0xcbf29ce484222325`): Faster than randomized SipHash and 100% deterministic across distributed nodes;
  2. **Base-Asset Partition Key**: Both `ETH/USDT` and `ETH/BTC` hash on `"ETH"`, co-locating Spot, Perp, and Cross pairs on the same CPU shard for maximum L1/L2 cache locality;
  3. **RCU Double-`Arc` Dispatch Table**: Maps `Symbol -> { shard_id, strategy_ids, triangle_indices }` in `O(1)`, pruning **95%–99.8%** of naive `O(Pairs × Strategies)` scans.

### 4. Burst Backpressure Elimination: `ConflatingShardMailbox` (Latest-Tick Coalescing)
- **Source**: `crates/arb-runtime/src/mailbox.rs`
- **Problem**: During a flash crash, a single pair can tick 50 times in 2ms. Standard FIFO queues force the worker to evaluate 49 stale intermediate states, causing severe queue lag and stale-price orders.
- **Design**: Combines `VecDeque<String>` (fair symbol wake order) + `HashSet<String>` (`O(1)` dirty deduplication) + `tokio::sync::Notify`. If `"BTC/USDT"` is already queued (`dirty.contains == true`), subsequent ticks simply increment an `Ordering::Relaxed` conflation counter and return in `< 30 ns`. When the shard wakes, it reads the freshest 50th snapshot directly from `MarketStore`, bounding queue memory strictly to `O(N_symbols)`.

### 5. In-Process Fault Containment: `catch_unwind` Sandboxes & Microsecond SLA Breakers
- **Source**: `crates/arb-runtime/src/sandbox.rs`
- Runs multiple strategies in-process (`~0.1 µs` dispatch vs. `~200 µs` microservice RPC) while isolating faults via `StrategySandboxSupervisor::execute_isolated`:
  1. **Panic Containment**: Wraps each strategy evaluation in `std::panic::catch_unwind`; any panic unwinds cleanly to the sandbox boundary and quarantines only the offending strategy (`QuarantinedPanic`) with **zero interruption to sibling strategies**;
  2. **Latency SLA Circuit Breaker**: Times every evaluation via `Instant::now()`; 3 consecutive breaches of the `8,000 µs` budget mark `ThrottledSla`, and 8 consecutive breaches quarantine the slow strategy (`QuarantinedLatencySla`).

### 6. `< 100 ns` Write-Behind Micro-Batching WAL (`AsyncBatchWriter`)
- **Source**: `crates/arb-runtime/src/wal_pipeline.rs`
- Hot trading tasks enqueue persistence events via non-blocking `mpsc::Sender::try_send` (`< 100 ns`), never `.await`ing disk or cloud network I/O;
- A background task drains bursts greedily (`while let Ok(next) = rx.try_recv()`) and commits batches inside a single database transaction, tracking pending depth lock-freely via `AtomicUsize::try_update` (`cmpxchg` saturating subtraction).

### 7. Zero-Lock UI Fan-Out: `RcuSnapshotBroadcaster` (`watch::Sender<Arc<String>>`)
- **Source**: `crates/arb-runtime/src/wal_pipeline.rs` · `cex-arbitrage-desk-api/src/rcu.rs`
- Serializes telemetry JSON **once** per frame on a background task into a shared `Arc<String>`; 100+ concurrent WebSocket viewers clone only an 8-byte `Arc` pointer with zero lock contention or redundant serialization on trading shards.

### 8. Dual-Runtime Cloud SQL Isolation & Zero-Downtime Hot Switching (`CloudSqlPool`)
- **Source**: `src/persistence/cloud_sql.rs` · `src/persistence/mod.rs`
- **Dedicated Background Tokio Runtime + `BackgroundRuntime` RAII Guard**: Declares `backend` (`PgPool`/`MySqlPool`) before `rt` so pools drop first, calling `rt.shutdown_background()` in `Drop` to prevent Tokio's nested runtime drop panic;
- **`run_on_db_runtime` Scoped Thread Bridge**: Detects `tokio::runtime::Handle::try_current()` and bridges via `std::thread::scope` when called from an active async worker thread, eliminating `"Cannot start a runtime from within a runtime"` panics without `'static` cloning overhead;
- **Cloud DSN Sanitizers & Live State Replication**: Automatically adapts Supabase PgBouncer `:6543` (`statement_cache_capacity(0)`) and TiDB Cloud Serverless TLS (`sslaccept=strict -> VERIFY_IDENTITY`), replicating all 9 governance tables atomically during live database hot-switches.

### 9. Distributed Split-Brain Fencing Protocol (`LeaseFencer` & Monotonic `lease_epoch`)
- **Source**: `cex-arbitrage-worker/src/agent/lease_fencer.rs` · `src/fleet/mod.rs`
- **Dual-Sided Split-Brain Prevention**:
  1. Partitioned `arb-worker` nodes autonomously engage `fenced_safe_hold = true` the instant local clock exceeds `lease_expires_at_ms` (`10s` TTL, renewed every `1.5s`), halting entries before peer takeover;
  2. `ClusterFleetCoordinator` increments `lease_epoch` monotonically on every migration/failover and rejects stale-epoch telemetry with `HTTP 409 (stale_lease_fenced = true)`.
- Combines measured exchange RTT **`LatencyAffinity` placement** with dynamic **`NodeRiskQuota` slicing** so `N` concurrent workers never breach global exposure ceilings.

### 10. Native 4-Venue Protocol Stack & 3-Tier Cryptographic Isolation
- **Zero-SDK Hand-Crafted Signing & WS Sharding**: Native Binance (Hex HMAC), OKX V5 (ISO8601 Base64 HMAC + Passphrase), Bybit V5 (`≤ 10` args/frame batching + multi-socket splitting), and AstralX OpenAPI V10 (ASCII-sorted query Hex HMAC + `1=Ask, 2=Bid` side mapping + contract multiplier scaling);
- **3-Tier Security**: `AES-256-GCM` AEAD secret vault with random 96-bit nonces + 10,000-round salted `PBKDF2-HMAC-SHA256` constant-time auth + **binary-level physical isolation** in `cex-arbitrage-desk-api` (zero Cargo dependency on execution or vault crates).
