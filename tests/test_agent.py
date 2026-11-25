"""Tests for LangChain Agentic AI Service and Tool Calling."""
import pytest
from unittest.mock import patch, MagicMock
from fastapi.testclient import TestClient

from app.main import app
from app.services import agent_service

client = TestClient(app)


def test_agent_tools_definitions():
    """Verifies that all 12 LangChain agent tools are properly defined with schemas."""
    assert agent_service.LANGCHAIN_AVAILABLE is True
    tools = agent_service.ALL_AGENT_TOOLS
    assert len(tools) >= 12

    tool_names = [t.name for t in tools]
    expected_tools = [
        "get_college_attendance",
        "mark_subject_attendance",
        "get_pending_assignments",
        "add_college_assignment",
        "list_scheduled_tasks",
        "add_task_commitment",
        "complete_task_commitment",
        "search_google_web",
        "get_recent_inbox_emails",
        "get_executive_briefing",
        "remember_user_rule",
        "get_learned_memories"
    ]
    for expected in expected_tools:
        assert expected in tool_names, f"Missing tool: {expected}"


def test_agent_tool_attendance_execution():
    """Tests execution of attendance retrieval and mark attendance tools."""
    att_res = agent_service.get_college_attendance.invoke({})
    assert "Overall College Attendance" in att_res or "classes" in att_res.lower()

    mark_res = agent_service.mark_subject_attendance.invoke({"subject": "AI", "status": "PRESENT", "notes": "Test class"})
    assert "Recorded AI as PRESENT" in mark_res


def test_agent_tool_assignments_execution():
    """Tests execution of assignment tools."""
    add_res = agent_service.add_college_assignment.invoke({
        "subject": "Deep Learning",
        "title": "Transformer Architecture Analysis",
        "due_date": "2026-12-01"
    })
    assert "Added assignment" in add_res
    assert "Transformer Architecture Analysis" in add_res

    list_res = agent_service.get_pending_assignments.invoke({})
    assert "Transformer Architecture Analysis" in list_res or "Found" in list_res


def test_agent_tool_tasks_execution():
    """Tests execution of task commitment tools."""
    add_res = agent_service.add_task_commitment.invoke({
        "title": "Calibrate drone IMU sensor",
        "priority": "P2_HIGH",
        "due_date": "2026-11-25"
    })
    assert "Created task" in add_res
    assert "Calibrate drone IMU sensor" in add_res

    list_res = agent_service.list_scheduled_tasks.invoke({})
    assert "Calibrate drone IMU sensor" in list_res


def test_agent_tool_memory_execution():
    """Tests execution of self-learning memory tools."""
    rem_res = agent_service.remember_user_rule.invoke({
        "preference_or_rule": "Prefer bulleted answers for study plans"
    })
    assert "Learned and saved to memory" in rem_res

    mems_res = agent_service.get_learned_memories.invoke({})
    assert "bulleted answers" in mems_res or "Found" in mems_res


def test_agent_tool_briefing_execution():
    """Tests execution of executive briefing tool."""
    brief_res = agent_service.get_executive_briefing.invoke({})
    assert "Daily Executive Briefing" in brief_res
    assert "Overdue Tasks" in brief_res


def test_agent_api_endpoint():
    """Tests the /api/communication/agent/chat REST endpoint."""
    with patch("app.services.agent_service.run_agent") as mock_run:
        mock_run.return_value = "Your attendance in AI is 82.5% and all tasks are on schedule."
        response = client.post(
            "/api/communication/agent/chat",
            json={"message": "How am I doing in AI?"}
        )
        assert response.status_code == 200
        data = response.json()
        assert data["agent_available"] is True
        assert data["tools_count"] >= 16
        assert "82.5%" in data["reply"]


def test_agent_reminder_tools_and_natural_time_parsing():
    """Tests schedule_reminder, list_upcoming_reminders, snooze, dismiss & IST parsing."""
    from app.services import reminder_service, task_service

    # Verify all 4 reminder tools exist in ALL_AGENT_TOOLS
    tool_names = [t.name for t in agent_service.ALL_AGENT_TOOLS]
    for name in ("schedule_reminder", "list_upcoming_reminders", "snooze_active_reminder", "dismiss_active_reminder"):
        assert name in tool_names

    # Natural time parser checks
    iso_rel = reminder_service.parse_flexible_remind_time("in 30 minutes")
    assert "T" in iso_rel
    iso_tmrw = reminder_service.parse_flexible_remind_time("tomorrow 9am")
    assert "T" in iso_tmrw

    # Tool scheduling flow
    sched_out = agent_service.schedule_reminder.invoke({
        "message_or_task": "Check LiPo Flight Pack",
        "remind_at": "in 20 minutes",
        "priority": "P1_URGENT"
    })
    assert "Reminder scheduled" in sched_out
    assert "Check LiPo Flight Pack" in sched_out

    listed = agent_service.list_upcoming_reminders.invoke({"status": "SCHEDULED"})
    assert "Check LiPo Flight Pack" in listed

    # Clean up created reminder and auto-linked task
    rems = [r for r in reminder_service.list_reminders() if "LiPo Flight Pack" in (r.delivery_message or "")]
    for r in rems:
        snooze_out = agent_service.snooze_active_reminder.invoke({"reminder_id_prefix": r.id[:8], "minutes": 10})
        assert "Snoozed reminder" in snooze_out
        dismiss_out = agent_service.dismiss_active_reminder.invoke({"reminder_id_prefix": r.id[:8]})
        assert "Dismissed reminder" in dismiss_out
        task_service.delete_task(r.task_id)


def test_agent_memory_retention_cache_invalidation_and_persistence():
    """Tests persistent SQLite conversation turns, exam auto-learning & agent cache invalidation."""
    from app.services import learning_service, messaging_bot_service

    # Populate mock cache & verify remember_user_rule / add_or_update_memory clears it immediately
    agent_service._AGENT_CACHE["agent"] = MagicMock()
    assert "agent" in agent_service._AGENT_CACHE

    mem = learning_service.extract_learnings_from_user_text("My AI exam is on next Friday morning")
    assert mem is not None
    assert mem["type"] == "AUTO_FACT"
    assert "next Friday morning" in mem["content"]
    # Cache invalidated immediately so agent learns in real time
    assert "agent" not in agent_service._AGENT_CACHE

    # Persistent SQLite conversation storage
    sid = "pytest_session_mem"
    agent_service.save_agent_conversation_turn(sid, "My exam is next Friday", "Got it, locked that in!")
    history = agent_service.load_agent_conversation_history(sid, limit=4)
    assert len(history) >= 2
    assert any("next Friday" in h["content"] for h in history)

    # Bot /remind and /reminders commands
    bot_remind = messaging_bot_service.handle_incoming_text(
        sender_id="test_bot_remind",
        platform="telegram",
        text="/remind in 15m | Calibrate Pixhawk Compass"
    )
    assert "ping you" in bot_remind
    assert "Calibrate Pixhawk Compass" in bot_remind

    bot_list = messaging_bot_service.handle_incoming_text(
        sender_id="test_bot_remind",
        platform="telegram",
        text="/reminders"
    )
    assert "Calibrate Pixhawk Compass" in bot_list

    # Cleanup
    learning_service.deactivate_memory(mem["key"])
    from app.services import reminder_service, task_service
    for r in reminder_service.list_reminders():
        if "Pixhawk" in (r.delivery_message or ""):
            reminder_service.dismiss_reminder(r.id)
            task_service.delete_task(r.task_id)
