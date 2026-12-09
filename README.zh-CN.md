# ArbitrageOS v2.0 — 分布式分片高并发 CEX 量化套利系统与双门户风控平台 (Rust)

**[English](./README.md)** | **简体中文**

从零基于 **Rust Cargo 多子包工作区 (`arb-types` + `arb-runtime` + 核心引擎)**（`Tokio` 多核分片运行时 + 三大所原生 WebSocket + `rust_decimal` 十进制无损金融精度 + `aes-gcm` AES-256-GCM 密钥金库 + `rusqlite` SQLite 异步批量 WAL + `Axum` + Prometheus `/metrics`）正向设计的**生产级多交易所量化套利作战台与高并发治理后台**。

专为 **Binance、OKX、Bybit** 真实机构多子账户与 **500+ 币对 × 100+ 策略** 高并发场景打造：
- **彻底告别单体 Demo 瓶颈**：采用 **四大解耦运行平面** + **$O(1)$ FNV-1a 币对倒排索引路由（裁剪 >99% 无效扫描）** + **一致性哈希多核分片 (`1..32 Shards`)** + **洪峰背压最新行情覆盖合并 (`Latest-Tick Conflation`)** + **单策略 `catch_unwind` 崩溃沙箱隔离** + **异步批量 WAL 落盘 (`<100ns` 入队)** + **RCU 零锁共享前端快照广播**；既支持单机多核运行，也支持通过 `--role` 拆分为分布式多进程部署。
- **内置 6 大实盘级量化套利策略**（新增第 6 种 **主从盘价格脱钩与插针回归狙击策略**，以 `Binance + OKX` 双大所共识价为标尺，专门捕捉薄盘交易所 `1.6%~12%` 流动性真空大针并同步用大所 `1x` 合约空单锁死风险）。
- **Apple HIG 前后台双门户分离**：**Portal A 实时观测端 (`/desk`，9 个监控页面)** 与 **Portal B 系统管理后台 (`/admin`，14 个二级配置菜单)** 严格分离，支持中英双语一键切换与 4 级 RBAC 角色权限约束。

---

## 中英文技术文档导航

| 文档模块 | 简体中文 | English |
|----------|---------|---------|
| **项目总览 (README)** | [README.zh-CN.md](./README.zh-CN.md) | [README.md](./README.md) |
| **v2.0 多子包分片高并发架构与 6 大策略设计** | [docs/zh-CN/architecture.md](./docs/zh-CN/architecture.md) | [docs/en/architecture.md](./docs/en/architecture.md) |
| **双门户管理后台与作战台操作指南** | [docs/zh-CN/admin-guide.md](./docs/zh-CN/admin-guide.md) | [docs/en/admin-guide.md](./docs/en/admin-guide.md) |
| **REST、集群治理、WebSocket 与 Prometheus 接口参考** | [docs/zh-CN/api-reference.md](./docs/zh-CN/api-reference.md) | [docs/en/api-reference.md](./docs/en/api-reference.md) |

---

## 系统界面实拍预览 (Apple HIG 双门户控制台)

### 1. 实时观测端 (`/desk`) — 实时收益总览与运行中策略看板
![实时观测端 — 实时收益总览](./docs/assets/desk-overview.png)

### 2. 实时观测端 (`/desk`) — 多交易所实时盘口深度与永续合约资金费率对比
![实时观测端 — 实时盘口与资金费率对比](./docs/assets/desk-market-orderbooks.png)

### 3. 系统管理后台 (`/admin`) — 精细化套利币对 × 交易所账户 × 深度路由规则矩阵
![系统管理后台 — 套利币对管理](./docs/assets/admin-routing-rules.png)

### 4. 系统管理后台 (`/admin`) — 4 档行情深度分级 (`BBO` / `5档` / `20档` / `50档`) 与自动分片订阅
![系统管理后台 — 行情深度与订阅设置](./docs/assets/admin-ws-subscriptions.png)

### 5. 系统管理后台 (`/admin`) — 套利策略管理与通俗大白话「策略详解」弹窗
![系统管理后台 — 套利策略管理与策略详解弹窗](./docs/assets/admin-strategy-guide.png)

---

## ArbitrageOS v2.0 核心能力一览

### 1. 支撑 500+ 币对 × 100+ 策略的高并发分片架构 (`crates/arb-runtime`)
- **Cargo 多子包工作区解耦**：拆分为 `crates/arb-types`（零 I/O 纯协议模型）、`crates/arb-runtime`（倒排路由、合并信箱、崩溃沙箱、异步 WAL、RCU 广播器）与顶层策略执行与控制面，支持 `--role all-in-one | md-gateway | strategy-shard | oms-executor | control-plane` 单机或分布式拆分部署。
- **$O(1)$ 币对倒排索引 + 一致性哈希多核分片**：盘口变动仅精准唤醒所属分片与关联策略（500 币对 × 60 策略压测实测裁剪 **>99%** 冗余全量扫描），支持后台**零停机在线热扩缩分片 (`1~32 Shards`)**。
- **洪峰背压最新行情合并 (`ConflatingShardMailbox`)**：每秒数万条行情突发涌入时自动覆盖未消费的过期旧 Tick，内存恒定为 $O(\text{唯一币对数})$，彻底消灭队列积压延迟。
- **单策略崩溃沙箱隔离 (`std::panic::catch_unwind`)**：任一策略即使出现异常 `panic!` 或耗时超限，也会被微秒级看门狗单独隔离 (`QuarantinedPanic`) 并推送严重告警，**绝不拖垮主进程与其他健康策略**（后台内置一键注入真实 Panic 容灾演练与一键恢复）。
- **异步批量写盘 (`AsyncBatchWriter`) + RCU 零锁广播 (`RcuSnapshotBroadcaster`)**：交易热路径无任何同步磁盘 `fsync`；前端 100+ 标签页共享同一份预序列化 `Arc<String>` JSON 快照，对交易分片零锁竞争。

### 2. 六大实盘级量化套利策略（含第 6 种主从盘插针脱钩狙击）
1. **跨所现货极速搬砖 (`SpatialTakerTaker`)**：双边并发 IOC 限价吃单 + 跨所 LCM 步长对齐 + 单边失败毫秒级回滚。
2. **跨所挂单返佣搬砖 (`SpatialMakerTaker`)**：先挂 Post-Only 单省一半手续费（或享负费率返佣），成交瞬间再去另一所补货对冲。
3. **统一账户期现对冲吃息 (`DerivativesFundingLifecycle`)**：买现货 + 空等量 1 倍永续，不赌涨跌稳拿 8h/4h 资金费利息，`<15%` 强平距离自动减仓。
4. **有向图单所三角循环 (`AutoGraphTriangular`)**：单交易所纯 USDT 自动发现三币汇率闭环，1 秒内三腿换回 USDT。
5. **零提币费自动搬仓与刷 VIP (`VipVolumeRebalanceAssist`)**：趁双所保本价差免费平衡失衡库存并冲刺交易所 VIP 费率等级。
6. **主从盘价格脱钩与插针回归狙击 (`DislocationWickSniper`)**：以 **Binance + OKX 双大所共识价（偏差 $\le 25\text{ bps}$）** 为标尺，专门狙击薄流动性交易所 `1.6% ~ 12%`（`160..1200 bps`）闪崩插针或滞后脱钩；严格执行**四道铁律**（① 双大所铁锚一致、② 强制校验目标所充提双开防停提死币、③ `12%` 暴雷熔断顶防黑客增发、④ 抄底同一毫秒在币安开 `1x` 永续空单锁死 100% 方向风险）。

### 3. 深入实盘细节的工程护栏
- **跨所最小公倍数步长对齐与现货买腿扣费补齐 (`CrossVenueQuantizer`)**：未开启 BNB/OKB 抵扣时自动向上补齐现货买单量 (`Gross-Up`)，杜绝现货扣币导致的净空头敞口泄漏，并支持一键碎币归集 (`Dust Sweeper`)。
- **跨链在途资金净值保护 (`Protected NAV`) 与宏观底仓保值对冲 (`MacroInventoryHedger`)**：链上提币在途金额计入受保护总净值，绝不误触日内回撤停机；一键为现货工作底仓建立 100% 永续空单保护伞。

---

## 快速本地启动与集群部署

```bash
git clone https://github.com/dhlyf666666/cex-arbitrage-system.git
cd cex-arbitrage-system

# 1. 默认单机多核 4 平面模式启动（8 个一致性哈希策略分片，同时提供 /desk、/admin、/ws 与 /metrics）
cargo run --release -- --role all-in-one --shards 8

# 2. 也可按角色拆分为独立多进程部署（MD-Gateway / Strategy-Shard / Control-Plane）
cargo run --release -- --role strategy-shard --shards 12 --port 8082

# 3. 生产环境配置自定义 AES-256-GCM 主密钥并强制开启 RBAC 登录鉴权
ARB_MASTER_KEY="your-32-char-production-master-key" ARB_REQUIRE_LOGIN=true cargo run --release
```

### Docker Compose 单机或分布式多容器部署

```bash
cp .env.example .env
# 单节点多核模式
docker compose up --build -d

# 分布式多平面容器模式 (MD-Gateway + Strategy-Shard + Control-Plane)
docker compose --profile distributed up --build -d
```

### 运行代码规范检查与 22 项全链路工作区集成测试

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --all-targets
```

---

## 赞助与支持 (Sponsor)

如果 **ArbitrageOS** 对您的量化研究或套利基础设施有所帮助，欢迎通过 **TRON (TRC20)** 网络赞助支持本开源项目的持续演进：

- **支持网络**：`TRON (TRC20)`（仅支持 TRON 波场网络资产收款，如 `USDT-TRC20` / `TRX`）
- **收款地址**：
  ```text
  TAyjKbXhFkoiX3LfXjXXyiYJvs6tsq9uzu
  ```

<p align="left">
  <img src="./docs/assets/tron-sponsor-qr.png" alt="TRON (TRC20) 赞助收款码 — TAyjKbXhFkoiX3LfXjXXyiYJvs6tsq9uzu" width="260" />
</p>

---

## 开源协议

基于 [MIT License](./LICENSE) 开源发布。
