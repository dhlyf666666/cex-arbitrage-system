use std::collections::VecDeque;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use anyhow::{Context, Result};
use chrono::Utc;
use parking_lot::{Mutex, RwLock};
use rusqlite::{params, Connection};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use tracing::warn;
use uuid::Uuid;

use crate::alerts::SystemAlert;
use crate::config::SystemConfig;
use crate::positions::HedgedPosition;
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

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConfigVersionRecord {
    pub version: u64,
    pub timestamp_ms: i64,
    pub actor: String,
    pub note: String,
    pub toml_snapshot: String,
}

/// Embedded relational SQLite storage engine (`data/arbitrage.db` in WAL mode, or `:memory:` in tests).
#[derive(Clone)]
pub struct SqliteStore {
    conn: Arc<Mutex<Connection>>,
    db_path_label: String,
}

impl Default for SqliteStore {
    fn default() -> Self {
        Self::new_in_memory().expect("in-memory SQLite initialization must succeed")
    }
}

impl SqliteStore {
    pub fn new_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory()?;
        let store = Self {
            conn: Arc::new(Mutex::new(conn)),
            db_path_label: ":memory:".to_string(),
        };
        store.init_schema()?;
        Ok(store)
    }

    pub fn open(data_dir: Option<&Path>) -> Result<Self> {
        let Some(dir) = data_dir else {
            return Self::new_in_memory();
        };
        fs::create_dir_all(dir)?;
        let db_file = dir.join("arbitrage.db");
        let conn = Connection::open(&db_file)
            .with_context(|| format!("failed to open SQLite database {}", db_file.display()))?;
        let _ = conn.execute_batch("PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL;");

        let store = Self {
            conn: Arc::new(Mutex::new(conn)),
            db_path_label: db_file.to_string_lossy().to_string(),
        };
        store.init_schema()?;
        Ok(store)
    }

    pub fn db_path(&self) -> &str {
        &self.db_path_label
    }

    fn init_schema(&self) -> Result<()> {
        let guard = self.conn.lock();
        guard.execute_batch(
            "
            CREATE TABLE IF NOT EXISTS executions (
                execution_id TEXT PRIMARY KEY,
                timestamp_ms INTEGER NOT NULL,
                strategy TEXT NOT NULL,
                status TEXT NOT NULL,
                notional_usd TEXT NOT NULL,
                realized_pnl_usd TEXT NOT NULL,
                payload_json TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_exec_ts ON executions(timestamp_ms DESC);

            CREATE TABLE IF NOT EXISTS hedged_positions (
                position_id TEXT PRIMARY KEY,
                status TEXT NOT NULL,
                opened_at_ms INTEGER NOT NULL,
                payload_json TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_pos_status ON hedged_positions(status, opened_at_ms DESC);

            CREATE TABLE IF NOT EXISTS system_alerts (
                alert_id TEXT PRIMARY KEY,
                timestamp_ms INTEGER NOT NULL,
                severity TEXT NOT NULL,
                acknowledged INTEGER NOT NULL DEFAULT 0,
                payload_json TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_alerts_ts ON system_alerts(timestamp_ms DESC);

            CREATE TABLE IF NOT EXISTS audit_logs (
                id TEXT PRIMARY KEY,
                timestamp_ms INTEGER NOT NULL,
                category TEXT NOT NULL,
                config_version INTEGER NOT NULL,
                payload_json TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_audit_ts ON audit_logs(timestamp_ms DESC);

            CREATE TABLE IF NOT EXISTS config_versions (
                version INTEGER PRIMARY KEY,
                timestamp_ms INTEGER NOT NULL,
                actor TEXT NOT NULL,
                note TEXT NOT NULL,
                toml_snapshot TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS rbac_users (
                username TEXT PRIMARY KEY,
                payload_json TEXT NOT NULL
            );
            ",
        )?;
        Ok(())
    }

    pub fn insert_execution(&self, report: &ExecutionReport) -> Result<()> {
        let json_str = serde_json::to_string(report)?;
        let guard = self.conn.lock();
        guard.execute(
            "INSERT OR REPLACE INTO executions (execution_id, timestamp_ms, strategy, status, notional_usd, realized_pnl_usd, payload_json)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                report.execution_id.to_string(),
                report.timestamp_ms,
                format!("{:?}", report.strategy).to_lowercase(),
                format!("{:?}", report.status).to_lowercase(),
                report.notional_usd.to_string(),
                report.realized_pnl_usd.to_string(),
                json_str,
            ],
        )?;
        Ok(())
    }

    /// Commits a batch of write-behind WAL persistence records inside a single SQLite transaction,
    /// amortizing disk fsync overhead under high-throughput execution bursts.
    pub fn insert_wal_batch(&self, batch: &[WalPersistenceOp]) -> Result<()> {
        if batch.is_empty() {
            return Ok(());
        }
        let mut guard = self.conn.lock();
        let tx = guard.transaction()?;
        for op in batch {
            match op {
                WalPersistenceOp::Execution(report) => {
                    if let Ok(json_str) = serde_json::to_string(report) {
                        let _ = tx.execute(
                            "INSERT OR REPLACE INTO executions (execution_id, timestamp_ms, strategy, status, notional_usd, realized_pnl_usd, payload_json)
                             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                            params![
                                report.execution_id.to_string(),
                                report.timestamp_ms,
                                format!("{:?}", report.strategy).to_lowercase(),
                                format!("{:?}", report.status).to_lowercase(),
                                report.notional_usd.to_string(),
                                report.realized_pnl_usd.to_string(),
                                json_str,
                            ],
                        );
                    }
                }
                WalPersistenceOp::Audit(entry) => {
                    if let Ok(json_str) = serde_json::to_string(entry) {
                        let _ = tx.execute(
                            "INSERT OR REPLACE INTO audit_logs (id, timestamp_ms, category, config_version, payload_json)
                             VALUES (?1, ?2, ?3, ?4, ?5)",
                            params![
                                entry.id.to_string(),
                                entry.timestamp_ms,
                                entry.category,
                                entry.config_version as i64,
                                json_str
                            ],
                        );
                    }
                }
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn query_executions(
        &self,
        strategy_filter: Option<&str>,
        status_filter: Option<&str>,
        limit: usize,
    ) -> Result<Vec<ExecutionReport>> {
        let guard = self.conn.lock();
        let mut stmt = guard.prepare(
            "SELECT payload_json FROM executions
             WHERE (?1 IS NULL OR strategy = ?1)
               AND (?2 IS NULL OR status = ?2)
             ORDER BY timestamp_ms DESC
             LIMIT ?3",
        )?;
        let rows = stmt.query_map(
            params![strategy_filter, status_filter, limit as i64],
            |row| row.get::<_, String>(0),
        )?;

        let mut out = Vec::new();
        for r in rows.flatten() {
            if let Ok(parsed) = serde_json::from_str::<ExecutionReport>(&r) {
                out.push(parsed);
            }
        }
        Ok(out)
    }

    pub fn upsert_position(&self, pos: &HedgedPosition) -> Result<()> {
        let json_str = serde_json::to_string(pos)?;
        let status_str = match pos.status {
            crate::positions::PositionStatus::Open => "open",
            crate::positions::PositionStatus::Closed => "closed",
        };
        let guard = self.conn.lock();
        guard.execute(
            "INSERT OR REPLACE INTO hedged_positions (position_id, status, opened_at_ms, payload_json)
             VALUES (?1, ?2, ?3, ?4)",
            params![pos.id.to_string(), status_str, pos.opened_at_ms, json_str],
        )?;
        Ok(())
    }

    pub fn load_positions(&self, limit: usize) -> Result<Vec<HedgedPosition>> {
        let guard = self.conn.lock();
        let mut stmt = guard.prepare(
            "SELECT payload_json FROM hedged_positions ORDER BY opened_at_ms DESC LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![limit as i64], |row| row.get::<_, String>(0))?;
        let mut out = Vec::new();
        for r in rows.flatten() {
            if let Ok(pos) = serde_json::from_str::<HedgedPosition>(&r) {
                out.push(pos);
            }
        }
        Ok(out)
    }

    pub fn insert_alert(&self, alert: &SystemAlert) -> Result<()> {
        let json_str = serde_json::to_string(alert)?;
        let guard = self.conn.lock();
        guard.execute(
            "INSERT OR REPLACE INTO system_alerts (alert_id, timestamp_ms, severity, acknowledged, payload_json)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                alert.id.to_string(),
                alert.timestamp_ms,
                alert.severity.as_str(),
                if alert.acknowledged { 1 } else { 0 },
                json_str
            ],
        )?;
        Ok(())
    }

    pub fn acknowledge_all_alerts(&self) -> Result<()> {
        let guard = self.conn.lock();
        let mut stmt = guard
            .prepare("SELECT alert_id, payload_json FROM system_alerts WHERE acknowledged = 0")?;
        let pending: Vec<(String, String)> = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .flatten()
            .collect();
        drop(stmt);

        for (id, raw) in pending {
            if let Ok(mut parsed) = serde_json::from_str::<SystemAlert>(&raw) {
                parsed.acknowledged = true;
                if let Ok(updated_json) = serde_json::to_string(&parsed) {
                    let _ = guard.execute(
                        "UPDATE system_alerts SET acknowledged = 1, payload_json = ?1 WHERE alert_id = ?2",
                        params![updated_json, id],
                    );
                }
            }
        }
        Ok(())
    }

    pub fn load_recent_alerts(&self, limit: usize) -> Result<Vec<SystemAlert>> {
        let guard = self.conn.lock();
        let mut stmt = guard.prepare(
            "SELECT payload_json FROM system_alerts ORDER BY timestamp_ms DESC LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![limit as i64], |r| r.get::<_, String>(0))?;
        let mut out = Vec::new();
        for r in rows.flatten() {
            if let Ok(a) = serde_json::from_str::<SystemAlert>(&r) {
                out.push(a);
            }
        }
        Ok(out)
    }

    pub fn insert_audit(&self, entry: &AuditEntry) -> Result<()> {
        let json_str = serde_json::to_string(entry)?;
        let guard = self.conn.lock();
        guard.execute(
            "INSERT OR REPLACE INTO audit_logs (id, timestamp_ms, category, config_version, payload_json)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                entry.id.to_string(),
                entry.timestamp_ms,
                entry.category,
                entry.config_version as i64,
                json_str
            ],
        )?;
        Ok(())
    }

    pub fn load_recent_audits(&self, limit: usize) -> Result<Vec<AuditEntry>> {
        let guard = self.conn.lock();
        let mut stmt = guard
            .prepare("SELECT payload_json FROM audit_logs ORDER BY timestamp_ms DESC LIMIT ?1")?;
        let rows = stmt.query_map(params![limit as i64], |r| r.get::<_, String>(0))?;
        let mut out = Vec::new();
        for r in rows.flatten() {
            if let Ok(entry) = serde_json::from_str::<AuditEntry>(&r) {
                out.push(entry);
            }
        }
        Ok(out)
    }

    pub fn insert_config_version(&self, rec: &ConfigVersionRecord) -> Result<()> {
        let guard = self.conn.lock();
        guard.execute(
            "INSERT OR REPLACE INTO config_versions (version, timestamp_ms, actor, note, toml_snapshot)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                rec.version as i64,
                rec.timestamp_ms,
                rec.actor,
                rec.note,
                rec.toml_snapshot
            ],
        )?;
        Ok(())
    }

    pub fn load_config_versions(&self, limit: usize) -> Result<Vec<ConfigVersionRecord>> {
        let guard = self.conn.lock();
        let mut stmt = guard.prepare(
            "SELECT version, timestamp_ms, actor, note, toml_snapshot
             FROM config_versions ORDER BY version DESC LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![limit as i64], |r| {
            Ok(ConfigVersionRecord {
                version: r.get::<_, i64>(0)? as u64,
                timestamp_ms: r.get::<_, i64>(1)?,
                actor: r.get::<_, String>(2)?,
                note: r.get::<_, String>(3)?,
                toml_snapshot: r.get::<_, String>(4)?,
            })
        })?;
        Ok(rows.flatten().collect())
    }

    pub fn upsert_rbac_user_json(&self, username: &str, payload_json: &str) -> Result<()> {
        let guard = self.conn.lock();
        guard.execute(
            "INSERT OR REPLACE INTO rbac_users (username, payload_json) VALUES (?1, ?2)",
            params![username, payload_json],
        )?;
        Ok(())
    }

    pub fn delete_rbac_user(&self, username: &str) -> Result<bool> {
        let guard = self.conn.lock();
        let rows = guard.execute(
            "DELETE FROM rbac_users WHERE username = ?1",
            params![username],
        )?;
        Ok(rows > 0)
    }

    pub fn load_rbac_users_json(&self) -> Result<Vec<String>> {
        let guard = self.conn.lock();
        let mut stmt =
            guard.prepare("SELECT payload_json FROM rbac_users ORDER BY username ASC")?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        Ok(rows.flatten().collect())
    }
}

#[derive(Clone)]
pub struct ConfigManager {
    config: Arc<RwLock<SystemConfig>>,
    version: Arc<AtomicU64>,
    runtime_file: Option<PathBuf>,
    history: Arc<RwLock<VecDeque<ConfigVersionRecord>>>,
    db: Option<SqliteStore>,
}

impl ConfigManager {
    pub fn new(initial: SystemConfig, data_dir: Option<&Path>) -> Self {
        let runtime_file = data_dir.map(|dir| dir.join("runtime_config.toml"));
        let toml_snap = toml::to_string_pretty(&initial).unwrap_or_default();
        let mut hist = VecDeque::with_capacity(64);
        hist.push_front(ConfigVersionRecord {
            version: 1,
            timestamp_ms: Utc::now().timestamp_millis(),
            actor: "system".to_string(),
            note: "Initial system configuration loaded".to_string(),
            toml_snapshot: toml_snap,
        });
        Self {
            config: Arc::new(RwLock::new(initial)),
            version: Arc::new(AtomicU64::new(1)),
            runtime_file,
            history: Arc::new(RwLock::new(hist)),
            db: None,
        }
    }

    pub fn attach_sqlite(&mut self, db: SqliteStore) {
        if let Ok(loaded) = db.load_config_versions(64) {
            if !loaded.is_empty() {
                let max_v = loaded.iter().map(|r| r.version).max().unwrap_or(1);
                self.version.store(max_v, Ordering::SeqCst);
                let mut h = self.history.write();
                h.clear();
                for rec in loaded {
                    h.push_back(rec);
                }
            } else if let Some(first) = self.history.read().front() {
                let _ = db.insert_config_version(first);
            }
        }
        self.db = Some(db);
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

    pub fn list_versions(&self) -> Vec<ConfigVersionRecord> {
        self.history.read().iter().cloned().collect()
    }

    fn record_snapshot(&self, ver: u64, actor: &str, note: &str, cfg: &SystemConfig) {
        let snap = toml::to_string_pretty(cfg).unwrap_or_default();
        let rec = ConfigVersionRecord {
            version: ver,
            timestamp_ms: Utc::now().timestamp_millis(),
            actor: actor.to_string(),
            note: note.to_string(),
            toml_snapshot: snap,
        };
        {
            let mut h = self.history.write();
            if h.len() >= 64 {
                h.pop_back();
            }
            h.push_front(rec.clone());
        }
        if let Some(ref db) = self.db {
            let _ = db.insert_config_version(&rec);
        }
    }

    pub fn validate(cfg: &SystemConfig) -> Result<()> {
        if cfg.risk.max_order_notional_usd <= Decimal::ZERO {
            anyhow::bail!("risk.max_order_notional_usd must be > 0");
        }
        if cfg.risk.max_total_exposure_usd < cfg.risk.max_order_notional_usd {
            anyhow::bail!("risk.max_total_exposure_usd must be >= risk.max_order_notional_usd");
        }
        if cfg.risk.max_daily_drawdown_usd <= Decimal::ZERO {
            anyhow::bail!("risk.max_daily_drawdown_usd must be > 0");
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

    pub fn update_with_note<F>(
        &self,
        persist: bool,
        actor: &str,
        note: &str,
        mutator: F,
    ) -> Result<(u64, SystemConfig)>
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

        self.record_snapshot(next_ver, actor, note, &candidate);

        if persist {
            self.persist_to_disk(&candidate)?;
        }

        Ok((next_ver, candidate))
    }

    pub fn update_with<F>(&self, persist: bool, mutator: F) -> Result<(u64, SystemConfig)>
    where
        F: FnOnce(&mut SystemConfig) -> Result<()>,
    {
        self.update_with_note(persist, "operator", "Runtime parameter hot-update", mutator)
    }

    pub fn reset_to_factory_default(&self, persist: bool) -> Result<(u64, SystemConfig)> {
        let factory = SystemConfig::default();
        let next_ver = {
            let mut guard = self.config.write();
            *guard = factory.clone();
            self.version.fetch_add(1, Ordering::SeqCst) + 1
        };
        self.record_snapshot(next_ver, "operator", "Restored factory defaults", &factory);
        if persist {
            self.persist_to_disk(&factory)?;
        }
        Ok((next_ver, factory))
    }

    pub fn rollback_to_version(
        &self,
        target_version: u64,
        actor: &str,
        persist: bool,
    ) -> Result<(u64, SystemConfig)> {
        let target_toml = self
            .history
            .read()
            .iter()
            .find(|r| r.version == target_version)
            .map(|r| r.toml_snapshot.clone())
            .ok_or_else(|| {
                anyhow::anyhow!("Configuration version v{} not found", target_version)
            })?;

        let parsed: SystemConfig =
            toml::from_str(&target_toml).context("failed to parse historical TOML snapshot")?;
        Self::validate(&parsed)?;

        let next_ver = {
            let mut guard = self.config.write();
            *guard = parsed.clone();
            self.version.fetch_add(1, Ordering::SeqCst) + 1
        };
        let note = format!("Rolled back configuration to v{}", target_version);
        self.record_snapshot(next_ver, actor, &note, &parsed);
        if persist {
            self.persist_to_disk(&parsed)?;
        }
        Ok((next_ver, parsed))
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
        self.record_snapshot(next_ver, "operator", "Imported full TOML snapshot", &parsed);
        if persist {
            self.persist_to_disk(&parsed)?;
        }
        Ok((next_ver, parsed))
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

#[derive(Debug, Clone)]
pub enum WalPersistenceOp {
    Execution(Box<ExecutionReport>),
    Audit(AuditEntry),
}

#[derive(Clone)]
pub struct AuditStore {
    entries: Arc<Mutex<VecDeque<AuditEntry>>>,
    db: SqliteStore,
    async_wal: Arc<RwLock<Option<arb_runtime::AsyncBatchWriter<WalPersistenceOp>>>>,
}

impl Default for AuditStore {
    fn default() -> Self {
        Self::new_with_db(SqliteStore::default())
    }
}

impl AuditStore {
    pub fn new_with_db(db: SqliteStore) -> Self {
        let initial = db.load_recent_audits(200).unwrap_or_default();
        let mut loaded = VecDeque::with_capacity(200);
        for item in initial {
            loaded.push_back(item);
        }
        Self {
            entries: Arc::new(Mutex::new(loaded)),
            db,
            async_wal: Arc::new(RwLock::new(None)),
        }
    }

    /// Launches the background write-behind WAL batcher (`spawn_blocking` batched SQLite commits)
    /// so hot trading shards never block on synchronous disk `fsync`.
    pub fn start_async_wal_pipeline(
        &self,
        capacity: usize,
        max_batch_size: usize,
        flush_interval_ms: u64,
    ) -> arb_runtime::AsyncWalTelemetry {
        let db_bg = self.db.clone();
        let writer = arb_runtime::AsyncBatchWriter::spawn(
            capacity,
            max_batch_size,
            flush_interval_ms,
            move |batch| {
                if let Err(err) = db_bg.insert_wal_batch(&batch) {
                    warn!("Async WAL batch commit error: {}", err);
                }
            },
        );
        let tel = writer.telemetry().clone();
        *self.async_wal.write() = Some(writer);
        tel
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

        let writer_opt = self.async_wal.read().clone();
        if let Some(writer) = writer_opt {
            if let Err(WalPersistenceOp::Audit(fallback)) =
                writer.try_enqueue(WalPersistenceOp::Audit(entry.clone()))
            {
                let _ = self.db.insert_audit(&fallback);
            }
        } else if let Err(err) = self.db.insert_audit(&entry) {
            warn!("Failed to persist audit log to SQLite: {}", err);
        }

        entry
    }

    pub fn persist_execution(&self, report: &ExecutionReport) {
        let writer_opt = self.async_wal.read().clone();
        if let Some(writer) = writer_opt {
            if let Err(WalPersistenceOp::Execution(fallback)) =
                writer.try_enqueue(WalPersistenceOp::Execution(Box::new(report.clone())))
            {
                let _ = self.db.insert_execution(&fallback);
            }
        } else if let Err(err) = self.db.insert_execution(report) {
            warn!("Failed to persist execution to SQLite: {}", err);
        }
    }

    pub fn recent_entries(&self) -> Vec<AuditEntry> {
        self.entries.lock().iter().cloned().collect()
    }
}
