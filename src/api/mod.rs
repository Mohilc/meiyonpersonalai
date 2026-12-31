pub mod legacy_routes;
pub mod rpa_routes;

use crate::config::SharedSettings;
use crate::db::Db;
use crate::gateway::{gateway_router, GatewayState};
use crate::rpa::RpaRuntime;
use crate::security::constant_time_secret_matches;
use axum::{
    body::Body,
    extract::State,
    http::{header, HeaderValue, Method, Request, StatusCode},
    middleware::{self, Next},
    response::{Html, IntoResponse, Response},
    routing::get,
    Json, Router,
};
use serde_json::{json, Value};
use std::sync::Arc;
use tower_http::cors::{AllowOrigin, CorsLayer};
use tower_http::services::ServeDir;

#[derive(Clone)]
pub struct AppState {
    pub db: Db,
    pub settings: SharedSettings,
    pub gateway: Arc<GatewayState>,
    pub rpa: Arc<RpaRuntime>,
}

async fn root_banner(State(st): State<Arc<AppState>>) -> Json<Value> {
    let cfg = st.settings.read().unwrap().clone();
    Json(json!({
        "app": cfg.app_name,
        "version": cfg.app_version,
        "runtime": "pure-rust",
        "mode": "HEADLESS_TELEGRAM_ONLY",
        "persona": "meiyon-v3",
        "skills_count": 24,
        "readiness": crate::memory::hybrid_sync::get_readiness_state(),
        "memory_hybrid": "sqlite_wal_fts5+supabase_aes256gcm+gdrive",
        "control_center_url": "/control-center",
        "rpa_health": "/api/rpa/health",
        "gateway_health": "/health",
        "autonomy_mode": cfg.autonomy_mode,
        "auth_required": !cfg.api_token.trim().is_empty() || !cfg.user_tokens.is_empty(),
        "telegram_enabled": cfg.telegram_enabled,
    }))
}

async fn control_center_ui() -> Html<&'static str> {
    Html(include_str!("../ui/control_center.html"))
}

fn is_allowed_origin(origin: &str, configured: &[String]) -> bool {
    let low = origin.trim().trim_end_matches('/').to_lowercase();
    if low.starts_with("http://localhost:")
        || low == "http://localhost"
        || low.starts_with("https://localhost:")
        || low == "https://localhost"
        || low.starts_with("http://127.0.0.1:")
        || low == "http://127.0.0.1"
        || low.starts_with("https://127.0.0.1:")
        || low == "https://127.0.0.1"
    {
        return true;
    }
    configured.iter().any(|allowed| {
        let a = allowed.trim().trim_end_matches('/').to_lowercase();
        !a.is_empty() && (a == "*" || a == low)
    })
}

fn extract_query_token(query: Option<&str>) -> Option<String> {
    let q = query?;
    for pair in q.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            if k == "token" || k == "api_key" {
                let decoded = url::form_urlencoded::parse(v.as_bytes())
                    .next()
                    .map(|(dk, _)| dk.into_owned())
                    .unwrap_or_else(|| v.to_string());
                if !decoded.trim().is_empty() {
                    return Some(decoded.trim().to_string());
                }
            }
        }
    }
    None
}

fn extract_provided_api_token(headers: &axum::http::HeaderMap, path: &str, query: Option<&str>) -> String {
    let bearer = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.strip_prefix("Bearer ").or_else(|| s.strip_prefix("bearer ")))
        .map(str::trim)
        .unwrap_or("");
    let x_api_key = headers
        .get("x-api-key")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .unwrap_or("");
    let q_tok = if path == "/api/rpa/ws" {
        extract_query_token(query)
    } else {
        None
    };
    if !bearer.is_empty() {
        bearer.to_string()
    } else if !x_api_key.is_empty() {
        x_api_key.to_string()
    } else {
        q_tok.unwrap_or_default()
    }
}

/// Returns `(auth_enforced, resolved_user_id)`.
/// Never trusts client-supplied `user_id` when auth tokens are configured.
pub fn resolve_request_user(
    headers: &axum::http::HeaderMap,
    expected_single_token: &str,
    user_tokens: &[(String, String)],
) -> (bool, Option<String>) {
    let single = expected_single_token.trim();
    let auth_enforced = !single.is_empty() || !user_tokens.is_empty();
    if !auth_enforced {
        return (false, Some("default".to_string()));
    }
    let provided = extract_provided_api_token(headers, "", None);
    if provided.is_empty() {
        return (true, None);
    }
    for (uid, tok) in user_tokens {
        if constant_time_secret_matches(&provided, tok) {
            return (true, Some(uid.clone()));
        }
    }
    if !single.is_empty() && constant_time_secret_matches(&provided, single) {
        return (true, Some("default".to_string()));
    }
    (true, None)
}

async fn api_auth_and_security_headers(
    State(st): State<Arc<AppState>>,
    req: Request<Body>,
    next: Next,
) -> Response {
    let path = req.uri().path().to_string();
    let is_protected_route = (path.starts_with("/api/") || path.starts_with("/v1/admin/"))
        && path != "/api/webhooks/telegram";

    if is_protected_route && req.method() != Method::OPTIONS {
        let (expected_token, user_tokens) = {
            let cfg = st.settings.read().unwrap();
            (cfg.api_token.trim().to_string(), cfg.user_tokens.clone())
        };
        if !expected_token.is_empty() || !user_tokens.is_empty() {
            let provided = extract_provided_api_token(req.headers(), &path, req.uri().query());
            let mut matched = !expected_token.is_empty()
                && constant_time_secret_matches(&provided, &expected_token);
            if !matched && !provided.is_empty() {
                for (_, tok) in &user_tokens {
                    if constant_time_secret_matches(&provided, tok) {
                        matched = true;
                        break;
                    }
                }
            }
            if !matched {
                let mut unauth = (
                    StatusCode::UNAUTHORIZED,
                    Json(json!({
                        "detail": "Unauthorized: valid Authorization Bearer token or X-API-Key required."
                    })),
                )
                    .into_response();
                attach_security_headers(&mut unauth, false);
                return unauth;
            }
        }
    }

    let mut resp = next.run(req).await;
    attach_security_headers(&mut resp, path == "/control-center");
    resp
}

fn attach_security_headers(resp: &mut Response, is_html: bool) {
    let headers = resp.headers_mut();
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    headers.insert(
        header::HeaderName::from_static("referrer-policy"),
        HeaderValue::from_static("no-referrer"),
    );
    headers.insert(
        header::HeaderName::from_static("permissions-policy"),
        HeaderValue::from_static("camera=(), microphone=(), geolocation=()"),
    );
    if is_html {
        headers.insert(
            header::HeaderName::from_static("content-security-policy"),
            HeaderValue::from_static("default-src 'self'; script-src 'self' 'unsafe-inline'; script-src-attr 'none'; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; connect-src 'self' ws: wss:; object-src 'none'; base-uri 'self'; frame-ancestors 'none'"),
        );
    }
}

pub fn build_router(state: Arc<AppState>) -> Router {
    let (reports_dir, allowed_origins) = {
        let cfg = state.settings.read().unwrap();
        (cfg.reports_dir.clone(), cfg.allowed_origins.clone())
    };
    let _ = std::fs::create_dir_all(&reports_dir);

    let cors = CorsLayer::new()
        .allow_origin(AllowOrigin::predicate(move |origin, _| {
            origin
                .to_str()
                .map(|o| is_allowed_origin(o, &allowed_origins))
                .unwrap_or(false)
        }))
        .allow_methods([
            Method::GET,
            Method::POST,
            Method::PUT,
            Method::PATCH,
            Method::DELETE,
            Method::OPTIONS,
        ])
        .allow_headers([
            header::AUTHORIZATION,
            header::CONTENT_TYPE,
            header::HeaderName::from_static("x-api-key"),
            header::HeaderName::from_static("x-sync-secret"),
        ]);

    let app_router = Router::new()
        .route("/", get(root_banner))
        .route("/control-center", get(control_center_ui))
        .merge(rpa_routes::router())
        .merge(legacy_routes::router())
        .nest_service("/static/reports", ServeDir::new(reports_dir))
        .with_state(state.clone());

    app_router
        .merge(gateway_router(state.gateway.clone()))
        .layer(middleware::from_fn_with_state(
            state,
            api_auth_and_security_headers,
        ))
        .layer(cors)
}
