"""Webhook endpoints for Telegram and WhatsApp live messaging."""
from typing import Dict, Any, Optional
from fastapi import APIRouter, Request, Response, Form, Header, HTTPException
from fastapi.responses import PlainTextResponse

from app.config import settings
from app.services import messaging_bot_service

router = APIRouter(prefix="/api/webhooks", tags=["Messaging Webhooks"])

@router.get("/status")
def get_messaging_status():
    """Checks the status of Telegram and WhatsApp messaging connections."""
    return {
        "telegram": {
            "enabled": settings.TELEGRAM_ENABLED,
            "configured": bool(settings.TELEGRAM_BOT_TOKEN),
            "allowed_chat_id_set": bool(settings.TELEGRAM_ALLOWED_CHAT_ID)
        },
        "whatsapp": {
            "enabled": settings.WHATSAPP_ENABLED,
            "twilio_configured": bool(settings.TWILIO_ACCOUNT_SID and settings.TWILIO_AUTH_TOKEN),
            "allowed_number_set": bool(settings.WHATSAPP_ALLOWED_NUMBER)
        }
    }

@router.post("/telegram")
async def telegram_webhook(request: Request):
    """Processes incoming Telegram message webhooks (text, photo, image document, voice, and audio)."""
    data = await request.json()
    message = data.get("message", {})
    if isinstance(message, dict) and message:
        messaging_bot_service.handle_telegram_message_payload(message)

    return {"status": "OK"}


@router.post("/whatsapp")
async def whatsapp_twilio_webhook(
    From: Optional[str] = Form(None),
    Body: Optional[str] = Form(None),
    NumMedia: Optional[str] = Form("0"),
    MediaUrl0: Optional[str] = Form(None),
    MediaContentType0: Optional[str] = Form(None),
):
    """
    Processes incoming WhatsApp text, images, and voice notes from Twilio.
    Returns standard TwiML XML response.
    """
    sender = From or ""
    incoming_text = Body or ""
    try:
        has_media = int(NumMedia or "0") > 0 and bool(MediaUrl0)
    except ValueError:
        has_media = bool(MediaUrl0)

    if not sender or (not incoming_text and not has_media):
        return PlainTextResponse("<Response></Response>", media_type="text/xml")

    reply_text = messaging_bot_service.handle_whatsapp_media_or_text(
        sender=sender,
        body=incoming_text,
        media_url=MediaUrl0 if has_media else None,
        media_content_type=MediaContentType0 if has_media else None,
    )
    
    # Return TwiML response (using CDATA to safeguard special characters)
    twiml = (
        '<?xml version="1.0" encoding="UTF-8"?>\n'
        '<Response>\n'
        f'    <Message><![CDATA[{reply_text}]]></Message>\n'
        '</Response>'
    )
    return Response(content=twiml, media_type="text/xml")


@router.post("/whatsapp/send-template")
async def trigger_whatsapp_template(
    to_number: str = "whatsapp:+918590144798",
    content_sid: Optional[str] = None
):
    """Triggers outbound WhatsApp template message using Twilio Content Template SID (restricted to owner)."""
    target_clean = to_number.replace("whatsapp:", "").strip().lstrip("+")
    allowed_clean = (settings.WHATSAPP_ALLOWED_NUMBER or "+918590144798").replace("whatsapp:", "").strip().lstrip("+")
    if target_clean != allowed_clean:
        raise HTTPException(
            status_code=403,
            detail="Security restriction: Outbound messages can only be sent to the verified executive owner's WhatsApp number."
        )

    result = messaging_bot_service.dispatch_whatsapp_with_sid(
        to_number=to_number,
        content_sid=content_sid
    )
    return result


@router.post("/whatsapp/send-message")
async def trigger_whatsapp_message(
    to_number: str = Form("whatsapp:+918590144798"),
    text: str = Form(...)
):
    """Dispatches a direct text message via WhatsApp using Twilio API (restricted to owner)."""
    target_clean = to_number.replace("whatsapp:", "").strip().lstrip("+")
    allowed_clean = (settings.WHATSAPP_ALLOWED_NUMBER or "+918590144798").replace("whatsapp:", "").strip().lstrip("+")
    if target_clean != allowed_clean:
        raise HTTPException(
            status_code=403,
            detail="Security restriction: Outbound messages can only be sent to the verified executive owner's WhatsApp number."
        )

    success = messaging_bot_service.send_whatsapp_message(to_number=to_number, text=text)
    return {
        "success": success,
        "to": to_number,
        "text": text
    }


@router.post("/whatsapp/simulate")
async def simulate_whatsapp_chat(request: Request):
    """
    Simulates receiving an incoming WhatsApp message for rapid testing and diagnostics.
    Accepts JSON payload: {"from_number": "+918590144798", "message": "Hi Meiyon"}
    """
    data = await request.json()
    sender = data.get("from_number") or settings.WHATSAPP_ALLOWED_NUMBER or "+918590144798"
    incoming_text = data.get("message") or data.get("text") or ""
    
    reply = messaging_bot_service.handle_incoming_text(sender_id=sender, platform="whatsapp", text=incoming_text)
    return {
        "sender": sender,
        "incoming_message": incoming_text,
        "reply": reply
    }
