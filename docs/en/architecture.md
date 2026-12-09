# ArbitrageOS v4.0 — Five Physically Isolated Services, Enterprise PBKDF2 RBAC & Zero-Hop Distributed Worker Architecture

**English** | **[简体中文](../zh-CN/architecture.md)**

## 1. Two Non-Negotiable Mandates of Commercial Quant Infrastructure: Physical Security Isolation + `0.1 µs` Intra-Worker Speed

Production proprietary trading desks and institutional quant platforms must satisfy two strict architectural invariants simultaneously:
1. **Physical Network & Process Separation Between Control Governance and Observation**: An Admin Console holding exchange API vault credentials, risk ceilings, kill switches, and node scheduling must **never** be bundled into the same web app or OS process as a read-only Observation Desk used by auditors, LPs, or trading-floor displays — nor rely on client-side role toggles. Authentication must be cryptographically enforced on every REST and WebSocket frame.
2. **Zero Inter-Process Network Hops on the Trading Hot Path**: Control-plane and observation-plane separation must never add serialization hops to market ticks. Regional execution workers connect directly to exchange WebSockets and execute dual-leg arbitrage in-memory in `~0.1 µs`.

**ArbitrageOS v4.0** decouples the platform into **5 physically independent deployable services** (launched locally as **7 separate OS processes / containers**):

| Service | Directory / Crate | Default Port | Security Zone & Responsibility |
|---------|-------------------|--------------|--------------------------------|
| **1. Standalone Admin Web** | `cex-arbitrage-admin-web` | `:3000` | **Private Operator Zone**: Pure admin & fleet console (zero observation views, zero portal switchers, zero role dropdowns). `Viewer` accounts are denied login (`HTTP 403`). |
| **2. Standalone Observation Desk Web** | `cex-arbitrage-desk-web` | `:3001` | **Observer / Audit DMZ**: Pure read-only PnL, market, position & fleet UI (zero admin HTML/JS, zero mutation buttons). Talks exclusively to `arb-desk-api (:8081)`. |
| **3. Standalone Admin-API** | `crates/arb-admin-api` | `:8080` | **Private Operator Zone**: Salted PBKDF2 auth, SQLite user directory, `AES-256-GCM` vault, `MasterRiskCeiling`, `ClusterFleetCoordinator`, and worker internal RPCs. |
| **4. Standalone Read-Only Desk-API** | `cex-arbitrage-desk-api` | `:8081` | **Observer / Audit DMZ**: **Independent Rust binary & OS process** with zero admin, vault, or order code; syncs sanitized snapshots (`accounts` and `rules` stripped) and streams RCU WebSocket frames. |
| **5. Autonomous Execution Workers** | `cex-arbitrage-worker` | `:9091..` | **Exchange-Adjacent Regions (Tokyo / HK / SG)**: Samples real OS RSS/CPU & exchange RTTs, enforces monotonic fencing leases (`lease_epoch`), and runs `0.1 µs` multi-shard execution internally. |

---

## 2. Cryptographic Authentication, SQLite User Directory & Session Governance (`src/security/mod.rs`)

1. **10,000-Round Salted `PBKDF2-HMAC-SHA256` (`pbkdf:v2:<salt>:<hash>`)**: Every operator password is hashed with a 128-bit CSPRNG salt, verified in constant time, and persisted inside SQLite `rbac_users`.
2. **Brute-Force Lockout Protection**: 5 consecutive failed password attempts automatically lock the account for 60 seconds (`HTTP 429 Too Many Requests`).
3. **Portal-Scoped Access Control (`can_access_admin_portal`)**: `Viewer` (`auditor`) accounts are rejected with `HTTP 403 Forbidden` if they attempt to authenticate against `arb-admin-api (:8080)`, while authenticating cleanly on `arb-desk-api (:8081)`.
4. **Full Account Lifecycle & Instant Multi-Service Session Revocation**: `SuperAdmin` operators can create/edit accounts, reset passwords, disable accounts (**immediately revoking active sessions across both `arb-admin-api` and `arb-desk-api`**), and force-kick individual active sessions — protected by a last-active-SuperAdmin guard against accidental lockout.

---

## 3. Five Proactive Distributed Execution Safeguards (`src/fleet/mod.rs`)

1. **Split-Brain Fencing Leases (`Monotonic Lease Epoch`)**:
   - Every node and strategy assignment carries a monotonic `lease_epoch` and `lease_expires_at_ms` (`10s` TTL, `1.5s` renewal).
   - Partitioned workers that miss heartbeats past `6s` have their leases bumped and migrated by `arb-admin-api` (fencing stale telemetry with **`HTTP 409 Conflict`**), while the isolated worker enters **Autonomous Safe-Hold** locally upon TTL expiry — eliminating split-brain double execution.
2. **3-Mode Strategy Placement Scheduler (`LatencyAffinity` / `LeastLoaded` / `ManualPin`)**: Places strategies by lowest measured exchange RTT, lowest node load, or 1-click live operator pinning.
3. **Cluster-Wide Dynamic Risk Quota Slicing (`NodeRiskQuota`)**: Dynamically slices global `max_total_exposure_usd` (e.g., `\$25,000`) and `max_daily_drawdown_usd` (`\$500`) across online workers and broadcasts `global_kill_switch = true` upon aggregate drawdown breach.
4. **Graceful Maintenance Node Drain (`Online -> Draining -> Drained`)**: Evacuates leased strategies seamlessly before host maintenance.
5. **Intra-Worker 4-Plane Kernel (`crates/arb-runtime`) + Resilient Outbox**: Inside each `arb-worker`, `O(1)` `InvertedSymbolIndex` (>99% scan pruning), `ConflatingShardMailbox`, `std::panic::catch_unwind` `StrategySandboxSupervisor`, and `AsyncBatchWriter` sustain **500+ pairs × 100+ strategies**.

---

## 4. Six Production Arbitrage Strategy Archetypes

| # | Archetype | Execution Alpha & Risk Safeguards |
|---|-----------|-----------------------------------|
| **1** | **Cross-CEX Spot Taker-Taker (`SpatialTakerTaker`)** | Simultaneous buy-cheap / sell-rich IOC limit orders with Cross-Venue LCM quantization & millisecond single-leg auto-rollback. |
| **2** | **Cross-CEX Maker-Taker Rebate (`SpatialMakerTaker`)** | Rests passive Post-Only orders on follower venues to cut fees by 50%+ (or earn Maker rebates) with instant IOC hedge on fill. |
| **3** | **UTA Delta-Neutral Funding Carry (`DerivativesFundingLifecycle`)** | Long Spot + Short 1x Perp harvesting 8h/4h funding yield with `<15%` liquidation distance auto-deleveraging. |
| **4** | **Auto-Graph Triangular Cycle (`AutoGraphTriangular`)** | Single-exchange pure-USDT 3-leg graph cycles (`USDT -> BTC -> ETH -> USDT`) discovered automatically. |
| **5** | **Zero-Fee Rebalancer & VIP Assist (`VipVolumeRebalanceAssist`)** | Rebalances split cross-exchange inventory at net break-even (`>= +0.1 bps`), saving chain withdrawal gas while climbing VIP tiers. |
| **6** | **Anchor-Target Dislocation & Wick Sniper (`DislocationWickSniper`)** | Uses **Dual-Anchor Consensus** (`Binance + OKX` within $\le 25\text{ bps}$), mandatory open deposit/withdrawal wallet verification, a `1,200 bps` exploit ceiling, and a millisecond-zero `1x Perp` hedge on the primary anchor to capture `1.6%–12%` thin-venue flash wicks safely. |
