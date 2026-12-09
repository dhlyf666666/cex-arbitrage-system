use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::Result;
use clap::Parser;
use tokio::net::TcpListener;
use tokio::sync::watch;
use tracing::info;
use tracing_subscriber::EnvFilter;

use arb_types::{ExchangeId, NodeRole, VenueLatencyProbe};
use cex_arbitrage_system::config::{ExecutionMode, FeedMode};
use cex_arbitrage_system::engine::ArbitrageEngine;
use cex_arbitrage_system::fleet::{spawn_worker_agent_loop, WorkerAgentConfig};
use cex_arbitrage_system::market::spawn_market_feeds;
use cex_arbitrage_system::persistence::ConfigManager;
use cex_arbitrage_system::web::{build_desk_readonly_router, build_router};

#[derive(Debug, Parser)]
#[command(
    name = "cex-arbitrage-system",
    version,
    about = "ArbitrageOS v4.0 — Quick Backend Dev Harness (For full 7-process separated deployment run `./scripts/start-cluster.sh`: `arb-admin-api` + `arb-desk-api` + `arb-worker` × 3 + `apps/admin-web` + `apps/desk-web`)"
)]
struct CliArgs {
    #[arg(short, long)]
    config: Option<PathBuf>,

    #[arg(long)]
    mode: Option<String>,

    #[arg(long)]
    feed: Option<String>,

    #[arg(short, long, default_value_t = 8080)]
    port: u16,

    #[arg(long, default_value_t = 8081)]
    desk_port: u16,

    #[arg(long, default_value_t = 4)]
    shards: usize,
}

#[tokio::main]
async fn main() -> Result<()> {
    let args = CliArgs::parse();

    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| EnvFilter::new("info,cex_arbitrage_system=info")),
        )
        .with_target(false)
        .compact()
        .init();

    let (config_mgr, data_dir) =
        ConfigManager::load_with_runtime_persistence(args.config.as_deref())?;

    config_mgr.update_with(false, |cfg| {
        if let Some(ref m) = args.mode {
            cfg.execution_mode = if m.eq_ignore_ascii_case("live") {
                ExecutionMode::Live
            } else {
                ExecutionMode::Paper
            };
        }
        if let Some(ref f) = args.feed {
            cfg.feed_mode = match f.to_lowercase().as_str() {
                "simulated" | "sim" => FeedMode::Simulated,
                "live" => FeedMode::Live,
                _ => FeedMode::HybridAuto,
            };
        }
        cfg.server.port = args.port;
        cfg.cluster.node_role = NodeRole::ControlPlane;
        cfg.cluster.worker_shards = args.shards.clamp(1, 32);
        Ok(())
    })?;

    let control_engine = ArbitrageEngine::new_with_persistence(config_mgr.clone(), Some(&data_dir));
    control_engine.set_paused(true);

    let admin_origin = format!("http://127.0.0.1:{}", args.port);
    let desk_origin = if args.desk_port > 0 && args.desk_port != args.port {
        format!("http://127.0.0.1:{}", args.desk_port)
    } else {
        admin_origin.clone()
    };
    control_engine
        .fleet
        .set_api_origins(admin_origin.clone(), desk_origin.clone());

    let (shutdown_tx, shutdown_rx) = watch::channel(false);

    let feed_handles = spawn_market_feeds(
        &config_mgr,
        &control_engine.store,
        &control_engine.sim_controller,
        &shutdown_rx,
    );

    let sys_cfg = control_engine.config_mgr.get();
    let wal_tel = control_engine.audit_store.start_async_wal_pipeline(
        sys_cfg.cluster.wal_queue_capacity,
        sys_cfg.cluster.wal_batch_size,
        sys_cfg.cluster.wal_flush_interval_ms,
    );
    control_engine.cluster.attach_wal_telemetry(wal_tel);
    control_engine.publish_rcu_snapshot();

    let watchdog_handle = control_engine
        .fleet
        .spawn_watchdog(control_engine.clone(), shutdown_rx.clone());

    let rcu_eng = control_engine.clone();
    let mut rcu_sd = shutdown_rx.clone();
    let rcu_handle = tokio::spawn(async move {
        let mut ticker = tokio::time::interval(Duration::from_millis(250));
        loop {
            tokio::select! {
                _ = rcu_sd.changed() => break,
                _ = ticker.tick() => rcu_eng.publish_rcu_snapshot(),
            }
        }
    });

    if args.desk_port > 0 && args.desk_port != args.port {
        let desk_addr: SocketAddr = format!("0.0.0.0:{}", args.desk_port).parse()?;
        if let Ok(desk_listener) = TcpListener::bind(desk_addr).await {
            info!(
                "Separated Read-Only Desk-API listening on http://{}",
                desk_addr
            );
            let desk_app = build_desk_readonly_router(control_engine.clone());
            let mut desk_sd = shutdown_rx.clone();
            tokio::spawn(async move {
                let _ = axum::serve(desk_listener, desk_app)
                    .with_graceful_shutdown(async move {
                        let _ = desk_sd.changed().await;
                    })
                    .await;
            });
        }
    }

    // Spawn 3 real HTTP-registered worker runtimes (`worker-tokyo-01`, `worker-hk-02`, `worker-sg-03`)
    // for zero-config single-command local testing (use `./scripts/start-cluster.sh` for separate OS processes).
    let cluster_secret = control_engine.fleet.cluster_secret().to_string();
    let presets = [
        (
            "worker-tokyo-01",
            "ap-northeast-1",
            "tokyo-az1",
            "127.0.0.1:9091",
            2,
            19,
            24,
            vec!["binance-affinity", "spot", "triangular"],
        ),
        (
            "worker-hk-02",
            "ap-east-1",
            "hk-az2",
            "127.0.0.1:9092",
            18,
            2,
            14,
            vec!["okx-uta-affinity", "funding", "perp"],
        ),
        (
            "worker-sg-03",
            "ap-southeast-1",
            "sg-az1",
            "127.0.0.1:9093",
            22,
            15,
            2,
            vec!["bybit-affinity", "wick-sniper", "maker-taker"],
        ),
    ];

    let mut worker_handles = Vec::new();
    for (nid, reg, zn, addr, bn_ms, okx_ms, by_ms, tags) in presets {
        let mut w_cfg = control_engine.config_mgr.get();
        w_cfg.cluster.node_role = NodeRole::StrategyShard;
        w_cfg.cluster.worker_shards = args.shards.clamp(1, 32);
        let w_mgr = ConfigManager::new(w_cfg, None);
        let w_eng = ArbitrageEngine::new_with_persistence(w_mgr.clone(), None);
        let w_feeds = spawn_market_feeds(&w_mgr, &w_eng.store, &w_eng.sim_controller, &shutdown_rx);
        worker_handles.extend(w_feeds);
        worker_handles.push(w_eng.spawn_loop(shutdown_rx.clone()));
        worker_handles.push(spawn_worker_agent_loop(
            WorkerAgentConfig {
                node_id: nid.to_string(),
                hostname: nid.to_string(),
                region: reg.to_string(),
                zone: zn.to_string(),
                listen_addr: addr.to_string(),
                control_url: admin_origin.clone(),
                cluster_secret: cluster_secret.clone(),
                worker_shards: args.shards.clamp(1, 32),
                venue_latencies: vec![
                    VenueLatencyProbe {
                        exchange: ExchangeId::Binance,
                        rtt_ms: bn_ms,
                    },
                    VenueLatencyProbe {
                        exchange: ExchangeId::Okx,
                        rtt_ms: okx_ms,
                    },
                    VenueLatencyProbe {
                        exchange: ExchangeId::Bybit,
                        rtt_ms: by_ms,
                    },
                ],
                tags: tags.into_iter().map(String::from).collect(),
            },
            w_eng,
            shutdown_rx.clone(),
        ));
    }

    let bind_addr: SocketAddr = format!("0.0.0.0:{}", args.port).parse()?;
    let listener = TcpListener::bind(bind_addr).await?;
    info!(
        "Admin-API listening on http://{} | For full 7-process separated deployment run `./scripts/start-cluster.sh` (apps/admin-web :3000 + apps/desk-web :3001)",
        bind_addr
    );

    let app = build_router(control_engine);
    axum::serve(listener, app)
        .with_graceful_shutdown(async move {
            let _ = tokio::signal::ctrl_c().await;
            let _ = shutdown_tx.send(true);
        })
        .await?;

    let _ = watchdog_handle.await;
    let _ = rcu_handle.await;
    for h in feed_handles {
        let _ = h.await;
    }
    for h in worker_handles {
        let _ = h.await;
    }
    Ok(())
}
