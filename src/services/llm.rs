//! Unified Rust LLM Orchestrator calling MeiyonGate in-process with contextual offline fallback.

use crate::config::AppSettings;
use crate::db::Db;
use crate::gateway::GatewayState;
use crate::services::{academic, language, profile};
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
    } else if matches!(task_type, "fast" | "general") {
        "meiyon-fast"
    } else {
        "meiyon-auto"
    };

    if let Ok(resp_json) = gateway
        .complete_internal(route_alias, messages, Some(temperature), Some(max_tokens))
        .await
    {
        if let Some(text) = resp_json.pointer("/choices/0/message/content").and_then(|v| v.as_str()) {
            let cleaned = crate::gateway::clean_model_reply_text(text);
            let trimmed = cleaned.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

pub fn generate_contextual_fallback(db: &Db, prompt: &str) -> String {
    use chrono::Timelike;
    let name = profile::get_profile(db)
        .map(|p| p.full_name)
        .unwrap_or_else(|_| "Mohil".into());
    let low = prompt.trim().to_lowercase();
    let hour = (chrono::Utc::now() + chrono::Duration::minutes(330)).hour();
    let day_greeting = if hour < 12 {
        "Good morning"
    } else if hour < 17 {
        "Good afternoon"
    } else {
        "Good evening"
    };

    let detected = language::detect_language(prompt, None);
    if !detected.is_english {
        return language::localize_offline_greeting(
            &detected,
            &name,
            &format!(
                "Got it, {}. Tell me what you'd like handled — Gmail, LinkedIn, tasks, reminders, or job search — and I'll jump right on it.",
                name
            ),
        );
    }

    if [
        "thank", "thanks", "ty", "awesome", "perfect", "great job", "nice", "cool",
    ]
    .iter()
    .any(|w| low == *w || low.contains(w))
    {
        return format!(
            "Anytime, {}! Let me know whenever you want me to check your inbox, line up tasks, or take care of something else.",
            name
        );
    }
    let detected = language::detect_language(prompt, None);
    if !detected.is_english {
        return language::localize_offline_greeting(
            &detected,
            &name,
            &format!(
                "Got it, {}. Tell me what you'd like handled — Gmail, LinkedIn, tasks, reminders, or job search — and I'll jump right on it.",
                name
            ),
        );
    }

    if [
        "who are you", "what can you do", "help me", "introduce yourself",
    ]
    .iter()
    .any(|w| low.contains(w))
    {
        return format!(
            "Hey {}, I'm Meiyon — your personal assistant. I keep an eye on your Gmail and LinkedIn, flag suspicious placement emails, track your college attendance and deadlines, help find and apply to AI/ML roles, and handle reminders or browser tasks whenever you give the go-ahead. Just message me naturally like you're texting a teammate!",
            name
        );
    }
    let detected = language::detect_language(prompt, None);
    if !detected.is_english {
        return language::localize_offline_greeting(
            &detected,
            &name,
            &format!(
                "Got it, {}. Tell me what you'd like handled — Gmail, LinkedIn, tasks, reminders, or job search — and I'll jump right on it.",
                name
            ),
        );
    }

    if [
        "hi", "hello", "hey", "good morning", "good afternoon", "good evening", "how are you", "what's up", "whats up", "yo",
    ]
    .iter()
    .any(|w| low == *w || low.starts_with(&format!("{} ", w)) || low.contains("how are you"))
    {
        return format!(
            "{}, {}! Hope your day is going well. Want me to pull up your unread emails, check attendance, give you today's rundown, or dig into AI/ML openings?",
            day_greeting, name
        );
    }
    let detected = language::detect_language(prompt, None);
    if !detected.is_english {
        return language::localize_offline_greeting(
            &detected,
            &name,
            &format!(
                "Got it, {}. Tell me what you'd like handled — Gmail, LinkedIn, tasks, reminders, or job search — and I'll jump right on it.",
                name
            ),
        );
    }

    if ["attendance", "absent", "present", "subject"]
        .iter()
        .any(|w| low.contains(w))
    {
        let sum = academic::get_attendance_summary(db);
        if sum.is_safe {
            return format!(
                "You're looking good on attendance — currently at {:.1}% overall ({} out of {} classes attended). Plenty of breathing room above the 75% mark.",
                sum.overall_percentage, sum.total_attended, sum.total_classes
            );
        }
        return format!(
            "Heads up, {}: your attendance is at {:.1}% ({}/{} classes), which puts you under 75%. Let's prioritize your upcoming lectures so it bounces back quickly.",
            name, sum.overall_percentage, sum.total_attended, sum.total_classes
        );
    }
    let detected = language::detect_language(prompt, None);
    if !detected.is_english {
        return language::localize_offline_greeting(
            &detected,
            &name,
            &format!(
                "Got it, {}. Tell me what you'd like handled — Gmail, LinkedIn, tasks, reminders, or job search — and I'll jump right on it.",
                name
            ),
        );
    }

    if ["internship", "job", "career", "resume", "placement", "ai/ml"]
        .iter()
        .any(|w| low.contains(w))
    {
        return format!(
            "Sure thing, {}. I can scan recent AI/ML openings alongside your placement emails, match them with your background, and put together draft replies or tailored resumes for you to look over before anything goes out.",
            name
        );
    }
    format!(
        "Got it, {}. Tell me what you'd like handled — whether that's reading Gmail, checking LinkedIn, setting a reminder, or researching a role — and I'll jump right on it.",
        name
    )
}
