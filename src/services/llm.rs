//! Unified Rust LLM Orchestrator calling MeiyonGate in-process with contextual offline fallback.

use crate::config::AppSettings;
use crate::db::Db;
use crate::gateway::GatewayState;
use crate::services::{academic, profile};
use serde_json::{json, Value};

pub async fn generate_completion(
    gateway: &GatewayState,
    settings: &AppSettings,
    prompt: &str,
    system_prompt: Option<&str>,
    history: &[Value],
    task_type: &str,
    max_tokens: u64,
    temperature: f64,
) -> Option<String> {
    if settings.ai_provider != "nvidia_nim" || settings.nvidia_key_pool(task_type).is_empty() {
        return None;
    }

    let mut messages = Vec::new();
    if let Some(sys) = system_prompt.filter(|s| !s.trim().is_empty()) {
        messages.push(json!({"role": "system", "content": sys}));
    }
    let start_idx = history.len().saturating_sub(8);
    for turn in &history[start_idx..] {
        if let (Some(r), Some(c)) = (
            turn.get("role").and_then(|v| v.as_str()),
            turn.get("content").and_then(|v| v.as_str()),
        ) {
            if !c.trim().is_empty() {
                messages.push(json!({"role": r, "content": c}));
            }
        }
    }
    messages.push(json!({"role": "user", "content": prompt}));

    let route_alias = if matches!(task_type, "reasoning" | "vision") {
        "meiyon-reasoning"
    } else {
        "meiyon-auto"
    };

    if let Ok(resp_json) = gateway
        .complete_internal(route_alias, messages, Some(temperature), Some(max_tokens))
        .await
    {
        if let Some(text) = resp_json.pointer("/choices/0/message/content").and_then(|v| v.as_str()) {
            let trimmed = text.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

pub fn generate_contextual_fallback(db: &Db, prompt: &str) -> String {
    let name = profile::get_profile(db).map(|p| p.full_name).unwrap_or_else(|_| "Mohil".into());
    let low = prompt.trim().to_lowercase();

    if ["hi", "hello", "hey", "good morning", "good evening", "how are you", "what's up"]
        .iter()
        .any(|w| low.contains(w))
    {
        return format!(
            "Hey {}! Pure-Rust Meiyon is ready — want me to check Gmail, search AI/ML jobs, check attendance, or launch an RPA workflow?",
            name
        );
    }
    if ["attendance", "absent", "present", "subject"].iter().any(|w| low.contains(w)) {
        let sum = academic::get_attendance_summary(db);
        let st = if sum.is_safe { "Safe" } else { "Critical (<75%)" };
        return format!(
            "College Attendance: {:.1}% ({}) — Attended {}/{} classes ({} absences).",
            sum.overall_percentage, st, sum.total_attended, sum.total_classes, sum.total_absent
        );
    }
    if ["internship", "job", "career", "resume", "placement", "ai/ml"]
        .iter()
        .any(|w| low.contains(w))
    {
        return format!(
            "Ready to assist, {}! I can run the AI/ML job discovery + Gmail placement scan workflow, tailor your B.Tech AI resume, and stage drafts for your HITL approval.",
            name
        );
    }
    format!(
        "Got it, {}. Send an exact command or natural-language RPA workflow task and I'll plan, validate, and execute it cleanly.",
        name
    )
}
