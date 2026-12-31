//! Complete 1:1 Legacy REST API Routes (`/api/profile`, `/api/tasks`, `/api/reminders`,
//! `/api/approvals`, `/api/briefing`, `/api/system`, `/api/career`, `/api/communication`,
//! `/api/webhooks`, `/api/academic`, `/api/learning`, `/api/supabase`, `/api/search`,
//! `/api/verification`, `/api/training`, `/api/autofill`, `/api/memory`).

use crate::api::AppState;
use crate::config::persist_env_vars;
use crate::mcp::{gmail, linkedin, registry};
use crate::memory::MemoryManager;
use crate::models::{
    ApprovalDecision, AssignmentCreate, AssignmentUpdate, AttendanceRecordCreate,
    EmailMessageCreate, JobApplicationCreate, JobApplicationUpdate, JobListingCreate,
    LearnedMemoryCreate, MasterResumeUpdate, ReminderCreate, ReminderSnooze, TaskCreate,
    TaskUpdate, UserProfileUpdate,
};
use crate::security::{check_sync_secret, constant_time_secret_matches, isolate_untrusted_content};
use crate::services::{
    academic, agents, audit, autofill, bots, briefing, career, communication, datasets,
    language, learning, multimodal, okf, profile, rag_jev, reminders, rl, search, supabase,
    tasks, verification_rag,
};
use axum::{
    extract::{FromRequest, Multipart, Path, Query, Request, State},
    http::{header, HeaderMap, StatusCode},
    response::IntoResponse,
    routing::{delete, get, patch, post, put},
    Json, Router,
};
use base64::Engine as _;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Arc;

#[derive(Deserialize, Default)]
struct CommonQuery {
    status: Option<String>,
    category: Option<String>,
    limit: Option<usize>,
    before_id: Option<i64>,
    q: Option<String>,
    query: Option<String>,
    user_id: Option<String>,
    session_id: Option<String>,
    folder: Option<String>,
    num: Option<usize>,
    format: Option<String>,
    refresh: Option<bool>,
    live_fetch: Option<bool>,
    include_archived: Option<bool>,
}

pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        // Profile
        .route("/api/profile", get(get_profile).put(update_profile))
        // Tasks
        .route("/api/tasks", get(list_tasks).post(create_task))
        .route("/api/tasks/{task_id}", get(get_task).put(update_task).delete(delete_task))
        .route("/api/tasks/{task_id}/complete", post(complete_task))
        // Reminders
        .route("/api/reminders", get(list_reminders).post(create_reminder))
        .route("/api/reminders/process-due", post(process_due_reminders))
        .route("/api/reminders/{remind_id}/snooze", post(snooze_reminder))
        .route("/api/reminders/{remind_id}/dismiss", post(dismiss_reminder))
        // Approvals & Audit
        .route("/api/approvals", get(list_approvals))
        .route("/api/approvals/{approval_id}/decide", post(decide_approval))
        .route("/api/approvals/audit/logs", get(list_audit_logs))
        // Briefing
        .route("/api/briefing", get(get_briefing))
        // System
        .route("/api/system/health", get(system_health))
        .route("/api/system/gateway", get(system_gateway))
        .route("/api/system/mode", post(set_system_mode))
        .route("/api/system/backup", post(system_backup))
        .route("/api/system/backups", get(system_backups))
        .route("/api/system/restore", post(system_restore))
        // Career & Resume
        .route("/api/career/jobs", get(list_jobs).post(create_job))
        .route("/api/career/jobs/discover", post(discover_jobs))
        .route("/api/career/jobs/{job_id}", get(get_job))
        .route("/api/career/resume", get(get_resume).put(update_resume))
        .route("/api/career/jobs/{job_id}/tailor", post(tailor_resume))
        .route("/api/career/applications", get(list_apps).post(create_app))
        .route("/api/career/applications/{app_id}", put(update_app))
        // Communication, MCP, Multimodal & Multi-Agent
        .route("/api/communication/emails", get(list_emails))
        .route("/api/communication/emails/triage", post(triage_email))
        .route("/api/communication/emails/{email_id}/reply", post(reply_email))
        .route("/api/communication/emails/send", post(send_email))
        .route("/api/communication/linkedin/guidance", get(linkedin_guidance))
        .route("/api/communication/linkedin/post-draft", post(linkedin_post_draft))
        .route("/api/communication/linkedin/connection-note", post(linkedin_conn_note))
        .route("/api/communication/linkedin/interactions", get(linkedin_interactions))
        .route("/api/communication/linkedin/publish", post(linkedin_publish))
        .route("/api/communication/linkedin/refresh-session", post(linkedin_refresh))
        .route("/api/communication/reports/weekly", get(weekly_report))
        .route("/api/communication/mcp/status", get(mcp_status))
        .route("/api/communication/mcp/sync-emails", post(mcp_sync_emails))
        .route("/api/communication/mcp/sync-linkedin", post(mcp_sync_linkedin))
        .route("/api/communication/mcp/config", post(mcp_config))
        .route("/api/communication/mcp/execute-approved/{approval_id}", post(mcp_exec_approved))
        .route("/api/communication/ocr/extract", post(vision_or_ocr))
        .route("/api/communication/ocr/analyze", post(vision_or_ocr))
        .route("/api/communication/vision/recognize", post(vision_or_ocr))
        .route("/api/communication/voice/recognize", post(voice_recognize))
        .route("/api/communication/voice/chat", post(voice_chat))
        .route("/api/communication/language/detect", post(language_detect))
        .route("/api/communication/agent/chat/multimodal", post(multimodal_agent_chat))
        .route("/api/communication/agents", get(list_agents))
        .route("/api/communication/agent/workflow", post(agent_workflow))
        .route("/api/communication/agent/chat", post(agent_chat))
        // Webhook (Telegram)
        .route("/api/webhooks/status", get(webhooks_status))
        .route("/api/webhooks/telegram", post(telegram_webhook))
        // Academic
        .route("/api/academic/attendance", post(mark_attendance))
        .route("/api/academic/attendance/summary", get(attendance_summary))
        .route("/api/academic/attendance/absent-history", get(absent_history))
        .route("/api/academic/assignments", get(list_assignments).post(create_assignment))
        .route("/api/academic/assignments/{assignment_id}", patch(update_assignment))
        .route("/api/academic/report/pdf", get(academic_pdf_report))
        // Learning & RL
        .route("/api/learning/memories", get(list_learned).post(add_learned))
        .route("/api/learning/memories/{memory_id}", delete(delete_learned))
        .route("/api/learning/feedback", post(learning_feedback))
        .route("/api/learning/prompt-context", get(prompt_context))
        .route("/api/learning/combined-list", get(combined_list))
        .route("/api/learning/reflect", post(run_reflection))
        .route("/api/learning/rl/status", get(rl_status))
        .route("/api/learning/rl/reward", post(rl_reward))
        .route("/api/learning/rl/turn-feedback", post(rl_turn_feedback))
        .route("/api/learning/rl/episodes", get(rl_episodes))
        .route("/api/system/skills", get(system_skills_catalog))
        .route("/api/system/capabilities", get(system_capabilities))
        // Persistent Conversations (CRUD, FTS5 Search, Restore, Idempotent & SSE Streaming Messaging)
        .route("/api/conversations", get(list_conversations).post(create_conversation))
        .route("/api/conversations/search", get(search_conversations_fts))
        .route("/api/conversations/{conversation_id}", get(get_conversation).patch(update_conversation).delete(delete_conversation))
        .route("/api/conversations/{conversation_id}/messages", get(list_conversation_messages).post(send_conversation_message))
        .route("/api/conversations/{conversation_id}/messages/stream", post(stream_conversation_message))
        // 3-Tier Hybrid Memory (SQLite WAL + FTS5 + Encrypted Supabase + Google Drive)
        .route("/api/memory", get(list_3tier_memories).post(save_3tier_memory).delete(clear_3tier_memories))
        .route("/api/memory/extract", post(extract_3tier_memory))
        .route("/api/memory/export", get(export_3tier_memories))
        .route("/api/memory/jobs", get(list_3tier_memory_jobs))
        .route("/api/memory/hybrid/status", get(memory_hybrid_status))
        .route("/api/memory/hybrid/sync", post(memory_hybrid_sync))
        .route("/api/memory/{memory_id}", axum::routing::patch(update_3tier_memory).delete(delete_3tier_memory))
        // Supabase
        .route("/api/supabase/status", get(supabase_status))
        .route("/api/supabase/backup", post(supabase_backup))
        .route("/api/supabase/restore", post(supabase_restore))
        .route("/api/supabase/files", get(supabase_files))
        .route("/api/supabase/upload", post(supabase_upload))
        // Search
        .route("/api/search/status", get(search_status))
        .route("/api/search", get(search_query))
        .route("/api/search/learn", post(search_learn))
        // Verification RAG & OKF
        .route("/api/verification/sync-drive", post(verif_sync_drive))
        .route("/api/verification/verify", post(verif_verify))
        .route("/api/verification/status", get(verif_status))
        .route("/api/verification/rag-jev", post(verif_rag_jev))
        .route("/api/verification/rag-jev/stats", get(verif_rag_jev_stats))
        .route("/api/verification/okf", get(okf_summary))
        .route("/api/verification/okf/query", post(okf_query))
        .route("/api/verification/okf/promote", post(okf_promote))
        // Training (RL/SFT + awesome-public-datasets Export)
        .route("/api/training/status", get(training_status))
        .route("/api/training/export", post(training_export))
        .route("/api/training/dataset", get(training_dataset))
        .route("/api/training/export-rl", post(training_export_rl))
        .route("/api/training/rl-dataset", get(training_dataset))
        .route("/api/training/awesome-datasets", get(training_awesome_datasets))
        .route("/api/training/ingest-awesome", post(training_ingest_awesome))
        // Autofill
        .route("/api/autofill/supported-platforms", get(autofill_platforms))
        .route("/api/autofill/history", get(autofill_history))
        .route("/api/autofill/parse", post(autofill_parse))
        .route("/api/autofill/fill", post(autofill_fill))
        .route("/api/autofill/execute", post(autofill_fill))
}

fn err_resp(code: StatusCode, msg: String) -> axum::response::Response {
    (code, Json(json!({"detail": msg}))).into_response()
}

/// Resolves the authorized `user_id` for conversation & memory routes.
/// When authentication is enabled (`MEIYON_API_TOKEN` or `MEIYON_USER_TOKENS`),
/// client-supplied `user_id` is ALWAYS ignored in favor of the server-verified identity.
fn resolve_api_user(
    headers: &HeaderMap,
    cfg: &crate::config::AppSettings,
    client_supplied: Option<&str>,
) -> Result<String, axum::response::Response> {
    let (auth_enforced, resolved) = crate::api::resolve_request_user(headers, &cfg.api_token, &cfg.user_tokens);
    if auth_enforced {
        resolved.ok_or_else(|| {
            err_resp(
                StatusCode::UNAUTHORIZED,
                "Unauthorized: valid API token required.".into(),
            )
        })
    } else {
        Ok(client_supplied
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("default")
            .to_string())
    }
}

// ── Profile ──────────────────────────────────────────────────────────────────
async fn get_profile(State(st): State<Arc<AppState>>) -> impl IntoResponse {
    match profile::get_profile(&st.db) {
        Ok(p) => (StatusCode::OK, Json(json!(p))).into_response(),
        Err(e) => err_resp(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}
async fn update_profile(State(st): State<Arc<AppState>>, Json(req): Json<UserProfileUpdate>) -> impl IntoResponse {
    match profile::update_profile(&st.db, &req) {
        Ok(p) => (StatusCode::OK, Json(json!(p))).into_response(),
        Err(e) => err_resp(StatusCode::BAD_REQUEST, e),
    }
}

// ── Tasks ────────────────────────────────────────────────────────────────────
async fn list_tasks(State(st): State<Arc<AppState>>, Query(q): Query<CommonQuery>) -> Json<Value> {
    Json(json!(tasks::list_tasks(&st.db, q.status.as_deref(), q.limit.unwrap_or(50) as i64)))
}
async fn create_task(State(st): State<Arc<AppState>>, Json(req): Json<TaskCreate>) -> impl IntoResponse {
    match tasks::create_task(&st.db, &req) {
        Ok(t) => (StatusCode::CREATED, Json(json!(t))).into_response(),
        Err(e) => err_resp(StatusCode::BAD_REQUEST, e),
    }
}
async fn get_task(State(st): State<Arc<AppState>>, Path(task_id): Path<String>) -> impl IntoResponse {
    match tasks::get_task(&st.db, &task_id) {
        Ok(Some(t)) => (StatusCode::OK, Json(json!(t))).into_response(),
        Ok(None) => err_resp(StatusCode::NOT_FOUND, "Task not found".into()),
        Err(e) => err_resp(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}
async fn update_task(State(st): State<Arc<AppState>>, Path(task_id): Path<String>, Json(req): Json<TaskUpdate>) -> impl IntoResponse {
    match tasks::update_task(&st.db, &task_id, &req) {
        Ok(Some(t)) => (StatusCode::OK, Json(json!(t))).into_response(),
        Ok(None) => err_resp(StatusCode::NOT_FOUND, "Task not found".into()),
        Err(e) => err_resp(StatusCode::BAD_REQUEST, e),
    }
}
async fn complete_task(State(st): State<Arc<AppState>>, Path(task_id): Path<String>) -> impl IntoResponse {
    match tasks::complete_task(&st.db, &task_id) {
        Ok(Some(t)) => (StatusCode::OK, Json(json!(t))).into_response(),
        Ok(None) => err_resp(StatusCode::NOT_FOUND, "Task not found".into()),
        Err(e) => err_resp(StatusCode::BAD_REQUEST, e),
    }
}
async fn delete_task(State(st): State<Arc<AppState>>, Path(task_id): Path<String>) -> StatusCode {
    if tasks::delete_task(&st.db, &task_id) { StatusCode::NO_CONTENT } else { StatusCode::NOT_FOUND }
}

// ── Reminders ────────────────────────────────────────────────────────────────
async fn list_reminders(State(st): State<Arc<AppState>>, Query(q): Query<CommonQuery>) -> Json<Value> {
    Json(json!(reminders::list_reminders(&st.db, q.status.as_deref())))
}
async fn create_reminder(State(st): State<Arc<AppState>>, Json(req): Json<ReminderCreate>) -> impl IntoResponse {
    match reminders::create_reminder(&st.db, &req) {
        Ok(r) => (StatusCode::CREATED, Json(json!(r))).into_response(),
        Err(e) => err_resp(StatusCode::BAD_REQUEST, e),
    }
}
async fn process_due_reminders(State(st): State<Arc<AppState>>) -> Json<Value> {
    Json(json!(reminders::process_due_reminders(&st.db)))
}
async fn snooze_reminder(State(st): State<Arc<AppState>>, Path(remind_id): Path<String>, body: Option<Json<ReminderSnooze>>) -> impl IntoResponse {
    let mins = body.map(|b| b.0.snooze_minutes).unwrap_or(15);
    match reminders::snooze_reminder(&st.db, &remind_id, mins) {
        Ok(Some(r)) => (StatusCode::OK, Json(json!(r))).into_response(),
        Ok(None) => err_resp(StatusCode::NOT_FOUND, "Reminder not found".into()),
        Err(e) => err_resp(StatusCode::BAD_REQUEST, e),
    }
}
async fn dismiss_reminder(State(st): State<Arc<AppState>>, Path(remind_id): Path<String>) -> impl IntoResponse {
    match reminders::dismiss_reminder(&st.db, &remind_id) {
        Ok(Some(r)) => (StatusCode::OK, Json(json!(r))).into_response(),
        Ok(None) => err_resp(StatusCode::NOT_FOUND, "Reminder not found".into()),
        Err(e) => err_resp(StatusCode::BAD_REQUEST, e),
    }
}

// ── Approvals & Briefing & System ────────────────────────────────────────────
async fn list_approvals(State(st): State<Arc<AppState>>, Query(q): Query<CommonQuery>) -> Json<Value> {
    Json(json!(audit::list_approvals(&st.db, q.status.as_deref())))
}
async fn decide_approval(State(st): State<Arc<AppState>>, Path(approval_id): Path<String>, Json(req): Json<ApprovalDecision>) -> impl IntoResponse {
    let mode = st.settings.read().unwrap().autonomy_mode.clone();
    match audit::decide_approval(&st.db, &approval_id, &req, &mode) {
        Ok(Some(app)) => (StatusCode::OK, Json(json!(app))).into_response(),
        Ok(None) => err_resp(StatusCode::NOT_FOUND, "Approval not found".into()),
        Err(e) => err_resp(StatusCode::BAD_REQUEST, e),
    }
}
async fn list_audit_logs(State(st): State<Arc<AppState>>, Query(q): Query<CommonQuery>) -> Json<Value> {
    Json(json!(audit::list_audit_logs(&st.db, q.limit.unwrap_or(100) as i64)))
}
async fn get_briefing(State(st): State<Arc<AppState>>) -> Json<Value> {
    Json(json!(briefing::generate_daily_briefing(&st.db)))
}
async fn system_health(State(st): State<Arc<AppState>>) -> Json<Value> {
    let cfg = st.settings.read().unwrap().clone();
    Json(json!({
        "status": "OK",
        "runtime": "pure-rust",
        "app": cfg.app_name,
        "version": cfg.app_version,
        "autonomy_mode": cfg.autonomy_mode,
        "meiyongate": "IN_PROCESS",
        "telegram_enabled": cfg.telegram_enabled,
    }))
}
async fn system_gateway(State(st): State<Arc<AppState>>) -> Json<Value> {
    let metrics_text = st.gateway.metrics.render_prometheus();
    Json(json!({"status": "IN_PROCESS_RUST", "uptime_seconds": st.gateway.started_at.elapsed().as_secs(), "prometheus_metrics": metrics_text}))
}
#[derive(Deserialize)]
struct ModeReq { mode: String }
async fn set_system_mode(State(st): State<Arc<AppState>>, Json(req): Json<ModeReq>) -> Json<Value> {
    {
        let mut s = st.settings.write().unwrap();
        s.autonomy_mode = req.mode.clone();
    }
    let _ = audit::log_audit(&st.db, "AUTONOMY_MODE_CHANGED", "system", Some(&json!({"mode": req.mode})), "SUCCESS", &req.mode);
    Json(json!({"autonomy_mode": req.mode, "status": "UPDATED"}))
}
async fn system_backup(State(st): State<Arc<AppState>>) -> impl IntoResponse {
    let bdir = st.settings.read().unwrap().backup_dir.clone();
    match st.db.backup_to(&bdir) {
        Ok(p) => (StatusCode::OK, Json(json!({"status": "SUCCESS", "backup_file": p.display().to_string()}))).into_response(),
        Err(e) => err_resp(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}
async fn system_backups(State(st): State<Arc<AppState>>) -> Json<Value> {
    let bdir = st.settings.read().unwrap().backup_dir.clone();
    let files: Vec<String> = std::fs::read_dir(&bdir)
        .ok()
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    Json(json!({"backup_dir": bdir.display().to_string(), "backups": files}))
}
#[derive(Deserialize)]
struct RestoreReq { backup_file: String }
async fn system_restore(State(st): State<Arc<AppState>>, Json(req): Json<RestoreReq>) -> impl IntoResponse {
    let bdir = st.settings.read().unwrap().backup_dir.clone();
    let raw = req.backup_file.trim();
    if raw.is_empty()
        || raw.contains("..")
        || raw.contains('/')
        || raw.contains('\\')
        || !raw.ends_with(".db")
    {
        return err_resp(
            StatusCode::FORBIDDEN,
            "Invalid backup filename: must be a plain .db file inside backups directory.".into(),
        );
    }
    let Ok(canon_bdir) = std::fs::canonicalize(&bdir) else {
        return err_resp(StatusCode::BAD_REQUEST, "Backup directory does not exist.".into());
    };
    let candidate = canon_bdir.join(raw);
    let Ok(canon_cand) = std::fs::canonicalize(&candidate) else {
        return err_resp(StatusCode::NOT_FOUND, "Backup file not found.".into());
    };
    if !canon_cand.starts_with(&canon_bdir) || !canon_cand.is_file() {
        return err_resp(
            StatusCode::FORBIDDEN,
            "Path traversal outside backup directory blocked.".into(),
        );
    }
    match st.db.restore_from(&canon_cand) {
        Ok(()) => (StatusCode::OK, Json(json!({"status": "RESTORED"}))).into_response(),
        Err(e) => err_resp(StatusCode::BAD_REQUEST, e),
    }
}

// ── Career ───────────────────────────────────────────────────────────────────
async fn list_jobs(State(st): State<Arc<AppState>>, Query(q): Query<CommonQuery>) -> Json<Value> {
    Json(json!(career::list_jobs(&st.db, q.status.as_deref())))
}
async fn create_job(State(st): State<Arc<AppState>>, Json(req): Json<JobListingCreate>) -> impl IntoResponse {
    match career::create_or_update_job(&st.db, &req) {
        Ok(j) => (StatusCode::CREATED, Json(json!(j))).into_response(),
        Err(e) => err_resp(StatusCode::BAD_REQUEST, e),
    }
}
#[derive(Deserialize, Default)]
struct DiscoverReq { query: Option<String> }
async fn discover_jobs(State(st): State<Arc<AppState>>, body: Option<Json<DiscoverReq>>) -> Json<Value> {
    let cfg = st.settings.read().unwrap().clone();
    let q = body.and_then(|b| b.0.query).unwrap_or_else(|| "AI ML Intern fresher India".into());
    Json(json!(career::discover_jobs(&st.db, &cfg, &q).await))
}
async fn get_job(State(st): State<Arc<AppState>>, Path(job_id): Path<String>) -> impl IntoResponse {
    match career::get_job(&st.db, &job_id) {
        Ok(Some(j)) => (StatusCode::OK, Json(json!(j))).into_response(),
        Ok(None) => err_resp(StatusCode::NOT_FOUND, "Job not found".into()),
        Err(e) => err_resp(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}
async fn get_resume(State(st): State<Arc<AppState>>) -> impl IntoResponse {
    match career::get_active_master_resume(&st.db) {
        Ok(r) => (StatusCode::OK, Json(json!(r))).into_response(),
        Err(e) => err_resp(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}
async fn update_resume(State(st): State<Arc<AppState>>, Json(req): Json<MasterResumeUpdate>) -> impl IntoResponse {
    match career::update_master_resume(&st.db, &req) {
        Ok(r) => (StatusCode::OK, Json(json!(r))).into_response(),
        Err(e) => err_resp(StatusCode::BAD_REQUEST, e),
    }
}
async fn tailor_resume(State(st): State<Arc<AppState>>, Path(job_id): Path<String>) -> impl IntoResponse {
    match career::tailor_resume_for_job(&st.db, &job_id) {
        Ok(t) => (StatusCode::OK, Json(json!(t))).into_response(),
        Err(e) => err_resp(StatusCode::NOT_FOUND, e),
    }
}
async fn list_apps(State(st): State<Arc<AppState>>) -> Json<Value> {
    Json(json!(career::list_applications(&st.db)))
}
async fn create_app(State(st): State<Arc<AppState>>, Json(req): Json<JobApplicationCreate>) -> impl IntoResponse {
    let mode = st.settings.read().unwrap().autonomy_mode.clone();
    match career::create_application(&st.db, &req, &mode) {
        Ok(a) => (StatusCode::CREATED, Json(json!(a))).into_response(),
        Err(e) => err_resp(StatusCode::BAD_REQUEST, e),
    }
}
async fn update_app(State(st): State<Arc<AppState>>, Path(app_id): Path<String>, Json(req): Json<JobApplicationUpdate>) -> impl IntoResponse {
    match career::update_application(&st.db, &app_id, &req) {
        Ok(Some(a)) => (StatusCode::OK, Json(json!(a))).into_response(),
        Ok(None) => err_resp(StatusCode::NOT_FOUND, "Application not found".into()),
        Err(e) => err_resp(StatusCode::BAD_REQUEST, e),
    }
}

// ── Communication & Agents ───────────────────────────────────────────────────
async fn list_emails(State(st): State<Arc<AppState>>, Query(q): Query<CommonQuery>) -> Json<Value> {
    Json(json!(communication::list_email_messages(&st.db, q.limit.unwrap_or(50), q.query.as_deref().unwrap_or(""))))
}
async fn triage_email(State(st): State<Arc<AppState>>, Json(req): Json<EmailMessageCreate>) -> impl IntoResponse {
    let cfg = st.settings.read().unwrap().clone();
    match communication::triage_incoming_email(&st.db, Some(&cfg), Some(&st.gateway), &req).await {
        Ok(em) => (StatusCode::CREATED, Json(json!(em))).into_response(),
        Err(e) => err_resp(StatusCode::BAD_REQUEST, e),
    }
}
#[derive(Deserialize, Default)]
struct ReplyReq { custom_reply: Option<String> }
async fn reply_email(State(st): State<Arc<AppState>>, Path(email_id): Path<String>, body: Option<Json<ReplyReq>>) -> impl IntoResponse {
    let mode = st.settings.read().unwrap().autonomy_mode.clone();
    match communication::request_email_reply_approval(&st.db, &email_id, body.and_then(|b| b.0.custom_reply).as_deref(), &mode) {
        Ok(v) => (StatusCode::OK, Json(v)).into_response(),
        Err(e) => err_resp(StatusCode::NOT_FOUND, e),
    }
}
#[derive(Deserialize)]
struct SendMailReq {
    recipient: String,
    subject: String,
    body: String,
    #[serde(default)]
    approval_id: Option<String>,
}
async fn send_email(State(st): State<Arc<AppState>>, Json(req): Json<SendMailReq>) -> impl IntoResponse {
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
            &["gmail_send", "send_email"],
            |payload| {
                let exp_recip = payload.get("recipient").and_then(|v| v.as_str()).unwrap_or("");
                if !exp_recip.is_empty() && !exp_recip.eq_ignore_ascii_case(req.recipient.trim()) {
                    return Err("Approval recipient mismatch.".into());
                }
                Ok(())
            },
        ) {
            Ok(_) => true,
            Err(e) => return err_resp(StatusCode::FORBIDDEN, e),
        },
        None => false,
    };
    (
        StatusCode::OK,
        Json(gmail::send_email(&st.db, &cfg, &req.recipient, &req.subject, &req.body, is_approved).await),
    )
        .into_response()
}
async fn linkedin_guidance(State(st): State<Arc<AppState>>) -> Json<Value> {
    Json(json!(communication::generate_linkedin_guidance(&st.db)))
}
#[derive(Deserialize)]
struct PostDraftReq { topic: String }
async fn linkedin_post_draft(Json(req): Json<PostDraftReq>) -> Json<Value> {
    Json(json!(communication::generate_linkedin_post_draft(&req.topic)))
}
#[derive(Deserialize)]
struct ConnNoteReq { recipient_name: String, recipient_role: String, company: String }
async fn linkedin_conn_note(State(st): State<Arc<AppState>>, Json(req): Json<ConnNoteReq>) -> Json<Value> {
    Json(json!(communication::generate_linkedin_connection_note(&st.db, &req.recipient_name, &req.recipient_role, &req.company)))
}
async fn linkedin_interactions(State(st): State<Arc<AppState>>, Query(q): Query<CommonQuery>) -> Json<Value> {
    let cfg = st.settings.read().unwrap().clone();
    let v = linkedin::list_recent_messages(&st.db, &cfg, q.limit.unwrap_or(10)).await;
    Json(v.get("interactions").cloned().unwrap_or_else(|| json!([])))
}
#[derive(Deserialize)]
struct PublishLiReq {
    content: String,
    #[serde(default)]
    approval_id: Option<String>,
}
async fn linkedin_publish(State(st): State<Arc<AppState>>, Json(req): Json<PublishLiReq>) -> impl IntoResponse {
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
            &["linkedin_publish", "publish_post"],
            |payload| {
                let exp_content = payload.get("post_content").and_then(|v| v.as_str()).unwrap_or("");
                if !exp_content.is_empty() && exp_content.trim() != req.content.trim() {
                    return Err("Approval post content mismatch.".into());
                }
                Ok(())
            },
        ) {
            Ok(_) => true,
            Err(e) => return err_resp(StatusCode::FORBIDDEN, e),
        },
        None => false,
    };
    (
        StatusCode::OK,
        Json(linkedin::publish_post(&st.db, &cfg, &req.content, is_approved).await),
    )
        .into_response()
}
async fn linkedin_refresh(State(st): State<Arc<AppState>>) -> Json<Value> {
    linkedin::reset_zapier_cooldown();
    gmail::reset_zapier_cooldown();
    let cfg = st.settings.read().unwrap().clone();
    Json(linkedin::get_linkedin_profile(&st.db, &cfg).await)
}
async fn weekly_report(State(st): State<Arc<AppState>>) -> Json<Value> {
    Json(json!(communication::generate_weekly_report(&st.db)))
}
async fn mcp_status(State(st): State<Arc<AppState>>) -> Json<Value> {
    let cfg = st.settings.read().unwrap().clone();
    Json(json!({
        "gmail": gmail::get_mailbox_status(&st.db, &cfg).await,
        "linkedin": linkedin::get_linkedin_status(&cfg),
        "tools": registry::list_mcp_tools(),
    }))
}
async fn mcp_sync_emails(State(st): State<Arc<AppState>>) -> Json<Value> {
    let cfg = st.settings.read().unwrap().clone();
    Json(gmail::list_unread_emails(&st.db, &cfg, "", 10, true).await)
}
async fn mcp_sync_linkedin(State(st): State<Arc<AppState>>) -> Json<Value> {
    let cfg = st.settings.read().unwrap().clone();
    Json(linkedin::list_recent_messages(&st.db, &cfg, 10).await)
}
async fn mcp_config(State(st): State<Arc<AppState>>, Json(updates): Json<HashMap<String, String>>) -> impl IntoResponse {
    let env_p = st.settings.read().unwrap().base_dir.join(".env");
    let keys = persist_env_vars(&st.settings, &updates, Some(&env_p));
    let rejected: Vec<String> = updates
        .keys()
        .filter(|k| !keys.iter().any(|ak| ak == &k.trim().to_uppercase()))
        .cloned()
        .collect();
    if keys.is_empty() && !rejected.is_empty() {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({
                "status": "FORBIDDEN",
                "detail": "Requested keys are not allowlisted for runtime modification.",
                "rejected_keys": rejected
            })),
        )
            .into_response();
    }
    gmail::reset_zapier_cooldown();
    linkedin::reset_zapier_cooldown();
    (
        StatusCode::OK,
        Json(json!({"status": "UPDATED", "updated_keys": keys, "rejected_keys": rejected})),
    )
        .into_response()
}
async fn mcp_exec_approved(State(st): State<Arc<AppState>>, Path(approval_id): Path<String>) -> impl IntoResponse {
    let cfg = st.settings.read().unwrap().clone();
    match audit::consume_approved_action(&st.db, &approval_id, &[]) {
        Ok(payload) => {
            let tool = payload.get("tool_name").and_then(|v| v.as_str()).unwrap_or("send_email");
            let res = registry::execute_mcp_tool(&st.db, &cfg, tool, &payload, true).await;
            (StatusCode::OK, Json(res)).into_response()
        }
        Err(e) if e.contains("not found") => err_resp(StatusCode::NOT_FOUND, e),
        Err(e) => err_resp(StatusCode::FORBIDDEN, e),
    }
}
async fn vision_or_ocr(State(st): State<Arc<AppState>>, mut mp: Multipart) -> Json<Value> {
    let cfg = st.settings.read().unwrap().clone();
    let mut img_bytes = Vec::new();
    let mut prompt = String::new();
    while let Ok(Some(field)) = mp.next_field().await {
        let name = field.name().unwrap_or("").to_string();
        if name == "prompt" {
            if let Ok(t) = field.text().await { prompt = t; }
        } else if let Ok(b) = field.bytes().await {
            if !b.is_empty() { img_bytes = b.to_vec(); }
        }
    }
    Json(multimodal::recognize_image(&st.db, Some(&st.gateway), &cfg, &img_bytes, &prompt, None).await)
}
async fn voice_recognize(State(st): State<Arc<AppState>>, mut mp: Multipart) -> Json<Value> {
    let cfg = st.settings.read().unwrap().clone();
    let mut audio_bytes = Vec::new();
    let mut fname = Some("voice.ogg".to_string());
    let mut ct = None;
    let mut lang_hint: Option<String> = None;
    let mut chat_mode = false;
    let mut prompt = String::new();
    let mut session_id = "voice".to_string();
    while let Ok(Some(field)) = mp.next_field().await {
        let field_name = field.name().unwrap_or("").to_lowercase();
        if matches!(field_name.as_str(), "language" | "language_hint") {
            if let Ok(t) = field.text().await {
                if !t.trim().is_empty() {
                    lang_hint = Some(t.trim().to_string());
                }
            }
            continue;
        }
        if matches!(field_name.as_str(), "chat" | "execute" | "reply_with_agent") {
            if let Ok(t) = field.text().await {
                chat_mode = matches!(t.trim().to_lowercase().as_str(), "1" | "true" | "yes");
            }
            continue;
        }
        if field_name == "prompt" {
            if let Ok(t) = field.text().await { prompt = t; }
            continue;
        }
        if field_name == "session_id" {
            if let Ok(t) = field.text().await {
                if !t.trim().is_empty() { session_id = t.trim().to_string(); }
            }
            continue;
        }
        if let Some(f) = field.file_name() { fname = Some(f.to_string()); }
        if let Some(c) = field.content_type() { ct = Some(c.to_string()); }
        if let Ok(b) = field.bytes().await {
            if !b.is_empty() { audio_bytes = b.to_vec(); }
        }
    }
    let mut asr = multimodal::transcribe_audio(
        &st.db,
        &cfg,
        &audio_bytes,
        ct.as_deref(),
        fname.as_deref(),
        lang_hint.as_deref(),
    )
    .await;
    if chat_mode && asr.get("status").and_then(|v| v.as_str()) == Some("SUCCESS") {
        let transcript = asr.get("transcript").and_then(|v| v.as_str()).unwrap_or("");
        let det_lang = asr.get("detected_language").and_then(|v| v.as_str()).map(str::to_string);
        let combined = if prompt.trim().is_empty() {
            transcript.to_string()
        } else {
            format!("{} {}", transcript, prompt.trim())
        };
        let agent = agents::run_collaborative_agent_with_language(
            &st.db,
            &cfg,
            &st.gateway,
            &combined,
            "api",
            &session_id,
            det_lang.as_deref().or(lang_hint.as_deref()),
            true,
        )
        .await;
        if let Some(obj) = asr.as_object_mut() {
            obj.insert("reply".into(), agent.get("reply").cloned().unwrap_or(Value::String(String::new())));
            obj.insert("agent".into(), agent);
        }
    }
    Json(asr)
}

#[derive(Deserialize, Default)]
struct VoiceChatJsonReq {
    #[serde(default)]
    audio_base64: String,
    #[serde(default)]
    source: String,
    #[serde(default)]
    mime_type: Option<String>,
    #[serde(default)]
    filename: Option<String>,
    #[serde(default)]
    language_hint: Option<String>,
    #[serde(default)]
    prompt: String,
    #[serde(default = "def_api_plat")]
    platform: String,
    #[serde(default = "def_api_sid")]
    session_id: String,
}

async fn voice_chat(State(st): State<Arc<AppState>>, req: Request) -> Json<Value> {
    let cfg = st.settings.read().unwrap().clone();
    let is_multipart = req
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_lowercase().contains("multipart/form-data"))
        .unwrap_or(false);

    let mut audio_bytes = Vec::new();
    let mut fname: Option<String> = Some("voice.ogg".into());
    let mut ct: Option<String> = None;
    let mut lang_hint: Option<String> = None;
    let mut prompt = String::new();
    let mut platform = "api".to_string();
    let mut session_id = "voice_chat".to_string();

    if is_multipart {
        let Ok(mut mp) = Multipart::from_request(req, &st).await else {
            return Json(json!({"status": "ERROR", "error": "Invalid multipart audio request."}));
        };
        while let Ok(Some(field)) = mp.next_field().await {
            let name = field.name().unwrap_or("").to_lowercase();
            if matches!(name.as_str(), "language" | "language_hint") {
                if let Ok(t) = field.text().await {
                    if !t.trim().is_empty() { lang_hint = Some(t.trim().to_string()); }
                }
                continue;
            }
            if name == "prompt" {
                if let Ok(t) = field.text().await { prompt = t; }
                continue;
            }
            if name == "session_id" {
                if let Ok(t) = field.text().await {
                    if !t.trim().is_empty() { session_id = t.trim().to_string(); }
                }
                continue;
            }
            if name == "platform" {
                if let Ok(t) = field.text().await {
                    if !t.trim().is_empty() { platform = t.trim().to_string(); }
                }
                continue;
            }
            if let Some(f) = field.file_name() { fname = Some(f.to_string()); }
            if let Some(c) = field.content_type() { ct = Some(c.to_string()); }
            if let Ok(b) = field.bytes().await {
                if !b.is_empty() { audio_bytes = b.to_vec(); }
            }
        }
    } else {
        let Ok(Json(body)) = Json::<VoiceChatJsonReq>::from_request(req, &st).await else {
            return Json(json!({"status": "ERROR", "error": "Provide JSON {audio_base64 or source} or multipart/form-data audio."}));
        };
        lang_hint = body.language_hint.filter(|s| !s.trim().is_empty());
        prompt = body.prompt;
        if !body.platform.trim().is_empty() { platform = body.platform; }
        if !body.session_id.trim().is_empty() { session_id = body.session_id; }
        if body.filename.is_some() { fname = body.filename; }
        ct = body.mime_type;

        if !body.source.trim().is_empty() {
            match multimodal::resolve_media_source(&cfg, &body.source, "audio").await {
                Ok((b, m)) => {
                    audio_bytes = b;
                    if ct.is_none() { ct = Some(m); }
                }
                Err(e) => return Json(json!({"status": "ERROR", "error": e})),
            }
        } else if !body.audio_base64.trim().is_empty() {
            let clean_b64 = body
                .audio_base64
                .split_once(',')
                .map(|(_, right)| right)
                .unwrap_or(&body.audio_base64)
                .trim();
            match base64::engine::general_purpose::STANDARD.decode(clean_b64) {
                Ok(b) => audio_bytes = b,
                Err(e) => return Json(json!({"status": "ERROR", "error": format!("Invalid audio_base64: {}", e)})),
            }
        }
    }

    let asr = multimodal::transcribe_audio(
        &st.db,
        &cfg,
        &audio_bytes,
        ct.as_deref(),
        fname.as_deref(),
        lang_hint.as_deref(),
    )
    .await;
    if asr.get("status").and_then(|v| v.as_str()) != Some("SUCCESS") {
        return Json(asr);
    }
    let transcript = asr.get("transcript").and_then(|v| v.as_str()).unwrap_or("");
    let det_lang = asr.get("detected_language").and_then(|v| v.as_str()).map(str::to_string);
    let combined = if prompt.trim().is_empty() {
        transcript.to_string()
    } else {
        format!("{} {}", transcript, prompt.trim())
    };
    let agent = agents::run_collaborative_agent_with_language(
        &st.db,
        &cfg,
        &st.gateway,
        &combined,
        &platform,
        &session_id,
        det_lang.as_deref().or(lang_hint.as_deref()),
        true,
    )
    .await;

    Json(json!({
        "status": "SUCCESS",
        "transcript": transcript,
        "detected_language": asr.get("detected_language"),
        "language_name": asr.get("language_name"),
        "asr": asr,
        "reply": agent.get("reply").cloned().unwrap_or(Value::String(String::new())),
        "agent": agent,
    }))
}

#[derive(Deserialize)]
struct LangDetectReq {
    text: String,
    #[serde(default)]
    hint: Option<String>,
}

async fn language_detect(Json(req): Json<LangDetectReq>) -> Json<Value> {
    let info = language::detect_language(&req.text, req.hint.as_deref());
    let override_lang = language::requested_reply_language(&req.text);
    let agents = agents::classify_target_agents(&req.text);
    Json(json!({
        "language": info,
        "reply_language_override": override_lang,
        "routed_agents": agents,
    }))
}

async fn multimodal_agent_chat(State(st): State<Arc<AppState>>, mut mp: Multipart) -> Json<Value> {
    let cfg = st.settings.read().unwrap().clone();
    let mut bytes = Vec::new();
    let mut fname: Option<String> = None;
    let mut ct: Option<String> = None;
    let mut prompt = String::new();
    let mut lang_hint: Option<String> = None;
    let mut session_id = "multimodal".to_string();
    let mut is_audio_field = false;

    while let Ok(Some(field)) = mp.next_field().await {
        let name = field.name().unwrap_or("").to_lowercase();
        if name == "prompt" {
            if let Ok(t) = field.text().await { prompt = t; }
            continue;
        }
        if matches!(name.as_str(), "language" | "language_hint") {
            if let Ok(t) = field.text().await {
                if !t.trim().is_empty() { lang_hint = Some(t.trim().to_string()); }
            }
            continue;
        }
        if name == "session_id" {
            if let Ok(t) = field.text().await {
                if !t.trim().is_empty() { session_id = t.trim().to_string(); }
            }
            continue;
        }
        if matches!(name.as_str(), "audio" | "voice") {
            is_audio_field = true;
        }
        if let Some(f) = field.file_name() { fname = Some(f.to_string()); }
        if let Some(c) = field.content_type() { ct = Some(c.to_string()); }
        if let Ok(b) = field.bytes().await {
            if !b.is_empty() { bytes = b.to_vec(); }
        }
    }

    let audio_ext = fname
        .as_deref()
        .and_then(|f| std::path::Path::new(f).extension().and_then(|e| e.to_str()))
        .map(|e| matches!(e.to_lowercase().as_str(), "ogg" | "oga" | "opus" | "mp3" | "wav" | "webm" | "m4a" | "aac" | "flac" | "amr" | "3gp"))
        .unwrap_or(false);
    let is_audio = is_audio_field
        || ct.as_deref().map(|c| c.to_lowercase().starts_with("audio/")).unwrap_or(false)
        || audio_ext;

    if is_audio {
        let asr = multimodal::transcribe_audio(
            &st.db,
            &cfg,
            &bytes,
            ct.as_deref(),
            fname.as_deref(),
            lang_hint.as_deref(),
        )
        .await;
        if asr.get("status").and_then(|v| v.as_str()) != Some("SUCCESS") {
            return Json(json!({"kind": "audio", "asr": asr, "agent": Value::Null}));
        }
        let transcript = asr.get("transcript").and_then(|v| v.as_str()).unwrap_or("");
        let det_lang = asr.get("detected_language").and_then(|v| v.as_str()).map(str::to_string);
        let combined = if prompt.trim().is_empty() {
            transcript.to_string()
        } else {
            format!("{} {}", transcript, prompt.trim())
        };
        let res = agents::run_collaborative_agent_with_language(
            &st.db,
            &cfg,
            &st.gateway,
            &combined,
            "api",
            &session_id,
            det_lang.as_deref().or(lang_hint.as_deref()),
            true,
        )
        .await;
        return Json(json!({
            "kind": "audio",
            "asr": asr,
            "reply": res.get("reply").cloned().unwrap_or(Value::String(String::new())),
            "agent": res
        }));
    }

    let vis = multimodal::recognize_image(&st.db, Some(&st.gateway), &cfg, &bytes, &prompt, None).await;
    let analysis = vis.get("analysis").and_then(|v| v.as_str()).unwrap_or("");
    let res = agents::run_collaborative_agent_with_language(
        &st.db,
        &cfg,
        &st.gateway,
        analysis,
        "api",
        &session_id,
        lang_hint.as_deref(),
        false,
    )
    .await;
    Json(json!({"kind": "image", "vision": vis, "agent": res}))
}
async fn list_agents(State(st): State<Arc<AppState>>) -> Json<Value> {
    Json(agents::get_network_status(&st.db))
}
#[derive(Deserialize)]
struct AgentChatReq {
    message: String,
    #[serde(default = "def_api_plat")]
    platform: String,
    #[serde(default = "def_api_sid")]
    session_id: String,
    #[serde(default)]
    client_message_id: Option<String>,
    #[serde(default)]
    user_id: Option<String>,
    #[serde(default)]
    language_hint: Option<String>,
}
fn def_api_plat() -> String { "api".into() }
fn def_api_sid() -> String { "default".into() }
async fn agent_workflow(
    State(st): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<AgentChatReq>,
) -> impl IntoResponse {
    let cfg = st.settings.read().unwrap().clone();
    let uid = match resolve_api_user(&headers, &cfg, req.user_id.as_deref()) {
        Ok(u) => u,
        Err(resp) => return resp,
    };
    let res = agents::run_collaborative_agent_with_user_and_language(
        &st.db,
        &cfg,
        &st.gateway,
        &uid,
        &req.message,
        &req.platform,
        &req.session_id,
        req.client_message_id.as_deref(),
        req.language_hint.as_deref(),
        false,
    )
    .await;
    let code = if res.get("status").and_then(|v| v.as_str()) == Some("FORBIDDEN") {
        StatusCode::FORBIDDEN
    } else {
        StatusCode::OK
    };
    (code, Json(res)).into_response()
}
async fn agent_chat(
    State(st): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<AgentChatReq>,
) -> impl IntoResponse {
    let cfg = st.settings.read().unwrap().clone();
    let uid = match resolve_api_user(&headers, &cfg, req.user_id.as_deref()) {
        Ok(u) => u,
        Err(resp) => return resp,
    };
    let res = agents::run_collaborative_agent_with_user_and_language(
        &st.db,
        &cfg,
        &st.gateway,
        &uid,
        &req.message,
        &req.platform,
        &req.session_id,
        req.client_message_id.as_deref(),
        req.language_hint.as_deref(),
        false,
    )
    .await;
    let code = if res.get("status").and_then(|v| v.as_str()) == Some("FORBIDDEN") {
        StatusCode::FORBIDDEN
    } else {
        StatusCode::OK
    };
    (code, Json(res)).into_response()
}

// ── Webhooks ─────────────────────────────────────────────────────────────────
async fn webhooks_status(State(st): State<Arc<AppState>>) -> Json<Value> {
    let cfg = st.settings.read().unwrap().clone();
    Json(json!({
        "telegram_enabled": cfg.telegram_enabled,
    }))
}
async fn telegram_webhook(
    State(st): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(update): Json<Value>,
) -> impl IntoResponse {
    let cfg = st.settings.read().unwrap().clone();
    let expected = cfg.telegram_webhook_secret.trim();
    if !expected.is_empty() {
        let provided = headers
            .get("x-telegram-bot-api-secret-token")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        if !constant_time_secret_matches(provided, expected) {
            return (
                StatusCode::UNAUTHORIZED,
                Json(json!({"ok": false, "detail": "Invalid Telegram webhook secret token"})),
            )
                .into_response();
        }
    }
    let http = reqwest::Client::builder().timeout(std::time::Duration::from_secs(12)).build().unwrap_or_default();
    let reply = if let Some(msg) = update.get("message") {
        bots::handle_telegram_message_payload(&http, &st.db, &cfg, &st.gateway, msg).await
    } else {
        None
    };
    (StatusCode::OK, Json(json!({"ok": true, "reply": reply}))).into_response()
}

// ── Academic ─────────────────────────────────────────────────────────────────
async fn mark_attendance(State(st): State<Arc<AppState>>, Json(req): Json<AttendanceRecordCreate>) -> impl IntoResponse {
    match academic::mark_attendance(&st.db, &req) {
        Ok(r) => (StatusCode::CREATED, Json(json!(r))).into_response(),
        Err(e) => err_resp(StatusCode::BAD_REQUEST, e),
    }
}
async fn attendance_summary(State(st): State<Arc<AppState>>) -> Json<Value> {
    Json(json!(academic::get_attendance_summary(&st.db)))
}
async fn absent_history(State(st): State<Arc<AppState>>, Query(q): Query<CommonQuery>) -> Json<Value> {
    Json(json!(academic::get_absent_history(&st.db, q.limit.unwrap_or(50) as i64)))
}
async fn list_assignments(State(st): State<Arc<AppState>>, Query(q): Query<CommonQuery>) -> Json<Value> {
    Json(json!(academic::list_assignments(&st.db, q.status.as_deref())))
}
async fn create_assignment(State(st): State<Arc<AppState>>, Json(req): Json<AssignmentCreate>) -> impl IntoResponse {
    match academic::create_assignment(&st.db, &req) {
        Ok(a) => (StatusCode::CREATED, Json(json!(a))).into_response(),
        Err(e) => err_resp(StatusCode::BAD_REQUEST, e),
    }
}
async fn update_assignment(State(st): State<Arc<AppState>>, Path(assignment_id): Path<String>, Json(req): Json<AssignmentUpdate>) -> impl IntoResponse {
    match academic::update_assignment(&st.db, &assignment_id, &req) {
        Ok(Some(a)) => (StatusCode::OK, Json(json!(a))).into_response(),
        Ok(None) => err_resp(StatusCode::NOT_FOUND, "Assignment not found".into()),
        Err(e) => err_resp(StatusCode::BAD_REQUEST, e),
    }
}
async fn academic_pdf_report(State(st): State<Arc<AppState>>) -> impl IntoResponse {
    let cfg = st.settings.read().unwrap().clone();
    match academic::generate_academic_pdf_report(&st.db, &cfg) {
        Ok(path) => match std::fs::read(&path) {
            Ok(bytes) => ([(header::CONTENT_TYPE, "application/pdf")], bytes).into_response(),
            Err(e) => err_resp(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
        },
        Err(e) => err_resp(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

// ── Learning & RL ────────────────────────────────────────────────────────────
async fn list_learned(State(st): State<Arc<AppState>>, Query(q): Query<CommonQuery>) -> Json<Value> {
    Json(json!(learning::list_active_memories(&st.db, q.category.as_deref())))
}
async fn add_learned(State(st): State<Arc<AppState>>, Json(req): Json<LearnedMemoryCreate>) -> impl IntoResponse {
    match learning::add_or_update_memory(&st.db, &req) {
        Ok(m) => (StatusCode::CREATED, Json(json!(m))).into_response(),
        Err(e) => err_resp(StatusCode::BAD_REQUEST, e),
    }
}
async fn delete_learned(State(st): State<Arc<AppState>>, Path(memory_id): Path<String>) -> Json<Value> {
    Json(json!({"deleted": learning::deactivate_memory(&st.db, &memory_id)}))
}
#[derive(Deserialize)]
struct FeedbackReq { feedback: String }
async fn learning_feedback(State(st): State<Arc<AppState>>, Json(req): Json<FeedbackReq>) -> Json<Value> {
    Json(json!(learning::extract_learnings_from_user_text(&st.db, &req.feedback)))
}
async fn prompt_context(State(st): State<Arc<AppState>>) -> Json<Value> {
    Json(json!({"context": learning::compile_learned_prompt_instructions(&st.db)}))
}
async fn combined_list(State(st): State<Arc<AppState>>) -> Json<Value> {
    Json(json!({"summary": learning::build_one_by_one_reminder_and_memory_list(&st.db)}))
}
async fn run_reflection(State(st): State<Arc<AppState>>) -> Json<Value> {
    Json(learning::run_self_improvement_cycle(&st.db))
}
async fn rl_status(State(st): State<Arc<AppState>>) -> Json<Value> {
    Json(rl::get_rl_status(&st.db))
}
#[derive(Deserialize)]
struct RlRewardReq { reward: f64, #[serde(default = "def_api_plat")] reward_source: String, session_id: Option<String>, #[serde(default = "def_bucket")] context_bucket: String }
fn def_bucket() -> String { "general".into() }
async fn rl_reward(State(st): State<Arc<AppState>>, Json(req): Json<RlRewardReq>) -> Json<Value> {
    Json(rl::apply_delayed_reward(&st.db, req.reward, &req.reward_source, req.session_id.as_deref(), &req.context_bucket))
}
async fn rl_episodes(State(st): State<Arc<AppState>>, Query(q): Query<CommonQuery>) -> Json<Value> {
    Json(json!(rl::list_recent_episodes(&st.db, q.limit.unwrap_or(20) as i64)))
}

// ── Persistent Conversations (CRUD, Restore & Idempotent Messaging) ──────────
#[derive(Deserialize, Default)]
struct CreateConvReq {
    title: Option<String>,
    #[serde(default = "def_web_plat")]
    platform: String,
    #[serde(default)]
    user_id: Option<String>,
}
fn def_web_plat() -> String { "web".into() }

#[derive(Deserialize, Default)]
struct UpdateConvReq {
    title: Option<String>,
    is_archived: Option<bool>,
    #[serde(default)]
    user_id: Option<String>,
}

#[derive(Deserialize)]
struct SendConvMsgReq {
    message: String,
    #[serde(default)]
    client_message_id: Option<String>,
    #[serde(default)]
    language_hint: Option<String>,
    #[serde(default = "def_web_plat")]
    platform: String,
    #[serde(default)]
    user_id: Option<String>,
}

async fn list_conversations(
    State(st): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(q): Query<CommonQuery>,
) -> impl IntoResponse {
    let cfg = st.settings.read().unwrap().clone();
    let uid = match resolve_api_user(&headers, &cfg, q.user_id.as_deref()) {
        Ok(u) => u,
        Err(resp) => return resp,
    };
    let mm = MemoryManager::new(st.db.clone());
    let convs = mm.store.list_conversations(&uid, q.include_archived.unwrap_or(false), q.limit.unwrap_or(50));
    (StatusCode::OK, Json(json!({"user_id": uid, "conversations": convs}))).into_response()
}

async fn create_conversation(
    State(st): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<CreateConvReq>,
) -> impl IntoResponse {
    let cfg = st.settings.read().unwrap().clone();
    let uid = match resolve_api_user(&headers, &cfg, req.user_id.as_deref()) {
        Ok(u) => u,
        Err(resp) => return resp,
    };
    let mm = MemoryManager::new(st.db.clone());
    match mm.store.create_conversation(&uid, req.title.as_deref(), &req.platform) {
        Ok(c) => (StatusCode::CREATED, Json(json!(c))).into_response(),
        Err(e) => err_resp(StatusCode::BAD_REQUEST, e),
    }
}

async fn get_conversation(
    State(st): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(conversation_id): Path<String>,
    Query(q): Query<CommonQuery>,
) -> impl IntoResponse {
    let cfg = st.settings.read().unwrap().clone();
    let uid = match resolve_api_user(&headers, &cfg, q.user_id.as_deref()) {
        Ok(u) => u,
        Err(resp) => return resp,
    };
    let mm = MemoryManager::new(st.db.clone());
    match mm.store.get_conversation(&uid, &conversation_id) {
        Ok(Some(conv)) => {
            let lim = q.limit.unwrap_or(200).clamp(1, 500);
            let mut messages = mm.store.get_conversation_messages_before(&uid, &conversation_id, q.before_id, lim + 1);
            let has_more = messages.len() > lim;
            if has_more {
                messages.remove(0);
            }
            let next_before_id = has_more.then(|| messages.first().map(|m| m.id)).flatten();
            (StatusCode::OK, Json(json!({
                "conversation": conv,
                "messages": messages,
                "has_more": has_more,
                "next_before_id": next_before_id,
            }))).into_response()
        }
        Ok(None) => err_resp(StatusCode::NOT_FOUND, "Conversation not found".into()),
        Err(e) => err_resp(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

async fn update_conversation(
    State(st): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(conversation_id): Path<String>,
    Json(req): Json<UpdateConvReq>,
) -> impl IntoResponse {
    let cfg = st.settings.read().unwrap().clone();
    let uid = match resolve_api_user(&headers, &cfg, req.user_id.as_deref()) {
        Ok(u) => u,
        Err(resp) => return resp,
    };
    let mm = MemoryManager::new(st.db.clone());
    match mm.store.rename_conversation(&uid, &conversation_id, req.title.as_deref(), req.is_archived) {
        Ok(Some(conv)) => (StatusCode::OK, Json(json!(conv))).into_response(),
        Ok(None) => err_resp(StatusCode::NOT_FOUND, "Conversation not found".into()),
        Err(e) => err_resp(StatusCode::BAD_REQUEST, e),
    }
}

async fn delete_conversation(
    State(st): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(conversation_id): Path<String>,
    Query(q): Query<CommonQuery>,
) -> impl IntoResponse {
    let cfg = st.settings.read().unwrap().clone();
    let uid = match resolve_api_user(&headers, &cfg, q.user_id.as_deref()) {
        Ok(u) => u,
        Err(resp) => return resp,
    };
    let mm = MemoryManager::new(st.db.clone());
    match mm.store.delete_conversation(&uid, &conversation_id) {
        Ok(true) => (StatusCode::OK, Json(json!({"deleted": true, "id": conversation_id}))).into_response(),
        Ok(false) => err_resp(StatusCode::NOT_FOUND, "Conversation not found".into()),
        Err(e) => err_resp(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

async fn list_conversation_messages(
    State(st): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(conversation_id): Path<String>,
    Query(q): Query<CommonQuery>,
) -> impl IntoResponse {
    let cfg = st.settings.read().unwrap().clone();
    let uid = match resolve_api_user(&headers, &cfg, q.user_id.as_deref()) {
        Ok(u) => u,
        Err(resp) => return resp,
    };
    let mm = MemoryManager::new(st.db.clone());
    match mm.store.get_conversation(&uid, &conversation_id) {
        Ok(Some(_)) => {
            let lim = q.limit.unwrap_or(200).clamp(1, 500);
            let mut messages = mm.store.get_conversation_messages_before(&uid, &conversation_id, q.before_id, lim + 1);
            let has_more = messages.len() > lim;
            if has_more {
                messages.remove(0);
            }
            let next_before_id = has_more.then(|| messages.first().map(|m| m.id)).flatten();
            (StatusCode::OK, Json(json!({
                "conversation_id": conversation_id,
                "messages": messages,
                "has_more": has_more,
                "next_before_id": next_before_id,
            }))).into_response()
        }
        Ok(None) => err_resp(StatusCode::NOT_FOUND, "Conversation not found".into()),
        Err(e) => err_resp(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

async fn send_conversation_message(
    State(st): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(conversation_id): Path<String>,
    Json(req): Json<SendConvMsgReq>,
) -> impl IntoResponse {
    let cfg = st.settings.read().unwrap().clone();
    let uid = match resolve_api_user(&headers, &cfg, req.user_id.as_deref()) {
        Ok(u) => u,
        Err(resp) => return resp,
    };
    if req.message.trim().is_empty() {
        return err_resp(StatusCode::BAD_REQUEST, "Message cannot be empty".into());
    }
    let res = agents::run_collaborative_agent_with_user_and_language(
        &st.db,
        &cfg,
        &st.gateway,
        &uid,
        &req.message,
        &req.platform,
        &conversation_id,
        req.client_message_id.as_deref(),
        req.language_hint.as_deref(),
        false,
    )
    .await;
    let code = if res.get("status").and_then(|v| v.as_str()) == Some("FORBIDDEN") {
        StatusCode::FORBIDDEN
    } else if res.get("status").and_then(|v| v.as_str()) == Some("ERROR") {
        StatusCode::INTERNAL_SERVER_ERROR
    } else {
        StatusCode::OK
    };
    (code, Json(res)).into_response()
}

async fn search_conversations_fts(
    State(st): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(q): Query<CommonQuery>,
) -> impl IntoResponse {
    let cfg = st.settings.read().unwrap().clone();
    let uid = match resolve_api_user(&headers, &cfg, q.user_id.as_deref()) {
        Ok(u) => u,
        Err(resp) => return resp,
    };
    let term = q.q.as_deref().or(q.query.as_deref()).unwrap_or("").trim();
    let mm = MemoryManager::new(st.db.clone());
    let hits = mm.store.search_turns_fts(&uid, term, q.limit.unwrap_or(20));
    (StatusCode::OK, Json(json!({"user_id": uid, "query": term, "hits": hits}))).into_response()
}

/// SSE streaming chat endpoint emitting `meta`, `tool`, `delta`, `final` events cleanly.
async fn stream_conversation_message(
    State(st): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(conversation_id): Path<String>,
    Json(req): Json<SendConvMsgReq>,
) -> impl IntoResponse {
    use axum::response::sse::{KeepAlive, Sse};
    let cfg = st.settings.read().unwrap().clone();
    let uid = match resolve_api_user(&headers, &cfg, req.user_id.as_deref()) {
        Ok(u) => u,
        Err(resp) => return resp,
    };
    if req.message.trim().is_empty() {
        return err_resp(StatusCode::BAD_REQUEST, "Message cannot be empty".into());
    }
    let db = st.db.clone();
    let gw = st.gateway.clone();
    let stream = async_stream_events(
        db,
        cfg,
        gw,
        uid,
        conversation_id,
        req.message,
        req.platform,
        req.client_message_id,
        req.language_hint,
    );
    Sse::new(stream)
        .keep_alive(KeepAlive::new().interval(std::time::Duration::from_secs(10)).text("ping"))
        .into_response()
}

fn async_stream_events(
    db: crate::db::Db,
    cfg: crate::config::AppSettings,
    gw: Arc<crate::gateway::GatewayState>,
    uid: String,
    cid: String,
    msg: String,
    plat: String,
    cmid: Option<String>,
    lang: Option<String>,
) -> futures_util::stream::BoxStream<'static, Result<axum::response::sse::Event, std::convert::Infallible>> {
    use axum::response::sse::Event;
    use futures_util::StreamExt;
    let (tx, rx) = tokio::sync::mpsc::channel::<Result<Event, std::convert::Infallible>>(32);
    tokio::spawn(async move {
        let _ = tx.send(Ok(Event::default().event("meta").data(json!({"conversation_id": cid, "status": "processing"}).to_string()))).await;
        let res = agents::run_collaborative_agent_with_user_and_language(
            &db,
            &cfg,
            &gw,
            &uid,
            &msg,
            &plat,
            &cid,
            cmid.as_deref(),
            lang.as_deref(),
            false,
        )
        .await;
        if let Some(tools) = res.get("tools_invoked").and_then(|v| v.as_array()) {
            for t in tools {
                let _ = tx.send(Ok(Event::default().event("tool").data(json!({"tool": t}).to_string()))).await;
            }
        }
        if let Some(reply) = res.get("reply").and_then(|v| v.as_str()) {
            let chunks: Vec<String> = reply.split_inclusive(' ').map(str::to_string).collect();
            for chunk in chunks.chunks(6) {
                let txt = chunk.join("");
                let _ = tx.send(Ok(Event::default().event("delta").data(json!({"text": txt}).to_string()))).await;
            }
        }
        let _ = tx.send(Ok(Event::default().event("final").data(res.to_string()))).await;
    });
    futures_util::stream::unfold(rx, |mut rx| async move {
        rx.recv().await.map(|item| (item, rx))
    })
    .boxed()
}

#[derive(Deserialize)]
struct UpdateMemReq {
    fact: String,
    #[serde(default)]
    category: Option<String>,
    #[serde(default)]
    importance: Option<i64>,
    #[serde(default)]
    user_id: Option<String>,
}

async fn update_3tier_memory(
    State(st): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(memory_id): Path<String>,
    Json(req): Json<UpdateMemReq>,
) -> impl IntoResponse {
    let cfg = st.settings.read().unwrap().clone();
    let uid = match resolve_api_user(&headers, &cfg, req.user_id.as_deref()) {
        Ok(u) => u,
        Err(resp) => return resp,
    };
    if crate::memory::extractor::contains_sensitive_secret(&req.fact) {
        return err_resp(StatusCode::BAD_REQUEST, "Refused to store secrets/tokens/passwords in memory.".into());
    }
    let mm = MemoryManager::new(st.db.clone());
    match mm.store.update_episodic_memory(&memory_id, &uid, &req.fact, req.category.as_deref(), req.importance, None) {
        Ok(Some(updated)) => {
            crate::memory::hybrid_sync::maybe_push_debounced(st.db.clone(), cfg);
            (StatusCode::OK, Json(json!({"updated": true, "memory": updated}))).into_response()
        }
        Ok(None) => err_resp(StatusCode::NOT_FOUND, "Memory not found".into()),
        Err(e) => err_resp(StatusCode::BAD_REQUEST, e),
    }
}

async fn export_3tier_memories(
    State(st): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(q): Query<CommonQuery>,
) -> impl IntoResponse {
    let cfg = st.settings.read().unwrap().clone();
    let uid = match resolve_api_user(&headers, &cfg, q.user_id.as_deref()) {
        Ok(u) => u,
        Err(resp) => return resp,
    };
    let mm = MemoryManager::new(st.db.clone());
    (StatusCode::OK, Json(json!({
        "user_id": uid,
        "core_memories": mm.store.get_core_memories(&uid),
        "episodic_memories": mm.store.list_episodic_memories(&uid, None, 500),
        "memory_relations": mm.store.list_memory_relations(&uid, 300),
        "exported_at": chrono::Utc::now().to_rfc3339(),
    }))).into_response()
}

async fn list_3tier_memory_jobs(
    State(st): State<Arc<AppState>>,
    Query(q): Query<CommonQuery>,
) -> Json<Value> {
    let mm = MemoryManager::new(st.db.clone());
    let jobs = mm.store.list_memory_jobs(q.status.as_deref(), q.limit.unwrap_or(50));
    Json(json!({"count": jobs.len(), "jobs": jobs}))
}

#[derive(Deserialize)]
struct TurnFeedbackReq {
    session_id: String,
    turn_id: i64,
    reward: f64,
    #[serde(default = "def_fb_kind")]
    feedback_kind: String,
    #[serde(default)]
    note: String,
    #[serde(default)]
    idempotency_key: String,
    #[serde(default)]
    user_id: Option<String>,
}
fn def_fb_kind() -> String { "rating".into() }

async fn rl_turn_feedback(
    State(st): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<TurnFeedbackReq>,
) -> impl IntoResponse {
    let cfg = st.settings.read().unwrap().clone();
    let uid = match resolve_api_user(&headers, &cfg, req.user_id.as_deref()) {
        Ok(u) => u,
        Err(resp) => return resp,
    };
    let idem = if req.idempotency_key.trim().is_empty() {
        format!("fb:{}:{}:{}:{}", uid, req.session_id.trim(), req.turn_id, req.feedback_kind.trim())
    } else {
        req.idempotency_key.trim().to_string()
    };
    match rl::record_turn_feedback_idempotent(&st.db, &uid, &req.session_id, req.turn_id, req.reward, &req.feedback_kind, &req.note, &idem) {
        Ok(v) => (StatusCode::OK, Json(v)).into_response(),
        Err(e) => err_resp(StatusCode::BAD_REQUEST, e),
    }
}

async fn system_skills_catalog() -> Json<Value> {
    Json(crate::services::skills::catalog_json())
}

async fn system_capabilities(State(st): State<Arc<AppState>>) -> Json<Value> {
    let mut caps = st.gateway.capabilities_snapshot();
    caps["readiness"] = json!(crate::memory::hybrid_sync::get_readiness_state());
    caps["window_size"] = json!(MemoryManager::default_window_size());
    Json(caps)
}

// ── Persistent 3-Tier Memory ─────────────────────────────────────────────────
async fn list_3tier_memories(
    State(st): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(q): Query<CommonQuery>,
) -> impl IntoResponse {
    let cfg = st.settings.read().unwrap().clone();
    let uid = match resolve_api_user(&headers, &cfg, q.user_id.as_deref()) {
        Ok(u) => u,
        Err(resp) => return resp,
    };
    let sid = q.session_id.as_deref().unwrap_or("default");
    let mm = MemoryManager::new(st.db.clone());
    let core = mm.store.get_core_memories(&uid);
    let episodic = mm.store.list_episodic_memories(&uid, q.category.as_deref(), q.limit.unwrap_or(100) as i64);
    let relations = mm.store.list_memory_relations(&uid, 100);
    let summary = mm.store.get_session_summary(&uid, sid);
    let recent = mm.store.get_recent_session_messages(&uid, sid, mm.window_size);
    (StatusCode::OK, Json(json!({
        "user_id": uid,
        "session_id": sid,
        "core_memories": core,
        "episodic_memories": episodic,
        "memory_relations": relations,
        "session_summary": summary,
        "recent_messages": recent,
    }))).into_response()
}
#[derive(Deserialize)]
struct SaveMemReq {
    #[serde(default = "def_uid_str")]
    user_id: String,
    fact: String,
    #[serde(default = "def_fact_cat")]
    category: String,
    #[serde(default = "def_imp")]
    importance: i64,
    #[serde(default)]
    is_core: bool,
    #[serde(default)]
    key: String,
    session_id: Option<String>,
}
fn def_uid_str() -> String { "default".into() }
fn def_fact_cat() -> String { "fact".into() }
fn def_imp() -> i64 { 4 }
async fn save_3tier_memory(
    State(st): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<SaveMemReq>,
) -> impl IntoResponse {
    let cfg = st.settings.read().unwrap().clone();
    let uid = match resolve_api_user(&headers, &cfg, Some(&req.user_id)) {
        Ok(u) => u,
        Err(resp) => return resp,
    };
    let mm = MemoryManager::new(st.db.clone());
    match mm.save_explicit_memory(&uid, &req.fact, &req.category, req.importance, req.is_core, &req.key, req.session_id.as_deref()) {
        Ok(v) => {
            crate::memory::hybrid_sync::maybe_push_debounced(st.db.clone(), cfg);
            (StatusCode::CREATED, Json(v)).into_response()
        }
        Err(e) => err_resp(StatusCode::BAD_REQUEST, e),
    }
}
#[derive(Deserialize)]
struct ExtractMemReq {
    #[serde(default = "def_uid_str")]
    user_id: String,
    #[serde(default = "def_uid_str")]
    session_id: String,
    user_message: String,
    #[serde(default)]
    assistant_message: String,
}
async fn extract_3tier_memory(
    State(st): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(req): Json<ExtractMemReq>,
) -> impl IntoResponse {
    let cfg = st.settings.read().unwrap().clone();
    let uid = match resolve_api_user(&headers, &cfg, Some(&req.user_id)) {
        Ok(u) => u,
        Err(resp) => return resp,
    };
    let mm = MemoryManager::new(st.db.clone());
    let out = mm.process_turn(&uid, &req.session_id, &req.user_message, &req.assistant_message, false, false);
    crate::memory::hybrid_sync::maybe_push_debounced(st.db.clone(), cfg);
    (StatusCode::OK, Json(out)).into_response()
}
async fn memory_hybrid_status(State(st): State<Arc<AppState>>) -> Json<Value> {
    let cfg = st.settings.read().unwrap().clone();
    Json(crate::memory::hybrid_sync::get_hybrid_status(&st.db, &cfg))
}
async fn memory_hybrid_sync(State(st): State<Arc<AppState>>) -> Json<Value> {
    let cfg = st.settings.read().unwrap().clone();
    Json(crate::memory::hybrid_sync::run_full_hybrid_sync(&st.db, &cfg).await)
}
async fn delete_3tier_memory(
    State(st): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(memory_id): Path<String>,
    Query(q): Query<CommonQuery>,
) -> impl IntoResponse {
    let cfg = st.settings.read().unwrap().clone();
    let (auth_enforced, resolved) = crate::api::resolve_request_user(&headers, &cfg.api_token, &cfg.user_tokens);
    let owner_filter: Option<String> = if auth_enforced {
        match resolved {
            Some(u) => Some(u),
            None => return err_resp(StatusCode::UNAUTHORIZED, "Unauthorized: valid API token required.".into()),
        }
    } else {
        q.user_id.map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
    };
    let mm = MemoryManager::new(st.db.clone());
    let deleted = mm.store.delete_memory_by_id(&memory_id, owner_filter.as_deref());
    if deleted {
        crate::memory::hybrid_sync::maybe_push_debounced(st.db.clone(), cfg);
        (StatusCode::OK, Json(json!({"deleted": true, "id": memory_id}))).into_response()
    } else {
        err_resp(StatusCode::NOT_FOUND, "Memory not found".into())
    }
}
async fn clear_3tier_memories(
    State(st): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(q): Query<CommonQuery>,
) -> impl IntoResponse {
    let cfg = st.settings.read().unwrap().clone();
    let uid = match resolve_api_user(&headers, &cfg, q.user_id.as_deref()) {
        Ok(u) => u,
        Err(resp) => return resp,
    };
    let mm = MemoryManager::new(st.db.clone());
    let out = mm.store.clear_user_memories(&uid, q.session_id.as_deref());
    crate::memory::hybrid_sync::maybe_push_debounced(st.db.clone(), cfg);
    (StatusCode::OK, Json(out)).into_response()
}

// ── Supabase, Search, Verification, Training, Autofill ───────────────────────
async fn supabase_status(State(st): State<Arc<AppState>>) -> Json<Value> {
    let cfg = st.settings.read().unwrap().clone();
    Json(supabase::get_status(&cfg).await)
}
async fn supabase_backup(State(st): State<Arc<AppState>>) -> Json<Value> {
    let cfg = st.settings.read().unwrap().clone();
    Json(supabase::backup_database_to_cloud(&st.db, &cfg, None).await.unwrap_or_else(|| json!({"status": "ERROR"})))
}
async fn supabase_restore(State(st): State<Arc<AppState>>) -> Json<Value> {
    let cfg = st.settings.read().unwrap().clone();
    let ok = supabase::restore_database_from_cloud(&st.db, &cfg, None, "backups/latest.db").await;
    Json(json!({"restored": ok}))
}
async fn supabase_files(State(st): State<Arc<AppState>>, Query(q): Query<CommonQuery>) -> Json<Value> {
    let cfg = st.settings.read().unwrap().clone();
    Json(json!(supabase::list_files(&cfg, q.folder.as_deref().unwrap_or(""), None).await))
}
#[derive(Deserialize)]
struct SupaUploadReq { local_path: String, destination_path: Option<String> }
async fn supabase_upload(State(st): State<Arc<AppState>>, Json(req): Json<SupaUploadReq>) -> impl IntoResponse {
    let cfg = st.settings.read().unwrap().clone();
    let req_path = std::path::Path::new(&req.local_path);
    let Ok(canon_file) = std::fs::canonicalize(req_path) else {
        return err_resp(StatusCode::NOT_FOUND, "Local file not found.".into());
    };
    if !canon_file.is_file() {
        return err_resp(StatusCode::FORBIDDEN, "Upload source must be a regular file.".into());
    }
    let fname = canon_file.file_name().and_then(|s| s.to_str()).unwrap_or("");
    let low = fname.to_lowercase();
    if fname.is_empty()
        || fname.starts_with('.')
        || low.ends_with(".db")
        || low.ends_with(".sqlite")
        || low.ends_with(".env")
        || low.ends_with(".key")
    {
        return err_resp(
            StatusCode::FORBIDDEN,
            "Uploading hidden files, databases, keys, or .env files is blocked.".into(),
        );
    }
    let _ = std::fs::create_dir_all(&cfg.reports_dir);
    let _ = std::fs::create_dir_all(&cfg.rpa_workspace_dir);
    let allowed = [
        std::fs::canonicalize(&cfg.reports_dir).ok(),
        std::fs::canonicalize(&cfg.rpa_workspace_dir).ok(),
    ]
    .into_iter()
    .flatten()
    .any(|dir| canon_file.starts_with(&dir));
    if !allowed {
        return err_resp(
            StatusCode::FORBIDDEN,
            "Path outside authorized reports or RPA workspace directory blocked.".into(),
        );
    }
    (
        StatusCode::OK,
        Json(
            supabase::upload_file(&cfg, &canon_file, req.destination_path.as_deref(), None, None)
                .await
                .unwrap_or_else(|| json!({"status": "ERROR"})),
        ),
    )
        .into_response()
}

async fn search_status(State(st): State<Arc<AppState>>) -> Json<Value> {
    let cfg = st.settings.read().unwrap().clone();
    Json(json!({"serpapi_configured": !cfg.serpapi_api_key.trim().is_empty(), "provider": "serpapi+duckduckgo"}))
}
async fn search_query(State(st): State<Arc<AppState>>, Query(q): Query<CommonQuery>) -> Json<Value> {
    let cfg = st.settings.read().unwrap().clone();
    let query_s = q.q.or(q.query).unwrap_or_default();
    Json(search::search_google(&cfg, &query_s, q.num.unwrap_or(5)).await)
}
#[derive(Deserialize)]
struct LearnWebReq { query: String }
async fn search_learn(State(st): State<Arc<AppState>>, Json(req): Json<LearnWebReq>) -> Json<Value> {
    let cfg = st.settings.read().unwrap().clone();
    let sum = search::search_and_summarize(&cfg, &req.query, 4).await;
    let _ = learning::add_or_update_memory(&st.db, &LearnedMemoryCreate { category: "WEB_RESEARCH".into(), key: req.query.chars().take(40).collect(), content: sum.clone(), source: "WEB_SEARCH".into(), confidence_score: 0.9 });
    Json(json!({"query": req.query, "summary": sum}))
}

#[derive(Deserialize, Default)]
struct SyncDriveReq { folder_id: Option<String> }
async fn verif_sync_drive(State(st): State<Arc<AppState>>, headers: HeaderMap, body: Option<Json<SyncDriveReq>>) -> impl IntoResponse {
    let cfg = st.settings.read().unwrap().clone();
    let provided = headers.get("x-sync-secret").and_then(|v| v.to_str().ok());
    if !check_sync_secret(provided, &cfg) {
        return err_resp(StatusCode::UNAUTHORIZED, "Invalid verification sync secret".into());
    }
    (StatusCode::OK, Json(verification_rag::sync_reference_documents(&st.db, &cfg, body.and_then(|b| b.0.folder_id).as_deref()).await)).into_response()
}
#[derive(Deserialize)]
struct VerifyReq { sender_email: String, domain: Option<String>, message_text: Option<String>, #[serde(default = "def_plat_em")] source_platform: String }
fn def_plat_em() -> String { "Email".into() }
async fn verif_verify(State(st): State<Arc<AppState>>, Json(req): Json<VerifyReq>) -> Json<Value> {
    Json(verification_rag::verify_sender_context(&st.db, &req.sender_email, req.domain.as_deref(), req.message_text.as_deref(), &req.source_platform))
}
async fn verif_status(State(st): State<Arc<AppState>>) -> Json<Value> {
    let cfg = st.settings.read().unwrap().clone();
    Json(verification_rag::get_index_stats(&st.db, &cfg))
}
#[derive(Deserialize)]
struct RagJevReq { query: String, sender_email: Option<String>, domain: Option<String>, message_text: Option<String>, #[serde(default)] verify_external: bool, #[serde(default = "def_topk")] top_k: usize }
fn def_topk() -> usize { 5 }
async fn verif_rag_jev(State(st): State<Arc<AppState>>, Json(req): Json<RagJevReq>) -> Json<Value> {
    let cfg = st.settings.read().unwrap().clone();
    Json(rag_jev::joint_evidence_verify(&st.db, &cfg, &req.query, req.sender_email.as_deref(), req.domain.as_deref(), req.message_text.as_deref(), req.verify_external, req.top_k).await)
}
async fn verif_rag_jev_stats(State(st): State<Arc<AppState>>) -> Json<Value> {
    let cfg = st.settings.read().unwrap().clone();
    Json(json!({"verification_rag": verification_rag::get_index_stats(&st.db, &cfg), "okf": okf::get_okf_summary(&cfg.knowledge_dir)}))
}
async fn okf_summary(State(st): State<Arc<AppState>>) -> Json<Value> {
    let kdir = st.settings.read().unwrap().knowledge_dir.clone();
    Json(okf::get_okf_summary(&kdir))
}
#[derive(Deserialize)]
struct OkfQueryReq { query: String, #[serde(default = "def_topk")] top_k: usize }
async fn okf_query(State(st): State<Arc<AppState>>, Json(req): Json<OkfQueryReq>) -> Json<Value> {
    let kdir = st.settings.read().unwrap().knowledge_dir.clone();
    Json(json!(okf::query_okf_bundle(&kdir, &req.query, req.top_k, true, 0.12)))
}
#[derive(Deserialize)]
struct OkfPromoteReq { title: String, category: String, content: String, #[serde(default)] tags: Vec<String> }
async fn okf_promote(State(st): State<Arc<AppState>>, Json(req): Json<OkfPromoteReq>) -> impl IntoResponse {
    let cfg = st.settings.read().unwrap().clone();
    match okf::promote_concept_to_okf(Some(&st.db), &cfg.knowledge_dir, &req.title, &req.content, &req.category, &req.tags) {
        Ok(v) => (StatusCode::CREATED, Json(v)).into_response(),
        Err(e) => err_resp(StatusCode::BAD_REQUEST, e),
    }
}

async fn training_status(State(st): State<Arc<AppState>>) -> Json<Value> {
    let cfg = st.settings.read().unwrap().clone();
    Json(datasets::get_training_status(&st.db, &cfg))
}
async fn training_export_rl(State(st): State<Arc<AppState>>) -> Json<Value> {
    let cfg = st.settings.read().unwrap().clone();
    Json(rl::export_training_datasets(&st.db, &cfg))
}
async fn training_export(State(st): State<Arc<AppState>>, Query(q): Query<CommonQuery>) -> Json<Value> {
    let cfg = st.settings.read().unwrap().clone();
    Json(datasets::ingest_and_build_training_datasets(&st.db, &cfg, q.live_fetch.unwrap_or(false), 25).await)
}
async fn training_dataset(State(st): State<Arc<AppState>>, Query(q): Query<CommonQuery>) -> Json<Value> {
    let fmt = q.format.as_deref().unwrap_or("alpaca");
    let limit = q.limit.unwrap_or(50);
    let cfg = st.settings.read().unwrap().clone();
    Json(datasets::read_dataset_format(&cfg, fmt, limit))
}
async fn training_awesome_datasets(Query(q): Query<CommonQuery>) -> Json<Value> {
    let refresh = q.refresh.unwrap_or(false);
    let query_s = q.q.as_deref().or(q.query.as_deref());
    Json(datasets::browse_awesome_datasets(refresh, q.category.as_deref(), query_s).await)
}
#[derive(Deserialize, Default)]
struct AwesomeIngestReq {
    live_fetch: Option<bool>,
    max_per_source: Option<usize>,
}
async fn training_ingest_awesome(State(st): State<Arc<AppState>>, body: Option<Json<AwesomeIngestReq>>) -> Json<Value> {
    let cfg = st.settings.read().unwrap().clone();
    let live = body.as_ref().and_then(|b| b.live_fetch).unwrap_or(true);
    let cap = body.as_ref().and_then(|b| b.max_per_source).unwrap_or(25);
    Json(datasets::ingest_and_build_training_datasets(&st.db, &cfg, live, cap).await)
}

async fn autofill_platforms() -> Json<Value> {
    Json(json!({"platforms": ["Greenhouse", "Lever", "Google Forms", "Ashby", "Workday", "Typeform", "Generic Web Form"]}))
}
async fn autofill_history(State(st): State<Arc<AppState>>) -> Json<Value> {
    Json(json!(autofill::list_autofill_history(&st.db, 25)))
}
#[derive(Deserialize)]
struct AutofillReq {
    url: String,
    raw_html: Option<String>,
    job_title: Option<String>,
    company_name: Option<String>,
    custom_notes: Option<String>,
    #[serde(default)]
    use_ai_synthesis: bool,
}
async fn autofill_parse(State(st): State<Arc<AppState>>, Json(req): Json<AutofillReq>) -> impl IntoResponse {
    let allow_local = st.settings.read().unwrap().rpa_allow_localhost_browser;
    if let Some(html) = req.raw_html.as_deref() {
        let (title, fields, warnings) = autofill::extract_form_fields_with_warnings(html);
        return (StatusCode::OK, Json(json!({"url": req.url, "title": title, "platform": autofill::detect_platform_from_url(&req.url), "fields": fields, "security_warnings": warnings}))).into_response();
    }
    match autofill::safe_fetch_html(&req.url, allow_local).await {
        Ok(Some(html)) => {
            let (title, fields, warnings) = autofill::extract_form_fields_with_warnings(&html);
            (StatusCode::OK, Json(json!({"url": req.url, "title": title, "platform": autofill::detect_platform_from_url(&req.url), "fields": fields, "security_warnings": warnings}))).into_response()
        }
        Ok(None) => {
            let plat = autofill::detect_platform_from_url(&req.url);
            (StatusCode::OK, Json(json!({"url": req.url, "platform": plat, "fields": autofill::generate_platform_fallback_fields(&plat), "security_warnings": []}))).into_response()
        }
        Err(e) => err_resp(StatusCode::BAD_REQUEST, e),
    }
}
async fn autofill_fill(State(st): State<Arc<AppState>>, Json(req): Json<AutofillReq>) -> impl IntoResponse {
    let cfg = st.settings.read().unwrap().clone();
    match autofill::autofill_form(
        &st.db,
        &cfg,
        Some(&st.gateway),
        &req.url,
        req.raw_html.as_deref(),
        req.job_title.as_deref(),
        req.company_name.as_deref(),
        req.custom_notes.as_deref(),
        req.use_ai_synthesis,
    )
    .await
    {
        Ok(res) => (StatusCode::OK, Json(json!(res))).into_response(),
        Err(e) => err_resp(StatusCode::BAD_REQUEST, e),
    }
}

#[allow(dead_code)]
fn _keep_isolate(_s: &str) {
    let _ = isolate_untrusted_content(_s);
}
