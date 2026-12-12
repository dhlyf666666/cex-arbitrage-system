pub mod cloud_sql;

use std::collections::VecDeque;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Instant;

use anyhow::{Context, Result};
use chrono::Utc;
use parking_lot::{Mutex, RwLock};
use rusqlite::{params, Connection};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use tracing::{info, warn};
use uuid::Uuid;

use crate::alerts::SystemAlert;
use crate::config::{mask_database_url, DatabaseConfig, DatabaseDriver, SystemConfig};
use crate::persistence::cloud_sql::{CloudSqlPool, DatabaseTableCounts};
use crate::positions::HedgedPosition;
use crate::types::{ArbitrageOpportunity, ExecutionReport};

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

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DatabaseStatusSnapshot {
    pub configured_driver: DatabaseDriver,
    pub active_driver: DatabaseDriver,
    pub connected: bool,
    pub using_sqlite_fallback: bool,
    pub endpoint_masked: String,
    pub max_connections: u32,
    pub fallback_to_sqlite: bool,
    pub ping_ms: u64,
    pub server_version: String,
    pub status_note: String,
    pub counts: DatabaseTableCounts,
}

struct LocalSqliteBackend {
    conn: Mutex<Connection>,
    db_path_label: String,
}

impl LocalSqliteBackend {
    fn new_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory()?;
        let store = Self {
            conn: Mutex::new(conn),
            db_path_label: ":memory:".to_string(),
        };
        store.init_schema()?;
        Ok(store)
    }

    fn open_path(data_dir: Option<&Path>) -> Result<Self> {
        let Some(dir) = data_dir else {
            return Self::new_in_memory();
        };
        fs::create_dir_all(dir)?;
        let db_file = dir.join("arbitrage.db");
        let conn = Connection::open(&db_file)
            .with_context(|| format!("failed to open SQLite database {}", db_file.display()))?;
        let _ = conn.execute_batch("PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL;");

        let store = Self {
            conn: Mutex::new(conn),
            db_path_label: db_file.to_string_lossy().to_string(),
        };
        store.init_schema()?;
        Ok(store)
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

            CREATE TABLE IF NOT EXISTS exchange_accounts (
                account_id TEXT PRIMARY KEY,
                exchange TEXT NOT NULL,
                updated_at_ms INTEGER NOT NULL,
                payload_json TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS routing_rules (
                symbol TEXT PRIMARY KEY,
                enabled INTEGER NOT NULL DEFAULT 1,
                updated_at_ms INTEGER NOT NULL,
                payload_json TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS strategy_instances (
                instance_id TEXT PRIMARY KEY,
                archetype TEXT NOT NULL,
                updated_at_ms INTEGER NOT NULL,
                payload_json TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS exchange_catalog_snapshots (
                exchange TEXT PRIMARY KEY,
                updated_at_ms INTEGER NOT NULL,
                payload_json TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS exchange_ledger_snapshots (
                account_id TEXT PRIMARY KEY,
                exchange TEXT NOT NULL,
                updated_at_ms INTEGER NOT NULL,
                payload_json TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS detected_opportunities (
                opportunity_id TEXT PRIMARY KEY,
                detected_at_ms INTEGER NOT NULL,
                strategy TEXT NOT NULL,
                route_key TEXT NOT NULL,
                net_edge_bps TEXT NOT NULL,
                payload_json TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_opp_ts ON detected_opportunities(detected_at_ms DESC);
            ",
        )?;
        Ok(())
    }

    fn ping_and_version(&self) -> Result<(u64, String)> {
        let started = Instant::now();
        let guard = self.conn.lock();
        let ver: String = guard
            .query_row("SELECT sqlite_version()", [], |r| r.get(0))
            .unwrap_or_else(|_| "3.x".to_string());
        let rtt_ms = started.elapsed().as_millis() as u64;
        Ok((rtt_ms, format!("SQLite {} (WAL)", ver)))
    }

    fn table_counts(&self) -> Result<DatabaseTableCounts> {
        let guard = self.conn.lock();
        let count_of = |tbl: &str| -> u64 {
            guard
                .query_row(&format!("SELECT COUNT(*) FROM {}", tbl), [], |r| {
                    r.get::<_, i64>(0)
                })
                .unwrap_or(0)
                .max(0) as u64
        };
        Ok(DatabaseTableCounts {
            rbac_users: count_of("rbac_users"),
            exchange_accounts: count_of("exchange_accounts"),
            routing_rules: count_of("routing_rules"),
            strategy_instances: count_of("strategy_instances"),
            config_versions: count_of("config_versions"),
            executions: count_of("executions"),
            audit_logs: count_of("audit_logs"),
            opportunities: count_of("detected_opportunities"),
        })
    }
}

enum StorageBackend {
    Cloud(Arc<CloudSqlPool>),
    Sqlite {
        inner: Arc<LocalSqliteBackend>,
        is_fallback: bool,
        fallback_reason: String,
    },
}

/// 多引擎关系型持久化层，根据启动环境变量选择 PostgreSQL、MySQL 或默认退化为本地嵌入式 SQLite WAL。
#[derive(Clone)]
pub struct RelationalStore {
    backend: Arc<RwLock<StorageBackend>>,
}

/// Backward-compatible type alias for existing callers and tests.
pub type SqliteStore = RelationalStore;

impl Default for RelationalStore {
    fn default() -> Self {
        Self::new_in_memory().expect("in-memory SQLite initialization must succeed")
    }
}

impl RelationalStore {
    pub fn new_in_memory() -> Result<Self> {
        let sq = LocalSqliteBackend::new_in_memory()?;
        Ok(Self {
            backend: Arc::new(RwLock::new(StorageBackend::Sqlite {
                inner: Arc::new(sq),
                is_fallback: false,
                fallback_reason: String::new(),
            })),
        })
    }

    pub fn open(data_dir: Option<&Path>) -> Result<Self> {
        let sq = LocalSqliteBackend::open_path(data_dir)?;
        Ok(Self {
            backend: Arc::new(RwLock::new(StorageBackend::Sqlite {
                inner: Arc::new(sq),
                is_fallback: false,
                fallback_reason: String::new(),
            })),
        })
    }

    /// 根据启动数据库配置初始化持久化存储引擎（未指定环境变量时默认使用本地 SQLite WAL）。
    pub fn open_from_config(db_cfg: &DatabaseConfig, data_dir: Option<&Path>) -> Result<Self> {
        let backend = Self::build_backend(db_cfg, data_dir)?;
        Ok(Self {
            backend: Arc::new(RwLock::new(backend)),
        })
    }

    fn build_backend(db_cfg: &DatabaseConfig, data_dir: Option<&Path>) -> Result<StorageBackend> {
        let effective = db_cfg.effective_driver();
        let trimmed_url = db_cfg.url.trim();

        match effective {
            DatabaseDriver::Sqlite => {
                let custom_dir = if let Some(rest) = trimmed_url.strip_prefix("sqlite://") {
                    Path::new(rest).parent().or(data_dir)
                } else {
                    data_dir
                };
                let sq = LocalSqliteBackend::open_path(custom_dir)?;
                info!(
                    "Persistence engine active: Embedded SQLite WAL ({})",
                    sq.db_path_label
                );
                Ok(StorageBackend::Sqlite {
                    inner: Arc::new(sq),
                    is_fallback: false,
                    fallback_reason: String::new(),
                })
            }
            DatabaseDriver::Postgres | DatabaseDriver::Mysql => {
                if trimmed_url.is_empty() {
                    if db_cfg.fallback_to_sqlite {
                        let sq = LocalSqliteBackend::open_path(data_dir)?;
                        let note = format!(
                            "Configured default driver '{}' has empty URL (fallback_to_sqlite=true) -> running on local SQLite ({})",
                            effective.as_str(),
                            sq.db_path_label
                        );
                        info!("{}", note);
                        return Ok(StorageBackend::Sqlite {
                            inner: Arc::new(sq),
                            is_fallback: true,
                            fallback_reason:
                                "URL not configured yet; using local SQLite WAL fallback"
                                    .to_string(),
                        });
                    }
                    anyhow::bail!(
                        "Database driver '{}' requires a non-empty [database].url or DATABASE_URL when fallback_to_sqlite=false",
                        effective.as_str()
                    );
                }

                match CloudSqlPool::connect(db_cfg) {
                    Ok(pool) => {
                        info!(
                            "Connected to cloud {} database ({}, pool_max={})",
                            effective.as_str().to_uppercase(),
                            pool.masked_endpoint(),
                            pool.max_connections()
                        );
                        Ok(StorageBackend::Cloud(Arc::new(pool)))
                    }
                    Err(err) => {
                        if db_cfg.fallback_to_sqlite {
                            warn!(
                                "Cloud {} database unreachable ({:#}); falling back to local SQLite WAL!",
                                effective.as_str(),
                                err
                            );
                            let sq = LocalSqliteBackend::open_path(data_dir)?;
                            Ok(StorageBackend::Sqlite {
                                inner: Arc::new(sq),
                                is_fallback: true,
                                fallback_reason: format!(
                                    "Cloud connect failed ({}); fallback active",
                                    err
                                ),
                            })
                        } else {
                            Err(err)
                        }
                    }
                }
            }
        }
    }

    pub fn active_driver(&self) -> DatabaseDriver {
        match &*self.backend.read() {
            StorageBackend::Cloud(pool) => pool.driver(),
            StorageBackend::Sqlite { .. } => DatabaseDriver::Sqlite,
        }
    }

    pub fn db_path(&self) -> String {
        match &*self.backend.read() {
            StorageBackend::Cloud(pool) => pool.masked_endpoint().to_string(),
            StorageBackend::Sqlite { inner, .. } => inner.db_path_label.clone(),
        }
    }

    /// 返回零远程 SQL 阻塞的内存态存储引擎摘要，用于 `/api/admin/config` 快速响应。
    pub fn lightweight_status_snapshot(
        &self,
        configured: &DatabaseConfig,
    ) -> DatabaseStatusSnapshot {
        let guard = self.backend.read();
        match &*guard {
            StorageBackend::Cloud(pool) => DatabaseStatusSnapshot {
                configured_driver: configured.driver,
                active_driver: pool.driver(),
                connected: true,
                using_sqlite_fallback: false,
                endpoint_masked: pool.masked_endpoint().to_string(),
                max_connections: pool.max_connections(),
                fallback_to_sqlite: configured.fallback_to_sqlite,
                ping_ms: 0,
                server_version: pool.driver().as_str().to_uppercase(),
                status_note: format!(
                    "Managed via environment ({})",
                    pool.driver().as_str().to_uppercase()
                ),
                counts: DatabaseTableCounts::default(),
            },
            StorageBackend::Sqlite {
                inner,
                is_fallback,
                fallback_reason,
            } => DatabaseStatusSnapshot {
                configured_driver: configured.driver,
                active_driver: DatabaseDriver::Sqlite,
                connected: true,
                using_sqlite_fallback: *is_fallback,
                endpoint_masked: inner.db_path_label.clone(),
                max_connections: configured.max_connections,
                fallback_to_sqlite: configured.fallback_to_sqlite,
                ping_ms: 0,
                server_version: "SQLite 3.x (WAL)".to_string(),
                status_note: if *is_fallback {
                    fallback_reason.clone()
                } else {
                    format!("Embedded SQLite WAL ({})", inner.db_path_label)
                },
                counts: DatabaseTableCounts::default(),
            },
        }
    }

    pub fn status_snapshot(&self, configured: &DatabaseConfig) -> DatabaseStatusSnapshot {
        let guard = self.backend.read();
        match &*guard {
            StorageBackend::Cloud(pool) => {
                let (connected, ping_ms, server_version, status_note) =
                    match pool.ping_and_version() {
                        Ok((ms, ver)) => (
                            true,
                            ms,
                            ver,
                            format!(
                                "Active Cloud {} Pool ({} ms RTT)",
                                pool.driver().as_str().to_uppercase(),
                                ms
                            ),
                        ),
                        Err(e) => (
                            false,
                            0,
                            String::new(),
                            format!("Connection degraded: {}", e),
                        ),
                    };
                let counts = pool.table_counts().unwrap_or_default();
                DatabaseStatusSnapshot {
                    configured_driver: configured.driver,
                    active_driver: pool.driver(),
                    connected,
                    using_sqlite_fallback: false,
                    endpoint_masked: pool.masked_endpoint().to_string(),
                    max_connections: pool.max_connections(),
                    fallback_to_sqlite: configured.fallback_to_sqlite,
                    ping_ms,
                    server_version,
                    status_note,
                    counts,
                }
            }
            StorageBackend::Sqlite {
                inner,
                is_fallback,
                fallback_reason,
            } => {
                let (ping_ms, server_version) = inner
                    .ping_and_version()
                    .unwrap_or((0, "SQLite 3.x (WAL)".to_string()));
                let counts = inner.table_counts().unwrap_or_default();
                let note = if *is_fallback {
                    fallback_reason.clone()
                } else {
                    format!("Embedded SQLite WAL ({})", inner.db_path_label)
                };
                DatabaseStatusSnapshot {
                    configured_driver: configured.driver,
                    active_driver: DatabaseDriver::Sqlite,
                    connected: true,
                    using_sqlite_fallback: *is_fallback,
                    endpoint_masked: if configured.url.trim().is_empty() {
                        inner.db_path_label.clone()
                    } else {
                        mask_database_url(&configured.url)
                    },
                    max_connections: configured.max_connections,
                    fallback_to_sqlite: configured.fallback_to_sqlite,
                    ping_ms,
                    server_version,
                    status_note: note,
                    counts,
                }
            }
        }
    }

    fn clone_active(&self) -> Result<Arc<CloudSqlPool>, Arc<LocalSqliteBackend>> {
        match &*self.backend.read() {
            StorageBackend::Cloud(pool) => Ok(Arc::clone(pool)),
            StorageBackend::Sqlite { inner, .. } => Err(Arc::clone(inner)),
        }
    }

    pub fn insert_execution(&self, report: &ExecutionReport) -> Result<()> {
        match self.clone_active() {
            Ok(pool) => pool.insert_execution(report),
            Err(sq) => {
                let json_str = serde_json::to_string(report)?;
                let guard = sq.conn.lock();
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
        }
    }

    /// Commits a batch of write-behind WAL persistence records inside a single SQL transaction
    /// (PostgreSQL, MySQL/TiDB, or SQLite), keeping trading latency at `0.00 ms`.
    pub fn insert_wal_batch(&self, batch: &[WalPersistenceOp]) -> Result<()> {
        if batch.is_empty() {
            return Ok(());
        }
        match self.clone_active() {
            Ok(pool) => pool.insert_wal_batch(batch),
            Err(sq) => {
                let mut guard = sq.conn.lock();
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
                        WalPersistenceOp::Opportunity(opp) => {
                            if let Ok(json_str) = serde_json::to_string(opp) {
                                let _ = tx.execute(
                                    "INSERT OR REPLACE INTO detected_opportunities (opportunity_id, detected_at_ms, strategy, route_key, net_edge_bps, payload_json)
                                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                                    params![
                                        opp.id.to_string(),
                                        opp.detected_at_ms,
                                        format!("{:?}", opp.strategy).to_lowercase(),
                                        opp.route_key,
                                        opp.net_edge_bps.to_string(),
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
        }
    }

    pub fn query_executions(
        &self,
        strategy_filter: Option<&str>,
        status_filter: Option<&str>,
        limit: usize,
    ) -> Result<Vec<ExecutionReport>> {
        let strat_norm = strategy_filter.map(str::to_lowercase);
        let status_norm = status_filter.map(str::to_lowercase);
        match self.clone_active() {
            Ok(pool) => pool.query_executions(strat_norm.as_deref(), status_norm.as_deref(), limit),
            Err(sq) => {
                let guard = sq.conn.lock();
                let mut stmt = guard.prepare(
                    "SELECT payload_json FROM executions
                     WHERE (?1 IS NULL OR strategy = ?1)
                       AND (?2 IS NULL OR status = ?2)
                     ORDER BY timestamp_ms DESC
                     LIMIT ?3",
                )?;
                let rows = stmt.query_map(
                    params![strat_norm.as_deref(), status_norm.as_deref(), limit as i64],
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
        }
    }

    pub fn upsert_position(&self, pos: &HedgedPosition) -> Result<()> {
        match self.clone_active() {
            Ok(pool) => pool.upsert_position(pos),
            Err(sq) => {
                let json_str = serde_json::to_string(pos)?;
                let status_str = match pos.status {
                    crate::positions::PositionStatus::Open => "open",
                    crate::positions::PositionStatus::Closed => "closed",
                };
                let guard = sq.conn.lock();
                guard.execute(
                    "INSERT OR REPLACE INTO hedged_positions (position_id, status, opened_at_ms, payload_json)
                     VALUES (?1, ?2, ?3, ?4)",
                    params![pos.id.to_string(), status_str, pos.opened_at_ms, json_str],
                )?;
                Ok(())
            }
        }
    }

    pub fn load_positions(&self, limit: usize) -> Result<Vec<HedgedPosition>> {
        match self.clone_active() {
            Ok(pool) => pool.load_positions(limit),
            Err(sq) => {
                let guard = sq.conn.lock();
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
        }
    }

    pub fn insert_alert(&self, alert: &SystemAlert) -> Result<()> {
        match self.clone_active() {
            Ok(pool) => pool.insert_alert(alert),
            Err(sq) => {
                let json_str = serde_json::to_string(alert)?;
                let guard = sq.conn.lock();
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
        }
    }

    pub fn acknowledge_all_alerts(&self) -> Result<()> {
        match self.clone_active() {
            Ok(pool) => pool.acknowledge_all_alerts(),
            Err(sq) => {
                let guard = sq.conn.lock();
                let mut stmt = guard.prepare(
                    "SELECT alert_id, payload_json FROM system_alerts WHERE acknowledged = 0",
                )?;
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
        }
    }

    pub fn load_recent_alerts(&self, limit: usize) -> Result<Vec<SystemAlert>> {
        match self.clone_active() {
            Ok(pool) => pool.load_recent_alerts(limit),
            Err(sq) => {
                let guard = sq.conn.lock();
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
        }
    }

    pub fn insert_audit(&self, entry: &AuditEntry) -> Result<()> {
        match self.clone_active() {
            Ok(pool) => pool.insert_audit(entry),
            Err(sq) => {
                let json_str = serde_json::to_string(entry)?;
                let guard = sq.conn.lock();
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
        }
    }

    pub fn load_recent_audits(&self, limit: usize) -> Result<Vec<AuditEntry>> {
        match self.clone_active() {
            Ok(pool) => pool.load_recent_audits(limit),
            Err(sq) => {
                let guard = sq.conn.lock();
                let mut stmt = guard.prepare(
                    "SELECT payload_json FROM audit_logs ORDER BY timestamp_ms DESC LIMIT ?1",
                )?;
                let rows = stmt.query_map(params![limit as i64], |r| r.get::<_, String>(0))?;
                let mut out = Vec::new();
                for r in rows.flatten() {
                    if let Ok(entry) = serde_json::from_str::<AuditEntry>(&r) {
                        out.push(entry);
                    }
                }
                Ok(out)
            }
        }
    }

    pub fn insert_config_version(&self, rec: &ConfigVersionRecord) -> Result<()> {
        match self.clone_active() {
            Ok(pool) => pool.insert_config_version(rec),
            Err(sq) => {
                let guard = sq.conn.lock();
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
        }
    }

    pub fn load_config_versions(&self, limit: usize) -> Result<Vec<ConfigVersionRecord>> {
        match self.clone_active() {
            Ok(pool) => pool.load_config_versions(limit),
            Err(sq) => {
                let guard = sq.conn.lock();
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
        }
    }

    pub fn upsert_rbac_user_json(&self, username: &str, payload_json: &str) -> Result<()> {
        match self.clone_active() {
            Ok(pool) => pool.upsert_rbac_user_json(username, payload_json),
            Err(sq) => {
                let guard = sq.conn.lock();
                guard.execute(
                    "INSERT OR REPLACE INTO rbac_users (username, payload_json) VALUES (?1, ?2)",
                    params![username, payload_json],
                )?;
                Ok(())
            }
        }
    }

    pub fn delete_rbac_user(&self, username: &str) -> Result<bool> {
        match self.clone_active() {
            Ok(pool) => pool.delete_rbac_user(username),
            Err(sq) => {
                let guard = sq.conn.lock();
                let rows = guard.execute(
                    "DELETE FROM rbac_users WHERE username = ?1",
                    params![username],
                )?;
                Ok(rows > 0)
            }
        }
    }

    pub fn load_rbac_users_json(&self) -> Result<Vec<String>> {
        match self.clone_active() {
            Ok(pool) => pool.load_rbac_users_json(),
            Err(sq) => {
                let guard = sq.conn.lock();
                let mut stmt =
                    guard.prepare("SELECT payload_json FROM rbac_users ORDER BY username ASC")?;
                let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
                Ok(rows.flatten().collect())
            }
        }
    }

    pub fn upsert_account_json(
        &self,
        account_id: &str,
        exchange: &str,
        updated_at_ms: i64,
        payload_json: &str,
    ) -> Result<()> {
        match self.clone_active() {
            Ok(pool) => pool.upsert_account_json(account_id, exchange, updated_at_ms, payload_json),
            Err(sq) => {
                let guard = sq.conn.lock();
                guard.execute(
                    "INSERT OR REPLACE INTO exchange_accounts (account_id, exchange, updated_at_ms, payload_json)
                     VALUES (?1, ?2, ?3, ?4)",
                    params![account_id, exchange, updated_at_ms, payload_json],
                )?;
                Ok(())
            }
        }
    }

    pub fn delete_account(&self, account_id: &str) -> Result<bool> {
        match self.clone_active() {
            Ok(pool) => pool.delete_account(account_id),
            Err(sq) => {
                let guard = sq.conn.lock();
                let rows = guard.execute(
                    "DELETE FROM exchange_accounts WHERE account_id = ?1",
                    params![account_id],
                )?;
                Ok(rows > 0)
            }
        }
    }

    pub fn load_accounts_json(&self) -> Result<Vec<String>> {
        match self.clone_active() {
            Ok(pool) => pool.load_accounts_json(),
            Err(sq) => {
                let guard = sq.conn.lock();
                let mut stmt = guard.prepare(
                    "SELECT payload_json FROM exchange_accounts ORDER BY account_id ASC",
                )?;
                let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
                Ok(rows.flatten().collect())
            }
        }
    }

    /// 持久化单个交易所最新同步的全量币对精度与币种充提目录快照（支持 PostgreSQL / MySQL / SQLite）。
    pub fn upsert_catalog_snapshot_json(
        &self,
        exchange: &str,
        updated_at_ms: i64,
        payload_json: &str,
    ) -> Result<()> {
        match self.clone_active() {
            Ok(pool) => pool.upsert_catalog_snapshot_json(exchange, updated_at_ms, payload_json),
            Err(sq) => {
                let guard = sq.conn.lock();
                guard.execute(
                    "INSERT OR REPLACE INTO exchange_catalog_snapshots (exchange, updated_at_ms, payload_json)
                     VALUES (?1, ?2, ?3)",
                    params![exchange, updated_at_ms, payload_json],
                )?;
                Ok(())
            }
        }
    }

    /// 加载所有交易所已持久化的币对与币种目录快照 JSON 列表。
    pub fn load_catalog_snapshots_json(&self) -> Result<Vec<String>> {
        match self.clone_active() {
            Ok(pool) => pool.load_catalog_snapshots_json(),
            Err(sq) => {
                let guard = sq.conn.lock();
                let mut stmt = guard.prepare(
                    "SELECT payload_json FROM exchange_catalog_snapshots ORDER BY exchange ASC",
                )?;
                let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
                Ok(rows.flatten().collect())
            }
        }
    }

    /// 持久化单个实盘/测试网交易所账户最新同步的委托订单、成交明细与合约仓位账本快照。
    pub fn upsert_exchange_ledger_json(
        &self,
        account_id: &str,
        exchange: &str,
        updated_at_ms: i64,
        payload_json: &str,
    ) -> Result<()> {
        match self.clone_active() {
            Ok(pool) => {
                pool.upsert_exchange_ledger_json(account_id, exchange, updated_at_ms, payload_json)
            }
            Err(sq) => {
                let guard = sq.conn.lock();
                guard.execute(
                    "INSERT OR REPLACE INTO exchange_ledger_snapshots (account_id, exchange, updated_at_ms, payload_json)
                     VALUES (?1, ?2, ?3, ?4)",
                    params![account_id, exchange, updated_at_ms, payload_json],
                )?;
                Ok(())
            }
        }
    }

    /// 加载所有已持久化的交易所账户订单、成交与仓位账本快照 JSON 列表。
    pub fn load_exchange_ledgers_json(&self) -> Result<Vec<String>> {
        match self.clone_active() {
            Ok(pool) => pool.load_exchange_ledgers_json(),
            Err(sq) => {
                let guard = sq.conn.lock();
                let mut stmt = guard.prepare(
                    "SELECT payload_json FROM exchange_ledger_snapshots ORDER BY account_id ASC",
                )?;
                let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
                Ok(rows.flatten().collect())
            }
        }
    }

    /// 删除指定账户对应的已持久化交易所订单与仓位账本快照。
    pub fn delete_exchange_ledger(&self, account_id: &str) -> Result<bool> {
        match self.clone_active() {
            Ok(pool) => pool.delete_exchange_ledger(account_id),
            Err(sq) => {
                let guard = sq.conn.lock();
                let rows = guard.execute(
                    "DELETE FROM exchange_ledger_snapshots WHERE account_id = ?1",
                    params![account_id],
                )?;
                Ok(rows > 0)
            }
        }
    }

    pub fn upsert_rule_json(
        &self,
        symbol: &str,
        enabled: bool,
        updated_at_ms: i64,
        payload_json: &str,
    ) -> Result<()> {
        match self.clone_active() {
            Ok(pool) => pool.upsert_rule_json(symbol, enabled, updated_at_ms, payload_json),
            Err(sq) => {
                let guard = sq.conn.lock();
                guard.execute(
                    "INSERT OR REPLACE INTO routing_rules (symbol, enabled, updated_at_ms, payload_json)
                     VALUES (?1, ?2, ?3, ?4)",
                    params![symbol, if enabled { 1 } else { 0 }, updated_at_ms, payload_json],
                )?;
                Ok(())
            }
        }
    }

    pub fn delete_rule(&self, symbol: &str) -> Result<bool> {
        match self.clone_active() {
            Ok(pool) => pool.delete_rule(symbol),
            Err(sq) => {
                let guard = sq.conn.lock();
                let rows = guard.execute(
                    "DELETE FROM routing_rules WHERE symbol = ?1",
                    params![symbol],
                )?;
                Ok(rows > 0)
            }
        }
    }

    pub fn load_rules_json(&self) -> Result<Vec<String>> {
        match self.clone_active() {
            Ok(pool) => pool.load_rules_json(),
            Err(sq) => {
                let guard = sq.conn.lock();
                let mut stmt =
                    guard.prepare("SELECT payload_json FROM routing_rules ORDER BY symbol ASC")?;
                let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
                Ok(rows.flatten().collect())
            }
        }
    }

    pub fn upsert_instance_json(
        &self,
        instance_id: &str,
        archetype: &str,
        updated_at_ms: i64,
        payload_json: &str,
    ) -> Result<()> {
        match self.clone_active() {
            Ok(pool) => {
                pool.upsert_instance_json(instance_id, archetype, updated_at_ms, payload_json)
            }
            Err(sq) => {
                let guard = sq.conn.lock();
                guard.execute(
                    "INSERT OR REPLACE INTO strategy_instances (instance_id, archetype, updated_at_ms, payload_json)
                     VALUES (?1, ?2, ?3, ?4)",
                    params![instance_id, archetype, updated_at_ms, payload_json],
                )?;
                Ok(())
            }
        }
    }

    pub fn delete_instance(&self, instance_id: &str) -> Result<bool> {
        match self.clone_active() {
            Ok(pool) => pool.delete_instance(instance_id),
            Err(sq) => {
                let guard = sq.conn.lock();
                let rows = guard.execute(
                    "DELETE FROM strategy_instances WHERE instance_id = ?1",
                    params![instance_id],
                )?;
                Ok(rows > 0)
            }
        }
    }

    pub fn load_instances_json(&self) -> Result<Vec<String>> {
        match self.clone_active() {
            Ok(pool) => pool.load_instances_json(),
            Err(sq) => {
                let guard = sq.conn.lock();
                let mut stmt = guard.prepare(
                    "SELECT payload_json FROM strategy_instances ORDER BY instance_id ASC",
                )?;
                let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
                Ok(rows.flatten().collect())
            }
        }
    }

    /// 持久化单条捕获的套利机会记录（支持 PostgreSQL / MySQL / SQLite）。
    pub fn insert_opportunity(&self, opp: &ArbitrageOpportunity) -> Result<()> {
        match self.clone_active() {
            Ok(pool) => pool.insert_opportunity(opp),
            Err(sq) => {
                let json_str = serde_json::to_string(opp)?;
                let guard = sq.conn.lock();
                guard.execute(
                    "INSERT OR REPLACE INTO detected_opportunities (opportunity_id, detected_at_ms, strategy, route_key, net_edge_bps, payload_json)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    params![
                        opp.id.to_string(),
                        opp.detected_at_ms,
                        format!("{:?}", opp.strategy).to_lowercase(),
                        opp.route_key,
                        opp.net_edge_bps.to_string(),
                        json_str,
                    ],
                )?;
                Ok(())
            }
        }
    }

    /// 按检测时间倒序读取最近持久化的套利机会列表，用于进程重启后恢复实时监控快照。
    pub fn load_recent_opportunities(&self, limit: usize) -> Result<Vec<ArbitrageOpportunity>> {
        match self.clone_active() {
            Ok(pool) => pool.load_recent_opportunities(limit),
            Err(sq) => {
                let guard = sq.conn.lock();
                let mut stmt = guard.prepare(
                    "SELECT payload_json FROM detected_opportunities ORDER BY detected_at_ms DESC LIMIT ?1",
                )?;
                let rows = stmt.query_map(params![limit as i64], |r| r.get::<_, String>(0))?;
                Ok(rows
                    .flatten()
                    .filter_map(|s| serde_json::from_str::<ArbitrageOpportunity>(&s).ok())
                    .collect())
            }
        }
    }

    /// 统计数据库中已持久化的套利机会累计条数。
    pub fn count_opportunities(&self) -> Result<u64> {
        match self.clone_active() {
            Ok(pool) => pool.count_opportunities(),
            Err(sq) => {
                let guard = sq.conn.lock();
                let total: i64 = guard
                    .query_row("SELECT COUNT(*) FROM detected_opportunities", [], |r| {
                        r.get(0)
                    })
                    .unwrap_or(0);
                Ok(total.max(0) as u64)
            }
        }
    }

    /// 执行套利机会保留期维护：PostgreSQL 滚动预建新日分区并直接 `DROP` 14 天前旧分区，SQLite/MySQL 清理超期行。
    pub fn maintain_opportunity_retention(&self) -> Result<usize> {
        match self.clone_active() {
            Ok(pool) => pool.maintain_opportunity_retention(),
            Err(sq) => {
                let cutoff_ms = Utc::now().timestamp_millis()
                    - crate::persistence::cloud_sql::OPPORTUNITY_RETENTION_DAYS
                        * crate::persistence::cloud_sql::MS_PER_UTC_DAY;
                let guard = sq.conn.lock();
                let removed = guard.execute(
                    "DELETE FROM detected_opportunities WHERE detected_at_ms < ?1",
                    params![cutoff_ms],
                )?;
                Ok(removed)
            }
        }
    }

    /// 清空已持久化的套利机会记录表。
    pub fn clear_opportunities(&self) -> Result<()> {
        match self.clone_active() {
            Ok(pool) => pool.clear_opportunities(),
            Err(sq) => {
                let guard = sq.conn.lock();
                guard.execute("DELETE FROM detected_opportunities", [])?;
                Ok(())
            }
        }
    }

    /// 清空模拟盘历史成交、对冲仓位、套利机会、系统告警、审计流水与历史配置快照（保留 RBAC 登录账号表）。
    pub fn clear_runtime_history(&self) -> Result<()> {
        match self.clone_active() {
            Ok(pool) => pool.clear_runtime_history(),
            Err(sq) => {
                let guard = sq.conn.lock();
                guard.execute_batch(
                    "DELETE FROM executions;
                     DELETE FROM detected_opportunities;
                     DELETE FROM hedged_positions;
                     DELETE FROM exchange_ledger_snapshots;
                     DELETE FROM system_alerts;
                     DELETE FROM audit_logs;
                     DELETE FROM config_versions;",
                )?;
                Ok(())
            }
        }
    }
}

fn sanitize_system_config(mut cfg: SystemConfig) -> SystemConfig {
    cfg.database.url = cfg.database.masked_url();
    cfg.alerts.feishu_webhook_url =
        crate::security::mask_webhook_or_token(&cfg.alerts.feishu_webhook_url);
    cfg.alerts.slack_webhook_url =
        crate::security::mask_webhook_or_token(&cfg.alerts.slack_webhook_url);
    cfg.alerts.telegram_bot_token =
        crate::security::mask_webhook_or_token(&cfg.alerts.telegram_bot_token);
    cfg
}

/// 在从已脱敏的历史 TOML 快照回滚或导入时，若快照中的告警凭据为掩码占位符，则保留当前内存真实凭据。
fn preserve_masked_alert_secrets(target: &mut SystemConfig, current: &SystemConfig) {
    if target.alerts.feishu_webhook_url.contains("****") {
        target.alerts.feishu_webhook_url = current.alerts.feishu_webhook_url.clone();
    }
    if target.alerts.slack_webhook_url.contains("****") {
        target.alerts.slack_webhook_url = current.alerts.slack_webhook_url.clone();
    }
    if target.alerts.telegram_bot_token.contains("****") {
        target.alerts.telegram_bot_token = current.alerts.telegram_bot_token.clone();
    }
}

fn sanitized_toml_snapshot(cfg: &SystemConfig) -> String {
    let masked_cfg = sanitize_system_config(cfg.clone());
    toml::to_string_pretty(&masked_cfg).unwrap_or_default()
}

#[derive(Clone)]
pub struct ConfigManager {
    config: Arc<RwLock<SystemConfig>>,
    version: Arc<AtomicU64>,
    runtime_file: Option<PathBuf>,
    history: Arc<RwLock<VecDeque<ConfigVersionRecord>>>,
    db: Option<RelationalStore>,
}

impl ConfigManager {
    pub fn new(initial: SystemConfig, data_dir: Option<&Path>) -> Self {
        let runtime_file = data_dir.map(|dir| dir.join("runtime_config.toml"));
        let toml_snap = sanitized_toml_snapshot(&initial);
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

    pub fn attach_sqlite(&mut self, db: RelationalStore) {
        self.attach_store(db);
    }

    pub fn attach_store(&mut self, db: RelationalStore) {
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

    /// Returns a copy of `SystemConfig` with `[database].url` password masked (`****`) safe for HTTP/WS responses.
    pub fn get_sanitized(&self) -> SystemConfig {
        sanitize_system_config(self.config.read().clone())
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
        let snap = sanitized_toml_snapshot(cfg);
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
        for ep in [
            &cfg.exchanges.binance,
            &cfg.exchanges.okx,
            &cfg.exchanges.bybit,
            &cfg.exchanges.astralx,
            &cfg.exchanges.hotcoin,
            &cfg.exchanges.hyperliquid,
        ] {
            crate::security::validate_outbound_exchange_url(&ep.spot_rest_url, false)?;
            crate::security::validate_outbound_exchange_url(&ep.perp_rest_url, false)?;
            crate::security::validate_outbound_exchange_url(&ep.spot_ws_url, true)?;
            crate::security::validate_outbound_exchange_url(&ep.perp_ws_url, true)?;
        }
        crate::security::validate_webhook_url(&cfg.alerts.feishu_webhook_url, "feishu")?;
        crate::security::validate_webhook_url(&cfg.alerts.slack_webhook_url, "slack")?;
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

        Ok((next_ver, sanitize_system_config(candidate)))
    }

    pub fn update_with<F>(&self, persist: bool, mutator: F) -> Result<(u64, SystemConfig)>
    where
        F: FnOnce(&mut SystemConfig) -> Result<()>,
    {
        self.update_with_note(persist, "operator", "Runtime parameter hot-update", mutator)
    }

    pub fn reset_to_factory_default(&self, persist: bool) -> Result<(u64, SystemConfig)> {
        // Preserve active database connection config across strategy/risk factory resets
        let factory = SystemConfig {
            database: self.config.read().database.clone(),
            ..SystemConfig::default()
        };
        let next_ver = {
            let mut guard = self.config.write();
            *guard = factory.clone();
            self.version.fetch_add(1, Ordering::SeqCst) + 1
        };
        self.record_snapshot(next_ver, "operator", "Restored factory defaults", &factory);
        if persist {
            self.persist_to_disk(&factory)?;
        }
        Ok((next_ver, sanitize_system_config(factory)))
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

        let mut parsed: SystemConfig =
            toml::from_str(&target_toml).context("failed to parse historical TOML snapshot")?;
        // 数据库配置始终锁定为启动时由环境变量决定的配置，且回滚不覆盖已脱敏的告警机器人密钥
        {
            let current = self.config.read();
            parsed.database = current.database.clone();
            preserve_masked_alert_secrets(&mut parsed, &current);
        }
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
        Ok((next_ver, sanitize_system_config(parsed)))
    }

    pub fn export_toml(&self) -> Result<String> {
        let snap = self.get_sanitized();
        toml::to_string_pretty(&snap).context("failed to serialize config to TOML")
    }

    pub fn import_toml(&self, raw_toml: &str, persist: bool) -> Result<(u64, SystemConfig)> {
        let mut parsed: SystemConfig =
            toml::from_str(raw_toml).context("invalid TOML configuration syntax")?;
        // 数据库配置始终由进程环境变量控制，且导入脱敏 TOML 时自动保留原告警密钥
        {
            let current = self.config.read();
            parsed.database = current.database.clone();
            preserve_masked_alert_secrets(&mut parsed, &current);
        }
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
        Ok((next_ver, sanitize_system_config(parsed)))
    }

    fn persist_to_disk(&self, cfg: &SystemConfig) -> Result<()> {
        let Some(ref path) = self.runtime_file else {
            return Ok(());
        };
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        // 严禁将环境变量中的数据库地址或凭据写入磁盘 runtime_config.toml
        let mut disk_copy = cfg.clone();
        disk_copy.database = DatabaseConfig::default();
        let encoded = toml::to_string_pretty(&disk_copy)?;
        fs::write(path, encoded)
            .with_context(|| format!("failed to persist runtime config to {}", path.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
        }
        Ok(())
    }
}

#[derive(Debug, Clone)]
pub enum WalPersistenceOp {
    Execution(Box<ExecutionReport>),
    Audit(AuditEntry),
    Opportunity(Box<ArbitrageOpportunity>),
}

#[derive(Clone)]
pub struct AuditStore {
    entries: Arc<Mutex<VecDeque<AuditEntry>>>,
    db: RelationalStore,
    async_wal: Arc<RwLock<Option<arb_runtime::AsyncBatchWriter<WalPersistenceOp>>>>,
    observability: Option<crate::observability::SystemObservability>,
}

impl Default for AuditStore {
    fn default() -> Self {
        Self::new_with_db(RelationalStore::default())
    }
}

impl AuditStore {
    pub fn new_with_db(db: RelationalStore) -> Self {
        let initial = db.load_recent_audits(200).unwrap_or_default();
        let mut loaded = VecDeque::with_capacity(200);
        for item in initial {
            loaded.push_back(item);
        }
        Self {
            entries: Arc::new(Mutex::new(loaded)),
            db,
            async_wal: Arc::new(RwLock::new(None)),
            observability: None,
        }
    }

    /// 绑定系统错误追踪器，使异步 WAL 与数据库写入异常自动汇总进全链路错误监控。
    pub fn attach_observability(&mut self, obs: crate::observability::SystemObservability) {
        self.observability = Some(obs);
    }

    /// Launches the background write-behind WAL batcher (`spawn_blocking` batched SQL commits
    /// to Cloud PostgreSQL / Cloud MySQL / local SQLite) so hot trading shards never block on DB I/O.
    pub fn start_async_wal_pipeline(
        &self,
        capacity: usize,
        max_batch_size: usize,
        flush_interval_ms: u64,
    ) -> arb_runtime::AsyncWalTelemetry {
        let db_bg = self.db.clone();
        let obs_bg = self.observability.clone();
        let writer = arb_runtime::AsyncBatchWriter::spawn(
            capacity,
            max_batch_size,
            flush_interval_ms,
            move |batch| {
                if let Err(err) = db_bg.insert_wal_batch(&batch) {
                    if let Some(ref obs) = obs_bg {
                        obs.record_db_error("wal_batch_commit", err.to_string());
                    } else {
                        warn!("Async WAL batch commit error: {}", err);
                    }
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
                if let Err(err) = self.db.insert_audit(&fallback) {
                    if let Some(ref obs) = self.observability {
                        obs.record_db_error("insert_audit_fallback", err.to_string());
                    }
                }
            }
        } else if let Err(err) = self.db.insert_audit(&entry) {
            if let Some(ref obs) = self.observability {
                obs.record_db_error("insert_audit", err.to_string());
            } else {
                warn!("Failed to persist audit log to database: {}", err);
            }
        }

        entry
    }

    pub fn persist_execution(&self, report: &ExecutionReport) {
        let writer_opt = self.async_wal.read().clone();
        if let Some(writer) = writer_opt {
            if let Err(WalPersistenceOp::Execution(fallback)) =
                writer.try_enqueue(WalPersistenceOp::Execution(Box::new(report.clone())))
            {
                if let Err(err) = self.db.insert_execution(&fallback) {
                    if let Some(ref obs) = self.observability {
                        obs.record_db_error("insert_execution_fallback", err.to_string());
                    }
                }
            }
        } else if let Err(err) = self.db.insert_execution(report) {
            if let Some(ref obs) = self.observability {
                obs.record_db_error("insert_execution", err.to_string());
            } else {
                warn!("Failed to persist execution to database: {}", err);
            }
        }
    }

    /// 将新捕获的去重套利机会入队异步 WAL 批量持久化；若后台 WAL 未启动或队列满则同步降级落盘。
    pub fn persist_opportunity(&self, opp: &ArbitrageOpportunity) {
        let writer_opt = self.async_wal.read().clone();
        if let Some(writer) = writer_opt {
            if let Err(WalPersistenceOp::Opportunity(fallback)) =
                writer.try_enqueue(WalPersistenceOp::Opportunity(Box::new(opp.clone())))
            {
                if let Err(err) = self.db.insert_opportunity(&fallback) {
                    if let Some(ref obs) = self.observability {
                        obs.record_db_error("insert_opportunity_fallback", err.to_string());
                    }
                }
            }
        } else if let Err(err) = self.db.insert_opportunity(opp) {
            if let Some(ref obs) = self.observability {
                obs.record_db_error("insert_opportunity", err.to_string());
            } else {
                warn!("Failed to persist opportunity to database: {}", err);
            }
        }
    }

    pub fn recent_entries(&self) -> Vec<AuditEntry> {
        self.entries.lock().iter().cloned().collect()
    }
}
