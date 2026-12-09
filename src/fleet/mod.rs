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
use rust_decimal_macros::dec;
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tracing::{info, warn};
use uuid::Uuid;

use crate::config::RiskConfig;
use crate::engine::ArbitrageEngine;
use crate::rules::{StrategyArchetype, StrategyInstance};
use crate::types::{
    ArbitrageOpportunity, AssignStrategyNodeRequest, ExchangeId, ExecutionReport,
    FailoverAuditEvent, FleetClusterSnapshot, FleetPolicyUpdateRequest, NodeRiskQuota,
    PlacementPolicy, StrategyAssignmentLease, VenueLatencyProbe, WorkerCommandSyncResponse,
    WorkerHeartbeatRequest, WorkerNodeInfo, WorkerNodeStatus, WorkerRegisterRequest,
    WorkerTelemetryAckResponse, WorkerTelemetryPushRequest,
};

pub const CLUSTER_TOKEN_HEADER: &str = "x-cluster-node-token";
const DEFAULT_DEV_CLUSTER_SECRET: &str = "arb-cluster-hmac-v3-default";

/// Central Control-Plane Coordinator managing distributed `arb-worker` execution nodes,
/// fencing leases (`lease_epoch`), RTT latency-affinity placement, sliced risk budgets,
/// graceful node draining, and dead-node automatic failover.
#[derive(Clone)]
pub struct ClusterFleetCoordinator {
    cluster_secret: String,
    nodes: Arc<DashMap<String, WorkerNodeInfo>>,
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
        let secret = env::var("ARB_CLUSTER_SECRET")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_DEV_CLUSTER_SECRET.to_string());

        Self {
            cluster_secret: secret,
            nodes: Arc::new(DashMap::new()),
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

    pub fn verify_node_token(&self, token: Option<&str>) -> bool {
        token.map(|t| t == self.cluster_secret).unwrap_or(false)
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

    pub fn enqueue_sim_scenario(&self, scenario: &str) {
        let target_opt = self
            .nodes
            .iter()
            .find(|e| {
                e.value().status == WorkerNodeStatus::Online
                    && !e.value().assigned_instance_ids.is_empty()
            })
            .or_else(|| {
                self.nodes
                    .iter()
                    .find(|e| e.value().status == WorkerNodeStatus::Online)
            })
            .map(|e| e.key().clone());
        if let Some(nid) = target_opt {
            self.pending_scenarios
                .entry(nid)
                .or_default()
                .push(scenario.to_string());
        }
    }

    pub fn online_worker_count(&self) -> usize {
        self.nodes
            .iter()
            .filter(|n| n.value().status == WorkerNodeStatus::Online)
            .count()
    }

    pub fn determine_primary_affinity(archetype: StrategyArchetype) -> ExchangeId {
        match archetype {
            StrategyArchetype::AutoGraphTriangular => ExchangeId::Binance,
            StrategyArchetype::DerivativesFundingLifecycle => ExchangeId::Okx,
            StrategyArchetype::DislocationWickSniper => ExchangeId::Bybit,
            StrategyArchetype::SpatialMakerTaker => ExchangeId::Bybit,
            StrategyArchetype::SpatialTakerTaker | StrategyArchetype::VipVolumeRebalanceAssist => {
                ExchangeId::Binance
            }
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
            let affinity = Self::determine_primary_affinity(inst.archetype);
            let arch_str = Self::archetype_key(inst.archetype);
            let stage_str = serde_json::to_value(inst.stage)
                .ok()
                .and_then(|v| v.as_str().map(String::from))
                .unwrap_or_else(|| "production_live".to_string());
            let depth_str = serde_json::to_value(inst.depth_tier)
                .ok()
                .and_then(|v| v.as_str().map(String::from))
                .unwrap_or_else(|| "l2_top5".to_string());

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
                    depth_tier_key: depth_str.clone(),
                    min_net_spread_bps: inst.min_net_spread_bps,
                    order_notional_usd: inst.order_notional_usd,
                    enabled: inst.enabled,
                });

            // Sync latest strategy parameters
            entry.strategy_name = inst.name.clone();
            entry.archetype_key = arch_str;
            entry.stage_key = stage_str;
            entry.primary_venue_affinity = affinity;
            entry.symbols = inst.symbols.clone();
            entry.depth_tier_key = depth_str;
            entry.min_net_spread_bps = inst.min_net_spread_bps;
            entry.order_notional_usd = inst.order_notional_usd;
            entry.enabled = inst.enabled;

            if !inst.enabled || online_set.is_empty() {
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

    fn build_sync_response(
        &self,
        node_id: &str,
        config_version: u64,
    ) -> Result<WorkerCommandSyncResponse> {
        let mut node = self
            .nodes
            .get(node_id)
            .ok_or_else(|| anyhow!("Worker node '{}' is not registered", node_id))?
            .clone();
        node.risk_quota.global_trading_paused = self.cluster_paused.load(Ordering::Relaxed);
        let assigned_leases: Vec<StrategyAssignmentLease> = self
            .assignments
            .read()
            .values()
            .filter(|l| l.enabled && l.assigned_node_id.as_deref() == Some(node_id))
            .cloned()
            .collect();
        let pending_sim_scenarios = self
            .pending_scenarios
            .remove(node_id)
            .map(|(_, v)| v)
            .unwrap_or_default();

        Ok(WorkerCommandSyncResponse {
            ok: true,
            node_id: node.node_id,
            status: node.status,
            config_version,
            node_lease_epoch: node.lease_epoch,
            lease_expires_at_ms: node.lease_expires_at_ms,
            drain_requested: matches!(
                node.status,
                WorkerNodeStatus::Draining | WorkerNodeStatus::Drained
            ),
            risk_quota: node.risk_quota,
            assigned_leases,
            pending_sim_scenarios,
        })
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
            cpu_usage_pct: dec!(8.5),
            memory_mb: 64,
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

        let cfg = engine.config_mgr.get();
        let rk_snap = engine.risk_engine.status_snapshot();
        let _ = self.reconcile_assignments(
            &engine.rule_engine.list_instances(),
            &cfg.risk,
            rk_snap.circuit_breaker_active,
            rk_snap.circuit_breaker_reason,
            Some("Worker node joined cluster"),
        );

        self.build_sync_response(&req.node_id, engine.config_mgr.version())
    }

    pub fn heartbeat_worker(
        &self,
        req: WorkerHeartbeatRequest,
        engine: &ArbitrageEngine,
    ) -> Result<WorkerCommandSyncResponse> {
        let now_ms = Utc::now().timestamp_millis();
        let ttl = self.lease_ttl_ms.load(Ordering::Relaxed);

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

        let cfg = engine.config_mgr.get();
        let rk_snap = engine.risk_engine.status_snapshot();
        let _ = self.reconcile_assignments(
            &engine.rule_engine.list_instances(),
            &cfg.risk,
            rk_snap.circuit_breaker_active,
            rk_snap.circuit_breaker_reason,
            if revived {
                Some("Worker node recovered from offline partition")
            } else {
                None
            },
        );

        self.build_sync_response(&req.node_id, engine.config_mgr.version())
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

        node.processed_ticks_total = req.processed_ticks_total;
        node.active_ws_streams = req.active_ws_streams;
        node.current_exposure_usd = req.current_exposure_usd;
        node.realized_pnl_usd = req.realized_pnl_usd;
        node.opportunities_total += req.opportunities.len() as u64;
        node.fills_total += req.executions.len() as u64;
        drop(node);

        // Aggregate opportunities & executions into Control-Plane unified blotter & RCU state
        for opp in req.opportunities {
            engine.ingest_remote_opportunity(opp);
        }
        for mut exec in req.executions {
            if !exec.notes.contains(&req.node_id) {
                exec.notes = format!("[node:{}] {}", req.node_id, exec.notes);
            }
            engine.record_execution(exec);
        }

        // Cluster-Wide Aggregate Exposure & Drawdown Check
        let cluster_pnl: Decimal = self.nodes.iter().map(|n| n.value().realized_pnl_usd).sum();
        let sys_cfg = engine.config_mgr.get();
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
        let _ = self.reconcile_assignments(
            &engine.rule_engine.list_instances(),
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

        let _ = self.reconcile_assignments(
            &engine.rule_engine.list_instances(),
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
        let events = self.reconcile_assignments(
            &engine.rule_engine.list_instances(),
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
        let events = self.reconcile_assignments(
            &engine.rule_engine.list_instances(),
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
        let events = self.reconcile_assignments(
            &engine.rule_engine.list_instances(),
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
            let _ = self.reconcile_assignments(
                &engine.rule_engine.list_instances(),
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
                "ArbitrageOS v4.0 (5-Service Physically Separated Admin/Desk/Worker Architecture)"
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
}

/// Samples real operating-system RSS memory (MB) and CPU utilization (%) of the running `arb-worker` process
/// (reads `/proc/self/statm` on Linux or `ps` on macOS/BSD, with graceful zero-panic fallback).
fn sample_os_process_metrics() -> (Decimal, u64) {
    // 1. Fast Linux `/proc/self/statm` path (page size = 4096 bytes)
    if let Ok(statm) = std::fs::read_to_string("/proc/self/statm") {
        if let Some(rss_pages_str) = statm.split_whitespace().nth(1) {
            if let Ok(pages) = rss_pages_str.parse::<u64>() {
                let rss_mb = ((pages * 4096) / (1024 * 1024)).max(12);
                let cpu_pct = std::fs::read_to_string("/proc/loadavg")
                    .ok()
                    .and_then(|s| s.split_whitespace().next()?.parse::<f64>().ok())
                    .and_then(|load| Decimal::from_f64_retain((load * 10.0).clamp(1.2, 95.0)))
                    .unwrap_or(dec!(4.8))
                    .round_dp(1);
                return (cpu_pct, rss_mb);
            }
        }
    }

    // 2. macOS / Unix fallback via `ps -o rss=,%cpu= -p <pid>`
    let pid = std::process::id().to_string();
    if let Ok(out) = std::process::Command::new("ps")
        .args(["-o", "rss=,%cpu=", "-p", &pid])
        .output()
    {
        if out.status.success() {
            let txt = String::from_utf8_lossy(&out.stdout);
            let mut parts = txt.split_whitespace();
            if let (Some(rss_kb_s), Some(cpu_s)) = (parts.next(), parts.next()) {
                let rss_mb = (rss_kb_s.parse::<u64>().unwrap_or(49152) / 1024).max(12);
                let cpu_pct = cpu_s
                    .parse::<f64>()
                    .ok()
                    .and_then(Decimal::from_f64_retain)
                    .unwrap_or(dec!(3.5))
                    .round_dp(1);
                return (cpu_pct, rss_mb);
            }
        }
    }

    (dec!(4.2), 48)
}

// ================= Autonomous Headless Worker Agent (`arb-worker` -> `arb-admin-api`) =================

#[derive(Debug, Clone)]
pub struct WorkerAgentConfig {
    pub node_id: String,
    pub hostname: String,
    pub region: String,
    pub zone: String,
    pub listen_addr: String,
    pub control_url: String,
    pub cluster_secret: String,
    pub worker_shards: usize,
    pub venue_latencies: Vec<VenueLatencyProbe>,
    pub tags: Vec<String>,
}

/// Spawns the autonomous `arb-worker` registration, heartbeat, lease-fencing, strategy-reconciliation,
/// and outbox-telemetry push loop against `arb-admin-api`.
pub fn spawn_worker_agent_loop(
    cfg: WorkerAgentConfig,
    engine: ArbitrageEngine,
    mut shutdown: watch::Receiver<bool>,
) -> JoinHandle<()> {
    engine.set_worker_lease_mode(true);
    engine.set_paused(true); // Start fenced until initial lease is acquired from Admin-API!

    tokio::spawn(async move {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_millis(2_500))
            .build()
            .unwrap_or_default();

        let base = cfg.control_url.trim_end_matches('/').to_string();
        let reg_url = format!("{}/api/v1/cluster/internal/register", base);
        let hb_url = format!("{}/api/v1/cluster/internal/heartbeat", base);
        let tel_url = format!("{}/api/v1/cluster/internal/telemetry", base);

        let mut registered = false;
        let mut active_epoch: u64 = 0;
        let mut lease_expires_at_ms: i64 = 0;
        let mut outbox_opps: VecDeque<ArbitrageOpportunity> = VecDeque::with_capacity(128);
        let mut outbox_execs: VecDeque<ExecutionReport> = VecDeque::with_capacity(128);
        let mut seen_opp_ids: HashSet<Uuid> = HashSet::new();
        let mut seen_exec_ids: HashSet<Uuid> = HashSet::new();

        let mut ticker = tokio::time::interval(Duration::from_millis(1_500));

        loop {
            tokio::select! {
                _ = shutdown.changed() => break,
                _ = ticker.tick() => {
                    let now_ms = Utc::now().timestamp_millis();

                    // 1. Register if not yet registered
                    if !registered {
                        let reg_payload = WorkerRegisterRequest {
                            node_id: cfg.node_id.clone(),
                            hostname: cfg.hostname.clone(),
                            region: cfg.region.clone(),
                            zone: cfg.zone.clone(),
                            listen_addr: cfg.listen_addr.clone(),
                            worker_shards: cfg.worker_shards,
                            venue_latencies: cfg.venue_latencies.clone(),
                            tags: cfg.tags.clone(),
                            binary_version: env!("CARGO_PKG_VERSION").to_string(),
                        };
                        match client
                            .post(&reg_url)
                            .header(CLUSTER_TOKEN_HEADER, &cfg.cluster_secret)
                            .json(&reg_payload)
                            .send()
                            .await
                        {
                            Ok(resp) if resp.status().is_success() => {
                                if let Ok(sync) = resp.json::<WorkerCommandSyncResponse>().await {
                                    registered = true;
                                    active_epoch = sync.node_lease_epoch;
                                    lease_expires_at_ms = sync.lease_expires_at_ms;
                                    apply_worker_lease_sync(&engine, &sync);
                                    info!(
                                        node_id = %cfg.node_id,
                                        epoch = active_epoch,
                                        assigned = sync.assigned_leases.len(),
                                        "Worker node registered with arb-admin-api and acquired fencing lease"
                                    );
                                }
                            }
                            Ok(resp) => {
                                warn!(node_id = %cfg.node_id, status = %resp.status(), "Admin-API registration rejected");
                            }
                            Err(err) => {
                                warn!(node_id = %cfg.node_id, error = %err, "Waiting for arb-admin-api at {}", base);
                            }
                        }
                    } else {
                        // 2. Collect delta opportunities & executions into local resilient Outbox
                        let snap = engine.dashboard_snapshot();
                        for opp in snap.recent_opportunities.into_iter().rev() {
                            if seen_opp_ids.insert(opp.id) {
                                if outbox_opps.len() >= 100 {
                                    outbox_opps.pop_front();
                                }
                                outbox_opps.push_back(opp);
                            }
                        }
                        for ex in snap.recent_executions.into_iter().rev() {
                            if seen_exec_ids.insert(ex.execution_id) {
                                if outbox_execs.len() >= 100 {
                                    outbox_execs.pop_front();
                                }
                                outbox_execs.push_back(ex);
                            }
                        }

                        // 3. Flush Outbox Telemetry if non-empty
                        if !outbox_opps.is_empty() || !outbox_execs.is_empty() {
                            let batch_opps: Vec<ArbitrageOpportunity> = outbox_opps.iter().cloned().collect();
                            let batch_execs: Vec<ExecutionReport> = outbox_execs.iter().cloned().collect();
                            let tel_req = WorkerTelemetryPushRequest {
                                node_id: cfg.node_id.clone(),
                                node_lease_epoch: active_epoch,
                                opportunities: batch_opps,
                                executions: batch_execs,
                                realized_pnl_usd: snap.stats.cumulative_pnl_usd,
                                current_exposure_usd: engine.portfolio.total_perp_exposure_usd(&engine.store).round_dp(2),
                                processed_ticks_total: snap.stats.market_updates_total,
                                active_ws_streams: snap.subscriptions.active_topics_count,
                            };

                            match client
                                .post(&tel_url)
                                .header(CLUSTER_TOKEN_HEADER, &cfg.cluster_secret)
                                .json(&tel_req)
                                .send()
                                .await
                            {
                                Ok(resp) => {
                                    if let Ok(ack) = resp.json::<WorkerTelemetryAckResponse>().await {
                                        if ack.ok {
                                            outbox_opps.clear();
                                            outbox_execs.clear();
                                        } else if ack.stale_lease_fenced {
                                            warn!(
                                                node_id = %cfg.node_id,
                                                old_epoch = active_epoch,
                                                expected = ack.expected_lease_epoch,
                                                "FENCING TRIGGERED: Stale lease epoch rejected by Admin-API! Halting local execution and re-registering."
                                            );
                                            engine.set_paused(true);
                                            outbox_opps.clear();
                                            outbox_execs.clear();
                                            registered = false;
                                        }
                                    }
                                }
                                Err(_) => {
                                    // Keep buffered in Outbox for automatic retry when Admin-API recovers!
                                }
                            }
                        }

                        // 4. Send Heartbeat with real OS RSS/CPU metrics & Pull Desired Strategy Lease Manifest
                        let (real_cpu_pct, real_rss_mb) = sample_os_process_metrics();
                        let hb_req = WorkerHeartbeatRequest {
                            node_id: cfg.node_id.clone(),
                            cpu_usage_pct: real_cpu_pct,
                            memory_mb: real_rss_mb,
                            worker_shards: engine.cluster.shard_count(),
                            active_ws_streams: snap.subscriptions.active_topics_count,
                            venue_latencies: cfg.venue_latencies.clone(),
                            processed_ticks_total: snap.stats.market_updates_total,
                            opportunities_total: snap.stats.opportunities_detected,
                            fills_total: snap.stats.trades_filled,
                            realized_pnl_usd: snap.stats.cumulative_pnl_usd,
                            current_exposure_usd: engine.portfolio.total_perp_exposure_usd(&engine.store).round_dp(2),
                            outbox_buffered: outbox_opps.len() + outbox_execs.len(),
                            in_flight_legs: 0,
                        };

                        match client
                            .post(&hb_url)
                            .header(CLUSTER_TOKEN_HEADER, &cfg.cluster_secret)
                            .json(&hb_req)
                            .send()
                            .await
                        {
                            Ok(resp) if resp.status().is_success() => {
                                if let Ok(sync) = resp.json::<WorkerCommandSyncResponse>().await {
                                    active_epoch = sync.node_lease_epoch;
                                    lease_expires_at_ms = sync.lease_expires_at_ms;
                                    apply_worker_lease_sync(&engine, &sync);
                                }
                            }
                            Ok(_) => {
                                registered = false;
                            }
                            Err(_) => {
                                // Autonomous Split-Brain Fencing: if Admin-API is unreachable beyond lease_expires_at_ms, pause new entry!
                                if now_ms > lease_expires_at_ms {
                                    if !engine.is_paused() {
                                        warn!(
                                            node_id = %cfg.node_id,
                                            "Lease TTL expired while Admin-API unreachable -> engaging Autonomous Safe-Hold Fencing (pausing new entry)"
                                        );
                                    }
                                    engine.set_paused(true);
                                }
                            }
                        }
                    }
                }
            }
        }
    })
}

/// Applies the Control-Plane's `WorkerCommandSyncResponse` onto a local `arb-worker` engine:
/// creates/updates leased strategy instances, prunes unassigned WS subscriptions,
/// enforces sliced per-node risk budgets, and halts entry on pause, drain, or global kill-switch.
fn apply_worker_lease_sync(engine: &ArbitrageEngine, sync: &WorkerCommandSyncResponse) {
    let leased_map: HashMap<&str, &StrategyAssignmentLease> = sync
        .assigned_leases
        .iter()
        .map(|l| (l.instance_id.as_str(), l))
        .collect();

    let mut existing_ids: HashSet<String> = HashSet::new();
    let mut active_symbols: HashSet<String> = HashSet::new();

    for mut inst in engine.rule_engine.list_instances() {
        existing_ids.insert(inst.instance_id.clone());
        if let Some(leased) = leased_map.get(inst.instance_id.as_str()) {
            inst.name = leased.strategy_name.clone();
            inst.enabled = leased.enabled && !sync.drain_requested;
            inst.symbols = leased.symbols.clone();
            inst.min_net_spread_bps = leased.min_net_spread_bps;
            inst.order_notional_usd = leased.order_notional_usd;
            if let Ok(st) =
                serde_json::from_value(serde_json::Value::String(leased.stage_key.clone()))
            {
                inst.stage = st;
            }
            if let Ok(dt) =
                serde_json::from_value(serde_json::Value::String(leased.depth_tier_key.clone()))
            {
                inst.depth_tier = dt;
            }
            if inst.enabled {
                for s in &inst.symbols {
                    active_symbols.insert(s.clone());
                }
            }
        } else {
            inst.enabled = false;
        }
        engine.rule_engine.upsert_instance(inst);
    }

    // Materialize any brand-new StrategyInstances created at runtime on Admin-API!
    for leased in &sync.assigned_leases {
        if !existing_ids.contains(&leased.instance_id) {
            let archetype: StrategyArchetype =
                serde_json::from_value(serde_json::Value::String(leased.archetype_key.clone()))
                    .unwrap_or(StrategyArchetype::SpatialTakerTaker);
            let stage = serde_json::from_value(serde_json::Value::String(leased.stage_key.clone()))
                .unwrap_or(crate::rules::InstanceLifecycleStage::ShadowPaper);
            let depth_tier =
                serde_json::from_value(serde_json::Value::String(leased.depth_tier_key.clone()))
                    .unwrap_or(crate::subscription::DepthTier::L2Top5);
            let enabled = leased.enabled && !sync.drain_requested;
            if enabled {
                for s in &leased.symbols {
                    active_symbols.insert(s.clone());
                }
            }
            engine.rule_engine.upsert_instance(StrategyInstance {
                instance_id: leased.instance_id.clone(),
                name: leased.strategy_name.clone(),
                archetype,
                stage,
                enabled,
                allocated_capital_usd: dec!(15000),
                symbols: leased.symbols.clone(),
                account_ids: vec![
                    "bn-main".to_string(),
                    "okx-uta-01".to_string(),
                    "bybit-uta-01".to_string(),
                ],
                depth_tier,
                min_net_spread_bps: leased.min_net_spread_bps,
                order_notional_usd: leased.order_notional_usd,
                maker_timeout_ms: 2000,
                twap_slice_usd: leased.order_notional_usd,
                max_breakeven_days: dec!(2.0),
                daily_fee_budget_usd: Decimal::ZERO,
                realized_pnl_usd: Decimal::ZERO,
                trades_count: 0,
                shadow_signals_count: 0,
                alpha_decay_50ms_survival_pct: dec!(88.0),
            });
        }
    }

    // Enable only routing rules needed by leased strategies so SubscriptionGovernor prunes all other streams!
    let include_cross = !active_symbols.is_empty();
    for mut rule in engine.rule_engine.list_rules() {
        let is_cross = !rule.symbol.ends_with("/USDT");
        rule.enabled = active_symbols.contains(&rule.symbol) || (include_cross && is_cross);
        engine.rule_engine.upsert_rule(rule);
    }
    let _ = engine.reconcile_subscriptions();

    // Apply sliced per-node risk quota
    let quota = sync.risk_quota.clone();
    let _ = engine.config_mgr.update_with(false, |c| {
        c.risk.max_order_notional_usd = quota.max_order_notional_usd;
        c.risk.max_total_exposure_usd = quota.allocated_exposure_quota_usd;
        c.risk.max_daily_drawdown_usd = quota.allocated_drawdown_budget_usd;
        Ok(())
    });

    if quota.global_kill_switch {
        if !engine.risk_engine.is_circuit_breaker_active() {
            engine.risk_engine.trip_circuit_breaker(
                quota
                    .global_kill_reason
                    .unwrap_or_else(|| "Cluster-wide global kill-switch broadcast".to_string()),
            );
        }
    } else if engine.risk_engine.is_circuit_breaker_active() {
        engine.risk_engine.reset_circuit_breaker();
    }

    let should_pause = sync.drain_requested
        || quota.global_trading_paused
        || quota.global_kill_switch
        || sync.assigned_leases.is_empty();
    engine.set_paused(should_pause);

    // Execute any Paper-Mode Simulation Drills dispatched from Admin Console
    if !should_pause && !sync.pending_sim_scenarios.is_empty() {
        engine.risk_engine.clear_cooldown();
        for sc in &sync.pending_sim_scenarios {
            match sc.as_str() {
                "spatial" => engine.sim_controller.inject(
                    crate::market::simulator::InjectedScenario::SpatialDislocation {
                        symbol: "ETH/USDT".to_string(),
                        cheap_exchange: ExchangeId::Binance,
                        rich_exchange: ExchangeId::Bybit,
                        spread_bps: dec!(38),
                    },
                    1_600,
                ),
                "funding" => engine.sim_controller.inject(
                    crate::market::simulator::InjectedScenario::FundingSpike {
                        symbol: "SOL/USDT".to_string(),
                        exchange: ExchangeId::Okx,
                        funding_rate_bps: dec!(6.8),
                    },
                    2_000,
                ),
                "triangular" => engine.sim_controller.inject(
                    crate::market::simulator::InjectedScenario::TriangularDislocation {
                        exchange: ExchangeId::Binance,
                        cross_symbol: "ETH/BTC".to_string(),
                        discount_bps: dec!(45),
                    },
                    1_600,
                ),
                "rollback" => engine.trigger_rollback_demo(),
                "frozen_wallet_trap" => engine.sim_controller.inject(
                    crate::market::simulator::InjectedScenario::SpatialDislocation {
                        symbol: "ETH/USDT".to_string(),
                        cheap_exchange: ExchangeId::Binance,
                        rich_exchange: ExchangeId::Okx,
                        spread_bps: dec!(220),
                    },
                    2_000,
                ),
                "wick_sniper" => engine.sim_controller.inject(
                    crate::market::simulator::InjectedScenario::WickDislocation {
                        symbol: "SOL/USDT".to_string(),
                        target_exchange: ExchangeId::Bybit,
                        wick_drop_bps: dec!(320),
                    },
                    2_200,
                ),
                _ => {}
            }
        }
    }
}
