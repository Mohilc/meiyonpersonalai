//! 3-Tier SQLite WAL Storage & Hybrid Vector+Recency+Importance Retrieval for Meiyon Memory.

use crate::db::Db;
use chrono::{DateTime, Utc};
use regex::Regex;
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use uuid::Uuid;

pub const VALID_CATEGORIES: &[&str] = &["preference", "fact", "rule", "task_outcome"];
const EMBED_DIM: usize = 256;

const STOPWORDS: &[&str] = &[
    "the", "is", "are", "was", "were", "a", "an", "and", "or", "for", "to", "of", "in",
    "on", "at", "by", "with", "me", "my", "i", "you", "your", "it", "this", "that",
    "from", "be", "have", "has", "do", "does", "did", "can", "could", "will", "would",
    "should", "please", "tell", "about", "what", "which", "who", "how", "when", "where",
    "actually", "remember", "forget", "save", "note", "user", "using", "use", "uses",
];

const CONCEPT_CLUSTERS: &[(&str, &[&str])] = &[
    ("_c_backend_service", &["backend", "server", "api", "service", "microservice", "endpoint", "gateway"]),
    ("_c_tech_stack", &["stack", "framework", "tech", "language", "runtime", "library", "engine"]),
    ("_c_backend_tech", &["fastapi", "rust", "python", "axum", "tokio", "django", "flask", "node", "express", "typescript", "go"]),
    ("_c_database", &["supabase", "postgres", "postgresql", "pgvector", "sqlite", "mysql", "redis", "mongodb", "database", "db"]),
    ("_c_preference_rule", &["prefer", "preference", "favorite", "always", "never", "rule", "style", "tone", "constraint", "avoid"]),
    ("_c_task_outcome", &["task", "completed", "finished", "failed", "deployed", "outcome", "result", "fixed", "shipped"]),
    ("_c_academic", &["college", "attendance", "exam", "assignment", "subject", "semester", "mbccet", "btech", "test", "quiz", "class", "lecture"]),
    ("_c_career", &["job", "internship", "resume", "application", "recruiter", "interview", "company", "offer", "role", "hiring"]),
    ("_c_robotics", &["drone", "uav", "yolo", "tensorrt", "robotics", "vision", "gstreamer", "telemetry", "edge"]),
    ("_c_location", &["live", "city", "home", "address", "location", "where", "kerala", "india", "campus"]),
    ("_c_schedule", &["schedule", "calendar", "time", "morning", "night", "daily", "routine", "reminder", "meeting", "deadline"]),
    ("_c_identity_family", &["name", "call", "birthday", "born", "family", "father", "dad", "mother", "mom", "brother", "sister", "friend"]),
    ("_c_contact", &["email", "gmail", "phone", "number", "contact", "linkedin", "github", "telegram"]),
    ("_c_ui_theme", &["dark", "light", "theme", "mode", "format", "short", "concise", "brief", "bullet", "language"]),
    ("_c_deploy_cloud", &["render", "docker", "fly", "flyio", "huggingface", "cloud", "deploy", "deployment", "container", "hosting"]),
    ("_c_memory_rag", &["memory", "remember", "recall", "rag", "jev", "okf", "graph", "embedding", "vector", "knowledge", "relation"]),
    ("_c_qec_zoo", &["eczoo", "quantum", "qubit", "qubits", "stabilizer", "css", "lattice", "decoder", "error", "correction", "topological", "codetree"]),
];

/// Unicode-aware tokenizer supporting English + all 35+ world scripts (Hindi, Malayalam, Tamil, Arabic, CJK, Cyrillic, etc.).
pub fn tokenize_terms(text: &str) -> Vec<String> {
    let low = text.to_lowercase();
    let mut out = Vec::new();
    let mut cur = String::new();
    for ch in low.chars() {
        if ch.is_alphanumeric() {
            cur.push(ch);
        } else if !cur.is_empty() {
            if cur.chars().count() >= 2 && !STOPWORDS.contains(&cur.as_str()) {
                out.push(std::mem::take(&mut cur));
            } else {
                cur.clear();
            }
        }
    }
    if !cur.is_empty() && cur.chars().count() >= 2 && !STOPWORDS.contains(&cur.as_str()) {
        out.push(cur);
    }
    out
}

fn fnv1a(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

pub fn embed_text(text: &str) -> Vec<f32> {
    let mut vec = vec![0.0_f32; EMBED_DIM];
    let tokens = tokenize_terms(text);
    let tok_set: HashSet<&str> = tokens.iter().map(|s| s.as_str()).collect();

    let mut add_feat = |feat: &str, weight: f32| {
        let h = fnv1a(feat.as_bytes());
        let sign = if (h >> 8) & 1 == 0 { 1.0 } else { -1.0 };
        vec[(h as usize) % EMBED_DIM] += sign * weight;
    };

    for i in 0..tokens.len() {
        let tok = &tokens[i];
        add_feat(&format!("w:{}", tok), 2.4);
        let chars: Vec<char> = tok.chars().collect();
        if chars.len() >= 4 {
            for win in chars.windows(3) {
                let g: String = win.iter().collect();
                add_feat(&format!("g:{}", g), 0.55);
            }
        }
        if i + 1 < tokens.len() {
            add_feat(&format!("b:{}_{}", tok, tokens[i + 1]), 1.5);
        }
    }

    for (tag, kws) in CONCEPT_CLUSTERS {
        if kws.iter().any(|k| tok_set.contains(k)) {
            add_feat(&format!("c:{}", tag), 2.8);
        }
    }

    let norm = vec.iter().map(|v| v * v).sum::<f32>().sqrt();
    if norm > 0.0 {
        for v in &mut vec {
            *v = ((*v / norm) * 1_000_000.0).round() / 1_000_000.0;
        }
    }
    vec
}

pub fn cosine_similarity(a: &[f32], b: &[f32]) -> f32 {
    if a.is_empty() || a.len() != b.len() {
        return 0.0;
    }
    let sim: f32 = a.iter().zip(b.iter()).map(|(x, y)| x * y).sum();
    sim.clamp(0.0, 1.0)
}

fn recency_decay(updated_at: &str, half_life_days: f64) -> f64 {
    let Ok(dt) = DateTime::parse_from_rfc3339(updated_at) else {
        return 0.5;
    };
    let age_secs = (Utc::now() - dt.with_timezone(&Utc)).num_seconds().max(0) as f64;
    let age_days = age_secs / 86400.0;
    (-age_days / half_life_days).exp().clamp(0.0, 1.0)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CoreMemory {
    pub id: String,
    pub user_id: String,
    pub key: String,
    pub value: String,
    pub updated_at: String,
}

fn default_confidence() -> f64 {
    0.85
}
fn default_emb_ver() -> i64 {
    1
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EpisodicMemory {
    pub id: String,
    pub user_id: String,
    pub fact: String,
    pub category: String,
    pub importance: i64,
    pub source_session_id: Option<String>,
    #[serde(default)]
    pub source_message_id: Option<i64>,
    #[serde(default = "default_confidence")]
    pub confidence: f64,
    #[serde(default = "default_emb_ver")]
    pub embedding_version: i64,
    #[serde(default)]
    pub access_count: i64,
    #[serde(default)]
    pub last_accessed_at: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScoredEpisodicMemory {
    pub id: String,
    pub user_id: String,
    pub fact: String,
    pub category: String,
    pub importance: i64,
    pub source_session_id: Option<String>,
    #[serde(default)]
    pub access_count: i64,
    #[serde(default)]
    pub tags: Vec<String>,
    pub created_at: String,
    pub updated_at: String,
    pub cosine_similarity: f64,
    pub recency_decay: f64,
    pub normalized_importance: f64,
    pub score: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryRelation {
    pub id: String,
    pub user_id: String,
    pub source_id: String,
    pub target_id: String,
    pub relation_type: String,
    pub detail: String,
    pub weight: f64,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RelatedMemoryHit {
    pub memory: EpisodicMemory,
    pub relation_type: String,
    pub detail: String,
    pub weight: f64,
    pub via_fact_id: String,
}

pub fn derive_fact_tags(fact: &str, category: &str) -> Vec<String> {
    let terms = tokenize_terms(fact);
    let term_set: HashSet<&str> = terms.iter().map(|s| s.as_str()).collect();
    let mut tags: Vec<String> = Vec::new();
    let cat = category.trim().to_lowercase();
    if !cat.is_empty() {
        tags.push(cat);
    }
    for (cluster, kws) in CONCEPT_CLUSTERS {
        if kws.iter().any(|k| term_set.contains(k)) {
            let clean = cluster.trim_start_matches("_c_").to_string();
            if !tags.contains(&clean) {
                tags.push(clean);
            }
        }
    }
    for t in terms {
        if t.chars().count() >= 3 && !tags.contains(&t) {
            tags.push(t);
        }
        if tags.len() >= 8 {
            break;
        }
    }
    tags
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionSummary {
    pub session_id: String,
    pub user_id: String,
    pub summary: String,
    pub last_summarized_msg_id: i64,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConversationRecord {
    pub id: String,
    pub user_id: String,
    pub title: String,
    pub platform: String,
    pub is_archived: bool,
    pub message_count: i64,
    pub last_message_preview: String,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionTurn {
    pub id: i64,
    #[serde(default)]
    pub message_uid: Option<String>,
    pub session_id: String,
    pub user_id: String,
    pub role: String,
    pub content: String,
    #[serde(default)]
    pub client_message_id: Option<String>,
    #[serde(default = "default_turn_status")]
    pub status: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncTombstone {
    pub entity_type: String,
    pub entity_id: String,
    pub user_id: String,
    pub deleted_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct TaskStateRecord {
    pub user_id: String,
    pub conversation_id: String,
    pub pending_question: String,
    #[serde(default)]
    pub options: Vec<String>,
    pub selected_option: String,
    pub next_step: String,
    pub status: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryJobRecord {
    pub id: String,
    pub user_id: String,
    pub session_id: String,
    pub user_msg_id: i64,
    pub idempotency_key: String,
    pub user_message: String,
    pub assistant_message: String,
    pub status: String,
    pub attempts: i64,
    pub max_attempts: i64,
    pub last_error: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TurnSearchHit {
    pub turn_id: i64,
    pub session_id: String,
    pub role: String,
    pub content: String,
    pub bm25_rank: f64,
}

fn default_turn_status() -> String {
    "completed".to_string()
}

#[derive(Clone)]
pub struct MemoryStore {
    pub db: Db,
}

impl MemoryStore {
    pub fn new(db: Db) -> Self {
        Self { db }
    }

    fn clean_uid(uid: &str) -> String {
        let t = uid.trim();
        if t.is_empty() { "default".to_string() } else { t.to_string() }
    }

    fn clean_sid(sid: &str) -> String {
        let t = sid.trim();
        if t.is_empty() { "default".to_string() } else { t.to_string() }
    }

    pub fn upsert_core_memory(&self, user_id: &str, key: &str, value: &str) -> Result<CoreMemory, String> {
        let uid = Self::clean_uid(user_id);
        let slug_re = Regex::new(r"[^a-z0-9_.-]+").unwrap();
        let ck = slug_re.replace_all(&key.trim().to_lowercase(), "_").trim_matches('_').to_string();
        let clean_key = if ck.is_empty() { "rule".to_string() } else { ck };
        let clean_val = value.trim().to_string();
        if clean_val.is_empty() {
            return Err("Core memory value cannot be empty.".into());
        }
        let now = Utc::now().to_rfc3339();
        let conn = self.db.open().map_err(|e| e.to_string())?;
        let existing: Option<String> = conn
            .query_row(
                "SELECT id FROM core_memories WHERE user_id = ?1 AND key = ?2;",
                params![uid, clean_key],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| e.to_string())?;

        let mem_id = if let Some(id) = existing {
            conn.execute(
                "UPDATE core_memories SET value = ?1, updated_at = ?2 WHERE id = ?3;",
                params![clean_val, now, id],
            )
            .map_err(|e| e.to_string())?;
            id
        } else {
            let id = Uuid::new_v4().to_string();
            conn.execute(
                "INSERT INTO core_memories (id, user_id, key, value, updated_at) VALUES (?1, ?2, ?3, ?4, ?5);",
                params![id, uid, clean_key, clean_val, now],
            )
            .map_err(|e| e.to_string())?;
            id
        };

        Ok(CoreMemory { id: mem_id, user_id: uid, key: clean_key, value: clean_val, updated_at: now })
    }

    pub fn get_core_memories(&self, user_id: &str) -> Vec<CoreMemory> {
        let uid = Self::clean_uid(user_id);
        let Ok(conn) = self.db.open() else { return Vec::new(); };
        let Ok(mut stmt) = conn.prepare(
            "SELECT id, user_id, key, value, updated_at FROM core_memories WHERE user_id = ?1 ORDER BY updated_at ASC;"
        ) else { return Vec::new(); };
        let Ok(rows) = stmt.query_map(params![uid], |r| {
            Ok(CoreMemory {
                id: r.get(0)?,
                user_id: r.get(1)?,
                key: r.get(2)?,
                value: r.get(3)?,
                updated_at: r.get(4)?,
            })
        }) else { return Vec::new(); };
        rows.filter_map(|x| x.ok()).collect()
    }

    pub fn delete_core_memory(&self, id_or_key: &str, user_id: Option<&str>) -> bool {
        let target = id_or_key.trim();
        if target.is_empty() { return false; }
        let Ok(mut conn) = self.db.open() else { return false; };
        let Ok(tx) = conn.transaction() else { return false; };
        let rows: Vec<(String, String, String)> = if let Some(uid) = user_id {
            let Ok(mut st) = tx.prepare("SELECT id, user_id, key FROM core_memories WHERE user_id = ?1 AND (id = ?2 OR LOWER(key) = LOWER(?2));") else { return false; };
            let Ok(iter) = st.query_map(params![uid, target], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))) else { return false; };
            iter.filter_map(|x| x.ok()).collect()
        } else {
            let Ok(mut st) = tx.prepare("SELECT id, user_id, key FROM core_memories WHERE id = ?1 OR LOWER(key) = LOWER(?1);") else { return false; };
            let Ok(iter) = st.query_map(params![target], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))) else { return false; };
            iter.filter_map(|x| x.ok()).collect()
        };
        if rows.is_empty() {
            return false;
        }
        let now = Utc::now().to_rfc3339();
        for (id, uid, key) in rows {
            let _ = tx.execute("DELETE FROM core_memories WHERE id = ?1 AND user_id = ?2;", params![id, uid]);
            let _ = tx.execute(
                "INSERT INTO sync_tombstones (entity_type, entity_id, user_id, deleted_at)
                 VALUES ('core', ?1, ?2, ?3)
                 ON CONFLICT(entity_type, entity_id, user_id) DO UPDATE SET deleted_at = excluded.deleted_at;",
                params![id, uid, now],
            );
            let _ = tx.execute(
                "INSERT INTO sync_tombstones (entity_type, entity_id, user_id, deleted_at)
                 VALUES ('core_key', ?1, ?2, ?3)
                 ON CONFLICT(entity_type, entity_id, user_id) DO UPDATE SET deleted_at = excluded.deleted_at;",
                params![key.to_lowercase(), uid, now],
            );
        }
        tx.commit().is_ok()
    }

    pub fn add_episodic_memory(
        &self,
        user_id: &str,
        fact: &str,
        category: &str,
        importance: i64,
        source_session_id: Option<&str>,
    ) -> Result<EpisodicMemory, String> {
        self.add_episodic_memory_with_provenance(user_id, fact, category, importance, source_session_id, None, 0.85)
    }

    pub fn add_episodic_memory_with_provenance(
        &self,
        user_id: &str,
        fact: &str,
        category: &str,
        importance: i64,
        source_session_id: Option<&str>,
        source_message_id: Option<i64>,
        confidence: f64,
    ) -> Result<EpisodicMemory, String> {
        let uid = Self::clean_uid(user_id);
        let clean_fact = fact.trim().to_string();
        if clean_fact.is_empty() {
            return Err("Episodic memory fact cannot be empty.".into());
        }
        let cat_low = category.trim().to_lowercase();
        let clean_cat = if VALID_CATEGORIES.contains(&cat_low.as_str()) {
            cat_low
        } else {
            "fact".to_string()
        };
        let clean_imp = importance.clamp(1, 5);
        let clean_conf = confidence.clamp(0.1, 1.0);
        let emb_json = serde_json::to_string(&embed_text(&clean_fact)).unwrap_or_else(|_| "[]".into());
        let tags_vec = derive_fact_tags(&clean_fact, &clean_cat);
        let tags_json = serde_json::to_string(&tags_vec).unwrap_or_else(|_| "[]".into());
        let now = Utc::now().to_rfc3339();
        let mem_id = Uuid::new_v4().to_string();

        let conn = self.db.open().map_err(|e| e.to_string())?;
        conn.execute(
            "INSERT INTO episodic_memories (id, user_id, fact, category, importance, embedding, embedding_version, source_session_id, source_message_id, confidence, access_count, last_accessed_at, tags, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, 1, ?7, ?8, ?9, 0, NULL, ?10, ?11, ?12);",
            params![mem_id, uid, clean_fact, clean_cat, clean_imp, emb_json, source_session_id, source_message_id, clean_conf, tags_json, now, now],
        )
        .map_err(|e| e.to_string())?;

        self.auto_link_related_memories(&uid, &mem_id, &clean_fact, &clean_cat);

        Ok(EpisodicMemory {
            id: mem_id,
            user_id: uid,
            fact: clean_fact,
            category: clean_cat,
            importance: clean_imp,
            source_session_id: source_session_id.map(str::to_string),
            source_message_id,
            confidence: clean_conf,
            embedding_version: 1,
            access_count: 0,
            last_accessed_at: None,
            tags: tags_vec,
            created_at: now.clone(),
            updated_at: now,
        })
    }

    pub fn update_episodic_memory(
        &self,
        memory_id: &str,
        user_id: &str,
        new_fact: &str,
        category: Option<&str>,
        importance: Option<i64>,
        source_session_id: Option<&str>,
    ) -> Result<Option<EpisodicMemory>, String> {
        let uid = Self::clean_uid(user_id);
        let clean_fact = new_fact.trim().to_string();
        if clean_fact.is_empty() {
            return Err("Updated fact cannot be empty.".into());
        }
        let conn = self.db.open().map_err(|e| e.to_string())?;
        let existing: Option<(String, i64, Option<String>, i64, Option<String>, String)> = conn
            .query_row(
                "SELECT category, importance, source_session_id, COALESCE(access_count, 0), last_accessed_at, created_at
                 FROM episodic_memories WHERE id = ?1 AND user_id = ?2;",
                params![memory_id, uid],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
            )
            .optional()
            .map_err(|e| e.to_string())?;

        let Some((old_cat, old_imp, old_src, acc_cnt, last_acc, created_at)) = existing else {
            return Ok(None);
        };
        let final_cat = category
            .map(|c| c.trim().to_lowercase())
            .filter(|c| VALID_CATEGORIES.contains(&c.as_str()))
            .unwrap_or(old_cat);
        let final_imp = importance.unwrap_or(old_imp).clamp(1, 5);
        let final_src = source_session_id.map(str::to_string).or(old_src);
        let emb_json = serde_json::to_string(&embed_text(&clean_fact)).unwrap_or_else(|_| "[]".into());
        let tags_vec = derive_fact_tags(&clean_fact, &final_cat);
        let tags_json = serde_json::to_string(&tags_vec).unwrap_or_else(|_| "[]".into());
        let now = Utc::now().to_rfc3339();

        conn.execute(
            "UPDATE episodic_memories
             SET fact = ?1, category = ?2, importance = ?3, embedding = ?4, source_session_id = ?5, tags = ?6, updated_at = ?7
             WHERE id = ?8 AND user_id = ?9;",
            params![clean_fact, final_cat, final_imp, emb_json, final_src, tags_json, now, memory_id, uid],
        )
        .map_err(|e| e.to_string())?;

        self.auto_link_related_memories(&uid, memory_id, &clean_fact, &final_cat);

        Ok(Some(EpisodicMemory {
            id: memory_id.to_string(),
            user_id: uid,
            fact: clean_fact,
            category: final_cat,
            importance: final_imp,
            source_session_id: final_src,
            source_message_id: None,
            confidence: 0.9,
            embedding_version: 1,
            access_count: acc_cnt,
            last_accessed_at: last_acc,
            tags: tags_vec,
            created_at,
            updated_at: now,
        }))
    }

    pub fn delete_episodic_memory(&self, memory_id: &str, user_id: Option<&str>) -> bool {
        let target = memory_id.trim();
        if target.is_empty() { return false; }
        let Ok(mut conn) = self.db.open() else { return false; };
        let Ok(tx) = conn.transaction() else { return false; };
        let prefix = format!("{}%", target);
        let ids: Vec<(String, String)> = if let Some(uid) = user_id {
            let Ok(mut st) = tx.prepare("SELECT id, user_id FROM episodic_memories WHERE user_id = ?1 AND (id = ?2 OR id LIKE ?3);") else { return false; };
            let Ok(iter) = st.query_map(params![uid, target, prefix], |r| Ok((r.get(0)?, r.get(1)?))) else { return false; };
            iter.filter_map(|x| x.ok()).collect()
        } else {
            let Ok(mut st) = tx.prepare("SELECT id, user_id FROM episodic_memories WHERE id = ?1 OR id LIKE ?2;") else { return false; };
            let Ok(iter) = st.query_map(params![target, prefix], |r| Ok((r.get(0)?, r.get(1)?))) else { return false; };
            iter.filter_map(|x| x.ok()).collect()
        };
        if ids.is_empty() {
            return false;
        }
        let now = Utc::now().to_rfc3339();
        for (id, uid) in ids {
            let _ = tx.execute(
                "DELETE FROM memory_relations WHERE user_id = ?1 AND (source_id = ?2 OR target_id = ?2);",
                params![uid, id],
            );
            let _ = tx.execute(
                "DELETE FROM episodic_memories WHERE user_id = ?1 AND id = ?2;",
                params![uid, id],
            );
            let _ = tx.execute(
                "INSERT INTO sync_tombstones (entity_type, entity_id, user_id, deleted_at)
                 VALUES ('episodic', ?1, ?2, ?3)
                 ON CONFLICT(entity_type, entity_id, user_id) DO UPDATE SET deleted_at = excluded.deleted_at;",
                params![id, uid, now],
            );
        }
        tx.commit().is_ok()
    }

    pub fn delete_memory_by_id(&self, id_or_key: &str, user_id: Option<&str>) -> bool {
        self.delete_episodic_memory(id_or_key, user_id) || self.delete_core_memory(id_or_key, user_id)
    }

    pub fn add_memory_relation(
        &self,
        user_id: &str,
        source_id: &str,
        target_id: &str,
        relation_type: &str,
        detail: &str,
        weight: f64,
    ) -> Result<MemoryRelation, String> {
        let uid = Self::clean_uid(user_id);
        let src = source_id.trim().to_string();
        let tgt = target_id.trim().to_string();
        if src.is_empty() || tgt.is_empty() || src == tgt {
            return Err("Invalid source/target memory relation IDs.".into());
        }
        let rtype = if matches!(relation_type, "parent" | "cousin" | "supersedes" | "depends_on") {
            relation_type.to_string()
        } else {
            "cousin".to_string()
        };
        let w = weight.clamp(0.1, 1.0);
        let now = Utc::now().to_rfc3339();
        let id = Uuid::new_v4().to_string();
        let clean_detail: String = detail.trim().chars().take(180).collect();
        let conn = self.db.open().map_err(|e| e.to_string())?;
        conn.execute(
            "INSERT INTO memory_relations (id, user_id, source_id, target_id, relation_type, detail, weight, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT(user_id, source_id, target_id, relation_type) DO UPDATE SET
               detail = excluded.detail,
               weight = MAX(memory_relations.weight, excluded.weight);",
            params![id, uid, src, tgt, rtype, clean_detail, w, now],
        )
        .map_err(|e| e.to_string())?;
        Ok(MemoryRelation {
            id,
            user_id: uid,
            source_id: src,
            target_id: tgt,
            relation_type: rtype,
            detail: clean_detail,
            weight: w,
            created_at: now,
        })
    }

    pub fn auto_link_related_memories(&self, user_id: &str, mem_id: &str, fact: &str, category: &str) {
        let uid = Self::clean_uid(user_id);
        let Ok(conn) = self.db.open() else { return; };
        let Ok(mut stmt) = conn.prepare(
            "SELECT id, fact, category, embedding FROM episodic_memories
             WHERE user_id = ?1 AND id != ?2 ORDER BY updated_at DESC LIMIT 200;"
        ) else { return; };
        let Ok(rows) = stmt.query_map(params![uid, mem_id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
            ))
        }) else { return; };

        let q_vec = embed_text(fact);
        let q_terms: HashSet<String> = tokenize_terms(fact).into_iter().collect();
        let mut links: Vec<(f64, String, String, &'static str)> = Vec::new();
        for (oid, ofact, ocat, oemb) in rows.filter_map(|x| x.ok()) {
            let ovec: Vec<f32> = serde_json::from_str(&oemb).unwrap_or_else(|_| embed_text(&ofact));
            let cos = cosine_similarity(&q_vec, &ovec) as f64;
            let oterms: HashSet<String> = tokenize_terms(&ofact).into_iter().collect();
            let shared: Vec<String> = q_terms.intersection(&oterms).cloned().collect();
            if cos >= 0.34 || shared.len() >= 2 {
                let weight = cos.max((shared.len() as f64 * 0.22).min(0.9)).clamp(0.3, 1.0);
                let rtype = if category == "rule" || ocat == "rule" { "parent" } else { "cousin" };
                let detail = if shared.is_empty() {
                    "semantic cluster".to_string()
                } else {
                    format!("shared: {}", shared.into_iter().take(4).collect::<Vec<_>>().join(", "))
                };
                links.push((weight, oid, detail, rtype));
            }
        }
        links.sort_by(|a, b| b.0.total_cmp(&a.0));
        for (w, tgt, detail, rtype) in links.into_iter().take(3) {
            let _ = self.add_memory_relation(&uid, mem_id, &tgt, rtype, &detail, w);
        }
    }

    pub fn get_related_memories(
        &self,
        user_id: &str,
        seed_ids: &[String],
        limit: usize,
    ) -> Vec<RelatedMemoryHit> {
        let uid = Self::clean_uid(user_id);
        if seed_ids.is_empty() || limit == 0 {
            return Vec::new();
        }
        let Ok(conn) = self.db.open() else { return Vec::new(); };
        let seed_set: HashSet<String> = seed_ids.iter().cloned().collect();
        let Ok(mut stmt) = conn.prepare(
            "SELECT r.source_id, r.target_id, r.relation_type, r.detail, r.weight
             FROM memory_relations r
             WHERE r.user_id = ?1
             ORDER BY r.weight DESC
             LIMIT 400;"
        ) else { return Vec::new(); };
        let Ok(edges) = stmt.query_map(params![uid], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, f64>(4)?,
            ))
        }) else { return Vec::new(); };

        let mut candidate_neighbors: Vec<(f64, String, String, String, String)> = Vec::new();
        for (src, tgt, rtype, detail, weight) in edges.filter_map(|x| x.ok()) {
            if seed_set.contains(&src) && !seed_set.contains(&tgt) {
                candidate_neighbors.push((weight, tgt, rtype, detail, src));
            } else if seed_set.contains(&tgt) && !seed_set.contains(&src) {
                candidate_neighbors.push((weight, src, rtype, detail, tgt));
            }
        }
        candidate_neighbors.sort_by(|a, b| b.0.total_cmp(&a.0));

        let mut seen_mem = HashSet::new();
        let mut out = Vec::new();
        for (weight, nid, rtype, detail, via) in candidate_neighbors {
            if !seen_mem.insert(nid.clone()) {
                continue;
            }
            if let Ok(Some(mem)) = conn
                .query_row(
                    "SELECT id, user_id, fact, category, importance, source_session_id, COALESCE(access_count, 0), last_accessed_at, COALESCE(tags, '[]'), created_at, updated_at, source_message_id, COALESCE(confidence, 0.85), COALESCE(embedding_version, 1)
                     FROM episodic_memories WHERE id = ?1 AND user_id = ?2;",
                    params![nid, uid],
                    map_episodic_row,
                )
                .optional()
            {
                out.push(RelatedMemoryHit {
                    memory: mem,
                    relation_type: rtype,
                    detail,
                    weight: (weight * 1000.0).round() / 1000.0,
                    via_fact_id: via,
                });
                if out.len() >= limit {
                    break;
                }
            }
        }
        out
    }

    pub fn record_memory_recall(&self, user_id: &str, memory_ids: &[String]) {
        if memory_ids.is_empty() {
            return;
        }
        let uid = Self::clean_uid(user_id);
        let now = Utc::now().to_rfc3339();
        let Ok(conn) = self.db.open() else { return; };
        for mid in memory_ids.iter().take(12) {
            let _ = conn.execute(
                "UPDATE episodic_memories
                 SET access_count = COALESCE(access_count, 0) + 1, last_accessed_at = ?1
                 WHERE id = ?2 AND user_id = ?3;",
                params![now, mid, uid],
            );
        }
    }

    pub fn list_memory_relations(&self, user_id: &str, limit: usize) -> Vec<MemoryRelation> {
        let uid = Self::clean_uid(user_id);
        let Ok(conn) = self.db.open() else { return Vec::new(); };
        let Ok(mut stmt) = conn.prepare(
            "SELECT id, user_id, source_id, target_id, relation_type, detail, weight, created_at
             FROM memory_relations WHERE user_id = ?1 ORDER BY weight DESC, created_at DESC LIMIT ?2;"
        ) else { return Vec::new(); };
        let Ok(rows) = stmt.query_map(params![uid, limit.clamp(1, 300) as i64], |r| {
            Ok(MemoryRelation {
                id: r.get(0)?,
                user_id: r.get(1)?,
                source_id: r.get(2)?,
                target_id: r.get(3)?,
                relation_type: r.get(4)?,
                detail: r.get(5)?,
                weight: r.get(6)?,
                created_at: r.get(7)?,
            })
        }) else { return Vec::new(); };
        rows.filter_map(|x| x.ok()).collect()
    }

    pub fn list_episodic_memories(&self, user_id: &str, category: Option<&str>, limit: i64) -> Vec<EpisodicMemory> {
        let uid = Self::clean_uid(user_id);
        let lim = limit.clamp(1, 500);
        let Ok(conn) = self.db.open() else { return Vec::new(); };
        if let Some(cat) = category.filter(|c| VALID_CATEGORIES.contains(&c.to_lowercase().as_str())) {
            let Ok(mut stmt) = conn.prepare(
                "SELECT id, user_id, fact, category, importance, source_session_id, COALESCE(access_count, 0), last_accessed_at, COALESCE(tags, '[]'), created_at, updated_at, source_message_id, COALESCE(confidence, 0.85), COALESCE(embedding_version, 1)
                 FROM episodic_memories WHERE user_id = ?1 AND category = ?2 ORDER BY updated_at DESC LIMIT ?3;"
            ) else { return Vec::new(); };
            let Ok(rows) = stmt.query_map(params![uid, cat.to_lowercase(), lim], map_episodic_row) else { return Vec::new(); };
            return rows.filter_map(|x| x.ok()).collect();
        }
        let Ok(mut stmt) = conn.prepare(
            "SELECT id, user_id, fact, category, importance, source_session_id, COALESCE(access_count, 0), last_accessed_at, COALESCE(tags, '[]'), created_at, updated_at, source_message_id, COALESCE(confidence, 0.85), COALESCE(embedding_version, 1)
             FROM episodic_memories WHERE user_id = ?1 ORDER BY updated_at DESC LIMIT ?2;"
        ) else { return Vec::new(); };
        let Ok(rows) = stmt.query_map(params![uid, lim], map_episodic_row) else { return Vec::new(); };
        rows.filter_map(|x| x.ok()).collect()
    }

    pub fn search_episodic_memories(
        &self,
        user_id: &str,
        query: &str,
        top_k: usize,
        similarity_threshold: f64,
        min_cosine: f64,
    ) -> Vec<ScoredEpisodicMemory> {
        let uid = Self::clean_uid(user_id);
        let clean_q = query.trim();
        if clean_q.is_empty() { return Vec::new(); }

        let q_vec = embed_text(clean_q);
        let q_terms: HashSet<String> = tokenize_terms(clean_q).into_iter().collect();
        let Ok(conn) = self.db.open() else { return Vec::new(); };
        let Ok(mut stmt) = conn.prepare(
            "SELECT e.id, e.user_id, e.fact, e.category, e.importance, e.embedding, e.source_session_id, COALESCE(e.access_count, 0), COALESCE(e.tags, '[]'), e.created_at, e.updated_at, COALESCE(r.q_score, 0.5)
             FROM episodic_memories e
             LEFT JOIN rl_memory_scores r ON r.memory_id = e.id
             WHERE e.user_id = ?1 ORDER BY e.updated_at DESC LIMIT 500;"
        ) else { return Vec::new(); };

        let Ok(rows) = stmt.query_map(params![uid], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, i64>(4)?,
                r.get::<_, String>(5)?,
                r.get::<_, Option<String>>(6)?,
                r.get::<_, i64>(7)?,
                r.get::<_, String>(8)?,
                r.get::<_, String>(9)?,
                r.get::<_, String>(10)?,
                r.get::<_, f64>(11)?,
            ))
        }) else { return Vec::new(); };

        // Build FTS5 BM25 ranking map for Reciprocal Rank Fusion (RRF) with vector+recency+importance
        let fts_query: String = tokenize_terms(clean_q)
            .into_iter()
            .take(8)
            .map(|t| format!("\"{}\"", t.replace('"', "")))
            .collect::<Vec<_>>()
            .join(" OR ");
        let mut bm25_ranks: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
        if !fts_query.is_empty() {
            if let Ok(mut fstmt) = conn.prepare(
                "SELECT id, bm25(episodic_memories_fts) AS rank
                 FROM episodic_memories_fts
                 WHERE user_id = ?1 AND episodic_memories_fts MATCH ?2
                 ORDER BY rank ASC LIMIT 40;"
            ) {
                if let Ok(frows) = fstmt.query_map(params![uid, fts_query], |r| r.get::<_, String>(0)) {
                    for (rank_idx, mid) in frows.filter_map(|x| x.ok()).enumerate() {
                        bm25_ranks.insert(mid, rank_idx + 1);
                    }
                }
            }
        }

        let mut scored = Vec::new();
        for row in rows.filter_map(|r| r.ok()) {
            let (id, row_uid, fact, category, importance, emb_str, src_sid, access_count, tags_str, created_at, updated_at, rl_q) = row;
            let tags_vec: Vec<String> = serde_json::from_str(&tags_str).unwrap_or_default();
            let mem_vec: Vec<f32> = serde_json::from_str(&emb_str).unwrap_or_else(|_| embed_text(&fact));
            let cos = cosine_similarity(&q_vec, &mem_vec) as f64;
            let cos_eff = if !q_terms.is_empty() {
                let f_terms: HashSet<String> = tokenize_terms(&fact).into_iter().collect();
                let inter = q_terms.intersection(&f_terms).count() as f64;
                let denom = q_terms.len().min(f_terms.len()).max(1) as f64;
                let lex = inter / denom;
                cos.max((0.72 * cos + 0.28 * lex).min(1.0))
            } else {
                cos
            };

            let tag_hit = tags_vec.iter().any(|t| q_terms.contains(t));
            let tag_bonus = if tag_hit { 0.04 } else { 0.0 };
            let rrf_bm25_bonus = bm25_ranks
                .get(&id)
                .map(|&r| (60.0 / (60.0 + r as f64)) * 0.14)
                .unwrap_or(0.0);
            let recall_bonus = ((1.0 + (access_count.max(0) as f64)).ln().min(2.5)) * 0.02;
            let recency = recency_decay(&updated_at, 30.0);
            let norm_imp = (importance as f64 / 5.0).clamp(0.0, 1.0);
            let rl_bonus = (rl_q - 0.5) * 0.08;
            let raw_score = (0.60 * cos_eff + 0.18 * recency + 0.12 * norm_imp + rl_bonus + recall_bonus + tag_bonus + rrf_bm25_bonus).clamp(0.0, 1.0);
            let score = (raw_score * 10_000.0).round() / 10_000.0;

            if (score >= similarity_threshold && cos_eff >= min_cosine) || (rrf_bm25_bonus > 0.08 && score >= similarity_threshold * 0.85) {
                scored.push(ScoredEpisodicMemory {
                    id,
                    user_id: row_uid,
                    fact,
                    category,
                    importance,
                    source_session_id: src_sid,
                    access_count,
                    tags: tags_vec,
                    created_at,
                    updated_at,
                    cosine_similarity: (cos_eff * 10_000.0).round() / 10_000.0,
                    recency_decay: (recency * 10_000.0).round() / 10_000.0,
                    normalized_importance: norm_imp,
                    score,
                });
            }
        }

        scored.sort_by(|a, b| b.score.total_cmp(&a.score).then(b.cosine_similarity.total_cmp(&a.cosine_similarity)));
        scored.truncate(top_k.max(1));
        scored
    }

    fn derive_title(raw: &str) -> String {
        let single = raw.split_whitespace().collect::<Vec<_>>().join(" ");
        let trimmed = single.trim();
        if trimmed.is_empty() {
            return "New conversation".to_string();
        }
        let clipped: String = trimmed.chars().take(58).collect();
        if trimmed.chars().count() > 58 {
            format!("{}…", clipped.trim_end())
        } else {
            clipped
        }
    }

    pub fn create_conversation(
        &self,
        user_id: &str,
        title: Option<&str>,
        platform: &str,
    ) -> Result<ConversationRecord, String> {
        let uid = Self::clean_uid(user_id);
        let id = Uuid::new_v4().to_string();
        let now = Utc::now().to_rfc3339();
        let clean_title = title
            .map(Self::derive_title)
            .filter(|t| !t.is_empty())
            .unwrap_or_else(|| "New conversation".to_string());
        let clean_plat = if platform.trim().is_empty() { "web" } else { platform.trim() };
        let conn = self.db.open().map_err(|e| e.to_string())?;
        conn.execute(
            "INSERT INTO conversations (id, user_id, title, platform, is_archived, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, 0, ?5, ?5);",
            params![id, uid, clean_title, clean_plat, now],
        )
        .map_err(|e| e.to_string())?;
        Ok(ConversationRecord {
            id,
            user_id: uid,
            title: clean_title,
            platform: clean_plat.to_string(),
            is_archived: false,
            message_count: 0,
            last_message_preview: String::new(),
            created_at: now.clone(),
            updated_at: now,
        })
    }

    pub fn ensure_conversation(
        &self,
        user_id: &str,
        conv_id: &str,
        title_hint: Option<&str>,
        platform: &str,
    ) -> Result<ConversationRecord, String> {
        let uid = Self::clean_uid(user_id);
        let cid = Self::clean_sid(conv_id);
        let now = Utc::now().to_rfc3339();
        let clean_plat = if platform.trim().is_empty() { "api" } else { platform.trim() };
        let conn = self.db.open().map_err(|e| e.to_string())?;

        // Refuse hijacking an existing conversation ID owned by a different user
        if let Some(existing_owner) = conn
            .query_row("SELECT user_id FROM conversations WHERE id = ?1;", params![cid], |r| {
                r.get::<_, String>(0)
            })
            .optional()
            .map_err(|e| e.to_string())?
        {
            if existing_owner != uid {
                return Err("Forbidden: conversation belongs to another user.".into());
            }
            if let Some(hint) = title_hint {
                let derived = Self::derive_title(hint);
                let _ = conn.execute(
                    "UPDATE conversations SET title = ?1, updated_at = ?2
                     WHERE id = ?3 AND user_id = ?4 AND title IN ('New conversation', 'Restored conversation');",
                    params![derived, now, cid, uid],
                );
            }
        } else {
            let init_title = title_hint
                .map(Self::derive_title)
                .unwrap_or_else(|| "New conversation".to_string());
            conn.execute(
                "INSERT INTO conversations (id, user_id, title, platform, is_archived, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, 0, ?5, ?5);",
                params![cid, uid, init_title, clean_plat, now],
            )
            .map_err(|e| e.to_string())?;
        }
        self.get_conversation(&uid, &cid)?
            .ok_or_else(|| "Conversation lookup failed.".into())
    }

    pub fn get_conversation(&self, user_id: &str, conv_id: &str) -> Result<Option<ConversationRecord>, String> {
        let uid = Self::clean_uid(user_id);
        let cid = conv_id.trim();
        let conn = self.db.open().map_err(|e| e.to_string())?;
        conn.query_row(
            "SELECT c.id, c.user_id, c.title, c.platform, c.is_archived, c.created_at, c.updated_at,
                    (SELECT COUNT(*) FROM session_turns t WHERE t.user_id = c.user_id AND t.session_id = c.id),
                    COALESCE((SELECT t.content FROM session_turns t WHERE t.user_id = c.user_id AND t.session_id = c.id ORDER BY t.id DESC LIMIT 1), '')
             FROM conversations c
             WHERE c.id = ?1 AND c.user_id = ?2;",
            params![cid, uid],
            |r| {
                let preview_raw: String = r.get(8)?;
                let preview: String = preview_raw.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(100).collect();
                Ok(ConversationRecord {
                    id: r.get(0)?,
                    user_id: r.get(1)?,
                    title: r.get(2)?,
                    platform: r.get(3)?,
                    is_archived: r.get::<_, i64>(4)? != 0,
                    created_at: r.get(5)?,
                    updated_at: r.get(6)?,
                    message_count: r.get(7)?,
                    last_message_preview: preview,
                })
            },
        )
        .optional()
        .map_err(|e| e.to_string())
    }

    pub fn list_conversations(&self, user_id: &str, include_archived: bool, limit: usize) -> Vec<ConversationRecord> {
        let uid = Self::clean_uid(user_id);
        let lim = limit.clamp(1, 200) as i64;
        let Ok(conn) = self.db.open() else { return Vec::new(); };
        let sql = if include_archived {
            "SELECT c.id, c.user_id, c.title, c.platform, c.is_archived, c.created_at, c.updated_at,
                    (SELECT COUNT(*) FROM session_turns t WHERE t.user_id = c.user_id AND t.session_id = c.id),
                    COALESCE((SELECT t.content FROM session_turns t WHERE t.user_id = c.user_id AND t.session_id = c.id ORDER BY t.id DESC LIMIT 1), '')
             FROM conversations c
             WHERE c.user_id = ?1
             ORDER BY c.updated_at DESC
             LIMIT ?2;"
        } else {
            "SELECT c.id, c.user_id, c.title, c.platform, c.is_archived, c.created_at, c.updated_at,
                    (SELECT COUNT(*) FROM session_turns t WHERE t.user_id = c.user_id AND t.session_id = c.id),
                    COALESCE((SELECT t.content FROM session_turns t WHERE t.user_id = c.user_id AND t.session_id = c.id ORDER BY t.id DESC LIMIT 1), '')
             FROM conversations c
             WHERE c.user_id = ?1 AND c.is_archived = 0
             ORDER BY c.updated_at DESC
             LIMIT ?2;"
        };
        let Ok(mut stmt) = conn.prepare(sql) else { return Vec::new(); };
        let Ok(rows) = stmt.query_map(params![uid, lim], |r| {
            let preview_raw: String = r.get(8)?;
            let preview: String = preview_raw.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(100).collect();
            Ok(ConversationRecord {
                id: r.get(0)?,
                user_id: r.get(1)?,
                title: r.get(2)?,
                platform: r.get(3)?,
                is_archived: r.get::<_, i64>(4)? != 0,
                created_at: r.get(5)?,
                updated_at: r.get(6)?,
                message_count: r.get(7)?,
                last_message_preview: preview,
            })
        }) else { return Vec::new(); };
        rows.filter_map(|x| x.ok()).collect()
    }

    pub fn rename_conversation(
        &self,
        user_id: &str,
        conv_id: &str,
        new_title: Option<&str>,
        is_archived: Option<bool>,
    ) -> Result<Option<ConversationRecord>, String> {
        let uid = Self::clean_uid(user_id);
        let cid = conv_id.trim();
        let Some(existing) = self.get_conversation(&uid, cid)? else {
            return Ok(None);
        };
        let final_title = new_title
            .map(Self::derive_title)
            .filter(|t| !t.is_empty())
            .unwrap_or(existing.title);
        let final_arch = is_archived.unwrap_or(existing.is_archived);
        let now = Utc::now().to_rfc3339();
        let conn = self.db.open().map_err(|e| e.to_string())?;
        conn.execute(
            "UPDATE conversations SET title = ?1, is_archived = ?2, updated_at = ?3 WHERE id = ?4 AND user_id = ?5;",
            params![final_title, if final_arch { 1 } else { 0 }, now, cid, uid],
        )
        .map_err(|e| e.to_string())?;
        self.get_conversation(&uid, cid)
    }

    /// Deletes a conversation, its turns, and its summary inside a single SQLite transaction.
    /// Never deletes `core_memories` or unrelated `episodic_memories`.
    pub fn delete_conversation(&self, user_id: &str, conv_id: &str) -> Result<bool, String> {
        let uid = Self::clean_uid(user_id);
        let cid = conv_id.trim();
        let mut conn = self.db.open().map_err(|e| e.to_string())?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        let deleted = tx
            .execute(
                "DELETE FROM conversations WHERE id = ?1 AND user_id = ?2;",
                params![cid, uid],
            )
            .map_err(|e| e.to_string())?;
        if deleted == 0 {
            return Ok(false);
        }
        tx.execute(
            "DELETE FROM session_turns WHERE session_id = ?1 AND user_id = ?2;",
            params![cid, uid],
        )
        .map_err(|e| e.to_string())?;
        tx.execute(
            "DELETE FROM session_summaries WHERE session_id = ?1 AND user_id = ?2;",
            params![cid, uid],
        )
        .map_err(|e| e.to_string())?;
        let now = Utc::now().to_rfc3339();
        let _ = tx.execute(
            "DELETE FROM task_state WHERE user_id = ?1 AND conversation_id = ?2;",
            params![uid, cid],
        );
        let _ = tx.execute(
            "DELETE FROM system_settings WHERE key LIKE 'active_conv_%' AND value = ?1;",
            params![cid],
        );
        tx.execute(
            "INSERT INTO sync_tombstones (entity_type, entity_id, user_id, deleted_at)
             VALUES ('conversation', ?1, ?2, ?3)
             ON CONFLICT(entity_type, entity_id, user_id) DO UPDATE SET deleted_at = excluded.deleted_at;",
            params![cid, uid, now],
        )
        .map_err(|e| e.to_string())?;
        tx.commit().map_err(|e| e.to_string())?;
        Ok(true)
    }

    pub fn append_session_message(&self, user_id: &str, session_id: &str, role: &str, content: &str) -> i64 {
        self.append_session_message_checked(user_id, session_id, role, content, None, "completed")
            .map(|(id, _)| id)
            .unwrap_or(0)
    }

    pub fn append_session_message_idempotent(
        &self,
        user_id: &str,
        session_id: &str,
        role: &str,
        content: &str,
        client_message_id: Option<&str>,
        status: &str,
    ) -> (i64, bool) {
        self.append_session_message_checked(user_id, session_id, role, content, client_message_id, status)
            .unwrap_or((0, false))
    }

    /// Typed idempotent message insert returning `Ok((row_id, was_inserted))` or `Err(db_or_auth_error)`.
    /// Always assigns an immutable globally unique `message_uid` and never hides DB write failures as duplicates.
    pub fn append_session_message_checked(
        &self,
        user_id: &str,
        session_id: &str,
        role: &str,
        content: &str,
        client_message_id: Option<&str>,
        status: &str,
    ) -> Result<(i64, bool), String> {
        let uid = Self::clean_uid(user_id);
        let sid = Self::clean_sid(session_id);
        let clean_role = if matches!(role, "user" | "assistant" | "system") { role } else { "user" };
        let clean_status = if matches!(status, "pending" | "completed" | "failed" | "interrupted") { status } else { "completed" };
        let clean_txt = content.trim();
        if clean_txt.is_empty() {
            return Err("Message content cannot be empty.".into());
        }
        let cid_opt = client_message_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.chars().take(128).collect::<String>());
        let now = Utc::now().to_rfc3339();
        let msg_uid = Uuid::new_v4().to_string();
        let mut conn = self.db.open().map_err(|e| e.to_string())?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;

        // Ensure parent conversation exists and belongs to `uid`
        let existing_owner: Option<String> = tx
            .query_row("SELECT user_id FROM conversations WHERE id = ?1;", params![sid], |r| r.get(0))
            .optional()
            .map_err(|e| e.to_string())?;
        if let Some(owner) = existing_owner {
            if owner != uid {
                return Err("Forbidden: conversation belongs to another user.".into());
            }
        } else {
            let init_title = if clean_role == "user" {
                Self::derive_title(clean_txt)
            } else {
                "New conversation".to_string()
            };
            tx.execute(
                "INSERT INTO conversations (id, user_id, title, platform, is_archived, created_at, updated_at)
                 VALUES (?1, ?2, ?3, 'api', 0, ?4, ?4);",
                params![sid, uid, init_title, now],
            )
            .map_err(|e| e.to_string())?;
        }

        if let Some(ref cmid) = cid_opt {
            if let Some(existing_id) = tx
                .query_row(
                    "SELECT id FROM session_turns WHERE user_id = ?1 AND session_id = ?2 AND role = ?3 AND client_message_id = ?4;",
                    params![uid, sid, clean_role, cmid],
                    |r| r.get::<_, i64>(0),
                )
                .optional()
                .map_err(|e| e.to_string())?
            {
                tx.commit().map_err(|e| e.to_string())?;
                return Ok((existing_id, false));
            }
        }

        tx.execute(
            "INSERT INTO session_turns (message_uid, session_id, user_id, role, content, client_message_id, status, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8);",
            params![msg_uid, sid, uid, clean_role, clean_txt, cid_opt, clean_status, now],
        )
        .map_err(|e| e.to_string())?;
        let msg_id = tx.last_insert_rowid();
        if clean_role == "user" {
            let auto_title = Self::derive_title(clean_txt);
            tx.execute(
                "UPDATE conversations SET title = CASE WHEN title IN ('New conversation', 'Restored conversation') THEN ?1 ELSE title END, updated_at = ?2 WHERE id = ?3 AND user_id = ?4;",
                params![auto_title, now, sid, uid],
            )
            .map_err(|e| e.to_string())?;
        } else {
            tx.execute(
                "UPDATE conversations SET updated_at = ?1 WHERE id = ?2 AND user_id = ?3;",
                params![now, sid, uid],
            )
            .map_err(|e| e.to_string())?;
        }
        tx.commit().map_err(|e| e.to_string())?;
        Ok((msg_id, true))
    }

    /// Direct indexed lookup for an idempotent turn (avoids scanning the last 500 messages).
    pub fn find_turn_by_client_message_id(
        &self,
        user_id: &str,
        session_id: &str,
        role: &str,
        client_message_id: &str,
    ) -> Result<Option<SessionTurn>, String> {
        let uid = Self::clean_uid(user_id);
        let sid = Self::clean_sid(session_id);
        let cmid = client_message_id.trim();
        if cmid.is_empty() {
            return Ok(None);
        }
        let conn = self.db.open().map_err(|e| e.to_string())?;
        conn.query_row(
            "SELECT id, session_id, user_id, role, content, client_message_id, status, created_at, message_uid
             FROM session_turns
             WHERE user_id = ?1 AND session_id = ?2 AND role = ?3 AND client_message_id = ?4
             LIMIT 1;",
            params![uid, sid, role, cmid],
            map_turn_row,
        )
        .optional()
        .map_err(|e| e.to_string())
    }

    /// Atomically claims a pending assistant slot so concurrent duplicate requests never rerun tools twice.
    pub fn claim_pending_reply_slot(
        &self,
        user_id: &str,
        session_id: &str,
        assistant_cmid: &str,
    ) -> Result<Option<i64>, String> {
        let uid = Self::clean_uid(user_id);
        let sid = Self::clean_sid(session_id);
        let cmid = assistant_cmid.trim();
        if cmid.is_empty() {
            return Err("assistant client_message_id required".into());
        }
        let now = Utc::now().to_rfc3339();
        let msg_uid = Uuid::new_v4().to_string();
        let conn = self.db.open().map_err(|e| e.to_string())?;
        let inserted = conn
            .execute(
                "INSERT OR IGNORE INTO session_turns (message_uid, session_id, user_id, role, content, client_message_id, status, created_at)
                 VALUES (?1, ?2, ?3, 'assistant', 'Working...', ?4, 'pending', ?5);",
                params![msg_uid, sid, uid, cmid, now],
            )
            .map_err(|e| e.to_string())?;
        if inserted == 0 {
            return Ok(None);
        }
        Ok(Some(conn.last_insert_rowid()))
    }

    pub fn finalize_reply_slot(
        &self,
        user_id: &str,
        msg_id: i64,
        content: &str,
        status: &str,
    ) -> Result<(), String> {
        if msg_id <= 0 {
            return Err("Invalid reply slot message ID".into());
        }
        let uid = Self::clean_uid(user_id);
        let clean_status = if matches!(status, "pending" | "completed" | "failed" | "interrupted") {
            status
        } else {
            "completed"
        };
        let now = Utc::now().to_rfc3339();
        let conn = self.db.open().map_err(|e| e.to_string())?;
        conn.execute(
            "UPDATE session_turns SET content = ?1, status = ?2 WHERE id = ?3 AND user_id = ?4;",
            params![content.trim(), clean_status, msg_id, uid],
        )
        .map_err(|e| e.to_string())?;
        let _ = conn.execute(
            "UPDATE conversations SET updated_at = ?1
             WHERE id = (SELECT session_id FROM session_turns WHERE id = ?2 AND user_id = ?3) AND user_id = ?3;",
            params![now, msg_id, uid],
        );
        Ok(())
    }

    pub fn update_message_status(&self, user_id: &str, msg_id: i64, status: &str) {
        if msg_id <= 0 || !matches!(status, "pending" | "completed" | "failed" | "interrupted") {
            return;
        }
        let uid = Self::clean_uid(user_id);
        if let Ok(conn) = self.db.open() {
            let _ = conn.execute(
                "UPDATE session_turns SET status = ?1 WHERE id = ?2 AND user_id = ?3;",
                params![status, msg_id, uid],
            );
        }
    }

    /// Returns the newest `limit` messages for a conversation in chronological (`ASC`) order.
    pub fn get_conversation_messages(&self, user_id: &str, conv_id: &str, limit: usize) -> Vec<SessionTurn> {
        self.get_conversation_messages_before(user_id, conv_id, None, limit)
    }

    /// Cursor-based backward pagination returning up to `limit` messages older than `before_id`
    /// (or the newest `limit` messages when `before_id` is `None`), ordered chronologically (`ASC`).
    pub fn get_conversation_messages_before(
        &self,
        user_id: &str,
        conv_id: &str,
        before_id: Option<i64>,
        limit: usize,
    ) -> Vec<SessionTurn> {
        let uid = Self::clean_uid(user_id);
        let sid = Self::clean_sid(conv_id);
        let lim = limit.clamp(1, 501) as i64;
        let Ok(conn) = self.db.open() else { return Vec::new(); };
        let mut items: Vec<SessionTurn> = if let Some(bid) = before_id.filter(|&id| id > 0) {
            let Ok(mut stmt) = conn.prepare(
                "SELECT id, session_id, user_id, role, content, client_message_id, status, created_at, message_uid
                 FROM session_turns
                 WHERE user_id = ?1 AND session_id = ?2 AND id < ?3
                 ORDER BY id DESC LIMIT ?4;"
            ) else { return Vec::new(); };
            let Ok(rows) = stmt.query_map(params![uid, sid, bid, lim], map_turn_row) else { return Vec::new(); };
            rows.filter_map(|x| x.ok()).collect()
        } else {
            let Ok(mut stmt) = conn.prepare(
                "SELECT id, session_id, user_id, role, content, client_message_id, status, created_at, message_uid
                 FROM session_turns
                 WHERE user_id = ?1 AND session_id = ?2
                 ORDER BY id DESC LIMIT ?3;"
            ) else { return Vec::new(); };
            let Ok(rows) = stmt.query_map(params![uid, sid, lim], map_turn_row) else { return Vec::new(); };
            rows.filter_map(|x| x.ok()).collect()
        };
        items.reverse();
        items
    }

    pub fn get_recent_session_messages(&self, user_id: &str, session_id: &str, limit: usize) -> Vec<SessionTurn> {
        let uid = Self::clean_uid(user_id);
        let sid = Self::clean_sid(session_id);
        let Ok(conn) = self.db.open() else { return Vec::new(); };
        let Ok(mut stmt) = conn.prepare(
            "SELECT id, session_id, user_id, role, content, client_message_id, status, created_at, message_uid
             FROM session_turns WHERE user_id = ?1 AND session_id = ?2 ORDER BY id DESC LIMIT ?3;"
        ) else { return Vec::new(); };
        let Ok(rows) = stmt.query_map(params![uid, sid, limit.max(1) as i64], map_turn_row) else { return Vec::new(); };
        let mut items: Vec<SessionTurn> = rows.filter_map(|x| x.ok()).collect();
        items.reverse();
        items
    }

    /// Cross-conversation FTS5 BM25 search over raw message history (user-isolated).
    pub fn search_turns_fts(&self, user_id: &str, query: &str, limit: usize) -> Vec<TurnSearchHit> {
        let uid = Self::clean_uid(user_id);
        let fts_q: String = tokenize_terms(query)
            .into_iter()
            .take(8)
            .map(|t| format!("\"{}\"", t.replace('"', "")))
            .collect::<Vec<_>>()
            .join(" OR ");
        if fts_q.is_empty() {
            return Vec::new();
        }
        let Ok(conn) = self.db.open() else { return Vec::new(); };
        let Ok(mut stmt) = conn.prepare(
            "SELECT turn_id, session_id, role, content, bm25(session_turns_fts) AS rank
             FROM session_turns_fts
             WHERE user_id = ?1 AND session_turns_fts MATCH ?2
             ORDER BY rank ASC LIMIT ?3;"
        ) else { return Vec::new(); };
        let Ok(rows) = stmt.query_map(params![uid, fts_q, limit.clamp(1, 50) as i64], |r| {
            Ok(TurnSearchHit {
                turn_id: r.get(0)?,
                session_id: r.get(1)?,
                role: r.get(2)?,
                content: r.get(3)?,
                bm25_rank: r.get(4)?,
            })
        }) else { return Vec::new(); };
        rows.filter_map(|x| x.ok()).collect()
    }

    // ── Working Task State (Option / Pending Question / Follow-Up Resolution) ──
    pub fn get_task_state(&self, user_id: &str, conv_id: &str) -> Option<TaskStateRecord> {
        let uid = Self::clean_uid(user_id);
        let cid = Self::clean_sid(conv_id);
        let conn = self.db.open().ok()?;
        conn.query_row(
            "SELECT user_id, conversation_id, pending_question, options_json, selected_option, next_step, status, updated_at
             FROM task_state WHERE user_id = ?1 AND conversation_id = ?2;",
            params![uid, cid],
            |r| {
                let raw_opts: String = r.get(3)?;
                let options: Vec<String> = serde_json::from_str(&raw_opts).unwrap_or_default();
                Ok(TaskStateRecord {
                    user_id: r.get(0)?,
                    conversation_id: r.get(1)?,
                    pending_question: r.get(2)?,
                    options,
                    selected_option: r.get(4)?,
                    next_step: r.get(5)?,
                    status: r.get(6)?,
                    updated_at: r.get(7)?,
                })
            },
        )
        .optional()
        .ok()
        .flatten()
    }

    pub fn upsert_task_state(&self, st: &TaskStateRecord) -> Result<(), String> {
        let uid = Self::clean_uid(&st.user_id);
        let cid = Self::clean_sid(&st.conversation_id);
        let now = Utc::now().to_rfc3339();
        let opts_json = serde_json::to_string(&st.options).unwrap_or_else(|_| "[]".into());
        let conn = self.db.open().map_err(|e| e.to_string())?;
        conn.execute(
            "INSERT INTO task_state (user_id, conversation_id, pending_question, options_json, selected_option, next_step, status, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT(user_id, conversation_id) DO UPDATE SET
               pending_question = excluded.pending_question,
               options_json = excluded.options_json,
               selected_option = excluded.selected_option,
               next_step = excluded.next_step,
               status = excluded.status,
               updated_at = excluded.updated_at;",
            params![uid, cid, st.pending_question, opts_json, st.selected_option, st.next_step, st.status, now],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    // ── Durable Background Memory Extraction Job Queue ──
    pub fn enqueue_memory_job(
        &self,
        user_id: &str,
        session_id: &str,
        user_msg_id: i64,
        idempotency_key: &str,
        user_message: &str,
        assistant_message: &str,
    ) -> Result<bool, String> {
        let uid = Self::clean_uid(user_id);
        let sid = Self::clean_sid(session_id);
        let now = Utc::now().to_rfc3339();
        let id = Uuid::new_v4().to_string();
        let conn = self.db.open().map_err(|e| e.to_string())?;
        let inserted = conn
            .execute(
                "INSERT OR IGNORE INTO memory_jobs (id, user_id, session_id, user_msg_id, idempotency_key, user_message, assistant_message, status, attempts, max_attempts, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'pending', 0, 3, ?8, ?8);",
                params![id, uid, sid, user_msg_id, idempotency_key, user_message, assistant_message, now],
            )
            .map_err(|e| e.to_string())?;
        Ok(inserted > 0)
    }

    pub fn claim_next_memory_job(&self) -> Option<MemoryJobRecord> {
        let now = Utc::now().to_rfc3339();
        let mut conn = self.db.open().ok()?;
        let tx = conn.transaction().ok()?;
        let job: Option<MemoryJobRecord> = tx
            .query_row(
                "SELECT id, user_id, session_id, user_msg_id, idempotency_key, user_message, assistant_message, status, attempts, max_attempts, last_error, created_at, updated_at
                 FROM memory_jobs WHERE status = 'pending' ORDER BY created_at ASC LIMIT 1;",
                [],
                |r| {
                    Ok(MemoryJobRecord {
                        id: r.get(0)?,
                        user_id: r.get(1)?,
                        session_id: r.get(2)?,
                        user_msg_id: r.get(3)?,
                        idempotency_key: r.get(4)?,
                        user_message: r.get(5)?,
                        assistant_message: r.get(6)?,
                        status: r.get(7)?,
                        attempts: r.get(8)?,
                        max_attempts: r.get(9)?,
                        last_error: r.get(10)?,
                        created_at: r.get(11)?,
                        updated_at: r.get(12)?,
                    })
                },
            )
            .optional()
            .ok()
            .flatten();
        let Some(mut j) = job else { return None; };
        let updated = tx
            .execute(
                "UPDATE memory_jobs SET status = 'processing', attempts = attempts + 1, updated_at = ?1
                 WHERE id = ?2 AND status = 'pending';",
                params![now, j.id],
            )
            .unwrap_or(0);
        if updated == 0 || tx.commit().is_err() {
            return None;
        }
        j.attempts += 1;
        j.status = "processing".into();
        Some(j)
    }

    pub fn complete_memory_job(&self, job_id: &str) {
        let now = Utc::now().to_rfc3339();
        if let Ok(conn) = self.db.open() {
            let _ = conn.execute(
                "UPDATE memory_jobs SET status = 'done', last_error = NULL, updated_at = ?1 WHERE id = ?2;",
                params![now, job_id],
            );
        }
    }

    pub fn fail_memory_job(&self, job_id: &str, err: &str) {
        let now = Utc::now().to_rfc3339();
        if let Ok(conn) = self.db.open() {
            let _ = conn.execute(
                "UPDATE memory_jobs
                 SET status = CASE WHEN attempts >= max_attempts THEN 'dead_letter' ELSE 'pending' END,
                     last_error = ?1,
                     updated_at = ?2
                 WHERE id = ?3;",
                params![err.chars().take(240).collect::<String>(), now, job_id],
            );
        }
    }

    pub fn list_memory_jobs(&self, status: Option<&str>, limit: usize) -> Vec<MemoryJobRecord> {
        let Ok(conn) = self.db.open() else { return Vec::new(); };
        let lim = limit.clamp(1, 200) as i64;
        let map_row = |r: &rusqlite::Row<'_>| {
            Ok(MemoryJobRecord {
                id: r.get(0)?,
                user_id: r.get(1)?,
                session_id: r.get(2)?,
                user_msg_id: r.get(3)?,
                idempotency_key: r.get(4)?,
                user_message: r.get(5)?,
                assistant_message: r.get(6)?,
                status: r.get(7)?,
                attempts: r.get(8)?,
                max_attempts: r.get(9)?,
                last_error: r.get(10)?,
                created_at: r.get(11)?,
                updated_at: r.get(12)?,
            })
        };
        if let Some(st) = status.filter(|s| matches!(*s, "pending" | "processing" | "done" | "dead_letter")) {
            let Ok(mut stmt) = conn.prepare(
                "SELECT id, user_id, session_id, user_msg_id, idempotency_key, user_message, assistant_message, status, attempts, max_attempts, last_error, created_at, updated_at
                 FROM memory_jobs WHERE status = ?1 ORDER BY updated_at DESC LIMIT ?2;"
            ) else { return Vec::new(); };
            return stmt.query_map(params![st, lim], map_row).ok().map(|it| it.filter_map(|x| x.ok()).collect()).unwrap_or_default();
        }
        let Ok(mut stmt) = conn.prepare(
            "SELECT id, user_id, session_id, user_msg_id, idempotency_key, user_message, assistant_message, status, attempts, max_attempts, last_error, created_at, updated_at
             FROM memory_jobs ORDER BY updated_at DESC LIMIT ?1;"
        ) else { return Vec::new(); };
        stmt.query_map(params![lim], map_row).ok().map(|it| it.filter_map(|x| x.ok()).collect()).unwrap_or_default()
    }

    /// Safely re-computes embeddings & tags for a user's episodic memories when bumping embedding version.
    pub fn reindex_episodic_embeddings(&self, user_id: &str, target_version: i64) -> Result<usize, String> {
        let uid = Self::clean_uid(user_id);
        let mut conn = self.db.open().map_err(|e| e.to_string())?;
        let tx = conn.transaction().map_err(|e| e.to_string())?;
        let rows: Vec<(String, String, String)> = {
            let mut stmt = tx
                .prepare("SELECT id, fact, category FROM episodic_memories WHERE user_id = ?1 AND COALESCE(embedding_version, 1) < ?2;")
                .map_err(|e| e.to_string())?;
            let iter = stmt
                .query_map(params![uid, target_version], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                .map_err(|e| e.to_string())?;
            iter.filter_map(|x| x.ok()).collect()
        };
        let mut updated = 0usize;
        for (id, fact, cat) in rows {
            let emb_json = serde_json::to_string(&embed_text(&fact)).unwrap_or_else(|_| "[]".into());
            let tags_json = serde_json::to_string(&derive_fact_tags(&fact, &cat)).unwrap_or_else(|_| "[]".into());
            updated += tx
                .execute(
                    "UPDATE episodic_memories SET embedding = ?1, tags = ?2, embedding_version = ?3 WHERE id = ?4 AND user_id = ?5;",
                    params![emb_json, tags_json, target_version, id, uid],
                )
                .map_err(|e| e.to_string())?;
        }
        tx.commit().map_err(|e| e.to_string())?;
        Ok(updated)
    }

    /// Retrieves relevant summaries from OTHER conversations belonging to the same user.
    pub fn search_other_session_summaries(
        &self,
        user_id: &str,
        current_session_id: &str,
        query: &str,
        limit: usize,
    ) -> Vec<SessionSummary> {
        let uid = Self::clean_uid(user_id);
        let cur_sid = Self::clean_sid(current_session_id);
        let Ok(conn) = self.db.open() else { return Vec::new(); };
        let Ok(mut stmt) = conn.prepare(
            "SELECT session_id, user_id, summary, last_summarized_msg_id, updated_at
             FROM session_summaries
             WHERE user_id = ?1 AND session_id != ?2 AND TRIM(summary) != ''
             ORDER BY updated_at DESC
             LIMIT 30;"
        ) else { return Vec::new(); };
        let Ok(rows) = stmt.query_map(params![uid, cur_sid], |r| {
            Ok(SessionSummary {
                session_id: r.get(0)?,
                user_id: r.get(1)?,
                summary: r.get(2)?,
                last_summarized_msg_id: r.get(3)?,
                updated_at: r.get(4)?,
            })
        }) else { return Vec::new(); };

        let q_vec = embed_text(query);
        let q_terms: HashSet<String> = tokenize_terms(query).into_iter().collect();
        let mut ranked: Vec<(f64, SessionSummary)> = rows
            .filter_map(|x| x.ok())
            .filter_map(|s| {
                let s_vec = embed_text(&s.summary);
                let cos = cosine_similarity(&q_vec, &s_vec) as f64;
                let s_terms: HashSet<String> = tokenize_terms(&s.summary).into_iter().collect();
                let lex = if q_terms.is_empty() {
                    0.0
                } else {
                    q_terms.intersection(&s_terms).count() as f64 / q_terms.len().max(1) as f64
                };
                let rec = recency_decay(&s.updated_at, 14.0);
                let score = 0.55 * cos + 0.25 * lex + 0.20 * rec;
                (cos >= 0.12 || lex >= 0.25 || score >= 0.25).then_some((score, s))
            })
            .collect();
        ranked.sort_by(|a, b| b.0.total_cmp(&a.0));
        ranked.into_iter().take(limit.clamp(1, 5)).map(|(_, s)| s).collect()
    }

    pub fn get_session_messages_to_summarize(
        &self,
        user_id: &str,
        session_id: &str,
        window_size: usize,
    ) -> (SessionSummary, Vec<SessionTurn>) {
        let uid = Self::clean_uid(user_id);
        let sid = Self::clean_sid(session_id);
        let sum_rec = self.get_session_summary(&uid, &sid);
        let Ok(conn) = self.db.open() else { return (sum_rec, Vec::new()); };
        let Ok(mut stmt) = conn.prepare(
            "SELECT id, session_id, user_id, role, content, client_message_id, status, created_at, message_uid
             FROM session_turns WHERE user_id = ?1 AND session_id = ?2 ORDER BY id ASC;"
        ) else { return (sum_rec, Vec::new()); };
        let Ok(rows) = stmt.query_map(params![uid, sid], map_turn_row) else { return (sum_rec, Vec::new()); };
        let all_turns: Vec<SessionTurn> = rows.filter_map(|x| x.ok()).collect();
        if all_turns.len() <= window_size {
            return (sum_rec, Vec::new());
        }
        let cutoff = all_turns.len() - window_size;
        let last_id = sum_rec.last_summarized_msg_id;
        let overflow = all_turns[..cutoff].iter().filter(|t| t.id > last_id).cloned().collect();
        (sum_rec, overflow)
    }

    pub fn get_session_summary(&self, user_id: &str, session_id: &str) -> SessionSummary {
        let uid = Self::clean_uid(user_id);
        let sid = Self::clean_sid(session_id);
        let fallback = SessionSummary {
            session_id: sid.clone(),
            user_id: uid.clone(),
            summary: String::new(),
            last_summarized_msg_id: 0,
            updated_at: String::new(),
        };
        let Ok(conn) = self.db.open() else { return fallback; };
        conn.query_row(
            "SELECT session_id, user_id, summary, last_summarized_msg_id, updated_at
             FROM session_summaries WHERE user_id = ?1 AND session_id = ?2;",
            params![uid, sid],
            |r| {
                Ok(SessionSummary {
                    session_id: r.get(0)?,
                    user_id: r.get(1)?,
                    summary: r.get(2)?,
                    last_summarized_msg_id: r.get(3)?,
                    updated_at: r.get(4)?,
                })
            },
        )
        .unwrap_or(fallback)
    }

    pub fn upsert_session_summary(
        &self,
        user_id: &str,
        session_id: &str,
        summary: &str,
        last_summarized_msg_id: i64,
    ) -> SessionSummary {
        let uid = Self::clean_uid(user_id);
        let sid = Self::clean_sid(session_id);
        let now = Utc::now().to_rfc3339();
        let clean_sum = summary.trim().to_string();
        if let Ok(conn) = self.db.open() {
            let _ = conn.execute(
                "INSERT INTO session_summaries (session_id, user_id, summary, last_summarized_msg_id, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(user_id, session_id) DO UPDATE SET
                   summary = excluded.summary,
                   last_summarized_msg_id = excluded.last_summarized_msg_id,
                   updated_at = excluded.updated_at;",
                params![sid, uid, clean_sum, last_summarized_msg_id, now],
            );
        }
        SessionSummary {
            session_id: sid,
            user_id: uid,
            summary: clean_sum,
            last_summarized_msg_id,
            updated_at: now,
        }
    }

    pub fn clear_user_memories(&self, user_id: &str, session_id: Option<&str>) -> serde_json::Value {
        let uid = Self::clean_uid(user_id);
        let Ok(conn) = self.db.open() else {
            return serde_json::json!({"core_deleted": 0, "episodic_deleted": 0, "turns_deleted": 0, "summaries_deleted": 0});
        };
        if let Some(sid) = session_id {
            let t_del = conn.execute("DELETE FROM session_turns WHERE user_id = ?1 AND session_id = ?2;", params![uid, sid]).unwrap_or(0);
            let s_del = conn.execute("DELETE FROM session_summaries WHERE user_id = ?1 AND session_id = ?2;", params![uid, sid]).unwrap_or(0);
            return serde_json::json!({"core_deleted": 0, "episodic_deleted": 0, "turns_deleted": t_del, "summaries_deleted": s_del});
        }
        let c_del = conn.execute("DELETE FROM core_memories WHERE user_id = ?1;", params![uid]).unwrap_or(0);
        let e_del = conn.execute("DELETE FROM episodic_memories WHERE user_id = ?1;", params![uid]).unwrap_or(0);
        let _ = conn.execute("DELETE FROM memory_relations WHERE user_id = ?1;", params![uid]);
        let t_del = conn.execute("DELETE FROM session_turns WHERE user_id = ?1;", params![uid]).unwrap_or(0);
        let s_del = conn.execute("DELETE FROM session_summaries WHERE user_id = ?1;", params![uid]).unwrap_or(0);
        serde_json::json!({
            "core_deleted": c_del,
            "episodic_deleted": e_del,
            "turns_deleted": t_del,
            "summaries_deleted": s_del
        })
    }

    pub fn count_memories(&self) -> serde_json::Value {
        let Ok(conn) = self.db.open() else {
            return serde_json::json!({"core": 0, "episodic": 0, "relations": 0, "summaries": 0, "conversations": 0, "turns": 0});
        };
        let core: i64 = conn.query_row("SELECT COUNT(*) FROM core_memories;", [], |r| r.get(0)).unwrap_or(0);
        let episodic: i64 = conn.query_row("SELECT COUNT(*) FROM episodic_memories;", [], |r| r.get(0)).unwrap_or(0);
        let relations: i64 = conn.query_row("SELECT COUNT(*) FROM memory_relations;", [], |r| r.get(0)).unwrap_or(0);
        let summaries: i64 = conn.query_row("SELECT COUNT(*) FROM session_summaries;", [], |r| r.get(0)).unwrap_or(0);
        let conversations: i64 = conn.query_row("SELECT COUNT(*) FROM conversations;", [], |r| r.get(0)).unwrap_or(0);
        let turns: i64 = conn.query_row("SELECT COUNT(*) FROM session_turns;", [], |r| r.get(0)).unwrap_or(0);
        serde_json::json!({"core": core, "episodic": episodic, "relations": relations, "summaries": summaries, "conversations": conversations, "turns": turns})
    }

    pub fn export_snapshot(&self) -> crate::memory::hybrid_sync::MemorySnapshot {
        let mut core_memories = Vec::new();
        let mut episodic_memories = Vec::new();
        let mut memory_relations = Vec::new();
        let mut session_summaries = Vec::new();
        let mut conversations = Vec::new();
        let mut session_turns = Vec::new();
        let mut telegram_state = std::collections::HashMap::new();
        let mut tombstones = Vec::new();
        let mut task_states = Vec::new();
        if let Ok(conn) = self.db.open() {
            if let Ok(mut stmt) = conn.prepare("SELECT id, user_id, key, value, updated_at FROM core_memories ORDER BY updated_at ASC;") {
                if let Ok(rows) = stmt.query_map([], |r| {
                    Ok(CoreMemory { id: r.get(0)?, user_id: r.get(1)?, key: r.get(2)?, value: r.get(3)?, updated_at: r.get(4)? })
                }) {
                    core_memories = rows.filter_map(|x| x.ok()).collect();
                }
            }
            if let Ok(mut stmt) = conn.prepare("SELECT id, user_id, fact, category, importance, source_session_id, COALESCE(access_count, 0), last_accessed_at, COALESCE(tags, '[]'), created_at, updated_at, source_message_id, COALESCE(confidence, 0.85), COALESCE(embedding_version, 1) FROM episodic_memories ORDER BY updated_at DESC LIMIT 1000;") {
                if let Ok(rows) = stmt.query_map([], map_episodic_row) {
                    episodic_memories = rows.filter_map(|x| x.ok()).collect();
                }
            }
            if let Ok(mut stmt) = conn.prepare("SELECT id, user_id, source_id, target_id, relation_type, detail, weight, created_at FROM memory_relations ORDER BY created_at DESC LIMIT 1500;") {
                if let Ok(rows) = stmt.query_map([], |r| {
                    Ok(MemoryRelation { id: r.get(0)?, user_id: r.get(1)?, source_id: r.get(2)?, target_id: r.get(3)?, relation_type: r.get(4)?, detail: r.get(5)?, weight: r.get(6)?, created_at: r.get(7)? })
                }) {
                    memory_relations = rows.filter_map(|x| x.ok()).collect();
                }
            }
            if let Ok(mut stmt) = conn.prepare("SELECT session_id, user_id, summary, last_summarized_msg_id, updated_at FROM session_summaries ORDER BY updated_at DESC LIMIT 200;") {
                if let Ok(rows) = stmt.query_map([], |r| {
                    Ok(SessionSummary { session_id: r.get(0)?, user_id: r.get(1)?, summary: r.get(2)?, last_summarized_msg_id: r.get(3)?, updated_at: r.get(4)? })
                }) {
                    session_summaries = rows.filter_map(|x| x.ok()).collect();
                }
            }
            if let Ok(mut stmt) = conn.prepare(
                "SELECT id, user_id, title, platform, is_archived, created_at, updated_at
                 FROM conversations ORDER BY updated_at DESC LIMIT 500;"
            ) {
                if let Ok(rows) = stmt.query_map([], |r| {
                    Ok(ConversationRecord {
                        id: r.get(0)?,
                        user_id: r.get(1)?,
                        title: r.get(2)?,
                        platform: r.get(3)?,
                        is_archived: r.get::<_, i64>(4)? != 0,
                        message_count: 0,
                        last_message_preview: String::new(),
                        created_at: r.get(5)?,
                        updated_at: r.get(6)?,
                    })
                }) {
                    conversations = rows.filter_map(|x| x.ok()).collect();
                }
            }
            if let Ok(mut stmt) = conn.prepare(
                "SELECT id, session_id, user_id, role, content, client_message_id, status, created_at, message_uid
                 FROM session_turns ORDER BY id DESC LIMIT 2000;"
            ) {
                if let Ok(rows) = stmt.query_map([], map_turn_row) {
                    session_turns = rows.filter_map(|x| x.ok()).collect();
                    session_turns.reverse();
                }
            }
            if let Ok(mut stmt) = conn.prepare(
                "SELECT entity_type, entity_id, user_id, deleted_at
                 FROM sync_tombstones ORDER BY deleted_at DESC LIMIT 2000;"
            ) {
                if let Ok(rows) = stmt.query_map([], |r| {
                    Ok(SyncTombstone {
                        entity_type: r.get(0)?,
                        entity_id: r.get(1)?,
                        user_id: r.get(2)?,
                        deleted_at: r.get(3)?,
                    })
                }) {
                    tombstones = rows.filter_map(|x| x.ok()).collect();
                }
            }
            if let Ok(mut stmt) = conn.prepare(
                "SELECT user_id, conversation_id, pending_question, options_json, selected_option, next_step, status, updated_at
                 FROM task_state ORDER BY updated_at DESC LIMIT 500;"
            ) {
                if let Ok(rows) = stmt.query_map([], |r| {
                    let raw_opts: String = r.get(3)?;
                    Ok(TaskStateRecord {
                        user_id: r.get(0)?,
                        conversation_id: r.get(1)?,
                        pending_question: r.get(2)?,
                        options: serde_json::from_str(&raw_opts).unwrap_or_default(),
                        selected_option: r.get(4)?,
                        next_step: r.get(5)?,
                        status: r.get(6)?,
                        updated_at: r.get(7)?,
                    })
                }) {
                    task_states = rows.filter_map(|x| x.ok()).collect();
                }
            }
            // Export ONLY non-secret Telegram pairing & active-conversation pointers (never tokens or API keys).
            if let Ok(mut stmt) = conn.prepare(
                "SELECT key, value FROM system_settings
                 WHERE key = 'paired_telegram_chat_id' OR key LIKE 'active_conv_%';"
            ) {
                if let Ok(rows) = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))) {
                    for (k, v) in rows.filter_map(|x| x.ok()) {
                        if !v.trim().is_empty() {
                            telegram_state.insert(k, v);
                        }
                    }
                }
            }
        }
        crate::memory::hybrid_sync::MemorySnapshot {
            version: 4,
            exported_at: Utc::now().to_rfc3339(),
            core_memories,
            episodic_memories,
            memory_relations,
            session_summaries,
            conversations,
            session_turns,
            telegram_state,
            tombstones,
            task_states,
        }
    }

    /// Atomic transactional merge honoring deletion tombstones so deleted chats/memories never resurrect.
    pub fn merge_snapshot(&self, snap: &crate::memory::hybrid_sync::MemorySnapshot) -> serde_json::Value {
        let mut core_merged = 0usize;
        let mut ep_merged = 0usize;
        let mut rel_merged = 0usize;
        let mut sum_merged = 0usize;
        let mut conv_merged = 0usize;
        let mut turns_merged = 0usize;
        let mut tg_state_merged = 0usize;
        let mut tombstones_applied = 0usize;
        let Ok(mut conn) = self.db.open() else {
            return serde_json::json!({"error": "Failed to open SQLite DB for merge"});
        };
        let Ok(tx) = conn.transaction() else {
            return serde_json::json!({"error": "Failed to begin merge transaction"});
        };

        // 1. Ingest tombstones FIRST and purge any matching local rows older than deletion time
        let mut tomb_set: HashSet<(String, String, String)> = HashSet::new();
        for tb in &snap.tombstones {
            let _ = tx.execute(
                "INSERT INTO sync_tombstones (entity_type, entity_id, user_id, deleted_at)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(entity_type, entity_id, user_id) DO UPDATE SET
                   deleted_at = CASE WHEN excluded.deleted_at > sync_tombstones.deleted_at THEN excluded.deleted_at ELSE sync_tombstones.deleted_at END;",
                params![tb.entity_type, tb.entity_id, tb.user_id, tb.deleted_at],
            );
            tomb_set.insert((tb.entity_type.clone(), tb.entity_id.clone(), tb.user_id.clone()));
            match tb.entity_type.as_str() {
                "conversation" => {
                    tombstones_applied += tx.execute("DELETE FROM conversations WHERE id = ?1 AND user_id = ?2 AND updated_at <= ?3;", params![tb.entity_id, tb.user_id, tb.deleted_at]).unwrap_or(0);
                    let _ = tx.execute("DELETE FROM session_turns WHERE session_id = ?1 AND user_id = ?2 AND created_at <= ?3;", params![tb.entity_id, tb.user_id, tb.deleted_at]);
                    let _ = tx.execute("DELETE FROM session_summaries WHERE session_id = ?1 AND user_id = ?2 AND updated_at <= ?3;", params![tb.entity_id, tb.user_id, tb.deleted_at]);
                }
                "episodic" => {
                    tombstones_applied += tx.execute("DELETE FROM episodic_memories WHERE id = ?1 AND user_id = ?2 AND updated_at <= ?3;", params![tb.entity_id, tb.user_id, tb.deleted_at]).unwrap_or(0);
                    let _ = tx.execute("DELETE FROM memory_relations WHERE user_id = ?1 AND (source_id = ?2 OR target_id = ?2);", params![tb.user_id, tb.entity_id]);
                }
                "core" => {
                    tombstones_applied += tx.execute("DELETE FROM core_memories WHERE id = ?1 AND user_id = ?2 AND updated_at <= ?3;", params![tb.entity_id, tb.user_id, tb.deleted_at]).unwrap_or(0);
                }
                _ => {}
            }
        }
        // Load all local tombstones too so an older snapshot can NEVER resurrect locally deleted data
        if let Ok(mut stmt) = tx.prepare("SELECT entity_type, entity_id, user_id FROM sync_tombstones;") {
            if let Ok(rows) = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?))) {
                for row in rows.filter_map(|x| x.ok()) {
                    tomb_set.insert(row);
                }
            }
        }

        for c in &snap.core_memories {
            if tomb_set.contains(&("core".into(), c.id.clone(), c.user_id.clone()))
                || tomb_set.contains(&("core_key".into(), c.key.to_lowercase(), c.user_id.clone()))
            {
                continue;
            }
            if tx.execute(
                "INSERT INTO core_memories (id, user_id, key, value, updated_at) VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(user_id, key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at
                 WHERE excluded.updated_at > core_memories.updated_at;",
                params![c.id, c.user_id, c.key, c.value, c.updated_at],
            ).map(|n| n > 0).unwrap_or(false) {
                core_merged += 1;
            }
        }
        for e in &snap.episodic_memories {
            if tomb_set.contains(&("episodic".into(), e.id.clone(), e.user_id.clone())) {
                continue;
            }
            let emb_json = serde_json::to_string(&embed_text(&e.fact)).unwrap_or_else(|_| "[]".into());
            let tags_json = serde_json::to_string(&e.tags).unwrap_or_else(|_| "[]".into());
            if tx.execute(
                "INSERT INTO episodic_memories (id, user_id, fact, category, importance, embedding, embedding_version, source_session_id, source_message_id, confidence, access_count, last_accessed_at, tags, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)
                 ON CONFLICT(id) DO UPDATE SET fact = excluded.fact, category = excluded.category, importance = excluded.importance, embedding = excluded.embedding, tags = excluded.tags, access_count = MAX(episodic_memories.access_count, excluded.access_count), updated_at = excluded.updated_at
                 WHERE excluded.updated_at > episodic_memories.updated_at;",
                params![e.id, e.user_id, e.fact, e.category, e.importance, emb_json, e.embedding_version.max(1), e.source_session_id, e.source_message_id, e.confidence, e.access_count, e.last_accessed_at, tags_json, e.created_at, e.updated_at],
            ).map(|n| n > 0).unwrap_or(false) {
                ep_merged += 1;
            }
        }
        for rel in &snap.memory_relations {
            if tomb_set.contains(&("episodic".into(), rel.source_id.clone(), rel.user_id.clone()))
                || tomb_set.contains(&("episodic".into(), rel.target_id.clone(), rel.user_id.clone()))
            {
                continue;
            }
            if tx.execute(
                "INSERT OR IGNORE INTO memory_relations (id, user_id, source_id, target_id, relation_type, detail, weight, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8);",
                params![rel.id, rel.user_id, rel.source_id, rel.target_id, rel.relation_type, rel.detail, rel.weight, rel.created_at],
            ).map(|n| n > 0).unwrap_or(false) {
                rel_merged += 1;
            }
        }
        for cv in &snap.conversations {
            if tomb_set.contains(&("conversation".into(), cv.id.clone(), cv.user_id.clone())) {
                continue;
            }
            if tx.execute(
                "INSERT INTO conversations (id, user_id, title, platform, is_archived, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                 ON CONFLICT(id) DO UPDATE SET
                   title = excluded.title,
                   platform = excluded.platform,
                   is_archived = excluded.is_archived,
                   updated_at = excluded.updated_at
                 WHERE excluded.updated_at > conversations.updated_at
                   AND conversations.user_id = excluded.user_id;",
                params![cv.id, cv.user_id, cv.title, cv.platform, if cv.is_archived { 1 } else { 0 }, cv.created_at, cv.updated_at],
            ).map(|n| n > 0).unwrap_or(false) {
                conv_merged += 1;
            }
        }
        for t in &snap.session_turns {
            let uid = Self::clean_uid(&t.user_id);
            let sid = Self::clean_sid(&t.session_id);
            if t.content.trim().is_empty() || tomb_set.contains(&("conversation".into(), sid.clone(), uid.clone())) {
                continue;
            }
            let owner: Option<String> = tx
                .query_row("SELECT user_id FROM conversations WHERE id = ?1;", params![sid], |r| r.get(0))
                .optional()
                .ok()
                .flatten();
            if let Some(existing_owner) = owner {
                if existing_owner != uid {
                    continue;
                }
            } else {
                let _ = tx.execute(
                    "INSERT INTO conversations (id, user_id, title, platform, is_archived, created_at, updated_at)
                     VALUES (?1, ?2, ?3, 'restored', 0, ?4, ?4);",
                    params![sid, uid, Self::derive_title(&t.content), t.created_at],
                );
            }
            let msg_uid_opt = t.message_uid.as_deref().map(str::trim).filter(|s| !s.is_empty());
            if let Some(muid) = msg_uid_opt {
                let uid_exists = tx
                    .query_row("SELECT 1 FROM session_turns WHERE message_uid = ?1 LIMIT 1;", params![muid], |_| Ok(true))
                    .optional()
                    .ok()
                    .flatten()
                    .unwrap_or(false);
                if uid_exists {
                    continue;
                }
            }
            let cmid = t.client_message_id.as_deref().map(str::trim).filter(|s| !s.is_empty());
            let exists = if let Some(cid) = cmid {
                tx.query_row(
                    "SELECT 1 FROM session_turns WHERE user_id = ?1 AND session_id = ?2 AND role = ?3 AND client_message_id = ?4 LIMIT 1;",
                    params![uid, sid, t.role, cid],
                    |_| Ok(true),
                )
                .optional()
                .ok()
                .flatten()
                .unwrap_or(false)
            } else {
                tx.query_row(
                    "SELECT 1 FROM session_turns WHERE user_id = ?1 AND session_id = ?2 AND role = ?3 AND content = ?4 AND created_at = ?5 LIMIT 1;",
                    params![uid, sid, t.role, t.content, t.created_at],
                    |_| Ok(true),
                )
                .optional()
                .ok()
                .flatten()
                .unwrap_or(false)
            };
            if exists {
                continue;
            }
            let clean_status = if matches!(t.status.as_str(), "pending" | "completed" | "failed" | "interrupted") {
                t.status.as_str()
            } else {
                "completed"
            };
            let assigned_uid = msg_uid_opt.map(str::to_string).unwrap_or_else(|| Uuid::new_v4().to_string());
            if tx.execute(
                "INSERT INTO session_turns (message_uid, session_id, user_id, role, content, client_message_id, status, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8);",
                params![assigned_uid, sid, uid, t.role, t.content, cmid, clean_status, t.created_at],
            ).map(|n| n > 0).unwrap_or(false) {
                turns_merged += 1;
            }
        }
        for s in &snap.session_summaries {
            if tomb_set.contains(&("conversation".into(), s.session_id.clone(), s.user_id.clone())) {
                continue;
            }
            if tx.execute(
                "INSERT INTO session_summaries (session_id, user_id, summary, last_summarized_msg_id, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(session_id, user_id) DO UPDATE SET summary = excluded.summary, last_summarized_msg_id = excluded.last_summarized_msg_id, updated_at = excluded.updated_at
                 WHERE excluded.updated_at > session_summaries.updated_at;",
                params![s.session_id, s.user_id, s.summary, s.last_summarized_msg_id, s.updated_at],
            ).map(|n| n > 0).unwrap_or(false) {
                sum_merged += 1;
            }
        }
        for ts in &snap.task_states {
            if tomb_set.contains(&("conversation".into(), ts.conversation_id.clone(), ts.user_id.clone())) {
                continue;
            }
            let opts_json = serde_json::to_string(&ts.options).unwrap_or_else(|_| "[]".into());
            let _ = tx.execute(
                "INSERT INTO task_state (user_id, conversation_id, pending_question, options_json, selected_option, next_step, status, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                 ON CONFLICT(user_id, conversation_id) DO UPDATE SET
                   pending_question = excluded.pending_question, options_json = excluded.options_json,
                   selected_option = excluded.selected_option, next_step = excluded.next_step,
                   status = excluded.status, updated_at = excluded.updated_at
                 WHERE excluded.updated_at > task_state.updated_at;",
                params![ts.user_id, ts.conversation_id, ts.pending_question, opts_json, ts.selected_option, ts.next_step, ts.status, ts.updated_at],
            );
        }
        for (k, v) in &snap.telegram_state {
            let allowed_key = k == "paired_telegram_chat_id" || k.starts_with("active_conv_");
            if !allowed_key || v.trim().is_empty() {
                continue;
            }
            if k.starts_with("active_conv_") && tomb_set.iter().any(|(et, eid, _)| et == "conversation" && eid == v.trim()) {
                continue;
            }
            if tx.execute(
                "INSERT OR IGNORE INTO system_settings (key, value) VALUES (?1, ?2);",
                params![k, v.trim()],
            ).map(|n| n > 0).unwrap_or(false) {
                tg_state_merged += 1;
            }
        }
        if let Err(e) = tx.commit() {
            return serde_json::json!({"error": format!("Merge commit failed: {}", e)});
        }
        serde_json::json!({
            "core_merged": core_merged,
            "episodic_merged": ep_merged,
            "relations_merged": rel_merged,
            "summaries_merged": sum_merged,
            "conversations_merged": conv_merged,
            "turns_merged": turns_merged,
            "telegram_state_merged": tg_state_merged,
            "tombstones_applied": tombstones_applied,
        })
    }
}

fn map_turn_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<SessionTurn> {
    Ok(SessionTurn {
        id: r.get(0)?,
        session_id: r.get(1)?,
        user_id: r.get(2)?,
        role: r.get(3)?,
        content: r.get(4)?,
        client_message_id: r.get(5)?,
        status: r.get(6)?,
        created_at: r.get(7)?,
        message_uid: r.get(8).ok().flatten(),
    })
}

fn map_episodic_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<EpisodicMemory> {
    let tags_raw: String = r.get(8)?;
    let tags: Vec<String> = serde_json::from_str(&tags_raw).unwrap_or_default();
    Ok(EpisodicMemory {
        id: r.get(0)?,
        user_id: r.get(1)?,
        fact: r.get(2)?,
        category: r.get(3)?,
        importance: r.get(4)?,
        source_session_id: r.get(5)?,
        access_count: r.get(6)?,
        last_accessed_at: r.get(7)?,
        tags,
        created_at: r.get(9)?,
        updated_at: r.get(10)?,
        source_message_id: r.get(11).ok().flatten(),
        confidence: r.get(12).unwrap_or(0.85),
        embedding_version: r.get(13).unwrap_or(1),
    })
}
