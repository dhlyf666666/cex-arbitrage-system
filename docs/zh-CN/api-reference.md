# ArbitrageOS v1.0 — REST、RBAC 管理后台、WebSocket 与 Prometheus 接口参考

**[English](../en/api-reference.md)** | **简体中文**

## 1. 双门户入口、实时流与可观测性端点

| 方法与路径 | 说明 |
|-----------|------|
| `GET /` 或 `GET /desk` | Portal A：交易员实时作战工作台前端界面（6 大监控视图）。 |
| `GET /admin` | Portal B：独立系统配置与风控管理后台前端界面（9 大配置模块）。 |
| `GET /ws` | 实时 WebSocket 推送流（完整推送 `DashboardStatePayload` 全域状态）。 |
| `GET /metrics` | Prometheus OpenMetrics 标准指标导出端点（含净收益、受保护总净值、在途资金、活跃/裁剪 WS Topic 数、熔断状态等）。 |
| `GET /api/health` | 服务健康探针、当前配置版本号、撮合/行情模式与熔断开关状态。 |
| `GET /api/state` | 获取包含账户、规则矩阵、策略实例、WS 分片、收益瀑布、碎股账本、资金对冲与 50ms 衰减在内的全量快照。 |

## 2. RBAC 认证与权限头说明

所有 `/api/admin/*` 与 `/api/control/*` 接口支持以下鉴权请求头：
- `Authorization: Bearer <session_token>`（通过 `POST /api/auth/login` 登录获取）
- `X-Simulated-Role: super_admin | risk_officer | quant_operator | viewer`（当 `ARB_REQUIRE_LOGIN=false` 本地工作站模式时支持一键模拟体验四级权限拦截）

## 3. 企业级 v1.0 核心管理后台 API 清单

| 方法与路径 | 最低所需角色 | 功能说明 |
|-----------|-------------|---------|
| `POST /api/auth/login` | 公开 | 校验用户名密码并返回 RBAC 会话 Token。 |
| `GET / PUT /api/admin/accounts` | `Viewer` / `SuperAdmin` | 查询或新增/更新多子账户（私钥经 `AES-256-GCM` 加密，支持 UTA 模式与负数返佣费率）。 |
| `POST /api/admin/accounts/:id/diagnostics` | `QuantOperator` | 实测交易所 `/time` 接口 RTT 延迟并自动校准服务器 NTP 时钟偏移。 |
| `GET /api/admin/catalog` | `Viewer` | 查询全量现货/永续标的精度规范与跨链公链费率状态表。 |
| `POST /api/admin/catalog/sync` | `QuantOperator` | 一键从 OKX V5 与 Binance Vision REST 同步最新真实 `TickSize / LotSize`。 |
| `POST /api/admin/catalog/wallet-status` | `QuantOperator` | 更新某所币种充提开放状态（暂停充提时自动激活黑天鹅假价差护盾）。 |
| `GET / PUT / DELETE /api/admin/rules` | `Viewer` / `QuantOperator` | 增删改单币对 × 允许账户 × 方向禁行 × 专属深度规则，保存即刻触发 WS 订阅对账。 |
| `GET / PUT /api/admin/instances` | `Viewer` / `QuantOperator` | 管理多策略实例与四阶灰度晋升（受 `RiskOfficer` 单笔最高硬顶约束）。 |
| `POST /api/admin/presets/:id/instantiate` | `QuantOperator` | 一键将预设策略模板实例化至 `ShadowPaper` 影子跟盘。 |
| `GET / PUT /api/admin/subscriptions/config` | `Viewer` / `QuantOperator` | 查看或热更新全局行情深度档位、推送频率、单连接流上限与分批订阅参数。 |
| `POST /api/admin/treasury/transfer` | `QuantOperator` | 自动优选最低费率开放公链发起跨链划转，开启在途净值保护 (`Protected NAV`)。 |
| `POST /api/admin/treasury/transfer/:id/settle` | `QuantOperator` | 确认链上在途划转到账目标交易所。 |
| `POST / DELETE /api/admin/treasury/macro-hedge/sync` | `QuantOperator` | 一键同步或解除 100% 宏观现货底仓 Beta 永续空头对冲。 |
| `POST /api/admin/oms/dust/sweep` | `QuantOperator` | 一键将达标（`>= $5`）的残余碎股尾差归集兑换为 USDT。 |
| `POST /api/admin/backtest/run` | `QuantOperator` | 运行事件驱动网络 RTT 延迟衰减历史回放回测。 |
| `GET / PUT /api/admin/risk/ceiling` | `Viewer` / `RiskOfficer` | 查询或修改风控总监最高硬顶 (`MasterRiskCeiling`) 与 5 重黑天鹅阈值。 |
| `POST /api/admin/risk/isolate-venue` | `QuantOperator` | 一键隔离或恢复单个故障交易所（其余健康交易所继续无缝套利）。 |
| `GET /api/admin/config/versions` | `Viewer` | 查询 SQLite `config_versions` 历史配置版本快照列表。 |
| `POST /api/admin/config/rollback/:version` | `QuantOperator` | 一键将系统配置热回滚至指定历史版本 `version`。 |
