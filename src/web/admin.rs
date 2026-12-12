use std::env;

use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::Json;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::json;
use uuid::Uuid;

use crate::config::{
    AlertsConfig, ExchangesConfig, ExecutionMode, FeedMode, PaperConfig, RiskConfig,
    StrategiesConfig, SystemConfig,
};
use crate::engine::ArbitrageEngine;
use crate::execution::live::UpdateCredentialsPayload;
use crate::positions::InventoryRebalancer;
use crate::security::{UserRole, UserSession};
use crate::types::ExchangeId;

fn expected_static_service_token() -> Option<String> {
    env::var("ARB_ADMIN_TOKEN")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

pub fn extract_provided_token(headers: &HeaderMap) -> Option<String> {
    if let Some(auth) = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
    {
        if let Some(token) = auth.strip_prefix("Bearer ") {
            let trimmed = token.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    if let Some(val) = headers.get("x-admin-token").and_then(|v| v.to_str().ok()) {
        let trimmed = val.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    None
}

pub fn resolve_token_session(
    provided_token: Option<&str>,
    engine: &ArbitrageEngine,
) -> Result<UserSession, (StatusCode, Json<serde_json::Value>)> {
    if let Some(expected_static) = expected_static_service_token() {
        if provided_token
            .is_some_and(|tok| crate::security::constant_time_eq_str(tok, &expected_static))
        {
            let now = chrono::Utc::now().timestamp_millis();
            return Ok(UserSession {
                session_id: "sid-service-token".to_string(),
                token: String::new(),
                username: "service_automation".to_string(),
                display_name: "Automation Service Token".to_string(),
                role: UserRole::SuperAdmin,
                portal: "admin".to_string(),
                created_at_ms: now,
                expires_at_ms: now + 86_400_000,
                totp_verified: true,
            });
        }
    }

    engine.rbac.resolve_session(provided_token).ok_or_else(|| {
        (
            StatusCode::UNAUTHORIZED,
            Json(json!({
                "ok": false,
                "auth_required": true,
                "error": "Unauthorized: please sign in with a valid account session (Authorization: Bearer <token>)"
            })),
        )
    })
}

pub fn resolve_request_session(
    headers: &HeaderMap,
    engine: &ArbitrageEngine,
) -> Result<UserSession, (StatusCode, Json<serde_json::Value>)> {
    let tok = extract_provided_token(headers);
    resolve_token_session(tok.as_deref(), engine)
}

pub fn require_mutation_session(
    headers: &HeaderMap,
    engine: &ArbitrageEngine,
) -> Result<UserSession, (StatusCode, Json<serde_json::Value>)> {
    let sess = resolve_request_session(headers, engine)?;
    if !sess.role.can_mutate_anything() {
        return Err((
            StatusCode::FORBIDDEN,
            Json(json!({
                "ok": false,
                "error": "RBAC Denied: Viewer accounts have strictly read-only observation access"
            })),
        ));
    }
    Ok(sess)
}

/// 校验调用方必须持有 `SuperAdmin`（系统超级管理员）会话权限，防止普通交易员或风控员越权修改网关/Webhook/用户体系。
pub fn require_super_admin_session(
    headers: &HeaderMap,
    engine: &ArbitrageEngine,
) -> Result<UserSession, (StatusCode, Json<serde_json::Value>)> {
    let sess = require_mutation_session(headers, engine)?;
    if !sess.role.can_manage_accounts_and_users() {
        return Err((
            StatusCode::FORBIDDEN,
            Json(json!({
                "ok": false,
                "error": "RBAC Denied: only SuperAdmin may modify gateway endpoints, alert webhooks, or system accounts"
            })),
        ));
    }
    Ok(sess)
}

/// 当请求体中的告警渠道地址或机器人 Token 含前端回显的 `****` 掩码时，自动合并保留已存储的真实凭据。
fn merge_alerts_masked_secrets(incoming: &mut AlertsConfig, existing: &AlertsConfig) {
    if incoming.feishu_webhook_url.contains("****") {
        incoming.feishu_webhook_url = existing.feishu_webhook_url.clone();
    }
    if incoming.slack_webhook_url.contains("****") {
        incoming.slack_webhook_url = existing.slack_webhook_url.clone();
    }
    if incoming.telegram_bot_token.contains("****") {
        incoming.telegram_bot_token = existing.telegram_bot_token.clone();
    }
}

pub fn build_role_permissions_json(role: UserRole) -> serde_json::Value {
    json!({
        "can_access_admin": role.can_access_admin_portal(),
        "can_access_desk": role.can_access_desk_portal(),
        "can_manage_accounts_and_users": role.can_manage_accounts_and_users(),
        "can_edit_risk_ceilings": role.can_edit_risk_ceilings(),
        "can_trade_or_edit_strategies": role.can_trade_or_edit_strategies(),
        "can_mutate_anything": role.can_mutate_anything(),
    })
}

pub async fn api_auth_status(
    headers: HeaderMap,
    State(engine): State<ArbitrageEngine>,
) -> impl IntoResponse {
    match resolve_request_session(&headers, &engine) {
        Ok(sess) => Json(json!({
            "ok": true,
            "auth_required": true,
            "authenticated": true,
            "session_id": sess.session_id,
            "username": sess.username,
            "display_name": sess.display_name,
            "role": sess.role,
            "portal": sess.portal,
            "expires_at_ms": sess.expires_at_ms,
            "permissions": build_role_permissions_json(sess.role),
        })),
        Err(_) => Json(json!({
            "ok": true,
            "auth_required": true,
            "authenticated": false,
        })),
    }
}

#[derive(Debug, Serialize)]
pub struct AdminConfigResponse {
    pub ok: bool,
    pub version: u64,
    pub runtime_file: Option<String>,
    pub sqlite_db: String,
    pub database_status: crate::persistence::DatabaseStatusSnapshot,
    pub config: SystemConfig,
    pub toml_raw: String,
}

pub async fn get_admin_config(
    headers: HeaderMap,
    State(engine): State<ArbitrageEngine>,
) -> impl IntoResponse {
    if let Err(err) = resolve_request_session(&headers, &engine) {
        return err.into_response();
    }
    let raw_db_cfg = engine.config_mgr.get().database;
    let db_status = engine.db.lightweight_status_snapshot(&raw_db_cfg);

    let cfg = engine.config_mgr.get_sanitized();
    let toml_raw = engine.config_mgr.export_toml().unwrap_or_default();
    Json(AdminConfigResponse {
        ok: true,
        version: engine.config_mgr.version(),
        runtime_file: engine.config_mgr.runtime_file_path(),
        sqlite_db: engine.db.db_path(),
        database_status: db_status,
        config: cfg,
        toml_raw,
    })
    .into_response()
}

/// 返回由启动环境变量决定的当前持久化存储状态只读快照（仅允许管理门户角色访问）。
pub async fn get_database_status(
    headers: HeaderMap,
    State(engine): State<ArbitrageEngine>,
) -> impl IntoResponse {
    let sess = match resolve_request_session(&headers, &engine) {
        Ok(s) => s,
        Err(err) => return err.into_response(),
    };
    if !sess.role.can_access_admin_portal() {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "ok": false, "error": "RBAC Denied: Admin portal permission required" })),
        )
            .into_response();
    }
    let db_cfg = engine.config_mgr.get().database;
    Json(json!({
        "ok": true,
        "status": engine.db.lightweight_status_snapshot(&db_cfg),
    }))
    .into_response()
}

pub async fn update_strategies_config(
    headers: HeaderMap,
    State(engine): State<ArbitrageEngine>,
    Json(payload): Json<StrategiesConfig>,
) -> impl IntoResponse {
    let sess = match require_mutation_session(&headers, &engine) {
        Ok(s) => s,
        Err(err) => return err.into_response(),
    };

    let summary = format!(
        "Updated strategies: spatial(min={}bps, skew_bias={}bps, ${}), funding(min_apr={}%, exit_apr={}%), triangular(min={}bps, cycles={})",
        payload.spatial.min_net_spread_bps,
        payload.spatial.inventory_skew_bias_bps,
        payload.spatial.target_notional_usd,
        payload.funding.min_annualized_yield_pct,
        payload.funding.auto_exit_annualized_yield_pct,
        payload.triangular.min_net_profit_bps,
        payload.triangular.cycles.len()
    );

    match engine
        .config_mgr
        .update_with_note(true, &sess.username, &summary, |cfg| {
            cfg.strategies = payload;
            Ok(())
        }) {
        Ok((ver, updated)) => {
            engine.risk_engine.clear_cooldown();
            engine.audit_store.record(
                sess.username,
                "strategies",
                "update_strategies",
                summary,
                ver,
            );
            (
                StatusCode::OK,
                Json(json!({
                    "ok": true,
                    "version": ver,
                    "config": updated,
                    "message": "Strategy engine parameters hot-applied and persisted"
                })),
            )
                .into_response()
        }
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": err.to_string() })),
        )
            .into_response(),
    }
}

#[derive(Debug, Deserialize)]
pub struct UpdateExchangesPayload {
    pub execution_mode: ExecutionMode,
    pub feed_mode: FeedMode,
    pub symbols: Vec<String>,
    pub exchanges: ExchangesConfig,
}

pub async fn update_exchanges_config(
    headers: HeaderMap,
    State(engine): State<ArbitrageEngine>,
    Json(payload): Json<UpdateExchangesPayload>,
) -> impl IntoResponse {
    let sess = match require_super_admin_session(&headers, &engine) {
        Ok(s) => s,
        Err(err) => return err.into_response(),
    };

    let has_registry_creds = engine
        .account_registry
        .list()
        .iter()
        .any(|a| a.enabled && a.has_api_credentials());

    if payload.execution_mode == ExecutionMode::Live
        && !engine.credential_vault.masked_status().any_live_ready
        && !has_registry_creds
    {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "ok": false,
                "error": "Safety guard: cannot switch execution_mode to 'live' before configuring at least one exchange API key & secret"
            })),
        )
            .into_response();
    }

    let cleaned_symbols: Vec<String> = payload
        .symbols
        .into_iter()
        .map(|s| s.trim().to_uppercase())
        .filter(|s| s.contains('/'))
        .collect();

    if cleaned_symbols.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(
                json!({ "ok": false, "error": "At least one valid BASE/QUOTE symbol is required" }),
            ),
        )
            .into_response();
    }

    let summary = format!(
        "Updated gateways & modes: exec={:?}, feed={:?}, symbols={}, binance={}, okx={}, bybit={}, astralx={}, hotcoin={}, hyperliquid={}",
        payload.execution_mode,
        payload.feed_mode,
        cleaned_symbols.len(),
        payload.exchanges.binance.enabled,
        payload.exchanges.okx.enabled,
        payload.exchanges.bybit.enabled,
        payload.exchanges.astralx.enabled,
        payload.exchanges.hotcoin.enabled,
        payload.exchanges.hyperliquid.enabled
    );

    match engine
        .config_mgr
        .update_with_note(true, &sess.username, &summary, |cfg| {
            cfg.execution_mode = payload.execution_mode;
            cfg.feed_mode = payload.feed_mode;
            cfg.symbols = cleaned_symbols;
            cfg.exchanges = payload.exchanges;
            Ok(())
        }) {
        Ok((ver, updated)) => {
            let _ = engine.reconcile_subscriptions();
            engine
                .audit_store
                .record(sess.username, "exchanges", "update_exchanges", summary, ver);
            (
                StatusCode::OK,
                Json(json!({
                    "ok": true,
                    "version": ver,
                    "config": updated,
                    "message": "Exchange gateways, fee schedules, and feed mode hot-applied"
                })),
            )
                .into_response()
        }
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": err.to_string() })),
        )
            .into_response(),
    }
}

pub async fn update_risk_config(
    headers: HeaderMap,
    State(engine): State<ArbitrageEngine>,
    Json(payload): Json<RiskConfig>,
) -> impl IntoResponse {
    let sess = match require_mutation_session(&headers, &engine) {
        Ok(s) => s,
        Err(err) => return err.into_response(),
    };

    // Enforce RiskOfficer hard ceiling if caller is QuantOperator
    if !sess.role.can_edit_risk_ceilings() {
        if let Err(err) = engine.risk_engine.enforce_ceiling_on_risk_config(&payload) {
            return (
                StatusCode::FORBIDDEN,
                Json(json!({ "ok": false, "error": err.to_string() })),
            )
                .into_response();
        }
    }

    let summary = format!(
        "Updated risk guardrails: max_order=${}, max_exp=${}, max_daily_dd=${}, max_skew={}%, max_fails={}",
        payload.max_order_notional_usd,
        payload.max_total_exposure_usd,
        payload.max_daily_drawdown_usd,
        payload.max_inventory_skew_pct,
        payload.max_consecutive_failures,
    );

    match engine
        .config_mgr
        .update_with_note(true, &sess.username, &summary, |cfg| {
            cfg.risk = payload;
            Ok(())
        }) {
        Ok((ver, updated)) => {
            engine
                .audit_store
                .record(sess.username, "risk", "update_risk", summary, ver);
            (
                StatusCode::OK,
                Json(json!({
                    "ok": true,
                    "version": ver,
                    "config": updated,
                    "message": "Risk & drawdown thresholds hot-applied and persisted"
                })),
            )
                .into_response()
        }
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": err.to_string() })),
        )
            .into_response(),
    }
}

pub async fn update_alerts_config(
    headers: HeaderMap,
    State(engine): State<ArbitrageEngine>,
    Json(mut payload): Json<AlertsConfig>,
) -> impl IntoResponse {
    let sess = match require_super_admin_session(&headers, &engine) {
        Ok(s) => s,
        Err(err) => return err.into_response(),
    };
    let existing = engine.config_mgr.get().alerts;
    merge_alerts_masked_secrets(&mut payload, &existing);

    match engine.config_mgr.update_with_note(
        true,
        &sess.username,
        "Updated alert notification channels",
        |cfg| {
            cfg.alerts = payload;
            Ok(())
        },
    ) {
        Ok((ver, updated)) => {
            engine.audit_store.record(
                sess.username,
                "alerts",
                "update_webhooks",
                "Updated notification webhook channels & alert triggers",
                ver,
            );
            (
                StatusCode::OK,
                Json(json!({
                    "ok": true,
                    "version": ver,
                    "config": updated,
                    "message": "Alert & Webhook settings saved"
                })),
            )
                .into_response()
        }
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": err.to_string() })),
        )
            .into_response(),
    }
}

pub async fn ack_all_alerts(
    headers: HeaderMap,
    State(engine): State<ArbitrageEngine>,
) -> impl IntoResponse {
    if let Err(err) = require_mutation_session(&headers, &engine) {
        return err.into_response();
    }
    engine.alert_mgr.acknowledge_all();
    Json(json!({ "ok": true, "message": "All alerts marked as acknowledged" })).into_response()
}

pub async fn send_test_alert(
    headers: HeaderMap,
    State(engine): State<ArbitrageEngine>,
    inline_payload: Option<Json<AlertsConfig>>,
) -> impl IntoResponse {
    let sess = match require_super_admin_session(&headers, &engine) {
        Ok(s) => s,
        Err(err) => return err.into_response(),
    };

    let existing = engine.config_mgr.get().alerts;
    let target_cfg = match inline_payload {
        Some(Json(mut draft)) => {
            merge_alerts_masked_secrets(&mut draft, &existing);
            draft.enabled = true;
            if let Err(err) = engine.config_mgr.update_with_note(
                true,
                &sess.username,
                "Saved alert channels during connectivity verification",
                |cfg| {
                    cfg.alerts = draft.clone();
                    Ok(())
                },
            ) {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "ok": false, "error": err.to_string() })),
                )
                    .into_response();
            }
            draft
        }
        None => existing,
    };

    match engine
        .alert_mgr
        .verify_channels_and_emit_test(&target_cfg)
        .await
    {
        Ok(channels) => (
            StatusCode::OK,
            Json(json!({
                "ok": true,
                "channels": channels,
                "message": format!("测试通知已成功送达：{}", channels.join(" / "))
            })),
        )
            .into_response(),
        Err(err_msg) => (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "ok": false,
                "error": err_msg
            })),
        )
            .into_response(),
    }
}

pub async fn close_position_handler(
    headers: HeaderMap,
    Path(pos_id): Path<Uuid>,
    State(engine): State<ArbitrageEngine>,
) -> impl IntoResponse {
    let sess = match require_mutation_session(&headers, &engine) {
        Ok(s) => s,
        Err(err) => return err.into_response(),
    };

    match engine
        .close_hedged_position(pos_id, "Manual operator unwind via Admin Console")
        .await
    {
        Ok(closed) => {
            engine.audit_store.record(
                sess.username,
                "positions",
                "close_position",
                format!(
                    "Closed {} {} hedged position (Net PnL: ${:.4})",
                    closed.exchange, closed.symbol, closed.net_pnl_usd
                ),
                engine.config_mgr.version(),
            );
            (
                StatusCode::OK,
                Json(json!({
                    "ok": true,
                    "position": closed,
                    "message": format!("Dual-leg unwind completed (Net PnL: ${:.4})", closed.net_pnl_usd)
                })),
            )
                .into_response()
        }
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": err.to_string() })),
        )
            .into_response(),
    }
}

/// 一键平掉当前全部实盘永续仓位（直连 Binance + Hyperliquid 发送 reduceOnly 市价平仓单）并清理本地持仓记录。
pub async fn close_all_positions_handler(
    headers: HeaderMap,
    State(engine): State<ArbitrageEngine>,
) -> impl IntoResponse {
    let sess = match require_mutation_session(&headers, &engine) {
        Ok(s) => s,
        Err(err) => return err.into_response(),
    };

    let live_exec = crate::execution::live::LiveRestExecutor::new(
        engine.config_mgr.clone(),
        engine.build_effective_credential_vault(),
        engine.store.clone(),
        engine.portfolio.clone(),
    );
    let flatten = if engine.config_mgr.get().execution_mode == crate::config::ExecutionMode::Live {
        live_exec.flatten_all_live_perp_positions().await
    } else {
        crate::execution::live::LiveFlattenReport::default()
    };
    let local_closed = engine
        .position_mgr
        .mark_all_open_positions_closed("Manual operator close-all via Admin Console");

    let summary = format!(
        "一键全平完成：Binance 平仓 {} 笔、Hyperliquid 平仓 {} 笔、本地记录归档 {} 笔{}",
        flatten.binance_closed,
        flatten.hyperliquid_closed,
        local_closed,
        if flatten.errors.is_empty() {
            String::new()
        } else {
            format!("（异常 {} 项：{}）", flatten.errors.len(), flatten.errors.join("; "))
        }
    );
    engine.audit_store.record(
        sess.username,
        "positions",
        "close_all_positions",
        summary.clone(),
        engine.config_mgr.version(),
    );

    (
        StatusCode::OK,
        Json(json!({
            "ok": flatten.errors.is_empty(),
            "binance_closed": flatten.binance_closed,
            "hyperliquid_closed": flatten.hyperliquid_closed,
            "local_closed": local_closed,
            "closed_orders": flatten.closed_orders,
            "errors": flatten.errors,
            "message": summary,
        })),
    )
        .into_response()
}

pub async fn settle_funding_handler(
    headers: HeaderMap,
    State(engine): State<ArbitrageEngine>,
) -> impl IntoResponse {
    let sess = match require_mutation_session(&headers, &engine) {
        Ok(s) => s,
        Err(err) => return err.into_response(),
    };
    let collected = engine.settle_open_funding();
    engine.audit_store.record(
        sess.username,
        "positions",
        "settle_funding",
        format!(
            "Settled 8h funding interval across open positions (+${:.4})",
            collected
        ),
        engine.config_mgr.version(),
    );
    Json(json!({
        "ok": true,
        "collected_usd": collected,
        "message": format!("8h funding cycle settled across open hedges (+${:.4} USDT)", collected)
    }))
    .into_response()
}

#[derive(Debug, Deserialize)]
pub struct RebalanceTransferRequest {
    pub from_exchange: ExchangeId,
    pub to_exchange: ExchangeId,
    pub asset: String,
    pub amount: Decimal,
}

pub async fn execute_rebalance_handler(
    headers: HeaderMap,
    State(engine): State<ArbitrageEngine>,
    Json(req): Json<RebalanceTransferRequest>,
) -> impl IntoResponse {
    let sess = match require_mutation_session(&headers, &engine) {
        Ok(s) => s,
        Err(err) => return err.into_response(),
    };

    if engine.config_mgr.get().execution_mode == ExecutionMode::Live {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "ok": false,
                "error": "On-chain withdrawals are disabled by trade-only API key security policy; execute transfer on exchange sub-account portal"
            })),
        )
            .into_response();
    }

    let asset = req.asset.trim().to_uppercase();
    match InventoryRebalancer::execute_paper_rebalance(
        &engine.portfolio,
        req.from_exchange,
        req.to_exchange,
        &asset,
        req.amount,
    ) {
        Ok(()) => {
            engine.audit_store.record(
                sess.username,
                "rebalance",
                "transfer_rebalance",
                format!(
                    "Rebalanced {} {} from {} -> {}",
                    req.amount, asset, req.from_exchange, req.to_exchange
                ),
                engine.config_mgr.version(),
            );
            (
                StatusCode::OK,
                Json(json!({
                    "ok": true,
                    "message": format!("Transferred {} {} from {} to {}", req.amount, asset, req.from_exchange, req.to_exchange)
                })),
            )
                .into_response()
        }
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": err.to_string() })),
        )
            .into_response(),
    }
}

#[derive(Debug, Deserialize)]
pub struct ExecutionsQuery {
    pub strategy: Option<String>,
    pub status: Option<String>,
    pub limit: Option<usize>,
}

pub async fn query_sqlite_executions(
    headers: HeaderMap,
    Query(q): Query<ExecutionsQuery>,
    State(engine): State<ArbitrageEngine>,
) -> impl IntoResponse {
    if let Err(err) = resolve_request_session(&headers, &engine) {
        return err.into_response();
    }
    let strat = q
        .strategy
        .as_deref()
        .filter(|s| !s.is_empty() && *s != "all");
    let st = q.status.as_deref().filter(|s| !s.is_empty() && *s != "all");
    let lim = q.limit.unwrap_or(100).min(500);

    let rows = engine
        .db
        .query_executions(strat, st, lim)
        .unwrap_or_default();
    Json(json!({ "ok": true, "executions": rows })).into_response()
}

#[derive(Debug, Deserialize)]
pub struct ImportTomlPayload {
    pub toml: String,
}

pub async fn import_toml_config(
    headers: HeaderMap,
    State(engine): State<ArbitrageEngine>,
    Json(payload): Json<ImportTomlPayload>,
) -> impl IntoResponse {
    let sess = match require_mutation_session(&headers, &engine) {
        Ok(s) => s,
        Err(err) => return err.into_response(),
    };
    if !sess.role.can_manage_accounts_and_users() {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "ok": false, "error": "RBAC Denied: only SuperAdmin may import full TOML configurations" })),
        )
            .into_response();
    }

    match engine.config_mgr.import_toml(&payload.toml, true) {
        Ok((ver, updated)) => {
            if updated.execution_mode == ExecutionMode::Live
                && !engine.credential_vault.masked_status().any_live_ready
            {
                let _ = engine.config_mgr.update_with(true, |c| {
                    c.execution_mode = ExecutionMode::Paper;
                    Ok(())
                });
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({
                        "ok": false,
                        "error": "Imported config requested 'live' mode without API credentials; reverted to 'paper'"
                    })),
                )
                    .into_response();
            }
            engine.audit_store.record(
                sess.username,
                "system",
                "import_toml",
                "Imported full TOML configuration snapshot",
                ver,
            );
            (
                StatusCode::OK,
                Json(json!({
                    "ok": true,
                    "version": ver,
                    "config": updated,
                    "message": "TOML configuration imported and persisted"
                })),
            )
                .into_response()
        }
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": err.to_string() })),
        )
            .into_response(),
    }
}

pub async fn reset_factory_config(
    headers: HeaderMap,
    State(engine): State<ArbitrageEngine>,
) -> impl IntoResponse {
    let sess = match require_mutation_session(&headers, &engine) {
        Ok(s) => s,
        Err(err) => return err.into_response(),
    };
    if !sess.role.can_manage_accounts_and_users() {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "ok": false, "error": "RBAC Denied: only SuperAdmin may reset factory configuration" })),
        )
            .into_response();
    }

    match engine.config_mgr.reset_to_factory_default(true) {
        Ok((ver, cfg)) => {
            engine.risk_engine.reset_circuit_breaker();
            engine.risk_engine.clear_cooldown();
            engine.audit_store.record(
                sess.username,
                "system",
                "reset_factory_defaults",
                "Restored factory default configuration (config/default.toml)",
                ver,
            );
            (
                StatusCode::OK,
                Json(json!({
                    "ok": true,
                    "version": ver,
                    "config": cfg,
                    "message": "Factory default configuration restored"
                })),
            )
                .into_response()
        }
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": err.to_string() })),
        )
            .into_response(),
    }
}

pub async fn get_credentials_status(
    headers: HeaderMap,
    State(engine): State<ArbitrageEngine>,
) -> impl IntoResponse {
    if let Err(err) = resolve_request_session(&headers, &engine) {
        return err.into_response();
    }
    Json(engine.credential_vault.masked_status()).into_response()
}

pub async fn update_credentials(
    headers: HeaderMap,
    State(engine): State<ArbitrageEngine>,
    Json(payload): Json<UpdateCredentialsPayload>,
) -> impl IntoResponse {
    let sess = match require_mutation_session(&headers, &engine) {
        Ok(s) => s,
        Err(err) => return err.into_response(),
    };
    if !sess.role.can_manage_accounts_and_users() {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "ok": false, "error": "RBAC Denied: only SuperAdmin may modify exchange API credentials" })),
        )
            .into_response();
    }

    let cleared = payload.clear_exchange;
    engine.credential_vault.update(payload);
    let status = engine.credential_vault.masked_status();

    let summary = if let Some(ex) = cleared {
        format!("Cleared API credentials for {}", ex)
    } else {
        format!(
            "Updated exchange API credentials (configured: binance={}, okx={}, bybit={}, astralx={}, hotcoin={}, hyperliquid={})",
            status.binance_configured,
            status.okx_configured,
            status.bybit_configured,
            status.astralx_configured,
            status.hotcoin_configured,
            status.hyperliquid_configured
        )
    };

    engine.audit_store.record(
        sess.username,
        "security",
        "update_credentials",
        summary,
        engine.config_mgr.version(),
    );

    Json(json!({
        "ok": true,
        "credentials": status,
        "message": "Exchange API credentials updated in memory vault"
    }))
    .into_response()
}

#[derive(Debug, Deserialize)]
pub struct SetBalancePayload {
    pub exchange: ExchangeId,
    pub asset: String,
    pub amount: Decimal,
}

pub async fn set_wallet_balance(
    headers: HeaderMap,
    State(engine): State<ArbitrageEngine>,
    Json(payload): Json<SetBalancePayload>,
) -> impl IntoResponse {
    let sess = match require_mutation_session(&headers, &engine) {
        Ok(s) => s,
        Err(err) => return err.into_response(),
    };
    if payload.amount < Decimal::ZERO {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "Balance amount cannot be negative" })),
        )
            .into_response();
    }

    let asset = payload.asset.trim().to_uppercase();
    engine
        .portfolio
        .set_spot_balance(payload.exchange, &asset, payload.amount);

    engine.audit_store.record(
        sess.username,
        "portfolio",
        "set_balance",
        format!(
            "Set {} {} balance to {}",
            payload.exchange, asset, payload.amount
        ),
        engine.config_mgr.version(),
    );

    Json(json!({
        "ok": true,
        "wallets": engine.portfolio.snapshot_wallets(&engine.store),
        "message": format!("Updated {} {} balance", payload.exchange, asset)
    }))
    .into_response()
}

pub async fn reset_paper_portfolio(
    headers: HeaderMap,
    State(engine): State<ArbitrageEngine>,
    payload: Option<Json<PaperConfig>>,
) -> impl IntoResponse {
    let sess = match require_mutation_session(&headers, &engine) {
        Ok(s) => s,
        Err(err) => return err.into_response(),
    };

    if let Some(Json(new_paper)) = payload {
        let _ = engine.config_mgr.update_with(true, |cfg| {
            cfg.paper = new_paper;
            Ok(())
        });
    }

    let cfg = engine.config_mgr.get();
    engine
        .portfolio
        .reset_to_paper_config(&cfg.paper, &ExchangeId::ALL);
    engine.position_mgr.clear_all();

    engine.audit_store.record(
        sess.username,
        "portfolio",
        "reset_portfolio",
        format!(
            "Reset all paper exchange wallets (USDT={}, BTC={}, ETH={}, SOL={})",
            cfg.paper.initial_usdt,
            cfg.paper.initial_btc,
            cfg.paper.initial_eth,
            cfg.paper.initial_sol
        ),
        engine.config_mgr.version(),
    );

    Json(json!({
        "ok": true,
        "wallets": engine.portfolio.snapshot_wallets(&engine.store),
        "message": "Paper trading wallets & perp hedges reset"
    }))
    .into_response()
}

pub async fn clear_telemetry(
    headers: HeaderMap,
    State(engine): State<ArbitrageEngine>,
) -> impl IntoResponse {
    let sess = match require_mutation_session(&headers, &engine) {
        Ok(s) => s,
        Err(err) => return err.into_response(),
    };
    engine.clear_telemetry_history();
    engine.audit_store.record(
        sess.username,
        "operations",
        "clear_telemetry",
        "Cleared runtime PnL curve and execution telemetry buffer",
        engine.config_mgr.version(),
    );
    Json(json!({ "ok": true, "message": "Execution history and PnL counters reset" }))
        .into_response()
}

#[derive(Debug, Default, Deserialize)]
pub struct ExportTicketQuery {
    pub ticket: Option<String>,
}

pub async fn export_executions_csv(
    headers: HeaderMap,
    Query(q): Query<ExportTicketQuery>,
    State(engine): State<ArbitrageEngine>,
) -> impl IntoResponse {
    let tok = q.ticket.or_else(|| extract_provided_token(&headers));
    if let Err(err) = resolve_token_session(tok.as_deref(), &engine) {
        return err.into_response();
    }
    let csv = engine.export_executions_csv();
    (
        [
            (header::CONTENT_TYPE, "text/csv; charset=utf-8"),
            (
                header::CONTENT_DISPOSITION,
                "attachment; filename=\"arbitrage_executions.csv\"",
            ),
        ],
        csv,
    )
        .into_response()
}

pub async fn get_audit_logs(
    headers: HeaderMap,
    State(engine): State<ArbitrageEngine>,
) -> impl IntoResponse {
    if let Err(err) = resolve_request_session(&headers, &engine) {
        return err.into_response();
    }
    Json(json!({
        "ok": true,
        "entries": engine.audit_store.recent_entries()
    }))
    .into_response()
}
