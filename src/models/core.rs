//! Core domain models (1:1 Rust equivalents of legacy Python Pydantic schemas).

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserProfile {
    pub id: i64,
    pub full_name: String,
    pub education: String,
    pub college: String,
    pub expected_graduation: String,
    pub technical_interests: Vec<String>,
    pub career_objectives: Vec<String>,
    pub operating_environment: String,
    pub existing_skills: Vec<String>,
    pub budget_preference: String,
    pub timezone: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct UserProfileUpdate {
    pub full_name: Option<String>,
    pub education: Option<String>,
    pub college: Option<String>,
    pub expected_graduation: Option<String>,
    pub technical_interests: Option<Vec<String>>,
    pub career_objectives: Option<Vec<String>>,
    pub operating_environment: Option<String>,
    pub existing_skills: Option<Vec<String>>,
    pub budget_preference: Option<String>,
    pub timezone: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReminderResponse {
    pub id: String,
    pub task_id: String,
    pub remind_at: String,
    pub status: String,
    pub channel: String,
    pub delivery_message: Option<String>,
    pub delivery_timestamp: Option<String>,
    pub snooze_count: i64,
    pub created_at: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ReminderCreate {
    pub task_id: String,
    pub remind_at: String,
    #[serde(default = "default_channel")]
    pub channel: String,
    pub delivery_message: Option<String>,
}
fn default_channel() -> String { "DASHBOARD".to_string() }

#[derive(Debug, Clone, Deserialize)]
pub struct ReminderSnooze {
    #[serde(default = "default_snooze_min")]
    pub snooze_minutes: i64,
}
fn default_snooze_min() -> i64 { 15 }

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskResponse {
    pub id: String,
    pub title: String,
    pub description: Option<String>,
    pub due_date: Option<String>,
    pub priority: String,
    pub status: String,
    pub category: String,
    pub source: String,
    pub related_entity_type: Option<String>,
    pub related_entity_id: Option<String>,
    pub recurrence: Option<String>,
    pub is_confirmed: bool,
    pub created_at: String,
    pub updated_at: String,
    pub completed_at: Option<String>,
    #[serde(default)]
    pub reminders: Vec<ReminderResponse>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct TaskCreate {
    pub title: String,
    pub description: Option<String>,
    pub due_date: Option<String>,
    #[serde(default = "default_priority")]
    pub priority: String,
    #[serde(default = "default_category")]
    pub category: String,
    #[serde(default = "default_source")]
    pub source: String,
    pub related_entity_type: Option<String>,
    pub related_entity_id: Option<String>,
    pub recurrence: Option<String>,
    #[serde(default = "default_true")]
    pub is_confirmed: bool,
    pub reminder_minutes_before: Option<i64>,
}
fn default_priority() -> String { "P3_MEDIUM".to_string() }
fn default_category() -> String { "PERSONAL".to_string() }
fn default_source() -> String { "MANUAL".to_string() }
fn default_true() -> bool { true }

#[derive(Debug, Clone, Deserialize)]
pub struct TaskUpdate {
    pub title: Option<String>,
    pub description: Option<String>,
    pub due_date: Option<String>,
    pub priority: Option<String>,
    pub status: Option<String>,
    pub category: Option<String>,
    pub recurrence: Option<String>,
    pub is_confirmed: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApprovalRequest {
    pub id: String,
    pub title: String,
    pub description: String,
    pub action_payload: String,
    pub risk_level: String,
    pub status: String,
    pub created_at: String,
    pub decided_at: Option<String>,
    pub decision_reason: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ApprovalDecision {
    pub decision: String,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditLogEntry {
    pub id: String,
    pub action_type: String,
    pub target_entity: String,
    pub details: Option<String>,
    pub mode: String,
    pub status: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DailyBriefing {
    pub generated_at: String,
    pub greeting: String,
    pub top_priorities: Vec<TaskResponse>,
    pub todays_schedule: Vec<TaskResponse>,
    pub overdue_items: Vec<TaskResponse>,
    pub upcoming_deadlines: Vec<TaskResponse>,
    pub pending_approvals_count: usize,
    pub active_reminders_count: usize,
    pub executive_summary: String,
    pub strategic_advice: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AttendanceRecord {
    pub id: String,
    pub subject: String,
    pub status: String,
    pub date: String,
    pub period: i64,
    pub notes: Option<String>,
    pub created_at: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct AttendanceRecordCreate {
    pub subject: String,
    #[serde(default = "default_present")]
    pub status: String,
    pub date: Option<String>,
    #[serde(default = "default_period")]
    pub period: i64,
    pub notes: Option<String>,
}
fn default_present() -> String { "PRESENT".to_string() }
fn default_period() -> i64 { 1 }

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubjectAttendanceSummary {
    pub subject: String,
    pub total_classes: i64,
    pub attended: i64,
    pub absent: i64,
    pub percentage: f64,
    pub is_safe: bool,
    pub classes_needed_for_75: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OverallAttendanceSummary {
    pub total_classes: i64,
    pub total_attended: i64,
    pub total_absent: i64,
    pub overall_percentage: f64,
    pub is_safe: bool,
    pub subjects: Vec<SubjectAttendanceSummary>,
    pub recent_absences: Vec<AttendanceRecord>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Assignment {
    pub id: String,
    pub subject: String,
    pub title: String,
    pub description: Option<String>,
    pub due_date: String,
    pub status: String,
    pub marks_obtained: Option<f64>,
    pub max_marks: f64,
    pub submitted_at: Option<String>,
    pub created_at: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct AssignmentCreate {
    pub subject: String,
    pub title: String,
    pub description: Option<String>,
    pub due_date: String,
    #[serde(default = "default_max_marks")]
    pub max_marks: f64,
}
fn default_max_marks() -> f64 { 100.0 }

#[derive(Debug, Clone, Deserialize)]
pub struct AssignmentUpdate {
    pub status: Option<String>,
    pub marks_obtained: Option<f64>,
    pub description: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JobVerificationReport {
    pub employer_identity: String,
    pub official_website: Option<String>,
    pub careers_page_status: String,
    pub recruiter_domain_consistency: String,
    pub application_url_safety: String,
    pub suspicious_indicators: Vec<String>,
    pub evidence_findings: Vec<String>,
    pub confidence_level: String,
    pub recommended_action: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JobListingResponse {
    pub id: String,
    pub title: String,
    pub company: String,
    pub location: Option<String>,
    pub is_remote: bool,
    pub job_type: String,
    pub source_url: String,
    pub source_name: String,
    pub description: String,
    pub salary_info: Option<String>,
    pub application_deadline: Option<String>,
    pub match_score: i64,
    pub suitability_explanation: Option<String>,
    pub missing_qualifications: Vec<String>,
    pub matching_skills: Vec<String>,
    pub verification_status: String,
    pub verification_report: JobVerificationReport,
    pub discovered_at: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct JobListingCreate {
    pub title: String,
    pub company: String,
    #[serde(default = "default_loc")]
    pub location: String,
    #[serde(default)]
    pub is_remote: bool,
    #[serde(default = "default_job_type")]
    pub job_type: String,
    pub source_url: String,
    #[serde(default = "default_source_name")]
    pub source_name: String,
    pub description: String,
    pub salary_info: Option<String>,
    pub application_deadline: Option<String>,
}
fn default_loc() -> String { "Remote / India".to_string() }
fn default_job_type() -> String { "INTERNSHIP".to_string() }
fn default_source_name() -> String { "Manual Entry".to_string() }

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MasterResumeResponse {
    pub id: String,
    pub version_label: String,
    pub full_name: String,
    pub contact_email: Option<String>,
    pub phone: Option<String>,
    pub linkedin_url: Option<String>,
    pub github_url: Option<String>,
    pub summary: String,
    pub education: Vec<Value>,
    pub experience: Vec<Value>,
    pub projects: Vec<Value>,
    pub skills: Vec<String>,
    pub certifications: Vec<Value>,
    pub ats_score: i64,
    pub ats_feedback: Vec<String>,
    pub raw_text: Option<String>,
    pub is_active: bool,
    pub updated_at: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct MasterResumeUpdate {
    pub summary: Option<String>,
    pub education: Option<Vec<Value>>,
    pub projects: Option<Vec<Value>>,
    pub skills: Option<Vec<String>>,
    pub contact_email: Option<String>,
    pub phone: Option<String>,
    pub linkedin_url: Option<String>,
    pub github_url: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TailoredResumeResponse {
    pub id: String,
    pub job_id: String,
    pub version_label: String,
    pub tailored_summary: String,
    pub tailored_skills: Vec<String>,
    pub tailored_projects: Vec<Value>,
    pub cover_letter: String,
    pub application_answers: HashMap<String, String>,
    pub keyword_gap_analysis: Value,
    pub changes_made: Vec<String>,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JobApplicationResponse {
    pub id: String,
    pub job_id: Option<String>,
    pub company: String,
    pub position: String,
    pub job_url: Option<String>,
    pub resume_version: Option<String>,
    pub status: String,
    pub recruiter_name: Option<String>,
    pub recruiter_email: Option<String>,
    pub interview_stages: Vec<Value>,
    pub application_date: Option<String>,
    pub follow_up_date: Option<String>,
    pub next_action: Option<String>,
    pub notes: Option<String>,
    pub approval_id: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct JobApplicationCreate {
    pub job_id: Option<String>,
    pub company: String,
    pub position: String,
    pub job_url: Option<String>,
    pub resume_version: Option<String>,
    pub recruiter_name: Option<String>,
    pub recruiter_email: Option<String>,
    pub notes: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct JobApplicationUpdate {
    pub status: Option<String>,
    pub interview_stages: Option<Vec<Value>>,
    pub follow_up_date: Option<String>,
    pub next_action: Option<String>,
    pub notes: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EmailMessageResponse {
    pub id: String,
    pub sender: String,
    pub recipient: String,
    pub subject: String,
    pub body: String,
    pub received_at: String,
    pub is_recruiter: bool,
    pub detected_intent: String,
    pub phishing_risk: String,
    pub phishing_flags: Vec<String>,
    pub extracted_dates: Vec<Value>,
    pub proposed_reply: Option<String>,
    pub status: String,
    pub external_id: Option<String>,
    pub created_at: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct EmailMessageCreate {
    pub sender: String,
    #[serde(default = "default_recip")]
    pub recipient: String,
    pub subject: String,
    pub body: String,
    pub received_at: Option<String>,
    pub external_id: Option<String>,
}
fn default_recip() -> String { "mohil@example.com".to_string() }

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LearnedMemory {
    pub id: String,
    pub category: String,
    pub key: String,
    pub content: String,
    pub source: String,
    pub confidence_score: f64,
    pub is_active: bool,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct LearnedMemoryCreate {
    #[serde(default = "default_mem_cat")]
    pub category: String,
    pub key: String,
    pub content: String,
    #[serde(default = "default_mem_src")]
    pub source: String,
    #[serde(default = "default_conf")]
    pub confidence_score: f64,
}
fn default_mem_cat() -> String { "PREFERENCE".to_string() }
fn default_mem_src() -> String { "EXPLICIT_USER_COMMAND".to_string() }
fn default_conf() -> f64 { 1.0 }

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FormField {
    pub field_id: Option<String>,
    pub name: Option<String>,
    pub label: String,
    pub placeholder: Option<String>,
    pub field_type: String,
    #[serde(default)]
    pub options: Vec<String>,
    #[serde(default)]
    pub required: bool,
    #[serde(default = "default_field_cat")]
    pub category: String,
    #[serde(default)]
    pub selector: String,
}
fn default_field_cat() -> String { "general".to_string() }

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FilledFormField {
    pub field: FormField,
    pub suggested_value: String,
    pub confidence: f64,
    pub source: String,
    pub selector: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FormAutofillResult {
    pub url: String,
    pub title: String,
    pub detected_platform: String,
    pub total_fields: usize,
    pub filled_count: usize,
    pub fill_percentage: f64,
    pub filled_fields: Vec<FilledFormField>,
    pub unfilled_fields: Vec<FormField>,
    pub javascript_bookmarklet: String,
    pub playwright_script: String,
    pub staged_for_review: bool,
    pub security_warnings: Vec<String>,
    pub summary: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LinkedInProfileGuidance {
    pub headline_options: Vec<String>,
    pub about_section: String,
    pub highlighted_skills: Vec<String>,
    pub suggested_featured_projects: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LinkedInPostDraft {
    pub topic: String,
    pub hook: String,
    pub post_body: String,
    pub call_to_action: String,
    pub hashtags: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LinkedInConnectionNote {
    pub recipient_name: String,
    pub recipient_role: String,
    pub character_count: usize,
    pub note: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WeeklyReportResponse {
    pub generated_at: String,
    pub period_label: String,
    pub applications_submitted_count: usize,
    pub opportunities_discovered_count: usize,
    pub interviews_scheduled_count: usize,
    pub tasks_completed_count: usize,
    pub skills_practiced: Vec<String>,
    pub executive_reflection: String,
    pub recommended_priorities_next_week: Vec<String>,
}
