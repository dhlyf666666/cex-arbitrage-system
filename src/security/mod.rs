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
use rand::rngs::OsRng;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::persistence::SqliteStore;

pub mod passkey;
pub mod totp;

pub use passkey::{PasskeyCredential, PasskeyCredentialPublic};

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
const TOTP_CHALLENGE_TTL_MS: i64 = 300_000; // 5 minutes
const TOTP_CHALLENGES_CAP: usize = 2_048;
const TOTP_ISSUER_NAME: &str = "ArbitrageOS";
const DEFAULT_DEV_MASTER_KEY: &str = "arbitrage-os-default-local-dev-master-key-v1";

/// 使用操作系统密码学安全随机源（`OsRng`）填充敏感随机字节；底层熵源不可用时直接返回错误，严禁降级为弱伪随机数。
fn fill_csprng_bytes(buf: &mut [u8]) -> Result<()> {
    OsRng
        .try_fill_bytes(buf)
        .map_err(|e| anyhow!("OS CSPRNG entropy source unavailable: {}", e))
}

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
        fill_csprng_bytes(&mut nonce_bytes)?;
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

/// 生成带操作系统 CSPRNG 随机 128-bit 盐值的高轮次 HMAC-SHA256 密码哈希（`pbkdf:v3:<rounds>:<salt_hex>:<hash_hex>`）。
pub fn hash_password(username: &str, password: &str) -> String {
    let mut salt = [0u8; 16];
    fill_csprng_bytes(&mut salt).expect("OS CSPRNG must be available for password salting");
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

    /// 判断登录管理台时是否强制要求通过 Google Authenticator (TOTP) 认证：除只读观测员外，其余角色一律强制开启。
    pub fn requires_admin_totp(&self) -> bool {
        !matches!(self, UserRole::Viewer)
    }
}

/// 持久化于关系型数据库 `rbac_users` 表的内部账号记录（TOTP 种子经 AES-256-GCM 静态加密存储）。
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
    #[serde(default)]
    pub totp_secret_enc: String,
    #[serde(default)]
    pub totp_enabled: bool,
    #[serde(default)]
    pub totp_last_used_step: Option<i64>,
    #[serde(default)]
    pub passkeys: Vec<PasskeyCredential>,
}

/// 对外 REST 接口返回的脱敏账号视图（绝不包含密码哈希或 TOTP 密钥密文/明文）。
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
    #[serde(default)]
    pub totp_required: bool,
    #[serde(default)]
    pub totp_enabled: bool,
    #[serde(default)]
    pub passkey_count: usize,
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
            totp_required: u.role.requires_admin_totp(),
            totp_enabled: u.totp_enabled,
            passkey_count: u.passkeys.len(),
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
    #[serde(default)]
    pub totp_verified: bool,
}

/// 内存中暂存的待完成 Google Authenticator 二步验证挑战上下文（仅存最少定位字段，绝不保存原始令牌或密钥）。
#[derive(Debug, Clone)]
struct PendingTotpChallenge {
    username: String,
    client_scope: String,
    expires_at_ms: i64,
}

/// 管理台账号密码首步校验结果：已启用或需首次绑定 Google Authenticator 时绝不提前签发正式会话。
#[derive(Debug, Clone)]
pub enum AdminLoginOutcome {
    Authenticated(UserSession),
    TotpSetupRequired {
        challenge_token: String,
        username: String,
        display_name: String,
        role: UserRole,
        secret_base32: String,
        otpauth_uri: String,
    },
    TotpVerifyRequired {
        challenge_token: String,
        username: String,
        display_name: String,
        role: UserRole,
    },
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
    totp_challenges: Arc<RwLock<HashMap<String, PendingTotpChallenge>>>,
    passkey_challenges: Arc<RwLock<HashMap<String, passkey::PendingPasskeyChallenge>>>,
    failed_attempts: Arc<RwLock<HashMap<String, (u32, i64)>>>,
    session_hmac_key: [u8; 32],
    cipher: SecretCipher,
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
                    totp_secret_enc: String::new(),
                    totp_enabled: false,
                    totp_last_used_step: None,
                    passkeys: Vec::new(),
                },
                RbacUser {
                    username: "risk".to_string(),
                    display_name: "Chief Risk Officer".to_string(),
                    role: UserRole::RiskOfficer,
                    password_hash: hash_password("risk", &risk_pwd),
                    enabled: true,
                    created_at_ms: now,
                    last_login_ms: None,
                    totp_secret_enc: String::new(),
                    totp_enabled: false,
                    totp_last_used_step: None,
                    passkeys: Vec::new(),
                },
                RbacUser {
                    username: "trader".to_string(),
                    display_name: "Quant Desk Operator".to_string(),
                    role: UserRole::QuantOperator,
                    password_hash: hash_password("trader", &trader_pwd),
                    enabled: true,
                    created_at_ms: now,
                    last_login_ms: None,
                    totp_secret_enc: String::new(),
                    totp_enabled: false,
                    totp_last_used_step: None,
                    passkeys: Vec::new(),
                },
                RbacUser {
                    username: "auditor".to_string(),
                    display_name: "Observation Desk Viewer".to_string(),
                    role: UserRole::Viewer,
                    password_hash: hash_password("auditor", &auditor_pwd),
                    enabled: true,
                    created_at_ms: now,
                    last_login_ms: None,
                    totp_secret_enc: String::new(),
                    totp_enabled: false,
                    totp_last_used_step: None,
                    passkeys: Vec::new(),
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
        fill_csprng_bytes(&mut session_hmac_key)
            .expect("OS CSPRNG must be available for session HMAC key");

        Self {
            users: Arc::new(RwLock::new(users)),
            sessions: Arc::new(RwLock::new(HashMap::new())),
            ws_tickets: Arc::new(RwLock::new(HashMap::new())),
            totp_challenges: Arc::new(RwLock::new(HashMap::new())),
            passkey_challenges: Arc::new(RwLock::new(HashMap::new())),
            failed_attempts: Arc::new(RwLock::new(HashMap::new())),
            session_hmac_key,
            cipher: SecretCipher::from_env(),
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

    /// 计算 Google Authenticator 二步验证挑战令牌的域隔离不可逆 `HMAC-SHA-256` 存储键。
    fn hash_totp_challenge_key(&self, raw_challenge: &str) -> String {
        let mut mac = <HmacSha256 as Mac>::new_from_slice(&self.session_hmac_key)
            .expect("HMAC accepts 32-byte key");
        mac.update(b"arb_totp_challenge:");
        mac.update(raw_challenge.trim().as_bytes());
        format!("gahmac:{}", hex::encode(mac.finalize().into_bytes()))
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

    fn generate_session_token() -> Result<String> {
        let mut entropy = [0u8; 16];
        fill_csprng_bytes(&mut entropy)?;
        Ok(format!("sess-{}-{}", Uuid::new_v4(), hex::encode(entropy)))
    }

    fn normalize_client_scope(client_scope: &str) -> &str {
        let trimmed = client_scope.trim();
        if trimmed.is_empty() {
            "local"
        } else {
            trimmed
        }
    }

    /// 检查 `(客户端来源作用域, 用户名)` 是否处于连续输错防爆破锁定期。
    fn check_lockout(&self, attempt_key: &str, now_ms: i64) -> Result<()> {
        let attempts = self.failed_attempts.read();
        if let Some((count, locked_until_ms)) = attempts.get(attempt_key) {
            if *count >= LOGIN_MAX_FAILED_ATTEMPTS && now_ms < *locked_until_ms {
                let remain_sec = ((*locked_until_ms - now_ms) / 1000).max(1);
                anyhow::bail!(
                    "Account temporarily locked after {} failed login attempts; retry in {}s",
                    count,
                    remain_sec
                );
            }
        }
        Ok(())
    }

    /// 校验账号启用状态、PBKDF 加盐密码哈希与目标门户访问权限，失败时记录防爆破计数。
    fn verify_password_and_portal(
        &self,
        username: &str,
        password: &str,
        portal: &str,
        client_scope: &str,
        now_ms: i64,
    ) -> Result<(String, String, RbacUser)> {
        let key = username.trim().to_lowercase();
        if key.is_empty() {
            anyhow::bail!("Username is required");
        }
        let scope = Self::normalize_client_scope(client_scope);
        let attempt_key = format!("{}|{}", scope, key);
        self.check_lockout(&attempt_key, now_ms)?;

        let Some(user) = self.users.read().get(&key).cloned() else {
            self.record_failed_attempt(&attempt_key, now_ms);
            anyhow::bail!("Invalid username or password");
        };
        if !user.enabled {
            anyhow::bail!(
                "Account '{}' has been disabled by administrator",
                user.username
            );
        }
        if !verify_password(&key, password, &user.password_hash) {
            self.record_failed_attempt(&attempt_key, now_ms);
            anyhow::bail!("Invalid username or password");
        }
        if portal == "admin" && !user.role.can_access_admin_portal() {
            anyhow::bail!(
                "Access Denied: Account '{}' holds Viewer (Observation-Only) permission and cannot sign into the Admin Console",
                user.username
            );
        }
        Ok((key, attempt_key, user))
    }

    /// 为已通过认证的账号签发服务端 `HMAC-SHA-256` 摘要索引会话，并擦除内存结构中的原始令牌。
    fn create_and_store_session(
        &self,
        user: &RbacUser,
        portal: &str,
        totp_verified: bool,
        now_ms: i64,
    ) -> Result<UserSession> {
        let raw_token = Self::generate_session_token()?;
        let hmac_key = self.hash_session_key(&raw_token);
        let client_session = UserSession {
            session_id: format!("sid-{}", &Uuid::new_v4().to_string()[..12]),
            token: raw_token,
            username: user.username.clone(),
            display_name: user.display_name.clone(),
            role: user.role,
            portal: portal.to_string(),
            created_at_ms: now_ms,
            expires_at_ms: now_ms + SESSION_TTL_MS,
            totp_verified,
        };
        let mut stored_session = client_session.clone();
        stored_session.token = String::new();
        self.sessions.write().insert(hmac_key, stored_session);
        Ok(client_session)
    }

    /// 读取或初始化尚未确认绑定的 TOTP Base32 种子（加密落盘但保持 `totp_enabled = false`，避免刷新页面导致刚扫的二维码失效）。
    fn ensure_unconfirmed_totp_secret(&self, user: &mut RbacUser) -> Result<String> {
        if !user.totp_secret_enc.is_empty() {
            if let Ok(existing) = self.cipher.decrypt(&user.totp_secret_enc) {
                if !existing.trim().is_empty() {
                    return Ok(existing);
                }
            }
        }
        let secret_base32 = totp::generate_totp_secret_base32()?;
        user.totp_secret_enc = self.cipher.encrypt(&secret_base32)?;
        user.totp_enabled = false;
        user.totp_last_used_step = None;
        self.users
            .write()
            .insert(user.username.clone(), user.clone());
        self.persist_user(user);
        Ok(secret_base32)
    }

    /// 签发有效期 5 分钟的 Google Authenticator 二步验证挑战令牌（仅以 `HMAC-SHA-256` 摘要键入缓存）。
    fn issue_totp_challenge(&self, username: &str, client_scope: &str, now_ms: i64) -> Result<String> {
        let mut entropy = [0u8; 24];
        fill_csprng_bytes(&mut entropy)?;
        let raw_challenge = format!("ga-chg-{}-{}", Uuid::new_v4(), hex::encode(entropy));
        let hmac_key = self.hash_totp_challenge_key(&raw_challenge);
        let mut guard = self.totp_challenges.write();
        if guard.len() >= TOTP_CHALLENGES_CAP {
            guard.retain(|_, c| c.expires_at_ms > now_ms);
        }
        guard.insert(
            hmac_key,
            PendingTotpChallenge {
                username: username.to_string(),
                client_scope: client_scope.to_string(),
                expires_at_ms: now_ms + TOTP_CHALLENGE_TTL_MS,
            },
        );
        Ok(raw_challenge)
    }

    /// 校验用户提交的 6 位 Google Authenticator 动态码、推进防重放时间步并正式激活绑定与签发管理台会话。
    fn verify_and_commit_admin_totp(
        &self,
        username_key: &str,
        attempt_key: &str,
        totp_code: &str,
        now_ms: i64,
    ) -> Result<UserSession> {
        let Some(mut user) = self.users.read().get(username_key).cloned() else {
            self.record_failed_attempt(attempt_key, now_ms);
            anyhow::bail!("Account not found");
        };
        if !user.enabled || !user.role.can_access_admin_portal() {
            anyhow::bail!("Account is disabled or unauthorized for Admin Console");
        }
        if user.totp_secret_enc.is_empty() {
            anyhow::bail!("Google Authenticator secret is not initialized; please sign in again");
        }
        let secret_base32 = self.cipher.decrypt(&user.totp_secret_enc)?;
        let unix_secs = now_ms.div_euclid(1_000);
        let Some(matched_step) =
            totp::verify_totp_code(&secret_base32, totp_code, unix_secs, user.totp_last_used_step)?
        else {
            self.record_failed_attempt(attempt_key, now_ms);
            anyhow::bail!("Invalid or expired 6-digit Google Authenticator code");
        };

        self.failed_attempts.write().remove(attempt_key);
        user.totp_enabled = true;
        user.totp_last_used_step = Some(matched_step);
        user.last_login_ms = Some(now_ms);
        self.users
            .write()
            .insert(username_key.to_string(), user.clone());
        self.persist_user(&user);
        self.create_and_store_session(&user, "admin", true, now_ms)
    }

    /// 管理台登录首步认证：校验密码与角色隔离后，对除观测员外的所有账号强制执行 Google Authenticator 首次绑定或动态口令验证。
    pub fn authenticate_admin_login(
        &self,
        username: &str,
        password: &str,
        totp_code: Option<&str>,
        client_scope: &str,
    ) -> Result<AdminLoginOutcome> {
        let now_ms = Utc::now().timestamp_millis();
        let scope = Self::normalize_client_scope(client_scope);
        let (key, attempt_key, user) =
            self.verify_password_and_portal(username, password, "admin", scope, now_ms)?;
        self.finalize_admin_step1(key, attempt_key, user, totp_code, scope, now_ms)
    }

    /// 首步身份验真通过后（账号密码或 Passkey），统一衔接 Google Authenticator 二步验证逻辑，确保 GA 校验规则完全一致。
    fn finalize_admin_step1(
        &self,
        key: String,
        attempt_key: String,
        mut user: RbacUser,
        totp_code: Option<&str>,
        scope: &str,
        now_ms: i64,
    ) -> Result<AdminLoginOutcome> {
        if !user.role.requires_admin_totp() {
            self.failed_attempts.write().remove(&attempt_key);
            user.last_login_ms = Some(now_ms);
            self.users.write().insert(key, user.clone());
            self.persist_user(&user);
            let sess = self.create_and_store_session(&user, "admin", true, now_ms)?;
            return Ok(AdminLoginOutcome::Authenticated(sess));
        }

        if !user.totp_enabled {
            let secret_base32 = self.ensure_unconfirmed_totp_secret(&mut user)?;
            let challenge_token = self.issue_totp_challenge(&key, scope, now_ms)?;
            let otpauth_uri =
                totp::build_otpauth_uri(TOTP_ISSUER_NAME, &user.username, &secret_base32);
            self.failed_attempts.write().remove(&attempt_key);
            return Ok(AdminLoginOutcome::TotpSetupRequired {
                challenge_token,
                username: user.username,
                display_name: user.display_name,
                role: user.role,
                secret_base32,
                otpauth_uri,
            });
        }

        if let Some(inline_code) = totp_code.map(str::trim).filter(|c| !c.is_empty()) {
            let sess =
                self.verify_and_commit_admin_totp(&key, &attempt_key, inline_code, now_ms)?;
            return Ok(AdminLoginOutcome::Authenticated(sess));
        }

        self.failed_attempts.write().remove(&attempt_key);
        let challenge_token = self.issue_totp_challenge(&key, scope, now_ms)?;
        Ok(AdminLoginOutcome::TotpVerifyRequired {
            challenge_token,
            username: user.username,
            display_name: user.display_name,
            role: user.role,
        })
    }

    /// 计算 Passkey 挑战 ID 的不可逆 HMAC-SHA-256 缓存键。
    fn hash_passkey_challenge_key(&self, raw_id: &str) -> String {
        let mut mac = <HmacSha256 as Mac>::new_from_slice(&self.session_hmac_key)
            .expect("HMAC accepts 32-byte key");
        mac.update(b"passkey-challenge:");
        mac.update(raw_id.as_bytes());
        hex::encode(mac.finalize().into_bytes())
    }

    /// 签发一次性 CSPRNG Passkey 挑战（32 字节），并在容量受限的内存表中记录上下文。
    fn issue_passkey_challenge(
        &self,
        username: Option<String>,
        rp_id: String,
        kind: passkey::PasskeyChallengeKind,
        scope: &str,
        now_ms: i64,
    ) -> Result<(String, String)> {
        let mut id_bytes = [0u8; 24];
        let mut chg_bytes = [0u8; 32];
        fill_csprng_bytes(&mut id_bytes)?;
        fill_csprng_bytes(&mut chg_bytes)?;
        let challenge_id = format!("pkc_{}", hex::encode(id_bytes));
        let challenge_b64 = passkey::encode_b64url(&chg_bytes);
        let hmac_key = self.hash_passkey_challenge_key(&challenge_id);

        let mut guard = self.passkey_challenges.write();
        guard.retain(|_, v| now_ms < v.expires_at_ms);
        if guard.len() >= passkey::PASSKEY_CHALLENGES_CAP {
            anyhow::bail!("Too many pending Passkey challenges; please retry shortly");
        }
        guard.insert(
            hmac_key,
            passkey::PendingPasskeyChallenge {
                challenge_b64: challenge_b64.clone(),
                username,
                rp_id,
                kind,
                client_scope: scope.to_string(),
                expires_at_ms: now_ms + passkey::PASSKEY_CHALLENGE_TTL_MS,
            },
        );
        Ok((challenge_id, challenge_b64))
    }

    /// 原子消费并校验一次性 Passkey 挑战（校验过期、用途与客户端 IP 作用域）。
    fn consume_passkey_challenge(
        &self,
        challenge_id: &str,
        expected_kind: passkey::PasskeyChallengeKind,
        scope: &str,
        now_ms: i64,
    ) -> Result<passkey::PendingPasskeyChallenge> {
        let trimmed = challenge_id.trim();
        if trimmed.is_empty() {
            anyhow::bail!("Missing Passkey challenge_id");
        }
        let hmac_key = self.hash_passkey_challenge_key(trimmed);
        let pending = self
            .passkey_challenges
            .write()
            .remove(&hmac_key)
            .ok_or_else(|| anyhow!("Passkey challenge expired or invalid; please retry"))?;
        if now_ms >= pending.expires_at_ms {
            anyhow::bail!("Passkey challenge expired; please retry");
        }
        if pending.kind != expected_kind {
            anyhow::bail!("Passkey challenge purpose mismatch");
        }
        if pending.client_scope != scope {
            anyhow::bail!("Passkey client IP changed; please retry");
        }
        Ok(pending)
    }

    /// 为已登录用户生成 Passkey 注册挑战及需排除的既有凭据 ID 列表。
    pub fn begin_passkey_registration(
        &self,
        username: &str,
        raw_rp_id: &str,
        client_scope: &str,
    ) -> Result<(String, String, String, Vec<String>)> {
        let key = username.trim().to_lowercase();
        let rp_id = passkey::normalize_rp_id(raw_rp_id)?;
        let now_ms = Utc::now().timestamp_millis();
        let scope = Self::normalize_client_scope(client_scope);

        let exclude_ids = {
            let guard = self.users.read();
            let user = guard
                .get(&key)
                .ok_or_else(|| anyhow!("Account '{}' not found", key))?;
            if user.passkeys.len() >= passkey::MAX_PASSKEYS_PER_USER {
                anyhow::bail!(
                    "Maximum {} Passkeys per account reached; remove an old device first",
                    passkey::MAX_PASSKEYS_PER_USER
                );
            }
            user.passkeys
                .iter()
                .map(|c| c.credential_id_b64.clone())
                .collect::<Vec<_>>()
        };
        let (challenge_id, challenge_b64) = self.issue_passkey_challenge(
            Some(key),
            rp_id.clone(),
            passkey::PasskeyChallengeKind::Register,
            scope,
            now_ms,
        )?;
        Ok((challenge_id, challenge_b64, rp_id, exclude_ids))
    }

    /// 校验浏览器创建的 Passkey 注册凭据（Origin / RP ID / UP / ES256 SPKI 公钥）并持久化至账号。
    #[allow(clippy::too_many_arguments)]
    pub fn complete_passkey_registration(
        &self,
        username: &str,
        challenge_id: &str,
        label: &str,
        credential_id_b64: &str,
        public_key_spki_b64: &str,
        client_data_b64: &str,
        auth_data_b64: &str,
        client_scope: &str,
    ) -> Result<PasskeyCredentialPublic> {
        let key = username.trim().to_lowercase();
        let now_ms = Utc::now().timestamp_millis();
        let scope = Self::normalize_client_scope(client_scope);
        let chg = self.consume_passkey_challenge(
            challenge_id,
            passkey::PasskeyChallengeKind::Register,
            scope,
            now_ms,
        )?;
        if chg.username.as_deref() != Some(key.as_str()) {
            anyhow::bail!("Passkey registration challenge does not belong to current user");
        }
        let cred_id = credential_id_b64.trim();
        if cred_id.is_empty() || cred_id.len() > 512 {
            anyhow::bail!("Invalid Passkey credential_id");
        }
        passkey::verify_client_data(
            client_data_b64,
            "webauthn.create",
            &chg.challenge_b64,
            &chg.rp_id,
        )?;
        let (_, sign_count) = passkey::verify_authenticator_data(auth_data_b64, &chg.rp_id)?;
        passkey::parse_es256_spki_key(public_key_spki_b64)?;

        let clean_label = {
            let trimmed = label.trim();
            if trimmed.is_empty() {
                "Passkey 设备".to_string()
            } else {
                trimmed.chars().take(48).collect()
            }
        };
        let record = PasskeyCredential {
            credential_id_b64: cred_id.to_string(),
            public_key_spki_b64: public_key_spki_b64.trim().to_string(),
            rp_id: chg.rp_id,
            label: clean_label,
            sign_count,
            created_at_ms: now_ms,
            last_used_ms: None,
        };

        let updated_user = {
            let mut guard = self.users.write();
            let already_bound = guard.values().any(|u| {
                u.passkeys
                    .iter()
                    .any(|p| p.credential_id_b64 == record.credential_id_b64)
            });
            if already_bound {
                anyhow::bail!("This Passkey is already registered");
            }
            let user = guard
                .get_mut(&key)
                .ok_or_else(|| anyhow!("Account '{}' not found", key))?;
            if user.passkeys.len() >= passkey::MAX_PASSKEYS_PER_USER {
                anyhow::bail!("Passkey limit reached");
            }
            user.passkeys.push(record.clone());
            user.clone()
        };
        self.persist_user(&updated_user);
        Ok(PasskeyCredentialPublic::from(&record))
    }

    /// 查询当前账号已绑定的全部 Passkey 列表（脱敏视图）。
    pub fn list_user_passkeys(&self, username: &str) -> Vec<PasskeyCredentialPublic> {
        let key = username.trim().to_lowercase();
        self.users
            .read()
            .get(&key)
            .map(|u| u.passkeys.iter().map(PasskeyCredentialPublic::from).collect())
            .unwrap_or_default()
    }

    /// 解绑当前账号下的指定 Passkey 凭据并持久化。
    pub fn delete_user_passkey(&self, username: &str, credential_id: &str) -> Result<()> {
        let key = username.trim().to_lowercase();
        let target = credential_id.trim();
        let updated_user = {
            let mut guard = self.users.write();
            let user = guard
                .get_mut(&key)
                .ok_or_else(|| anyhow!("Account '{}' not found", key))?;
            let before = user.passkeys.len();
            user.passkeys.retain(|p| p.credential_id_b64 != target);
            if user.passkeys.len() == before {
                anyhow::bail!("Passkey credential not found");
            }
            user.clone()
        };
        self.persist_user(&updated_user);
        Ok(())
    }

    /// 签发 Passkey 登录挑战（支持无用户名免输入一键登录，按 `portal` 过滤允许访问该端点的账号）。
    pub fn begin_passkey_login(
        &self,
        username_opt: Option<&str>,
        raw_rp_id: &str,
        portal: &str,
        client_scope: &str,
    ) -> Result<(String, String, String, Vec<String>)> {
        let rp_id = passkey::normalize_rp_id(raw_rp_id)?;
        let now_ms = Utc::now().timestamp_millis();
        let scope = Self::normalize_client_scope(client_scope);
        let normalized_user = username_opt
            .map(|s| s.trim().to_lowercase())
            .filter(|s| !s.is_empty());
        let is_desk = portal.eq_ignore_ascii_case("desk");

        let allow_ids = {
            let guard = self.users.read();
            if let Some(ref uname) = normalized_user {
                let user = guard
                    .get(uname)
                    .ok_or_else(|| anyhow!("Account '{}' not found", uname))?;
                let ids: Vec<String> = user
                    .passkeys
                    .iter()
                    .filter(|p| p.rp_id == rp_id)
                    .map(|p| p.credential_id_b64.clone())
                    .collect();
                if ids.is_empty() {
                    anyhow::bail!(
                        "Account '{}' has no Passkey bound for domain '{}'",
                        uname,
                        rp_id
                    );
                }
                ids
            } else {
                guard
                    .values()
                    .filter(|u| {
                        u.enabled
                            && if is_desk {
                                u.role.can_access_desk_portal()
                            } else {
                                u.role.can_access_admin_portal()
                            }
                    })
                    .flat_map(|u| u.passkeys.iter())
                    .filter(|p| p.rp_id == rp_id)
                    .map(|p| p.credential_id_b64.clone())
                    .collect()
            }
        };

        let (challenge_id, challenge_b64) = self.issue_passkey_challenge(
            normalized_user,
            rp_id.clone(),
            passkey::PasskeyChallengeKind::Login,
            scope,
            now_ms,
        )?;
        Ok((challenge_id, challenge_b64, rp_id, allow_ids))
    }

    /// 校验 Passkey 登录断言签名与端点权限，返回通过验签的账号记录（供管理台与只读观测端共用）。
    #[allow(clippy::too_many_arguments)]
    fn verify_passkey_assertion_for_portal(
        &self,
        challenge_id: &str,
        credential_id_b64: &str,
        client_data_b64: &str,
        auth_data_b64: &str,
        signature_b64: &str,
        portal: &str,
        scope: &str,
        now_ms: i64,
    ) -> Result<(String, String, RbacUser)> {
        let chg = self.consume_passkey_challenge(
            challenge_id,
            passkey::PasskeyChallengeKind::Login,
            scope,
            now_ms,
        )?;
        let cred_id = credential_id_b64.trim();

        let (matched_key, matched_cred, user_snapshot) = {
            let guard = self.users.read();
            let mut found = None;
            for (uname, u) in guard.iter() {
                if let Some(ref expected_u) = chg.username {
                    if uname != expected_u {
                        continue;
                    }
                }
                if let Some(c) = u
                    .passkeys
                    .iter()
                    .find(|p| p.credential_id_b64 == cred_id && p.rp_id == chg.rp_id)
                {
                    found = Some((uname.clone(), c.clone(), u.clone()));
                    break;
                }
            }
            found.ok_or_else(|| anyhow!("Unrecognized Passkey credential for this domain"))?
        };

        if !user_snapshot.enabled {
            anyhow::bail!("Account '{}' has been disabled", matched_key);
        }
        let is_desk = portal.eq_ignore_ascii_case("desk");
        let portal_ok = if is_desk {
            user_snapshot.role.can_access_desk_portal()
        } else {
            user_snapshot.role.can_access_admin_portal()
        };
        if !portal_ok {
            anyhow::bail!(
                "Access Denied: Role '{:?}' is not permitted on {} portal",
                user_snapshot.role,
                portal
            );
        }

        let attempt_key = format!("{}|{}", scope, matched_key);
        self.check_lockout(&attempt_key, now_ms)?;

        let client_hash = passkey::verify_client_data(
            client_data_b64,
            "webauthn.get",
            &chg.challenge_b64,
            &chg.rp_id,
        )?;
        let (auth_data, new_sign_count) =
            passkey::verify_authenticator_data(auth_data_b64, &chg.rp_id)?;
        if matched_cred.sign_count > 0
            && new_sign_count > 0
            && new_sign_count <= matched_cred.sign_count
        {
            anyhow::bail!("Passkey signature counter anomaly detected (possible cloned authenticator)");
        }
        if let Err(err) = passkey::verify_es256_assertion(
            &matched_cred.public_key_spki_b64,
            &auth_data,
            &client_hash,
            signature_b64,
        ) {
            self.record_failed_attempt(&attempt_key, now_ms);
            return Err(err);
        }

        let updated_user = {
            let mut guard = self.users.write();
            let user = guard
                .get_mut(&matched_key)
                .ok_or_else(|| anyhow!("Account '{}' not found", matched_key))?;
            if let Some(slot) = user
                .passkeys
                .iter_mut()
                .find(|p| p.credential_id_b64 == cred_id)
            {
                if new_sign_count > slot.sign_count {
                    slot.sign_count = new_sign_count;
                }
                slot.last_used_ms = Some(now_ms);
            }
            if is_desk {
                user.last_login_ms = Some(now_ms);
            }
            user.clone()
        };
        self.persist_user(&updated_user);
        Ok((matched_key, attempt_key, updated_user))
    }

    /// 校验管理台 Passkey 登录断言签名，验签通过后原样衔接 Google Authenticator 二步认证流程。
    #[allow(clippy::too_many_arguments)]
    pub fn complete_passkey_login(
        &self,
        challenge_id: &str,
        credential_id_b64: &str,
        client_data_b64: &str,
        auth_data_b64: &str,
        signature_b64: &str,
        totp_code: Option<&str>,
        client_scope: &str,
    ) -> Result<AdminLoginOutcome> {
        let now_ms = Utc::now().timestamp_millis();
        let scope = Self::normalize_client_scope(client_scope);
        let (matched_key, attempt_key, updated_user) = self.verify_passkey_assertion_for_portal(
            challenge_id,
            credential_id_b64,
            client_data_b64,
            auth_data_b64,
            signature_b64,
            "admin",
            scope,
            now_ms,
        )?;
        self.finalize_admin_step1(matched_key, attempt_key, updated_user, totp_code, scope, now_ms)
    }

    /// 校验只读观测端（Desk）Passkey 登录断言签名，通过后直接返回脱敏用户资料供观测端签发只读会话。
    #[allow(clippy::too_many_arguments)]
    pub fn complete_desk_passkey_login(
        &self,
        challenge_id: &str,
        credential_id_b64: &str,
        client_data_b64: &str,
        auth_data_b64: &str,
        signature_b64: &str,
        client_scope: &str,
    ) -> Result<RbacUserPublic> {
        let now_ms = Utc::now().timestamp_millis();
        let scope = Self::normalize_client_scope(client_scope);
        let (_, attempt_key, updated_user) = self.verify_passkey_assertion_for_portal(
            challenge_id,
            credential_id_b64,
            client_data_b64,
            auth_data_b64,
            signature_b64,
            "desk",
            scope,
            now_ms,
        )?;
        self.failed_attempts.write().remove(&attempt_key);
        Ok(RbacUserPublic::from(&updated_user))
    }

    /// 管理台登录第二步认证：凭首步签发的挑战令牌与 6 位 Google Authenticator 动态码完成首次绑定或二次校验并签发会话。
    pub fn complete_admin_totp_challenge(
        &self,
        raw_challenge_token: &str,
        totp_code: &str,
        client_scope: &str,
    ) -> Result<UserSession> {
        let trimmed = raw_challenge_token.trim();
        if trimmed.is_empty() {
            anyhow::bail!("Missing 2FA challenge token");
        }
        let now_ms = Utc::now().timestamp_millis();
        let scope = Self::normalize_client_scope(client_scope);
        let hmac_key = self.hash_totp_challenge_key(trimmed);

        let challenge = {
            let guard = self.totp_challenges.read();
            guard.get(&hmac_key).cloned()
        };
        let Some(chg) = challenge else {
            anyhow::bail!("2FA verification session expired or invalid; please sign in again");
        };
        if now_ms >= chg.expires_at_ms {
            self.totp_challenges.write().remove(&hmac_key);
            anyhow::bail!("2FA verification session expired; please sign in again");
        }
        if chg.client_scope != scope {
            anyhow::bail!("2FA verification client IP changed; please sign in again");
        }

        let attempt_key = format!("{}|{}", scope, chg.username);
        self.check_lockout(&attempt_key, now_ms)?;

        match self.verify_and_commit_admin_totp(&chg.username, &attempt_key, totp_code, now_ms) {
            Ok(session) => {
                self.totp_challenges.write().remove(&hmac_key);
                Ok(session)
            }
            Err(err) => {
                if self.check_lockout(&attempt_key, now_ms).is_err() {
                    self.totp_challenges.write().remove(&hmac_key);
                }
                Err(err)
            }
        }
    }

    /// 超级管理员重置指定账号的 Google Authenticator 绑定状态并立即吊销该账号全部在线会话，使其下次登录重新扫码绑定。
    pub fn admin_reset_user_totp(&self, target_username: &str) -> Result<RbacUserPublic> {
        let key = target_username.trim().to_lowercase();
        let mut guard = self.users.write();
        let Some(user) = guard.get_mut(&key) else {
            anyhow::bail!("Target user '{}' not found", target_username);
        };
        user.totp_secret_enc.clear();
        user.totp_enabled = false;
        user.totp_last_used_step = None;
        let cloned = user.clone();
        drop(guard);

        self.persist_user(&cloned);
        self.totp_challenges
            .write()
            .retain(|_, c| c.username != key);
        self.revoke_all_sessions_for_user(&key);
        Ok(RbacUserPublic::from(&cloned))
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

    /// 按 `(客户端来源作用域, 用户名)` 组合维度执行防爆破限流、校验门户权限，并以 HMAC-SHA256 摘要入库会话（供独立观测台内部 RPC 与进程内测试引导使用）。
    pub fn login_for_portal_with_client(
        &self,
        username: &str,
        password: &str,
        portal: &str,
        client_scope: &str,
    ) -> Result<UserSession> {
        let now = Utc::now().timestamp_millis();
        let (key, attempt_key, mut user) =
            self.verify_password_and_portal(username, password, portal, client_scope, now)?;
        self.failed_attempts.write().remove(&attempt_key);
        user.last_login_ms = Some(now);
        self.users.write().insert(key, user.clone());
        self.persist_user(&user);
        self.create_and_store_session(&user, portal, true, now)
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
        fill_csprng_bytes(&mut entropy).expect("OS CSPRNG must be available for WS ticket");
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
        if !user.enabled {
            return None;
        }
        if sess.portal == "admin"
            && (!user.role.can_access_admin_portal()
                || (user.role.requires_admin_totp() && !sess.totp_verified))
        {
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
        if sess.portal == "admin"
            && (!user.role.can_access_admin_portal()
                || (user.role.requires_admin_totp() && !sess.totp_verified))
        {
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

        let existing_user = guard.get(&key).cloned();
        let created_at_ms = existing_user
            .as_ref()
            .map(|u| u.created_at_ms)
            .unwrap_or_else(|| Utc::now().timestamp_millis());
        let last_login_ms = existing_user.as_ref().and_then(|u| u.last_login_ms);
        let totp_secret_enc = existing_user
            .as_ref()
            .map(|u| u.totp_secret_enc.clone())
            .unwrap_or_default();
        let totp_enabled = existing_user.as_ref().is_some_and(|u| u.totp_enabled);
        let totp_last_used_step = existing_user.as_ref().and_then(|u| u.totp_last_used_step);

        let pwd_hash = match password.filter(|p| !p.trim().is_empty()) {
            Some(p) => hash_password(&key, p.trim()),
            None => existing_user
                .as_ref()
                .map(|u| u.password_hash.clone())
                .ok_or_else(|| anyhow!("Password required"))?,
        };

        let passkeys = guard
            .get(&key)
            .map(|u| u.passkeys.clone())
            .unwrap_or_default();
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
            totp_secret_enc,
            totp_enabled,
            totp_last_used_step,
            passkeys,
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
