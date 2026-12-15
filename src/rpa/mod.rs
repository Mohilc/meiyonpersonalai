pub mod automations;
pub mod browser;
pub mod desktop;
pub mod orchestrator;
pub mod scheduler;
pub mod workflow_engine;

use crate::config::AppSettings;
use crate::db::Db;
use crate::gateway::GatewayState;
use crate::models::RpaEvent;
use browser::BrowserManager;
use std::sync::{Arc, RwLock};
use tokio::sync::broadcast;

#[derive(Clone)]
pub struct RpaRuntime {
    pub db: Db,
    pub settings: Arc<RwLock<AppSettings>>,
    pub gateway: Arc<GatewayState>,
    pub browser: BrowserManager,
    pub events_tx: broadcast::Sender<RpaEvent>,
}

impl RpaRuntime {
    pub fn new(db: Db, settings: Arc<RwLock<AppSettings>>, gateway: Arc<GatewayState>) -> Self {
        let (events_tx, _) = broadcast::channel(256);
        let browser = BrowserManager::new();
        workflow_engine::recover_unfinished_tasks(&db, &events_tx);
        Self {
            db,
            settings,
            gateway,
            browser,
            events_tx,
        }
    }

    pub fn spawn_workers(&self) {
        scheduler::spawn_background_scheduler(
            self.db.clone(),
            self.settings.clone(),
            self.gateway.clone(),
            self.browser.clone(),
            self.events_tx.clone(),
        );
    }

    pub fn dispatch_task(&self, task_id: String) {
        let cfg = self.settings.read().unwrap().clone();
        let d = self.db.clone();
        let g = (*self.gateway).clone();
        let b = self.browser.clone();
        let tx = self.events_tx.clone();
        tokio::spawn(async move {
            workflow_engine::execute_task_to_completion(d, cfg, g, b, tx, task_id).await;
        });
    }
}
