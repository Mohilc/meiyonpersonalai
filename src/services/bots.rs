//! Telegram Long-Poller & Bot Command Engine (Pure Rust).

use crate::config::AppSettings;
use crate::db::Db;
use crate::gateway::GatewayState;
use crate::mcp::{gmail, linkedin};
use crate::memory::MemoryManager;
use crate::models::ApprovalDecision;
use crate::services::{
    academic, agents, audit, briefing, communication, learning, multimodal, profile, rag_jev,
    tasks,
};
use regex::Regex;
use reqwest::Client;
use serde_json::{json, Value};
use rusqlite::{params, OptionalExtension};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::OnceLock;
use std::time::Duration;

static LAST_TG_OFFSET: AtomicI64 = AtomicI64::new(0);
static PAIRING_CODE: OnceLock<String> = OnceLock::new();

pub fn get_or_init_pairing_code() -> &'static str {
    PAIRING_CODE.get_or_init(|| {
        uuid::Uuid::new_v4()
            .simple()
            .to_string()
            .chars()
            .take(8)
            .collect::<String>()
            .to_uppercase()
    })
}

fn load_paired_telegram_owners(db: &Db) -> Option<String> {
    let conn = db.open().ok()?;
    conn.query_row(
        "SELECT value FROM system_settings WHERE key = 'paired_telegram_chat_id';",
        [],
        |r| r.get::<_, String>(0),
    )
    .optional()
    .ok()
    .flatten()
    .map(|v| v.trim().to_string())
    .filter(|v| !v.is_empty())
}

fn needs_owner_pairing_warning(settings: &AppSettings) -> bool {
    settings.telegram_enabled
        && !settings.telegram_bot_token.trim().is_empty()
        && settings.telegram_allowed_chat_id.trim().is_empty()
        && !settings.telegram_allow_open_dm
}

/// Logs pairing instructions at startup when no allowlist or DB-paired owner exists yet.
pub fn log_pairing_status_with_db(db: &Db, settings: &AppSettings) {
    if needs_owner_pairing_warning(settings) && load_paired_telegram_owners(db).is_none() {
        tracing::warn!(
            "Telegram owner chat ID is not configured yet. Set TELEGRAM_ALLOWED_CHAT_ID or send `/pair {}` from your Telegram account.",
            get_or_init_pairing_code()
        );
    }
}

pub fn log_pairing_status(settings: &AppSettings) {
    if needs_owner_pairing_warning(settings) {
        tracing::warn!(
            "Telegram owner chat ID is not configured yet. Set TELEGRAM_ALLOWED_CHAT_ID or send `/pair {}` from your Telegram account.",
            get_or_init_pairing_code()
        );
    }
}

fn is_authorized_telegram(settings: &AppSettings, sender_id: &str) -> bool {
    let allowed = settings.telegram_allowed_chat_id.trim();
    if allowed.is_empty() {
        return settings.telegram_allow_open_dm;
    }
    let sid = sender_id.trim();
    !sid.is_empty()
        && allowed.split(',').any(|entry| {
            let clean = entry.trim().trim_matches('"').trim_matches('\'');
            !clean.is_empty() && clean == sid
        })
}

pub fn is_authorized_sender(settings: &AppSettings, sender_id: &str, platform: &str) -> bool {
    if platform == "telegram" {
        return is_authorized_telegram(settings, sender_id);
    }
    true
}

fn is_paired_in_db(db: &Db, sender_id: &str, platform: &str) -> bool {
    if platform != "telegram" {
        return false;
    }
    let sid = sender_id.trim();
    if sid.is_empty() {
        return false;
    }
    load_paired_telegram_owners(db)
        .map(|val| {
            val.split(',').any(|x| {
                let clean = x.trim().trim_matches('"').trim_matches('\'');
                !clean.is_empty() && clean == sid
            })
        })
        .unwrap_or(false)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OwnerAuth {
    Allowed,
    NoOwnerConfigured,
    Unauthorized,
}

/// Single authoritative owner-authorization gate shared by all Telegram/channel entry points.
/// Privacy protection is strictly fail-closed: public DMs remain disabled unless explicitly configured.
pub fn authorize_owner(db: &Db, settings: &AppSettings, platform: &str, sender_id: &str) -> OwnerAuth {
    if platform != "telegram" {
        return OwnerAuth::Allowed;
    }
    if is_authorized_telegram(settings, sender_id) || is_paired_in_db(db, sender_id, platform) {
        return OwnerAuth::Allowed;
    }
    let has_env_owner = !settings.telegram_allowed_chat_id.trim().is_empty();
    let has_db_owner = load_paired_telegram_owners(db).is_some();
    if !has_env_owner && !has_db_owner {
        OwnerAuth::NoOwnerConfigured
    } else {
        OwnerAuth::Unauthorized
    }
}

pub fn owner_auth_denial_message(auth: OwnerAuth) -> &'static str {
    match auth {
        OwnerAuth::NoOwnerConfigured => {
            "Setup required: no owner is paired yet. Pair this chat from the server startup log instructions to unlock Meiyon."
        }
        OwnerAuth::Unauthorized => "This assistant is private and locked to its owner.",
        OwnerAuth::Allowed => "",
    }
}

fn log_unauthorized_telegram(settings: &AppSettings, sender_id: &str) {
    let allowed_configured = !settings.telegram_allowed_chat_id.trim().is_empty();
    let mode = if allowed_configured {
        "allowlist_mismatch"
    } else {
        "no_owner_configured"
    };
    let hint = if allowed_configured {
        "Verify TELEGRAM_ALLOWED_CHAT_ID matches this chat_id (comma-separated for multiple IDs)"
    } else {
        "Set TELEGRAM_ALLOWED_CHAT_ID=<chat_id> or send /pair <code> from the startup log"
    };
    tracing::warn!(
        "Telegram owner guard blocked chat_id={} (reason={}). {}.",
        sender_id.trim(),
        mode,
        hint
    );
}

fn active_conv_setting_key(platform: &str, sender_id: &str) -> String {
    format!("active_conv_{}_{}", platform.trim(), sender_id.trim())
}

fn get_active_conversation_id(db: &Db, platform: &str, sender_id: &str) -> String {
    let default_sid = format!("{}_{}", platform, sender_id);
    let key = active_conv_setting_key(platform, sender_id);
    let Ok(conn) = db.open() else {
        return default_sid;
    };
    let stored: Option<String> = conn
        .query_row("SELECT value FROM system_settings WHERE key = ?1;", params![key], |r| r.get(0))
        .optional()
        .unwrap_or(None);
    stored
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or(default_sid)
}

fn set_active_conversation_id(db: &Db, platform: &str, sender_id: &str, conv_id: &str) {
    let key = active_conv_setting_key(platform, sender_id);
    if let Ok(conn) = db.open() {
        let _ = conn.execute(
            "INSERT INTO system_settings (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value;",
            params![key, conv_id.trim()],
        );
    }
}

/// Splits long Telegram replies cleanly on newline/space boundaries within Telegram's 4096-char limit.
pub fn chunk_telegram_message(text: &str, max_chars: usize) -> Vec<String> {
    let clean = text.trim();
    if clean.is_empty() {
        return Vec::new();
    }
    let cap = max_chars.max(200);
    if clean.chars().count() <= cap {
        return vec![clean.to_string()];
    }
    let mut chunks = Vec::new();
    let mut rem = clean;
    while !rem.is_empty() {
        if rem.chars().count() <= cap {
            chunks.push(rem.trim().to_string());
            break;
        }
        let mut split_byte = rem.char_indices().nth(cap).map(|(i, _)| i).unwrap_or(rem.len());
        let slice = &rem[..split_byte];
        if let Some(pos) = slice.rfind('\n').or_else(|| slice.rfind(' ')) {
            if pos >= split_byte / 2 {
                split_byte = pos;
            }
        }
        let head = rem[..split_byte].trim();
        if !head.is_empty() {
            chunks.push(head.to_string());
        }
        rem = rem[split_byte..].trim_start();
    }
    chunks
}

/// Core text command router shared between Telegram and API chat triggers.
pub async fn handle_incoming_text(
    db: &Db,
    settings: &AppSettings,
    gateway: &GatewayState,
    sender_id: &str,
    platform: &str,
    text: &str,
) -> String {
    handle_incoming_text_with_full_context(db, settings, gateway, sender_id, platform, text, None, None, false).await
}

pub async fn handle_incoming_text_with_context(
    db: &Db,
    settings: &AppSettings,
    gateway: &GatewayState,
    sender_id: &str,
    platform: &str,
    text: &str,
    language_hint: Option<&str>,
    is_voice: bool,
) -> String {
    handle_incoming_text_with_full_context(db, settings, gateway, sender_id, platform, text, None, language_hint, is_voice).await
}

pub async fn handle_incoming_text_with_full_context(
    db: &Db,
    settings: &AppSettings,
    gateway: &GatewayState,
    sender_id: &str,
    platform: &str,
    text: &str,
    client_message_id: Option<&str>,
    language_hint: Option<&str>,
    is_voice: bool,
) -> String {
    let clean = text.trim();
    if platform == "telegram" && settings.telegram_allowed_chat_id.trim().is_empty() {
        if let Some(code) = clean.strip_prefix("/pair ").or_else(|| clean.strip_prefix("/pair")) {
            let expected = get_or_init_pairing_code();
            if crate::security::constant_time_secret_matches(code.trim(), expected) {
                if let Ok(conn) = db.open() {
                    let _ = conn.execute(
                        "INSERT INTO system_settings (key, value) VALUES ('paired_telegram_chat_id', ?1)
                         ON CONFLICT(key) DO UPDATE SET value = excluded.value;",
                        params![sender_id.trim()],
                    );
                }
                tracing::info!("Telegram owner paired cleanly via /pair for chat_id={}", sender_id.trim());
                crate::memory::hybrid_sync::maybe_push_debounced(db.clone(), settings.clone());
                return "Paired and ready! What can I help you with?".into();
            }
            tracing::warn!("Telegram /pair attempt failed for chat_id={}", sender_id.trim());
            return "That pairing code didn't match.".into();
        }
    }

    let auth = authorize_owner(db, settings, platform, sender_id);
    if auth != OwnerAuth::Allowed {
        if platform == "telegram" {
            log_unauthorized_telegram(settings, sender_id);
        }
        return owner_auth_denial_message(auth).into();
    }
    if clean.is_empty() {
        return "Hey! What can I help you with?".into();
    }
    let cmd = clean.to_lowercase();
    let sid = get_active_conversation_id(db, platform, sender_id);

    // 1. /start or /help
    if matches!(cmd.as_str(), "/start" | "/help" | "help") {
        let name = profile::get_profile(db).map(|p| p.full_name).unwrap_or_else(|_| "Mohil".into());
        return format!(
            "Hey {}! I'm Meiyon, your personal AI assistant. Talk to me naturally anytime — or use quick shortcuts when you want something direct:\n\n\
            • `/new [title]` — Start a fresh conversation (keeps long-term memory)\n\
            • `/chats` or `/history` — List saved chats & `/open <num>` to restore one\n\
            • `/rename <title>` — Rename the active conversation\n\
            • `/status` — Show active chat, memory counts & live build status\n\
            • `/briefing` — Your daily snapshot & priorities\n\
            • `/emails` — Check Gmail & scan for interview leads\n\
            • `/email 1` or `/reply 1` — Open an email or draft a reply for your go-ahead\n\
            • `/linkedin` — Recruiter messages & session check\n\
            • `/attendance` — College 75% attendance status\n\
            • `/tasks` / `/reminders` / `/memory` — To-dos, reminders & saved memories\n\
            • `/approvals` — Items waiting on your `yes <id>` / `no <id>`\n\n\
            What should we tackle first?",
            name
        );
    }

    // 1b. Persistent Conversation Commands (/new, /chats, /history, /open, /switch, /rename)
    if cmd == "/new" || cmd.starts_with("/new ") {
        let title_hint = clean.get(4..).map(str::trim).filter(|s| !s.is_empty());
        let mm = MemoryManager::new(db.clone());
        return match mm.store.create_conversation("default", title_hint, platform) {
            Ok(c) => {
                set_active_conversation_id(db, platform, sender_id, &c.id);
                crate::memory::hybrid_sync::maybe_push_debounced(db.clone(), settings.clone());
                let short_id: String = c.id.chars().take(8).collect();
                format!(
                    "Started a fresh conversation: *{}* (`{}`).\nYour long-term core & episodic memories across past chats remain active — just send your next message.",
                    c.title, short_id
                )
            }
            Err(e) => format!("Couldn't start a new conversation right now: {}", e),
        };
    }

    if matches!(cmd.as_str(), "/chats" | "/history" | "/conversations") {
        let mm = MemoryManager::new(db.clone());
        let convs = mm.store.list_conversations("default", false, 10);
        if convs.is_empty() {
            return "No saved conversations yet — send any message or `/new` to start one.".into();
        }
        let lines: Vec<String> = convs
            .iter()
            .enumerate()
            .map(|(i, c)| {
                let short_id: String = c.id.chars().take(8).collect();
                let active_tag = if c.id == sid { " [ACTIVE]" } else { "" };
                format!(
                    "{}. *{}*{} (`{}` — {} msgs)",
                    i + 1,
                    c.title,
                    active_tag,
                    short_id,
                    c.message_count
                )
            })
            .collect();
        return format!(
            "Saved conversations (newest first):\n\n{}\n\nUse `/open 1` (or `/open <id>`) to restore one, or `/new` for a fresh thread.",
            lines.join("\n")
        );
    }

    if let Some(target_arg) = cmd
        .strip_prefix("/open ")
        .or_else(|| cmd.strip_prefix("/switch "))
    {
        let raw_tgt = clean.splitn(2, ' ').nth(1).unwrap_or("").trim();
        let target = raw_tgt;
        let _ = target_arg;
        let mm = MemoryManager::new(db.clone());
        let convs = mm.store.list_conversations("default", false, 50);
        let resolved = if let Ok(idx) = target.parse::<usize>() {
            idx.checked_sub(1).and_then(|i| convs.get(i)).cloned()
        } else {
            convs
                .into_iter()
                .find(|c| c.id == target || c.id.starts_with(target))
        };
        return match resolved {
            Some(c) => {
                set_active_conversation_id(db, platform, sender_id, &c.id);
                crate::memory::hybrid_sync::maybe_push_debounced(db.clone(), settings.clone());
                let msgs = mm.store.get_conversation_messages("default", &c.id, 200);
                let tail: Vec<String> = msgs
                    .iter()
                    .rev()
                    .take(4)
                    .rev()
                    .map(|m| {
                        let who = if m.role == "user" { "You" } else { "Meiyon" };
                        let clip: String = m.content.chars().take(160).collect();
                        format!("• *{}:* {}", who, clip)
                    })
                    .collect();
                let preview = if tail.is_empty() {
                    "No messages yet in this chat.".to_string()
                } else {
                    format!("Recent messages:\n{}", tail.join("\n"))
                };
                format!("Switched to *{}* (`{}`).\n\n{}", c.title, &c.id[..c.id.len().min(8)], preview)
            }
            None => "Couldn't find that conversation. Send `/chats` to see numbers & IDs.".into(),
        };
    }

    if cmd.starts_with("/rename ") {
        let new_title = clean.get(8..).map(str::trim).unwrap_or("");
        if new_title.is_empty() {
            return "Usage: `/rename My Project Chat`".into();
        }
        let mm = MemoryManager::new(db.clone());
        return match mm.store.rename_conversation("default", &sid, Some(new_title), None) {
            Ok(Some(c)) => format!("Renamed active conversation to *{}*.", c.title),
            Ok(None) => {
                let _ = mm.store.ensure_conversation("default", &sid, Some(new_title), platform);
                format!("Saved active conversation title as *{}*.", new_title)
            }
            Err(e) => format!("Couldn't rename conversation: {}", e),
        };
    }

    // 2. /agents
    if cmd == "/agents" {
        let st = agents::get_network_status(db);
        let list = st
            .get("agents")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .enumerate()
                    .map(|(i, a)| {
                        format!(
                            "{}. *{}* — {}",
                            i + 1,
                            a.get("name").and_then(|v| v.as_str()).unwrap_or(""),
                            a.get("short_role").and_then(|v| v.as_str()).unwrap_or("")
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .unwrap_or_default();
        return format!("I work with {} specialist teammates behind the scenes who hand tasks off to each other when needed:\n\n{}", st.get("agent_count").and_then(|v| v.as_u64()).unwrap_or(8), list);
    }

    // 3. /briefing
    if cmd == "/briefing" {
        let b = briefing::generate_daily_briefing(db);
        let prio = if b.top_priorities.is_empty() {
            "Nothing urgent sitting on top right now".to_string()
        } else {
            b.top_priorities
                .iter()
                .map(|t| format!("{} ({})", t.title, t.priority))
                .collect::<Vec<_>>()
                .join("\n• ")
        };
        return format!(
            "{}\n\n{}\n\n*Top things on your plate:*\n• {}\n\nOverdue: {} | Waiting for your approval: {}",
            b.greeting, b.executive_summary, prio, b.overdue_items.len(), b.pending_approvals_count
        );
    }

    // 4. HITL quick approve / reject: `yes <id>` or `no <id>` or `/approvals`
    if matches!(cmd.as_str(), "/approvals" | "approvals" | "pending approvals") {
        let pending = audit::list_approvals(db, Some("PENDING"));
        if pending.is_empty() {
            return "All clear — nothing is waiting for your approval right now.".into();
        }
        let lines: Vec<String> = pending
            .iter()
            .take(8)
            .map(|a| {
                format!(
                    "• *{}* ({} risk)\n  Reply `yes {}` to send/run it, or `no {}` to skip.",
                    a.title,
                    a.risk_level.to_lowercase(),
                    &a.id[..a.id.len().min(8)],
                    &a.id[..a.id.len().min(8)]
                )
            })
            .collect();
        return format!("Here's what's waiting on your go-ahead:\n\n{}", lines.join("\n\n"));
    }

    let app_re = Regex::new(r"(?i)^(yes|approve|ok|no|reject|deny)\s+([a-zA-Z0-9\-]{4,36})$").unwrap();
    if let Some(cap) = app_re.captures(clean) {
        let verb = cap.get(1).map(|m| m.as_str().to_lowercase()).unwrap_or_default();
        let target_id = cap.get(2).map(|m| m.as_str()).unwrap_or("");
        let approved = matches!(verb.as_str(), "yes" | "approve" | "ok");
        return match audit::decide_approval(
            db,
            target_id,
            &ApprovalDecision {
                decision: if approved { "APPROVED".into() } else { "REJECTED".into() },
                reason: Some(format!("Via {} command", platform)),
            },
            &settings.autonomy_mode,
        ) {
            Ok(Some(app)) if approved => {
                // Execute downstream approved action cleanly (e.g. gmail_send / linkedin_publish / career apply)
                let payload_val: Value = serde_json::from_str(&app.action_payload).unwrap_or_else(|_| json!({}));
                let tool = payload_val.get("tool_name").and_then(|v| v.as_str()).unwrap_or("");
                let mut exec_note = String::new();
                if tool == "gmail_send" {
                    let to = payload_val.get("recipient").and_then(|v| v.as_str()).unwrap_or("");
                    let subj = payload_val.get("subject").and_then(|v| v.as_str()).unwrap_or("");
                    let body = payload_val.get("reply_body").and_then(|v| v.as_str()).unwrap_or("");
                    let sent = gmail::send_email(db, settings, to, subj, body, true).await;
                    exec_note = format!("\n✉️ Dispatch: `{}` ({})", sent.get("status").and_then(|v| v.as_str()).unwrap_or("SENT"), sent.get("transport").and_then(|v| v.as_str()).unwrap_or("smtp"));
                } else if tool == "linkedin_publish" {
                    let body = payload_val.get("post_content").and_then(|v| v.as_str()).unwrap_or("");
                    let pub_res = linkedin::publish_post(db, settings, body, true).await;
                    exec_note = format!("\n💼 LinkedIn: `{}`", pub_res.get("status").and_then(|v| v.as_str()).unwrap_or("PUBLISHED"));
                }
                format!("✅ *Approved:* {}{}", app.title, exec_note)
            }
            Ok(Some(app)) => format!("🛑 *Rejected & Blocked:* {}", app.title),
            Ok(None) => format!("❌ Approval '{}' not found.", target_id),
            Err(e) => format!("⚠️ Error updating approval: {}", e),
        };
    }

    // 5. Gmail Inbox Shortcut (/emails only — natural text uses warm humanized multi-agent path)
    if cmd == "/emails" {
        let res = gmail::list_unread_emails(db, settings, "", 5, true).await;
        let msgs = communication::list_email_messages(db, 5, "");
        let live_ok = res.get("live_synced").and_then(|v| v.as_bool()).unwrap_or(false);
        let errs: Vec<String> = res
            .get("transport_errors")
            .and_then(|v| v.as_array())
            .map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect())
            .unwrap_or_default();

        if msgs.is_empty() {
            if errs.is_empty() {
                return "Your Gmail inbox is clear — nothing new sitting there right now.".into();
            }
            return "Couldn't reach Gmail right now — you might want to refresh your sign-in credentials.".into();
        }
        let mut lines = vec![if live_ok {
            "Here's what's in your Gmail inbox:".to_string()
        } else {
            "Couldn't sync live Gmail just now, so here's what I saved from earlier:".to_string()
        }];
        let top_msgs: Vec<_> = msgs.iter().take(5).collect();
        let jev_results = futures_util::future::join_all(
            top_msgs
                .iter()
                .map(|em| rag_jev::evaluate_email_with_jev(db, settings, &em.sender, &em.subject, &em.body)),
        )
        .await;
        for (idx, (em, _jev)) in top_msgs.iter().zip(jev_results.iter()).enumerate() {
            let snip: String = em.body.replace(['\r', '\n'], " ").chars().take(110).collect();
            let flag = if em.phishing_risk == "HIGH" {
                " [Warning: likely phishing]"
            } else if em.detected_intent == "INTERVIEW" {
                " [Interview]"
            } else {
                ""
            };
            let short_sender = em.sender.split('<').next().unwrap_or(&em.sender).trim().trim_matches('"');
            lines.push(format!(
                "*{}*. *{}*{}\n   From: {}\n   _{}_",
                idx + 1,
                em.subject,
                flag,
                short_sender,
                snip
            ));
        }
        lines.push("Send `read 1` to open one or `/reply 1` to draft a reply.".into());
        return lines.join("\n\n");
    }

    if let Some(rest) = cmd
        .strip_prefix("/email ")
        .or_else(|| cmd.strip_prefix("read email "))
        .or_else(|| cmd.strip_prefix("read "))
    {
        return match gmail::read_email(db, settings, rest.trim()).await {
            Ok(em) => {
                let body_clip: String = em.body.chars().take(1200).collect();
                let warn = if em.phishing_risk == "HIGH" {
                    "\n⚠️ Heads up: this looks suspicious — avoid clicking links or sending info."
                } else {
                    ""
                };
                format!("*{}*\nFrom: {}{}\n\n{}", em.subject, em.sender, warn, body_clip)
            }
            Err(e) => format!("Couldn't find that email ({}).", e),
        };
    }

    if let Some(rest) = cmd.strip_prefix("/reply ") {
        let mut parts = rest.trim().splitn(2, ' ');
        let id = parts.next().unwrap_or("1");
        let custom = parts.next().map(str::trim).filter(|s| !s.is_empty());
        return match gmail::read_email(db, settings, id).await {
            Ok(em) => match communication::request_email_reply_approval(db, &em.id, custom, &settings.autonomy_mode) {
                Ok(v) => {
                    let aid = v.get("approval_id").and_then(|x| x.as_str()).unwrap_or("");
                    let preview = v.get("reply_preview").and_then(|x| x.as_str()).unwrap_or("");
                    format!(
                        "I've drafted this reply to {}:\n\n{}\n\nJust reply `yes {}` when you want me to send it, or `no {}` to cancel.",
                        em.sender, preview, &aid[..aid.len().min(8)], &aid[..aid.len().min(8)]
                    )
                }
                Err(e) => format!("Ran into a problem staging that reply: {}", e),
            },
            Err(e) => format!("Couldn't find email #{} ({}).", id, e),
        };
    }

    // 6. /linkedin
    if cmd == "/linkedin" {
        let li = linkedin::list_recent_messages(db, settings, 5).await;
        let arr = li.get("interactions").and_then(|v| v.as_array()).cloned().unwrap_or_default();
        let auth_status = li.get("auth_status").and_then(|v| v.as_str()).unwrap_or("UNKNOWN");

        if arr.is_empty() {
            if auth_status == "AUTH_REQUIRED" {
                return "My LinkedIn session expired — refresh your login cookie when you get a chance and I'll check again.".into();
            }
            return "All quiet on LinkedIn right now — no new recruiter messages.".into();
        }
        let lines: Vec<String> = arr
            .iter()
            .enumerate()
            .map(|(i, x)| {
                format!(
                    "*{}*. *{}* — {}, {}\n   _{}_",
                    i + 1,
                    x.get("sender_name").and_then(|v| v.as_str()).unwrap_or(""),
                    x.get("sender_title").and_then(|v| v.as_str()).unwrap_or(""),
                    x.get("company").and_then(|v| v.as_str()).unwrap_or(""),
                    x.get("content").and_then(|v| v.as_str()).unwrap_or("").chars().take(140).collect::<String>()
                )
            })
            .collect();
        let note = if auth_status == "AUTH_REQUIRED" {
            "\n\n(Note: live LinkedIn session expired, so this is from your saved inbox.)"
        } else {
            ""
        };
        return format!("Here's your LinkedIn inbox:{}\n\n{}", note, lines.join("\n\n"));
    }

    // 7. /attendance, /tasks, /reminders, /memory
    if cmd == "/attendance" {
        let s = academic::get_attendance_summary(db);
        let subs: Vec<String> = s
            .subjects
            .iter()
            .map(|x| format!("• *{}*: {:.1}% ({}/{})", x.subject, x.percentage, x.attended, x.total_classes))
            .collect();
        return format!(
            "You're at *{:.1}%* attendance overall ({}):\n\n{}",
            s.overall_percentage,
            if s.is_safe { "comfortably above 75%" } else { "below 75% — let's keep an eye on this" },
            subs.join("\n")
        );
    }
    if cmd == "/tasks" {
        let t = tasks::list_tasks(db, None, 10);
        if t.is_empty() {
            return "Your task list is completely clear right now.".into();
        }
        let lines: Vec<String> = t.iter().map(|x| format!("• {} ({} — {})", x.title, x.priority, x.status)).collect();
        return format!("Here's what's on your task list ({}):\n\n{}", lines.len(), lines.join("\n"));
    }
    if matches!(cmd.as_str(), "/reminders" | "/memory") {
        return learning::build_one_by_one_reminder_and_memory_list(db);
    }
    if cmd == "/status" {
        let hyb = crate::memory::hybrid_sync::get_hybrid_status(db, settings);
        let counts = &hyb["local_counts"];
        let mm = MemoryManager::new(db.clone());
        let convs = mm.store.list_conversations("default", false, 200);
        let active_title = mm
            .store
            .get_conversation("default", &sid)
            .ok()
            .flatten()
            .map(|c| format!("{} ({})", c.title, &c.id[..c.id.len().min(8)]))
            .unwrap_or_else(|| sid.clone());
        let primary_fast = if !settings.gemini_api_key.trim().is_empty() {
            "gemini-3.1-flash-lite -> nemotron-3.5-lightning"
        } else {
            "nemotron-3.5-lightning -> nano-omni"
        };
        return format!(
            "Meiyon v{} (crate {} | meiyon-ai-v2)\nAgents: 8 | Skills: 18 | Channel: Telegram\nActive chat: {}\nSaved chats: {}\nFast route: {}\nMemory: {} core, {} episodic, {} summaries\nHybrid Supabase (AES-256-GCM): {}\nGoogle Drive: {} ({})",
            settings.app_version,
            env!("CARGO_PKG_VERSION"),
            active_title,
            convs.len(),
            primary_fast,
            counts["core"].as_i64().unwrap_or(0),
            counts["episodic"].as_i64().unwrap_or(0),
            counts["summaries"].as_i64().unwrap_or(0),
            if hyb["supabase_configured"].as_bool().unwrap_or(false) { "ready" } else { "unconfigured" },
            if hyb["google_drive_folder_configured"].as_bool().unwrap_or(false) { "connected" } else { "unconfigured" },
            hyb["google_drive_mode"].as_str().unwrap_or("unconfigured"),
        );
    }

    // 8. Multi-agent collaborative execution for general / complex instructions
    let res = agents::run_collaborative_agent_with_user_and_language(
        db,
        settings,
        gateway,
        "default",
        clean,
        platform,
        &sid,
        client_message_id,
        language_hint,
        is_voice,
    )
    .await;
    res.get("reply")
        .and_then(|v| v.as_str())
        .unwrap_or("Done.")
        .to_string()
}

pub async fn send_telegram_chat_action(client: &Client, settings: &AppSettings, chat_id: &str) {
    if settings.telegram_bot_token.trim().is_empty() {
        return;
    }
    let url = format!("https://api.telegram.org/bot{}/sendChatAction", settings.telegram_bot_token.trim());
    let _ = client.post(url).json(&json!({"chat_id": chat_id, "action": "typing"})).send().await;
}

fn safe_reqwest_err(e: reqwest::Error) -> String {
    use std::error::Error as _;
    let clean = e.without_url();
    let mut parts = vec![clean.to_string()];
    let mut cur = clean.source();
    while let Some(src) = cur {
        parts.push(src.to_string());
        cur = src.source();
    }
    let joined = parts.join(" -> ");
    static BOT_RE: OnceLock<Regex> = OnceLock::new();
    BOT_RE
        .get_or_init(|| Regex::new(r"bot\d+:[A-Za-z0-9_-]+").unwrap())
        .replace_all(&joined, "bot[REDACTED]")
        .into_owned()
}

fn is_safe_telegram_markdown(text: &str) -> bool {
    let stars = text.chars().filter(|&c| c == '*').count();
    let ticks = text.chars().filter(|&c| c == '`').count();
    let under = text.chars().filter(|&c| c == '_').count();
    stars % 2 == 0 && ticks % 2 == 0 && under % 2 == 0 && !text.contains("http")
}

pub async fn send_telegram_message(client: &Client, settings: &AppSettings, chat_id: &str, text: &str) -> bool {
    if settings.telegram_bot_token.trim().is_empty() {
        return false;
    }
    let chunks = chunk_telegram_message(text, 3900);
    if chunks.is_empty() {
        return false;
    }
    let url = format!("https://api.telegram.org/bot{}/sendMessage", settings.telegram_bot_token.trim());
    let mut all_ok = true;
    for chunk in chunks {
        // Skip legacy Markdown on unbalanced markers or URLs/snake_case to avoid HTTP 400 double-RTT stalls
        let payload = if is_safe_telegram_markdown(&chunk) {
            json!({"chat_id": chat_id, "text": chunk, "parse_mode": "Markdown"})
        } else {
            json!({"chat_id": chat_id, "text": chunk})
        };
        let mut sent = false;
        match client.post(&url).json(&payload).send().await {
            Ok(resp) if resp.status().is_success() => {
                sent = true;
            }
            Ok(resp) if resp.status().as_u16() == 400 && payload.get("parse_mode").is_some() => {
                if let Ok(retry) = client.post(&url).json(&json!({"chat_id": chat_id, "text": chunk})).send().await {
                    if retry.status().is_success() {
                        sent = true;
                    } else {
                        let code = retry.status().as_u16();
                        let body = retry.text().await.unwrap_or_default();
                        tracing::warn!("Telegram sendMessage fallback HTTP {}: {}", code, body);
                    }
                }
            }
            Ok(resp) => {
                let code = resp.status().as_u16();
                let body = resp.text().await.unwrap_or_default();
                tracing::warn!("Telegram sendMessage HTTP {}: {}", code, body);
            }
            Err(e) => {
                tracing::warn!("Telegram sendMessage network error: {}", safe_reqwest_err(e));
            }
        }
        if !sent {
            all_ok = false;
        }
    }
    all_ok
}

async fn download_telegram_file(client: &Client, settings: &AppSettings, file_id: &str) -> Option<(Vec<u8>, String)> {
    let tok = settings.telegram_bot_token.trim();
    if tok.is_empty() {
        return None;
    }
    let meta: Value = client
        .get(format!("https://api.telegram.org/bot{}/getFile?file_id={}", tok, file_id))
        .send()
        .await
        .ok()?
        .json()
        .await
        .ok()?;
    let file_path = meta.pointer("/result/file_path").and_then(|v| v.as_str())?.to_string();
    let bytes = client
        .get(format!("https://api.telegram.org/file/bot{}/{}", tok, file_path))
        .send()
        .await
        .ok()?
        .bytes()
        .await
        .ok()?;
    Some((bytes.to_vec(), file_path))
}

pub async fn handle_telegram_message_payload(
    client: &Client,
    db: &Db,
    settings: &AppSettings,
    gateway: &GatewayState,
    msg: &Value,
) -> Option<String> {
    let chat_id = msg
        .pointer("/chat/id")
        .and_then(|v| {
            v.as_i64()
                .map(|n| n.to_string())
                .or_else(|| v.as_str().map(str::to_string))
        })?;
    let msg_cmid = msg
        .get("message_id")
        .and_then(|v| v.as_i64())
        .map(|n| format!("tg_{}_{}", chat_id, n));
    let raw_text = msg.get("text").and_then(|v| v.as_str()).unwrap_or("");
    let is_pair_cmd = raw_text.trim().to_lowercase().starts_with("/pair");
    if !is_pair_cmd {
        let auth = authorize_owner(db, settings, "telegram", &chat_id);
        if auth != OwnerAuth::Allowed {
            log_unauthorized_telegram(settings, &chat_id);
            let reply = owner_auth_denial_message(auth).to_string();
            send_telegram_message(client, settings, &chat_id, &reply).await;
            return Some(reply);
        }
    }

    let caption = msg.get("caption").and_then(|v| v.as_str()).unwrap_or("").trim();

    let voice_obj = msg
        .get("voice")
        .or_else(|| msg.get("audio"))
        .or_else(|| msg.get("video_note"))
        .or_else(|| {
            let doc = msg.get("document")?;
            let mime = doc.get("mime_type").and_then(|v| v.as_str())?;
            mime.starts_with("audio/").then_some(doc)
        });

    if let Some(voice) = voice_obj {
        if let Some(fid) = voice.get("file_id").and_then(|v| v.as_str()) {
            let (_, dl_opt) = tokio::join!(
                send_telegram_chat_action(client, settings, &chat_id),
                download_telegram_file(client, settings, fid)
            );
            if let Some((bytes, fpath)) = dl_opt {
                let mime = voice.get("mime_type").and_then(|v| v.as_str());
                let asr = multimodal::transcribe_audio(db, settings, &bytes, mime, Some(&fpath), None).await;
                let st_str = asr.get("status").and_then(|v| v.as_str()).unwrap_or("ERROR");
                let reply = if st_str == "SUCCESS" {
                    let transcript = asr.get("transcript").and_then(|v| v.as_str()).unwrap_or("");
                    let det_lang = asr.get("detected_language").and_then(|v| v.as_str());
                    let lang_name = asr.get("language_name").and_then(|v| v.as_str()).unwrap_or("English");
                    let is_eng = asr.get("is_english").and_then(|v| v.as_bool()).unwrap_or(true);
                    let combined = if caption.is_empty() {
                        transcript.to_string()
                    } else {
                        format!("{} {}", transcript, caption)
                    };
                    let agent_reply = handle_incoming_text_with_full_context(
                        db,
                        settings,
                        gateway,
                        &chat_id,
                        "telegram",
                        &combined,
                        msg_cmid.as_deref(),
                        det_lang,
                        true,
                    )
                    .await;
                    if is_eng {
                        agent_reply
                    } else {
                        format!("({}: \"{}\")\n\n{}", lang_name, transcript, agent_reply)
                    }
                } else if st_str == "NO_SPEECH" {
                    "Didn't catch clear words in that voice note — mind sending it once more?".into()
                } else {
                    asr.get("error").and_then(|v| v.as_str()).unwrap_or("Couldn't transcribe that voice note right now.").to_string()
                };
                send_telegram_message(client, settings, &chat_id, &reply).await;
                return Some(reply);
            }
        }
    }

    let photo_fid = msg
        .get("photo")
        .and_then(|v| v.as_array())
        .and_then(|arr| arr.last())
        .and_then(|p| p.get("file_id"))
        .and_then(|v| v.as_str())
        .or_else(|| {
            let doc = msg.get("document")?;
            let mime = doc.get("mime_type").and_then(|v| v.as_str())?;
            mime.starts_with("image/").then(|| doc.get("file_id").and_then(|v| v.as_str())).flatten()
        });

    if let Some(fid) = photo_fid {
        let (_, dl_opt) = tokio::join!(
            send_telegram_chat_action(client, settings, &chat_id),
            download_telegram_file(client, settings, fid)
        );
        if let Some((bytes, fpath)) = dl_opt {
            let ext = std::path::Path::new(&fpath).extension().and_then(|s| s.to_str());
            let vis = multimodal::recognize_image(
                db,
                Some(gateway),
                settings,
                &bytes,
                if caption.is_empty() { "Look at this image and tell me naturally what's in it and any key text/details." } else { caption },
                ext,
            )
            .await;
            let reply = vis.get("analysis").and_then(|v| v.as_str()).unwrap_or("Couldn't read that image clearly — want to try another angle?").to_string();
            // Persist image attachment reference & analysis into the SAME active conversation.
            let sid = get_active_conversation_id(db, "telegram", &chat_id);
            let mm = MemoryManager::new(db.clone());
            let img_note = if caption.is_empty() {
                format!("[Image attachment: {}]", fpath)
            } else {
                format!("[Image attachment: {}] {}", fpath, caption)
            };
            let _ = mm.store.append_session_message_checked("default", &sid, "user", &img_note, msg_cmid.as_deref(), "completed");
            let reply_cmid = msg_cmid.as_ref().map(|c| format!("{}:reply", c));
            let _ = mm.store.append_session_message_checked("default", &sid, "assistant", &reply, reply_cmid.as_deref(), "completed");
            send_telegram_message(client, settings, &chat_id, &reply).await;
            return Some(reply);
        }
    }

    if let Some(text) = msg.get("text").and_then(|v| v.as_str()) {
        let code_switch = crate::services::conversation::detect_code_switched_hint(text);
        let (_, reply) = tokio::join!(
            send_telegram_chat_action(client, settings, &chat_id),
            handle_incoming_text_with_full_context(
                db,
                settings,
                gateway,
                &chat_id,
                "telegram",
                text,
                msg_cmid.as_deref(),
                code_switch,
                false,
            )
        );
        send_telegram_message(client, settings, &chat_id, &reply).await;
        return Some(reply);
    }
    None
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Telegram409Action {
    ClearWebhook,
    BackoffRetry(u64),
}

/// Extracts the Telegram API `description` field from an error JSON payload safely.
pub fn parse_telegram_error_description(body: &str) -> String {
    if let Ok(v) = serde_json::from_str::<Value>(body) {
        if let Some(desc) = v.get("description").and_then(|d| d.as_str()) {
            let trimmed = desc.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
    }
    let fallback = body.trim();
    if fallback.is_empty() {
        "Conflict".to_string()
    } else {
        fallback.chars().take(180).collect()
    }
}

/// Decides whether a Telegram `409 Conflict` is due to an active webhook or another poller.
pub fn classify_telegram_409(
    description: &str,
    webhook_secret_configured: bool,
    conflict_streak: u32,
) -> Telegram409Action {
    if !webhook_secret_configured && description.to_lowercase().contains("webhook") {
        return Telegram409Action::ClearWebhook;
    }
    let shift = conflict_streak.saturating_sub(1).min(4);
    let wait_secs = (6u64 << shift).min(60);
    Telegram409Action::BackoffRetry(wait_secs)
}

async fn clear_telegram_webhook_once(client: &Client, bot_token: &str) -> bool {
    let url = format!(
        "https://api.telegram.org/bot{}/deleteWebhook?drop_pending_updates=false",
        bot_token.trim()
    );
    match client.get(&url).send().await {
        Ok(resp) if resp.status().is_success() => true,
        Ok(resp) => {
            tracing::warn!(
                "Telegram deleteWebhook returned HTTP {}",
                resp.status().as_u16()
            );
            false
        }
        Err(e) => {
            tracing::warn!("Telegram deleteWebhook network error: {}", safe_reqwest_err(e));
            false
        }
    }
}

pub async fn run_continuous_telegram_poller(
    db: Db,
    settings: std::sync::Arc<std::sync::RwLock<AppSettings>>,
    gateway: std::sync::Arc<GatewayState>,
) {
    let client = Client::builder()
        .timeout(Duration::from_secs(32))
        .connect_timeout(Duration::from_secs(8))
        .pool_idle_timeout(Duration::from_secs(90))
        .tcp_nodelay(true)
        .build()
        .unwrap_or_default();
    let mut logged_active = false;
    let mut conflict_streak: u32 = 0;
    let mut cleared_webhook_once = false;
    loop {
        let cfg = settings.read().unwrap().clone();
        if !cfg.telegram_enabled || cfg.telegram_bot_token.trim().is_empty() {
            if logged_active {
                tracing::info!("Telegram poller paused (disabled or missing TELEGRAM_BOT_TOKEN).");
                logged_active = false;
            }
            conflict_streak = 0;
            tokio::time::sleep(Duration::from_secs(5)).await;
            continue;
        }
        if !logged_active {
            tracing::info!(
                "Telegram long-poller active (owner allowlist configured: {}).",
                !cfg.telegram_allowed_chat_id.trim().is_empty()
            );
            logged_active = true;
        }
        let offset = LAST_TG_OFFSET.load(Ordering::Relaxed);
        let url = format!(
            "https://api.telegram.org/bot{}/getUpdates?offset={}&timeout=25",
            cfg.telegram_bot_token.trim(),
            offset
        );
        match client.get(&url).send().await {
            Ok(resp) if resp.status().as_u16() == 409 => {
                let body = resp.text().await.unwrap_or_default();
                let desc = parse_telegram_error_description(&body);
                let webhook_secret_set = !cfg.telegram_webhook_secret.trim().is_empty();
                let next_streak = conflict_streak.saturating_add(1);
                let action = classify_telegram_409(&desc, webhook_secret_set, next_streak);
                if action == Telegram409Action::ClearWebhook && !cleared_webhook_once {
                    cleared_webhook_once = true;
                    tracing::warn!(
                        "Telegram getUpdates 409 Conflict ({}); clearing stale webhook once.",
                        desc
                    );
                    let _ = clear_telegram_webhook_once(&client, &cfg.telegram_bot_token).await;
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    continue;
                }
                conflict_streak = next_streak;
                let wait_secs = match action {
                    Telegram409Action::BackoffRetry(s) => s,
                    Telegram409Action::ClearWebhook => 12,
                };
                if conflict_streak == 1 || conflict_streak % 5 == 0 {
                    tracing::warn!(
                        "Telegram getUpdates 409 Conflict ({}) — another instance (e.g., HF Space or overlapping rollout) is polling this token; retrying in {}s (streak={}).",
                        desc,
                        wait_secs,
                        conflict_streak
                    );
                }
                tokio::time::sleep(Duration::from_secs(wait_secs)).await;
            }
            Ok(resp) if resp.status().is_success() => {
                conflict_streak = 0;
                cleared_webhook_once = false;
                if let Ok(data) = resp.json::<Value>().await {
                    if let Some(updates) = data.get("result").and_then(|v| v.as_array()) {
                        for upd in updates {
                            let uid = upd.get("update_id").and_then(|v| v.as_i64()).unwrap_or(0);
                            LAST_TG_OFFSET.fetch_max(uid + 1, Ordering::Relaxed);
                            if let Some(msg) = upd.get("message").cloned() {
                                let c2 = client.clone();
                                let db2 = db.clone();
                                let cfg2 = cfg.clone();
                                let gw2 = gateway.clone();
                                tokio::spawn(async move {
                                    let _ = handle_telegram_message_payload(&c2, &db2, &cfg2, &gw2, &msg).await;
                                });
                            }
                        }
                    }
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            Ok(resp) => {
                conflict_streak = 0;
                let code = resp.status().as_u16();
                let body = resp.text().await.unwrap_or_default();
                tracing::warn!("Telegram getUpdates returned HTTP {}: {}", code, body);
                tokio::time::sleep(Duration::from_secs(3)).await;
            }
            Err(e) => {
                conflict_streak = 0;
                tracing::warn!("Telegram getUpdates network error: {}", safe_reqwest_err(e));
                tokio::time::sleep(Duration::from_secs(3)).await;
            }
        }
    }
}
