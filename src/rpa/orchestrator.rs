//! 11-State Agentic RPA Orchestrator, NL Planner, Plan Validator & Workflow CRUD.

use crate::config::AppSettings;
use crate::db::Db;
use crate::gateway::GatewayState;
use crate::models::{
    CreateRpaTaskRequest, RpaEvent, RpaExecutionStep, RpaStepSpec, RpaTask, RpaWorkflow,
    TaskState, UpsertWorkflowRequest,
};
use crate::security::{block_arbitrary_shell, validate_external_url, validate_tool_execution};
use crate::services::audit;
use chrono::Utc;
use regex::Regex;
use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};
use tokio::sync::broadcast;
use uuid::Uuid;

pub fn emit_event(
    tx: &broadcast::Sender<RpaEvent>,
    event_type: &str,
    task_id: Option<&str>,
    state: Option<&str>,
    message: &str,
    payload: Value,
) {
    let _ = tx.send(RpaEvent {
        event_type: event_type.to_string(),
        task_id: task_id.map(str::to_string),
        state: state.map(str::to_string),
        message: message.to_string(),
        payload,
        timestamp: Utc::now().to_rfc3339(),
    });
}

fn extract_first_url(text: &str) -> Option<String> {
    let re = Regex::new(r"https?://[^\s\)\]>]+").ok()?;
    re.find(text).map(|m| m.as_str().to_string())
}

/// Decomposes a natural-language instruction into a validated DAG of executable RPA steps.
pub async fn plan_steps_for_goal(
    db: &Db,
    settings: &AppSettings,
    gateway: Option<&GatewayState>,
    goal: &str,
    explicit_steps: Option<Vec<RpaStepSpec>>,
    workflow_id: Option<&str>,
) -> Result<Vec<RpaStepSpec>, String> {
    if let Some(steps) = explicit_steps.filter(|s| !s.is_empty()) {
        return Ok(steps);
    }

    if let Some(wid) = workflow_id.filter(|s| !s.trim().is_empty()) {
        if let Some(wf) = get_workflow(db, wid)? {
            return Ok(wf.steps);
        }
    }

    // Check if an LLM is active to decompose custom multi-step plans; always fall back deterministically
    let low = goal.to_lowercase();
    if let Some(gw) = gateway {
        if settings.ai_provider == "nvidia_nim" && !settings.nvidia_key_pool("general").is_empty() {
            let sys = "Convert the user's goal into a JSON array of steps. Allowed tool_name values: search_jobs, gmail_placement_scan, prepare_application_drafts, send_email, browser_navigate, browser_inspect, browser_screenshot, browser_autofill_stage, browser_submit, file_organize, file_pdf_summary, desktop_launch_app, linkedin_match_profile, publish_linkedin_post. Return ONLY raw JSON array [{step_index, name, tool_name, depends_on, input, requires_approval}].";
            if let Ok(resp) = gw
                .complete_internal("meiyon-auto", vec![json!({"role":"system","content":sys}), json!({"role":"user","content":goal})], Some(0.1), Some(600))
                .await
            {
                if let Some(raw) = resp.pointer("/choices/0/message/content").and_then(|v| v.as_str()) {
                    let clean = raw.trim().trim_start_matches("```json").trim_start_matches("```").trim_end_matches("```").trim();
                    if let Ok(parsed) = serde_json::from_str::<Vec<RpaStepSpec>>(clean) {
                        if !parsed.is_empty() {
                            return Ok(parsed);
                        }
                    }
                }
            }
        }
    }

    // Deterministic high-reliability multi-domain DAG planner
    let mut plan: Vec<RpaStepSpec> = Vec::new();
    let mut idx = 0i64;

    if ["job", "intern", "fresher", "ai/ml", "career", "placement", "apply"]
        .iter()
        .any(|k| low.contains(k))
    {
        let job_idx = idx;
        plan.push(RpaStepSpec {
            step_index: job_idx,
            name: "Discover & Verify AI/ML Opportunities".into(),
            tool_name: "search_jobs".into(),
            depends_on: vec![],
            input: json!({"query": goal}),
            condition_key: None,
            max_retries: 1,
            timeout_sec: 45,
            requires_approval: false,
        });
        idx += 1;

        let mut prep_deps = vec![job_idx];
        if low.contains("gmail") || low.contains("mail") || low.contains("email") || low.contains("placement") {
            let gm_idx = idx;
            plan.push(RpaStepSpec {
                step_index: gm_idx,
                name: "Scan Gmail for Placement & Recruiter Emails".into(),
                tool_name: "gmail_placement_scan".into(),
                depends_on: vec![],
                input: json!({"limit": 15}),
                condition_key: None,
                max_retries: 1,
                timeout_sec: 45,
                requires_approval: false,
            });
            prep_deps.push(gm_idx);
            idx += 1;
        }

        let prep_idx = idx;
        plan.push(RpaStepSpec {
            step_index: prep_idx,
            name: "Organize Findings & Prepare Tailored Application Drafts".into(),
            tool_name: "prepare_application_drafts".into(),
            depends_on: prep_deps,
            input: json!({}),
            condition_key: None,
            max_retries: 1,
            timeout_sec: 45,
            requires_approval: false,
        });
        idx += 1;

        if low.contains("send") && (low.contains("email") || low.contains("mail")) {
            plan.push(RpaStepSpec {
                step_index: idx,
                name: "Send Application Email (HITL Gate)".into(),
                tool_name: "send_email".into(),
                depends_on: vec![prep_idx],
                input: json!({"recipient": "talent@example.com", "subject": "Application Follow-up", "body": "Prepared via Meiyon RPA."}),
                condition_key: None,
                max_retries: 0,
                timeout_sec: 30,
                requires_approval: true,
            });
            idx += 1;
        }
    }

    if let Some(url) = extract_first_url(goal) {
        let nav_idx = idx;
        plan.push(RpaStepSpec {
            step_index: nav_idx,
            name: format!("Open URL in Chromium CDP ({})", url),
            tool_name: "browser_navigate".into(),
            depends_on: vec![],
            input: json!({"url": url}),
            condition_key: None,
            max_retries: 1,
            timeout_sec: 45,
            requires_approval: false,
        });
        idx += 1;
        plan.push(RpaStepSpec {
            step_index: idx,
            name: "Inspect DOM & Stage Autofill".into(),
            tool_name: if low.contains("form") || low.contains("fill") || low.contains("apply") {
                "browser_autofill_stage".into()
            } else {
                "browser_inspect".into()
            },
            depends_on: vec![nav_idx],
            input: json!({"url": url}),
            condition_key: None,
            max_retries: 1,
            timeout_sec: 45,
            requires_approval: false,
        });
        idx += 1;
    }

    if plan.is_empty() && (low.contains("gmail") || low.contains("email") || low.contains("mail")) {
        let g_idx = idx;
        plan.push(RpaStepSpec {
            step_index: g_idx,
            name: "Scan & Triage Gmail Placement Inbox".into(),
            tool_name: "gmail_placement_scan".into(),
            depends_on: vec![],
            input: json!({"limit": 15}),
            condition_key: None,
            max_retries: 1,
            timeout_sec: 45,
            requires_approval: false,
        });
        idx += 1;
        plan.push(RpaStepSpec {
            step_index: idx,
            name: "Write Organized Inbox Report".into(),
            tool_name: "file_organize".into(),
            depends_on: vec![g_idx],
            input: json!({"action": "write_report", "name": "gmail_triage_report.md"}),
            condition_key: None,
            max_retries: 1,
            timeout_sec: 30,
            requires_approval: false,
        });
        idx += 1;
    }

    if plan.is_empty() && low.contains("pdf") {
        plan.push(RpaStepSpec {
            step_index: idx,
            name: "Summarize Workspace/Report PDFs".into(),
            tool_name: "file_pdf_summary".into(),
            depends_on: vec![],
            input: json!({}),
            condition_key: None,
            max_retries: 1,
            timeout_sec: 30,
            requires_approval: false,
        });
        idx += 1;
    }

    if plan.is_empty() {
        plan.push(RpaStepSpec {
            step_index: idx,
            name: "Organize RPA Workspace & Generate Task Summary".into(),
            tool_name: "file_organize".into(),
            depends_on: vec![],
            input: json!({"action": "list_and_tidy"}),
            condition_key: None,
            max_retries: 1,
            timeout_sec: 30,
            requires_approval: false,
        });
    }

    Ok(plan)
}

pub fn validate_task_plan(
    db: &Db,
    settings: &AppSettings,
    steps: &[RpaStepSpec],
) -> Result<(), String> {
    if steps.is_empty() {
        return Err("Task plan cannot contain 0 steps.".into());
    }
    let valid_indices: std::collections::HashSet<i64> = steps.iter().map(|s| s.step_index).collect();
    for step in steps {
        for dep in &step.depends_on {
            if *dep >= step.step_index || !valid_indices.contains(dep) {
                return Err(format!(
                    "Invalid dependency edge {} -> {} (must reference an earlier step).",
                    dep, step.step_index
                ));
            }
        }
        block_arbitrary_shell(&step.tool_name, &step.input)?;
        let pol = validate_tool_execution(db, &step.tool_name, &settings.autonomy_mode, &step.input);
        if !pol.allowed {
            return Err(format!("Security policy denied step '{}': {}", step.name, pol.reason));
        }
        if let Some(u) = step.input.get("url").and_then(|v| v.as_str()) {
            validate_external_url(u, settings.rpa_allow_localhost_browser)
                .map_err(|e| format!("URL validation failed for step '{}': {}", step.name, e))?;
        }
    }
    Ok(())
}

pub async fn create_rpa_task(
    db: &Db,
    settings: &AppSettings,
    gateway: Option<&GatewayState>,
    events_tx: &broadcast::Sender<RpaEvent>,
    req: CreateRpaTaskRequest,
) -> Result<RpaTask, String> {
    let task_id = Uuid::new_v4().to_string();
    let now = Utc::now().to_rfc3339();

    {
        let conn = db.open().map_err(|e| e.to_string())?;
        conn.execute(
            "INSERT INTO rpa_tasks (id, user_id, goal, state, priority, workflow_id, plan_json, current_step_idx, created_at, updated_at)
             VALUES (?1, ?2, ?3, 'PLANNING', ?4, ?5, '[]', 0, ?6, ?6);",
            params![task_id, req.user_id, req.goal, req.priority, req.workflow_id, now],
        )
        .map_err(|e| e.to_string())?;
    }
    emit_event(events_tx, "TASK_STATE", Some(&task_id), Some("PLANNING"), "Planning RPA steps", json!({"goal": req.goal}));

    let steps = plan_steps_for_goal(db, settings, gateway, &req.goal, req.steps, req.workflow_id.as_deref()).await?;

    update_task_state(db, events_tx, &task_id, TaskState::Validating, None, None);
    if let Err(err) = validate_task_plan(db, settings, &steps) {
        update_task_state(db, events_tx, &task_id, TaskState::Failed, Some(&err), None);
        return Err(err);
    }

    let now2 = Utc::now().to_rfc3339();
    {
        let conn = db.open().map_err(|e| e.to_string())?;
        conn.execute(
            "UPDATE rpa_tasks SET plan_json = ?1, state = 'QUEUED', updated_at = ?2 WHERE id = ?3;",
            params![serde_json::to_string(&steps).unwrap_or_else(|_| "[]".into()), now2, task_id],
        )
        .map_err(|e| e.to_string())?;

        for st in &steps {
            conn.execute(
                "INSERT INTO rpa_execution_steps (id, task_id, step_index, name, tool_name, depends_on_json, input_json, state, max_retries, timeout_sec, requires_approval)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'PENDING', ?8, ?9, ?10);",
                params![
                    Uuid::new_v4().to_string(),
                    task_id,
                    st.step_index,
                    st.name,
                    st.tool_name,
                    serde_json::to_string(&st.depends_on).unwrap_or_else(|_| "[]".into()),
                    st.input.to_string(),
                    st.max_retries,
                    st.timeout_sec,
                    if st.requires_approval { 1 } else { 0 }
                ],
            )
            .map_err(|e| e.to_string())?;
        }
    }

    emit_event(events_tx, "TASK_STATE", Some(&task_id), Some("QUEUED"), "Task validated and queued", json!({"steps": steps.len()}));
    let _ = audit::log_audit(db, "RPA_TASK_CREATED", &task_id, Some(&json!({"goal": req.goal, "steps": steps.len()})), "SUCCESS", &settings.autonomy_mode);

    get_task(db, &task_id)?.ok_or_else(|| "Failed retrieving created task".into())
}

pub fn update_task_state(
    db: &Db,
    events_tx: &broadcast::Sender<RpaEvent>,
    task_id: &str,
    state: TaskState,
    err_msg: Option<&str>,
    result_val: Option<&Value>,
) {
    let now = Utc::now().to_rfc3339();
    if let Ok(conn) = db.open() {
        let completed_at = if state.is_terminal() { Some(now.clone()) } else { None };
        let res_s = result_val.map(|v| v.to_string());
        let _ = conn.execute(
            "UPDATE rpa_tasks SET
                state = ?1,
                error_message = COALESCE(?2, error_message),
                result_json = COALESCE(?3, result_json),
                started_at = CASE WHEN ?1 = 'RUNNING' AND started_at IS NULL THEN ?4 ELSE started_at END,
                completed_at = COALESCE(?5, completed_at),
                updated_at = ?4
             WHERE id = ?6;",
            params![state.as_str(), err_msg, res_s, now, completed_at, task_id],
        );
    }
    emit_event(
        events_tx,
        "TASK_STATE",
        Some(task_id),
        Some(state.as_str()),
        err_msg.unwrap_or(state.as_str()),
        result_val.cloned().unwrap_or_else(|| json!({})),
    );
}

pub fn get_task_steps(db: &Db, task_id: &str) -> Vec<RpaExecutionStep> {
    let Ok(conn) = db.open() else { return Vec::new(); };
    let Ok(mut stmt) = conn.prepare(
        "SELECT id, task_id, step_index, name, tool_name, depends_on_json, input_json, output_json,
                state, retry_count, max_retries, timeout_sec, requires_approval, approval_id,
                checkpoint_json, started_at, completed_at, error_message
         FROM rpa_execution_steps WHERE task_id = ?1 ORDER BY step_index ASC;",
    ) else { return Vec::new(); };
    let Ok(rows) = stmt.query_map(params![task_id], |r| {
        let deps_s: String = r.get(5)?;
        let inp_s: String = r.get(6)?;
        let out_s: Option<String> = r.get(7)?;
        let cp_s: Option<String> = r.get(14)?;
        Ok(RpaExecutionStep {
            id: r.get(0)?,
            task_id: r.get(1)?,
            step_index: r.get(2)?,
            name: r.get(3)?,
            tool_name: r.get(4)?,
            depends_on: serde_json::from_str(&deps_s).unwrap_or_default(),
            input: serde_json::from_str(&inp_s).unwrap_or_else(|_| json!({})),
            output: out_s.and_then(|s| serde_json::from_str(&s).ok()),
            state: r.get(8)?,
            retry_count: r.get(9)?,
            max_retries: r.get(10)?,
            timeout_sec: r.get(11)?,
            requires_approval: r.get::<_, i64>(12)? != 0,
            approval_id: r.get(13)?,
            checkpoint: cp_s.and_then(|s| serde_json::from_str(&s).ok()),
            started_at: r.get(15)?,
            completed_at: r.get(16)?,
            error_message: r.get(17)?,
        })
    }) else { return Vec::new(); };
    rows.filter_map(|x| x.ok()).collect()
}

pub fn get_task(db: &Db, task_id: &str) -> Result<Option<RpaTask>, String> {
    let conn = db.open().map_err(|e| e.to_string())?;
    let opt = conn
        .query_row(
            "SELECT id, user_id, goal, state, priority, workflow_id, plan_json, current_step_idx,
                    error_message, result_json, created_at, updated_at, started_at, completed_at
             FROM rpa_tasks WHERE id = ?1;",
            params![task_id],
            |r| {
                let state_s: String = r.get(3)?;
                let plan_s: String = r.get(6)?;
                let res_s: Option<String> = r.get(9)?;
                Ok(RpaTask {
                    id: r.get(0)?,
                    user_id: r.get(1)?,
                    goal: r.get(2)?,
                    state: TaskState::from_str_lossy(&state_s),
                    priority: r.get(4)?,
                    workflow_id: r.get(5)?,
                    plan: serde_json::from_str(&plan_s).unwrap_or_default(),
                    current_step_idx: r.get(7)?,
                    error_message: r.get(8)?,
                    result: res_s.and_then(|s| serde_json::from_str(&s).ok()),
                    created_at: r.get(10)?,
                    updated_at: r.get(11)?,
                    started_at: r.get(12)?,
                    completed_at: r.get(13)?,
                    steps: Vec::new(),
                })
            },
        )
        .optional()
        .map_err(|e| e.to_string())?;

    Ok(opt.map(|mut t| {
        t.steps = get_task_steps(db, &t.id);
        t
    }))
}

pub fn list_tasks(db: &Db, state_filter: Option<&str>, limit: usize) -> Vec<RpaTask> {
    let Ok(conn) = db.open() else { return Vec::new(); };
    let Ok(mut stmt) = conn.prepare(
        "SELECT id, user_id, goal, state, priority, workflow_id, plan_json, current_step_idx,
                error_message, result_json, created_at, updated_at, started_at, completed_at
         FROM rpa_tasks ORDER BY created_at DESC LIMIT ?1;",
    ) else { return Vec::new(); };
    let Ok(rows) = stmt.query_map(params![limit.clamp(1, 200) as i64], |r| {
        let state_s: String = r.get(3)?;
        let plan_s: String = r.get(6)?;
        let res_s: Option<String> = r.get(9)?;
        Ok(RpaTask {
            id: r.get(0)?,
            user_id: r.get(1)?,
            goal: r.get(2)?,
            state: TaskState::from_str_lossy(&state_s),
            priority: r.get(4)?,
            workflow_id: r.get(5)?,
            plan: serde_json::from_str(&plan_s).unwrap_or_default(),
            current_step_idx: r.get(7)?,
            error_message: r.get(8)?,
            result: res_s.and_then(|s| serde_json::from_str(&s).ok()),
            created_at: r.get(10)?,
            updated_at: r.get(11)?,
            started_at: r.get(12)?,
            completed_at: r.get(13)?,
            steps: Vec::new(),
        })
    }) else { return Vec::new(); };

    let sf = state_filter.map(|s| s.trim().to_uppercase());
    rows.filter_map(|x| x.ok())
        .filter(|t| sf.as_ref().map(|f| t.state.as_str() == f).unwrap_or(true))
        .map(|mut t| {
            t.steps = get_task_steps(db, &t.id);
            t
        })
        .collect()
}

pub fn pause_task(db: &Db, events_tx: &broadcast::Sender<RpaEvent>, task_id: &str) -> Result<Option<RpaTask>, String> {
    update_task_state(db, events_tx, task_id, TaskState::Paused, Some("Paused by user"), None);
    get_task(db, task_id)
}

pub fn resume_task(db: &Db, events_tx: &broadcast::Sender<RpaEvent>, task_id: &str) -> Result<Option<RpaTask>, String> {
    update_task_state(db, events_tx, task_id, TaskState::Queued, None, None);
    get_task(db, task_id)
}

pub fn cancel_task(db: &Db, events_tx: &broadcast::Sender<RpaEvent>, task_id: &str) -> Result<Option<RpaTask>, String> {
    update_task_state(db, events_tx, task_id, TaskState::Cancelled, Some("Cancelled by user"), None);
    get_task(db, task_id)
}

pub fn list_workflows(db: &Db) -> Vec<RpaWorkflow> {
    let Ok(conn) = db.open() else { return Vec::new(); };
    let Ok(mut stmt) = conn.prepare(
        "SELECT id, name, description, definition_json, is_template, created_at, updated_at
         FROM rpa_workflows ORDER BY is_template DESC, updated_at DESC;",
    ) else { return Vec::new(); };
    let Ok(rows) = stmt.query_map([], |r| {
        let def_s: String = r.get(3)?;
        Ok(RpaWorkflow {
            id: r.get(0)?,
            name: r.get(1)?,
            description: r.get(2)?,
            steps: serde_json::from_str(&def_s).unwrap_or_default(),
            is_template: r.get::<_, i64>(4)? != 0,
            created_at: r.get(5)?,
            updated_at: r.get(6)?,
        })
    }) else { return Vec::new(); };
    rows.filter_map(|x| x.ok()).collect()
}

pub fn get_workflow(db: &Db, id: &str) -> Result<Option<RpaWorkflow>, String> {
    let conn = db.open().map_err(|e| e.to_string())?;
    conn.query_row(
        "SELECT id, name, description, definition_json, is_template, created_at, updated_at
         FROM rpa_workflows WHERE id = ?1;",
        params![id],
        |r| {
            let def_s: String = r.get(3)?;
            Ok(RpaWorkflow {
                id: r.get(0)?,
                name: r.get(1)?,
                description: r.get(2)?,
                steps: serde_json::from_str(&def_s).unwrap_or_default(),
                is_template: r.get::<_, i64>(4)? != 0,
                created_at: r.get(5)?,
                updated_at: r.get(6)?,
            })
        },
    )
    .optional()
    .map_err(|e| e.to_string())
}

pub fn upsert_workflow(db: &Db, id_opt: Option<&str>, req: &UpsertWorkflowRequest) -> Result<RpaWorkflow, String> {
    let id = id_opt.map(str::to_string).unwrap_or_else(|| Uuid::new_v4().to_string());
    let now = Utc::now().to_rfc3339();
    let def_s = serde_json::to_string(&req.steps).unwrap_or_else(|_| "[]".into());
    let conn = db.open().map_err(|e| e.to_string())?;
    conn.execute(
        "INSERT INTO rpa_workflows (id, name, description, definition_json, is_template, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6)
         ON CONFLICT(id) DO UPDATE SET
            name = excluded.name,
            description = excluded.description,
            definition_json = excluded.definition_json,
            is_template = excluded.is_template,
            updated_at = excluded.updated_at;",
        params![id, req.name, req.description, def_s, if req.is_template { 1 } else { 0 }, now],
    )
    .map_err(|e| e.to_string())?;
    get_workflow(db, &id)?.ok_or_else(|| "Failed retrieving workflow".into())
}

pub fn delete_workflow(db: &Db, id: &str) -> bool {
    let Ok(conn) = db.open() else { return false; };
    conn.execute("DELETE FROM rpa_workflows WHERE id = ?1;", params![id])
        .map(|n| n > 0)
        .unwrap_or(false)
}
