"""FastAPI routes for Unsloth AI Model Training, dataset management, and fine-tuning exports."""
import os
import hmac
import logging
from urllib.parse import urlparse
from typing import Literal, Optional
from fastapi import APIRouter, HTTPException, Header, Query, status
from fastapi.responses import JSONResponse

from app.services.training import (
    get_dataset_statistics,
    export_dataset_files,
    generate_full_dataset,
    convert_to_alpaca,
    convert_to_sharegpt,
    convert_to_llama3_text,
    export_rl_datasets,
    build_dpo_preference_dataset,
    build_grpo_dataset,
    SUPPORTED_BASE_MODELS,
    DEFAULT_BASE_MODEL
)
from app.config import settings

logger = logging.getLogger(__name__)

router = APIRouter(prefix="/api/training", tags=["model-training"])


def _verify_training_secret(x_sync_secret: Optional[str]) -> None:
    """Enforces header authentication using constant-time digest comparison."""
    expected = getattr(settings, "VERIFICATION_SYNC_SECRET", "") or os.environ.get("VERIFICATION_SYNC_SECRET", "").strip()
    if expected:
        provided = x_sync_secret or ""
        if not hmac.compare_digest(provided.encode("utf-8"), expected.encode("utf-8")):
            raise HTTPException(
                status_code=status.HTTP_401_UNAUTHORIZED,
                detail="Unauthorized: Missing or invalid x-sync-secret header."
            )


def _safe_endpoint_label(raw_url: str) -> str:
    """Masks non-localhost endpoint hosts so private deployment URLs aren't leaked publicly."""
    parsed = urlparse(raw_url or "")
    host = (parsed.hostname or "").lower()
    if host in ("localhost", "127.0.0.1"):
        return raw_url
    return f"{parsed.scheme}://[PRIVATE_ENDPOINT]" if parsed.scheme else "[UNCONFIGURED]"


@router.get("/status")
def get_training_status():
    """Returns clean curated dataset metrics, supported base models, and fine-tuning status."""
    stats = get_dataset_statistics(include_live_db=False)
    fine_tuned_active = getattr(settings, "FINE_TUNED_MODEL_ENABLED", False)
    fine_tuned_url = getattr(settings, "FINE_TUNED_MODEL_URL", "http://localhost:11434/v1")
    fine_tuned_name = getattr(settings, "FINE_TUNED_MODEL_NAME", "meiyon:latest")

    return {
        "status": "ready",
        "dataset_statistics": stats,
        "supported_base_models": SUPPORTED_BASE_MODELS,
        "default_base_model": DEFAULT_BASE_MODEL,
        "fine_tuned_runtime": {
            "enabled": fine_tuned_active,
            "endpoint_url": _safe_endpoint_label(fine_tuned_url),
            "model_name": fine_tuned_name
        },
        "colab_notebook_path": "notebooks/meiyon_unsloth_finetuning.ipynb",
        "quick_links": {
            "colab_badge": "https://colab.research.google.com/github/Mohilc/meiyonpersonalai/blob/main/notebooks/meiyon_unsloth_finetuning.ipynb",
            "unsloth_repo": "https://github.com/unslothai/unsloth"
        }
    }


@router.post("/export")
def trigger_dataset_export(
    include_live_db: bool = Query(True, description="Include sanitized SQLite profile, memories, and tasks"),
    x_sync_secret: Optional[str] = Header(None)
):
    """
    Generates fresh Alpaca, ShareGPT, Llama-3, and Train/Val instruction datasets.
    Protected via x-sync-secret header to safeguard local database exports.
    """
    _verify_training_secret(x_sync_secret)
    try:
        results = export_dataset_files(include_live_db=include_live_db)
        stats = get_dataset_statistics(include_live_db=include_live_db)
        return {
            "success": True,
            "message": f"Successfully exported {stats['total_samples']} clean training samples.",
            "exported_files": results,
            "statistics": stats
        }
    except Exception as e:
        logger.error("Dataset export error: %s", str(e))
        raise HTTPException(status_code=500, detail="Failed to export training dataset.")


@router.get("/dataset")
def download_dataset(
    format: Literal["alpaca", "sharegpt", "llama3"] = Query("alpaca"),
    include_live_db: bool = Query(False, description="Include SQLite memories/tasks (requires x-sync-secret header)"),
    x_sync_secret: Optional[str] = Header(None)
):
    """
    Downloads the training dataset. By default returns ONLY sanitized curated scenarios;
    setting include_live_db=true requires x-sync-secret authentication.
    """
    if include_live_db:
        _verify_training_secret(x_sync_secret)

    samples = generate_full_dataset(include_live_db=include_live_db, sanitize_pii=True)
    if format == "alpaca":
        return JSONResponse(content=convert_to_alpaca(samples))
    elif format == "sharegpt":
        return JSONResponse(content=convert_to_sharegpt(samples))
    return JSONResponse(content=convert_to_llama3_text(samples))


@router.post("/export-rl")
def trigger_rl_dataset_export(
    include_live_db: bool = Query(True, description="Include sanitized SQLite RL replay episodes"),
    x_sync_secret: Optional[str] = Header(None),
):
    """Exports DPO preference pairs and GRPO verifiable prompts for Unsloth reinforcement fine-tuning."""
    _verify_training_secret(x_sync_secret)
    try:
        res = export_rl_datasets(include_live_db=include_live_db)
        return {"success": True, **res}
    except Exception as e:
        logger.error("RL dataset export error: %s", str(e))
        raise HTTPException(status_code=500, detail="Failed to export RL datasets.")


@router.get("/rl-dataset")
def download_rl_dataset(
    format: Literal["dpo", "grpo"] = Query("dpo"),
    include_live_db: bool = Query(False, description="Include SQLite RL trajectories (requires x-sync-secret)"),
    x_sync_secret: Optional[str] = Header(None),
):
    """Downloads DPO preference pairs or GRPO verifiable RL prompts."""
    if include_live_db:
        _verify_training_secret(x_sync_secret)
    if format == "grpo":
        return JSONResponse(content=build_grpo_dataset(include_live_db=include_live_db, sanitize_pii=True))
    return JSONResponse(content=build_dpo_preference_dataset(include_live_db=include_live_db, sanitize_pii=True))
