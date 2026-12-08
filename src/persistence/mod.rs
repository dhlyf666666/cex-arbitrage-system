use std::collections::VecDeque;
use std::env;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use anyhow::{Context, Result};
use chrono::Utc;
use parking_lot::{Mutex, RwLock};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use tracing::warn;
use uuid::Uuid;

use crate::config::SystemConfig;
use crate::types::ExecutionReport;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditEntry {
    pub id: Uuid,
    pub timestamp_ms: i64,
    pub actor: String,
    pub category: String,
    pub action: String,
    pub summary: String,
    pub config_version: u64,
}

#[derive(Clone)]
pub struct ConfigManager {
    config: Arc<RwLock<SystemConfig>>,
    version: Arc<AtomicU64>,
    runtime_file: Option<PathBuf>,
}

impl ConfigManager {
    pub fn new(initial: SystemConfig, data_dir: Option<&Path>) -> Self {
        let runtime_file = data_dir.map(|dir| dir.join("runtime_config.toml"));
        Self {
            config: Arc::new(RwLock::new(initial)),
            version: Arc::new(AtomicU64::new(1)),
            runtime_file,
        }
    }

    pub fn from_default_in_memory() -> Self {
        Self::new(SystemConfig::default(), None)
    }

    pub fn load_with_runtime_persistence(
        explicit_config: Option<&Path>,
    ) -> Result<(Self, PathBuf)> {
        let _ = dotenvy::dotenv();
        let data_dir = env::var("ARB_DATA_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|_| PathBuf::from("data"));
        let _ = fs::create_dir_all(&data_dir);

        let runtime_toml = data_dir.join("runtime_config.toml");
        let cfg = if explicit_config.is_some() {
            SystemConfig::load(explicit_config)?
        } else if runtime_toml.exists() {
            SystemConfig::load(Some(&runtime_toml))?
        } else {
            SystemConfig::load(None)?
        };

        Ok((Self::new(cfg, Some(&data_dir)), data_dir))
    }

    pub fn get(&self) -> SystemConfig {
        self.config.read().clone()
    }

    pub fn version(&self) -> u64 {
        self.version.load(Ordering::SeqCst)
    }

    pub fn runtime_file_path(&self) -> Option<String> {
        self.runtime_file
            .as_ref()
            .map(|p| p.to_string_lossy().to_string())
    }

    pub fn validate(cfg: &SystemConfig) -> Result<()> {
        if cfg.risk.max_order_notional_usd <= Decimal::ZERO {
            anyhow::bail!("risk.max_order_notional_usd must be > 0");
        }
        if cfg.risk.max_total_exposure_usd < cfg.risk.max_order_notional_usd {
            anyhow::bail!("risk.max_total_exposure_usd must be >= risk.max_order_notional_usd");
        }
        if cfg.risk.max_book_staleness_ms < 200 {
            anyhow::bail!("risk.max_book_staleness_ms must be >= 200 ms");
        }
        if cfg.risk.max_consecutive_failures == 0 {
            anyhow::bail!("risk.max_consecutive_failures must be >= 1");
        }
        if cfg.risk.simulated_leg_failure_rate < 0.0 || cfg.risk.simulated_leg_failure_rate > 1.0 {
            anyhow::bail!("risk.simulated_leg_failure_rate must be between 0.0 and 1.0");
        }
        if cfg.strategies.spatial.target_notional_usd <= Decimal::ZERO
            || cfg.strategies.funding.target_notional_usd <= Decimal::ZERO
            || cfg.strategies.triangular.target_notional_usd <= Decimal::ZERO
        {
            anyhow::bail!("strategy target_notional_usd values must be > 0");
        }
        Ok(())
    }

    pub fn update_with<F>(&self, persist: bool, mutator: F) -> Result<(u64, SystemConfig)>
    where
        F: FnOnce(&mut SystemConfig) -> Result<()>,
    {
        let mut candidate = self.config.read().clone();
        mutator(&mut candidate)?;
        Self::validate(&candidate)?;

        let next_ver = {
            let mut guard = self.config.write();
            *guard = candidate.clone();
            self.version.fetch_add(1, Ordering::SeqCst) + 1
        };

        if persist {
            self.persist_to_disk(&candidate)?;
        }

        Ok((next_ver, candidate))
    }

    pub fn reset_to_factory_default(&self, persist: bool) -> Result<(u64, SystemConfig)> {
        let factory = SystemConfig::default();
        let next_ver = {
            let mut guard = self.config.write();
            *guard = factory.clone();
            self.version.fetch_add(1, Ordering::SeqCst) + 1
        };
        if persist {
            self.persist_to_disk(&factory)?;
        }
        Ok((next_ver, factory))
    }

    pub fn export_toml(&self) -> Result<String> {
        let snap = self.get();
        toml::to_string_pretty(&snap).context("failed to serialize config to TOML")
    }

    pub fn import_toml(&self, raw_toml: &str, persist: bool) -> Result<(u64, SystemConfig)> {
        let parsed: SystemConfig =
            toml::from_str(raw_toml).context("invalid TOML configuration syntax")?;
        Self::validate(&parsed)?;
        let next_ver = {
            let mut guard = self.config.write();
            *guard = parsed.clone();
            self.version.fetch_add(1, Ordering::SeqCst) + 1
        };
        if persist {
            self.persist_to_disk(&parsed)?;
        }
        Ok((next_ver, parsed))
    }

    pub fn persist_current(&self) -> Result<()> {
        let snap = self.get();
        self.persist_to_disk(&snap)
    }

    fn persist_to_disk(&self, cfg: &SystemConfig) -> Result<()> {
        let Some(ref path) = self.runtime_file else {
            return Ok(());
        };
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let encoded = toml::to_string_pretty(cfg)?;
        fs::write(path, encoded)
            .with_context(|| format!("failed to persist runtime config to {}", path.display()))
    }
}

#[derive(Clone)]
pub struct AuditStore {
    entries: Arc<Mutex<VecDeque<AuditEntry>>>,
    audit_file: Option<PathBuf>,
    executions_file: Option<PathBuf>,
}

impl Default for AuditStore {
    fn default() -> Self {
        Self::new(None)
    }
}

impl AuditStore {
    pub fn new(data_dir: Option<&Path>) -> Self {
        let audit_file = data_dir.map(|d| d.join("audit_log.jsonl"));
        let executions_file = data_dir.map(|d| d.join("executions.jsonl"));
        let mut loaded = VecDeque::with_capacity(200);

        if let Some(ref path) = audit_file {
            if let Ok(raw) = fs::read_to_string(path) {
                for line in raw.lines().rev().take(200) {
                    if let Ok(entry) = serde_json::from_str::<AuditEntry>(line) {
                        loaded.push_back(entry);
                    }
                }
            }
        }

        Self {
            entries: Arc::new(Mutex::new(loaded)),
            audit_file,
            executions_file,
        }
    }

    pub fn record(
        &self,
        actor: impl Into<String>,
        category: impl Into<String>,
        action: impl Into<String>,
        summary: impl Into<String>,
        config_version: u64,
    ) -> AuditEntry {
        let entry = AuditEntry {
            id: Uuid::new_v4(),
            timestamp_ms: Utc::now().timestamp_millis(),
            actor: actor.into(),
            category: category.into(),
            action: action.into(),
            summary: summary.into(),
            config_version,
        };

        {
            let mut guard = self.entries.lock();
            if guard.len() >= 200 {
                guard.pop_back();
            }
            guard.push_front(entry.clone());
        }

        if let Some(ref path) = self.audit_file {
            if let Ok(line) = serde_json::to_string(&entry) {
                if let Err(err) = Self::append_line(path, &line) {
                    warn!(
                        "Failed to append audit entry to {}: {}",
                        path.display(),
                        err
                    );
                }
            }
        }

        entry
    }

    pub fn persist_execution(&self, report: &ExecutionReport) {
        if let Some(ref path) = self.executions_file {
            if let Ok(line) = serde_json::to_string(report) {
                let _ = Self::append_line(path, &line);
            }
        }
    }

    pub fn recent_entries(&self) -> Vec<AuditEntry> {
        self.entries.lock().iter().cloned().collect()
    }

    fn append_line(path: &Path, line: &str) -> Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut file = OpenOptions::new().create(true).append(true).open(path)?;
        writeln!(file, "{}", line)?;
        Ok(())
    }
}
