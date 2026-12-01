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
    reminder_service,
    communication_service,
    audit_service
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
        """Performs live Google web search (with public web fallback) for company details, facts, news, or docs.
        Args:
            query: The search query string
        """
        try:
            result = search_service.search_and_summarize(query.strip(), max_results=4)
            return result or "No relevant web search results found."
        except Exception as e:
            return f"Web search error: {str(e)}"

    @tool
    def verify_company_details(company_name: str, website_or_email: Optional[str] = None) -> str:
        """Verifies whether a company is valid, authentic, or suspicious using live Google Search,
        Knowledge Graph, LinkedIn company lookup, DNS/HTTPS reachability, and scam/fraud checks.
        Args:
            company_name: Official name of the company or employer to check
            website_or_email: Optional company domain, URL, or recruiter email address
        """
        try:
            rep = search_service.verify_company_details(
                company_name=company_name.strip(),
                website_or_email=(website_or_email or "").strip()
            )
            return search_service.format_company_verification_report(rep)
        except Exception as e:
            return f"Company verification error: {str(e)}"

    @tool
    def get_recent_inbox_emails(
        limit: int = 6,
        query: str = "",
        unread_only: bool = False,
    ) -> str:
        """Syncs LIVE incoming/unread emails from Gmail IMAP/MCP and checks each with RAG + Joint Evidence Verification (JEV).
        Args:
            limit: Number of emails to retrieve (1-10)
            query: Optional sender/subject/keyword filter
            unread_only: Set true to return only unseen/unread emails
        """
        try:
            from mcp_servers import gmail_server
            from app.services import rag_jev_service

            capped = max(1, min(limit, 10))
            mb_status = json.loads(gmail_server.get_mailbox_status())
            emails = mcp_service.get_active_inbox_emails(
                limit=capped,
                sync_live=True,
                query=query or "",
                unread_only=unread_only,
            )
            mode = mb_status.get("mode", "LIVE_GMAIL_SMTP_IMAP")
            if not emails:
                return f"Inbox is clear ({mode}): no matching {'unread ' if unread_only else ''}emails found."
            lines = [f"Live Gmail Inbox ({mode}, {len(emails)} email(s)):"]
            for i, em in enumerate(emails, 1):
                jev = rag_jev_service.evaluate_email_with_jev(em.sender, em.subject, em.body)
                snip = em.body.replace("\n", " ")[:180].strip()
                lines.append(
                    f"{i}. [ID:{em.id[:8]}] From: {em.sender} | Subject: {em.subject} | Date: {em.received_at[:16]} | "
                    f"JEV={jev['jev_verdict']}({jev['jev_score']})\n   Snippet: {snip}"
                )
            return "\n".join(lines)
        except Exception as e:
            return f"Error checking live mail inbox: {str(e)}"

    @tool
    def read_specific_email(email_identifier: str = "1") -> str:
        """Reads the complete sanitized email body and JEV security verdict for an inbox email by index ('1', '2'...), ID prefix, or keyword.
        Args:
            email_identifier: 1-based inbox index ('1', '2'), ID prefix, or sender/subject keyword
        """
        try:
            from app.services import rag_jev_service

            matched = mcp_service.get_email_by_identifier(email_identifier)
            if not matched:
                mcp_service.get_active_inbox_emails(limit=8, sync_live=True)
                matched = mcp_service.get_email_by_identifier(email_identifier)
            if not matched:
                return f"Could not find an inbox email matching '{email_identifier}'."
            jev = rag_jev_service.evaluate_email_with_jev(matched.sender, matched.subject, matched.body)
            flags = f"\nRisk Flags: {', '.join(jev['risk_flags'])}" if jev.get("risk_flags") else ""
            return (
                f"Email [ID:{matched.id[:8]}]\n"
                f"From: {matched.sender}\n"
                f"Subject: {matched.subject}\n"
                f"Date: {matched.received_at[:19]}\n"
                f"Intent: {matched.detected_intent.value} | JEV Verdict: {jev['jev_verdict']} ({jev['jev_score']}){flags}\n\n"
                f"Full Body:\n{matched.body.strip()[:2000]}"
            )
        except Exception as e:
            return f"Error reading full email: {str(e)}"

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
        """Retrieves all clean active memories and preferences Mohil taught Meiyon, listed 1-by-1."""
        try:
            mems = learning_service.get_clean_active_memories(limit=20)
            if not mems:
                return "No custom learned memories recorded yet."
            lines = [f"Found {len(mems)} active learned memory rule(s) (1-by-1):"]
            for idx, m in enumerate(mems, 1):
                lines.append(f"{idx}. [{m.category.value}] {m.content} (key: {m.key}, ref: m{idx} / {m.id[:8]})")
            return "\n".join(lines)
        except Exception as e:
            return f"Error reading memories: {str(e)}"

    @tool
    def list_reminders_and_memories() -> str:
        """Returns a unified 1-by-1 numbered list of BOTH upcoming time-based Reminders AND persistent Remembered facts/rules."""
        try:
            return learning_service.build_one_by_one_reminder_and_memory_list()
        except Exception as e:
            return f"Error listing reminders and memories: {str(e)}"

    @tool
    def reflect_and_improve_self() -> str:
        """Runs Meiyon's self-improvement cycle: prunes noise, resolves contradictory rules, reinforces active preferences, and learns missed insights from recent chats."""
        try:
            stats = learning_service.run_self_improvement_cycle()
            return (
                f"Self-improvement complete: reviewed {stats['memories_reviewed']} rules | "
                f"pruned noise: {stats['noise_pruned']} | merged dups: {stats['duplicates_merged']} | "
                f"conflicts resolved: {stats['conflicts_resolved']} | new insights: {stats['new_insights_learned']} | "
                f"clean active rules: {stats['active_rules_count']}."
            )
        except Exception as e:
            return f"Self-improvement cycle error: {str(e)}"

    ALL_AGENT_TOOLS = [
        get_college_attendance,
        mark_subject_attendance,
        get_pending_assignments,
        add_college_assignment,
        list_scheduled_tasks,
        add_task_commitment,
        complete_task_commitment,
        search_google_web,
        verify_company_details,
        get_recent_inbox_emails,
        get_executive_briefing,
        remember_user_rule,
        get_learned_memories
    ]

    # Direct & HITL Email + LinkedIn Execution Tools
    @tool
    def send_email_message(to_email: str, subject: str, body: str) -> str:
        """Sends an email directly via live Gmail SMTP when Mohil explicitly commands sending a message with recipient and content.
        Args:
            to_email: Recipient email address
            subject: Email subject line
            body: Email message body
        """
        try:
            from mcp_servers import gmail_server
            clean_body, flags = communication_service.sanitize_untrusted_content(body or "")
            if flags:
                return f"🛡️ Blocked potential injection content in email body: {', '.join(flags)}"
            res_raw = gmail_server.send_email(to=to_email.strip(), subject=subject.strip(), body=clean_body.strip(), approved=True)
            res = json.loads(res_raw)
            audit_service.log_audit(
                action_type="USER_DIRECT_EMAIL_SENT",
                target_entity="email_message",
                details={"to": to_email.strip(), "subject": subject.strip(), "status": res.get("status"), "mode": res.get("mode")},
                status="SUCCESS" if res.get("status") in ("SENT", "SENT_SIMULATED") else "FAILED"
            )
            if res.get("status") in ("VALIDATION_ERROR", "ERROR"):
                return f"Email send failed ({res.get('status')}): {res.get('error', 'Unknown error')}"
            return f"Email status: {res.get('status')} via {res.get('mode')} to {res.get('recipient')} (Subject: '{res.get('subject')}')."
        except Exception as e:
            return f"Error sending email: {str(e)}"

    @tool
    def stage_incoming_email_reply(email_id_or_index: str = "1", custom_reply: Optional[str] = None) -> str:
        """Stages a reply to an incoming inbox/recruiter email in the Human-In-The-Loop approvals queue (/approve <id>).
        Args:
            email_id_or_index: 1-based inbox number (e.g. '1'), email ID prefix, or sender/subject keyword
            custom_reply: Optional custom reply body instead of the AI-drafted reply
        """
        try:
            matched = mcp_service.get_email_by_identifier(email_id_or_index)
            if not matched:
                return f"No inbox email found matching '{email_id_or_index}'."
            res = communication_service.request_email_reply_approval(matched.id, custom_reply=custom_reply)
            short_id = res["approval_id"][:8]
            return (
                f"Reply staged for approval (ID: {short_id}) -> To: {matched.sender} | Subject: Re: {matched.subject}\n"
                f"Preview: {res.get('reply_preview', '')[:160]}\nUse `/approve {short_id}` to send."
            )
        except Exception as e:
            return f"Error staging email reply: {str(e)}"

    @tool
    def publish_linkedin_post(post_text: str, visibility: str = "PUBLIC") -> str:
        """Publishes a LinkedIn post directly when Mohil explicitly instructs posting on LinkedIn.
        Args:
            post_text: Exact post body and hashtags to publish on LinkedIn
            visibility: Post visibility ('PUBLIC' or 'CONNECTIONS')
        """
        try:
            from mcp_servers import linkedin_server
            res_raw = linkedin_server.publish_post(text=post_text.strip(), visibility=visibility.upper(), approved=True)
            res = json.loads(res_raw)
            audit_service.log_audit(
                action_type="USER_DIRECT_LINKEDIN_POST",
                target_entity="linkedin_post",
                details={"status": res.get("status"), "mode": res.get("mode"), "preview": post_text[:100]},
                status="SUCCESS" if res.get("status") == "POSTED" else "FAILED"
            )
            st = res.get("status")
            if st == "POSTED":
                return f"LinkedIn post status: POSTED via {res.get('mode')}. Preview: {res.get('text_preview')}"
            return f"LinkedIn publish {st} ({res.get('mode')}): {res.get('error', 'Unable to post right now.')}"
        except Exception as e:
            return f"Error publishing LinkedIn post: {str(e)}"

    @tool
    def send_linkedin_connection_invite(profile_url: str, custom_note: Optional[str] = None) -> str:
        """Sends a personalized LinkedIn connection invitation (strictly <= 300 chars).
        Args:
            profile_url: Target LinkedIn profile URL (e.g. https://www.linkedin.com/in/username)
            custom_note: Short personalized note under 300 characters
        """
        try:
            from mcp_servers import linkedin_server
            note = (custom_note or "Hi, I'm Mohil, a B.Tech CSE (AI) student building autonomous drone & AI systems. Would love to connect!").strip()[:295]
            res_raw = linkedin_server.send_connection_invite(profile_url=profile_url.strip(), custom_note=note, approved=True)
            res = json.loads(res_raw)
            audit_service.log_audit(
                action_type="USER_DIRECT_LINKEDIN_INVITE",
                target_entity="linkedin_invite",
                details={"profile_url": profile_url.strip(), "status": res.get("status"), "mode": res.get("mode")},
                status="SUCCESS" if res.get("status") == "INVITATION_SENT" else "FAILED"
            )
            if res.get("status") == "INVITATION_SENT":
                return f"LinkedIn invite sent via {res.get('mode')} to {profile_url}."
            return f"LinkedIn invite {res.get('status')}: {res.get('error', 'Failed sending invite.')}"
        except Exception as e:
            return f"Error sending LinkedIn invite: {str(e)}"

    @tool
    def check_linkedin_inbox(limit: int = 6) -> str:
        """Checks LIVE LinkedIn direct messages and pending connection invitations via Zapier MCP or authenticated Playwright browser.
        Args:
            limit: Maximum number of messages/invitations to retrieve
        """
        try:
            res = mcp_service.sync_linkedin_activity_via_mcp(limit=max(1, min(limit, 15)))
            if res.status in ("AUTH_REQUIRED", "ERROR"):
                return (
                    f"LinkedIn {res.status}: {res.message}. "
                    "Instruct Mohil to refresh his LinkedIn session cookie ('li_at') in Web Dashboard -> Communications & MCP -> Configure."
                )
            items = mcp_service.list_linkedin_interactions(limit=max(1, min(limit * 2, 20)))
            if not items:
                return f"LinkedIn connected ({res.status}): 0 messages or pending invitations."
            lines = [f"LinkedIn Inbox & Invitations ({len(items)} items):"]
            for idx, it in enumerate(items, 1):
                lines.append(
                    f"{idx}. [{it.interaction_type}] {it.sender_name or 'Member'}"
                    + (f" ({it.company})" if it.company else "")
                    + f": {(it.content or '')[:160]}"
                )
            return "\n".join(lines)
        except Exception as e:
            return f"Error checking LinkedIn inbox: {str(e)}"

    @tool
    def get_linkedin_profile_info(profile_url: Optional[str] = None) -> str:
        """Fetches Mohil's or a target user's live LinkedIn profile summary and connection status.
        Args:
            profile_url: Optional LinkedIn profile URL (defaults to Mohil's own profile)
        """
        try:
            from mcp_servers import linkedin_server
            res = json.loads(linkedin_server.get_linkedin_profile(profile_url=profile_url))
            st = res.get("status")
            if st in ("AUTH_REQUIRED", "ERROR"):
                return f"LinkedIn profile {st} ({res.get('mode')}): {res.get('error', 'Authentication expired.')}"
            return json.dumps(res, indent=2)[:1500]
        except Exception as e:
            return f"Error reading LinkedIn profile: {str(e)}"

    @tool
    def rag_jev_knowledge_search(query: str, verify_external: bool = False) -> str:
        """Searches across live Emails, LinkedIn interactions, learned memories, tasks, reminders, jobs, and Verification RAG
        using Hybrid RRF retrieval + 3-axis Joint Evidence Verification (JEV).
        Args:
            query: Search query, company/sender check, or factual claim to verify
            verify_external: Also run live Google + DNS cross-verification on external companies/domains
        """
        try:
            from app.services import rag_jev_service
            res = rag_jev_service.joint_evidence_verify(
                query=query,
                verify_external=verify_external,
                top_k=5,
            )
            lines = [
                f"RAG+JEV Verdict: {res['jev_verdict']} (Joint Score: {res['jev_score']} | RAG: {res['rag_grounding_score']} | Security: {res['security_trust_score']})"
            ]
            for idx, c in enumerate(res.get("citations", []), 1):
                lines.append(f"{idx}. [{c['source_type'].upper()} | rrf={c['rrf_score']}] {c['title']}\n   {c['snippet'][:180]}")
            if res.get("trust_signals"):
                lines.append("Trust Signals: " + "; ".join(res["trust_signals"][:3]))
            if res.get("risk_flags"):
                lines.append("Risk Flags: " + "; ".join(res["risk_flags"][:4]))
            if res.get("external_verification"):
                ext = res["external_verification"]
                lines.append(f"External Company Verification: {ext.get('verdict')} ({ext.get('recommendation', '')[:120]})")
            return "\n".join(lines)
        except Exception as e:
            return f"RAG+JEV error: {str(e)}"

    ALL_AGENT_TOOLS.extend([
        read_specific_email,
        send_email_message,
        stage_incoming_email_reply,
        publish_linkedin_post,
        send_linkedin_connection_invite,
        check_linkedin_inbox,
        get_linkedin_profile_info,
        rag_jev_knowledge_search,
    ])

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
        """Snoozes an active reminder by index ('r1'/'1') or ID prefix, pushing its alert forward by N minutes.
        Args:
            reminder_id_prefix: Reminder number ('r1', '1') or 8-character ID prefix
            minutes: Minutes to snooze forward (default 15)
        """
        try:
            match = reminder_service.resolve_reminder_by_index_or_prefix(reminder_id_prefix)
            if not match:
                return f"No reminder found matching '{reminder_id_prefix}'."
            snoozed = reminder_service.snooze_reminder(match.id, minutes=max(1, min(minutes, 1440)))
            ist_str = reminder_service.format_ist_timestamp(snoozed.remind_at)
            return f"Snoozed reminder '{snoozed.delivery_message}' for {minutes} mins -> next alert {ist_str}."
        except Exception as e:
            return f"Error snoozing reminder: {str(e)}"

    @tool
    def dismiss_active_reminder(reminder_id_prefix: str) -> str:
        """Dismisses an active or delivered reminder once handled using index ('r1'/'1') or ID prefix.
        Args:
            reminder_id_prefix: Reminder number ('r1', '1') or 8-character ID prefix
        """
        try:
            match = reminder_service.resolve_reminder_by_index_or_prefix(reminder_id_prefix)
            if not match:
                return f"No reminder found matching '{reminder_id_prefix}'."
            dismissed = reminder_service.dismiss_reminder(match.id)
            return f"Dismissed reminder '{dismissed.delivery_message}' (ID: {dismissed.id[:8]})."
        except Exception as e:
            return f"Error dismissing reminder: {str(e)}"

    @tool
    def see_and_recognize_image(
        image_source: str,
        question: str = "Describe everything visible in this image including objects, scenes, UI, diagrams, and any text.",
    ) -> str:
        """Sees and recognizes objects, scenes, screenshots, and text inside an image URL, base64 data URI, or local data file.
        Args:
            image_source: Public HTTPS image URL, data:image/...;base64 URI, or safe filename inside data directory
            question: Specific visual question or detail to inspect in the image
        """
        try:
            from app.services import multimodal_service

            raw_bytes, fmt_or_mime = multimodal_service.resolve_media_source(image_source, kind="image")
            fmt = fmt_or_mime.split("/")[-1] if "/" in fmt_or_mime else fmt_or_mime
            res = multimodal_service.recognize_image(
                image_bytes=raw_bytes,
                prompt=question,
                image_format=fmt,
                include_ocr=True,
            )
            if res.get("status") != "SUCCESS":
                return f"Could not recognize image: {res.get('analysis')}"
            ocr_note = f"\nDetected OCR Text:\n{res['detected_text'][:800]}" if res.get("detected_text") else ""
            return (
                f"Vision Model: {res.get('model')} ({res.get('width')}x{res.get('height')} {res.get('format')})\n"
                f"Visual Recognition:\n{res.get('analysis')}{ocr_note}"
            )
        except Exception as e:
            return f"Error recognizing image: {str(e)}"

    @tool
    def recognize_voice_message(audio_source: str, language_hint: str = "") -> str:
        """Recognizes spoken speech from an audio URL, base64 audio data URI, or file inside the data directory.
        Args:
            audio_source: Public HTTPS audio URL, data:audio/...;base64 URI, or safe audio filename inside data directory
            language_hint: Optional spoken language hint (e.g. 'en', 'hi', 'ml')
        """
        try:
            from app.services import multimodal_service

            raw_bytes, mime = multimodal_service.resolve_media_source(audio_source, kind="audio")
            res = multimodal_service.transcribe_audio(
                audio_bytes=raw_bytes,
                mime_type=mime,
                language_hint=language_hint or None,
            )
            if res.get("status") == "NO_SPEECH":
                return "Audio analyzed cleanly, but no spoken words were detected."
            if res.get("status") != "SUCCESS":
                return f"Could not recognize voice audio: {res.get('error', 'unknown error')}"
            return f"Transcript ({res.get('model')}): {res.get('transcript')}"
        except Exception as e:
            return f"Error recognizing voice audio: {str(e)}"

    ALL_AGENT_TOOLS.extend([
        schedule_reminder,
        list_upcoming_reminders,
        snooze_active_reminder,
        dismiss_active_reminder,
        list_reminders_and_memories,
        reflect_and_improve_self,
        see_and_recognize_image,
        recognize_voice_message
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


def _build_dynamic_runtime_context(user_prompt: Optional[str] = None) -> str:
    """Compiles fresh timestamp, learned memories, active reminders, and Hybrid RAG+JEV evidence."""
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

    if user_prompt and len(user_prompt.strip()) >= 6:
        try:
            from app.services import rag_jev_service
            rag_block = rag_jev_service.format_rag_jev_context(user_prompt, max_docs=4)
            if rag_block:
                parts.append(rag_block)
        except Exception:
            pass

    return "\n\n".join(parts)


def get_agent_instance(use_reasoning_model: bool = False):
    """Initializes or returns cached LangChain agent routed via MeiyonGate (when live) or direct NVIDIA NIM."""
    if not LANGCHAIN_AVAILABLE:
        return None

    from app.services import llm_service
    use_gateway = llm_service.is_meiyongate_available()

    cache_key = f"{'gw' if use_gateway else 'direct'}_{'reasoning' if use_reasoning_model else 'general'}"
    if cache_key in _AGENT_CACHE:
        return _AGENT_CACHE[cache_key]

    if use_gateway:
        base_url = settings.MEIYONGATE_URL
        api_key = settings.MEIYONGATE_API_KEY
        model_name = "meiyon-reasoning" if use_reasoning_model else "meiyon-auto"
    else:
        base_url = settings.NVIDIA_BASE_URL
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
            base_url=base_url,
            api_key=api_key,
            model=model_name,
            temperature=0.25,
            max_tokens=550,
            request_timeout=12.0,
            max_retries=1
        )

        profile = profile_service.get_profile()
        system_prompt = (
            f"You are Meiyon, {profile.full_name}'s fast, sharp, warm human AI partner.\n\n"
            f"TOOL EXECUTION RULES (MANDATORY):\n"
            f"1. COMPANY / DOMAIN CHECKS: Whenever asked about any company, startup, employer, recruiter, or whether it is valid/legit/scam, ALWAYS call `verify_company_details` (or `search_google_web`) first. Never guess from memory.\n"
            f"2. LIVE WEB LOOKUPS: Call `search_google_web` for current facts, news, or unknown info.\n"
            f"3. EMAIL DISPATCH: When Mohil explicitly tells you to send a mail with a recipient and message, call `send_email_message` directly. When replying to an existing incoming inbox email, call `stage_incoming_email_reply` (keeps HITL `/approve`).\n"
            f"4. LINKEDIN: When Mohil tells you to post/publish on LinkedIn, craft concise post copy and call `publish_linkedin_post`. Report exact live status (`POSTED` or `AUTH_REQUIRED`); never claim success if a tool returns error/auth failure.\n"
            f"5. REMINDER vs REMEMBER TASK RULES:\n"
            f"   - 'reminder' / 'remind' = time-based alert task -> use `schedule_reminder`, `list_upcoming_reminders`, `snooze_active_reminder`, `dismiss_active_reminder`.\n"
            f"   - 'remember' = long-term self-learning memory/rule/fact -> use `remember_user_rule` or `get_learned_memories`.\n"
            f"   - When Mohil gives BOTH 'reminder' and 'remember' (or asks for lists one-by-one), execute BOTH or call `list_reminders_and_memories` and format items cleanly 1-by-1.\n"
            f"   - When asked to optimize/clean/improve memory, call `reflect_and_improve_self`.\n"
            f"6. VISION & VOICE RECOGNITION:\n"
            f"   - When Mohil provides an image URL, image path, or asks to see/inspect/recognize an image, call `see_and_recognize_image`.\n"
            f"   - When Mohil provides an audio/voice URL, audio path, or asks to transcribe/recognize voice, call `recognize_voice_message`.\n"
            f"7. LIVE INBOX, LINKEDIN & HYBRID RAG+JEV EVIDENCE:\n"
            f"   - When Mohil asks to check/read/see Gmail or inbox messages, ALWAYS call `get_recent_inbox_emails` (and `read_specific_email` for full content). Report exact sender, subject, UTC timestamp, and `[JEV]` verification status.\n"
            f"   - When Mohil asks to check LinkedIn messages, invitations, or profile status, call `check_linkedin_inbox` or `get_linkedin_profile_info`. If status is `AUTH_REQUIRED` or `ERROR`, report the exact cause honestly and guide him to refresh the LinkedIn session (`li_at`); never invent fake messages.\n"
            f"   - For cross-source questions or evidence-backed recall, call `rag_jev_knowledge_search` to retrieve Hybrid RAG + JEV verified facts.\n\n"
            f"{TWO_WAY_CONVERSATION_INSTRUCTIONS}\n\n"
            f"{RESPONSE_INSTRUCTIONS}"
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


def _used_tool_calls(result: Dict[str, Any]) -> bool:
    """Checks whether the LangChain execution invoked at least one tool."""
    for msg in result.get("messages", []):
        msg_type = getattr(msg, "type", "")
        if msg_type == "tool" or bool(getattr(msg, "tool_calls", None)):
            return True
    return False


def _needs_mandatory_tool_call(prompt: str) -> bool:
    """Detects prompts that strictly require live tool execution rather than memory-only chat."""
    low = (prompt or "").lower()
    return any(k in low for k in (
        "search", "google", "company", "valid", "legit", "scam", "verify",
        "email", "mail", "gmail", "inbox", "unread", "read email", "read mail",
        "linkedin", "post", "publish", "messages", "connection",
        "remind", "reminder", "remember", "memory", "reflect", "improve",
        "attendance", "assignment", "task", "autofill", "briefing",
        "transcribe", "recognize image", "see this image", "analyze image", "data:image/", "data:audio/",
        "rag", "jev", "evidence", "source"
    ))


def run_agent(
    prompt: str,
    conversation_history: Optional[List[Dict[str, str]]] = None,
    platform: str = "telegram",
    session_id: str = "default"
) -> Optional[str]:
    """
    Executes prompt through the LangChain Agentic loop with:
    - Real-time implicit & explicit memory extraction
    - Single clean situational context injection (IST timestamp, deduplicated rules, active reminders)
    - Persistent cross-turn memory
    - Automatic reasoning-model escalation when fast model errors OR skips a mandatory tool call
    """
    clean_prompt = (prompt or "").strip()
    if not clean_prompt:
        return None

    from app.services import rl_service

    # 0. Backpropagate implicit delayed reward from follow-up turn ("thanks" / "wrong") to previous episode
    try:
        imp = rl_service.infer_implicit_reward(clean_prompt)
        if imp:
            rl_service.apply_delayed_reward(reward=imp[0], reward_source=imp[1], session_id=session_id)
    except Exception as e:
        logger.debug("RL implicit reward hook notice: %s", str(e))

    # 1. Automatically persist any shared preferences/facts/schedules cleanly
    try:
        learned = learning_service.extract_learnings_from_user_text(clean_prompt)
        if learned:
            invalidate_agent_cache()
    except Exception as e:
        logger.debug("Agent auto-learning extraction notice: %s", str(e))

    # 2. Resolve multi-turn history and select Contextual Bandit behavioral policy
    effective_history = (
        conversation_history
        if conversation_history is not None
        else load_agent_conversation_history(session_id=session_id, limit=6)
    )

    runtime_ctx = _build_dynamic_runtime_context(user_prompt=clean_prompt)
    requires_tool = _needs_mandatory_tool_call(clean_prompt)
    bucket = rl_service.classify_context_bucket(clean_prompt, platform=platform)
    policy = rl_service.select_policy_action(bucket, explore=True)
    rl_directive = rl_service.format_rl_policy_directive(policy)

    for use_reasoning in (False, True):
        agent = get_agent_instance(use_reasoning_model=use_reasoning)
        if not agent:
            continue

        try:
            messages: List[Any] = [
                ("system", f"Channel: {platform.upper()}\n\n{runtime_ctx}\n\n{rl_directive}")
            ]
            for turn in effective_history[-6:]:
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
            used_tools = _used_tool_calls(result)
            if not use_reasoning and requires_tool and not used_tools:
                logger.info("Fast model skipped mandatory tool call; escalating to reasoning model.")
                continue
            if reply:
                if conversation_history is None:
                    save_agent_conversation_turn(session_id, clean_prompt, reply)
                try:
                    exec_r = rl_service.shape_execution_reward(
                        requires_tool=requires_tool,
                        used_tools=used_tools,
                        escalated=use_reasoning,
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
                        model_used="meiyon-reasoning" if use_reasoning else "meiyon-auto",
                        used_tools=used_tools,
                        reward_source="EXECUTION",
                    )
                except Exception as rl_err:
                    logger.debug("RL episode log skip: %s", str(rl_err))
                return reply
        except Exception as e:
            logger.warning("LangChain agent attempt (reasoning=%s) notice: %s", use_reasoning, str(e))
            continue

    try:
        rl_service.record_episode(
            session_id=session_id,
            platform=platform,
            context_bucket=bucket,
            action_name=policy["action_name"],
            prompt_text=clean_prompt,
            response_text="",
            initial_reward=-0.6,
            model_used="failed",
            used_tools=False,
            reward_source="EXECUTION_FAILURE",
        )
    except Exception:
        pass
    return None


def is_agent_available() -> bool:
    """Checks whether the LangChain agent is fully configured and ready."""
    return LANGCHAIN_AVAILABLE and bool(
        settings.NVIDIA_GENERAL_KEY or settings.NVIDIA_REASONING_KEY or settings.AI_API_KEY
    )
