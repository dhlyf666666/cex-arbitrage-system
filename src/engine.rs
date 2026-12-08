use std::collections::VecDeque;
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
use crate::execution::live::{ExchangeCredentials, LiveRestExecutor};
use crate::execution::paper::PaperExecutor;
use crate::execution::portfolio::{AccountPortfolio, ExchangeWalletView};
use crate::execution::ExchangeExecutor;
use crate::market::simulator::{InjectedScenario, SimulationController};
use crate::market::store::MarketStore;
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
    pub config: SystemConfig,
    pub store: MarketStore,
    pub sim_controller: SimulationController,
    pub strategy_engine: StrategyEngine,
    pub risk_engine: RiskEngine,
    pub portfolio: AccountPortfolio,
    pub coordinator: ExecutionCoordinator,
    paper_executor: Option<PaperExecutor>,
    paused: Arc<AtomicBool>,
    started_at_ms: i64,
    telemetry: Arc<RwLock<TelemetryInner>>,
}

impl ArbitrageEngine {
    pub fn new(config: SystemConfig) -> Self {
        let store = MarketStore::new();
        let sim_controller = SimulationController::new();
        let strategy_engine = StrategyEngine::new(&config.strategies);
        let risk_engine = RiskEngine::new(config.risk.clone(), config.execution_mode);
        let portfolio =
            AccountPortfolio::new_paper(&config.paper, &config.exchanges.enabled_exchanges());

        let (executor, paper_opt): (Arc<dyn ExchangeExecutor>, Option<PaperExecutor>) =
            match config.execution_mode {
                ExecutionMode::Paper => {
                    let paper = PaperExecutor::new(
                        store.clone(),
                        config.exchanges.clone(),
                        portfolio.clone(),
                        config.risk.simulated_leg_failure_rate,
                    );
                    (Arc::new(paper.clone()), Some(paper))
                }
                ExecutionMode::Live => {
                    let creds = ExchangeCredentials::from_env();
                    let live = LiveRestExecutor::new(
                        config.exchanges.clone(),
                        creds,
                        store.clone(),
                        portfolio.clone(),
                    );
                    (Arc::new(live), None)
                }
            };

        let coordinator = ExecutionCoordinator::new(
            executor,
            risk_engine.clone(),
            store.clone(),
            config.exchanges.clone(),
        );

        let now_ms = Utc::now().timestamp_millis();
        let mut initial_curve = VecDeque::with_capacity(200);
        initial_curve.push_back(PnlPoint {
            timestamp_ms: now_ms,
            cumulative_pnl_usd: Decimal::ZERO,
        });

        Self {
            config,
            store,
            sim_controller,
            strategy_engine,
            risk_engine,
            portfolio,
            coordinator,
            paper_executor: paper_opt,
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

    /// Triggers a deterministic single-leg fault + spatial opportunity to demonstrate automatic rollback.
    pub fn trigger_rollback_demo(&self) {
        if let Some(ref paper) = self.paper_executor {
            paper.arm_one_shot_leg_failure(1);
        }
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
                        // Drain queued market events to coalesce micro-bursts onto latest book state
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
        let opportunities =
            self.strategy_engine
                .scan_all(&self.store, &self.config.exchanges, now_ms);

        if opportunities.is_empty() {
            return;
        }

        {
            let mut guard = self.telemetry.write();
            for opp in opportunities.iter().take(3) {
                // Deduplicate identical route within 800ms in opportunity display feed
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

        // Attempt execution on highest-edge approved opportunity in this cycle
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
        let guard = self.telemetry.read();
        let total_execs = guard.trades_filled + guard.trades_rolled_back;
        let avg_lat = guard.total_latency_us.checked_div(total_execs).unwrap_or(0);

        let stats = EngineStatsSnapshot {
            execution_mode: self.config.execution_mode,
            feed_mode: self.config.feed_mode,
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
