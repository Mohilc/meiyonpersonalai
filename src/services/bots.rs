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

pub fn log_pairing_status(settings: &AppSettings) {
    if settings.telegram_enabled
        && !settings.telegram_bot_token.trim().is_empty()
        && settings.telegram_allowed_chat_id.trim().is_empty()
        && !settings.telegram_allow_open_dm
    {
        tracing::warn!(
            "Telegram owner chat ID is not configured yet. Set TELEGRAM_ALLOWED_CHAT_ID or send `/pair {}` from your Telegram account.",
            get_or_init_pairing_code()
        );
    }
}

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

fn is_paired_in_db(db: &Db, sender_id: &str, platform: &str) -> bool {
    if platform != "telegram" {
        return false;
    }
    let sid = sender_id.trim();
    if sid.is_empty() {
        return false;
    }
    let Ok(conn) = db.open() else { return false; };
    let stored: Option<String> = conn
        .query_row(
            "SELECT value FROM system_settings WHERE key = 'paired_telegram_chat_id';",
            [],
            |r| r.get(0),
        )
        .optional()
        .unwrap_or(None);
    stored
        .map(|val| val.split(',').any(|x| !x.trim().is_empty() && x.trim() == sid))
        .unwrap_or(false)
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
    handle_incoming_text_with_context(db, settings, gateway, sender_id, platform, text, None, false).await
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
                return "Paired and ready! What can I help you with?".into();
            }
            return "That pairing code didn't match.".into();
        }
    }

    if !is_authorized_sender(settings, sender_id, platform) && !is_paired_in_db(db, sender_id, platform) {
        return "Hi — this assistant is private and currently locked to its owner.".into();
    }
    if clean.is_empty() {
        return "Hey! What can I help you with?".into();
    }
    let cmd = clean.to_lowercase();
    let sid = format!("{}_{}", platform, sender_id);

    // 1. /start or /help
    if matches!(cmd.as_str(), "/start" | "/help" | "help") {
        let name = profile::get_profile(db).map(|p| p.full_name).unwrap_or_else(|_| "Mohil".into());
        return format!(
            "Hey {}! Good to have you here. You can talk to me completely naturally — like texting a teammate — or use quick shortcuts whenever you want something fast:\n\n\
            • `/briefing` — Your daily snapshot & priorities\n\
            • `/emails` — Check Gmail & scan for interview leads\n\
            • `/email 1` or `/reply 1` — Open an email or draft a reply for your go-ahead\n\
            • `/linkedin` — Recruiter messages & session check\n\
            • `/attendance` — College 75% attendance status\n\
            • `/tasks` / `/reminders` — To-dos & IST reminders\n\
            • `/approvals` — Items waiting on your `yes <id>` / `no <id>`\n\n\
            What should we tackle first?",
            name
        );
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

    // 8. Multi-agent collaborative execution for general / complex instructions
    let res = agents::run_collaborative_agent_with_language(
        db,
        settings,
        gateway,
        clean,
        platform,
        &sid,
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
    let url = format!("https://api.telegram.org/bot{}/sendMessage", settings.telegram_bot_token.trim());
    // Skip legacy Markdown on unbalanced markers or URLs/snake_case to avoid HTTP 400 double-RTT stalls
    let payload = if is_safe_telegram_markdown(text) {
        json!({"chat_id": chat_id, "text": text, "parse_mode": "Markdown"})
    } else {
        json!({"chat_id": chat_id, "text": text})
    };
    if let Ok(resp) = client.post(&url).json(&payload).send().await {
        if resp.status().is_success() {
            return true;
        }
        if resp.status().as_u16() == 400 && payload.get("parse_mode").is_some() {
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
    let raw_text = msg.get("text").and_then(|v| v.as_str()).unwrap_or("");
    let is_pair_cmd = raw_text.trim().to_lowercase().starts_with("/pair");
    if !is_pair_cmd
        && !is_authorized_sender(settings, &chat_id, "telegram")
        && !is_paired_in_db(db, &chat_id, "telegram")
    {
        let reply = "Hi — this assistant is private and currently locked to its owner.".to_string();
        send_telegram_message(client, settings, &chat_id, &reply).await;
        return Some(reply);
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
                    let agent_reply = handle_incoming_text_with_context(
                        db,
                        settings,
                        gateway,
                        &chat_id,
                        "telegram",
                        &combined,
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
            send_telegram_message(client, settings, &chat_id, &reply).await;
            return Some(reply);
        }
    }

    if let Some(text) = msg.get("text").and_then(|v| v.as_str()) {
        let (_, reply) = tokio::join!(
            send_telegram_chat_action(client, settings, &chat_id),
            handle_incoming_text(db, settings, gateway, &chat_id, "telegram", text)
        );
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
    let client = Client::builder()
        .timeout(Duration::from_secs(32))
        .connect_timeout(Duration::from_secs(3))
        .pool_idle_timeout(Duration::from_secs(90))
        .tcp_nodelay(true)
        .build()
        .unwrap_or_default();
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
        let hint_kind = if media_type.unwrap_or("").starts_with("audio/")
            || [".ogg", ".oga", ".opus", ".amr", ".mp3", ".wav", ".m4a", ".webm"]
                .iter()
                .any(|ext| murl.to_lowercase().contains(ext))
        {
            "audio"
        } else {
            "image"
        };
        match multimodal::resolve_media_source(settings, murl, hint_kind).await {
            Ok((bytes, ct)) => {
                let eff = media_type
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(&ct)
                    .to_lowercase();
                if eff.starts_with("audio/") || hint_kind == "audio" {
                    let asr = multimodal::transcribe_audio(db, settings, &bytes, Some(&eff), None, None).await;
                    let st_str = asr.get("status").and_then(|v| v.as_str()).unwrap_or("ERROR");
                    if st_str == "SUCCESS" {
                        let t = asr.get("transcript").and_then(|v| v.as_str()).unwrap_or("");
                        let det_lang = asr.get("detected_language").and_then(|v| v.as_str());
                        let lang_name = asr.get("language_name").and_then(|v| v.as_str()).unwrap_or("English");
                        let is_eng = asr.get("is_english").and_then(|v| v.as_bool()).unwrap_or(true);
                        let combined = if body.trim().is_empty() {
                            t.to_string()
                        } else {
                            format!("{} {}", t, body.trim())
                        };
                        let rep = handle_incoming_text_with_context(
                            db,
                            settings,
                            gateway,
                            sender,
                            "whatsapp",
                            &combined,
                            det_lang,
                            true,
                        )
                        .await;
                        return if is_eng {
                            rep
                        } else {
                            format!("({}: \"{}\")\n\n{}", lang_name, t, rep)
                        };
                    } else if st_str == "NO_SPEECH" {
                        return "I received your voice note, though I didn't hear clear speech. Could you say that again?".into();
                    } else {
                        return format!(
                            "⚠️ {}",
                            asr.get("error").and_then(|v| v.as_str()).unwrap_or("Voice recognition unavailable")
                        );
                    }
                } else if eff.starts_with("image/") {
                    let vis = multimodal::recognize_image(db, Some(gateway), settings, &bytes, body, None).await;
                    return format!("👁️ *Image Analyzed:*\n{}", vis.get("analysis").and_then(|v| v.as_str()).unwrap_or("Done."));
                }
            }
            Err(e) if body.trim().is_empty() => {
                return format!("⚠️ Could not process your WhatsApp voice/media attachment: {}", e);
            }
            Err(_) => {}
        }
    }
    handle_incoming_text(db, settings, gateway, sender, "whatsapp", body).await
}
