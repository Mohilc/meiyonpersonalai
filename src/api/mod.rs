pub mod legacy_routes;
pub mod rpa_routes;

use crate::config::SharedSettings;
use crate::db::Db;
use crate::gateway::{gateway_router, GatewayState};
use crate::rpa::RpaRuntime;
use axum::{
    extract::State,
    response::Html,
    routing::get,
    Json, Router,
};
use serde_json::{json, Value};
use std::sync::Arc;
use tower_http::cors::CorsLayer;
use tower_http::services::ServeDir;

#[derive(Clone)]
pub struct AppState {
    pub db: Db,
    pub settings: SharedSettings,
    pub gateway: Arc<GatewayState>,
    pub rpa: Arc<RpaRuntime>,
}

async fn root_banner(State(st): State<Arc<AppState>>) -> Json<Value> {
    let cfg = st.settings.read().unwrap().clone();
    Json(json!({
        "app": cfg.app_name,
        "version": cfg.app_version,
        "runtime": "pure-rust",
        "mode": "HEADLESS_TELEGRAM_WHATSAPP_ONLY",
        "control_center_url": "/control-center",
        "rpa_health": "/api/rpa/health",
        "gateway_health": "/health",
        "autonomy_mode": cfg.autonomy_mode,
        "telegram_enabled": cfg.telegram_enabled,
        "whatsapp_enabled": cfg.whatsapp_enabled,
    }))
}

async fn control_center_ui() -> Html<&'static str> {
    Html(include_str!("../ui/control_center.html"))
}

pub fn build_router(state: Arc<AppState>) -> Router {
    let reports_dir = state.settings.read().unwrap().reports_dir.clone();
    let _ = std::fs::create_dir_all(&reports_dir);

    let app_router = Router::new()
        .route("/", get(root_banner))
        .route("/control-center", get(control_center_ui))
        .merge(rpa_routes::router())
        .merge(legacy_routes::router())
        .nest_service("/static/reports", ServeDir::new(reports_dir))
        .with_state(state.clone());

    app_router
        .merge(gateway_router(state.gateway.clone()))
        .layer(CorsLayer::permissive())
}
