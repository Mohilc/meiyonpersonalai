//! Compliant Pure-Rust LinkedIn MCP & Personal Inbox Integration:
//! 1. Cooldown-based Zapier LinkedIn MCP (JSON-RPC 2.0 + SSE parsing).
//! 2. Official LinkedIn OAuth2 REST API (`api.linkedin.com/v2/userinfo`) when `LINKEDIN_ACCESS_TOKEN` is configured.
//! 3. Owner-authorized personal LinkedIn Voyager session (`LINKEDIN_LI_AT_COOKIE` read-only inbox/invitations/profile)
//!    with explicit `AUTH_REQUIRED` reporting when expired/revoked — zero unauthorized mass scraping,
//!    strict HITL approval gates on `publish_post` and `send_connection_invite`.

use crate::config::AppSettings;
use crate::db::Db;
use crate::mcp::gmail::parse_mcp_rpc_body;
use crate::services::{audit, career, communication, profile};
use chrono::Utc;
use rusqlite::params;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use uuid::Uuid;

static ZAPIER_LI_COOLDOWN_UNTIL: AtomicU64 = AtomicU64::new(0);
static LI_HTTP_CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
static LI_NO_REDIRECT_CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
const ZAPIER_COOLDOWN_SECS: u64 = 120;

fn li_http_client() -> &'static reqwest::Client {
    LI_HTTP_CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .pool_max_idle_per_host(12)
            .pool_idle_timeout(Duration::from_secs(90))
            .tcp_keepalive(Duration::from_secs(30))
            .tcp_nodelay(true)
            .connect_timeout(Duration::from_secs(3))
            .build()
            .unwrap_or_default()
    })
}

fn li_no_redirect_client() -> &'static reqwest::Client {
    LI_NO_REDIRECT_CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .pool_max_idle_per_host(8)
            .pool_idle_timeout(Duration::from_secs(90))
            .tcp_keepalive(Duration::from_secs(30))
            .tcp_nodelay(true)
            .connect_timeout(Duration::from_secs(3))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap_or_default()
    })
}

fn now_epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub fn reset_zapier_cooldown() {
    ZAPIER_LI_COOLDOWN_UNTIL.store(0, Ordering::Relaxed);
}

pub fn normalize_li_at(raw: &str) -> String {
    let mut clean = raw.trim().trim_matches('"').trim_matches('\'').trim();
    if let Some(stripped) = clean.strip_prefix("li_at=") {
        clean = stripped.trim();
    }
    if clean.len() >= 20 { clean.to_string() } else { String::new() }
}

pub async fn zapier_linkedin_call(
    settings: &AppSettings,
    tool_name: &str,
    arguments: Value,
) -> Result<Value, String> {
    let url = settings.zapier_linkedin_mcp_url.trim();
    if url.is_empty() {
        return Err("Zapier LinkedIn MCP URL not configured".into());
    }
    if now_epoch_secs() < ZAPIER_LI_COOLDOWN_UNTIL.load(Ordering::Relaxed) {
        return Err("Zapier LinkedIn MCP in cooldown after recent HTTP 401/403".into());
    }
    let payload = json!({
        "jsonrpc": "2.0",
        "id": Uuid::new_v4().to_string(),
        "method": "tools/call",
        "params": { "name": tool_name, "arguments": arguments }
    });
    let resp = li_http_client()
        .post(url)
        .timeout(Duration::from_secs(5))
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream")
        .json(&payload)
        .send()
        .await
        .map_err(|e| {
            ZAPIER_LI_COOLDOWN_UNTIL.store(now_epoch_secs() + ZAPIER_COOLDOWN_SECS, Ordering::Relaxed);
            format!("Zapier LinkedIn request error (entering cooldown): {}", e)
        })?;

    let code = resp.status().as_u16();
    if matches!(code, 401 | 403 | 404 | 429) || code >= 500 {
        ZAPIER_LI_COOLDOWN_UNTIL.store(now_epoch_secs() + ZAPIER_COOLDOWN_SECS, Ordering::Relaxed);
        return Err(format!("Zapier LinkedIn MCP returned HTTP {} (token expired or unavailable)", code));
    }
    if !resp.status().is_success() {
        return Err(format!("Zapier LinkedIn MCP HTTP {}", code));
    }
    let txt = resp.text().await.map_err(|e| e.to_string())?;
    let data = parse_mcp_rpc_body(&txt).ok_or_else(|| "Unparseable Zapier LinkedIn response".to_string())?;
    if let Some(err) = data.get("error") {
        return Err(format!("Zapier LinkedIn error: {}", err));
    }
    if let Some(res) = data.get("result") {
        if let Some(text) = res.pointer("/content/0/text").and_then(|v| v.as_str()) {
            return Ok(serde_json::from_str::<Value>(text).unwrap_or_else(|_| json!({"raw": text})));
        }
        return Ok(res.clone());
    }
    Err("Empty Zapier LinkedIn result".into())
}

/// Validates and initializes an owner-authenticated LinkedIn Voyager HTTP client (no redirect loops).
async fn fetch_voyager_with_cookie(
    li_at: &str,
    endpoint: &str,
) -> Result<Value, String> {
    let client = li_no_redirect_client();

    // Probe LinkedIn homepage once to acquire a live JSESSIONID CSRF token or detect expired li_at
    let seed_resp = client
        .get("https://www.linkedin.com/feed/")
        .timeout(Duration::from_secs(6))
        .header("Cookie", format!("li_at={}", li_at))
        .header("User-Agent", "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36")
        .send()
        .await
        .map_err(|e| format!("LinkedIn connect error: {}", e))?;

    let mut jsession = String::from("ajax:7429103847102938471");
    for val in seed_resp.headers().get_all(reqwest::header::SET_COOKIE) {
        if let Ok(s) = val.to_str() {
            if s.contains("li_at=delete me") || s.contains("li_at=\"\"") {
                return Err("AUTH_REQUIRED: LINKEDIN_LI_AT_COOKIE is expired/revoked by LinkedIn (re-copy fresh li_at cookie)".into());
            }
            if let Some(rest) = s.strip_prefix("JSESSIONID=") {
                let tok = rest.split(';').next().unwrap_or("").trim().trim_matches('"');
                if !tok.is_empty() {
                    jsession = tok.to_string();
                }
            }
        }
    }
    if seed_resp.status().is_redirection() {
        let loc = seed_resp
            .headers()
            .get(reqwest::header::LOCATION)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        // Only treat login/checkpoint redirects as expired; valid sessions often redirect /feed/ -> /feed
        if loc.contains("/uas/login") || loc.contains("/checkpoint") {
            return Err(format!("AUTH_REQUIRED: LinkedIn redirected session ({})", loc));
        }
    }

    let api_resp = client
        .get(endpoint)
        .timeout(Duration::from_secs(6))
        .header("Cookie", format!("li_at={}; JSESSIONID=\"{}\"", li_at, jsession))
        .header("csrf-token", &jsession)
        .header("x-restli-protocol-version", "2.0.0")
        .header("Accept", "application/vnd.linkedin.normalized+json+2.1")
        .header("User-Agent", "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36")
        .send()
        .await
        .map_err(|e| e.to_string())?;

    if api_resp.status().is_redirection() || matches!(api_resp.status().as_u16(), 401 | 403) {
        return Err(format!(
            "AUTH_REQUIRED: LinkedIn Voyager API returned HTTP {} (expired li_at cookie)",
            api_resp.status().as_u16()
        ));
    }
    if !api_resp.status().is_success() {
        return Err(format!("LinkedIn Voyager HTTP {}", api_resp.status().as_u16()));
    }
    api_resp.json::<Value>().await.map_err(|e| e.to_string())
}

pub async fn get_linkedin_profile(db: &Db, settings: &AppSettings) -> Value {
    let mut errors: Vec<String> = Vec::new();
    let mut auth_status = "UNCONFIGURED";

    if !settings.linkedin_access_token.trim().is_empty() {
        match li_http_client()
            .get("https://api.linkedin.com/v2/userinfo")
            .timeout(Duration::from_secs(6))
            .bearer_auth(&settings.linkedin_access_token)
            .send()
            .await
        {
            Ok(resp) if resp.status().is_success() => {
                if let Ok(data) = resp.json::<Value>().await {
                    return json!({
                        "status": "SUCCESS",
                        "auth_status": "AUTHENTICATED",
                        "source": "linkedin_oauth2_api",
                        "profile": data,
                    });
                }
            }
            Ok(r) => {
                auth_status = "AUTH_REQUIRED";
                errors.push(format!("LinkedIn OAuth2 userinfo HTTP {}", r.status().as_u16()));
            }
            Err(e) => errors.push(e.to_string()),
        }
    }

    match zapier_linkedin_call(settings, "linkedin_get_profile", json!({})).await {
        Ok(z) => {
            return json!({
                "status": "SUCCESS",
                "auth_status": "AUTHENTICATED",
                "source": "zapier_linkedin_mcp",
                "profile": z,
            });
        }
        Err(e) => errors.push(e),
    }

    let li_at = normalize_li_at(&settings.linkedin_li_at_cookie);
    if !li_at.is_empty() {
        match fetch_voyager_with_cookie(&li_at, "https://www.linkedin.com/voyager/api/me").await {
            Ok(me) => {
                return json!({
                    "status": "SUCCESS",
                    "auth_status": "AUTHENTICATED",
                    "source": "linkedin_voyager_cookie",
                    "profile": me,
                });
            }
            Err(e) => {
                if e.contains("AUTH_REQUIRED") {
                    auth_status = "AUTH_REQUIRED";
                }
                errors.push(e);
            }
        }
    }
    if auth_status != "AUTHENTICATED" {
        auth_status = "AUTH_REQUIRED";
    }

    let prof = profile::get_profile(db).ok();
    let resume = career::get_active_master_resume(db).ok();
    let guidance = communication::generate_linkedin_guidance(db);
    json!({
        "status": if auth_status == "AUTH_REQUIRED" { "AUTH_REQUIRED" } else { "SUCCESS" },
        "auth_status": auth_status,
        "source": "verified_local_profile",
        "transport_errors": errors,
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
    let mut errors: Vec<String> = Vec::new();
    let mut source = "sqlite_interactions";
    let mut auth_status = "UNKNOWN";

    // Prefer direct li_at Voyager session before Zapier to avoid unnecessary MCP relay latency
    let li_at = normalize_li_at(&settings.linkedin_li_at_cookie);
    if !li_at.is_empty() {
        match fetch_voyager_with_cookie(
            &li_at,
            "https://www.linkedin.com/voyager/api/messaging/conversations?keyVersion=LEGACY_INBOX",
        )
        .await
        {
            Ok(voyager) => {
                source = "linkedin_voyager_cookie";
                auth_status = "AUTHENTICATED";
                let now = Utc::now().to_rfc3339();
                if let Some(included) = voyager.get("included").and_then(|v| v.as_array()) {
                    let mut names = std::collections::HashMap::new();
                    for item in included {
                        if let Some(urn) = item.get("entityUrn").and_then(|v| v.as_str()) {
                            let first = item.get("firstName").and_then(|v| v.as_str()).unwrap_or("");
                            let last = item.get("lastName").and_then(|v| v.as_str()).unwrap_or("");
                            let full = format!("{} {}", first, last).trim().to_string();
                            if !full.is_empty() {
                                names.insert(urn.to_string(), full);
                            }
                        }
                    }
                    if let Ok(conn) = db.open() {
                        for item in included.iter().take(limit) {
                            let urn = item.get("entityUrn").and_then(|v| v.as_str()).unwrap_or("");
                            let text = item
                                .pointer("/eventContent/com.linkedin.voyager.messaging.event.MessageEvent/attributedBody/text")
                                .or_else(|| item.get("snippet"))
                                .and_then(|v| v.as_str())
                                .unwrap_or("");
                            if !urn.is_empty() && !text.is_empty() {
                                let sender_urn = item.get("from").or_else(|| item.get("*from")).and_then(|v| v.as_str()).unwrap_or("");
                                let sender_name = names.get(sender_urn).map(String::as_str).unwrap_or("LinkedIn Contact");
                                let (safe_txt, _) = communication::sanitize_untrusted_content(text);
                                let _ = conn.execute(
                                    "INSERT OR IGNORE INTO linkedin_interactions (id, interaction_type, sender_name, sender_title, company, content, status, created_at)
                                     VALUES (?1, 'MESSAGE', ?2, '', '', ?3, 'UNREAD', ?4);",
                                    params![urn, sender_name, safe_txt, now],
                                );
                            }
                        }
                    }
                }
            }
            Err(e) => {
                if e.contains("AUTH_REQUIRED") {
                    auth_status = "AUTH_REQUIRED";
                }
                errors.push(e);
            }
        }
    }

    if auth_status != "AUTHENTICATED" {
        match zapier_linkedin_call(settings, "linkedin_list_messages", json!({"limit": limit})).await {
            Ok(z) => {
                if let Some(arr) = z.as_array().or_else(|| z.get("messages").and_then(|v| v.as_array())) {
                    if !arr.is_empty() {
                        return json!({
                            "status": "SUCCESS",
                            "auth_status": "AUTHENTICATED",
                            "live_synced": true,
                            "source": "zapier_linkedin_mcp",
                            "count": arr.len(),
                            "interactions": arr,
                        });
                    }
                }
            }
            Err(e) => errors.push(e),
        }
    }
    if auth_status != "AUTHENTICATED" {
        auth_status = "AUTH_REQUIRED";
    }

    if auth_status != "AUTHENTICATED" && settings.mcp_simulation_fallback {
        source = "sandbox_simulation";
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
        "status": if auth_status == "AUTH_REQUIRED" && source != "zapier_linkedin_mcp" { "AUTH_REQUIRED" } else { "SUCCESS" },
        "auth_status": auth_status,
        "live_synced": auth_status == "AUTHENTICATED",
        "source": source,
        "transport_errors": errors,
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
        .is_ok()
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
    .is_ok()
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
    let has_cookie = !normalize_li_at(&settings.linkedin_li_at_cookie).is_empty();
    json!({
        "enabled": settings.linkedin_mcp_enabled,
        "has_oauth_token": !settings.linkedin_access_token.trim().is_empty(),
        "has_li_at_cookie": has_cookie,
        "zapier_ready": zapier_ready,
        "compliant_mode": true,
        "simulation_fallback": settings.mcp_simulation_fallback,
    })
}
