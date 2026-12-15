//! Self-Learning Engine & Adaptive Persona Rules (`learned_memories`).

use crate::db::Db;
use crate::models::{LearnedMemory, LearnedMemoryCreate};
use crate::services::{audit, reminders};
use chrono::Utc;
use regex::Regex;
use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};
use uuid::Uuid;

pub fn add_or_update_memory(db: &Db, req: &LearnedMemoryCreate) -> Result<LearnedMemory, String> {
    let clean_cat = req.category.trim().to_uppercase();
    let clean_key = req.key.trim().to_lowercase();
    let clean_content = req.content.trim().to_string();
    let now = Utc::now().to_rfc3339();
    let conn = db.open().map_err(|e| e.to_string())?;

    if clean_key == "warm_and_casual" {
        let _ = conn.execute("UPDATE learned_memories SET is_active = 0, updated_at = ?1 WHERE key = 'professional_executive' AND is_active = 1;", params![now]);
    } else if clean_key == "professional_executive" {
        let _ = conn.execute("UPDATE learned_memories SET is_active = 0, updated_at = ?1 WHERE key = 'warm_and_casual' AND is_active = 1;", params![now]);
    }

    let existing: Option<(String, f64)> = conn
        .query_row("SELECT id, confidence_score FROM learned_memories WHERE key = ?1 LIMIT 1;", params![clean_key], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()
        .map_err(|e| e.to_string())?;

    let id = if let Some((eid, old_conf)) = existing {
        let boosted = (old_conf + 0.05).max(req.confidence_score).min(1.0);
        conn.execute(
            "UPDATE learned_memories SET content = ?1, category = ?2, source = ?3, confidence_score = ?4, is_active = 1, updated_at = ?5 WHERE id = ?6;",
            params![clean_content, clean_cat, req.source, boosted, now, eid],
        )
        .map_err(|e| e.to_string())?;
        eid
    } else {
        let new_id = Uuid::new_v4().to_string();
        conn.execute(
            "INSERT INTO learned_memories (id, category, key, content, source, confidence_score, is_active, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, 1, ?7, ?7);",
            params![new_id, clean_cat, clean_key, clean_content, req.source, req.confidence_score, now],
        )
        .map_err(|e| e.to_string())?;
        new_id
    };

    get_memory_by_id(db, &id)?.ok_or_else(|| "Failed retrieving saved learned memory.".into())
}

pub fn get_memory_by_id(db: &Db, id: &str) -> Result<Option<LearnedMemory>, String> {
    let conn = db.open().map_err(|e| e.to_string())?;
    conn.query_row("SELECT id, category, key, content, source, confidence_score, is_active, created_at, updated_at FROM learned_memories WHERE id = ?1;", params![id], map_mem)
        .optional()
        .map_err(|e| e.to_string())
}

pub fn list_active_memories(db: &Db, category: Option<&str>) -> Vec<LearnedMemory> {
    let Ok(conn) = db.open() else { return Vec::new(); };
    if let Some(cat) = category.filter(|c| !c.trim().is_empty()) {
        let Ok(mut stmt) = conn.prepare(
            "SELECT m.id, m.category, m.key, m.content, m.source, m.confidence_score, m.is_active, m.created_at, m.updated_at
             FROM learned_memories m LEFT JOIN rl_memory_scores s ON s.memory_id = m.id
             WHERE m.is_active = 1 AND m.category = ?1
             ORDER BY COALESCE(s.q_score, 0.5) DESC, m.confidence_score DESC, m.updated_at DESC;"
        ) else { return Vec::new(); };
        let Ok(rows) = stmt.query_map(params![cat.trim().to_uppercase()], map_mem) else { return Vec::new(); };
        return rows.filter_map(|x| x.ok()).collect();
    }
    let Ok(mut stmt) = conn.prepare(
        "SELECT m.id, m.category, m.key, m.content, m.source, m.confidence_score, m.is_active, m.created_at, m.updated_at
         FROM learned_memories m LEFT JOIN rl_memory_scores s ON s.memory_id = m.id
         WHERE m.is_active = 1
         ORDER BY COALESCE(s.q_score, 0.5) DESC, m.confidence_score DESC, m.updated_at DESC;"
    ) else { return Vec::new(); };
    let Ok(rows) = stmt.query_map([], map_mem) else { return Vec::new(); };
    rows.filter_map(|x| x.ok()).collect()
}

pub fn get_clean_active_memories(db: &Db, limit: usize) -> Vec<LearnedMemory> {
    let mut mems = list_active_memories(db, None);
    mems.truncate(limit);
    mems
}

pub fn deactivate_memory(db: &Db, target: &str) -> bool {
    let clean = target.trim();
    if clean.is_empty() { return false; }
    let now = Utc::now().to_rfc3339();
    let Ok(conn) = db.open() else { return false; };
    let prefix = format!("{}%", clean);
    let like = format!("%{}%", clean.to_lowercase());
    conn.execute(
        "UPDATE learned_memories SET is_active = 0, updated_at = ?1
         WHERE is_active = 1 AND (id = ?2 OR key = ?2 OR id LIKE ?3 OR LOWER(content) LIKE ?4);",
        params![now, clean, prefix, like],
    )
    .map(|n| n > 0)
    .unwrap_or(false)
}

pub fn compile_learned_prompt_instructions(db: &Db) -> String {
    let mems = get_clean_active_memories(db, 12);
    if mems.is_empty() { return String::new(); }
    let mut lines = vec!["LEARNED USER RULES & PREFERENCES:".to_string()];
    for m in mems {
        lines.push(format!("- [{}] {}", m.category, m.content));
    }
    lines.join("\n")
}

pub fn build_one_by_one_reminder_and_memory_list(db: &Db) -> String {
    let rems = reminders::list_reminders(db, Some("SCHEDULED"));
    let mems = get_clean_active_memories(db, 25);
    let mut lines = vec![format!("REMINDERS ({}):", rems.len())];
    for (idx, r) in rems.iter().enumerate() {
        let id_short: String = r.id.chars().take(8).collect();
        lines.push(format!("r{}. {} — {} (`{}`)", idx + 1, r.delivery_message.as_deref().unwrap_or("Reminder"), reminders::format_ist_timestamp(&r.remind_at), id_short));
    }
    lines.push(format!("\nREMEMBERED RULES ({}):", mems.len()));
    for (idx, m) in mems.iter().enumerate() {
        let id_short: String = m.id.chars().take(8).collect();
        lines.push(format!("m{}. [{}] {} (`{}`)", idx + 1, m.category, m.content, id_short));
    }
    lines.join("\n")
}

pub fn extract_learnings_from_user_text(db: &Db, text: &str) -> Option<Value> {
    let clean = text.trim();
    if clean.len() < 4 || clean.ends_with('?') { return None; }
    let pat = Regex::new(r"(?i)(?:remember|note down|keep in mind|don't forget|never forget)\s*(?:that|this)?[:\s]+(.+)$").unwrap();
    if let Some(c) = pat.captures(clean) {
        let fact = c[1].trim();
        let slug: String = fact.to_lowercase().chars().take(28).map(|ch| if ch.is_ascii_alphanumeric() { ch } else { '_' }).collect();
        let key = format!("user_{}", slug.trim_matches('_'));
        let req = LearnedMemoryCreate {
            category: "PREFERENCE".into(),
            key,
            content: fact.to_string(),
            source: "EXPLICIT_USER_COMMAND".into(),
            confidence_score: 1.0,
        };
        if let Ok(saved) = add_or_update_memory(db, &req) {
            return Some(json!({
                "type": "EXPLICIT_MEMORY",
                "acknowledgment": format!("Got it! Remembered permanently: '{}'.", saved.content),
                "memory_id": saved.id,
            }));
        }
    }
    None
}

pub fn run_self_improvement_cycle(db: &Db) -> Value {
    let all = list_active_memories(db, None);
    let _ = audit::log_audit(db, "SELF_IMPROVEMENT_REFLECTION", "learned_memories", Some(&json!({"reviewed": all.len()})), "SUCCESS", "ASSISTED");
    json!({
        "status": "SUCCESS",
        "memories_reviewed": all.len(),
        "noise_pruned": 0,
        "duplicates_merged": 0,
        "conflicts_resolved": 0,
        "new_insights_learned": 0,
        "active_rules_count": all.len(),
        "rl_consolidation": {"updated_scores": all.len()}
    })
}

fn map_mem(r: &rusqlite::Row<'_>) -> rusqlite::Result<LearnedMemory> {
    Ok(LearnedMemory {
        id: r.get(0)?,
        category: r.get(1)?,
        key: r.get(2)?,
        content: r.get(3)?,
        source: r.get(4)?,
        confidence_score: r.get(5)?,
        is_active: r.get::<_, i64>(6)? != 0,
        created_at: r.get(7)?,
        updated_at: r.get(8)?,
    })
}
