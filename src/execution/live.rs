use std::env;
use std::str::FromStr;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use async_trait::async_trait;
use base64::engine::general_purpose::STANDARD as BASE64_STD;
use base64::Engine;
use chrono::{SecondsFormat, Utc};
use hmac::{Hmac, Mac};
use reqwest::Client;
use rust_decimal::Decimal;
use serde_json::{json, Value};
use sha2::Sha256;

use crate::config::ExchangesConfig;
use crate::execution::portfolio::AccountPortfolio;
use crate::execution::ExchangeExecutor;
use crate::market::store::MarketStore;
use crate::types::{
    to_exchange_symbol, ExchangeId, InstrumentType, LegExecutionResult, OrderRequest, Side,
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

#[derive(Clone, Default)]
pub struct ExchangeCredentials {
    pub binance_key: Option<String>,
    pub binance_secret: Option<String>,
    pub okx_key: Option<String>,
    pub okx_secret: Option<String>,
    pub okx_passphrase: Option<String>,
    pub bybit_key: Option<String>,
    pub bybit_secret: Option<String>,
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
        }
    }
}

#[derive(Clone)]
pub struct LiveRestExecutor {
    client: Client,
    exchanges: ExchangesConfig,
    creds: ExchangeCredentials,
    store: MarketStore,
    portfolio: AccountPortfolio,
}

impl LiveRestExecutor {
    pub fn new(
        exchanges: ExchangesConfig,
        creds: ExchangeCredentials,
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
            exchanges,
            creds,
            store,
            portfolio,
        }
    }

    async fn place_binance(&self, req: &OrderRequest) -> Result<(String, Decimal, Decimal)> {
        let api_key = self
            .creds
            .binance_key
            .as_deref()
            .context("missing BINANCE_API_KEY")?;
        let secret = self
            .creds
            .binance_secret
            .as_deref()
            .context("missing BINANCE_API_SECRET")?;

        let cfg = &self.exchanges.binance;
        let (base_url, path) = match req.instrument {
            InstrumentType::Spot => (&cfg.spot_rest_url, "/api/v3/order"),
            InstrumentType::Perp => (&cfg.perp_rest_url, "/fapi/v1/order"),
        };

        let symbol = to_exchange_symbol(ExchangeId::Binance, &req.symbol, req.instrument);
        let ts = Utc::now().timestamp_millis();
        let query = format!(
            "symbol={}&side={}&type=MARKET&quantity={}&newClientOrderId={}&recvWindow=5000&timestamp={}",
            symbol,
            req.side.as_upper(),
            req.quantity.normalize(),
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
        let executed_qty = resp["executedQty"]
            .as_str()
            .and_then(|s| Decimal::from_str(s).ok())
            .unwrap_or(req.quantity);
        let quote_qty = resp["cummulativeQuoteQty"]
            .as_str()
            .and_then(|s| Decimal::from_str(s).ok())
            .unwrap_or(Decimal::ZERO);
        let avg_price = if executed_qty > Decimal::ZERO && quote_qty > Decimal::ZERO {
            quote_qty / executed_qty
        } else {
            req.limit_price.unwrap_or(Decimal::ZERO)
        };

        Ok((order_id, executed_qty, avg_price))
    }

    async fn place_okx(&self, req: &OrderRequest) -> Result<(String, Decimal, Decimal)> {
        let api_key = self
            .creds
            .okx_key
            .as_deref()
            .context("missing OKX_API_KEY")?;
        let secret = self
            .creds
            .okx_secret
            .as_deref()
            .context("missing OKX_API_SECRET")?;
        let passphrase = self
            .creds
            .okx_passphrase
            .as_deref()
            .context("missing OKX_PASSPHRASE")?;

        let inst_id = to_exchange_symbol(ExchangeId::Okx, &req.symbol, req.instrument);
        let td_mode = match req.instrument {
            InstrumentType::Spot => "cash",
            InstrumentType::Perp => "cross",
        };
        let side = match req.side {
            Side::Buy => "buy",
            Side::Sell => "sell",
        };

        let body_json = json!({
            "instId": inst_id,
            "tdMode": td_mode,
            "clOrdId": req.client_order_id.replace('-', ""),
            "side": side,
            "ordType": "market",
            "sz": req.quantity.normalize().to_string(),
            "tgtCcy": "base_ccy"
        });
        let body_str = body_json.to_string();
        let path = "/api/v5/trade/order";
        let iso_ts = Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true);
        let sig = sign_okx_request(secret, &iso_ts, "POST", path, &body_str);
        let url = format!("{}{}", self.exchanges.okx.spot_rest_url, path);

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
        let api_key = self
            .creds
            .bybit_key
            .as_deref()
            .context("missing BYBIT_API_KEY")?;
        let secret = self
            .creds
            .bybit_secret
            .as_deref()
            .context("missing BYBIT_API_SECRET")?;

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
        }

        let body_str = payload.to_string();
        let ts = Utc::now().timestamp_millis();
        let recv_window = 5000u64;
        let sig = sign_bybit_v5_request(secret, ts, api_key, recv_window, &body_str);
        let url = format!("{}/v5/order/create", self.exchanges.bybit.spot_rest_url);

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
}

#[async_trait]
impl ExchangeExecutor for LiveRestExecutor {
    async fn execute_order(&self, leg_index: usize, req: OrderRequest) -> LegExecutionResult {
        let start = Instant::now();
        let result = match req.exchange {
            ExchangeId::Binance => self.place_binance(&req).await,
            ExchangeId::Okx => self.place_okx(&req).await,
            ExchangeId::Bybit => self.place_bybit(&req).await,
        };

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
                let fee_rate = self.exchanges.taker_fee_rate(req.exchange, req.instrument);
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
