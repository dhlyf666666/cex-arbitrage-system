use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use parking_lot::Mutex;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::json;
use uuid::Uuid;

use crate::config::AlertsConfig;
use crate::persistence::{ConfigManager, SqliteStore};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AlertSeverity {
    Info,
    Warning,
    Critical,
}

impl AlertSeverity {
    pub fn as_str(&self) -> &'static str {
        match self {
            AlertSeverity::Info => "info",
            AlertSeverity::Warning => "warning",
            AlertSeverity::Critical => "critical",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SystemAlert {
    pub id: Uuid,
    pub timestamp_ms: i64,
    pub severity: AlertSeverity,
    pub category: String,
    pub title: String,
    pub message: String,
    pub acknowledged: bool,
}

#[derive(Clone)]
pub struct AlertManager {
    config_mgr: ConfigManager,
    db: SqliteStore,
    recent: Arc<Mutex<VecDeque<SystemAlert>>>,
    dedup_last_ms: Arc<Mutex<HashMap<String, i64>>>,
    http: Client,
}

impl AlertManager {
    pub fn new(config_mgr: ConfigManager, db: SqliteStore) -> Self {
        let initial = db.load_recent_alerts(100).unwrap_or_default();
        let mut deque = VecDeque::with_capacity(120);
        for a in initial {
            deque.push_back(a);
        }
        let http = Client::builder()
            .timeout(Duration::from_secs(4))
            .build()
            .expect("failed to build webhook http client");

        Self {
            config_mgr,
            db,
            recent: Arc::new(Mutex::new(deque)),
            dedup_last_ms: Arc::new(Mutex::new(HashMap::new())),
            http,
        }
    }

    /// 按去重键与冷却窗口发射系统告警，避免运行期巡检对同一异常重复刷屏。
    pub fn emit_deduped(
        &self,
        dedup_key: &str,
        cooldown_ms: i64,
        severity: AlertSeverity,
        category: impl Into<String>,
        title: impl Into<String>,
        message: impl Into<String>,
    ) -> Option<SystemAlert> {
        let now_ms = Utc::now().timestamp_millis();
        {
            let mut guard = self.dedup_last_ms.lock();
            if let Some(&prev_ms) = guard.get(dedup_key) {
                if now_ms.saturating_sub(prev_ms) < cooldown_ms {
                    return None;
                }
            }
            guard.insert(dedup_key.to_string(), now_ms);
        }
        Some(self.emit(severity, category, title, message))
    }

    pub fn emit(
        &self,
        severity: AlertSeverity,
        category: impl Into<String>,
        title: impl Into<String>,
        message: impl Into<String>,
    ) -> SystemAlert {
        let alert = SystemAlert {
            id: Uuid::new_v4(),
            timestamp_ms: Utc::now().timestamp_millis(),
            severity,
            category: category.into(),
            title: title.into(),
            message: message.into(),
            acknowledged: false,
        };

        {
            let mut guard = self.recent.lock();
            if guard.len() >= 100 {
                guard.pop_back();
            }
            guard.push_front(alert.clone());
        }

        let _ = self.db.insert_alert(&alert);

        let alerts_cfg = self.config_mgr.get().alerts;
        if alerts_cfg.enabled {
            self.dispatch_webhooks_async(alerts_cfg, alert.clone());
        }

        alert
    }

    pub fn acknowledge_all(&self) {
        {
            let mut guard = self.recent.lock();
            for item in guard.iter_mut() {
                item.acknowledged = true;
            }
        }
        let _ = self.db.acknowledge_all_alerts();
    }

    pub fn unacknowledged_count(&self) -> usize {
        self.recent
            .lock()
            .iter()
            .filter(|a| !a.acknowledged)
            .count()
    }

    pub fn recent_alerts(&self) -> Vec<SystemAlert> {
        self.recent.lock().iter().cloned().collect()
    }

    fn dispatch_webhooks_async(&self, cfg: AlertsConfig, alert: SystemAlert) {
        let has_feishu = !cfg.feishu_webhook_url.trim().is_empty();
        let has_slack = !cfg.slack_webhook_url.trim().is_empty();
        let has_tg =
            !cfg.telegram_bot_token.trim().is_empty() && !cfg.telegram_chat_id.trim().is_empty();

        if !has_feishu && !has_slack && !has_tg {
            return;
        }

        let client = self.http.clone();
        let formatted = format!(
            "[CEX-ARB {}] {} — {}",
            alert.severity.as_str().to_uppercase(),
            alert.title,
            alert.message
        );

        tokio::spawn(async move {
            if has_feishu {
                let _ = client
                    .post(cfg.feishu_webhook_url.trim())
                    .json(&json!({
                        "msg_type": "text",
                        "content": { "text": formatted }
                    }))
                    .send()
                    .await;
            }
            if has_slack {
                let _ = client
                    .post(cfg.slack_webhook_url.trim())
                    .json(&json!({ "text": formatted }))
                    .send()
                    .await;
            }
            if has_tg {
                let tg_url = format!(
                    "https://api.telegram.org/bot{}/sendMessage",
                    cfg.telegram_bot_token.trim()
                );
                let _ = client
                    .post(&tg_url)
                    .json(&json!({
                        "chat_id": cfg.telegram_chat_id.trim(),
                        "text": formatted
                    }))
                    .send()
                    .await;
            }
        });
    }
}
