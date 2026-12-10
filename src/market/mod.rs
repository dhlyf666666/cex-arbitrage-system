pub mod astralx;
pub mod binance;
pub mod bybit;
pub mod hotcoin;
pub mod okx;
pub mod simulator;
pub mod store;

use tokio::sync::watch;
use tokio::task::JoinHandle;
use tracing::info;

use crate::config::FeedMode;
use crate::execution::live::CredentialVault;
use crate::market::simulator::{run_market_simulator, SimulationController};
use crate::market::store::MarketStore;
use crate::persistence::ConfigManager;
use crate::types::InstrumentType;

pub fn spawn_market_feeds(
    config_mgr: &ConfigManager,
    store: &MarketStore,
    sim_controller: &SimulationController,
    vault: Option<CredentialVault>,
    shutdown: &watch::Receiver<bool>,
) -> Vec<JoinHandle<()>> {
    let config = config_mgr.get();
    let mut handles = Vec::new();
    let perp_symbols: Vec<String> = config
        .symbols
        .iter()
        .filter(|s| s.ends_with("/USDT"))
        .cloned()
        .collect();

    if matches!(config.feed_mode, FeedMode::Live | FeedMode::HybridAuto) {
        info!(
            "Starting native exchange WebSocket feeds (mode: {:?})",
            config.feed_mode
        );

        if config.exchanges.binance.enabled {
            handles.push(tokio::spawn(binance::run_binance_spot_feed(
                config.exchanges.binance.clone(),
                config.symbols.clone(),
                store.clone(),
                shutdown.clone(),
            )));
            handles.push(tokio::spawn(binance::run_binance_perp_feed(
                config.exchanges.binance.clone(),
                perp_symbols.clone(),
                store.clone(),
                shutdown.clone(),
            )));
        }

        if config.exchanges.okx.enabled {
            handles.push(tokio::spawn(okx::run_okx_feed(
                config.exchanges.okx.clone(),
                config.symbols.clone(),
                perp_symbols.clone(),
                store.clone(),
                shutdown.clone(),
            )));
        }

        if config.exchanges.bybit.enabled {
            handles.push(tokio::spawn(bybit::run_bybit_feed(
                config.exchanges.bybit.clone(),
                config.symbols.clone(),
                InstrumentType::Spot,
                store.clone(),
                shutdown.clone(),
            )));
            handles.push(tokio::spawn(bybit::run_bybit_feed(
                config.exchanges.bybit.clone(),
                perp_symbols.clone(),
                InstrumentType::Perp,
                store.clone(),
                shutdown.clone(),
            )));
        }

        if config.exchanges.astralx.enabled {
            handles.push(tokio::spawn(astralx::run_astralx_feed(
                config.exchanges.astralx.clone(),
                config.symbols.clone(),
                InstrumentType::Spot,
                store.clone(),
                vault.clone(),
                shutdown.clone(),
            )));
            handles.push(tokio::spawn(astralx::run_astralx_feed(
                config.exchanges.astralx.clone(),
                perp_symbols.clone(),
                InstrumentType::Perp,
                store.clone(),
                vault,
                shutdown.clone(),
            )));
        }

        if config.exchanges.hotcoin.enabled {
            handles.push(tokio::spawn(hotcoin::run_hotcoin_feed(
                config.exchanges.hotcoin.clone(),
                config.symbols.clone(),
                InstrumentType::Spot,
                store.clone(),
                shutdown.clone(),
            )));
            handles.push(tokio::spawn(hotcoin::run_hotcoin_feed(
                config.exchanges.hotcoin.clone(),
                perp_symbols,
                InstrumentType::Perp,
                store.clone(),
                shutdown.clone(),
            )));
        }
    }

    // Always spawn simulator task; it respects `config_mgr.get().feed_mode` dynamically per tick
    info!(
        "Starting microstructure simulator task (dynamic feed mode: {:?})",
        config.feed_mode
    );
    handles.push(tokio::spawn(run_market_simulator(
        config_mgr.clone(),
        store.clone(),
        sim_controller.clone(),
        shutdown.clone(),
    )));

    handles
}
