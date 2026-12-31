//! Meiyon Unified Pure-Rust Personal AI Manager, MeiyonGate LLM Gateway & Agentic RPA Server.

use meiyon::api::{build_router, AppState};
use meiyon::config::AppSettings;
use meiyon::db::Db;
use meiyon::gateway::GatewayState;
use meiyon::rpa::RpaRuntime;
use meiyon::services::{bots, verification_rag};
use std::sync::{Arc, RwLock};
use tokio::net::TcpListener;
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")))
        .init();

    // Ensure rustls crypto provider is registered for TLS IMAP/HTTPS/WebSocket clients
    let _ = tokio_rustls::rustls::crypto::aws_lc_rs::default_provider().install_default();

    let cfg = AppSettings::from_env();
    let bind_addr = format!("{}:{}", cfg.host, cfg.port);

    let db = Db::new(cfg.db_path.clone());
    if let Err(e) = db.init(&cfg.autonomy_mode) {
        tracing::error!("Database initialization error: {}", e);
        std::process::exit(1);
    }

    verification_rag::ensure_baseline_indexed(&db);
    // Synchronously restore encrypted Supabase snapshot (conversations, turns, memories, pairing)
    // with a bounded timeout before binding HTTP or starting the Telegram poller.
    meiyon::memory::hybrid_sync::hydrate_on_startup_sync(&db, &cfg).await;

    let shared_settings = Arc::new(RwLock::new(cfg));
    let gateway = GatewayState::from_env();
    let rpa = Arc::new(RpaRuntime::new(db.clone(), shared_settings.clone(), gateway.clone()));
    rpa.spawn_workers();

    bots::log_pairing_status(&shared_settings.read().unwrap());
    {
        let c = shared_settings.read().unwrap();
        tracing::info!(
            "Telegram config: enabled={}, token_present={}, allowed_chat_configured={}",
            c.telegram_enabled,
            !c.telegram_bot_token.trim().is_empty(),
            !c.telegram_allowed_chat_id.trim().is_empty()
        );
    }
    // Start concurrent Telegram long-poller when enabled
    let poller_db = db.clone();
    let poller_cfg = shared_settings.clone();
    let poller_gw = gateway.clone();
    tokio::spawn(async move {
        bots::run_continuous_telegram_poller(poller_db, poller_cfg, poller_gw).await;
    });

    let app_state = Arc::new(AppState {
        db,
        settings: shared_settings,
        gateway,
        rpa,
    });

    let router = build_router(app_state);
    let listener = TcpListener::bind(&bind_addr)
        .await
        .unwrap_or_else(|e| panic!("Failed to bind {}: {}", bind_addr, e));

    tracing::info!(
        "Meiyon Unified Pure-Rust Server & RPA Control Center listening on http://{}",
        bind_addr
    );

    axum::serve(listener, router)
        .await
        .expect("Axum HTTP server error");
}
