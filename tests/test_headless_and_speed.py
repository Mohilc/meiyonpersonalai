"""Tests verifying Headless Telegram & WhatsApp mode (Web UI removed) and agent latency optimizations."""
from unittest.mock import patch
from fastapi.testclient import TestClient

from app.main import app
from app.config import settings
from app.database import init_db
from app.models.learning import MemoryCategoryEnum
from app.services import (
    agent_service,
    learning_service,
    mcp_service,
    messaging_bot_service,
    multi_agent_service,
    rag_jev_service,
    search_service,
)


client = TestClient(app)


def test_headless_root_and_web_ui_removed():
    """Root must return lightweight JSON for Telegram & WhatsApp only; static Web UI must be 404."""
    res = client.get("/")
    assert res.status_code == 200
    data = res.json()
    assert data["mode"] == "HEADLESS_TELEGRAM_WHATSAPP_ONLY"
    assert "telegram" in data["channels"] and "whatsapp" in data["channels"]
    assert "<html" not in res.text.lower()
    assert client.get("/static/index.html").status_code == 404
    assert client.get("/static/js/app.js").status_code == 404


def test_bot_skips_redundant_prefetch_when_agent_active(monkeypatch):
    """When LangChain multi-agent is active, handle_incoming_text must NOT pre-fetch IMAP or SerpApi twice."""
    init_db()
    calls = {"imap": 0, "search": 0, "rag": 0, "agent": 0}

    monkeypatch.setattr(mcp_service, "get_active_inbox_emails", lambda *a, **kw: calls.__setitem__("imap", calls["imap"] + 1) or [])
    monkeypatch.setattr(search_service, "search_and_summarize", lambda *a, **kw: calls.__setitem__("search", calls["search"] + 1) or "")
    monkeypatch.setattr(rag_jev_service, "format_rag_jev_context", lambda *a, **kw: calls.__setitem__("rag", calls["rag"] + 1) or "")
    monkeypatch.setattr(agent_service, "is_agent_available", lambda: True)

    def _fake_agent(prompt, conversation_history=None, platform="telegram", session_id="default", extract_learning=True):
        calls["agent"] += 1
        assert extract_learning is False
        return "Checked cleanly via specialist agent."

    monkeypatch.setattr(agent_service, "run_agent", _fake_agent)
    sender = settings.TELEGRAM_ALLOWED_CHAT_ID or "u_fast"
    reply = messaging_bot_service.handle_incoming_text(
        sender, "telegram", "Check my gmail inbox and search if Infosys is a valid company"
    )
    assert "Checked cleanly via specialist agent." in reply
    assert calls["agent"] == 1
    assert calls["imap"] == 0
    assert calls["search"] == 0
    assert calls["rag"] == 0


def test_selective_rag_pregrounding_and_compact_specialist_prompt():
    """Simple greetings/timers skip RAG sweep; specialist prompt stays compact for fast TTFT."""
    assert agent_service._needs_rag_pregrounding("hi") is False
    assert agent_service._needs_rag_pregrounding("mark absent AI") is False
    assert agent_service._needs_rag_pregrounding("check my email from recruiter") is True
    assert agent_service._needs_rag_pregrounding("is Infosys a legit company?") is True

    compact = multi_agent_service.build_specialist_system_prompt(
        "comms",
        "Rules: 1. Call tools cleanly.",
        helper_agents=["security_rag"],
    )
    assert len(compact) < 550
    assert "security_rag" in compact


def test_rag_corpus_mtime_cache_invalidates_on_db_write():
    """collect_rag_corpus caches repeat reads cleanly and invalidates immediately when SQLite changes."""
    init_db()
    rag_jev_service._CORPUS_CACHE.clear()
    first = rag_jev_service.collect_rag_corpus(limit_per_source=5)
    assert len(rag_jev_service._CORPUS_CACHE) >= 1
    second = rag_jev_service.collect_rag_corpus(limit_per_source=5)
    assert len(first) == len(second)

    mem = learning_service.add_or_update_memory(
        category=MemoryCategoryEnum.FACTUAL_KNOWLEDGE.value,
        key="cache_invalidation_probe",
        content="Probe document ensuring DB mtime invalidates RAG corpus cache immediately.",
    )
    try:
        third = rag_jev_service.collect_rag_corpus(limit_per_source=50)
        assert any("cache_invalidation_probe" in d["title"] for d in third)
    finally:
        from app.database import get_db_connection
        conn = get_db_connection()
        with conn:
            conn.execute("DELETE FROM learned_memories WHERE id = ?;", (mem.id,))
        conn.close()
        rag_jev_service._CORPUS_CACHE.clear()


def test_nonblocking_typing_helper():
    """Typing dispatch runs asynchronously without blocking caller or failing without token."""
    with patch.object(settings, "TELEGRAM_BOT_TOKEN", ""):
        messaging_bot_service._dispatch_typing_async("12345")
