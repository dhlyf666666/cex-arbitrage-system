use std::collections::{BTreeMap, HashMap};
use std::env;
use std::str::FromStr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use async_trait::async_trait;
use base64::engine::general_purpose::STANDARD as BASE64_STD;
use base64::Engine;
use chrono::{SecondsFormat, Utc};
use hmac::{Hmac, Mac};
use parking_lot::RwLock;
use reqwest::Client;
use rust_decimal::Decimal;
use rust_decimal_macros::dec;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::Sha256;

use crate::execution::hyperliquid_signer::{
    format_hl_wire_decimal, normalize_eth_address, HyperliquidEip712Signer, HyperliquidOrderWire,
};
use crate::execution::portfolio::AccountPortfolio;
use crate::execution::ExchangeExecutor;
use crate::market::store::MarketStore;
use crate::persistence::ConfigManager;
use crate::types::{
    split_symbol, to_exchange_symbol, ExchangeId, InstrumentType, LegExecutionResult, OrderRequest,
    OrderType, Side,
};

type HmacSha256 = Hmac<Sha256>;

/// Computes Binance HMAC-SHA256 hex signature over a query string.
pub fn sign_binance_query(secret: &str, query: &str) -> String {
    let mut mac =
        HmacSha256::new_from_slice(secret.as_bytes()).expect("HMAC accepts arbitrary key size");
    mac.update(query.as_bytes());
    hex::encode(mac.finalize().into_bytes())
}

/// Computes OKX V5 Base64 HMAC-SHA256 signature over `timestamp + method + request_path + body`.
pub fn sign_okx_request(
    secret: &str,
    iso_timestamp: &str,
    method: &str,
    request_path: &str,
    body: &str,
) -> String {
    let prehash = format!(
        "{}{}{}{}",
        iso_timestamp,
        method.to_uppercase(),
        request_path,
        body
    );
    let mut mac =
        HmacSha256::new_from_slice(secret.as_bytes()).expect("HMAC accepts arbitrary key size");
    mac.update(prehash.as_bytes());
    BASE64_STD.encode(mac.finalize().into_bytes())
}

/// Computes Bybit V5 Hex HMAC-SHA256 signature over `timestamp + api_key + recv_window + payload`.
pub fn sign_bybit_v5_request(
    secret: &str,
    timestamp_ms: i64,
    api_key: &str,
    recv_window: u64,
    payload: &str,
) -> String {
    let prehash = format!("{}{}{}{}", timestamp_ms, api_key, recv_window, payload);
    let mut mac =
        HmacSha256::new_from_slice(secret.as_bytes()).expect("HMAC accepts arbitrary key size");
    mac.update(prehash.as_bytes());
    hex::encode(mac.finalize().into_bytes())
}

/// Computes AstralX OpenAPI V10 lowercase-hex HMAC-SHA256 signature over ASCII-lexicographically
/// sorted non-empty query parameters (including `timestamp`, excluding `signature`).
/// Returns `(sorted_query_string, lowercase_hex_signature)`.
pub fn sign_astralx_query(params: &BTreeMap<String, String>, secret: &str) -> (String, String) {
    let query = params
        .iter()
        .filter(|(k, v)| k.as_str() != "signature" && !v.trim().is_empty())
        .map(|(k, v)| format!("{}={}", k, v.trim()))
        .collect::<Vec<_>>()
        .join("&");
    let mut mac =
        HmacSha256::new_from_slice(secret.as_bytes()).expect("HMAC accepts arbitrary key size");
    mac.update(query.as_bytes());
    let sig = hex::encode(mac.finalize().into_bytes());
    (query, sig)
}

/// Computes AstralX OpenAPI V10 Private User WebSocket handshake signature over
/// `"{timestamp}\n{nonce}\n{api_key}\n{path}"` (lowercase hex HMAC-SHA256).
pub fn sign_astralx_user_ws_handshake(
    secret: &str,
    timestamp_ms: i64,
    nonce: &str,
    api_key: &str,
    path: &str,
) -> String {
    let payload = format!("{}\n{}\n{}\n{}", timestamp_ms, nonce, api_key, path);
    let mut mac =
        HmacSha256::new_from_slice(secret.as_bytes()).expect("HMAC accepts arbitrary key size");
    mac.update(payload.as_bytes());
    hex::encode(mac.finalize().into_bytes())
}

fn astralx_perp_contract_multiplier(symbol: &str) -> Decimal {
    match split_symbol(symbol).map(|(b, _)| b).unwrap_or(symbol) {
        "BTC" => dec!(0.001),
        "ETH" | "BNB" => dec!(0.01),
        "SOL" => dec!(1),
        "ARB" => dec!(10),
        "XRP" => dec!(100),
        "DOGE" => dec!(1000),
        _ => dec!(1),
    }
}

/// 按 Hotcoin SignatureVersion 2 规范执行 RFC 3986 UTF-8 URL 编码（保留 `- _ . ~`，十六进制字母强制大写如 `%3A`）。
pub fn hotcoin_percent_encode(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 8);
    for &b in input.as_bytes() {
        let unreserved = b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~');
        if unreserved {
            out.push(b as char);
        } else {
            use std::fmt::Write;
            let _ = write!(&mut out, "%{:02X}", b);
        }
    }
    out
}

/// 计算 Hotcoin 官方 SignatureVersion 2 (`HmacSHA256` + `Base64`) 签名：
/// 待签串格式为 `"{METHOD}\n{host_lower}\n{path}\n{sorted_ascii_urlencoded_query}"`，返回 `(canonical_query, base64_signature)`。
pub fn sign_hotcoin_v2(
    method: &str,
    host: &str,
    path: &str,
    params: &BTreeMap<String, String>,
    secret: &str,
) -> (String, String) {
    let canonical_query = params
        .iter()
        .filter(|(k, _)| k.as_str() != "Signature")
        .map(|(k, v)| {
            format!(
                "{}={}",
                hotcoin_percent_encode(k),
                hotcoin_percent_encode(v)
            )
        })
        .collect::<Vec<_>>()
        .join("&");
    let pre_sign = format!(
        "{}\n{}\n{}\n{}",
        method.trim().to_uppercase(),
        host.trim().to_lowercase(),
        path.trim(),
        canonical_query
    );
    let mut mac =
        HmacSha256::new_from_slice(secret.as_bytes()).expect("HMAC accepts arbitrary key size");
    mac.update(pre_sign.as_bytes());
    let sig_b64 = BASE64_STD.encode(mac.finalize().into_bytes());
    (canonical_query, sig_b64)
}

fn extract_host_from_base_url(base_url: &str, fallback_host: &str) -> String {
    url::Url::parse(base_url)
        .ok()
        .and_then(|u| match (u.host_str(), u.port()) {
            (Some(h), Some(p)) => Some(format!("{}:{}", h.to_lowercase(), p)),
            (Some(h), None) => Some(h.to_lowercase()),
            _ => None,
        })
        .unwrap_or_else(|| fallback_host.to_string())
}

fn mask_secret(opt: &Option<String>) -> String {
    let Some(s) = opt else {
        return String::new();
    };
    let chars: Vec<char> = s.chars().collect();
    if chars.len() <= 6 {
        "******".to_string()
    } else {
        let prefix: String = chars[..3].iter().collect();
        let suffix: String = chars[chars.len() - 3..].iter().collect();
        format!("{}****{}", prefix, suffix)
    }
}

#[derive(Clone, Default)]
pub struct ExchangeCredentials {
    pub binance_key: Option<String>,
    pub binance_secret: Option<String>,
    pub okx_key: Option<String>,
    pub okx_secret: Option<String>,
    pub okx_passphrase: Option<String>,
    pub bybit_key: Option<String>,
    pub bybit_secret: Option<String>,
    pub astralx_key: Option<String>,
    pub astralx_secret: Option<String>,
    pub hotcoin_key: Option<String>,
    pub hotcoin_secret: Option<String>,
    pub hyperliquid_key: Option<String>,
    pub hyperliquid_secret: Option<String>,
}

impl ExchangeCredentials {
    pub fn from_env() -> Self {
        let non_empty = |k: &str| {
            env::var(k)
                .ok()
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
        };
        Self {
            binance_key: non_empty("BINANCE_API_KEY"),
            binance_secret: non_empty("BINANCE_API_SECRET"),
            okx_key: non_empty("OKX_API_KEY"),
            okx_secret: non_empty("OKX_API_SECRET"),
            okx_passphrase: non_empty("OKX_PASSPHRASE"),
            bybit_key: non_empty("BYBIT_API_KEY"),
            bybit_secret: non_empty("BYBIT_API_SECRET"),
            astralx_key: non_empty("ASTRALX_API_KEY"),
            astralx_secret: non_empty("ASTRALX_API_SECRET"),
            hotcoin_key: non_empty("HOTCOIN_API_KEY"),
            hotcoin_secret: non_empty("HOTCOIN_API_SECRET"),
            hyperliquid_key: non_empty("HYPERLIQUID_WALLET_ADDRESS"),
            hyperliquid_secret: non_empty("HYPERLIQUID_PRIVATE_KEY"),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CredentialsStatusSnapshot {
    pub binance_configured: bool,
    pub binance_key_masked: String,
    pub okx_configured: bool,
    pub okx_key_masked: String,
    pub bybit_configured: bool,
    pub bybit_key_masked: String,
    #[serde(default)]
    pub astralx_configured: bool,
    #[serde(default)]
    pub astralx_key_masked: String,
    #[serde(default)]
    pub hotcoin_configured: bool,
    #[serde(default)]
    pub hotcoin_key_masked: String,
    #[serde(default)]
    pub hyperliquid_configured: bool,
    #[serde(default)]
    pub hyperliquid_key_masked: String,
    pub any_live_ready: bool,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct UpdateCredentialsPayload {
    pub binance_key: Option<String>,
    pub binance_secret: Option<String>,
    pub okx_key: Option<String>,
    pub okx_secret: Option<String>,
    pub okx_passphrase: Option<String>,
    pub bybit_key: Option<String>,
    pub bybit_secret: Option<String>,
    #[serde(default)]
    pub astralx_key: Option<String>,
    #[serde(default)]
    pub astralx_secret: Option<String>,
    #[serde(default)]
    pub hotcoin_key: Option<String>,
    #[serde(default)]
    pub hotcoin_secret: Option<String>,
    #[serde(default)]
    pub hyperliquid_key: Option<String>,
    #[serde(default)]
    pub hyperliquid_secret: Option<String>,
    #[serde(default)]
    pub clear_exchange: Option<ExchangeId>,
}

#[derive(Clone)]
pub struct CredentialVault {
    inner: Arc<RwLock<ExchangeCredentials>>,
}

impl Default for CredentialVault {
    fn default() -> Self {
        Self::from_env()
    }
}

impl CredentialVault {
    pub fn from_env() -> Self {
        Self {
            inner: Arc::new(RwLock::new(ExchangeCredentials::from_env())),
        }
    }

    /// 基于已合并的各交易所解密凭证构造运行时凭证保险库实例。
    pub fn from_credentials(creds: ExchangeCredentials) -> Self {
        Self {
            inner: Arc::new(RwLock::new(creds)),
        }
    }

    pub fn get(&self) -> ExchangeCredentials {
        self.inner.read().clone()
    }

    pub fn masked_status(&self) -> CredentialsStatusSnapshot {
        let g = self.inner.read();
        let bin_ok = g.binance_key.is_some() && g.binance_secret.is_some();
        let okx_ok = g.okx_key.is_some() && g.okx_secret.is_some() && g.okx_passphrase.is_some();
        let byb_ok = g.bybit_key.is_some() && g.bybit_secret.is_some();
        let ast_ok = g.astralx_key.is_some();
        let hot_ok = g.hotcoin_key.is_some() && g.hotcoin_secret.is_some();
        let hl_ok = g.hyperliquid_secret.is_some();
        CredentialsStatusSnapshot {
            binance_configured: bin_ok,
            binance_key_masked: mask_secret(&g.binance_key),
            okx_configured: okx_ok,
            okx_key_masked: mask_secret(&g.okx_key),
            bybit_configured: byb_ok,
            bybit_key_masked: mask_secret(&g.bybit_key),
            astralx_configured: ast_ok,
            astralx_key_masked: mask_secret(&g.astralx_key),
            hotcoin_configured: hot_ok,
            hotcoin_key_masked: mask_secret(&g.hotcoin_key),
            hyperliquid_configured: hl_ok,
            hyperliquid_key_masked: mask_secret(&g.hyperliquid_key),
            any_live_ready: bin_ok || okx_ok || byb_ok || ast_ok || hot_ok || hl_ok,
        }
    }

    pub fn update(&self, payload: UpdateCredentialsPayload) {
        let mut g = self.inner.write();
        if let Some(ex) = payload.clear_exchange {
            match ex {
                ExchangeId::Binance => {
                    g.binance_key = None;
                    g.binance_secret = None;
                }
                ExchangeId::Okx => {
                    g.okx_key = None;
                    g.okx_secret = None;
                    g.okx_passphrase = None;
                }
                ExchangeId::Bybit => {
                    g.bybit_key = None;
                    g.bybit_secret = None;
                }
                ExchangeId::Astralx => {
                    g.astralx_key = None;
                    g.astralx_secret = None;
                }
                ExchangeId::Hotcoin => {
                    g.hotcoin_key = None;
                    g.hotcoin_secret = None;
                }
                ExchangeId::Hyperliquid => {
                    g.hyperliquid_key = None;
                    g.hyperliquid_secret = None;
                }
            }
        }
        let clean =
            |opt: Option<String>| opt.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
        if let Some(v) = clean(payload.binance_key) {
            g.binance_key = Some(v);
        }
        if let Some(v) = clean(payload.binance_secret) {
            g.binance_secret = Some(v);
        }
        if let Some(v) = clean(payload.okx_key) {
            g.okx_key = Some(v);
        }
        if let Some(v) = clean(payload.okx_secret) {
            g.okx_secret = Some(v);
        }
        if let Some(v) = clean(payload.okx_passphrase) {
            g.okx_passphrase = Some(v);
        }
        if let Some(v) = clean(payload.bybit_key) {
            g.bybit_key = Some(v);
        }
        if let Some(v) = clean(payload.bybit_secret) {
            g.bybit_secret = Some(v);
        }
        if let Some(v) = clean(payload.astralx_key) {
            g.astralx_key = Some(v);
        }
        if let Some(v) = clean(payload.astralx_secret) {
            g.astralx_secret = Some(v);
        }
        if let Some(v) = clean(payload.hotcoin_key) {
            g.hotcoin_key = Some(v);
        }
        if let Some(v) = clean(payload.hotcoin_secret) {
            g.hotcoin_secret = Some(v);
        }
        if let Some(v) = clean(payload.hyperliquid_key) {
            g.hyperliquid_key = Some(v);
        }
        if let Some(v) = clean(payload.hyperliquid_secret) {
            g.hyperliquid_secret = Some(v);
        }
    }
}

#[derive(Clone)]
pub struct LiveRestExecutor {
    client: Client,
    config_mgr: ConfigManager,
    vault: CredentialVault,
    store: MarketStore,
    portfolio: AccountPortfolio,
}

impl LiveRestExecutor {
    pub fn new(
        config_mgr: ConfigManager,
        vault: CredentialVault,
        store: MarketStore,
        portfolio: AccountPortfolio,
    ) -> Self {
        let client = Client::builder()
            .timeout(Duration::from_millis(3_500))
            .pool_idle_timeout(Duration::from_secs(60))
            .build()
            .expect("failed to build reqwest client");
        Self {
            client,
            config_mgr,
            vault,
            store,
            portfolio,
        }
    }

    async fn place_binance(&self, req: &OrderRequest) -> Result<(String, Decimal, Decimal)> {
        let creds = self.vault.get();
        let api_key = creds
            .binance_key
            .as_deref()
            .context("missing BINANCE_API_KEY")?;
        let secret = creds
            .binance_secret
            .as_deref()
            .context("missing BINANCE_API_SECRET")?;

        let sys_cfg = self.config_mgr.get();
        let cfg = &sys_cfg.exchanges.binance;
        let (base_url, path) = match req.instrument {
            InstrumentType::Spot => (&cfg.spot_rest_url, "/api/v3/order"),
            InstrumentType::Perp => (&cfg.perp_rest_url, "/fapi/v1/order"),
        };

        let symbol = to_exchange_symbol(ExchangeId::Binance, &req.symbol, req.instrument);
        let ts = Utc::now().timestamp_millis();
        let reduce_clause = if req.instrument == InstrumentType::Perp && req.is_rollback {
            "&reduceOnly=true"
        } else {
            ""
        };
        let query = format!(
            "symbol={}&side={}&type=MARKET&quantity={}{}&newClientOrderId={}&newOrderRespType=RESULT&recvWindow=5000&timestamp={}",
            symbol,
            req.side.as_upper(),
            req.quantity.normalize(),
            reduce_clause,
            req.client_order_id,
            ts
        );
        let sig = sign_binance_query(secret, &query);
        let url = format!("{}{}?{}&signature={}", base_url, path, query, sig);

        let resp: Value = self
            .client
            .post(&url)
            .header("X-MBX-APIKEY", api_key)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;

        let order_id = resp["orderId"]
            .as_i64()
            .map(|id| id.to_string())
            .unwrap_or_else(|| "binance-live".to_string());
        let executed_qty = resp
            .get("executedQty")
            .and_then(Value::as_str)
            .and_then(|s| Decimal::from_str(s).ok())
            .unwrap_or(req.quantity);
        if req.order_type != OrderType::PostOnly && executed_qty <= Decimal::ZERO {
            anyhow::bail!("Binance Taker order returned zero fill: {}", resp);
        }
        let quote_qty = resp["cummulativeQuoteQty"]
            .as_str()
            .or_else(|| resp["cumQuote"].as_str())
            .and_then(|s| Decimal::from_str(s).ok())
            .unwrap_or(Decimal::ZERO);
        let avg_price = if executed_qty > Decimal::ZERO && quote_qty > Decimal::ZERO {
            quote_qty / executed_qty
        } else {
            resp["avgPrice"]
                .as_str()
                .and_then(|s| Decimal::from_str(s).ok())
                .filter(|p| *p > Decimal::ZERO)
                .unwrap_or_else(|| req.limit_price.unwrap_or(Decimal::ZERO))
        };

        Ok((order_id, executed_qty, avg_price))
    }

    async fn place_okx(&self, req: &OrderRequest) -> Result<(String, Decimal, Decimal)> {
        let creds = self.vault.get();
        let api_key = creds.okx_key.as_deref().context("missing OKX_API_KEY")?;
        let secret = creds
            .okx_secret
            .as_deref()
            .context("missing OKX_API_SECRET")?;
        let passphrase = creds
            .okx_passphrase
            .as_deref()
            .context("missing OKX_PASSPHRASE")?;

        let sys_cfg = self.config_mgr.get();
        let inst_id = to_exchange_symbol(ExchangeId::Okx, &req.symbol, req.instrument);
        let td_mode = match req.instrument {
            InstrumentType::Spot => "cash",
            InstrumentType::Perp => "cross",
        };
        let side = match req.side {
            Side::Buy => "buy",
            Side::Sell => "sell",
        };

        let mut body_json = json!({
            "instId": inst_id,
            "tdMode": td_mode,
            "clOrdId": req.client_order_id.replace('-', ""),
            "side": side,
            "ordType": "market",
            "sz": req.quantity.normalize().to_string(),
            "tgtCcy": "base_ccy"
        });
        if req.instrument == InstrumentType::Perp && req.is_rollback {
            body_json["reduceOnly"] = json!(true);
        }
        let body_str = body_json.to_string();
        let path = "/api/v5/trade/order";
        let iso_ts = Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true);
        let sig = sign_okx_request(secret, &iso_ts, "POST", path, &body_str);
        let url = format!("{}{}", sys_cfg.exchanges.okx.spot_rest_url, path);

        let resp: Value = self
            .client
            .post(&url)
            .header("Content-Type", "application/json")
            .header("OK-ACCESS-KEY", api_key)
            .header("OK-ACCESS-SIGN", sig)
            .header("OK-ACCESS-TIMESTAMP", &iso_ts)
            .header("OK-ACCESS-PASSPHRASE", passphrase)
            .body(body_str)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;

        if resp["code"].as_str() != Some("0") {
            anyhow::bail!("OKX order rejected: {}", resp);
        }
        let ord_id = resp["data"][0]["ordId"]
            .as_str()
            .unwrap_or("okx-live")
            .to_string();
        let fallback_px = req.limit_price.unwrap_or(Decimal::ZERO);
        Ok((ord_id, req.quantity, fallback_px))
    }

    async fn place_bybit(&self, req: &OrderRequest) -> Result<(String, Decimal, Decimal)> {
        let creds = self.vault.get();
        let api_key = creds
            .bybit_key
            .as_deref()
            .context("missing BYBIT_API_KEY")?;
        let secret = creds
            .bybit_secret
            .as_deref()
            .context("missing BYBIT_API_SECRET")?;

        let sys_cfg = self.config_mgr.get();
        let category = match req.instrument {
            InstrumentType::Spot => "spot",
            InstrumentType::Perp => "linear",
        };
        let side = match req.side {
            Side::Buy => "Buy",
            Side::Sell => "Sell",
        };
        let symbol = to_exchange_symbol(ExchangeId::Bybit, &req.symbol, req.instrument);

        let mut payload = json!({
            "category": category,
            "symbol": symbol,
            "side": side,
            "orderType": "Market",
            "qty": req.quantity.normalize().to_string(),
            "orderLinkId": req.client_order_id,
        });
        if req.instrument == InstrumentType::Spot {
            payload["marketUnit"] = json!("baseCoin");
        } else if req.is_rollback {
            payload["reduceOnly"] = json!(true);
        }

        let body_str = payload.to_string();
        let ts = Utc::now().timestamp_millis();
        let recv_window = 5000u64;
        let sig = sign_bybit_v5_request(secret, ts, api_key, recv_window, &body_str);
        let url = format!("{}/v5/order/create", sys_cfg.exchanges.bybit.spot_rest_url);

        let resp: Value = self
            .client
            .post(&url)
            .header("Content-Type", "application/json")
            .header("X-BAPI-API-KEY", api_key)
            .header("X-BAPI-SIGN", sig)
            .header("X-BAPI-TIMESTAMP", ts.to_string())
            .header("X-BAPI-RECV-WINDOW", recv_window.to_string())
            .body(body_str)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;

        if resp["retCode"].as_i64() != Some(0) {
            anyhow::bail!("Bybit order rejected: {}", resp);
        }
        let ord_id = resp["result"]["orderId"]
            .as_str()
            .unwrap_or("bybit-live")
            .to_string();
        let fallback_px = req.limit_price.unwrap_or(Decimal::ZERO);
        Ok((ord_id, req.quantity, fallback_px))
    }

    async fn place_astralx(&self, req: &OrderRequest) -> Result<(String, Decimal, Decimal)> {
        let creds = self.vault.get();
        let api_key = creds
            .astralx_key
            .as_deref()
            .context("missing ASTRALX_API_KEY")?;
        let secret = creds
            .astralx_secret
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(api_key);

        let sys_cfg = self.config_mgr.get();
        let cfg = &sys_cfg.exchanges.astralx;
        let symbol = to_exchange_symbol(ExchangeId::Astralx, &req.symbol, req.instrument);
        let ts = Utc::now().timestamp_millis();
        let clean_cid = req.client_order_id.replace('-', "");

        match req.instrument {
            InstrumentType::Spot => {
                let mut params = BTreeMap::new();
                params.insert("symbol".to_string(), symbol);
                params.insert("side".to_string(), req.side.as_upper().to_string());
                params.insert("quantity".to_string(), req.quantity.normalize().to_string());
                params.insert("newClientOrderId".to_string(), clean_cid);
                params.insert("recvWindow".to_string(), "5000".to_string());
                params.insert("timestamp".to_string(), ts.to_string());

                if let Some(px) = req.limit_price.filter(|p| *p > Decimal::ZERO) {
                    params.insert("type".to_string(), "LIMIT".to_string());
                    params.insert("price".to_string(), px.normalize().to_string());
                    params.insert("timeInForce".to_string(), "IOC".to_string());
                } else {
                    params.insert("type".to_string(), "MARKET".to_string());
                }

                let (query, sig) = sign_astralx_query(&params, secret);
                let url = format!(
                    "{}/openapi/spot/order/create?{}&signature={}",
                    cfg.spot_rest_url.trim_end_matches('/'),
                    query,
                    sig
                );

                let resp: Value = self
                    .client
                    .post(&url)
                    .header("APIKEY-HEADER", api_key)
                    .header("Content-Type", "application/x-www-form-urlencoded")
                    .send()
                    .await?
                    .error_for_status()?
                    .json()
                    .await?;

                if let Some(code_val) = resp.get("code") {
                    let ok = code_val.as_i64() == Some(0) || code_val.as_str() == Some("0");
                    if !ok {
                        anyhow::bail!("AstralX Spot order rejected: {}", resp);
                    }
                }
                let payload = resp.get("data").filter(|d| d.is_object()).unwrap_or(&resp);
                let ord_id = payload
                    .get("orderId")
                    .and_then(|v| {
                        v.as_str()
                            .map(String::from)
                            .or_else(|| v.as_i64().map(|n| n.to_string()))
                    })
                    .ok_or_else(|| {
                        anyhow::anyhow!("AstralX Spot order missing orderId: {}", resp)
                    })?;

                let exec_qty = payload
                    .get("executedQty")
                    .and_then(Value::as_str)
                    .and_then(|s| Decimal::from_str(s).ok())
                    .filter(|q| *q > Decimal::ZERO)
                    .unwrap_or(req.quantity);
                let avg_px = payload
                    .get("avgPrice")
                    .or_else(|| payload.get("price"))
                    .and_then(Value::as_str)
                    .and_then(|s| Decimal::from_str(s).ok())
                    .filter(|p| *p > Decimal::ZERO)
                    .or(req.limit_price)
                    .unwrap_or(Decimal::ZERO);

                Ok((ord_id, exec_qty, avg_px))
            }
            InstrumentType::Perp => {
                let mult = astralx_perp_contract_multiplier(&req.symbol);
                let contracts = (req.quantity / mult).floor().max(dec!(1));
                let side = match (req.side, req.is_rollback) {
                    (Side::Buy, false) => "BUY_OPEN",
                    (Side::Sell, false) => "SELL_OPEN",
                    (Side::Buy, true) => "BUY_CLOSE",
                    (Side::Sell, true) => "SELL_CLOSE",
                };

                let mut params = BTreeMap::new();
                params.insert("symbol".to_string(), symbol);
                params.insert("side".to_string(), side.to_string());
                params.insert("orderType".to_string(), "LIMIT".to_string());
                params.insert("quantity".to_string(), contracts.normalize().to_string());
                params.insert("leverage".to_string(), "1".to_string());
                params.insert("timeInForce".to_string(), "IOC".to_string());
                params.insert("clientOrderId".to_string(), clean_cid);
                params.insert("isCross".to_string(), "true".to_string());
                params.insert("recvWindow".to_string(), "5000".to_string());
                params.insert("timestamp".to_string(), ts.to_string());

                if let Some(px) = req.limit_price.filter(|p| *p > Decimal::ZERO) {
                    params.insert("priceType".to_string(), "INPUT".to_string());
                    params.insert("price".to_string(), px.normalize().to_string());
                } else {
                    params.insert("priceType".to_string(), "MARKET".to_string());
                    params.insert("price".to_string(), "0".to_string());
                }

                let (query, sig) = sign_astralx_query(&params, secret);
                let url = format!(
                    "{}/openapi/contract/order?{}&signature={}",
                    cfg.perp_rest_url.trim_end_matches('/'),
                    query,
                    sig
                );

                let resp: Value = self
                    .client
                    .post(&url)
                    .header("APIKEY-HEADER", api_key)
                    .header("Content-Type", "application/x-www-form-urlencoded")
                    .send()
                    .await?
                    .error_for_status()?
                    .json()
                    .await?;

                let code_ok = resp
                    .get("code")
                    .map(|c| c.as_i64() == Some(0) || c.as_str() == Some("0"))
                    .unwrap_or(false);
                if !code_ok {
                    anyhow::bail!("AstralX Perp order rejected: {}", resp);
                }

                let data = &resp["data"];
                let ord_id = data
                    .get("orderId")
                    .and_then(|v| {
                        v.as_str()
                            .map(String::from)
                            .or_else(|| v.as_i64().map(|n| n.to_string()))
                    })
                    .unwrap_or_else(|| "astralx-perp-live".to_string());
                let exec_contracts = data
                    .get("executeQty")
                    .or_else(|| data.get("origQty"))
                    .and_then(Value::as_str)
                    .and_then(|s| Decimal::from_str(s).ok())
                    .filter(|q| *q > Decimal::ZERO)
                    .unwrap_or(contracts);
                let filled_base_qty = (exec_contracts * mult).normalize();
                let avg_px = data
                    .get("avgPrice")
                    .or_else(|| data.get("price"))
                    .and_then(Value::as_str)
                    .and_then(|s| Decimal::from_str(s).ok())
                    .filter(|p| *p > Decimal::ZERO)
                    .or(req.limit_price)
                    .unwrap_or(Decimal::ZERO);

                Ok((ord_id, filled_base_qty, avg_px))
            }
        }
    }

    /// 按 Hotcoin 官方 REST V1 现货与永续合约规范执行签名下单。
    async fn place_hotcoin(&self, req: &OrderRequest) -> Result<(String, Decimal, Decimal)> {
        let creds = self.vault.get();
        let api_key = creds
            .hotcoin_key
            .as_deref()
            .context("missing HOTCOIN_API_KEY")?;
        let secret = creds
            .hotcoin_secret
            .as_deref()
            .context("missing HOTCOIN_API_SECRET")?;
        let sys_cfg = self.config_mgr.get();
        let cfg = &sys_cfg.exchanges.hotcoin;
        let ts_iso = Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true);

        match req.instrument {
            InstrumentType::Spot => {
                self.place_hotcoin_spot(req, cfg.spot_rest_url.as_str(), api_key, secret, &ts_iso)
                    .await
            }
            InstrumentType::Perp => {
                self.place_hotcoin_perp(req, cfg.perp_rest_url.as_str(), api_key, secret, &ts_iso)
                    .await
            }
        }
    }

    async fn place_hotcoin_spot(
        &self,
        req: &OrderRequest,
        base_url: &str,
        api_key: &str,
        secret: &str,
        ts_iso: &str,
    ) -> Result<(String, Decimal, Decimal)> {
        let symbol = to_exchange_symbol(ExchangeId::Hotcoin, &req.symbol, InstrumentType::Spot);
        let fallback_px = req.limit_price.filter(|p| *p > Decimal::ZERO).or_else(|| {
            self.store
                .get_book(ExchangeId::Hotcoin, &req.symbol, InstrumentType::Spot)
                .and_then(|b| match req.side {
                    Side::Buy => b.best_ask().map(|l| l.price),
                    Side::Sell => b.best_bid().map(|l| l.price),
                })
        });
        let trade_px = fallback_px.unwrap_or(Decimal::ZERO);

        let mut params = BTreeMap::new();
        params.insert("AccessKeyId".to_string(), api_key.to_string());
        params.insert("SignatureMethod".to_string(), "HmacSHA256".to_string());
        params.insert("SignatureVersion".to_string(), "2".to_string());
        params.insert("Timestamp".to_string(), ts_iso.to_string());
        params.insert("symbol".to_string(), symbol);
        params.insert(
            "type".to_string(),
            match req.side {
                Side::Buy => "buy".to_string(),
                Side::Sell => "sell".to_string(),
            },
        );
        params.insert(
            "tradeAmount".to_string(),
            req.quantity.normalize().to_string(),
        );
        params.insert("tradePrice".to_string(), trade_px.normalize().to_string());
        params.insert(
            "clientOrderId".to_string(),
            req.client_order_id.replace('-', ""),
        );

        let path = "/v1/order/place";
        let host = extract_host_from_base_url(base_url, "api.hotcoinfin.com");
        let (canonical_query, sig_b64) = sign_hotcoin_v2("POST", &host, path, &params, secret);
        let url = format!(
            "{}{}?{}&Signature={}",
            base_url.trim_end_matches('/'),
            path,
            canonical_query,
            hotcoin_percent_encode(&sig_b64)
        );

        let resp: Value = self
            .client
            .post(&url)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;

        let code_ok = resp
            .get("code")
            .is_some_and(|c| c.as_i64() == Some(200) || c.as_str() == Some("200"));
        if !code_ok {
            anyhow::bail!("Hotcoin Spot order rejected: {}", resp);
        }
        let ord_id = resp
            .get("data")
            .and_then(|d| {
                d.get("ID")
                    .or_else(|| d.get("orderId"))
                    .unwrap_or(d)
                    .as_str()
                    .map(String::from)
                    .or_else(|| {
                        d.get("ID")
                            .or_else(|| d.get("orderId"))
                            .unwrap_or(d)
                            .as_i64()
                            .map(|n| n.to_string())
                    })
            })
            .unwrap_or_else(|| "hotcoin-spot-live".to_string());

        Ok((ord_id, req.quantity, trade_px))
    }

    async fn place_hotcoin_perp(
        &self,
        req: &OrderRequest,
        base_url: &str,
        api_key: &str,
        secret: &str,
        ts_iso: &str,
    ) -> Result<(String, Decimal, Decimal)> {
        let contract_code =
            to_exchange_symbol(ExchangeId::Hotcoin, &req.symbol, InstrumentType::Perp);
        let mult = astralx_perp_contract_multiplier(&req.symbol);
        let contracts = (req.quantity / mult).floor().max(dec!(1));
        let side = match (req.side, req.is_rollback) {
            (Side::Buy, false) => "open_long",
            (Side::Sell, false) => "open_short",
            (Side::Buy, true) => "close_short",
            (Side::Sell, true) => "close_long",
        };
        let (ord_type, px_str) = match req.limit_price.filter(|p| *p > Decimal::ZERO) {
            Some(px) => ("10", px.normalize().to_string()),
            None => ("11", "0".to_string()),
        };

        let path = format!("/api/v1/perpetual/products/{}/order", contract_code);
        let host = extract_host_from_base_url(base_url, "api-ct.hotcoin.fit");
        let mut auth_params = BTreeMap::new();
        auth_params.insert("AccessKeyId".to_string(), api_key.to_string());
        auth_params.insert("SignatureMethod".to_string(), "HmacSHA256".to_string());
        auth_params.insert("SignatureVersion".to_string(), "2".to_string());
        auth_params.insert("Timestamp".to_string(), ts_iso.to_string());

        let (canonical_query, sig_b64) =
            sign_hotcoin_v2("POST", &host, &path, &auth_params, secret);
        let url = format!(
            "{}{}?{}&Signature={}",
            base_url.trim_end_matches('/'),
            path,
            canonical_query,
            hotcoin_percent_encode(&sig_b64)
        );
        let body = json!({
            "type": ord_type,
            "side": side,
            "price": px_str,
            "amount": contracts.normalize().to_string(),
            "ioc": 1,
            "beMaker": 0,
            "clientOid": req.client_order_id.replace('-', "")
        });

        let resp: Value = self
            .client
            .post(&url)
            .json(&body)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;

        let code_ok = resp.get("code").is_none_or(|c| {
            c.as_i64() == Some(0)
                || c.as_i64() == Some(200)
                || c.as_str() == Some("0")
                || c.as_str() == Some("200")
        });
        if !code_ok {
            anyhow::bail!("Hotcoin Perp order rejected: {}", resp);
        }
        let ord_id = resp
            .get("data")
            .and_then(|d| {
                d.get("orderId")
                    .or_else(|| d.get("id"))
                    .unwrap_or(d)
                    .as_str()
                    .map(String::from)
                    .or_else(|| {
                        d.get("orderId")
                            .or_else(|| d.get("id"))
                            .unwrap_or(d)
                            .as_i64()
                            .map(|n| n.to_string())
                    })
            })
            .unwrap_or_else(|| "hotcoin-perp-live".to_string());
        let filled_base_qty = (contracts * mult).normalize();
        let avg_px = req.limit_price.unwrap_or(Decimal::ZERO);

        Ok((ord_id, filled_base_qty, avg_px))
    }

    /// 通过 EIP-712 Agent 子钱包私钥离线签名向 Hyperliquid L1 `/exchange` 发送 `Alo`(Post-Only) 或 `Ioc` 实盘委托。
    async fn place_hyperliquid(&self, req: &OrderRequest) -> Result<(String, Decimal, Decimal)> {
        let creds = self.vault.get();
        let priv_key = creds
            .hyperliquid_secret
            .as_deref()
            .context("missing HYPERLIQUID_PRIVATE_KEY (Agent or Master private key)")?;
        let signer = HyperliquidEip712Signer::from_private_key_hex(priv_key)?;

        let sys_cfg = self.config_mgr.get();
        let base_url = sys_cfg
            .exchanges
            .hyperliquid
            .perp_rest_url
            .trim_end_matches('/');
        let is_mainnet = !base_url.to_lowercase().contains("testnet");
        let (asset_id, sz_decimals) = resolve_hyperliquid_asset_meta(
            &self.client,
            base_url,
            is_mainnet,
            req.instrument,
            &req.symbol,
        )
        .await?;

        let raw_px = self.resolve_hyperliquid_order_price(req)?;
        let rounded_px = round_hyperliquid_price_5sigfigs(
            raw_px,
            sz_decimals,
            req.instrument == InstrumentType::Perp,
        );
        let rounded_sz = req.quantity.round_dp(sz_decimals);
        if rounded_sz <= Decimal::ZERO || rounded_px <= Decimal::ZERO {
            anyhow::bail!("Hyperliquid quantized order size or price is zero");
        }

        let tif = match req.order_type {
            OrderType::PostOnly => "Alo",
            OrderType::IocLimit | OrderType::Market => "Ioc",
        };
        let wire = HyperliquidOrderWire {
            asset_id,
            is_buy: req.side == Side::Buy,
            limit_px: format_hl_wire_decimal(rounded_px),
            sz: format_hl_wire_decimal(rounded_sz),
            reduce_only: req.is_rollback,
            tif,
            cloid_hex: None,
        };
        let nonce_ms = Utc::now().timestamp_millis().max(1) as u64;
        let signed = signer.sign_order_action(&wire, nonce_ms, None, is_mainnet)?;

        let resp: Value = self
            .client
            .post(format!("{}/exchange", base_url))
            .json(&signed)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        parse_hyperliquid_order_response(
            &resp,
            rounded_sz,
            rounded_px,
            req.order_type == OrderType::PostOnly,
        )
    }

    fn resolve_hyperliquid_order_price(&self, req: &OrderRequest) -> Result<Decimal> {
        if let Some(lp) = req.limit_price.filter(|p| *p > Decimal::ZERO) {
            if req.order_type == OrderType::Market {
                let slip = if req.side == Side::Buy {
                    dec!(1.005)
                } else {
                    dec!(0.995)
                };
                return Ok(lp * slip);
            }
            return Ok(lp);
        }
        let book = self
            .store
            .get_book(ExchangeId::Hyperliquid, &req.symbol, req.instrument)
            .context("missing live Hyperliquid orderbook for price reference")?;
        let base_px = match (req.side, req.order_type) {
            (Side::Buy, OrderType::PostOnly) => book.best_bid().context("empty bid")?.price,
            (Side::Sell, OrderType::PostOnly) => book.best_ask().context("empty ask")?.price,
            (Side::Buy, _) => book.best_ask().context("empty ask")?.price * dec!(1.005),
            (Side::Sell, _) => book.best_bid().context("empty bid")?.price * dec!(0.995),
        };
        Ok(base_px)
    }

    /// 直连 Binance U 本位合约与 Hyperliquid 永续账户，查询当前全部非零实盘持仓并逐笔发送 `reduceOnly` 市价平仓单。
    pub async fn flatten_all_live_perp_positions(&self) -> LiveFlattenReport {
        self.flatten_scoped_live_perp_positions(&ExchangeId::ALL, None, &[])
            .await
    }

    /// 按指定交易所范围与可选币对集合，查询并执行实盘永续合约 `reduceOnly` 市价平仓（支持单笔平仓与策略级一键止损全平）。
    pub async fn flatten_scoped_live_perp_positions(
        &self,
        exchanges: &[ExchangeId],
        symbol_allowlist: Option<&[String]>,
        synced_positions: &[crate::types::ExchangeSyncedPosition],
    ) -> LiveFlattenReport {
        let mut report = LiveFlattenReport::default();
        if exchanges.contains(&ExchangeId::Binance) {
            self.flatten_binance_perps(&mut report, symbol_allowlist)
                .await;
        }
        if exchanges.contains(&ExchangeId::Hyperliquid) {
            self.flatten_hyperliquid_perps(&mut report, symbol_allowlist)
                .await;
        }
        self.flatten_other_synced_perps(&mut report, exchanges, symbol_allowlist, synced_positions)
            .await;
        report
    }

    async fn flatten_other_synced_perps(
        &self,
        report: &mut LiveFlattenReport,
        exchanges: &[ExchangeId],
        symbol_allowlist: Option<&[String]>,
        synced_positions: &[crate::types::ExchangeSyncedPosition],
    ) {
        for pos in synced_positions {
            if matches!(pos.exchange, ExchangeId::Binance | ExchangeId::Hyperliquid)
                || !exchanges.contains(&pos.exchange)
                || pos.quantity <= Decimal::ZERO
            {
                continue;
            }
            if let Some(allow) = symbol_allowlist {
                if !allow.iter().any(|s| s.eq_ignore_ascii_case(&pos.symbol)) {
                    continue;
                }
            }
            let close_side = if pos.direction.eq_ignore_ascii_case("LONG") {
                Side::Sell
            } else {
                Side::Buy
            };
            let req = OrderRequest {
                client_order_id: format!(
                    "close-{}-{}",
                    pos.exchange.as_str(),
                    Utc::now().timestamp_millis() % 1_000_000
                ),
                exchange: pos.exchange,
                symbol: pos.symbol.clone(),
                instrument: InstrumentType::Perp,
                side: close_side,
                order_type: OrderType::Market,
                quantity: pos.quantity,
                limit_price: (pos.mark_price > Decimal::ZERO).then_some(pos.mark_price),
                is_rollback: true,
            };
            let res = self.execute_order(0, req).await;
            if res.success {
                report.other_closed += 1;
                report.closed_orders.push(format!(
                    "{} {} {:?} {}",
                    pos.exchange.as_str().to_uppercase(),
                    pos.symbol,
                    close_side,
                    pos.quantity.normalize()
                ));
            } else {
                report.errors.push(format!(
                    "{} 平仓 {} 失败: {}",
                    pos.exchange.as_str().to_uppercase(),
                    pos.symbol,
                    res.error.unwrap_or_else(|| "unknown error".to_string())
                ));
            }
        }
    }

    async fn flatten_binance_perps(
        &self,
        report: &mut LiveFlattenReport,
        symbol_allowlist: Option<&[String]>,
    ) {
        let creds = self.vault.get();
        let (Some(api_key), Some(secret)) =
            (creds.binance_key.as_deref(), creds.binance_secret.as_deref())
        else {
            return;
        };
        let base_url = self
            .config_mgr
            .get()
            .exchanges
            .binance
            .perp_rest_url
            .trim_end_matches('/')
            .to_string();
        let ts = Utc::now().timestamp_millis();
        let query = format!("recvWindow=5000&timestamp={}", ts);
        let sig = sign_binance_query(secret, &query);
        let url = format!("{}/fapi/v2/positionRisk?{}&signature={}", base_url, query, sig);
        let resp = match self
            .client
            .get(&url)
            .header("X-MBX-APIKEY", api_key)
            .send()
            .await
        {
            Ok(r) => match r.error_for_status() {
                Ok(ok) => ok.json::<Value>().await,
                Err(e) => {
                    report.errors.push(format!("Binance 查询持仓失败: {}", e));
                    return;
                }
            },
            Err(e) => {
                report.errors.push(format!("Binance 查询持仓网络错误: {}", e));
                return;
            }
        };
        let Ok(Value::Array(items)) = resp else {
            return;
        };
        for item in items {
            let sym = item["symbol"].as_str().unwrap_or_default();
            let amt = item["positionAmt"]
                .as_str()
                .and_then(|s| Decimal::from_str(s).ok())
                .unwrap_or(Decimal::ZERO);
            if sym.is_empty() || amt.is_zero() {
                continue;
            }
            let norm_sym =
                crate::execution::exchange_ledger::normalize_exchange_symbol(sym, "USDT");
            if let Some(allow) = symbol_allowlist {
                if !allow.iter().any(|s| s.eq_ignore_ascii_case(&norm_sym)) {
                    continue;
                }
            }
            let close_side = if amt > Decimal::ZERO { "SELL" } else { "BUY" };
            let qty = amt.abs().normalize();
            let ts_ord = Utc::now().timestamp_millis();
            let q = format!(
                "symbol={}&side={}&type=MARKET&quantity={}&reduceOnly=true&newOrderRespType=RESULT&recvWindow=5000&timestamp={}",
                sym, close_side, qty, ts_ord
            );
            let s = sign_binance_query(secret, &q);
            let ord_url = format!("{}/fapi/v1/order?{}&signature={}", base_url, q, s);
            match self
                .client
                .post(&ord_url)
                .header("X-MBX-APIKEY", api_key)
                .send()
                .await
            {
                Ok(r) if r.status().is_success() => {
                    report.binance_closed += 1;
                    report
                        .closed_orders
                        .push(format!("Binance {} {} {}", sym, close_side, qty));
                }
                Ok(r) => {
                    let body = r.text().await.unwrap_or_default();
                    report
                        .errors
                        .push(format!("Binance 平仓 {} 失败: {}", sym, body));
                }
                Err(e) => {
                    report
                        .errors
                        .push(format!("Binance 平仓 {} 网络错误: {}", sym, e));
                }
            }
        }
    }

    async fn flatten_hyperliquid_perps(
        &self,
        report: &mut LiveFlattenReport,
        symbol_allowlist: Option<&[String]>,
    ) {
        let creds = self.vault.get();
        let Some(priv_key) = creds.hyperliquid_secret.as_deref() else {
            return;
        };
        let user_addr = match creds
            .hyperliquid_key
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .and_then(|a| normalize_eth_address(a).ok())
        {
            Some(addr) => addr,
            None => match HyperliquidEip712Signer::from_private_key_hex(priv_key) {
                Ok(signer) => signer.address_hex().to_string(),
                Err(_) => return,
            },
        };
        let base_url = self
            .config_mgr
            .get()
            .exchanges
            .hyperliquid
            .perp_rest_url
            .trim_end_matches('/')
            .to_string();
        let resp = match self
            .client
            .post(format!("{}/info", base_url))
            .json(&json!({ "type": "clearinghouseState", "user": user_addr }))
            .send()
            .await
        {
            Ok(r) => match r.error_for_status() {
                Ok(ok) => ok.json::<Value>().await,
                Err(e) => {
                    report
                        .errors
                        .push(format!("Hyperliquid 查询持仓失败: {}", e));
                    return;
                }
            },
            Err(e) => {
                report
                    .errors
                    .push(format!("Hyperliquid 查询持仓网络错误: {}", e));
                return;
            }
        };
        let Ok(val) = resp else {
            return;
        };
        let Some(items) = val["assetPositions"].as_array() else {
            return;
        };
        for entry in items {
            let pos = &entry["position"];
            let coin = pos["coin"].as_str().unwrap_or_default();
            let szi = pos["szi"]
                .as_str()
                .and_then(|s| Decimal::from_str(s).ok())
                .unwrap_or(Decimal::ZERO);
            if coin.is_empty() || szi.is_zero() {
                continue;
            }
            let norm_sym = format!("{}/USDT", coin.trim().to_uppercase());
            if let Some(allow) = symbol_allowlist {
                if !allow.iter().any(|s| s.eq_ignore_ascii_case(&norm_sym)) {
                    continue;
                }
            }
            let qty = szi.abs();
            let side = if szi > Decimal::ZERO {
                Side::Sell
            } else {
                Side::Buy
            };
            let pos_val = pos["positionValue"]
                .as_str()
                .and_then(|s| Decimal::from_str(s).ok())
                .unwrap_or(Decimal::ZERO);
            let entry_px = pos["entryPx"]
                .as_str()
                .and_then(|s| Decimal::from_str(s).ok())
                .unwrap_or(Decimal::ZERO);
            let ref_px = if pos_val > Decimal::ZERO && qty > Decimal::ZERO {
                pos_val / qty
            } else {
                entry_px
            };
            // 给予额外 1.5% 保护滑点确保 Hyperliquid IOC reduceOnly 平仓单立刻全部成交
            let slip_px = if side == Side::Buy {
                ref_px * dec!(1.015)
            } else {
                ref_px * dec!(0.985)
            };
            let req = OrderRequest {
                client_order_id: format!("flatten-hl-{}", coin.to_lowercase()),
                exchange: ExchangeId::Hyperliquid,
                symbol: format!("{}/USDT", coin.to_uppercase()),
                instrument: InstrumentType::Perp,
                side,
                order_type: OrderType::Market,
                quantity: qty,
                limit_price: (slip_px > Decimal::ZERO).then_some(slip_px),
                is_rollback: true,
            };
            match self.place_hyperliquid(&req).await {
                Ok(_) => {
                    report.hyperliquid_closed += 1;
                    report
                        .closed_orders
                        .push(format!("Hyperliquid {} {:?} {}", coin, side, qty.normalize()));
                }
                Err(e) => {
                    report
                        .errors
                        .push(format!("Hyperliquid 平仓 {} 失败: {}", coin, e));
                }
            }
        }
    }
}

/// 一键实盘全平执行汇总报告。
#[derive(Debug, Clone, Default, Serialize)]
pub struct LiveFlattenReport {
    pub binance_closed: usize,
    pub hyperliquid_closed: usize,
    pub other_closed: usize,
    pub closed_orders: Vec<String>,
    pub errors: Vec<String>,
}

#[async_trait]
impl ExchangeExecutor for LiveRestExecutor {
    async fn execute_order(&self, leg_index: usize, req: OrderRequest) -> LegExecutionResult {
        let start = Instant::now();
        let result = match req.exchange {
            ExchangeId::Binance => self.place_binance(&req).await,
            ExchangeId::Okx => self.place_okx(&req).await,
            ExchangeId::Bybit => self.place_bybit(&req).await,
            ExchangeId::Astralx => self.place_astralx(&req).await,
            ExchangeId::Hotcoin => self.place_hotcoin(&req).await,
            ExchangeId::Hyperliquid => self.place_hyperliquid(&req).await,
        };

        let sys_cfg = self.config_mgr.get();
        match result {
            Ok((order_id, filled_qty, avg_px)) => {
                let effective_px = if avg_px > Decimal::ZERO {
                    avg_px
                } else {
                    self.store
                        .get_book(req.exchange, &req.symbol, req.instrument)
                        .and_then(|b| b.mid_price())
                        .unwrap_or(Decimal::ZERO)
                };
                let fee_rate = sys_cfg
                    .exchanges
                    .taker_fee_rate(req.exchange, req.instrument);
                let notional_usd = self
                    .store
                    .quote_to_usd(&req.symbol, filled_qty * effective_px);
                let fee_usd = (notional_usd * fee_rate).round_dp(6);

                self.portfolio.apply_fill(
                    req.exchange,
                    &req.symbol,
                    req.instrument,
                    req.side,
                    filled_qty,
                    effective_px,
                    fee_usd,
                );

                LegExecutionResult {
                    leg_index,
                    exchange: req.exchange,
                    symbol: req.symbol,
                    instrument: req.instrument,
                    side: req.side,
                    requested_qty: req.quantity,
                    filled_qty,
                    avg_fill_price: effective_px,
                    fee_usd,
                    success: true,
                    is_rollback: req.is_rollback,
                    exchange_order_id: Some(order_id),
                    error: None,
                    latency_us: start.elapsed().as_micros() as u64,
                }
            }
            Err(err) => LegExecutionResult {
                leg_index,
                exchange: req.exchange,
                symbol: req.symbol,
                instrument: req.instrument,
                side: req.side,
                requested_qty: req.quantity,
                filled_qty: Decimal::ZERO,
                avg_fill_price: Decimal::ZERO,
                fee_usd: Decimal::ZERO,
                success: false,
                is_rollback: req.is_rollback,
                exchange_order_id: None,
                error: Some(err.to_string()),
                latency_us: start.elapsed().as_micros() as u64,
            },
        }
    }
}

/// 实盘交易所账户余额查询请求上下文，封装目标平台、运行环境、解密凭证与时钟偏移量。
pub struct WalletBalanceQuery<'a> {
    pub exchange: ExchangeId,
    pub is_testnet: bool,
    pub api_key: &'a str,
    pub api_secret: &'a str,
    pub passphrase: &'a str,
    pub clock_offset_ms: i64,
}

const BALANCE_RECV_WINDOW_MS: u64 = 10_000;

/// 从交易所返回字段中提取高精度十进制数（兼容字符串与浮点数 JSON 值）。
pub(crate) fn parse_json_decimal(val: Option<&Value>) -> Decimal {
    let Some(v) = val else {
        return Decimal::ZERO;
    };
    if let Some(s) = v.as_str() {
        return Decimal::from_str(s.trim()).unwrap_or(Decimal::ZERO);
    }
    v.as_f64()
        .and_then(rust_decimal::prelude::FromPrimitive::from_f64)
        .unwrap_or(Decimal::ZERO)
}

/// 将大于零的币种余额累加至资产映射表。
fn accumulate_positive_balance(out: &mut HashMap<String, Decimal>, asset: &str, amount: Decimal) {
    let clean = asset.trim().to_uppercase();
    if !clean.is_empty() && amount > Decimal::ZERO {
        *out.entry(clean).or_insert(Decimal::ZERO) += amount;
    }
}

/// 解析 Binance 现货 `/api/v3/account` 返回的可用与冻结资产余额。
pub fn parse_binance_spot_balances(resp: &Value, out: &mut HashMap<String, Decimal>) {
    let Some(items) = resp.get("balances").and_then(Value::as_array) else {
        return;
    };
    for item in items {
        let Some(asset) = item.get("asset").and_then(Value::as_str) else {
            continue;
        };
        let total = parse_json_decimal(item.get("free")) + parse_json_decimal(item.get("locked"));
        accumulate_positive_balance(out, asset, total);
    }
}

/// 解析 Binance U 本位合约 `/fapi/v2/balance` 返回的合约钱包余额。
pub fn parse_binance_futures_balances(resp: &Value, out: &mut HashMap<String, Decimal>) {
    let Some(items) = resp.as_array() else {
        return;
    };
    for item in items {
        let Some(asset) = item.get("asset").and_then(Value::as_str) else {
            continue;
        };
        let total =
            parse_json_decimal(item.get("balance")) + parse_json_decimal(item.get("crossUnPnl"));
        accumulate_positive_balance(out, asset, total);
    }
}

/// 解析 OKX V5 `/api/v5/account/balance` 返回的统一账户币种权益。
pub fn parse_okx_balances(resp: &Value) -> Result<HashMap<String, Decimal>> {
    if resp.get("code").and_then(Value::as_str) != Some("0") {
        anyhow::bail!("OKX balance query rejected: {}", resp);
    }
    let mut out = HashMap::new();
    let Some(accounts) = resp.get("data").and_then(Value::as_array) else {
        return Ok(out);
    };
    for acc in accounts {
        let Some(details) = acc.get("details").and_then(Value::as_array) else {
            continue;
        };
        for item in details {
            let Some(ccy) = item.get("ccy").and_then(Value::as_str) else {
                continue;
            };
            let eq = parse_json_decimal(item.get("eq"));
            let total = if eq > Decimal::ZERO {
                eq
            } else {
                parse_json_decimal(item.get("cashBal"))
            };
            accumulate_positive_balance(&mut out, ccy, total);
        }
    }
    Ok(out)
}

/// 解析 Bybit V5 `/v5/account/wallet-balance` 返回的统一交易账户币种余额。
pub fn parse_bybit_balances(resp: &Value) -> Result<HashMap<String, Decimal>> {
    if resp.get("retCode").and_then(Value::as_i64) != Some(0) {
        anyhow::bail!("Bybit balance query rejected: {}", resp);
    }
    let mut out = HashMap::new();
    let Some(list) = resp
        .get("result")
        .and_then(|r| r.get("list"))
        .and_then(Value::as_array)
    else {
        return Ok(out);
    };
    for row in list {
        let Some(coins) = row.get("coin").and_then(Value::as_array) else {
            continue;
        };
        for item in coins {
            let Some(coin) = item.get("coin").and_then(Value::as_str) else {
                continue;
            };
            let eq = parse_json_decimal(item.get("equity"));
            let total = if eq > Decimal::ZERO {
                eq
            } else {
                parse_json_decimal(item.get("walletBalance"))
            };
            accumulate_positive_balance(&mut out, coin, total);
        }
    }
    Ok(out)
}

/// 解析 AstralX OpenAPI `/openapi/account` 返回的现货资产余额。
pub fn parse_astralx_balances(resp: &Value) -> Result<HashMap<String, Decimal>> {
    if let Some(code_val) = resp.get("code") {
        let ok = code_val.as_i64() == Some(0) || code_val.as_str() == Some("0");
        if !ok {
            anyhow::bail!("AstralX balance query rejected: {}", resp);
        }
    }
    let mut out = HashMap::new();
    let payload = resp.get("data").filter(|d| d.is_object()).unwrap_or(resp);
    let Some(items) = payload.get("balances").and_then(Value::as_array) else {
        return Ok(out);
    };
    for item in items {
        let Some(asset) = item.get("asset").and_then(Value::as_str) else {
            continue;
        };
        let total = parse_json_decimal(item.get("free")) + parse_json_decimal(item.get("locked"));
        accumulate_positive_balance(&mut out, asset, total);
    }
    Ok(out)
}

/// 解析 Hotcoin V1 `/v1/balance` 返回的现货钱包各币种总余额。
pub fn parse_hotcoin_balances(resp: &Value) -> Result<HashMap<String, Decimal>> {
    let code_ok = resp
        .get("code")
        .is_some_and(|c| c.as_i64() == Some(200) || c.as_str() == Some("200"));
    if !code_ok {
        anyhow::bail!("Hotcoin balance query rejected: {}", resp);
    }
    let mut out = HashMap::new();
    let Some(items) = resp
        .get("data")
        .and_then(|d| d.get("wallet"))
        .and_then(Value::as_array)
    else {
        return Ok(out);
    };
    for item in items {
        let Some(coin) = item
            .get("shortName")
            .or_else(|| item.get("symbol"))
            .or_else(|| item.get("coin"))
            .and_then(Value::as_str)
        else {
            continue;
        };
        let direct_total = parse_json_decimal(item.get("total"));
        let total = if direct_total > Decimal::ZERO {
            direct_total
        } else {
            parse_json_decimal(item.get("free")) + parse_json_decimal(item.get("frozen"))
        };
        accumulate_positive_balance(&mut out, coin, total);
    }
    Ok(out)
}

/// 通过 HMAC 签名请求查询单个实盘/测试网交易所账户的真实钱包资产余额。
pub async fn fetch_exchange_wallet_balances(
    client: &Client,
    query: &WalletBalanceQuery<'_>,
) -> Result<HashMap<String, Decimal>> {
    match query.exchange {
        ExchangeId::Binance => fetch_binance_wallet_balances(client, query).await,
        ExchangeId::Okx => fetch_okx_wallet_balances(client, query).await,
        ExchangeId::Bybit => fetch_bybit_wallet_balances(client, query).await,
        ExchangeId::Astralx => fetch_astralx_wallet_balances(client, query).await,
        ExchangeId::Hotcoin => fetch_hotcoin_wallet_balances(client, query).await,
        ExchangeId::Hyperliquid => fetch_hyperliquid_wallet_balances(client, query).await,
    }
}

async fn fetch_binance_wallet_balances(
    client: &Client,
    q: &WalletBalanceQuery<'_>,
) -> Result<HashMap<String, Decimal>> {
    let spot_base = if q.is_testnet {
        "https://testnet.binance.vision"
    } else {
        "https://api.binance.com"
    };
    let ts = Utc::now().timestamp_millis() + q.clock_offset_ms;
    let qs = format!("recvWindow={}&timestamp={}", BALANCE_RECV_WINDOW_MS, ts);
    let sig = sign_binance_query(q.api_secret, &qs);
    let spot_url = format!("{}/api/v3/account?{}&signature={}", spot_base, qs, sig);

    let spot_resp: Value = client
        .get(&spot_url)
        .header("X-MBX-APIKEY", q.api_key)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let mut out = HashMap::new();
    parse_binance_spot_balances(&spot_resp, &mut out);

    // 若账户同时开通 U 本位永续合约权限，自动合并合约钱包余额；未开通时不影响现货余额同步
    let perp_base = if q.is_testnet {
        "https://testnet.binancefuture.com"
    } else {
        "https://fapi.binance.com"
    };
    let perp_ts = Utc::now().timestamp_millis() + q.clock_offset_ms;
    let perp_qs = format!(
        "recvWindow={}&timestamp={}",
        BALANCE_RECV_WINDOW_MS, perp_ts
    );
    let perp_sig = sign_binance_query(q.api_secret, &perp_qs);
    let perp_url = format!(
        "{}/fapi/v2/balance?{}&signature={}",
        perp_base, perp_qs, perp_sig
    );
    if let Ok(resp) = client
        .get(&perp_url)
        .header("X-MBX-APIKEY", q.api_key)
        .send()
        .await
    {
        if resp.status().is_success() {
            if let Ok(perp_json) = resp.json::<Value>().await {
                parse_binance_futures_balances(&perp_json, &mut out);
            }
        }
    }
    Ok(out)
}

async fn fetch_okx_wallet_balances(
    client: &Client,
    q: &WalletBalanceQuery<'_>,
) -> Result<HashMap<String, Decimal>> {
    let path = "/api/v5/account/balance";
    let adjusted = Utc::now() + chrono::Duration::milliseconds(q.clock_offset_ms);
    let iso_ts = adjusted.to_rfc3339_opts(SecondsFormat::Millis, true);
    let sig = sign_okx_request(q.api_secret, &iso_ts, "GET", path, "");
    let mut req = client
        .get(format!("https://www.okx.com{}", path))
        .header("OK-ACCESS-KEY", q.api_key)
        .header("OK-ACCESS-SIGN", sig)
        .header("OK-ACCESS-TIMESTAMP", &iso_ts)
        .header("OK-ACCESS-PASSPHRASE", q.passphrase);
    if q.is_testnet {
        req = req.header("x-simulated-trading", "1");
    }
    let resp: Value = req.send().await?.error_for_status()?.json().await?;
    parse_okx_balances(&resp)
}

async fn fetch_bybit_wallet_balances(
    client: &Client,
    q: &WalletBalanceQuery<'_>,
) -> Result<HashMap<String, Decimal>> {
    let base = if q.is_testnet {
        "https://api-testnet.bybit.com"
    } else {
        "https://api.bybit.com"
    };
    let payload = "accountType=UNIFIED";
    let ts = Utc::now().timestamp_millis() + q.clock_offset_ms;
    let sig = sign_bybit_v5_request(q.api_secret, ts, q.api_key, BALANCE_RECV_WINDOW_MS, payload);
    let url = format!("{}/v5/account/wallet-balance?{}", base, payload);
    let resp: Value = client
        .get(&url)
        .header("X-BAPI-API-KEY", q.api_key)
        .header("X-BAPI-SIGN", sig)
        .header("X-BAPI-TIMESTAMP", ts.to_string())
        .header("X-BAPI-RECV-WINDOW", BALANCE_RECV_WINDOW_MS.to_string())
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    parse_bybit_balances(&resp)
}

async fn fetch_astralx_wallet_balances(
    client: &Client,
    q: &WalletBalanceQuery<'_>,
) -> Result<HashMap<String, Decimal>> {
    let ts = Utc::now().timestamp_millis() + q.clock_offset_ms;
    let mut params = BTreeMap::new();
    params.insert("recvWindow".to_string(), BALANCE_RECV_WINDOW_MS.to_string());
    params.insert("timestamp".to_string(), ts.to_string());
    let effective_secret = if q.api_secret.trim().is_empty() {
        q.api_key
    } else {
        q.api_secret
    };
    let (qs, sig) = sign_astralx_query(&params, effective_secret);
    let url = format!(
        "https://www.astralx.com/openapi/account?{}&signature={}",
        qs, sig
    );
    let resp: Value = client
        .get(&url)
        .header("APIKEY-HEADER", q.api_key)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    parse_astralx_balances(&resp)
}

async fn fetch_hotcoin_wallet_balances(
    client: &Client,
    q: &WalletBalanceQuery<'_>,
) -> Result<HashMap<String, Decimal>> {
    let adjusted = Utc::now() + chrono::Duration::milliseconds(q.clock_offset_ms);
    let ts_iso = adjusted.to_rfc3339_opts(SecondsFormat::Secs, true);
    let mut params = BTreeMap::new();
    params.insert("AccessKeyId".to_string(), q.api_key.to_string());
    params.insert("SignatureMethod".to_string(), "HmacSHA256".to_string());
    params.insert("SignatureVersion".to_string(), "2".to_string());
    params.insert("Timestamp".to_string(), ts_iso);
    let path = "/v1/balance";
    let (canonical_query, sig_b64) =
        sign_hotcoin_v2("GET", "api.hotcoinfin.com", path, &params, q.api_secret);
    let url = format!(
        "https://api.hotcoinfin.com{}?{}&Signature={}",
        path,
        canonical_query,
        hotcoin_percent_encode(&sig_b64)
    );
    let resp: Value = client
        .get(&url)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    parse_hotcoin_balances(&resp)
}

type HlAssetCacheKey = (bool, InstrumentType, String);

fn hl_asset_cache() -> &'static dashmap::DashMap<HlAssetCacheKey, (u32, u32)> {
    static CACHE: std::sync::OnceLock<dashmap::DashMap<HlAssetCacheKey, (u32, u32)>> =
        std::sync::OnceLock::new();
    CACHE.get_or_init(dashmap::DashMap::new)
}

fn hl_perp_max_leverage_cache() -> &'static dashmap::DashMap<(bool, String), u32> {
    static MAX_LEV_CACHE: std::sync::OnceLock<dashmap::DashMap<(bool, String), u32>> =
        std::sync::OnceLock::new();
    MAX_LEV_CACHE.get_or_init(dashmap::DashMap::new)
}

pub(super) async fn resolve_hyperliquid_asset_meta(
    client: &Client,
    base_url: &str,
    is_mainnet: bool,
    instrument: InstrumentType,
    symbol: &str,
) -> Result<(u32, u32)> {
    let coin = split_symbol(symbol)
        .map(|(b, _)| b)
        .unwrap_or(symbol)
        .trim()
        .to_uppercase();
    let cache_key = (is_mainnet, instrument, coin.clone());
    if let Some(hit) = hl_asset_cache().get(&cache_key) {
        return Ok(*hit.value());
    }

    let info_url = format!("{}/info", base_url);
    if instrument == InstrumentType::Perp {
        let meta: Value = client
            .post(&info_url)
            .json(&json!({ "type": "meta" }))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        if let Some(arr) = meta["universe"].as_array() {
            for (idx, item) in arr.iter().enumerate() {
                if let Some(name) = item["name"].as_str() {
                    let norm_coin = name.trim().to_uppercase();
                    let sz_d = (item["szDecimals"].as_u64().unwrap_or(3) as u32).min(8);
                    hl_asset_cache().insert(
                        (is_mainnet, InstrumentType::Perp, norm_coin.clone()),
                        (idx as u32, sz_d),
                    );
                    if let Some(max_lev) = item["maxLeverage"].as_u64().filter(|&v| v >= 1) {
                        hl_perp_max_leverage_cache().insert((is_mainnet, norm_coin), max_lev as u32);
                    }
                }
            }
        }
    } else {
        let meta: Value = client
            .post(&info_url)
            .json(&json!({ "type": "spotMeta" }))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        cache_hyperliquid_spot_meta(&meta, is_mainnet);
    }

    hl_asset_cache()
        .get(&cache_key)
        .map(|v| *v.value())
        .with_context(|| format!("Hyperliquid asset '{}' not found in L1 universe", coin))
}

/// 查询并缓存 Hyperliquid 永续合约在 `meta.universe` 中声明的单币最高允许杠杆倍数。
pub(super) async fn resolve_hyperliquid_perp_max_leverage(
    client: &Client,
    base_url: &str,
    is_mainnet: bool,
    symbol: &str,
) -> Result<Option<Decimal>> {
    let coin = split_symbol(symbol)
        .map(|(b, _)| b)
        .unwrap_or(symbol)
        .trim()
        .to_uppercase();
    if let Some(hit) = hl_perp_max_leverage_cache().get(&(is_mainnet, coin.clone())) {
        return Ok(Some(Decimal::from(*hit.value())));
    }
    let _ = resolve_hyperliquid_asset_meta(
        client,
        base_url,
        is_mainnet,
        InstrumentType::Perp,
        symbol,
    )
    .await?;
    Ok(hl_perp_max_leverage_cache()
        .get(&(is_mainnet, coin))
        .map(|v| Decimal::from(*v.value())))
}

fn cache_hyperliquid_spot_meta(meta: &Value, is_mainnet: bool) {
    let (Some(tokens), Some(universe)) = (meta["tokens"].as_array(), meta["universe"].as_array())
    else {
        return;
    };
    let mut tok_map: HashMap<u64, (String, u32)> = HashMap::new();
    for t in tokens {
        if let (Some(i), Some(n)) = (t["index"].as_u64(), t["name"].as_str()) {
            let sz_d = (t["szDecimals"].as_u64().unwrap_or(2) as u32).min(8);
            tok_map.insert(i, (n.trim().to_uppercase(), sz_d));
        }
    }
    for pair in universe {
        let Some(pt) = pair["tokens"].as_array() else {
            continue;
        };
        let Some(spot_idx) = pair["index"].as_u64() else {
            continue;
        };
        if let Some(b_idx) = pt.first().and_then(Value::as_u64) {
            if let Some((base, sz_d)) = tok_map.get(&b_idx) {
                hl_asset_cache().insert(
                    (is_mainnet, InstrumentType::Spot, base.clone()),
                    (10_000 + (spot_idx as u32), *sz_d),
                );
            }
        }
    }
}

/// 按 Hyperliquid L1 价格有效位数上限（最多 5 位有效数字且小数位不超过 `max_decimals - szDecimals`）归整委托价格。
pub fn round_hyperliquid_price_5sigfigs(
    raw_px: Decimal,
    sz_decimals: u32,
    is_perp: bool,
) -> Decimal {
    if raw_px <= Decimal::ZERO {
        return Decimal::ZERO;
    }
    let max_dec = if is_perp {
        6u32.saturating_sub(sz_decimals)
    } else {
        8u32.saturating_sub(sz_decimals)
    };
    let px_f = (raw_px.mantissa() as f64) / 10f64.powi(raw_px.scale() as i32);
    if !px_f.is_finite() || px_f <= 0.0 {
        return raw_px.round_dp(max_dec);
    }
    if px_f >= 100_000.0 {
        return Decimal::from_f64_retain(px_f.round())
            .unwrap_or(raw_px)
            .round_dp(0);
    }
    let digits_before = (px_f.log10().floor() as i32) + 1;
    let sig_dec = (5 - digits_before).max(0) as u32;
    let dp = sig_dec.min(max_dec);
    raw_px.round_dp(dp)
}

/// 解析 Hyperliquid `/exchange` 下单响应（支持立即成交 `filled` 与被动挂单 `resting`）。
pub fn parse_hyperliquid_order_response(
    resp: &Value,
    fallback_sz: Decimal,
    fallback_px: Decimal,
    is_post_only: bool,
) -> Result<(String, Decimal, Decimal)> {
    if resp.get("status").and_then(Value::as_str) != Some("ok") {
        anyhow::bail!("Hyperliquid /exchange rejected order: {}", resp);
    }
    let first_status = resp
        .get("response")
        .and_then(|r| r.get("data"))
        .and_then(|d| d.get("statuses"))
        .and_then(Value::as_array)
        .and_then(|arr| arr.first())
        .context("Hyperliquid order response missing statuses[0]")?;

    if let Some(err_msg) = first_status.get("error").and_then(Value::as_str) {
        anyhow::bail!("Hyperliquid order status error: {}", err_msg);
    }
    if let Some(filled) = first_status.get("filled") {
        let oid = filled
            .get("oid")
            .and_then(Value::as_u64)
            .map(|n| n.to_string())
            .unwrap_or_else(|| "hl-filled".to_string());
        let sz = parse_json_decimal(filled.get("totalSz"));
        let px = parse_json_decimal(filled.get("avgPx"));
        return Ok((
            oid,
            if sz > Decimal::ZERO { sz } else { fallback_sz },
            if px > Decimal::ZERO { px } else { fallback_px },
        ));
    }
    if let Some(resting) = first_status.get("resting") {
        let oid = resting
            .get("oid")
            .and_then(Value::as_u64)
            .map(|n| n.to_string())
            .unwrap_or_else(|| "hl-resting".to_string());
        if !is_post_only {
            anyhow::bail!(
                "Hyperliquid Taker IOC order unexpectedly rested without filling: {}",
                oid
            );
        }
        return Ok((oid, Decimal::ZERO, fallback_px));
    }
    anyhow::bail!("Unrecognized Hyperliquid order status: {}", first_status)
}

/// 解析 Hyperliquid `clearinghouseState` 永续保证金权益（USDC）与 `spotClearinghouseState` 现货代币余额。
pub fn parse_hyperliquid_balances(
    perp_state: &Value,
    spot_state: Option<&Value>,
) -> HashMap<String, Decimal> {
    let mut out = HashMap::new();
    let perp_eq = parse_json_decimal(
        perp_state
            .get("marginSummary")
            .and_then(|m| m.get("accountValue")),
    );
    accumulate_positive_balance(&mut out, "USDC", perp_eq);

    if let Some(spot) = spot_state {
        if let Some(arr) = spot.get("balances").and_then(Value::as_array) {
            for item in arr {
                if let Some(coin) = item.get("coin").and_then(Value::as_str) {
                    let total = parse_json_decimal(item.get("total"));
                    accumulate_positive_balance(&mut out, coin, total);
                }
            }
        }
    }
    out
}

async fn fetch_hyperliquid_wallet_balances(
    client: &Client,
    q: &WalletBalanceQuery<'_>,
) -> Result<HashMap<String, Decimal>> {
    let base = if q.is_testnet {
        "https://api.hyperliquid-testnet.xyz"
    } else {
        "https://api.hyperliquid.xyz"
    };
    let user_addr = if !q.api_key.trim().is_empty() {
        normalize_eth_address(q.api_key)?
    } else {
        HyperliquidEip712Signer::from_private_key_hex(q.api_secret)?
            .address_hex()
            .to_string()
    };
    let info_url = format!("{}/info", base);
    let perp_resp: Value = client
        .post(&info_url)
        .json(&json!({ "type": "clearinghouseState", "user": user_addr }))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let spot_resp: Option<Value> = match client
        .post(&info_url)
        .json(&json!({ "type": "spotClearinghouseState", "user": user_addr }))
        .send()
        .await
    {
        Ok(r) if r.status().is_success() => r.json().await.ok(),
        _ => None,
    };
    Ok(parse_hyperliquid_balances(&perp_resp, spot_resp.as_ref()))
}

const CRED_VERIFY_MAX_TOP_ASSETS: usize = 4;
const BYBIT_RET_UNIFIED_MISMATCH: i64 = 10001;
const BINANCE_ERR_TIMESTAMP_DRIFT: i64 = -1021;
const BINANCE_ERR_INVALID_SIGNATURE: i64 = -1022;
const BINANCE_ERR_INVALID_KEY_OR_IP: i64 = -2015;
const ETH_ADDRESS_HEX_LEN: usize = 40;
const PRIVKEY_HEX_LEN: usize = 64;

/// 单个交易所账户 API 密钥连通性、签名鉴权、交易权限与实时余额的校验结果快照。
#[derive(Debug, Clone, Serialize)]
pub struct CredentialVerifyReport {
    pub exchange: ExchangeId,
    pub environment: String,
    pub authenticated: bool,
    pub spot_ready: bool,
    pub perp_ready: bool,
    pub withdraw_enabled_warning: bool,
    pub latency_ms: u64,
    pub balance_summary: String,
    pub balances: HashMap<String, Decimal>,
    pub summary: String,
    pub detail: String,
}

impl CredentialVerifyReport {
    fn failed(q: &WalletBalanceQuery<'_>, latency_ms: u64, summary: &str, detail: String) -> Self {
        Self {
            exchange: q.exchange,
            environment: env_tag(q.is_testnet),
            authenticated: false,
            spot_ready: false,
            perp_ready: false,
            withdraw_enabled_warning: false,
            latency_ms,
            balance_summary: String::new(),
            balances: HashMap::new(),
            summary: summary.to_string(),
            detail,
        }
    }
}

fn env_tag(is_testnet: bool) -> String {
    if is_testnet {
        "exchange_testnet".to_string()
    } else {
        "mainnet".to_string()
    }
}

/// 将资产余额映射表格式化为按优先稳定币与金额排序的精简摘要（最多展示前 4 项非零资产）。
pub fn format_verified_balance_summary(balances: &HashMap<String, Decimal>) -> String {
    if balances.is_empty() {
        return "0.00（当前账户暂无非零资产）".to_string();
    }
    let priority = |coin: &str| -> u8 {
        match coin {
            "USDT" => 0,
            "USDC" => 1,
            "FDUSD" => 2,
            "BNB" | "OKB" | "HYPE" => 3,
            "BTC" | "ETH" | "SOL" => 4,
            _ => 5,
        }
    };
    let mut items: Vec<(&String, &Decimal)> =
        balances.iter().filter(|(_, v)| **v > Decimal::ZERO).collect();
    items.sort_by(|(a_c, a_v), (b_c, b_v)| {
        priority(a_c.as_str())
            .cmp(&priority(b_c.as_str()))
            .then_with(|| b_v.cmp(a_v))
    });
    let parts: Vec<String> = items
        .iter()
        .take(CRED_VERIFY_MAX_TOP_ASSETS)
        .map(|(coin, val)| format!("{} {}", val.round_dp(4).normalize(), coin))
        .collect();
    if items.len() > CRED_VERIFY_MAX_TOP_ASSETS {
        format!("{} 等 {} 项资产", parts.join(" · "), items.len())
    } else {
        parts.join(" · ")
    }
}

/// 从交易所非 2xx 或业务错误 JSON 中提取可读错误码与原因描述。
pub fn extract_exchange_api_error(status: reqwest::StatusCode, body_text: &str) -> (Option<i64>, String) {
    if let Ok(val) = serde_json::from_str::<Value>(body_text) {
        let code_num = val
            .get("code")
            .or_else(|| val.get("retCode"))
            .and_then(|c| c.as_i64().or_else(|| c.as_str()?.parse::<i64>().ok()));
        let code_str = val
            .get("code")
            .or_else(|| val.get("retCode"))
            .and_then(|c| {
                c.as_str()
                    .map(String::from)
                    .or_else(|| c.as_i64().map(|n| n.to_string()))
            });
        let msg = val
            .get("msg")
            .or_else(|| val.get("retMsg"))
            .or_else(|| val.get("message"))
            .or_else(|| val.get("err-msg"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        if code_str.is_some() || !msg.is_empty() {
            let label = match (code_str, msg.is_empty()) {
                (Some(c), false) => format!("[{}] {}", c, msg),
                (Some(c), true) => format!("错误码 {}", c),
                (None, false) => msg.to_string(),
                (None, true) => format!("HTTP {}", status.as_u16()),
            };
            return (code_num, label);
        }
    }
    let snippet: String = body_text.trim().chars().take(140).collect();
    let fallback = if snippet.is_empty() {
        format!("HTTP {}", status)
    } else {
        format!("HTTP {}: {}", status.as_u16(), snippet)
    };
    (None, fallback)
}

/// 对单个交易所账户发起零下单、只读签名的真实密钥连通性、权限范围与实时余额校验。
pub async fn verify_exchange_credentials(
    client: &Client,
    query: &WalletBalanceQuery<'_>,
) -> CredentialVerifyReport {
    let started = Instant::now();
    if let Some(missing_msg) = check_required_credential_fields(query) {
        return CredentialVerifyReport::failed(query, 0, "密钥未填写完整", missing_msg);
    }
    match query.exchange {
        ExchangeId::Binance => verify_binance_credentials(client, query, started).await,
        ExchangeId::Hyperliquid => verify_hyperliquid_credentials(client, query, started).await,
        ExchangeId::Okx => verify_okx_credentials(client, query, started).await,
        ExchangeId::Bybit => verify_bybit_credentials(client, query, started).await,
        ExchangeId::Astralx => verify_astralx_credentials(client, query, started).await,
        ExchangeId::Hotcoin => verify_hotcoin_credentials(client, query, started).await,
    }
}

fn check_required_credential_fields(q: &WalletBalanceQuery<'_>) -> Option<String> {
    let has_key = !q.api_key.trim().is_empty();
    let has_sec = !q.api_secret.trim().is_empty();
    let has_pass = !q.passphrase.trim().is_empty();
    match q.exchange {
        ExchangeId::Astralx if !has_key => {
            Some("AstralX 需填写 API Key（支持单 Key HMAC 模式）".to_string())
        }
        ExchangeId::Hyperliquid => {
            let clean_key = q.api_key.trim().trim_start_matches("0x").trim_start_matches("0X");
            let clean_sec = q.api_secret.trim().trim_start_matches("0x").trim_start_matches("0X");
            if clean_key.len() == PRIVKEY_HEX_LEN && clean_sec.len() == ETH_ADDRESS_HEX_LEN {
                return Some(
                    "检测到 API Key 与 API Secret 填反了：API Key 请填 42 位 0x 主钱包地址，API Secret 请填 64 位 API Wallet 私钥"
                        .to_string(),
                );
            }
            if !has_sec {
                return Some("Hyperliquid 需在 API Secret 填写 API Wallet (Agent) 64 位十六进制私钥，并在 API Key 填写主钱包 0x 地址".to_string());
            }
            None
        }
        ExchangeId::Okx if !(has_key && has_sec && has_pass) => {
            Some("OKX 需同时填写 API Key、API Secret 与 Passphrase 口令".to_string())
        }
        ExchangeId::Binance | ExchangeId::Bybit | ExchangeId::Hotcoin if !(has_key && has_sec) => {
            Some(format!("{} 需同时填写 API Key 与 API Secret 私钥", q.exchange))
        }
        _ => None,
    }
}

async fn send_binance_signed_get(
    client: &Client,
    base_url: &str,
    path: &str,
    q: &WalletBalanceQuery<'_>,
    offset_ms: i64,
) -> Result<(reqwest::StatusCode, String)> {
    let ts = Utc::now().timestamp_millis() + offset_ms;
    let qs = format!("recvWindow={}&timestamp={}", BALANCE_RECV_WINDOW_MS, ts);
    let sig = sign_binance_query(q.api_secret.trim(), &qs);
    let url = format!("{}{}?{}&signature={}", base_url, path, qs, sig);
    let resp = client
        .get(&url)
        .header("X-MBX-APIKEY", q.api_key.trim())
        .send()
        .await?;
    let status = resp.status();
    let text = resp.text().await.unwrap_or_default();
    Ok((status, text))
}

fn format_binance_error_hint(code: Option<i64>, raw: &str) -> String {
    match code {
        Some(BINANCE_ERR_INVALID_KEY_OR_IP) => format!(
            "{}（请确认 API Key 有效、已开启对应现货/合约权限，且 IP 白名单已填入 35.79.169.171 与 52.220.93.147）",
            raw
        ),
        Some(BINANCE_ERR_INVALID_SIGNATURE) => {
            format!("{}（API Secret 签名校验失败，请核对私钥是否复制完整且无多余空格）", raw)
        }
        Some(BINANCE_ERR_TIMESTAMP_DRIFT) => {
            format!("{}（服务器时钟偏移超出时间窗，请先点击『测速校准』）", raw)
        }
        _ => raw.to_string(),
    }
}

async fn probe_binance_withdraw_flag(
    client: &Client,
    q: &WalletBalanceQuery<'_>,
    offset_ms: i64,
) -> bool {
    if q.is_testnet {
        return false;
    }
    let Ok((status, body)) = send_binance_signed_get(
        client,
        "https://api.binance.com",
        "/sapi/v1/account/apiRestrictions",
        q,
        offset_ms,
    )
    .await
    else {
        return false;
    };
    if !status.is_success() {
        return false;
    }
    serde_json::from_str::<Value>(&body)
        .ok()
        .and_then(|v| v.get("enableWithdrawals").and_then(Value::as_bool))
        .unwrap_or(false)
}

async fn verify_binance_credentials(
    client: &Client,
    q: &WalletBalanceQuery<'_>,
    started: Instant,
) -> CredentialVerifyReport {
    let spot_base = if q.is_testnet {
        "https://testnet.binance.vision"
    } else {
        "https://api.binance.com"
    };
    let perp_base = if q.is_testnet {
        "https://testnet.binancefuture.com"
    } else {
        "https://fapi.binance.com"
    };
    let spot_res = send_binance_signed_get(client, spot_base, "/api/v3/account", q, q.clock_offset_ms).await;
    let perp_res = send_binance_signed_get(client, perp_base, "/fapi/v2/balance", q, q.clock_offset_ms).await;
    let withdraw_warn = probe_binance_withdraw_flag(client, q, q.clock_offset_ms).await;
    let latency_ms = (started.elapsed().as_millis() as u64).max(1);

    let mut balances = HashMap::new();
    let (spot_ready, spot_note) = match spot_res {
        Ok((st, body)) if st.is_success() => {
            if let Ok(v) = serde_json::from_str::<Value>(&body) {
                parse_binance_spot_balances(&v, &mut balances);
            }
            (true, "现货权限正常".to_string())
        }
        Ok((st, body)) => {
            let (code, msg) = extract_exchange_api_error(st, &body);
            (false, format!("现货受限: {}", format_binance_error_hint(code, &msg)))
        }
        Err(e) => (false, format!("现货网络异常: {}", e)),
    };
    let (perp_ready, perp_note) = match perp_res {
        Ok((st, body)) if st.is_success() => {
            if let Ok(v) = serde_json::from_str::<Value>(&body) {
                parse_binance_futures_balances(&v, &mut balances);
            }
            (true, "U本位永续合约权限正常".to_string())
        }
        Ok((st, body)) => {
            let (code, msg) = extract_exchange_api_error(st, &body);
            (false, format!("U本位合约受限: {}", format_binance_error_hint(code, &msg)))
        }
        Err(e) => (false, format!("U本位合约网络异常: {}", e)),
    };

    if !spot_ready && !perp_ready {
        return CredentialVerifyReport::failed(
            q,
            latency_ms,
            "Binance 密钥鉴权失败",
            format!("{}；{}", perp_note, spot_note),
        );
    }
    let bal_summary = format_verified_balance_summary(&balances);
    let summary = match (spot_ready, perp_ready) {
        (true, true) => "Binance 密钥验证通过（现货 + U本位合约均就绪）",
        (false, true) => "Binance 密钥验证通过（U本位合约就绪，现货未启用）",
        (true, false) => "Binance 现货通过，但 U本位合约未开通（请在币安勾选允许合约）",
        (false, false) => unreachable!(),
    };
    CredentialVerifyReport {
        exchange: q.exchange,
        environment: env_tag(q.is_testnet),
        authenticated: true,
        spot_ready,
        perp_ready,
        withdraw_enabled_warning: withdraw_warn,
        latency_ms,
        balance_summary: bal_summary.clone(),
        balances,
        summary: summary.to_string(),
        detail: format!("{} · {} · 资产: {}", perp_note, spot_note, bal_summary),
    }
}

pub(super) async fn verify_hyperliquid_agent_authorization(
    client: &Client,
    info_url: &str,
    user_addr: &str,
    agent_addr: &str,
) -> Result<String> {
    if user_addr.eq_ignore_ascii_case(agent_addr) {
        return Ok("主钱包直签模式".to_string());
    }
    let resp = client
        .post(info_url)
        .json(&json!({ "type": "extraAgents", "user": user_addr }))
        .send()
        .await?;
    let status = resp.status();
    let body = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        let (_, msg) = extract_exchange_api_error(status, &body);
        anyhow::bail!("查询 Hyperliquid extraAgents 授权列表失败: {}", msg);
    }
    let arr: Vec<Value> = serde_json::from_str(&body).unwrap_or_default();
    let now_ms = Utc::now().timestamp_millis();
    let short_agent = shorten_eth_addr(agent_addr);
    let short_user = shorten_eth_addr(user_addr);
    let Some(matched) = arr.iter().find(|item| {
        item.get("address")
            .and_then(Value::as_str)
            .is_some_and(|a| a.trim().eq_ignore_ascii_case(agent_addr))
    }) else {
        anyhow::bail!(
            "API 子钱包 ({}) 未在主钱包 ({}) 的链上授权列表中，请在 app.hyperliquid.xyz/API 点击 Authorize 签名授权，并确认 API Key 填的是主钱包 0x 地址",
            short_agent,
            short_user
        );
    };
    let valid_until = matched.get("validUntil").and_then(Value::as_i64).unwrap_or(0);
    if valid_until > 0 && valid_until <= now_ms {
        anyhow::bail!(
            "API 子钱包 ({}) 授权已过期，请在 app.hyperliquid.xyz/API 重新生成并签名授权",
            short_agent
        );
    }
    let agent_name = matched
        .get("name")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("API Wallet");
    Ok(format!("子钱包 {} ({}) 链上授权有效", agent_name, short_agent))
}

fn shorten_eth_addr(addr: &str) -> String {
    let t = addr.trim();
    if t.len() <= 12 {
        return t.to_string();
    }
    format!("{}...{}", &t[..6], &t[t.len() - 4..])
}

fn resolve_hyperliquid_verify_addresses(
    q: &WalletBalanceQuery<'_>,
    started: Instant,
) -> std::result::Result<(String, String), Box<CredentialVerifyReport>> {
    let signer = HyperliquidEip712Signer::from_private_key_hex(q.api_secret.trim()).map_err(|e| {
        Box::new(CredentialVerifyReport::failed(
            q,
            started.elapsed().as_millis() as u64,
            "Hyperliquid 私钥格式错误",
            format!("API Secret 不是有效的 64 位十六进制私钥: {}", e),
        ))
    })?;
    let agent_addr = signer.address_hex().to_string();
    let user_addr = if q.api_key.trim().is_empty() {
        agent_addr.clone()
    } else {
        normalize_eth_address(q.api_key.trim()).map_err(|e| {
            Box::new(CredentialVerifyReport::failed(
                q,
                started.elapsed().as_millis() as u64,
                "Hyperliquid 主钱包地址格式错误",
                format!("API Key 请填写 42 位 0x 开头的以太坊/Arbitrum 主钱包地址: {}", e),
            ))
        })?
    };
    Ok((user_addr, agent_addr))
}

async fn verify_hyperliquid_credentials(
    client: &Client,
    q: &WalletBalanceQuery<'_>,
    started: Instant,
) -> CredentialVerifyReport {
    let (user_addr, agent_addr) = match resolve_hyperliquid_verify_addresses(q, started) {
        Ok(pair) => pair,
        Err(report) => return *report,
    };
    let base = if q.is_testnet {
        "https://api.hyperliquid-testnet.xyz"
    } else {
        "https://api.hyperliquid.xyz"
    };
    let info_url = format!("{}/info", base);
    let agent_note = match verify_hyperliquid_agent_authorization(
        client,
        &info_url,
        &user_addr,
        &agent_addr,
    )
    .await
    {
        Ok(note) => note,
        Err(err) => {
            return CredentialVerifyReport::failed(
                q,
                (started.elapsed().as_millis() as u64).max(1),
                "Hyperliquid 子钱包未授权或已过期",
                err.to_string(),
            );
        }
    };

    let normalized_q = WalletBalanceQuery {
        exchange: q.exchange,
        is_testnet: q.is_testnet,
        api_key: &user_addr,
        api_secret: q.api_secret.trim(),
        passphrase: q.passphrase,
        clock_offset_ms: q.clock_offset_ms,
    };
    match fetch_hyperliquid_wallet_balances(client, &normalized_q).await {
        Ok(balances) => {
            let latency_ms = (started.elapsed().as_millis() as u64).max(1);
            let bal_summary = format_verified_balance_summary(&balances);
            CredentialVerifyReport {
                exchange: q.exchange,
                environment: env_tag(q.is_testnet),
                authenticated: true,
                spot_ready: true,
                perp_ready: true,
                withdraw_enabled_warning: false,
                latency_ms,
                balance_summary: bal_summary.clone(),
                balances,
                summary: "Hyperliquid 密钥与链上交易授权验证通过".to_string(),
                detail: format!(
                    "主钱包 {} · {} · 资产: {}",
                    shorten_eth_addr(&user_addr),
                    agent_note,
                    bal_summary
                ),
            }
        }
        Err(err) => CredentialVerifyReport::failed(
            q,
            (started.elapsed().as_millis() as u64).max(1),
            "Hyperliquid 账户状态查询失败",
            err.to_string(),
        ),
    }
}

async fn verify_okx_credentials(
    client: &Client,
    q: &WalletBalanceQuery<'_>,
    started: Instant,
) -> CredentialVerifyReport {
    let path = "/api/v5/account/balance";
    let adjusted = Utc::now() + chrono::Duration::milliseconds(q.clock_offset_ms);
    let iso_ts = adjusted.to_rfc3339_opts(SecondsFormat::Millis, true);
    let sig = sign_okx_request(q.api_secret.trim(), &iso_ts, "GET", path, "");
    let mut req = client
        .get(format!("https://www.okx.com{}", path))
        .header("OK-ACCESS-KEY", q.api_key.trim())
        .header("OK-ACCESS-SIGN", sig)
        .header("OK-ACCESS-TIMESTAMP", &iso_ts)
        .header("OK-ACCESS-PASSPHRASE", q.passphrase.trim());
    if q.is_testnet {
        req = req.header("x-simulated-trading", "1");
    }
    let resp = match req.send().await {
        Ok(r) => r,
        Err(e) => {
            return CredentialVerifyReport::failed(
                q,
                (started.elapsed().as_millis() as u64).max(1),
                "OKX 网络连接失败",
                e.to_string(),
            );
        }
    };
    let status = resp.status();
    let body = resp.text().await.unwrap_or_default();
    let latency_ms = (started.elapsed().as_millis() as u64).max(1);
    let Ok(val) = serde_json::from_str::<Value>(&body) else {
        let (_, msg) = extract_exchange_api_error(status, &body);
        return CredentialVerifyReport::failed(q, latency_ms, "OKX 密钥鉴权失败", msg);
    };
    match parse_okx_balances(&val) {
        Ok(balances) if status.is_success() => {
            let bal_summary = format_verified_balance_summary(&balances);
            CredentialVerifyReport {
                exchange: q.exchange,
                environment: env_tag(q.is_testnet),
                authenticated: true,
                spot_ready: true,
                perp_ready: true,
                withdraw_enabled_warning: false,
                latency_ms,
                balance_summary: bal_summary.clone(),
                balances,
                summary: "OKX 统一账户密钥验证通过".to_string(),
                detail: format!("现货与永续合约权限正常 · 资产: {}", bal_summary),
            }
        }
        _ => {
            let (_, msg) = extract_exchange_api_error(status, &body);
            CredentialVerifyReport::failed(
                q,
                latency_ms,
                "OKX 密钥鉴权失败",
                format!("{}（请核对 Key / Secret / Passphrase 及 IP 白名单）", msg),
            )
        }
    }
}

async fn send_bybit_balance_request(
    client: &Client,
    base: &str,
    account_type: &str,
    q: &WalletBalanceQuery<'_>,
) -> Result<(reqwest::StatusCode, String)> {
    let payload = format!("accountType={}", account_type);
    let ts = Utc::now().timestamp_millis() + q.clock_offset_ms;
    let sig = sign_bybit_v5_request(
        q.api_secret.trim(),
        ts,
        q.api_key.trim(),
        BALANCE_RECV_WINDOW_MS,
        &payload,
    );
    let url = format!("{}/v5/account/wallet-balance?{}", base, payload);
    let resp = client
        .get(&url)
        .header("X-BAPI-API-KEY", q.api_key.trim())
        .header("X-BAPI-SIGN", sig)
        .header("X-BAPI-TIMESTAMP", ts.to_string())
        .header("X-BAPI-RECV-WINDOW", BALANCE_RECV_WINDOW_MS.to_string())
        .send()
        .await?;
    Ok((resp.status(), resp.text().await.unwrap_or_default()))
}

async fn verify_bybit_credentials(
    client: &Client,
    q: &WalletBalanceQuery<'_>,
    started: Instant,
) -> CredentialVerifyReport {
    let base = if q.is_testnet {
        "https://api-testnet.bybit.com"
    } else {
        "https://api.bybit.com"
    };
    let (mut status, mut body) = match send_bybit_balance_request(client, base, "UNIFIED", q).await {
        Ok(res) => res,
        Err(e) => {
            return CredentialVerifyReport::failed(
                q,
                (started.elapsed().as_millis() as u64).max(1),
                "Bybit 网络连接失败",
                e.to_string(),
            );
        }
    };
    let (code_opt, _) = extract_exchange_api_error(status, &body);
    if code_opt == Some(BYBIT_RET_UNIFIED_MISMATCH) {
        if let Ok(fallback) = send_bybit_balance_request(client, base, "CONTRACT", q).await {
            status = fallback.0;
            body = fallback.1;
        }
    }
    let latency_ms = (started.elapsed().as_millis() as u64).max(1);
    let Ok(val) = serde_json::from_str::<Value>(&body) else {
        let (_, msg) = extract_exchange_api_error(status, &body);
        return CredentialVerifyReport::failed(q, latency_ms, "Bybit 密钥鉴权失败", msg);
    };
    match parse_bybit_balances(&val) {
        Ok(balances) if status.is_success() => {
            let bal_summary = format_verified_balance_summary(&balances);
            CredentialVerifyReport {
                exchange: q.exchange,
                environment: env_tag(q.is_testnet),
                authenticated: true,
                spot_ready: true,
                perp_ready: true,
                withdraw_enabled_warning: false,
                latency_ms,
                balance_summary: bal_summary.clone(),
                balances,
                summary: "Bybit V5 密钥验证通过".to_string(),
                detail: format!("现货与永续合约权限正常 · 资产: {}", bal_summary),
            }
        }
        _ => {
            let (_, msg) = extract_exchange_api_error(status, &body);
            CredentialVerifyReport::failed(
                q,
                latency_ms,
                "Bybit 密钥鉴权失败",
                format!("{}（请核对 API Key / Secret 及 IP 白名单）", msg),
            )
        }
    }
}

async fn verify_astralx_credentials(
    client: &Client,
    q: &WalletBalanceQuery<'_>,
    started: Instant,
) -> CredentialVerifyReport {
    let ts = Utc::now().timestamp_millis() + q.clock_offset_ms;
    let mut params = BTreeMap::new();
    params.insert("recvWindow".to_string(), BALANCE_RECV_WINDOW_MS.to_string());
    params.insert("timestamp".to_string(), ts.to_string());
    let effective_secret = if q.api_secret.trim().is_empty() {
        q.api_key.trim()
    } else {
        q.api_secret.trim()
    };
    let (qs, sig) = sign_astralx_query(&params, effective_secret);
    let url = format!("https://www.astralx.com/openapi/account?{}&signature={}", qs, sig);
    let resp = match client.get(&url).header("APIKEY-HEADER", q.api_key.trim()).send().await {
        Ok(r) => r,
        Err(e) => {
            return CredentialVerifyReport::failed(
                q,
                (started.elapsed().as_millis() as u64).max(1),
                "AstralX 网络连接失败",
                e.to_string(),
            );
        }
    };
    let status = resp.status();
    let body = resp.text().await.unwrap_or_default();
    let latency_ms = (started.elapsed().as_millis() as u64).max(1);
    let Ok(val) = serde_json::from_str::<Value>(&body) else {
        let (_, msg) = extract_exchange_api_error(status, &body);
        return CredentialVerifyReport::failed(q, latency_ms, "AstralX 密钥鉴权失败", msg);
    };
    match parse_astralx_balances(&val) {
        Ok(balances) if status.is_success() => {
            let bal_summary = format_verified_balance_summary(&balances);
            CredentialVerifyReport {
                exchange: q.exchange,
                environment: env_tag(q.is_testnet),
                authenticated: true,
                spot_ready: true,
                perp_ready: true,
                withdraw_enabled_warning: false,
                latency_ms,
                balance_summary: bal_summary.clone(),
                balances,
                summary: "AstralX OpenAPI 密钥验证通过".to_string(),
                detail: format!("账户鉴权正常 · 资产: {}", bal_summary),
            }
        }
        _ => {
            let (_, msg) = extract_exchange_api_error(status, &body);
            CredentialVerifyReport::failed(
                q,
                latency_ms,
                "AstralX 密钥鉴权失败",
                format!("{}（请确认 API Key 有效且 IP 白名单已放行）", msg),
            )
        }
    }
}

async fn verify_hotcoin_credentials(
    client: &Client,
    q: &WalletBalanceQuery<'_>,
    started: Instant,
) -> CredentialVerifyReport {
    let adjusted = Utc::now() + chrono::Duration::milliseconds(q.clock_offset_ms);
    let ts_iso = adjusted.to_rfc3339_opts(SecondsFormat::Secs, true);
    let mut params = BTreeMap::new();
    params.insert("AccessKeyId".to_string(), q.api_key.trim().to_string());
    params.insert("SignatureMethod".to_string(), "HmacSHA256".to_string());
    params.insert("SignatureVersion".to_string(), "2".to_string());
    params.insert("Timestamp".to_string(), ts_iso);
    let path = "/v1/balance";
    let (canonical_query, sig_b64) =
        sign_hotcoin_v2("GET", "api.hotcoinfin.com", path, &params, q.api_secret.trim());
    let url = format!(
        "https://api.hotcoinfin.com{}?{}&Signature={}",
        path,
        canonical_query,
        hotcoin_percent_encode(&sig_b64)
    );
    let resp = match client.get(&url).send().await {
        Ok(r) => r,
        Err(e) => {
            return CredentialVerifyReport::failed(
                q,
                (started.elapsed().as_millis() as u64).max(1),
                "Hotcoin 网络连接失败",
                e.to_string(),
            );
        }
    };
    let status = resp.status();
    let body = resp.text().await.unwrap_or_default();
    let latency_ms = (started.elapsed().as_millis() as u64).max(1);
    let Ok(val) = serde_json::from_str::<Value>(&body) else {
        let (_, msg) = extract_exchange_api_error(status, &body);
        return CredentialVerifyReport::failed(q, latency_ms, "Hotcoin 密钥鉴权失败", msg);
    };
    match parse_hotcoin_balances(&val) {
        Ok(balances) if status.is_success() => {
            let bal_summary = format_verified_balance_summary(&balances);
            CredentialVerifyReport {
                exchange: q.exchange,
                environment: env_tag(q.is_testnet),
                authenticated: true,
                spot_ready: true,
                perp_ready: true,
                withdraw_enabled_warning: false,
                latency_ms,
                balance_summary: bal_summary.clone(),
                balances,
                summary: "Hotcoin 密钥验证通过".to_string(),
                detail: format!("账户鉴权正常 · 资产: {}", bal_summary),
            }
        }
        _ => {
            let (_, msg) = extract_exchange_api_error(status, &body);
            CredentialVerifyReport::failed(
                q,
                latency_ms,
                "Hotcoin 密钥鉴权失败",
                format!("{}（请核对 AccessKey / SecretKey 及 IP 白名单）", msg),
            )
        }
    }
}
