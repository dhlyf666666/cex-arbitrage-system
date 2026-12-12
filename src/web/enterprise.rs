use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::Json;
use rust_decimal::Decimal;
use rust_decimal_macros::dec;
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;

use crate::accounts::{CredentialAccess, UpsertAccountPayload};
use crate::backtest::BacktestRequest;
use crate::catalog::{CatalogFilterQuery, InstrumentSpec};
use crate::engine::ArbitrageEngine;
use crate::risk::MasterRiskCeiling;
use crate::rules::{
    InstanceLifecycleStage, RuleAndInstanceEngine, StrategyInstance, SymbolRoutingRule,
};
use crate::security::{AdminLoginOutcome, UserRole, UserSession};
use crate::subscription::SubscriptionGovernorConfig;
use crate::types::{ExchangeId, InstrumentType};
use crate::web::admin::{
    build_role_permissions_json, extract_provided_token, require_mutation_session,
    require_super_admin_session, resolve_request_session,
};

const BENCHMARK_MAX_PAIRS: usize = 2_000;
const BENCHMARK_MAX_STRATEGIES: usize = 250;
const BENCHMARK_MAX_SHARDS: usize = 32;
const BENCHMARK_MAX_BURST_TICKS: u64 = 250_000;

/// 从反向代理请求头提取客户端来源 IP 作用域，用于将登录防爆破锁定隔离在 `(IP, username)` 维度。
fn extract_client_ip_scope(headers: &HeaderMap) -> String {
    if let Some(real_ip) = headers.get("x-real-ip").and_then(|v| v.to_str().ok()) {
        let trimmed = real_ip.trim();
        if !trimmed.is_empty() {
            return trimmed.chars().take(64).collect();
        }
    }
    if let Some(xff) = headers.get("x-forwarded-for").and_then(|v| v.to_str().ok()) {
        if let Some(first) = xff.split(',').next() {
            let trimmed = first.trim();
            if !trimmed.is_empty() {
                return trimmed.chars().take(64).collect();
            }
        }
    }
    "local".to_string()
}

// --- 1. Enterprise RBAC Login, Logout, Password Lifecycle & User/Session Governance ---

#[derive(Debug, Deserialize)]
pub struct LoginRequest {
    pub username: String,
    pub password: String,
    #[serde(default)]
    pub totp_code: Option<String>,
}

/// 统一组装管理台完成双重认证后的登录响应并写入安全审计日志。
fn finalize_admin_authenticated_response(
    engine: &ArbitrageEngine,
    session: UserSession,
    audit_action: &'static str,
) -> axum::response::Response {
    engine.audit_store.record(
        session.username.clone(),
        "security",
        audit_action,
        format!(
            "Authenticated into Admin Console with 2FA (role={:?}, session={})",
            session.role, session.session_id
        ),
        engine.config_mgr.version(),
    );
    let perms = build_role_permissions_json(session.role);
    (
        StatusCode::OK,
        Json(json!({
            "ok": true,
            "totp_required": false,
            "session": session,
            "permissions": perms
        })),
    )
        .into_response()
}

/// 将登录与 Google Authenticator 校验错误映射为标准 HTTP 状态码。
fn map_auth_error_status(msg: &str) -> StatusCode {
    if msg.contains("Access Denied") {
        StatusCode::FORBIDDEN
    } else if msg.contains("temporarily locked") {
        StatusCode::TOO_MANY_REQUESTS
    } else {
        StatusCode::UNAUTHORIZED
    }
}

/// 将首步身份认证结果（密码或 Passkey）统一转换为标准登录/GA 挑战 HTTP 响应。
fn format_admin_login_outcome(
    engine: &ArbitrageEngine,
    outcome: AdminLoginOutcome,
    audit_action: &'static str,
) -> axum::response::Response {
    match outcome {
        AdminLoginOutcome::Authenticated(session) => {
            finalize_admin_authenticated_response(engine, session, audit_action)
        }
        AdminLoginOutcome::TotpSetupRequired {
            challenge_token,
            username,
            display_name,
            role,
            secret_base32,
            otpauth_uri,
        } => (
            StatusCode::OK,
            Json(json!({
                "ok": true,
                "totp_required": true,
                "setup_required": true,
                "challenge_token": challenge_token,
                "username": username,
                "display_name": display_name,
                "role": role,
                "secret_base32": secret_base32,
                "otpauth_uri": otpauth_uri
            })),
        )
            .into_response(),
        AdminLoginOutcome::TotpVerifyRequired {
            challenge_token,
            username,
            display_name,
            role,
        } => (
            StatusCode::OK,
            Json(json!({
                "ok": true,
                "totp_required": true,
                "setup_required": false,
                "challenge_token": challenge_token,
                "username": username,
                "display_name": display_name,
                "role": role
            })),
        )
            .into_response(),
    }
}

pub async fn api_login(
    headers: HeaderMap,
    State(engine): State<ArbitrageEngine>,
    Json(req): Json<LoginRequest>,
) -> impl IntoResponse {
    let client_scope = extract_client_ip_scope(&headers);
    match engine.rbac.authenticate_admin_login(
        &req.username,
        &req.password,
        req.totp_code.as_deref(),
        &client_scope,
    ) {
        Ok(outcome) => format_admin_login_outcome(&engine, outcome, "admin_login"),
        Err(err) => {
            let msg = err.to_string();
            engine.audit_store.record(
                req.username.trim().to_lowercase(),
                "security",
                "admin_login_failed",
                format!("Rejected Admin Console login attempt: {}", msg),
                engine.config_mgr.version(),
            );
            (
                map_auth_error_status(&msg),
                Json(json!({ "ok": false, "error": msg })),
            )
                .into_response()
        }
    }
}

/// 从请求体或 `Origin` 头解析 WebAuthn `rp_id`。
fn resolve_request_rp_id(headers: &HeaderMap, req_rp_id: Option<&str>) -> String {
    if let Some(rp) = req_rp_id.map(str::trim).filter(|s| !s.is_empty()) {
        return rp.to_string();
    }
    headers
        .get(axum::http::header::ORIGIN)
        .and_then(|v| v.to_str().ok())
        .and_then(|o| url::Url::parse(o).ok())
        .and_then(|u| u.host_str().map(String::from))
        .unwrap_or_else(|| "localhost".to_string())
}

#[derive(Debug, Deserialize)]
pub struct PasskeyLoginOptionsRequest {
    #[serde(default)]
    pub username: Option<String>,
    #[serde(default)]
    pub rp_id: Option<String>,
}

/// 签发管理台 Passkey 登录挑战（无需预先输入密码；未填用户名时允许免输账号一键登录）。
pub async fn api_passkey_login_options(
    headers: HeaderMap,
    State(engine): State<ArbitrageEngine>,
    Json(req): Json<PasskeyLoginOptionsRequest>,
) -> impl IntoResponse {
    let client_scope = extract_client_ip_scope(&headers);
    let rp_id = resolve_request_rp_id(&headers, req.rp_id.as_deref());
    match engine
        .rbac
        .begin_passkey_login(req.username.as_deref(), &rp_id, "admin", &client_scope)
    {
        Ok((challenge_id, challenge, rp_id, allow_ids)) => {
            let allow_credentials: Vec<_> = allow_ids
                .into_iter()
                .map(|id| json!({ "type": "public-key", "id": id }))
                .collect();
            (
                StatusCode::OK,
                Json(json!({
                    "ok": true,
                    "challenge_id": challenge_id,
                    "publicKey": {
                        "challenge": challenge,
                        "rpId": rp_id,
                        "timeout": 120000,
                        "userVerification": "required",
                        "allowCredentials": allow_credentials
                    }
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
pub struct PasskeyLoginVerifyRequest {
    pub challenge_id: String,
    pub credential_id: String,
    pub client_data_json: String,
    pub authenticator_data: String,
    pub signature: String,
    #[serde(default)]
    pub totp_code: Option<String>,
}

/// 校验 Passkey 登录断言签名，验签通过后原样进入 Google Authenticator 二步认证流程。
pub async fn api_passkey_login_verify(
    headers: HeaderMap,
    State(engine): State<ArbitrageEngine>,
    Json(req): Json<PasskeyLoginVerifyRequest>,
) -> impl IntoResponse {
    let client_scope = extract_client_ip_scope(&headers);
    match engine.rbac.complete_passkey_login(
        &req.challenge_id,
        &req.credential_id,
        &req.client_data_json,
        &req.authenticator_data,
        &req.signature,
        req.totp_code.as_deref(),
        &client_scope,
    ) {
        Ok(outcome) => format_admin_login_outcome(&engine, outcome, "admin_passkey_login"),
        Err(err) => {
            let msg = err.to_string();
            engine.audit_store.record(
                "passkey_login".to_string(),
                "security",
                "admin_passkey_login_failed",
                format!("Rejected Passkey login assertion: {}", msg),
                engine.config_mgr.version(),
            );
            (
                map_auth_error_status(&msg),
                Json(json!({ "ok": false, "error": msg })),
            )
                .into_response()
        }
    }
}

/// 查询当前已登录账号绑定的 Passkey 设备列表。
pub async fn api_passkey_list(
    headers: HeaderMap,
    State(engine): State<ArbitrageEngine>,
) -> impl IntoResponse {
    let sess = match resolve_request_session(&headers, &engine) {
        Ok(s) => s,
        Err(err) => return err.into_response(),
    };
    let passkeys = engine.rbac.list_user_passkeys(&sess.username);
    (
        StatusCode::OK,
        Json(json!({ "ok": true, "passkeys": passkeys })),
    )
        .into_response()
}

#[derive(Debug, Deserialize)]
pub struct PasskeyRegisterOptionsRequest {
    #[serde(default)]
    pub rp_id: Option<String>,
}

/// 为当前已登录账号生成 Passkey 绑定注册参数（ES256 / 要求平台验证与常驻密钥优先）。
pub async fn api_passkey_register_options(
    headers: HeaderMap,
    State(engine): State<ArbitrageEngine>,
    Json(req): Json<PasskeyRegisterOptionsRequest>,
) -> impl IntoResponse {
    let sess = match resolve_request_session(&headers, &engine) {
        Ok(s) => s,
        Err(err) => return err.into_response(),
    };
    let client_scope = extract_client_ip_scope(&headers);
    let rp_id = resolve_request_rp_id(&headers, req.rp_id.as_deref());
    match engine
        .rbac
        .begin_passkey_registration(&sess.username, &rp_id, &client_scope)
    {
        Ok((challenge_id, challenge, rp_id, exclude_ids)) => {
            let user_id_b64 = crate::security::passkey::encode_b64url(sess.username.as_bytes());
            let exclude_credentials: Vec<_> = exclude_ids
                .into_iter()
                .map(|id| json!({ "type": "public-key", "id": id }))
                .collect();
            (
                StatusCode::OK,
                Json(json!({
                    "ok": true,
                    "challenge_id": challenge_id,
                    "publicKey": {
                        "challenge": challenge,
                        "rp": { "name": "ArbitrageOS Admin", "id": rp_id },
                        "user": {
                            "id": user_id_b64,
                            "name": sess.username,
                            "displayName": sess.display_name
                        },
                        "pubKeyCredParams": [
                            { "type": "public-key", "alg": -7 }
                        ],
                        "timeout": 120000,
                        "attestation": "none",
                        "authenticatorSelection": {
                            "residentKey": "preferred",
                            "requireResidentKey": false,
                            "userVerification": "required"
                        },
                        "excludeCredentials": exclude_credentials
                    }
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
pub struct PasskeyRegisterVerifyRequest {
    pub challenge_id: String,
    #[serde(default)]
    pub label: String,
    pub credential_id: String,
    pub public_key_spki: String,
    pub client_data_json: String,
    pub authenticator_data: String,
}

/// 完成 Passkey 绑定验签并持久化公钥至当前账号。
pub async fn api_passkey_register_verify(
    headers: HeaderMap,
    State(engine): State<ArbitrageEngine>,
    Json(req): Json<PasskeyRegisterVerifyRequest>,
) -> impl IntoResponse {
    let sess = match resolve_request_session(&headers, &engine) {
        Ok(s) => s,
        Err(err) => return err.into_response(),
    };
    let client_scope = extract_client_ip_scope(&headers);
    match engine.rbac.complete_passkey_registration(
        &sess.username,
        &req.challenge_id,
        &req.label,
        &req.credential_id,
        &req.public_key_spki,
        &req.client_data_json,
        &req.authenticator_data,
        &client_scope,
    ) {
        Ok(cred) => {
            engine.audit_store.record(
                sess.username,
                "security",
                "register_passkey",
                format!(
                    "Registered Passkey '{}' (rp_id={})",
                    cred.label, cred.rp_id
                ),
                engine.config_mgr.version(),
            );
            (
                StatusCode::OK,
                Json(json!({ "ok": true, "passkey": cred })),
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

/// 解绑当前账号下的指定 Passkey 凭据。
pub async fn api_passkey_delete(
    headers: HeaderMap,
    Path(credential_id): Path<String>,
    State(engine): State<ArbitrageEngine>,
) -> impl IntoResponse {
    let sess = match resolve_request_session(&headers, &engine) {
        Ok(s) => s,
        Err(err) => return err.into_response(),
    };
    match engine.rbac.delete_user_passkey(&sess.username, &credential_id) {
        Ok(()) => {
            engine.audit_store.record(
                sess.username,
                "security",
                "delete_passkey",
                "Removed a Passkey credential from account".to_string(),
                engine.config_mgr.version(),
            );
            (StatusCode::OK, Json(json!({ "ok": true }))).into_response()
        }
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": err.to_string() })),
        )
            .into_response(),
    }
}

/// 管理台 Google Authenticator 二步认证确认请求体。
#[derive(Debug, Deserialize)]
pub struct VerifyTotpChallengeRequest {
    pub challenge_token: String,
    pub totp_code: String,
}

/// 校验 Google Authenticator 6 位动态口令（首次扫码绑定激活或日常二次认证）并在通过后签发管理台正式会话。
pub async fn api_verify_totp_challenge(
    headers: HeaderMap,
    State(engine): State<ArbitrageEngine>,
    Json(req): Json<VerifyTotpChallengeRequest>,
) -> impl IntoResponse {
    let client_scope = extract_client_ip_scope(&headers);
    match engine.rbac.complete_admin_totp_challenge(
        &req.challenge_token,
        &req.totp_code,
        &client_scope,
    ) {
        Ok(session) => {
            finalize_admin_authenticated_response(&engine, session, "admin_totp_verified")
        }
        Err(err) => {
            let msg = err.to_string();
            engine.audit_store.record(
                "totp_challenge".to_string(),
                "security",
                "admin_totp_failed",
                format!("Rejected Google Authenticator code: {}", msg),
                engine.config_mgr.version(),
            );
            (
                map_auth_error_status(&msg),
                Json(json!({ "ok": false, "error": msg })),
            )
                .into_response()
        }
    }
}

pub async fn api_logout(
    headers: HeaderMap,
    State(engine): State<ArbitrageEngine>,
) -> impl IntoResponse {
    if let Ok(sess) = resolve_request_session(&headers, &engine) {
        if let Some(tok) = extract_provided_token(&headers) {
            engine.rbac.logout_token(&tok);
        }
        engine.audit_store.record(
            sess.username,
            "security",
            "logout",
            format!("Signed out session {}", sess.session_id),
            engine.config_mgr.version(),
        );
    }
    Json(json!({ "ok": true, "message": "Signed out" }))
}

#[derive(Debug, Deserialize)]
pub struct ChangePasswordRequest {
    pub current_password: String,
    pub new_password: String,
}

pub async fn api_change_password(
    headers: HeaderMap,
    State(engine): State<ArbitrageEngine>,
    Json(req): Json<ChangePasswordRequest>,
) -> impl IntoResponse {
    let sess = match resolve_request_session(&headers, &engine) {
        Ok(s) => s,
        Err(err) => return err.into_response(),
    };
    let caller_tok = extract_provided_token(&headers);
    match engine.rbac.change_own_password_preserving_token(
        &sess.username,
        &req.current_password,
        &req.new_password,
        caller_tok.as_deref(),
    ) {
        Ok(()) => {
            engine.audit_store.record(
                sess.username,
                "security",
                "change_password",
                "Changed account password and revoked other active sessions",
                engine.config_mgr.version(),
            );
            (
                StatusCode::OK,
                Json(json!({ "ok": true, "message": "Password updated successfully" })),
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

/// 签发有效期 30 秒、单次核销的临时 WebSocket / 文件下载票据，消除在 URL 查询参数中暴露长效会话令牌的风险。
pub async fn issue_ws_ticket(
    headers: HeaderMap,
    State(engine): State<ArbitrageEngine>,
) -> impl IntoResponse {
    let sess = match resolve_request_session(&headers, &engine) {
        Ok(s) => s,
        Err(err) => return err.into_response(),
    };
    let ticket = engine.rbac.issue_ephemeral_ticket(&sess);
    Json(json!({
        "ok": true,
        "ticket": ticket,
        "expires_in_secs": 30
    }))
    .into_response()
}

pub async fn get_rbac_users(
    headers: HeaderMap,
    State(engine): State<ArbitrageEngine>,
) -> impl IntoResponse {
    let sess = match resolve_request_session(&headers, &engine) {
        Ok(s) => s,
        Err(err) => return err.into_response(),
    };
    if !sess.role.can_manage_accounts_and_users() {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({
                "ok": false,
                "error": "RBAC Denied: only SuperAdmin may inspect system operator accounts"
            })),
        )
            .into_response();
    }
    Json(json!({
        "ok": true,
        "users": engine.rbac.list_users(),
        "sessions": engine.rbac.list_active_sessions()
    }))
    .into_response()
}

#[derive(Debug, Deserialize)]
pub struct UpsertUserRequest {
    pub username: String,
    pub display_name: String,
    pub role: UserRole,
    pub password: Option<String>,
    pub enabled: bool,
}

pub async fn upsert_rbac_user(
    headers: HeaderMap,
    State(engine): State<ArbitrageEngine>,
    Json(req): Json<UpsertUserRequest>,
) -> impl IntoResponse {
    let sess = match require_mutation_session(&headers, &engine) {
        Ok(s) => s,
        Err(err) => return err.into_response(),
    };
    if !sess.role.can_manage_accounts_and_users() {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({
                "ok": false,
                "error": "RBAC Denied: only SuperAdmin may create or modify operator accounts"
            })),
        )
            .into_response();
    }
    match engine.rbac.upsert_user(
        req.username,
        req.display_name,
        req.role,
        req.password,
        req.enabled,
    ) {
        Ok(user) => {
            engine.audit_store.record(
                sess.username,
                "security",
                "upsert_user",
                format!(
                    "Upserted RBAC account '{}' (role={:?}, enabled={})",
                    user.username, user.role, user.enabled
                ),
                engine.config_mgr.version(),
            );
            (
                StatusCode::OK,
                Json(json!({
                    "ok": true,
                    "user": user,
                    "users": engine.rbac.list_users(),
                    "sessions": engine.rbac.list_active_sessions()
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

pub async fn delete_rbac_user(
    headers: HeaderMap,
    Path(target_username): Path<String>,
    State(engine): State<ArbitrageEngine>,
) -> impl IntoResponse {
    let sess = match require_mutation_session(&headers, &engine) {
        Ok(s) => s,
        Err(err) => return err.into_response(),
    };
    if !sess.role.can_manage_accounts_and_users() {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({
                "ok": false,
                "error": "RBAC Denied: only SuperAdmin may delete accounts"
            })),
        )
            .into_response();
    }
    match engine.rbac.delete_user(&sess.username, &target_username) {
        Ok(deleted) => {
            engine.audit_store.record(
                sess.username,
                "security",
                "delete_user",
                format!("Deleted RBAC account '{}'", target_username),
                engine.config_mgr.version(),
            );
            (
                StatusCode::OK,
                Json(json!({
                    "ok": deleted,
                    "users": engine.rbac.list_users(),
                    "sessions": engine.rbac.list_active_sessions()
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
pub struct AdminResetPasswordRequest {
    pub new_password: String,
}

pub async fn admin_reset_user_password(
    headers: HeaderMap,
    Path(target_username): Path<String>,
    State(engine): State<ArbitrageEngine>,
    Json(req): Json<AdminResetPasswordRequest>,
) -> impl IntoResponse {
    let sess = match require_mutation_session(&headers, &engine) {
        Ok(s) => s,
        Err(err) => return err.into_response(),
    };
    if !sess.role.can_manage_accounts_and_users() {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({
                "ok": false,
                "error": "RBAC Denied: only SuperAdmin may reset user passwords"
            })),
        )
            .into_response();
    }
    match engine
        .rbac
        .admin_reset_password(&target_username, &req.new_password)
    {
        Ok(()) => {
            engine.audit_store.record(
                sess.username,
                "security",
                "reset_user_password",
                format!(
                    "Reset password & revoked active sessions for '{}'",
                    target_username
                ),
                engine.config_mgr.version(),
            );
            (
                StatusCode::OK,
                Json(json!({
                    "ok": true,
                    "message": format!("Password reset for '{}'", target_username),
                    "sessions": engine.rbac.list_active_sessions()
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

/// 超级管理员重置指定账号的 Google Authenticator 绑定状态并立即踢下线该账号全部活跃会话。
pub async fn admin_reset_user_totp(
    headers: HeaderMap,
    Path(target_username): Path<String>,
    State(engine): State<ArbitrageEngine>,
) -> impl IntoResponse {
    let sess = match require_super_admin_session(&headers, &engine) {
        Ok(s) => s,
        Err(err) => return err.into_response(),
    };
    match engine.rbac.admin_reset_user_totp(&target_username) {
        Ok(user) => {
            engine.audit_store.record(
                sess.username,
                "security",
                "reset_user_totp",
                format!(
                    "Reset Google Authenticator 2FA binding & revoked active sessions for '{}'",
                    target_username
                ),
                engine.config_mgr.version(),
            );
            (
                StatusCode::OK,
                Json(json!({
                    "ok": true,
                    "message": format!("Google Authenticator reset for '{}'", target_username),
                    "user": user,
                    "users": engine.rbac.list_users(),
                    "sessions": engine.rbac.list_active_sessions()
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

pub async fn list_active_sessions(
    headers: HeaderMap,
    State(engine): State<ArbitrageEngine>,
) -> impl IntoResponse {
    let sess = match resolve_request_session(&headers, &engine) {
        Ok(s) => s,
        Err(err) => return err.into_response(),
    };
    if !sess.role.can_manage_accounts_and_users() {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({
                "ok": false,
                "error": "RBAC Denied: only SuperAdmin may inspect active cluster sessions"
            })),
        )
            .into_response();
    }
    Json(json!({
        "ok": true,
        "sessions": engine.rbac.list_active_sessions()
    }))
    .into_response()
}

pub async fn revoke_active_session(
    headers: HeaderMap,
    Path(session_id): Path<String>,
    State(engine): State<ArbitrageEngine>,
) -> impl IntoResponse {
    let sess = match require_mutation_session(&headers, &engine) {
        Ok(s) => s,
        Err(err) => return err.into_response(),
    };
    if !sess.role.can_manage_accounts_and_users() {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({
                "ok": false,
                "error": "RBAC Denied: only SuperAdmin may revoke active sessions"
            })),
        )
            .into_response();
    }
    let revoked = engine.rbac.revoke_session_by_id(&session_id);
    engine.audit_store.record(
        sess.username,
        "security",
        "revoke_session",
        format!("Forcibly terminated session '{}'", session_id),
        engine.config_mgr.version(),
    );
    Json(json!({
        "ok": revoked,
        "sessions": engine.rbac.list_active_sessions()
    }))
    .into_response()
}

// --- 2. Multi-Account Registry & NTP/RTT Diagnostics ---

pub async fn list_accounts(
    headers: HeaderMap,
    State(engine): State<ArbitrageEngine>,
) -> impl IntoResponse {
    if let Err(err) = resolve_request_session(&headers, &engine) {
        return err.into_response();
    }
    Json(json!({
        "ok": true,
        "accounts": engine.account_registry.list(),
        "account_pool_usage": engine.fleet.account_pool_usage(&engine),
    }))
    .into_response()
}

#[derive(Debug, Default, Deserialize)]
pub struct UpsertModeQuery {
    pub mode: Option<String>,
}

pub async fn upsert_account(
    headers: HeaderMap,
    axum::extract::Query(q): axum::extract::Query<UpsertModeQuery>,
    State(engine): State<ArbitrageEngine>,
    Json(payload): Json<UpsertAccountPayload>,
) -> impl IntoResponse {
    let sess = match require_mutation_session(&headers, &engine) {
        Ok(s) => s,
        Err(err) => return err.into_response(),
    };
    if !sess.role.can_manage_accounts_and_users() {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({
                "ok": false,
                "error": "RBAC Denied: only SuperAdmin may manage exchange API accounts & encrypted secrets"
            })),
        )
            .into_response();
    }
    if q.mode.as_deref() == Some("create")
        && engine
            .account_registry
            .get(payload.account_id.trim())
            .is_some()
    {
        return (
            StatusCode::CONFLICT,
            Json(json!({
                "ok": false,
                "error": format!("账户标识 '{}' 已存在，请更换新的账户 ID 或直接点击现有行的【编辑】", payload.account_id.trim())
            })),
        )
            .into_response();
    }
    match engine.account_registry.upsert(payload) {
        Ok(acc) => {
            engine.sync_registry_credentials_to_vault();
            let (added, removed) = engine.reconcile_subscriptions();
            engine.audit_store.record(
                sess.username,
                "accounts",
                "upsert_account",
                format!(
                    "Upserted account '{}' ({} {:?} {:?}, sub diff +{} -{})",
                    acc.account_id,
                    acc.exchange,
                    acc.environment,
                    acc.margin_mode,
                    added.len(),
                    removed.len()
                ),
                engine.config_mgr.version(),
            );
            let bg_engine = engine.clone();
            let bg_acc_id = acc.account_id.clone();
            let bg_exchange = acc.exchange;
            let bg_has_key = acc.has_api_key;
            tokio::spawn(async move {
                let _ = bg_engine.probe_account_region(&bg_acc_id).await;
                // 保存后按新凭证验证，余额同步独立进行。
                tokio::join!(
                    bg_engine
                        .account_registry
                        .refresh_credential_access(&bg_acc_id),
                    bg_engine.sync_live_exchange_balances()
                );
                if bg_has_key {
                    let _ = bg_engine.sync_exchange_catalog(Some(bg_exchange)).await;
                }
            });
            (
                StatusCode::OK,
                Json(json!({
                    "ok": true,
                    "account": acc,
                    "accounts": engine.account_registry.list(),
                    "account_pool_usage": engine.fleet.account_pool_usage(&engine),
                    "pool_conflicts": engine.fleet.strategy_pool_conflicts(&engine),
                    "message": format!("Account '{}' saved (AES-256-GCM vault) & subscriptions reconciled", acc.account_id)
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

pub async fn delete_account(
    headers: HeaderMap,
    Path(account_id): Path<String>,
    State(engine): State<ArbitrageEngine>,
) -> impl IntoResponse {
    let sess = match require_mutation_session(&headers, &engine) {
        Ok(s) => s,
        Err(err) => return err.into_response(),
    };
    if !sess.role.can_manage_accounts_and_users() {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({
                "ok": false,
                "error": "RBAC Denied: only SuperAdmin may delete exchange accounts"
            })),
        )
            .into_response();
    }
    let deleted = engine.account_registry.delete(&account_id);
    engine.sync_registry_credentials_to_vault();
    let _ = engine.reconcile_subscriptions();
    let bg_engine = engine.clone();
    tokio::spawn(async move {
        bg_engine.sync_live_exchange_balances().await;
    });
    engine.audit_store.record(
        sess.username,
        "accounts",
        "delete_account",
        format!("Removed exchange account '{}'", account_id),
        engine.config_mgr.version(),
    );
    Json(json!({
        "ok": deleted,
        "accounts": engine.account_registry.list()
    }))
    .into_response()
}

pub async fn diagnose_account(
    headers: HeaderMap,
    Path(account_id): Path<String>,
    State(engine): State<ArbitrageEngine>,
) -> impl IntoResponse {
    if let Err(err) = require_mutation_session(&headers, &engine) {
        return err.into_response();
    }
    match engine.probe_account_region(&account_id).await {
        Ok(report) => {
            engine.publish_rcu_snapshot();
            (
                StatusCode::OK,
                Json(json!({
                    "ok": true,
                    "report": report,
                    "accounts": engine.account_registry.list()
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

/// 交易所账户密钥实时验证入参（支持直接测试已保存账户，或在弹窗中测试尚未保存的新输入密钥）。
#[derive(Debug, Default, Deserialize)]
pub struct TestAccountCredentialsPayload {
    pub account_id: Option<String>,
    pub exchange: Option<ExchangeId>,
    pub environment: Option<crate::accounts::AccountEnvironment>,
    pub raw_api_key: Option<String>,
    pub raw_api_secret: Option<String>,
    pub raw_passphrase: Option<String>,
}

struct ResolvedCredentialTestInput {
    acc_id: Option<String>,
    existing: Option<crate::accounts::ExchangeAccount>,
    exchange: ExchangeId,
    environment: crate::accounts::AccountEnvironment,
    api_key: String,
    api_secret: String,
    passphrase: String,
    has_unsaved_override: bool,
}

/// 将表单字段与同一份账户快照中的凭证合并，标记尚未保存的输入。
fn resolve_credential_test_input(
    req: TestAccountCredentialsPayload,
    engine: &ArbitrageEngine,
) -> Result<ResolvedCredentialTestInput, String> {
    let acc_id = req
        .account_id
        .as_deref()
        .map(|s| s.trim().to_lowercase())
        .filter(|s| !s.is_empty());
    let existing = acc_id
        .as_deref()
        .and_then(|id| engine.account_registry.get(id));
    let Some(exchange) = req
        .exchange
        .or_else(|| existing.as_ref().map(|a| a.exchange))
    else {
        return Err("缺少目标交易所标识或有效的账户 ID".to_string());
    };
    let environment = req
        .environment
        .or_else(|| existing.as_ref().map(|a| a.environment))
        .unwrap_or(crate::accounts::AccountEnvironment::Mainnet);

    let (saved_k, saved_s, saved_p) = existing
        .as_ref()
        .filter(|account| account.exchange == exchange)
        .and_then(|account| {
            engine
                .account_registry
                .decrypt_account_snapshot(account)
                .ok()
        })
        .unwrap_or_default();
    let pick = |typed: Option<String>, saved: String| -> (String, bool) {
        match typed
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
        {
            Some(v) => (v, true),
            None => (saved, false),
        }
    };
    let (api_key, typed_k) = pick(req.raw_api_key, saved_k);
    let (api_secret, typed_s) = pick(req.raw_api_secret, saved_s);
    let (passphrase, typed_p) = pick(req.raw_passphrase, saved_p);

    Ok(ResolvedCredentialTestInput {
        acc_id,
        existing,
        exchange,
        environment,
        api_key,
        api_secret,
        passphrase,
        has_unsaved_override: typed_k || typed_s || typed_p,
    })
}

fn build_local_paper_unconfigured_response(
    exchange: ExchangeId,
    engine: &ArbitrageEngine,
) -> axum::response::Response {
    Json(json!({
        "ok": true,
        "report": {
            "exchange": exchange,
            "environment": "local_paper",
            "authenticated": false,
            "spot_ready": false,
            "perp_ready": false,
            "withdraw_enabled_warning": false,
            "latency_ms": 0,
            "balance_summary": "",
            "balances": {},
            "summary": "当前为本地模拟盘（未配置 API 密钥）",
            "detail": "模拟盘使用虚拟资金运行无需密钥；如需测试实盘密钥，请将运行环境切换为「正式实盘主网」并填入密钥后再点测试。"
        },
        "accounts": engine.account_registry.list()
    }))
    .into_response()
}

/// 手动验证仅回写同一环境下已保存的凭证，编辑表单的试填结果只在表单内展示。
fn persist_saved_account_verify_result(
    engine: &ArbitrageEngine,
    input: &ResolvedCredentialTestInput,
    report: &crate::execution::live::CredentialVerifyReport,
    checked_at_ms: i64,
) {
    let Some(account) = input.existing.as_ref() else {
        return;
    };
    let same_target =
        account.exchange == input.exchange && account.environment == input.environment;
    if input.has_unsaved_override || !same_target {
        return;
    }
    let access = CredentialAccess {
        authenticated: report.authenticated,
        checked_at_ms,
    };
    engine.account_registry.update_credential_verify_status(
        account,
        access,
        report
            .authenticated
            .then_some(report.withdraw_enabled_warning),
    );
    if report.authenticated {
        let bg_engine = engine.clone();
        tokio::spawn(async move {
            bg_engine.sync_live_exchange_balances().await;
        });
    }
    engine.publish_rcu_snapshot();
}

/// 返回已保存账户的时钟偏移，尚未校准时先请求交易所公开时间。
async fn credential_check_clock_offset(
    input: &ResolvedCredentialTestInput,
    engine: &ArbitrageEngine,
) -> i64 {
    let Some(account) = input.existing.as_ref() else {
        return 0;
    };
    if account.clock_offset_ms != 0 {
        return account.clock_offset_ms;
    }
    engine
        .probe_account_region(&account.account_id)
        .await
        .map_or(0, |report| report.server_clock_offset_ms)
}

/// 校验交易所账户的 API Key / Secret / Passphrase 签名鉴权、交易权限与实时余额（零真实下单，绝不回传明文密钥）。
pub async fn test_account_credentials(
    headers: HeaderMap,
    State(engine): State<ArbitrageEngine>,
    Json(req): Json<TestAccountCredentialsPayload>,
) -> impl IntoResponse {
    let sess = match require_mutation_session(&headers, &engine) {
        Ok(s) => s,
        Err(err) => return err.into_response(),
    };
    if !sess.role.can_manage_accounts_and_users() {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({
                "ok": false,
                "error": "RBAC Denied: only SuperAdmin may test exchange API credentials"
            })),
        )
            .into_response();
    }
    let input = match resolve_credential_test_input(req, &engine) {
        Ok(v) => v,
        Err(msg) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "ok": false, "error": msg })),
            )
                .into_response();
        }
    };
    let no_key_pair = input.api_key.trim().is_empty() && input.api_secret.trim().is_empty();
    if input.environment == crate::accounts::AccountEnvironment::LocalPaper && no_key_pair {
        return build_local_paper_unconfigured_response(input.exchange, &engine);
    }

    const CHECK_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);
    let clock_offset_ms = credential_check_clock_offset(&input, &engine).await;
    let client = reqwest::Client::builder()
        .tcp_nodelay(true)
        .timeout(CHECK_TIMEOUT)
        .build()
        .unwrap_or_default();
    let is_testnet = input.environment == crate::accounts::AccountEnvironment::ExchangeTestnet;
    let query = crate::execution::live::WalletBalanceQuery {
        exchange: input.exchange,
        is_testnet,
        api_key: &input.api_key,
        api_secret: &input.api_secret,
        passphrase: &input.passphrase,
        clock_offset_ms,
    };
    let checked_at_ms = chrono::Utc::now().timestamp_millis();
    let report = crate::execution::live::verify_exchange_credentials(&client, &query).await;
    persist_saved_account_verify_result(&engine, &input, &report, checked_at_ms);

    engine.audit_store.record(
        sess.username,
        "accounts",
        "test_account_credentials",
        format!(
            "Tested credentials for account={:?} ({}, env={:?}): auth_ok={}, latency={}ms",
            input.acc_id,
            input.exchange,
            input.environment,
            report.authenticated,
            report.latency_ms
        ),
        engine.config_mgr.version(),
    );
    Json(json!({
        "ok": true,
        "report": report,
        "accounts": engine.account_registry.list()
    }))
    .into_response()
}

// --- 3. Instrument Catalog, Live Exchange Sync & Wallet Health ---

#[derive(Debug, Default, Deserialize)]
pub struct CatalogQueryParams {
    pub q: Option<String>,
    pub exchange: Option<String>,
    pub quote: Option<String>,
    pub instrument: Option<String>,
    #[serde(default)]
    pub abnormal_only: bool,
    pub min_venues: Option<usize>,
    pub limit: Option<usize>,
}

/// 将 HTTP 查询参数解析为 `CatalogFilterQuery`。
fn parse_catalog_filter(params: &CatalogQueryParams, default_limit: usize) -> CatalogFilterQuery {
    let ex = params
        .exchange
        .as_deref()
        .and_then(|s| match s.trim().to_lowercase().as_str() {
            "binance" => Some(ExchangeId::Binance),
            "okx" => Some(ExchangeId::Okx),
            "bybit" => Some(ExchangeId::Bybit),
            "astralx" => Some(ExchangeId::Astralx),
            "hotcoin" => Some(ExchangeId::Hotcoin),
            "hyperliquid" => Some(ExchangeId::Hyperliquid),
            _ => None,
        });
    let inst = params
        .instrument
        .as_deref()
        .and_then(|s| match s.trim().to_lowercase().as_str() {
            "spot" => Some(InstrumentType::Spot),
            "perp" => Some(InstrumentType::Perp),
            _ => None,
        });
    CatalogFilterQuery {
        keyword: params.q.clone(),
        exchange: ex,
        quote_asset: params.quote.clone(),
        instrument: inst,
        abnormal_only: params.abnormal_only,
        min_venues: params.min_venues.unwrap_or(1).max(1),
        limit: params.limit.unwrap_or(default_limit).clamp(20, 1500),
    }
}

/// 统一组装管理后台目录响应载荷（包含 5 所同步状态、分页规格、单币充提与跨所聚合币对矩阵）。
fn build_catalog_payload(
    engine: &ArbitrageEngine,
    filter: &CatalogFilterQuery,
) -> serde_json::Value {
    let (rule_syms, rule_assets) = engine.active_rule_symbols_and_assets();
    let (total_specs, specs) = engine.catalog.query_specs(filter, &rule_syms);
    let (total_wallets, wallets) = engine.catalog.query_asset_wallets(filter, &rule_assets);
    let mut pair_filter = filter.clone();
    pair_filter.limit = filter.limit.min(400);
    let (total_pairs, agg_pairs) = engine
        .catalog
        .query_aggregated_pairs(&pair_filter, &rule_syms);
    json!({
        "ok": true,
        "venue_sync_statuses": engine.catalog.list_venue_sync_statuses(),
        "total_specs_count": total_specs,
        "total_wallets_count": total_wallets,
        "total_pairs_count": total_pairs,
        "specs": specs,
        "asset_wallets": wallets,
        "aggregated_pairs": agg_pairs,
        "chains": engine.catalog.list_chains(),
    })
}

pub async fn get_catalog(
    headers: HeaderMap,
    Query(params): Query<CatalogQueryParams>,
    State(engine): State<ArbitrageEngine>,
) -> impl IntoResponse {
    if let Err(err) = resolve_request_session(&headers, &engine) {
        return err.into_response();
    }
    let filter = parse_catalog_filter(&params, 400);
    Json(build_catalog_payload(&engine, &filter)).into_response()
}

/// 检索跨交易所聚合后的交易对及各所现货/永续上架矩阵（供新增币对与策略选币弹窗实时搜索）。
pub async fn search_catalog_pairs(
    headers: HeaderMap,
    Query(params): Query<CatalogQueryParams>,
    State(engine): State<ArbitrageEngine>,
) -> impl IntoResponse {
    if let Err(err) = resolve_request_session(&headers, &engine) {
        return err.into_response();
    }
    let filter = parse_catalog_filter(&params, 150);
    let (rule_syms, _) = engine.active_rule_symbols_and_assets();
    let (total, pairs) = engine.catalog.query_aggregated_pairs(&filter, &rule_syms);
    Json(json!({
        "ok": true,
        "total_pairs_count": total,
        "aggregated_pairs": pairs,
        "venue_sync_statuses": engine.catalog.list_venue_sync_statuses(),
    }))
    .into_response()
}

pub async fn upsert_catalog_spec(
    headers: HeaderMap,
    State(engine): State<ArbitrageEngine>,
    Json(spec): Json<InstrumentSpec>,
) -> impl IntoResponse {
    let sess = match require_mutation_session(&headers, &engine) {
        Ok(s) => s,
        Err(err) => return err.into_response(),
    };
    engine.catalog.upsert_spec(spec.clone());
    let _ = engine.reconcile_subscriptions();
    engine.audit_store.record(
        sess.username,
        "catalog",
        "upsert_spec",
        format!(
            "Updated catalog spec {} {} {:?} (tick={}, step={}, mult={})",
            spec.exchange,
            spec.symbol,
            spec.instrument,
            spec.price_tick,
            spec.qty_step,
            spec.contract_multiplier
        ),
        engine.config_mgr.version(),
    );
    let filter = CatalogFilterQuery {
        limit: 400,
        min_venues: 1,
        ..Default::default()
    };
    Json(build_catalog_payload(&engine, &filter)).into_response()
}

#[derive(Debug, Default, Deserialize)]
pub struct SyncCatalogQuery {
    pub exchange: Option<String>,
}

/// 触发单个交易所或全部 5 家交易所的实时交易对、合约面值与单币种充提状态同步并持久化。
pub async fn sync_catalog_live(
    headers: HeaderMap,
    Query(query): Query<SyncCatalogQuery>,
    State(engine): State<ArbitrageEngine>,
) -> impl IntoResponse {
    let sess = match require_mutation_session(&headers, &engine) {
        Ok(s) => s,
        Err(err) => return err.into_response(),
    };
    let target_ex =
        query
            .exchange
            .as_deref()
            .and_then(|s| match s.trim().to_lowercase().as_str() {
                "binance" => Some(ExchangeId::Binance),
                "okx" => Some(ExchangeId::Okx),
                "bybit" => Some(ExchangeId::Bybit),
                "astralx" => Some(ExchangeId::Astralx),
                "hotcoin" => Some(ExchangeId::Hotcoin),
                _ => None,
            });

    let statuses = engine.sync_exchange_catalog(target_ex).await;
    if target_ex.is_some() {
        if let Some(err_msg) = statuses.first().and_then(|s| s.last_error.clone()) {
            return (
                StatusCode::BAD_GATEWAY,
                Json(json!({
                    "ok": false,
                    "error": err_msg,
                    "venue_sync_statuses": engine.catalog.list_venue_sync_statuses(),
                })),
            )
                .into_response();
        }
    }

    let ok_list: Vec<_> = statuses.iter().filter(|s| s.last_error.is_none()).collect();
    let spot_sum: usize = ok_list.iter().map(|s| s.spot_pairs_count).sum();
    let perp_sum: usize = ok_list.iter().map(|s| s.perp_pairs_count).sum();
    let coin_sum: usize = ok_list.iter().map(|s| s.coins_count).sum();
    let msg = match target_ex {
        Some(ex) => format!(
            "已完成 {} 币对与币种同步：现货 {} 个、永续 {} 个、币种 {} 个",
            ex.as_str().to_uppercase(),
            spot_sum,
            perp_sum,
            coin_sum
        ),
        None => format!(
            "已完成 {}/{} 家交易所同步：累计现货 {} 个、永续 {} 个、币种记录 {} 项",
            ok_list.len(),
            statuses.len(),
            spot_sum,
            perp_sum,
            coin_sum
        ),
    };

    engine.audit_store.record(
        sess.username,
        "catalog",
        "sync_live_specs",
        msg.clone(),
        engine.config_mgr.version(),
    );

    let filter = CatalogFilterQuery {
        limit: 400,
        min_venues: 1,
        ..Default::default()
    };
    let mut payload = build_catalog_payload(&engine, &filter);
    payload["synced_count"] = json!(spot_sum + perp_sum);
    payload["message"] = json!(msg);
    Json(payload).into_response()
}

#[derive(Debug, Deserialize)]
pub struct WalletStatusPayload {
    pub exchange: ExchangeId,
    pub symbol_or_asset: String,
    pub deposit_enabled: bool,
    pub withdraw_enabled: bool,
}

pub async fn set_wallet_transfer_status(
    headers: HeaderMap,
    State(engine): State<ArbitrageEngine>,
    Json(req): Json<WalletStatusPayload>,
) -> impl IntoResponse {
    let sess = match require_mutation_session(&headers, &engine) {
        Ok(s) => s,
        Err(err) => return err.into_response(),
    };
    engine.catalog.set_wallet_transfer_status(
        req.exchange,
        &req.symbol_or_asset,
        req.deposit_enabled,
        req.withdraw_enabled,
    );
    engine.audit_store.record(
        sess.username,
        "catalog",
        "wallet_status",
        format!(
            "Set {} {} wallet deposit={}, withdraw={}",
            req.exchange, req.symbol_or_asset, req.deposit_enabled, req.withdraw_enabled
        ),
        engine.config_mgr.version(),
    );
    let filter = CatalogFilterQuery {
        limit: 400,
        min_venues: 1,
        ..Default::default()
    };
    let mut payload = build_catalog_payload(&engine, &filter);
    payload["message"] = json!(format!(
        "已更新 {} 币种 {} 充提状态",
        req.exchange.as_str().to_uppercase(),
        req.symbol_or_asset
    ));
    Json(payload).into_response()
}

// --- 4. Granular Symbol Routing Rules, Strategy Instances & Presets ---

pub async fn list_rules(
    headers: HeaderMap,
    State(engine): State<ArbitrageEngine>,
) -> impl IntoResponse {
    if let Err(err) = resolve_request_session(&headers, &engine) {
        return err.into_response();
    }
    Json(json!({
        "ok": true,
        "rules": engine.rule_engine.list_rules()
    }))
    .into_response()
}

pub async fn upsert_rule(
    headers: HeaderMap,
    axum::extract::Query(q): axum::extract::Query<UpsertModeQuery>,
    State(engine): State<ArbitrageEngine>,
    Json(rule): Json<SymbolRoutingRule>,
) -> impl IntoResponse {
    let sess = match require_mutation_session(&headers, &engine) {
        Ok(s) => s,
        Err(err) => return err.into_response(),
    };
    let norm_sym = rule.symbol.trim().to_uppercase();
    if q.mode.as_deref() == Some("create") && engine.rule_engine.get_rule(&norm_sym).is_some() {
        return (
            StatusCode::CONFLICT,
            Json(json!({
                "ok": false,
                "error": format!(
                    "交易币对 '{}' 已存在！【套利币对管理】每个币对只需配置 1 条全局规则；若需同一币对跑多套不同策略，请前往【套利策略管理】点击『+ 新建自定义策略』",
                    norm_sym
                )
            })),
        )
            .into_response();
    }
    let saved = engine.rule_engine.upsert_rule(rule);
    let (added, removed) = engine.reconcile_subscriptions();
    engine.audit_store.record(
        sess.username,
        "rules",
        "upsert_rule",
        format!(
            "Updated routing rule for {} (enabled={}, accounts={}, WS diff +{} -{})",
            saved.symbol,
            saved.enabled,
            saved.spot_account_ids.len(),
            added.len(),
            removed.len()
        ),
        engine.config_mgr.version(),
    );
    Json(json!({
        "ok": true,
        "rule": saved,
        "rules": engine.rule_engine.list_rules(),
        "subscriptions": engine.sub_governor.snapshot(),
        "topics_added": added.len(),
        "topics_removed": removed.len(),
    }))
    .into_response()
}

#[derive(Debug, Deserialize)]
pub struct DeleteRuleQuery {
    pub symbol: String,
}

pub async fn delete_rule(
    headers: HeaderMap,
    Query(q): Query<DeleteRuleQuery>,
    State(engine): State<ArbitrageEngine>,
) -> impl IntoResponse {
    let sess = match require_mutation_session(&headers, &engine) {
        Ok(s) => s,
        Err(err) => return err.into_response(),
    };
    let deleted = engine.rule_engine.delete_rule(&q.symbol);
    let _ = engine.reconcile_subscriptions();
    engine.audit_store.record(
        sess.username,
        "rules",
        "delete_rule",
        format!("Deleted routing rule for {}", q.symbol),
        engine.config_mgr.version(),
    );
    Json(json!({
        "ok": deleted,
        "rules": engine.rule_engine.list_rules(),
        "subscriptions": engine.sub_governor.snapshot(),
    }))
    .into_response()
}

pub async fn list_instances(
    headers: HeaderMap,
    State(engine): State<ArbitrageEngine>,
) -> impl IntoResponse {
    if let Err(err) = resolve_request_session(&headers, &engine) {
        return err.into_response();
    }
    Json(json!({
        "ok": true,
        "instances": engine.rule_engine.list_instances(),
        "pool_conflicts": engine.fleet.strategy_pool_conflicts(&engine),
        "account_pool_usage": engine.fleet.account_pool_usage(&engine),
        "presets": RuleAndInstanceEngine::preset_templates(),
    }))
    .into_response()
}

pub async fn upsert_instance(
    headers: HeaderMap,
    State(engine): State<ArbitrageEngine>,
    Json(mut inst): Json<StrategyInstance>,
) -> impl IntoResponse {
    let sess = match require_mutation_session(&headers, &engine) {
        Ok(s) => s,
        Err(err) => return err.into_response(),
    };
    let ceiling = engine.risk_engine.master_ceiling();
    if !sess.role.can_edit_risk_ceilings()
        && inst.order_notional_usd > ceiling.ceiling_max_order_usd
    {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({
                "ok": false,
                "error": format!(
                    "RBAC Risk Ceiling violation: instance order_notional_usd (${}) exceeds RiskOfficer ceiling (${})",
                    inst.order_notional_usd, ceiling.ceiling_max_order_usd
                )
            })),
        )
            .into_response();
    }
    inst.normalize_account_roles(Some(&engine.account_registry));
    if let Err(role_err) = inst.validate_account_roles(&engine.account_registry) {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": role_err })),
        )
            .into_response();
    }
    let saved = engine.rule_engine.upsert_instance(inst);
    let _ = engine.reconcile_subscriptions();
    engine.audit_store.record(
        sess.username,
        "instances",
        "upsert_instance",
        format!(
            "Upserted strategy instance '{}' ({:?}, stage={:?}, enabled={})",
            saved.instance_id, saved.archetype, saved.stage, saved.enabled
        ),
        engine.config_mgr.version(),
    );
    Json(json!({
        "ok": true,
        "instance": saved,
        "instances": engine.rule_engine.list_instances(),
        "pool_conflicts": engine.fleet.strategy_pool_conflicts(&engine),
        "account_pool_usage": engine.fleet.account_pool_usage(&engine),
        "subscriptions": engine.sub_governor.snapshot(),
    }))
    .into_response()
}

pub async fn delete_instance(
    headers: HeaderMap,
    Path(instance_id): Path<String>,
    State(engine): State<ArbitrageEngine>,
) -> impl IntoResponse {
    let sess = match require_mutation_session(&headers, &engine) {
        Ok(s) => s,
        Err(err) => return err.into_response(),
    };
    let deleted = engine.rule_engine.delete_instance(&instance_id);
    let _ = engine.reconcile_subscriptions();
    engine.audit_store.record(
        sess.username,
        "instances",
        "delete_instance",
        format!("Deleted strategy instance '{}'", instance_id),
        engine.config_mgr.version(),
    );
    Json(json!({
        "ok": deleted,
        "instances": engine.rule_engine.list_instances()
    }))
    .into_response()
}

/// 组装单套策略实例的完整运行实况与账本详情响应（供详情查询、启停切换、平仓、卖出现货接口统一返回）。
fn assemble_instance_detail_response(
    engine: &ArbitrageEngine,
    instance_id: &str,
) -> Option<serde_json::Value> {
    let inst = engine.rule_engine.get_instance(instance_id)?;
    let fleet_snap = engine.fleet.snapshot(engine);
        let mut detail = engine.rule_engine.get_instance_monitor_view(
            instance_id,
            &engine.account_registry,
            &fleet_snap,
        )?;
        let open_upnl = engine.compute_instance_open_unrealized_pnl(&inst);
        detail.current_tracked_loss_usd = inst.current_tracked_loss_usd(open_upnl);
        let strategy_ledger = engine.build_strategy_detail_ledger(&inst);
    Some(json!({
        "ok": true,
        "instance": inst,
        "instances": engine.rule_engine.list_instances(),
        "pool_conflicts": engine.fleet.strategy_pool_conflicts(engine),
        "account_pool_usage": engine.fleet.account_pool_usage(engine),
        "detail": detail,
        "strategy_ledger": strategy_ledger,
        "wallets": engine.portfolio.snapshot_wallets(&engine.store),
        "positions": engine.position_mgr.all_positions(),
        "exchange_ledger": engine.exchange_ledger.snapshot(
            crate::execution::exchange_ledger::WS_LEDGER_ORDERS_CAP,
            crate::execution::exchange_ledger::WS_LEDGER_TRADES_CAP,
        ),
    }))
}

/// 查询指定策略实例（实盘或影子观测）的实时运行实况详情：执行节点、目标所 RTT、当前仓位、仓位历史、历史订单、历史成交与关联现货余额。
pub async fn get_instance_runtime_detail(
    headers: HeaderMap,
    Path(instance_id): Path<String>,
    State(engine): State<ArbitrageEngine>,
) -> impl IntoResponse {
    if let Err(err) = resolve_request_session(&headers, &engine) {
        return err.into_response();
    }
    match assemble_instance_detail_response(&engine, &instance_id) {
        Some(payload) => Json(payload).into_response(),
        None => (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "error": "Strategy instance not found" })),
        )
            .into_response(),
    }
}

#[derive(Debug, Default, Deserialize)]
pub struct ToggleInstancePayload {
    pub enabled: bool,
    #[serde(default)]
    pub auto_close_positions: bool,
    #[serde(default)]
    pub auto_sell_spot: bool,
}

/// 一键停止或恢复启动指定策略实例（支持停止时联动一键平仓或一键卖出现货执行快速止损）。
pub async fn toggle_instance_enabled(
    headers: HeaderMap,
    Path(instance_id): Path<String>,
    State(engine): State<ArbitrageEngine>,
    Json(req): Json<ToggleInstancePayload>,
) -> impl IntoResponse {
    let sess = match require_mutation_session(&headers, &engine) {
        Ok(s) => s,
        Err(err) => return err.into_response(),
    };
    let Some(updated) = engine
        .rule_engine
        .set_instance_enabled(&instance_id, req.enabled)
    else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "error": "Strategy instance not found" })),
        )
            .into_response();
    };
    let _ = engine.reconcile_subscriptions();
    let mut close_report = None;
    let mut sell_report = None;
    if !req.enabled && req.auto_close_positions {
        close_report = Some(
            engine
                .close_strategy_positions(&updated, None, None, None, "停止策略并一键平仓止损")
                .await,
        );
    }
    if !req.enabled && req.auto_sell_spot && updated.archetype.uses_spot() {
        sell_report = Some(engine.sell_strategy_spot_inventory(&updated, None, None).await);
    }
    engine.publish_rcu_snapshot();
    let action_desc = if req.enabled { "已启动策略" } else { "已停止策略" };
    engine.audit_store.record(
        sess.username,
        "instances",
        if req.enabled { "start_instance" } else { "stop_instance" },
        format!(
            "{} '{}' (auto_close={}, auto_sell_spot={})",
            action_desc, instance_id, req.auto_close_positions, req.auto_sell_spot
        ),
        engine.config_mgr.version(),
    );
    let mut resp = assemble_instance_detail_response(&engine, &instance_id)
        .unwrap_or_else(|| json!({ "ok": true }));
    resp["close_report"] = json!(close_report);
    resp["sell_report"] = json!(sell_report);
    resp["message"] = json!(format!("{}: {}", action_desc, updated.name));
    Json(resp).into_response()
}

#[derive(Debug, Default, Deserialize)]
pub struct PauseNewOrdersPayload {
    pub pause_new_orders: bool,
}

/// 切换指定策略实例的「暂停新订单 · 仅维护存量仓位与挂单」运行模式。
pub async fn set_instance_pause_new_orders_api(
    headers: HeaderMap,
    Path(instance_id): Path<String>,
    State(engine): State<ArbitrageEngine>,
    Json(req): Json<PauseNewOrdersPayload>,
) -> impl IntoResponse {
    let sess = match require_mutation_session(&headers, &engine) {
        Ok(s) => s,
        Err(err) => return err.into_response(),
    };
    let Some(updated) = engine
        .rule_engine
        .set_instance_pause_new_orders(&instance_id, req.pause_new_orders)
    else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "error": "Strategy instance not found" })),
        )
            .into_response();
    };
    let _ = engine.reconcile_subscriptions();
    engine.publish_rcu_snapshot();
    let action_desc = if req.pause_new_orders {
        "已开启暂停新单（仅维护存量仓位与挂单）"
    } else {
        "已恢复接收新机会订单"
    };
    engine.audit_store.record(
        sess.username,
        "instances",
        if req.pause_new_orders {
            "pause_instance_new_orders"
        } else {
            "resume_instance_new_orders"
        },
        format!("{} '{}'", action_desc, instance_id),
        engine.config_mgr.version(),
    );
    let mut resp = assemble_instance_detail_response(&engine, &instance_id)
        .unwrap_or_else(|| json!({ "ok": true }));
    resp["message"] = json!(format!("{}: {}", action_desc, updated.name));
    Json(resp).into_response()
}

#[derive(Debug, Default, Deserialize)]
pub struct CloseInstancePositionsPayload {
    pub exchange: Option<ExchangeId>,
    pub symbol: Option<String>,
    pub hedged_position_id: Option<Uuid>,
    #[serde(default)]
    pub also_stop_strategy: bool,
}

/// 平掉指定策略实例关联的单笔合约/期现仓位或一键全平（可选联动停止策略）。
pub async fn close_instance_positions(
    headers: HeaderMap,
    Path(instance_id): Path<String>,
    State(engine): State<ArbitrageEngine>,
    Json(req): Json<CloseInstancePositionsPayload>,
) -> impl IntoResponse {
    let sess = match require_mutation_session(&headers, &engine) {
        Ok(s) => s,
        Err(err) => return err.into_response(),
    };
    let Some(mut inst) = engine.rule_engine.get_instance(&instance_id) else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "error": "Strategy instance not found" })),
        )
            .into_response();
    };
    if req.also_stop_strategy && inst.enabled {
        if let Some(stopped) = engine.rule_engine.set_instance_enabled(&instance_id, false) {
            inst = stopped;
            let _ = engine.reconcile_subscriptions();
        }
    }
    let reason = if req.also_stop_strategy {
        "策略止损停跑并平仓"
    } else if req.symbol.is_some() || req.hedged_position_id.is_some() {
        "策略详情手动单笔平仓"
    } else {
        "策略一键平仓"
    };
    let report = engine
        .close_strategy_positions(
            &inst,
            req.exchange,
            req.symbol.as_deref(),
            req.hedged_position_id,
            reason,
        )
        .await;
    engine.audit_store.record(
        sess.username,
        "positions",
        "close_instance_positions",
        format!(
            "Instance '{}' close positions (stop={}, ex={:?}, sym={:?}): {}",
            instance_id, req.also_stop_strategy, req.exchange, req.symbol, report
        ),
        engine.config_mgr.version(),
    );
    let mut resp = assemble_instance_detail_response(&engine, &instance_id)
        .unwrap_or_else(|| json!({ "ok": true }));
    resp["close_report"] = report;
    Json(resp).into_response()
}

#[derive(Debug, Default, Deserialize)]
pub struct SellInstanceSpotPayload {
    pub exchange: Option<ExchangeId>,
    pub asset: Option<String>,
    #[serde(default)]
    pub also_stop_strategy: bool,
}

/// 市价卖出指定策略实例关联的单币种或全部非稳定币现货持仓（可选联动停止策略）。
pub async fn sell_instance_spot(
    headers: HeaderMap,
    Path(instance_id): Path<String>,
    State(engine): State<ArbitrageEngine>,
    Json(req): Json<SellInstanceSpotPayload>,
) -> impl IntoResponse {
    let sess = match require_mutation_session(&headers, &engine) {
        Ok(s) => s,
        Err(err) => return err.into_response(),
    };
    let Some(mut inst) = engine.rule_engine.get_instance(&instance_id) else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "error": "Strategy instance not found" })),
        )
            .into_response();
    };
    if req.also_stop_strategy && inst.enabled {
        if let Some(stopped) = engine.rule_engine.set_instance_enabled(&instance_id, false) {
            inst = stopped;
            let _ = engine.reconcile_subscriptions();
        }
    }
    let report = engine
        .sell_strategy_spot_inventory(&inst, req.exchange, req.asset.as_deref())
        .await;
    engine.audit_store.record(
        sess.username,
        "portfolio",
        "sell_instance_spot",
        format!(
            "Instance '{}' sell spot (stop={}, ex={:?}, asset={:?}): {}",
            instance_id, req.also_stop_strategy, req.exchange, req.asset, report
        ),
        engine.config_mgr.version(),
    );
    let mut resp = assemble_instance_detail_response(&engine, &instance_id)
        .unwrap_or_else(|| json!({ "ok": true }));
    resp["sell_report"] = report;
    Json(resp).into_response()
}

/// 校验管理会话后返回全部策略的明细快照。
pub async fn get_strategy_records(
    headers: HeaderMap,
    State(engine): State<ArbitrageEngine>,
) -> impl IntoResponse {
    if let Err(err) = resolve_request_session(&headers, &engine) {
        return err.into_response();
    }
    Json(engine.strategy_records()).into_response()
}

/// 查询已同步的各交易所真实委托订单、成交明细与实时合约仓位完整快照。
pub async fn get_admin_exchange_ledger(
    headers: HeaderMap,
    State(engine): State<ArbitrageEngine>,
) -> impl IntoResponse {
    if let Err(err) = resolve_request_session(&headers, &engine) {
        return err.into_response();
    }
    let ledger = engine.exchange_ledger.snapshot(
        crate::execution::exchange_ledger::REST_LEDGER_ORDERS_CAP,
        crate::execution::exchange_ledger::REST_LEDGER_TRADES_CAP,
    );
    Json(json!({
        "ok": true,
        "exchange_ledger": ledger,
        "wallets": engine.portfolio.snapshot_wallets(&engine.store),
    }))
    .into_response()
}

/// 手动立即触发一次跨交易所真实钱包余额、委托订单、成交明细与合约仓位全量同步。
pub async fn sync_admin_exchange_ledger(
    headers: HeaderMap,
    State(engine): State<ArbitrageEngine>,
) -> impl IntoResponse {
    let sess = match resolve_request_session(&headers, &engine) {
        Ok(s) => s,
        Err(err) => return err.into_response(),
    };
    engine.sync_live_exchange_balances().await;
    let ledger = engine.exchange_ledger.snapshot(
        crate::execution::exchange_ledger::REST_LEDGER_ORDERS_CAP,
        crate::execution::exchange_ledger::REST_LEDGER_TRADES_CAP,
    );
    engine.audit_store.record(
        sess.username,
        "accounts",
        "sync_exchange_ledger",
        format!(
            "Synced live exchange ledger (positions={}, open_orders={}, orders={}, trades={})",
            ledger.open_positions_count,
            ledger.open_orders_count,
            ledger.total_orders_count,
            ledger.total_trades_count
        ),
        engine.config_mgr.version(),
    );
    Json(json!({
        "ok": true,
        "exchange_ledger": ledger,
        "wallets": engine.portfolio.snapshot_wallets(&engine.store),
    }))
    .into_response()
}

#[derive(Debug, Deserialize)]
pub struct InstantiatePresetPayload {
    pub custom_name: Option<String>,
    pub stage: Option<InstanceLifecycleStage>,
    pub allocated_capital_usd: Option<Decimal>,
}

pub async fn instantiate_preset(
    headers: HeaderMap,
    Path(template_id): Path<String>,
    State(engine): State<ArbitrageEngine>,
    payload: Option<Json<InstantiatePresetPayload>>,
) -> impl IntoResponse {
    let sess = match require_mutation_session(&headers, &engine) {
        Ok(s) => s,
        Err(err) => return err.into_response(),
    };
    let Some(tpl) = RuleAndInstanceEngine::preset_templates()
        .into_iter()
        .find(|t| t.template_id == template_id)
    else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "error": "Preset template not found" })),
        )
            .into_response();
    };

    let opts = payload.map(|Json(p)| p);
    let id = format!(
        "inst-{}-{}",
        tpl.template_id.replace("tpl-", ""),
        &Uuid::new_v4().to_string()[..4]
    );
    let inst = StrategyInstance {
        instance_id: id.clone(),
        name: opts
            .as_ref()
            .and_then(|o| o.custom_name.clone())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| tpl.title_en.clone()),
        archetype: tpl.archetype,
        stage: opts
            .as_ref()
            .and_then(|o| o.stage)
            .unwrap_or(InstanceLifecycleStage::ShadowPaper),
        enabled: true,
        allocated_capital_usd: opts
            .as_ref()
            .and_then(|o| o.allocated_capital_usd)
            .unwrap_or(dec!(20000)),
        symbols: vec![
            "BTC/USDT".to_string(),
            "ETH/USDT".to_string(),
            "SOL/USDT".to_string(),
        ],
        account_ids: engine
            .account_registry
            .list()
            .into_iter()
            .filter(|a| a.enabled)
            .map(|a| a.account_id)
            .collect(),
        primary_account_id: None,
        target_account_ids: Vec::new(),
        depth_tier: tpl.recommended_depth,
        min_net_spread_bps: tpl.min_net_spread_bps,
        order_notional_usd: tpl.default_notional_usd,
        maker_timeout_ms: 2000,
        twap_slice_usd: (tpl.default_notional_usd / dec!(2)).max(dec!(250)),
        max_breakeven_days: dec!(2.5),
        daily_fee_budget_usd: dec!(35),
        realized_pnl_usd: Decimal::ZERO,
        trades_count: 0,
        shadow_signals_count: 0,
        alpha_decay_50ms_survival_pct: dec!(90.0),
        ..Default::default()
    };

    let saved = engine.rule_engine.upsert_instance(inst);
    let _ = engine.reconcile_subscriptions();
    engine.audit_store.record(
        sess.username,
        "onboarding",
        "instantiate_preset",
        format!(
            "Instantiated preset '{}' -> '{}' ({:?})",
            template_id, saved.instance_id, saved.stage
        ),
        engine.config_mgr.version(),
    );
    Json(json!({
        "ok": true,
        "instance": saved,
        "instances": engine.rule_engine.list_instances(),
        "pool_conflicts": engine.fleet.strategy_pool_conflicts(&engine),
        "account_pool_usage": engine.fleet.account_pool_usage(&engine),
        "subscriptions": engine.sub_governor.snapshot(),
    }))
    .into_response()
}

#[derive(Debug, Default, serde::Deserialize)]
pub struct DeployObservationMatrixPayload {
    pub max_usdt_pairs: Option<usize>,
}

/// 查询 9 大套利算法的机会捕获数量、占比、平均净利（bps）与累计预期收益对比榜。
pub async fn get_algorithm_opportunity_stats(
    headers: HeaderMap,
    State(engine): State<ArbitrageEngine>,
) -> impl IntoResponse {
    if let Err(err) = resolve_request_session(&headers, &engine) {
        return err.into_response();
    }
    Json(json!({
        "ok": true,
        "algorithm_stats": engine.algorithm_opportunity_stats(),
    }))
    .into_response()
}

/// 一键部署多算法全币池影子观测矩阵：自动从已同步目录开启高活跃多所共同交易对并部署 9 大非 VIP 算法的 `ShadowPaper` 零下单观测实例。
pub async fn deploy_observation_matrix(
    headers: HeaderMap,
    State(engine): State<ArbitrageEngine>,
    payload: Option<Json<DeployObservationMatrixPayload>>,
) -> impl IntoResponse {
    let sess = match require_mutation_session(&headers, &engine) {
        Ok(s) => s,
        Err(err) => return err.into_response(),
    };
    let max_pairs = payload
        .and_then(|Json(p)| p.max_usdt_pairs)
        .unwrap_or(24)
        .clamp(8, 36);
    let report = engine.rule_engine.deploy_observation_matrix(
        &engine.catalog,
        &engine.account_registry,
        max_pairs,
    );
    let (added_subs, removed_subs) = engine.reconcile_subscriptions();
    engine.audit_store.record(
        sess.username,
        "strategies",
        "deploy_observation_matrix",
        format!(
            "Deployed 12-algorithm (9 Arbitrage + 3 Quant) ShadowPaper observation matrix across {} USDT pairs + {} cross/stable pairs (subs +{} / -{})",
            report.usdt_symbols_activated.len(),
            report.cross_and_stable_symbols_activated.len(),
            added_subs.len(),
            removed_subs.len()
        ),
        engine.config_mgr.version(),
    );
    Json(json!({
        "ok": true,
        "report": report,
        "rules": engine.rule_engine.list_rules(),
        "instances": engine.rule_engine.list_instances(),
        "subscriptions": engine.sub_governor.snapshot(),
    }))
    .into_response()
}

/// 查询嵌入式列式 Parquet 量化特征库落盘状态、GBDT 自动训练门禁指标与规则量化到期验真统计。
pub async fn get_quant_feature_store(
    headers: HeaderMap,
    State(engine): State<ArbitrageEngine>,
) -> impl IntoResponse {
    if let Err(err) = resolve_request_session(&headers, &engine) {
        return err.into_response();
    }
    Json(json!({
        "ok": true,
        "feature_store": engine.feature_store_status(),
    }))
    .into_response()
}

/// 手动立即触发一轮服务端 GBDT 模型训练与 15m 隔离带样本外门禁校验（在线节点自动下发重训指令）。
pub async fn trigger_quant_auto_train(
    headers: HeaderMap,
    State(engine): State<ArbitrageEngine>,
) -> impl IntoResponse {
    let operator = match require_mutation_session(&headers, &engine) {
        Ok(s) => s,
        Err(err) => return err.into_response(),
    };
    let notified_workers = engine.fleet.broadcast_worker_command("retrain_quant_ml");
    if notified_workers > 0 {
        engine.audit_store.record(
            operator.username,
            "strategies",
            "trigger_quant_auto_train",
            format!(
                "Dispatched GBDT auto-train & OOS gate validation to {} online worker(s)",
                notified_workers
            ),
            engine.config_mgr.version(),
        );
        return Json(json!({
            "ok": true,
            "dispatched_to_workers": notified_workers,
            "message": format!("已向 {} 台执行节点下发训练指令，数秒内将通过心跳返回最新门禁结果", notified_workers),
            "feature_store": engine.feature_store_status(),
        }))
        .into_response();
    }

    let collector = engine.feature_collector.clone();
    let now_ms = chrono::Utc::now().timestamp_millis();
    match tokio::task::spawn_blocking(move || collector.trigger_manual_retrain(now_ms)).await {
        Ok(Ok(ml_status)) => {
            engine.audit_store.record(
                operator.username,
                "strategies",
                "trigger_quant_auto_train",
                format!("Manual GBDT training completed: {}", ml_status.gate_summary),
                engine.config_mgr.version(),
            );
            Json(json!({
                "ok": true,
                "dispatched_to_workers": 0,
                "ml_auto_train": ml_status,
                "feature_store": engine.feature_store_status(),
            }))
            .into_response()
        }
        Ok(Err(err)) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": err.to_string() })),
        )
            .into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": err.to_string() })),
        )
            .into_response(),
    }
}

/// 下载指定按日归档的 Snappy 列式 Apache Parquet 量化特征样本文件（供本地 LightGBM / XGBoost 离线训练）。
pub async fn download_quant_parquet_file(
    headers: HeaderMap,
    Path(file_name): Path<String>,
    State(engine): State<ArbitrageEngine>,
) -> impl IntoResponse {
    if let Err(err) = resolve_request_session(&headers, &engine) {
        return err.into_response();
    }
    if !crate::quant::feature_store::is_safe_parquet_filename(&file_name) {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "Invalid Parquet filename" })),
        )
            .into_response();
    }
    let mut candidate_dirs = vec![engine.feature_collector.storage_dir().to_path_buf()];
    if let Some(remote_dir) = engine
        .feature_store_status()
        .storage_dir
        .trim()
        .is_empty()
        .then_some(())
        .map_or_else(
            || {
                Some(std::path::PathBuf::from(
                    engine.feature_store_status().storage_dir,
                ))
            },
            |_| None,
        )
    {
        if !candidate_dirs.contains(&remote_dir) {
            candidate_dirs.push(remote_dir);
        }
    }
    for dir in candidate_dirs {
        let full = dir.join(&file_name);
        if full.is_file() {
            if let Ok(bytes) = std::fs::read(&full) {
                let disp = format!("attachment; filename=\"{}\"", file_name);
                return (
                    StatusCode::OK,
                    [
                        (
                            axum::http::header::CONTENT_TYPE,
                            "application/octet-stream".to_string(),
                        ),
                        (axum::http::header::CONTENT_DISPOSITION, disp),
                    ],
                    bytes,
                )
                    .into_response();
            }
        }
    }
    (
        StatusCode::NOT_FOUND,
        Json(json!({ "ok": false, "error": "Parquet file not found on host" })),
    )
        .into_response()
}

// --- 5. Dynamic Market Data Subscription & Sharding Governor ---

pub async fn get_subscriptions(
    headers: HeaderMap,
    State(engine): State<ArbitrageEngine>,
) -> impl IntoResponse {
    if let Err(err) = resolve_request_session(&headers, &engine) {
        return err.into_response();
    }
    Json(json!({
        "ok": true,
        "subscriptions": engine.sub_governor.snapshot()
    }))
    .into_response()
}

pub async fn update_subscription_governor(
    headers: HeaderMap,
    State(engine): State<ArbitrageEngine>,
    Json(cfg): Json<SubscriptionGovernorConfig>,
) -> impl IntoResponse {
    let sess = match require_mutation_session(&headers, &engine) {
        Ok(s) => s,
        Err(err) => return err.into_response(),
    };
    engine.sub_governor.update_config(cfg);
    let (added, removed) = engine.reconcile_subscriptions();
    let snap = engine.sub_governor.snapshot();
    engine.audit_store.record(
        sess.username,
        "subscriptions",
        "update_governor",
        format!(
            "Updated WS Subscription Governor (default={:?}, shard_cap={}, active_topics={}, shards={})",
            snap.config.default_depth_tier,
            snap.config.max_streams_per_ws_shard,
            snap.active_topics_count,
            snap.total_ws_shards
        ),
        engine.config_mgr.version(),
    );
    Json(json!({
        "ok": true,
        "subscriptions": snap,
        "topics_added": added.len(),
        "topics_removed": removed.len(),
    }))
    .into_response()
}

// --- 6. Treasury Protected NAV, Macro Beta Hedge & Ledger Reconciler ---

pub async fn get_treasury(
    headers: HeaderMap,
    State(engine): State<ArbitrageEngine>,
) -> impl IntoResponse {
    if let Err(err) = resolve_request_session(&headers, &engine) {
        return err.into_response();
    }
    Json(json!({
        "ok": true,
        "treasury": engine.treasury.snapshot(&engine.portfolio, &engine.store)
    }))
    .into_response()
}

#[derive(Debug, Deserialize)]
pub struct CrossChainTransferPayload {
    pub from_exchange: ExchangeId,
    pub to_exchange: ExchangeId,
    pub asset: String,
    pub amount: Decimal,
}

pub async fn initiate_treasury_transfer(
    headers: HeaderMap,
    State(engine): State<ArbitrageEngine>,
    Json(req): Json<CrossChainTransferPayload>,
) -> impl IntoResponse {
    let sess = match require_mutation_session(&headers, &engine) {
        Ok(s) => s,
        Err(err) => return err.into_response(),
    };
    match engine.treasury.initiate_cross_chain_transfer(
        &engine.portfolio,
        &engine.catalog,
        &engine.store,
        req.from_exchange,
        req.to_exchange,
        &req.asset,
        req.amount,
    ) {
        Ok(tx) => {
            let nav_dd = engine.evaluate_protected_nav_drawdown_usd();
            engine.audit_store.record(
                sess.username,
                "treasury",
                "initiate_transfer",
                format!(
                    "Initiated in-flight transfer {} {} via {} ({} -> {}, Protected NAV DD=${})",
                    tx.amount, tx.asset, tx.chain, tx.from_exchange, tx.to_exchange, nav_dd
                ),
                engine.config_mgr.version(),
            );
            (
                StatusCode::OK,
                Json(json!({
                    "ok": true,
                    "transfer": tx,
                    "protected_nav_drawdown_usd": nav_dd,
                    "treasury": engine.treasury.snapshot(&engine.portfolio, &engine.store),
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

pub async fn settle_treasury_transfer(
    headers: HeaderMap,
    Path(transfer_id): Path<Uuid>,
    State(engine): State<ArbitrageEngine>,
) -> impl IntoResponse {
    let sess = match require_mutation_session(&headers, &engine) {
        Ok(s) => s,
        Err(err) => return err.into_response(),
    };
    match engine
        .treasury
        .settle_transfer(transfer_id, &engine.portfolio)
    {
        Ok(tx) => {
            engine.audit_store.record(
                sess.username,
                "treasury",
                "settle_transfer",
                format!(
                    "Credited in-flight transfer {} ({} {} arrived on {})",
                    tx.transfer_id, tx.net_arrival_amount, tx.asset, tx.to_exchange
                ),
                engine.config_mgr.version(),
            );
            Json(json!({
                "ok": true,
                "transfer": tx,
                "treasury": engine.treasury.snapshot(&engine.portfolio, &engine.store),
            }))
            .into_response()
        }
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": err.to_string() })),
        )
            .into_response(),
    }
}

pub async fn sync_macro_hedge(
    headers: HeaderMap,
    State(engine): State<ArbitrageEngine>,
) -> impl IntoResponse {
    let sess = match require_mutation_session(&headers, &engine) {
        Ok(s) => s,
        Err(err) => return err.into_response(),
    };
    let snap = engine
        .treasury
        .sync_macro_base_inventory_hedge(&engine.portfolio, &engine.store);
    engine.audit_store.record(
        sess.username,
        "treasury",
        "sync_macro_hedge",
        format!(
            "Synced Macro Base-Inventory Perp Hedge (hedged=${}, coverage={}%)",
            snap.total_hedged_usd, snap.overall_coverage_pct
        ),
        engine.config_mgr.version(),
    );
    Json(json!({
        "ok": true,
        "macro_hedge": snap,
        "treasury": engine.treasury.snapshot(&engine.portfolio, &engine.store),
    }))
    .into_response()
}

pub async fn clear_macro_hedge(
    headers: HeaderMap,
    State(engine): State<ArbitrageEngine>,
) -> impl IntoResponse {
    let sess = match require_mutation_session(&headers, &engine) {
        Ok(s) => s,
        Err(err) => return err.into_response(),
    };
    engine.treasury.clear_macro_hedge();
    engine.audit_store.record(
        sess.username,
        "treasury",
        "clear_macro_hedge",
        "Disabled Macro Base-Inventory Perp Hedge overlay",
        engine.config_mgr.version(),
    );
    Json(json!({
        "ok": true,
        "treasury": engine.treasury.snapshot(&engine.portfolio, &engine.store),
    }))
    .into_response()
}

pub async fn reconcile_treasury_ledger(
    headers: HeaderMap,
    State(engine): State<ArbitrageEngine>,
) -> impl IntoResponse {
    if let Err(err) = require_mutation_session(&headers, &engine) {
        return err.into_response();
    }
    let report = engine
        .treasury
        .reconcile_ledger(&engine.portfolio, &engine.store);
    Json(json!({ "ok": true, "reconciliation": report })).into_response()
}

/// 查询当前 Hyperliquid 官方 HLP 做市金库的实时 APR、TVL、锁仓倒计时与划转记录。
pub async fn get_hlp_vault(
    headers: HeaderMap,
    State(engine): State<ArbitrageEngine>,
) -> impl IntoResponse {
    if let Err(err) = resolve_request_session(&headers, &engine) {
        return err.into_response();
    }
    Json(json!({
        "ok": true,
        "hlp_vault": engine.treasury.hlp_vault.snapshot(),
    }))
    .into_response()
}

/// 手动触发一次 Hyperliquid `/info` HLP 金库公开收益率与钱包份额同步。
pub async fn refresh_hlp_vault(
    headers: HeaderMap,
    State(engine): State<ArbitrageEngine>,
) -> impl IntoResponse {
    if let Err(err) = require_mutation_session(&headers, &engine) {
        return err.into_response();
    }
    engine
        .treasury
        .hlp_vault
        .refresh_remote_telemetry(&engine.account_registry)
        .await;
    engine.publish_rcu_snapshot();
    Json(json!({
        "ok": true,
        "hlp_vault": engine.treasury.hlp_vault.snapshot(),
        "treasury": engine.treasury.snapshot(&engine.portfolio, &engine.store),
    }))
    .into_response()
}

/// 执行带 4 天（96 小时）锁定期确认保护的人工 HLP 金库 USDC 存入或赎回。
pub async fn transfer_hlp_vault(
    headers: HeaderMap,
    State(engine): State<ArbitrageEngine>,
    Json(req): Json<crate::treasury::hlp_vault::HlpVaultTransferRequest>,
) -> impl IntoResponse {
    let sess = match require_mutation_session(&headers, &engine) {
        Ok(s) => s,
        Err(err) => return err.into_response(),
    };
    let now_ms = chrono::Utc::now().timestamp_millis();
    let is_deposit = req.is_deposit;
    match engine
        .treasury
        .hlp_vault
        .execute_manual_transfer(req, &engine.account_registry, &engine.portfolio, now_ms)
        .await
    {
        Ok(rec) => {
            let nav_dd = engine.evaluate_protected_nav_drawdown_usd();
            engine.audit_store.record(
                sess.username,
                "treasury",
                if is_deposit {
                    "hlp_vault_deposit"
                } else {
                    "hlp_vault_withdraw"
                },
                format!(
                    "HLP Vault {} {} USDC ({}, Protected NAV DD=${})",
                    if is_deposit { "Deposit" } else { "Withdraw" },
                    rec.amount_usdc,
                    rec.execution_mode,
                    nav_dd
                ),
                engine.config_mgr.version(),
            );
            engine.publish_rcu_snapshot();
            Json(json!({
                "ok": true,
                "record": rec,
                "hlp_vault": engine.treasury.hlp_vault.snapshot(),
                "treasury": engine.treasury.snapshot(&engine.portfolio, &engine.store),
            }))
            .into_response()
        }
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": err.to_string() })),
        )
            .into_response(),
    }
}

// --- 7. OMS Dust Sweeper & PnL Waterfall ---

pub async fn sweep_oms_dust(
    headers: HeaderMap,
    State(engine): State<ArbitrageEngine>,
) -> impl IntoResponse {
    let sess = match require_mutation_session(&headers, &engine) {
        Ok(s) => s,
        Err(err) => return err.into_response(),
    };
    let (swept_count, recovered_usd) = engine
        .oms
        .sweep_ready_dust(&engine.store, &engine.portfolio);
    engine.audit_store.record(
        sess.username,
        "oms",
        "sweep_dust",
        format!(
            "Swept {} residual dust positions (+${} USDT)",
            swept_count, recovered_usd
        ),
        engine.config_mgr.version(),
    );
    Json(json!({
        "ok": true,
        "swept_count": swept_count,
        "recovered_usd": recovered_usd,
        "dust": engine.oms.list_dust(&engine.store),
    }))
    .into_response()
}

pub async fn get_pnl_waterfall(
    headers: HeaderMap,
    State(engine): State<ArbitrageEngine>,
) -> impl IntoResponse {
    if let Err(err) = resolve_request_session(&headers, &engine) {
        return err.into_response();
    }
    Json(json!({
        "ok": true,
        "waterfall": engine.oms.waterfall_snapshot(),
        "dust": engine.oms.list_dust(&engine.store),
    }))
    .into_response()
}

// --- 8. Event-Driven Backtester & Alpha Decay Lab ---

pub async fn run_backtest(
    headers: HeaderMap,
    State(engine): State<ArbitrageEngine>,
    Json(req): Json<BacktestRequest>,
) -> impl IntoResponse {
    if let Err(err) = require_mutation_session(&headers, &engine) {
        return err.into_response();
    }
    let report = engine.backtest_lab.run_event_driven_backtest(req);
    Json(json!({ "ok": true, "report": report })).into_response()
}

pub async fn get_alpha_decay(
    headers: HeaderMap,
    State(engine): State<ArbitrageEngine>,
) -> impl IntoResponse {
    if let Err(err) = resolve_request_session(&headers, &engine) {
        return err.into_response();
    }
    Json(json!({
        "ok": true,
        "alpha_decay": engine.backtest_lab.decay_summary(),
        "latest_backtest": engine.backtest_lab.latest_backtest(),
    }))
    .into_response()
}

// --- 9. RiskOfficer Master Ceiling, Black-Swan Venue Isolation & Config Rollback ---

pub async fn get_risk_ceiling(
    headers: HeaderMap,
    State(engine): State<ArbitrageEngine>,
) -> impl IntoResponse {
    if let Err(err) = resolve_request_session(&headers, &engine) {
        return err.into_response();
    }
    Json(json!({
        "ok": true,
        "master_ceiling": engine.risk_engine.master_ceiling(),
        "risk": engine.risk_engine.status_snapshot_with_store(Some(&engine.store)),
    }))
    .into_response()
}

pub async fn update_risk_ceiling(
    headers: HeaderMap,
    State(engine): State<ArbitrageEngine>,
    Json(ceiling): Json<MasterRiskCeiling>,
) -> impl IntoResponse {
    let sess = match require_mutation_session(&headers, &engine) {
        Ok(s) => s,
        Err(err) => return err.into_response(),
    };
    if !sess.role.can_edit_risk_ceilings() {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({
                "ok": false,
                "error": "RBAC Denied: only RiskOfficer or SuperAdmin may edit MasterRiskCeiling & Black-Swan thresholds"
            })),
        )
            .into_response();
    }
    match engine.risk_engine.update_master_ceiling(ceiling) {
        Ok(saved) => {
            engine.audit_store.record(
                sess.username,
                "risk",
                "update_master_ceiling",
                format!(
                    "Updated RiskOfficer ceiling (max_order=${}, max_dd=${}, rational_spread={}bps, depeg={}bps)",
                    saved.ceiling_max_order_usd,
                    saved.ceiling_max_daily_drawdown_usd,
                    saved.max_rational_spread_bps,
                    saved.max_stablecoin_depeg_bps
                ),
                engine.config_mgr.version(),
            );
            Json(json!({ "ok": true, "master_ceiling": saved })).into_response()
        }
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": err.to_string() })),
        )
            .into_response(),
    }
}

#[derive(Debug, Deserialize)]
pub struct IsolateVenuePayload {
    pub exchange: ExchangeId,
    pub isolated: bool,
}

pub async fn isolate_venue(
    headers: HeaderMap,
    State(engine): State<ArbitrageEngine>,
    Json(req): Json<IsolateVenuePayload>,
) -> impl IntoResponse {
    let sess = match require_mutation_session(&headers, &engine) {
        Ok(s) => s,
        Err(err) => return err.into_response(),
    };
    engine
        .risk_engine
        .set_venue_isolated(req.exchange, req.isolated);
    engine.audit_store.record(
        sess.username,
        "risk",
        "venue_isolation",
        format!("Set venue {} isolated={}", req.exchange, req.isolated),
        engine.config_mgr.version(),
    );
    Json(json!({
        "ok": true,
        "risk": engine.risk_engine.status_snapshot_with_store(Some(&engine.store))
    }))
    .into_response()
}

pub async fn list_config_versions(
    headers: HeaderMap,
    State(engine): State<ArbitrageEngine>,
) -> impl IntoResponse {
    if let Err(err) = resolve_request_session(&headers, &engine) {
        return err.into_response();
    }
    Json(json!({
        "ok": true,
        "current_version": engine.config_mgr.version(),
        "versions": engine.config_mgr.list_versions(),
    }))
    .into_response()
}

pub async fn rollback_config_version(
    headers: HeaderMap,
    Path(target_ver): Path<u64>,
    State(engine): State<ArbitrageEngine>,
) -> impl IntoResponse {
    let sess = match require_mutation_session(&headers, &engine) {
        Ok(s) => s,
        Err(err) => return err.into_response(),
    };
    match engine
        .config_mgr
        .rollback_to_version(target_ver, &sess.username, true)
    {
        Ok((new_ver, cfg)) => {
            engine.risk_engine.clear_cooldown();
            engine.audit_store.record(
                sess.username,
                "system",
                "rollback_config",
                format!(
                    "Rolled back system configuration to v{} (new v{})",
                    target_ver, new_ver
                ),
                new_ver,
            );
            Json(json!({
                "ok": true,
                "version": new_ver,
                "config": cfg,
                "versions": engine.config_mgr.list_versions(),
            }))
            .into_response()
        }
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": err.to_string() })),
        )
            .into_response(),
    }
}

// --- 10. Prometheus /metrics OpenMetrics Exporter ---

/// 判断来自公网反向代理（携带 `X-Forwarded-For`）的监控请求是否已携带有效会话或内部集群令牌；本机直连探针保持免配置兼容。
fn is_public_observability_authorized(headers: &HeaderMap, engine: &ArbitrageEngine) -> bool {
    let from_external_proxy =
        headers.contains_key("x-forwarded-for") || headers.contains_key("x-real-ip");
    let force_auth = std::env::var("ARB_PROTECT_PUBLIC_METRICS")
        .ok()
        .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
    if !from_external_proxy && !force_auth {
        return true;
    }
    resolve_request_session(headers, engine).is_ok()
        || engine.fleet.verify_node_token(
            headers
                .get(crate::fleet::CLUSTER_TOKEN_HEADER)
                .and_then(|v| v.to_str().ok()),
        )
}

pub async fn prometheus_metrics(
    headers: HeaderMap,
    State(engine): State<ArbitrageEngine>,
) -> impl IntoResponse {
    if !is_public_observability_authorized(&headers, &engine) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "ok": false, "error": "Authentication required for external metrics access" })),
        )
            .into_response();
    }
    (
        [(
            header::CONTENT_TYPE,
            "text/plain; version=0.0.4; charset=utf-8",
        )],
        engine.export_prometheus_metrics(),
    )
        .into_response()
}

/// 健康自检接口：本机探针直接放行，经外网反向代理访问时要求携带有效会话或集群令牌，并在阻塞池执行数据库巡检防占用异步工作线程。
pub async fn get_runtime_diagnostics_public(
    headers: HeaderMap,
    State(engine): State<ArbitrageEngine>,
) -> impl IntoResponse {
    if !is_public_observability_authorized(&headers, &engine) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "ok": false, "error": "Authentication required for external diagnostics access" })),
        )
            .into_response();
    }
    let eng_bg = engine.clone();
    match tokio::task::spawn_blocking(move || eng_bg.collect_runtime_diagnostics()).await {
        Ok(report) => Json(report).into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": format!("Diagnostics task error: {}", err) })),
        )
            .into_response(),
    }
}

/// 管理端认证版全链路运行诊断报告接口，在阻塞线程池采集数据库与系统自检快照，返回包含告警与组件建议的完整状态。
pub async fn get_runtime_diagnostics_admin(
    headers: HeaderMap,
    State(engine): State<ArbitrageEngine>,
) -> impl IntoResponse {
    if let Err(err) = resolve_request_session(&headers, &engine) {
        return err.into_response();
    }
    let eng_bg = engine.clone();
    let decay = engine.backtest_lab.decay_summary();
    match tokio::task::spawn_blocking(move || eng_bg.collect_runtime_diagnostics()).await {
        Ok(report) => Json(json!({
            "ok": true,
            "diagnostics": report,
            "alpha_decay": decay,
        }))
        .into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": format!("Diagnostics task error: {}", err) })),
        )
            .into_response(),
    }
}

// --- 11. v2.0 Cluster Sharding, Strategy Fault Sandbox & 500-Pair Stress Benchmark APIs ---

pub async fn get_cluster_runtime(
    headers: HeaderMap,
    State(engine): State<ArbitrageEngine>,
) -> impl IntoResponse {
    if let Err(err) = resolve_request_session(&headers, &engine) {
        return err.into_response();
    }
    Json(json!({
        "ok": true,
        "cluster": engine.cluster.snapshot()
    }))
    .into_response()
}

#[derive(Debug, Deserialize)]
pub struct ResizeShardsRequest {
    pub worker_shards: usize,
}

pub async fn resize_cluster_shards_api(
    headers: HeaderMap,
    State(engine): State<ArbitrageEngine>,
    Json(req): Json<ResizeShardsRequest>,
) -> impl IntoResponse {
    let sess = match require_mutation_session(&headers, &engine) {
        Ok(s) => s,
        Err(err) => return err.into_response(),
    };
    let applied = engine.resize_cluster_shards(req.worker_shards);
    engine.audit_store.record(
        sess.username,
        "cluster",
        "resize_shards",
        format!(
            "Hot-resized partitioned strategy worker shards to {} and rebuilt O(1) FNV-1a symbol index",
            applied
        ),
        engine.config_mgr.version(),
    );
    engine.publish_rcu_snapshot();
    Json(json!({
        "ok": true,
        "worker_shards": applied,
        "cluster": engine.cluster.snapshot()
    }))
    .into_response()
}

pub async fn reset_strategy_sandbox(
    headers: HeaderMap,
    Path(strategy_id): Path<String>,
    State(engine): State<ArbitrageEngine>,
) -> impl IntoResponse {
    let sess = match require_mutation_session(&headers, &engine) {
        Ok(s) => s,
        Err(err) => return err.into_response(),
    };
    let restored = engine.cluster.sandbox.reset_sandbox(&strategy_id);
    if restored {
        engine.audit_store.record(
            sess.username,
            "cluster",
            "reset_strategy_sandbox",
            format!(
                "Cleared quarantine and restored strategy sandbox '{}'",
                strategy_id
            ),
            engine.config_mgr.version(),
        );
        engine.publish_rcu_snapshot();
    }
    Json(json!({
        "ok": restored,
        "strategy_id": strategy_id,
        "cluster": engine.cluster.snapshot()
    }))
    .into_response()
}

#[derive(Debug, Deserialize)]
pub struct FaultDrillRequest {
    pub strategy_id: String,
}

pub async fn trigger_sandbox_fault_drill(
    headers: HeaderMap,
    State(engine): State<ArbitrageEngine>,
    Json(req): Json<FaultDrillRequest>,
) -> impl IntoResponse {
    let sess = match require_super_admin_session(&headers, &engine) {
        Ok(s) => s,
        Err(err) => return err.into_response(),
    };
    if engine.config_mgr.get().execution_mode == crate::config::ExecutionMode::Live {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "ok": false,
                "error": "Safety Guard: sandbox panic drills are prohibited while execution_mode is 'live'"
            })),
        )
            .into_response();
    }
    let label = match req.strategy_id.as_str() {
        "core-spatial" => "Cross-CEX Spatial Engine",
        "core-funding" => "Spot-Perp Funding Engine",
        "core-triangular" => "Auto-Graph Triangular Engine",
        "core-dislocation-sniper" => "Dislocation & Wick Sniper Engine",
        other => other,
    };
    engine
        .cluster
        .sandbox
        .arm_fault_drill(&req.strategy_id, label);

    // Immediately evaluate a dirty batch so catch_unwind isolates the panic deterministically
    let probe_batch = vec![
        "BTC/USDT".to_string(),
        "ETH/BTC".to_string(),
        "SOL/USDT".to_string(),
    ];
    engine.evaluate_shard_dirty_batch(&probe_batch).await;

    engine.audit_store.record(
        sess.username,
        "cluster",
        "sandbox_fault_drill",
        format!(
            "Injected real Rust panic drill into sandbox '{}' -> isolated via std::panic::catch_unwind",
            req.strategy_id
        ),
        engine.config_mgr.version(),
    );
    engine.publish_rcu_snapshot();

    Json(json!({
        "ok": true,
        "strategy_id": req.strategy_id,
        "message": format!("Fault drill executed: '{}' panic caught & quarantined without crashing shard!", req.strategy_id),
        "cluster": engine.cluster.snapshot()
    }))
    .into_response()
}

#[derive(Debug, Deserialize)]
pub struct StressBenchmarkRequest {
    #[serde(default = "default_bench_pairs")]
    pub num_pairs: usize,
    #[serde(default = "default_bench_strategies")]
    pub num_strategies: usize,
    #[serde(default = "default_bench_shards")]
    pub num_shards: usize,
    #[serde(default = "default_bench_ticks")]
    pub burst_ticks: u64,
}

fn default_bench_pairs() -> usize {
    500
}
fn default_bench_strategies() -> usize {
    60
}
fn default_bench_shards() -> usize {
    8
}
fn default_bench_ticks() -> u64 {
    25_000
}

pub async fn run_cluster_stress_benchmark(
    headers: HeaderMap,
    State(engine): State<ArbitrageEngine>,
    Json(req): Json<StressBenchmarkRequest>,
) -> impl IntoResponse {
    let sess = match require_super_admin_session(&headers, &engine) {
        Ok(s) => s,
        Err(err) => return err.into_response(),
    };

    let report = engine.cluster.run_high_scale_stress_benchmark(
        req.num_pairs.clamp(1, BENCHMARK_MAX_PAIRS),
        req.num_strategies.clamp(1, BENCHMARK_MAX_STRATEGIES),
        req.num_shards.clamp(1, BENCHMARK_MAX_SHARDS),
        req.burst_ticks.clamp(100, BENCHMARK_MAX_BURST_TICKS),
    );
    engine.cluster.set_last_benchmark(report.clone());
    engine.audit_store.record(
        sess.username,
        "cluster",
        "stress_benchmark",
        format!(
            "Ran {} pairs x {} strategies x {} ticks stress benchmark across {} shards ({} ticks/s, pruned {}%)",
            report.simulated_pairs,
            report.simulated_strategies,
            report.burst_ticks_injected,
            report.worker_shards,
            report.throughput_ticks_per_sec,
            report.inverted_index_pruned_pct
        ),
        engine.config_mgr.version(),
    );
    engine.publish_rcu_snapshot();

    Json(json!({
        "ok": true,
        "report": report,
        "cluster": engine.cluster.snapshot()
    }))
    .into_response()
}

// --- 12. v3.0 Distributed Control-Plane & Autonomous Worker Fleet Scheduling APIs ---

fn verify_internal_cluster_rpc(
    headers: &HeaderMap,
    engine: &ArbitrageEngine,
    method: &str,
    path: &str,
) -> bool {
    let tok = headers
        .get(crate::fleet::CLUSTER_TOKEN_HEADER)
        .and_then(|v| v.to_str().ok());
    let ts = headers
        .get(crate::fleet::CLUSTER_TIMESTAMP_HEADER)
        .and_then(|v| v.to_str().ok());
    let sig = headers
        .get(crate::fleet::CLUSTER_SIGNATURE_HEADER)
        .and_then(|v| v.to_str().ok());
    engine.fleet.verify_internal_rpc(tok, ts, sig, method, path)
}

pub async fn get_admin_fleet(
    headers: HeaderMap,
    State(engine): State<ArbitrageEngine>,
) -> impl IntoResponse {
    if let Err(err) = resolve_request_session(&headers, &engine) {
        return err.into_response();
    }
    Json(json!({
        "ok": true,
        "fleet": engine.fleet.snapshot(&engine)
    }))
    .into_response()
}

pub async fn assign_strategy_to_worker(
    headers: HeaderMap,
    State(engine): State<ArbitrageEngine>,
    Json(req): Json<crate::types::AssignStrategyNodeRequest>,
) -> impl IntoResponse {
    let sess = match require_mutation_session(&headers, &engine) {
        Ok(s) => s,
        Err(err) => return err.into_response(),
    };

    match engine.fleet.assign_strategy(req.clone(), &engine) {
        Ok(lease) => {
            engine.audit_store.record(
                sess.username,
                "fleet_scheduler",
                "assign_strategy_node",
                format!(
                    "Scheduled strategy '{}' -> {:?} (policy={:?}, lease_epoch={})",
                    lease.instance_id,
                    lease.assigned_node_id,
                    lease.placement_policy,
                    lease.lease_epoch
                ),
                engine.config_mgr.version(),
            );
            engine.publish_rcu_snapshot();
            Json(json!({
                "ok": true,
                "lease": lease,
                "fleet": engine.fleet.snapshot(&engine)
            }))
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
pub struct NodeDrainRequest {
    pub drain: bool,
}

pub async fn drain_or_resume_worker_node(
    headers: HeaderMap,
    Path(node_id): Path<String>,
    State(engine): State<ArbitrageEngine>,
    Json(req): Json<NodeDrainRequest>,
) -> impl IntoResponse {
    let sess = match require_mutation_session(&headers, &engine) {
        Ok(s) => s,
        Err(err) => return err.into_response(),
    };

    match engine.fleet.set_node_drain(&node_id, req.drain, &engine) {
        Ok(events) => {
            engine.audit_store.record(
                sess.username,
                "fleet_scheduler",
                if req.drain {
                    "drain_node"
                } else {
                    "resume_node"
                },
                format!(
                    "{} worker node '{}' (migrated {} strategy leases)",
                    if req.drain { "Drained" } else { "Resumed" },
                    node_id,
                    events.len()
                ),
                engine.config_mgr.version(),
            );
            engine.publish_rcu_snapshot();
            Json(json!({
                "ok": true,
                "node_id": node_id,
                "drain": req.drain,
                "migrated_events": events,
                "fleet": engine.fleet.snapshot(&engine)
            }))
            .into_response()
        }
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": err.to_string() })),
        )
            .into_response(),
    }
}

pub async fn trigger_worker_failover_drill(
    headers: HeaderMap,
    Path(node_id): Path<String>,
    State(engine): State<ArbitrageEngine>,
) -> impl IntoResponse {
    let sess = match require_mutation_session(&headers, &engine) {
        Ok(s) => s,
        Err(err) => return err.into_response(),
    };

    match engine.fleet.simulate_node_outage_drill(&node_id, &engine) {
        Ok(events) => {
            engine.alert_mgr.emit(
                crate::alerts::AlertSeverity::Critical,
                "fleet_failover_drill",
                format!("Node Crash Drill ({}) — Fencing Lease Failover Executed", node_id),
                format!(
                    "Revoked stale lease on '{}' and automatically migrated {} strategies to surviving online workers with incremented lease_epoch.",
                    node_id,
                    events.len()
                ),
            );
            engine.audit_store.record(
                sess.username,
                "fleet_scheduler",
                "node_failover_drill",
                format!(
                    "Simulated outage on '{}' -> fenced stale epoch and migrated {} strategies",
                    node_id,
                    events.len()
                ),
                engine.config_mgr.version(),
            );
            engine.publish_rcu_snapshot();
            Json(json!({
                "ok": true,
                "node_id": node_id,
                "migrated_events": events,
                "fleet": engine.fleet.snapshot(&engine)
            }))
            .into_response()
        }
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": err.to_string() })),
        )
            .into_response(),
    }
}

pub async fn update_fleet_policy_api(
    headers: HeaderMap,
    State(engine): State<ArbitrageEngine>,
    Json(req): Json<crate::types::FleetPolicyUpdateRequest>,
) -> impl IntoResponse {
    let sess = match require_mutation_session(&headers, &engine) {
        Ok(s) => s,
        Err(err) => return err.into_response(),
    };
    engine.fleet.update_policy(req.clone());
    engine.audit_store.record(
        sess.username,
        "fleet_scheduler",
        "update_fleet_policy",
        format!(
            "Updated fleet policy (auto_failover={}, lease_ttl={}ms, hb_timeout={}ms)",
            req.auto_failover_enabled, req.lease_ttl_ms, req.heartbeat_timeout_ms
        ),
        engine.config_mgr.version(),
    );
    engine.publish_rcu_snapshot();
    Json(json!({
        "ok": true,
        "fleet": engine.fleet.snapshot(&engine)
    }))
    .into_response()
}

// --- Worker <-> Control-Plane Authenticated Internal RPC ---

pub async fn internal_worker_register(
    headers: HeaderMap,
    State(engine): State<ArbitrageEngine>,
    Json(req): Json<crate::types::WorkerRegisterRequest>,
) -> impl IntoResponse {
    if !verify_internal_cluster_rpc(
        &headers,
        &engine,
        "POST",
        "/api/v1/cluster/internal/register",
    ) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "ok": false, "error": "Invalid or missing X-Cluster-Node-Token" })),
        )
            .into_response();
    }
    match engine.fleet.register_worker(req, &engine) {
        Ok(sync) => {
            engine.publish_rcu_snapshot();
            (StatusCode::OK, Json(sync)).into_response()
        }
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": err.to_string() })),
        )
            .into_response(),
    }
}

pub async fn internal_worker_heartbeat(
    headers: HeaderMap,
    State(engine): State<ArbitrageEngine>,
    Json(req): Json<crate::types::WorkerHeartbeatRequest>,
) -> impl IntoResponse {
    if !verify_internal_cluster_rpc(
        &headers,
        &engine,
        "POST",
        "/api/v1/cluster/internal/heartbeat",
    ) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "ok": false, "error": "Invalid or missing X-Cluster-Node-Token" })),
        )
            .into_response();
    }
    match engine.fleet.heartbeat_worker(req, &engine) {
        Ok(sync) => (StatusCode::OK, Json(sync)).into_response(),
        Err(err) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "error": err.to_string() })),
        )
            .into_response(),
    }
}

/// 工作节点遥测上报扩展信封：兼容旧版 `WorkerTelemetryPushRequest`，并附带工作节点直连交易所的精简盘口、资金费率镜像、原位信号衰减样本与列式特征库快照。
#[derive(Debug, Deserialize)]
pub struct WorkerTelemetryEnvelope {
    /// 按执行编号传输实例，旧节点缺少映射时保持未归属。
    #[serde(default)]
    pub execution_owners: std::collections::HashMap<uuid::Uuid, String>,
    #[serde(flatten)]
    pub base: crate::types::WorkerTelemetryPushRequest,
    #[serde(default)]
    pub venue_books: Vec<crate::types::OrderBookSnapshot>,
    #[serde(default)]
    pub venue_funding: Vec<crate::types::FundingRateTick>,
    #[serde(default)]
    pub decay_samples: Vec<crate::backtest::AlphaDecaySample>,
    #[serde(default)]
    pub feature_store_status: Option<crate::quant::FeatureStoreStatusSnapshot>,
}

pub async fn internal_worker_telemetry(
    headers: HeaderMap,
    State(engine): State<ArbitrageEngine>,
    Json(mut envelope): Json<WorkerTelemetryEnvelope>,
) -> impl IntoResponse {
    if !verify_internal_cluster_rpc(
        &headers,
        &engine,
        "POST",
        "/api/v1/cluster/internal/telemetry",
    ) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "ok": false, "error": "Invalid or missing X-Cluster-Node-Token" })),
        )
            .into_response();
    }
    // 仅接收本批次执行编号对应的归属，防止不同批次串联。
    for report in &mut envelope.base.executions {
        report.execution_instance_id = envelope.execution_owners.remove(&report.execution_id);
    }
    let has_new_execs = !envelope.base.executions.is_empty();
    let ack = engine.fleet.ingest_worker_telemetry(envelope.base, &engine);
    if ack.stale_lease_fenced {
        (StatusCode::CONFLICT, Json(ack)).into_response()
    } else {
        if has_new_execs {
            let _ = engine.evaluate_all_strategies_loss_protection().await;
        }
        for book in envelope.venue_books {
            engine.store.update_book(book);
        }
        for tick in envelope.venue_funding {
            engine.store.update_funding(tick);
        }
        if !envelope.decay_samples.is_empty() {
            engine
                .backtest_lab
                .ingest_remote_decay_samples(envelope.decay_samples);
        }
        if let Some(fs_status) = envelope.feature_store_status {
            engine.update_remote_feature_store_status(fs_status);
        }
        (StatusCode::OK, Json(ack)).into_response()
    }
}

// --- Standalone `arb-desk-api` <-> `arb-admin-api` Authenticated Internal Sync RPCs ---

pub fn build_sanitized_desk_snapshot_json(engine: &ArbitrageEngine) -> serde_json::Value {
    let mut full = serde_json::to_value(engine.dashboard_snapshot()).unwrap_or_else(|_| json!({}));
    if let Some(obj) = full.as_object_mut() {
        // Strip internal Admin configuration & exchange account vault records from Observation Desk payload
        obj.remove("accounts");
        obj.remove("account_pool_usage");
        obj.remove("rules");
        if let Some(conflicts) = obj.get_mut("pool_conflicts").and_then(|v| v.as_array_mut()) {
            for row in conflicts {
                if let Some(row_obj) = row.as_object_mut() {
                    row_obj.remove("shared_account_id");
                    row_obj.insert(
                        "shared_account_label".to_string(),
                        serde_json::Value::String("共用实盘主账户".to_string()),
                    );
                }
            }
        }
        if let Some(ledger_obj) = obj
            .get_mut("exchange_ledger")
            .and_then(|v| v.as_object_mut())
        {
            for list_key in [
                "account_statuses",
                "positions",
                "closed_positions",
                "orders",
                "trades",
            ] {
                if let Some(arr) = ledger_obj.get_mut(list_key).and_then(|v| v.as_array_mut()) {
                    for row in arr {
                        if let Some(row_obj) = row.as_object_mut() {
                            row_obj.remove("account_id");
                        }
                    }
                }
            }
        }
        if let Some(fs_obj) = obj
            .get_mut("quant_feature_store")
            .and_then(|v| v.as_object_mut())
        {
            fs_obj.insert(
                "storage_dir".to_string(),
                serde_json::Value::String("columnar://parquet-snappy".to_string()),
            );
        }
    }
    full
}

pub async fn internal_desk_auth_verify(
    headers: HeaderMap,
    State(engine): State<ArbitrageEngine>,
    Json(req): Json<LoginRequest>,
) -> impl IntoResponse {
    if !verify_internal_cluster_rpc(
        &headers,
        &engine,
        "POST",
        "/api/v1/cluster/internal/auth-verify",
    ) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "ok": false, "error": "Invalid or missing X-Cluster-Node-Token" })),
        )
            .into_response();
    }
    match engine
        .rbac
        .verify_credentials_for_portal(&req.username, &req.password, "desk")
    {
        Ok(user) => (
            StatusCode::OK,
            Json(json!({
                "ok": true,
                "user": user
            })),
        )
            .into_response(),
        Err(err) => {
            let msg = err.to_string();
            let code = if msg.contains("temporarily locked") {
                StatusCode::TOO_MANY_REQUESTS
            } else {
                StatusCode::UNAUTHORIZED
            };
            (code, Json(json!({ "ok": false, "error": msg }))).into_response()
        }
    }
}

pub async fn internal_desk_user_status(
    headers: HeaderMap,
    Path(username): Path<String>,
    State(engine): State<ArbitrageEngine>,
) -> impl IntoResponse {
    let expected_path = format!("/api/v1/cluster/internal/user-status/{}", username);
    if !verify_internal_cluster_rpc(&headers, &engine, "GET", &expected_path) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "ok": false, "error": "Invalid or missing X-Cluster-Node-Token" })),
        )
            .into_response();
    }
    match engine.rbac.get_user_public(&username) {
        Some(user) => (
            StatusCode::OK,
            Json(json!({
                "ok": true,
                "user": user
            })),
        )
            .into_response(),
        None => (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "error": "User not found" })),
        )
            .into_response(),
    }
}

/// 验证集群签名后返回只读的跨策略明细快照。
pub async fn internal_desk_strategy_records(
    headers: HeaderMap,
    State(engine): State<ArbitrageEngine>,
) -> impl IntoResponse {
    const PATH: &str = "/api/v1/cluster/internal/desk-strategy-records";
    if !verify_internal_cluster_rpc(&headers, &engine, "GET", PATH) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    Json(engine.strategy_records()).into_response()
}

pub async fn internal_desk_snapshot(
    headers: HeaderMap,
    State(engine): State<ArbitrageEngine>,
) -> impl IntoResponse {
    if !verify_internal_cluster_rpc(
        &headers,
        &engine,
        "GET",
        "/api/v1/cluster/internal/desk-snapshot",
    ) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "ok": false, "error": "Invalid or missing X-Cluster-Node-Token" })),
        )
            .into_response();
    }
    Json(build_sanitized_desk_snapshot_json(&engine)).into_response()
}

pub async fn internal_desk_executions_csv(
    headers: HeaderMap,
    State(engine): State<ArbitrageEngine>,
) -> impl IntoResponse {
    if !verify_internal_cluster_rpc(
        &headers,
        &engine,
        "GET",
        "/api/v1/cluster/internal/desk-executions.csv",
    ) {
        return (StatusCode::UNAUTHORIZED, "Unauthorized").into_response();
    }
    (
        [(header::CONTENT_TYPE, "text/csv; charset=utf-8")],
        engine.export_executions_csv(),
    )
        .into_response()
}

/// 校验内部集群 RPC 鉴权头并返回统一未授权响应（供观测端 Passkey 代理端点共用）。
fn verify_internal_passkey_rpc(
    headers: &HeaderMap,
    engine: &ArbitrageEngine,
    path: &str,
) -> Result<(), axum::response::Response> {
    if verify_internal_cluster_rpc(headers, engine, "POST", path) {
        Ok(())
    } else {
        Err((
            StatusCode::UNAUTHORIZED,
            Json(json!({ "ok": false, "error": "Invalid or missing X-Cluster-Node-Token" })),
        )
            .into_response())
    }
}

#[derive(Debug, Deserialize)]
pub struct InternalDeskPasskeyLoginOptionsReq {
    #[serde(default)]
    pub username: Option<String>,
    pub rp_id: String,
    #[serde(default)]
    pub client_scope: String,
}

/// 内部集群 RPC：为只读观测端（Desk）签发 Passkey 登录挑战。
pub async fn internal_desk_passkey_login_options(
    headers: HeaderMap,
    State(engine): State<ArbitrageEngine>,
    Json(req): Json<InternalDeskPasskeyLoginOptionsReq>,
) -> impl IntoResponse {
    if let Err(resp) = verify_internal_passkey_rpc(
        &headers,
        &engine,
        "/api/v1/cluster/internal/passkey/login/options",
    ) {
        return resp;
    }
    match engine.rbac.begin_passkey_login(
        req.username.as_deref(),
        &req.rp_id,
        "desk",
        &req.client_scope,
    ) {
        Ok((challenge_id, challenge, rp_id, allow_ids)) => {
            let allow_credentials: Vec<_> = allow_ids
                .into_iter()
                .map(|id| json!({ "type": "public-key", "id": id }))
                .collect();
            (
                StatusCode::OK,
                Json(json!({
                    "ok": true,
                    "challenge_id": challenge_id,
                    "publicKey": {
                        "challenge": challenge,
                        "rpId": rp_id,
                        "timeout": 120000,
                        "userVerification": "required",
                        "allowCredentials": allow_credentials
                    }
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
pub struct InternalDeskPasskeyLoginVerifyReq {
    pub challenge_id: String,
    pub credential_id: String,
    pub client_data_json: String,
    pub authenticator_data: String,
    pub signature: String,
    #[serde(default)]
    pub client_scope: String,
}

/// 内部集群 RPC：校验只读观测端（Desk）Passkey 登录断言，返回脱敏用户资料供观测端签发只读会话。
pub async fn internal_desk_passkey_login_verify(
    headers: HeaderMap,
    State(engine): State<ArbitrageEngine>,
    Json(req): Json<InternalDeskPasskeyLoginVerifyReq>,
) -> impl IntoResponse {
    if let Err(resp) = verify_internal_passkey_rpc(
        &headers,
        &engine,
        "/api/v1/cluster/internal/passkey/login/verify",
    ) {
        return resp;
    }
    match engine.rbac.complete_desk_passkey_login(
        &req.challenge_id,
        &req.credential_id,
        &req.client_data_json,
        &req.authenticator_data,
        &req.signature,
        &req.client_scope,
    ) {
        Ok(user) => {
            engine.audit_store.record(
                user.username.clone(),
                "security",
                "desk_passkey_login",
                format!("Authenticated into Read-Only Desk via Passkey (role={:?})", user.role),
                engine.config_mgr.version(),
            );
            (StatusCode::OK, Json(json!({ "ok": true, "user": user }))).into_response()
        }
        Err(err) => {
            let msg = err.to_string();
            (
                map_auth_error_status(&msg),
                Json(json!({ "ok": false, "error": msg })),
            )
                .into_response()
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct InternalPasskeyUserReq {
    pub username: String,
}

/// 内部集群 RPC：查询指定账号已绑定的 Passkey 列表（供只读观测端用户自管理）。
pub async fn internal_desk_passkey_list(
    headers: HeaderMap,
    State(engine): State<ArbitrageEngine>,
    Json(req): Json<InternalPasskeyUserReq>,
) -> impl IntoResponse {
    if let Err(resp) =
        verify_internal_passkey_rpc(&headers, &engine, "/api/v1/cluster/internal/passkey/list")
    {
        return resp;
    }
    let passkeys = engine.rbac.list_user_passkeys(&req.username);
    (StatusCode::OK, Json(json!({ "ok": true, "passkeys": passkeys }))).into_response()
}

#[derive(Debug, Deserialize)]
pub struct InternalPasskeyRegisterOptionsReq {
    pub username: String,
    pub display_name: String,
    pub rp_id: String,
    #[serde(default)]
    pub client_scope: String,
}

/// 内部集群 RPC：为只读观测端已登录账号签发 Passkey 绑定挑战。
pub async fn internal_desk_passkey_register_options(
    headers: HeaderMap,
    State(engine): State<ArbitrageEngine>,
    Json(req): Json<InternalPasskeyRegisterOptionsReq>,
) -> impl IntoResponse {
    if let Err(resp) = verify_internal_passkey_rpc(
        &headers,
        &engine,
        "/api/v1/cluster/internal/passkey/register/options",
    ) {
        return resp;
    }
    match engine
        .rbac
        .begin_passkey_registration(&req.username, &req.rp_id, &req.client_scope)
    {
        Ok((challenge_id, challenge, rp_id, exclude_ids)) => {
            let user_id_b64 = crate::security::passkey::encode_b64url(req.username.as_bytes());
            let exclude_credentials: Vec<_> = exclude_ids
                .into_iter()
                .map(|id| json!({ "type": "public-key", "id": id }))
                .collect();
            (
                StatusCode::OK,
                Json(json!({
                    "ok": true,
                    "challenge_id": challenge_id,
                    "publicKey": {
                        "challenge": challenge,
                        "rp": { "name": "ArbitrageOS Desk", "id": rp_id },
                        "user": {
                            "id": user_id_b64,
                            "name": req.username,
                            "displayName": req.display_name
                        },
                        "pubKeyCredParams": [
                            { "type": "public-key", "alg": -7 }
                        ],
                        "timeout": 120000,
                        "attestation": "none",
                        "authenticatorSelection": {
                            "residentKey": "preferred",
                            "requireResidentKey": false,
                            "userVerification": "required"
                        },
                        "excludeCredentials": exclude_credentials
                    }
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
pub struct InternalPasskeyRegisterVerifyReq {
    pub username: String,
    pub challenge_id: String,
    #[serde(default)]
    pub label: String,
    pub credential_id: String,
    pub public_key_spki: String,
    pub client_data_json: String,
    pub authenticator_data: String,
    #[serde(default)]
    pub client_scope: String,
}

/// 内部集群 RPC：完成只读观测端用户的 Passkey 绑定验签并持久化。
pub async fn internal_desk_passkey_register_verify(
    headers: HeaderMap,
    State(engine): State<ArbitrageEngine>,
    Json(req): Json<InternalPasskeyRegisterVerifyReq>,
) -> impl IntoResponse {
    if let Err(resp) = verify_internal_passkey_rpc(
        &headers,
        &engine,
        "/api/v1/cluster/internal/passkey/register/verify",
    ) {
        return resp;
    }
    match engine.rbac.complete_passkey_registration(
        &req.username,
        &req.challenge_id,
        &req.label,
        &req.credential_id,
        &req.public_key_spki,
        &req.client_data_json,
        &req.authenticator_data,
        &req.client_scope,
    ) {
        Ok(cred) => {
            engine.audit_store.record(
                req.username,
                "security",
                "desk_register_passkey",
                format!("Registered Desk Passkey '{}' (rp_id={})", cred.label, cred.rp_id),
                engine.config_mgr.version(),
            );
            (StatusCode::OK, Json(json!({ "ok": true, "passkey": cred }))).into_response()
        }
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": err.to_string() })),
        )
            .into_response(),
    }
}

#[derive(Debug, Deserialize)]
pub struct InternalPasskeyDeleteReq {
    pub username: String,
    pub credential_id: String,
}

/// 内部集群 RPC：解绑指定账号下的 Passkey 凭据（供只读观测端用户自管理）。
pub async fn internal_desk_passkey_delete(
    headers: HeaderMap,
    State(engine): State<ArbitrageEngine>,
    Json(req): Json<InternalPasskeyDeleteReq>,
) -> impl IntoResponse {
    if let Err(resp) = verify_internal_passkey_rpc(
        &headers,
        &engine,
        "/api/v1/cluster/internal/passkey/delete",
    ) {
        return resp;
    }
    match engine.rbac.delete_user_passkey(&req.username, &req.credential_id) {
        Ok(()) => {
            engine.audit_store.record(
                req.username,
                "security",
                "desk_delete_passkey",
                "Removed a Passkey credential via Desk Portal".to_string(),
                engine.config_mgr.version(),
            );
            (StatusCode::OK, Json(json!({ "ok": true }))).into_response()
        }
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": err.to_string() })),
        )
            .into_response(),
    }
}
