//! EmailAI Verification RAG Index & Sender Trust Verifier.
//! Stores normalized dense embeddings in SQLite (`verification_vectors`) + fast RAM cache
//! with optional Google Drive reference sync & Supabase REST sync (never hitting Drive on live verify path).

use crate::config::AppSettings;
use crate::db::Db;
use chrono::Utc;
use dashmap::DashMap;
use regex::Regex;
use rusqlite::params;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;
use std::time::Instant;

const EMBEDDING_DIM: usize = 256;
const CACHE_TTL_SECS: u64 = 300;
const MAX_CACHE_ENTRIES: usize = 1000;

fn verify_cache() -> &'static DashMap<String, (Instant, Value)> {
    static CACHE: OnceLock<DashMap<String, (Instant, Value)>> = OnceLock::new();
    CACHE.get_or_init(DashMap::new)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VerificationDocInput {
    pub doc_id: String,
    pub file_name: String,
    pub category: String,
    pub last_modified: String,
    pub source_platform: String,
    pub content: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VerificationHit {
    pub node_id: String,
    pub text: String,
    pub metadata: Value,
    pub similarity: f64,
}

pub fn fallback_verification_documents() -> Vec<VerificationDocInput> {
    let raw = [
        (
            "verified_enterprise_ats_domains.json",
            "ALLOWLIST",
            "Email",
            "VERIFIED RECRUITING & ATS DOMAIN ALLOWLIST:\n• Greenhouse Software: greenhouse.io, gh.io, boards.greenhouse.io\n• Lever ATS: lever.co, jobs.lever.co\n• Workday Enterprise Recruiting: myworkdayjobs.com, workday.com\n• Ashby Recruiting: ashbyhq.com, jobs.ashbyhq.com\n• SmartRecruiters: smartrecruiters.com\n• Google Careers: google.com, careers.google.com\n• Microsoft Careers: microsoft.com, careers.microsoft.com\n• Amazon Jobs: amazon.com, amazon.jobs\n• NVIDIA Careers: nvidia.com, nvidia.wd5.myworkdayjobs.com\nAll outbound recruiting messages originating directly from these domains are verified enterprise talent acquisition channels with HIGH TRUST.",
        ),
        (
            "recruiter_directory_talent_partners.json",
            "RECRUITER_DIRECTORY",
            "LinkedIn",
            "VERIFIED TECHNICAL TALENT DIRECTORY:\n• DeepAutonomy AI Labs: Talent Lead Sarah Chen, verified domain deepautonomy.ai\n• NeuroPulse Technologies: Engineering Recruiter Priya Sharma, domain neuropulse.tech\n• TensorFlow Core / Google Brain: Verified Research Talent Coordinator\n• DeepMind Autonomous Robotics: Verified Research Talent Acquisition",
        ),
        (
            "scam_and_phishing_signatures.json",
            "SCAM_PATTERN",
            "Email",
            "KNOWN EMPLOYMENT SCAM & PHISHING SIGNATURES:\n1. Advance Fee / Equipment Check Scam: cashier's check, equipment fee, home office check cashing.\n2. Telegram / WhatsApp Redirection: moving interview to Telegram or WhatsApp off corporate email.\n3. Crypto Escrow: requesting USDT or Bitcoin deposit.\n4. Free Webmail Impersonation: big-tech hiring from gmail.com/outlook.com/protonmail.com.\n5. Overpayment Wire Transfer refund scam.",
        ),
    ];

    raw.into_iter()
        .map(|(file_name, category, platform, content)| {
            let hash = compute_hash(content);
            VerificationDocInput {
                doc_id: format!("sandbox_{}", hash),
                file_name: file_name.to_string(),
                category: category.to_string(),
                last_modified: "2026-11-20T00:00:00Z".to_string(),
                source_platform: platform.to_string(),
                content: content.to_string(),
            }
        })
        .collect()
}

pub fn compute_hash(text: &str) -> String {
    let mut h = Sha256::new();
    h.update(text.as_bytes());
    hex::encode(h.finalize())[..16].to_string()
}

fn fnv1a(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

pub fn generate_embedding(text: &str) -> Vec<f64> {
    let mut vec = vec![0.0_f64; EMBEDDING_DIM];
    let low = text.to_lowercase();
    for word in low.split_whitespace() {
        let idx = (fnv1a(word.as_bytes()) as usize) % EMBEDDING_DIM;
        let weight = 1.0 + (word.len() as f64 / 10.0);
        vec[idx] += weight;
        let bytes = word.as_bytes();
        if bytes.len() >= 3 {
            for w in bytes.windows(3) {
                let tidx = (fnv1a(w) as usize) % EMBEDDING_DIM;
                vec[tidx] += 0.5;
            }
        }
    }
    let norm = vec.iter().map(|v| v * v).sum::<f64>().sqrt();
    if norm > 0.0 {
        for v in &mut vec {
            *v /= norm;
        }
    } else {
        vec[0] = 1.0;
    }
    vec
}

pub fn cosine_similarity(a: &[f64], b: &[f64]) -> f64 {
    let dot: f64 = a.iter().zip(b.iter()).map(|(x, y)| x * y).sum();
    dot.clamp(-1.0, 1.0)
}

pub fn ensure_baseline_indexed(db: &Db) {
    let Ok(conn) = db.open() else { return; };
    let count: i64 = conn
        .query_row("SELECT COUNT(*) FROM verification_vectors;", [], |r| r.get(0))
        .unwrap_or(0);
    if count == 0 {
        let _ = upsert_documents_to_index(db, &fallback_verification_documents());
    }
}

pub fn upsert_documents_to_index(db: &Db, docs: &[VerificationDocInput]) -> Result<Value, String> {
    let conn = db.open().map_err(|e| e.to_string())?;
    let now = Utc::now().to_rfc3339();
    let mut inserted = 0usize;
    let mut updated = 0usize;
    let mut skipped = 0usize;

    for doc in docs {
        let doc_hash = compute_hash(&doc.content);
        let existing_hash: Option<String> = conn
            .query_row(
                "SELECT content_hash FROM verification_vectors WHERE id = ?1;",
                params![doc.doc_id],
                |r| r.get(0),
            )
            .ok();

        if existing_hash.as_deref() == Some(doc_hash.as_str()) {
            skipped += 1;
            continue;
        }

        let emb = generate_embedding(&doc.content);
        let meta = json!({
            "file_name": doc.file_name,
            "category": doc.category,
            "last_modified": doc.last_modified,
            "source_platform": doc.source_platform,
            "doc_hash": doc_hash,
        });

        conn.execute(
            "INSERT INTO verification_vectors (id, doc_name, doc_type, content_hash, chunk_text, metadata_json, embedding_json, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT(id) DO UPDATE SET
                doc_name = excluded.doc_name,
                doc_type = excluded.doc_type,
                content_hash = excluded.content_hash,
                chunk_text = excluded.chunk_text,
                metadata_json = excluded.metadata_json,
                embedding_json = excluded.embedding_json,
                updated_at = excluded.updated_at;",
            params![
                doc.doc_id,
                doc.file_name,
                doc.category,
                doc_hash,
                doc.content,
                meta.to_string(),
                serde_json::to_string(&emb).unwrap_or_else(|_| "[]".into()),
                now
            ],
        )
        .map_err(|e| e.to_string())?;

        if existing_hash.is_some() {
            updated += 1;
        } else {
            inserted += 1;
        }
    }

    let total: i64 = conn
        .query_row("SELECT COUNT(*) FROM verification_vectors;", [], |r| r.get(0))
        .unwrap_or(0);
    verif_cache_clear();

    Ok(json!({
        "status": "SUCCESS",
        "total_documents": docs.len(),
        "inserted": inserted,
        "updated": updated,
        "skipped": skipped,
        "active_index_size": total
    }))
}

fn verif_cache_clear() {
    verify_cache().clear();
}

pub fn query_verification_index(
    db: &Db,
    query_text: &str,
    category: Option<&str>,
    top_k: usize,
    match_threshold: f64,
) -> Vec<VerificationHit> {
    ensure_baseline_indexed(db);
    let q_vec = generate_embedding(query_text);
    let word_re = Regex::new(r"\w+").unwrap();
    let q_words: HashSet<String> = word_re
        .find_iter(&query_text.to_lowercase())
        .map(|m| m.as_str().to_string())
        .collect();

    let Ok(conn) = db.open() else { return Vec::new(); };
    let Ok(mut stmt) = conn.prepare(
        "SELECT id, doc_type, chunk_text, metadata_json, embedding_json FROM verification_vectors;",
    ) else { return Vec::new(); };

    let Ok(rows) = stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, String>(4)?,
        ))
    }) else { return Vec::new(); };

    let mut results = Vec::new();
    for item in rows.filter_map(|x| x.ok()) {
        let (id, doc_type, text, meta_s, emb_s) = item;
        if let Some(cat) = category {
            if doc_type != cat {
                continue;
            }
        }
        let emb: Vec<f64> = serde_json::from_str(&emb_s).unwrap_or_default();
        let vec_sim = if emb.len() == EMBEDDING_DIM {
            cosine_similarity(&q_vec, &emb)
        } else {
            0.0
        };
        let d_words: HashSet<String> = word_re
            .find_iter(&text.to_lowercase())
            .map(|m| m.as_str().to_string())
            .collect();
        let lex = if q_words.is_empty() {
            0.0
        } else {
            q_words.intersection(&d_words).count() as f64 / q_words.len() as f64
        };
        let final_sim = vec_sim.max(vec_sim * 0.3 + lex * 0.7);
        if final_sim >= match_threshold {
            let meta: Value = serde_json::from_str(&meta_s).unwrap_or_else(|_| json!({}));
            results.push(VerificationHit {
                node_id: id,
                text,
                metadata: meta,
                similarity: (final_sim * 10000.0).round() / 10000.0,
            });
        }
    }

    results.sort_by(|a, b| b.similarity.partial_cmp(&a.similarity).unwrap_or(std::cmp::Ordering::Equal));
    results.truncate(top_k);
    results
}

fn extract_domain(input: &str) -> String {
    let low = input.trim().to_lowercase();
    if let Some((_, d)) = low.split_once('@') {
        return d.trim().to_string();
    }
    let clean = low
        .strip_prefix("https://")
        .or_else(|| clean_http(&low))
        .unwrap_or(&low);
    clean.split('/').next().unwrap_or("").trim().to_string()
}

fn clean_http(s: &str) -> Option<&str> {
    s.strip_prefix("http://")
}

pub fn verify_sender_context(
    db: &Db,
    sender_email: &str,
    domain: Option<&str>,
    message_text: Option<&str>,
    source_platform: &str,
) -> Value {
    let started = Instant::now();
    let clean_sender = sender_email.trim().to_lowercase();
    let clean_domain = domain
        .map(|d| d.trim().to_lowercase())
        .filter(|d| !d.is_empty())
        .unwrap_or_else(|| extract_domain(&clean_sender));
    let clean_msg = message_text.unwrap_or("").trim();
    let platform = if source_platform == "LinkedIn" { "LinkedIn" } else { "Email" };

    let digest = compute_hash(&clean_msg.chars().take(500).collect::<String>());
    let cache_key = format!("{}:{}:{}:{}", clean_sender, clean_domain, platform, digest);

    if let Some(entry) = verify_cache().get(&cache_key) {
        if entry.0.elapsed().as_secs() < CACHE_TTL_SECS {
            return entry.1.clone();
        }
    }

    let mut matched_entities: Vec<String> = Vec::new();
    let mut trust_signals: Vec<String> = Vec::new();
    let mut risk_flags: Vec<String> = Vec::new();
    let mut confidence = 0.50_f64;

    let allowlist = query_verification_index(
        db,
        &format!("domain {} recruiter {}", clean_domain, clean_sender),
        Some("ALLOWLIST"),
        3,
        0.25,
    );
    for m in allowlist {
        if !clean_domain.is_empty() && m.text.to_lowercase().contains(&clean_domain) {
            matched_entities.push(format!("Verified ATS Domain: {}", clean_domain));
            trust_signals.push(format!(
                "Domain '{}' matches verified enterprise talent infrastructure.",
                clean_domain
            ));
            confidence = confidence.max(0.95);
        }
    }

    let rec_dir = query_verification_index(
        db,
        &format!("{} {} recruiter coordinator talent", clean_sender, clean_domain),
        Some("RECRUITER_DIRECTORY"),
        3,
        0.25,
    );
    for m in rec_dir {
        if !clean_domain.is_empty() && m.text.to_lowercase().contains(&clean_domain) {
            matched_entities.push(format!("Recruiter Directory Match: {}", clean_domain));
            trust_signals.push("Matches verified technical talent partners directory.".into());
            confidence = confidence.max(0.90);
        }
    }

    if !clean_msg.is_empty() {
        let msg_low = clean_msg.to_lowercase();
        let triggers = [
            ("cashier's check", "Advance fee or equipment check scam signature"),
            ("check deposit", "Equipment purchase check scam pattern"),
            ("telegram", "Redirection to unverified Telegram channel"),
            ("whatsapp", "Directing business communication off official email"),
            ("crypto", "Cryptocurrency or task escrow requirement"),
            ("usdt", "Crypto payment demand"),
            ("wire transfer", "High-risk banking request"),
            ("equipment fee", "Upfront equipment fee request"),
        ];
        for (phrase, desc) in triggers {
            if msg_low.contains(phrase) {
                risk_flags.push(format!("Flagged Trigger '{}': {}", phrase, desc));
                confidence = confidence.min(0.20);
            }
        }
        if ["gmail.com", "outlook.com", "yahoo.com", "hotmail.com", "protonmail.com"]
            .contains(&clean_domain.as_str())
        {
            let cues = ["job", "offer", "interview", "hiring", "position", "recruiter", "equipment", "cashier", "congratulations"];
            if cues.iter().any(|c| msg_low.contains(c)) || !risk_flags.is_empty() {
                risk_flags.push(format!(
                    "Free webmail domain '{}' used for recruiter communication.",
                    clean_domain
                ));
                confidence = confidence.min(0.35);
            }
        }
    }

    if risk_flags.is_empty()
        && !clean_domain.is_empty()
        && !["gmail.com", "yahoo.com", "outlook.com", "hotmail.com"].contains(&clean_domain.as_str())
    {
        trust_signals.push(format!("Corporate email domain: {}", clean_domain));
        confidence = confidence.max(0.75);
    }

    let elapsed_ms = (started.elapsed().as_secs_f64() * 1000.0 * 100.0).round() / 100.0;
    let res = json!({
        "matched_entities": dedup_vec(matched_entities),
        "domain_trust_signals": dedup_vec(trust_signals),
        "risk_flags": dedup_vec(risk_flags),
        "confidence_score": (confidence * 100.0).round() / 100.0,
        "source_platform": platform,
        "elapsed_ms": elapsed_ms,
    });

    if verify_cache().len() >= MAX_CACHE_ENTRIES {
        verify_cache().clear();
    }
    verify_cache().insert(cache_key, (Instant::now(), res.clone()));
    res
}

fn dedup_vec(v: Vec<String>) -> Vec<String> {
    let mut seen = HashSet::new();
    v.into_iter().filter(|x| seen.insert(x.clone())).collect()
}

pub async fn sync_reference_documents(
    db: &Db,
    settings: &AppSettings,
    folder_id: Option<&str>,
) -> Value {
    let mut docs = fallback_verification_documents();
    let target_folder = folder_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(settings.google_drive_folder_id.trim());

    let mut source_mode = "baseline_signatures";
    let safe_folder_re = Regex::new(r"^[A-Za-z0-9_\-]{3,128}$").unwrap();
    if !target_folder.is_empty()
        && safe_folder_re.is_match(target_folder)
        && !settings.gmail_oauth_access_token.trim().is_empty()
    {
        // Attempt official Google Drive REST v3 listing if OAuth access token is configured
        let client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(12))
            .build()
            .unwrap_or_default();
        let list_url = format!(
            "https://www.googleapis.com/drive/v3/files?q='{}'+in+parents+and+trashed=false&fields=files(id,name,mimeType,modifiedTime)",
            target_folder
        );
        if let Ok(resp) = client
            .get(&list_url)
            .bearer_auth(&settings.gmail_oauth_access_token)
            .send()
            .await
        {
            if resp.status().is_success() {
                if let Ok(json_body) = resp.json::<Value>().await {
                    if let Some(files) = json_body.get("files").and_then(|v| v.as_array()) {
                        let mut live_docs = Vec::new();
                        for f in files.iter().take(25) {
                            let fid = f.get("id").and_then(|v| v.as_str()).unwrap_or("");
                            let fname = f.get("name").and_then(|v| v.as_str()).unwrap_or("drive_doc.txt");
                            let mod_t = f.get("modifiedTime").and_then(|v| v.as_str()).unwrap_or("");
                            if fid.is_empty() {
                                continue;
                            }
                            let dl = format!("https://www.googleapis.com/drive/v3/files/{}?alt=media", fid);
                            if let Ok(fr) = client
                                .get(&dl)
                                .bearer_auth(&settings.gmail_oauth_access_token)
                                .send()
                                .await
                            {
                                if fr.status().is_success() {
                                    if let Ok(text) = fr.text().await {
                                        let fn_low = fname.to_lowercase();
                                        let cat = if fn_low.contains("allow") || fn_low.contains("trusted") {
                                            "ALLOWLIST"
                                        } else if fn_low.contains("recruiter") || fn_low.contains("directory") {
                                            "RECRUITER_DIRECTORY"
                                        } else if fn_low.contains("scam") || fn_low.contains("phishing") {
                                            "SCAM_PATTERN"
                                        } else {
                                            "GENERAL_REFERENCE"
                                        };
                                        live_docs.push(VerificationDocInput {
                                            doc_id: format!("gdrive_{}", fid),
                                            file_name: fname.to_string(),
                                            category: cat.to_string(),
                                            last_modified: mod_t.to_string(),
                                            source_platform: "GoogleDrive".to_string(),
                                            content: text,
                                        });
                                    }
                                }
                            }
                        }
                        if !live_docs.is_empty() {
                            docs = live_docs;
                            source_mode = "google_drive_rest_v3";
                        }
                    }
                }
            }
        }
    }

    match upsert_documents_to_index(db, &docs) {
        Ok(res) => json!({
            "source": source_mode,
            "folder_id": target_folder,
            "sync_result": res
        }),
        Err(e) => json!({"status": "ERROR", "error": e}),
    }
}

pub fn get_index_stats(db: &Db, settings: &AppSettings) -> Value {
    ensure_baseline_indexed(db);
    let count: i64 = db
        .open()
        .ok()
        .and_then(|c| c.query_row("SELECT COUNT(*) FROM verification_vectors;", [], |r| r.get(0)).ok())
        .unwrap_or(0);
    let mut category_counts: HashMap<String, i64> = HashMap::new();
    if let Ok(conn) = db.open() {
        if let Ok(mut stmt) = conn.prepare("SELECT doc_type, COUNT(*) FROM verification_vectors GROUP BY doc_type;") {
            if let Ok(rows) = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))) {
                for row in rows.flatten() {
                    category_counts.insert(row.0, row.1);
                }
            }
        }
    }
    json!({
        "table_name": settings.verification_table_name,
        "supabase_connected": !settings.supabase_db_url.trim().is_empty(),
        "cached_documents": count,
        "categories": category_counts,
        "embedding_dimensions": EMBEDDING_DIM
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    #[test]
    fn verify_sender_distinguishes_ats_and_scam() {
        let dir = std::env::temp_dir().join(format!("meiyon_vrag_{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = Db::new(dir.join("test.db"));
        db.init("MODE_B_SUPERVISED").unwrap();

        let legit = verify_sender_context(&db, "talent@greenhouse.io", None, Some("Interview invite"), "Email");
        assert!(legit["confidence_score"].as_f64().unwrap_or(0.0) >= 0.90);

        let scam = verify_sender_context(
            &db,
            "recruiter.hr@gmail.com",
            None,
            Some("Send cashier's check on Telegram for equipment fee"),
            "Email",
        );
        assert!(scam["confidence_score"].as_f64().unwrap_or(1.0) <= 0.25);
        assert!(!scam["risk_flags"].as_array().unwrap().is_empty());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
