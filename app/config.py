"""Configuration and settings for Personal AI Manager."""
import os
from pathlib import Path
from pydantic_settings import BaseSettings, SettingsConfigDict

BASE_DIR = Path(__file__).resolve().parent.parent
DATA_DIR = BASE_DIR / "data"
DATA_DIR.mkdir(exist_ok=True)

class Settings(BaseSettings):
    model_config = SettingsConfigDict(env_file=".env", extra="ignore")
    
    APP_NAME: str = "Meiyon"
    APP_VERSION: str = "0.1.0"
    DEBUG: bool = False
    HOST: str = os.environ.get("HOST", "0.0.0.0")
    PORT: int = int(os.environ.get("PORT", "8000"))
    
    # Storage
    DB_PATH: Path = DATA_DIR / "manager.db"
    BACKUP_DIR: Path = DATA_DIR / "backups"
    
    # Supabase Cloud Storage & Database Persistence
    SUPABASE_URL: str = ""
    SUPABASE_KEY: str = ""
    SUPABASE_STORAGE_BUCKET: str = "meiyon-storage"
    SUPABASE_AUTO_SYNC: bool = True
    SUPABASE_DB_URL: str = ""  # PostgreSQL connection string for pgvector

    # EmailAI Verification RAG (LlamaIndex + Google Drive + Supabase pgvector)
    GOOGLE_DRIVE_FOLDER_ID: str = ""
    GOOGLE_SERVICE_ACCOUNT_JSON: str = ""
    GOOGLE_SERVICE_ACCOUNT_BASE64: str = ""
    VERIFICATION_TABLE_NAME: str = "emailai_verification_vectors"
    VERIFICATION_SYNC_SECRET: str = "meiyon-verification-sync-secret-key"
    VERIFICATION_EMBEDDING_MODEL: str = "text-embedding-3-small"
    
    # Timezone & Regional Defaults
    TIMEZONE: str = "Asia/Kolkata"
    
    # Autonomy Mode: ASSISTED (Mode A), SUPERVISED (Mode B), RESTRICTED_AUTONOMY (Mode C)
    AUTONOMY_MODE: str = "ASSISTED"
    
    # Fine-Tuned Model Runtime (Unsloth / Ollama / vLLM / HuggingFace local or self-hosted)
    FINE_TUNED_MODEL_ENABLED: bool = False
    FINE_TUNED_MODEL_URL: str = "http://localhost:11434/v1"
    FINE_TUNED_MODEL_NAME: str = "meiyon:latest"
    FINE_TUNED_API_KEY: str = "ollama"

    # MeiyonGate Rust LLM Gateway (Unified Router, Caching, Circuit Breaker, Security & Prometheus)
    MEIYONGATE_ENABLED: bool = True
    MEIYONGATE_URL: str = "http://127.0.0.1:8080/v1"
    MEIYONGATE_API_KEY: str = "meiyon-local-key"

    # AI Provider Defaults (pluggable)
    AI_PROVIDER: str = "nvidia_nim"  # nvidia_nim, gemini, ollama, local_heuristic
    AI_API_KEY: str = ""
    AI_MODEL: str = "nvidia/nemotron-3.5-bolt-e4b"

    # Multi-Model and Multi-Key Pool (NVIDIA NIM)
    NVIDIA_BASE_URL: str = "https://integrate.api.nvidia.com/v1"
    NVIDIA_GENERAL_KEY: str = ""
    NVIDIA_REASONING_KEY: str = ""
    NVIDIA_MUSE_KEY: str = ""
    NVIDIA_MISTRAL_KEY: str = ""
    NVIDIA_VISION_KEY: str = ""

    NVIDIA_GENERAL_MODEL: str = "nvidia/nemotron-3.5-bolt-e4b"
    NVIDIA_REASONING_MODEL: str = "mistralai/mistral-large-4-1t-a52b"
    NVIDIA_MUSE_MODEL: str = "meta/muse-glimmer-30b"
    NVIDIA_MISTRAL_MODEL: str = "mistralai/mistral-large-4-1t-a52b"
    NVIDIA_VISION_MODEL: str = "nvidia/nemotron-3.5-super-vl-120b-a12b"
    NVIDIA_VL_FALLBACK_MODEL: str = "mistralai/mistral-large-4-1t-a52b"

    # OCR & Multilingual Text Recognition
    NVIDIA_OCR_KEY: str = ""
    NVIDIA_OCR_MODEL: str = "nvidia/nemotron-ocr-v2"
    NVIDIA_OCR_URL: str = "https://ai.api.nvidia.com/v1/cv/nvidia/nemotron-ocr-v2"

    # Multimodal Vision & Speech Recognition (Gemini Native Audio/Vision + Optional Whisper ASR)
    GEMINI_API_KEY: str = ""
    GEMINI_VISION_MODEL: str = "gemini-3.8-flash"
    GEMINI_AUDIO_MODEL: str = "gemini-3.5-transcribe"
    GEMINI_AUDIO_FALLBACK_MODELS: str = "gemini-omni-1.1-flash,gemini-omni-1.2-flash,gemini-3.5-flash,gemini-3.8-flash"
    WHISPER_API_URL: str = ""
    WHISPER_API_KEY: str = ""
    WHISPER_MODEL: str = "whisper-large-v3"

    # Live Google Web Search & Intelligence (SerpApi)
    SERPAPI_API_KEY: str = ""
    SERPAPI_DEFAULT_LOCATION: str = "India"
    SERPAPI_DEFAULT_GL: str = "in"
    SERPAPI_DEFAULT_HL: str = "en"

    # MCP (Model Context Protocol) Settings
    GMAIL_MCP_ENABLED: bool = True
    GMAIL_ADDRESS: str = ""
    GMAIL_APP_PASSWORD: str = ""  # 16-character Google App Password
    GMAIL_CREDENTIALS_PATH: str = ""  # Optional path to OAuth credentials.json
    
    LINKEDIN_MCP_ENABLED: bool = True
    LINKEDIN_LI_AT_COOKIE: str = ""  # li_at cookie for authenticated browser session
    LINKEDIN_HEADLESS: bool = True
    MCP_SIMULATION_FALLBACK: bool = True  # Safely simulate when live credentials not yet set

    # Zapier MCP LinkedIn Integration (live OAuth-backed, no cookie required)
    ZAPIER_LINKEDIN_MCP_ID: str = "029df438-e88c-8c07-8d68-61978ee0976a"
    ZAPIER_LINKEDIN_MCP_URL: str = "https://mcp.zapier.com/api/mcp/s/029df438-e88c-8c07-8d68-61978ee0976a/mcp"

    # Zapier MCP Gmail Integration (live OAuth-backed)
    ZAPIER_GMAIL_MCP_ID: str = "02750b42-81d6-8595-a28c-9aaadc202a9f"
    ZAPIER_GMAIL_MCP_URL: str = "https://mcp.zapier.com/api/mcp/s/02750b42-81d6-8595-a28c-9aaadc202a9f/mcp"

    # Zapier MCP Tasks & Important Data Integration
    ZAPIER_TASKS_MCP_ID: str = "02292b48-0fbd-8ca5-88c8-021274846b43"
    ZAPIER_TASKS_MCP_URL: str = "https://mcp.zapier.com/api/mcp/s/02292b48-0fbd-8ca5-88c8-021274846b43/mcp"

    # Messaging Integrations: Telegram & WhatsApp
    TELEGRAM_ENABLED: bool = True
    TELEGRAM_BOT_TOKEN: str = ""
    TELEGRAM_ALLOWED_CHAT_ID: str = ""  # Restrict to user's chat ID for security

    WHATSAPP_ENABLED: bool = True
    TWILIO_ACCOUNT_SID: str = ""
    TWILIO_AUTH_TOKEN: str = ""
    TWILIO_WHATSAPP_NUMBER: str = "whatsapp:+17372508034"
    TWILIO_CONTENT_SID: str = "HXfe5ab5f00277942d4d4200328b4d403c"
    WHATSAPP_ALLOWED_NUMBER: str = "+918590144798"  # Restrict to Mohil's WhatsApp number

settings = Settings()
settings.BACKUP_DIR.mkdir(parents=True, exist_ok=True)


def persist_env_vars(updates: dict[str, str], env_path: Path | None = None) -> list[str]:
    """Updates runtime os.environ, Settings instance, and persists keys safely into .env."""
    cleaned: dict[str, str] = {
        str(k).strip(): str(v).strip()
        for k, v in (updates or {}).items()
        if str(k).strip() and v is not None and str(v).strip()
    }
    if not cleaned:
        return []

    for key, val in cleaned.items():
        os.environ[key] = val
        if hasattr(settings, key):
            setattr(settings, key, val)

    # Guard against mutating the workspace .env during automated pytest runs unless explicitly targeted.
    if env_path is None and os.environ.get("PYTEST_CURRENT_TEST"):
        return sorted(cleaned.keys())

    target = Path(env_path) if env_path is not None else (BASE_DIR / ".env")
    existing_lines: list[str] = []
    if target.exists():
        existing_lines = target.read_text(encoding="utf-8", errors="replace").splitlines()

    seen: set[str] = set()
    new_lines: list[str] = []
    for line in existing_lines:
        stripped = line.strip()
        if stripped and not stripped.startswith("#") and "=" in line:
            k = line.split("=", 1)[0].strip()
            if k in cleaned:
                new_lines.append(f"{k}={cleaned[k]}")
                seen.add(k)
                continue
        new_lines.append(line)

    for key, val in cleaned.items():
        if key not in seen:
            new_lines.append(f"{key}={val}")

    target.write_text("\n".join(new_lines) + "\n", encoding="utf-8")
    return sorted(cleaned.keys())

