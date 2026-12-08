use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

use chrono::Utc;
use parking_lot::Mutex;
use rust_decimal::Decimal;
use rust_decimal_macros::dec;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::config::{ExecutionMode, RiskConfig, SystemConfig};
use crate::execution::portfolio::AccountPortfolio;
use crate::market::store::MarketStore;
use crate::persistence::ConfigManager;
use crate::types::{split_symbol, ArbitrageOpportunity, InstrumentType, Side, StrategyKind};

#[derive(Debug, Error, Clone, Serialize, Deserialize)]
pub enum RiskRejectionReason {
    #[error("Circuit breaker active: {0}")]
    CircuitBreakerTripped(String),
    #[error("Route '{0}' is in cooldown window")]
    RouteInCooldown(String),
    #[error("Order notional ${actual} exceeds limit ${limit}")]
    MaxNotionalExceeded { actual: Decimal, limit: Decimal },
    #[error("Total exposure ${projected} exceeds limit ${limit}")]
    MaxExposureExceeded { projected: Decimal, limit: Decimal },
    #[error("Orderbook stale on {exchange} {symbol} ({age_ms}ms > {max_ms}ms)")]
    StaleMarketData {
        exchange: String,
        symbol: String,
        age_ms: i64,
        max_ms: i64,
    },
    #[error(
        "Insufficient {asset} balance on {exchange}: required {required}, available {available}"
    )]
    InsufficientBalance {
        exchange: String,
        asset: String,
        required: Decimal,
        available: Decimal,
    },
    #[error("Non-positive net expected profit (${0})")]
    NonPositiveProfit(Decimal),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RiskEventLog {
    pub timestamp_ms: i64,
    pub route_key: String,
    pub strategy: StrategyKind,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RiskStatusSnapshot {
    pub circuit_breaker_active: bool,
    pub circuit_breaker_reason: Option<String>,
    pub consecutive_failures: u32,
    pub max_consecutive_failures: u32,
    pub max_order_notional_usd: Decimal,
    pub max_total_exposure_usd: Decimal,
    pub max_book_staleness_ms: i64,
    pub cooldown_ms_per_route: i64,
    pub simulated_leg_failure_rate: f64,
    pub total_rejected_count: u64,
    pub recent_rejections: Vec<RiskEventLog>,
}

struct RiskState {
    circuit_breaker_active: bool,
    circuit_breaker_reason: Option<String>,
    consecutive_failures: u32,
    route_last_exec_ms: HashMap<String, i64>,
    total_rejected_count: u64,
    recent_rejections: VecDeque<RiskEventLog>,
}

#[derive(Clone)]
pub struct RiskEngine {
    config_mgr: ConfigManager,
    state: Arc<Mutex<RiskState>>,
}

impl RiskEngine {
    pub fn new_with_manager(config_mgr: ConfigManager) -> Self {
        Self {
            config_mgr,
            state: Arc::new(Mutex::new(RiskState {
                circuit_breaker_active: false,
                circuit_breaker_reason: None,
                consecutive_failures: 0,
                route_last_exec_ms: HashMap::new(),
                total_rejected_count: 0,
                recent_rejections: VecDeque::with_capacity(64),
            })),
        }
    }

    pub fn new(config: RiskConfig, execution_mode: ExecutionMode) -> Self {
        let sys = SystemConfig {
            risk: config,
            execution_mode,
            ..Default::default()
        };
        Self::new_with_manager(ConfigManager::new(sys, None))
    }

    pub fn validate_opportunity(
        &self,
        opp: &ArbitrageOpportunity,
        store: &MarketStore,
        portfolio: &AccountPortfolio,
        now_ms: i64,
    ) -> Result<(), RiskRejectionReason> {
        let sys_cfg = self.config_mgr.get();
        let res = self.validate_inner(&sys_cfg, opp, store, portfolio, now_ms);
        if let Err(ref reason) = res {
            if !matches!(reason, RiskRejectionReason::RouteInCooldown(_)) {
                let mut guard = self.state.lock();
                guard.total_rejected_count += 1;
                if guard.recent_rejections.len() >= 50 {
                    guard.recent_rejections.pop_back();
                }
                guard.recent_rejections.push_front(RiskEventLog {
                    timestamp_ms: now_ms,
                    route_key: opp.route_key.clone(),
                    strategy: opp.strategy,
                    reason: reason.to_string(),
                });
            }
        }
        res
    }

    fn validate_inner(
        &self,
        sys_cfg: &SystemConfig,
        opp: &ArbitrageOpportunity,
        store: &MarketStore,
        portfolio: &AccountPortfolio,
        now_ms: i64,
    ) -> Result<(), RiskRejectionReason> {
        let risk_cfg = &sys_cfg.risk;
        {
            let guard = self.state.lock();
            if guard.circuit_breaker_active {
                return Err(RiskRejectionReason::CircuitBreakerTripped(
                    guard
                        .circuit_breaker_reason
                        .clone()
                        .unwrap_or_else(|| "Manual kill-switch".to_string()),
                ));
            }

            if let Some(&last_ms) = guard.route_last_exec_ms.get(&opp.route_key) {
                if now_ms - last_ms < risk_cfg.cooldown_ms_per_route {
                    return Err(RiskRejectionReason::RouteInCooldown(opp.route_key.clone()));
                }
            }
        }

        if opp.expected_profit_usd <= Decimal::ZERO || opp.net_edge_bps <= Decimal::ZERO {
            return Err(RiskRejectionReason::NonPositiveProfit(
                opp.expected_profit_usd,
            ));
        }

        if opp.notional_usd > risk_cfg.max_order_notional_usd {
            return Err(RiskRejectionReason::MaxNotionalExceeded {
                actual: opp.notional_usd,
                limit: risk_cfg.max_order_notional_usd,
            });
        }

        let current_exposure = portfolio.total_perp_exposure_usd(store);
        let added_exposure = if opp.strategy == StrategyKind::FundingRate {
            opp.notional_usd
        } else {
            Decimal::ZERO
        };
        if current_exposure + added_exposure > risk_cfg.max_total_exposure_usd {
            return Err(RiskRejectionReason::MaxExposureExceeded {
                projected: (current_exposure + added_exposure).round_dp(2),
                limit: risk_cfg.max_total_exposure_usd,
            });
        }

        for leg in &opp.legs {
            let Some(book) = store.get_book(leg.exchange, &leg.symbol, leg.instrument) else {
                return Err(RiskRejectionReason::StaleMarketData {
                    exchange: leg.exchange.to_string(),
                    symbol: leg.symbol.clone(),
                    age_ms: i64::MAX,
                    max_ms: risk_cfg.max_book_staleness_ms,
                });
            };
            let age_ms = (now_ms - book.timestamp_ms).max(0);
            if age_ms > risk_cfg.max_book_staleness_ms {
                return Err(RiskRejectionReason::StaleMarketData {
                    exchange: leg.exchange.to_string(),
                    symbol: leg.symbol.clone(),
                    age_ms,
                    max_ms: risk_cfg.max_book_staleness_ms,
                });
            }
        }

        if sys_cfg.execution_mode == ExecutionMode::Paper {
            match opp.strategy {
                StrategyKind::Triangular => {
                    if let Some(first_leg) = opp.legs.first() {
                        if let Some((_, quote)) = split_symbol(&first_leg.symbol) {
                            let required =
                                (first_leg.quantity * first_leg.expected_price * dec!(1.005))
                                    .round_dp(4);
                            let avail = portfolio.spot_balance(first_leg.exchange, quote);
                            if avail < required {
                                return Err(RiskRejectionReason::InsufficientBalance {
                                    exchange: first_leg.exchange.to_string(),
                                    asset: quote.to_string(),
                                    required,
                                    available: avail.round_dp(4),
                                });
                            }
                        }
                    }
                }
                StrategyKind::Spatial | StrategyKind::FundingRate => {
                    for leg in &opp.legs {
                        let Some((base, quote)) = split_symbol(&leg.symbol) else {
                            continue;
                        };
                        match (leg.instrument, leg.side) {
                            (InstrumentType::Spot, Side::Buy) => {
                                let required =
                                    (leg.quantity * leg.expected_price * dec!(1.005)).round_dp(4);
                                let avail = portfolio.spot_balance(leg.exchange, quote);
                                if avail < required {
                                    return Err(RiskRejectionReason::InsufficientBalance {
                                        exchange: leg.exchange.to_string(),
                                        asset: quote.to_string(),
                                        required,
                                        available: avail.round_dp(4),
                                    });
                                }
                            }
                            (InstrumentType::Spot, Side::Sell) => {
                                let required = leg.quantity;
                                let avail = portfolio.spot_balance(leg.exchange, base);
                                if avail < required {
                                    return Err(RiskRejectionReason::InsufficientBalance {
                                        exchange: leg.exchange.to_string(),
                                        asset: base.to_string(),
                                        required,
                                        available: avail.round_dp(6),
                                    });
                                }
                            }
                            (InstrumentType::Perp, _) => {
                                let required_margin =
                                    (leg.quantity * leg.expected_price * dec!(0.25)).round_dp(2);
                                let avail = portfolio.spot_balance(leg.exchange, "USDT");
                                if avail < required_margin {
                                    return Err(RiskRejectionReason::InsufficientBalance {
                                        exchange: leg.exchange.to_string(),
                                        asset: "USDT (Perp Margin)".to_string(),
                                        required: required_margin,
                                        available: avail.round_dp(2),
                                    });
                                }
                            }
                        }
                    }
                }
            }
        }

        self.state
            .lock()
            .route_last_exec_ms
            .insert(opp.route_key.clone(), now_ms);

        Ok(())
    }

    pub fn record_execution_success(&self) {
        let mut guard = self.state.lock();
        guard.consecutive_failures = 0;
    }

    pub fn record_execution_failure(&self, reason: &str) {
        let max_fails = self.config_mgr.get().risk.max_consecutive_failures;
        let mut guard = self.state.lock();
        guard.consecutive_failures += 1;
        if guard.consecutive_failures >= max_fails {
            guard.circuit_breaker_active = true;
            guard.circuit_breaker_reason = Some(format!(
                "Auto-tripped after {} consecutive leg/rollback failures (last: {})",
                guard.consecutive_failures, reason
            ));
        }
    }

    pub fn trip_circuit_breaker(&self, reason: impl Into<String>) {
        let mut guard = self.state.lock();
        guard.circuit_breaker_active = true;
        guard.circuit_breaker_reason = Some(reason.into());
    }

    pub fn reset_circuit_breaker(&self) {
        let mut guard = self.state.lock();
        guard.circuit_breaker_active = false;
        guard.circuit_breaker_reason = None;
        guard.consecutive_failures = 0;
    }

    pub fn is_circuit_breaker_active(&self) -> bool {
        self.state.lock().circuit_breaker_active
    }

    pub fn status_snapshot(&self) -> RiskStatusSnapshot {
        let risk_cfg = self.config_mgr.get().risk;
        let guard = self.state.lock();
        RiskStatusSnapshot {
            circuit_breaker_active: guard.circuit_breaker_active,
            circuit_breaker_reason: guard.circuit_breaker_reason.clone(),
            consecutive_failures: guard.consecutive_failures,
            max_consecutive_failures: risk_cfg.max_consecutive_failures,
            max_order_notional_usd: risk_cfg.max_order_notional_usd,
            max_total_exposure_usd: risk_cfg.max_total_exposure_usd,
            max_book_staleness_ms: risk_cfg.max_book_staleness_ms,
            cooldown_ms_per_route: risk_cfg.cooldown_ms_per_route,
            simulated_leg_failure_rate: risk_cfg.simulated_leg_failure_rate,
            total_rejected_count: guard.total_rejected_count,
            recent_rejections: guard.recent_rejections.iter().cloned().collect(),
        }
    }

    pub fn clear_cooldown(&self) {
        self.state.lock().route_last_exec_ms.clear();
    }

    pub fn now_ms() -> i64 {
        Utc::now().timestamp_millis()
    }
}
