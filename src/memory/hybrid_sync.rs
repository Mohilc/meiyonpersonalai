//! Hybrid 3-Tier Memory Synchronization Engine:
//! 1. Hot Tier: Local SQLite WAL (`core_memories`, `episodic_memories`, `session_summaries`) — <1ms reads/writes.
//! 2. Cloud Persistence Tier: AES-256-GCM encrypted JSON snapshot in Supabase Storage (`memory/hybrid_memory.enc`)
//!    so Render/Docker restarts NEVER wipe memories — safe even if the storage bucket is public.
//! 3. Google Drive Hybrid Knowledge Tier: Reads `GOOGLE_DRIVE_FOLDER_ID` via OAuth v3 when available,
//!    falling back to read-only public `embeddedfolderview` parsing for `.txt`/`.md`/`.json` docs
//!    (hardcoded `drive.google.com` host, 256 KB cap, sanitized before indexing into `verification_vectors`).

use crate::config::AppSettings;
use crate::db::Db;
use crate::memory::store::{
    ConversationRecord, CoreMemory, EpisodicMemory, MemoryRelation, MemoryStore, SessionSummary,
    SessionTurn, SyncTombstone, TaskStateRecord,
};
use crate::security::{decrypt_secret, encrypt_secret, isolate_untrusted_content};
use crate::services::{supabase, verification_rag};
use chrono::Utc;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{OnceLock, RwLock};
use std::time::Duration;

const HYBRID_REMOTE_PATH: &str = "memory/hybrid_memory.enc";
const PUSH_DEBOUNCE_MS: i64 = 30_000;
const MAX_DRIVE_DOC_BYTES: usize = 262_144;

static LAST_PUSH_MS: AtomicI64 = AtomicI64::new(0);
static TRAILING_PUSH_SCHEDULED: AtomicBool = AtomicBool::new(false);
static REMOTE_HYDRATE_OK: AtomicBool = AtomicBool::new(false);
static HYBRID_STATE: OnceLock<RwLock<HybridRuntimeStatus>> = OnceLock::new();

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct HybridRuntimeStatus {
    pub readiness: String,
    pub last_hydrate_at: Option<String>,
    pub last_push_at: Option<String>,
    pub last_drive_sync_at: Option<String>,
    pub last_drive_mode: Option<String>,
    pub last_drive_docs: usize,
    pub last_error: Option<String>,
}

fn status_lock() -> &'static RwLock<HybridRuntimeStatus> {
    HYBRID_STATE.get_or_init(|| RwLock::new(HybridRuntimeStatus::default()))
}

fn drive_http_client() -> &'static reqwest::Client {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .pool_max_idle_per_host(8)
            .pool_idle_timeout(Duration::from_secs(90))
            .tcp_keepalive(Duration::from_secs(30))
            .tcp_nodelay(true)
            .connect_timeout(Duration::from_secs(8))
            .timeout(Duration::from_secs(12))
            .build()
            .unwrap_or_default()
    })
}

fn safe_folder_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[A-Za-z0-9_\-]{6,128}$").unwrap())
}

fn entry_pair_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r#"id="entry-([A-Za-z0-9_\-]{10,80})".{0,1200}?class="flip-entry-title">([^<]{1,180})</div>"#).unwrap()
    })
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemorySnapshot {
    pub version: u32,
    pub exported_at: String,
    pub core_memories: Vec<CoreMemory>,
    pub episodic_memories: Vec<EpisodicMemory>,
    #[serde(default)]
    pub memory_relations: Vec<MemoryRelation>,
    pub session_summaries: Vec<SessionSummary>,
    #[serde(default)]
    pub conversations: Vec<ConversationRecord>,
    #[serde(default)]
    pub session_turns: Vec<SessionTurn>,
    #[serde(default)]
    pub telegram_state: HashMap<String, String>,
    #[serde(default)]
    pub tombstones: Vec<SyncTombstone>,
    #[serde(default)]
    pub task_states: Vec<TaskStateRecord>,
}

impl MemorySnapshot {
    pub fn is_effectively_empty(&self) -> bool {
        self.core_memories.is_empty()
            && self.episodic_memories.is_empty()
            && self.conversations.is_empty()
            && self.session_turns.is_empty()
            && self.session_summaries.is_empty()
            && self.tombstones.is_empty()
    }
}

pub fn get_readiness_state() -> String {
    status_lock()
        .read()
        .map(|s| if s.readiness.is_empty() { "ready".into() } else { s.readiness.clone() })
        .unwrap_or_else(|_| "unknown".into())
}

/// Parses `(file_id, file_name)` entries from Google Drive's `embeddedfolderview` HTML.
pub fn parse_public_drive_entries(html: &str) -> Vec<(String, String)> {
    let flat = html.replace(['\r', '\n'], " ");
    let mut out = Vec::new();
    for cap in entry_pair_re().captures_iter(&flat) {
        let fid = cap.get(1).map(|m| m.as_str().trim().to_string()).unwrap_or_default();
        let fname = cap
            .get(2)
            .map(|m| m.as_str().trim().replace("&amp;", "&").to_string())
            .unwrap_or_default();
        if !fid.is_empty() && !fname.is_empty() && !out.iter().any(|(id, _)| id == &fid) {
            out.push((fid, fname));
        }
    }
    out
}

/// Detects whether an `embeddedfolderview` entry is a Drive subfolder rather than a downloadable file.
pub fn is_public_drive_folder_entry(html: &str, entry_id: &str) -> bool {
    !entry_id.is_empty() && html.contains(&format!("/drive/folders/{}", entry_id))
}

fn classify_drive_doc(fname: &str) -> &'static str {
    let low = fname.to_lowercase();
    if low.contains("allow") || low.contains("trusted") || low.contains("verified") {
        "ALLOWLIST"
    } else if low.contains("recruiter") || low.contains("directory") {
        "RECRUITER_DIRECTORY"
    } else if low.contains("scam") || low.contains("phishing") {
        "SCAM_PATTERN"
    } else {
        "GENERAL_REFERENCE"
    }
}

fn is_supported_text_doc(fname: &str) -> bool {
    let low = fname.to_lowercase();
    [".txt", ".md", ".json", ".csv"].iter().any(|ext| low.ends_with(ext))
}

/// Pulls text/markdown/JSON docs from `GOOGLE_DRIVE_FOLDER_ID` (OAuth v3 first, else public read-only folder).
pub async fn sync_drive_knowledge(db: &Db, settings: &AppSettings) -> Value {
    let folder = settings.google_drive_folder_id.trim();
    if folder.is_empty() || !safe_folder_re().is_match(folder) {
        return json!({"status": "UNCONFIGURED", "mode": "unconfigured", "docs_synced": 0});
    }

    let client = drive_http_client();
    let mut mode = "unconfigured";
    let mut fetched_docs: Vec<verification_rag::VerificationDocInput> = Vec::new();
    let mut errors: Vec<String> = Vec::new();

    // 1. Authenticated Google Drive REST API v3 if OAuth token is present
    if !settings.gmail_oauth_access_token.trim().is_empty() {
        let list_url = format!(
            "https://www.googleapis.com/drive/v3/files?q='{}'+in+parents+and+trashed=false&fields=files(id,name,mimeType,modifiedTime)",
            folder
        );
        if let Ok(resp) = client
            .get(&list_url)
            .bearer_auth(settings.gmail_oauth_access_token.trim())
            .send()
            .await
        {
            if resp.status().is_success() {
                if let Ok(body) = resp.json::<Value>().await {
                    if let Some(files) = body.get("files").and_then(|v| v.as_array()) {
                        for f in files.iter().take(20) {
                            let fid = f.get("id").and_then(|v| v.as_str()).unwrap_or("");
                            let fname = f.get("name").and_then(|v| v.as_str()).unwrap_or("");
                            let mod_t = f.get("modifiedTime").and_then(|v| v.as_str()).unwrap_or("");
                            if fid.is_empty() || !safe_folder_re().is_match(fid) || !is_supported_text_doc(fname) {
                                continue;
                            }
                            let dl = format!("https://www.googleapis.com/drive/v3/files/{}?alt=media", fid);
                            if let Ok(fr) = client.get(&dl).bearer_auth(settings.gmail_oauth_access_token.trim()).send().await {
                                if fr.status().is_success() {
                                    if let Ok(bytes) = fr.bytes().await {
                                        if bytes.len() <= MAX_DRIVE_DOC_BYTES {
                                            let txt = String::from_utf8_lossy(&bytes);
                                            let iso = isolate_untrusted_content(&txt);
                                            fetched_docs.push(verification_rag::VerificationDocInput {
                                                doc_id: format!("gdrive_{}", fid),
                                                file_name: fname.to_string(),
                                                category: classify_drive_doc(fname).to_string(),
                                                last_modified: mod_t.to_string(),
                                                source_platform: "GoogleDriveOAuth".to_string(),
                                                content: iso.safe_text,
                                            });
                                        }
                                    }
                                }
                            }
                        }
                        if !fetched_docs.is_empty() {
                            mode = "oauth_drive_v3";
                        }
                    }
                }
            } else {
                errors.push(format!("Drive OAuth HTTP {}", resp.status().as_u16()));
            }
        }
    }

    // 2. Public read-only Google Drive folder fallback (`embeddedfolderview`)
    if fetched_docs.is_empty() {
        let embed_url = format!("https://drive.google.com/embeddedfolderview?id={}#list", folder);
        match client.get(&embed_url).send().await {
            Ok(resp) if resp.status().is_success() => {
                mode = "read_only_public_folder";
                if let Ok(html) = resp.text().await {
                    let entries = parse_public_drive_entries(&html);
                    let total_entries = entries.len();
                    let mut skipped_folders = 0usize;
                    for (fid, fname) in entries.into_iter().take(20) {
                        if is_public_drive_folder_entry(&html, &fid) {
                            skipped_folders += 1;
                            continue;
                        }
                        if !safe_folder_re().is_match(&fid) || !is_supported_text_doc(&fname) {
                            continue;
                        }
                        let dl = format!("https://drive.google.com/uc?export=download&id={}", fid);
                        if let Ok(fr) = client.get(&dl).send().await {
                            if fr.status().is_success() {
                                if let Ok(bytes) = fr.bytes().await {
                                    if !bytes.is_empty() && bytes.len() <= MAX_DRIVE_DOC_BYTES {
                                        let txt = String::from_utf8_lossy(&bytes);
                                        if txt.trim_start().to_lowercase().starts_with("<!doctype html") {
                                            continue;
                                        }
                                        let iso = isolate_untrusted_content(&txt);
                                        fetched_docs.push(verification_rag::VerificationDocInput {
                                            doc_id: format!("gdrive_{}", fid),
                                            file_name: fname.clone(),
                                            category: classify_drive_doc(&fname).to_string(),
                                            last_modified: Utc::now().to_rfc3339(),
                                            source_platform: "GoogleDrivePublic".to_string(),
                                            content: iso.safe_text,
                                        });
                                    }
                                }
                            }
                        }
                    }
                    if fetched_docs.is_empty() {
                        if total_entries == 0 {
                            errors.push("Drive folder returned no entries (ensure folder is shared publicly)".into());
                        } else {
                            errors.push(format!(
                                "Drive folder listed {} item(s) ({} subfolder(s)), but none were downloadable .txt/.md/.json/.csv files",
                                total_entries, skipped_folders
                            ));
                        }
                    }
                }
            }
            Ok(resp) => errors.push(format!("Drive folder HTTP {}", resp.status().as_u16())),
            Err(e) => errors.push(format!("Drive connect error: {}", e.without_url())),
        }
    }

    let now = Utc::now().to_rfc3339();
    let count = fetched_docs.len();
    let upsert_res = if !fetched_docs.is_empty() {
        verification_rag::upsert_documents_to_index(db, &fetched_docs).ok()
    } else {
        None
    };

    if let Ok(mut st) = status_lock().write() {
        st.last_drive_sync_at = Some(now);
        st.last_drive_mode = Some(mode.to_string());
        st.last_drive_docs = count;
        if count == 0 && !errors.is_empty() {
            st.last_error = Some(errors.join("; "));
        }
    }

    json!({
        "status": if count > 0 { "SUCCESS" } else { "NO_DOCS" },
        "mode": mode,
        "folder_id": folder,
        "docs_synced": count,
        "index_result": upsert_res,
        "errors": errors,
    })
}

/// Encrypts local 3-tier memory snapshot (AES-256-GCM) and uploads to Supabase Storage.
/// Protects against overwriting a valid remote backup with an empty local DB.
pub async fn push_encrypted_snapshot(db: &Db, settings: &AppSettings) -> Value {
    if !supabase::is_configured(settings) {
        return json!({"status": "UNCONFIGURED", "message": "Supabase not configured"});
    }
    let store = MemoryStore::new(db.clone());
    let snap = store.export_snapshot();
    if snap.is_effectively_empty() && !REMOTE_HYDRATE_OK.load(Ordering::Relaxed) {
        tracing::warn!("Skipping Supabase backup push: local snapshot is empty and remote hydrate did not confirm empty backup.");
        return json!({
            "status": "SKIPPED_EMPTY",
            "reason": "Refused to overwrite remote backup with an empty local snapshot",
        });
    }
    let counts = json!({
        "core": snap.core_memories.len(),
        "episodic": snap.episodic_memories.len(),
        "relations": snap.memory_relations.len(),
        "summaries": snap.session_summaries.len(),
        "conversations": snap.conversations.len(),
        "turns": snap.session_turns.len(),
        "telegram_state": snap.telegram_state.len(),
        "tombstones": snap.tombstones.len(),
        "task_states": snap.task_states.len(),
    });
    let Ok(plain) = serde_json::to_string(&snap) else {
        return json!({"status": "ERROR", "error": "Snapshot serialization failed"});
    };
    let Ok(enc_blob) = encrypt_secret(&plain, &settings.rpa_vault_key) else {
        return json!({"status": "ERROR", "error": "Vault encryption failed"});
    };

    let tmp_path = settings.data_dir.join("hybrid_memory.enc");
    if let Some(parent) = tmp_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if std::fs::write(&tmp_path, enc_blob.as_bytes()).is_err() {
        return json!({"status": "ERROR", "error": "Failed to stage encrypted snapshot"});
    }
    let upload = supabase::upload_file(
        settings,
        &tmp_path,
        Some(HYBRID_REMOTE_PATH),
        None,
        Some("text/plain"),
    )
    .await;
    let _ = std::fs::remove_file(&tmp_path);

    if let Some(u) = upload {
        let now = Utc::now().to_rfc3339();
        if let Ok(mut st) = status_lock().write() {
            st.last_push_at = Some(now.clone());
            st.last_error = None;
        }
        return json!({
            "status": "SYNCED",
            "encrypted": true,
            "remote_path": HYBRID_REMOTE_PATH,
            "counts": counts,
            "uploaded_at": now,
            "upload": u,
        });
    }

    if let Ok(mut st) = status_lock().write() {
        st.last_error = Some("Supabase encrypted snapshot upload failed".into());
    }
    json!({"status": "ERROR", "error": "Supabase upload failed"})
}

/// Downloads encrypted Supabase snapshot, decrypts with `RPA_VAULT_KEY`, and merges newer rows into SQLite.
pub async fn hydrate_from_supabase(db: &Db, settings: &AppSettings) -> Value {
    if !supabase::is_configured(settings) {
        return json!({"status": "UNCONFIGURED"});
    }
    let tmp_path = settings.data_dir.join("hybrid_memory_restore.enc");
    let ok = supabase::download_file(settings, HYBRID_REMOTE_PATH, &tmp_path, None).await;
    if !ok || !tmp_path.exists() {
        return json!({"status": "NOT_FOUND"});
    }
    let raw = std::fs::read_to_string(&tmp_path).unwrap_or_default();
    let _ = std::fs::remove_file(&tmp_path);
    let Ok(plain) = decrypt_secret(raw.trim(), &settings.rpa_vault_key) else {
        if let Ok(mut st) = status_lock().write() {
            st.last_error = Some("Failed to decrypt Supabase memory snapshot (check RPA_VAULT_KEY match)".into());
        }
        return json!({"status": "DECRYPT_ERROR"});
    };
    let Ok(snap) = serde_json::from_str::<MemorySnapshot>(&plain) else {
        return json!({"status": "PARSE_ERROR"});
    };

    let store = MemoryStore::new(db.clone());
    let merged = store.merge_snapshot(&snap);
    REMOTE_HYDRATE_OK.store(true, Ordering::Relaxed);
    let now = Utc::now().to_rfc3339();
    if let Ok(mut st) = status_lock().write() {
        st.last_hydrate_at = Some(now.clone());
        st.readiness = "ready".into();
        st.last_error = None;
    }
    json!({
        "status": "HYDRATED",
        "hydrated_at": now,
        "snapshot_version": snap.version,
        "merged": merged,
    })
}

/// Bounded synchronous Supabase restore run BEFORE serving HTTP or polling Telegram,
/// so fresh/ephemeral containers recover conversations, turns, memories & owner pairing immediately.
/// Google Drive knowledge doc sync remains non-blocking in the background.
pub async fn hydrate_on_startup_sync(db: &Db, settings: &AppSettings) {
    if settings.supabase_auto_sync && supabase::is_configured(settings) {
        match tokio::time::timeout(Duration::from_secs(10), hydrate_from_supabase(db, settings)).await {
            Ok(res) => {
                let st_str = res.get("status").and_then(|v| v.as_str()).unwrap_or("");
                if matches!(st_str, "HYDRATED" | "NOT_FOUND") {
                    REMOTE_HYDRATE_OK.store(st_str == "HYDRATED", Ordering::Relaxed);
                    if let Ok(mut st) = status_lock().write() {
                        st.readiness = "ready".into();
                    }
                } else {
                    if let Ok(mut st) = status_lock().write() {
                        st.readiness = "degraded".into();
                        st.last_error = Some(format!("Startup hydrate status: {}", st_str));
                    }
                }
                tracing::info!("Hybrid memory startup hydrate (sync): {}", res);
            }
            Err(_) => {
                tracing::warn!("Hybrid memory startup hydrate timed out after 10s; marking degraded.");
                if let Ok(mut st) = status_lock().write() {
                    st.readiness = "degraded".into();
                    st.last_error = Some("Startup Supabase hydrate timed out after 10s".into());
                }
            }
        }
    } else if let Ok(mut st) = status_lock().write() {
        st.readiness = "ready".into();
    }
    if !settings.google_drive_folder_id.trim().is_empty() {
        let db_bg = db.clone();
        let cfg_bg = settings.clone();
        tokio::spawn(async move {
            let res = sync_drive_knowledge(&db_bg, &cfg_bg).await;
            tracing::info!("Google Drive hybrid knowledge sync: {}", res);
        });
    }
}

/// Non-blocking startup hydration wrapper retained for callers that don't await startup restore.
pub fn hydrate_on_startup(db: Db, settings: AppSettings) {
    tokio::spawn(async move {
        hydrate_on_startup_sync(&db, &settings).await;
    });
}

/// Debounced background encrypted snapshot push with a trailing push so writes inside the 30s
/// debounce window are never lost.
pub fn maybe_push_debounced(db: Db, settings: AppSettings) {
    if !settings.supabase_auto_sync || !supabase::is_configured(&settings) {
        return;
    }
    let now_ms = Utc::now().timestamp_millis();
    let prev = LAST_PUSH_MS.load(Ordering::Relaxed);
    let elapsed = now_ms.saturating_sub(prev);
    if elapsed < PUSH_DEBOUNCE_MS {
        if !TRAILING_PUSH_SCHEDULED.swap(true, Ordering::AcqRel) {
            let wait_ms = (PUSH_DEBOUNCE_MS - elapsed).max(500) as u64;
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(wait_ms)).await;
                TRAILING_PUSH_SCHEDULED.store(false, Ordering::Release);
                LAST_PUSH_MS.store(Utc::now().timestamp_millis(), Ordering::Relaxed);
                let _ = push_encrypted_snapshot(&db, &settings).await;
            });
        }
        return;
    }
    LAST_PUSH_MS.store(now_ms, Ordering::Relaxed);
    tokio::spawn(async move {
        let _ = push_encrypted_snapshot(&db, &settings).await;
    });
}

pub async fn run_full_hybrid_sync(db: &Db, settings: &AppSettings) -> Value {
    let pull = hydrate_from_supabase(db, settings).await;
    let push = push_encrypted_snapshot(db, settings).await;
    let drive = sync_drive_knowledge(db, settings).await;
    let store = MemoryStore::new(db.clone());
    json!({
        "status": "COMPLETED",
        "local_counts": store.count_memories(),
        "supabase_pull": pull,
        "supabase_push": push,
        "google_drive": drive,
    })
}

pub fn get_hybrid_status(db: &Db, settings: &AppSettings) -> Value {
    let store = MemoryStore::new(db.clone());
    let rt = status_lock().read().map(|s| s.clone()).unwrap_or_default();
    let folder = settings.google_drive_folder_id.trim();
    let drive_mode = if !folder.is_empty() && !settings.gmail_oauth_access_token.trim().is_empty() {
        "oauth_drive_v3_with_public_fallback"
    } else if !folder.is_empty() {
        "read_only_public_folder"
    } else {
        "unconfigured"
    };
    json!({
        "architecture": "sqlite_wal + supabase_aes256gcm + google_drive_docs",
        "local_counts": store.count_memories(),
        "supabase_configured": supabase::is_configured(settings),
        "supabase_auto_sync": settings.supabase_auto_sync,
        "supabase_remote_path": HYBRID_REMOTE_PATH,
        "google_drive_folder_configured": !folder.is_empty(),
        "google_drive_mode": drive_mode,
        "runtime": rt,
    })
}
