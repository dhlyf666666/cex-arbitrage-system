use super::{
    ArbitrageEngine, ExchangeId, ExecutionReport, InstanceLiveMonitorView, StrategyInstance,
};
use serde_json::{json, Value};
use std::collections::HashSet;

/// 策略与账户账本的关联范围。一笔交易可能同时命中多套策略。
pub(super) struct StrategyScope {
    id: String,
    accounts: Vec<String>,
    exchanges: Vec<ExchangeId>,
    symbols: HashSet<String>,
}

impl StrategyScope {
    /// 从策略配置及生效交易所构建范围，空币对集合表示覆盖全部币对。
    pub(super) fn new(inst: &StrategyInstance, exchanges: Vec<ExchangeId>) -> Self {
        Self {
            id: inst.instance_id.clone(),
            accounts: inst.account_ids.clone(),
            exchanges,
            symbols: inst
                .symbols
                .iter()
                .map(|s| s.trim().to_uppercase())
                .filter(|s| !s.is_empty())
                .collect(),
        }
    }

    /// 判断交易所和币对是否在策略当前监控范围内。
    pub(super) fn matches(&self, exchange: ExchangeId, symbol: &str) -> bool {
        self.exchanges.contains(&exchange)
            && (self.symbols.is_empty() || self.symbols.contains(&symbol.trim().to_uppercase()))
    }

    /// 已同步的交易所记录带账户标识时，排除同一交易所的其他绑定账户。
    fn matches_account(&self, account: &str) -> bool {
        account.is_empty() || self.accounts.is_empty() || self.accounts.iter().any(|a| a == account)
    }
}

/// 为一条账本记录保留全部匹配策略，剔除账户标识和可能含账户信息的内部编号。
fn scoped_record(
    mut row: Value,
    scopes: &[StrategyScope],
    exchange: ExchangeId,
    symbol: &str,
) -> Value {
    let fields = row.as_object_mut().expect("账本记录必须是对象");
    let account = fields.remove("account_id").unwrap_or_default();
    fields.remove("uid");
    fields.remove("client_order_id");
    let ids: Vec<_> = scopes
        .iter()
        .filter(|s| {
            s.matches_account(account.as_str().unwrap_or_default()) && s.matches(exchange, symbol)
        })
        .map(|s| &s.id)
        .collect();
    fields.insert("strategy_ids".into(), json!(ids));
    row
}

/// 按执行顺序返回成交和回滚腿，只保留可展示的市场数据与订单关联信息。
fn execution_record(execution: &ExecutionReport) -> Value {
    let legs: Vec<_> = execution
        .leg_results
        .iter()
        .chain(&execution.rollback_results)
        .map(|leg| {
            json!({
                "exchange": leg.exchange, "instrument": leg.instrument,
                "symbol": leg.symbol, "side": leg.side,
                "avg_fill_price": leg.avg_fill_price, "filled_qty": leg.filled_qty,
                "is_rollback": leg.is_rollback, "exchange_order_id": leg.exchange_order_id,
            })
        })
        .collect();
    json!({
        "execution_id": execution.execution_id, "timestamp_ms": execution.timestamp_ms,
        "legs": legs, "status": execution.status, "total_latency_us": execution.total_latency_us,
        "total_fees_usd": execution.total_fees_usd, "realized_pnl_usd": execution.realized_pnl_usd,
    })
}

/// 汇总单策略运行记录，候选保留各腿和判断触发条件所需的数值。
fn strategy_activity(view: InstanceLiveMonitorView) -> Value {
    let executions: Vec<_> = view
        .recent_executions
        .iter()
        .map(execution_record)
        .collect();
    let candidates: Vec<_> = view
        .recent_candidates
        .iter()
        .map(|candidate| {
            json!({
                "legs": candidate.legs, "detected_at_ms": candidate.detected_at_ms,
                "net_edge_bps": candidate.net_edge_bps, "notional_usd": candidate.notional_usd,
            })
        })
        .collect();
    json!({
        "instance_id": view.instance_id, "name": view.name, "stage": view.stage,
        "min_net_spread_bps": view.min_net_spread_bps,
        "recent_executions": executions, "recent_candidates": candidates,
    })
}

impl ArbitrageEngine {
    /// 按需读取所有阶段的策略及各账户保留的账本记录。每份账本只读取一次，筛选和分页共用同一快照。
    pub fn strategy_records(&self) -> Value {
        let views = self.rule_engine.build_live_monitor_views(
            &self.account_registry,
            &self.fleet.snapshot(self),
            false,
        );
        let mut scopes = Vec::with_capacity(views.len());
        let mut strategies = Vec::with_capacity(views.len());
        for view in views {
            let Some(inst) = self.rule_engine.get_instance(&view.instance_id) else {
                continue;
            };
            scopes.push(StrategyScope::new(
                &inst,
                self.resolve_instance_exchanges(&inst),
            ));
            strategies.push(strategy_activity(view));
        }

        // 每个账户已有独立的保留上限，汇总后再次截断会使低频策略在筛选前丢失。
        let ledger = self.exchange_ledger.snapshot(usize::MAX, usize::MAX);
        let positions: Vec<_> = ledger
            .positions
            .iter()
            .map(|p| scoped_record(json!(p), &scopes, p.exchange, &p.symbol))
            .collect();
        let history: Vec<_> = ledger
            .closed_positions
            .iter()
            .map(|p| scoped_record(json!(p), &scopes, p.exchange, &p.symbol))
            .collect();
        let orders: Vec<_> = ledger
            .orders
            .iter()
            .map(|o| scoped_record(json!(o), &scopes, o.exchange, &o.symbol))
            .collect();
        let trades: Vec<_> = ledger
            .trades
            .iter()
            .map(|t| scoped_record(json!(t), &scopes, t.exchange, &t.symbol))
            .collect();
        let hedges: Vec<_> = self
            .position_mgr
            .all_positions()
            .iter()
            .map(|p| scoped_record(json!(p), &scopes, p.exchange, &p.symbol))
            .collect();
        json!({
            "ok": true, "updated_at_ms": chrono::Utc::now().timestamp_millis(),
            "strategies": strategies, "positions": positions, "hedges": hedges,
            "history": history, "orders": orders, "trades": trades,
            "balances": self.strategy_record_balances(&scopes),
        })
    }

    /// 每家交易所仅列一次实际现货余额，按钱包所属的交易所关联策略。
    fn strategy_record_balances(&self, scopes: &[StrategyScope]) -> Vec<Value> {
        let exchanges: HashSet<_> = scopes
            .iter()
            .flat_map(|s| s.exchanges.iter().copied())
            .collect();
        let exchanges: Vec<_> = exchanges.into_iter().collect();
        let mut rows = self.collect_strategy_spot_balances(&exchanges, &[]);
        for row in &mut rows {
            let ids: Vec<_> = scopes
                .iter()
                .filter(|s| s.exchanges.iter().any(|ex| row["exchange"] == ex.as_str()))
                .map(|s| &s.id)
                .collect();
            row["strategy_ids"] = json!(ids);
        }
        rows
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 共享账户的同一条交易只返回一次，并且保留所有匹配策略。
    #[test]
    fn shared_record_matches_scope_without_disclosing_account() {
        let scope = |id: &str, account: &str, symbols: Vec<String>| {
            let inst = StrategyInstance {
                instance_id: id.into(),
                account_ids: vec![account.into()],
                symbols,
                ..Default::default()
            };
            StrategyScope::new(&inst, vec![ExchangeId::Binance])
        };
        let scopes = [
            scope("specific", "first", vec![" btc/usdt ".into()]),
            scope("all", "first", vec![]),
            scope("other-account", "second", vec![]),
            scope("other-pair", "first", vec!["ETH/USDT".into()]),
        ];
        let record = json!({"account_id":"first", "uid":"internal", "client_order_id":"internal", "trade_id":"1"});
        let row = scoped_record(record, &scopes, ExchangeId::Binance, "BTC/USDT");
        assert_eq!(
            row,
            json!({"strategy_ids":["specific","all"], "trade_id":"1"})
        );
        assert!(!scopes[1].matches(ExchangeId::Bybit, "BTC/USDT"));
    }
}
