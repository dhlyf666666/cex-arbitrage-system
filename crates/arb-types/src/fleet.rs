use rust_decimal::Decimal;
use rust_decimal_macros::dec;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::cluster::ClusterRuntimeSnapshot;
use crate::market::ExchangeId;
use crate::order::ExecutionReport;
use crate::strategy::ArbitrageOpportunity;

/// Lifecycle health state of an autonomous `arb-worker` execution node.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkerNodeStatus {
    #[default]
    Online,
    /// Graceful maintenance drain: refuses new entries, finishes in-flight dual-leg orders, migrates strategies away.
    Draining,
    /// Drain completed; 0 active leases or open legs — safe to power down container/host.
    Drained,
    /// Missed heartbeat past `heartbeat_timeout_ms`; leases revoked and failed over with incremented `lease_epoch`.
    Offline,
}

/// Commercial strategy placement policy managed by `ClusterFleetCoordinator`.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlacementPolicy {
    /// Automatically schedules onto the online worker with the lowest measured RTT to the strategy's primary exchange.
    #[default]
    LatencyAffinity,
    /// Automatically balances onto the online worker with the lowest CPU & assigned-strategy utilization score.
    LeastLoaded,
    /// Operator explicitly pinned this strategy to a target `node_id` (still eligible for emergency dead-node failover if enabled).
    ManualPin,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VenueLatencyProbe {
    pub exchange: ExchangeId,
    pub rtt_ms: u64,
}

/// Per-node sliced risk quota distributed dynamically by the Control Plane so `N` worker nodes
/// can never collectively breach global cluster exposure or daily drawdown limits.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NodeRiskQuota {
    pub max_order_notional_usd: Decimal,
    pub allocated_exposure_quota_usd: Decimal,
    pub allocated_drawdown_budget_usd: Decimal,
    #[serde(default)]
    pub global_trading_paused: bool,
    pub global_kill_switch: bool,
    pub global_kill_reason: Option<String>,
}

impl Default for NodeRiskQuota {
    fn default() -> Self {
        Self {
            max_order_notional_usd: dec!(5000),
            allocated_exposure_quota_usd: dec!(25000),
            allocated_drawdown_budget_usd: dec!(500),
            global_trading_paused: false,
            global_kill_switch: false,
            global_kill_reason: None,
        }
    }
}

/// Fencing-leased strategy assignment binding a `StrategyInstance` to an `arb-worker` node.
/// Monotonically increasing `lease_epoch` prevents split-brain duplicate execution during network partitions.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StrategyAssignmentLease {
    pub instance_id: String,
    pub strategy_name: String,
    pub archetype_key: String,
    pub stage_key: String,
    pub assigned_node_id: Option<String>,
    pub pinned_node_id: Option<String>,
    pub placement_policy: PlacementPolicy,
    pub primary_venue_affinity: ExchangeId,
    pub lease_epoch: u64,
    pub lease_expires_at_ms: i64,
    pub symbols: Vec<String>,
    #[serde(default)]
    pub account_ids: Vec<String>,
    #[serde(default)]
    pub primary_exchange: Option<ExchangeId>,
    #[serde(default)]
    pub target_exchanges: Vec<ExchangeId>,
    #[serde(default)]
    pub allowed_exchanges: Vec<ExchangeId>,
    pub depth_tier_key: String,
    pub min_net_spread_bps: Decimal,
    pub order_notional_usd: Decimal,
    #[serde(default)]
    pub allocated_capital_usd: Decimal,
    pub enabled: bool,
    #[serde(default)]
    pub max_loss_usd: Decimal,
    #[serde(default)]
    pub remaining_loss_budget_usd: Option<Decimal>,
    /// 单策略目标最优永续合约杠杆倍数。
    #[serde(default)]
    pub target_leverage: Decimal,
    /// 暂停新订单开关：开启后拒绝一切新开仓信号，仅维护已有存量仓位与挂单。
    #[serde(default)]
    pub pause_new_orders: bool,
    /// 账户池抢占后分配给该策略各交易所及币对的实际执行账户映射（`"exchange:symbol" -> "account_id"`）。
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub claimed_accounts: std::collections::BTreeMap<String, String>,
}

/// 控制面向执行节点下发的单个实盘子账户执行凭据包（按 `account_id` 独立路由签名）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LeasedAccountCredentials {
    pub account_id: String,
    pub exchange: ExchangeId,
    #[serde(default)]
    pub is_testnet: bool,
    pub api_key: String,
    pub api_secret: String,
    #[serde(default)]
    pub passphrase: String,
    #[serde(default)]
    pub clock_offset_ms: i64,
}

/// 校验跨所策略的双腿执行路径是否严格符合「主交易所（基准/对冲） + 套利交易所（目标从盘）」角色分工。
pub fn cross_exchange_legs_match_roles(
    archetype_key: &str,
    opp: &ArbitrageOpportunity,
    primary_ex: ExchangeId,
    target_exs: &[ExchangeId],
) -> bool {
    if opp.legs.len() < 2 || target_exs.is_empty() {
        return false;
    }
    match archetype_key {
        "dislocation_wick_sniper" => {
            let (anchor_ex, target_ex) = if opp.route_key.contains("->hedge-") {
                (opp.legs[1].exchange, opp.legs[0].exchange)
            } else {
                (opp.legs[0].exchange, opp.legs[1].exchange)
            };
            anchor_ex == primary_ex && target_exs.contains(&target_ex)
        }
        "spatial_taker_taker" | "spatial_maker_taker" | "vip_volume_rebalance_assist" => {
            let leg0 = opp.legs[0].exchange;
            let leg1 = opp.legs[1].exchange;
            (leg0 == primary_ex && target_exs.contains(&leg1))
                || (leg1 == primary_ex && target_exs.contains(&leg0))
        }
        _ => true,
    }
}

impl StrategyAssignmentLease {
    /// Enforces 3D `(Exchange/Account × Symbol × Strategy Archetype × MinSpread)` isolation on `arb-worker` nodes.
    pub fn matches_opportunity(&self, opp: &ArbitrageOpportunity) -> bool {
        use crate::strategy::StrategyKind;

        if !self.enabled {
            return false;
        }
        let rk = opp.route_key.as_str();
        let arch_matches = match opp.strategy {
            StrategyKind::Spatial => match self.archetype_key.as_str() {
                "spatial_taker_taker" => {
                    !rk.starts_with("maker_taker:")
                        && !rk.starts_with("perp_spatial:")
                        && !rk.starts_with("basis_mr:")
                        && !rk.starts_with("quant_")
                }
                "spatial_maker_taker" => {
                    rk.starts_with("maker_taker:") || rk.starts_with("spatial:")
                }
                "perp_spatial_taker" => rk.starts_with("perp_spatial:"),
                "perp_basis_mean_reversion" => rk.starts_with("basis_mr:"),
                "vip_volume_rebalance_assist" => {
                    !rk.starts_with("maker_taker:")
                        && !rk.starts_with("basis_mr:")
                        && !rk.starts_with("quant_")
                }
                "quant_xs_momentum" => rk.starts_with("quant_xs:"),
                "quant_ml_gbdt" => rk.starts_with("quant_ml:"),
                _ => false,
            },
            StrategyKind::FundingRate => match self.archetype_key.as_str() {
                "derivatives_funding_lifecycle" => !rk.starts_with("cross_funding:"),
                "cross_perp_funding_arb" => rk.starts_with("cross_funding:"),
                _ => false,
            },
            StrategyKind::Triangular => match self.archetype_key.as_str() {
                "auto_graph_triangular" => !rk.starts_with("stable_bridge:"),
                "stablecoin_bridge_fx" => rk.starts_with("stable_bridge:"),
                _ => false,
            },
            StrategyKind::Dislocation => match self.archetype_key.as_str() {
                "dislocation_wick_sniper" => !rk.starts_with("quant_"),
                "quant_obi_reversal" => rk.starts_with("quant_obi:"),
                "quant_vol_breakout" => rk.starts_with("quant_breakout:"),
                "quant_hl_cascade" => rk.starts_with("quant_hl_cascade:"),
                _ => false,
            },
        };
        if !arch_matches {
            return false;
        }

        let sym_matches = if opp.strategy == StrategyKind::Triangular {
            opp.legs.iter().any(|l| self.symbols.contains(&l.symbol))
        } else {
            opp.legs
                .first()
                .is_some_and(|l| self.symbols.contains(&l.symbol))
        };
        if !sym_matches {
            return false;
        }

        if let Some(primary_ex) = self.primary_exchange {
            let enforce_roles = !self.target_exchanges.is_empty()
                && matches!(
                    self.archetype_key.as_str(),
                    "spatial_taker_taker"
                        | "spatial_maker_taker"
                        | "vip_volume_rebalance_assist"
                        | "dislocation_wick_sniper"
                );
            if enforce_roles
                && !cross_exchange_legs_match_roles(
                    &self.archetype_key,
                    opp,
                    primary_ex,
                    &self.target_exchanges,
                )
            {
                return false;
            }
        }

        if !self.allowed_exchanges.is_empty()
            && !opp
                .legs
                .iter()
                .all(|leg| self.allowed_exchanges.contains(&leg.exchange))
        {
            return false;
        }

        opp.strategy == StrategyKind::FundingRate || opp.net_edge_bps >= self.min_net_spread_bps
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkerNodeInfo {
    pub node_id: String,
    pub hostname: String,
    pub region: String,
    pub zone: String,
    pub listen_addr: String,
    pub status: WorkerNodeStatus,
    pub worker_shards: usize,
    pub cpu_usage_pct: Decimal,
    pub memory_mb: u64,
    pub active_ws_streams: usize,
    pub venue_latencies: Vec<VenueLatencyProbe>,
    pub tags: Vec<String>,
    pub assigned_instance_ids: Vec<String>,
    pub lease_epoch: u64,
    pub lease_expires_at_ms: i64,
    pub last_heartbeat_ms: i64,
    pub registered_at_ms: i64,
    pub risk_quota: NodeRiskQuota,
    pub processed_ticks_total: u64,
    pub opportunities_total: u64,
    pub fills_total: u64,
    pub realized_pnl_usd: Decimal,
    pub current_exposure_usd: Decimal,
    pub outbox_buffered: usize,
    pub binary_version: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FailoverAuditEvent {
    pub event_id: Uuid,
    pub timestamp_ms: i64,
    pub instance_id: String,
    pub strategy_name: String,
    pub from_node_id: String,
    pub to_node_id: String,
    pub new_lease_epoch: u64,
    pub trigger_reason: String,
}

// ================= Worker <-> Control-API Internal RPC Payloads =================

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkerRegisterRequest {
    pub node_id: String,
    pub hostname: String,
    pub region: String,
    pub zone: String,
    pub listen_addr: String,
    pub worker_shards: usize,
    pub venue_latencies: Vec<VenueLatencyProbe>,
    pub tags: Vec<String>,
    pub binary_version: String,
}

/// Per-coin wallet deposit & withdrawal health on a single exchange (independent of trading pair).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssetWalletStatus {
    pub exchange: ExchangeId,
    pub asset: String,
    pub deposit_enabled: bool,
    pub withdraw_enabled: bool,
    #[serde(default)]
    pub open_chains: Vec<String>,
}

/// Hot-synced runtime parameters & internal execution credentials pushed from `arb-admin-api`
/// to leased `arb-worker` nodes over the authenticated `X-Cluster-Node-Token` control channel.
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct WorkerRuntimeConfigSync {
    pub execution_mode: String,
    pub feed_mode: String,
    pub spatial_min_net_spread_bps: Decimal,
    pub spatial_target_notional_usd: Decimal,
    pub spatial_slippage_buffer_bps: Decimal,
    pub enable_maker_taker: bool,
    pub enable_perp_basis: bool,
    pub funding_min_rate_bps: Decimal,
    pub funding_min_apr_pct: Decimal,
    pub funding_target_notional_usd: Decimal,
    pub triangular_min_net_profit_bps: Decimal,
    pub triangular_target_notional_usd: Decimal,
    pub dislocation_min_bps: Decimal,
    pub dislocation_target_notional_usd: Decimal,
    pub binance_spot_taker_bps: Decimal,
    pub okx_spot_taker_bps: Decimal,
    pub bybit_spot_taker_bps: Decimal,
    #[serde(default)]
    pub astralx_spot_taker_bps: Decimal,
    #[serde(default)]
    pub hotcoin_spot_taker_bps: Decimal,
    #[serde(default)]
    pub hyperliquid_spot_taker_bps: Decimal,
    #[serde(default)]
    pub isolated_venues: Vec<ExchangeId>,
    #[serde(default)]
    pub wallet_overrides: Vec<AssetWalletStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binance_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binance_secret: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub okx_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub okx_secret: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub okx_passphrase: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bybit_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bybit_secret: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub astralx_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub astralx_secret: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hotcoin_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hotcoin_secret: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hyperliquid_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hyperliquid_secret: Option<String>,
    /// 实盘当前各交易所真实非零永续合约净头寸快照，空集合必须原样下发以清空工作节点残留持仓。
    #[serde(default)]
    pub live_perp_positions: Vec<(ExchangeId, String, Decimal)>,
    /// 可恢复资金费率生命周期的组合，依次为币对、多所、空所、每腿数量。
    #[serde(default)]
    pub funding_perp_pairs: Vec<(String, ExchangeId, ExchangeId, Decimal)>,
    /// 实盘核验通过的策略实例、交易所和合约币对，空集合禁止新增合约仓位。
    #[serde(default)]
    pub verified_perps: Vec<(String, ExchangeId, String)>,
    /// 实盘核验通过的合约授权及对应抢占到的执行账户 `(instance_id, exchange, symbol, account_id)`。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub verified_perp_accounts: Vec<(String, ExchangeId, String, String)>,
    /// 当前节点承载租约所抢占到的全部实盘子账户凭据字典（`account_id -> LeasedAccountCredentials`）。
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub account_credentials: std::collections::BTreeMap<String, LeasedAccountCredentials>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkerHeartbeatRequest {
    pub node_id: String,
    pub cpu_usage_pct: Decimal,
    pub memory_mb: u64,
    pub worker_shards: usize,
    pub active_ws_streams: usize,
    pub venue_latencies: Vec<VenueLatencyProbe>,
    pub processed_ticks_total: u64,
    pub opportunities_total: u64,
    pub fills_total: u64,
    pub realized_pnl_usd: Decimal,
    pub current_exposure_usd: Decimal,
    pub outbox_buffered: usize,
    pub in_flight_legs: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shard_runtime: Option<ClusterRuntimeSnapshot>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkerCommandSyncResponse {
    pub ok: bool,
    pub node_id: String,
    pub status: WorkerNodeStatus,
    pub config_version: u64,
    pub node_lease_epoch: u64,
    pub lease_expires_at_ms: i64,
    pub drain_requested: bool,
    pub risk_quota: NodeRiskQuota,
    pub assigned_leases: Vec<StrategyAssignmentLease>,
    #[serde(default)]
    pub pending_sim_scenarios: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime_config: Option<WorkerRuntimeConfigSync>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkerTelemetryPushRequest {
    pub node_id: String,
    pub node_lease_epoch: u64,
    pub opportunities: Vec<ArbitrageOpportunity>,
    pub executions: Vec<ExecutionReport>,
    pub realized_pnl_usd: Decimal,
    pub current_exposure_usd: Decimal,
    pub processed_ticks_total: u64,
    pub active_ws_streams: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkerTelemetryAckResponse {
    pub ok: bool,
    pub stale_lease_fenced: bool,
    pub expected_lease_epoch: u64,
    pub message: String,
}

// ================= Admin Fleet Scheduling Requests & Cluster Snapshot =================

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AssignStrategyNodeRequest {
    pub instance_id: String,
    pub placement_policy: PlacementPolicy,
    pub target_node_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FleetPolicyUpdateRequest {
    pub auto_failover_enabled: bool,
    pub lease_ttl_ms: i64,
    pub heartbeat_timeout_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FleetClusterSnapshot {
    pub architecture_mode: String,
    pub separated_frontend_ready: bool,
    pub admin_api_origin: String,
    pub desk_api_origin: String,
    pub online_workers_count: usize,
    pub draining_workers_count: usize,
    pub offline_workers_count: usize,
    pub auto_failover_enabled: bool,
    #[serde(default)]
    pub global_trading_paused: bool,
    pub lease_ttl_ms: i64,
    pub heartbeat_timeout_ms: i64,
    pub cluster_exposure_used_usd: Decimal,
    pub cluster_exposure_limit_usd: Decimal,
    pub cluster_realized_pnl_usd: Decimal,
    pub nodes: Vec<WorkerNodeInfo>,
    pub assignments: Vec<StrategyAssignmentLease>,
    pub recent_failovers: Vec<FailoverAuditEvent>,
}
