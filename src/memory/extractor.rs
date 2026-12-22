//! Atomic Write-Path, Conflict Resolution (ADD/UPDATE/DELETE/NOOP) & Rolling Summarizer.

use crate::memory::store::{tokenize_terms, MemoryStore, ScoredEpisodicMemory, SessionTurn};
use crate::security::isolate_untrusted_content;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::sync::OnceLock;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryIntentInfo {
    pub intent: String,
    pub sync_required: bool,
    pub payload: String,
}

fn anaphora_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)\b(?:for\s+that\s+\w+|that\s+(?:service|stack|project|backend|tool|framework|db|database|one)|it)\b").unwrap()
    })
}

fn chatter_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)^(?:hi|hello|hey|ok|okay|cool|great|thanks|thank you|thx|got it|nice|sure|yes|no|bye|good morning|good night)[!.\s]*$").unwrap()
    })
}

pub fn detect_memory_intent(text: &str) -> MemoryIntentInfo {
    static FORGET_RE: OnceLock<Regex> = OnceLock::new();
    static SAVE_RE1: OnceLock<Regex> = OnceLock::new();
    static SAVE_RE2: OnceLock<Regex> = OnceLock::new();
    static STANDING_RE: OnceLock<Regex> = OnceLock::new();
    static CALL_ME_RE: OnceLock<Regex> = OnceLock::new();
    static CORR1_RE: OnceLock<Regex> = OnceLock::new();
    static CORR2_RE: OnceLock<Regex> = OnceLock::new();
    static CORR3_RE: OnceLock<Regex> = OnceLock::new();

    let clean = text.trim();
    if clean.is_empty() {
        return MemoryIntentInfo { intent: "NONE".into(), sync_required: false, payload: String::new() };
    }

    let forget_re = FORGET_RE.get_or_init(|| Regex::new(
        r"(?i)^(?:please\s+)?(?:forget|erase|remove|delete|drop|stop remembering|recuerda olvidar|olvida|oublie|vergiss)(?:\s+(?:that|this|about|my\s+memory\s+(?:of|about)?|the\s+memory\s+(?:of|about)?))?[:\s]+(.+)$"
    ).unwrap());
    if let Some(c) = forget_re.captures(clean) {
        return MemoryIntentInfo { intent: "FORGET".into(), sync_required: true, payload: c[1].trim().to_string() };
    }

    for intl_forget in ["भूल जाओ", "याद मत रख", "മറക്കൂ", "انسى", "توقف عن تذكر"] {
        if let Some(rest) = clean.strip_prefix(intl_forget) {
            let p = rest.trim_start_matches(|c: char| c == ':' || c == ',' || c.is_whitespace());
            if !p.is_empty() {
                return MemoryIntentInfo { intent: "FORGET".into(), sync_required: true, payload: p.to_string() };
            }
        }
    }

    let save_re1 = SAVE_RE1.get_or_init(|| Regex::new(
        r"(?i)^(?:hey\s+meiyon[,\s]+)?(?:please\s+)?(?:remember|note down|keep in mind|save|store|don't forget|do not forget|never forget|recuerda|no olvides|souviens[- ]toi|n'oublie pas|merke dir|vergiss nicht)(?:\s+(?:that|this|que|dass))?[:\s,]+(.+)$"
    ).unwrap());
    if let Some(c) = save_re1.captures(clean) {
        return MemoryIntentInfo { intent: "EXPLICIT_SAVE".into(), sync_required: true, payload: c[1].trim().to_string() };
    }

    for intl_save in [
        "याद रखना कि", "याद रखना", "याद रखो", "नोट कर लो",
        "ഓർത്തു വെക്കൂ", "മറക്കരുത്", "എപ്പോഴും ഓർക്കുക",
        "تذكر أن", "لا تنس", "याद रखिए",
    ] {
        if let Some(rest) = clean.strip_prefix(intl_save) {
            let p = rest.trim_start_matches(|c: char| c == ':' || c == ',' || c.is_whitespace());
            if !p.is_empty() {
                return MemoryIntentInfo { intent: "EXPLICIT_SAVE".into(), sync_required: true, payload: p.to_string() };
            }
        }
    }

    let save_re2 = SAVE_RE2.get_or_init(|| Regex::new(r"(?i)^(?:from now on|going forward|always remember)[,\s]+(.+)$").unwrap());
    if let Some(c) = save_re2.captures(clean) {
        return MemoryIntentInfo { intent: "STANDING_RULE".into(), sync_required: true, payload: c[1].trim().to_string() };
    }

    if !clean.ends_with('?') {
        let standing = STANDING_RE.get_or_init(|| Regex::new(r"(?i)^(?:always|never)\s+.+$").unwrap());
        let call_me = CALL_ME_RE.get_or_init(|| Regex::new(r"(?i)^(?:call me|address me as)\s+[a-zA-Z0-9 _-]{2,40}$").unwrap());
        if standing.is_match(clean) || call_me.is_match(clean) {
            return MemoryIntentInfo { intent: "STANDING_RULE".into(), sync_required: true, payload: clean.to_string() };
        }

        let corr1 = CORR1_RE.get_or_init(|| Regex::new(r"(?i)^(?:actually|wait,?\s*actually|correction|update)[,:\s]+(.+)$").unwrap());
        if let Some(c) = corr1.captures(clean) {
            return MemoryIntentInfo { intent: "CORRECTION".into(), sync_required: true, payload: c[1].trim().to_string() };
        }
        let corr2 = CORR2_RE.get_or_init(|| Regex::new(r"(?i)^instead\s+of\s+.+?,\s*(.+)$").unwrap());
        if let Some(c) = corr2.captures(clean) {
            return MemoryIntentInfo { intent: "CORRECTION".into(), sync_required: true, payload: c[1].trim().to_string() };
        }
        let corr3 = CORR3_RE.get_or_init(|| Regex::new(r"(?i)^i\s+(?:switched|moved|migrated|changed|upgraded)\s+(?:to|from)\s+.+$").unwrap());
        if corr3.is_match(clean) {
            return MemoryIntentInfo { intent: "CORRECTION".into(), sync_required: true, payload: clean.to_string() };
        }
    }

    MemoryIntentInfo { intent: "PASSIVE".into(), sync_required: false, payload: clean.to_string() }
}

pub fn distill_atomic_fact(raw_clause: &str) -> String {
    static WS_RE: OnceLock<Regex> = OnceLock::new();
    static STRIP_PREF_RE: OnceLock<Regex> = OnceLock::new();
    static TRANSFORMS: OnceLock<Vec<(Regex, &'static str)>> = OnceLock::new();

    let ws = WS_RE.get_or_init(|| Regex::new(r"\s+").unwrap());
    let mut clause = ws.replace_all(raw_clause.trim(), " ").to_string();
    let strip_pref = STRIP_PREF_RE.get_or_init(|| Regex::new(
        r"(?i)^(?:remember\s+that|remember\s+this|don't\s+forget\s+that|never\s+forget|save\s+this|note\s+that|actually|correction)\s*[:,\s]*"
    ).unwrap());
    clause = strip_pref.replace(&clause, "").trim().to_string();

    let transforms = TRANSFORMS.get_or_init(|| {
        [
            (r"(?i)\bmy\b", "User's"),
            (r"(?i)\bmine\b", "the user's"),
            (r"(?i)\bi'm\b", "User is"),
            (r"(?i)\bi am\b", "User is"),
            (r"(?i)\bi've\b", "User has"),
            (r"(?i)\bi have\b", "User has"),
            (r"(?i)\bi'll\b", "User will"),
            (r"(?i)\bi don't\b", "User does not"),
            (r"(?i)\bi do not\b", "User does not"),
            (r"(?i)\bi\s+(switched|moved|migrated|changed|prefer|use|work|study|live|like|love|dislike|want|need|build|run)\b", "User $1"),
            (r"(?i)\bi\b", "User"),
            (r"(?i)\bme\b", "user"),
        ]
        .into_iter()
        .map(|(p, r)| (Regex::new(p).unwrap(), r))
        .collect()
    });
    for (re, repl) in transforms {
        clause = re.replace_all(&clause, *repl).to_string();
    }
    clause = ws.replace_all(clause.trim(), " ").to_string();
    if clause.is_empty() { return String::new(); }
    let mut chars = clause.chars();
    let first = chars.next().unwrap().to_uppercase().to_string();
    let mut out = format!("{}{}", first, chars.as_str());
    if !matches!(out.chars().last(), Some('.' | '!' | '?')) {
        out.push('.');
    }
    out
}

fn infer_category_and_importance(fact: &str, intent: &str) -> (&'static str, i64, bool, String) {
    let low = fact.to_lowercase();
    let is_rule = intent == "STANDING_RULE"
        || ["always respond", "never respond", "always reply", "never use", "always use bullet", "call me ", "address user as", "concise", "avoid corporate"]
            .iter()
            .any(|k| low.contains(k));
    if is_rule {
        let slug: String = low.chars().take(36).map(|c| if c.is_ascii_alphanumeric() { c } else { '_' }).collect();
        return ("rule", 5, true, format!("rule_{}", slug.trim_matches('_')));
    }
    if ["completed", "finished", "shipped", "deployed", "fixed", "failed", "submitted", "outcome"].iter().any(|k| low.contains(k)) {
        return ("task_outcome", 3, false, String::new());
    }
    if ["prefer", "prefers", "favorite", "dislike", "likes", "loves", "hates"].iter().any(|k| low.contains(k)) {
        return ("preference", 4, false, String::new());
    }
    if matches!(intent, "EXPLICIT_SAVE" | "CORRECTION")
        || ["primary", "stack", "always", "never", "rule", "must", "constraint", "budget"].iter().any(|k| low.contains(k))
    {
        let cat = if ["always", "never", "rule", "must", "constraint"].iter().any(|w| low.contains(w)) { "rule" } else { "fact" };
        return (cat, 4, false, String::new());
    }
    ("fact", 3, false, String::new())
}

fn resolve_correction_fact(new_clause: &str, target_fact: &str) -> String {
    let clean_new = anaphora_re().replace_all(new_clause, "").trim_matches(|c: char| " ,.;".contains(c)).to_string();
    let switch_re = Regex::new(r"(?i)(?:switched|moved|migrated|changed|upgraded|use|using)\s+(?:to\s+)?([A-Za-z0-9_+.# -]{2,60})$").unwrap();
    if let Some(m_sw) = switch_re.captures(&clean_new) {
        let new_entity = m_sw[1].trim_matches(|c: char| " .".contains(c));
        let old_re = Regex::new(r"(?i)^((?:User's|User)\s+[^.;]{3,60}?\s+(?:is|are|uses|prefers)\s+)(.+?)\.?$").unwrap();
        if let Some(m_old) = old_re.captures(target_fact.trim()) {
            return format!("{}{}.", &m_old[1], new_entity);
        }
    }
    distill_atomic_fact(if clean_new.is_empty() { new_clause } else { &clean_new })
}

fn secret_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)(?:\b(?:password|passwd|pwd|otp|cvv|pin\s+code|api[_\s-]*key|secret[_\s-]*key|access[_\s-]*token|auth[_\s-]*token|li_at|bearer)\s*(?:is|=|:)\s*\S+|\b(?:sk-[A-Za-z0-9]{16,}|nvapi-[A-Za-z0-9_\-]{16,}|AIza[0-9A-Za-z_\-]{20,}|ghp_[A-Za-z0-9]{20,}))").unwrap()
    })
}

pub fn contains_sensitive_secret(text: &str) -> bool {
    if secret_re().is_match(text) {
        return true;
    }
    let (_, hits) = crate::gateway::security::redact_secrets_from_output(text);
    !hits.is_empty()
}

fn is_meaningful_passive(text: &str) -> bool {
    let clean = text.trim();
    if clean.len() < 12 || chatter_re().is_match(clean) || clean.ends_with('?') {
        return false;
    }
    let low = clean.to_lowercase();
    [
        "i am ", "i'm ", "my ", "i work ", "i use ", "i prefer ", "i live ", "i study ",
        "we use ", "our stack ", "i switched ", "budget is", "deadline is", "project is",
        "working on ", "building ", "my goal ", "goal is ", "decided to ", "we decided ",
        "must not ", "never ", "always ", "constraint:",
    ]
    .iter()
    .any(|a| low.contains(a))
}

#[derive(Clone)]
pub struct MemoryExtractor {
    pub store: MemoryStore,
}

impl MemoryExtractor {
    pub fn new(store: MemoryStore) -> Self {
        Self { store }
    }

    pub fn find_top_candidates(
        &self,
        user_id: &str,
        query_text: &str,
        recent_context: &str,
        limit: usize,
    ) -> Vec<ScoredEpisodicMemory> {
        let has_ana = anaphora_re().is_match(query_text);
        let search_q = if has_ana && !recent_context.is_empty() {
            format!("{} {}", query_text, recent_context)
        } else {
            query_text.to_string()
        };
        let cands = self.store.search_episodic_memories(user_id, &search_q, limit, 0.22, 0.05);
        if !cands.is_empty() {
            return cands;
        }
        if has_ana {
            let expanded = format!("{} backend stack framework database service project", search_q);
            return self.store.search_episodic_memories(user_id, &expanded, limit, 0.18, 0.05);
        }
        Vec::new()
    }

    pub fn extract_and_apply(
        &self,
        user_id: &str,
        session_id: &str,
        user_message: &str,
        assistant_message: &str,
        recent_turns: &[SessionTurn],
    ) -> Vec<Value> {
        let iso = isolate_untrusted_content(user_message);
        if iso.flagged {
            return vec![json!({"action": "BLOCKED_INJECTION", "flags": iso.matched_rules})];
        }
        let clean_user = iso.safe_text.trim();
        if clean_user.is_empty() {
            return Vec::new();
        }

        let intent_info = detect_memory_intent(clean_user);
        let recent_ctx = recent_turns
            .iter()
            .rev()
            .take(6)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .map(|t| format!("{}: {}", t.role, t.content.chars().take(220).collect::<String>()))
            .collect::<Vec<_>>()
            .join("\n");

        let candidates = self.find_top_candidates(
            user_id,
            if intent_info.payload.is_empty() { clean_user } else { &intent_info.payload },
            &recent_ctx,
            3,
        );

        let mut results = Vec::new();

        if intent_info.intent == "FORGET" {
            if let Some(top) = candidates.first() {
                if self.store.delete_episodic_memory(&top.id, Some(user_id)) {
                    results.push(json!({"action": "DELETE", "deleted_id": top.id, "fact": top.fact}));
                }
            } else {
                let hits = self.store.search_episodic_memories(user_id, &intent_info.payload, 1, 0.25, 0.05);
                if let Some(h) = hits.first() {
                    if self.store.delete_episodic_memory(&h.id, Some(user_id)) {
                        results.push(json!({"action": "DELETE", "deleted_id": h.id, "fact": h.fact}));
                    }
                }
            }
            return results;
        }

        if intent_info.intent == "PASSIVE" && !is_meaningful_passive(clean_user) {
            let low_u = clean_user.to_lowercase();
            let low_a = assistant_message.to_lowercase();
            if ["completed", "deployed", "created", "scheduled", "submitted"].iter().any(|k| low_a.contains(k))
                && ["deploy", "submit", "create", "finish", "complete", "fix"].iter().any(|k| low_u.contains(k))
            {
                let fact_out = format!("User completed task request: {}.", clean_user.chars().take(120).collect::<String>());
                if let Ok(added) = self.store.add_episodic_memory(user_id, &fact_out, "task_outcome", 3, Some(session_id)) {
                    results.push(json!({"action": "ADD", "tier": "episodic", "memory": added}));
                }
            }
            return results;
        }

        let raw_fact = distill_atomic_fact(if intent_info.payload.is_empty() { clean_user } else { &intent_info.payload });
        if raw_fact.is_empty() {
            return results;
        }
        if crate::gateway::security::scan_text(&raw_fact).flagged
            || crate::gateway::security::scan_text(clean_user).flagged
        {
            results.push(json!({"action": "BLOCKED", "reason": "Memory poisoning attempt blocked by security scanner"}));
            return results;
        }
        if contains_sensitive_secret(clean_user) || contains_sensitive_secret(&raw_fact) {
            results.push(json!({"action": "SKIPPED_SECRET", "reason": "Refused to store password, token, OTP, or API key in memory"}));
            return results;
        }

        let (cat, imp, is_core, core_key) = infer_category_and_importance(&raw_fact, &intent_info.intent);
        if is_core && !core_key.is_empty() {
            if let Ok(core) = self.store.upsert_core_memory(user_id, &core_key, &raw_fact) {
                results.push(json!({"action": "ADD", "tier": "core", "memory": core}));
            }
            return results;
        }

        if let Some(top) = candidates.first() {
            let is_corr = intent_info.intent == "CORRECTION"
                || Regex::new(r"(?i)\b(?:switched|moved|migrated|changed|instead|actually|now use)\b").unwrap().is_match(clean_user);
            if is_corr {
                let updated_fact = resolve_correction_fact(&intent_info.payload, &top.fact);
                if let Ok(Some(upd)) = self.store.update_episodic_memory(
                    &top.id,
                    user_id,
                    &updated_fact,
                    Some(cat),
                    Some(imp.max(top.importance)),
                    Some(session_id),
                ) {
                    results.push(json!({"action": "UPDATE", "tier": "episodic", "memory": upd}));
                    return results;
                }
            }

            let new_t: HashSet<String> = tokenize_terms(&raw_fact).into_iter().collect();
            let old_t: HashSet<String> = tokenize_terms(&top.fact).into_iter().collect();
            let union = new_t.union(&old_t).count().max(1) as f64;
            let inter = new_t.intersection(&old_t).count() as f64;
            let overlap = inter / union;
            if overlap >= 0.72 || top.cosine_similarity >= 0.88 {
                return results; // NOOP duplicate or near-identical paraphrase
            }
            if overlap >= 0.55 && top.cosine_similarity >= 0.65 {
                if let Ok(Some(upd)) = self.store.update_episodic_memory(
                    &top.id,
                    user_id,
                    &raw_fact,
                    Some(cat),
                    Some(imp.max(top.importance)),
                    Some(session_id),
                ) {
                    results.push(json!({"action": "UPDATE", "tier": "episodic", "memory": upd}));
                    return results;
                }
            }
        }

        if let Ok(added) = self.store.add_episodic_memory(user_id, &raw_fact, cat, imp, Some(session_id)) {
            results.push(json!({"action": "ADD", "tier": "episodic", "memory": added}));
        }
        results
    }

    pub fn maybe_summarize_session(&self, user_id: &str, session_id: &str, window_size: usize) -> Option<String> {
        let (sum_rec, overflow) = self.store.get_session_messages_to_summarize(user_id, session_id, window_size);
        if overflow.is_empty() {
            return None;
        }
        let merged = Self::extractive_merge_summary(&sum_rec.summary, &overflow);
        let last_id = overflow.last().map(|m| m.id).unwrap_or(sum_rec.last_summarized_msg_id);
        let saved = self.store.upsert_session_summary(user_id, session_id, &merged, last_id);
        Some(saved.summary)
    }

    fn extractive_merge_summary(prior: &str, overflow: &[SessionTurn]) -> String {
        let mut kept = Vec::new();
        let mut seen = HashSet::new();
        let ws = Regex::new(r"\s+").unwrap();

        let mut push_line = |raw: &str| {
            let norm = ws.replace_all(raw.trim(), " ").to_string();
            if norm.is_empty() { return; }
            let low = norm.to_lowercase();
            if seen.insert(low) {
                kept.push(norm);
            }
        };

        for line in prior.lines() {
            push_line(line);
        }

        let salient = ["constraint", "must", "budget", "always", "never", "prefer", "stack", "deadline", "remember", "rule", "project", "goal", "requirement", "use "];
        for m in overflow {
            let text = ws.replace_all(m.content.trim(), " ").to_string();
            if text.is_empty() || chatter_re().is_match(&text) || contains_sensitive_secret(&text) {
                continue;
            }
            let low = text.to_lowercase();
            if m.role.eq_ignore_ascii_case("user") && (salient.iter().any(|k| low.contains(k)) || text.split_whitespace().count() >= 4) {
                push_line(&format!("- User noted: {}", text.chars().take(160).collect::<String>()));
            } else if m.role.eq_ignore_ascii_case("assistant") && ["saved", "confirmed", "scheduled", "constraint", "updated"].iter().any(|k| low.contains(k)) {
                push_line(&format!("- Assistant: {}", text.chars().take(130).collect::<String>()));
            }
        }

        if kept.is_empty() {
            return format!("- Discussed {} earlier turns.", overflow.len());
        }
        let joined = kept.join("\n");
        if joined.len() > 1400 && kept.len() > 12 {
            let mut trimmed = kept[..6].to_vec();
            trimmed.extend_from_slice(&kept[kept.len() - 6..]);
            return trimmed.join("\n").chars().take(1400).collect();
        }
        joined
    }
}
