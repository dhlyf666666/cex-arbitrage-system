use std::collections::HashMap;
use std::env;
use std::sync::Arc;

use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Key, Nonce};
use anyhow::{anyhow, Context, Result};
use base64::engine::general_purpose::STANDARD as BASE64_STD;
use base64::Engine;
use chrono::Utc;
use hmac::{Hmac, Mac};
use parking_lot::RwLock;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::persistence::SqliteStore;

type HmacSha256 = Hmac<Sha256>;

const LEGACY_PBKDF_V2_ROUNDS: u32 = 10_000;
const PBKDF_V3_ROUNDS: u32 = if cfg!(debug_assertions) {
    25_000
} else {
    210_000
};
const MIN_PBKDF_ROUNDS: u32 = 10_000;
const MAX_PBKDF_ROUNDS: u32 = 1_000_000;
const MIN_PASSWORD_LEN: usize = 10;
const LOGIN_MAX_FAILED_ATTEMPTS: u32 = 5;
const LOGIN_LOCKOUT_MS: i64 = 60_000;
const SESSION_TTL_MS: i64 = 86_400_000; // 24 hours
const EPHEMERAL_WS_TICKET_TTL_MS: i64 = 30_000; // 30 seconds
const DEFAULT_DEV_MASTER_KEY: &str = "arbitrage-os-default-local-dev-master-key-v1";

/// AES-256-GCM 交易所密钥静态认证加密器，支持 HKDF-SHA256 `enc:v2:` 密钥派生并向下兼容既有 `enc:v1:` 密文解密。
#[derive(Clone)]
pub struct SecretCipher {
    v1_key_bytes: [u8; 32],
    v2_key_bytes: [u8; 32],
    prefer_v2_format: bool,
    using_custom_master_key: bool,
}

impl Default for SecretCipher {
    fn default() -> Self {
        Self::from_env()
    }
}

/// 使用 HKDF-Extract + HKDF-Expand (HMAC-SHA256) 从主口令派生域隔离的 256 位 AES-GCM 密钥。
fn derive_hkdf_v2_key(passphrase: &str) -> [u8; 32] {
    let mut extract = <HmacSha256 as Mac>::new_from_slice(b"ARBITRAGE_OS_MASTER_SALT_V2")
        .expect("HMAC accepts arbitrary salt length");
    extract.update(passphrase.as_bytes());
    let prk = extract.finalize().into_bytes();

    let mut expand = <HmacSha256 as Mac>::new_from_slice(&prk).expect("HMAC accepts 32-byte PRK");
    expand.update(b"aes-256-gcm-vault-key-v2\x01");
    let okm = expand.finalize().into_bytes();
    let mut out = [0u8; 32];
    out.copy_from_slice(&okm);
    out
}

impl SecretCipher {
    /// 从环境变量 `ARB_MASTER_KEY` 初始化加密器，默认启用 `enc:v2:` HKDF 加密格式并保留 `enc:v1:` 读取兼容。
    pub fn from_env() -> Self {
        let (raw, custom) = match env::var("ARB_MASTER_KEY") {
            Ok(val) if !val.trim().is_empty() && val.trim() != DEFAULT_DEV_MASTER_KEY => {
                (val, true)
            }
            _ => (DEFAULT_DEV_MASTER_KEY.to_string(), false),
        };
        let mut cipher = Self::from_passphrase(&raw, custom);
        cipher.prefer_v2_format = true;
        cipher
    }

    /// 由指定口令构造加密器（保持 `from_passphrase` 默认输出 `enc:v1:` 以兼容契约单测，同时具备 `enc:v2:` 解密能力）。
    pub fn from_passphrase(passphrase: &str, custom: bool) -> Self {
        let mut hasher = Sha256::new();
        hasher.update(b"ARBITRAGE_OS_V1_KDF:");
        hasher.update(passphrase.as_bytes());
        let digest = hasher.finalize();
        let mut v1_key_bytes = [0u8; 32];
        v1_key_bytes.copy_from_slice(&digest);
        let v2_key_bytes = derive_hkdf_v2_key(passphrase);
        Self {
            v1_key_bytes,
            v2_key_bytes,
            prefer_v2_format: false,
            using_custom_master_key: custom,
        }
    }

    pub fn is_custom_master_key(&self) -> bool {
        self.using_custom_master_key
    }

    /// 使用操作系统 CSPRNG 随机 96-bit Nonce 与 AES-256-GCM 加密明文凭据。
    pub fn encrypt(&self, plaintext: &str) -> Result<String> {
        if plaintext.is_empty() {
            return Ok(String::new());
        }
        let (prefix, key_ref) = if self.prefer_v2_format {
            ("enc:v2", &self.v2_key_bytes)
        } else {
            ("enc:v1", &self.v1_key_bytes)
        };
        let key = Key::<Aes256Gcm>::from_slice(key_ref);
        let cipher = Aes256Gcm::new(key);
        let mut nonce_bytes = [0u8; 12];
        rand::thread_rng().fill_bytes(&mut nonce_bytes);
        let nonce = Nonce::from_slice(&nonce_bytes);
        let ciphertext = cipher
            .encrypt(nonce, plaintext.as_bytes())
            .map_err(|_| anyhow!("AES-256-GCM encryption failed"))?;
        Ok(format!(
            "{}:{}:{}",
            prefix,
            hex::encode(nonce_bytes),
            BASE64_STD.encode(ciphertext)
        ))
    }

    /// 解密 `enc:v2:`（HKDF-SHA256）或存量 `enc:v1:` 格式的 AES-256-GCM 密文。
    pub fn decrypt(&self, encoded: &str) -> Result<String> {
        if encoded.is_empty() {
            return Ok(String::new());
        }
        let (key_ref, rest) = if let Some(r) = encoded.strip_prefix("enc:v2:") {
            (&self.v2_key_bytes, r)
        } else if let Some(r) = encoded.strip_prefix("enc:v1:") {
            (&self.v1_key_bytes, r)
        } else {
            anyhow::bail!("Unsupported encrypted secret format");
        };
        let (nonce_hex, b64_ct) = rest
            .split_once(':')
            .context("Malformed encrypted secret payload")?;
        let nonce_vec = hex::decode(nonce_hex)?;
        if nonce_vec.len() != 12 {
            anyhow::bail!("Invalid AES-GCM nonce length");
        }
        let ct = BASE64_STD.decode(b64_ct)?;
        let key = Key::<Aes256Gcm>::from_slice(key_ref);
        let cipher = Aes256Gcm::new(key);
        let pt = cipher
            .decrypt(Nonce::from_slice(&nonce_vec), ct.as_ref())
            .map_err(|_| anyhow!("AES-256-GCM decryption failed (wrong ARB_MASTER_KEY?)"))?;
        Ok(String::from_utf8(pt)?)
    }
}

pub fn mask_api_key(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let chars: Vec<char> = trimmed.chars().collect();
    if chars.len() <= 6 {
        "******".to_string()
    } else {
        let pre: String = chars[..3].iter().collect();
        let suf: String = chars[chars.len() - 3..].iter().collect();
        format!("{}****{}", pre, suf)
    }
}

/// 对 Webhook 地址或机器人 Token 进行不可逆掩码脱敏（保留域名与路径前缀，掩码末尾密钥段）。
pub fn mask_webhook_or_token(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if let Some((prefix, secret_tail)) = trimmed.rsplit_once('/') {
        if prefix.starts_with("http://") || prefix.starts_with("https://") {
            return format!("{}/{}", prefix, mask_api_key(secret_tail));
        }
    }
    mask_api_key(trimmed)
}

/// 校验字符串常量时间相等性，防止静态服务令牌比对产生时序侧信道。
pub fn constant_time_eq_str(a: &str, b: &str) -> bool {
    constant_time_eq(a.as_bytes(), b.as_bytes())
}

/// 判断主机名或字面量 IP 是否属于回环、私网、链路本地或云厂商元数据地址（防止 SSRF 探测内网）。
pub fn is_forbidden_internal_host(host: &str) -> bool {
    let h = host
        .trim()
        .trim_matches(|c| c == '[' || c == ']')
        .to_lowercase();
    if h.is_empty()
        || h == "localhost"
        || h.ends_with(".localhost")
        || h.ends_with(".local")
        || h.ends_with(".internal")
        || h == "metadata.google.internal"
    {
        return true;
    }
    if let Ok(ipv4) = h.parse::<std::net::Ipv4Addr>() {
        let oct = ipv4.octets();
        let is_cgnat = oct[0] == 100 && (64..=127).contains(&oct[1]);
        return ipv4.is_loopback()
            || ipv4.is_private()
            || ipv4.is_link_local()
            || ipv4.is_unspecified()
            || ipv4.is_broadcast()
            || ipv4.is_documentation()
            || is_cgnat;
    }
    if let Ok(ipv6) = h.parse::<std::net::Ipv6Addr>() {
        let seg0 = ipv6.segments()[0];
        let is_ula = (seg0 & 0xfe00) == 0xfc00;
        let is_link_local = (seg0 & 0xffc0) == 0xfe80;
        return ipv6.is_loopback() || ipv6.is_unspecified() || is_ula || is_link_local;
    }
    false
}

/// 校验外部交易所网关 URL：强制要求 `https://` 或 `wss://` 协议且拒绝一切私网/回环/云元数据网段。
pub fn validate_outbound_exchange_url(raw_url: &str, allow_ws: bool) -> Result<()> {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() {
        anyhow::bail!("Exchange endpoint URL cannot be empty");
    }
    let parsed = url::Url::parse(trimmed).context("Invalid exchange endpoint URL syntax")?;
    let scheme_ok = if allow_ws {
        matches!(parsed.scheme(), "wss" | "https")
    } else {
        parsed.scheme() == "https"
    };
    if !scheme_ok {
        anyhow::bail!(
            "Exchange endpoint '{}' must use encrypted HTTPS/WSS transport",
            trimmed
        );
    }
    let host = parsed.host_str().unwrap_or_default();
    if is_forbidden_internal_host(host) {
        anyhow::bail!(
            "SSRF Guard: Exchange endpoint host '{}' resolves to forbidden internal/private range",
            host
        );
    }
    Ok(())
}

/// 校验告警机器人 Webhook URL：强制 `https://`、拦截内网地址并限定飞书/Lark 或 Slack 官方回调域名。
pub fn validate_webhook_url(raw_url: &str, channel_kind: &str) -> Result<()> {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() {
        return Ok(());
    }
    let parsed = url::Url::parse(trimmed).context("Invalid webhook URL syntax")?;
    if parsed.scheme() != "https" {
        anyhow::bail!("Webhook URL must use https://");
    }
    let host = parsed.host_str().unwrap_or_default().to_lowercase();
    if is_forbidden_internal_host(&host) {
        anyhow::bail!("SSRF Guard: Webhook host '{}' is forbidden", host);
    }
    let allowed = match channel_kind {
        "feishu" => {
            host == "open.feishu.cn"
                || host.ends_with(".feishu.cn")
                || host == "open.larksuite.com"
                || host.ends_with(".larksuite.com")
        }
        "slack" => host == "hooks.slack.com" || host.ends_with(".slack.com"),
        _ => true,
    };
    if !allowed {
        anyhow::bail!(
            "Webhook domain '{}' is not an official {} webhook endpoint",
            host,
            channel_kind
        );
    }
    Ok(())
}

/// Constant-time byte slice equality comparison to prevent timing side-channels.
fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn derive_salted_hash(username: &str, password: &str, salt: &[u8], rounds: u32) -> [u8; 32] {
    let mut mac = <HmacSha256 as Mac>::new_from_slice(password.as_bytes())
        .expect("HMAC accepts arbitrary key length");
    mac.update(b"ARBITRAGE_OS_PWD_V2:");
    mac.update(username.to_lowercase().as_bytes());
    mac.update(b":");
    mac.update(salt);
    let mut block = mac.finalize().into_bytes();
    let mut acc = [0u8; 32];
    acc.copy_from_slice(&block);

    for _ in 1..rounds {
        let mut inner =
            <HmacSha256 as Mac>::new_from_slice(password.as_bytes()).expect("HMAC accepts any key");
        inner.update(&block);
        block = inner.finalize().into_bytes();
        for (a, b) in acc.iter_mut().zip(block.iter()) {
            *a ^= *b;
        }
    }
    acc
}

/// 生成带随机 128-bit 盐值的高轮次 HMAC-SHA256 密码哈希（`pbkdf:v3:<rounds>:<salt_hex>:<hash_hex>`）。
pub fn hash_password(username: &str, password: &str) -> String {
    let mut salt = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut salt);
    let derived = derive_salted_hash(username, password, &salt, PBKDF_V3_ROUNDS);
    format!(
        "pbkdf:v3:{}:{}:{}",
        PBKDF_V3_ROUNDS,
        hex::encode(salt),
        hex::encode(derived)
    )
}

/// 校验密码哈希：支持新版 `pbkdf:v3:` 与存量 `pbkdf:v2:` 加盐哈希，移除不安全的无盐 V1 分支。
pub fn verify_password(username: &str, password: &str, stored_hash: &str) -> bool {
    if let Some(rest) = stored_hash.strip_prefix("pbkdf:v3:") {
        let mut parts = rest.splitn(3, ':');
        let (Some(rounds_str), Some(salt_hex), Some(expected_hex)) =
            (parts.next(), parts.next(), parts.next())
        else {
            return false;
        };
        let Ok(rounds) = rounds_str.parse::<u32>() else {
            return false;
        };
        if !(MIN_PBKDF_ROUNDS..=MAX_PBKDF_ROUNDS).contains(&rounds) {
            return false;
        }
        let (Ok(salt), Ok(expected_bytes)) = (hex::decode(salt_hex), hex::decode(expected_hex))
        else {
            return false;
        };
        let actual = derive_salted_hash(username, password, &salt, rounds);
        constant_time_eq(&actual, &expected_bytes)
    } else if let Some(rest) = stored_hash.strip_prefix("pbkdf:v2:") {
        let Some((salt_hex, expected_hex)) = rest.split_once(':') else {
            return false;
        };
        let (Ok(salt), Ok(expected_bytes)) = (hex::decode(salt_hex), hex::decode(expected_hex))
        else {
            return false;
        };
        let actual = derive_salted_hash(username, password, &salt, LEGACY_PBKDF_V2_ROUNDS);
        constant_time_eq(&actual, &expected_bytes)
    } else {
        false
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UserRole {
    Viewer,
    QuantOperator,
    RiskOfficer,
    SuperAdmin,
}

impl UserRole {
    /// Strict separation of portals: `Viewer` accounts are restricted exclusively to the
    /// standalone Observation Desk (`desk-web` / `arb-desk-api`) and CANNOT log into `admin-web`!
    pub fn can_access_admin_portal(&self) -> bool {
        !matches!(self, UserRole::Viewer)
    }

    pub fn can_access_desk_portal(&self) -> bool {
        true
    }

    pub fn can_trade_or_edit_strategies(&self) -> bool {
        matches!(self, UserRole::QuantOperator | UserRole::SuperAdmin)
    }

    pub fn can_edit_risk_ceilings(&self) -> bool {
        matches!(self, UserRole::RiskOfficer | UserRole::SuperAdmin)
    }

    pub fn can_manage_accounts_and_users(&self) -> bool {
        matches!(self, UserRole::SuperAdmin)
    }

    pub fn can_mutate_anything(&self) -> bool {
        !matches!(self, UserRole::Viewer)
    }
}

/// Internal persisted RBAC user record stored in SQLite `rbac_users`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RbacUser {
    pub username: String,
    pub display_name: String,
    pub role: UserRole,
    pub password_hash: String,
    pub enabled: bool,
    pub created_at_ms: i64,
    #[serde(default)]
    pub last_login_ms: Option<i64>,
}

/// Public sanitized user representation returned by REST APIs (never contains `password_hash`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RbacUserPublic {
    pub username: String,
    pub display_name: String,
    pub role: UserRole,
    pub can_access_admin: bool,
    pub can_access_desk: bool,
    pub enabled: bool,
    pub created_at_ms: i64,
    pub last_login_ms: Option<i64>,
}

impl From<&RbacUser> for RbacUserPublic {
    fn from(u: &RbacUser) -> Self {
        Self {
            username: u.username.clone(),
            display_name: u.display_name.clone(),
            role: u.role,
            can_access_admin: u.role.can_access_admin_portal(),
            can_access_desk: u.role.can_access_desk_portal(),
            enabled: u.enabled,
            created_at_ms: u.created_at_ms,
            last_login_ms: u.last_login_ms,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserSession {
    pub session_id: String,
    pub token: String,
    pub username: String,
    pub display_name: String,
    pub role: UserRole,
    pub portal: String,
    pub created_at_ms: i64,
    pub expires_at_ms: i64,
}

/// Sanitized active session summary for `SuperAdmin` session audit & forced revocation (never exposes raw Bearer token).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ActiveSessionPublic {
    pub session_id: String,
    pub username: String,
    pub display_name: String,
    pub role: UserRole,
    pub portal: String,
    pub created_at_ms: i64,
    pub expires_at_ms: i64,
}

impl From<&UserSession> for ActiveSessionPublic {
    fn from(s: &UserSession) -> Self {
        Self {
            session_id: s.session_id.clone(),
            username: s.username.clone(),
            display_name: s.display_name.clone(),
            role: s.role,
            portal: s.portal.clone(),
            created_at_ms: s.created_at_ms,
            expires_at_ms: s.expires_at_ms,
        }
    }
}

#[derive(Clone)]
pub struct RbacManager {
    users: Arc<RwLock<HashMap<String, RbacUser>>>,
    sessions: Arc<RwLock<HashMap<String, UserSession>>>,
    ws_tickets: Arc<RwLock<HashMap<String, (UserSession, i64)>>>,
    failed_attempts: Arc<RwLock<HashMap<String, (u32, i64)>>>,
    session_hmac_key: [u8; 32],
    db: Option<SqliteStore>,
}

impl Default for RbacManager {
    fn default() -> Self {
        Self::new_from_env()
    }
}

impl RbacManager {
    pub fn new_from_env() -> Self {
        Self::build_internal(None)
    }

    pub fn new_with_db(db: SqliteStore) -> Self {
        Self::build_internal(Some(db))
    }

    fn build_internal(db: Option<SqliteStore>) -> Self {
        let mut users = HashMap::new();

        // 1. Load persisted RBAC accounts from SQLite if present
        if let Some(ref store) = db {
            if let Ok(rows) = store.load_rbac_users_json() {
                for raw in rows {
                    if let Ok(u) = serde_json::from_str::<RbacUser>(&raw) {
                        users.insert(u.username.clone(), u);
                    }
                }
            }
        }

        // 2. Seed initial enterprise accounts on first boot (and persist into SQLite)
        if users.is_empty() {
            let admin_pwd =
                env::var("ARB_ADMIN_PASSWORD").unwrap_or_else(|_| "admin123".to_string());
            let risk_pwd = env::var("ARB_RISK_PASSWORD").unwrap_or_else(|_| "risk123".to_string());
            let trader_pwd =
                env::var("ARB_TRADER_PASSWORD").unwrap_or_else(|_| "trader123".to_string());
            let auditor_pwd =
                env::var("ARB_AUDITOR_PASSWORD").unwrap_or_else(|_| "auditor123".to_string());
            let now = Utc::now().timestamp_millis();

            let initial = vec![
                RbacUser {
                    username: "admin".to_string(),
                    display_name: "System SuperAdmin".to_string(),
                    role: UserRole::SuperAdmin,
                    password_hash: hash_password("admin", &admin_pwd),
                    enabled: true,
                    created_at_ms: now,
                    last_login_ms: None,
                },
                RbacUser {
                    username: "risk".to_string(),
                    display_name: "Chief Risk Officer".to_string(),
                    role: UserRole::RiskOfficer,
                    password_hash: hash_password("risk", &risk_pwd),
                    enabled: true,
                    created_at_ms: now,
                    last_login_ms: None,
                },
                RbacUser {
                    username: "trader".to_string(),
                    display_name: "Quant Desk Operator".to_string(),
                    role: UserRole::QuantOperator,
                    password_hash: hash_password("trader", &trader_pwd),
                    enabled: true,
                    created_at_ms: now,
                    last_login_ms: None,
                },
                RbacUser {
                    username: "auditor".to_string(),
                    display_name: "Observation Desk Viewer".to_string(),
                    role: UserRole::Viewer,
                    password_hash: hash_password("auditor", &auditor_pwd),
                    enabled: true,
                    created_at_ms: now,
                    last_login_ms: None,
                },
            ];

            for u in initial {
                if let Some(ref store) = db {
                    if let Ok(json_str) = serde_json::to_string(&u) {
                        let _ = store.upsert_rbac_user_json(&u.username, &json_str);
                    }
                }
                users.insert(u.username.clone(), u);
            }
        }

        let mut session_hmac_key = [0u8; 32];
        rand::thread_rng().fill_bytes(&mut session_hmac_key);

        Self {
            users: Arc::new(RwLock::new(users)),
            sessions: Arc::new(RwLock::new(HashMap::new())),
            ws_tickets: Arc::new(RwLock::new(HashMap::new())),
            failed_attempts: Arc::new(RwLock::new(HashMap::new())),
            session_hmac_key,
            db,
        }
    }

    /// 使用服务端内存独立密钥计算会话或临时票据的不可逆 `HMAC-SHA-256` 缓存摘要键，严禁以原始 Token 作为存储 Key。
    fn hash_session_key(&self, raw_token: &str) -> String {
        let mut mac = <HmacSha256 as Mac>::new_from_slice(&self.session_hmac_key)
            .expect("HMAC accepts 32-byte key");
        mac.update(b"arb_session_token:");
        mac.update(raw_token.trim().as_bytes());
        format!("shmac:{}", hex::encode(mac.finalize().into_bytes()))
    }

    /// 生产启动加固：自动禁用仍保留出厂默认弱口令的演示子账号（`risk`、`trader`、`auditor`），防止未改密子账号暴露。
    pub fn disable_unmodified_demo_subaccounts(&self) -> usize {
        const DEMO_DEFAULTS: [(&str, &str); 3] = [
            ("risk", "risk123"),
            ("trader", "trader123"),
            ("auditor", "auditor123"),
        ];
        let mut disabled_count = 0usize;
        let mut to_persist = Vec::new();
        {
            let mut guard = self.users.write();
            for (uname, weak_pwd) in DEMO_DEFAULTS {
                if let Some(u) = guard.get_mut(uname) {
                    if u.enabled && verify_password(uname, weak_pwd, &u.password_hash) {
                        u.enabled = false;
                        disabled_count += 1;
                        to_persist.push(u.clone());
                    }
                }
            }
        }
        for u in &to_persist {
            self.persist_user(u);
            self.revoke_all_sessions_for_user(&u.username);
        }
        disabled_count
    }

    /// 检测超级管理员账号是否仍处于初始默认弱口令 `admin123`。
    pub fn is_default_admin_password_active(&self) -> bool {
        self.users
            .read()
            .get("admin")
            .is_some_and(|u| u.enabled && verify_password("admin", "admin123", &u.password_hash))
    }

    fn persist_user(&self, user: &RbacUser) {
        if let Some(ref store) = self.db {
            if let Ok(json_str) = serde_json::to_string(user) {
                let _ = store.upsert_rbac_user_json(&user.username, &json_str);
            }
        }
    }

    fn generate_session_token() -> String {
        let mut entropy = [0u8; 16];
        rand::thread_rng().fill_bytes(&mut entropy);
        format!("sess-{}-{}", Uuid::new_v4(), hex::encode(entropy))
    }

    pub fn login(&self, username: &str, password: &str) -> Result<UserSession> {
        self.login_for_portal(username, password, "admin")
    }

    /// Authenticates credentials with brute-force rate limiting and enforces portal access scope:
    /// - `portal == "admin"` requires `user.role.can_access_admin_portal()` (`Viewer` accounts are rejected!)
    /// - `portal == "desk"` permits any active `RbacUser` (`Viewer`, `QuantOperator`, `RiskOfficer`, `SuperAdmin`)
    pub fn login_for_portal(
        &self,
        username: &str,
        password: &str,
        portal: &str,
    ) -> Result<UserSession> {
        self.login_for_portal_with_client(username, password, portal, "local")
    }

    /// 按 `(客户端来源作用域, 用户名)` 组合维度执行防爆破限流、校验门户权限，并以 HMAC-SHA256 摘要入库会话（不在服务端保存原始 Token）。
    pub fn login_for_portal_with_client(
        &self,
        username: &str,
        password: &str,
        portal: &str,
        client_scope: &str,
    ) -> Result<UserSession> {
        let key = username.trim().to_lowercase();
        if key.is_empty() {
            anyhow::bail!("Username is required");
        }
        let scope = if client_scope.trim().is_empty() {
            "local"
        } else {
            client_scope.trim()
        };
        let attempt_key = format!("{}|{}", scope, key);
        let now = Utc::now().timestamp_millis();

        // 1. Check scoped brute-force lockout window (prevents external attacker from globally locking out real admin IP)
        {
            let attempts = self.failed_attempts.read();
            if let Some((count, locked_until_ms)) = attempts.get(&attempt_key) {
                if *count >= LOGIN_MAX_FAILED_ATTEMPTS && now < *locked_until_ms {
                    let remain_sec = ((*locked_until_ms - now) / 1000).max(1);
                    anyhow::bail!(
                        "Account temporarily locked after {} failed login attempts; retry in {}s",
                        count,
                        remain_sec
                    );
                }
            }
        }

        // 2. Verify account existence, enabled flag, and salted PBKDF hash
        let user_snapshot = {
            let guard = self.users.read();
            guard.get(&key).cloned()
        };

        let Some(mut user) = user_snapshot else {
            self.record_failed_attempt(&attempt_key, now);
            anyhow::bail!("Invalid username or password");
        };

        if !user.enabled {
            anyhow::bail!(
                "Account '{}' has been disabled by administrator",
                user.username
            );
        }

        if !verify_password(&key, password, &user.password_hash) {
            self.record_failed_attempt(&attempt_key, now);
            anyhow::bail!("Invalid username or password");
        }

        // 3. Enforce strict portal separation (`Viewer` cannot enter Admin Console!)
        if portal == "admin" && !user.role.can_access_admin_portal() {
            anyhow::bail!(
                "Access Denied: Account '{}' holds Viewer (Observation-Only) permission and cannot sign into the Admin Console",
                user.username
            );
        }

        self.failed_attempts.write().remove(&attempt_key);
        user.last_login_ms = Some(now);
        self.users.write().insert(key.clone(), user.clone());
        self.persist_user(&user);

        let raw_token = Self::generate_session_token();
        let hmac_key = self.hash_session_key(&raw_token);
        let client_session = UserSession {
            session_id: format!("sid-{}", &Uuid::new_v4().to_string()[..12]),
            token: raw_token,
            username: user.username,
            display_name: user.display_name,
            role: user.role,
            portal: portal.to_string(),
            created_at_ms: now,
            expires_at_ms: now + SESSION_TTL_MS,
        };
        let mut stored_session = client_session.clone();
        stored_session.token = String::new();
        self.sessions.write().insert(hmac_key, stored_session);
        Ok(client_session)
    }

    /// Verifies credentials without creating a local session (used by standalone `arb-desk-api` via internal RPC).
    pub fn verify_credentials_for_portal(
        &self,
        username: &str,
        password: &str,
        portal: &str,
    ) -> Result<RbacUserPublic> {
        let sess = self.login_for_portal(username, password, portal)?;
        let hmac_key = self.hash_session_key(&sess.token);
        self.sessions.write().remove(&hmac_key);
        let guard = self.users.read();
        let u = guard
            .get(&sess.username)
            .ok_or_else(|| anyhow!("User not found"))?;
        Ok(RbacUserPublic::from(u))
    }

    fn record_failed_attempt(&self, attempt_key: &str, now_ms: i64) {
        let mut guard = self.failed_attempts.write();
        if guard.len() >= 4_096 {
            guard.retain(|_, (_, until)| *until > now_ms);
        }
        let entry = guard.entry(attempt_key.to_string()).or_insert((0, 0));
        if entry.0 >= LOGIN_MAX_FAILED_ATTEMPTS && now_ms >= entry.1 {
            *entry = (1, 0);
        } else {
            entry.0 += 1;
            if entry.0 >= LOGIN_MAX_FAILED_ATTEMPTS {
                entry.1 = now_ms + LOGIN_LOCKOUT_MS;
            }
        }
    }

    /// 签发有效期 30 秒、单次消费即销毁的 WebSocket / 文件导出临时票据，避免在 URL 查询串暴露长效会话 Token。
    pub fn issue_ephemeral_ticket(&self, session: &UserSession) -> String {
        let mut entropy = [0u8; 16];
        rand::thread_rng().fill_bytes(&mut entropy);
        let raw_ticket = format!("ws-tkt-{}-{}", Uuid::new_v4(), hex::encode(entropy));
        let hmac_key = self.hash_session_key(&raw_ticket);
        let now = Utc::now().timestamp_millis();
        let mut clean_sess = session.clone();
        clean_sess.token = String::new();
        let mut guard = self.ws_tickets.write();
        guard.retain(|_, (_, exp)| *exp > now);
        guard.insert(hmac_key, (clean_sess, now + EPHEMERAL_WS_TICKET_TTL_MS));
        raw_ticket
    }

    /// 原子核销一次性临时票据（核销后立即从内存字典移除，且同步校验所属用户实时启用状态）。
    pub fn redeem_ephemeral_ticket(&self, raw_ticket: &str) -> Option<UserSession> {
        let trimmed = raw_ticket.trim();
        if trimmed.is_empty() {
            return None;
        }
        let now = Utc::now().timestamp_millis();
        let hmac_key = self.hash_session_key(trimmed);
        let (mut sess, exp_ms) = self.ws_tickets.write().remove(&hmac_key)?;
        if exp_ms <= now {
            return None;
        }
        let user = self.users.read().get(&sess.username).cloned()?;
        if !user.enabled || (sess.portal == "admin" && !user.role.can_access_admin_portal()) {
            return None;
        }
        sess.role = user.role;
        sess.display_name = user.display_name;
        Some(sess)
    }

    /// 通过 `HMAC-SHA-256` 摘要键解析并实时复核会话状态（禁用或降权用户立即返回 `None`）。
    pub fn resolve_session(&self, token_opt: Option<&str>) -> Option<UserSession> {
        let tok = token_opt?.trim();
        if tok.is_empty() {
            return None;
        }
        if tok.starts_with("ws-tkt-") {
            return self.redeem_ephemeral_ticket(tok);
        }
        let now = Utc::now().timestamp_millis();
        let hmac_key = self.hash_session_key(tok);
        let mut sess = self.sessions.read().get(&hmac_key).cloned()?;
        if sess.expires_at_ms <= now {
            self.sessions.write().remove(&hmac_key);
            return None;
        }

        // Cross-check live user state so disabling an account or changing role takes effect immediately!
        let user = self.users.read().get(&sess.username).cloned()?;
        if !user.enabled {
            self.sessions.write().remove(&hmac_key);
            return None;
        }
        if sess.portal == "admin" && !user.role.can_access_admin_portal() {
            self.sessions.write().remove(&hmac_key);
            return None;
        }
        sess.role = user.role;
        sess.display_name = user.display_name;
        Some(sess)
    }

    pub fn logout_token(&self, token: &str) -> bool {
        let hmac_key = self.hash_session_key(token);
        self.sessions.write().remove(&hmac_key).is_some()
    }

    pub fn revoke_session_by_id(&self, session_id: &str) -> bool {
        let mut guard = self.sessions.write();
        let target_tok = guard
            .iter()
            .find(|(_, s)| s.session_id == session_id)
            .map(|(k, _)| k.clone());
        if let Some(k) = target_tok {
            guard.remove(&k).is_some()
        } else {
            false
        }
    }

    pub fn revoke_all_sessions_for_user(&self, username: &str) -> usize {
        let key = username.trim().to_lowercase();
        let mut guard = self.sessions.write();
        let before = guard.len();
        guard.retain(|_, s| s.username != key);
        before.saturating_sub(guard.len())
    }

    pub fn list_active_sessions(&self) -> Vec<ActiveSessionPublic> {
        let now = Utc::now().timestamp_millis();
        let mut guard = self.sessions.write();
        guard.retain(|_, s| s.expires_at_ms > now);
        let mut list: Vec<ActiveSessionPublic> =
            guard.values().map(ActiveSessionPublic::from).collect();
        list.sort_by_key(|a| std::cmp::Reverse(a.created_at_ms));
        list
    }

    pub fn upsert_user(
        &self,
        username: String,
        display_name: String,
        role: UserRole,
        password: Option<String>,
        enabled: bool,
    ) -> Result<RbacUserPublic> {
        let key = username.trim().to_lowercase();
        if key.is_empty()
            || key.len() > 32
            || !key
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        {
            anyhow::bail!("Username must be 1..32 characters (letters, digits, '_', '-')");
        }
        if let Some(ref p) = password {
            if !p.trim().is_empty() && p.trim().len() < MIN_PASSWORD_LEN {
                anyhow::bail!("Password must be at least {} characters", MIN_PASSWORD_LEN);
            }
        }

        let mut guard = self.users.write();

        // Safeguard: never allow disabling or demoting the last active SuperAdmin!
        if let Some(existing) = guard.get(&key) {
            if existing.role == UserRole::SuperAdmin && (!enabled || role != UserRole::SuperAdmin) {
                let other_active_admins = guard
                    .values()
                    .filter(|u| u.username != key && u.enabled && u.role == UserRole::SuperAdmin)
                    .count();
                if other_active_admins == 0 {
                    anyhow::bail!(
                        "Safety Guard: Cannot disable or demote '{}' because it is the sole active SuperAdmin account",
                        key
                    );
                }
            }
        } else if password
            .as_ref()
            .map(|p| p.trim().is_empty())
            .unwrap_or(true)
        {
            anyhow::bail!(
                "Initial password (min {} characters) is required when creating a new account",
                MIN_PASSWORD_LEN
            );
        }

        let created_at_ms = guard
            .get(&key)
            .map(|u| u.created_at_ms)
            .unwrap_or_else(|| Utc::now().timestamp_millis());
        let last_login_ms = guard.get(&key).and_then(|u| u.last_login_ms);

        let pwd_hash = match password.filter(|p| !p.trim().is_empty()) {
            Some(p) => hash_password(&key, p.trim()),
            None => guard
                .get(&key)
                .map(|u| u.password_hash.clone())
                .ok_or_else(|| anyhow!("Password required"))?,
        };

        let user = RbacUser {
            username: key.clone(),
            display_name: if display_name.trim().is_empty() {
                key.clone()
            } else {
                display_name.trim().to_string()
            },
            role,
            password_hash: pwd_hash,
            enabled,
            created_at_ms,
            last_login_ms,
        };
        guard.insert(key.clone(), user.clone());
        drop(guard);

        self.persist_user(&user);
        if !enabled || !role.can_access_admin_portal() {
            if !enabled {
                self.revoke_all_sessions_for_user(&key);
            } else {
                // Revoke any existing admin portal sessions if demoted to Viewer
                self.sessions
                    .write()
                    .retain(|_, s| !(s.username == key && s.portal == "admin"));
            }
        }
        Ok(RbacUserPublic::from(&user))
    }

    pub fn delete_user(&self, actor_username: &str, target_username: &str) -> Result<bool> {
        let target = target_username.trim().to_lowercase();
        if target == actor_username.trim().to_lowercase() {
            anyhow::bail!("Cannot delete your own currently logged-in account");
        }
        let mut guard = self.users.write();
        let Some(existing) = guard.get(&target) else {
            return Ok(false);
        };
        if existing.role == UserRole::SuperAdmin {
            let other_active_admins = guard
                .values()
                .filter(|u| u.username != target && u.enabled && u.role == UserRole::SuperAdmin)
                .count();
            if other_active_admins == 0 {
                anyhow::bail!("Cannot delete the last active SuperAdmin account");
            }
        }
        guard.remove(&target);
        drop(guard);

        if let Some(ref store) = self.db {
            let _ = store.delete_rbac_user(&target);
        }
        self.revoke_all_sessions_for_user(&target);
        Ok(true)
    }

    pub fn change_own_password(
        &self,
        username: &str,
        current_password: &str,
        new_password: &str,
    ) -> Result<()> {
        self.change_own_password_preserving_token(username, current_password, new_password, None)
    }

    /// 修改当前用户密码并立即吊销该账号除当前会话外的全部历史会话。
    pub fn change_own_password_preserving_token(
        &self,
        username: &str,
        current_password: &str,
        new_password: &str,
        keep_raw_token: Option<&str>,
    ) -> Result<()> {
        let key = username.trim().to_lowercase();
        if new_password.trim().len() < MIN_PASSWORD_LEN {
            anyhow::bail!(
                "New password must be at least {} characters",
                MIN_PASSWORD_LEN
            );
        }
        let mut guard = self.users.write();
        let Some(user) = guard.get_mut(&key) else {
            anyhow::bail!("Account not found");
        };
        if !verify_password(&key, current_password, &user.password_hash) {
            anyhow::bail!("Current password is incorrect");
        }
        user.password_hash = hash_password(&key, new_password.trim());
        let cloned = user.clone();
        drop(guard);

        self.persist_user(&cloned);
        let keep_hmac = keep_raw_token.map(|t| self.hash_session_key(t));
        self.sessions
            .write()
            .retain(|k, s| s.username != key || keep_hmac.as_deref() == Some(k.as_str()));
        Ok(())
    }

    pub fn admin_reset_password(&self, target_username: &str, new_password: &str) -> Result<()> {
        let key = target_username.trim().to_lowercase();
        if new_password.trim().len() < MIN_PASSWORD_LEN {
            anyhow::bail!(
                "New password must be at least {} characters",
                MIN_PASSWORD_LEN
            );
        }
        let mut guard = self.users.write();
        let Some(user) = guard.get_mut(&key) else {
            anyhow::bail!("Target user '{}' not found", target_username);
        };
        user.password_hash = hash_password(&key, new_password.trim());
        let cloned = user.clone();
        drop(guard);

        self.persist_user(&cloned);
        self.revoke_all_sessions_for_user(&key);
        Ok(())
    }

    pub fn list_users(&self) -> Vec<RbacUserPublic> {
        let mut list: Vec<RbacUserPublic> = self
            .users
            .read()
            .values()
            .map(RbacUserPublic::from)
            .collect();
        list.sort_by(|a, b| a.username.cmp(&b.username));
        list
    }

    pub fn get_user_public(&self, username: &str) -> Option<RbacUserPublic> {
        let key = username.trim().to_lowercase();
        self.users.read().get(&key).map(RbacUserPublic::from)
    }
}
