use dashmap::DashMap;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::time::{Duration, Instant};

const EMBED_DIM: usize = 128;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CacheHitKind {
    Exact,
    Semantic,
}

impl CacheHitKind {
    pub fn as_header_str(self) -> &'static str {
        match self {
            CacheHitKind::Exact => "HIT-EXACT",
            CacheHitKind::Semantic => "HIT-SEMANTIC",
        }
    }
}

#[derive(Clone)]
struct CachedPayload {
    response: Value,
    provider: String,
    model: String,
    created_at: Instant,
}

#[derive(Clone)]
struct SemanticEntry {
    model_key: String,
    embedding: Vec<f32>,
    response: Value,
    provider: String,
    model: String,
    created_at: Instant,
}

pub struct GatewayCache {
    exact_enabled: bool,
    exact_max: usize,
    semantic_enabled: bool,
    semantic_max: usize,
    sim_threshold: f32,
    ttl: Duration,
    exact_map: DashMap<String, CachedPayload>,
    semantic_map: DashMap<String, SemanticEntry>,
}

impl GatewayCache {
    pub fn new(
        exact_enabled: bool,
        exact_max: usize,
        semantic_enabled: bool,
        semantic_max: usize,
        sim_threshold: f32,
        ttl_seconds: u64,
    ) -> Self {
        Self {
            exact_enabled,
            exact_max: exact_max.max(16),
            semantic_enabled,
            semantic_max: semantic_max.max(16),
            sim_threshold: sim_threshold.clamp(0.5, 0.999),
            ttl: Duration::from_secs(ttl_seconds.max(1)),
            exact_map: DashMap::new(),
            semantic_map: DashMap::new(),
        }
    }

    pub fn exact_key(model: &str, canonical_payload: &str) -> String {
        let mut hasher = Sha256::new();
        hasher.update(model.as_bytes());
        hasher.update(b"::");
        hasher.update(canonical_payload.as_bytes());
        hex::encode(hasher.finalize())
    }

    pub fn lookup(
        &self,
        exact_key: &str,
        model_group: &str,
        semantic_query_text: Option<&str>,
    ) -> Option<(Value, String, String, CacheHitKind)> {
        if self.exact_enabled {
            if let Some(entry) = self.exact_map.get(exact_key) {
                if entry.created_at.elapsed() < self.ttl {
                    return Some((
                        entry.response.clone(),
                        entry.provider.clone(),
                        entry.model.clone(),
                        CacheHitKind::Exact,
                    ));
                }
            }
            self.exact_map.remove(exact_key);
        }

        if self.semantic_enabled {
            if let Some(text) = semantic_query_text {
                let query_vec = compute_local_embedding(text);
                let mut best: Option<(f32, Value, String, String)> = None;
                for item in self.semantic_map.iter() {
                    let e = item.value();
                    if e.model_key != model_group || e.created_at.elapsed() >= self.ttl {
                        continue;
                    }
                    let sim = cosine_similarity(&query_vec, &e.embedding);
                    if sim >= self.sim_threshold {
                        if best.as_ref().map(|b| sim > b.0).unwrap_or(true) {
                            best = Some((sim, e.response.clone(), e.provider.clone(), e.model.clone()));
                        }
                    }
                }
                if let Some((_, resp, prov, mod_name)) = best {
                    return Some((resp, prov, mod_name, CacheHitKind::Semantic));
                }
            }
        }
        None
    }

    pub fn insert(
        &self,
        exact_key: String,
        model_group: &str,
        semantic_query_text: Option<&str>,
        response: Value,
        provider: String,
        model: String,
    ) {
        let now = Instant::now();
        if self.exact_enabled {
            if self.exact_map.len() >= self.exact_max {
                if let Some(k) = self.exact_map.iter().next().map(|r| r.key().clone()) {
                    self.exact_map.remove(&k);
                }
            }
            self.exact_map.insert(
                exact_key.clone(),
                CachedPayload {
                    response: response.clone(),
                    provider: provider.clone(),
                    model: model.clone(),
                    created_at: now,
                },
            );
        }

        if self.semantic_enabled {
            if let Some(text) = semantic_query_text {
                if self.semantic_map.len() >= self.semantic_max {
                    if let Some(k) = self.semantic_map.iter().next().map(|r| r.key().clone()) {
                        self.semantic_map.remove(&k);
                    }
                }
                let emb = compute_local_embedding(text);
                self.semantic_map.insert(
                    exact_key,
                    SemanticEntry {
                        model_key: model_group.to_string(),
                        embedding: emb,
                        response,
                        provider,
                        model,
                        created_at: now,
                    },
                );
            }
        }
    }
}

/// Fast local feature-hashing embedding over word unigrams + char trigrams (128-dim unit vector).
pub fn compute_local_embedding(text: &str) -> Vec<f32> {
    let mut vec = vec![0.0_f32; EMBED_DIM];
    let lower = text.trim().to_lowercase();
    for token in lower.split(|c: char| !c.is_alphanumeric()).filter(|t| !t.is_empty()) {
        let h = fnv1a_hash(token.as_bytes());
        let idx = (h as usize) % EMBED_DIM;
        let sign = if (h >> 8) & 1 == 0 { 1.0 } else { -1.0 };
        vec[idx] += 2.0 * sign;

        let chars: Vec<char> = token.chars().collect();
        if chars.len() >= 3 {
            for win in chars.windows(3) {
                let trigram: String = win.iter().collect();
                let th = fnv1a_hash(trigram.as_bytes());
                let tidx = (th as usize) % EMBED_DIM;
                let tsign = if (th >> 8) & 1 == 0 { 1.0 } else { -1.0 };
                vec[tidx] += tsign;
            }
        }
    }
    let norm = vec.iter().map(|x| x * x).sum::<f32>().sqrt();
    if norm > 0.0 {
        for v in &mut vec {
            *v /= norm;
        }
    }
    vec
}

pub fn cosine_similarity(a: &[f32], b: &[f32]) -> f32 {
    a.iter().zip(b.iter()).map(|(x, y)| x * y).sum()
}

fn fnv1a_hash(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf29ce484222325;
    for &b in bytes {
        hash ^= b as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn test_exact_and_semantic_cache_hits() {
        let cache = GatewayCache::new(true, 100, true, 100, 0.80, 60);
        let resp = json!({"choices": [{"message": {"content": "Infosys is legit"}}]});
        let k1 = GatewayCache::exact_key("meiyon-auto", "Check Infosys company website validity");
        cache.insert(
            k1.clone(),
            "meiyon-auto",
            Some("Check Infosys company website validity"),
            resp.clone(),
            "nvidia_nim".into(),
            "test-model".into(),
        );

        let exact = cache.lookup(&k1, "meiyon-auto", Some("Check Infosys company website validity"));
        assert!(exact.is_some());
        assert_eq!(exact.unwrap().3, CacheHitKind::Exact);

        let k2 = GatewayCache::exact_key("meiyon-auto", "Check Infosys company website valid");
        let sem = cache.lookup(&k2, "meiyon-auto", Some("Check Infosys company website valid"));
        assert!(sem.is_some());
        assert_eq!(sem.unwrap().3, CacheHitKind::Semantic);
    }
}
