//! Shared ConversationEngine & ContextBuilder used across Web, Telegram, Voice & Multimodal entry points.

use crate::memory::retriever::RetrievedMemoryBundle;
use crate::memory::store::{SessionTurn, TaskStateRecord};
use crate::memory::MemoryManager;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::sync::OnceLock;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TurnRequest {
    pub user_id: String,
    pub conversation_id: String,
    pub platform: String,
    pub message: String,
    #[serde(default)]
    pub client_message_id: Option<String>,
    #[serde(default)]
    pub language_hint: Option<String>,
    #[serde(default)]
    pub is_voice: bool,
    #[serde(default)]
    pub attachment_ref: Option<String>,
    #[serde(default)]
    pub model_alias: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IntentKind {
    PureGreeting,
    Command,
    OptionSelection,
    FollowUpContinue,
    MemoryUpdate,
    MemoryCorrection,
    MemoryForget,
    Feedback,
    Planning,
    Research,
    Explanation,
    ToolAction,
    GeneralChat,
}

impl IntentKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            IntentKind::PureGreeting => "pure_greeting",
            IntentKind::Command => "command",
            IntentKind::OptionSelection => "option_selection",
            IntentKind::FollowUpContinue => "follow_up_continue",
            IntentKind::MemoryUpdate => "memory_update",
            IntentKind::MemoryCorrection => "memory_correction",
            IntentKind::MemoryForget => "memory_forget",
            IntentKind::Feedback => "feedback",
            IntentKind::Planning => "planning",
            IntentKind::Research => "research",
            IntentKind::Explanation => "explanation",
            IntentKind::ToolAction => "tool_action",
            IntentKind::GeneralChat => "general_chat",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResponseMode {
    DirectLlm,
    SpecialistSingle,
    SpecialistParallel,
    DeterministicStatus,
    Clarification,
    DegradedUnavailable,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IntentDecision {
    pub kind: IntentKind,
    pub confidence: f64,
    pub target_agents: Vec<String>,
    pub response_mode: ResponseMode,
    pub resolved_reference: Option<String>,
    pub needs_clarification: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolResult {
    pub tool: String,
    pub risk: String,
    pub status: String,
    pub retried: bool,
    pub summary: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryCandidate {
    pub fact: String,
    pub category: String,
    pub importance: i64,
    pub source_message_id: Option<i64>,
    pub confidence: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConversationContext {
    pub user_id: String,
    pub conversation_id: String,
    pub current_user_msg_id: i64,
    pub query: String,
    pub memory_bundle: RetrievedMemoryBundle,
    pub task_state: Option<TaskStateRecord>,
    pub token_budget: usize,
    pub history_messages: Vec<Value>,
    pub intent: IntentDecision,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TurnResult {
    pub conversation_id: String,
    pub user_msg_id: i64,
    pub assistant_msg_id: i64,
    pub status: String,
    pub model_used: String,
    pub model_status: String,
    pub intent: IntentDecision,
    pub reply: String,
    pub tool_results: Vec<ToolResult>,
}

/// Rough token estimate (`chars / 4`, minimum 1).
pub fn estimate_tokens(text: &str) -> usize {
    (text.chars().count() / 4).max(1)
}

/// Strict pure-greeting match ONLY.
/// Any greeting accompanied by a substantive request (`"hi, explain our previous project"`,
/// `"hey continue our RAG plan"`, `"thanks, now check emails"`) MUST return `false`.
pub fn is_pure_greeting(query: &str) -> bool {
    let norm: String = query
        .trim()
        .to_lowercase()
        .chars()
        .map(|c| if c.is_alphanumeric() || c.is_whitespace() { c } else { ' ' })
        .collect();
    let words: Vec<&str> = norm.split_whitespace().collect();
    if words.is_empty() || words.len() > 5 {
        return false;
    }
    // Any question/action word immediately disqualifies a pure greeting
    let substantive = [
        "explain", "continue", "check", "find", "show", "list", "what", "why", "how",
        "when", "where", "which", "remember", "forget", "save", "add", "create", "send",
        "reply", "plan", "project", "rag", "email", "mail", "gmail", "linkedin", "task",
        "reminder", "attendance", "job", "resume", "option", "second", "first", "database",
        "rust", "previous", "earlier", "summarize", "fix", "help", "can", "could", "tell",
    ];
    if words.iter().any(|w| substantive.contains(w)) {
        return false;
    }
    let joined = words.join(" ");
    matches!(
        joined.as_str(),
        "hi" | "hello" | "hey" | "yo" | "hiya" | "sup" | "good morning" | "good afternoon"
            | "good evening" | "hi meiyon" | "hello meiyon" | "hey meiyon" | "hi there"
            | "hello there" | "hey there" | "how are you" | "whats up" | "what s up"
            | "thanks" | "thank you" | "thx" | "ty" | "namaste" | "vanakkam" | "namaskaram"
    )
}

/// Detects Manglish (romanized Malayalam) and Tanglish (romanized Tamil) hints for `language-adapt`.
pub fn detect_code_switched_hint(text: &str) -> Option<&'static str> {
    let low = text.to_lowercase();
    let ml_hits = [
        "enthanu", "entha", "sugamano", "cheyyanam", "parayu", "ormippikku", "nalla",
        "aano", "alle", "cheythu", "nokku", "venam", "illa", "ippo", "machane", "evide",
    ]
    .iter()
    .filter(|w| low.split_whitespace().any(|tok| tok.trim_matches(|c: char| !c.is_alphanumeric()) == **w))
    .count();
    if ml_hits >= 1 {
        return Some("ml");
    }
    let ta_hits = [
        "eppidi", "vanakkam", "sollunga", "pannunga", "irukka", "romba", "seri", "enna",
        "aama", "ille", "theriyum", "konjam", "nanba", "eppadi", "vaanga",
    ]
    .iter()
    .filter(|w| low.split_whitespace().any(|tok| tok.trim_matches(|c: char| !c.is_alphanumeric()) == **w))
    .count();
    if ta_hits >= 1 {
        return Some("ta");
    }
    None
}

/// Extracts numbered or bulleted options offered by the assistant (e.g., `1. Option A`, `2) Option B`).
pub fn extract_offered_options(assistant_text: &str) -> Vec<String> {
    static OPT_RE: OnceLock<Regex> = OnceLock::new();
    let re = OPT_RE.get_or_init(|| {
        Regex::new(r"(?m)^\s*(?:([1-5])[\.\)]|option\s+([1-5])[:\-])\s+(.{4,180})$").unwrap()
    });
    let mut opts = Vec::new();
    for cap in re.captures_iter(assistant_text) {
        if let Some(m) = cap.get(3) {
            let txt = m.as_str().trim().to_string();
            if !txt.is_empty() && opts.len() < 5 {
                opts.push(txt);
            }
        }
    }
    if opts.len() >= 2 { opts } else { Vec::new() }
}

/// Resolves ordinal/confirmation follow-ups (`"choose the second"`, `"option 2"`, `"yes"`, `"do it"`,
/// `"no, the other one"`) against `task_state.options` or the previous assistant message.
pub fn resolve_option_reference(
    query: &str,
    task_state: Option<&TaskStateRecord>,
    prior_turns: &[SessionTurn],
) -> Option<String> {
    let low = query.trim().to_lowercase();
    let options: Vec<String> = if let Some(ts) = task_state.filter(|t| !t.options.is_empty()) {
        ts.options.clone()
    } else {
        prior_turns
            .iter()
            .rev()
            .find(|m| m.role == "assistant")
            .map(|m| extract_offered_options(&m.content))
            .unwrap_or_default()
    };
    if options.is_empty() {
        return None;
    }

    let picked_idx: Option<usize> = if ["first", "option 1", "1st", "number 1", "one"].iter().any(|p| low == *p || low.contains(p)) && !low.contains("second") {
        Some(0)
    } else if ["second", "option 2", "2nd", "number 2", "other one"].iter().any(|p| low == *p || low.contains(p)) {
        Some(1)
    } else if ["third", "option 3", "3rd", "number 3"].iter().any(|p| low == *p || low.contains(p)) {
        Some(2)
    } else if ["fourth", "option 4", "4th", "number 4"].iter().any(|p| low == *p || low.contains(p)) {
        Some(3)
    } else if low == "yes" || low == "do it" || low == "go ahead" {
        return task_state
            .filter(|t| !t.selected_option.is_empty())
            .map(|t| t.selected_option.clone())
            .or_else(|| options.first().cloned());
    } else {
        None
    };

    picked_idx.and_then(|i| options.get(i).cloned())
}

pub fn is_follow_up_continue(query: &str) -> bool {
    let low = query.trim().to_lowercase();
    let words: Vec<&str> = low.split_whitespace().collect();
    if words.is_empty() {
        return false;
    }
    matches!(
        low.trim_matches(|c: char| !c.is_alphanumeric() && c != ' '),
        "continue" | "go on" | "keep going" | "proceed" | "next" | "yes" | "do it" | "go ahead"
            | "resume" | "tell me more" | "more" | "why" | "what about that" | "no the other one"
            | "the other one"
    ) || low.contains("continue our")
        || low.contains("pick up where")
        || low.contains("previous project")
        || low.contains("what did i say")
        || low.contains("earlier we")
}

/// Token-budgeted history builder removing the current user message BY ID (`exclude_user_msg_id`),
/// NEVER by text equality (so repeated `"yes"` / `"continue"` turns never drop earlier history).
pub fn budget_history_by_tokens(
    turns: &[SessionTurn],
    exclude_user_msg_id: i64,
    token_budget: usize,
) -> Vec<Value> {
    let budget = token_budget.max(400);
    let mut used = 0usize;
    let mut selected_rev = Vec::new();
    for t in turns.iter().rev() {
        if exclude_user_msg_id > 0 && t.id == exclude_user_msg_id {
            continue;
        }
        if matches!(t.status.as_str(), "failed" | "interrupted" | "pending") {
            continue;
        }
        let txt = t.content.trim();
        if txt.is_empty() {
            continue;
        }
        let cost = estimate_tokens(txt) + 6;
        if used + cost > budget && !selected_rev.is_empty() {
            break;
        }
        used += cost;
        selected_rev.push(json!({"role": t.role, "content": txt}));
    }
    selected_rev.reverse();
    selected_rev
}

/// Context-aware intent resolver avoiding naive keyword hijacking on ordinary explanation/chat turns.
pub fn resolve_intent(
    query: &str,
    prior_turns: &[SessionTurn],
    task_state: Option<&TaskStateRecord>,
    candidate_specialists: Vec<&'static str>,
) -> IntentDecision {
    let low = query.trim().to_lowercase();
    if low.starts_with('/') {
        return IntentDecision {
            kind: IntentKind::Command,
            confidence: 0.99,
            target_agents: vec!["supervisor".into()],
            response_mode: ResponseMode::DeterministicStatus,
            resolved_reference: None,
            needs_clarification: false,
        };
    }
    if is_pure_greeting(query) {
        return IntentDecision {
            kind: IntentKind::PureGreeting,
            confidence: 0.96,
            target_agents: vec!["supervisor".into()],
            response_mode: ResponseMode::DirectLlm,
            resolved_reference: None,
            needs_clarification: false,
        };
    }
    if let Some(opt) = resolve_option_reference(query, task_state, prior_turns) {
        return IntentDecision {
            kind: IntentKind::OptionSelection,
            confidence: 0.90,
            target_agents: vec!["supervisor".into()],
            response_mode: ResponseMode::DirectLlm,
            resolved_reference: Some(opt),
            needs_clarification: false,
        };
    }
    if [
        "actually i changed", "actually, i changed", "switched to", "instead of",
        "changed the database to", "changed to ", "moved to ", "no, it's ", "not anymore",
    ]
    .iter()
    .any(|p| low.contains(p))
    {
        return IntentDecision {
            kind: IntentKind::MemoryCorrection,
            confidence: 0.90,
            target_agents: vec!["planner".into()],
            response_mode: ResponseMode::DirectLlm,
            resolved_reference: None,
            needs_clarification: false,
        };
    }
    if ["forget ", "delete memory", "remove from memory"].iter().any(|p| low.contains(p)) {
        return IntentDecision {
            kind: IntentKind::MemoryForget,
            confidence: 0.90,
            target_agents: vec!["planner".into()],
            response_mode: ResponseMode::SpecialistSingle,
            resolved_reference: None,
            needs_clarification: false,
        };
    }
    if ["remember that", "remember my", "don't forget", "save this", "i prefer ", "always ", "never "]
        .iter()
        .any(|p| low.contains(p))
        && !low.starts_with("what ")
    {
        return IntentDecision {
            kind: IntentKind::MemoryUpdate,
            confidence: 0.88,
            target_agents: vec!["supervisor".into()],
            response_mode: ResponseMode::DirectLlm,
            resolved_reference: None,
            needs_clarification: false,
        };
    }
    if is_follow_up_continue(query) && !prior_turns.is_empty() {
        return IntentDecision {
            kind: IntentKind::FollowUpContinue,
            confidence: 0.88,
            target_agents: vec!["supervisor".into()],
            response_mode: ResponseMode::DirectLlm,
            resolved_reference: task_state
                .filter(|t| !t.next_step.is_empty())
                .map(|t| t.next_step.clone()),
            needs_clarification: false,
        };
    }
    if [
        "too long", "too short", "be shorter", "too robotic", "wrong answer", "that's wrong",
        "bad answer", "much better", "spot on", "great job",
    ]
    .iter()
    .any(|p| low.contains(p))
        && low.split_whitespace().count() <= 14
    {
        return IntentDecision {
            kind: IntentKind::Feedback,
            confidence: 0.88,
            target_agents: vec!["supervisor".into()],
            response_mode: ResponseMode::DirectLlm,
            resolved_reference: None,
            needs_clarification: false,
        };
    }
    // Ordinary explanation/recall questions should NOT wake unnecessary specialists just because of a word like "database" or "RAG"
    let is_recall_question = [
        "what did i", "what language did i", "what is my", "explain ", "compare ",
        "summarize ", "why did ", "difference between", "previous project",
    ]
    .iter()
    .any(|p| low.contains(p));
    let has_explicit_action = [
        "check my gmail", "check gmail", "sync gmail", "sync email", "check emails",
        "check my emails", "read email", "send email", "reply to", "check linkedin",
        "sync linkedin", "add task", "create task", "schedule reminder", "remind me",
        "mark attendance", "check attendance", "my attendance", "find jobs", "search google",
        "look up", "autofill", "tailor resume", "verify sender", "is this scam",
        "discover ai/ml", "gmail and linkedin",
    ]
    .iter()
    .any(|p| low.contains(p));

    if is_recall_question && !has_explicit_action {
        return IntentDecision {
            kind: IntentKind::Explanation,
            confidence: 0.85,
            target_agents: vec!["supervisor".into()],
            response_mode: ResponseMode::DirectLlm,
            resolved_reference: None,
            needs_clarification: false,
        };
    }
    if ["plan ", "roadmap", "break down", "steps to"].iter().any(|p| low.contains(p)) && !has_explicit_action {
        return IntentDecision {
            kind: IntentKind::Planning,
            confidence: 0.82,
            target_agents: vec!["supervisor".into()],
            response_mode: ResponseMode::DirectLlm,
            resolved_reference: None,
            needs_clarification: false,
        };
    }
    let has_gratitude = ["thank", "thanks", "grateful", "appreciate"]
        .iter()
        .any(|p| low.contains(p));
    let has_action_verb = [
        "find ", "search ", "apply", "autofill", "tailor", "resume", "discover",
        "check ", "list ", "show ", "schedule ", "remind ", "mark ", "send ",
        "reply", "http://", "https://",
    ]
    .iter()
    .any(|p| low.contains(p));
    if has_gratitude && !has_explicit_action && !has_action_verb {
        return IntentDecision {
            kind: IntentKind::GeneralChat,
            confidence: 0.85,
            target_agents: vec!["supervisor".into()],
            response_mode: ResponseMode::DirectLlm,
            resolved_reference: None,
            needs_clarification: false,
        };
    }

    let meaningful_specialists: Vec<String> = candidate_specialists
        .into_iter()
        .filter(|&id| id != "supervisor")
        .map(str::to_string)
        .collect();
    if has_explicit_action && !meaningful_specialists.is_empty() {
        let mode = if meaningful_specialists.len() > 1 {
            ResponseMode::SpecialistParallel
        } else {
            ResponseMode::SpecialistSingle
        };
        return IntentDecision {
            kind: if meaningful_specialists.iter().any(|s| s == "research") {
                IntentKind::Research
            } else {
                IntentKind::ToolAction
            },
            confidence: 0.86,
            target_agents: meaningful_specialists,
            response_mode: mode,
            resolved_reference: None,
            needs_clarification: false,
        };
    }

    if !meaningful_specialists.is_empty() {
        let mode = if meaningful_specialists.len() > 1 {
            ResponseMode::SpecialistParallel
        } else {
            ResponseMode::SpecialistSingle
        };
        return IntentDecision {
            kind: IntentKind::ToolAction,
            confidence: 0.72,
            target_agents: meaningful_specialists,
            response_mode: mode,
            resolved_reference: None,
            needs_clarification: false,
        };
    }

    IntentDecision {
        kind: IntentKind::GeneralChat,
        confidence: 0.78,
        target_agents: vec!["supervisor".into()],
        response_mode: ResponseMode::DirectLlm,
        resolved_reference: None,
        needs_clarification: false,
    }
}

/// Builds the full unified `ConversationContext` shared by every inference path.
pub fn build_context(
    mem_mgr: &MemoryManager,
    user_id: &str,
    conversation_id: &str,
    query: &str,
    current_user_msg_id: i64,
    token_budget: usize,
    candidate_specialists: Vec<&'static str>,
) -> ConversationContext {
    let pre = mem_mgr.prepare_context(user_id, conversation_id, query, 6, 0.25);
    let task_state = mem_mgr.store.get_task_state(user_id, conversation_id);
    let prior_turns: Vec<SessionTurn> = pre
        .bundle
        .recent_messages
        .iter()
        .filter(|t| current_user_msg_id <= 0 || t.id != current_user_msg_id)
        .cloned()
        .collect();
    let intent = resolve_intent(query, &prior_turns, task_state.as_ref(), candidate_specialists);
    let history_messages = budget_history_by_tokens(&pre.bundle.recent_messages, current_user_msg_id, token_budget);

    ConversationContext {
        user_id: user_id.to_string(),
        conversation_id: conversation_id.to_string(),
        current_user_msg_id,
        query: query.to_string(),
        memory_bundle: pre.bundle,
        task_state,
        token_budget,
        history_messages,
        intent,
    }
}
