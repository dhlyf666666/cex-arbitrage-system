# ArbitrageOS v0.2 — 企业级 CEX 量化套利工作台与管控平台 (Rust)

**[English](./README.md)** | **简体中文**

基于 **Rust**（`Tokio` 异步运行时 + 三大所原生 WebSocket + `rust_decimal` 定点十进制金融精度 + `rusqlite` 嵌入式 SQLite WAL 数据库 + `Axum`）打造的专业级低延迟**中心化交易所（CEX）量化套利交易工作台与动态风控管控平台**。

面向 **Binance、OKX、Bybit** 实盘量化套利生命周期痛点设计，完整涵盖 **跨所头寸偏斜动态利差补偿与再平衡**、**期现套利对冲头寸全生命周期管理（建仓/盯市/资金费结算/自动与一键双腿平仓）**、**5 档 L2 深度阶梯与 $3 \times 3$ 扣费后净价差热力矩阵**、**日内最大回撤自动停机闸门**、**单腿拒单微秒级紧急回滚**、**SQLite WAL 关系型持久化**以及 **飞书 / Slack / Telegram 多渠道告警网关**。

---

## 双语技术文档导航

| 文档模块 | 简体中文 | English |
|----------|---------|---------|
| **项目总览 (README)** | [README.zh-CN.md](./README.zh-CN.md) | [README.md](./README.md) |
| **系统与量化模型架构设计** | [docs/zh-CN/architecture.md](./docs/zh-CN/architecture.md) | [docs/en/architecture.md](./docs/en/architecture.md) |
| **工作台与后台运维操作手册** | [docs/zh-CN/admin-guide.md](./docs/zh-CN/admin-guide.md) | [docs/en/admin-guide.md](./docs/en/admin-guide.md) |
| **REST、管理后台与 WebSocket 接口文档** | [docs/zh-CN/api-reference.md](./docs/zh-CN/api-reference.md) | [docs/en/api-reference.md](./docs/en/api-reference.md) |

---

## 核心企业级特性 (v0.2)

### 1. 六大专业量化工作台模块（左侧导航栏架构 · 支持 `中文 / EN` 一键切换）
1. **套利执行总览 (Execution Desk)**：实时追踪净已实现收益、**胜率 (Win Rate)**、**盈亏比 (Profit Factor)**、**最大回撤 vs 日内止损线**、**价差捕获效率 (Realized / Expected %)**、微秒级派单延迟、实时机会扫描队列，以及支持按策略/状态筛选并导出 CSV 的 **SQLite 原子成交与回滚台账**。
2. **L2 深度与价差台 (L2 Depth & Spread Matrix)**：三所并排 **5 档 L2 买卖盘深度阶梯（含流动性体积条）**、不同订单规模（`$1k ~ $25k`）的 **VWAP 滑点冲击实时测算器**，以及 **$3 \times 3$ 跨所扣费后净可执行价差矩阵**。
3. **期现持仓与跨所平衡 (Hedged Positions & Inventory Rebalancer)**：
   - **期现对冲头寸全生命周期管理 ([`PositionManager`](src/positions/mod.rs))**：建仓后自动追踪 `现货多头 + 永续空头` 组合，实时盯市基差浮动盈亏与最新年化 APR，支持 **8h 资金费收益入账结算**、当资金费率衰减低于 `auto_exit_annualized_yield_pct` 时**自动双腿平仓退出**，以及操作员**一键双腿平仓赎回（Unwind）**。
   - **跨所资产偏斜监控与动态利差补偿 ([`InventoryRebalancer`](src/positions/mod.rs))**：实时可视化 `USDT / BTC / ETH / SOL` 在三家交易所的分布占比，自动生成跨所资金再平衡划转方案；同时将**头寸偏斜因子 (`inventory_skew_bias_bps`)** 实时注入跨所套利引擎——对能自然帮账户恢复跨所平衡的反向套利路径自动降低门槛，无需频繁链上提币即可自动纠偏头寸！
4. **策略引擎参数中心 (Strategy Engine Config)**：零重启热更新跨所价差（含最小 L2 深度覆盖倍数 `min_depth_coverage_ratio` 与偏斜补偿因子）、期现生命周期参数及自定义三角套利闭环路由。
5. **风控合规与告警网关 (Risk Guard & Webhooks)**：事前风控校验 + **日内最大回撤自动熔断停机 (`max_daily_drawdown_usd`)** + 连续异常熔断器 + 分级告警中心（`INFO / WARNING / CRITICAL`），支持异步推送到 **飞书机器人、Slack 与 Telegram**。
6. **交易所网关与运维 (Gateways, Vault & SQLite Ops)**：顶栏常驻分交易所实时连接状态与心跳延迟监控、VIP 费率与节点配置、**内存脱敏 API 密钥保险箱**、**嵌入式 SQLite WAL 数据库 (`data/arbitrage.db`)**、`runtime_config.toml` 配置快照热导入、不可篡改审计日志，以及独立隔离的 **QA 故障注入与回滚演练沙盒**。

---

## 快速启动

```bash
git clone https://github.com/dhlyf666666/cex-arbitrage-system.git
cd cex-arbitrage-system

# 本地启动工作台（默认 Paper 模拟撮合 + Hybrid 真实优先 WebSocket 行情）
cargo run --release

# 强制 100% 纯真实交易所原生 WebSocket 行情（0% 模拟器降级）
cargo run --release -- --feed live --mode paper

# 开启管理后台 Bearer Token 鉴权保护
ARB_ADMIN_TOKEN="your-strong-secret" cargo run --release
```

### Docker Compose 一键生产部署

```bash
cp .env.example .env
docker compose up --build -d
```

### 运行代码检查与全量集成测试

```bash
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo test --all-targets
```

---

## 开源协议

基于 [MIT License](./LICENSE) 开源发布。
