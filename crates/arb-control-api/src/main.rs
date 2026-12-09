use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::Result;
use clap::Parser;
use tokio::net::TcpListener;
use tokio::sync::watch;
use tracing::info;
use tracing_subscriber::EnvFilter;

use arb_types::NodeRole;
use cex_arbitrage_system::engine::ArbitrageEngine;
use cex_arbitrage_system::market::spawn_market_feeds;
use cex_arbitrage_system::persistence::ConfigManager;
use cex_arbitrage_system::web::{build_desk_readonly_router, build_router};

#[derive(Debug, Parser)]
#[command(
    name = "arb-control-api",
    version,
    about = "ArbitrageOS v3.0 — Dedicated Control-Plane, Worker Fleet Scheduler, Admin-API & Read-Only Desk-API"
)]
struct ControlApiCli {
    /// Path to TOML configuration file
    #[arg(short, long)]
    config: Option<PathBuf>,

    /// Bind host address
    #[arg(long, default_value = "0.0.0.0")]
    host: String,

    /// Admin-API & Worker Internal RPC bind port (VPN/Internal firewall zone)
    #[arg(long, default_value_t = 8080)]
    admin_port: u16,

    /// Physically isolated Read-Only Desk-API bind port (0 to disable separate port)
    #[arg(long, default_value_t = 8081)]
    desk_port: u16,

    /// Disable control-plane reference market quote feed (workers always run their own direct feeds)
    #[arg(long, default_value_t = false)]
    no_reference_feed: bool,
}

#[tokio::main]
async fn main() -> Result<()> {
    let args = ControlApiCli::parse();

    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| {
            EnvFilter::new("info,arb_control_api=info,cex_arbitrage_system=info")
        }))
        .with_target(false)
        .compact()
        .init();

    let (config_mgr, data_dir) =
        ConfigManager::load_with_runtime_persistence(args.config.as_deref())?;
    config_mgr.update_with(false, |cfg| {
        cfg.server.host = args.host.clone();
        cfg.server.port = args.admin_port;
        cfg.cluster.node_role = NodeRole::ControlPlane;
        Ok(())
    })?;

    let engine = ArbitrageEngine::new_with_persistence(config_mgr.clone(), Some(&data_dir));
    // Control-Plane NEVER executes trades itself — execution belongs strictly to registered `arb-worker` nodes!
    engine.set_paused(true);

    let admin_origin = format!("http://127.0.0.1:{}", args.admin_port);
    let desk_origin = if args.desk_port > 0 {
        format!("http://127.0.0.1:{}", args.desk_port)
    } else {
        admin_origin.clone()
    };
    engine.fleet.set_api_origins(admin_origin, desk_origin);

    let (shutdown_tx, shutdown_rx) = watch::channel(false);

    // Optional lightweight reference market feed so Desk-API displays live global orderbooks even with 0 workers online
    let feed_handles = if !args.no_reference_feed {
        spawn_market_feeds(
            &config_mgr,
            &engine.store,
            &engine.sim_controller,
            &shutdown_rx,
        )
    } else {
        Vec::new()
    };

    // Start Async WAL pipeline, Fleet Heartbeat Fencing Watchdog, and RCU Zero-Lock Snapshot Publisher
    let sys_cfg = engine.config_mgr.get();
    let wal_tel = engine.audit_store.start_async_wal_pipeline(
        sys_cfg.cluster.wal_queue_capacity,
        sys_cfg.cluster.wal_batch_size,
        sys_cfg.cluster.wal_flush_interval_ms,
    );
    engine.cluster.attach_wal_telemetry(wal_tel);
    engine.publish_rcu_snapshot();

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

    // Optional physically isolated Read-Only Desk-API listener (:8081)
    let desk_server_handle = if args.desk_port > 0 && args.desk_port != args.admin_port {
        let desk_addr: SocketAddr = format!("{}:{}", args.host, args.desk_port).parse()?;
        let desk_listener = TcpListener::bind(desk_addr).await?;
        info!(
            "Read-Only Desk-API listening on http://{} (zero mutation endpoints mounted)",
            desk_addr
        );
        let desk_app = build_desk_readonly_router(engine.clone());
        let mut desk_sd = shutdown_rx.clone();
        Some(tokio::spawn(async move {
            let _ = axum::serve(desk_listener, desk_app)
                .with_graceful_shutdown(async move {
                    let _ = desk_sd.changed().await;
                })
                .await;
        }))
    } else {
        None
    };

    let admin_addr: SocketAddr = format!("{}:{}", args.host, args.admin_port).parse()?;
    let admin_listener = TcpListener::bind(admin_addr).await?;
    info!(
        "Admin-API & Worker Fleet Coordinator listening on http://{} (Separated Frontends: Admin :3000 / Desk :3001)",
        admin_addr
    );

    let admin_app = build_router(engine);
    axum::serve(admin_listener, admin_app)
        .with_graceful_shutdown(async move {
            let _ = tokio::signal::ctrl_c().await;
            info!("arb-control-api shutting down...");
            let _ = shutdown_tx.send(true);
        })
        .await?;

    let _ = watchdog_handle.await;
    let _ = rcu_handle.await;
    if let Some(dh) = desk_server_handle {
        let _ = dh.await;
    }
    for h in feed_handles {
        let _ = h.await;
    }
    Ok(())
}
