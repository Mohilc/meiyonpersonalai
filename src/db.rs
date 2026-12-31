//! SQLite WAL persistence, full legacy + 3-tier memory + Agentic RPA schema, migrations, and online backup/restore.

use crate::models::RpaToolPolicy;
use chrono::Utc;
use rusqlite::{backup::Backup, params, Connection, OptionalExtension};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::time::Duration;
use uuid::Uuid;

#[derive(Clone)]
pub struct Db {
    pub path: PathBuf,
}

impl Db {
    pub fn new(path: PathBuf) -> Self {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        Self { path }
    }

    pub fn open(&self) -> rusqlite::Result<Connection> {
        let conn = Connection::open(&self.path)?;
        conn.busy_timeout(Duration::from_secs(30))?;
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA foreign_keys = ON;",
        )?;
        Ok(conn)
    }

    pub fn init(&self, autonomy_mode: &str) -> rusqlite::Result<()> {
        // Backup existing non-empty database before applying V3 schema migrations.
        if self.path.exists()
            && std::fs::metadata(&self.path).map(|m| m.len() > 0).unwrap_or(false)
        {
            if let Ok(existing) = self.open() {
                let needs_v3_backup = !table_exists(&existing, "sync_tombstones")
                    || !table_exists(&existing, "memory_jobs")
                    || !table_exists(&existing, "task_state")
                    || !table_exists(&existing, "feedback_events")
                    || !column_exists(&existing, "session_turns", "message_uid");
                drop(existing);
                if needs_v3_backup {
                    if let Some(parent) = self.path.parent() {
                        let bk_dir = parent.join("backups");
                        if let Ok(bk_path) = self.backup_to(&bk_dir) {
                            tracing::info!("Pre-migration SQLite backup created: {}", bk_path.display());
                        }
                    }
                }
            }
        }
        let conn = self.open()?;
        conn.execute_batch(FULL_SCHEMA_SQL)?;
        run_migrations(&conn)?;
        seed_defaults(&conn, autonomy_mode)?;
        Ok(())
    }

    pub fn get_tool_policy(&self, tool_name: &str) -> rusqlite::Result<Option<RpaToolPolicy>> {
        let conn = self.open()?;
        conn.query_row(
            "SELECT tool_name, risk_level, requires_approval, allowed_in_autonomous, rate_limit_per_min, updated_at
             FROM rpa_tool_policies WHERE LOWER(tool_name) = LOWER(?1);",
            params![tool_name],
            |row| {
                Ok(RpaToolPolicy {
                    tool_name: row.get(0)?,
                    risk_level: row.get(1)?,
                    requires_approval: row.get::<_, i64>(2)? != 0,
                    allowed_in_autonomous: row.get::<_, i64>(3)? != 0,
                    rate_limit_per_min: row.get(4)?,
                    updated_at: row.get(5)?,
                })
            },
        )
        .optional()
    }

    pub fn backup_to(&self, backup_dir: &Path) -> rusqlite::Result<PathBuf> {
        let _ = std::fs::create_dir_all(backup_dir);
        let stamp = Utc::now().format("%Y%m%d_%H%M%S_%3f");
        let dst_path = backup_dir.join(format!("manager_backup_{}.db", stamp));
        let src = self.open()?;
        let mut dst = Connection::open(&dst_path)?;
        let bk = Backup::new(&src, &mut dst)?;
        bk.run_to_completion(128, Duration::from_millis(10), None)?;
        Ok(dst_path)
    }

    pub fn restore_from(&self, backup_file: &Path) -> Result<(), String> {
        if !backup_file.exists() {
            return Err(format!("Backup file not found: {}", backup_file.display()));
        }
        let check = Connection::open(backup_file).map_err(|e| e.to_string())?;
        let has_core: bool = check
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name IN ('user_profile','tasks');",
                [],
                |r| r.get::<_, i64>(0),
            )
            .map(|c| c >= 2)
            .unwrap_or(false);
        if !has_core {
            return Err("Invalid backup file: required tables missing.".into());
        }
        let mut dst = self.open().map_err(|e| e.to_string())?;
        let bk = Backup::new(&check, &mut dst).map_err(|e| e.to_string())?;
        bk.run_to_completion(128, Duration::from_millis(10), None)
            .map_err(|e| e.to_string())?;
        Ok(())
    }
}

pub const FULL_SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS user_profile (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    full_name TEXT NOT NULL DEFAULT 'User',
    education TEXT NOT NULL,
    college TEXT NOT NULL,
    expected_graduation TEXT NOT NULL,
    technical_interests TEXT NOT NULL,
    career_objectives TEXT NOT NULL,
    operating_environment TEXT NOT NULL,
    existing_skills TEXT NOT NULL,
    budget_preference TEXT NOT NULL,
    timezone TEXT NOT NULL DEFAULT 'Asia/Kolkata',
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS tasks (
    id TEXT PRIMARY KEY,
    title TEXT NOT NULL,
    description TEXT,
    due_date TEXT,
    priority TEXT NOT NULL DEFAULT 'P3_MEDIUM',
    status TEXT NOT NULL DEFAULT 'PENDING',
    category TEXT NOT NULL DEFAULT 'PERSONAL',
    source TEXT NOT NULL DEFAULT 'MANUAL',
    related_entity_type TEXT,
    related_entity_id TEXT,
    recurrence TEXT,
    is_confirmed INTEGER NOT NULL DEFAULT 1,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    completed_at TEXT
);

CREATE TABLE IF NOT EXISTS reminders (
    id TEXT PRIMARY KEY,
    task_id TEXT NOT NULL,
    remind_at TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'SCHEDULED',
    channel TEXT NOT NULL DEFAULT 'DASHBOARD',
    delivery_message TEXT,
    delivery_timestamp TEXT,
    snooze_count INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL,
    FOREIGN KEY (task_id) REFERENCES tasks (id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS audit_logs (
    id TEXT PRIMARY KEY,
    action_type TEXT NOT NULL,
    target_entity TEXT NOT NULL,
    details TEXT,
    mode TEXT NOT NULL,
    status TEXT NOT NULL,
    created_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS approvals (
    id TEXT PRIMARY KEY,
    title TEXT NOT NULL,
    description TEXT NOT NULL,
    action_payload TEXT NOT NULL,
    risk_level TEXT NOT NULL DEFAULT 'MEDIUM',
    status TEXT NOT NULL DEFAULT 'PENDING',
    created_at TEXT NOT NULL,
    decided_at TEXT,
    decision_reason TEXT
);

CREATE TABLE IF NOT EXISTS system_settings (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS job_listings (
    id TEXT PRIMARY KEY,
    title TEXT NOT NULL,
    company TEXT NOT NULL,
    location TEXT,
    is_remote INTEGER NOT NULL DEFAULT 0,
    job_type TEXT NOT NULL DEFAULT 'INTERNSHIP',
    source_url TEXT NOT NULL UNIQUE,
    source_name TEXT NOT NULL,
    description TEXT NOT NULL,
    salary_info TEXT,
    application_deadline TEXT,
    match_score INTEGER NOT NULL DEFAULT 0,
    suitability_explanation TEXT,
    missing_qualifications TEXT,
    matching_skills TEXT,
    verification_status TEXT NOT NULL DEFAULT 'NEEDS_REVIEW',
    verification_report TEXT NOT NULL,
    discovered_at TEXT NOT NULL,
    created_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS master_resumes (
    id TEXT PRIMARY KEY,
    version_label TEXT NOT NULL,
    full_name TEXT NOT NULL,
    contact_email TEXT,
    phone TEXT,
    linkedin_url TEXT,
    github_url TEXT,
    summary TEXT NOT NULL,
    education TEXT NOT NULL,
    experience TEXT NOT NULL,
    projects TEXT NOT NULL,
    skills TEXT NOT NULL,
    certifications TEXT NOT NULL,
    ats_score INTEGER NOT NULL DEFAULT 85,
    ats_feedback TEXT NOT NULL,
    raw_text TEXT,
    is_active INTEGER NOT NULL DEFAULT 1,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS tailored_resumes (
    id TEXT PRIMARY KEY,
    job_id TEXT NOT NULL,
    version_label TEXT NOT NULL,
    tailored_summary TEXT NOT NULL,
    tailored_skills TEXT NOT NULL,
    tailored_projects TEXT NOT NULL,
    cover_letter TEXT NOT NULL,
    application_answers TEXT NOT NULL,
    keyword_gap_analysis TEXT NOT NULL,
    changes_made TEXT NOT NULL,
    created_at TEXT NOT NULL,
    FOREIGN KEY (job_id) REFERENCES job_listings (id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS job_applications (
    id TEXT PRIMARY KEY,
    job_id TEXT,
    company TEXT NOT NULL,
    position TEXT NOT NULL,
    job_url TEXT,
    resume_version TEXT,
    status TEXT NOT NULL DEFAULT 'DRAFTED',
    recruiter_name TEXT,
    recruiter_email TEXT,
    interview_stages TEXT NOT NULL DEFAULT '[]',
    application_date TEXT,
    follow_up_date TEXT,
    next_action TEXT,
    notes TEXT,
    approval_id TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    FOREIGN KEY (job_id) REFERENCES job_listings (id) ON DELETE SET NULL,
    FOREIGN KEY (approval_id) REFERENCES approvals (id) ON DELETE SET NULL
);

CREATE TABLE IF NOT EXISTS email_messages (
    id TEXT PRIMARY KEY,
    sender TEXT NOT NULL,
    recipient TEXT NOT NULL,
    subject TEXT NOT NULL,
    body TEXT NOT NULL,
    received_at TEXT NOT NULL,
    is_recruiter INTEGER NOT NULL DEFAULT 0,
    detected_intent TEXT NOT NULL DEFAULT 'GENERAL',
    phishing_risk TEXT NOT NULL DEFAULT 'LOW',
    phishing_flags TEXT NOT NULL DEFAULT '[]',
    extracted_dates TEXT NOT NULL DEFAULT '[]',
    proposed_reply TEXT,
    status TEXT NOT NULL DEFAULT 'UNREAD',
    external_id TEXT UNIQUE,
    created_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS linkedin_interactions (
    id TEXT PRIMARY KEY,
    interaction_type TEXT NOT NULL,
    sender_name TEXT,
    sender_title TEXT,
    company TEXT,
    content TEXT NOT NULL,
    profile_url TEXT,
    external_id TEXT UNIQUE,
    status TEXT NOT NULL DEFAULT 'PENDING',
    created_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS attendance_records (
    id TEXT PRIMARY KEY,
    subject TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'PRESENT',
    date TEXT NOT NULL,
    period INTEGER NOT NULL DEFAULT 1,
    notes TEXT,
    created_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS assignments (
    id TEXT PRIMARY KEY,
    subject TEXT NOT NULL,
    title TEXT NOT NULL,
    description TEXT,
    due_date TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'PENDING',
    marks_obtained REAL,
    max_marks REAL NOT NULL DEFAULT 100.0,
    submitted_at TEXT,
    created_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS learned_memories (
    id TEXT PRIMARY KEY,
    category TEXT NOT NULL,
    key TEXT NOT NULL,
    content TEXT NOT NULL,
    source TEXT NOT NULL DEFAULT 'EXPLICIT_USER_COMMAND',
    confidence_score REAL NOT NULL DEFAULT 1.0,
    is_active INTEGER NOT NULL DEFAULT 1,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS autofill_history (
    id TEXT PRIMARY KEY,
    url TEXT NOT NULL,
    title TEXT NOT NULL,
    platform TEXT NOT NULL,
    total_fields INTEGER NOT NULL,
    filled_count INTEGER NOT NULL,
    fill_percentage REAL NOT NULL,
    security_warnings TEXT NOT NULL DEFAULT '[]',
    created_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS agent_conversations (
    id TEXT PRIMARY KEY,
    session_id TEXT NOT NULL,
    role TEXT NOT NULL,
    content TEXT NOT NULL,
    created_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS rl_policy_arms (
    context_bucket TEXT NOT NULL,
    action_name TEXT NOT NULL,
    alpha REAL NOT NULL DEFAULT 1.0,
    beta REAL NOT NULL DEFAULT 1.0,
    pulls INTEGER NOT NULL DEFAULT 0,
    total_reward REAL NOT NULL DEFAULT 0.0,
    mean_reward REAL NOT NULL DEFAULT 0.0,
    ema_q REAL NOT NULL DEFAULT 0.0,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (context_bucket, action_name)
);

CREATE TABLE IF NOT EXISTS rl_episodes (
    id TEXT PRIMARY KEY,
    session_id TEXT NOT NULL,
    platform TEXT NOT NULL,
    context_bucket TEXT NOT NULL,
    action_name TEXT NOT NULL,
    model_used TEXT NOT NULL DEFAULT '',
    used_tools INTEGER NOT NULL DEFAULT 0,
    prompt_text TEXT NOT NULL,
    response_text TEXT NOT NULL,
    reward REAL NOT NULL DEFAULT 0.0,
    reward_source TEXT NOT NULL DEFAULT 'EXECUTION',
    advantage REAL NOT NULL DEFAULT 0.0,
    created_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS rl_memory_scores (
    memory_id TEXT PRIMARY KEY,
    pulls INTEGER NOT NULL DEFAULT 0,
    positive_rewards REAL NOT NULL DEFAULT 0.0,
    negative_rewards REAL NOT NULL DEFAULT 0.0,
    q_score REAL NOT NULL DEFAULT 0.5,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS agent_handoffs (
    id TEXT PRIMARY KEY,
    workflow_id TEXT NOT NULL,
    from_agent TEXT NOT NULL,
    to_agent TEXT NOT NULL,
    reason TEXT NOT NULL,
    task_summary TEXT NOT NULL,
    result_preview TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'COMPLETED',
    elapsed_ms REAL NOT NULL DEFAULT 0.0,
    created_at TEXT NOT NULL
);

-- Persistent Conversations & 3-Tier Memory Architecture
CREATE TABLE IF NOT EXISTS conversations (
    id TEXT PRIMARY KEY,
    user_id TEXT NOT NULL,
    title TEXT NOT NULL DEFAULT 'New conversation',
    platform TEXT NOT NULL DEFAULT 'web',
    is_archived INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_conversations_user_updated
    ON conversations (user_id, is_archived, updated_at DESC);

CREATE TABLE IF NOT EXISTS core_memories (
    id TEXT PRIMARY KEY,
    user_id TEXT NOT NULL,
    key TEXT NOT NULL,
    value TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    UNIQUE (user_id, key)
);
CREATE INDEX IF NOT EXISTS idx_core_memories_user ON core_memories (user_id);

CREATE TABLE IF NOT EXISTS episodic_memories (
    id TEXT PRIMARY KEY,
    user_id TEXT NOT NULL,
    fact TEXT NOT NULL,
    category TEXT NOT NULL CHECK (category IN ('preference', 'fact', 'rule', 'task_outcome')),
    importance INTEGER NOT NULL DEFAULT 3 CHECK (importance BETWEEN 1 AND 5),
    embedding TEXT NOT NULL,
    embedding_version INTEGER NOT NULL DEFAULT 1,
    source_session_id TEXT,
    source_message_id INTEGER,
    confidence REAL NOT NULL DEFAULT 0.85,
    access_count INTEGER NOT NULL DEFAULT 0,
    last_accessed_at TEXT,
    tags TEXT NOT NULL DEFAULT '[]',
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_episodic_user_updated ON episodic_memories (user_id, updated_at DESC);
CREATE INDEX IF NOT EXISTS idx_episodic_user_category ON episodic_memories (user_id, category);
CREATE INDEX IF NOT EXISTS idx_episodic_importance ON episodic_memories (user_id, importance DESC, access_count DESC);

CREATE TABLE IF NOT EXISTS memory_relations (
    id TEXT PRIMARY KEY,
    user_id TEXT NOT NULL,
    source_id TEXT NOT NULL,
    target_id TEXT NOT NULL,
    relation_type TEXT NOT NULL CHECK (relation_type IN ('parent', 'cousin', 'supersedes', 'depends_on')),
    detail TEXT NOT NULL DEFAULT '',
    weight REAL NOT NULL DEFAULT 0.5,
    created_at TEXT NOT NULL,
    UNIQUE (user_id, source_id, target_id, relation_type)
);
CREATE INDEX IF NOT EXISTS idx_mem_rel_source ON memory_relations (user_id, source_id);
CREATE INDEX IF NOT EXISTS idx_mem_rel_target ON memory_relations (user_id, target_id);

CREATE TABLE IF NOT EXISTS session_summaries (
    session_id TEXT NOT NULL,
    user_id TEXT NOT NULL,
    summary TEXT NOT NULL DEFAULT '',
    last_summarized_msg_id INTEGER NOT NULL DEFAULT 0,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (user_id, session_id)
);
CREATE INDEX IF NOT EXISTS idx_session_summaries_user_updated
    ON session_summaries (user_id, updated_at DESC);

CREATE TABLE IF NOT EXISTS session_turns (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    message_uid TEXT,
    session_id TEXT NOT NULL,
    user_id TEXT NOT NULL,
    role TEXT NOT NULL CHECK (role IN ('user', 'assistant', 'system')),
    content TEXT NOT NULL,
    client_message_id TEXT,
    status TEXT NOT NULL DEFAULT 'completed' CHECK (status IN ('pending', 'completed', 'failed', 'interrupted')),
    created_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_session_turns_lookup ON session_turns (user_id, session_id, id DESC);

-- V3 Sync Deletion Tombstones (prevents backups from resurrecting deleted chats/memories)
CREATE TABLE IF NOT EXISTS sync_tombstones (
    entity_type TEXT NOT NULL,
    entity_id TEXT NOT NULL,
    user_id TEXT NOT NULL,
    deleted_at TEXT NOT NULL,
    PRIMARY KEY (entity_type, entity_id, user_id)
);
CREATE INDEX IF NOT EXISTS idx_tombstones_user_deleted ON sync_tombstones (user_id, deleted_at DESC);

-- V3 Working Task State (resolves "yes", "do it", "second option", open goals per chat)
CREATE TABLE IF NOT EXISTS task_state (
    user_id TEXT NOT NULL,
    conversation_id TEXT NOT NULL,
    pending_question TEXT NOT NULL DEFAULT '',
    options_json TEXT NOT NULL DEFAULT '[]',
    selected_option TEXT NOT NULL DEFAULT '',
    next_step TEXT NOT NULL DEFAULT '',
    status TEXT NOT NULL DEFAULT 'idle',
    updated_at TEXT NOT NULL,
    PRIMARY KEY (user_id, conversation_id)
);

-- V3 Durable Background Memory Extraction Queue (retry + dead-letter + idempotency)
CREATE TABLE IF NOT EXISTS memory_jobs (
    id TEXT PRIMARY KEY,
    user_id TEXT NOT NULL,
    session_id TEXT NOT NULL,
    user_msg_id INTEGER NOT NULL DEFAULT 0,
    idempotency_key TEXT NOT NULL UNIQUE,
    user_message TEXT NOT NULL,
    assistant_message TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'pending' CHECK (status IN ('pending', 'processing', 'done', 'dead_letter')),
    attempts INTEGER NOT NULL DEFAULT 0,
    max_attempts INTEGER NOT NULL DEFAULT 3,
    last_error TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_memory_jobs_status ON memory_jobs (status, created_at ASC);

-- V3 Exact Turn-Level RL Feedback Deduplication Log
CREATE TABLE IF NOT EXISTS feedback_events (
    id TEXT PRIMARY KEY,
    user_id TEXT NOT NULL,
    session_id TEXT NOT NULL,
    turn_id INTEGER NOT NULL,
    source_message_id INTEGER NOT NULL DEFAULT 0,
    idempotency_key TEXT NOT NULL UNIQUE,
    reward REAL NOT NULL,
    feedback_kind TEXT NOT NULL,
    note TEXT NOT NULL DEFAULT '',
    created_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_feedback_events_turn ON feedback_events (user_id, session_id, turn_id);

-- V3 SQLite FTS5 BM25 Full-Text Retrieval Indexes
CREATE VIRTUAL TABLE IF NOT EXISTS episodic_memories_fts
    USING fts5(id UNINDEXED, user_id UNINDEXED, fact, category, tags);
CREATE VIRTUAL TABLE IF NOT EXISTS session_turns_fts
    USING fts5(turn_id UNINDEXED, session_id UNINDEXED, user_id UNINDEXED, role UNINDEXED, content);

-- EmailAI Verification Local Vector Store
CREATE TABLE IF NOT EXISTS verification_vectors (
    id TEXT PRIMARY KEY,
    doc_name TEXT NOT NULL,
    doc_type TEXT NOT NULL,
    content_hash TEXT NOT NULL,
    chunk_text TEXT NOT NULL,
    metadata_json TEXT NOT NULL DEFAULT '{}',
    embedding_json TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_verif_hash ON verification_vectors (content_hash);

-- ==========================================================
-- AGENTIC RPA PLATFORM TABLES
-- ==========================================================
CREATE TABLE IF NOT EXISTS rpa_tasks (
    id TEXT PRIMARY KEY,
    user_id TEXT NOT NULL DEFAULT 'default',
    goal TEXT NOT NULL,
    state TEXT NOT NULL,
    priority TEXT NOT NULL DEFAULT 'P2_HIGH',
    workflow_id TEXT,
    plan_json TEXT NOT NULL DEFAULT '[]',
    current_step_idx INTEGER NOT NULL DEFAULT 0,
    error_message TEXT,
    result_json TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    started_at TEXT,
    completed_at TEXT
);
CREATE INDEX IF NOT EXISTS idx_rpa_tasks_state ON rpa_tasks (state, updated_at DESC);
CREATE INDEX IF NOT EXISTS idx_rpa_tasks_user ON rpa_tasks (user_id, created_at DESC);

CREATE TABLE IF NOT EXISTS rpa_execution_steps (
    id TEXT PRIMARY KEY,
    task_id TEXT NOT NULL,
    step_index INTEGER NOT NULL,
    name TEXT NOT NULL,
    tool_name TEXT NOT NULL,
    depends_on_json TEXT NOT NULL DEFAULT '[]',
    input_json TEXT NOT NULL DEFAULT '{}',
    output_json TEXT,
    state TEXT NOT NULL DEFAULT 'PENDING',
    retry_count INTEGER NOT NULL DEFAULT 0,
    max_retries INTEGER NOT NULL DEFAULT 1,
    timeout_sec INTEGER NOT NULL DEFAULT 45,
    requires_approval INTEGER NOT NULL DEFAULT 0,
    approval_id TEXT,
    checkpoint_json TEXT,
    started_at TEXT,
    completed_at TEXT,
    error_message TEXT,
    FOREIGN KEY (task_id) REFERENCES rpa_tasks (id) ON DELETE CASCADE
);
CREATE INDEX IF NOT EXISTS idx_rpa_steps_task ON rpa_execution_steps (task_id, step_index);

CREATE TABLE IF NOT EXISTS rpa_workflows (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL UNIQUE,
    description TEXT NOT NULL DEFAULT '',
    definition_json TEXT NOT NULL,
    is_template INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS rpa_scheduled_workflows (
    id TEXT PRIMARY KEY,
    workflow_id TEXT NOT NULL,
    name TEXT NOT NULL,
    cron_expr TEXT,
    interval_seconds INTEGER NOT NULL DEFAULT 3600,
    enabled INTEGER NOT NULL DEFAULT 1,
    next_run_at TEXT NOT NULL,
    last_run_at TEXT,
    last_task_id TEXT,
    created_at TEXT NOT NULL,
    FOREIGN KEY (workflow_id) REFERENCES rpa_workflows (id) ON DELETE CASCADE
);
CREATE INDEX IF NOT EXISTS idx_rpa_sched_next ON rpa_scheduled_workflows (enabled, next_run_at);

CREATE TABLE IF NOT EXISTS rpa_browser_sessions (
    id TEXT PRIMARY KEY,
    task_id TEXT,
    status TEXT NOT NULL DEFAULT 'IDLE',
    current_url TEXT NOT NULL DEFAULT '',
    page_title TEXT NOT NULL DEFAULT '',
    tabs_json TEXT NOT NULL DEFAULT '[]',
    last_screenshot_path TEXT,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS rpa_mcp_connections (
    id TEXT PRIMARY KEY,
    server_name TEXT NOT NULL UNIQUE,
    transport TEXT NOT NULL,
    endpoint TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'UNKNOWN',
    tools_json TEXT NOT NULL DEFAULT '[]',
    last_checked_at TEXT NOT NULL,
    last_error TEXT
);

CREATE TABLE IF NOT EXISTS rpa_tool_policies (
    tool_name TEXT PRIMARY KEY,
    risk_level TEXT NOT NULL DEFAULT 'LOW',
    requires_approval INTEGER NOT NULL DEFAULT 0,
    allowed_in_autonomous INTEGER NOT NULL DEFAULT 1,
    rate_limit_per_min INTEGER NOT NULL DEFAULT 60,
    updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS rpa_credentials_vault (
    id TEXT PRIMARY KEY,
    provider TEXT NOT NULL,
    account_label TEXT NOT NULL,
    encrypted_blob TEXT NOT NULL,
    expires_at TEXT,
    updated_at TEXT NOT NULL,
    UNIQUE (provider, account_label)
);

CREATE TABLE IF NOT EXISTS agent_interactions (
    id TEXT PRIMARY KEY,
    session_id TEXT NOT NULL,
    platform TEXT NOT NULL,
    user_message TEXT NOT NULL,
    assistant_response TEXT NOT NULL,
    tools_invoked TEXT NOT NULL DEFAULT '[]',
    created_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_agent_interactions_session
    ON agent_interactions (session_id, created_at DESC);
"#;

fn table_exists(conn: &Connection, table: &str) -> bool {
    conn.query_row(
        "SELECT 1 FROM sqlite_master WHERE type IN ('table', 'view') AND name = ?1 LIMIT 1;",
        params![table],
        |_| Ok(true),
    )
    .optional()
    .ok()
    .flatten()
    .unwrap_or(false)
}

fn column_exists(conn: &Connection, table: &str, col: &str) -> bool {
    let mut stmt = match conn.prepare(&format!("PRAGMA table_info({});", table)) {
        Ok(s) => s,
        Err(_) => return false,
    };
    let rows = stmt.query_map([], |r| r.get::<_, String>(1));
    if let Ok(iter) = rows {
        for name in iter.flatten() {
            if name == col {
                return true;
            }
        }
    }
    false
}

/// Safe idempotent schema migrations for existing SQLite databases (preserves all rows & WAL).
fn run_migrations(conn: &Connection) -> rusqlite::Result<()> {
    if !column_exists(conn, "session_turns", "client_message_id") {
        conn.execute("ALTER TABLE session_turns ADD COLUMN client_message_id TEXT;", [])?;
    }
    if !column_exists(conn, "session_turns", "status") {
        conn.execute(
            "ALTER TABLE session_turns ADD COLUMN status TEXT NOT NULL DEFAULT 'completed';",
            [],
        )?;
    }
    if !column_exists(conn, "session_turns", "message_uid") {
        conn.execute("ALTER TABLE session_turns ADD COLUMN message_uid TEXT;", [])?;
    }
    if !column_exists(conn, "episodic_memories", "access_count") {
        conn.execute(
            "ALTER TABLE episodic_memories ADD COLUMN access_count INTEGER NOT NULL DEFAULT 0;",
            [],
        )?;
    }
    if !column_exists(conn, "episodic_memories", "last_accessed_at") {
        conn.execute(
            "ALTER TABLE episodic_memories ADD COLUMN last_accessed_at TEXT;",
            [],
        )?;
    }
    if !column_exists(conn, "episodic_memories", "tags") {
        conn.execute(
            "ALTER TABLE episodic_memories ADD COLUMN tags TEXT NOT NULL DEFAULT '[]';",
            [],
        )?;
    }
    if !column_exists(conn, "episodic_memories", "embedding_version") {
        conn.execute(
            "ALTER TABLE episodic_memories ADD COLUMN embedding_version INTEGER NOT NULL DEFAULT 1;",
            [],
        )?;
    }
    if !column_exists(conn, "episodic_memories", "source_message_id") {
        conn.execute(
            "ALTER TABLE episodic_memories ADD COLUMN source_message_id INTEGER;",
            [],
        )?;
    }
    if !column_exists(conn, "episodic_memories", "confidence") {
        conn.execute(
            "ALTER TABLE episodic_memories ADD COLUMN confidence REAL NOT NULL DEFAULT 0.85;",
            [],
        )?;
    }
    conn.execute_batch(
        "CREATE UNIQUE INDEX IF NOT EXISTS idx_session_turns_dedup
            ON session_turns (user_id, session_id, role, client_message_id)
            WHERE client_message_id IS NOT NULL;
         CREATE UNIQUE INDEX IF NOT EXISTS idx_session_turns_msg_uid
            ON session_turns (message_uid)
            WHERE message_uid IS NOT NULL;
         UPDATE session_turns
            SET message_uid = 'legacy_' || id || '_' || hex(randomblob(6))
            WHERE message_uid IS NULL OR TRIM(message_uid) = '';
         CREATE INDEX IF NOT EXISTS idx_session_turns_asc
            ON session_turns (user_id, session_id, id ASC);
         CREATE INDEX IF NOT EXISTS idx_episodic_importance
            ON episodic_memories (user_id, importance DESC, access_count DESC);
         CREATE INDEX IF NOT EXISTS idx_mem_rel_source
            ON memory_relations (user_id, source_id);
         CREATE INDEX IF NOT EXISTS idx_mem_rel_target
            ON memory_relations (user_id, target_id);
         INSERT OR IGNORE INTO conversations (id, user_id, title, platform, is_archived, created_at, updated_at)
            SELECT session_id, user_id, 'Restored conversation', 'restored', 0, MIN(created_at), MAX(created_at)
            FROM session_turns
            GROUP BY user_id, session_id;
         -- Keep FTS5 BM25 indexes synchronized automatically
         CREATE TRIGGER IF NOT EXISTS trg_epi_fts_ai AFTER INSERT ON episodic_memories BEGIN
             INSERT INTO episodic_memories_fts (id, user_id, fact, category, tags)
             VALUES (NEW.id, NEW.user_id, NEW.fact, NEW.category, COALESCE(NEW.tags, ''));
         END;
         CREATE TRIGGER IF NOT EXISTS trg_epi_fts_ad AFTER DELETE ON episodic_memories BEGIN
             DELETE FROM episodic_memories_fts WHERE id = OLD.id;
         END;
         CREATE TRIGGER IF NOT EXISTS trg_epi_fts_au AFTER UPDATE ON episodic_memories BEGIN
             DELETE FROM episodic_memories_fts WHERE id = OLD.id;
             INSERT INTO episodic_memories_fts (id, user_id, fact, category, tags)
             VALUES (NEW.id, NEW.user_id, NEW.fact, NEW.category, COALESCE(NEW.tags, ''));
         END;
         CREATE TRIGGER IF NOT EXISTS trg_turns_fts_ai AFTER INSERT ON session_turns BEGIN
             INSERT INTO session_turns_fts (turn_id, session_id, user_id, role, content)
             VALUES (NEW.id, NEW.session_id, NEW.user_id, NEW.role, NEW.content);
         END;
         CREATE TRIGGER IF NOT EXISTS trg_turns_fts_ad AFTER DELETE ON session_turns BEGIN
             DELETE FROM session_turns_fts WHERE turn_id = OLD.id;
         END;
         CREATE TRIGGER IF NOT EXISTS trg_turns_fts_au AFTER UPDATE ON session_turns BEGIN
             DELETE FROM session_turns_fts WHERE turn_id = OLD.id;
             INSERT INTO session_turns_fts (turn_id, session_id, user_id, role, content)
             VALUES (NEW.id, NEW.session_id, NEW.user_id, NEW.role, NEW.content);
         END;",
    )?;
    // Backfill FTS5 once when empty and source tables contain existing rows
    let epi_fts_cnt: i64 = conn
        .query_row("SELECT COUNT(*) FROM episodic_memories_fts;", [], |r| r.get(0))
        .unwrap_or(0);
    if epi_fts_cnt == 0 {
        let _ = conn.execute(
            "INSERT INTO episodic_memories_fts (id, user_id, fact, category, tags)
             SELECT id, user_id, fact, category, COALESCE(tags, '') FROM episodic_memories;",
            [],
        );
    }
    let turns_fts_cnt: i64 = conn
        .query_row("SELECT COUNT(*) FROM session_turns_fts;", [], |r| r.get(0))
        .unwrap_or(0);
    if turns_fts_cnt == 0 {
        let _ = conn.execute(
            "INSERT INTO session_turns_fts (turn_id, session_id, user_id, role, content)
             SELECT id, session_id, user_id, role, content FROM session_turns;",
            [],
        );
    }
    Ok(())
}

fn seed_defaults(conn: &Connection, autonomy_mode: &str) -> rusqlite::Result<()> {
    let now_iso = Utc::now().to_rfc3339();

    let has_profile: i64 = conn.query_row("SELECT COUNT(*) FROM user_profile WHERE id = 1;", [], |r| r.get(0))?;
    if has_profile == 0 {
        conn.execute(
            "INSERT INTO user_profile (id, full_name, education, college, expected_graduation, technical_interests, career_objectives, operating_environment, existing_skills, budget_preference, timezone, updated_at)
             VALUES (1, ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11);",
            params![
                "Mohil",
                "B.Tech Computer Science with Artificial Intelligence",
                "Mar Baselios Christian College of Engineering & Technology, Kuttikkanam",
                "2027",
                json!(["Artificial Intelligence", "Machine Learning", "Rust", "Python", "Drone Systems", "Agentic RPA"]).to_string(),
                json!(["internships", "graduate roles", "entry-level software positions", "AI/ML opportunities", "relevant remote work"]).to_string(),
                "Windows laptop",
                json!(["Rust", "Python", "JavaScript", "Git", "GitHub", "Node.js", "SQLite", "FastAPI/Axum"]).to_string(),
                "free or low-cost tools",
                "Asia/Kolkata",
                now_iso
            ],
        )?;
        conn.execute(
            "INSERT INTO audit_logs (id, action_type, target_entity, details, mode, status, created_at)
             VALUES (?1, 'SYSTEM_INIT', 'database', ?2, ?3, 'SUCCESS', ?4);",
            params![
                Uuid::new_v4().to_string(),
                json!({"message": "Rust SQLite WAL database and user profile initialized"}).to_string(),
                autonomy_mode,
                now_iso
            ],
        )?;
    }

    let has_resume: i64 = conn.query_row("SELECT COUNT(*) FROM master_resumes WHERE is_active = 1;", [], |r| r.get(0))?;
    if has_resume == 0 {
        conn.execute(
            "INSERT INTO master_resumes (id, version_label, full_name, contact_email, phone, linkedin_url, github_url, summary, education, experience, projects, skills, certifications, ats_score, ats_feedback, raw_text, is_active, updated_at)
             VALUES (?1, 'v1.0-master', 'Mohil', 'mohil@example.com', '+91-XXXXXXXXXX', 'https://linkedin.com/in/mohil', 'https://github.com/mohil', ?2, ?3, '[]', ?4, ?5, '[]', 88, ?6, 'Mohil - B.Tech AI Resume', 1, ?7);",
            params![
                Uuid::new_v4().to_string(),
                "Undergraduate AI & Computer Science Engineer (B.Tech '27) passionate about Artificial Intelligence, Machine Learning, autonomous drone systems, Rust systems programming, and Agentic RPA workflows.",
                json!([{
                    "degree": "B.Tech in Computer Science with Artificial Intelligence",
                    "institution": "Mar Baselios Christian College of Engineering & Technology, Kuttikkanam",
                    "expected_graduation": "2027",
                    "coursework": ["Artificial Intelligence", "Machine Learning", "Data Structures", "Database Management"]
                }]).to_string(),
                json!([
                    {
                        "title": "Autonomous Drone Systems & ML Telemetry",
                        "technologies": ["Python", "Machine Learning", "Drone Systems", "Computer Vision"],
                        "highlights": [
                            "Engineered drone telemetry processing pipelines and real-time navigation heuristics.",
                            "Explored AI/ML model integration for edge inference and aerial vision tasks."
                        ]
                    },
                    {
                        "title": "Meiyon Agentic AI & Pure-Rust RPA Platform",
                        "technologies": ["Rust", "Axum", "Tokio", "SQLite WAL", "Chromium CDP", "MCP"],
                        "highlights": [
                            "Architected high-speed pure-Rust agentic assistant managing career matching, fraud detection, and DAG RPA execution.",
                            "Implemented human-in-the-loop approval gates, AES-256-GCM credential vault, and 3-tier persistent memory."
                        ]
                    }
                ]).to_string(),
                json!(["Rust", "Python", "Artificial Intelligence", "Machine Learning", "JavaScript", "Git", "SQLite", "Drone Systems", "REST APIs", "Agentic Systems"]).to_string(),
                json!([
                    "Strong technical profile for AI/ML and software internships.",
                    "Factual integrity preserved: clearly distinguishes undergraduate projects from commercial employment.",
                    "ATS-friendly clean structure."
                ]).to_string(),
                now_iso
            ],
        )?;
    }

    let has_mem: i64 = conn.query_row("SELECT COUNT(*) FROM learned_memories WHERE is_active = 1;", [], |r| r.get(0))?;
    if has_mem == 0 {
        let defaults = [
            ("COMMUNICATION_STYLE", "human_friendly_tone", "Speak warmly, naturally, and concisely like a trusted partner. Avoid corporate filler."),
            ("PREFERENCE", "identity_and_passion", "Address Mohil warmly. B.Tech CSE (AI) student ('27) at MBCCET focused on autonomous drone systems, AI/ML, and Rust systems."),
        ];
        for (cat, k, c) in defaults {
            conn.execute(
                "INSERT INTO learned_memories (id, category, key, content, source, confidence_score, is_active, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, 'EXPLICIT_USER_COMMAND', 1.0, 1, ?5, ?5);",
                params![Uuid::new_v4().to_string(), cat, k, c, now_iso],
            )?;
        }
    }

    // Baseline Tool Security Policies
    let policies = [
        ("gmail_search", "LOW", 0, 1, 60),
        ("gmail_placement_scan", "LOW", 0, 1, 30),
        ("gmail_draft_reply", "LOW", 0, 1, 30),
        ("send_email", "HIGH", 1, 0, 10),
        ("linkedin_discover_jobs", "LOW", 0, 1, 30),
        ("linkedin_match_profile", "LOW", 0, 1, 30),
        ("publish_linkedin_post", "HIGH", 1, 0, 10),
        ("submit_application", "CRITICAL", 1, 0, 5),
        ("browser_navigate", "LOW", 0, 1, 40),
        ("browser_inspect", "LOW", 0, 1, 60),
        ("browser_screenshot", "LOW", 0, 1, 40),
        ("browser_autofill_stage", "MEDIUM", 0, 1, 20),
        ("browser_submit", "HIGH", 1, 0, 10),
        ("file_organize", "MEDIUM", 0, 1, 30),
        ("file_pdf_summary", "LOW", 0, 1, 30),
        ("file_delete", "CRITICAL", 1, 0, 10),
        ("desktop_launch_app", "HIGH", 1, 0, 10),
        ("desktop_type", "HIGH", 1, 0, 20),
        ("desktop_click", "HIGH", 1, 0, 20),
        ("search_jobs", "LOW", 0, 1, 40),
        ("prepare_application_drafts", "LOW", 0, 1, 20),
    ];
    for (tool, risk, req_appr, allow_auto, rpm) in policies {
        conn.execute(
            "INSERT OR IGNORE INTO rpa_tool_policies (tool_name, risk_level, requires_approval, allowed_in_autonomous, rate_limit_per_min, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6);",
            params![tool, risk, req_appr, allow_auto, rpm, now_iso],
        )?;
    }

    // Default Reusable RPA Workflow Templates
    let templates = [
        (
            "tpl_ai_ml_job_pipeline",
            "AI/ML Job Discovery + Gmail Placement + Application Draft Pipeline",
            "Discovers fresher AI/ML jobs, checks Gmail for placement emails, matches resume, and prepares HITL-gated email drafts.",
            json!([
                {"step_index": 0, "name": "Search AI/ML Fresher Opportunities", "tool_name": "search_jobs", "depends_on": [], "input": {"query": "AI ML intern fresher India"}, "requires_approval": false},
                {"step_index": 1, "name": "Scan Gmail Inbox for Placement Alerts", "tool_name": "gmail_placement_scan", "depends_on": [], "input": {"limit": 15}, "requires_approval": false},
                {"step_index": 2, "name": "Prepare Tailored Application & Email Drafts", "tool_name": "prepare_application_drafts", "depends_on": [0, 1], "input": {}, "requires_approval": false},
                {"step_index": 3, "name": "Send Staged Application Email (HITL Gate)", "tool_name": "send_email", "depends_on": [2], "input": {}, "requires_approval": true}
            ]),
        ),
        (
            "tpl_gmail_triage_summary",
            "Daily Gmail Placement & Security Triage",
            "Fetches Gmail messages, flags phishing/injection risks via JEV, extracts company & interview dates, and summarizes.",
            json!([
                {"step_index": 0, "name": "Fetch & Triage Gmail Messages", "tool_name": "gmail_placement_scan", "depends_on": [], "input": {"limit": 20}, "requires_approval": false},
                {"step_index": 1, "name": "Create Executive Summary File", "tool_name": "file_organize", "depends_on": [0], "input": {"action": "write_report", "name": "gmail_placement_summary.md"}, "requires_approval": false}
            ]),
        ),
        (
            "tpl_workspace_file_summary",
            "Workspace File Organization & PDF Summary",
            "Organizes RPA workspace outputs cleanly and summarizes academic/report PDFs.",
            json!([
                {"step_index": 0, "name": "Organize Workspace Files", "tool_name": "file_organize", "depends_on": [], "input": {"action": "list_and_tidy"}, "requires_approval": false},
                {"step_index": 1, "name": "Summarize Workspace PDFs", "tool_name": "file_pdf_summary", "depends_on": [0], "input": {}, "requires_approval": false}
            ]),
        ),
    ];
    for (id, name, desc, def_json) in templates {
        conn.execute(
            "INSERT OR IGNORE INTO rpa_workflows (id, name, description, definition_json, is_template, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, 1, ?5, ?5);",
            params![id, name, desc, def_json.to_string(), now_iso],
        )?;
    }

    Ok(())
}
