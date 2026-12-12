use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use parking_lot::RwLock;
use rust_decimal::Decimal;
use rust_decimal_macros::dec;
use serde::{Deserialize, Serialize};

use crate::accounts::AccountRegistry;
use crate::config::TriangularCycleConfig;
use crate::subscription::{DepthTier, PushSpeed, SubscriptionTopic};
use crate::types::{split_symbol, ExchangeId, InstrumentType};

/// Per-symbol granular routing rule mapping exact exchanges/accounts, allowed directions,
/// subscription depth override, and risk/spread overrides.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SymbolRoutingRule {
    pub symbol: String,
    pub enabled: bool,
    pub category_tag: String,
    pub spot_account_ids: Vec<String>,
    pub perp_account_ids: Vec<String>,
    /// Optional directional blocks formatted as `"bn-main->okx-uta-01"`
    pub blocked_directions: Vec<String>,
    pub depth_tier_override: Option<DepthTier>,
    pub min_net_spread_bps_override: Option<Decimal>,
    pub max_order_usd_override: Option<Decimal>,
    pub slippage_bps_override: Option<Decimal>,
}

impl SymbolRoutingRule {
    pub fn allows_spot_exchange(&self, ex: ExchangeId, registry: &AccountRegistry) -> bool {
        if !self.enabled {
            return false;
        }
        self.spot_account_ids.iter().any(|acc_id| {
            registry
                .get(acc_id)
                .map(|a| a.enabled && a.exchange == ex)
                .unwrap_or(false)
        })
    }

    pub fn allows_perp_exchange(&self, ex: ExchangeId, registry: &AccountRegistry) -> bool {
        if !self.enabled {
            return false;
        }
        self.perp_account_ids.iter().any(|acc_id| {
            registry
                .get(acc_id)
                .map(|a| a.enabled && a.exchange == ex)
                .unwrap_or(false)
        })
    }

    pub fn allows_leg(
        &self,
        instrument: InstrumentType,
        ex: ExchangeId,
        registry: &AccountRegistry,
    ) -> bool {
        match instrument {
            InstrumentType::Spot => self.allows_spot_exchange(ex, registry),
            InstrumentType::Perp => self.allows_perp_exchange(ex, registry),
        }
    }

    pub fn is_direction_blocked(
        &self,
        buy_ex: ExchangeId,
        sell_ex: ExchangeId,
        registry: &AccountRegistry,
    ) -> bool {
        let pattern_ex = format!("{}->{}", buy_ex.as_str(), sell_ex.as_str());
        if self
            .blocked_directions
            .iter()
            .any(|d| d.eq_ignore_ascii_case(&pattern_ex))
        {
            return true;
        }
        let all_acc_ids: Vec<&String> = self
            .spot_account_ids
            .iter()
            .chain(self.perp_account_ids.iter())
            .collect();
        for b_id in &all_acc_ids {
            for s_id in &all_acc_ids {
                if let (Some(ba), Some(sa)) = (registry.get(b_id), registry.get(s_id)) {
                    if ba.exchange == buy_ex && sa.exchange == sell_ex {
                        let pat = format!("{}->{}", b_id, s_id);
                        if self
                            .blocked_directions
                            .iter()
                            .any(|d| d.eq_ignore_ascii_case(&pat))
                        {
                            return true;
                        }
                    }
                }
            }
        }
        false
    }

    pub fn allows_direction(
        &self,
        buy_ex: ExchangeId,
        sell_ex: ExchangeId,
        registry: &AccountRegistry,
    ) -> bool {
        if !self.allows_spot_exchange(buy_ex, registry)
            || !self.allows_spot_exchange(sell_ex, registry)
        {
            return false;
        }
        !self.is_direction_blocked(buy_ex, sell_ex, registry)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StrategyArchetype {
    /// Concurrent dual IOC Limit orders across two exchanges (Spot Taker-Taker)
    SpatialTakerTaker,
    /// Passive Post-Only Limit order on follower venue + instant Perp IOC hedge on leader venue
    SpatialMakerTaker,
    /// Concurrent dual Perp Long/Short IOC Taker orders across two exchanges (low Perp fees, zero Spot inventory)
    PerpSpatialTaker,
    /// Statistical rolling Z-Score Perp spread / basis mean-reversion across venues
    PerpBasisMeanReversion,
    /// Single-venue Spot-Perp delta-neutral positive funding rate carry
    DerivativesFundingLifecycle,
    /// Cross-exchange dual Perp-Perp funding rate differential arbitrage (Long lower/negative funding + Short higher/positive funding)
    CrossPerpFundingArb,
    /// Directed-graph auto-discovered intra-exchange 3-leg triangular cycles
    AutoGraphTriangular,
    /// Intra-exchange zero/low-fee stablecoin bridge implied FX arbitrage (USDT <-> USDC/FDUSD <-> Asset)
    StablecoinBridgeFx,
    /// Controlled break-even / micro-negative spread volume farming or zero-fee inventory migration
    VipVolumeRebalanceAssist,
    /// Dual-Anchor consensus price dislocation & flash-wick sniper with instant Perp delta-lock hedge
    DislocationWickSniper,
    /// Cross-sectional multi-factor momentum + funding crowding dollar-neutral Long/Short Perp basket
    #[serde(rename = "quant_xs_momentum", alias = "quant_cross_sectional_momentum")]
    QuantCrossSectionalMomentum,
    /// Microstructure L2 Top-10 Orderbook Imbalance (OBI) + short-term Z-Score extreme mean-reversion
    #[serde(rename = "quant_obi_reversal", alias = "quant_micro_obi_reversal")]
    QuantMicroObiReversal,
    /// 15-minute volatility channel breakout + multi-venue consensus & orderbook thrust CTA
    #[serde(rename = "quant_vol_breakout", alias = "quant_volatility_breakout")]
    QuantVolatilityBreakout,
    /// Pure-Rust self-evolving Histogram GBDT ML model gated by Purged Walk-Forward OOS net return
    #[serde(rename = "quant_ml_gbdt", alias = "quant_self_evolving_ml")]
    QuantSelfEvolvingMl,
    /// Hyperliquid on-chain transparent Open Interest flush + 1h funding crowding cascade reversal
    #[serde(rename = "quant_hl_cascade", alias = "quant_onchain_liquidation_cascade")]
    QuantOnchainLiquidationCascade,
}

impl StrategyArchetype {
    /// 判断该策略模型是否为需要显式区分「1 个主交易所（基准/对冲） + N 个套利目标所（从盘）」的主从型跨所策略。
    pub fn is_cross_exchange(self) -> bool {
        matches!(
            self,
            Self::SpatialTakerTaker
                | Self::SpatialMakerTaker
                | Self::VipVolumeRebalanceAssist
                | Self::DislocationWickSniper
        )
    }

    /// 判断该策略模型是否为「多交易所任意两两网格型跨所衍生品策略」（要求勾选 >= 2 家不同交易所账户，无需固定单一主所）。
    pub fn is_multi_venue_mesh(self) -> bool {
        matches!(
            self,
            Self::PerpSpatialTaker | Self::PerpBasisMeanReversion | Self::CrossPerpFundingArb
        )
    }

    /// 判断该策略模型是否涉及现货（Spot）资产买卖或持仓（如跨所现货、期现吃息、三角套利、稳定币桥梁、VIP 调仓、插针现货狙击）。
    pub fn uses_spot(self) -> bool {
        matches!(
            self,
            Self::SpatialTakerTaker
                | Self::DerivativesFundingLifecycle
                | Self::AutoGraphTriangular
                | Self::StablecoinBridgeFx
                | Self::VipVolumeRebalanceAssist
                | Self::DislocationWickSniper
        )
    }

    /// 判断该策略模型是否涉及永续合约（Perp）多空仓位或对冲腿。
    pub fn uses_perp(self) -> bool {
        !matches!(
            self,
            Self::SpatialTakerTaker
                | Self::AutoGraphTriangular
                | Self::StablecoinBridgeFx
                | Self::VipVolumeRebalanceAssist
        )
    }

    /// 返回该策略模型推荐的默认最优永续合约杠杆倍数（纯现货模型返回 `1x`）。
    pub fn default_optimal_leverage(self) -> Decimal {
        match self {
            Self::SpatialMakerTaker | Self::PerpSpatialTaker => dec!(5),
            Self::CrossPerpFundingArb
            | Self::DerivativesFundingLifecycle
            | Self::PerpBasisMeanReversion => dec!(3),
            Self::DislocationWickSniper | Self::QuantOnchainLiquidationCascade => dec!(2),
            Self::QuantCrossSectionalMomentum
            | Self::QuantMicroObiReversal
            | Self::QuantVolatilityBreakout
            | Self::QuantSelfEvolvingMl => dec!(3),
            Self::SpatialTakerTaker
            | Self::AutoGraphTriangular
            | Self::StablecoinBridgeFx
            | Self::VipVolumeRebalanceAssist => Decimal::ONE,
        }
    }

    /// 返回与前端及分布式租约协议一致的策略模型蛇形键名。
    pub fn as_key(self) -> &'static str {
        match self {
            Self::SpatialTakerTaker => "spatial_taker_taker",
            Self::SpatialMakerTaker => "spatial_maker_taker",
            Self::PerpSpatialTaker => "perp_spatial_taker",
            Self::PerpBasisMeanReversion => "perp_basis_mean_reversion",
            Self::DerivativesFundingLifecycle => "derivatives_funding_lifecycle",
            Self::CrossPerpFundingArb => "cross_perp_funding_arb",
            Self::AutoGraphTriangular => "auto_graph_triangular",
            Self::StablecoinBridgeFx => "stablecoin_bridge_fx",
            Self::VipVolumeRebalanceAssist => "vip_volume_rebalance_assist",
            Self::DislocationWickSniper => "dislocation_wick_sniper",
            Self::QuantCrossSectionalMomentum => "quant_xs_momentum",
            Self::QuantMicroObiReversal => "quant_obi_reversal",
            Self::QuantVolatilityBreakout => "quant_vol_breakout",
            Self::QuantSelfEvolvingMl => "quant_ml_gbdt",
            Self::QuantOnchainLiquidationCascade => "quant_hl_cascade",
        }
    }
}

fn exchange_anchor_rank(ex: ExchangeId) -> u8 {
    match ex {
        ExchangeId::Binance => 0,
        ExchangeId::Okx => 1,
        ExchangeId::Bybit => 2,
        ExchangeId::Astralx | ExchangeId::Hotcoin | ExchangeId::Hyperliquid => 3,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InstanceLifecycleStage {
    Backtest,
    /// 100% live market feed evaluation + 50ms/150ms post-signal Alpha Decay measurement, zero orders sent
    ShadowPaper,
    /// Small capped notional ($50~$250) live/paper validation
    CanaryLive,
    /// Full allocated capital execution
    ProductionLive,
}

/// 单策略独立亏损保护触发后的自动处置动作。
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LossProtectionAction {
    /// 立即停止该策略，并自动市价平掉关联在途仓位（现货策略同步卖出现货止损）。
    #[default]
    StopAndUnwind,
    /// 仅立即停止该策略不再开新单，保留当前在途持仓由人工处置。
    StopOnly,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StrategyInstance {
    pub instance_id: String,
    pub name: String,
    pub archetype: StrategyArchetype,
    pub stage: InstanceLifecycleStage,
    pub enabled: bool,
    pub allocated_capital_usd: Decimal,
    pub symbols: Vec<String>,
    pub account_ids: Vec<String>,
    /// 跨所策略的主交易所账户（定价基准与对冲流动性兜底盘，如 `bn-main`）
    #[serde(default)]
    pub primary_account_id: Option<String>,
    /// 跨所策略的套利目标交易所账户列表（价差捕捉、被动挂单或插针狙击从盘，如 `["astralx-main"]`）
    #[serde(default)]
    pub target_account_ids: Vec<String>,
    pub depth_tier: DepthTier,
    pub min_net_spread_bps: Decimal,
    pub order_notional_usd: Decimal,
    /// For Maker-Taker: max ms to rest passive Post-Only order before cancel/refresh
    pub maker_timeout_ms: u64,
    /// For Derivatives Funding: TWAP per-slice order size USD & max break-even days
    pub twap_slice_usd: Decimal,
    pub max_breakeven_days: Decimal,
    /// For VIP Volume / Rebalance mode: daily max fee burn USD
    pub daily_fee_budget_usd: Decimal,
    pub realized_pnl_usd: Decimal,
    pub trades_count: u64,
    pub shadow_signals_count: u64,
    pub alpha_decay_50ms_survival_pct: Decimal,
    /// 单策略独立最大允许净亏损阈值（USD，`<= 0` 表示未启用单策略亏损保护）。
    #[serde(default)]
    pub max_loss_usd: Decimal,
    /// 触发单策略亏损保护时的自动执行动作（默认停止并自动平仓/卖出现货止损）。
    #[serde(default)]
    pub loss_protection_action: LossProtectionAction,
    /// 当前保护周期起算的已实现盈亏基线（人工解除保护重启时锚定为当前累计已实现盈亏）。
    #[serde(default)]
    pub loss_guard_baseline_pnl_usd: Decimal,
    /// 是否因达到单策略亏损上限而被自动熔断停跑。
    #[serde(default)]
    pub loss_guard_tripped: bool,
    /// 最近一次触发单策略亏损保护的详细原因。
    #[serde(default)]
    pub loss_guard_reason: Option<String>,
    /// 最近一次触发单策略亏损保护的毫秒时间戳。
    #[serde(default)]
    pub loss_guard_tripped_at_ms: Option<i64>,
    /// 单策略目标最优永续合约杠杆倍数（`<= 0` 时自动取当前策略模型的推荐最优杠杆）。
    #[serde(default)]
    pub target_leverage: Decimal,
    /// 暂停新订单开关：开启后拒绝一切新开仓信号，但保持策略租约与行情订阅以继续维护存量仓位和在途挂单。
    #[serde(default)]
    pub pause_new_orders: bool,
    /// 策略最近一次启用的单调递增毫秒序号（用于同账户池抢占时保障先运行策略优先）。
    #[serde(default)]
    pub activated_at_ms: i64,
}

impl Default for StrategyInstance {
    fn default() -> Self {
        Self {
            instance_id: String::new(),
            name: String::new(),
            archetype: StrategyArchetype::SpatialTakerTaker,
            stage: InstanceLifecycleStage::ShadowPaper,
            enabled: true,
            allocated_capital_usd: dec!(15000),
            symbols: Vec::new(),
            account_ids: Vec::new(),
            primary_account_id: None,
            target_account_ids: Vec::new(),
            depth_tier: DepthTier::L2Top5,
            min_net_spread_bps: dec!(4.0),
            order_notional_usd: dec!(1000),
            maker_timeout_ms: 0,
            twap_slice_usd: dec!(1000),
            max_breakeven_days: dec!(2.0),
            daily_fee_budget_usd: Decimal::ZERO,
            realized_pnl_usd: Decimal::ZERO,
            trades_count: 0,
            shadow_signals_count: 0,
            alpha_decay_50ms_survival_pct: dec!(90.0),
            max_loss_usd: Decimal::ZERO,
            loss_protection_action: LossProtectionAction::StopAndUnwind,
            loss_guard_baseline_pnl_usd: Decimal::ZERO,
            loss_guard_tripped: false,
            loss_guard_reason: None,
            loss_guard_tripped_at_ms: None,
            target_leverage: Decimal::ZERO,
            pause_new_orders: false,
            activated_at_ms: 0,
        }
    }
}

impl StrategyInstance {
    /// 返回当前策略实际生效的目标最优杠杆倍数（纯现货固定 `1x`，未显式指定时取策略模型推荐值并限制在 `1x~20x`）。
    pub fn effective_target_leverage(&self) -> Decimal {
        if !self.archetype.uses_perp() {
            return Decimal::ONE;
        }
        let raw = if self.target_leverage >= Decimal::ONE {
            self.target_leverage
        } else {
            self.archetype.default_optimal_leverage()
        };
        raw.clamp(Decimal::ONE, dec!(20))
    }

    fn infer_exchange_from_account_id(acc_id: &str) -> Option<ExchangeId> {
        let lower = acc_id.trim().to_lowercase();
        if lower.starts_with("bn") || lower.contains("binance") {
            Some(ExchangeId::Binance)
        } else if lower.starts_with("okx") {
            Some(ExchangeId::Okx)
        } else if lower.starts_with("byb") || lower.contains("bybit") {
            Some(ExchangeId::Bybit)
        } else if lower.starts_with("ast") || lower.contains("astralx") {
            Some(ExchangeId::Astralx)
        } else if lower.starts_with("hot") || lower.contains("hotcoin") {
            Some(ExchangeId::Hotcoin)
        } else if lower.starts_with("hl") || lower.contains("hyperliquid") {
            Some(ExchangeId::Hyperliquid)
        } else {
            None
        }
    }

    fn resolve_account_exchange(
        acc_id: &str,
        registry: Option<&AccountRegistry>,
        require_enabled: bool,
    ) -> Option<ExchangeId> {
        match registry {
            Some(reg) => reg
                .get(acc_id)
                .filter(|a| !require_enabled || a.enabled)
                .map(|a| a.exchange),
            None => Self::infer_exchange_from_account_id(acc_id),
        }
    }

    /// 归一化策略实例的账户角色绑定：跨所策略自动补全或同步 `primary_account_id` + `target_account_ids` 与 `account_ids` 合集；单所策略清空主从字段。
    pub fn normalize_account_roles(&mut self, registry: Option<&AccountRegistry>) {
        if !self.archetype.is_cross_exchange() {
            self.primary_account_id = None;
            self.target_account_ids.clear();
            let mut dedup = Vec::new();
            for id in &self.account_ids {
                let trimmed = id.trim();
                if !trimmed.is_empty() && !dedup.iter().any(|x: &String| x == trimmed) {
                    dedup.push(trimmed.to_string());
                }
            }
            self.account_ids = dedup;
            return;
        }

        let explicit_primary = self
            .primary_account_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        let primary_opt = explicit_primary.or_else(|| {
            self.account_ids
                .iter()
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .min_by_key(|acc_id| {
                    Self::resolve_account_exchange(acc_id, registry, false)
                        .map_or(99, exchange_anchor_rank)
                })
                .map(str::to_string)
        });

        let raw_targets = if !self.target_account_ids.is_empty() {
            &self.target_account_ids
        } else {
            &self.account_ids
        };

        let mut targets = Vec::new();
        for id in raw_targets {
            let trimmed = id.trim();
            if trimmed.is_empty() || primary_opt.as_deref() == Some(trimmed) {
                continue;
            }
            if !targets.iter().any(|x: &String| x == trimmed) {
                targets.push(trimmed.to_string());
            }
        }

        let mut all_ids = Vec::new();
        if let Some(ref p_id) = primary_opt {
            all_ids.push(p_id.clone());
        }
        for t_id in &targets {
            if !all_ids.contains(t_id) {
                all_ids.push(t_id.clone());
            }
        }

        self.primary_account_id = primary_opt;
        self.target_account_ids = targets;
        self.account_ids = all_ids;
    }

    /// 解析跨所策略当前生效的主交易所 `ExchangeId`。
    pub fn primary_exchange(&self, registry: Option<&AccountRegistry>) -> Option<ExchangeId> {
        if !self.archetype.is_cross_exchange() {
            return None;
        }
        let p_id = self
            .primary_account_id
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                self.account_ids
                    .iter()
                    .map(String::as_str)
                    .min_by_key(|id| {
                        Self::resolve_account_exchange(id, registry, false)
                            .map_or(99, exchange_anchor_rank)
                    })
            })?;
        Self::resolve_account_exchange(p_id, registry, true)
    }

    /// 解析跨所策略当前生效的套利目标交易所集合。
    pub fn target_exchanges(&self, registry: Option<&AccountRegistry>) -> Vec<ExchangeId> {
        if !self.archetype.is_cross_exchange() {
            return Vec::new();
        }
        let primary_ex = self.primary_exchange(registry);
        let source_ids: Vec<&str> = if !self.target_account_ids.is_empty() {
            self.target_account_ids.iter().map(String::as_str).collect()
        } else {
            let p_id = self.primary_account_id.as_deref();
            self.account_ids
                .iter()
                .map(String::as_str)
                .filter(|id| Some(*id) != p_id)
                .collect()
        };

        let mut out = Vec::new();
        for acc_id in source_ids {
            if let Some(ex) = Self::resolve_account_exchange(acc_id, registry, true) {
                if Some(ex) != primary_ex && !out.contains(&ex) {
                    out.push(ex);
                }
            }
        }
        out
    }

    /// 校验策略保存时的账户角色合法性：主从跨所策略需指定主从异所账户；多所网格衍生品策略需勾选 >= 2 家不同交易所账户。
    pub fn validate_account_roles(&self, registry: &AccountRegistry) -> Result<(), String> {
        if !self.archetype.is_cross_exchange() {
            if self.account_ids.is_empty() {
                return Err("请至少勾选 1 个运行交易所账户".to_string());
            }
            if self.archetype.is_multi_venue_mesh() {
                let mut distinct_ex = Vec::new();
                for acc_id in &self.account_ids {
                    if let Some(ex) = Self::resolve_account_exchange(acc_id, Some(registry), false)
                    {
                        if !distinct_ex.contains(&ex) {
                            distinct_ex.push(ex);
                        }
                    }
                }
                if distinct_ex.len() < 2 {
                    return Err(
                        "跨所双永续策略需至少勾选 2 家不同交易所账户以构建跨所对冲网格".to_string(),
                    );
                }
            }
            return Ok(());
        }
        let Some(ref p_id) = self.primary_account_id else {
            return Err("跨所策略必须指定 1 个主交易所账户（定价基准与对冲盘）".to_string());
        };
        let Some(p_ex) = Self::resolve_account_exchange(p_id, Some(registry), false) else {
            return Err(format!("主交易所账户 '{}' 不存在", p_id));
        };
        if self.target_account_ids.is_empty() {
            return Err("跨所策略请至少勾选 1 个套利目标交易所账户".to_string());
        }
        let has_distinct_target = self.target_account_ids.iter().any(|t_id| {
            Self::resolve_account_exchange(t_id, Some(registry), false)
                .is_some_and(|t_ex| t_ex != p_ex)
        });
        if !has_distinct_target {
            return Err(format!(
                "套利目标账户不能与主交易所 ({}) 同属一家交易所，请选择其他目标交易所账户",
                p_ex
            ));
        }
        Ok(())
    }

    /// 计算本轮保护周期内该策略的综合净盈亏（本周期已实现净盈亏 + 关联在途持仓浮动净盈亏）。
    pub fn tracked_net_pnl_since_arm(&self, open_unrealized_pnl_usd: Decimal) -> Decimal {
        (self.realized_pnl_usd - self.loss_guard_baseline_pnl_usd + open_unrealized_pnl_usd)
            .round_dp(4)
    }

    /// 计算本轮保护周期内该策略当前累计净亏损金额（未亏损时返回 `0`）。
    pub fn current_tracked_loss_usd(&self, open_unrealized_pnl_usd: Decimal) -> Decimal {
        (-self.tracked_net_pnl_since_arm(open_unrealized_pnl_usd))
            .max(Decimal::ZERO)
            .round_dp(4)
    }

    /// 计算距离触发单策略亏损保护的剩余可承受亏损额度（未开启单策略保护时返回 `None`）。
    pub fn remaining_loss_budget_usd(&self, open_unrealized_pnl_usd: Decimal) -> Option<Decimal> {
        if self.max_loss_usd <= Decimal::ZERO {
            return None;
        }
        let loss = self.current_tracked_loss_usd(open_unrealized_pnl_usd);
        Some((self.max_loss_usd - loss).max(Decimal::ZERO).round_dp(4))
    }

    /// Resolves the exact list of `ExchangeId`s permitted for this strategy instance from `self.account_ids`.
    pub fn allowed_exchanges(&self, registry: Option<&AccountRegistry>) -> Vec<ExchangeId> {
        let mut out = Vec::new();
        for acc_id in &self.account_ids {
            if let Some(ex) = Self::resolve_account_exchange(acc_id, registry, true) {
                if !out.contains(&ex) {
                    out.push(ex);
                }
            }
        }
        out
    }

    /// 校验候选机会是否在「算法类别 × 监控币对 × 主从交易所角色 × 绑定账户范围」四维命中当前策略实例（不套用最低净利门槛，供近阈值候选价差观测与正式触发判定复用）。
    pub fn matches_opportunity_route_scope(
        &self,
        opp: &crate::types::ArbitrageOpportunity,
        registry: Option<&AccountRegistry>,
    ) -> bool {
        use crate::types::StrategyKind;

        if !self.enabled {
            return false;
        }
        let rk = opp.route_key.as_str();
        let arch_matches = match opp.strategy {
            StrategyKind::Spatial => match self.archetype {
                StrategyArchetype::SpatialTakerTaker => {
                    !rk.starts_with("maker_taker:")
                        && !rk.starts_with("perp_spatial:")
                        && !rk.starts_with("basis_mr:")
                        && !rk.starts_with("quant_")
                }
                StrategyArchetype::SpatialMakerTaker => {
                    rk.starts_with("maker_taker:") || rk.starts_with("spatial:")
                }
                StrategyArchetype::PerpSpatialTaker => rk.starts_with("perp_spatial:"),
                StrategyArchetype::PerpBasisMeanReversion => rk.starts_with("basis_mr:"),
                StrategyArchetype::QuantCrossSectionalMomentum => rk.starts_with("quant_xs:"),
                StrategyArchetype::QuantSelfEvolvingMl => rk.starts_with("quant_ml:"),
                StrategyArchetype::VipVolumeRebalanceAssist => {
                    !rk.starts_with("maker_taker:")
                        && !rk.starts_with("basis_mr:")
                        && !rk.starts_with("quant_")
                }
                _ => false,
            },
            StrategyKind::FundingRate => match self.archetype {
                StrategyArchetype::DerivativesFundingLifecycle => !rk.starts_with("cross_funding:"),
                StrategyArchetype::CrossPerpFundingArb => rk.starts_with("cross_funding:"),
                _ => false,
            },
            StrategyKind::Triangular => match self.archetype {
                StrategyArchetype::AutoGraphTriangular => !rk.starts_with("stable_bridge:"),
                StrategyArchetype::StablecoinBridgeFx => rk.starts_with("stable_bridge:"),
                _ => false,
            },
            StrategyKind::Dislocation => match self.archetype {
                StrategyArchetype::DislocationWickSniper => !rk.starts_with("quant_"),
                StrategyArchetype::QuantMicroObiReversal => rk.starts_with("quant_obi:"),
                StrategyArchetype::QuantVolatilityBreakout => rk.starts_with("quant_breakout:"),
                StrategyArchetype::QuantOnchainLiquidationCascade => {
                    rk.starts_with("quant_hl_cascade:")
                }
                _ => false,
            },
        };
        if !arch_matches {
            return false;
        }

        let sym_matches = if opp.strategy == StrategyKind::Triangular {
            opp.legs.iter().any(|l| self.symbols.contains(&l.symbol))
        } else {
            opp.legs
                .first()
                .is_some_and(|l| self.symbols.contains(&l.symbol))
        };
        if !sym_matches {
            return false;
        }

        if self.archetype.is_cross_exchange() {
            if let Some(primary_ex) = self.primary_exchange(registry) {
                let target_exs = self.target_exchanges(registry);
                if !target_exs.is_empty()
                    && !arb_types::cross_exchange_legs_match_roles(
                        self.archetype.as_key(),
                        opp,
                        primary_ex,
                        &target_exs,
                    )
                {
                    return false;
                }
            }
        }

        if !self.account_ids.is_empty() {
            let allowed_ex = self.allowed_exchanges(registry);
            if allowed_ex.is_empty()
                || !opp
                    .legs
                    .iter()
                    .all(|leg| allowed_ex.contains(&leg.exchange))
            {
                return false;
            }
        }
        true
    }

    /// Enforces 3D `(Exchange/Account × Symbol × StrategyArchetype × MinSpread)` scoping so
    /// Exchange A's BTC can run Strategy A while Exchange B's BTC runs Strategy B without cross-firing.
    pub fn matches_opportunity(
        &self,
        opp: &crate::types::ArbitrageOpportunity,
        registry: Option<&AccountRegistry>,
    ) -> bool {
        use crate::types::StrategyKind;
        self.matches_opportunity_route_scope(opp, registry)
            && (opp.strategy == StrategyKind::FundingRate
                || opp.net_edge_bps >= self.min_net_spread_bps)
    }

    /// 判断实盘或模拟成交回报是否归属当前策略实例（同时核对币对、策略大类及成交腿所在交易所集合）。
    pub fn matches_execution_report(
        &self,
        exec: &crate::types::ExecutionReport,
        registry: Option<&AccountRegistry>,
    ) -> bool {
        use crate::types::StrategyKind;

        let primary_sym = exec
            .leg_results
            .first()
            .map(|l| l.symbol.as_str())
            .unwrap_or("");
        if !primary_sym.is_empty() && !self.symbols.iter().any(|s| s == primary_sym) {
            return false;
        }
        let kind_ok = match exec.strategy {
            StrategyKind::Spatial => matches!(
                self.archetype,
                StrategyArchetype::SpatialTakerTaker
                    | StrategyArchetype::SpatialMakerTaker
                    | StrategyArchetype::PerpSpatialTaker
                    | StrategyArchetype::PerpBasisMeanReversion
                    | StrategyArchetype::VipVolumeRebalanceAssist
                    | StrategyArchetype::QuantCrossSectionalMomentum
                    | StrategyArchetype::QuantSelfEvolvingMl
            ),
            StrategyKind::FundingRate => matches!(
                self.archetype,
                StrategyArchetype::DerivativesFundingLifecycle
                    | StrategyArchetype::CrossPerpFundingArb
            ),
            StrategyKind::Triangular => matches!(
                self.archetype,
                StrategyArchetype::AutoGraphTriangular | StrategyArchetype::StablecoinBridgeFx
            ),
            StrategyKind::Dislocation => matches!(
                self.archetype,
                StrategyArchetype::DislocationWickSniper
                    | StrategyArchetype::QuantMicroObiReversal
                    | StrategyArchetype::QuantVolatilityBreakout
                    | StrategyArchetype::QuantOnchainLiquidationCascade
            ),
        };
        if !kind_ok {
            return false;
        }
        if !self.account_ids.is_empty() && !exec.leg_results.is_empty() {
            let allowed_ex = self.allowed_exchanges(registry);
            if !allowed_ex.is_empty()
                && !exec
                    .leg_results
                    .iter()
                    .all(|leg| allowed_ex.contains(&leg.exchange))
            {
                return false;
            }
        }
        true
    }
}

const INSTANCE_RECENT_CANDIDATES_CAP: usize = 12;
const INSTANCE_RECENT_EXECUTIONS_CAP: usize = 15;

/// 内存中维护的单策略实例运行态遥测累加器（追踪双所候选价差、距开单门槛进度及专属成交流水）。
#[derive(Debug, Clone, Default)]
struct InstanceRuntimeAccumulator {
    candidates_scanned_count: u64,
    qualified_triggers_count: u64,
    best_candidate_edge_bps: Option<Decimal>,
    best_candidate_symbol: Option<String>,
    last_candidate_edge_bps: Option<Decimal>,
    last_candidate_symbol: Option<String>,
    last_candidate_route: Option<String>,
    last_candidate_at_ms: Option<i64>,
    filled_trades_count: u64,
    rolled_back_trades_count: u64,
    cumulative_fees_usd: Decimal,
    last_execution_at_ms: Option<i64>,
    recent_candidates: std::collections::VecDeque<crate::types::ArbitrageOpportunity>,
    recent_executions: std::collections::VecDeque<crate::types::ExecutionReport>,
}

/// 面向管理台与观测台的策略实例运行实况详情视图（让用户直观看到实盘策略当前运行节点、双所延迟、最近扫描差价距触发门槛的距离及每一笔成交）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InstanceLiveMonitorView {
    pub instance_id: String,
    pub name: String,
    pub archetype: StrategyArchetype,
    pub stage: InstanceLifecycleStage,
    pub enabled: bool,
    pub assigned_node_id: Option<String>,
    pub assigned_region: Option<String>,
    pub node_online: bool,
    pub bound_exchanges: Vec<ExchangeId>,
    pub venue_rtts_ms: Vec<(ExchangeId, u64)>,
    #[serde(default)]
    pub symbols: Vec<String>,
    pub symbols_count: usize,
    #[serde(default)]
    pub uses_spot: bool,
    #[serde(default)]
    pub uses_perp: bool,
    pub allocated_capital_usd: Decimal,
    pub order_notional_usd: Decimal,
    pub min_net_spread_bps: Decimal,
    pub candidates_scanned_count: u64,
    pub qualified_triggers_count: u64,
    pub best_candidate_edge_bps: Option<Decimal>,
    pub best_candidate_symbol: Option<String>,
    pub last_candidate_edge_bps: Option<Decimal>,
    pub last_candidate_symbol: Option<String>,
    pub last_candidate_route: Option<String>,
    pub last_candidate_at_ms: Option<i64>,
    pub filled_trades_count: u64,
    pub rolled_back_trades_count: u64,
    pub realized_pnl_usd: Decimal,
    pub cumulative_fees_usd: Decimal,
    #[serde(default)]
    pub max_loss_usd: Decimal,
    #[serde(default)]
    pub loss_protection_action: LossProtectionAction,
    #[serde(default)]
    pub current_tracked_loss_usd: Decimal,
    #[serde(default)]
    pub loss_guard_tripped: bool,
    #[serde(default)]
    pub loss_guard_reason: Option<String>,
    #[serde(default)]
    pub target_leverage: Decimal,
    #[serde(default)]
    pub pause_new_orders: bool,
    pub last_execution_at_ms: Option<i64>,
    pub recent_candidates: Vec<crate::types::ArbitrageOpportunity>,
    pub recent_executions: Vec<crate::types::ExecutionReport>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StrategyPresetTemplate {
    pub template_id: String,
    pub title_zh: String,
    pub title_en: String,
    pub description_zh: String,
    pub description_en: String,
    pub archetype: StrategyArchetype,
    pub recommended_depth: DepthTier,
    pub min_net_spread_bps: Decimal,
    pub default_notional_usd: Decimal,
    pub risk_profile: String,
}

/// Automatically discovers all valid 3-asset closed triangular loops (`Quote -> A -> B -> Quote`)
/// from a set of available `BASE/QUOTE` spot pairs using directed graph traversal!
pub fn discover_triangular_cycles(
    available_symbols: &[String],
    anchor_quotes: &[&str],
) -> Vec<TriangularCycleConfig> {
    let pair_set: HashSet<String> = available_symbols
        .iter()
        .map(|s| s.trim().to_uppercase())
        .collect();

    let mut adjacency: HashMap<String, Vec<String>> = HashMap::new();
    for sym in &pair_set {
        if let Some((base, quote)) = split_symbol(sym) {
            adjacency
                .entry(base.to_string())
                .or_default()
                .push(quote.to_string());
            adjacency
                .entry(quote.to_string())
                .or_default()
                .push(base.to_string());
        }
    }

    let find_pair = |x: &str, y: &str| -> Option<String> {
        let p1 = format!("{}/{}", x, y);
        if pair_set.contains(&p1) {
            return Some(p1);
        }
        let p2 = format!("{}/{}", y, x);
        if pair_set.contains(&p2) {
            return Some(p2);
        }
        None
    };

    let mut seen_canonical = HashSet::new();
    let mut cycles = Vec::new();

    for &q in anchor_quotes {
        let quote = q.to_uppercase();
        let Some(neighbors_a) = adjacency.get(&quote) else {
            continue;
        };
        for a in neighbors_a {
            if a == &quote {
                continue;
            }
            let Some(neighbors_b) = adjacency.get(a) else {
                continue;
            };
            for b in neighbors_b {
                if b == &quote || b == a {
                    continue;
                }
                // Check edge back to quote, specifically matching standard `A/QUOTE`, `B/A`, `B/QUOTE` structure
                let leg1 = format!("{}/{}", a, quote);
                let leg2 = format!("{}/{}", b, a);
                let leg3 = format!("{}/{}", b, quote);
                if pair_set.contains(&leg1) && pair_set.contains(&leg2) && pair_set.contains(&leg3)
                {
                    let key = format!("{}-{}-{}", quote, a, b);
                    if seen_canonical.insert(key.clone()) {
                        cycles.push(TriangularCycleConfig {
                            name: key,
                            quote_asset: quote.clone(),
                            intermediate_a: a.clone(),
                            intermediate_b: b.clone(),
                            leg1_symbol: leg1,
                            leg2_symbol: leg2,
                            leg3_symbol: leg3,
                        });
                    }
                } else if let (Some(_), Some(_), Some(_)) =
                    (find_pair(a, &quote), find_pair(b, a), find_pair(b, &quote))
                {
                    // Handled when (a, b) is visited in canonical quote/base order
                }
            }
        }
    }

    cycles.sort_by(|x, y| x.name.cmp(&y.name));
    cycles
}

#[derive(Clone)]
pub struct RuleAndInstanceEngine {
    rules: Arc<RwLock<HashMap<String, SymbolRoutingRule>>>,
    instances: Arc<RwLock<HashMap<String, StrategyInstance>>>,
    runtime_acc: Arc<RwLock<HashMap<String, InstanceRuntimeAccumulator>>>,
    db: Option<crate::persistence::RelationalStore>,
}

impl Default for RuleAndInstanceEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl RuleAndInstanceEngine {
    pub fn new() -> Self {
        Self::new_with_db_and_seed(None, false)
    }

    pub fn new_with_db(db: Option<crate::persistence::RelationalStore>) -> Self {
        Self::new_with_db_and_seed(db, false)
    }

    /// 初始化币对路由规则与策略实例引擎，仅当 `seed_demo_data` 显式为 `true` 时在空库注入演示规则与策略。
    pub fn new_with_db_and_seed(
        db: Option<crate::persistence::RelationalStore>,
        seed_demo_data: bool,
    ) -> Self {
        let eng = Self {
            rules: Arc::new(RwLock::new(HashMap::new())),
            instances: Arc::new(RwLock::new(HashMap::new())),
            runtime_acc: Arc::new(RwLock::new(HashMap::new())),
            db,
        };

        let mut loaded_rules = 0usize;
        let mut loaded_instances = 0usize;
        if let Some(ref store) = eng.db {
            if let Ok(rows) = store.load_rules_json() {
                let mut r_guard = eng.rules.write();
                for raw in rows {
                    if let Ok(r) = serde_json::from_str::<SymbolRoutingRule>(&raw) {
                        r_guard.insert(r.symbol.clone(), r);
                        loaded_rules += 1;
                    }
                }
            }
            if let Ok(rows) = store.load_instances_json() {
                let mut i_guard = eng.instances.write();
                for raw in rows {
                    if let Ok(mut inst) = serde_json::from_str::<StrategyInstance>(&raw) {
                        inst.normalize_account_roles(None);
                        i_guard.insert(inst.instance_id.clone(), inst);
                        loaded_instances += 1;
                    }
                }
            }
        }

        if seed_demo_data && loaded_rules == 0 && loaded_instances == 0 {
            eng.seed_defaults();
            eng.flush_all_to_db();
        }
        eng
    }

    fn persist_rule(&self, rule: &SymbolRoutingRule) {
        if let Some(ref store) = self.db {
            if let Ok(json_str) = serde_json::to_string(rule) {
                let _ = store.upsert_rule_json(
                    &rule.symbol,
                    rule.enabled,
                    chrono::Utc::now().timestamp_millis(),
                    &json_str,
                );
            }
        }
    }

    fn persist_instance(&self, inst: &StrategyInstance) {
        if let Some(ref store) = self.db {
            let arch = serde_json::to_value(inst.archetype)
                .ok()
                .and_then(|v| v.as_str().map(str::to_string))
                .unwrap_or_else(|| format!("{:?}", inst.archetype));
            if let Ok(json_str) = serde_json::to_string(inst) {
                let _ = store.upsert_instance_json(
                    &inst.instance_id,
                    &arch,
                    chrono::Utc::now().timestamp_millis(),
                    &json_str,
                );
            }
        }
    }

    pub fn flush_all_to_db(&self) {
        let rules_snap: Vec<SymbolRoutingRule> = self.rules.read().values().cloned().collect();
        for r in &rules_snap {
            self.persist_rule(r);
        }
        let inst_snap: Vec<StrategyInstance> = self.instances.read().values().cloned().collect();
        for i in &inst_snap {
            self.persist_instance(i);
        }
    }

    fn seed_defaults(&self) {
        let default_rules = vec![
            SymbolRoutingRule {
                symbol: "BTC/USDT".to_string(),
                enabled: true,
                category_tag: "MAJOR".to_string(),
                spot_account_ids: vec![
                    "bn-main".to_string(),
                    "okx-uta-01".to_string(),
                    "bybit-uta-01".to_string(),
                    "astralx-main".to_string(),
                    "hotcoin-main".to_string(),
                ],
                perp_account_ids: vec![
                    "bn-main".to_string(),
                    "okx-uta-01".to_string(),
                    "bybit-uta-01".to_string(),
                    "astralx-main".to_string(),
                    "hotcoin-main".to_string(),
                ],
                blocked_directions: vec![],
                depth_tier_override: Some(DepthTier::Bbo),
                min_net_spread_bps_override: Some(dec!(3.8)),
                max_order_usd_override: Some(dec!(5000)),
                slippage_bps_override: Some(dec!(1.0)),
            },
            SymbolRoutingRule {
                symbol: "ETH/USDT".to_string(),
                enabled: true,
                category_tag: "MAJOR".to_string(),
                spot_account_ids: vec![
                    "bn-main".to_string(),
                    "okx-uta-01".to_string(),
                    "bybit-uta-01".to_string(),
                    "astralx-main".to_string(),
                    "hotcoin-main".to_string(),
                ],
                perp_account_ids: vec![
                    "bn-main".to_string(),
                    "okx-uta-01".to_string(),
                    "bybit-uta-01".to_string(),
                    "astralx-main".to_string(),
                    "hotcoin-main".to_string(),
                ],
                blocked_directions: vec![],
                depth_tier_override: Some(DepthTier::L2Top5),
                min_net_spread_bps_override: Some(dec!(4.2)),
                max_order_usd_override: Some(dec!(4000)),
                slippage_bps_override: Some(dec!(1.2)),
            },
            SymbolRoutingRule {
                symbol: "SOL/USDT".to_string(),
                enabled: true,
                category_tag: "MAJOR".to_string(),
                spot_account_ids: vec![
                    "bn-main".to_string(),
                    "okx-uta-01".to_string(),
                    "bybit-uta-01".to_string(),
                    "astralx-main".to_string(),
                    "hotcoin-main".to_string(),
                ],
                perp_account_ids: vec![
                    "bn-main".to_string(),
                    "okx-uta-01".to_string(),
                    "bybit-uta-01".to_string(),
                    "astralx-main".to_string(),
                    "hotcoin-main".to_string(),
                ],
                blocked_directions: vec![],
                depth_tier_override: Some(DepthTier::L2Top5),
                min_net_spread_bps_override: Some(dec!(5.0)),
                max_order_usd_override: Some(dec!(2500)),
                slippage_bps_override: Some(dec!(1.5)),
            },
            SymbolRoutingRule {
                symbol: "ARB/USDT".to_string(),
                enabled: true,
                category_tag: "ALTCOIN".to_string(),
                spot_account_ids: vec![
                    "bn-main".to_string(),
                    "bybit-uta-01".to_string(),
                    "astralx-main".to_string(),
                    "hotcoin-main".to_string(),
                ],
                perp_account_ids: vec![
                    "bn-main".to_string(),
                    "bybit-uta-01".to_string(),
                    "astralx-main".to_string(),
                    "hotcoin-main".to_string(),
                ],
                blocked_directions: vec![],
                depth_tier_override: Some(DepthTier::L2Top20),
                min_net_spread_bps_override: Some(dec!(7.5)),
                max_order_usd_override: Some(dec!(1200)),
                slippage_bps_override: Some(dec!(2.5)),
            },
            SymbolRoutingRule {
                symbol: "XRP/USDT".to_string(),
                enabled: false, // Disabled by default -> pruned by SubscriptionGovernor!
                category_tag: "ALTCOIN".to_string(),
                spot_account_ids: vec!["bn-main".to_string(), "okx-uta-01".to_string()],
                perp_account_ids: vec!["okx-uta-01".to_string()],
                blocked_directions: vec![],
                depth_tier_override: Some(DepthTier::L2Top20),
                min_net_spread_bps_override: Some(dec!(6.5)),
                max_order_usd_override: Some(dec!(1500)),
                slippage_bps_override: Some(dec!(2.0)),
            },
            SymbolRoutingRule {
                symbol: "DOGE/USDT".to_string(),
                enabled: false,
                category_tag: "ALTCOIN".to_string(),
                spot_account_ids: vec!["bn-main".to_string(), "bybit-uta-01".to_string()],
                perp_account_ids: vec!["bybit-uta-01".to_string()],
                blocked_directions: vec![],
                depth_tier_override: Some(DepthTier::L2Top20),
                min_net_spread_bps_override: Some(dec!(7.0)),
                max_order_usd_override: Some(dec!(1000)),
                slippage_bps_override: Some(dec!(2.0)),
            },
            SymbolRoutingRule {
                symbol: "ETH/BTC".to_string(),
                enabled: true,
                category_tag: "CROSS".to_string(),
                spot_account_ids: vec!["bn-main".to_string(), "okx-uta-01".to_string()],
                perp_account_ids: vec![],
                blocked_directions: vec![],
                depth_tier_override: Some(DepthTier::L2Top5),
                min_net_spread_bps_override: None,
                max_order_usd_override: Some(dec!(2000)),
                slippage_bps_override: None,
            },
            SymbolRoutingRule {
                symbol: "SOL/BTC".to_string(),
                enabled: true,
                category_tag: "CROSS".to_string(),
                spot_account_ids: vec!["bn-main".to_string()],
                perp_account_ids: vec![],
                blocked_directions: vec![],
                depth_tier_override: Some(DepthTier::L2Top5),
                min_net_spread_bps_override: None,
                max_order_usd_override: Some(dec!(1500)),
                slippage_bps_override: None,
            },
            SymbolRoutingRule {
                symbol: "SOL/ETH".to_string(),
                enabled: true,
                category_tag: "CROSS".to_string(),
                spot_account_ids: vec!["bn-main".to_string()],
                perp_account_ids: vec![],
                blocked_directions: vec![],
                depth_tier_override: Some(DepthTier::L2Top5),
                min_net_spread_bps_override: None,
                max_order_usd_override: Some(dec!(1500)),
                slippage_bps_override: None,
            },
        ];

        let mut r_guard = self.rules.write();
        for r in default_rules {
            r_guard.insert(r.symbol.clone(), r);
        }

        let default_instances = vec![
            StrategyInstance {
                instance_id: "inst-majors-bbo".to_string(),
                name: "Majors High-Freq Spatial (IOC)".to_string(),
                archetype: StrategyArchetype::SpatialTakerTaker,
                stage: InstanceLifecycleStage::ProductionLive,
                enabled: true,
                allocated_capital_usd: dec!(30000),
                symbols: vec![
                    "BTC/USDT".to_string(),
                    "ETH/USDT".to_string(),
                    "SOL/USDT".to_string(),
                ],
                account_ids: vec![
                    "bn-main".to_string(),
                    "okx-uta-01".to_string(),
                    "bybit-uta-01".to_string(),
                    "astralx-main".to_string(),
                    "hotcoin-main".to_string(),
                ],
                primary_account_id: Some("bn-main".to_string()),
                target_account_ids: vec![
                    "okx-uta-01".to_string(),
                    "bybit-uta-01".to_string(),
                    "astralx-main".to_string(),
                    "hotcoin-main".to_string(),
                ],
                depth_tier: DepthTier::Bbo,
                min_net_spread_bps: dec!(4.2),
                order_notional_usd: dec!(1500),
                maker_timeout_ms: 0,
                twap_slice_usd: dec!(1500),
                max_breakeven_days: dec!(2.0),
                daily_fee_budget_usd: Decimal::ZERO,
                realized_pnl_usd: Decimal::ZERO,
                trades_count: 0,
                shadow_signals_count: 0,
                alpha_decay_50ms_survival_pct: dec!(86.4),
                ..Default::default()
            },
            StrategyInstance {
                instance_id: "inst-alt-maker-taker".to_string(),
                name: "Altcoin Lead-Lag Maker-Taker".to_string(),
                archetype: StrategyArchetype::SpatialMakerTaker,
                stage: InstanceLifecycleStage::ShadowPaper,
                enabled: true,
                allocated_capital_usd: dec!(12000),
                symbols: vec!["ARB/USDT".to_string(), "SOL/USDT".to_string()],
                account_ids: vec![
                    "bn-main".to_string(),
                    "bybit-uta-01".to_string(),
                    "astralx-main".to_string(),
                    "hotcoin-main".to_string(),
                ],
                primary_account_id: Some("bn-main".to_string()),
                target_account_ids: vec![
                    "bybit-uta-01".to_string(),
                    "astralx-main".to_string(),
                    "hotcoin-main".to_string(),
                ],
                depth_tier: DepthTier::L2Top20,
                min_net_spread_bps: dec!(2.5),
                order_notional_usd: dec!(800),
                maker_timeout_ms: 2200,
                twap_slice_usd: dec!(800),
                max_breakeven_days: dec!(2.0),
                daily_fee_budget_usd: Decimal::ZERO,
                realized_pnl_usd: Decimal::ZERO,
                trades_count: 0,
                shadow_signals_count: 0,
                alpha_decay_50ms_survival_pct: dec!(91.2),
                ..Default::default()
            },
            StrategyInstance {
                instance_id: "inst-uta-funding-carry".to_string(),
                name: "UTA Delta-Neutral Funding Carry (TWAP)".to_string(),
                archetype: StrategyArchetype::DerivativesFundingLifecycle,
                stage: InstanceLifecycleStage::ProductionLive,
                enabled: true,
                allocated_capital_usd: dec!(40000),
                symbols: vec!["ETH/USDT".to_string(), "SOL/USDT".to_string()],
                account_ids: vec![
                    "okx-uta-01".to_string(),
                    "bybit-uta-01".to_string(),
                    "astralx-main".to_string(),
                    "hotcoin-main".to_string(),
                ],
                primary_account_id: None,
                target_account_ids: Vec::new(),
                depth_tier: DepthTier::L2Top5,
                min_net_spread_bps: dec!(2.5),
                order_notional_usd: dec!(2000),
                maker_timeout_ms: 0,
                twap_slice_usd: dec!(1000),
                max_breakeven_days: dec!(2.5),
                daily_fee_budget_usd: Decimal::ZERO,
                realized_pnl_usd: Decimal::ZERO,
                trades_count: 0,
                shadow_signals_count: 0,
                alpha_decay_50ms_survival_pct: dec!(95.8),
                ..Default::default()
            },
            StrategyInstance {
                instance_id: "inst-bn-graph-tri".to_string(),
                name: "Binance Auto-Graph Triangular".to_string(),
                archetype: StrategyArchetype::AutoGraphTriangular,
                stage: InstanceLifecycleStage::ProductionLive,
                enabled: true,
                allocated_capital_usd: dec!(15000),
                symbols: vec![
                    "BTC/USDT".to_string(),
                    "ETH/USDT".to_string(),
                    "SOL/USDT".to_string(),
                    "ETH/BTC".to_string(),
                    "SOL/BTC".to_string(),
                    "SOL/ETH".to_string(),
                ],
                account_ids: vec!["bn-main".to_string()],
                primary_account_id: None,
                target_account_ids: Vec::new(),
                depth_tier: DepthTier::L2Top5,
                min_net_spread_bps: dec!(3.5),
                order_notional_usd: dec!(1200),
                maker_timeout_ms: 0,
                twap_slice_usd: dec!(1200),
                max_breakeven_days: dec!(1.0),
                daily_fee_budget_usd: Decimal::ZERO,
                realized_pnl_usd: Decimal::ZERO,
                trades_count: 0,
                shadow_signals_count: 0,
                alpha_decay_50ms_survival_pct: dec!(82.0),
                ..Default::default()
            },
            StrategyInstance {
                instance_id: "inst-wick-dislocation-sniper".to_string(),
                name: "Anchor-Target Wick & Dislocation Sniper".to_string(),
                archetype: StrategyArchetype::DislocationWickSniper,
                stage: InstanceLifecycleStage::ProductionLive,
                enabled: true,
                allocated_capital_usd: dec!(8000),
                symbols: vec![
                    "SOL/USDT".to_string(),
                    "ETH/USDT".to_string(),
                    "ARB/USDT".to_string(),
                ],
                account_ids: vec![
                    "bn-main".to_string(),
                    "okx-uta-01".to_string(),
                    "bybit-uta-01".to_string(),
                    "astralx-main".to_string(),
                    "hotcoin-main".to_string(),
                ],
                primary_account_id: Some("bn-main".to_string()),
                target_account_ids: vec![
                    "okx-uta-01".to_string(),
                    "bybit-uta-01".to_string(),
                    "astralx-main".to_string(),
                    "hotcoin-main".to_string(),
                ],
                depth_tier: DepthTier::L2Top20,
                min_net_spread_bps: dec!(160.0),
                order_notional_usd: dec!(800),
                maker_timeout_ms: 0,
                twap_slice_usd: dec!(800),
                max_breakeven_days: dec!(0.5),
                daily_fee_budget_usd: Decimal::ZERO,
                realized_pnl_usd: Decimal::ZERO,
                trades_count: 0,
                shadow_signals_count: 0,
                alpha_decay_50ms_survival_pct: dec!(93.5),
                ..Default::default()
            },
        ];

        let mut i_guard = self.instances.write();
        for inst in default_instances {
            i_guard.insert(inst.instance_id.clone(), inst);
        }
    }

    pub fn preset_templates() -> Vec<StrategyPresetTemplate> {
        vec![
            StrategyPresetTemplate {
                template_id: "tpl-conservative-carry".to_string(),
                title_zh: "稳健期现/双永续吃息模板 (UTA 推荐)".to_string(),
                title_en: "Conservative UTA Cash & Carry Yield".to_string(),
                description_zh: "自动筛选回本周期 ≤ 2.5 天且年化 ≥ 25% 的合约，TWAP 分批建仓并开启强平距离自动减仓保护。".to_string(),
                description_en: "Filters contracts with break-even <= 2.5 days & APR >= 25%, using TWAP entry slicing and liquidation auto-deleverage.".to_string(),
                archetype: StrategyArchetype::DerivativesFundingLifecycle,
                recommended_depth: DepthTier::L2Top5,
                min_net_spread_bps: dec!(2.5),
                default_notional_usd: dec!(2000),
                risk_profile: "LOW_RISK".to_string(),
            },
            StrategyPresetTemplate {
                template_id: "tpl-majors-bbo-ioc".to_string(),
                title_zh: "主流币 BBO 极速跨所吃单模板".to_string(),
                title_en: "Majors BBO Ultra-Low-Latency Spatial".to_string(),
                description_zh: "仅订阅 BTC/ETH/SOL 最优一档极速流 (BBO)，双腿并发 IOC 滑点保护单 + 库存偏斜自动纠偏。".to_string(),
                description_en: "Subscribes to BBO tick-by-tick streams on majors with dual IOC limit protection and dynamic inventory skew bias.".to_string(),
                archetype: StrategyArchetype::SpatialTakerTaker,
                recommended_depth: DepthTier::Bbo,
                min_net_spread_bps: dec!(4.0),
                default_notional_usd: dec!(1500),
                risk_profile: "BALANCED".to_string(),
            },
            StrategyPresetTemplate {
                template_id: "tpl-alt-maker-taker".to_string(),
                title_zh: "山寨币主从挂单对冲模板 (Maker-Taker)".to_string(),
                title_en: "Altcoin Lead-Lag Maker-Taker".to_string(),
                description_zh: "在从属所挂 Post-Only 享低费率/返佣，高波动自动撤单，成交后毫秒级在主导所 IOC 对冲。".to_string(),
                description_en: "Rests Post-Only limit orders on follower venue for maker rebates, auto-cancels on volatility spikes, and hedges instantly.".to_string(),
                archetype: StrategyArchetype::SpatialMakerTaker,
                recommended_depth: DepthTier::L2Top20,
                min_net_spread_bps: dec!(2.2),
                default_notional_usd: dec!(800),
                risk_profile: "MODERATE".to_string(),
            },
            StrategyPresetTemplate {
                template_id: "tpl-dislocation-wick-sniper".to_string(),
                title_zh: "主从盘价格脱钩与插针回归狙击模板".to_string(),
                title_en: "Anchor-Target Wick & Dislocation Sniper".to_string(),
                description_zh: "以 Binance+OKX 双大所共识价为标尺，专门捕捉薄流动性所 1.6%~12% 插针错价，强制校验充提开放并秒开大所合约反向锁仓。".to_string(),
                description_en: "Snipes 1.6%~12% flash-wick & stale-quote dislocations against Binance+OKX dual-anchor consensus, enforcing open-wallet checks and instant 1x Perp delta-lock.".to_string(),
                archetype: StrategyArchetype::DislocationWickSniper,
                recommended_depth: DepthTier::L2Top20,
                min_net_spread_bps: dec!(160.0),
                default_notional_usd: dec!(800),
                risk_profile: "HIGH_ALPHA_HEDGED".to_string(),
            },
            StrategyPresetTemplate {
                template_id: "tpl-cross-perp-funding".to_string(),
                title_zh: "跨所双永续资金费率差套利模板 (高频机会推荐)".to_string(),
                title_en: "Cross-Venue Dual-Perp Funding Differential".to_string(),
                description_zh: "在负费率/低费率交易所做多永续 + 在正费率/高费率交易所做空永续，多空双向吃息，双腿合约低手续费且无需现货底仓。".to_string(),
                description_en: "Longs Perp on negative/low-funding venue and shorts Perp on positive/high-funding venue to capture funding spread on both legs.".to_string(),
                archetype: StrategyArchetype::CrossPerpFundingArb,
                recommended_depth: DepthTier::L2Top5,
                min_net_spread_bps: dec!(1.8),
                default_notional_usd: dec!(1200),
                risk_profile: "LOW_RISK".to_string(),
            },
            StrategyPresetTemplate {
                template_id: "tpl-perp-spatial-ioc".to_string(),
                title_zh: "跨所双永续极速价差套利模板 (免底仓低手续费)".to_string(),
                title_en: "Cross-Venue Dual-Perp Spatial Arbitrage".to_string(),
                description_zh: "双边均使用永续合约并发吃单，总手续费仅约 10 bps（比跨所现货省 60%+），无需预先在各所囤币即可双向捕捉山寨币滞后价差。".to_string(),
                description_en: "Executes concurrent Perp Long + Perp Short across exchanges with ~60% lower fee hurdle than Spot and zero pre-funded coin inventory.".to_string(),
                archetype: StrategyArchetype::PerpSpatialTaker,
                recommended_depth: DepthTier::L2Top5,
                min_net_spread_bps: dec!(2.0),
                default_notional_usd: dec!(1000),
                risk_profile: "BALANCED".to_string(),
            },
            StrategyPresetTemplate {
                template_id: "tpl-perp-basis-zscore".to_string(),
                title_zh: "跨所永续基差 Z-Score 均值回归模板".to_string(),
                title_en: "Cross-Perp Spread Z-Score Mean-Reversion".to_string(),
                description_zh: "实时跟踪各交易所永续价差滚动均值与标准差，当 Z-Score ≥ 2.2 发生统计偏离时反向双边锁仓，回归均值落袋。".to_string(),
                description_en: "Tracks rolling Perp spread mean and std-dev across exchanges, entering delta-neutral trades when Z-Score >= 2.2.".to_string(),
                archetype: StrategyArchetype::PerpBasisMeanReversion,
                recommended_depth: DepthTier::L2Top5,
                min_net_spread_bps: dec!(2.0),
                default_notional_usd: dec!(1000),
                risk_profile: "MODERATE".to_string(),
            },
            StrategyPresetTemplate {
                template_id: "tpl-stablecoin-bridge-fx".to_string(),
                title_zh: "稳定币桥梁隐含汇率套利模板 (USDC/FDUSD 低费环)".to_string(),
                title_en: "Zero/Low-Fee Stablecoin Bridge Implied FX".to_string(),
                description_zh: "利用交易所 USDC/USDT、FDUSD/USDT 零费或超低费稳定币通道，捕捉同一币种在 USDT 与 USDC/FDUSD 计价盘之间的隐含汇率滞后。".to_string(),
                description_en: "Exploits implied FX lag between USDT and USDC/FDUSD spot books using zero/low-fee stablecoin conversion legs.".to_string(),
                archetype: StrategyArchetype::StablecoinBridgeFx,
                recommended_depth: DepthTier::L2Top5,
                min_net_spread_bps: dec!(1.2),
                default_notional_usd: dec!(1200),
                risk_profile: "LOW_RISK".to_string(),
            },
            StrategyPresetTemplate {
                template_id: "tpl-vip-volume-assist".to_string(),
                title_zh: "VIP 晋升刷量与零提币费跨所搬仓模板".to_string(),
                title_en: "VIP Volume Farming & Zero-Fee Rebalancer".to_string(),
                description_zh: "在严格日手续费预算上限内捕捉微利/保本价差，安全冲刺交易所 VIP 费率等级或平衡跨所头寸。".to_string(),
                description_en: "Executes near-zero spread routes within a strict daily fee burn budget to unlock higher VIP tiers or migrate inventory.".to_string(),
                archetype: StrategyArchetype::VipVolumeRebalanceAssist,
                recommended_depth: DepthTier::Bbo,
                min_net_spread_bps: dec!(-0.2),
                default_notional_usd: dec!(1000),
                risk_profile: "UTILITY".to_string(),
            },
            StrategyPresetTemplate {
                template_id: "tpl-quant-xs-momentum".to_string(),
                title_zh: "量化多空截面强弱对冲模板 (VIP0 友好)".to_string(),
                title_en: "Quant Cross-Sectional L/S Momentum Basket".to_string(),
                description_zh: "按风险调整动量 + 盘口支撑 - 资金费率拥挤度对全市场永续合约截面打分，等市值做多最强币 + 做空最弱币剥离大盘涨跌风险。".to_string(),
                description_en: "Scores all Perp pairs by risk-adjusted momentum, L2 support, and funding crowding, pairing equal-notional Long Strongest + Short Weakest.".to_string(),
                archetype: StrategyArchetype::QuantCrossSectionalMomentum,
                recommended_depth: DepthTier::L2Top20,
                min_net_spread_bps: dec!(8.0),
                default_notional_usd: dec!(1000),
                risk_profile: "MARKET_NEUTRAL_QUANT".to_string(),
            },
            StrategyPresetTemplate {
                template_id: "tpl-quant-obi-reversal".to_string(),
                title_zh: "量化微观盘口失衡与超调反转模板".to_string(),
                title_en: "Quant Microstructure OBI & Z-Score Reversal".to_string(),
                description_zh: "捕捉 5 分钟 Z-Score ≥ 2.15 短时极端急跌/急拉且前 10 档逆向挂单墙开始吸收抛压的高盈亏比均值回归信号。".to_string(),
                description_en: "Captures short-term Z-Score >= 2.15 oversold/overbought extremes confirmed by L2 Top-10 orderbook absorption.".to_string(),
                archetype: StrategyArchetype::QuantMicroObiReversal,
                recommended_depth: DepthTier::L2Top20,
                min_net_spread_bps: dec!(6.0),
                default_notional_usd: dec!(1000),
                risk_profile: "MEAN_REVERSION_QUANT".to_string(),
            },
            StrategyPresetTemplate {
                template_id: "tpl-quant-vol-breakout".to_string(),
                title_zh: "量化波动率通道突破与跨所共振 CTA 模板".to_string(),
                title_en: "Quant Volatility Channel Breakout CTA".to_string(),
                description_zh: "突破 15 分钟高低波动率通道且多交易所共振、盘口顺向推力确认、资金费率未过热时顺势开仓，单笔空间覆盖普通账户费率。".to_string(),
                description_en: "Enters on 15m volatility channel breakouts confirmed by multi-venue consensus, orderbook thrust, and uncrowded funding.".to_string(),
                archetype: StrategyArchetype::QuantVolatilityBreakout,
                recommended_depth: DepthTier::L2Top20,
                min_net_spread_bps: dec!(8.0),
                default_notional_usd: dec!(1000),
                risk_profile: "DIRECTIONAL_CTA".to_string(),
            },
            StrategyPresetTemplate {
                template_id: "tpl-quant-ml-gbdt".to_string(),
                title_zh: "量化机器学习自进化 GBDT 模板".to_string(),
                title_en: "Quant Self-Evolving Histogram GBDT ML".to_string(),
                description_zh: "服务端纯 Rust 流式训练 17 维微观特征直方图梯度提升树，仅在 15m 隔离带样本外盲测扣费净利为正时自动热更新发单。".to_string(),
                description_en: "Pure-Rust streaming Histogram GBDT trained on 17 microstructure features, hot-loaded only after passing Purged Walk-Forward OOS net-edge gates.".to_string(),
                archetype: StrategyArchetype::QuantSelfEvolvingMl,
                recommended_depth: DepthTier::L2Top20,
                min_net_spread_bps: dec!(6.0),
                default_notional_usd: dec!(1000),
                risk_profile: "AUTO_ML_OOS_GATED".to_string(),
            },
            StrategyPresetTemplate {
                template_id: "tpl-quant-hl-cascade".to_string(),
                title_zh: "Hyperliquid 链上强平瀑布与 1h 拥挤反转模板".to_string(),
                title_en: "Hyperliquid On-Chain Liquidation Cascade & Squeeze".to_string(),
                description_zh: "实时监测 Hyperliquid 链上透明持仓量（OI）1 分钟骤降洗盘与 1 小时极端资金费拥挤踩踏，结合盘口吸收捕捉强平瀑布反转。".to_string(),
                description_en: "Monitors Hyperliquid on-chain Open Interest flushes and 1-hour extreme funding crowding to snipe liquidation cascade reversals.".to_string(),
                archetype: StrategyArchetype::QuantOnchainLiquidationCascade,
                recommended_depth: DepthTier::L2Top20,
                min_net_spread_bps: dec!(6.0),
                default_notional_usd: dec!(1000),
                risk_profile: "ONCHAIN_CASCADE_ALPHA".to_string(),
            },
        ]
    }

    pub fn list_rules(&self) -> Vec<SymbolRoutingRule> {
        let mut out: Vec<SymbolRoutingRule> = self.rules.read().values().cloned().collect();
        out.sort_by(|a, b| a.symbol.cmp(&b.symbol));
        out
    }

    pub fn get_rule(&self, symbol: &str) -> Option<SymbolRoutingRule> {
        self.rules.read().get(&symbol.to_uppercase()).cloned()
    }

    pub fn upsert_rule(&self, mut rule: SymbolRoutingRule) -> SymbolRoutingRule {
        rule.symbol = rule.symbol.trim().to_uppercase();
        self.rules.write().insert(rule.symbol.clone(), rule.clone());
        self.persist_rule(&rule);
        rule
    }

    pub fn delete_rule(&self, symbol: &str) -> bool {
        let key = symbol.to_uppercase();
        let removed = self.rules.write().remove(&key).is_some();
        if removed {
            if let Some(ref store) = self.db {
                let _ = store.delete_rule(&key);
            }
        }
        removed
    }

    pub fn list_instances(&self) -> Vec<StrategyInstance> {
        let mut out: Vec<StrategyInstance> = self.instances.read().values().cloned().collect();
        out.sort_by(|a, b| a.instance_id.cmp(&b.instance_id));
        out
    }

    pub fn get_instance(&self, instance_id: &str) -> Option<StrategyInstance> {
        self.instances.read().get(instance_id).cloned()
    }

    /// 切换指定策略实例的启停状态并立即持久化；若管理员重新启动已触发亏损保护的策略，自动重置熔断标志并锚定新保护周期盈亏基线。
    pub fn set_instance_enabled(
        &self,
        instance_id: &str,
        enabled: bool,
    ) -> Option<StrategyInstance> {
        let updated = {
            let mut guard = self.instances.write();
            let max_seq = guard
                .values()
                .map(|x| x.activated_at_ms)
                .max()
                .unwrap_or(0);
            let inst = guard.get_mut(instance_id)?;
            if enabled
                && (inst.loss_guard_tripped
                    || (inst.max_loss_usd > Decimal::ZERO
                        && inst.current_tracked_loss_usd(Decimal::ZERO) >= inst.max_loss_usd))
            {
                inst.loss_guard_baseline_pnl_usd = inst.realized_pnl_usd;
                inst.loss_guard_tripped = false;
                inst.loss_guard_reason = None;
                inst.loss_guard_tripped_at_ms = None;
            }
            if enabled && !inst.enabled {
                inst.activated_at_ms = chrono::Utc::now().timestamp_millis().max(max_seq + 1);
            }
            if !enabled {
                inst.pause_new_orders = false;
            }
            inst.enabled = enabled;
            inst.clone()
        };
        self.persist_instance(&updated);
        Some(updated)
    }

    /// 切换指定策略实例的「暂停新单 · 仅维护存量」模式并立即持久化。
    pub fn set_instance_pause_new_orders(
        &self,
        instance_id: &str,
        pause_new_orders: bool,
    ) -> Option<StrategyInstance> {
        let updated = {
            let mut guard = self.instances.write();
            let inst = guard.get_mut(instance_id)?;
            inst.pause_new_orders = pause_new_orders;
            inst.clone()
        };
        self.persist_instance(&updated);
        Some(updated)
    }

    /// 原子触发指定策略实例的单策略亏损保护熔断并持久化；仅在首次从 `enabled=true` 翻转为停跑时返回 `Some`。
    pub fn trip_instance_loss_guard(
        &self,
        instance_id: &str,
        reason: String,
        now_ms: i64,
    ) -> Option<StrategyInstance> {
        let updated = {
            let mut guard = self.instances.write();
            let inst = guard.get_mut(instance_id)?;
            if !inst.enabled {
                return None;
            }
            inst.enabled = false;
            inst.loss_guard_tripped = true;
            inst.loss_guard_reason = Some(reason);
            inst.loss_guard_tripped_at_ms = Some(now_ms);
            inst.clone()
        };
        self.persist_instance(&updated);
        Some(updated)
    }

    pub fn upsert_instance(&self, mut inst: StrategyInstance) -> StrategyInstance {
        inst.normalize_account_roles(None);
        if inst.target_leverage <= Decimal::ZERO {
            inst.target_leverage = inst.archetype.default_optimal_leverage();
        }
        {
            let guard = self.instances.read();
            let max_seq = guard
                .values()
                .map(|x| x.activated_at_ms)
                .max()
                .unwrap_or(0);
            if let Some(prev) = guard.get(&inst.instance_id) {
                if inst.enabled && prev.enabled && prev.activated_at_ms > 0 {
                    inst.activated_at_ms = prev.activated_at_ms;
                } else if inst.enabled && (!prev.enabled || inst.activated_at_ms <= 0) {
                    inst.activated_at_ms = chrono::Utc::now().timestamp_millis().max(max_seq + 1);
                }
                if !inst.enabled {
                    inst.pause_new_orders = false;
                }
                if inst.enabled
                    && (prev.loss_guard_tripped
                        || (!prev.enabled
                            && inst.max_loss_usd > Decimal::ZERO
                            && inst.current_tracked_loss_usd(Decimal::ZERO) >= inst.max_loss_usd))
                {
                    inst.loss_guard_baseline_pnl_usd = inst.realized_pnl_usd;
                    inst.loss_guard_tripped = false;
                    inst.loss_guard_reason = None;
                    inst.loss_guard_tripped_at_ms = None;
                }
            } else if inst.enabled && inst.activated_at_ms <= 0 {
                inst.activated_at_ms = chrono::Utc::now().timestamp_millis().max(max_seq + 1);
            }
        }
        self.instances
            .write()
            .insert(inst.instance_id.clone(), inst.clone());
        self.persist_instance(&inst);
        inst
    }

    pub fn delete_instance(&self, instance_id: &str) -> bool {
        let removed = self.instances.write().remove(instance_id).is_some();
        if removed {
            self.runtime_acc.write().remove(instance_id);
            if let Some(ref store) = self.db {
                let _ = store.delete_instance(instance_id);
            }
        }
        removed
    }

    pub fn record_instance_pnl(&self, instance_id: &str, pnl_usd: Decimal, is_shadow: bool) {
        let to_persist = {
            let mut guard = self.instances.write();
            let Some(inst) = guard.get_mut(instance_id) else {
                return;
            };
            if is_shadow {
                inst.shadow_signals_count += 1;
                None
            } else {
                inst.trades_count += 1;
                inst.realized_pnl_usd = (inst.realized_pnl_usd + pnl_usd).round_dp(4);
                Some(inst.clone())
            }
        };
        if let Some(saved) = to_persist {
            self.persist_instance(&saved);
        }
    }

    /// 清空全部策略实例的内存运行态候选信号与成交缓存（在管理员重置历史遥测时同步调用）。
    pub fn clear_runtime_telemetry(&self) {
        self.runtime_acc.write().clear();
    }

    /// 将捕获到的候选套利信号归因到所有符合「算法 × 币对 × 绑定交易所范围」的策略实例，记录最近候选差价、历史峰值及是否跨过开单净利门槛。
    pub fn observe_opportunity_for_instances(
        &self,
        opp: &crate::types::ArbitrageOpportunity,
        registry: Option<&AccountRegistry>,
        leased_ids: Option<&[String]>,
        increment_instance_counter: bool,
    ) {
        let all_insts = self.list_instances();
        let sym = opp.legs.first().map(|l| l.symbol.clone());
        let mut matched_shadow_ids = Vec::new();
        {
            let mut acc_guard = self.runtime_acc.write();
            for inst in &all_insts {
                if let Some(leased) = leased_ids {
                    if !leased.contains(&inst.instance_id) {
                        continue;
                    }
                }
                if !inst.matches_opportunity_route_scope(opp, registry) {
                    continue;
                }
                let qualified = opp.strategy == crate::types::StrategyKind::FundingRate
                    || opp.net_edge_bps >= inst.min_net_spread_bps;
                let entry = acc_guard.entry(inst.instance_id.clone()).or_default();
                entry.candidates_scanned_count += 1;
                if qualified {
                    entry.qualified_triggers_count += 1;
                    if inst.stage == InstanceLifecycleStage::ShadowPaper {
                        matched_shadow_ids.push(inst.instance_id.clone());
                    }
                }
                if entry
                    .best_candidate_edge_bps
                    .is_none_or(|prev| opp.net_edge_bps > prev)
                {
                    entry.best_candidate_edge_bps = Some(opp.net_edge_bps);
                    entry.best_candidate_symbol = sym.clone();
                }
                entry.last_candidate_edge_bps = Some(opp.net_edge_bps);
                entry.last_candidate_symbol = sym.clone();
                entry.last_candidate_route = Some(opp.route_key.clone());
                entry.last_candidate_at_ms = Some(opp.detected_at_ms);
                if !entry.recent_candidates.iter().any(|c| c.id == opp.id) {
                    if entry.recent_candidates.len() >= INSTANCE_RECENT_CANDIDATES_CAP {
                        entry.recent_candidates.pop_back();
                    }
                    entry.recent_candidates.push_front(opp.clone());
                }
            }
        }
        if increment_instance_counter {
            for id in matched_shadow_ids {
                self.record_instance_pnl(&id, Decimal::ZERO, true);
            }
        }
    }

    /// 为指定策略实例记录一笔实盘或模拟成交明细，并可选同步累加实例累计成交笔数与落袋净盈亏。
    pub fn record_instance_execution(
        &self,
        instance_id: &str,
        exec: &crate::types::ExecutionReport,
        update_pnl_counter: bool,
    ) {
        if update_pnl_counter {
            self.record_instance_pnl(instance_id, exec.realized_pnl_usd, false);
        }
        let mut acc_guard = self.runtime_acc.write();
        let entry = acc_guard.entry(instance_id.to_string()).or_default();
        match exec.status {
            crate::types::ExecutionStatus::Filled => entry.filled_trades_count += 1,
            crate::types::ExecutionStatus::RolledBack
            | crate::types::ExecutionStatus::RollbackFailed => {
                entry.rolled_back_trades_count += 1;
            }
            crate::types::ExecutionStatus::RejectedByRisk => {}
        }
        entry.cumulative_fees_usd = (entry.cumulative_fees_usd + exec.total_fees_usd).round_dp(4);
        entry.last_execution_at_ms = Some(exec.timestamp_ms);
        if !entry
            .recent_executions
            .iter()
            .any(|e| e.execution_id == exec.execution_id)
        {
            if entry.recent_executions.len() >= INSTANCE_RECENT_EXECUTIONS_CAP {
                entry.recent_executions.pop_back();
            }
            entry.recent_executions.push_front(exec.clone());
        }
    }

    /// 按「实盘优先 + 交易所与币对精确归属」将成交回报归因到对应策略实例。
    pub fn attribute_execution_to_instances(
        &self,
        exec: &crate::types::ExecutionReport,
        registry: Option<&AccountRegistry>,
        leased_ids: Option<&[String]>,
        update_pnl_counter: bool,
    ) {
        let mut candidates: Vec<StrategyInstance> = self
            .list_instances()
            .into_iter()
            .filter(|inst| {
                leased_ids.is_none_or(|leased| leased.contains(&inst.instance_id))
                    && inst.matches_execution_report(exec, registry)
            })
            .collect();
        candidates.sort_by_key(|inst| match inst.stage {
            InstanceLifecycleStage::ProductionLive => 0u8,
            InstanceLifecycleStage::CanaryLive => 1u8,
            InstanceLifecycleStage::ShadowPaper => 2u8,
            InstanceLifecycleStage::Backtest => 3u8,
        });
        if let Some(best) = candidates.first() {
            self.record_instance_execution(&best.instance_id, exec, update_pnl_counter);
        }
    }

    /// 构建实盘策略（或全量策略）运行实况视图列表，融合当前分配的执行节点、机房与目标交易所实时 RTT 延迟。
    pub fn build_live_monitor_views(
        &self,
        registry: &AccountRegistry,
        fleet: &crate::types::FleetClusterSnapshot,
        live_only: bool,
    ) -> Vec<InstanceLiveMonitorView> {
        let mut insts = self.list_instances();
        if live_only {
            insts.retain(|i| {
                matches!(
                    i.stage,
                    InstanceLifecycleStage::ProductionLive | InstanceLifecycleStage::CanaryLive
                )
            });
        }
        insts.sort_by(|a, b| {
            let rank = |s: InstanceLifecycleStage| match s {
                InstanceLifecycleStage::ProductionLive => 0u8,
                InstanceLifecycleStage::CanaryLive => 1u8,
                InstanceLifecycleStage::ShadowPaper => 2u8,
                InstanceLifecycleStage::Backtest => 3u8,
            };
            rank(a.stage)
                .cmp(&rank(b.stage))
                .then_with(|| a.instance_id.cmp(&b.instance_id))
        });

        let acc_guard = self.runtime_acc.read();
        insts
            .into_iter()
            .map(|inst| Self::assemble_single_monitor_view(inst, &acc_guard, registry, fleet))
            .collect()
    }

    /// 查询单个策略实例的完整运行实况详情视图（支持实盘与影子观测策略点击「查看实况」弹窗穿透）。
    pub fn get_instance_monitor_view(
        &self,
        instance_id: &str,
        registry: &AccountRegistry,
        fleet: &crate::types::FleetClusterSnapshot,
    ) -> Option<InstanceLiveMonitorView> {
        let inst = self.instances.read().get(instance_id).cloned()?;
        let acc_guard = self.runtime_acc.read();
        Some(Self::assemble_single_monitor_view(
            inst, &acc_guard, registry, fleet,
        ))
    }

    fn assemble_single_monitor_view(
        inst: StrategyInstance,
        acc_map: &HashMap<String, InstanceRuntimeAccumulator>,
        registry: &AccountRegistry,
        fleet: &crate::types::FleetClusterSnapshot,
    ) -> InstanceLiveMonitorView {
        let bound_exchanges = inst.allowed_exchanges(Some(registry));
        let assigned_node_id = fleet
            .assignments
            .iter()
            .find(|a| a.instance_id == inst.instance_id)
            .and_then(|a| a.assigned_node_id.clone());
        let matched_node = assigned_node_id
            .as_ref()
            .and_then(|nid| fleet.nodes.iter().find(|n| &n.node_id == nid));
        let assigned_region = matched_node.map(|n| n.region.clone());
        let node_online =
            matched_node.is_some_and(|n| n.status == crate::types::WorkerNodeStatus::Online);
        let mut venue_rtts_ms = Vec::new();
        if let Some(node) = matched_node {
            for &ex in &bound_exchanges {
                if let Some(probe) = node.venue_latencies.iter().find(|p| p.exchange == ex) {
                    venue_rtts_ms.push((ex, probe.rtt_ms));
                }
            }
        }
        let rt = acc_map.get(&inst.instance_id).cloned().unwrap_or_default();

        let tracked_loss = inst.current_tracked_loss_usd(Decimal::ZERO);
        let effective_target_lev = inst.effective_target_leverage();
        InstanceLiveMonitorView {
            instance_id: inst.instance_id,
            name: inst.name,
            archetype: inst.archetype,
            stage: inst.stage,
            enabled: inst.enabled,
            assigned_node_id,
            assigned_region,
            node_online,
            bound_exchanges,
            venue_rtts_ms,
            symbols_count: inst.symbols.len(),
            symbols: inst.symbols,
            uses_spot: inst.archetype.uses_spot(),
            uses_perp: inst.archetype.uses_perp(),
            allocated_capital_usd: inst.allocated_capital_usd,
            order_notional_usd: inst.order_notional_usd,
            min_net_spread_bps: inst.min_net_spread_bps,
            candidates_scanned_count: rt.candidates_scanned_count.max(inst.shadow_signals_count),
            qualified_triggers_count: rt.qualified_triggers_count.max(inst.shadow_signals_count),
            best_candidate_edge_bps: rt.best_candidate_edge_bps,
            best_candidate_symbol: rt.best_candidate_symbol,
            last_candidate_edge_bps: rt.last_candidate_edge_bps,
            last_candidate_symbol: rt.last_candidate_symbol,
            last_candidate_route: rt.last_candidate_route,
            last_candidate_at_ms: rt.last_candidate_at_ms,
            filled_trades_count: rt.filled_trades_count.max(inst.trades_count),
            rolled_back_trades_count: rt.rolled_back_trades_count,
            realized_pnl_usd: inst.realized_pnl_usd,
            cumulative_fees_usd: rt.cumulative_fees_usd,
            max_loss_usd: inst.max_loss_usd,
            loss_protection_action: inst.loss_protection_action,
            current_tracked_loss_usd: tracked_loss,
            loss_guard_tripped: inst.loss_guard_tripped,
            loss_guard_reason: inst.loss_guard_reason,
            target_leverage: effective_target_lev,
            pause_new_orders: inst.pause_new_orders,
            last_execution_at_ms: rt.last_execution_at_ms,
            recent_candidates: rt.recent_candidates.into_iter().collect(),
            recent_executions: rt.recent_executions.into_iter().collect(),
        }
    }

    /// Computes exact desired `(Exchange, Symbol, Instrument, DepthTier)` topics across all enabled
    /// routing rules & strategy instances, plus `USDC/USDT` & `FDUSD/USDT` for the Stablecoin Depeg Shield!
    pub fn build_desired_subscription_set(
        &self,
        registry: &AccountRegistry,
        default_tier: DepthTier,
        push_speed: PushSpeed,
    ) -> BTreeSet<SubscriptionTopic> {
        let mut topics = BTreeSet::new();
        let rules = self.rules.read();
        let instances = self.instances.read();

        let mut referenced_symbols: HashMap<String, DepthTier> = HashMap::new();
        for inst in instances.values().filter(|i| i.enabled) {
            for sym in &inst.symbols {
                let entry = referenced_symbols
                    .entry(sym.clone())
                    .or_insert(inst.depth_tier);
                if inst.depth_tier > *entry {
                    *entry = inst.depth_tier;
                }
            }
        }

        for rule in rules.values().filter(|r| r.enabled) {
            let tier = rule
                .depth_tier_override
                .or_else(|| referenced_symbols.get(&rule.symbol).copied())
                .unwrap_or(default_tier);

            for acc_id in &rule.spot_account_ids {
                if let Some(acc) = registry.get(acc_id) {
                    if acc.enabled {
                        topics.insert(SubscriptionTopic::new(
                            acc.exchange,
                            rule.symbol.clone(),
                            InstrumentType::Spot,
                            tier,
                            push_speed,
                        ));
                    }
                }
            }
            for acc_id in &rule.perp_account_ids {
                if let Some(acc) = registry.get(acc_id) {
                    if acc.enabled {
                        topics.insert(SubscriptionTopic::new(
                            acc.exchange,
                            rule.symbol.clone(),
                            InstrumentType::Perp,
                            tier,
                            push_speed,
                        ));
                    }
                }
            }
        }

        // Always keep lightweight BBO watch on USDC/USDT & FDUSD/USDT on Binance for Stablecoin Depeg Shield
        topics.insert(SubscriptionTopic::new(
            ExchangeId::Binance,
            "USDC/USDT",
            InstrumentType::Spot,
            DepthTier::Bbo,
            PushSpeed::Realtime,
        ));
        topics.insert(SubscriptionTopic::new(
            ExchangeId::Binance,
            "FDUSD/USDT",
            InstrumentType::Spot,
            DepthTier::Bbo,
            PushSpeed::Realtime,
        ));

        topics
    }

    /// Universal Layer-1 (`SymbolRoutingRule`) gate across ALL strategy archetypes:
    /// Every Spot leg must be permitted by its pair's `spot_account_ids`, every Perp leg by `perp_account_ids`,
    /// cross-exchange 2-leg routes must respect `blocked_directions`, and `Spatial` enforces `min_net_spread_bps_override`.
    pub fn rule_allows_opportunity(
        &self,
        opp: &crate::types::ArbitrageOpportunity,
        registry: &AccountRegistry,
    ) -> bool {
        use crate::types::StrategyKind;

        if opp.legs.is_empty() {
            return false;
        }
        for leg in &opp.legs {
            if let Some(rule) = self.get_rule(&leg.symbol) {
                if !rule.allows_leg(leg.instrument, leg.exchange, registry) {
                    return false;
                }
            }
        }
        if matches!(
            opp.strategy,
            StrategyKind::Spatial | StrategyKind::Dislocation
        ) && opp.legs.len() >= 2
        {
            if let Some(rule) = self.get_rule(&opp.legs[0].symbol) {
                if opp.legs[0].exchange != opp.legs[1].exchange
                    && rule.is_direction_blocked(
                        opp.legs[0].exchange,
                        opp.legs[1].exchange,
                        registry,
                    )
                {
                    return false;
                }
                if opp.strategy == StrategyKind::Spatial {
                    if let Some(min_override) = rule.min_net_spread_bps_override {
                        if opp.net_edge_bps < min_override {
                            return false;
                        }
                    }
                }
            }
        }
        true
    }

    /// Intersects a distributed `arb-worker` `StrategyAssignmentLease` with Layer-1 `SymbolRoutingRule` permissions
    /// so unchecking Spot/Perp accounts or disabling a pair in `套利币对管理` immediately prunes/pauses worker execution.
    pub fn filter_lease_by_rules(
        &self,
        lease: &crate::types::StrategyAssignmentLease,
        registry: &AccountRegistry,
    ) -> Option<crate::types::StrategyAssignmentLease> {
        if !lease.enabled {
            return None;
        }
        let inst_ex_filter: Vec<ExchangeId> = if lease.allowed_exchanges.is_empty() {
            ExchangeId::ALL.to_vec()
        } else {
            lease.allowed_exchanges.clone()
        };

        let mut runnable_symbols: Vec<String> = Vec::new();
        let mut union_allowed_exchanges: Vec<ExchangeId> = Vec::new();
        let mut effective_min_spread = lease.min_net_spread_bps;
        let mut min_pair_cap_usd: Option<Decimal> = None;

        for sym in &lease.symbols {
            let Some(rule) = self.get_rule(sym) else {
                runnable_symbols.push(sym.clone());
                for ex in &inst_ex_filter {
                    if !union_allowed_exchanges.contains(ex) {
                        union_allowed_exchanges.push(*ex);
                    }
                }
                continue;
            };
            if !rule.enabled {
                continue;
            }

            let spot_ex: Vec<ExchangeId> = inst_ex_filter
                .iter()
                .copied()
                .filter(|ex| rule.allows_spot_exchange(*ex, registry))
                .collect();
            let perp_ex: Vec<ExchangeId> = inst_ex_filter
                .iter()
                .copied()
                .filter(|ex| rule.allows_perp_exchange(*ex, registry))
                .collect();

            let (can_run, participating_ex): (bool, Vec<ExchangeId>) = match lease
                .archetype_key
                .as_str()
            {
                "spatial_taker_taker" | "vip_volume_rebalance_assist" => {
                    (spot_ex.len() >= 2, spot_ex)
                }
                "spatial_maker_taker" => {
                    let mut merged = spot_ex;
                    for ex in perp_ex {
                        if !merged.contains(&ex) {
                            merged.push(ex);
                        }
                    }
                    (merged.len() >= 2, merged)
                }
                "perp_spatial_taker" | "perp_basis_mean_reversion" | "cross_perp_funding_arb" => {
                    (perp_ex.len() >= 2, perp_ex)
                }
                "quant_xs_momentum"
                | "quant_obi_reversal"
                | "quant_vol_breakout"
                | "quant_ml_gbdt"
                | "quant_hl_cascade" => (!perp_ex.is_empty(), perp_ex),
                "auto_graph_triangular" | "stablecoin_bridge_fx" => (!spot_ex.is_empty(), spot_ex),
                "derivatives_funding_lifecycle" => {
                    let both: Vec<ExchangeId> = spot_ex
                        .into_iter()
                        .filter(|ex| perp_ex.contains(ex))
                        .collect();
                    (!both.is_empty(), both)
                }
                "dislocation_wick_sniper" => {
                    let mut merged = spot_ex;
                    for ex in perp_ex {
                        if !merged.contains(&ex) {
                            merged.push(ex);
                        }
                    }
                    (merged.len() >= 2, merged)
                }
                _ => (!spot_ex.is_empty(), spot_ex),
            };

            if can_run {
                runnable_symbols.push(sym.clone());
                for ex in participating_ex {
                    if !union_allowed_exchanges.contains(&ex) {
                        union_allowed_exchanges.push(ex);
                    }
                }
                if lease.archetype_key == "spatial_taker_taker" {
                    if let Some(sp) = rule.min_net_spread_bps_override {
                        if sp > effective_min_spread {
                            effective_min_spread = sp;
                        }
                    }
                }
                if let Some(cap) = rule.max_order_usd_override {
                    if cap > Decimal::ZERO {
                        min_pair_cap_usd =
                            Some(min_pair_cap_usd.map(|prev| prev.min(cap)).unwrap_or(cap));
                    }
                }
            }
        }

        if runnable_symbols.is_empty() {
            return None;
        }

        let mut filtered = lease.clone();
        filtered.symbols = runnable_symbols;
        filtered.allowed_exchanges = union_allowed_exchanges;
        filtered.min_net_spread_bps = effective_min_spread;
        if let Some(cap) = min_pair_cap_usd {
            if filtered.order_notional_usd <= Decimal::ZERO || filtered.order_notional_usd > cap {
                filtered.order_notional_usd = cap;
            }
        }
        Some(filtered)
    }

    /// 一键部署多算法全币池影子观测矩阵：自动从已同步上架目录筛选高活跃多所共同交易对，开启币对规则并部署 9 大非 VIP 算法的 `ShadowPaper` 零下单观测实例。
    pub fn deploy_observation_matrix(
        &self,
        catalog: &crate::catalog::InstrumentCatalog,
        registry: &AccountRegistry,
        max_usdt_pairs: usize,
    ) -> ObservationMatrixDeployReport {
        let enabled_accounts = registry.list();
        let active_accs: Vec<&crate::accounts::ExchangeAccount> =
            enabled_accounts.iter().filter(|a| a.enabled).collect();
        let all_acc_ids: Vec<String> = active_accs.iter().map(|a| a.account_id.clone()).collect();

        let primary_acc_id = active_accs
            .iter()
            .min_by_key(|a| exchange_anchor_rank(a.exchange))
            .map(|a| a.account_id.clone());
        let target_acc_ids: Vec<String> = active_accs
            .iter()
            .filter(|a| Some(a.account_id.as_str()) != primary_acc_id.as_deref())
            .map(|a| a.account_id.clone())
            .collect();

        let usdt_symbols = self.populate_multi_venue_usdt_rules(
            catalog,
            &active_accs,
            max_usdt_pairs.clamp(8, 36),
        );
        let cross_symbols = self.populate_cross_and_stable_bridge_rules(catalog, &active_accs);

        let mut tri_symbols = usdt_symbols.clone();
        for c in &cross_symbols {
            if !tri_symbols.contains(c) {
                tri_symbols.push(c.clone());
            }
        }

        let instances_deployed = self.upsert_observation_shadow_instances(
            &usdt_symbols,
            &tri_symbols,
            &all_acc_ids,
            primary_acc_id,
            &target_acc_ids,
        );

        ObservationMatrixDeployReport {
            usdt_symbols_activated: usdt_symbols,
            cross_and_stable_symbols_activated: cross_symbols,
            observation_instances_deployed: instances_deployed,
        }
    }

    fn populate_multi_venue_usdt_rules(
        &self,
        catalog: &crate::catalog::InstrumentCatalog,
        active_accs: &[&crate::accounts::ExchangeAccount],
        max_usdt_pairs: usize,
    ) -> Vec<String> {
        const FALLBACK_USDT_PAIRS: &[&str] = &[
            "BTC/USDT",
            "ETH/USDT",
            "SOL/USDT",
            "HYPE/USDT",
            "PAXG/USDT",
            "BNB/USDT",
            "XRP/USDT",
            "DOGE/USDT",
            "SUI/USDT",
            "ARB/USDT",
            "AVAX/USDT",
            "LINK/USDT",
            "ADA/USDT",
            "LTC/USDT",
            "DOT/USDT",
            "NEAR/USDT",
            "APT/USDT",
            "OP/USDT",
            "TRX/USDT",
            "TON/USDT",
            "FIL/USDT",
            "ATOM/USDT",
            "UNI/USDT",
            "BCH/USDT",
            "PEPE/USDT",
            "WIF/USDT",
        ];

        let recommended = catalog.recommend_multi_venue_active_pairs(2, max_usdt_pairs);
        let mut target_syms: Vec<String> = if recommended.len() >= 6 {
            recommended.into_iter().map(|r| r.symbol).collect()
        } else {
            FALLBACK_USDT_PAIRS
                .iter()
                .take(max_usdt_pairs)
                .map(|s| (*s).to_string())
                .collect()
        };
        for cross_asset in ["PAXG/USDT", "HYPE/USDT"] {
            if !target_syms.iter().any(|s| s == cross_asset) {
                target_syms.push(cross_asset.to_string());
            }
        }

        let mut activated = Vec::with_capacity(target_syms.len());
        for sym in target_syms {
            let (spot_ids, perp_ids) =
                Self::resolve_listed_accounts_for_symbol(catalog, active_accs, &sym);
            if spot_ids.is_empty() && perp_ids.is_empty() {
                continue;
            }
            let is_major = matches!(
                sym.as_str(),
                "BTC/USDT" | "ETH/USDT" | "SOL/USDT" | "BNB/USDT"
            );
            let rule = match self.get_rule(&sym) {
                Some(mut existing) => {
                    existing.enabled = true;
                    existing.spot_account_ids = spot_ids;
                    existing.perp_account_ids = perp_ids;
                    existing
                }
                None => SymbolRoutingRule {
                    symbol: sym.clone(),
                    enabled: true,
                    category_tag: if is_major { "MAJOR" } else { "ALTCOIN" }.to_string(),
                    spot_account_ids: spot_ids,
                    perp_account_ids: perp_ids,
                    blocked_directions: Vec::new(),
                    depth_tier_override: Some(DepthTier::L2Top5),
                    min_net_spread_bps_override: None,
                    max_order_usd_override: Some(if is_major { dec!(2500) } else { dec!(1000) }),
                    slippage_bps_override: None,
                },
            };
            self.upsert_rule(rule);
            activated.push(sym);
        }
        activated
    }

    fn populate_cross_and_stable_bridge_rules(
        &self,
        catalog: &crate::catalog::InstrumentCatalog,
        active_accs: &[&crate::accounts::ExchangeAccount],
    ) -> Vec<String> {
        const BRIDGE_AND_CROSS_PAIRS: &[(&str, &str)] = &[
            ("ETH/BTC", "CROSS"),
            ("SOL/BTC", "CROSS"),
            ("SOL/ETH", "CROSS"),
            ("XRP/BTC", "CROSS"),
            ("BNB/BTC", "CROSS"),
            ("USDC/USDT", "STABLE_FX"),
            ("FDUSD/USDT", "STABLE_FX"),
            ("BTC/USDC", "STABLE_FX"),
            ("ETH/USDC", "STABLE_FX"),
            ("SOL/USDC", "STABLE_FX"),
            ("BTC/FDUSD", "STABLE_FX"),
            ("ETH/FDUSD", "STABLE_FX"),
            ("SOL/FDUSD", "STABLE_FX"),
        ];

        let mut activated = Vec::new();
        for &(sym, category) in BRIDGE_AND_CROSS_PAIRS {
            let (spot_ids, _) = Self::resolve_listed_accounts_for_symbol(catalog, active_accs, sym);
            if spot_ids.is_empty() {
                continue;
            }
            let rule = match self.get_rule(sym) {
                Some(mut existing) => {
                    existing.enabled = true;
                    existing.spot_account_ids = spot_ids;
                    existing
                }
                None => SymbolRoutingRule {
                    symbol: sym.to_string(),
                    enabled: true,
                    category_tag: category.to_string(),
                    spot_account_ids: spot_ids,
                    perp_account_ids: Vec::new(),
                    blocked_directions: Vec::new(),
                    depth_tier_override: Some(DepthTier::L2Top5),
                    min_net_spread_bps_override: None,
                    max_order_usd_override: Some(dec!(1500)),
                    slippage_bps_override: None,
                },
            };
            self.upsert_rule(rule);
            activated.push(sym.to_string());
        }
        activated
    }

    fn resolve_listed_accounts_for_symbol(
        catalog: &crate::catalog::InstrumentCatalog,
        active_accs: &[&crate::accounts::ExchangeAccount],
        symbol: &str,
    ) -> (Vec<String>, Vec<String>) {
        let mut spot_ids = Vec::new();
        let mut perp_ids = Vec::new();
        for acc in active_accs {
            if catalog.is_pair_listed(acc.exchange, symbol, InstrumentType::Spot) {
                spot_ids.push(acc.account_id.clone());
            }
            if symbol.ends_with("/USDT")
                && catalog.is_pair_listed(acc.exchange, symbol, InstrumentType::Perp)
            {
                perp_ids.push(acc.account_id.clone());
            }
        }
        (spot_ids, perp_ids)
    }

    fn upsert_observation_shadow_instances(
        &self,
        usdt_symbols: &[String],
        tri_symbols: &[String],
        all_acc_ids: &[String],
        primary_acc_id: Option<String>,
        target_acc_ids: &[String],
    ) -> Vec<String> {
        struct ObservationSeedSpec<'a> {
            id: &'a str,
            name: &'a str,
            archetype: StrategyArchetype,
            symbols: &'a [String],
            min_bps: Decimal,
            notional_usd: Decimal,
        }

        let specs = [
            ObservationSeedSpec {
                id: "obs-spatial-spot",
                name: "观测-跨所现货双吃 (Spot Taker)",
                archetype: StrategyArchetype::SpatialTakerTaker,
                symbols: usdt_symbols,
                min_bps: dec!(3.0),
                notional_usd: dec!(800),
            },
            ObservationSeedSpec {
                id: "obs-maker-taker",
                name: "观测-主从被动挂单对冲 (Maker-Taker)",
                archetype: StrategyArchetype::SpatialMakerTaker,
                symbols: usdt_symbols,
                min_bps: dec!(1.8),
                notional_usd: dec!(800),
            },
            ObservationSeedSpec {
                id: "obs-perp-spatial",
                name: "观测-跨所双永续极速价差 (Dual-Perp)",
                archetype: StrategyArchetype::PerpSpatialTaker,
                symbols: usdt_symbols,
                min_bps: dec!(1.8),
                notional_usd: dec!(800),
            },
            ObservationSeedSpec {
                id: "obs-perp-basis-mr",
                name: "观测-永续基差 Z-Score 均值回归",
                archetype: StrategyArchetype::PerpBasisMeanReversion,
                symbols: usdt_symbols,
                min_bps: dec!(2.0),
                notional_usd: dec!(800),
            },
            ObservationSeedSpec {
                id: "obs-spot-funding",
                name: "观测-同所期现吃资金费 (Spot-Perp)",
                archetype: StrategyArchetype::DerivativesFundingLifecycle,
                symbols: usdt_symbols,
                min_bps: dec!(2.0),
                notional_usd: dec!(1000),
            },
            ObservationSeedSpec {
                id: "obs-cross-perp-funding",
                name: "观测-跨所双永续资金费率差",
                archetype: StrategyArchetype::CrossPerpFundingArb,
                symbols: usdt_symbols,
                min_bps: dec!(1.5),
                notional_usd: dec!(1000),
            },
            ObservationSeedSpec {
                id: "obs-auto-triangular",
                name: "观测-单所三币种汇率闭环",
                archetype: StrategyArchetype::AutoGraphTriangular,
                symbols: tri_symbols,
                min_bps: dec!(2.2),
                notional_usd: dec!(1000),
            },
            ObservationSeedSpec {
                id: "obs-stablecoin-bridge",
                name: "观测-稳定币桥梁隐含汇率 (USDC/FDUSD)",
                archetype: StrategyArchetype::StablecoinBridgeFx,
                symbols: tri_symbols,
                min_bps: dec!(1.0),
                notional_usd: dec!(1000),
            },
            ObservationSeedSpec {
                id: "obs-dislocation-wick",
                name: "观测-主从盘异常插针与脱钩狙击",
                archetype: StrategyArchetype::DislocationWickSniper,
                symbols: usdt_symbols,
                min_bps: dec!(140.0),
                notional_usd: dec!(600),
            },
            ObservationSeedSpec {
                id: "obs-quant-xs-momentum",
                name: "观测-量化多空截面强弱对冲 (L/S Alpha)",
                archetype: StrategyArchetype::QuantCrossSectionalMomentum,
                symbols: usdt_symbols,
                min_bps: dec!(8.0),
                notional_usd: dec!(1000),
            },
            ObservationSeedSpec {
                id: "obs-quant-obi-reversal",
                name: "观测-量化微观盘口失衡反转 (OBI+ZScore)",
                archetype: StrategyArchetype::QuantMicroObiReversal,
                symbols: usdt_symbols,
                min_bps: dec!(6.0),
                notional_usd: dec!(1000),
            },
            ObservationSeedSpec {
                id: "obs-quant-vol-breakout",
                name: "观测-量化波动率突破共振 CTA",
                archetype: StrategyArchetype::QuantVolatilityBreakout,
                symbols: usdt_symbols,
                min_bps: dec!(8.0),
                notional_usd: dec!(1000),
            },
            ObservationSeedSpec {
                id: "obs-quant-ml-gbdt",
                name: "观测-量化机器学习自进化 GBDT",
                archetype: StrategyArchetype::QuantSelfEvolvingMl,
                symbols: usdt_symbols,
                min_bps: dec!(6.0),
                notional_usd: dec!(1000),
            },
            ObservationSeedSpec {
                id: "obs-quant-hl-cascade",
                name: "观测-Hyperliquid 链上强平瀑布反转",
                archetype: StrategyArchetype::QuantOnchainLiquidationCascade,
                symbols: usdt_symbols,
                min_bps: dec!(6.0),
                notional_usd: dec!(1000),
            },
        ];

        let mut ids = Vec::with_capacity(specs.len());
        for sp in specs {
            if sp.symbols.is_empty() || all_acc_ids.is_empty() {
                continue;
            }
            if sp.archetype.is_cross_exchange()
                && (primary_acc_id.is_none() || target_acc_ids.is_empty())
            {
                continue;
            }
            let prev = self.instances.read().get(sp.id).cloned();
            let inst = StrategyInstance {
                instance_id: sp.id.to_string(),
                name: sp.name.to_string(),
                archetype: sp.archetype,
                stage: InstanceLifecycleStage::ShadowPaper,
                enabled: true,
                allocated_capital_usd: dec!(15000),
                symbols: sp.symbols.to_vec(),
                account_ids: all_acc_ids.to_vec(),
                primary_account_id: if sp.archetype.is_cross_exchange() {
                    primary_acc_id.clone()
                } else {
                    None
                },
                target_account_ids: if sp.archetype.is_cross_exchange() {
                    target_acc_ids.to_vec()
                } else {
                    Vec::new()
                },
                depth_tier: DepthTier::L2Top5,
                min_net_spread_bps: sp.min_bps,
                order_notional_usd: sp.notional_usd,
                maker_timeout_ms: if sp.archetype == StrategyArchetype::SpatialMakerTaker {
                    2200
                } else {
                    0
                },
                twap_slice_usd: sp.notional_usd,
                max_breakeven_days: dec!(2.0),
                daily_fee_budget_usd: Decimal::ZERO,
                realized_pnl_usd: prev.as_ref().map_or(Decimal::ZERO, |p| p.realized_pnl_usd),
                trades_count: prev.as_ref().map_or(0, |p| p.trades_count),
                shadow_signals_count: prev.as_ref().map_or(0, |p| p.shadow_signals_count),
                alpha_decay_50ms_survival_pct: prev
                    .as_ref()
                    .map_or(dec!(90.0), |p| p.alpha_decay_50ms_survival_pct),
                max_loss_usd: prev.as_ref().map_or(Decimal::ZERO, |p| p.max_loss_usd),
                loss_protection_action: prev
                    .as_ref()
                    .map_or(LossProtectionAction::StopAndUnwind, |p| p.loss_protection_action),
                ..Default::default()
            };
            self.upsert_instance(inst);
            ids.push(sp.id.to_string());
        }
        ids
    }
}

/// 一键部署多算法全币池影子观测矩阵的执行摘要。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ObservationMatrixDeployReport {
    pub usdt_symbols_activated: Vec<String>,
    pub cross_and_stable_symbols_activated: Vec<String>,
    pub observation_instances_deployed: Vec<String>,
}
