# ArbitrageOS v2.0 — 多子包分片高并发架构与 6 大量化套利引擎设计

**[English](../en/architecture.md)** | **简体中文**

## 1. 为什么传统单体套利项目跑多币对、多策略会卡死？（从 v1.0 到 v2.0 的架构演进）

绝大多数开源套利系统把「行情接收、全币对轮询计算、下单风控、SQLite 同步落盘、前端 WebSocket JSON 序列化」全部塞在同一个单体循环中。一旦监控规模扩大到 **500+ 交易币对 × 60~100+ 策略实例**，就会爆发四大致命瓶颈：
1. **$O(\text{币对数} \times \text{策略数})$ 冗余全量扫描**：哪怕只有 `DOGE/USDT` 跳了一跳，单体循环也会把全部 500 个币对和 60 个策略重扫一遍，每秒产生数亿次无效运算；
2. **行情洪峰队列无限积压 (Queue Lag)**：剧烈行情下每秒涌入数万条深度更新，FIFO 队列积压导致策略算的永远是几百毫秒前的过期价格，发出必亏的废单；
3. **单策略异常拖垮全局 + 同步写盘卡顿**：某一个新策略出现除零/越界 `panic!` 直接导致整个进程崩溃；热路径同步调用 SQLite `fsync` 每次阻塞数毫秒；
4. **多终端看盘锁竞争**：每多开一个浏览器标签页，后端就重复克隆上千本订单簿并做一次大对象 JSON 序列化，直接抢占交易线程锁。

---

## 2. ArbitrageOS v2.0 多子包解耦与四大隔离运行平面

v2.0 将工程重构为 **Cargo Multi-Crate Workspace**（`crates/arb-types` 核心零依赖协议模型 + `crates/arb-runtime` 高并发分片调度内核 + 业务策略与风控控制面），并在运行时彻底拆分为 **四大解耦平面**（既支持单机多核 `--role all-in-one`，也支持 `--role md-gateway | strategy-shard | oms-executor | control-plane` 拆分为独立多进程集群）：

```mermaid
flowchart LR
    subgraph P1["平面 1: MD-Gateway 行情接入与 O(1) 路由"]
        WS["Binance / OKX / Bybit 动态分片 WS"]
        IDX["O(1) FNV-1a 币对倒排索引 (InvertedSymbolIndex)"]
        WS --> IDX
    end

    subgraph P2["平面 2: 一致性哈希多核策略分片池 (1..32 Shards)"]
        MB0["Shard-0 最新行情合并信箱 (ConflatingMailbox)"]
        MB1["Shard-1..N 最新行情合并信箱"]
        SB["单策略 catch_unwind 故障沙箱 + 微秒 SLA 看门狗"]
        MB0 & MB1 --> SB
    end

    subgraph P3["平面 3: OMS 原子执行与 6 盾风控网关"]
        QNT["跨所 LCM 步长对齐 + 现货扣币 Gross-Up"]
        RSK["6 重黑天鹅护盾 + 充提开放硬校验"]
        EXE["双腿并发 IOC / Maker-Taker / 单边回滚器"]
        QNT --> RSK --> EXE
    end

    subgraph P4["平面 4: 异步落盘与 RCU 零锁控制面"]
        WAL["AsyncBatchWriter (<100ns 入队 + 批量事务 WAL)"]
        RCU["RcuSnapshotBroadcaster (共享 Arc<String> 零锁广播)"]
        UI["/desk 实时观测端 & /admin 管理后台"]
        WAL --> DB[("SQLite WAL")]
        RCU --> UI
    end

    IDX -->|"按 BaseAsset 一致性哈希"| MB0 & MB1
    SB -->|"仅推送净正收益信号"| QNT
    EXE -->|"非阻塞 mpsc"| WAL
    EXE --> RCU
```

### 核心高并发与高可用机制
- **$O(1)$ 币对倒排索引 (`crates/arb-runtime/src/index.rs`)**：建立 `Symbol -> { shard_id, strategy_ids, triangle_indices }` 映射表。500 币对 × 60 策略实测可裁剪 **>99%** 的无效策略扫描。
- **一致性哈希分片 + 最新行情覆盖合并 (`ConflatingShardMailbox`)**：按基础资产做 FNV-1a 一致性哈希，保证同一币种与三角环路落入同一分片无锁计算；当突发洪峰到来而分片尚未排空时，自动在 `O(1)` 内**用最新盘口覆盖未消费的旧 Tick**，内存恒定为 $O(\text{唯一币对数})$，永远只拿最新鲜的价格决策。
- **单策略故障隔离沙箱 (`StrategySandboxSupervisor`)**：基于 `std::panic::catch_unwind` + 微秒级 SLA 看门狗包裹每一次策略求值。任一策略即使发生 `panic!` 也会被瞬间单独标记为 `QuarantinedPanic` 隔离并告警，**绝不拖垮所在 Worker 线程与其他正在赚钱的策略**（支持后台演练与一键恢复）。
- **异步批量 WAL 写后落盘 (`AsyncBatchWriter`)**：交易热路径仅执行 `< 100 ns` 的有界无阻塞 `try_enqueue`，由后台独立 `spawn_blocking` 线程合并为单次 SQLite `BEGIN ... COMMIT` 批量事务刷盘，热路径 **零磁盘 I/O 阻塞**。
- **RCU 预序列化共享快照广播 (`RcuSnapshotBroadcaster`)**：独立后台任务定时构建一份共享 `Arc<String>` JSON 帧（并将全量上千本盘口裁剪为前 `48` 本活跃盘口传输），哪怕 100 个浏览器同时打开 `/ws` 也是零锁读取同一块内存指针，对交易分片 **零锁竞争**。

---

## 3. 六大实盘级量化套利策略矩阵（新增第 6 种主从盘插针脱钩狙击）

| 编号 | 策略名称 | 核心赚钱逻辑与风控铁律 |
|------|---------|----------------------|
| **1** | **跨所现货极速搬砖 (`SpatialTakerTaker`)** | 同一毫秒在低价所 IOC 买进、高价所 IOC 卖出，跨所 LCM 步长对齐 + 单边失败毫秒级市价平仓回滚。 |
| **2** | **跨所一挂一吃返佣 (`SpatialMakerTaker`)** | 先在从属所挂 Post-Only 限价单省一半手续费（或享负费率返佣），成交瞬间再去主导所 IOC 补回对冲。 |
| **3** | **统一账户期现对冲吃息 (`DerivativesFundingLifecycle`)** | 买现货 + 开等量 1 倍永续空单完全抵消涨跌，稳收每 8h/4h 资金费利息；强平距离 `<15%` 自动双腿同步减仓。 |
| **4** | **有向图单所三角循环 (`AutoGraphTriangular`)** | 单交易所纯 USDT 本金，自动遍历 `USDT -> BTC -> ETH -> USDT` 交叉汇率瞬时错价，1 秒内三腿闭环回 U。 |
| **5** | **零费率搬仓与刷 VIP (`VipVolumeRebalanceAssist`)** | 趁双所价差刚好覆盖手续费（保本不亏）时免费将失衡的币和 U 重新搬平，省去链上提币费并冲刺 VIP 等级。 |
| **6** | **主从盘价格脱钩与插针狙击 (`DislocationWickSniper`)** | **专为薄流动性交易所插针/做市商撤单脱钩打造**：以 **Binance + OKX 双大所共识价（偏差 $\le 25\text{ bps}$）** 为真实标尺，捕捉单所 `1.6% ~ 12%`（`160..1200 bps`）闪崩插针或滞后错价，**强制校验目标所充提双开 + 12% 暴雷熔断顶**，抄底现货的同一毫秒在币安开出 **1 倍永续空单锁死 100% 方向风险**，待价格回归平仓获利。 |

---

## 4. 13 大核心模块源码索引

| 模块 | 源码路径 | 核心职责 |
|------|---------|---------|
| **核心协议与集群模型** | `crates/arb-types/src/` | 市场盘口 VWAP、订单模型、策略枚举（含 `Dislocation`）、分片/沙箱/压测快照结构。 |
| **分片高并发运行时内核** | `crates/arb-runtime/src/` | `InvertedSymbolIndex`、`ConflatingShardMailbox`、`StrategySandboxSupervisor`、`AsyncBatchWriter`、`RcuSnapshotBroadcaster` 与 500 币对压测器。 |
| **主从盘插针脱钩狙击引擎** | `src/strategy/dislocation.rs` | 双锚共识核验、向下插针现货抄底 + 主锚所 `1x Perp` 空单锁仓、向上插针高抛狙击。 |
| **安全金库与四级 RBAC** | `src/security/mod.rs` | `AES-256-GCM` API 密钥加密与四级岗位权限隔离。 |
| **多子账户与 UTA 中心** | `src/accounts/mod.rs` | 多子账户、UTA 统一保证金、负费率返佣、限流器与 NTP 时钟校准。 |
| **标的字典与跨所对齐器** | `src/catalog/mod.rs` | 实盘精度同步、合约乘数、最小公倍数步长对齐与现货买腿扣币 Gross-Up。 |
| **行情分级与连接分片器** | `src/subscription/mod.rs` | `BBO / L2Top5 / L2Top20 / L2Inc50` 分级、闲置自动退订与多 WS 分片。 |
| **精细规则与灰度工厂** | `src/rules/mod.rs` | 单币对路由规则矩阵、6 大策略实例与 `Shadow -> Canary -> Production` 晋升。 |
| **风控硬顶与黑天鹅护盾** | `src/risk/mod.rs` | 普通搬砖 `150 bps` 假差价拦截 vs 插针狙击四重铁律校验、稳定币脱锚熔断与单所隔离。 |
| **在途净值保护与底仓对冲** | `src/treasury/mod.rs` | 跨链提币 `Protected NAV` 防误熔断与宏观现货底仓 100% 合约空单保护。 |
