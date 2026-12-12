mod leverage;
pub use leverage::{AccountClaimedStrategySummary, AccountPoolUsageView, StrategyPoolConflict};

use std::collections::{HashMap, HashSet, VecDeque};
use std::env;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{anyhow, Result};
use chrono::Utc;
use dashmap::DashMap;
use parking_lot::RwLock;
use rust_decimal::Decimal;
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tracing::warn;
use uuid::Uuid;

use crate::config::{ExecutionMode, FeedMode, RiskConfig};
use crate::engine::ArbitrageEngine;
use crate::rules::{StrategyArchetype, StrategyInstance};
use crate::types::{
    AssignStrategyNodeRequest, ClusterRuntimeSnapshot, ExchangeId, ExecutionStatus,
    FailoverAuditEvent, FleetClusterSnapshot, FleetPolicyUpdateRequest, NodeRiskQuota,
    PlacementPolicy, PlaneNodeHealth, ShardWorkerSnapshot, StrategyAssignmentLease, StrategyKind,
    StrategySandboxSnapshot, WorkerCommandSyncResponse, WorkerHeartbeatRequest, WorkerNodeInfo,
    WorkerNodeStatus, WorkerRegisterRequest, WorkerRuntimeConfigSync, WorkerTelemetryAckResponse,
    WorkerTelemetryPushRequest,
};

pub const CLUSTER_TOKEN_HEADER: &str = "x-cluster-node-token";
pub const CLUSTER_TIMESTAMP_HEADER: &str = "x-cluster-timestamp";
pub const CLUSTER_SIGNATURE_HEADER: &str = "x-cluster-signature";
const DEFAULT_DEV_CLUSTER_SECRET: &str = "arb-cluster-hmac-v3-default";
const CLUSTER_HMAC_REPLAY_WINDOW_MS: i64 = 30_000;

/// 计算集群内部 RPC 请求的防重放 `HMAC-SHA-256(secret, "{timestamp_ms}:{method}:{path}")` 十六进制签名。
pub fn compute_cluster_rpc_hmac(
    secret: &str,
    timestamp_ms: i64,
    method: &str,
    path: &str,
) -> String {
    use hmac::{Hmac, Mac};
    use sha2::Sha256;
    let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(secret.as_bytes())
        .expect("HMAC accepts arbitrary secret length");
    mac.update(format!("{}:{}:{}", timestamp_ms, method.to_uppercase(), path).as_bytes());
    hex::encode(mac.finalize().into_bytes())
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Central Control-Plane Coordinator managing distributed `arb-worker` execution nodes,
/// fencing leases (`lease_epoch`), RTT latency-affinity placement, sliced risk budgets,
/// graceful node draining, and dead-node automatic failover.
#[derive(Clone)]
pub struct ClusterFleetCoordinator {
    cluster_secret: String,
    leverage_checks: Arc<RwLock<Vec<leverage::Check>>>,
    nodes: Arc<DashMap<String, WorkerNodeInfo>>,
    worker_runtimes: Arc<DashMap<String, ClusterRuntimeSnapshot>>,
    assignments: Arc<RwLock<HashMap<String, StrategyAssignmentLease>>>,
    failover_events: Arc<RwLock<VecDeque<FailoverAuditEvent>>>,
    pending_scenarios: Arc<DashMap<String, Vec<String>>>,
    auto_failover_enabled: Arc<AtomicBool>,
    cluster_paused: Arc<AtomicBool>,
    lease_ttl_ms: Arc<AtomicI64>,
    heartbeat_timeout_ms: Arc<AtomicI64>,
    admin_api_origin: Arc<RwLock<String>>,
    desk_api_origin: Arc<RwLock<String>>,
}

impl Default for ClusterFleetCoordinator {
    fn default() -> Self {
        Self::new()
    }
}

impl ClusterFleetCoordinator {
    pub fn new() -> Self {
        let secret = match env::var("ARB_CLUSTER_SECRET")
            .ok()
            .filter(|s| !s.trim().is_empty())
        {
            Some(s) => s,
            None => {
                warn!(
                    "ARB_CLUSTER_SECRET is not set — falling back to local development cluster secret. Always configure a strong ARB_CLUSTER_SECRET in production!"
                );
                DEFAULT_DEV_CLUSTER_SECRET.to_string()
            }
        };

        Self {
            cluster_secret: secret,
            leverage_checks: Arc::default(),
            nodes: Arc::new(DashMap::new()),
            worker_runtimes: Arc::new(DashMap::new()),
            assignments: Arc::new(RwLock::new(HashMap::new())),
            failover_events: Arc::new(RwLock::new(VecDeque::with_capacity(64))),
            pending_scenarios: Arc::new(DashMap::new()),
            auto_failover_enabled: Arc::new(AtomicBool::new(true)),
            cluster_paused: Arc::new(AtomicBool::new(false)),
            lease_ttl_ms: Arc::new(AtomicI64::new(10_000)),
            heartbeat_timeout_ms: Arc::new(AtomicI64::new(6_000)),
            admin_api_origin: Arc::new(RwLock::new("http://127.0.0.1:8080".to_string())),
            desk_api_origin: Arc::new(RwLock::new("http://127.0.0.1:8081".to_string())),
        }
    }

    pub fn cluster_secret(&self) -> &str {
        &self.cluster_secret
    }

    /// 检测当前集群密钥是否仍处于本地开发默认回退值。
    pub fn is_using_default_cluster_secret(&self) -> bool {
        self.cluster_secret == DEFAULT_DEV_CLUSTER_SECRET
    }

    pub fn verify_node_token(&self, token: Option<&str>) -> bool {
        token
            .map(|t| constant_time_eq(t.as_bytes(), self.cluster_secret.as_bytes()))
            .unwrap_or(false)
    }

    /// 校验集群内部 RPC 鉴权：若携带 `X-Cluster-Signature` 则强制校验 `±30s` 时间窗与防重放 HMAC，否则向下兼容常量时间节点令牌校验。
    pub fn verify_internal_rpc(
        &self,
        token: Option<&str>,
        timestamp_str: Option<&str>,
        signature_hex: Option<&str>,
        method: &str,
        path: &str,
    ) -> bool {
        if let (Some(ts_raw), Some(sig)) = (timestamp_str, signature_hex) {
            let Ok(ts_ms) = ts_raw.trim().parse::<i64>() else {
                return false;
            };
            let now_ms = Utc::now().timestamp_millis();
            if (now_ms - ts_ms).abs() > CLUSTER_HMAC_REPLAY_WINDOW_MS {
                return false;
            }
            let expected = compute_cluster_rpc_hmac(&self.cluster_secret, ts_ms, method, path);
            return constant_time_eq(sig.trim().as_bytes(), expected.as_bytes());
        }
        self.verify_node_token(token)
    }

    pub fn set_api_origins(&self, admin_origin: String, desk_origin: String) {
        *self.admin_api_origin.write() = admin_origin;
        *self.desk_api_origin.write() = desk_origin;
    }

    pub fn set_cluster_paused(&self, paused: bool) {
        self.cluster_paused.store(paused, Ordering::Relaxed);
    }

    pub fn is_cluster_paused(&self) -> bool {
        self.cluster_paused.load(Ordering::Relaxed)
    }

    /// 判断当前集群是否存在支持指定交易所的在线 `arb-worker` 执行节点。
    pub fn has_online_worker_for_exchange(&self, ex: ExchangeId) -> bool {
        self.nodes.iter().any(|entry| {
            entry.value().status == WorkerNodeStatus::Online
                && Self::worker_supports_exchange(entry.value(), ex)
        })
    }

    pub fn enqueue_sim_scenario(&self, scenario: &str) {
        let wanted_prefix = match scenario {
            "funding" => "derivatives_funding_lifecycle",
            "triangular" => "auto_graph_triangular",
            "wick_sniper" => "dislocation_wick_sniper",
            _ => "spatial_",
        };

        let lease_matched_node = self
            .assignments
            .read()
            .values()
            .find(|l| {
                l.enabled
                    && l.archetype_key.starts_with(wanted_prefix)
                    && l.assigned_node_id
                        .as_deref()
                        .and_then(|nid| self.nodes.get(nid))
                        .map(|n| n.status == WorkerNodeStatus::Online)
                        .unwrap_or(false)
            })
            .and_then(|l| l.assigned_node_id.clone());

        let target_opt = lease_matched_node
            .or_else(|| {
                self.nodes
                    .iter()
                    .find(|e| {
                        e.value().status == WorkerNodeStatus::Online
                            && !e.value().assigned_instance_ids.is_empty()
                    })
                    .map(|e| e.key().clone())
            })
            .or_else(|| {
                self.nodes
                    .iter()
                    .find(|e| e.value().status == WorkerNodeStatus::Online)
                    .map(|e| e.key().clone())
            });

        if let Some(nid) = target_opt {
            self.pending_scenarios
                .entry(nid)
                .or_default()
                .push(scenario.to_string());
        }
    }

    /// 向当前所有在线工作节点广播一条一次性内部控制指令（如触发节点本地样本库立即重训模型）。
    pub fn broadcast_worker_command(&self, cmd: &str) -> usize {
        let online_ids: Vec<String> = self
            .nodes
            .iter()
            .filter(|e| e.value().status == WorkerNodeStatus::Online)
            .map(|e| e.key().clone())
            .collect();
        let count = online_ids.len();
        for nid in online_ids {
            self.pending_scenarios
                .entry(nid)
                .or_default()
                .push(cmd.to_string());
        }
        count
    }

    pub fn online_worker_count(&self) -> usize {
        self.nodes
            .iter()
            .filter(|n| n.value().status == WorkerNodeStatus::Online)
            .count()
    }

    /// 从当前在线执行节点上报的交易所实测延迟中，选出指定交易所延迟最低的节点区域 `(region, node_id, rtt_ms)`。
    pub fn lowest_rtt_region_for_exchange(
        &self,
        exchange: ExchangeId,
    ) -> Option<(String, String, u64)> {
        self.nodes
            .iter()
            .filter(|entry| entry.value().status == WorkerNodeStatus::Online)
            .filter_map(|entry| {
                let info = entry.value();
                let rtt = info
                    .venue_latencies
                    .iter()
                    .find(|probe| probe.exchange == exchange)?
                    .rtt_ms;
                Some((info.region.clone(), info.node_id.clone(), rtt))
            })
            .min_by_key(|(_, _, rtt)| *rtt)
    }

    /// 汇总当前在线节点对各交易所的最低实测热连接 RTT，实时刷新账户注册表的内存延迟快照。
    fn sync_best_latencies_to_accounts(&self, engine: &ArbitrageEngine) {
        let best_list: Vec<(ExchangeId, String, String, u64)> = ExchangeId::ALL
            .iter()
            .filter_map(|&ex| {
                let (reg, nid, rtt) = self.lowest_rtt_region_for_exchange(ex)?;
                Some((ex, reg, nid, rtt))
            })
            .collect();
        engine
            .account_registry
            .sync_live_venue_latencies(&best_list);
    }

    pub fn determine_primary_affinity(archetype: StrategyArchetype) -> ExchangeId {
        match archetype {
            StrategyArchetype::AutoGraphTriangular | StrategyArchetype::StablecoinBridgeFx => {
                ExchangeId::Binance
            }
            StrategyArchetype::DerivativesFundingLifecycle
            | StrategyArchetype::CrossPerpFundingArb => ExchangeId::Okx,
            StrategyArchetype::DislocationWickSniper | StrategyArchetype::SpatialMakerTaker => {
                ExchangeId::Bybit
            }
            StrategyArchetype::SpatialTakerTaker
            | StrategyArchetype::PerpSpatialTaker
            | StrategyArchetype::PerpBasisMeanReversion
            | StrategyArchetype::VipVolumeRebalanceAssist
            | StrategyArchetype::QuantCrossSectionalMomentum
            | StrategyArchetype::QuantMicroObiReversal
            | StrategyArchetype::QuantVolatilityBreakout
            | StrategyArchetype::QuantSelfEvolvingMl => ExchangeId::Binance,
            StrategyArchetype::QuantOnchainLiquidationCascade => ExchangeId::Hyperliquid,
        }
    }

    pub fn determine_primary_affinity_for_instance(
        archetype: StrategyArchetype,
        allowed_exchanges: &[ExchangeId],
    ) -> ExchangeId {
        let default_ex = Self::determine_primary_affinity(archetype);
        if !allowed_exchanges.is_empty() && !allowed_exchanges.contains(&default_ex) {
            allowed_exchanges[0]
        } else {
            default_ex
        }
    }

    fn archetype_key(arch: StrategyArchetype) -> String {
        serde_json::to_value(arch)
            .ok()
            .and_then(|v| v.as_str().map(String::from))
            .unwrap_or_else(|| format!("{:?}", arch).to_lowercase())
    }

    fn record_failover_event(&self, ev: FailoverAuditEvent) {
        let mut guard = self.failover_events.write();
        if guard.len() >= 50 {
            guard.pop_back();
        }
        guard.push_front(ev);
    }

    /// Selects the optimal `Online` worker node according to `PlacementPolicy`, per-venue RTT, and load.
    fn pick_best_online_node(
        &self,
        policy: PlacementPolicy,
        pinned: Option<&str>,
        affinity_ex: ExchangeId,
        load_counts: &HashMap<String, usize>,
    ) -> Option<String> {
        let online_nodes: Vec<WorkerNodeInfo> = self
            .nodes
            .iter()
            .filter(|e| e.value().status == WorkerNodeStatus::Online)
            .map(|e| e.value().clone())
            .collect();

        if online_nodes.is_empty() {
            return None;
        }

        if policy == PlacementPolicy::ManualPin {
            if let Some(pin_id) = pinned {
                if online_nodes.iter().any(|n| n.node_id == pin_id) {
                    return Some(pin_id.to_string());
                }
                // Pinned node is offline or draining: only fail over if auto_failover_enabled is active
                if !self.auto_failover_enabled.load(Ordering::Relaxed) {
                    return None;
                }
            }
        }

        match policy {
            PlacementPolicy::LeastLoaded => online_nodes
                .into_iter()
                .min_by_key(|n| {
                    let assigned = *load_counts.get(&n.node_id).unwrap_or(&0) as i64;
                    let cpu = n
                        .cpu_usage_pct
                        .round()
                        .to_string()
                        .parse::<i64>()
                        .unwrap_or(10);
                    assigned * 35 + cpu
                })
                .map(|n| n.node_id),
            PlacementPolicy::LatencyAffinity | PlacementPolicy::ManualPin => online_nodes
                .into_iter()
                .min_by_key(|n| {
                    let rtt = n
                        .venue_latencies
                        .iter()
                        .find(|p| p.exchange == affinity_ex)
                        .map(|p| p.rtt_ms as i64)
                        .unwrap_or(50);
                    let assigned = *load_counts.get(&n.node_id).unwrap_or(&0) as i64;
                    let cpu = n
                        .cpu_usage_pct
                        .round()
                        .to_string()
                        .parse::<i64>()
                        .unwrap_or(10);
                    rtt * 12 + assigned * 18 + cpu
                })
                .map(|n| n.node_id),
        }
    }

    /// Reconciles all `StrategyInstance` assignments against currently `Online` worker nodes,
    /// bumping `lease_epoch` on migrations and slicing cluster-wide `NodeRiskQuota` budgets.
    pub fn reconcile_assignments(
        &self,
        instances: &[StrategyInstance],
        risk_cfg: &RiskConfig,
        circuit_breaker_active: bool,
        cb_reason: Option<String>,
        trigger_note: Option<&str>,
    ) -> Vec<FailoverAuditEvent> {
        self.reconcile_assignments_with_registry(
            instances,
            None,
            risk_cfg,
            circuit_breaker_active,
            cb_reason,
            trigger_note,
        )
    }

    pub fn reconcile_assignments_with_registry(
        &self,
        instances: &[StrategyInstance],
        registry: Option<&crate::accounts::AccountRegistry>,
        risk_cfg: &RiskConfig,
        circuit_breaker_active: bool,
        cb_reason: Option<String>,
        trigger_note: Option<&str>,
    ) -> Vec<FailoverAuditEvent> {
        let now_ms = Utc::now().timestamp_millis();
        let ttl = self.lease_ttl_ms.load(Ordering::Relaxed);
        let auto_fo = self.auto_failover_enabled.load(Ordering::Relaxed);
        let mut generated_events = Vec::new();

        let online_set: HashSet<String> = self
            .nodes
            .iter()
            .filter(|e| e.value().status == WorkerNodeStatus::Online)
            .map(|e| e.key().clone())
            .collect();

        let mut assign_guard = self.assignments.write();
        let valid_ids: HashSet<String> = instances.iter().map(|i| i.instance_id.clone()).collect();
        assign_guard.retain(|k, _| valid_ids.contains(k));

        // Seed current load counts for Online nodes
        let mut load_counts: HashMap<String, usize> = HashMap::new();
        for nid in &online_set {
            load_counts.insert(nid.clone(), 0);
        }
        for lease in assign_guard.values() {
            if lease.enabled {
                if let Some(ref cur_node) = lease.assigned_node_id {
                    if online_set.contains(cur_node) {
                        *load_counts.entry(cur_node.clone()).or_insert(0) += 1;
                    }
                }
            }
        }

        for inst in instances {
            let allowed_ex = inst.allowed_exchanges(registry);
            let primary_ex = inst.primary_exchange(registry);
            let target_exs = inst.target_exchanges(registry);
            let affinity = match inst.archetype {
                StrategyArchetype::SpatialMakerTaker | StrategyArchetype::DislocationWickSniper
                    if !target_exs.is_empty() =>
                {
                    Self::determine_primary_affinity_for_instance(inst.archetype, &target_exs)
                }
                _ if inst.archetype.is_cross_exchange() && primary_ex.is_some() => {
                    primary_ex.unwrap()
                }
                _ => Self::determine_primary_affinity_for_instance(inst.archetype, &allowed_ex),
            };
            let arch_str = Self::archetype_key(inst.archetype);
            let stage_str = serde_json::to_value(inst.stage)
                .ok()
                .and_then(|v| v.as_str().map(String::from))
                .unwrap_or_else(|| "production_live".to_string());
            let depth_str = serde_json::to_value(inst.depth_tier)
                .ok()
                .and_then(|v| v.as_str().map(String::from))
                .unwrap_or_else(|| "l2_top5".to_string());

            let rem_loss_budget = inst.remaining_loss_budget_usd(Decimal::ZERO);
            let effective_enabled =
                inst.enabled && rem_loss_budget.is_none_or(|rem| rem > Decimal::ZERO);

            let entry = assign_guard
                .entry(inst.instance_id.clone())
                .or_insert_with(|| StrategyAssignmentLease {
                    instance_id: inst.instance_id.clone(),
                    strategy_name: inst.name.clone(),
                    archetype_key: arch_str.clone(),
                    stage_key: stage_str.clone(),
                    assigned_node_id: None,
                    pinned_node_id: None,
                    placement_policy: PlacementPolicy::LatencyAffinity,
                    primary_venue_affinity: affinity,
                    lease_epoch: 1,
                    lease_expires_at_ms: now_ms + ttl,
                    symbols: inst.symbols.clone(),
                    account_ids: inst.account_ids.clone(),
                    primary_exchange: primary_ex,
                    target_exchanges: target_exs.clone(),
                    allowed_exchanges: allowed_ex.clone(),
                    depth_tier_key: depth_str.clone(),
                    min_net_spread_bps: inst.min_net_spread_bps,
                    order_notional_usd: inst.order_notional_usd,
                    allocated_capital_usd: inst.allocated_capital_usd,
                    enabled: effective_enabled,
                    max_loss_usd: inst.max_loss_usd,
                    remaining_loss_budget_usd: rem_loss_budget,
                    target_leverage: inst.effective_target_leverage(),
                    pause_new_orders: inst.pause_new_orders,
                    claimed_accounts: std::collections::BTreeMap::new(),
                });

            // Sync latest strategy parameters
            entry.strategy_name = inst.name.clone();
            entry.archetype_key = arch_str;
            entry.stage_key = stage_str;
            entry.primary_venue_affinity = affinity;
            entry.symbols = inst.symbols.clone();
            entry.account_ids = inst.account_ids.clone();
            entry.primary_exchange = primary_ex;
            entry.target_exchanges = target_exs;
            entry.allowed_exchanges = allowed_ex;
            entry.depth_tier_key = depth_str;
            entry.min_net_spread_bps = inst.min_net_spread_bps;
            entry.order_notional_usd = inst.order_notional_usd;
            entry.allocated_capital_usd = inst.allocated_capital_usd;
            entry.enabled = effective_enabled;
            entry.max_loss_usd = inst.max_loss_usd;
            entry.remaining_loss_budget_usd = rem_loss_budget;
            entry.target_leverage = inst.effective_target_leverage();
            entry.pause_new_orders = inst.pause_new_orders;

            if !effective_enabled || online_set.is_empty() {
                if online_set.is_empty() {
                    entry.assigned_node_id = None;
                }
                continue;
            }

            // Check if current assigned node is still Online, if a ManualPin node came Online,
            // or if a newly registered Online worker offers >= 5ms lower RTT for LatencyAffinity!
            let prev_node = entry.assigned_node_id.clone();
            let needs_reassignment = match &prev_node {
                Some(nid) => {
                    if !online_set.contains(nid) {
                        auto_fo
                            || self
                                .nodes
                                .get(nid)
                                .map(|n| n.status == WorkerNodeStatus::Draining)
                                .unwrap_or(false)
                    } else if entry.placement_policy == PlacementPolicy::ManualPin {
                        entry
                            .pinned_node_id
                            .as_deref()
                            .is_some_and(|p| p != nid && online_set.contains(p))
                    } else if entry.placement_policy == PlacementPolicy::LatencyAffinity {
                        let cur_rtt = self
                            .nodes
                            .get(nid)
                            .and_then(|n| {
                                n.venue_latencies
                                    .iter()
                                    .find(|p| p.exchange == affinity)
                                    .map(|p| p.rtt_ms)
                            })
                            .unwrap_or(50);
                        let min_online_rtt = self
                            .nodes
                            .iter()
                            .filter(|e| e.value().status == WorkerNodeStatus::Online)
                            .filter_map(|e| {
                                e.value()
                                    .venue_latencies
                                    .iter()
                                    .find(|p| p.exchange == affinity)
                                    .map(|p| p.rtt_ms)
                            })
                            .min()
                            .unwrap_or(cur_rtt);
                        cur_rtt > min_online_rtt.saturating_add(4)
                    } else {
                        false
                    }
                }
                None => true,
            };

            if needs_reassignment {
                if let Some(ref old_id) = prev_node {
                    if let Some(c) = load_counts.get_mut(old_id) {
                        *c = c.saturating_sub(1);
                    }
                }
                let chosen = self.pick_best_online_node(
                    entry.placement_policy,
                    entry.pinned_node_id.as_deref(),
                    affinity,
                    &load_counts,
                );
                if chosen != prev_node {
                    if let Some(ref new_id) = chosen {
                        *load_counts.entry(new_id.clone()).or_insert(0) += 1;
                        entry.lease_epoch += 1;
                        entry.lease_expires_at_ms = now_ms + ttl;

                        if let Some(old_id) = prev_node {
                            let ev = FailoverAuditEvent {
                                event_id: Uuid::new_v4(),
                                timestamp_ms: now_ms,
                                instance_id: entry.instance_id.clone(),
                                strategy_name: entry.strategy_name.clone(),
                                from_node_id: old_id,
                                to_node_id: new_id.clone(),
                                new_lease_epoch: entry.lease_epoch,
                                trigger_reason: trigger_note
                                    .unwrap_or("Automated affinity/failover lease migration")
                                    .to_string(),
                            };
                            self.record_failover_event(ev.clone());
                            generated_events.push(ev);
                        }
                    }
                    entry.assigned_node_id = chosen;
                }
            } else {
                entry.lease_expires_at_ms = now_ms + ttl;
            }
        }

        // Update each worker node's assigned_instance_ids and slice Global Risk Quotas safely across Online nodes
        let online_count_dec = Decimal::from(online_set.len().max(1) as u64);
        let sliced_exposure = (risk_cfg.max_total_exposure_usd / online_count_dec).round_dp(2);
        let sliced_drawdown = (risk_cfg.max_daily_drawdown_usd / online_count_dec).round_dp(2);

        for mut node_ref in self.nodes.iter_mut() {
            let nid = node_ref.node_id.clone();
            let mut my_insts: Vec<String> = assign_guard
                .values()
                .filter(|l| l.enabled && l.assigned_node_id.as_deref() == Some(nid.as_str()))
                .map(|l| l.instance_id.clone())
                .collect();
            my_insts.sort();
            node_ref.assigned_instance_ids = my_insts;
            node_ref.risk_quota = NodeRiskQuota {
                max_order_notional_usd: risk_cfg.max_order_notional_usd,
                allocated_exposure_quota_usd: sliced_exposure,
                allocated_drawdown_budget_usd: sliced_drawdown,
                global_trading_paused: self.cluster_paused.load(Ordering::Relaxed),
                global_kill_switch: circuit_breaker_active,
                global_kill_reason: cb_reason.clone(),
            };
            if node_ref.status == WorkerNodeStatus::Draining
                && node_ref.assigned_instance_ids.is_empty()
            {
                node_ref.status = WorkerNodeStatus::Drained;
            }
        }

        generated_events
    }

    fn resolve_exchange_creds(
        &self,
        ex: ExchangeId,
        engine: &ArbitrageEngine,
    ) -> (Option<String>, Option<String>, Option<String>) {
        // 1. Prefer AES-256-GCM AccountRegistry primary enabled subaccount if keys are stored (AstralX supports single API Key)
        if let Some(acc) = engine.account_registry.primary_for_exchange(ex) {
            if !acc.encrypted_api_key.is_empty()
                && (ex == ExchangeId::Astralx || !acc.encrypted_api_secret.is_empty())
            {
                if let Ok((k, s, p)) = engine.account_registry.decrypt_credentials(&acc.account_id)
                {
                    let clean = |v: String| {
                        let t = v.trim().to_string();
                        if t.is_empty() {
                            None
                        } else {
                            Some(t)
                        }
                    };
                    return (clean(k), clean(s), clean(p));
                }
            }
        }

        // 2. Fallback to runtime CredentialVault
        let v = engine.credential_vault.get();
        match ex {
            ExchangeId::Binance => (v.binance_key, v.binance_secret, None),
            ExchangeId::Okx => (v.okx_key, v.okx_secret, v.okx_passphrase),
            ExchangeId::Bybit => (v.bybit_key, v.bybit_secret, None),
            ExchangeId::Astralx => (v.astralx_key, v.astralx_secret, None),
            ExchangeId::Hotcoin => (v.hotcoin_key, v.hotcoin_secret, None),
            ExchangeId::Hyperliquid => (v.hyperliquid_key, v.hyperliquid_secret, None),
        }
    }

    /// 判断指定工作节点是否已编译支持给定的扩展交易所（基础三所默认全版本兼容，扩展所按节点上报的 RTT 探测列表识别）。
    fn worker_supports_exchange(node: &WorkerNodeInfo, ex: ExchangeId) -> bool {
        match ex {
            ExchangeId::Binance | ExchangeId::Okx | ExchangeId::Bybit => true,
            ExchangeId::Astralx | ExchangeId::Hotcoin | ExchangeId::Hyperliquid => {
                node.venue_latencies.iter().any(|p| p.exchange == ex)
            }
        }
    }

    /// 按目标工作节点的交易所枚举兼容能力裁剪下发租约中的交易所字段，保障滚动升级期间旧版 `arb-worker` 反序列化零报错。
    fn sanitize_lease_for_worker(
        mut lease: StrategyAssignmentLease,
        node: &WorkerNodeInfo,
    ) -> StrategyAssignmentLease {
        lease
            .allowed_exchanges
            .retain(|ex| Self::worker_supports_exchange(node, *ex));
        lease
            .target_exchanges
            .retain(|ex| Self::worker_supports_exchange(node, *ex));
        if let Some(pex) = lease.primary_exchange {
            if !Self::worker_supports_exchange(node, pex) {
                lease.primary_exchange = lease.allowed_exchanges.first().copied();
            }
        }
        if !Self::worker_supports_exchange(node, lease.primary_venue_affinity) {
            lease.primary_venue_affinity = lease
                .allowed_exchanges
                .first()
                .copied()
                .unwrap_or(ExchangeId::Binance);
        }
        lease
    }

    fn build_sync_response(
        &self,
        node_id: &str,
        engine: &ArbitrageEngine,
    ) -> Result<WorkerCommandSyncResponse> {
        let mut node = self
            .nodes
            .get(node_id)
            .ok_or_else(|| anyhow!("Worker node '{}' is not registered", node_id))?
            .clone();
        node.risk_quota.global_trading_paused = self.cluster_paused.load(Ordering::Relaxed);
        let mut assigned_leases: Vec<StrategyAssignmentLease> = self
            .assignments
            .read()
            .values()
            .filter(|l| l.enabled && l.assigned_node_id.as_deref() == Some(node_id))
            .filter_map(|l| {
                engine
                    .rule_engine
                    .filter_lease_by_rules(l, &engine.account_registry)
            })
            .map(|l| Self::sanitize_lease_for_worker(l, &node))
            .collect();
        let pending_sim_scenarios = self
            .pending_scenarios
            .remove(node_id)
            .map(|(_, v)| v)
            .unwrap_or_default();

        let cfg = engine.config_mgr.get();
        let rk_snap = engine.risk_engine.status_snapshot();
        let isolated_venues: Vec<ExchangeId> = rk_snap
            .isolated_venues
            .into_iter()
            .filter(|ex| Self::worker_supports_exchange(&node, *ex))
            .collect();
        let drain_requested = matches!(
            node.status,
            WorkerNodeStatus::Draining | WorkerNodeStatus::Drained
        );
        let (leased_feed_exchanges, leased_live_exchanges) = Self::collect_worker_leased_exchanges(
            &assigned_leases,
            cfg.execution_mode,
            drain_requested,
        );
        let (binance_key, binance_secret, _) = self.resolve_scoped_creds(
            ExchangeId::Binance,
            &leased_feed_exchanges,
            &leased_live_exchanges,
            engine,
        );
        let (okx_key, okx_secret, okx_passphrase) = self.resolve_scoped_creds(
            ExchangeId::Okx,
            &leased_feed_exchanges,
            &leased_live_exchanges,
            engine,
        );
        let (bybit_key, bybit_secret, _) = self.resolve_scoped_creds(
            ExchangeId::Bybit,
            &leased_feed_exchanges,
            &leased_live_exchanges,
            engine,
        );
        let (astralx_key, astralx_secret, _) = self.resolve_scoped_creds(
            ExchangeId::Astralx,
            &leased_feed_exchanges,
            &leased_live_exchanges,
            engine,
        );
        let (hotcoin_key, hotcoin_secret, _) = self.resolve_scoped_creds(
            ExchangeId::Hotcoin,
            &leased_feed_exchanges,
            &leased_live_exchanges,
            engine,
        );
        let (hyperliquid_key, hyperliquid_secret, _) = self.resolve_scoped_creds(
            ExchangeId::Hyperliquid,
            &leased_feed_exchanges,
            &leased_live_exchanges,
            engine,
        );

        let all_insts = engine.rule_engine.list_instances();
        let enable_maker_taker = all_insts
            .iter()
            .any(|i| i.enabled && i.archetype == StrategyArchetype::SpatialMakerTaker);
        let enable_perp_basis = all_insts.iter().any(|i| {
            i.enabled
                && matches!(
                    i.archetype,
                    StrategyArchetype::SpatialTakerTaker
                        | StrategyArchetype::PerpSpatialTaker
                        | StrategyArchetype::PerpBasisMeanReversion
                        | StrategyArchetype::DerivativesFundingLifecycle
                        | StrategyArchetype::CrossPerpFundingArb
                        | StrategyArchetype::QuantCrossSectionalMomentum
                        | StrategyArchetype::QuantMicroObiReversal
                        | StrategyArchetype::QuantVolatilityBreakout
                        | StrategyArchetype::QuantSelfEvolvingMl
                )
        });

        let live_perp_positions = if cfg.execution_mode == ExecutionMode::Live {
            let mut list = Vec::new();
            for w in engine.portfolio.snapshot_wallets(&engine.store) {
                for (sym, qty) in w.perp_positions {
                    if !qty.is_zero() {
                        list.push((w.exchange, sym, qty));
                    }
                }
            }
            list
        } else {
            Vec::new()
        };

        // 保留原始租约的平仓凭据，仅对新开仓下发已核验的合约范围与抢占子账户凭据。
        let perp_bundle = if cfg.execution_mode == ExecutionMode::Live {
            let checks_legs = node.tags.iter().any(|tag| tag == "perp-leverage-v1");
            self.verified_perp_bundle(engine, &mut assigned_leases, checks_legs)
        } else {
            for lease in &mut assigned_leases {
                if let Some(inst) = engine.rule_engine.get_instance(&lease.instance_id) {
                    lease.target_leverage = inst.effective_target_leverage();
                    lease.pause_new_orders = inst.pause_new_orders;
                }
            }
            leverage::VerifiedPerpBundle::default()
        };
        let runtime_config = WorkerRuntimeConfigSync {
            verified_perps: perp_bundle.verified_perps,
            verified_perp_accounts: perp_bundle.verified_perp_accounts,
            account_credentials: perp_bundle.account_credentials,
            execution_mode: match cfg.execution_mode {
                ExecutionMode::Live => "live".to_string(),
                ExecutionMode::Paper => "paper".to_string(),
            },
            feed_mode: match cfg.feed_mode {
                FeedMode::Simulated => "simulated".to_string(),
                FeedMode::Live => "live".to_string(),
                FeedMode::HybridAuto => "hybrid_auto".to_string(),
            },
            spatial_min_net_spread_bps: cfg.strategies.spatial.min_net_spread_bps,
            spatial_target_notional_usd: cfg.strategies.spatial.target_notional_usd,
            spatial_slippage_buffer_bps: cfg.strategies.spatial.slippage_buffer_bps,
            enable_maker_taker,
            enable_perp_basis,
            funding_min_rate_bps: cfg.strategies.funding.min_funding_rate_bps,
            funding_min_apr_pct: cfg.strategies.funding.min_annualized_yield_pct,
            funding_target_notional_usd: cfg.strategies.funding.target_notional_usd,
            triangular_min_net_profit_bps: cfg.strategies.triangular.min_net_profit_bps,
            triangular_target_notional_usd: cfg.strategies.triangular.target_notional_usd,
            dislocation_min_bps: cfg.strategies.dislocation.min_dislocation_bps,
            dislocation_target_notional_usd: cfg.strategies.dislocation.target_notional_usd,
            binance_spot_taker_bps: cfg.exchanges.binance.taker_fee_bps,
            okx_spot_taker_bps: cfg.exchanges.okx.taker_fee_bps,
            bybit_spot_taker_bps: cfg.exchanges.bybit.taker_fee_bps,
            astralx_spot_taker_bps: cfg.exchanges.astralx.taker_fee_bps,
            hotcoin_spot_taker_bps: cfg.exchanges.hotcoin.taker_fee_bps,
            hyperliquid_spot_taker_bps: cfg.exchanges.hyperliquid.taker_fee_bps,
            isolated_venues,
            wallet_overrides: engine.catalog.list_non_default_wallets(),
            binance_key,
            binance_secret,
            okx_key,
            okx_secret,
            okx_passphrase,
            bybit_key,
            bybit_secret,
            astralx_key,
            astralx_secret,
            hotcoin_key,
            hotcoin_secret,
            hyperliquid_key,
            hyperliquid_secret,
            funding_perp_pairs: engine.position_mgr.funding_perp_pairs(),
            live_perp_positions,
        };

        Ok(WorkerCommandSyncResponse {
            ok: true,
            node_id: node.node_id,
            status: node.status,
            config_version: engine.config_mgr.version(),
            node_lease_epoch: node.lease_epoch,
            lease_expires_at_ms: node.lease_expires_at_ms,
            drain_requested,
            risk_quota: node.risk_quota,
            assigned_leases,
            pending_sim_scenarios,
            runtime_config: Some(runtime_config),
        })
    }

    /// 汇总目标工作节点当前活跃租约所涉及的行情订阅交易所集合与实盘交易授权交易所集合（最小权限原则）。
    fn collect_worker_leased_exchanges(
        leases: &[StrategyAssignmentLease],
        exec_mode: ExecutionMode,
        drain_requested: bool,
    ) -> (HashSet<ExchangeId>, HashSet<ExchangeId>) {
        let mut feed_set = HashSet::new();
        let mut live_set = HashSet::new();
        if drain_requested {
            return (feed_set, live_set);
        }
        for lease in leases.iter().filter(|l| l.enabled) {
            let is_live_lease = exec_mode == ExecutionMode::Live
                && matches!(lease.stage_key.as_str(), "canary_live" | "production_live");
            for ex in lease
                .allowed_exchanges
                .iter()
                .chain(lease.target_exchanges.iter())
                .chain(lease.primary_exchange.iter())
            {
                feed_set.insert(*ex);
                if is_live_lease {
                    live_set.insert(*ex);
                }
            }
        }
        (feed_set, live_set)
    }

    /// 按工作节点活跃租约最小权限裁剪交易所密钥：仅向持有实盘租约的交易所下发私钥（AstralX 行情鉴权在持有该所租约时仅下发只读/单 Key）。
    fn resolve_scoped_creds(
        &self,
        ex: ExchangeId,
        leased_feed: &HashSet<ExchangeId>,
        leased_live: &HashSet<ExchangeId>,
        engine: &ArbitrageEngine,
    ) -> (Option<String>, Option<String>, Option<String>) {
        if leased_live.contains(&ex) {
            return self.resolve_exchange_creds(ex, engine);
        }
        if ex == ExchangeId::Astralx && leased_feed.contains(&ExchangeId::Astralx) {
            let (key, _, _) = self.resolve_exchange_creds(ExchangeId::Astralx, engine);
            return (key, None, None);
        }
        (None, None, None)
    }

    pub fn register_worker(
        &self,
        req: WorkerRegisterRequest,
        engine: &ArbitrageEngine,
    ) -> Result<WorkerCommandSyncResponse> {
        let now_ms = Utc::now().timestamp_millis();
        let ttl = self.lease_ttl_ms.load(Ordering::Relaxed);
        let next_epoch = self
            .nodes
            .get(&req.node_id)
            .map(|existing| existing.lease_epoch + 1)
            .unwrap_or(1);

        let info = WorkerNodeInfo {
            node_id: req.node_id.clone(),
            hostname: req.hostname,
            region: req.region,
            zone: req.zone,
            listen_addr: req.listen_addr,
            status: WorkerNodeStatus::Online,
            worker_shards: req.worker_shards.clamp(1, 32),
            cpu_usage_pct: Decimal::ZERO,
            memory_mb: 0,
            active_ws_streams: 0,
            venue_latencies: req.venue_latencies,
            tags: req.tags,
            assigned_instance_ids: Vec::new(),
            lease_epoch: next_epoch,
            lease_expires_at_ms: now_ms + ttl,
            last_heartbeat_ms: now_ms,
            registered_at_ms: now_ms,
            risk_quota: NodeRiskQuota::default(),
            processed_ticks_total: 0,
            opportunities_total: 0,
            fills_total: 0,
            realized_pnl_usd: Decimal::ZERO,
            current_exposure_usd: Decimal::ZERO,
            outbox_buffered: 0,
            binary_version: req.binary_version,
        };
        self.nodes.insert(req.node_id.clone(), info);
        self.sync_best_latencies_to_accounts(engine);

        let cfg = engine.config_mgr.get();
        let rk_snap = engine.risk_engine.status_snapshot();
        let _ = self.reconcile_assignments_with_registry(
            &engine.rule_engine.list_instances(),
            Some(&engine.account_registry),
            &cfg.risk,
            rk_snap.circuit_breaker_active,
            rk_snap.circuit_breaker_reason,
            Some("Worker node joined cluster"),
        );

        self.build_sync_response(&req.node_id, engine)
    }

    pub fn heartbeat_worker(
        &self,
        req: WorkerHeartbeatRequest,
        engine: &ArbitrageEngine,
    ) -> Result<WorkerCommandSyncResponse> {
        let now_ms = Utc::now().timestamp_millis();
        let ttl = self.lease_ttl_ms.load(Ordering::Relaxed);
        if let Some(rt) = req.shard_runtime {
            self.worker_runtimes.insert(req.node_id.clone(), rt);
        }

        let revived = {
            let Some(mut node) = self.nodes.get_mut(&req.node_id) else {
                return Err(anyhow!(
                    "Unknown worker node '{}'; must call /register first",
                    req.node_id
                ));
            };
            let was_offline = node.status == WorkerNodeStatus::Offline;
            if was_offline {
                node.status = WorkerNodeStatus::Online;
                node.lease_epoch += 1;
            }
            node.cpu_usage_pct = req.cpu_usage_pct;
            node.memory_mb = req.memory_mb;
            node.worker_shards = req.worker_shards.clamp(1, 32);
            node.active_ws_streams = req.active_ws_streams;
            if !req.venue_latencies.is_empty() {
                node.venue_latencies = req.venue_latencies;
            }
            node.processed_ticks_total = req.processed_ticks_total;
            node.opportunities_total = req.opportunities_total;
            node.fills_total = req.fills_total;
            node.realized_pnl_usd = req.realized_pnl_usd;
            node.current_exposure_usd = req.current_exposure_usd;
            node.outbox_buffered = req.outbox_buffered;
            node.last_heartbeat_ms = now_ms;
            node.lease_expires_at_ms = now_ms + ttl;

            if node.status == WorkerNodeStatus::Draining
                && req.in_flight_legs == 0
                && node.assigned_instance_ids.is_empty()
            {
                node.status = WorkerNodeStatus::Drained;
            }
            was_offline
        };
        self.sync_best_latencies_to_accounts(engine);

        let cfg = engine.config_mgr.get();
        let rk_snap = engine.risk_engine.status_snapshot();
        let _ = self.reconcile_assignments_with_registry(
            &engine.rule_engine.list_instances(),
            Some(&engine.account_registry),
            &cfg.risk,
            rk_snap.circuit_breaker_active,
            rk_snap.circuit_breaker_reason,
            if revived {
                Some("Worker node recovered from offline partition")
            } else {
                None
            },
        );

        self.build_sync_response(&req.node_id, engine)
    }

    /// Enforces Split-Brain Fencing on incoming worker telemetry & trade fills.
    /// If a partitioned zombie node reports with a stale `node_lease_epoch`, rejects with `stale_lease_fenced = true`.
    pub fn ingest_worker_telemetry(
        &self,
        req: WorkerTelemetryPushRequest,
        engine: &ArbitrageEngine,
    ) -> WorkerTelemetryAckResponse {
        let Some(mut node) = self.nodes.get_mut(&req.node_id) else {
            return WorkerTelemetryAckResponse {
                ok: false,
                stale_lease_fenced: true,
                expected_lease_epoch: 0,
                message: format!("Unregistered node '{}'", req.node_id),
            };
        };

        if node.status == WorkerNodeStatus::Offline || req.node_lease_epoch < node.lease_epoch {
            return WorkerTelemetryAckResponse {
                ok: false,
                stale_lease_fenced: true,
                expected_lease_epoch: node.lease_epoch,
                message: format!(
                    "Fencing rejection: reported lease_epoch {} < active epoch {} (node status {:?})",
                    req.node_lease_epoch, node.lease_epoch, node.status
                ),
            };
        }

        let leased_inst_ids = node.assigned_instance_ids.clone();
        node.processed_ticks_total = req.processed_ticks_total;
        node.active_ws_streams = req.active_ws_streams;
        node.current_exposure_usd = req.current_exposure_usd;
        node.realized_pnl_usd = req.realized_pnl_usd;
        node.fills_total += req.executions.len() as u64;
        drop(node);

        let sys_cfg = engine.config_mgr.get();
        let mut accepted_opps = 0u64;

        // 汇总工作节点上报的去重有效套利机会，并同步归因至各实盘与影子策略实例的运行态遥测
        for opp in req.opportunities {
            if engine.ingest_remote_opportunity(opp.clone()) {
                accepted_opps += 1;
                engine.rule_engine.observe_opportunity_for_instances(
                    &opp,
                    Some(&engine.account_registry),
                    Some(&leased_inst_ids),
                    true,
                );
            }
        }
        if accepted_opps > 0 {
            if let Some(mut node_mut) = self.nodes.get_mut(&req.node_id) {
                node_mut.opportunities_total += accepted_opps;
            }
        }
        for mut exec in req.executions {
            // 仅认可本节点获配的实例，失效租约的回报仍保留成交事实。
            exec.execution_instance_id = exec.execution_instance_id.filter(|id| leased_inst_ids.contains(id));
            if !exec.notes.contains(&req.node_id) {
                exec.notes = format!("[node:{}] {}", req.node_id, exec.notes);
            }

            if sys_cfg.execution_mode == ExecutionMode::Paper {
                for leg in exec.leg_results.iter().chain(exec.rollback_results.iter()) {
                    if leg.success && leg.filled_qty > Decimal::ZERO {
                        engine.portfolio.apply_fill(
                            leg.exchange,
                            &leg.symbol,
                            leg.instrument,
                            leg.side,
                            leg.filled_qty,
                            leg.avg_fill_price,
                            leg.fee_usd,
                        );
                    }
                }
            }

            if exec.status == ExecutionStatus::Filled && exec.strategy == StrategyKind::FundingRate
            {
                let f_hours = exec
                    .leg_results
                    .iter()
                    .filter(|l| l.instrument == crate::types::InstrumentType::Perp)
                    .filter_map(|l| {
                        engine
                            .catalog
                            .get(l.exchange, &l.symbol, crate::types::InstrumentType::Perp)
                            .map(|s| s.funding_interval_hours)
                    })
                    .min()
                    .unwrap_or(8);
                engine.position_mgr.record_funding_entry_with_interval(
                    &exec,
                    sys_cfg.strategies.funding.min_annualized_yield_pct,
                    f_hours,
                );
            }

            engine.rule_engine.attribute_execution_to_instances(
                &exec,
                Some(&engine.account_registry),
                Some(&leased_inst_ids),
                true,
            );

            engine.record_execution(exec);
        }

        // Cluster-Wide Aggregate Exposure & Drawdown Check
        let cluster_pnl: Decimal = self.nodes.iter().map(|n| n.value().realized_pnl_usd).sum();
        if cluster_pnl < -sys_cfg.risk.max_daily_drawdown_usd
            && !engine.risk_engine.is_circuit_breaker_active()
        {
            engine.risk_engine.trip_circuit_breaker(format!(
                "Cluster-wide aggregate net loss ${:.2} breached global limit ${:.2}",
                cluster_pnl.abs(),
                sys_cfg.risk.max_daily_drawdown_usd
            ));
        }

        WorkerTelemetryAckResponse {
            ok: true,
            stale_lease_fenced: false,
            expected_lease_epoch: req.node_lease_epoch,
            message: "Telemetry ingested".to_string(),
        }
    }

    pub fn assign_strategy(
        &self,
        req: AssignStrategyNodeRequest,
        engine: &ArbitrageEngine,
    ) -> Result<StrategyAssignmentLease> {
        let now_ms = Utc::now().timestamp_millis();
        let ttl = self.lease_ttl_ms.load(Ordering::Relaxed);

        if req.placement_policy == PlacementPolicy::ManualPin {
            let target = req
                .target_node_id
                .as_deref()
                .ok_or_else(|| anyhow!("target_node_id is required for ManualPin policy"))?;
            let node = self
                .nodes
                .get(target)
                .ok_or_else(|| anyhow!("Target worker node '{}' not found", target))?;
            if node.status != WorkerNodeStatus::Online {
                return Err(anyhow!(
                    "Target worker node '{}' is {:?} — cannot pin strategy to non-Online node",
                    target,
                    node.status
                ));
            }
        }

        // Ensure baseline assignments exist
        let cfg = engine.config_mgr.get();
        let rk_snap = engine.risk_engine.status_snapshot();
        let _ = self.reconcile_assignments_with_registry(
            &engine.rule_engine.list_instances(),
            Some(&engine.account_registry),
            &cfg.risk,
            rk_snap.circuit_breaker_active,
            rk_snap.circuit_breaker_reason.clone(),
            None,
        );

        let updated = {
            let mut guard = self.assignments.write();
            let lease = guard
                .get_mut(&req.instance_id)
                .ok_or_else(|| anyhow!("Strategy instance '{}' not found", req.instance_id))?;

            let old_node = lease.assigned_node_id.clone();
            lease.placement_policy = req.placement_policy;
            if req.placement_policy == PlacementPolicy::ManualPin {
                lease.pinned_node_id = req.target_node_id.clone();
                if lease.assigned_node_id != req.target_node_id {
                    lease.assigned_node_id = req.target_node_id.clone();
                    lease.lease_epoch += 1;
                    lease.lease_expires_at_ms = now_ms + ttl;
                    if let (Some(from_id), Some(to_id)) = (old_node, req.target_node_id) {
                        self.record_failover_event(FailoverAuditEvent {
                            event_id: Uuid::new_v4(),
                            timestamp_ms: now_ms,
                            instance_id: lease.instance_id.clone(),
                            strategy_name: lease.strategy_name.clone(),
                            from_node_id: from_id,
                            to_node_id: to_id,
                            new_lease_epoch: lease.lease_epoch,
                            trigger_reason: "Operator live strategy migration (ManualPin)"
                                .to_string(),
                        });
                    }
                }
            } else {
                lease.pinned_node_id = None;
                // Clear assigned_node_id momentarily so reconcile_assignments re-evaluates optimal node
                lease.assigned_node_id = None;
            }
            lease.clone()
        };

        let _ = self.reconcile_assignments_with_registry(
            &engine.rule_engine.list_instances(),
            Some(&engine.account_registry),
            &cfg.risk,
            rk_snap.circuit_breaker_active,
            rk_snap.circuit_breaker_reason,
            Some("Placement policy updated"),
        );

        self.assignments
            .read()
            .get(&updated.instance_id)
            .cloned()
            .ok_or_else(|| anyhow!("Assignment lookup failed"))
    }

    /// Graceful Maintenance Drain (`drain = true`) or Resume (`drain = false`).
    pub fn set_node_drain(
        &self,
        node_id: &str,
        drain: bool,
        engine: &ArbitrageEngine,
    ) -> Result<Vec<FailoverAuditEvent>> {
        {
            let mut node = self
                .nodes
                .get_mut(node_id)
                .ok_or_else(|| anyhow!("Worker node '{}' not found", node_id))?;
            if drain {
                node.status = WorkerNodeStatus::Draining;
                node.lease_epoch += 1;
            } else {
                node.status = WorkerNodeStatus::Online;
                node.last_heartbeat_ms = Utc::now().timestamp_millis();
                node.lease_epoch += 1;
            }
        }

        let cfg = engine.config_mgr.get();
        let rk_snap = engine.risk_engine.status_snapshot();
        let events = self.reconcile_assignments_with_registry(
            &engine.rule_engine.list_instances(),
            Some(&engine.account_registry),
            &cfg.risk,
            rk_snap.circuit_breaker_active,
            rk_snap.circuit_breaker_reason,
            Some(if drain {
                "Graceful maintenance drain evacuation"
            } else {
                "Node returned to active service"
            }),
        );
        Ok(events)
    }

    /// Simulates a sudden dead-node hardware/network outage on `node_id` to verify fencing lease bump & automatic failover!
    pub fn simulate_node_outage_drill(
        &self,
        node_id: &str,
        engine: &ArbitrageEngine,
    ) -> Result<Vec<FailoverAuditEvent>> {
        {
            let mut node = self
                .nodes
                .get_mut(node_id)
                .ok_or_else(|| anyhow!("Worker node '{}' not found", node_id))?;
            node.status = WorkerNodeStatus::Offline;
            // Revoke & bump lease epoch so if the dead node ever sends late packets it is fenced immediately!
            node.lease_epoch += 1;
            node.lease_expires_at_ms = 0;
        }

        let cfg = engine.config_mgr.get();
        let rk_snap = engine.risk_engine.status_snapshot();
        let events = self.reconcile_assignments_with_registry(
            &engine.rule_engine.list_instances(),
            Some(&engine.account_registry),
            &cfg.risk,
            rk_snap.circuit_breaker_active,
            rk_snap.circuit_breaker_reason,
            Some("Dead-node heartbeat timeout -> automatic fencing lease failover"),
        );
        Ok(events)
    }

    pub fn update_policy(&self, req: FleetPolicyUpdateRequest) {
        self.auto_failover_enabled
            .store(req.auto_failover_enabled, Ordering::Relaxed);
        self.lease_ttl_ms
            .store(req.lease_ttl_ms.clamp(3_000, 60_000), Ordering::Relaxed);
        self.heartbeat_timeout_ms.store(
            req.heartbeat_timeout_ms.clamp(2_000, 45_000),
            Ordering::Relaxed,
        );
    }

    /// Periodic watchdog checking for missed worker heartbeats and executing automated fencing failover.
    pub fn check_heartbeat_timeouts(&self, engine: &ArbitrageEngine) -> Vec<FailoverAuditEvent> {
        let now_ms = Utc::now().timestamp_millis();
        let timeout_ms = self.heartbeat_timeout_ms.load(Ordering::Relaxed);
        let mut timed_out_nodes = Vec::new();

        for mut entry in self.nodes.iter_mut() {
            if entry.status == WorkerNodeStatus::Online
                && (now_ms - entry.last_heartbeat_ms) > timeout_ms
            {
                entry.status = WorkerNodeStatus::Offline;
                entry.lease_epoch += 1;
                entry.lease_expires_at_ms = 0;
                timed_out_nodes.push(entry.node_id.clone());
            }
        }

        if timed_out_nodes.is_empty() {
            return Vec::new();
        }

        let cfg = engine.config_mgr.get();
        let rk_snap = engine.risk_engine.status_snapshot();
        let events = self.reconcile_assignments_with_registry(
            &engine.rule_engine.list_instances(),
            Some(&engine.account_registry),
            &cfg.risk,
            rk_snap.circuit_breaker_active,
            rk_snap.circuit_breaker_reason,
            Some("Heartbeat timeout -> automated fencing failover"),
        );

        for dead_id in timed_out_nodes {
            engine.alert_mgr.emit(
                crate::alerts::AlertSeverity::Critical,
                "fleet_node_offline",
                format!("Worker Node Offline ({}) — Lease Fenced & Failed Over", dead_id),
                format!(
                    "Node '{}' missed heartbeats > {}ms. Fencing epoch incremented and strategies migrated to surviving workers.",
                    dead_id, timeout_ms
                ),
            );
        }

        events
    }

    pub fn spawn_watchdog(
        &self,
        engine: ArbitrageEngine,
        mut shutdown: watch::Receiver<bool>,
    ) -> JoinHandle<()> {
        let coord = self.clone();
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(Duration::from_millis(1_000));
            loop {
                tokio::select! {
                    _ = shutdown.changed() => break,
                    _ = ticker.tick() => {
                        let events = coord.check_heartbeat_timeouts(&engine);
                        if !events.is_empty() {
                            engine.publish_rcu_snapshot();
                        }
                    }
                }
            }
        })
    }

    pub fn snapshot(&self, engine: &ArbitrageEngine) -> FleetClusterSnapshot {
        let cfg = engine.config_mgr.get();
        let rk_snap = engine.risk_engine.status_snapshot();
        if self.assignments.read().is_empty() {
            let _ = self.reconcile_assignments_with_registry(
                &engine.rule_engine.list_instances(),
                Some(&engine.account_registry),
                &cfg.risk,
                rk_snap.circuit_breaker_active,
                rk_snap.circuit_breaker_reason,
                None,
            );
        }

        let mut nodes: Vec<WorkerNodeInfo> = self.nodes.iter().map(|e| e.value().clone()).collect();
        nodes.sort_by(|a, b| a.node_id.cmp(&b.node_id));

        let mut assignments: Vec<StrategyAssignmentLease> =
            self.assignments.read().values().cloned().collect();
        assignments.sort_by(|a, b| a.instance_id.cmp(&b.instance_id));

        let online_workers_count = nodes
            .iter()
            .filter(|n| n.status == WorkerNodeStatus::Online)
            .count();
        let draining_workers_count = nodes
            .iter()
            .filter(|n| {
                matches!(
                    n.status,
                    WorkerNodeStatus::Draining | WorkerNodeStatus::Drained
                )
            })
            .count();
        let offline_workers_count = nodes
            .iter()
            .filter(|n| n.status == WorkerNodeStatus::Offline)
            .count();

        let cluster_exposure_used_usd: Decimal = nodes.iter().map(|n| n.current_exposure_usd).sum();
        let cluster_realized_pnl_usd: Decimal = if nodes.is_empty() {
            engine.cumulative_pnl_usd()
        } else {
            nodes
                .iter()
                .map(|n| n.realized_pnl_usd)
                .sum::<Decimal>()
                .max(engine.cumulative_pnl_usd())
        };

        FleetClusterSnapshot {
            architecture_mode:
                "ArbitrageOS v4.0 (5-Repository Physically Separated Admin/Desk/Worker Suite)"
                    .to_string(),
            separated_frontend_ready: true,
            admin_api_origin: self.admin_api_origin.read().clone(),
            desk_api_origin: self.desk_api_origin.read().clone(),
            online_workers_count,
            draining_workers_count,
            offline_workers_count,
            auto_failover_enabled: self.auto_failover_enabled.load(Ordering::Relaxed),
            global_trading_paused: self.cluster_paused.load(Ordering::Relaxed),
            lease_ttl_ms: self.lease_ttl_ms.load(Ordering::Relaxed),
            heartbeat_timeout_ms: self.heartbeat_timeout_ms.load(Ordering::Relaxed),
            cluster_exposure_used_usd,
            cluster_exposure_limit_usd: cfg.risk.max_total_exposure_usd,
            cluster_realized_pnl_usd,
            nodes,
            assignments,
            recent_failovers: self.failover_events.read().iter().cloned().collect(),
        }
    }

    pub fn total_worker_ticks(&self) -> u64 {
        self.nodes
            .iter()
            .map(|n| n.value().processed_ticks_total)
            .sum()
    }

    /// Aggregates live `ClusterRuntimeSnapshot` shard & sandbox metrics reported by online `arb-worker` nodes
    /// so Control-Plane and Observation Desk display true distributed multi-core shard throughput.
    pub fn aggregated_cluster_runtime(
        &self,
        mut base: ClusterRuntimeSnapshot,
    ) -> ClusterRuntimeSnapshot {
        let mut online_ids: Vec<String> = self
            .nodes
            .iter()
            .filter(|n| n.value().status == WorkerNodeStatus::Online)
            .map(|n| n.key().clone())
            .collect();
        online_ids.sort();

        if online_ids.is_empty() {
            return base;
        }

        let mut agg_shards: Vec<ShardWorkerSnapshot> = Vec::new();
        let mut sandbox_map: HashMap<String, StrategySandboxSnapshot> = HashMap::new();
        let mut total_shards = 0usize;
        let mut max_indexed_syms = 0usize;
        let mut total_bindings = 0usize;
        let mut planes: Vec<PlaneNodeHealth> = Vec::new();

        for nid in &online_ids {
            if let Some(node_info) = self.nodes.get(nid) {
                planes.push(PlaneNodeHealth {
                    plane_id: format!("worker:{}", nid),
                    role: crate::types::NodeRole::StrategyShard,
                    status: "ONLINE".to_string(),
                    isolation_mode: format!(
                        "{} ({} shards)",
                        node_info.region, node_info.worker_shards
                    ),
                    last_heartbeat_ms: node_info.last_heartbeat_ms,
                    detail: format!(
                        "Epoch #{} · {} ticks · {} active WS streams",
                        node_info.lease_epoch,
                        node_info.processed_ticks_total,
                        node_info.active_ws_streams
                    ),
                });
            }
            if let Some(rt) = self.worker_runtimes.get(nid) {
                total_shards += rt.worker_shards_count;
                max_indexed_syms = max_indexed_syms.max(rt.indexed_symbols_count);
                total_bindings += rt.indexed_strategy_bindings;

                for sh in &rt.shards {
                    let mut cloned = sh.clone();
                    cloned.shard_id = agg_shards.len();
                    if let Some(first_sym) = cloned.sample_symbols.first_mut() {
                        *first_sym = format!("[{}] {}", nid, first_sym);
                    }
                    agg_shards.push(cloned);
                }

                for sb in &rt.sandboxes {
                    let entry = sandbox_map
                        .entry(sb.strategy_id.clone())
                        .or_insert_with(|| StrategySandboxSnapshot {
                            strategy_id: sb.strategy_id.clone(),
                            label: sb.label.clone(),
                            status: sb.status,
                            evaluations_total: 0,
                            panics_caught_total: 0,
                            sla_breaches_total: 0,
                            sla_budget_us: sb.sla_budget_us,
                            last_eval_us: sb.last_eval_us,
                            p99_eval_us: sb.p99_eval_us,
                            max_eval_us: sb.max_eval_us,
                            last_error: sb.last_error.clone(),
                        });
                    entry.evaluations_total += sb.evaluations_total;
                    entry.panics_caught_total += sb.panics_caught_total;
                    entry.sla_breaches_total += sb.sla_breaches_total;
                    entry.last_eval_us = entry.last_eval_us.max(sb.last_eval_us);
                    entry.p99_eval_us = entry.p99_eval_us.max(sb.p99_eval_us);
                    entry.max_eval_us = entry.max_eval_us.max(sb.max_eval_us);
                    if sb.status != crate::types::SandboxStatus::Healthy {
                        entry.status = sb.status;
                    }
                    if sb.last_error.is_some() {
                        entry.last_error = sb.last_error.clone();
                    }
                }
            }
        }

        if !agg_shards.is_empty() {
            base.worker_shards_count = total_shards;
            base.indexed_symbols_count = max_indexed_syms;
            base.indexed_strategy_bindings = total_bindings.max(base.indexed_strategy_bindings);
            base.shards = agg_shards;
        }
        if !sandbox_map.is_empty() {
            let mut sbs: Vec<StrategySandboxSnapshot> = sandbox_map.into_values().collect();
            sbs.sort_by(|a, b| a.strategy_id.cmp(&b.strategy_id));
            base.sandboxes = sbs;
        }
        if !planes.is_empty() {
            base.planes.extend(planes);
        }
        base
    }
}
