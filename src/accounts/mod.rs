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

use crate::execution::live::{verify_exchange_credentials, WalletBalanceQuery};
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

/// 当前密钥最近一次只读验证的结果。仅保留状态和检查时间，重启后重新验证。
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct CredentialAccess {
    pub authenticated: bool,
    pub checked_at_ms: i64,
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
    #[serde(default)]
    pub has_api_key: bool,
    #[serde(default)]
    pub has_api_secret: bool,
    #[serde(default)]
    pub has_passphrase: bool,
    #[serde(default, skip_serializing)]
    pub encrypted_api_key: String,
    #[serde(default, skip_serializing)]
    pub encrypted_api_secret: String,
    #[serde(default, skip_serializing)]
    pub encrypted_passphrase: String,
    pub clock_offset_ms: i64,
    pub last_rtt_ms: Option<u64>,
    pub last_health_status: String,
    #[serde(default)]
    pub credential_access: Option<CredentialAccess>,
    pub withdraw_permission_warning: bool,
    #[serde(default)]
    pub recommended_region: String,
    #[serde(default)]
    pub server_timezone: String,
    #[serde(default)]
    pub server_utc_offset: String,
    #[serde(default)]
    pub detected_edge_pop: String,
    #[serde(default)]
    pub region_detect_source: String,
    /// 底层物理账户/密钥脱敏指纹（同一 Hyperliquid 主钱包地址或同一 API Key 共享相同指纹，用于识别假子账户与多策略密钥共用）。
    #[serde(default)]
    pub credential_fingerprint: String,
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
    #[serde(default)]
    recommended_region: String,
    #[serde(default)]
    server_timezone: String,
    #[serde(default)]
    server_utc_offset: String,
    #[serde(default)]
    detected_edge_pop: String,
    #[serde(default)]
    region_detect_source: String,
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
            recommended_region: a.recommended_region.clone(),
            server_timezone: a.server_timezone.clone(),
            server_utc_offset: a.server_utc_offset.clone(),
            detected_edge_pop: a.detected_edge_pop.clone(),
            region_detect_source: a.region_detect_source.clone(),
        }
    }
}

impl From<PersistedExchangeAccount> for ExchangeAccount {
    fn from(a: PersistedExchangeAccount) -> Self {
        let mut acc = Self {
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
            has_api_key: !a.encrypted_api_key.is_empty(),
            has_api_secret: !a.encrypted_api_secret.is_empty(),
            has_passphrase: !a.encrypted_passphrase.is_empty(),
            credential_access: None,
            encrypted_api_key: a.encrypted_api_key,
            encrypted_api_secret: a.encrypted_api_secret,
            encrypted_passphrase: a.encrypted_passphrase,
            clock_offset_ms: a.clock_offset_ms,
            last_rtt_ms: a.last_rtt_ms,
            last_health_status: a.last_health_status,
            withdraw_permission_warning: a.withdraw_permission_warning,
            recommended_region: a.recommended_region,
            server_timezone: a.server_timezone,
            server_utc_offset: a.server_utc_offset,
            detected_edge_pop: a.detected_edge_pop,
            region_detect_source: a.region_detect_source,
            credential_fingerprint: String::new(),
        };
        acc.ensure_region_populated();
        acc
    }
}

/// 根据交易所与明文 API Key（Hyperliquid 为主钱包/子账户 `0x...` 地址）生成不可逆物理身份指纹。
pub fn compute_credential_fingerprint(exchange: ExchangeId, raw_api_key: &str) -> String {
    use sha2::{Digest, Sha256};
    let trimmed = raw_api_key.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let canonical = if exchange == ExchangeId::Hyperliquid {
        let stripped = trimmed
            .strip_prefix("0x")
            .or_else(|| trimmed.strip_prefix("0X"))
            .unwrap_or(trimmed)
            .to_ascii_lowercase();
        format!("hyperliquid:wallet:0x{}", stripped)
    } else {
        format!("{}:key:{}", exchange.as_str(), trimmed)
    };
    let digest = Sha256::digest(canonical.as_bytes());
    format!("{}:{}", exchange.as_str(), hex::encode(&digest[..8]))
}

impl ExchangeAccount {
    /// 返回账户底层物理身份键（优先使用密钥/钱包地址指纹，未配密钥时回退为 `account_id`）。
    pub fn physical_identity_key(&self) -> String {
        if !self.credential_fingerprint.is_empty() {
            self.credential_fingerprint.clone()
        } else {
            format!("acct:{}:{}", self.exchange.as_str(), self.account_id)
        }
    }

    /// 校验检测所用的交易所、环境和加密凭证是否仍与当前账户一致。
    pub(crate) fn same_credentials(&self, tested: &Self) -> bool {
        let same_venue = self.exchange == tested.exchange && self.environment == tested.environment;
        let same_key_pair = self.encrypted_api_key == tested.encrypted_api_key
            && self.encrypted_api_secret == tested.encrypted_api_secret;
        same_venue && same_key_pair && self.encrypted_passphrase == tested.encrypted_passphrase
    }

    /// 判断该账户是否已具备对应交易所所需的 API 凭证（AstralX 支持单 API Key 模式，OKX 需同时具备口令）。
    pub fn has_api_credentials(&self) -> bool {
        match self.exchange {
            ExchangeId::Astralx => !self.encrypted_api_key.is_empty(),
            ExchangeId::Okx => {
                !self.encrypted_api_key.is_empty()
                    && !self.encrypted_api_secret.is_empty()
                    && !self.encrypted_passphrase.is_empty()
            }
            ExchangeId::Binance
            | ExchangeId::Bybit
            | ExchangeId::Hotcoin
            | ExchangeId::Hyperliquid => {
                !self.encrypted_api_key.is_empty() && !self.encrypted_api_secret.is_empty()
            }
        }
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
            (ExchangeId::Hotcoin, _) => "https://api.hotcoinfin.com",
            (ExchangeId::Hyperliquid, AccountEnvironment::ExchangeTestnet) => {
                "https://api.hyperliquid-testnet.xyz"
            }
            (ExchangeId::Hyperliquid, _) => "https://api.hyperliquid.xyz",
        }
    }

    /// 当推荐地区与服务器时区尚未填充（例如反序列化旧版历史记录）时，按交易所撮合核心机房基线自动补全。
    pub fn ensure_region_populated(&mut self) {
        if !self.recommended_region.is_empty() && !self.server_timezone.is_empty() {
            return;
        }
        let (region, tz, offset) = default_exchange_region_profile(self.exchange);
        self.recommended_region = region.to_string();
        self.server_timezone = tz.to_string();
        self.server_utc_offset = offset.to_string();
        if self.region_detect_source.is_empty() {
            self.region_detect_source = "topology_auto".to_string();
        }
    }
}

/// 返回各交易所撮合引擎核心机房所在的标准云区域代码、IANA 时区与 UTC 偏移量。
pub fn default_exchange_region_profile(
    exchange: ExchangeId,
) -> (&'static str, &'static str, &'static str) {
    match exchange {
        ExchangeId::Binance => ("ap-northeast-1", "Asia/Tokyo", "UTC+9"),
        ExchangeId::Okx => ("ap-east-1", "Asia/Hong_Kong", "UTC+8"),
        ExchangeId::Bybit => ("ap-southeast-1", "Asia/Singapore", "UTC+8"),
        ExchangeId::Astralx => ("ap-east-1", "Asia/Hong_Kong", "UTC+8"),
        ExchangeId::Hotcoin => ("ap-southeast-1", "Asia/Singapore", "UTC+8"),
        ExchangeId::Hyperliquid => ("ap-northeast-1", "Asia/Tokyo", "UTC+9"),
    }
}

/// 将云厂商标准区域代码映射为 `(云区域代码, IANA 时区, UTC 偏移)`。
pub fn region_timezone_from_cloud_region(
    region: &str,
) -> Option<(&'static str, &'static str, &'static str)> {
    match region.trim().to_lowercase().as_str() {
        "ap-northeast-1" | "ap-northeast-3" => Some(("ap-northeast-1", "Asia/Tokyo", "UTC+9")),
        "ap-northeast-2" => Some(("ap-northeast-2", "Asia/Seoul", "UTC+9")),
        "ap-east-1" => Some(("ap-east-1", "Asia/Hong_Kong", "UTC+8")),
        "ap-east-2" => Some(("ap-east-2", "Asia/Taipei", "UTC+8")),
        "ap-southeast-1" => Some(("ap-southeast-1", "Asia/Singapore", "UTC+8")),
        "eu-central-1" => Some(("eu-central-1", "Europe/Berlin", "UTC+1")),
        "eu-west-1" | "eu-west-2" => Some(("eu-west-2", "Europe/London", "UTC+0")),
        "us-east-1" | "us-east-2" => Some(("us-east-1", "America/New_York", "UTC-5")),
        "us-west-1" | "us-west-2" => Some(("us-west-1", "America/Los_Angeles", "UTC-8")),
        _ => None,
    }
}

/// 将 HTTP 响应头（CloudFront / Cloudflare / Fastly）中的 3 位 IATA 机场 POP 代码映射为云区域与标准时区。
pub fn region_timezone_from_iata_pop(
    pop: &str,
) -> Option<(&'static str, &'static str, &'static str)> {
    match pop.trim().to_uppercase().as_str() {
        "NRT" | "HND" | "KIX" => Some(("ap-northeast-1", "Asia/Tokyo", "UTC+9")),
        "ICN" | "GMP" => Some(("ap-northeast-2", "Asia/Seoul", "UTC+9")),
        "HKG" => Some(("ap-east-1", "Asia/Hong_Kong", "UTC+8")),
        "TPE" => Some(("ap-east-2", "Asia/Taipei", "UTC+8")),
        "SIN" | "KUL" => Some(("ap-southeast-1", "Asia/Singapore", "UTC+8")),
        "FRA" | "MUC" | "AMS" => Some(("eu-central-1", "Europe/Berlin", "UTC+1")),
        "LHR" | "DUB" => Some(("eu-west-2", "Europe/London", "UTC+0")),
        "IAD" | "EWR" | "JFK" | "BOS" | "ORD" | "ATL" => {
            Some(("us-east-1", "America/New_York", "UTC-5"))
        }
        "SJC" | "SFO" | "LAX" | "SEA" | "PDX" => {
            Some(("us-west-1", "America/Los_Angeles", "UTC-8"))
        }
        _ => None,
    }
}

/// 从交易所 HTTP 响应头提取 3 位大写 IATA 接入机房代码（支持 `x-amz-cf-pop`、`cf-ray` 与 `x-served-by`）。
pub fn extract_edge_pop_from_headers(headers: &reqwest::header::HeaderMap) -> Option<String> {
    if let Some(cf_pop) = headers.get("x-amz-cf-pop").and_then(|v| v.to_str().ok()) {
        let prefix: String = cf_pop
            .trim()
            .chars()
            .take(3)
            .filter(|c| c.is_ascii_alphabetic())
            .collect();
        if prefix.len() == 3 {
            return Some(prefix.to_uppercase());
        }
    }
    for key in ["cf-ray", "x-served-by"] {
        if let Some(val) = headers.get(key).and_then(|v| v.to_str().ok()) {
            if let Some(tail) = val.trim().rsplit('-').next() {
                let code: String = tail
                    .chars()
                    .take(3)
                    .filter(|c| c.is_ascii_alphabetic())
                    .collect();
                if code.len() == 3 {
                    return Some(code.to_uppercase());
                }
            }
        }
    }
    None
}

/// 综合多区域节点实测最低 RTT、HTTP 机房 POP 响应头与交易所撮合核心拓扑，计算推荐部署地区与服务器时区。
fn resolve_detected_region(
    exchange: ExchangeId,
    fleet_hint: Option<(&str, &str, u64)>,
    edge_pop: Option<&str>,
    rtt_ms: Option<u64>,
) -> (String, String, String, String, String) {
    if let Some((worker_region, worker_id, worker_rtt)) = fleet_hint {
        if let Some((reg, tz, off)) = region_timezone_from_cloud_region(worker_region) {
            return (
                reg.to_string(),
                tz.to_string(),
                off.to_string(),
                format!("{} ({}ms)", worker_id, worker_rtt),
                "fleet_rtt".to_string(),
            );
        }
    }
    if let Some(pop) = edge_pop {
        let is_colocated_or_dynamic = rtt_ms.is_some_and(|ms| ms <= 12)
            || matches!(exchange, ExchangeId::Astralx | ExchangeId::Hotcoin);
        let (reg, tz, off) = if is_colocated_or_dynamic {
            region_timezone_from_iata_pop(pop)
                .unwrap_or_else(|| default_exchange_region_profile(exchange))
        } else {
            default_exchange_region_profile(exchange)
        };
        return (
            reg.to_string(),
            tz.to_string(),
            off.to_string(),
            format!("POP:{}", pop),
            "http_probe".to_string(),
        );
    }
    let (reg, tz, off) = default_exchange_region_profile(exchange);
    (
        reg.to_string(),
        tz.to_string(),
        off.to_string(),
        String::new(),
        "topology_auto".to_string(),
    )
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
    #[serde(default)]
    pub clear_credentials: bool,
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
    pub recommended_region: String,
    pub server_timezone: String,
    pub server_utc_offset: String,
    pub detected_edge_pop: String,
    pub region_detect_source: String,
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
        Self::new_with_db_and_seed(cipher, None, false)
    }

    pub fn new_with_db(cipher: SecretCipher, db: Option<RelationalStore>) -> Self {
        Self::new_with_db_and_seed(cipher, db, false)
    }

    /// 初始化多账户加密注册表，仅当 `seed_demo_data` 显式为 `true` 时在空库注入本地模拟盘演示账户。
    pub fn new_with_db_and_seed(
        cipher: SecretCipher,
        db: Option<RelationalStore>,
        seed_demo_data: bool,
    ) -> Self {
        let http = Client::builder()
            .tcp_nodelay(true)
            .pool_idle_timeout(Duration::from_secs(90))
            .pool_max_idle_per_host(4)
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
                        let mut acc = ExchangeAccount::from(persisted);
                        if !acc.encrypted_api_key.is_empty() {
                            if let Ok(raw_k) = reg.cipher.decrypt(&acc.encrypted_api_key) {
                                acc.credential_fingerprint =
                                    compute_credential_fingerprint(acc.exchange, &raw_k);
                            }
                        }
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

        if seed_demo_data {
            if loaded_count == 0 {
                reg.seed_defaults();
                reg.flush_all_to_db();
            } else {
                reg.ensure_hotcoin_default_seeded();
                reg.ensure_hyperliquid_default_seeded();
            }
        } else if loaded_count > 0 {
            reg.ensure_hyperliquid_default_seeded();
        }
        reg
    }

    /// 当从既有持久化数据库加载账户且尚未包含任何 Hyperliquid 账户时，自动补种默认零下单观测账户以便实时行情对比开箱即用。
    fn ensure_hyperliquid_default_seeded(&self) {
        let has_hl = self
            .accounts
            .read()
            .values()
            .any(|a| a.exchange == ExchangeId::Hyperliquid);
        if has_hl {
            return;
        }
        let default_hl = Self::default_hyperliquid_account();
        self.limiters.lock().insert(
            default_hl.account_id.clone(),
            AccountRateLimiter::new(default_hl.max_orders_per_sec),
        );
        self.accounts
            .write()
            .insert(default_hl.account_id.clone(), default_hl.clone());
        self.persist_account(&default_hl);
    }

    fn default_hyperliquid_account() -> ExchangeAccount {
        ExchangeAccount {
            account_id: "hyperliquid-main".to_string(),
            label: "Hyperliquid L1 Perp DEX".to_string(),
            exchange: ExchangeId::Hyperliquid,
            enabled: true,
            environment: AccountEnvironment::LocalPaper,
            margin_mode: AccountMarginMode::UnifiedTradingAccount,
            vip_tier: "Base Tier (1h Funding / EIP-712)".to_string(),
            spot_maker_bps: dec!(4.00),
            spot_taker_bps: dec!(7.00),
            perp_maker_bps: dec!(1.50),
            perp_taker_bps: dec!(4.50),
            platform_token_fee_discount: false,
            max_orders_per_sec: 25,
            rest_weight_per_min: 1200,
            api_key_masked: String::new(),
            has_api_key: false,
            has_api_secret: false,
            has_passphrase: false,
            encrypted_api_key: String::new(),
            encrypted_api_secret: String::new(),
            encrypted_passphrase: String::new(),
            clock_offset_ms: 0,
            last_rtt_ms: Some(15),
            last_health_status: "READY (L1 PAPER)".to_string(),
            credential_access: None,
            withdraw_permission_warning: false,
            recommended_region: "ap-northeast-1".to_string(),
            server_timezone: "Asia/Tokyo".to_string(),
            server_utc_offset: "UTC+9".to_string(),
            detected_edge_pop: String::new(),
            region_detect_source: "topology_auto".to_string(),
            credential_fingerprint: String::new(),
        }
    }

    /// 当从既有持久化数据库加载账户且尚未包含任何 Hotcoin 账户时，自动补种默认模拟盘账户以便开箱即用。
    fn ensure_hotcoin_default_seeded(&self) {
        let has_hotcoin = self
            .accounts
            .read()
            .values()
            .any(|a| a.exchange == ExchangeId::Hotcoin);
        if has_hotcoin {
            return;
        }
        let default_hotcoin = Self::default_hotcoin_account();
        self.limiters.lock().insert(
            default_hotcoin.account_id.clone(),
            AccountRateLimiter::new(default_hotcoin.max_orders_per_sec),
        );
        self.accounts
            .write()
            .insert(default_hotcoin.account_id.clone(), default_hotcoin.clone());
        self.persist_account(&default_hotcoin);
    }

    fn default_hotcoin_account() -> ExchangeAccount {
        ExchangeAccount {
            account_id: "hotcoin-main".to_string(),
            label: "Hotcoin Global Master".to_string(),
            exchange: ExchangeId::Hotcoin,
            enabled: true,
            environment: AccountEnvironment::LocalPaper,
            margin_mode: AccountMarginMode::ClassicSplit,
            vip_tier: "VIP0 (API V1/Perp)".to_string(),
            spot_maker_bps: dec!(10.00),
            spot_taker_bps: dec!(20.00),
            perp_maker_bps: dec!(2.00),
            perp_taker_bps: dec!(6.00),
            platform_token_fee_discount: false,
            max_orders_per_sec: 15,
            rest_weight_per_min: 900,
            api_key_masked: String::new(),
            has_api_key: false,
            has_api_secret: false,
            has_passphrase: false,
            encrypted_api_key: String::new(),
            encrypted_api_secret: String::new(),
            encrypted_passphrase: String::new(),
            clock_offset_ms: 0,
            last_rtt_ms: Some(16),
            last_health_status: "READY (PAPER)".to_string(),
            credential_access: None,
            withdraw_permission_warning: false,
            recommended_region: "ap-southeast-1".to_string(),
            server_timezone: "Asia/Singapore".to_string(),
            server_utc_offset: "UTC+8".to_string(),
            detected_edge_pop: String::new(),
            region_detect_source: "topology_auto".to_string(),
            credential_fingerprint: String::new(),
        }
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
                has_api_key: false,
                has_api_secret: false,
                has_passphrase: false,
                encrypted_api_key: String::new(),
                encrypted_api_secret: String::new(),
                encrypted_passphrase: String::new(),
                clock_offset_ms: 0,
                last_rtt_ms: Some(12),
                last_health_status: "READY (PAPER)".to_string(),
                credential_access: None,
                withdraw_permission_warning: false,
                recommended_region: "ap-northeast-1".to_string(),
                server_timezone: "Asia/Tokyo".to_string(),
                server_utc_offset: "UTC+9".to_string(),
                detected_edge_pop: String::new(),
                region_detect_source: "topology_auto".to_string(),
                credential_fingerprint: String::new(),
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
                has_api_key: false,
                has_api_secret: false,
                has_passphrase: false,
                encrypted_api_key: String::new(),
                encrypted_api_secret: String::new(),
                encrypted_passphrase: String::new(),
                clock_offset_ms: 0,
                last_rtt_ms: Some(15),
                last_health_status: "READY (UTA PAPER)".to_string(),
                credential_access: None,
                withdraw_permission_warning: false,
                recommended_region: "ap-east-1".to_string(),
                server_timezone: "Asia/Hong_Kong".to_string(),
                server_utc_offset: "UTC+8".to_string(),
                detected_edge_pop: String::new(),
                region_detect_source: "topology_auto".to_string(),
                credential_fingerprint: String::new(),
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
                has_api_key: false,
                has_api_secret: false,
                has_passphrase: false,
                encrypted_api_key: String::new(),
                encrypted_api_secret: String::new(),
                encrypted_passphrase: String::new(),
                clock_offset_ms: 0,
                last_rtt_ms: Some(18),
                last_health_status: "READY (UTA PAPER)".to_string(),
                credential_access: None,
                withdraw_permission_warning: false,
                recommended_region: "ap-southeast-1".to_string(),
                server_timezone: "Asia/Singapore".to_string(),
                server_utc_offset: "UTC+8".to_string(),
                detected_edge_pop: String::new(),
                region_detect_source: "topology_auto".to_string(),
                credential_fingerprint: String::new(),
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
                has_api_key: false,
                has_api_secret: false,
                has_passphrase: false,
                encrypted_api_key: String::new(),
                encrypted_api_secret: String::new(),
                encrypted_passphrase: String::new(),
                clock_offset_ms: 0,
                last_rtt_ms: Some(14),
                last_health_status: "READY (PAPER)".to_string(),
                credential_access: None,
                withdraw_permission_warning: false,
                recommended_region: "ap-east-1".to_string(),
                server_timezone: "Asia/Hong_Kong".to_string(),
                server_utc_offset: "UTC+8".to_string(),
                detected_edge_pop: String::new(),
                region_detect_source: "topology_auto".to_string(),
                credential_fingerprint: String::new(),
            },
            Self::default_hotcoin_account(),
            Self::default_hyperliquid_account(),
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

    /// 检测账户注册表当前是否使用了显式配置的自定义 `ARB_MASTER_KEY` 主密钥。
    pub fn is_using_custom_master_key(&self) -> bool {
        self.cipher.is_custom_master_key()
    }

    /// 返回指定交易所的主可用账户（优先选取已配置完整 API 凭证且启用的账户，其次为任意已启用账户）。
    pub fn primary_for_exchange(&self, ex: ExchangeId) -> Option<ExchangeAccount> {
        self.mainnet_pool_for_exchange(ex)
            .into_iter()
            .next()
            .or_else(|| {
                let mut all: Vec<ExchangeAccount> = self
                    .accounts
                    .read()
                    .values()
                    .filter(|a| a.exchange == ex && a.enabled)
                    .cloned()
                    .collect();
                all.sort_by(Self::compare_pool_order);
                all.into_iter().find(|a| a.has_api_credentials()).or_else(|| {
                    let mut fallback: Vec<ExchangeAccount> = self
                        .accounts
                        .read()
                        .values()
                        .filter(|a| a.exchange == ex && a.enabled)
                        .cloned()
                        .collect();
                    fallback.sort_by(Self::compare_pool_order);
                    fallback.into_iter().next()
                })
            })
    }

    fn compare_pool_order(a: &ExchangeAccount, b: &ExchangeAccount) -> std::cmp::Ordering {
        let rank = |id: &str| -> u8 {
            if id.contains("main") || id.contains("master") {
                0
            } else {
                1
            }
        };
        rank(&a.account_id)
            .cmp(&rank(&b.account_id))
            .then_with(|| a.account_id.cmp(&b.account_id))
    }

    /// 返回指定交易所下可用于实盘抢占的全部启用正式网（Mainnet）且凭证齐全的账户池（主账户优先，子账户按 ID 稳定排序）。
    pub fn mainnet_pool_for_exchange(&self, ex: ExchangeId) -> Vec<ExchangeAccount> {
        let mut pool: Vec<ExchangeAccount> = self
            .accounts
            .read()
            .values()
            .filter(|a| {
                a.exchange == ex
                    && a.enabled
                    && a.environment == AccountEnvironment::Mainnet
                    && a.has_api_credentials()
            })
            .cloned()
            .collect();
        pool.sort_by(Self::compare_pool_order);
        pool
    }

    /// 查询指定账户 ID 的底层物理身份键（用于多子账户与同密钥冲突识别）。
    pub fn physical_identity_for(&self, account_id: &str) -> String {
        self.accounts
            .read()
            .get(account_id)
            .map_or_else(|| format!("acct:{}", account_id), ExchangeAccount::physical_identity_key)
    }

    /// 检测注册表内共享同一底层物理密钥/钱包地址的账户，返回 `account_id -> [共享同一底层密钥的其他 account_id]`。
    pub fn duplicate_credential_peers(&self) -> HashMap<String, Vec<String>> {
        let guard = self.accounts.read();
        let mut by_fp: HashMap<String, Vec<String>> = HashMap::new();
        for acc in guard.values() {
            if !acc.credential_fingerprint.is_empty() {
                by_fp
                    .entry(acc.credential_fingerprint.clone())
                    .or_default()
                    .push(acc.account_id.clone());
            }
        }
        let mut out = HashMap::new();
        for (_, mut ids) in by_fp {
            if ids.len() > 1 {
                ids.sort();
                for id in &ids {
                    let others: Vec<String> =
                        ids.iter().filter(|other| *other != id).cloned().collect();
                    out.insert(id.clone(), others);
                }
            }
        }
        out
    }

    /// 根据入参中的新密钥或 `clear_credentials` 清空指令，结合既有加密记录解析更新后的加密凭证三元组。
    fn resolve_encrypted_credentials(
        &self,
        payload: &UpsertAccountPayload,
        existing: Option<&ExchangeAccount>,
    ) -> Result<((String, String), String, String)> {
        let base = if payload.clear_credentials {
            None
        } else {
            existing
        };
        let k = match payload
            .raw_api_key
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(raw_k) => (self.cipher.encrypt(raw_k)?, mask_api_key(raw_k)),
            None => base
                .map(|e| (e.encrypted_api_key.clone(), e.api_key_masked.clone()))
                .unwrap_or_default(),
        };
        let s = match payload
            .raw_api_secret
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty())
        {
            Some(raw_s) => self.cipher.encrypt(raw_s)?,
            None => base
                .map(|e| e.encrypted_api_secret.clone())
                .unwrap_or_default(),
        };
        let p = match payload
            .raw_passphrase
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty())
        {
            Some(raw_p) => self.cipher.encrypt(raw_p)?,
            None => base
                .map(|e| e.encrypted_passphrase.clone())
                .unwrap_or_default(),
        };
        Ok((k, s, p))
    }

    /// 校验实盘或官方测试网环境下的最低必需凭证是否齐全（AstralX 仅需单个 API Key，OKX 需含口令）。
    fn validate_environment_credentials(
        id: &str,
        payload: &UpsertAccountPayload,
        enc_key: &str,
        enc_sec: &str,
        enc_pass: &str,
    ) -> Result<()> {
        if !matches!(
            payload.environment,
            AccountEnvironment::Mainnet | AccountEnvironment::ExchangeTestnet
        ) {
            return Ok(());
        }
        let creds_ok = match payload.exchange {
            ExchangeId::Astralx => !enc_key.is_empty(),
            ExchangeId::Okx => !enc_key.is_empty() && !enc_sec.is_empty() && !enc_pass.is_empty(),
            _ => !enc_key.is_empty() && !enc_sec.is_empty(),
        };
        if !creds_ok {
            let req_fields = match payload.exchange {
                ExchangeId::Astralx => "API Key",
                ExchangeId::Okx => "API Key、API Secret 与 Passphrase 口令",
                ExchangeId::Hyperliquid => {
                    "主钱包地址 0x... (填入 API Key) 与 Agent/主钱包私钥 0x... (填入 API Secret)"
                }
                _ => "API Key 与 API Secret",
            };
            anyhow::bail!(
                "安全保护：将账户 '{}' 设为实盘或测试网前，请先填写 {}（若要清空密钥，请先将运行环境切回「本地模拟盘」）",
                id,
                req_fields
            );
        }
        Ok(())
    }

    /// 新增或更新交易所账户配置（支持留空保留原加密密钥、输入新值替换、显式清空已保存密钥及 AstralX 单 Key 模式）。
    pub fn upsert(&self, payload: UpsertAccountPayload) -> Result<ExchangeAccount> {
        let id = payload.account_id.trim().to_lowercase();
        if id.is_empty() {
            anyhow::bail!("account_id cannot be empty");
        }

        let mut guard = self.accounts.write();
        let existing = guard.get(&id).cloned();
        let ((enc_key, masked), enc_sec, enc_pass) =
            self.resolve_encrypted_credentials(&payload, existing.as_ref())?;
        Self::validate_environment_credentials(&id, &payload, &enc_key, &enc_sec, &enc_pass)?;

        let same_exchange = existing
            .as_ref()
            .is_some_and(|e| e.exchange == payload.exchange);
        let (def_reg, def_tz, def_off) = default_exchange_region_profile(payload.exchange);
        let (rec_reg, srv_tz, srv_off, edge_pop, detect_src) = match existing.as_ref() {
            Some(prev) if same_exchange && !prev.recommended_region.is_empty() => (
                prev.recommended_region.clone(),
                prev.server_timezone.clone(),
                prev.server_utc_offset.clone(),
                prev.detected_edge_pop.clone(),
                prev.region_detect_source.clone(),
            ),
            _ => (
                def_reg.to_string(),
                def_tz.to_string(),
                def_off.to_string(),
                String::new(),
                "topology_auto".to_string(),
            ),
        };

        let fingerprint = if enc_key.is_empty() {
            String::new()
        } else {
            self.cipher
                .decrypt(&enc_key)
                .map(|raw_k| compute_credential_fingerprint(payload.exchange, &raw_k))
                .unwrap_or_default()
        };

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
            has_api_key: !enc_key.is_empty(),
            has_api_secret: !enc_sec.is_empty(),
            has_passphrase: !enc_pass.is_empty(),
            encrypted_api_key: enc_key,
            encrypted_api_secret: enc_sec,
            encrypted_passphrase: enc_pass,
            clock_offset_ms: existing.as_ref().map_or(0, |e| e.clock_offset_ms),
            last_rtt_ms: existing.as_ref().and_then(|e| e.last_rtt_ms),
            last_health_status: format!("READY ({:?})", payload.environment),
            credential_access: None,
            withdraw_permission_warning: false,
            recommended_region: rec_reg,
            server_timezone: srv_tz,
            server_utc_offset: srv_off,
            detected_edge_pop: edge_pop,
            region_detect_source: detect_src,
            credential_fingerprint: fingerprint,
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

    /// 读取指定账户的密钥、签名私钥和口令。
    pub fn decrypt_credentials(&self, account_id: &str) -> Result<(String, String, String)> {
        let acc = self
            .get(account_id)
            .ok_or_else(|| anyhow::anyhow!("Account '{}' not found", account_id))?;
        self.decrypt_account_snapshot(&acc)
    }

    /// 从同一份账户快照解密三项凭证，避免异步检测期间切换到其他密钥。
    pub(crate) fn decrypt_account_snapshot(
        &self,
        acc: &ExchangeAccount,
    ) -> Result<(String, String, String)> {
        Ok((
            self.cipher.decrypt(&acc.encrypted_api_key)?,
            self.cipher.decrypt(&acc.encrypted_api_secret)?,
            self.cipher.decrypt(&acc.encrypted_passphrase)?,
        ))
    }

    /// 先发送一次不计时的预热请求激活 Keep-Alive TLS 会话，再在热连接上精确测量源站单次 HTTPS RTT 与本地中点时间戳（Hyperliquid 使用 `POST /info`）。
    async fn probe_warm_time_endpoint(
        &self,
        exchange: ExchangeId,
        time_url: &str,
    ) -> (
        u64,
        i64,
        std::result::Result<reqwest::Response, reqwest::Error>,
    ) {
        let send_probe = || {
            if exchange == ExchangeId::Hyperliquid {
                self.http
                    .post(time_url)
                    .json(&serde_json::json!({ "type": "meta" }))
                    .send()
            } else {
                self.http.get(time_url).send()
            }
        };
        if let Ok(warm_resp) = send_probe().await {
            let _ = warm_resp.bytes().await;
        }
        let start = Instant::now();
        let local_before = Utc::now().timestamp_millis();
        let resp = send_probe().await;
        let rtt_ms = (start.elapsed().as_millis() as u64).max(1);
        let local_mid = local_before + (rtt_ms as i64 / 2);
        (rtt_ms, local_mid, resp)
    }

    /// 将在线执行节点心跳上报的各交易所热连接最低 RTT 实时同步到内存账户状态，使集群拓扑、推荐地区与状态列延迟保持一致。
    pub fn sync_live_venue_latencies(&self, best_by_venue: &[(ExchangeId, String, String, u64)]) {
        if best_by_venue.is_empty() {
            return;
        }
        let mut guard = self.accounts.write();
        for slot in guard.values_mut() {
            if !slot.enabled {
                continue;
            }
            let Some((_, worker_region, worker_id, rtt_ms)) = best_by_venue
                .iter()
                .find(|(ex, _, _, _)| *ex == slot.exchange)
            else {
                continue;
            };
            slot.last_rtt_ms = Some(*rtt_ms);
            slot.detected_edge_pop = format!("{} ({}ms)", worker_id, rtt_ms);
            if slot.region_detect_source.is_empty()
                || slot.region_detect_source == "topology_auto"
                || slot.region_detect_source == "fleet_rtt"
            {
                if let Some((reg, tz, off)) = region_timezone_from_cloud_region(worker_region) {
                    slot.recommended_region = reg.to_string();
                    slot.server_timezone = tz.to_string();
                    slot.server_utc_offset = off.to_string();
                    slot.region_detect_source = "fleet_rtt".to_string();
                }
            }
            if slot.last_health_status.starts_with("ONLINE (") {
                slot.last_health_status =
                    format!("ONLINE ({}ms, drift {:+}ms)", rtt_ms, slot.clock_offset_ms);
            }
        }
    }

    /// 只读验证已启用的实盘和测试网账户，跳过刚保存或手动验证过的账户。
    pub async fn refresh_credential_access(&self, account_id: &str) {
        const MIN_CHECK_INTERVAL_MS: i64 = 60_000;
        let Some(acc) = self.get(account_id) else {
            return;
        };
        let active = acc.enabled && acc.environment != AccountEnvironment::LocalPaper;
        if !active || !acc.has_api_credentials() {
            return;
        }
        let checked_at_ms = Utc::now().timestamp_millis();
        if let Some(previous) = acc.credential_access {
            if checked_at_ms - previous.checked_at_ms < MIN_CHECK_INTERVAL_MS {
                return;
            }
        }
        let mut access = CredentialAccess {
            authenticated: false,
            checked_at_ms,
        };
        let Ok((key, secret, passphrase)) = self.decrypt_account_snapshot(&acc) else {
            self.update_credential_verify_status(&acc, access, None);
            return;
        };
        let query = WalletBalanceQuery {
            exchange: acc.exchange,
            is_testnet: acc.environment == AccountEnvironment::ExchangeTestnet,
            api_key: &key,
            api_secret: &secret,
            passphrase: &passphrase,
            clock_offset_ms: acc.clock_offset_ms,
        };
        let report = verify_exchange_credentials(&self.http, &query).await;
        access.authenticated = report.authenticated;
        self.update_credential_verify_status(&acc, access, None);
    }

    /// 按请求发起时间写入匹配当前密钥的结果，忽略换钥、删除或乱序返回的旧请求。
    /// 自动检查仅更新实时快照，手动测试传入提币权限结果时才更新持久化警告。
    pub fn update_credential_verify_status(
        &self,
        tested: &ExchangeAccount,
        access: CredentialAccess,
        withdraw_warn: Option<bool>,
    ) {
        let mut accounts = self.accounts.write();
        let Some(slot) = accounts.get_mut(&tested.account_id) else {
            return;
        };
        let outdated = slot
            .credential_access
            .is_some_and(|check| check.checked_at_ms > access.checked_at_ms);
        if outdated || !slot.same_credentials(tested) {
            return;
        }
        slot.credential_access = Some(access);
        let changed_warning =
            withdraw_warn.filter(|warning| *warning != slot.withdraw_permission_warning);
        if let Some(withdraw_warn) = changed_warning {
            slot.withdraw_permission_warning = withdraw_warn;
            let updated = slot.clone();
            drop(accounts);
            self.persist_account(&updated);
        }
    }

    /// 探测交易所公开时间端点以校准时钟偏移、测量网络 RTT，并自动检测交易所服务器所在时区与推荐部署地区。
    pub async fn run_diagnostics(&self, account_id: &str) -> Result<AccountDiagnosticsReport> {
        self.run_diagnostics_with_fleet(account_id, None).await
    }

    /// 结合可选的集群多节点实测最低延迟线索与热连接 HTTPS 探测，消除冷握手虚高偏差并统一账户延迟与时钟校准结果。
    pub async fn run_diagnostics_with_fleet(
        &self,
        account_id: &str,
        fleet_hint: Option<(String, String, u64)>,
    ) -> Result<AccountDiagnosticsReport> {
        let acc = self
            .get(account_id)
            .ok_or_else(|| anyhow::anyhow!("Account '{}' not found", account_id))?;

        let time_url = match acc.exchange {
            ExchangeId::Binance => format!("{}/api/v3/time", acc.effective_spot_rest_url()),
            ExchangeId::Okx => format!("{}/api/v5/public/time", acc.effective_spot_rest_url()),
            ExchangeId::Bybit => format!("{}/v5/market/time", acc.effective_spot_rest_url()),
            ExchangeId::Astralx => format!("{}/openapi/time", acc.effective_spot_rest_url()),
            ExchangeId::Hotcoin => format!("{}/v1/common/timestamp", acc.effective_spot_rest_url()),
            ExchangeId::Hyperliquid => format!("{}/info", acc.effective_spot_rest_url()),
        };

        let (warm_http_rtt_ms, local_mid, resp) =
            self.probe_warm_time_endpoint(acc.exchange, &time_url).await;
        let display_rtt_ms = fleet_hint
            .as_ref()
            .map_or(warm_http_rtt_ms, |(_, _, worker_rtt)| *worker_rtt);

        let (reachable, server_ts_opt, edge_pop, note) = match resp {
            Ok(r) if r.status().is_success() => {
                let pop = extract_edge_pop_from_headers(r.headers());
                let header_date_ms = r
                    .headers()
                    .get(reqwest::header::DATE)
                    .and_then(|v| v.to_str().ok())
                    .and_then(|s| chrono::DateTime::parse_from_rfc2822(s).ok())
                    .map(|dt| dt.timestamp_millis());
                let val: serde_json::Value = r.json().await.unwrap_or_default();
                let srv_ms = parse_exchange_server_time_ms(acc.exchange, &val).or(header_date_ms);
                (
                    true,
                    srv_ms,
                    pop,
                    format!(
                        "Warm Keep-Alive HTTPS reachable ({}ms RTT); server clock & region calibrated",
                        display_rtt_ms
                    ),
                )
            }
            Ok(r) => {
                let pop = extract_edge_pop_from_headers(r.headers());
                (
                    false,
                    None,
                    pop,
                    format!(
                        "HTTP {} returned from {} (WS/Paper operational)",
                        r.status(),
                        time_url
                    ),
                )
            }
            Err(e) => (false, None, None, format!("Connection error: {}", e)),
        };

        let rtt_ms = if reachable {
            display_rtt_ms
        } else {
            warm_http_rtt_ms
        };
        let offset_ms = server_ts_opt.map_or(0, |srv| srv - local_mid);
        let hint_ref = fleet_hint
            .as_ref()
            .map(|(reg, nid, rtt)| (reg.as_str(), nid.as_str(), *rtt));
        let (rec_reg, srv_tz, srv_off, pop_detail, detect_src) = resolve_detected_region(
            acc.exchange,
            hint_ref,
            edge_pop.as_deref(),
            reachable.then_some(rtt_ms),
        );

        if let Some(slot) = self.accounts.write().get_mut(account_id) {
            slot.clock_offset_ms = offset_ms;
            if reachable {
                slot.last_rtt_ms = Some(rtt_ms);
                slot.last_health_status = format!("ONLINE ({}ms, drift {:+}ms)", rtt_ms, offset_ms);
            } else if slot.environment != AccountEnvironment::LocalPaper {
                slot.last_health_status = "WS_ONLY / PAPER".to_string();
            }
            slot.recommended_region = rec_reg.clone();
            slot.server_timezone = srv_tz.clone();
            slot.server_utc_offset = srv_off.clone();
            slot.detected_edge_pop = pop_detail.clone();
            slot.region_detect_source = detect_src.clone();
        }

        Ok(AccountDiagnosticsReport {
            account_id: acc.account_id.clone(),
            exchange: acc.exchange,
            reachable,
            rtt_ms,
            server_clock_offset_ms: offset_ms,
            clock_sync_healthy: offset_ms.abs() < 1000,
            credentials_configured: acc.has_api_credentials(),
            margin_mode: acc.margin_mode,
            recommended_region: rec_reg,
            server_timezone: srv_tz,
            server_utc_offset: srv_off,
            detected_edge_pop: pop_detail,
            region_detect_source: detect_src,
            diagnostic_notes: note,
        })
    }
}

/// 从各交易所时间接口 JSON 响应中提取毫秒级服务器时间戳。
fn parse_exchange_server_time_ms(exchange: ExchangeId, val: &serde_json::Value) -> Option<i64> {
    match exchange {
        ExchangeId::Binance => val["serverTime"].as_i64(),
        ExchangeId::Okx => val["data"][0]["ts"]
            .as_str()
            .and_then(|s| s.parse::<i64>().ok()),
        ExchangeId::Bybit => val["time"].as_i64().or_else(|| {
            val["result"]["timeSecond"]
                .as_str()
                .and_then(|s| s.parse::<i64>().ok())
                .map(|sec| sec * 1000)
        }),
        ExchangeId::Astralx => val["serverTime"]
            .as_i64()
            .or_else(|| val["data"]["serverTime"].as_i64()),
        ExchangeId::Hotcoin => val["data"]
            .as_i64()
            .or_else(|| val["data"].as_str().and_then(|s| s.parse::<i64>().ok()))
            .or_else(|| val["time"].as_i64()),
        ExchangeId::Hyperliquid => val["time"].as_i64(),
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

#[cfg(test)]
mod credential_access_tests {
    use super::*;

    /// 同一交易所各账户的验证结果独立，公开测速与乱序请求均不能覆盖最近的验证结果。
    #[test]
    fn access_is_per_account_and_independent_of_network_health() {
        let registry = AccountRegistry::default();
        let mut first = AccountRegistry::default_hotcoin_account();
        first.last_health_status = "ONLINE (4ms, drift +1ms)".into();
        let mut second = first.clone();
        second.account_id = "second".into();
        for account in [&first, &second] {
            registry
                .accounts
                .write()
                .insert(account.account_id.clone(), account.clone());
        }
        let failed = CredentialAccess {
            authenticated: false,
            checked_at_ms: 200,
        };
        let passed = CredentialAccess {
            authenticated: true,
            checked_at_ms: 100,
        };
        registry.update_credential_verify_status(&first, failed, None);
        registry.update_credential_verify_status(&first, passed, Some(true));
        registry.update_credential_verify_status(&second, passed, None);

        let current = registry.get(&first.account_id).unwrap();
        assert_eq!(current.last_health_status, first.last_health_status);
        assert!(!current.credential_access.unwrap().authenticated);
        assert!(
            registry
                .get(&second.account_id)
                .unwrap()
                .credential_access
                .unwrap()
                .authenticated
        );
        let payload = serde_json::to_value(current).unwrap();
        assert_eq!(payload["credential_access"]["checked_at_ms"], 200);
        assert_eq!(payload["credential_access"].as_object().unwrap().len(), 2);
    }

    /// 检测过程中更换私钥或切换环境，旧请求不得把新配置标成已通过。
    #[test]
    fn rejects_results_from_previous_credentials_or_environment() {
        let registry = AccountRegistry::default();
        let tested = AccountRegistry::default_hotcoin_account();
        let mut rotated = tested.clone();
        rotated.encrypted_api_secret = "replaced".into();
        let mut switched = tested.clone();
        switched.environment = AccountEnvironment::ExchangeTestnet;
        let passed = CredentialAccess {
            authenticated: true,
            checked_at_ms: 100,
        };
        for updated in [rotated, switched] {
            registry
                .accounts
                .write()
                .insert(updated.account_id.clone(), updated);
            registry.update_credential_verify_status(&tested, passed, Some(true));
            let current = registry.get(&tested.account_id).unwrap();
            assert!(current.credential_access.is_none());
            assert!(!current.withdraw_permission_warning);
        }
    }

    /// 通过无法解密的测试占位符验证自动检测的范围和失败状态，全程不访问交易所。
    #[tokio::test]
    async fn automatic_checks_skip_paper_and_disabled_accounts() {
        let registry = AccountRegistry::default();
        let mut account = AccountRegistry::default_hotcoin_account();
        let id = account.account_id.clone();
        account.encrypted_api_key = "invalid-ciphertext".into();
        account.encrypted_api_secret = "invalid-ciphertext".into();
        for (environment, enabled) in [
            (AccountEnvironment::LocalPaper, true),
            (AccountEnvironment::Mainnet, false),
        ] {
            account.environment = environment;
            account.enabled = enabled;
            registry
                .accounts
                .write()
                .insert(id.clone(), account.clone());
            registry.refresh_credential_access(&id).await;
            assert!(registry.get(&id).unwrap().credential_access.is_none());
        }
        account.enabled = true;
        registry.accounts.write().insert(id.clone(), account);
        registry.refresh_credential_access(&id).await;
        let result = registry.get(&id).unwrap().credential_access.unwrap();
        assert!(!result.authenticated);
        assert!(result.checked_at_ms > 0);
    }
}
