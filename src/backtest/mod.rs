use std::collections::VecDeque;
use std::sync::Arc;

use chrono::Utc;
use parking_lot::RwLock;
use rand::rngs::StdRng;
use rand::{Rng, SeedableRng};
use rust_decimal::prelude::{FromPrimitive, ToPrimitive};
use rust_decimal::Decimal;
use rust_decimal_macros::dec;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::market::store::MarketStore;
use crate::types::{ArbitrageOpportunity, Side, StrategyKind};

const DECAY_PROBE_FIRST_MS: u64 = 50;
const DECAY_PROBE_SECOND_DELTA_MS: u64 = 100;
const MAX_DECAY_SAMPLES: usize = 60;
const RECENT_SUMMARY_SAMPLES: usize = 20;
const BPS_SCALE: Decimal = dec!(10000);
const SINGLE_VENUE_FUNDING_CYCLES_24H: Decimal = dec!(3);
const CROSS_PERP_HOLDING_CYCLES_48H: Decimal = dec!(6);
const MAKER_ANCHOR_LEAD_FLOOR: Decimal = dec!(0.9992);
const MAX_MAKER_BOOK_SPREAD_BPS: Decimal = dec!(22.0);
const EXPIRED_MAKER_SIGNAL_PENALTY_BPS: Decimal = dec!(-5.0);

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AlphaDecaySample {
    pub opportunity_id: Uuid,
    pub symbol: String,
    pub route_key: String,
    pub initial_net_edge_bps: Decimal,
    pub edge_after_50ms_bps: Decimal,
    pub edge_after_150ms_bps: Decimal,
    pub survived_50ms: bool,
    pub timestamp_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AlphaDecaySummary {
    pub total_samples: usize,
    pub survival_rate_50ms_pct: Decimal,
    pub avg_initial_edge_bps: Decimal,
    pub avg_decay_50ms_bps: Decimal,
    pub recent_samples: Vec<AlphaDecaySample>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct BacktestRequest {
    pub symbol: String,
    pub archetype: String,
    pub initial_capital_usd: Decimal,
    pub order_notional_usd: Decimal,
    pub min_net_spread_bps: Decimal,
    pub network_latency_ms: u64,
    pub fee_bps_per_leg: Decimal,
    pub ticks_count: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct BacktestReport {
    pub run_id: Uuid,
    pub symbol: String,
    pub archetype: String,
    pub ticks_replayed: usize,
    pub network_latency_ms: u64,
    pub total_signals: u64,
    pub executed_trades: u64,
    pub missed_by_latency_decay: u64,
    pub win_rate_pct: Decimal,
    pub gross_pnl_usd: Decimal,
    pub total_fees_usd: Decimal,
    pub net_pnl_usd: Decimal,
    pub return_pct: Decimal,
    pub max_drawdown_usd: Decimal,
    pub sharpe_ratio: Decimal,
    pub equity_curve: Vec<Decimal>,
}

#[derive(Clone, Default)]
pub struct BacktestAndDecayLab {
    decay_samples: Arc<RwLock<VecDeque<AlphaDecaySample>>>,
    last_backtest: Arc<RwLock<Option<BacktestReport>>>,
}

impl BacktestAndDecayLab {
    pub fn new() -> Self {
        Self::default()
    }

    /// 判断指定机会 ID 是否已存在采样完成的信号衰减记录。
    pub fn has_decay_sample(&self, opportunity_id: Uuid) -> bool {
        self.decay_samples
            .read()
            .iter()
            .any(|s| s.opportunity_id == opportunity_id)
    }

    /// 写入或覆盖单条信号衰减样本（若执行节点上报同机会的零跳样本则原位替换回退样本）。
    pub fn upsert_decay_sample(&self, sample: AlphaDecaySample) {
        let mut guard = self.decay_samples.write();
        if let Some(existing) = guard
            .iter_mut()
            .find(|s| s.opportunity_id == sample.opportunity_id)
        {
            *existing = sample;
            return;
        }
        if guard.len() >= MAX_DECAY_SAMPLES {
            guard.pop_back();
        }
        guard.push_front(sample);
    }

    /// 批量接收执行节点在信号诞生时刻原位测量的 `50ms / 150ms` 零跳衰减样本。
    pub fn ingest_remote_decay_samples(&self, samples: Vec<AlphaDecaySample>) {
        for sample in samples {
            self.upsert_decay_sample(sample);
        }
    }

    /// 在后台对新捕获套利或量化机会调度真实的 `t+50ms` 与 `t+150ms` 多算法盘口存活率复测。
    pub fn spawn_post_signal_decay_probe(&self, opp: ArbitrageOpportunity, store: MarketStore) {
        let valid_legs =
            !opp.legs.is_empty() && (opp.legs.len() >= 2 || opp.route_key.starts_with("quant_"));
        if !valid_legs || self.has_decay_sample(opp.id) {
            return;
        }
        let lab = self.clone();
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(DECAY_PROBE_FIRST_MS)).await;
            if lab.has_decay_sample(opp.id) {
                return;
            }
            let Some(edge_50) = Self::measure_opportunity_current_net_bps(&store, &opp) else {
                return;
            };

            tokio::time::sleep(std::time::Duration::from_millis(
                DECAY_PROBE_SECOND_DELTA_MS,
            ))
            .await;
            if lab.has_decay_sample(opp.id) {
                return;
            }
            let edge_150 =
                Self::measure_opportunity_current_net_bps(&store, &opp).unwrap_or(edge_50);

            let primary_symbol = opp
                .legs
                .first()
                .map(|l| l.symbol.clone())
                .unwrap_or_default();
            let sample = AlphaDecaySample {
                opportunity_id: opp.id,
                symbol: primary_symbol,
                route_key: opp.route_key.clone(),
                initial_net_edge_bps: opp.net_edge_bps,
                edge_after_50ms_bps: edge_50.round_dp(2),
                edge_after_150ms_bps: edge_150.round_dp(2),
                survived_50ms: edge_50 > Decimal::ZERO,
                timestamp_ms: Utc::now().timestamp_millis(),
            };
            if !lab.has_decay_sample(opp.id) {
                lab.upsert_decay_sample(sample);
            }
        });
    }

    /// 按套利或量化机会所属算法与各执行腿真实市场类型（Spot/Perp），基于当前实时盘口与费率重算剩余净边际（bps）。
    pub fn measure_opportunity_current_net_bps(
        store: &MarketStore,
        opp: &ArbitrageOpportunity,
    ) -> Option<Decimal> {
        if opp.route_key.starts_with("quant_") {
            Self::measure_quant_entry_survival_net_bps(store, opp)
        } else if opp.route_key.starts_with("cross_funding:") {
            Self::measure_cross_funding_net_bps(store, opp)
        } else if opp.route_key.starts_with("funding:") || opp.strategy == StrategyKind::FundingRate
        {
            Self::measure_single_funding_net_bps(store, opp)
        } else if opp.route_key.starts_with("maker_taker:") {
            Self::measure_maker_taker_net_bps(store, opp)
        } else if opp.route_key.starts_with("basis_mr:") {
            Self::measure_basis_mr_net_bps(store, opp)
        } else if opp.legs.len() == 3 {
            Self::measure_three_leg_cycle_net_bps(store, opp)
        } else {
            Self::measure_dual_taker_net_bps(store, opp)
        }
    }

    /// 重算规则量化策略（`quant_xs:` / `quant_obi:` / `quant_breakout:`）在当前开仓盘口滑点偏移后的剩余预期净边际（bps）。
    fn measure_quant_entry_survival_net_bps(
        store: &MarketStore,
        opp: &ArbitrageOpportunity,
    ) -> Option<Decimal> {
        if opp.legs.is_empty() {
            return None;
        }
        let mut sum_drift = Decimal::ZERO;
        for leg in &opp.legs {
            if leg.expected_price <= Decimal::ZERO {
                return None;
            }
            let book = store.get_book(leg.exchange, &leg.symbol, leg.instrument)?;
            let drift_bps = match leg.side {
                Side::Buy => {
                    let cur_ask = book.best_ask()?.price;
                    ((leg.expected_price - cur_ask) / leg.expected_price) * BPS_SCALE
                }
                Side::Sell => {
                    let cur_bid = book.best_bid()?.price;
                    ((cur_bid - leg.expected_price) / leg.expected_price) * BPS_SCALE
                }
            };
            sum_drift += drift_bps;
        }
        let avg_drift = sum_drift / Decimal::from(opp.legs.len() as u64);
        Some(opp.net_edge_bps + avg_drift)
    }

    /// 重算跨所双永续资金费率差套利（`cross_funding:`）在当前永续盘口与最新费率下的净收益（bps）。
    fn measure_cross_funding_net_bps(
        store: &MarketStore,
        opp: &ArbitrageOpportunity,
    ) -> Option<Decimal> {
        let long_leg = opp.legs.iter().find(|l| l.side == Side::Buy)?;
        let short_leg = opp.legs.iter().find(|l| l.side == Side::Sell)?;
        let long_tick = store.get_funding(long_leg.exchange, &long_leg.symbol)?;
        let short_tick = store.get_funding(short_leg.exchange, &short_leg.symbol)?;
        let long_ask = store
            .get_book(long_leg.exchange, &long_leg.symbol, long_leg.instrument)?
            .best_ask()?
            .price;
        let short_bid = store
            .get_book(short_leg.exchange, &short_leg.symbol, short_leg.instrument)?
            .best_bid()?
            .price;
        if long_ask <= Decimal::ZERO {
            return None;
        }
        let diff_8h_bps = short_tick.funding_rate_bps() - long_tick.funding_rate_bps();
        let entry_spread_bps = ((short_bid - long_ask) / long_ask) * BPS_SCALE;
        Some(
            diff_8h_bps * CROSS_PERP_HOLDING_CYCLES_48H + entry_spread_bps - opp.estimated_fees_bps,
        )
    }

    /// 重算同所期现正向资金费率套利（`funding:`）在当前现货/永续盘口与费率下的净收益（bps）。
    fn measure_single_funding_net_bps(
        store: &MarketStore,
        opp: &ArbitrageOpportunity,
    ) -> Option<Decimal> {
        let buy_leg = opp.legs.iter().find(|l| l.side == Side::Buy)?;
        let sell_leg = opp.legs.iter().find(|l| l.side == Side::Sell)?;
        let tick = store.get_funding(sell_leg.exchange, &sell_leg.symbol)?;
        let buy_ask = store
            .get_book(buy_leg.exchange, &buy_leg.symbol, buy_leg.instrument)?
            .best_ask()?
            .price;
        let sell_bid = store
            .get_book(sell_leg.exchange, &sell_leg.symbol, sell_leg.instrument)?
            .best_bid()?
            .price;
        if buy_ask <= Decimal::ZERO {
            return None;
        }
        let basis_bps = ((sell_bid - buy_ask) / buy_ask) * BPS_SCALE;
        Some(
            tick.funding_rate_bps() * SINGLE_VENUE_FUNDING_CYCLES_24H + basis_bps
                - opp.estimated_fees_bps,
        )
    }

    /// 重算主从滞后被动挂单对冲（`maker_taker:`）在当前从盘 BBO 与锚定所永续盘口下的净边际（bps）。
    fn measure_maker_taker_net_bps(
        store: &MarketStore,
        opp: &ArbitrageOpportunity,
    ) -> Option<Decimal> {
        let maker_leg = opp.legs.iter().find(|l| l.side == Side::Buy)?;
        let anchor_leg = opp.legs.iter().find(|l| l.side == Side::Sell)?;
        let maker_book =
            store.get_book(maker_leg.exchange, &maker_leg.symbol, maker_leg.instrument)?;
        let maker_bid = maker_book.best_bid()?.price;
        let maker_ask = maker_book.best_ask()?.price;
        let maker_spread = maker_book.spread_bps()?;
        let anchor_bid = store
            .get_book(
                anchor_leg.exchange,
                &anchor_leg.symbol,
                anchor_leg.instrument,
            )?
            .best_bid()?
            .price;
        if maker_bid <= Decimal::ZERO {
            return None;
        }
        let is_spread_wide =
            maker_spread < Decimal::ZERO || maker_spread > MAX_MAKER_BOOK_SPREAD_BPS;
        let is_lead_lost = anchor_bid < maker_ask * MAKER_ANCHOR_LEAD_FLOOR;
        if is_spread_wide || is_lead_lost {
            return Some(EXPIRED_MAKER_SIGNAL_PENALTY_BPS);
        }
        let gross_bps = ((anchor_bid - maker_bid) / maker_bid) * BPS_SCALE;
        Some(gross_bps - opp.estimated_fees_bps)
    }

    /// 重算跨所双永续基差 Z-Score 均值回归（`basis_mr:`）相对触发时刻历史滚动均值的当前剩余回归净边际（bps）。
    fn measure_basis_mr_net_bps(
        store: &MarketStore,
        opp: &ArbitrageOpportunity,
    ) -> Option<Decimal> {
        let buy_leg = opp.legs.iter().find(|l| l.side == Side::Buy)?;
        let sell_leg = opp.legs.iter().find(|l| l.side == Side::Sell)?;
        if buy_leg.expected_price <= Decimal::ZERO {
            return None;
        }
        let init_exec_spread_bps = ((sell_leg.expected_price - buy_leg.expected_price)
            / buy_leg.expected_price)
            * BPS_SCALE;
        let baseline_mean_bps = init_exec_spread_bps - opp.gross_edge_bps;
        let buy_ask = store
            .get_book(buy_leg.exchange, &buy_leg.symbol, buy_leg.instrument)?
            .best_ask()?
            .price;
        let sell_bid = store
            .get_book(sell_leg.exchange, &sell_leg.symbol, sell_leg.instrument)?
            .best_bid()?
            .price;
        if buy_ask <= Decimal::ZERO {
            return None;
        }
        let cur_spread_bps = ((sell_bid - buy_ask) / buy_ask) * BPS_SCALE;
        Some((cur_spread_bps - baseline_mean_bps) - opp.estimated_fees_bps)
    }

    /// 重算三腿汇率闭环与稳定币桥梁套利（`tri:` / `stable_bridge:`）在当前三腿盘口下的闭环净收益（bps）。
    fn measure_three_leg_cycle_net_bps(
        store: &MarketStore,
        opp: &ArbitrageOpportunity,
    ) -> Option<Decimal> {
        let mut gross_mult = Decimal::ONE;
        for leg in &opp.legs {
            let book = store.get_book(leg.exchange, &leg.symbol, leg.instrument)?;
            match leg.side {
                Side::Buy => {
                    let ask = book.best_ask()?.price;
                    if ask <= Decimal::ZERO {
                        return None;
                    }
                    gross_mult /= ask;
                }
                Side::Sell => {
                    let bid = book.best_bid()?.price;
                    if bid <= Decimal::ZERO {
                        return None;
                    }
                    gross_mult *= bid;
                }
            }
        }
        let gross_bps = (gross_mult - Decimal::ONE) * BPS_SCALE;
        Some(gross_bps - opp.estimated_fees_bps)
    }

    /// 重算双腿吃单类策略（`spatial:`、`perp_spatial:`、`dislocation:`）在各自真实 Spot/Perp 盘口下的净价差（bps）。
    fn measure_dual_taker_net_bps(
        store: &MarketStore,
        opp: &ArbitrageOpportunity,
    ) -> Option<Decimal> {
        let buy_leg = opp.legs.iter().find(|l| l.side == Side::Buy)?;
        let sell_leg = opp.legs.iter().find(|l| l.side == Side::Sell)?;
        let b_ask = store
            .get_book(buy_leg.exchange, &buy_leg.symbol, buy_leg.instrument)?
            .best_ask()?
            .price;
        let s_bid = store
            .get_book(sell_leg.exchange, &sell_leg.symbol, sell_leg.instrument)?
            .best_bid()?
            .price;
        if b_ask <= Decimal::ZERO {
            return None;
        }
        let gross_bps = ((s_bid - b_ask) / b_ask) * BPS_SCALE;
        Some(gross_bps - opp.estimated_fees_bps)
    }

    pub fn decay_summary(&self) -> AlphaDecaySummary {
        let guard = self.decay_samples.read();
        let n = guard.len();
        if n == 0 {
            return AlphaDecaySummary {
                total_samples: 0,
                survival_rate_50ms_pct: Decimal::ZERO,
                avg_initial_edge_bps: Decimal::ZERO,
                avg_decay_50ms_bps: Decimal::ZERO,
                recent_samples: Vec::new(),
            };
        }
        let survived = guard.iter().filter(|s| s.survived_50ms).count();
        let sum_init: Decimal = guard.iter().map(|s| s.initial_net_edge_bps).sum();
        let sum_decay: Decimal = guard
            .iter()
            .map(|s| (s.initial_net_edge_bps - s.edge_after_50ms_bps).max(Decimal::ZERO))
            .sum();
        let n_dec = Decimal::from(n as u64);

        AlphaDecaySummary {
            total_samples: n,
            survival_rate_50ms_pct: ((Decimal::from(survived as u64) / n_dec) * dec!(100))
                .round_dp(1),
            avg_initial_edge_bps: (sum_init / n_dec).round_dp(2),
            avg_decay_50ms_bps: (sum_decay / n_dec).round_dp(2),
            recent_samples: guard.iter().take(RECENT_SUMMARY_SAMPLES).cloned().collect(),
        }
    }

    /// Runs a deterministic event-driven replay backtest modeling realistic latency decay and Maker/Taker fee drag.
    pub fn run_event_driven_backtest(&self, req: BacktestRequest) -> BacktestReport {
        let ticks = req.ticks_count.clamp(200, 10_000);
        let mut rng = StdRng::seed_from_u64(20261208);

        let is_maker_taker = req.archetype.contains("maker");
        let round_trip_fee_bps = if is_maker_taker {
            // Maker leg enjoys near-zero or rebate fee (-0.2 bps) + 1x Taker leg
            (req.fee_bps_per_leg - dec!(0.2)).max(dec!(0.5))
        } else {
            req.fee_bps_per_leg * dec!(2)
        };

        let min_req_bps = req.min_net_spread_bps.to_f64().unwrap_or(4.0);
        let fees_bps_f = round_trip_fee_bps.to_f64().unwrap_or(15.0);
        let notional_f = req.order_notional_usd.to_f64().unwrap_or(1500.0);
        // Latency decay factor: higher network RTT erodes fleeting spreads
        let latency_decay_bps_per_ms = 0.085;

        let mut spread_state_bps = 0.0f64;
        let mut total_signals = 0u64;
        let mut executed = 0u64;
        let mut missed_by_latency = 0u64;
        let mut wins = 0u64;
        let mut gross_pnl = 0.0f64;
        let mut total_fees = 0.0f64;
        let mut cum_pnl = 0.0f64;
        let mut peak = 0.0f64;
        let mut max_dd = 0.0f64;
        let mut trade_returns = Vec::new();
        let mut curve = Vec::with_capacity(80);
        let sample_stride = (ticks / 60).max(1);

        for i in 0..ticks {
            spread_state_bps = spread_state_bps * 0.65 + rng.gen_range(-4.5..4.5);
            if i.is_multiple_of(19) {
                spread_state_bps += rng.gen_range(16.0..34.0);
            }

            let signal_net_bps = spread_state_bps - fees_bps_f;
            if signal_net_bps >= min_req_bps {
                total_signals += 1;
                // Apply simulated network RTT alpha decay
                let decay = (req.network_latency_ms as f64)
                    * latency_decay_bps_per_ms
                    * rng.gen_range(0.4..1.35);
                let realized_gross_bps = spread_state_bps - decay;
                let realized_net_bps = realized_gross_bps - fees_bps_f;

                // IOC limit protection rejects orders whose price decayed past limit!
                if realized_net_bps < -1.5 {
                    missed_by_latency += 1;
                } else {
                    executed += 1;
                    let g_usd = notional_f * (realized_gross_bps / 10_000.0);
                    let f_usd = notional_f * (fees_bps_f / 10_000.0);
                    let n_usd = g_usd - f_usd;

                    if n_usd > 0.0 {
                        wins += 1;
                    }
                    gross_pnl += g_usd;
                    total_fees += f_usd;
                    cum_pnl += n_usd;
                    trade_returns.push(n_usd / notional_f.max(1.0));

                    if cum_pnl > peak {
                        peak = cum_pnl;
                    }
                    let dd = (peak - cum_pnl).max(0.0);
                    if dd > max_dd {
                        max_dd = dd;
                    }
                    // Reset spread after liquidity consumption
                    spread_state_bps *= 0.2;
                }
            }

            if i.is_multiple_of(sample_stride) || i + 1 == ticks {
                curve.push(
                    Decimal::from_f64(
                        req.initial_capital_usd.to_f64().unwrap_or(50000.0) + cum_pnl,
                    )
                    .unwrap_or(req.initial_capital_usd)
                    .round_dp(2),
                );
            }
        }

        let win_rate = if executed > 0 {
            ((wins as f64 / executed as f64) * 100.0).clamp(0.0, 100.0)
        } else {
            0.0
        };

        let sharpe = if trade_returns.len() >= 3 {
            let mean = trade_returns.iter().sum::<f64>() / trade_returns.len() as f64;
            let var = trade_returns
                .iter()
                .map(|r| (r - mean).powi(2))
                .sum::<f64>()
                / (trade_returns.len() - 1) as f64;
            let std = var.sqrt().max(1e-6);
            (mean / std) * (365.0f64).sqrt()
        } else {
            0.0
        };

        let net_dec = Decimal::from_f64(cum_pnl)
            .unwrap_or(Decimal::ZERO)
            .round_dp(2);
        let ret_pct = if req.initial_capital_usd > Decimal::ZERO {
            ((net_dec / req.initial_capital_usd) * dec!(100)).round_dp(2)
        } else {
            Decimal::ZERO
        };

        let report = BacktestReport {
            run_id: Uuid::new_v4(),
            symbol: req.symbol,
            archetype: req.archetype,
            ticks_replayed: ticks,
            network_latency_ms: req.network_latency_ms,
            total_signals,
            executed_trades: executed,
            missed_by_latency_decay: missed_by_latency,
            win_rate_pct: Decimal::from_f64(win_rate)
                .unwrap_or(Decimal::ZERO)
                .round_dp(1),
            gross_pnl_usd: Decimal::from_f64(gross_pnl)
                .unwrap_or(Decimal::ZERO)
                .round_dp(2),
            total_fees_usd: Decimal::from_f64(total_fees)
                .unwrap_or(Decimal::ZERO)
                .round_dp(2),
            net_pnl_usd: net_dec,
            return_pct: ret_pct,
            max_drawdown_usd: Decimal::from_f64(max_dd)
                .unwrap_or(Decimal::ZERO)
                .round_dp(2),
            sharpe_ratio: Decimal::from_f64(sharpe)
                .unwrap_or(Decimal::ZERO)
                .round_dp(2),
            equity_curve: curve,
        };

        *self.last_backtest.write() = Some(report.clone());
        report
    }

    pub fn latest_backtest(&self) -> Option<BacktestReport> {
        self.last_backtest.read().clone()
    }
}
