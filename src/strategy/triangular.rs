use rust_decimal::Decimal;
use rust_decimal_macros::dec;
use uuid::Uuid;

use crate::config::{ExchangesConfig, TriangularCycleConfig, TriangularStrategyConfig};
use crate::market::store::MarketStore;
use crate::strategy::ArbitrageStrategy;
use crate::types::{
    ArbitrageOpportunity, ExchangeId, InstrumentType, PlannedLeg, Side, StrategyKind,
};

pub struct TriangularArbitrageStrategy {
    config: TriangularStrategyConfig,
}

impl TriangularArbitrageStrategy {
    pub fn new(config: TriangularStrategyConfig) -> Self {
        Self { config }
    }

    /// Forward cycle: Quote (USDT) -> Buy A/USDT -> Buy B/A -> Sell B/USDT -> Quote (USDT)
    fn evaluate_forward(
        &self,
        ex: ExchangeId,
        cycle: &TriangularCycleConfig,
        store: &MarketStore,
        fee_rate: Decimal,
        fee_bps: Decimal,
        now_ms: i64,
    ) -> Option<ArbitrageOpportunity> {
        let q0 = self.config.target_notional_usd;
        let book1 = store.get_book(ex, &cycle.leg1_symbol, InstrumentType::Spot)?;
        let book2 = store.get_book(ex, &cycle.leg2_symbol, InstrumentType::Spot)?;
        let book3 = store.get_book(ex, &cycle.leg3_symbol, InstrumentType::Spot)?;

        // Leg 1: Spend Q0 USDT to buy intermediate A (e.g. BTC/USDT)
        let fill1 = book1.vwap_buy_by_quote(q0)?;
        let net_a = fill1.base_qty * (dec!(1) - fee_rate);

        // Leg 2: Spend net_a of A (quote of B/A, e.g. ETH/BTC) to buy intermediate B
        let fill2 = book2.vwap_buy_by_quote(net_a)?;
        let net_b = fill2.base_qty * (dec!(1) - fee_rate);

        // Leg 3: Sell net_b of B on B/USDT (e.g. ETH/USDT)
        let fill3 = book3.vwap_sell_base(net_b)?;
        let q_final = fill3.quote_qty * (dec!(1) - fee_rate);

        // Gross final without fees for reporting
        let q_gross = fill1.base_qty * (dec!(1) / fill2.avg_price) * fill3.avg_price;
        let gross_edge_bps = ((q_gross - q0) / q0) * dec!(10000);
        let net_profit_usd = q_final - q0;
        let net_edge_bps = (net_profit_usd / q0) * dec!(10000);
        let total_fees_bps = fee_bps * dec!(3);

        if net_edge_bps < self.config.min_net_profit_bps || net_profit_usd <= Decimal::ZERO {
            return None;
        }

        let route_key = format!("tri:{}:{}:fwd", ex.as_str(), cycle.name);
        let summary = format!(
            "{} [{} -> {} -> {} -> {}] +{:.2} bps net (${:.2})",
            ex,
            cycle.quote_asset,
            cycle.intermediate_a,
            cycle.intermediate_b,
            cycle.quote_asset,
            net_edge_bps,
            net_profit_usd
        );

        Some(ArbitrageOpportunity {
            id: Uuid::new_v4(),
            strategy: StrategyKind::Triangular,
            route_key,
            summary,
            gross_edge_bps: gross_edge_bps.round_dp(2),
            estimated_fees_bps: total_fees_bps.round_dp(2),
            net_edge_bps: net_edge_bps.round_dp(2),
            notional_usd: q0.round_dp(2),
            expected_profit_usd: net_profit_usd.round_dp(4),
            annualized_yield_pct: None,
            legs: vec![
                PlannedLeg {
                    leg_index: 0,
                    exchange: ex,
                    symbol: cycle.leg1_symbol.clone(),
                    instrument: InstrumentType::Spot,
                    side: Side::Buy,
                    expected_price: fill1.avg_price.round_dp(6),
                    quantity: fill1.base_qty.round_dp(6),
                },
                PlannedLeg {
                    leg_index: 1,
                    exchange: ex,
                    symbol: cycle.leg2_symbol.clone(),
                    instrument: InstrumentType::Spot,
                    side: Side::Buy,
                    expected_price: fill2.avg_price.round_dp(6),
                    quantity: fill2.base_qty.round_dp(6),
                },
                PlannedLeg {
                    leg_index: 2,
                    exchange: ex,
                    symbol: cycle.leg3_symbol.clone(),
                    instrument: InstrumentType::Spot,
                    side: Side::Sell,
                    expected_price: fill3.avg_price.round_dp(6),
                    quantity: net_b.round_dp(6),
                },
            ],
            detected_at_ms: now_ms,
        })
    }

    /// Reverse cycle: Quote (USDT) -> Buy B/USDT -> Sell B/A -> Sell A/USDT -> Quote (USDT)
    fn evaluate_reverse(
        &self,
        ex: ExchangeId,
        cycle: &TriangularCycleConfig,
        store: &MarketStore,
        fee_rate: Decimal,
        fee_bps: Decimal,
        now_ms: i64,
    ) -> Option<ArbitrageOpportunity> {
        let q0 = self.config.target_notional_usd;
        let book1 = store.get_book(ex, &cycle.leg1_symbol, InstrumentType::Spot)?;
        let book2 = store.get_book(ex, &cycle.leg2_symbol, InstrumentType::Spot)?;
        let book3 = store.get_book(ex, &cycle.leg3_symbol, InstrumentType::Spot)?;

        // Leg 1: Spend Q0 USDT to buy B on B/USDT (leg3_symbol)
        let fill1 = book3.vwap_buy_by_quote(q0)?;
        let net_b = fill1.base_qty * (dec!(1) - fee_rate);

        // Leg 2: Sell net_b of B on B/A (leg2_symbol) to receive A
        let fill2 = book2.vwap_sell_base(net_b)?;
        let net_a = fill2.quote_qty * (dec!(1) - fee_rate);

        // Leg 3: Sell net_a of A on A/USDT (leg1_symbol) to receive USDT
        let fill3 = book1.vwap_sell_base(net_a)?;
        let q_final = fill3.quote_qty * (dec!(1) - fee_rate);

        let q_gross = fill1.base_qty * fill2.avg_price * fill3.avg_price;
        let gross_edge_bps = ((q_gross - q0) / q0) * dec!(10000);
        let net_profit_usd = q_final - q0;
        let net_edge_bps = (net_profit_usd / q0) * dec!(10000);
        let total_fees_bps = fee_bps * dec!(3);

        if net_edge_bps < self.config.min_net_profit_bps || net_profit_usd <= Decimal::ZERO {
            return None;
        }

        let route_key = format!("tri:{}:{}:rev", ex.as_str(), cycle.name);
        let summary = format!(
            "{} [{} -> {} -> {} -> {}] +{:.2} bps net (${:.2})",
            ex,
            cycle.quote_asset,
            cycle.intermediate_b,
            cycle.intermediate_a,
            cycle.quote_asset,
            net_edge_bps,
            net_profit_usd
        );

        Some(ArbitrageOpportunity {
            id: Uuid::new_v4(),
            strategy: StrategyKind::Triangular,
            route_key,
            summary,
            gross_edge_bps: gross_edge_bps.round_dp(2),
            estimated_fees_bps: total_fees_bps.round_dp(2),
            net_edge_bps: net_edge_bps.round_dp(2),
            notional_usd: q0.round_dp(2),
            expected_profit_usd: net_profit_usd.round_dp(4),
            annualized_yield_pct: None,
            legs: vec![
                PlannedLeg {
                    leg_index: 0,
                    exchange: ex,
                    symbol: cycle.leg3_symbol.clone(),
                    instrument: InstrumentType::Spot,
                    side: Side::Buy,
                    expected_price: fill1.avg_price.round_dp(6),
                    quantity: fill1.base_qty.round_dp(6),
                },
                PlannedLeg {
                    leg_index: 1,
                    exchange: ex,
                    symbol: cycle.leg2_symbol.clone(),
                    instrument: InstrumentType::Spot,
                    side: Side::Sell,
                    expected_price: fill2.avg_price.round_dp(6),
                    quantity: net_b.round_dp(6),
                },
                PlannedLeg {
                    leg_index: 2,
                    exchange: ex,
                    symbol: cycle.leg1_symbol.clone(),
                    instrument: InstrumentType::Spot,
                    side: Side::Sell,
                    expected_price: fill3.avg_price.round_dp(6),
                    quantity: net_a.round_dp(6),
                },
            ],
            detected_at_ms: now_ms,
        })
    }
}

impl ArbitrageStrategy for TriangularArbitrageStrategy {
    fn kind(&self) -> StrategyKind {
        StrategyKind::Triangular
    }

    fn evaluate(
        &self,
        store: &MarketStore,
        exchanges: &ExchangesConfig,
        now_ms: i64,
    ) -> Vec<ArbitrageOpportunity> {
        let mut opportunities = Vec::new();
        if self.config.target_notional_usd <= Decimal::ZERO {
            return opportunities;
        }

        for ex in exchanges.enabled_exchanges() {
            let fee_rate = exchanges.taker_fee_rate(ex, InstrumentType::Spot);
            let fee_bps = exchanges.get(ex).taker_fee_bps;

            for cycle in &self.config.cycles {
                if let Some(fwd) =
                    self.evaluate_forward(ex, cycle, store, fee_rate, fee_bps, now_ms)
                {
                    opportunities.push(fwd);
                }
                if let Some(rev) =
                    self.evaluate_reverse(ex, cycle, store, fee_rate, fee_bps, now_ms)
                {
                    opportunities.push(rev);
                }
            }
        }

        opportunities.sort_by_key(|a| std::cmp::Reverse(a.net_edge_bps));
        opportunities
    }
}
