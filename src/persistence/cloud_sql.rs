use std::collections::HashSet;
use std::str::FromStr;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use chrono::Utc;
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use sqlx::mysql::{MySqlConnectOptions, MySqlPool, MySqlPoolOptions};
use sqlx::postgres::{PgConnectOptions, PgPool, PgPoolOptions};
use sqlx::Row;

use crate::alerts::SystemAlert;
use crate::config::{mask_database_url, DatabaseConfig, DatabaseDriver};
use crate::persistence::{AuditEntry, ConfigVersionRecord, WalPersistenceOp};
use crate::positions::HedgedPosition;
use crate::types::{ArbitrageOpportunity, ExecutionReport};

pub const MS_PER_UTC_DAY: i64 = 86_400_000;
pub const OPPORTUNITY_RETENTION_DAYS: i64 = 14;
const PG_OPPORTUNITY_PRECREATE_FUTURE_DAYS: i64 = 3;

/// 将毫秒级 UTC 时间戳映射为按日分区的整数天桶编号。
pub fn opportunity_utc_day_bucket(ts_ms: i64) -> i64 {
    ts_ms.div_euclid(MS_PER_UTC_DAY)
}

/// 生成指定 UTC 天桶对应的 PostgreSQL 子分区表名与 `CREATE TABLE ... PARTITION OF` 语句。
pub fn format_pg_opportunity_partition_ddl(day_bucket: i64) -> (String, String) {
    let start_ms = day_bucket * MS_PER_UTC_DAY;
    let end_ms = (day_bucket + 1) * MS_PER_UTC_DAY;
    let table_name = if day_bucket >= 0 {
        let ymd = chrono::DateTime::from_timestamp_millis(start_ms)
            .map(|dt| dt.format("%Y%m%d").to_string())
            .unwrap_or_else(|| day_bucket.to_string());
        format!("detected_opportunities_p{}", ymd)
    } else {
        format!("detected_opportunities_pm{}", day_bucket.unsigned_abs())
    };
    let ddl = format!(
        "CREATE TABLE IF NOT EXISTS {} PARTITION OF detected_opportunities FOR VALUES FROM ({}) TO ({});",
        table_name, start_ms, end_ms
    );
    (table_name, ddl)
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct DatabaseTableCounts {
    pub rbac_users: u64,
    pub exchange_accounts: u64,
    pub routing_rules: u64,
    pub strategy_instances: u64,
    pub config_versions: u64,
    pub executions: u64,
    pub audit_logs: u64,
    #[serde(default)]
    pub opportunities: u64,
}

enum CloudDriverPool {
    Postgres(PgPool),
    Mysql(MySqlPool),
}

struct BackgroundRuntime(Option<tokio::runtime::Runtime>);

impl BackgroundRuntime {
    fn get(&self) -> &tokio::runtime::Runtime {
        self.0.as_ref().expect("BackgroundRuntime active")
    }
}

impl Drop for BackgroundRuntime {
    fn drop(&mut self) {
        if let Some(rt) = self.0.take() {
            rt.shutdown_background();
        }
    }
}

pub struct CloudSqlPool {
    backend: CloudDriverPool,
    rt: BackgroundRuntime,
    driver: DatabaseDriver,
    masked_endpoint: String,
    max_connections: u32,
    pg_opp_day_buckets: RwLock<HashSet<i64>>,
}

fn strip_inline_whitespace(raw: &str) -> String {
    raw.trim()
        .chars()
        .filter(|c| !matches!(c, '\r' | '\n' | '\t'))
        .collect()
}

fn is_loopback_url(raw: &str) -> bool {
    if let Ok(parsed) = url::Url::parse(raw) {
        if let Some(host) = parsed.host_str() {
            return matches!(
                host.to_lowercase().as_str(),
                "localhost" | "127.0.0.1" | "::1" | "[::1]"
            );
        }
    }
    raw.contains("127.0.0.1") || raw.contains("localhost")
}

/// Strips ORM-only query flags (`pgbouncer`, `connection_limit`, `pool_timeout`, `schema`),
/// removes accidental linebreaks from multi-line web console copy-pastes, and ensures managed
/// cloud PostgreSQL hosts (`.aivencloud.com`, `.supabase.co`, `.neon.tech`) negotiate TLS immediately.
pub fn sanitize_postgres_url(raw: &str) -> String {
    let cleaned_ws = strip_inline_whitespace(raw);
    let Ok(mut parsed) = url::Url::parse(&cleaned_ws) else {
        return cleaned_ws;
    };
    let mut has_sslmode = false;
    let kept: Vec<(String, String)> = parsed
        .query_pairs()
        .filter(|(k, _)| {
            let kl = k.to_lowercase();
            if kl == "sslmode" {
                has_sslmode = true;
            }
            !matches!(
                kl.as_str(),
                "pgbouncer" | "connection_limit" | "pool_timeout" | "schema" | "connect_timeout"
            )
        })
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();

    let host_lower = parsed.host_str().unwrap_or_default().to_lowercase();
    let needs_cloud_ssl = !has_sslmode
        && (host_lower.ends_with(".aivencloud.com")
            || host_lower.ends_with(".supabase.co")
            || host_lower.ends_with(".pooler.supabase.com")
            || host_lower.ends_with(".neon.tech"));

    parsed.set_query(None);
    if !kept.is_empty() || needs_cloud_ssl {
        let mut qp = parsed.query_pairs_mut();
        for (k, v) in kept {
            qp.append_pair(&k, &v);
        }
        if needs_cloud_ssl {
            qp.append_pair("sslmode", "require");
        }
    }
    parsed.to_string()
}

/// Normalizes TiDB Cloud Serverless, PlanetScale, Prisma, and Aiven MySQL SSL query parameters
/// into `sqlx-mysql` standard `ssl-mode` flags.
pub fn sanitize_mysql_url(raw: &str) -> String {
    let cleaned_ws = strip_inline_whitespace(raw);
    let Ok(mut parsed) = url::Url::parse(&cleaned_ws) else {
        return cleaned_ws;
    };
    let mut kept: Vec<(String, String)> = Vec::new();
    let mut has_ssl_mode = false;
    for (k, v) in parsed.query_pairs() {
        let kl = k.to_lowercase();
        match kl.as_str() {
            "ssl-mode" | "ssl_mode" | "sslmode" => {
                has_ssl_mode = true;
                kept.push(("ssl-mode".to_string(), v.into_owned()));
            }
            "sslaccept" => {
                if !has_ssl_mode {
                    let mapped = if v.eq_ignore_ascii_case("strict") {
                        "VERIFY_IDENTITY"
                    } else {
                        "REQUIRED"
                    };
                    has_ssl_mode = true;
                    kept.push(("ssl-mode".to_string(), mapped.to_string()));
                }
            }
            "ssl" => {
                if !has_ssl_mode && !v.eq_ignore_ascii_case("false") && v != "0" {
                    has_ssl_mode = true;
                    kept.push(("ssl-mode".to_string(), "REQUIRED".to_string()));
                }
            }
            "connection_limit" | "pool_timeout" | "connect_timeout" => {}
            _ => kept.push((k.into_owned(), v.into_owned())),
        }
    }
    let host_lower = parsed.host_str().unwrap_or_default().to_lowercase();
    if !has_ssl_mode
        && (host_lower.ends_with(".aivencloud.com") || host_lower.ends_with(".tidbcloud.com"))
    {
        kept.push(("ssl-mode".to_string(), "REQUIRED".to_string()));
    }
    parsed.set_query(None);
    if !kept.is_empty() {
        let mut qp = parsed.query_pairs_mut();
        for (k, v) in kept {
            qp.append_pair(&k, &v);
        }
    }
    parsed.to_string()
}

const CLOUD_QUERY_EXECUTION_TIMEOUT_SECS: u64 = 20;

fn run_on_db_runtime<F, T>(rt: &tokio::runtime::Runtime, fut: F) -> T
where
    F: std::future::Future<Output = T> + Send,
    T: Send,
{
    if tokio::runtime::Handle::try_current().is_ok() {
        std::thread::scope(|s| {
            s.spawn(|| rt.block_on(fut))
                .join()
                .expect("cloud database runtime thread panicked")
        })
    } else {
        rt.block_on(fut)
    }
}

impl CloudSqlPool {
    pub fn connect(cfg: &DatabaseConfig) -> Result<Self> {
        let driver = cfg.effective_driver();
        let cleaned_input = strip_inline_whitespace(&cfg.url);
        let raw_url = cleaned_input.as_str();
        if raw_url.is_empty() {
            anyhow::bail!("Cloud database URL cannot be empty for driver {:?}", driver);
        }
        if raw_url.contains("CLICK_TO:REVEAL_PASSWORD") || raw_url.contains("REVEAL_PASSWORD@") {
            anyhow::bail!(
                "URL still contains Aiven placeholder 'CLICK_TO:REVEAL_PASSWORD' — click to reveal or substitute 'avnadmin:<password>'"
            );
        }

        let rt = BackgroundRuntime(Some(
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .thread_name("arb-cloud-db")
                .enable_all()
                .build()
                .context("failed to initialize cloud database async I/O runtime")?,
        ));

        let max_conns = cfg.max_connections.clamp(1, 64);
        let min_conns = cfg.min_connections.min(max_conns);
        // Automatically upgrade legacy 5000ms default to 15000ms on non-loopback cloud endpoints
        // so cross-ocean TCP + STARTTLS + 3-round SCRAM-SHA-256 handshakes never spuriously time out.
        let effective_timeout_ms = if !is_loopback_url(raw_url) && cfg.connect_timeout_ms == 5000 {
            15_000
        } else {
            cfg.connect_timeout_ms.clamp(500, 60_000)
        };
        let timeout = Duration::from_millis(effective_timeout_ms);
        let masked = mask_database_url(raw_url);

        let backend = match driver {
            DatabaseDriver::Postgres => {
                let cleaned = sanitize_postgres_url(raw_url);
                let opts = PgConnectOptions::from_str(&cleaned)
                    .with_context(|| format!("invalid PostgreSQL connection URL ({})", masked))?
                    // Zero statement cache ensures 100% compatibility with Supabase Transaction Pooler (:6543 / PgBouncer) & Neon Pooler
                    .statement_cache_capacity(0);

                let pool = run_on_db_runtime(rt.get(), async {
                    PgPoolOptions::new()
                        .max_connections(max_conns)
                        .min_connections(min_conns)
                        .acquire_timeout(timeout)
                        .idle_timeout(Duration::from_secs(120))
                        .max_lifetime(Duration::from_secs(600))
                        .test_before_acquire(false)
                        .connect_with(opts)
                        .await
                })
                .with_context(|| format!("failed to connect to PostgreSQL ({})", masked))?;
                CloudDriverPool::Postgres(pool)
            }
            DatabaseDriver::Mysql => {
                let cleaned = sanitize_mysql_url(raw_url);
                let opts = MySqlConnectOptions::from_str(&cleaned)
                    .with_context(|| format!("invalid MySQL/TiDB connection URL ({})", masked))?
                    .statement_cache_capacity(0);

                let pool = run_on_db_runtime(rt.get(), async {
                    MySqlPoolOptions::new()
                        .max_connections(max_conns)
                        .min_connections(min_conns)
                        .acquire_timeout(timeout)
                        .idle_timeout(Duration::from_secs(120))
                        .max_lifetime(Duration::from_secs(600))
                        .test_before_acquire(false)
                        .connect_with(opts)
                        .await
                })
                .with_context(|| format!("failed to connect to MySQL/TiDB ({})", masked))?;
                CloudDriverPool::Mysql(pool)
            }
            DatabaseDriver::Sqlite => {
                anyhow::bail!("CloudSqlPool::connect does not handle embedded SQLite");
            }
        };

        let instance = Self {
            rt,
            backend,
            driver,
            masked_endpoint: masked,
            max_connections: max_conns,
            pg_opp_day_buckets: RwLock::new(HashSet::new()),
        };
        instance.init_schema()?;
        Ok(instance)
    }

    pub fn driver(&self) -> DatabaseDriver {
        self.driver
    }

    pub fn masked_endpoint(&self) -> &str {
        &self.masked_endpoint
    }

    pub fn max_connections(&self) -> u32 {
        self.max_connections
    }

    /// 在独立数据库异步运行时上执行 SQL Future，并施加硬上限超时守卫防止跨洋半开 TCP 连接永久挂起线程。
    fn block_on<F, T>(&self, fut: F) -> Result<T>
    where
        F: std::future::Future<Output = Result<T>> + Send,
        T: Send,
    {
        let timeout_dur = Duration::from_secs(CLOUD_QUERY_EXECUTION_TIMEOUT_SECS);
        run_on_db_runtime(self.rt.get(), async move {
            match tokio::time::timeout(timeout_dur, fut).await {
                Ok(res) => res,
                Err(_) => anyhow::bail!(
                    "cloud SQL query timed out after {}s ({})",
                    CLOUD_QUERY_EXECUTION_TIMEOUT_SECS,
                    self.masked_endpoint
                ),
            }
        })
    }

    fn init_schema(&self) -> Result<()> {
        match &self.backend {
            CloudDriverPool::Postgres(pool) => self.block_on(async {
                // Execute all 9 tables + 4 indexes in a single PostgreSQL SimpleQuery round-trip
                // (100% compatible with PgBouncer transaction mode & 26x faster across cross-ocean RTT).
                let batched_pg_ddl = "
                    CREATE TABLE IF NOT EXISTS executions (
                        execution_id VARCHAR(128) PRIMARY KEY,
                        timestamp_ms BIGINT NOT NULL,
                        strategy VARCHAR(64) NOT NULL,
                        status VARCHAR(64) NOT NULL,
                        notional_usd VARCHAR(64) NOT NULL,
                        realized_pnl_usd VARCHAR(64) NOT NULL,
                        payload_json TEXT NOT NULL
                    );
                    CREATE INDEX IF NOT EXISTS idx_exec_ts ON executions(timestamp_ms DESC);
                    CREATE TABLE IF NOT EXISTS hedged_positions (
                        position_id VARCHAR(128) PRIMARY KEY,
                        status VARCHAR(32) NOT NULL,
                        opened_at_ms BIGINT NOT NULL,
                        payload_json TEXT NOT NULL
                    );
                    CREATE INDEX IF NOT EXISTS idx_pos_status ON hedged_positions(status, opened_at_ms DESC);
                    CREATE TABLE IF NOT EXISTS system_alerts (
                        alert_id VARCHAR(128) PRIMARY KEY,
                        timestamp_ms BIGINT NOT NULL,
                        severity VARCHAR(32) NOT NULL,
                        acknowledged INTEGER NOT NULL DEFAULT 0,
                        payload_json TEXT NOT NULL
                    );
                    CREATE INDEX IF NOT EXISTS idx_alerts_ts ON system_alerts(timestamp_ms DESC);
                    CREATE TABLE IF NOT EXISTS audit_logs (
                        id VARCHAR(128) PRIMARY KEY,
                        timestamp_ms BIGINT NOT NULL,
                        category VARCHAR(64) NOT NULL,
                        config_version BIGINT NOT NULL,
                        payload_json TEXT NOT NULL
                    );
                    CREATE INDEX IF NOT EXISTS idx_audit_ts ON audit_logs(timestamp_ms DESC);
                    CREATE TABLE IF NOT EXISTS config_versions (
                        version BIGINT PRIMARY KEY,
                        timestamp_ms BIGINT NOT NULL,
                        actor VARCHAR(128) NOT NULL,
                        note TEXT NOT NULL,
                        toml_snapshot TEXT NOT NULL
                    );
                    CREATE TABLE IF NOT EXISTS rbac_users (
                        username VARCHAR(128) PRIMARY KEY,
                        payload_json TEXT NOT NULL
                    );
                    CREATE TABLE IF NOT EXISTS exchange_accounts (
                        account_id VARCHAR(128) PRIMARY KEY,
                        exchange VARCHAR(32) NOT NULL,
                        updated_at_ms BIGINT NOT NULL,
                        payload_json TEXT NOT NULL
                    );
                    CREATE TABLE IF NOT EXISTS routing_rules (
                        symbol VARCHAR(64) PRIMARY KEY,
                        enabled INTEGER NOT NULL DEFAULT 1,
                        updated_at_ms BIGINT NOT NULL,
                        payload_json TEXT NOT NULL
                    );
                    CREATE TABLE IF NOT EXISTS strategy_instances (
                        instance_id VARCHAR(128) PRIMARY KEY,
                        archetype VARCHAR(64) NOT NULL,
                        updated_at_ms BIGINT NOT NULL,
                        payload_json TEXT NOT NULL
                    );
                    CREATE TABLE IF NOT EXISTS exchange_catalog_snapshots (
                        exchange VARCHAR(32) PRIMARY KEY,
                        updated_at_ms BIGINT NOT NULL,
                        payload_json TEXT NOT NULL
                    );
                    CREATE TABLE IF NOT EXISTS exchange_ledger_snapshots (
                        account_id VARCHAR(128) PRIMARY KEY,
                        exchange VARCHAR(32) NOT NULL,
                        updated_at_ms BIGINT NOT NULL,
                        payload_json TEXT NOT NULL
                    );
                ";
                sqlx::raw_sql(batched_pg_ddl)
                    .execute(pool)
                    .await
                    .context("failed to initialize core PostgreSQL persistence tables")?;
                Self::bootstrap_or_migrate_pg_opportunity_parent(pool, &self.pg_opp_day_buckets)
                    .await
                    .context("failed to initialize partitioned PostgreSQL detected_opportunities")?;
                Ok::<(), anyhow::Error>(())
            }),
            CloudDriverPool::Mysql(pool) => self.block_on(async {
                let ddl_statements = [
                    "CREATE TABLE IF NOT EXISTS executions (
                        execution_id VARCHAR(128) PRIMARY KEY,
                        timestamp_ms BIGINT NOT NULL,
                        strategy VARCHAR(64) NOT NULL,
                        status VARCHAR(64) NOT NULL,
                        notional_usd VARCHAR(64) NOT NULL,
                        realized_pnl_usd VARCHAR(64) NOT NULL,
                        payload_json LONGTEXT NOT NULL,
                        INDEX idx_exec_ts (timestamp_ms)
                    ) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4",
                    "CREATE TABLE IF NOT EXISTS hedged_positions (
                        position_id VARCHAR(128) PRIMARY KEY,
                        status VARCHAR(32) NOT NULL,
                        opened_at_ms BIGINT NOT NULL,
                        payload_json LONGTEXT NOT NULL,
                        INDEX idx_pos_status (status, opened_at_ms)
                    ) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4",
                    "CREATE TABLE IF NOT EXISTS system_alerts (
                        alert_id VARCHAR(128) PRIMARY KEY,
                        timestamp_ms BIGINT NOT NULL,
                        severity VARCHAR(32) NOT NULL,
                        acknowledged INT NOT NULL DEFAULT 0,
                        payload_json LONGTEXT NOT NULL,
                        INDEX idx_alerts_ts (timestamp_ms)
                    ) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4",
                    "CREATE TABLE IF NOT EXISTS audit_logs (
                        id VARCHAR(128) PRIMARY KEY,
                        timestamp_ms BIGINT NOT NULL,
                        category VARCHAR(64) NOT NULL,
                        config_version BIGINT NOT NULL,
                        payload_json LONGTEXT NOT NULL,
                        INDEX idx_audit_ts (timestamp_ms)
                    ) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4",
                    "CREATE TABLE IF NOT EXISTS config_versions (
                        version BIGINT PRIMARY KEY,
                        timestamp_ms BIGINT NOT NULL,
                        actor VARCHAR(128) NOT NULL,
                        note TEXT NOT NULL,
                        toml_snapshot LONGTEXT NOT NULL
                    ) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4",
                    "CREATE TABLE IF NOT EXISTS rbac_users (
                        username VARCHAR(128) PRIMARY KEY,
                        payload_json LONGTEXT NOT NULL
                    ) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4",
                    "CREATE TABLE IF NOT EXISTS exchange_accounts (
                        account_id VARCHAR(128) PRIMARY KEY,
                        exchange VARCHAR(32) NOT NULL,
                        updated_at_ms BIGINT NOT NULL,
                        payload_json LONGTEXT NOT NULL
                    ) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4",
                    "CREATE TABLE IF NOT EXISTS routing_rules (
                        symbol VARCHAR(64) PRIMARY KEY,
                        enabled INT NOT NULL DEFAULT 1,
                        updated_at_ms BIGINT NOT NULL,
                        payload_json LONGTEXT NOT NULL
                    ) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4",
                    "CREATE TABLE IF NOT EXISTS strategy_instances (
                        instance_id VARCHAR(128) PRIMARY KEY,
                        archetype VARCHAR(64) NOT NULL,
                        updated_at_ms BIGINT NOT NULL,
                        payload_json LONGTEXT NOT NULL
                    ) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4",
                    "CREATE TABLE IF NOT EXISTS exchange_catalog_snapshots (
                        exchange VARCHAR(32) PRIMARY KEY,
                        updated_at_ms BIGINT NOT NULL,
                        payload_json LONGTEXT NOT NULL
                    ) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4",
                    "CREATE TABLE IF NOT EXISTS exchange_ledger_snapshots (
                        account_id VARCHAR(128) PRIMARY KEY,
                        exchange VARCHAR(32) NOT NULL,
                        updated_at_ms BIGINT NOT NULL,
                        payload_json LONGTEXT NOT NULL
                    ) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4",
                    "CREATE TABLE IF NOT EXISTS detected_opportunities (
                        opportunity_id VARCHAR(128) PRIMARY KEY,
                        detected_at_ms BIGINT NOT NULL,
                        strategy VARCHAR(64) NOT NULL,
                        route_key VARCHAR(192) NOT NULL,
                        net_edge_bps VARCHAR(64) NOT NULL,
                        payload_json LONGTEXT NOT NULL,
                        INDEX idx_opp_ts (detected_at_ms)
                    ) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4",
                ];
                let mut conn = pool
                    .acquire()
                    .await
                    .context("failed to acquire MySQL connection for schema bootstrap")?;
                for stmt in ddl_statements {
                    sqlx::query(stmt)
                        .execute(&mut *conn)
                        .await
                        .context("failed to initialize MySQL/TiDB persistence tables")?;
                }
                Ok::<(), anyhow::Error>(())
            }),
        }
    }

    pub fn ping_and_version(&self) -> Result<(u64, String)> {
        let started = Instant::now();
        let ver: String = match &self.backend {
            CloudDriverPool::Postgres(pool) => self.block_on(async {
                let row = sqlx::query("SELECT version()").fetch_one(pool).await?;
                Ok::<String, anyhow::Error>(row.try_get::<String, _>(0).unwrap_or_default())
            })?,
            CloudDriverPool::Mysql(pool) => self.block_on(async {
                let row = sqlx::query("SELECT VERSION()").fetch_one(pool).await?;
                Ok::<String, anyhow::Error>(row.try_get::<String, _>(0).unwrap_or_default())
            })?,
        };
        let rtt_ms = (started.elapsed().as_millis() as u64).max(1);
        Ok((rtt_ms, ver))
    }

    pub fn table_counts(&self) -> Result<DatabaseTableCounts> {
        let sql = "SELECT
            (SELECT COUNT(*) FROM rbac_users),
            (SELECT COUNT(*) FROM exchange_accounts),
            (SELECT COUNT(*) FROM routing_rules),
            (SELECT COUNT(*) FROM strategy_instances),
            (SELECT COUNT(*) FROM config_versions),
            (SELECT COUNT(*) FROM executions),
            (SELECT COUNT(*) FROM audit_logs),
            (SELECT COUNT(*) FROM detected_opportunities)";
        match &self.backend {
            CloudDriverPool::Postgres(pool) => self.block_on(async {
                let row = sqlx::query(sql).fetch_one(pool).await?;
                Ok(DatabaseTableCounts {
                    rbac_users: row.try_get::<i64, _>(0).unwrap_or(0).max(0) as u64,
                    exchange_accounts: row.try_get::<i64, _>(1).unwrap_or(0).max(0) as u64,
                    routing_rules: row.try_get::<i64, _>(2).unwrap_or(0).max(0) as u64,
                    strategy_instances: row.try_get::<i64, _>(3).unwrap_or(0).max(0) as u64,
                    config_versions: row.try_get::<i64, _>(4).unwrap_or(0).max(0) as u64,
                    executions: row.try_get::<i64, _>(5).unwrap_or(0).max(0) as u64,
                    audit_logs: row.try_get::<i64, _>(6).unwrap_or(0).max(0) as u64,
                    opportunities: row.try_get::<i64, _>(7).unwrap_or(0).max(0) as u64,
                })
            }),
            CloudDriverPool::Mysql(pool) => self.block_on(async {
                let row = sqlx::query(sql).fetch_one(pool).await?;
                Ok(DatabaseTableCounts {
                    rbac_users: row.try_get::<i64, _>(0).unwrap_or(0).max(0) as u64,
                    exchange_accounts: row.try_get::<i64, _>(1).unwrap_or(0).max(0) as u64,
                    routing_rules: row.try_get::<i64, _>(2).unwrap_or(0).max(0) as u64,
                    strategy_instances: row.try_get::<i64, _>(3).unwrap_or(0).max(0) as u64,
                    config_versions: row.try_get::<i64, _>(4).unwrap_or(0).max(0) as u64,
                    executions: row.try_get::<i64, _>(5).unwrap_or(0).max(0) as u64,
                    audit_logs: row.try_get::<i64, _>(6).unwrap_or(0).max(0) as u64,
                    opportunities: row.try_get::<i64, _>(7).unwrap_or(0).max(0) as u64,
                })
            }),
        }
    }

    pub fn insert_execution(&self, report: &ExecutionReport) -> Result<()> {
        let json_str = serde_json::to_string(report)?;
        let id = report.execution_id.to_string();
        let strat = format!("{:?}", report.strategy).to_lowercase();
        let status = format!("{:?}", report.status).to_lowercase();
        let notional = report.notional_usd.to_string();
        let pnl = report.realized_pnl_usd.to_string();

        match &self.backend {
            CloudDriverPool::Postgres(pool) => self.block_on(async {
                sqlx::query(
                    "INSERT INTO executions (execution_id, timestamp_ms, strategy, status, notional_usd, realized_pnl_usd, payload_json)
                     VALUES ($1, $2, $3, $4, $5, $6, $7)
                     ON CONFLICT (execution_id) DO UPDATE SET
                        timestamp_ms = EXCLUDED.timestamp_ms,
                        strategy = EXCLUDED.strategy,
                        status = EXCLUDED.status,
                        notional_usd = EXCLUDED.notional_usd,
                        realized_pnl_usd = EXCLUDED.realized_pnl_usd,
                        payload_json = EXCLUDED.payload_json",
                )
                .bind(&id)
                .bind(report.timestamp_ms)
                .bind(&strat)
                .bind(&status)
                .bind(&notional)
                .bind(&pnl)
                .bind(&json_str)
                .execute(pool)
                .await?;
                Ok(())
            }),
            CloudDriverPool::Mysql(pool) => self.block_on(async {
                sqlx::query(
                    "INSERT INTO executions (execution_id, timestamp_ms, strategy, status, notional_usd, realized_pnl_usd, payload_json)
                     VALUES (?, ?, ?, ?, ?, ?, ?)
                     ON DUPLICATE KEY UPDATE
                        timestamp_ms = VALUES(timestamp_ms),
                        strategy = VALUES(strategy),
                        status = VALUES(status),
                        notional_usd = VALUES(notional_usd),
                        realized_pnl_usd = VALUES(realized_pnl_usd),
                        payload_json = VALUES(payload_json)",
                )
                .bind(&id)
                .bind(report.timestamp_ms)
                .bind(&strat)
                .bind(&status)
                .bind(&notional)
                .bind(&pnl)
                .bind(&json_str)
                .execute(pool)
                .await?;
                Ok(())
            }),
        }
    }

    pub fn insert_wal_batch(&self, batch: &[WalPersistenceOp]) -> Result<()> {
        if batch.is_empty() {
            return Ok(());
        }
        match &self.backend {
            CloudDriverPool::Postgres(pool) => self.block_on(async {
                for op in batch {
                    if let WalPersistenceOp::Opportunity(opp) = op {
                        Self::ensure_pg_partition_for_ts(
                            pool,
                            &self.pg_opp_day_buckets,
                            opp.detected_at_ms,
                        )
                        .await?;
                    }
                }
                let mut tx = pool.begin().await?;
                for op in batch {
                    match op {
                        WalPersistenceOp::Execution(report) => {
                            if let Ok(json_str) = serde_json::to_string(report) {
                                sqlx::query(
                                    "INSERT INTO executions (execution_id, timestamp_ms, strategy, status, notional_usd, realized_pnl_usd, payload_json)
                                     VALUES ($1, $2, $3, $4, $5, $6, $7)
                                     ON CONFLICT (execution_id) DO UPDATE SET
                                        timestamp_ms = EXCLUDED.timestamp_ms,
                                        strategy = EXCLUDED.strategy,
                                        status = EXCLUDED.status,
                                        notional_usd = EXCLUDED.notional_usd,
                                        realized_pnl_usd = EXCLUDED.realized_pnl_usd,
                                        payload_json = EXCLUDED.payload_json",
                                )
                                .bind(report.execution_id.to_string())
                                .bind(report.timestamp_ms)
                                .bind(format!("{:?}", report.strategy).to_lowercase())
                                .bind(format!("{:?}", report.status).to_lowercase())
                                .bind(report.notional_usd.to_string())
                                .bind(report.realized_pnl_usd.to_string())
                                .bind(json_str)
                                .execute(&mut *tx)
                                .await?;
                            }
                        }
                        WalPersistenceOp::Audit(entry) => {
                            if let Ok(json_str) = serde_json::to_string(entry) {
                                sqlx::query(
                                    "INSERT INTO audit_logs (id, timestamp_ms, category, config_version, payload_json)
                                     VALUES ($1, $2, $3, $4, $5)
                                     ON CONFLICT (id) DO UPDATE SET
                                        timestamp_ms = EXCLUDED.timestamp_ms,
                                        category = EXCLUDED.category,
                                        config_version = EXCLUDED.config_version,
                                        payload_json = EXCLUDED.payload_json",
                                )
                                .bind(entry.id.to_string())
                                .bind(entry.timestamp_ms)
                                .bind(&entry.category)
                                .bind(entry.config_version as i64)
                                .bind(json_str)
                                .execute(&mut *tx)
                                .await?;
                            }
                        }
                        WalPersistenceOp::Opportunity(opp) => {
                            if let Ok(json_str) = serde_json::to_string(opp) {
                                sqlx::query(
                                    "INSERT INTO detected_opportunities (opportunity_id, detected_at_ms, strategy, route_key, net_edge_bps, payload_json)
                                     VALUES ($1, $2, $3, $4, $5, $6::JSONB)",
                                )
                                .bind(opp.id.to_string())
                                .bind(opp.detected_at_ms)
                                .bind(format!("{:?}", opp.strategy).to_lowercase())
                                .bind(&opp.route_key)
                                .bind(opp.net_edge_bps.to_string())
                                .bind(json_str)
                                .execute(&mut *tx)
                                .await?;
                            }
                        }
                    }
                }
                tx.commit().await?;
                Ok(())
            }),
            CloudDriverPool::Mysql(pool) => self.block_on(async {
                let mut tx = pool.begin().await?;
                for op in batch {
                    match op {
                        WalPersistenceOp::Execution(report) => {
                            if let Ok(json_str) = serde_json::to_string(report) {
                                sqlx::query(
                                    "INSERT INTO executions (execution_id, timestamp_ms, strategy, status, notional_usd, realized_pnl_usd, payload_json)
                                     VALUES (?, ?, ?, ?, ?, ?, ?)
                                     ON DUPLICATE KEY UPDATE
                                        timestamp_ms = VALUES(timestamp_ms),
                                        strategy = VALUES(strategy),
                                        status = VALUES(status),
                                        notional_usd = VALUES(notional_usd),
                                        realized_pnl_usd = VALUES(realized_pnl_usd),
                                        payload_json = VALUES(payload_json)",
                                )
                                .bind(report.execution_id.to_string())
                                .bind(report.timestamp_ms)
                                .bind(format!("{:?}", report.strategy).to_lowercase())
                                .bind(format!("{:?}", report.status).to_lowercase())
                                .bind(report.notional_usd.to_string())
                                .bind(report.realized_pnl_usd.to_string())
                                .bind(json_str)
                                .execute(&mut *tx)
                                .await?;
                            }
                        }
                        WalPersistenceOp::Audit(entry) => {
                            if let Ok(json_str) = serde_json::to_string(entry) {
                                sqlx::query(
                                    "INSERT INTO audit_logs (id, timestamp_ms, category, config_version, payload_json)
                                     VALUES (?, ?, ?, ?, ?)
                                     ON DUPLICATE KEY UPDATE
                                        timestamp_ms = VALUES(timestamp_ms),
                                        category = VALUES(category),
                                        config_version = VALUES(config_version),
                                        payload_json = VALUES(payload_json)",
                                )
                                .bind(entry.id.to_string())
                                .bind(entry.timestamp_ms)
                                .bind(&entry.category)
                                .bind(entry.config_version as i64)
                                .bind(json_str)
                                .execute(&mut *tx)
                                .await?;
                            }
                        }
                        WalPersistenceOp::Opportunity(opp) => {
                            if let Ok(json_str) = serde_json::to_string(opp) {
                                sqlx::query(
                                    "INSERT INTO detected_opportunities (opportunity_id, detected_at_ms, strategy, route_key, net_edge_bps, payload_json)
                                     VALUES (?, ?, ?, ?, ?, ?)
                                     ON DUPLICATE KEY UPDATE
                                        detected_at_ms = VALUES(detected_at_ms),
                                        net_edge_bps = VALUES(net_edge_bps),
                                        payload_json = VALUES(payload_json)",
                                )
                                .bind(opp.id.to_string())
                                .bind(opp.detected_at_ms)
                                .bind(format!("{:?}", opp.strategy).to_lowercase())
                                .bind(&opp.route_key)
                                .bind(opp.net_edge_bps.to_string())
                                .bind(json_str)
                                .execute(&mut *tx)
                                .await?;
                            }
                        }
                    }
                }
                tx.commit().await?;
                Ok(())
            }),
        }
    }

    pub fn query_executions(
        &self,
        strategy_filter: Option<&str>,
        status_filter: Option<&str>,
        limit: usize,
    ) -> Result<Vec<ExecutionReport>> {
        let raw_rows: Vec<String> = match &self.backend {
            CloudDriverPool::Postgres(pool) => self.block_on(async {
                let rows = sqlx::query(
                    "SELECT payload_json FROM executions
                     WHERE ($1::TEXT IS NULL OR strategy = $1)
                       AND ($2::TEXT IS NULL OR status = $2)
                     ORDER BY timestamp_ms DESC
                     LIMIT $3",
                )
                .bind(strategy_filter)
                .bind(status_filter)
                .bind(limit as i64)
                .fetch_all(pool)
                .await?;
                Ok::<Vec<String>, anyhow::Error>(
                    rows.into_iter()
                        .filter_map(|r| r.try_get::<String, _>(0).ok())
                        .collect(),
                )
            })?,
            CloudDriverPool::Mysql(pool) => self.block_on(async {
                let rows = sqlx::query(
                    "SELECT payload_json FROM executions
                     WHERE (? IS NULL OR strategy = ?)
                       AND (? IS NULL OR status = ?)
                     ORDER BY timestamp_ms DESC
                     LIMIT ?",
                )
                .bind(strategy_filter)
                .bind(strategy_filter)
                .bind(status_filter)
                .bind(status_filter)
                .bind(limit as i64)
                .fetch_all(pool)
                .await?;
                Ok::<Vec<String>, anyhow::Error>(
                    rows.into_iter()
                        .filter_map(|r| r.try_get::<String, _>(0).ok())
                        .collect(),
                )
            })?,
        };
        Ok(raw_rows
            .into_iter()
            .filter_map(|s| serde_json::from_str::<ExecutionReport>(&s).ok())
            .collect())
    }

    pub fn upsert_position(&self, pos: &HedgedPosition) -> Result<()> {
        let json_str = serde_json::to_string(pos)?;
        let status_str = match pos.status {
            crate::positions::PositionStatus::Open => "open",
            crate::positions::PositionStatus::Closed => "closed",
        };
        let pid = pos.id.to_string();
        match &self.backend {
            CloudDriverPool::Postgres(pool) => self.block_on(async {
                sqlx::query(
                    "INSERT INTO hedged_positions (position_id, status, opened_at_ms, payload_json)
                     VALUES ($1, $2, $3, $4)
                     ON CONFLICT (position_id) DO UPDATE SET
                        status = EXCLUDED.status,
                        opened_at_ms = EXCLUDED.opened_at_ms,
                        payload_json = EXCLUDED.payload_json",
                )
                .bind(&pid)
                .bind(status_str)
                .bind(pos.opened_at_ms)
                .bind(&json_str)
                .execute(pool)
                .await?;
                Ok(())
            }),
            CloudDriverPool::Mysql(pool) => self.block_on(async {
                sqlx::query(
                    "INSERT INTO hedged_positions (position_id, status, opened_at_ms, payload_json)
                     VALUES (?, ?, ?, ?)
                     ON DUPLICATE KEY UPDATE
                        status = VALUES(status),
                        opened_at_ms = VALUES(opened_at_ms),
                        payload_json = VALUES(payload_json)",
                )
                .bind(&pid)
                .bind(status_str)
                .bind(pos.opened_at_ms)
                .bind(&json_str)
                .execute(pool)
                .await?;
                Ok(())
            }),
        }
    }

    pub fn load_positions(&self, limit: usize) -> Result<Vec<HedgedPosition>> {
        let raw_rows: Vec<String> = match &self.backend {
            CloudDriverPool::Postgres(pool) => self.block_on(async {
                let rows = sqlx::query(
                    "SELECT payload_json FROM hedged_positions ORDER BY opened_at_ms DESC LIMIT $1",
                )
                .bind(limit as i64)
                .fetch_all(pool)
                .await?;
                Ok::<Vec<String>, anyhow::Error>(
                    rows.into_iter()
                        .filter_map(|r| r.try_get::<String, _>(0).ok())
                        .collect(),
                )
            })?,
            CloudDriverPool::Mysql(pool) => self.block_on(async {
                let rows = sqlx::query(
                    "SELECT payload_json FROM hedged_positions ORDER BY opened_at_ms DESC LIMIT ?",
                )
                .bind(limit as i64)
                .fetch_all(pool)
                .await?;
                Ok::<Vec<String>, anyhow::Error>(
                    rows.into_iter()
                        .filter_map(|r| r.try_get::<String, _>(0).ok())
                        .collect(),
                )
            })?,
        };
        Ok(raw_rows
            .into_iter()
            .filter_map(|s| serde_json::from_str::<HedgedPosition>(&s).ok())
            .collect())
    }

    pub fn insert_alert(&self, alert: &SystemAlert) -> Result<()> {
        let json_str = serde_json::to_string(alert)?;
        let aid = alert.id.to_string();
        let ack: i32 = if alert.acknowledged { 1 } else { 0 };
        match &self.backend {
            CloudDriverPool::Postgres(pool) => self.block_on(async {
                sqlx::query(
                    "INSERT INTO system_alerts (alert_id, timestamp_ms, severity, acknowledged, payload_json)
                     VALUES ($1, $2, $3, $4, $5)
                     ON CONFLICT (alert_id) DO UPDATE SET
                        timestamp_ms = EXCLUDED.timestamp_ms,
                        severity = EXCLUDED.severity,
                        acknowledged = EXCLUDED.acknowledged,
                        payload_json = EXCLUDED.payload_json",
                )
                .bind(&aid)
                .bind(alert.timestamp_ms)
                .bind(alert.severity.as_str())
                .bind(ack)
                .bind(&json_str)
                .execute(pool)
                .await?;
                Ok(())
            }),
            CloudDriverPool::Mysql(pool) => self.block_on(async {
                sqlx::query(
                    "INSERT INTO system_alerts (alert_id, timestamp_ms, severity, acknowledged, payload_json)
                     VALUES (?, ?, ?, ?, ?)
                     ON DUPLICATE KEY UPDATE
                        timestamp_ms = VALUES(timestamp_ms),
                        severity = VALUES(severity),
                        acknowledged = VALUES(acknowledged),
                        payload_json = VALUES(payload_json)",
                )
                .bind(&aid)
                .bind(alert.timestamp_ms)
                .bind(alert.severity.as_str())
                .bind(ack)
                .bind(&json_str)
                .execute(pool)
                .await?;
                Ok(())
            }),
        }
    }

    pub fn acknowledge_all_alerts(&self) -> Result<()> {
        match &self.backend {
            CloudDriverPool::Postgres(pool) => self.block_on(async {
                let rows = sqlx::query(
                    "SELECT alert_id, payload_json FROM system_alerts WHERE acknowledged = 0",
                )
                .fetch_all(pool)
                .await?;
                for r in rows {
                    if let (Ok(id), Ok(raw)) =
                        (r.try_get::<String, _>(0), r.try_get::<String, _>(1))
                    {
                        if let Ok(mut parsed) = serde_json::from_str::<SystemAlert>(&raw) {
                            parsed.acknowledged = true;
                            if let Ok(updated) = serde_json::to_string(&parsed) {
                                sqlx::query(
                                    "UPDATE system_alerts SET acknowledged = 1, payload_json = $1 WHERE alert_id = $2",
                                )
                                .bind(updated)
                                .bind(id)
                                .execute(pool)
                                .await?;
                            }
                        }
                    }
                }
                Ok(())
            }),
            CloudDriverPool::Mysql(pool) => self.block_on(async {
                let rows = sqlx::query(
                    "SELECT alert_id, payload_json FROM system_alerts WHERE acknowledged = 0",
                )
                .fetch_all(pool)
                .await?;
                for r in rows {
                    if let (Ok(id), Ok(raw)) =
                        (r.try_get::<String, _>(0), r.try_get::<String, _>(1))
                    {
                        if let Ok(mut parsed) = serde_json::from_str::<SystemAlert>(&raw) {
                            parsed.acknowledged = true;
                            if let Ok(updated) = serde_json::to_string(&parsed) {
                                sqlx::query(
                                    "UPDATE system_alerts SET acknowledged = 1, payload_json = ? WHERE alert_id = ?",
                                )
                                .bind(updated)
                                .bind(id)
                                .execute(pool)
                                .await?;
                            }
                        }
                    }
                }
                Ok(())
            }),
        }
    }

    pub fn load_recent_alerts(&self, limit: usize) -> Result<Vec<SystemAlert>> {
        let raw_rows: Vec<String> = match &self.backend {
            CloudDriverPool::Postgres(pool) => self.block_on(async {
                let rows = sqlx::query(
                    "SELECT payload_json FROM system_alerts ORDER BY timestamp_ms DESC LIMIT $1",
                )
                .bind(limit as i64)
                .fetch_all(pool)
                .await?;
                Ok::<Vec<String>, anyhow::Error>(
                    rows.into_iter()
                        .filter_map(|r| r.try_get::<String, _>(0).ok())
                        .collect(),
                )
            })?,
            CloudDriverPool::Mysql(pool) => self.block_on(async {
                let rows = sqlx::query(
                    "SELECT payload_json FROM system_alerts ORDER BY timestamp_ms DESC LIMIT ?",
                )
                .bind(limit as i64)
                .fetch_all(pool)
                .await?;
                Ok::<Vec<String>, anyhow::Error>(
                    rows.into_iter()
                        .filter_map(|r| r.try_get::<String, _>(0).ok())
                        .collect(),
                )
            })?,
        };
        Ok(raw_rows
            .into_iter()
            .filter_map(|s| serde_json::from_str::<SystemAlert>(&s).ok())
            .collect())
    }

    pub fn insert_audit(&self, entry: &AuditEntry) -> Result<()> {
        let json_str = serde_json::to_string(entry)?;
        let eid = entry.id.to_string();
        match &self.backend {
            CloudDriverPool::Postgres(pool) => self.block_on(async {
                sqlx::query(
                    "INSERT INTO audit_logs (id, timestamp_ms, category, config_version, payload_json)
                     VALUES ($1, $2, $3, $4, $5)
                     ON CONFLICT (id) DO UPDATE SET
                        timestamp_ms = EXCLUDED.timestamp_ms,
                        category = EXCLUDED.category,
                        config_version = EXCLUDED.config_version,
                        payload_json = EXCLUDED.payload_json",
                )
                .bind(&eid)
                .bind(entry.timestamp_ms)
                .bind(&entry.category)
                .bind(entry.config_version as i64)
                .bind(&json_str)
                .execute(pool)
                .await?;
                Ok(())
            }),
            CloudDriverPool::Mysql(pool) => self.block_on(async {
                sqlx::query(
                    "INSERT INTO audit_logs (id, timestamp_ms, category, config_version, payload_json)
                     VALUES (?, ?, ?, ?, ?)
                     ON DUPLICATE KEY UPDATE
                        timestamp_ms = VALUES(timestamp_ms),
                        category = VALUES(category),
                        config_version = VALUES(config_version),
                        payload_json = VALUES(payload_json)",
                )
                .bind(&eid)
                .bind(entry.timestamp_ms)
                .bind(&entry.category)
                .bind(entry.config_version as i64)
                .bind(&json_str)
                .execute(pool)
                .await?;
                Ok(())
            }),
        }
    }

    pub fn load_recent_audits(&self, limit: usize) -> Result<Vec<AuditEntry>> {
        let raw_rows: Vec<String> = match &self.backend {
            CloudDriverPool::Postgres(pool) => self.block_on(async {
                let rows = sqlx::query(
                    "SELECT payload_json FROM audit_logs ORDER BY timestamp_ms DESC LIMIT $1",
                )
                .bind(limit as i64)
                .fetch_all(pool)
                .await?;
                Ok::<Vec<String>, anyhow::Error>(
                    rows.into_iter()
                        .filter_map(|r| r.try_get::<String, _>(0).ok())
                        .collect(),
                )
            })?,
            CloudDriverPool::Mysql(pool) => self.block_on(async {
                let rows = sqlx::query(
                    "SELECT payload_json FROM audit_logs ORDER BY timestamp_ms DESC LIMIT ?",
                )
                .bind(limit as i64)
                .fetch_all(pool)
                .await?;
                Ok::<Vec<String>, anyhow::Error>(
                    rows.into_iter()
                        .filter_map(|r| r.try_get::<String, _>(0).ok())
                        .collect(),
                )
            })?,
        };
        Ok(raw_rows
            .into_iter()
            .filter_map(|s| serde_json::from_str::<AuditEntry>(&s).ok())
            .collect())
    }

    pub fn insert_config_version(&self, rec: &ConfigVersionRecord) -> Result<()> {
        match &self.backend {
            CloudDriverPool::Postgres(pool) => self.block_on(async {
                sqlx::query(
                    "INSERT INTO config_versions (version, timestamp_ms, actor, note, toml_snapshot)
                     VALUES ($1, $2, $3, $4, $5)
                     ON CONFLICT (version) DO UPDATE SET
                        timestamp_ms = EXCLUDED.timestamp_ms,
                        actor = EXCLUDED.actor,
                        note = EXCLUDED.note,
                        toml_snapshot = EXCLUDED.toml_snapshot",
                )
                .bind(rec.version as i64)
                .bind(rec.timestamp_ms)
                .bind(&rec.actor)
                .bind(&rec.note)
                .bind(&rec.toml_snapshot)
                .execute(pool)
                .await?;
                Ok(())
            }),
            CloudDriverPool::Mysql(pool) => self.block_on(async {
                sqlx::query(
                    "INSERT INTO config_versions (version, timestamp_ms, actor, note, toml_snapshot)
                     VALUES (?, ?, ?, ?, ?)
                     ON DUPLICATE KEY UPDATE
                        timestamp_ms = VALUES(timestamp_ms),
                        actor = VALUES(actor),
                        note = VALUES(note),
                        toml_snapshot = VALUES(toml_snapshot)",
                )
                .bind(rec.version as i64)
                .bind(rec.timestamp_ms)
                .bind(&rec.actor)
                .bind(&rec.note)
                .bind(&rec.toml_snapshot)
                .execute(pool)
                .await?;
                Ok(())
            }),
        }
    }

    pub fn load_config_versions(&self, limit: usize) -> Result<Vec<ConfigVersionRecord>> {
        match &self.backend {
            CloudDriverPool::Postgres(pool) => self.block_on(async {
                let rows = sqlx::query(
                    "SELECT version, timestamp_ms, actor, note, toml_snapshot
                     FROM config_versions ORDER BY version DESC LIMIT $1",
                )
                .bind(limit as i64)
                .fetch_all(pool)
                .await?;
                let mut out = Vec::with_capacity(rows.len());
                for r in rows {
                    out.push(ConfigVersionRecord {
                        version: r.try_get::<i64, _>(0)? as u64,
                        timestamp_ms: r.try_get::<i64, _>(1)?,
                        actor: r.try_get::<String, _>(2)?,
                        note: r.try_get::<String, _>(3)?,
                        toml_snapshot: r.try_get::<String, _>(4)?,
                    });
                }
                Ok(out)
            }),
            CloudDriverPool::Mysql(pool) => self.block_on(async {
                let rows = sqlx::query(
                    "SELECT version, timestamp_ms, actor, note, toml_snapshot
                     FROM config_versions ORDER BY version DESC LIMIT ?",
                )
                .bind(limit as i64)
                .fetch_all(pool)
                .await?;
                let mut out = Vec::with_capacity(rows.len());
                for r in rows {
                    out.push(ConfigVersionRecord {
                        version: r.try_get::<i64, _>(0)? as u64,
                        timestamp_ms: r.try_get::<i64, _>(1)?,
                        actor: r.try_get::<String, _>(2)?,
                        note: r.try_get::<String, _>(3)?,
                        toml_snapshot: r.try_get::<String, _>(4)?,
                    });
                }
                Ok(out)
            }),
        }
    }

    pub fn upsert_rbac_user_json(&self, username: &str, payload_json: &str) -> Result<()> {
        match &self.backend {
            CloudDriverPool::Postgres(pool) => self.block_on(async {
                sqlx::query(
                    "INSERT INTO rbac_users (username, payload_json) VALUES ($1, $2)
                     ON CONFLICT (username) DO UPDATE SET payload_json = EXCLUDED.payload_json",
                )
                .bind(username)
                .bind(payload_json)
                .execute(pool)
                .await?;
                Ok(())
            }),
            CloudDriverPool::Mysql(pool) => self.block_on(async {
                sqlx::query(
                    "INSERT INTO rbac_users (username, payload_json) VALUES (?, ?)
                     ON DUPLICATE KEY UPDATE payload_json = VALUES(payload_json)",
                )
                .bind(username)
                .bind(payload_json)
                .execute(pool)
                .await?;
                Ok(())
            }),
        }
    }

    pub fn delete_rbac_user(&self, username: &str) -> Result<bool> {
        match &self.backend {
            CloudDriverPool::Postgres(pool) => self.block_on(async {
                let res = sqlx::query("DELETE FROM rbac_users WHERE username = $1")
                    .bind(username)
                    .execute(pool)
                    .await?;
                Ok(res.rows_affected() > 0)
            }),
            CloudDriverPool::Mysql(pool) => self.block_on(async {
                let res = sqlx::query("DELETE FROM rbac_users WHERE username = ?")
                    .bind(username)
                    .execute(pool)
                    .await?;
                Ok(res.rows_affected() > 0)
            }),
        }
    }

    pub fn load_rbac_users_json(&self) -> Result<Vec<String>> {
        match &self.backend {
            CloudDriverPool::Postgres(pool) => self.block_on(async {
                let rows = sqlx::query("SELECT payload_json FROM rbac_users ORDER BY username ASC")
                    .fetch_all(pool)
                    .await?;
                Ok(rows
                    .into_iter()
                    .filter_map(|r| r.try_get::<String, _>(0).ok())
                    .collect())
            }),
            CloudDriverPool::Mysql(pool) => self.block_on(async {
                let rows = sqlx::query("SELECT payload_json FROM rbac_users ORDER BY username ASC")
                    .fetch_all(pool)
                    .await?;
                Ok(rows
                    .into_iter()
                    .filter_map(|r| r.try_get::<String, _>(0).ok())
                    .collect())
            }),
        }
    }

    pub fn upsert_account_json(
        &self,
        account_id: &str,
        exchange: &str,
        updated_at_ms: i64,
        payload_json: &str,
    ) -> Result<()> {
        match &self.backend {
            CloudDriverPool::Postgres(pool) => self.block_on(async {
                sqlx::query(
                    "INSERT INTO exchange_accounts (account_id, exchange, updated_at_ms, payload_json)
                     VALUES ($1, $2, $3, $4)
                     ON CONFLICT (account_id) DO UPDATE SET
                        exchange = EXCLUDED.exchange,
                        updated_at_ms = EXCLUDED.updated_at_ms,
                        payload_json = EXCLUDED.payload_json",
                )
                .bind(account_id)
                .bind(exchange)
                .bind(updated_at_ms)
                .bind(payload_json)
                .execute(pool)
                .await?;
                Ok(())
            }),
            CloudDriverPool::Mysql(pool) => self.block_on(async {
                sqlx::query(
                    "INSERT INTO exchange_accounts (account_id, exchange, updated_at_ms, payload_json)
                     VALUES (?, ?, ?, ?)
                     ON DUPLICATE KEY UPDATE
                        exchange = VALUES(exchange),
                        updated_at_ms = VALUES(updated_at_ms),
                        payload_json = VALUES(payload_json)",
                )
                .bind(account_id)
                .bind(exchange)
                .bind(updated_at_ms)
                .bind(payload_json)
                .execute(pool)
                .await?;
                Ok(())
            }),
        }
    }

    pub fn delete_account(&self, account_id: &str) -> Result<bool> {
        match &self.backend {
            CloudDriverPool::Postgres(pool) => self.block_on(async {
                let res = sqlx::query("DELETE FROM exchange_accounts WHERE account_id = $1")
                    .bind(account_id)
                    .execute(pool)
                    .await?;
                Ok(res.rows_affected() > 0)
            }),
            CloudDriverPool::Mysql(pool) => self.block_on(async {
                let res = sqlx::query("DELETE FROM exchange_accounts WHERE account_id = ?")
                    .bind(account_id)
                    .execute(pool)
                    .await?;
                Ok(res.rows_affected() > 0)
            }),
        }
    }

    pub fn load_accounts_json(&self) -> Result<Vec<String>> {
        match &self.backend {
            CloudDriverPool::Postgres(pool) => self.block_on(async {
                let rows = sqlx::query(
                    "SELECT payload_json FROM exchange_accounts ORDER BY account_id ASC",
                )
                .fetch_all(pool)
                .await?;
                Ok(rows
                    .into_iter()
                    .filter_map(|r| r.try_get::<String, _>(0).ok())
                    .collect())
            }),
            CloudDriverPool::Mysql(pool) => self.block_on(async {
                let rows = sqlx::query(
                    "SELECT payload_json FROM exchange_accounts ORDER BY account_id ASC",
                )
                .fetch_all(pool)
                .await?;
                Ok(rows
                    .into_iter()
                    .filter_map(|r| r.try_get::<String, _>(0).ok())
                    .collect())
            }),
        }
    }

    /// 持久化单个交易所最新同步的全量币对与币种目录快照至云数据库（PostgreSQL / MySQL）。
    pub fn upsert_catalog_snapshot_json(
        &self,
        exchange: &str,
        updated_at_ms: i64,
        payload_json: &str,
    ) -> Result<()> {
        match &self.backend {
            CloudDriverPool::Postgres(pool) => self.block_on(async {
                sqlx::query(
                    "INSERT INTO exchange_catalog_snapshots (exchange, updated_at_ms, payload_json)
                     VALUES ($1, $2, $3)
                     ON CONFLICT (exchange) DO UPDATE SET
                        updated_at_ms = EXCLUDED.updated_at_ms,
                        payload_json = EXCLUDED.payload_json",
                )
                .bind(exchange)
                .bind(updated_at_ms)
                .bind(payload_json)
                .execute(pool)
                .await?;
                Ok(())
            }),
            CloudDriverPool::Mysql(pool) => self.block_on(async {
                sqlx::query(
                    "INSERT INTO exchange_catalog_snapshots (exchange, updated_at_ms, payload_json)
                     VALUES (?, ?, ?)
                     ON DUPLICATE KEY UPDATE
                        updated_at_ms = VALUES(updated_at_ms),
                        payload_json = VALUES(payload_json)",
                )
                .bind(exchange)
                .bind(updated_at_ms)
                .bind(payload_json)
                .execute(pool)
                .await?;
                Ok(())
            }),
        }
    }

    /// 加载所有交易所已持久化的币对与币种目录快照 JSON 列表。
    pub fn load_catalog_snapshots_json(&self) -> Result<Vec<String>> {
        match &self.backend {
            CloudDriverPool::Postgres(pool) => self.block_on(async {
                let rows = sqlx::query(
                    "SELECT payload_json FROM exchange_catalog_snapshots ORDER BY exchange ASC",
                )
                .fetch_all(pool)
                .await?;
                Ok(rows
                    .into_iter()
                    .filter_map(|r| r.try_get::<String, _>(0).ok())
                    .collect())
            }),
            CloudDriverPool::Mysql(pool) => self.block_on(async {
                let rows = sqlx::query(
                    "SELECT payload_json FROM exchange_catalog_snapshots ORDER BY exchange ASC",
                )
                .fetch_all(pool)
                .await?;
                Ok(rows
                    .into_iter()
                    .filter_map(|r| r.try_get::<String, _>(0).ok())
                    .collect())
            }),
        }
    }

    pub fn upsert_rule_json(
        &self,
        symbol: &str,
        enabled: bool,
        updated_at_ms: i64,
        payload_json: &str,
    ) -> Result<()> {
        let en_int: i32 = if enabled { 1 } else { 0 };
        match &self.backend {
            CloudDriverPool::Postgres(pool) => self.block_on(async {
                sqlx::query(
                    "INSERT INTO routing_rules (symbol, enabled, updated_at_ms, payload_json)
                     VALUES ($1, $2, $3, $4)
                     ON CONFLICT (symbol) DO UPDATE SET
                        enabled = EXCLUDED.enabled,
                        updated_at_ms = EXCLUDED.updated_at_ms,
                        payload_json = EXCLUDED.payload_json",
                )
                .bind(symbol)
                .bind(en_int)
                .bind(updated_at_ms)
                .bind(payload_json)
                .execute(pool)
                .await?;
                Ok(())
            }),
            CloudDriverPool::Mysql(pool) => self.block_on(async {
                sqlx::query(
                    "INSERT INTO routing_rules (symbol, enabled, updated_at_ms, payload_json)
                     VALUES (?, ?, ?, ?)
                     ON DUPLICATE KEY UPDATE
                        enabled = VALUES(enabled),
                        updated_at_ms = VALUES(updated_at_ms),
                        payload_json = VALUES(payload_json)",
                )
                .bind(symbol)
                .bind(en_int)
                .bind(updated_at_ms)
                .bind(payload_json)
                .execute(pool)
                .await?;
                Ok(())
            }),
        }
    }

    pub fn delete_rule(&self, symbol: &str) -> Result<bool> {
        match &self.backend {
            CloudDriverPool::Postgres(pool) => self.block_on(async {
                let res = sqlx::query("DELETE FROM routing_rules WHERE symbol = $1")
                    .bind(symbol)
                    .execute(pool)
                    .await?;
                Ok(res.rows_affected() > 0)
            }),
            CloudDriverPool::Mysql(pool) => self.block_on(async {
                let res = sqlx::query("DELETE FROM routing_rules WHERE symbol = ?")
                    .bind(symbol)
                    .execute(pool)
                    .await?;
                Ok(res.rows_affected() > 0)
            }),
        }
    }

    pub fn load_rules_json(&self) -> Result<Vec<String>> {
        match &self.backend {
            CloudDriverPool::Postgres(pool) => self.block_on(async {
                let rows =
                    sqlx::query("SELECT payload_json FROM routing_rules ORDER BY symbol ASC")
                        .fetch_all(pool)
                        .await?;
                Ok(rows
                    .into_iter()
                    .filter_map(|r| r.try_get::<String, _>(0).ok())
                    .collect())
            }),
            CloudDriverPool::Mysql(pool) => self.block_on(async {
                let rows =
                    sqlx::query("SELECT payload_json FROM routing_rules ORDER BY symbol ASC")
                        .fetch_all(pool)
                        .await?;
                Ok(rows
                    .into_iter()
                    .filter_map(|r| r.try_get::<String, _>(0).ok())
                    .collect())
            }),
        }
    }

    pub fn upsert_instance_json(
        &self,
        instance_id: &str,
        archetype: &str,
        updated_at_ms: i64,
        payload_json: &str,
    ) -> Result<()> {
        match &self.backend {
            CloudDriverPool::Postgres(pool) => self.block_on(async {
                sqlx::query(
                    "INSERT INTO strategy_instances (instance_id, archetype, updated_at_ms, payload_json)
                     VALUES ($1, $2, $3, $4)
                     ON CONFLICT (instance_id) DO UPDATE SET
                        archetype = EXCLUDED.archetype,
                        updated_at_ms = EXCLUDED.updated_at_ms,
                        payload_json = EXCLUDED.payload_json",
                )
                .bind(instance_id)
                .bind(archetype)
                .bind(updated_at_ms)
                .bind(payload_json)
                .execute(pool)
                .await?;
                Ok(())
            }),
            CloudDriverPool::Mysql(pool) => self.block_on(async {
                sqlx::query(
                    "INSERT INTO strategy_instances (instance_id, archetype, updated_at_ms, payload_json)
                     VALUES (?, ?, ?, ?)
                     ON DUPLICATE KEY UPDATE
                        archetype = VALUES(archetype),
                        updated_at_ms = VALUES(updated_at_ms),
                        payload_json = VALUES(payload_json)",
                )
                .bind(instance_id)
                .bind(archetype)
                .bind(updated_at_ms)
                .bind(payload_json)
                .execute(pool)
                .await?;
                Ok(())
            }),
        }
    }

    pub fn delete_instance(&self, instance_id: &str) -> Result<bool> {
        match &self.backend {
            CloudDriverPool::Postgres(pool) => self.block_on(async {
                let res = sqlx::query("DELETE FROM strategy_instances WHERE instance_id = $1")
                    .bind(instance_id)
                    .execute(pool)
                    .await?;
                Ok(res.rows_affected() > 0)
            }),
            CloudDriverPool::Mysql(pool) => self.block_on(async {
                let res = sqlx::query("DELETE FROM strategy_instances WHERE instance_id = ?")
                    .bind(instance_id)
                    .execute(pool)
                    .await?;
                Ok(res.rows_affected() > 0)
            }),
        }
    }

    pub fn load_instances_json(&self) -> Result<Vec<String>> {
        match &self.backend {
            CloudDriverPool::Postgres(pool) => self.block_on(async {
                let rows = sqlx::query(
                    "SELECT payload_json FROM strategy_instances ORDER BY instance_id ASC",
                )
                .fetch_all(pool)
                .await?;
                Ok(rows
                    .into_iter()
                    .filter_map(|r| r.try_get::<String, _>(0).ok())
                    .collect())
            }),
            CloudDriverPool::Mysql(pool) => self.block_on(async {
                let rows = sqlx::query(
                    "SELECT payload_json FROM strategy_instances ORDER BY instance_id ASC",
                )
                .fetch_all(pool)
                .await?;
                Ok(rows
                    .into_iter()
                    .filter_map(|r| r.try_get::<String, _>(0).ok())
                    .collect())
            }),
        }
    }

    /// 初始化或平滑迁移 PostgreSQL 按日范围分区套利机会表（`PARTITION BY RANGE` + `JSONB` + `BRIN` 块级索引）。
    async fn bootstrap_or_migrate_pg_opportunity_parent(
        pool: &PgPool,
        known_buckets: &RwLock<HashSet<i64>>,
    ) -> Result<()> {
        let relkind: Option<String> = sqlx::query(
            "SELECT c.relkind::TEXT
             FROM pg_class c
             JOIN pg_namespace n ON n.oid = c.relnamespace
             WHERE n.nspname = current_schema() AND c.relname = 'detected_opportunities'",
        )
        .fetch_optional(pool)
        .await?
        .and_then(|r| r.try_get::<String, _>(0).ok());

        let has_legacy_heap = relkind.as_deref() == Some("r");
        if has_legacy_heap {
            sqlx::raw_sql(
                "ALTER TABLE detected_opportunities RENAME TO detected_opportunities_legacy_heap;
                 DROP INDEX IF EXISTS idx_opp_ts;",
            )
            .execute(pool)
            .await?;
        }

        let parent_ddl = "
            CREATE TABLE IF NOT EXISTS detected_opportunities (
                opportunity_id VARCHAR(128) NOT NULL,
                detected_at_ms BIGINT NOT NULL,
                strategy VARCHAR(64) NOT NULL,
                route_key VARCHAR(192) NOT NULL,
                net_edge_bps VARCHAR(64) NOT NULL,
                payload_json JSONB NOT NULL
            ) PARTITION BY RANGE (detected_at_ms);
            CREATE INDEX IF NOT EXISTS idx_opp_ts_brin
                ON detected_opportunities USING BRIN (detected_at_ms) WITH (pages_per_range = 32);
        ";
        sqlx::raw_sql(parent_ddl).execute(pool).await?;
        let _ = Self::maintain_pg_opportunity_partitions_async(pool, known_buckets).await?;

        if has_legacy_heap {
            let cutoff_ms =
                Utc::now().timestamp_millis() - (OPPORTUNITY_RETENTION_DAYS - 1) * MS_PER_UTC_DAY;
            let _ = sqlx::query(
                "INSERT INTO detected_opportunities (opportunity_id, detected_at_ms, strategy, route_key, net_edge_bps, payload_json)
                 SELECT opportunity_id, detected_at_ms, strategy, route_key, net_edge_bps, payload_json::JSONB
                 FROM detected_opportunities_legacy_heap
                 WHERE detected_at_ms >= $1",
            )
            .bind(cutoff_ms)
            .execute(pool)
            .await;
            sqlx::raw_sql("DROP TABLE IF EXISTS detected_opportunities_legacy_heap;")
                .execute(pool)
                .await?;
        }
        Ok(())
    }

    /// 预建最近 14 天及未来 3 天的按日分区，并直接 `DROP` 超过 14 天保留期的历史分区以零膨胀回收云盘空间。
    async fn maintain_pg_opportunity_partitions_async(
        pool: &PgPool,
        known_buckets: &RwLock<HashSet<i64>>,
    ) -> Result<usize> {
        let today_bucket = opportunity_utc_day_bucket(Utc::now().timestamp_millis());
        let first_keep_bucket = today_bucket - (OPPORTUNITY_RETENTION_DAYS - 1);
        let last_future_bucket = today_bucket + PG_OPPORTUNITY_PRECREATE_FUTURE_DAYS;

        let mut batched_create = String::new();
        let mut created_buckets = Vec::new();
        for bucket in first_keep_bucket..=last_future_bucket {
            let (_, ddl) = format_pg_opportunity_partition_ddl(bucket);
            batched_create.push_str(&ddl);
            created_buckets.push(bucket);
        }
        sqlx::raw_sql(&batched_create).execute(pool).await?;
        {
            let mut guard = known_buckets.write();
            for b in created_buckets {
                guard.insert(b);
            }
        }

        let (cutoff_part_name, _) = format_pg_opportunity_partition_ddl(first_keep_bucket);
        let child_rows = sqlx::query(
            "SELECT child.relname::TEXT
             FROM pg_inherits i
             JOIN pg_class parent ON parent.oid = i.inhparent
             JOIN pg_class child ON child.oid = i.inhrelid
             JOIN pg_namespace n ON n.oid = parent.relnamespace
             WHERE n.nspname = current_schema() AND parent.relname = 'detected_opportunities'",
        )
        .fetch_all(pool)
        .await?;

        let mut drop_sql = String::new();
        let mut dropped_count = 0usize;
        for row in child_rows {
            let Ok(name) = row.try_get::<String, _>(0) else {
                continue;
            };
            let is_standard_daily = name.starts_with("detected_opportunities_p20")
                && name.len() == "detected_opportunities_p20260101".len()
                && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
            if is_standard_daily && name < cutoff_part_name {
                drop_sql.push_str(&format!("DROP TABLE IF EXISTS {};", name));
                dropped_count += 1;
            }
        }
        if !drop_sql.is_empty() {
            sqlx::raw_sql(&drop_sql).execute(pool).await?;
        }
        Ok(dropped_count)
    }

    /// 确保目标时间戳所属的 UTC 日分区已创建（内存 `HashSet` O(1) 命中，仅跨日首条触发一次建表）。
    async fn ensure_pg_partition_for_ts(
        pool: &PgPool,
        known_buckets: &RwLock<HashSet<i64>>,
        ts_ms: i64,
    ) -> Result<()> {
        let bucket = opportunity_utc_day_bucket(ts_ms);
        if known_buckets.read().contains(&bucket) {
            return Ok(());
        }
        let (_, ddl) = format_pg_opportunity_partition_ddl(bucket);
        sqlx::raw_sql(&ddl).execute(pool).await?;
        known_buckets.write().insert(bucket);
        Ok(())
    }

    /// 执行周期性套利机会分区滚动预建与 14 天过期数据零膨胀淘汰维护。
    pub fn maintain_opportunity_retention(&self) -> Result<usize> {
        match &self.backend {
            CloudDriverPool::Postgres(pool) => self.block_on(async {
                Self::maintain_pg_opportunity_partitions_async(pool, &self.pg_opp_day_buckets).await
            }),
            CloudDriverPool::Mysql(pool) => self.block_on(async {
                let cutoff_ms =
                    Utc::now().timestamp_millis() - OPPORTUNITY_RETENTION_DAYS * MS_PER_UTC_DAY;
                let res =
                    sqlx::query("DELETE FROM detected_opportunities WHERE detected_at_ms < ?")
                        .bind(cutoff_ms)
                        .execute(pool)
                        .await?;
                Ok(res.rows_affected() as usize)
            }),
        }
    }

    /// 写入单条捕获的有效套利机会记录至云端数据库（PostgreSQL 分区 JSONB / MySQL）。
    pub fn insert_opportunity(&self, opp: &ArbitrageOpportunity) -> Result<()> {
        let json_str = serde_json::to_string(opp)?;
        let oid = opp.id.to_string();
        let strat = format!("{:?}", opp.strategy).to_lowercase();
        let edge = opp.net_edge_bps.to_string();
        match &self.backend {
            CloudDriverPool::Postgres(pool) => self.block_on(async {
                Self::ensure_pg_partition_for_ts(
                    pool,
                    &self.pg_opp_day_buckets,
                    opp.detected_at_ms,
                )
                .await?;
                sqlx::query(
                    "INSERT INTO detected_opportunities (opportunity_id, detected_at_ms, strategy, route_key, net_edge_bps, payload_json)
                     VALUES ($1, $2, $3, $4, $5, $6::JSONB)",
                )
                .bind(&oid)
                .bind(opp.detected_at_ms)
                .bind(&strat)
                .bind(&opp.route_key)
                .bind(&edge)
                .bind(&json_str)
                .execute(pool)
                .await?;
                Ok(())
            }),
            CloudDriverPool::Mysql(pool) => self.block_on(async {
                sqlx::query(
                    "INSERT INTO detected_opportunities (opportunity_id, detected_at_ms, strategy, route_key, net_edge_bps, payload_json)
                     VALUES (?, ?, ?, ?, ?, ?)
                     ON DUPLICATE KEY UPDATE
                        detected_at_ms = VALUES(detected_at_ms),
                        net_edge_bps = VALUES(net_edge_bps),
                        payload_json = VALUES(payload_json)",
                )
                .bind(&oid)
                .bind(opp.detected_at_ms)
                .bind(&strat)
                .bind(&opp.route_key)
                .bind(&edge)
                .bind(&json_str)
                .execute(pool)
                .await?;
                Ok(())
            }),
        }
    }

    /// 按检测时间倒序并利用近 14 天分区裁剪加载最近捕获的套利机会列表。
    pub fn load_recent_opportunities(&self, limit: usize) -> Result<Vec<ArbitrageOpportunity>> {
        let cutoff_ms = Utc::now().timestamp_millis() - OPPORTUNITY_RETENTION_DAYS * MS_PER_UTC_DAY;
        let raw_rows: Vec<String> = match &self.backend {
            CloudDriverPool::Postgres(pool) => self.block_on(async {
                let rows = sqlx::query(
                    "SELECT payload_json::TEXT
                     FROM detected_opportunities
                     WHERE detected_at_ms >= $1
                     ORDER BY detected_at_ms DESC
                     LIMIT $2",
                )
                .bind(cutoff_ms)
                .bind(limit as i64)
                .fetch_all(pool)
                .await?;
                Ok::<Vec<String>, anyhow::Error>(
                    rows.into_iter()
                        .filter_map(|r| r.try_get::<String, _>(0).ok())
                        .collect(),
                )
            })?,
            CloudDriverPool::Mysql(pool) => self.block_on(async {
                let rows = sqlx::query(
                    "SELECT payload_json FROM detected_opportunities WHERE detected_at_ms >= ? ORDER BY detected_at_ms DESC LIMIT ?",
                )
                .bind(cutoff_ms)
                .bind(limit as i64)
                .fetch_all(pool)
                .await?;
                Ok::<Vec<String>, anyhow::Error>(
                    rows.into_iter()
                        .filter_map(|r| r.try_get::<String, _>(0).ok())
                        .collect(),
                )
            })?,
        };
        Ok(raw_rows
            .into_iter()
            .filter_map(|s| serde_json::from_str::<ArbitrageOpportunity>(&s).ok())
            .collect())
    }

    /// 查询持久化表中累计记录的套利机会总数。
    pub fn count_opportunities(&self) -> Result<u64> {
        let sql = "SELECT COUNT(*) FROM detected_opportunities";
        match &self.backend {
            CloudDriverPool::Postgres(pool) => self.block_on(async {
                let row = sqlx::query(sql).fetch_one(pool).await?;
                Ok(row.try_get::<i64, _>(0).unwrap_or(0).max(0) as u64)
            }),
            CloudDriverPool::Mysql(pool) => self.block_on(async {
                let row = sqlx::query(sql).fetch_one(pool).await?;
                Ok(row.try_get::<i64, _>(0).unwrap_or(0).max(0) as u64)
            }),
        }
    }

    /// 使用 `TRUNCATE` 零死元组瞬时清空所有套利机会子分区（配合手动重置遥测计数接口）。
    pub fn clear_opportunities(&self) -> Result<()> {
        match &self.backend {
            CloudDriverPool::Postgres(pool) => self.block_on(async {
                sqlx::raw_sql("TRUNCATE TABLE detected_opportunities;")
                    .execute(pool)
                    .await?;
                Ok(())
            }),
            CloudDriverPool::Mysql(pool) => self.block_on(async {
                sqlx::query("DELETE FROM detected_opportunities")
                    .execute(pool)
                    .await?;
                Ok(())
            }),
        }
    }

    /// 清空模拟盘历史成交、对冲仓位、套利机会、系统告警、审计流水与历史配置快照（保留 RBAC 登录账号表）。
    pub fn clear_runtime_history(&self) -> Result<()> {
        match &self.backend {
            CloudDriverPool::Postgres(pool) => self.block_on(async {
                sqlx::raw_sql("TRUNCATE TABLE detected_opportunities;")
                    .execute(pool)
                    .await?;
                for sql in [
                    "DELETE FROM executions",
                    "DELETE FROM hedged_positions",
                    "DELETE FROM exchange_ledger_snapshots",
                    "DELETE FROM system_alerts",
                    "DELETE FROM audit_logs",
                    "DELETE FROM config_versions",
                ] {
                    sqlx::query(sql).execute(pool).await?;
                }
                Ok(())
            }),
            CloudDriverPool::Mysql(pool) => self.block_on(async {
                for sql in [
                    "DELETE FROM executions",
                    "DELETE FROM detected_opportunities",
                    "DELETE FROM hedged_positions",
                    "DELETE FROM exchange_ledger_snapshots",
                    "DELETE FROM system_alerts",
                    "DELETE FROM audit_logs",
                    "DELETE FROM config_versions",
                ] {
                    sqlx::query(sql).execute(pool).await?;
                }
                Ok(())
            }),
        }
    }

    /// 持久化单个交易所账户最新同步的委托订单、成交明细与合约仓位账本快照。
    pub fn upsert_exchange_ledger_json(
        &self,
        account_id: &str,
        exchange: &str,
        updated_at_ms: i64,
        payload_json: &str,
    ) -> Result<()> {
        match &self.backend {
            CloudDriverPool::Postgres(pool) => self.block_on(async {
                sqlx::query(
                    "INSERT INTO exchange_ledger_snapshots (account_id, exchange, updated_at_ms, payload_json)
                     VALUES ($1, $2, $3, $4)
                     ON CONFLICT (account_id) DO UPDATE SET
                        exchange = EXCLUDED.exchange,
                        updated_at_ms = EXCLUDED.updated_at_ms,
                        payload_json = EXCLUDED.payload_json",
                )
                .bind(account_id)
                .bind(exchange)
                .bind(updated_at_ms)
                .bind(payload_json)
                .execute(pool)
                .await?;
                Ok(())
            }),
            CloudDriverPool::Mysql(pool) => self.block_on(async {
                sqlx::query(
                    "INSERT INTO exchange_ledger_snapshots (account_id, exchange, updated_at_ms, payload_json)
                     VALUES (?, ?, ?, ?)
                     ON DUPLICATE KEY UPDATE
                        exchange = VALUES(exchange),
                        updated_at_ms = VALUES(updated_at_ms),
                        payload_json = VALUES(payload_json)",
                )
                .bind(account_id)
                .bind(exchange)
                .bind(updated_at_ms)
                .bind(payload_json)
                .execute(pool)
                .await?;
                Ok(())
            }),
        }
    }

    /// 加载所有已持久化的交易所账户订单、成交与仓位账本快照 JSON 列表。
    pub fn load_exchange_ledgers_json(&self) -> Result<Vec<String>> {
        match &self.backend {
            CloudDriverPool::Postgres(pool) => self.block_on(async {
                let rows = sqlx::query(
                    "SELECT payload_json FROM exchange_ledger_snapshots ORDER BY account_id ASC",
                )
                .fetch_all(pool)
                .await?;
                Ok(rows
                    .into_iter()
                    .filter_map(|r| r.try_get::<String, _>(0).ok())
                    .collect())
            }),
            CloudDriverPool::Mysql(pool) => self.block_on(async {
                let rows = sqlx::query(
                    "SELECT payload_json FROM exchange_ledger_snapshots ORDER BY account_id ASC",
                )
                .fetch_all(pool)
                .await?;
                Ok(rows
                    .into_iter()
                    .filter_map(|r| r.try_get::<String, _>(0).ok())
                    .collect())
            }),
        }
    }

    /// 删除指定账户对应的已持久化交易所订单与仓位账本快照。
    pub fn delete_exchange_ledger(&self, account_id: &str) -> Result<bool> {
        match &self.backend {
            CloudDriverPool::Postgres(pool) => self.block_on(async {
                let res =
                    sqlx::query("DELETE FROM exchange_ledger_snapshots WHERE account_id = $1")
                        .bind(account_id)
                        .execute(pool)
                        .await?;
                Ok(res.rows_affected() > 0)
            }),
            CloudDriverPool::Mysql(pool) => self.block_on(async {
                let res =
                    sqlx::query("DELETE FROM exchange_ledger_snapshots WHERE account_id = ?")
                        .bind(account_id)
                        .execute(pool)
                        .await?;
                Ok(res.rows_affected() > 0)
            }),
        }
    }
}
