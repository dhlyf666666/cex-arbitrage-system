use std::collections::HashMap;
use std::sync::Arc;

use chrono::Utc;
use parking_lot::RwLock;
use rust_decimal::Decimal;
use rust_decimal_macros::dec;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::execution::portfolio::AccountPortfolio;
use crate::execution::ExchangeExecutor;
use crate::market::store::MarketStore;
use crate::persistence::SqliteStore;
use crate::types::{
    split_symbol, ExchangeId, ExecutionReport, InstrumentType, OrderRequest, OrderType, Side,
    StrategyKind,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PositionStatus {
    Open,
    Closed,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HedgedPosition {
    pub id: Uuid,
    pub exchange: ExchangeId,
    pub symbol: String,
    pub status: PositionStatus,
    pub base_qty: Decimal,
    pub notional_usd: Decimal,
    pub entry_spot_price: Decimal,
    pub entry_perp_price: Decimal,
    pub entry_basis_bps: Decimal,
    pub current_spot_price: Decimal,
    pub current_perp_price: Decimal,
    pub current_basis_bps: Decimal,
    pub current_apr_pct: Decimal,
    pub unrealized_basis_pnl_usd: Decimal,
    pub accrued_funding_usd: Decimal,
    pub funding_settlements_count: u32,
    pub total_fees_usd: Decimal,
    pub net_pnl_usd: Decimal,
    pub opened_at_ms: i64,
    pub closed_at_ms: Option<i64>,
    pub close_reason: Option<String>,
}

#[derive(Clone)]
pub struct PositionManager {
    positions: Arc<RwLock<Vec<HedgedPosition>>>,
    db: SqliteStore,
}

impl PositionManager {
    pub fn new(db: SqliteStore) -> Self {
        let loaded = db.load_positions(100).unwrap_or_default();
        Self {
            positions: Arc::new(RwLock::new(loaded)),
            db,
        }
    }

    pub fn open_count(&self) -> usize {
        self.positions
            .read()
            .iter()
            .filter(|p| p.status == PositionStatus::Open)
            .count()
    }

    pub fn has_open_position(&self, exchange: ExchangeId, symbol: &str) -> bool {
        self.positions.read().iter().any(|p| {
            p.status == PositionStatus::Open && p.exchange == exchange && p.symbol == symbol
        })
    }

    pub fn record_funding_entry(&self, report: &ExecutionReport, apr_pct: Decimal) {
        if report.strategy != StrategyKind::FundingRate || report.leg_results.len() < 2 {
            return;
        }
        let spot_leg = &report.leg_results[0];
        let perp_leg = &report.leg_results[1];
        if !spot_leg.success || !perp_leg.success {
            return;
        }

        let qty = spot_leg.filled_qty.min(perp_leg.filled_qty);
        if qty <= Decimal::ZERO || spot_leg.avg_fill_price <= Decimal::ZERO {
            return;
        }

        let entry_basis_bps = ((perp_leg.avg_fill_price - spot_leg.avg_fill_price)
            / spot_leg.avg_fill_price)
            * dec!(10000);
        let fees = spot_leg.fee_usd + perp_leg.fee_usd;

        // If an open position already exists on the same exchange & symbol, merge into it
        let mut guard = self.positions.write();
        if let Some(existing) = guard.iter_mut().find(|p| {
            p.status == PositionStatus::Open
                && p.exchange == spot_leg.exchange
                && p.symbol == spot_leg.symbol
        }) {
            let total_qty = existing.base_qty + qty;
            existing.entry_spot_price = ((existing.entry_spot_price * existing.base_qty)
                + (spot_leg.avg_fill_price * qty))
                / total_qty;
            existing.entry_perp_price = ((existing.entry_perp_price * existing.base_qty)
                + (perp_leg.avg_fill_price * qty))
                / total_qty;
            existing.base_qty = total_qty.round_dp(6);
            existing.notional_usd = (existing.notional_usd + report.notional_usd).round_dp(2);
            existing.total_fees_usd = (existing.total_fees_usd + fees).round_dp(4);
            let _ = self.db.upsert_position(existing);
            return;
        }

        let pos = HedgedPosition {
            id: Uuid::new_v4(),
            exchange: spot_leg.exchange,
            symbol: spot_leg.symbol.clone(),
            status: PositionStatus::Open,
            base_qty: qty.round_dp(6),
            notional_usd: report.notional_usd,
            entry_spot_price: spot_leg.avg_fill_price,
            entry_perp_price: perp_leg.avg_fill_price,
            entry_basis_bps: entry_basis_bps.round_dp(2),
            current_spot_price: spot_leg.avg_fill_price,
            current_perp_price: perp_leg.avg_fill_price,
            current_basis_bps: entry_basis_bps.round_dp(2),
            current_apr_pct: apr_pct.round_dp(2),
            unrealized_basis_pnl_usd: Decimal::ZERO,
            accrued_funding_usd: Decimal::ZERO,
            funding_settlements_count: 0,
            total_fees_usd: fees.round_dp(4),
            net_pnl_usd: (-fees).round_dp(4),
            opened_at_ms: report.timestamp_ms,
            closed_at_ms: None,
            close_reason: None,
        };

        let _ = self.db.upsert_position(&pos);
        guard.insert(0, pos);
    }

    /// Updates live mark-to-market basis PnL & current funding APR across all open positions.
    /// Returns IDs of positions whose APR fell below `auto_exit_apr_pct`.
    pub fn mark_to_market(&self, store: &MarketStore, auto_exit_apr_pct: Decimal) -> Vec<Uuid> {
        let mut to_close = Vec::new();
        let now_ms = Utc::now().timestamp_millis();
        let mut guard = self.positions.write();

        for pos in guard.iter_mut() {
            if pos.status != PositionStatus::Open {
                continue;
            }

            if let Some(spot_book) = store.get_book(pos.exchange, &pos.symbol, InstrumentType::Spot)
            {
                if let Some(bid) = spot_book.best_bid() {
                    pos.current_spot_price = bid.price;
                }
            }
            if let Some(perp_book) = store.get_book(pos.exchange, &pos.symbol, InstrumentType::Perp)
            {
                if let Some(ask) = perp_book.best_ask() {
                    pos.current_perp_price = ask.price;
                }
            }
            if let Some(ft) = store.get_funding(pos.exchange, &pos.symbol) {
                pos.current_apr_pct = ft.annualized_yield_pct().round_dp(2);
            }

            if pos.current_spot_price > Decimal::ZERO {
                pos.current_basis_bps = (((pos.current_perp_price - pos.current_spot_price)
                    / pos.current_spot_price)
                    * dec!(10000))
                .round_dp(2);
            }

            // Long Spot PnL + Short Perp PnL
            let spot_leg_pnl = (pos.current_spot_price - pos.entry_spot_price) * pos.base_qty;
            let perp_leg_pnl = (pos.entry_perp_price - pos.current_perp_price) * pos.base_qty;
            pos.unrealized_basis_pnl_usd = (spot_leg_pnl + perp_leg_pnl).round_dp(4);
            pos.net_pnl_usd = (pos.unrealized_basis_pnl_usd + pos.accrued_funding_usd
                - pos.total_fees_usd)
                .round_dp(4);

            // Auto-exit check after minimum 10s holding window if funding yield collapses
            if (now_ms - pos.opened_at_ms) > 10_000 && pos.current_apr_pct < auto_exit_apr_pct {
                to_close.push(pos.id);
            }
        }

        to_close
    }

    /// Simulates or settles an 8-hour funding interval across all open Spot-Perp positions.
    pub fn settle_funding_interval(
        &self,
        store: &MarketStore,
        portfolio: &AccountPortfolio,
    ) -> Decimal {
        let mut total_collected = Decimal::ZERO;
        let mut guard = self.positions.write();

        for pos in guard.iter_mut() {
            if pos.status != PositionStatus::Open {
                continue;
            }
            let rate = store
                .get_funding(pos.exchange, &pos.symbol)
                .map(|f| f.funding_rate)
                .unwrap_or(dec!(0.0003));
            let mark = pos.current_perp_price.max(pos.entry_perp_price);
            // Short Perp receives positive funding, pays negative funding
            let payout = (pos.base_qty * mark * rate).round_dp(4);

            pos.accrued_funding_usd = (pos.accrued_funding_usd + payout).round_dp(4);
            pos.funding_settlements_count += 1;
            pos.net_pnl_usd = (pos.unrealized_basis_pnl_usd + pos.accrued_funding_usd
                - pos.total_fees_usd)
                .round_dp(4);

            let cur_usdt = portfolio.spot_balance(pos.exchange, "USDT");
            portfolio.set_spot_balance(
                pos.exchange,
                "USDT",
                (cur_usdt + payout).max(Decimal::ZERO),
            );
            total_collected += payout;
            let _ = self.db.upsert_position(pos);
        }

        total_collected.round_dp(4)
    }

    /// Atomically unwinds an open Spot-Perp HedgedPosition (`Sell Spot + Buy Perp`).
    pub async fn close_position(
        &self,
        position_id: Uuid,
        executor: Arc<dyn ExchangeExecutor>,
        reason: impl Into<String>,
    ) -> anyhow::Result<HedgedPosition> {
        let snapshot = {
            let guard = self.positions.read();
            guard
                .iter()
                .find(|p| p.id == position_id && p.status == PositionStatus::Open)
                .cloned()
        };

        let Some(mut pos) = snapshot else {
            anyhow::bail!("Open hedged position {} not found", position_id);
        };

        let sell_spot_req = OrderRequest {
            client_order_id: format!("close-spot-{}", &Uuid::new_v4().to_string()[..8]),
            exchange: pos.exchange,
            symbol: pos.symbol.clone(),
            instrument: InstrumentType::Spot,
            side: Side::Sell,
            order_type: OrderType::Market,
            quantity: pos.base_qty,
            limit_price: Some(pos.current_spot_price),
            is_rollback: false,
        };

        let cover_perp_req = OrderRequest {
            client_order_id: format!("close-perp-{}", &Uuid::new_v4().to_string()[..8]),
            exchange: pos.exchange,
            symbol: pos.symbol.clone(),
            instrument: InstrumentType::Perp,
            side: Side::Buy,
            order_type: OrderType::Market,
            quantity: pos.base_qty,
            limit_price: Some(pos.current_perp_price),
            is_rollback: false,
        };

        let (spot_res, perp_res) = tokio::join!(
            executor.execute_order(0, sell_spot_req),
            executor.execute_order(1, cover_perp_req),
        );

        if !spot_res.success || !perp_res.success {
            anyhow::bail!(
                "Dual-leg position unwind failed (spot_ok={}, perp_ok={})",
                spot_res.success,
                perp_res.success
            );
        }

        let exit_spot_px = spot_res.avg_fill_price;
        let exit_perp_px = perp_res.avg_fill_price;
        let exit_fees = spot_res.fee_usd + perp_res.fee_usd;

        let final_basis_pnl = ((exit_spot_px - pos.entry_spot_price)
            + (pos.entry_perp_price - exit_perp_px))
            * pos.base_qty;

        pos.current_spot_price = exit_spot_px;
        pos.current_perp_price = exit_perp_px;
        pos.unrealized_basis_pnl_usd = final_basis_pnl.round_dp(4);
        pos.total_fees_usd = (pos.total_fees_usd + exit_fees).round_dp(4);
        pos.net_pnl_usd = (pos.unrealized_basis_pnl_usd + pos.accrued_funding_usd
            - pos.total_fees_usd)
            .round_dp(4);
        pos.status = PositionStatus::Closed;
        pos.closed_at_ms = Some(Utc::now().timestamp_millis());
        pos.close_reason = Some(reason.into());

        {
            let mut guard = self.positions.write();
            if let Some(slot) = guard.iter_mut().find(|p| p.id == position_id) {
                *slot = pos.clone();
            }
        }
        let _ = self.db.upsert_position(&pos);

        Ok(pos)
    }

    pub fn all_positions(&self) -> Vec<HedgedPosition> {
        self.positions.read().clone()
    }

    pub fn clear_all(&self) {
        self.positions.write().clear();
    }
}

// --- Cross-Exchange Inventory Skew & Rebalancing Planner ---

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AssetSkewRow {
    pub asset: String,
    pub total_amount: Decimal,
    pub total_usd_value: Decimal,
    pub venue_shares_pct: HashMap<ExchangeId, Decimal>,
    pub venue_amounts: HashMap<ExchangeId, Decimal>,
    pub max_venue_share_pct: Decimal,
    pub status: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RebalanceTransferPlan {
    pub asset: String,
    pub from_exchange: ExchangeId,
    pub to_exchange: ExchangeId,
    pub transfer_amount: Decimal,
    pub estimated_usd_value: Decimal,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InventorySkewReport {
    pub assets: Vec<AssetSkewRow>,
    pub recommendations: Vec<RebalanceTransferPlan>,
    pub has_high_skew: bool,
}

pub struct InventoryRebalancer;

impl InventoryRebalancer {
    pub fn analyze(
        portfolio: &AccountPortfolio,
        store: &MarketStore,
        enabled_exchanges: &[ExchangeId],
        max_skew_pct: Decimal,
    ) -> InventorySkewReport {
        let mut assets_out = Vec::new();
        let mut recs = Vec::new();
        let mut has_high_skew = false;

        if enabled_exchanges.len() < 2 {
            return InventorySkewReport {
                assets: assets_out,
                recommendations: recs,
                has_high_skew,
            };
        }

        let target_share_pct = dec!(100) / Decimal::from(enabled_exchanges.len() as u64);

        for asset in ["USDT", "BTC", "ETH", "SOL"] {
            let mut total = Decimal::ZERO;
            let mut amounts = HashMap::new();
            for &ex in enabled_exchanges {
                let bal = portfolio.spot_balance(ex, asset);
                amounts.insert(ex, bal.round_dp(4));
                total += bal;
            }

            let px = store.estimate_usd_price(asset).unwrap_or(Decimal::ZERO);
            let total_usd = (total * px).round_dp(2);

            let mut shares = HashMap::new();
            let mut max_share = Decimal::ZERO;
            let mut richest_ex = enabled_exchanges[0];
            let mut poorest_ex = enabled_exchanges[0];
            let mut min_share = dec!(100);

            for &ex in enabled_exchanges {
                let bal = amounts.get(&ex).copied().unwrap_or(Decimal::ZERO);
                let pct = if total > Decimal::ZERO {
                    ((bal / total) * dec!(100)).round_dp(1)
                } else {
                    target_share_pct.round_dp(1)
                };
                shares.insert(ex, pct);
                if pct > max_share {
                    max_share = pct;
                    richest_ex = ex;
                }
                if pct < min_share {
                    min_share = pct;
                    poorest_ex = ex;
                }
            }

            let status = if max_share >= max_skew_pct {
                has_high_skew = true;
                "CRITICAL_SKEW".to_string()
            } else if max_share >= target_share_pct + dec!(15.0) {
                "ELEVATED_SKEW".to_string()
            } else {
                "BALANCED".to_string()
            };

            if max_share >= target_share_pct + dec!(15.0)
                && richest_ex != poorest_ex
                && total > Decimal::ZERO
            {
                let target_amt = total / Decimal::from(enabled_exchanges.len() as u64);
                let rich_amt = amounts.get(&richest_ex).copied().unwrap_or(Decimal::ZERO);
                let transfer_amt = ((rich_amt - target_amt) * dec!(0.75)).round_dp(4);
                let usd_val = (transfer_amt * px).round_dp(2);
                if usd_val >= dec!(100) {
                    recs.push(RebalanceTransferPlan {
                        asset: asset.to_string(),
                        from_exchange: richest_ex,
                        to_exchange: poorest_ex,
                        transfer_amount: transfer_amt,
                        estimated_usd_value: usd_val,
                        reason: format!(
                            "{} holds {}% of {} while {} holds {}% (target ~{:.1}%)",
                            richest_ex, max_share, asset, poorest_ex, min_share, target_share_pct
                        ),
                    });
                }
            }

            assets_out.push(AssetSkewRow {
                asset: asset.to_string(),
                total_amount: total.round_dp(4),
                total_usd_value: total_usd,
                venue_shares_pct: shares,
                venue_amounts: amounts,
                max_venue_share_pct: max_share,
                status,
            });
        }

        InventorySkewReport {
            assets: assets_out,
            recommendations: recs,
            has_high_skew,
        }
    }

    /// Computes dynamic spread threshold adjustment (bps) for a spatial route `Buy on buy_ex -> Sell on sell_ex`.
    /// Returns a NEGATIVE adjustment (lowering required edge to encourage natural inventory rebalancing)
    /// when `buy_ex` has surplus quote (`USDT`) and `sell_ex` has surplus base asset,
    /// or a POSITIVE adjustment (raising required edge) when the route worsens existing skew.
    pub fn route_skew_threshold_adjustment_bps(
        portfolio: &AccountPortfolio,
        buy_ex: ExchangeId,
        sell_ex: ExchangeId,
        symbol: &str,
        max_bias_bps: Decimal,
    ) -> Decimal {
        if max_bias_bps <= Decimal::ZERO {
            return Decimal::ZERO;
        }
        let Some((base, quote)) = split_symbol(symbol) else {
            return Decimal::ZERO;
        };

        let buy_quote = portfolio.spot_balance(buy_ex, quote);
        let sell_quote = portfolio.spot_balance(sell_ex, quote);
        let quote_sum = buy_quote + sell_quote;

        let buy_base = portfolio.spot_balance(buy_ex, base);
        let sell_base = portfolio.spot_balance(sell_ex, base);
        let base_sum = buy_base + sell_base;

        if quote_sum <= Decimal::ZERO || base_sum <= Decimal::ZERO {
            return Decimal::ZERO;
        }

        // Ratio in [-1.0, +1.0]: positive means buy_ex has more USDT and sell_ex has more Base -> ideal rebalancing direction!
        let quote_advantage = (buy_quote - sell_quote) / quote_sum;
        let base_advantage = (sell_base - buy_base) / base_sum;
        let rebalance_score = (quote_advantage + base_advantage) / dec!(2);

        // Positive rebalance_score -> negative threshold adjustment (easier to trigger)
        (-rebalance_score * max_bias_bps).round_dp(2)
    }

    /// Executes a simulated internal inventory rebalance transfer between two venues in Paper mode.
    pub fn execute_paper_rebalance(
        portfolio: &AccountPortfolio,
        from: ExchangeId,
        to: ExchangeId,
        asset: &str,
        amount: Decimal,
    ) -> anyhow::Result<()> {
        if from == to || amount <= Decimal::ZERO {
            anyhow::bail!("Invalid rebalance transfer parameters");
        }
        let avail = portfolio.spot_balance(from, asset);
        if avail < amount {
            anyhow::bail!(
                "Insufficient {} on {} (available: {}, requested: {})",
                asset,
                from,
                avail,
                amount
            );
        }
        let dst = portfolio.spot_balance(to, asset);
        portfolio.set_spot_balance(from, asset, avail - amount);
        portfolio.set_spot_balance(to, asset, dst + amount);
        Ok(())
    }
}
