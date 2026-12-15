//! Full Agentic RPA & Control Center REST + WebSocket Routes (`/api/rpa/*`).

use crate::api::AppState;
use crate::mcp::registry;
use crate::models::{
    ApprovalDecision, CreateRpaTaskRequest, CreateScheduleRequest, RpaStepSpec, TaskState,
    UpsertWorkflowRequest,
};
use crate::rpa::{desktop, orchestrator, scheduler};
use crate::services::audit;
use axum::{
    extract::{
        ws::{Message, WebSocket, WebSocketUpgrade},
        Path, Query, State,
    },
    http::StatusCode,
    response::IntoResponse,
    routing::{delete, get, post, put},
    Json, Router,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::Arc;

#[derive(Deserialize)]
pub struct TaskListQuery {
    pub state: Option<String>,
    pub limit: Option<usize>,
}

pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/rpa/health", get(rpa_health))
        .route("/api/rpa/tasks", get(list_tasks).post(create_task))
        .route("/api/rpa/tasks/{task_id}", get(get_task))
        .route("/api/rpa/tasks/{task_id}/execute", post(execute_task))
        .route("/api/rpa/tasks/{task_id}/pause", post(pause_task))
        .route("/api/rpa/tasks/{task_id}/resume", post(resume_task))
        .route("/api/rpa/tasks/{task_id}/cancel", post(cancel_task))
        .route("/api/rpa/tasks/{task_id}/retry", post(retry_task))
        .route("/api/rpa/approvals", get(list_approvals))
        .route("/api/rpa/approvals/{approval_id}/approve", post(approve_action))
        .route("/api/rpa/approvals/{approval_id}/reject", post(reject_action))
        .route("/api/rpa/workflows", get(list_workflows).post(create_workflow))
        .route(
            "/api/rpa/workflows/{workflow_id}",
            put(update_workflow).delete(delete_workflow),
        )
        .route("/api/rpa/schedules", get(list_schedules).post(create_schedule))
        .route("/api/rpa/schedules/{sched_id}/toggle", post(toggle_schedule))
        .route("/api/rpa/schedules/{sched_id}", delete(delete_schedule))
        .route(
            "/api/rpa/browser/sessions",
            get(list_browser_sessions).post(start_browser_session),
        )
        .route("/api/rpa/browser/navigate", post(browser_navigate))
        .route("/api/rpa/browser/inspect", post(browser_inspect))
        .route("/api/rpa/browser/screenshot", post(browser_screenshot))
        .route(
            "/api/rpa/browser/sessions/{session_id}",
            delete(close_browser_session),
        )
        .route("/api/rpa/desktop/status", get(desktop_status))
        .route("/api/rpa/desktop/launch", post(desktop_launch))
        .route("/api/rpa/desktop/type", post(desktop_type))
        .route("/api/rpa/mcp/connections", get(mcp_connections))
        .route("/api/rpa/mcp/tools", get(mcp_tools))
        .route("/api/rpa/mcp/execute", post(mcp_execute))
        .route("/api/rpa/history", get(rpa_history))
        .route("/api/rpa/ws", get(rpa_ws_handler))
}

async fn rpa_health(State(st): State<Arc<AppState>>) -> Json<Value> {
    let tasks = orchestrator::list_tasks(&st.db, None, 200);
    let running = tasks.iter().filter(|t| t.state == TaskState::Running).count();
    let queued = tasks.iter().filter(|t| t.state == TaskState::Queued).count();
    let waiting = tasks
        .iter()
        .filter(|t| t.state == TaskState::WaitingForApproval)
        .count();
    let completed = tasks.iter().filter(|t| t.state == TaskState::Completed).count();
    let failed = tasks.iter().filter(|t| t.state == TaskState::Failed).count();
    let pending_approvals = audit::list_approvals(&st.db, Some("PENDING")).len();
    let schedules = scheduler::list_schedules(&st.db);
    let sessions = crate::rpa::browser::list_sessions(&st.db);
    let cfg = st.settings.read().unwrap().clone();

    Json(json!({
        "status": "HEALTHY",
        "engine": "meiyon-pure-rust-rpa",
        "total_tasks": tasks.len(),
        "running_tasks": running,
        "queued_tasks": queued,
        "waiting_for_approval": waiting,
        "completed_tasks": completed,
        "failed_tasks": failed,
        "pending_approvals": pending_approvals,
        "scheduled_workflows": schedules.len(),
        "active_schedules": schedules.iter().filter(|s| s.enabled).count(),
        "browser_sessions": sessions.len(),
        "autonomy_mode": cfg.autonomy_mode,
    }))
}

async fn create_task(
    State(st): State<Arc<AppState>>,
    Json(req): Json<CreateRpaTaskRequest>,
) -> impl IntoResponse {
    let cfg = st.settings.read().unwrap().clone();
    let auto = req.auto_execute;
    match orchestrator::create_rpa_task(&st.db, &cfg, Some(&st.gateway), &st.rpa.events_tx, req).await
    {
        Ok(task) => {
            if auto {
                st.rpa.dispatch_task(task.id.clone());
            }
            (StatusCode::CREATED, Json(json!(task))).into_response()
        }
        Err(e) => (StatusCode::BAD_REQUEST, Json(json!({"detail": e}))).into_response(),
    }
}

async fn list_tasks(
    State(st): State<Arc<AppState>>,
    Query(q): Query<TaskListQuery>,
) -> Json<Value> {
    let tasks = orchestrator::list_tasks(&st.db, q.state.as_deref(), q.limit.unwrap_or(50));
    Json(json!(tasks))
}

async fn get_task(State(st): State<Arc<AppState>>, Path(task_id): Path<String>) -> impl IntoResponse {
    match orchestrator::get_task(&st.db, &task_id) {
        Ok(Some(t)) => (StatusCode::OK, Json(json!(t))).into_response(),
        Ok(None) => (StatusCode::NOT_FOUND, Json(json!({"detail": "Task not found"}))).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"detail": e}))).into_response(),
    }
}

async fn execute_task(
    State(st): State<Arc<AppState>>,
    Path(task_id): Path<String>,
) -> impl IntoResponse {
    match orchestrator::get_task(&st.db, &task_id) {
        Ok(Some(t)) => {
            if t.state.is_terminal() {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({"detail": format!("Task already in terminal state {:?}", t.state)})),
                )
                    .into_response();
            }
            st.rpa.dispatch_task(t.id.clone());
            (StatusCode::OK, Json(json!({"status": "DISPATCHED", "task_id": t.id}))).into_response()
        }
        Ok(None) => (StatusCode::NOT_FOUND, Json(json!({"detail": "Task not found"}))).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"detail": e}))).into_response(),
    }
}

async fn pause_task(State(st): State<Arc<AppState>>, Path(task_id): Path<String>) -> impl IntoResponse {
    match orchestrator::pause_task(&st.db, &st.rpa.events_tx, &task_id) {
        Ok(Some(t)) => (StatusCode::OK, Json(json!(t))).into_response(),
        Ok(None) => (StatusCode::NOT_FOUND, Json(json!({"detail": "Task not found"}))).into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, Json(json!({"detail": e}))).into_response(),
    }
}

async fn resume_task(
    State(st): State<Arc<AppState>>,
    Path(task_id): Path<String>,
) -> impl IntoResponse {
    match orchestrator::resume_task(&st.db, &st.rpa.events_tx, &task_id) {
        Ok(Some(t)) => {
            st.rpa.dispatch_task(t.id.clone());
            (StatusCode::OK, Json(json!(t))).into_response()
        }
        Ok(None) => (StatusCode::NOT_FOUND, Json(json!({"detail": "Task not found"}))).into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, Json(json!({"detail": e}))).into_response(),
    }
}

async fn cancel_task(
    State(st): State<Arc<AppState>>,
    Path(task_id): Path<String>,
) -> impl IntoResponse {
    match orchestrator::cancel_task(&st.db, &st.rpa.events_tx, &task_id) {
        Ok(Some(t)) => (StatusCode::OK, Json(json!(t))).into_response(),
        Ok(None) => (StatusCode::NOT_FOUND, Json(json!({"detail": "Task not found"}))).into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, Json(json!({"detail": e}))).into_response(),
    }
}

async fn retry_task(State(st): State<Arc<AppState>>, Path(task_id): Path<String>) -> impl IntoResponse {
    if let Ok(conn) = st.db.open() {
        let _ = conn.execute(
            "UPDATE rpa_execution_steps SET state = 'PENDING', error_message = NULL WHERE task_id = ?1 AND state IN ('FAILED', 'REJECTED');",
            rusqlite::params![task_id],
        );
    }
    match orchestrator::resume_task(&st.db, &st.rpa.events_tx, &task_id) {
        Ok(Some(t)) => {
            st.rpa.dispatch_task(t.id.clone());
            (StatusCode::OK, Json(json!(t))).into_response()
        }
        Ok(None) => (StatusCode::NOT_FOUND, Json(json!({"detail": "Task not found"}))).into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, Json(json!({"detail": e}))).into_response(),
    }
}

async fn list_approvals(State(st): State<Arc<AppState>>) -> Json<Value> {
    Json(json!(audit::list_approvals(&st.db, None)))
}

#[derive(Deserialize, Default)]
struct ReasonBody {
    reason: Option<String>,
}

async fn decide_rpa_approval(
    st: &Arc<AppState>,
    approval_id: &str,
    approved: bool,
    reason: Option<String>,
) -> impl IntoResponse {
    let cfg = st.settings.read().unwrap().clone();
    match audit::decide_approval(
        &st.db,
        approval_id,
        &ApprovalDecision {
            decision: if approved { "APPROVED".into() } else { "REJECTED".into() },
            reason,
        },
        &cfg.autonomy_mode,
    ) {
        Ok(Some(app)) => {
            if approved {
                // Trigger background scheduler/dispatcher immediately on linked task
                if let Ok(conn) = st.db.open() {
                    if let Ok(tid) = conn.query_row(
                        "SELECT task_id FROM rpa_execution_steps WHERE approval_id = ?1 LIMIT 1;",
                        rusqlite::params![app.id],
                        |r| r.get::<_, String>(0),
                    ) {
                        st.rpa.dispatch_task(tid);
                    }
                }
            }
            (StatusCode::OK, Json(json!(app))).into_response()
        }
        Ok(None) => (StatusCode::NOT_FOUND, Json(json!({"detail": "Approval not found"}))).into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, Json(json!({"detail": e}))).into_response(),
    }
}

async fn approve_action(
    State(st): State<Arc<AppState>>,
    Path(approval_id): Path<String>,
    body: Option<Json<ReasonBody>>,
) -> impl IntoResponse {
    decide_rpa_approval(&st, &approval_id, true, body.and_then(|b| b.0.reason)).await
}

async fn reject_action(
    State(st): State<Arc<AppState>>,
    Path(approval_id): Path<String>,
    body: Option<Json<ReasonBody>>,
) -> impl IntoResponse {
    decide_rpa_approval(&st, &approval_id, false, body.and_then(|b| b.0.reason)).await
}

async fn list_workflows(State(st): State<Arc<AppState>>) -> Json<Value> {
    Json(json!(orchestrator::list_workflows(&st.db)))
}

async fn create_workflow(
    State(st): State<Arc<AppState>>,
    Json(req): Json<UpsertWorkflowRequest>,
) -> impl IntoResponse {
    match orchestrator::upsert_workflow(&st.db, None, &req) {
        Ok(wf) => (StatusCode::CREATED, Json(json!(wf))).into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, Json(json!({"detail": e}))).into_response(),
    }
}

async fn update_workflow(
    State(st): State<Arc<AppState>>,
    Path(workflow_id): Path<String>,
    Json(req): Json<UpsertWorkflowRequest>,
) -> impl IntoResponse {
    match orchestrator::upsert_workflow(&st.db, Some(&workflow_id), &req) {
        Ok(wf) => (StatusCode::OK, Json(json!(wf))).into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, Json(json!({"detail": e}))).into_response(),
    }
}

async fn delete_workflow(
    State(st): State<Arc<AppState>>,
    Path(workflow_id): Path<String>,
) -> impl IntoResponse {
    if orchestrator::delete_workflow(&st.db, &workflow_id) {
        (StatusCode::OK, Json(json!({"deleted": true}))).into_response()
    } else {
        (StatusCode::NOT_FOUND, Json(json!({"detail": "Workflow not found"}))).into_response()
    }
}

async fn list_schedules(State(st): State<Arc<AppState>>) -> Json<Value> {
    Json(json!(scheduler::list_schedules(&st.db)))
}

async fn create_schedule(
    State(st): State<Arc<AppState>>,
    Json(req): Json<CreateScheduleRequest>,
) -> impl IntoResponse {
    match scheduler::create_schedule(&st.db, &req) {
        Ok(s) => (StatusCode::CREATED, Json(json!(s))).into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, Json(json!({"detail": e}))).into_response(),
    }
}

#[derive(Deserialize)]
struct ToggleReq {
    enabled: bool,
}

async fn toggle_schedule(
    State(st): State<Arc<AppState>>,
    Path(sched_id): Path<String>,
    Json(req): Json<ToggleReq>,
) -> impl IntoResponse {
    if scheduler::toggle_schedule(&st.db, &sched_id, req.enabled) {
        (StatusCode::OK, Json(json!({"id": sched_id, "enabled": req.enabled}))).into_response()
    } else {
        (StatusCode::NOT_FOUND, Json(json!({"detail": "Schedule not found"}))).into_response()
    }
}

async fn delete_schedule(
    State(st): State<Arc<AppState>>,
    Path(sched_id): Path<String>,
) -> impl IntoResponse {
    if scheduler::delete_schedule(&st.db, &sched_id) {
        (StatusCode::OK, Json(json!({"deleted": true}))).into_response()
    } else {
        (StatusCode::NOT_FOUND, Json(json!({"detail": "Schedule not found"}))).into_response()
    }
}

async fn list_browser_sessions(State(st): State<Arc<AppState>>) -> Json<Value> {
    Json(json!(crate::rpa::browser::list_sessions(&st.db)))
}

#[derive(Deserialize, Default)]
struct StartBrowserReq {
    task_id: Option<String>,
}

async fn start_browser_session(
    State(st): State<Arc<AppState>>,
    body: Option<Json<StartBrowserReq>>,
) -> impl IntoResponse {
    let cfg = st.settings.read().unwrap().clone();
    let tid = body.and_then(|b| b.0.task_id);
    match st.rpa.browser.start_session(&st.db, &cfg, tid.as_deref()).await {
        Ok(sess) => (StatusCode::CREATED, Json(json!(sess))).into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, Json(json!({"detail": e}))).into_response(),
    }
}

#[derive(Deserialize)]
struct BrowserNavReq {
    session_id: Option<String>,
    url: String,
}

async fn browser_navigate(
    State(st): State<Arc<AppState>>,
    Json(req): Json<BrowserNavReq>,
) -> impl IntoResponse {
    let cfg = st.settings.read().unwrap().clone();
    match st
        .rpa
        .browser
        .navigate(&st.db, &cfg, req.session_id.as_deref(), &req.url)
        .await
    {
        Ok(v) => (StatusCode::OK, Json(v)).into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, Json(json!({"detail": e}))).into_response(),
    }
}

#[derive(Deserialize)]
struct BrowserInspectReq {
    session_id: String,
    url: Option<String>,
}

async fn browser_inspect(
    State(st): State<Arc<AppState>>,
    Json(req): Json<BrowserInspectReq>,
) -> impl IntoResponse {
    let cfg = st.settings.read().unwrap().clone();
    match st
        .rpa
        .browser
        .inspect_page(&st.db, &cfg, &req.session_id, req.url.as_deref())
        .await
    {
        Ok(v) => (StatusCode::OK, Json(v)).into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, Json(json!({"detail": e}))).into_response(),
    }
}

#[derive(Deserialize)]
struct BrowserShotReq {
    session_id: String,
}

async fn browser_screenshot(
    State(st): State<Arc<AppState>>,
    Json(req): Json<BrowserShotReq>,
) -> impl IntoResponse {
    let cfg = st.settings.read().unwrap().clone();
    match st
        .rpa
        .browser
        .capture_screenshot(&st.db, &cfg, &req.session_id)
        .await
    {
        Ok(v) => (StatusCode::OK, Json(v)).into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, Json(json!({"detail": e}))).into_response(),
    }
}

async fn close_browser_session(
    State(st): State<Arc<AppState>>,
    Path(session_id): Path<String>,
) -> Json<Value> {
    let ok = st.rpa.browser.close_session(&st.db, &session_id).await;
    Json(json!({"closed": ok, "session_id": session_id}))
}

async fn desktop_status(State(st): State<Arc<AppState>>) -> Json<Value> {
    let cfg = st.settings.read().unwrap().clone();
    Json(desktop::get_desktop_status(&cfg))
}

#[derive(Deserialize)]
struct DesktopLaunchReq {
    app: String,
    #[serde(default)]
    approval_id: Option<String>,
}

async fn desktop_launch(
    State(st): State<Arc<AppState>>,
    Json(req): Json<DesktopLaunchReq>,
) -> impl IntoResponse {
    let cfg = st.settings.read().unwrap().clone();
    let is_approved = match req
        .approval_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(aid) => match audit::consume_approved_action_checked(
            &st.db,
            aid,
            &["desktop_launch_app"],
            |payload| {
                let exp_app = payload.get("app").and_then(|v| v.as_str()).unwrap_or("");
                if !exp_app.is_empty() && !exp_app.eq_ignore_ascii_case(req.app.trim()) {
                    return Err("Approval payload app mismatch.".into());
                }
                Ok(())
            },
        ) {
            Ok(_) => true,
            Err(e) => return (StatusCode::FORBIDDEN, Json(json!({"detail": e}))).into_response(),
        },
        None => false,
    };
    match desktop::launch_allowlisted_app(&st.db, &cfg, &req.app, is_approved).await {
        Ok(v) => (StatusCode::OK, Json(v)).into_response(),
        Err(e) => (StatusCode::FORBIDDEN, Json(json!({"detail": e}))).into_response(),
    }
}

#[derive(Deserialize)]
struct DesktopTypeReq {
    text: String,
    #[serde(default)]
    press_enter: bool,
    #[serde(default)]
    approval_id: Option<String>,
}

async fn desktop_type(
    State(st): State<Arc<AppState>>,
    Json(req): Json<DesktopTypeReq>,
) -> impl IntoResponse {
    let cfg = st.settings.read().unwrap().clone();
    let is_approved = match req
        .approval_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(aid) => match audit::consume_approved_action_checked(
            &st.db,
            aid,
            &["desktop_type"],
            |payload| {
                if let Some(exp_chars) = payload.get("chars").and_then(|v| v.as_u64()) {
                    if exp_chars != req.text.len() as u64 {
                        return Err("Approval payload text length mismatch.".into());
                    }
                }
                Ok(())
            },
        ) {
            Ok(_) => true,
            Err(e) => return (StatusCode::FORBIDDEN, Json(json!({"detail": e}))).into_response(),
        },
        None => false,
    };
    match desktop::desktop_type_text(&st.db, &cfg, &req.text, req.press_enter, is_approved).await {
        Ok(v) => (StatusCode::OK, Json(v)).into_response(),
        Err(e) => (StatusCode::FORBIDDEN, Json(json!({"detail": e}))).into_response(),
    }
}

async fn mcp_connections(State(st): State<Arc<AppState>>) -> Json<Value> {
    let cfg = st.settings.read().unwrap().clone();
    Json(json!(registry::sync_mcp_connections_status(&st.db, &cfg).await))
}

async fn mcp_tools() -> Json<Value> {
    Json(json!(registry::list_mcp_tools()))
}

#[derive(Deserialize)]
struct McpExecReq {
    tool_name: String,
    #[serde(default)]
    arguments: Value,
    #[serde(default)]
    approval_id: Option<String>,
}

async fn mcp_execute(
    State(st): State<Arc<AppState>>,
    Json(req): Json<McpExecReq>,
) -> impl IntoResponse {
    let cfg = st.settings.read().unwrap().clone();
    let expected_tools: Vec<&str> = match req.tool_name.as_str() {
        "send_email" | "gmail_send" => vec!["gmail_send", "send_email"],
        "publish_post" | "linkedin_publish" => vec!["linkedin_publish", "publish_post"],
        "send_connection_invite" | "linkedin_connect" => {
            vec!["linkedin_connect", "send_connection_invite"]
        }
        other => vec![other],
    };
    let is_approved = match req
        .approval_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(aid) => match audit::consume_approved_action(&st.db, aid, &expected_tools) {
            Ok(_) => true,
            Err(e) => return (StatusCode::FORBIDDEN, Json(json!({"detail": e}))).into_response(),
        },
        None => false,
    };
    let res =
        registry::execute_mcp_tool(&st.db, &cfg, &req.tool_name, &req.arguments, is_approved)
            .await;
    (StatusCode::OK, Json(res)).into_response()
}

async fn rpa_history(State(st): State<Arc<AppState>>) -> Json<Value> {
    let tasks = orchestrator::list_tasks(&st.db, None, 100);
    let hist: Vec<_> = tasks
        .into_iter()
        .filter(|t| t.state.is_terminal())
        .collect();
    Json(json!(hist))
}

async fn rpa_ws_handler(
    ws: WebSocketUpgrade,
    State(st): State<Arc<AppState>>,
) -> impl IntoResponse {
    ws.on_upgrade(move |socket| handle_ws_stream(socket, st))
}

async fn handle_ws_stream(mut socket: WebSocket, st: Arc<AppState>) {
    let mut rx = st.rpa.events_tx.subscribe();
    let hello = json!({
        "event_type": "CONNECTED",
        "message": "Subscribed to Meiyon Pure-Rust RPA live stream"
    });
    let _ = socket.send(Message::Text(hello.to_string().into())).await;

    while let Ok(evt) = rx.recv().await {
        if let Ok(txt) = serde_json::to_string(&evt) {
            if socket.send(Message::Text(txt.into())).await.is_err() {
                break;
            }
        }
    }
}

// Keep RpaStepSpec referenced in imports
#[allow(dead_code)]
fn _keep_step_type(_s: RpaStepSpec) {}
