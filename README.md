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

# Meiyon — Pure-Rust Executive Personal AI & Agentic RPA Platform

![Meiyon Architecture Hero](assets/architecture_hero.png)

**Meiyon (`v0.2.0`)** is a unified, single-binary **Pure-Rust** Executive Personal AI Manager, LLM Failover Gateway (**MeiyonGate**), **3-Tier Persistent Memory** engine, **8-Agent Collaborative Network**, **Gmail & LinkedIn MCP Integration**, **Telegram/WhatsApp Copilot**, and **Agentic Robotic Process Automation (RPA)** platform built on **Axum**, **Tokio**, and **SQLite WAL**.

It connects natural-language chat (via Telegram, WhatsApp, or REST APIs) with checkpointed multi-step execution—checking live Gmail over TLS IMAP / OAuth2, evaluating phishing/scam risks with OKF + RAG + JEV, managing LinkedIn outreach, tracking academic attendance and assignments, filling career forms with headless Chromium CDP, and enforcing strict **Human-in-the-Loop (HITL)** approval before any external email, post, application, or desktop action runs.

---

## Table of Contents

1. [Core Capabilities](#1-core-capabilities)
2. [System Architecture](#2-system-architecture)
3. [8-Agent Collaborative Network](#3-8-agent-collaborative-network)
4. [RPA Orchestrator Lifecycle & Recovery](#4-rpa-orchestrator-lifecycle--recovery)
5. [Memory, OKF + RAG + JEV & Reinforcement Learning](#5-memory-okf--rag--jev--reinforcement-learning)
6. [Gmail, LinkedIn & MCP Integrations](#6-gmail-linkedin--mcp-integrations)
7. [Security Architecture](#7-security-architecture)
8. [Repository & Module Structure](#8-repository--module-structure)
9. [SQLite WAL Schema Overview](#9-sqlite-wal-schema-overview)
10. [API Reference](#10-api-reference)
11. [Telegram & WhatsApp Usage](#11-telegram--whatsapp-usage)
12. [Setup, Configuration & Deployment](#12-setup-configuration--deployment)
13. [Testing & Verification](#13-testing--verification)

---

## 1. Core Capabilities

- **Natural Human-Like Executive Copilot**: Conversational multi-agent responses via Telegram long-polling, Twilio WhatsApp webhooks, and REST endpoints—combining memory context, live tool outputs, and smooth cross-domain synthesis.
- **MeiyonGate In-Process LLM Router (`src/gateway/`)**: Failover routing across NVIDIA NIM, Google Gemini, and local fine-tuned models (Ollama/vLLM), backed by exact + semantic response caching, circuit breakers, RPM/TPM/USD budgets, Prometheus `/metrics`, and prompt-injection filtering (`/v1/security/scan`).
- **3-Tier Persistent Memory (`src/memory/`)**:
  - **Tier 0**: Standing identity facts and rules (`core_memories`).
  - **Tier 1**: Rolling recent session buffer (`session_turns`) + automatic running summarization (`session_summaries`).
  - **Tier 2**: Episodic long-term memories (`episodic_memories`) retrieved with hybrid cosine + recency + importance scoring and conflict-resolving `ADD` / `UPDATE` / `DELETE` / `NOOP` extraction.
- **Agentic RPA Engine (`src/rpa/`)**:
  - Natural-language DAG planning, reusable workflow templates, checkpointed step execution, timeouts/retries, recurring background scheduler, and automatic crash recovery on startup.
  - Headless **Chromium CDP** automation (`chromiumoxide`) with pre- and post-redirect SSRF validation, DOM inspection, screenshots, and application autofill.
  - **Allowlisted Desktop Adapter** (`enigo`) with mandatory HITL approvals and shell interpreter blocking.
- **Control Center Web UI (`/control-center`)**: Single-page Rust-served dashboard featuring Dashboard KPIs, live WebSocket event stream (`/api/rpa/ws`), **Gmail & LinkedIn Inbox + Credential Reconnect**, Automation Studio, Active Tasks, Browser Control, Desktop Automation, Approval Center, Workflow History, Scheduler, and 3-Tier Memory & MCP Inspector.

---

## 2. System Architecture

```mermaid
flowchart TB
    subgraph Channels["External Channels & UI"]
        TG["Telegram Bot<br/>(Long Poller & Webhook)"]
        WA["WhatsApp Bot<br/>(Twilio Signed Webhook)"]
        UI["Control Center SPA<br/>(/control-center + WebSocket)"]
        API["REST / OpenAI Clients<br/>(/api/*, /v1/*)"]
    end

    subgraph Edge["Axum Server & Security Edge (src/api/mod.rs)"]
        AUTH["Auth & Webhook Middleware<br/>(MEIYON_API_TOKEN, Telegram Secret, Twilio HMAC-SHA1)"]
        CORS["Restricted CORS & Security Headers<br/>(CSP script-src-attr 'none', X-Frame-Options DENY)"]
    end

    subgraph Intelligence["Multi-Agent & Cognitive Core"]
        MA["8-Agent Collaborative Network<br/>(Supervisor + Peer ask_agent_for_help)"]
        MEM["3-Tier Memory Manager<br/>(Core + Rolling Window + Episodic)"]
        JEV["OKF + Hybrid RAG + JEV<br/>(Verification & Scam Detection)"]
        RL["Contextual Bandit RL<br/>(UCB1 / Thompson + Replay)"]
        GW["MeiyonGate LLM Router<br/>(Failover, Cache, Breakers, Budgets, Injection Filter)"]
    end

    subgraph Execution["Agentic RPA & MCP Execution"]
        ORCH["RPA Orchestrator & Workflow Engine<br/>(DAG Planner, Checkpoints, Scheduler)"]
        HITL["HITL Approval Gate<br/>(Single-Use PENDING -> APPROVED -> EXECUTED)"]
        BR["Chromium CDP Browser<br/>(Pre/Post-Redirect SSRF Guard)"]
        DSK["Isolated Desktop Adapter<br/>(Allowlisted Apps Only)"]
        MCP["MCP Tool Integrations<br/>(Gmail IMAP/OAuth2/SMTP, LinkedIn, Tasks)"]
    end

    subgraph Storage["Persistence & Cloud"]
        DB[("SQLite WAL<br/>(data/manager.db)")]
        OKF[("Canonical OKF Markdown<br/>(knowledge/*.md)")]
        VAULT["AES-256-GCM Vault<br/>(data/.vault.key)"]
        SUPA["Supabase Storage / Cloud Backup"]
    end

    TG & WA & UI & API --> AUTH --> CORS
    CORS --> MA & ORCH & GW
    MA <--> MEM
    MA <--> JEV
    MA --> RL
    MA --> GW
    MA --> MCP
    ORCH --> HITL
    HITL --> BR & DSK & MCP
    MEM & JEV & ORCH & HITL <--> DB
    JEV <--> OKF
    VAULT <--> MCP
    DB --> SUPA
```

### Runtime Architecture Notes
1. **Single Process Topology**: `src/main.rs` initializes the `rustls` crypto provider, runs SQLite WAL migrations & baseline verification indexing, spawns background RPA task & scheduler workers (`RpaRuntime::spawn_workers`), spawns the concurrent Telegram poller (`bots::run_continuous_telegram_poller`), and serves all HTTP, WebSocket, MCP, RPA, UI, and MeiyonGate `/v1/*` routes through one `axum` server.
2. **Defense-in-Depth Untrusted Data Boundary**: Incoming emails, web pages, and LinkedIn messages pass through prompt-injection sanitization (`communication::sanitize_untrusted_content` / `gateway::security::scan_text`) before reaching prompts or persistence.

---

## 3. 8-Agent Collaborative Network

Defined in `AGENT_REGISTRY` (`src/services/agents.rs`), every user query is routed dynamically and specialists can invoke `ask_agent_for_help` with cycle detection (`max_depth = 3`, `max_handoffs = 4`) logged in `agent_handoffs`:

| Agent ID | Name | Role | Primary Tool Scope |
|---|---|---|---|
| `supervisor` | Meiyon Supervisor Agent | Master Router & Coordinator | Executive briefing, OKF/RAG+JEV lookup, memory tools, peer handoffs |
| `comms` | Communications & Inbox Agent | Gmail & LinkedIn Specialist | Live Gmail sync/read/reply/send (HITL), placement scan, LinkedIn inbox/profile/posts |
| `academic` | Academic Copilot Agent | Attendance & Assignments Specialist | College 75% attendance checks, subject logging, assignment tracking |
| `career` | Career & Autofill Agent | Applications, Jobs & Form Autofill | AI/ML job discovery, form parsing/autofill, resume tailoring, company verification |
| `planner` | Planner, Reminders & Memory Agent | Tasks, Reminders & Self-Learning | Task commitments, IST natural-time reminders, 3-tier memory CRUD, self-reflection |
| `research` | Web Research & Company Intel Agent | Google Search & Company Verifier | SerpApi/DuckDuckGo search, employer domain verification, OKF lookups |
| `security_rag` | Security & Hybrid OKF+RAG+JEV Agent | Evidence & Scam Verifier | 3-axis JEV scoring, sender domain trust verification, phishing risk triage |
| `perception` | Vision & Voice Multimodal Agent | Image Vision, OCR & Voice ASR | Screenshot/image analysis, OCR extraction, voice note transcription |

---

## 4. RPA Orchestrator Lifecycle & Recovery

`src/rpa/orchestrator.rs` and `src/rpa/workflow_engine.rs` manage durable multi-step DAG executions (`rpa_tasks`, `rpa_execution_steps`, `rpa_scheduled_workflows`). Shell interpreters (`cmd`, `cmd.exe`, `powershell`, `pwsh`, `bash`, `sh`, `zsh`, `wscript`, `cscript`) are rejected at planning, validation, and runtime boundaries.

```mermaid
stateDiagram-v2
    [*] --> CREATED
    CREATED --> PLANNING: NL / Template / Explicit Plan
    PLANNING --> VALIDATING: Tool Policy & Shell Check
    VALIDATING --> QUEUED: Plan Validated
    VALIDATING --> FAILED: Blocked Policy / Unsafe URL
    QUEUED --> RUNNING: Worker Dispatched
    RUNNING --> WAITING_FOR_APPROVAL: High-Risk / HITL Step
    WAITING_FOR_APPROVAL --> QUEUED: Approved via API or Bot
    WAITING_FOR_APPROVAL --> CANCELLED: Rejected by User
    RUNNING --> PAUSED: User Pause
    PAUSED --> QUEUED: User Resume
    RUNNING --> COMPLETED: All DAG Steps Done
    RUNNING --> FAILED: Step Retries / Timeout Exhausted
    FAILED --> QUEUED: User Retry
    [*] --> QUEUED: Startup Crash Recovery (RUNNING -> QUEUED)
```

- **Crash Recovery (`workflow_engine::recover_unfinished_tasks`)**: Any task left in `RUNNING` or `PLANNING` across an unclean restart is automatically transitioned back to `QUEUED` and resumed cleanly.
- **Scheduler (`src/rpa/scheduler.rs`)**: Polls `rpa_scheduled_workflows` and processes due IST reminders (`reminders::process_due_reminders`).

---

## 5. Memory, OKF + RAG + JEV & Reinforcement Learning

### A. 3-Tier Persistent Memory (`src/memory/`)
- **Tier 0 (`core_memories`)**: Key-value standing rules & user identity injected into `<user_memory>` system context.
- **Tier 1 (`session_turns` & `session_summaries`)**: Retains the latest conversation window and automatically rolls older turns into condensed session summaries.
- **Tier 2 (`episodic_memories`)**: Stores atomic declarative facts (`preference`, `fact`, `rule`, `task_outcome`, importance `1..=5`, 256-dim deterministic concept-clustered embeddings in `store.rs`). Retrieval ranks candidates via:
  $$\text{Score} = 0.65 \cdot \text{CosineSimilarity} + 0.20 \cdot \text{RecencyDecay} + 0.15 \cdot \text{NormalizedImportance}$$
- **Extractor (`extractor.rs`)**: Detects explicit `"remember that..."` triggers synchronously and runs background deduplication/conflict resolution (`ADD`, `UPDATE`, `DELETE`, `NOOP`).

### B. Hybrid OKF + RAG + JEV (`src/services/okf.rs`, `rag_jev.rs`, `verification_rag.rs`)
- **OKF (`knowledge/*.md`)**: Canonical Markdown files with YAML frontmatter covering academic policies, communications/MCP specs, multi-agent workflows, user profile/goals, and security rules.
- **Hybrid RAG + JEV**: Combines dense vector similarity + lexical keyword overlap + Reciprocal Rank Fusion (RRF) across emails, LinkedIn interactions, tasks, memories, OKF nodes, and Verification RAG trusted ATS domains—producing a verified `jev_verdict` and confidence score to detect spoofing/phishing (e.g., fake Google recruiting offers sent from free webmail).

### C. Reinforcement Learning & Fast Adaptive Routing (`src/services/rl.rs`, `src/gateway/config.rs`)
- **Hybrid UCB1 + Beta-Thompson Bandit (`rl_policy_arms`)**: Actively selects among human-communication & execution policies (`warm_concise`, `proactive_tool_first`, `clarify_confirm_gentle`, `focused_breakdown`) across context buckets and injects `build_rl_prompt_guidance` live into agent prompts.
- **Closed-Loop Implicit + HITL Reward Shaping**: Automatically rewards/penalizes prior episodes based on natural user feedback (`"thanks"` / `"too robotic, sound human"`), real HITL approval/rejection outcomes (`audit::decide_approval`), and response speed.
- **Memory Q-Scoring (`rl_memory_scores`)**: Tracks Bayesian utility (`q_score`) per episodic memory and adds a bounded RL boost during `MemoryStore::search_episodic_memories`.
- **GRPO Advantages & Contrastive DPO Export**: Computes normalized group-relative advantages over recent bucket rewards in `rl_episodes` and exports contrastive chosen/rejected DPO pairs + GRPO trajectories via `/api/training/export-rl`.
- **Low-Latency Fast Lane**: Populates virtual gateway aliases (`meiyon-fast`, `meiyon-auto`, `meiyon-reasoning`), runs multi-domain agents & email JEV checks concurrently (`join_all`), skips unnecessary RAG/tool bloat on casual turns, and runs post-turn persistence asynchronously.

---

## 6. Gmail, LinkedIn & MCP Integrations

### Gmail (`src/mcp/gmail.rs`)
Live inbox synchronization executes in strict reliability priority order:
1. **Google OAuth 2.0 Gmail REST API** (`gmail.googleapis.com` with automatic refresh token exchange when configured).
2. **Direct Pure-Rust TLS IMAP (`imap.gmail.com:993`)** via `tokio-rustls`: batched `FETCH` with exact IMAP `{N}` literal boundary reading, RFC 822 header parsing, RFC 2047 UTF-8/Base64/Q-encoding decoding, multipart MIME traversal, quoted-printable decoding, and HTML-to-text normalization.
3. **Zapier Gmail MCP** (supporting both JSON-RPC and `text/event-stream` SSE payloads, with cooldown recovery).
4. **Offline Sandbox Fallback** (only when `MCP_SIMULATION_FALLBACK=true` and live transports fail/are unset). All transport errors and `live_synced` flags are returned transparently in API responses and surfaced in bots & UI.

Outbound email (`gmail::send_email`) transmits via TLS SMTP (`smtp.gmail.com:465` via `lettre`) or Gmail OAuth2 REST API **only after** HITL approval consumption.

### LinkedIn (`src/mcp/linkedin.rs`)
1. **Official LinkedIn OAuth2 API** (`LINKEDIN_ACCESS_TOKEN` -> `https://api.linkedin.com/v2/userinfo`).
2. **Zapier LinkedIn MCP** (`ZAPIER_LINKEDIN_MCP_URL` JSON-RPC / SSE).
3. **LinkedIn Session Cookie (`LINKEDIN_LI_AT_COOKIE`)**: Handshakes `JSESSIONID` cleanly without redirect loops, explicitly detects invalidated/expired sessions (`302` or `li_at=delete me`), and surfaces `auth_status: "AUTH_REQUIRED"` with actionable diagnostics instead of failing silently.

---

## 7. Security Architecture

| Layer | Control Implemented | Source |
|---|---|---|
| **HITL Replay & Bypass Defense** | HTTP endpoints accept `approval_id` (not raw `approved: true`); `consume_approved_action_checked` validates tool binding + recipient/app/content match *before* atomically transitioning `APPROVED` -> `EXECUTED` | [audit.rs](src/services/audit.rs), [rpa_routes.rs](src/api/rpa_routes.rs), [legacy_routes.rs](src/api/legacy_routes.rs) |
| **API Auth, CORS & Headers** | Optional `MEIYON_API_TOKEN` (`Bearer` / `X-API-Key`) protecting `/api/*` & `/v1/admin/*`; origin-checked CORS (`ALLOWED_ORIGINS` + localhost); `X-Content-Type-Options: nosniff`, `X-Frame-Options: DENY`, `Referrer-Policy: no-referrer`, strict CSP (`script-src-attr 'none'`) | [mod.rs](src/api/mod.rs) |
| **Control Center XSS Safety** | Complete `escHtml(...)` sanitization + `data-*` attributes + delegated listeners (zero inline `onclick` HTML interpolation); redacted Zapier MCP URL capability paths | [control_center.html](src/ui/control_center.html), [registry.rs](src/mcp/registry.rs) |
| **SSRF Protection** | Blocks private/loopback/link-local/metadata IPv4/IPv6/NAT64 ranges + DNS resolution verification *before* request and **again after HTTP redirects** inside Chromium CDP | [ssrf.rs](src/security/ssrf.rs), [browser.rs](src/rpa/browser.rs) |
| **Cryptographic Vault & Webhooks** | AES-256-GCM encryption (`rpa_credentials_vault`) with per-install 256-bit `data/.vault.key` (no static default keys); constant-time comparison for Telegram `X-Telegram-Bot-Api-Secret-Token` & RFC 3174 HMAC-SHA1 verification for Twilio `X-Twilio-Signature` | [vault.rs](src/security/vault.rs), [config.rs](src/config.rs) |
| **Bot Sender Fail-Closed Lock** | Empty `TELEGRAM_ALLOWED_CHAT_ID` / `WHATSAPP_ALLOWED_NUMBER` denies access unless `TELEGRAM_ALLOW_OPEN_DM=true`; WhatsApp requires >=10 normalized numeric digits | [bots.rs](src/services/bots.rs) |
| **Path Jails & `.env` Allowlist** | `supabase_upload` jailed canonically to `reports_dir` / `rpa_workspace_dir` (blocking dotfiles, `.env`, `.db`, `.key`); `system_restore` jailed to `.db` inside `backup_dir`; runtime `mcp/config` refuses non-allowlisted keys (`RPA_VAULT_KEY`, `AUTONOMY_MODE`, etc.) and strips CR/LF/NUL | [legacy_routes.rs](src/api/legacy_routes.rs), [config.rs](src/config.rs) |

---

## 8. Repository & Module Structure

```text
agenticai/
├── Cargo.toml                         # Pure-Rust workspace dependencies (Axum, Tokio, Rusqlite, Chromiumoxide, Enigo, Lettre, Rustls)
├── Dockerfile                         # Multi-stage Debian bookworm-slim build + headless Chromium + libxdo
├── render.yaml                        # Render cloud service manifest
├── run.ps1 / start.sh                 # Local Windows launcher & container entrypoint
├── .env.example                       # Full environment template (all secrets redacted)
├── MCP_SETUP_GUIDE.md                 # Step-by-step Gmail / LinkedIn / Zapier MCP setup guide
├── knowledge/                         # Canonical OKF Markdown knowledge base (*.md)
├── docs/                              # Supplementary guides & benchmark visualizer
├── assets/                            # Architecture diagrams & UI previews
├── tests/
│   └── rust_integration_tests.rs      # End-to-end Rust integration & security regression suite
└── src/
    ├── main.rs                        # Async entrypoint: DB init, workers, Telegram poller, Axum server
    ├── lib.rs                         # Library crate exports
    ├── config.rs                      # Env loader, auto-generated secret keyfiles, allowlisted runtime .env updater
    ├── db.rs                          # SQLite WAL schema, seeds, hot online backup/restore
    ├── models/
    │   ├── core.rs                    # Profile, tasks, reminders, emails, academic, career, autofill models
    │   └── rpa.rs                     # 10-state TaskState, DAG steps, workflows, schedules, browser/desktop/security models
    ├── api/
    │   ├── mod.rs                     # Router composition, API token auth, CORS predicate, CSP & security headers
    │   ├── rpa_routes.rs              # /api/rpa/* & /api/rpa/ws endpoints
    │   └── legacy_routes.rs           # /api/profile, /tasks, /communication, /career, /academic, /memory, /webhooks, etc.
    ├── gateway/                       # MeiyonGate LLM Router
    │   ├── mod.rs                     # /health, /metrics, /v1/models, /v1/chat/completions, /v1/embeddings, /v1/security/scan
    │   ├── config.rs                  # Gateway route pools & rate limits
    │   ├── providers.rs               # NVIDIA NIM, Gemini & Ollama upstream dispatch + failover
    │   ├── cache.rs                   # Exact & cosine-semantic response cache
    │   ├── circuit_breaker.rs         # Per-provider circuit breaker state machine
    │   ├── budget.rs                  # RPM, TPM & USD budget tracking
    │   ├── metrics.rs                 # Prometheus text exposition
    │   └── security.rs                # Prompt-injection pattern scanner & sanitizer
    ├── memory/                        # 3-Tier Persistent Memory Pipeline
    │   ├── manager.rs                 # prepare_context & process_turn orchestrator
    │   ├── store.rs                   # SQLite CRUD, 256-dim concept embeddings & hybrid scoring
    │   ├── extractor.rs               # Trigger detection & ADD/UPDATE/DELETE/NOOP conflict resolution
    │   └── retriever.rs               # Prompt <user_memory> XML assembler
    ├── mcp/                           # Model Context Protocol Integrations
    │   ├── gmail.rs                   # OAuth2 REST + TLS IMAP + SMTP + Zapier SSE + MIME/RFC2047 decoder
    │   ├── linkedin.rs                # OAuth2 + Zapier MCP + Voyager cookie validator (AUTH_REQUIRED detection)
    │   ├── tasks.rs                   # SQLite + Zapier Tasks bridge
    │   └── registry.rs                # Tool registry, connection persistence (URL-redacted), policy dispatch
    ├── rpa/                           # Agentic RPA Runtime
    │   ├── orchestrator.rs            # NL DAG planner, plan validator, task/workflow CRUD
    │   ├── workflow_engine.rs         # Checkpointed async executor, retries, HITL suspension, crash recovery
    │   ├── browser.rs                 # Chromium CDP controller + SSRF-checked fallback
    │   ├── desktop.rs                 # Isolated desktop controller (enigo + app allowlist)
    │   ├── scheduler.rs               # Recurring workflow & due reminder ticker
    │   └── automations.rs             # File organizer, PDF summary, placement scanner, application draft pipelines
    ├── security/                      # Core Security Primitives
    │   ├── policy.rs                  # Autonomy modes, shell blocklist, per-tool risk policy, sync secret checks
    │   ├── ssrf.rs                    # URL scheme & private/metadata IP + DNS SSRF guard
    │   └── vault.rs                   # AES-256-GCM vault, random secret keyfiles, constant-time compare, Twilio HMAC-SHA1
    ├── services/                      # Executive Domain Services
    │   ├── agents.rs                  # 8-agent coordinator, peer ask_agent_for_help, tool loop, human-like synthesis
    │   ├── bots.rs                    # Telegram long-poller + WhatsApp webhook handler + slash commands
    │   ├── audit.rs                   # Audit log, HITL approvals & single-use consume_approved_action_checked
    │   ├── communication.rs           # Email triage, scam/injection flags, reply staging, LinkedIn guidance
    │   ├── okf.rs / rag_jev.rs / verification_rag.rs  # OKF index, Hybrid RRF+JEV verification, Google Drive vector sync
    │   ├── rl.rs                      # UCB1/Thompson bandit & RL/SFT dataset exporter
    │   ├── career.rs / autofill.rs    # Job matching, ATS tailoring, HTML form parsing & bookmarklet autofill
    │   ├── academic.rs                # Attendance tracking (<75% alerts), assignments, printpdf report export
    │   ├── reminders.rs / tasks.rs / briefing.rs / profile.rs / learning.rs
    │   ├── multimodal.rs / search.rs / supabase.rs / llm.rs
    └── ui/
        └── control_center.html        # XSS-hardened Control Center SPA
```

---

## 9. SQLite WAL Schema Overview

`src/db.rs` initializes SQLite in `WAL` mode with `foreign_keys = ON` and stores all domain, memory, RL, security, and RPA state:

- **Core & Personal Management**: `user_profile`, `tasks`, `reminders`, `system_settings`, `learned_memories`, `agent_conversations`, `agent_handoffs`
- **Communications & Career**: `email_messages`, `linkedin_interactions`, `job_listings`, `master_resumes`, `tailored_resumes`, `job_applications`, `autofill_history`, `verification_vectors`
- **Academic**: `attendance_records`, `assignments`
- **3-Tier Memory**: `core_memories`, `episodic_memories`, `session_summaries`, `session_turns`
- **Reinforcement Learning**: `rl_policy_arms`, `rl_episodes`, `rl_memory_scores`
- **Agentic RPA & Security**: `rpa_tasks`, `rpa_execution_steps`, `rpa_workflows`, `rpa_scheduled_workflows`, `rpa_browser_sessions`, `rpa_mcp_connections`, `rpa_tool_policies`, `rpa_credentials_vault`, `approvals`, `audit_logs`

---

## 10. API Reference

When `MEIYON_API_TOKEN` is set, send `Authorization: Bearer <token>` or `X-API-Key: <token>` on `/api/*` and `/v1/admin/*` routes (WebSockets accept `?token=<token>`). Webhooks use dedicated Telegram/Twilio verification headers.

### Control Center & System
- `GET /` — Runtime banner & service status
- `GET /control-center` — RPA Control Center web dashboard
- `GET /api/system/health` | `GET /api/system/gateway` | `POST /api/system/mode`
- `POST /api/system/backup` | `GET /api/system/backups` | `POST /api/system/restore`
- `GET/PUT /api/profile` | `GET /api/briefing`

### RPA Orchestrator, Browser, Desktop & MCP (`/api/rpa/*`)
- `GET /api/rpa/health` | `GET /api/rpa/history` | `GET /api/rpa/ws` (WebSocket event stream)
- `GET/POST /api/rpa/tasks` | `GET /api/rpa/tasks/{task_id}`
- `POST /api/rpa/tasks/{task_id}/{execute|pause|resume|cancel|retry}`
- `GET /api/rpa/approvals` | `POST /api/rpa/approvals/{approval_id}/{approve|reject}`
- `GET/POST /api/rpa/workflows` | `PUT/DELETE /api/rpa/workflows/{workflow_id}`
- `GET/POST /api/rpa/schedules` | `POST /api/rpa/schedules/{sched_id}/toggle` | `DELETE /api/rpa/schedules/{sched_id}`
- `GET/POST /api/rpa/browser/sessions` | `POST /api/rpa/browser/{navigate|inspect|screenshot}` | `DELETE /api/rpa/browser/sessions/{session_id}`
- `GET /api/rpa/desktop/status` | `POST /api/rpa/desktop/{launch|type}` *(HITL `approval_id` enforced)*
- `GET /api/rpa/mcp/{connections|tools}` | `POST /api/rpa/mcp/execute`

### Communications, Career, Academic & Bots
- `GET /api/communication/emails` | `POST /api/communication/emails/triage` | `POST /api/communication/emails/{email_id}/reply` | `POST /api/communication/emails/send` *(HITL `approval_id` enforced)*
- `GET /api/communication/linkedin/{guidance|interactions}` | `POST /api/communication/linkedin/{post-draft|connection-note|publish|refresh-session}`
- `GET /api/communication/mcp/status` | `POST /api/communication/mcp/{sync-emails|sync-linkedin|config|execute-approved/{approval_id}}`
- `GET /api/communication/agents` | `POST /api/communication/agent/{chat|workflow}`
- `POST /api/communication/{ocr/extract|ocr/analyze|vision/recognize|voice/recognize|agent/chat/multimodal}`
- `GET/POST /api/career/jobs` | `POST /api/career/jobs/discover` | `GET /api/career/jobs/{job_id}` | `GET/PUT /api/career/resume` | `POST /api/career/jobs/{job_id}/tailor` | `GET/POST /api/career/applications` | `PUT /api/career/applications/{app_id}`
- `GET /api/autofill/{supported-platforms|history}` | `POST /api/autofill/{parse|fill|execute}`
- `POST /api/academic/attendance` | `GET /api/academic/attendance/{summary|absent-history}` | `GET/POST /api/academic/assignments` | `PATCH /api/academic/assignments/{assignment_id}` | `GET /api/academic/report/pdf`
- `GET /api/webhooks/status` | `POST /api/webhooks/telegram` | `POST /api/webhooks/whatsapp` | `POST /api/webhooks/whatsapp/{simulate|send-message|send-template}`

### Memory, OKF + RAG + JEV, RL & Cloud
- `GET/POST/DELETE /api/memory` | `POST /api/memory/extract` | `DELETE /api/memory/{memory_id}`
- `GET/POST /api/learning/memories` | `DELETE /api/learning/memories/{memory_id}` | `POST /api/learning/{feedback|reflect}` | `GET /api/learning/{prompt-context|combined-list}`
- `GET /api/learning/rl/{status|episodes}` | `POST /api/learning/rl/reward`
- `POST /api/verification/{sync-drive|verify|rag-jev|okf/query|okf/promote}` | `GET /api/verification/{status|rag-jev/stats|okf}`
- `GET /api/training/{status|dataset|rl-dataset}` | `POST /api/training/{export|export-rl}`
- `GET /api/supabase/{status|files}` | `POST /api/supabase/{backup|restore|upload}`
- `GET /api/search/status` | `GET /api/search` | `POST /api/search/learn`

### MeiyonGate OpenAI-Compatible Endpoints
- `GET /health` | `GET /metrics` | `GET /v1/models` | `POST /v1/chat/completions` | `POST /v1/embeddings` | `POST /v1/security/scan` | `GET /v1/admin/usage`

---

## 11. Telegram & WhatsApp Usage

Send natural-language messages (e.g., *"check my Gmail and LinkedIn"*, *"find AI/ML internships and check attendance"*, *"remind me at 9pm to review resumes"*) or quick commands:

| Command | Action |
|---|---|
| `/start` or `/help` | Natural welcome & shortcut guide |
| `/briefing` | Daily snapshot: priorities, overdue tasks, pending approvals |
| `/emails` | Live Gmail sync + JEV & phishing risk check |
| `/email <n>` | Read full email `#n` |
| `/reply <n> [custom text]` | Draft a reply and stage HITL approval |
| `/linkedin` | Sync LinkedIn inbox / report session `AUTH_REQUIRED` status |
| `/attendance` | Overall & per-subject attendance (75% safety threshold) |
| `/tasks` / `/reminders` | View pending tasks, scheduled reminders & learned rules |
| `/approvals` | List pending HITL actions |
| `yes <id>` / `no <id>` | Approve (and dispatch) or reject an approval by ID prefix |
| `/agents` | View the 8 specialist agents |

---

## 12. Setup, Configuration & Deployment

### Prerequisites
- **Rust toolchain** (1.80+ recommended, edition 2021)
- Optional: **Chromium / Google Chrome** (`CHROME_BIN`) for full headless browser CDP automation
- On Linux desktop builds for `enigo` / TLS: `pkg-config`, `libxdo-dev`, `libssl-dev`

### Local Quick Start (Windows / Linux / macOS)

```powershell
# 1. Create local environment file from template
copy .env.example .env

# 2. Fill in your keys in .env:
#    - AI_PROVIDER="nvidia_nim" & NVIDIA_GENERAL_KEY / NVIDIA_REASONING_KEY
#    - GMAIL_ADDRESS & GMAIL_APP_PASSWORD (for TLS IMAP + SMTP)
#    - TELEGRAM_BOT_TOKEN & TELEGRAM_ALLOWED_CHAT_ID
#    - Optional: LINKEDIN_LI_AT_COOKIE, MEIYON_API_TOKEN, TWILIO_*, SUPABASE_*

# 3. Build & run the unified server
.\run.ps1
# or directly:
cargo run --release --bin meiyon
```

- **Control Center Dashboard**: `http://127.0.0.1:8000/control-center`
- **Root Banner**: `http://127.0.0.1:8000/`
- **RPA Health**: `http://127.0.0.1:8000/api/rpa/health`

### Key Security & Auth Environment Variables
See [.env.example](.env.example) for the complete reference:
- `MEIYON_API_TOKEN`: Enables mandatory `Bearer` / `X-API-Key` auth on `/api/*` and `/v1/admin/*`.
- `ALLOWED_ORIGINS`: Comma-separated production browser origins allowed by CORS (localhost allowed automatically).
- `TELEGRAM_ALLOWED_CHAT_ID` & `TELEGRAM_WEBHOOK_SECRET`: Locks Telegram DM access to owner chat ID(s) and verifies webhook calls (`TELEGRAM_ALLOW_OPEN_DM` defaults to `false`).
- `TWILIO_AUTH_TOKEN` & `WHATSAPP_ALLOWED_NUMBER`: Enforces Twilio HMAC-SHA1 request signature verification and 10+ digit sender lock.
- `RPA_VAULT_KEY` & `VERIFICATION_SYNC_SECRET`: Optional custom secrets; when blank, cryptographically random 256-bit keys are auto-created under `data/.vault.key` and `data/.sync.secret`.

### Docker Deployment (Render / Hugging Face Spaces)

```bash
docker build -t meiyon-rpa .
docker run -p 7860:7860 --env-file .env -v ./data:/app/data meiyon-rpa
```

For Hugging Face Spaces (`sdk: docker`, `app_port: 7860`) or Render (`render.yaml`), configure all secrets in the platform Secrets manager rather than bundling `.env`.

---

## 13. Testing & Verification

Run the full Pure-Rust unit and end-to-end integration test suite:

```powershell
cargo test
```

The test suite verifies:
- **10 Unit Tests (`src/lib.rs`)**: MeiyonGate budgets, exact & semantic cache, circuit breakers, injection scanner, AES-256-GCM vault roundtrip/tamper check, SSRF blocking, email triage scam/injection defenses, Verification RAG trust classification, and Gmail RFC 2047 / quoted-printable / multipart MIME decoding.
- **5 Integration Tests (`tests/rust_integration_tests.rs`)**:
  1. `test_headless_root_control_center_and_gateway_routes`
  2. `test_rpa_full_10_scenarios_end_to_end` (DAG planning, HITL rejection gate, SSRF block, shell blocklist, crash recovery, scheduler)
  3. `test_3tier_persistent_memory_pipeline` (cross-session persistence, conflict replacement, 15+ turn summarization)
  4. `test_agents_okf_mcp_autofill_vault_and_academic_pdf` (8-agent chat, JEV, Greenhouse autofill, PDF binary export)
  5. `test_security_hardening_and_inbox_diagnostics` (CSP/headers, HITL replay & bait-and-switch rejection, path jail blocks, `.env` allowlist guard, LinkedIn `AUTH_REQUIRED`, fail-closed bots, webhook secret/signature rejection, Bearer API auth gate)
