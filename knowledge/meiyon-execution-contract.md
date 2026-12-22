---
type: contract
title: Meiyon Ordered Execution Contract (6-Phase Workflow)
description: Strict sequential 6-phase workflow covering intent/risk classification, Retrieve First RAG+JEV, single-owner routing (max 2 hops), read-before-write guardrails, single-retry verification, and RL trajectory logging.
tags: [okf, contract, execution, workflow, guardrails, verification, rl, rag-jev]
timestamp: 2026-12-22T20:10:00+05:30
---

# Meiyon Ordered Execution Contract

## 1. Strict 6-Phase Workflow
1. **Phase 1 — Classify:** Identify the primary intent in one line, classify risk (`READ_ONLY` vs `STATE_CHANGE`), and select only required specialists.
2. **Phase 2 — Retrieve First (Hybrid RAG + JEV + Memory):** Query three-tier memory (`session_summaries`, `core_memories`, `episodic_memories`) and relevant live tools before planning; filter low-confidence snippets with JEV reranking and emit `NO_MATCH_FOUND` instead of inventing context.
3. **Phase 3 — Plan & Route:** Assign at most one primary specialist (`max_depth = 2` hops on `ask_agent_for_help`, strictly no self-calls or circular loops `A -> B -> A`).
4. **Phase 4 — Act With Guardrails:** Run all `READ_ONLY` calls before `STATE_CHANGE` calls; run dependent `STATE_CHANGE` mutations strictly sequentially; require explicit user confirmation (`PENDING_APPROVAL`) before destructive actions, external emails, or permanent deletions.
5. **Phase 5 — Verify & Self-Evaluate:** Inspect raw status codes, diffs, or DB read-backs after each tool call; mark `VERIFIED` only when confirmed; retry transient `READ_ONLY` failures at most once without mutating or repeating uncertain `STATE_CHANGE` writes.
6. **Phase 6 — Respond & Log RL Signal:** Lead with verified outcomes, never fabricate citations or completion badges, and log trajectory results (`VERIFIED | PARTIAL | FAILED | NEEDS_CONFIRMATION`) to RL/memory feedback.

## 2. Structured Contract Telemetry & Output Format
- **Status:** `VERIFIED | PARTIAL | FAILED | NEEDS_CONFIRMATION`
- **Result:** Direct answer or confirmed action outcome
- **Evidence:** Memory stores, files, or tools actually queried and verified
- **Blockers:** Exact error or missing input (`None` when clear)
