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

    bots::log_pairing_status_with_db(&db, &shared_settings.read().unwrap());
    {
        let c = shared_settings.read().unwrap();
        tracing::info!(
            "Telegram config: enabled={}, token_present={}, allowed_chat_configured={}",
            c.telegram_enabled,
            !c.telegram_bot_token.trim().is_empty(),
            !c.telegram_allowed_chat_id.trim().is_empty()
        );
    }
    // Start durable background memory extraction worker (retry + dead-letter queue)
    let mq_db = db.clone();
    let mq_cfg = shared_settings.clone();
    let mq_gw = gateway.clone();
    tokio::spawn(async move {
        let mm = meiyon::memory::MemoryManager::new(mq_db.clone());
        loop {
            if let Some(job) = mm.store.claim_next_memory_job() {
                let cfg_snap = mq_cfg.read().unwrap().clone();
                let recent = mm.store.get_recent_session_messages(&job.user_id, &job.session_id, 6);
                let applied = mm
                    .extractor
                    .extract_and_apply_with_llm(
                        Some(&mq_gw),
                        Some(&cfg_snap),
                        &job.user_id,
                        &job.session_id,
                        &job.user_message,
                        &job.assistant_message,
                        &recent,
                    )
                    .await;
                mm.store.complete_memory_job(&job.id);
                if !applied.is_empty() {
                    meiyon::memory::hybrid_sync::maybe_push_debounced(mq_db.clone(), cfg_snap);
                }
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            } else {
                tokio::time::sleep(std::time::Duration::from_secs(2)).await;
            }
        }
    });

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
