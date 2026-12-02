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


from fastapi import File, Form, UploadFile
from app.services import llm_service, multimodal_service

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


@router.post("/vision/recognize")
async def recognize_uploaded_image(
    file: Optional[UploadFile] = File(None),
    image_url: Optional[str] = Form(None),
    prompt: Optional[str] = Form(None),
    include_ocr: bool = Form(True),
):
    """Sees and recognizes objects, scenes, diagrams, and text in an uploaded image or safe external URL."""
    try:
        if file is not None:
            contents = await file.read(multimodal_service.MAX_IMAGE_BYTES + 1)
            if len(contents) > multimodal_service.MAX_IMAGE_BYTES:
                raise HTTPException(status_code=413, detail="Uploaded image exceeds 10 MB size limit.")
            fmt = file.filename.split(".")[-1] if file.filename and "." in file.filename else None
        elif image_url and image_url.strip():
            contents, ctype = multimodal_service.resolve_media_source(image_url.strip(), kind="image")
            fmt = ctype.split("/")[-1] if "/" in ctype else None
        else:
            raise HTTPException(status_code=400, detail="Provide either an image file upload or image_url.")

        ask = (prompt or "").strip() or (
            "Identify and describe everything visible in this image: objects, scenes, UI elements, diagrams, and readable text."
        )
        return multimodal_service.recognize_image(
            image_bytes=contents,
            prompt=ask,
            image_format=fmt,
            include_ocr=include_ocr,
        )
    except HTTPException:
        raise
    except ValueError as e:
        raise HTTPException(status_code=400, detail=str(e))


@router.post("/voice/recognize")
async def recognize_uploaded_voice(
    file: Optional[UploadFile] = File(None),
    audio_url: Optional[str] = Form(None),
    language_hint: Optional[str] = Form(None),
    execute_agent: bool = Form(True),
    session_id: str = Form("web-voice"),
):
    """Recognizes spoken speech from an uploaded audio clip or safe URL and optionally executes the Meiyon agent."""
    try:
        if file is not None:
            contents = await file.read(multimodal_service.MAX_AUDIO_BYTES + 1)
            if len(contents) > multimodal_service.MAX_AUDIO_BYTES:
                raise HTTPException(status_code=413, detail="Uploaded audio exceeds 15 MB size limit.")
            fname = file.filename or "voice.webm"
            mime = file.content_type
        elif audio_url and audio_url.strip():
            contents, mime = multimodal_service.resolve_media_source(audio_url.strip(), kind="audio")
            fname = "voice_remote"
        else:
            raise HTTPException(status_code=400, detail="Provide either an audio file upload or audio_url.")

        if execute_agent:
            return multimodal_service.run_agent_with_voice(
                audio_bytes=contents,
                mime_type=mime,
                filename=fname,
                platform="web",
                session_id=session_id,
                execute_agent=True,
            )
        asr = multimodal_service.transcribe_audio(
            audio_bytes=contents,
            mime_type=mime,
            filename=fname,
            language_hint=language_hint,
        )
        return {"status": asr["status"], "voice": asr, "transcript": asr.get("transcript", ""), "reply": None, "executed": False}
    except HTTPException:
        raise
    except ValueError as e:
        raise HTTPException(status_code=400, detail=str(e))


@router.post("/agent/chat/multimodal")
async def chat_with_multimodal_agent(
    message: str = Form(""),
    session_id: str = Form("web-agent"),
    image: Optional[UploadFile] = File(None),
    audio: Optional[UploadFile] = File(None),
):
    """Unified Text + Image Vision + Voice Recognition endpoint for Meiyon's Web Assistant."""
    from app.services import agent_service

    text_part = (message or "").strip()
    transcript = ""
    media_used = []

    try:
        if audio is not None:
            audio_bytes = await audio.read(multimodal_service.MAX_AUDIO_BYTES + 1)
            if len(audio_bytes) > multimodal_service.MAX_AUDIO_BYTES:
                raise HTTPException(status_code=413, detail="Uploaded audio exceeds 15 MB size limit.")
            if audio_bytes:
                asr = multimodal_service.transcribe_audio(
                    audio_bytes=audio_bytes,
                    mime_type=audio.content_type,
                    filename=audio.filename or "voice.webm",
                )
                media_used.append("voice")
                if asr["status"] != "SUCCESS" and not text_part:
                    return {
                        "reply": (
                            "🎤 I couldn't catch clear speech in that recording. Please speak closer or type your prompt."
                            if asr["status"] == "NO_SPEECH"
                            else f"⚠️ Voice recognition failed: {asr.get('error', 'unknown error')}"
                        ),
                        "transcript": "",
                        "vision_summary": None,
                        "detected_text": None,
                        "media_used": media_used,
                        "session_id": session_id,
                    }
                transcript = asr.get("transcript", "").strip()
                if transcript:
                    text_part = f"{transcript} {text_part}".strip() if text_part else transcript

        if image is not None:
            img_bytes = await image.read(multimodal_service.MAX_IMAGE_BYTES + 1)
            if len(img_bytes) > multimodal_service.MAX_IMAGE_BYTES:
                raise HTTPException(status_code=413, detail="Uploaded image exceeds 10 MB size limit.")
            if img_bytes:
                fmt = image.filename.split(".")[-1] if image.filename and "." in image.filename else None
                media_used.append("image")
                res = multimodal_service.run_agent_with_image(
                    image_bytes=img_bytes,
                    user_prompt=text_part,
                    image_format=fmt,
                    platform="web",
                    session_id=session_id,
                )
                vision = res.get("vision", {})
                return {
                    "reply": res.get("reply"),
                    "transcript": transcript or None,
                    "vision_summary": vision.get("analysis"),
                    "detected_text": vision.get("detected_text") or None,
                    "media_used": media_used,
                    "session_id": session_id,
                }

        if not text_part:
            raise HTTPException(status_code=400, detail="Provide a message, image, or voice recording.")

        reply = None
        trace = None
        if agent_service.is_agent_available():
            reply = agent_service.run_agent(text_part, platform="web", session_id=session_id)
            from app.services import multi_agent_service
            trace = multi_agent_service.get_last_workflow_trace(session_id)
        return {
            "reply": reply or llm_service.generate_contextual_fallback(text_part),
            "transcript": transcript or None,
            "vision_summary": None,
            "detected_text": None,
            "media_used": media_used or ["text"],
            "session_id": session_id,
            "primary_agent": trace.get("primary_agent") if trace else None,
            "agents_involved": trace.get("agents_involved", []) if trace else [],
            "handoffs": trace.get("handoffs", []) if trace else [],
        }
    except HTTPException:
        raise
    except ValueError as e:
        raise HTTPException(status_code=400, detail=str(e))


class AgentChatRequest(BaseModel):
    message: str
    conversation_history: Optional[List[dict]] = None
    session_id: str = "default"


class AgentWorkflowRequest(BaseModel):
    message: str
    preferred_agent: Optional[str] = None
    conversation_history: Optional[List[dict]] = None
    session_id: str = "default"


class DirectEmailSendRequest(BaseModel):
    to_email: str
    subject: str
    body: str


class DirectLinkedInPublishRequest(BaseModel):
    text: str
    visibility: str = "PUBLIC"


class MCPConfigUpdateRequest(BaseModel):
    gmail_address: Optional[str] = None
    gmail_app_password: Optional[str] = None
    linkedin_li_at_cookie: Optional[str] = None
    zapier_gmail_mcp_url: Optional[str] = None
    zapier_linkedin_mcp_url: Optional[str] = None
    persist_env: bool = True


@router.post("/emails/send")
def send_direct_email(payload: DirectEmailSendRequest):
    """Directly sends an email requested explicitly by the user via Gmail MCP / SMTP."""
    import json
    from mcp_servers import gmail_server
    res_raw = gmail_server.send_email(
        to=payload.to_email.strip(),
        subject=payload.subject.strip(),
        body=payload.body.strip(),
        approved=True
    )
    res = json.loads(res_raw)
    audit_service.log_audit(
        action_type="USER_DIRECT_EMAIL_SENT",
        target_entity="email_message",
        details={"to": payload.to_email, "subject": payload.subject, "status": res.get("status"), "mode": res.get("mode")},
        status="SUCCESS" if res.get("status") in ("SENT", "SENT_SIMULATED") else "FAILED"
    )
    if res.get("status") in ("VALIDATION_ERROR", "ERROR"):
        raise HTTPException(status_code=400, detail=res.get("error", "Email dispatch failed"))
    return res


@router.post("/linkedin/publish")
def publish_direct_linkedin_post(payload: DirectLinkedInPublishRequest):
    """Directly publishes a LinkedIn post explicitly authored/approved by the user."""
    import json
    from mcp_servers import linkedin_server
    res_raw = linkedin_server.publish_post(
        text=payload.text.strip(),
        visibility=payload.visibility.upper(),
        approved=True
    )
    res = json.loads(res_raw)
    audit_service.log_audit(
        action_type="USER_DIRECT_LINKEDIN_POST",
        target_entity="linkedin_post",
        details={"status": res.get("status"), "mode": res.get("mode"), "preview": payload.text[:100]},
        status="SUCCESS" if res.get("status") == "POSTED" else "FAILED"
    )
    if res.get("status") in ("VALIDATION_ERROR", "ERROR", "AUTH_REQUIRED"):
        raise HTTPException(status_code=400, detail=res.get("error", "LinkedIn publish failed"))
    return res


@router.post("/mcp/config")
def update_mcp_runtime_config(payload: MCPConfigUpdateRequest):
    """Updates runtime & persisted Gmail/LinkedIn MCP credentials without restarting the server."""
    from app.config import settings, persist_env_vars
    from mcp_servers import gmail_server, linkedin_server
    updated_fields = []
    env_updates = {}
    if payload.gmail_address is not None and payload.gmail_address.strip():
        val = payload.gmail_address.strip()
        settings.GMAIL_ADDRESS = val
        gmail_server.GMAIL_ADDRESS = val
        env_updates["GMAIL_ADDRESS"] = val
        updated_fields.append("gmail_address")
    if payload.gmail_app_password is not None and payload.gmail_app_password.strip():
        val = payload.gmail_app_password.strip()
        settings.GMAIL_APP_PASSWORD = val
        gmail_server.GMAIL_APP_PASSWORD = val
        env_updates["GMAIL_APP_PASSWORD"] = val
        updated_fields.append("gmail_app_password")
    if payload.linkedin_li_at_cookie is not None and payload.linkedin_li_at_cookie.strip():
        val = linkedin_server._normalize_li_at(payload.linkedin_li_at_cookie)
        settings.LINKEDIN_LI_AT_COOKIE = val
        linkedin_server.LINKEDIN_LI_AT_COOKIE = val
        env_updates["LINKEDIN_LI_AT_COOKIE"] = val
        updated_fields.append("linkedin_li_at_cookie")
    if payload.zapier_gmail_mcp_url is not None and payload.zapier_gmail_mcp_url.strip():
        val = payload.zapier_gmail_mcp_url.strip()
        settings.ZAPIER_GMAIL_MCP_URL = val
        gmail_server.ZAPIER_GMAIL_MCP_URL = val
        gmail_server._ZAPIER_GMAIL_UNAVAILABLE = False
        env_updates["ZAPIER_GMAIL_MCP_URL"] = val
        updated_fields.append("zapier_gmail_mcp_url")
    if payload.zapier_linkedin_mcp_url is not None and payload.zapier_linkedin_mcp_url.strip():
        val = payload.zapier_linkedin_mcp_url.strip()
        settings.ZAPIER_LINKEDIN_MCP_URL = val
        linkedin_server.ZAPIER_LINKEDIN_MCP_URL = val
        linkedin_server._ZAPIER_LINKEDIN_UNAVAILABLE = False
        env_updates["ZAPIER_LINKEDIN_MCP_URL"] = val
        updated_fields.append("zapier_linkedin_mcp_url")

    persisted_keys = []
    if payload.persist_env and env_updates:
        persisted_keys = persist_env_vars(env_updates)

    return {
        "status": "UPDATED",
        "updated_fields": updated_fields,
        "persisted_to_env": bool(persisted_keys),
    }


@router.post("/linkedin/refresh-session")
def refresh_linkedin_browser_session(timeout_seconds: int = Query(120, ge=20, le=300)):
    """Opens a visible desktop browser login window to capture a fresh LinkedIn li_at cookie."""
    from mcp_servers import linkedin_server
    res = linkedin_server.capture_linkedin_cookie_interactively(timeout_seconds=timeout_seconds)
    audit_service.log_audit(
        action_type="LINKEDIN_SESSION_REFRESH",
        target_entity="linkedin_mcp",
        details={"status": res.get("status"), "cookie_len": res.get("cookie_len")},
        status="SUCCESS" if res.get("status") == "SUCCESS" else "FAILED",
    )
    if res.get("status") != "SUCCESS":
        raise HTTPException(status_code=400, detail=res.get("error", "LinkedIn interactive session capture failed."))
    return res


@router.get("/agents")
def list_multi_agent_roster():
    """Returns Meiyon's multi-agent specialist roster, tool assignments, and recent inter-agent handoffs."""
    from app.services import multi_agent_service
    return multi_agent_service.get_multi_agent_roster()


@router.post("/agent/workflow")
def run_collaborative_agent_workflow(payload: AgentWorkflowRequest):
    """Routes work to the best specialist agent and allows inter-agent collaboration for multi-domain tasks."""
    from app.services import llm_service, multi_agent_service
    trace = multi_agent_service.run_multi_agent_workflow(
        prompt=payload.message,
        conversation_history=payload.conversation_history,
        platform="web",
        session_id=payload.session_id,
        preferred_agent=payload.preferred_agent,
        allow_offline_tool_fallback=True,
    )
    if not trace.get("reply"):
        trace["reply"] = llm_service.generate_contextual_fallback(payload.message)
    return trace


@router.post("/agent/chat")
def chat_with_langchain_agent(payload: AgentChatRequest):
    """Executes message through LangChain collaborative multi-agent network with persistent memory & tools."""
    from app.services import agent_service, llm_service, multi_agent_service
    if not agent_service.is_agent_available():
        raise HTTPException(status_code=503, detail="LangChain agent is not configured or available.")
    result = agent_service.run_agent(
        payload.message,
        conversation_history=payload.conversation_history,
        session_id=payload.session_id
    )
    trace = multi_agent_service.get_last_workflow_trace(payload.session_id)
    return {
        "reply": result or llm_service.generate_contextual_fallback(payload.message),
        "agent_available": True,
        "tools_count": len(agent_service.ALL_AGENT_TOOLS),
        "session_id": payload.session_id,
        "primary_agent": trace.get("primary_agent") if trace else None,
        "agents_involved": trace.get("agents_involved", []) if trace else [],
        "handoffs": trace.get("handoffs", []) if trace else [],
    }



