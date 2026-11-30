"""Multimodal Vision & Voice Recognition Engine for Meiyon Personal AI Manager."""
import base64
import importlib.util
import io
import logging
import os
import tempfile
from pathlib import Path
from typing import Any, Dict, List, Optional, Tuple
from urllib.parse import urljoin

import httpx
from PIL import Image, ImageOps

from app.config import DATA_DIR, settings
from app.services import audit_service, communication_service, llm_service, profile_service
from app.services.autofill.security import validate_external_url

logger = logging.getLogger(__name__)

MAX_IMAGE_BYTES = 10 * 1024 * 1024   # 10 MB cap
MAX_AUDIO_BYTES = 15 * 1024 * 1024   # 15 MB cap
MAX_IMAGE_DIMENSION = 1920

AUDIO_MIME_BY_EXT: Dict[str, str] = {
    ".wav": "audio/wav",
    ".mp3": "audio/mp3",
    ".ogg": "audio/ogg",
    ".oga": "audio/ogg",
    ".opus": "audio/ogg",
    ".webm": "audio/webm",
    ".m4a": "audio/mp4",
    ".mp4": "audio/mp4",
    ".aac": "audio/aac",
    ".flac": "audio/flac",
}


def normalize_audio_mime(filename: Optional[str] = None, content_type: Optional[str] = None) -> str:
    """Normalizes uploaded/recorded audio filenames and headers to a standard MIME type."""
    if content_type:
        base_ct = content_type.split(";", 1)[0].strip().lower()
        if base_ct in ("audio/x-wav", "audio/wave"):
            return "audio/wav"
        if base_ct in ("audio/mpeg", "audio/mp3"):
            return "audio/mp3"
        if base_ct in ("audio/ogg", "application/ogg"):
            return "audio/ogg"
        if base_ct in ("audio/x-m4a", "audio/mp4"):
            return "audio/mp4"
        if base_ct.startswith("audio/"):
            return base_ct

    if filename:
        ext = Path(filename).suffix.lower()
        if ext in AUDIO_MIME_BY_EXT:
            return AUDIO_MIME_BY_EXT[ext]
    return "audio/ogg"


def _fetch_safe_remote_bytes(
    url: str,
    max_bytes: int,
    auth: Optional[Tuple[str, str]] = None,
    headers: Optional[Dict[str, str]] = None,
) -> Tuple[bytes, str]:
    """Downloads an external image or audio resource with SSRF validation, manual redirect hops, and size caps."""
    current_url = url.strip()
    with httpx.Client(timeout=httpx.Timeout(15.0, connect=5.0), follow_redirects=False) as client:
        for _ in range(4):
            ok, reason = validate_external_url(current_url)
            if not ok:
                raise ValueError(f"Blocked unsafe media URL: {reason}")
            with client.stream("GET", current_url, auth=auth, headers=headers or {}) as resp:
                if resp.status_code in (301, 302, 303, 307, 308):
                    loc = resp.headers.get("location")
                    if not loc:
                        raise ValueError("Redirect missing Location header.")
                    current_url = urljoin(current_url, loc)
                    continue
                if resp.status_code != 200:
                    raise ValueError(f"Media download failed with HTTP {resp.status_code}.")

                content_type = resp.headers.get("content-type", "")
                chunks: List[bytes] = []
                total = 0
                for chunk in resp.iter_bytes(chunk_size=65536):
                    total += len(chunk)
                    if total > max_bytes:
                        raise ValueError(f"Media exceeds maximum allowed limit ({max_bytes // (1024 * 1024)} MB).")
                    chunks.append(chunk)
                return b"".join(chunks), content_type
    raise ValueError("Exceeded maximum redirect hops while fetching media.")


def resolve_media_source(
    source: str,
    kind: str = "image",
) -> Tuple[bytes, str]:
    """
    Resolves a media input passed by an agent tool or API endpoint:
    - data:<mime>;base64,<payload>
    - http(s)://... (SSRF-validated)
    - Safe file inside DATA_DIR (path-jailed)
    """
    raw = (source or "").strip()
    max_bytes = MAX_AUDIO_BYTES if kind == "audio" else MAX_IMAGE_BYTES
    if not raw:
        raise ValueError(f"Empty {kind} source.")

    if raw.startswith("data:"):
        header, _, b64_part = raw.partition(",")
        if ";base64" not in header.lower() or not b64_part:
            raise ValueError("Invalid base64 data URI.")
        mime = header[5:].split(";", 1)[0].strip().lower()
        decoded = base64.b64decode(b64_part, validate=True)
        if len(decoded) > max_bytes:
            raise ValueError(f"Decoded {kind} exceeds size limit.")
        return decoded, mime

    if raw.lower().startswith(("http://", "https://")):
        return _fetch_safe_remote_bytes(raw, max_bytes=max_bytes)

    # Path-jailed local file inside DATA_DIR only (prevents directory traversal)
    data_root = DATA_DIR.resolve()
    candidate = (data_root / raw).resolve() if not Path(raw).is_absolute() else Path(raw).resolve()
    if data_root not in candidate.parents:
        raise ValueError(f"Security restriction: local {kind} paths must reside inside the application data directory.")
    if not candidate.exists() or not candidate.is_file():
        raise FileNotFoundError(f"Media file not found inside data directory: {candidate.name}")
    file_bytes = candidate.read_bytes()
    if len(file_bytes) > max_bytes:
        raise ValueError(f"File {candidate.name} exceeds size limit.")
    inferred_mime = normalize_audio_mime(candidate.name) if kind == "audio" else f"image/{candidate.suffix.lstrip('.').lower() or 'png'}"
    return file_bytes, inferred_mime


def prepare_image_bytes(image_bytes: bytes, image_format: Optional[str] = None) -> Dict[str, Any]:
    """Validates raw image bytes with Pillow, applies EXIF orientation, and caps oversized dimensions."""
    if not image_bytes:
        raise ValueError("Uploaded image is empty.")
    if len(image_bytes) > MAX_IMAGE_BYTES:
        raise ValueError("Uploaded image exceeds 10 MB limit.")

    try:
        with Image.open(io.BytesIO(image_bytes)) as img:
            img = ImageOps.exif_transpose(img)
            img.load()
            orig_w, orig_h = img.size
            pil_fmt = (img.format or image_format or "PNG").upper()
            needs_reencode = max(orig_w, orig_h) > MAX_IMAGE_DIMENSION or pil_fmt not in ("PNG", "JPEG", "WEBP")
            if needs_reencode:
                work = img.copy()
                work.thumbnail((MAX_IMAGE_DIMENSION, MAX_IMAGE_DIMENSION), Image.Resampling.LANCZOS)
                if work.mode in ("RGBA", "P", "LA"):
                    out_fmt = "PNG"
                else:
                    work = work.convert("RGB")
                    out_fmt = "JPEG" if pil_fmt in ("JPEG", "JPG") else "PNG"
                buf = io.BytesIO()
                work.save(buf, format=out_fmt, optimize=True)
                out_bytes = buf.getvalue()
                width, height = work.size
                norm_fmt = "jpeg" if out_fmt == "JPEG" else "png"
            else:
                out_bytes = image_bytes
                width, height = orig_w, orig_h
                norm_fmt = "jpeg" if pil_fmt in ("JPEG", "JPG") else pil_fmt.lower()
            return {
                "bytes": out_bytes,
                "width": width,
                "height": height,
                "format": norm_fmt,
            }
    except Exception as e:
        raise ValueError(f"Invalid or corrupted image file: {str(e)}")


def recognize_image(
    image_bytes: bytes,
    prompt: str = "Identify and describe everything visible in this image: objects, scenes, people/roles, UI elements, diagrams, and any readable text.",
    image_format: Optional[str] = None,
    include_ocr: bool = True,
    candidate_name: Optional[str] = None,
) -> Dict[str, Any]:
    """
    Runs end-to-end visual perception & OCR recognition on an image:
    1. Normalizes & validates image via Pillow.
    2. Calls multimodal vision reasoning (Nemotron Super-VL 120B / Mistral Large 4 / Muse / MeiyonGate / Gemini).
    3. Optionally enriches with NVIDIA Nemotron OCR v2 text detections.
    4. Sanitizes output against embedded image prompt-injection payloads.
    """
    norm = prepare_image_bytes(image_bytes, image_format=image_format)
    profile_name = candidate_name or profile_service.get_profile().full_name

    vision_res = llm_service.analyze_image_multimodal(
        image_bytes=norm["bytes"],
        prompt=prompt,
        image_format=norm["format"],
        candidate_name=profile_name,
    )

    ocr_text = ""
    if include_ocr and not vision_res.get("full_text"):
        try:
            ocr_res = llm_service.extract_text_with_ocr(norm["bytes"], image_format=norm["format"])
            if ocr_res.get("status") == "SUCCESS":
                ocr_text = (ocr_res.get("full_text") or "").strip()
        except Exception:
            ocr_text = ""
    else:
        ocr_text = (vision_res.get("full_text") or "").strip()

    raw_analysis = (vision_res.get("analysis") or vision_res.get("summary") or "").strip()
    safe_analysis, analysis_flags = communication_service.sanitize_untrusted_content(raw_analysis)
    safe_ocr, ocr_flags = communication_service.sanitize_untrusted_content(ocr_text)
    all_flags = list(dict.fromkeys(analysis_flags + ocr_flags))

    status = "SUCCESS" if (vision_res.get("status") == "SUCCESS" or safe_ocr) else "ERROR"
    if status == "SUCCESS" and not safe_analysis and safe_ocr:
        safe_analysis = f"Detected text in image:\n{safe_ocr}"

    audit_service.log_audit(
        action_type="VISION_IMAGE_RECOGNIZED",
        target_entity="multimodal_vision",
        details={
            "status": status,
            "model": vision_res.get("model", "unknown"),
            "dimensions": f"{norm['width']}x{norm['height']}",
            "security_flags": all_flags,
        },
        status=status,
    )

    return {
        "status": status,
        "analysis": safe_analysis or vision_res.get("error", "Unable to analyze image."),
        "detected_text": safe_ocr,
        "model": vision_res.get("model"),
        "provider": vision_res.get("provider", "nvidia_nim"),
        "width": norm["width"],
        "height": norm["height"],
        "format": norm["format"],
        "security_flags": all_flags,
    }


def _extract_gemini_audio_text(data: Dict[str, Any]) -> str:
    """Extracts spoken transcript text cleanly from Gemini generateContent responses."""
    for cand in data.get("candidates", []):
        parts = cand.get("content", {}).get("parts", [])
        chunks: List[str] = []
        for part in parts:
            if not isinstance(part, dict):
                continue
            txt = (part.get("text") or "").strip()
            if txt:
                chunks.append(txt)
                continue
            at = part.get("audioTranscription")
            if isinstance(at, dict) and (at.get("text") or "").strip():
                chunks.append(at["text"].strip())
        if chunks:
            return " ".join(chunks).strip()
    return ""


def _transcribe_via_openai_whisper(audio_bytes: bytes, mime_type: str, filename: str) -> Optional[Dict[str, Any]]:
    """Calls a configured OpenAI/Whisper-compatible ASR endpoint when WHISPER_API_URL is provided."""
    whisper_url = (getattr(settings, "WHISPER_API_URL", "") or "").strip().rstrip("/")
    if not whisper_url:
        return None
    endpoint = whisper_url if whisper_url.endswith("/transcriptions") else f"{whisper_url}/audio/transcriptions"
    api_key = (getattr(settings, "WHISPER_API_KEY", "") or settings.NVIDIA_GENERAL_KEY or "local").strip()
    model = (getattr(settings, "WHISPER_MODEL", "") or "whisper-large-v3").strip()
    try:
        with httpx.Client(timeout=20.0) as client:
            resp = client.post(
                endpoint,
                headers={"Authorization": f"Bearer {api_key}"},
                data={"model": model},
                files={"file": (filename, audio_bytes, mime_type)},
            )
            if resp.status_code == 200:
                text = (resp.json().get("text") or "").strip()
                if text:
                    return {"transcript": text, "model": model, "provider": "whisper_endpoint"}
    except Exception as e:
        logger.debug("Custom Whisper endpoint failed: %s", str(e))
    return None


def _transcribe_via_gemini(audio_bytes: bytes, mime_type: str, language_hint: Optional[str] = None) -> Optional[Dict[str, Any]]:
    """Transcribes raw audio bytes via Gemini native audio models with multi-model failover."""
    api_key = (getattr(settings, "GEMINI_API_KEY", "") or "").strip()
    if not api_key:
        return None

    primary = (getattr(settings, "GEMINI_AUDIO_MODEL", "gemini-3.5-transcribe") or "gemini-3.5-transcribe").strip()
    fallbacks = [
        m.strip()
        for m in (getattr(settings, "GEMINI_AUDIO_FALLBACK_MODELS", "") or "").split(",")
        if m.strip()
    ]
    models_to_try = list(dict.fromkeys([primary, *fallbacks]))
    audio_b64 = base64.b64encode(audio_bytes).decode("utf-8")
    lang_note = f" (primary language hint: {language_hint})" if language_hint else ""
    prompt = (
        f"Transcribe the spoken audio verbatim{lang_note}. "
        "Return only the exact spoken words. If there is only silence or background noise with no speech, reply exactly [NO_SPEECH]."
    )

    for model_name in models_to_try:
        try:
            resp = httpx.post(
                f"https://generativelanguage.googleapis.com/v1beta/models/{model_name}:generateContent",
                params={"key": api_key},
                json={
                    "contents": [{
                        "parts": [
                            {"text": prompt},
                            {"inline_data": {"mime_type": mime_type, "data": audio_b64}},
                        ]
                    }]
                },
                timeout=20.0,
            )
            if resp.status_code != 200:
                logger.debug("Gemini audio model %s returned %d", model_name, resp.status_code)
                continue
            data = resp.json()
            txt = _extract_gemini_audio_text(data)
            if txt == "[NO_SPEECH]" or (not txt and data.get("candidates")):
                return {"transcript": "", "model": model_name, "provider": "gemini_audio", "empty_speech": True}
            if txt:
                return {"transcript": txt, "model": model_name, "provider": "gemini_audio"}
        except Exception as e:
            logger.debug("Gemini audio model %s error: %s", model_name, str(e))
            continue
    return None


def _transcribe_via_local_engines(audio_bytes: bytes, mime_type: str) -> Optional[Dict[str, Any]]:
    """Optional offline fallback using SpeechRecognition on WAV input if installed."""
    if not importlib.util.find_spec("speech_recognition"):
        return None
    if mime_type != "audio/wav":
        return None
    try:
        import speech_recognition as sr  # type: ignore

        rec = sr.Recognizer()
        with sr.AudioFile(io.BytesIO(audio_bytes)) as src:
            audio = rec.record(src)
        txt = rec.recognize_sphinx(audio)
        if txt and txt.strip():
            return {"transcript": txt.strip(), "model": "pocketsphinx-local", "provider": "local_asr"}
    except Exception:
        return None
    return None


def transcribe_audio(
    audio_bytes: bytes,
    mime_type: Optional[str] = None,
    filename: Optional[str] = "voice.ogg",
    language_hint: Optional[str] = None,
) -> Dict[str, Any]:
    """
    Recognizes spoken speech from audio bytes (WAV, MP3, OGG/Opus Telegram voice notes, WebM browser mic, M4A, FLAC)
    across configured Whisper endpoints and Gemini native speech recognition models, sanitizing transcripts.
    """
    if not audio_bytes:
        raise ValueError("Audio payload is empty.")
    if len(audio_bytes) > MAX_AUDIO_BYTES:
        raise ValueError("Audio file exceeds 15 MB limit.")

    norm_mime = normalize_audio_mime(filename=filename, content_type=mime_type)
    clean_name = filename or f"voice.{norm_mime.split('/')[-1]}"

    asr_result = (
        _transcribe_via_openai_whisper(audio_bytes, norm_mime, clean_name)
        or _transcribe_via_gemini(audio_bytes, norm_mime, language_hint=language_hint)
        or _transcribe_via_local_engines(audio_bytes, norm_mime)
    )

    if not asr_result:
        audit_service.log_audit(
            action_type="VOICE_RECOGNITION_FAILED",
            target_entity="multimodal_voice",
            details={"mime_type": norm_mime, "bytes": len(audio_bytes)},
            status="ERROR",
        )
        return {
            "status": "ERROR",
            "transcript": "",
            "error": "No speech recognition provider succeeded. Configure GEMINI_API_KEY or WHISPER_API_URL.",
            "mime_type": norm_mime,
            "bytes_size": len(audio_bytes),
        }

    raw_text = (asr_result.get("transcript") or "").strip()
    safe_text, sec_flags = communication_service.sanitize_untrusted_content(raw_text)
    status = "NO_SPEECH" if asr_result.get("empty_speech") or not safe_text else "SUCCESS"

    audit_service.log_audit(
        action_type="VOICE_SPEECH_RECOGNIZED",
        target_entity="multimodal_voice",
        details={
            "status": status,
            "model": asr_result.get("model"),
            "provider": asr_result.get("provider"),
            "mime_type": norm_mime,
            "security_flags": sec_flags,
        },
        status="SUCCESS" if status in ("SUCCESS", "NO_SPEECH") else "ERROR",
    )

    return {
        "status": status,
        "transcript": safe_text,
        "model": asr_result.get("model"),
        "provider": asr_result.get("provider"),
        "mime_type": norm_mime,
        "bytes_size": len(audio_bytes),
        "security_flags": sec_flags,
    }


def run_agent_with_image(
    image_bytes: bytes,
    user_prompt: str = "",
    image_format: Optional[str] = None,
    platform: str = "web",
    session_id: str = "default",
) -> Dict[str, Any]:
    """
    Processes an uploaded/received image through Vision + OCR recognition, then invokes
    Meiyon's autonomous agent so visual insights can trigger tasks, reminders, emails, or fraud checks.
    """
    clean_ask = (user_prompt or "").strip() or (
        "Analyze what you see in this image and tell me any useful actions, text, objects, or insights."
    )
    vision = recognize_image(image_bytes=image_bytes, prompt=clean_ask, image_format=image_format, include_ocr=True)
    if vision["status"] != "SUCCESS":
        return {"status": "ERROR", "vision": vision, "reply": vision["analysis"]}

    from app.services import agent_service

    ocr_block = f"\nExtracted Text (OCR):\n{vision['detected_text']}" if vision.get("detected_text") else ""
    combined_prompt = (
        f"{clean_ask}\n\n"
        f"[ATTACHED IMAGE PERCEPTION ({vision['width']}x{vision['height']} {vision['format']}, model={vision.get('model')})]\n"
        f"Visual Recognition:\n{vision['analysis']}"
        f"{ocr_block}"
    )

    reply: Optional[str] = None
    if agent_service.is_agent_available():
        reply = agent_service.run_agent(combined_prompt, platform=platform, session_id=session_id)

    if not reply:
        parts = [f"👁️ *Image Recognized* ({vision['width']}×{vision['height']} {vision['format'].upper()}):\n{vision['analysis']}"]
        if vision.get("detected_text") and vision["detected_text"] not in vision["analysis"]:
            parts.append(f"📝 *Detected Text:*\n{vision['detected_text'][:800]}")
        reply = "\n\n".join(parts)

    return {"status": "SUCCESS", "vision": vision, "reply": reply}


def run_agent_with_voice(
    audio_bytes: bytes,
    mime_type: Optional[str] = None,
    filename: Optional[str] = "voice.ogg",
    extra_text: str = "",
    platform: str = "web",
    sender_id: str = "",
    session_id: str = "web-voice",
    execute_agent: bool = True,
) -> Dict[str, Any]:
    """
    Transcribes incoming voice/audio via Speech-to-Text and routes the recognized command/request
    through Meiyon's messaging router or autonomous LangChain agent.
    """
    asr = transcribe_audio(audio_bytes=audio_bytes, mime_type=mime_type, filename=filename)
    if asr["status"] != "SUCCESS":
        msg = (
            "🎤 I didn't hear clear speech in that voice clip. Try speaking a bit closer to the mic or typing it out."
            if asr["status"] == "NO_SPEECH"
            else f"⚠️ Voice recognition failed: {asr.get('error', 'unknown error')}"
        )
        return {"status": asr["status"], "voice": asr, "transcript": "", "reply": msg, "executed": False}

    transcript = asr["transcript"]
    effective_text = f"{transcript} {extra_text}".strip() if extra_text.strip() else transcript

    reply: Optional[str] = None
    if execute_agent:
        if platform in ("telegram", "whatsapp") and sender_id:
            from app.services import messaging_bot_service

            reply = messaging_bot_service.handle_incoming_text(
                sender_id=sender_id,
                platform=platform,
                text=effective_text,
            )
        else:
            from app.services import agent_service

            if agent_service.is_agent_available():
                reply = agent_service.run_agent(effective_text, platform=platform, session_id=session_id)
            if not reply:
                reply = llm_service.generate_contextual_fallback(effective_text)

    return {
        "status": "SUCCESS",
        "voice": asr,
        "transcript": transcript,
        "reply": reply or transcript,
        "executed": execute_agent,
    }
