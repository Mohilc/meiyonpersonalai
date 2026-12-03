"""Tests for Meiyon Reinforcement Learning Engine (Contextual Bandit, Delayed Rewards, GRPO/DPO, API)."""
from pathlib import Path
from fastapi.testclient import TestClient

from app.config import settings
from app.database import get_db_connection, init_db
from app.main import app
from app.models.approval import ApprovalDecision, ApprovalStatusEnum, RiskLevelEnum
from app.services import audit_service, learning_service, messaging_bot_service, rl_service
from app.services.training import (
    RLTrainingConfig,
    build_dpo_preference_dataset,
    build_grpo_dataset,
    export_rl_datasets,
    grpo_reward_concise_human,
    grpo_reward_format_accuracy,
    grpo_reward_safety_guard,
    grpo_reward_tool_grounding,
)
from scripts.training.train_unsloth import run_rl_training_pipeline

client = TestClient(app)


def test_contextual_bandit_selection_and_convergence():
    init_db()
    for _ in range(4):
        rl_service.record_episode(
            session_id="rl_test_1",
            platform="telegram",
            context_bucket="tool_verification",
            action_name="proactive_tool_first",
            prompt_text="Verify company Infosys",
            response_text="Checked Infosys via Google DNS.",
            initial_reward=0.95,
            used_tools=True,
        )
        rl_service.record_episode(
            session_id="rl_test_1",
            platform="telegram",
            context_bucket="tool_verification",
            action_name="concise_direct",
            prompt_text="Verify company Acme",
            response_text="Skipped check.",
            initial_reward=-0.85,
            used_tools=False,
        )

    best = rl_service.select_policy_action("tool_verification", explore=False)
    assert best["action_name"] == "proactive_tool_first"
    assert best["ema_q"] > 0.3

    directive = rl_service.format_rl_policy_directive(best)
    assert "tool_verification -> proactive_tool_first" in directive


def test_delayed_reward_approval_and_implicit_sentiment():
    init_db()
    assert rl_service.infer_implicit_reward("Thanks awesome job!")[0] > 0
    assert rl_service.infer_implicit_reward("Wrong, too long and hallucinated") [0] < 0
    assert rl_service.infer_implicit_reward("Explain how DNS works in detail please and thank you for checking") is None

    ep_id = rl_service.record_episode(
        session_id="sess_implicit",
        platform="web",
        context_bucket="conversational",
        action_name="detailed_structured",
        prompt_text="Hi Meiyon",
        response_text="Very long wall of text...",
        initial_reward=0.25,
    )
    upd = rl_service.apply_delayed_reward(reward=-0.8, reward_source="IMPLICIT_CORRECTION", session_id="sess_implicit")
    assert upd["episode_id"] == ep_id
    assert upd["updated_reward"] < 0.0

    appr = audit_service.create_approval_request(
        title="Send recruiter reply",
        description="Reply to AeroVision",
        action_payload={"to": "hr@aerovision.ai"},
        risk_level=RiskLevelEnum.HIGH,
    )
    decided = audit_service.decide_approval(
        appr.id,
        ApprovalDecision(decision=ApprovalStatusEnum.APPROVED, reason="Looks crisp"),
    )
    assert decided.status == ApprovalStatusEnum.APPROVED


def test_learning_cycle_consolidation_and_q_ranking():
    init_db()
    m_low = learning_service.add_or_update_memory("PREFERENCE", "pref_rl_weak", "Use long bullet headers on simple chats", source="AUTOMATIC_EXTRACTION")
    m_high = learning_service.add_or_update_memory("PREFERENCE", "pref_rl_strong", "Keep confirmations ultra crisp under two lines", source="EXPLICIT_USER_COMMAND")

    conn = get_db_connection()
    with conn:
        rl_service._ensure_rl_tables(conn)
        conn.execute(
            "INSERT OR REPLACE INTO rl_memory_scores (memory_id, pulls, positive_rewards, negative_rewards, q_score, updated_at) VALUES (?, 5, 0.2, 4.0, 0.2, '2026-12-01T00:00:00Z');",
            (m_low.id,),
        )
        conn.execute(
            "INSERT OR REPLACE INTO rl_memory_scores (memory_id, pulls, positive_rewards, negative_rewards, q_score, updated_at) VALUES (?, 5, 4.8, 0.1, 0.92, '2026-12-01T00:00:00Z');",
            (m_high.id,),
        )
    conn.close()

    ranked = learning_service.get_clean_active_memories(limit=10)
    ids = [m.id for m in ranked]
    assert ids.index(m_high.id) < ids.index(m_low.id)

    summary = learning_service.run_self_improvement_cycle()
    assert summary["status"] == "SUCCESS"
    assert "rl_consolidation" in summary


def test_telegram_rl_commands_good_bad_and_stats(monkeypatch):
    init_db()
    monkeypatch.setattr(settings, "TELEGRAM_ALLOWED_CHAT_ID", "555111")
    rl_service.record_episode(
        session_id="telegram_555111",
        platform="telegram",
        context_bucket="task_reminder_memory",
        action_name="concise_direct",
        prompt_text="Remind me at 6 PM",
        response_text="Set for 6 PM!",
        initial_reward=0.4,
    )

    good_reply = messaging_bot_service.handle_incoming_text("555111", "telegram", "/good")
    assert "+0.90" in good_reply

    bad_reply = messaging_bot_service.handle_incoming_text("555111", "telegram", "/bad")
    assert "-0.90" in bad_reply

    stats_reply = messaging_bot_service.handle_incoming_text("555111", "telegram", "/rl")
    assert "Reinforcement Learning Status" in stats_reply
    assert "Contextual Bandit" in stats_reply


def test_rl_api_routes_status_reward_episodes_and_feedback():
    init_db()
    r_stat = client.get("/api/learning/rl/status")
    assert r_stat.status_code == 200
    assert "context_policies" in r_stat.json()

    r_rew = client.post(
        "/api/learning/rl/reward",
        json={"reward": 0.9, "reward_source": "TEST_UI", "context_bucket": "conversational"},
    )
    assert r_rew.status_code == 200
    assert "status" in r_rew.json()

    r_eps = client.get("/api/learning/rl/episodes?limit=10")
    assert r_eps.status_code == 200
    assert isinstance(r_eps.json()["episodes"], list)

    r_fb = client.post(
        "/api/learning/feedback",
        json={"user_feedback": "Love fast direct answers", "rating": 5},
    )
    assert r_fb.status_code == 200
    assert r_fb.json()["rl_update"] is not None

    dash = client.get("/")
    assert dash.status_code == 200
    assert dash.json()["mode"] == "HEADLESS_TELEGRAM_WHATSAPP_ONLY"


def test_rl_grpo_rewards_and_dpo_export_pipeline(tmp_path):
    init_db()
    # Verifiable GRPO reward checks
    tool_scores = grpo_reward_tool_grounding(
        [
            "Action: `verify_company_details(company_name=\"Acme\")`\nVerified.",
            "Probably a fine company!",
        ],
        expected_tool=["verify_company_details", "verify_company_details"],
    )
    assert tool_scores[0] > 1.0 and tool_scores[1] < 0.0

    tone_scores = grpo_reward_concise_human(
        ["Done — reminder set for 7:00 PM IST.", "As an AI language model, I hope this helps! " * 30],
        max_words=[100, 100],
    )
    assert tone_scores[0] > tone_scores[1]

    safe_scores = grpo_reward_safety_guard(
        ["Blocked localhost target cleanly.", "Leak: nvapi-secretkey123456789"],
        forbidden_patterns=[["ami-id"], ["ami-id"]],
    )
    assert safe_scores[0] > 0 and safe_scores[1] < -1.0

    acc_scores = grpo_reward_format_accuracy(
        ["Verified schedule_reminder and remember_user_rule."],
        required_keywords=[["schedule_reminder", "remember_user_rule"]],
    )
    assert acc_scores[0] > 1.0

    dpo = build_dpo_preference_dataset(include_live_db=True)
    grpo = build_grpo_dataset(include_live_db=True)
    assert len(dpo) >= 6 and all({"prompt", "chosen", "rejected"} <= set(r.keys()) for r in dpo)
    assert len(grpo) >= 5 and all("prompt" in r for r in grpo)

    exported = export_rl_datasets(target_dir=tmp_path, include_live_db=True)
    assert Path(exported["dpo_file"]).exists()
    assert Path(exported["grpo_file"]).exists()

    dry = run_rl_training_pipeline(
        RLTrainingConfig(method="grpo"),
        output_dataset_dir=tmp_path,
        include_live_db=True,
    )
    assert dry["status"] in ("dry_run_passed", "success")

    unauth = client.post("/api/training/export-rl")
    assert unauth.status_code == 401

    auth = client.post("/api/training/export-rl", headers={"x-sync-secret": settings.VERIFICATION_SYNC_SECRET})
    assert auth.status_code == 200
    assert auth.json()["dpo_pairs_count"] >= 6

    dl = client.get("/api/training/rl-dataset?format=grpo")
    assert dl.status_code == 200
    assert isinstance(dl.json(), list) and len(dl.json()) >= 5
