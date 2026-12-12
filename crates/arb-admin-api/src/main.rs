use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::Result;
use clap::Parser;
use tokio::net::TcpListener;
use tokio::sync::watch;
use tracing::info;
use tracing_subscriber::EnvFilter;

use cex_arbitrage_system::engine::ArbitrageEngine;
use cex_arbitrage_system::market::{spawn_market_feeds, MarketFeedContext};
use cex_arbitrage_system::persistence::ConfigManager;
use cex_arbitrage_system::types::NodeRole;
use cex_arbitrage_system::web::build_router;

#[derive(Debug, Parser)]
#[command(
    name = "arb-admin-api",
    version = "4.0.0",
    about = "ArbitrageOS v4.0 Standalone Enterprise Admin Control-Plane & Worker Fleet Coordinator API (:8080)"
)]
struct CliArgs {
    /// Listen host address
    #[arg(long, default_value = "0.0.0.0")]
    host: String,

    /// Admin-API port (RBAC Governance, Encrypted Vault, Fleet Scheduler & Internal Cluster RPC)
    #[arg(long, default_value_t = 8080)]
    port: u16,

    /// Advertised Desk-API URL for cluster metadata
    #[arg(
        long,
        alias = "desk-api-origin",
        default_value = "http://127.0.0.1:8081"
    )]
    desk_api_url: String,

    /// Optional path to base TOML config
    #[arg(short, long)]
    config: Option<PathBuf>,

    /// Data directory for SQLite WAL database & runtime config persistence
    #[arg(long)]
    data_dir: Option<PathBuf>,

    /// Disable reference market feed on Control-Plane
    #[arg(long, default_value_t = false)]
    no_reference_feed: bool,

    /// One-shot cleanup of persisted demo accounts, demo strategies/rules, and simulated execution history
    #[arg(long, default_value_t = false)]
    purge_demo_data: bool,
}

/// 启动控制面异步网关，固定分配 6 个 Tokio 工作线程以保障 2 核云主机上高并发内部遥测与外部管理请求互不饥饿。
#[tokio::main(worker_threads = 6)]
async fn main() -> Result<()> {
    let _ = dotenvy::dotenv();
    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("info,cex_arbitrage_system=info,arb_admin_api=info"));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        .compact()
        .init();

    let args = CliArgs::parse();
    let (config_mgr, default_data_dir) =
        ConfigManager::load_with_runtime_persistence(args.config.as_deref())?;
    let data_dir = args.data_dir.unwrap_or(default_data_dir);
    config_mgr.update_with(false, |cfg| {
        cfg.server.host = args.host.clone();
        cfg.server.port = args.port;
        cfg.cluster.node_role = NodeRole::ControlPlane;
        Ok(())
    })?;

    let engine = ArbitrageEngine::try_new_with_persistence(config_mgr.clone(), Some(&data_dir))?;
    engine.observability.install_global_panic_hook();

    let strict_secrets = std::env::var("ARB_STRICT_SECRETS")
        .ok()
        .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
    if strict_secrets {
        if !engine.account_registry.is_using_custom_master_key() {
            anyhow::bail!(
                "ARB_STRICT_SECRETS=true: ARB_MASTER_KEY must be explicitly configured with a strong non-default secret"
            );
        }
        if engine.fleet.is_using_default_cluster_secret() {
            anyhow::bail!(
                "ARB_STRICT_SECRETS=true: ARB_CLUSTER_SECRET must be explicitly configured with a strong non-default secret"
            );
        }
    } else {
        if !engine.account_registry.is_using_custom_master_key() {
            tracing::warn!(
                "Security Notice: ARB_MASTER_KEY is using the local dev fallback — set ARB_MASTER_KEY in production .env"
            );
        }
        if engine.fleet.is_using_default_cluster_secret() {
            tracing::warn!(
                "Security Notice: ARB_CLUSTER_SECRET is using the local dev fallback — set ARB_CLUSTER_SECRET in production .env"
            );
        }
    }

    let keep_demo_users = std::env::var("ARB_SEED_DEMO_USERS")
        .ok()
        .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
    if !keep_demo_users {
        let disabled_demo_users = engine.rbac.disable_unmodified_demo_subaccounts();
        if disabled_demo_users > 0 {
            info!(
                disabled_demo_users = disabled_demo_users,
                "Automatically disabled unmodified default-password demo sub-accounts (risk/trader/auditor)"
            );
        }
    }
    if engine.rbac.is_default_admin_password_active() {
        tracing::warn!(
            "Security Notice: SuperAdmin account 'admin' still uses the initial password — change it immediately in Admin Console!"
        );
    }
    if args.purge_demo_data {
        let (acc_n, rule_n, inst_n) = engine.purge_demo_and_simulated_data()?;
        info!(
            removed_demo_accounts = acc_n,
            removed_demo_rules = rule_n,
            removed_demo_instances = inst_n,
            "Completed purging demo/simulated data from persistence store"
        );
        return Ok(());
    }
    // Control-Plane never places exchange orders itself — 100% of execution runs on registered `arb-worker` nodes!
    engine.set_paused(true);

    let admin_origin = format!("http://127.0.0.1:{}", args.port);
    engine
        .fleet
        .set_api_origins(admin_origin, args.desk_api_url);

    let (shutdown_tx, shutdown_rx) = watch::channel(false);

    let feed_handles = if !args.no_reference_feed {
        spawn_market_feeds(
            MarketFeedContext {
                config_mgr: config_mgr.clone(),
                store: engine.store.clone(),
                sim_controller: engine.sim_controller.clone(),
                vault: Some(engine.credential_vault.clone()),
                catalog: Some(engine.catalog.clone()),
                rule_engine: Some(engine.rule_engine.clone()),
                fleet: Some(engine.fleet.clone()),
            },
            &shutdown_rx,
        )
    } else {
        Vec::new()
    };

    let sys_cfg = engine.config_mgr.get();
    let wal_tel = engine.audit_store.start_async_wal_pipeline(
        sys_cfg.cluster.wal_queue_capacity,
        sys_cfg.cluster.wal_batch_size,
        sys_cfg.cluster.wal_flush_interval_ms,
    );
    engine.cluster.attach_wal_telemetry(wal_tel);
    engine.publish_rcu_snapshot();

    let leverage_handle = engine.fleet.spawn_leverage_checks(engine.clone(), shutdown_rx.clone())?;
    let watchdog_handle = engine
        .fleet
        .spawn_watchdog(engine.clone(), shutdown_rx.clone());

    let rcu_engine = engine.clone();
    let mut rcu_shutdown = shutdown_rx.clone();
    let rcu_handle = tokio::spawn(async move {
        let mut ticker = tokio::time::interval(Duration::from_millis(250));
        loop {
            tokio::select! {
                _ = rcu_shutdown.changed() => break,
                _ = ticker.tick() => {
                    rcu_engine.publish_rcu_snapshot();
                }
            }
        }
    });

    // 首次校时后和每轮定期校时后检查密钥，余额同步无需等待密钥验证。
    let probe_engine = engine.clone();
    let mut probe_shutdown = shutdown_rx.clone();
    let probe_handle = tokio::spawn(async move {
        probe_engine.sync_calibrated_accounts().await;
        tokio::select! {
            _ = probe_shutdown.changed() => return,
            _ = tokio::time::sleep(Duration::from_millis(3500)) => {
                probe_engine.auto_detect_all_accounts().await;
                probe_engine.sync_live_exchange_balances().await;
            }
        }
        const BALANCE_INTERVAL: Duration = Duration::from_secs(20);
        const CALIBRATION_TICKS: u64 = 6;
        let mut balance_ticker = tokio::time::interval(BALANCE_INTERVAL);
        balance_ticker.tick().await;
        let mut tick_idx = 0u64;
        loop {
            tokio::select! {
                _ = probe_shutdown.changed() => break,
                _ = balance_ticker.tick() => {
                    tick_idx += 1;
                    if tick_idx.is_multiple_of(1080) {
                        let db_maint = probe_engine.db.clone();
                        let _ = tokio::task::spawn_blocking(move || {
                            db_maint.maintain_opportunity_retention()
                        })
                        .await;
                    }
                    if tick_idx.is_multiple_of(CALIBRATION_TICKS) {
                        probe_engine.sync_calibrated_accounts().await;
                    } else {
                        probe_engine.sync_live_exchange_balances().await;
                    }
                }
            }
        }
    });

    // 后台 30 秒运行期全链路健康巡检看门狗：持续监控各所行情新鲜度、鉴权状态、工作节点存活与数据库连接，自动输出日志并发射去重告警
    let diag_engine = engine.clone();
    let mut diag_shutdown = shutdown_rx.clone();
    let diag_handle = tokio::spawn(async move {
        let mut ticker = tokio::time::interval(Duration::from_secs(30));
        ticker.tick().await;
        let mut seq = 0u64;
        loop {
            tokio::select! {
                _ = diag_shutdown.changed() => break,
                _ = ticker.tick() => {
                    seq += 1;
                    let de = diag_engine.clone();
                    let _ = tokio::task::spawn_blocking(move || {
                        de.run_health_watchdog_tick(seq);
                    })
                    .await;
                }
            }
        }
    });

    // 后台启动 4 秒后执行一次全量 5 大交易所币对与币种充提同步，随后每 1 小时自动定时同步并持久化
    let cat_engine = engine.clone();
    let mut cat_shutdown = shutdown_rx.clone();
    let cat_sync_handle = tokio::spawn(async move {
        tokio::select! {
            _ = cat_shutdown.changed() => return,
            _ = tokio::time::sleep(Duration::from_secs(4)) => {
                let statuses = cat_engine.sync_exchange_catalog(None).await;
                let ok_venues = statuses.iter().filter(|s| s.last_error.is_none()).count();
                info!(ok_venues = ok_venues, "启动期自动同步各交易所全量币对与币种目录完成");
            }
        }
        let mut hourly = tokio::time::interval(Duration::from_secs(3600));
        hourly.tick().await;
        loop {
            tokio::select! {
                _ = cat_shutdown.changed() => break,
                _ = hourly.tick() => {
                    let statuses = cat_engine.sync_exchange_catalog(None).await;
                    let ok_venues = statuses.iter().filter(|s| s.last_error.is_none()).count();
                    info!(ok_venues = ok_venues, "每小时定时同步各交易所全量币对与币种目录完成");
                }
            }
        }
    });

    let admin_addr: SocketAddr = format!("{}:{}", args.host, args.port).parse()?;
    let admin_listener = TcpListener::bind(admin_addr).await?;
    info!(
        "Standalone arb-admin-api listening on http://{} (Mandatory Bearer RBAC Auth enabled; Viewer accounts denied)",
        admin_addr
    );

    let admin_app = build_router(engine);
    axum::serve(admin_listener, admin_app)
        .with_graceful_shutdown(async move {
            let _ = tokio::signal::ctrl_c().await;
            let _ = shutdown_tx.send(true);
        })
        .await?;

    leverage_handle.await?;
    let _ = watchdog_handle.await;
    let _ = rcu_handle.await;
    let _ = probe_handle.await;
    let _ = diag_handle.await;
    let _ = cat_sync_handle.await;
    for h in feed_handles {
        let _ = h.await;
    }
    Ok(())
}
