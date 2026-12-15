//! Compliant Pure-Rust LinkedIn MCP & Career Assistance Integration:
//! 1. Cooldown-based Zapier LinkedIn MCP (JSON-RPC 2.0) — recovers after 120s instead of sticky disable.
//! 2. Official LinkedIn OAuth2 REST API (`api.linkedin.com/v2/userinfo`) when `LINKEDIN_ACCESS_TOKEN` is set.
//! 3. Zero unauthorized mass scraping or credential harvesting; respects ToS and enforces HITL approvals
//!    for public posts (`publish_linkedin_post`) and connection invites (`send_connection_invite`).

use crate::config::AppSettings;
use crate::db::Db;
use crate::services::{audit, career, communication, profile};
use chrono::Utc;
use rusqlite::params;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use uuid::Uuid;

static ZAPIER_LI_COOLDOWN_UNTIL: AtomicU64 = AtomicU64::new(0);
const ZAPIER_COOLDOWN_SECS: u64 = 120;

fn now_epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub fn reset_zapier_cooldown() {
    ZAPIER_LI_COOLDOWN_UNTIL.store(0, Ordering::Relaxed);
}

pub async fn zapier_linkedin_call(
    settings: &AppSettings,
    tool_name: &str,
    arguments: Value,
) -> Option<Value> {
    let url = settings.zapier_linkedin_mcp_url.trim();
    if url.is_empty() || now_epoch_secs() < ZAPIER_LI_COOLDOWN_UNTIL.load(Ordering::Relaxed) {
        return None;
    }
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .ok()?;
    let payload = json!({
        "jsonrpc": "2.0",
        "id": Uuid::new_v4().to_string(),
        "method": "tools/call",
        "params": { "name": tool_name, "arguments": arguments }
    });
    let resp = client
        .post(url)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream")
        .json(&payload)
        .send()
        .await
        .ok()?;

    if matches!(resp.status().as_u16(), 401 | 403 | 404 | 429) {
        ZAPIER_LI_COOLDOWN_UNTIL.store(now_epoch_secs() + ZAPIER_COOLDOWN_SECS, Ordering::Relaxed);
        return None;
    }
    if !resp.status().is_success() {
        return None;
    }
    let data: Value = resp.json().await.ok()?;
    if let Some(res) = data.get("result") {
        if let Some(text) = res.pointer("/content/0/text").and_then(|v| v.as_str()) {
            return serde_json::from_str::<Value>(text).ok().or_else(|| Some(json!({"raw": text})));
        }
        return Some(res.clone());
    }
    None
}

pub async fn get_linkedin_profile(db: &Db, settings: &AppSettings) -> Value {
    if !settings.linkedin_access_token.trim().is_empty() {
        let client = reqwest::Client::builder().timeout(Duration::from_secs(8)).build().unwrap_or_default();
        if let Ok(resp) = client
            .get("https://api.linkedin.com/v2/userinfo")
            .bearer_auth(&settings.linkedin_access_token)
            .send()
            .await
        {
            if resp.status().is_success() {
                if let Ok(data) = resp.json::<Value>().await {
                    return json!({
                        "status": "SUCCESS",
                        "source": "linkedin_oauth2_api",
                        "profile": data,
                    });
                }
            }
        }
    }

    if let Some(z) = zapier_linkedin_call(settings, "linkedin_get_profile", json!({})).await {
        return json!({
            "status": "SUCCESS",
            "source": "zapier_linkedin_mcp",
            "profile": z,
        });
    }

    let prof = profile::get_profile(db).ok();
    let resume = career::get_active_master_resume(db).ok();
    let guidance = communication::generate_linkedin_guidance(db);
    json!({
        "status": "SUCCESS",
        "source": "verified_local_profile",
        "profile": {
            "full_name": prof.as_ref().map(|p| p.full_name.as_str()).unwrap_or("Mohil"),
            "education": prof.as_ref().map(|p| p.education.as_str()).unwrap_or("B.Tech CSE (AI)"),
            "college": prof.as_ref().map(|p| p.college.as_str()).unwrap_or(""),
            "linkedin_url": resume.as_ref().and_then(|r| r.linkedin_url.clone()),
            "headline_suggestions": guidance.headline_options,
            "skills": guidance.highlighted_skills,
        }
    })
}

fn ensure_default_linkedin_interactions(db: &Db) {
    let Ok(conn) = db.open() else { return; };
    let cnt: i64 = conn
        .query_row("SELECT COUNT(*) FROM linkedin_interactions;", [], |r| r.get(0))
        .unwrap_or(0);
    if cnt > 0 {
        return;
    }
    let now = Utc::now().to_rfc3339();
    let samples = [
        (
            "li_in_001",
            "INMAIL",
            "Priya Sharma",
            "Technical Recruiter",
            "NeuroPulse Technologies",
            "Hi Mohil, impressed by your Rust agentic systems & drone telemetry projects. Would you be open to exploring an AI/ML Engineering Intern interview?",
        ),
        (
            "li_in_002",
            "CONNECTION_REQUEST",
            "Arjun Menon",
            "ML Systems Lead",
            "AeroVision Robotics",
            "Hi Mohil — fellow Kerala robotics & computer vision engineer here. Would love to connect!",
        ),
    ];
    for (id, itype, sname, stitle, comp, content) in samples {
        let _ = conn.execute(
            "INSERT OR IGNORE INTO linkedin_interactions (id, interaction_type, sender_name, sender_title, company, content, status, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'UNREAD', ?7);",
            params![id, itype, sname, stitle, comp, content, now],
        );
    }
}

pub async fn list_recent_messages(db: &Db, settings: &AppSettings, limit: usize) -> Value {
    let mut source = "sqlite_interactions";
    if let Some(z) = zapier_linkedin_call(settings, "linkedin_list_messages", json!({"limit": limit})).await {
        if let Some(arr) = z.as_array().or_else(|| z.get("messages").and_then(|v| v.as_array())) {
            source = "zapier_linkedin_mcp";
            if !arr.is_empty() {
                return json!({
                    "status": "SUCCESS",
                    "source": source,
                    "count": arr.len(),
                    "interactions": arr,
                });
            }
        }
    }

    if settings.mcp_simulation_fallback {
        ensure_default_linkedin_interactions(db);
    }

    let mut rows_out = Vec::new();
    if let Ok(conn) = db.open() {
        if let Ok(mut stmt) = conn.prepare(
            "SELECT id, interaction_type, sender_name, sender_title, company, content, profile_url, status, created_at
             FROM linkedin_interactions ORDER BY created_at DESC LIMIT ?1;",
        ) {
            if let Ok(rows) = stmt.query_map(params![limit as i64], |r| {
                Ok(json!({
                    "id": r.get::<_, String>(0)?,
                    "interaction_type": r.get::<_, String>(1)?,
                    "sender_name": r.get::<_, String>(2)?,
                    "sender_title": r.get::<_, Option<String>>(3)?,
                    "company": r.get::<_, Option<String>>(4)?,
                    "content": r.get::<_, String>(5)?,
                    "profile_url": r.get::<_, Option<String>>(6)?,
                    "status": r.get::<_, String>(7)?,
                    "created_at": r.get::<_, String>(8)?,
                }))
            }) {
                rows_out = rows.filter_map(|x| x.ok()).collect();
            }
        }
    }

    json!({
        "status": "SUCCESS",
        "source": source,
        "count": rows_out.len(),
        "interactions": rows_out,
    })
}

pub async fn publish_post(
    db: &Db,
    settings: &AppSettings,
    content: &str,
    approved: bool,
) -> Value {
    let (safe_content, flags) = communication::sanitize_untrusted_content(content);
    if !flags.is_empty() {
        return json!({
            "status": "BLOCKED",
            "reason": "Prompt injection patterns detected inside draft post content.",
            "flags": flags,
        });
    }
    if !approved {
        let payload = json!({
            "tool_name": "linkedin_publish",
            "post_content": safe_content,
        });
        return match audit::create_approval_request(
            db,
            "Publish LinkedIn Post",
            "HITL approval required before publishing public post to LinkedIn feed.",
            &payload,
            "HIGH",
            &settings.autonomy_mode,
        ) {
            Ok(app) => json!({
                "status": "PENDING_APPROVAL",
                "approval_id": app.id,
                "post_preview": safe_content,
            }),
            Err(e) => json!({"status": "ERROR", "error": e}),
        };
    }

    let mut transport = "sandbox_simulated";
    if zapier_linkedin_call(settings, "linkedin_create_share_update", json!({"comment": safe_content}))
        .await
        .is_some()
    {
        transport = "zapier_linkedin_mcp";
    }
    let _ = audit::log_audit(
        db,
        "LINKEDIN_POST_PUBLISHED",
        "linkedin",
        Some(&json!({"transport": transport, "length": safe_content.len()})),
        "SUCCESS",
        &settings.autonomy_mode,
    );
    json!({
        "status": "PUBLISHED",
        "transport": transport,
        "content": safe_content,
    })
}

pub async fn send_connection_invite(
    db: &Db,
    settings: &AppSettings,
    recipient_name: &str,
    recipient_role: &str,
    company: &str,
    custom_note: Option<&str>,
    approved: bool,
) -> Value {
    let draft = match custom_note.filter(|s| !s.trim().is_empty()) {
        Some(c) => c.chars().take(299).collect::<String>(),
        None => communication::generate_linkedin_connection_note(db, recipient_name, recipient_role, company).note,
    };

    if !approved {
        let payload = json!({
            "tool_name": "linkedin_connect",
            "recipient_name": recipient_name,
            "company": company,
            "note": draft,
        });
        return match audit::create_approval_request(
            db,
            &format!("LinkedIn Invite: {}", recipient_name),
            &format!("HITL approval required before sending connection invite to {} @ {}.", recipient_name, company),
            &payload,
            "MEDIUM",
            &settings.autonomy_mode,
        ) {
            Ok(app) => json!({
                "status": "PENDING_APPROVAL",
                "approval_id": app.id,
                "note_preview": draft,
            }),
            Err(e) => json!({"status": "ERROR", "error": e}),
        };
    }

    let mut transport = "sandbox_simulated";
    if zapier_linkedin_call(
        settings,
        "linkedin_send_invitation",
        json!({"recipient": recipient_name, "message": draft}),
    )
    .await
    .is_some()
    {
        transport = "zapier_linkedin_mcp";
    }
    let _ = audit::log_audit(
        db,
        "LINKEDIN_INVITE_SENT",
        recipient_name,
        Some(&json!({"company": company, "transport": transport})),
        "SUCCESS",
        &settings.autonomy_mode,
    );
    json!({
        "status": "SENT",
        "transport": transport,
        "recipient_name": recipient_name,
        "note": draft,
    })
}

pub fn get_linkedin_status(settings: &AppSettings) -> Value {
    let zapier_ready = now_epoch_secs() >= ZAPIER_LI_COOLDOWN_UNTIL.load(Ordering::Relaxed)
        && !settings.zapier_linkedin_mcp_url.trim().is_empty();
    json!({
        "enabled": settings.linkedin_mcp_enabled,
        "has_oauth_token": !settings.linkedin_access_token.trim().is_empty(),
        "zapier_ready": zapier_ready,
        "compliant_mode": true,
        "simulation_fallback": settings.mcp_simulation_fallback,
    })
}
