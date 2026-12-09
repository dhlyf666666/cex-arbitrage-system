use std::env;
use std::net::SocketAddr;
use std::path::PathBuf;

use anyhow::Result;
use axum::extract::State;
use axum::http::header;
use axum::response::IntoResponse;
use axum::routing::get;
use axum::{Json, Router};
use clap::Parser;
use serde_json::json;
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

#[derive(Debug, Parser)]
#[command(
    name = "arb-worker",
    version,
    about = "ArbitrageOS v3.0 — Pure Headless Bare-Metal Execution Worker Node (Zero UI)"
)]
struct WorkerCli {
    /// Unique worker node identifier (e.g. "worker-tokyo-01")
    #[arg(long)]
    node_id: String,

    /// Cloud region label (e.g. "ap-northeast-1")
    #[arg(long, default_value = "ap-northeast-1")]
    region: String,

    /// Availability zone label (e.g. "tokyo-az1")
    #[arg(long, default_value = "tokyo-az1")]
    zone: String,

    /// Control-Plane Admin-API base URL
    #[arg(long, default_value = "http://127.0.0.1:8080")]
    control_url: String,

    /// Local health & Prometheus metrics port for this worker node
    #[arg(long, default_value_t = 9091)]
    listen_port: u16,

    /// Number of consistent-hash strategy shards inside this worker process (1..32)
    #[arg(long, default_value_t = 4)]
    shards: usize,

    /// Comma-separated node capability tags
    #[arg(long, default_value = "spot,perp,uta")]
    tags: String,

    /// Baseline measured RTT to Binance matching engine in ms
    #[arg(long, default_value_t = 2)]
    binance_rtt_ms: u64,

    /// Baseline measured RTT to OKX matching engine in ms
    #[arg(long, default_value_t = 5)]
    okx_rtt_ms: u64,

    /// Baseline measured RTT to Bybit matching engine in ms
    #[arg(long, default_value_t = 4)]
    bybit_rtt_ms: u64,

    /// Execution mode ("paper" or "live")
    #[arg(long, default_value = "paper")]
    mode: String,

    /// Feed mode ("simulated", "hybrid_auto", or "live")
    #[arg(long, default_value = "hybrid_auto")]
    feed: String,

    /// Optional path to TOML config
    #[arg(short, long)]
    config: Option<PathBuf>,
}

#[derive(Clone)]
struct WorkerHttpState {
    node_id: String,
    region: String,
    engine: ArbitrageEngine,
}

#[tokio::main]
async fn main() -> Result<()> {
    let args = WorkerCli::parse();

    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| {
                EnvFilter::new("info,arb_worker=info,cex_arbitrage_system=info")
            }),
        )
        .with_target(false)
        .compact()
        .init();

    // Isolated per-worker data directory so multiple workers on one machine never contend on the same SQLite WAL file
    let worker_data_dir = PathBuf::from("data").join("workers").join(&args.node_id);
    std::fs::create_dir_all(&worker_data_dir)?;

    let mut cfg_mgr = ConfigManager::from_default_in_memory();
    if let Some(ref p) = args.config {
        let loaded = cex_arbitrage_system::config::SystemConfig::load(Some(p))?;
        cfg_mgr = ConfigManager::new(loaded, Some(&worker_data_dir));
    }
    cfg_mgr.update_with(false, |cfg| {
        cfg.cluster.node_role = NodeRole::StrategyShard;
        cfg.cluster.worker_shards = args.shards.clamp(1, 32);
        cfg.execution_mode = if args.mode.eq_ignore_ascii_case("live") {
            ExecutionMode::Live
        } else {
            ExecutionMode::Paper
        };
        cfg.feed_mode = match args.feed.to_lowercase().as_str() {
            "simulated" | "sim" => FeedMode::Simulated,
            "live" => FeedMode::Live,
            _ => FeedMode::HybridAuto,
        };
        Ok(())
    })?;

    let engine = ArbitrageEngine::new_with_persistence(cfg_mgr.clone(), Some(&worker_data_dir));
    let cluster_secret = env::var("ARB_CLUSTER_SECRET")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| engine.fleet.cluster_secret().to_string());

    let hostname = env::var("HOSTNAME").unwrap_or_else(|_| args.node_id.clone());
    let listen_addr = format!("127.0.0.1:{}", args.listen_port);
    let tags: Vec<String> = args
        .tags
        .split(',')
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
        .collect();

    let venue_latencies = vec![
        VenueLatencyProbe {
            exchange: ExchangeId::Binance,
            rtt_ms: args.binance_rtt_ms,
        },
        VenueLatencyProbe {
            exchange: ExchangeId::Okx,
            rtt_ms: args.okx_rtt_ms,
        },
        VenueLatencyProbe {
            exchange: ExchangeId::Bybit,
            rtt_ms: args.bybit_rtt_ms,
        },
    ];

    let (shutdown_tx, shutdown_rx) = watch::channel(false);

    info!(
        node_id = %args.node_id,
        region = %args.region,
        zone = %args.zone,
        shards = args.shards,
        control_url = %args.control_url,
        "Booting Pure Headless arb-worker node (0.1µs in-memory multi-shard execution + fencing lease agent)"
    );

    let feed_handles = spawn_market_feeds(
        &cfg_mgr,
        &engine.store,
        &engine.sim_controller,
        &shutdown_rx,
    );
    let loop_handle = engine.spawn_loop(shutdown_rx.clone());
    let agent_handle = spawn_worker_agent_loop(
        WorkerAgentConfig {
            node_id: args.node_id.clone(),
            hostname,
            region: args.region.clone(),
            zone: args.zone,
            listen_addr: listen_addr.clone(),
            control_url: args.control_url,
            cluster_secret,
            worker_shards: args.shards.clamp(1, 32),
            venue_latencies,
            tags,
        },
        engine.clone(),
        shutdown_rx.clone(),
    );

    let worker_state = WorkerHttpState {
        node_id: args.node_id.clone(),
        region: args.region,
        engine,
    };

    // Minimal headless probe server (NO UI, NO Admin routes — strictly /worker/health and /metrics)
    let app = Router::new()
        .route("/worker/health", get(worker_health))
        .route("/metrics", get(worker_metrics))
        .with_state(worker_state);

    let bind_addr: SocketAddr = format!("0.0.0.0:{}", args.listen_port).parse()?;
    let listener = TcpListener::bind(bind_addr).await?;
    info!(
        node_id = %args.node_id,
        "Headless worker health & Prometheus exporter listening on http://{}",
        bind_addr
    );

    axum::serve(listener, app)
        .with_graceful_shutdown(async move {
            let _ = tokio::signal::ctrl_c().await;
            info!("Shutdown signal received on arb-worker; draining...");
            let _ = shutdown_tx.send(true);
        })
        .await?;

    let _ = agent_handle.await;
    let _ = loop_handle.await;
    for h in feed_handles {
        let _ = h.await;
    }
    Ok(())
}

async fn worker_health(State(st): State<WorkerHttpState>) -> impl IntoResponse {
    let snap = st.engine.dashboard_snapshot();
    Json(json!({
        "status": "ok",
        "service": "arb-worker",
        "node_id": st.node_id,
        "region": st.region,
        "fenced_or_paused": st.engine.is_paused(),
        "shards": st.engine.cluster.shard_count(),
        "active_ws_streams": snap.subscriptions.active_topics_count,
        "trades_filled": snap.stats.trades_filled,
        "realized_pnl_usd": snap.stats.cumulative_pnl_usd
    }))
}

async fn worker_metrics(State(st): State<WorkerHttpState>) -> impl IntoResponse {
    (
        [(
            header::CONTENT_TYPE,
            "text/plain; version=0.0.4; charset=utf-8",
        )],
        st.engine.export_prometheus_metrics(),
    )
}
