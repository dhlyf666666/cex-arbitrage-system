use std::collections::VecDeque;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use parking_lot::RwLock;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tracing::info;

use crate::config::{ExecutionMode, FeedMode, SystemConfig};
use crate::execution::coordinator::ExecutionCoordinator;
use crate::execution::live::{CredentialVault, LiveRestExecutor};
use crate::execution::paper::PaperExecutor;
use crate::execution::portfolio::{AccountPortfolio, ExchangeWalletView};
use crate::execution::DynamicModeExecutor;
use crate::market::simulator::{InjectedScenario, SimulationController};
use crate::market::store::MarketStore;
use crate::persistence::{AuditStore, ConfigManager};
use crate::risk::{RiskEngine, RiskStatusSnapshot};
use crate::strategy::StrategyEngine;
use crate::types::{
    ArbitrageOpportunity, ExchangeId, ExecutionReport, ExecutionStatus, FundingRateTick,
    OrderBookSnapshot, StrategyKind,
};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PnlPoint {
    pub timestamp_ms: i64,
    pub cumulative_pnl_usd: Decimal,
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
    pub last_latency_us: u64,
    pub avg_latency_us: u64,
    pub enabled_strategies: Vec<StrategyKind>,
    pub enabled_exchanges: Vec<ExchangeId>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DashboardStatePayload {
    pub stats: EngineStatsSnapshot,
    pub risk: RiskStatusSnapshot,
    pub books: Vec<OrderBookSnapshot>,
    pub funding: Vec<FundingRateTick>,
    pub wallets: Vec<ExchangeWalletView>,
    pub recent_opportunities: Vec<ArbitrageOpportunity>,
    pub recent_executions: Vec<ExecutionReport>,
    pub pnl_curve: Vec<PnlPoint>,
}

struct TelemetryInner {
    opportunities_detected: u64,
    trades_filled: u64,
    trades_rolled_back: u64,
    cumulative_pnl_usd: Decimal,
    cumulative_fees_usd: Decimal,
    last_latency_us: u64,
    total_latency_us: u64,
    recent_opportunities: VecDeque<ArbitrageOpportunity>,
    recent_executions: VecDeque<ExecutionReport>,
    pnl_curve: VecDeque<PnlPoint>,
}

#[derive(Clone)]
pub struct ArbitrageEngine {
    pub config_mgr: ConfigManager,
    pub audit_store: AuditStore,
    pub credential_vault: CredentialVault,
    pub store: MarketStore,
    pub sim_controller: SimulationController,
    pub strategy_engine: StrategyEngine,
    pub risk_engine: RiskEngine,
    pub portfolio: AccountPortfolio,
    pub coordinator: ExecutionCoordinator,
    paper_executor: PaperExecutor,
    paused: Arc<AtomicBool>,
    started_at_ms: i64,
    telemetry: Arc<RwLock<TelemetryInner>>,
}

impl ArbitrageEngine {
    pub fn new(config: SystemConfig) -> Self {
        Self::new_with_persistence(ConfigManager::new(config, None), None)
    }

    pub fn new_with_persistence(config_mgr: ConfigManager, data_dir: Option<&Path>) -> Self {
        let initial_cfg = config_mgr.get();
        let audit_store = AuditStore::new(data_dir);
        let credential_vault = CredentialVault::from_env();
        let store = MarketStore::new();
        let sim_controller = SimulationController::new();
        let strategy_engine = StrategyEngine::new(config_mgr.clone());
        let risk_engine = RiskEngine::new_with_manager(config_mgr.clone());
        let portfolio = AccountPortfolio::new_paper(
            &initial_cfg.paper,
            &initial_cfg.exchanges.enabled_exchanges(),
        );

        let paper_executor =
            PaperExecutor::new_with_manager(store.clone(), config_mgr.clone(), portfolio.clone());
        let live_executor = LiveRestExecutor::new(
            config_mgr.clone(),
            credential_vault.clone(),
            store.clone(),
            portfolio.clone(),
        );
        let dynamic_exec =
            DynamicModeExecutor::new(config_mgr.clone(), paper_executor.clone(), live_executor);

        let coordinator = ExecutionCoordinator::new_with_manager(
            Arc::new(dynamic_exec),
            risk_engine.clone(),
            store.clone(),
            config_mgr.clone(),
        );

        let now_ms = Utc::now().timestamp_millis();
        let mut initial_curve = VecDeque::with_capacity(200);
        initial_curve.push_back(PnlPoint {
            timestamp_ms: now_ms,
            cumulative_pnl_usd: Decimal::ZERO,
        });

        Self {
            config_mgr,
            audit_store,
            credential_vault,
            store,
            sim_controller,
            strategy_engine,
            risk_engine,
            portfolio,
            coordinator,
            paper_executor,
            paused: Arc::new(AtomicBool::new(false)),
            started_at_ms: now_ms,
            telemetry: Arc::new(RwLock::new(TelemetryInner {
                opportunities_detected: 0,
                trades_filled: 0,
                trades_rolled_back: 0,
                cumulative_pnl_usd: Decimal::ZERO,
                cumulative_fees_usd: Decimal::ZERO,
                last_latency_us: 0,
                total_latency_us: 0,
                recent_opportunities: VecDeque::with_capacity(40),
                recent_executions: VecDeque::with_capacity(80),
                pnl_curve: initial_curve,
            })),
        }
    }

    pub fn set_paused(&self, paused: bool) {
        self.paused.store(paused, Ordering::SeqCst);
    }

    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::SeqCst)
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
        let mut guard = self.telemetry.write();
        guard.opportunities_detected = 0;
        guard.trades_filled = 0;
        guard.trades_rolled_back = 0;
        guard.cumulative_pnl_usd = Decimal::ZERO;
        guard.cumulative_fees_usd = Decimal::ZERO;
        guard.last_latency_us = 0;
        guard.total_latency_us = 0;
        guard.recent_opportunities.clear();
        guard.recent_executions.clear();
        guard.pnl_curve.clear();
        guard.pnl_curve.push_back(PnlPoint {
            timestamp_ms: Utc::now().timestamp_millis(),
            cumulative_pnl_usd: Decimal::ZERO,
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

    pub fn spawn_loop(&self, mut shutdown: watch::Receiver<bool>) -> JoinHandle<()> {
        let engine = self.clone();
        tokio::spawn(async move {
            let mut rx = engine.store.subscribe();
            let mut fallback_tick = tokio::time::interval(Duration::from_millis(120));
            info!("Arbitrage evaluation & execution loop started");

            loop {
                tokio::select! {
                    _ = shutdown.changed() => break,
                    _ = rx.recv() => {
                        while rx.try_recv().is_ok() {}
                        engine.evaluate_step().await;
                    }
                    _ = fallback_tick.tick() => {
                        engine.evaluate_step().await;
                    }
                }
            }
        })
    }

    pub async fn evaluate_step(&self) {
        let now_ms = Utc::now().timestamp_millis();
        let opportunities = self.strategy_engine.scan_all(&self.store, now_ms);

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

        for opp in opportunities.into_iter().take(3) {
            if self
                .risk_engine
                .validate_opportunity(&opp, &self.store, &self.portfolio, now_ms)
                .is_ok()
            {
                let report = self.coordinator.execute_opportunity(&opp).await;
                self.record_execution(report);
                break;
            }
        }
    }

    pub fn record_execution(&self, report: ExecutionReport) {
        self.audit_store.persist_execution(&report);

        let mut guard = self.telemetry.write();
        match report.status {
            ExecutionStatus::Filled => guard.trades_filled += 1,
            ExecutionStatus::RolledBack | ExecutionStatus::RollbackFailed => {
                guard.trades_rolled_back += 1
            }
            ExecutionStatus::RejectedByRisk => {}
        }

        guard.cumulative_pnl_usd = (guard.cumulative_pnl_usd + report.realized_pnl_usd).round_dp(4);
        guard.cumulative_fees_usd = (guard.cumulative_fees_usd + report.total_fees_usd).round_dp(4);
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
        });

        if guard.recent_executions.len() >= 60 {
            guard.recent_executions.pop_back();
        }
        guard.recent_executions.push_front(report);
    }

    pub fn dashboard_snapshot(&self) -> DashboardStatePayload {
        let now_ms = Utc::now().timestamp_millis();
        let cfg = self.config_mgr.get();
        let guard = self.telemetry.read();
        let total_execs = guard.trades_filled + guard.trades_rolled_back;
        let avg_lat = guard.total_latency_us.checked_div(total_execs).unwrap_or(0);

        let stats = EngineStatsSnapshot {
            execution_mode: cfg.execution_mode,
            feed_mode: cfg.feed_mode,
            config_version: self.config_mgr.version(),
            engine_paused: self.is_paused(),
            uptime_secs: ((now_ms - self.started_at_ms) / 1000).max(0),
            market_updates_total: self.store.total_updates(),
            opportunities_detected: guard.opportunities_detected,
            trades_filled: guard.trades_filled,
            trades_rolled_back: guard.trades_rolled_back,
            cumulative_pnl_usd: guard.cumulative_pnl_usd,
            cumulative_fees_usd: guard.cumulative_fees_usd,
            last_latency_us: guard.last_latency_us,
            avg_latency_us: avg_lat,
            enabled_strategies: self.strategy_engine.enabled_strategies(),
            enabled_exchanges: cfg.exchanges.enabled_exchanges(),
        };

        DashboardStatePayload {
            stats,
            risk: self.risk_engine.status_snapshot(),
            books: self.store.all_books(),
            funding: self.store.all_funding(),
            wallets: self.portfolio.snapshot_wallets(&self.store),
            recent_opportunities: guard.recent_opportunities.iter().cloned().collect(),
            recent_executions: guard.recent_executions.iter().cloned().collect(),
            pnl_curve: guard.pnl_curve.iter().cloned().collect(),
        }
    }
}
