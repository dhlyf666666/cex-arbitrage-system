pub mod funding;
pub mod spatial;
pub mod triangular;

use std::collections::HashSet;
use std::sync::Arc;

use parking_lot::RwLock;

use crate::config::{ExchangesConfig, StrategiesConfig};
use crate::market::store::MarketStore;
use crate::strategy::funding::FundingRateStrategy;
use crate::strategy::spatial::SpatialArbitrageStrategy;
use crate::strategy::triangular::TriangularArbitrageStrategy;
use crate::types::{ArbitrageOpportunity, StrategyKind};

pub trait ArbitrageStrategy: Send + Sync {
    fn kind(&self) -> StrategyKind;
    fn evaluate(
        &self,
        store: &MarketStore,
        exchanges: &ExchangesConfig,
        now_ms: i64,
    ) -> Vec<ArbitrageOpportunity>;
}

#[derive(Clone)]
pub struct StrategyEngine {
    strategies: Arc<Vec<Box<dyn ArbitrageStrategy>>>,
    enabled_kinds: Arc<RwLock<HashSet<StrategyKind>>>,
}

impl StrategyEngine {
    pub fn new(cfg: &StrategiesConfig) -> Self {
        let mut enabled = HashSet::new();
        if cfg.spatial.enabled {
            enabled.insert(StrategyKind::Spatial);
        }
        if cfg.funding.enabled {
            enabled.insert(StrategyKind::FundingRate);
        }
        if cfg.triangular.enabled {
            enabled.insert(StrategyKind::Triangular);
        }

        let strategies: Vec<Box<dyn ArbitrageStrategy>> = vec![
            Box::new(SpatialArbitrageStrategy::new(cfg.spatial.clone())),
            Box::new(FundingRateStrategy::new(cfg.funding.clone())),
            Box::new(TriangularArbitrageStrategy::new(cfg.triangular.clone())),
        ];

        Self {
            strategies: Arc::new(strategies),
            enabled_kinds: Arc::new(RwLock::new(enabled)),
        }
    }

    pub fn is_enabled(&self, kind: StrategyKind) -> bool {
        self.enabled_kinds.read().contains(&kind)
    }

    pub fn set_enabled(&self, kind: StrategyKind, enabled: bool) {
        let mut guard = self.enabled_kinds.write();
        if enabled {
            guard.insert(kind);
        } else {
            guard.remove(&kind);
        }
    }

    pub fn enabled_strategies(&self) -> Vec<StrategyKind> {
        let guard = self.enabled_kinds.read();
        [
            StrategyKind::Spatial,
            StrategyKind::FundingRate,
            StrategyKind::Triangular,
        ]
        .into_iter()
        .filter(|k| guard.contains(k))
        .collect()
    }

    pub fn scan_all(
        &self,
        store: &MarketStore,
        exchanges: &ExchangesConfig,
        now_ms: i64,
    ) -> Vec<ArbitrageOpportunity> {
        let enabled = self.enabled_kinds.read().clone();
        let mut all = Vec::new();
        for strat in self.strategies.iter() {
            if enabled.contains(&strat.kind()) {
                all.extend(strat.evaluate(store, exchanges, now_ms));
            }
        }
        all.sort_by_key(|a| std::cmp::Reverse(a.net_edge_bps));
        all
    }
}
