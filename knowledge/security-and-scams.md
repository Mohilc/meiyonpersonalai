---
type: runbook
title: Security, Scam Defense & Hybrid RAG+JEV Policy
description: Prompt-injection sanitizer, HITL approval gates, verified ATS domains, and 3-axis JEV thresholds.
tags: [security, scam, phishing, injection, hitl, approve, rag, jev, ats, allowlist]
resource: app/services/rag_jev_service.py
timestamp: 2026-12-03T07:30:00+05:30
---

# Security, Fraud Defense & Joint Evidence Verification (JEV)

- **Human-In-The-Loop (HITL) Gate**: Outbound replies to incoming emails and automated connection actions stage into `approvals` and require explicit `/approve <id>` or `/reject <id>`.
- **Prompt Injection Defense**: Both Rust DFA (`meiyongate/src/security.rs`) and Python regex sanitizers (`communication_service.sanitize_untrusted_content`) strip adversarial overrides from untrusted emails, job pages, and LinkedIn posts.
- **Verified ATS Infrastructure**: Domains such as `greenhouse.io`, `lever.co`, `workday.com`, and `ashbyhq.com` carry high trust in Verification RAG; free-mail offers (`gmail.com` asking for upfront training/registration fees, WhatsApp interviews, or check-cashing) trigger `HIGH` fraud alerts.
- **3-Axis JEV Scoring**: Combines OKF + Hybrid RRF RAG grounding, Verification RAG / sanitizer trust, and optional live Google/DNS verification. Any high-risk security or injection flag caps `jev_score <= 0.30` (`SUSPICIOUS_OR_RISK`).

Related: [Communications & MCP Runbook](./communications-and-mcp.md) | [Profile & Goals](./profile-and-goals.md)
