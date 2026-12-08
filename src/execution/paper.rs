use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Instant;

use async_trait::async_trait;
use rand::Rng;
use rust_decimal::Decimal;
use uuid::Uuid;

use crate::config::ExchangesConfig;
use crate::execution::portfolio::AccountPortfolio;
use crate::execution::ExchangeExecutor;
use crate::market::store::MarketStore;
use crate::types::{LegExecutionResult, OrderRequest, Side};

#[derive(Clone)]
pub struct PaperExecutor {
    store: MarketStore,
    exchanges: ExchangesConfig,
    portfolio: AccountPortfolio,
    random_failure_rate: f64,
    armed_fault: Arc<AtomicBool>,
    armed_fault_leg: Arc<AtomicUsize>,
}

impl PaperExecutor {
    pub fn new(
        store: MarketStore,
        exchanges: ExchangesConfig,
        portfolio: AccountPortfolio,
        random_failure_rate: f64,
    ) -> Self {
        Self {
            store,
            exchanges,
            portfolio,
            random_failure_rate: random_failure_rate.clamp(0.0, 1.0),
            armed_fault: Arc::new(AtomicBool::new(false)),
            armed_fault_leg: Arc::new(AtomicUsize::new(1)),
        }
    }

    /// Arms a deterministic one-shot leg failure on `leg_index` (never affects rollback orders).
    pub fn arm_one_shot_leg_failure(&self, leg_index: usize) {
        self.armed_fault_leg.store(leg_index, Ordering::SeqCst);
        self.armed_fault.store(true, Ordering::SeqCst);
    }

    fn should_inject_failure(&self, leg_index: usize, is_rollback: bool) -> bool {
        if is_rollback {
            return false;
        }
        if self.armed_fault.load(Ordering::SeqCst)
            && self.armed_fault_leg.load(Ordering::SeqCst) == leg_index
            && self
                .armed_fault
                .compare_exchange(true, false, Ordering::SeqCst, Ordering::SeqCst)
                .is_ok()
        {
            return true;
        }
        if self.random_failure_rate > 0.0 {
            let mut rng = rand::thread_rng();
            return rng.gen_bool(self.random_failure_rate);
        }
        false
    }
}

#[async_trait]
impl ExchangeExecutor for PaperExecutor {
    async fn execute_order(&self, leg_index: usize, req: OrderRequest) -> LegExecutionResult {
        let start = Instant::now();

        if self.should_inject_failure(leg_index, req.is_rollback) {
            return LegExecutionResult {
                leg_index,
                exchange: req.exchange,
                symbol: req.symbol,
                instrument: req.instrument,
                side: req.side,
                requested_qty: req.quantity,
                filled_qty: Decimal::ZERO,
                avg_fill_price: Decimal::ZERO,
                fee_usd: Decimal::ZERO,
                success: false,
                is_rollback: req.is_rollback,
                exchange_order_id: None,
                error: Some("Exchange IOC liquidity rejected / simulated leg timeout".to_string()),
                latency_us: start.elapsed().as_micros() as u64 + 180,
            };
        }

        let Some(book) = self
            .store
            .get_book(req.exchange, &req.symbol, req.instrument)
        else {
            return LegExecutionResult {
                leg_index,
                exchange: req.exchange,
                symbol: req.symbol,
                instrument: req.instrument,
                side: req.side,
                requested_qty: req.quantity,
                filled_qty: Decimal::ZERO,
                avg_fill_price: Decimal::ZERO,
                fee_usd: Decimal::ZERO,
                success: false,
                is_rollback: req.is_rollback,
                exchange_order_id: None,
                error: Some("No active orderbook snapshot for venue/symbol".to_string()),
                latency_us: start.elapsed().as_micros() as u64,
            };
        };

        let fill_opt = match req.side {
            Side::Buy => book.vwap_buy_base(req.quantity),
            Side::Sell => book.vwap_sell_base(req.quantity),
        };

        let Some(fill) = fill_opt else {
            return LegExecutionResult {
                leg_index,
                exchange: req.exchange,
                symbol: req.symbol,
                instrument: req.instrument,
                side: req.side,
                requested_qty: req.quantity,
                filled_qty: Decimal::ZERO,
                avg_fill_price: Decimal::ZERO,
                fee_usd: Decimal::ZERO,
                success: false,
                is_rollback: req.is_rollback,
                exchange_order_id: None,
                error: Some(
                    "Insufficient L2 orderbook depth to fill requested quantity".to_string(),
                ),
                latency_us: start.elapsed().as_micros() as u64,
            };
        };

        let fee_rate = self.exchanges.taker_fee_rate(req.exchange, req.instrument);
        let quote_notional_usd = self.store.quote_to_usd(&req.symbol, fill.quote_qty);
        let fee_usd = (quote_notional_usd * fee_rate).round_dp(6);

        self.portfolio.apply_fill(
            req.exchange,
            &req.symbol,
            req.instrument,
            req.side,
            fill.base_qty,
            fill.avg_price,
            fee_usd,
        );

        let sim_network_us = if req.is_rollback { 240 } else { 145 };
        LegExecutionResult {
            leg_index,
            exchange: req.exchange,
            symbol: req.symbol,
            instrument: req.instrument,
            side: req.side,
            requested_qty: req.quantity,
            filled_qty: fill.base_qty.round_dp(6),
            avg_fill_price: fill.avg_price.round_dp(6),
            fee_usd,
            success: true,
            is_rollback: req.is_rollback,
            exchange_order_id: Some(format!("paper-{}", &Uuid::new_v4().to_string()[..8])),
            error: None,
            latency_us: start.elapsed().as_micros() as u64 + sim_network_us,
        }
    }
}
