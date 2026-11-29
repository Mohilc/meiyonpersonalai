# MeiyonGate (Rust) vs Python FastAPI Gateway — Real Load-Test Benchmarks

Measured locally with **Grafana k6** (`40` virtual users, `10s` per run) against identical OpenAI mock upstream (`2ms` upstream latency) on Windows.

## Summary Comparison Table

| Scenario | Gateway | RPS (req/s) | p95 Latency | Avg Latency | RSS Memory (MB) | Error Rate |
| :--- | :--- | ---: | ---: | ---: | ---: | ---: |
| L1 Exact + L2 Semantic Cache | **MeiyonGate (Rust)** | **8516.3** | 11.52 ms | 4.27 ms | 10.8 MB | 0.0% |
| L1 Exact + L2 Semantic Cache | FastAPI Mirror (Python) | **1042.3** | 55.31 ms | 38.04 ms | 100.79 MB | 0.0% |
| Live Proxy + Regex Filter + Metrics | **MeiyonGate (Rust)** | **986.3** | 59.06 ms | 39.89 ms | 13.25 MB | 0.0% |
| Live Proxy + Regex Filter + Metrics | FastAPI Mirror (Python) | **168.7** | 649.29 ms | 235.03 ms | 100.4 MB | 0.0% |
