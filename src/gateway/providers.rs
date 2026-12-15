use crate::gateway::config::{GatewayConfig, RouteTarget};

/// Resolves an incoming requested model (virtual alias or concrete upstream model ID)
/// into an ordered list of candidate failover targets.
pub fn resolve_route_targets(cfg: &GatewayConfig, requested_model: &str) -> Vec<RouteTarget> {
    if let Some(chain) = cfg.routes.get(requested_model) {
        if !chain.is_empty() {
            return chain.clone();
        }
    }

    // Direct model passthrough + fallback chain from meiyon-auto
    let inferred_provider = if requested_model.contains(':') && !requested_model.contains('/') {
        "ollama_local"
    } else if requested_model.starts_with("gemini") {
        "gemini"
    } else {
        "nvidia_nim"
    };

    let mut targets = vec![RouteTarget {
        provider: inferred_provider.to_string(),
        model: requested_model.to_string(),
        input_cost_per_1m: 0.25,
        output_cost_per_1m: 0.75,
    }];

    if let Some(auto_chain) = cfg.routes.get("meiyon-auto") {
        for fallback in auto_chain {
            if !(fallback.provider == inferred_provider && fallback.model == requested_model) {
                targets.push(fallback.clone());
            }
        }
    }

    targets
}

pub fn estimate_tokens_from_text(text: &str) -> u64 {
    let chars = text.chars().count() as u64;
    (chars / 4).max(1)
}
