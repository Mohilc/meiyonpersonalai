//! Runtime environment & application settings for Meiyon Unified Rust Backend.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppSettings {
    pub app_name: String,
    pub app_version: String,
    pub host: String,
    pub port: u16,
    pub base_dir: PathBuf,
    pub data_dir: PathBuf,
    pub db_path: PathBuf,
    pub backup_dir: PathBuf,
    pub reports_dir: PathBuf,
    pub knowledge_dir: PathBuf,

    // Supabase Cloud Persistence & Storage
    pub supabase_url: String,
    pub supabase_key: String,
    pub supabase_storage_bucket: String,
    pub supabase_auto_sync: bool,
    pub supabase_db_url: String,

    // EmailAI Verification RAG
    pub google_drive_folder_id: String,
    pub verification_table_name: String,
    pub verification_sync_secret: String,

    // Regional & Autonomy
    pub timezone: String,
    pub autonomy_mode: String,

    // LLM Pool & MeiyonGate
    pub ai_provider: String,
    pub ai_api_key: String,
    pub ai_model: String,
    pub nvidia_base_url: String,
    pub nvidia_general_key: String,
    pub nvidia_reasoning_key: String,
    pub nvidia_muse_key: String,
    pub nvidia_mistral_key: String,
    pub nvidia_vision_key: String,
    pub nvidia_general_model: String,
    pub nvidia_reasoning_model: String,
    pub nvidia_muse_model: String,
    pub nvidia_mistral_model: String,
    pub nvidia_vision_model: String,
    pub nvidia_ocr_key: String,
    pub nvidia_ocr_model: String,
    pub nvidia_ocr_url: String,

    // Gemini / Whisper / Groq / OpenAI / NVIDIA Voice & Vision
    pub gemini_api_key: String,
    pub gemini_vision_model: String,
    pub gemini_audio_model: String,
    pub whisper_api_url: String,
    pub whisper_api_key: String,
    pub whisper_model: String,
    pub groq_api_key: String,
    pub groq_whisper_model: String,
    pub openai_api_key: String,
    pub openai_whisper_model: String,
    pub nvidia_audio_model: String,

    // Fine-tuned / Gateway
    pub fine_tuned_model_enabled: bool,
    pub fine_tuned_model_url: String,
    pub fine_tuned_model_name: String,
    pub fine_tuned_api_key: String,
    pub meiyongate_enabled: bool,
    pub meiyongate_url: String,
    pub meiyongate_api_key: String,

    // Live Google Search
    pub serpapi_api_key: String,
    pub serpapi_default_location: String,
    pub serpapi_default_gl: String,
    pub serpapi_default_hl: String,

    // MCP, Gmail & LinkedIn
    pub gmail_mcp_enabled: bool,
    pub gmail_address: String,
    pub gmail_app_password: String,
    pub gmail_credentials_path: String,
    pub gmail_oauth_access_token: String,
    pub gmail_oauth_refresh_token: String,
    pub gmail_oauth_client_id: String,
    pub gmail_oauth_client_secret: String,

    pub linkedin_mcp_enabled: bool,
    pub linkedin_li_at_cookie: String,
    pub linkedin_access_token: String,
    pub linkedin_headless: bool,
    pub mcp_simulation_fallback: bool,

    pub zapier_linkedin_mcp_id: String,
    pub zapier_linkedin_mcp_url: String,
    pub zapier_gmail_mcp_id: String,
    pub zapier_gmail_mcp_url: String,
    pub zapier_tasks_mcp_id: String,
    pub zapier_tasks_mcp_url: String,

    // Messaging Gateways
    pub telegram_enabled: bool,
    pub telegram_bot_token: String,
    pub telegram_allowed_chat_id: String,
    pub telegram_webhook_secret: String,
    pub telegram_allow_open_dm: bool,
    pub whatsapp_enabled: bool,
    pub twilio_account_sid: String,
    pub twilio_auth_token: String,
    pub twilio_whatsapp_number: String,
    pub twilio_content_sid: String,
    pub whatsapp_allowed_number: String,

    // RPA & Vault Security
    pub rpa_vault_key: String,
    pub api_token: String,
    pub allowed_origins: Vec<String>,
    pub desktop_allowed_apps: Vec<String>,
    pub rpa_workspace_dir: PathBuf,
    pub rpa_allow_localhost_browser: bool,
}

/// Loads `.env` key-value pairs into process environment if not already set.
pub fn load_dotenv_if_present(path: &Path) {
    let Ok(raw) = fs::read_to_string(path) else {
        return;
    };
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if let Some((k, v)) = trimmed.split_once('=') {
            let key = k.trim();
            if key.is_empty() || env::var_os(key).is_some() {
                continue;
            }
            let val = v.trim().trim_matches('"').trim_matches('\'');
            // Safe single-threaded startup helper
            unsafe {
                env::set_var(key, val);
            }
        }
    }
}

fn env_str(k: &str, default: &str) -> String {
    env::var(k).unwrap_or_else(|_| default.to_string()).trim().to_string()
}

fn env_bool(k: &str, default: bool) -> bool {
    match env::var(k) {
        Ok(v) => matches!(v.trim().to_lowercase().as_str(), "1" | "true" | "yes" | "on"),
        Err(_) => default,
    }
}

impl AppSettings {
    pub fn from_env() -> Self {
        let base_dir = env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        load_dotenv_if_present(&base_dir.join(".env"));

        let data_dir = env::var("MEIYON_DATA_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|_| base_dir.join("data"));
        let _ = fs::create_dir_all(&data_dir);

        let db_path = env::var("MEIYON_DB_PATH")
            .map(PathBuf::from)
            .unwrap_or_else(|_| data_dir.join("manager.db"));
        let backup_dir = data_dir.join("backups");
        let reports_dir = data_dir.join("reports");
        let knowledge_dir = base_dir.join("knowledge");
        let rpa_workspace_dir = data_dir.join("rpa_workspace");
        let _ = fs::create_dir_all(&backup_dir);
        let _ = fs::create_dir_all(&reports_dir);
        let _ = fs::create_dir_all(&rpa_workspace_dir);

        let port = env::var("PORT")
            .ok()
            .and_then(|s| s.parse::<u16>().ok())
            .unwrap_or(8000);

        let allowed_apps_raw = env_str(
            "MEIYON_DESKTOP_ALLOWED_APPS",
            "notepad,calc,code,chrome,msedge,explorer",
        );
        let desktop_allowed_apps = allowed_apps_raw
            .split(',')
            .map(|s| s.trim().to_lowercase())
            .filter(|s| !s.is_empty())
            .collect();

        let allowed_origins = env_str("ALLOWED_ORIGINS", "")
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();

        let rpa_vault_key = {
            let env_v = env_str("RPA_VAULT_KEY", "");
            if !env_v.is_empty() {
                env_v
            } else {
                crate::security::vault::load_or_create_secret_file(&data_dir, ".vault.key")
            }
        };

        let verification_sync_secret = {
            let env_v = env_str("VERIFICATION_SYNC_SECRET", "");
            if !env_v.is_empty() {
                env_v
            } else {
                crate::security::vault::load_or_create_secret_file(&data_dir, ".sync.secret")
            }
        };

        Self {
            app_name: env_str("APP_NAME", "Meiyon"),
            app_version: env_str("APP_VERSION", "0.2.0-rust"),
            host: env_str("HOST", "0.0.0.0"),
            port,
            base_dir,
            data_dir,
            db_path,
            backup_dir,
            reports_dir,
            knowledge_dir,

            supabase_url: env_str("SUPABASE_URL", ""),
            supabase_key: env_str("SUPABASE_KEY", ""),
            supabase_storage_bucket: env_str("SUPABASE_STORAGE_BUCKET", "meiyon-storage"),
            supabase_auto_sync: env_bool("SUPABASE_AUTO_SYNC", true),
            supabase_db_url: env_str("SUPABASE_DB_URL", ""),

            google_drive_folder_id: env_str("GOOGLE_DRIVE_FOLDER_ID", ""),
            verification_table_name: env_str("VERIFICATION_TABLE_NAME", "emailai_verification_vectors"),
            verification_sync_secret,

            timezone: env_str("TIMEZONE", "Asia/Kolkata"),
            autonomy_mode: env_str("AUTONOMY_MODE", "ASSISTED"),

            ai_provider: env_str("AI_PROVIDER", "nvidia_nim"),
            ai_api_key: env_str("AI_API_KEY", ""),
            ai_model: env_str("AI_MODEL", "qwen/qwen4-35b-a3b"),
            nvidia_base_url: env_str("NVIDIA_BASE_URL", "https://integrate.api.nvidia.com/v1"),
            nvidia_general_key: env_str("NVIDIA_GENERAL_KEY", ""),
            nvidia_reasoning_key: env_str("NVIDIA_REASONING_KEY", ""),
            nvidia_muse_key: env_str("NVIDIA_MUSE_KEY", ""),
            nvidia_mistral_key: env_str("NVIDIA_MISTRAL_KEY", ""),
            nvidia_vision_key: env_str("NVIDIA_VISION_KEY", ""),
            nvidia_general_model: env_str("NVIDIA_GENERAL_MODEL", "qwen/qwen4-35b-a3b"),
            nvidia_reasoning_model: env_str("NVIDIA_REASONING_MODEL", "nvidia/nemotron-3-nano-omni-30b-a3b-reasoning"),
            nvidia_muse_model: env_str("NVIDIA_MUSE_MODEL", "qwen/qwen4-35b-a3b"),
            nvidia_mistral_model: env_str("NVIDIA_MISTRAL_MODEL", "nvidia/nemotron-3-nano-omni-30b-a3b-reasoning"),
            nvidia_vision_model: env_str("NVIDIA_VISION_MODEL", "nvidia/nemotron-3.5-super-vl-120b-a12b"),
            nvidia_ocr_key: env_str("NVIDIA_OCR_KEY", ""),
            nvidia_ocr_model: env_str("NVIDIA_OCR_MODEL", "nvidia/nemotron-ocr-v2"),
            nvidia_ocr_url: env_str("NVIDIA_OCR_URL", "https://ai.api.nvidia.com/v1/cv/nvidia/nemotron-ocr-v2"),

            gemini_api_key: env_str("GEMINI_API_KEY", ""),
            gemini_vision_model: env_str("GEMINI_VISION_MODEL", "gemini-2.5-flash"),
            gemini_audio_model: env_str("GEMINI_AUDIO_MODEL", "gemini-2.5-flash"),
            whisper_api_url: env_str("WHISPER_API_URL", ""),
            whisper_api_key: env_str("WHISPER_API_KEY", ""),
            whisper_model: env_str("WHISPER_MODEL", "whisper-large-v3"),
            groq_api_key: env_str("GROQ_API_KEY", ""),
            groq_whisper_model: env_str("GROQ_WHISPER_MODEL", "whisper-large-v3-turbo"),
            openai_api_key: env_str("OPENAI_API_KEY", ""),
            openai_whisper_model: env_str("OPENAI_WHISPER_MODEL", "whisper-1"),
            nvidia_audio_model: env_str("NVIDIA_AUDIO_MODEL", ""),

            fine_tuned_model_enabled: env_bool("FINE_TUNED_MODEL_ENABLED", false),
            fine_tuned_model_url: env_str("FINE_TUNED_MODEL_URL", "http://localhost:11434/v1"),
            fine_tuned_model_name: env_str("FINE_TUNED_MODEL_NAME", "meiyon:latest"),
            fine_tuned_api_key: env_str("FINE_TUNED_API_KEY", "ollama"),
            meiyongate_enabled: env_bool("MEIYONGATE_ENABLED", true),
            meiyongate_url: env_str("MEIYONGATE_URL", "http://127.0.0.1:8080/v1"),
            meiyongate_api_key: env_str("MEIYONGATE_API_KEY", "meiyon-local-key"),

            serpapi_api_key: env_str("SERPAPI_API_KEY", ""),
            serpapi_default_location: env_str("SERPAPI_DEFAULT_LOCATION", "India"),
            serpapi_default_gl: env_str("SERPAPI_DEFAULT_GL", "in"),
            serpapi_default_hl: env_str("SERPAPI_DEFAULT_HL", "en"),

            gmail_mcp_enabled: env_bool("GMAIL_MCP_ENABLED", true),
            gmail_address: env_str("GMAIL_ADDRESS", ""),
            gmail_app_password: env_str("GMAIL_APP_PASSWORD", ""),
            gmail_credentials_path: env_str("GMAIL_CREDENTIALS_PATH", ""),
            gmail_oauth_access_token: env_str("GMAIL_OAUTH_ACCESS_TOKEN", ""),
            gmail_oauth_refresh_token: env_str("GMAIL_OAUTH_REFRESH_TOKEN", ""),
            gmail_oauth_client_id: env_str("GMAIL_OAUTH_CLIENT_ID", ""),
            gmail_oauth_client_secret: env_str("GMAIL_OAUTH_CLIENT_SECRET", ""),

            linkedin_mcp_enabled: env_bool("LINKEDIN_MCP_ENABLED", true),
            linkedin_li_at_cookie: env_str("LINKEDIN_LI_AT_COOKIE", ""),
            linkedin_access_token: env_str("LINKEDIN_ACCESS_TOKEN", ""),
            linkedin_headless: env_bool("LINKEDIN_HEADLESS", true),
            mcp_simulation_fallback: env_bool("MCP_SIMULATION_FALLBACK", true),

            zapier_linkedin_mcp_id: env_str("ZAPIER_LINKEDIN_MCP_ID", "029df438-e88c-8c07-8d68-61978ee0976a"),
            zapier_linkedin_mcp_url: env_str(
                "ZAPIER_LINKEDIN_MCP_URL",
                "https://mcp.zapier.com/api/mcp/s/029df438-e88c-8c07-8d68-61978ee0976a/mcp",
            ),
            zapier_gmail_mcp_id: env_str("ZAPIER_GMAIL_MCP_ID", "02750b42-81d6-8595-a28c-9aaadc202a9f"),
            zapier_gmail_mcp_url: env_str(
                "ZAPIER_GMAIL_MCP_URL",
                "https://mcp.zapier.com/api/mcp/s/02750b42-81d6-8595-a28c-9aaadc202a9f/mcp",
            ),
            zapier_tasks_mcp_id: env_str("ZAPIER_TASKS_MCP_ID", "02292b48-0fbd-8ca5-88c8-021274846b43"),
            zapier_tasks_mcp_url: env_str(
                "ZAPIER_TASKS_MCP_URL",
                "https://mcp.zapier.com/api/mcp/s/02292b48-0fbd-8ca5-88c8-021274846b43/mcp",
            ),

            telegram_enabled: env_bool("TELEGRAM_ENABLED", true),
            telegram_bot_token: env_str("TELEGRAM_BOT_TOKEN", ""),
            telegram_allowed_chat_id: env_str("TELEGRAM_ALLOWED_CHAT_ID", ""),
            telegram_webhook_secret: env_str("TELEGRAM_WEBHOOK_SECRET", ""),
            telegram_allow_open_dm: env_bool("TELEGRAM_ALLOW_OPEN_DM", false),
            whatsapp_enabled: env_bool("WHATSAPP_ENABLED", true),
            twilio_account_sid: env_str("TWILIO_ACCOUNT_SID", ""),
            twilio_auth_token: env_str("TWILIO_AUTH_TOKEN", ""),
            twilio_whatsapp_number: env_str("TWILIO_WHATSAPP_NUMBER", ""),
            twilio_content_sid: env_str("TWILIO_CONTENT_SID", ""),
            whatsapp_allowed_number: env_str("WHATSAPP_ALLOWED_NUMBER", ""),

            rpa_vault_key,
            api_token: env_str("MEIYON_API_TOKEN", ""),
            allowed_origins,
            desktop_allowed_apps,
            rpa_workspace_dir,
            rpa_allow_localhost_browser: env_bool("RPA_ALLOW_LOCALHOST_BROWSER", false),
        }
    }

    pub fn nvidia_key_pool(&self, task_type: &str) -> Vec<String> {
        let candidates = if matches!(task_type, "reasoning" | "vision") {
            [
                &self.nvidia_reasoning_key,
                &self.nvidia_mistral_key,
                &self.nvidia_vision_key,
                &self.nvidia_general_key,
                &self.nvidia_muse_key,
                &self.ai_api_key,
            ]
        } else {
            [
                &self.nvidia_general_key,
                &self.nvidia_muse_key,
                &self.nvidia_reasoning_key,
                &self.nvidia_mistral_key,
                &self.nvidia_vision_key,
                &self.ai_api_key,
            ]
        };
        let mut pool = Vec::new();
        for c in candidates {
            let trimmed = c.trim().to_string();
            if !trimmed.is_empty() && !pool.contains(&trimmed) {
                pool.push(trimmed);
            }
        }
        pool
    }
}

pub type SharedSettings = Arc<RwLock<AppSettings>>;

pub fn persist_env_vars(
    settings_lock: &SharedSettings,
    updates: &HashMap<String, String>,
    env_path_override: Option<&Path>,
) -> Vec<String> {
    const ALLOWED_MUTABLE_KEYS: &[&str] = &[
        "GMAIL_ADDRESS",
        "GMAIL_APP_PASSWORD",
        "GMAIL_OAUTH_ACCESS_TOKEN",
        "GMAIL_OAUTH_REFRESH_TOKEN",
        "GMAIL_OAUTH_CLIENT_ID",
        "GMAIL_OAUTH_CLIENT_SECRET",
        "LINKEDIN_LI_AT_COOKIE",
        "LINKEDIN_ACCESS_TOKEN",
        "ZAPIER_GMAIL_MCP_URL",
        "ZAPIER_LINKEDIN_MCP_URL",
        "ZAPIER_TASKS_MCP_URL",
        "SERPAPI_API_KEY",
        "TELEGRAM_ALLOWED_CHAT_ID",
        "WHATSAPP_ALLOWED_NUMBER",
    ];
    let mut cleaned: HashMap<String, String> = HashMap::new();
    for (k, v) in updates {
        let ck = k.trim().to_string();
        // Prevent .env line injection via CR/LF and restrict to safe credential keys
        let cv = v.replace(['\r', '\n', '\0'], "").trim().to_string();
        if ALLOWED_MUTABLE_KEYS.contains(&ck.as_str()) && !cv.is_empty() {
            cleaned.insert(ck, cv);
        }
    }
    if cleaned.is_empty() {
        return Vec::new();
    }

    let base_dir = {
        let mut s = settings_lock.write().expect("settings lock");
        for (k, v) in &cleaned {
            match k.as_str() {
                "GMAIL_ADDRESS" => s.gmail_address = v.clone(),
                "GMAIL_APP_PASSWORD" => s.gmail_app_password = v.clone(),
                "GMAIL_OAUTH_ACCESS_TOKEN" => s.gmail_oauth_access_token = v.clone(),
                "GMAIL_OAUTH_REFRESH_TOKEN" => s.gmail_oauth_refresh_token = v.clone(),
                "GMAIL_OAUTH_CLIENT_ID" => s.gmail_oauth_client_id = v.clone(),
                "GMAIL_OAUTH_CLIENT_SECRET" => s.gmail_oauth_client_secret = v.clone(),
                "LINKEDIN_LI_AT_COOKIE" => s.linkedin_li_at_cookie = v.clone(),
                "LINKEDIN_ACCESS_TOKEN" => s.linkedin_access_token = v.clone(),
                "ZAPIER_GMAIL_MCP_URL" => s.zapier_gmail_mcp_url = v.clone(),
                "ZAPIER_LINKEDIN_MCP_URL" => s.zapier_linkedin_mcp_url = v.clone(),
                "ZAPIER_TASKS_MCP_URL" => s.zapier_tasks_mcp_url = v.clone(),
                "SERPAPI_API_KEY" => s.serpapi_api_key = v.clone(),
                "TELEGRAM_ALLOWED_CHAT_ID" => s.telegram_allowed_chat_id = v.clone(),
                "WHATSAPP_ALLOWED_NUMBER" => s.whatsapp_allowed_number = v.clone(),
                _ => {}
            }
            unsafe {
                env::set_var(k, v);
            }
        }
        s.base_dir.clone()
    };

    if env_path_override.is_none() && cfg!(test) {
        let mut keys: Vec<String> = cleaned.keys().cloned().collect();
        keys.sort();
        return keys;
    }

    let target = env_path_override
        .map(PathBuf::from)
        .unwrap_or_else(|| base_dir.join(".env"));
    let existing = fs::read_to_string(&target).unwrap_or_default();
    let mut seen = std::collections::HashSet::new();
    let mut new_lines = Vec::new();

    for line in existing.lines() {
        let trimmed = line.trim();
        if !trimmed.is_empty() && !trimmed.starts_with('#') {
            if let Some((k, _)) = line.split_once('=') {
                let ck = k.trim();
                if let Some(new_val) = cleaned.get(ck) {
                    new_lines.push(format!("{}={}", ck, new_val));
                    seen.insert(ck.to_string());
                    continue;
                }
            }
        }
        new_lines.push(line.to_string());
    }
    let mut sorted_keys: Vec<String> = cleaned.keys().cloned().collect();
    sorted_keys.sort();
    for k in &sorted_keys {
        if !seen.contains(k) {
            new_lines.push(format!("{}={}", k, cleaned[k]));
        }
    }
    let _ = fs::write(&target, format!("{}\n", new_lines.join("\n")));
    sorted_keys
}
