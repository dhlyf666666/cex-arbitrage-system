# REST、管理后台与 WebSocket 接口参考文档

**[English](../en/api-reference.md)** | **简体中文**

---

## 1. 后台接口鉴权机制

当环境变量 `ARB_ADMIN_TOKEN` 设置为非空字符串时，所有 `/api/admin/*` 与 `/api/control/*` 接口均强制校验以下任一 HTTP 请求头：

- `X-Admin-Token: <你的鉴权令牌>`
- `Authorization: Bearer <你的鉴权令牌>`

可选审计操作人标识请求头：
- `X-Admin-Actor: <操作人名称>`（未传时审计日志默认记录为 `"admin-console"`）。

查询当前鉴权状态：
- `GET /api/auth/status` -> 返回 `{"auth_required": true, "authenticated": false}`。

---

## 2. 公共监控与实时推送接口

| 方法 | 路径 | 说明 |
|------|------|------|
| `GET` | `/` | 返回前后台一体化双语 Web 管理平台页面 |
| `GET` | `/ws` | 实时 WebSocket 数据流，周期推送完整 `DashboardStatePayload` JSON |
| `GET` | `/api/health` | 健康检查探针，返回 `status`、`config_version`、`execution_mode`、`feed_mode` 与熔断状态 |
| `GET` | `/api/state` | 获取当前全量监控快照（统计指标、风控状态、L2 盘口、资金费率、多所钱包、机会流、成交记录与 PnL 曲线） |

---

## 3. 快捷运行控制接口

| 方法 | 路径 | 请求体示例 | 说明 |
|------|------|-----------|------|
| `POST` | `/api/control/pause` | `{"paused": true}` | 暂停或恢复自动派单引擎 |
| `POST` | `/api/control/strategy` | `{"strategy": "spatial" \| "funding_rate" \| "triangular", "enabled": true}` | 单独热切换某个策略启用状态 |
| `POST` | `/api/control/circuit-breaker` | `{"action": "trip" \| "reset", "reason": "..."}` | 手动拉闸触发熔断器或重置解除熔断 |
| `POST` | `/api/sim/inject` | `{"scenario": "spatial" \| "funding" \| "triangular" \| "rollback"}` | 注入仿真套利价差或触发单腿失败自动回滚演练 |

---

## 4. 管理后台动态配置与运维接口 (`/api/admin/*`)

| 方法 | 路径 | 说明 |
|------|------|------|
| `GET` | `/api/admin/config` | 获取当前生效的配置版本号、持久化文件路径、结构化 JSON 配置及原始 TOML 文本 |
| `PUT` | `/api/admin/config/strategies` | 校验、毫秒级热更新并持久化三大套利策略参数与自定义三角闭环路径 |
| `PUT` | `/api/admin/config/exchanges` | 校验、热更新并持久化执行模式、行情源模式、全局交易对及各交易所费率与节点地址（切入 `live` 模式时自动强制校验密钥就绪状态） |
| `PUT` | `/api/admin/config/risk` | 校验、热更新并持久化事前风控限额与自动熔断参数 |
| `POST` | `/api/admin/config/import-toml` | 校验并整份热导入 TOML 配置文件内容 (`{"toml": "..."}`) |
| `POST` | `/api/admin/config/reset` | 一键恢复出厂默认配置（`config/default.toml`）并解除熔断状态 |
| `GET` | `/api/admin/credentials` | 查询各交易所 API 密钥就绪状态与脱敏掩码（如 `"ak_****789"`，绝不返回明文密钥） |
| `PUT` | `/api/admin/credentials` | 在内存密钥保险箱中录入、更新或清除指定交易所 API Key / Secret / Passphrase |
| `POST` | `/api/admin/portfolio/balance` | 调整指定交易所币种的模拟盘可用余额 (`{"exchange": "binance", "asset": "USDT", "amount": "80000"}`) |
| `POST` | `/api/admin/portfolio/reset` | 一键重置所有交易所模拟盘初始资金并清空永续对冲持仓 |
| `DELETE` | `/api/admin/telemetry` | 清空运行时成交计数与累计 PnL 收益曲线 |
| `GET` | `/api/admin/export/executions.csv` | 导出并下载 CSV 格式历史成交与盈亏审计台账 |
| `GET` | `/api/admin/executions` | SQLite 条件筛选历史成交台账 (`?strategy=...&status=...&limit=100`) |
| `POST` | `/api/admin/positions/:id/close` | 一键原子平仓指定期现套利对冲头寸（并发卖出现货 + 买平永续空单） |
| `POST` | `/api/admin/positions/settle-funding` | 对所有活跃期现对冲头寸执行一次 8h 资金费收益入账结算 |
| `POST` | `/api/admin/portfolio/rebalance` | 执行跨交易所头寸再平衡资金划转 (`from_exchange`, `to_exchange`, `asset`, `amount`) |
| `PUT` | `/api/admin/config/alerts` | 热更新飞书 / Slack / Telegram 告警 Webhook 通道配置 |
| `POST` | `/api/admin/alerts/ack` | 将所有未读风控与异常回滚告警标记为已读 |
| `POST` | `/api/admin/alerts/test` | 发送 Webhook 连通性测试告警 |
| `GET` | `/api/admin/audit-logs` | 查询 SQLite 持久化的后台参数变更与运维审计日志列表 |
