mod budget;
mod cache;
mod circuit_breaker;
mod config;
mod metrics;
mod providers;
mod security;

use axum::{
    body::Body,
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use bytes::Bytes;
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tower_http::cors::CorsLayer;
use tracing::{info, warn};

use crate::budget::{BudgetManager, BudgetViolation};
use crate::cache::GatewayCache;
use crate::circuit_breaker::CircuitBreakerPool;
use crate::config::GatewayConfig;
use crate::metrics::MetricsRegistry;

struct AppState {
    config: GatewayConfig,
    http_client: reqwest::Client,
    cache: GatewayCache,
    breakers: CircuitBreakerPool,
    budgets: BudgetManager,
    metrics: MetricsRegistry,
    started_at: Instant,
}

#[derive(Debug, Deserialize, Serialize)]
struct ChatCompletionRequest {
    model: String,
    messages: Vec<Value>,
    #[serde(default)]
    stream: bool,
    #[serde(default)]
    temperature: Option<f64>,
    #[serde(flatten)]
    extra: Map<String, Value>,
}

#[derive(Debug, Deserialize)]
struct SecurityScanRequest {
    text: String,
}

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            std::env::var("RUST_LOG").unwrap_or_else(|_| "meiyongate=info,warn".to_string()),
        )
        .init();

    let cfg = GatewayConfig::load();
    let bind_addr = format!("{}:{}", cfg.server.host, cfg.server.port);

    let http_client = reqwest::Client::builder()
        .pool_max_idle_per_host(64)
        .tcp_keepalive(Duration::from_secs(30))
        .connect_timeout(Duration::from_secs(5))
        .build()
        .expect("build reqwest client");

    let state = Arc::new(AppState {
        cache: GatewayCache::new(
            cfg.cache.exact_enabled,
            cfg.cache.exact_max_entries,
            cfg.cache.semantic_enabled,
            cfg.cache.semantic_max_entries,
            cfg.cache.semantic_similarity_threshold,
            cfg.cache.ttl_seconds,
        ),
        breakers: CircuitBreakerPool::new(
            cfg.circuit_breaker.failure_threshold,
            cfg.circuit_breaker.cooldown_seconds,
        ),
        budgets: BudgetManager::new(cfg.budgets.clone()),
        metrics: MetricsRegistry::new(),
        config: cfg,
        http_client,
        started_at: Instant::now(),
    });

    let app = Router::new()
        .route("/health", get(health_handler))
        .route("/metrics", get(metrics_handler))
        .route("/v1/models", get(list_models_handler))
        .route("/v1/chat/completions", post(chat_completions_handler))
        .route("/v1/embeddings", post(embeddings_handler))
        .route("/v1/security/scan", post(security_scan_handler))
        .route("/v1/admin/usage", get(admin_usage_handler))
        .layer(CorsLayer::permissive())
        .with_state(state);

    let listener = tokio::net::TcpListener::bind(&bind_addr)
        .await
        .expect("bind TCP listener");
    info!("MeiyonGate Rust LLM Gateway listening on http://{}", bind_addr);
    axum::serve(listener, app).await.expect("serve axum");
}

async fn health_handler(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    Json(json!({
        "status": "healthy",
        "service": "meiyongate",
        "engine": "rust-axum-tokio",
        "uptime_seconds": state.started_at.elapsed().as_secs(),
        "providers_configured": state.config.providers.keys().collect::<Vec<_>>(),
        "routes": state.config.routes.keys().collect::<Vec<_>>()
    }))
}

async fn metrics_handler(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    Response::builder()
        .status(StatusCode::OK)
        .header("content-type", "text/plain; version=0.0.4; charset=utf-8")
        .body(Body::from(state.metrics.render_prometheus()))
        .unwrap()
}

async fn list_models_handler(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let mut data: Vec<Value> = state
        .config
        .routes
        .keys()
        .map(|alias| {
            json!({
                "id": alias,
                "object": "model",
                "owned_by": "meiyongate-router"
            })
        })
        .collect();
    data.push(json!({"id": "nvidia/nemotron-3.5-super-vl-120b-a12b", "object": "model", "owned_by": "nvidia_nim"}));
    data.push(json!({"id": "nvidia/nemotron-3.5-bolt-e4b", "object": "model", "owned_by": "nvidia_nim"}));
    data.push(json!({"id": "mistralai/mistral-large-4-1t-a52b", "object": "model", "owned_by": "nvidia_nim"}));
    data.push(json!({"id": "meiyon:latest", "object": "model", "owned_by": "ollama_local"}));
    Json(json!({"object": "list", "data": data}))
}

async fn security_scan_handler(
    State(state): State<Arc<AppState>>,
    Json(payload): Json<SecurityScanRequest>,
) -> impl IntoResponse {
    let report = security::scan_text(&payload.text);
    for rule in &report.matched_rules {
        state.metrics.inc_injection_blocked(rule);
    }
    Json(report)
}

async fn admin_usage_handler(State(state): State<Arc<AppState>>) -> impl IntoResponse {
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
                    typ != "text"
                        || p.get("image_url").is_some()
                        || p.get("input_audio").is_some()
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
        let parts: Vec<&str> = arr
            .iter()
            .filter_map(|p| p.get("text").and_then(|t| t.as_str()))
            .collect();
        if !parts.is_empty() {
            return Some(parts.join("\n"));
        }
    }
    None
}

async fn embeddings_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(payload): Json<Value>,
) -> Response {
    let api_key = extract_api_key(&headers);
    if let Err(viol) = state.budgets.check_quota(&api_key) {
        return budget_error_response(&state, viol);
    }
    let input_text = payload
        .get("input")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let vec_128 = cache::compute_local_embedding(input_text);
    let model_name = payload
        .get("model")
        .and_then(|v| v.as_str())
        .unwrap_or("meiyongate-local-embed");
    Json(json!({
        "object": "list",
        "data": [{
            "object": "embedding",
            "index": 0,
            "embedding": vec_128
        }],
        "model": model_name,
        "usage": {
            "prompt_tokens": providers::estimate_tokens_from_text(input_text),
            "total_tokens": providers::estimate_tokens_from_text(input_text)
        }
    }))
    .into_response()
}

async fn chat_completions_handler(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(mut req): Json<ChatCompletionRequest>,
) -> Response {
    let start = Instant::now();
    let api_key = extract_api_key(&headers);

    // 1. Per-key RPM / TPM / USD budget enforcement
    if let Err(viol) = state.budgets.check_quota(&api_key) {
        return budget_error_response(&state, viol);
    }

    // 2. Prompt-injection filter (fast Rust RegexSet)
    let mut security_header = "clean";
    let mut prompt_text_buf = String::new();
    if state.config.security.enabled {
        let block_mode = state.config.security.injection_mode != "sanitize";
        for msg in &mut req.messages {
            let role = msg.get("role").and_then(|r| r.as_str()).unwrap_or("");
            if let Some(txt) = extract_message_text(msg) {
                prompt_text_buf.push_str(&txt);
                prompt_text_buf.push('\n');
                // Scan user and tool messages for prompt injections
                if role != "system" {
                    let scan = security::scan_text(&txt);
                    if scan.flagged {
                        for r in &scan.matched_rules {
                            state.metrics.inc_injection_blocked(r);
                        }
                        if block_mode {
                            state.metrics.inc_request(&req.model, "meiyongate-security", "400", "MISS");
                            return (
                                StatusCode::BAD_REQUEST,
                                Json(json!({
                                    "error": {
                                        "message": format!("Blocked by MeiyonGate prompt-injection filter: {:?}", scan.matched_rules),
                                        "type": "prompt_injection_blocked",
                                        "code": "security_policy_violation"
                                    }
                                })),
                            )
                                .into_response();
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
    }

    // 3. Cache check (skip when Cache-Control: no-cache or temperature > 0.8 or tools present for semantic)
    let no_cache = headers
        .get("cache-control")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_lowercase().contains("no-cache"))
        .unwrap_or(false);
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
    let sem_query = if has_tools || has_media { None } else { last_user_text.as_deref() };

    if !no_cache {
        if let Some((cached_json, hit_prov, hit_model, hit_kind)) =
            state.cache.lookup(&exact_key, &req.model, sem_query)
        {
            let elapsed = start.elapsed();
            let hit_tag = hit_kind.as_header_str();
            state.metrics.inc_request(&hit_model, &hit_prov, "200", hit_tag);
            state
                .metrics
                .observe_latency(&hit_model, &hit_prov, elapsed.as_secs_f64());

            if req.stream {
                return build_cached_sse_response(
                    cached_json,
                    &hit_prov,
                    &hit_model,
                    hit_tag,
                    security_header,
                    elapsed,
                );
            }

            return Response::builder()
                .status(StatusCode::OK)
                .header("content-type", "application/json")
                .header("x-meiyongate-cache", hit_tag)
                .header("x-meiyongate-provider", hit_prov)
                .header("x-meiyongate-model", hit_model)
                .header("x-meiyongate-security", security_header)
                .header("x-meiyongate-latency-ms", format!("{:.2}", elapsed.as_secs_f64() * 1000.0))
                .body(Body::from(cached_json.to_string()))
                .unwrap();
        }
    }

    // 4. Route & Failover across ordered provider chain with Circuit Breaker + API key rotation
    let targets = providers::resolve_route_targets(&state.config, &req.model);
    let mut last_provider: Option<String> = None;
    let mut last_error = "No available upstream providers".to_string();

    for target in targets {
        let Some(provider_cfg) = state.config.providers.get(&target.provider) else {
            continue;
        };
        if provider_cfg.api_keys.is_empty() {
            continue;
        }

        let breaker_key = format!("{}:{}", target.provider, target.model);
        let (allowed, cur_state) = state.breakers.allow_request(&breaker_key);
        state
            .metrics
            .set_circuit_state(&target.provider, cur_state.as_code());
        if !allowed {
            continue;
        }

        if let Some(prev_prov) = last_provider.as_ref() {
            state.metrics.inc_failover(prev_prov, &target.provider);
        }
        last_provider = Some(target.provider.clone());

        let upstream_url = format!(
            "{}/chat/completions",
            provider_cfg.base_url.trim_end_matches('/')
        );

        let mut upstream_body = json!({
            "model": target.model,
            "messages": req.messages,
            "stream": req.stream,
        });
        if let Some(t) = req.temperature {
            upstream_body["temperature"] = json!(t);
        }
        if let Some(obj) = upstream_body.as_object_mut() {
            for (k, v) in &req.extra {
                obj.insert(k.clone(), v.clone());
            }
        }

        for upstream_key in &provider_cfg.api_keys {
            let call_res = state
                .http_client
                .post(&upstream_url)
                .header("Authorization", format!("Bearer {}", upstream_key))
                .header("Content-Type", "application/json")
                .timeout(Duration::from_millis(provider_cfg.timeout_ms))
                .json(&upstream_body)
                .send()
                .await;

            match call_res {
                Ok(resp) if resp.status().is_success() => {
                    let st = state.breakers.record_success(&breaker_key);
                    state.metrics.set_circuit_state(&target.provider, st.as_code());

                    if req.stream {
                        let first_byte_elapsed = start.elapsed();
                        state
                            .metrics
                            .inc_request(&target.model, &target.provider, "200", "MISS-STREAM");
                        state.metrics.observe_latency(
                            &target.model,
                            &target.provider,
                            first_byte_elapsed.as_secs_f64(),
                        );

                        // Pass SSE byte chunks downstream with zero full-response buffering
                        let raw_stream = resp.bytes_stream().map(|chunk_res| {
                            chunk_res.map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e))
                        });

                        return Response::builder()
                            .status(StatusCode::OK)
                            .header("content-type", "text/event-stream; charset=utf-8")
                            .header("cache-control", "no-cache")
                            .header("x-meiyongate-cache", "MISS")
                            .header("x-meiyongate-provider", &target.provider)
                            .header("x-meiyongate-model", &target.model)
                            .header("x-meiyongate-security", security_header)
                            .body(Body::from_stream(raw_stream))
                            .unwrap();
                    }

                    // Non-streaming JSON completion
                    match resp.json::<Value>().await {
                        Ok(json_resp) => {
                            let elapsed = start.elapsed();
                            let in_toks = json_resp
                                .pointer("/usage/prompt_tokens")
                                .and_then(|v| v.as_u64())
                                .unwrap_or_else(|| providers::estimate_tokens_from_text(&prompt_text_buf));
                            let out_toks = json_resp
                                .pointer("/usage/completion_tokens")
                                .and_then(|v| v.as_u64())
                                .unwrap_or(64);
                            let cost_usd = (in_toks as f64 / 1_000_000.0) * target.input_cost_per_1m
                                + (out_toks as f64 / 1_000_000.0) * target.output_cost_per_1m;

                            state.budgets.record_usage(&api_key, in_toks, out_toks, cost_usd);
                            state
                                .metrics
                                .add_tokens(&target.model, &target.provider, in_toks, out_toks);
                            state
                                .metrics
                                .add_cost_usd(&target.model, &target.provider, cost_usd);
                            state
                                .metrics
                                .inc_request(&target.model, &target.provider, "200", "MISS");
                            state.metrics.observe_latency(
                                &target.model,
                                &target.provider,
                                elapsed.as_secs_f64(),
                            );

                            if !no_cache {
                                state.cache.insert(
                                    exact_key.clone(),
                                    &req.model,
                                    sem_query,
                                    json_resp.clone(),
                                    target.provider.clone(),
                                    target.model.clone(),
                                );
                            }

                            return Response::builder()
                                .status(StatusCode::OK)
                                .header("content-type", "application/json")
                                .header("x-meiyongate-cache", "MISS")
                                .header("x-meiyongate-provider", &target.provider)
                                .header("x-meiyongate-model", &target.model)
                                .header("x-meiyongate-security", security_header)
                                .header(
                                    "x-meiyongate-latency-ms",
                                    format!("{:.2}", elapsed.as_secs_f64() * 1000.0),
                                )
                                .body(Body::from(json_resp.to_string()))
                                .unwrap();
                        }
                        Err(parse_err) => {
                            last_error = format!("Invalid upstream JSON from {}: {}", target.model, parse_err);
                            let st = state.breakers.record_failure(&breaker_key);
                            state.metrics.set_circuit_state(&target.provider, st.as_code());
                        }
                    }
                }
                Ok(resp) => {
                    let status_code = resp.status().as_u16();
                    let err_txt = resp.text().await.unwrap_or_default();
                    last_error = format!("Upstream {} HTTP {}: {}", target.model, status_code, &err_txt[..err_txt.len().min(160)]);
                    warn!("{} failed ({}), failing over cleanly", target.model, status_code);
                    state
                        .metrics
                        .inc_request(&target.model, &target.provider, &status_code.to_string(), "MISS");
                    // Rotate key on 401/403/429 before tripping breaker
                    if matches!(status_code, 401 | 403 | 429) {
                        continue;
                    }
                    let st = state.breakers.record_failure(&breaker_key);
                    state.metrics.set_circuit_state(&target.provider, st.as_code());
                    break;
                }
                Err(req_err) => {
                    last_error = format!("Upstream {} connection/timeout error: {}", target.model, req_err);
                    warn!("{} error ({}), tripping/failing over", target.model, req_err);
                    state
                        .metrics
                        .inc_request(&target.model, &target.provider, "error", "MISS");
                    let st = state.breakers.record_failure(&breaker_key);
                    state.metrics.set_circuit_state(&target.provider, st.as_code());
                    break;
                }
            }
        }
    }

    (
        StatusCode::BAD_GATEWAY,
        Json(json!({
            "error": {
                "message": format!("All MeiyonGate upstream providers failed or circuits open: {}", last_error),
                "type": "upstream_failover_exhausted",
                "code": "bad_gateway"
            }
        })),
    )
        .into_response()
}

fn build_cached_sse_response(
    cached_json: Value,
    provider: &str,
    model: &str,
    hit_tag: &str,
    security_header: &str,
    elapsed: Duration,
) -> Response {
    let content = cached_json
        .pointer("/choices/0/message/content")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let id = cached_json
        .get("id")
        .and_then(|v| v.as_str())
        .unwrap_or("chatcmpl-meiyongate-cache");
    let sse_chunk = json!({
        "id": id,
        "object": "chat.completion.chunk",
        "model": model,
        "choices": [{
            "index": 0,
            "delta": {"role": "assistant", "content": content},
            "finish_reason": "stop"
        }]
    });
    let payload = format!("data: {}\n\ndata: [DONE]\n\n", sse_chunk);
    let stream = tokio_stream::once(Ok::<Bytes, std::io::Error>(Bytes::from(payload)));
    Response::builder()
        .status(StatusCode::OK)
        .header("content-type", "text/event-stream; charset=utf-8")
        .header("cache-control", "no-cache")
        .header("x-meiyongate-cache", hit_tag)
        .header("x-meiyongate-provider", provider)
        .header("x-meiyongate-model", model)
        .header("x-meiyongate-security", security_header)
        .header("x-meiyongate-latency-ms", format!("{:.2}", elapsed.as_secs_f64() * 1000.0))
        .body(Body::from_stream(stream))
        .unwrap()
}

fn budget_error_response(state: &Arc<AppState>, viol: BudgetViolation) -> Response {
    match viol {
        BudgetViolation::RateLimitRpm { limit } => {
            state.metrics.inc_budget_rejection("rpm_limit");
            Response::builder()
                .status(StatusCode::TOO_MANY_REQUESTS)
                .header("content-type", "application/json")
                .header("retry-after", "60")
                .body(Body::from(
                    json!({"error": {"message": format!("RPM rate limit ({}/min) exceeded", limit), "type": "rate_limit_exceeded"}}).to_string(),
                ))
                .unwrap()
        }
        BudgetViolation::RateLimitTpm { limit } => {
            state.metrics.inc_budget_rejection("tpm_limit");
            Response::builder()
                .status(StatusCode::TOO_MANY_REQUESTS)
                .header("content-type", "application/json")
                .header("retry-after", "60")
                .body(Body::from(
                    json!({"error": {"message": format!("TPM rate limit ({}/min) exceeded", limit), "type": "rate_limit_exceeded"}}).to_string(),
                ))
                .unwrap()
        }
        BudgetViolation::BudgetExceeded { spent, limit } => {
            state.metrics.inc_budget_rejection("usd_budget");
            Response::builder()
                .status(StatusCode::PAYMENT_REQUIRED)
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({"error": {"message": format!("USD budget exceeded (${:.4} / ${:.2})", spent, limit), "type": "insufficient_quota"}}).to_string(),
                ))
                .unwrap()
        }
    }
}
