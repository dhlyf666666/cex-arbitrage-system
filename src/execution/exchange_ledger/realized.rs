//! 实盘永续结算。按账户保留已核算的历史金额，重读最近的流水以吸收延迟入账。
use super::*;
use crate::accounts::{AccountEnvironment, ExchangeAccount};
use crate::types::RealizedLedgerPnl;
use anyhow::{ensure, Context, Result};

const DAY_MS: i64 = 86_400_000;
const INITIAL_HISTORY_MS: i64 = 30 * DAY_MS;
const BINANCE_MAX_GAP_MS: i64 = 89 * DAY_MS;
const BINANCE_PAGE: usize = 1000;
const HL_PAGE: usize = 500;
const HL_FILL_HISTORY: usize = 10_000;
const MAX_REQUESTS_PER_STREAM: usize = 64;
/// 限制历史分页总耗时，避免结算接口拖住常规账户刷新。
const SETTLEMENT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(8);

/// 各金额保留交易所原始精度，仅在前端展示时舍入。
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct Amounts {
    trading: Decimal,
    funding: Decimal,
    fees: Decimal,
}

impl Amounts {
    /// 并入互不重叠区间的金额。
    fn add(&mut self, other: &Self) {
        self.trading += other.trading;
        self.funding += other.funding;
        self.fees += other.fees;
    }
}

/// 历史段为左闭右开区间，活动段每次覆盖重算。
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(super) struct Settlement {
    start_ms: i64,
    identity: String,
    replay_ms: i64,
    pub(super) through_ms: i64,
    history: Amounts,
    recent: Amounts,
}

/// 同一快照的账户必须拥有相同的时间范围。
#[derive(Default)]
pub(crate) struct Scope {
    ids: HashMap<String, String>,
    start_ms: i64,
    through_ms: i64,
}

impl Scope {
    /// 缺少任一账户的完整结果时不展示部分合计。
    pub(super) fn summary(
        &self,
        accounts: &HashMap<String, PersistedAccountLedger>,
    ) -> Option<RealizedLedgerPnl> {
        if self.ids.is_empty() {
            return None;
        }
        let mut total = Amounts::default();
        let mut venues = Vec::new();
        for (id, identity) in &self.ids {
            let entry = accounts.get(id)?;
            let item = entry.settlement.as_ref()?;
            let same_range = item.through_ms == self.through_ms && item.start_ms == self.start_ms;
            if !same_range || &item.identity != identity {
                return None;
            }
            total.add(&item.history);
            total.add(&item.recent);
            venues.push(entry.status.exchange);
        }
        venues.sort();
        venues.dedup();
        Some(RealizedLedgerPnl {
            start_ms: self.start_ms,
            through_ms: self.through_ms,
            trading_usd: total.trading,
            funding_usd: total.funding,
            fees_usd: total.fees,
            net_usd: total.trading + total.funding - total.fees,
            venues,
        })
    }
}

impl ExchangeLedgerStore {
    /// 首次回补近三十天，重启沿用原起点。仅统计已启用的主网支持账户。
    pub(crate) fn settlement_scope(&self, accounts: &[ExchangeAccount]) -> Scope {
        // 同一凭证可能登记在多个账户名下，固定选取一个账户避免重复计费。
        let mut unique = BTreeMap::new();
        for account in accounts {
            let supported = matches!(
                account.exchange,
                ExchangeId::Binance | ExchangeId::Hyperliquid
            );
            if !supported || account.environment != AccountEnvironment::Mainnet {
                continue;
            }
            let id = unique
                .entry(account.physical_identity_key())
                .or_insert(&account.account_id);
            if &account.account_id < *id {
                *id = &account.account_id;
            }
        }
        let ids: HashMap<_, _> = unique
            .into_iter()
            .map(|(key, id)| (id.clone(), key))
            .collect();
        let stored = self.accounts.read();
        let through_ms = Utc::now().timestamp_millis();
        let start_ms = ids
            .iter()
            .filter_map(|(id, key)| {
                stored
                    .get(id)?
                    .settlement
                    .as_ref()
                    .filter(|s| &s.identity == key)
            })
            .map(|s| s.start_ms)
            .min()
            .unwrap_or(through_ms - INITIAL_HISTORY_MS);
        Scope {
            ids,
            start_ms,
            through_ms,
        }
    }

    /// 独立拉取结算流水，结算失败不影响仓位同步。
    pub(crate) async fn sync_account(
        &self,
        client: &Client,
        query: &ExchangeLedgerQuery<'_>,
        scope: &Scope,
    ) {
        let previous = self
            .accounts
            .read()
            .get(query.account_id)
            .and_then(|entry| entry.settlement.clone());
        let settlement = async {
            let key = scope.ids.get(query.account_id)?;
            let previous = previous.filter(|s| &s.identity == key);
            let pull = Settlement::pull(client, query, scope, previous);
            let result = tokio::time::timeout(SETTLEMENT_TIMEOUT, pull).await;
            let Ok(result) = result else {
                tracing::warn!(exchange = %query.wallet.exchange, "结算同步超时，暂停展示已实现净盈亏");
                return None;
            };
            match result {
                Ok(mut value) => {
                    value.identity = key.clone();
                    Some(value)
                }
                Err(error) => {
                    // 网络错误可能带签名 URL，仅记录可安全输出的错误分类。
                    let reason = if error.is::<reqwest::Error>() {
                        "网络请求失败"
                    } else {
                        "结算流水不完整"
                    };
                    tracing::warn!(exchange = %query.wallet.exchange, reason, "暂停展示已实现净盈亏");
                    None
                }
            }
        };
        let (pull, result) = tokio::join!(fetch_account_exchange_ledger(client, query), settlement);
        self.ingest_with_settlement(pull, result);
    }

    /// 整轮结束后再切换统计区间，防止并发刷新回退。
    pub(crate) fn publish_settlement(&self, next: Scope) {
        let summary = next.summary(&self.accounts.read());
        let mut current = self.settled.write();
        if next.through_ms > current.0 {
            *current = (next.through_ms, summary);
        }
    }
}

impl Settlement {
    /// 延迟一天封存，跨日时从旧边界开始重新分段，全批成功后才替换累计值。
    fn begin(scope: &Scope, previous: Option<Self>) -> (Self, i64) {
        let old = previous.filter(|p| p.start_ms == scope.start_ms);
        let from = old.as_ref().map_or(scope.start_ms, |p| p.replay_ms);
        let yesterday = scope.through_ms.div_euclid(DAY_MS) * DAY_MS - DAY_MS;
        let value = Self {
            identity: String::new(),
            start_ms: scope.start_ms,
            through_ms: scope.through_ms,
            replay_ms: yesterday.max(scope.start_ms),
            history: old.map(|p| p.history).unwrap_or_default(),
            recent: Amounts::default(),
        };
        (value, from)
    }

    /// 币安收入流水已含交易佣金；Hyperliquid 将成交与结算资金费分别入账。
    async fn pull(
        client: &Client,
        query: &ExchangeLedgerQuery<'_>,
        scope: &Scope,
        previous: Option<Self>,
    ) -> Result<Self> {
        let (mut value, from) = Self::begin(scope, previous);
        match query.wallet.exchange {
            ExchangeId::Binance => {
                ensure!(
                    scope.through_ms - from <= BINANCE_MAX_GAP_MS,
                    "超出收入查询期限"
                );
                value
                    .read_stream(client, query, Stream::Income, from)
                    .await?;
            }
            ExchangeId::Hyperliquid => {
                value
                    .read_stream(client, query, Stream::Fills, from)
                    .await?;
                value
                    .read_stream(client, query, Stream::Funding, from)
                    .await?;
            }
            _ => anyhow::bail!("不支持的结算来源"),
        }
        Ok(value)
    }

    /// 满页时对闭区间二分，防止同毫秒多笔成交跨页遗漏。无法证明完整时拒绝入账。
    async fn read_stream(
        &mut self,
        client: &Client,
        query: &ExchangeLedgerQuery<'_>,
        stream: Stream,
        from: i64,
    ) -> Result<()> {
        let mut windows = vec![(from, self.through_ms)];
        let mut seen = HashSet::new();
        let mut requests = 0;
        let mut count = 0;
        while let Some((start, end)) = windows.pop() {
            requests += 1;
            ensure!(requests <= MAX_REQUESTS_PER_STREAM, "超过分页预算");
            let response = stream.fetch(client, query, start, end).await?;
            let rows = response.as_array().context("流水格式错误")?;
            let limit = if stream == Stream::Income {
                BINANCE_PAGE
            } else {
                HL_PAGE
            };
            if rows.len() >= limit {
                ensure!(start < end, "单毫秒流水超限");
                let mid = start + (end - start) / 2;
                windows.extend([(mid + 1, end), (start, mid)]);
                continue;
            }
            count += rows.len();
            if stream == Stream::Fills {
                ensure!(count < HL_FILL_HISTORY, "成交历史可能已截断");
            }
            for row in rows {
                self.include(stream, row, start..=end, &mut seen)?;
            }
        }
        Ok(())
    }

    /// 交易所唯一键仅在本账户本流水内去重，历史重放使用覆盖语义。
    fn include(
        &mut self,
        stream: Stream,
        row: &Value,
        range: std::ops::RangeInclusive<i64>,
        seen: &mut HashSet<String>,
    ) -> Result<()> {
        let time = row["time"].as_i64().context("缺少结算时间")?;
        ensure!(range.contains(&time), "结算时间超出请求区间");
        let Some((id, amount)) = stream.parse(row)? else {
            return Ok(());
        };
        if seen.insert(id) {
            if time < self.replay_ms {
                self.history.add(&amount);
            } else {
                self.recent.add(&amount);
            }
        }
        Ok(())
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Stream {
    Income,
    Fills,
    Funding,
}

impl Stream {
    /// 使用账户原有签名及地址读取指定毫秒区间。
    async fn fetch(
        self,
        client: &Client,
        query: &ExchangeLedgerQuery<'_>,
        start: i64,
        end: i64,
    ) -> Result<Value> {
        if self == Self::Income {
            let params = format!("startTime={start}&endTime={end}&limit={BINANCE_PAGE}");
            return binance_get_json(
                client,
                "https://fapi.binance.com",
                "/fapi/v1/income",
                &params,
                &query.wallet,
            )
            .await;
        }
        let (url, user) = hyperliquid_info_target(query)?;
        let kind = if self == Self::Fills {
            "userFillsByTime"
        } else {
            "userFunding"
        };
        post_hl_info(
            client,
            &url,
            json!({"type":kind, "user":user, "startTime":start, "endTime":end}),
        )
        .await
    }

    /// 严格读取十进制金额，缺失字段或无法折算的费用币种会使当批失效。
    fn parse(self, row: &Value) -> Result<Option<(String, Amounts)>> {
        let mut amount = Amounts::default();
        let key = match self {
            Self::Income => {
                let kind = row["incomeType"].as_str().context("缺少收入类型")?;
                match kind {
                    "REALIZED_PNL" => amount.trading = money(&row["income"])?,
                    "FUNDING_FEE" => amount.funding = money(&row["income"])?,
                    "COMMISSION" | "COMMISSION_REBATE" => amount.fees = -money(&row["income"])?,
                    _ => return Ok(None),
                }
                ensure!(
                    matches!(row["asset"].as_str(), Some("USDT" | "USDC")),
                    "需要汇率"
                );
                let id = parse_json_id_str(row.get("tranId"));
                ensure!(!id.is_empty(), "缺少流水号");
                format!("{kind}:{id}")
            }
            Self::Fills => {
                let coin = row["coin"].as_str().context("缺少合约")?;
                if classify_hyperliquid_coin(coin).1 == InstrumentType::Spot {
                    return Ok(None);
                }
                let id = parse_json_id_str(row.get("tid"));
                ensure!(!id.is_empty(), "缺少成交号");
                amount.trading = money(&row["closedPnl"])?;
                amount.fees = money(&row["fee"])?;
                ensure!(
                    row["feeToken"].as_str().map(str::trim) == Some("USDC"),
                    "需要汇率"
                );
                format!("{coin}:{id}")
            }
            Self::Funding => {
                let delta = &row["delta"];
                ensure!(delta["type"] == "funding", "资金费类型错误");
                amount.funding = money(&delta["usdc"])?;
                let coin = delta["coin"].as_str().context("缺少资金费合约")?;
                let hash = row["hash"].as_str().context("缺少资金费流水号")?;
                format!("{}:{coin}:{hash}", row["time"])
            }
        };
        Ok(Some((key, amount)))
    }
}

/// 按原始小数字符串入账，防止空值被当成零。
fn money(value: &Value) -> Result<Decimal> {
    Ok(value.as_str().context("缺少结算金额")?.trim().parse()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 同一窗口重复拉取、迟到入账及跨日切换都不能重复累计。
    #[test]
    fn replay_keeps_original_precision_and_handles_late_fees() {
        let mut scope = Scope {
            start_ms: 1,
            through_ms: 3 * DAY_MS,
            ..Default::default()
        };
        let (mut first, from) = Settlement::begin(&scope, None);
        let mut seen = HashSet::new();
        let profit = json!({"time":1,"tranId":5,"incomeType":"REALIZED_PNL","income":"1.12345678","asset":"USDT"});
        let fee = json!({"time":2*DAY_MS,"tranId":5,"incomeType":"COMMISSION","income":"-0.02","asset":"USDT"});
        for row in [&profit, &fee, &fee] {
            first
                .include(Stream::Income, row, from..=scope.through_ms, &mut seen)
                .unwrap();
        }
        assert_eq!(first.history.trading, dec!(1.12345678));
        assert_eq!(first.recent.fees, dec!(0.02));
        scope.through_ms += DAY_MS;
        let (mut next, since) = Settlement::begin(&scope, Some(first));
        assert_eq!(since, 2 * DAY_MS);
        let late = json!({"time":since,"tranId":8,"incomeType":"FUNDING_FEE","income":"-0.001","asset":"USDT"});
        let rebate = json!({"time":since,"tranId":7,"incomeType":"COMMISSION_REBATE","income":"0.005","asset":"USDT"});
        let mut seen = HashSet::new();
        for row in [&late, &rebate, &fee] {
            next.include(Stream::Income, row, since..=scope.through_ms, &mut seen)
                .unwrap();
        }
        assert_eq!(next.history.trading, dec!(1.12345678));
        assert_eq!(next.history.funding, dec!(-0.001));
        assert_eq!(next.history.fees, dec!(0.015));
        assert_eq!(next.recent.fees, Decimal::ZERO);
    }

    /// 用交易所原始符号验证未平仓手续费、负佣金和已结资金费。
    #[test]
    fn hl_open_close_funding_and_exclusions() {
        let mut value = Settlement::default();
        let mut seen = HashSet::new();
        let open =
            json!({"time":1,"coin":"LTC","tid":10,"closedPnl":"0","fee":"0.01","feeToken":"USDC"});
        let close = json!({"time":2,"coin":"LTC","tid":11,"closedPnl":"-0.3","fee":"-0.002","feeToken":" USDC"});
        let funding = json!({"time":3,"hash":"sample","delta":{"coin":"LTC","type":"funding","usdc":" 0.01"}});
        for row in [&open, &close, &close] {
            value.include(Stream::Fills, row, 1..=3, &mut seen).unwrap();
        }
        for _ in 0..2 {
            value
                .include(Stream::Funding, &funding, 1..=3, &mut seen)
                .unwrap();
        }
        assert_eq!(value.recent.trading, dec!(-0.3));
        assert_eq!(value.recent.fees, dec!(0.008));
        assert_eq!(value.recent.funding, dec!(0.01));
        assert!(Stream::Fills
            .parse(&json!({"coin":"@4"}))
            .unwrap()
            .is_none());
        assert!(Stream::Income
            .parse(&json!({"incomeType":"TRANSFER"}))
            .unwrap()
            .is_none());
        let bnb = json!({"incomeType":"COMMISSION","asset":"BNB","income":"-0.02","tranId":11});
        assert!(Stream::Income.parse(&bnb).is_err());
        assert!(Stream::Fills
            .parse(&json!({"coin":"LTC","tid":12}))
            .is_err());
    }

    /// 构造两所同一批次的空仓账本，确保用户看不到账户标识。
    fn pull(id: &str, exchange: ExchangeId) -> AccountLedgerPullResult {
        AccountLedgerPullResult {
            account_id: id.to_owned(),
            exchange,
            synced_at_ms: 100,
            sync_ok: true,
            error_message: None,
            positions: vec![],
            orders: vec![],
            trades: vec![],
        }
    }

    #[test]
    fn persisted_summary_is_independent_of_trade_caps_and_requires_all_accounts() {
        let db = RelationalStore::new_in_memory().unwrap();
        let store = ExchangeLedgerStore::new_with_db(Some(db.clone()));
        let mut scope = Scope {
            start_ms: 1,
            through_ms: 100,
            ..Default::default()
        };
        for (id, venue) in [
            ("first", ExchangeId::Binance),
            ("second", ExchangeId::Hyperliquid),
        ] {
            scope.ids.insert(id.to_owned(), id.to_owned());
            let (mut entry, _) = Settlement::begin(&scope, None);
            entry.identity = id.to_owned();
            entry.recent = Amounts {
                trading: dec!(-0.15),
                funding: dec!(-0.00615),
                fees: dec!(0.3493),
            };
            store.ingest_with_settlement(pull(id, venue), Some(entry));
        }
        let restored = ExchangeLedgerStore::new_with_db(Some(db));
        let failed_scope = Scope {
            ids: scope.ids.clone(),
            start_ms: 1,
            through_ms: 101,
        };
        restored.publish_settlement(scope);
        let pnl = restored.snapshot(0, 0).realized_pnl.unwrap();
        assert_eq!(pnl.net_usd, dec!(-1.0109));
        assert_eq!(pnl.venues.len(), 2);
        assert!(!serde_json::to_string(&pnl).unwrap().contains("first"));
        let (mut partial, _) = Settlement::begin(&failed_scope, None);
        partial.identity = "first".to_owned();
        restored.ingest_with_settlement(pull("first", ExchangeId::Binance), Some(partial));
        assert_eq!(
            restored.snapshot(0, 0).realized_pnl.unwrap().through_ms,
            100
        );
        restored.publish_settlement(failed_scope);
        assert!(restored.snapshot(0, 0).realized_pnl.is_none());
    }
}
