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

const PBKDF_ROUNDS: u32 = 10_000;
const LOGIN_MAX_FAILED_ATTEMPTS: u32 = 5;
const LOGIN_LOCKOUT_MS: i64 = 60_000;
const SESSION_TTL_MS: i64 = 86_400_000; // 24 hours

/// AES-256-GCM authenticated encryption cipher for exchange API credentials at rest.
#[derive(Clone)]
pub struct SecretCipher {
    key_bytes: [u8; 32],
    using_custom_master_key: bool,
}

impl Default for SecretCipher {
    fn default() -> Self {
        Self::from_env()
    }
}

impl SecretCipher {
    pub fn from_env() -> Self {
        let (raw, custom) = match env::var("ARB_MASTER_KEY") {
            Ok(val) if !val.trim().is_empty() => (val, true),
            _ => (
                "arbitrage-os-default-local-dev-master-key-v1".to_string(),
                false,
            ),
        };
        Self::from_passphrase(&raw, custom)
    }

    pub fn from_passphrase(passphrase: &str, custom: bool) -> Self {
        let mut hasher = Sha256::new();
        hasher.update(b"ARBITRAGE_OS_V1_KDF:");
        hasher.update(passphrase.as_bytes());
        let digest = hasher.finalize();
        let mut key_bytes = [0u8; 32];
        key_bytes.copy_from_slice(&digest);
        Self {
            key_bytes,
            using_custom_master_key: custom,
        }
    }

    pub fn is_custom_master_key(&self) -> bool {
        self.using_custom_master_key
    }

    pub fn encrypt(&self, plaintext: &str) -> Result<String> {
        if plaintext.is_empty() {
            return Ok(String::new());
        }
        let key = Key::<Aes256Gcm>::from_slice(&self.key_bytes);
        let cipher = Aes256Gcm::new(key);
        let mut nonce_bytes = [0u8; 12];
        rand::thread_rng().fill_bytes(&mut nonce_bytes);
        let nonce = Nonce::from_slice(&nonce_bytes);
        let ciphertext = cipher
            .encrypt(nonce, plaintext.as_bytes())
            .map_err(|_| anyhow!("AES-256-GCM encryption failed"))?;
        Ok(format!(
            "enc:v1:{}:{}",
            hex::encode(nonce_bytes),
            BASE64_STD.encode(ciphertext)
        ))
    }

    pub fn decrypt(&self, encoded: &str) -> Result<String> {
        if encoded.is_empty() {
            return Ok(String::new());
        }
        let Some(rest) = encoded.strip_prefix("enc:v1:") else {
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
        let key = Key::<Aes256Gcm>::from_slice(&self.key_bytes);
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

/// Generates a salted 10,000-round HMAC-SHA256 password digest (`pbkdf:v2:<salt_hex>:<hash_hex>`).
pub fn hash_password(username: &str, password: &str) -> String {
    let mut salt = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut salt);
    let derived = derive_salted_hash(username, password, &salt, PBKDF_ROUNDS);
    format!("pbkdf:v2:{}:{}", hex::encode(salt), hex::encode(derived))
}

pub fn verify_password(username: &str, password: &str, stored_hash: &str) -> bool {
    if let Some(rest) = stored_hash.strip_prefix("pbkdf:v2:") {
        let Some((salt_hex, expected_hex)) = rest.split_once(':') else {
            return false;
        };
        let (Ok(salt), Ok(expected_bytes)) = (hex::decode(salt_hex), hex::decode(expected_hex))
        else {
            return false;
        };
        let actual = derive_salted_hash(username, password, &salt, PBKDF_ROUNDS);
        constant_time_eq(&actual, &expected_bytes)
    } else {
        // Legacy v1 hash compatibility
        let mut hasher = Sha256::new();
        hasher.update(b"ARBITRAGE_OS_PWD_V1:");
        hasher.update(username.to_lowercase().as_bytes());
        hasher.update(b":");
        hasher.update(password.as_bytes());
        let legacy = hex::encode(hasher.finalize());
        constant_time_eq(legacy.as_bytes(), stored_hash.as_bytes())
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
    failed_attempts: Arc<RwLock<HashMap<String, (u32, i64)>>>,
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

        Self {
            users: Arc::new(RwLock::new(users)),
            sessions: Arc::new(RwLock::new(HashMap::new())),
            failed_attempts: Arc::new(RwLock::new(HashMap::new())),
            db,
        }
    }

    fn persist_user(&self, user: &RbacUser) {
        if let Some(ref store) = self.db {
            if let Ok(json_str) = serde_json::to_string(user) {
                let _ = store.upsert_rbac_user_json(&user.username, &json_str);
            }
        }
    }

    pub fn flush_all_to_db(&self) {
        let snapshot: Vec<RbacUser> = self.users.read().values().cloned().collect();
        for u in &snapshot {
            self.persist_user(u);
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
        let key = username.trim().to_lowercase();
        if key.is_empty() {
            anyhow::bail!("Username is required");
        }
        let now = Utc::now().timestamp_millis();

        // 1. Check brute-force lockout window
        {
            let attempts = self.failed_attempts.read();
            if let Some((count, locked_until_ms)) = attempts.get(&key) {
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

        // 2. Verify account existence, enabled flag, and salted PBKDF2 hash
        let user_snapshot = {
            let guard = self.users.read();
            guard.get(&key).cloned()
        };

        let Some(mut user) = user_snapshot else {
            self.record_failed_attempt(&key, now);
            anyhow::bail!("Invalid username or password");
        };

        if !user.enabled {
            anyhow::bail!(
                "Account '{}' has been disabled by administrator",
                user.username
            );
        }

        if !verify_password(&key, password, &user.password_hash) {
            self.record_failed_attempt(&key, now);
            anyhow::bail!("Invalid username or password");
        }

        // 3. Enforce strict portal separation (`Viewer` cannot enter Admin Console!)
        if portal == "admin" && !user.role.can_access_admin_portal() {
            anyhow::bail!(
                "Access Denied: Account '{}' holds Viewer (Observation-Only) permission and cannot sign into the Admin Console",
                user.username
            );
        }

        // Clear failed attempts & record last_login_ms
        self.failed_attempts.write().remove(&key);
        user.last_login_ms = Some(now);
        self.users.write().insert(key.clone(), user.clone());
        self.persist_user(&user);

        let session = UserSession {
            session_id: format!("sid-{}", &Uuid::new_v4().to_string()[..12]),
            token: Self::generate_session_token(),
            username: user.username,
            display_name: user.display_name,
            role: user.role,
            portal: portal.to_string(),
            created_at_ms: now,
            expires_at_ms: now + SESSION_TTL_MS,
        };
        self.sessions
            .write()
            .insert(session.token.clone(), session.clone());
        Ok(session)
    }

    /// Verifies credentials without creating a local session (used by standalone `arb-desk-api` via internal RPC).
    pub fn verify_credentials_for_portal(
        &self,
        username: &str,
        password: &str,
        portal: &str,
    ) -> Result<RbacUserPublic> {
        let sess = self.login_for_portal(username, password, portal)?;
        // Remove ephemeral token since `arb-desk-api` manages its own Desk session store
        self.sessions.write().remove(&sess.token);
        let guard = self.users.read();
        let u = guard
            .get(&sess.username)
            .ok_or_else(|| anyhow!("User not found"))?;
        Ok(RbacUserPublic::from(u))
    }

    fn record_failed_attempt(&self, username_key: &str, now_ms: i64) {
        let mut guard = self.failed_attempts.write();
        let entry = guard.entry(username_key.to_string()).or_insert((0, 0));
        if entry.0 >= LOGIN_MAX_FAILED_ATTEMPTS && now_ms >= entry.1 {
            *entry = (1, 0);
        } else {
            entry.0 += 1;
            if entry.0 >= LOGIN_MAX_FAILED_ATTEMPTS {
                entry.1 = now_ms + LOGIN_LOCKOUT_MS;
            }
        }
    }

    /// Strictly resolves an authenticated server-side session token.
    /// Zero backdoors, zero simulated role headers: if the token is missing, expired,
    /// revoked, or belongs to a disabled user, returns `None` (`401 Unauthorized`).
    pub fn resolve_session(&self, token_opt: Option<&str>) -> Option<UserSession> {
        let tok = token_opt?.trim();
        if tok.is_empty() {
            return None;
        }
        let now = Utc::now().timestamp_millis();
        let mut sess = self.sessions.read().get(tok).cloned()?;
        if sess.expires_at_ms <= now {
            self.sessions.write().remove(tok);
            return None;
        }

        // Cross-check live user state so disabling an account or changing role takes effect immediately!
        let user = self.users.read().get(&sess.username).cloned()?;
        if !user.enabled {
            self.sessions.write().remove(tok);
            return None;
        }
        if sess.portal == "admin" && !user.role.can_access_admin_portal() {
            self.sessions.write().remove(tok);
            return None;
        }
        sess.role = user.role;
        sess.display_name = user.display_name;
        Some(sess)
    }

    pub fn logout_token(&self, token: &str) -> bool {
        self.sessions.write().remove(token.trim()).is_some()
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
            if !p.trim().is_empty() && p.trim().len() < 6 {
                anyhow::bail!("Password must be at least 6 characters");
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
                "Initial password (min 6 characters) is required when creating a new account"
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
        let key = username.trim().to_lowercase();
        if new_password.trim().len() < 6 {
            anyhow::bail!("New password must be at least 6 characters");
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
        Ok(())
    }

    pub fn admin_reset_password(&self, target_username: &str, new_password: &str) -> Result<()> {
        let key = target_username.trim().to_lowercase();
        if new_password.trim().len() < 6 {
            anyhow::bail!("New password must be at least 6 characters");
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
