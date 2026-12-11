use std::fmt;

use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{ExchangeId, InstrumentType, StrategyKind};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Side {
    Buy,
    Sell,
}

impl Side {
    pub fn opposite(&self) -> Self {
        match self {
            Side::Buy => Side::Sell,
            Side::Sell => Side::Buy,
        }
    }

    pub fn as_upper(&self) -> &'static str {
        match self {
            Side::Buy => "BUY",
            Side::Sell => "SELL",
        }
    }
}

impl fmt::Display for Side {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_upper())
    }
}

/// 订单执行类型：支持市价吃单、带滑点保护的立即成交否则撤销限价单，以及仅挂单做市的 Post-Only 限价单。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OrderType {
    #[default]
    Market,
    IocLimit,
    PostOnly,
}

/// 被动做市挂单在交易所撮合引擎中的实时成交进度快照。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MakerOrderProgress {
    pub exchange_order_id: String,
    pub filled_qty: Decimal,
    pub avg_fill_price: Decimal,
    pub is_terminal: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OrderRequest {
    pub client_order_id: String,
    pub exchange: ExchangeId,
    pub symbol: String,
    pub instrument: InstrumentType,
    pub side: Side,
    pub order_type: OrderType,
    pub quantity: Decimal,
    pub limit_price: Option<Decimal>,
    pub is_rollback: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LegExecutionResult {
    pub leg_index: usize,
    pub exchange: ExchangeId,
    pub symbol: String,
    pub instrument: InstrumentType,
    pub side: Side,
    pub requested_qty: Decimal,
    pub filled_qty: Decimal,
    pub avg_fill_price: Decimal,
    pub fee_usd: Decimal,
    pub success: bool,
    pub is_rollback: bool,
    pub exchange_order_id: Option<String>,
    pub error: Option<String>,
    pub latency_us: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionStatus {
    Filled,
    RolledBack,
    RollbackFailed,
    RejectedByRisk,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExecutionReport {
    pub execution_id: Uuid,
    pub opportunity_id: Uuid,
    pub strategy: StrategyKind,
    pub summary: String,
    pub status: ExecutionStatus,
    pub notional_usd: Decimal,
    pub expected_profit_usd: Decimal,
    pub realized_pnl_usd: Decimal,
    pub total_fees_usd: Decimal,
    pub leg_results: Vec<LegExecutionResult>,
    pub rollback_results: Vec<LegExecutionResult>,
    pub total_latency_us: u64,
    pub timestamp_ms: i64,
    pub notes: String,
}
