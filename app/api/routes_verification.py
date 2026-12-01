"""FastAPI Routes for EmailAI Verification RAG.

Endpoints:
- POST /api/verification/sync-drive : Manual trigger to pull docs from Google Drive & update Supabase pgvector.
- POST /api/verification/verify     : Fast live message verification test endpoint.
- GET  /api/verification/status     : Health, stats, and vector count.
"""
import os
import hmac
import logging
from typing import Optional, Dict, Any, List
from fastapi import APIRouter, HTTPException, Header, status
from pydantic import BaseModel, Field

from app.config import settings
from app.services import rag_jev_service, verification_rag

logger = logging.getLogger(__name__)

router = APIRouter(prefix="/api/verification", tags=["Verification RAG"])


class SyncDriveRequest(BaseModel):
    folder_id: Optional[str] = Field(None, description="Optional override for Google Drive folder ID")


class VerificationRequest(BaseModel):
    sender_email: str = Field(..., description="Email address of the sender")
    domain: Optional[str] = Field(None, description="Optional domain extracted from sender or link")
    message_text: Optional[str] = Field(None, description="Message body or snippet to inspect for phishing")
    source_platform: str = Field("Email", description="Originating channel: 'Email' or 'LinkedIn'")


class VerificationResponse(BaseModel):
    matched_entities: List[str] = Field(default_factory=list)
    domain_trust_signals: List[str] = Field(default_factory=list)
    risk_flags: List[str] = Field(default_factory=list)
    confidence_score: float = Field(0.0)
    source_platform: str = "Email"
    elapsed_ms: float = 0.0


def _check_sync_authorization(x_sync_secret: Optional[str] = Header(None)):
    """Verifies that the caller has provided the correct sync secret via header."""
    expected_secret = getattr(settings, "VERIFICATION_SYNC_SECRET", "") or os.environ.get("VERIFICATION_SYNC_SECRET", "").strip()
    if expected_secret == "meiyon-verification-sync-secret-key":
        logger.warning("VERIFICATION_SYNC_SECRET is using the default fallback value; override it in production .env.")
    if expected_secret:
        provided = x_sync_secret or ""
        if not hmac.compare_digest(provided.encode("utf-8"), expected_secret.encode("utf-8")):
            raise HTTPException(
                status_code=status.HTTP_401_UNAUTHORIZED,
                detail="Unauthorized: Invalid or missing verification sync secret header."
            )


@router.post("/sync-drive", summary="Trigger Google Drive Document Sync & pgvector Upsert")
def sync_drive(
    req: Optional[SyncDriveRequest] = None,
    x_sync_secret: Optional[str] = Header(None)
):
    """
    On-demand indexing trigger.
    Reads verified allowlists, recruiter directories, and scam patterns from Google Drive
    and incrementally upserts them into the Supabase pgvector store.
    
    Protected via VERIFICATION_SYNC_SECRET (x-sync-secret header).
    """
    _check_sync_authorization(x_sync_secret)
    folder_id = req.folder_id if req else None

    logger.info("Initiating manual verification sync from Google Drive...")
    try:
        res = verification_rag.sync_drive_documents(folder_id=folder_id)
        return {
            "success": True,
            "message": "Google Drive verification documents indexed successfully.",
            "details": res
        }
    except Exception as e:
        logger.error("Error during verification sync: %s", str(e))
        raise HTTPException(status_code=500, detail="Verification sync failed due to an internal error.")


@router.post("/verify", response_model=VerificationResponse, summary="Fast Live Message Verification")
def verify_message(req: VerificationRequest):
    """
    Fast live sender verification tool.
    Queries ONLY the Supabase pgvector index (never Google Drive live).
    Evaluates enterprise ATS allowlists, recruiter directories, and known scam patterns.
    """
    result = verification_rag.verify_sender_context(
        sender_email=req.sender_email,
        domain=req.domain,
        message_text=req.message_text,
        source_platform=req.source_platform
    )
    return VerificationResponse(**result)


@router.get("/status", summary="Verification Index Telemetry & Status")
def verification_status():
    """Returns current vector count, Supabase pgvector connection state, and cache statistics."""
    stats = verification_rag.get_index_stats()
    return {
        "service": "EmailAI Verification RAG",
        "status": "ONLINE",
        "telemetry": stats
    }


class RagJevRequest(BaseModel):
    query: str = Field(..., min_length=1, max_length=1000)
    sender_email: Optional[str] = None
    domain: Optional[str] = None
    message_text: Optional[str] = None
    verify_external: bool = False
    top_k: int = Field(default=5, ge=1, le=20)


@router.post("/rag-jev", summary="Hybrid RAG + Joint Evidence Verification (JEV)")
def run_rag_jev_verification(req: RagJevRequest):
    """
    Runs Hybrid Vector+Lexical RAG across Emails, LinkedIn, Memories, Tasks, Jobs & pgvector,
    jointly cross-verifying claims across local grounding, security trust, and optional web/DNS.
    """
    return rag_jev_service.joint_evidence_verify(
        query=req.query,
        sender_email=req.sender_email,
        domain=req.domain,
        message_text=req.message_text,
        verify_external=req.verify_external,
        top_k=req.top_k,
    )


@router.get("/rag-jev/stats", summary="RAG + JEV Corpus Telemetry")
def get_rag_jev_stats():
    """Returns live counts of indexed documents available for Hybrid RAG retrieval."""
    corpus = rag_jev_service.collect_rag_corpus(limit_per_source=50)
    counts: Dict[str, int] = {}
    for d in corpus:
        counts[d["source_type"]] = counts.get(d["source_type"], 0) + 1
    return {"status": "ONLINE", "total_documents": len(corpus), "by_source": counts}
