use std::collections::VecDeque;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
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
use crate::risk::{RiskEngine, RiskStatusSnapshot};
use crate::rules::{
    discover_triangular_cycles, InstanceLifecycleStage, RuleAndInstanceEngine, StrategyInstance,
    SymbolRoutingRule,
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
    pub recent_executions: Vec<ExecutionReport>,
    pub pnl_curve: Vec<PnlPoint>,
    // v1.0 ~ v3.0 Enterprise Domain, Partitioned Runtime & Distributed Worker Fleet Snapshots
    pub accounts: Vec<ExchangeAccount>,
    pub rules: Vec<SymbolRoutingRule>,
    pub instances: Vec<StrategyInstance>,
    pub subscriptions: SubscriptionPlanSnapshot,
    pub waterfall: PnlWaterfallSnapshot,
    pub dust: Vec<DustItemView>,
    pub treasury: TreasurySnapshot,
    pub alpha_decay: AlphaDecaySummary,
    pub discovered_triangles: Vec<TriangularCycleConfig>,
    pub cluster: ClusterRuntimeSnapshot,
    pub fleet: FleetClusterSnapshot,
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
    recent_executions: VecDeque<ExecutionReport>,
    pnl_curve: VecDeque<PnlPoint>,
}

#[derive(Clone)]
pub struct ArbitrageEngine {
    pub config_mgr: ConfigManager,
    pub db: SqliteStore,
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
    pub strategy_engine: StrategyEngine,
    pub risk_engine: RiskEngine,
    pub portfolio: AccountPortfolio,
    pub coordinator: ExecutionCoordinator,
    dynamic_executor: Arc<dyn ExchangeExecutor>,
    paper_executor: PaperExecutor,
    paused: Arc<AtomicBool>,
    worker_lease_mode: Arc<AtomicBool>,
    started_at_ms: i64,
    telemetry: Arc<RwLock<TelemetryInner>>,
    shard_worker_handles: Arc<parking_lot::Mutex<Vec<AbortHandle>>>,
    exec_gate: Arc<tokio::sync::Mutex<()>>,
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

        let audit_store = AuditStore::new_with_db(db.clone());
        let alert_mgr = AlertManager::new(config_mgr.clone(), db.clone());
        let position_mgr = PositionManager::new(db.clone());
        let credential_vault = CredentialVault::from_env();
        let cipher = SecretCipher::from_env();
        let rbac = RbacManager::new_with_db(db.clone());
        let account_registry = AccountRegistry::new_with_db(cipher, Some(db.clone()));
        let catalog = InstrumentCatalog::new();
        let sub_governor = SubscriptionGovernor::default();
        let rule_engine = RuleAndInstanceEngine::new_with_db(Some(db.clone()));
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
        // Seed working altcoin balances for ARB/USDT paper execution
        for ex in initial_cfg.exchanges.enabled_exchanges() {
            portfolio.set_spot_balance(ex, "ARB", dec!(3000));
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
        let mut recent_execs = VecDeque::with_capacity(80);
        for e in persisted_execs {
            recent_execs.push_back(e);
        }

        let now_ms = Utc::now().timestamp_millis();
        let mut initial_curve = VecDeque::with_capacity(200);
        initial_curve.push_back(PnlPoint {
            timestamp_ms: now_ms,
            cumulative_pnl_usd: Decimal::ZERO,
            drawdown_usd: Decimal::ZERO,
        });

        let engine = Self {
            config_mgr,
            db,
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
            strategy_engine,
            risk_engine,
            portfolio,
            coordinator,
            dynamic_executor: dynamic_exec,
            paper_executor,
            paused: Arc::new(AtomicBool::new(false)),
            worker_lease_mode: Arc::new(AtomicBool::new(false)),
            started_at_ms: now_ms,
            telemetry: Arc::new(RwLock::new(TelemetryInner {
                opportunities_detected: 0,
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
                recent_opportunities: VecDeque::with_capacity(40),
                recent_executions: recent_execs,
                pnl_curve: initial_curve,
            })),
            shard_worker_handles: Arc::new(parking_lot::Mutex::new(Vec::new())),
            exec_gate: Arc::new(tokio::sync::Mutex::new(())),
        };

        let _ = engine.reconcile_subscriptions();
        engine
    }

    /// Resolves a candidate `DatabaseConfig` whose `url` may contain masked `:****@` placeholder
    /// from the Admin Console UI by substituting the active in-memory password when applicable.
    pub fn resolve_candidate_database_config(
        &self,
        mut candidate: crate::config::DatabaseConfig,
    ) -> crate::config::DatabaseConfig {
        let current = self.config_mgr.get().database;
        if candidate.url.contains(":****@") {
            if candidate.url.trim() == current.masked_url().trim() {
                candidate.url = current.url;
            } else if let (Ok(mut cand_u), Ok(curr_u)) = (
                url::Url::parse(candidate.url.trim()),
                url::Url::parse(current.url.trim()),
            ) {
                if let Some(pwd) = curr_u.password() {
                    let _ = cand_u.set_password(Some(pwd));
                    candidate.url = cand_u.to_string();
                }
            }
        }
        candidate
    }

    /// Connects to a new database backend (Cloud PostgreSQL, Cloud MySQL / TiDB, or Local SQLite)
    /// without restarting the process and replicates active control-plane governance state into it.
    pub fn hot_switch_database(
        &self,
        actor: &str,
        next_raw: crate::config::DatabaseConfig,
    ) -> anyhow::Result<crate::persistence::DatabaseStatusSnapshot> {
        let next_cfg = self.resolve_candidate_database_config(next_raw);
        let status_after_connect = self.db.hot_switch(&next_cfg)?;

        // Replicate active control-plane governance state into the newly switched relational store
        self.rbac.flush_all_to_db();
        self.account_registry.flush_all_to_db();
        self.rule_engine.flush_all_to_db();
        self.position_mgr.flush_all_to_db();
        self.config_mgr.flush_history_to_db();

        let summary = format!(
            "Hot-switched persistence database to {:?} ({})",
            status_after_connect.active_driver, status_after_connect.endpoint_masked
        );
        let (ver, _) = self
            .config_mgr
            .update_with_note(true, actor, &summary, |cfg| {
                cfg.database = next_cfg.clone();
                Ok(())
            })?;

        self.audit_store
            .record(actor, "database", "hot_switch_database", summary, ver);

        Ok(self.db.status_snapshot(&next_cfg))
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
        let sub_cfg = self.sub_governor.config();
        let desired = self.rule_engine.build_desired_subscription_set(
            &self.account_registry,
            sub_cfg.default_depth_tier,
            sub_cfg.default_push_speed,
        );
        let total_catalog = self.catalog.list_specs().len();
        self.sub_governor
            .reconcile_desired_topics(desired, total_catalog)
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

    pub fn ingest_remote_opportunity(&self, opp: ArbitrageOpportunity) {
        let mut guard = self.telemetry.write();
        let duplicate = guard
            .recent_opportunities
            .iter()
            .any(|prev| prev.id == opp.id);
        if !duplicate {
            guard.opportunities_detected += 1;
            if guard.recent_opportunities.len() >= 35 {
                guard.recent_opportunities.pop_back();
            }
            guard.recent_opportunities.push_front(opp);
        }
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
        guard.recent_executions.clear();
        guard.pnl_curve.clear();
        guard.pnl_curve.push_back(PnlPoint {
            timestamp_ms: Utc::now().timestamp_millis(),
            cumulative_pnl_usd: Decimal::ZERO,
            drawdown_usd: Decimal::ZERO,
        });
    }

    pub fn export_executions_csv(&self) -> String {
        let guard = self.telemetry.read();
        let mut out = String::from(
            "execution_id,timestamp_ms,strategy,status,notional_usd,expected_profit_usd,realized_pnl_usd,total_fees_usd,latency_us,summary\n",
        );
        for ex in guard.recent_executions.iter().rev() {
            let safe_summary = ex.summary.replace('"', "'");
            out.push_str(&format!(
                "{},{},{:?},{:?},{},{},{},{},{},\"{}\"\n",
                ex.execution_id,
                ex.timestamp_ms,
                ex.strategy,
                ex.status,
                ex.notional_usd,
                ex.expected_profit_usd,
                ex.realized_pnl_usd,
                ex.total_fees_usd,
                ex.total_latency_us,
                safe_summary
            ));
        }
        out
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

        format!(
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
        )
    }

    /// Pre-serializes a single shared `Arc<String>` JSON snapshot for all concurrent WebSocket UI tabs (RCU pattern).
    pub fn publish_rcu_snapshot(&self) {
        let total_books = self.store.all_books().len();
        let snap = self.dashboard_snapshot();
        if let Ok(json_frame) = serde_json::to_string(&snap) {
            self.cluster
                .rcu_broadcaster
                .publish_frame(json_frame, total_books);
        }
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
            let ws_ms = engine.config_mgr.get().server.ws_push_interval_ms.max(150);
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
                        engine.publish_rcu_snapshot();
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

        // Filter through granular SymbolRoutingRule Matrix (account mapping, directional blocks, spread overrides)
        opportunities.retain(|opp| {
            let Some(first_leg) = opp.legs.first() else {
                return false;
            };
            if let Some(rule) = self.rule_engine.get_rule(&first_leg.symbol) {
                if !rule.enabled {
                    return false;
                }
                if matches!(
                    opp.strategy,
                    StrategyKind::Spatial | StrategyKind::Dislocation
                ) && opp.legs.len() >= 2
                {
                    if !rule.allows_direction(
                        opp.legs[0].exchange,
                        opp.legs[1].exchange,
                        &self.account_registry,
                    ) {
                        return false;
                    }
                    if opp.strategy == StrategyKind::Spatial {
                        if let Some(min_override) = rule.min_net_spread_bps_override {
                            if opp.net_edge_bps < min_override {
                                return false;
                            }
                        }
                    }
                }
            }
            true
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

        {
            let mut guard = self.telemetry.write();
            for opp in opportunities.iter().take(3) {
                let recently_logged = guard.recent_opportunities.iter().take(6).any(|prev| {
                    prev.route_key == opp.route_key && (now_ms - prev.detected_at_ms) < 800
                });
                if !recently_logged {
                    guard.opportunities_detected += 1;
                    if guard.recent_opportunities.len() >= 35 {
                        guard.recent_opportunities.pop_back();
                    }
                    guard.recent_opportunities.push_front(opp.clone());
                }
            }
        }

        if self.is_paused() {
            return;
        }

        for mut opp in opportunities.into_iter().take(3) {
            if opp.strategy == StrategyKind::FundingRate
                && self.position_mgr.open_count() >= sys_cfg.strategies.funding.max_open_positions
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
                    matches!(
                        i.stage,
                        InstanceLifecycleStage::CanaryLive | InstanceLifecycleStage::ProductionLive
                    )
                });
                if let Some(inst) = live_inst {
                    matched_live_instance_id = Some(inst.instance_id.clone());
                    let mut target_usd = if inst.stage == InstanceLifecycleStage::CanaryLive {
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
                    if let Some(cap_usd) = self
                        .rule_engine
                        .get_rule(&primary_sym)
                        .and_then(|r| r.max_order_usd_override)
                    {
                        if cap_usd > Decimal::ZERO {
                            target_usd = target_usd.min(cap_usd);
                        }
                    }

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

            // Apply Cross-Venue LCM Lot Quantizer & Spot Fee-in-Base Gross-Up for 2-leg routes
            let mut pending_dust: Option<(ExchangeId, String, Decimal)> = None;
            if opp.legs.len() == 2 {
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
                let f_hours = self
                    .catalog
                    .get(opp.legs[0].exchange, &primary_sym, InstrumentType::Perp)
                    .map(|s| s.funding_interval_hours)
                    .unwrap_or(8);

                let report = self.coordinator.execute_opportunity(&opp).await;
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
                        .record_instance_pnl(&inst_id, report.realized_pnl_usd, false);
                }
                self.record_execution(report);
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

    pub fn dashboard_snapshot(&self) -> DashboardStatePayload {
        let now_ms = Utc::now().timestamp_millis();
        let cfg = self.config_mgr.get();
        let enabled_exchanges = cfg.exchanges.enabled_exchanges();
        let _ = self.position_mgr.mark_to_market(
            &self.store,
            cfg.strategies.funding.auto_exit_annualized_yield_pct,
        );

        let guard = self.telemetry.read();
        let total_execs = guard.trades_filled + guard.trades_rolled_back;
        let avg_lat = guard.total_latency_us.checked_div(total_execs).unwrap_or(0);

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
            dec!(100.0)
        };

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

        let online_workers = self.fleet.online_worker_count();
        let effective_paused = if online_workers > 0 {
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
            opportunities_detected: guard.opportunities_detected,
            trades_filled: guard.trades_filled,
            trades_rolled_back: guard.trades_rolled_back,
            cumulative_pnl_usd: guard.cumulative_pnl_usd,
            cumulative_fees_usd: guard.cumulative_fees_usd,
            peak_pnl_usd: guard.peak_pnl_usd,
            max_drawdown_usd: guard.max_drawdown_usd.round_dp(4),
            win_rate_pct,
            profit_factor,
            edge_capture_ratio_pct,
            open_positions_count: self.position_mgr.open_count(),
            unacknowledged_alerts_count: self.alert_mgr.unacknowledged_count(),
            last_latency_us: guard.last_latency_us,
            avg_latency_us: avg_lat,
            enabled_strategies: self.strategy_engine.enabled_strategies(),
            enabled_exchanges: enabled_exchanges.clone(),
        };

        let mut capped_books = self.store.all_books();
        let cap = self.cluster.rcu_broadcaster.serialized_books_cap();
        if capped_books.len() > cap {
            capped_books.truncate(cap);
        }

        DashboardStatePayload {
            stats,
            risk: self
                .risk_engine
                .status_snapshot_with_store(Some(&self.store)),
            venue_health: self.store.venue_health(&enabled_exchanges),
            inventory_skew,
            positions: self.position_mgr.all_positions(),
            alerts: self.alert_mgr.recent_alerts(),
            books: capped_books,
            funding: self.store.all_funding(),
            wallets: self.portfolio.snapshot_wallets(&self.store),
            recent_opportunities: guard.recent_opportunities.iter().cloned().collect(),
            recent_executions: guard.recent_executions.iter().cloned().collect(),
            pnl_curve: guard.pnl_curve.iter().cloned().collect(),
            accounts: self.account_registry.list(),
            rules: self.rule_engine.list_rules(),
            instances: self.rule_engine.list_instances(),
            subscriptions: self.sub_governor.snapshot(),
            waterfall: self.oms.waterfall_snapshot(),
            dust: self.oms.list_dust(&self.store),
            treasury: self.treasury.snapshot(&self.portfolio, &self.store),
            alpha_decay: self.backtest_lab.decay_summary(),
            discovered_triangles,
            cluster: self
                .fleet
                .aggregated_cluster_runtime(self.cluster.snapshot()),
            fleet: self.fleet.snapshot(self),
        }
    }
}
