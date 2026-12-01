"""API endpoints for Self-Learning Engine, Memory Management, and Adaptive Persona."""
from typing import Optional, List
from fastapi import APIRouter, HTTPException, Query
from pydantic import BaseModel, Field
from app.models.learning import (
    LearnedMemory,
    LearnedMemoryCreate,
    LearningFeedbackCreate
)
from app.services import learning_service, rl_service

router = APIRouter(prefix="/api/learning", tags=["Self-Learning & Adaptive Persona"])


@router.get("/memories", response_model=List[LearnedMemory])
def list_learned_memories(category: Optional[str] = Query(None)):
    """Retrieves all active learned memories, preferences, and persona guidelines."""
    return learning_service.list_active_memories(category=category)


@router.post("/memories", response_model=LearnedMemory)
def create_learned_memory(payload: LearnedMemoryCreate):
    """Manually teaches the AI a new rule, user preference, or factual memory."""
    return learning_service.add_or_update_memory(
        category=payload.category.value,
        key=payload.key,
        content=payload.content,
        source=payload.source.value,
        confidence_score=payload.confidence_score
    )


@router.delete("/memories/{memory_id}")
def delete_learned_memory(memory_id: str):
    """Deactivates a learned memory or preference rule."""
    success = learning_service.deactivate_memory(memory_id)
    if not success:
        raise HTTPException(status_code=404, detail="Learned memory not found")
    return {"message": f"Memory '{memory_id}' successfully deactivated."}


class RLRewardRequest(BaseModel):
    reward: float = Field(..., ge=-1.0, le=1.0)
    reward_source: str = Field(default="USER_EXPLICIT", max_length=64)
    episode_id: Optional[str] = None
    session_id: Optional[str] = None
    context_bucket: Optional[str] = None


@router.post("/feedback")
def submit_tone_feedback(payload: LearningFeedbackCreate):
    """Submits feedback on conversational style, adapts tone, and applies RL reward."""
    import hashlib
    feedback_text = payload.user_feedback
    if payload.desired_tone:
        feedback_text += f" | Preferred tone: {payload.desired_tone}"

    digest = hashlib.sha256(payload.user_feedback.strip().lower().encode("utf-8")).hexdigest()[:8]
    mem = learning_service.add_or_update_memory(
        category="FEEDBACK",
        key=f"feedback_{digest}",
        content=feedback_text,
        source="FEEDBACK_ADJUSTMENT"
    )
    rl_reward = ((payload.rating - 3) / 2.0) if payload.rating is not None else (
        rl_service.infer_implicit_reward(payload.user_feedback)[0]
        if rl_service.infer_implicit_reward(payload.user_feedback)
        else 0.35
    )
    rl_update = rl_service.apply_delayed_reward(
        reward=rl_reward,
        reward_source="API_FEEDBACK",
        context_bucket="conversational",
    )
    return {
        "message": "Feedback recorded! Persona and response tone adapted successfully.",
        "memory": mem,
        "rl_update": rl_update,
    }


@router.get("/prompt-context")
def view_compiled_prompt_context():
    """Returns the compiled self-learning instructions injected into AI prompts."""
    return {"prompt_instructions": learning_service.compile_learned_prompt_instructions()}


@router.get("/combined-list")
def get_combined_reminder_and_memory_list():
    """Returns active Reminders and Remembered items cleanly formatted 1-by-1."""
    from app.services import reminder_service
    reminders = reminder_service.list_reminders(status="SCHEDULED") + reminder_service.list_reminders(status="DELIVERED")[:5]
    memories = learning_service.get_clean_active_memories(limit=25)
    return {
        "reminders": [r.model_dump() for r in reminders],
        "memories": [m.model_dump() for m in memories],
        "formatted_one_by_one": learning_service.build_one_by_one_reminder_and_memory_list(),
    }


@router.post("/reflect")
def trigger_self_improvement():
    """Runs Meiyon's self-improvement cycle: deduplication, conflict resolution, memory reflection & RL consolidation."""
    return learning_service.run_self_improvement_cycle()


@router.get("/rl/status")
def get_rl_policy_status():
    """Returns Contextual Bandit Q-values, Beta priors, episode win rate, and mean reward."""
    return rl_service.get_rl_status()


@router.post("/rl/reward")
def record_rl_reward(payload: RLRewardRequest):
    """Records an explicit reinforcement reward (+1/-1) to update Bandit Q-values and episode advantage."""
    res = rl_service.apply_delayed_reward(
        reward=payload.reward,
        reward_source=payload.reward_source,
        episode_id=payload.episode_id,
        session_id=payload.session_id,
        context_bucket=payload.context_bucket or "conversational",
    )
    if not res:
        raise HTTPException(status_code=404, detail="No matching RL episode or bucket found.")
    return res


@router.get("/rl/episodes")
def list_rl_episodes(limit: int = Query(20, ge=1, le=100)):
    """Returns recent RL Experience Replay Buffer trajectories with computed advantage scores."""
    return {"episodes": rl_service.list_recent_episodes(limit=limit)}

