pub mod astralx;
pub mod binance;
pub mod bybit;
pub mod hotcoin;
pub mod hyperliquid;
pub mod okx;
pub mod simulator;
pub mod store;

use std::collections::BTreeSet;
use std::time::Duration;

use tokio::sync::watch;
use tokio::task::JoinHandle;
use tracing::info;

use crate::catalog::InstrumentCatalog;
use crate::config::{FeedMode, SystemConfig};
use crate::execution::live::CredentialVault;
use crate::fleet::ClusterFleetCoordinator;
use crate::market::astralx::AstralxFeedDeps;
use crate::market::simulator::{run_market_simulator, SimulationController};
use crate::market::store::MarketStore;
use crate::persistence::ConfigManager;
use crate::rules::RuleAndInstanceEngine;
use crate::types::{ExchangeId, InstrumentType, NodeRole};

/// 行情源管理器启动上下文（收敛配置、行情存储、目录、规则与集群协调器引用）。
#[derive(Clone)]
pub struct MarketFeedContext {
    pub config_mgr: ConfigManager,
    pub store: MarketStore,
    pub sim_controller: SimulationController,
    pub vault: Option<CredentialVault>,
    pub catalog: Option<InstrumentCatalog>,
    pub rule_engine: Option<RuleAndInstanceEngine>,
    pub fleet: Option<ClusterFleetCoordinator>,
}

/// 合并系统配置默认币对与后台已启用的套利币对规则列表，作为实时订阅目标全集。
fn collect_active_symbols(
    cfg: &SystemConfig,
    rules: Option<&RuleAndInstanceEngine>,
) -> Vec<String> {
    let mut set: BTreeSet<String> = cfg
        .symbols
        .iter()
        .map(|s| s.trim().to_uppercase())
        .collect();
    if let Some(re) = rules {
        for r in re.list_rules() {
            if r.enabled {
                set.insert(r.symbol.trim().to_uppercase());
            }
        }
    }
    set.into_iter().filter(|s| s.contains('/')).collect()
}

/// 按各交易所已同步的真实上架目录过滤待订阅币对列表，跳过未上架币对以消除无效连接报错。
fn filter_venue_pairs(
    catalog: Option<&InstrumentCatalog>,
    ex: ExchangeId,
    symbols: &[String],
    instrument: InstrumentType,
) -> Vec<String> {
    match catalog {
        Some(cat) => cat.filter_listed_symbols(ex, symbols, instrument),
        None => symbols.to_vec(),
    }
}

/// 启动一代各交易所原生 WebSocket 行情任务，仅对真实上架了对应现货/永续币对的交易所发起订阅。
fn launch_ws_generation(
    cfg: &SystemConfig,
    all_symbols: &[String],
    ctx: &MarketFeedContext,
    gen_shutdown: &watch::Receiver<bool>,
) -> Vec<JoinHandle<()>> {
    let mut handles = Vec::new();
    if !matches!(cfg.feed_mode, FeedMode::Live | FeedMode::HybridAuto) {
        return handles;
    }
    let perp_candidates: Vec<String> = all_symbols
        .iter()
        .filter(|s| s.ends_with("/USDT"))
        .cloned()
        .collect();
    let cat_ref = ctx.catalog.as_ref();

    if cfg.exchanges.binance.enabled {
        let spot_s = filter_venue_pairs(
            cat_ref,
            ExchangeId::Binance,
            all_symbols,
            InstrumentType::Spot,
        );
        let perp_s = filter_venue_pairs(
            cat_ref,
            ExchangeId::Binance,
            &perp_candidates,
            InstrumentType::Perp,
        );
        if !spot_s.is_empty() {
            handles.push(tokio::spawn(binance::run_binance_spot_feed(
                cfg.exchanges.binance.clone(),
                spot_s,
                ctx.store.clone(),
                gen_shutdown.clone(),
            )));
        }
        if !perp_s.is_empty() {
            handles.push(tokio::spawn(binance::run_binance_perp_feed(
                cfg.exchanges.binance.clone(),
                perp_s,
                ctx.store.clone(),
                gen_shutdown.clone(),
            )));
        }
    }

    if cfg.exchanges.okx.enabled {
        let spot_s =
            filter_venue_pairs(cat_ref, ExchangeId::Okx, all_symbols, InstrumentType::Spot);
        let perp_s = filter_venue_pairs(
            cat_ref,
            ExchangeId::Okx,
            &perp_candidates,
            InstrumentType::Perp,
        );
        if !spot_s.is_empty() || !perp_s.is_empty() {
            handles.push(tokio::spawn(okx::run_okx_feed(
                cfg.exchanges.okx.clone(),
                spot_s,
                perp_s,
                ctx.store.clone(),
                gen_shutdown.clone(),
            )));
        }
    }

    if cfg.exchanges.bybit.enabled {
        let spot_s = filter_venue_pairs(
            cat_ref,
            ExchangeId::Bybit,
            all_symbols,
            InstrumentType::Spot,
        );
        let perp_s = filter_venue_pairs(
            cat_ref,
            ExchangeId::Bybit,
            &perp_candidates,
            InstrumentType::Perp,
        );
        if !spot_s.is_empty() {
            handles.push(tokio::spawn(bybit::run_bybit_feed(
                cfg.exchanges.bybit.clone(),
                spot_s,
                InstrumentType::Spot,
                ctx.store.clone(),
                gen_shutdown.clone(),
            )));
        }
        if !perp_s.is_empty() {
            handles.push(tokio::spawn(bybit::run_bybit_feed(
                cfg.exchanges.bybit.clone(),
                perp_s,
                InstrumentType::Perp,
                ctx.store.clone(),
                gen_shutdown.clone(),
            )));
        }
    }

    if cfg.exchanges.astralx.enabled {
        let spot_s = filter_venue_pairs(
            cat_ref,
            ExchangeId::Astralx,
            all_symbols,
            InstrumentType::Spot,
        );
        let perp_s = filter_venue_pairs(
            cat_ref,
            ExchangeId::Astralx,
            &perp_candidates,
            InstrumentType::Perp,
        );
        let deps = AstralxFeedDeps {
            store: ctx.store.clone(),
            vault: ctx.vault.clone(),
            catalog: ctx.catalog.clone(),
            fleet: ctx.fleet.clone(),
            is_control_plane: cfg.cluster.node_role == NodeRole::ControlPlane,
        };
        if !spot_s.is_empty() {
            handles.push(tokio::spawn(astralx::run_astralx_feed(
                cfg.exchanges.astralx.clone(),
                spot_s,
                InstrumentType::Spot,
                deps.clone(),
                gen_shutdown.clone(),
            )));
        }
        if !perp_s.is_empty() {
            handles.push(tokio::spawn(astralx::run_astralx_feed(
                cfg.exchanges.astralx.clone(),
                perp_s,
                InstrumentType::Perp,
                deps,
                gen_shutdown.clone(),
            )));
        }
    }

    if cfg.exchanges.hotcoin.enabled {
        let spot_s = filter_venue_pairs(
            cat_ref,
            ExchangeId::Hotcoin,
            all_symbols,
            InstrumentType::Spot,
        );
        let perp_s = filter_venue_pairs(
            cat_ref,
            ExchangeId::Hotcoin,
            &perp_candidates,
            InstrumentType::Perp,
        );
        if !spot_s.is_empty() {
            handles.push(tokio::spawn(hotcoin::run_hotcoin_feed(
                cfg.exchanges.hotcoin.clone(),
                spot_s,
                InstrumentType::Spot,
                ctx.store.clone(),
                gen_shutdown.clone(),
            )));
        }
        if !perp_s.is_empty() {
            handles.push(tokio::spawn(hotcoin::run_hotcoin_feed(
                cfg.exchanges.hotcoin.clone(),
                perp_s,
                InstrumentType::Perp,
                ctx.store.clone(),
                gen_shutdown.clone(),
            )));
        }
    }

    if cfg.exchanges.hyperliquid.enabled {
        let perp_s = filter_venue_pairs(
            cat_ref,
            ExchangeId::Hyperliquid,
            &perp_candidates,
            InstrumentType::Perp,
        );
        if !perp_s.is_empty() {
            handles.push(tokio::spawn(hyperliquid::run_hyperliquid_feed(
                cfg.exchanges.hyperliquid.clone(),
                perp_s,
                ctx.store.clone(),
                gen_shutdown.clone(),
            )));
        }
    }

    handles
}

/// 启动行情采集与模拟器守护协程：每 2 秒自动感知新增/停用币对与交易所上架目录刷新，动态热调整 WebSocket 订阅。
pub fn spawn_market_feeds(
    ctx: MarketFeedContext,
    shutdown: &watch::Receiver<bool>,
) -> Vec<JoinHandle<()>> {
    let config = ctx.config_mgr.get();
    let mut handles = Vec::new();

    info!(
        "Starting dynamic exchange WebSocket feed supervisor (mode: {:?})",
        config.feed_mode
    );

    let sup_ctx = ctx.clone();
    let mut parent_sd = shutdown.clone();
    handles.push(tokio::spawn(async move {
        let init_cfg = sup_ctx.config_mgr.get();
        let mut active_mode = init_cfg.feed_mode;
        let mut active_syms = collect_active_symbols(&init_cfg, sup_ctx.rule_engine.as_ref());
        let mut active_cat_epoch = sup_ctx.catalog.as_ref().map_or(0, |c| c.epoch());

        let (mut gen_tx, gen_rx) = watch::channel(false);
        let mut gen_handles = launch_ws_generation(&init_cfg, &active_syms, &sup_ctx, &gen_rx);

        let mut watcher = tokio::time::interval(Duration::from_secs(2));
        watcher.tick().await;
        loop {
            tokio::select! {
                _ = parent_sd.changed() => {
                    let _ = gen_tx.send(true);
                    for h in gen_handles.drain(..) {
                        h.abort();
                    }
                    break;
                }
                _ = watcher.tick() => {
                    let latest_cfg = sup_ctx.config_mgr.get();
                    let latest_syms = collect_active_symbols(&latest_cfg, sup_ctx.rule_engine.as_ref());
                    let latest_epoch = sup_ctx.catalog.as_ref().map_or(0, |c| c.epoch());
                    if latest_cfg.feed_mode != active_mode
                        || latest_syms != active_syms
                        || (latest_epoch != active_cat_epoch && active_cat_epoch == 1)
                    {
                        let _ = gen_tx.send(true);
                        for h in gen_handles.drain(..) {
                            h.abort();
                        }
                        active_mode = latest_cfg.feed_mode;
                        active_syms = latest_syms;
                        active_cat_epoch = latest_epoch;
                        let (next_tx, next_rx) = watch::channel(false);
                        gen_tx = next_tx;
                        gen_handles = launch_ws_generation(&latest_cfg, &active_syms, &sup_ctx, &next_rx);
                    } else {
                        active_cat_epoch = latest_epoch;
                    }
                }
            }
        }
    }));

    handles.push(tokio::spawn(run_market_simulator(
        ctx.config_mgr,
        ctx.store,
        ctx.sim_controller,
        shutdown.clone(),
    )));

    handles
}
