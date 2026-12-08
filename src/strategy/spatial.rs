use rust_decimal::Decimal;
use rust_decimal_macros::dec;
use uuid::Uuid;

use crate::config::{ExchangesConfig, SpatialStrategyConfig, SystemConfig};
use crate::market::store::MarketStore;
use crate::strategy::ArbitrageStrategy;
use crate::types::{ArbitrageOpportunity, InstrumentType, PlannedLeg, Side, StrategyKind};

#[derive(Default)]
pub struct SpatialArbitrageStrategy {
    override_cfg: Option<SpatialStrategyConfig>,
}

impl SpatialArbitrageStrategy {
    pub fn new(config: SpatialStrategyConfig) -> Self {
        Self {
            override_cfg: Some(config),
        }
    }

    pub fn dynamic() -> Self {
        Self { override_cfg: None }
    }

    pub fn evaluate_with_config(
        cfg: &SpatialStrategyConfig,
        store: &MarketStore,
        exchanges: &ExchangesConfig,
        now_ms: i64,
    ) -> Vec<ArbitrageOpportunity> {
        let mut opportunities = Vec::new();
        let active_exchanges = exchanges.enabled_exchanges();
        if active_exchanges.len() < 2 {
            return opportunities;
        }

        let target_quote = cfg.target_notional_usd;
        if target_quote <= Decimal::ZERO {
            return opportunities;
        }

        for symbol in &cfg.symbols {
            for &buy_ex in &active_exchanges {
                let Some(buy_book) = store.get_book(buy_ex, symbol, InstrumentType::Spot) else {
                    continue;
                };
                let Some(best_ask) = buy_book.best_ask() else {
                    continue;
                };

                for &sell_ex in &active_exchanges {
                    if buy_ex == sell_ex {
                        continue;
                    }
                    let Some(sell_book) = store.get_book(sell_ex, symbol, InstrumentType::Spot)
                    else {
                        continue;
                    };
                    let Some(best_bid) = sell_book.best_bid() else {
                        continue;
                    };

                    if best_bid.price <= best_ask.price {
                        continue;
                    }

                    let Some(buy_fill) = buy_book.vwap_buy_by_quote(target_quote) else {
                        continue;
                    };
                    let base_qty = buy_fill.base_qty.round_dp(6);
                    if base_qty <= Decimal::ZERO {
                        continue;
                    }
                    let Some(sell_fill) = sell_book.vwap_sell_base(base_qty) else {
                        continue;
                    };

                    let actual_buy_quote = base_qty * buy_fill.avg_price;
                    if actual_buy_quote <= Decimal::ZERO {
                        continue;
                    }

                    let buy_fee_rate = exchanges.taker_fee_rate(buy_ex, InstrumentType::Spot);
                    let sell_fee_rate = exchanges.taker_fee_rate(sell_ex, InstrumentType::Spot);

                    let buy_fee_usd = actual_buy_quote * buy_fee_rate;
                    let sell_fee_usd = sell_fill.quote_qty * sell_fee_rate;
                    let slippage_reserve_usd =
                        actual_buy_quote * (cfg.slippage_buffer_bps / dec!(10000));

                    let gross_profit_usd = sell_fill.quote_qty - actual_buy_quote;
                    let total_fees_usd = buy_fee_usd + sell_fee_usd;
                    let net_profit_usd = gross_profit_usd - total_fees_usd - slippage_reserve_usd;

                    let gross_edge_bps = (gross_profit_usd / actual_buy_quote) * dec!(10000);
                    let fees_bps =
                        ((total_fees_usd + slippage_reserve_usd) / actual_buy_quote) * dec!(10000);
                    let net_edge_bps = (net_profit_usd / actual_buy_quote) * dec!(10000);

                    if net_edge_bps >= cfg.min_net_spread_bps && net_profit_usd > Decimal::ZERO {
                        let route_key = format!(
                            "spatial:{}:{}:{}",
                            symbol,
                            buy_ex.as_str(),
                            sell_ex.as_str()
                        );
                        let summary = format!(
                            "{} Buy {} @ {} -> Sell {} @ {} (+{:.2} bps net)",
                            symbol,
                            buy_ex,
                            buy_fill.avg_price.round_dp(2),
                            sell_ex,
                            sell_fill.avg_price.round_dp(2),
                            net_edge_bps
                        );

                        opportunities.push(ArbitrageOpportunity {
                            id: Uuid::new_v4(),
                            strategy: StrategyKind::Spatial,
                            route_key,
                            summary,
                            gross_edge_bps: gross_edge_bps.round_dp(2),
                            estimated_fees_bps: fees_bps.round_dp(2),
                            net_edge_bps: net_edge_bps.round_dp(2),
                            notional_usd: actual_buy_quote.round_dp(2),
                            expected_profit_usd: net_profit_usd.round_dp(4),
                            annualized_yield_pct: None,
                            legs: vec![
                                PlannedLeg {
                                    leg_index: 0,
                                    exchange: buy_ex,
                                    symbol: symbol.clone(),
                                    instrument: InstrumentType::Spot,
                                    side: Side::Buy,
                                    expected_price: buy_fill.avg_price.round_dp(6),
                                    quantity: base_qty,
                                },
                                PlannedLeg {
                                    leg_index: 1,
                                    exchange: sell_ex,
                                    symbol: symbol.clone(),
                                    instrument: InstrumentType::Spot,
                                    side: Side::Sell,
                                    expected_price: sell_fill.avg_price.round_dp(6),
                                    quantity: base_qty,
                                },
                            ],
                            detected_at_ms: now_ms,
                        });
                    }
                }
            }
        }

        opportunities.sort_by_key(|a| std::cmp::Reverse(a.net_edge_bps));
        opportunities
    }

    pub fn evaluate(
        &self,
        store: &MarketStore,
        exchanges: &ExchangesConfig,
        now_ms: i64,
    ) -> Vec<ArbitrageOpportunity> {
        let fallback = SystemConfig::default().strategies.spatial;
        let cfg = self.override_cfg.as_ref().unwrap_or(&fallback);
        Self::evaluate_with_config(cfg, store, exchanges, now_ms)
    }
}

impl ArbitrageStrategy for SpatialArbitrageStrategy {
    fn kind(&self) -> StrategyKind {
        StrategyKind::Spatial
    }

    fn evaluate_dynamic(
        &self,
        store: &MarketStore,
        sys_cfg: &SystemConfig,
        now_ms: i64,
    ) -> Vec<ArbitrageOpportunity> {
        let cfg = self
            .override_cfg
            .as_ref()
            .unwrap_or(&sys_cfg.strategies.spatial);
        Self::evaluate_with_config(cfg, store, &sys_cfg.exchanges, now_ms)
    }
}
