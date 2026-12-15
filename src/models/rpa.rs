//! Agentic RPA domain models: 11-state lifecycle, DAG workflows, browser/desktop sessions, security & scheduler.

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum TaskState {
    Created,
    Planning,
    Validating,
    WaitingForApproval,
    Queued,
    Running,
    Paused,
    Completed,
    Failed,
    Cancelled,
}

impl TaskState {
    pub fn as_str(&self) -> &'static str {
        match self {
            TaskState::Created => "CREATED",
            TaskState::Planning => "PLANNING",
            TaskState::Validating => "VALIDATING",
            TaskState::WaitingForApproval => "WAITING_FOR_APPROVAL",
            TaskState::Queued => "QUEUED",
            TaskState::Running => "RUNNING",
            TaskState::Paused => "PAUSED",
            TaskState::Completed => "COMPLETED",
            TaskState::Failed => "FAILED",
            TaskState::Cancelled => "CANCELLED",
        }
    }

    pub fn from_str_lossy(s: &str) -> Self {
        match s.trim().to_uppercase().as_str() {
            "CREATED" => TaskState::Created,
            "PLANNING" => TaskState::Planning,
            "VALIDATING" => TaskState::Validating,
            "WAITING_FOR_APPROVAL" => TaskState::WaitingForApproval,
            "QUEUED" => TaskState::Queued,
            "RUNNING" => TaskState::Running,
            "PAUSED" => TaskState::Paused,
            "COMPLETED" => TaskState::Completed,
            "FAILED" => TaskState::Failed,
            "CANCELLED" => TaskState::Cancelled,
            _ => TaskState::Created,
        }
    }

    pub fn is_terminal(&self) -> bool {
        matches!(self, TaskState::Completed | TaskState::Failed | TaskState::Cancelled)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RpaStepSpec {
    pub step_index: i64,
    pub name: String,
    pub tool_name: String,
    #[serde(default)]
    pub depends_on: Vec<i64>,
    #[serde(default)]
    pub input: Value,
    #[serde(default)]
    pub condition_key: Option<String>,
    #[serde(default)]
    pub max_retries: i64,
    #[serde(default = "default_timeout_sec")]
    pub timeout_sec: i64,
    #[serde(default)]
    pub requires_approval: bool,
}
fn default_timeout_sec() -> i64 { 45 }

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RpaExecutionStep {
    pub id: String,
    pub task_id: String,
    pub step_index: i64,
    pub name: String,
    pub tool_name: String,
    pub depends_on: Vec<i64>,
    pub input: Value,
    pub output: Option<Value>,
    pub state: String,
    pub retry_count: i64,
    pub max_retries: i64,
    pub timeout_sec: i64,
    pub requires_approval: bool,
    pub approval_id: Option<String>,
    pub checkpoint: Option<Value>,
    pub started_at: Option<String>,
    pub completed_at: Option<String>,
    pub error_message: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RpaTask {
    pub id: String,
    pub user_id: String,
    pub goal: String,
    pub state: TaskState,
    pub priority: String,
    pub workflow_id: Option<String>,
    pub plan: Vec<RpaStepSpec>,
    pub current_step_idx: i64,
    pub error_message: Option<String>,
    pub result: Option<Value>,
    pub created_at: String,
    pub updated_at: String,
    pub started_at: Option<String>,
    pub completed_at: Option<String>,
    #[serde(default)]
    pub steps: Vec<RpaExecutionStep>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct CreateRpaTaskRequest {
    pub goal: String,
    #[serde(default = "default_uid")]
    pub user_id: String,
    #[serde(default = "default_prio")]
    pub priority: String,
    pub workflow_id: Option<String>,
    #[serde(default)]
    pub steps: Option<Vec<RpaStepSpec>>,
    #[serde(default)]
    pub auto_execute: bool,
}
fn default_uid() -> String { "default".to_string() }
fn default_prio() -> String { "P2_HIGH".to_string() }

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RpaWorkflow {
    pub id: String,
    pub name: String,
    pub description: String,
    pub steps: Vec<RpaStepSpec>,
    pub is_template: bool,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct UpsertWorkflowRequest {
    pub name: String,
    #[serde(default)]
    pub description: String,
    pub steps: Vec<RpaStepSpec>,
    #[serde(default)]
    pub is_template: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RpaScheduledWorkflow {
    pub id: String,
    pub workflow_id: String,
    pub name: String,
    pub cron_expr: Option<String>,
    pub interval_seconds: i64,
    pub enabled: bool,
    pub next_run_at: String,
    pub last_run_at: Option<String>,
    pub last_task_id: Option<String>,
    pub created_at: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct CreateScheduleRequest {
    pub workflow_id: String,
    pub name: String,
    pub cron_expr: Option<String>,
    #[serde(default = "default_interval")]
    pub interval_seconds: i64,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
}
fn default_interval() -> i64 { 3600 }
fn default_enabled() -> bool { true }

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RpaBrowserSession {
    pub id: String,
    pub task_id: Option<String>,
    pub status: String,
    pub current_url: String,
    pub page_title: String,
    pub tabs: Vec<Value>,
    pub last_screenshot_path: Option<String>,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RpaMcpConnection {
    pub id: String,
    pub server_name: String,
    pub transport: String,
    pub endpoint: String,
    pub status: String,
    pub tools: Vec<String>,
    pub last_checked_at: String,
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RpaToolPolicy {
    pub tool_name: String,
    pub risk_level: String,
    pub requires_approval: bool,
    pub allowed_in_autonomous: bool,
    pub rate_limit_per_min: i64,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RpaEvent {
    pub event_type: String,
    pub task_id: Option<String>,
    pub state: Option<String>,
    pub message: String,
    pub payload: Value,
    pub timestamp: String,
}
