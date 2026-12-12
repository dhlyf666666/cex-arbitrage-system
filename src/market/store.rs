use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use chrono::Utc;
use dashmap::mapref::entry::Entry;
use dashmap::DashMap;
use rust_decimal::Decimal;
use rust_decimal_macros::dec;
use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;

use crate::types::{
    split_symbol, ExchangeId, FeedSource, FundingRateTick, InstrumentType, MarketEvent, MarketKey,
    OnchainPerpTelemetry, OrderBookSnapshot,
};

const MAX_FRESH_BOOK_AGE_MS: i64 = 12_000;
const MAX_FRESH_FX_PEG_AGE_MS: i64 = 60_000;
const MIN_RATIONAL_USDC_PEG: Decimal = dec!(0.95);
const MAX_RATIONAL_USDC_PEG: Decimal = dec!(1.05);

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VenueHealthSnapshot {
    pub exchange: ExchangeId,
    pub enabled: bool,
    pub status: String,
    pub live_pairs_count: usize,
    pub simulated_pairs_count: usize,
    pub total_messages: u64,
    pub last_message_age_ms: Option<i64>,
    #[serde(default)]
    pub funding_pairs_count: usize,
    #[serde(default)]
    pub stale_pairs_count: usize,
    #[serde(default)]
    pub disconnect_count: u64,
    #[serde(default)]
    pub last_error: Option<String>,
}

#[derive(Clone)]
pub struct MarketStore {
    books: Arc<DashMap<MarketKey, Arc<OrderBookSnapshot>>>,
    funding: Arc<DashMap<(ExchangeId, String), Arc<FundingRateTick>>>,
    funding_intervals: Arc<DashMap<(ExchangeId, String), u32>>,
    onchain_metrics: Arc<DashMap<(ExchangeId, String), Arc<OnchainPerpTelemetry>>>,
    venue_counters: Arc<DashMap<ExchangeId, u64>>,
    venue_disconnects: Arc<DashMap<ExchangeId, u64>>,
    venue_errors: Arc<DashMap<ExchangeId, (i64, String)>>,
    event_tx: broadcast::Sender<MarketEvent>,
    total_updates: Arc<AtomicU64>,
}

impl Default for MarketStore {
    fn default() -> Self {
        Self::new()
    }
}

impl MarketStore {
    pub fn new() -> Self {
        let (event_tx, _) = broadcast::channel(4096);
        Self {
            books: Arc::new(DashMap::new()),
            funding: Arc::new(DashMap::new()),
            funding_intervals: Arc::new(DashMap::new()),
            onchain_metrics: Arc::new(DashMap::new()),
            venue_counters: Arc::new(DashMap::new()),
            venue_disconnects: Arc::new(DashMap::new()),
            venue_errors: Arc::new(DashMap::new()),
            event_tx,
            total_updates: Arc::new(AtomicU64::new(0)),
        }
    }

    /// 记录指定交易所行情通道的连接断开或订阅失败原因，用于运行期诊断与健康监控。
    pub fn record_feed_error(&self, exchange: ExchangeId, message: impl Into<String>) {
        let now = Utc::now().timestamp_millis();
        *self.venue_disconnects.entry(exchange).or_insert(0) += 1;
        self.venue_errors.insert(exchange, (now, message.into()));
    }

    /// 当交易所重新收到正常实时推送时清理过期错误标记。
    pub fn clear_feed_error(&self, exchange: ExchangeId) {
        self.venue_errors.remove(&exchange);
    }

    /// 写入从交易所合约元数据同步到的真实资金费率结算周期（1h / 2h / 4h / 8h）。
    pub fn set_funding_interval_hours(&self, exchange: ExchangeId, symbol: &str, hours: u32) {
        if (1..=24).contains(&hours) {
            self.funding_intervals
                .insert((exchange, symbol.to_string()), hours);
        }
    }

    /// 查询指定交易所永续合约的动态结算周期小时数（Hyperliquid 原生默认 1h，中心化交易所默认 8h）。
    pub fn funding_interval_hours(&self, exchange: ExchangeId, symbol: &str) -> u32 {
        self.funding_intervals
            .get(&(exchange, symbol.to_string()))
            .map(|v| (*v.value()).clamp(1, 24))
            .unwrap_or(if exchange == ExchangeId::Hyperliquid {
                1
            } else {
                8
            })
    }

    pub fn subscribe(&self) -> broadcast::Receiver<MarketEvent> {
        self.event_tx.subscribe()
    }

    /// 写入有效盘口并发布更新事件。AstralX 的多节点镜像按行情时间去重，避免迟到的旧快照覆盖新盘口。
    pub fn update_book(&self, snapshot: OrderBookSnapshot) {
        if let (Some(best_bid), Some(best_ask)) = (snapshot.bids.first(), snapshot.asks.first()) {
            if best_bid.price >= best_ask.price {
                return;
            }
        }
        let ex = snapshot.exchange;
        let is_live = snapshot.source == FeedSource::LiveWs;
        let key = snapshot.key();
        if ex == ExchangeId::Astralx && is_live {
            // 两地各自维护序号，跨节点仅比较交易所时间。比较与替换须持有同一个分片写锁。
            match self.books.entry(key.clone()) {
                Entry::Occupied(mut entry) => {
                    let current = entry.get();
                    if current.source == FeedSource::LiveWs
                        && current.timestamp_ms >= snapshot.timestamp_ms
                    {
                        return;
                    }
                    entry.insert(Arc::new(snapshot));
                }
                Entry::Vacant(entry) => {
                    entry.insert(Arc::new(snapshot));
                }
            }
        } else {
            self.books.insert(key.clone(), Arc::new(snapshot));
        }
        *self.venue_counters.entry(ex).or_insert(0) += 1;
        if is_live {
            self.clear_feed_error(ex);
        }
        self.total_updates.fetch_add(1, Ordering::Relaxed);
        let _ = self.event_tx.send(MarketEvent::OrderBookUpdated(key));
    }

    pub fn update_funding(&self, tick: FundingRateTick) {
        let ex = tick.exchange;
        let key = (ex, tick.symbol.clone());
        self.funding.insert(key.clone(), Arc::new(tick));
        *self.venue_counters.entry(ex).or_insert(0) += 1;
        self.total_updates.fetch_add(1, Ordering::Relaxed);
        let _ = self
            .event_tx
            .send(MarketEvent::FundingUpdated(key.0, key.1));
    }

    pub fn get_book(
        &self,
        exchange: ExchangeId,
        symbol: &str,
        instrument: InstrumentType,
    ) -> Option<Arc<OrderBookSnapshot>> {
        let key = MarketKey::new(exchange, symbol, instrument);
        self.books.get(&key).map(|entry| Arc::clone(entry.value()))
    }

    pub fn get_funding(&self, exchange: ExchangeId, symbol: &str) -> Option<Arc<FundingRateTick>> {
        self.funding
            .get(&(exchange, symbol.to_string()))
            .map(|entry| Arc::clone(entry.value()))
    }

    /// 写入链上永续合约透明持仓量（OI）、预言机溢价与盘口冲击价格快照。
    pub fn update_onchain_telemetry(&self, telemetry: OnchainPerpTelemetry) {
        let key = (telemetry.exchange, telemetry.symbol.clone());
        self.onchain_metrics.insert(key, Arc::new(telemetry));
    }

    /// 读取指定链上交易对的最新持仓量与预言机溢价快照。
    pub fn get_onchain_telemetry(
        &self,
        exchange: ExchangeId,
        symbol: &str,
    ) -> Option<Arc<OnchainPerpTelemetry>> {
        self.onchain_metrics
            .get(&(exchange, symbol.to_string()))
            .map(|entry| Arc::clone(entry.value()))
    }

    /// 按指定参考毫秒时间戳查询主流现货盘口的 `1 USDC` 折合 `USDT` 汇率（无新鲜盘口时回退为 `1.0`）。
    pub fn usdc_to_usdt_rate_at(&self, now_ms: i64) -> Decimal {
        for ex in [ExchangeId::Binance, ExchangeId::Okx, ExchangeId::Bybit] {
            let Some(book) = self.get_book(ex, "USDC/USDT", InstrumentType::Spot) else {
                continue;
            };
            if now_ms.saturating_sub(book.timestamp_ms) > MAX_FRESH_FX_PEG_AGE_MS {
                continue;
            }
            if let Some(mid) = book.mid_price() {
                if mid >= MIN_RATIONAL_USDC_PEG && mid <= MAX_RATIONAL_USDC_PEG {
                    return mid;
                }
            }
        }
        Decimal::ONE
    }

    /// 返回当前主流现货盘口实测的 `1 USDC` 折合 `USDT` 汇率（无新鲜盘口时回退为 `1.0`）。
    pub fn usdc_to_usdt_rate(&self) -> Decimal {
        self.usdc_to_usdt_rate_at(Utc::now().timestamp_millis())
    }

    /// 按指定参考毫秒时间戳将交易所盘口原始计价单位折算为统一 `USDT` 计价乘数（Hyperliquid 统一币对底层以 `USDC` 结算，自动按实时 `USDC/USDT` 折算）。
    pub fn venue_quote_to_usdt_rate_at(
        &self,
        exchange: ExchangeId,
        symbol: &str,
        now_ms: i64,
    ) -> Decimal {
        if exchange == ExchangeId::Hyperliquid && symbol.ends_with("/USDT") {
            self.usdc_to_usdt_rate_at(now_ms)
        } else {
            Decimal::ONE
        }
    }

    /// 将指定交易所盘口原始计价单位折算为统一 `USDT` 计价乘数。
    pub fn venue_quote_to_usdt_rate(&self, exchange: ExchangeId, symbol: &str) -> Decimal {
        self.venue_quote_to_usdt_rate_at(exchange, symbol, Utc::now().timestamp_millis())
    }

    pub fn has_fresh_live_book(
        &self,
        exchange: ExchangeId,
        symbol: &str,
        instrument: InstrumentType,
        max_age_ms: i64,
    ) -> bool {
        let now = Utc::now().timestamp_millis();
        if let Some(book) = self.get_book(exchange, symbol, instrument) {
            book.source == FeedSource::LiveWs && (now - book.timestamp_ms) <= max_age_ms
        } else {
            false
        }
    }

    pub fn has_fresh_live_funding(
        &self,
        exchange: ExchangeId,
        symbol: &str,
        max_age_ms: i64,
    ) -> bool {
        let now = Utc::now().timestamp_millis();
        if let Some(tick) = self.get_funding(exchange, symbol) {
            tick.source == FeedSource::LiveWs && (now - tick.timestamp_ms) <= max_age_ms
        } else {
            false
        }
    }

    pub fn estimate_usd_price(&self, asset: &str) -> Option<Decimal> {
        if asset.eq_ignore_ascii_case("USDT") || asset.eq_ignore_ascii_case("USDC") {
            return Some(dec!(1));
        }
        let pair = format!("{}/USDT", asset.to_uppercase());
        for inst in [InstrumentType::Spot, InstrumentType::Perp] {
            for ex in ExchangeId::ALL {
                if let Some(book) = self.get_book(ex, &pair, inst) {
                    if let Some(mid) = book.mid_price() {
                        return Some(mid * self.venue_quote_to_usdt_rate(ex, &pair));
                    }
                }
            }
        }
        None
    }

    pub fn live_reference_mid(&self, symbol: &str) -> Option<Decimal> {
        let now = Utc::now().timestamp_millis();
        for ex in ExchangeId::ALL {
            if let Some(book) = self.get_book(ex, symbol, InstrumentType::Spot) {
                if book.source == FeedSource::LiveWs && (now - book.timestamp_ms) <= 30_000 {
                    if let Some(mid) = book.mid_price() {
                        return Some(mid);
                    }
                }
            }
        }
        None
    }

    pub fn quote_to_usd(&self, symbol: &str, quote_amount: Decimal) -> Decimal {
        let (_, quote) = split_symbol(symbol).unwrap_or(("", "USDT"));
        let quote_usd = self.estimate_usd_price(quote).unwrap_or(dec!(1));
        quote_amount * quote_usd
    }

    pub fn venue_health(&self, enabled_exchanges: &[ExchangeId]) -> Vec<VenueHealthSnapshot> {
        let now = Utc::now().timestamp_millis();
        ExchangeId::ALL
            .into_iter()
            .map(|ex| {
                let enabled = enabled_exchanges.contains(&ex);
                let mut live_count = 0usize;
                let mut sim_count = 0usize;
                let mut stale_count = 0usize;
                let mut min_age: Option<i64> = None;

                for entry in self.books.iter() {
                    if entry.key().exchange == ex {
                        let age = (now - entry.value().timestamp_ms).max(0);
                        min_age = Some(min_age.map_or(age, |prev| prev.min(age)));
                        if age > MAX_FRESH_BOOK_AGE_MS {
                            stale_count += 1;
                        }
                        match entry.value().source {
                            FeedSource::LiveWs => live_count += 1,
                            FeedSource::Simulated => sim_count += 1,
                        }
                    }
                }

                let funding_count = self.funding.iter().filter(|e| e.key().0 == ex).count();
                let total_messages = self
                    .venue_counters
                    .get(&ex)
                    .map(|v| *v.value())
                    .unwrap_or(0);
                let disconnect_count = self
                    .venue_disconnects
                    .get(&ex)
                    .map(|v| *v.value())
                    .unwrap_or(0);
                let last_error = self.venue_errors.get(&ex).map(|e| e.value().1.clone());
                let is_auth_err = last_error.as_deref().is_some_and(|msg| {
                    msg.contains("401") || msg.contains("403") || msg.contains("Unauthorized")
                });

                let status = if !enabled {
                    "DISABLED".to_string()
                } else if live_count > 0 && min_age.unwrap_or(99_999) < MAX_FRESH_BOOK_AGE_MS {
                    "LIVE_WS".to_string()
                } else if sim_count > 0 && min_age.unwrap_or(99_999) < MAX_FRESH_BOOK_AGE_MS {
                    "FALLBACK_SIM".to_string()
                } else if is_auth_err {
                    "AUTH_REQUIRED".to_string()
                } else if live_count > 0 {
                    "STALE_FEED".to_string()
                } else if disconnect_count > 0 {
                    "DISCONNECTED".to_string()
                } else {
                    "CONNECTING".to_string()
                };

                VenueHealthSnapshot {
                    exchange: ex,
                    enabled,
                    status,
                    live_pairs_count: live_count,
                    simulated_pairs_count: sim_count,
                    total_messages,
                    last_message_age_ms: min_age,
                    funding_pairs_count: funding_count,
                    stale_pairs_count: stale_count,
                    disconnect_count,
                    last_error,
                }
            })
            .collect()
    }

    pub fn all_books(&self) -> Vec<OrderBookSnapshot> {
        let mut out: Vec<OrderBookSnapshot> = self
            .books
            .iter()
            .map(|entry| (**entry.value()).clone())
            .collect();
        out.sort_by(|a, b| {
            a.symbol
                .cmp(&b.symbol)
                .then_with(|| a.exchange.cmp(&b.exchange))
                .then_with(|| (a.instrument as u8).cmp(&(b.instrument as u8)))
        });
        out
    }

    pub fn all_funding(&self) -> Vec<FundingRateTick> {
        let mut out: Vec<FundingRateTick> = self
            .funding
            .iter()
            .map(|entry| (**entry.value()).clone())
            .collect();
        out.sort_by(|a, b| {
            a.symbol
                .cmp(&b.symbol)
                .then_with(|| a.exchange.cmp(&b.exchange))
        });
        out
    }

    pub fn total_updates(&self) -> u64 {
        self.total_updates.load(Ordering::Relaxed)
    }
}
