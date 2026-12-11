pub mod hlp_vault;

use std::collections::HashMap;
use std::sync::Arc;

use anyhow::Result;
use chrono::Utc;
use parking_lot::RwLock;
use rust_decimal::Decimal;
use rust_decimal_macros::dec;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::catalog::InstrumentCatalog;
use crate::execution::portfolio::AccountPortfolio;
use crate::market::store::MarketStore;
use crate::treasury::hlp_vault::{HlpVaultManager, HlpVaultSnapshot};
use crate::types::ExchangeId;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransferStatus {
    InFlight,
    Credited,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InFlightTransfer {
    pub transfer_id: Uuid,
    pub asset: String,
    pub amount: Decimal,
    pub chain_fee: Decimal,
    pub net_arrival_amount: Decimal,
    pub usd_value: Decimal,
    pub from_exchange: ExchangeId,
    pub to_exchange: ExchangeId,
    pub chain: String,
    pub status: TransferStatus,
    pub initiated_at_ms: i64,
    pub eta_arrival_ms: i64,
    pub completed_at_ms: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MacroAssetHedgeRow {
    pub asset: String,
    pub total_spot_inventory: Decimal,
    pub macro_perp_short_qty: Decimal,
    pub net_unhedged_qty: Decimal,
    pub unhedged_beta_usd: Decimal,
    pub coverage_pct: Decimal,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MacroHedgeSnapshot {
    pub auto_sync_enabled: bool,
    pub hedge_exchange: ExchangeId,
    pub total_spot_beta_usd: Decimal,
    pub total_hedged_usd: Decimal,
    pub net_unhedged_beta_usd: Decimal,
    pub overall_coverage_pct: Decimal,
    pub rows: Vec<MacroAssetHedgeRow>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReconciliationDriftItem {
    pub exchange: ExchangeId,
    pub asset: String,
    pub local_ledger_qty: Decimal,
    pub exchange_reported_qty: Decimal,
    pub drift_qty: Decimal,
    pub drift_usd: Decimal,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReconciliationReport {
    pub checked_at_ms: i64,
    pub status: String,
    pub total_accounts_checked: usize,
    pub max_drift_usd: Decimal,
    pub drifts: Vec<ReconciliationDriftItem>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TreasurySnapshot {
    pub wallet_equity_usd: Decimal,
    pub in_flight_usd: Decimal,
    pub total_protected_nav_usd: Decimal,
    pub macro_hedge: MacroHedgeSnapshot,
    pub in_flight_transfers: Vec<InFlightTransfer>,
    pub last_reconciliation: ReconciliationReport,
    #[serde(default)]
    pub hlp_vault: HlpVaultSnapshot,
}

#[derive(Clone)]
pub struct TreasuryEngine {
    transfers: Arc<RwLock<Vec<InFlightTransfer>>>,
    macro_shorts: Arc<RwLock<HashMap<String, Decimal>>>,
    macro_auto_sync: Arc<RwLock<bool>>,
    external_drift_sim: Arc<RwLock<HashMap<(ExchangeId, String), Decimal>>>,
    pub hlp_vault: HlpVaultManager,
}

impl Default for TreasuryEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl TreasuryEngine {
    pub fn new() -> Self {
        Self {
            transfers: Arc::new(RwLock::new(Vec::new())),
            macro_shorts: Arc::new(RwLock::new(HashMap::new())),
            macro_auto_sync: Arc::new(RwLock::new(false)),
            external_drift_sim: Arc::new(RwLock::new(HashMap::new())),
            hlp_vault: HlpVaultManager::new(),
        }
    }

    /// Initiates a cross-exchange transfer using the optimal open chain from `InstrumentCatalog`.
    /// Deducts `amount` from `from_exchange` immediately while recording `InFlightTransfer` so
    /// total protected NAV does NOT drop and NEVER triggers a false Daily Drawdown Kill-Switch!
    #[allow(clippy::too_many_arguments)]
    pub fn initiate_cross_chain_transfer(
        &self,
        portfolio: &AccountPortfolio,
        catalog: &InstrumentCatalog,
        store: &MarketStore,
        from_exchange: ExchangeId,
        to_exchange: ExchangeId,
        asset: &str,
        amount: Decimal,
    ) -> Result<InFlightTransfer> {
        if from_exchange == to_exchange || amount <= Decimal::ZERO {
            anyhow::bail!("Invalid transfer parameters");
        }
        let asset_up = asset.trim().to_uppercase();
        if !catalog.is_asset_withdraw_enabled(from_exchange, &asset_up) {
            anyhow::bail!(
                "{} withdrawal is currently suspended on {}",
                asset_up,
                from_exchange
            );
        }
        if !catalog.is_asset_deposit_enabled(to_exchange, &asset_up) {
            anyhow::bail!(
                "{} deposit is currently suspended on {}",
                asset_up,
                to_exchange
            );
        }
        let avail = portfolio.spot_balance(from_exchange, &asset_up);
        if avail < amount {
            anyhow::bail!(
                "Insufficient {} on {} (available: {}, requested: {})",
                asset_up,
                from_exchange,
                avail,
                amount
            );
        }

        let route = catalog
            .recommend_optimal_chain(&asset_up, from_exchange, to_exchange)
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "No open common deposit/withdrawal chain between {} and {} for {}",
                    from_exchange,
                    to_exchange,
                    asset_up
                )
            })?;

        if amount <= route.withdraw_fee_asset {
            anyhow::bail!(
                "Transfer amount {} must exceed chain withdrawal fee {} {}",
                amount,
                route.withdraw_fee_asset,
                asset_up
            );
        }

        portfolio.set_spot_balance(from_exchange, &asset_up, avail - amount);

        let net_amt = (amount - route.withdraw_fee_asset).round_dp(6);
        let px = store.estimate_usd_price(&asset_up).unwrap_or(dec!(1));
        let usd_val = (net_amt * px).round_dp(2);
        let now_ms = Utc::now().timestamp_millis();

        let tx = InFlightTransfer {
            transfer_id: Uuid::new_v4(),
            asset: asset_up,
            amount,
            chain_fee: route.withdraw_fee_asset,
            net_arrival_amount: net_amt,
            usd_value: usd_val,
            from_exchange,
            to_exchange,
            chain: route.chain,
            status: TransferStatus::InFlight,
            initiated_at_ms: now_ms,
            eta_arrival_ms: now_ms + (route.eta_secs as i64 * 1000),
            completed_at_ms: None,
        };

        self.transfers.write().insert(0, tx.clone());
        Ok(tx)
    }

    /// Credits an in-flight transfer to the destination exchange wallet.
    pub fn settle_transfer(
        &self,
        transfer_id: Uuid,
        portfolio: &AccountPortfolio,
    ) -> Result<InFlightTransfer> {
        let mut guard = self.transfers.write();
        let Some(tx) = guard.iter_mut().find(|t| t.transfer_id == transfer_id) else {
            anyhow::bail!("Transfer {} not found", transfer_id);
        };
        if tx.status == TransferStatus::Credited {
            return Ok(tx.clone());
        }

        let cur = portfolio.spot_balance(tx.to_exchange, &tx.asset);
        portfolio.set_spot_balance(tx.to_exchange, &tx.asset, cur + tx.net_arrival_amount);
        tx.status = TransferStatus::Credited;
        tx.completed_at_ms = Some(Utc::now().timestamp_millis());
        Ok(tx.clone())
    }

    pub fn in_flight_usd(&self, store: &MarketStore) -> Decimal {
        self.transfers
            .read()
            .iter()
            .filter(|t| t.status == TransferStatus::InFlight)
            .map(|t| {
                let px = store.estimate_usd_price(&t.asset).unwrap_or(dec!(1));
                t.net_arrival_amount * px
            })
            .fold(Decimal::ZERO, |a, b| a + b)
            .round_dp(2)
    }

    /// Synchronizes Macro Base-Inventory Perpetual Shorts to neutralize 100% of Spot working inventory Beta!
    pub fn sync_macro_base_inventory_hedge(
        &self,
        portfolio: &AccountPortfolio,
        store: &MarketStore,
    ) -> MacroHedgeSnapshot {
        let mut shorts = self.macro_shorts.write();
        for asset in ["BTC", "ETH", "SOL"] {
            let total_spot: Decimal = ExchangeId::ALL
                .into_iter()
                .map(|ex| portfolio.spot_balance(ex, asset))
                .fold(Decimal::ZERO, |a, b| a + b);
            shorts.insert(asset.to_string(), total_spot.round_dp(6));
        }
        *self.macro_auto_sync.write() = true;
        drop(shorts);
        self.macro_hedge_snapshot(portfolio, store)
    }

    pub fn clear_macro_hedge(&self) {
        self.macro_shorts.write().clear();
        *self.macro_auto_sync.write() = false;
    }

    pub fn macro_hedge_snapshot(
        &self,
        portfolio: &AccountPortfolio,
        store: &MarketStore,
    ) -> MacroHedgeSnapshot {
        let shorts = self.macro_shorts.read();
        let mut rows = Vec::new();
        let mut total_spot_usd = Decimal::ZERO;
        let mut total_hedged_usd = Decimal::ZERO;

        for asset in ["BTC", "ETH", "SOL"] {
            let spot_qty: Decimal = ExchangeId::ALL
                .into_iter()
                .map(|ex| portfolio.spot_balance(ex, asset))
                .fold(Decimal::ZERO, |a, b| a + b);
            let short_qty = shorts.get(asset).copied().unwrap_or(Decimal::ZERO);
            let px = store.estimate_usd_price(asset).unwrap_or(Decimal::ZERO);

            let spot_usd = spot_qty * px;
            let hedged_usd = short_qty.min(spot_qty) * px;
            let unhedged_qty = (spot_qty - short_qty).round_dp(6);
            let unhedged_usd = (unhedged_qty * px).round_dp(2);
            let cov = if spot_qty > Decimal::ZERO {
                ((short_qty / spot_qty) * dec!(100))
                    .min(dec!(100))
                    .round_dp(1)
            } else {
                dec!(100)
            };

            total_spot_usd += spot_usd;
            total_hedged_usd += hedged_usd;

            rows.push(MacroAssetHedgeRow {
                asset: asset.to_string(),
                total_spot_inventory: spot_qty.round_dp(4),
                macro_perp_short_qty: short_qty.round_dp(4),
                net_unhedged_qty: unhedged_qty,
                unhedged_beta_usd: unhedged_usd,
                coverage_pct: cov,
            });
        }

        let overall_cov = if total_spot_usd > Decimal::ZERO {
            ((total_hedged_usd / total_spot_usd) * dec!(100)).round_dp(1)
        } else {
            dec!(100)
        };

        MacroHedgeSnapshot {
            auto_sync_enabled: *self.macro_auto_sync.read(),
            hedge_exchange: ExchangeId::Okx,
            total_spot_beta_usd: total_spot_usd.round_dp(2),
            total_hedged_usd: total_hedged_usd.round_dp(2),
            net_unhedged_beta_usd: (total_spot_usd - total_hedged_usd).round_dp(2),
            overall_coverage_pct: overall_cov,
            rows,
        }
    }

    pub fn reconcile_ledger(
        &self,
        portfolio: &AccountPortfolio,
        store: &MarketStore,
    ) -> ReconciliationReport {
        let drifts_map = self.external_drift_sim.read();
        let mut drifts = Vec::new();
        let mut max_drift = Decimal::ZERO;

        for ex in ExchangeId::ALL {
            for asset in ["USDT", "BTC", "ETH", "SOL"] {
                let local_q = portfolio.spot_balance(ex, asset);
                let delta = drifts_map
                    .get(&(ex, asset.to_string()))
                    .copied()
                    .unwrap_or(Decimal::ZERO);
                if !delta.is_zero() {
                    let reported_q = (local_q + delta).max(Decimal::ZERO);
                    let px = store.estimate_usd_price(asset).unwrap_or(dec!(1));
                    let d_usd = ((reported_q - local_q).abs() * px).round_dp(2);
                    if d_usd > max_drift {
                        max_drift = d_usd;
                    }
                    drifts.push(ReconciliationDriftItem {
                        exchange: ex,
                        asset: asset.to_string(),
                        local_ledger_qty: local_q.round_dp(4),
                        exchange_reported_qty: reported_q.round_dp(4),
                        drift_qty: delta.round_dp(4),
                        drift_usd: d_usd,
                    });
                }
            }
        }

        let status = if drifts.is_empty() {
            "RECONCILED_OK".to_string()
        } else {
            "DRIFT_DETECTED".to_string()
        };

        let checked_accounts = portfolio.snapshot_wallets(store).len();
        ReconciliationReport {
            checked_at_ms: Utc::now().timestamp_millis(),
            status,
            total_accounts_checked: checked_accounts,
            max_drift_usd: max_drift,
            drifts,
        }
    }

    pub fn snapshot(&self, portfolio: &AccountPortfolio, store: &MarketStore) -> TreasurySnapshot {
        let wallets = portfolio.snapshot_wallets(store);
        let wallet_eq: Decimal = wallets.iter().map(|w| w.estimated_equity_usd).sum();
        let inflight = self.in_flight_usd(store);
        let hlp_snap = self.hlp_vault.snapshot();
        TreasurySnapshot {
            wallet_equity_usd: wallet_eq.round_dp(2),
            in_flight_usd: inflight,
            total_protected_nav_usd: (wallet_eq + inflight + hlp_snap.deposited_equity_usdc)
                .round_dp(2),
            macro_hedge: self.macro_hedge_snapshot(portfolio, store),
            in_flight_transfers: self.transfers.read().clone(),
            last_reconciliation: self.reconcile_ledger(portfolio, store),
            hlp_vault: hlp_snap,
        }
    }
}
