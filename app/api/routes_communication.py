"""API Routes for Email Triage, LinkedIn Assistance, and Weekly Executive Reports."""
from typing import List, Optional
from fastapi import APIRouter, HTTPException, Query
from pydantic import BaseModel

from app.models.communication import (
    EmailMessageCreate, EmailMessageResponse, EmailReplyRequest,
    LinkedInProfileGuidance, LinkedInPostDraft, LinkedInConnectionNote,
    WeeklyReportResponse
)
from app.services import communication_service, audit_service

router = APIRouter(prefix="/api/communication", tags=["Communications & Reports"])

class PostDraftRequest(BaseModel):
    topic: str = "Drone Systems & Machine Learning"

class ConnectionNoteRequest(BaseModel):
    recipient_name: str
    recipient_role: str
    company: str

# Email Triage
@router.get("/emails", response_model=List[EmailMessageResponse])
def list_emails(limit: int = Query(50)):
    return communication_service.list_email_messages(limit=limit)

@router.post("/emails/triage", response_model=EmailMessageResponse, status_code=201)
def triage_email(payload: EmailMessageCreate):
    triaged = communication_service.triage_incoming_email(payload)
    audit_service.log_audit(
        action_type="EMAIL_TRIAGED",
        target_entity="email_message",
        details={"sender": triaged.sender, "intent": triaged.detected_intent.value, "phishing_risk": triaged.phishing_risk.value},
        status="SUCCESS"
    )
    return triaged

@router.post("/emails/{email_id}/reply")
def request_reply_approval(email_id: str, payload: EmailReplyRequest):
    return communication_service.request_email_reply_approval(email_id, custom_reply=payload.custom_notes)

# LinkedIn Assistant
@router.get("/linkedin/guidance", response_model=LinkedInProfileGuidance)
def get_linkedin_guidance():
    return communication_service.generate_linkedin_guidance()

@router.post("/linkedin/post-draft", response_model=LinkedInPostDraft)
def draft_linkedin_post(payload: PostDraftRequest):
    return communication_service.generate_linkedin_post_draft(payload.topic)

@router.post("/linkedin/connection-note", response_model=LinkedInConnectionNote)
def draft_connection_note(payload: ConnectionNoteRequest):
    return communication_service.generate_linkedin_connection_note(
        recipient_name=payload.recipient_name,
        recipient_role=payload.recipient_role,
        company=payload.company
    )

# Weekly Executive Report
@router.get("/reports/weekly", response_model=WeeklyReportResponse)
def get_weekly_report():
    return communication_service.generate_weekly_report()

# ==========================================
# MCP (Model Context Protocol) Endpoints
# ==========================================
from app.models.communication import (
    MCPEmailSyncRequest, MCPEmailSyncResponse,
    MCPLinkedInSyncRequest, MCPLinkedInSyncResponse,
    LinkedInInteractionItem, MCPStatusResponse
)
from app.services import mcp_service

@router.get("/mcp/status", response_model=MCPStatusResponse)
def get_mcp_status():
    """Returns live connection health and mode for Gmail and LinkedIn MCP servers."""
    return mcp_service.get_mcp_system_status()

@router.post("/mcp/sync-emails", response_model=MCPEmailSyncResponse)
def sync_emails_via_mcp(payload: MCPEmailSyncRequest = MCPEmailSyncRequest()):
    """
    Syncs unread emails from Gmail MCP server, triaging for prompt injection,
    phishing indicators, recruiter intent, and proposed replies.
    """
    return mcp_service.sync_unread_emails_via_mcp(limit=payload.limit, query=payload.query)

@router.post("/mcp/sync-linkedin", response_model=MCPLinkedInSyncResponse)
def sync_linkedin_via_mcp(payload: MCPLinkedInSyncRequest = MCPLinkedInSyncRequest()):
    """
    Syncs recent LinkedIn recruiter messages and connection requests via LinkedIn MCP server.
    """
    return mcp_service.sync_linkedin_activity_via_mcp(limit=payload.limit)

@router.get("/linkedin/interactions", response_model=List[LinkedInInteractionItem])
def list_linkedin_interactions(limit: int = Query(50)):
    """Lists synced LinkedIn messages and connection requests."""
    return mcp_service.list_linkedin_interactions(limit=limit)

@router.post("/mcp/execute-approved/{approval_id}")
def execute_approved_mcp_action(approval_id: str):
    """
    Executes a queued external communication (Email or LinkedIn action)
    after verifying explicit human approval in the security gate.
    """
    try:
        return mcp_service.execute_approved_mcp_action(approval_id)
    except ValueError as e:
        raise HTTPException(status_code=400, detail=str(e))


from fastapi import File, UploadFile
from app.services import llm_service

MAX_OCR_IMAGE_BYTES = 10 * 1024 * 1024  # 10 MB safety cap

@router.post("/ocr/extract")
async def extract_text_ocr(file: UploadFile = File(...)):
    """Extracts text from uploaded image using NVIDIA Nemotron OCR v2."""
    contents = await file.read(MAX_OCR_IMAGE_BYTES + 1)
    if len(contents) > MAX_OCR_IMAGE_BYTES:
        raise HTTPException(status_code=413, detail="Uploaded image exceeds 10 MB size limit.")
    fmt = file.filename.split(".")[-1] if file.filename and "." in file.filename else "png"
    result = llm_service.extract_text_with_ocr(image_bytes=contents, image_format=fmt)
    return result


@router.post("/ocr/analyze")
async def analyze_document_ocr(
    file: UploadFile = File(...),
    prompt: Optional[str] = Query(None)
):
    """Performs OCR and executive AI synthesis on uploaded document or screenshot."""
    contents = await file.read(MAX_OCR_IMAGE_BYTES + 1)
    if len(contents) > MAX_OCR_IMAGE_BYTES:
        raise HTTPException(status_code=413, detail="Uploaded image exceeds 10 MB size limit.")
    fmt = file.filename.split(".")[-1] if file.filename and "." in file.filename else "png"
    result = llm_service.analyze_document_with_ocr(image_bytes=contents, prompt=prompt, image_format=fmt)
    return result


class AgentChatRequest(BaseModel):
    message: str
    conversation_history: Optional[List[dict]] = None
    session_id: str = "default"


@router.post("/agent/chat")
def chat_with_langchain_agent(payload: AgentChatRequest):
    """Executes message through LangChain autonomous agent with persistent memory & reminder tools."""
    from app.services import agent_service, llm_service
    if not agent_service.is_agent_available():
        raise HTTPException(status_code=503, detail="LangChain agent is not configured or available.")
    result = agent_service.run_agent(
        payload.message,
        conversation_history=payload.conversation_history,
        session_id=payload.session_id
    )
    return {
        "reply": result or llm_service.generate_contextual_fallback(payload.message),
        "agent_available": True,
        "tools_count": len(agent_service.ALL_AGENT_TOOLS),
        "session_id": payload.session_id
    }



