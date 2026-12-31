//! Two-Tier Reinforcement Learning Engine:
//! Hybrid Contextual Bandit (UCB1 + Beta-Thompson Sampling), Implicit Feedback Shaping,
//! Memory Q-Scoring (`rl_memory_scores`), Real GRPO Advantage Calculation & DPO Pair Export.

use crate::config::AppSettings;
use crate::db::Db;
use chrono::Utc;
use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::fs::File;
use std::io::Write;
use uuid::Uuid;

pub const POLICY_ACTIONS: &[(&str, &str)] = &[
    (
        "warm_concise",
        "Stay natural, conversational, and concise with simple clear language; avoid unnecessary introductions and stay transparent as an AI assistant.",
    ),
    (
        "proactive_tool_first",
        "Understand the intent first, invoke MCP tools when external info/actions are needed, and share verified results clearly without inventing facts.",
    ),
    (
        "clarify_confirm_gentle",
        "Be empathetic without pretending to experience emotions; ask concise questions when key details are missing and request confirmation before consequential actions.",
    ),
    (
        "focused_breakdown",
        "Adapt response length to the situation, distinguish known information from assumptions, and present multiple items cleanly in natural prose.",
    ),
];

pub fn classify_context_bucket(prompt: &str) -> &'static str {
    let low = prompt.to_lowercase();
    if ["image", "photo", "screenshot", "voice", "audio", "autofill"]
        .iter()
        .any(|k| low.contains(k))
    {
        "multimodal_perception"
    } else if ["email", "mail", "gmail", "linkedin", "post", "publish", "reply", "approve", "send"]
        .iter()
        .any(|k| low.contains(k))
    {
        "outbound_comms"
    } else if ["company", "valid", "legit", "scam", "verify", "search", "google", "lookup"]
        .iter()
        .any(|k| low.contains(k))
    {
        "tool_verification"
    } else if ["task", "remind", "remember", "memory", "assignment", "attendance"]
        .iter()
        .any(|k| low.contains(k))
    {
        "task_reminder_memory"
    } else {
        "conversational"
    }
}

/// Selects the highest expected utility response policy using UCB1 + Beta-Thompson Sampling.
pub fn select_policy_action(db: &Db, bucket: &str) -> Value {
    let mut best_action = POLICY_ACTIONS[0];
    let mut best_score = f64::NEG_INFINITY;
    let mut best_pulls = 0_i64;
    let mut best_mean = 0.5_f64;

    let mut arm_stats: HashMap<String, (f64, f64, i64, f64)> = HashMap::new();
    let mut total_pulls = 1_i64;

    if let Ok(conn) = db.open() {
        if let Ok(mut stmt) = conn.prepare(
            "SELECT action_name, alpha, beta, pulls, ema_q
             FROM rl_policy_arms WHERE context_bucket = ?1;",
        ) {
            if let Ok(rows) = stmt.query_map(params![bucket], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, f64>(1)?,
                    r.get::<_, f64>(2)?,
                    r.get::<_, i64>(3)?,
                    r.get::<_, f64>(4)?,
                ))
            }) {
                for (name, alpha, beta, pulls, ema_q) in rows.flatten() {
                    total_pulls += pulls.max(0);
                    arm_stats.insert(name, (alpha, beta, pulls, ema_q));
                }
            }
        }
    }

    let entropy = (Uuid::new_v4().as_u128() & 0xFFFF) as f64 / 65535.0;
    let ln_total = (total_pulls as f64).max(2.0).ln();

    for (idx, &(name, dir)) in POLICY_ACTIONS.iter().enumerate() {
        let (alpha, beta, pulls, ema_q) = arm_stats
            .get(name)
            .copied()
            .unwrap_or((1.2, 1.0, 0, 0.55));
        let beta_mean = (alpha / (alpha + beta).max(1.0)).clamp(0.0, 1.0);
        let empirical = if pulls == 0 {
            0.55
        } else {
            0.60 * ema_q.clamp(-1.0, 1.5) + 0.40 * beta_mean
        };
        let ucb_bonus = 0.40 * (ln_total / (pulls as f64 + 1.0)).sqrt();
        // Small exploration jitter on cold arms so all tones are tried naturally
        let explore_jitter = if pulls < 4 {
            ((entropy + (idx as f64 * 0.23)) % 1.0) * 0.06
        } else {
            0.0
        };
        let score = empirical + ucb_bonus + explore_jitter;
        if score > best_score {
            best_score = score;
            best_action = (name, dir);
            best_pulls = pulls;
            best_mean = empirical;
        }
    }

    json!({
        "context_bucket": bucket,
        "action_name": best_action.0,
        "directive": best_action.1,
        "ucb_score": (best_score * 1000.0).round() / 1000.0,
        "mean_estimate": (best_mean * 1000.0).round() / 1000.0,
        "pulls": best_pulls,
    })
}

/// Formats active RL policy guidance to inject directly into LLM & heuristic generation.
pub fn build_rl_prompt_guidance(rl_choice: &Value) -> String {
    let action = rl_choice
        .get("action_name")
        .and_then(|v| v.as_str())
        .unwrap_or("warm_concise");
    let dir = rl_choice
        .get("directive")
        .and_then(|v| v.as_str())
        .unwrap_or(POLICY_ACTIONS[0].1);
    format!("Learned Response Policy (`{}`): {}", action, dir)
}

fn compute_grpo_advantage(conn: &rusqlite::Connection, bucket: &str, reward: f64) -> f64 {
    let mut rewards = Vec::new();
    if let Ok(mut stmt) = conn.prepare(
        "SELECT reward FROM rl_episodes WHERE context_bucket = ?1 ORDER BY created_at DESC LIMIT 25;",
    ) {
        if let Ok(rows) = stmt.query_map(params![bucket], |r| r.get::<_, f64>(0)) {
            rewards = rows.flatten().collect();
        }
    }
    if rewards.is_empty() {
        return reward;
    }
    let n = rewards.len() as f64;
    let mean = rewards.iter().sum::<f64>() / n;
    let var = rewards.iter().map(|r| (r - mean).powi(2)).sum::<f64>() / n;
    let std = var.sqrt().max(0.15);
    ((reward - mean) / std).clamp(-3.0, 3.0)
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
        let advantage = compute_grpo_advantage(&conn, bucket, reward);
        let _ = conn.execute(
            "INSERT INTO rl_episodes (id, session_id, platform, context_bucket, action_name, model_used, used_tools, prompt_text, response_text, reward, reward_source, advantage, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13);",
            params![
                ep_id,
                session_id,
                platform,
                bucket,
                action_name,
                model_used,
                if used_tools { 1 } else { 0 },
                prompt_text,
                response_text,
                reward,
                reward_source,
                advantage,
                now
            ],
        );
        let _ = update_arm(&conn, bucket, action_name, reward, &now);
    }
    ep_id
}

fn update_arm(
    conn: &rusqlite::Connection,
    bucket: &str,
    action_name: &str,
    reward: f64,
    now: &str,
) -> rusqlite::Result<()> {
    let existing: Option<(f64, f64, i64, f64, f64)> = conn
        .query_row(
            "SELECT alpha, beta, pulls, total_reward, ema_q FROM rl_policy_arms WHERE context_bucket = ?1 AND action_name = ?2;",
            params![bucket, action_name],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()?;
    let (mut alpha, mut beta, pulls, total_r, ema_q) = existing.unwrap_or((1.2, 1.0, 0, 0.0, 0.55));
    if reward >= 0.35 {
        alpha += (reward - 0.25).clamp(0.1, 1.5);
    } else {
        beta += (0.5 - reward).clamp(0.15, 1.5);
    }
    let new_pulls = pulls + 1;
    let new_total = total_r + reward;
    let mean_r = new_total / new_pulls as f64;
    let new_q = ema_q + 0.30 * (reward - ema_q);
    conn.execute(
        "INSERT INTO rl_policy_arms (context_bucket, action_name, alpha, beta, pulls, total_reward, mean_reward, ema_q, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
         ON CONFLICT(context_bucket, action_name) DO UPDATE SET alpha=excluded.alpha, beta=excluded.beta, pulls=excluded.pulls, total_reward=excluded.total_reward, mean_reward=excluded.mean_reward, ema_q=excluded.ema_q, updated_at=excluded.updated_at;",
        params![bucket, action_name, alpha, beta, new_pulls, new_total, mean_r, new_q, now],
    )?;
    Ok(())
}

/// Updates Bayesian memory utility scores (`rl_memory_scores`) for retrieved episodic memories.
pub fn record_memory_feedback(db: &Db, memory_ids: &[String], reward: f64) {
    if memory_ids.is_empty() {
        return;
    }
    let now = Utc::now().to_rfc3339();
    let Ok(conn) = db.open() else { return; };
    for mid in memory_ids.iter().take(6) {
        let existing: Option<(i64, f64, f64)> = conn
            .query_row(
                "SELECT pulls, positive_rewards, negative_rewards FROM rl_memory_scores WHERE memory_id = ?1;",
                params![mid],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()
            .unwrap_or(None);
        let (pulls, mut pos, mut neg) = existing.unwrap_or((0, 1.0, 1.0));
        if reward >= 0.4 {
            pos += reward.clamp(0.1, 1.5);
        } else {
            neg += (0.5 - reward).clamp(0.1, 1.5);
        }
        let q = (pos / (pos + neg).max(1.0)).clamp(0.05, 0.99);
        let _ = conn.execute(
            "INSERT INTO rl_memory_scores (memory_id, pulls, positive_rewards, negative_rewards, q_score, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(memory_id) DO UPDATE SET pulls=excluded.pulls, positive_rewards=excluded.positive_rewards, negative_rewards=excluded.negative_rewards, q_score=excluded.q_score, updated_at=excluded.updated_at;",
            params![mid, pulls + 1, pos, neg, q, now],
        );
    }
}

/// Detects natural user feedback (praise or style/speed/accuracy correction) on the current turn
/// and propagates delayed RL rewards directly back onto the prior episode and policy arm.
pub fn detect_and_apply_user_feedback(
    db: &Db,
    session_id: &str,
    user_text: &str,
) -> Option<Value> {
    let low = user_text.trim().to_lowercase();
    if low.is_empty() {
        return None;
    }
    let is_correction = [
        "too robotic", "sound human", "like a human", "like human", "too formal",
        "too long", "be shorter", "make it shorter", "too slow", "faster",
        "stop repeating", "not what i asked", "wrong answer", "that's wrong",
        "bad answer", "less robotic", "speak naturally", "talk naturally",
    ]
    .iter()
    .any(|p| low.contains(p));

    let is_positive = !is_correction
        && low.split_whitespace().count() <= 14
        && [
            "thanks", "thank you", "thx", "ty", "awesome", "perfect", "great job",
            "well done", "spot on", "love it", "nice one", "helpful", "sounds human",
            "much better",
        ]
        .iter()
        .any(|p| low == *p || low.contains(p));

    if !is_correction && !is_positive {
        return None;
    }

    let reward = if is_positive { 0.95 } else { -0.85 };
    let source = if is_positive { "implicit_user_praise" } else { "implicit_user_correction" };
    let mut res = apply_delayed_reward(db, reward, source, Some(session_id), "");

    // On tone/speed correction, directly boost warm_concise across buckets so next reply adapts immediately
    if is_correction {
        let now = Utc::now().to_rfc3339();
        if let Ok(conn) = db.open() {
            for b in ["conversational", "outbound_comms", "task_reminder_memory"] {
                let _ = update_arm(&conn, b, "warm_concise", 0.90, &now);
            }
        }
        res["adapted_policy"] = json!("warm_concise");
    }
    res["feedback_kind"] = json!(if is_positive { "positive" } else { "correction" });
    Some(res)
}

/// Associates explicit feedback with an exact completed turn ID (deduplicated via `feedback_events`)
/// and applies bounded preference updates prioritizing correctness/groundedness/continuity over latency.
pub fn record_turn_feedback_idempotent(
    db: &Db,
    user_id: &str,
    session_id: &str,
    turn_id: i64,
    reward: f64,
    feedback_kind: &str,
    note: &str,
    idempotency_key: &str,
) -> Result<Value, String> {
    let uid = if user_id.trim().is_empty() { "default" } else { user_id.trim() };
    let sid = if session_id.trim().is_empty() { "default" } else { session_id.trim() };
    let bounded_reward = reward.clamp(-1.0, 1.0);
    let now = Utc::now().to_rfc3339();
    let fid = Uuid::new_v4().to_string();
    let conn = db.open().map_err(|e| e.to_string())?;
    let inserted = conn
        .execute(
            "INSERT OR IGNORE INTO feedback_events (id, user_id, session_id, turn_id, source_message_id, idempotency_key, reward, feedback_kind, note, created_at)
             VALUES (?1, ?2, ?3, ?4, ?4, ?5, ?6, ?7, ?8, ?9);",
            params![fid, uid, sid, turn_id, idempotency_key, bounded_reward, feedback_kind, note.trim(), now],
        )
        .map_err(|e| e.to_string())?;
    if inserted == 0 {
        return Ok(json!({
            "status": "DUPLICATE",
            "deduplicated": true,
            "turn_id": turn_id,
            "idempotency_key": idempotency_key,
        }));
    }
    let arm_target = if feedback_kind == "too_long" || feedback_kind == "correction" {
        "warm_concise"
    } else if feedback_kind == "grounding_error" {
        "proactive_tool_first"
    } else {
        "warm_concise"
    };
    let _ = update_arm(&conn, "conversational", arm_target, bounded_reward.max(0.0).min(1.0), &now);
    Ok(json!({
        "status": "RECORDED",
        "deduplicated": false,
        "id": fid,
        "turn_id": turn_id,
        "reward": bounded_reward,
        "feedback_kind": feedback_kind,
        "adapted_policy": arm_target,
    }))
}

pub fn apply_outcome_reward(db: &Db, bucket: &str, reward: f64, reward_source: &str) {
    let now = Utc::now().to_rfc3339();
    if let Ok(conn) = db.open() {
        let last_action: Option<String> = conn
            .query_row(
                "SELECT action_name FROM rl_episodes WHERE context_bucket = ?1 ORDER BY created_at DESC LIMIT 1;",
                params![bucket],
                |r| r.get(0),
            )
            .optional()
            .unwrap_or(None);
        let action = last_action.as_deref().unwrap_or("clarify_confirm_gentle");
        let _ = update_arm(&conn, bucket, action, reward, &now);
        let _ = reward_source;
    }
}

pub fn apply_delayed_reward(
    db: &Db,
    reward: f64,
    reward_source: &str,
    session_id: Option<&str>,
    context_bucket: &str,
) -> Value {
    let now = Utc::now().to_rfc3339();
    let mut resolved_bucket = if context_bucket.trim().is_empty() || context_bucket == "general" {
        "conversational".to_string()
    } else {
        context_bucket.trim().to_string()
    };
    let mut resolved_action = "warm_concise".to_string();

    if let Ok(conn) = db.open() {
        if let Some(sid) = session_id.filter(|s| !s.trim().is_empty()) {
            if let Ok(Some((ep_id, ep_bucket, ep_action))) = conn
                .query_row(
                    "SELECT id, context_bucket, action_name FROM rl_episodes WHERE session_id = ?1 ORDER BY created_at DESC LIMIT 1;",
                    params![sid],
                    |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)),
                )
                .optional()
            {
                resolved_bucket = ep_bucket;
                resolved_action = ep_action;
                let adv = compute_grpo_advantage(&conn, &resolved_bucket, reward);
                let _ = conn.execute(
                    "UPDATE rl_episodes SET reward = ?1, reward_source = ?2, advantage = ?3 WHERE id = ?4;",
                    params![reward, reward_source, adv, ep_id],
                );
            }
        }
        let _ = update_arm(&conn, &resolved_bucket, &resolved_action, reward, &now);
    }

    json!({
        "status": "UPDATED",
        "reward": reward,
        "reward_source": reward_source,
        "context_bucket": resolved_bucket,
        "action_name": resolved_action,
    })
}

pub fn get_rl_status(db: &Db) -> Value {
    let mut arms = Vec::new();
    let mut total_eps = 0_i64;
    let mut avg_reward = 0.0_f64;
    let mut mem_scored = 0_i64;
    if let Ok(conn) = db.open() {
        total_eps = conn
            .query_row("SELECT COUNT(*) FROM rl_episodes;", [], |r| r.get(0))
            .unwrap_or(0);
        avg_reward = conn
            .query_row("SELECT COALESCE(AVG(reward), 0.0) FROM rl_episodes;", [], |r| r.get(0))
            .unwrap_or(0.0);
        mem_scored = conn
            .query_row("SELECT COUNT(*) FROM rl_memory_scores;", [], |r| r.get(0))
            .unwrap_or(0);
        if let Ok(mut stmt) = conn.prepare(
            "SELECT context_bucket, action_name, alpha, beta, pulls, mean_reward, ema_q
             FROM rl_policy_arms ORDER BY ema_q DESC LIMIT 25;",
        ) {
            if let Ok(rows) = stmt.query_map([], |r| {
                Ok(json!({
                    "context_bucket": r.get::<_, String>(0)?,
                    "action_name": r.get::<_, String>(1)?,
                    "alpha": r.get::<_, f64>(2)?,
                    "beta": r.get::<_, f64>(3)?,
                    "pulls": r.get::<_, i64>(4)?,
                    "mean_reward": r.get::<_, f64>(5)?,
                    "ema_q": r.get::<_, f64>(6)?,
                }))
            }) {
                arms = rows.filter_map(|x| x.ok()).collect();
            }
        }
    }
    json!({
        "status": "ONLINE",
        "algorithm": "UCB1+BetaThompson+GRPO+MemoryQ",
        "total_episodes": total_eps,
        "mean_episode_reward": (avg_reward * 1000.0).round() / 1000.0,
        "memory_q_entries": mem_scored,
        "arms": arms,
    })
}

pub fn list_recent_episodes(db: &Db, limit: i64) -> Vec<Value> {
    let Ok(conn) = db.open() else { return Vec::new(); };
    let Ok(mut stmt) = conn.prepare(
        "SELECT id, session_id, platform, context_bucket, action_name, model_used, prompt_text, response_text, reward, reward_source, advantage, created_at
         FROM rl_episodes ORDER BY created_at DESC LIMIT ?1;"
    ) else { return Vec::new(); };
    let Ok(rows) = stmt.query_map(params![limit.clamp(1, 200)], |r| {
        Ok(json!({
            "id": r.get::<_, String>(0)?,
            "session_id": r.get::<_, String>(1)?,
            "platform": r.get::<_, String>(2)?,
            "context_bucket": r.get::<_, String>(3)?,
            "action_name": r.get::<_, String>(4)?,
            "model_used": r.get::<_, String>(5)?,
            "prompt": r.get::<_, String>(6)?,
            "response": r.get::<_, String>(7)?,
            "reward": r.get::<_, f64>(8)?,
            "reward_source": r.get::<_, String>(9)?,
            "advantage": r.get::<_, f64>(10)?,
            "created_at": r.get::<_, String>(11)?,
        }))
    }) else { return Vec::new(); };
    rows.filter_map(|x| x.ok()).collect()
}

pub fn export_training_datasets(db: &Db, settings: &AppSettings) -> Value {
    let out_dir = settings.data_dir.join("training");
    let _ = std::fs::create_dir_all(&out_dir);
    let dpo_path = out_dir.join("meiyon_rl_dpo.jsonl");
    let grpo_path = out_dir.join("meiyon_rl_grpo.jsonl");
    let episodes = list_recent_episodes(db, 200);

    if let Ok(mut f) = File::create(&grpo_path) {
        for ep in &episodes {
            let _ = writeln!(f, "{}", ep);
        }
    }

    // Build genuine contrastive DPO pairs within each context bucket
    let mut by_bucket: HashMap<String, Vec<&Value>> = HashMap::new();
    for ep in &episodes {
        let b = ep
            .get("context_bucket")
            .and_then(|v| v.as_str())
            .unwrap_or("conversational")
            .to_string();
        by_bucket.entry(b).or_default().push(ep);
    }

    let mut dpo_pairs = 0usize;
    if let Ok(mut f) = File::create(&dpo_path) {
        for (bucket, mut list) in by_bucket {
            list.sort_by(|a, b| {
                b.get("reward")
                    .and_then(|v| v.as_f64())
                    .unwrap_or(0.0)
                    .total_cmp(&a.get("reward").and_then(|v| v.as_f64()).unwrap_or(0.0))
            });
            if list.len() >= 2 {
                let best = list[0];
                let worst = list[list.len() - 1];
                let r_hi = best.get("reward").and_then(|v| v.as_f64()).unwrap_or(0.0);
                let r_lo = worst.get("reward").and_then(|v| v.as_f64()).unwrap_or(0.0);
                if r_hi > r_lo {
                    let pair = json!({
                        "context_bucket": bucket,
                        "prompt": best["prompt"],
                        "chosen": best["response"],
                        "rejected": worst["response"],
                        "chosen_action": best["action_name"],
                        "rejected_action": worst["action_name"],
                        "reward_margin": ((r_hi - r_lo) * 1000.0).round() / 1000.0,
                    });
                    let _ = writeln!(f, "{}", pair);
                    dpo_pairs += 1;
                }
            }
        }
    }

    json!({
        "status": "EXPORTED",
        "episode_count": episodes.len(),
        "dpo_pair_count": dpo_pairs,
        "dpo_path": dpo_path.to_string_lossy(),
        "grpo_path": grpo_path.to_string_lossy(),
    })
}
