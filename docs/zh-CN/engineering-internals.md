# ArbitrageOS v4.0 — 底层系统工程与 Rust 高频低延迟技术细节详解

**[English](../en/engineering-internals.md)** | **简体中文**

本文档从**后端与低延迟系统工程视角**出发，拆解 ArbitrageOS 如何在 Rust 中实现 **节点内 `~0.1 µs` 内存派发、500+ 币对突发洪峰不排队、单策略 Panic 崩溃不连坐、云数据库 I/O 零阻塞交易热路径，以及跨机房分布式节点防脑裂** 的十大底层技术机制。

---

## 一、节点内 4 平面解耦内存与并发模型（4-Plane Actor Runtime）

交易热路径（Plane 1 -> Plane 2 -> Plane 3）全程**零磁盘 I/O、零数据库访问、零全局大锁**：

```mermaid
flowchart LR
    subgraph Plane1["1. 行情接入平面 (MD-Gateway)"]
        WS["多交易所原生 WS 分片连接池\n(每连接限流 / 单帧≤10币对分批)"]
        Store["MarketStore 无锁盘口库\nDashMap + Arc COW 不可变快照"]
        Router["O(1) FNV-1a 倒排路由表\n按基础币 (BTC/ETH) 亲和性分片"]
        WS -->|"解析完原子替换 Arc 指针"| Store
        WS -->|"传入币对名"| Router
    end

    subgraph Plane2["2. 多核分片计算平面 (Strategy Shards)"]
        MB0["Shard 0 合并信箱\nConflatingMailbox (VecDeque + HashSet)"]
        MB1["Shard 1..N 合并信箱\n突发 50 帧自动折叠为最新 1 帧"]
        SB["策略故障隔离沙箱\ncatch_unwind + 8000µs SLA 熔断"]
        Router -->|"O(1) 投递脏币对"| MB0 & MB1
        MB0 & MB1 -->|"唤醒专属协程读取最新 Arc 盘口"| SB
    end

    subgraph Plane3["3. 并发执行与风控平面 (OMS Executor)"]
        Quant["LCM 公倍数步长对齐 & 扣币补量"]
        Risk["7 道纯内存原子风控闸门"]
        Coord["tokio::join! 双腿并发 REST/WS 发单\n单腿失败毫秒级自动反向回滚"]
        SB --> Quant --> Risk --> Coord
    end

    subgraph Plane4["4. 异步落库与观测广播平面 (Cold Plane)"]
        WAL["AsyncBatchWriter (<100ns try_send)\n后台微批攒单刷入 PostgreSQL/MySQL/SQLite"]
        RCU["RcuSnapshotBroadcaster\nwatch::Sender<Arc<String>> 零锁百人围观"]
        Coord -.->|"try_send 不阻塞热路径"| WAL
        Store -.->|"后台定时预序列化 1 份 JSON"| RCU
    end
```

---

## 二、十大核心底层技术实现拆解

### 1. 栈上 128-bit 定点数 `rust_decimal::Decimal`（全系统禁用 `f64`）
- **原因**：IEEE-754 二进制浮点数 `f64` 存在 `0.1 + 0.2 = 0.30000000000000004` 精度漂移，做 `raw_qty / qty_step` 取整时极易出现 `2.9999999999999996 -> floor() = 2` 导致双边对冲数量错位或交易所 `LOT_SIZE` 拒单。
- **底层实现**：全链路使用 16 字节 `Copy` 栈结构体 `Decimal`（96-bit 整数尾数 + 符号位 + `0..28` 十进制指数），CPU 寄存器内运算、**零堆内存分配（Zero Heap Allocation）**，无 GC 停顿且十进制精度 100% 精确。

### 2. 无锁并发盘口库：`DashMap` 哈希桶分片 + `Arc<OrderBookSnapshot>` 写时复制（COW）
- **源码**：`src/market/store.rs`
- **痛点**：全局 `RwLock<HashMap<...>>` 在每秒数千包 WS 更新下会发生严重的写锁抢占，卡死所有策略读线程。
- **解法**：
  1. 外层 `DashMap` 拆分为数十个细粒度读写锁哈希桶，不同交易所/币对并发写入互不干扰；
  2. 内层存不可变的 `Arc<OrderBookSnapshot>`：WS 线程在锁外构造好新快照，进桶仅做一次 8 字节指针替换；策略线程 `get_book()` 进桶仅执行一次 `Arc::clone`（原子引用计数 `+1`，约 `5~10 ns`）即刻释放桶锁，随后在完全无锁状态下扫 20 档盘口算 VWAP。

### 3. `O(1)` 64-bit `FNV-1a` 倒排索引与基础币亲和性分片（`InvertedSymbolIndex`）
- **源码**：`crates/arb-runtime/src/index.rs`
- **三项优化**：
  1. **手写无分支 64-bit `FNV-1a` 确定性哈希**（`0xcbf29ce484222325`）：比标准库防碰撞随机种子 SipHash 更快，且跨节点、跨进程路由结果严格一致；
  2. **按基础币（Base Asset）提取分区键**：`ETH/USDT` 与 `ETH/BTC` 均提取 `"ETH"` 计算分片号，确保同一币种的现货、永续、交叉盘落在同一个 CPU 分片，最大化 CPU L1/L2 Cache 命中率；
  3. **RCU 倒排表（`Arc<RwLock<Arc<DispatchTableInner>>>`）**：`O(1)` 查出该币关联的策略 ID 与三角环路下标，剪枝掉 **95% ~ 99.8%** 的无效全表遍历；配置变更时锁外重建整表并原子替换指针。

### 4. 高波动防积压核心：`ConflatingShardMailbox`（最新帧自动折叠合并信箱）
- **源码**：`crates/arb-runtime/src/mailbox.rs`
- **痛点**：插针暴跌时单币对 2ms 内涌入 50 个深度包，普通 FIFO 队列会积压 49 个旧包，导致策略算完前面旧包时发出的单子全部基于过期价格。
- **解法**：每个分片信箱组合 `VecDeque<String> (公平唤醒序)` + `HashSet<String> (O(1) 脏标记去重)` + `tokio::sync::Notify`：
  - 若 `"BTC/USDT"` 已在信箱等候消费（`dirty.contains == true`），后续 49 次更新只递增 `conflated_ticks` 原子计数器并立即返回（`< 30 ns`）；
  - 分片协程被唤醒后直接去 `MarketStore` 读取最新的第 50 帧盘口一步算完，中间 48 帧旧数据被零成本折叠跳过，队列深度严格 `O(N_symbols)` 有界。

### 5. 进程内故障隔离沙箱：`catch_unwind` + 微秒级 SLA 超时熔断（`StrategySandboxSupervisor`）
- **源码**：`crates/arb-runtime/src/sandbox.rs`
- 同进程多线程通信延迟仅 `~0.1 µs`（比拆微服务走网络 RPC 快 1000 倍），同时通过双层沙箱实现微服务级故障隔离：
  1. **`std::panic::catch_unwind` 异常隔离**：单个策略算术溢出或越界 `panic!` 时，栈展开在沙箱边界被捕获，仅将该策略置为 `QuarantinedPanic` 停跑，同进程其余策略 **0 中断继续运行**；
  2. **微秒级 SLA 熔断**：单次计算超过 `8,000 µs` 预算连续 3 次标记 `ThrottledSla`，连续 8 次自动隔离为 `QuarantinedLatencySla`，防止慢策略拖垮分片。

### 6. `< 100 ns` 异步微批写盘管线：`AsyncBatchWriter` 与无锁 CAS 遥测
- **源码**：`crates/arb-runtime/src/wal_pipeline.rs`
- 交易热路径仅调用有界通道 `tx.try_send(op)`（`< 100 ns` 纯内存入队，绝不 `.await` 磁盘/网络）；
- 后台协程使用 `tokio::select!` + `while let Ok(next) = rx.try_recv()` 贪婪抽干积压消息，打包进单个数据库事务（`BEGIN ... COMMIT`）批量落库，并用 `AtomicUsize::try_update`（CPU `cmpxchg`）维护无锁队列深度指标。

### 7. 百人并发盯盘零锁扇出：`RcuSnapshotBroadcaster`
- **源码**：`crates/arb-runtime/src/wal_pipeline.rs` · `cex-arbitrage-desk-api/src/rcu.rs`
- 后台独立任务定时只做 **1 次** JSON 序列化生成 `Arc<String>`，经 `tokio::sync::watch` 广播指针；100 个 WebSocket 浏览器连接各自只克隆 8 字节 `Arc` 指针直写 Socket，对交易分片 **0 锁竞争、0 重复序列化**。

### 8. 云数据库（PostgreSQL / MySQL）双 Tokio Runtime 死锁隔离与零停机热切换
- **源码**：`src/persistence/cloud_sql.rs` · `src/persistence/mod.rs`
- **`CloudSqlPool` 专属后台 Runtime + `BackgroundRuntime` RAII 非阻塞回收**：字段声明顺序严格保证 `PgPool/MySqlPool` 先于 `Runtime` 析构，`Drop` 中调用 `rt.shutdown_background()` 杜绝 Tokio 嵌套析构 panic；
- **`run_on_db_runtime` 线程桥接**：自动检测当前是否处于主 Tokio 异步工作线程，若是则通过 `std::thread::scope` 零拷贝切入受控 OS 线程执行 `db_rt.block_on(...)`，彻底根治 `"Cannot start a runtime from within a runtime"`；
- **云厂商 DSN 自动净化与在线热迁移**：原生兼容 Supabase PgBouncer `:6543`（自动 `statement_cache_capacity(0)`）与 TiDB Cloud Serverless TLS（`sslaccept=strict -> VERIFY_IDENTITY`），支持管理后台一键在线热切换并全量同步 9 张核心表。

### 9. 分布式节点防脑裂围栏协议（Monotonic `lease_epoch` + 本地 TTL 自治驻车）
- **源码**：`cex-arbitrage-worker/src/agent/lease_fencer.rs` · `src/fleet/mod.rs`
- **双向防脑裂闭环**：
  1. Worker 本地 `LeaseFencer` 检查硬件时间：一旦失联超过 `lease_ttl_ms (10s)` 未续租，无需外部指令自动置位 `fenced_safe_hold = true` 紧急驻车停单；
  2. 管控中心故障转移时将 `lease_epoch` 严格单调 `+1`；失联旧节点恢复后携带过期 `epoch` 上报会被 `HTTP 409 (stale_lease_fenced = true)` 立即围栏拦截。
- **RTT 延迟亲和调度 + 风控额度动态切片（`NodeRiskQuota`）**：自动把策略调度到离主交易所实测 RTT 最低的机房节点，并将全局敞口/日回撤额度动态切分给各在线节点。

### 10. 四大交易所原生低延迟协议栈与三级密码学防线
- **手写零 SDK 原生签名与订阅治理**：原生实现 Binance（Hex HMAC）、OKX V5（ISO8601 Base64 HMAC + Passphrase）、Bybit V5（单帧 ≤ 10 topics 自动拆帧 + 超限连接分裂）与 AstralX OpenAPI V10（参数 ASCII 字典序拼接 Hex HMAC + `1=Ask, 2=Bid` 盘口映射 + 合约乘数换算）；
- **三级安全防护**：API 私钥 **`AES-256-GCM` AEAD 加密落库** + 登录会话 **128-bit 盐 10,000 轮 `PBKDF2-HMAC-SHA256` 常量时间校验** + 只读观测端 `cex-arbitrage-desk-api` **独立仓库零核心引擎依赖的二进制级物理隔离**。
