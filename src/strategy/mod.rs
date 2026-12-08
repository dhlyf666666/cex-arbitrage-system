pub mod funding;
pub mod spatial;
pub mod triangular;

use std::sync::Arc;

use crate::config::SystemConfig;
use crate::execution::portfolio::AccountPortfolio;
use crate::market::store::MarketStore;
use crate::persistence::ConfigManager;
use crate::strategy::funding::FundingRateStrategy;
use crate::strategy::spatial::SpatialArbitrageStrategy;
use crate::strategy::triangular::TriangularArbitrageStrategy;
use crate::types::{ArbitrageOpportunity, StrategyKind};

pub trait ArbitrageStrategy: Send + Sync {
    fn kind(&self) -> StrategyKind;
    fn evaluate_dynamic(
        &self,
        store: &MarketStore,
        sys_cfg: &SystemConfig,
        portfolio: Option<&AccountPortfolio>,
        now_ms: i64,
    ) -> Vec<ArbitrageOpportunity>;
}

#[derive(Clone)]
pub struct StrategyEngine {
    strategies: Arc<Vec<Box<dyn ArbitrageStrategy>>>,
    config_mgr: ConfigManager,
}

impl StrategyEngine {
    pub fn new(config_mgr: ConfigManager) -> Self {
        let strategies: Vec<Box<dyn ArbitrageStrategy>> = vec![
            Box::new(SpatialArbitrageStrategy::dynamic()),
            Box::new(FundingRateStrategy::dynamic()),
            Box::new(TriangularArbitrageStrategy::dynamic()),
        ];

        Self {
            strategies: Arc::new(strategies),
            config_mgr,
        }
    }

    pub fn is_enabled(&self, kind: StrategyKind) -> bool {
        let cfg = self.config_mgr.get();
        match kind {
            StrategyKind::Spatial => cfg.strategies.spatial.enabled,
            StrategyKind::FundingRate => cfg.strategies.funding.enabled,
            StrategyKind::Triangular => cfg.strategies.triangular.enabled,
        }
    }

    pub fn set_enabled(&self, kind: StrategyKind, enabled: bool) {
        let _ = self.config_mgr.update_with(true, |cfg| {
            match kind {
                StrategyKind::Spatial => cfg.strategies.spatial.enabled = enabled,
                StrategyKind::FundingRate => cfg.strategies.funding.enabled = enabled,
                StrategyKind::Triangular => cfg.strategies.triangular.enabled = enabled,
            }
            Ok(())
        });
    }

    pub fn enabled_strategies(&self) -> Vec<StrategyKind> {
        let cfg = self.config_mgr.get();
        let mut out = Vec::with_capacity(3);
        if cfg.strategies.spatial.enabled {
            out.push(StrategyKind::Spatial);
        }
        if cfg.strategies.funding.enabled {
            out.push(StrategyKind::FundingRate);
        }
        if cfg.strategies.triangular.enabled {
            out.push(StrategyKind::Triangular);
        }
        out
    }

    pub fn scan_all(&self, store: &MarketStore, now_ms: i64) -> Vec<ArbitrageOpportunity> {
        self.scan_all_with_portfolio(store, None, now_ms)
    }

    pub fn scan_all_with_portfolio(
        &self,
        store: &MarketStore,
        portfolio: Option<&AccountPortfolio>,
        now_ms: i64,
    ) -> Vec<ArbitrageOpportunity> {
        let sys_cfg = self.config_mgr.get();
        let mut all = Vec::new();
        for strat in self.strategies.iter() {
            let active = match strat.kind() {
                StrategyKind::Spatial => sys_cfg.strategies.spatial.enabled,
                StrategyKind::FundingRate => sys_cfg.strategies.funding.enabled,
                StrategyKind::Triangular => sys_cfg.strategies.triangular.enabled,
            };
            if active {
                all.extend(strat.evaluate_dynamic(store, &sys_cfg, portfolio, now_ms));
            }
        }
        all.sort_by_key(|a| std::cmp::Reverse(a.net_edge_bps));
        all
    }
}
