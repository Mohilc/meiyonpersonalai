//! Multimodal Vision & Voice Speech Recognition Engine (Pure Rust).

use crate::config::AppSettings;
use crate::db::Db;
use crate::gateway::GatewayState;
use crate::security::validate_external_url;
use crate::services::{audit, communication, language};
use base64::Engine as _;
use serde_json::{json, Value};
use std::path::Path;
use std::time::Duration;

pub const MAX_IMAGE_BYTES: usize = 10 * 1024 * 1024;
pub const MAX_AUDIO_BYTES: usize = 15 * 1024 * 1024;

pub fn normalize_audio_mime(filename: Option<&str>, content_type: Option<&str>) -> String {
    if let Some(ct) = content_type {
        let base = ct.split(';').next().unwrap_or("").trim().to_lowercase();
        match base.as_str() {
            "audio/x-wav" | "audio/wave" => return "audio/wav".into(),
            "audio/mpeg" | "audio/mp3" => return "audio/mp3".into(),
            "audio/ogg" | "application/ogg" => return "audio/ogg".into(),
            "audio/x-m4a" | "audio/mp4" => return "audio/mp4".into(),
            other if other.starts_with("audio/") => return other.to_string(),
            _ => {}
        }
    }
    if let Some(name) = filename {
        let ext = Path::new(name)
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_lowercase();
        match ext.as_str() {
            "wav" => return "audio/wav".into(),
            "mp3" => return "audio/mp3".into(),
            "ogg" | "oga" | "opus" => return "audio/ogg".into(),
            "webm" => return "audio/webm".into(),
            "m4a" | "mp4" => return "audio/mp4".into(),
            "aac" => return "audio/aac".into(),
            "flac" => return "audio/flac".into(),
            "amr" => return "audio/amr".into(),
            "3gp" | "3gpp" => return "audio/3gpp".into(),
            _ => {}
        }
    }
    "audio/ogg".into()
}

pub fn inspect_image_header(bytes: &[u8], fallback_fmt: Option<&str>) -> Result<(String, u32, u32), String> {
    if bytes.is_empty() {
        return Err("Uploaded image is empty.".into());
    }
    if bytes.len() > MAX_IMAGE_BYTES {
        return Err("Uploaded image exceeds 10 MB limit.".into());
    }
    // PNG signature + IHDR width/height
    if bytes.len() >= 24 && bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        let w = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
        let h = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
        return Ok(("png".into(), w, h));
    }
    // JPEG signature
    if bytes.len() >= 4 && bytes[0] == 0xFF && bytes[1] == 0xD8 {
        return Ok(("jpeg".into(), 0, 0));
    }
    // WEBP
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Ok(("webp".into(), 0, 0));
    }
    // GIF
    if bytes.len() >= 10 && (bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a")) {
        let w = u16::from_le_bytes([bytes[6], bytes[7]]) as u32;
        let h = u16::from_le_bytes([bytes[8], bytes[9]]) as u32;
        return Ok(("gif".into(), w, h));
    }
    let fmt = fallback_fmt.unwrap_or("png").trim().to_lowercase();
    if matches!(fmt.as_str(), "png" | "jpeg" | "jpg" | "webp") && bytes.len() >= 16 {
        return Ok((if fmt == "jpg" { "jpeg".into() } else { fmt }, 0, 0));
    }
    Err("Unsupported or invalid image payload.".into())
}

pub async fn resolve_media_source(
    settings: &AppSettings,
    source: &str,
    kind: &str,
) -> Result<(Vec<u8>, String), String> {
    let raw = source.trim();
    let max_bytes = if kind == "audio" { MAX_AUDIO_BYTES } else { MAX_IMAGE_BYTES };
    if raw.is_empty() {
        return Err(format!("Empty {} source.", kind));
    }

    if raw.starts_with("data:") {
        let Some((header, b64_part)) = raw.split_once(',') else {
            return Err("Invalid base64 data URI.".into());
        };
        if !header.to_lowercase().contains(";base64") || b64_part.trim().is_empty() {
            return Err("Invalid base64 data URI.".into());
        }
        let mime = header[5..].split(';').next().unwrap_or("application/octet-stream").trim().to_lowercase();
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(b64_part.trim())
            .map_err(|e| format!("Invalid base64 payload: {}", e))?;
        if decoded.len() > max_bytes {
            return Err(format!("Decoded {} exceeds size limit.", kind));
        }
        return Ok((decoded, mime));
    }

    if raw.to_lowercase().starts_with("http://") || raw.to_lowercase().starts_with("https://") {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|e| e.to_string())?;
        let mut current = validate_external_url(raw, false).map_err(|e| format!("Blocked unsafe media URL: {}", e))?;
        for _ in 0..4 {
            validate_external_url(&current, false).map_err(|e| format!("Blocked unsafe media redirect: {}", e))?;
            let parsed_u = url::Url::parse(&current).map_err(|e| e.to_string())?;
            let mut req_builder = client.get(&current);
            if parsed_u
                .host_str()
                .map(|h| h.eq_ignore_ascii_case("api.twilio.com") || h.ends_with(".twilio.com"))
                .unwrap_or(false)
                && !settings.twilio_account_sid.trim().is_empty()
                && !settings.twilio_auth_token.trim().is_empty()
            {
                req_builder = req_builder.basic_auth(
                    settings.twilio_account_sid.trim(),
                    Some(settings.twilio_auth_token.trim()),
                );
            }
            let resp = req_builder.send().await.map_err(|e| e.to_string())?;
            if resp.status().is_redirection() {
                if let Some(loc) = resp.headers().get("location").and_then(|v| v.to_str().ok()) {
                    current = url::Url::parse(&current)
                        .and_then(|u| u.join(loc))
                        .map(|u| u.to_string())
                        .map_err(|e| e.to_string())?;
                    continue;
                }
                return Err("Redirect missing Location header.".into());
            }
            if !resp.status().is_success() {
                return Err(format!("Media download failed with HTTP {}.", resp.status().as_u16()));
            }
            let ct = resp
                .headers()
                .get("content-type")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_string();
            let bytes = resp.bytes().await.map_err(|e| e.to_string())?;
            if bytes.len() > max_bytes {
                return Err("Remote media exceeds allowed byte limit.".into());
            }
            return Ok((bytes.to_vec(), ct));
        }
        return Err("Exceeded maximum redirect hops while fetching media.".into());
    }

    // Path-jailed DATA_DIR local resolution
    let data_root = settings.data_dir.canonicalize().map_err(|e| e.to_string())?;
    let p = Path::new(raw);
    let candidate = if p.is_absolute() { p.to_path_buf() } else { data_root.join(p) };
    let canon = candidate.canonicalize().map_err(|_| "Media file not found inside data directory.".to_string())?;
    if !canon.starts_with(&data_root) || !canon.is_file() {
        return Err("Security restriction: local media paths must reside inside DATA_DIR.".into());
    }
    let bytes = std::fs::read(&canon).map_err(|e| e.to_string())?;
    if bytes.len() > max_bytes {
        return Err("Local media exceeds size limit.".into());
    }
    let mime = if kind == "audio" {
        normalize_audio_mime(canon.file_name().and_then(|s| s.to_str()), None)
    } else {
        format!(
            "image/{}",
            canon.extension().and_then(|s| s.to_str()).unwrap_or("png").to_lowercase()
        )
    };
    Ok((bytes, mime))
}

pub async fn recognize_image(
    db: &Db,
    gateway: Option<&GatewayState>,
    settings: &AppSettings,
    image_bytes: &[u8],
    prompt: &str,
    image_format: Option<&str>,
) -> Value {
    let Ok((fmt, w, h)) = inspect_image_header(image_bytes, image_format) else {
        return json!({
            "status": "ERROR",
            "analysis": "Invalid or corrupted image file.",
            "detected_text": "",
            "security_flags": []
        });
    };

    let b64 = base64::engine::general_purpose::STANDARD.encode(image_bytes);
    let data_uri = format!("data:image/{};base64,{}", fmt, b64);
    let ask = if prompt.trim().is_empty() {
        "Identify and describe everything visible in this image: UI elements, objects, diagrams, and any readable text."
    } else {
        prompt.trim()
    };

    let mut analysis = String::new();
    let mut model_used = "local-vision-fallback".to_string();
    let mut provider_used = "local".to_string();

    if let Some(gw) = gateway {
        if !settings.nvidia_key_pool("vision").is_empty() {
            let messages = vec![json!({
                "role": "user",
                "content": [
                    {"type": "text", "text": ask},
                    {"type": "image_url", "image_url": {"url": data_uri}}
                ]
            })];
            if let Ok(resp) = gw.complete_internal("meiyon-vision", messages, Some(0.2), Some(500)).await {
                if let Some(txt) = resp.pointer("/choices/0/message/content").and_then(|v| v.as_str()) {
                    analysis = txt.trim().to_string();
                    model_used = resp.get("model").and_then(|v| v.as_str()).unwrap_or("meiyon-vision").to_string();
                    provider_used = "meiyongate_vision".to_string();
                }
            }
        }
    }

    if analysis.is_empty() && !settings.gemini_api_key.trim().is_empty() {
        let model = if settings.gemini_vision_model.trim().is_empty() {
            "gemini-2.5-flash"
        } else {
            &settings.gemini_vision_model
        };
        let client = reqwest::Client::builder().timeout(Duration::from_secs(20)).build().unwrap_or_default();
        if let Ok(resp) = client
            .post(format!(
                "https://generativelanguage.googleapis.com/v1beta/models/{}:generateContent?key={}",
                model, settings.gemini_api_key
            ))
            .json(&json!({
                "contents": [{
                    "parts": [
                        {"text": ask},
                        {"inline_data": {"mime_type": format!("image/{}", fmt), "data": b64}}
                    ]
                }]
            }))
            .send()
            .await
        {
            if let Ok(val) = resp.json::<Value>().await {
                if let Some(txt) = val.pointer("/candidates/0/content/parts/0/text").and_then(|v| v.as_str()) {
                    analysis = txt.trim().to_string();
                    model_used = model.to_string();
                    provider_used = "gemini_vision".to_string();
                }
            }
        }
    }

    let (safe_analysis, flags) = communication::sanitize_untrusted_content(&analysis);
    let status = if safe_analysis.is_empty() { "ERROR" } else { "SUCCESS" };

    let _ = audit::log_audit(
        db,
        "VISION_IMAGE_RECOGNIZED",
        "multimodal_vision",
        Some(&json!({
            "status": status,
            "model": model_used,
            "dimensions": format!("{}x{}", w, h),
            "security_flags": flags,
        })),
        status,
        &settings.autonomy_mode,
    );

    json!({
        "status": status,
        "analysis": if safe_analysis.is_empty() { "No vision provider configured (set NVIDIA_VISION_KEY or GEMINI_API_KEY).".to_string() } else { safe_analysis },
        "detected_text": "",
        "model": model_used,
        "provider": provider_used,
        "width": w,
        "height": h,
        "format": fmt,
        "security_flags": flags,
    })
}

async fn call_whisper_transcription(
    endpoint: &str,
    api_key: &str,
    model: &str,
    audio_bytes: &[u8],
    clean_name: &str,
    norm_mime: &str,
    language_hint: Option<&str>,
) -> Option<(String, Option<String>)> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(25))
        .build()
        .unwrap_or_default();

    for use_verbose in [true, false] {
        let Ok(part) = reqwest::multipart::Part::bytes(audio_bytes.to_vec())
            .file_name(clean_name.to_string())
            .mime_str(norm_mime)
        else {
            return None;
        };
        let mut form = reqwest::multipart::Form::new()
            .text("model", model.to_string())
            .text("response_format", if use_verbose { "verbose_json" } else { "json" }.to_string())
            .part("file", part);
        if let Some(hint) = language_hint.map(str::trim).filter(|h| !h.is_empty() && !h.eq_ignore_ascii_case("auto")) {
            let iso = language::normalize_language_label(hint).code;
            if iso != "auto" {
                form = form.text("language", iso);
            }
        }
        let mut req = client.post(endpoint).multipart(form);
        if !api_key.trim().is_empty() {
            req = req.bearer_auth(api_key.trim());
        }
        if let Ok(resp) = req.send().await {
            if resp.status().is_success() {
                if let Ok(val) = resp.json::<Value>().await {
                    if let Some(txt) = val.get("text").and_then(|v| v.as_str()) {
                        let clean = txt.trim().to_string();
                        if !clean.is_empty() {
                            let lang = val
                                .get("language")
                                .and_then(|v| v.as_str())
                                .map(|s| s.trim().to_string())
                                .filter(|s| !s.is_empty());
                            return Some((clean, lang));
                        }
                    }
                }
            }
        }
    }
    None
}

fn audio_format_tag(norm_mime: &str) -> &'static str {
    if norm_mime.contains("wav") { "wav" }
    else if norm_mime.contains("mp3") || norm_mime.contains("mpeg") { "mp3" }
    else if norm_mime.contains("mp4") || norm_mime.contains("m4a") { "mp4" }
    else if norm_mime.contains("webm") { "webm" }
    else if norm_mime.contains("flac") { "flac" }
    else if norm_mime.contains("aac") { "aac" }
    else { "ogg" }
}

pub async fn transcribe_audio_stateless(
    settings: &AppSettings,
    audio_bytes: &[u8],
    mime_type: Option<&str>,
    filename: Option<&str>,
    language_hint: Option<&str>,
) -> Value {
    if audio_bytes.is_empty() {
        return json!({"status": "ERROR", "transcript": "", "error": "Audio payload is empty."});
    }
    if audio_bytes.len() > MAX_AUDIO_BYTES {
        return json!({"status": "ERROR", "transcript": "", "error": "Audio file exceeds 15 MB limit."});
    }

    let norm_mime = normalize_audio_mime(filename, mime_type);
    let clean_name = filename.unwrap_or("voice.ogg").to_string();
    let mut raw_transcript = String::new();
    let mut raw_detected_lang: Option<String> = None;
    let mut model_used = String::new();
    let mut provider_used = String::new();

    // 1. Explicit OpenAI/Whisper-compatible endpoint (WHISPER_API_URL)
    if !settings.whisper_api_url.trim().is_empty() {
        let base = settings.whisper_api_url.trim_end_matches('/');
        let endpoint = if base.ends_with("/transcriptions") {
            base.to_string()
        } else {
            format!("{}/audio/transcriptions", base)
        };
        let key = if !settings.whisper_api_key.trim().is_empty() {
            settings.whisper_api_key.as_str()
        } else if !settings.groq_api_key.trim().is_empty() {
            settings.groq_api_key.as_str()
        } else if !settings.openai_api_key.trim().is_empty() {
            settings.openai_api_key.as_str()
        } else {
            settings.nvidia_general_key.as_str()
        };
        let model = if settings.whisper_model.trim().is_empty() {
            "whisper-large-v3"
        } else {
            settings.whisper_model.as_str()
        };
        if let Some((txt, lang)) = call_whisper_transcription(
            &endpoint,
            key,
            model,
            audio_bytes,
            &clean_name,
            &norm_mime,
            language_hint,
        )
        .await
        {
            raw_transcript = txt;
            raw_detected_lang = lang;
            model_used = model.to_string();
            provider_used = "whisper_endpoint".to_string();
        }
    }

    // 2. Groq Whisper (ultra-fast multilingual whisper-large-v3-turbo)
    if raw_transcript.is_empty() && !settings.groq_api_key.trim().is_empty() {
        let model = if settings.groq_whisper_model.trim().is_empty() {
            "whisper-large-v3-turbo"
        } else {
            settings.groq_whisper_model.as_str()
        };
        if let Some((txt, lang)) = call_whisper_transcription(
            "https://api.groq.com/openai/v1/audio/transcriptions",
            &settings.groq_api_key,
            model,
            audio_bytes,
            &clean_name,
            &norm_mime,
            language_hint,
        )
        .await
        {
            raw_transcript = txt;
            raw_detected_lang = lang;
            model_used = model.to_string();
            provider_used = "groq_whisper".to_string();
        }
    }

    // 3. OpenAI Whisper
    if raw_transcript.is_empty() && !settings.openai_api_key.trim().is_empty() {
        let model = if settings.openai_whisper_model.trim().is_empty() {
            "whisper-1"
        } else {
            settings.openai_whisper_model.as_str()
        };
        if let Some((txt, lang)) = call_whisper_transcription(
            "https://api.openai.com/v1/audio/transcriptions",
            &settings.openai_api_key,
            model,
            audio_bytes,
            &clean_name,
            &norm_mime,
            language_hint,
        )
        .await
        {
            raw_transcript = txt;
            raw_detected_lang = lang;
            model_used = model.to_string();
            provider_used = "openai_whisper".to_string();
        }
    }

    // 4. Google Gemini native multilingual audio understanding (with automatic fallback model chain)
    if raw_transcript.is_empty() && !settings.gemini_api_key.trim().is_empty() {
        let mut gem_models = Vec::new();
        let primary_gem = settings.gemini_audio_model.trim();
        if !primary_gem.is_empty() {
            gem_models.push(primary_gem);
        }
        for def_m in ["gemini-2.5-flash", "gemini-2.0-flash"] {
            if !gem_models.contains(&def_m) {
                gem_models.push(def_m);
            }
        }
        let b64 = base64::engine::general_purpose::STANDARD.encode(audio_bytes);
        let hint = language_hint
            .filter(|h| !h.trim().is_empty() && !h.trim().eq_ignore_ascii_case("auto"))
            .map(|l| format!(" (possible language hint: {})", l))
            .unwrap_or_default();
        let prompt = format!(
            "Auto-detect ANY spoken language or mixed dialect{}. Return valid JSON with keys \
            `language` (ISO 639-1 code like `en`, `hi`, `ml`, `ta`, `ar`, `es`), `language_name`, \
            and `transcript` (verbatim spoken text in original language/script, or `[NO_SPEECH]` if silent).",
            hint
        );
        let client = reqwest::Client::builder().timeout(Duration::from_secs(25)).build().unwrap_or_default();
        for gem_model in gem_models {
            if let Ok(resp) = client
                .post(format!(
                    "https://generativelanguage.googleapis.com/v1beta/models/{}:generateContent?key={}",
                    gem_model, settings.gemini_api_key.trim()
                ))
                .json(&json!({
                    "contents": [{
                        "parts": [
                            {"text": prompt},
                            {"inline_data": {"mime_type": norm_mime, "data": b64}}
                        ]
                    }]
                }))
                .send()
                .await
            {
                if !resp.status().is_success() {
                    continue;
                }
                if let Ok(val) = resp.json::<Value>().await {
                    if let Some(txt) = val.pointer("/candidates/0/content/parts/0/text").and_then(|v| v.as_str()) {
                        let (parsed_txt, parsed_lang) = language::parse_structured_asr_output(txt);
                        if !parsed_txt.is_empty() {
                            raw_transcript = parsed_txt;
                            raw_detected_lang = parsed_lang;
                            model_used = gem_model.to_string();
                            provider_used = "gemini_audio".to_string();
                            break;
                        }
                    }
                }
            }
        }
    }

    // 5. NVIDIA NIM Omni multimodal audio chat fallback when configured
    if raw_transcript.is_empty() && settings.ai_provider == "nvidia_nim" {
        let nim_audio_model = if !settings.nvidia_audio_model.trim().is_empty() {
            settings.nvidia_audio_model.trim().to_string()
        } else if settings.nvidia_reasoning_model.to_lowercase().contains("omni") {
            settings.nvidia_reasoning_model.trim().to_string()
        } else {
            String::new()
        };
        if !nim_audio_model.is_empty() {
            if let Some(nim_key) = settings.nvidia_key_pool("reasoning").into_iter().next() {
                let b64 = base64::engine::general_purpose::STANDARD.encode(audio_bytes);
                let fmt = audio_format_tag(&norm_mime);
                let url = format!("{}/chat/completions", settings.nvidia_base_url.trim_end_matches('/'));
                let client = reqwest::Client::builder().timeout(Duration::from_secs(25)).build().unwrap_or_default();
                let body = json!({
                    "model": nim_audio_model,
                    "messages": [{
                        "role": "user",
                        "content": [
                            {"type": "text", "text": "Transcribe the spoken audio verbatim in its original language and return JSON {\"language\": \"ISO\", \"language_name\": \"Name\", \"transcript\": \"text\"}."},
                            {"type": "input_audio", "input_audio": {"data": b64, "format": fmt}}
                        ]
                    }],
                    "max_tokens": 500,
                    "temperature": 0.1
                });
                if let Ok(resp) = client.post(&url).bearer_auth(&nim_key).json(&body).send().await {
                    if resp.status().is_success() {
                        if let Ok(val) = resp.json::<Value>().await {
                            if let Some(txt) = val.pointer("/choices/0/message/content").and_then(|v| v.as_str()) {
                                let (parsed_txt, parsed_lang) = language::parse_structured_asr_output(txt);
                                if !parsed_txt.is_empty() {
                                    raw_transcript = parsed_txt;
                                    raw_detected_lang = parsed_lang;
                                    model_used = nim_audio_model;
                                    provider_used = "nvidia_nim_audio".to_string();
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    if raw_transcript.is_empty() {
        return json!({
            "status": "ERROR",
            "transcript": "",
            "error": "No speech recognition provider succeeded. Configure WHISPER_API_URL, GROQ_API_KEY, OPENAI_API_KEY, or GEMINI_API_KEY.",
            "mime_type": norm_mime,
            "bytes_size": audio_bytes.len()
        });
    }

    let (safe_text, sec_flags) = communication::sanitize_untrusted_content(&raw_transcript);
    let status = if safe_text == "[NO_SPEECH]" || safe_text.is_empty() {
        "NO_SPEECH"
    } else {
        "SUCCESS"
    };
    let lang_info = language::detect_language(
        &safe_text,
        raw_detected_lang.as_deref().or(language_hint),
    );

    json!({
        "status": status,
        "transcript": if status == "NO_SPEECH" { "" } else { &safe_text },
        "detected_language": lang_info.code,
        "language_name": lang_info.name,
        "language_script": lang_info.script,
        "is_english": lang_info.is_english,
        "model": model_used,
        "provider": provider_used,
        "mime_type": norm_mime,
        "bytes_size": audio_bytes.len(),
        "security_flags": sec_flags,
    })
}

pub async fn transcribe_audio(
    db: &Db,
    settings: &AppSettings,
    audio_bytes: &[u8],
    mime_type: Option<&str>,
    filename: Option<&str>,
    language_hint: Option<&str>,
) -> Value {
    let res = transcribe_audio_stateless(settings, audio_bytes, mime_type, filename, language_hint).await;
    let status = res.get("status").and_then(|v| v.as_str()).unwrap_or("ERROR");
    if status == "ERROR" {
        let _ = audit::log_audit(
            db,
            "VOICE_RECOGNITION_FAILED",
            "multimodal_voice",
            Some(&json!({
                "mime_type": res.get("mime_type").and_then(|v| v.as_str()).unwrap_or("audio/ogg"),
                "bytes": audio_bytes.len()
            })),
            "ERROR",
            &settings.autonomy_mode,
        );
    } else {
        let _ = audit::log_audit(
            db,
            "VOICE_SPEECH_RECOGNIZED",
            "multimodal_voice",
            Some(&json!({
                "status": status,
                "model": res.get("model"),
                "provider": res.get("provider"),
                "mime_type": res.get("mime_type"),
                "detected_language": res.get("detected_language"),
                "language_name": res.get("language_name"),
                "security_flags": res.get("security_flags"),
            })),
            status,
            &settings.autonomy_mode,
        );
    }
    res
}
