use std::collections::HashSet;
use std::env;
use std::str::FromStr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use anyhow::Result;
use chrono::Utc;
use futures_util::{SinkExt, StreamExt};
use rust_decimal::prelude::FromPrimitive;
use rust_decimal::Decimal;
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::sync::watch;
use tokio_tungstenite::{
    connect_async,
    tungstenite::{client::IntoClientRequest, http::HeaderValue, Message},
};
use tracing::{info, warn};

use crate::catalog::InstrumentCatalog;
use crate::config::ExchangeEndpointConfig;
use crate::execution::live::CredentialVault;
use crate::fleet::ClusterFleetCoordinator;
use crate::market::store::MarketStore;
use crate::types::{
    normalize_exchange_symbol, to_exchange_symbol, ExchangeId, FeedSource, FundingRateTick,
    InstrumentType, OrderBookSnapshot, PriceLevel,
};

const ASTRALX_RATE_LIMIT_COOLDOWN_BASE_SECS: u64 = 75;
const ASTRALX_RATE_LIMIT_JITTER_RANGE_SECS: u64 = 16;
const ASTRALX_AUTH_FAIL_COOLDOWN_SECS: u64 = 60;
const ASTRALX_PERP_STAGGER_MS: u64 = 1_200;
const ASTRALX_CONTROL_PLANE_YIELD_WAIT_MS: u64 = 3_500;

#[derive(Debug, Clone)]
pub enum ParsedAstralxWsFrame {
    Pong(i64),
    OrderBook(OrderBookSnapshot),
    Funding {
        symbol: String,
        funding_rate: Decimal,
        next_funding_time_ms: i64,
        timestamp_ms: i64,
    },
}

#[derive(Debug, Deserialize)]
struct AstralxWsEnvelope {
    #[serde(default)]
    pong: Option<i64>,
    #[serde(default)]
    code: Option<Value>,
    #[serde(default)]
    topic: Option<String>,
    #[serde(default)]
    symbol: Option<String>,
    #[serde(rename = "sendTime", default)]
    send_time: Option<Value>,
    #[serde(default)]
    data: Option<Value>,
}

fn parse_i64_value(v: &Value) -> Option<i64> {
    v.as_i64()
        .or_else(|| v.as_str().and_then(|s| s.parse::<i64>().ok()))
}

fn parse_decimal_value(v: &Value) -> Option<Decimal> {
    if let Some(s) = v.as_str() {
        Decimal::from_str(s.trim()).ok()
    } else if let Some(f) = v.as_f64() {
        Decimal::from_f64(f)
    } else {
        v.as_i64().map(Decimal::from)
    }
}

fn parse_levels(arr: Option<&Vec<Value>>) -> Vec<PriceLevel> {
    let Some(items) = arr else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(items.len().min(20));
    for row in items {
        let Some(pair) = row.as_array() else {
            continue;
        };
        if pair.len() < 2 {
            continue;
        }
        if let (Some(price), Some(quantity)) =
            (parse_decimal_value(&pair[0]), parse_decimal_value(&pair[1]))
        {
            if price > Decimal::ZERO && quantity > Decimal::ZERO {
                out.push(PriceLevel { price, quantity });
            }
        }
    }
    out
}

/// Parses a single AstralX V10 WebSocket text frame (`depth_full`, `feeRate`, or `{"pong": ...}`).
pub fn parse_astralx_ws_frame(
    text: &str,
    symbols: &[String],
    instrument: InstrumentType,
    seq_counter: &AtomicU64,
) -> Option<ParsedAstralxWsFrame> {
    let env: AstralxWsEnvelope = serde_json::from_str(text).ok()?;
    if let Some(ts) = env.pong {
        return Some(ParsedAstralxWsFrame::Pong(ts));
    }

    if let Some(ref c) = env.code {
        let ok = c.as_i64() == Some(0) || c.as_str() == Some("0");
        if !ok {
            return None;
        }
    }

    let topic = env.topic?;
    let raw_data = env.data?;
    let data_obj = if let Some(arr) = raw_data.as_array() {
        arr.first()?
    } else {
        &raw_data
    };
    if !data_obj.is_object() {
        return None;
    }

    let now_ms = env
        .send_time
        .as_ref()
        .and_then(parse_i64_value)
        .or_else(|| data_obj.get("t").and_then(parse_i64_value))
        .unwrap_or_else(|| Utc::now().timestamp_millis());

    match topic.as_str() {
        "depth_full" | "depth" => {
            let raw_sym = data_obj
                .get("s")
                .and_then(Value::as_str)
                .or(env.symbol.as_deref())?;
            let symbol = normalize_exchange_symbol(raw_sym, symbols)?;

            let mut asks = parse_levels(data_obj.get("a").and_then(Value::as_array));
            let mut bids = parse_levels(data_obj.get("b").and_then(Value::as_array));
            if asks.is_empty() || bids.is_empty() {
                return None;
            }

            bids.sort_by_key(|x| std::cmp::Reverse(x.price));
            asks.sort_by_key(|x| x.price);

            // 撮合瞬态出现买一 >= 卖一交叉帧时直接丢弃该帧，严禁翻转买卖盘
            if bids[0].price >= asks[0].price {
                return None;
            }

            bids.truncate(20);
            asks.truncate(20);

            let seq = seq_counter.fetch_add(1, Ordering::Relaxed);
            Some(ParsedAstralxWsFrame::OrderBook(OrderBookSnapshot {
                exchange: ExchangeId::Astralx,
                symbol,
                instrument,
                bids,
                asks,
                timestamp_ms: now_ms,
                sequence: seq,
                source: FeedSource::LiveWs,
            }))
        }
        "feeRate" if instrument == InstrumentType::Perp => {
            let raw_sym = data_obj
                .get("tokenId")
                .and_then(Value::as_str)
                .or(env.symbol.as_deref())?;
            let symbol = normalize_exchange_symbol(raw_sym, symbols)?;
            let rate = data_obj
                .get("fundingRate")
                .and_then(parse_decimal_value)
                .or_else(|| data_obj.get("settleRate").and_then(parse_decimal_value))?;
            let next_ft = data_obj
                .get("nextSettleTime")
                .and_then(parse_i64_value)
                .unwrap_or(0);

            Some(ParsedAstralxWsFrame::Funding {
                symbol,
                funding_rate: rate,
                next_funding_time_ms: next_ft,
                timestamp_ms: now_ms,
            })
        }
        _ => None,
    }
}

/// AstralX 单次 WebSocket 会话退出原因：正常停机、让渡给在线工作节点，或订阅握手期因服务端主动断开未上架交易对而需重连。
enum AstralxConnectOutcome {
    Shutdown,
    YieldToWorker,
    AllSymbolsUnlisted,
    UnsupportedSymbolClosed(String),
}

/// 单个交易对发送订阅帧后的确认结果。
enum AstralxPairSubOutcome {
    Subscribed,
    RejectedInPlace,
    SocketClosed,
    Shutdown,
}

/// 解析单条 AstralX 文本帧并将有效盘口或资金费率写入 `MarketStore`；若服务端发来 JSON `"ping"` 则返回需回包的 `pong` 时间戳。
fn dispatch_astralx_text_frame(
    text: &str,
    symbols: &[String],
    instrument: InstrumentType,
    seq_counter: &AtomicU64,
    store: &MarketStore,
) -> Option<i64> {
    if let Ok(v) = serde_json::from_str::<Value>(text) {
        if let Some(ping_ts) = v.get("ping").and_then(parse_i64_value) {
            return Some(ping_ts);
        }
    }
    match parse_astralx_ws_frame(text, symbols, instrument, seq_counter) {
        Some(ParsedAstralxWsFrame::OrderBook(book)) => {
            store.update_book(book);
        }
        Some(ParsedAstralxWsFrame::Funding {
            symbol,
            funding_rate,
            next_funding_time_ms,
            timestamp_ms,
        }) => {
            let mark = store
                .get_book(ExchangeId::Astralx, &symbol, InstrumentType::Perp)
                .and_then(|b| b.mid_price())
                .unwrap_or(Decimal::ZERO);
            let index = store
                .get_book(ExchangeId::Astralx, &symbol, InstrumentType::Spot)
                .and_then(|b| b.mid_price())
                .unwrap_or(mark);
            store.update_funding(FundingRateTick {
                exchange: ExchangeId::Astralx,
                symbol,
                funding_rate,
                mark_price: mark,
                index_price: index,
                next_funding_time_ms,
                timestamp_ms,
                source: FeedSource::LiveWs,
            });
        }
        Some(ParsedAstralxWsFrame::Pong(_)) | None => {}
    }
    None
}

/// 判断订阅握手期间收到的文本帧是否为 `500015 Invalid symbol` 拒绝响应或目标 `sub_id` 订阅成功确认。
fn inspect_sub_ack_frame(text: &str, expected_id: &str) -> (bool, bool) {
    let Ok(val) = serde_json::from_str::<Value>(text) else {
        return (false, false);
    };
    let code_str = val
        .get("code")
        .and_then(|c| {
            c.as_str()
                .map(String::from)
                .or_else(|| c.as_i64().map(|n| n.to_string()))
        })
        .unwrap_or_default();
    if code_str == "500015" {
        return (false, true);
    }
    let is_ack = val.get("event").and_then(Value::as_str) == Some("sub")
        && val.get("id").and_then(Value::as_str) == Some(expected_id)
        && (code_str.is_empty() || code_str == "0");
    (is_ack, false)
}

/// 在重连退避等待期间按 2 秒步进轮询密钥变更，一旦后台新增或替换了密钥立即唤醒重连。
async fn wait_astralx_backoff_or_key_change<F>(
    backoff_secs: u64,
    prev_key: &Option<String>,
    resolve_key: &F,
    shutdown: &mut watch::Receiver<bool>,
) -> Option<bool>
where
    F: Fn() -> Option<String>,
{
    let mut waited = 0u64;
    while waited < backoff_secs {
        let step = 2.min(backoff_secs - waited);
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_secs(step)) => {
                waited += step;
                if &resolve_key() != prev_key {
                    return Some(true);
                }
            }
            _ = shutdown.changed() => return None,
        }
    }
    Some(false)
}

/// AstralX 行情连接运行期依赖上下文（收敛行情存储、密钥库、目录及集群在线节点状态）。
#[derive(Clone)]
pub struct AstralxFeedDeps {
    pub store: MarketStore,
    pub vault: Option<CredentialVault>,
    pub catalog: Option<InstrumentCatalog>,
    pub fleet: Option<ClusterFleetCoordinator>,
    pub is_control_plane: bool,
}

/// 判断控制面是否应让渡 AstralX 直连 WebSocket 给当前在线的执行节点，避免同 IP 同 API Key 双重握手触发 HTTP 429。
fn should_yield_to_online_worker(deps: &AstralxFeedDeps) -> bool {
    deps.is_control_plane
        && deps
            .fleet
            .as_ref()
            .is_some_and(|f| f.has_online_worker_for_exchange(ExchangeId::Astralx))
}

/// 计算遇到 HTTP 429 速率限制时的抖动冷却秒数（75~90s，确保跨越 AstralX 60s 滑动窗口限流周期）。
fn compute_rate_limit_cooldown_secs() -> u64 {
    let jitter = rand::random::<u64>() % ASTRALX_RATE_LIMIT_JITTER_RANGE_SECS;
    ASTRALX_RATE_LIMIT_COOLDOWN_BASE_SECS + jitter
}

/// 维持 AstralX 行情 WebSocket 长连接：控制面自动让渡给在线工作节点，原位跳过 `500015` 未上架币对，并对 `429` 执行跨窗口抖动退避。
pub async fn run_astralx_feed(
    cfg: ExchangeEndpointConfig,
    symbols: Vec<String>,
    instrument: InstrumentType,
    deps: AstralxFeedDeps,
    mut shutdown: watch::Receiver<bool>,
) {
    let url = match instrument {
        InstrumentType::Spot => cfg.spot_ws_url.clone(),
        InstrumentType::Perp => cfg.perp_ws_url.clone(),
    };
    let initial_delay_ms = if deps.is_control_plane {
        ASTRALX_CONTROL_PLANE_YIELD_WAIT_MS
            + if instrument == InstrumentType::Perp {
                ASTRALX_PERP_STAGGER_MS
            } else {
                0
            }
    } else if instrument == InstrumentType::Perp {
        ASTRALX_PERP_STAGGER_MS
    } else {
        0
    };
    if initial_delay_ms > 0 {
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_millis(initial_delay_ms)) => {}
            _ = shutdown.changed() => return,
        }
    }

    let store = deps.store.clone();
    let vault = deps.vault.clone();
    let catalog = deps.catalog.clone();
    let resolve_key = || -> Option<String> {
        vault
            .as_ref()
            .and_then(|v| v.get().astralx_key)
            .or_else(|| env::var("ASTRALX_API_KEY").ok())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    };

    let mut unsupported_ex_syms: HashSet<String> = HashSet::new();
    let mut backoff_secs = 3u64;
    let mut consecutive_auth_failures = 0u64;
    loop {
        if *shutdown.borrow() || symbols.is_empty() {
            break;
        }
        if should_yield_to_online_worker(&deps) {
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_secs(3)) => continue,
                _ = shutdown.changed() => break,
            }
        }
        let active_symbols: Vec<String> = symbols
            .iter()
            .filter(|s| {
                !unsupported_ex_syms.contains(&to_exchange_symbol(
                    ExchangeId::Astralx,
                    s,
                    instrument,
                ))
            })
            .cloned()
            .collect();
        if active_symbols.is_empty() {
            let _ = shutdown.changed().await;
            break;
        }

        let current_key = resolve_key();
        match connect_astralx_once(
            &url,
            &active_symbols,
            instrument,
            &deps,
            &mut unsupported_ex_syms,
            current_key.as_deref(),
            &mut shutdown,
        )
        .await
        {
            Ok(AstralxConnectOutcome::Shutdown) => break,
            Ok(AstralxConnectOutcome::YieldToWorker) => {
                backoff_secs = 3;
                continue;
            }
            Ok(AstralxConnectOutcome::AllSymbolsUnlisted) => {
                let _ = shutdown.changed().await;
                break;
            }
            Ok(AstralxConnectOutcome::UnsupportedSymbolClosed(bad_sym)) => {
                if let Some(ref cat) = catalog {
                    if let Some(unified) = normalize_exchange_symbol(&bad_sym, &symbols) {
                        cat.mark_pair_unlisted(ExchangeId::Astralx, &unified, instrument);
                    }
                }
                if unsupported_ex_syms.insert(bad_sym.clone()) {
                    info!(exchange = "astralx", instrument = %instrument, symbol = %bad_sym, "AstralX 未上架该交易对且连接已关闭，已记录未上架并重连其余币对");
                }
                backoff_secs = 3;
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
            Err(err) => {
                let err_str = err.to_string();
                store.record_feed_error(
                    ExchangeId::Astralx,
                    format!("{} WS: {}", instrument, err_str),
                );
                let is_rate_limited =
                    err_str.contains("429") || err_str.contains("Too Many Requests");
                let is_auth = err_str.contains("401")
                    || err_str.contains("403")
                    || err_str.contains("Unauthorized");
                if is_rate_limited {
                    consecutive_auth_failures = 0;
                    backoff_secs = compute_rate_limit_cooldown_secs();
                    warn!(exchange = "astralx", instrument = %instrument, error = %err_str, retry_secs = backoff_secs, "AstralX WebSocket 触发网关 429 速率限制，进入跨窗口冷却退避");
                } else if is_auth {
                    consecutive_auth_failures += 1;
                    if consecutive_auth_failures == 1
                        || consecutive_auth_failures.is_multiple_of(10)
                    {
                        warn!(exchange = "astralx", instrument = %instrument, error = %err_str, attempts = consecutive_auth_failures, "AstralX OpenAPI V10 行情网关鉴权拒绝（需在后台账户填入 API Key），60 秒后重试");
                    }
                    backoff_secs = ASTRALX_AUTH_FAIL_COOLDOWN_SECS;
                } else {
                    consecutive_auth_failures = 0;
                    warn!(exchange = "astralx", instrument = %instrument, error = %err_str, retry_secs = backoff_secs, "AstralX 行情 WebSocket 连接中断，准备自动重连");
                }
                match wait_astralx_backoff_or_key_change(
                    backoff_secs,
                    &current_key,
                    &resolve_key,
                    &mut shutdown,
                )
                .await
                {
                    None => return,
                    Some(true) if !is_rate_limited => {
                        backoff_secs = 3;
                        consecutive_auth_failures = 0;
                    }
                    Some(_) => backoff_secs = (backoff_secs * 2).min(60),
                }
            }
        }
    }
}

type AstralxWsStream =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

/// 向 AstralX WebSocket 发送单个交易对的深度与资金费率订阅；若收到 `500015` 文本帧则原位跳过而不关闭连接。
async fn subscribe_single_astralx_pair(
    ws: &mut AstralxWsStream,
    ex_sym: &str,
    all_symbols: &[String],
    instrument: InstrumentType,
    seq_counter: &AtomicU64,
    store: &MarketStore,
    shutdown: &mut watch::Receiver<bool>,
) -> Result<AstralxPairSubOutcome> {
    let sub_id = format!("depth_{}", ex_sym);
    let depth_sub = json!({
        "id": sub_id,
        "topic": "depth_full",
        "event": "sub",
        "symbol": ex_sym,
        "params": { "binary": false, "scale": 1 }
    });
    ws.send(Message::Text(depth_sub.to_string())).await?;

    let deadline = tokio::time::Instant::now() + Duration::from_millis(1500);
    while tokio::time::Instant::now() < deadline {
        let next_evt = tokio::select! {
            _ = shutdown.changed() => return Ok(AstralxPairSubOutcome::Shutdown),
            _ = tokio::time::sleep_until(deadline) => break,
            msg = ws.next() => msg,
        };
        let Some(raw_msg) = next_evt else {
            return Ok(AstralxPairSubOutcome::SocketClosed);
        };
        match raw_msg? {
            Message::Text(text) => {
                if let Some(ping_ts) =
                    dispatch_astralx_text_frame(&text, all_symbols, instrument, seq_counter, store)
                {
                    ws.send(Message::Text(json!({ "pong": ping_ts }).to_string()))
                        .await?;
                }
                let (acked, invalid) = inspect_sub_ack_frame(&text, &sub_id);
                if invalid {
                    return Ok(AstralxPairSubOutcome::RejectedInPlace);
                }
                if acked {
                    break;
                }
            }
            Message::Ping(payload) => ws.send(Message::Pong(payload)).await?,
            Message::Close(_) => {
                return Ok(AstralxPairSubOutcome::SocketClosed);
            }
            _ => {}
        }
    }

    if instrument == InstrumentType::Perp {
        let fee_sub = json!({
            "id": format!("fundRate_{}", ex_sym),
            "topic": "feeRate",
            "event": "sub",
            "symbol": ex_sym,
            "params": { "binary": false }
        });
        ws.send(Message::Text(fee_sub.to_string())).await?;
    }
    Ok(AstralxPairSubOutcome::Subscribed)
}

/// 建立单次 AstralX WebSocket 连接：复用同一连接完成全部有效币对订阅，并在在线工作节点接管时主动优雅让渡连接。
async fn connect_astralx_once(
    url: &str,
    symbols: &[String],
    instrument: InstrumentType,
    deps: &AstralxFeedDeps,
    unsupported_ex_syms: &mut HashSet<String>,
    api_key: Option<&str>,
    shutdown: &mut watch::Receiver<bool>,
) -> Result<AstralxConnectOutcome> {
    let mut request = url.into_client_request()?;
    if let Some(trimmed) = api_key.map(str::trim).filter(|s| !s.is_empty()) {
        if let Ok(hv) = HeaderValue::from_str(trimmed) {
            request.headers_mut().insert("APIKEY-HEADER", hv);
        }
    }

    let (mut ws, _) = connect_async(request).await?;
    let seq_counter = AtomicU64::new(1);
    let mut subscribed_count = 0usize;

    for s in symbols {
        let ex_sym = to_exchange_symbol(ExchangeId::Astralx, s, instrument);
        match subscribe_single_astralx_pair(
            &mut ws,
            &ex_sym,
            symbols,
            instrument,
            &seq_counter,
            &deps.store,
            shutdown,
        )
        .await?
        {
            AstralxPairSubOutcome::Subscribed => {
                subscribed_count += 1;
            }
            AstralxPairSubOutcome::RejectedInPlace => {
                if let Some(ref cat) = deps.catalog {
                    cat.mark_pair_unlisted(ExchangeId::Astralx, s, instrument);
                }
                if unsupported_ex_syms.insert(ex_sym.clone()) {
                    info!(exchange = "astralx", instrument = %instrument, symbol = %ex_sym, "AstralX 未上架该交易对 (500015)，已在当前连接原位跳过");
                }
            }
            AstralxPairSubOutcome::SocketClosed => {
                let _ = ws.close(None).await;
                return Ok(AstralxConnectOutcome::UnsupportedSymbolClosed(ex_sym));
            }
            AstralxPairSubOutcome::Shutdown => {
                let _ = ws.close(None).await;
                return Ok(AstralxConnectOutcome::Shutdown);
            }
        }
    }

    if subscribed_count == 0 {
        let _ = ws.close(None).await;
        return Ok(AstralxConnectOutcome::AllSymbolsUnlisted);
    }

    info!(
        "Connected to AstralX V10 {} WebSocket ({} active pairs)",
        instrument, subscribed_count
    );
    let mut ping_interval = tokio::time::interval(Duration::from_secs(20));
    ping_interval.tick().await;

    loop {
        tokio::select! {
            _ = shutdown.changed() => {
                let _ = ws.close(None).await;
                return Ok(AstralxConnectOutcome::Shutdown);
            }
            _ = ping_interval.tick() => {
                if should_yield_to_online_worker(deps) {
                    let _ = ws.close(None).await;
                    return Ok(AstralxConnectOutcome::YieldToWorker);
                }
                let ping_msg = json!({ "ping": Utc::now().timestamp_millis() }).to_string();
                ws.send(Message::Text(ping_msg)).await?;
            }
            msg = ws.next() => {
                let Some(msg) = msg else {
                    anyhow::bail!("AstralX WS stream closed");
                };
                match msg? {
                    Message::Text(text) => {
                        if let Some(ping_ts) = dispatch_astralx_text_frame(&text, symbols, instrument, &seq_counter, &deps.store) {
                            ws.send(Message::Text(json!({ "pong": ping_ts }).to_string())).await?;
                        }
                    }
                    Message::Ping(payload) => ws.send(Message::Pong(payload)).await?,
                    Message::Close(cf) => {
                        let detail = cf
                            .map(|f| format!("code={} reason={}", f.code, f.reason))
                            .unwrap_or_else(|| "no_frame".to_string());
                        anyhow::bail!("AstralX WS server sent close ({})", detail);
                    }
                    _ => {}
                }
            }
        }
    }
}
