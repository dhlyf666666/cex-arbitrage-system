use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use chrono::Utc;
use dashmap::DashMap;
use rust_decimal::Decimal;
use rust_decimal_macros::dec;
use tokio::sync::broadcast;

use crate::types::{
    split_symbol, ExchangeId, FeedSource, FundingRateTick, InstrumentType, MarketEvent, MarketKey,
    OrderBookSnapshot,
};

#[derive(Clone)]
pub struct MarketStore {
    books: Arc<DashMap<MarketKey, Arc<OrderBookSnapshot>>>,
    funding: Arc<DashMap<(ExchangeId, String), Arc<FundingRateTick>>>,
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
            event_tx,
            total_updates: Arc::new(AtomicU64::new(0)),
        }
    }

    pub fn subscribe(&self) -> broadcast::Receiver<MarketEvent> {
        self.event_tx.subscribe()
    }

    pub fn update_book(&self, snapshot: OrderBookSnapshot) {
        let key = snapshot.key();
        self.books.insert(key.clone(), Arc::new(snapshot));
        self.total_updates.fetch_add(1, Ordering::Relaxed);
        let _ = self.event_tx.send(MarketEvent::OrderBookUpdated(key));
    }

    pub fn update_funding(&self, tick: FundingRateTick) {
        let key = (tick.exchange, tick.symbol.clone());
        self.funding.insert(key.clone(), Arc::new(tick));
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

    /// Returns a best-effort USD price for any asset (`USDT` = 1.0, `BTC` from `BTC/USDT`, etc.)
    pub fn estimate_usd_price(&self, asset: &str) -> Option<Decimal> {
        if asset.eq_ignore_ascii_case("USDT") || asset.eq_ignore_ascii_case("USDC") {
            return Some(dec!(1));
        }
        let pair = format!("{}/USDT", asset.to_uppercase());
        for ex in ExchangeId::ALL {
            if let Some(book) = self.get_book(ex, &pair, InstrumentType::Spot) {
                if let Some(mid) = book.mid_price() {
                    return Some(mid);
                }
            }
        }
        None
    }

    /// Returns best-effort live reference mid-price for a symbol from any live WS book.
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

    /// Converts quote notional value into USD using current market prices.
    pub fn quote_to_usd(&self, symbol: &str, quote_amount: Decimal) -> Decimal {
        let (_, quote) = split_symbol(symbol).unwrap_or(("", "USDT"));
        let quote_usd = self.estimate_usd_price(quote).unwrap_or(dec!(1));
        quote_amount * quote_usd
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
