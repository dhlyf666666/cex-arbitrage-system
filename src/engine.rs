mod strategy_records;

use std::collections::VecDeque;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use parking_lot::RwLock;
use rust_decimal::Decimal;
use rust_decimal_macros::dec;
use serde::{Deserialize, Serialize};
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tracing::info;
use uuid::Uuid;

use crate::accounts::{AccountRegistry, ExchangeAccount};
use crate::alerts::{AlertManager, AlertSeverity, SystemAlert};
use crate::backtest::{AlphaDecaySummary, BacktestAndDecayLab};
use crate::catalog::{quantize_dual_leg, InstrumentCatalog};
use crate::config::{ExecutionMode, FeedMode, SystemConfig, TriangularCycleConfig};
use crate::execution::coordinator::ExecutionCoordinator;
use crate::execution::live::{CredentialVault, LiveRestExecutor};
use crate::execution::paper::PaperExecutor;
use crate::execution::portfolio::{AccountPortfolio, ExchangeWalletView};
use crate::execution::{DynamicModeExecutor, ExchangeExecutor};
use crate::fleet::ClusterFleetCoordinator;
use crate::market::simulator::{InjectedScenario, SimulationController};
use crate::market::store::{MarketStore, VenueHealthSnapshot};
use crate::oms::{DustItemView, OmsAccountingEngine, PnlWaterfallSnapshot};
use crate::persistence::{AuditStore, ConfigManager, SqliteStore};
use crate::positions::{HedgedPosition, InventoryRebalancer, InventorySkewReport, PositionManager};
use crate::quant::feature_store::QuantFeatureCollector;
use crate::quant::strategy::QuantAlphaEngine;
use crate::quant::FeatureStoreStatusSnapshot;
use crate::risk::{RiskEngine, RiskStatusSnapshot};
use crate::rules::{
    discover_triangular_cycles, InstanceLifecycleStage, InstanceLiveMonitorView,
    RuleAndInstanceEngine, StrategyInstance, SymbolRoutingRule,
};
use crate::security::{RbacManager, SecretCipher};
use crate::strategy::spatial::SpatialArbitrageStrategy;
use crate::strategy::StrategyEngine;
use crate::subscription::{SubscriptionGovernor, SubscriptionPlanSnapshot, SubscriptionTopic};
use crate::treasury::{TreasuryEngine, TreasurySnapshot};
use crate::types::{
    ArbitrageOpportunity, ClusterRuntimeSnapshot, ExchangeId, ExecutionReport, ExecutionStatus,
    FleetClusterSnapshot, FundingRateTick, InstrumentType, MarketEvent, OrderBookSnapshot,
    StrategyKind,
};
use arb_runtime::ClusterRuntime;
use tokio::task::AbortHandle;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PnlPoint {
    pub timestamp_ms: i64,
    pub cumulative_pnl_usd: Decimal,
    pub drawdown_usd: Decimal,
}

/// 单个套利算法的机会捕获统计与对比快照（用于观测对比哪类算法机会数量最多、平均净利与预期收益最高）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AlgorithmOpportunityStat {
    pub algorithm_key: String,
    pub label_zh: String,
    pub label_en: String,
    pub archetype_key: String,
    pub opportunities_count: u64,
    pub share_pct: Decimal,
    pub avg_net_edge_bps: Decimal,
    pub max_net_edge_bps: Decimal,
    pub cumulative_expected_profit_usd: Decimal,
    pub unique_symbols_count: usize,
    pub top_symbol: Option<String>,
    pub last_route_key: Option<String>,
    pub last_detected_at_ms: Option<i64>,
}

struct AlgorithmDescriptor {
    key: &'static str,
    label_zh: &'static str,
    label_en: &'static str,
    archetype_key: &'static str,
}

const CANONICAL_ALGORITHMS: [AlgorithmDescriptor; 14] = [
    AlgorithmDescriptor {
        key: "cross_funding",
        label_zh: "跨所双永续费率差",
        label_en: "Cross-Perp Funding Diff",
        archetype_key: "cross_perp_funding_arb",
    },
    AlgorithmDescriptor {
        key: "perp_spatial",
        label_zh: "跨所双永续极速价差",
        label_en: "Cross-Perp Spatial Taker",
        archetype_key: "perp_spatial_taker",
    },
    AlgorithmDescriptor {
        key: "maker_taker",
        label_zh: "主从被动挂单对冲",
        label_en: "Lead-Lag Maker-Taker",
        archetype_key: "spatial_maker_taker",
    },
    AlgorithmDescriptor {
        key: "basis_mr",
        label_zh: "永续基差 Z-Score 回归",
        label_en: "Perp Z-Score Mean-Rev",
        archetype_key: "perp_basis_mean_reversion",
    },
    AlgorithmDescriptor {
        key: "spatial_spot",
        label_zh: "跨所现货双边吃单",
        label_en: "Cross-CEX Spot Taker",
        archetype_key: "spatial_taker_taker",
    },
    AlgorithmDescriptor {
        key: "spot_funding",
        label_zh: "同所期现资金费吃息",
        label_en: "Single-Venue Spot-Perp",
        archetype_key: "derivatives_funding_lifecycle",
    },
    AlgorithmDescriptor {
        key: "stable_bridge",
        label_zh: "稳定币桥梁隐含汇率",
        label_en: "Stablecoin Bridge FX",
        archetype_key: "stablecoin_bridge_fx",
    },
    AlgorithmDescriptor {
        key: "triangular",
        label_zh: "单所三角汇率闭环",
        label_en: "Triangular Cycle",
        archetype_key: "auto_graph_triangular",
    },
    AlgorithmDescriptor {
        key: "dislocation",
        label_zh: "主从盘插针脱钩狙击",
        label_en: "Dislocation Wick Sniper",
        archetype_key: "dislocation_wick_sniper",
    },
    AlgorithmDescriptor {
        key: "quant_xs",
        label_zh: "量化-多空截面强弱对冲",
        label_en: "Quant Cross-Sectional L/S",
        archetype_key: "quant_xs_momentum",
    },
    AlgorithmDescriptor {
        key: "quant_obi",
        label_zh: "量化-微观盘口失衡反转",
        label_en: "Quant Micro OBI Reversal",
        archetype_key: "quant_obi_reversal",
    },
    AlgorithmDescriptor {
        key: "quant_breakout",
        label_zh: "量化-波动率突破共振 CTA",
        label_en: "Quant Volatility Breakout",
        archetype_key: "quant_vol_breakout",
    },
    AlgorithmDescriptor {
        key: "quant_ml",
        label_zh: "量化-机器学习自进化 GBDT",
        label_en: "Quant Self-Evolving GBDT",
        archetype_key: "quant_ml_gbdt",
    },
    AlgorithmDescriptor {
        key: "quant_hl_cascade",
        label_zh: "量化-链上强平瀑布反转",
        label_en: "Quant On-Chain Cascade",
        archetype_key: "quant_hl_cascade",
    },
];

/// 根据机会 `route_key` 前缀与策略枚举精确归属到 14 大套利、规则量化与机器学习算法标识。
pub fn classify_opportunity_algorithm_key(opp: &ArbitrageOpportunity) -> &'static str {
    let rk = opp.route_key.as_str();
    if rk.starts_with("quant_xs:") {
        "quant_xs"
    } else if rk.starts_with("quant_obi:") {
        "quant_obi"
    } else if rk.starts_with("quant_breakout:") {
        "quant_breakout"
    } else if rk.starts_with("quant_ml:") {
        "quant_ml"
    } else if rk.starts_with("quant_hl_cascade:") {
        "quant_hl_cascade"
    } else if rk.starts_with("maker_taker:") {
        "maker_taker"
    } else if rk.starts_with("perp_spatial:") {
        "perp_spatial"
    } else if rk.starts_with("basis_mr:") {
        "basis_mr"
    } else if rk.starts_with("cross_funding:") {
        "cross_funding"
    } else if rk.starts_with("stable_bridge:") {
        "stable_bridge"
    } else if rk.starts_with("dislocation:") || opp.strategy == StrategyKind::Dislocation {
        "dislocation"
    } else if rk.starts_with("tri:") || opp.strategy == StrategyKind::Triangular {
        "triangular"
    } else if rk.starts_with("funding:") || opp.strategy == StrategyKind::FundingRate {
        "spot_funding"
    } else {
        "spatial_spot"
    }
}

#[derive(Default)]
struct AlgorithmStatAccumulator {
    count: u64,
    sum_net_edge_bps: Decimal,
    max_net_edge_bps: Decimal,
    sum_expected_profit_usd: Decimal,
    symbol_hits: std::collections::HashMap<String, u64>,
    last_route_key: Option<String>,
    last_detected_at_ms: Option<i64>,
}

impl AlgorithmStatAccumulator {
    fn observe(&mut self, opp: &ArbitrageOpportunity) {
        self.count += 1;
        self.sum_net_edge_bps += opp.net_edge_bps;
        if self.count == 1 || opp.net_edge_bps > self.max_net_edge_bps {
            self.max_net_edge_bps = opp.net_edge_bps;
        }
        self.sum_expected_profit_usd += opp.expected_profit_usd;
        if let Some(sym) = opp.legs.first().map(|l| l.symbol.as_str()) {
            *self.symbol_hits.entry(sym.to_string()).or_insert(0) += 1;
        }
        let is_newer = self
            .last_detected_at_ms
            .is_none_or(|prev_ts| opp.detected_at_ms >= prev_ts);
        if is_newer {
            self.last_detected_at_ms = Some(opp.detected_at_ms);
            self.last_route_key = Some(opp.route_key.clone());
        }
    }
}

fn build_algorithm_leaderboard(
    accumulators: &std::collections::HashMap<&'static str, AlgorithmStatAccumulator>,
) -> Vec<AlgorithmOpportunityStat> {
    let total_counted: u64 = accumulators.values().map(|a| a.count).sum();
    let mut rows: Vec<AlgorithmOpportunityStat> = CANONICAL_ALGORITHMS
        .iter()
        .map(|desc| {
            let Some(acc) = accumulators.get(desc.key) else {
                return AlgorithmOpportunityStat {
                    algorithm_key: desc.key.to_string(),
                    label_zh: desc.label_zh.to_string(),
                    label_en: desc.label_en.to_string(),
                    archetype_key: desc.archetype_key.to_string(),
                    opportunities_count: 0,
                    share_pct: Decimal::ZERO,
                    avg_net_edge_bps: Decimal::ZERO,
                    max_net_edge_bps: Decimal::ZERO,
                    cumulative_expected_profit_usd: Decimal::ZERO,
                    unique_symbols_count: 0,
                    top_symbol: None,
                    last_route_key: None,
                    last_detected_at_ms: None,
                };
            };
            let avg_bps = if acc.count > 0 {
                (acc.sum_net_edge_bps / Decimal::from(acc.count)).round_dp(2)
            } else {
                Decimal::ZERO
            };
            let share_pct = if total_counted > 0 && acc.count > 0 {
                ((Decimal::from(acc.count) * dec!(100)) / Decimal::from(total_counted)).round_dp(1)
            } else {
                Decimal::ZERO
            };
            let top_symbol = acc
                .symbol_hits
                .iter()
                .max_by_key(|(_, cnt)| *cnt)
                .map(|(sym, _)| sym.clone());
            AlgorithmOpportunityStat {
                algorithm_key: desc.key.to_string(),
                label_zh: desc.label_zh.to_string(),
                label_en: desc.label_en.to_string(),
                archetype_key: desc.archetype_key.to_string(),
                opportunities_count: acc.count,
                share_pct,
                avg_net_edge_bps: avg_bps,
                max_net_edge_bps: acc.max_net_edge_bps.round_dp(2),
                cumulative_expected_profit_usd: acc.sum_expected_profit_usd.round_dp(4),
                unique_symbols_count: acc.symbol_hits.len(),
                top_symbol,
                last_route_key: acc.last_route_key.clone(),
                last_detected_at_ms: acc.last_detected_at_ms,
            }
        })
        .collect();

    rows.sort_by(|a, b| {
        b.opportunities_count
            .cmp(&a.opportunities_count)
            .then_with(|| {
                b.cumulative_expected_profit_usd
                    .cmp(&a.cumulative_expected_profit_usd)
            })
    });
    rows
}

/// 控制面 `EngineTelemetry` 短临界区快照副本，用于在释放读锁后安全组装大盘状态。
struct TelemetrySnapshotSlice {
    opportunities_detected: u64,
    trades_filled: u64,
    trades_rolled_back: u64,
    cumulative_pnl_usd: Decimal,
    cumulative_fees_usd: Decimal,
    peak_pnl_usd: Decimal,
    max_drawdown_usd: Decimal,
    last_latency_us: u64,
    avg_latency_us: u64,
    win_rate_pct: Decimal,
    profit_factor: Decimal,
    edge_capture_ratio_pct: Decimal,
    recent_opportunities: Vec<ArbitrageOpportunity>,
    algorithm_stats: Vec<AlgorithmOpportunityStat>,
    recent_executions: Vec<ExecutionReport>,
    pnl_curve: Vec<PnlPoint>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EngineStatsSnapshot {
    pub execution_mode: ExecutionMode,
    pub feed_mode: FeedMode,
    pub config_version: u64,
    pub engine_paused: bool,
    pub uptime_secs: i64,
    pub market_updates_total: u64,
    pub opportunities_detected: u64,
    pub trades_filled: u64,
    pub trades_rolled_back: u64,
    pub cumulative_pnl_usd: Decimal,
    pub cumulative_fees_usd: Decimal,
    pub peak_pnl_usd: Decimal,
    pub max_drawdown_usd: Decimal,
    pub win_rate_pct: Decimal,
    pub profit_factor: Decimal,
    pub edge_capture_ratio_pct: Decimal,
    pub open_positions_count: usize,
    pub unacknowledged_alerts_count: usize,
    pub last_latency_us: u64,
    pub avg_latency_us: u64,
    pub enabled_strategies: Vec<StrategyKind>,
    pub enabled_exchanges: Vec<ExchangeId>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DashboardStatePayload {
    pub stats: EngineStatsSnapshot,
    pub risk: RiskStatusSnapshot,
    pub venue_health: Vec<VenueHealthSnapshot>,
    pub inventory_skew: InventorySkewReport,
    pub positions: Vec<HedgedPosition>,
    pub alerts: Vec<SystemAlert>,
    pub books: Vec<OrderBookSnapshot>,
    pub funding: Vec<FundingRateTick>,
    pub wallets: Vec<ExchangeWalletView>,
    pub recent_opportunities: Vec<ArbitrageOpportunity>,
    #[serde(default)]
    pub algorithm_stats: Vec<AlgorithmOpportunityStat>,
    pub recent_executions: Vec<ExecutionReport>,
    pub pnl_curve: Vec<PnlPoint>,
    // v1.0 ~ v3.0 Enterprise Domain, Partitioned Runtime & Distributed Worker Fleet Snapshots
    pub accounts: Vec<ExchangeAccount>,
    pub rules: Vec<SymbolRoutingRule>,
    pub instances: Vec<StrategyInstance>,
    #[serde(default)]
    pub live_strategies: Vec<InstanceLiveMonitorView>,
    #[serde(default)]
    pub exchange_ledger: crate::types::ExchangeLedgerSnapshot,
    pub subscriptions: SubscriptionPlanSnapshot,
    pub waterfall: PnlWaterfallSnapshot,
    pub dust: Vec<DustItemView>,
    pub treasury: TreasurySnapshot,
    pub alpha_decay: AlphaDecaySummary,
    pub discovered_triangles: Vec<TriangularCycleConfig>,
    pub cluster: ClusterRuntimeSnapshot,
    pub fleet: FleetClusterSnapshot,
    #[serde(default)]
    pub quant_feature_store: FeatureStoreStatusSnapshot,
    #[serde(default)]
    pub pool_conflicts: Vec<crate::fleet::StrategyPoolConflict>,
    #[serde(default)]
    pub account_pool_usage: Vec<crate::fleet::AccountPoolUsageView>,
}

struct TelemetryInner {
    opportunities_detected: u64,
    trades_filled: u64,
    trades_rolled_back: u64,
    winning_trades: u64,
    gross_wins_usd: Decimal,
    gross_losses_usd: Decimal,
    cumulative_expected_profit_usd: Decimal,
    cumulative_pnl_usd: Decimal,
    cumulative_fees_usd: Decimal,
    peak_pnl_usd: Decimal,
    max_drawdown_usd: Decimal,
    peak_protected_nav_usd: Decimal,
    last_latency_us: u64,
    total_latency_us: u64,
    recent_opportunities: VecDeque<ArbitrageOpportunity>,
    algorithm_accumulators: std::collections::HashMap<&'static str, AlgorithmStatAccumulator>,
    recent_executions: VecDeque<ExecutionReport>,
    pnl_curve: VecDeque<PnlPoint>,
}

const SIGNAL_DEDUP_WINDOW_MS: i64 = 1_500;
const SIGNAL_EDGE_JUMP_BPS: Decimal = dec!(0.5);
const FUNDING_SIGNAL_DEDUP_WINDOW_MS: i64 = 120_000;
const FUNDING_SIGNAL_EDGE_JUMP_BPS: Decimal = dec!(3.0);
const ALERT_DEDUP_COOLDOWN_MS: i64 = 600_000;
const MIN_UPTIME_FOR_FEED_CHECK_SECS: i64 = 25;

/// 运行期健康巡检发现的单项问题与修复建议。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiagnosticIssue {
    pub code: String,
    pub severity: String,
    pub component: String,
    pub summary: String,
    pub recommendation: String,
}

/// 系统全链路实时自检报告，汇总行情流、执行节点、数据库持久化、系统性能与全类别系统错误健康度。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RuntimeDiagnosticsReport {
    pub overall_status: String,
    pub timestamp_ms: i64,
    pub uptime_secs: i64,
    pub feed_mode: String,
    pub execution_mode: String,
    pub online_workers: usize,
    pub enabled_strategies: usize,
    pub live_books_total: usize,
    pub live_funding_total: usize,
    pub db_driver: String,
    pub db_connected: bool,
    pub db_using_fallback: bool,
    pub db_ping_ms: u64,
    pub host_performance: crate::observability::HostPerformanceSnapshot,
    pub pipeline_performance: crate::observability::PipelinePerformanceSnapshot,
    pub error_summary: crate::observability::SystemErrorSummary,
    pub venue_health: Vec<VenueHealthSnapshot>,
    pub issues: Vec<DiagnosticIssue>,
}

#[derive(Clone)]
pub struct ArbitrageEngine {
    pub config_mgr: ConfigManager,
    pub db: SqliteStore,
    pub observability: crate::observability::SystemObservability,
    pub audit_store: AuditStore,
    pub alert_mgr: AlertManager,
    pub position_mgr: PositionManager,
    pub credential_vault: CredentialVault,
    pub rbac: RbacManager,
    pub account_registry: AccountRegistry,
    pub catalog: InstrumentCatalog,
    pub sub_governor: SubscriptionGovernor,
    pub rule_engine: RuleAndInstanceEngine,
    pub oms: OmsAccountingEngine,
    pub treasury: TreasuryEngine,
    pub backtest_lab: BacktestAndDecayLab,
    pub cluster: ClusterRuntime,
    pub fleet: ClusterFleetCoordinator,
    pub store: MarketStore,
    pub sim_controller: SimulationController,
    pub quant_engine: QuantAlphaEngine,
    pub feature_collector: QuantFeatureCollector,
    remote_feature_store: Arc<RwLock<Option<FeatureStoreStatusSnapshot>>>,
    pub strategy_engine: StrategyEngine,
    pub risk_engine: RiskEngine,
    pub portfolio: AccountPortfolio,
    pub exchange_ledger: crate::execution::exchange_ledger::ExchangeLedgerStore,
    pub coordinator: ExecutionCoordinator,
    dynamic_executor: Arc<dyn ExchangeExecutor>,
    paper_executor: PaperExecutor,
    paused: Arc<AtomicBool>,
    worker_lease_mode: Arc<AtomicBool>,
    started_at_ms: i64,
    telemetry: Arc<RwLock<TelemetryInner>>,
    shard_worker_handles: Arc<parking_lot::Mutex<Vec<AbortHandle>>>,
    signal_dedup: Arc<parking_lot::Mutex<std::collections::HashMap<String, (i64, Decimal)>>>,
    exec_gate: Arc<tokio::sync::Mutex<()>>,
    last_rcu_publish_ms: Arc<AtomicI64>,
}

impl ArbitrageEngine {
    pub fn new(config: SystemConfig) -> Self {
        Self::new_with_persistence(ConfigManager::new(config, None), None)
    }

    pub fn new_with_persistence(config_mgr: ConfigManager, data_dir: Option<&Path>) -> Self {
        let fallback_mgr = config_mgr.clone();
        Self::try_new_with_persistence(config_mgr, data_dir).unwrap_or_else(|err| {
            tracing::error!(
                "Database initialization error ({}); falling back to embedded SQLite",
                err
            );
            let db = SqliteStore::open(data_dir).unwrap_or_default();
            Self::build_with_store(fallback_mgr, db)
        })
    }

    pub fn try_new_with_persistence(
        config_mgr: ConfigManager,
        data_dir: Option<&Path>,
    ) -> anyhow::Result<Self> {
        let initial_cfg = config_mgr.get();
        let db = SqliteStore::open_from_config(&initial_cfg.database, data_dir)?;
        Ok(Self::build_with_store(config_mgr, db))
    }

    fn build_with_store(mut config_mgr: ConfigManager, db: SqliteStore) -> Self {
        let initial_cfg = config_mgr.get();
        config_mgr.attach_store(db.clone());

        let observability = crate::observability::SystemObservability::new();
        let mut audit_store = AuditStore::new_with_db(db.clone());
        audit_store.attach_observability(observability.clone());
        let alert_mgr = AlertManager::new(config_mgr.clone(), db.clone());
        let position_mgr = PositionManager::new(db.clone());
        let credential_vault = CredentialVault::from_env();
        let cipher = SecretCipher::from_env();
        let rbac = RbacManager::new_with_db(db.clone());
        let account_registry = AccountRegistry::new_with_db_and_seed(
            cipher,
            Some(db.clone()),
            initial_cfg.seed_demo_data,
        );
        let catalog = InstrumentCatalog::new_with_db(Some(db.clone()));
        let sub_governor = SubscriptionGovernor::default();
        let rule_engine = RuleAndInstanceEngine::new_with_db_and_seed(
            Some(db.clone()),
            initial_cfg.seed_demo_data,
        );
        let oms = OmsAccountingEngine::new();
        let treasury = TreasuryEngine::new();
        let backtest_lab = BacktestAndDecayLab::new();
        let cluster = ClusterRuntime::new(
            initial_cfg.cluster.node_role,
            initial_cfg.cluster.worker_shards,
        );
        let fleet = ClusterFleetCoordinator::new();

        let store = MarketStore::new();
        let sim_controller = SimulationController::new();
        let strategy_engine = StrategyEngine::new(config_mgr.clone());
        let risk_engine =
            RiskEngine::new_with_manager_and_catalog(config_mgr.clone(), Some(catalog.clone()));
        let portfolio = AccountPortfolio::new_paper(
            &initial_cfg.paper,
            &initial_cfg.exchanges.enabled_exchanges(),
        );
        let exchange_ledger =
            crate::execution::exchange_ledger::ExchangeLedgerStore::new_with_db(Some(db.clone()));
        for ex in ExchangeId::ALL {
            let hydrated_perp = exchange_ledger.signed_perp_positions_by_exchange(ex);
            if !hydrated_perp.is_empty() {
                portfolio.replace_exchange_perp_positions(ex, hydrated_perp);
            }
        }
        // 仅在显式开启演示种子模式时注入 ARB/USDT 沙盒测试库存
        if initial_cfg.seed_demo_data {
            for ex in initial_cfg.exchanges.enabled_exchanges() {
                portfolio.set_spot_balance(ex, "ARB", dec!(3000));
            }
        }

        let paper_executor =
            PaperExecutor::new_with_manager(store.clone(), config_mgr.clone(), portfolio.clone());
        let live_executor = LiveRestExecutor::new(
            config_mgr.clone(),
            credential_vault.clone(),
            store.clone(),
            portfolio.clone(),
        );
        let dynamic_exec: Arc<dyn ExchangeExecutor> = Arc::new(DynamicModeExecutor::new(
            config_mgr.clone(),
            paper_executor.clone(),
            live_executor,
        ));

        let coordinator = ExecutionCoordinator::new_with_manager(
            Arc::clone(&dynamic_exec),
            risk_engine.clone(),
            store.clone(),
            config_mgr.clone(),
        );

        let persisted_execs = db.query_executions(None, None, 60).unwrap_or_default();
        for e in persisted_execs.iter().rev() {
            rule_engine.attribute_execution_to_instances(e, Some(&account_registry), None, false);
        }
        let mut recent_execs = VecDeque::with_capacity(80);
        for e in persisted_execs {
            recent_execs.push_back(e);
        }

        let persisted_opps = db.load_recent_opportunities(2000).unwrap_or_default();
        for opp in persisted_opps.iter().rev() {
            rule_engine.observe_opportunity_for_instances(
                opp,
                Some(&account_registry),
                None,
                false,
            );
        }
        let persisted_opp_total = db.count_opportunities().unwrap_or(0);
        let mut recent_opps = VecDeque::with_capacity(64);
        let mut initial_algo_acc: std::collections::HashMap<
            &'static str,
            AlgorithmStatAccumulator,
        > = std::collections::HashMap::new();
        for (idx, opp) in persisted_opps.into_iter().enumerate() {
            let algo_key = classify_opportunity_algorithm_key(&opp);
            initial_algo_acc.entry(algo_key).or_default().observe(&opp);
            if idx < 60 {
                recent_opps.push_back(opp);
            }
        }
        let hydrated_algo_total: u64 = initial_algo_acc.values().map(|a| a.count).sum();
        let initial_opps_detected = persisted_opp_total.max(hydrated_algo_total);

        let now_ms = Utc::now().timestamp_millis();
        let mut initial_curve = VecDeque::with_capacity(200);
        initial_curve.push_back(PnlPoint {
            timestamp_ms: now_ms,
            cumulative_pnl_usd: Decimal::ZERO,
            drawdown_usd: Decimal::ZERO,
        });

        let quant_engine = QuantAlphaEngine::new();
        let feature_collector = QuantFeatureCollector::from_env();
        quant_engine.bind_auto_trainer(feature_collector.auto_trainer().clone());

        let engine = Self {
            config_mgr,
            db,
            observability,
            audit_store,
            alert_mgr,
            position_mgr,
            credential_vault,
            rbac,
            account_registry,
            catalog,
            sub_governor,
            rule_engine,
            oms,
            treasury,
            backtest_lab,
            cluster,
            fleet,
            store,
            sim_controller,
            quant_engine,
            feature_collector,
            remote_feature_store: Arc::new(RwLock::new(None)),
            strategy_engine,
            risk_engine,
            portfolio,
            exchange_ledger,
            coordinator,
            dynamic_executor: dynamic_exec,
            paper_executor,
            paused: Arc::new(AtomicBool::new(false)),
            worker_lease_mode: Arc::new(AtomicBool::new(false)),
            started_at_ms: now_ms,
            telemetry: Arc::new(RwLock::new(TelemetryInner {
                opportunities_detected: initial_opps_detected,
                trades_filled: 0,
                trades_rolled_back: 0,
                winning_trades: 0,
                gross_wins_usd: Decimal::ZERO,
                gross_losses_usd: Decimal::ZERO,
                cumulative_expected_profit_usd: Decimal::ZERO,
                cumulative_pnl_usd: Decimal::ZERO,
                cumulative_fees_usd: Decimal::ZERO,
                peak_pnl_usd: Decimal::ZERO,
                max_drawdown_usd: Decimal::ZERO,
                peak_protected_nav_usd: Decimal::ZERO,
                last_latency_us: 0,
                total_latency_us: 0,
                recent_opportunities: recent_opps,
                algorithm_accumulators: initial_algo_acc,
                recent_executions: recent_execs,
                pnl_curve: initial_curve,
            })),
            shard_worker_handles: Arc::new(parking_lot::Mutex::new(Vec::new())),
            signal_dedup: Arc::new(parking_lot::Mutex::new(std::collections::HashMap::new())),
            exec_gate: Arc::new(tokio::sync::Mutex::new(())),
            last_rcu_publish_ms: Arc::new(AtomicI64::new(0)),
        };

        engine.sync_registry_credentials_to_vault();
        let _ = engine.reconcile_subscriptions();
        engine
    }

    /// 将账户注册表（`AccountRegistry`）中已启用的加密密钥同步至运行时内存 `CredentialVault`，支持后台保存或清空密钥后实时生效。
    pub fn sync_registry_credentials_to_vault(&self) {
        for ex in ExchangeId::ALL {
            let found = self
                .account_registry
                .primary_for_exchange(ex)
                .filter(|a| !a.encrypted_api_key.is_empty())
                .and_then(|a| {
                    self.account_registry
                        .decrypt_credentials(&a.account_id)
                        .ok()
                });
            let payload = Self::build_vault_sync_payload(ex, found);
            self.credential_vault.update(payload);
        }
    }

    /// 组装单个交易所写入内存 `CredentialVault` 的更新或清空载荷（未配置环境变量兜底时清空内存旧密钥）。
    fn build_vault_sync_payload(
        ex: ExchangeId,
        found: Option<(String, String, String)>,
    ) -> crate::execution::live::UpdateCredentialsPayload {
        let mut payload = crate::execution::live::UpdateCredentialsPayload::default();
        match (ex, found) {
            (ExchangeId::Binance, Some((k, s, _))) => {
                payload.binance_key = Some(k);
                payload.binance_secret = Some(s);
            }
            (ExchangeId::Okx, Some((k, s, p))) => {
                payload.okx_key = Some(k);
                payload.okx_secret = Some(s);
                payload.okx_passphrase = Some(p);
            }
            (ExchangeId::Bybit, Some((k, s, _))) => {
                payload.bybit_key = Some(k);
                payload.bybit_secret = Some(s);
            }
            (ExchangeId::Astralx, Some((k, s, _))) => {
                payload.astralx_key = Some(k);
                payload.astralx_secret = Some(s).filter(|v| !v.trim().is_empty());
            }
            (ExchangeId::Hotcoin, Some((k, s, _))) => {
                payload.hotcoin_key = Some(k);
                payload.hotcoin_secret = Some(s);
            }
            (ExchangeId::Hyperliquid, Some((k, s, _))) => {
                payload.hyperliquid_key = Some(k);
                payload.hyperliquid_secret = Some(s);
            }
            (_, None) => {
                let env_var = match ex {
                    ExchangeId::Binance => "BINANCE_API_KEY",
                    ExchangeId::Okx => "OKX_API_KEY",
                    ExchangeId::Bybit => "BYBIT_API_KEY",
                    ExchangeId::Astralx => "ASTRALX_API_KEY",
                    ExchangeId::Hotcoin => "HOTCOIN_API_KEY",
                    ExchangeId::Hyperliquid => "HYPERLIQUID_PRIVATE_KEY",
                };
                if std::env::var(env_var).map_or(true, |v| v.trim().is_empty()) {
                    payload.clear_exchange = Some(ex);
                }
            }
        }
        payload
    }

    /// Rebuilds the O(1) FNV-1a Inverted Symbol Dispatch Index & registers isolated strategy sandboxes
    /// whenever active routing rules, strategy instances, or shard count changes.
    pub fn sync_cluster_index(&self) {
        let mut enabled_symbols: Vec<String> = self
            .rule_engine
            .list_rules()
            .into_iter()
            .filter(|r| r.enabled)
            .map(|r| r.symbol)
            .collect();
        let cfg = self.config_mgr.get();
        for sym in &cfg.strategies.spatial.symbols {
            if !enabled_symbols.contains(sym) {
                enabled_symbols.push(sym.clone());
            }
        }
        for sym in &cfg.strategies.dislocation.symbols {
            if !enabled_symbols.contains(sym) {
                enabled_symbols.push(sym.clone());
            }
        }

        let instances = self.rule_engine.list_instances();
        let bindings: Vec<(String, Vec<String>)> = instances
            .iter()
            .filter(|i| i.enabled)
            .map(|i| (i.instance_id.clone(), i.symbols.clone()))
            .collect();

        let discovered = discover_triangular_cycles(&enabled_symbols, &["USDT"]);
        let tri_tuples: Vec<(String, String, String)> = discovered
            .iter()
            .map(|c| {
                (
                    c.leg1_symbol.clone(),
                    c.leg2_symbol.clone(),
                    c.leg3_symbol.clone(),
                )
            })
            .collect();

        let num_shards = self.cluster.shard_count();
        self.cluster
            .symbol_index
            .rebuild(&enabled_symbols, &bindings, &tri_tuples, num_shards);

        // Ensure core execution sandboxes are pre-registered for real-time watchdog visibility
        self.cluster
            .sandbox
            .ensure_registered("core-spatial", "Cross-CEX Spatial Engine");
        self.cluster
            .sandbox
            .ensure_registered("core-funding", "Spot-Perp Funding Engine");
        self.cluster
            .sandbox
            .ensure_registered("core-triangular", "Auto-Graph Triangular Engine");
        self.cluster.sandbox.ensure_registered(
            "core-dislocation-sniper",
            "Dislocation & Wick Sniper Engine",
        );
    }

    /// Hot-resizes the partitioned worker shard pool, rebuilds the O(1) symbol routing table,
    /// and seamlessly restarts active async shard worker tasks if the runtime loop is running.
    pub fn resize_cluster_shards(&self, new_count: usize) -> usize {
        let mut enabled_symbols: Vec<String> = self
            .rule_engine
            .list_rules()
            .into_iter()
            .filter(|r| r.enabled)
            .map(|r| r.symbol)
            .collect();
        let cfg = self.config_mgr.get();
        for sym in &cfg.strategies.spatial.symbols {
            if !enabled_symbols.contains(sym) {
                enabled_symbols.push(sym.clone());
            }
        }
        let bindings: Vec<(String, Vec<String>)> = self
            .rule_engine
            .list_instances()
            .into_iter()
            .filter(|i| i.enabled)
            .map(|i| (i.instance_id, i.symbols))
            .collect();
        let discovered = discover_triangular_cycles(&enabled_symbols, &["USDT"]);
        let tri_tuples: Vec<(String, String, String)> = discovered
            .iter()
            .map(|c| {
                (
                    c.leg1_symbol.clone(),
                    c.leg2_symbol.clone(),
                    c.leg3_symbol.clone(),
                )
            })
            .collect();

        let applied =
            self.cluster
                .resize_shards(new_count, &enabled_symbols, &bindings, &tri_tuples);
        let _ = self.config_mgr.update_with(true, |c| {
            c.cluster.worker_shards = applied;
            Ok(())
        });

        let had_running_workers = !self.shard_worker_handles.lock().is_empty();
        if had_running_workers {
            self.spawn_partitioned_shard_workers();
        }
        applied
    }

    /// Recomputes dynamic WebSocket topic subscriptions & connection shards whenever rules, instances,
    /// accounts, or subscription governor settings change.
    pub fn reconcile_subscriptions(&self) -> (Vec<SubscriptionTopic>, Vec<SubscriptionTopic>) {
        self.sync_cluster_index();
        if !self.is_worker_lease_mode() {
            let cfg = self.config_mgr.get();
            let rk = self.risk_engine.status_snapshot();
            let _ = self.fleet.reconcile_assignments_with_registry(
                &self.rule_engine.list_instances(),
                Some(&self.account_registry),
                &cfg.risk,
                rk.circuit_breaker_active,
                rk.circuit_breaker_reason,
                None,
            );
        }
        self.fleet.refresh_leverage_scopes(self);
        let sub_cfg = self.sub_governor.config();
        let mut desired = self.rule_engine.build_desired_subscription_set(
            &self.account_registry,
            sub_cfg.default_depth_tier,
            sub_cfg.default_push_speed,
        );
        desired.retain(|topic| {
            self.catalog
                .is_pair_listed(topic.exchange, &topic.symbol, topic.instrument)
        });
        let total_catalog = self.catalog.list_specs().len();
        self.sub_governor
            .reconcile_desired_topics(desired, total_catalog)
    }

    /// 解析指定交易所用于同步币种充提状态或鉴权行情目录的解密 API 凭证。
    pub fn resolve_venue_sync_credentials(
        &self,
        exchange: ExchangeId,
    ) -> Option<crate::catalog::sync::VenueSyncCredentials> {
        if let Some(acc) = self.account_registry.primary_for_exchange(exchange) {
            if !acc.encrypted_api_key.is_empty() {
                if let Ok((k, s, p)) = self.account_registry.decrypt_credentials(&acc.account_id) {
                    return Some(crate::catalog::sync::VenueSyncCredentials {
                        api_key: k,
                        api_secret: s,
                        passphrase: p,
                    });
                }
            }
        }
        let v = self.credential_vault.get();
        let (k, s, p) = match exchange {
            ExchangeId::Binance => (v.binance_key, v.binance_secret, None),
            ExchangeId::Okx => (v.okx_key, v.okx_secret, v.okx_passphrase),
            ExchangeId::Bybit => (v.bybit_key, v.bybit_secret, None),
            ExchangeId::Astralx => (v.astralx_key, v.astralx_secret, None),
            ExchangeId::Hotcoin => (v.hotcoin_key, v.hotcoin_secret, None),
            ExchangeId::Hyperliquid => (v.hyperliquid_key, v.hyperliquid_secret, None),
        };
        k.map(|api_key| crate::catalog::sync::VenueSyncCredentials {
            api_key,
            api_secret: s.unwrap_or_default(),
            passphrase: p.unwrap_or_default(),
        })
    }

    /// 合并 `AccountRegistry` 主账户加密密钥与全局 `CredentialVault` 回退密钥，供管理台一键平仓与现货卖出调用。
    pub fn build_effective_credential_vault(&self) -> CredentialVault {
        let non_empty = |s: String| {
            let t = s.trim().to_string();
            (!t.is_empty()).then_some(t)
        };
        let pick = |ex: ExchangeId| {
            self.resolve_venue_sync_credentials(ex).map_or(
                (None, None, None),
                |c| (non_empty(c.api_key), non_empty(c.api_secret), non_empty(c.passphrase)),
            )
        };
        let (bn_k, bn_s, _) = pick(ExchangeId::Binance);
        let (okx_k, okx_s, okx_p) = pick(ExchangeId::Okx);
        let (byb_k, byb_s, _) = pick(ExchangeId::Bybit);
        let (ast_k, ast_s, _) = pick(ExchangeId::Astralx);
        let (hot_k, hot_s, _) = pick(ExchangeId::Hotcoin);
        let (hl_k, hl_s, _) = pick(ExchangeId::Hyperliquid);
        CredentialVault::from_credentials(crate::execution::live::ExchangeCredentials {
            binance_key: bn_k,
            binance_secret: bn_s,
            okx_key: okx_k,
            okx_secret: okx_s,
            okx_passphrase: okx_p,
            bybit_key: byb_k,
            bybit_secret: byb_s,
            astralx_key: ast_k,
            astralx_secret: ast_s,
            hotcoin_key: hot_k,
            hotcoin_secret: hot_s,
            hyperliquid_key: hl_k,
            hyperliquid_secret: hl_s,
        })
    }

    /// 决议策略实例实际生效的交易所范围（未显式绑定账户时回退至当前已启用的交易所集合）。
    pub fn resolve_instance_exchanges(&self, inst: &StrategyInstance) -> Vec<ExchangeId> {
        let bound = inst.allowed_exchanges(Some(&self.account_registry));
        if !bound.is_empty() {
            return bound;
        }
        let mut out = Vec::new();
        for acc in self.account_registry.list() {
            if acc.enabled && !out.contains(&acc.exchange) {
                out.push(acc.exchange);
            }
        }
        if out.is_empty() {
            self.config_mgr.get().exchanges.enabled_exchanges()
        } else {
            out
        }
    }

    /// 按单套策略的交易所和币对范围汇总持仓、订单、成交和现货余额。
    pub fn build_strategy_detail_ledger(&self, inst: &StrategyInstance) -> serde_json::Value {
        let exchanges = self.resolve_instance_exchanges(inst);
        let scope = strategy_records::StrategyScope::new(inst, exchanges.clone());
        let match_scope = |ex, sym: &str| scope.matches(ex, sym);
        let ledger = self.exchange_ledger.snapshot(
            crate::execution::exchange_ledger::REST_LEDGER_ORDERS_CAP,
            crate::execution::exchange_ledger::REST_LEDGER_TRADES_CAP,
        );
        let venue_sync = strategy_records::venue_sync(&ledger, &exchanges);
        let open_perp: Vec<_> = ledger
            .positions
            .into_iter()
            .filter(|p| match_scope(p.exchange, &p.symbol))
            .collect();
        let all_hedged = self.position_mgr.all_positions();
        let open_hedged: Vec<_> = all_hedged
            .iter()
            .filter(|p| {
                p.status == crate::positions::PositionStatus::Open
                    && match_scope(p.exchange, &p.symbol)
            })
            .cloned()
            .collect();
        let position_history =
            self.collect_unified_position_history(&ledger.closed_positions, &all_hedged, &match_scope);
        let order_history: Vec<_> = ledger
            .orders
            .into_iter()
            .filter(|o| match_scope(o.exchange, &o.symbol))
            .collect();
        let trade_history: Vec<_> = ledger
            .trades
            .into_iter()
            .filter(|t| match_scope(t.exchange, &t.symbol))
            .collect();
        let spot_balances = self.collect_strategy_spot_balances(&exchanges, &inst.symbols);

        serde_json::json!({
            "uses_spot": inst.archetype.uses_spot(),
            "uses_perp": inst.archetype.uses_perp(),
            "bound_exchanges": exchanges,
            "symbols": inst.symbols,
            "account_statuses": venue_sync,
            "last_synced_at_ms": ledger.last_synced_at_ms,
            "open_perp_positions": open_perp,
            "open_hedged_positions": open_hedged,
            "position_history": position_history,
            "order_history": order_history,
            "trade_history": trade_history,
            "spot_balances": spot_balances,
        })
    }

    fn collect_unified_position_history<F>(
        &self,
        closed_perps: &[crate::types::ExchangeClosedPosition],
        all_hedged: &[HedgedPosition],
        match_scope: &F,
    ) -> Vec<serde_json::Value>
    where
        F: Fn(ExchangeId, &str) -> bool,
    {
        let mut rows: Vec<(i64, serde_json::Value)> = Vec::new();
        for cp in closed_perps {
            if !match_scope(cp.exchange, &cp.symbol) {
                continue;
            }
            rows.push((
                cp.closed_at_ms,
                serde_json::json!({
                    "kind": "perp",
                    "exchange": cp.exchange,
                    "symbol": cp.symbol,
                    "direction": cp.direction,
                    "closed_qty": cp.closed_qty,
                    "notional_usd": cp.notional_usd,
                    "entry_price": cp.entry_price,
                    "exit_price": cp.exit_price,
                    "realized_pnl_usd": cp.realized_pnl_usd,
                    "funding_usd": cp.cumulative_funding_usd,
                    "close_reason": cp.close_reason,
                    "opened_at_ms": cp.opened_at_ms,
                    "closed_at_ms": cp.closed_at_ms,
                }),
            ));
        }
        for hp in all_hedged {
            if hp.status != crate::positions::PositionStatus::Closed
                || !match_scope(hp.exchange, &hp.symbol)
            {
                continue;
            }
            let closed_ms = hp.closed_at_ms.unwrap_or(hp.opened_at_ms);
            rows.push((
                closed_ms,
                serde_json::json!({
                    "kind": "hedged_spot_perp",
                    "exchange": hp.exchange,
                    "symbol": hp.symbol,
                    "direction": if hp.long_instrument == InstrumentType::Perp { "LONG_PERP+SHORT_PERP" } else { "SPOT+SHORT_PERP" },
                    "closed_qty": hp.base_qty,
                    "notional_usd": hp.notional_usd,
                    "entry_price": hp.entry_perp_price,
                    "exit_price": hp.current_perp_price,
                    "realized_pnl_usd": hp.net_pnl_usd,
                    "funding_usd": hp.accrued_funding_usd,
                    "close_reason": hp.close_reason.clone().unwrap_or_else(|| "对冲双腿平仓".to_string()),
                    "opened_at_ms": hp.opened_at_ms,
                    "closed_at_ms": closed_ms,
                }),
            ));
        }
        rows.sort_by_key(|(ts, _)| std::cmp::Reverse(*ts));
        rows.into_iter().take(100).map(|(_, v)| v).collect()
    }

    fn collect_strategy_spot_balances(
        &self,
        exchanges: &[ExchangeId],
        symbols: &[String],
    ) -> Vec<serde_json::Value> {
        const STABLE_QUOTES: &[&str] = &["USDT", "USDC", "FDUSD", "BUSD"];
        let mut base_assets: Vec<String> = Vec::new();
        for sym in symbols {
            if let Some((base, _)) = crate::types::split_symbol(&sym.to_uppercase()) {
                if !STABLE_QUOTES.contains(&base) && !base_assets.iter().any(|a| a == base) {
                    base_assets.push(base.to_string());
                }
            }
        }
        let wallets = self.portfolio.snapshot_wallets(&self.store);
        let mut rows = Vec::new();
        for &ex in exchanges {
            let wallet_opt = wallets.iter().find(|w| w.exchange == ex);
            let mut seen_assets = std::collections::HashSet::new();
            for base in &base_assets {
                seen_assets.insert(base.clone());
                let amt = self.portfolio.spot_balance(ex, base);
                let px = self.store.estimate_usd_price(base).unwrap_or(Decimal::ZERO);
                let usd_val = (amt * px).round_dp(2);
                let sell_sym = format!("{}/USDT", base);
                rows.push(serde_json::json!({
                    "exchange": ex,
                    "asset": base,
                    "amount": amt.round_dp(6),
                    "usd_price": px.round_dp(6),
                    "usd_value": usd_val,
                    "is_quote_currency": false,
                    "sell_symbol": sell_sym,
                    "can_market_sell": amt > Decimal::ZERO && (usd_val >= dec!(1.0) || px.is_zero()),
                }));
            }
            if let Some(w) = wallet_opt {
                for (asset, &amt) in &w.spot_balances {
                    let up = asset.to_uppercase();
                    if seen_assets.contains(&up) || amt <= Decimal::ZERO {
                        continue;
                    }
                    let is_quote = STABLE_QUOTES.contains(&up.as_str());
                    let px = if is_quote {
                        Decimal::ONE
                    } else {
                        self.store.estimate_usd_price(&up).unwrap_or(Decimal::ZERO)
                    };
                    let usd_val = (amt * px).round_dp(2);
                    rows.push(serde_json::json!({
                        "exchange": ex,
                        "asset": up,
                        "amount": amt.round_dp(6),
                        "usd_price": px.round_dp(6),
                        "usd_value": usd_val,
                        "is_quote_currency": is_quote,
                        "sell_symbol": (!is_quote).then(|| format!("{}/USDT", up)),
                        "can_market_sell": !is_quote && amt > Decimal::ZERO && (usd_val >= dec!(1.0) || px.is_zero()),
                    }));
                }
            }
        }
        rows.sort_by(|a, b| {
            let qa = a["is_quote_currency"].as_bool().unwrap_or(false);
            let qb = b["is_quote_currency"].as_bool().unwrap_or(false);
            qa.cmp(&qb).then_with(|| {
                let va = a["usd_value"]
                    .as_str()
                    .and_then(|s| s.parse::<Decimal>().ok())
                    .unwrap_or(Decimal::ZERO);
                let vb = b["usd_value"]
                    .as_str()
                    .and_then(|s| s.parse::<Decimal>().ok())
                    .unwrap_or(Decimal::ZERO);
                vb.cmp(&va)
            })
        });
        rows
    }

    async fn close_matching_hedged_positions(
        &self,
        exchanges: &[ExchangeId],
        sym_filter: &[String],
        hedged_id: Option<Uuid>,
        reason: &str,
    ) -> (usize, Vec<String>, Vec<String>) {
        let mut hedged_closed = 0usize;
        let mut closed_orders = Vec::new();
        let mut errors = Vec::new();
        for hp in self.position_mgr.all_positions() {
            if hp.status != crate::positions::PositionStatus::Open {
                continue;
            }
            let match_id = hedged_id.is_none_or(|id| hp.id == id);
            let match_ex_sym = exchanges.contains(&hp.exchange)
                && (sym_filter.is_empty()
                    || sym_filter.iter().any(|s| s.eq_ignore_ascii_case(&hp.symbol)));
            if match_id && (hedged_id.is_some() || match_ex_sym) {
                match self.close_hedged_position(hp.id, reason).await {
                    Ok(c) => {
                        hedged_closed += 1;
                        closed_orders.push(format!("{} {} 期现双腿平仓", c.exchange, c.symbol));
                    }
                    Err(e) => errors.push(format!("{} {} 期现平仓失败: {}", hp.exchange, hp.symbol, e)),
                }
            }
        }
        (hedged_closed, closed_orders, errors)
    }

    fn archive_and_refresh_perp_ledger(
        &self,
        exchanges: &[ExchangeId],
        sym_filter: &[String],
        reason: &str,
        is_live: bool,
    ) -> (usize, Vec<String>) {
        let mut archived_count = 0usize;
        let mut notes = Vec::new();
        for &ex in exchanges {
            let archived = if sym_filter.is_empty() {
                self.exchange_ledger
                    .archive_manual_closed_positions(ex, None, reason)
            } else {
                sym_filter
                    .iter()
                    .flat_map(|s| {
                        self.exchange_ledger
                            .archive_manual_closed_positions(ex, Some(s), reason)
                    })
                    .collect()
            };
            if !is_live {
                archived_count += archived.len();
                for a in &archived {
                    notes.push(format!(
                        "{} {} {} {}",
                        a.exchange.as_str().to_uppercase(),
                        a.symbol,
                        a.direction,
                        a.closed_qty
                    ));
                }
            }
            let signed = self.exchange_ledger.signed_perp_positions_by_exchange(ex);
            self.portfolio.replace_exchange_perp_positions(ex, signed);
        }
        (archived_count, notes)
    }

    /// 按策略实例范围平掉单笔或全部在途合约/对冲仓位（同时兼容实盘 `reduceOnly` 平仓与模拟盘持仓归档）。
    pub async fn close_strategy_positions(
        &self,
        inst: &StrategyInstance,
        target_ex: Option<ExchangeId>,
        target_sym: Option<&str>,
        hedged_id: Option<Uuid>,
        reason: &str,
    ) -> serde_json::Value {
        let exchanges: Vec<ExchangeId> = match target_ex {
            Some(ex) => vec![ex],
            None => self.resolve_instance_exchanges(inst),
        };
        let sym_filter: Vec<String> = match target_sym.map(str::trim).filter(|s| !s.is_empty()) {
            Some(s) => vec![s.to_uppercase()],
            None => inst.symbols.iter().map(|s| s.to_uppercase()).collect(),
        };
        let (hedged_closed, mut closed_orders, mut errors) = self
            .close_matching_hedged_positions(&exchanges, &sym_filter, hedged_id, reason)
            .await;

        let mut perp_closed = 0usize;
        let is_live = self.config_mgr.get().execution_mode == ExecutionMode::Live;
        if hedged_id.is_none() {
            if is_live {
                let allow_opt = (!sym_filter.is_empty()).then_some(sym_filter.as_slice());
                let synced_snap = self.exchange_ledger.snapshot(
                    crate::execution::exchange_ledger::REST_LEDGER_ORDERS_CAP,
                    crate::execution::exchange_ledger::REST_LEDGER_TRADES_CAP,
                );
                let live_exec = LiveRestExecutor::new(
                    self.config_mgr.clone(),
                    self.build_effective_credential_vault(),
                    self.store.clone(),
                    self.portfolio.clone(),
                );
                let rep = live_exec
                    .flatten_scoped_live_perp_positions(&exchanges, allow_opt, &synced_snap.positions)
                    .await;
                perp_closed += rep.binance_closed + rep.hyperliquid_closed + rep.other_closed;
                closed_orders.extend(rep.closed_orders);
                errors.extend(rep.errors);
            }
            let (paper_cnt, paper_notes) =
                self.archive_and_refresh_perp_ledger(&exchanges, &sym_filter, reason, is_live);
            perp_closed += paper_cnt;
            closed_orders.extend(paper_notes);
            if is_live && perp_closed > 0 {
                self.sync_live_exchange_balances_raw().await;
            }
        }
        self.publish_rcu_snapshot();
        serde_json::json!({
            "perp_closed": perp_closed,
            "hedged_closed": hedged_closed,
            "total_closed": perp_closed + hedged_closed,
            "closed_orders": closed_orders,
            "errors": errors,
        })
    }

    async fn liquidate_single_spot_balance(
        &self,
        ex: ExchangeId,
        asset: &str,
        is_live: bool,
        live_exec: &LiveRestExecutor,
    ) -> Option<Result<(Decimal, String), (bool, String)>> {
        use crate::execution::ExchangeExecutor;
        use crate::types::{OrderRequest, OrderType, Side};

        let raw_bal = self.portfolio.spot_balance(ex, asset);
        if raw_bal <= Decimal::ZERO {
            return None;
        }
        let pair = format!("{}/USDT", asset);
        let qty = match self.catalog.get(ex, &pair, InstrumentType::Spot) {
            Some(spec) if spec.qty_step > Decimal::ZERO => {
                (raw_bal / spec.qty_step).floor() * spec.qty_step
            }
            _ => raw_bal.round_dp(6),
        };
        let est_px = self.store.estimate_usd_price(asset).unwrap_or(Decimal::ZERO);
        if qty <= Decimal::ZERO || (!est_px.is_zero() && qty * est_px < dec!(1.0)) {
            return Some(Err((
                false,
                format!(
                    "{} {} 余额 {} 低于最小可卖门槛，已跳过",
                    ex.as_str().to_uppercase(),
                    asset,
                    raw_bal.round_dp(6)
                ),
            )));
        }
        let req = OrderRequest {
            client_order_id: format!(
                "sell-{}-{}",
                asset.to_lowercase(),
                Utc::now().timestamp_millis() % 1_000_000
            ),
            exchange: ex,
            symbol: pair,
            instrument: InstrumentType::Spot,
            side: Side::Sell,
            order_type: OrderType::Market,
            quantity: qty,
            limit_price: (est_px > Decimal::ZERO).then_some(est_px),
            is_rollback: false,
        };
        let res = if is_live {
            live_exec.execute_order(0, req).await
        } else {
            self.paper_executor.execute_order(0, req).await
        };
        if res.success {
            let proceeds = (res.filled_qty * res.avg_fill_price).round_dp(2);
            Some(Ok((
                proceeds,
                format!(
                    "{} 卖出 {} {} @ ${:.4} (约 ${:.2})",
                    ex.as_str().to_uppercase(),
                    res.filled_qty.normalize(),
                    asset,
                    res.avg_fill_price,
                    proceeds
                ),
            )))
        } else {
            Some(Err((
                true,
                format!(
                    "{} 卖出 {} 失败: {}",
                    ex.as_str().to_uppercase(),
                    asset,
                    res.error.unwrap_or_else(|| "unknown error".to_string())
                ),
            )))
        }
    }

    /// 按策略实例范围执行单币种或全部非稳定币现货余额一键市价卖出（自动向下对齐交易所 `qty_step` 步长并跳过碎股）。
    pub async fn sell_strategy_spot_inventory(
        &self,
        inst: &StrategyInstance,
        target_ex: Option<ExchangeId>,
        target_asset: Option<&str>,
    ) -> serde_json::Value {
        const STABLE_QUOTES: &[&str] = &["USDT", "USDC", "FDUSD", "BUSD"];
        let exchanges: Vec<ExchangeId> = match target_ex {
            Some(ex) => vec![ex],
            None => self.resolve_instance_exchanges(inst),
        };
        let mut target_assets: Vec<String> = Vec::new();
        if let Some(a) = target_asset.map(str::trim).filter(|s| !s.is_empty()) {
            let up = a.to_uppercase();
            if !STABLE_QUOTES.contains(&up.as_str()) {
                target_assets.push(up);
            }
        } else {
            for sym in &inst.symbols {
                if let Some((b, _)) = crate::types::split_symbol(&sym.to_uppercase()) {
                    if !STABLE_QUOTES.contains(&b) && !target_assets.iter().any(|x| x == b) {
                        target_assets.push(b.to_string());
                    }
                }
            }
        }

        let is_live = self.config_mgr.get().execution_mode == ExecutionMode::Live;
        let live_exec = LiveRestExecutor::new(
            self.config_mgr.clone(),
            self.build_effective_credential_vault(),
            self.store.clone(),
            self.portfolio.clone(),
        );
        let mut sold_items = Vec::new();
        let mut skipped_notes = Vec::new();
        let mut errors = Vec::new();
        let mut total_sold_usd = Decimal::ZERO;

        for &ex in &exchanges {
            for asset in &target_assets {
                match self
                    .liquidate_single_spot_balance(ex, asset, is_live, &live_exec)
                    .await
                {
                    Some(Ok((proceeds, msg))) => {
                        total_sold_usd += proceeds;
                        sold_items.push(msg);
                    }
                    Some(Err((true, err_msg))) => errors.push(err_msg),
                    Some(Err((false, skip_msg))) => skipped_notes.push(skip_msg),
                    None => {}
                }
            }
        }
        if is_live && !sold_items.is_empty() {
            self.sync_live_exchange_balances_raw().await;
        }
        self.publish_rcu_snapshot();
        serde_json::json!({
            "sold_count": sold_items.len(),
            "total_sold_usd": total_sold_usd.round_dp(2),
            "sold_items": sold_items,
            "skipped_notes": skipped_notes,
            "errors": errors,
        })
    }

    /// 计算单个实盘策略实例当前关联在途仓位的合计浮动净盈亏（仅对实盘阶段策略计入关联交易所与监控币对的在途持仓浮盈浮亏）。
    pub fn compute_instance_open_unrealized_pnl(&self, inst: &StrategyInstance) -> Decimal {
        if !matches!(
            inst.stage,
            InstanceLifecycleStage::CanaryLive | InstanceLifecycleStage::ProductionLive
        ) {
            return Decimal::ZERO;
        }
        let exchanges = self.resolve_instance_exchanges(inst);
        let sym_set: std::collections::HashSet<String> = inst
            .symbols
            .iter()
            .map(|s| s.trim().to_uppercase())
            .filter(|s| !s.is_empty())
            .collect();
        let match_scope = |ex: ExchangeId, sym: &str| {
            exchanges.contains(&ex) && (sym_set.is_empty() || sym_set.contains(&sym.to_uppercase()))
        };
        let ledger = self.exchange_ledger.snapshot(
            crate::execution::exchange_ledger::WS_LEDGER_ORDERS_CAP,
            crate::execution::exchange_ledger::WS_LEDGER_TRADES_CAP,
        );
        let perp_upnl: Decimal = ledger
            .positions
            .iter()
            .filter(|p| match_scope(p.exchange, &p.symbol))
            .map(|p| p.unrealized_pnl_usd)
            .sum();
        let hedged_upnl: Decimal = self
            .position_mgr
            .all_positions()
            .iter()
            .filter(|p| {
                p.status == crate::positions::PositionStatus::Open
                    && match_scope(p.exchange, &p.symbol)
            })
            .map(|p| p.net_pnl_usd)
            .sum();
        (perp_upnl + hedged_upnl).round_dp(4)
    }

    /// 逐一巡检全部已启用且配置了独立亏损保护（`max_loss_usd > 0`）的策略实例；超限时仅自动停止该策略并按配置平仓/卖出现货，不影响其他策略。
    pub async fn evaluate_all_strategies_loss_protection(&self) -> Vec<String> {
        let now_ms = Utc::now().timestamp_millis();
        let mut tripped_ids = Vec::new();
        for inst in self.rule_engine.list_instances() {
            if !inst.enabled || inst.max_loss_usd <= Decimal::ZERO {
                continue;
            }
            let open_upnl = self.compute_instance_open_unrealized_pnl(&inst);
            let cur_loss = inst.current_tracked_loss_usd(open_upnl);
            if cur_loss < inst.max_loss_usd {
                continue;
            }
            let realized_cycle =
                (inst.realized_pnl_usd - inst.loss_guard_baseline_pnl_usd).round_dp(4);
            let is_live_stage = matches!(
                inst.stage,
                InstanceLifecycleStage::CanaryLive | InstanceLifecycleStage::ProductionLive
            );
            let do_unwind = is_live_stage
                && inst.loss_protection_action == crate::rules::LossProtectionAction::StopAndUnwind;
            let action_note = if do_unwind {
                "已自动停止该策略并执行平仓止损"
            } else {
                "已自动停止该策略（保留在途持仓）"
            };
            let reason = format!(
                "触发单策略亏损保护：本周期净亏损 -${:.4}（已实现 ${:.4} + 在途浮盈亏 ${:.4}）达到保护阈值 ${:.2}，{}",
                cur_loss, realized_cycle, open_upnl, inst.max_loss_usd, action_note
            );
            let Some(tripped_inst) =
                self.rule_engine
                    .trip_instance_loss_guard(&inst.instance_id, reason.clone(), now_ms)
            else {
                continue;
            };
            let _ = self.reconcile_subscriptions();
            if do_unwind {
                let _ = self
                    .close_strategy_positions(
                        &tripped_inst,
                        None,
                        None,
                        None,
                        "触发单策略亏损保护自动平仓",
                    )
                    .await;
                if tripped_inst.archetype.uses_spot() {
                    let _ = self
                        .sell_strategy_spot_inventory(&tripped_inst, None, None)
                        .await;
                }
            }
            self.audit_store.record(
                "system_risk_guard",
                "risk",
                "strategy_loss_protection_tripped",
                format!("Strategy '{}' ({}) — {}", tripped_inst.name, tripped_inst.instance_id, reason),
                self.config_mgr.version(),
            );
            self.alert_mgr.emit(
                AlertSeverity::Critical,
                "strategy_loss_guard",
                format!("单策略亏损保护触发：{}", tripped_inst.name),
                reason,
            );
            tripped_ids.push(tripped_inst.instance_id);
        }
        if !tripped_ids.is_empty() {
            self.publish_rcu_snapshot();
        }
        tripped_ids
    }

    /// 同步单个交易所或并发全量同步 5 家交易所的活跃币对、下单精度及单币种充提状态，并立即重算行情订阅集合。
    pub async fn sync_exchange_catalog(
        &self,
        target: Option<ExchangeId>,
    ) -> Vec<crate::catalog::VenueCatalogSyncStatus> {
        let targets: Vec<ExchangeId> = match target {
            Some(ex) => vec![ex],
            None => ExchangeId::ALL.to_vec(),
        };
        let futs = targets.into_iter().map(|ex| {
            let creds = self.resolve_venue_sync_credentials(ex);
            let cat = self.catalog.clone();
            let st = self.store.clone();
            async move { cat.sync_single_venue(ex, creds.as_ref(), Some(&st)).await }
        });
        let statuses = futures_util::future::join_all(futs).await;
        let _ = self.reconcile_subscriptions();
        self.publish_rcu_snapshot();
        statuses
    }

    /// 提取当前所有套利规则涉及的交易对与基础/计价币种集合，用于目录检索置顶排序。
    pub fn active_rule_symbols_and_assets(
        &self,
    ) -> (
        std::collections::HashSet<String>,
        std::collections::HashSet<String>,
    ) {
        let mut syms = std::collections::HashSet::new();
        let mut assets = std::collections::HashSet::new();
        for r in self.rule_engine.list_rules() {
            let s = r.symbol.to_uppercase();
            if let Some((b, q)) = crate::types::split_symbol(&s) {
                assets.insert(b.to_string());
                assets.insert(q.to_string());
            }
            syms.insert(s);
        }
        (syms, assets)
    }

    /// Evaluates total portfolio NAV drawdown using `total_protected_nav_usd` (`wallet_equity + in_flight_usd`)
    /// so cross-chain rebalance withdrawals NEVER trigger a false Daily Drawdown Kill-Switch.
    pub fn evaluate_protected_nav_drawdown_usd(&self) -> Decimal {
        let snap = self.treasury.snapshot(&self.portfolio, &self.store);
        if snap.total_protected_nav_usd <= Decimal::ZERO {
            return Decimal::ZERO;
        }
        let mut guard = self.telemetry.write();
        if snap.total_protected_nav_usd > guard.peak_protected_nav_usd {
            guard.peak_protected_nav_usd = snap.total_protected_nav_usd;
        }
        (guard.peak_protected_nav_usd - snap.total_protected_nav_usd)
            .max(Decimal::ZERO)
            .round_dp(2)
    }

    pub fn set_paused(&self, paused: bool) {
        self.paused.store(paused, Ordering::SeqCst);
    }

    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::SeqCst)
    }

    pub fn set_worker_lease_mode(&self, enabled: bool) {
        self.worker_lease_mode.store(enabled, Ordering::SeqCst);
    }

    pub fn is_worker_lease_mode(&self) -> bool {
        self.worker_lease_mode.load(Ordering::SeqCst)
    }

    pub fn cumulative_pnl_usd(&self) -> Decimal {
        self.telemetry.read().cumulative_pnl_usd
    }

    /// 返回当前按捕获次数降序排列的 9 大套利算法机会对比统计榜。
    pub fn algorithm_opportunity_stats(&self) -> Vec<AlgorithmOpportunityStat> {
        let guard = self.telemetry.read();
        build_algorithm_leaderboard(&guard.algorithm_accumulators)
    }

    /// 接收分布式工作节点推送的实时套利或量化信号，执行路由窗口去重、记录结构化日志并启动 50ms 衰减追踪；返回是否为新有效信号。
    pub fn ingest_remote_opportunity(&self, opp: ArbitrageOpportunity) -> bool {
        let now_ms = Utc::now().timestamp_millis();
        {
            let rk = opp.route_key.as_str();
            let (win_ms, jump_bps) = if rk.starts_with("quant_xs:") {
                (180_000i64, dec!(4.0))
            } else if rk.starts_with("quant_breakout:") || rk.starts_with("quant_ml:") {
                (60_000i64, dec!(3.5))
            } else if rk.starts_with("quant_hl_cascade:") {
                (45_000i64, dec!(3.0))
            } else if rk.starts_with("quant_obi:") {
                (20_000i64, dec!(2.5))
            } else if opp.strategy == StrategyKind::FundingRate {
                (FUNDING_SIGNAL_DEDUP_WINDOW_MS, FUNDING_SIGNAL_EDGE_JUMP_BPS)
            } else {
                (SIGNAL_DEDUP_WINDOW_MS, SIGNAL_EDGE_JUMP_BPS)
            };
            let mut dedup = self.signal_dedup.lock();
            if let Some(&(prev_ms, prev_bps)) = dedup.get(&opp.route_key) {
                let elapsed = now_ms.saturating_sub(prev_ms);
                let delta = opp.net_edge_bps - prev_bps;
                if elapsed < win_ms && delta < jump_bps {
                    return false;
                }
                let static_win = win_ms.max(60_000);
                if elapsed < static_win && delta.abs() < jump_bps {
                    return false;
                }
            }
            dedup.insert(opp.route_key.clone(), (now_ms, opp.net_edge_bps));
        }

        let mut guard = self.telemetry.write();
        if guard
            .recent_opportunities
            .iter()
            .any(|prev| prev.id == opp.id)
        {
            return false;
        }
        guard.opportunities_detected += 1;
        let algo_key = classify_opportunity_algorithm_key(&opp);
        guard
            .algorithm_accumulators
            .entry(algo_key)
            .or_default()
            .observe(&opp);
        if guard.recent_opportunities.len() >= 60 {
            guard.recent_opportunities.pop_back();
        }
        guard.recent_opportunities.push_front(opp.clone());
        drop(guard);

        self.audit_store.persist_opportunity(&opp);

        tracing::info!(
            strategy = ?opp.strategy,
            route = %opp.route_key,
            net_edge_bps = %opp.net_edge_bps,
            expected_profit_usd = %opp.expected_profit_usd,
            "捕获有效实时套利机会"
        );
        if tokio::runtime::Handle::try_current().is_ok() {
            self.backtest_lab
                .spawn_post_signal_decay_probe(opp, self.store.clone());
        }
        true
    }

    pub async fn close_hedged_position(
        &self,
        position_id: Uuid,
        reason: impl Into<String>,
    ) -> anyhow::Result<HedgedPosition> {
        let closed = self
            .position_mgr
            .close_position(position_id, Arc::clone(&self.dynamic_executor), reason)
            .await?;

        self.alert_mgr.emit(
            AlertSeverity::Info,
            "positions",
            format!(
                "Closed {} {} Hedged Position",
                closed.exchange, closed.symbol
            ),
            format!(
                "Dual-leg unwind completed. Realized Net PnL: ${:.4} (Funding: ${:.4})",
                closed.net_pnl_usd, closed.accrued_funding_usd
            ),
        );
        Ok(closed)
    }

    pub fn settle_open_funding(&self) -> Decimal {
        let open_before = self.position_mgr.all_positions();
        let collected = self
            .position_mgr
            .settle_funding_interval(&self.store, &self.portfolio);
        if !collected.is_zero() {
            let first_open = open_before
                .into_iter()
                .find(|p| p.status == crate::positions::PositionStatus::Open);
            if let Some(p) = first_open {
                self.oms
                    .record_funding_settlement(p.exchange, &p.symbol, collected);
            } else {
                self.oms
                    .record_funding_settlement(ExchangeId::Okx, "ETH/USDT", collected);
            }

            let mut guard = self.telemetry.write();
            guard.cumulative_pnl_usd = (guard.cumulative_pnl_usd + collected).round_dp(4);
            if guard.cumulative_pnl_usd > guard.peak_pnl_usd {
                guard.peak_pnl_usd = guard.cumulative_pnl_usd;
            }
            let dd = (guard.peak_pnl_usd - guard.cumulative_pnl_usd).max(Decimal::ZERO);
            let cum = guard.cumulative_pnl_usd;
            guard.pnl_curve.push_back(PnlPoint {
                timestamp_ms: Utc::now().timestamp_millis(),
                cumulative_pnl_usd: cum,
                drawdown_usd: dd,
            });
        }
        collected
    }

    pub fn trigger_rollback_demo(&self) {
        self.paper_executor.arm_one_shot_leg_failure(1);
        self.risk_engine.clear_cooldown();
        self.sim_controller.inject(
            InjectedScenario::SpatialDislocation {
                symbol: "BTC/USDT".to_string(),
                cheap_exchange: ExchangeId::Binance,
                rich_exchange: ExchangeId::Okx,
                spread_bps: Decimal::new(42, 0),
            },
            1_800,
        );
    }

    pub fn clear_telemetry_history(&self) {
        self.oms.reset();
        self.rule_engine.clear_runtime_telemetry();
        let _ = self.db.clear_opportunities();
        let mut guard = self.telemetry.write();
        guard.opportunities_detected = 0;
        guard.trades_filled = 0;
        guard.trades_rolled_back = 0;
        guard.winning_trades = 0;
        guard.gross_wins_usd = Decimal::ZERO;
        guard.gross_losses_usd = Decimal::ZERO;
        guard.cumulative_expected_profit_usd = Decimal::ZERO;
        guard.cumulative_pnl_usd = Decimal::ZERO;
        guard.cumulative_fees_usd = Decimal::ZERO;
        guard.peak_pnl_usd = Decimal::ZERO;
        guard.max_drawdown_usd = Decimal::ZERO;
        guard.last_latency_us = 0;
        guard.total_latency_us = 0;
        guard.recent_opportunities.clear();
        guard.algorithm_accumulators.clear();
        guard.recent_executions.clear();
        guard.pnl_curve.clear();
        guard.pnl_curve.push_back(PnlPoint {
            timestamp_ms: Utc::now().timestamp_millis(),
            cumulative_pnl_usd: Decimal::ZERO,
            drawdown_usd: Decimal::ZERO,
        });
    }

    /// 导出近期执行流水，保留原始状态及列顺序，追加实际执行实例和逐腿回报。
    pub fn export_executions_csv(&self) -> String {
        let reports = self.telemetry.read().recent_executions.clone();
        let mut out = String::from(concat!(
            "execution_id,timestamp_ms,strategy,status,notional_usd,expected_profit_usd,",
            "realized_pnl_usd,total_fees_usd,latency_us,summary,execution_instance_id,leg_results,rollback_results\n"
        ));
        for ex in reports.iter().rev() {
            let fields = [
                ex.execution_id.to_string(),
                ex.timestamp_ms.to_string(),
                format!("{:?}", ex.strategy),
                format!("{:?}", ex.status),
                ex.notional_usd.to_string(),
                ex.expected_profit_usd.to_string(),
                ex.realized_pnl_usd.to_string(),
                ex.total_fees_usd.to_string(),
                ex.total_latency_us.to_string(),
                Self::csv_text(&ex.summary),
                Self::csv_text(ex.execution_instance_id.as_deref().unwrap_or_default()),
                Self::csv_legs(&ex.leg_results, false),
                Self::csv_legs(&ex.rollback_results, true),
            ];
            out.push_str(&fields.join(","));
            out.push('\n');
        }
        out
    }

    /// 将成交和回滚腿编码为可逐笔解析的 JSON 数组，仅导出对账字段。
    fn csv_legs(legs: &[crate::types::LegExecutionResult], rollback: bool) -> String {
        let values = legs
            .iter()
            .map(|leg| strategy_records::execution_leg(leg, rollback))
            .collect();
        Self::csv_text(&serde_json::Value::Array(values).to_string())
    }

    /// 双写文本内的引号，避免外部文本被电子表格当成公式执行。
    fn csv_text(value: &str) -> String {
        let formula = value.trim_start().starts_with(['=', '+', '-', '@']);
        let prefix = if formula { "'" } else { "" };
        format!("\"{prefix}{}\"", value.replace('"', "\"\""))
    }

    /// Exports Prometheus OpenMetrics text format for institutional Grafana scraping (`GET /metrics`).
    pub fn export_prometheus_metrics(&self) -> String {
        let snap = self.dashboard_snapshot();
        let conflated_total: u64 = snap
            .cluster
            .shards
            .iter()
            .map(|s| s.conflated_ticks_total)
            .sum();
        let panics_total: u64 = snap
            .cluster
            .sandboxes
            .iter()
            .map(|s| s.panics_caught_total)
            .sum();

        let mut out = format!(
            "# HELP arbitrage_net_pnl_usd Cumulative realized net PnL in USD\n\
             # TYPE arbitrage_net_pnl_usd gauge\n\
             arbitrage_net_pnl_usd {}\n\
             # HELP arbitrage_trades_filled_total Total atomic multi-leg executions filled\n\
             # TYPE arbitrage_trades_filled_total counter\n\
             arbitrage_trades_filled_total {}\n\
             # HELP arbitrage_rollbacks_total Total single-leg emergency rollbacks executed\n\
             # TYPE arbitrage_rollbacks_total counter\n\
             arbitrage_rollbacks_total {}\n\
             # HELP arbitrage_opportunities_detected_total Total net-positive arbitrage signals detected\n\
             # TYPE arbitrage_opportunities_detected_total counter\n\
             arbitrage_opportunities_detected_total {}\n\
             # HELP arbitrage_protected_nav_usd Total portfolio NAV including in-flight cross-chain transfers\n\
             # TYPE arbitrage_protected_nav_usd gauge\n\
             arbitrage_protected_nav_usd {}\n\
             # HELP arbitrage_in_flight_usd Value of assets currently in cross-chain transit\n\
             # TYPE arbitrage_in_flight_usd gauge\n\
             arbitrage_in_flight_usd {}\n\
             # HELP arbitrage_active_ws_topics Active market data WebSocket topics subscribed\n\
             # TYPE arbitrage_active_ws_topics gauge\n\
             arbitrage_active_ws_topics {}\n\
             # HELP arbitrage_pruned_ws_topics_total Idle market data topics pruned to save bandwidth\n\
             # TYPE arbitrage_pruned_ws_topics_total gauge\n\
             arbitrage_pruned_ws_topics_total {}\n\
             # HELP arbitrage_circuit_breaker_active 1 if risk circuit breaker is tripped, else 0\n\
             # TYPE arbitrage_circuit_breaker_active gauge\n\
             arbitrage_circuit_breaker_active {}\n\
             # HELP arbitrage_cluster_worker_shards Active consistent-hash partitioned worker shards\n\
             # TYPE arbitrage_cluster_worker_shards gauge\n\
             arbitrage_cluster_worker_shards {}\n\
             # HELP arbitrage_conflated_ticks_total Stale intermediate market ticks coalesced under burst backpressure\n\
             # TYPE arbitrage_conflated_ticks_total counter\n\
             arbitrage_conflated_ticks_total {}\n\
             # HELP arbitrage_sandbox_panics_caught_total Strategy panics isolated by catch_unwind without crashing runtime\n\
             # TYPE arbitrage_sandbox_panics_caught_total counter\n\
             arbitrage_sandbox_panics_caught_total {}\n\
             # HELP arbitrage_wal_flushed_records_total Records committed asynchronously via write-behind WAL batcher\n\
             # TYPE arbitrage_wal_flushed_records_total counter\n\
             arbitrage_wal_flushed_records_total {}\n\
             # HELP arbitrage_inverted_index_pruned_pct Percentage of redundant O(N*M) strategy scans pruned by O(1) index\n\
             # TYPE arbitrage_inverted_index_pruned_pct gauge\n\
             arbitrage_inverted_index_pruned_pct {}\n",
            snap.stats.cumulative_pnl_usd,
            snap.stats.trades_filled,
            snap.stats.trades_rolled_back,
            snap.stats.opportunities_detected,
            snap.treasury.total_protected_nav_usd,
            snap.treasury.in_flight_usd,
            snap.subscriptions.active_topics_count,
            snap.subscriptions.pruned_idle_topics_count,
            if snap.risk.circuit_breaker_active { 1 } else { 0 },
            snap.cluster.worker_shards_count,
            conflated_total,
            panics_total,
            snap.cluster.wal_writer.flushed_records_total,
            snap.cluster.inverted_index_pruned_pct,
        );
        out.push_str("# HELP arbitrage_venue_live_books Active live orderbooks per exchange\n# TYPE arbitrage_venue_live_books gauge\n");
        for vh in &snap.venue_health {
            out.push_str(&format!(
                "arbitrage_venue_live_books{{exchange=\"{}\",status=\"{}\"}} {}\n",
                vh.exchange.as_str(),
                vh.status,
                vh.live_pairs_count
            ));
        }
        self.append_perf_and_error_prometheus(&mut out, &snap, panics_total);
        out
    }

    /// 向 Prometheus 导出缓冲区追加主机资源性能、HTTP 网关延迟及分类系统错误指标。
    fn append_perf_and_error_prometheus(
        &self,
        out: &mut String,
        snap: &DashboardStatePayload,
        sandbox_panics: u64,
    ) {
        let host = self.observability.sample_host_performance();
        let (http_reqs, http_avg_ms, http_max_ms, http_slow) =
            self.observability.http_latency_stats();
        let ws_disc: u64 = snap.venue_health.iter().map(|v| v.disconnect_count).sum();
        let quarantined = snap
            .cluster
            .sandboxes
            .iter()
            .filter(|s| s.status == crate::types::SandboxStatus::QuarantinedPanic)
            .count();
        let errs = self.observability.error_summary(
            sandbox_panics,
            quarantined,
            snap.cluster.wal_writer.dropped_overflow_total,
            snap.stats.trades_rolled_back,
            ws_disc,
        );
        out.push_str(&format!(
            "# HELP arbitrage_host_cpu_load_1m 1-minute OS load average\n\
             # TYPE arbitrage_host_cpu_load_1m gauge\n\
             arbitrage_host_cpu_load_1m {}\n\
             # HELP arbitrage_host_memory_used_pct Host physical memory utilization percent\n\
             # TYPE arbitrage_host_memory_used_pct gauge\n\
             arbitrage_host_memory_used_pct {}\n\
             # HELP arbitrage_host_memory_available_mb Host available physical memory in MB\n\
             # TYPE arbitrage_host_memory_available_mb gauge\n\
             arbitrage_host_memory_available_mb {}\n\
             # HELP arbitrage_host_swap_used_mb Host swap memory used in MB\n\
             # TYPE arbitrage_host_swap_used_mb gauge\n\
             arbitrage_host_swap_used_mb {}\n\
             # HELP arbitrage_process_rss_mb Process resident set size in MB\n\
             # TYPE arbitrage_process_rss_mb gauge\n\
             arbitrage_process_rss_mb {}\n\
             # HELP arbitrage_process_open_fds Open file descriptors count\n\
             # TYPE arbitrage_process_open_fds gauge\n\
             arbitrage_process_open_fds {}\n\
             # HELP arbitrage_http_requests_total Total HTTP API requests processed\n\
             # TYPE arbitrage_http_requests_total counter\n\
             arbitrage_http_requests_total {}\n\
             # HELP arbitrage_http_avg_latency_ms Average HTTP API latency in ms\n\
             # TYPE arbitrage_http_avg_latency_ms gauge\n\
             arbitrage_http_avg_latency_ms {}\n\
             # HELP arbitrage_http_max_latency_ms Peak HTTP API latency in ms\n\
             # TYPE arbitrage_http_max_latency_ms gauge\n\
             arbitrage_http_max_latency_ms {}\n\
             # HELP arbitrage_http_slow_requests_total HTTP API requests exceeding slow threshold\n\
             # TYPE arbitrage_http_slow_requests_total counter\n\
             arbitrage_http_slow_requests_total {}\n\
             # HELP arbitrage_system_errors_total Categorized system runtime errors\n\
             # TYPE arbitrage_system_errors_total counter\n\
             arbitrage_system_errors_total{{category=\"runtime_panic\"}} {}\n\
             arbitrage_system_errors_total{{category=\"sandbox_panic\"}} {}\n\
             arbitrage_system_errors_total{{category=\"http_5xx\"}} {}\n\
             arbitrage_system_errors_total{{category=\"database\"}} {}\n\
             arbitrage_system_errors_total{{category=\"wal_drop\"}} {}\n\
             arbitrage_system_errors_total{{category=\"execution\"}} {}\n\
             arbitrage_system_errors_total{{category=\"ws_disconnect\"}} {}\n",
            host.cpu_load_1m,
            host.host_mem_used_pct,
            host.host_mem_available_mb,
            host.host_swap_used_mb,
            host.process_rss_mb,
            host.open_fds_count,
            http_reqs,
            http_avg_ms,
            http_max_ms,
            http_slow,
            errs.runtime_panics_total,
            errs.sandbox_panics_total,
            errs.http_5xx_total,
            errs.db_errors_total,
            errs.wal_dropped_overflow_total,
            errs.execution_errors_total,
            errs.ws_disconnects_total,
        ));
    }

    /// 预序列化单个共享 `Arc<String>` JSON 快照供所有并发 WebSocket 标签页零锁复用（RCU 模式），并记录最近发布时间戳。
    pub fn publish_rcu_snapshot(&self) {
        let now_ms = Utc::now().timestamp_millis();
        self.last_rcu_publish_ms.store(now_ms, Ordering::Relaxed);
        let total_books = self.store.all_books().len();
        let snap = self.dashboard_snapshot();
        if let Ok(json_frame) = serde_json::to_string(&snap) {
            self.cluster
                .rcu_broadcaster
                .publish_frame(json_frame, total_books);
        }
    }

    /// 返回最近一次发布 RCU 快照帧的毫秒级时间戳，用于定时循环防抖与新连接新鲜度校验。
    pub fn last_rcu_publish_ms(&self) -> i64 {
        self.last_rcu_publish_ms.load(Ordering::Relaxed)
    }

    /// Spawns (or hot-restarts on shard resize) the `N` consistent-hash partitioned strategy shard worker tasks.
    pub fn spawn_partitioned_shard_workers(&self) {
        let mut guard = self.shard_worker_handles.lock();
        for old in guard.drain(..) {
            old.abort();
        }

        let mailboxes = self.cluster.mailboxes();
        for mailbox in mailboxes {
            let eng = self.clone();
            let jh = tokio::spawn(async move {
                loop {
                    let dirty_batch = mailbox.wait_for_dirty_batch(32).await;
                    if dirty_batch.is_empty() {
                        continue;
                    }
                    let t0 = std::time::Instant::now();
                    eng.evaluate_shard_dirty_batch(&dirty_batch).await;
                    let elapsed_us = t0.elapsed().as_micros() as u64;
                    mailbox.record_batch_evaluated(dirty_batch.len() as u64, elapsed_us);
                }
            });
            guard.push(jh.abort_handle());
        }
    }

    pub fn spawn_loop(&self, mut shutdown: watch::Receiver<bool>) -> JoinHandle<()> {
        self.sync_cluster_index();
        let sys_cfg = self.config_mgr.get();
        let wal_tel = self.audit_store.start_async_wal_pipeline(
            sys_cfg.cluster.wal_queue_capacity,
            sys_cfg.cluster.wal_batch_size,
            sys_cfg.cluster.wal_flush_interval_ms,
        );
        self.cluster.attach_wal_telemetry(wal_tel);
        self.publish_rcu_snapshot();
        self.spawn_partitioned_shard_workers();

        let engine = self.clone();
        tokio::spawn(async move {
            let mut rx = engine.store.subscribe();
            let ws_ms = engine.config_mgr.get().server.ws_push_interval_ms.max(500);
            let mut rcu_timer = tokio::time::interval(Duration::from_millis(ws_ms));
            let mut mtm_timer = tokio::time::interval(Duration::from_secs(1));
            let mut funding_timer = tokio::time::interval(Duration::from_secs(45));
            funding_timer.tick().await;

            info!(
                shards = engine.cluster.shard_count(),
                role = ?engine.cluster.active_role,
                "ArbitrageOS v2.0 4-Plane Partitioned Runtime (O(1) Router + Conflating Shards + Async WAL + RCU Broadcaster) started"
            );

            loop {
                tokio::select! {
                    _ = shutdown.changed() => {
                        let mut guard = engine.shard_worker_handles.lock();
                        for h in guard.drain(..) {
                            h.abort();
                        }
                        break;
                    }
                    evt_res = rx.recv() => {
                        match evt_res {
                            Ok(MarketEvent::OrderBookUpdated(key)) => {
                                engine.cluster.route_dirty_symbol(&key.symbol);
                            }
                            Ok(MarketEvent::FundingUpdated(_, symbol)) => {
                                engine.cluster.route_dirty_symbol(&symbol);
                            }
                            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                            Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                        }
                        // Drain any immediately buffered events in O(1) into ConflatingShardMailboxes
                        while let Ok(ev) = rx.try_recv() {
                            match ev {
                                MarketEvent::OrderBookUpdated(k) => engine.cluster.route_dirty_symbol(&k.symbol),
                                MarketEvent::FundingUpdated(_, s) => engine.cluster.route_dirty_symbol(&s),
                            }
                        }
                    }
                    _ = rcu_timer.tick() => {
                        const RCU_TIMER_COALESCE_WINDOW_MS: i64 = 900;
                        if engine.cluster.rcu_broadcaster.subscriber_count() > 0 {
                            let elapsed_ms = Utc::now()
                                .timestamp_millis()
                                .saturating_sub(engine.last_rcu_publish_ms());
                            if elapsed_ms >= RCU_TIMER_COALESCE_WINDOW_MS {
                                engine.publish_rcu_snapshot();
                            }
                        }
                    }
                    _ = mtm_timer.tick() => {
                        let auto_exit_ids = engine.position_mgr.mark_to_market(
                            &engine.store,
                            engine.config_mgr.get().strategies.funding.auto_exit_annualized_yield_pct,
                        );
                        for pos_id in auto_exit_ids {
                            let _ = engine
                                .close_hedged_position(
                                    pos_id,
                                    "Auto-lifecycle unwind: funding APR below threshold or Perp Liquidation Shield (<15% dist)",
                                )
                                .await;
                        }
                    }
                    _ = funding_timer.tick() => {
                        if engine.config_mgr.get().execution_mode == ExecutionMode::Paper
                            && engine.position_mgr.open_count() > 0
                        {
                            let _ = engine.settle_open_funding();
                        }
                    }
                }
            }
        })
    }

    /// Evaluates ONLY the dirty symbols assigned to a single consistent-hash shard inside fault-isolated sandboxes.
    pub async fn evaluate_shard_dirty_batch(&self, dirty_symbols: &[String]) {
        let now_ms = Utc::now().timestamp_millis();
        let active_rule_syms: Vec<String> = self
            .rule_engine
            .list_rules()
            .into_iter()
            .filter(|r| r.enabled)
            .map(|r| r.symbol)
            .collect();
        let discovered_cycles = discover_triangular_cycles(&active_rule_syms, &["USDT"]);

        let (opportunities, caught_panics) = self.strategy_engine.scan_dirty_batch_sandboxed(
            dirty_symbols,
            &self.cluster,
            &discovered_cycles,
            &self.store,
            Some(&self.portfolio),
            now_ms,
        );

        for (sandbox_id, panic_msg) in caught_panics {
            self.alert_mgr.emit(
                AlertSeverity::Critical,
                "strategy_sandbox_panic",
                format!("Strategy Sandbox Quarantined ({})", sandbox_id),
                format!(
                    "catch_unwind isolated fatal panic without crashing worker shard: {}",
                    panic_msg
                ),
            );
        }

        if !opportunities.is_empty() {
            self.process_detected_opportunities(opportunities, now_ms)
                .await;
        }
    }

    pub async fn evaluate_step(&self) {
        let now_ms = Utc::now().timestamp_millis();
        let sys_cfg = self.config_mgr.get();

        // 1. Mark-to-market open Spot-Perp positions & execute auto-exits (yield collapse OR <15% liquidation distance!)
        let auto_exit_ids = self.position_mgr.mark_to_market(
            &self.store,
            sys_cfg.strategies.funding.auto_exit_annualized_yield_pct,
        );
        for pos_id in auto_exit_ids {
            let _ = self
                .close_hedged_position(
                    pos_id,
                    "Auto-lifecycle unwind: funding APR below threshold or Perp Liquidation Shield (<15% dist)",
                )
                .await;
        }

        // 2. Scan active strategies + any extra enabled SymbolRoutingRule symbols (e.g. ARB/USDT)
        let mut opportunities = self.strategy_engine.scan_all_with_portfolio(
            &self.store,
            Some(&self.portfolio),
            now_ms,
        );

        if sys_cfg.strategies.spatial.enabled {
            let extra_rule_symbols: Vec<String> = self
                .rule_engine
                .list_rules()
                .into_iter()
                .filter(|r| {
                    r.enabled
                        && r.symbol.ends_with("/USDT")
                        && !sys_cfg.strategies.spatial.symbols.contains(&r.symbol)
                })
                .map(|r| r.symbol)
                .collect();

            if !extra_rule_symbols.is_empty() {
                let mut ext_spatial = sys_cfg.strategies.spatial.clone();
                ext_spatial.symbols = extra_rule_symbols;
                let extra_opps = SpatialArbitrageStrategy::evaluate_with_config(
                    &ext_spatial,
                    &self.store,
                    &sys_cfg.exchanges,
                    Some(&self.portfolio),
                    now_ms,
                );
                opportunities.extend(extra_opps);
                opportunities.sort_by_key(|a| std::cmp::Reverse(a.net_edge_bps));
            }
        }

        if !self.is_worker_lease_mode() && self.fleet.online_worker_count() == 0 {
            let mut quant_syms = sys_cfg.symbols.clone();
            for r in self.rule_engine.list_rules() {
                if r.enabled && r.symbol.ends_with("/USDT") && !quant_syms.contains(&r.symbol) {
                    quant_syms.push(r.symbol);
                }
            }
            if let Some((feature_snaps, quant_signals)) =
                self.quant_engine
                    .poll_cycle(&quant_syms, &self.store, &sys_cfg.exchanges, now_ms)
            {
                self.feature_collector
                    .ingest_snapshots(&feature_snaps, now_ms);
                opportunities.extend(quant_signals);
            }
        }

        if !opportunities.is_empty() {
            self.process_detected_opportunities(opportunities, now_ms)
                .await;
        }
    }

    async fn process_detected_opportunities(
        &self,
        mut opportunities: Vec<ArbitrageOpportunity>,
        now_ms: i64,
    ) {
        let sys_cfg = self.config_mgr.get();

        // Filter through granular SymbolRoutingRule Matrix (Spot/Perp account mapping, directional blocks, spread overrides)
        opportunities.retain(|opp| {
            self.rule_engine
                .rule_allows_opportunity(opp, &self.account_registry)
        });

        let active_instances = self.rule_engine.list_instances();
        if !active_instances.is_empty() {
            opportunities.retain(|opp| {
                active_instances
                    .iter()
                    .any(|inst| inst.matches_opportunity(opp, Some(&self.account_registry)))
            });
        }

        if opportunities.is_empty() {
            return;
        }

        let mut newly_logged: Vec<ArbitrageOpportunity> = Vec::new();
        {
            let mut guard = self.telemetry.write();
            for opp in opportunities.iter().take(3) {
                let recently_logged = guard.recent_opportunities.iter().take(6).any(|prev| {
                    prev.route_key == opp.route_key && (now_ms - prev.detected_at_ms) < 800
                });
                if !recently_logged {
                    guard.opportunities_detected += 1;
                    let algo_key = classify_opportunity_algorithm_key(opp);
                    guard
                        .algorithm_accumulators
                        .entry(algo_key)
                        .or_default()
                        .observe(opp);
                    if guard.recent_opportunities.len() >= 60 {
                        guard.recent_opportunities.pop_back();
                    }
                    guard.recent_opportunities.push_front(opp.clone());
                    newly_logged.push(opp.clone());
                }
            }
        }
        for opp in &newly_logged {
            self.quant_engine.record_accepted_quant_signal(opp);
            self.audit_store.persist_opportunity(opp);
            self.rule_engine.observe_opportunity_for_instances(
                opp,
                Some(&self.account_registry),
                None,
                false,
            );
        }

        if self.is_paused() {
            return;
        }

        for mut opp in opportunities.into_iter().take(3) {
            if opp.strategy == StrategyKind::FundingRate
                && self.position_mgr.funding_open_count()
                    >= sys_cfg.strategies.funding.max_open_positions
            {
                continue;
            }

            let primary_sym = opp
                .legs
                .first()
                .map(|l| l.symbol.clone())
                .unwrap_or_default();

            // Match 3D (Exchange/Account × Symbol × StrategyArchetype) StrategyInstances
            let matching_insts: Vec<&StrategyInstance> = active_instances
                .iter()
                .filter(|inst| inst.matches_opportunity(&opp, Some(&self.account_registry)))
                .collect();

            let mut matched_live_instance_id: Option<String> = None;
            if matching_insts.is_empty()
                && (!active_instances.is_empty() || self.is_worker_lease_mode())
            {
                continue;
            }
            if !matching_insts.is_empty() {
                let live_inst = matching_insts.iter().find(|i| {
                    !i.pause_new_orders
                        && matches!(
                            i.stage,
                            InstanceLifecycleStage::CanaryLive
                                | InstanceLifecycleStage::ProductionLive
                        )
                });
                if let Some(inst) = live_inst {
                    matched_live_instance_id = Some(inst.instance_id.clone());
                    let target_usd = if inst.stage == InstanceLifecycleStage::CanaryLive {
                        if inst.order_notional_usd > Decimal::ZERO {
                            inst.order_notional_usd.min(dec!(250))
                        } else {
                            dec!(250)
                        }
                    } else if inst.order_notional_usd > Decimal::ZERO {
                        inst.order_notional_usd
                    } else {
                        opp.notional_usd
                    };

                    if target_usd > Decimal::ZERO
                        && opp.notional_usd > Decimal::ZERO
                        && (target_usd - opp.notional_usd).abs() > dec!(0.01)
                    {
                        let scale = target_usd / opp.notional_usd;
                        opp.notional_usd = target_usd.round_dp(2);
                        opp.expected_profit_usd = (opp.expected_profit_usd * scale).round_dp(4);
                        for leg in &mut opp.legs {
                            leg.quantity = (leg.quantity * scale).round_dp(6);
                        }
                    }
                } else {
                    // Only ShadowPaper / Backtest instances matched: run live 50ms/150ms Alpha Decay probe without sending orders!
                    for s_inst in matching_insts
                        .iter()
                        .filter(|i| i.stage == InstanceLifecycleStage::ShadowPaper)
                    {
                        self.rule_engine.record_instance_pnl(
                            &s_inst.instance_id,
                            Decimal::ZERO,
                            true,
                        );
                    }
                    self.backtest_lab
                        .spawn_post_signal_decay_probe(opp, self.store.clone());
                    continue;
                }
            }

            // Apply Cross-Venue LCM Lot Quantizer & Spot Fee-in-Base Gross-Up for same-symbol 2-leg routes
            let mut pending_dust: Option<(ExchangeId, String, Decimal)> = None;
            if opp.legs.len() == 2 && opp.legs[0].symbol == opp.legs[1].symbol {
                let leg0 = opp.legs[0].clone();
                let leg1 = opp.legs[1].clone();
                if let (Some(spec0), Some(spec1)) = (
                    self.catalog
                        .get(leg0.exchange, &leg0.symbol, leg0.instrument),
                    self.catalog
                        .get(leg1.exchange, &leg1.symbol, leg1.instrument),
                ) {
                    let buy_fee_in_base = if leg0.instrument == InstrumentType::Spot {
                        self.account_registry
                            .primary_for_exchange(leg0.exchange)
                            .and_then(|acc| {
                                if acc.platform_token_fee_discount {
                                    None
                                } else {
                                    Some((acc.spot_taker_bps / dec!(10000)).max(Decimal::ZERO))
                                }
                            })
                    } else {
                        None
                    };

                    if let Some(plan) = quantize_dual_leg(
                        &spec0,
                        &spec1,
                        opp.notional_usd,
                        leg0.expected_price,
                        leg1.expected_price,
                        sys_cfg.strategies.spatial.slippage_buffer_bps,
                        buy_fee_in_base,
                    ) {
                        opp.legs[0].quantity = plan.buy_order_base_qty;
                        opp.legs[1].quantity = plan.sell_order_base_qty;
                        opp.notional_usd =
                            (plan.matched_net_base_qty * leg0.expected_price).round_dp(2);
                        if plan.expected_base_dust > Decimal::ZERO {
                            pending_dust = Some((
                                leg0.exchange,
                                spec0.base_asset.clone(),
                                plan.expected_base_dust,
                            ));
                        }
                    }
                }
            }

            // Serialize OMS validation + order dispatch across concurrent shards to prevent double-spending margin
            let _oms_lock = self.exec_gate.lock().await;
            // 在整组订单进入执行器前核验所有永续腿，避免一侧已成交才发现另一侧尚未就绪。
            if sys_cfg.execution_mode == ExecutionMode::Live && !self.fleet.permits_perp_entry(matched_live_instance_id.as_deref(), &opp) {
                continue;
            }
            if self
                .risk_engine
                .validate_opportunity(&opp, &self.store, &self.portfolio, now_ms)
                .is_ok()
            {
                if matches!(
                    opp.strategy,
                    StrategyKind::Spatial | StrategyKind::Dislocation
                ) {
                    self.backtest_lab
                        .spawn_post_signal_decay_probe(opp.clone(), self.store.clone());
                }

                let apr_opt = opp.annualized_yield_pct.unwrap_or(Decimal::ZERO);
                let f_hours = opp
                    .legs
                    .iter()
                    .filter(|l| l.instrument == InstrumentType::Perp)
                    .filter_map(|l| {
                        self.catalog
                            .get(l.exchange, &primary_sym, InstrumentType::Perp)
                            .map(|s| s.funding_interval_hours)
                    })
                    .min()
                    .unwrap_or(8);

                let mut report = self.coordinator.execute_opportunity(&opp).await;
                report.execution_instance_id = matched_live_instance_id.clone();
                if report.status == ExecutionStatus::Filled {
                    if let Some((d_ex, d_asset, d_qty)) = pending_dust {
                        self.oms.record_dust(d_ex, &d_asset, d_qty);
                    }
                    if report.strategy == StrategyKind::FundingRate {
                        self.position_mgr
                            .record_funding_entry_with_interval(&report, apr_opt, f_hours);
                    }
                }
                if let Some(inst_id) = matched_live_instance_id {
                    self.rule_engine
                        .record_instance_execution(&inst_id, &report, true);
                }
                self.record_execution(report);
                let _ = self.evaluate_all_strategies_loss_protection().await;
                break;
            }
        }
    }

    pub fn record_execution(&self, report: ExecutionReport) {
        self.audit_store.persist_execution(&report);
        self.oms.record_execution_attribution(&report);
        let _ = self.evaluate_protected_nav_drawdown_usd();
        let sys_cfg = self.config_mgr.get();

        let (tripped_dd, current_dd) = {
            let mut guard = self.telemetry.write();
            match report.status {
                ExecutionStatus::Filled => guard.trades_filled += 1,
                ExecutionStatus::RolledBack | ExecutionStatus::RollbackFailed => {
                    guard.trades_rolled_back += 1;
                }
                ExecutionStatus::RejectedByRisk => {}
            }

            if report.realized_pnl_usd > Decimal::ZERO {
                guard.winning_trades += 1;
                guard.gross_wins_usd += report.realized_pnl_usd;
            } else if report.realized_pnl_usd < Decimal::ZERO {
                guard.gross_losses_usd += report.realized_pnl_usd.abs();
            }

            if report.expected_profit_usd > Decimal::ZERO {
                guard.cumulative_expected_profit_usd += report.expected_profit_usd;
            }

            guard.cumulative_pnl_usd =
                (guard.cumulative_pnl_usd + report.realized_pnl_usd).round_dp(4);
            guard.cumulative_fees_usd =
                (guard.cumulative_fees_usd + report.total_fees_usd).round_dp(4);

            if guard.cumulative_pnl_usd > guard.peak_pnl_usd {
                guard.peak_pnl_usd = guard.cumulative_pnl_usd;
            }
            let drawdown = (guard.peak_pnl_usd - guard.cumulative_pnl_usd).max(Decimal::ZERO);
            if drawdown > guard.max_drawdown_usd {
                guard.max_drawdown_usd = drawdown;
            }

            guard.last_latency_us = report.total_latency_us;
            guard.total_latency_us += report.total_latency_us;

            let cum_pnl = guard.cumulative_pnl_usd;
            let ts = report.timestamp_ms;

            if guard.pnl_curve.len() >= 180 {
                guard.pnl_curve.pop_front();
            }
            guard.pnl_curve.push_back(PnlPoint {
                timestamp_ms: ts,
                cumulative_pnl_usd: cum_pnl,
                drawdown_usd: drawdown.round_dp(4),
            });

            if guard.recent_executions.len() >= 60 {
                guard.recent_executions.pop_back();
            }
            guard.recent_executions.push_front(report.clone());

            let effective_dd_limit = sys_cfg.risk.max_daily_drawdown_usd.min(
                self.risk_engine
                    .master_ceiling()
                    .ceiling_max_daily_drawdown_usd,
            );

            (drawdown >= effective_dd_limit, drawdown)
        };

        if matches!(
            report.status,
            ExecutionStatus::RolledBack | ExecutionStatus::RollbackFailed
        ) {
            self.observability.record_execution_error(
                &format!("{:?}", report.strategy),
                format!("单腿执行异常回滚: {}", report.notes),
            );
        }
        if matches!(
            report.status,
            ExecutionStatus::RolledBack | ExecutionStatus::RollbackFailed
        ) && sys_cfg.alerts.notify_on_rollback
        {
            self.alert_mgr.emit(
                AlertSeverity::Warning,
                "execution_rollback",
                format!("Emergency Single-Leg Unwind ({:?})", report.strategy),
                format!(
                    "{} | Net Scratch PnL: ${:.4}",
                    report.notes, report.realized_pnl_usd
                ),
            );
        }

        if tripped_dd && !self.risk_engine.is_circuit_breaker_active() {
            let msg = format!(
                "Session trading drawdown ${:.2} exceeded max_daily_drawdown_usd limit ${:.2}",
                current_dd, sys_cfg.risk.max_daily_drawdown_usd
            );
            self.risk_engine.trip_circuit_breaker(msg.clone());
            self.alert_mgr.emit(
                AlertSeverity::Critical,
                "daily_drawdown_stop",
                "Daily Max Drawdown Kill-Switch Triggered",
                msg,
            );
        } else if self.risk_engine.is_circuit_breaker_active()
            && sys_cfg.alerts.notify_on_circuit_breaker
            && matches!(
                report.status,
                ExecutionStatus::RolledBack | ExecutionStatus::RollbackFailed
            )
        {
            self.alert_mgr.emit(
                AlertSeverity::Critical,
                "circuit_breaker",
                "Risk Circuit Breaker Engaged",
                "Automated order dispatch halted due to consecutive leg failures",
            );
        }
    }

    /// 在极短临界区内拷贝控制面遥测指标与近期队列并立即释放 `telemetry` 读锁，防止后续跨模块快照产生重入死锁。
    fn read_telemetry_snapshot_slice(&self) -> TelemetrySnapshotSlice {
        let guard = self.telemetry.read();
        let total_execs = guard.trades_filled + guard.trades_rolled_back;
        let avg_latency_us = guard.total_latency_us.checked_div(total_execs).unwrap_or(0);
        let win_rate_pct = if total_execs > 0 {
            ((Decimal::from(guard.winning_trades) / Decimal::from(total_execs)) * dec!(100))
                .round_dp(1)
        } else {
            Decimal::ZERO
        };
        let profit_factor = if guard.gross_losses_usd > Decimal::ZERO {
            (guard.gross_wins_usd / guard.gross_losses_usd).round_dp(2)
        } else if guard.gross_wins_usd > Decimal::ZERO {
            dec!(99.99)
        } else {
            Decimal::ZERO
        };
        let edge_capture_ratio_pct = if guard.cumulative_expected_profit_usd > Decimal::ZERO {
            ((guard.cumulative_pnl_usd / guard.cumulative_expected_profit_usd) * dec!(100))
                .round_dp(1)
        } else {
            Decimal::ZERO
        };

        TelemetrySnapshotSlice {
            opportunities_detected: guard.opportunities_detected,
            trades_filled: guard.trades_filled,
            trades_rolled_back: guard.trades_rolled_back,
            cumulative_pnl_usd: guard.cumulative_pnl_usd,
            cumulative_fees_usd: guard.cumulative_fees_usd,
            peak_pnl_usd: guard.peak_pnl_usd,
            max_drawdown_usd: guard.max_drawdown_usd.round_dp(4),
            last_latency_us: guard.last_latency_us,
            avg_latency_us,
            win_rate_pct,
            profit_factor,
            edge_capture_ratio_pct,
            recent_opportunities: guard.recent_opportunities.iter().cloned().collect(),
            algorithm_stats: build_algorithm_leaderboard(&guard.algorithm_accumulators),
            recent_executions: guard.recent_executions.iter().cloned().collect(),
            pnl_curve: guard.pnl_curve.iter().cloned().collect(),
        }
    }

    /// 组装无锁嵌套的全量管理端与观测端实时状态快照。
    pub fn dashboard_snapshot(&self) -> DashboardStatePayload {
        let now_ms = Utc::now().timestamp_millis();
        let cfg = self.config_mgr.get();
        let enabled_exchanges = cfg.exchanges.enabled_exchanges();
        let _ = self.position_mgr.mark_to_market(
            &self.store,
            cfg.strategies.funding.auto_exit_annualized_yield_pct,
        );
        let tel = self.read_telemetry_snapshot_slice();
        let inventory_skew = InventoryRebalancer::analyze(
            &self.portfolio,
            &self.store,
            &enabled_exchanges,
            cfg.risk.max_inventory_skew_pct,
        );
        let active_rule_syms: Vec<String> = self
            .rule_engine
            .list_rules()
            .into_iter()
            .filter(|r| r.enabled)
            .map(|r| r.symbol)
            .collect();
        let discovered_triangles = discover_triangular_cycles(&active_rule_syms, &["USDT"]);
        let effective_paused = if self.fleet.online_worker_count() > 0 {
            self.fleet.is_cluster_paused()
        } else {
            self.is_paused()
        };

        let stats = EngineStatsSnapshot {
            execution_mode: cfg.execution_mode,
            feed_mode: cfg.feed_mode,
            config_version: self.config_mgr.version(),
            engine_paused: effective_paused,
            uptime_secs: ((now_ms - self.started_at_ms) / 1000).max(0),
            market_updates_total: self.store.total_updates() + self.fleet.total_worker_ticks(),
            opportunities_detected: tel.opportunities_detected,
            trades_filled: tel.trades_filled,
            trades_rolled_back: tel.trades_rolled_back,
            cumulative_pnl_usd: tel.cumulative_pnl_usd,
            cumulative_fees_usd: tel.cumulative_fees_usd,
            peak_pnl_usd: tel.peak_pnl_usd,
            max_drawdown_usd: tel.max_drawdown_usd,
            win_rate_pct: tel.win_rate_pct,
            profit_factor: tel.profit_factor,
            edge_capture_ratio_pct: tel.edge_capture_ratio_pct,
            open_positions_count: self.position_mgr.open_count(),
            unacknowledged_alerts_count: self.alert_mgr.unacknowledged_count(),
            last_latency_us: tel.last_latency_us,
            avg_latency_us: tel.avg_latency_us,
            enabled_strategies: self.strategy_engine.enabled_strategies(),
            enabled_exchanges: enabled_exchanges.clone(),
        };

        const WS_SNAPSHOT_BOOKS_CAP: usize = 32;
        const WS_SNAPSHOT_BOOK_DEPTH_CAP: usize = 5;
        const WS_SNAPSHOT_ALERTS_CAP: usize = 30;
        const WS_SNAPSHOT_OPPORTUNITIES_CAP: usize = 30;
        const WS_SNAPSHOT_EXECUTIONS_CAP: usize = 30;
        const WS_SNAPSHOT_PNL_CURVE_CAP: usize = 80;

        let books_cap = self
            .cluster
            .rcu_broadcaster
            .serialized_books_cap()
            .min(WS_SNAPSHOT_BOOKS_CAP);
        let mut capped_books = self.store.all_books();
        capped_books.truncate(books_cap);
        for book in &mut capped_books {
            book.bids.truncate(WS_SNAPSHOT_BOOK_DEPTH_CAP);
            book.asks.truncate(WS_SNAPSHOT_BOOK_DEPTH_CAP);
        }

        let mut capped_alerts = self.alert_mgr.recent_alerts();
        capped_alerts.truncate(WS_SNAPSHOT_ALERTS_CAP);
        let mut capped_opps = tel.recent_opportunities;
        capped_opps.truncate(WS_SNAPSHOT_OPPORTUNITIES_CAP);
        let mut capped_execs = tel.recent_executions;
        capped_execs.truncate(WS_SNAPSHOT_EXECUTIONS_CAP);
        let mut capped_pnl_curve = tel.pnl_curve;
        if capped_pnl_curve.len() > WS_SNAPSHOT_PNL_CURVE_CAP {
            let drain_count = capped_pnl_curve.len() - WS_SNAPSHOT_PNL_CURVE_CAP;
            capped_pnl_curve.drain(0..drain_count);
        }

        let fleet_snap = self.fleet.snapshot(self);
        let mut live_strategies =
            self.rule_engine
                .build_live_monitor_views(&self.account_registry, &fleet_snap, true);
        for lv in &mut live_strategies {
            if let Some(inst) = self.rule_engine.get_instance(&lv.instance_id) {
                let open_upnl = self.compute_instance_open_unrealized_pnl(&inst);
                lv.current_tracked_loss_usd = inst.current_tracked_loss_usd(open_upnl);
            }
        }

        DashboardStatePayload {
            stats,
            risk: self
                .risk_engine
                .status_snapshot_with_store(Some(&self.store)),
            venue_health: self.store.venue_health(&enabled_exchanges),
            inventory_skew,
            positions: self.position_mgr.all_positions(),
            alerts: capped_alerts,
            books: capped_books,
            funding: self.store.all_funding(),
            wallets: self.portfolio.snapshot_wallets(&self.store),
            recent_opportunities: capped_opps,
            algorithm_stats: tel.algorithm_stats,
            recent_executions: capped_execs,
            pnl_curve: capped_pnl_curve,
            accounts: self.account_registry.list(),
            rules: self.rule_engine.list_rules(),
            instances: self.rule_engine.list_instances(),
            live_strategies,
            exchange_ledger: self.exchange_ledger.snapshot(
                crate::execution::exchange_ledger::WS_LEDGER_ORDERS_CAP,
                crate::execution::exchange_ledger::WS_LEDGER_TRADES_CAP,
            ),
            subscriptions: self.sub_governor.compact_ws_snapshot(),
            waterfall: self.oms.waterfall_snapshot(),
            dust: self.oms.list_dust(&self.store),
            treasury: self.treasury.snapshot(&self.portfolio, &self.store),
            alpha_decay: self.backtest_lab.decay_summary(),
            discovered_triangles,
            cluster: self
                .fleet
                .aggregated_cluster_runtime(self.cluster.snapshot()),
            fleet: fleet_snap,
            quant_feature_store: self.feature_store_status(),
            pool_conflicts: self.fleet.strategy_pool_conflicts(self),
            account_pool_usage: self.fleet.account_pool_usage(self),
        }
    }

    /// 缓存执行节点遥测上报的嵌入式列式特征库与规则量化策略验真状态。
    pub fn update_remote_feature_store_status(&self, status: FeatureStoreStatusSnapshot) {
        *self.remote_feature_store.write() = Some(status);
    }

    /// 返回当前集群或单机模式下的列式 Parquet 特征库状态及三套量化策略实盘验真统计。
    pub fn feature_store_status(&self) -> FeatureStoreStatusSnapshot {
        if self.fleet.online_worker_count() > 0 {
            if let Some(remote) = self.remote_feature_store.read().clone() {
                return remote;
            }
        }
        let now_ms = Utc::now().timestamp_millis();
        let (tracked, paper_stats) = self
            .quant_engine
            .paper_verification_snapshot(&self.store, now_ms);
        self.feature_collector.status_snapshot(tracked, paper_stats)
    }

    /// 结合在线多节点集群延迟与 HTTP 时间端点响应头，自动检测单个交易所账户的服务器时区与推荐地区。
    pub async fn probe_account_region(
        &self,
        account_id: &str,
    ) -> anyhow::Result<crate::accounts::AccountDiagnosticsReport> {
        let fleet_hint = self
            .account_registry
            .get(account_id)
            .and_then(|acc| self.fleet.lowest_rtt_region_for_exchange(acc.exchange));
        self.account_registry
            .run_diagnostics_with_fleet(account_id, fleet_hint)
            .await
    }

    /// 并发探测当前已注册的全部交易所账户，自动刷新服务器所在时区、推荐部署地区与时钟同步状态并广播最新快照。
    pub async fn auto_detect_all_accounts(&self) {
        let account_ids: Vec<String> = self
            .account_registry
            .list()
            .into_iter()
            .map(|a| a.account_id)
            .collect();
        let tasks = account_ids
            .iter()
            .map(|id| self.probe_account_region(id.as_str()));
        let _ = futures_util::future::join_all(tasks).await;
        self.publish_rcu_snapshot();
    }

    /// 校时后并行同步余额和验证密钥访问，避免慢速鉴权推迟本轮持仓与风控同步。
    pub async fn sync_calibrated_accounts(&self) {
        self.auto_detect_all_accounts().await;
        let accounts = self.account_registry.list();
        let tasks = accounts.iter().map(|account| {
            self.account_registry
                .refresh_credential_access(&account.account_id)
        });
        tokio::join!(
            self.sync_live_exchange_balances(),
            futures_util::future::join_all(tasks)
        );
        self.publish_rcu_snapshot();
    }

    /// 同步所有已启用且配置了实盘/测试网密钥的交易所账户真实钱包余额；未配置有效账户的交易所余额在非演示模式下严格归零。
    pub async fn sync_live_exchange_balances(&self) {
        self.sync_live_exchange_balances_raw().await;
        let _ = self.evaluate_all_strategies_loss_protection().await;
    }

    async fn sync_live_exchange_balances_raw(&self) {
        let cfg = self.config_mgr.get();
        let accounts = self.account_registry.list();
        let client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_millis(4500))
            .build()
            .unwrap_or_default();

        for ex in ExchangeId::ALL {
            let live_accs: Vec<_> = accounts
                .iter()
                .filter(|a| {
                    a.exchange == ex
                        && a.enabled
                        && a.environment != crate::accounts::AccountEnvironment::LocalPaper
                        && a.has_api_credentials()
                })
                .collect();

            if live_accs.is_empty() {
                if !cfg.seed_demo_data {
                    self.portfolio
                        .replace_exchange_spot_balances(ex, std::collections::HashMap::new());
                }
                continue;
            }

            let mut merged = std::collections::HashMap::new();
            let mut any_succeeded = false;
            for acc in live_accs {
                if let Some(acc_bal) = self.query_single_account_balances(&client, acc).await {
                    any_succeeded = true;
                    for (asset, qty) in acc_bal {
                        *merged.entry(asset).or_insert(Decimal::ZERO) += qty;
                    }
                }
            }
            if any_succeeded {
                self.portfolio.replace_exchange_spot_balances(ex, merged);
            }
        }
        self.sync_live_exchange_ledger_with_client(&client).await;
        self.treasury
            .hlp_vault
            .refresh_remote_telemetry(&self.account_registry)
            .await;
        self.publish_rcu_snapshot();
    }

    /// 立即同步所有已启用实盘/测试网账户的真实委托订单、成交明细与合约仓位，并广播最新快照。
    pub async fn sync_live_exchange_ledger(&self) {
        let client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_millis(6000))
            .build()
            .unwrap_or_default();
        self.sync_live_exchange_ledger_with_client(&client).await;
        self.publish_rcu_snapshot();
    }

    /// 使用共享 HTTP 客户端并发拉取所有有效实盘/测试网账户的真实委托订单、成交明细与合约仓位，并同步更新风控持仓敞口。
    async fn sync_live_exchange_ledger_with_client(&self, client: &reqwest::Client) {
        let accounts = self.account_registry.list();
        let live_accs: Vec<crate::accounts::ExchangeAccount> = accounts
            .into_iter()
            .filter(|a| {
                a.enabled
                    && a.environment != crate::accounts::AccountEnvironment::LocalPaper
                    && a.has_api_credentials()
            })
            .collect();

        let active_ids: std::collections::HashSet<String> =
            live_accs.iter().map(|a| a.account_id.clone()).collect();
        self.exchange_ledger.retain_active_accounts(&active_ids);

        let settlement = self.exchange_ledger.settlement_scope(&live_accs);
        let exec_hint_syms = self.collect_recent_execution_symbols();
        let wallet_views = self.portfolio.snapshot_wallets(&self.store);

        for acc in &live_accs {
            let Ok((key, sec, pass)) = self.account_registry.decrypt_credentials(&acc.account_id)
            else {
                continue;
            };
            let mut hints = self.exchange_ledger.known_symbols_for_account(&acc.account_id);
            for sym in &exec_hint_syms {
                if !hints.contains(sym) {
                    hints.push(sym.clone());
                }
            }
            let spot_assets: Vec<String> = wallet_views
                .iter()
                .find(|w| w.exchange == acc.exchange)
                .map(|w| w.spot_balances.keys().cloned().collect())
                .unwrap_or_default();
            let query = crate::execution::exchange_ledger::ExchangeLedgerQuery {
                account_id: &acc.account_id,
                wallet: crate::execution::live::WalletBalanceQuery {
                    exchange: acc.exchange,
                    is_testnet: acc.environment
                        == crate::accounts::AccountEnvironment::ExchangeTestnet,
                    api_key: &key,
                    api_secret: &sec,
                    passphrase: &pass,
                    clock_offset_ms: acc.clock_offset_ms,
                },
                hint_symbols: &hints,
                spot_assets: &spot_assets,
            };
            self.exchange_ledger
                .sync_account(client, &query, &settlement)
                .await;
        }
        self.exchange_ledger.publish_settlement(settlement);

        let seed_demo = self.config_mgr.get().seed_demo_data;
        for ex in ExchangeId::ALL {
            let has_live_on_ex = live_accs.iter().any(|a| a.exchange == ex);
            if has_live_on_ex {
                let perp_map = self.exchange_ledger.signed_perp_positions_by_exchange(ex);
                self.portfolio.replace_exchange_perp_positions(ex, perp_map);
            } else if !seed_demo {
                self.portfolio
                    .replace_exchange_perp_positions(ex, std::collections::HashMap::new());
            }
        }
        self.position_mgr
            .reconcile_with_live_portfolio(&self.portfolio);
        if self.config_mgr.get().execution_mode == ExecutionMode::Live {
            let reports = self.telemetry.read().recent_executions.clone();
            let ledger = self.exchange_ledger.position_evidence();
            self.position_mgr.reconcile_spatial(&ledger, &reports, |id| {
                self.rule_engine
                    .get_instance(id)
                    .map(|inst| inst.archetype.as_key())
            });
        }
    }

    fn collect_recent_execution_symbols(&self) -> Vec<String> {
        let guard = self.telemetry.read();
        let mut out = Vec::new();
        for ex in guard.recent_executions.iter().take(20) {
            for leg in &ex.leg_results {
                if !out.contains(&leg.symbol) {
                    out.push(leg.symbol.clone());
                }
            }
        }
        out
    }

    /// 解密单个账户凭证并拉取该账户在对应交易所的真实资产余额。
    async fn query_single_account_balances(
        &self,
        client: &reqwest::Client,
        acc: &crate::accounts::ExchangeAccount,
    ) -> Option<std::collections::HashMap<String, Decimal>> {
        let (key, sec, pass) = self
            .account_registry
            .decrypt_credentials(&acc.account_id)
            .ok()?;
        let query = crate::execution::live::WalletBalanceQuery {
            exchange: acc.exchange,
            is_testnet: acc.environment == crate::accounts::AccountEnvironment::ExchangeTestnet,
            api_key: &key,
            api_secret: &sec,
            passphrase: &pass,
            clock_offset_ms: acc.clock_offset_ms,
        };
        match crate::execution::live::fetch_exchange_wallet_balances(client, &query).await {
            Ok(bal) => Some(bal),
            Err(err) => {
                tracing::warn!(
                    account_id = %acc.account_id,
                    exchange = %acc.exchange,
                    error = %err,
                    "真实交易所钱包余额同步失败"
                );
                None
            }
        }
    }

    /// 清理持久化数据库与内存中的所有本地模拟盘演示账户、演示规则、演示策略及历史模拟成交/告警记录，仅保留已配置密钥的实盘/测试网账户与登录用户。
    pub fn purge_demo_and_simulated_data(&self) -> anyhow::Result<(usize, usize, usize)> {
        let mut removed_accounts = 0usize;
        for acc in self.account_registry.list() {
            let is_demo = acc.environment == crate::accounts::AccountEnvironment::LocalPaper
                || !acc.has_api_credentials();
            if is_demo && self.account_registry.delete(&acc.account_id) {
                removed_accounts += 1;
            }
        }
        let valid_ids: std::collections::HashSet<String> = self
            .account_registry
            .list()
            .into_iter()
            .map(|a| a.account_id)
            .collect();
        let (removed_rules, removed_instances) =
            self.prune_orphaned_rules_and_instances(&valid_ids);

        self.db.clear_runtime_history()?;
        self.position_mgr.clear_all();
        self.exchange_ledger.clear_all();
        for ex in ExchangeId::ALL {
            self.portfolio
                .replace_exchange_spot_balances(ex, std::collections::HashMap::new());
            self.portfolio
                .replace_exchange_perp_positions(ex, std::collections::HashMap::new());
        }
        if let Some(rt_path) = self.config_mgr.runtime_file_path() {
            let _ = std::fs::remove_file(rt_path);
        }
        let _ = self.reconcile_subscriptions();
        Ok((removed_accounts, removed_rules, removed_instances))
    }

    /// 移除引用了已清理演示账户的内置演示策略与空路由规则，保留绑定到有效实盘账户的规则与策略。
    fn prune_orphaned_rules_and_instances(
        &self,
        valid_ids: &std::collections::HashSet<String>,
    ) -> (usize, usize) {
        const DEMO_INSTANCE_IDS: [&str; 5] = [
            "inst-majors-bbo",
            "inst-alt-maker-taker",
            "inst-uta-funding-carry",
            "inst-bn-graph-tri",
            "inst-astralx-wick-sniper",
        ];
        let mut removed_instances = 0usize;
        for mut inst in self.rule_engine.list_instances() {
            inst.account_ids.retain(|id| valid_ids.contains(id));
            inst.target_account_ids.retain(|id| valid_ids.contains(id));
            if inst
                .primary_account_id
                .as_ref()
                .is_some_and(|id| !valid_ids.contains(id))
            {
                inst.primary_account_id = None;
            }
            let is_seeded_demo = DEMO_INSTANCE_IDS.contains(&inst.instance_id.as_str());
            let has_any_valid = !inst.account_ids.is_empty()
                || inst.primary_account_id.is_some()
                || !inst.target_account_ids.is_empty();
            if is_seeded_demo || !has_any_valid {
                if self.rule_engine.delete_instance(&inst.instance_id) {
                    removed_instances += 1;
                }
            } else {
                self.rule_engine.upsert_instance(inst);
            }
        }

        let mut removed_rules = 0usize;
        for mut rule in self.rule_engine.list_rules() {
            rule.spot_account_ids.retain(|id| valid_ids.contains(id));
            rule.perp_account_ids.retain(|id| valid_ids.contains(id));
            if rule.spot_account_ids.is_empty() && rule.perp_account_ids.is_empty() {
                if self.rule_engine.delete_rule(&rule.symbol) {
                    removed_rules += 1;
                }
            } else {
                self.rule_engine.upsert_rule(rule);
            }
        }
        (removed_rules, removed_instances)
    }

    /// 汇总行情网关、执行节点集群、持久化存储、主机/链路系统性能与全类别系统错误的实时自检诊断报告。
    pub fn collect_runtime_diagnostics(&self) -> RuntimeDiagnosticsReport {
        let now_ms = Utc::now().timestamp_millis();
        let uptime_secs = ((now_ms - self.started_at_ms) / 1000).max(0);
        let cfg = self.config_mgr.get();
        let enabled_ex = cfg.exchanges.enabled_exchanges();
        let venue_health = self.store.venue_health(&enabled_ex);
        let db_status = self.db.status_snapshot(&cfg.database);
        let online_workers = self.fleet.online_worker_count();
        let enabled_strategies = self
            .rule_engine
            .list_instances()
            .iter()
            .filter(|i| i.enabled)
            .count();

        let host_perf = self.observability.sample_host_performance();
        let (pipe_perf, err_summary) =
            self.build_pipeline_perf_and_errors(&cfg, &db_status, &venue_health);

        let mut issues = Vec::new();
        if uptime_secs >= MIN_UPTIME_FOR_FEED_CHECK_SECS {
            self.inspect_venue_feed_issues(&venue_health, &mut issues);
        }
        self.inspect_cluster_and_storage_issues(
            uptime_secs,
            online_workers,
            enabled_strategies,
            &db_status,
            &mut issues,
        );
        self.inspect_performance_issues(&host_perf, &pipe_perf, &mut issues);
        self.inspect_system_error_issues(&err_summary, &mut issues);

        let has_critical = issues.iter().any(|i| i.severity == "critical");
        let overall_status = if has_critical {
            "critical"
        } else if !issues.is_empty() {
            "degraded"
        } else {
            "healthy"
        };

        RuntimeDiagnosticsReport {
            overall_status: overall_status.to_string(),
            timestamp_ms: now_ms,
            uptime_secs,
            feed_mode: format!("{:?}", cfg.feed_mode).to_lowercase(),
            execution_mode: format!("{:?}", cfg.execution_mode).to_lowercase(),
            online_workers,
            enabled_strategies,
            live_books_total: self.store.all_books().len(),
            live_funding_total: self.store.all_funding().len(),
            db_driver: db_status.active_driver.as_str().to_string(),
            db_connected: db_status.connected,
            db_using_fallback: db_status.using_sqlite_fallback,
            db_ping_ms: db_status.ping_ms,
            host_performance: host_perf,
            pipeline_performance: pipe_perf,
            error_summary: err_summary,
            venue_health,
            issues,
        }
    }

    /// 组装热路径分片、异步 WAL、数据库 RTT、交易所网络 RTT 与系统错误汇总快照。
    fn build_pipeline_perf_and_errors(
        &self,
        cfg: &SystemConfig,
        db_status: &crate::persistence::DatabaseStatusSnapshot,
        venue_health: &[VenueHealthSnapshot],
    ) -> (
        crate::observability::PipelinePerformanceSnapshot,
        crate::observability::SystemErrorSummary,
    ) {
        let cluster_snap = self
            .fleet
            .aggregated_cluster_runtime(self.cluster.snapshot());
        let fleet_snap = self.fleet.snapshot(self);
        let live_ex: std::collections::HashSet<ExchangeId> = venue_health
            .iter()
            .filter(|v| v.status == "LIVE_WS")
            .map(|v| v.exchange)
            .collect();
        let max_ex_rtt = fleet_snap
            .nodes
            .iter()
            .filter(|n| n.status == crate::types::WorkerNodeStatus::Online)
            .flat_map(|n| n.venue_latencies.iter())
            .filter(|p| live_ex.contains(&p.exchange))
            .map(|p| p.rtt_ms)
            .max()
            .unwrap_or(0);
        let (http_reqs, http_avg_ms, http_max_ms, http_slow) =
            self.observability.http_latency_stats();

        let pipe = crate::observability::PipelinePerformanceSnapshot {
            strategy_p99_eval_us: cluster_snap
                .sandboxes
                .iter()
                .map(|s| s.p99_eval_us)
                .max()
                .unwrap_or(0),
            strategy_max_eval_us: cluster_snap
                .sandboxes
                .iter()
                .map(|s| s.max_eval_us)
                .max()
                .unwrap_or(0),
            strategy_sla_budget_us: cfg.cluster.strategy_sla_budget_us,
            strategy_sla_breaches_total: cluster_snap
                .sandboxes
                .iter()
                .map(|s| s.sla_breaches_total)
                .sum(),
            shard_pending_symbols: cluster_snap
                .shards
                .iter()
                .map(|s| s.pending_dirty_symbols)
                .sum(),
            shard_conflated_ticks_total: cluster_snap
                .shards
                .iter()
                .map(|s| s.conflated_ticks_total)
                .sum(),
            wal_pending_depth: cluster_snap.wal_writer.pending_queue_depth,
            wal_queue_capacity: cluster_snap.wal_writer.queue_capacity,
            wal_last_flush_us: cluster_snap.wal_writer.last_batch_flush_us,
            db_ping_ms: db_status.ping_ms,
            max_exchange_rtt_ms: max_ex_rtt,
            http_requests_total: http_reqs,
            http_avg_latency_ms: http_avg_ms,
            http_max_latency_ms: http_max_ms,
            http_slow_requests_total: http_slow,
        };

        let sandbox_panics: u64 = cluster_snap
            .sandboxes
            .iter()
            .map(|s| s.panics_caught_total)
            .sum();
        let quarantined = cluster_snap
            .sandboxes
            .iter()
            .filter(|s| s.status == crate::types::SandboxStatus::QuarantinedPanic)
            .count();
        let ws_disc: u64 = venue_health.iter().map(|v| v.disconnect_count).sum();
        let rollbacks = self.telemetry.read().trades_rolled_back;
        let errs = self.observability.error_summary(
            sandbox_panics,
            quarantined,
            cluster_snap.wal_writer.dropped_overflow_total,
            rollbacks,
            ws_disc,
        );
        (pipe, errs)
    }

    /// 检查各已启用交易所的行情连接状态、鉴权错误及主体盘口大面积过期问题。
    fn inspect_venue_feed_issues(
        &self,
        venue_health: &[VenueHealthSnapshot],
        issues: &mut Vec<DiagnosticIssue>,
    ) {
        let has_astralx_creds = self.account_registry.list().iter().any(|a| {
            a.exchange == ExchangeId::Astralx
                && a.enabled
                && a.environment != crate::accounts::AccountEnvironment::LocalPaper
                && a.has_api_credentials()
        });
        let is_control_plane =
            self.config_mgr.get().cluster.node_role == crate::types::NodeRole::ControlPlane;
        for vh in venue_health.iter().filter(|v| v.enabled) {
            let ex_name = vh.exchange.to_string();
            if vh.exchange == ExchangeId::Astralx && !has_astralx_creds {
                continue;
            }
            if is_control_plane
                && matches!(vh.exchange, ExchangeId::Astralx | ExchangeId::Hyperliquid)
                && self.fleet.has_online_worker_for_exchange(vh.exchange)
            {
                continue;
            }
            if vh.status == "AUTH_REQUIRED" {
                issues.push(DiagnosticIssue {
                    code: format!("feed_auth_{}", vh.exchange.as_str()),
                    severity: "warning".to_string(),
                    component: format!("market_feed:{}", vh.exchange.as_str()),
                    summary: format!("{} 行情网关要求 API Key 鉴权 (HTTP 401/403)", ex_name),
                    recommendation: format!(
                        "若需参与 {} 套利，请在管理后台配置该所 API Key；未配置前系统已自动跳过该所盘口",
                        ex_name
                    ),
                });
            } else if vh.live_pairs_count == 0 {
                let err_tail = vh.last_error.as_deref().unwrap_or("无实时盘口推送");
                issues.push(DiagnosticIssue {
                    code: format!("feed_down_{}", vh.exchange.as_str()),
                    severity: "warning".to_string(),
                    component: format!("market_feed:{}", vh.exchange.as_str()),
                    summary: format!("{} 实时行情流未就绪 ({})", ex_name, err_tail),
                    recommendation: format!(
                        "检查新加坡节点到 {} WebSocket 网关连通性或防火墙策略",
                        ex_name
                    ),
                });
            } else if vh.status == "STALE_FEED"
                || (vh.stale_pairs_count > 0 && vh.stale_pairs_count * 2 >= vh.live_pairs_count)
            {
                issues.push(DiagnosticIssue {
                    code: format!("feed_stale_{}", vh.exchange.as_str()),
                    severity: "warning".to_string(),
                    component: format!("market_feed:{}", vh.exchange.as_str()),
                    summary: format!(
                        "{} 存在 {}/{} 个盘口超过 12 秒未刷新（策略层已自动屏蔽过期盘口防假信号）",
                        ex_name, vh.stale_pairs_count, vh.live_pairs_count
                    ),
                    recommendation:
                        "检查该交易所 WebSocket 推流是否卡顿或对应交叉币对流动性是否枯竭"
                            .to_string(),
                });
            }
        }
    }

    /// 检查工作节点在线状态、数据库连接降级与风控熔断异常。
    fn inspect_cluster_and_storage_issues(
        &self,
        uptime_secs: i64,
        online_workers: usize,
        enabled_strategies: usize,
        db_status: &crate::persistence::DatabaseStatusSnapshot,
        issues: &mut Vec<DiagnosticIssue>,
    ) {
        if uptime_secs >= MIN_UPTIME_FOR_FEED_CHECK_SECS
            && enabled_strategies > 0
            && online_workers == 0
            && self.config_mgr.get().cluster.node_role == crate::types::NodeRole::ControlPlane
        {
            issues.push(DiagnosticIssue {
                code: "fleet_no_online_workers".to_string(),
                severity: "critical".to_string(),
                component: "worker_fleet".to_string(),
                summary: format!(
                    "当前已启用 {} 个策略，但在线 arb-worker 执行节点数为 0",
                    enabled_strategies
                ),
                recommendation:
                    "检查 arb-worker systemd 服务状态与 ARB_CLUSTER_SECRET 集群令牌一致性"
                        .to_string(),
            });
        }
        if db_status.using_sqlite_fallback {
            issues.push(DiagnosticIssue {
                code: "db_sqlite_fallback".to_string(),
                severity: "critical".to_string(),
                component: "database".to_string(),
                summary: format!("云数据库连接异常，当前已降级至本地 SQLite ({})", db_status.status_note),
                recommendation: "检查 ARB_DATABASE_URL / Aiven PostgreSQL 网络白名单与 TLS 证书状态".to_string(),
            });
        }
        let rk = self
            .risk_engine
            .status_snapshot_with_store(Some(&self.store));
        if rk.circuit_breaker_active {
            issues.push(DiagnosticIssue {
                code: "risk_circuit_breaker".to_string(),
                severity: "critical".to_string(),
                component: "risk_engine".to_string(),
                summary: format!(
                    "全局风控紧急熔断已激活 ({})",
                    rk.circuit_breaker_reason
                        .unwrap_or_else(|| "人工或自动触发".to_string())
                ),
                recommendation: "排查单腿失败或回撤原因后，在管理后台手动解除熔断".to_string(),
            });
        }
        if !rk.stablecoin_peg_healthy {
            issues.push(DiagnosticIssue {
                code: "risk_stablecoin_depeg".to_string(),
                severity: "critical".to_string(),
                component: "risk_engine".to_string(),
                summary: format!(
                    "检测到稳定币汇率偏离告警 (USDC={}, FDUSD={})",
                    rk.usdc_usdt_peg, rk.fdusd_usdt_peg
                ),
                recommendation: "核实稳定币市场脱锚风险，保护盾已自动拦截新开仓".to_string(),
            });
        }
        self.inspect_worker_capability_skew(issues);
        self.inspect_live_delta_and_orphan_orders(issues);
    }

    /// 巡检实盘同步账本中的跨所净敞口单边偏离（`>= $10`）与长时间未成交滞留挂单（`> 60s`）。
    fn inspect_live_delta_and_orphan_orders(&self, issues: &mut Vec<DiagnosticIssue>) {
        if self.config_mgr.get().execution_mode != ExecutionMode::Live {
            return;
        }
        let snap = self.exchange_ledger.snapshot(50, 20);
        let now_ms = Utc::now().timestamp_millis();
        let mut sym_net_usd: std::collections::BTreeMap<String, Decimal> =
            std::collections::BTreeMap::new();
        for pos in &snap.positions {
            let sign = if pos.direction.eq_ignore_ascii_case("SHORT") {
                dec!(-1)
            } else {
                Decimal::ONE
            };
            *sym_net_usd.entry(pos.symbol.clone()).or_default() += pos.notional_usd * sign;
        }
        let unhedged: Vec<String> = sym_net_usd
            .into_iter()
            .filter(|(_, net_usd)| net_usd.abs() >= dec!(10))
            .map(|(sym, net_usd)| format!("{} ({:+.1}U)", sym, net_usd))
            .collect();
        if !unhedged.is_empty() {
            issues.push(DiagnosticIssue {
                code: "execution_unhedged_perp_delta".to_string(),
                severity: "warning".to_string(),
                component: "execution:delta_reconciler".to_string(),
                summary: format!(
                    "检测到 {} 个币对跨所合约净头寸未完全对冲：{}",
                    unhedged.len(),
                    unhedged.join(", ")
                ),
                recommendation:
                    "前往「策略详情 -> 当前仓位」或「交易所订单与仓位」平掉单边多余差额敞口"
                        .to_string(),
            });
        }
        let stale_open_cnt = snap
            .orders
            .iter()
            .filter(|o| {
                matches!(
                    o.status.to_ascii_uppercase().as_str(),
                    "NEW" | "OPEN" | "PARTIALLY_FILLED"
                ) && now_ms.saturating_sub(o.created_at_ms) > 60_000
            })
            .count();
        if stale_open_cnt > 0 {
            issues.push(DiagnosticIssue {
                code: "execution_orphan_open_orders".to_string(),
                severity: "warning".to_string(),
                component: "execution:order_hygiene".to_string(),
                summary: format!(
                    "检测到 {} 笔驻留超过 60 秒的未成交活跃限价挂单占用保证金",
                    stale_open_cnt
                ),
                recommendation: "检查并撤销交易所上残留的历史 Post-Only / 限价未成交挂单"
                    .to_string(),
            });
        }
    }

    /// 检查在线执行节点所支持的交易所集合是否落后于当前已启用策略所配置的交易所列表，防止版本不一致时被静默裁剪。
    fn inspect_worker_capability_skew(&self, issues: &mut Vec<DiagnosticIssue>) {
        let active_exchanges: std::collections::BTreeSet<ExchangeId> = self
            .rule_engine
            .list_instances()
            .into_iter()
            .filter(|inst| inst.enabled)
            .flat_map(|inst| {
                inst.allowed_exchanges(Some(&self.account_registry))
                    .into_iter()
                    .chain(inst.target_exchanges(Some(&self.account_registry)))
            })
            .collect();
        if active_exchanges.is_empty() {
            return;
        }
        let fleet_snap = self.fleet.snapshot(self);
        for node in fleet_snap
            .nodes
            .iter()
            .filter(|n| n.status == crate::types::WorkerNodeStatus::Online)
        {
            for ex in [
                ExchangeId::Astralx,
                ExchangeId::Hotcoin,
                ExchangeId::Hyperliquid,
            ] {
                if active_exchanges.contains(&ex)
                    && !node.venue_latencies.iter().any(|p| p.exchange == ex)
                {
                    issues.push(DiagnosticIssue {
                        code: format!("worker_missing_exchange_{}_{}", node.node_id, ex.as_str()),
                        severity: "warning".to_string(),
                        component: format!("worker:{}", node.node_id),
                        summary: format!(
                            "执行节点 {} 尚未上报 {} 交易所能力，租约下发时该交易所已被兼容层裁剪",
                            node.node_id,
                            ex.display_name()
                        ),
                        recommendation: format!(
                            "升级并重启 {} 节点的 arb-worker 二进制以启用 {} 实时行情与套利评估",
                            node.node_id,
                            ex.display_name()
                        ),
                    });
                }
            }
        }
    }

    /// 检查主机 CPU/内存/Swap/句柄压力及热路径分片、WAL 队列、数据库与交易所网络延迟退化问题。
    fn inspect_performance_issues(
        &self,
        host: &crate::observability::HostPerformanceSnapshot,
        pipe: &crate::observability::PipelinePerformanceSnapshot,
        issues: &mut Vec<DiagnosticIssue>,
    ) {
        use crate::observability::{
            HIGH_CPU_LOAD_PER_CORE_PCT, HIGH_EXCHANGE_RTT_THRESHOLD_MS, HIGH_MEMORY_USED_PCT,
            HIGH_OPEN_FDS_THRESHOLD, HIGH_SWAP_USED_PCT, LOW_MEMORY_AVAILABLE_MB,
            SLOW_DB_PING_THRESHOLD_MS, WAL_QUEUE_PRESSURE_PCT,
        };
        if host.cpu_load_per_core_pct >= HIGH_CPU_LOAD_PER_CORE_PCT {
            issues.push(DiagnosticIssue {
                code: "perf_high_cpu_load".to_string(),
                severity: "warning".to_string(),
                component: "system_perf:cpu".to_string(),
                summary: format!(
                    "主机 CPU 单核负载率偏高 ({:.1}%, 1m load={:.2})",
                    host.cpu_load_per_core_pct, host.cpu_load_1m
                ),
                recommendation: "检查突发流量或考虑将 t4g.micro 升级至 t4g.small 以留足计算余量"
                    .to_string(),
            });
        }
        if host.host_mem_total_mb > 0
            && (host.host_mem_used_pct >= HIGH_MEMORY_USED_PCT
                || host.host_mem_available_mb <= LOW_MEMORY_AVAILABLE_MB)
        {
            issues.push(DiagnosticIssue {
                code: "perf_high_memory_pressure".to_string(),
                severity: "critical".to_string(),
                component: "system_perf:memory".to_string(),
                summary: format!(
                    "主机可用物理内存紧张 (已用 {:.1}%, 剩余 {}MB, 进程 RSS={}MB)",
                    host.host_mem_used_pct, host.host_mem_available_mb, host.process_rss_mb
                ),
                recommendation: "排查内存增长或扩容实例内存，防止触发 Linux OOM Killer".to_string(),
            });
        }
        if host.host_swap_total_mb > 0 && host.host_swap_used_pct >= HIGH_SWAP_USED_PCT {
            issues.push(DiagnosticIssue {
                code: "perf_high_swap_usage".to_string(),
                severity: "warning".to_string(),
                component: "system_perf:swap".to_string(),
                summary: format!(
                    "主机 Swap 交换分区占用偏高 ({}MB / {:.1}%)",
                    host.host_swap_used_mb, host.host_swap_used_pct
                ),
                recommendation: "高频套利对页交换延迟敏感，建议释放内存或升级实例内存规格"
                    .to_string(),
            });
        }
        if host.open_fds_count >= HIGH_OPEN_FDS_THRESHOLD {
            issues.push(DiagnosticIssue {
                code: "perf_fd_exhaustion_risk".to_string(),
                severity: "warning".to_string(),
                component: "system_perf:fds".to_string(),
                summary: format!("进程打开的文件句柄数较高 ({})", host.open_fds_count),
                recommendation: "检查连接泄漏或调高 systemd LimitNOFILE 上限".to_string(),
            });
        }
        self.inspect_pipeline_latency_issues(
            pipe,
            WAL_QUEUE_PRESSURE_PCT,
            SLOW_DB_PING_THRESHOLD_MS,
            HIGH_EXCHANGE_RTT_THRESHOLD_MS,
            issues,
        );
    }

    fn inspect_pipeline_latency_issues(
        &self,
        pipe: &crate::observability::PipelinePerformanceSnapshot,
        wal_pct_limit: f64,
        db_ms_limit: u64,
        rtt_ms_limit: u64,
        issues: &mut Vec<DiagnosticIssue>,
    ) {
        let active_sla_degraded = self
            .fleet
            .aggregated_cluster_runtime(self.cluster.snapshot())
            .sandboxes
            .iter()
            .any(|s| {
                matches!(
                    s.status,
                    crate::types::SandboxStatus::ThrottledSla
                        | crate::types::SandboxStatus::QuarantinedLatencySla
                )
            });
        if active_sla_degraded || pipe.strategy_p99_eval_us > pipe.strategy_sla_budget_us {
            issues.push(DiagnosticIssue {
                code: "perf_strategy_sla_breach".to_string(),
                severity: "warning".to_string(),
                component: "pipeline_perf:strategy".to_string(),
                summary: format!(
                    "策略评估实时延迟超出 SLA 预算 (当前 P99 {}µs > 预算 {}µs，累计超时 {} 次 / 历史峰值 {}µs)",
                    pipe.strategy_p99_eval_us,
                    pipe.strategy_sla_budget_us,
                    pipe.strategy_sla_breaches_total,
                    pipe.strategy_max_eval_us,
                ),
                recommendation: "增加 worker_shards 分片并发度或收窄单策略订阅币对数量".to_string(),
            });
        }
        let wal_pct = if pipe.wal_queue_capacity > 0 {
            (pipe.wal_pending_depth as f64 / pipe.wal_queue_capacity as f64) * 100.0
        } else {
            0.0
        };
        if wal_pct >= wal_pct_limit {
            issues.push(DiagnosticIssue {
                code: "perf_wal_backpressure".to_string(),
                severity: "warning".to_string(),
                component: "pipeline_perf:wal".to_string(),
                summary: format!(
                    "异步数据库 WAL 队列积压达 {:.1}% ({}/{})",
                    wal_pct, pipe.wal_pending_depth, pipe.wal_queue_capacity
                ),
                recommendation: "检查云数据库写入吞吐与跨区网络延迟".to_string(),
            });
        }
        if pipe.db_ping_ms >= db_ms_limit {
            issues.push(DiagnosticIssue {
                code: "perf_slow_database_rtt".to_string(),
                severity: "warning".to_string(),
                component: "pipeline_perf:database".to_string(),
                summary: format!("云数据库探测延迟偏高 ({}ms)", pipe.db_ping_ms),
                recommendation: "建议将云数据库实例迁移至与执行节点相同的亚太区域以降低持久化延迟"
                    .to_string(),
            });
        }
        if pipe.max_exchange_rtt_ms >= rtt_ms_limit {
            issues.push(DiagnosticIssue {
                code: "perf_high_exchange_rtt".to_string(),
                severity: "warning".to_string(),
                component: "pipeline_perf:exchange_rtt".to_string(),
                summary: format!(
                    "执行节点到活跃交易所最大网络 RTT 偏高 ({}ms)",
                    pipe.max_exchange_rtt_ms
                ),
                recommendation: "建议将对应交易所策略亲和调度至东京/新加坡就近节点".to_string(),
            });
        }
    }

    /// 检查进程运行时崩溃、策略沙箱隔离崩溃、HTTP 5xx 错误、数据库写入异常及 WAL 溢出丢包。
    fn inspect_system_error_issues(
        &self,
        errs: &crate::observability::SystemErrorSummary,
        issues: &mut Vec<DiagnosticIssue>,
    ) {
        if errs.runtime_panics_total > 0 {
            issues.push(DiagnosticIssue {
                code: "err_runtime_panic".to_string(),
                severity: "critical".to_string(),
                component: "system_error:panic".to_string(),
                summary: format!(
                    "检测到 {} 次运行时线程或异步任务 Panic 崩溃",
                    errs.runtime_panics_total
                ),
                recommendation: "立即查看 recent_errors 与 journalctl 错误堆栈定位崩溃代码位置"
                    .to_string(),
            });
        }
        if errs.quarantined_sandboxes_count > 0 {
            issues.push(DiagnosticIssue {
                code: "err_strategy_sandbox_quarantined".to_string(),
                severity: "critical".to_string(),
                component: "system_error:sandbox".to_string(),
                summary: format!(
                    "有 {} 个策略沙箱因异常崩溃被自动隔离停机 (累计捕获 {} 次)",
                    errs.quarantined_sandboxes_count, errs.sandbox_panics_total
                ),
                recommendation: "检查策略异常详情后在集群管理页重置对应策略沙箱".to_string(),
            });
        }
        if errs.http_5xx_total > 0 {
            issues.push(DiagnosticIssue {
                code: "err_http_5xx".to_string(),
                severity: "warning".to_string(),
                component: "system_error:http_api".to_string(),
                summary: format!(
                    "管理端 API 累计发生 {} 次 HTTP 5xx 服务端异常响应",
                    errs.http_5xx_total
                ),
                recommendation: "查看 diagnostics.error_summary.recent_errors 中记录的出错接口路径"
                    .to_string(),
            });
        }
        if errs.db_errors_total > 0 || errs.wal_dropped_overflow_total > 0 {
            issues.push(DiagnosticIssue {
                code: "err_database_persistence".to_string(),
                severity: "critical".to_string(),
                component: "system_error:database".to_string(),
                summary: format!(
                    "数据库持久化出现异常 (SQL 错误={} 次, WAL 溢出丢弃={} 条)",
                    errs.db_errors_total, errs.wal_dropped_overflow_total
                ),
                recommendation:
                    "检查 Aiven PostgreSQL 连接数上限、磁盘配额及 recent_errors 错误明细"
                        .to_string(),
            });
        }
    }

    /// 执行单次后台健康巡检：输出结构化运行脉冲日志，并将新发现的异常同步写入系统告警面板。
    pub fn run_health_watchdog_tick(&self, tick_seq: u64) -> RuntimeDiagnosticsReport {
        let report = self.collect_runtime_diagnostics();
        let decay = self.backtest_lab.decay_summary();
        let opps_total = self.telemetry.read().opportunities_detected;

        if tick_seq.is_multiple_of(2) {
            let live_venues = report
                .venue_health
                .iter()
                .filter(|v| v.status == "LIVE_WS")
                .count();
            tracing::info!(
                status = %report.overall_status,
                live_venues = live_venues,
                books = report.live_books_total,
                funding = report.live_funding_total,
                workers = report.online_workers,
                worker_ticks = self.fleet.total_worker_ticks(),
                opps_total = opps_total,
                decay_50ms_pct = %decay.survival_rate_50ms_pct,
                cpu_pct = report.host_performance.cpu_load_per_core_pct,
                mem_pct = report.host_performance.host_mem_used_pct,
                mem_avail_mb = report.host_performance.host_mem_available_mb,
                swap_mb = report.host_performance.host_swap_used_mb,
                rss_mb = report.host_performance.process_rss_mb,
                fds = report.host_performance.open_fds_count,
                db_ping_ms = report.db_ping_ms,
                http_5xx = report.error_summary.http_5xx_total,
                db_errs = report.error_summary.db_errors_total,
                panics = report.error_summary.runtime_panics_total + report.error_summary.sandbox_panics_total,
                issues = report.issues.len(),
                "系统运行期全链路健康与性能巡检脉冲"
            );
        }

        for issue in &report.issues {
            if self
                .observability
                .should_log_issue(&issue.code, ALERT_DEDUP_COOLDOWN_MS)
            {
                tracing::warn!(
                    code = %issue.code,
                    severity = %issue.severity,
                    component = %issue.component,
                    summary = %issue.summary,
                    "运行期健康巡检发现异常"
                );
            }
            let sev = if issue.severity == "critical" {
                AlertSeverity::Critical
            } else {
                AlertSeverity::Warning
            };
            self.alert_mgr.emit_deduped(
                &issue.code,
                ALERT_DEDUP_COOLDOWN_MS,
                sev,
                issue.component.clone(),
                issue.summary.clone(),
                issue.recommendation.clone(),
            );
        }
        if !report.issues.is_empty() {
            self.publish_rcu_snapshot();
        }
        report
    }
}
