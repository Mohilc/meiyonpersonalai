//! Unified MeiyonGate LLM Gateway module (Failover, Caching, Budgets, Metrics & Injection Filter).

pub mod budget;
pub mod cache;
pub mod circuit_breaker;
pub mod config;
pub mod metrics;
pub mod providers;
pub mod security;

use axum::{
    body::Body,
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub use self::budget::{BudgetManager, BudgetViolation};
pub use self::cache::GatewayCache;
pub use self::circuit_breaker::CircuitBreakerPool;
pub use self::config::GatewayConfig;
pub use self::metrics::MetricsRegistry;

#[derive(Clone)]
pub struct GatewayState {
    pub config: GatewayConfig,
    pub http_client: reqwest::Client,
    pub cache: Arc<GatewayCache>,
    pub breakers: Arc<CircuitBreakerPool>,
    pub budgets: Arc<BudgetManager>,
    pub metrics: Arc<MetricsRegistry>,
    pub started_at: Instant,
}

impl GatewayState {
    pub fn from_env() -> Arc<Self> {
        let cfg = GatewayConfig::load();
        let http_client = reqwest::Client::builder()
            .pool_max_idle_per_host(64)
            .pool_idle_timeout(Duration::from_secs(90))
            .tcp_keepalive(Duration::from_secs(30))
            .tcp_nodelay(true)
            .connect_timeout(Duration::from_secs(3))
            .build()
            .expect("build reqwest client");

        Arc::new(Self {
            cache: Arc::new(GatewayCache::new(
                cfg.cache.exact_enabled,
                cfg.cache.exact_max_entries,
                cfg.cache.semantic_enabled,
                cfg.cache.semantic_max_entries,
                cfg.cache.semantic_similarity_threshold,
                cfg.cache.ttl_seconds,
            )),
            breakers: Arc::new(CircuitBreakerPool::new(
                cfg.circuit_breaker.failure_threshold,
                cfg.circuit_breaker.cooldown_seconds,
            )),
            budgets: Arc::new(BudgetManager::new(cfg.budgets.clone())),
            metrics: Arc::new(MetricsRegistry::new()),
            config: cfg,
            http_client,
            started_at: Instant::now(),
        })
    }

    /// Checks whether the real configured MeiyonGate route has at least one provider with a key
    /// and a non-open circuit breaker (single source of truth for LLM eligibility).
    pub fn has_available_target(&self, model: &str) -> bool {
        let targets = providers::resolve_route_targets(&self.config, model);
        for target in targets {
            let Some(p) = self.config.providers.get(&target.provider) else { continue; };
            if p.api_keys.is_empty() || p.api_keys.iter().all(|k| k.trim().is_empty()) {
                continue;
            }
            let breaker_key = format!("{}:{}", target.provider, target.model);
            let (allowed, _) = self.breakers.allow_request(&breaker_key);
            if allowed {
                return true;
            }
        }
        false
    }

    /// Returns capability & live health summary across configured routes.
    pub fn capabilities_snapshot(&self) -> Value {
        let mut routes_info = Map::new();
        for (alias, chain) in &self.config.routes {
            let available: Vec<Value> = chain
                .iter()
                .filter_map(|t| {
                    let p = self.config.providers.get(&t.provider)?;
                    let has_key = p.api_keys.iter().any(|k| !k.trim().is_empty());
                    if !has_key {
                        return None;
                    }
                    let bk = format!("{}:{}", t.provider, t.model);
                    let (allowed, st) = self.breakers.allow_request(&bk);
                    Some(json!({
                        "provider": t.provider,
                        "model": t.model,
                        "circuit": st.as_code(),
                        "available": allowed,
                    }))
                })
                .collect();
            let supports_reasoning = alias.contains("reasoning") || chain.iter().any(|t| t.model.contains("reasoning") || t.model.contains("ultra"));
            routes_info.insert(alias.clone(), json!({
                "available": available.iter().any(|v| v.get("available").and_then(|x| x.as_bool()).unwrap_or(false)),
                "supports_tools": !alias.contains("embed"),
                "supports_streaming": true,
                "supports_reasoning": supports_reasoning,
                "targets": available,
            }));
        }
        json!({
            "service": "meiyongate",
            "routes": routes_info,
            "any_model_available": self.has_available_target("meiyon-fast") || self.has_available_target("meiyon-auto"),
        })
    }

    /// Direct in-process chat completion through MeiyonGate's security filter, cache, circuit breaker & failover pool.
    pub async fn complete_internal(
        &self,
        model: &str,
        messages: Vec<Value>,
        temperature: Option<f64>,
        max_tokens: Option<u64>,
    ) -> Result<Value, String> {
        let mut req_extra = Map::new();
        if let Some(mt) = max_tokens {
            req_extra.insert("max_tokens".to_string(), json!(mt));
        }
        let req = ChatCompletionRequest {
            model: model.to_string(),
            messages,
            stream: false,
            temperature,
            extra: req_extra,
        };
        execute_non_streaming(self, "internal", req, false, &HeaderMap::new()).await
    }
}

#[derive(Debug, Deserialize, Serialize)]
pub struct ChatCompletionRequest {
    pub model: String,
    pub messages: Vec<Value>,
    #[serde(default)]
    pub stream: bool,
    #[serde(default)]
    pub temperature: Option<f64>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Debug, Deserialize)]
struct SecurityScanRequest {
    text: String,
}

pub fn gateway_router(state: Arc<GatewayState>) -> Router {
    Router::new()
        .route("/health", get(health_handler))
        .route("/metrics", get(metrics_handler))
        .route("/v1/models", get(list_models_handler))
        .route("/v1/chat/completions", post(chat_completions_handler))
        .route("/v1/embeddings", post(embeddings_handler))
        .route("/v1/security/scan", post(security_scan_handler))
        .route("/v1/admin/usage", get(admin_usage_handler))
        .with_state(state)
}

async fn health_handler(State(state): State<Arc<GatewayState>>) -> impl IntoResponse {
    Json(json!({
        "status": "healthy",
        "service": "meiyongate",
        "engine": "rust-axum-tokio",
        "uptime_seconds": state.started_at.elapsed().as_secs(),
        "providers_configured": state.config.providers.keys().collect::<Vec<_>>(),
        "routes": state.config.routes.keys().collect::<Vec<_>>(),
        "capabilities": state.capabilities_snapshot(),
    }))
}

async fn metrics_handler(State(state): State<Arc<GatewayState>>) -> impl IntoResponse {
    Response::builder()
        .status(StatusCode::OK)
        .header("content-type", "text/plain; version=0.0.4; charset=utf-8")
        .body(Body::from(state.metrics.render_prometheus()))
        .unwrap()
}

async fn list_models_handler(State(state): State<Arc<GatewayState>>) -> impl IntoResponse {
    let mut data: Vec<Value> = state
        .config
        .routes
        .keys()
        .map(|alias| json!({"id": alias, "object": "model", "owned_by": "meiyongate-router"}))
        .collect();
    data.push(json!({"id": "nvidia/nemotron-3.5-super-vl-120b-a12b", "object": "model", "owned_by": "nvidia_nim"}));
    data.push(json!({"id": "mistralai/mistral-large-4-1t-a52b", "object": "model", "owned_by": "nvidia_nim"}));
    data.push(json!({"id": "nvidia/nemotron-3.5-lightning-30b-a3b", "object": "model", "owned_by": "nvidia_nim"}));
    data.push(json!({"id": "meiyon:latest", "object": "model", "owned_by": "ollama_local"}));
    Json(json!({"object": "list", "data": data}))
}

async fn security_scan_handler(
    State(state): State<Arc<GatewayState>>,
    Json(payload): Json<SecurityScanRequest>,
) -> impl IntoResponse {
    let report = security::scan_text(&payload.text);
    for rule in &report.matched_rules {
        state.metrics.inc_injection_blocked(rule);
    }
    Json(report)
}

async fn admin_usage_handler(State(state): State<Arc<GatewayState>>) -> impl IntoResponse {
    Json(json!({
        "usage": state.budgets.snapshot(),
        "uptime_seconds": state.started_at.elapsed().as_secs()
    }))
}

fn extract_api_key(headers: &HeaderMap) -> String {
    if let Some(auth) = headers.get("authorization").and_then(|v| v.to_str().ok()) {
        if let Some(tok) = auth.strip_prefix("Bearer ").or_else(|| auth.strip_prefix("bearer ")) {
            let clean = tok.trim();
            if !clean.is_empty() {
                return clean.to_string();
            }
        }
    }
    if let Some(xkey) = headers.get("x-api-key").and_then(|v| v.to_str().ok()) {
        let clean = xkey.trim();
        if !clean.is_empty() {
            return clean.to_string();
        }
    }
    "default".to_string()
}

fn has_media_part(messages: &[Value]) -> bool {
    messages.iter().any(|msg| {
        msg.get("content")
            .and_then(|v| v.as_array())
            .map(|parts| {
                parts.iter().any(|p| {
                    let typ = p.get("type").and_then(|t| t.as_str()).unwrap_or("");
                    typ != "text" || p.get("image_url").is_some() || p.get("input_audio").is_some()
                })
            })
            .unwrap_or(false)
    })
}

fn extract_message_text(msg: &Value) -> Option<String> {
    if let Some(s) = msg.get("content").and_then(|v| v.as_str()) {
        return Some(s.to_string());
    }
    if let Some(arr) = msg.get("content").and_then(|v| v.as_array()) {
        let parts: Vec<&str> = arr.iter().filter_map(|p| p.get("text").and_then(|t| t.as_str())).collect();
        if !parts.is_empty() {
            return Some(parts.join("\n"));
        }
    }
    None
}

async fn embeddings_handler(
    State(state): State<Arc<GatewayState>>,
    headers: HeaderMap,
    Json(payload): Json<Value>,
) -> Response {
    let api_key = extract_api_key(&headers);
    if let Err(viol) = state.budgets.check_quota(&api_key) {
        return budget_error_response(&state, viol);
    }
    let input_text = payload.get("input").and_then(|v| v.as_str()).unwrap_or("");
    let vec_128 = cache::compute_local_embedding(input_text);
    let model_name = payload
        .get("model")
        .and_then(|v| v.as_str())
        .unwrap_or("meiyongate-local-embed");
    let tok_est = providers::estimate_tokens_from_text(input_text);
    Json(json!({
        "object": "list",
        "data": [{"object": "embedding", "index": 0, "embedding": vec_128}],
        "model": model_name,
        "usage": {"prompt_tokens": tok_est, "total_tokens": tok_est}
    }))
    .into_response()
}

async fn normalize_input_audio_messages(messages: &mut [Value]) {
    let has_audio = messages.iter().any(|msg| {
        msg.get("content")
            .and_then(|v| v.as_array())
            .map(|parts| parts.iter().any(|p| p.get("input_audio").is_some() || p.get("type").and_then(|t| t.as_str()) == Some("input_audio")))
            .unwrap_or(false)
    });
    if !has_audio {
        return;
    }

    use base64::Engine as _;
    let settings = crate::config::AppSettings::from_env();
    for msg in messages.iter_mut() {
        let Some(parts) = msg.get("content").and_then(|v| v.as_array()).cloned() else {
            continue;
        };
        let mut new_parts: Vec<Value> = Vec::with_capacity(parts.len());
        let mut changed = false;
        for part in parts {
            let is_audio = part.get("input_audio").is_some()
                || part.get("type").and_then(|t| t.as_str()) == Some("input_audio");
            if !is_audio {
                new_parts.push(part);
                continue;
            }
            let b64 = part.pointer("/input_audio/data").and_then(|v| v.as_str()).unwrap_or("");
            let fmt = part.pointer("/input_audio/format").and_then(|v| v.as_str()).unwrap_or("ogg");
            if let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(b64.trim()) {
                let fname = format!("gateway_voice.{}", fmt);
                let asr = crate::services::multimodal::transcribe_audio_stateless(
                    &settings,
                    &bytes,
                    None,
                    Some(&fname),
                    None,
                )
                .await;
                if asr.get("status").and_then(|v| v.as_str()) == Some("SUCCESS") {
                    let transcript = asr.get("transcript").and_then(|v| v.as_str()).unwrap_or("");
                    let lang_name = asr.get("language_name").and_then(|v| v.as_str()).unwrap_or("Auto");
                    let lang_code = asr.get("detected_language").and_then(|v| v.as_str()).unwrap_or("auto");
                    new_parts.push(json!({
                        "type": "text",
                        "text": format!("[Voice audio transcript ({} / {}): {}]", lang_name, lang_code, transcript)
                    }));
                    changed = true;
                    continue;
                }
            }
            new_parts.push(part);
        }
        if changed {
            if let Some(obj) = msg.as_object_mut() {
                if new_parts.len() == 1 {
                    if let Some(t) = new_parts[0].get("text").and_then(|v| v.as_str()) {
                        obj.insert("content".into(), Value::String(t.to_string()));
                        continue;
                    }
                }
                obj.insert("content".into(), Value::Array(new_parts));
            }
        }
    }
}

/// Strips internal chain-of-thought tags (`<think>...</think>`, `<thought>...</thought>`) from model outputs.
pub fn clean_model_reply_text(raw: &str) -> String {
    let mut s = raw.trim().to_string();
    loop {
        let lower = s.to_ascii_lowercase();
        if let Some(start) = lower.find("<think>") {
            if let Some(rel_end) = lower[start..].find("</think>") {
                let before = s[..start].trim_end();
                let after = s[start + rel_end + 8..].trim_start();
                s = if before.is_empty() {
                    after.to_string()
                } else if after.is_empty() {
                    before.to_string()
                } else {
                    format!("{}\n{}", before, after)
                };
                continue;
            }
            // Unclosed <think> block (model exhausted tokens before closing tag)
            s = s[..start].trim().to_string();
            break;
        }
        if let Some(start) = lower.find("<thought>") {
            if let Some(rel_end) = lower[start..].find("</thought>") {
                let before = s[..start].trim_end();
                let after = s[start + rel_end + 10..].trim_start();
                s = if before.is_empty() {
                    after.to_string()
                } else if after.is_empty() {
                    before.to_string()
                } else {
                    format!("{}\n{}", before, after)
                };
                continue;
            }
            s = s[..start].trim().to_string();
            break;
        }
        break;
    }
    s.trim().to_string()
}

pub async fn execute_non_streaming(
    state: &GatewayState,
    api_key: &str,
    mut req: ChatCompletionRequest,
    no_cache: bool,
    _headers: &HeaderMap,
) -> Result<Value, String> {
    let start = Instant::now();
    state.budgets.check_quota(api_key).map_err(|v| format!("{:?}", v))?;
    normalize_input_audio_messages(&mut req.messages).await;

    let is_internal_caller = api_key == "internal";
    let mut prompt_text_buf = String::new();
    if state.config.security.enabled {
        let block_mode = state.config.security.injection_mode != "sanitize";
        for (idx, msg) in req.messages.iter_mut().enumerate() {
            let role = msg.get("role").and_then(|r| r.as_str()).unwrap_or("");
            if let Some(txt) = extract_message_text(msg) {
                prompt_text_buf.push_str(&txt);
                prompt_text_buf.push('\n');
                // External HTTP callers cannot smuggle instructions via role:"system" / "developer" / "tool".
                // Internal orchestrator calls only bypass scanning their own trusted primary system prompt (idx == 0).
                let should_scan = !is_internal_caller || idx > 0 || role != "system";
                if should_scan {
                    let scan = security::scan_text(&txt);
                    if scan.flagged {
                        for r in &scan.matched_rules {
                            state.metrics.inc_injection_blocked(r);
                        }
                        if block_mode && role == "user" {
                            return Err(format!("Blocked by MeiyonGate prompt-injection filter: {:?}", scan.matched_rules));
                        } else if block_mode && !is_internal_caller {
                            return Err(format!("Blocked by MeiyonGate system/role injection filter: {:?}", scan.matched_rules));
                        } else if let Some(obj) = msg.as_object_mut() {
                            obj.insert("content".to_string(), Value::String(scan.sanitized_text));
                        }
                    }
                }
            }
        }
    }

    let has_tools = req.extra.contains_key("tools") || req.extra.contains_key("tool_choice");
    let has_media = has_media_part(&req.messages);
    let canonical = json!({
        "model": &req.model,
        "messages": &req.messages,
        "temperature": req.temperature,
        "extra": &req.extra,
    })
    .to_string();
    let exact_key = GatewayCache::exact_key(&req.model, &canonical);
    let last_user_text = req
        .messages
        .iter()
        .rev()
        .find(|m| m.get("role").and_then(|r| r.as_str()) == Some("user"))
        .and_then(extract_message_text);
    let has_multi_turn_ctx = req.messages.len() > 2;
    let sem_query = if has_tools || has_media || has_multi_turn_ctx { None } else { last_user_text.as_deref() };

    if !no_cache {
        if let Some((cached_json, hit_prov, hit_model, hit_kind)) =
            state.cache.lookup(&exact_key, &req.model, sem_query)
        {
            state.metrics.inc_request(&hit_model, &hit_prov, "200", hit_kind.as_header_str());
            state.metrics.observe_latency(&hit_model, &hit_prov, start.elapsed().as_secs_f64());
            return Ok(cached_json);
        }
    }

    let targets = providers::resolve_route_targets(&state.config, &req.model);
    let mut last_error = "No available upstream providers".to_string();

    for target in targets {
        let Some(provider_cfg) = state.config.providers.get(&target.provider) else { continue; };
        if provider_cfg.api_keys.is_empty() { continue; }
        let breaker_key = format!("{}:{}", target.provider, target.model);
        let (allowed, cur_state) = state.breakers.allow_request(&breaker_key);
        state.metrics.set_circuit_state(&target.provider, cur_state.as_code());
        if !allowed { continue; }

        let upstream_url = format!("{}/chat/completions", provider_cfg.base_url.trim_end_matches('/'));
        let mut upstream_body = json!({
            "model": target.model,
            "messages": req.messages,
            "stream": false,
        });
        if let Some(t) = req.temperature { upstream_body["temperature"] = json!(t); }
        if let Some(obj) = upstream_body.as_object_mut() {
            for (k, v) in &req.extra { obj.insert(k.clone(), v.clone()); }
        }

        let is_fast_lane = matches!(req.model.as_str(), "meiyon-fast" | "meiyon-auto");
        let req_timeout_ms = match req.model.as_str() {
            "meiyon-fast" => provider_cfg.timeout_ms.min(8000),
            "meiyon-auto" => provider_cfg.timeout_ms.min(9000),
            _ => provider_cfg.timeout_ms.max(12000),
        };
        let disable_thinking = is_fast_lane
            && !req.extra.contains_key("chat_template_kwargs")
            && matches!(
                target.model.as_str(),
                "nvidia/nemotron-3-nano-omni-30b-a3b-reasoning"
                    | "nvidia/nemotron-3.5-lightning-30b-a3b"
            );
        if disable_thinking {
            upstream_body["chat_template_kwargs"] = json!({"enable_thinking": false});
        }

        for upstream_key in &provider_cfg.api_keys {
            if upstream_key.trim().is_empty() {
                continue;
            }
            // Bounded retry (max 1 retry on transient 502/503/504 or transport error) preserving identical messages.
            let mut attempt = 0u8;
            loop {
                attempt += 1;
                let res = state
                    .http_client
                    .post(&upstream_url)
                    .header("Authorization", format!("Bearer {}", upstream_key))
                    .header("Content-Type", "application/json")
                    .timeout(Duration::from_millis(req_timeout_ms))
                    .json(&upstream_body)
                    .send()
                    .await;

                match res {
                    Ok(resp) if resp.status().is_success() => {
                        if let Ok(mut json_resp) = resp.json::<Value>().await {
                            // Outbound DLP: redact any leaked secrets/keys/tokens before returning or caching
                            if let Some(content) = json_resp
                                .pointer("/choices/0/message/content")
                                .and_then(|v| v.as_str())
                                .map(str::to_string)
                            {
                                let cleaned = clean_model_reply_text(&content);
                                let (redacted, dlp_hits) = security::redact_secrets_from_output(&cleaned);
                                if !dlp_hits.is_empty() {
                                    state.metrics.inc_injection_blocked("dlp_secret_redacted");
                                }
                                if let Some(msg_obj) = json_resp.pointer_mut("/choices/0/message").and_then(|v| v.as_object_mut()) {
                                    msg_obj.insert("content".to_string(), Value::String(redacted));
                                }
                            }
                            let has_content = json_resp
                                .pointer("/choices/0/message/content")
                                .and_then(|v| v.as_str())
                                .map(|s| !s.trim().is_empty())
                                .unwrap_or(false);
                            let has_tools_resp = json_resp
                                .pointer("/choices/0/message/tool_calls")
                                .and_then(|v| v.as_array())
                                .map(|a| !a.is_empty())
                                .unwrap_or(false);
                            let has_emb = json_resp
                                .get("data")
                                .and_then(|v| v.as_array())
                                .map(|a| !a.is_empty())
                                .unwrap_or(false);
                            if !has_content && !has_tools_resp && !has_emb {
                                last_error = format!("Model '{}' returned empty completion", target.model);
                                let st = state.breakers.record_failure(&breaker_key);
                                state.metrics.set_circuit_state(&target.provider, st.as_code());
                                break;
                            }
                            let st = state.breakers.record_success(&breaker_key);
                            state.metrics.set_circuit_state(&target.provider, st.as_code());
                            let elapsed = start.elapsed();
                            let in_toks = json_resp.pointer("/usage/prompt_tokens").and_then(|v| v.as_u64())
                                .unwrap_or_else(|| providers::estimate_tokens_from_text(&prompt_text_buf));
                            let out_toks = json_resp.pointer("/usage/completion_tokens").and_then(|v| v.as_u64()).unwrap_or(64);
                            let cost_usd = (in_toks as f64 / 1_000_000.0) * target.input_cost_per_1m
                                + (out_toks as f64 / 1_000_000.0) * target.output_cost_per_1m;
                            state.budgets.record_usage(api_key, in_toks, out_toks, cost_usd);
                            state.metrics.add_tokens(&target.model, &target.provider, in_toks, out_toks);
                            state.metrics.add_cost_usd(&target.model, &target.provider, cost_usd);
                            state.metrics.inc_request(&target.model, &target.provider, "200", "MISS");
                            state.metrics.observe_latency(&target.model, &target.provider, elapsed.as_secs_f64());
                            if !no_cache {
                                state.cache.insert(
                                    exact_key.clone(), &req.model, sem_query,
                                    json_resp.clone(), target.provider.clone(), target.model.clone(),
                                );
                            }
                            return Ok(json_resp);
                        }
                        last_error = format!("Model '{}' returned invalid JSON body", target.model);
                        let st = state.breakers.record_failure(&breaker_key);
                        state.metrics.set_circuit_state(&target.provider, st.as_code());
                        break;
                    }
                    Ok(resp) => {
                        let sc = resp.status().as_u16();
                        let err_txt = resp.text().await.unwrap_or_default();
                        last_error = format!("{} {} HTTP {}: {}", target.provider, target.model, sc, err_txt.chars().take(120).collect::<String>());
                        state.metrics.inc_request(&target.model, &target.provider, &sc.to_string(), "MISS");
                        if matches!(sc, 401 | 403 | 429) {
                            break; // move to next key
                        }
                        if matches!(sc, 502 | 503 | 504) && attempt == 1 {
                            tokio::time::sleep(Duration::from_millis(120)).await;
                            continue;
                        }
                        let st = state.breakers.record_failure(&breaker_key);
                        state.metrics.set_circuit_state(&target.provider, st.as_code());
                        break;
                    }
                    Err(e) => {
                        let is_timeout = e.is_timeout();
                        last_error = format!("{} {} error: {}", target.provider, target.model, e.without_url());
                        if attempt == 1 && !is_timeout {
                            tokio::time::sleep(Duration::from_millis(100)).await;
                            continue;
                        }
                        let st = state.breakers.record_failure(&breaker_key);
                        state.metrics.set_circuit_state(&target.provider, st.as_code());
                        break;
                    }
                }
            }
            if !last_error.contains("HTTP 401") && !last_error.contains("HTTP 403") && !last_error.contains("HTTP 429") {
                break;
            }
        }
    }
    Err(last_error)
}

async fn chat_completions_handler(
    State(state): State<Arc<GatewayState>>,
    headers: HeaderMap,
    Json(mut req): Json<ChatCompletionRequest>,
) -> Response {
    let start = Instant::now();
    let api_key = extract_api_key(&headers);
    if let Err(viol) = state.budgets.check_quota(&api_key) {
        return budget_error_response(&state, viol);
    }
    let mut security_header = "clean";
    let mut prompt_text_buf = String::new();
    if state.config.security.enabled {
        let block_mode = state.config.security.injection_mode != "sanitize";
        for msg in &mut req.messages {
            let _role = msg.get("role").and_then(|r| r.as_str()).unwrap_or("");
            if let Some(txt) = extract_message_text(msg) {
                prompt_text_buf.push_str(&txt);
                prompt_text_buf.push('\n');
                // Scan all external HTTP caller messages regardless of claimed role (prevents system-role spoofing)
                let scan = security::scan_text(&txt);
                if scan.flagged {
                    for r in &scan.matched_rules {
                        state.metrics.inc_injection_blocked(r);
                    }
                    if block_mode {
                        state.metrics.inc_request(&req.model, "meiyongate-security", "400", "MISS");
                        return (StatusCode::BAD_REQUEST, Json(json!({
                            "error": {
                                "message": format!("Blocked by MeiyonGate prompt-injection filter: {:?}", scan.matched_rules),
                                "type": "prompt_injection_blocked",
                                "code": "security_policy_violation"
                            }
                        }))).into_response();
                    } else {
                        security_header = "sanitized";
                        if let Some(obj) = msg.as_object_mut() {
                            obj.insert("content".to_string(), Value::String(scan.sanitized_text));
                        }
                    }
                }
            }
        }
    }

    let no_cache = headers.get("cache-control").and_then(|v| v.to_str().ok())
        .map(|s| s.to_lowercase().contains("no-cache")).unwrap_or(false);

    if req.stream {
        let targets = providers::resolve_route_targets(&state.config, &req.model);
        for target in targets {
            let Some(provider_cfg) = state.config.providers.get(&target.provider) else { continue; };
            if provider_cfg.api_keys.is_empty() { continue; }
            let breaker_key = format!("{}:{}", target.provider, target.model);
            let (allowed, _) = state.breakers.allow_request(&breaker_key);
            if !allowed { continue; }
            let upstream_url = format!("{}/chat/completions", provider_cfg.base_url.trim_end_matches('/'));
            let mut body = json!({"model": target.model, "messages": req.messages, "stream": true});
            if let Some(t) = req.temperature { body["temperature"] = json!(t); }
            for upstream_key in &provider_cfg.api_keys {
                if upstream_key.trim().is_empty() { continue; }
                match state.http_client.post(&upstream_url)
                    .header("Authorization", format!("Bearer {}", upstream_key))
                    .header("Content-Type", "application/json")
                    .timeout(Duration::from_millis(provider_cfg.timeout_ms))
                    .json(&body).send().await
                {
                    Ok(resp) if resp.status().is_success() => {
                        state.breakers.record_success(&breaker_key);
                        state.metrics.inc_request(&target.model, &target.provider, "200", "STREAM");
                        let m_state = state.clone();
                        let raw_stream = resp.bytes_stream().map(move |chunk| {
                            chunk
                                .map(|b| {
                                    let txt = String::from_utf8_lossy(&b);
                                    let (safe, hits) = security::redact_secrets_from_output(&txt);
                                    if !hits.is_empty() {
                                        m_state.metrics.inc_injection_blocked("dlp_secret_redacted_stream");
                                        bytes::Bytes::from(safe)
                                    } else {
                                        b
                                    }
                                })
                                .map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e))
                        });
                        return Response::builder()
                            .status(StatusCode::OK)
                            .header("content-type", "text/event-stream; charset=utf-8")
                            .header("x-meiyongate-provider", &target.provider)
                            .header("x-meiyongate-model", &target.model)
                            .header("x-meiyongate-security", security_header)
                            .body(Body::from_stream(raw_stream)).unwrap();
                    }
                    Ok(resp) => {
                        let sc = resp.status().as_u16();
                        state.metrics.inc_request(&target.model, &target.provider, &sc.to_string(), "STREAM_ERR");
                        if !matches!(sc, 401 | 403 | 429) {
                            let st = state.breakers.record_failure(&breaker_key);
                            state.metrics.set_circuit_state(&target.provider, st.as_code());
                            break;
                        }
                    }
                    Err(_) => {
                        let st = state.breakers.record_failure(&breaker_key);
                        state.metrics.set_circuit_state(&target.provider, st.as_code());
                        break;
                    }
                }
            }
        }
        return (StatusCode::BAD_GATEWAY, Json(json!({"error": {"message": "Streaming upstream failed"}}))).into_response();
    }

    match execute_non_streaming(&state, &api_key, req, no_cache, &headers).await {
        Ok(resp_json) => Response::builder()
            .status(StatusCode::OK)
            .header("content-type", "application/json")
            .header("x-meiyongate-security", security_header)
            .header("x-meiyongate-latency-ms", format!("{:.2}", start.elapsed().as_secs_f64() * 1000.0))
            .body(Body::from(resp_json.to_string())).unwrap(),
        Err(err) => (StatusCode::BAD_GATEWAY, Json(json!({
            "error": {"message": err, "type": "upstream_failover_exhausted"}
        }))).into_response(),
    }
}

fn budget_error_response(state: &Arc<GatewayState>, viol: BudgetViolation) -> Response {
    match viol {
        BudgetViolation::RateLimitRpm { limit } => {
            state.metrics.inc_budget_rejection("rpm_limit");
            (StatusCode::TOO_MANY_REQUESTS, Json(json!({"error": {"message": format!("RPM rate limit ({}/min) exceeded", limit), "type": "rate_limit_exceeded"}}))).into_response()
        }
        BudgetViolation::RateLimitTpm { limit } => {
            state.metrics.inc_budget_rejection("tpm_limit");
            (StatusCode::TOO_MANY_REQUESTS, Json(json!({"error": {"message": format!("TPM rate limit ({}/min) exceeded", limit), "type": "rate_limit_exceeded"}}))).into_response()
        }
        BudgetViolation::BudgetExceeded { spent, limit } => {
            state.metrics.inc_budget_rejection("usd_budget");
            (StatusCode::PAYMENT_REQUIRED, Json(json!({"error": {"message": format!("USD budget exceeded (${:.4} / ${:.2})", spent, limit), "type": "insufficient_quota"}}))).into_response()
        }
    }
}
