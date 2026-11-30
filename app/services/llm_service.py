"""LLM Orchestration Service for MeiyonGate Rust Gateway, NVIDIA NIM Pool & Local Fallback."""
import time
import logging
from typing import Optional, List, Dict, Any
import httpx

from app.config import settings

logger = logging.getLogger(__name__)

_GATEWAY_HEALTH_CACHE: Dict[str, Any] = {"ok": False, "checked_at": 0.0}


def is_meiyongate_available(force: bool = False) -> bool:
    """Checks whether MeiyonGate Rust LLM Gateway is reachable (15s cached sub-second probe)."""
    if not getattr(settings, "MEIYONGATE_ENABLED", False):
        return False
    now = time.time()
    if not force and (now - _GATEWAY_HEALTH_CACHE["checked_at"]) < 15.0:
        return bool(_GATEWAY_HEALTH_CACHE["ok"])
    base = (getattr(settings, "MEIYONGATE_URL", "") or "").rstrip("/")
    if not base:
        return False
    health_url = base[:-3] + "/health" if base.endswith("/v1") else f"{base}/health"
    ok = False
    try:
        with httpx.Client(timeout=0.35) as client:
            resp = client.get(health_url)
            ok = resp.status_code == 200
    except Exception:
        ok = False
    _GATEWAY_HEALTH_CACHE["ok"] = ok
    _GATEWAY_HEALTH_CACHE["checked_at"] = now
    return ok

def generate_contextual_fallback(prompt: str, candidate_name: str = "Mohil") -> str:
    """
    Generates an intelligent, warm, human-friendly conversational response
    grounded in Mohil's profile, learned preferences, and domain context.
    """
    clean_p = prompt.strip().lower()
    display_name = candidate_name

    # Adapt dynamically to learned user preferences
    try:
        from app.services import learning_service
        name_mem = learning_service.get_memory_by_key("preferred_name")
        if name_mem and name_mem.content:
            import re
            m = re.search(r"Address the user as ([a-zA-Z0-9_\-]+)", name_mem.content)
            if m:
                display_name = m.group(1)
    except Exception:
        pass
    
    if any(w in clean_p for w in ("hi", "hello", "hey", "good morning", "good evening", "how are you", "what's up")):
        return (
            f"Hey {display_name}! All set here — want me to check mail, verify a company, post on LinkedIn, or set a reminder?"
        )

    if any(w in clean_p for w in ("tired", "exhausted", "stressed", "overwhelmed", "busy")):
        return (
            f"Fair enough, {display_name} — pick the top one thing on your plate and I'll handle or schedule the rest."
        )

    if any(w in clean_p for w in ("remind", "reminder", "alarm", "schedule alert")):
        return (
            f"Drop the task and time (e.g. `/remind in 30m check battery`) and I'll ping you right on schedule."
        )
        
    if any(w in clean_p for w in ("drone", "uav", "telemetry", "yolo", "vision", "robotics")):
        return (
            f"Got it, {display_name} — share the bottleneck (FPS, TensorRT export, or telemetry loop) and we'll fix it fast."
        )
        
    if any(w in clean_p for w in ("email", "mail", "gmail", "inbox", "message", "recruiter email")):
        try:
            from app.services import mcp_service
            recent = mcp_service.get_active_inbox_emails(limit=3, sync_live=False)
            if recent:
                lines = [f"📬 *Here are your latest active emails, {display_name}:*"]
                for i, em in enumerate(recent, 1):
                    snip = em.body.replace("\n", " ").strip()
                    if len(snip) > 110:
                        snip = snip[:107] + "..."
                    lines.append(f"\n*{i}.* *From:* {em.sender}\n   *Subject:* {em.subject}\n   *Snippet:* _{snip}_\n   👉 Read: `/email {i}`")
                lines.append("\n👉 Reply `/email 1` to read the full body or `/emails` for all messages.")
                return "\n".join(lines)
        except Exception:
            pass

    if any(w in clean_p for w in ("attendance", "absent", "present in", "classes", "my subject")):
        try:
            from app.services import academic_service
            att = academic_service.get_attendance_summary()
            status_text = "Safe ✅" if att.is_safe else "Warning (<75%) ⚠️"
            lines = [
                f"🎓 *College Attendance Status:* *{att.overall_percentage}%* ({status_text})",
                f"• Attended: {att.total_attended} / {att.total_classes} | Absences: {att.total_absent}\n"
            ]
            for s in att.subjects[:4]:
                lines.append(f"• *{s.subject}:* {s.percentage}% ({s.attended}/{s.total_classes})")
            lines.append("\n👉 Reply `/absent <subject>` to log absence, or `/pdf` for your PDF report.")
            return "\n".join(lines)
        except Exception:
            pass

    if any(w in clean_p for w in ("internship", "job", "career", "resume", "recruit", "interview")):
        return (
            f"Career strategy is our core mission, {display_name}! "
            f"Your profile in AI, FastAPI backend engineering, and autonomous robotics places you in a strong position for 2026/2027 technical cohorts.\n\n"
            f"Would you like to review unread recruiter inquiries via `/emails`, sync your `/linkedin` activity, or discuss targeting specific research labs?"
        )
        
    return (
        f"Got it, {display_name}. Tell me the exact action or question—company lookup, mail send, LinkedIn post, or reminder—and I'll run it."
    )


def get_api_key_pool(task_type: str = "general") -> List[str]:
    """
    Returns an ordered list of active, unique NVIDIA NIM API keys for load balancing
    and instant failover across accounts.
    """
    keys: List[str] = []
    if task_type in ("reasoning", "vision"):
        candidate_keys = [
            settings.NVIDIA_REASONING_KEY,
            getattr(settings, "NVIDIA_MISTRAL_KEY", ""),
            settings.NVIDIA_VISION_KEY,
            settings.NVIDIA_GENERAL_KEY,
            getattr(settings, "NVIDIA_MUSE_KEY", ""),
            settings.AI_API_KEY
        ]
    else:
        candidate_keys = [
            settings.NVIDIA_GENERAL_KEY,
            getattr(settings, "NVIDIA_MUSE_KEY", ""),
            settings.NVIDIA_REASONING_KEY,
            getattr(settings, "NVIDIA_MISTRAL_KEY", ""),
            settings.NVIDIA_VISION_KEY,
            settings.AI_API_KEY
        ]

    for k in candidate_keys:
        clean = (k or "").strip()
        if clean and clean not in keys:
            keys.append(clean)
    return keys


def generate_completion(
    prompt: str,
    system_prompt: Optional[str] = None,
    conversation_history: Optional[List[Dict[str, str]]] = None,
    task_type: str = "general",
    max_tokens: int = 512,
    temperature: float = 0.7
) -> Optional[str]:
    """
    Executes a chat completion across the configured AI provider with multi-model
    resilience, multi-key failover, and support for multi-turn conversational history.
    """
    if settings.AI_PROVIDER != "nvidia_nim":
        return generate_contextual_fallback(prompt)

    # -1. MeiyonGate Rust LLM Gateway priority route (exact/semantic cache, circuit breaker, injection filter)
    if is_meiyongate_available():
        try:
            gw_base = settings.MEIYONGATE_URL.rstrip("/")
            gw_url = f"{gw_base}/chat/completions" if gw_base.endswith("/v1") else f"{gw_base}/v1/chat/completions"
            gw_model = "meiyon-reasoning" if task_type in ("reasoning", "vision") else "meiyon-auto"
            gw_messages: List[Dict[str, str]] = []
            if system_prompt:
                gw_messages.append({"role": "system", "content": system_prompt})
            if conversation_history:
                for turn in conversation_history[-6:]:
                    gw_messages.append({"role": turn.get("role", "user"), "content": turn.get("content", "")})
            gw_messages.append({"role": "user", "content": prompt})

            with httpx.Client(timeout=12.0) as gw_client:
                gw_resp = gw_client.post(
                    gw_url,
                    headers={
                        "Authorization": f"Bearer {getattr(settings, 'MEIYONGATE_API_KEY', 'meiyon-local-key')}",
                        "Content-Type": "application/json",
                    },
                    json={
                        "model": gw_model,
                        "messages": gw_messages,
                        "max_tokens": min(max_tokens, 1024),
                        "temperature": temperature,
                    },
                )
                if gw_resp.status_code == 200:
                    gw_data = gw_resp.json()
                    gw_choices = gw_data.get("choices", [])
                    if gw_choices:
                        gw_content = gw_choices[0].get("message", {}).get("content")
                        if gw_content and gw_content.strip():
                            return gw_content.strip()
        except Exception as e:
            _GATEWAY_HEALTH_CACHE["ok"] = False
            logger.debug("MeiyonGate route error (%s); falling back directly to NVIDIA pool.", str(e))

    # 0. Fine-Tuned Model priority check (e.g., local Ollama / vLLM / Unsloth fine-tuned model)
    if getattr(settings, "FINE_TUNED_MODEL_ENABLED", False):
        try:
            from urllib.parse import urlparse
            ft_base = settings.FINE_TUNED_MODEL_URL.rstrip("/")
            ft_parsed = urlparse(ft_base)
            ft_scheme = (ft_parsed.scheme or "").lower()
            ft_host = (ft_parsed.hostname or "").lower()
            if ft_scheme not in ("http", "https"):
                raise ValueError(f"Unsupported fine-tuned endpoint scheme '{ft_scheme}'.")
            if ft_scheme == "http" and ft_host not in ("localhost", "127.0.0.1", "::1"):
                raise ValueError("Insecure plain HTTP blocked for remote fine-tuned model URL; use HTTPS.")

            ft_url = f"{ft_base}/chat/completions"
            ft_messages: List[Dict[str, str]] = []
            if system_prompt:
                ft_messages.append({"role": "system", "content": system_prompt})
            if conversation_history:
                for turn in conversation_history[-6:]:
                    ft_messages.append({"role": turn.get("role", "user"), "content": turn.get("content", "")})
            ft_messages.append({"role": "user", "content": prompt})

            ft_payload = {
                "model": settings.FINE_TUNED_MODEL_NAME,
                "messages": ft_messages,
                "max_tokens": min(max_tokens, 1024),
                "temperature": temperature
            }
            ft_headers = {
                "Authorization": f"Bearer {getattr(settings, 'FINE_TUNED_API_KEY', 'ollama')}",
                "Content-Type": "application/json"
            }
            with httpx.Client(timeout=4.0) as ft_client:
                ft_resp = ft_client.post(ft_url, headers=ft_headers, json=ft_payload)
                if ft_resp.status_code == 200:
                    ft_data = ft_resp.json()
                    ft_choices = ft_data.get("choices", [])
                    if ft_choices:
                        content = ft_choices[0].get("message", {}).get("content")
                        if content and content.strip():
                            return content.strip()
        except Exception as e:
            logger.debug("Fine-tuned model query error: %s (falling back to cloud pool)", str(e))

    key_pool = get_api_key_pool(task_type=task_type)
    if not key_pool:
        logger.warning("No NVIDIA NIM API keys configured for task_type: %s", task_type)
        return generate_contextual_fallback(prompt)

    # Multi-model resilience order: align tasks to peak model competencies
    candidate_models: List[str] = []
    if task_type == "general":
        primary = settings.NVIDIA_GENERAL_MODEL or "nvidia/nemotron-3.5-bolt-e4b"
        candidate_models = [
            primary,
            "nvidia/nemotron-3.5-bolt-e4b",
            getattr(settings, "NVIDIA_MISTRAL_MODEL", "mistralai/mistral-large-4-1t-a52b"),
            getattr(settings, "NVIDIA_MUSE_MODEL", "meta/muse-glimmer-30b"),
            "nvidia/nemotron-3.5-lightning-30b-a3b"
        ]
    elif task_type == "vision":
        candidate_models = [
            settings.NVIDIA_VISION_MODEL or "mistralai/mistral-large-4-1t-a52b",
            getattr(settings, "NVIDIA_MISTRAL_MODEL", "mistralai/mistral-large-4-1t-a52b"),
            getattr(settings, "NVIDIA_MUSE_MODEL", "meta/muse-glimmer-30b"),
            "nvidia/nemotron-3.5-bolt-e4b"
        ]
    else:  # reasoning / deep strategy
        candidate_models = [
            settings.NVIDIA_REASONING_MODEL or "mistralai/mistral-large-4-1t-a52b",
            getattr(settings, "NVIDIA_MISTRAL_MODEL", "mistralai/mistral-large-4-1t-a52b"),
            getattr(settings, "NVIDIA_MUSE_MODEL", "meta/muse-glimmer-30b"),
            "nvidia/nemotron-3.5-bolt-e4b",
            "nvidia/nemotron-3.5-lightning-30b-a3b"
        ]

    # Deduplicate models while preserving order
    seen = set()
    models_to_try = [m for m in candidate_models if m and not (m in seen or seen.add(m))][:4]

    # Build multi-turn messages payload
    messages: List[Dict[str, str]] = []
    if system_prompt:
        messages.append({"role": "system", "content": system_prompt})
    if conversation_history:
        for turn in conversation_history[-6:]:  # keep last 6 turns for rich context
            messages.append({"role": turn.get("role", "user"), "content": turn.get("content", "")})
    messages.append({"role": "user", "content": prompt})

    url = f"{settings.NVIDIA_BASE_URL.rstrip('/')}/chat/completions"

    # Orchestrate across models and keys with automatic failover
    for model_name in models_to_try:
        # Mistral Large 4 completes in 1.7-6s; Nemotron Bolt in <1s; keep timeouts tight to maintain responsiveness
        req_timeout = 8.0 if "mistral" in model_name else (4.0 if "muse" in model_name else 6.0)
        payload = {
            "model": model_name,
            "messages": messages,
            "max_tokens": min(max_tokens, 1024),
            "temperature": temperature
        }

        for api_key in key_pool[:2]:  # try top 2 keys per model
            headers = {
                "Authorization": f"Bearer {api_key}",
                "Content-Type": "application/json"
            }
            try:
                with httpx.Client(timeout=req_timeout) as client:
                    resp = client.post(url, headers=headers, json=payload)
                    if resp.status_code == 200:
                        data = resp.json()
                        choices = data.get("choices", [])
                        if choices:
                            message = choices[0].get("message", {})
                            content = message.get("content")

                            # Fallback for reasoning models where answer is within reasoning_content
                            if not content and message.get("reasoning_content"):
                                reasoning = message.get("reasoning_content", "").strip()
                                clean_lines = [
                                    l.strip() for l in reasoning.splitlines()
                                    if l.strip() and not l.strip().startswith(("1.", "2.", "3.", "*", "-", "#"))
                                ]
                                if clean_lines:
                                    content = clean_lines[-1]
                                else:
                                    content = reasoning[-300:]

                            if content and content.strip():
                                return content.strip()
                    elif resp.status_code in (401, 403, 429):
                        # Key specific error; try next key in pool
                        logger.debug("NVIDIA NIM key error (%d) for model %s; rotating key.", resp.status_code, model_name)
                        continue
                    else:
                        logger.debug("NVIDIA NIM model %s failed (%d): %s", model_name, resp.status_code, resp.text[:120])
                        break
            except httpx.TimeoutException:
                logger.debug("NVIDIA NIM model %s timed out; switching to next model.", model_name)
                # Model itself is slow/unresponsive; break to next candidate model immediately
                break
            except Exception as e:
                logger.debug("NVIDIA NIM attempt with %s failed: %s", model_name, str(e))
                continue

    # Instant Fallback: zero waiting, seamless conversational response
    return generate_contextual_fallback(prompt)


def draft_recruiter_reply_with_ai(
    sender: str,
    subject: str,
    body: str,
    detected_intent: str,
    candidate_name: str = "Mohil",
    background_summary: str = "B.Tech in CSE with Artificial Intelligence at Mar Baselios Christian College '27"
) -> Optional[str]:
    """Generates an intelligent recruiter reply using Meta Muse Glimmer."""
    system_prompt = (
        f"You are Meiyon, an executive AI personal manager representing {candidate_name}. "
        "Draft a polite, professional, and succinct email response. "
        "Keep it under 4 sentences. Maintain 100% factual accuracy."
    )
    prompt = (
        f"Candidate: {candidate_name} ({background_summary})\n"
        f"From Recruiter: {sender}\n"
        f"Subject: {subject}\n"
        f"Intent: {detected_intent}\n"
        f"Email Content:\n{body}\n\n"
        "Draft the professional response now:"
    )
    return generate_completion(
        prompt=prompt,
        system_prompt=system_prompt,
        task_type="general",
        max_tokens=512,
        temperature=0.5
    )


def synthesize_executive_briefing_with_ai(
    priorities_text: str,
    unread_count: int,
    pending_approvals: int,
    candidate_name: str = "Mohil"
) -> Optional[str]:
    """Synthesizes high-level executive strategic guidance using Nemotron Reasoning."""
    system_prompt = (
        f"You are Meiyon, the executive strategic advisor for {candidate_name}. "
        "Provide a crisp, 2-3 sentence strategic morning briefing. "
        "Focus on execution efficiency, deadline awareness, and high-impact commitments."
    )
    prompt = (
        f"Executive: {candidate_name}\n"
        f"Unread Inquiries: {unread_count}\n"
        f"Pending Security Approvals: {pending_approvals}\n"
        f"Key Priorities Scheduled Today:\n{priorities_text}\n\n"
        "Synthesize the strategic daily briefing:"
    )
    return generate_completion(
        prompt=prompt,
        system_prompt=system_prompt,
        task_type="reasoning",
        max_tokens=1024,
        temperature=0.6
    )


def analyze_image_multimodal(
    image_bytes: bytes,
    prompt: str = "Describe this image in detail and extract all key insights, text, and objects.",
    image_format: str = "png",
    candidate_name: str = "Mohil"
) -> Dict[str, Any]:
    """
    Performs multimodal vision perception and reasoning across NVIDIA Super-VL 120B,
    Mistral Large 4, Meta Muse Glimmer, MeiyonGate, Gemini Vision, and Nemotron OCR v2 fallback.
    """
    import base64

    b64 = base64.b64encode(image_bytes).decode("utf-8")
    mime = f"image/{image_format.lower().replace('jpg', 'jpeg')}"
    data_url = f"data:{mime};base64,{b64}"

    multimodal_models = [
        settings.NVIDIA_VISION_MODEL or "nvidia/nemotron-3.5-super-vl-120b-a12b",
        getattr(settings, "NVIDIA_VL_FALLBACK_MODEL", "mistralai/mistral-large-4-1t-a52b"),
        getattr(settings, "NVIDIA_MISTRAL_MODEL", "mistralai/mistral-large-4-1t-a52b"),
        getattr(settings, "NVIDIA_MUSE_MODEL", "meta/muse-glimmer-30b"),
    ]
    seen = set()
    models_to_try = [m for m in multimodal_models if m and not (m in seen or seen.add(m))]

    payload_base = {
        "messages": [
            {
                "role": "user",
                "content": [
                    {"type": "text", "text": prompt},
                    {"type": "image_url", "image_url": {"url": data_url}}
                ]
            }
        ],
        "max_tokens": 1024,
        "temperature": 0.3
    }

    # 1. Try MeiyonGate first when live (benefits from centralized circuit breaker & metrics)
    if is_meiyongate_available():
        gw_base = settings.MEIYONGATE_URL.rstrip("/")
        gw_url = f"{gw_base}/chat/completions" if gw_base.endswith("/v1") else f"{gw_base}/v1/chat/completions"
        gw_payload = dict(payload_base)
        gw_payload["model"] = "meiyon-vision"
        gw_headers = {
            "Authorization": f"Bearer {getattr(settings, 'MEIYONGATE_API_KEY', 'meiyon-local-key')}",
            "Content-Type": "application/json",
            "Cache-Control": "no-cache"
        }
        try:
            with httpx.Client(timeout=25.0) as gw_client:
                resp = gw_client.post(gw_url, headers=gw_headers, json=gw_payload)
                if resp.status_code == 200:
                    data = resp.json()
                    choices = data.get("choices", [])
                    if choices:
                        msg = choices[0].get("message", {})
                        content = msg.get("content") or ""
                        reasoning = msg.get("reasoning_content") or ""
                        text_out = content.strip() if content else reasoning.strip()
                        if text_out:
                            return {
                                "status": "SUCCESS",
                                "model": data.get("model", "meiyon-vision"),
                                "analysis": text_out,
                                "reasoning_content": reasoning,
                                "format": image_format,
                                "provider": "meiyongate"
                            }
        except Exception as e:
            logger.debug("MeiyonGate vision call fallback: %s", str(e))

    # 2. Try direct NVIDIA NIM multimodal vision pool
    key_pool = get_api_key_pool(task_type="vision")
    url = f"{settings.NVIDIA_BASE_URL.rstrip('/')}/chat/completions"
    for model_name in models_to_try:
        if not key_pool:
            break
        payload = dict(payload_base)
        payload["model"] = model_name
        for api_key in key_pool[:2]:
            headers = {
                "Authorization": f"Bearer {api_key}",
                "Content-Type": "application/json"
            }
            try:
                with httpx.Client(timeout=22.0) as client:
                    resp = client.post(url, headers=headers, json=payload)
                    if resp.status_code == 200:
                        data = resp.json()
                        choices = data.get("choices", [])
                        if choices:
                            msg = choices[0].get("message", {})
                            content = msg.get("content") or ""
                            reasoning = msg.get("reasoning_content") or ""
                            text_out = content.strip() if content else reasoning.strip()
                            if text_out:
                                return {
                                    "status": "SUCCESS",
                                    "model": model_name,
                                    "analysis": text_out,
                                    "reasoning_content": reasoning,
                                    "format": image_format,
                                    "provider": "nvidia_nim"
                                }
            except Exception as e:
                logger.debug("Multimodal call to %s failed: %s", model_name, str(e))
                continue

    # 3. Try Google Gemini multimodal vision fallback
    if settings.GEMINI_API_KEY:
        gem_models = [
            getattr(settings, "GEMINI_VISION_MODEL", "gemini-3.8-flash"),
            "gemini-flash-latest",
            "gemini-omni-1.1-flash",
            "gemini-3.5-flash",
        ]
        for gm in dict.fromkeys(gem_models):
            try:
                r_gem = httpx.post(
                    f"https://generativelanguage.googleapis.com/v1beta/models/{gm}:generateContent",
                    params={"key": settings.GEMINI_API_KEY},
                    json={
                        "contents": [{
                            "parts": [
                                {"text": prompt},
                                {"inline_data": {"mime_type": mime, "data": b64}}
                            ]
                        }]
                    },
                    timeout=18.0,
                )
                if r_gem.status_code == 200:
                    cands = r_gem.json().get("candidates", [])
                    if cands:
                        parts = cands[0].get("content", {}).get("parts", [])
                        txt = "\n".join(p.get("text", "") for p in parts if isinstance(p, dict) and p.get("text")).strip()
                        if txt:
                            return {
                                "status": "SUCCESS",
                                "model": gm,
                                "analysis": txt,
                                "reasoning_content": "",
                                "format": image_format,
                                "provider": "gemini"
                            }
            except Exception as e:
                logger.debug("Gemini vision fallback %s failed: %s", gm, str(e))

    # 4. Fallback to OCR text extraction + textual analysis if direct multimodal call failed
    logger.info("Direct multimodal vision timed out or failed; falling back to Nemotron OCR pipeline.")
    return analyze_document_with_ocr(image_bytes, prompt=prompt, image_format=image_format, candidate_name=candidate_name)


def extract_text_with_ocr(image_bytes: bytes, image_format: str = "png") -> Dict[str, Any]:
    """
    Performs end-to-end optical character recognition (OCR) using NVIDIA Nemotron OCR v2.
    Extracts text blocks and full detected text from images (resumes, screenshots, documents).
    """
    import base64
    key = settings.NVIDIA_OCR_KEY or settings.NVIDIA_GENERAL_KEY
    if not key:
        return {"status": "ERROR", "error": "NVIDIA_OCR_KEY is not configured."}

    b64 = base64.b64encode(image_bytes).decode("utf-8")
    mime = f"image/{image_format.lower().replace('jpg', 'jpeg')}"
    data_url = f"data:{mime};base64,{b64}"

    url = settings.NVIDIA_OCR_URL
    headers = {
        "Authorization": f"Bearer {key}",
        "Accept": "application/json",
        "Content-Type": "application/json"
    }
    payload = {
        "input": [
            {
                "type": "image_url",
                "url": data_url
            }
        ]
    }

    try:
        with httpx.Client(timeout=15.0) as client:
            resp = client.post(url, headers=headers, json=payload)
            if resp.status_code == 200:
                data = resp.json()
                detections = []
                extracted_lines = []
                for item in data.get("data", []):
                    for det in item.get("text_detections", []):
                        text = det.get("text", "").strip()
                        if text:
                            extracted_lines.append(text)
                            detections.append(det)
                full_text = "\n".join(extracted_lines)
                return {
                    "status": "SUCCESS",
                    "model": data.get("model", settings.NVIDIA_OCR_MODEL),
                    "full_text": full_text,
                    "detections_count": len(detections),
                    "detections": detections
                }
            else:
                logger.error("Nemotron OCR v2 failed (%d): %s", resp.status_code, resp.text)
                return {
                    "status": "ERROR",
                    "status_code": resp.status_code,
                    "error": resp.text
                }
    except Exception as e:
        logger.error("Nemotron OCR v2 request exception: %s", str(e))
        return {"status": "ERROR", "error": str(e)}


def analyze_document_with_ocr(
    image_bytes: bytes,
    prompt: Optional[str] = None,
    image_format: str = "png",
    candidate_name: str = "Mohil"
) -> Dict[str, Any]:
    """
    Combines high-speed Nemotron OCR v2 text recognition with DiffusionGemma AI synthesis
    to read, analyze, and extract actionable insights from complex real-world document images.
    """
    ocr_result = extract_text_with_ocr(image_bytes=image_bytes, image_format=image_format)
    if ocr_result.get("status") != "SUCCESS":
        return ocr_result

    extracted_text = ocr_result.get("full_text", "").strip()
    if not extracted_text:
        return {
            "status": "SUCCESS",
            "full_text": "",
            "summary": "No text detected in image."
        }

    sys_prompt = (
        f"You are Meiyon, the executive AI partner for {candidate_name}. "
        "Analyze the following OCR-extracted text accurately and concisely. "
        "Highlight key details, dates, action items, or critical takeaways."
    )
    user_prompt = prompt or f"Summarize and extract the main insights from this document:\n\n{extracted_text}"
    
    analysis = generate_completion(
        prompt=user_prompt,
        system_prompt=sys_prompt,
        task_type="general",
        max_tokens=512,
        temperature=0.5
    )

    return {
        "status": "SUCCESS",
        "full_text": extracted_text,
        "analysis": analysis,
        "model": ocr_result.get("model")
    }

