//! Background RPA Scheduler, Reminder Delivery & Approved-Task Dispatcher.

use crate::config::AppSettings;
use crate::db::Db;
use crate::gateway::GatewayState;
use crate::models::{CreateRpaTaskRequest, CreateScheduleRequest, RpaEvent, RpaScheduledWorkflow};
use crate::rpa::{browser::BrowserManager, orchestrator, workflow_engine};
use crate::services::{bots, reminders};
use chrono::{Duration as ChronoDur, Utc};
use reqwest::Client;
use rusqlite::params;
use serde_json::json;
use std::sync::{Arc, RwLock};
use tokio::sync::broadcast;
use uuid::Uuid;

pub fn list_schedules(db: &Db) -> Vec<RpaScheduledWorkflow> {
    let Ok(conn) = db.open() else { return Vec::new(); };
    let Ok(mut stmt) = conn.prepare(
        "SELECT id, workflow_id, name, cron_expr, interval_seconds, enabled, next_run_at, last_run_at, last_task_id, created_at
         FROM rpa_scheduled_workflows ORDER BY created_at DESC;",
    ) else { return Vec::new(); };
    let Ok(rows) = stmt.query_map([], |r| {
        Ok(RpaScheduledWorkflow {
            id: r.get(0)?,
            workflow_id: r.get(1)?,
            name: r.get(2)?,
            cron_expr: r.get(3)?,
            interval_seconds: r.get(4)?,
            enabled: r.get::<_, i64>(5)? != 0,
            next_run_at: r.get(6)?,
            last_run_at: r.get(7)?,
            last_task_id: r.get(8)?,
            created_at: r.get(9)?,
        })
    }) else { return Vec::new(); };
    rows.filter_map(|x| x.ok()).collect()
}

pub fn create_schedule(db: &Db, req: &CreateScheduleRequest) -> Result<RpaScheduledWorkflow, String> {
    let id = Uuid::new_v4().to_string();
    let now_dt = Utc::now();
    let interval = req.interval_seconds.max(60);
    let next_run = (now_dt + ChronoDur::seconds(interval)).to_rfc3339();
    let now_s = now_dt.to_rfc3339();
    let conn = db.open().map_err(|e| e.to_string())?;
    conn.execute(
        "INSERT INTO rpa_scheduled_workflows (id, workflow_id, name, cron_expr, interval_seconds, enabled, next_run_at, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8);",
        params![
            id,
            req.workflow_id,
            req.name,
            req.cron_expr,
            interval,
            if req.enabled { 1 } else { 0 },
            next_run,
            now_s
        ],
    )
    .map_err(|e| e.to_string())?;
    list_schedules(db)
        .into_iter()
        .find(|s| s.id == id)
        .ok_or_else(|| "Failed loading created schedule".into())
}

pub fn toggle_schedule(db: &Db, sched_id: &str, enabled: bool) -> bool {
    let Ok(conn) = db.open() else { return false; };
    conn.execute(
        "UPDATE rpa_scheduled_workflows SET enabled = ?1 WHERE id = ?2;",
        params![if enabled { 1 } else { 0 }, sched_id],
    )
    .map(|n| n > 0)
    .unwrap_or(false)
}

pub fn delete_schedule(db: &Db, sched_id: &str) -> bool {
    let Ok(conn) = db.open() else { return false; };
    conn.execute("DELETE FROM rpa_scheduled_workflows WHERE id = ?1;", params![sched_id])
        .map(|n| n > 0)
        .unwrap_or(false)
}

pub fn spawn_background_scheduler(
    db: Db,
    settings: Arc<RwLock<AppSettings>>,
    gateway: Arc<GatewayState>,
    browser: BrowserManager,
    events_tx: broadcast::Sender<RpaEvent>,
) {
    tokio::spawn(async move {
        let http = Client::builder().timeout(std::time::Duration::from_secs(10)).build().unwrap_or_default();
        loop {
            let cfg = settings.read().unwrap().clone();
            let now_dt = Utc::now();
            let now_s = now_dt.to_rfc3339();

            // 1. Dispatch QUEUED RPA tasks (approved or newly recovered)
            for t in orchestrator::list_tasks(&db, Some("QUEUED"), 10) {
                let d2 = db.clone();
                let c2 = cfg.clone();
                let g2 = (*gateway).clone();
                let b2 = browser.clone();
                let tx2 = events_tx.clone();
                let tid = t.id.clone();
                tokio::spawn(async move {
                    workflow_engine::execute_task_to_completion(d2, c2, g2, b2, tx2, tid).await;
                });
            }

            // 2. Fire due scheduled workflows
            for sched in list_schedules(&db) {
                if sched.enabled && sched.next_run_at <= now_s {
                    if let Ok(created) = orchestrator::create_rpa_task(
                        &db,
                        &cfg,
                        Some(&gateway),
                        &events_tx,
                        CreateRpaTaskRequest {
                            goal: format!("Scheduled Workflow: {}", sched.name),
                            user_id: "default".into(),
                            priority: "P2_HIGH".into(),
                            workflow_id: Some(sched.workflow_id.clone()),
                            steps: None,
                            auto_execute: true,
                        },
                    )
                    .await
                    {
                        let next_dt = (now_dt + ChronoDur::seconds(sched.interval_seconds.max(60))).to_rfc3339();
                        if let Ok(conn) = db.open() {
                            let _ = conn.execute(
                                "UPDATE rpa_scheduled_workflows SET last_run_at = ?1, last_task_id = ?2, next_run_at = ?3 WHERE id = ?4;",
                                params![now_s, created.id, next_dt, sched.id],
                            );
                        }
                        orchestrator::emit_event(
                            &events_tx,
                            "SCHEDULE_TRIGGERED",
                            Some(&created.id),
                            Some("QUEUED"),
                            &format!("Triggered scheduled workflow '{}'", sched.name),
                            json!({"schedule_id": sched.id}),
                        );
                    }
                }
            }

            // 3. Deliver due reminders cleanly (plus Telegram push when configured)
            for rem in reminders::process_due_reminders(&db) {
                if cfg.telegram_enabled && !cfg.telegram_allowed_chat_id.trim().is_empty() {
                    let msg = format!(
                        "⏰ *Reminder Triggered:* {}",
                        rem.delivery_message.unwrap_or_else(|| "Task Reminder".into())
                    );
                    let _ = bots::send_telegram_message(&http, &cfg, &cfg.telegram_allowed_chat_id, &msg).await;
                }
            }

            tokio::time::sleep(std::time::Duration::from_secs(10)).await;
        }
    });
}
