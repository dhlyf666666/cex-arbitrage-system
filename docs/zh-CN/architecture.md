# 系统架构与量化模型设计

**[English](../en/architecture.md)** | **简体中文**

---

## 1. 前后台分层与四大核心平面架构

系统将高频低延迟交易数据流与后台配置管控流彻底解耦，划分为四大核心平面：

1. **实时行情接入平面 (`src/market/`)**
   - 基于 `tokio-tungstenite` + `rustls` 的原生异步 WebSocket 任务，直连 **Binance**（现货与合约 `@depth5@100ms`、`@markPrice@1s`）、**OKX V5**（`books5`、`funding-rate`，自动处理永续合约面值 `ctVal` 折算）与 **Bybit V5**（`orderbook.50` 增量 `BTreeMap` 与 `tickers`）。
   - [`MarketStore`](../../src/market/store.rs) 使用无锁并发 `DashMap` 存储最新快照，并通过 `tokio::sync::broadcast` 微秒级广播盘口变更事件。
2. **多策略扫描与事前风控平面 (`src/strategy/`, `src/risk/`)**
   - 全链路采用 `rust_decimal::Decimal` 定点十进制运算，彻底消除 `f64` 浮点金额误差。
   - 每次盘口聚合事件触发跨所现货价差、期现资金费率、单所三角闭环三大策略扫描。
   - `RiskEngine` 在派单前依次校验：熔断器开关、同路径防重冷却时间、单笔名义金额上限、总衍生品敞口上限、所有腿盘口新鲜度（`max_book_staleness_ms`）以及多交易所可用余额/保证金。
3. **原子执行与单腿失败回滚平面 (`src/execution/`)**
   - `DynamicModeExecutor` 根据运行时配置动态路由至 `PaperExecutor`（基于真实 L2 盘口深度 VWAP 撮合与虚拟钱包结算）或 `LiveRestExecutor`（支持 Binance / OKX V5 / Bybit V5 `HMAC-SHA256` 签名的实盘下单器）。
   - `ExecutionCoordinator` 对双腿套利采用 `tokio::join!` 并发微秒级派单；若发生**单腿成交而对手腿失败/超时**，立即在已成交交易所发出反向市价平仓单（Emergency Rollback Unwind），将方向性敞口归零。
4. **管理后台热更新与持久化平面 (`src/persistence/`, `src/web/`)**
   - `ConfigManager` 维护带递增版本号（`config_version`）的 `RwLock<SystemConfig>`，每次后台变更在完成合法性校验后原子更新内存并自动落盘至 `data/runtime_config.toml`。
   - `CredentialVault` 在内存中安全托管 API 密钥，前端查询接口仅返回脱敏掩码（如 `ak_****789`）。
   - `AuditStore` 将所有后台配置修改与历史成交以追加（Append-Only）方式持久化至 `data/audit_log.jsonl` 与 `data/executions.jsonl`。

---

## 2. 三大套利策略数学模型

### 2.1 跨交易所现货价差套利 (Spatial Arbitrage)
给定目标投入金额 $Q_0$，在买入所 $E_{\text{buy}}$ 穿透 L2 卖盘获得成交均价 $P_{\text{buy,vwap}}$ 与数量 $q$，在卖出所 $E_{\text{sell}}$ 穿透 L2 买盘获得成交均价 $P_{\text{sell,vwap}}$：

$$\text{净利差 (bps)} = \frac{q \cdot P_{\text{sell,vwap}}(1 - f_{\text{sell}}) - q \cdot P_{\text{buy,vwap}}(1 + f_{\text{buy}}) - Q_0 \cdot s_{\text{buf}}}{q \cdot P_{\text{buy,vwap}}} \times 10^4$$

### 2.2 期现资金费率套利 (Spot-Perp Cash & Carry)
给定 8 小时资金费率 $r_f$、现货买入 VWAP 均价 $P_{\text{spot}}$ 与永续合约做空 VWAP 均价 $P_{\text{perp}}$：

$$\text{年化费率 APR (\%)} = r_f \times 3 \times 365 \times 100, \qquad \text{开仓基差 (bps)} = \frac{P_{\text{perp}} - P_{\text{spot}}}{P_{\text{spot}}} \times 10^4$$

$$\text{24h 预期净收益边际 (bps)} = 3 r_f \times 10^4 + \text{开仓基差 (bps)} - (f_{\text{spot}} + f_{\text{perp}}) \times 10^4$$

### 2.3 单交易所三角套利 (Triangular Arbitrage)
给定起始本金 $Q_0$ 与交易所现货 Taker 费率 $f$，逐腿穿透 L2 VWAP 并扣除手续费后传递真实可交易数量：

$$q_1 = \frac{Q_0}{P_{\text{ask},1}}(1 - f), \quad q_2 = \frac{q_1}{P_{\text{ask},2}}(1 - f), \quad Q_{\text{final}} = q_2 \cdot P_{\text{bid},3}(1 - f)$$

系统同时评估正向（`USDT -> A -> B -> USDT`）与反向（`USDT -> B -> A -> USDT`）双向闭环。

---

## 3. 单腿失败紧急回滚时序图

```mermaid
sequenceDiagram
    participant SE as 策略引擎
    participant RE as 风控引擎
    participant EC as 执行协调器
    participant ExA as 交易所 A (买入腿)
    participant ExB as 交易所 B (卖出腿)

    SE->>RE: 提交套利机会信号
    RE->>EC: 事前风控校验通过
    par 双腿并发派单 (tokio::join!)
        EC->>ExA: 市价买入数量 Q
        EC->>ExB: 市价卖出数量 Q
    end
    ExA-->>EC: 成交成功 (数量 Q)
    ExB-->>EC: 拒单 / 超时失败
    EC->>ExA: 紧急回滚单: 市价卖出数量 Q
    ExA-->>EC: 回滚平仓完成 (Delta 敞口归零)
    EC->>RE: 累加异常计数 (达阈值自动触发熔断器)
```
