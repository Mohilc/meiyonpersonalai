use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::env;
use std::fs;
use std::path::Path;

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ServerConfig {
    #[serde(default = "default_host")]
    pub host: String,
    #[serde(default = "default_port")]
    pub port: u16,
    #[serde(default = "default_max_concurrent")]
    pub max_concurrent_requests: usize,
}

fn default_host() -> String { "0.0.0.0".to_string() }
fn default_port() -> u16 { 8080 }
fn default_max_concurrent() -> usize { 4096 }

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            host: default_host(),
            port: default_port(),
            max_concurrent_requests: default_max_concurrent(),
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct SecurityConfig {
    #[serde(default = "default_injection_mode")]
    pub injection_mode: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

fn default_injection_mode() -> String { "block".to_string() }
fn default_true() -> bool { true }

impl Default for SecurityConfig {
    fn default() -> Self {
        Self {
            injection_mode: default_injection_mode(),
            enabled: true,
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct CacheConfig {
    #[serde(default = "default_true")]
    pub exact_enabled: bool,
    #[serde(default = "default_exact_max")]
    pub exact_max_entries: usize,
    #[serde(default = "default_true")]
    pub semantic_enabled: bool,
    #[serde(default = "default_semantic_max")]
    pub semantic_max_entries: usize,
    #[serde(default = "default_sim_threshold")]
    pub semantic_similarity_threshold: f32,
    #[serde(default = "default_ttl")]
    pub ttl_seconds: u64,
}

fn default_exact_max() -> usize { 4096 }
fn default_semantic_max() -> usize { 1024 }
fn default_sim_threshold() -> f32 { 0.90 }
fn default_ttl() -> u64 { 300 }

impl Default for CacheConfig {
    fn default() -> Self {
        Self {
            exact_enabled: true,
            exact_max_entries: 4096,
            semantic_enabled: true,
            semantic_max_entries: 1024,
            semantic_similarity_threshold: 0.90,
            ttl_seconds: 300,
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct CircuitBreakerConfig {
    #[serde(default = "default_failure_threshold")]
    pub failure_threshold: u32,
    #[serde(default = "default_cooldown_secs")]
    pub cooldown_seconds: u64,
}

fn default_failure_threshold() -> u32 { 3 }
fn default_cooldown_secs() -> u64 { 30 }

impl Default for CircuitBreakerConfig {
    fn default() -> Self {
        Self {
            failure_threshold: 3,
            cooldown_seconds: 30,
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ProviderConfig {
    pub base_url: String,
    #[serde(default = "default_timeout_ms")]
    pub timeout_ms: u64,
    #[serde(default)]
    pub api_keys: Vec<String>,
}

fn default_timeout_ms() -> u64 { 12000 }

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct RouteTarget {
    pub provider: String,
    pub model: String,
    #[serde(default)]
    pub input_cost_per_1m: f64,
    #[serde(default)]
    pub output_cost_per_1m: f64,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct BudgetRule {
    #[serde(default = "default_rpm")]
    pub requests_per_min: u64,
    #[serde(default = "default_tpm")]
    pub tokens_per_min: u64,
    #[serde(default = "default_max_usd")]
    pub max_usd_budget: f64,
}

fn default_rpm() -> u64 { 600 }
fn default_tpm() -> u64 { 500_000 }
fn default_max_usd() -> f64 { 50.0 }

impl Default for BudgetRule {
    fn default() -> Self {
        Self {
            requests_per_min: default_rpm(),
            tokens_per_min: default_tpm(),
            max_usd_budget: default_max_usd(),
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct GatewayConfig {
    #[serde(default)]
    pub server: ServerConfig,
    #[serde(default)]
    pub security: SecurityConfig,
    #[serde(default)]
    pub cache: CacheConfig,
    #[serde(default)]
    pub circuit_breaker: CircuitBreakerConfig,
    #[serde(default)]
    pub providers: HashMap<String, ProviderConfig>,
    #[serde(default)]
    pub routes: HashMap<String, Vec<RouteTarget>>,
    #[serde(default)]
    pub budgets: HashMap<String, BudgetRule>,
}

impl Default for GatewayConfig {
    fn default() -> Self {
        let mut providers = HashMap::new();
        providers.insert(
            "nvidia_nim".to_string(),
            ProviderConfig {
                base_url: "https://integrate.api.nvidia.com/v1".to_string(),
                timeout_ms: 12000,
                api_keys: vec![],
            },
        );
        providers.insert(
            "ollama_local".to_string(),
            ProviderConfig {
                base_url: "http://localhost:11434/v1".to_string(),
                timeout_ms: 8000,
                api_keys: vec!["ollama".to_string()],
            },
        );
        providers.insert(
            "gemini".to_string(),
            ProviderConfig {
                base_url: "https://generativelanguage.googleapis.com/v1beta/openai".to_string(),
                timeout_ms: 8000,
                api_keys: vec![],
            },
        );
        Self {
            server: ServerConfig::default(),
            security: SecurityConfig::default(),
            cache: CacheConfig::default(),
            circuit_breaker: CircuitBreakerConfig::default(),
            providers,
            routes: HashMap::new(),
            budgets: HashMap::from([("default".to_string(), BudgetRule::default())]),
        }
    }
}

impl GatewayConfig {
    pub fn load() -> Self {
        let cfg_path = env::var("MEIYONGATE_CONFIG").unwrap_or_else(|_| "config.toml".to_string());
        let mut cfg = if Path::new(&cfg_path).exists() {
            match fs::read_to_string(&cfg_path) {
                Ok(raw) => toml::from_str::<GatewayConfig>(&raw).unwrap_or_default(),
                Err(_) => GatewayConfig::default(),
            }
        } else {
            GatewayConfig::default()
        };

        // Environment variable overrides
        if let Ok(port_str) = env::var("MEIYONGATE_PORT") {
            if let Ok(p) = port_str.parse::<u16>() {
                cfg.server.port = p;
            }
        }
        if let Ok(host) = env::var("MEIYONGATE_HOST") {
            if !host.trim().is_empty() {
                cfg.server.host = host;
            }
        }
        if let Ok(mode) = env::var("MEIYONGATE_INJECTION_MODE") {
            cfg.security.injection_mode = mode.trim().to_lowercase();
        }
        if let Ok(ttl_str) = env::var("MEIYONGATE_CACHE_TTL") {
            if let Ok(t) = ttl_str.parse::<u64>() {
                cfg.cache.ttl_seconds = t;
            }
        }

        if let Some(nvidia) = cfg.providers.get_mut("nvidia_nim") {
            if nvidia.timeout_ms > 12000 {
                nvidia.timeout_ms = 12000;
            }
            if let Ok(url) = env::var("NVIDIA_BASE_URL") {
                if !url.trim().is_empty() {
                    nvidia.base_url = url.trim_end_matches('/').to_string();
                }
            }
            for env_key in [
                "NVIDIA_GENERAL_KEY",
                "NVIDIA_REASONING_KEY",
                "NVIDIA_MUSE_KEY",
                "NVIDIA_MISTRAL_KEY",
                "AI_API_KEY",
            ] {
                if let Ok(val) = env::var(env_key) {
                    let clean = val.trim().to_string();
                    if !clean.is_empty() && !nvidia.api_keys.contains(&clean) {
                        nvidia.api_keys.push(clean);
                    }
                }
            }
        }

        // Populate Ollama / Fine-tuned model config
        if let Some(ollama) = cfg.providers.get_mut("ollama_local") {
            if let Ok(url) = env::var("FINE_TUNED_MODEL_URL") {
                if !url.trim().is_empty() {
                    ollama.base_url = url.trim_end_matches('/').to_string();
                }
            }
            if let Ok(key) = env::var("FINE_TUNED_API_KEY") {
                if !key.trim().is_empty() {
                    ollama.api_keys = vec![key.trim().to_string()];
                }
            }
        }

        // Populate Gemini OpenAI-compat key
        if let Some(gemini) = cfg.providers.get_mut("gemini") {
            if let Ok(val) = env::var("GEMINI_API_KEY") {
                let clean = val.trim().to_string();
                if !clean.is_empty() && !gemini.api_keys.contains(&clean) {
                    gemini.api_keys.push(clean);
                }
            }
        }

        // Auto-populate real virtual route aliases from env vars when routes are unset
        if cfg.routes.is_empty() {
            let env_or = |k: &str, def: &str| -> String {
                env::var(k)
                    .ok()
                    .map(|v| v.trim().to_string())
                    .filter(|v| !v.is_empty())
                    .unwrap_or_else(|| def.to_string())
            };
            let is_deprecated_nim = |m: &str| -> bool {
                matches!(
                    m,
                    "nvidia/nemotron-3.5-bolt-e4b"
                        | "mistralai/mistral-large-4-1t-a52b"
                        | "meta/muse-glimmer-30b"
                )
            };
            let active_fast_default = "nvidia/nemotron-3-nano-omni-30b-a3b-reasoning";
            let active_lightning_default = "nvidia/nemotron-3.5-lightning-30b-a3b";
            let active_qwen_fallback = "qwen/qwen4-35b-a3b";
            let active_reasoning_default = "nvidia/nemotron-3-nano-omni-30b-a3b-reasoning";
            let active_ultra_default = "nvidia/nemotron-3-ultra-550b-a55b";

            let raw_gen = env_or("NVIDIA_GENERAL_MODEL", active_fast_default);
            let raw_reas = env_or("NVIDIA_REASONING_MODEL", active_reasoning_default);
            let gen_model = if is_deprecated_nim(&raw_gen) || raw_gen == "minimaxai/minimax-m3.1-flash" {
                active_fast_default.to_string()
            } else {
                raw_gen
            };
            let reas_model = if is_deprecated_nim(&raw_reas) || raw_reas == "minimaxai/minimax-m3.1-flash" {
                active_reasoning_default.to_string()
            } else {
                raw_reas
            };
            let ft_enabled = env_or("FINE_TUNED_MODEL_ENABLED", "false").eq_ignore_ascii_case("true");
            let ft_model = env_or("FINE_TUNED_MODEL_NAME", "meiyon:latest");

            let push_unique_target = |vec: &mut Vec<RouteTarget>, model_name: &str, in_c: f64, out_c: f64| {
                if !vec.iter().any(|t| t.provider == "nvidia_nim" && t.model == model_name) {
                    vec.push(RouteTarget {
                        provider: "nvidia_nim".to_string(),
                        model: model_name.to_string(),
                        input_cost_per_1m: in_c,
                        output_cost_per_1m: out_c,
                    });
                }
            };

            let has_gemini = cfg
                .providers
                .get("gemini")
                .map(|p| !p.api_keys.is_empty())
                .unwrap_or(false);
            let gemini_fast_model = env_or("GEMINI_FAST_MODEL", "gemini-3.1-flash-lite");

            // Fast humanized prose lane: Gemini 3.1 Flash-Lite (773ms, ultra-human) -> Nemotron Lightning -> Nano Omni -> Qwen4
            let mut fast_chain = Vec::new();
            if ft_enabled {
                fast_chain.push(RouteTarget {
                    provider: "ollama_local".to_string(),
                    model: ft_model.clone(),
                    input_cost_per_1m: 0.0,
                    output_cost_per_1m: 0.0,
                });
            }
            if has_gemini {
                fast_chain.push(RouteTarget {
                    provider: "gemini".to_string(),
                    model: gemini_fast_model.clone(),
                    input_cost_per_1m: 0.10,
                    output_cost_per_1m: 0.40,
                });
            }
            push_unique_target(&mut fast_chain, active_lightning_default, 0.15, 0.45);
            push_unique_target(&mut fast_chain, active_fast_default, 0.15, 0.45);
            push_unique_target(&mut fast_chain, &gen_model, 0.15, 0.45);
            push_unique_target(&mut fast_chain, active_qwen_fallback, 0.15, 0.45);

            // Auto/tool lane: Nemotron Lightning (993ms tool-calling) -> Gemini 3.1 Flash-Lite -> Nano Omni -> Qwen4
            let mut auto_chain = Vec::new();
            if ft_enabled {
                auto_chain.push(RouteTarget {
                    provider: "ollama_local".to_string(),
                    model: ft_model,
                    input_cost_per_1m: 0.0,
                    output_cost_per_1m: 0.0,
                });
            }
            push_unique_target(&mut auto_chain, active_lightning_default, 0.15, 0.45);
            if has_gemini {
                auto_chain.push(RouteTarget {
                    provider: "gemini".to_string(),
                    model: gemini_fast_model.clone(),
                    input_cost_per_1m: 0.10,
                    output_cost_per_1m: 0.40,
                });
            }
            push_unique_target(&mut auto_chain, active_fast_default, 0.15, 0.45);
            push_unique_target(&mut auto_chain, active_qwen_fallback, 0.15, 0.45);

            // Deep reasoning lane (thinking ON): nano-omni -> qwen4 -> nemotron-ultra-550b (3.9s live)
            let mut reasoning_chain = Vec::new();
            push_unique_target(&mut reasoning_chain, &reas_model, 0.25, 0.75);
            push_unique_target(&mut reasoning_chain, active_qwen_fallback, 0.20, 0.60);
            push_unique_target(&mut reasoning_chain, active_ultra_default, 0.45, 1.35);
            if has_gemini {
                reasoning_chain.push(RouteTarget {
                    provider: "gemini".to_string(),
                    model: gemini_fast_model,
                    input_cost_per_1m: 0.10,
                    output_cost_per_1m: 0.40,
                });
            }

            cfg.routes.insert("meiyon-fast".to_string(), fast_chain);
            cfg.routes.insert("meiyon-auto".to_string(), auto_chain);
            cfg.routes.insert("meiyon-reasoning".to_string(), reasoning_chain);
        }

        // Optional single override URL (ideal for local benchmarks and staging tests)
        if let Ok(override_url) = env::var("MEIYONGATE_UPSTREAM_OVERRIDE_URL") {
            let clean = override_url.trim().trim_end_matches('/').to_string();
            if !clean.is_empty() {
                for p in cfg.providers.values_mut() {
                    p.base_url = clean.clone();
                    if p.api_keys.is_empty() {
                        p.api_keys.push("mock-key".to_string());
                    }
                }
            }
        }

        // Optional JSON budget overrides per key (e.g. '{"test-key":{"requests_per_min":10,"tokens_per_min":1000,"max_usd_budget":1.0}}')
        if let Ok(budgets_json) = env::var("MEIYONGATE_BUDGETS_JSON") {
            if let Ok(parsed) = serde_json::from_str::<HashMap<String, BudgetRule>>(&budgets_json) {
                for (k, v) in parsed {
                    cfg.budgets.insert(k, v);
                }
            }
        }

        cfg
    }
}
