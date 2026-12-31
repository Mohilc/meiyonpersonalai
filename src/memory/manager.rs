//! Unified MemoryManager coordinating Pre-Inference Retrieval & Post-Inference Extraction/Summarization.

use crate::db::Db;
use crate::memory::extractor::{detect_memory_intent, MemoryExtractor};
use crate::memory::retriever::{MemoryRetriever, RetrievedMemoryBundle};
use crate::memory::store::MemoryStore;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PreparedMemoryContext {
    pub user_id: String,
    pub session_id: String,
    pub explicit_trigger: bool,
    pub sync_write_decisions: Vec<Value>,
    pub bundle: RetrievedMemoryBundle,
}

#[derive(Clone)]
pub struct MemoryManager {
    pub store: MemoryStore,
    pub extractor: MemoryExtractor,
    pub retriever: MemoryRetriever,
    pub window_size: usize,
}

impl MemoryManager {
    pub fn default_window_size() -> usize {
        std::env::var("MEIYON_MEMORY_WINDOW")
            .ok()
            .and_then(|v| v.trim().parse::<usize>().ok())
            .map(|n| n.clamp(8, 50))
            .unwrap_or(20)
    }

    pub fn new(db: Db) -> Self {
        let store = MemoryStore::new(db);
        let extractor = MemoryExtractor::new(store.clone());
        let retriever = MemoryRetriever::new(store.clone());
        Self {
            store,
            extractor,
            retriever,
            window_size: Self::default_window_size(),
        }
    }

    pub fn prepare_context(
        &self,
        user_id: &str,
        session_id: &str,
        user_message: &str,
        top_k: usize,
        similarity_threshold: f64,
    ) -> PreparedMemoryContext {
        let uid = if user_id.trim().is_empty() { "default" } else { user_id.trim() };
        let sid = if session_id.trim().is_empty() { "default" } else { session_id.trim() };
        let intent_info = detect_memory_intent(user_message);
        let recent_before = self.store.get_recent_session_messages(uid, sid, self.window_size);

        let sync_decisions = if intent_info.sync_required {
            self.extractor.extract_and_apply(uid, sid, user_message, "", &recent_before)
        } else {
            Vec::new()
        };

        let bundle = self.retriever.retrieve_bundle(uid, sid, user_message, top_k, similarity_threshold, self.window_size);
        PreparedMemoryContext {
            user_id: uid.to_string(),
            session_id: sid.to_string(),
            explicit_trigger: intent_info.sync_required,
            sync_write_decisions: sync_decisions,
            bundle,
        }
    }

    pub fn process_turn(
        &self,
        user_id: &str,
        session_id: &str,
        user_message: &str,
        assistant_message: &str,
        sync_write_done: bool,
        background_extract: bool,
    ) -> Value {
        let uid = if user_id.trim().is_empty() { "default" } else { user_id.trim() };
        let sid = if session_id.trim().is_empty() { "default" } else { session_id.trim() };
        let recent_before = self.store.get_recent_session_messages(uid, sid, self.window_size);

        let u_id = self.store.append_session_message(uid, sid, "user", user_message);
        let a_id = if !assistant_message.trim().is_empty() {
            self.store.append_session_message(uid, sid, "assistant", assistant_message)
        } else {
            0
        };

        let summary_opt = self.extractor.maybe_summarize_session(uid, sid, self.window_size);
        let mut extracted = Vec::new();
        if !sync_write_done && !user_message.trim().is_empty() {
            if background_extract {
                let ext = self.extractor.clone();
                let u = uid.to_string();
                let s = sid.to_string();
                let um = user_message.to_string();
                let am = assistant_message.to_string();
                std::thread::spawn(move || {
                    let _ = ext.extract_and_apply(&u, &s, &um, &am, &recent_before);
                });
            } else {
                extracted = self.extractor.extract_and_apply(uid, sid, user_message, assistant_message, &recent_before);
            }
        }

        json!({
            "user_msg_id": u_id,
            "assistant_msg_id": a_id,
            "summarized": summary_opt.is_some(),
            "summary": summary_opt,
            "extracted": extracted,
        })
    }

    pub fn save_explicit_memory(
        &self,
        user_id: &str,
        fact: &str,
        category: &str,
        importance: i64,
        is_core: bool,
        key: &str,
        session_id: Option<&str>,
    ) -> Result<Value, String> {
        let sec = crate::gateway::security::scan_text(fact);
        if sec.flagged {
            return Err(format!(
                "Security Policy Violation: Memory write blocked due to injection patterns ({:?}).",
                sec.matched_rules
            ));
        }
        if crate::memory::extractor::contains_sensitive_secret(fact) {
            return Err("Security Policy Violation: Refused to store secrets, passwords, OTPs, or tokens in memory.".into());
        }
        if is_core {
            let auto_key: String;
            let ck = if key.trim().is_empty() { auto_key = fact.chars().take(32).collect(); auto_key.as_str() } else { key };
            let rec = self.store.upsert_core_memory(user_id, ck, fact)?;
            return Ok(json!({"action": "ADD", "tier": "core", "memory": rec}));
        }
        let cands = self.extractor.find_top_candidates(user_id, fact, "", 3);
        let new_terms: std::collections::HashSet<String> = crate::memory::store::tokenize_terms(fact).into_iter().collect();
        let low_fact = fact.to_lowercase();
        let has_correction_cue = ["actually", "switched", "instead", "changed to", "moved to", "migrated to", "now uses", "now is", "updated to"]
            .iter()
            .any(|k| low_fact.contains(k));
        if let Some(top) = cands.first() {
            let old_terms: std::collections::HashSet<String> = crate::memory::store::tokenize_terms(&top.fact).into_iter().collect();
            let shared = new_terms.intersection(&old_terms).count();
            let denom = new_terms.len().min(old_terms.len()).max(1) as f64;
            let lex_overlap = shared as f64 / denom;
            let should_update = top.cosine_similarity >= 0.72
                || (shared >= 2 && lex_overlap >= 0.60)
                || (has_correction_cue && shared >= 2 && top.cosine_similarity >= 0.45);
            if should_update {
                if let Some(upd) = self.store.update_episodic_memory(&top.id, user_id, fact, Some(category), Some(importance), session_id)? {
                    return Ok(json!({"action": "UPDATE", "tier": "episodic", "memory": upd}));
                }
            }
        }
        let added = self.store.add_episodic_memory(user_id, fact, category, importance, session_id)?;
        Ok(json!({"action": "ADD", "tier": "episodic", "memory": added}))
    }
}
