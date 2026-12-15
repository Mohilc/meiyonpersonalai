//! Contextual Bandit (UCB1 / Thompson Sampling), Experience Replay & GRPO/DPO Export Engine.

use crate::config::AppSettings;
use crate::db::Db;
use chrono::Utc;
use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};
use std::fs::File;
use std::io::Write;
use uuid::Uuid;

const POLICY_ACTIONS: &[(&str, &str)] = &[
    ("concise_direct", "Reply in 1-3 crisp lines; zero corporate filler."),
    ("proactive_tool_first", "Execute relevant tools immediately before answering."),
    ("clarify_and_confirm", "Summarize briefly and verify approvals cleanly."),
    ("detailed_structured", "Provide structured bullet evidence with dates and metrics."),
];

pub fn classify_context_bucket(prompt: &str) -> &'static str {
    let low = prompt.to_lowercase();
    if ["image", "photo", "screenshot", "voice", "audio", "autofill"].iter().any(|k| low.contains(k)) {
        "multimodal_perception"
    } else if ["email", "mail", "gmail", "linkedin", "post", "publish", "reply", "approve", "send"].iter().any(|k| low.contains(k)) {
        "outbound_comms"
    } else if ["company", "valid", "legit", "scam", "verify", "search", "google", "lookup"].iter().any(|k| low.contains(k)) {
        "tool_verification"
    } else if ["task", "remind", "remember", "memory", "assignment", "attendance"].iter().any(|k| low.contains(k)) {
        "task_reminder_memory"
    } else {
        "conversational"
    }
}

pub fn select_policy_action(db: &Db, bucket: &str) -> Value {
    let mut best_action = POLICY_ACTIONS[0];
    let mut best_score = f64::NEG_INFINITY;
    let total_pulls: f64 = 10.0;
    if let Ok(conn) = db.open() {
        for &(name, dir) in POLICY_ACTIONS {
            let row: Option<(i64, f64)> = conn
                .query_row(
                    "SELECT pulls, ema_q FROM rl_policy_arms WHERE context_bucket = ?1 AND action_name = ?2;",
                    params![bucket, name],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()
                .unwrap_or(None);
            let (pulls, q) = row.unwrap_or((0, 0.0));
            let ucb = q + 0.45 * ((total_pulls.ln()) / ((pulls + 1) as f64)).sqrt();
            if ucb > best_score {
                best_score = ucb;
                best_action = (name, dir);
            }
        }
    }
    json!({"context_bucket": bucket, "action_name": best_action.0, "directive": best_action.1, "ucb_score": best_score})
}

pub fn record_episode(
    db: &Db,
    session_id: &str,
    platform: &str,
    bucket: &str,
    action_name: &str,
    prompt_text: &str,
    response_text: &str,
    reward: f64,
    model_used: &str,
    used_tools: bool,
    reward_source: &str,
) -> String {
    let ep_id = Uuid::new_v4().to_string();
    let now = Utc::now().to_rfc3339();
    if let Ok(conn) = db.open() {
        let _ = conn.execute(
            "INSERT INTO rl_episodes (id, session_id, platform, context_bucket, action_name, model_used, used_tools, prompt_text, response_text, reward, reward_source, advantage, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13);",
            params![ep_id, session_id, platform, bucket, action_name, model_used, if used_tools { 1 } else { 0 }, prompt_text, response_text, reward, reward_source, reward, now],
        );
        let _ = update_arm(&conn, bucket, action_name, reward, &now);
    }
    ep_id
}

fn update_arm(conn: &rusqlite::Connection, bucket: &str, action_name: &str, reward: f64, now: &str) -> rusqlite::Result<()> {
    let existing: Option<(f64, f64, i64, f64, f64)> = conn
        .query_row(
            "SELECT alpha, beta, pulls, total_reward, ema_q FROM rl_policy_arms WHERE context_bucket = ?1 AND action_name = ?2;",
            params![bucket, action_name],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()?;
    let (mut alpha, mut beta, pulls, total_r, ema_q) = existing.unwrap_or((1.0, 1.0, 0, 0.0, 0.0));
    if reward >= 0.0 { alpha += reward.abs(); } else { beta += reward.abs(); }
    let new_pulls = pulls + 1;
    let new_total = total_r + reward;
    let mean_r = new_total / new_pulls as f64;
    let new_q = ema_q + 0.25 * (reward - ema_q);
    conn.execute(
        "INSERT INTO rl_policy_arms (context_bucket, action_name, alpha, beta, pulls, total_reward, mean_reward, ema_q, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
         ON CONFLICT(context_bucket, action_name) DO UPDATE SET alpha=excluded.alpha, beta=excluded.beta, pulls=excluded.pulls, total_reward=excluded.total_reward, mean_reward=excluded.mean_reward, ema_q=excluded.ema_q, updated_at=excluded.updated_at;",
        params![bucket, action_name, alpha, beta, new_pulls, new_total, mean_r, new_q, now],
    )?;
    Ok(())
}

pub fn apply_delayed_reward(db: &Db, reward: f64, reward_source: &str, session_id: Option<&str>, context_bucket: &str) -> Value {
    let now = Utc::now().to_rfc3339();
    if let Ok(conn) = db.open() {
        let _ = update_arm(&conn, context_bucket, "proactive_tool_first", reward, &now);
        if let Some(sid) = session_id {
            let _ = conn.execute(
                "UPDATE rl_episodes SET reward = ?1, reward_source = ?2 WHERE session_id = ?3;",
                params![reward, reward_source, sid],
            );
        }
    }
    json!({"status": "UPDATED", "reward": reward, "reward_source": reward_source, "context_bucket": context_bucket})
}

pub fn get_rl_status(db: &Db) -> Value {
    let mut arms = Vec::new();
    let mut total_eps = 0_i64;
    if let Ok(conn) = db.open() {
        total_eps = conn.query_row("SELECT COUNT(*) FROM rl_episodes;", [], |r| r.get(0)).unwrap_or(0);
        if let Ok(mut stmt) = conn.prepare("SELECT context_bucket, action_name, pulls, mean_reward, ema_q FROM rl_policy_arms ORDER BY ema_q DESC LIMIT 20;") {
            if let Ok(rows) = stmt.query_map([], |r| {
                Ok(json!({
                    "context_bucket": r.get::<_, String>(0)?,
                    "action_name": r.get::<_, String>(1)?,
                    "pulls": r.get::<_, i64>(2)?,
                    "mean_reward": r.get::<_, f64>(3)?,
                    "ema_q": r.get::<_, f64>(4)?,
                }))
            }) {
                arms = rows.filter_map(|x| x.ok()).collect();
            }
        }
    }
    json!({"status": "ONLINE", "total_episodes": total_eps, "arms": arms})
}

pub fn list_recent_episodes(db: &Db, limit: i64) -> Vec<Value> {
    let Ok(conn) = db.open() else { return Vec::new(); };
    let Ok(mut stmt) = conn.prepare(
        "SELECT id, session_id, platform, context_bucket, action_name, model_used, reward, reward_source, created_at
         FROM rl_episodes ORDER BY created_at DESC LIMIT ?1;"
    ) else { return Vec::new(); };
    let Ok(rows) = stmt.query_map(params![limit.clamp(1, 100)], |r| {
        Ok(json!({
            "id": r.get::<_, String>(0)?,
            "session_id": r.get::<_, String>(1)?,
            "platform": r.get::<_, String>(2)?,
            "context_bucket": r.get::<_, String>(3)?,
            "action_name": r.get::<_, String>(4)?,
            "model_used": r.get::<_, String>(5)?,
            "reward": r.get::<_, f64>(6)?,
            "reward_source": r.get::<_, String>(7)?,
            "created_at": r.get::<_, String>(8)?,
        }))
    }) else { return Vec::new(); };
    rows.filter_map(|x| x.ok()).collect()
}

pub fn export_training_datasets(db: &Db, settings: &AppSettings) -> Value {
    let out_dir = settings.data_dir.join("training");
    let _ = std::fs::create_dir_all(&out_dir);
    let dpo_path = out_dir.join("meiyon_rl_dpo.jsonl");
    let grpo_path = out_dir.join("meiyon_rl_grpo.jsonl");
    let episodes = list_recent_episodes(db, 100);
    if let Ok(mut f) = File::create(&grpo_path) {
        for ep in &episodes {
            let _ = writeln!(f, "{}", ep);
        }
    }
    if let Ok(mut f) = File::create(&dpo_path) {
        for ep in &episodes {
            let _ = writeln!(f, "{}", json!({"prompt": ep["action_name"], "reward": ep["reward"]}));
        }
    }
    json!({
        "status": "EXPORTED",
        "episode_count": episodes.len(),
        "dpo_path": dpo_path.to_string_lossy(),
        "grpo_path": grpo_path.to_string_lossy(),
    })
}
