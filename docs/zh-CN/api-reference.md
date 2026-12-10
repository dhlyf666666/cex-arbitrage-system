# ArbitrageOS v4.0 — 五服务 REST、分布式节点 RPC、WebSocket 与 Prometheus 接口参考

**[English](../en/api-reference.md)** | **简体中文**

## 1. 五服务端口与网络隔离边界总览

| 独立服务（仓库） | 默认端口 | 鉴权方式 | 暴露端点范围 |
|------------------|----------|----------|--------------|
| **`arb-admin-api`** (`cex-arbitrage-system`) | `:8080` | `Authorization: Bearer <admin_token>`（拒绝 `Viewer` 登录，返回 `403`） | 管理控制 REST、集群租约调度、RBAC 账号管理、WebSocket `/ws?token=...`、内部节点 RPC |
| **`arb-desk-api`** (`cex-arbitrage-desk-api`) | `:8081` | `Authorization: Bearer <desk_token>` | 纯只读脱敏快照 `/api/desk/*`、无锁 RCU `/ws?token=...`、`/metrics`（所有 `/api/admin/*` 与 `/api/control/*` 物理返回 `404`） |
| **`arb-worker`** (`cex-arbitrage-worker`) | `:9091+` | 内网探针只读 | 仅暴露 `/worker/health` 与 Prometheus `/metrics` |
| **管理后台前端** (`cex-arbitrage-admin-web`) | `:3000` | 前端登录门禁 | 静态资源、`/runtime-config.js`、`/healthz`（容器模式下 Nginx 同源反代 `:8080`） |
| **只读观测台前端** (`cex-arbitrage-desk-web`) | `:3001` | 前端登录门禁 | 静态资源、`/runtime-config.js`、`/healthz`（容器模式下 Nginx 同源反代 `:8081`） |

---

## 2. 企业级 RBAC 身份认证与在线会话管理 API（`arb-admin-api :8080`）

所有受保护接口强制校验加盐 10,000 轮 `PBKDF2-HMAC-SHA256` 签发的 `Authorization: Bearer <session_token>`：

| 方法与路径 | 最低角色 | 功能说明 |
|-----------|---------|---------|
| `POST /api/auth/login` | 公开 | 校验用户名密码并返回会话 Token（`Viewer` 只读角色禁止登录后台，直接返回 `403 Forbidden`；连续失败触发防爆破锁定）。 |
| `GET /api/auth/me` | 已登录操作员 | 查询当前会话身份、角色与细粒度操作权限位。 |
| `POST /api/auth/logout` | 已登录操作员 | 主动注销并销毁当前 Bearer 会话。 |
| `POST /api/auth/change-password` | 已登录操作员 | 校验旧密码后自助修改当前账号密码。 |
| `GET / POST /api/admin/users` | `SuperAdmin` | 查询、新增或编辑员工账号及角色（禁用账号瞬间自动吊销其在 Admin 与 Desk 双端的活跃会话）。 |
| `POST /api/admin/users/:username/reset-password` | `SuperAdmin` | 管理员重置指定员工密码并强制失效其旧会话。 |
| `DELETE /api/admin/users/:username` | `SuperAdmin` | 删除员工账号（内置最后一名启用态 `SuperAdmin` 防误删保护）。 |
| `GET / DELETE /api/admin/sessions/:id` | `SuperAdmin` | 查看全网在线会话并支持一键强制踢下线。 |

---

## 3. 分布式集群调度与节点内部通信 API（`arb-admin-api :8080`）

| 方法与路径 | 鉴权要求 | 功能说明 |
|-----------|---------|---------|
| `GET /api/admin/fleet` | `Trader`+ | 查询在线 `arb-worker` 节点拓扑、实测交易所 RTT、策略租约分配与故障转移历史。 |
| `POST /api/admin/fleet/assign` | `Trader`+ | 修改策略放置策略（`latency_affinity` / `least_loaded` / `manual_pin`）或在线迁移目标节点（自动递增 `lease_epoch`）。 |
| `POST /api/admin/fleet/nodes/:id/drain` | `Trader`+ | 对指定 Worker 节点发起优雅维护排空（Drain）或恢复上线。 |
| `POST /api/admin/fleet/nodes/:id/failover-drill` | `Trader`+ | 触发单节点断联演练，验证单调租约围栏与秒级自动漂移。 |
| `PUT /api/admin/fleet/policy` | `RiskOfficer`+ | 更新自动故障转移开关、`lease_ttl_ms`（默认 `10s`）与心跳超时阈值。 |
| `POST /api/v1/cluster/internal/register` | `X-Cluster-Node-Token` | `arb-worker` 启动注册，获取初始 `lease_epoch`、切片风控配额与 `WorkerRuntimeConfigSync`。 |
| `POST /api/v1/cluster/internal/heartbeat` | `X-Cluster-Node-Token` | `1.5s` 心跳续租，上报进程 RSS/CPU、实测 RTT 与节点内多核分片快照 `ClusterRuntimeSnapshot`。 |
| `POST /api/v1/cluster/internal/telemetry` | `X-Cluster-Node-Token` | `ResilientOutbox` 批量回传信号与成交（若上报过期 `lease_epoch`，返回防脑裂围栏拦截并令旧节点驻车）。 |
| `GET /api/v1/cluster/internal/desk-snapshot` | `X-Cluster-Node-Token` | 供独立 `arb-desk-api (:8081)` 拉取已物理剥离 `accounts` 金库与 `rules` 内部规则的脱敏只读快照。 |

---

## 4. 核心业务配置与风控治理 API（`arb-admin-api :8080`）

| 方法与路径 | 最低角色 | 功能说明 |
|-----------|---------|---------|
| `GET / PUT / DELETE /api/admin/accounts` | `SuperAdmin` | 管理多交易所主子账户（API Secret 经 `AES-256-GCM` 加密落库，支持 UTA 统一账户与负费率返佣）。 |
| `POST /api/admin/accounts/:id/diagnostics` | `Trader`+ | 实测交易所 `/time` 接口 RTT 延迟并校准 NTP 时钟偏移。 |
| `GET / PUT / DELETE /api/admin/rules` | `Trader`+ | 增删改单币对 × 允许账户 × 方向禁行 × 专属深度路由规则。 |
| `GET / PUT / DELETE /api/admin/instances` | `Trader`+ | 管理 6 大模型策略实例与 `ShadowPaper -> CanaryLive (\$250) -> ProductionLive` 三阶灰度晋升。 |
| `GET / PUT /api/admin/catalog` | `Trader`+ | 查询或更新各交易所单币种钱包充提矩阵（`asset_wallets`）与交易对精度/合约面值规则（`specs`）。 |
| `POST /api/admin/catalog/sync` | `Trader`+ | 一键从交易所公开 REST 接口同步最新 `price_tick` 与 `qty_step` 下单精度。 |
| `POST /api/admin/catalog/wallet-status` | `Trader`+ | 按**单一币种**（如 `BTC` 或 `USDT`）独立设置某交易所的充币（`deposit_enabled`）与提币（`withdraw_enabled`）状态，自动联动所有 Base/Quote 现货对、资金划转及全网 Worker 节点。 |
| `GET / PUT /api/admin/subscriptions/config` | `Trader`+ | 热更新全局盘口深度档位（`BBO` / `L2-5` / `L2-20` / `L2-50`）与连接池分片容量。 |
| `POST /api/admin/treasury/transfer` | `Trader`+ | 校验源所提币与目标所充币状态后，优选最低费率开放公链发起跨所划转并开启在途净值保护（`Protected NAV`）。 |
| `POST / DELETE /api/admin/treasury/macro-hedge/sync` | `Trader`+ | 一键同步或解除 100% 现货底仓 1x 永续空单保值对冲。 |
| `GET / PUT /api/admin/risk/ceiling` | `RiskOfficer`+ | 查看或修改风控总监最高安全红线（`MasterRiskCeiling`）与黑天鹅熔断阈值。 |
| `POST /api/admin/risk/isolate-venue` | `Trader`+ | 一键临时隔离或恢复单个异常交易所（`1.5s` 内热同步至全网 Worker）。 |
| `POST / PUT /api/admin/database/{test,config}` | `SuperAdmin` | 云端 `PostgreSQL`（默认）/ `MySQL` / `SQLite` 连通性 TLS RTT 探测与零停机热切换。 |
| `GET / POST /api/admin/config/rollback/:version` | `Trader`+ | 查询关系库历史配置快照并一键热回滚至任意历史版本。 |

---

## 5. 独立只读观测端 API（`arb-desk-api :8081`）

| 方法与路径 | 鉴权要求 | 功能说明 |
|-----------|---------|---------|
| `POST /api/desk/auth/login` | 公开 | 观测员/审计员登录（允许 `Viewer` 及以上角色登录，签发独立只读 Desk 会话）。 |
| `GET /api/desk/state` | `Bearer <desk_token>` | 获取脱敏全量监控快照（无 `accounts`、无 `rules`）。 |
| `GET /api/desk/fleet` | `Bearer <desk_token>` | 获取只读分布式 Worker 节点状态与租约分布。 |
| `GET /api/desk/export/executions.csv` | `Bearer <desk_token>` | 导出成交审计 CSV 对账单。 |
| `GET /ws?token=<desk_token>` | `desk_token` | 零锁 `Arc<String>` RCU 实时监控 WebSocket 推送流。 |
