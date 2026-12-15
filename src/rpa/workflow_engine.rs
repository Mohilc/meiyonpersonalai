//! Checkpoint-Persistent DAG Workflow Engine with Retries, Timeouts, HITL Pause & Crash Recovery.

use crate::config::AppSettings;
use crate::db::Db;
use crate::gateway::GatewayState;
use crate::models::{RpaEvent, TaskState};
use crate::rpa::{automations, browser::BrowserManager, orchestrator};
use crate::security::validate_tool_execution;
use crate::services::audit;
use chrono::Utc;
use rusqlite::params;
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use std::time::Duration;
use tokio::sync::broadcast;

static ACTIVE_TASKS: once_cell_shim::DashOnce = once_cell_shim::DashOnce::new();

mod once_cell_shim {
    use dashmap::DashSet;
    use std::sync::OnceLock;
    pub struct DashOnce(OnceLock<DashSet<String>>);
    impl DashOnce {
        pub const fn new() -> Self { Self(OnceLock::new()) }
        pub fn get(&self) -> &DashSet<String> { self.0.get_or_init(DashSet::new) }
    }
}

/// Executes an RPA task from its current persisted step checkpoint until terminal state, pause, or HITL wait.
pub async fn execute_task_to_completion(
    db: Db,
    settings: AppSettings,
    gateway: GatewayState,
    browser: BrowserManager,
    events_tx: broadcast::Sender<RpaEvent>,
    task_id: String,
) {
    if !ACTIVE_TASKS.get().insert(task_id.clone()) {
        return; // Already running on a worker
    }
    struct Guard(String);
    impl Drop for Guard {
        fn drop(&mut self) {
            ACTIVE_TASKS.get().remove(&self.0);
        }
    }
    let _guard = Guard(task_id.clone());

    orchestrator::update_task_state(&db, &events_tx, &task_id, TaskState::Running, None, None);

    loop {
        let Ok(Some(task)) = orchestrator::get_task(&db, &task_id) else {
            return;
        };
        if matches!(task.state, TaskState::Paused | TaskState::Cancelled) || task.state.is_terminal() {
            return;
        }

        let steps = task.steps;
        let completed_indices: HashSet<i64> = steps
            .iter()
            .filter(|s| matches!(s.state.as_str(), "COMPLETED" | "SKIPPED"))
            .map(|s| s.step_index)
            .collect();

        let mut prior_map: HashMap<i64, Value> = HashMap::new();
        for s in &steps {
            if let Some(ref o) = s.output {
                prior_map.insert(s.step_index, o.clone());
            }
        }

        let next_step = steps.iter().find(|s| {
            matches!(s.state.as_str(), "PENDING" | "APPROVED")
                && s.depends_on.iter().all(|dep| completed_indices.contains(dep))
        });

        let Some(step) = next_step.cloned() else {
            // Either all done or blocked/waiting
            if steps.iter().any(|s| s.state == "WAITING_FOR_APPROVAL") {
                orchestrator::update_task_state(&db, &events_tx, &task_id, TaskState::WaitingForApproval, None, None);
                return;
            }
            if steps.iter().any(|s| s.state == "FAILED") {
                orchestrator::update_task_state(&db, &events_tx, &task_id, TaskState::Failed, Some("One or more DAG steps failed"), None);
                return;
            }
            let summary_val = json!({
                "status": "COMPLETED",
                "steps_completed": steps.iter().filter(|s| s.state == "COMPLETED").count(),
                "outputs": prior_map.iter().map(|(k, v)| (k.to_string(), v.clone())).collect::<Map<String, Value>>(),
            });
            let _ = automations::run_file_organize(
                &db,
                &settings,
                &json!({"action": "write_report", "name": format!("rpa_task_{}.md", &task_id[..task_id.len().min(8)])}),
                &summary_val,
            );
            orchestrator::update_task_state(&db, &events_tx, &task_id, TaskState::Completed, None, Some(&summary_val));
            return;
        };

        // Re-check policy + HITL gate dynamically
        let pol = validate_tool_execution(&db, &step.tool_name, &settings.autonomy_mode, &step.input);
        if !pol.allowed {
            mark_step_failed(&db, &step.id, &pol.reason);
            orchestrator::update_task_state(&db, &events_tx, &task_id, TaskState::Failed, Some(&pol.reason), None);
            return;
        }

        let already_approved = step.state == "APPROVED";
        if (step.requires_approval || pol.requires_approval) && !already_approved {
            let payload = json!({
                "tool_name": step.tool_name,
                "task_id": task_id,
                "step_id": step.id,
                "input": step.input,
            });
            if let Ok(app) = audit::create_approval_request(
                &db,
                &format!("RPA Step: {}", step.name),
                &format!("Task '{}' requests permission to run '{}' ({}).", task.goal, step.tool_name, pol.risk_level),
                &payload,
                &pol.risk_level,
                &settings.autonomy_mode,
            ) {
                if let Ok(conn) = db.open() {
                    let _ = conn.execute(
                        "UPDATE rpa_execution_steps SET state = 'WAITING_FOR_APPROVAL', approval_id = ?1 WHERE id = ?2;",
                        params![app.id, step.id],
                    );
                }
                orchestrator::emit_event(
                    &events_tx,
                    "APPROVAL_REQUIRED",
                    Some(&task_id),
                    Some("WAITING_FOR_APPROVAL"),
                    &format!("Waiting for approval on '{}'", step.name),
                    json!({"step_id": step.id, "approval_id": app.id}),
                );
                orchestrator::update_task_state(&db, &events_tx, &task_id, TaskState::WaitingForApproval, None, None);
                return;
            }
        }

        // Mark step RUNNING
        let now = Utc::now().to_rfc3339();
        if let Ok(conn) = db.open() {
            let _ = conn.execute(
                "UPDATE rpa_execution_steps SET state = 'RUNNING', started_at = ?1 WHERE id = ?2;",
                params![now, step.id],
            );
            let _ = conn.execute(
                "UPDATE rpa_tasks SET current_step_idx = ?1, updated_at = ?2 WHERE id = ?3;",
                params![step.step_index, now, task_id],
            );
        }
        orchestrator::emit_event(
            &events_tx,
            "STEP_STARTED",
            Some(&task_id),
            Some("RUNNING"),
            &format!("Running step {}: {}", step.step_index, step.name),
            json!({"step_index": step.step_index, "tool": step.tool_name}),
        );

        let prior_json = json!(prior_map.iter().map(|(k, v)| (k.to_string(), v.clone())).collect::<Map<String, Value>>());
        let mut last_err = String::new();
        let mut step_out: Option<Value> = None;

        for attempt in 0..=step.max_retries.max(0) {
            let timeout = Duration::from_secs(step.timeout_sec.clamp(5, 180) as u64);
            let fut = automations::execute_rpa_tool(
                &db,
                &settings,
                &gateway,
                &browser,
                &step.tool_name,
                &step.input,
                &prior_json,
                already_approved,
            );
            match tokio::time::timeout(timeout, fut).await {
                Ok(Ok(val)) => {
                    step_out = Some(val);
                    break;
                }
                Ok(Err(e)) => {
                    last_err = e;
                }
                Err(_) => {
                    last_err = format!("Step '{}' timed out after {}s", step.name, step.timeout_sec);
                }
            }
            if attempt < step.max_retries {
                if let Ok(conn) = db.open() {
                    let _ = conn.execute(
                        "UPDATE rpa_execution_steps SET retry_count = retry_count + 1 WHERE id = ?1;",
                        params![step.id],
                    );
                }
                tokio::time::sleep(Duration::from_millis(250 * ((attempt as u64) + 1))).await;
            }
        }

        match step_out {
            Some(val) => {
                let done_at = Utc::now().to_rfc3339();
                let cp = json!({"completed_at": done_at, "step_index": step.step_index});
                if let Ok(conn) = db.open() {
                    let _ = conn.execute(
                        "UPDATE rpa_execution_steps SET state = 'COMPLETED', output_json = ?1, checkpoint_json = ?2, completed_at = ?3 WHERE id = ?4;",
                        params![val.to_string(), cp.to_string(), done_at, step.id],
                    );
                }
                orchestrator::emit_event(
                    &events_tx,
                    "STEP_COMPLETED",
                    Some(&task_id),
                    Some("RUNNING"),
                    &format!("Completed step {}: {}", step.step_index, step.name),
                    json!({"step_index": step.step_index, "output": val}),
                );
            }
            None => {
                mark_step_failed(&db, &step.id, &last_err);
                orchestrator::update_task_state(&db, &events_tx, &task_id, TaskState::Failed, Some(&last_err), None);
                return;
            }
        }
    }
}

fn mark_step_failed(db: &Db, step_id: &str, err: &str) {
    let now = Utc::now().to_rfc3339();
    if let Ok(conn) = db.open() {
        let _ = conn.execute(
            "UPDATE rpa_execution_steps SET state = 'FAILED', error_message = ?1, completed_at = ?2 WHERE id = ?3;",
            params![err, now, step_id],
        );
    }
}

/// Re-queues any tasks left mid-execution when the server restarted.
pub fn recover_unfinished_tasks(db: &Db, events_tx: &broadcast::Sender<RpaEvent>) -> usize {
    let Ok(conn) = db.open() else { return 0; };
    let now = Utc::now().to_rfc3339();
    let count = conn
        .execute(
            "UPDATE rpa_tasks SET state = 'QUEUED', updated_at = ?1 WHERE state = 'RUNNING';",
            params![now],
        )
        .unwrap_or(0);
    if count > 0 {
        let _ = conn.execute(
            "UPDATE rpa_execution_steps SET state = 'PENDING' WHERE state = 'RUNNING';",
            [],
        );
        orchestrator::emit_event(
            events_tx,
            "RECOVERY",
            None,
            Some("QUEUED"),
            &format!("Recovered {} interrupted RPA tasks from SQLite checkpoints.", count),
            json!({"recovered": count}),
        );
    }
    count
}
