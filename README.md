---
title: Meiyon - Personal AI & Agentic RPA Platform
emoji: 🚀
colorFrom: blue
colorTo: indigo
sdk: docker
app_port: 7860
pinned: false
license: mit
---

# 🚀 Meiyon — Pure-Rust Executive Personal AI & Agentic RPA Platform

**Unified Single-Binary Rust Runtime** combining **MeiyonGate LLM Gateway**, **3-Tier Persistent Memory**, **8-Agent Collaborative Network**, **OKF + Hybrid RAG + JEV**, **Repaired Gmail/LinkedIn MCP**, **Telegram & WhatsApp Bots**, and a **Full Agentic RPA Engine + Live Control Center**.

---

## 1. Unified Pure-Rust Architecture (`src/`)

- **`src/gateway/`** — In-process **MeiyonGate** LLM failover router (NVIDIA NIM + Gemini + Fine-Tuned pools), L1/L2 exact+semantic cache, circuit breakers, cost/RPM budget tracker, Prometheus metrics (`/metrics`), and compiled Aho-Corasick/RegexSet prompt-injection scanner (`/v1/security/scan`).
- **`src/memory/`** — **3-Tier Persistent Memory Pipeline**: Tier 0 (`core_memories` standing identity/rules), Tier 1 (rolling 8-turn buffer + automatic session summarizer), and Tier 2 (`episodic_memories` vector search with hybrid `0.65·Cosine + 0.20·Recency + 0.15·Importance` scoring and `ADD`/`UPDATE`/`DELETE`/`NOOP` extraction).
- **`src/mcp/`** — Repaired **Model Context Protocol** integrations:
  - `gmail.rs`: Cooldown-recovering Zapier Gmail MCP + Google OAuth 2.0 Gmail REST API + pure-Rust `tokio-rustls` TLS IMAP (`993`) + `lettre` TLS SMTP (`465`), strictly gated by HITL approvals.
  - `linkedin.rs`: Compliant LinkedIn OAuth2 / Zapier MCP integration + career matching + `<300`-char invite & HITL post gates.
  - `registry.rs` & `tasks.rs`: Tool permission validation (`rpa_tool_policies`), connection health persistence (`rpa_mcp_connections`), and Zapier Tasks sync.
- **`src/rpa/`** — **Full Agentic RPA Platform**:
  - `orchestrator.rs`: 11-state task lifecycle (`CREATED`, `PLANNING`, `VALIDATING`, `WAITING_FOR_APPROVAL`, `QUEUED`, `RUNNING`, `PAUSED`, `COMPLETED`, `FAILED`, `CANCELLED`), natural-language DAG planner, workflow template CRUD.
  - `workflow_engine.rs`: Checkpoint-persistent DAG step executor with `tokio::time::timeout`, exponential retries, HITL approval pausing/resumption, and automatic crash recovery on restart.
  - `browser.rs`: Isolated Chromium CDP automation (`chromiumoxide`) with SSRF URL validation, semantic DOM inspection, screenshot capture, form autofill staging, and graceful HTTP+DOM fallback.
  - `desktop.rs`: Isolated desktop adapter (`enigo`) strictly enforcing `DESKTOP_ALLOWED_APPS` allowlist and mandatory HITL approval gates while blocking all arbitrary shell interpreters (`cmd`, `powershell`, `bash`, `sh`).
  - `scheduler.rs`: Recurring interval/cron workflow worker + due reminder delivery.
  - `automations.rs`: Path-jailed workspace file organizer, PDF text summarizer, Gmail placement triage, and career application draft pipelines.
- **`src/services/`** — 8-Agent Collaborative Network (`agents.rs` w/ cycle-safe peer `ask_agent_for_help`), Telegram long-poller + Twilio WhatsApp webhook (`bots.rs`), OKF+RAG+JEV (`okf.rs`, `rag_jev.rs`, `verification_rag.rs`), RL Contextual Bandit + dataset export (`rl.rs`), Career/ATS Tailoring (`career.rs`), Academic Attendance + Pure-Rust `printpdf` reports (`academic.rs`), Autofill (`autofill.rs`), Multimodal Vision/Voice (`multimodal.rs`), Supabase Cloud Storage/Backup (`supabase.rs`).
- **`src/api/` & `src/ui/control_center.html`** — Axum HTTP + WebSocket server (`/api/rpa/*`, `/api/rpa/ws`, all legacy `/api/*`, `/v1/*`, `/control-center`).

---

## 2. Quick Start (Local)

```powershell
# 1. Configure environment secrets
copy .env.example .env

# 2. Build & run the unified Pure-Rust server
.\run.ps1
# or: cargo run --release --bin meiyon
```

- **Headless Root Status (`GET /`)**: `http://127.0.0.1:8000/`
- **RPA Control Center SPA**: `http://127.0.0.1:8000/control-center`
- **RPA Health**: `http://127.0.0.1:8000/api/rpa/health`

---

## 3. Running Automated Rust Unit & E2E Tests

```powershell
cargo test
```

The Rust test suite validates:
1. All 10 Agentic RPA scenarios (NL DAG planning, validation, Chromium/HTTP SSRF blocking, permitted execution, HITL approval & rejection blocking, crash checkpoint recovery, scheduler CRUD, shell execution defense).
2. 3-Tier Persistent Memory persistence across sessions, correction `UPDATE` deduplication, and rolling summarization over 15+ turns.
3. 8-Agent Collaborative routing, OKF+RAG+JEV verification, AES-256-GCM credential vault roundtrip, email triage injection/scam defense, GreenHouse form autofill, and Academic PDF generation.

---

## 4. Docker & Cloud Deployment (Render / Hugging Face Spaces)

```bash
# Single binary + headless Chromium + Rustls image
docker build -t meiyon-rpa .
docker run -p 7860:7860 --env-file .env -v ./data:/app/data meiyon-rpa
```

Set secret environment variables (`NVIDIA_GENERAL_KEY`, `TELEGRAM_BOT_TOKEN`, `GMAIL_ADDRESS`, `GMAIL_APP_PASSWORD` or `GMAIL_OAUTH_*`, `RPA_VAULT_KEY`, `SUPABASE_URL`, `SUPABASE_KEY`) in Render or Hugging Face Space Secrets. Never commit `.env` files.
