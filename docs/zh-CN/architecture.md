# ArbitrageOS v1.0 — 系统与 12 域量化工程架构设计

**[English](../en/architecture.md)** | **简体中文**

## 1. 设计哲学：为什么商业级套利软件绝不是简单的“双边下单脚本”

市面上绝大多数开源套利 Demo 只做了“读买一卖一 → 发两笔市价单”，一旦投入实盘就会遭遇：**合约张数乘数不对齐拒单**、**现货买单扣币导致净空头敞口持续泄漏**、**全量订阅 L2 触发交易所断流封 IP**、**某所暂停充提形成 300bps 孤岛假价差把本金套死**，以及**跨所提币在途期间净值骤降误触日回撤止损**。

**ArbitrageOS v1.0** 通过 12 个高内聚 Rust 领域引擎与 **前后台双门户架构 (`/desk` + `/admin`)** 系统性解决了上述全部实盘痛点：

| 核心领域模块 | 源码路径 | 关键量化与工程职责 |
|-------------|---------|------------------|
| **安全金库与四级 RBAC** | `src/security/mod.rs` | `AES-256-GCM` 认证加密存储 API 私钥 (`ARB_MASTER_KEY`)，前端全程脱敏；`Viewer` / `QuantOperator` / `RiskOfficer` / `SuperAdmin` 四级权限隔离。 |
| **多交易所多子账户中心** | `src/accounts/mod.rs` | 支持同一交易所挂载多个子账户、区分 `ClassicSplit` 经典分仓与 **UTA 统一交易账户**、支持负数 Maker 返佣费率、预留 `15%` 应急平仓额度的令牌桶限流器，以及 **NTP 服务器时钟偏移自动校准**。 |
| **标的字典与跨所对齐器** | `src/catalog/mod.rs` | 一键同步 OKX V5 / Binance 真实 `TickSize / LotSize`、合约面值乘数 (`ctVal`)、`1h/4h/8h` 动态资费周期、多公链费率/开关路由表、最小公倍数步长对齐与 **现货买腿 Base 扣费自动向上补齐 (Gross-Up)**。 |
| **行情分级与连接分片器** | `src/subscription/mod.rs` | 支持 `BBO` / `L2Top5` / `L2Top20` / `L2Incremental50` 四档深度与推送频率配置；未引用币对自动退订，严格遵守 Bybit 单帧 `<=10` 限制并自动拆分多条 WebSocket 连接分片。 |
| **精细规则与灰度策略工厂** | `src/rules/mod.rs` | 单币对 × 允许子账户 × 单向禁行 × 专属深度规则矩阵；5 大策略原型；`Backtest -> ShadowPaper (影子跟盘) -> CanaryLive ($250小额灰度) -> ProductionLive` 四阶晋升闭环。 |
| **OMS 碎股归集与收益瀑布** | `src/oms/mod.rs` | 精度尾差账本与一键归集 (`Dust Sweeper`)；将净收益精确拆解为毛价差、资费收息、Maker 返佣、基差回归、Taker 费、滑点与回滚摩擦。 |
| **跨链在途保护与宏观对冲** | `src/treasury/mod.rs` | **在途资金受保护净值 (`Protected NAV`)** 防止提币误触熔断；**宏观现货底仓 Beta 永续空头保护伞**；本地与交易所账本一致性对账。 |
| **延迟回测与 Alpha 衰减** | `src/backtest/mod.rs` | 信号触发后 **50ms / 150ms** 真实盘口存活率异步实测 + 事件驱动网络 RTT 延迟衰减回放回测器。 |
| **风控总监硬顶与黑天鹅盾牌** | `src/risk/mod.rs` | `RiskOfficer` 最高硬顶约束 + 5 重主动防御护盾（充提暂停假价差拦截、稳定币脱锚熔断、剧烈波动撤单、单所故障隔离舱、永续 `<15%` 强平距离自动减仓）。 |
| **持久化与配置版本回滚** | `src/persistence/mod.rs` | SQLite WAL 嵌入式持久化（含 `config_versions` 历史快照表），支持任意历史版本**一键热回滚**。 |
