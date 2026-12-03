"""Messaging Bot Service for Telegram & WhatsApp Executive AI Access."""
import os
import re
import json
import asyncio
import logging
import threading
from pathlib import Path
from typing import Optional, Dict, Any, List, Tuple
import httpx

from app.config import settings
from app.services import (
    briefing_service,
    audit_service,
    task_service,
    mcp_service,
    llm_service,
    profile_service,
    academic_service,
    learning_service
)
from app.models.approval import ApprovalDecision, ApprovalStatusEnum, RiskLevelEnum
from app.models.academic import AssignmentStatusEnum
from app.prompts import (
    build_executive_system_prompt,
    format_permission_request,
    format_action_executed_notification,
    format_action_rejected_notification,
    PLATFORM_TELEGRAM,
    PLATFORM_WHATSAPP
)
from mcp_servers import linkedin_server

logger = logging.getLogger(__name__)

# Track Telegram message offset to avoid duplicate processing
_LAST_TELEGRAM_OFFSET = 0

# Thread-safe persistent HTTP keep-alive client for instant Telegram Bot API calls
_ORIG_HTTPX_CLIENT = httpx.Client
_TG_CLIENT_LOCK = threading.Lock()
_TG_HTTP_CLIENT: Optional[httpx.Client] = None


def _get_telegram_client() -> httpx.Client:
    global _TG_HTTP_CLIENT
    if httpx.Client is not _ORIG_HTTPX_CLIENT:
        return httpx.Client(timeout=25.0)
    if _TG_HTTP_CLIENT is None or _TG_HTTP_CLIENT.is_closed:
        with _TG_CLIENT_LOCK:
            if _TG_HTTP_CLIENT is None or _TG_HTTP_CLIENT.is_closed:
                _TG_HTTP_CLIENT = _ORIG_HTTPX_CLIENT(
                    timeout=25.0,
                    limits=httpx.Limits(max_keepalive_connections=10, max_connections=20, keepalive_expiry=60.0),
                )
    return _TG_HTTP_CLIENT


def _dispatch_typing_async(chat_id: str) -> None:
    """Fires Telegram 'typing...' feedback in background so agent reasoning starts immediately (0ms wait)."""
    if not settings.TELEGRAM_BOT_TOKEN:
        return

    def _safe_send():
        try:
            send_telegram_chat_action(chat_id=chat_id, action="typing")
        except Exception:
            pass

    threading.Thread(target=_safe_send, daemon=True).start()

# Multi-turn in-memory conversational history buffer (sender_id -> [{"role": "user"|"assistant", "content": text}])
_CONVERSATION_HISTORY: Dict[str, List[Dict[str, str]]] = {}

def get_conversation_history(sender_id: str) -> List[Dict[str, str]]:
    """Retrieves recent multi-turn conversational history for a sender."""
    return _CONVERSATION_HISTORY.get(str(sender_id), [])

def clear_conversation_history(sender_id: str) -> None:
    """Clears multi-turn conversational history for a sender."""
    _CONVERSATION_HISTORY[str(sender_id)] = []

def add_conversation_turn(sender_id: str, user_text: str, assistant_text: str) -> None:
    """Appends user input and assistant response to conversation history, capped at 10 turns."""
    sid = str(sender_id)
    if sid not in _CONVERSATION_HISTORY:
        _CONVERSATION_HISTORY[sid] = []
    _CONVERSATION_HISTORY[sid].append({"role": "user", "content": user_text})
    _CONVERSATION_HISTORY[sid].append({"role": "assistant", "content": assistant_text})
    if len(_CONVERSATION_HISTORY[sid]) > 20:
        _CONVERSATION_HISTORY[sid] = _CONVERSATION_HISTORY[sid][-20:]

# Comprehensive LinkedIn URL patterns supporting international subdomains (in.linkedin.com, etc.),
# missing schemes (linkedin.com/in/...), and tracking query parameters (?utm_source=...)
LINKEDIN_PROFILE_PATTERN = re.compile(
    r'(?:https?://)?(?:[a-zA-Z0-9_.-]+\.)?linkedin\.com/(?:in|profile)/([a-zA-Z0-9_\-%]+)/?(?:\?[^\s]*)?',
    re.IGNORECASE
)
LINKEDIN_POST_PATTERN = re.compile(
    r'(?:https?://)?(?:[a-zA-Z0-9_.-]+\.)?linkedin\.com/(?:posts|feed/update)/[^\s]+',
    re.IGNORECASE
)

def _is_authorized_sender(sender_id: str, platform: str) -> bool:
    """Checks sender authorization against configured Telegram/WhatsApp owner locks."""
    if platform == "telegram" and settings.TELEGRAM_ALLOWED_CHAT_ID:
        return str(sender_id) == str(settings.TELEGRAM_ALLOWED_CHAT_ID)
    if platform == "whatsapp" and settings.WHATSAPP_ALLOWED_NUMBER:
        clean_sender = sender_id.replace("whatsapp:", "").strip().lstrip("+")
        clean_allowed = settings.WHATSAPP_ALLOWED_NUMBER.replace("whatsapp:", "").strip().lstrip("+")
        return clean_sender == clean_allowed
    return True


def handle_incoming_text(sender_id: str, platform: str, text: str) -> str:
    """
    Unified entry point for both Telegram and WhatsApp incoming messages.
    Enforces security authorization, parses commands, or routes to AI reasoning.
    """
    clean_text = text.strip()
    cmd = clean_text.lower()

    # 1. Security Authorization Gate
    if not _is_authorized_sender(sender_id, platform):
        return "🔒 Unauthorized: This Personal AI Manager is strictly locked to its executive owner."

    profile = profile_service.get_profile()

    # 2. Executive Commands Routing
    if cmd in ("/good", "/thumbsup", "👍"):
        from app.services import rl_service
        sess = f"{platform}_{sender_id}"
        res = rl_service.apply_delayed_reward(reward=0.9, reward_source=f"{platform.upper()}_THUMBS_UP", session_id=sess)
        if not res:
            res = rl_service.apply_delayed_reward(reward=0.9, reward_source=f"{platform.upper()}_THUMBS_UP", context_bucket="conversational")
        return f"🧠👍 Positive reinforcement (+0.90) recorded for `{res.get('action_name', 'concise_direct')}` in `{res.get('context_bucket', 'conversational')}`! I'll keep leaning into this style."

    if cmd in ("/bad", "/thumbsdown", "👎"):
        from app.services import rl_service
        sess = f"{platform}_{sender_id}"
        res = rl_service.apply_delayed_reward(reward=-0.9, reward_source=f"{platform.upper()}_THUMBS_DOWN", session_id=sess)
        if not res:
            res = rl_service.apply_delayed_reward(reward=-0.9, reward_source=f"{platform.upper()}_THUMBS_DOWN", context_bucket="conversational")
        return f"🧠👎 Negative reinforcement (-0.90) logged for `{res.get('action_name', 'concise_direct')}` — shifting exploration toward better strategies next turn."

    if cmd in ("/rl", "/rl_stats", "rl status"):
        from app.services import rl_service
        st = rl_service.get_rl_status()
        lines = [
            "🧠 *Meiyon Reinforcement Learning Status:*",
            f"• *Algorithm:* `{st['algorithm']}`",
            f"• *Replay Episodes:* `{st['total_episodes']}` | *Positive Win Rate:* `{st['positive_win_rate_pct']}%` | *Mean Reward:* `{st['mean_reward']}`",
            "\n*Leading Strategy per Context:*",
        ]
        for bucket, arms in st["context_policies"].items():
            top = arms[0] if arms else {}
            if top:
                lines.append(f"  • `{bucket}` → `{top['action_name']}` (EMA Q=`{top['ema_q']}`, pulls=`{top['pulls']}`)")
        return "\n".join(lines)

    if cmd in ("/status", "/diag", "/health", "status", "health"):
        import threading
        threads = [t.name for t in threading.enumerate()]
        has_poller = any("telegram" in t.lower() or "poller" in t.lower() for t in threads)
        tok_set = bool(settings.TELEGRAM_BOT_TOKEN)
        masked_tok = settings.TELEGRAM_BOT_TOKEN[:6] + "..." + settings.TELEGRAM_BOT_TOKEN[-4:] if tok_set else "NOT SET"
        from app.services import agent_service
        agent_status = f"🟢 Active ({len(agent_service.ALL_AGENT_TOOLS)} tools)" if agent_service.is_agent_available() else "🔴 Inactive"
        return (
            f"🤖 *Meiyon System Diagnostics:*\n"
            f"• *Telegram Enabled:* `{settings.TELEGRAM_ENABLED}`\n"
            f"• *Telegram Token:* `{masked_tok}`\n"
            f"• *Telegram Allowed Chat ID:* `{settings.TELEGRAM_ALLOWED_CHAT_ID or 'Not Set (Open)'}`\n"
            f"• *Telegram Poller Thread:* `{'🟢 RUNNING' if has_poller else '🔴 NOT RUNNING'}`\n"
            f"• *LangChain Agentic AI:* `{agent_status}`\n"
            f"• *Active Threads:* `{', '.join(threads)}`\n"
            f"• *Supabase Connected:* `{'🟢 Yes' if bool(settings.SUPABASE_URL and settings.SUPABASE_KEY) else '❌ No'}`"
        )

    if cmd in ("/start", "help", "/help", "menu"):
        return (
            f"👋 *Welcome, {profile.full_name}!* I am *Meiyon*, your Executive Personal AI Manager & Academic Partner.\n\n"
            "🎓 *College Attendance & Academic Tracking:*\n"
            "• `/attendance` - Current attendance %, subject breakdown & 75% alerts\n"
            "• `/absent <subject>` - Log absence today (e.g. `/absent AI`)\n"
            "• `/present <subject>` - Log class attended (e.g. `/present DBMS`)\n"
            "• `/assignments` - Pending assignments & submission deadlines\n"
            "• `/assignment add <Sub> | <Title> | <Due>` - Add new assignment\n"
            "• `/submit <id> [marks]` - Mark assignment submitted or graded\n"
            "• `/pdf` or `/report` - Compile & receive Attendance & Assignment PDF report\n\n"
            "💼 *Executive & Career Management:*\n"
            "• `/briefing` - Today's top priorities & strategic AI advice\n"
            "• `/emails` - Live Gmail inbox & recruiter communications\n"
            "• `/email <1-5>` - Read full email body & details\n"
            "• `/reply <1-5>` - Stage AI email response with approval gate\n"
            "• `/mail <to> | <subject> | <body>` - Send an email directly via Gmail SMTP\n"
            "• `/linkedin` - Check LinkedIn messages & connection requests\n"
            "• `/company <name>` - Verify company details & legitimacy via Google\n"
            "• `/tasks` - View scheduled task commitments\n"
            "• `/task add <Title> [| Due Date]` - Add new task commitment (Zapier synced)\n"
            "• `/done <id>` - Mark a task as completed\n"
            "• `/remind <when> | <message>` - Set proactive reminder (e.g. `/remind in 30m | Check drone battery`)\n"
            "• `/reminders` - List upcoming & active reminders (1-by-1)\n"
            "• `/review` or `reminder and remember` - Show unified 1-by-1 Reminders + Remembered list\n"
            "• `snooze r1 15` / `dismiss r1` - Snooze or dismiss any reminder by number or ID\n"
            "• `/autofill <url>` - Auto-fill job applications, Google Forms & generate bookmarklet\n"
            "• `/important <Title>: <Content>` - Mark & save critical data/fact\n\n"
            "🧠 *Self-Learning & Adaptive Persona:*\n"
            "• `/memory` - View everything I've learned (numbered 1-by-1)\n"
            "• `/remember <text>` - Teach me a new rule (e.g. `/remember Call me bro and be casual`)\n"
            "• `/forget <m1/id/text>` - Delete an outdated learned rule by number or ID\n"
            "• `/improve` - Run self-improvement reflection & conflict cleanup\n"
            "• `/clear` - Reset conversation memory buffer\n\n"
            "☁️ *Supabase Cloud Storage & Persistence:*\n"
            "• `/supabase` - View Supabase cloud connection & stored files\n"
            "• `/supabase backup` - Trigger instant cloud database backup to Supabase\n"
            "• `/supabase restore` - Restore latest cloud database snapshot\n\n"
            "🔍 *Google Search, OKF + RAG + JEV & Live Intelligence:*\n"
            "• `/search <query>` - Real-time Google search (e.g. `/search latest edge AI drone models`)\n"
            "• `/okf <query>` | `/okf index` - Query or inspect canonical OKF Markdown knowledge graph\n"
            "• `/okf promote <Title> | <Fact>` - Promote a verified rule into canonical OKF knowledge\n"
            "• `/rag <query>` / `/jev <query>` - Hybrid OKF + RAG + Joint Evidence Verification cross-source check\n"
            "• `/learnweb <topic>` - Research topic on Google & record facts to memory\n\n"
            "🤖 *Multi-Agent Collaborative Team:*\n"
            "• `/agents` - View all 8 specialized Meiyon agents & recent handoffs\n"
            "• `/workflow <task>` - Run multi-agent delegation across specialists\n\n"
            "💬 *Or just chat naturally!* E.g. 'Be more friendly', 'Remember I have test on Friday', 'What emails do I have?', or 'Send my attendance pdf'."
            + (f"\n\n🔐 *Security Guard:* Your Telegram Chat ID is `{sender_id}`. Set `TELEGRAM_ALLOWED_CHAT_ID={sender_id}` in your environment to lock access exclusively to your account." if platform == "telegram" and not settings.TELEGRAM_ALLOWED_CHAT_ID else "")
        )

    if cmd in ("/review", "/listall", "review"):
        return learning_service.build_one_by_one_reminder_and_memory_list()

    if cmd in ("/improve", "/reflect", "improve yourself", "self improve", "run self improvement"):
        stats = learning_service.run_self_improvement_cycle()
        return (
            f"🧬 *Self-Improvement Cycle Complete:*\n"
            f"• Reviewed: *{stats['memories_reviewed']}* rules | Active clean rules: *{stats['active_rules_count']}*\n"
            f"• Pruned noise: *{stats['noise_pruned']}* | Merged dups: *{stats['duplicates_merged']}*\n"
            f"• Conflicts resolved: *{stats['conflicts_resolved']}* | New chat insights: *{stats['new_insights_learned']}*"
        )

    if cmd.startswith("/dismiss ") or cmd.startswith("dismiss "):
        from app.services import reminder_service
        target = clean_text.split(maxsplit=1)[1].strip() if " " in clean_text else ""
        matched = reminder_service.resolve_reminder_by_index_or_prefix(target)
        if not matched:
            return f"❌ No active reminder found matching `{target}`."
        dismissed = reminder_service.dismiss_reminder(matched.id)
        return f"✅ Dismissed reminder: *{dismissed.delivery_message}* (`{dismissed.id[:8]}`)"

    if cmd.startswith("/snooze ") or cmd.startswith("snooze "):
        from app.services import reminder_service
        parts = clean_text.split()[1:]
        if not parts:
            return "⚠️ Usage: `snooze r1 15` (or `/snooze <id> 15`)"
        target = parts[0]
        mins = int(parts[1]) if len(parts) > 1 and parts[1].isdigit() else 15
        matched = reminder_service.resolve_reminder_by_index_or_prefix(target)
        if not matched:
            return f"❌ No active reminder found matching `{target}`."
        snoozed = reminder_service.snooze_reminder(matched.id, minutes=max(1, min(mins, 1440)))
        return f"⏰ Snoozed *{snoozed.delivery_message}* for {mins}m -> `{reminder_service.format_ist_timestamp(snoozed.remind_at)}`"

    if cmd in ("/memory", "/learned", "memory", "learned", "my memory", "what have you learned") or any(p in cmd for p in ("what do you remember", "what have you learned", "show your memory", "show my memory", "show learned rules", "memory bank")):
        mems = learning_service.get_clean_active_memories(limit=25)
        if not mems:
            return (
                "🧠 *Self-Learning Memory Bank:*\n"
                "I haven't learned specific custom rules yet!\n\n"
                "💡 *Teach me anytime by replying:*\n"
                "• `/remember I prefer short crisp answers`\n"
                "• `/remember Call me Mohil`"
            )
        lines = [
            f"🧠 *MEIYON'S LEARNED MEMORY & ADAPTIVE PERSONA*",
            f"• *Learned Rules:* {len(mems)} active memories (1-by-1)\n"
        ]
        for idx, m in enumerate(mems, 1):
            short_id = m.id[:8]
            conf_pct = int(round(m.confidence_score * 100))
            lines.append(f"*{idx}.* `[{m.category.value} | {conf_pct}%]` *{m.key}:*\n   _{m.content}_\n   (Ref: `m{idx}` | ID: `{short_id}`)")
        lines.append("\n💡 *Actions:* Reply `/remember <text>` to add, `/forget m1` to remove 1-by-1, or `reminder and remember` for both lists.")
        return "\n".join(lines)

    if cmd.startswith("/remember ") or cmd.startswith("/learn ") or cmd.startswith("remember: "):
        raw = clean_text
        for pfx in ("/remember ", "/learn ", "remember: "):
            if raw.lower().startswith(pfx):
                raw = raw[len(pfx):].strip()
                break
        if raw:
            key_slug = re.sub(r"[^a-z0-9_]+", "_", raw[:25].lower()).strip("_")
            mem = learning_service.add_or_update_memory(
                category="PREFERENCE",
                key=f"user_{key_slug}",
                content=raw,
                source="EXPLICIT_USER_COMMAND"
            )
            return (
                f"✨ *Learned & Saved to Memory!*\n"
                f"• *Learned:* _\"{mem.content}\"_\n"
                f"• *Category:* `{mem.category.value}`\n\n"
                f"I've updated my internal persona and will follow this in our conversations from now on! 😊"
            )

    if cmd.startswith("/forget "):
        target = clean_text[len("/forget "):].strip()
        success = learning_service.deactivate_memory(target)
        if success:
            return f"🧹 *Memory Removed:* I've forgotten `{target}`."
        else:
            return f"❌ Could not find an active memory matching `{target}`. Type `/memory` to view learned rules."

    if cmd in ("/clear", "clear", "reset", "reset chat", "clear memory"):
        clear_conversation_history(sender_id)
        return (
            f"🧹 *Chat Memory Cleared!*\n"
            f"Starting a fresh conversational slate. What would you like to explore next, {profile.full_name}?"
        )

    if cmd in ("/reminders", "reminders", "my reminders", "upcoming reminders"):
        from app.services import reminder_service
        rems = reminder_service.list_reminders(status="SCHEDULED")
        if not rems:
            return "⏰ All caught up — zero scheduled reminders right now! Set one anytime with `/remind in 30m | Check battery` or `reminder tomorrow 9am Call HR`."
        lines = [f"⏰ *Upcoming Reminders ({len(rems)}, 1-by-1):*\n"]
        for idx, r in enumerate(rems[:10], 1):
            ist_str = reminder_service.format_ist_timestamp(r.remind_at)
            lines.append(f"*{idx}.* *{r.delivery_message}* — `{ist_str}` (`r{idx}` | ID: `{r.id[:8]}`)")
        lines.append("\n👉 `snooze r1 15` or `dismiss r1` to act one by one.")
        return "\n".join(lines)

    if cmd.startswith("/remind "):
        from app.services import reminder_service
        body = clean_text[len("/remind "):].strip()
        if "|" in body:
            when_part, msg_part = [p.strip() for p in body.split("|", 1)]
        else:
            msg_part, when_part = reminder_service.parse_reminder_clause(body)
        rem, ist_str = reminder_service.schedule_smart_reminder(
            message_or_title=msg_part,
            when_str=when_part,
            channel=platform.upper()
        )
        return (
            f"⏰ Got it! I'll ping you on *{ist_str}* about *{msg_part}*.\n"
            f"_(Ref: `{rem.id[:8]}`)_"
        )

    # Smart Dual 'Reminder' & 'Remember' Keyword / Compound Task Parser
    dual_res = learning_service.parse_dual_reminder_and_remember(clean_text, channel=platform.upper())
    if dual_res:
        add_conversation_turn(sender_id, clean_text, dual_res["reply"])
        return dual_res["reply"]

    if cmd.startswith("/autofill ") or cmd.startswith("autofill "):
        target_url = clean_text.split(maxsplit=1)[1].strip()
        try:
            from app.services.autofill import autofill_form, UnsafeURLError
            res = autofill_form(url=target_url)
            field_lines = []
            for ff in res.filled_fields[:5]:
                field_lines.append(f"• *{ff.field.label}:* `{ff.suggested_value[:35]}`")
            fields_str = "\n".join(field_lines)
            warn_banner = f"\n⚠️ *Security Notices:* {len(res.security_warnings)} prompt-injection pattern(s) neutralized.\n" if res.security_warnings else ""
            return (
                f"📋 *MEIYON AUTOFILL ENGINE*\n\n"
                f"• *Platform:* {res.detected_platform} ({res.title})\n"
                f"• *Target Link:* {res.url}\n"
                f"• *Coverage:* {res.filled_count}/{res.total_fields} fields mapped ({res.fill_percentage}%)\n\n"
                f"✅ *Sample Pre-Filled Values:*\n{fields_str}\n"
                f"{warn_banner}\n"
                f"💡 *1-Click Bookmarklet:* Call `/api/autofill/fill` or `autofill_link_or_form` to copy your instant autofill bookmarklet.\n"
                f"🛡️ *Status:* Staged for human review."
            )
        except UnsafeURLError as e:
            return f"🛡️ *Security Block:* {str(e)}"
        except Exception as e:
            logger.error("Bot /autofill error: %s", str(e))
            return "❌ Unable to process this form URL safely. Ensure it is a valid HTTPS link."

    is_briefing_query = cmd in ("/briefing", "briefing", "today", "schedule", "daily briefing") or any(p in cmd for p in (
        "daily briefing", "briefing", "give me my briefing", "what are my priorities", "what should i do today",
        "today's briefing", "today's agenda", "today's priorities", "brief me",
        "morning briefing", "what's on my schedule", "show my schedule"
    ))
    if is_briefing_query:
        briefing = briefing_service.generate_daily_briefing()
        p_lines = []
        for i, t in enumerate(briefing.top_three_priorities, 1):
            p_lines.append(f"{i}. *{t.title}* [{t.priority}]")
        priorities_str = "\n".join(p_lines) if p_lines else "No urgent tasks today."

        overdue_str = f"⚠️ *Overdue:* {len(briefing.overdue_commitments)}" if briefing.overdue_commitments else "✅ Zero overdue tasks"
        approvals_str = f"🛡️ *Pending Approvals:* {len(briefing.tasks_awaiting_approval)}" if briefing.tasks_awaiting_approval else "✅ All clear"

        return (
            f"📊 *DAILY EXECUTIVE BRIEFING*\n"
            f"_{briefing.greeting}_\n\n"
            f"🎯 *Top Priorities:*\n{priorities_str}\n\n"
            f"{overdue_str} | {approvals_str}\n\n"
            f"💡 *Executive Summary & AI Insight:*\n{briefing.executive_summary}"
        )

    # 2. Executive Commands Routing: Emails & Live Gmail MCP
    EMAIL_TRIGGER_WORDS = (
        "/emails", "emails", "sync emails", "check emails", "check email",
        "fetch emails", "my emails", "inbox", "check inbox", "show emails",
        "email list", "latest emails", "unread emails", "check mail",
        "check gmail", "mail", "fetch email details", "get emails",
        "read emails", "email details"
    )
    is_email_list_query = (
        cmd in EMAIL_TRIGGER_WORDS or
        any(p in cmd for p in (
            "check my email", "check my emails", "check email", "check emails",
            "what emails", "what email", "show my email", "show my emails",
            "show email", "show emails", "fetch my email", "fetch emails",
            "get my email", "get emails", "read my emails", "do i have any email",
            "any new email", "any unread email", "did anyone email", "recruiter email",
            "recruiter emails", "my inbox", "check inbox", "check my inbox", "open inbox"
        ))
    ) and not any(cmd.startswith(pfx) for pfx in ("/email ", "/read ", "read email ", "view email ", "open email ", "/reply ", "reply to email "))
    if is_email_list_query:
        emails = mcp_service.get_active_inbox_emails(limit=5, sync_live=True)
        if not emails:
            return (
                "📬 *Gmail MCP:* Your inbox is clean! Zero unread emails right now.\n\n"
                f"Configured Account: `{settings.GMAIL_ADDRESS}`"
            )
        lines = [
            f"📬 *GMAIL INBOX — ACTIVE COMMUNICATIONS*",
            f"• *Account:* `{settings.GMAIL_ADDRESS}`",
            f"• *Found:* {len(emails)} active inquiries in inbox\n"
        ]
        from app.services import rag_jev_service
        for idx, e in enumerate(emails, 1):
            jev = rag_jev_service.evaluate_email_with_jev(e.sender, e.subject, e.body)
            risk_badge = f"[{e.phishing_risk.value}]" if e.phishing_risk.value != "LOW" else "✅ Verified"
            jev_badge = f"{jev['jev_verdict']} ({jev['jev_score']:.2f})"
            clean_snippet = re.sub(r"[\r\n\t]+", " ", e.body).strip()
            if len(clean_snippet) > 110:
                clean_snippet = clean_snippet[:107] + "..."
            clean_sender = re.sub(r"[\r\n\t]+", " ", e.sender).strip()
            clean_subject = re.sub(r"[\r\n\t]+", " ", e.subject).strip()
            
            # Format human-readable date/time
            date_display = ""
            if e.received_at:
                try:
                    if "T" in e.received_at:
                        dt = datetime.fromisoformat(e.received_at.replace("Z", "+00:00"))
                    else:
                        from email.utils import parsedate_to_datetime
                        dt = parsedate_to_datetime(e.received_at)
                    date_display = f" • _{dt.strftime('%d %b, %H:%M')}_"
                except Exception:
                    date_display = f" • _{e.received_at[:10]}_"

            lines.append(
                f"*{idx}.* *From:* `{clean_sender}`{date_display}\n"
                f"   *Subject:* {clean_subject}\n"
                f"   *Status:* {risk_badge} ({e.detected_intent.value}) | *JEV:* `{jev_badge}`\n"
                f"   *Snippet:* _{clean_snippet}_\n"
                f"   👉 Read: `/email {idx}` | Reply: `/reply {idx}`\n"
            )
        lines.append("💡 *Actions:* Reply `/email 1` (or 2, 3...) to read the full body, or `/reply 1` to draft an email response.")
        return "\n".join(lines)

    email_read_match = re.search(r"(?:(?:read|view|open|show|details of|check)\s+email\s+(\d+|[a-zA-Z0-9_\-]+)|\bemail\s+(\d+)\b)", clean_text, re.IGNORECASE)
    if (
        cmd.startswith("/email ") or cmd.startswith("/read ") or
        cmd.startswith("read email ") or cmd.startswith("view email ") or
        cmd.startswith("open email ") or cmd.startswith("show email ") or
        cmd.startswith("email details ") or cmd.startswith("details of email ") or
        (email_read_match and not is_email_list_query and not cmd.startswith("/reply") and not any(w in cmd for w in ("send", "compose", "write", "company", "valid", "verify", "scam")))
    ):
        raw = clean_text
        for pfx in ("/email ", "/read ", "read email ", "view email ", "open email ", "show email ", "email details ", "details of email "):
            if raw.lower().startswith(pfx):
                raw = raw[len(pfx):].strip()
                break
        else:
            if email_read_match:
                raw = (email_read_match.group(1) or email_read_match.group(2) or "").strip()
        matched_email = mcp_service.get_email_by_identifier(raw)
        if not matched_email:
            return f"❌ Could not find an email matching '{raw}'. Reply `/emails` to see available messages in your inbox."

        risk_str = "🟢 Safe / Verified" if matched_email.phishing_risk.value == "LOW" else f"⚠️ Warning [{matched_email.phishing_risk.value}]"
        clean_body = matched_email.body.strip()
        if len(clean_body) > 1500:
            clean_body = clean_body[:1490] + "\n... [truncated for mobile display]"

        reply_proposal = ""
        if matched_email.proposed_reply and not matched_email.proposed_reply.startswith("[SECURITY ALERT]"):
            reply_proposal = (
                f"\n\n🤖 *AI Suggested Reply Draft:*\n"
                f"```\n{matched_email.proposed_reply}\n```\n"
                f"👉 To stage this reply for sending, reply: `/reply {matched_email.id[:8]}`"
            )

        return (
            f"📧 *EMAIL DETAILS [{matched_email.id[:8]}]*\n"
            f"━━━━━━━━━━━━━━━━━━━━━━━━━\n"
            f"• *From:* {matched_email.sender}\n"
            f"• *Subject:* {matched_email.subject}\n"
            f"• *Date:* {matched_email.received_at[:19]}\n"
            f"• *Security Status:* {risk_str}\n"
            f"• *Intent:* `{matched_email.detected_intent.value}`\n\n"
            f"📄 *Full Message Body:*\n"
            f"─────────────────────────\n"
            f"{clean_body}\n"
            f"─────────────────────────"
            f"{reply_proposal}"
        )

    email_reply_match = re.search(r"(?:reply to|respond to|send reply to)\s+email\s+(\d+|[a-zA-Z0-9_\-]+)", clean_text, re.IGNORECASE)
    if cmd.startswith("/reply ") or cmd.startswith("reply to email ") or email_reply_match:
        raw = clean_text
        if cmd.startswith("/reply "):
            target = raw[len("/reply "):].strip()
        elif cmd.startswith("reply to email "):
            target = raw[len("reply to email "):].strip()
        elif email_reply_match:
            target = email_reply_match.group(1).strip()
        else:
            target = "1" 
        matched = mcp_service.get_email_by_identifier(target)
        if not matched:
            return f"❌ Could not find email matching '{target}'. Reply `/emails` to see your inbox."
        
        reply_body = matched.proposed_reply or (
            f"Dear Hiring Team,\n\n"
            f"Thank you for contacting me. I am very interested and would appreciate discussing next steps.\n\n"
            f"Best regards,\n{profile.full_name}\nB.Tech Computer Science (AI)"
        )
        appr = audit_service.create_approval_request(
            title=f"Send Email Reply to {matched.sender}",
            description=f"Authorized email response for: {matched.subject}",
            action_payload={
                "action_type": "GMAIL_SEND",
                "recipient": matched.sender,
                "subject": f"Re: {matched.subject}",
                "body": reply_body
            },
            risk_level=RiskLevelEnum.MEDIUM
        )
        return format_permission_request(
            approval_id=appr.id,
            action_type="GMAIL_SEND",
            title=f"Send Email to {matched.sender}",
            description=f"Outbound reply to {matched.subject}",
            payload_preview=f"To: {matched.sender}\nSubject: Re: {matched.subject}\n\nBody:\n{reply_body}",
            risk_level="MEDIUM",
            platform=platform
        )

    if cmd in ("/linkedin", "linkedin", "sync linkedin", "linkedin link", "linkedin links", "check linkedin", "linkedin status", "linkedin updates", "/li") or any(p in cmd for p in ("check my linkedin", "show linkedin", "any linkedin message", "connection request", "my linkedin")):
        res = mcp_service.sync_linkedin_activity_via_mcp(limit=5)
        if res.status in ("AUTH_REQUIRED", "ERROR"):
            return (
                f"🔐 *LinkedIn Sync Paused ({res.status}):*\n"
                f"{res.message}\n\n"
                "👉 Update `LINKEDIN_LI_AT_COOKIE` via `.env` / `POST /api/communication/mcp/config`, "
                "or trigger `POST /api/communication/linkedin/refresh-session` cleanly."
            )
        interactions = res.interactions or mcp_service.list_linkedin_interactions(limit=5)
        if not interactions:
            return (
                "💼 *LinkedIn MCP Status:*\n"
                "Zero new recruiter messages or pending connection requests right now. All caught up!\n\n"
                "💡 *Pro-tip:* Send any LinkedIn profile link (e.g. `https://www.linkedin.com/in/username` or `linkedin.com/in/username`) to automatically stage a personalized connection invite!"
            )
        lines = [f"💼 *LinkedIn Activity ({len(interactions)} items):*"]
        for item in interactions:
            title_str = f" ({item.sender_title})" if item.sender_title else ""
            co_str = f" at {item.company}" if item.company else ""
            content_snippet = item.content.replace("\n", " ").strip()
            if len(content_snippet) > 100:
                content_snippet = content_snippet[:97] + "..."
            lines.append(f"\n• *{item.interaction_type}:* *{item.sender_name}*{title_str}{co_str}\n  _{content_snippet}_")
            if item.profile_url:
                lines.append(f"  🔗 Profile: {item.profile_url}")
        lines.append("\nType `/approvals` to review any staged responses, or paste any LinkedIn profile link to stage a connection invite.")
        return "\n".join(lines)

    if cmd in ("/agents", "agents", "show agents", "how many agents", "agent team"):
        from app.services import multi_agent_service
        roster = multi_agent_service.get_multi_agent_roster()
        lines = [
            f"🤖 *MEIYON MULTI-AGENT TEAM ({roster['total_agents']} Active Agents)*",
            "_Every task is routed to the best specialist, and agents call each other via `ask_agent_for_help` cleanly._\n",
        ]
        for idx, ag in enumerate(roster["agents"], 1):
            lines.append(f"{idx}. *{ag['name']}* (`{ag['id']}` — {ag['tool_count']} tools)\n   _{ag['short_role']}_")
        recent_h = roster.get("recent_handoffs", [])[:3]
        if recent_h:
            lines.append("\n🔄 *Recent Agent Collaborations:*")
            for h in recent_h:
                lines.append(f"• `{h['from_agent']}` -> `{h['to_agent']}` ({h['status']}, {int(h.get('elapsed_ms', 0))}ms)")
        lines.append("\nRun `/workflow <task>` to orchestrate a multi-agent workflow.")
        return "\n".join(lines)

    if cmd.startswith("/workflow "):
        from app.services import multi_agent_service
        task_q = clean_text.split(" ", 1)[1].strip()
        if not task_q:
            return "Usage: `/workflow <task spanning one or more domains>`"
        trace = multi_agent_service.run_multi_agent_workflow(
            prompt=task_q,
            platform=platform,
            session_id=f"{platform}_{sender_id}",
            allow_offline_tool_fallback=True,
        )
        chain = " -> ".join(trace.get("agents_involved") or [trace.get("primary_agent") or "supervisor"])
        body_out = trace.get("reply") or llm_service.generate_contextual_fallback(task_q, candidate_name=profile.full_name)
        return f"🤖 *Multi-Agent Workflow:* `{chain}`\n\n{body_out}"

    if cmd == "/okf" or cmd.startswith("/okf "):
        from app.services import okf_service
        arg = clean_text[4:].strip()
        if not arg or arg.lower() == "index":
            summary = okf_service.get_okf_summary()
            concept_lines = [
                f"• *{c['title']}* (`{c['type']}`, `{c['rel_path']}`)"
                for c in summary.get("concepts", [])[:10]
            ]
            return (
                "📚 *CANONICAL OKF KNOWLEDGE GRAPH*\n"
                f"• Concepts: `{summary.get('total_concepts', 0)}` | Link Edges: `{summary.get('graph_edges', 0)}`\n\n"
                + "\n".join(concept_lines or ["No OKF concepts indexed yet."])
            )
        if arg.lower().startswith("promote "):
            payload = arg[8:].strip()
            if "|" not in payload:
                return "Usage: `/okf promote <Title> | <Verified content>`"
            title, content = [part.strip() for part in payload.split("|", 1)]
            try:
                promoted = okf_service.promote_concept_to_okf(title=title, content=content)
            except ValueError as ve:
                return f"⚠️ *OKF Promotion Blocked:* {ve}"
            return (
                f"✅ *Promoted to Canonical OKF:* `{promoted['rel_path']}`\n"
                f"_{title}_ is now versioned in `knowledge/index.md` & `knowledge/log.md`."
            )

        res = okf_service.query_okf_bundle(query=arg, top_k=3, include_linked=True)
        lines = [
            f"📚 *OKF Knowledge Lookup* (`{res['route']}`)",
            f"Scanned `{res['total_concepts']}` concepts:",
        ]
        for idx, m in enumerate(res.get("matches", []), 1):
            lines.append(f"{idx}. *[{m['type'].upper()}]* {m['title']} (`{m['okf_score']}`)\n   _{m['excerpt'][:170]}_")
        if not res.get("matches"):
            lines.append("No direct OKF match — try `/rag " + arg + "` for live Inbox/DB hybrid search.")
        if res.get("linked_concepts"):
            linked_titles = ", ".join(lc["title"] for lc in res["linked_concepts"][:3])
            lines.append(f"\n🔗 *Linked OKF Concepts:* {linked_titles}")
        return "\n".join(lines)

    if cmd.startswith("/rag ") or cmd.startswith("/jev "):
        from app.services import rag_jev_service
        q = clean_text.split(" ", 1)[1].strip()
        if not q:
            return "Usage: `/rag <query or company/email check>`"
        res = rag_jev_service.joint_evidence_verify(query=q, verify_external=True, top_k=5)
        lines = [
            f"🔎 *OKF + RAG + JEV Verdict:* `{res['jev_verdict']}` (Score `{res['jev_score']}`)",
            f"• Route: `{res.get('knowledge_route', 'HYBRID_OKF_RAG')}` | OKF: `{res.get('okf_grounding_score', 0.0)}` | RAG: `{res['rag_grounding_score']}` | Security: `{res['security_trust_score']}`",
        ]
        for idx, m in enumerate(res.get("okf_matches", [])[:2], 1):
            lines.append(f"OKF {idx}. *[{m['type'].upper()}]* {m['title']} _(score={m['okf_score']})_")
        for idx, c in enumerate(res.get("citations", []), 1):
            lines.append(f"{idx}. *[{c['source_type'].upper()}]* {c['title']} _(rrf={c['rrf_score']})_")
        if res.get("risk_flags"):
            lines.append(f"\n⚠️ *Risk Flags:* {'; '.join(res['risk_flags'][:3])}")
        return "\n".join(lines)

    # Diagnostic & Troubleshooting Trigger for LinkedIn / MCP
    if any(p in cmd for p in ("mcp status", "why is linkedin", "linkedin not working", "linkedin error", "diagnostics", "check mcp", "system status")):
        mcp_stat = mcp_service.get_mcp_system_status()
        li_stat = mcp_stat.linkedin
        gm_stat = mcp_stat.gmail
        return (
            "🛰️ *MCP SYSTEM DIAGNOSTICS & HEALTH*\n"
            "━━━━━━━━━━━━━━━━━━━━━━━━━\n"
            f"💼 *LinkedIn MCP:* {'🟢 Connected' if li_stat.get('connected') else '🔴 Disconnected'}\n"
            f"  • *Mode:* `{li_stat.get('mode')}`\n"
            f"  • *Zapier MCP Active:* `{'Yes' if li_stat.get('zapier_mcp_active') else 'No (Unavailable / Unauthorized)'}`\n"
            f"  • *Session Cookie:* {'✅ Configured (Run /linkedin to verify live auth)' if li_stat.get('session_cookie_configured') else '⚠️ Not Set (Using Sandbox)'}\n"
            f"  • *Headless Browser:* `{li_stat.get('headless')}`\n\n"
            f"📬 *Gmail MCP:* {'🟢 Connected' if gm_stat.get('connected') else '🔴 Disconnected'}\n"
            f"  • *Mode:* `{gm_stat.get('mode')}`\n"
            f"  • *Address:* `{gm_stat.get('configured_address')}`\n\n"
            "🔑 *If LinkedIn Shows AUTH_REQUIRED:*\n"
            "Update `LINKEDIN_LI_AT_COOKIE` in `.env` or trigger `POST /api/communication/linkedin/refresh-session` to capture a fresh `li_at` cookie.\n\n"
            "💡 *How to Use LinkedIn in Chat:*\n"
            "• *Check Inbox/Requests:* `/linkedin`\n"
            "• *Send Profile Link:* Paste any profile URL (e.g. `https://www.linkedin.com/in/username` or `linkedin.com/in/username`) to automatically stage a connection invite.\n"
            "• *Add Custom Note:* `connect linkedin.com/in/username note: Looking forward to discussing ML roles`\n"
            "• *Inspect Profile:* `view profile linkedin.com/in/username`"
        )

    if cmd in ("/approvals", "approvals"):
        pending = audit_service.list_approvals(status="PENDING")
        if not pending:
            return "🛡️ *Security Gate:* No actions currently awaiting approval. Everything is up to date."
        lines = ["🛡️ *Pending Human Approvals:*"]
        for a in pending:
            short_id = a.id[:8]
            lines.append(f"\n• *[{short_id}]* {a.title}\n  _{a.description}_\n  Action: `/approve {short_id}` or `/reject {short_id}`")
        return "\n".join(lines)

    if cmd.startswith("/approve ") or cmd.startswith("approve "):
        prefix = "/approve " if cmd.startswith("/approve ") else "approve "
        short_id = clean_text[len(prefix):].strip()
        pending = audit_service.list_approvals(status="PENDING")
        matched = next((a for a in pending if a.id.startswith(short_id)), None)
        if not matched:
            return f"❌ No pending approval found matching ID '{short_id}'."
        dec = audit_service.decide_approval(
            matched.id,
            ApprovalDecision(decision=ApprovalStatusEnum.APPROVED, reason="Authorized via Mobile Messaging")
        )
        mcp_res = mcp_service.execute_approved_action(matched.id)
        inner = mcp_res.get("mcp_result", {}) if isinstance(mcp_res, dict) else {}
        dispatch_st = inner.get("status") or mcp_res.get("status", "EXECUTED")
        summary_txt = f"Status: {dispatch_st} ({inner.get('mode', 'MCP')})"
        if inner.get("error"):
            summary_txt += f"\nNote: {inner['error']}"
        return format_action_executed_notification(
            action_title=matched.title,
            approval_id=matched.id,
            result_summary=summary_txt,
            platform=platform
        )

    if cmd.startswith("/reject ") or cmd.startswith("reject "):
        prefix = "/reject " if cmd.startswith("/reject ") else "reject "
        short_id = clean_text[len(prefix):].strip()
        pending = audit_service.list_approvals(status="PENDING")
        matched = next((a for a in pending if a.id.startswith(short_id)), None)
        if not matched:
            return f"❌ No pending approval found matching ID '{short_id}'."
        audit_service.decide_approval(
            matched.id,
            ApprovalDecision(decision=ApprovalStatusEnum.REJECTED, reason="Rejected via Mobile Messaging")
        )
        return format_action_rejected_notification(
            action_title=matched.title,
            approval_id=matched.id,
            reason="Declined via Mobile Messaging",
            platform=platform
        )

    if cmd in ("/tasks", "tasks", "my tasks", "show tasks", "todo", "my todo"):
        tasks = task_service.list_tasks(status="PENDING")
        if not tasks:
            return (
                "📋 *Task Board:* Zero pending tasks right now! Clean slate.\n\n"
                "💡 *Quick Actions:*\n"
                "• Add task: `/task add <Title> [| YYYY-MM-DD | Notes]`\n"
                "• Mark important data: `/important <Title>: <Content>`"
            )
        lines = [
            f"📋 *Active Commitments & Tasks*",
            f"• *Pending:* {len(tasks)} tasks on your board\n"
        ]
        for idx, t in enumerate(tasks[:50], 1):
            due = f" • Due: `{t.due_date[:10]}`" if t.due_date else ""
            pri_badge = "🔴 URGENT" if t.priority.value == "P1_URGENT" else ("🟡 HIGH" if t.priority.value == "P2_HIGH" else "🟢 NORMAL")
            short_id = t.id[:8]
            lines.append(f"*{idx}.* *{t.title}* [{pri_badge}]{due}\n   👉 Complete: `/done {short_id}`")
        lines.append("\n💡 *Actions:* Reply `/task add <title>` to create a task, or `/done <id>` to complete one.")
        return "\n".join(lines)

    # 2D. Task Creation, Completion & Important Data Routing
    if cmd.startswith("/task add ") or cmd.startswith("add task: ") or cmd.startswith("task: ") or cmd.startswith("/todo "):
        raw = clean_text
        for pfx in ("/task add ", "add task: ", "task: ", "/todo "):
            if raw.lower().startswith(pfx):
                raw = raw[len(pfx):].strip()
                break
        parts = [p.strip() for p in raw.split("|")]
        title = parts[0]
        due = parts[1] if len(parts) > 1 else None
        notes = parts[2] if len(parts) > 2 else None
        if title:
            from mcp_servers import task_server
            res_raw = task_server.create_task(title=title, description=notes or "", due_date=due or "", priority="P2_HIGH")
            res = json.loads(res_raw)
            due_str = f"\n• *Due:* `{due}`" if due else ""
            zap_str = " (Synced to Zapier)" if res.get("zapier_synced") else ""
            return (
                f"✅ *Task Created!*{zap_str}\n"
                f"• *Title:* {title}\n"
                f"• *Priority:* `P2_HIGH`"
                f"{due_str}\n"
                f"• *ID:* `{res.get('task_id', '')[:8]}`\n\n"
                f"💡 Type `/tasks` to view your board or `/done {res.get('task_id', '')[:8]}` when finished."
            )

    if cmd.startswith("/task done ") or cmd.startswith("/done ") or cmd.startswith("done: ") or cmd.startswith("complete task "):
        raw = clean_text
        for pfx in ("/task done ", "/done ", "done: ", "complete task "):
            if raw.lower().startswith(pfx):
                raw = raw[len(pfx):].strip()
                break
        if raw:
            from mcp_servers import task_server
            res_raw = task_server.complete_task(raw)
            res = json.loads(res_raw)
            if res.get("status") in ("SUCCESS", "COMPLETED") or res.get("task_status") == "COMPLETED":
                return f"🎉 *Task Completed!* [{res.get('task_id', '')[:8]}] *{res.get('title', '')}* marked as done!"
            return f"❌ {res.get('error', 'Could not complete task.')}"

    if cmd.startswith("/important ") or cmd.startswith("important: ") or cmd.startswith("mark important: ") or cmd.startswith("/note "):
        raw = clean_text
        for pfx in ("/important ", "important: ", "mark important: ", "/note "):
            if raw.lower().startswith(pfx):
                raw = raw[len(pfx):].strip()
                break
        if raw:
            from mcp_servers import task_server
            if ":" in raw:
                title, content = [x.strip() for x in raw.split(":", 1)]
            elif "|" in raw:
                title, content = [x.strip() for x in raw.split("|", 1)]
            else:
                title = raw[:40]
                content = raw
            res_raw = task_server.mark_important_data(title=title, content=content)
            res = json.loads(res_raw)
            zap_str = " (Synced to Zapier Tasks)" if res.get("zapier_synced") else ""
            return (
                f"⭐ *Important Data Saved!*{zap_str}\n"
                f"• *Title:* {title}\n"
                f"• *Content:* _{content}_\n"
                f"• *Status:* Saved to Active AI Memory & Urgent Priorities (P1_URGENT)\n\n"
                f"This will now be surfaced in your daily morning briefings and AI context!"
            )

    # 3. College Attendance & Academic Commands
    is_attendance_query = (
        cmd in ("/attendance", "attendance", "att", "/att", "check attendance", "my attendance", "attendance status") or
        any(p in cmd for p in (
            "what is my attendance", "how is my attendance", "check my attendance",
            "my attendance percentage", "how many classes did i miss", "how many classes have i missed",
            "how many classes attended", "am i safe in attendance", "is my attendance safe",
            "college attendance", "show attendance", "show my attendance", "attendance report", "class attendance"
        ))
    ) and not any(cmd.startswith(pfx) for pfx in ("/absent", "/present", "mark absent", "mark present", "absent in", "present in"))
    if is_attendance_query:
        summary = academic_service.get_attendance_summary()
        status_icon = "🟢 SAFE (>= 75%)" if summary.is_safe else "🔴 WARNING (< 75%)"
        lines = [
            f"🎓 *COLLEGE ATTENDANCE OVERVIEW*",
            f"• *Status:* {status_icon}",
            f"• *Overall Attendance:* *{summary.overall_percentage}%*",
            f"• *Classes Attended:* {summary.total_attended} / {summary.total_classes}",
            f"• *Total Absences:* {summary.total_absent}\n",
            "📚 *Subject Breakdown:*"
        ]
        if summary.subjects:
            for s in summary.subjects:
                badge = "✅" if s.is_safe else f"⚠️ *(Needs {s.classes_needed_for_75} classes)*"
                lines.append(f"• *{s.subject}:* {s.percentage}% ({s.attended}/{s.total_classes}) {badge}")
        else:
            lines.append("  _No attendance logged yet. Use /absent or /present to start._")

        lines.append("\n💡 *Actions:*")
        lines.append("• Mark absent: `/absent <subject>` (e.g. `/absent AI`)")
        lines.append("• Mark present: `/present <subject>` (e.g. `/present AI`)")
        lines.append("• Download PDF report: `/pdf`")
        return "\n".join(lines)

    absent_match = re.search(r"(?:i was absent in|mark me absent (?:in|for)|mark absent (?:in|for)|i missed (?:class in|class for|my)?|absent (?:in|for)?)\s+([a-zA-Z0-9\s]+)", clean_text, re.IGNORECASE)
    if any(cmd.startswith(pfx) for pfx in ("/absent", "absent", "mark absent", "noted absent")) or absent_match:
        raw = clean_text
        for pfx in ("/absent ", "absent in ", "absent on ", "absent ", "mark absent in ", "mark absent ", "noted absent "):
            if raw.lower().startswith(pfx):
                raw = raw[len(pfx):].strip()
                break
        else:
            if absent_match:
                raw = absent_match.group(1).strip()
        parts = [p.strip() for p in raw.split("|", 1)]
        subject = parts[0]
        notes = parts[1] if len(parts) > 1 else "Absent noted via chat"
        if subject:
            rec = academic_service.mark_attendance(subject=subject, status="ABSENT", notes=notes)
            summary = academic_service.get_attendance_summary()
            sub_sum = next((s for s in summary.subjects if s.subject.lower() == subject.lower()), None)
            pct_str = f"{sub_sum.percentage}%" if sub_sum else ""
            alert_str = ""
            if sub_sum and not sub_sum.is_safe:
                alert_str = f"\n\n🚨 *ATTENDANCE WARNING (<75%):*\nYour attendance in *{subject}* is now *{sub_sum.percentage}%*! You need to attend *{sub_sum.classes_needed_for_75}* consecutive classes without missing to cross 75%."
            return (
                f"📝 *Absence Noted!*\n"
                f"• *Subject:* {rec.subject}\n"
                f"• *Date:* {rec.date}\n"
                f"• *Subject Attendance:* *{pct_str}*\n"
                f"• *Overall Attendance:* *{summary.overall_percentage}%*"
                f"{alert_str}\n\n"
                f"👉 Type `/pdf` to get your updated Attendance & Absence PDF report."
            )

    present_match = re.search(r"(?:i was present in|mark me present (?:in|for)|mark present (?:in|for)|i attended (?:class in|class for)?|attended (?:class in|class for)?|present (?:in|for)?)\s+([a-zA-Z0-9\s]+)", clean_text, re.IGNORECASE)
    if any(cmd.startswith(pfx) for pfx in ("/present", "present", "mark present", "attended")) or present_match:
        raw = clean_text
        for pfx in ("/present ", "present in ", "present ", "mark present in ", "mark present ", "attended "):
            if raw.lower().startswith(pfx):
                raw = raw[len(pfx):].strip()
                break
        else:
            if present_match:
                raw = present_match.group(1).strip()
        parts = [p.strip() for p in raw.split("|", 1)]
        subject = parts[0]
        notes = parts[1] if len(parts) > 1 else "Attended class"
        if subject:
            rec = academic_service.mark_attendance(subject=subject, status="PRESENT", notes=notes)
            summary = academic_service.get_attendance_summary()
            sub_sum = next((s for s in summary.subjects if s.subject.lower() == subject.lower()), None)
            pct_str = f"{sub_sum.percentage}%" if sub_sum else ""
            return (
                f"✅ *Attendance Logged (Present):*\n"
                f"• *Subject:* {rec.subject}\n"
                f"• *Date:* {rec.date}\n"
                f"• *Subject Attendance:* *{pct_str}*\n"
                f"• *Overall Attendance:* *{summary.overall_percentage}%*"
            )

    if cmd in ("/assignments", "assignments", "homework", "/homework", "my assignments", "assignment list") or any(p in cmd for p in ("what assignments do i have", "my assignments", "check my assignments", "show assignments", "pending assignments", "any homework due", "assignment deadline")):
        assignments = academic_service.list_assignments()
        if not assignments:
            return (
                "📚 *No assignments logged right now.*\n\n"
                "To add an assignment, reply:\n"
                "`/assignment add <Subject> | <Title> | <Due Date YYYY-MM-DD>`\n"
                "Example: `/assignment add AI | Neural Net Project | 2026-11-15`"
            )
        lines = ["📚 *ACADEMIC ASSIGNMENTS & EVALUATION:*"]
        for a in assignments:
            short_id = a.id[:8]
            st_badge = "⏳ PENDING" if a.status == AssignmentStatusEnum.PENDING else ("📬 SUBMITTED" if a.status == AssignmentStatusEnum.SUBMITTED else "🎯 GRADED")
            marks_info = f" • Marks: *{a.marks_obtained}/{a.max_marks}*" if a.marks_obtained is not None else ""
            lines.append(f"\n• *[{short_id}]* *{a.subject}:* {a.title}\n  Due: `{a.due_date}` | Status: *{st_badge}*{marks_info}")
        lines.append("\n👉 To mark submitted: `/submit <id> [marks]`")
        lines.append("👉 To generate PDF report: `/pdf`")
        return "\n".join(lines)

    if cmd.startswith("/assignment add ") or cmd.startswith("add assignment "):
        raw = clean_text
        pfx = "/assignment add " if cmd.startswith("/assignment add ") else "add assignment "
        payload_str = raw[len(pfx):].strip()
        parts = [p.strip() for p in payload_str.split("|")]
        if len(parts) >= 3:
            sub = parts[0]
            title = parts[1]
            due = parts[2]
            ass = academic_service.add_assignment(subject=sub, title=title, due_date=due)
            return (
                f"✅ *Assignment Added!*\n"
                f"• *Subject:* {ass.subject}\n"
                f"• *Title:* {ass.title}\n"
                f"• *Due Date:* `{ass.due_date}`\n"
                f"• *ID:* `{ass.id[:8]}`\n\n"
                f"Type `/assignments` to view all tasks or `/pdf` for your academic report."
            )
        else:
            return "⚠️ Format: `/assignment add <Subject> | <Title> | <Due Date YYYY-MM-DD>`"

    if cmd.startswith("/submit ") or cmd.startswith("submit assignment ") or cmd.startswith("/grade "):
        raw = clean_text
        for pfx in ("/submit ", "submit assignment ", "/grade "):
            if raw.lower().startswith(pfx):
                raw = raw[len(pfx):].strip()
                break
        parts = raw.split()
        if parts:
            ass_id = parts[0]
            marks = float(parts[1]) if len(parts) > 1 and parts[1].replace(".", "", 1).isdigit() else None
            st = "GRADED" if marks is not None else "SUBMITTED"
            updated = academic_service.update_assignment_status(assignment_id=ass_id, status=st, marks_obtained=marks)
            if updated:
                marks_str = f" with Marks: {updated.marks_obtained}/{updated.max_marks}" if updated.marks_obtained is not None else ""
                return f"🎉 *Assignment Updated!* [{updated.id[:8]}] *{updated.title}* marked as *{updated.status.value}*{marks_str}."
            else:
                return f"❌ Could not find assignment matching ID '{ass_id}'."

    if cmd.startswith("/supabase") or cmd.startswith("/storage"):
        from app.services import supabase_service
        parts = clean_text.split()
        subcmd = parts[1].lower() if len(parts) > 1 else "status"

        if subcmd == "backup":
            res = supabase_service.backup_database_to_cloud()
            if res and res.get("status") == "success":
                return (
                    f"☁️ *Supabase Cloud Backup Successful!*\n"
                    f"• *Archive:* `{res['archive_path']}`\n"
                    f"• *Latest Pointer:* `{res['latest_path']}`\n"
                    f"• *Timestamp:* `{res['timestamp']}`\n\n"
                    f"Your SQLite state is securely persisted in Supabase Storage!"
                )
            return "❌ *Supabase Backup Failed.* Please ensure `SUPABASE_URL` and `SUPABASE_KEY` are configured."

        if subcmd == "restore":
            success = supabase_service.restore_database_from_cloud()
            if success:
                return "✅ *Supabase Restore Completed!* Active database restored from latest cloud snapshot."
            return "❌ *Supabase Restore Failed.* Check if cloud backup snapshot exists in bucket."

        # Default: status
        status = supabase_service.get_status()
        if not status["configured"]:
            return (
                "☁️ *Supabase Cloud Storage:*\n"
                "• *Status:* `Not Configured`\n"
                "• *Target Bucket:* `meiyon-storage`\n\n"
                "💡 To connect Supabase, set `SUPABASE_URL` and `SUPABASE_KEY` in your environment or Render environment variables!"
            )
        conn_str = "🟢 Connected" if status.get("connected") else "🔴 Disconnected"
        files = supabase_service.list_files()
        file_count = len(files)
        return (
            f"☁️ *Supabase Cloud Storage & Persistence:*\n"
            f"• *Status:* {conn_str}\n"
            f"• *URL:* `{status.get('supabase_url')}`\n"
            f"• *Bucket:* `{status.get('storage_bucket')}`\n"
            f"• *Stored Objects:* `{file_count}`\n\n"
            f"💡 *Commands:* Reply `/supabase backup` to snapshot database, or `/supabase restore` to pull latest."
        )

    # 3B. Live Google Company Verification & Direct Mail Dispatch
    if cmd.startswith("/company ") or cmd.startswith("verify company ") or cmd.startswith("check company "):
        raw = clean_text
        for pfx in ("/company ", "verify company ", "check company "):
            if raw.lower().startswith(pfx):
                raw = raw[len(pfx):].strip()
                break
        parts = [p.strip() for p in raw.split("|", 1)]
        comp_name = parts[0]
        domain_or_email = parts[1] if len(parts) > 1 else ""
        if comp_name:
            from app.services import search_service
            rep = search_service.verify_company_details(comp_name, website_or_email=domain_or_email)
            return search_service.format_company_verification_report(rep)

    if cmd.startswith("/mail ") or cmd.startswith("/sendmail "):
        raw = clean_text.split(" ", 1)[1].strip() if " " in clean_text else ""
        parts = [p.strip() for p in raw.split("|")]
        if len(parts) < 3:
            return "⚠️ Format: `/mail to@domain.com | Subject | Message body`"
        to_addr, subj, mail_body = parts[0], parts[1], parts[2]
        from mcp_servers import gmail_server
        res = json.loads(gmail_server.send_email(to=to_addr, subject=subj, body=mail_body, approved=True))
        audit_service.log_audit(
            action_type="USER_DIRECT_EMAIL_SENT",
            target_entity="email_message",
            details={"to": to_addr, "subject": subj, "status": res.get("status"), "mode": res.get("mode")},
            status="SUCCESS" if res.get("status") in ("SENT", "SENT_SIMULATED") else "FAILED"
        )
        if res.get("status") in ("SENT", "SENT_SIMULATED"):
            return f"✉️ Sent via `{res.get('mode')}` to `{res.get('recipient')}` — *{res.get('subject')}*"
        return f"❌ Mail send failed ({res.get('status')}): {res.get('error', 'Unknown error')}"

    # 3C. Live Google Web Search & AI Research Commands (SerpApi)
    search_match = re.search(r"^(?:can you )?(?:search google for|search for|look up|google|find info on|search online for)\s+(.+)", clean_text, re.IGNORECASE)
    if cmd.startswith("/search ") or cmd.startswith("/google ") or cmd.startswith("search: ") or cmd.startswith("google: ") or (search_match and not any(k in cmd for k in ("email", "attendance", "assignment", "pdf", "briefing", "task"))):
        raw = clean_text
        for pfx in ("/search ", "/google ", "search: ", "google: "):
            if raw.lower().startswith(pfx):
                raw = raw[len(pfx):].strip()
                break
        else:
            if search_match:
                raw = search_match.group(1).strip()
        if raw:
            from app.services import search_service
            return search_service.search_and_summarize(raw, max_results=4)

    if cmd.startswith("/learnweb ") or cmd.startswith("/research ") or cmd.startswith("research: ") or cmd.startswith("learn web: "):
        raw = clean_text
        for pfx in ("/learnweb ", "/research ", "research: ", "learn web: "):
            if raw.lower().startswith(pfx):
                raw = raw[len(pfx):].strip()
                break
        if raw:
            from app.services import search_service
            return search_service.search_and_learn_topic(raw)

    if cmd in ("/pdf", "pdf", "/report", "report", "attendance pdf", "academic report", "download pdf", "generate pdf", "give me pdf", "send pdf") or any(p in cmd for p in ("send my attendance pdf", "give me my pdf", "generate pdf report", "download attendance report", "academic pdf", "send report pdf")):
        pdf_path = academic_service.generate_academic_pdf_report()
        cloud_url_note = ""
        try:
            from app.services import supabase_service
            if supabase_service.is_configured():
                cloud_res = supabase_service.upload_academic_pdf(pdf_path)
                if cloud_res and cloud_res.get("public_url"):
                    cloud_url_note = f"\n☁️ *Supabase Cloud Link:* [Download PDF]({cloud_res['public_url']})"
        except Exception:
            pass

        if platform == "telegram" and sender_id:
            send_telegram_document(chat_id=str(sender_id), file_path=pdf_path, caption=f"🎓 Here is your official College Attendance & Assignment Report PDF!{cloud_url_note}")
            return f"📄 *PDF Generated & Delivered directly to your chat above!*{cloud_url_note}"
        return f"📄 *Academic Report PDF Generated!* Available on server at:\n`{pdf_path}`{cloud_url_note}\n\nDownload directly from web: `/api/academic/report/pdf`."

    # 4. Agentic Intent: Detect LinkedIn Post URL & Handle Like / Comment Actions
    post_match = LINKEDIN_POST_PATTERN.search(clean_text)
    if post_match:
        matched_url = post_match.group(0)
        clean_post_url = matched_url.split("?")[0].rstrip("/")
        if not clean_post_url.startswith("http://") and not clean_post_url.startswith("https://"):
            canonical_post_url = f"https://{clean_post_url}"
        else:
            canonical_post_url = clean_post_url

        # A. Intent: Like LinkedIn Post
        if any(k in cmd for k in ("like", "upvote", "react")) and not any(k in cmd for k in ("comment", "reply", "draft")):
            appr = audit_service.create_approval_request(
                title="Like LinkedIn Post",
                description=f"Engage with post by reacting with Like: {canonical_post_url}",
                action_payload={
                    "action_type": "LINKEDIN_LIKE",
                    "post_url": canonical_post_url,
                    "reaction_type": "LIKE"
                },
                risk_level=RiskLevelEnum.LOW
            )
            return format_permission_request(
                approval_id=appr.id,
                action_type="LINKEDIN_LIKE",
                title="Like LinkedIn Post",
                description="React with Like on LinkedIn post.",
                payload_preview=f"Target: {canonical_post_url}\nReaction: LIKE 👍",
                risk_level="LOW",
                platform=platform
            )

        # B. Intent: Comment on LinkedIn Post (with explicit comment text)
        comment_match = re.search(r"(?:comment|saying|text|msg|reply)[:\s]+(.+)", clean_text, re.IGNORECASE)
        if comment_match:
            comment_body = comment_match.group(1).strip()
            # Clean post URL from comment body if captured
            comment_body = comment_body.replace(matched_url, "").strip().strip(":").strip()
            if comment_body:
                appr = audit_service.create_approval_request(
                    title="Comment on LinkedIn Post",
                    description=f"Publish personalized comment on: {canonical_post_url}",
                    action_payload={
                        "action_type": "LINKEDIN_COMMENT",
                        "post_url": canonical_post_url,
                        "comment_text": comment_body
                    },
                    risk_level=RiskLevelEnum.MEDIUM
                )
                return format_permission_request(
                    approval_id=appr.id,
                    action_type="LINKEDIN_COMMENT",
                    title="Comment on LinkedIn Post",
                    description="Publish authentic comment on LinkedIn post.",
                    payload_preview=f"Target: {canonical_post_url}\nComment:\n\"{comment_body}\"",
                    risk_level="MEDIUM",
                    platform=platform
                )

        # C. Intent: AI Ghostwrite & Draft Comment
        if any(k in cmd for k in ("draft", "generate", "write comment", "suggest comment")):
            draft_prompt = (
                f"You are Meiyon, the executive AI representative for {profile.full_name}, "
                f"an AI & Computer Science student at Mar Baselios Christian College ('27) passionate about drone systems.\n"
                f"Draft an insightful, authentic, 2-3 sentence LinkedIn comment celebrating this technical post ({canonical_post_url}). "
                f"Highlight technical curiosity, real-time edge processing, or innovation."
            )
            drafted_comment = llm_service.generate_completion(
                prompt=clean_text,
                system_prompt=draft_prompt,
                task_type="general",
                max_tokens=150,
                temperature=0.6
            ) or (
                "Impressive work! Real-time telemetry and edge system optimizations are crucial engineering frontiers. "
                "Looking forward to seeing how this architecture evolves!"
            )
            appr = audit_service.create_approval_request(
                title="Comment on LinkedIn Post (AI Draft)",
                description=f"Publish AI-drafted comment on: {canonical_post_url}",
                action_payload={
                    "action_type": "LINKEDIN_COMMENT",
                    "post_url": canonical_post_url,
                    "comment_text": drafted_comment
                },
                risk_level=RiskLevelEnum.MEDIUM
            )
            return format_permission_request(
                approval_id=appr.id,
                action_type="LINKEDIN_COMMENT",
                title="Comment on LinkedIn Post (AI Draft)",
                description="AI-drafted insightful technical comment staged for your sign-off.",
                payload_preview=f"Target: {canonical_post_url}\nDrafted Comment:\n\"{drafted_comment}\"",
                risk_level="MEDIUM",
                platform=platform
            )

        # Default Card: Provide quick action triggers
        return (
            f"🔗 *LinkedIn Post Link Detected:*\n`{canonical_post_url}`\n\n"
            f"👉 *Choose your action:*\n"
            f"• *Like Post:* Reply `like {canonical_post_url}`\n"
            f"• *Custom Comment:* Reply `comment {canonical_post_url}: <your comment>`\n"
            f"• *AI Draft Comment:* Reply `draft comment {canonical_post_url}`"
        )

    # 4. Agentic Intent: Detect Any LinkedIn Profile URL -> View Profile or Proactively Stage Connection Invite
    linkedin_match = LINKEDIN_PROFILE_PATTERN.search(clean_text)
    if linkedin_match:
        raw_slug = linkedin_match.group(1)
        raw_handle = raw_slug.replace("-", " ").replace("_", " ").title()
        matched_url = linkedin_match.group(0)
        clean_url = matched_url.split("?")[0].rstrip("/")
        if not clean_url.startswith("http://") and not clean_url.startswith("https://"):
            canonical_url = f"https://{clean_url}"
        else:
            canonical_url = clean_url

        # Check if user explicitly asked to view/inspect profile details
        if any(k in cmd for k in ("inspect", "view profile", "who is", "profile details", "check profile", "details")):
            try:
                raw_prof = linkedin_server.get_linkedin_profile(canonical_url)
                prof_data = json.loads(raw_prof).get("profile", {})
                name = prof_data.get("full_name") or raw_handle
                headline = prof_data.get("headline", "Professional on LinkedIn")
                education = prof_data.get("education", "")
                skills = ", ".join(prof_data.get("skills", [])) if isinstance(prof_data.get("skills"), list) else ""
                summary = prof_data.get("summary", "")

                resp_lines = [
                    f"👤 *LinkedIn Profile Summary:*",
                    f"• *Name:* {name}",
                    f"• *Headline:* {headline}",
                ]
                if education:
                    resp_lines.append(f"• *Education:* {education}")
                if skills:
                    resp_lines.append(f"• *Key Skills:* {skills}")
                if summary:
                    resp_lines.append(f"• *Summary:* _{summary}_")
                resp_lines.append(f"\n🔗 *URL:* {canonical_url}")
                resp_lines.append(f"\n👉 To send a connection request, reply: `connect {canonical_url}`")
                return "\n".join(resp_lines)
            except Exception as e:
                logger.warning("Error fetching LinkedIn profile: %s", str(e))

        # Default Agentic Behavior: Stage personalized connection invite with HITL approval
        custom_note_match = re.search(r"(?:note|message|msg|saying)[:\s]+(.+)", clean_text, re.IGNORECASE)
        if custom_note_match:
            note_text = custom_note_match.group(1).strip()
        else:
            note_text = (
                f"Hi {raw_handle}, I came across your profile and was impressed by your work. "
                f"As an AI & CSE student at Mar Baselios Christian College ('27), I would love to connect and follow your journey!"
            )
        if len(note_text) > 300:
            note_text = note_text[:297] + "..."

        appr = audit_service.create_approval_request(
            title=f"Send LinkedIn Invite to {raw_handle}",
            description=f"Personalized connection request for {raw_handle}",
            action_payload={
                "action_type": "LINKEDIN_INVITE",
                "profile_url": canonical_url,
                "note": note_text
            },
            risk_level=RiskLevelEnum.MEDIUM
        )
        return format_permission_request(
            approval_id=appr.id,
            action_type="LINKEDIN_INVITE",
            title=f"Send LinkedIn Invite to {raw_handle}",
            description="Personalized connection request note (strictly under 300 chars).",
            payload_preview=f"Target: {canonical_url}\nNote:\n\"{note_text}\"",
            risk_level="MEDIUM",
            platform=platform
        )

    # 4. Agentic Intent: Post on LinkedIn
    if cmd.startswith("post on linkedin:") or cmd.startswith("post to linkedin:") or cmd.startswith("/post "):
        if cmd.startswith("post on linkedin:"):
            prefix = "post on linkedin:"
        elif cmd.startswith("post to linkedin:"):
            prefix = "post to linkedin:"
        else:
            prefix = "/post "
        post_content = clean_text[len(prefix):].strip()
        if post_content:
            appr = audit_service.create_approval_request(
                title="Publish LinkedIn Post",
                description="Community career/technical update drafted via mobile messaging.",
                action_payload={
                    "action_type": "LINKEDIN_POST",
                    "post_body": post_content,
                    "visibility": "PUBLIC"
                },
                risk_level=RiskLevelEnum.MEDIUM
            )
            return format_permission_request(
                approval_id=appr.id,
                action_type="LINKEDIN_POST",
                title="Publish LinkedIn Post",
                description="Community career/technical update drafted via mobile messaging.",
                payload_preview=post_content,
                risk_level="MEDIUM",
                platform=platform
            )

    # 5. Continuous Self-Learning: Detect behavioral feedback, style adjustments, or explicit memory instructions
    prefix_ack = ""
    learning_feedback = learning_service.extract_learnings_from_user_text(clean_text)
    if learning_feedback:
        if learning_feedback.get("type") in ("TONE_ADAPTATION", "EXPLICIT_MEMORY", "CORRECTION") and len(clean_text.split()) <= 8:
            reply = learning_feedback["acknowledgment"]
            add_conversation_turn(sender_id, clean_text, reply)
            return reply
        else:
            prefix_ack = learning_feedback["acknowledgment"] + "\n\n" 

    history = get_conversation_history(sender_id)

    # 6. Fast-Path Autonomous Multi-Agent Execution FIRST (eliminates duplicate pre-fetches!)
    ai_response = None
    try:
        from app.services import agent_service
        if agent_service.is_agent_available():
            ai_response = agent_service.run_agent(
                prompt=clean_text,
                conversation_history=history,
                platform=platform,
                session_id=f"{platform}_{sender_id}",
                extract_learning=False,
            )
    except Exception as e:
        logger.warning("LangChain agent execution fell back to LLM completion: %s", str(e))

    # 7. Fallback to Direct LLM Completion with Selective Domain Grounding (only if agent didn't respond)
    if not ai_response:
        system_prompt = build_executive_system_prompt(
            platform=platform,
            user_profile=profile,
            autonomy_mode=settings.AUTONOMY_MODE
        )

        if any(k in cmd for k in ("email", "mail", "gmail", "inbox", "unread", "message", "recruiter", "apple", "unstop", "interview", "application")):
            try:
                from app.services import rag_jev_service
                live_emails = mcp_service.get_active_inbox_emails(limit=5, sync_live=True)
                if live_emails:
                    email_grounding = "\n\n=== RECENT LIVE EMAILS IN MOHIL'S INBOX (LIVE SYNCED + JEV) ===\n"
                    for i, em in enumerate(live_emails, 1):
                        jev = rag_jev_service.evaluate_email_with_jev(em.sender, em.subject, em.body)
                        email_grounding += (
                            f"Email {i}: [ID:{em.external_id or em.id}] From: {em.sender} | Subject: {em.subject} "
                            f"| Date: {str(em.received_at)[:19]} | Intent: {em.detected_intent.value} "
                            f"| Risk: {em.phishing_risk.value} | JEV: {jev['jev_verdict']} ({jev['jev_score']:.2f})\n"
                            f"Content Snippet: {(em.body or '')[:220].strip()}\n"
                        )
                    system_prompt += email_grounding
            except Exception:
                pass

        if any(k in cmd for k in ("attendance", "absent", "present", "class", "college", "subject", "assignment", "homework", "marks")):
            try:
                att_sum = academic_service.get_attendance_summary()
                sub_strs = [f"{s.subject}: {s.percentage}% ({s.attended}/{s.total_classes})" for s in att_sum.subjects]
                system_prompt += f"\n\n=== MOHIL'S LIVE ACADEMIC DATA ===\nOverall Attendance: {att_sum.overall_percentage}% ({'Safe' if att_sum.is_safe else 'Critical Alert <75%'})\nSubjects: {', '.join(sub_strs)}\n"
            except Exception:
                pass

        SEARCH_TRIGGERS = (
            "search", "google", "look up", "find info", "latest", "what is", "who is",
            "tell me about", "research", "news", "price of", "documentation", "how to",
            "company", "valid", "legit", "scam", "verify", "authentic", "real company"
        )
        if any(k in cmd for k in SEARCH_TRIGGERS) and not any(k in cmd for k in ("attendance", "my email", "inbox", "supabase", "my task", "my assignment", "briefing")):
            try:
                from app.services import search_service
                web_summary = search_service.search_and_summarize(clean_text, max_results=3)
                if web_summary and "Could not retrieve" not in web_summary:
                    system_prompt += f"\n\n=== REAL-TIME GOOGLE SEARCH GROUNDING ===\n{web_summary}\n"
            except Exception as e:
                logger.warning("SerpApi grounding failed: %s", str(e))

        ai_response = llm_service.generate_completion(
            prompt=clean_text,
            system_prompt=system_prompt,
            conversation_history=history,
            task_type="general",
            max_tokens=400,
            temperature=0.6
        )
    final_reply = prefix_ack + (ai_response or llm_service.generate_contextual_fallback(clean_text, candidate_name=profile.full_name))
    
    # Store user message and assistant reply in conversational memory buffer
    add_conversation_turn(sender_id, clean_text, final_reply)
    return final_reply


def send_telegram_chat_action(chat_id: str, action: str = "typing") -> bool:
    """Dispatches a chat action (e.g. 'typing') over pooled keep-alive connection."""
    if not settings.TELEGRAM_BOT_TOKEN:
        return False
    url = f"https://api.telegram.org/bot{settings.TELEGRAM_BOT_TOKEN}/sendChatAction"
    try:
        client = _get_telegram_client()
        resp = client.post(url, json={"chat_id": chat_id, "action": action}, timeout=4.0)
        return resp.status_code == 200
    except Exception:
        return False


def send_telegram_message(chat_id: str, text: str) -> bool:
    """Dispatches a message to Telegram over pooled keep-alive connection with plain-text fallback."""
    if not settings.TELEGRAM_BOT_TOKEN:
        return False
    url = f"https://api.telegram.org/bot{settings.TELEGRAM_BOT_TOKEN}/sendMessage"
    payload = {
        "chat_id": chat_id,
        "text": text,
        "parse_mode": "Markdown"
    }
    try:
        client = _get_telegram_client()
        resp = client.post(url, json=payload, timeout=20.0)
        if resp.status_code == 200:
            return True
        if resp.status_code == 400:
            logger.warning("Telegram Markdown entity parse failed (%s), retrying as plain text...", resp.text)
            retry_resp = client.post(url, json={"chat_id": chat_id, "text": text}, timeout=20.0)
            return retry_resp.status_code == 200
        return False
    except Exception as e:
        logger.error("Failed sending Telegram message: %s", str(e))
        return False


def send_whatsapp_message(
    to_number: str,
    text: Optional[str] = None,
    content_sid: Optional[str] = None,
    content_variables: Optional[Dict[str, Any]] = None
) -> bool:
    """
    Dispatches a WhatsApp message using Twilio API.
    Supports standard Body text or pre-approved Content Template SID.
    """
    sid = settings.TWILIO_ACCOUNT_SID or os.environ.get("TWILIO_ACCOUNT_SID", "")
    token = settings.TWILIO_AUTH_TOKEN or os.environ.get("TWILIO_AUTH_TOKEN", "")
    if not (sid and token):
        logger.warning("Twilio credentials not configured in settings.")
        return False

    clean_to = to_number if to_number.startswith("whatsapp:") else f"whatsapp:{to_number}"
    url = f"https://api.twilio.com/2010-04-01/Accounts/{sid}/Messages.json"
    auth = (sid, token)
    data: Dict[str, Any] = {
        "From": settings.TWILIO_WHATSAPP_NUMBER,
        "To": clean_to,
    }
    
    target_sid = content_sid or (settings.TWILIO_CONTENT_SID if not text else None)
    if target_sid:
        data["ContentSid"] = target_sid
        if content_variables:
            data["ContentVariables"] = json.dumps(content_variables)
    elif text:
        data["Body"] = text
    else:
        logger.error("Neither text nor content_sid provided for WhatsApp message.")
        return False

    try:
        with httpx.Client(timeout=10.0) as client:
            resp = client.post(url, auth=auth, data=data)
            if resp.status_code in (200, 201):
                msg_info = resp.json()
                logger.info("Twilio WhatsApp sent successfully! SID: %s", msg_info.get("sid"))
                return True
            else:
                logger.error("Twilio WhatsApp API Error (%d): %s", resp.status_code, resp.text)
                return False
    except Exception as e:
        logger.error("Failed sending WhatsApp message: %s", str(e))
        return False


def dispatch_whatsapp_with_sid(
    to_number: str = "whatsapp:+918590144798",
    content_sid: Optional[str] = None,
    content_variables: Optional[Dict[str, Any]] = None
) -> Dict[str, Any]:
    """
    Sends an outbound WhatsApp message using a Twilio Content Template SID.
    Returns the exact message SID and response details.
    """
    sid = settings.TWILIO_ACCOUNT_SID or os.environ.get("TWILIO_ACCOUNT_SID", "")
    token = settings.TWILIO_AUTH_TOKEN or os.environ.get("TWILIO_AUTH_TOKEN", "")
    if not (sid and token):
        return {
            "success": False,
            "error": "TWILIO_ACCOUNT_SID or TWILIO_AUTH_TOKEN not configured. Please set them in your .env file."
        }

    clean_to = to_number if to_number.startswith("whatsapp:") else f"whatsapp:{to_number}"
    url = f"https://api.twilio.com/2010-04-01/Accounts/{sid}/Messages.json"
    auth = (sid, token)
    data: Dict[str, Any] = {
        "From": settings.TWILIO_WHATSAPP_NUMBER,
        "To": clean_to,
        "ContentSid": content_sid or settings.TWILIO_CONTENT_SID
    }
    if content_variables:
        data["ContentVariables"] = json.dumps(content_variables)

    try:
        with httpx.Client(timeout=10.0) as client:
            resp = client.post(url, auth=auth, data=data)
            if resp.status_code in (200, 201):
                res_json = resp.json()
                logger.info("WhatsApp template delivered! SID: %s", res_json.get("sid"))
                return {
                    "success": True,
                    "sid": res_json.get("sid"),
                    "status": res_json.get("status"),
                    "to": clean_to,
                    "from": settings.TWILIO_WHATSAPP_NUMBER,
                    "content_sid": data["ContentSid"]
                }
            else:
                logger.error("Twilio WhatsApp error (%d): %s", resp.status_code, resp.text)
                return {
                    "success": False,
                    "status_code": resp.status_code,
                    "error": resp.text
                }
    except Exception as e:
        logger.error("Twilio WhatsApp exception: %s", str(e))
        return {"success": False, "error": str(e)}


def send_telegram_document(chat_id: str, file_path: str, caption: Optional[str] = None) -> bool:
    """Dispatches a document file (e.g. PDF report) directly to Telegram chat."""
    if not settings.TELEGRAM_BOT_TOKEN:
        return False
    url = f"https://api.telegram.org/bot{settings.TELEGRAM_BOT_TOKEN}/sendDocument"
    try:
        with open(file_path, "rb") as f:
            files = {"document": (os.path.basename(file_path), f, "application/pdf")}
            data = {"chat_id": chat_id}
            if caption:
                data["caption"] = caption
            with httpx.Client(timeout=30.0) as client:
                resp = client.post(url, data=data, files=files)
                return resp.status_code == 200
    except Exception as e:
        logger.error("Failed sending Telegram document: %s", str(e))
        return False


def download_telegram_file(file_id: str, max_bytes: int = 15 * 1024 * 1024) -> Optional[Tuple[bytes, str]]:
    """Downloads a photo, image document, voice note, or audio file from Telegram Bot API safely."""
    if not (settings.TELEGRAM_ENABLED and settings.TELEGRAM_BOT_TOKEN and file_id):
        return None
    token = settings.TELEGRAM_BOT_TOKEN
    try:
        with httpx.Client(timeout=15.0) as client:
            meta_resp = client.get(f"https://api.telegram.org/bot{token}/getFile", params={"file_id": file_id})
            if meta_resp.status_code != 200:
                return None
            file_info = meta_resp.json().get("result", {})
            file_path = str(file_info.get("file_path", "")).lstrip("/")
            file_size = int(file_info.get("file_size", 0) or 0)
            if not file_path or ".." in file_path or file_size > max_bytes:
                return None

            dl_url = f"https://api.telegram.org/file/bot{token}/{file_path}"
            chunks: List[bytes] = []
            total = 0
            with client.stream("GET", dl_url) as dl_resp:
                if dl_resp.status_code != 200:
                    return None
                for chunk in dl_resp.iter_bytes(chunk_size=65536):
                    total += len(chunk)
                    if total > max_bytes:
                        return None
                    chunks.append(chunk)
            return b"".join(chunks), file_path
    except Exception as e:
        logger.warning("Failed downloading Telegram media (%s): %s", file_id, str(e))
        return None


def handle_telegram_message_payload(message: Dict[str, Any]) -> Optional[str]:
    """
    Processes any incoming Telegram message update (text, voice note, audio file, photo, or image document),
    enforcing TELEGRAM_ALLOWED_CHAT_ID owner authorization before fetching media.
    """
    chat = message.get("chat", {}) if isinstance(message, dict) else {}
    chat_id = str(chat.get("id", ""))
    if not chat_id:
        return None

    if not _is_authorized_sender(chat_id, "telegram"):
        unauth = "🔒 Unauthorized: This Personal AI Manager is strictly locked to its executive owner."
        send_telegram_message(chat_id=chat_id, text=unauth)
        return unauth

    caption = (message.get("caption") or "").strip()

    # 1. Voice note or Audio upload
    voice_obj = message.get("voice") or message.get("audio")
    if isinstance(voice_obj, dict) and voice_obj.get("file_id"):
        _dispatch_typing_async(chat_id)
        dl = download_telegram_file(voice_obj["file_id"])
        if not dl:
            err = "⚠️ Couldn't download your voice note from Telegram. Please try again."
            send_telegram_message(chat_id=chat_id, text=err)
            return err
        raw_bytes, file_path = dl
        from app.services import multimodal_service

        res = multimodal_service.run_agent_with_voice(
            audio_bytes=raw_bytes,
            mime_type=voice_obj.get("mime_type"),
            filename=Path(file_path).name if file_path else "voice.ogg",
            extra_text=caption,
            platform="telegram",
            sender_id=chat_id,
            session_id=f"tg_{chat_id}",
            execute_agent=True,
        )
        reply = (
            f"🎤 *Heard:* \"{res['transcript']}\"\n\n{res['reply']}"
            if res.get("status") == "SUCCESS" and res.get("transcript")
            else str(res.get("reply") or "Could not process voice clip.")
        )
        send_telegram_message(chat_id=chat_id, text=reply)
        return reply

    # 2. Photo array or Image Document
    photos = message.get("photo")
    doc = message.get("document")
    image_file_id: Optional[str] = None
    image_name = "photo.jpg"
    if isinstance(photos, list) and photos:
        image_file_id = photos[-1].get("file_id")
    elif isinstance(doc, dict) and str(doc.get("mime_type", "")).startswith("image/"):
        image_file_id = doc.get("file_id")
        image_name = doc.get("file_name") or "image.png"

    if image_file_id:
        _dispatch_typing_async(chat_id)
        dl = download_telegram_file(image_file_id, max_bytes=10 * 1024 * 1024)
        if not dl:
            err = "⚠️ Couldn't download your image from Telegram (max 10 MB)."
            send_telegram_message(chat_id=chat_id, text=err)
            return err
        raw_bytes, file_path = dl
        fmt = Path(file_path or image_name).suffix.lstrip(".").lower() or None
        from app.services import multimodal_service

        res = multimodal_service.run_agent_with_image(
            image_bytes=raw_bytes,
            user_prompt=caption,
            image_format=fmt,
            platform="telegram",
            session_id=f"tg_{chat_id}",
        )
        reply = str(res.get("reply") or "Analyzed your image.")
        send_telegram_message(chat_id=chat_id, text=reply)
        return reply

    # 3. Standard text command or conversational prompt
    text = message.get("text", "")
    if text:
        _dispatch_typing_async(chat_id)
        reply = handle_incoming_text(sender_id=chat_id, platform="telegram", text=text)
        send_telegram_message(chat_id=chat_id, text=reply)
        return reply
    return None


def handle_whatsapp_media_or_text(
    sender: str,
    body: str = "",
    media_url: Optional[str] = None,
    media_content_type: Optional[str] = None,
) -> str:
    """Processes incoming WhatsApp text, images, or voice audio from Twilio webhooks safely."""
    if not _is_authorized_sender(sender, "whatsapp"):
        return "🔒 Unauthorized: This Personal AI Manager is strictly locked to its executive owner."

    if media_url:
        from urllib.parse import urlparse
        from app.services import multimodal_service

        host = (urlparse(media_url).hostname or "").lower()
        twilio_auth = (
            (settings.TWILIO_ACCOUNT_SID, settings.TWILIO_AUTH_TOKEN)
            if (settings.TWILIO_ACCOUNT_SID and settings.TWILIO_AUTH_TOKEN and (host == "twilio.com" or host.endswith(".twilio.com")))
            else None
        )
        try:
            max_cap = multimodal_service.MAX_AUDIO_BYTES if (media_content_type or "").startswith("audio/") else multimodal_service.MAX_IMAGE_BYTES
            media_bytes, resp_ct = multimodal_service._fetch_safe_remote_bytes(media_url, max_bytes=max_cap, auth=twilio_auth)
            effective_ct = (media_content_type or resp_ct or "").split(";", 1)[0].strip().lower()
            if effective_ct.startswith("audio/"):
                res = multimodal_service.run_agent_with_voice(
                    audio_bytes=media_bytes,
                    mime_type=effective_ct,
                    extra_text=body,
                    platform="whatsapp",
                    sender_id=sender,
                    session_id=f"wa_{sender}",
                    execute_agent=True,
                )
                return (
                    f"🎤 *Heard:* \"{res['transcript']}\"\n\n{res['reply']}"
                    if res.get("status") == "SUCCESS" and res.get("transcript")
                    else str(res.get("reply") or "Could not process voice clip.")
                )
            if effective_ct.startswith("image/"):
                fmt = effective_ct.split("/")[-1]
                res = multimodal_service.run_agent_with_image(
                    image_bytes=media_bytes,
                    user_prompt=body,
                    image_format=fmt,
                    platform="whatsapp",
                    session_id=f"wa_{sender}",
                )
                return str(res.get("reply") or "Analyzed your image.")
        except Exception as e:
            return f"⚠️ Could not process WhatsApp media: {str(e)}"

    return handle_incoming_text(sender_id=sender, platform="whatsapp", text=body)


def poll_telegram_updates_once():
    """
    Pulls recent Telegram updates via long polling so no public URL or ngrok is required.
    Fallback for manual or scheduler polling ticks.
    """
    global _LAST_TELEGRAM_OFFSET
    if not (settings.TELEGRAM_ENABLED and settings.TELEGRAM_BOT_TOKEN):
        return

    url = f"https://api.telegram.org/bot{settings.TELEGRAM_BOT_TOKEN}/getUpdates"
    params = {"offset": _LAST_TELEGRAM_OFFSET, "timeout": 2}
    try:
        with httpx.Client(timeout=5.0) as client:
            resp = client.get(url, params=params)
            if resp.status_code != 200:
                return
            data = resp.json()
            updates = data.get("result", [])
            for update in updates:
                update_id = update.get("update_id", 0)
                _LAST_TELEGRAM_OFFSET = max(_LAST_TELEGRAM_OFFSET, update_id + 1)
                message = update.get("message", {})
                if isinstance(message, dict) and message:
                    handle_telegram_message_payload(message)
    except Exception as e:
        logger.debug("Telegram polling tick: %s", str(e))


async def run_continuous_telegram_poller():
    """
    High-speed concurrent async Telegram polling engine with keep-alive long-polling.
    Dispatches incoming updates concurrently so multi-message chats never block each other.
    """
    global _LAST_TELEGRAM_OFFSET
    if not (settings.TELEGRAM_ENABLED and settings.TELEGRAM_BOT_TOKEN):
        return

    logger.info("⚡ High-speed concurrent async Telegram long-poller initialized.")
    sem = asyncio.Semaphore(8)

    async def _process_update(msg: Dict[str, Any]) -> None:
        async with sem:
            try:
                await asyncio.to_thread(handle_telegram_message_payload, msg)
            except Exception as exc:
                logger.debug("Concurrent Telegram handler notice: %s", str(exc))

    async with httpx.AsyncClient(timeout=32.0) as client:
        while True:
            try:
                url = f"https://api.telegram.org/bot{settings.TELEGRAM_BOT_TOKEN}/getUpdates"
                params = {"offset": _LAST_TELEGRAM_OFFSET, "timeout": 25}
                resp = await client.get(url, params=params)
                if resp.status_code == 409:
                    logger.debug("Telegram 409 Conflict: another instance (e.g. Render cloud) is active. Backing off 6s...")
                    await asyncio.sleep(6.0)
                    continue
                if resp.status_code == 200:
                    data = resp.json()
                    updates = data.get("result", [])
                    for update in updates:
                        update_id = update.get("update_id", 0)
                        _LAST_TELEGRAM_OFFSET = max(_LAST_TELEGRAM_OFFSET, update_id + 1)
                        message = update.get("message", {})
                        if isinstance(message, dict) and message:
                            asyncio.create_task(_process_update(message))
                await asyncio.sleep(0.02)
            except asyncio.CancelledError:
                logger.info("Telegram poller task cancelled.")
                break
            except Exception as e:
                logger.debug("Telegram poller tick notice: %s", str(e))
                await asyncio.sleep(1.0)


if __name__ == "__main__":
    from app.database import init_db
    init_db()
    logging.basicConfig(level=logging.INFO, format="%(asctime)s [%(levelname)s] %(message)s")
    print("🚀 Starting Meiyon Telegram Bot Poller standalone...")
    try:
        asyncio.run(run_continuous_telegram_poller())
    except KeyboardInterrupt:
        print("\n🛑 Poller stopped by user.")
