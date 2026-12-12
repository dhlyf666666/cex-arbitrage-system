mod realized;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use chrono::{SecondsFormat, Utc};
use parking_lot::RwLock;
use reqwest::Client;
use rust_decimal::Decimal;
use rust_decimal_macros::dec;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::execution::hyperliquid_signer::{normalize_eth_address, HyperliquidEip712Signer};
use crate::execution::live::{
    extract_exchange_api_error, hotcoin_percent_encode, parse_json_decimal, sign_astralx_query,
    sign_binance_query, sign_bybit_v5_request, sign_hotcoin_v2, sign_okx_request,
    WalletBalanceQuery,
};
use crate::persistence::RelationalStore;
use crate::types::{
    to_exchange_symbol, ExchangeAccountLedgerStatus, ExchangeClosedPosition, ExchangeId,
    ExchangeLedgerSnapshot, ExchangeSyncedOrder, ExchangeSyncedPosition, ExchangeSyncedTrade,
    InstrumentType, Side,
};

pub(super) const LEDGER_RECV_WINDOW_MS: u64 = 10_000;
const PER_ACCOUNT_ORDERS_CAP: usize = 120;
const PER_ACCOUNT_TRADES_CAP: usize = 150;
const PER_ACCOUNT_CLOSED_POSITIONS_CAP: usize = 80;
const MAX_BINANCE_ACTIVE_PERP_SYMBOLS: usize = 8;
const MAX_BINANCE_ACTIVE_SPOT_SYMBOLS: usize = 4;
const HL_HISTORICAL_ORDERS_FETCH_CAP: usize = 80;
const HL_USER_FILLS_FETCH_CAP: usize = 100;

/// WebSocket 实时快照帧中附带的最近委托订单条数上限。
pub const WS_LEDGER_ORDERS_CAP: usize = 60;
/// WebSocket 实时快照帧中附带的最近成交明细条数上限。
pub const WS_LEDGER_TRADES_CAP: usize = 60;
/// 完整 REST 账本接口返回的最近委托订单条数上限。
pub const REST_LEDGER_ORDERS_CAP: usize = 200;
/// 完整 REST 账本接口返回的最近成交明细条数上限。
pub const REST_LEDGER_TRADES_CAP: usize = 250;

/// 单次交易所账户订单、成交与仓位拉取请求上下文。
pub struct ExchangeLedgerQuery<'a> {
    pub account_id: &'a str,
    pub wallet: WalletBalanceQuery<'a>,
    pub hint_symbols: &'a [String],
    pub spot_assets: &'a [String],
}

/// 单次交易所账户订单、成交与仓位拉取结果。
#[derive(Debug, Clone)]
pub struct AccountLedgerPullResult {
    pub account_id: String,
    pub exchange: ExchangeId,
    pub synced_at_ms: i64,
    pub sync_ok: bool,
    pub error_message: Option<String>,
    pub positions: Vec<ExchangeSyncedPosition>,
    pub orders: Vec<ExchangeSyncedOrder>,
    pub trades: Vec<ExchangeSyncedTrade>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PersistedAccountLedger {
    #[serde(default)]
    settlement: Option<realized::Settlement>,
    status: ExchangeAccountLedgerStatus,
    positions: Vec<ExchangeSyncedPosition>,
    #[serde(default)]
    closed_positions: Vec<ExchangeClosedPosition>,
    orders: Vec<ExchangeSyncedOrder>,
    trades: Vec<ExchangeSyncedTrade>,
}

/// 维护各交易所账户已同步的真实委托订单、成交明细与合约仓位内存状态并落库持久化。
#[derive(Clone, Default)]
pub struct ExchangeLedgerStore {
    settled: Arc<RwLock<(i64, Option<crate::types::RealizedLedgerPnl>)>>,
    accounts: Arc<RwLock<HashMap<String, PersistedAccountLedger>>>,
    db: Option<RelationalStore>,
}

impl ExchangeLedgerStore {
    /// 创建带关系型持久化后端的交易所账本存储，并在启动时自动恢复历史已同步的订单、成交与仓位。
    pub fn new_with_db(db: Option<RelationalStore>) -> Self {
        let store = Self {
            settled: Arc::default(),
            accounts: Arc::new(RwLock::new(HashMap::new())),
            db,
        };
        if let Some(ref rel) = store.db {
            if let Ok(rows) = rel.load_exchange_ledgers_json() {
                let mut guard = store.accounts.write();
                for raw in rows {
                    if let Ok(entry) = serde_json::from_str::<PersistedAccountLedger>(&raw) {
                        guard.insert(entry.status.account_id.clone(), entry);
                    }
                }
            }
        }
        store
    }

    /// 归并单个账户的最新拉取结果：成功时权威替换在途仓位并按唯一键合并委托与成交历史；失败时保留历史明细并记录告警原因。
    pub fn ingest_account_pull(&self, pull: AccountLedgerPullResult) {
        self.ingest_with_settlement(pull, None);
    }

    /// 同步保存账户账本与当次完整的结算结果，失败时保留上次的回补起点。
    fn ingest_with_settlement(
        &self,
        pull: AccountLedgerPullResult,
        settlement: Option<realized::Settlement>,
    ) {
        let mut guard = self.accounts.write();
        let mut entry = if pull.sync_ok {
            Self::merge_successful_pull(guard.get(&pull.account_id), pull)
        } else {
            Self::record_failed_pull(guard.get(&pull.account_id), pull)
        };
        if let Some(next) = settlement {
            if entry.settlement.as_ref().is_none_or(|last| last.through_ms < next.through_ms) {
                entry.settlement = Some(next);
            }
        }
        if let Some(ref rel) = self.db {
            let saved = serde_json::to_string(&entry)
                .map_err(anyhow::Error::from)
                .and_then(|raw| {
                    rel.upsert_exchange_ledger_json(
                        &entry.status.account_id,
                        entry.status.exchange.as_str(),
                        entry.status.last_synced_at_ms,
                        &raw,
                    )
                });
            if saved.is_err() {
                tracing::warn!(exchange = %entry.status.exchange, "账本保存失败，暂停发布本批结算");
                entry.settlement = guard.get(&entry.status.account_id).and_then(|old| old.settlement.clone());
            }
        }
        guard.insert(entry.status.account_id.clone(), entry);
    }

    fn merge_successful_pull(
        prev: Option<&PersistedAccountLedger>,
        pull: AccountLedgerPullResult,
    ) -> PersistedAccountLedger {
        let mut order_map: HashMap<String, ExchangeSyncedOrder> = HashMap::new();
        if let Some(old) = prev {
            for ord in &old.orders {
                if !is_open_order_status(&ord.status) {
                    order_map.insert(ord.uid.clone(), ord.clone());
                }
            }
        }
        for ord in pull.orders {
            order_map.insert(ord.uid.clone(), ord);
        }
        let mut orders: Vec<ExchangeSyncedOrder> = order_map.into_values().collect();
        orders.sort_by(|a, b| {
            is_open_order_status(&b.status)
                .cmp(&is_open_order_status(&a.status))
                .then_with(|| b.updated_at_ms.cmp(&a.updated_at_ms))
        });
        orders.truncate(PER_ACCOUNT_ORDERS_CAP);

        let mut trade_map: HashMap<String, ExchangeSyncedTrade> = HashMap::new();
        if let Some(old) = prev {
            for tr in &old.trades {
                trade_map.insert(tr.uid.clone(), tr.clone());
            }
        }
        for tr in pull.trades {
            trade_map.insert(tr.uid.clone(), tr);
        }
        let mut trades: Vec<ExchangeSyncedTrade> = trade_map.into_values().collect();
        trades.sort_by_key(|a| std::cmp::Reverse(a.timestamp_ms));
        trades.truncate(PER_ACCOUNT_TRADES_CAP);

        let open_orders_count = orders.iter().filter(|o| is_open_order_status(&o.status)).count();
        let closed_positions = Self::merge_closed_positions_from_diff(
            prev,
            &pull.positions,
            &trades,
            pull.synced_at_ms,
        );
        let status = ExchangeAccountLedgerStatus {
            account_id: pull.account_id,
            exchange: pull.exchange,
            last_synced_at_ms: pull.synced_at_ms,
            sync_ok: true,
            open_orders_count,
            synced_orders_count: orders.len(),
            synced_trades_count: trades.len(),
            open_positions_count: pull.positions.len(),
            error_message: None,
        };
        PersistedAccountLedger {
            settlement: prev.and_then(|old| old.settlement.clone()),
            status,
            positions: pull.positions,
            closed_positions,
            orders,
            trades,
        }
    }

    fn merge_closed_positions_from_diff(
        prev: Option<&PersistedAccountLedger>,
        current_positions: &[ExchangeSyncedPosition],
        merged_trades: &[ExchangeSyncedTrade],
        synced_at_ms: i64,
    ) -> Vec<ExchangeClosedPosition> {
        let mut closed_map: HashMap<String, ExchangeClosedPosition> = HashMap::new();
        if let Some(old) = prev {
            for cp in &old.closed_positions {
                closed_map.insert(cp.uid.clone(), cp.clone());
            }
            for old_pos in &old.positions {
                let still_open = current_positions.iter().any(|cur| {
                    cur.symbol == old_pos.symbol
                        && cur.direction.eq_ignore_ascii_case(&old_pos.direction)
                });
                if still_open {
                    continue;
                }
                let close_side = if old_pos.direction.eq_ignore_ascii_case("LONG") {
                    Side::Sell
                } else {
                    Side::Buy
                };
                let matched_fill = merged_trades.iter().find(|t| {
                    t.symbol == old_pos.symbol
                        && t.side == close_side
                        && t.timestamp_ms >= old_pos.updated_at_ms.saturating_sub(120_000)
                });
                let exit_px = matched_fill.map_or(old_pos.mark_price, |t| t.price);
                let realized_pnl = matched_fill
                    .filter(|t| !t.realized_pnl_usd.is_zero())
                    .map_or(old_pos.unrealized_pnl_usd, |t| t.realized_pnl_usd);
                let closed_ms = matched_fill.map_or(synced_at_ms, |t| t.timestamp_ms.max(synced_at_ms));
                let uid = format!(
                    "{}:{}:{}:{}:{}",
                    old_pos.account_id,
                    old_pos.exchange.as_str(),
                    old_pos.symbol,
                    old_pos.direction,
                    closed_ms / 1000
                );
                closed_map.entry(uid.clone()).or_insert(ExchangeClosedPosition {
                    uid,
                    account_id: old_pos.account_id.clone(),
                    exchange: old_pos.exchange,
                    symbol: old_pos.symbol.clone(),
                    instrument: old_pos.instrument,
                    direction: old_pos.direction.clone(),
                    closed_qty: old_pos.quantity,
                    notional_usd: old_pos.notional_usd,
                    entry_price: old_pos.entry_price,
                    exit_price: exit_px,
                    realized_pnl_usd: realized_pnl,
                    cumulative_funding_usd: old_pos.cumulative_funding_usd,
                    close_reason: "交易所平仓同步归档".to_string(),
                    opened_at_ms: old_pos.updated_at_ms,
                    closed_at_ms: closed_ms,
                });
            }
        }
        let mut out: Vec<ExchangeClosedPosition> = closed_map.into_values().collect();
        out.sort_by_key(|a| std::cmp::Reverse(a.closed_at_ms));
        out.truncate(PER_ACCOUNT_CLOSED_POSITIONS_CAP);
        out
    }

    fn record_failed_pull(
        prev: Option<&PersistedAccountLedger>,
        pull: AccountLedgerPullResult,
    ) -> PersistedAccountLedger {
        if let Some(old) = prev {
            let mut cloned = old.clone();
            cloned.status.last_synced_at_ms = pull.synced_at_ms;
            cloned.status.sync_ok = false;
            cloned.status.error_message = pull.error_message;
            return cloned;
        }
        PersistedAccountLedger {
            settlement: None,
            status: ExchangeAccountLedgerStatus {
                account_id: pull.account_id,
                exchange: pull.exchange,
                last_synced_at_ms: pull.synced_at_ms,
                sync_ok: false,
                open_orders_count: 0,
                synced_orders_count: 0,
                synced_trades_count: 0,
                open_positions_count: 0,
                error_message: pull.error_message,
            },
            positions: Vec::new(),
            closed_positions: Vec::new(),
            orders: Vec::new(),
            trades: Vec::new(),
        }
    }

    /// 在管理台执行手动单笔平仓或一键止损全平时，立即从内存移除对应在途仓位并写入已平仓历史归档。
    pub fn archive_manual_closed_positions(
        &self,
        exchange: ExchangeId,
        target_symbol: Option<&str>,
        reason: &str,
    ) -> Vec<ExchangeClosedPosition> {
        let now_ms = Utc::now().timestamp_millis();
        let mut archived = Vec::new();
        let mut guard = self.accounts.write();
        for entry in guard.values_mut() {
            if entry.status.exchange != exchange {
                continue;
            }
            let mut remaining = Vec::with_capacity(entry.positions.len());
            for pos in entry.positions.drain(..) {
                let matched = target_symbol
                    .is_none_or(|sym| pos.symbol.eq_ignore_ascii_case(sym.trim()));
                if matched {
                    let rec = ExchangeClosedPosition {
                        uid: format!(
                            "{}:{}:{}:{}:{}",
                            pos.account_id,
                            pos.exchange.as_str(),
                            pos.symbol,
                            pos.direction,
                            now_ms / 1000
                        ),
                        account_id: pos.account_id,
                        exchange: pos.exchange,
                        symbol: pos.symbol,
                        instrument: pos.instrument,
                        direction: pos.direction,
                        closed_qty: pos.quantity,
                        notional_usd: pos.notional_usd,
                        entry_price: pos.entry_price,
                        exit_price: pos.mark_price,
                        realized_pnl_usd: pos.unrealized_pnl_usd,
                        cumulative_funding_usd: pos.cumulative_funding_usd,
                        close_reason: reason.to_string(),
                        opened_at_ms: pos.updated_at_ms,
                        closed_at_ms: now_ms,
                    };
                    archived.push(rec.clone());
                    entry.closed_positions.insert(0, rec);
                    entry.closed_positions.truncate(PER_ACCOUNT_CLOSED_POSITIONS_CAP);
                } else {
                    remaining.push(pos);
                }
            }
            entry.positions = remaining;
            entry.status.open_positions_count = entry.positions.len();
            if let Some(ref rel) = self.db {
                if let Ok(raw) = serde_json::to_string(entry) {
                    let _ = rel.upsert_exchange_ledger_json(
                        &entry.status.account_id,
                        entry.status.exchange.as_str(),
                        now_ms,
                        &raw,
                    );
                }
            }
        }
        archived
    }

    /// 清理已停用或已删除账户的账本快照，防止残留过期仓位与挂单。
    pub fn retain_active_accounts(&self, active_ids: &HashSet<String>) {
        let removed_ids: Vec<String> = {
            let mut guard = self.accounts.write();
            let stale: Vec<String> = guard
                .keys()
                .filter(|k| !active_ids.contains(*k))
                .cloned()
                .collect();
            for id in &stale {
                guard.remove(id);
            }
            stale
        };
        if !removed_ids.is_empty() {
            self.settled.write().1 = None;
        }
        if let Some(ref rel) = self.db {
            for id in removed_ids {
                let _ = rel.delete_exchange_ledger(&id);
            }
        }
    }

    /// 清空全部内存账本缓存。
    pub fn clear_all(&self) {
        self.accounts.write().clear();
        *self.settled.write() = Default::default();
    }

    /// 返回指定账户已知的历史活跃币对集合，用于下轮按需定向增量拉取 Binance 订单与成交。
    pub fn known_symbols_for_account(&self, account_id: &str) -> Vec<String> {
        let guard = self.accounts.read();
        let Some(entry) = guard.get(account_id) else {
            return Vec::new();
        };
        let mut syms = Vec::new();
        for p in &entry.positions {
            if !syms.contains(&p.symbol) {
                syms.push(p.symbol.clone());
            }
        }
        for o in entry.orders.iter().take(20) {
            if !syms.contains(&o.symbol) {
                syms.push(o.symbol.clone());
            }
        }
        syms
    }

    /// 汇总指定交易所当前所有实盘账户的带符号永续净持仓量（多头为正、空头为负），用于同步驱动风控总敞口与钱包视图。
    pub fn signed_perp_positions_by_exchange(
        &self,
        exchange: ExchangeId,
    ) -> HashMap<String, Decimal> {
        let guard = self.accounts.read();
        let mut out = HashMap::new();
        for entry in guard.values() {
            if entry.status.exchange != exchange {
                continue;
            }
            for pos in &entry.positions {
                let signed = if pos.direction.eq_ignore_ascii_case("SHORT") {
                    -pos.quantity
                } else {
                    pos.quantity
                };
                *out.entry(pos.symbol.clone()).or_insert(Decimal::ZERO) += signed;
            }
        }
        out
    }

    /// 判断指定实盘账户在给定永续合约币对上是否仍存在未平持仓或未成交活跃挂单。
    pub fn account_has_active_perp_exposure(&self, account_id: &str, symbol: &str) -> bool {
        let guard = self.accounts.read();
        let Some(entry) = guard.get(account_id) else {
            return false;
        };
        let has_pos = entry
            .positions
            .iter()
            .any(|p| p.symbol == symbol && !p.quantity.is_zero());
        let has_open_ord = entry.orders.iter().any(|o| {
            o.instrument == InstrumentType::Perp
                && o.symbol == symbol
                && is_open_order_status(&o.status)
        });
        has_pos || has_open_ord
    }

    /// 同一读锁下提取关联所需的完整持仓与平仓记录，避免订单分页截断平仓证据。
    pub(crate) fn position_evidence(&self) -> ExchangeLedgerSnapshot {
        let accounts = self.accounts.read();
        let mut evidence = ExchangeLedgerSnapshot::default();
        for entry in accounts.values() {
            evidence.account_statuses.push(entry.status.clone());
            evidence.positions.extend_from_slice(&entry.positions);
            evidence.closed_positions.extend_from_slice(&entry.closed_positions);
        }
        evidence
    }

    /// 生成跨交易所聚合的委托订单、成交明细与实时仓位快照。
    pub fn snapshot(&self, max_orders: usize, max_trades: usize) -> ExchangeLedgerSnapshot {
        let guard = self.accounts.read();
        let mut statuses = Vec::with_capacity(guard.len());
        let mut positions = Vec::new();
        let mut closed_positions = Vec::new();
        let mut orders = Vec::new();
        let mut trades = Vec::new();
        let mut last_synced_at_ms = 0i64;

        for entry in guard.values() {
            last_synced_at_ms = last_synced_at_ms.max(entry.status.last_synced_at_ms);
            statuses.push(entry.status.clone());
            positions.extend(entry.positions.iter().cloned());
            closed_positions.extend(entry.closed_positions.iter().cloned());
            orders.extend(entry.orders.iter().cloned());
            trades.extend(entry.trades.iter().cloned());
        }

        statuses.sort_by(|a, b| a.account_id.cmp(&b.account_id));
        positions.sort_by_key(|a| std::cmp::Reverse(a.notional_usd));
        closed_positions.sort_by_key(|a| std::cmp::Reverse(a.closed_at_ms));
        orders.sort_by(|a, b| {
            is_open_order_status(&b.status)
                .cmp(&is_open_order_status(&a.status))
                .then_with(|| b.updated_at_ms.cmp(&a.updated_at_ms))
        });
        trades.sort_by_key(|a| std::cmp::Reverse(a.timestamp_ms));

        let open_orders_count = orders.iter().filter(|o| is_open_order_status(&o.status)).count();
        let total_orders_count = orders.len();
        let total_trades_count = trades.len();
        let open_positions_count = positions.len();
        let total_position_notional_usd = positions
            .iter()
            .fold(Decimal::ZERO, |acc, p| acc + p.notional_usd)
            .round_dp(2);
        let total_unrealized_pnl_usd = positions
            .iter()
            .fold(Decimal::ZERO, |acc, p| acc + p.unrealized_pnl_usd)
            .round_dp(4);
        let total_realized_pnl_usd = trades
            .iter()
            .fold(Decimal::ZERO, |acc, t| acc + t.realized_pnl_usd)
            .round_dp(4);
        let total_fees_usd = trades
            .iter()
            .fold(Decimal::ZERO, |acc, t| acc + t.fee)
            .round_dp(4);

        orders.truncate(max_orders);
        trades.truncate(max_trades);
        closed_positions.truncate(max_orders);

        ExchangeLedgerSnapshot {
            realized_pnl: self.settled.read().1.clone(),
            last_synced_at_ms,
            open_orders_count,
            total_orders_count,
            total_trades_count,
            open_positions_count,
            total_position_notional_usd,
            total_unrealized_pnl_usd,
            total_realized_pnl_usd,
            total_fees_usd,
            account_statuses: statuses,
            positions,
            closed_positions,
            orders,
            trades,
        }
    }
}

/// 判断委托单状态是否仍处于挂单活跃态。
pub fn is_open_order_status(status: &str) -> bool {
    matches!(status, "OPEN" | "NEW" | "PARTIALLY_FILLED" | "LIVE")
}

/// 将各交易所原生合约或现货符号规范化为平台统一的 `BASE/QUOTE` 大写格式。
pub fn normalize_exchange_symbol(raw: &str, default_quote: &str) -> String {
    let up = raw.trim().to_uppercase();
    if up.is_empty() {
        return String::new();
    }
    if up.contains('/') {
        return up;
    }
    if up.contains('-') || up.contains('_') {
        let sep = if up.contains('-') { '-' } else { '_' };
        let parts: Vec<&str> = up.split(sep).filter(|s| !s.is_empty()).collect();
        if parts.len() >= 2 {
            return format!("{}/{}", parts[0], parts[1]);
        }
    }
    for quote in ["FDUSD", "USDT", "USDC", "BUSD", "BTC", "ETH", "BNB"] {
        if up.len() > quote.len() && up.ends_with(quote) {
            return format!("{}/{}", &up[..up.len() - quote.len()], quote);
        }
    }
    format!("{}/{}", up, default_quote.trim().to_uppercase())
}

fn parse_json_i64(val: Option<&Value>) -> i64 {
    let Some(v) = val else {
        return 0;
    };
    v.as_i64()
        .or_else(|| v.as_u64().map(|n| n as i64))
        .or_else(|| v.as_str()?.trim().parse::<i64>().ok())
        .unwrap_or(0)
}

fn parse_json_id_str(val: Option<&Value>) -> String {
    let Some(v) = val else {
        return String::new();
    };
    if let Some(s) = v.as_str() {
        return s.trim().to_string();
    }
    if let Some(n) = v.as_i64() {
        return n.to_string();
    }
    if let Some(n) = v.as_u64() {
        return n.to_string();
    }
    String::new()
}

/// 拉取单个实盘或测试网账户在目标交易所的真实委托订单、成交明细与合约仓位。
pub async fn fetch_account_exchange_ledger(
    client: &Client,
    query: &ExchangeLedgerQuery<'_>,
) -> AccountLedgerPullResult {
    let now_ms = Utc::now().timestamp_millis();
    let res = match query.wallet.exchange {
        ExchangeId::Binance => pull_binance_account_ledger(client, query).await,
        ExchangeId::Hyperliquid => pull_hyperliquid_account_ledger(client, query).await,
        ExchangeId::Okx => pull_okx_account_ledger(client, query).await,
        ExchangeId::Bybit => pull_bybit_account_ledger(client, query).await,
        ExchangeId::Astralx => pull_astralx_account_ledger(client, query).await,
        ExchangeId::Hotcoin => pull_hotcoin_account_ledger(client, query).await,
    };
    match res {
        Ok((positions, orders, trades)) => AccountLedgerPullResult {
            account_id: query.account_id.to_string(),
            exchange: query.wallet.exchange,
            synced_at_ms: now_ms,
            sync_ok: true,
            error_message: None,
            positions,
            orders,
            trades,
        },
        Err(err) => AccountLedgerPullResult {
            account_id: query.account_id.to_string(),
            exchange: query.wallet.exchange,
            synced_at_ms: now_ms,
            sync_ok: false,
            error_message: Some(err.to_string()),
            positions: Vec::new(),
            orders: Vec::new(),
            trades: Vec::new(),
        },
    }
}

// ======================= 1. Hyperliquid L1 订单 / 成交 / 仓位同步 =======================

/// 为账户仓位及结算流水选取一致的网络和地址。
fn hyperliquid_info_target(q: &ExchangeLedgerQuery<'_>) -> anyhow::Result<(String, String)> {
    let base = if q.wallet.is_testnet {
        "https://api.hyperliquid-testnet.xyz"
    } else {
        "https://api.hyperliquid.xyz"
    };
    let user_addr = if !q.wallet.api_key.trim().is_empty() {
        normalize_eth_address(q.wallet.api_key.trim())?
    } else {
        HyperliquidEip712Signer::from_private_key_hex(q.wallet.api_secret.trim())?
            .address_hex()
            .to_string()
    };
    let info_url = format!("{}/info", base);

    Ok((info_url, user_addr))
}

async fn pull_hyperliquid_account_ledger(
    client: &Client,
    q: &ExchangeLedgerQuery<'_>,
) -> anyhow::Result<(
    Vec<ExchangeSyncedPosition>,
    Vec<ExchangeSyncedOrder>,
    Vec<ExchangeSyncedTrade>,
)> {
    let (info_url, user_addr) = hyperliquid_info_target(q)?;
    let (state_res, open_res, hist_res, fills_res) = tokio::join!(
        post_hl_info(client, &info_url, json!({ "type": "clearinghouseState", "user": user_addr })),
        post_hl_info(client, &info_url, json!({ "type": "frontendOpenOrders", "user": user_addr })),
        post_hl_info(client, &info_url, json!({ "type": "historicalOrders", "user": user_addr })),
        post_hl_info(client, &info_url, json!({ "type": "userFills", "user": user_addr })),
    );

    let state_json = state_res?;
    let positions = parse_hyperliquid_positions(q.account_id, &state_json);

    let mut order_map: HashMap<String, ExchangeSyncedOrder> = HashMap::new();
    if let Ok(hist_json) = hist_res {
        for ord in parse_hyperliquid_historical_orders(q.account_id, &hist_json) {
            order_map.insert(ord.uid.clone(), ord);
        }
    }
    if let Ok(open_json) = open_res {
        let live_opens = parse_hyperliquid_open_orders(q.account_id, &open_json);
        let live_open_uids: std::collections::HashSet<String> =
            live_opens.iter().map(|o| o.uid.clone()).collect();
        for ord in order_map.values_mut() {
            if is_open_order_status(&ord.status) && !live_open_uids.contains(&ord.uid) {
                ord.status = "CANCELED".to_string();
            }
        }
        for ord in live_opens {
            order_map.insert(ord.uid.clone(), ord);
        }
    }
    let orders: Vec<ExchangeSyncedOrder> = order_map.into_values().collect();
    let trades = match fills_res {
        Ok(fills_json) => parse_hyperliquid_user_fills(q.account_id, &fills_json),
        Err(_) => Vec::new(),
    };
    Ok((positions, orders, trades))
}

pub(super) async fn post_hl_info(client: &Client, info_url: &str, body: Value) -> anyhow::Result<Value> {
    let resp = client.post(info_url).json(&body).send().await?;
    let status = resp.status();
    let txt = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        let (_, msg) = extract_exchange_api_error(status, &txt);
        anyhow::bail!("Hyperliquid /info failed: {}", msg);
    }
    Ok(serde_json::from_str(&txt)?)
}

fn classify_hyperliquid_coin(raw_coin: &str) -> (String, InstrumentType) {
    let trimmed = raw_coin.trim();
    if trimmed.contains('/') || trimmed.starts_with('@') {
        let sym = if trimmed.contains('/') {
            trimmed.to_uppercase()
        } else {
            format!("{}/USDC", trimmed.to_uppercase())
        };
        (sym, InstrumentType::Spot)
    } else {
        (format!("{}/USDT", trimmed.to_uppercase()), InstrumentType::Perp)
    }
}

/// 解析 Hyperliquid `clearinghouseState.assetPositions` 实时永续合约仓位。
pub fn parse_hyperliquid_positions(
    account_id: &str,
    clearinghouse: &Value,
) -> Vec<ExchangeSyncedPosition> {
    let Some(arr) = clearinghouse.get("assetPositions").and_then(Value::as_array) else {
        return Vec::new();
    };
    let now_ms = parse_json_i64(clearinghouse.get("time")).max(Utc::now().timestamp_millis());
    let mut out = Vec::new();
    for item in arr {
        let pos = item.get("position").unwrap_or(item);
        let szi = parse_json_decimal(pos.get("szi"));
        if szi.abs() <= dec!(0.0000001) {
            continue;
        }
        let Some(coin) = pos.get("coin").and_then(Value::as_str) else {
            continue;
        };
        let (symbol, _) = classify_hyperliquid_coin(coin);
        let qty = szi.abs();
        let direction = if szi > Decimal::ZERO { "LONG" } else { "SHORT" }.to_string();
        let entry_px = parse_json_decimal(pos.get("entryPx"));
        let pos_val = parse_json_decimal(pos.get("positionValue")).abs();
        let mark_px = if qty > Decimal::ZERO && pos_val > Decimal::ZERO {
            (pos_val / qty).round_dp(6)
        } else {
            entry_px
        };
        let liq_raw = parse_json_decimal(pos.get("liquidationPx"));
        let lev_obj = pos.get("leverage");
        let leverage = parse_json_decimal(lev_obj.and_then(|l| l.get("value"))).max(Decimal::ONE);
        let margin_mode = lev_obj
            .and_then(|l| l.get("type"))
            .and_then(Value::as_str)
            .unwrap_or("cross")
            .to_lowercase();
        let paid_since_open =
            parse_json_decimal(pos.get("cumFunding").and_then(|f| f.get("sinceOpen")));
        out.push(ExchangeSyncedPosition {
            uid: format!("{}:hyperliquid:{}:{}", account_id, symbol, direction),
            account_id: account_id.to_string(),
            exchange: ExchangeId::Hyperliquid,
            symbol,
            instrument: InstrumentType::Perp,
            direction,
            quantity: qty,
            notional_usd: pos_val.round_dp(4),
            entry_price: entry_px,
            mark_price: mark_px,
            liquidation_price: (liq_raw > Decimal::ZERO).then_some(liq_raw),
            unrealized_pnl_usd: parse_json_decimal(pos.get("unrealizedPnl")).round_dp(4),
            cumulative_funding_usd: (-paid_since_open).round_dp(4),
            leverage,
            margin_mode,
            margin_used_usd: parse_json_decimal(pos.get("marginUsed")).round_dp(4),
            updated_at_ms: now_ms,
        });
    }
    out
}

/// 解析 Hyperliquid `frontendOpenOrders` 当前活跃挂单列表。
pub fn parse_hyperliquid_open_orders(account_id: &str, arr: &Value) -> Vec<ExchangeSyncedOrder> {
    let Some(items) = arr.as_array() else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|o| parse_single_hl_order_node(account_id, o, "OPEN", None))
        .collect()
}

/// 解析 Hyperliquid `historicalOrders` 历史委托单（按同一 `uid` 保留最新终态事件，防止早期 `open` 状态覆盖后续撤单/成交状态）。
pub fn parse_hyperliquid_historical_orders(
    account_id: &str,
    arr: &Value,
) -> Vec<ExchangeSyncedOrder> {
    let Some(items) = arr.as_array() else {
        return Vec::new();
    };
    let mut latest_by_uid: HashMap<String, ExchangeSyncedOrder> = HashMap::new();
    for wrap in items {
        let ord = wrap.get("order").unwrap_or(wrap);
        let raw_st = wrap.get("status").and_then(Value::as_str).unwrap_or("filled");
        let norm_st = normalize_hl_order_status(raw_st);
        let st_ts = parse_json_i64(wrap.get("statusTimestamp"));
        let Some(parsed) =
            parse_single_hl_order_node(account_id, ord, norm_st, (st_ts > 0).then_some(st_ts))
        else {
            continue;
        };
        let replace = match latest_by_uid.get(&parsed.uid) {
            None => true,
            Some(prev) => {
                let prev_terminal = !is_open_order_status(&prev.status);
                let new_terminal = !is_open_order_status(&parsed.status);
                (parsed.updated_at_ms > prev.updated_at_ms && (new_terminal || !prev_terminal))
                    || (new_terminal && !prev_terminal)
            }
        };
        if replace {
            latest_by_uid.insert(parsed.uid.clone(), parsed);
        }
    }
    let mut deduped: Vec<ExchangeSyncedOrder> = latest_by_uid.into_values().collect();
    deduped.sort_by_key(|o| std::cmp::Reverse(o.updated_at_ms));
    deduped.truncate(HL_HISTORICAL_ORDERS_FETCH_CAP);
    deduped
}

fn normalize_hl_order_status(raw: &str) -> &'static str {
    let lower = raw.trim().to_ascii_lowercase();
    if lower == "filled" || lower == "triggered" {
        "FILLED"
    } else if lower == "open" {
        "OPEN"
    } else if lower.contains("cancel") {
        "CANCELED"
    } else if lower.contains("reject") {
        "REJECTED"
    } else {
        "CANCELED"
    }
}

fn parse_single_hl_order_node(
    account_id: &str,
    ord: &Value,
    base_status: &str,
    updated_override: Option<i64>,
) -> Option<ExchangeSyncedOrder> {
    let oid = parse_json_id_str(ord.get("oid"));
    let coin = ord.get("coin").and_then(Value::as_str)?;
    if oid.is_empty() || coin.trim().is_empty() {
        return None;
    }
    let (symbol, instrument) = classify_hyperliquid_coin(coin);
    let side = match ord.get("side").and_then(Value::as_str).unwrap_or("B") {
        "A" | "S" | "SELL" | "sell" => Side::Sell,
        _ => Side::Buy,
    };
    let px = parse_json_decimal(ord.get("limitPx"));
    let rem_sz = parse_json_decimal(ord.get("sz"));
    let orig_raw = parse_json_decimal(ord.get("origSz"));
    let orig_qty = if orig_raw > Decimal::ZERO { orig_raw } else { rem_sz };
    let executed_qty = if base_status == "FILLED" {
        orig_qty
    } else {
        (orig_qty - rem_sz).max(Decimal::ZERO)
    };
    let status = if base_status == "OPEN" && executed_qty > Decimal::ZERO {
        "PARTIALLY_FILLED"
    } else {
        base_status
    };
    let created_ms = parse_json_i64(ord.get("timestamp"));
    let ref_qty = if executed_qty > Decimal::ZERO { executed_qty } else { orig_qty };
    Some(ExchangeSyncedOrder {
        uid: format!("hyperliquid:{}:{}", instrument.as_str(), oid),
        account_id: account_id.to_string(),
        exchange: ExchangeId::Hyperliquid,
        symbol,
        instrument,
        order_id: oid,
        client_order_id: parse_json_id_str(ord.get("cloid")),
        side,
        order_type: ord
            .get("orderType")
            .and_then(Value::as_str)
            .unwrap_or("LIMIT")
            .to_uppercase(),
        status: status.to_string(),
        price: px,
        avg_fill_price: if executed_qty > Decimal::ZERO { px } else { Decimal::ZERO },
        orig_qty,
        executed_qty,
        notional_usd: (ref_qty * px).round_dp(4),
        reduce_only: ord.get("reduceOnly").and_then(Value::as_bool).unwrap_or(false),
        created_at_ms: created_ms,
        updated_at_ms: updated_override.unwrap_or(created_ms),
    })
}

/// 解析 Hyperliquid `userFills` 真实撮合成交记录。
pub fn parse_hyperliquid_user_fills(account_id: &str, arr: &Value) -> Vec<ExchangeSyncedTrade> {
    let Some(items) = arr.as_array() else {
        return Vec::new();
    };
    items
        .iter()
        .take(HL_USER_FILLS_FETCH_CAP)
        .filter_map(|item| {
            let coin = item.get("coin").and_then(Value::as_str)?;
            let tid_raw = parse_json_id_str(item.get("tid"));
            let oid = parse_json_id_str(item.get("oid"));
            let ts = parse_json_i64(item.get("time"));
            let tid = if !tid_raw.is_empty() {
                tid_raw
            } else {
                format!("{}-{}", oid, ts)
            };
            let (symbol, instrument) = classify_hyperliquid_coin(coin);
            let side = match item.get("side").and_then(Value::as_str).unwrap_or("B") {
                "A" | "S" | "SELL" | "sell" => Side::Sell,
                _ => Side::Buy,
            };
            let px = parse_json_decimal(item.get("px"));
            let qty = parse_json_decimal(item.get("sz"));
            let crossed = item.get("crossed").and_then(Value::as_bool).unwrap_or(false);
            Some(ExchangeSyncedTrade {
                uid: format!("hyperliquid:{}:{}", instrument.as_str(), tid),
                account_id: account_id.to_string(),
                exchange: ExchangeId::Hyperliquid,
                symbol,
                instrument,
                trade_id: tid,
                order_id: oid,
                side,
                role: if crossed { "TAKER" } else { "MAKER" }.to_string(),
                price: px,
                qty,
                quote_qty_usd: (px * qty).round_dp(4),
                fee: parse_json_decimal(item.get("fee")).round_dp(6),
                fee_asset: item
                    .get("feeToken")
                    .and_then(Value::as_str)
                    .unwrap_or("USDC")
                    .to_uppercase(),
                realized_pnl_usd: parse_json_decimal(item.get("closedPnl")).round_dp(4),
                timestamp_ms: ts,
            })
        })
        .collect()
}

// ======================= 2. Binance U本位合约 + 现货 订单 / 成交 / 仓位同步 =======================

pub(super) async fn binance_get_json(
    client: &Client,
    base_url: &str,
    path: &str,
    extra_query: &str,
    q: &WalletBalanceQuery<'_>,
) -> anyhow::Result<Value> {
    let ts = Utc::now().timestamp_millis() + q.clock_offset_ms;
    let qs = if extra_query.is_empty() {
        format!("recvWindow={}&timestamp={}", LEDGER_RECV_WINDOW_MS, ts)
    } else {
        format!(
            "{}&recvWindow={}&timestamp={}",
            extra_query, LEDGER_RECV_WINDOW_MS, ts
        )
    };
    let sig = sign_binance_query(q.api_secret.trim(), &qs);
    let url = format!("{}{}?{}&signature={}", base_url, path, qs, sig);
    let resp = client
        .get(&url)
        .header("X-MBX-APIKEY", q.api_key.trim())
        .send()
        .await?;
    let status = resp.status();
    let txt = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        let (_, msg) = extract_exchange_api_error(status, &txt);
        anyhow::bail!("Binance {} failed: {}", path, msg);
    }
    Ok(serde_json::from_str(&txt)?)
}

async fn pull_binance_account_ledger(
    client: &Client,
    q: &ExchangeLedgerQuery<'_>,
) -> anyhow::Result<(
    Vec<ExchangeSyncedPosition>,
    Vec<ExchangeSyncedOrder>,
    Vec<ExchangeSyncedTrade>,
)> {
    let perp_base = if q.wallet.is_testnet {
        "https://testnet.binancefuture.com"
    } else {
        "https://fapi.binance.com"
    };
    let spot_base = if q.wallet.is_testnet {
        "https://testnet.binance.vision"
    } else {
        "https://api.binance.com"
    };

    let mut positions = Vec::new();
    let mut order_map: HashMap<String, ExchangeSyncedOrder> = HashMap::new();
    let mut trade_map: HashMap<String, ExchangeSyncedTrade> = HashMap::new();
    let mut any_endpoint_ok = false;
    let mut last_err: Option<anyhow::Error> = None;

    match pull_binance_futures_slice(client, perp_base, q).await {
        Ok((p_pos, p_orders, p_trades)) => {
            any_endpoint_ok = true;
            positions.extend(p_pos);
            for o in p_orders {
                order_map.insert(o.uid.clone(), o);
            }
            for t in p_trades {
                trade_map.insert(t.uid.clone(), t);
            }
        }
        Err(e) => last_err = Some(e),
    }

    match pull_binance_spot_slice(client, spot_base, q).await {
        Ok((s_orders, s_trades)) => {
            any_endpoint_ok = true;
            for o in s_orders {
                order_map.insert(o.uid.clone(), o);
            }
            for t in s_trades {
                trade_map.insert(t.uid.clone(), t);
            }
        }
        Err(e) if last_err.is_none() => last_err = Some(e),
        Err(_) => {}
    }

    if !any_endpoint_ok {
        return Err(last_err.unwrap_or_else(|| anyhow::anyhow!("Binance ledger sync failed")));
    }
    Ok((
        positions,
        order_map.into_values().collect(),
        trade_map.into_values().collect(),
    ))
}

fn push_unique_upper_symbol(list: &mut Vec<String>, raw: &str) {
    let clean = raw.trim().to_uppercase();
    if !clean.is_empty() && !list.contains(&clean) {
        list.push(clean);
    }
}

/// 从 Binance `/fapi/v1/income` 最近流水中提取活跃交易币对与各币对累计已结资金费。
fn collect_binance_income_funding_and_symbols(
    income_val: Option<&Value>,
    active_raw_syms: &mut Vec<String>,
) -> HashMap<String, Decimal> {
    let mut funding_by_sym: HashMap<String, Decimal> = HashMap::new();
    let Some(items) = income_val.and_then(Value::as_array) else {
        return funding_by_sym;
    };
    for it in items.iter().rev() {
        let Some(sym) = it.get("symbol").and_then(Value::as_str) else {
            continue;
        };
        push_unique_upper_symbol(active_raw_syms, sym);
        if it.get("incomeType").and_then(Value::as_str) == Some("FUNDING_FEE") {
            let norm = normalize_exchange_symbol(sym, "USDT");
            *funding_by_sym.entry(norm).or_insert(Decimal::ZERO) +=
                parse_json_decimal(it.get("income"));
        }
    }
    funding_by_sym
}

async fn pull_binance_futures_slice(
    client: &Client,
    perp_base: &str,
    q: &ExchangeLedgerQuery<'_>,
) -> anyhow::Result<(
    Vec<ExchangeSyncedPosition>,
    Vec<ExchangeSyncedOrder>,
    Vec<ExchangeSyncedTrade>,
)> {
    let (pos_res, open_res, income_res) = tokio::join!(
        binance_get_json(client, perp_base, "/fapi/v2/positionRisk", "", &q.wallet),
        binance_get_json(client, perp_base, "/fapi/v1/openOrders", "", &q.wallet),
        binance_get_json(client, perp_base, "/fapi/v1/income", "limit=100", &q.wallet),
    );
    let pos_json = pos_res?;
    let mut active_raw_syms: Vec<String> = Vec::new();
    let funding_by_sym =
        collect_binance_income_funding_and_symbols(income_res.ok().as_ref(), &mut active_raw_syms);

    let positions = parse_binance_futures_positions(q.account_id, &pos_json, &funding_by_sym);
    for p in &positions {
        push_unique_upper_symbol(
            &mut active_raw_syms,
            &to_exchange_symbol(ExchangeId::Binance, &p.symbol, InstrumentType::Perp),
        );
    }

    let mut orders = Vec::new();
    if let Ok(open_json) = open_res {
        let open_parsed = parse_binance_orders(q.account_id, InstrumentType::Perp, &open_json);
        for o in &open_parsed {
            push_unique_upper_symbol(
                &mut active_raw_syms,
                &to_exchange_symbol(ExchangeId::Binance, &o.symbol, InstrumentType::Perp),
            );
        }
        orders.extend(open_parsed);
    }
    for hint in q.hint_symbols {
        push_unique_upper_symbol(
            &mut active_raw_syms,
            &to_exchange_symbol(ExchangeId::Binance, hint, InstrumentType::Perp),
        );
    }
    active_raw_syms.truncate(MAX_BINANCE_ACTIVE_PERP_SYMBOLS);

    let mut trades = Vec::new();
    for raw_sym in &active_raw_syms {
        let qs = format!("symbol={}&limit=30", raw_sym);
        let (all_ord, usr_trd) = tokio::join!(
            binance_get_json(client, perp_base, "/fapi/v1/allOrders", &qs, &q.wallet),
            binance_get_json(client, perp_base, "/fapi/v1/userTrades", &qs, &q.wallet),
        );
        if let Ok(ord_json) = all_ord {
            orders.extend(parse_binance_orders(q.account_id, InstrumentType::Perp, &ord_json));
        }
        if let Ok(trd_json) = usr_trd {
            trades.extend(parse_binance_trades(q.account_id, InstrumentType::Perp, &trd_json));
        }
    }
    Ok((positions, orders, trades))
}

async fn pull_binance_spot_slice(
    client: &Client,
    spot_base: &str,
    q: &ExchangeLedgerQuery<'_>,
) -> anyhow::Result<(Vec<ExchangeSyncedOrder>, Vec<ExchangeSyncedTrade>)> {
    let open_json = binance_get_json(client, spot_base, "/api/v3/openOrders", "", &q.wallet).await?;
    let mut orders = parse_binance_orders(q.account_id, InstrumentType::Spot, &open_json);
    let mut spot_raw_syms: Vec<String> = Vec::new();
    for o in &orders {
        let raw = to_exchange_symbol(ExchangeId::Binance, &o.symbol, InstrumentType::Spot);
        if !spot_raw_syms.contains(&raw) {
            spot_raw_syms.push(raw);
        }
    }
    for asset in q.spot_assets {
        let up = asset.trim().to_uppercase();
        if matches!(up.as_str(), "USDT" | "USDC" | "FDUSD" | "BUSD" | "BNB") || up.is_empty() {
            continue;
        }
        let raw = format!("{}USDT", up);
        if !spot_raw_syms.contains(&raw) {
            spot_raw_syms.push(raw);
        }
    }
    spot_raw_syms.truncate(MAX_BINANCE_ACTIVE_SPOT_SYMBOLS);

    let mut trades = Vec::new();
    for raw_sym in &spot_raw_syms {
        let qs = format!("symbol={}&limit=20", raw_sym);
        let (all_ord, usr_trd) = tokio::join!(
            binance_get_json(client, spot_base, "/api/v3/allOrders", &qs, &q.wallet),
            binance_get_json(client, spot_base, "/api/v3/myTrades", &qs, &q.wallet),
        );
        if let Ok(ord_json) = all_ord {
            orders.extend(parse_binance_orders(
                q.account_id,
                InstrumentType::Spot,
                &ord_json,
            ));
        }
        if let Ok(trd_json) = usr_trd {
            trades.extend(parse_binance_trades(
                q.account_id,
                InstrumentType::Spot,
                &trd_json,
            ));
        }
    }
    Ok((orders, trades))
}

/// 解析 Binance U本位永续合约 `/fapi/v2/positionRisk` 非零实时持仓。
pub fn parse_binance_futures_positions(
    account_id: &str,
    arr: &Value,
    funding_by_sym: &HashMap<String, Decimal>,
) -> Vec<ExchangeSyncedPosition> {
    let Some(items) = arr.as_array() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in items {
        let amt = parse_json_decimal(item.get("positionAmt"));
        if amt.abs() <= dec!(0.00000001) {
            continue;
        }
        let Some(raw_sym) = item.get("symbol").and_then(Value::as_str) else {
            continue;
        };
        let symbol = normalize_exchange_symbol(raw_sym, "USDT");
        let direction = if amt > Decimal::ZERO { "LONG" } else { "SHORT" }.to_string();
        let qty = amt.abs();
        let entry_px = parse_json_decimal(item.get("entryPrice"));
        let mark_px = parse_json_decimal(item.get("markPrice"));
        let notional_raw = parse_json_decimal(item.get("notional")).abs();
        let notional_usd = if notional_raw > Decimal::ZERO {
            notional_raw
        } else {
            qty * mark_px
        };
        let liq_raw = parse_json_decimal(item.get("liquidationPrice"));
        let leverage = parse_json_decimal(item.get("leverage")).max(Decimal::ONE);
        let margin_mode = item
            .get("marginType")
            .and_then(Value::as_str)
            .unwrap_or("cross")
            .to_lowercase();
        let margin_used = if leverage > Decimal::ZERO {
            (notional_usd / leverage).round_dp(4)
        } else {
            Decimal::ZERO
        };
        let updated_ms = parse_json_i64(item.get("updateTime")).max(Utc::now().timestamp_millis());
        out.push(ExchangeSyncedPosition {
            uid: format!("{}:binance:{}:{}", account_id, symbol, direction),
            account_id: account_id.to_string(),
            exchange: ExchangeId::Binance,
            symbol: symbol.clone(),
            instrument: InstrumentType::Perp,
            direction,
            quantity: qty,
            notional_usd: notional_usd.round_dp(4),
            entry_price: entry_px,
            mark_price: mark_px,
            liquidation_price: (liq_raw > Decimal::ZERO).then_some(liq_raw),
            unrealized_pnl_usd: parse_json_decimal(item.get("unRealizedProfit")).round_dp(4),
            cumulative_funding_usd: funding_by_sym
                .get(&symbol)
                .copied()
                .unwrap_or(Decimal::ZERO)
                .round_dp(4),
            leverage,
            margin_mode,
            margin_used_usd: margin_used,
            updated_at_ms: updated_ms,
        });
    }
    out
}

/// 解析 Binance 现货或 U本位永续合约委托订单数组。
pub fn parse_binance_orders(
    account_id: &str,
    instrument: InstrumentType,
    arr: &Value,
) -> Vec<ExchangeSyncedOrder> {
    let Some(items) = arr.as_array() else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|item| {
            let raw_sym = item.get("symbol").and_then(Value::as_str)?;
            let oid = parse_json_id_str(item.get("orderId"));
            if oid.is_empty() {
                return None;
            }
            let symbol = normalize_exchange_symbol(raw_sym, "USDT");
            let side = match item.get("side").and_then(Value::as_str).unwrap_or("BUY") {
                "SELL" | "sell" => Side::Sell,
                _ => Side::Buy,
            };
            let raw_status = item.get("status").and_then(Value::as_str).unwrap_or("NEW");
            let status = if raw_status.eq_ignore_ascii_case("NEW") {
                "OPEN".to_string()
            } else {
                raw_status.to_uppercase()
            };
            let px = parse_json_decimal(item.get("price"));
            let orig_qty = parse_json_decimal(item.get("origQty"));
            let exec_qty = parse_json_decimal(item.get("executedQty"));
            let cum_quote = parse_json_decimal(
                item.get("cumQuote")
                    .or_else(|| item.get("cummulativeQuoteQty")),
            );
            let avg_raw = parse_json_decimal(item.get("avgPrice"));
            let avg_px = if avg_raw > Decimal::ZERO {
                avg_raw
            } else if exec_qty > Decimal::ZERO && cum_quote > Decimal::ZERO {
                (cum_quote / exec_qty).round_dp(6)
            } else {
                Decimal::ZERO
            };
            let notional = if cum_quote > Decimal::ZERO {
                cum_quote
            } else {
                orig_qty * px
            };
            let created_ms = parse_json_i64(item.get("time"));
            let updated_ms = parse_json_i64(item.get("updateTime")).max(created_ms);
            Some(ExchangeSyncedOrder {
                uid: format!("binance:{}:{}", instrument.as_str(), oid),
                account_id: account_id.to_string(),
                exchange: ExchangeId::Binance,
                symbol,
                instrument,
                order_id: oid,
                client_order_id: parse_json_id_str(item.get("clientOrderId")),
                side,
                order_type: item
                    .get("type")
                    .and_then(Value::as_str)
                    .unwrap_or("LIMIT")
                    .to_uppercase(),
                status,
                price: px,
                avg_fill_price: avg_px,
                orig_qty,
                executed_qty: exec_qty,
                notional_usd: notional.round_dp(4),
                reduce_only: item
                    .get("reduceOnly")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                created_at_ms: created_ms,
                updated_at_ms: updated_ms,
            })
        })
        .collect()
}

/// 解析 Binance 现货 `/api/v3/myTrades` 或 U本位合约 `/fapi/v1/userTrades` 成交明细。
pub fn parse_binance_trades(
    account_id: &str,
    instrument: InstrumentType,
    arr: &Value,
) -> Vec<ExchangeSyncedTrade> {
    let Some(items) = arr.as_array() else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|item| {
            let raw_sym = item.get("symbol").and_then(Value::as_str)?;
            let tid = parse_json_id_str(item.get("id"));
            if tid.is_empty() {
                return None;
            }
            let side = if let Some(s) = item.get("side").and_then(Value::as_str) {
                if s.eq_ignore_ascii_case("SELL") {
                    Side::Sell
                } else {
                    Side::Buy
                }
            } else if item.get("isBuyer").or_else(|| item.get("buyer")).and_then(Value::as_bool)
                == Some(false)
            {
                Side::Sell
            } else {
                Side::Buy
            };
            let is_maker = item
                .get("maker")
                .or_else(|| item.get("isMaker"))
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let px = parse_json_decimal(item.get("price"));
            let qty = parse_json_decimal(item.get("qty"));
            let quote_raw = parse_json_decimal(item.get("quoteQty"));
            let quote_usd = if quote_raw > Decimal::ZERO {
                quote_raw
            } else {
                px * qty
            };
            Some(ExchangeSyncedTrade {
                uid: format!("binance:{}:{}", instrument.as_str(), tid),
                account_id: account_id.to_string(),
                exchange: ExchangeId::Binance,
                symbol: normalize_exchange_symbol(raw_sym, "USDT"),
                instrument,
                trade_id: tid,
                order_id: parse_json_id_str(item.get("orderId")),
                side,
                role: if is_maker { "MAKER" } else { "TAKER" }.to_string(),
                price: px,
                qty,
                quote_qty_usd: quote_usd.round_dp(4),
                fee: parse_json_decimal(item.get("commission")).round_dp(6),
                fee_asset: item
                    .get("commissionAsset")
                    .and_then(Value::as_str)
                    .unwrap_or("USDT")
                    .to_uppercase(),
                realized_pnl_usd: parse_json_decimal(item.get("realizedPnl")).round_dp(4),
                timestamp_ms: parse_json_i64(item.get("time")),
            })
        })
        .collect()
}

// ======================= 3. OKX V5 订单 / 成交 / 仓位同步 =======================

pub(super) async fn okx_get_json(client: &Client, path: &str, q: &WalletBalanceQuery<'_>) -> anyhow::Result<Value> {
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
    let resp = req.send().await?;
    let status = resp.status();
    let txt = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        let (_, msg) = extract_exchange_api_error(status, &txt);
        anyhow::bail!("OKX {} failed: {}", path, msg);
    }
    let val: Value = serde_json::from_str(&txt)?;
    if val.get("code").and_then(Value::as_str) != Some("0") {
        let (_, msg) = extract_exchange_api_error(status, &txt);
        anyhow::bail!("OKX {} rejected: {}", path, msg);
    }
    Ok(val)
}

async fn pull_okx_account_ledger(
    client: &Client,
    q: &ExchangeLedgerQuery<'_>,
) -> anyhow::Result<(
    Vec<ExchangeSyncedPosition>,
    Vec<ExchangeSyncedOrder>,
    Vec<ExchangeSyncedTrade>,
)> {
    let (pos_res, pend_res, hist_swap, hist_spot, fills_res) = tokio::join!(
        okx_get_json(client, "/api/v5/account/positions", &q.wallet),
        okx_get_json(client, "/api/v5/trade/orders-pending", &q.wallet),
        okx_get_json(client, "/api/v5/trade/orders-history?instType=SWAP&limit=40", &q.wallet),
        okx_get_json(client, "/api/v5/trade/orders-history?instType=SPOT&limit=30", &q.wallet),
        okx_get_json(client, "/api/v5/trade/fills?limit=60", &q.wallet),
    );
    let positions = parse_okx_positions(q.account_id, &pos_res?);
    let mut order_map: HashMap<String, ExchangeSyncedOrder> = HashMap::new();
    for v in [hist_swap, hist_spot, pend_res].into_iter().flatten() {
        for o in parse_okx_orders(q.account_id, &v) {
            order_map.insert(o.uid.clone(), o);
        }
    }
    let trades = fills_res
        .map(|v| parse_okx_fills(q.account_id, &v))
        .unwrap_or_default();
    Ok((positions, order_map.into_values().collect(), trades))
}

/// 解析 OKX `/api/v5/account/positions` 实时合约持仓。
pub fn parse_okx_positions(account_id: &str, resp: &Value) -> Vec<ExchangeSyncedPosition> {
    let Some(items) = resp.get("data").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in items {
        let pos_raw = parse_json_decimal(item.get("pos"));
        if pos_raw.abs() <= dec!(0.0000001) {
            continue;
        }
        let Some(inst_id) = item.get("instId").and_then(Value::as_str) else {
            continue;
        };
        let pos_side = item.get("posSide").and_then(Value::as_str).unwrap_or("net");
        let direction = if pos_side.eq_ignore_ascii_case("short")
            || (pos_side.eq_ignore_ascii_case("net") && pos_raw < Decimal::ZERO)
        {
            "SHORT"
        } else {
            "LONG"
        }
        .to_string();
        let symbol = normalize_exchange_symbol(inst_id, "USDT");
        let qty = pos_raw.abs();
        let mark_px = parse_json_decimal(item.get("markPx"));
        let notional = parse_json_decimal(item.get("notionalUsd")).abs();
        let liq_raw = parse_json_decimal(item.get("liqPx"));
        out.push(ExchangeSyncedPosition {
            uid: format!("{}:okx:{}:{}", account_id, symbol, direction),
            account_id: account_id.to_string(),
            exchange: ExchangeId::Okx,
            symbol,
            instrument: InstrumentType::Perp,
            direction,
            quantity: qty,
            notional_usd: (if notional > Decimal::ZERO { notional } else { qty * mark_px })
                .round_dp(4),
            entry_price: parse_json_decimal(item.get("avgPx")),
            mark_price: mark_px,
            liquidation_price: (liq_raw > Decimal::ZERO).then_some(liq_raw),
            unrealized_pnl_usd: parse_json_decimal(item.get("upl")).round_dp(4),
            cumulative_funding_usd: Decimal::ZERO,
            leverage: parse_json_decimal(item.get("lever")).max(Decimal::ONE),
            margin_mode: item
                .get("mgnMode")
                .and_then(Value::as_str)
                .unwrap_or("cross")
                .to_lowercase(),
            margin_used_usd: parse_json_decimal(item.get("margin").or_else(|| item.get("imr")))
                .round_dp(4),
            updated_at_ms: parse_json_i64(item.get("uTime")).max(Utc::now().timestamp_millis()),
        });
    }
    out
}

/// 解析 OKX V5 当前挂单与历史委托订单。
pub fn parse_okx_orders(account_id: &str, resp: &Value) -> Vec<ExchangeSyncedOrder> {
    let Some(items) = resp.get("data").and_then(Value::as_array) else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|item| {
            let inst_id = item.get("instId").and_then(Value::as_str)?;
            let oid = parse_json_id_str(item.get("ordId"));
            if oid.is_empty() {
                return None;
            }
            let inst_type = item.get("instType").and_then(Value::as_str).unwrap_or("SWAP");
            let instrument = if inst_type.eq_ignore_ascii_case("SPOT") {
                InstrumentType::Spot
            } else {
                InstrumentType::Perp
            };
            let side = if item
                .get("side")
                .and_then(Value::as_str)
                .is_some_and(|s| s.eq_ignore_ascii_case("sell"))
            {
                Side::Sell
            } else {
                Side::Buy
            };
            let status = match item.get("state").and_then(Value::as_str).unwrap_or("live") {
                "live" => "OPEN",
                "partially_filled" => "PARTIALLY_FILLED",
                "filled" => "FILLED",
                _ => "CANCELED",
            };
            let px = parse_json_decimal(item.get("px"));
            let avg_px = parse_json_decimal(item.get("avgPx"));
            let orig_qty = parse_json_decimal(item.get("sz"));
            let exec_qty = parse_json_decimal(item.get("accFillSz"));
            let ref_px = if avg_px > Decimal::ZERO { avg_px } else { px };
            let ref_qty = if exec_qty > Decimal::ZERO { exec_qty } else { orig_qty };
            let c_time = parse_json_i64(item.get("cTime"));
            Some(ExchangeSyncedOrder {
                uid: format!("okx:{}:{}", instrument.as_str(), oid),
                account_id: account_id.to_string(),
                exchange: ExchangeId::Okx,
                symbol: normalize_exchange_symbol(inst_id, "USDT"),
                instrument,
                order_id: oid,
                client_order_id: parse_json_id_str(item.get("clOrdId")),
                side,
                order_type: item
                    .get("ordType")
                    .and_then(Value::as_str)
                    .unwrap_or("limit")
                    .to_uppercase(),
                status: status.to_string(),
                price: px,
                avg_fill_price: avg_px,
                orig_qty,
                executed_qty: exec_qty,
                notional_usd: (ref_qty * ref_px).round_dp(4),
                reduce_only: item.get("reduceOnly").and_then(Value::as_str) == Some("true"),
                created_at_ms: c_time,
                updated_at_ms: parse_json_i64(item.get("uTime")).max(c_time),
            })
        })
        .collect()
}

/// 解析 OKX `/api/v5/trade/fills` 成交明细（OKX 原始手续费支出为负数，统一翻转为正数表示手续费支出）。
pub fn parse_okx_fills(account_id: &str, resp: &Value) -> Vec<ExchangeSyncedTrade> {
    let Some(items) = resp.get("data").and_then(Value::as_array) else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|item| {
            let inst_id = item.get("instId").and_then(Value::as_str)?;
            let tid = parse_json_id_str(item.get("tradeId"));
            if tid.is_empty() {
                return None;
            }
            let inst_type = item.get("instType").and_then(Value::as_str).unwrap_or("SWAP");
            let instrument = if inst_type.eq_ignore_ascii_case("SPOT") {
                InstrumentType::Spot
            } else {
                InstrumentType::Perp
            };
            let side = if item
                .get("side")
                .and_then(Value::as_str)
                .is_some_and(|s| s.eq_ignore_ascii_case("sell"))
            {
                Side::Sell
            } else {
                Side::Buy
            };
            let role = match item.get("execType").and_then(Value::as_str).unwrap_or("T") {
                "M" | "m" => "MAKER",
                _ => "TAKER",
            };
            let px = parse_json_decimal(item.get("fillPx"));
            let qty = parse_json_decimal(item.get("fillSz"));
            let raw_fee = parse_json_decimal(item.get("fee"));
            Some(ExchangeSyncedTrade {
                uid: format!("okx:{}:{}", instrument.as_str(), tid),
                account_id: account_id.to_string(),
                exchange: ExchangeId::Okx,
                symbol: normalize_exchange_symbol(inst_id, "USDT"),
                instrument,
                trade_id: tid,
                order_id: parse_json_id_str(item.get("ordId")),
                side,
                role: role.to_string(),
                price: px,
                qty,
                quote_qty_usd: (px * qty).round_dp(4),
                fee: (-raw_fee).round_dp(6),
                fee_asset: item
                    .get("feeCcy")
                    .and_then(Value::as_str)
                    .unwrap_or("USDT")
                    .to_uppercase(),
                realized_pnl_usd: parse_json_decimal(item.get("fillPnl").or_else(|| item.get("pnl")))
                    .round_dp(4),
                timestamp_ms: parse_json_i64(item.get("ts")),
            })
        })
        .collect()
}

// ======================= 4. Bybit V5 订单 / 成交 / 仓位同步 =======================

pub(super) async fn bybit_get_json(
    client: &Client,
    base: &str,
    path: &str,
    query_str: &str,
    q: &WalletBalanceQuery<'_>,
) -> anyhow::Result<Value> {
    let ts = Utc::now().timestamp_millis() + q.clock_offset_ms;
    let sig = sign_bybit_v5_request(
        q.api_secret.trim(),
        ts,
        q.api_key.trim(),
        LEDGER_RECV_WINDOW_MS,
        query_str,
    );
    let url = format!("{}{}?{}", base, path, query_str);
    let resp = client
        .get(&url)
        .header("X-BAPI-API-KEY", q.api_key.trim())
        .header("X-BAPI-SIGN", sig)
        .header("X-BAPI-TIMESTAMP", ts.to_string())
        .header("X-BAPI-RECV-WINDOW", LEDGER_RECV_WINDOW_MS.to_string())
        .send()
        .await?;
    let status = resp.status();
    let txt = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        let (_, msg) = extract_exchange_api_error(status, &txt);
        anyhow::bail!("Bybit {} failed: {}", path, msg);
    }
    let val: Value = serde_json::from_str(&txt)?;
    if val.get("retCode").and_then(Value::as_i64) != Some(0) {
        let (_, msg) = extract_exchange_api_error(status, &txt);
        anyhow::bail!("Bybit {} rejected: {}", path, msg);
    }
    Ok(val)
}

async fn pull_bybit_account_ledger(
    client: &Client,
    q: &ExchangeLedgerQuery<'_>,
) -> anyhow::Result<(
    Vec<ExchangeSyncedPosition>,
    Vec<ExchangeSyncedOrder>,
    Vec<ExchangeSyncedTrade>,
)> {
    let base = if q.wallet.is_testnet {
        "https://api-testnet.bybit.com"
    } else {
        "https://api.bybit.com"
    };
    let (pos_res, open_lin, hist_lin, hist_spot, exec_lin, exec_spot) = tokio::join!(
        bybit_get_json(client, base, "/v5/position/list", "category=linear&settleCoin=USDT", &q.wallet),
        bybit_get_json(client, base, "/v5/order/realtime", "category=linear&settleCoin=USDT", &q.wallet),
        bybit_get_json(client, base, "/v5/order/history", "category=linear&limit=40", &q.wallet),
        bybit_get_json(client, base, "/v5/order/history", "category=spot&limit=30", &q.wallet),
        bybit_get_json(client, base, "/v5/execution/list", "category=linear&limit=50", &q.wallet),
        bybit_get_json(client, base, "/v5/execution/list", "category=spot&limit=30", &q.wallet),
    );
    let positions = parse_bybit_positions(q.account_id, &pos_res?);
    let mut order_map: HashMap<String, ExchangeSyncedOrder> = HashMap::new();
    for (inst, res) in [
        (InstrumentType::Perp, hist_lin),
        (InstrumentType::Spot, hist_spot),
        (InstrumentType::Perp, open_lin),
    ] {
        if let Ok(v) = res {
            for o in parse_bybit_orders(q.account_id, inst, &v) {
                order_map.insert(o.uid.clone(), o);
            }
        }
    }
    let mut trades = Vec::new();
    if let Ok(v) = exec_lin {
        trades.extend(parse_bybit_executions(q.account_id, InstrumentType::Perp, &v));
    }
    if let Ok(v) = exec_spot {
        trades.extend(parse_bybit_executions(q.account_id, InstrumentType::Spot, &v));
    }
    Ok((positions, order_map.into_values().collect(), trades))
}

/// 解析 Bybit V5 `/v5/position/list` 线性永续合约实时仓位。
pub fn parse_bybit_positions(account_id: &str, resp: &Value) -> Vec<ExchangeSyncedPosition> {
    let Some(items) = resp
        .get("result")
        .and_then(|r| r.get("list"))
        .and_then(Value::as_array)
    else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in items {
        let qty = parse_json_decimal(item.get("size")).abs();
        if qty <= dec!(0.0000001) {
            continue;
        }
        let Some(raw_sym) = item.get("symbol").and_then(Value::as_str) else {
            continue;
        };
        let side_str = item.get("side").and_then(Value::as_str).unwrap_or("Buy");
        let direction = if side_str.eq_ignore_ascii_case("Sell") {
            "SHORT"
        } else {
            "LONG"
        }
        .to_string();
        let symbol = normalize_exchange_symbol(raw_sym, "USDT");
        let liq_raw = parse_json_decimal(item.get("liqPrice"));
        let trade_mode = parse_json_i64(item.get("tradeMode"));
        out.push(ExchangeSyncedPosition {
            uid: format!("{}:bybit:{}:{}", account_id, symbol, direction),
            account_id: account_id.to_string(),
            exchange: ExchangeId::Bybit,
            symbol,
            instrument: InstrumentType::Perp,
            direction,
            quantity: qty,
            notional_usd: parse_json_decimal(item.get("positionValue")).abs().round_dp(4),
            entry_price: parse_json_decimal(item.get("avgPrice")),
            mark_price: parse_json_decimal(item.get("markPrice")),
            liquidation_price: (liq_raw > Decimal::ZERO).then_some(liq_raw),
            unrealized_pnl_usd: parse_json_decimal(item.get("unrealisedPnl")).round_dp(4),
            cumulative_funding_usd: Decimal::ZERO,
            leverage: parse_json_decimal(item.get("leverage")).max(Decimal::ONE),
            margin_mode: if trade_mode == 1 { "isolated" } else { "cross" }.to_string(),
            margin_used_usd: parse_json_decimal(item.get("positionIM")).round_dp(4),
            updated_at_ms: parse_json_i64(item.get("updatedTime"))
                .max(Utc::now().timestamp_millis()),
        });
    }
    out
}

/// 解析 Bybit V5 当前活跃委托与历史委托订单。
pub fn parse_bybit_orders(
    account_id: &str,
    instrument: InstrumentType,
    resp: &Value,
) -> Vec<ExchangeSyncedOrder> {
    let Some(items) = resp
        .get("result")
        .and_then(|r| r.get("list"))
        .and_then(Value::as_array)
    else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|item| {
            let raw_sym = item.get("symbol").and_then(Value::as_str)?;
            let oid = parse_json_id_str(item.get("orderId"));
            if oid.is_empty() {
                return None;
            }
            let side = if item
                .get("side")
                .and_then(Value::as_str)
                .is_some_and(|s| s.eq_ignore_ascii_case("Sell"))
            {
                Side::Sell
            } else {
                Side::Buy
            };
            let raw_st = item.get("orderStatus").and_then(Value::as_str).unwrap_or("New");
            let status = match raw_st {
                "New" | "Untriggered" => "OPEN",
                "PartiallyFilled" => "PARTIALLY_FILLED",
                "Filled" => "FILLED",
                "Rejected" => "REJECTED",
                _ => "CANCELED",
            };
            let px = parse_json_decimal(item.get("price"));
            let avg_px = parse_json_decimal(item.get("avgPrice"));
            let orig_qty = parse_json_decimal(item.get("qty"));
            let exec_qty = parse_json_decimal(item.get("cumExecQty"));
            let cum_val = parse_json_decimal(item.get("cumExecValue"));
            let notional = if cum_val > Decimal::ZERO {
                cum_val
            } else {
                orig_qty * px
            };
            let c_ms = parse_json_i64(item.get("createdTime"));
            Some(ExchangeSyncedOrder {
                uid: format!("bybit:{}:{}", instrument.as_str(), oid),
                account_id: account_id.to_string(),
                exchange: ExchangeId::Bybit,
                symbol: normalize_exchange_symbol(raw_sym, "USDT"),
                instrument,
                order_id: oid,
                client_order_id: parse_json_id_str(item.get("orderLinkId")),
                side,
                order_type: item
                    .get("orderType")
                    .and_then(Value::as_str)
                    .unwrap_or("Limit")
                    .to_uppercase(),
                status: status.to_string(),
                price: px,
                avg_fill_price: avg_px,
                orig_qty,
                executed_qty: exec_qty,
                notional_usd: notional.round_dp(4),
                reduce_only: item
                    .get("reduceOnly")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                created_at_ms: c_ms,
                updated_at_ms: parse_json_i64(item.get("updatedTime")).max(c_ms),
            })
        })
        .collect()
}

/// 解析 Bybit V5 `/v5/execution/list` 真实撮合成交记录。
pub fn parse_bybit_executions(
    account_id: &str,
    instrument: InstrumentType,
    resp: &Value,
) -> Vec<ExchangeSyncedTrade> {
    let Some(items) = resp
        .get("result")
        .and_then(|r| r.get("list"))
        .and_then(Value::as_array)
    else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|item| {
            let raw_sym = item.get("symbol").and_then(Value::as_str)?;
            let tid = parse_json_id_str(item.get("execId"));
            if tid.is_empty() {
                return None;
            }
            let side = if item
                .get("side")
                .and_then(Value::as_str)
                .is_some_and(|s| s.eq_ignore_ascii_case("Sell"))
            {
                Side::Sell
            } else {
                Side::Buy
            };
            let is_maker = item
                .get("isMaker")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let px = parse_json_decimal(item.get("execPrice"));
            let qty = parse_json_decimal(item.get("execQty"));
            let val = parse_json_decimal(item.get("execValue"));
            Some(ExchangeSyncedTrade {
                uid: format!("bybit:{}:{}", instrument.as_str(), tid),
                account_id: account_id.to_string(),
                exchange: ExchangeId::Bybit,
                symbol: normalize_exchange_symbol(raw_sym, "USDT"),
                instrument,
                trade_id: tid,
                order_id: parse_json_id_str(item.get("orderId")),
                side,
                role: if is_maker { "MAKER" } else { "TAKER" }.to_string(),
                price: px,
                qty,
                quote_qty_usd: (if val > Decimal::ZERO { val } else { px * qty }).round_dp(4),
                fee: parse_json_decimal(item.get("execFee")).round_dp(6),
                fee_asset: item
                    .get("feeCurrency")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("USDT")
                    .to_uppercase(),
                realized_pnl_usd: parse_json_decimal(item.get("closedPnl")).round_dp(4),
                timestamp_ms: parse_json_i64(item.get("execTime")),
            })
        })
        .collect()
}

// ======================= 5. AstralX 与 Hotcoin 开放挂单兼容同步 =======================

async fn pull_astralx_account_ledger(
    client: &Client,
    q: &ExchangeLedgerQuery<'_>,
) -> anyhow::Result<(
    Vec<ExchangeSyncedPosition>,
    Vec<ExchangeSyncedOrder>,
    Vec<ExchangeSyncedTrade>,
)> {
    let ts = Utc::now().timestamp_millis() + q.wallet.clock_offset_ms;
    let mut params = BTreeMap::new();
    params.insert("recvWindow".to_string(), LEDGER_RECV_WINDOW_MS.to_string());
    params.insert("timestamp".to_string(), ts.to_string());
    let effective_secret = if q.wallet.api_secret.trim().is_empty() {
        q.wallet.api_key.trim()
    } else {
        q.wallet.api_secret.trim()
    };
    let (qs, sig) = sign_astralx_query(&params, effective_secret);
    let url = format!(
        "https://www.astralx.com/openapi/openOrders?{}&signature={}",
        qs, sig
    );
    let resp = client
        .get(&url)
        .header("APIKEY-HEADER", q.wallet.api_key.trim())
        .send()
        .await?;
    if !resp.status().is_success() {
        return Ok((Vec::new(), Vec::new(), Vec::new()));
    }
    let val: Value = resp.json().await.unwrap_or_else(|_| json!([]));
    let arr = val.get("data").unwrap_or(&val);
    let mut orders = parse_binance_orders(q.account_id, InstrumentType::Spot, arr);
    for o in &mut orders {
        o.exchange = ExchangeId::Astralx;
        o.uid = format!("astralx:spot:{}", o.order_id);
    }
    Ok((Vec::new(), orders, Vec::new()))
}

async fn pull_hotcoin_account_ledger(
    client: &Client,
    q: &ExchangeLedgerQuery<'_>,
) -> anyhow::Result<(
    Vec<ExchangeSyncedPosition>,
    Vec<ExchangeSyncedOrder>,
    Vec<ExchangeSyncedTrade>,
)> {
    let adjusted = Utc::now() + chrono::Duration::milliseconds(q.wallet.clock_offset_ms);
    let ts_iso = adjusted.to_rfc3339_opts(SecondsFormat::Secs, true);
    let mut params = BTreeMap::new();
    params.insert("AccessKeyId".to_string(), q.wallet.api_key.trim().to_string());
    params.insert("SignatureMethod".to_string(), "HmacSHA256".to_string());
    params.insert("SignatureVersion".to_string(), "2".to_string());
    params.insert("Timestamp".to_string(), ts_iso);
    let path = "/v1/balance";
    let (canonical_query, sig_b64) =
        sign_hotcoin_v2("GET", "api.hotcoinfin.com", path, &params, q.wallet.api_secret.trim());
    let url = format!(
        "https://api.hotcoinfin.com{}?{}&Signature={}",
        path,
        canonical_query,
        hotcoin_percent_encode(&sig_b64)
    );
    let resp = client.get(&url).send().await?;
    let status = resp.status();
    let txt = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        let (_, msg) = extract_exchange_api_error(status, &txt);
        anyhow::bail!("Hotcoin auth check failed: {}", msg);
    }
    Ok((Vec::new(), Vec::new(), Vec::new()))
}
