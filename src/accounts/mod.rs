use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Result;
use chrono::Utc;
use parking_lot::{Mutex, RwLock};
use reqwest::Client;
use rust_decimal::Decimal;
use rust_decimal_macros::dec;
use serde::{Deserialize, Serialize};

use crate::persistence::RelationalStore;
use crate::security::{mask_api_key, SecretCipher};
use crate::types::ExchangeId;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccountEnvironment {
    Mainnet,
    ExchangeTestnet,
    LocalPaper,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccountMarginMode {
    /// Separate Spot and USD-M Futures wallets requiring internal transfers
    ClassicSplit,
    /// Unified Trading Account (UTA / Portfolio Margin) sharing collateral across Spot & Perp
    UnifiedTradingAccount,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExchangeAccount {
    pub account_id: String,
    pub label: String,
    pub exchange: ExchangeId,
    pub enabled: bool,
    pub environment: AccountEnvironment,
    pub margin_mode: AccountMarginMode,
    pub vip_tier: String,
    /// Supports negative values for Maker fee rebates (e.g., -0.5 bps)
    pub spot_maker_bps: Decimal,
    pub spot_taker_bps: Decimal,
    pub perp_maker_bps: Decimal,
    pub perp_taker_bps: Decimal,
    /// True if fees are deducted in BNB/OKB/MNT rather than Base Asset on Spot Buys
    pub platform_token_fee_discount: bool,
    pub max_orders_per_sec: u32,
    pub rest_weight_per_min: u32,
    pub api_key_masked: String,
    #[serde(default, skip_serializing)]
    pub encrypted_api_key: String,
    #[serde(default, skip_serializing)]
    pub encrypted_api_secret: String,
    #[serde(default, skip_serializing)]
    pub encrypted_passphrase: String,
    pub clock_offset_ms: i64,
    pub last_rtt_ms: Option<u64>,
    pub last_health_status: String,
    pub withdraw_permission_warning: bool,
}

/// Internal database storage model that preserves AES-256-GCM `enc:v1:...` ciphertexts at rest
/// while keeping `ExchangeAccount`'s public HTTP/WS `skip_serializing` guard intact.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct PersistedExchangeAccount {
    account_id: String,
    label: String,
    exchange: ExchangeId,
    enabled: bool,
    environment: AccountEnvironment,
    margin_mode: AccountMarginMode,
    vip_tier: String,
    spot_maker_bps: Decimal,
    spot_taker_bps: Decimal,
    perp_maker_bps: Decimal,
    perp_taker_bps: Decimal,
    platform_token_fee_discount: bool,
    max_orders_per_sec: u32,
    rest_weight_per_min: u32,
    api_key_masked: String,
    #[serde(default)]
    encrypted_api_key: String,
    #[serde(default)]
    encrypted_api_secret: String,
    #[serde(default)]
    encrypted_passphrase: String,
    #[serde(default)]
    clock_offset_ms: i64,
    #[serde(default)]
    last_rtt_ms: Option<u64>,
    #[serde(default)]
    last_health_status: String,
    #[serde(default)]
    withdraw_permission_warning: bool,
}

impl From<&ExchangeAccount> for PersistedExchangeAccount {
    fn from(a: &ExchangeAccount) -> Self {
        Self {
            account_id: a.account_id.clone(),
            label: a.label.clone(),
            exchange: a.exchange,
            enabled: a.enabled,
            environment: a.environment,
            margin_mode: a.margin_mode,
            vip_tier: a.vip_tier.clone(),
            spot_maker_bps: a.spot_maker_bps,
            spot_taker_bps: a.spot_taker_bps,
            perp_maker_bps: a.perp_maker_bps,
            perp_taker_bps: a.perp_taker_bps,
            platform_token_fee_discount: a.platform_token_fee_discount,
            max_orders_per_sec: a.max_orders_per_sec,
            rest_weight_per_min: a.rest_weight_per_min,
            api_key_masked: a.api_key_masked.clone(),
            encrypted_api_key: a.encrypted_api_key.clone(),
            encrypted_api_secret: a.encrypted_api_secret.clone(),
            encrypted_passphrase: a.encrypted_passphrase.clone(),
            clock_offset_ms: a.clock_offset_ms,
            last_rtt_ms: a.last_rtt_ms,
            last_health_status: a.last_health_status.clone(),
            withdraw_permission_warning: a.withdraw_permission_warning,
        }
    }
}

impl From<PersistedExchangeAccount> for ExchangeAccount {
    fn from(a: PersistedExchangeAccount) -> Self {
        Self {
            account_id: a.account_id,
            label: a.label,
            exchange: a.exchange,
            enabled: a.enabled,
            environment: a.environment,
            margin_mode: a.margin_mode,
            vip_tier: a.vip_tier,
            spot_maker_bps: a.spot_maker_bps,
            spot_taker_bps: a.spot_taker_bps,
            perp_maker_bps: a.perp_maker_bps,
            perp_taker_bps: a.perp_taker_bps,
            platform_token_fee_discount: a.platform_token_fee_discount,
            max_orders_per_sec: a.max_orders_per_sec,
            rest_weight_per_min: a.rest_weight_per_min,
            api_key_masked: a.api_key_masked,
            encrypted_api_key: a.encrypted_api_key,
            encrypted_api_secret: a.encrypted_api_secret,
            encrypted_passphrase: a.encrypted_passphrase,
            clock_offset_ms: a.clock_offset_ms,
            last_rtt_ms: a.last_rtt_ms,
            last_health_status: a.last_health_status,
            withdraw_permission_warning: a.withdraw_permission_warning,
        }
    }
}

impl ExchangeAccount {
    pub fn has_api_credentials(&self) -> bool {
        !self.encrypted_api_key.is_empty() && !self.encrypted_api_secret.is_empty()
    }

    /// Returns effective Spot REST base URL respecting Mainnet vs Official Exchange Testnet.
    pub fn effective_spot_rest_url(&self) -> &'static str {
        match (self.exchange, self.environment) {
            (ExchangeId::Binance, AccountEnvironment::ExchangeTestnet) => {
                "https://testnet.binance.vision"
            }
            (ExchangeId::Binance, _) => "https://data-api.binance.vision",
            (ExchangeId::Okx, _) => "https://www.okx.com",
            (ExchangeId::Bybit, AccountEnvironment::ExchangeTestnet) => {
                "https://api-testnet.bybit.com"
            }
            (ExchangeId::Bybit, _) => "https://api.bybit.com",
            (ExchangeId::Astralx, _) => "https://www.astralx.com",
        }
    }
}

/// Token-bucket rate limiter protecting an ExchangeAccount from HTTP 429/418 IP bans,
/// reserving the last 15% of capacity exclusively for emergency rollback / unwind orders.
pub struct AccountRateLimiter {
    tokens: f64,
    capacity: f64,
    refill_per_sec: f64,
    last_refill: Instant,
}

impl AccountRateLimiter {
    pub fn new(max_orders_per_sec: u32) -> Self {
        let cap = (max_orders_per_sec.max(2)) as f64;
        Self {
            tokens: cap,
            capacity: cap,
            refill_per_sec: cap,
            last_refill: Instant::now(),
        }
    }

    pub fn try_acquire(&mut self, is_emergency_unwind: bool) -> bool {
        let elapsed = self.last_refill.elapsed().as_secs_f64();
        if elapsed > 0.0 {
            self.tokens = (self.tokens + elapsed * self.refill_per_sec).min(self.capacity);
            self.last_refill = Instant::now();
        }
        let reserve_floor = if is_emergency_unwind {
            0.0
        } else {
            (self.capacity * 0.15).max(1.0)
        };
        if self.tokens - 1.0 >= reserve_floor {
            self.tokens -= 1.0;
            true
        } else {
            false
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct UpsertAccountPayload {
    pub account_id: String,
    pub label: String,
    pub exchange: ExchangeId,
    pub enabled: bool,
    pub environment: AccountEnvironment,
    pub margin_mode: AccountMarginMode,
    pub vip_tier: String,
    pub spot_maker_bps: Decimal,
    pub spot_taker_bps: Decimal,
    pub perp_maker_bps: Decimal,
    pub perp_taker_bps: Decimal,
    pub platform_token_fee_discount: bool,
    pub max_orders_per_sec: u32,
    pub rest_weight_per_min: u32,
    pub raw_api_key: Option<String>,
    pub raw_api_secret: Option<String>,
    pub raw_passphrase: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct AccountDiagnosticsReport {
    pub account_id: String,
    pub exchange: ExchangeId,
    pub reachable: bool,
    pub rtt_ms: u64,
    pub server_clock_offset_ms: i64,
    pub clock_sync_healthy: bool,
    pub credentials_configured: bool,
    pub margin_mode: AccountMarginMode,
    pub diagnostic_notes: String,
}

#[derive(Clone)]
pub struct AccountRegistry {
    accounts: Arc<RwLock<HashMap<String, ExchangeAccount>>>,
    limiters: Arc<Mutex<HashMap<String, AccountRateLimiter>>>,
    cipher: SecretCipher,
    http: Client,
    db: Option<RelationalStore>,
}

impl Default for AccountRegistry {
    fn default() -> Self {
        Self::new(SecretCipher::from_env())
    }
}

impl AccountRegistry {
    pub fn new(cipher: SecretCipher) -> Self {
        Self::new_with_db(cipher, None)
    }

    pub fn new_with_db(cipher: SecretCipher, db: Option<RelationalStore>) -> Self {
        let http = Client::builder()
            .timeout(Duration::from_millis(3500))
            .build()
            .expect("http client");
        let reg = Self {
            accounts: Arc::new(RwLock::new(HashMap::new())),
            limiters: Arc::new(Mutex::new(HashMap::new())),
            cipher,
            http,
            db,
        };

        let mut loaded_count = 0usize;
        if let Some(ref store) = reg.db {
            if let Ok(rows) = store.load_accounts_json() {
                let mut acc_guard = reg.accounts.write();
                let mut lim_guard = reg.limiters.lock();
                for raw in rows {
                    if let Ok(persisted) = serde_json::from_str::<PersistedExchangeAccount>(&raw) {
                        let acc = ExchangeAccount::from(persisted);
                        lim_guard.insert(
                            acc.account_id.clone(),
                            AccountRateLimiter::new(acc.max_orders_per_sec),
                        );
                        acc_guard.insert(acc.account_id.clone(), acc);
                        loaded_count += 1;
                    }
                }
            }
        }

        if loaded_count == 0 {
            reg.seed_defaults();
            reg.flush_all_to_db();
        }
        reg
    }

    fn persist_account(&self, acc: &ExchangeAccount) {
        if let Some(ref store) = self.db {
            let dto = PersistedExchangeAccount::from(acc);
            if let Ok(json_str) = serde_json::to_string(&dto) {
                let _ = store.upsert_account_json(
                    &acc.account_id,
                    acc.exchange.as_str(),
                    Utc::now().timestamp_millis(),
                    &json_str,
                );
            }
        }
    }

    pub fn flush_all_to_db(&self) {
        let snapshot: Vec<ExchangeAccount> = self.accounts.read().values().cloned().collect();
        for acc in &snapshot {
            self.persist_account(acc);
        }
    }

    fn seed_defaults(&self) {
        let defaults = vec![
            ExchangeAccount {
                account_id: "bn-main".to_string(),
                label: "Binance Master (Classic)".to_string(),
                exchange: ExchangeId::Binance,
                enabled: true,
                environment: AccountEnvironment::LocalPaper,
                margin_mode: AccountMarginMode::ClassicSplit,
                vip_tier: "VIP1 (BNB 25% Off)".to_string(),
                spot_maker_bps: dec!(6.75),
                spot_taker_bps: dec!(7.50),
                perp_maker_bps: dec!(1.80),
                perp_taker_bps: dec!(4.00),
                platform_token_fee_discount: true,
                max_orders_per_sec: 20,
                rest_weight_per_min: 1200,
                api_key_masked: String::new(),
                encrypted_api_key: String::new(),
                encrypted_api_secret: String::new(),
                encrypted_passphrase: String::new(),
                clock_offset_ms: 0,
                last_rtt_ms: Some(12),
                last_health_status: "READY (PAPER)".to_string(),
                withdraw_permission_warning: false,
            },
            ExchangeAccount {
                account_id: "okx-uta-01".to_string(),
                label: "OKX Institutional UTA".to_string(),
                exchange: ExchangeId::Okx,
                enabled: true,
                environment: AccountEnvironment::LocalPaper,
                margin_mode: AccountMarginMode::UnifiedTradingAccount,
                vip_tier: "VIP2 (UTA PM)".to_string(),
                spot_maker_bps: dec!(6.00),
                spot_taker_bps: dec!(8.00),
                perp_maker_bps: dec!(1.50),
                perp_taker_bps: dec!(4.50),
                platform_token_fee_discount: false,
                max_orders_per_sec: 20,
                rest_weight_per_min: 1000,
                api_key_masked: String::new(),
                encrypted_api_key: String::new(),
                encrypted_api_secret: String::new(),
                encrypted_passphrase: String::new(),
                clock_offset_ms: 0,
                last_rtt_ms: Some(15),
                last_health_status: "READY (UTA PAPER)".to_string(),
                withdraw_permission_warning: false,
            },
            ExchangeAccount {
                account_id: "bybit-uta-01".to_string(),
                label: "Bybit Prop Sub-01 (UTA)".to_string(),
                exchange: ExchangeId::Bybit,
                enabled: true,
                environment: AccountEnvironment::LocalPaper,
                margin_mode: AccountMarginMode::UnifiedTradingAccount,
                vip_tier: "VIP2 (Maker Rebate)".to_string(),
                spot_maker_bps: dec!(-0.50),
                spot_taker_bps: dec!(8.50),
                perp_maker_bps: dec!(-0.20),
                perp_taker_bps: dec!(5.00),
                platform_token_fee_discount: true,
                max_orders_per_sec: 20,
                rest_weight_per_min: 1000,
                api_key_masked: String::new(),
                encrypted_api_key: String::new(),
                encrypted_api_secret: String::new(),
                encrypted_passphrase: String::new(),
                clock_offset_ms: 0,
                last_rtt_ms: Some(18),
                last_health_status: "READY (UTA PAPER)".to_string(),
                withdraw_permission_warning: false,
            },
            ExchangeAccount {
                account_id: "astralx-main".to_string(),
                label: "AstralX Prop Master (Cross)".to_string(),
                exchange: ExchangeId::Astralx,
                enabled: true,
                environment: AccountEnvironment::LocalPaper,
                margin_mode: AccountMarginMode::ClassicSplit,
                vip_tier: "VIP1 (OpenAPI V10)".to_string(),
                spot_maker_bps: dec!(8.00),
                spot_taker_bps: dec!(10.00),
                perp_maker_bps: dec!(2.00),
                perp_taker_bps: dec!(5.00),
                platform_token_fee_discount: false,
                max_orders_per_sec: 20,
                rest_weight_per_min: 1000,
                api_key_masked: String::new(),
                encrypted_api_key: String::new(),
                encrypted_api_secret: String::new(),
                encrypted_passphrase: String::new(),
                clock_offset_ms: 0,
                last_rtt_ms: Some(14),
                last_health_status: "READY (PAPER)".to_string(),
                withdraw_permission_warning: false,
            },
        ];

        let mut acc_guard = self.accounts.write();
        let mut lim_guard = self.limiters.write_or_init();
        for acc in defaults {
            lim_guard.insert(
                acc.account_id.clone(),
                AccountRateLimiter::new(acc.max_orders_per_sec),
            );
            acc_guard.insert(acc.account_id.clone(), acc);
        }
    }

    pub fn list(&self) -> Vec<ExchangeAccount> {
        let mut out: Vec<ExchangeAccount> = self.accounts.read().values().cloned().collect();
        out.sort_by(|a, b| a.account_id.cmp(&b.account_id));
        out
    }

    pub fn get(&self, account_id: &str) -> Option<ExchangeAccount> {
        self.accounts.read().get(account_id).cloned()
    }

    pub fn primary_for_exchange(&self, ex: ExchangeId) -> Option<ExchangeAccount> {
        self.accounts
            .read()
            .values()
            .find(|a| a.exchange == ex && a.enabled)
            .cloned()
    }

    pub fn upsert(&self, payload: UpsertAccountPayload) -> Result<ExchangeAccount> {
        let id = payload.account_id.trim().to_lowercase();
        if id.is_empty() {
            anyhow::bail!("account_id cannot be empty");
        }

        let mut guard = self.accounts.write();
        let existing = guard.get(&id).cloned();

        let (enc_key, masked) = match payload
            .raw_api_key
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(k) => (self.cipher.encrypt(k)?, mask_api_key(k)),
            None => existing
                .as_ref()
                .map(|e| (e.encrypted_api_key.clone(), e.api_key_masked.clone()))
                .unwrap_or_default(),
        };

        let enc_sec = match payload
            .raw_api_secret
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(s) => self.cipher.encrypt(s)?,
            None => existing
                .as_ref()
                .map(|e| e.encrypted_api_secret.clone())
                .unwrap_or_default(),
        };

        let enc_pass = match payload
            .raw_passphrase
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(p) => self.cipher.encrypt(p)?,
            None => existing
                .as_ref()
                .map(|e| e.encrypted_passphrase.clone())
                .unwrap_or_default(),
        };

        if matches!(
            payload.environment,
            AccountEnvironment::Mainnet | AccountEnvironment::ExchangeTestnet
        ) && (enc_key.is_empty() || enc_sec.is_empty())
        {
            anyhow::bail!(
                "Safety guard: API Key & Secret are required before setting account '{}' to {:?}",
                id,
                payload.environment
            );
        }

        let updated = ExchangeAccount {
            account_id: id.clone(),
            label: payload.label,
            exchange: payload.exchange,
            enabled: payload.enabled,
            environment: payload.environment,
            margin_mode: payload.margin_mode,
            vip_tier: payload.vip_tier,
            spot_maker_bps: payload.spot_maker_bps,
            spot_taker_bps: payload.spot_taker_bps,
            perp_maker_bps: payload.perp_maker_bps,
            perp_taker_bps: payload.perp_taker_bps,
            platform_token_fee_discount: payload.platform_token_fee_discount,
            max_orders_per_sec: payload.max_orders_per_sec.max(1),
            rest_weight_per_min: payload.rest_weight_per_min.max(60),
            api_key_masked: masked,
            encrypted_api_key: enc_key,
            encrypted_api_secret: enc_sec,
            encrypted_passphrase: enc_pass,
            clock_offset_ms: existing.as_ref().map_or(0, |e| e.clock_offset_ms),
            last_rtt_ms: existing.as_ref().and_then(|e| e.last_rtt_ms),
            last_health_status: format!("READY ({:?})", payload.environment),
            withdraw_permission_warning: false,
        };

        self.limiters.lock().insert(
            id.clone(),
            AccountRateLimiter::new(updated.max_orders_per_sec),
        );
        guard.insert(id, updated.clone());
        drop(guard);

        self.persist_account(&updated);
        Ok(updated)
    }

    pub fn delete(&self, account_id: &str) -> bool {
        self.limiters.lock().remove(account_id);
        let removed = self.accounts.write().remove(account_id).is_some();
        if removed {
            if let Some(ref store) = self.db {
                let _ = store.delete_account(account_id);
            }
        }
        removed
    }

    pub fn acquire_order_quota(&self, account_id: &str, is_emergency_unwind: bool) -> bool {
        let mut guard = self.limiters.lock();
        if let Some(lim) = guard.get_mut(account_id) {
            lim.try_acquire(is_emergency_unwind)
        } else {
            true
        }
    }

    pub fn decrypt_credentials(&self, account_id: &str) -> Result<(String, String, String)> {
        let acc = self
            .get(account_id)
            .ok_or_else(|| anyhow::anyhow!("Account '{}' not found", account_id))?;
        Ok((
            self.cipher.decrypt(&acc.encrypted_api_key)?,
            self.cipher.decrypt(&acc.encrypted_api_secret)?,
            self.cipher.decrypt(&acc.encrypted_passphrase)?,
        ))
    }

    /// Probes the exchange's public server-time endpoint to calibrate NTP clock offset and measure RTT.
    pub async fn run_diagnostics(&self, account_id: &str) -> Result<AccountDiagnosticsReport> {
        let acc = self
            .get(account_id)
            .ok_or_else(|| anyhow::anyhow!("Account '{}' not found", account_id))?;

        let time_url = match acc.exchange {
            ExchangeId::Binance => format!("{}/api/v3/time", acc.effective_spot_rest_url()),
            ExchangeId::Okx => format!("{}/api/v5/public/time", acc.effective_spot_rest_url()),
            ExchangeId::Bybit => format!("{}/v5/market/time", acc.effective_spot_rest_url()),
            ExchangeId::Astralx => format!("{}/openapi/time", acc.effective_spot_rest_url()),
        };

        let start = Instant::now();
        let local_before = Utc::now().timestamp_millis();
        let resp = self.http.get(&time_url).send().await;
        let rtt_ms = start.elapsed().as_millis() as u64;
        let local_mid = local_before + (rtt_ms as i64 / 2);

        let (reachable, server_ts_opt, note) = match resp {
            Ok(r) if r.status().is_success() => {
                let val: serde_json::Value = r.json().await.unwrap_or_default();
                let srv_ms = match acc.exchange {
                    ExchangeId::Binance => val["serverTime"].as_i64(),
                    ExchangeId::Okx => val["data"][0]["ts"]
                        .as_str()
                        .and_then(|s| s.parse::<i64>().ok()),
                    ExchangeId::Bybit => val["time"].as_i64(),
                    ExchangeId::Astralx => val["serverTime"]
                        .as_i64()
                        .or_else(|| val["data"]["serverTime"].as_i64()),
                };
                (
                    true,
                    srv_ms,
                    format!(
                        "REST endpoint reachable ({}ms RTT); server clock offset auto-calibrated",
                        rtt_ms
                    ),
                )
            }
            Ok(r) => (
                false,
                None,
                format!(
                    "HTTP {} returned from {} (region restriction or testnet maintenance; WS/Paper operational)",
                    r.status(),
                    time_url
                ),
            ),
            Err(e) => (false, None, format!("Connection error: {}", e)),
        };

        let offset_ms = server_ts_opt.map_or(0, |srv| srv - local_mid);
        let clock_ok = offset_ms.abs() < 1000;

        if let Some(slot) = self.accounts.write().get_mut(account_id) {
            slot.clock_offset_ms = offset_ms;
            slot.last_rtt_ms = Some(rtt_ms);
            slot.last_health_status = if reachable {
                format!("ONLINE ({}ms, drift {:+}ms)", rtt_ms, offset_ms)
            } else {
                "WS_ONLY / PAPER".to_string()
            };
        }

        Ok(AccountDiagnosticsReport {
            account_id: acc.account_id.clone(),
            exchange: acc.exchange,
            reachable,
            rtt_ms,
            server_clock_offset_ms: offset_ms,
            clock_sync_healthy: clock_ok,
            credentials_configured: acc.has_api_credentials(),
            margin_mode: acc.margin_mode,
            diagnostic_notes: note,
        })
    }
}

trait MutexExt<T> {
    fn write_or_init(&self) -> parking_lot::MutexGuard<'_, T>;
}

impl<T> MutexExt<T> for Mutex<T> {
    fn write_or_init(&self) -> parking_lot::MutexGuard<'_, T> {
        self.lock()
    }
}
