use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use serde::Deserialize;
use serde_json::{Map, Value};

/// 客户端在切页时无需重连即可发送的按视图订阅控制帧最大视图标识长度。
const MAX_VIEW_ID_LEN: usize = 64;

/// 视图业务数据未发生变化时的保活心跳间隔帧数（10 帧 × 1.5s ≈ 15 秒发送一次轻量心跳）。
pub const WS_HEARTBEAT_UNCHANGED_TICKS: u32 = 10;

/// 客户端通过已建立的 WebSocket 上行发送的视图订阅切换指令。
#[derive(Debug, Deserialize)]
struct ClientWsControlMessage {
    op: String,
    #[serde(default)]
    view: Option<String>,
}

/// 单个 WebSocket 连接的按需订阅视图状态与增量脏哈希游标。
#[derive(Debug, Default)]
pub struct WsScopedCursor {
    active_view: Option<String>,
    last_view_hash: Option<u64>,
    unchanged_ticks: u32,
}

impl WsScopedCursor {
    /// 根据握手查询参数初始化单连接的按需视图游标（为空则退回全量推送兼容模式）。
    pub fn new(initial_view: Option<String>) -> Self {
        Self {
            active_view: initial_view,
            last_view_hash: None,
            unchanged_ticks: 0,
        }
    }

    /// 切换客户端当前展示页面并清空历史哈希，以便立即推送新页面的首帧快照。
    pub fn switch_view(&mut self, next_view: String) {
        self.active_view = Some(next_view);
        self.last_view_hash = None;
        self.unchanged_ticks = 0;
    }

    /// 生成首帧或切页后的立即推送帧。
    pub fn build_immediate_frame(&mut self, full_raw: &str) -> Option<String> {
        if full_raw.is_empty() {
            return None;
        }
        let Some(ref view_id) = self.active_view else {
            return Some(full_raw.to_string());
        };
        let (scoped, new_hash) = build_scoped_ws_frame(full_raw, view_id, self.last_view_hash, true)?;
        self.last_view_hash = Some(new_hash);
        self.unchanged_ticks = 0;
        Some(scoped)
    }

    /// 生成周期性推送帧：当前视图业务字段未变时返回 `None` 跳过推送，满 10 拍发送一次轻量保活帧。
    pub fn build_periodic_frame(&mut self, full_raw: &str) -> Option<String> {
        if full_raw.is_empty() {
            return None;
        }
        let Some(ref view_id) = self.active_view else {
            return Some(full_raw.to_string());
        };
        self.unchanged_ticks = self.unchanged_ticks.saturating_add(1);
        let force_heartbeat = self.unchanged_ticks >= WS_HEARTBEAT_UNCHANGED_TICKS;
        let (scoped, new_hash) =
            build_scoped_ws_frame(full_raw, view_id, self.last_view_hash, force_heartbeat)?;
        self.last_view_hash = Some(new_hash);
        self.unchanged_ticks = 0;
        Some(scoped)
    }
}

/// 解析客户端发来的 `{"op":"subscribe","view":"<view_id>"}` 控制帧，校验通过后返回规范化视图 ID。
pub fn parse_ws_subscribe_view(raw_text: &str) -> Option<String> {
    let parsed: ClientWsControlMessage = serde_json::from_str(raw_text).ok()?;
    if !parsed.op.eq_ignore_ascii_case("subscribe") {
        return None;
    }
    normalize_view_id(parsed.view.as_deref())
}

/// 规范化查询参数或控制帧中的视图 ID，过滤空白与超长非法输入。
pub fn normalize_view_id(raw: Option<&str>) -> Option<String> {
    let trimmed = raw?.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_VIEW_ID_LEN {
        return None;
    }
    if !trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return None;
    }
    Some(trimmed.to_string())
}

/// 返回指定前端二级页面所需的顶层快照数据字段集合（全局轻量状态 `stats` 与 `risk` 始终随帧附带）。
pub fn view_data_keys(view: &str) -> &'static [&'static str] {
    match view {
        "adm-live-monitor" | "desk-live-monitor" => &[
            "live_strategies",
            "pool_conflicts",
            "exchange_ledger",
            "wallets",
            "positions",
            "recent_executions",
            "venue_health",
            "treasury",
        ],
        "adm-exchange-ledger" | "desk-exchange-ledger" => &[
            "exchange_ledger",
            "wallets",
            "venue_health",
        ],
        "adm-instances" => &[
            "instances",
            "live_strategies",
            "pool_conflicts",
            "account_pool_usage",
            "accounts",
            "fleet",
        ],
        "adm-leaderboard" => &["algorithm_stats"],
        "adm-quant-ml" | "desk-quant" => &["quant_feature_store"],
        "adm-accounts" => &["accounts", "account_pool_usage", "venue_health", "fleet"],
        "adm-rules" => &["rules", "accounts"],
        "adm-subscriptions" | "desk-ws" => &["subscriptions"],
        "adm-treasury" | "adm-hedge" => &["treasury", "wallets", "inventory_skew"],
        "adm-risk" | "adm-ceiling" | "adm-alerts" | "desk-shields" => &["venue_health", "alerts"],
        "adm-fleet" | "adm-placement" | "desk-fleet" => &["fleet"],
        "adm-cluster" | "desk-cluster" => &["cluster"],
        "adm-wizard" => &["treasury", "fleet", "venue_health"],
        "desk-overview" => &[
            "treasury",
            "pnl_curve",
            "instances",
            "live_strategies",
            "pool_conflicts",
            "venue_health",
        ],
        "desk-opportunities" => &["recent_opportunities"],
        "desk-leaderboard" => &["algorithm_stats", "recent_opportunities"],
        "desk-market" => &["books"],
        "desk-funding" => &["funding"],
        "desk-derivatives" => &["positions", "wallets", "exchange_ledger"],
        "desk-oms" => &[
            "recent_executions",
            "dust",
            "discovered_triangles",
            "exchange_ledger",
        ],
        "desk-waterfall" => &["waterfall", "alpha_decay"],
        "desk-decay" => &["alpha_decay"],
        _ => &["venue_health"],
    }
}

/// 计算当前视图关注数据的业务指纹，忽略每秒自增的 `uptime_secs` 与 `market_updates_total`，确保静态页零无效重推。
fn compute_scoped_business_hash(root: &Map<String, Value>, view: &str, keys: &[&str]) -> u64 {
    let mut hasher = DefaultHasher::new();
    view.hash(&mut hasher);
    if let Some(Value::Object(st)) = root.get("stats") {
        const CORE_STAT_KEYS: &[&str] = &[
            "execution_mode",
            "feed_mode",
            "config_version",
            "engine_paused",
            "trades_filled",
            "trades_rolled_back",
            "cumulative_pnl_usd",
            "cumulative_fees_usd",
            "open_positions_count",
            "unacknowledged_alerts_count",
        ];
        for &k in CORE_STAT_KEYS {
            if let Some(v) = st.get(k) {
                k.hash(&mut hasher);
                v.to_string().hash(&mut hasher);
            }
        }
        if matches!(view, "desk-opportunities" | "desk-leaderboard") {
            if let Some(v) = st.get("opportunities_detected") {
                v.to_string().hash(&mut hasher);
            }
        }
    }
    if let Some(rk) = root.get("risk") {
        rk.to_string().hash(&mut hasher);
    }
    for &k in keys {
        k.hash(&mut hasher);
        if let Some(v) = root.get(k) {
            v.to_string().hash(&mut hasher);
        }
    }
    hasher.finish()
}

/// 按前端当前展示页面裁剪全量快照并执行脏哈希去重；若业务内容未变且非强制心跳帧，返回 `None` 实现零字节发送。
pub fn build_scoped_ws_frame(
    full_raw: &str,
    view: &str,
    prev_hash: Option<u64>,
    force_send: bool,
) -> Option<(String, u64)> {
    let parsed: Value = serde_json::from_str(full_raw).ok()?;
    let root = parsed.as_object()?;
    let keys = view_data_keys(view);
    let new_hash = compute_scoped_business_hash(root, view, keys);
    if !force_send && prev_hash == Some(new_hash) {
        return None;
    }

    let mut out = Map::with_capacity(keys.len() + 4);
    out.insert("_partial".to_string(), Value::Bool(true));
    out.insert("_view".to_string(), Value::String(view.to_string()));
    if let Some(st) = root.get("stats") {
        out.insert("stats".to_string(), st.clone());
    }
    if let Some(rk) = root.get("risk") {
        out.insert("risk".to_string(), rk.clone());
    }
    for &k in keys {
        if let Some(v) = root.get(k) {
            out.insert(k.to_string(), v.clone());
        }
    }
    let payload = serde_json::to_string(&Value::Object(out)).ok()?;
    Some((payload, new_hash))
}
