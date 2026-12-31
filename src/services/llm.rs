//! Unified Rust LLM Orchestrator calling MeiyonGate in-process with contextual offline fallback.

use crate::config::AppSettings;
use crate::db::Db;
use crate::gateway::GatewayState;
use crate::memory::store::SessionTurn;
use crate::services::{academic, communication, conversation, language, profile, tasks};
use serde_json::{json, Value};

pub fn route_alias_for_task(task_type: &str) -> &'static str {
    if matches!(task_type, "reasoning" | "vision") {
        "meiyon-reasoning"
    } else if matches!(task_type, "fast" | "general") {
        "meiyon-fast"
    } else {
        "meiyon-auto"
    }
}

/// Config-level check retained for callers without a `GatewayState` handle.
pub fn has_usable_llm(settings: &AppSettings, task_type: &str) -> bool {
    if settings.ai_provider.trim().eq_ignore_ascii_case("local_heuristic") {
        return false;
    }
    !settings.nvidia_key_pool(task_type).is_empty()
        || !settings.gemini_api_key.trim().is_empty()
        || settings.fine_tuned_model_enabled
        || !settings.ai_api_key.trim().is_empty()
}

/// Single capability/health-aware eligibility check using the REAL `GatewayState` routes,
/// provider keys, and circuit breaker states.
pub fn has_usable_llm_for_gateway(
    gateway: &GatewayState,
    settings: &AppSettings,
    task_type: &str,
) -> bool {
    if settings.ai_provider.trim().eq_ignore_ascii_case("local_heuristic") {
        return false;
    }
    let route_alias = route_alias_for_task(task_type);
    gateway.has_available_target(route_alias) || gateway.has_available_target("meiyon-auto")
}

pub async fn generate_completion_checked(
    gateway: &GatewayState,
    settings: &AppSettings,
    prompt: &str,
    system_prompt: Option<&str>,
    history: &[Value],
    task_type: &str,
    max_tokens: u64,
    temperature: f64,
) -> Result<String, String> {
    if !has_usable_llm_for_gateway(gateway, settings, task_type) {
        return Err("No healthy AI model provider is currently available in MeiyonGate.".into());
    }

    let mut messages = Vec::new();
    if let Some(sys) = system_prompt.filter(|s| !s.trim().is_empty()) {
        messages.push(json!({"role": "system", "content": sys}));
    }
    let start_idx = history.len().saturating_sub(24);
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

    let route_alias = route_alias_for_task(task_type);
    let resp_json = gateway
        .complete_internal(route_alias, messages, Some(temperature), Some(max_tokens))
        .await?;
    let text = resp_json
        .pointer("/choices/0/message/content")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "Model response missing message content".to_string())?;
    let cleaned = crate::gateway::clean_model_reply_text(text);
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        return Err("Model returned an empty reply".into());
    }
    Ok(trimmed.to_string())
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
    generate_completion_checked(
        gateway,
        settings,
        prompt,
        system_prompt,
        history,
        task_type,
        max_tokens,
        temperature,
    )
    .await
    .ok()
}

pub fn generate_contextual_fallback(db: &Db, prompt: &str) -> String {
    generate_contextual_fallback_with_context(db, prompt, &[], "")
}

/// Context-aware offline fallback answering directly from recent turns, `<user_memory>`,
/// offered options, or live SQLite domain records. Uses strict `is_pure_greeting` so a
/// greeting combined with a real request (`"hi, explain our previous project"`) is never
/// treated as a casual hello or answered with a capability menu.
pub fn generate_contextual_fallback_with_context(
    db: &Db,
    prompt: &str,
    recent_messages: &[SessionTurn],
    memory_xml: &str,
) -> String {
    let name = profile::get_profile(db)
        .map(|p| p.full_name)
        .unwrap_or_else(|_| "Mohil".into());
    let clean = prompt.trim();
    let low = clean.to_lowercase();

    let detected = language::detect_language(
        clean,
        conversation::detect_code_switched_hint(clean),
    );
    if !detected.is_english && conversation::is_pure_greeting(clean) {
        return language::localize_offline_greeting(
            &detected,
            &name,
            &format!(
                "No live AI model is reachable right now, {} — ask again once the gateway recovers or use `/emails`, `/tasks`, or `/attendance`.",
                name
            ),
        );
    }

    if conversation::is_pure_greeting(clean) {
        if low.contains("thank") || low == "ty" || low == "thx" {
            return format!("Anytime, {} — let me know what you need next.", name);
        }
        return format!("Hey {}, ready when you are — what do you want to tackle?", name);
    }

    if ["who are you", "what can you do", "introduce yourself"]
        .iter()
        .any(|w| low.contains(w))
    {
        return format!(
            "I'm Meiyon, {}'s personal AI assistant. Live model synthesis is offline right now, though direct commands (`/emails`, `/tasks`, `/attendance`, `/memory`, `/status`) still work.",
            name
        );
    }

    // 0. Deterministic resolution of ordinal/option selections ("choose the second", "option 2")
    let prior_turns: Vec<SessionTurn> = recent_messages
        .iter()
        .filter(|m| !matches!(m.status.as_str(), "failed" | "interrupted" | "pending"))
        .cloned()
        .collect();
    if let Some(picked) = conversation::resolve_option_reference(clean, None, &prior_turns) {
        return format!("Selected option: {} (live model unavailable for full expansion — retry when connected).", picked);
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

    // 2. Answer from live tasks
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
            return "No emails are cached yet (0 saved). Run `/emails` to sync Gmail.".into();
        }
        let lines: Vec<String> = cached
            .iter()
            .take(3)
            .map(|e| format!("{} ({})", e.subject, e.sender))
            .collect();
        return format!(
            "Latest cached email(s): {}. Run `/emails` for a fresh inbox sync.",
            lines.join(" | ")
        );
    }

    // 4. Answer directly from matching `<user_memory>` lines
    let q_terms: Vec<String> = crate::memory::store::tokenize_terms(clean);
    if !memory_xml.trim().is_empty() && !q_terms.is_empty() {
        let mut best_line: Option<(usize, String)> = None;
        for raw_line in memory_xml.lines() {
            let line = raw_line.trim();
            if line.is_empty() || line.starts_with('<') {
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
            return format!("From saved memory: {} (live model unavailable for fuller synthesis).", fact);
        }
    }

    // 5. Answer directly from matching prior conversation context
    let filtered_prior: Vec<&SessionTurn> = prior_turns
        .iter()
        .filter(|m| !(m.role == "user" && m.content.trim() == clean))
        .collect();
    if !filtered_prior.is_empty() {
        let asks_earlier = [
            "earlier", "before", "previous", "last message", "what did i", "continue",
            "repeat", "again", "language did i", "project", "rag",
        ]
        .iter()
        .any(|k| low.contains(k));
        if !q_terms.is_empty() {
            let mut best_turn: Option<(usize, &SessionTurn)> = None;
            for t in &filtered_prior {
                let tl = t.content.to_lowercase();
                let hits = q_terms.iter().filter(|qt| tl.contains(qt.as_str())).count();
                if hits >= 1 && best_turn.as_ref().map(|(h, _)| hits > *h).unwrap_or(true) {
                    best_turn = Some((hits, *t));
                }
            }
            if let Some((hits, t)) = best_turn {
                if hits >= 2 || asks_earlier {
                    let who = if t.role == "user" { "you noted" } else { "I replied" };
                    let clip: String = t.content.trim().chars().take(260).collect();
                    return format!("From earlier in this chat where {}: \"{}\"", who, clip);
                }
            }
        }
        if asks_earlier {
            if let Some(prev_user) = filtered_prior.iter().rev().find(|m| m.role == "user") {
                let clip: String = prev_user.content.trim().chars().take(240).collect();
                return format!("Earlier in this chat, you wrote: \"{}\"", clip);
            }
        }
    }

    if !detected.is_english {
        return format!(
            "No live AI model is available right now to generate a {} response for \"{}\". Please retry shortly.",
            detected.name,
            clean.chars().take(80).collect::<String>()
        );
    }
    format!(
        "Model service unavailable right now — I saved your message (\"{}\"), and couldn't synthesize a live reply. Retry once a provider is healthy.",
        clean.chars().take(120).collect::<String>()
    )
}
