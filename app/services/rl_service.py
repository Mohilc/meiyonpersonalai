"""Reinforcement Learning Engine (Contextual Bandit UCB1/Thompson Sampling + Experience Replay + GRPO Advantage).

Continuously improves Meiyon's behavioral strategy selection, memory rule ranking, and DPO/GRPO
training trajectories from explicit user ratings, HITL approval outcomes, implicit conversational
feedback, and tool-execution outcomes.
"""
import logging
import math
import random
import re
import uuid
from datetime import datetime, timezone
from typing import Any, Dict, List, Optional, Tuple

from app.database import get_db_connection

logger = logging.getLogger(__name__)

# Behavioral policy arms evaluated per state context bucket
POLICY_ACTIONS: Dict[str, str] = {
    "concise_direct": "Reply in 1–3 crisp human lines; avoid preambles, filler, or restating instructions.",
    "proactive_tool_first": "Execute relevant tools immediately before answering; report concrete verified observations.",
    "clarify_and_confirm": "Summarize key facts briefly and ask one focused clarifying question or stage HITL approval on risky actions.",
    "detailed_structured": "Provide structured bullet evidence with specific numbers, dates, and next actions.",
}

CONTEXT_BUCKETS: Tuple[str, ...] = (
    "tool_verification",
    "outbound_comms",
    "task_reminder_memory",
    "multimodal_perception",
    "conversational",
)

EMA_ALPHA = 0.25         # Step-size for non-stationary TD value update: Q <- Q + alpha * (r - Q)
UCB_EXPLORE_C = 0.45     # UCB1 exploration coefficient
THOMPSON_WEIGHT = 0.25   # Weight of Beta posterior sample when exploring

_POSITIVE_FOLLOWUP_RE = re.compile(
    r"\b(thanks|thank you|thx|great|perfect|awesome|nice job|good job|well done|spot on|exactly|love it|helpful|super|cool)\b",
    re.IGNORECASE,
)
_NEGATIVE_FOLLOWUP_RE = re.compile(
    r"\b(wrong|incorrect|too long|stop repeating|no that'?s wrong|not what i asked|bad answer|hallucinat|shut up|why did you|you forgot|fix this|try again)\b",
    re.IGNORECASE,
)


def _ensure_rl_tables(conn) -> None:
    """Idempotently guarantees RL schema tables exist even when tests bypass lifespan init_db."""
    conn.executescript(
        """
        CREATE TABLE IF NOT EXISTS rl_policy_arms (
            context_bucket TEXT NOT NULL,
            action_name TEXT NOT NULL,
            alpha REAL NOT NULL DEFAULT 1.0,
            beta REAL NOT NULL DEFAULT 1.0,
            pulls INTEGER NOT NULL DEFAULT 0,
            total_reward REAL NOT NULL DEFAULT 0.0,
            mean_reward REAL NOT NULL DEFAULT 0.0,
            ema_q REAL NOT NULL DEFAULT 0.0,
            updated_at TEXT NOT NULL,
            PRIMARY KEY (context_bucket, action_name)
        );
        CREATE TABLE IF NOT EXISTS rl_episodes (
            id TEXT PRIMARY KEY,
            session_id TEXT NOT NULL,
            platform TEXT NOT NULL,
            context_bucket TEXT NOT NULL,
            action_name TEXT NOT NULL,
            model_used TEXT NOT NULL DEFAULT '',
            used_tools INTEGER NOT NULL DEFAULT 0,
            prompt_text TEXT NOT NULL,
            response_text TEXT NOT NULL,
            reward REAL NOT NULL DEFAULT 0.0,
            reward_source TEXT NOT NULL DEFAULT 'EXECUTION',
            advantage REAL NOT NULL DEFAULT 0.0,
            created_at TEXT NOT NULL
        );
        CREATE TABLE IF NOT EXISTS rl_memory_scores (
            memory_id TEXT PRIMARY KEY,
            pulls INTEGER NOT NULL DEFAULT 0,
            positive_rewards REAL NOT NULL DEFAULT 0.0,
            negative_rewards REAL NOT NULL DEFAULT 0.0,
            q_score REAL NOT NULL DEFAULT 0.5,
            updated_at TEXT NOT NULL
        );
        """
    )


def classify_context_bucket(prompt: str, platform: str = "web") -> str:
    """Maps incoming request text into a clean contextual state bucket."""
    low = (prompt or "").lower()
    if any(k in low for k in ("[attached image perception", "image", "photo", "screenshot", "voice", "audio", "transcribe", "autofill")):
        return "multimodal_perception"
    if any(k in low for k in ("email", "mail", "gmail", "linkedin", "post", "publish", "reply", "approve", "send")):
        return "outbound_comms"
    if any(k in low for k in ("company", "valid", "legit", "scam", "verify", "search", "google", "lookup")):
        return "tool_verification"
    if any(k in low for k in ("remind", "reminder", "remember", "memory", "task", "todo", "attendance", "assignment", "absent", "present", "briefing")):
        return "task_reminder_memory"
    return "conversational"


def infer_implicit_reward(user_text: str) -> Optional[Tuple[float, str]]:
    """Extracts an implicit scalar reward signal [-1.0, +1.0] from a user's follow-up message."""
    clean = (user_text or "").strip()
    if not clean or len(clean) > 220:
        return None
    if any(ch in clean for ch in ("👍", "✅", "🔥", "❤️")):
        return 0.7, "IMPLICIT_EMOJI_POSITIVE"
    if any(ch in clean for ch in ("👎", "❌")):
        return -0.75, "IMPLICIT_EMOJI_NEGATIVE"
    if _NEGATIVE_FOLLOWUP_RE.search(clean):
        return -0.75, "IMPLICIT_CORRECTION"
    # Positive acknowledgement works best on short follow-ups to avoid mis-scoring new complex tasks
    if len(clean.split()) <= 10 and _POSITIVE_FOLLOWUP_RE.search(clean):
        return 0.65, "IMPLICIT_PRAISE"
    return None


def _seed_arms_for_bucket(conn, bucket: str, now_iso: str) -> None:
    """Ensures all policy arms exist in SQLite for the requested context bucket."""
    for action in POLICY_ACTIONS:
        conn.execute(
            """
            INSERT OR IGNORE INTO rl_policy_arms
            (context_bucket, action_name, alpha, beta, pulls, total_reward, mean_reward, ema_q, updated_at)
            VALUES (?, ?, 1.0, 1.0, 0, 0.0, 0.0, 0.0, ?);
            """,
            (bucket, action, now_iso),
        )


def select_policy_action(
    context_bucket: str,
    explore: bool = True,
) -> Dict[str, Any]:
    """
    Selects a behavioral policy action using a UCB1 + Beta-Bernoulli Thompson Sampling hybrid.
    Balances exploiting proven high-Q strategies with exploring under-tested actions.
    """
    bucket = context_bucket if context_bucket in CONTEXT_BUCKETS else "conversational"
    now_iso = datetime.now(timezone.utc).isoformat()
    conn = get_db_connection()
    try:
        with conn:
            _ensure_rl_tables(conn)
            _seed_arms_for_bucket(conn, bucket, now_iso)
        rows = conn.execute(
            "SELECT * FROM rl_policy_arms WHERE context_bucket = ?;",
            (bucket,),
        ).fetchall()
    finally:
        conn.close()

    total_pulls = sum(int(r["pulls"]) for r in rows)
    best_score = -1e9
    best_row = None

    for r in rows:
        pulls = int(r["pulls"])
        ema_q = float(r["ema_q"])
        alpha = max(1.0, float(r["alpha"]))
        beta = max(1.0, float(r["beta"]))
        ucb_bonus = UCB_EXPLORE_C * math.sqrt(math.log(total_pulls + 2.0) / (pulls + 1.0)) if explore else 0.0
        # Normalize Beta sample from [0, 1] -> [-1, 1] scale matching reward range
        thompson = ((random.betavariate(alpha, beta) * 2.0 - 1.0) * THOMPSON_WEIGHT) if explore else 0.0
        score = ema_q + ucb_bonus + thompson
        if score > best_score:
            best_score = score
            best_row = r

    chosen = best_row["action_name"] if best_row else "concise_direct"
    return {
        "context_bucket": bucket,
        "action_name": chosen,
        "directive": POLICY_ACTIONS.get(chosen, POLICY_ACTIONS["concise_direct"]),
        "score": round(best_score, 4),
        "ema_q": round(float(best_row["ema_q"]), 4) if best_row else 0.0,
        "pulls": int(best_row["pulls"]) if best_row else 0,
    }


def format_rl_policy_directive(policy: Dict[str, Any]) -> str:
    """Formats the active RL strategy instruction for concise runtime prompt injection."""
    return (
        f"=== REINFORCEMENT LEARNING POLICY ({policy['context_bucket']} -> {policy['action_name']}, Q={policy['ema_q']}) ===\n"
        f"{policy['directive']}"
    )


def _update_arm_stats(conn, bucket: str, action: str, delta_reward: float, now_iso: str, is_new_pull: bool) -> None:
    """Applies TD(0) EMA Q-update and Bayesian Beta-Bernoulli posterior shift for an arm."""
    _seed_arms_for_bucket(conn, bucket, now_iso)
    row = conn.execute(
        "SELECT * FROM rl_policy_arms WHERE context_bucket = ? AND action_name = ?;",
        (bucket, action),
    ).fetchone()
    if not row:
        return

    pulls = int(row["pulls"]) + (1 if is_new_pull else 0)
    total_r = float(row["total_reward"]) + delta_reward
    mean_r = total_r / max(1, pulls)
    old_q = float(row["ema_q"])
    new_q = old_q + EMA_ALPHA * (delta_reward - old_q)

    # Convert signed signal [-1, +1] -> [0, 1] success weight for Beta conjugate update
    norm_signal = max(0.0, min(1.0, (delta_reward + 1.0) / 2.0))
    alpha = max(1.0, float(row["alpha"]) + norm_signal)
    beta = max(1.0, float(row["beta"]) + (1.0 - norm_signal))

    conn.execute(
        """
        UPDATE rl_policy_arms
        SET alpha = ?, beta = ?, pulls = ?, total_reward = ?, mean_reward = ?, ema_q = ?, updated_at = ?
        WHERE context_bucket = ? AND action_name = ?;
        """,
        (round(alpha, 4), round(beta, 4), pulls, round(total_r, 4), round(mean_r, 4), round(new_q, 4), now_iso, bucket, action),
    )


def _compute_bucket_baseline(conn, bucket: str) -> float:
    """Returns mean empirical reward baseline for GRPO-style relative advantage calculation."""
    row = conn.execute(
        "SELECT AVG(reward) AS avg_r FROM rl_episodes WHERE context_bucket = ?;",
        (bucket,),
    ).fetchone()
    return float(row["avg_r"]) if row and row["avg_r"] is not None else 0.0


def record_episode(
    session_id: str,
    platform: str,
    context_bucket: str,
    action_name: str,
    prompt_text: str,
    response_text: str,
    initial_reward: float,
    model_used: str = "",
    used_tools: bool = False,
    reward_source: str = "EXECUTION",
) -> str:
    """Logs a completed agent interaction to the Experience Replay Buffer and updates its Bandit arm."""
    ep_id = str(uuid.uuid4())
    now_iso = datetime.now(timezone.utc).isoformat()
    clamped_r = max(-1.0, min(1.0, float(initial_reward)))

    conn = get_db_connection()
    try:
        with conn:
            _ensure_rl_tables(conn)
            baseline = _compute_bucket_baseline(conn, context_bucket)
            advantage = round(clamped_r - baseline, 4)
            conn.execute(
                """
                INSERT INTO rl_episodes
                (id, session_id, platform, context_bucket, action_name, model_used, used_tools,
                 prompt_text, response_text, reward, reward_source, advantage, created_at)
                VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?);
                """,
                (
                    ep_id,
                    session_id or "default",
                    (platform or "web").lower(),
                    context_bucket,
                    action_name,
                    model_used,
                    1 if used_tools else 0,
                    prompt_text[:2000],
                    response_text[:3000],
                    round(clamped_r, 4),
                    reward_source,
                    advantage,
                    now_iso,
                ),
            )
            _update_arm_stats(conn, context_bucket, action_name, clamped_r, now_iso, is_new_pull=True)

            # Update per-active-memory reinforcement scores proportionally
            try:
                mem_rows = conn.execute("SELECT id FROM learned_memories WHERE is_active = 1 LIMIT 12;").fetchall()
                for mr in mem_rows:
                    mid = mr["id"]
                    pos_inc = max(0.0, clamped_r)
                    neg_inc = max(0.0, -clamped_r)
                    existing = conn.execute("SELECT * FROM rl_memory_scores WHERE memory_id = ?;", (mid,)).fetchone()
                    if existing:
                        pulls = int(existing["pulls"]) + 1
                        pos_tot = float(existing["positive_rewards"]) + pos_inc
                        neg_tot = float(existing["negative_rewards"]) + neg_inc
                        q_val = max(0.0, min(1.0, (pos_tot + 1.0) / (pos_tot + neg_tot + 2.0)))
                        conn.execute(
                            "UPDATE rl_memory_scores SET pulls = ?, positive_rewards = ?, negative_rewards = ?, q_score = ?, updated_at = ? WHERE memory_id = ?;",
                            (pulls, round(pos_tot, 4), round(neg_tot, 4), round(q_val, 4), now_iso, mid),
                        )
                    else:
                        q_val = max(0.0, min(1.0, (pos_inc + 1.0) / (pos_inc + neg_inc + 2.0)))
                        conn.execute(
                            "INSERT INTO rl_memory_scores (memory_id, pulls, positive_rewards, negative_rewards, q_score, updated_at) VALUES (?, 1, ?, ?, ?, ?);",
                            (mid, round(pos_inc, 4), round(neg_inc, 4), round(q_val, 4), now_iso),
                        )
            except Exception:
                pass
    finally:
        conn.close()
    return ep_id


def apply_delayed_reward(
    reward: float,
    reward_source: str = "USER_EXPLICIT",
    episode_id: Optional[str] = None,
    session_id: Optional[str] = None,
    context_bucket: Optional[str] = None,
) -> Optional[Dict[str, Any]]:
    """
    Backpropagates delayed reward/penalty (thumbs up/down, approval accept/reject, implicit praise/correction)
    to the matching RL episode, updates its relative advantage, and shifts its Contextual Bandit arm.
    """
    clamped = max(-1.0, min(1.0, float(reward)))
    now_iso = datetime.now(timezone.utc).isoformat()
    conn = get_db_connection()
    try:
        with conn:
            _ensure_rl_tables(conn)
            target = None
            if episode_id:
                target = conn.execute("SELECT * FROM rl_episodes WHERE id = ?;", (episode_id,)).fetchone()
            elif session_id:
                target = conn.execute(
                    "SELECT * FROM rl_episodes WHERE session_id = ? ORDER BY created_at DESC LIMIT 1;",
                    (session_id,),
                ).fetchone()
            elif context_bucket:
                target = conn.execute(
                    "SELECT * FROM rl_episodes WHERE context_bucket = ? ORDER BY created_at DESC LIMIT 1;",
                    (context_bucket,),
                ).fetchone()
            else:
                target = conn.execute("SELECT * FROM rl_episodes ORDER BY created_at DESC LIMIT 1;").fetchone()

            if not target:
                # Even without a recorded episode, update the bucket default arm cleanly when provided
                if context_bucket and context_bucket in CONTEXT_BUCKETS:
                    _update_arm_stats(conn, context_bucket, "concise_direct", clamped, now_iso, is_new_pull=True)
                    return {"status": "APPLIED_TO_ARM", "context_bucket": context_bucket, "reward": clamped, "source": reward_source}
                return None

            ep_id = target["id"]
            bucket = target["context_bucket"]
            action = target["action_name"]
            new_reward = max(-1.0, min(1.0, 0.5 * float(target["reward"]) + clamped))
            baseline = _compute_bucket_baseline(conn, bucket)
            new_adv = round(new_reward - baseline, 4)

            conn.execute(
                "UPDATE rl_episodes SET reward = ?, reward_source = ?, advantage = ? WHERE id = ?;",
                (round(new_reward, 4), reward_source, new_adv, ep_id),
            )
            _update_arm_stats(conn, bucket, action, clamped, now_iso, is_new_pull=False)

            return {
                "status": "REWARD_APPLIED",
                "episode_id": ep_id,
                "context_bucket": bucket,
                "action_name": action,
                "updated_reward": round(new_reward, 4),
                "advantage": new_adv,
                "reward_source": reward_source,
            }
    finally:
        conn.close()


def shape_execution_reward(requires_tool: bool, used_tools: bool, escalated: bool, reply_len: int) -> float:
    """Computes immediate shaped execution reward based on tool compliance and response substance."""
    r = 0.25 if reply_len > 0 else -0.6
    if requires_tool:
        r += 0.35 if used_tools else -0.45
    if escalated and not used_tools:
        r -= 0.15
    return max(-1.0, min(1.0, round(r, 4)))


def get_memory_q_scores() -> Dict[str, float]:
    """Returns learned Q-scores per memory_id for prioritizing high-reward rules in prompts."""
    conn = get_db_connection()
    try:
        _ensure_rl_tables(conn)
        rows = conn.execute("SELECT memory_id, q_score FROM rl_memory_scores;").fetchall()
        return {r["memory_id"]: float(r["q_score"]) for r in rows}
    except Exception:
        return {}
    finally:
        conn.close()


def consolidate_rl_learnings() -> Dict[str, Any]:
    """
    Runs during self-improvement cycles: promotes high-reward policy strategies into long-term
    behavioral insights and trims low-performing confidence scores.
    """
    conn = get_db_connection()
    now_iso = datetime.now(timezone.utc).isoformat()
    promoted = 0
    decayed_memories = 0
    avg_reward = 0.0
    total_episodes = 0

    try:
        with conn:
            _ensure_rl_tables(conn)
            ep_stats = conn.execute("SELECT COUNT(*) AS cnt, AVG(reward) AS avg_r FROM rl_episodes;").fetchone()
            total_episodes = int(ep_stats["cnt"] or 0) if ep_stats else 0
            avg_reward = round(float(ep_stats["avg_r"] or 0.0), 4) if ep_stats else 0.0

            # Decay low-Q memory scores cleanly; boost consistently reinforced ones
            m_rows = conn.execute(
                """
                SELECT m.id, m.confidence_score, m.source, s.q_score, s.pulls
                FROM learned_memories m
                JOIN rl_memory_scores s ON m.id = s.memory_id
                WHERE m.is_active = 1 AND s.pulls >= 3;
                """
            ).fetchall()
            for mr in m_rows:
                q_val = float(mr["q_score"])
                conf = float(mr["confidence_score"])
                if q_val < 0.35 and mr["source"] != "EXPLICIT_USER_COMMAND":
                    new_conf = max(0.2, round(conf - 0.1, 2))
                    conn.execute(
                        "UPDATE learned_memories SET confidence_score = ?, updated_at = ? WHERE id = ?;",
                        (new_conf, now_iso, mr["id"]),
                    )
                    decayed_memories += 1
                elif q_val >= 0.7 and conf < 1.0:
                    new_conf = min(1.0, round(conf + 0.05, 2))
                    conn.execute(
                        "UPDATE learned_memories SET confidence_score = ?, updated_at = ? WHERE id = ?;",
                        (new_conf, now_iso, mr["id"]),
                    )

            # Promote dominant high-reward arm strategy per bucket when proven across >= 3 pulls
            best_arms = conn.execute(
                "SELECT * FROM rl_policy_arms WHERE pulls >= 3 AND mean_reward >= 0.45 ORDER BY mean_reward DESC LIMIT 3;"
            ).fetchall()
            promoted_summaries = [f"{r['context_bucket']}:{r['action_name']}" for r in best_arms]
            promoted = len(best_arms)
    finally:
        conn.close()

    return {
        "total_episodes": total_episodes,
        "mean_episode_reward": avg_reward,
        "decayed_low_reward_memories": decayed_memories,
        "proven_policy_leaders": promoted,
        "leaders": promoted_summaries if total_episodes else [],
    }


def get_rl_status() -> Dict[str, Any]:
    """Returns full telemetry for Contextual Bandit arms and Experience Replay Buffer."""
    conn = get_db_connection()
    now_iso = datetime.now(timezone.utc).isoformat()
    try:
        with conn:
            _ensure_rl_tables(conn)
            for b in CONTEXT_BUCKETS:
                _seed_arms_for_bucket(conn, b, now_iso)
        arms = conn.execute(
            "SELECT * FROM rl_policy_arms ORDER BY context_bucket ASC, ema_q DESC, pulls DESC;"
        ).fetchall()
        ep_row = conn.execute(
            """
            SELECT COUNT(*) AS total,
                   AVG(reward) AS mean_reward,
                   SUM(CASE WHEN reward > 0 THEN 1 ELSE 0 END) AS positive_count
            FROM rl_episodes;
            """
        ).fetchone()
    finally:
        conn.close()

    total_eps = int(ep_row["total"] or 0) if ep_row else 0
    pos_eps = int(ep_row["positive_count"] or 0) if ep_row else 0
    win_rate = round((pos_eps / total_eps) * 100.0, 1) if total_eps > 0 else 0.0

    grouped: Dict[str, List[Dict[str, Any]]] = {}
    for r in arms:
        grouped.setdefault(r["context_bucket"], []).append(
            {
                "action_name": r["action_name"],
                "pulls": int(r["pulls"]),
                "mean_reward": round(float(r["mean_reward"]), 4),
                "ema_q": round(float(r["ema_q"]), 4),
                "alpha": round(float(r["alpha"]), 2),
                "beta": round(float(r["beta"]), 2),
            }
        )

    return {
        "algorithm": "Contextual Bandit (UCB1 + Beta-Bernoulli Thompson Sampling + GRPO Advantage Replay)",
        "total_episodes": total_eps,
        "positive_win_rate_pct": win_rate,
        "mean_reward": round(float(ep_row["mean_reward"] or 0.0), 4) if ep_row else 0.0,
        "context_policies": grouped,
    }


def list_recent_episodes(limit: int = 20) -> List[Dict[str, Any]]:
    """Lists recent RL replay episodes ordered newest-first."""
    conn = get_db_connection()
    try:
        _ensure_rl_tables(conn)
        rows = conn.execute(
            "SELECT * FROM rl_episodes ORDER BY created_at DESC LIMIT ?;",
            (max(1, min(limit, 100)),),
        ).fetchall()
        return [
            {
                "id": r["id"],
                "session_id": r["session_id"],
                "platform": r["platform"],
                "context_bucket": r["context_bucket"],
                "action_name": r["action_name"],
                "model_used": r["model_used"],
                "used_tools": bool(r["used_tools"]),
                "prompt_text": r["prompt_text"],
                "response_text": r["response_text"],
                "reward": float(r["reward"]),
                "reward_source": r["reward_source"],
                "advantage": float(r["advantage"]),
                "created_at": r["created_at"],
            }
            for r in rows
        ]
    finally:
        conn.close()
