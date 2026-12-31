//! Unified Rust LLM Orchestrator calling MeiyonGate in-process with contextual offline fallback.

use crate::config::AppSettings;
use crate::db::Db;
use crate::gateway::GatewayState;
use crate::memory::store::SessionTurn;
use crate::services::{academic, communication, language, profile, tasks};
use serde_json::{json, Value};

/// Returns true when any configured gateway provider (NVIDIA NIM, Gemini, fine-tuned/Ollama, or custom key)
/// can serve completions, while preserving `ai_provider = "local_heuristic"` for offline/test mode.
pub fn has_usable_llm(settings: &AppSettings, task_type: &str) -> bool {
    if settings.ai_provider.trim().eq_ignore_ascii_case("local_heuristic") {
        return false;
    }
    !settings.nvidia_key_pool(task_type).is_empty()
        || !settings.gemini_api_key.trim().is_empty()
        || settings.fine_tuned_model_enabled
        || !settings.ai_api_key.trim().is_empty()
}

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
    if !has_usable_llm(settings, task_type) {
        return None;
    }

    let mut messages = Vec::new();
    if let Some(sys) = system_prompt.filter(|s| !s.trim().is_empty()) {
        messages.push(json!({"role": "system", "content": sys}));
    }
    let start_idx = history.len().saturating_sub(20);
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
    generate_contextual_fallback_with_context(db, prompt, &[], "")
}

/// Context-aware offline fallback that answers directly from recent turns, `<user_memory>`,
/// or live SQLite domain records instead of defaulting to generic greetings or feature ads.
pub fn generate_contextual_fallback_with_context(
    db: &Db,
    prompt: &str,
    recent_messages: &[SessionTurn],
    memory_xml: &str,
) -> String {
    use chrono::Timelike;
    let name = profile::get_profile(db)
        .map(|p| p.full_name)
        .unwrap_or_else(|_| "Mohil".into());
    let clean = prompt.trim();
    let low = clean.to_lowercase();
    let hour = (chrono::Utc::now() + chrono::Duration::minutes(330)).hour();
    let day_greeting = if hour < 12 {
        "Good morning"
    } else if hour < 17 {
        "Good afternoon"
    } else {
        "Good evening"
    };

    let detected = language::detect_language(clean, None);
    if !detected.is_english {
        return language::localize_offline_greeting(
            &detected,
            &name,
            &format!(
                "I couldn't reach the live model right now, {} — ask again in a moment or use a direct command like `/emails`, `/tasks`, or `/attendance`.",
                name
            ),
        );
    }

    let words: Vec<&str> = low.split_whitespace().collect();
    if words.len() <= 6
        && [
            "thank", "thanks", "ty", "awesome", "perfect", "great job", "nice", "cool",
        ]
        .iter()
        .any(|w| low == *w || low.starts_with(&format!("{} ", w)) || low.contains(w))
    {
        return format!("Anytime, {}! Let me know what you need next.", name);
    }

    if [
        "who are you", "what can you do", "introduce yourself",
    ]
    .iter()
    .any(|w| low.contains(w))
    {
        return format!(
            "I'm Meiyon, {} — your personal AI assistant for Gmail, LinkedIn, attendance, reminders, job tracking, and multi-step workflows.",
            name
        );
    }

    let is_greeting = words.len() <= 5
        && [
            "hi", "hello", "hey", "good morning", "good afternoon", "good evening", "how are you", "what's up", "whats up", "yo",
        ]
        .iter()
        .any(|w| low == *w || low.starts_with(&format!("{} ", w)) || low.contains("how are you"));
    if is_greeting {
        return format!("{}, {}! What would you like to work on?", day_greeting, name);
    }

    // 1. Answer from live attendance data
    if ["attendance", "absent", "present", "subject"]
        .iter()
        .any(|w| low.contains(w))
    {
        let sum = academic::get_attendance_summary(db);
        if sum.is_safe {
            return format!(
                "You're at {:.1}% overall attendance ({}/{} classes attended), safely above 75%.",
                sum.overall_percentage, sum.total_attended, sum.total_classes
            );
        }
        return format!(
            "Heads up, {}: your attendance is {:.1}% ({}/{} classes), below the 75% mark.",
            name, sum.overall_percentage, sum.total_attended, sum.total_classes
        );
    }

    // 2. Answer from live tasks & reminders
    if ["task", "todo", "to-do", "deadline", "pending"]
        .iter()
        .any(|w| low.contains(w))
    {
        let open = tasks::list_tasks(db, Some("todo"), 5);
        if open.is_empty() {
            return "You don't have any open tasks saved right now.".into();
        }
        let items: Vec<String> = open.iter().take(3).map(|t| t.title.clone()).collect();
        return format!(
            "You have {} open task(s) — starting with: {}.",
            open.len(),
            items.join("; ")
        );
    }

    // 3. Answer from cached Gmail records when asked directly
    if ["email", "mail", "inbox", "gmail", "interview"]
        .iter()
        .any(|w| low.contains(w))
    {
        let cached = communication::list_email_messages(db, 3, "");
        if cached.is_empty() {
            return "No emails are cached yet. Say `/emails` or ask to sync Gmail to pull fresh messages.".into();
        }
        let lines: Vec<String> = cached
            .iter()
            .take(3)
            .map(|e| format!("{} ({})", e.subject, e.sender))
            .collect();
        return format!(
            "Latest cached email(s): {}. Say `/emails` for a fresh inbox sync.",
            lines.join(" | ")
        );
    }

    // 4. Answer directly from matching `<user_memory>` lines if the user asks about saved facts
    let q_terms: Vec<String> = crate::memory::store::tokenize_terms(clean);
    if !memory_xml.trim().is_empty() && !q_terms.is_empty() {
        let mut best_line: Option<(usize, String)> = None;
        for raw_line in memory_xml.lines() {
            let line = raw_line.trim();
            if line.is_empty()
                || line.starts_with('<')
                || line.starts_with("IMPORTANT:")
                || line.starts_with("Use this strictly")
            {
                continue;
            }
            let l_low = line.to_lowercase();
            let hits = q_terms.iter().filter(|t| l_low.contains(t.as_str())).count();
            if hits > 0 && best_line.as_ref().map(|(h, _)| hits > *h).unwrap_or(true) {
                let cleaned = line.trim_start_matches('-').trim().to_string();
                best_line = Some((hits, cleaned));
            }
        }
        if let Some((_, fact)) = best_line {
            let asks_memory = ["remember", "know about", "my ", "what is my", "which ", "where ", "stack", "project", "prefer", "use "]
                .iter()
                .any(|k| low.contains(k));
            if asks_memory {
                return format!("From what I have saved in memory: {}", fact);
            }
        }
    }

    // 5. Answer directly from matching recent conversation context
    let prior_turns: Vec<&SessionTurn> = recent_messages
        .iter()
        .filter(|m| {
            !matches!(m.status.as_str(), "failed" | "interrupted")
                && !(m.role == "user" && m.content.trim() == clean)
        })
        .collect();
    if !prior_turns.is_empty() {
        let asks_earlier = [
            "earlier", "before", "previous", "last message", "what did i", "continue", "repeat", "again",
        ]
        .iter()
        .any(|k| low.contains(k));
        if asks_earlier {
            if let Some(prev_user) = prior_turns.iter().rev().find(|m| m.role == "user") {
                let clip: String = prev_user.content.trim().chars().take(240).collect();
                return format!("Earlier in this chat, you wrote: \"{}\"", clip);
            }
        }
        if !q_terms.is_empty() {
            let mut best_turn: Option<(usize, &SessionTurn)> = None;
            for t in &prior_turns {
                let tl = t.content.to_lowercase();
                let hits = q_terms.iter().filter(|qt| tl.contains(qt.as_str())).count();
                if hits >= 2 && best_turn.as_ref().map(|(h, _)| hits > *h).unwrap_or(true) {
                    best_turn = Some((hits, *t));
                }
            }
            if let Some((_, t)) = best_turn {
                let who = if t.role == "user" { "you noted" } else { "I replied" };
                let clip: String = t.content.trim().chars().take(260).collect();
                return format!("Picking up from earlier where {}: \"{}\"", who, clip);
            }
        }
    }

    let topic: String = clean.chars().take(120).collect();
    format!(
        "I couldn't reach the live AI model to answer \"{}\" right now. Please retry in a moment, or tell me the specific action you want (like checking emails, tasks, attendance, or saved memory).",
        topic
    )
}
