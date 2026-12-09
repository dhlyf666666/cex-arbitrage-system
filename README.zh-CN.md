# ArbitrageOS v3.0 — 前后端彻底分离、分布式执行节点集群与多所 CEX 量化套利平台 (Rust)

**[English](./README.md)** | **简体中文**

从零按照商业级金融机构标准设计的 **3 层分离式多交易所量化套利平台**，基于 **Rust 5 子包工作区 (`arb-types` + `arb-runtime` + `arb-control-api` + `arb-worker` + 核心量化引擎)** 与 **独立前端工程 (`frontend/`)** 构建。

专为 **Binance、OKX、Bybit** 真实机构多子账户、跨机房就近部署与 **500+ 币对 × 100+ 策略** 高并发实盘场景打造：
- **100% 彻底前后端分离 + 后端双 API 物理隔离**：
  - **独立前端工程 (`frontend/`)**：Rust 交易与管控二进制实现 **零内嵌 HTML/CSS/JS**；**管理后台前端 (`:3000/admin`)** 与 **实时观测端前端 (`:3001/desk`)** 作为独立 Web 服务（Node / Nginx）运行。
  - **后端双接口防火墙隔离 (`crates/arb-control-api`)**：管理端对接 **`Admin-API (:8080)`**（RBAC 权限、加密金库、策略分配调度、节点内部认证 RPC）；观测端对接**物理只读的 `Desk-API (:8081)`**（**未挂载任何修改或密钥接口**，可安全投放至交易大厅监控大屏而无越权风险）。
- **分布式无头交易节点集群 (`crates/arb-worker`) + 五大商业级生产容灾保障**：
  - 各机房（如东京、香港、新加坡）的纯血无 UI `arb-worker` 进程启动后**自动向管控面注册心跳与各交易所实测 RTT 延迟**，而**每个 Worker 节点内部继续保持 `0.1 µs` 单进程多核无锁内存执行**——既有分布式管控调度能力，又绝不牺牲微秒级高频手速！
  - 内置 **① 防脑裂单调递增租约锁 (`Fencing Lease Epoch` + `HTTP 409` 僵尸隔离)**、**② 交易所最低 RTT 延迟自动亲和调度 / 最低负载 / 手动指定机器热迁移**、**③ 跨节点全局风控敞口与回撤配额动态切分 (`NodeRiskQuota`)**、**④ 服务器维护优雅排空 (`Graceful Drain`)**、**⑤ 节点失联自动故障漂移 + 管控面重启本地缓冲续传 (`Resilient Outbox`)**。
- **内置 6 大实盘级量化套利策略**：涵盖跨所极速吃单、一挂一吃返佣、统一账户期现吃资金费率、单所三角循环、零提币费自动搬仓刷 VIP，以及第 6 种 **主从盘价格脱钩与插针回归狙击策略**。

---

## 中英文技术文档导航

| 文档模块 | 简体中文 | English |
|----------|---------|---------|
| **项目总览 (README)** | [README.zh-CN.md](./README.zh-CN.md) | [README.md](./README.md) |
| **v3.0 三层分离分布式架构、防脑裂调度与 6 大策略设计** | [docs/zh-CN/architecture.md](./docs/zh-CN/architecture.md) | [docs/en/architecture.md](./docs/en/architecture.md) |
| **双门户管理后台与作战台操作指南** | [docs/zh-CN/admin-guide.md](./docs/zh-CN/admin-guide.md) | [docs/en/admin-guide.md](./docs/en/admin-guide.md) |
| **REST、分布式节点调度、WebSocket 与 Prometheus 接口参考** | [docs/zh-CN/api-reference.md](./docs/zh-CN/api-reference.md) | [docs/en/api-reference.md](./docs/en/api-reference.md) |

---

## 系统界面实拍预览 (Apple HIG 独立前端控制台)

### 1. 实时观测端 (`/desk`) — 实时收益总览与运行中策略看板
![实时观测端 — 实时收益总览](./docs/assets/desk-overview.png)

### 2. 实时观测端 (`/desk`) — 多交易所实时盘口深度与永续合约资金费率对比
![实时观测端 — 实时盘口与资金费率对比](./docs/assets/desk-market-orderbooks.png)

### 3. 系统管理后台 (`/admin`) — 精细化套利币对 × 交易所账户 × 深度路由规则矩阵
![系统管理后台 — 套利币对管理](./docs/assets/admin-routing-rules.png)

### 4. 系统管理后台 (`/admin`) — 4 档行情深度分级 (`BBO` / `5档` / `20档` / `50档`) 与自动分片订阅
![系统管理后台 — 行情深度与订阅设置](./docs/assets/admin-ws-subscriptions.png)

### 5. 系统管理后台 (`/admin`) — 套利策略管理与通俗大白话「策略详解」弹窗
![系统管理后台 — 套利策略管理与策略详解弹窗](./docs/assets/admin-strategy-guide.png)

---

## ArbitrageOS v3.0 商业级三层分离架构总览

```mermaid
flowchart TB
    subgraph Tier1["第一层：独立前端工程 (frontend/ · Node 或 Nginx 独立部署)"]
        AdminWeb["管理后台前端 (:3000/admin)"]
        DeskWeb["实时观测端前端 (:3001/desk)"]
    end

    subgraph Tier2["第二层：物理隔离双 API 与集群调度管控面 (crates/arb-control-api)"]
        AdminAPI["Admin-API (:8080 · RBAC / 密钥金库 / 策略调度器 / 节点内部认证 RPC)"]
        DeskAPI["Desk-API (:8081 · 物理只读接口 · 零写路由挂载 · RCU WebSocket 推送)"]
        Sched["ClusterFleetCoordinator (防脑裂 Fencing Lease + RTT 亲和调度 + 风控额度切分)"]
        AdminAPI <--> Sched
        Sched --> DeskAPI
    end

    subgraph Tier3["第三层：多机房纯血无头交易执行集群 (crates/arb-worker · 节点内 0.1µs 无锁分片)"]
        W1["worker-tokyo-01 (:9091 · 东京机房 · Binance RTT 2ms)"]
        W2["worker-hk-02 (:9092 · 香港机房 · OKX RTT 2ms)"]
        W3["worker-sg-03 (:9093 · 新加坡机房 · Bybit RTT 2ms)"]
    end

    AdminWeb -->|"REST 配置与热迁移调度"| AdminAPI
    DeskWeb <-->|"只读状态与 RCU WS 实时流"| DeskAPI
    W1 & W2 & W3 <-->|"X-Cluster-Node-Token 心跳 / 租约续期 / 本地 Outbox 回传"| AdminAPI
```

### 五大主动式分布式生产容灾机制 (`src/fleet/mod.rs`)
1. **防脑裂单调租约锁 (`Monotonic Fencing Lease Epoch`)**：网络抖动时绝不允许两台机器重复跑同一策略发双倍单！管控面吊销失联节点租约时立即递增 `lease_epoch`；原节点若心跳超时会自动进入本地安全冻结 (`Autonomous Safe-Hold`)，且任何携带旧 `lease_epoch` 的残留上报均被管控面以 `HTTP 409 Conflict` 拦截隔离。
2. **三模式智能策略分配与在线热迁移**：
   - `LatencyAffinity`（默认推荐）：根据各节点实测上报的交易所 RTT，自动把币安主力策略排到东京节点 (`2ms`)、OKX 策略排到香港节点 (`2ms`)、Bybit 策略排到新加坡节点 (`2ms`)；
   - `LeastLoaded`：按各节点 CPU 与已承载策略数自动负载均衡；
   - `ManualPin`：管理员在后台下拉框一键将任意策略固定或在线热迁移到指定机器。
3. **全局风控额度跨节点动态切分 (`Cluster-Wide Risk Quota Slicing`)**：若有 3 台在线 Worker，管控面自动将全局总持仓上限（如 `$25,000`）与日内止损预算动态切分下发到各节点，从数学上杜绝多节点并发突破总风控红线；任一节点或集群总回撤触线立即广播全局熔断 (`global_kill_switch`)。
4. **服务器维护优雅排空 (`Graceful Maintenance Drain`)**：升级机器前一键点击「优雅排空维护」，节点拒接新开仓、完成在途双腿对冲并将名下策略零中断热迁移至其他健康节点。
5. **节点内 `0.1 µs` 极致性能 + 管控面故障自治 (`Control-Plane Outage Resilience`)**：控制面绝不转发高频盘口 Tick！每个 `arb-worker` 直连交易所 WebSocket（且**仅按需订阅本节点租约分配到的币对**），内部通过 `crates/arb-runtime` 的 `$O(1)$ 倒排索引 + 一致性哈希多核分片 + 最新行情覆盖合并 + catch_unwind 策略崩溃沙箱` 实现微秒级成交；即便 `arb-control-api` 重启升级，交易节点仍凭租约与本地有界 `Outbox` 缓冲持续稳健运行并在恢复后自动补传成交账单。

---

## 快速启动与多进程集群部署

### 方式一：一键启动完整 5 进程真实前后端分离集群（推荐生产架构体验）

```bash
git clone https://github.com/dhlyf666666/cex-arbitrage-system.git
cd cex-arbitrage-system

# 一键编译并分别启动：
# 1) arb-control-api (Admin-API :8080 + Read-Only Desk-API :8081)
# 2) 3 个独立 OS 进程 arb-worker (worker-tokyo-01 :9091 / worker-hk-02 :9092 / worker-sg-03 :9093)
# 3) 独立前端服务 frontend/server.mjs (管理后台 Web :3000/admin + 实时观测端 Web :3001/desk)
./scripts/start-cluster.sh

# 一键干净停止所有集群进程
./scripts/stop-cluster.sh
```

### 方式二：按独立组件在多台服务器分别部署

```bash
# [管控服务器] 启动 Admin-API (:8080) 与物理只读 Desk-API (:8081)
ARB_CLUSTER_SECRET="your-prod-cluster-secret" \
cargo run --release --bin arb-control-api -- --host 0.0.0.0 --admin-port 8080 --desk-port 8081

# [东京交易服务器] 启动无头执行节点，自动注册并按交易所延迟承接策略租约
ARB_CLUSTER_SECRET="your-prod-cluster-secret" \
cargo run --release --bin arb-worker -- \
  --node-id worker-tokyo-01 --region ap-northeast-1 --zone apne1-az4 \
  --control-url http://<CONTROL_SERVER_IP>:8080 --listen-port 9091 --shards 8 \
  --binance-rtt-ms 2 --okx-rtt-ms 19 --bybit-rtt-ms 24

# [前端 Web 服务器] 启动独立前端（对接远程 Admin-API 与 Desk-API）
ARB_ADMIN_API_URL="http://<CONTROL_SERVER_IP>:8080" \
ARB_DESK_API_URL="http://<CONTROL_SERVER_IP>:8081" \
node frontend/server.mjs
```

### 方式三：Docker Compose 一键编排 5 容器完整集群

```bash
cp .env.example .env
# 一键拉起 arb-control-api + 3 台跨区 arb-worker + Nginx 独立前端容器 (:3000 / :3001)
docker compose up --build -d
```

### 运行代码规范检查与全工作区 24 项集成测试（含防脑裂 409 隔离与只读 API 校验）

```bash
node --check frontend/app.js && node --check frontend/server.mjs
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
