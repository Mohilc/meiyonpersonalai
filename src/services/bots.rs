//! Telegram Long-Poller & Twilio WhatsApp Messaging Bot Engine (Pure Rust).

use crate::config::AppSettings;
use crate::db::Db;
use crate::gateway::GatewayState;
use crate::mcp::{gmail, linkedin};
use crate::models::ApprovalDecision;
use crate::services::{
    academic, agents, audit, briefing, communication, learning, multimodal, profile, rag_jev,
    tasks,
};
use regex::Regex;
use reqwest::Client;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Duration;

static LAST_TG_OFFSET: AtomicI64 = AtomicI64::new(0);

fn digits_only(s: &str) -> String {
    s.chars().filter(|c| c.is_ascii_digit()).collect()
}

pub fn is_authorized_sender(settings: &AppSettings, sender_id: &str, platform: &str) -> bool {
    if platform == "telegram" {
        let allowed = settings.telegram_allowed_chat_id.trim();
        if allowed.is_empty() {
            return settings.telegram_allow_open_dm;
        }
        let sid = sender_id.trim();
        return !sid.is_empty()
            && allowed
                .split(',')
                .any(|entry| !entry.trim().is_empty() && entry.trim() == sid);
    }
    if platform == "whatsapp" {
        let allowed = settings.whatsapp_allowed_number.trim();
        if allowed.is_empty() {
            return settings.telegram_allow_open_dm;
        }
        let s_digits = digits_only(sender_id);
        let a_digits = digits_only(allowed);
        if s_digits.len() < 10 || a_digits.len() < 10 {
            return false;
        }
        let s_tail: String = s_digits.chars().rev().take(10).collect();
        let a_tail: String = a_digits.chars().rev().take(10).collect();
        return s_digits == a_digits || s_tail == a_tail;
    }
    true
}

/// Core text command router shared between Telegram, WhatsApp, and API chat triggers.
pub async fn handle_incoming_text(
    db: &Db,
    settings: &AppSettings,
    gateway: &GatewayState,
    sender_id: &str,
    platform: &str,
    text: &str,
) -> String {
    if !is_authorized_sender(settings, sender_id, platform) {
        if platform == "telegram" && settings.telegram_allowed_chat_id.trim().is_empty() {
            return format!(
                "🔒 Bot Pairing Required: No owner chat ID configured yet. Add `TELEGRAM_ALLOWED_CHAT_ID={}` to .env (or Control Center) to authorize this chat.",
                sender_id.trim()
            );
        }
        return "🔒 Unauthorized: This Personal AI Manager is strictly locked to its executive owner.".into();
    }
    let clean = text.trim();
    if clean.is_empty() {
        return "Send a command or natural-language request (type `/help` for quick commands).".into();
    }
    let cmd = clean.to_lowercase();
    let sid = format!("{}_{}", platform, sender_id);

    // 1. /start or /help
    if matches!(cmd.as_str(), "/start" | "/help" | "help") {
        let name = profile::get_profile(db).map(|p| p.full_name).unwrap_or_else(|_| "Mohil".into());
        return format!(
            "🤖 *Meiyon Pure-Rust Executive AI & RPA*\nWelcome back, {}!\n\n\
            *Quick Commands:*\n\
            • `/briefing` — Daily Executive Briefing\n\
            • `/emails` — Live Gmail MCP Inbox (Zapier/OAuth/IMAP)\n\
            • `/email 1` / `/reply 1` — Read email or stage HITL reply\n\
            • `/linkedin` — LinkedIn interactions & profile\n\
            • `/attendance` — College 75% attendance check\n\
            • `/tasks` / `/reminders` — Commitments & IST alarms\n\
            • `/approvals` — Pending HITL approvals (`yes <id>` / `no <id>`)\n\
            • `/agents` — 8-Agent Collaborative Network status\n\
            • Or send any natural-language task (e.g. *\"find AI/ML fresher jobs & check placement emails\"*).",
            name
        );
    }

    // 2. /agents
    if matches!(cmd.as_str(), "/agents" | "agents" | "how many agents") {
        let st = agents::get_network_status(db);
        let list = st
            .get("agents")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .enumerate()
                    .map(|(i, a)| {
                        format!(
                            "{}. *{}* (`{}`) — {}",
                            i + 1,
                            a.get("name").and_then(|v| v.as_str()).unwrap_or(""),
                            a.get("id").and_then(|v| v.as_str()).unwrap_or(""),
                            a.get("short_role").and_then(|v| v.as_str()).unwrap_or("")
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .unwrap_or_default();
        return format!("🕸️ *Meiyon 8-Agent Collaborative Network*\n\n{}", list);
    }

    // 3. /briefing
    if matches!(cmd.as_str(), "/briefing" | "briefing" | "daily briefing") {
        let b = briefing::generate_daily_briefing(db);
        let prio = if b.top_priorities.is_empty() {
            "No urgent pending priorities".to_string()
        } else {
            b.top_priorities
                .iter()
                .map(|t| format!("{} [{}]", t.title, t.priority))
                .collect::<Vec<_>>()
                .join("\n• ")
        };
        return format!(
            "📊 *DAILY EXECUTIVE BRIEFING*\n_{}_\n\n🎯 *Top Priorities:*\n• {}\n\n🔴 Overdue: {} | Pending Approvals: {}\n\n💡 {}",
            b.greeting, prio, b.overdue_items.len(), b.pending_approvals_count, b.executive_summary
        );
    }

    // 4. HITL quick approve / reject: `yes <id>` or `no <id>` or `/approvals`
    if matches!(cmd.as_str(), "/approvals" | "approvals" | "pending approvals") {
        let pending = audit::list_approvals(db, Some("PENDING"));
        if pending.is_empty() {
            return "✅ Zero pending HITL approvals right now.".into();
        }
        let lines: Vec<String> = pending
            .iter()
            .take(8)
            .map(|a| {
                format!(
                    "• `{}` [{}] *{}*\n  Reply `yes {}` to approve or `no {}` to reject.",
                    &a.id[..a.id.len().min(8)],
                    a.risk_level,
                    a.title,
                    &a.id[..a.id.len().min(8)],
                    &a.id[..a.id.len().min(8)]
                )
            })
            .collect();
        return format!("🔐 *Pending Human Approvals:*\n\n{}", lines.join("\n"));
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

    // 5. Gmail Inbox Commands
    if matches!(
        cmd.as_str(),
        "/emails" | "emails" | "check emails" | "check my emails" | "check gmail" | "inbox" | "check inbox" | "my inbox"
    ) {
        let res = gmail::list_unread_emails(db, settings, "", 5, true).await;
        let msgs = communication::list_email_messages(db, 5, "");
        let source = res.get("source").and_then(|v| v.as_str()).unwrap_or("sqlite_cache");
        let live_ok = res.get("live_synced").and_then(|v| v.as_bool()).unwrap_or(false);
        let errs: Vec<String> = res
            .get("transport_errors")
            .and_then(|v| v.as_array())
            .map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect())
            .unwrap_or_default();

        if msgs.is_empty() {
            if errs.is_empty() {
                return format!("📬 *Gmail MCP:* Inbox is clean! (Source: `{}`)", source);
            }
            return format!(
                "⚠️ *Gmail Sync Notice* (`{}`):\nNo emails loaded. Transport issues:\n- {}",
                source,
                errs.join("\n- ")
            );
        }
        let mut lines = vec![format!(
            "📬 *GMAIL INBOX* (`{}`{}):",
            source,
            if live_ok { " • LIVE" } else { " • CACHED" }
        )];
        if !live_ok && !errs.is_empty() {
            lines.push(format!("⚠️ *Sync Warning:* {}", errs.join(" | ")));
        }
        for (idx, em) in msgs.iter().enumerate() {
            let jev = rag_jev::evaluate_email_with_jev(db, settings, &em.sender, &em.subject, &em.body).await;
            let snip: String = em.body.replace(['\r', '\n'], " ").chars().take(100).collect();
            lines.push(format!(
                "*{}*. From `{}`\n   *Subject:* {}\n   *Risk:* `{}` ({}) | *JEV:* `{}`\n   _{}_\n   👉 `/email {}` | `/reply {}`",
                idx + 1,
                em.sender,
                em.subject,
                em.phishing_risk,
                em.detected_intent,
                jev.get("jev_verdict").and_then(|v| v.as_str()).unwrap_or("OK"),
                snip,
                idx + 1,
                idx + 1
            ));
        }
        return lines.join("\n\n");
    }

    if let Some(rest) = cmd.strip_prefix("/email ").or_else(|| cmd.strip_prefix("read email ")) {
        return match gmail::read_email(db, settings, rest.trim()).await {
            Ok(em) => {
                let body_clip: String = em.body.chars().take(1200).collect();
                format!(
                    "📧 *{}*\n*From:* `{}`\n*Risk:* `{}` | *Intent:* `{}`\n\n{}",
                    em.subject, em.sender, em.phishing_risk, em.detected_intent, body_clip
                )
            }
            Err(e) => format!("❌ {}", e),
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
                        "📝 *HITL Draft Staged for {}*\n\n{}\n\nReply `yes {}` to send or `no {}` to cancel.",
                        em.sender, preview, &aid[..aid.len().min(8)], &aid[..aid.len().min(8)]
                    )
                }
                Err(e) => format!("⚠️ {}", e),
            },
            Err(e) => format!("❌ {}", e),
        };
    }

    // 6. /linkedin
    if matches!(cmd.as_str(), "/linkedin" | "linkedin" | "check linkedin") {
        let li = linkedin::list_recent_messages(db, settings, 5).await;
        let arr = li.get("interactions").and_then(|v| v.as_array()).cloned().unwrap_or_default();
        let source = li.get("source").and_then(|v| v.as_str()).unwrap_or("sqlite");
        let auth_status = li.get("auth_status").and_then(|v| v.as_str()).unwrap_or("UNKNOWN");
        let errs: Vec<String> = li
            .get("transport_errors")
            .and_then(|v| v.as_array())
            .map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect())
            .unwrap_or_default();

        if arr.is_empty() {
            if auth_status == "AUTH_REQUIRED" {
                return format!(
                    "🔐 *LinkedIn Auth Required* (`{}`):\nYour LinkedIn `li_at` cookie or Zapier session is expired/invalid.\nUpdate `LINKEDIN_LI_AT_COOKIE` or `ZAPIER_LINKEDIN_MCP_URL` in Control Center -> Gmail & LinkedIn.\nDetails: {}",
                    source,
                    errs.join(" | ")
                );
            }
            return "💼 *LinkedIn MCP*: No new recruiter interactions right now.".into();
        }
        let lines: Vec<String> = arr
            .iter()
            .enumerate()
            .map(|(i, x)| {
                format!(
                    "*{}*. [{}] *{}* ({} @ {})\n   _{}_",
                    i + 1,
                    x.get("interaction_type").and_then(|v| v.as_str()).unwrap_or("MSG"),
                    x.get("sender_name").and_then(|v| v.as_str()).unwrap_or(""),
                    x.get("sender_title").and_then(|v| v.as_str()).unwrap_or(""),
                    x.get("company").and_then(|v| v.as_str()).unwrap_or(""),
                    x.get("content").and_then(|v| v.as_str()).unwrap_or("").chars().take(140).collect::<String>()
                )
            })
            .collect();
        let banner = if auth_status == "AUTH_REQUIRED" {
            format!(
                "\n🔐 *Re-Auth Needed:* LinkedIn live session expired ({}). Refresh `LINKEDIN_LI_AT_COOKIE` / Zapier in Control Center.\n",
                errs.join(" | ")
            )
        } else {
            String::new()
        };
        return format!(
            "💼 *LINKEDIN INBOX* (`{}` • `{}`){}\n\n{}",
            source,
            auth_status,
            banner,
            lines.join("\n\n")
        );
    }

    // 7. /attendance, /tasks, /reminders, /memory
    if matches!(cmd.as_str(), "/attendance" | "attendance") {
        let s = academic::get_attendance_summary(db);
        let subs: Vec<String> = s
            .subjects
            .iter()
            .map(|x| format!("• *{}*: {:.1}% ({}/{})", x.subject, x.percentage, x.attended, x.total_classes))
            .collect();
        return format!(
            "🎓 *Attendance Summary*: {:.1}% ({})\n{}",
            s.overall_percentage,
            if s.is_safe { "🟢 Safe" } else { "🔴 Alert <75%" },
            subs.join("\n")
        );
    }
    if matches!(cmd.as_str(), "/tasks" | "tasks") {
        let t = tasks::list_tasks(db, None, 10);
        if t.is_empty() {
            return "✅ No active tasks in queue.".into();
        }
        let lines: Vec<String> = t.iter().map(|x| format!("• [{} | {}] {}", x.priority, x.status, x.title)).collect();
        return format!("📋 *Tasks ({})*\n{}", lines.len(), lines.join("\n"));
    }
    if matches!(cmd.as_str(), "/reminders" | "reminders" | "/memory" | "memories") {
        return learning::build_one_by_one_reminder_and_memory_list(db);
    }

    // 8. Multi-agent collaborative execution for general / complex instructions
    let res = agents::run_collaborative_agent(db, settings, gateway, clean, platform, &sid).await;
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

pub async fn send_telegram_message(client: &Client, settings: &AppSettings, chat_id: &str, text: &str) -> bool {
    if settings.telegram_bot_token.trim().is_empty() {
        return false;
    }
    let url = format!("https://api.telegram.org/bot{}/sendMessage", settings.telegram_bot_token.trim());
    if let Ok(resp) = client
        .post(&url)
        .json(&json!({"chat_id": chat_id, "text": text, "parse_mode": "Markdown"}))
        .send()
        .await
    {
        if resp.status().is_success() {
            return true;
        }
        if resp.status().as_u16() == 400 {
            if let Ok(retry) = client.post(&url).json(&json!({"chat_id": chat_id, "text": text})).send().await {
                return retry.status().is_success();
            }
        }
    }
    false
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
    let caption = msg.get("caption").and_then(|v| v.as_str()).unwrap_or("").trim();

    if let Some(voice) = msg.get("voice").or_else(|| msg.get("audio")) {
        send_telegram_chat_action(client, settings, &chat_id).await;
        if let Some(fid) = voice.get("file_id").and_then(|v| v.as_str()) {
            if let Some((bytes, fpath)) = download_telegram_file(client, settings, fid).await {
                let mime = voice.get("mime_type").and_then(|v| v.as_str());
                let asr = multimodal::transcribe_audio(db, settings, &bytes, mime, Some(&fpath), None).await;
                let reply = if asr.get("status").and_then(|v| v.as_str()) == Some("SUCCESS") {
                    let transcript = asr.get("transcript").and_then(|v| v.as_str()).unwrap_or("");
                    let combined = if caption.is_empty() {
                        transcript.to_string()
                    } else {
                        format!("{} {}", transcript, caption)
                    };
                    let agent_reply = handle_incoming_text(db, settings, gateway, &chat_id, "telegram", &combined).await;
                    format!("🎤 *Heard:* \"{}\"\n\n{}", transcript, agent_reply)
                } else {
                    format!("⚠️ {}", asr.get("error").and_then(|v| v.as_str()).unwrap_or("Voice recognition unavailable"))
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
        send_telegram_chat_action(client, settings, &chat_id).await;
        if let Some((bytes, fpath)) = download_telegram_file(client, settings, fid).await {
            let ext = std::path::Path::new(&fpath).extension().and_then(|s| s.to_str());
            let vis = multimodal::recognize_image(
                db,
                Some(gateway),
                settings,
                &bytes,
                if caption.is_empty() { "Describe and analyze all key text/details in this image." } else { caption },
                ext,
            )
            .await;
            let analysis = vis.get("analysis").and_then(|v| v.as_str()).unwrap_or("Analyzed image.");
            let reply = format!("👁️ *Image Analysis:*\n{}", analysis);
            send_telegram_message(client, settings, &chat_id, &reply).await;
            return Some(reply);
        }
    }

    if let Some(text) = msg.get("text").and_then(|v| v.as_str()) {
        send_telegram_chat_action(client, settings, &chat_id).await;
        let reply = handle_incoming_text(db, settings, gateway, &chat_id, "telegram", text).await;
        send_telegram_message(client, settings, &chat_id, &reply).await;
        return Some(reply);
    }
    None
}

pub async fn run_continuous_telegram_poller(
    db: Db,
    settings: std::sync::Arc<std::sync::RwLock<AppSettings>>,
    gateway: std::sync::Arc<GatewayState>,
) {
    let client = Client::builder().timeout(Duration::from_secs(32)).build().unwrap_or_default();
    loop {
        let cfg = settings.read().unwrap().clone();
        if !cfg.telegram_enabled || cfg.telegram_bot_token.trim().is_empty() {
            tokio::time::sleep(Duration::from_secs(5)).await;
            continue;
        }
        let offset = LAST_TG_OFFSET.load(Ordering::Relaxed);
        let url = format!(
            "https://api.telegram.org/bot{}/getUpdates?offset={}&timeout=25",
            cfg.telegram_bot_token.trim(),
            offset
        );
        match client.get(&url).send().await {
            Ok(resp) if resp.status().as_u16() == 409 => {
                tokio::time::sleep(Duration::from_secs(6)).await;
            }
            Ok(resp) if resp.status().is_success() => {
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
            _ => {
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
        }
    }
}

pub async fn handle_whatsapp_webhook(
    db: &Db,
    settings: &AppSettings,
    gateway: &GatewayState,
    sender: &str,
    body: &str,
    media_url: Option<&str>,
    media_type: Option<&str>,
) -> String {
    if !is_authorized_sender(settings, sender, "whatsapp") {
        return "🔒 Unauthorized: This Personal AI Manager is strictly locked to its executive owner.".into();
    }
    if let Some(murl) = media_url.filter(|s| !s.trim().is_empty()) {
        if let Ok((bytes, ct)) = multimodal::resolve_media_source(settings, murl, if media_type.unwrap_or("").starts_with("audio/") { "audio" } else { "image" }).await {
            let eff = media_type.unwrap_or(&ct).to_lowercase();
            if eff.starts_with("audio/") {
                let asr = multimodal::transcribe_audio(db, settings, &bytes, Some(&eff), None, None).await;
                let t = asr.get("transcript").and_then(|v| v.as_str()).unwrap_or("");
                if !t.is_empty() {
                    let rep = handle_incoming_text(db, settings, gateway, sender, "whatsapp", &format!("{} {}", t, body)).await;
                    return format!("🎤 *Heard:* \"{}\"\n\n{}", t, rep);
                }
            } else if eff.starts_with("image/") {
                let vis = multimodal::recognize_image(db, Some(gateway), settings, &bytes, body, None).await;
                return format!("👁️ *Image Analyzed:*\n{}", vis.get("analysis").and_then(|v| v.as_str()).unwrap_or("Done."));
            }
        }
    }
    handle_incoming_text(db, settings, gateway, sender, "whatsapp", body).await
}
