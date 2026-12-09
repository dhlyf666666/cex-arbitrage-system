# ArbitrageOS v1.0 — 商业级双门户 CEX 量化套利系统与风控管控平台 (Rust)

**[English](./README.md)** | **简体中文**

从零基于 **Rust**（`Tokio` 异步运行时 + 三大所原生 WebSocket + `rust_decimal` 十进制无损金融精度 + `aes-gcm` AES-256-GCM 密钥金库 + `rusqlite` SQLite WAL + `Axum` + Prometheus `/metrics`）正向设计的**商业级多交易所量化套利作战台与独立管理后台**。

专为 **Binance、OKX、Bybit** 真实机构多子账户量化运营打造，彻底告别“前后台混杂的 Demo 工具”，遵循 **Apple HIG 视觉规范**实现 **Portal A 实时观测端 (`/desk`，4 大分类 8 个监控页面)** 与 **Portal B 系统管理后台 (`/admin`，6 大分类 13 个二级配置菜单)** 严格分离、**4 级 RBAC 角色权限隔离**、**精细到单币对 × 子账户 × 方向 × 订阅深度的路由规则矩阵**、**WebSocket 动态连接分片与闲置退订治理**，以及 **12 大实盘级量化工程护栏**。

---

## 中英文技术文档导航

| 文档模块 | 简体中文 | English |
|----------|---------|---------|
| **项目总览 (README)** | [README.zh-CN.md](./README.zh-CN.md) | [README.md](./README.md) |
| **系统与 12 域量化工程架构** | [docs/zh-CN/architecture.md](./docs/zh-CN/architecture.md) | [docs/en/architecture.md](./docs/en/architecture.md) |
| **双门户管理后台与作战台操作指南** | [docs/zh-CN/admin-guide.md](./docs/zh-CN/admin-guide.md) | [docs/en/admin-guide.md](./docs/en/admin-guide.md) |
| **REST、RBAC 后台、WebSocket 与 Prometheus 接口参考** | [docs/zh-CN/api-reference.md](./docs/zh-CN/api-reference.md) | [docs/en/api-reference.md](./docs/en/api-reference.md) |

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

### 5. 系统管理后台 (`/admin`) — 套利策略管理与通俗「策略详解」弹窗
![系统管理后台 — 套利策略管理与策略详解弹窗](./docs/assets/admin-strategy-guide.png)

---

## 商业级核心能力一览 (ArbitrageOS v1.0)

### 1. 前后台双门户彻底分离 + 四级 RBAC 权限约束 (`中文 / EN`)
- **Portal A — 实时观测端 (`/desk`，4 大分类 8 个高频监控页面)**：
  1. **实时作战大盘**：受保护总净值（含跨链在途资金）、累计净收益、50ms 信号存活率、SVG 收益曲线、策略灰度实例矩阵与演练注入台；
  2. **多档行情与 WS 连接分片拓扑**：实时盘口深度与 WebSocket 分片连接池、带宽节省比例；
  3. **衍生品对冲与强平监控**：UTA 期现对冲头寸的杠杆率、保证金率、**距强平距离 (`<15%` 自动双腿减仓)**、**1~5 格 ADL 自动减仓指示灯**、回本周期天数与 `4h/8h` 动态资费结算；
  4. **订单簿记与碎股归集**：SQLite 成交/回滚审计流水、**碎股尾差一键归集 (`Dust Sweeper`)**、有向图自动发现三角套利闭环；
  5. **收益瀑布归因与 Alpha 衰减实测**：将净收益拆解为 `+毛价差 +资费收息 +Maker返佣 +基差回归 -Taker费 -滑点损耗 -回滚摩擦`，并实测信号触发后 **50ms / 150ms** 盘口残余价差；
  6. **5 重黑天鹅主动防御盾牌与告警中心**。
- **Portal B — 独立系统配置与风控管理后台 (`/admin`，6 大分类 13 个二级配置页面)**：
  1. **三步开箱向导与策略模板广场**（4 套机构预设模板一键挂载）；
  2. **多交易所多子账户与 AES-256-GCM 加密金库**（支持 `ClassicSplit` 分仓与 **UTA 统一交易账户**、负数 Maker 返佣、服务器 **NTP 时钟偏移自动诊断**）；
  3. **标的精度字典、合约面值乘数与充提健康中心**（一键从 OKX V5 / Binance REST 同步真实 `TickSize / LotSize`）；
  4. **精细化币对 × 账户 × 方向禁行 × 深度覆盖规则矩阵**；
  5. **行情订阅深度分级 (`BBO` / `L2Top5` / `L2Top20` / `L2Incremental50`) 与连接自动分片治理器**；
  6. **多策略实例工厂与四阶灰度晋升 (`Backtest -> ShadowPaper 影子跟盘 -> CanaryLive 小额灰度 -> ProductionLive 正式实盘`)**；
  7. **跨链最优公链路由、在途资金净值保护 (`Protected NAV`) 与宏观现货底仓 Beta 永续对冲器**；
  8. **事件驱动网络延迟衰减回测实验室与风控总监最高硬顶 (`MasterRiskCeiling`)**；
  9. **RBAC 用户角色、配置历史快照一键版本回滚与 SQLite 审计日志**。

### 2. 深入实盘细节的 12 大工程护栏
- **跨所最小公倍数步长对齐与现货买腿扣费补齐 (`CrossVenueQuantizer`)**：自动对齐现货精度（如 `0.00001 BTC`）与合约张数乘数（如 OKX `0.01 BTC/张`）；当未开启 BNB/OKB 抵扣时自动**向上补齐现货买单量 (Gross-Up)**，彻底杜绝因现货扣币导致两边头寸不平的净敞口泄漏！
- **跨链在途资金净值保护 (`Protected NAV`)**：跨所提币平衡库存期间，链上在途金额自动计入受保护总净值，**绝不会因提币划出误触“日内最大回撤熔断”**；同时自动避开单端维护公链（如 Bybit 维护中的 Solana），优选最低费率开放公链（`Arbitrum One` \$0.10 < `TRC20` \$1.00）。
- **宏观现货底仓 Beta 永续空头保护伞 (`MacroInventoryHedger`)**：一键为跨所搬砖铺设的 `BTC / ETH / SOL` 现货工作底仓建立 100% 等额永续空单对冲，彻底消除币价单边暴跌带来的底仓净值回撤。
- **5 重黑天鹅护盾**：① **暂停充提孤岛假价差陷阱拦截**（校验充提状态 + `150 bps` 理性价差上限）；② **稳定币汇率脱锚熔断**（BBO 实时盯盘 `USDC/USDT` 与 `FDUSD/USDT`，偏离 `>35 bps` 秒级停机）；③ **剧烈波动毒性保护**；④ **单交易所故障隔离舱**（仅隔离故障所，其余健康所继续交易）；⑤ **永续强平距离自动减仓 (`<15%`)**。

---

## 快速本地启动与部署

```bash
git clone https://github.com/dhlyf666666/cex-arbitrage-system.git
cd cex-arbitrage-system

# 启动系统（同时提供 /desk 交易作战台、/admin 管理后台、/ws 实时流与 /metrics 监控指标）
cargo run --release

# 生产环境配置自定义 AES-256-GCM 主密钥并强制开启 RBAC 登录鉴权
ARB_MASTER_KEY="your-32-char-production-master-key" ARB_REQUIRE_LOGIN=true cargo run --release
```

### Docker Compose 容器化部署

```bash
cp .env.example .env
docker compose up --build -d
```

### 运行代码规范检查与 19 项全链路集成测试

```bash
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo test --all-targets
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
