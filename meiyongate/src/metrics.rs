use dashmap::DashMap;
use std::sync::atomic::{AtomicU64, Ordering};

const LATENCY_BUCKETS_SECS: &[f64] = &[
    0.001, 0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0, 30.0,
];

struct HistogramData {
    buckets: Vec<AtomicU64>,
    count: AtomicU64,
    sum_micros: AtomicU64,
}

impl HistogramData {
    fn new() -> Self {
        let buckets = (0..=LATENCY_BUCKETS_SECS.len())
            .map(|_| AtomicU64::new(0))
            .collect();
        Self {
            buckets,
            count: AtomicU64::new(0),
            sum_micros: AtomicU64::new(0),
        }
    }

    fn observe(&self, duration_secs: f64) {
        let micros = (duration_secs * 1_000_000.0).max(0.0) as u64;
        self.count.fetch_add(1, Ordering::Relaxed);
        self.sum_micros.fetch_add(micros, Ordering::Relaxed);
        for (idx, bound) in LATENCY_BUCKETS_SECS.iter().enumerate() {
            if duration_secs <= *bound {
                self.buckets[idx].fetch_add(1, Ordering::Relaxed);
            }
        }
        // +Inf bucket
        self.buckets[LATENCY_BUCKETS_SECS.len()].fetch_add(1, Ordering::Relaxed);
    }
}

pub struct MetricsRegistry {
    requests: DashMap<String, AtomicU64>,
    latencies: DashMap<String, HistogramData>,
    tokens: DashMap<String, AtomicU64>,
    cost_microusd: DashMap<String, AtomicU64>,
    circuit_states: DashMap<String, AtomicU64>,
    injections_blocked: DashMap<String, AtomicU64>,
    budget_rejections: DashMap<String, AtomicU64>,
    failovers: DashMap<String, AtomicU64>,
}

impl MetricsRegistry {
    pub fn new() -> Self {
        Self {
            requests: DashMap::new(),
            latencies: DashMap::new(),
            tokens: DashMap::new(),
            cost_microusd: DashMap::new(),
            circuit_states: DashMap::new(),
            injections_blocked: DashMap::new(),
            budget_rejections: DashMap::new(),
            failovers: DashMap::new(),
        }
    }

    pub fn inc_request(&self, model: &str, provider: &str, status: &str, cache: &str) {
        let key = format!(
            "model=\"{}\",provider=\"{}\",status=\"{}\",cache=\"{}\"",
            esc(model),
            esc(provider),
            esc(status),
            esc(cache)
        );
        self.requests
            .entry(key)
            .or_insert_with(|| AtomicU64::new(0))
            .fetch_add(1, Ordering::Relaxed);
    }

    pub fn observe_latency(&self, model: &str, provider: &str, duration_secs: f64) {
        let key = format!("model=\"{}\",provider=\"{}\"", esc(model), esc(provider));
        if let Some(h) = self.latencies.get(&key) {
            h.observe(duration_secs);
            return;
        }
        self.latencies
            .entry(key)
            .or_insert_with(HistogramData::new)
            .observe(duration_secs);
    }

    pub fn add_tokens(&self, model: &str, provider: &str, prompt_tokens: u64, completion_tokens: u64) {
        if prompt_tokens > 0 {
            let k_in = format!(
                "model=\"{}\",provider=\"{}\",direction=\"prompt\"",
                esc(model),
                esc(provider)
            );
            self.tokens
                .entry(k_in)
                .or_insert_with(|| AtomicU64::new(0))
                .fetch_add(prompt_tokens, Ordering::Relaxed);
        }
        if completion_tokens > 0 {
            let k_out = format!(
                "model=\"{}\",provider=\"{}\",direction=\"completion\"",
                esc(model),
                esc(provider)
            );
            self.tokens
                .entry(k_out)
                .or_insert_with(|| AtomicU64::new(0))
                .fetch_add(completion_tokens, Ordering::Relaxed);
        }
    }

    pub fn add_cost_usd(&self, model: &str, provider: &str, cost_usd: f64) {
        if cost_usd <= 0.0 {
            return;
        }
        let micro = (cost_usd * 1_000_000.0).round() as u64;
        let key = format!("model=\"{}\",provider=\"{}\"", esc(model), esc(provider));
        self.cost_microusd
            .entry(key)
            .or_insert_with(|| AtomicU64::new(0))
            .fetch_add(micro, Ordering::Relaxed);
    }

    pub fn set_circuit_state(&self, provider: &str, state_code: u64) {
        self.circuit_states
            .entry(provider.to_string())
            .or_insert_with(|| AtomicU64::new(state_code))
            .store(state_code, Ordering::Relaxed);
    }

    pub fn inc_injection_blocked(&self, rule: &str) {
        self.injections_blocked
            .entry(rule.to_string())
            .or_insert_with(|| AtomicU64::new(0))
            .fetch_add(1, Ordering::Relaxed);
    }

    pub fn inc_budget_rejection(&self, reason: &str) {
        self.budget_rejections
            .entry(reason.to_string())
            .or_insert_with(|| AtomicU64::new(0))
            .fetch_add(1, Ordering::Relaxed);
    }

    pub fn inc_failover(&self, from_provider: &str, to_provider: &str) {
        let key = format!(
            "from_provider=\"{}\",to_provider=\"{}\"",
            esc(from_provider),
            esc(to_provider)
        );
        self.failovers
            .entry(key)
            .or_insert_with(|| AtomicU64::new(0))
            .fetch_add(1, Ordering::Relaxed);
    }

    pub fn render_prometheus(&self) -> String {
        let mut out = String::with_capacity(4096);

        out.push_str("# HELP meiyongate_requests_total Total LLM gateway requests by model, provider, status and cache outcome.\n");
        out.push_str("# TYPE meiyongate_requests_total counter\n");
        for entry in self.requests.iter() {
            out.push_str(&format!(
                "meiyongate_requests_total{{{}}} {}\n",
                entry.key(),
                entry.value().load(Ordering::Relaxed)
            ));
        }

        out.push_str("# HELP meiyongate_request_duration_seconds End-to-end gateway latency histogram.\n");
        out.push_str("# TYPE meiyongate_request_duration_seconds histogram\n");
        for entry in self.latencies.iter() {
            let labels = entry.key();
            let h = entry.value();
            for (idx, bound) in LATENCY_BUCKETS_SECS.iter().enumerate() {
                out.push_str(&format!(
                    "meiyongate_request_duration_seconds_bucket{{{},le=\"{}\"}} {}\n",
                    labels,
                    bound,
                    h.buckets[idx].load(Ordering::Relaxed)
                ));
            }
            out.push_str(&format!(
                "meiyongate_request_duration_seconds_bucket{{{},le=\"+Inf\"}} {}\n",
                labels,
                h.buckets[LATENCY_BUCKETS_SECS.len()].load(Ordering::Relaxed)
            ));
            let sum_secs = h.sum_micros.load(Ordering::Relaxed) as f64 / 1_000_000.0;
            out.push_str(&format!(
                "meiyongate_request_duration_seconds_sum{{{}}} {:.6}\n",
                labels, sum_secs
            ));
            out.push_str(&format!(
                "meiyongate_request_duration_seconds_count{{{}}} {}\n",
                labels,
                h.count.load(Ordering::Relaxed)
            ));
        }

        out.push_str("# HELP meiyongate_tokens_total Total tokens processed per model and direction.\n");
        out.push_str("# TYPE meiyongate_tokens_total counter\n");
        for entry in self.tokens.iter() {
            out.push_str(&format!(
                "meiyongate_tokens_total{{{}}} {}\n",
                entry.key(),
                entry.value().load(Ordering::Relaxed)
            ));
        }

        out.push_str("# HELP meiyongate_cost_usd_total Estimated cumulative upstream cost in USD.\n");
        out.push_str("# TYPE meiyongate_cost_usd_total counter\n");
        for entry in self.cost_microusd.iter() {
            let usd = entry.value().load(Ordering::Relaxed) as f64 / 1_000_000.0;
            out.push_str(&format!("meiyongate_cost_usd_total{{{}}} {:.6}\n", entry.key(), usd));
        }

        out.push_str("# HELP meiyongate_circuit_breaker_state Provider circuit state (0=Closed, 1=HalfOpen, 2=Open).\n");
        out.push_str("# TYPE meiyongate_circuit_breaker_state gauge\n");
        for entry in self.circuit_states.iter() {
            out.push_str(&format!(
                "meiyongate_circuit_breaker_state{{provider=\"{}\"}} {}\n",
                esc(entry.key()),
                entry.value().load(Ordering::Relaxed)
            ));
        }

        out.push_str("# HELP meiyongate_prompt_injections_blocked_total Prompt-injection hits by matched rule.\n");
        out.push_str("# TYPE meiyongate_prompt_injections_blocked_total counter\n");
        for entry in self.injections_blocked.iter() {
            out.push_str(&format!(
                "meiyongate_prompt_injections_blocked_total{{rule=\"{}\"}} {}\n",
                esc(entry.key()),
                entry.value().load(Ordering::Relaxed)
            ));
        }

        out.push_str("# HELP meiyongate_budget_rejections_total Requests rejected by rate limit or budget cap.\n");
        out.push_str("# TYPE meiyongate_budget_rejections_total counter\n");
        for entry in self.budget_rejections.iter() {
            out.push_str(&format!(
                "meiyongate_budget_rejections_total{{reason=\"{}\"}} {}\n",
                esc(entry.key()),
                entry.value().load(Ordering::Relaxed)
            ));
        }

        out.push_str("# HELP meiyongate_failovers_total Cross-provider automatic failovers triggered.\n");
        out.push_str("# TYPE meiyongate_failovers_total counter\n");
        for entry in self.failovers.iter() {
            out.push_str(&format!(
                "meiyongate_failovers_total{{{}}} {}\n",
                entry.key(),
                entry.value().load(Ordering::Relaxed)
            ));
        }

        out
    }
}

fn esc(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}
