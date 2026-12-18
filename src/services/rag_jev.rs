//! Hybrid OKF + RAG + JEV (Open Knowledge Format + Retrieval-Augmented Generation + Joint Evidence Verification).

use crate::config::AppSettings;
use crate::db::Db;
use crate::services::{audit, communication, learning, okf, search, verification_rag};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::path::Path;

const EMBED_DIM: usize = 128;
const STOPWORDS: &[&str] = &[
    "the", "is", "at", "which", "on", "a", "an", "and", "or", "for", "to", "of", "in", "by",
    "with", "me", "my", "i", "you", "your", "it", "this", "that", "from", "are", "was", "be",
    "have", "has", "do", "does", "can", "please", "check", "show", "get", "tell", "about",
];

#[derive(Debug, Clone, Serialize, Deserialize)]
struct RagDoc {
    source_type: String,
    id: String,
    title: String,
    snippet: String,
    full_text: String,
    metadata: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RagCitation {
    pub source_type: String,
    pub id: String,
    pub title: String,
    pub snippet: String,
    pub metadata: Value,
    pub vector_sim: f64,
    pub lexical_overlap: f64,
    pub rrf_score: f64,
}

fn fnv1a(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

fn tokenize_terms(text: &str) -> Vec<String> {
    let stop: HashSet<&str> = STOPWORDS.iter().copied().collect();
    text.to_lowercase()
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|t| t.len() >= 2 && !stop.contains(*t))
        .map(|s| s.to_string())
        .collect()
}

fn embed_128(text: &str) -> Vec<f64> {
    let mut vec = vec![0.0_f64; EMBED_DIM];
    for tok in text.to_lowercase().split(|c: char| !c.is_ascii_alphanumeric()).filter(|s| !s.is_empty()) {
        let h = fnv1a(tok.as_bytes());
        vec[(h as usize) % EMBED_DIM] += if ((h >> 8) & 1) == 0 { 2.0 } else { -2.0 };
        let b = tok.as_bytes();
        if b.len() >= 3 {
            for w in b.windows(3) {
                let th = fnv1a(w);
                vec[(th as usize) % EMBED_DIM] += if ((th >> 8) & 1) == 0 { 1.0 } else { -1.0 };
            }
        }
    }
    let norm = vec.iter().map(|v| v * v).sum::<f64>().sqrt();
    if norm > 0.0 {
        for v in &mut vec {
            *v /= norm;
        }
    }
    vec
}

fn cosine(a: &[f64], b: &[f64]) -> f64 {
    a.iter().zip(b.iter()).map(|(x, y)| x * y).sum()
}

fn lexical_overlap_score(query_terms: &[String], doc_text: &str) -> f64 {
    if query_terms.is_empty() {
        return 0.0;
    }
    let doc_low = doc_text.to_lowercase();
    let doc_terms: HashSet<String> = tokenize_terms(doc_text).into_iter().collect();
    let mut matched_w = 0.0;
    let mut total_w = 0.0;
    for q in query_terms {
        let w = 1.0 + 0.1 * (q.len().min(10) as f64);
        total_w += w;
        if doc_terms.contains(q) || doc_low.contains(q.as_str()) {
            matched_w += w;
        }
    }
    if total_w > 0.0 {
        ((matched_w / total_w) * 10000.0).round() / 10000.0
    } else {
        0.0
    }
}

fn collect_rag_corpus(db: &Db, limit_per_source: usize) -> Vec<RagDoc> {
    let mut docs = Vec::new();
    for em in communication::list_email_messages(db, limit_per_source, "") {
        let body_clip: String = em.body.chars().take(800).collect();
        let snippet: String = em.body.chars().take(280).collect::<String>().replace('\n', " ");
        docs.push(RagDoc {
            source_type: "email".into(),
            id: em.id,
            title: format!("{} (from {})", em.subject, em.sender),
            snippet: snippet.trim().to_string(),
            full_text: format!(
                "Email from {} | Subject: {} | Intent: {} | Risk: {}\n{}",
                em.sender, em.subject, em.detected_intent, em.phishing_risk, body_clip
            ),
            metadata: json!({
                "sender": em.sender,
                "received_at": em.received_at,
                "phishing_risk": em.phishing_risk,
                "phishing_flags": em.phishing_flags,
                "external_id": em.external_id,
            }),
        });
    }

    if let Ok(conn) = db.open() {
        if let Ok(mut stmt) = conn.prepare(
            "SELECT id, interaction_type, COALESCE(sender_name,''), COALESCE(sender_title,''), COALESCE(company,''), content, COALESCE(profile_url,'')
             FROM linkedin_interactions ORDER BY created_at DESC LIMIT ?1;",
        ) {
            if let Ok(rows) = stmt.query_map(params_i64(limit_per_source), |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, String>(5)?,
                    r.get::<_, String>(6)?,
                ))
            }) {
                for (id, itype, sname, stitle, comp, content, purl) in rows.flatten() {
                    let full = format!("LinkedIn {} from {} ({} @ {}): {}", itype, sname, stitle, comp, content);
                    docs.push(RagDoc {
                        source_type: "linkedin".into(),
                        id,
                        title: format!("LinkedIn {}: {}", itype, sname),
                        snippet: content.chars().take(260).collect(),
                        full_text: full,
                        metadata: json!({"company": comp, "profile_url": purl}),
                    });
                }
            }
        }

        if let Ok(mut stmt) = conn.prepare(
            "SELECT id, title, COALESCE(description,''), priority, status, COALESCE(due_date,'unset')
             FROM tasks WHERE status != 'COMPLETED' ORDER BY created_at DESC LIMIT ?1;",
        ) {
            if let Ok(rows) = stmt.query_map(params_i64(limit_per_source), |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, String>(5)?,
                ))
            }) {
                for (id, title, desc, prio, st, due) in rows.flatten() {
                    let text = format!("Task [{} | {}]: {} — {} (Due: {})", prio, st, title, desc, due);
                    docs.push(RagDoc {
                        source_type: "task".into(),
                        id,
                        title: format!("Task: {}", title),
                        snippet: text.chars().take(240).collect(),
                        full_text: text,
                        metadata: json!({"priority": prio, "status": st}),
                    });
                }
            }
        }

        if let Ok(mut stmt) = conn.prepare(
            "SELECT id, COALESCE(delivery_message, 'Reminder'), remind_at, status FROM reminders ORDER BY remind_at DESC LIMIT ?1;",
        ) {
            if let Ok(rows) = stmt.query_map(params_i64(limit_per_source), |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                ))
            }) {
                for (id, msg, at, st) in rows.flatten() {
                    let text = format!("Reminder [{}]: {} at {}", st, msg, at);
                    docs.push(RagDoc {
                        source_type: "reminder".into(),
                        id,
                        title: format!("Reminder: {}", msg),
                        snippet: text.chars().take(240).collect(),
                        full_text: text,
                        metadata: json!({"remind_at": at, "status": st}),
                    });
                }
            }
        }

        if let Ok(mut stmt) = conn.prepare(
            "SELECT id, title, company, source_url, verification_status, COALESCE(verification_report, '') FROM job_listings ORDER BY created_at DESC LIMIT ?1;",
        ) {
            if let Ok(rows) = stmt.query_map(params_i64(limit_per_source), |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, String>(5)?,
                ))
            }) {
                for (id, title, comp, url, vst, ff) in rows.flatten() {
                    let text = format!("Job: {} at {} | Status: {} | URL: {} | Flags: {}", title, comp, vst, url, ff);
                    docs.push(RagDoc {
                        source_type: "job".into(),
                        id,
                        title: format!("{} @ {}", title, comp),
                        snippet: text.chars().take(260).collect(),
                        full_text: text,
                        metadata: json!({"company": comp, "verification_status": vst}),
                    });
                }
            }
        }
    }

    for mem in learning::get_clean_active_memories(db, limit_per_source) {
        let text = format!("Remembered [{}] ({}): {}", mem.category, mem.key, mem.content);
        docs.push(RagDoc {
            source_type: "memory".into(),
            id: mem.id,
            title: format!("Memory: {}", mem.key),
            snippet: mem.content.chars().take(240).collect(),
            full_text: text,
            metadata: json!({"category": mem.category, "confidence": mem.confidence_score}),
        });
    }

    docs
}

fn params_i64(v: usize) -> [i64; 1] {
    [v as i64]
}

pub fn retrieve_rag_context(
    db: &Db,
    query: &str,
    top_k: usize,
    source_filter: Option<&[String]>,
    min_score: f64,
) -> Vec<RagCitation> {
    let clean_q = query.trim();
    if clean_q.is_empty() {
        return Vec::new();
    }

    let mut corpus = collect_rag_corpus(db, 12);
    let allowed: Option<HashSet<String>> = source_filter.map(|sf| sf.iter().map(|s| s.to_lowercase()).collect());
    if let Some(ref set) = allowed {
        corpus.retain(|d| set.contains(&d.source_type.to_lowercase()));
    }

    if allowed.as_ref().map(|s| s.contains("verification_rag")).unwrap_or(true) {
        for vr in verification_rag::query_verification_index(db, clean_q, None, 4, 0.20) {
            corpus.push(RagDoc {
                source_type: "verification_rag".into(),
                id: vr.node_id,
                title: format!(
                    "Verification RAG [{}]",
                    vr.metadata.get("category").and_then(|v| v.as_str()).unwrap_or("ALLOWLIST")
                ),
                snippet: vr.text.chars().take(250).collect(),
                full_text: vr.text,
                metadata: vr.metadata,
            });
        }
    }

    if corpus.is_empty() {
        return Vec::new();
    }

    let q_vec = embed_128(clean_q);
    let q_terms = tokenize_terms(clean_q);

    struct ScoredRow {
        doc: RagDoc,
        vec_sim: f64,
        lex_sim: f64,
    }
    let mut scored: Vec<ScoredRow> = corpus
        .into_iter()
        .map(|doc| {
            let v = cosine(&q_vec, &embed_128(&doc.full_text)).max(0.0);
            let l = lexical_overlap_score(&q_terms, &doc.full_text);
            ScoredRow {
                doc,
                vec_sim: (v * 10000.0).round() / 10000.0,
                lex_sim: l,
            }
        })
        .collect();

    let mut by_vec: Vec<usize> = (0..scored.len()).collect();
    by_vec.sort_by(|&a, &b| scored[b].vec_sim.partial_cmp(&scored[a].vec_sim).unwrap_or(std::cmp::Ordering::Equal));
    let mut by_lex: Vec<usize> = (0..scored.len()).collect();
    by_lex.sort_by(|&a, &b| scored[b].lex_sim.partial_cmp(&scored[a].lex_sim).unwrap_or(std::cmp::Ordering::Equal));

    let mut vec_rank = vec![0usize; scored.len()];
    let mut lex_rank = vec![0usize; scored.len()];
    for (r, &idx) in by_vec.iter().enumerate() {
        vec_rank[idx] = r + 1;
    }
    for (r, &idx) in by_lex.iter().enumerate() {
        lex_rank[idx] = r + 1;
    }

    let max_rrf = 2.0 / 61.0;
    let mut results = Vec::new();
    for (i, item) in scored.drain(..).enumerate() {
        let direct = 0.55 * item.lex_sim + 0.45 * item.vec_sim;
        if direct < min_score {
            continue;
        }
        let rrf_raw = (1.0 / (60.0 + vec_rank[i] as f64)) + (1.0 / (60.0 + lex_rank[i] as f64));
        let rrf_score = (((rrf_raw / max_rrf) * 0.65 + direct * 0.35).min(1.0) * 10000.0).round() / 10000.0;
        results.push(RagCitation {
            source_type: item.doc.source_type,
            id: item.doc.id,
            title: item.doc.title,
            snippet: item.doc.snippet,
            metadata: item.doc.metadata,
            vector_sim: item.vec_sim,
            lexical_overlap: item.lex_sim,
            rrf_score,
        });
    }

    results.sort_by(|a, b| b.rrf_score.partial_cmp(&a.rrf_score).unwrap_or(std::cmp::Ordering::Equal));
    results.truncate(top_k);
    results
}

fn extract_email_or_domain(text: &str) -> (String, String) {
    let email_re = Regex::new(r"[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}").unwrap();
    if let Some(m) = email_re.find(text) {
        let em = m.as_str().to_lowercase();
        let dom = em.split('@').nth(1).unwrap_or("").to_string();
        return (em, dom);
    }
    let url_re = Regex::new(r"https?://([A-Za-z0-9.-]+\.[A-Za-z]{2,})").unwrap();
    if let Some(cap) = url_re.captures(text) {
        if let Some(m) = cap.get(1) {
            return (String::new(), m.as_str().to_lowercase().trim_start_matches("www.").to_string());
        }
    }
    (String::new(), String::new())
}

pub fn retrieve_okf_and_rag(
    db: &Db,
    okf_dir: &Path,
    query: &str,
    top_k: usize,
    skip_rag_on_strong_okf: bool,
) -> Value {
    let clean_q = query.trim();
    let okf_res = okf::query_okf_bundle(okf_dir, clean_q, top_k.clamp(1, 3), true, 0.15);
    let top_okf_score = okf_res.matches.first().map(|m| m.okf_score).unwrap_or(0.0);

    let rag_hits = if skip_rag_on_strong_okf && okf_res.route == "OKF_PRIMARY" && top_okf_score >= 0.35 {
        Vec::new()
    } else {
        retrieve_rag_context(db, clean_q, top_k, None, 0.05)
    };

    json!({
        "knowledge_route": okf_res.route,
        "okf_matches": okf_res.matches,
        "okf_linked_concepts": okf_res.linked_concepts,
        "rag_citations": rag_hits,
    })
}

pub async fn joint_evidence_verify(
    db: &Db,
    settings: &AppSettings,
    query: &str,
    sender_email: Option<&str>,
    domain: Option<&str>,
    message_text: Option<&str>,
    verify_external: bool,
    top_k: usize,
) -> Value {
    let clean_q = query.trim();
    let routed = retrieve_okf_and_rag(db, &settings.knowledge_dir, clean_q, top_k, false);
    let okf_matches = routed.get("okf_matches").and_then(|v| v.as_array()).cloned().unwrap_or_default();
    let okf_linked = routed.get("okf_linked_concepts").and_then(|v| v.as_array()).cloned().unwrap_or_default();
    let citations = routed.get("rag_citations").and_then(|v| v.as_array()).cloned().unwrap_or_default();
    let route = routed.get("knowledge_route").and_then(|v| v.as_str()).unwrap_or("HYBRID_OKF_RAG").to_string();

    let (inf_email, inf_domain) = extract_email_or_domain(&format!("{} {}", clean_q, message_text.unwrap_or("")));
    let target_email = sender_email.unwrap_or(&inf_email).trim().to_string();
    let target_domain = domain.unwrap_or(&inf_domain).trim().to_string();

    let okf_grounding = okf_matches
        .iter()
        .filter_map(|m| m.get("okf_score").and_then(|v| v.as_f64()))
        .fold(0.0_f64, f64::max);
    let live_rag_grounding = citations
        .iter()
        .filter_map(|c| c.get("rrf_score").and_then(|v| v.as_f64()))
        .fold(0.0_f64, f64::max);
    let rag_grounding = live_rag_grounding.max((okf_grounding * 0.92 * 10000.0).round() / 10000.0);

    let mut risk_flags: Vec<String> = Vec::new();
    let mut trust_signals: Vec<String> = Vec::new();
    let mut sec_score = 0.65_f64;

    let raw_to_scan = message_text.unwrap_or(clean_q).trim();
    if !raw_to_scan.is_empty() {
        let (_, inj_flags) = communication::sanitize_untrusted_content(raw_to_scan);
        if !inj_flags.is_empty() {
            risk_flags.extend(inj_flags);
            sec_score = sec_score.min(0.15);
        }
    }

    if !target_email.is_empty() || !target_domain.is_empty() || message_text.is_some() {
        let s_em = if !target_email.is_empty() {
            target_email.clone()
        } else {
            format!("unknown@{}", if target_domain.is_empty() { "unknown" } else { &target_domain })
        };
        let v_res = verification_rag::verify_sender_context(
            db,
            &s_em,
            if target_domain.is_empty() { None } else { Some(&target_domain) },
            Some(raw_to_scan),
            "Email",
        );
        if let Some(arr) = v_res.get("domain_trust_signals").and_then(|v| v.as_array()) {
            trust_signals.extend(arr.iter().filter_map(|x| x.as_str().map(str::to_string)));
        }
        if let Some(arr) = v_res.get("risk_flags").and_then(|v| v.as_array()) {
            risk_flags.extend(arr.iter().filter_map(|x| x.as_str().map(str::to_string)));
        }
        let v_conf = v_res.get("confidence_score").and_then(|v| v.as_f64()).unwrap_or(0.5);
        if v_res.get("risk_flags").and_then(|v| v.as_array()).map(|a| !a.is_empty()).unwrap_or(false) {
            sec_score = sec_score.min(v_conf);
        } else if v_res.get("matched_entities").and_then(|v| v.as_array()).map(|a| !a.is_empty()).unwrap_or(false) {
            sec_score = sec_score.max(v_conf);
        }
    }

    for hit in &citations {
        if hit.get("source_type").and_then(|v| v.as_str()) == Some("email") {
            let em_risk = hit.pointer("/metadata/phishing_risk").and_then(|v| v.as_str()).unwrap_or("LOW");
            if matches!(em_risk, "HIGH" | "MEDIUM") {
                risk_flags.push(format!(
                    "Retrieved email flagged {}: {}",
                    em_risk,
                    hit.get("title").and_then(|v| v.as_str()).unwrap_or("Email")
                ));
                sec_score = sec_score.min(if em_risk == "HIGH" { 0.25 } else { 0.45 });
            }
        }
    }

    let mut ext_report: Option<Value> = None;
    let mut ext_score = 0.5_f64;
    if verify_external && (!target_domain.is_empty() || !clean_q.is_empty()) {
        let lookup = if !target_email.is_empty() {
            Some(target_email.as_str())
        } else if !target_domain.is_empty() {
            Some(target_domain.as_str())
        } else {
            None
        };
        let rep = search::verify_company_details(settings, &clean_q.chars().take(80).collect::<String>(), lookup).await;
        let verdict_ext = rep.get("verdict").and_then(|v| v.as_str()).unwrap_or("");
        if matches!(verdict_ext, "VERIFIED" | "LIKELY_LEGIT") {
            ext_score = 0.90;
            trust_signals.push(format!("Live Google/DNS verification verdict: {}", verdict_ext));
        } else if matches!(verdict_ext, "SUSPICIOUS" | "HIGH_RISK_SCAM") {
            ext_score = 0.15;
            risk_flags.push(format!("Live company verification flagged: {}", verdict_ext));
        }
        ext_report = Some(rep);
    }

    let mut jev_score = if ext_report.is_some() {
        0.40 * rag_grounding + 0.35 * sec_score + 0.25 * ext_score
    } else {
        0.55 * rag_grounding + 0.45 * sec_score
    };
    jev_score = (jev_score * 10000.0).round() / 10000.0;

    let mut seen_r = HashSet::new();
    risk_flags.retain(|x| seen_r.insert(x.clone()));
    let mut seen_t = HashSet::new();
    trust_signals.retain(|x| seen_t.insert(x.clone()));

    let jev_verdict = if !risk_flags.is_empty() && sec_score <= 0.30 {
        jev_score = jev_score.min(0.30);
        "SUSPICIOUS_OR_RISK"
    } else if jev_score >= 0.72 && (!citations.is_empty() || !okf_matches.is_empty() || !trust_signals.is_empty()) {
        "VERIFIED"
    } else if jev_score >= 0.45 && (!citations.is_empty() || !okf_matches.is_empty()) {
        "GROUNDED_HIGH"
    } else if !citations.is_empty() || !okf_matches.is_empty() || !trust_signals.is_empty() {
        "CAUTIOUS_UNVERIFIED"
    } else {
        "NO_EVIDENCE"
    };

    let _ = audit::log_audit(
        db,
        "RAG_JEV_EVALUATION",
        "rag_jev",
        Some(&json!({
            "verdict": jev_verdict,
            "jev_score": jev_score,
            "route": route,
            "okf_hits": okf_matches.len(),
            "hits": citations.len(),
            "flags": risk_flags.len(),
        })),
        "SUCCESS",
        &settings.autonomy_mode,
    );

    json!({
        "query": clean_q,
        "knowledge_route": route,
        "jev_verdict": jev_verdict,
        "jev_score": jev_score,
        "okf_grounding_score": okf_grounding,
        "rag_grounding_score": rag_grounding,
        "security_trust_score": (sec_score * 10000.0).round() / 10000.0,
        "okf_matches": okf_matches,
        "okf_linked_concepts": okf_linked,
        "citations": citations,
        "trust_signals": trust_signals,
        "risk_flags": risk_flags,
        "external_verification": ext_report,
    })
}

pub async fn evaluate_email_with_jev(
    db: &Db,
    settings: &AppSettings,
    sender: &str,
    subject: &str,
    body: &str,
) -> Value {
    let snippet: String = body.chars().take(600).collect();
    joint_evidence_verify(
        db,
        settings,
        &format!("{} {}", sender, subject),
        Some(sender),
        None,
        Some(&format!("{}\n{}", subject, snippet)),
        false,
        3,
    )
    .await
}

pub async fn format_rag_jev_context(
    db: &Db,
    settings: &AppSettings,
    query: &str,
    max_docs: usize,
) -> String {
    let fast = retrieve_okf_and_rag(db, &settings.knowledge_dir, query, max_docs, true);
    let route = fast.get("knowledge_route").and_then(|v| v.as_str()).unwrap_or("");
    let okf_m = fast.get("okf_matches").and_then(|v| v.as_array()).cloned().unwrap_or_default();
    let rag_c = fast.get("rag_citations").and_then(|v| v.as_array()).cloned().unwrap_or_default();
    if route == "OKF_PRIMARY" && !okf_m.is_empty() && rag_c.is_empty() {
        let mut lines = vec!["=== CANONICAL OKF KNOWLEDGE (route=OKF_PRIMARY) ===".to_string()];
        for (idx, m) in okf_m.iter().take(3).enumerate() {
            lines.push(format!(
                "{}. [OKF/{} | score={}] {} ({}): {}",
                idx + 1,
                m.get("doc_type").and_then(|v| v.as_str()).unwrap_or("DOC").to_uppercase(),
                m.get("okf_score").and_then(|v| v.as_f64()).unwrap_or(0.0),
                m.get("title").and_then(|v| v.as_str()).unwrap_or(""),
                m.get("rel_path").and_then(|v| v.as_str()).unwrap_or(""),
                m.get("excerpt").and_then(|v| v.as_str()).unwrap_or("").chars().take(200).collect::<String>()
            ));
        }
        return lines.join("\n");
    }

    let res = joint_evidence_verify(db, settings, query, None, None, None, false, max_docs).await;
    let okf_hits = res.get("okf_matches").and_then(|v| v.as_array()).cloned().unwrap_or_default();
    let citations = res.get("citations").and_then(|v| v.as_array()).cloned().unwrap_or_default();
    let risk_flags = res.get("risk_flags").and_then(|v| v.as_array()).cloned().unwrap_or_default();
    if okf_hits.is_empty() && citations.is_empty() && risk_flags.is_empty() {
        return String::new();
    }

    let mut lines = Vec::new();
    if !okf_hits.is_empty() {
        lines.push(format!(
            "=== OKF CANONICAL KNOWLEDGE (route={}) ===",
            res.get("knowledge_route").and_then(|v| v.as_str()).unwrap_or("HYBRID_OKF_RAG")
        ));
        for (idx, m) in okf_hits.iter().take(2).enumerate() {
            lines.push(format!(
                "{}. [OKF/{} | score={}] {}: {}",
                idx + 1,
                m.get("doc_type").and_then(|v| v.as_str()).unwrap_or("DOC").to_uppercase(),
                m.get("okf_score").and_then(|v| v.as_f64()).unwrap_or(0.0),
                m.get("title").and_then(|v| v.as_str()).unwrap_or(""),
                m.get("excerpt").and_then(|v| v.as_str()).unwrap_or("").chars().take(160).collect::<String>()
            ));
        }
    }
    if !citations.is_empty() || !risk_flags.is_empty() {
        lines.push(format!(
            "=== HYBRID RAG + JEV EVIDENCE (verdict={}, score={}) ===",
            res.get("jev_verdict").and_then(|v| v.as_str()).unwrap_or("NO_EVIDENCE"),
            res.get("jev_score").and_then(|v| v.as_f64()).unwrap_or(0.0)
        ));
        for (idx, c) in citations.iter().take(max_docs).enumerate() {
            lines.push(format!(
                "{}. [{} | rrf={}] {}: {}",
                idx + 1,
                c.get("source_type").and_then(|v| v.as_str()).unwrap_or("DOC").to_uppercase(),
                c.get("rrf_score").and_then(|v| v.as_f64()).unwrap_or(0.0),
                c.get("title").and_then(|v| v.as_str()).unwrap_or(""),
                c.get("snippet").and_then(|v| v.as_str()).unwrap_or("").chars().take(180).collect::<String>()
            ));
        }
        if !risk_flags.is_empty() {
            let joined: Vec<&str> = risk_flags.iter().filter_map(|v| v.as_str()).take(3).collect();
            lines.push(format!("JEV Risk Alerts: {}", joined.join("; ")));
        }
    }
    lines.join("\n")
}
