use std::collections::HashMap;
use std::env;
use std::sync::Arc;

use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Key, Nonce};
use anyhow::{Context, Result};
use base64::engine::general_purpose::STANDARD as BASE64_STD;
use base64::Engine;
use chrono::Utc;
use parking_lot::RwLock;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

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
            .map_err(|_| anyhow::anyhow!("AES-256-GCM encryption failed"))?;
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
            .map_err(|_| {
                anyhow::anyhow!("AES-256-GCM decryption failed (wrong ARB_MASTER_KEY?)")
            })?;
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

pub fn hash_password(username: &str, password: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"ARBITRAGE_OS_PWD_V1:");
    hasher.update(username.to_lowercase().as_bytes());
    hasher.update(b":");
    hasher.update(password.as_bytes());
    hex::encode(hasher.finalize())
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

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RbacUser {
    pub username: String,
    pub display_name: String,
    pub role: UserRole,
    #[serde(skip_serializing)]
    pub password_hash: String,
    pub enabled: bool,
    pub created_at_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserSession {
    pub token: String,
    pub username: String,
    pub display_name: String,
    pub role: UserRole,
    pub expires_at_ms: i64,
}

#[derive(Clone)]
pub struct RbacManager {
    users: Arc<RwLock<HashMap<String, RbacUser>>>,
    sessions: Arc<RwLock<HashMap<String, UserSession>>>,
    require_login: bool,
}

impl Default for RbacManager {
    fn default() -> Self {
        Self::new_from_env()
    }
}

impl RbacManager {
    pub fn new_from_env() -> Self {
        let require_login = env::var("ARB_REQUIRE_LOGIN")
            .map(|v| v == "true" || v == "1")
            .unwrap_or(false);
        let admin_pwd = env::var("ARB_ADMIN_PASSWORD").unwrap_or_else(|_| "admin123".to_string());
        let now = Utc::now().timestamp_millis();

        let mut users = HashMap::new();
        users.insert(
            "admin".to_string(),
            RbacUser {
                username: "admin".to_string(),
                display_name: "System SuperAdmin".to_string(),
                role: UserRole::SuperAdmin,
                password_hash: hash_password("admin", &admin_pwd),
                enabled: true,
                created_at_ms: now,
            },
        );
        users.insert(
            "risk".to_string(),
            RbacUser {
                username: "risk".to_string(),
                display_name: "Chief Risk Officer".to_string(),
                role: UserRole::RiskOfficer,
                password_hash: hash_password("risk", "risk123"),
                enabled: true,
                created_at_ms: now,
            },
        );
        users.insert(
            "trader".to_string(),
            RbacUser {
                username: "trader".to_string(),
                display_name: "Quant Desk Operator".to_string(),
                role: UserRole::QuantOperator,
                password_hash: hash_password("trader", "trader123"),
                enabled: true,
                created_at_ms: now,
            },
        );
        users.insert(
            "auditor".to_string(),
            RbacUser {
                username: "auditor".to_string(),
                display_name: "Read-Only Auditor".to_string(),
                role: UserRole::Viewer,
                password_hash: hash_password("auditor", "auditor123"),
                enabled: true,
                created_at_ms: now,
            },
        );

        Self {
            users: Arc::new(RwLock::new(users)),
            sessions: Arc::new(RwLock::new(HashMap::new())),
            require_login,
        }
    }

    pub fn is_login_required(&self) -> bool {
        self.require_login
    }

    pub fn login(&self, username: &str, password: &str) -> Result<UserSession> {
        let key = username.trim().to_lowercase();
        let guard = self.users.read();
        let Some(user) = guard.get(&key) else {
            anyhow::bail!("Invalid username or password");
        };
        if !user.enabled {
            anyhow::bail!("Account '{}' is disabled", username);
        }
        if user.password_hash != hash_password(&key, password) {
            anyhow::bail!("Invalid username or password");
        }

        let session = UserSession {
            token: format!("sess-{}", Uuid::new_v4()),
            username: user.username.clone(),
            display_name: user.display_name.clone(),
            role: user.role,
            expires_at_ms: Utc::now().timestamp_millis() + 86_400_000,
        };
        self.sessions
            .write()
            .insert(session.token.clone(), session.clone());
        Ok(session)
    }

    pub fn resolve_session(
        &self,
        token_opt: Option<&str>,
        role_override_header: Option<&str>,
    ) -> Option<UserSession> {
        let now = Utc::now().timestamp_millis();
        if let Some(tok) = token_opt {
            if let Some(sess) = self.sessions.read().get(tok).cloned() {
                if sess.expires_at_ms > now {
                    return Some(sess);
                }
            }
        }
        if !self.require_login {
            // Support seamless role simulation header `X-Simulated-Role` in local workstation mode
            let role = match role_override_header {
                Some("viewer") => UserRole::Viewer,
                Some("quant_operator") | Some("trader") => UserRole::QuantOperator,
                Some("risk_officer") | Some("risk") => UserRole::RiskOfficer,
                _ => UserRole::SuperAdmin,
            };
            return Some(UserSession {
                token: "local-operator".to_string(),
                username: format!("{:?}", role).to_lowercase(),
                display_name: format!("Local {:?}", role),
                role,
                expires_at_ms: now + 86_400_000,
            });
        }
        None
    }

    pub fn upsert_user(
        &self,
        username: String,
        display_name: String,
        role: UserRole,
        password: Option<String>,
        enabled: bool,
    ) -> RbacUser {
        let key = username.trim().to_lowercase();
        let mut guard = self.users.write();
        let pwd_hash = match password.filter(|p| !p.trim().is_empty()) {
            Some(p) => hash_password(&key, &p),
            None => guard
                .get(&key)
                .map(|u| u.password_hash.clone())
                .unwrap_or_else(|| hash_password(&key, "changeme123")),
        };
        let user = RbacUser {
            username: key.clone(),
            display_name,
            role,
            password_hash: pwd_hash,
            enabled,
            created_at_ms: Utc::now().timestamp_millis(),
        };
        guard.insert(key, user.clone());
        user
    }

    pub fn list_users(&self) -> Vec<RbacUser> {
        let mut list: Vec<RbacUser> = self.users.read().values().cloned().collect();
        list.sort_by(|a, b| a.username.cmp(&b.username));
        list
    }
}
