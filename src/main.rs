use std::net::SocketAddr;
use std::path::PathBuf;

use anyhow::Result;
use clap::Parser;
use tokio::net::TcpListener;
use tokio::sync::watch;
use tracing::info;
use tracing_subscriber::EnvFilter;

use cex_arbitrage_system::config::{ExecutionMode, FeedMode, SystemConfig};
use cex_arbitrage_system::engine::ArbitrageEngine;
use cex_arbitrage_system::market::spawn_market_feeds;
use cex_arbitrage_system::web::build_router;

#[derive(Debug, Parser)]
#[command(
    name = "cex-arbitrage-system",
    version,
    about = "High-performance low-latency CEX arbitrage engine (Spatial, Spot-Perp Funding, Triangular)"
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

    /// Override HTTP/WebSocket dashboard bind port
    #[arg(short, long)]
    port: Option<u16>,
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

    let mut cfg = SystemConfig::load(args.config.as_deref())?;

    if let Some(ref m) = args.mode {
        match m.to_lowercase().as_str() {
            "paper" => cfg.execution_mode = ExecutionMode::Paper,
            "live" => cfg.execution_mode = ExecutionMode::Live,
            other => anyhow::bail!("Unsupported --mode '{}'; expected 'paper' or 'live'", other),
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

    info!(
        "Booting CEX Arbitrage Engine | Execution: {:?} | Feed: {:?} | Tracked Pairs: {}",
        cfg.execution_mode,
        cfg.feed_mode,
        cfg.symbols.len()
    );

    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let engine = ArbitrageEngine::new(cfg.clone());

    let feed_handles =
        spawn_market_feeds(&cfg, &engine.store, &engine.sim_controller, &shutdown_rx);
    let engine_handle = engine.spawn_loop(shutdown_rx.clone());

    let bind_addr: SocketAddr = format!("{}:{}", cfg.server.host, cfg.server.port).parse()?;
    let listener = TcpListener::bind(bind_addr).await?;
    info!(
        "Real-Time Web Dashboard & Control API listening on http://{}",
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

    let _ = engine_handle.await;
    for h in feed_handles {
        let _ = h.await;
    }

    info!("CEX Arbitrage Engine shut down cleanly.");
    Ok(())
}
