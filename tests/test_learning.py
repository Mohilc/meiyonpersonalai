"""Unit tests for the Self-Learning Persona and Adaptive Memory Engine."""
import pytest
from fastapi.testclient import TestClient

from app.main import app
from app.database import init_db
from app.services import learning_service, messaging_bot_service
from app.models.learning import MemoryCategoryEnum, MemorySourceEnum, LearnedMemoryCreate

client = TestClient(app)

@pytest.fixture(autouse=True)
def setup_db():
    init_db()

def test_baseline_memories_seeded():
    """Verify that init_db seeds baseline human-friendly tone and persona rules."""
    memories = learning_service.list_active_memories()
    keys = [m.key for m in memories]
    assert "human_friendly_tone" in keys
    assert "identity_and_passion" in keys
    assert "two_way_dialogue" in keys

def test_add_and_update_memory():
    """Verify adding, updating, and deactivating custom memory entries."""
    created = learning_service.add_or_update_memory(
        category=MemoryCategoryEnum.COMMUNICATION_STYLE.value,
        key="test_greeting_style",
        content="Always open with 'Hey Mohil, hope building drones is going awesome today!'",
        source=MemorySourceEnum.EXPLICIT_USER_COMMAND.value,
        confidence_score=1.0
    )
    assert created.key == "test_greeting_style"
    assert "drones" in created.content

    # Retrieve memory by key
    retrieved = learning_service.get_memory_by_key("test_greeting_style")
    assert retrieved is not None
    assert retrieved.is_active is True

    # Deactivate memory
    deactivated = learning_service.deactivate_memory("test_greeting_style")
    assert deactivated is True
    assert learning_service.get_memory_by_key("test_greeting_style") is None

def test_extract_learnings_from_user_text():
    """Verify conversational text triggers self-learning extractions."""
    # Explicit remember trigger
    mem1 = learning_service.extract_learnings_from_user_text("Remember that my main lab drone project uses YOLOv8 for obstacle detection")
    assert mem1 is not None
    assert mem1["type"] == "EXPLICIT_MEMORY"
    assert "YOLOv8" in mem1["content"]
    assert "Memory Learned" in mem1["acknowledgment"]

    # Conversational tone / style adaptation trigger
    mem2 = learning_service.extract_learnings_from_user_text("Please be more friendly and casual when speaking to me")
    assert mem2 is not None
    assert mem2["type"] == "TONE_ADAPTATION"
    assert "warm_and_casual" in mem2["key"]
    assert "Style Adapted" in mem2["acknowledgment"]

    # Non-learning regular query returns None
    mem3 = learning_service.extract_learnings_from_user_text("What is 2 + 2?")
    assert mem3 is None

def test_compile_learned_prompt_instructions():
    """Verify that compiled prompt context organizes instructions into actionable persona sections."""
    learning_service.add_or_update_memory(
        category=MemoryCategoryEnum.PREFERENCE.value,
        key="test_brevity_pref",
        content="Keep bullet points short and punchy.",
        source=MemorySourceEnum.EXPLICIT_USER_COMMAND.value
    )
    context = learning_service.compile_learned_prompt_instructions()
    assert "=== SELF-LEARNED ADAPTIVE USER PREFERENCES & PERSONA ===" in context
    assert "Keep bullet points short and punchy." in context

def test_learning_api_endpoints():
    """Verify REST API routes for memories, feedback, and prompt context."""
    # Create memory via API
    resp = client.post("/api/learning/memories", json={
        "category": "FACTUAL_KNOWLEDGE",
        "key": "api_test_project",
        "content": "Building autonomous delivery copter.",
        "confidence_score": 0.95
    })
    assert resp.status_code == 200
    data = resp.json()
    assert data["key"] == "api_test_project"

    # List active memories
    resp_list = client.get("/api/learning/memories")
    assert resp_list.status_code == 200
    items = resp_list.json()
    assert any(item["key"] == "api_test_project" for item in items)

    # Prompt context endpoint
    resp_prompt = client.get("/api/learning/prompt-context")
    assert resp_prompt.status_code == 200
    assert "autonomous delivery copter" in resp_prompt.json()["prompt_instructions"]

    # Submit feedback endpoint
    resp_fb = client.post("/api/learning/feedback", json={
        "user_feedback": "Great warm response, loved the enthusiasm!",
        "desired_tone": "Warm and excited",
        "rating": 5
    })
    assert resp_fb.status_code == 200
    assert "Feedback recorded" in resp_fb.json()["message"]

def test_bot_messaging_learning_commands():
    """Verify Telegram commands /remember, /memory, and /forget."""
    # /remember command
    msg1 = messaging_bot_service.handle_incoming_text(
        sender_id="test_user_telegram",
        platform="telegram",
        text="/remember I love developing PX4 autopilot firmware"
    )
    assert "Learned & Saved to Memory" in msg1
    assert "PX4 autopilot firmware" in msg1

    # /memory command (inspect memories)
    msg2 = messaging_bot_service.handle_incoming_text(
        sender_id="test_user_telegram",
        platform="telegram",
        text="/memory"
    )
    assert "LEARNED MEMORY & ADAPTIVE PERSONA" in msg2

    # /forget command
    msg3 = messaging_bot_service.handle_incoming_text(
        sender_id="test_user_telegram",
        platform="telegram",
        text="/forget PX4 autopilot firmware"
    )
    assert "Memory Removed" in msg3 or "forgotten" in msg3


def test_dual_reminder_and_remember_list_and_actions():
    """Verifies bare keywords, dual reminder+remember parsing, 1-by-1 listing & indexed actions."""
    from app.services import reminder_service, task_service

    # 1. Dual prompt sets BOTH reminder and persistent memory
    dual_res = messaging_bot_service.handle_incoming_text(
        sender_id="test_dual_user",
        platform="telegram",
        text="Remember I study best late at night and reminder tomorrow 9am submit OS lab"
    )
    assert "Reminder" in dual_res
    assert "Remembered" in dual_res
    assert "study best late at night" in dual_res
    assert "submit OS lab" in dual_res

    # 2. Bare 'reminder and remember' gives structured 1-by-1 list
    list_res = messaging_bot_service.handle_incoming_text(
        sender_id="test_dual_user",
        platform="telegram",
        text="give me list to reminder and remember this one by one"
    )
    assert "REMINDERS" in list_res
    assert "REMEMBERED" in list_res
    assert "1." in list_res
    assert "submit OS lab" in list_res

    # 3. Single keyword 'reminder' and 'remember' understood cleanly
    rem_only = messaging_bot_service.handle_incoming_text("test_dual_user", "telegram", "reminder")
    assert "REMINDERS" in rem_only
    mem_only = messaging_bot_service.handle_incoming_text("test_dual_user", "telegram", "remember")
    assert "REMEMBERED" in mem_only

    # 4. 1-by-1 indexed actions (snooze r1, dismiss r1) + combined API route
    resp_comb = client.get("/api/learning/combined-list")
    assert resp_comb.status_code == 200
    assert "formatted_one_by_one" in resp_comb.json()

    snooze_res = messaging_bot_service.handle_incoming_text("test_dual_user", "telegram", "snooze r1 20")
    assert "Snoozed" in snooze_res
    dismiss_res = messaging_bot_service.handle_incoming_text("test_dual_user", "telegram", "dismiss r1")
    assert "Dismissed" in dismiss_res

    # Cleanup auto-created tasks & memory
    for r in reminder_service.list_reminders():
        if "submit OS lab" in (r.delivery_message or ""):
            task_service.delete_task(r.task_id)
    learning_service.deactivate_memory("study best late at night")


def test_self_improvement_conflict_resolution_and_reflection():
    """Verifies style/schedule conflict superseding, duplicate pruning & /api/learning/reflect."""
    from app.services import agent_service

    # 1. Mutual style conflict: switching to professional supersedes warm_and_casual
    learning_service.add_or_update_memory("COMMUNICATION_STYLE", "warm_and_casual", "Be warm and casual")
    assert learning_service.get_memory_by_key("warm_and_casual") is not None

    learning_service.add_or_update_memory("COMMUNICATION_STYLE", "professional_executive", "Be formal and executive")
    assert learning_service.get_memory_by_key("professional_executive") is not None
    assert learning_service.get_memory_by_key("warm_and_casual") is None

    # 2. Schedule update superseding (Monday exam replaces Friday exam)
    m_old = learning_service.extract_learnings_from_user_text("My AI exam is on Friday morning")
    m_new = learning_service.extract_learnings_from_user_text("My AI exam is on Monday morning")
    assert m_old is not None and m_new is not None
    active_contents = [m.content.lower() for m in learning_service.get_clean_active_memories()]
    assert any("monday morning" in c for c in active_contents)
    assert not any("friday morning" in c for c in active_contents)

    # 3. Reflection engine via API & Telegram /improve
    agent_service.save_agent_conversation_turn(
        "pytest_reflect_session",
        "Remember that I deploy bots on Hugging Face Spaces",
        "Saved!"
    )
    resp_ref = client.post("/api/learning/reflect")
    assert resp_ref.status_code == 200
    stats = resp_ref.json()
    assert stats["status"] == "SUCCESS"
    assert stats["memories_reviewed"] >= 1

    bot_imp = messaging_bot_service.handle_incoming_text("test_dual_user", "telegram", "/improve")
    assert "Self-Improvement Cycle Complete" in bot_imp

    # Cleanup
    learning_service.deactivate_memory("professional_executive")
    learning_service.deactivate_memory("monday morning")
    learning_service.deactivate_memory("Hugging Face Spaces")
