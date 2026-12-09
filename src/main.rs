use std::net::SocketAddr;
use std::path::PathBuf;

use anyhow::Result;
use clap::Parser;
use tokio::net::TcpListener;
use tokio::sync::watch;
use tracing::info;
use tracing_subscriber::EnvFilter;

use cex_arbitrage_system::config::{ExecutionMode, FeedMode};
use cex_arbitrage_system::engine::ArbitrageEngine;
use cex_arbitrage_system::market::spawn_market_feeds;
use cex_arbitrage_system::persistence::ConfigManager;
use cex_arbitrage_system::types::NodeRole;
use cex_arbitrage_system::web::build_router;

#[derive(Debug, Parser)]
#[command(
    name = "cex-arbitrage-system",
    version,
    about = "ArbitrageOS v2.0 — Partitioned multi-shard CEX arbitrage runtime & governance plane"
)]
struct CliArgs {
    /// Path to TOML configuration file
    #[arg(short, long)]
    config: Option<PathBuf>,

    /// Override execution mode ("paper" or "live")
    #[arg(long)]
    mode: Option<String>,

    /// Override market data feed mode ("simulated", "hybrid_auto", or "live")
    #[arg(long)]
    feed: Option<String>,

    /// Override HTTP/WebSocket dashboard & admin console bind port
    #[arg(short, long)]
    port: Option<u16>,

    /// Runtime node role ("all-in-one", "md-gateway", "strategy-shard", "oms-executor", "control-plane")
    #[arg(long)]
    role: Option<String>,

    /// Override consistent-hash partitioned strategy worker shard count (1..32)
    #[arg(long)]
    shards: Option<usize>,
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

    if args.mode.is_some()
        || args.feed.is_some()
        || args.port.is_some()
        || args.role.is_some()
        || args.shards.is_some()
    {
        config_mgr.update_with(false, |cfg| {
            if let Some(ref m) = args.mode {
                match m.to_lowercase().as_str() {
                    "paper" => cfg.execution_mode = ExecutionMode::Paper,
                    "live" => cfg.execution_mode = ExecutionMode::Live,
                    other => {
                        anyhow::bail!("Unsupported --mode '{}'; expected 'paper' or 'live'", other)
                    }
                }
            }
            if let Some(ref f) = args.feed {
                match f.to_lowercase().as_str() {
                    "simulated" | "sim" => cfg.feed_mode = FeedMode::Simulated,
                    "hybrid_auto" | "hybrid" | "auto" => cfg.feed_mode = FeedMode::HybridAuto,
                    "live" => cfg.feed_mode = FeedMode::Live,
                    other => anyhow::bail!(
                        "Unsupported --feed '{}'; expected 'simulated', 'hybrid_auto', or 'live'",
                        other
                    ),
                }
            }
            if let Some(port) = args.port {
                cfg.server.port = port;
            }
            if let Some(ref r) = args.role {
                cfg.cluster.node_role = match r.to_lowercase().as_str() {
                    "all-in-one" | "all_in_one" | "all" => NodeRole::AllInOne,
                    "md-gateway" | "md_gateway" | "md" => NodeRole::MdGateway,
                    "strategy-shard" | "strategy_shard" | "shard" => NodeRole::StrategyShard,
                    "oms-executor" | "oms_executor" | "oms" => NodeRole::OmsExecutor,
                    "control-plane" | "control_plane" | "control" => NodeRole::ControlPlane,
                    other => anyhow::bail!(
                        "Unsupported --role '{}'; expected all-in-one, md-gateway, strategy-shard, oms-executor, or control-plane",
                        other
                    ),
                };
            }
            if let Some(sh) = args.shards {
                cfg.cluster.worker_shards = sh.clamp(1, 32);
            }
            Ok(())
        })?;
    }

    let cfg = config_mgr.get();
    info!(
        "Booting ArbitrageOS v2.0 | Role: {:?} | Shards: {} | Execution: {:?} | Feed: {:?} | Pairs: {} | Data Dir: {}",
        cfg.cluster.node_role,
        cfg.cluster.worker_shards,
        cfg.execution_mode,
        cfg.feed_mode,
        cfg.symbols.len(),
        data_dir.display()
    );

    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let engine = ArbitrageEngine::new_with_persistence(config_mgr.clone(), Some(&data_dir));

    let feed_handles = if matches!(
        cfg.cluster.node_role,
        NodeRole::AllInOne | NodeRole::MdGateway | NodeRole::StrategyShard | NodeRole::OmsExecutor
    ) {
        spawn_market_feeds(
            &config_mgr,
            &engine.store,
            &engine.sim_controller,
            &shutdown_rx,
        )
    } else {
        Vec::new()
    };

    let engine_handle = if matches!(
        cfg.cluster.node_role,
        NodeRole::AllInOne
            | NodeRole::StrategyShard
            | NodeRole::OmsExecutor
            | NodeRole::ControlPlane
    ) {
        Some(engine.spawn_loop(shutdown_rx.clone()))
    } else {
        None
    };

    let bind_addr: SocketAddr = format!("{}:{}", cfg.server.host, cfg.server.port).parse()?;
    let listener = TcpListener::bind(bind_addr).await?;
    info!(
        "Frontend Trading Terminal & Admin Control Plane listening on http://{}",
        bind_addr
    );

    let app = build_router(engine);

    axum::serve(listener, app)
        .with_graceful_shutdown(async move {
            let _ = tokio::signal::ctrl_c().await;
            info!("Shutdown signal received; stopping market feeds and execution engine...");
            let _ = shutdown_tx.send(true);
        })
        .await?;

    if let Some(jh) = engine_handle {
        let _ = jh.await;
    }
    for h in feed_handles {
        let _ = h.await;
    }

    info!("CEX Arbitrage Platform shut down cleanly.");
    Ok(())
}
