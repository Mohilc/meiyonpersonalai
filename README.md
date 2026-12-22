---
title: Meiyon Personal AI
emoji: 🤖
colorFrom: blue
colorTo: indigo
sdk: docker
app_port: 7860
pinned: false
license: mit
---

<div align="center">

<img src="assets/meiyon_hero.jpg" alt="Meiyon Executive Personal AI Manager Hero Banner" width="100%" />

# MEIYON — Pure-Rust Agentic Personal AI Manager & RPA Platform

[![Runtime](https://img.shields.io/badge/Runtime-Pure%20Rust%20(Axum%20%2B%20Tokio)-orange?logo=rust)](Cargo.toml)
[![LLM Gateway](https://img.shields.io/badge/Gateway-MeiyonGate%20Multi--Model%20Router-00d4ff)](src/gateway/mod.rs)
[![Agents](https://img.shields.io/badge/Swarm-8%20Collaborative%20Agents-7c3aed)](src/services/agents.rs)
[![Languages](https://img.shields.io/badge/Voice%20%26%20Text-35%2B%20Languages-10b981)](src/services/language.rs)
[![Tests](https://img.shields.io/badge/Tests-30%2F30%20Passing%20(11%20Unit%20%2B%2019%20E2E)-22c55e)](tests/rust_integration_tests.rs)
[![Deploy](https://img.shields.io/badge/Deploy-Multi--Stage%20Docker%20%2B%20Ollama%20GGUF-2563eb)](Dockerfile)

**Meiyon** (`meiyon v0.2.0`) is an autonomous, security-hardened personal AI chief of staff and Robotic Process Automation (RPA) execution engine written in **Pure Rust**. Designed headless-first for **Telegram** and **OpenAI-compatible REST clients** (`/v1/chat/completions`), it unifies an 8-agent collaborative swarm, `MeiyonGate` multi-model LLM routing, 35+ language Voice ASR, 3-Tier persistent memory, Hybrid `OKF + RAG + JEV` verification, closed-loop RL optimization (`UCB1 + Beta-Thompson + GRPO/DPO`), and 11-state checkpointed browser/desktop RPA in a single native binary.

</div>

---

## System Architecture

Meiyon executes every instruction through five isolated layers — separating untrusted user channels and external webpages from internal memory, tool credentials, and model routing:

---
title: Meiyon Personal AI
emoji: 🤖
colorFrom: blue
colorTo: indigo
sdk: docker
app_port: 7860
pinned: false
license: mit
---

<div align="center">
  <img src="assets/meiyon_system_architecture.jpg" alt="Meiyon 8-Agent Personal AI Manager & RPA System Architecture" width="100%" />
</div>

### End-to-End Request & Execution Flow

```mermaid
flowchart LR
    U["User Channels: Telegram Voice/Text, /v1/chat"] --> SEC["Pre-Inference Security Fortress: 13-Rule Injection Firewall + Auth"]
    SEC --> ASR["Voice & Language Layer: 5-Tier ASR Cascade + 35+ Script Detector"]
    ASR --> MEM["Tier 0/1/2 Memory Prepare + Hybrid OKF+RAG+JEV Grounding"]
    MEM --> RL["RL Bandit Selector: UCB1 + Beta-Thompson across 4 Policy Arms"]
    RL --> SWARM["8-Agent Swarm: Supervisor + Parallel Peer Handoffs + Tools"]
    SWARM --> GATE["MeiyonGate Router: Cache, Circuit Breakers, 20s NIM + Ollama Failover"]
    SWARM --> HITL{"Sensitive Action?"}
    HITL -- "Send Mail / LinkedIn / Apply / Desktop" --> APP["HITL Approval Gate + Audit Log"]
    HITL -- "Read / Triage / Safe Lookup" --> CLEAN["Response Sanitizer + DLP Secret Redaction"]
    GATE --> CLEAN
    CLEAN --> REPLY["Natural Reply + Async Turn Persistence + RL Reward Update"]
```

---

## Multi-Model Architecture & Self-Learning Pipeline

Meiyon separates **live low-latency routing** from **continuous offline fine-tuning** so responses stay fast, grounded, and progressively more aligned over time without touching production secrets:

---
title: Meiyon Personal AI
emoji: 🤖
colorFrom: blue
colorTo: indigo
sdk: docker
app_port: 7860
pinned: false
license: mit
---

<div align="center">
  <img src="assets/meiyon_model_pipeline.jpg" alt="Meiyon Multi-Model Routing & Self-Learning Pipeline" width="100%" />
</div>

### 1. `MeiyonGate` Virtual Model Routing & Inference Chains ([`src/gateway/config.rs`](src/gateway/config.rs))

Every agent hop and API client targets a virtual model alias resolved dynamically by `MeiyonGate`, complete with API key pooling across task buckets, per-provider circuit breakers, token/USD budget guards, semantic caching, `tcp_nodelay(true)` pooling, **per-route timeout caps (`8s` fast / `9s` auto / `12s` reasoning)**, and automatic **`chat_template_kwargs: { enable_thinking: false }`** on the fast Nemotron lanes so simple replies and tool calls never waste latency on hidden reasoning tokens:

| Virtual Alias / Capability | Routing Chain (Priority Order) | Intended Workload |
| :--- | :--- | :--- |
| **`meiyon-fast`** | 1. Optional Local Fine-Tuned `ollama_local` (`meiyon:latest`, `FINE_TUNED_MODEL_ENABLED=true`)<br>2. `gemini-3.1-flash-lite` (when `GEMINI_API_KEY` is set)<br>3. `nvidia/nemotron-3.5-lightning-30b-a3b` (`enable_thinking=false`)<br>4. `nvidia/nemotron-3-nano-omni-30b-a3b-reasoning` (`enable_thinking=false`)<br>5. `qwen/qwen4-35b-a3b` | Sub-second warm, humanized chat & fast cache-first inbox/attendance/planner replies |
| **`meiyon-auto`** | 1. Optional Local Fine-Tuned `ollama_local` (`meiyon:latest`)<br>2. `nvidia/nemotron-3.5-lightning-30b-a3b` (`enable_thinking=false`)<br>3. `gemini-3.1-flash-lite` (when `GEMINI_API_KEY` is set)<br>4. `nvidia/nemotron-3-nano-omni-30b-a3b-reasoning` (`enable_thinking=false`)<br>5. `qwen/qwen4-35b-a3b` | Fast autonomous tool calling & specialist agent loops |
| **`meiyon-reasoning`** | 1. `nvidia/nemotron-3-nano-omni-30b-a3b-reasoning` (thinking ON)<br>2. `qwen/qwen4-35b-a3b`<br>3. `nvidia/nemotron-3-ultra-550b-a55b`<br>4. `gemini-3.1-flash-lite` (when `GEMINI_API_KEY` is set) | Complex research, OKF+RAG+JEV scam forensics, career strategy & deep reasoning |
| **`meiyon-vision`** | `MeiyonGate` `meiyon-vision` route (`NVIDIA_VISION_MODEL`, e.g., `nvidia/nemotron-3.5-super-vl-120b-a12b`) → **Gemini Vision** (`gemini-2.5-flash`) fallback | Image inspection, screenshot OCR & visual verification ([`src/services/multimodal.rs`](src/services/multimodal.rs)) |
| **Voice ASR Cascade** | 1. `WHISPER_API_URL` (`whisper-large-v3`) → 2. **Groq** (`whisper-large-v3-turbo`) → 3. **OpenAI** (`whisper-1`) → 4. **Google Gemini** (`gemini-3.1-flash-lite` / `gemini-2.5-flash`) → 5. **NVIDIA NIM Omni** (`nvidia_audio_model`) | Multilingual Telegram voice notes & stateless audio recognition |
| **`/v1/embeddings`** | Built-in `128`-dimensional deterministic local hashing + semantic vectorizer (`POST /v1/embeddings`) | Zero-latency Tier-2 episodic memory & semantic gateway cache lookup |

### 2. Why Meiyon Responses Stay Sharp, Fast & Clean ([`src/gateway/mod.rs`](src/gateway/mod.rs), [`src/services/agents.rs`](src/services/agents.rs))

- **Thinking-Tag Hygiene (`clean_model_reply_text`)**: Automatically strips internal `<think>...</think>`, `<thought>...</thought>`, and truncated unclosed `<think>`/`<thought>` reasoning blocks before delivery using Unicode-safe `to_ascii_lowercase()` indexing — preventing chain-of-thought leakage or byte-offset panics across non-ASCII scripts.
- **Humanized Output Sanitization (`sanitize_human_reply`)**: Strips redundant role labels (`Meiyon:`, `Assistant:`, `AI:`, `Reply:`), eliminates canned filler openings, and prioritizes real grounded data (senders, dates, risk indicators, subject percentages, task titles, and deadlines) without leaking internal config/UI strings into Telegram chats.
- **Multi-Turn Cache Isolation**: Exact + Cosine Semantic Cache (`GatewayCache`) accelerates single-turn queries while automatically bypassing semantic cache lookup when `req.messages.len() > 2` (or when tools/media are active), ensuring evolving multi-turn history and updated `<user_memory>` never get shadowed by stale single-turn cached answers.
- **Precision Routing Guards**: Pure tone/speed feedback (e.g., *"be shorter"*) updates the RL bandit immediately, while mixed instructions (e.g., *"don't be slow, check my gmail"*) bypass the short-circuit and route straight to `comms`. Analytical or topic-filtered queries (*"read"*, *"summarize"*, *"why"*, *"from recruiter"*, etc.) invoke the multi-hop LLM tool loop instead of shallow fast-fact summaries.

### 3. Open-Dataset Fine-Tuning (`awesomedata/awesome-public-datasets`) & Local GGUF Deployment

Meiyon builds multi-task alignment datasets directly inside its Rust backend ([`src/services/datasets.rs`](src/services/datasets.rs)) by combining live SQLite interaction/RL feedback with open benchmarks indexed from [`awesomedata/awesome-public-datasets`](https://github.com/awesomedata/awesome-public-datasets):

- **Verified Exported Corpus Snapshot** ([`data/training/awesome_public_datasets_manifest.json`](data/training/awesome_public_datasets_manifest.json)):
  - **Total SFT Samples**: `168` (`152` train split / `16` validation split) — Quality Score: `90.0 / 100`
  - **Live Ingested Sources (`104` samples)**: `amu-cai/ART` (30 voice reasoning), `lukeslp/world-languages` (25 multilingual), `MeloLingua/stories` (25 CEFR comprehension), `techa-ai/ai-timeline-dataset` (20 grounded research Q&A), `nmbrthirteen/what-agents-pick-data` (4 tool selection)
  - **Curated Dataset Coverage**: Also indexes `allenai/nllb` (NLLB-200), `SQuAD`, `MS MARCO`, `SMS Spam Collection`, `Universal Dependencies`, `LJ Speech`, and `WorldTree` alongside `8` languages initially covered (`ar`, `de`, `en`, `es`, `fr`, `hi`, `ml`, `ta`), `4` DPO preference pairs, and `8` GRPO prompt episodes.
- **Training Pipeline**: Export via `POST /api/training/ingest-awesome` or train directly on free T4 GPUs using [`notebooks/meiyon_unsloth_finetuning.ipynb`](notebooks/meiyon_unsloth_finetuning.ipynb) / [`scripts/training/train_unsloth.py`](scripts/training/train_unsloth.py) (`Unsloth` QLoRA with `train_on_responses_only` loss masking, NEFTune, DPO/GRPO, and `q4_k_m` GGUF export for [`Modelfile`](Modelfile) -> `ollama create meiyon -f Modelfile`).

---

## 8-Agent Collaborative Swarm ([`src/services/agents.rs`](src/services/agents.rs))

Every specialized domain runs as an isolated agent with a **strict per-agent tool allowlist**, **assigned operational skills** ([`.agents/skills/meiyon-agent-skills/SKILL.md`](.agents/skills/meiyon-agent-skills/SKILL.md) + [`knowledge/agent-skills.md`](knowledge/agent-skills.md), exposed via `GET /api/communication/agents`), and bounded peer-to-peer collaboration (`ask_agent_for_help`, max recursion depth `3`, max handoffs `4`, cycle detection, and SQLite handoff audit logging). Cross-domain prompts execute matching specialists **in parallel** via `futures_util::future::join_all`. All 8 agents enforce the shared **`verify-outcome`** and **`recover-tools`** checks plus two specialist skills:

| Agent ID | Role | Assigned Skills (`+ verify-outcome, recover-tools`) | Registered Tools & Core Capabilities |
| :--- | :--- | :--- | :--- |
| **`supervisor`** | Master Router & Coordinator | `route-intent`, `merge-handoffs` | Coordinates multi-domain tasks, queries executive briefings, 3-tier memory, and OKF/RAG+JEV; synthesizes parallel peer outputs |
| **`comms`** | Gmail & LinkedIn Specialist | `triage-inbox`, `stage-reply` | Live Gmail sync (OAuth2 REST -> TLS IMAP -> Zapier MCP), placement email scanning, email reading & HITL-gated reply/send staging, LinkedIn profile/messages/posts |
| **`academic`** | Attendance & Assignments Specialist | `calculate-attendance`, `prioritize-deadlines` | Tracks overall & per-subject attendance %, exact `max(0, 3*held - 4*attended)` pre-rounding 75% compliance math, deadlines, and pure-Rust PDF report generation (`printpdf`) |
| **`career`** | Applications, Jobs & Form Autofill | `match-jobs`, `prepare-application` | Discovers AI/ML fresher opportunities, verifies employer legitimacy, tailors resumes, and parses/generates SSRF-checked Greenhouse/Lever/Workday autofill scripts |
| **`planner`** | Tasks, Reminders & Self-Learning | `schedule-once`, `update-memory` | Manages tasks (`P1_URGENT`–`P4_LOW`), IST natural-time reminders, 3-tier memory (`save`/`search`/`forget`), and RL self-reflection |
| **`research`** | Google Search & Company Intel | `ground-answer`, `resolve-conflicts` | Executes SerpAPI live search, company/domain verification, and knowledge-grounded research synthesis |
| **`security_rag`** | Security & Hybrid OKF+RAG+JEV | `verify-recruiter`, `explain-risk` | Combines canonical `knowledge/*.md` OKF graphs, 3-axis Joint Evidence Verification (`JEV`), and sender/ATS phishing verification |
| **`perception`** | Vision & Voice Multimodal | `extract-image`, `transcribe-speech` | Processes image URLs/uploads (OCR/vision) and transcribes multi-language voice recordings via the 5-tier ASR cascade |

---

## Core Intelligence & Automation Subsystems

### Multilingual Voice & Universal Language Engine ([`src/services/language.rs`](src/services/language.rs))
- **35 Explicit Normalized Languages** (`English`, `Hindi`/`Hinglish`, `Malayalam`/`Manglish`, `Tamil`, `Telugu`, `Kannada`, `Bengali`, `Gujarati`, `Punjabi`, `Marathi`, `Urdu`, `Arabic`, `Persian`, `Spanish`, `French`, `German`, `Portuguese`, `Italian`, `Russian`, `Ukrainian`, `Turkish`, `Indonesian`, `Malay`, `Vietnamese`, `Chinese`, `Japanese`, `Korean`, `Thai`, `Greek`, `Hebrew`, `Dutch`, `Polish`, `Swedish`, `Swahili`, `Filipino`) **plus fallback support for arbitrary ISO codes reported by ASR**.
- Detects Unicode script blocks (`Devanagari`, `Malayalam`, `Tamil`, `Arabic`, `CJK`, `Hangul`, `Cyrillic`, etc.), romanized dialects, explicit `"reply in <language>"` overrides, and voice reply pacing directives.

### 3-Tier Persistent Memory ([`src/memory/`](src/memory/mod.rs))
1. **Tier 0 — Core Profile & Rules**: Always-on user identity, stack, and standing rules injected cleanly into `<user_memory>` XML blocks.
2. **Tier 1 — Working Session Buffer**: Rolling window of recent conversation turns plus automatic running session summaries after long threads.
3. **Tier 2 — Episodic & Semantic Long-Term Memory**: Atomic facts ranked by hybrid scoring:
   $$\text{Score} = 0.65 \cdot \text{CosineSimilarity} + 0.20 \cdot \text{RecencyDecay} + 0.15 \cdot \text{NormalizedImportance}$$
   With deterministic write conflict resolution (`ADD` / `UPDATE` / `DELETE` / `NOOP`) across sessions.

### Hybrid `OKF + RAG + JEV` Grounding ([`src/services/okf.rs`](src/services/okf.rs), [`src/services/rag_jev.rs`](src/services/rag_jev.rs))
- Indexes canonical YAML-frontmatter Markdown files in `knowledge/` (`OKF`) alongside dynamic emails, LinkedIn interactions, tasks, and memories.
- Computes 3-axis **Joint Evidence Verification (`JEV`)** across lexical, semantic embedding, and sender/ATS trust signals before flagging scams or confirming recruiter legitimacy.

### Closed-Loop Reinforcement Learning ([`src/services/rl.rs`](src/services/rl.rs))
- Uses **UCB1 + Beta-Thompson Sampling** across 5 context buckets (`multimodal_perception`, `outbound_comms`, `tool_verification`, `task_reminder_memory`, `conversational`) and 4 policy arms (`warm_concise`, `proactive_tool_first`, `clarify_confirm_gentle`, `focused_breakdown`).
- Captures implicit user praise/corrections and tool execution latency rewards in real time, updates episodic memory Q-scores (`rl_memory_scores`), computes GRPO group advantages, and exports DPO chosen/rejected pairs.

### 11-State Checkpointed RPA & Headless Messaging ([`src/rpa/`](src/rpa/mod.rs), [`src/services/bots.rs`](src/services/bots.rs))
- **Full 11-State Task Machine**: `CREATED` → `PLANNING` → `VALIDATING` → `WAITING_FOR_APPROVAL` → `QUEUED` → `RUNNING` → `PAUSED` → `COMPLETED` / `FAILED` / `CANCELLED`, with crash recovery re-queueing interrupted tasks on startup.
- **Browser & Desktop Adapters**: Headless Chrome CDP (`chromiumoxide`) for live navigation, DOM inspection, and screenshots + allowlist-restricted desktop automation (`enigo`).
- **Headless Telegram**: Handles natural-language text, voice notes (downloaded with size & URL safety checks and routed automatically to ASR + multilingual agent), photos, slash commands, and scheduled IST reminder dispatches.
- **Fast, Reliable Gmail & LinkedIn Sync**: Strips spaces from 16-char Google App Passwords automatically, reuses pooled HTTP + rustls `TlsConnector` clients, avoids false LinkedIn `/feed` redirect expiries, and puts slow/failing Zapier endpoints into cooldown on timeouts/5xx so inbox checks never hang.

---

## Security Fortress ([`src/gateway/security.rs`](src/gateway/security.rs), [`src/security/`](src/security/mod.rs), [`src/api/mod.rs`](src/api/mod.rs))

- **Pre-Inference Injection Firewall**: A compiled 13-rule DFA `RegexSet` with Base64 recursive decode scanning and Unicode zero-width/homoglyph normalization blocks instruction overrides, role breakouts (`<|im_start|>`, `[INST]`), secret dumps, exfiltration hijacks, and arbitrary shell execution.
- **Fail-Closed Messaging & API Auth**: Requires `MEIYON_API_TOKEN` constant-time Bearer/`X-API-Key` validation when configured and enforces `TELEGRAM_ALLOWED_CHAT_ID` / `TELEGRAM_WEBHOOK_SECRET`.
- **DLP Secret Redaction & Tool Isolation**: Wraps untrusted webpage/tool payloads (`isolate_tool_output`) so retrieved emails or web pages cannot hijack system prompts, and redacts API keys/tokens/Bearer secrets before output delivery or logging.
- **Strict HITL Approvals & Encrypted Vault**: Blocks `{"approved": true}` spoofing on external emails, LinkedIn posts/invites, form autofills, or desktop launches without a verified `APPROVED` record in `approval_requests`. Sensitive tokens are sealed via **AES-256-GCM** (`RPA_VAULT_KEY`).
- **SSRF & Header Hardening**: Blocks private/loopback/link-local/cloud-metadata IPs on outbound fetches; enforces `X-Content-Type-Options: nosniff`, `X-Frame-Options: DENY`, strict `Referrer-Policy`, `Permissions-Policy`, and Control Center CSP headers.

---

## Key API Endpoints

| Area | Highlights |
| :--- | :--- |
| **Gateway (OpenAI-Compat)** | `POST /v1/chat/completions`, `GET /v1/models`, `POST /v1/embeddings`, `POST /v1/security/scan`, `GET /health`, `GET /metrics`, `GET /v1/admin/usage` |
| **Multi-Agent, Voice & Bots** | `GET /api/communication/agents`, `POST /api/communication/agent/chat`, `POST /api/communication/agent/chat/multimodal`, `POST /api/communication/agent/workflow`, `POST /api/communication/voice/recognize`, `POST /api/communication/voice/chat`, `POST /api/communication/language/detect`, `POST /api/communication/vision/recognize`, `POST /api/webhooks/telegram` |
| **Conversations & Persistent Memory** | `GET/POST /api/conversations`, `GET/PATCH/DELETE /api/conversations/{id}`, `GET/POST /api/conversations/{id}/messages`, `GET/POST/DELETE /api/memory`, `POST /api/memory/extract`, `GET /api/memory/hybrid/status`, `POST /api/memory/hybrid/sync`, `DELETE /api/memory/{id}` |
| **OKF, Verification & RL** | `GET /api/verification/okf`, `POST /api/verification/rag-jev`, `GET /api/learning/rl/status`, `GET /api/learning/rl/episodes` |
| **Training & Datasets** | `GET /api/training/awesome-datasets`, `POST /api/training/ingest-awesome`, `POST /api/training/export`, `GET /api/training/dataset`, `POST /api/training/export-rl`, `GET /api/training/status` |
| **RPA Engine & Approvals** | `GET /api/rpa/health`, `GET/POST /api/rpa/tasks`, `POST /api/rpa/tasks/{id}/execute\|pause\|resume\|cancel\|retry`, `GET /api/rpa/approvals`, `POST /api/rpa/approvals/{id}/approve\|reject`, `GET/POST /api/rpa/workflows`, `GET/POST /api/rpa/schedules`, `POST /api/rpa/browser/*`, `POST /api/rpa/desktop/*`, `GET /api/rpa/ws` |
| **Career, Gmail, Academic** | `GET/POST /api/communication/emails`, `POST /api/communication/mcp/sync-emails\|sync-linkedin`, `POST /api/career/jobs/discover`, `POST /api/autofill/fill`, `GET /api/academic/attendance/summary`, `GET /api/academic/report/pdf` |

---

## Quick Start

### 1. Run Pure-Rust Server Locally

```bash
cp .env.example .env
# Populate NVIDIA_GENERAL_KEY, TELEGRAM_BOT_TOKEN, TELEGRAM_ALLOWED_CHAT_ID, GMAIL_*, etc.

cargo run --release --bin meiyon
```

The server binds to `HOST:PORT` (default `0.0.0.0:7860` inside Docker or configured `PORT`) with embedded SQLite WAL initialized automatically on boot.

### 2. Optional: Enable Local Fine-Tuned `meiyon:latest` on Ollama

```bash
# Train / export 4-bit GGUF using notebooks/meiyon_unsloth_finetuning.ipynb or:
python scripts/training/train_unsloth.py --mode all --base-model llama-3.2-3b --api-url http://127.0.0.1:8000

# Serve locally with Ollama and point MeiyonGate fast lane to it:
ollama create meiyon -f Modelfile
# In .env: FINE_TUNED_MODEL_ENABLED=true
```

### 3. Deploy via Multi-Stage Docker ([`Dockerfile`](Dockerfile))

```bash
docker build -t meiyon-ai .
docker run -d -p 7860:7860 --env-file .env --name meiyon meiyon-ai
```

Multi-stage compilation builds the stripped `/app/bin/meiyon` binary from `rust:1-slim-bookworm` into a lightweight `debian:bookworm-slim` image with headless Chromium (`CHROME_BIN=/usr/bin/chromium`) and `libxdo3`, health-checked via `GET /api/rpa/health`.

---

## Verification & Automated Tests

Run the full Rust test suite (`11` library unit tests + `19` end-to-end HTTP integration tests = **`30` total tests**):

```bash
cargo test --all-targets
```

Covers:
- **Unit (`src/lib.rs`)**: `budget`, `cache`, `security` (prompt injection + Base64/Unicode homoglyphs + DLP), `vault` (AES-256-GCM tamper detection), `ssrf` (private/metadata blocking), `circuit_breaker`, `gmail` RFC2047/quoted-printable decoding, `verification_rag` ATS vs scam triage, `communication` email injection defense.
- **Integration (`tests/rust_integration_tests.rs`)**: 10-scenario E2E RPA workflow & crash recovery, 3-Tier persistent memory across sessions & rolling summarization, 8-agent collaboration & OKF+RAG+JEV & academic PDF export, HITL approval security hardening, RL bandit feedback & parallel execution, UTF-8 agent handoff persistence, 35+ language voice recognition & ASR error safety, `awesomedata/awesome-public-datasets` ingestion/DPO/GRPO pipeline, adversarial prompt firewall & tool-scope lockdown, and `<think>`/cache-isolation/reply quality guarantees.
