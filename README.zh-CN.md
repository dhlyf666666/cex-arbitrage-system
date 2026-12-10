# ArbitrageOS v4.0 — 五仓库物理分离商业级多所 CEX 量化套利套件 (核心引擎 & 管控面仓库)

**[English](./README.md)** | **简体中文**

**ArbitrageOS** 严格按照商业金融机构代码权限隔离与生产网络分区规范，拆分为 **5 个完全独立的 GitHub 仓库（Polyrepo 架构）**，原生接入 **Binance（币安）**、**OKX（欧易）**、**Bybit** 与 **AstralX（OpenAPI V10 现货 + 永续）** 四大交易所，各团队按岗位职责独立授权 Git 权限、独立编译 CI/CD、独立跨机房/跨网段部署：

## ArbitrageOS 五大独立 GitHub 仓库矩阵

| 独立仓库 | 服务职责 | 默认端口 | 代码权限与部署安全分区 |
|----------|---------|---------|----------------------|
| **1. [`cex-arbitrage-system`](https://github.com/dhlyf666666/cex-arbitrage-system)** *(本仓库)* | Rust 核心量化引擎 (`arb-types` / `arb-runtime`) 与 **`arb-admin-api`** 管控调度后端 | `:8080` | **核心量化与内网管控区**（PBKDF2 认证、AES-256 金库、防脑裂调度器；零前端代码） |
| **2. [`cex-arbitrage-worker`](https://github.com/dhlyf666666/cex-arbitrage-worker)** | 跨机房纯血无头高频交易执行节点 (**`arb-worker`**) | `:9091+` | **交易所就近机房（东京/香港/新加坡）**（节点内 `0.1 µs` 无锁多核分片 + 单调租约锁） |
| **3. [`cex-arbitrage-desk-api`](https://github.com/dhlyf666666/cex-arbitrage-desk-api)** | 物理只读脱敏观测后端 (**`arb-desk-api`**) | `:8081` | **办公 / 审计隔离区 (DMZ)**（**对核心引擎零代码依赖**，零策略算法、零密钥、零写接口） |
| **4. [`cex-arbitrage-admin-web`](https://github.com/dhlyf666666/cex-arbitrage-admin-web)** | 独立系统管理与集群调度后台前端 | `:3000` | **内网管控前端组**（强制账号登录，`Viewer` 只读账号协议层 `403` 拒绝） |
| **5. [`cex-arbitrage-desk-web`](https://github.com/dhlyf666666/cex-arbitrage-desk-web)** | 独立只读实时行情、收益与审计观测台前端 | `:3001` | **审计 / 股东 / 投屏前端组 (DMZ)**（零后台代码、零密钥弹窗、零任何修改按钮） |

---

## 中英文技术文档导航

| 文档模块 | 简体中文 | English |
|----------|---------|---------|
| **项目总览 (README)** | [README.zh-CN.md](./README.zh-CN.md) | [README.md](./README.md) |
| **底层系统工程与 Rust 高频低延迟技术细节详解（无锁内存/分片/沙箱/防脑裂）** | [docs/zh-CN/engineering-internals.md](./docs/zh-CN/engineering-internals.md) | [docs/en/engineering-internals.md](./docs/en/engineering-internals.md) |
| **全链路运行流程与 6 大模型核心量化计算详解（通俗手算版）** | [docs/zh-CN/calculation-and-flow.md](./docs/zh-CN/calculation-and-flow.md) | [docs/en/calculation-and-flow.md](./docs/en/calculation-and-flow.md) |
| **v4.0 五服务物理隔离架构、PBKDF2 权限体系与防脑裂节点调度** | [docs/zh-CN/architecture.md](./docs/zh-CN/architecture.md) | [docs/en/architecture.md](./docs/en/architecture.md) |
| **系统管理后台与只读观测端操作指南** | [docs/zh-CN/admin-guide.md](./docs/zh-CN/admin-guide.md) | [docs/en/admin-guide.md](./docs/en/admin-guide.md) |
| **REST、分布式节点调度、WebSocket 与 Prometheus 接口参考** | [docs/zh-CN/api-reference.md](./docs/zh-CN/api-reference.md) | [docs/en/api-reference.md](./docs/en/api-reference.md) |

---

## 系统界面实拍预览 (Apple HIG 设计规范)

### 1. 独立实时观测端 (`cex-arbitrage-desk-web :3001`) — 实时收益总览与运行中策略看板
![实时观测端 — 实时收益总览](./docs/assets/desk-overview.png)

### 2. 独立实时观测端 (`cex-arbitrage-desk-web :3001`) — 多交易所实时盘口深度与永续合约资金费率对比
![实时观测端 — 实时盘口与资金费率对比](./docs/assets/desk-market-orderbooks.png)

### 3. 独立系统管理后台 (`cex-arbitrage-admin-web :3000`) — 精细化套利币对 × 交易所账户 × 深度路由规则矩阵
![系统管理后台 — 套利币对管理](./docs/assets/admin-routing-rules.png)

### 4. 独立系统管理后台 (`cex-arbitrage-admin-web :3000`) — 4 档行情深度分级 (`BBO` / `5档` / `20档` / `50档`) 与自动分片订阅
![系统管理后台 — 行情深度与订阅设置](./docs/assets/admin-ws-subscriptions.png)

### 5. 独立系统管理后台 (`cex-arbitrage-admin-web :3000`) — 套利策略管理与通俗大白话「策略详解」弹窗
![系统管理后台 — 套利策略管理与策略详解弹窗](./docs/assets/admin-strategy-guide.png)

---

## ArbitrageOS v4.0 五服务物理隔离部署拓扑

```mermaid
flowchart TB
    subgraph ZoneAdmin["内网管控安全区 (仅管理员 / 风控 / 交易员可访问 · Viewer 登录直接 403 拒绝)"]
        AdminWeb["独立管理后台前端进程\ncex-arbitrage-admin-web (:3000)"]
        AdminAPI["独立管控与调度后端进程\ncrates/arb-admin-api (:8080)\nPBKDF2 认证 · AES-256 金库 · 节点租约调度器"]
        AdminWeb -->|"Bearer Token REST & WS"| AdminAPI
    end

    subgraph ZoneDesk["办公观测 / 审计隔离区 (DMZ · 物理只读 · 零密钥与零写接口)"]
        DeskWeb["独立只读观测台前端进程\ncex-arbitrage-desk-web (:3001)"]
        DeskAPI["独立只读观测后端进程\ncex-arbitrage-desk-api (:8081)\n脱敏快照同步 · 零修改路由 · RCU WS 广播"]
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

### 四级企业账号角色与物理服务端访问边界（支持云端 PostgreSQL / MySQL / 本地 SQLite 持久化）

| 初始账号 / 密码 | 角色 (`UserRole`) | 独立只读观测台 (`:3001` -> `:8081`) | 独立管理后台 (`:3000` -> `:8080`) | 权限范围 |
|----------------|------------------|-----------------------------------|----------------------------------|---------|
| `admin` / `admin123` | **超级管理员 (`SuperAdmin`)** | ✓ 允许登录 | ✓ 允许登录 | 全部权限（交易所 `AES-256-GCM` 私钥金库、云数据库在线热切换、系统账号增删改/重置密码/踢会话、配置回滚） |
| `risk` / `risk123` | **风控总监 (`RiskOfficer`)** | ✓ 允许登录 | ✓ 允许登录 | 管控最高安全风控红线 (`MasterRiskCeiling`)、单所隔离与策略启停；禁止触碰私钥与系统账号 |
| `trader` / `trader123` | **量化交易员 (`QuantOperator`)** | ✓ 允许登录 | ✓ 允许登录 | 配置币对规则、策略参数与执行节点热迁移调度（受最高风控红线硬约束）；禁止触碰私钥与红线 |
| `auditor` / `auditor123` | **只读观察员 (`Viewer`)** | ✓ **仅允许登录独立观测台** | ✕ **协议层拒绝登录 (`HTTP 403`)** | 纯只读查看收益、盘口、持仓与导出 CSV 对账单，物理层无法接触管理后台与任何写接口 |

### 多引擎云端关系型持久化架构（默认 `PostgreSQL`，同时支持 `MySQL / TiDB Cloud` 与本地 `SQLite` 兜底）

- **对高频交易零延迟影响 (`0.00 ms`)**：跨机房 `arb-worker` 交易执行节点保持 **100% 纯内存无锁运行、零数据库依赖**；仅管控端 `arb-admin-api (:8080)` 通过异步连接池与后台批量合并队列 (`AsyncBatchWriter`) 写入云数据库。
- **配置驱动 + 后台可视化免重启热切换**：`config/default.toml` 默认 `driver = "postgres"`，既可通过环境变量 `ARB_DATABASE_DRIVER=postgres|mysql|sqlite` 与 `ARB_DATABASE_URL` / `DATABASE_URL` 配置，也可直接在管理后台 **「云数据库与配置备份」** 页面一键探测 TLS 延迟并在线热切换数据库。
- **原生适配主流免费云数据库**：内置 `rustls` 加密传输，自动兼容 **Aiven PostgreSQL**、**Supabase PgBouncer (`:6543` 事务连接池)**、**Neon Serverless Postgres** 以及 **TiDB Cloud Serverless / MySQL 8.0**，完整持久化 **9 张核心治理与审计表**（`rbac_users`、`exchange_accounts` [`AES-256-GCM` 密文金库]、`routing_rules`、`strategy_instances`、`config_versions`、`executions`、`hedged_positions`、`system_alerts`、`audit_logs`）。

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
# [6] cex-arbitrage-admin-web     (:3000 独立管理后台前端进程)
# [7] cex-arbitrage-desk-web      (:3001 独立只读实时观测台前端进程)
./scripts/start-cluster.sh

# 一键干净停止全部 7 个集群进程
./scripts/stop-cluster.sh
```

### 方式二：按业务网络分区在多台独立服务器分别部署

```bash
# 1. [内网管控服务器] 启动独立管控后端 arb-admin-api (:8080) 与独立管理台前端 cex-arbitrage-admin-web (:3000)
ARB_CLUSTER_SECRET="your-prod-cluster-secret" \
cargo run --release --bin arb-admin-api -- --host 0.0.0.0 --port 8080
ARB_ADMIN_API_URL="http://<ADMIN_API_IP>:8080" node ../cex-arbitrage-admin-web/server.mjs

# 2. [办公网 / 审计隔离区服务器] 启动独立只读观测后端 arb-desk-api (:8081) 与观测台前端 cex-arbitrage-desk-web (:3001)
ARB_CLUSTER_SECRET="your-prod-cluster-secret" \
cargo run --release --bin arb-desk-api -- --host 0.0.0.0 --port 8081 --admin-upstream http://<ADMIN_API_IP>:8080
ARB_DESK_API_URL="http://<DESK_API_IP>:8081" node ../cex-arbitrage-desk-web/server.mjs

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
node --check ../cex-arbitrage-admin-web/admin.js && node --check ../cex-arbitrage-desk-web/desk.js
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
