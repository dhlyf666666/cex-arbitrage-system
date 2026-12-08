# CEX 套利交易与后台配置管理平台 (Rust)

**[English](./README.md)** | **简体中文**

基于 **Rust**（`Tokio` 异步高并发 + 原生 WebSocket + `rust_decimal` 精确金融计算 + `Axum`）从 0 构建的企业级低延迟**中心化交易所（CEX）套利交易与动态配置管理平台**。

系统采用完整的**前台实时监控终端 + 后台参数与运维管理控制台**架构（内置 **中文 / EN** 一键双语切换），所有策略参数、交易所费率与连接地址、实时行情源模式、实盘 API 密钥保险箱、风控熔断规则以及账户资金均支持通过后台动态修改、**毫秒级无重启热更新（Hot-Reload）**并自动持久化落盘。

---

## 双语文档导航

| 文档模块 | 简体中文 | English |
|----------|---------|---------|
| **项目总览 (README)** | [README.zh-CN.md](./README.zh-CN.md) | [README.md](./README.md) |
| **系统与前后台架构设计** | [docs/zh-CN/architecture.md](./docs/zh-CN/architecture.md) | [docs/en/architecture.md](./docs/en/architecture.md) |
| **后台管理与运维操作手册** | [docs/zh-CN/admin-guide.md](./docs/zh-CN/admin-guide.md) | [docs/en/admin-guide.md](./docs/en/admin-guide.md) |
| **REST、管理后台与 WebSocket 接口文档** | [docs/zh-CN/api-reference.md](./docs/zh-CN/api-reference.md) | [docs/en/api-reference.md](./docs/en/api-reference.md) |

---

## 核心产品特性

### 1. 完整的前后台一体化管理平台（五大核心视图 + 中英双语切换）
1. **实时监控大盘 (Live Trading Terminal)**：实时展示净收益 PnL、成交与回滚统计、微秒级派单延迟、跨所现货 L2 盘口矩阵（明确区分 `LIVE` 真实推送与 `SIM` 仿真标签）、期现资金费率与基差表、SVG 累计收益曲线、多所资金持仓、多腿成交与紧急回滚审计表，以及一键仿真注入实验台。
2. **策略参数配置后台 (Strategy Config Admin)**：可视化动态修改跨所价差、期现资金费率、单所三角套利三大策略的最小净利差阈值、单笔目标名义金额、滑点缓冲、监控交易对，并支持**动态增删自定义三角套利闭环路径**。
3. **交易所、行情源与密钥后台 (Venues, Feeds & API Key Vault)**：
   - 动态启停 **Binance / OKX / Bybit**，在线调整现货 Maker/Taker 与永续 Taker 费率及 WS/REST 节点地址；
   - 在线热切换行情源模式（`live` 纯真实 WebSocket 0% Mock / `hybrid_auto` 混合容灾 / `simulated` 离线仿真）；
   - 在线切换 `paper`（模拟撮合）与 `live`（实盘下单，内置安全门禁：未配置有效 API Key 时禁止切入实盘）；
   - **内存加密托管密钥保险箱**：支持后台录入/更新 API Key、Secret 与 Passphrase，查询接口仅回显脱敏掩码（如 `ak_****789`），杜绝明文泄露。
4. **风控规则与账户资金后台 (Risk Rules & Portfolio Admin)**：动态调整单笔最大金额、总衍生品敞口上限、盘口最大允许延迟、连续异常自动熔断阈值、同路径冷却窗口；支持单独调拨或一键重置模拟盘多交易所资金、清空收益统计及导出 **CSV 历史成交台账**。
5. **配置持久化与审计日志 (Config Persistence & Audit Trail)**：支持 `X-Admin-Token` 后台鉴权令牌、在线查看与热导入整份 `data/runtime_config.toml` 配置快照、一键恢复出厂默认配置（`config/default.toml`），并通过 `data/audit_log.jsonl` 完整记录每一次后台参数变更的版本号与审计摘要。

### 2. 零重启热更新配置平面 (`ConfigManager`)
- 后端通过带版本号（`CFG v1, v2...`）的读写锁配置中心 [`ConfigManager`](file:///home/antigravity/dhlyf666666/cex-arbitrage-system/src/persistence/mod.rs) 驱动全链路组件。
- 在后台点击保存后，严格校验参数合法性 -> 原子更新内存 -> 自动写入 `data/runtime_config.toml`（重启不丢失）-> 下一毫秒行情 Tick 立即按新参数评估与风控。

### 3. 多策略量化核心与单腿失败紧急回滚
- 全程使用 `rust_decimal::Decimal` 进行 5 档 L2 深度 VWAP 穿透定价与手续费精算。
- **跨所并发派单与单腿失败自动回滚（Emergency Rollback Unwind）**：使用 `tokio::join!` 并发发送双腿订单；一旦发生单边成交而另一边拒单或超时，`ExecutionCoordinator` 立即在已成交交易所发出反向市价平仓单将敞口归零，并在连续异常达到阈值时自动拉闸熔断。

---

## 前后台整体架构图

```mermaid
flowchart TB
    subgraph WebUI["双语 Web 前端与管理后台 (中文 / EN)"]
        V1["1. 实时交易监控大盘 (/ws)"]
        V2["2. 策略参数配置后台"]
        V3["3. 交易所、行情源与密钥保险箱"]
        V4["4. 风控规则与账户资金管理"]
        V5["5. TOML 配置持久化与变更审计"]
    end

    subgraph BackendAPI["Axum 后端服务与 Admin Control Plane"]
        PUB["公共监控接口 (/api/state, /api/health, /ws)"]
        ADM["受保护管理接口 (/api/admin/* + Token 鉴权)"]
    end

    subgraph ControlState["动态配置热更新与持久化层"]
        CM["ConfigManager (版本化内存热配置 + runtime_config.toml)"]
        CV["CredentialVault (脱敏内存密钥保险箱)"]
        AS["AuditStore (audit_log.jsonl & executions.jsonl)"]
    end

    subgraph QuantCore["Rust Tokio 低延迟量化交易核心"]
        MS["无锁并发 MarketStore (Binance / OKX / Bybit 原生 WS)"]
        SE["StrategyEngine (跨所价差 / 期现费率 / 三角套利)"]
        RE["RiskEngine (事前风控校验 & 自动熔断器)"]
        EC["ExecutionCoordinator (双腿并发 & 单腿失败紧急回滚)"]
        DE["DynamicModeExecutor (Paper 模拟撮合 <-> Live HMAC-SHA256 实盘)"]
    end

    V1 <--> PUB
    V2 & V3 & V4 & V5 <--> ADM
    ADM --> CM & CV & AS
    CM --> SE & RE & DE
    CV --> DE
    MS --> SE --> RE --> EC --> DE
    EC --> AS
    MS & RE & EC --> PUB
```

---

## 快速开始

### 环境要求
- **Rust 1.85+**（`cargo`, `rustc`）或 **Docker**（`docker compose`）

### 1. 本地编译启动

```bash
git clone https://github.com/dhlyf666666/cex-arbitrage-system.git
cd cex-arbitrage-system

# 默认启动：模拟盘撮合 + 混合实时 WebSocket 行情（端口 8080）
cargo run --release
```

强制纯真实交易所行情模式（100% 原生 WebSocket，0% Mock）：

```bash
cargo run --release -- --feed live --mode paper
```

开启管理后台 Token 鉴权保护：

```bash
ARB_ADMIN_TOKEN="your-strong-admin-token" cargo run --release
```

### 2. Docker Compose 一键部署

```bash
cp .env.example .env
docker compose up --build -d
```

### 3. 运行格式化、静态检查与自动化测试套件

```bash
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo test --all-targets
```

---

## 实盘上线安全清单

1. 先在 `execution_mode = "paper"` + `--feed live` 纯真实行情下观察策略净利差与滑点表现，确认无误后再切入实盘。
2. 交易所 API Key **仅开启现货/合约交易权限**（严禁开启提币权限），并绑定服务器固定 IP 白名单。
3. 公网或团队环境部署时务必设置 `ARB_ADMIN_TOKEN` 保护后台配置变更接口。
4. 初期在后台风控页面将单笔限额设为较小金额（如 `max_order_notional_usd = "100"`，`max_consecutive_failures = 2`）。

---

## 开源协议

基于 [MIT License](./LICENSE) 开源发布。
