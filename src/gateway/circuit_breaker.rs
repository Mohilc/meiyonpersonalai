use dashmap::DashMap;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CircuitState {
    Closed,
    HalfOpen,
    Open,
}

impl CircuitState {
    pub fn as_code(self) -> u64 {
        match self {
            CircuitState::Closed => 0,
            CircuitState::HalfOpen => 1,
            CircuitState::Open => 2,
        }
    }
}

struct BreakerEntry {
    failures: u32,
    state: CircuitState,
    opened_at: Option<Instant>,
    probe_in_flight: bool,
}

impl BreakerEntry {
    fn new() -> Self {
        Self {
            failures: 0,
            state: CircuitState::Closed,
            opened_at: None,
            probe_in_flight: false,
        }
    }
}

pub struct CircuitBreakerPool {
    entries: DashMap<String, BreakerEntry>,
    failure_threshold: u32,
    cooldown: Duration,
}

impl CircuitBreakerPool {
    pub fn new(failure_threshold: u32, cooldown_secs: u64) -> Self {
        Self {
            entries: DashMap::new(),
            failure_threshold: failure_threshold.max(1),
            cooldown: Duration::from_secs(cooldown_secs.max(1)),
        }
    }

    pub fn allow_request(&self, provider_key: &str) -> (bool, CircuitState) {
        let mut entry = self
            .entries
            .entry(provider_key.to_string())
            .or_insert_with(BreakerEntry::new);

        match entry.state {
            CircuitState::Closed => (true, CircuitState::Closed),
            CircuitState::Open => {
                if let Some(opened) = entry.opened_at {
                    if opened.elapsed() >= self.cooldown {
                        entry.state = CircuitState::HalfOpen;
                        entry.probe_in_flight = true;
                        return (true, CircuitState::HalfOpen);
                    }
                }
                (false, CircuitState::Open)
            }
            CircuitState::HalfOpen => {
                if !entry.probe_in_flight {
                    entry.probe_in_flight = true;
                    (true, CircuitState::HalfOpen)
                } else {
                    (false, CircuitState::HalfOpen)
                }
            }
        }
    }

    pub fn record_success(&self, provider_key: &str) -> CircuitState {
        let mut entry = self
            .entries
            .entry(provider_key.to_string())
            .or_insert_with(BreakerEntry::new);
        entry.failures = 0;
        entry.opened_at = None;
        entry.probe_in_flight = false;
        entry.state = CircuitState::Closed;
        CircuitState::Closed
    }

    pub fn record_failure(&self, provider_key: &str) -> CircuitState {
        let mut entry = self
            .entries
            .entry(provider_key.to_string())
            .or_insert_with(BreakerEntry::new);
        entry.failures += 1;
        entry.probe_in_flight = false;
        if entry.state == CircuitState::HalfOpen || entry.failures >= self.failure_threshold {
            entry.state = CircuitState::Open;
            entry.opened_at = Some(Instant::now());
        }
        entry.state
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_circuit_trips_and_recovers() {
        let pool = CircuitBreakerPool::new(2, 1);
        assert_eq!(pool.allow_request("p1").0, true);
        assert_eq!(pool.record_failure("p1"), CircuitState::Closed);
        assert_eq!(pool.record_failure("p1"), CircuitState::Open);
        assert_eq!(pool.allow_request("p1").0, false);

        std::thread::sleep(Duration::from_millis(1050));
        let (allowed, state) = pool.allow_request("p1");
        assert!(allowed);
        assert_eq!(state, CircuitState::HalfOpen);
        assert_eq!(pool.record_success("p1"), CircuitState::Closed);
    }
}
