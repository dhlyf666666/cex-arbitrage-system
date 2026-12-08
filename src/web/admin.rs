use std::env;

use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::Json;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::json;
use uuid::Uuid;

use crate::alerts::AlertSeverity;
use crate::config::{
    AlertsConfig, ExchangesConfig, ExecutionMode, FeedMode, PaperConfig, RiskConfig,
    StrategiesConfig, SystemConfig,
};
use crate::engine::ArbitrageEngine;
use crate::execution::live::UpdateCredentialsPayload;
use crate::positions::InventoryRebalancer;
use crate::security::{UserRole, UserSession};
use crate::types::ExchangeId;

fn expected_admin_token() -> Option<String> {
    env::var("ARB_ADMIN_TOKEN")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

pub fn extract_provided_token(headers: &HeaderMap) -> Option<String> {
    if let Some(val) = headers.get("x-admin-token").and_then(|v| v.to_str().ok()) {
        let trimmed = val.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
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
    None
}

pub fn resolve_request_session(
    headers: &HeaderMap,
    engine: &ArbitrageEngine,
) -> Result<UserSession, (StatusCode, Json<serde_json::Value>)> {
    let tok = extract_provided_token(headers);
    let sim_role = headers
        .get("x-simulated-role")
        .and_then(|v| v.to_str().ok());

    if let Some(expected) = expected_admin_token() {
        if tok.as_deref() != Some(expected.as_str())
            && !tok
                .as_deref()
                .map(|t| t.starts_with("sess-"))
                .unwrap_or(false)
        {
            return Err((
                StatusCode::UNAUTHORIZED,
                Json(json!({
                    "ok": false,
                    "error": "Unauthorized: valid Admin Token or RBAC Session required"
                })),
            ));
        }
    }

    engine
        .rbac
        .resolve_session(tok.as_deref(), sim_role)
        .ok_or_else(|| {
            (
                StatusCode::UNAUTHORIZED,
                Json(json!({
                    "ok": false,
                    "error": "Unauthorized: login session required"
                })),
            )
        })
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
                "error": "RBAC Denied: Viewer role has read-only audit access"
            })),
        ));
    }
    Ok(sess)
}

pub fn verify_admin(headers: &HeaderMap) -> Result<String, (StatusCode, Json<serde_json::Value>)> {
    if let Some("viewer") = headers
        .get("x-simulated-role")
        .and_then(|v| v.to_str().ok())
    {
        return Err((
            StatusCode::FORBIDDEN,
            Json(json!({
                "ok": false,
                "error": "RBAC Denied: Viewer role cannot execute control mutations"
            })),
        ));
    }

    let actor = headers
        .get("x-admin-actor")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "operator".to_string());

    let Some(expected) = expected_admin_token() else {
        return Ok(actor);
    };

    match extract_provided_token(headers) {
        Some(provided) if provided == expected || provided.starts_with("sess-") => Ok(actor),
        _ => Err((
            StatusCode::UNAUTHORIZED,
            Json(json!({
                "ok": false,
                "error": "Unauthorized: valid Admin Token required (X-Admin-Token or Authorization: Bearer)"
            })),
        )),
    }
}

pub async fn api_auth_status(
    headers: HeaderMap,
    State(engine): State<ArbitrageEngine>,
) -> impl IntoResponse {
    let required = expected_admin_token().is_some() || engine.rbac.is_login_required();
    let sess_res = resolve_request_session(&headers, &engine);
    let role = sess_res
        .as_ref()
        .map(|s| s.role)
        .unwrap_or(UserRole::Viewer);
    let username = sess_res
        .as_ref()
        .map(|s| s.username.clone())
        .unwrap_or_else(|_| "anonymous".to_string());
    Json(json!({
        "auth_required": required,
        "authenticated": sess_res.is_ok(),
        "username": username,
        "role": role,
    }))
}

#[derive(Debug, Serialize)]
pub struct AdminConfigResponse {
    pub ok: bool,
    pub version: u64,
    pub runtime_file: Option<String>,
    pub sqlite_db: String,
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
    let cfg = engine.config_mgr.get();
    let toml_raw = engine.config_mgr.export_toml().unwrap_or_default();
    Json(AdminConfigResponse {
        ok: true,
        version: engine.config_mgr.version(),
        runtime_file: engine.config_mgr.runtime_file_path(),
        sqlite_db: engine.db.db_path().to_string(),
        config: cfg,
        toml_raw,
    })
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
    let sess = match require_mutation_session(&headers, &engine) {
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
        "Updated gateways & modes: exec={:?}, feed={:?}, symbols={}, binance={}, okx={}, bybit={}",
        payload.execution_mode,
        payload.feed_mode,
        cleaned_symbols.len(),
        payload.exchanges.binance.enabled,
        payload.exchanges.okx.enabled,
        payload.exchanges.bybit.enabled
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
    Json(payload): Json<AlertsConfig>,
) -> impl IntoResponse {
    let actor = match verify_admin(&headers) {
        Ok(a) => a,
        Err(err) => return err.into_response(),
    };

    match engine.config_mgr.update_with(true, |cfg| {
        cfg.alerts = payload;
        Ok(())
    }) {
        Ok((ver, updated)) => {
            engine.audit_store.record(
                actor,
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
    if let Err(err) = verify_admin(&headers) {
        return err.into_response();
    }
    engine.alert_mgr.acknowledge_all();
    Json(json!({ "ok": true, "message": "All alerts marked as acknowledged" })).into_response()
}

pub async fn send_test_alert(
    headers: HeaderMap,
    State(engine): State<ArbitrageEngine>,
) -> impl IntoResponse {
    if let Err(err) = verify_admin(&headers) {
        return err.into_response();
    }
    engine.alert_mgr.emit(
        AlertSeverity::Info,
        "test",
        "Webhook & Alert CenterConnectivity Test",
        "Operator triggered manual alert verification from Admin Console.",
    );
    Json(json!({ "ok": true, "message": "Test alert emitted & dispatched to configured webhooks" }))
        .into_response()
}

pub async fn close_position_handler(
    headers: HeaderMap,
    Path(pos_id): Path<Uuid>,
    State(engine): State<ArbitrageEngine>,
) -> impl IntoResponse {
    let actor = match verify_admin(&headers) {
        Ok(a) => a,
        Err(err) => return err.into_response(),
    };

    match engine
        .close_hedged_position(pos_id, "Manual operator unwind via Positions Desk")
        .await
    {
        Ok(closed) => {
            engine.audit_store.record(
                actor,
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

pub async fn settle_funding_handler(
    headers: HeaderMap,
    State(engine): State<ArbitrageEngine>,
) -> impl IntoResponse {
    let actor = match verify_admin(&headers) {
        Ok(a) => a,
        Err(err) => return err.into_response(),
    };
    let collected = engine.settle_open_funding();
    engine.audit_store.record(
        actor,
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
    let actor = match verify_admin(&headers) {
        Ok(a) => a,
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
                actor,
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
    if let Err(err) = verify_admin(&headers) {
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
    let actor = match verify_admin(&headers) {
        Ok(a) => a,
        Err(err) => return err.into_response(),
    };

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
                actor,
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
    let actor = match verify_admin(&headers) {
        Ok(a) => a,
        Err(err) => return err.into_response(),
    };

    match engine.config_mgr.reset_to_factory_default(true) {
        Ok((ver, cfg)) => {
            engine.risk_engine.reset_circuit_breaker();
            engine.risk_engine.clear_cooldown();
            engine.audit_store.record(
                actor,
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
    if let Err(err) = verify_admin(&headers) {
        return err.into_response();
    }
    Json(engine.credential_vault.masked_status()).into_response()
}

pub async fn update_credentials(
    headers: HeaderMap,
    State(engine): State<ArbitrageEngine>,
    Json(payload): Json<UpdateCredentialsPayload>,
) -> impl IntoResponse {
    let actor = match verify_admin(&headers) {
        Ok(a) => a,
        Err(err) => return err.into_response(),
    };

    let cleared = payload.clear_exchange;
    engine.credential_vault.update(payload);
    let status = engine.credential_vault.masked_status();

    let summary = if let Some(ex) = cleared {
        format!("Cleared API credentials for {}", ex)
    } else {
        format!(
            "Updated exchange API credentials (configured: binance={}, okx={}, bybit={})",
            status.binance_configured, status.okx_configured, status.bybit_configured
        )
    };

    engine.audit_store.record(
        actor,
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
    let actor = match verify_admin(&headers) {
        Ok(a) => a,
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
        actor,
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
    let actor = match verify_admin(&headers) {
        Ok(a) => a,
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
        actor,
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
    let actor = match verify_admin(&headers) {
        Ok(a) => a,
        Err(err) => return err.into_response(),
    };
    engine.clear_telemetry_history();
    engine.audit_store.record(
        actor,
        "operations",
        "clear_telemetry",
        "Cleared runtime PnL curve and execution telemetry buffer",
        engine.config_mgr.version(),
    );
    Json(json!({ "ok": true, "message": "Execution history and PnL counters reset" }))
        .into_response()
}

pub async fn export_executions_csv(
    headers: HeaderMap,
    State(engine): State<ArbitrageEngine>,
) -> impl IntoResponse {
    if let Err(err) = verify_admin(&headers) {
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
    if let Err(err) = verify_admin(&headers) {
        return err.into_response();
    }
    Json(json!({
        "ok": true,
        "entries": engine.audit_store.recent_entries()
    }))
    .into_response()
}
