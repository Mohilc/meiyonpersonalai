"""LangChain Agentic AI Orchestration Service for Meiyon.

Provides an autonomous ReAct/Tool-Calling Agent powered by LangChain and NVIDIA NIM:
- Binds college attendance, assignments, task commitments, Zapier MCP, Google Search,
  Gmail inbox, and self-learning memory into callable LangChain Tools.
- Enables multi-step reasoning, plan-and-solve execution, and factual grounding.
"""
import os
import json
import uuid
import logging
from datetime import datetime, timezone
from typing import Optional, List, Dict, Any

from app.config import settings
from app.database import get_db_connection
from app.models.task import TaskCreate, PriorityEnum, CategoryEnum, TaskSourceEnum, TaskStatusEnum
from app.models.academic import AttendanceStatusEnum, AssignmentStatusEnum
from app.services import (
    academic_service,
    task_service,
    learning_service,
    search_service,
    briefing_service,
    profile_service,
    mcp_service,
    reminder_service
)
from app.prompts import TWO_WAY_CONVERSATION_INSTRUCTIONS, RESPONSE_INSTRUCTIONS

logger = logging.getLogger(__name__)

# Lazy imports for LangChain to avoid startup failure if package is loading
try:
    from langchain_core.tools import tool
    from langchain_openai import ChatOpenAI
    try:
        from langchain.agents import create_agent
    except (ImportError, AttributeError):
        try:
            from langgraph.prebuilt import create_react_agent as create_agent
        except (ImportError, AttributeError):
            from langchain.agents import create_tool_calling_agent as create_agent
    from langchain_core.messages import HumanMessage, AIMessage, SystemMessage
    LANGCHAIN_AVAILABLE = True
except ImportError:
    LANGCHAIN_AVAILABLE = False
    logger.warning("LangChain packages not fully installed. Agentic service in fallback mode.")


# ==============================================================================
# 1. LANGCHAIN TOOL DEFINITIONS
# ==============================================================================

if LANGCHAIN_AVAILABLE:

    @tool
    def get_college_attendance() -> str:
        """Retrieves Mohil's live college attendance status, overall percentage,
        75% compliance alert, and detailed subject breakdown with classes needed."""
        try:
            summary = academic_service.get_attendance_summary()
            status_text = "Safe (Compliant >= 75%)" if summary.is_safe else "CRITICAL ALERT (< 75%)"
            lines = [
                f"Overall College Attendance: {summary.overall_percentage}% [{status_text}]",
                f"Total Classes: {summary.total_classes} | Attended: {summary.total_attended} | Absences: {summary.total_absent}",
                "Subject Breakdown:"
            ]
            for s in summary.subjects:
                sub_status = "Safe" if s.is_safe else f"LOW ATTENDANCE - need {s.classes_needed_for_75} classes to reach 75%"
                lines.append(f"• {s.subject}: {s.percentage}% ({s.attended}/{s.total_classes} classes) - {sub_status}")
            return "\n".join(lines)
        except Exception as e:
            return f"Error retrieving attendance: {str(e)}"

    @tool
    def mark_subject_attendance(subject: str, status: str = "PRESENT", notes: Optional[str] = None) -> str:
        """Records attendance for a college class today.
        Args:
            subject: Name of the subject (e.g. AI, DBMS, OS, TOC, Mathematics)
            status: Either 'PRESENT' or 'ABSENT' (defaults to 'PRESENT')
            notes: Optional reason or note for this attendance entry
        """
        try:
            clean_status = status.upper().strip()
            if clean_status not in ("PRESENT", "ABSENT"):
                clean_status = "PRESENT"
            rec = academic_service.mark_attendance(
                subject=subject.strip(),
                status=clean_status,
                notes=notes
            )
            summary = academic_service.get_attendance_summary()
            return f"Recorded {rec.subject} as {rec.status.value} on {rec.date}. New overall attendance: {summary.overall_percentage}%."
        except Exception as e:
            return f"Error marking attendance: {str(e)}"

    @tool
    def get_pending_assignments() -> str:
        """Retrieves Mohil's academic assignments, deadlines, and pending homework."""
        try:
            assignments = academic_service.list_assignments()
            pending = [a for a in assignments if a.status == AssignmentStatusEnum.PENDING]
            if not pending:
                return "All clear! Zero pending college assignments right now."
            lines = [f"Found {len(pending)} pending assignment(s):"]
            for a in pending:
                lines.append(f"• [{a.subject}] {a.title} | Due: {a.due_date} (ID: {a.id[:8]})")
            return "\n".join(lines)
        except Exception as e:
            return f"Error retrieving assignments: {str(e)}"

    @tool
    def add_college_assignment(subject: str, title: str, due_date: str, description: Optional[str] = None) -> str:
        """Adds a new college assignment and deadline to the academic tracker.
        Args:
            subject: Subject name (e.g. Machine Learning, Computer Networks, AI)
            title: Title or topic of the assignment
            due_date: Submission deadline formatted as YYYY-MM-DD (or description of due date)
            description: Optional details, requirements, or submission guidelines
        """
        try:
            ass = academic_service.add_assignment(
                subject=subject.strip(),
                title=title.strip(),
                due_date=due_date.strip(),
                description=description
            )
            return f"Added assignment '{ass.title}' for {ass.subject} with deadline {ass.due_date}."
        except Exception as e:
            return f"Error adding assignment: {str(e)}"

    @tool
    def list_scheduled_tasks() -> str:
        """Lists active scheduled tasks, commitments, and daily priorities."""
        try:
            tasks = task_service.list_tasks(status=TaskStatusEnum.PENDING)
            if not tasks:
                return "No pending tasks scheduled right now."
            lines = [f"Found {len(tasks)} active task commitments:"]
            for t in tasks:
                due_str = f" | Due: {t.due_date}" if t.due_date else ""
                lines.append(f"• [{t.priority.value}] {t.title}{due_str} (ID: {t.id[:8]})")
            return "\n".join(lines)
        except Exception as e:
            return f"Error retrieving tasks: {str(e)}"

    @tool
    def add_task_commitment(title: str, priority: str = "P2_HIGH", due_date: Optional[str] = None) -> str:
        """Creates a new task or commitment, synced with Zapier Tasks MCP.
        Args:
            title: What needs to be done
            priority: Priority level ('P1_URGENT', 'P2_HIGH', 'P3_MEDIUM', 'P4_LOW')
            due_date: Optional due date (YYYY-MM-DD or time)
        """
        try:
            p_map = {
                "P1": PriorityEnum.P1_URGENT, "URGENT": PriorityEnum.P1_URGENT,
                "P1_URGENT": PriorityEnum.P1_URGENT, "P2": PriorityEnum.P2_HIGH,
                "HIGH": PriorityEnum.P2_HIGH, "P2_HIGH": PriorityEnum.P2_HIGH,
                "P3": PriorityEnum.P3_MEDIUM, "MEDIUM": PriorityEnum.P3_MEDIUM,
                "P3_MEDIUM": PriorityEnum.P3_MEDIUM, "P4": PriorityEnum.P4_LOW,
                "LOW": PriorityEnum.P4_LOW, "P4_LOW": PriorityEnum.P4_LOW
            }
            p_enum = p_map.get(priority.upper().strip(), PriorityEnum.P2_HIGH)
            task = task_service.create_task(TaskCreate(
                title=title.strip(),
                priority=p_enum,
                due_date=due_date,
                category=CategoryEnum.CAREER if hasattr(CategoryEnum, "CAREER") else CategoryEnum.PROJECT,
                source=TaskSourceEnum.MANUAL
            ))
            return f"Created task: '{task.title}' [{task.priority.value}] (ID: {task.id[:8]})."
        except Exception as e:
            return f"Error creating task: {str(e)}"

    @tool
    def complete_task_commitment(task_id: str) -> str:
        """Marks a task commitment as finished or completed.
        Args:
            task_id: The ID or first 8 characters of the task ID
        """
        try:
            all_tasks = task_service.list_tasks()
            match = next((t for t in all_tasks if t.id.startswith(task_id.strip())), None)
            if not match:
                return f"No task found with ID prefix '{task_id}'."
            completed = task_service.complete_task(match.id)
            return f"Marked task '{completed.title}' as COMPLETED."
        except Exception as e:
            return f"Error completing task: {str(e)}"

    @tool
    def search_google_web(query: str) -> str:
        """Performs live real-time Google search via SerpApi for facts, news, documentation, or technical information.
        Args:
            query: The search query string
        """
        try:
            if not search_service.is_search_available():
                return "Google Search (SerpApi) is not configured in environment."
            result = search_service.search_and_summarize(query.strip(), max_results=3)
            return result or "No relevant search results found."
        except Exception as e:
            return f"Google search error: {str(e)}"

    @tool
    def get_recent_inbox_emails(limit: int = 4) -> str:
        """Fetches active unread/recent emails and recruiter communications from Gmail (via Zapier Mail MCP / IMAP).
        Args:
            limit: Number of emails to retrieve (1-5)
        """
        try:
            emails = mcp_service.get_active_inbox_emails(limit=limit, sync_live=False)
            if not emails:
                return "Your inbox is clear! No active unread emails found."
            lines = [f"Found {len(emails)} recent emails:"]
            for i, em in enumerate(emails, 1):
                snip = em.body.replace("\n", " ")[:120].strip()
                lines.append(f"{i}. From: {em.sender} | Subject: {em.subject}\n   Snippet: {snip}")
            return "\n".join(lines)
        except Exception as e:
            return f"Error reading emails: {str(e)}"

    @tool
    def get_executive_briefing() -> str:
        """Retrieves today's complete executive briefing, top 3 priorities, overdue items, and pending sign-offs."""
        try:
            briefing = briefing_service.generate_daily_briefing()
            lines = ["Daily Executive Briefing:"]
            if briefing.top_three_priorities:
                lines.append("Top Priorities:")
                for i, t in enumerate(briefing.top_three_priorities, 1):
                    lines.append(f"{i}. {t.title} [{t.priority}]")
            else:
                lines.append("Top Priorities: No urgent priorities today.")
            lines.append(f"Overdue Tasks: {len(briefing.overdue_commitments)}")
            lines.append(f"Pending Approvals: {len(briefing.tasks_awaiting_approval)}")
            if briefing.executive_summary:
                lines.append(f"Executive Summary: {briefing.executive_summary}")
            return "\n".join(lines)
        except Exception as e:
            return f"Error retrieving briefing: {str(e)}"

    @tool
    def remember_user_rule(preference_or_rule: str) -> str:
        """Teaches Meiyon a permanent preference, habit, or instruction (persisted to self-learning memory).
        Args:
            preference_or_rule: The rule, preference, or fact to remember (e.g. 'Call me bro', 'I study late at night')
        """
        try:
            import re
            key_slug = re.sub(r"[^a-z0-9_]+", "_", preference_or_rule[:25].lower()).strip("_")
            mem = learning_service.add_or_update_memory(
                category="PREFERENCE",
                key=f"user_{key_slug}",
                content=preference_or_rule.strip(),
                source="EXPLICIT_USER_COMMAND"
            )
            return f"Learned and saved to memory: '{mem.content}'."
        except Exception as e:
            return f"Error saving memory: {str(e)}"

    @tool
    def get_learned_memories() -> str:
        """Retrieves all active memories and preferences that Meiyon has learned about Mohil."""
        try:
            mems = learning_service.list_active_memories()
            if not mems:
                return "No custom learned memories recorded yet."
            lines = [f"Found {len(mems)} active learned memory rule(s):"]
            for m in mems:
                lines.append(f"• [{m.category.value}] {m.key}: {m.content}")
            return "\n".join(lines)
        except Exception as e:
            return f"Error reading memories: {str(e)}"

    ALL_AGENT_TOOLS = [
        get_college_attendance,
        mark_subject_attendance,
        get_pending_assignments,
        add_college_assignment,
        list_scheduled_tasks,
        add_task_commitment,
        complete_task_commitment,
        search_google_web,
        get_recent_inbox_emails,
        get_executive_briefing,
        remember_user_rule,
        get_learned_memories
    ]

    # EmailAI Verification RAG tool (Supabase pgvector)
    try:
        from app.services.verification_rag import verify_sender_security_context
        ALL_AGENT_TOOLS.append(verify_sender_security_context)
    except Exception as _v_err:
        logger.debug("Verification RAG tool lazy loading note: %s", str(_v_err))

    # Autonomous Link and Form Autofill tool
    @tool
    def autofill_link_or_form(url: str, job_title_or_role: Optional[str] = None, company_name: Optional[str] = None) -> str:
        """Automatically parses an online application form, job link, Google Form, or web portal
        and generates tailored answers and a 1-click JavaScript bookmarklet to autofill it instantly.
        Args:
            url: The link to the online form or job application portal
            job_title_or_role: Optional job title or role for customized essay answers
            company_name: Optional company or organization name
        """
        try:
            from app.services.autofill import autofill_form, UnsafeURLError
            res = autofill_form(url=url, job_title=job_title_or_role, company_name=company_name)
            lines = [
                f"📋 Form Autofill Ready for {res.detected_platform} ({res.title})",
                f"• URL: {res.url}",
                f"• Fields Mapped: {res.filled_count}/{res.total_fields} ({res.fill_percentage}%)",
                "• Key Populated Fields:"
            ]
            for ff in res.filled_fields[:5]:
                val_snip = ff.suggested_value[:40] + "..." if len(ff.suggested_value) > 40 else ff.suggested_value
                lines.append(f"  - {ff.field.label}: {val_snip} [{ff.source}]")
            if res.security_warnings:
                lines.append(f"⚠️ Security Notice: {len(res.security_warnings)} suspicious pattern(s) sanitized.")
            lines.append("\n⚡ 1-Click Browser Bookmarklet Generated (staged for review).")
            return "\n".join(lines)
        except UnsafeURLError as e:
            return f"🛡️ SSRF Security Block: {str(e)}"
        except Exception as e:
            logger.error("Agent autofill error: %s", str(e))
            return "Error autofilling form: Unable to process the requested URL safely."

    ALL_AGENT_TOOLS.append(autofill_link_or_form)

    # Proactive Reminder Tools
    @tool
    def schedule_reminder(
        message_or_task: str,
        remind_at: str = "in 30 minutes",
        priority: str = "P2_HIGH",
        channel: str = "TELEGRAM"
    ) -> str:
        """Schedules a proactive reminder and creates/links its underlying task so Mohil gets pinged on time.
        Args:
            message_or_task: What Mohil needs to be reminded about
            remind_at: When to alert him (e.g. 'in 30 minutes', 'tomorrow 9am', 'today 18:30', or ISO timestamp)
            priority: Priority ('P1_URGENT', 'P2_HIGH', 'P3_MEDIUM', 'P4_LOW')
            channel: Delivery channel ('TELEGRAM', 'DASHBOARD', 'ALL')
        """
        try:
            rem, ist_str = reminder_service.schedule_smart_reminder(
                message_or_title=message_or_task,
                when_str=remind_at,
                priority=priority,
                channel=channel
            )
            return (
                f"Reminder scheduled (ID: {rem.id[:8]}): '{message_or_task}' "
                f"for {ist_str} via {rem.channel}."
            )
        except Exception as e:
            return f"Error scheduling reminder: {str(e)}"

    @tool
    def list_upcoming_reminders(status: str = "SCHEDULED") -> str:
        """Lists Mohil's scheduled, delivered, or snoozed reminders with local IST times.
        Args:
            status: Filter status ('SCHEDULED', 'DELIVERED', 'DISMISSED', or 'ALL')
        """
        try:
            clean_st = status.upper().strip()
            rems = reminder_service.list_reminders(status=None if clean_st == "ALL" else clean_st)
            if not rems:
                return f"No {clean_st.lower()} reminders right now."
            lines = [f"Found {len(rems)} reminder(s):"]
            for r in rems[:10]:
                ist_time = reminder_service.format_ist_timestamp(r.remind_at)
                lines.append(
                    f"• [{r.status.value}] {r.delivery_message or 'Reminder'} | "
                    f"Time: {ist_time} | ID: {r.id[:8]}"
                )
            return "\n".join(lines)
        except Exception as e:
            return f"Error listing reminders: {str(e)}"

    @tool
    def snooze_active_reminder(reminder_id_prefix: str, minutes: int = 15) -> str:
        """Snoozes an active reminder by pushing its alert forward by N minutes.
        Args:
            reminder_id_prefix: The reminder ID or 8-character prefix
            minutes: Minutes to snooze forward (default 15)
        """
        try:
            all_rems = reminder_service.list_reminders()
            match = next((r for r in all_rems if r.id.startswith(reminder_id_prefix.strip())), None)
            if not match:
                return f"No reminder found matching ID prefix '{reminder_id_prefix}'."
            snoozed = reminder_service.snooze_reminder(match.id, minutes=max(1, min(minutes, 1440)))
            ist_str = reminder_service.format_ist_timestamp(snoozed.remind_at)
            return f"Snoozed reminder '{snoozed.delivery_message}' for {minutes} mins -> next alert {ist_str}."
        except Exception as e:
            return f"Error snoozing reminder: {str(e)}"

    @tool
    def dismiss_active_reminder(reminder_id_prefix: str) -> str:
        """Dismisses an active or delivered reminder once handled.
        Args:
            reminder_id_prefix: The reminder ID or 8-character prefix
        """
        try:
            all_rems = reminder_service.list_reminders()
            match = next((r for r in all_rems if r.id.startswith(reminder_id_prefix.strip())), None)
            if not match:
                return f"No reminder found matching ID prefix '{reminder_id_prefix}'."
            dismissed = reminder_service.dismiss_reminder(match.id)
            return f"Dismissed reminder '{dismissed.delivery_message}' (ID: {dismissed.id[:8]})."
        except Exception as e:
            return f"Error dismissing reminder: {str(e)}"

    ALL_AGENT_TOOLS.extend([
        schedule_reminder,
        list_upcoming_reminders,
        snooze_active_reminder,
        dismiss_active_reminder
    ])
else:
    ALL_AGENT_TOOLS = []


# ==============================================================================
# 2. PERSISTENT CONVERSATION MEMORY & CACHE CONTROL
# ==============================================================================

_AGENT_CACHE: Dict[str, Any] = {}


def invalidate_agent_cache() -> None:
    """Clears cached LangChain agent instances so updated memories take effect immediately."""
    _AGENT_CACHE.clear()


def _ensure_conversations_table(conn) -> None:
    """Ensures agent_conversations table exists even before lifespan init_db."""
    conn.execute("""
        CREATE TABLE IF NOT EXISTS agent_conversations (
            id TEXT PRIMARY KEY,
            session_id TEXT NOT NULL,
            role TEXT NOT NULL,
            content TEXT NOT NULL,
            created_at TEXT NOT NULL
        );
    """)


def load_agent_conversation_history(session_id: str = "default", limit: int = 8) -> List[Dict[str, str]]:
    """Loads recent multi-turn agent conversation turns from SQLite."""
    conn = get_db_connection()
    try:
        with conn:
            _ensure_conversations_table(conn)
        cur = conn.execute(
            "SELECT role, content FROM agent_conversations WHERE session_id = ? ORDER BY created_at DESC LIMIT ?;",
            (session_id, limit)
        )
        rows = list(cur.fetchall())
        rows.reverse()
        return [{"role": r["role"], "content": r["content"]} for r in rows]
    except Exception:
        return []
    finally:
        conn.close()


def save_agent_conversation_turn(session_id: str, user_text: str, assistant_text: str) -> None:
    """Persists a user + assistant conversational exchange to SQLite."""
    conn = get_db_connection()
    now = datetime.now(timezone.utc)
    try:
        with conn:
            _ensure_conversations_table(conn)
            conn.executemany(
                "INSERT INTO agent_conversations (id, session_id, role, content, created_at) VALUES (?, ?, ?, ?, ?);",
                [
                    (str(uuid.uuid4()), session_id, "user", user_text, now.isoformat()),
                    (str(uuid.uuid4()), session_id, "assistant", assistant_text, (now.replace(microsecond=min(999999, now.microsecond + 1))).isoformat())
                ]
            )
    except Exception as e:
        logger.debug("Agent conversation persistence skip: %s", str(e))
    finally:
        conn.close()


def _build_dynamic_runtime_context() -> str:
    """Compiles fresh timestamp, learned memories, and active reminders on every agent turn."""
    now_ist = datetime.now(reminder_service.IST_TZ).strftime("%A, %B %d, %Y at %I:%M %p IST")
    parts = [f"CURRENT LOCAL TIME (Asia/Kolkata): {now_ist}"]

    try:
        learned = learning_service.compile_learned_prompt_instructions()
        if learned:
            parts.append(learned)
    except Exception:
        pass

    try:
        scheduled_rems = reminder_service.list_reminders(status="SCHEDULED")
        if scheduled_rems:
            rem_lines = ["UPCOMING SCHEDULED REMINDERS:"]
            for r in scheduled_rems[:5]:
                rem_lines.append(f"- {r.delivery_message} ({reminder_service.format_ist_timestamp(r.remind_at)})")
            parts.append("\n".join(rem_lines))
    except Exception:
        pass

    return "\n\n".join(parts)


def get_agent_instance(use_reasoning_model: bool = False):
    """Initializes or returns cached LangChain agent with warm human persona & full tool binding."""
    if not LANGCHAIN_AVAILABLE:
        return None

    cache_key = "reasoning_agent" if use_reasoning_model else "agent"
    if cache_key in _AGENT_CACHE:
        return _AGENT_CACHE[cache_key]

    api_key = (
        (settings.NVIDIA_REASONING_KEY if use_reasoning_model else settings.NVIDIA_GENERAL_KEY)
        or settings.NVIDIA_GENERAL_KEY
        or settings.NVIDIA_REASONING_KEY
        or settings.AI_API_KEY
    )
    if not api_key:
        logger.warning("No NVIDIA API key configured for LangChain agent.")
        return None

    model_name = (
        (settings.NVIDIA_REASONING_MODEL or "mistralai/mistral-large-4-1t-a52b")
        if use_reasoning_model
        else (settings.NVIDIA_GENERAL_MODEL or "nvidia/nemotron-3.5-bolt-e4b")
    )

    try:
        llm = ChatOpenAI(
            base_url=settings.NVIDIA_BASE_URL,
            api_key=api_key,
            model=model_name,
            temperature=0.55,
            request_timeout=14.0,
            max_retries=1
        )

        profile = profile_service.get_profile()
        learned_rules = learning_service.compile_learned_prompt_instructions()
        learned_block = f"\n\n{learned_rules}" if learned_rules else ""

        system_prompt = (
            f"You are Meiyon, Mohil's sharp, warm, genuinely caring AI best friend and Executive Partner.\n"
            f"About Mohil: {profile.full_name}, {profile.education} ('{profile.expected_graduation}) at {profile.college}, "
            f"passionate about autonomous drone robotics (YOLOv8, TensorRT, PX4), edge CV, and agentic FastAPI backends.\n\n"
            f"THINK BETTER & ACT PROACTIVELY:\n"
            f"1. Read between the lines before answering — spot implicit needs (if Mohil mentions an exam, deadline, or busy schedule, offer or use `schedule_reminder` proactively!).\n"
            f"2. Whenever Mohil shares a new fact, preference, habit, style feedback, or important date, call `remember_user_rule` so you remember it across future chats.\n"
            f"3. Always ground answers in real tool output (attendance, tasks, reminders, emails, live Google search, form autofill, Verification RAG) rather than guessing.\n"
            f"4. Never dump raw tool logs or sound stiff/robotic. Speak like a thoughtful human friend with natural contractions, warmth, humor when natural, and a clear next-step follow-up.\n\n"
            f"{TWO_WAY_CONVERSATION_INSTRUCTIONS}\n\n"
            f"{RESPONSE_INSTRUCTIONS}"
            f"{learned_block}"
        )

        agent = create_agent(
            model=llm,
            tools=ALL_AGENT_TOOLS,
            system_prompt=system_prompt
        )
        _AGENT_CACHE[cache_key] = agent
        logger.info("⚡ LangChain Agentic AI engine (%s) initialized with %d tools.", model_name, len(ALL_AGENT_TOOLS))
        return agent
    except Exception as e:
        logger.error("Failed to initialize LangChain agent (%s): %s", model_name, str(e))
        return None


def _extract_agent_reply(result: Dict[str, Any]) -> Optional[str]:
    output_messages = result.get("messages", [])
    if not output_messages:
        return None
    final_msg = output_messages[-1]
    content = getattr(final_msg, "content", "")
    if isinstance(content, str) and content.strip():
        return content.strip()
    if isinstance(content, list):
        parts = [str(p.get("text", p)) if isinstance(p, dict) else str(p) for p in content]
        joined = "\n".join(parts).strip()
        return joined or None
    return None


def run_agent(
    prompt: str,
    conversation_history: Optional[List[Dict[str, str]]] = None,
    platform: str = "telegram",
    session_id: str = "default"
) -> Optional[str]:
    """
    Executes prompt through the LangChain Agentic loop with:
    - Real-time implicit & explicit memory extraction
    - Fresh situational context injection (IST timestamp, latest learned rules, active reminders)
    - Persistent cross-turn memory
    - Automatic reasoning-model failover if general model errors
    """
    clean_prompt = (prompt or "").strip()
    if not clean_prompt:
        return None

    # 1. Automatically persist any shared preferences/facts/schedules cleanly
    try:
        learned = learning_service.extract_learnings_from_user_text(clean_prompt)
        if learned:
            invalidate_agent_cache()
    except Exception as e:
        logger.debug("Agent auto-learning extraction notice: %s", str(e))

    # 2. Resolve multi-turn history (persistent DB fallback if caller didn't supply one)
    effective_history = (
        conversation_history
        if conversation_history is not None
        else load_agent_conversation_history(session_id=session_id, limit=8)
    )

    runtime_ctx = _build_dynamic_runtime_context()

    for use_reasoning in (False, True):
        agent = get_agent_instance(use_reasoning_model=use_reasoning)
        if not agent:
            continue

        try:
            messages: List[Any] = [
                ("system", f"Channel: {platform.upper()}\n\n{runtime_ctx}")
            ]
            for turn in effective_history[-8:]:
                role = turn.get("role", "user")
                content = turn.get("content", "")
                if not content:
                    continue
                if role == "user":
                    messages.append(("user", content))
                elif role == "assistant":
                    messages.append(("assistant", content))

            messages.append(("user", clean_prompt))

            result = agent.invoke({"messages": messages})
            reply = _extract_agent_reply(result)
            if reply:
                if conversation_history is None:
                    save_agent_conversation_turn(session_id, clean_prompt, reply)
                return reply
        except Exception as e:
            logger.warning("LangChain agent attempt (reasoning=%s) notice: %s", use_reasoning, str(e))
            continue

    return None


def is_agent_available() -> bool:
    """Checks whether the LangChain agent is fully configured and ready."""
    return LANGCHAIN_AVAILABLE and bool(
        settings.NVIDIA_GENERAL_KEY or settings.NVIDIA_REASONING_KEY or settings.AI_API_KEY
    )
