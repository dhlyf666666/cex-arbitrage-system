# ArbitrageOS v3.0 — 前后端彻底分离、分布式执行节点集群与单节点多核无锁分片架构

**[English](../en/architecture.md)** | **简体中文**

## 1. 商业级量化系统的核心矛盾：如何既拥有「分布式集群管控与异地容灾」，又不损失「0.1 微秒高频执行速度」？

在传统企业（如 Java 微服务）架构中，人们习惯把「网关、配置后台、策略服务、订单服务」拆成多进程通过网络调用；但高频套利若把每一跳盘口行情也通过跨进程 RPC 转发，每次序列化与网络往返就会白白损失 `50~500 µs` 甚至数毫秒，导致套利差价被对手抢光。

**ArbitrageOS v3.0** 采用华尔街与顶级加密自营交易台标准的 **「管控与执行分层解耦 + 节点自治热路径不跨网」** 三层商业架构：
1. **第一层（独立前端工程 `frontend/`）**：Rust 后端 **零内嵌 HTML/CSS/JS**。**管理后台前端 (`:3000/admin`)** 与 **实时观测端前端 (`:3001/desk`)** 独立部署运行，支持通过 `/runtime-config.js` 或顶栏网关按钮动态对接任意远程后端集群。
2. **第二层（双端口物理隔离后端 API 与集群调度管控面 `crates/arb-control-api`）**：
   - **`Admin-API (:8080)`**：承载 4 级 RBAC 权限、`AES-256-GCM` 密钥金库、币对/深度/策略规则配置、**分布式节点策略调度器 (`ClusterFleetCoordinator`)** 以及带 `X-Cluster-Node-Token` 认证的节点内部心跳与遥测汇报接口。
   - **`Desk-API (:8081)`**：**物理级只读路由 (`build_desk_readonly_router`)**——代码层面根本未挂载任何 `/api/admin/*` 或写操作 Handler（任何写请求直接返回 `404 Not Found`），可安全暴露给交易监控大屏或只读网络分区。
   - 管控进程自身完全暂停本地交易循环，100% 订单与行情计算均在下方已注册的 `arb-worker` 节点集群上执行。
3. **第三层（跨机房纯血无头交易执行节点集群 `crates/arb-worker`）**：
   - 部署在离各交易所撮合机房最近的云服务器（如东京 AWS `ap-northeast-1` 跑币安策略、香港 `ap-east-1` 跑 OKX 策略、新加坡 `ap-southeast-1` 跑 Bybit 策略）。
   - **热路径零跨网开销**：每个 `arb-worker` 直连交易所 WebSocket（并自动裁剪退订非本节点租约内的闲置币对），节点内部通过 `crates/arb-runtime` 在**单进程共享内存**中完成「行情解析 → $O(1)$ 倒排路由 → 一致性哈希多核分片 → 双腿原子发单」，内部延迟仅 **`~0.1 µs` (`100 ns`)**！

---

## 2. 5 子包 Cargo 工作区结构与五大主动式分布式容灾机制

### 2.1 Cargo 5-Crate 工作区职责划分

| 子包 / 目录 | 类型 | 核心职责 |
|------------|------|---------|
| `frontend/` | 独立前端工程 (Node / Nginx) | 独立部署的 `/admin` (`:3000`) 与 `/desk` (`:3001`) Web 前端，零后端耦合。 |
| `crates/arb-types` | 纯数据结构协议库 | 盘口 VWAP、订单、6 大策略模型，以及 `WorkerNodeInfo`、`StrategyAssignmentLease`、`NodeRiskQuota` 等分布式集群契约。 |
| `crates/arb-runtime` | 单节点内高并发无锁分片内核 | `$O(1)$ InvertedSymbolIndex`、`ConflatingShardMailbox`、`catch_unwind` `StrategySandboxSupervisor`、`AsyncBatchWriter`、`RcuSnapshotBroadcaster`。 |
| `crates/arb-control-api` | 独立后端 API 与集群管控服务 | 同时绑定 `Admin-API (:8080)` 与物理只读 `Desk-API (:8081)`，驱动节点租约调度、风控配额切分与宕机巡检看门狗。 |
| `crates/arb-worker` | 纯血无头分布式交易执行节点 | 自动注册上报机器负载与交易所 RTT，严格按单调租约锁 (`lease_epoch`) 执行被分配的策略实例，暴露 `/worker/health` 与 `/metrics`。 |

### 2.2 五大主动式分布式生产护栏 (`src/fleet/mod.rs`)

1. **防脑裂单调递增租约锁 (`Split-Brain Fencing Lease Epoch`)**：
   - 每个节点与每条策略分配都绑定单调递增的 `lease_epoch` 与 `lease_expires_at_ms`（默认 `10s` TTL，每 `1.5s` 续期）。
   - 一旦某台 Worker 因机房断网失联超过 `heartbeat_timeout_ms` (`6s`)：
     - **管控侧**：立即将其标为 `Offline`，递增 `lease_epoch` 将策略迁移到健康节点，并对该失联节点后续任何携带旧 `lease_epoch` 的残留请求直接返回 **`HTTP 409 Conflict` (`stale_lease_fenced: true`)**；
     - **节点侧**：失联 Worker 发现本地时钟超过 `lease_expires_at_ms` 未能续租，立即触发**本地自治冻结 (`Autonomous Lease-Expiry Safe-Hold`)** 暂停新开仓，从双向彻底消灭“断网双节点同时下单”的脑裂灾难！
2. **三模式策略调度器 (`LatencyAffinity` / `LeastLoaded` / `ManualPin`)**：
   - **交易所最低延迟自动亲和 (`LatencyAffinity`)**：自动计算每条策略的主亲和交易所，将其调度到对该交易所实测 RTT 最低的在线 Worker；
   - **最低负载自动均衡 (`LeastLoaded`)**：按 `CPU 使用率 + 已承载策略数 × 12` 评分自动均衡；
   - **手动固定与一键热迁移 (`ManualPin`)**：支持管理员在后台一键将任意策略热迁移到指定 `worker_id`（热迁移自动递增 `lease_epoch`）。
3. **跨节点全局风控敞口与日内回撤配额动态切分 (`NodeRiskQuota`)**：
   - 假设全局最大总持仓限额为 `\$25,000`、日最大亏损停机线为 `\$500`，当集群有 `3` 台活跃 Worker 时，管控面自动按权重切分下发每台节点的独立风控配额，保证 `N` 台机器满载并发也绝不可能合计击穿全局风控总上限；一旦集群汇总回撤触线，立即向所有节点广播 `global_kill_switch = true`。
4. **服务器升级优雅排空 (`Graceful Maintenance Drain`)**：
   - 支持一键将节点置为 `Draining -> Drained`，立即将该节点上的策略平滑迁往其他在线节点，待在途订单全部完成后即可零损停机维护。
5. **管控面重启交易不中断 (`Control-Plane Outage Resilience & Local Outbox`)**：
   - 若 `arb-control-api` 短暂重启升级，各 `arb-worker` 将期间产生的成交单与信号暂存于本地有界 `Outbox` 环形队列（上限 512 条），待管控面恢复后自动批量补传并同步最新租约。

---

## 3. 单节点内部多核高并发架构 (`crates/arb-runtime`)

在每一台 `arb-worker` 进程内部，依然保留全套极致低延迟的四平面无锁设计，轻松支撑单机 **500+ 币对 × 100+ 策略**：
- **$O(1)$ 币对倒排索引 (`InvertedSymbolIndex`)**：盘口变动仅唤醒关联分片与策略，裁剪 **>99%** 无效扫描。
- **最新行情覆盖合并信箱 (`ConflatingShardMailbox`)**：突发数万条行情洪峰下在 $O(1)$ 内覆盖未消费旧 Tick，零队列积压。
- **单策略崩溃隔离沙箱 (`std::panic::catch_unwind`)**：任一策略异常崩溃仅单独隔离该策略，绝不连累同进程其他策略。
- **异步批量 WAL 落盘 (`AsyncBatchWriter`) + RCU 零锁快照广播 (`RcuSnapshotBroadcaster`)**：热路径 `<100 ns` 无锁入队，零磁盘阻塞。

---

## 4. 六大实盘级量化套利策略矩阵

| 编号 | 策略名称 | 核心赚钱逻辑与风控铁律 |
|------|---------|----------------------|
| **1** | **跨所现货极速搬砖 (`SpatialTakerTaker`)** | 双所并发 IOC 买低卖高 + 跨所 LCM 步长对齐 + 单边失败毫秒级自动回滚。 |
| **2** | **跨所一挂一吃返佣 (`SpatialMakerTaker`)** | 从属所先挂 Post-Only 单省手续费/拿返佣，成交瞬间主导所 IOC 对冲。 |
| **3** | **统一账户期现对冲吃息 (`DerivativesFundingLifecycle`)** | 买现货 + 空等量 `1x` 永续锁死涨跌，稳拿每 8h/4h 资金费；强平距离 `<15%` 自动双腿减仓。 |
| **4** | **有向图单所三角循环 (`AutoGraphTriangular`)** | 单所纯 USDT 自动发现 `USDT -> BTC -> ETH -> USDT` 瞬时交叉汇率错价闭环。 |
| **5** | **零费率搬仓与刷 VIP (`VipVolumeRebalanceAssist`)** | 趁双所保本价差免费平衡失衡库存，省去链上提币费并冲刺 VIP 费率等级。 |
| **6** | **主从盘价格脱钩与插针狙击 (`DislocationWickSniper`)** | 以 **Binance + OKX 双大所共识价（偏差 $\le 25\text{ bps}$）** 为标尺，狙击薄盘所 `1.6%~12%` 流动性真空插针；强制校验充提双开 + `12%` 暴雷顶，抄底同一毫秒开大所 `1x` 永续空单锁死 100% 方向风险。 |
