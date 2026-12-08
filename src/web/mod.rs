use std::time::Duration;

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::State;
use axum::http::{header, StatusCode};
use axum::response::{Html, IntoResponse};
use axum::routing::{get, post};
use axum::{Json, Router};
use rust_decimal_macros::dec;
use serde::{Deserialize, Serialize};
use serde_json::json;
use tower_http::cors::CorsLayer;

use crate::engine::ArbitrageEngine;
use crate::market::simulator::InjectedScenario;
use crate::types::{ExchangeId, StrategyKind};

const INDEX_HTML: &str = include_str!("../../web/index.html");
const STYLES_CSS: &str = include_str!("../../web/styles.css");
const APP_JS: &str = include_str!("../../web/app.js");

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

pub fn build_router(engine: ArbitrageEngine) -> Router {
    Router::new()
        .route("/", get(serve_index))
        .route("/styles.css", get(serve_css))
        .route("/app.js", get(serve_js))
        .route("/ws", get(ws_handler))
        .route("/api/health", get(api_health))
        .route("/api/state", get(api_state))
        .route("/api/control/pause", post(api_pause))
        .route("/api/control/strategy", post(api_toggle_strategy))
        .route("/api/control/circuit-breaker", post(api_circuit_breaker))
        .route("/api/sim/inject", post(api_sim_inject))
        .layer(CorsLayer::permissive())
        .with_state(engine)
}

async fn serve_index() -> Html<&'static str> {
    Html(INDEX_HTML)
}

async fn serve_css() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "text/css; charset=utf-8")],
        STYLES_CSS,
    )
}

async fn serve_js() -> impl IntoResponse {
    (
        [(
            header::CONTENT_TYPE,
            "application/javascript; charset=utf-8",
        )],
        APP_JS,
    )
}

async fn api_health(State(engine): State<ArbitrageEngine>) -> impl IntoResponse {
    Json(json!({
        "status": "ok",
        "service": "cex-arbitrage-system",
        "execution_mode": engine.config.execution_mode,
        "feed_mode": engine.config.feed_mode,
        "circuit_breaker_active": engine.risk_engine.is_circuit_breaker_active(),
    }))
}

async fn api_state(State(engine): State<ArbitrageEngine>) -> impl IntoResponse {
    Json(engine.dashboard_snapshot())
}

async fn api_pause(
    State(engine): State<ArbitrageEngine>,
    Json(req): Json<PauseRequest>,
) -> impl IntoResponse {
    engine.set_paused(req.paused);
    Json(ControlAck {
        ok: true,
        message: if req.paused {
            "Engine paused".to_string()
        } else {
            "Engine resumed".to_string()
        },
    })
}

async fn api_toggle_strategy(
    State(engine): State<ArbitrageEngine>,
    Json(req): Json<StrategyToggleRequest>,
) -> impl IntoResponse {
    engine
        .strategy_engine
        .set_enabled(req.strategy, req.enabled);
    Json(ControlAck {
        ok: true,
        message: format!("Strategy {:?} set to {}", req.strategy, req.enabled),
    })
}

async fn api_circuit_breaker(
    State(engine): State<ArbitrageEngine>,
    Json(req): Json<CircuitBreakerRequest>,
) -> impl IntoResponse {
    match req.action.as_str() {
        "trip" => {
            engine.risk_engine.trip_circuit_breaker(
                req.reason
                    .unwrap_or_else(|| "Manual operator kill-switch".to_string()),
            );
            (
                StatusCode::OK,
                Json(ControlAck {
                    ok: true,
                    message: "Circuit breaker tripped".to_string(),
                }),
            )
        }
        "reset" => {
            engine.risk_engine.reset_circuit_breaker();
            (
                StatusCode::OK,
                Json(ControlAck {
                    ok: true,
                    message: "Circuit breaker reset".to_string(),
                }),
            )
        }
        _ => (
            StatusCode::BAD_REQUEST,
            Json(ControlAck {
                ok: false,
                message: "Unknown action; expected 'trip' or 'reset'".to_string(),
            }),
        ),
    }
}

async fn api_sim_inject(
    State(engine): State<ArbitrageEngine>,
    Json(req): Json<InjectScenarioRequest>,
) -> impl IntoResponse {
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
        }
        _ => (
            StatusCode::BAD_REQUEST,
            Json(ControlAck {
                ok: false,
                message: "Unknown scenario".to_string(),
            }),
        ),
    }
}

async fn ws_handler(
    ws: WebSocketUpgrade,
    State(engine): State<ArbitrageEngine>,
) -> impl IntoResponse {
    ws.on_upgrade(move |socket| stream_dashboard_ws(socket, engine))
}

async fn stream_dashboard_ws(mut socket: WebSocket, engine: ArbitrageEngine) {
    let interval_ms = engine.config.server.ws_push_interval_ms.max(100);
    let mut ticker = tokio::time::interval(Duration::from_millis(interval_ms));

    loop {
        ticker.tick().await;
        let payload = engine.dashboard_snapshot();
        let Ok(json_text) = serde_json::to_string(&payload) else {
            continue;
        };
        if socket.send(Message::Text(json_text)).await.is_err() {
            break;
        }
    }
}
