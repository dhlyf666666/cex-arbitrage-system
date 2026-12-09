pub mod admin;
pub mod enterprise;

use std::sync::Arc;
use std::time::Duration;

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::routing::{delete, get, post, put};
use axum::{Json, Router};
use rust_decimal_macros::dec;
use serde::{Deserialize, Serialize};
use serde_json::json;
use tower_http::cors::CorsLayer;

use crate::engine::ArbitrageEngine;
use crate::market::simulator::InjectedScenario;
use crate::types::{ExchangeId, StrategyKind};
use crate::web::admin::require_mutation_session;

#[derive(Debug, Deserialize)]
pub struct PauseRequest {
    pub paused: bool,
}

#[derive(Debug, Deserialize)]
pub struct StrategyToggleRequest {
    pub strategy: StrategyKind,
    pub enabled: bool,
}

#[derive(Debug, Deserialize)]
pub struct CircuitBreakerRequest {
    pub action: String,
    pub reason: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct InjectScenarioRequest {
    pub scenario: String,
}

#[derive(Debug, Serialize)]
pub struct ControlAck {
    pub ok: bool,
    pub message: String,
}

/// Builds the physically isolated **Read-Only Observation `Desk-API` Router** (default `:8081`).
/// Zero admin, secret, or order-mutation endpoints are mounted on this surface so it can be
/// safely exposed to trading-floor dashboards without VPN elevation.
pub fn build_desk_readonly_router(engine: ArbitrageEngine) -> Router {
    Router::new()
        .route("/", get(api_desk_discovery))
        .route("/ws", get(ws_handler))
        .route("/metrics", get(enterprise::prometheus_metrics))
        .route("/api/health", get(api_health))
        .route("/api/state", get(api_state))
        .route("/api/desk/state", get(api_state))
        .route("/api/desk/fleet", get(enterprise::get_desk_fleet_readonly))
        .layer(CorsLayer::permissive())
        .with_state(engine)
}

/// Builds the **Enterprise `Admin-API` & Cluster Fleet Coordinator Router** (default `:8080`).
/// Pure JSON/WS API service — completely decoupled from the standalone `frontend/` web apps.
pub fn build_router(engine: ArbitrageEngine) -> Router {
    Router::new()
        // Pure API Service Discovery Manifest (Frontend apps live independently in `frontend/`)
        .route("/", get(api_control_discovery))
        .route("/ws", get(ws_handler))
        // Observability & Prometheus OpenMetrics
        .route("/metrics", get(enterprise::prometheus_metrics))
        .route("/api/health", get(api_health))
        .route("/api/state", get(api_state))
        .route("/api/desk/state", get(api_state))
        .route("/api/desk/fleet", get(enterprise::get_desk_fleet_readonly))
        // RBAC Auth & Session
        .route("/api/auth/status", get(admin::api_auth_status))
        .route("/api/auth/login", post(enterprise::api_login))
        .route(
            "/api/admin/users",
            get(enterprise::get_rbac_users).post(enterprise::upsert_rbac_user),
        )
        // Quick operator runtime controls
        .route("/api/control/pause", post(api_pause))
        .route("/api/control/strategy", post(api_toggle_strategy))
        .route("/api/control/circuit-breaker", post(api_circuit_breaker))
        .route("/api/sim/inject", post(api_sim_inject))
        // v3.0 Distributed Worker Fleet & Strategy Placement Scheduler APIs
        .route("/api/admin/fleet", get(enterprise::get_admin_fleet))
        .route(
            "/api/admin/fleet/assign",
            post(enterprise::assign_strategy_to_worker),
        )
        .route(
            "/api/admin/fleet/nodes/:id/drain",
            post(enterprise::drain_or_resume_worker_node),
        )
        .route(
            "/api/admin/fleet/nodes/:id/failover-drill",
            post(enterprise::trigger_worker_failover_drill),
        )
        .route(
            "/api/admin/fleet/policy",
            put(enterprise::update_fleet_policy_api),
        )
        // Internal Worker <-> Control-Plane Authenticated RPC
        .route(
            "/api/v1/cluster/internal/register",
            post(enterprise::internal_worker_register),
        )
        .route(
            "/api/v1/cluster/internal/heartbeat",
            post(enterprise::internal_worker_heartbeat),
        )
        .route(
            "/api/v1/cluster/internal/telemetry",
            post(enterprise::internal_worker_telemetry),
        )
        // Enterprise Domain APIs
        .route(
            "/api/admin/accounts",
            get(enterprise::list_accounts).put(enterprise::upsert_account),
        )
        .route(
            "/api/admin/accounts/:id",
            delete(enterprise::delete_account),
        )
        .route(
            "/api/admin/accounts/:id/diagnostics",
            post(enterprise::diagnose_account),
        )
        .route("/api/admin/catalog", get(enterprise::get_catalog))
        .route(
            "/api/admin/catalog/spec",
            put(enterprise::upsert_catalog_spec),
        )
        .route(
            "/api/admin/catalog/sync",
            post(enterprise::sync_catalog_live),
        )
        .route(
            "/api/admin/catalog/wallet-status",
            post(enterprise::set_wallet_transfer_status),
        )
        .route(
            "/api/admin/rules",
            get(enterprise::list_rules)
                .put(enterprise::upsert_rule)
                .delete(enterprise::delete_rule),
        )
        .route(
            "/api/admin/instances",
            get(enterprise::list_instances).put(enterprise::upsert_instance),
        )
        .route(
            "/api/admin/instances/:id",
            delete(enterprise::delete_instance),
        )
        .route(
            "/api/admin/presets/:template_id/instantiate",
            post(enterprise::instantiate_preset),
        )
        .route(
            "/api/admin/subscriptions",
            get(enterprise::get_subscriptions),
        )
        .route(
            "/api/admin/subscriptions/config",
            put(enterprise::update_subscription_governor),
        )
        .route("/api/admin/treasury", get(enterprise::get_treasury))
        .route(
            "/api/admin/treasury/transfer",
            post(enterprise::initiate_treasury_transfer),
        )
        .route(
            "/api/admin/treasury/transfer/:id/settle",
            post(enterprise::settle_treasury_transfer),
        )
        .route(
            "/api/admin/treasury/macro-hedge/sync",
            post(enterprise::sync_macro_hedge),
        )
        .route(
            "/api/admin/treasury/macro-hedge",
            delete(enterprise::clear_macro_hedge),
        )
        .route(
            "/api/admin/treasury/reconcile",
            post(enterprise::reconcile_treasury_ledger),
        )
        .route(
            "/api/admin/oms/dust/sweep",
            post(enterprise::sweep_oms_dust),
        )
        .route(
            "/api/admin/oms/waterfall",
            get(enterprise::get_pnl_waterfall),
        )
        .route("/api/admin/backtest/run", post(enterprise::run_backtest))
        .route("/api/admin/decay", get(enterprise::get_alpha_decay))
        .route(
            "/api/admin/risk/ceiling",
            get(enterprise::get_risk_ceiling).put(enterprise::update_risk_ceiling),
        )
        .route(
            "/api/admin/risk/isolate-venue",
            post(enterprise::isolate_venue),
        )
        .route(
            "/api/admin/config/versions",
            get(enterprise::list_config_versions),
        )
        .route(
            "/api/admin/config/rollback/:version",
            post(enterprise::rollback_config_version),
        )
        // v2.0 Cluster Sharding, Strategy Fault Sandbox & 500-Pair Stress Benchmark APIs
        .route("/api/admin/cluster", get(enterprise::get_cluster_runtime))
        .route(
            "/api/admin/cluster/shards",
            put(enterprise::resize_cluster_shards_api),
        )
        .route(
            "/api/admin/cluster/sandbox/:id/reset",
            post(enterprise::reset_strategy_sandbox),
        )
        .route(
            "/api/admin/cluster/fault-drill",
            post(enterprise::trigger_sandbox_fault_drill),
        )
        .route(
            "/api/admin/cluster/benchmark",
            post(enterprise::run_cluster_stress_benchmark),
        )
        // Core System Config, Vault, Positions, Alerts & Audit Trail
        .route("/api/admin/config", get(admin::get_admin_config))
        .route(
            "/api/admin/config/strategies",
            put(admin::update_strategies_config),
        )
        .route(
            "/api/admin/config/exchanges",
            put(admin::update_exchanges_config),
        )
        .route("/api/admin/config/risk", put(admin::update_risk_config))
        .route("/api/admin/config/alerts", put(admin::update_alerts_config))
        .route(
            "/api/admin/config/import-toml",
            post(admin::import_toml_config),
        )
        .route("/api/admin/config/reset", post(admin::reset_factory_config))
        .route(
            "/api/admin/credentials",
            get(admin::get_credentials_status).put(admin::update_credentials),
        )
        .route(
            "/api/admin/positions/:id/close",
            post(admin::close_position_handler),
        )
        .route(
            "/api/admin/positions/settle-funding",
            post(admin::settle_funding_handler),
        )
        .route(
            "/api/admin/portfolio/balance",
            post(admin::set_wallet_balance),
        )
        .route(
            "/api/admin/portfolio/rebalance",
            post(admin::execute_rebalance_handler),
        )
        .route(
            "/api/admin/portfolio/reset",
            post(admin::reset_paper_portfolio),
        )
        .route("/api/admin/executions", get(admin::query_sqlite_executions))
        .route("/api/admin/alerts/ack", post(admin::ack_all_alerts))
        .route("/api/admin/alerts/test", post(admin::send_test_alert))
        .route("/api/admin/telemetry", delete(admin::clear_telemetry))
        .route(
            "/api/admin/export/executions.csv",
            get(admin::export_executions_csv),
        )
        .route("/api/admin/audit-logs", get(admin::get_audit_logs))
        .layer(CorsLayer::permissive())
        .with_state(engine)
}

async fn api_control_discovery(State(engine): State<ArbitrageEngine>) -> impl IntoResponse {
    let fleet = engine.fleet.snapshot(&engine);
    Json(json!({
        "service": "arb-control-api",
        "version": "3.0.0",
        "architecture": "decoupled-frontend-backend + autonomous-worker-fleet",
        "online_workers": fleet.online_workers_count,
        "separated_frontends": {
            "admin_web_console": "http://127.0.0.1:3000",
            "desk_observation_web": "http://127.0.0.1:3001"
        },
        "api_surfaces": {
            "admin_api": fleet.admin_api_origin,
            "desk_readonly_api": fleet.desk_api_origin,
            "worker_internal_rpc": "/api/v1/cluster/internal/*"
        }
    }))
}

async fn api_desk_discovery(State(engine): State<ArbitrageEngine>) -> impl IntoResponse {
    Json(json!({
        "service": "arb-desk-api",
        "version": "3.0.0",
        "read_only": true,
        "surface": "strictly-read-only-telemetry",
        "online_workers": engine.fleet.online_worker_count(),
        "endpoints": ["/api/health", "/api/desk/state", "/api/desk/fleet", "/ws", "/metrics"]
    }))
}

async fn api_health(State(engine): State<ArbitrageEngine>) -> impl IntoResponse {
    let cfg = engine.config_mgr.get();
    Json(json!({
        "status": "ok",
        "service": "arb-control-api",
        "version": "3.0.0",
        "online_workers": engine.fleet.online_worker_count(),
        "config_version": engine.config_mgr.version(),
        "execution_mode": cfg.execution_mode,
        "feed_mode": cfg.feed_mode,
        "circuit_breaker_active": engine.risk_engine.is_circuit_breaker_active(),
    }))
}

async fn api_state(State(engine): State<ArbitrageEngine>) -> impl IntoResponse {
    Json(engine.dashboard_snapshot())
}

async fn api_pause(
    headers: HeaderMap,
    State(engine): State<ArbitrageEngine>,
    Json(req): Json<PauseRequest>,
) -> impl IntoResponse {
    let sess = match require_mutation_session(&headers, &engine) {
        Ok(s) => s,
        Err(err) => return err.into_response(),
    };
    engine.set_paused(req.paused);
    engine.audit_store.record(
        sess.username,
        "operations",
        if req.paused { "pause" } else { "resume" },
        if req.paused {
            "Paused order dispatch engine"
        } else {
            "Resumed order dispatch engine"
        },
        engine.config_mgr.version(),
    );
    Json(ControlAck {
        ok: true,
        message: if req.paused {
            "Engine paused".to_string()
        } else {
            "Engine resumed".to_string()
        },
    })
    .into_response()
}

async fn api_toggle_strategy(
    headers: HeaderMap,
    State(engine): State<ArbitrageEngine>,
    Json(req): Json<StrategyToggleRequest>,
) -> impl IntoResponse {
    let sess = match require_mutation_session(&headers, &engine) {
        Ok(s) => s,
        Err(err) => return err.into_response(),
    };
    engine
        .strategy_engine
        .set_enabled(req.strategy, req.enabled);
    engine.audit_store.record(
        sess.username,
        "strategies",
        "toggle_strategy",
        format!("Set strategy {:?} enabled={}", req.strategy, req.enabled),
        engine.config_mgr.version(),
    );
    Json(ControlAck {
        ok: true,
        message: format!("Strategy {:?} set to {}", req.strategy, req.enabled),
    })
    .into_response()
}

async fn api_circuit_breaker(
    headers: HeaderMap,
    State(engine): State<ArbitrageEngine>,
    Json(req): Json<CircuitBreakerRequest>,
) -> impl IntoResponse {
    let sess = match require_mutation_session(&headers, &engine) {
        Ok(s) => s,
        Err(err) => return err.into_response(),
    };
    match req.action.as_str() {
        "trip" => {
            let reason = req
                .reason
                .unwrap_or_else(|| "Manual operator kill-switch".to_string());
            engine.risk_engine.trip_circuit_breaker(reason.clone());
            engine.audit_store.record(
                sess.username,
                "risk",
                "trip_circuit_breaker",
                format!("Tripped circuit breaker: {}", reason),
                engine.config_mgr.version(),
            );
            (
                StatusCode::OK,
                Json(ControlAck {
                    ok: true,
                    message: "Circuit breaker tripped".to_string(),
                }),
            )
                .into_response()
        }
        "reset" => {
            engine.risk_engine.reset_circuit_breaker();
            engine.audit_store.record(
                sess.username,
                "risk",
                "reset_circuit_breaker",
                "Reset risk circuit breaker",
                engine.config_mgr.version(),
            );
            (
                StatusCode::OK,
                Json(ControlAck {
                    ok: true,
                    message: "Circuit breaker reset".to_string(),
                }),
            )
                .into_response()
        }
        _ => (
            StatusCode::BAD_REQUEST,
            Json(ControlAck {
                ok: false,
                message: "Unknown action; expected 'trip' or 'reset'".to_string(),
            }),
        )
            .into_response(),
    }
}

async fn api_sim_inject(
    headers: HeaderMap,
    State(engine): State<ArbitrageEngine>,
    Json(req): Json<InjectScenarioRequest>,
) -> impl IntoResponse {
    if let Err(err) = require_mutation_session(&headers, &engine) {
        return err.into_response();
    }
    engine.risk_engine.clear_cooldown();
    match req.scenario.as_str() {
        "spatial" => {
            engine.sim_controller.inject(
                InjectedScenario::SpatialDislocation {
                    symbol: "ETH/USDT".to_string(),
                    cheap_exchange: ExchangeId::Binance,
                    rich_exchange: ExchangeId::Bybit,
                    spread_bps: dec!(38),
                },
                1_600,
            );
            (
                StatusCode::OK,
                Json(ControlAck {
                    ok: true,
                    message: "Injected 38 bps ETH/USDT cross-CEX spatial spread".to_string(),
                }),
            )
                .into_response()
        }
        "funding" => {
            engine.sim_controller.inject(
                InjectedScenario::FundingSpike {
                    symbol: "SOL/USDT".to_string(),
                    exchange: ExchangeId::Okx,
                    funding_rate_bps: dec!(6.8),
                },
                2_000,
            );
            (
                StatusCode::OK,
                Json(ControlAck {
                    ok: true,
                    message: "Injected +6.8 bps (74% APR) SOL/USDT funding spike on OKX"
                        .to_string(),
                }),
            )
                .into_response()
        }
        "triangular" => {
            engine.sim_controller.inject(
                InjectedScenario::TriangularDislocation {
                    exchange: ExchangeId::Binance,
                    cross_symbol: "ETH/BTC".to_string(),
                    discount_bps: dec!(45),
                },
                1_600,
            );
            (
                StatusCode::OK,
                Json(ControlAck {
                    ok: true,
                    message: "Injected 45 bps ETH/BTC triangular cycle dislocation on Binance"
                        .to_string(),
                }),
            )
                .into_response()
        }
        "rollback" => {
            engine.trigger_rollback_demo();
            (
                StatusCode::OK,
                Json(ControlAck {
                    ok: true,
                    message:
                        "Armed one-shot Leg-2 fault + spatial spread to trigger emergency rollback"
                            .to_string(),
                }),
            )
                .into_response()
        }
        "frozen_wallet_trap" => {
            engine.sim_controller.inject(
                InjectedScenario::SpatialDislocation {
                    symbol: "ETH/USDT".to_string(),
                    cheap_exchange: ExchangeId::Binance,
                    rich_exchange: ExchangeId::Okx,
                    spread_bps: dec!(220),
                },
                2_000,
            );
            (
                StatusCode::OK,
                Json(ControlAck {
                    ok: true,
                    message: "Injected 220 bps suspicious spread trap -> intercepted by Black-Swan Shield!".to_string(),
                }),
            )
                .into_response()
        }
        "wick_sniper" => {
            engine.sim_controller.inject(
                InjectedScenario::WickDislocation {
                    symbol: "SOL/USDT".to_string(),
                    target_exchange: ExchangeId::Bybit,
                    wick_drop_bps: dec!(320),
                },
                2_200,
            );
            (
                StatusCode::OK,
                Json(ControlAck {
                    ok: true,
                    message: "Injected -320 bps (3.2%) SOL/USDT flash wick on Bybit while Binance+OKX anchors hold -> Dislocation Sniper engaged!".to_string(),
                }),
            )
                .into_response()
        }
        _ => (
            StatusCode::BAD_REQUEST,
            Json(ControlAck {
                ok: false,
                message: "Unknown scenario".to_string(),
            }),
        )
            .into_response(),
    }
}

async fn ws_handler(
    ws: WebSocketUpgrade,
    State(engine): State<ArbitrageEngine>,
) -> impl IntoResponse {
    ws.on_upgrade(move |socket| stream_dashboard_ws(socket, engine))
}

async fn stream_dashboard_ws(mut socket: WebSocket, engine: ArbitrageEngine) {
    let mut rcu_sub = engine.cluster.rcu_broadcaster.subscribe();
    let initial = engine.cluster.rcu_broadcaster.latest_cached_json();
    if initial.is_empty() {
        engine.publish_rcu_snapshot();
    }
    let first_frame = engine.cluster.rcu_broadcaster.latest_cached_json();
    if !first_frame.is_empty()
        && socket
            .send(Message::Text((*first_frame).clone()))
            .await
            .is_err()
    {
        return;
    }

    let fallback_ms = engine.config_mgr.get().server.ws_push_interval_ms.max(200) * 3;
    let mut fallback_ticker = tokio::time::interval(Duration::from_millis(fallback_ms));
    fallback_ticker.tick().await;

    loop {
        tokio::select! {
            changed = rcu_sub.rx.changed() => {
                if changed.is_err() {
                    break;
                }
                let frame = Arc::clone(&rcu_sub.rx.borrow_and_update());
                if !frame.is_empty() && socket.send(Message::Text((*frame).clone())).await.is_err() {
                    break;
                }
            }
            _ = fallback_ticker.tick() => {
                // Fallback only if background RCU publisher is not running (e.g. control-plane standalone test)
                if engine.cluster.rcu_broadcaster.snapshot().frames_published_total <= 1 {
                    engine.publish_rcu_snapshot();
                }
            }
        }
    }
}
