# ArbitrageOS v4.0 — 五大物理独立服务、企业级账号认证隔离与分布式 CEX 套利集群 (Rust)

**[English](./README.md)** | **简体中文**

严格按照金融机构商业软件标准打造的 **5 服务物理隔离多交易所量化套利平台**，基于 **Rust 6 子包工作区 (`arb-types` + `arb-runtime` + `arb-admin-api` + `arb-desk-api` + `arb-worker` + 核心引擎)** 与 **两套完全独立的前端工程 (`apps/admin-web/` 与 `apps/desk-web/`)** 构建。

专为 **Binance、OKX、Bybit** 多子账户跨区就近部署与 **500+ 币对 × 100+ 策略** 高并发实盘场景设计：
- **管理端与观测端从代码库到操作系统进程 100% 物理分离（5 大独立可部署服务）**：
  1. **`apps/admin-web`（独立管理后台前端 `:3000`）**：纯管理与集群调度界面（不含任何观测端视图，彻底移除门户切换与任何模拟权限下拉框），仅限管理员、风控总监与授权交易员登录（只读观察员账号在协议层直接拦截 `HTTP 403`）。
  2. **`apps/desk-web`（独立只读实时观测台前端 `:3001`）**：纯只读行情、净值、对冲仓位与集群监控界面——**零后台管理 HTML/JS、零密钥字段、零下单或参数修改按钮**，可安全部署在办公网 / 股东审计区 / 交易大厅大屏。
  3. **`crates/arb-admin-api`（独立管控与节点调度后端进程 `:8080`）**：仅部署于内网管控区，承载账号认证、`AES-256-GCM` 密钥金库、风控红线、策略亲和调度器与内部节点 RPC。
  4. **`crates/arb-desk-api`（独立物理只读观测后端进程 `:8081`）**：**完全独立的 Rust 二进制与 OS 进程**，通过内部认证通道拉取已脱敏（剥离 `accounts` 密钥与内部路由配置）的只读快照并通过零锁 RCU WebSocket 推送，代码层**零写接口、零下单模块**。
  5. **`crates/arb-worker`（跨机房无头交易执行节点集群 `:9091/:9092/:9093...`）**：自动上报机器真实 RSS 内存/CPU 与各交易所 RTT 延迟，节点内保持 **`0.1 µs` 单进程多核无锁分片执行**。
- **商业级真实身份认证、SQLite 账号持久化与会话治理 (`src/security/mod.rs`)**：
  - 彻底废除任何客户端身份伪造头；全接口（含 `/ws?token=...`）强制校验服务端签发的 Bearer 会话令牌。
  - 密码采用 **`10,000` 轮 `PBKDF2-HMAC-SHA256` + 128-bit 随机盐** 持久化存储于 SQLite `rbac_users` 表，内置 **5 次输错自动锁定 60 秒防爆破**、**管理员增删改账号 / 重置密码**、**禁用账号秒级吊销全端会话** 与 **在线会话一键强制踢下线**。
- **内置 6 大实盘级量化套利策略 + 五大分布式防脑裂容灾机制**：涵盖跨所极速吃单、一挂一吃返佣、统一账户期现吃资金费率、单所三角循环、零提币费搬仓刷 VIP，以及第 6 种 **主从盘价格脱钩与插针回归狙击策略**。

---

## 中英文技术文档导航

| 文档模块 | 简体中文 | English |
|----------|---------|---------|
| **项目总览 (README)** | [README.zh-CN.md](./README.zh-CN.md) | [README.md](./README.md) |
| **v4.0 五服务物理隔离架构、PBKDF2 权限体系与防脑裂节点调度** | [docs/zh-CN/architecture.md](./docs/zh-CN/architecture.md) | [docs/en/architecture.md](./docs/en/architecture.md) |
| **系统管理后台与只读观测端操作指南** | [docs/zh-CN/admin-guide.md](./docs/zh-CN/admin-guide.md) | [docs/en/admin-guide.md](./docs/en/admin-guide.md) |
| **REST、分布式节点调度、WebSocket 与 Prometheus 接口参考** | [docs/zh-CN/api-reference.md](./docs/zh-CN/api-reference.md) | [docs/en/api-reference.md](./docs/en/api-reference.md) |

---

## 系统界面实拍预览 (Apple HIG 设计规范)

### 1. 独立实时观测端 (`apps/desk-web :3001`) — 实时收益总览与运行中策略看板
![实时观测端 — 实时收益总览](./docs/assets/desk-overview.png)

### 2. 独立实时观测端 (`apps/desk-web :3001`) — 多交易所实时盘口深度与永续合约资金费率对比
![实时观测端 — 实时盘口与资金费率对比](./docs/assets/desk-market-orderbooks.png)

### 3. 独立系统管理后台 (`apps/admin-web :3000`) — 精细化套利币对 × 交易所账户 × 深度路由规则矩阵
![系统管理后台 — 套利币对管理](./docs/assets/admin-routing-rules.png)

### 4. 独立系统管理后台 (`apps/admin-web :3000`) — 4 档行情深度分级 (`BBO` / `5档` / `20档` / `50档`) 与自动分片订阅
![系统管理后台 — 行情深度与订阅设置](./docs/assets/admin-ws-subscriptions.png)

### 5. 独立系统管理后台 (`apps/admin-web :3000`) — 套利策略管理与通俗大白话「策略详解」弹窗
![系统管理后台 — 套利策略管理与策略详解弹窗](./docs/assets/admin-strategy-guide.png)

---

## ArbitrageOS v4.0 五服务物理隔离部署拓扑

```mermaid
flowchart TB
    subgraph ZoneAdmin["内网管控安全区 (仅管理员 / 风控 / 交易员可访问 · Viewer 登录直接 403 拒绝)"]
        AdminWeb["独立管理后台前端进程\napps/admin-web (:3000)"]
        AdminAPI["独立管控与调度后端进程\ncrates/arb-admin-api (:8080)\nPBKDF2 认证 · AES-256 金库 · 节点租约调度器"]
        AdminWeb -->|"Bearer Token REST & WS"| AdminAPI
    end

    subgraph ZoneDesk["办公观测 / 审计隔离区 (DMZ · 物理只读 · 零密钥与零写接口)"]
        DeskWeb["独立只读观测台前端进程\napps/desk-web (:3001)"]
        DeskAPI["独立只读观测后端进程\ncrates/arb-desk-api (:8081)\n脱敏快照同步 · 零修改路由 · RCU WS 广播"]
        DeskWeb <-->|"只读 Bearer 会话 & RCU WS"| DeskAPI
    end

    subgraph ZoneExec["跨机房高频执行安全区 (节点内 0.1µs 无锁分片 · 直连交易所 WS)"]
        W1["arb-worker: worker-tokyo-01 (:9091 · 东京 · Binance 2ms)"]
        W2["arb-worker: worker-hk-02 (:9092 · 香港 · OKX 2ms)"]
        W3["arb-worker: worker-sg-03 (:9093 · 新加坡 · Bybit 2ms)"]
    end

    DeskAPI -->|"X-Cluster-Node-Token 脱敏只读同步 & 账号校验"| AdminAPI
    W1 & W2 & W3 <-->|"X-Cluster-Node-Token 心跳 / Fencing Lease 续租 / Outbox 回传"| AdminAPI
```

### 四级企业账号角色与物理服务端访问边界（首次启动自动初始化至 SQLite，登录后可修改密码或新增员工账号）

| 初始账号 / 密码 | 角色 (`UserRole`) | 独立只读观测台 (`:3001` -> `:8081`) | 独立管理后台 (`:3000` -> `:8080`) | 权限范围 |
|----------------|------------------|-----------------------------------|----------------------------------|---------|
| `admin` / `admin123` | **超级管理员 (`SuperAdmin`)** | ✓ 允许登录 | ✓ 允许登录 | 全部权限（交易所 `AES-256-GCM` 私钥金库、系统账号增删改/重置密码/踢会话、配置回滚） |
| `risk` / `risk123` | **风控总监 (`RiskOfficer`)** | ✓ 允许登录 | ✓ 允许登录 | 管控最高安全风控红线 (`MasterRiskCeiling`)、单所隔离与策略启停；禁止触碰私钥与系统账号 |
| `trader` / `trader123` | **量化交易员 (`QuantOperator`)** | ✓ 允许登录 | ✓ 允许登录 | 配置币对规则、策略参数与执行节点热迁移调度（受最高风控红线硬约束）；禁止触碰私钥与红线 |
| `auditor` / `auditor123` | **只读观察员 (`Viewer`)** | ✓ **仅允许登录独立观测台** | ✕ **协议层拒绝登录 (`HTTP 403`)** | 纯只读查看收益、盘口、持仓与导出 CSV 对账单，物理层无法接触管理后台与任何写接口 |

---

## 快速启动与 7 进程独立部署

### 方式一：一键启动完整 7 进程物理分离本地集群（推荐）

```bash
git clone https://github.com/dhlyf666666/cex-arbitrage-system.git
cd cex-arbitrage-system

# 一键编译并作为 7 个完全独立的操作系统进程分别启动：
# [1] arb-admin-api      (:8080 独立管控与调度后端进程)
# [2] arb-desk-api       (:8081 独立物理只读观测后端进程)
# [3..5] arb-worker x 3  (:9091 东京 / :9092 香港 / :9093 新加坡 独立无头执行节点进程)
# [6] apps/admin-web     (:3000 独立管理后台前端进程)
# [7] apps/desk-web      (:3001 独立只读实时观测台前端进程)
./scripts/start-cluster.sh

# 一键干净停止全部 7 个集群进程
./scripts/stop-cluster.sh
```

### 方式二：按业务网络分区在多台独立服务器分别部署

```bash
# 1. [内网管控服务器] 启动独立管控后端 arb-admin-api (:8080) 与独立管理台前端 apps/admin-web (:3000)
ARB_CLUSTER_SECRET="your-prod-cluster-secret" \
cargo run --release --bin arb-admin-api -- --host 0.0.0.0 --port 8080
ARB_ADMIN_API_URL="http://<ADMIN_API_IP>:8080" node apps/admin-web/server.mjs

# 2. [办公网 / 审计隔离区服务器] 启动独立只读观测后端 arb-desk-api (:8081) 与观测台前端 apps/desk-web (:3001)
ARB_CLUSTER_SECRET="your-prod-cluster-secret" \
cargo run --release --bin arb-desk-api -- --host 0.0.0.0 --port 8081 --admin-upstream http://<ADMIN_API_IP>:8080
ARB_DESK_API_URL="http://<DESK_API_IP>:8081" node apps/desk-web/server.mjs

# 3. [东京/香港/新加坡交易服务器] 启动无头交易执行节点 arb-worker
ARB_CLUSTER_SECRET="your-prod-cluster-secret" \
cargo run --release --bin arb-worker -- \
  --node-id worker-tokyo-01 --region ap-northeast-1 --zone apne1-az4 \
  --control-url http://<ADMIN_API_IP>:8080 --listen-port 9091 --shards 8 \
  --binance-rtt-ms 2 --okx-rtt-ms 19 --bybit-rtt-ms 24
```

### 方式三：Docker Compose 一键编排 7 容器物理隔离集群

```bash
cp .env.example .env
# 拉起 arb-admin-api + arb-desk-api + 3 台 arb-worker + arb-admin-web (:3000) + arb-desk-web (:3001) 共 7 个独立容器
docker compose up --build -d
```

### 运行全工作区质量检查与 25 项端到端集成测试

```bash
node --check apps/admin-web/admin.js && node --check apps/desk-web/desk.js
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
