//! 以双腿成交和实仓交叉核验跨所价差组合，支持首次同步与重启补登记。
use super::*;
use crate::types::{
    ExchangeLedgerSnapshot, ExchangeSyncedPosition, ExecutionStatus, LegExecutionResult,
};
use std::collections::{HashSet, VecDeque};

impl PositionManager {
    /// 按回报从新到旧核对，同一实仓只接受最近一笔成交，避免用旧成交解释新敞口。
    pub(crate) fn reconcile_spatial(
        &self,
        ledger: &ExchangeLedgerSnapshot,
        reports: &VecDeque<ExecutionReport>,
        archetype: impl Fn(&str) -> Option<&'static str>,
    ) {
        // 多节点回报可能乱序，以成交时间决定哪一笔有资格解释实仓。
        let mut ordered: Vec<_> = reports.iter().collect();
        ordered.sort_by_key(|r| std::cmp::Reverse(r.timestamp_ms));
        let mut seen = HashSet::new();
        for report in ordered {
            let mut overlaps = false;
            for leg in report.leg_results.iter().filter(|leg| {
                leg.instrument == InstrumentType::Perp && leg.filled_qty > Decimal::ZERO
            }) {
                overlaps |= !seen.insert((leg.exchange, &leg.symbol));
            }
            if overlaps || report.strategy != StrategyKind::Spatial {
                continue;
            }
            let Some(mut pos) = Self::confirmed_spatial_entry(report, ledger) else {
                continue;
            };
            let kind = report.execution_instance_id.as_deref().and_then(&archetype);
            pos.position_archetype = match kind {
                Some("perp_basis_mean_reversion") => "perp_basis_mr",
                Some("spatial_maker_taker") => "spatial_maker_taker",
                Some("perp_spatial_taker") => "perp_spatial_taker",
                _ => "spatial",
            }
            .to_owned();
            self.sync_spatial_entry(pos);
        }
    }

    /// 使用成交编号去重，拒绝复用已归档或已被其他组合占用的腿。
    fn sync_spatial_entry(&self, pos: HedgedPosition) {
        let mut guard = self.positions.write();
        if let Some(existing) = guard.iter_mut().find(|other| other.id == pos.id) {
            // 实仓累计资金费直接覆盖，重复同步不叠加。
            if existing.status == PositionStatus::Open {
                existing.accrued_funding_usd = pos.accrued_funding_usd;
                existing.leverage = pos.leverage;
                existing.current_spot_price = pos.current_spot_price;
                existing.current_perp_price = pos.current_perp_price;
                Self::refresh_position_risk_and_pnl(existing);
            }
            return;
        }
        let occupied = guard.iter().any(|other| {
            let shared = other.exchange == pos.exchange || other.short_venue() == pos.short_venue();
            let active = other
                .closed_at_ms
                .is_none_or(|closed| closed >= pos.opened_at_ms);
            other.symbol == pos.symbol && shared && active
        });
        if occupied {
            return;
        }
        if let Err(err) = self.db.upsert_position(&pos) {
            tracing::warn!(%err, "跨所价差组合登记失败，等待下次同步");
            return;
        }
        guard.insert(0, pos);
    }

    /// 校验完整双永续成交，以实仓杠杆和标记价初始化组合风险。
    fn confirmed_spatial_entry(
        report: &ExecutionReport,
        ledger: &ExchangeLedgerSnapshot,
    ) -> Option<HedgedPosition> {
        if report.status != ExecutionStatus::Filled || !report.rollback_results.is_empty() {
            return None;
        }
        let [a, b] = report.leg_results.as_slice() else {
            return None;
        };
        let (long_leg, short_leg) = match (a.side, b.side) {
            (Side::Buy, Side::Sell) => (a, b),
            (Side::Sell, Side::Buy) => (b, a),
            _ => return None,
        };
        let cross_perp = a.exchange != b.exchange && a.symbol == b.symbol;
        if !cross_perp || a.filled_qty != b.filled_qty {
            return None;
        }
        let long = confirmed_leg(ledger, long_leg, report.timestamp_ms)?;
        let short = confirmed_leg(ledger, short_leg, report.timestamp_ms)?;
        let mut pos = Self::build_entry(SystemHedgedEntryParams {
            report,
            long_leg,
            short_leg,
            apr_pct: Decimal::ZERO,
            funding_interval_hours: default_funding_hours(),
        })?;
        pos.id = report.execution_id;
        pos.base_qty = long.quantity;
        pos.leverage = long.leverage.max(short.leverage);
        pos.breakeven_days = Decimal::ZERO;
        pos.current_spot_price = long.mark_price;
        pos.current_perp_price = short.mark_price;
        pos.accrued_funding_usd = long.cumulative_funding_usd + short.cumulative_funding_usd;
        Self::refresh_position_risk_and_pnl(&mut pos);
        Some(pos)
    }
}

/// 未同步、已平仓、同向多账户或成交均价不一致时保留未关联状态。
fn confirmed_leg<'a>(
    ledger: &'a ExchangeLedgerSnapshot,
    leg: &LegExecutionResult,
    opened: i64,
) -> Option<&'a ExchangeSyncedPosition> {
    let executed = leg.success && !leg.is_rollback && leg.instrument == InstrumentType::Perp;
    if !executed || leg.filled_qty <= Decimal::ZERO || leg.avg_fill_price <= Decimal::ZERO {
        return None;
    }
    let direction = if leg.side == Side::Buy {
        "LONG"
    } else {
        "SHORT"
    };
    let mut matches = ledger.positions.iter().filter(|p| {
        let same_market = p.exchange == leg.exchange && p.symbol == leg.symbol;
        same_market && p.instrument == leg.instrument && p.direction.eq_ignore_ascii_case(direction)
    });
    let p = matches.next()?;
    let exact = p.quantity.abs() == leg.filled_qty && p.entry_price == leg.avg_fill_price;
    if !exact || matches.next().is_some() {
        return None;
    }
    let synced = ledger.account_statuses.iter().any(|s| {
        let current = s.sync_ok && s.last_synced_at_ms >= opened;
        current && s.exchange == p.exchange && s.account_id == p.account_id
    });
    let closed = ledger.closed_positions.iter().any(|c| {
        let account = c.exchange == p.exchange && c.account_id == p.account_id;
        account && c.symbol == p.symbol && c.closed_at_ms >= opened
    });
    (synced && !closed).then_some(p)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// 复现 LTC 先挂多再对冲空的成交，故意按空、多逆序提供回报。
    fn ltc() -> (ExchangeLedgerSnapshot, VecDeque<ExecutionReport>) {
        let mut ledger = ExchangeLedgerSnapshot::default();
        let mut legs = Vec::new();
        for (ex, side, direction, price) in [
            ("hyperliquid", "sell", "SHORT", "39.897"),
            ("binance", "buy", "LONG", "39.88000"),
        ] {
            legs.push(json!({
                "leg_index":legs.len(), "exchange":ex, "symbol":"LTC/USDT", "instrument":"perp",
                "side":side, "requested_qty":"0.620","filled_qty":"0.620","avg_fill_price":price,
                "fee_usd":"0.01","success":true,"is_rollback":false,"latency_us":1
            }));
            ledger.positions.push(serde_json::from_value(json!({
                "uid":ex,"account_id":ex,"exchange":ex,"symbol":"LTC/USDT","instrument":"perp",
                "direction":direction,"quantity":"0.62","notional_usd":"24.69","entry_price":price,
                "mark_price":"39.81","unrealized_pnl_usd":"0","leverage":"5","margin_mode":"cross",
                "margin_used_usd":"4.94","updated_at_ms":200
            })).unwrap());
            ledger.account_statuses.push(serde_json::from_value(json!({
                "account_id":ex,"exchange":ex,"last_synced_at_ms":200,"sync_ok":true,
                "open_orders_count":0,"synced_orders_count":0,"synced_trades_count":0,"open_positions_count":1
            })).unwrap());
        }
        let report: ExecutionReport = serde_json::from_value(json!({
            "execution_id":Uuid::new_v4(),"opportunity_id":Uuid::new_v4(),"execution_instance_id":"maker",
            "strategy":"spatial","summary":"","status":"filled","notional_usd":"25","expected_profit_usd":"0",
            "realized_pnl_usd":"0","total_fees_usd":"0.02","leg_results":legs,"rollback_results":[],
            "total_latency_us":1,"timestamp_ms":100,"notes":""
        })).unwrap();
        (ledger, VecDeque::from([report]))
    }

    #[test]
    fn ltc_recovery_survives_restart_and_does_not_reopen_or_manage_as_funding() {
        let (ledger, reports) = ltc();
        let db = SqliteStore::new_in_memory().unwrap();
        let mgr = PositionManager::new(db.clone());
        let sync = |m: &PositionManager| {
            m.reconcile_spatial(&ledger, &reports, |_| Some("spatial_maker_taker"))
        };
        sync(&mgr);
        let mgr = PositionManager::new(db);
        sync(&mgr);
        assert_eq!(mgr.open_count(), 1);
        let pos = &mgr.all_positions()[0];
        assert_eq!(pos.exchange, ExchangeId::Binance);
        assert_eq!(pos.short_venue(), ExchangeId::Hyperliquid);
        assert_eq!(pos.position_archetype, "spatial_maker_taker");
        assert_eq!(pos.opening_strategy_ids, ["maker"]);
        assert_eq!(pos.leverage, dec!(5));
        assert_eq!(pos.base_qty, dec!(0.62));
        assert_eq!(mgr.funding_open_count(), 0);
        assert!(mgr.funding_perp_pairs().is_empty());
        let store = MarketStore::new();
        let cfg = crate::config::SystemConfig::paper_sandbox_default();
        let portfolio = AccountPortfolio::new_paper(&cfg.paper, &ExchangeId::ALL);
        assert!(mgr.mark_to_market(&store, dec!(999)).is_empty());
        mgr.settle_funding_interval(&store, &portfolio);
        assert_eq!(mgr.all_positions()[0].funding_settlements_count, 0);
        mgr.mark_all_open_positions_closed("test");
        sync(&mgr);
        assert_eq!(mgr.open_count(), 0);
    }

    #[test]
    fn require_unambiguous_fresh_balanced_fills() {
        let (mut ledger, mut reports) = ltc();
        let mgr = PositionManager::new(SqliteStore::new_in_memory().unwrap());
        let sync = |l: &ExchangeLedgerSnapshot, r: &VecDeque<ExecutionReport>| {
            mgr.reconcile_spatial(l, r, |_| Some("perp_basis_mean_reversion"));
        };
        ledger.account_statuses[0].sync_ok = false;
        sync(&ledger, &reports);
        ledger.account_statuses[0].sync_ok = true;
        ledger.positions.push(ledger.positions[0].clone());
        sync(&ledger, &reports);
        ledger.positions.pop();
        ledger.positions[0].quantity = dec!(0.64);
        sync(&ledger, &reports);
        ledger.positions[0].quantity = dec!(0.62);
        reports[0].leg_results[0].is_rollback = true;
        sync(&ledger, &reports);
        reports[0].leg_results[0].is_rollback = false;
        let mut newer = reports[0].clone();
        newer.timestamp_ms += 1;
        newer.leg_results[0].avg_fill_price = dec!(39.93);
        reports.push_back(newer);
        sync(&ledger, &reports);
        assert_eq!(mgr.open_count(), 0);
        reports.pop_back();
        sync(&ledger, &reports);
        assert_eq!(mgr.all_positions()[0].position_archetype, "perp_basis_mr");
        ledger.positions[0].cumulative_funding_usd = dec!(0.03);
        sync(&ledger, &reports);
        sync(&ledger, &reports);
        assert_eq!(mgr.all_positions()[0].accrued_funding_usd, dec!(0.03));
    }
}
