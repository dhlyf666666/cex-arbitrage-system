use std::fmt;

use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::types::{ExchangeId, InstrumentType, Side};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StrategyKind {
    Spatial,
    FundingRate,
    Triangular,
}

impl StrategyKind {
    pub fn display_name(&self) -> &'static str {
        match self {
            StrategyKind::Spatial => "Cross-CEX Spatial",
            StrategyKind::FundingRate => "Spot-Perp Funding",
            StrategyKind::Triangular => "Triangular Cycle",
        }
    }
}

impl fmt::Display for StrategyKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.display_name())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlannedLeg {
    pub leg_index: usize,
    pub exchange: ExchangeId,
    pub symbol: String,
    pub instrument: InstrumentType,
    pub side: Side,
    pub expected_price: Decimal,
    pub quantity: Decimal,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ArbitrageOpportunity {
    pub id: Uuid,
    pub strategy: StrategyKind,
    pub route_key: String,
    pub summary: String,
    pub gross_edge_bps: Decimal,
    pub estimated_fees_bps: Decimal,
    pub net_edge_bps: Decimal,
    pub notional_usd: Decimal,
    pub expected_profit_usd: Decimal,
    pub annualized_yield_pct: Option<Decimal>,
    pub legs: Vec<PlannedLeg>,
    pub detected_at_ms: i64,
}
