"""Tests for Meiyon's Collaborative Multi-Agent Network, Peer Delegation, Cycle Guards, API & Bot Commands."""
from unittest.mock import MagicMock, patch
import pytest
from fastapi.testclient import TestClient

from app.main import app
from app.config import settings
from app.database import init_db, get_db_connection
from app.services import agent_service, messaging_bot_service, multi_agent_service


client = TestClient(app)


@pytest.fixture(autouse=True, scope="module")
def _init_test_db():
    init_db()


def test_multi_agent_roster_and_supervisor_routing():
    """Roster must expose 8 collaborative agents and route domains accurately."""
    roster = multi_agent_service.get_multi_agent_roster()
    assert roster["total_agents"] == 8
    assert roster["specialist_count"] == 7
    ids = {a["id"] for a in roster["agents"]}
    assert ids == {"supervisor", "comms", "academic", "career", "planner", "research", "security_rag", "perception"}

    assert multi_agent_service.route_prompt_to_agent("Check my unread Gmail inbox")["primary_agent"] == "comms"
    assert multi_agent_service.route_prompt_to_agent("What is my college attendance percentage?")["primary_agent"] == "academic"
    assert multi_agent_service.route_prompt_to_agent("Autofill https://boards.greenhouse.io/company/jobs/123 application form")["primary_agent"] == "career"
    assert multi_agent_service.route_prompt_to_agent("Run RAG JEV scam trust score for hr@gmail.com")["primary_agent"] == "security_rag"
    assert multi_agent_service.route_prompt_to_agent("Remind me tomorrow morning and remember this task")["primary_agent"] == "planner"
    assert multi_agent_service.route_prompt_to_agent("Transcribe this voice audio message")["primary_agent"] == "perception"

    # Multi-domain prompt identifies helper agents smoothly
    multi = multi_agent_service.route_prompt_to_agent(
        "Check my gmail inbox for interview mail and check my college attendance"
    )
    assert len(multi["helper_agents"]) >= 1
    assert multi["is_multi_domain"] is True


def test_peer_to_peer_agent_delegation_and_handoff_persistence():
    """An agent calling ask_agent_for_help must delegate to the target agent and log SQLite handoff."""
    def _mock_get_agent(use_reasoning_model=False):
        role = multi_agent_service._ACTIVE_SPECIALIST_ROLE.get()
        agent = MagicMock()
        if role == "comms":
            def _comms_invoke(payload):
                # Comms agent calls Security & RAG agent for help via peer tool!
                helper_reply = agent_service.ask_agent_for_help.invoke({
                    "target_agent": "security_rag",
                    "task_or_question": "Verify sender recruiting@greenhouse.io",
                    "reason": "Confirm ATS legitimacy before replying",
                })
                tool_msg = MagicMock(type="tool", content=helper_reply, tool_calls=[])
                final_ai = MagicMock(
                    type="ai",
                    content=f"Comms coordinated with Security & RAG: {helper_reply[:120]}",
                    tool_calls=[],
                )
                return {"messages": [tool_msg, final_ai]}

            agent.invoke.side_effect = _comms_invoke
            return agent

        if role == "security_rag":
            def _sec_invoke(payload):
                tool_msg = MagicMock(type="tool", content="VERIFIED greenhouse.io (0.95)", tool_calls=[])
                final_ai = MagicMock(type="ai", content="Sender greenhouse.io is verified legitimate (score 0.95).", tool_calls=[])
                return {"messages": [tool_msg, final_ai]}

            agent.invoke.side_effect = _sec_invoke
            return agent

        return None

    with patch("app.services.agent_service.get_agent_instance", side_effect=_mock_get_agent):
        trace = multi_agent_service.run_multi_agent_workflow(
            prompt="Check my gmail inbox for greenhouse interview invite",
            conversation_history=[],
            session_id="test-multi-delegation",
        )

    assert trace["status"] == "COMPLETED"
    assert trace["primary_agent"] == "comms"
    assert "security_rag" in trace["agents_involved"]
    assert len(trace["handoffs"]) == 1
    assert trace["handoffs"][0]["from_agent"] == "comms"
    assert trace["handoffs"][0]["to_agent"] == "security_rag"
    assert trace["handoffs"][0]["status"] == "COMPLETED"
    assert "verified legitimate" in trace["reply"]

    recent = multi_agent_service.list_recent_handoffs(limit=5)
    assert any(h["workflow_id"] == trace["workflow_id"] for h in recent)


def test_circular_and_self_delegation_guards():
    """Peer delegation must block self-loops and circular A -> B -> A calls."""
    ctx_payload = {
        "workflow_id": "test-loop-guard",
        "platform": "web",
        "session_id": "loop-test",
        "call_stack": ["comms", "security_rag"],
        "agents_involved": ["comms", "security_rag"],
        "handoffs": [],
        "depth": 1,
        "max_depth": 3,
        "max_handoffs": 4,
    }
    tok = multi_agent_service._WORKFLOW_CTX.set(ctx_payload)
    try:
        self_msg = multi_agent_service.delegate_to_agent("security_rag", "Verify self")
        assert "Self-delegation skipped" in self_msg

        circ_msg = multi_agent_service.delegate_to_agent("comms", "Ask comms back")
        assert "Circular delegation prevented" in circ_msg

        unknown_msg = multi_agent_service.delegate_to_agent("nonexistent_bot", "Hello")
        assert "Unknown teammate agent" in unknown_msg
    finally:
        multi_agent_service._WORKFLOW_CTX.reset(tok)


def test_multi_agent_api_routes_and_bot_commands(monkeypatch):
    """Verify /api/communication/agents, /api/communication/agent/workflow, /agents, and /workflow commands."""
    r_roster = client.get("/api/communication/agents")
    assert r_roster.status_code == 200
    body = r_roster.json()
    assert body["total_agents"] == 8
    assert len(body["agents"]) == 8

    # Force offline fallback cleanly by returning None from LLM agent builder
    monkeypatch.setattr(agent_service, "get_agent_instance", lambda use_reasoning_model=False: None)
    r_wf = client.post(
        "/api/communication/agent/workflow",
        json={
            "message": "Check my college attendance and pending tasks",
            "session_id": "wf-api-test",
        },
    )
    assert r_wf.status_code == 200
    wf = r_wf.json()
    assert wf["primary_agent"] in ("academic", "planner", "supervisor")
    assert len(wf["agents_involved"]) >= 1
    assert wf["reply"]

    sender = settings.TELEGRAM_ALLOWED_CHAT_ID or "u1"
    bot_roster = messaging_bot_service.handle_incoming_text(sender, "telegram", "/agents")
    assert "8 Active Agents" in bot_roster
    assert "Communications & Inbox Agent" in bot_roster

    bot_wf = messaging_bot_service.handle_incoming_text(
        sender, "telegram", "/workflow Check my college attendance"
    )
    assert "Multi-Agent Workflow" in bot_wf


def test_specialist_tool_subset_and_ask_agent_tool_registered():
    """Verify ALL_AGENT_TOOLS contains ask_agent_for_help and okf_knowledge_lookup (33 total) with focused toolkits."""
    tool_names = [t.name for t in agent_service.ALL_AGENT_TOOLS]
    assert "ask_agent_for_help" in tool_names
    assert "okf_knowledge_lookup" in tool_names
    assert len(tool_names) == 33

    academic_names = set(multi_agent_service.get_specialist_tool_names("academic"))
    assert "get_college_attendance" in academic_names
    assert "publish_linkedin_post" not in academic_names
