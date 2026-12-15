//! Open Knowledge Format (OKF) Deterministic Markdown+YAML Loader, Router & Graph Traversal.

use crate::security::isolate_untrusted_content;
use crate::services::audit;
use crate::db::Db;
use chrono::Utc;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{OnceLock, RwLock};
use std::time::UNIX_EPOCH;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OkfDoc {
    pub rel_path: String,
    pub doc_type: String,
    pub title: String,
    pub description: String,
    pub resource: String,
    pub tags: Vec<String>,
    pub timestamp: String,
    pub links: Vec<String>,
    pub body: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OkfMatch {
    pub rel_path: String,
    #[serde(rename = "type")]
    pub doc_type: String,
    pub title: String,
    pub description: String,
    pub tags: Vec<String>,
    pub resource: String,
    pub links: Vec<String>,
    pub okf_score: f64,
    pub excerpt: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OkfLinkedConcept {
    pub rel_path: String,
    #[serde(rename = "type")]
    pub doc_type: String,
    pub title: String,
    pub linked_from: String,
    pub excerpt: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OkfQueryResult {
    pub route: String,
    pub total_concepts: usize,
    pub matches: Vec<OkfMatch>,
    pub linked_concepts: Vec<OkfLinkedConcept>,
}

type CacheKey = (String, Vec<(String, u128)>);
static OKF_CACHE: OnceLock<RwLock<HashMap<CacheKey, HashMap<String, OkfDoc>>>> = OnceLock::new();

fn cache_lock() -> &'static RwLock<HashMap<CacheKey, HashMap<String, OkfDoc>>> {
    OKF_CACHE.get_or_init(|| RwLock::new(HashMap::new()))
}

const STOPWORDS: &[&str] = &[
    "the", "is", "at", "which", "on", "a", "an", "and", "or", "for", "to", "of", "in",
    "by", "with", "me", "my", "how", "what", "when", "why", "do", "does", "can", "are",
    "you", "your", "tell", "about", "get", "show", "check", "rule", "rules",
];

fn tokenize(text: &str) -> Vec<String> {
    Regex::new(r"[a-z0-9%]+")
        .unwrap()
        .find_iter(&text.to_lowercase())
        .map(|m| m.as_str().to_string())
        .filter(|t| t.len() >= 2 && !STOPWORDS.contains(&t.as_str()))
        .collect()
}

fn parse_frontmatter(raw: &str) -> (HashMap<String, String>, Vec<String>, String) {
    let text = raw.trim_start_matches('\u{feff}');
    let lines: Vec<&str> = text.lines().collect();
    if lines.first().map(|s| s.trim()) != Some("---") {
        return (HashMap::new(), Vec::new(), text.to_string());
    }
    let Some(end_idx) = lines.iter().enumerate().skip(1).find(|(_, l)| l.trim() == "---").map(|(i, _)| i) else {
        return (HashMap::new(), Vec::new(), text.to_string());
    };
    let mut meta = HashMap::new();
    let mut tags = Vec::new();
    for line in &lines[1..end_idx] {
        let s = line.trim();
        if s.is_empty() || s.starts_with('#') { continue; }
        if let Some((k, v)) = s.split_once(':') {
            let key = k.trim().to_lowercase();
            let val = v.trim();
            if key == "tags" && val.starts_with('[') && val.ends_with(']') {
                tags = val[1..val.len() - 1]
                    .split(',')
                    .map(|x| x.trim().trim_matches('"').trim_matches('\'').to_lowercase())
                    .filter(|x| !x.is_empty())
                    .collect();
            } else {
                meta.insert(key, val.trim_matches('"').trim_matches('\'').to_string());
            }
        }
    }
    let body = lines[end_idx + 1..].join("\n").trim().to_string();
    (meta, tags, body)
}

fn collect_md_files(root: &Path, cur: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(cur) else { return; };
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_dir() {
            collect_md_files(root, &p, out);
        } else if p.extension().and_then(|e| e.to_str()).map(|s| s.eq_ignore_ascii_case("md")).unwrap_or(false) {
            out.push(p);
        }
    }
}

fn extract_links(body: &str, file_path: &Path, root: &Path) -> Vec<String> {
    let link_re = Regex::new(r"\[[^\]]+\]\(([^)]+)\)").unwrap();
    let Ok(root_canon) = fs::canonicalize(root) else { return Vec::new(); };
    let mut links = Vec::new();
    for c in link_re.captures_iter(body) {
        let target_raw = c[1].trim().split('#').next().unwrap_or("");
        if target_raw.is_empty()
            || target_raw.starts_with("http://")
            || target_raw.starts_with("https://")
            || !target_raw.to_lowercase().ends_with(".md")
        {
            continue;
        }
        if let Some(parent) = file_path.parent() {
            if let Ok(resolved) = fs::canonicalize(parent.join(target_raw)) {
                if let Ok(rel) = resolved.strip_prefix(&root_canon) {
                    let rel_posix = rel.to_string_lossy().replace('\\', "/");
                    if !links.contains(&rel_posix) {
                        links.push(rel_posix);
                    }
                }
            }
        }
    }
    links
}

pub fn load_okf_bundle(okf_dir: &Path) -> HashMap<String, OkfDoc> {
    if !okf_dir.exists() {
        return HashMap::new();
    }
    let mut files = Vec::new();
    collect_md_files(okf_dir, okf_dir, &mut files);
    files.sort();

    let stamp: Vec<(String, u128)> = files
        .iter()
        .filter_map(|p| {
            let rel = p.strip_prefix(okf_dir).ok()?.to_string_lossy().replace('\\', "/");
            let mtime = p.metadata().ok()?.modified().ok()?.duration_since(UNIX_EPOCH).ok()?.as_nanos();
            Some((rel, mtime))
        })
        .collect();
    let key: CacheKey = (okf_dir.to_string_lossy().to_string(), stamp);

    if let Some(cached) = cache_lock().read().ok().and_then(|m| m.get(&key).cloned()) {
        return cached;
    }

    let mut bundle = HashMap::new();
    for p in files {
        let Ok(rel_os) = p.strip_prefix(okf_dir) else { continue; };
        let rel = rel_os.to_string_lossy().replace('\\', "/");
        let Ok(raw) = fs::read_to_string(&p) else { continue; };
        let (meta, tags, body) = parse_frontmatter(&raw);
        let default_type = if p.file_name().and_then(|n| n.to_str()) == Some("index.md") {
            "index"
        } else if p.file_name().and_then(|n| n.to_str()) == Some("log.md") {
            "log"
        } else {
            "concept"
        };
        let doc_type = meta.get("type").cloned().unwrap_or_else(|| default_type.to_string());
        let title = meta
            .get("title")
            .cloned()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| p.file_stem().map(|s| s.to_string_lossy().replace('-', " ")).unwrap_or_else(|| rel.clone()));
        let links = extract_links(&body, &p, okf_dir);
        bundle.insert(
            rel.clone(),
            OkfDoc {
                rel_path: rel,
                doc_type,
                title,
                description: meta.get("description").cloned().unwrap_or_default(),
                resource: meta.get("resource").cloned().unwrap_or_default(),
                tags,
                timestamp: meta.get("timestamp").cloned().unwrap_or_default(),
                links,
                body,
            },
        );
    }

    if let Ok(mut guard) = cache_lock().write() {
        if guard.len() >= 8 { guard.clear(); }
        guard.insert(key, bundle.clone());
    }
    bundle
}

pub fn classify_knowledge_route(query: &str) -> &'static str {
    let low = query.trim().to_lowercase();
    if low.is_empty() { return "HYBRID_OKF_RAG"; }
    let okf_sig = [
        "policy", "formula", "minimum attendance", "75%", "hitl", "runbook", "invariant",
        "degree", "college name", "mbccet", "graduation", "architecture", "roster",
        "how many agents", "okf", "canonical", "allowlist", "ats domain", "scam rule",
    ];
    let rag_sig = [
        "inbox", "unread", "gmail", "latest email", "recent email", "who emailed",
        "linkedin message", "invitation", "reminder", "task", "due", "job",
        "recruiter sent", "this email", "@", "today's", "yesterday",
    ];
    let has_okf = okf_sig.iter().any(|k| low.contains(k));
    let has_rag = rag_sig.iter().any(|k| low.contains(k));
    if has_okf && !has_rag { "OKF_PRIMARY" } else if has_rag && !has_okf { "RAG_PRIMARY" } else { "HYBRID_OKF_RAG" }
}

pub fn query_okf_bundle(okf_dir: &Path, query: &str, top_k: usize, include_linked: bool, min_score: f64) -> OkfQueryResult {
    let bundle = load_okf_bundle(okf_dir);
    let clean_q = query.trim();
    let route = classify_knowledge_route(clean_q).to_string();
    let total_concepts = bundle.len();
    if bundle.is_empty() || clean_q.is_empty() {
        return OkfQueryResult { route, total_concepts, matches: Vec::new(), linked_concepts: Vec::new() };
    }
    let q_terms = tokenize(clean_q);
    let q_low = clean_q.to_lowercase();
    let mut scored = Vec::new();

    for doc in bundle.values() {
        let mut weighted = 0.0_f64;
        let mut max_p = 0.0_f64;
        let d_low = doc.doc_type.to_lowercase();
        let penalty = if (d_low == "index" || d_low == "log") && !q_low.contains(&d_low) { 0.35 } else { 1.0 };
        let t_low = doc.title.to_lowercase();
        let desc_low = doc.description.to_lowercase();
        let b_low = doc.body.to_lowercase();
        let rel_low = doc.rel_path.to_lowercase();

        for term in &q_terms {
            let tw = 1.0 + 0.08 * (term.len().min(10) as f64);
            max_p += tw * 3.0;
            let mut pts: f64 = 0.0;
            if doc.tags.iter().any(|t| t == term) || rel_low.contains(term) { pts += 3.0; }
            if t_low.contains(term) { pts += 2.6; }
            if desc_low.contains(term) { pts += 1.6; }
            if b_low.contains(term) { pts += 1.0; }
            weighted += tw * pts.min(3.0);
        }
        let sc = if max_p > 0.0 {
            (((weighted / max_p) * penalty * 1.45).min(1.0) * 10_000.0).round() / 10_000.0
        } else {
            0.0
        };
        if sc >= min_score {
            scored.push(OkfMatch {
                rel_path: doc.rel_path.clone(),
                doc_type: doc.doc_type.clone(),
                title: doc.title.clone(),
                description: doc.description.clone(),
                tags: doc.tags.clone(),
                resource: doc.resource.clone(),
                links: doc.links.clone(),
                okf_score: sc,
                excerpt: doc.body.chars().take(500).collect(),
            });
        }
    }
    scored.sort_by(|a, b| b.okf_score.total_cmp(&a.okf_score));
    scored.truncate(top_k.max(1));

    let mut linked_concepts = Vec::new();
    if include_linked && !scored.is_empty() {
        let mut seen: HashSet<String> = scored.iter().map(|m| m.rel_path.clone()).collect();
        for m in scored.iter().take(2) {
            for link_rel in &m.links {
                if !seen.insert(link_rel.clone()) { continue; }
                if let Some(target) = bundle.get(link_rel) {
                    if matches!(target.doc_type.to_lowercase().as_str(), "index" | "log") { continue; }
                    linked_concepts.push(OkfLinkedConcept {
                        rel_path: target.rel_path.clone(),
                        doc_type: target.doc_type.clone(),
                        title: target.title.clone(),
                        linked_from: m.rel_path.clone(),
                        excerpt: target.body.chars().take(260).collect(),
                    });
                    if linked_concepts.len() >= 3 { break; }
                }
            }
        }
    }

    OkfQueryResult { route, total_concepts, matches: scored, linked_concepts }
}

pub fn promote_concept_to_okf(
    db: Option<&Db>,
    okf_dir: &Path,
    title: &str,
    content: &str,
    concept_type: &str,
    tags: &[String],
) -> Result<serde_json::Value, String> {
    let iso_t = isolate_untrusted_content(title.trim());
    let iso_b = isolate_untrusted_content(content.trim());
    if iso_t.flagged || iso_b.flagged {
        return Err("Blocked potentially unsafe OKF content (prompt injection detected).".into());
    }
    let safe_title = iso_t.safe_text.replace(['\r', '\n'], " ").trim().to_string();
    let safe_body = iso_b.safe_text.trim().to_string();
    if safe_title.is_empty() || safe_body.is_empty() {
        return Err("Both non-empty title and content are required.".into());
    }

    let learned_dir = okf_dir.join("learned");
    fs::create_dir_all(&learned_dir).map_err(|e| e.to_string())?;
    let slug_raw: String = safe_title.to_lowercase().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
    let slug = slug_raw.trim_matches('-').chars().take(48).collect::<String>();
    let slug = if slug.is_empty() { "concept".to_string() } else { slug };
    let file_path = learned_dir.join(format!("{}.md", slug));
    let now_iso = Utc::now().to_rfc3339();
    let clean_type = concept_type.to_lowercase().chars().filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-').collect::<String>();
    let clean_type = if clean_type.is_empty() { "rule".to_string() } else { clean_type };

    let mut clean_tags: Vec<String> = tags.iter().map(|t| t.to_lowercase()).collect();
    clean_tags.extend([clean_type.clone(), "okf".to_string(), "learned".to_string()]);
    clean_tags.sort();
    clean_tags.dedup();

    let md = format!(
        "---\ntype: {}\ntitle: {}\ndescription: Curated OKF {} promoted for Meiyon agents.\ntags: [{}]\ntimestamp: {}\n---\n\n# {}\n\n{}\n\nRelated: [index](../index.md)\n",
        clean_type, safe_title, clean_type, clean_tags.join(", "), now_iso, safe_title, safe_body
    );
    fs::write(&file_path, md).map_err(|e| e.to_string())?;
    let rel = format!("learned/{}.md", slug);

    let index_path = okf_dir.join("index.md");
    let entry_line = format!("- [{}](./{}) — Promoted OKF `{}`", safe_title, rel, clean_type);
    if index_path.exists() {
        let cur = fs::read_to_string(&index_path).unwrap_or_default();
        if !cur.contains(&rel) {
            let _ = fs::write(&index_path, format!("{}\n{}\n", cur.trim_end(), entry_line));
        }
    } else {
        let _ = fs::write(&index_path, format!("---\ntype: index\ntitle: Meiyon OKF Master Knowledge Index\ntimestamp: {}\n---\n\n{}\n", now_iso, entry_line));
    }

    let log_path = okf_dir.join("log.md");
    let log_line = format!("- `{}`: Promoted OKF `{}` -> `{}` ({})", &now_iso[..10], clean_type, rel, safe_title);
    if log_path.exists() {
        let cur = fs::read_to_string(&log_path).unwrap_or_default();
        let _ = fs::write(&log_path, format!("{}\n{}\n", cur.trim_end(), log_line));
    } else {
        let _ = fs::write(&log_path, format!("---\ntype: log\ntitle: Meiyon OKF Curation Log\ntimestamp: {}\n---\n\n{}\n", now_iso, log_line));
    }

    if let Ok(mut guard) = cache_lock().write() {
        guard.clear();
    }
    if let Some(d) = db {
        let _ = audit::log_audit(d, "OKF_CONCEPT_PROMOTED", &rel, Some(&json!({"title": safe_title, "type": clean_type})), "SUCCESS", "ASSISTED");
    }
    Ok(json!({"status": "PROMOTED", "rel_path": rel, "title": safe_title, "type": clean_type, "tags": clean_tags}))
}

pub fn get_okf_summary(okf_dir: &Path) -> serde_json::Value {
    let bundle = load_okf_bundle(okf_dir);
    let edges: usize = bundle.values().map(|d| d.links.len()).sum();
    let concepts: Vec<_> = bundle
        .values()
        .map(|d| json!({"rel_path": d.rel_path, "type": d.doc_type, "title": d.title, "tags": d.tags, "links": d.links}))
        .collect();
    json!({"status": "ONLINE", "total_concepts": concepts.len(), "graph_edges": edges, "concepts": concepts})
}
