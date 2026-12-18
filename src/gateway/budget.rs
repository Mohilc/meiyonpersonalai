use crate::gateway::config::BudgetRule;
use dashmap::DashMap;
use serde::Serialize;
use std::collections::HashMap;
use std::time::{Duration, Instant};

struct KeyUsageState {
    window_start: Instant,
    window_requests: u64,
    window_tokens: u64,
    total_requests: u64,
    total_tokens: u64,
    total_cost_usd: f64,
}

impl KeyUsageState {
    fn new() -> Self {
        Self {
            window_start: Instant::now(),
            window_requests: 0,
            window_tokens: 0,
            total_requests: 0,
            total_tokens: 0,
            total_cost_usd: 0.0,
        }
    }

    fn reset_window_if_expired(&mut self) {
        if self.window_start.elapsed() >= Duration::from_secs(60) {
            self.window_start = Instant::now();
            self.window_requests = 0;
            self.window_tokens = 0;
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct UsageSnapshot {
    pub key_label: String,
    pub window_requests: u64,
    pub window_tokens: u64,
    pub total_requests: u64,
    pub total_tokens: u64,
    pub total_cost_usd: f64,
    pub remaining_usd_budget: f64,
}

#[derive(Debug, Clone)]
pub enum BudgetViolation {
    RateLimitRpm { limit: u64 },
    RateLimitTpm { limit: u64 },
    BudgetExceeded { spent: f64, limit: f64 },
}

pub struct BudgetManager {
    rules: HashMap<String, BudgetRule>,
    default_rule: BudgetRule,
    usage: DashMap<String, KeyUsageState>,
}

impl BudgetManager {
    pub fn new(rules: HashMap<String, BudgetRule>) -> Self {
        let default_rule = rules.get("default").cloned().unwrap_or_default();
        Self {
            rules,
            default_rule,
            usage: DashMap::new(),
        }
    }

    fn rule_for(&self, api_key: &str) -> &BudgetRule {
        self.rules.get(api_key).unwrap_or(&self.default_rule)
    }

    pub fn check_quota(&self, api_key: &str) -> Result<(), BudgetViolation> {
        let rule = self.rule_for(api_key);
        let mut entry = self
            .usage
            .entry(api_key.to_string())
            .or_insert_with(KeyUsageState::new);
        entry.reset_window_if_expired();

        if entry.total_cost_usd >= rule.max_usd_budget {
            return Err(BudgetViolation::BudgetExceeded {
                spent: entry.total_cost_usd,
                limit: rule.max_usd_budget,
            });
        }
        if entry.window_requests >= rule.requests_per_min {
            return Err(BudgetViolation::RateLimitRpm {
                limit: rule.requests_per_min,
            });
        }
        if entry.window_tokens >= rule.tokens_per_min {
            return Err(BudgetViolation::RateLimitTpm {
                limit: rule.tokens_per_min,
            });
        }

        entry.window_requests += 1;
        entry.total_requests += 1;
        Ok(())
    }

    pub fn record_usage(&self, api_key: &str, prompt_tokens: u64, completion_tokens: u64, cost_usd: f64) {
        let mut entry = self
            .usage
            .entry(api_key.to_string())
            .or_insert_with(KeyUsageState::new);
        entry.reset_window_if_expired();
        let total_toks = prompt_tokens + completion_tokens;
        entry.window_tokens += total_toks;
        entry.total_tokens += total_toks;
        entry.total_cost_usd += cost_usd;
    }

    pub fn snapshot(&self) -> Vec<UsageSnapshot> {
        self.usage
            .iter()
            .map(|r| {
                let k = r.key();
                let st = r.value();
                let rule = self.rule_for(k);
                let char_count = k.chars().count();
                let label = if char_count > 8 {
                    let prefix: String = k.chars().take(4).collect();
                    let suffix: String = k.chars().skip(char_count - 4).collect();
                    format!("{}...{}", prefix, suffix)
                } else {
                    k.clone()
                };
                UsageSnapshot {
                    key_label: label,
                    window_requests: st.window_requests,
                    window_tokens: st.window_tokens,
                    total_requests: st.total_requests,
                    total_tokens: st.total_tokens,
                    total_cost_usd: (st.total_cost_usd * 1_000_000.0).round() / 1_000_000.0,
                    remaining_usd_budget: ((rule.max_usd_budget - st.total_cost_usd).max(0.0) * 1_000_000.0).round() / 1_000_000.0,
                }
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_rpm_and_usd_budget_enforcement() {
        let mut rules = HashMap::new();
        rules.insert(
            "k_test".to_string(),
            BudgetRule {
                requests_per_min: 2,
                tokens_per_min: 500,
                max_usd_budget: 0.5,
            },
        );
        let mgr = BudgetManager::new(rules);
        assert!(mgr.check_quota("k_test").is_ok());
        assert!(mgr.check_quota("k_test").is_ok());
        assert!(matches!(mgr.check_quota("k_test"), Err(BudgetViolation::RateLimitRpm { .. })));

        mgr.record_usage("k_test", 100, 100, 0.55);
        assert!(matches!(mgr.check_quota("k_test"), Err(BudgetViolation::BudgetExceeded { .. })));
    }
}
