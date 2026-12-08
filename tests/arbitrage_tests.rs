use std::sync::Arc;

use axum::body::{to_bytes, Body};
use axum::http::{Request, StatusCode};
use chrono::Utc;
use rust_decimal::Decimal;
use rust_decimal_macros::dec;
use serde_json::{json, Value};
use tower::ServiceExt;

use cex_arbitrage_system::config::{ExecutionMode, SystemConfig};
use cex_arbitrage_system::engine::ArbitrageEngine;
use cex_arbitrage_system::execution::coordinator::ExecutionCoordinator;
use cex_arbitrage_system::execution::live::{
    sign_binance_query, sign_bybit_v5_request, sign_okx_request,
};
use cex_arbitrage_system::execution::paper::PaperExecutor;
use cex_arbitrage_system::execution::portfolio::AccountPortfolio;
use cex_arbitrage_system::market::store::MarketStore;
use cex_arbitrage_system::risk::{RiskEngine, RiskRejectionReason};
use cex_arbitrage_system::strategy::funding::FundingRateStrategy;
use cex_arbitrage_system::strategy::spatial::SpatialArbitrageStrategy;
use cex_arbitrage_system::strategy::triangular::TriangularArbitrageStrategy;
use cex_arbitrage_system::types::{
    ExchangeId, ExecutionStatus, FeedSource, FundingRateTick, InstrumentType, OrderBookSnapshot,
    PriceLevel, StrategyKind,
};
use cex_arbitrage_system::web::build_router;

fn make_book(
    exchange: ExchangeId,
    symbol: &str,
    instrument: InstrumentType,
    bids: Vec<(Decimal, Decimal)>,
    asks: Vec<(Decimal, Decimal)>,
    ts_ms: i64,
) -> OrderBookSnapshot {
    OrderBookSnapshot {
        exchange,
        symbol: symbol.to_string(),
        instrument,
        bids: bids
            .into_iter()
            .map(|(p, q)| PriceLevel::new(p, q))
            .collect(),
        asks: asks
            .into_iter()
            .map(|(p, q)| PriceLevel::new(p, q))
            .collect(),
        timestamp_ms: ts_ms,
        sequence: 1,
        source: FeedSource::Simulated,
    }
}

#[test]
fn test_l2_orderbook_vwap_depth_sweep() {
    let now = Utc::now().timestamp_millis();
    let book = make_book(
        ExchangeId::Binance,
        "BTC/USDT",
        InstrumentType::Spot,
        vec![(dec!(95000), dec!(0.5)), (dec!(94900), dec!(1.0))],
        vec![(dec!(95010), dec!(0.2)), (dec!(95050), dec!(0.8))],
        now,
    );

    let buy_fill = book.vwap_buy_base(dec!(0.5)).expect("sufficient ask depth");
    assert_eq!(buy_fill.base_qty, dec!(0.5));
    assert_eq!(buy_fill.quote_qty, dec!(47517));
    assert_eq!(buy_fill.avg_price, dec!(95034));
    assert_eq!(buy_fill.worst_price, dec!(95050));

    assert!(book.vwap_buy_base(dec!(1.5)).is_none());

    let sell_fill = book
        .vwap_sell_base(dec!(1.0))
        .expect("sufficient bid depth");
    assert_eq!(sell_fill.avg_price, dec!(94950));
}

#[test]
fn test_spatial_arbitrage_detection_after_fees() {
    let cfg = SystemConfig::default();
    let store = MarketStore::new();
    let now = Utc::now().timestamp_millis();

    store.update_book(make_book(
        ExchangeId::Binance,
        "BTC/USDT",
        InstrumentType::Spot,
        vec![(dec!(94990), dec!(1.0))],
        vec![(dec!(95000), dec!(1.0))],
        now,
    ));
    store.update_book(make_book(
        ExchangeId::Okx,
        "BTC/USDT",
        InstrumentType::Spot,
        vec![(dec!(95320), dec!(1.0))],
        vec![(dec!(95340), dec!(1.0))],
        now,
    ));

    let strat = SpatialArbitrageStrategy::new(cfg.strategies.spatial.clone());
    let opps = strat.evaluate(&store, &cfg.exchanges, now);

    assert_eq!(opps.len(), 1);
    let opp = &opps[0];
    assert_eq!(opp.strategy, StrategyKind::Spatial);
    assert!(opp.net_edge_bps > dec!(14.0));
    assert!(opp.expected_profit_usd > Decimal::ZERO);
    assert_eq!(opp.legs[0].exchange, ExchangeId::Binance);
    assert_eq!(opp.legs[1].exchange, ExchangeId::Okx);
}

#[test]
fn test_funding_rate_cash_and_carry_detection() {
    let cfg = SystemConfig::default();
    let store = MarketStore::new();
    let now = Utc::now().timestamp_millis();

    store.update_book(make_book(
        ExchangeId::Okx,
        "ETH/USDT",
        InstrumentType::Spot,
        vec![(dec!(3399), dec!(10))],
        vec![(dec!(3400), dec!(10))],
        now,
    ));
    store.update_book(make_book(
        ExchangeId::Okx,
        "ETH/USDT",
        InstrumentType::Perp,
        vec![(dec!(3403), dec!(10))],
        vec![(dec!(3404), dec!(10))],
        now,
    ));
    store.update_funding(FundingRateTick {
        exchange: ExchangeId::Okx,
        symbol: "ETH/USDT".to_string(),
        funding_rate: dec!(0.0006),
        mark_price: dec!(3403.5),
        index_price: dec!(3400.0),
        next_funding_time_ms: now + 3_600_000,
        timestamp_ms: now,
        source: FeedSource::Simulated,
    });

    let strat = FundingRateStrategy::new(cfg.strategies.funding.clone());
    let opps = strat.evaluate(&store, &cfg.exchanges, now);

    assert_eq!(opps.len(), 1);
    let opp = &opps[0];
    assert_eq!(opp.strategy, StrategyKind::FundingRate);
    assert_eq!(opp.annualized_yield_pct, Some(dec!(65.70)));
    assert_eq!(opp.legs[0].instrument, InstrumentType::Spot);
    assert_eq!(opp.legs[1].instrument, InstrumentType::Perp);
}

#[test]
fn test_triangular_arbitrage_cycle_detection() {
    let cfg = SystemConfig::default();
    let store = MarketStore::new();
    let now = Utc::now().timestamp_millis();

    store.update_book(make_book(
        ExchangeId::Binance,
        "BTC/USDT",
        InstrumentType::Spot,
        vec![(dec!(99990), dec!(5))],
        vec![(dec!(100000), dec!(5))],
        now,
    ));
    store.update_book(make_book(
        ExchangeId::Binance,
        "ETH/BTC",
        InstrumentType::Spot,
        vec![(dec!(0.03470), dec!(50))],
        vec![(dec!(0.03475), dec!(50))],
        now,
    ));
    store.update_book(make_book(
        ExchangeId::Binance,
        "ETH/USDT",
        InstrumentType::Spot,
        vec![(dec!(3500), dec!(50))],
        vec![(dec!(3502), dec!(50))],
        now,
    ));

    let strat = TriangularArbitrageStrategy::new(cfg.strategies.triangular.clone());
    let opps = strat.evaluate(&store, &cfg.exchanges, now);

    assert!(!opps.is_empty());
    let top = &opps[0];
    assert_eq!(top.strategy, StrategyKind::Triangular);
    assert_eq!(top.legs.len(), 3);
    assert!(top.net_edge_bps > dec!(40.0));
}

#[tokio::test]
async fn test_single_leg_failure_triggers_automatic_rollback_and_neutralizes_delta() {
    let cfg = SystemConfig::default();
    let store = MarketStore::new();
    let now = Utc::now().timestamp_millis();

    store.update_book(make_book(
        ExchangeId::Binance,
        "BTC/USDT",
        InstrumentType::Spot,
        vec![(dec!(94990), dec!(2.0))],
        vec![(dec!(95000), dec!(2.0))],
        now,
    ));
    store.update_book(make_book(
        ExchangeId::Okx,
        "BTC/USDT",
        InstrumentType::Spot,
        vec![(dec!(95400), dec!(2.0))],
        vec![(dec!(95420), dec!(2.0))],
        now,
    ));

    let portfolio =
        AccountPortfolio::new_paper(&cfg.paper, &[ExchangeId::Binance, ExchangeId::Okx]);
    let initial_binance_btc = portfolio.spot_balance(ExchangeId::Binance, "BTC");
    let initial_okx_btc = portfolio.spot_balance(ExchangeId::Okx, "BTC");

    let risk = RiskEngine::new(cfg.risk.clone(), ExecutionMode::Paper);
    let paper = PaperExecutor::new(store.clone(), cfg.exchanges.clone(), portfolio.clone(), 0.0);

    paper.arm_one_shot_leg_failure(1);

    let coordinator = ExecutionCoordinator::new(
        Arc::new(paper),
        risk.clone(),
        store.clone(),
        cfg.exchanges.clone(),
    );

    let strat = SpatialArbitrageStrategy::new(cfg.strategies.spatial.clone());
    let opp = strat
        .evaluate(&store, &cfg.exchanges, now)
        .into_iter()
        .next()
        .expect("opportunity detected");

    risk.validate_opportunity(&opp, &store, &portfolio, now)
        .expect("passes pre-trade risk check");

    let report = coordinator.execute_opportunity(&opp).await;

    assert_eq!(report.status, ExecutionStatus::RolledBack);
    assert!(report.leg_results[0].success);
    assert!(!report.leg_results[1].success);
    assert_eq!(report.rollback_results.len(), 1);
    assert!(report.rollback_results[0].success);
    assert!(report.rollback_results[0].is_rollback);

    assert_eq!(
        portfolio.spot_balance(ExchangeId::Binance, "BTC"),
        initial_binance_btc
    );
    assert_eq!(
        portfolio.spot_balance(ExchangeId::Okx, "BTC"),
        initial_okx_btc
    );
    assert_eq!(risk.status_snapshot().consecutive_failures, 1);
}

#[test]
fn test_risk_engine_blocks_stale_books_and_circuit_breaker() {
    let cfg = SystemConfig::default();
    let store = MarketStore::new();
    let now = Utc::now().timestamp_millis();
    let stale_ts = now - 15_000;

    store.update_book(make_book(
        ExchangeId::Binance,
        "BTC/USDT",
        InstrumentType::Spot,
        vec![(dec!(94990), dec!(2.0))],
        vec![(dec!(95000), dec!(2.0))],
        stale_ts,
    ));
    store.update_book(make_book(
        ExchangeId::Okx,
        "BTC/USDT",
        InstrumentType::Spot,
        vec![(dec!(95400), dec!(2.0))],
        vec![(dec!(95420), dec!(2.0))],
        now,
    ));

    let portfolio =
        AccountPortfolio::new_paper(&cfg.paper, &[ExchangeId::Binance, ExchangeId::Okx]);
    let risk = RiskEngine::new(cfg.risk.clone(), ExecutionMode::Paper);
    let strat = SpatialArbitrageStrategy::new(cfg.strategies.spatial.clone());
    let opp = strat.evaluate(&store, &cfg.exchanges, now).remove(0);

    let err = risk
        .validate_opportunity(&opp, &store, &portfolio, now)
        .unwrap_err();
    assert!(matches!(err, RiskRejectionReason::StaleMarketData { .. }));

    risk.trip_circuit_breaker("Manual emergency test");
    let err_cb = risk
        .validate_opportunity(&opp, &store, &portfolio, now)
        .unwrap_err();
    assert!(matches!(
        err_cb,
        RiskRejectionReason::CircuitBreakerTripped(_)
    ));
}

#[test]
fn test_exchange_hmac_signatures() {
    let binance_sig = sign_binance_query(
        "NhqPtmdSJYdKjVHjA7PZj4Mge3R5YNiP1e3UZjInClVN65XAbvqqM6A7H5fATj0j",
        "symbol=LTCBTC&side=BUY&type=LIMIT&timeInForce=GTC&quantity=1&price=0.1&recvWindow=5000&timestamp=1499827319559",
    );
    assert_eq!(
        binance_sig,
        "c8db56825ae71d6d79447849e617115f4a920fa2acdcab2b053c4b2838bd6b71"
    );

    let okx_sig = sign_okx_request(
        "test_secret",
        "2026-12-08T00:00:00.000Z",
        "POST",
        "/api/v5/trade/order",
        "{\"instId\":\"BTC-USDT\"}",
    );
    assert!(!okx_sig.is_empty());

    let bybit_sig = sign_bybit_v5_request(
        "test_secret",
        1730000000000,
        "api_key_123",
        5000,
        "{\"category\":\"spot\"}",
    );
    assert_eq!(bybit_sig.len(), 64);
}

#[tokio::test]
async fn test_web_dashboard_and_control_endpoints() {
    let cfg = SystemConfig::default();
    let engine = ArbitrageEngine::new(cfg);
    let app = build_router(engine.clone());

    let health_res = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/health")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(health_res.status(), StatusCode::OK);

    let index_res = app
        .clone()
        .oneshot(Request::builder().uri("/").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(index_res.status(), StatusCode::OK);

    let cb_res = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/control/circuit-breaker")
                .header("content-type", "application/json")
                .body(Body::from("{\"action\":\"trip\",\"reason\":\"test\"}"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(cb_res.status(), StatusCode::OK);
    assert!(engine.risk_engine.is_circuit_breaker_active());
}

#[tokio::test]
async fn test_admin_hot_reload_strategies_risk_and_audit_trail() {
    let cfg = SystemConfig::default();
    let engine = ArbitrageEngine::new(cfg.clone());
    let now = Utc::now().timestamp_millis();

    // Seed a ~15 bps net spatial spread on BTC/USDT
    engine.store.update_book(make_book(
        ExchangeId::Binance,
        "BTC/USDT",
        InstrumentType::Spot,
        vec![(dec!(94990), dec!(2.0))],
        vec![(dec!(95000), dec!(2.0))],
        now,
    ));
    engine.store.update_book(make_book(
        ExchangeId::Okx,
        "BTC/USDT",
        InstrumentType::Spot,
        vec![(dec!(95320), dec!(2.0))],
        vec![(dec!(95340), dec!(2.0))],
        now,
    ));

    // Before admin mutation: opportunity is detected (15.1 bps >= default 4.5 bps)
    assert_eq!(engine.strategy_engine.scan_all(&engine.store, now).len(), 1);

    let app = build_router(engine.clone());

    // 1. Hot-update min_net_spread_bps to 25.0 via Admin API
    let mut updated_strats = cfg.strategies.clone();
    updated_strats.spatial.min_net_spread_bps = dec!(25.0);

    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri("/api/admin/config/strategies")
                .header("content-type", "application/json")
                .body(Body::from(serde_json::to_string(&updated_strats).unwrap()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(engine.config_mgr.version(), 2);

    // Immediately takes effect without restart: 15.1 bps < 25.0 bps => 0 opportunities!
    assert!(engine
        .strategy_engine
        .scan_all(&engine.store, now)
        .is_empty());

    // 2. Hot-update Risk max_order_notional_usd to $500 (below $1500 target notional)
    let mut updated_risk = cfg.risk.clone();
    updated_risk.max_order_notional_usd = dec!(500);
    let risk_res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri("/api/admin/config/risk")
                .header("content-type", "application/json")
                .body(Body::from(serde_json::to_string(&updated_risk).unwrap()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(risk_res.status(), StatusCode::OK);
    assert_eq!(engine.config_mgr.version(), 3);

    // 3. Verify Audit Trail logged both mutations
    let audit_res = app
        .oneshot(
            Request::builder()
                .uri("/api/admin/audit-logs")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(audit_res.status(), StatusCode::OK);
    let body_bytes = to_bytes(audit_res.into_body(), 65536).await.unwrap();
    let audit_json: Value = serde_json::from_slice(&body_bytes).unwrap();
    assert_eq!(audit_json["entries"].as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn test_admin_live_mode_safety_guard_and_masked_credentials_vault() {
    let cfg = SystemConfig::default();
    let engine = ArbitrageEngine::new(cfg.clone());
    let app = build_router(engine.clone());

    // Attempt switching to Live mode without API credentials -> must be blocked (400)!
    let bad_live_req = json!({
        "execution_mode": "live",
        "feed_mode": "hybrid_auto",
        "symbols": cfg.symbols,
        "exchanges": cfg.exchanges,
    });
    let res_blocked = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri("/api/admin/config/exchanges")
                .header("content-type", "application/json")
                .body(Body::from(bad_live_req.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res_blocked.status(), StatusCode::BAD_REQUEST);

    // Configure Binance API Key & Secret in Admin Vault
    let cred_res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri("/api/admin/credentials")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "binance_key": "ak_live_123456789",
                        "binance_secret": "sk_live_secret_xyz987"
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(cred_res.status(), StatusCode::OK);

    // Inspect GET /api/admin/credentials -> verify secret is never leaked and key is masked
    let get_cred_res = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/admin/credentials")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let cred_bytes = to_bytes(get_cred_res.into_body(), 16384).await.unwrap();
    let cred_str = String::from_utf8(cred_bytes.to_vec()).unwrap();
    assert!(!cred_str.contains("123456789"));
    assert!(!cred_str.contains("sk_live_secret_xyz987"));
    assert!(cred_str.contains("ak_****789"));

    // Now switching to Live mode succeeds!
    let res_allowed = app
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri("/api/admin/config/exchanges")
                .header("content-type", "application/json")
                .body(Body::from(bad_live_req.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res_allowed.status(), StatusCode::OK);
    assert_eq!(engine.config_mgr.get().execution_mode, ExecutionMode::Live);
}

#[tokio::test]
async fn test_hedged_position_lifecycle_funding_settlement_and_dual_leg_unwind() {
    let cfg = SystemConfig::default();
    let engine = ArbitrageEngine::new(cfg);
    let now = Utc::now().timestamp_millis();

    engine.store.update_book(make_book(
        ExchangeId::Okx,
        "ETH/USDT",
        InstrumentType::Spot,
        vec![(dec!(3399), dec!(20))],
        vec![(dec!(3400), dec!(20))],
        now,
    ));
    engine.store.update_book(make_book(
        ExchangeId::Okx,
        "ETH/USDT",
        InstrumentType::Perp,
        vec![(dec!(3405), dec!(20))],
        vec![(dec!(3406), dec!(20))],
        now,
    ));
    engine.store.update_funding(FundingRateTick {
        exchange: ExchangeId::Okx,
        symbol: "ETH/USDT".to_string(),
        funding_rate: dec!(0.0007), // 7 bps per 8h => 76.65% APR
        mark_price: dec!(3405.5),
        index_price: dec!(3400.0),
        next_funding_time_ms: now + 3_600_000,
        timestamp_ms: now,
        source: FeedSource::Simulated,
    });

    // 1. Evaluate step opens a tracked Spot-Perp HedgedPosition
    engine.evaluate_step().await;
    assert_eq!(engine.position_mgr.open_count(), 1);
    let open_pos = engine.position_mgr.all_positions().remove(0);
    assert!(engine.portfolio.perp_position(ExchangeId::Okx, "ETH/USDT") < Decimal::ZERO);

    // 2. Settle an 8-hour funding cycle -> accrues positive funding yield
    let collected = engine.settle_open_funding();
    assert!(collected > Decimal::ZERO);

    // 3. Unwind hedged position via Admin API (`POST /api/admin/positions/:id/close`)
    let app = build_router(engine.clone());
    let close_res = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!("/api/admin/positions/{}/close", open_pos.id))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(close_res.status(), StatusCode::OK);
    assert_eq!(engine.position_mgr.open_count(), 0);

    // Perp hedge position returned to flat (delta 0)
    assert_eq!(
        engine.portfolio.perp_position(ExchangeId::Okx, "ETH/USDT"),
        Decimal::ZERO
    );
}

#[tokio::test]
async fn test_inventory_rebalancer_skew_bias_and_sqlite_blotter() {
    use cex_arbitrage_system::positions::InventoryRebalancer;

    let cfg = SystemConfig::default();
    let engine = ArbitrageEngine::new(cfg);

    // Create heavy inventory skew: OKX holds 90k USDT / 0.05 BTC; Binance holds 5k USDT / 1.20 BTC
    engine
        .portfolio
        .set_spot_balance(ExchangeId::Okx, "USDT", dec!(90000));
    engine
        .portfolio
        .set_spot_balance(ExchangeId::Okx, "BTC", dec!(0.05));
    engine
        .portfolio
        .set_spot_balance(ExchangeId::Binance, "USDT", dec!(5000));
    engine
        .portfolio
        .set_spot_balance(ExchangeId::Binance, "BTC", dec!(1.20));
    engine
        .portfolio
        .set_spot_balance(ExchangeId::Bybit, "USDT", dec!(5000));
    engine
        .portfolio
        .set_spot_balance(ExchangeId::Bybit, "BTC", dec!(0.05));

    // Rebalancing route (Buy BTC on OKX using surplus USDT -> Sell BTC on Binance using surplus BTC)
    // must receive a NEGATIVE threshold discount (easier to trigger)!
    let discount_bps = InventoryRebalancer::route_skew_threshold_adjustment_bps(
        &engine.portfolio,
        ExchangeId::Okx,
        ExchangeId::Binance,
        "BTC/USDT",
        dec!(2.0),
    );
    assert!(discount_bps < dec!(-1.0));

    // Skew-worsening route (Buy Binance -> Sell OKX) must receive a POSITIVE penalty!
    let penalty_bps = InventoryRebalancer::route_skew_threshold_adjustment_bps(
        &engine.portfolio,
        ExchangeId::Binance,
        ExchangeId::Okx,
        "BTC/USDT",
        dec!(2.0),
    );
    assert!(penalty_bps > dec!(1.0));

    let skew_report = InventoryRebalancer::analyze(
        &engine.portfolio,
        &engine.store,
        &[ExchangeId::Binance, ExchangeId::Okx, ExchangeId::Bybit],
        dec!(75.0),
    );
    assert!(skew_report.has_high_skew);
    assert!(!skew_report.recommendations.is_empty());

    // Verify SQLite execution query endpoint responds cleanly
    let app = build_router(engine);
    let sq_res = app
        .oneshot(
            Request::builder()
                .uri("/api/admin/executions?strategy=all&status=all&limit=20")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(sq_res.status(), StatusCode::OK);
}

#[tokio::test]
async fn test_aes256_gcm_vault_and_rbac_four_role_risk_ceiling_enforcement() {
    use cex_arbitrage_system::security::SecretCipher;

    let cipher = SecretCipher::from_passphrase("institutional-master-key-2026", true);
    let enc = cipher.encrypt("sk_live_ultra_secret_999").unwrap();
    assert!(enc.starts_with("enc:v1:"));
    assert!(!enc.contains("sk_live_ultra_secret_999"));
    assert_eq!(cipher.decrypt(&enc).unwrap(), "sk_live_ultra_secret_999");

    let cfg = SystemConfig::default();
    let engine = ArbitrageEngine::new(cfg.clone());
    let app = build_router(engine.clone());

    // 1. Viewer role MUST be blocked (403 Forbidden) from any control/config mutation
    let viewer_res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/control/pause")
                .header("content-type", "application/json")
                .header("x-simulated-role", "viewer")
                .body(Body::from("{\"paused\":true}"))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(viewer_res.status(), StatusCode::FORBIDDEN);

    // 2. QuantOperator attempting to raise max_order_notional_usd ($50,000) above RiskOfficer ceiling ($25,000) -> 403!
    let mut excessive_risk = cfg.risk.clone();
    excessive_risk.max_order_notional_usd = dec!(50000);
    let trader_blocked = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri("/api/admin/config/risk")
                .header("content-type", "application/json")
                .header("x-simulated-role", "quant_operator")
                .body(Body::from(serde_json::to_string(&excessive_risk).unwrap()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(trader_blocked.status(), StatusCode::FORBIDDEN);

    // 3. RiskOfficer CAN update MasterRiskCeiling to $60,000 (200 OK), after which QuantOperator's $50,000 is allowed!
    let mut ceiling = engine.risk_engine.master_ceiling();
    ceiling.ceiling_max_order_usd = dec!(60000);
    let ro_ok = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri("/api/admin/risk/ceiling")
                .header("content-type", "application/json")
                .header("x-simulated-role", "risk_officer")
                .body(Body::from(serde_json::to_string(&ceiling).unwrap()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(ro_ok.status(), StatusCode::OK);

    let trader_now_ok = app
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri("/api/admin/config/risk")
                .header("content-type", "application/json")
                .header("x-simulated-role", "quant_operator")
                .body(Body::from(serde_json::to_string(&excessive_risk).unwrap()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(trader_now_ok.status(), StatusCode::OK);
}

#[test]
fn test_cross_venue_lcm_lot_quantizer_spot_fee_gross_up_and_dust_sweeper() {
    use cex_arbitrage_system::catalog::{common_base_step, quantize_dual_leg, InstrumentCatalog};
    use cex_arbitrage_system::oms::OmsAccountingEngine;

    let catalog = InstrumentCatalog::new();
    let bn_spot_btc = catalog
        .get(ExchangeId::Binance, "BTC/USDT", InstrumentType::Spot)
        .unwrap();
    let okx_perp_btc = catalog
        .get(ExchangeId::Okx, "BTC/USDT", InstrumentType::Perp)
        .unwrap();

    // Binance Spot step = 0.00001 BTC; OKX Swap = 1 contract * 0.01 BTC/contract => common step MUST be 0.01 BTC!
    assert_eq!(
        common_base_step(
            bn_spot_btc.effective_base_step(),
            okx_perp_btc.effective_base_step()
        ),
        dec!(0.01)
    );

    // With Spot Buy fee deducted in Base Asset (0.1% = 0.001, no BNB discount), buy leg MUST gross up above 0.02 BTC!
    let plan = quantize_dual_leg(
        &bn_spot_btc,
        &okx_perp_btc,
        dec!(2500),
        dec!(95000),
        dec!(95100),
        dec!(2.0),
        Some(dec!(0.001)),
    )
    .expect("valid quantized dual-leg plan");

    assert_eq!(plan.matched_net_base_qty, dec!(0.02));
    assert_eq!(plan.sell_order_base_qty, dec!(0.02));
    assert!(plan.buy_order_base_qty > plan.sell_order_base_qty);
    // Net received after 0.1% base fee >= 0.02 BTC sell leg (zero naked short delta!)
    assert!(plan.buy_order_base_qty * dec!(0.999) >= plan.sell_order_base_qty);

    // Verify OMS Dust Sweeper converts accumulated dust (>= $5) back into USDT
    let store = MarketStore::new();
    let now = Utc::now().timestamp_millis();
    store.update_book(make_book(
        ExchangeId::Okx,
        "ETH/USDT",
        InstrumentType::Spot,
        vec![(dec!(3400), dec!(5))],
        vec![(dec!(3401), dec!(5))],
        now,
    ));
    let cfg = SystemConfig::default();
    let portfolio = AccountPortfolio::new_paper(&cfg.paper, &[ExchangeId::Okx]);
    let before_usdt = portfolio.spot_balance(ExchangeId::Okx, "USDT");

    let oms = OmsAccountingEngine::new();
    oms.record_dust(ExchangeId::Okx, "ETH", dec!(0.0025)); // ~$8.50 >= $5 min_notional
    let (swept, recovered) = oms.sweep_ready_dust(&store, &portfolio);
    assert_eq!(swept, 1);
    assert!(recovered > dec!(8.0));
    assert!(portfolio.spot_balance(ExchangeId::Okx, "USDT") > before_usdt);
}

#[tokio::test]
async fn test_dynamic_subscription_governor_topic_pruning_and_ws_sharding() {
    let engine = ArbitrageEngine::new(SystemConfig::default());
    let initial_sub = engine.sub_governor.snapshot();
    // XRP/USDT & DOGE/USDT are disabled by default -> pruned_idle_topics_count > 0!
    assert!(initial_sub.pruned_idle_topics_count > 0);
    assert!(initial_sub.bandwidth_saved_pct > 20);

    let app = build_router(engine.clone());

    // Enable XRP/USDT rule with L2Top20 override -> SubscriptionGovernor adds topics dynamically!
    let mut xrp_rule = engine.rule_engine.get_rule("XRP/USDT").unwrap();
    xrp_rule.enabled = true;
    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri("/api/admin/rules")
                .header("content-type", "application/json")
                .body(Body::from(serde_json::to_string(&xrp_rule).unwrap()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    assert!(engine.sub_governor.snapshot().active_topics_count > initial_sub.active_topics_count);

    // Lower max_streams_per_ws_shard to 5 -> forces multi-connection WS sharding across exchanges!
    let mut gov_cfg = engine.sub_governor.config();
    gov_cfg.max_streams_per_ws_shard = 5;
    let shard_res = app
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri("/api/admin/subscriptions/config")
                .header("content-type", "application/json")
                .body(Body::from(serde_json::to_string(&gov_cfg).unwrap()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(shard_res.status(), StatusCode::OK);
    assert!(engine.sub_governor.snapshot().total_ws_shards >= 4);
}

#[test]
fn test_auto_graph_triangular_cycle_discovery() {
    use cex_arbitrage_system::rules::discover_triangular_cycles;

    let pairs = vec![
        "BTC/USDT".to_string(),
        "ETH/USDT".to_string(),
        "SOL/USDT".to_string(),
        "ETH/BTC".to_string(),
        "SOL/BTC".to_string(),
        "SOL/ETH".to_string(),
    ];
    let cycles = discover_triangular_cycles(&pairs, &["USDT"]);
    assert_eq!(cycles.len(), 3);
    let names: Vec<String> = cycles.into_iter().map(|c| c.name).collect();
    assert!(names.contains(&"USDT-BTC-ETH".to_string()));
    assert!(names.contains(&"USDT-BTC-SOL".to_string()));
    assert!(names.contains(&"USDT-ETH-SOL".to_string()));
}

#[test]
fn test_black_swan_shields_frozen_wallet_trap_depeg_and_venue_isolation() {
    let engine = ArbitrageEngine::new(SystemConfig::default());
    let now = Utc::now().timestamp_millis();

    // 1. Seed a 240 bps Suspicious Spread Trap on ETH/USDT (> 150 bps rational cap) -> Blocked!
    engine.store.update_book(make_book(
        ExchangeId::Binance,
        "ETH/USDT",
        InstrumentType::Spot,
        vec![(dec!(3399), dec!(20))],
        vec![(dec!(3400), dec!(20))],
        now,
    ));
    engine.store.update_book(make_book(
        ExchangeId::Okx,
        "ETH/USDT",
        InstrumentType::Spot,
        vec![(dec!(3482), dec!(20))],
        vec![(dec!(3485), dec!(20))],
        now,
    ));
    let trap_opp = engine
        .strategy_engine
        .scan_all(&engine.store, now)
        .remove(0);
    let err_trap = engine
        .risk_engine
        .validate_opportunity(&trap_opp, &engine.store, &engine.portfolio, now)
        .unwrap_err();
    assert!(matches!(
        err_trap,
        RiskRejectionReason::SuspiciousSpreadTrap { .. }
    ));

    // 2. Normal 25 bps spread, but OKX suspends ETH deposits/withdrawals -> Blocked by Frozen-Wallet Shield!
    engine.store.update_book(make_book(
        ExchangeId::Okx,
        "ETH/USDT",
        InstrumentType::Spot,
        vec![(dec!(3411), dec!(20))],
        vec![(dec!(3412), dec!(20))],
        now,
    ));
    engine
        .catalog
        .set_wallet_transfer_status(ExchangeId::Okx, "ETH", false, false);
    let normal_opp = engine
        .strategy_engine
        .scan_all(&engine.store, now)
        .remove(0);
    let err_wallet = engine
        .risk_engine
        .validate_opportunity(&normal_opp, &engine.store, &engine.portfolio, now)
        .unwrap_err();
    assert!(matches!(
        err_wallet,
        RiskRejectionReason::SuspiciousSpreadTrap { .. }
    ));
    engine
        .catalog
        .set_wallet_transfer_status(ExchangeId::Okx, "ETH", true, true);

    // 3. Stablecoin Depeg Shield: USDC/USDT drops to 0.9910 (90 bps > 35 bps limit) -> Blocked!
    engine.store.update_book(make_book(
        ExchangeId::Binance,
        "USDC/USDT",
        InstrumentType::Spot,
        vec![(dec!(0.9909), dec!(50000))],
        vec![(dec!(0.9911), dec!(50000))],
        now,
    ));
    let err_depeg = engine
        .risk_engine
        .validate_opportunity(&normal_opp, &engine.store, &engine.portfolio, now)
        .unwrap_err();
    assert!(matches!(
        err_depeg,
        RiskRejectionReason::StablecoinDepegDetected { .. }
    ));

    // Restore USDC peg, then test Per-Venue Isolation on OKX
    engine.store.update_book(make_book(
        ExchangeId::Binance,
        "USDC/USDT",
        InstrumentType::Spot,
        vec![(dec!(0.9999), dec!(50000))],
        vec![(dec!(1.0001), dec!(50000))],
        now,
    ));
    engine.risk_engine.set_venue_isolated(ExchangeId::Okx, true);
    let err_iso = engine
        .risk_engine
        .validate_opportunity(&normal_opp, &engine.store, &engine.portfolio, now)
        .unwrap_err();
    assert!(matches!(err_iso, RiskRejectionReason::VenueIsolated(_)));
}

#[test]
fn test_protected_nav_in_flight_transfer_and_macro_base_inventory_beta_hedge() {
    let engine = ArbitrageEngine::new(SystemConfig::default());
    let now = Utc::now().timestamp_millis();
    for ex in ExchangeId::ALL {
        engine.store.update_book(make_book(
            ex,
            "BTC/USDT",
            InstrumentType::Spot,
            vec![(dec!(95000), dec!(5))],
            vec![(dec!(95010), dec!(5))],
            now,
        ));
    }

    // Record baseline Protected NAV before withdrawal
    let baseline_dd = engine.evaluate_protected_nav_drawdown_usd();
    assert_eq!(baseline_dd, Decimal::ZERO);

    // Initiate $25,000 USDT transfer from OKX -> Bybit:
    // Solana is closed on Bybit, so router MUST select Arbitrum One ($0.10 fee < TRC20 $1.00)!
    let tx = engine
        .treasury
        .initiate_cross_chain_transfer(
            &engine.portfolio,
            &engine.catalog,
            &engine.store,
            ExchangeId::Okx,
            ExchangeId::Bybit,
            "USDT",
            dec!(25000),
        )
        .expect("optimal chain selected");
    assert_eq!(tx.chain, "Arbitrum One");
    assert_eq!(tx.chain_fee, dec!(0.10));

    // Wallet equity dropped by $25,000, yet Protected NAV drawdown is ONLY $0.10 (the chain fee) — ZERO false drawdown stop!
    let protected_dd = engine.evaluate_protected_nav_drawdown_usd();
    assert_eq!(protected_dd, dec!(0.10));
    assert!(!engine.risk_engine.is_circuit_breaker_active());

    // Settle transfer arrival and sync 100% Macro Base-Inventory Perp Hedge
    engine
        .treasury
        .settle_transfer(tx.transfer_id, &engine.portfolio)
        .unwrap();
    assert_eq!(engine.treasury.in_flight_usd(&engine.store), Decimal::ZERO);

    let macro_snap = engine
        .treasury
        .sync_macro_base_inventory_hedge(&engine.portfolio, &engine.store);
    assert_eq!(macro_snap.overall_coverage_pct, dec!(100.0));
    assert_eq!(macro_snap.net_unhedged_beta_usd, Decimal::ZERO);
}

#[tokio::test]
async fn test_event_driven_backtester_config_version_rollback_and_prometheus_metrics() {
    let cfg = SystemConfig::default();
    let orig_spread = cfg.strategies.spatial.min_net_spread_bps;
    let engine = ArbitrageEngine::new(cfg.clone());
    let app = build_router(engine.clone());

    // 1. Run Event-Driven Latency Backtest via REST API
    let bt_res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/admin/backtest/run")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "symbol": "ETH/USDT",
                        "archetype": "spatial_maker_taker",
                        "initial_capital_usd": "50000",
                        "order_notional_usd": "1500",
                        "min_net_spread_bps": "3.0",
                        "network_latency_ms": 14,
                        "fee_bps_per_leg": "7.5",
                        "ticks_count": 1200
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(bt_res.status(), StatusCode::OK);
    let bt_bytes = to_bytes(bt_res.into_body(), 65536).await.unwrap();
    let bt_json: Value = serde_json::from_slice(&bt_bytes).unwrap();
    assert!(bt_json["report"]["executed_trades"].as_u64().unwrap() > 0);

    // 2. Mutate strategy spread to 33.0 bps (v2), then 1-Click Rollback to v1 -> becomes v3 with orig_spread!
    let mut s2 = cfg.strategies.clone();
    s2.spatial.min_net_spread_bps = dec!(33.0);
    let _ = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PUT")
                .uri("/api/admin/config/strategies")
                .header("content-type", "application/json")
                .body(Body::from(serde_json::to_string(&s2).unwrap()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        engine
            .config_mgr
            .get()
            .strategies
            .spatial
            .min_net_spread_bps,
        dec!(33.0)
    );

    let rb_res = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/admin/config/rollback/1")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(rb_res.status(), StatusCode::OK);
    assert_eq!(engine.config_mgr.version(), 3);
    assert_eq!(
        engine
            .config_mgr
            .get()
            .strategies
            .spatial
            .min_net_spread_bps,
        orig_spread
    );

    // 3. Scrape Prometheus OpenMetrics endpoint GET /metrics
    let prom_res = app
        .oneshot(
            Request::builder()
                .uri("/metrics")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(prom_res.status(), StatusCode::OK);
    let prom_bytes = to_bytes(prom_res.into_body(), 32768).await.unwrap();
    let prom_text = String::from_utf8(prom_bytes.to_vec()).unwrap();
    assert!(prom_text.contains("arbitrage_protected_nav_usd"));
    assert!(prom_text.contains("arbitrage_active_ws_topics"));
}
