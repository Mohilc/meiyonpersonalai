"""Collaborative Multi-Agent Orchestrator & Peer-to-Peer Delegation Engine for Meiyon.

Architecture:
- 8 specialized named agents (`supervisor` + 7 domain specialists: `comms`, `academic`,
  `career`, `planner`, `research`, `security_rag`, `perception`).
- Every incoming request is routed by the Supervisor to the highest-fit specialist (or coordinated
  multi-domain plan), and ANY agent can call ANY other specialist mid-workflow via
  `ask_agent_for_help(target_agent, task_or_question, reason)`.
- Cycle detection (`call_stack`), recursion caps (`max_depth=3`, `max_handoffs=4`), SQLite audit
  persistence (`agent_handoffs`), and MeiyonGate / NVIDIA NIM fast-to-reasoning escalation keep
  multi-agent workflows smooth, observable, and reliable.
"""
import contextvars
import logging
import re
import time
import uuid
from datetime import datetime, timezone
from typing import Any, Dict, List, Optional, Tuple

from app.database import get_db_connection
from app.services import audit_service

logger = logging.getLogger(__name__)

# Active multi-agent workflow context & active specialist role for cached agent builders
_WORKFLOW_CTX: contextvars.ContextVar[Optional[Dict[str, Any]]] = contextvars.ContextVar(
    "meiyon_multi_agent_workflow_ctx", default=None
)
_ACTIVE_SPECIALIST_ROLE: contextvars.ContextVar[Optional[str]] = contextvars.ContextVar(
    "meiyon_active_specialist_role", default=None
)
_LAST_WORKFLOW_BY_SESSION: Dict[str, Dict[str, Any]] = {}


# ==============================================================================
# 1. MULTI-AGENT REGISTRY & ROUTING SPECIFICATION
# ==============================================================================

AGENT_REGISTRY: Dict[str, Dict[str, Any]] = {
    "supervisor": {
        "name": "Meiyon Supervisor Agent",
        "short_role": "Master Router & Coordinator",
        "description": (
            "Coordinates multi-domain tasks, breaks down complex goals across specialists, "
            "and synthesizes final answers cleanly."
        ),
        "tools": [
            "get_executive_briefing",
            "rag_jev_knowledge_search",
            "list_reminders_and_memories",
        ],
    },
    "comms": {
        "name": "Communications & Inbox Agent",
        "short_role": "Gmail & LinkedIn Specialist",
        "description": (
            "Syncs live Gmail IMAP/SMTP inbox, reads/sends/stages replies to emails, "
            "and manages LinkedIn inbox messages, invitations, profiles, and posts."
        ),
        "tools": [
            "get_recent_inbox_emails",
            "read_specific_email",
            "send_email_message",
            "stage_incoming_email_reply",
            "check_linkedin_inbox",
            "get_linkedin_profile_info",
            "publish_linkedin_post",
            "send_linkedin_connection_invite",
        ],
    },
    "academic": {
        "name": "Academic Copilot Agent",
        "short_role": "Attendance & Assignments Specialist",
        "description": (
            "Tracks college attendance percentages, 75% compliance risks, absences, "
            "and academic assignments/deadlines."
        ),
        "tools": [
            "get_college_attendance",
            "mark_subject_attendance",
            "get_pending_assignments",
            "add_college_assignment",
        ],
    },
    "career": {
        "name": "Career & Autofill Agent",
        "short_role": "Applications, Jobs & Form Autofill",
        "description": (
            "Parses and autofills online job portals and Google Forms, checks role fit, "
            "and coordinates application follow-ups."
        ),
        "tools": [
            "autofill_link_or_form",
            "verify_company_details",
            "search_google_web",
            "get_executive_briefing",
        ],
    },
    "planner": {
        "name": "Planner, Reminders & Memory Agent",
        "short_role": "Tasks, Reminders & Self-Learning",
        "description": (
            "Manages scheduled tasks, natural-time reminders (snooze/dismiss/list), "
            "permanent learned memories, 1-by-1 reviews, and self-improvement reflection."
        ),
        "tools": [
            "list_scheduled_tasks",
            "add_task_commitment",
            "complete_task_commitment",
            "schedule_reminder",
            "list_upcoming_reminders",
            "snooze_active_reminder",
            "dismiss_active_reminder",
            "remember_user_rule",
            "get_learned_memories",
            "list_reminders_and_memories",
            "reflect_and_improve_self",
            "get_executive_briefing",
        ],
    },
    "research": {
        "name": "Web Research & Company Intel Agent",
        "short_role": "Google Search & Company Verifier",
        "description": (
            "Runs live Google Search via SerpApi and verifies employer authenticity, "
            "domains, websites, and news."
        ),
        "tools": [
            "search_google_web",
            "verify_company_details",
            "rag_jev_knowledge_search",
        ],
    },
    "security_rag": {
        "name": "Security & Hybrid RAG+JEV Agent",
        "short_role": "RAG+JEV Evidence & Scam Verifier",
        "description": (
            "Performs 3-axis Joint Evidence Verification (RAG+JEV), prompt-injection scanning, "
            "Verification RAG pgvector allowlist checks, and fraud risk auditing."
        ),
        "tools": [
            "rag_jev_knowledge_search",
            "verify_sender_security_context",
            "verify_company_details",
            "get_recent_inbox_emails",
        ],
    },
    "perception": {
        "name": "Vision & Voice Multimodal Agent",
        "short_role": "Image Vision, OCR & Voice ASR",
        "description": (
            "Sees and recognizes objects, screenshots, UIs, and OCR text in images, "
            "and transcribes spoken voice recordings."
        ),
        "tools": [
            "see_and_recognize_image",
            "recognize_voice_message",
            "rag_jev_knowledge_search",
        ],
    },
}

AGENT_ALIASES: Dict[str, str] = {
    "mail": "comms",
    "email": "comms",
    "gmail": "comms",
    "linkedin": "comms",
    "inbox": "comms",
    "communications": "comms",
    "college": "academic",
    "attendance": "academic",
    "assignment": "academic",
    "assignments": "academic",
    "job": "career",
    "jobs": "career",
    "autofill": "career",
    "form": "career",
    "resume": "career",
    "task": "planner",
    "tasks": "planner",
    "reminder": "planner",
    "reminders": "planner",
    "memory": "planner",
    "remember": "planner",
    "briefing": "planner",
    "reflect": "planner",
    "web": "research",
    "google": "research",
    "search": "research",
    "company": "research",
    "security": "security_rag",
    "rag": "security_rag",
    "jev": "security_rag",
    "scam": "security_rag",
    "phishing": "security_rag",
    "verify": "security_rag",
    "vision": "perception",
    "image": "perception",
    "voice": "perception",
    "audio": "perception",
    "ocr": "perception",
    "multimodal": "perception",
    "coordinator": "supervisor",
    "orchestrator": "supervisor",
}

_ROUTING_KEYWORDS: Dict[str, Tuple[Tuple[str, float], ...]] = {
    "comms": (
        ("gmail", 3.0), ("inbox", 3.0), ("unread", 2.5), ("email", 2.4), ("mail", 2.0),
        ("linkedin", 3.0), ("connection", 2.0), ("reply", 2.0), ("send mail", 3.0), ("publish", 2.0),
    ),
    "academic": (
        ("attendance", 3.2), ("absent", 3.0), ("present", 2.5), ("75%", 3.0),
        ("assignment", 3.0), ("assignments", 3.0), ("college", 2.2), ("subject", 2.0), ("syllabus", 2.0),
    ),
    "career": (
        ("autofill", 3.5), ("form", 2.6), ("greenhouse", 3.0), ("lever.co", 3.0),
        ("docs.google.com/forms", 3.5), ("job", 2.2), ("apply", 2.2), ("internship", 2.4), ("resume", 2.4),
    ),
    "planner": (
        ("remind", 2.8), ("reminder", 3.0), ("reminders", 3.0), ("snooze", 2.8), ("dismiss", 2.8),
        ("remember", 2.8), ("memory", 2.6), ("task", 2.4), ("tasks", 2.4),
        ("briefing", 2.5), ("reflect", 2.6), ("improve self", 2.8),
    ),
    "research": (
        ("search", 2.5), ("google", 2.8), ("latest", 1.8), ("news", 2.0),
        ("company", 2.5), ("valid company", 3.2), ("legit", 2.2), ("look up", 2.2),
    ),
    "security_rag": (
        ("rag", 3.2), ("jev", 3.4), ("evidence", 2.8), ("scam", 3.0), ("phishing", 3.2),
        ("injection", 3.0), ("fraud", 3.0), ("verify sender", 3.2), ("trust score", 2.8),
    ),
    "perception": (
        ("data:image/", 4.0), ("data:audio/", 4.0), ("see this image", 3.5), ("recognize image", 3.5),
        ("analyze image", 3.2), ("screenshot", 3.0), ("ocr", 3.2), ("transcribe", 3.5),
        ("voice message", 3.5), ("audio", 2.8), ("photo", 2.6), ("image", 2.6),
    ),
}


def resolve_agent_id(name_or_alias: str) -> Optional[str]:
    """Resolves canonical agent ID from an ID, alias, or display name."""
    raw = (name_or_alias or "").strip().lower()
    if not raw:
        return None
    if raw in AGENT_REGISTRY:
        return raw
    if raw in AGENT_ALIASES:
        return AGENT_ALIASES[raw]
    for cid, meta in AGENT_REGISTRY.items():
        if raw in meta["name"].lower() or raw in meta["short_role"].lower():
            return cid
    return None


def route_prompt_to_agent(prompt: str, preferred_agent: Optional[str] = None) -> Dict[str, Any]:
    """
    Supervisor routing analyzer: selects primary specialist agent plus recommended helper
    agents whenever the prompt spans multiple domains.
    """
    low = (prompt or "").strip().lower()
    scores: Dict[str, float] = {k: 0.0 for k in AGENT_REGISTRY if k != "supervisor"}

    for agent_id, pairs in _ROUTING_KEYWORDS.items():
        for kw, weight in pairs:
            if kw in low:
                scores[agent_id] += weight

    # Structural patterns boost accuracy without brittle regex
    if re.search(r"[a-z0-9._%+-]+@[a-z0-9.-]+\.[a-z]{2,}", low):
        scores["comms"] += 1.5
        if any(w in low for w in ("scam", "legit", "valid", "verify", "safe", "phish")):
            scores["security_rag"] += 2.2
    if "http://" in low or "https://" in low:
        if any(w in low for w in ("form", "apply", "job", "greenhouse", "lever", "autofill")):
            scores["career"] += 2.5

    ranked = sorted(scores.items(), key=lambda x: x[1], reverse=True)
    active_domains = [(aid, sc) for aid, sc in ranked if sc >= 2.0]

    forced = resolve_agent_id(preferred_agent or "")
    if forced:
        primary = forced
    elif len(active_domains) >= 3:
        primary = "supervisor"
    elif active_domains:
        primary = active_domains[0][0]
    else:
        # Conversational or lightweight query goes cleanly to Supervisor
        primary = "supervisor"

    helpers: List[str] = [
        aid for aid, sc in ranked
        if aid != primary and sc >= 2.0
    ][:3]

    return {
        "primary_agent": primary,
        "primary_name": AGENT_REGISTRY[primary]["name"],
        "helper_agents": helpers,
        "domain_scores": {aid: round(sc, 2) for aid, sc in ranked if sc > 0},
        "is_multi_domain": len(active_domains) >= 2,
    }


def _record_handoff_db(
    workflow_id: str,
    from_agent: str,
    to_agent: str,
    reason: str,
    task_summary: str,
    result_preview: str,
    status: str,
    elapsed_ms: float,
) -> Dict[str, Any]:
    """Persists an inter-agent collaboration event in SQLite (`agent_handoffs`) and audit log."""
    hid = str(uuid.uuid4())
    now_iso = datetime.now(timezone.utc).isoformat()
    conn = get_db_connection()
    try:
        with conn:
            conn.execute(
                """
                INSERT INTO agent_handoffs (
                    id, workflow_id, from_agent, to_agent, reason,
                    task_summary, result_preview, status, elapsed_ms, created_at
                ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?);
                """,
                (
                    hid,
                    workflow_id,
                    from_agent,
                    to_agent,
                    (reason or "")[:240],
                    (task_summary or "")[:400],
                    (result_preview or "")[:600],
                    status,
                    round(elapsed_ms, 2),
                    now_iso,
                ),
            )
    except Exception as e:
        logger.debug("Agent handoff DB log notice: %s", str(e))
    finally:
        conn.close()

    try:
        audit_service.log_audit(
            action_type="MULTI_AGENT_HANDOFF",
            target_entity=f"{from_agent}->{to_agent}",
            details={
                "workflow_id": workflow_id,
                "reason": reason[:140],
                "status": status,
                "elapsed_ms": round(elapsed_ms, 2),
            },
            status="SUCCESS" if status == "COMPLETED" else "FAILED",
        )
    except Exception:
        pass

    return {
        "id": hid,
        "workflow_id": workflow_id,
        "from_agent": from_agent,
        "to_agent": to_agent,
        "reason": reason,
        "task_summary": (task_summary or "")[:180],
        "result_preview": (result_preview or "")[:240],
        "status": status,
        "elapsed_ms": round(elapsed_ms, 2),
        "created_at": now_iso,
    }


def list_recent_handoffs(limit: int = 20) -> List[Dict[str, Any]]:
    """Returns recent agent-to-agent collaboration traces from SQLite."""
    conn = get_db_connection()
    try:
        rows = conn.execute(
            "SELECT * FROM agent_handoffs ORDER BY created_at DESC LIMIT ?;",
            (max(1, min(limit, 100)),),
        ).fetchall()
        return [dict(r) for r in rows]
    except Exception:
        return []
    finally:
        conn.close()


def get_multi_agent_roster() -> Dict[str, Any]:
    """Returns the full team of specialized agents, their tools, and recent collaboration handoffs."""
    agents_out = []
    for aid, meta in AGENT_REGISTRY.items():
        agents_out.append({
            "id": aid,
            "name": meta["name"],
            "short_role": meta["short_role"],
            "description": meta["description"],
            "tools": list(meta["tools"]) + ["ask_agent_for_help"],
            "tool_count": len(meta["tools"]) + 1,
            "is_supervisor": aid == "supervisor",
        })
    return {
        "total_agents": len(agents_out),
        "specialist_count": len(agents_out) - 1,
        "orchestration_mode": "SUPERVISOR_AND_PEER_HANDOFF",
        "agents": agents_out,
        "recent_handoffs": list_recent_handoffs(limit=15),
    }


def get_specialist_tool_names(agent_id: str) -> List[str]:
    """Returns canonical tool names assigned to a specialist agent."""
    spec = AGENT_REGISTRY.get(agent_id, AGENT_REGISTRY["supervisor"])
    return list(spec["tools"])


def build_specialist_system_prompt(
    agent_id: str,
    base_system_prompt: str,
    helper_agents: Optional[List[str]] = None,
) -> str:
    """Composes a sharp specialist prompt + teammate directory so agents ask each other for help."""
    spec = AGENT_REGISTRY.get(agent_id, AGENT_REGISTRY["supervisor"])
    teammates = [
        f"- `{cid}` ({meta['name']}): {meta['description']}"
        for cid, meta in AGENT_REGISTRY.items()
        if cid != agent_id
    ]
    helper_note = ""
    if helper_agents:
        helper_names = ", ".join(f"`{h}`" for h in helper_agents if h != agent_id)
        if helper_names:
            helper_note = (
                f"\nRECOMMENDED HELPERS FOR THIS TASK: {helper_names}. "
                "Call `ask_agent_for_help` cleanly whenever you need another specialist's capability.\n"
            )

    role_header = (
        f"ACTIVE AGENT IDENTITY: {spec['name']} (`{agent_id}` — {spec['short_role']})\n"
        f"YOUR MISSION: {spec['description']}\n"
        f"{helper_note}\n"
        "COLLABORATIVE TEAMMATES (Call `ask_agent_for_help(target_agent, task_or_question, reason)` when a sub-task falls outside your specialty):\n"
        + "\n".join(teammates)
        + "\n\nKeep handoffs focused and never delegate back to an agent already helping you.\n"
        "---\n"
    )
    return role_header + base_system_prompt


def _run_offline_tool_fallback(agent_id: str, task: str) -> Optional[str]:
    """Safe read/verify/local execution path when no LLM API key is configured for agent workflows."""
    from app.services import agent_service

    low = (task or "").lower()
    if agent_id == "academic":
        if "assignment" in low:
            return agent_service.get_pending_assignments.invoke({})
        return agent_service.get_college_attendance.invoke({})
    if agent_id == "comms":
        if "linkedin" in low:
            return agent_service.check_linkedin_inbox.invoke({"limit": 5})
        return agent_service.get_recent_inbox_emails.invoke({"limit": 5})
    if agent_id == "security_rag":
        return agent_service.rag_jev_knowledge_search.invoke({
            "query": task[:300],
            "verify_external": any(k in low for k in ("company", "valid", "legit", "domain")),
        })
    if agent_id == "research":
        if any(k in low for k in ("company", "valid", "legit", "scam", "verify")):
            return agent_service.verify_company_details.invoke({"company_name": task[:100]})
        return agent_service.search_google_web.invoke({"query": task[:160]})
    if agent_id == "career":
        m = re.search(r"https?://\S+", task or "")
        if m:
            return agent_service.autofill_link_or_form.invoke({"url": m.group(0)})
        return agent_service.get_executive_briefing.invoke({})
    if agent_id == "planner":
        if any(k in low for k in ("reminder and remember", "both", "review")):
            return agent_service.list_reminders_and_memories.invoke({})
        if "reminder" in low:
            return agent_service.list_upcoming_reminders.invoke({"status": "SCHEDULED"})
        if "task" in low:
            return agent_service.list_scheduled_tasks.invoke({})
        if "memory" in low or "remember" in low:
            return agent_service.get_learned_memories.invoke({})
        return agent_service.get_executive_briefing.invoke({})
    if agent_id == "perception":
        m_img = re.search(r"(https?://\S+|data:image/\S+)", task or "")
        if m_img:
            return agent_service.see_and_recognize_image.invoke({"image_source": m_img.group(0)})
        m_aud = re.search(r"(https?://\S+|data:audio/\S+)", task or "")
        if m_aud:
            return agent_service.recognize_voice_message.invoke({"audio_source": m_aud.group(0)})
        return None
    return agent_service.get_executive_briefing.invoke({})


def _invoke_specialist_once(
    agent_id: str,
    task: str,
    platform: str,
    session_id: str,
    conversation_history: Optional[List[Dict[str, str]]],
    helper_agents: Optional[List[str]] = None,
    allow_offline_tool_fallback: bool = False,
) -> Tuple[Optional[str], bool, bool]:
    """
    Executes a single specialist agent with fast-to-reasoning escalation.
    Returns `(reply_text, used_tools, used_reasoning_tier)`.
    """
    from app.services import agent_service, rl_service

    runtime_ctx = agent_service._build_dynamic_runtime_context(user_prompt=task)
    requires_tool = agent_service._needs_mandatory_tool_call(task)
    bucket = rl_service.classify_context_bucket(task, platform=platform)
    policy = rl_service.select_policy_action(bucket, explore=True)
    rl_directive = rl_service.format_rl_policy_directive(policy)

    helper_directive = ""
    if helper_agents:
        helper_directive = (
            "\nMULTI-AGENT HELPERS AVAILABLE: "
            + ", ".join(helper_agents)
            + ". Call `ask_agent_for_help` if another specialist should handle part of this task."
        )

    role_token = _ACTIVE_SPECIALIST_ROLE.set(agent_id)
    try:
        for use_reasoning in (False, True):
            agent = agent_service.get_agent_instance(use_reasoning_model=use_reasoning)
            if not agent:
                continue

            try:
                messages: List[Any] = [
                    (
                        "system",
                        f"Channel: {platform.upper()} | Active Agent: {AGENT_REGISTRY[agent_id]['name']} ({agent_id})"
                        f"{helper_directive}\n\n{runtime_ctx}\n\n{rl_directive}",
                    )
                ]
                for turn in (conversation_history or [])[-6:]:
                    role = turn.get("role", "user")
                    content = turn.get("content", "")
                    if not content:
                        continue
                    if role in ("user", "assistant"):
                        messages.append((role, content))

                messages.append(("user", task))
                result = agent.invoke({"messages": messages})
                reply = agent_service._extract_agent_reply(result)
                used_tools = agent_service._used_tool_calls(result)
                if not use_reasoning and requires_tool and not used_tools:
                    logger.info(
                        "Agent '%s' fast tier skipped mandatory tool call; escalating to reasoning tier.",
                        agent_id,
                    )
                    continue
                if reply:
                    return reply, used_tools, use_reasoning
            except Exception as e:
                logger.warning("Specialist '%s' (reasoning=%s) notice: %s", agent_id, use_reasoning, str(e))
                continue
    finally:
        _ACTIVE_SPECIALIST_ROLE.reset(role_token)

    if allow_offline_tool_fallback:
        fallback_out = _run_offline_tool_fallback(agent_id, task)
        if fallback_out:
            return fallback_out, True, False

    return None, False, False


def delegate_to_agent(
    target_agent: str,
    task_or_question: str,
    reason: str = "Need specialist assistance",
    allow_offline_tool_fallback: bool = True,
) -> str:
    """
    Peer-to-peer inter-agent delegation helper called by `ask_agent_for_help`.
    Enforces cycle guards, depth limits, audit persistence, and smooth synthesis.
    """
    t0 = time.perf_counter()
    target_id = resolve_agent_id(target_agent)
    if not target_id:
        known = ", ".join(sorted(AGENT_REGISTRY.keys()))
        return f"Unknown teammate agent '{target_agent}'. Available agents: {known}."

    ctx = _WORKFLOW_CTX.get()
    if ctx is None:
        # Standalone tool invocation starts an ad-hoc workflow context safely
        wf_res = run_multi_agent_workflow(
            prompt=task_or_question,
            preferred_agent=target_id,
            allow_offline_tool_fallback=allow_offline_tool_fallback,
        )
        return wf_res.get("reply") or f"Specialist '{target_id}' completed with no output."

    from_agent = ctx["call_stack"][-1] if ctx["call_stack"] else "supervisor"
    if target_id == from_agent:
        return f"Self-delegation skipped: you are already `{target_id}`. Use your own tools directly."

    if target_id in ctx["call_stack"]:
        chain = " -> ".join(ctx["call_stack"] + [target_id])
        return f"Circular delegation prevented ({chain}). Answer using your existing context."

    if ctx["depth"] >= ctx["max_depth"] or len(ctx["handoffs"]) >= ctx["max_handoffs"]:
        return "Multi-agent handoff limit reached for this workflow; synthesize the answer with gathered evidence."

    ctx["call_stack"].append(target_id)
    ctx["depth"] += 1
    if target_id not in ctx["agents_involved"]:
        ctx["agents_involved"].append(target_id)

    try:
        reply, _, _ = _invoke_specialist_once(
            agent_id=target_id,
            task=task_or_question,
            platform=ctx["platform"],
            session_id=ctx["session_id"],
            conversation_history=[],
            helper_agents=[],
            allow_offline_tool_fallback=allow_offline_tool_fallback,
        )
        elapsed_ms = (time.perf_counter() - t0) * 1000.0
        status = "COMPLETED" if reply else "NO_OUTPUT"
        handoff_rec = _record_handoff_db(
            workflow_id=ctx["workflow_id"],
            from_agent=from_agent,
            to_agent=target_id,
            reason=reason,
            task_summary=task_or_question,
            result_preview=reply or "No response returned by helper agent.",
            status=status,
            elapsed_ms=elapsed_ms,
        )
        ctx["handoffs"].append(handoff_rec)
        if not reply:
            return f"[{AGENT_REGISTRY[target_id]['name']}] returned no output for: {task_or_question[:120]}"
        return f"[{AGENT_REGISTRY[target_id]['name']} response]:\n{reply}"
    finally:
        ctx["depth"] -= 1
        if ctx["call_stack"] and ctx["call_stack"][-1] == target_id:
            ctx["call_stack"].pop()


def run_multi_agent_workflow(
    prompt: str,
    conversation_history: Optional[List[Dict[str, str]]] = None,
    platform: str = "telegram",
    session_id: str = "default",
    preferred_agent: Optional[str] = None,
    allow_offline_tool_fallback: bool = False,
) -> Dict[str, Any]:
    """
    Runs a full multi-agent orchestrated workflow:
    1. Supervisor analyzes intent & routes to best specialist + identifies helper agents.
    2. Primary specialist runs (and can invoke `ask_agent_for_help` to collaborate).
    3. Records RL episodes, conversation history, and workflow handoff telemetry.
    """
    from app.services import agent_service, learning_service, rl_service

    clean_prompt = (prompt or "").strip()
    workflow_id = str(uuid.uuid4())
    if not clean_prompt:
        return {
            "workflow_id": workflow_id,
            "status": "EMPTY",
            "primary_agent": None,
            "agents_involved": [],
            "handoffs": [],
            "reply": None,
        }

    # Implicit delayed RL reward & memory extraction
    try:
        imp = rl_service.infer_implicit_reward(clean_prompt)
        if imp:
            rl_service.apply_delayed_reward(reward=imp[0], reward_source=imp[1], session_id=session_id)
    except Exception:
        pass

    try:
        learned = learning_service.extract_learnings_from_user_text(clean_prompt)
        if learned:
            agent_service.invalidate_agent_cache()
    except Exception:
        pass

    routing = route_prompt_to_agent(clean_prompt, preferred_agent=preferred_agent)
    primary_agent = routing["primary_agent"]
    helper_agents = routing["helper_agents"]

    effective_history = (
        conversation_history
        if conversation_history is not None
        else agent_service.load_agent_conversation_history(session_id=session_id, limit=6)
    )

    ctx_payload: Dict[str, Any] = {
        "workflow_id": workflow_id,
        "platform": platform,
        "session_id": session_id,
        "call_stack": [primary_agent],
        "agents_involved": [primary_agent],
        "handoffs": [],
        "depth": 0,
        "max_depth": 3,
        "max_handoffs": 4,
    }
    token = _WORKFLOW_CTX.set(ctx_payload)
    try:
        reply, used_tools, used_reasoning = _invoke_specialist_once(
            agent_id=primary_agent,
            task=clean_prompt,
            platform=platform,
            session_id=session_id,
            conversation_history=effective_history,
            helper_agents=helper_agents,
            allow_offline_tool_fallback=allow_offline_tool_fallback,
        )

        # In offline workflow mode with multi-domain helpers, collect helper insights cleanly
        if allow_offline_tool_fallback and reply and helper_agents and not ctx_payload["handoffs"]:
            helper_sections = []
            for h_id in helper_agents[:2]:
                h_res = delegate_to_agent(
                    target_agent=h_id,
                    task_or_question=clean_prompt,
                    reason="Multi-domain workflow collaboration",
                    allow_offline_tool_fallback=True,
                )
                if h_res:
                    helper_sections.append(h_res)
            if helper_sections:
                reply = reply + "\n\n" + "\n\n".join(helper_sections)
    finally:
        _WORKFLOW_CTX.reset(token)

    bucket = rl_service.classify_context_bucket(clean_prompt, platform=platform)
    policy = rl_service.select_policy_action(bucket, explore=False)

    if reply:
        if conversation_history is None:
            agent_service.save_agent_conversation_turn(session_id, clean_prompt, reply)
        try:
            exec_r = rl_service.shape_execution_reward(
                requires_tool=agent_service._needs_mandatory_tool_call(clean_prompt),
                used_tools=used_tools,
                escalated=used_reasoning,
                reply_len=len(reply),
            )
            rl_service.record_episode(
                session_id=session_id,
                platform=platform,
                context_bucket=bucket,
                action_name=policy["action_name"],
                prompt_text=clean_prompt,
                response_text=reply,
                initial_reward=exec_r,
                model_used=(
                    f"{primary_agent}:{'reasoning' if used_reasoning else 'auto'}"
                    + (f"+{len(ctx_payload['handoffs'])}handoff" if ctx_payload["handoffs"] else "")
                ),
                used_tools=used_tools,
                reward_source="MULTI_AGENT_EXECUTION",
            )
        except Exception:
            pass
    else:
        try:
            rl_service.record_episode(
                session_id=session_id,
                platform=platform,
                context_bucket=bucket,
                action_name=policy["action_name"],
                prompt_text=clean_prompt,
                response_text="",
                initial_reward=-0.6,
                model_used=f"{primary_agent}:failed",
                used_tools=False,
                reward_source="EXECUTION_FAILURE",
            )
        except Exception:
            pass

    trace = {
        "workflow_id": workflow_id,
        "status": "COMPLETED" if reply else "UNAVAILABLE",
        "primary_agent": primary_agent,
        "primary_agent_name": AGENT_REGISTRY[primary_agent]["name"],
        "recommended_helpers": helper_agents,
        "agents_involved": list(ctx_payload["agents_involved"]),
        "handoffs": list(ctx_payload["handoffs"]),
        "reply": reply,
    }
    _LAST_WORKFLOW_BY_SESSION[session_id] = {
        k: v for k, v in trace.items() if k != "reply"
    }
    return trace


def get_last_workflow_trace(session_id: str = "default") -> Optional[Dict[str, Any]]:
    """Returns the routing and handoff telemetry from the most recent workflow for a session."""
    return _LAST_WORKFLOW_BY_SESSION.get(session_id)
