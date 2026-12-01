"""Self-Learning Engine & Persona Adaptation Service for Personal AI Manager.

Enables the AI to continuously learn from user interactions, explicit commands,
conversational feedback, and corrections to evolve a warm, human-friendly,
and deeply customized persona.
"""
import re
import uuid
import logging
from datetime import datetime, timezone
from typing import List, Dict, Any, Optional, Tuple

from app.database import get_db_connection
from app.models.learning import (
    LearnedMemory,
    LearnedMemoryCreate,
    MemoryCategoryEnum,
    MemorySourceEnum
)

logger = logging.getLogger(__name__)

# Patterns for explicit learning triggers (stop cleanly before compound reminder clauses)
EXPLICIT_REMEMBER_PATTERNS = [
    r"(?:remember|note down|keep in mind|learn|don't forget|never forget)\s*(?:that|this)?[:\s]+(.+?)(?=\s*(?:;|\n|\band\s+(?:set\s+a?\s*)?remind(?:er)?\b|$))",
    r"from now on[,\s]+(?:always\s+)?(.+?)(?=\s*(?:;|\n|$))",
    r"please (?:remember|note down)[:\s]+(.+?)(?=\s*(?:;|\n|$))"
]

def _notify_agent_memory_changed() -> None:
    """Invalidates cached LangChain agent prompt so new memories take effect immediately."""
    try:
        from app.services import agent_service
        agent_service.invalidate_agent_cache()
    except Exception:
        pass

# Patterns for tone and style preferences
TONE_STYLE_PATTERNS = [
    (r"(?:be|talk|speak|sound)\s+(?:more\s+)?(?:friendly|casual|informal|warm|human|chill|approachable)", "warm_and_casual", "Speak warmly, casually, and conversationally like a close, trusted friend. Avoid robotic or stiff corporate phrasing."),
    (r"(?:be|talk|speak|sound)\s+(?:more\s+)?(?:professional|formal|executive|serious)", "professional_executive", "Maintain a polished, crisp, and high-level executive demeanor with structured strategic clarity."),
    (r"(?:(?:be|keep it|give|make)\s+(?:more\s+)?(?:concise|short|brief|crisp|direct|rush|fast)|don't write long|stop writing long)", "concise_direct", "Keep responses short, crisp, and directly to the point. Avoid fluff or preamble."),
    (r"(?:use|add)\s+(?:more\s+)?(?:emojis|visuals)", "use_emojis", "Use expressive, friendly emojis to make messages vibrant and engaging."),
    (r"(?:stop using|don't use|avoid|no)\s+(?:corporate|buzzwords|jargon|cliches)", "avoid_corporate_jargon", "Strictly avoid corporate buzzwords, generic HR templates, or cliché corporate boilerplate."),
    (r"(?:call me|my name is)\s+([a-zA-Z0-9_\-]+)", "preferred_name", "Address the user as {match}.")
]

# Mutually exclusive keys so switching tones automatically retires contradictory rules
MUTUALLY_EXCLUSIVE_KEYS = {
    "warm_and_casual": {"professional_executive"},
    "professional_executive": {"warm_and_casual"},
}

_TOPIC_STOPWORDS = {
    "the", "is", "are", "was", "were", "a", "an", "on", "at", "in", "to", "for",
    "of", "and", "or", "my", "our", "this", "that", "it", "be", "with", "important",
    "schedule", "deadline", "working", "user", "preference", "career", "goal", "primary",
    "next", "today", "tomorrow", "morning", "evening", "night", "will", "should"
}

# Patterns for corrections and dislikes
CORRECTION_PATTERNS = [
    r"^(?:no|actually|that's wrong|incorrect)[,\s]+(.+)",
    r"^i (?:don't like|hate|dislike)\s+(?:when you|it when you)?\s*(.+)"
]


def _tokenize_topic(text: str) -> set[str]:
    words = re.findall(r"[a-z0-9]+", (text or "").lower())
    return {w for w in words if len(w) >= 2 and w not in _TOPIC_STOPWORDS}


def _supersede_conflicts_in_conn(conn, clean_key: str, clean_cat: str, clean_content: str, now_iso: str) -> int:
    """Deactivates contradictory style keys or semantically superseded active memories."""
    superseded = 0
    # 1. Explicit mutually exclusive style pairs
    for conflict_k in MUTUALLY_EXCLUSIVE_KEYS.get(clean_key, set()):
        cur = conn.execute(
            "UPDATE learned_memories SET is_active = 0, updated_at = ? WHERE key = ? AND is_active = 1;",
            (now_iso, conflict_k),
        )
        superseded += cur.rowcount

    # 2. Topic update superseding for schedules / corrections / user preferences
    new_tokens = _tokenize_topic(clean_content)
    if not new_tokens:
        return superseded

    # Extract anchor nouns for schedules (e.g. 'exam', 'viva', 'interview', 'project')
    schedule_anchors = {"exam", "test", "quiz", "viva", "interview", "presentation", "lab", "deadline", "submission"}
    new_sched_anchors = new_tokens.intersection(schedule_anchors)

    if clean_cat in ("FACTUAL_KNOWLEDGE", "CORRECTION", "PREFERENCE"):
        rows = conn.execute(
            "SELECT id, key, category, content FROM learned_memories WHERE is_active = 1 AND key != ?;",
            (clean_key,),
        ).fetchall()
        for r in rows:
            old_tokens = _tokenize_topic(r["content"])
            if not old_tokens:
                continue
            overlap = len(new_tokens & old_tokens) / max(1, min(len(new_tokens), len(old_tokens)))
            same_schedule_subject = bool(
                new_sched_anchors
                and (old_tokens & new_sched_anchors)
                and len((new_tokens & old_tokens) - schedule_anchors) >= 1
            )
            if (overlap >= 0.72 and len(new_tokens & old_tokens) >= 2) or same_schedule_subject:
                conn.execute(
                    "UPDATE learned_memories SET is_active = 0, updated_at = ? WHERE id = ?;",
                    (now_iso, r["id"]),
                )
                superseded += 1
    return superseded


def add_or_update_memory(
    category: str,
    key: str,
    content: str,
    source: str = "EXPLICIT_USER_COMMAND",
    confidence_score: float = 1.0
) -> LearnedMemory:
    """Creates, reinforces, or updates a persistent learned memory while resolving contradictions."""
    conn = get_db_connection()
    now_iso = datetime.now(timezone.utc).isoformat()
    clean_cat = category.upper().strip()
    clean_key = key.strip().lower()
    clean_content = content.strip()

    try:
        with conn:
            _supersede_conflicts_in_conn(conn, clean_key, clean_cat, clean_content, now_iso)

            # Check if key already exists (or exact normalized content already active)
            cur = conn.execute("SELECT id, confidence_score FROM learned_memories WHERE key = ?;", (clean_key,))
            existing = cur.fetchone()

            if existing:
                real_id = existing["id"]
                boosted_conf = min(1.0, max(confidence_score, float(existing["confidence_score"] or 0.8) + 0.05))
                conn.execute("""
                UPDATE learned_memories
                SET content = ?, category = ?, source = ?, confidence_score = ?, is_active = 1, updated_at = ?
                WHERE id = ?;
                """, (clean_content, clean_cat, source, boosted_conf, now_iso, real_id))
            else:
                real_id = str(uuid.uuid4())
                conn.execute("""
                INSERT INTO learned_memories (
                    id, category, key, content, source, confidence_score, is_active, created_at, updated_at
                ) VALUES (?, ?, ?, ?, ?, ?, 1, ?, ?);
                """, (real_id, clean_cat, clean_key, clean_content, source, confidence_score, now_iso, now_iso))

        logger.info("Learned memory saved [%s]: %s -> %s", clean_cat, clean_key, clean_content[:60])
        _notify_agent_memory_changed()
        return get_memory_by_id(real_id)
    finally:
        conn.close()


def get_memory_by_id(memory_id: str) -> Optional[LearnedMemory]:
    """Fetches a specific learned memory by ID."""
    conn = get_db_connection()
    try:
        cur = conn.execute("SELECT * FROM learned_memories WHERE id = ?;", (memory_id,))
        row = cur.fetchone()
        if not row:
            return None
        return _row_to_memory(row)
    finally:
        conn.close()


def get_memory_by_key(key: str) -> Optional[LearnedMemory]:
    """Fetches a specific learned memory by key."""
    conn = get_db_connection()
    try:
        cur = conn.execute("SELECT * FROM learned_memories WHERE key = ? AND is_active = 1;", (key.strip().lower(),))
        row = cur.fetchone()
        if not row:
            return None
        return _row_to_memory(row)
    finally:
        conn.close()


def list_active_memories(category: Optional[str] = None) -> List[LearnedMemory]:
    """Retrieves all active learned memories."""
    conn = get_db_connection()
    try:
        if category:
            cur = conn.execute("""
            SELECT * FROM learned_memories
            WHERE is_active = 1 AND category = ?
            ORDER BY updated_at DESC;
            """, (category.upper().strip(),))
        else:
            cur = conn.execute("""
            SELECT * FROM learned_memories
            WHERE is_active = 1
            ORDER BY CASE category
                WHEN 'COMMUNICATION_STYLE' THEN 1
                WHEN 'PREFERENCE' THEN 2
                WHEN 'CORRECTION' THEN 3
                ELSE 4 END, updated_at DESC;
            """)
        rows = cur.fetchall()
        return [_row_to_memory(r) for r in rows]
    finally:
        conn.close()


def resolve_memory_by_index_or_key(identifier: str) -> Optional[LearnedMemory]:
    """Resolves an active learned memory from 'm1'/'1', ID prefix, key, or text match."""
    target = (identifier or "").strip()
    if not target:
        return None
    low = target.lower()
    mems = get_clean_active_memories()
    idx_match = re.match(r"^m?(\d+)$", low)
    if idx_match:
        idx = int(idx_match.group(1)) - 1
        if 0 <= idx < len(mems):
            return mems[idx]
    for m in mems:
        if m.id.lower() == low or m.key.lower() == low or m.id.lower().startswith(low):
            return m
    for m in mems:
        if low in m.key.lower() or low in m.content.lower():
            return m
    return None


def deactivate_memory(memory_id_or_key: str) -> bool:
    """Soft-deletes/deactivates a memory by index ('m1'/'1'), ID, short ID, key, or content match."""
    target = (memory_id_or_key or "").strip()
    target_lower = target.lower()

    # Support 1-based list selection like '/forget m1' or '/forget 1'
    if re.match(r"^m?\d+$", target_lower):
        resolved = resolve_memory_by_index_or_key(target)
        if resolved:
            target = resolved.id
            target_lower = resolved.id.lower()

    conn = get_db_connection()
    now_iso = datetime.now(timezone.utc).isoformat()
    changed = False
    try:
        with conn:
            for query, params in (
                (
                    "UPDATE learned_memories SET is_active = 0, updated_at = ? WHERE is_active = 1 AND (id = ? OR key = ?);",
                    (now_iso, target, target_lower)
                ),
                (
                    "UPDATE learned_memories SET is_active = 0, updated_at = ? WHERE is_active = 1 AND id LIKE ?;",
                    (now_iso, f"{target}%")
                ),
                (
                    "UPDATE learned_memories SET is_active = 0, updated_at = ? WHERE is_active = 1 AND (LOWER(key) LIKE ? OR LOWER(content) LIKE ?);",
                    (now_iso, f"%{target_lower}%", f"%{target_lower}%")
                ),
            ):
                cur = conn.execute(query, params)
                if cur.rowcount > 0:
                    changed = True
                    break

        if changed:
            _notify_agent_memory_changed()
        return changed
    finally:
        conn.close()


def extract_learnings_from_user_text(text: str) -> Optional[Dict[str, Any]]:
    """
    Real-time semantic learning detector:
    Parses conversational user input to automatically extract style preferences,
    explicit memory instructions, or behavioral feedback.
    """
    clean_text = text.strip()
    clean_lower = clean_text.lower()

    # 1. Check for explicit "remember that / note down that / from now on"
    for pat in EXPLICIT_REMEMBER_PATTERNS:
        match = re.search(pat, clean_text, re.IGNORECASE)
        if match:
            learned_content = match.group(1).strip()
            key_slug = re.sub(r"[^a-z0-9_]+", "_", learned_content[:30].lower()).strip("_")
            mem = add_or_update_memory(
                category="PREFERENCE",
                key=f"user_{key_slug}",
                content=learned_content,
                source="EXPLICIT_USER_COMMAND",
                confidence_score=1.0
            )
            return {
                "type": "EXPLICIT_MEMORY",
                "key": mem.key,
                "content": mem.content,
                "acknowledgment": f"🧠 *Memory Learned!*\nI've noted that down: _\"{learned_content}\"_\nI'll remember this in our future conversations! ✨"
            }

    # Prevent transient questions or action requests from polluting long-term memories
    if clean_text.endswith("?") or re.match(
        r"^(?:search|google|verify|check|send|email|mail|post|publish|remind|list|show|what|is|are|can|could|how|why|who)\b",
        clean_lower
    ):
        return None

    # 2. Check for conversational style / tone feedback
    for pat, key, instruction_tmpl in TONE_STYLE_PATTERNS:
        match = re.search(pat, clean_lower)
        if match:
            if "{match}" in instruction_tmpl:
                val = match.group(1).title() if match.groups() else ""
                instruction = instruction_tmpl.replace("{match}", val)
            else:
                instruction = instruction_tmpl
                
            mem = add_or_update_memory(
                category="COMMUNICATION_STYLE",
                key=key,
                content=instruction,
                source="AUTOMATIC_EXTRACTION",
                confidence_score=0.95
            )
            return {
                "type": "TONE_ADAPTATION",
                "key": mem.key,
                "content": mem.content,
                "acknowledgment": f"✨ *Style Adapted!*\nGot it! I've updated my tone: _\"{instruction}\"_\nFrom now on, I'll keep our conversations friendly, warm, and natural! 🤝"
            }

    # 3. Check for corrections ("no, actually...", "i don't like when you...")
    for pat in CORRECTION_PATTERNS:
        match = re.search(pat, clean_text, re.IGNORECASE)
        if match:
            correction_text = match.group(1).strip()
            key_slug = re.sub(r"[^a-z0-9_]+", "_", correction_text[:25].lower()).strip("_")
            mem = add_or_update_memory(
                category="CORRECTION",
                key=f"corr_{key_slug}",
                content=f"Correction from user: {correction_text}",
                source="AUTOMATIC_EXTRACTION",
                confidence_score=0.9
            )
            return {
                "type": "CORRECTION",
                "key": mem.key,
                "content": mem.content,
                "acknowledgment": f"💡 *Correction Learned!*\nThank you for correcting me! I've saved: _\"{correction_text}\"_ and will adapt right away."
            }

    # 4. Check for implicit factual knowledge, exams, habits, and project context
    AUTO_FACT_PATTERNS = [
        (r"(?:i am working on|i'm working on|my project is|my current project is)\s+([^.!?\n]+)", "project", "Working on: {match}"),
        (r"(?:my|our)\s+((?:[a-zA-Z0-9\-]+\s+){0,3}(?:exam|test|quiz|viva|interview|presentation|lab|deadline|submission)\s+(?:is|are)\s+[^.!?\n]+)", "schedule", "Important schedule/deadline: {match}"),
        (r"(?:my goal is|i want to become|i am targeting|i want to work as|aiming for)\s+([^.!?\n]+)", "goal", "Career goal: {match}"),
        (r"(?:i code in|i program in|my favorite language is)\s+([^.!?\n]+)", "tech", "Primary technical tools: {match}"),
        (r"(?:my college is|i study at|i'm studying at)\s+([^.!?\n]+)", "education", "Studying at: {match}"),
        (r"(?:i usually|i normally|every morning i|every night i)\s+([^.!?\n]+)", "habit", "Daily routine/habit: {match}"),
        (r"(?:i prefer to|i like when|i really like|my favorite)\s+([^.!?\n]+)", "preference", "User preference: {match}")
    ]
    for pat, key, tmpl in AUTO_FACT_PATTERNS:
        match = re.search(pat, clean_text, re.IGNORECASE)
        if match:
            extracted = match.group(1).strip()
            if 2 < len(extracted) < 120:
                formatted = tmpl.replace("{match}", extracted)
                key_slug = re.sub(r"[^a-z0-9_]+", "_", extracted[:25].lower()).strip("_")
                mem = add_or_update_memory(
                    category="FACTUAL_KNOWLEDGE",
                    key=f"{key}_{key_slug}",
                    content=formatted,
                    source="AUTOMATIC_EXTRACTION",
                    confidence_score=0.9
                )
                return {
                    "type": "AUTO_FACT",
                    "key": mem.key,
                    "content": mem.content,
                    "acknowledgment": f"🧠 *Noted & Saved to Memory!*\nI've learned: _\"{formatted}\"_\nI'll remember this across all our future conversations! ✨"
                }

    return None


_NOISY_PROMPT_PREFIXES = ("feedback_", "web_edge_tpu", "tmp_", "mock_")
_NOISY_PROMPT_SUBSTRINGS = (
    "great warm response, loved the enthusiasm",
    "edgetpu.example.com",
    "short bullet point answers?",
)


def _is_noisy_memory(m: LearnedMemory) -> bool:
    key_low = (m.key or "").lower().strip()
    content_low = (m.content or "").lower().strip()
    if any(key_low.startswith(pfx) for pfx in _NOISY_PROMPT_PREFIXES):
        return True
    if any(sub in content_low for sub in _NOISY_PROMPT_SUBSTRINGS):
        return True
    return not content_low


def get_clean_active_memories(limit: Optional[int] = None) -> List[LearnedMemory]:
    """Returns deduplicated, high-signal active memories ranked by RL Q-score, confidence, and recency."""
    memories = list_active_memories()
    cleaned: List[LearnedMemory] = []
    seen = set()
    for m in memories:
        if _is_noisy_memory(m):
            continue
        norm = m.content.strip().lower()
        if norm in seen:
            continue
        seen.add(norm)
        cleaned.append(m)

    try:
        from app.services import rl_service
        q_map = rl_service.get_memory_q_scores()
        if q_map:
            cleaned.sort(
                key=lambda m: (round(q_map.get(m.id, 0.5), 3), m.confidence_score, m.updated_at),
                reverse=True,
            )
    except Exception:
        pass

    return cleaned[:limit] if limit else cleaned


def compile_learned_prompt_instructions(max_rules: int = 12) -> str:
    """
    Compiles deduplicated, high-signal learned memories and styles into a concise
    prompt block without injecting test noise or repetitive prompt bloat.
    """
    cleaned = get_clean_active_memories(limit=max_rules)
    if not cleaned:
        return ""

    filtered_lines = [f"• [{m.category.value}] {m.content.strip()}" for m in cleaned]
    lines = [
        "=== SELF-LEARNED ADAPTIVE USER PREFERENCES & PERSONA ===",
        "Follow these active preferences cleanly and naturally:\n",
        *filtered_lines,
        "\nApply these preferences concisely without repeating them back verbatim unless asked."
    ]
    return "\n".join(lines)


def build_one_by_one_reminder_and_memory_list(include_delivered: bool = True) -> str:
    """
    Builds a crisp, numbered 1-by-1 list separating time-bound Reminders (tasks)
    from persistent Remembered Facts/Rules so Mohil can review or act one by one.
    """
    from app.services import reminder_service

    sched_rems = reminder_service.list_reminders(status="SCHEDULED")
    deliv_rems = reminder_service.list_reminders(status="DELIVERED") if include_delivered else []
    reminders = sched_rems + deliv_rems[:3]
    memories = get_clean_active_memories(limit=25)

    lines: List[str] = ["📋 *REMINDERS & REMEMBERED ITEMS (1 by 1)*"]

    lines.append(f"\n⏰ *REMINDERS ({len(reminders)}):* — Time-triggered alerts")
    if not reminders:
        lines.append("1. _None right now._ (Add one: `reminder in 30m Check battery`)")
    else:
        for idx, r in enumerate(reminders[:12], 1):
            ist_str = reminder_service.format_ist_timestamp(r.remind_at)
            st_tag = "DUE" if r.status.value == "DELIVERED" else "SCHEDULED"
            lines.append(f"{idx}. *{r.delivery_message or 'Reminder'}* — `{ist_str}` `[{st_tag} | r{idx} / {r.id[:8]}]`")
        lines.append("👉 Act 1-by-1: `snooze r1 15` or `dismiss r1` | Add: `reminder <when> <task>`")

    lines.append(f"\n🧠 *REMEMBERED ({len(memories)}):* — Permanent facts & rules")
    if not memories:
        lines.append("1. _No custom rules saved yet._ (Add one: `remember Always keep answers short`)")
    else:
        for idx, m in enumerate(memories[:15], 1):
            conf_pct = int(round(m.confidence_score * 100))
            lines.append(f"{idx}. `[{m.category.value}]` {m.content.strip()} `[{conf_pct}% | m{idx} / {m.id[:8]}]`")
        lines.append("👉 Act 1-by-1: `/forget m1` (or `/forget <id>`) | Add: `remember <fact/rule>`")

    return "\n".join(lines)


def parse_dual_reminder_and_remember(text: str, channel: str = "TELEGRAM") -> Optional[Dict[str, Any]]:
    """
    Handles bare or compound 'reminder' and 'remember' inputs:
    - Bare list keywords ('reminder and remember', 'list reminder and remember', 'reminder', 'remember')
    - Dual inputs containing BOTH reminder + remember clauses in one message
    - Natural reminder phrases ('reminder in 30m check battery', 'remind me 9am submit assignment')
    """
    from app.services import reminder_service

    clean = (text or "").strip()
    low = clean.lower()
    has_reminder_kw = bool(re.search(r"\b(?:reminders?|remind)\b", low))
    has_remember_kw = bool(re.search(r"\b(?:remember|remembered)\b", low))

    if not (has_reminder_kw or has_remember_kw):
        return None

    # 1. Pure list / inspection requests (including two-word 'reminder remember' / 'reminder and remember')
    stripped_filler = re.sub(
        r"\b(?:give|me|my|show|list|view|get|all|the|a|to|and|this|one|by|both|upcoming|active|saved|task|tisk|tasks|with|for)\b",
        " ",
        low,
    )
    stripped_filler = re.sub(r"[^a-z0-9]+", " ", stripped_filler).strip()
    if stripped_filler in ("reminder remember", "remember reminder", "reminders remember", "remember reminders"):
        return {"mode": "LIST_BOTH", "reply": build_one_by_one_reminder_and_memory_list()}

    if stripped_filler in ("reminder", "reminders", "remind"):
        rems = reminder_service.list_reminders(status="SCHEDULED")
        lines = [f"⏰ *REMINDERS ({len(rems)}):*"]
        if not rems:
            lines.append("1. _Zero scheduled reminders._\nAdd anytime: `reminder in 30m check drone battery`")
        else:
            for idx, r in enumerate(rems[:12], 1):
                lines.append(f"{idx}. *{r.delivery_message}* — `{reminder_service.format_ist_timestamp(r.remind_at)}` `[r{idx} / {r.id[:8]}]`")
            lines.append("\n👉 Reply `snooze r1 15` or `dismiss r1`, or add `reminder tomorrow 9am <task>`.")
        return {"mode": "LIST_REMINDERS", "reply": "\n".join(lines)}

    if stripped_filler in ("remember", "remembered"):
        mems = get_clean_active_memories(limit=15)
        lines = [f"🧠 *REMEMBERED ({len(mems)}):*"]
        if not mems:
            lines.append("1. _Nothing custom saved yet._\nTeach me: `remember Keep replies brief`")
        else:
            for idx, m in enumerate(mems, 1):
                conf_pct = int(round(m.confidence_score * 100))
                lines.append(f"{idx}. `[{m.category.value}]` {m.content.strip()} `[{conf_pct}% | m{idx} / {m.id[:8]}]`")
            lines.append("\n👉 Reply `/forget m1` to remove one, or `remember <fact>` to teach a new one.")
        return {"mode": "LIST_MEMORIES", "reply": "\n".join(lines)}

    # 2. If user is asking a lookup question about remembered items / reminders, don't overwrite DB
    if low.endswith("?") and any(k in low for k in ("what ", "list ", "show ", "do i have", "did you")):
        if has_reminder_kw and has_remember_kw:
            return {"mode": "LIST_BOTH", "reply": build_one_by_one_reminder_and_memory_list()}
        return None

    # 3. Compound OR single actionable 'reminder' / 'remember' execution
    # Split cleanly if both appear in one prompt
    if has_reminder_kw and has_remember_kw:
        clauses = re.split(r"\s*(?:;|\n|\band\s+(?:also\s+|please\s+)?(?=(?:set\s+a?\s*)?(?:remind(?:er)?|remember)\b))\s*", clean, flags=re.IGNORECASE)
        created_rems = []
        created_mems = []
        for cl in clauses:
            cl_s = cl.strip()
            if not cl_s:
                continue
            cl_low = cl_s.lower()
            if re.search(r"\b(?:remember|note down|keep in mind)\b", cl_low) and not re.match(r"^(?:set\s+)?remind(?:er)?\b", cl_low):
                res_mem = extract_learnings_from_user_text(cl_s)
                if res_mem:
                    created_mems.append(res_mem["content"])
                else:
                    body = re.sub(r"^.*?\bremember\b(?:\s+that|\s+this)?[:\s]*", "", cl_s, flags=re.IGNORECASE).strip()
                    if len(body) > 2:
                        slug = re.sub(r"[^a-z0-9_]+", "_", body[:28].lower()).strip("_")
                        saved = add_or_update_memory("PREFERENCE", f"user_{slug}", body, "EXPLICIT_USER_COMMAND")
                        created_mems.append(saved.content)
            elif re.search(r"\b(?:remind(?:er)?)\b", cl_low):
                msg_part, when_part = reminder_service.parse_reminder_clause(cl_s)
                rem, ist_str = reminder_service.schedule_smart_reminder(msg_part, when_str=when_part, channel=channel)
                created_rems.append(f"{msg_part} — `{ist_str}` (`{rem.id[:8]}`)")

        if created_rems or created_mems:
            out_lines = ["✅ *Processed Both Reminder & Remembered Rules:*"]
            for i, item in enumerate(created_rems, 1):
                out_lines.append(f"⏰ Reminder {i}: {item}")
            for i, item in enumerate(created_mems, 1):
                out_lines.append(f"🧠 Remembered {i}: _{item}_")
            out_lines.append("\nType `reminder and remember` anytime for your full 1-by-1 list.")
            return {
                "mode": "DUAL_SAVED",
                "reminders_count": len(created_rems),
                "memories_count": len(created_mems),
                "reply": "\n".join(out_lines),
            }

    # 4. Single natural reminder phrasing (e.g. "reminder in 20m check email", "remind me 9am submit assignment")
    if has_reminder_kw and not has_remember_kw:
        if re.match(r"^(?:set\s+a?\s*|add\s+a?\s*)?(?:reminder|remind\s+me)\b", low) and len(clean.split()) >= 3:
            msg_part, when_part = reminder_service.parse_reminder_clause(clean)
            rem, ist_str = reminder_service.schedule_smart_reminder(msg_part, when_str=when_part, channel=channel)
            return {
                "mode": "REMINDER_SAVED",
                "reply": f"⏰ Reminder set: *{msg_part}* at `{ist_str}` _(Ref: `{rem.id[:8]}`)_.",
            }

    return None


def run_self_improvement_cycle() -> Dict[str, Any]:
    """
    Upgrades Meiyon's self-learning intelligence:
    1. Audits and deactivates duplicate, noisy, or conflicting rules.
    2. Reinforces explicit rules and decays contradictory low-confidence auto-facts.
    3. Reflects on recent user turns in agent_conversations to capture missed facts/preferences.
    4. Invalidates stale agent prompt cache and logs an audit entry.
    """
    conn = get_db_connection()
    now_iso = datetime.now(timezone.utc).isoformat()
    reviewed = 0
    noise_pruned = 0
    duplicates_merged = 0
    conflicts_resolved = 0
    new_insights = 0

    try:
        with conn:
            rows = conn.execute(
                "SELECT * FROM learned_memories WHERE is_active = 1 ORDER BY updated_at DESC;"
            ).fetchall()
            reviewed = len(rows)

            seen_norm: Dict[str, str] = {}
            seen_keys = set()

            for r in rows:
                mem = _row_to_memory(r)
                if _is_noisy_memory(mem):
                    conn.execute(
                        "UPDATE learned_memories SET is_active = 0, updated_at = ? WHERE id = ?;",
                        (now_iso, mem.id),
                    )
                    noise_pruned += 1
                    continue

                # Resolve mutual style conflicts (keep newest updated row, retire older conflicting one)
                if mem.key in seen_keys:
                    continue
                seen_keys.add(mem.key)
                for conflict_k in MUTUALLY_EXCLUSIVE_KEYS.get(mem.key, set()):
                    if conflict_k not in seen_keys:
                        cur_conf = conn.execute(
                            "UPDATE learned_memories SET is_active = 0, updated_at = ? WHERE key = ? AND is_active = 1;",
                            (now_iso, conflict_k),
                        )
                        conflicts_resolved += cur_conf.rowcount
                        seen_keys.add(conflict_k)

                norm_c = mem.content.strip().lower()
                if norm_c in seen_norm:
                    conn.execute(
                        "UPDATE learned_memories SET is_active = 0, updated_at = ? WHERE id = ?;",
                        (now_iso, mem.id),
                    )
                    duplicates_merged += 1
                    continue
                seen_norm[norm_c] = mem.id

                # Reinforce high-signal explicit rules gently; decay stale low-confidence entries
                if mem.source == MemorySourceEnum.EXPLICIT_USER_COMMAND and mem.confidence_score < 1.0:
                    conn.execute(
                        "UPDATE learned_memories SET confidence_score = ?, updated_at = ? WHERE id = ?;",
                        (min(1.0, round(mem.confidence_score + 0.05, 2)), now_iso, mem.id),
                    )
                elif mem.confidence_score < 0.35:
                    conn.execute(
                        "UPDATE learned_memories SET is_active = 0, updated_at = ? WHERE id = ?;",
                        (now_iso, mem.id),
                    )
                    noise_pruned += 1

            # Reflect on recent user turns for missed explicit facts/preferences
            try:
                user_rows = conn.execute(
                    "SELECT content FROM agent_conversations WHERE role = 'user' ORDER BY created_at DESC LIMIT 25;"
                ).fetchall()
                recent_user_texts = [(ur["content"] or "").strip() for ur in user_rows if (ur["content"] or "").strip()]
            except Exception:
                recent_user_texts = []
    finally:
        conn.close()

    # Run reflection extraction after closing primary connection
    for txt in recent_user_texts:
        existing_low = [m.content.lower() for m in get_clean_active_memories(limit=30)]
        if any(txt.lower() in ex for ex in existing_low):
            continue
        extracted = extract_learnings_from_user_text(txt)
        if extracted and extracted.get("content", "").lower() not in existing_low:
            new_insights += 1

    _notify_agent_memory_changed()
    active_after = len(get_clean_active_memories())

    rl_summary: Dict[str, Any] = {}
    try:
        from app.services import rl_service
        rl_summary = rl_service.consolidate_rl_learnings()
    except Exception:
        pass

    try:
        from app.services import audit_service
        audit_service.log_audit(
            action_type="SELF_IMPROVEMENT_CYCLE",
            target_entity="learned_memories",
            details={
                "reviewed": reviewed,
                "noise_pruned": noise_pruned,
                "duplicates_merged": duplicates_merged,
                "conflicts_resolved": conflicts_resolved,
                "new_insights": new_insights,
                "active_rules_count": active_after,
                "rl_consolidation": rl_summary,
            },
            status="SUCCESS",
        )
    except Exception:
        pass

    return {
        "status": "SUCCESS",
        "memories_reviewed": reviewed,
        "noise_pruned": noise_pruned,
        "duplicates_merged": duplicates_merged,
        "conflicts_resolved": conflicts_resolved,
        "new_insights_learned": new_insights,
        "active_rules_count": active_after,
        "rl_consolidation": rl_summary,
    }


def _row_to_memory(row: Any) -> LearnedMemory:
    """Helper to convert sqlite3.Row to LearnedMemory model."""
    raw_category = row["category"]
    if raw_category in ("FACT", "FACTS"):
        category_enum = MemoryCategoryEnum.FACTUAL_KNOWLEDGE
    else:
        try:
            category_enum = MemoryCategoryEnum(raw_category)
        except ValueError:
            category_enum = MemoryCategoryEnum.FACTUAL_KNOWLEDGE

    return LearnedMemory(
        id=row["id"],
        category=category_enum,
        key=row["key"],
        content=row["content"],
        source=MemorySourceEnum(row["source"]),
        confidence_score=float(row["confidence_score"]),
        is_active=bool(row["is_active"]),
        created_at=row["created_at"],
        updated_at=row["updated_at"]
    )
